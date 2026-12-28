//! Tests with a real browser. Need `PAPERPI_TEST_BROWSER`, the path of Chromium or Chrome.

use std::error::Error;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use paperpi::app::{self, Config};
use paperpi::browser::{Browser, Event, Options, Strip};
use paperpi::display::Display;
use paperpi::frame::Frame;
use paperpi::orientation::Point;
use paperpi::touch::Touch;
use rusty_waveshare_drivers::epd13in3k::Region;
use serde_json::json;
use tempfile::TempDir;

const DASHBOARD: &str = "<!doctype html><style>
    body { margin: 0; font: 20px sans-serif; }
    input { position: absolute; left: 100px; top: 200px; width: 24px; height: 24px; margin: 0; }
    button { position: absolute; left: 600px; top: 0; width: 200px; height: 60px; }
    #panel { position: absolute; left: 0; top: 300px; width: 960px; height: 380px; }
    #late { position: absolute; left: 800px; top: 200px; }
</style>
<input type=checkbox>
<button onclick=\"panel.style.background = 'black'\">Dark</button>
<div id=panel>Panel 1</div>
<div id=late></div>";

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

fn executable() -> PathBuf {
    std::env::var_os("PAPERPI_TEST_BROWSER")
        .expect("PAPERPI_TEST_BROWSER is not set")
        .into()
}

/// Serves the same page for every request.
fn serve(listener: TcpListener, page: String) -> String {
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let length = page.len();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\
                Content-Length: {length}\r\nConnection: close\r\n\r\n{page}"
            );
        }
    });
    url
}

fn serve_page(page: &str) -> String {
    serve(TcpListener::bind("127.0.0.1:0").unwrap(), page.into())
}

fn open(url: &str, profile: &TempDir) -> Browser {
    open_with_strip(url, None, profile)
}

fn open_with_strip(url: &str, strip: Option<Strip>, profile: &TempDir) -> Browser {
    Browser::start(&Options {
        executable: &executable(),
        url,
        profile_dir: profile.path().into(),
        cache_dir: None,
        pixels: (960, 680),
        scale: 1.0,
        extra_css: "",
        devtools_port: 0,
        strip,
    })
    .unwrap()
}

fn events_for(browser: &mut Browser, duration: Duration) -> Vec<Event> {
    let end = Instant::now() + duration;
    let mut events = vec![];
    while Instant::now() < end {
        events.extend(browser.next_event(Duration::from_millis(20)).unwrap());
    }
    events
}

fn wait_for(browser: &mut Browser, expected: Event) {
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        if browser.next_event(Duration::from_millis(20)).unwrap() == Some(expected) {
            return;
        }
    }
    panic!("no {expected:?}");
}

const fn at(x: f32, y: f32) -> Point {
    Point {
        x: x / 960.0,
        y: y / 680.0,
    }
}

#[derive(Debug)]
enum Refresh {
    Full,
    Partial(Region),
    Clear,
}

/// Checks that partial refreshes fit to what is shown, and tells about all of them.
struct TestDisplay {
    shown: Option<Frame>,
    refreshes: Sender<(Refresh, Frame)>,
}

impl Display for TestDisplay {
    fn full(&mut self, frame: &Frame) -> Result<()> {
        self.shown = Some(frame.clone());
        Ok(self.refreshes.send((Refresh::Full, frame.clone()))?)
    }

    fn partial(&mut self, old: &Frame, new: &Frame, region: Region) -> Result<()> {
        let mut frame = self
            .shown
            .take()
            .ok_or("partial refresh of an unknown picture")?;
        assert!(frame == *old, "partial refresh of another picture");
        frame.paste(&new.crop(region), region);
        assert!(frame == *new, "the region doesn't cover all changes");
        self.shown = Some(frame.clone());
        Ok(self.refreshes.send((Refresh::Partial(region), frame))?)
    }

    fn clear(&mut self) -> Result<()> {
        self.shown = None;
        // Nobody listens anymore if the test is over
        let _ = self.refreshes.send((Refresh::Clear, Frame::white()));
        Ok(())
    }

