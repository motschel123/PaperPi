//! Controls a headless Chromium through its DevTools protocol.

use std::collections::VecDeque;
use std::error::Error;
use std::fs;
use std::io;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use image::{GrayImage, ImageFormat};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

use crate::orientation::Point;
use crate::touch::Touch;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// Starting takes long on a Raspberry Pi, the first time in particular.
const START_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CACHE_BYTES: u32 = 50_000_000;
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// A finger that rests this long before it lifts doesn't throw the page.
const FLING_TIMEOUT: Duration = Duration::from_millis(150);

/// Animations would only cause refreshes. So would a blinking cursor, even an invisible one. Links that open
/// a new tab would seem to do nothing.
const PAGE_SCRIPT: &str = "
    const addStyle = () => {
        const style = document.createElement('style');
        style.textContent = CSS;
        document.documentElement.append(style);
    };
    if (document.documentElement) addStyle();
    else new MutationObserver((_, observer) => {
        if (document.documentElement) { observer.disconnect(); addStyle(); }
    }).observe(document, {childList: true});
    window.open = url => { if (url) location.href = url; return null; };
    addEventListener('click', event => {
        const link = event.composedPath().find(node => node.tagName === 'A');
        if (link?.target) link.target = '_self';
    }, true);
";
const PAGE_CSS: &str = "*, *::before, *::after {
    animation: none !important;
    transition: none !important;
    caret-animation: manual !important;
    caret-color: transparent !important;
}";

pub struct Options<'a> {
    pub executable: &'a Path,
    pub url: &'a str,
    /// Keeps cookies and logins.
    pub profile_dir: PathBuf,
    /// In the profile if `None`.
    pub cache_dir: Option<&'a Path>,
    /// Size of a screenshot.
    pub pixels: (u32, u32),
    /// Pixels of a screenshot per CSS pixel.
    pub scale: f32,
    pub extra_css: &'a str,
    /// Any free port if 0.
    pub devtools_port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Loaded,
    /// The page may look different now.
    Painted,
    /// The page couldn't be loaded.
    Unreachable,
}

pub struct Browser {
    process: Process,
    socket: WebSocket<TcpStream>,
    session: String,
    last_id: u64,
    events: VecDeque<Event>,
    /// A screenshot is being taken, which paints the page once.
    ignores_paint: bool,
    /// Size of the page in CSS pixels
    page_size: (f32, f32),
    url: String,
}

