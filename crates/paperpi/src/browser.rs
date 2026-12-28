//! Controls a headless Chromium through its DevTools protocol.

use std::collections::VecDeque;
use std::error::Error;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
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
/// To explain why the browser didn't start.
const MAX_MESSAGES: usize = 20;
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
    pub strip: Option<Strip<'a>>,
}

/// A second page, which gets no touches.
pub struct Strip<'a> {
    pub url: &'a str,
    /// Size of a screenshot.
    pub pixels: (u32, u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Loaded,
    /// The page may look different now.
    Painted,
    /// The page couldn't be loaded.
    Unreachable,
    /// The strip may look different now.
    StripPainted,
    /// The strip couldn't be loaded.
    StripUnreachable,
}

pub struct Browser {
    process: Process,
    socket: WebSocket<TcpStream>,
    last_id: u64,
    events: VecDeque<Event>,
    page: Page,
    strip: Option<Page>,
}

#[derive(Default)]
struct Page {
    session: String,
    url: String,
    /// In CSS pixels
    size: (f32, f32),
    /// A screenshot is being taken, which paints the page once.
    ignores_paint: bool,
    /// Request to open the page, until the website answers.
    opening: Option<u64>,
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
        fs::create_dir_all(&options.profile_dir)?;
        let mut process = Process(spawn(options)?);
        let address = wait_for_address(&mut process.0)?;
        let stream = TcpStream::connect(address.split('/').next().unwrap_or_default())?;
        stream.set_nodelay(true)?;
        let (socket, _) = tungstenite::client(format!("ws://{address}"), stream)
            .map_err(|error| format!("cannot connect to the browser: {error}"))?;