    fn sleep(&mut self) -> Result<()> {
        Ok(())
    }
}

/// The whole program with a simulated display and touch panel.
struct Dashboard {
    refreshes: Receiver<(Refresh, Frame)>,
    touches: Sender<Touch>,
    should_stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<Result<()>>>,
    state: TempDir,
}

impl Dashboard {
    fn start(page: &str, settings: serde_json::Value) -> Self {
        let state = tempfile::tempdir().unwrap();
        let mut config = json!({
            "url": serve_page(page),
            "browser": executable(),
            "stateDir": state.path(),
        });
        config
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        let config: Config = serde_json::from_value(config).unwrap();
        let (sender, refreshes) = channel();
        let (touches, receiver) = channel();
        let should_stop = Arc::new(AtomicBool::new(false));
        let stop = should_stop.clone();
        let display = TestDisplay {
            shown: None,
            refreshes: sender,
        };
        let thread = thread::spawn(move || app::run(&config, display, &receiver, &stop));
        Self {
            refreshes,
            touches,
            should_stop,
            thread: Some(thread),
            state,
        }
    }

    fn next(&self) -> (Refresh, Frame) {
        self.refreshes
            .recv_timeout(Duration::from_secs(30))
            .expect("no refresh")
    }

    fn next_partial(&self) -> Region {
        match self.next() {
            (Refresh::Partial(region), _) => region,
            (other, _) => panic!("{other:?}"),
        }
    }

    fn assert_quiet(&self, duration: Duration) {
        if let Ok((refresh, _)) = self.refreshes.recv_timeout(duration) {
            panic!("unexpected {refresh:?}");
        }
    }

    fn tap(&self, point: Point) {
        self.touches.send(Touch::Down(point)).unwrap();
        thread::sleep(Duration::from_millis(60));
        self.touches.send(Touch::Up).unwrap();
    }

    fn stop(mut self) {
        self.should_stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap().unwrap();
        let last = self.refreshes.try_iter().last();
        assert!(matches!(last, Some((Refresh::Clear, _))), "not cleared");
        // The next start doesn't wait
        assert!(!self.state.path().join("last-full-refresh.json").exists());
    }
}

#[test]
#[ignore = "needs a browser"]
fn a_tapped_checkbox_gets_one_small_partial_refresh() {
    let dashboard = Dashboard::start(DASHBOARD, json!({}));
    assert!(matches!(dashboard.next().0, Refresh::Full));
    dashboard.assert_quiet(Duration::from_secs(1));

    dashboard.tap(at(112.0, 212.0));
    let Region {
        x,
        y,
        width,
        height,
    } = dashboard.next_partial();
    assert!(
        x >= 88 && x + width <= 136 && y >= 190 && y + height <= 234,
        "{x} {y} {width} {height}"
    );
    dashboard.assert_quiet(Duration::from_secs(2));
    dashboard.stop();
}

#[test]
#[ignore = "needs a browser"]
fn a_changed_panel_covers_its_area() {
    let dashboard = Dashboard::start(DASHBOARD, json!({}));
    dashboard.next();
    dashboard.tap(at(700.0, 30.0));
    let (_, mut frame) = dashboard.next();
    // The button can be painted a moment before the panel
    while let Ok((_, next)) = dashboard.refreshes.recv_timeout(Duration::from_secs(1)) {
        frame = next;
    }
    assert_eq!(frame.to_gray().get_pixel(500, 600)[0], 0);
    dashboard.stop();
}

#[test]
#[ignore = "needs a browser"]
fn the_page_can_change_by_itself() {
    let script = "<script>setTimeout(() => late.textContent = 'New', 5000)</script>";
    let dashboard = Dashboard::start(&format!("{DASHBOARD}{script}"), json!({}));
    dashboard.next();
    let region = dashboard.next_partial();
    assert!(region.x >= 792 && region.width <= 80, "{region:?}");
    dashboard.stop();
}

