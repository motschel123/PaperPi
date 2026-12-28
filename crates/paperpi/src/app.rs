//! Connects the browser, the touch panel and the display.

use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use image::{GrayImage, Luma, imageops};
use serde::Deserialize;

use crate::browser::{Browser, Event, Options, Strip};
use crate::calibration::{Area, Calibration, Margins};
use crate::display::{Display, Worker};
use crate::frame::Frame;
use crate::last_refresh::LastRefresh;
use crate::orientation::{Point, Rotation};
use crate::schedule::{Job, Limits, Schedule};
use crate::touch::{self, Touch};

/// Wait for touches and events this long.
const TICK: Duration = Duration::from_millis(20);
/// A page is done painting once nothing happens for this long.
const SETTLE_TIME: Duration = Duration::from_millis(250);
/// Take a screenshot at the latest after this, if a page never stops painting.
const MAX_SETTLE_TIME: Duration = Duration::from_secs(2);
/// Many pages only fetch their content after loading. The first picture gets a full
/// refresh, so it should be complete.
const LOAD_SETTLE_TIME: Duration = Duration::from_secs(2);
const LOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// Look for changes this often even if the browser doesn't tell about any.
const CHECK_INTERVAL: Duration = Duration::from_secs(60);
const RELOAD_DELAY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Config {
    pub url: String,
    /// Chromium, or a browser based on it.
    pub browser: PathBuf,
    /// Keeps logins and the time of the last refresh.
    pub state_dir: PathBuf,
    /// Files that the browser can load again. Belongs in memory, to protect the SD card.
    #[serde(default)]
    pub cache_dir: Option<PathBuf>,
    /// Clockwise, in degrees.
    #[serde(default)]
    pub rotation: Rotation,
    /// Makes everything on the page larger or smaller.
    #[serde(default = "default_scale")]
    pub scale: f32,
    #[serde(default)]
    pub extra_css: String,
    /// Port on this computer to control the browser, for example to log in. Any if 0.
    #[serde(default)]
    pub devtools_port: u16,
    #[serde(default)]
    pub touch: touch::Settings,
    /// The part above the touch panel that can be seen. Uses the result of `paperpi calibrate`
    /// if not set.
    #[serde(default)]
    pub strip: Option<Area>,
    /// Page to show in the strip. Stays white if not set.
    #[serde(default)]
    pub strip_url: Option<String>,
    #[serde(default)]
    pub refresh: Limits,
}

impl Config {
    /// From the settings, or else the last `paperpi calibrate`.
    pub fn calibration(&self) -> Result<Calibration, Box<dyn Error + Send + Sync>> {
        Ok(match self.touch.calibration {
            Some(calibration) => calibration,
            None => Calibration::load(&self.state_dir)?.unwrap_or_default(),
        })
    }

    /// The part of the display that shows the page: where it can be seen and touched.
    fn area(&self) -> Result<Area, Box<dyn Error + Send + Sync>> {
        let margins = match self.touch.margins {
            Some(margins) => margins,
            None => Margins::load(&self.state_dir)?.unwrap_or_default(),
        };
        self.calibration()?
            .area(self.rotation)?
            .without(margins, self.rotation)
    }

    /// The part above the touch panel, if there is one and a page for it.
    fn strip(&self) -> Result<Option<(Area, &str)>, Box<dyn Error + Send + Sync>> {
        let Some(url) = &self.strip_url else {
            return Ok(None);
        };
        let area = match self.strip {
            Some(area) => Some(area),
            None => Area::load_strip(&self.state_dir)?,
        };
        Ok(area.map(|area| (area, url.as_str())))
    }
}

fn default_scale() -> f32 {
    1.0
}