/// Ends when dropped.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Browser {
    /// Starts the browser and opens the page.
    pub fn start(options: &Options) -> Result<Self> {
        let port_file = options.profile_dir.join("DevToolsActivePort");
        fs::create_dir_all(&options.profile_dir)?;
        let _ = fs::remove_file(&port_file); // from the last start

        let mut process = Process(spawn(options)?);
        let address = wait_for_address(&mut process.0, &port_file)?;
        let stream = TcpStream::connect(address.split('/').next().unwrap_or_default())?;
        stream.set_nodelay(true)?;
        let (socket, _) = tungstenite::client(format!("ws://{address}"), stream)
            .map_err(|error| format!("cannot connect to the browser: {error}"))?;

        let (width, height) = options.pixels;
        let page_size = (width as f32 / options.scale, height as f32 / options.scale);
        let mut browser = Self {
            process,
            socket,
            session: String::new(),
            last_id: 0,
            events: VecDeque::new(),
            ignores_paint: false,
            page_size,
            url: options.url.into(),
        };
        browser.set_up(options)?;
        browser.open_page()?;
        Ok(browser)
    }

    fn set_up(&mut self, options: &Options) -> Result<()> {
        let target = self.call("Target.createTarget", json!({"url": "about:blank"}))?;
        let attached = self.call(
            "Target.attachToTarget",
            json!({"targetId": target["targetId"], "flatten": true}),
        )?;
        self.session = attached["sessionId"]
            .as_str()
            .ok_or("got no session")?
            .into();

        let css = serde_json::to_string(&format!("{PAGE_CSS}\n{}", options.extra_css))?;
        let (width, height) = self.page_size;
        self.call("Page.enable", json!({}))?;
        self.call("Inspector.enable", json!({}))?;
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": width.round() as u32,
                "height": height.round() as u32,
                "deviceScaleFactor": options.scale,
                "mobile": false,
            }),
        )?;
        self.call(
            "Emulation.setTouchEmulationEnabled",
            json!({"enabled": true}),
        )?;
        self.call(
            "Emulation.setEmulatedMedia",
            json!({"features": [
                {"name": "prefers-reduced-motion", "value": "reduce"},
                {"name": "prefers-color-scheme", "value": "light"},
            ]}),
        )?;
        self.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": format!("{{ const CSS = {css};\n{PAGE_SCRIPT} }}")}),
        )?;
        // Only tells when something was painted, so the pictures can be tiny.
        self.call(
            "Page.startScreencast",
            json!({"format": "jpeg", "quality": 1, "maxWidth": 32, "maxHeight": 32}),
        )?;
        Ok(())
    }

    /// Opens the configured page, or loads it again.
    pub fn open_page(&mut self) -> Result<()> {
        let url = self.url.clone();
        let result = self.call("Page.navigate", json!({"url": url}))?;
        if let Some(error) = result["errorText"].as_str() {
            eprintln!("Cannot open {url}: {error}");
            self.events.push_back(Event::Unreachable);
        }
        Ok(())
    }

    /// The next event. Waits for up to `timeout`.
    pub fn next_event(&mut self, timeout: Duration) -> Result<Option<Event>> {
        if self.events.is_empty() {
            if let Some(status) = self.process.0.try_wait()? {
                return Err(format!("the browser has stopped: {status}").into());
            }
            self.receive(timeout)?;
        }
        Ok(self.events.pop_front())
    }

    pub fn screenshot(&mut self) -> Result<GrayImage> {
        // Otherwise each screenshot would lead to the next one
        self.ignores_paint = true;
        let result = self.call(
            "Page.captureScreenshot",
            json!({"format": "png", "optimizeForSpeed": true}),
        );
        self.ignores_paint = false;
        let result = result?;
        let png = BASE64_STANDARD.decode(result["data"].as_str().ok_or("got no screenshot")?)?;
        Ok(image::load_from_memory_with_format(&png, ImageFormat::Png)?.into_luma8())
    }

    /// Passes a touch on, with its position on the page.
    pub fn touch(&mut self, touch: Touch) -> Result<()> {
        let (width, height) = self.page_size;
        // The last pixel is the end of the page, not beyond it
        let at = |Point { x, y }| {
            json!([{
                "x": (x * width).min(width - 1.0),
                "y": (y * height).min(height - 1.0),
            }])
        };
        let (kind, points) = match touch {
            Touch::Down(point) => ("touchStart", at(point)),
            Touch::Move(point) => ("touchMove", at(point)),
            Touch::Up => ("touchEnd", json!([])),
        };
        // Lifting the finger late, by its time stamp, prevents a fling: the page stays where
        // the finger left it, instead of moving on and causing more refreshes.
        let mut time = SystemTime::now().duration_since(UNIX_EPOCH)?;
        if touch == Touch::Up {
            time += FLING_TIMEOUT;
        }
        // The answer only comes once the page has handled it, so don't wait for it
        self.send(
            "Input.dispatchTouchEvent",
            json!({"type": kind, "touchPoints": points, "timestamp": time.as_secs_f64()}),
        )?;
        Ok(())
    }

    fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.last_id += 1;
        let mut message = json!({"id": self.last_id, "method": method, "params": params});
        if !self.session.is_empty() {
            message["sessionId"] = self.session.as_str().into();
        }
        self.socket.send(Message::text(message.to_string()))?;
        Ok(self.last_id)
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.send(method, params)?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        while Instant::now() < deadline {
            let Some(mut answer) = self.receive(Duration::from_millis(500))? else {
                continue;
            };
            if answer["id"] != id {
                continue; // to something that nobody waits for
            }
            if let Some(error) = answer.get("error") {
                return Err(format!("{method} failed: {error}").into());
            }
            return Ok(answer["result"].take());
        }
        Err(format!("the browser didn't answer {method}").into())
    }

    /// Receives one message. Stores events, and returns answers.
    fn receive(&mut self, timeout: Duration) -> Result<Option<Value>> {
        self.socket.get_ref().set_read_timeout(Some(timeout))?;
        let message = match self.socket.read() {
            Ok(Message::Text(text)) => serde_json::from_str::<Value>(&text)?,
            Ok(_) => return Ok(None),
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(format!("lost the browser: {error}").into()),
        };
        let params = &message["params"];
        match message["method"].as_str() {
            None => return Ok(Some(message)),
            Some("Page.screencastFrame") => {
                let id = params["sessionId"].clone();
                if !std::mem::take(&mut self.ignores_paint) {
                    self.events.push_back(Event::Painted);
                }
                self.send("Page.screencastFrameAck", json!({"sessionId": id}))?;
            }
            Some("Page.loadEventFired") => self.events.push_back(Event::Loaded),
            Some("Page.frameNavigated") => {
                let frame = &params["frame"];
                if frame["parentId"].is_null() && frame["unreachableUrl"].is_string() {
                    self.events.push_back(Event::Unreachable);
                }
            }
            // Nobody could close it. Doesn't confirm anything.
            Some("Page.javascriptDialogOpening") => {
                self.send("Page.handleJavaScriptDialog", json!({"accept": false}))?;
            }
            Some("Inspector.targetCrashed") => return Err("the page has crashed".into()),
            Some("Target.detachedFromTarget") => return Err("the page was closed".into()),
            Some(_) => {}
        }
        Ok(None)
    }
}

fn spawn(options: &Options) -> Result<Child> {
    let (width, height) = options.pixels;
    let mut command = Command::new(options.executable);
    command
        .arg("--headless")
        .arg(format!("--remote-debugging-port={}", options.devtools_port))
        .arg(format!("--user-data-dir={}", options.profile_dir.display()))
        .arg(format!("--window-size={width},{height}"))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--hide-scrollbars",
            "--mute-audio",
            "--disable-gpu",
            // Colored text edges would become noise
            "--disable-lcd-text",
            "--force-color-profile=srgb",
            // Guesses where a finger is going, and scrolls too far
            "--disable-features=ResamplingScrollEvents,ResamplingInputEvents",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--password-store=basic",
            "--use-mock-keychain",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = options.cache_dir {
        command
            .arg(format!("--disk-cache-dir={}", dir.display()))
            .arg(format!("--disk-cache-size={MAX_CACHE_BYTES}"));
    }
    let name = options.executable.display();
    command
        .spawn()
        .map_err(|error| format!("cannot start {name}: {error}").into())
}

/// Address of the WebSocket, without the protocol.
fn wait_for_address(process: &mut Child, port_file: &Path) -> Result<String> {
    let start = Instant::now();
    while start.elapsed() < START_TIMEOUT {
        if let Some(status) = process.try_wait()? {
            return Err(format!("the browser didn't start: {status}").into());
        }
        // Two lines, port and path. The file can be there before its content.
        let content = fs::read_to_string(port_file).unwrap_or_default();
        if let Some((port, path)) = content.split_once('\n')
            && !path.is_empty()
        {
            return Ok(format!("127.0.0.1:{port}{}", path.trim_end()));
        }
        sleep(Duration::from_millis(50));
    }
    Err("the browser took too long to start".into())
}