#[test]
#[ignore = "needs a browser"]
fn touches_fit_to_a_rotated_and_scaled_page() {
    let page = "<!doctype html><style>body { margin: 0 }
        div { position: absolute; left: 340px; top: 480px; width: 100px; height: 100px }</style>
        <div onclick=\"this.style.background = 'black'\"></div>";
    // The page has 453 x 640 CSS pixels, so the div is at 510, 720 of 680 x 960 pixels
    let dashboard = Dashboard::start(page, json!({"rotation": 90, "scale": 1.5}));
    dashboard.next();
    // 585, 795 on the page. Turned clockwise, its left edge is at the top.
    dashboard.tap(at(960.0 - 795.0, 585.0));
    let Region {
        x,
        y,
        width,
        height,
    } = dashboard.next_partial();
    assert_eq!((y, height), (510, 150));
    assert!(
        x.abs_diff(960 - 870) <= 8 && width.abs_diff(150) <= 16,
        "{x} {width}"
    );
    dashboard.stop();
}

#[test]
#[ignore = "needs a browser"]
fn the_page_fits_into_the_area_of_a_small_touch_panel() {
    let page = "<!doctype html><style>body { margin: 0; background: black }
        div { position: absolute; right: 0; bottom: 0; width: 100px; height: 100px; background: black }</style>
        <div onclick=\"this.style.background = 'white'\"></div>";
    // The area is 720 x 544 pixels, in the middle at the bottom
    let touch = json!({"touch": {"calibration": [0.75, 0, 0.125, 0, 0.8, 0.2]}});
    let dashboard = Dashboard::start(page, touch);
    let picture = dashboard.next().1.to_gray();
    for (x, y, shade) in picture.enumerate_pixels() {
        assert_eq!(
            shade[0] == 0,
            (120..840).contains(&x) && y >= 136,
            "{x} {y}"
        );
    }
    dashboard.tap(at(480.0, 60.0)); // above the page
    dashboard.tap(at(790.0, 630.0));
    let Region {
        x,
        y,
        width,
        height,
    } = dashboard.next_partial();
    assert_eq!((x, y, width, height), (736, 580, 104, 100));
    dashboard.stop();
}

/// The page and the strip are in different windows, and both have to notice changes.
#[test]
#[ignore = "needs a browser"]
fn the_strip_shows_another_page() {
    let strip = "<!doctype html><body style='margin: 0; background: black'><script>
        onclick = () => document.body.style.background = 'white';
        setTimeout(() => document.body.innerHTML =
            '<div style=\"width: 80px; height: 40px; background: white\">', 8000);
    </script>";
    let page = "<!doctype html><style>div { position: absolute; left: 0; top: 0;
        width: 100px; height: 100px; background: black }</style>
        <div onclick=\"this.style.background = 'white'\"></div>";
    let dashboard = Dashboard::start(
        page,
        json!({
            "touch": {"calibration": [0.75, 0, 0.125, 0, 0.8, 0.2]},
            "strip": {"x": 8, "y": 4, "width": 944, "height": 100},
            "stripUrl": serve_page(strip),
        }),
    );
    let picture = dashboard.next().1.to_gray();
    for (x, y, shade) in picture.enumerate_pixels() {
        let is_strip = (8..952).contains(&x) && (4..104).contains(&y);
        let is_page = (120..220).contains(&x) && (136..236).contains(&y);
        assert_eq!(shade[0] == 0, is_strip || is_page, "{x} {y}");
    }

    dashboard.tap(at(480.0, 50.0)); // on the strip
    let of_strip = dashboard.next_partial();
    assert_eq!(of_strip, Region::new(8, 4, 80, 40));

    dashboard.tap(at(170.0, 186.0));
    let of_page = dashboard.next_partial();
    assert_eq!(of_page, Region::new(120, 136, 104, 100));
    dashboard.assert_quiet(Duration::from_secs(2));
    dashboard.stop();
}