        let mut browser = Self {
            process,
            socket,
            last_id: 0,
            events: VecDeque::new(),
            page: Page::default(),
            strip: None,
        };
        if let Some(strip) = &options.strip {
            let page = browser.add_page(strip.url, strip.pixels, 1.0)?;
            let session = page.session.clone();
            browser.strip = Some(page);
            browser.set_up(&session, PAGE_CSS)?;
            browser.open_strip()?;
        }
        browser.page = browser.add_page(options.url, options.pixels, options.scale)?;
        let session = browser.page.session.clone();
        browser.set_up(&session, &format!("{PAGE_CSS}\n{}", options.extra_css))?;
        browser.open_page()?;
        Ok(browser)
    }

    fn add_page(&mut self, url: &str, pixels: (u32, u32), scale: f32) -> Result<Page> {
        // Only the front page of a window is painted
        let target = self.call(
            "",
            "Target.createTarget",
            json!({"url": "about:blank", "newWindow": true}),
        )?;
        let attached = self.call(
            "",
            "Target.attachToTarget",
            json!({"targetId": target["targetId"], "flatten": true}),
        )?;
        let session = attached["sessionId"].as_str().ok_or("got no session")?;
        let size = (pixels.0 as f32 / scale, pixels.1 as f32 / scale);
        self.call(
            session,
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": size.0.round() as u32,
                "height": size.1.round() as u32,
                "deviceScaleFactor": scale,
                "mobile": false,
            }),
        )?;
        Ok(Page {
            session: session.into(),
            url: url.into(),
            size,
            ignores_paint: false,
            opening: None,
        })
    }

    fn set_up(&mut self, session: &str, css: &str) -> Result<()> {
        let css = serde_json::to_string(css)?;
        self.call(session, "Page.enable", json!({}))?;
        self.call(session, "Inspector.enable", json!({}))?;
        self.call(
            session,
            "Emulation.setTouchEmulationEnabled",
            json!({"enabled": true}),
        )?;
        self.call(
            session,
            "Emulation.setEmulatedMedia",
            json!({"features": [
                {"name": "prefers-reduced-motion", "value": "reduce"},
                {"name": "prefers-color-scheme", "value": "light"},
            ]}),
        )?;
        self.call(
            session,
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": format!("{{ const CSS = {css};\n{PAGE_SCRIPT} }}")}),
        )?;
        // Only tells when something was painted, so the pictures can be tiny.
        self.call(
            session,
            "Page.startScreencast",
            json!({"format": "jpeg", "quality": 1, "maxWidth": 32, "maxHeight": 32}),
        )?;
        Ok(())
    }

    /// Opens the configured page, or loads it again. Doesn't wait, as a website that never
    /// answers would hold up the strip, too.
    pub fn open_page(&mut self) -> Result<()> {
        let (session, url) = (self.page.session.clone(), self.page.url.clone());
        self.page.opening = Some(self.send(&session, "Page.navigate", json!({"url": url}))?);
        Ok(())
    }

    /// Opens the page of the strip, or loads it again.
    pub fn open_strip(&mut self) -> Result<()> {
        let Some(strip) = &self.strip else {
            return Ok(());
        };
        let (session, url) = (strip.session.clone(), strip.url.clone());
        let id = self.send(&session, "Page.navigate", json!({"url": url}))?;
        if let Some(strip) = &mut self.strip {
            strip.opening = Some(id);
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
        self.page.ignores_paint = true;
        let session = self.page.session.clone();
        let result = self.capture(&session);
        self.page.ignores_paint = false;
        result
    }

    /// `None` without a strip.
    pub fn strip_screenshot(&mut self) -> Result<Option<GrayImage>> {
        let Some(strip) = &mut self.strip else {
            return Ok(None);
        };
        strip.ignores_paint = true;
        let session = strip.session.clone();
        let result = self.capture(&session);
        if let Some(strip) = &mut self.strip {
            strip.ignores_paint = false;
        }
        result.map(Some)
    }

    fn capture(&mut self, session: &str) -> Result<GrayImage> {
        let result = self.call(
            session,
            "Page.captureScreenshot",
            json!({"format": "png", "optimizeForSpeed": true}),
        )?;
        let png = BASE64_STANDARD.decode(result["data"].as_str().ok_or("got no screenshot")?)?;
        Ok(image::load_from_memory_with_format(&png, ImageFormat::Png)?.into_luma8())
    }

    /// Passes a touch on, with its position on the page.
    pub fn touch(&mut self, touch: Touch) -> Result<()> {
        let (width, height) = self.page.size;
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
        let session = self.page.session.clone();
        self.send(
            &session,
            "Input.dispatchTouchEvent",
            json!({"type": kind, "touchPoints": points, "timestamp": time.as_secs_f64()}),
        )?;
        Ok(())
    }

    /// To a page, or to the browser itself if the session is empty.
    fn send(&mut self, session: &str, method: &str, params: Value) -> Result<u64> {
        self.last_id += 1;
        let mut message = json!({"id": self.last_id, "method": method, "params": params});
        if !session.is_empty() {
            message["sessionId"] = session.into();
        }
        self.socket.send(Message::text(message.to_string()))?;
        Ok(self.last_id)
    }

    fn call(&mut self, session: &str, method: &str, params: Value) -> Result<Value> {
        let id = self.send(session, method, params)?;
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
            // Interrupted by signals on Linux, for example the one to stop
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(format!("lost the browser: {error}").into()),
        };
        if let Some(id) = message["id"].as_u64() {
            let is_taken = self.takes_opened(id, &message)?;
            return Ok((!is_taken).then_some(message));
        }
        let params = &message["params"];
        let session = message["sessionId"].as_str().unwrap_or_default();
        let strip = self.strip.as_mut().filter(|strip| strip.session == session);
        let is_strip = strip.is_some();
        match message["method"].as_str() {
            Some("Page.screencastFrame") => {
                let id = params["sessionId"].clone();
                let page = strip.unwrap_or(&mut self.page);
                if !std::mem::take(&mut page.ignores_paint) {
                    self.events.push_back(if is_strip {
                        Event::StripPainted
                    } else {
                        Event::Painted
                    });
                }
                self.send(session, "Page.screencastFrameAck", json!({"sessionId": id}))?;
            }
            Some("Page.loadEventFired") if !is_strip => self.events.push_back(Event::Loaded),
            Some("Page.frameNavigated") => {
                let frame = &params["frame"];
                if frame["parentId"].is_null() && frame["unreachableUrl"].is_string() {
                    self.events.push_back(if is_strip {
                        Event::StripUnreachable
                    } else {
                        Event::Unreachable
                    });
                }
            }
            // Nobody could close it. Doesn't confirm anything.
            Some("Page.javascriptDialogOpening") => {
                self.send(
                    session,
                    "Page.handleJavaScriptDialog",
                    json!({"accept": false}),
                )?;
            }
            Some("Inspector.targetCrashed") => return Err("the page has crashed".into()),
            Some("Target.detachedFromTarget") => return Err("the page was closed".into()),
            _ => {}
        }
        Ok(None)
    }

    /// Whether the answer belongs to a request to open a page.
    fn takes_opened(&mut self, id: u64, answer: &Value) -> Result<bool> {
        let pages = [
            (Some(&mut self.page), Event::Unreachable),
            (self.strip.as_mut(), Event::StripUnreachable),
        ];
        for (page, unreachable) in pages {
            let Some(page) = page.filter(|page| page.opening == Some(id)) else {
                continue;
            };
            page.opening = None;
            let url = &page.url;
            if let Some(error) = answer.get("error") {
                return Err(format!("cannot open {url}: {error}").into());
            }
            if let Some(error) = answer["result"]["errorText"].as_str() {
                eprintln!("Cannot open {url}: {error}");
                self.events.push_back(unreachable);
            }
            return Ok(true);
        }
        Ok(false)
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
        .stderr(Stdio::piped());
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

/// Address of the WebSocket, without the protocol. The browser prints it once it is ready.
fn wait_for_address(process: &mut Child) -> Result<String> {
    let output = BufReader::new(process.stderr.take().ok_or("the browser has no output")?);
    let (sender, lines) = channel();
    thread::spawn(move || {
        // Reads on after the start, or the browser would block once the pipe is full
        for line in output.split(b'\n').map_while(io::Result::ok) {
            let _ = sender.send(String::from_utf8_lossy(&line).into_owned());
        }
    });

    let deadline = Instant::now() + START_TIMEOUT;
    let mut messages = VecDeque::new();
    let problem = loop {
        match lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(line) => {
                if let Some((_, address)) = line.split_once("DevTools listening on ws://") {
                    return Ok(address.trim_end().into());
                }
                messages.push_back(line);
                if messages.len() > MAX_MESSAGES {
                    messages.pop_front();
                }
            }
            Err(RecvTimeoutError::Timeout) => break "took too long to start",
            Err(RecvTimeoutError::Disconnected) => break "didn't start",
        }
    };
    let messages = messages.make_contiguous().join("\n");
    Err(format!("the browser {problem}. Its last messages:\n{messages}").into())
}
