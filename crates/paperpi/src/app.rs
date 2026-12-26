//! Connects the browser, the touch panel and the display.

use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::browser::{Browser, Event, Options};
use crate::display::{Display, Worker};
use crate::frame::Frame;
use crate::last_refresh::LastRefresh;
use crate::orientation::Rotation;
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
    #[serde(default)]
    pub refresh: Limits,
}

fn default_scale() -> f32 {
    1.0
}

/// Runs until `should_stop`, or until something fails. Leaves the display without power.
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
    let last_refresh = LastRefresh::new(&config.state_dir);
    let start = Instant::now();
    let mut schedule = Schedule::new(config.refresh.clone(), last_refresh.elapsed()?);
    let worker = Worker::new(display);
    let mut browser = Browser::start(&Options {
        executable: &config.browser,
        url: &config.url,
        profile_dir: config.state_dir.join("browser"),
        cache_dir: config.cache_dir.as_deref(),
        pixels: config.rotation.page_size(),
        scale: config.scale,
        extra_css: &config.extra_css,
        devtools_port: config.devtools_port,
    })?;
    let mut watch = Watch::new(start.elapsed());
    let mut reload_at = None;

    while !should_stop.load(Ordering::Relaxed) {
        if let Some(event) = browser.next_event(TICK)? {
            let now = start.elapsed();
            match event {
                Event::Painted => watch.painted(now),
                Event::Loaded => watch.loaded(now),
                Event::Unreachable => reload_at = Some(now + RELOAD_DELAY),
            }
        }
        for touch in touches.try_iter() {
            schedule.touched(start.elapsed());
            browser.touch(match touch {
                Touch::Down(point) => Touch::Down(config.rotation.panel_to_page(point)),
                Touch::Move(point) => Touch::Move(config.rotation.panel_to_page(point)),
                Touch::Up => Touch::Up,
            })?;
        }
        if reload_at.is_some_and(|at| start.elapsed() >= at) {
            reload_at = None;
            browser.open_page()?;
        }

        if watch.is_due(start.elapsed()) {
            // Before the screenshot, so that a change during it counts for the next one
            watch.checked(start.elapsed());
            let panel = config.rotation.page_to_panel(browser.screenshot()?);
            schedule.page_shows(start.elapsed(), Frame::from_gray(&panel)?);
        }

        if let Some(job) = worker.finished()? {
            if matches!(job, Job::Full(_)) {
                last_refresh.is_now()?;
            }
            schedule.done(start.elapsed(), &job);
        }
        if let Some(job) = schedule.next_job(start.elapsed()) {
            if matches!(job, Job::Full(_)) {
                // Also before it, in case the program doesn't see the end
                last_refresh.is_now()?;
            }
            worker.start(job)?;
        }
    }
    Ok(())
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