#[test]
#[ignore = "needs a browser"]
fn the_strip_does_not_wait_for_the_page() {
    // Accepts connections, but never answers
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", silent.local_addr().unwrap());
    let strip = Strip {
        url: &serve_page("<!doctype html><body style='background: black'>"),
        pixels: (944, 100),
    };
    let profile = tempfile::tempdir().unwrap();
    let mut browser = open_with_strip(&url, Some(strip), &profile);
    wait_for(&mut browser, Event::StripPainted);
    events_for(&mut browser, Duration::from_millis(500));
    let picture = browser.strip_screenshot().unwrap().unwrap();
    assert_eq!(picture.dimensions(), (944, 100));
    assert_eq!(picture.get_pixel(500, 50)[0], 0);
    browser.screenshot().unwrap();
}

#[test]
#[ignore = "needs a browser"]
fn without_a_place_for_it_there_is_no_strip() {
    let black = serve_page("<!doctype html><body style='background: black'>");
    let dashboard = Dashboard::start("<!doctype html>", json!({"stripUrl": black}));
    assert!(dashboard.next().1 == Frame::white());
    dashboard.stop();
}

/// The service uses one, so that people can log in through it.
#[test]
#[ignore = "needs a browser"]
fn starts_with_a_fixed_devtools_port() {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dashboard = Dashboard::start(DASHBOARD, json!({"devtoolsPort": port}));
    assert!(matches!(dashboard.next().0, Refresh::Full));
    std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    dashboard.stop();
}

#[test]
#[ignore = "needs a browser"]
fn a_quiet_page_stays_quiet_also_after_a_screenshot() {
    let page = "<!doctype html><style>
        @keyframes blink { 50% { background: black } }
        div { width: 100px; height: 100px; animation: blink .5s infinite }</style>
        <div></div><input autofocus value=Cursor>";
    let profile = tempfile::tempdir().unwrap();
    let mut browser = open(&serve_page(page), &profile);
    wait_for(&mut browser, Event::Loaded);
    events_for(&mut browser, Duration::from_secs(1));
    let first = browser.screenshot().unwrap();
    assert_eq!(first.dimensions(), (960, 680));
    let events = events_for(&mut browser, Duration::from_secs(3));
    assert!(events.is_empty(), "{events:?}");
}

#[test]
#[ignore = "needs a browser"]
fn the_page_follows_a_swipe_of_any_speed() {
    // Each band has its own shade, to see how far the page was scrolled
    let bands: String = (0..100)
        .map(|band| {
            format!(
                "<div style='height: 100px; background: rgb({0} {0} {0})'></div>",
                band * 2
            )
        })
        .collect();
    let url = serve_page(&format!("<!doctype html><body style='margin: 0'>{bands}"));
    // Without a delay, it is like a swipe during which the browser was busy
    let swipes = [(1, 0), (2, 10), (4, 10), (20, 0), (20, 5), (20, 20)];
    thread::scope(|scope| {
        for swipes in swipes.chunks(2) {
            let url = &url;
            scope.spawn(move || {
                let profile = tempfile::tempdir().unwrap();
                let mut browser = open(url, &profile);
                wait_for(&mut browser, Event::Loaded);
                events_for(&mut browser, Duration::from_millis(500));
                // The second one starts where the first one ended
                let mut top = 0;
                for &(steps, delay_ms) in swipes {
                    browser.touch(Touch::Down(at(500.0, 600.0))).unwrap();
                    for step in 1..=steps {
                        let y = 600.0 - 400.0 * step as f32 / steps as f32;
                        browser.touch(Touch::Move(at(500.0, y))).unwrap();
                        events_for(&mut browser, Duration::from_millis(delay_ms));
                    }
                    browser.touch(Touch::Up).unwrap();
                    events_for(&mut browser, Duration::from_millis(1500));
                    let picture = browser.screenshot().unwrap();
                    let shade = |y| u32::from(picture.get_pixel(500, y)[0]);
                    let next_band = (0..200).find(|&y| shade(y) != shade(0)).unwrap();
                    let new_top = (shade(0) / 2 + 1) * 100 - next_band;
                    let scrolled = new_top - top;
                    println!("{steps} steps, {delay_ms} ms: {scrolled} px");
                    // The browser ignores the first few pixels, as they could be a tap
                    assert!((340..=410).contains(&scrolled), "{scrolled} px");
                    top = new_top;
                }
            });
        }
    });
}