/// Runs until `should_stop`, or until something fails. Leaves the display without power,
/// and white unless something failed.
pub fn run(
    config: &Config,
    display: impl Display + 'static,
    touches: &Receiver<Touch>,
    should_stop: &AtomicBool,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    if !(0.25..=8.0).contains(&config.scale) {
        return Err(format!("scale is 0.25 to 8, not {}", config.scale).into());
    }
    std::fs::create_dir_all(&config.state_dir)?;
    let area = config.area()?;
    println!("Page area: {area}");
    let strip = config.strip()?;
    if let Some((area, _)) = strip {
        println!("Strip: {area}");
    }
    let mut finger = Finger::new(config.rotation, area);
    let last_refresh = LastRefresh::new(&config.state_dir);
    let start = Instant::now();
    let since_refresh = last_refresh.elapsed()?;
    let interval = Duration::from_secs(config.refresh.full_interval_secs);
    if let Some(wait) = since_refresh.and_then(|elapsed| interval.checked_sub(elapsed)) {
        println!("The panel needs a break of {} more seconds", wait.as_secs());
    }
    let mut schedule = Schedule::new(config.refresh.clone(), since_refresh);
    let worker = Worker::new(display);
    let mut browser = Browser::start(&Options {
        executable: &config.browser,
        url: &config.url,
        profile_dir: config.state_dir.join("browser"),
        cache_dir: config.cache_dir.as_deref(),
        pixels: (area.width, area.height),
        scale: config.scale,
        extra_css: &config.extra_css,
        devtools_port: config.devtools_port,
        strip: strip.map(|(area, url)| Strip {
            url,
            pixels: (area.width, area.height),
        }),
    })?;
    let mut watch = Watch::new(start.elapsed());
    let mut reload_at = None;
    let mut reload_strip_at = None;
    // Kept, as a second screenshot would delay the answer to a touch
    let mut strip_picture = None;

    while !should_stop.load(Ordering::Relaxed) {
        if let Some(event) = browser.next_event(TICK)? {
            let now = start.elapsed();
            match event {
                Event::Painted => watch.painted(now),
                Event::Loaded => {
                    println!("The page is loaded");
                    watch.loaded(now);
                }
                Event::Unreachable => reload_at = Some(now + RELOAD_DELAY),
                Event::StripPainted => {
                    strip_picture = None;
                    watch.painted(now);
                }
                Event::StripUnreachable => reload_strip_at = Some(now + RELOAD_DELAY),
            }
        }
        for touch in touches.try_iter() {
            if let Some(touch) = finger.on_page(touch) {
                schedule.touched(start.elapsed());
                browser.touch(touch)?;
            }
        }
        if reload_at.is_some_and(|at| start.elapsed() >= at) {
            reload_at = None;
            browser.open_page()?;
        }
        if reload_strip_at.is_some_and(|at| start.elapsed() >= at) {
            reload_strip_at = None;
            browser.open_strip()?;
        }

        if watch.is_due(start.elapsed()) {
            // Before the screenshot, so that a change during it counts for the next one
            watch.checked(start.elapsed());
            if strip_picture.is_none() {
                strip_picture = browser.strip_screenshot()?;
            }
            let page = browser.screenshot()?;
            let mut parts = vec![];
            if let (Some((area, _)), Some(picture)) = (strip, &strip_picture) {
                parts.push((picture, area));
            }
            parts.push((&page, area));
            let panel = compose(&parts, config.rotation);
            schedule.page_shows(start.elapsed(), Frame::from_gray(&panel)?);
        }

        if let Some(job) = worker.finished()? {
            if matches!(job, Job::Full(_)) {
                last_refresh.is_now()?;
            }
            schedule.done(start.elapsed(), &job);
        }
        if let Some(job) = schedule.next_job(start.elapsed()) {
            match &job {
                Job::Full(_) => {
                    println!("Full refresh");
                    // Also before it, in case the program doesn't see the end
                    last_refresh.is_now()?;
                }
                Job::Partial { region, .. } => {
                    println!(
                        "Partial refresh of {} x {} pixels",
                        region.width, region.height
                    );
                }
                Job::Sleep | Job::Clear => {}
            }
            worker.start(job)?;
        }
    }
    // Without a last refresh, the display is white already
    if last_refresh.elapsed()?.is_some() {
        println!("Clearing the display");
        worker.clear()?;
        // The next start shows the page right away
        last_refresh.forget()?;
    }
    Ok(())
}

/// Puts each picture into its area, later ones on top. The rest of the display stays white.
fn compose(parts: &[(&GrayImage, Area)], rotation: Rotation) -> GrayImage {
    let (width, height) = rotation.page_size();
    let mut picture = GrayImage::from_pixel(width, height, Luma([255]));
    for (part, area) in parts {
        imageops::replace(&mut picture, *part, area.x.into(), area.y.into());
    }
    rotation.page_to_panel(picture)
}

/// Turns touches on the display into touches on the page.
struct Finger {
    rotation: Rotation,
    area: Area,
    is_on_page: bool,
}

impl Finger {
    /// Touches this far outside still count, as a share of the size of the page.
    const TOLERANCE: f32 = 0.02;

    fn new(rotation: Rotation, area: Area) -> Self {
        Self {
            rotation,
            area,
            is_on_page: false,
        }
    }

    /// `None` for a touch that started outside of the page.
    fn on_page(&mut self, touch: Touch) -> Option<Touch> {
        let position = |point| {
            let (width, height) = self.rotation.page_size();
            let Point { x, y } = self.rotation.panel_to_page(point);
            Point {
                x: (x * width as f32 - self.area.x as f32) / self.area.width as f32,
                y: (y * height as f32 - self.area.y as f32) / self.area.height as f32,
            }
        };
        let clamp = |Point { x, y }| Point {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
        };
        match touch {
            Touch::Down(point) => {
                let on_page = position(point);
                let page = -Self::TOLERANCE..=1.0 + Self::TOLERANCE;
                self.is_on_page = page.contains(&on_page.x) && page.contains(&on_page.y);
                self.is_on_page.then(|| Touch::Down(clamp(on_page)))
            }
            Touch::Move(point) => self.is_on_page.then(|| Touch::Move(clamp(position(point)))),
            Touch::Up => std::mem::take(&mut self.is_on_page).then_some(Touch::Up),
        }
    }
}