#[test]
#[ignore = "needs a browser"]
fn links_to_new_tabs_open_in_the_same_one() {
    let page = "<!doctype html><body style='margin: 0'>
        <a target=_blank href='#there' style='display: block; height: 300px'>Link</a>
        <script>if (location.hash) document.body.style.background = 'black';
        onhashchange = () => document.body.style.background = 'black'</script>";
    let profile = tempfile::tempdir().unwrap();
    let mut browser = open(&serve_page(page), &profile);
    wait_for(&mut browser, Event::Loaded);
    events_for(&mut browser, Duration::from_millis(500));
    browser.touch(Touch::Down(at(100.0, 100.0))).unwrap();
    browser.touch(Touch::Up).unwrap();
    events_for(&mut browser, Duration::from_secs(1));
    assert_eq!(browser.screenshot().unwrap().get_pixel(900, 600)[0], 0);
}

#[test]
#[ignore = "needs a browser"]
fn an_unreachable_page_can_be_opened_later() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let profile = tempfile::tempdir().unwrap();
    let mut browser = open(&format!("http://{address}/"), &profile);
    wait_for(&mut browser, Event::Unreachable);
    events_for(&mut browser, Duration::from_millis(500));

    serve(
        TcpListener::bind(address).unwrap(),
        "<body style='background: black'>".into(),
    );
    browser.open_page().unwrap();
    wait_for(&mut browser, Event::Loaded);
    assert_eq!(browser.screenshot().unwrap().get_pixel(500, 500)[0], 0);
}

/// Changes must not get lost, no matter when they happen during a screenshot.
#[test]
#[ignore = "needs a browser"]
fn the_end_of_every_burst_of_changes_is_shown() {
    const BURSTS: u32 = 8;
    let page = "<!doctype html><style>body { margin: 0 }
        div { position: absolute; width: 80px; height: 80px }</style>
        <div id=noise></div>
        <script>
        const sleep = ms => new Promise(done => setTimeout(done, ms));
        (async () => {
            await sleep(4000);
            for (let burst = 0; burst < 8; burst++) {
                for (let i = 0; i < 12; i++) {
                    noise.style.background = i % 2 ? 'white' : 'black';
                    await sleep(Math.random() * 120);
                }
                noise.style.background = 'white';
                const mark = document.createElement('div');
                mark.style = `background: black; top: 600px; left: ${burst * 100}px`;
                document.body.append(mark);
                await sleep(1500);
            }
        })();
        </script>";
    let limits = json!({"refresh": {"pagePartials": 1000, "cleanUpAfter": 1000}});
    let dashboard = Dashboard::start(page, limits);
    let mut seen = vec![];
    while seen.last() != Some(&BURSTS) {
        let picture = dashboard.next().1.to_gray();
        let is_black = |x, y| picture.get_pixel(x, y)[0] == 0;
        let marks = (0..BURSTS)
            .filter(|burst| is_black(burst * 100 + 40, 640))
            .count() as u32;
        if marks > 0 && !is_black(40, 40) {
            seen.push(marks);
        }
    }
    seen.dedup();
    assert_eq!(seen, (1..=BURSTS).collect::<Vec<_>>());
    dashboard.assert_quiet(Duration::from_secs(1));
    dashboard.stop();
}

#[test]
#[ignore = "needs a browser"]
fn stopping_is_not_an_error() {
    let state = tempfile::tempdir().unwrap();
    let config = state.path().join("config.json");
    let settings = json!({
        "url": serve_page(DASHBOARD),
        "browser": executable(),
        "stateDir": state.path(),
    });
    std::fs::write(&config, settings.to_string()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_paperpi"))
        .args(["run", "--png"])
        .arg(state.path().join("png"))
        .arg(&config)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(output.any(|line| line.unwrap().contains("The page is loaded")));
    thread::sleep(Duration::from_secs(2));
    let id = child.id().to_string();
    assert!(Command::new("kill").arg(id).status().unwrap().success());
    // Otherwise its output can block it
    thread::spawn(move || output.for_each(drop));
    let result = child.wait_with_output().unwrap();
    let errors = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{errors}");
}