/// Decides when to take a screenshot.
struct Watch {
    is_loaded: bool,
    first_paint: Option<Duration>,
    /// No screenshot before this.
    settled_at: Duration,
    last_check: Duration,
}

impl Watch {
    /// `now` is when the browser started to load the page.
    fn new(now: Duration) -> Self {
        Self {
            is_loaded: false,
            first_paint: Some(now),
            settled_at: now + LOAD_TIMEOUT,
            last_check: now,
        }
    }

    fn loaded(&mut self, now: Duration) {
        if !self.is_loaded {
            self.is_loaded = true;
            self.first_paint = Some(now);
            self.settled_at = now + LOAD_SETTLE_TIME;
        }
    }

    fn painted(&mut self, now: Duration) {
        if self.is_loaded {
            let first = *self.first_paint.get_or_insert(now);
            let settled = (now + SETTLE_TIME).min(first + MAX_SETTLE_TIME);
            self.settled_at = self.settled_at.max(settled);
        }
    }

    fn is_due(&self, now: Duration) -> bool {
        now >= self.settled_at
            && (self.first_paint.is_some() || now >= self.last_check + CHECK_INTERVAL)
    }

    fn checked(&mut self, now: Duration) {
        self.is_loaded = true;
        self.first_paint = None;
        self.last_check = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn loaded() -> Watch {
        let mut watch = Watch::new(ms(0));
        watch.loaded(ms(1_000));
        assert!(!watch.is_due(ms(2_999)));
        assert!(watch.is_due(ms(3_000)));
        watch.checked(ms(3_000));
        watch
    }

    const AREA: Area = Area {
        x: 120,
        y: 136,
        width: 720,
        height: 544,
    };

    #[test]
    fn the_page_only_covers_its_area() {
        let page = GrayImage::from_pixel(720, 544, Luma([0]));
        let picture = compose(&[(&page, AREA)], Rotation::None);
        assert_eq!(picture.dimensions(), (960, 680));
        for (x, y, shade) in picture.enumerate_pixels() {
            let is_inside = (120..840).contains(&x) && y >= 136;
            assert_eq!(shade[0] == 0, is_inside, "{x} {y}");
        }
    }

    #[test]
    fn touches_outside_of_the_page_are_ignored() {
        let at = |x: f32, y: f32| Point {
            x: x / 960.0,
            y: y / 680.0,
        };
        let mut finger = Finger::new(Rotation::None, AREA);
        let Some(Touch::Down(point)) = finger.on_page(Touch::Down(at(480.0, 408.0))) else {
            panic!("not on the page");
        };
        assert!((point.x - 0.5).abs() < 1e-5 && (point.y - 0.5).abs() < 1e-5);
        // A swipe can leave the page
        let end = finger.on_page(Touch::Move(at(480.0, 50.0)));
        assert!(matches!(end, Some(Touch::Move(Point { y: 0.0, .. }))));
        assert_eq!(finger.on_page(Touch::Up), Some(Touch::Up));

        for touch in [
            Touch::Down(at(480.0, 50.0)),
            Touch::Move(at(480.0, 408.0)),
            Touch::Up,
        ] {
            assert_eq!(finger.on_page(touch), None);
        }
    }

    #[test]
    fn waits_for_the_page_to_load() {
        let mut watch = Watch::new(ms(0));
        watch.painted(ms(100));
        assert!(!watch.is_due(ms(30_000)));
        assert!(
            watch.is_due(ms(60_000)),
            "a page that never finishes loading"
        );
    }

    #[test]
    fn waits_until_painting_stops() {
        let mut watch = loaded();
        assert!(!watch.is_due(ms(10_000)));
        watch.painted(ms(10_000));
        watch.painted(ms(10_200));
        assert!(!watch.is_due(ms(10_300)));
        assert!(watch.is_due(ms(10_450)));
    }

    #[test]
    fn does_not_wait_forever() {
        let mut watch = loaded();
        for at in (10_000..12_000).step_by(100) {
            watch.painted(ms(at));
            assert!(!watch.is_due(ms(at)));
        }
        assert!(watch.is_due(ms(12_000)));
    }

    #[test]
    fn checks_now_and_then_without_a_paint() {
        let watch = loaded();
        assert!(!watch.is_due(ms(62_999)));
        assert!(watch.is_due(ms(63_000)));
    }
}
