//! Where frames are shown: on the panel, or in PNG files for tests.

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};

use rusty_waveshare_drivers::epd13in3k::Region;

use crate::frame::Frame;
use crate::schedule::Job;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

pub trait Display: Send {
    fn full(&mut self, frame: &Frame) -> Result<()>;
    /// `old` is what the display shows now, also after `sleep`.
    fn partial(&mut self, old: &Frame, new: &Frame, region: Region) -> Result<()>;
    /// Turns everything white.
    fn clear(&mut self) -> Result<()>;
    /// Cuts the power. Does nothing if it is off already.
    fn sleep(&mut self) -> Result<()>;
}

/// Runs jobs in the background, as a full refresh takes about 10 seconds.
///
/// Cuts the power of the display when dropped.
pub struct Worker {
    jobs: Option<Sender<Job>>,
    results: Receiver<Result<Job>>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn new(mut display: impl Display + 'static) -> Self {
        let (jobs, next_jobs) = channel::<Job>();
        let (finished, results) = channel();
        let thread = thread::spawn(move || {
            for job in next_jobs {
                let result = match &job {
                    Job::Full(frame) => display.full(frame),
                    Job::Partial { old, new, region } => display.partial(old, new, *region),
                    Job::Sleep => display.sleep(),
                    Job::Clear => display.clear(),
                };
                let has_failed = result.is_err();
                if finished.send(result.map(|()| job)).is_err() || has_failed {
                    break;
                }
            }
            if let Err(error) = display.sleep() {
                eprintln!("The display may still have power: {error}");
            }
        });
        Self {
            jobs: Some(jobs),
            results,
            thread: Some(thread),
        }
    }

    pub fn start(&self, job: Job) -> Result<()> {
        let jobs = self.jobs.as_ref().ok_or("the display is closed")?;
        jobs.send(job).map_err(|_| "the display has stopped".into())
    }

    /// A job that is done by now, if any.
    pub fn finished(&self) -> Result<Option<Job>> {
        self.results.try_recv().ok().transpose()
    }

    /// Turns the display white, once all other jobs are done.
    pub fn clear(self) -> Result<()> {
        self.start(Job::Clear)?;
        while self.results.recv()?? != Job::Clear {}
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Simulates the panel. Writes what it shows to `current.png`, and one numbered file for
/// each refresh.
pub struct PngFiles {
    dir: PathBuf,
    shown: Option<Frame>,
    count: usize,
}

impl PngFiles {
    pub fn new(dir: PathBuf) -> std::io::Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            shown: None,
            count: 0,
        })
    }

    fn store(&mut self, kind: &str, frame: Frame) -> Result<()> {
        self.count += 1;
        let path = self.dir.join(format!("{:04}-{kind}.png", self.count));
        frame.to_gray().save(&path)?;
        // Readers never see half a file
        let new = self.dir.join("new.png");
        fs::copy(&path, &new)?;
        fs::rename(new, self.dir.join("current.png"))?;
        println!("{}", path.display());
        self.shown = Some(frame);
        Ok(())
    }
}

impl Display for PngFiles {
    fn full(&mut self, frame: &Frame) -> Result<()> {
        self.store("full", frame.clone())
    }

    fn partial(&mut self, old: &Frame, new: &Frame, region: Region) -> Result<()> {
        if self.shown.as_ref() != Some(old) {
            return Err("the partial refresh is based on another picture".into());
        }
        let mut frame = old.clone();
        frame.paste(&new.crop(region), region);
        let Region {
            x,
            y,
            width,
            height,
        } = region;
        self.store(&format!("partial-{width}x{height}+{x}+{y}"), frame)
    }

    fn clear(&mut self) -> Result<()> {
        self.store("clear", Frame::white())
    }

    fn sleep(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub use panel::{Panel, power_off};

#[cfg(target_os = "linux")]
mod panel {
    use std::thread::sleep;
    use std::time::Duration;

    use rusty_waveshare_drivers::epd13in3k::Region;
    use rusty_waveshare_drivers::rpi::{Hat, HatConfig};

    use super::{Display, Result};
    use crate::frame::Frame;

    /// A full refresh takes about 5 seconds.
    const BUSY_TIMEOUT_MS: u32 = 30_000;
    /// The panel needs this long in deep sleep before its power is cut.
    const POWER_OFF_DELAY: Duration = Duration::from_secs(2);

    /// The e-paper panel.
    #[derive(Default)]
    pub struct Panel {
        /// `None` without power.
        hat: Option<Hat>,
        /// The controller is set up for partial refreshes, and knows the shown picture.
        is_ready_for_partial: bool,
    }

    impl Panel {
        fn hat(&mut self) -> Result<&mut Hat> {
            if self.hat.is_none() {
                let mut hat = Hat::open(&HatConfig::default())?;
                hat.epd.settings.busy_timeout_ms = Some(BUSY_TIMEOUT_MS);
                self.hat = Some(hat);
            }
            Ok(self.hat.as_mut().expect("it was just opened"))
        }
    }

    /// Cuts the power of a panel that another program left on. Its picture stays.
    pub fn power_off() -> Result<()> {
        let mut panel = Panel::default();
        // Sleep needs a controller in a known state
        let initialized = panel.hat()?.epd.init();
        panel.sleep()?;
        Ok(initialized?)
    }

    impl Display for Panel {
        fn full(&mut self, frame: &Frame) -> Result<()> {
            self.is_ready_for_partial = false;
            let epd = &mut self.hat()?.epd;
            // The waveform was tuned on a panel that starts out white.
            epd.init()?;
            epd.clear()?;
            epd.init_gray4()?;
            epd.display_mono_sharp(frame.bytes())?;
            Ok(())
        }

        fn partial(&mut self, old: &Frame, new: &Frame, region: Region) -> Result<()> {
            let is_ready = std::mem::take(&mut self.is_ready_for_partial);
            let had_power = self.hat.is_some();
            let epd = &mut self.hat()?.epd;
            if !is_ready {
                if !had_power {
                    // Sets up the registers again, without a refresh
                    epd.init()?;
                }
                epd.init_partial()?;
                epd.set_base(old.bytes())?;
            }
            epd.display_partial(&new.crop(region), region)?;
            self.is_ready_for_partial = true;
            Ok(())
        }

        fn clear(&mut self) -> Result<()> {
            self.is_ready_for_partial = false;
            let epd = &mut self.hat()?.epd;
            epd.init()?;
            // Once leaves traces of the old picture
            epd.clear()?;
            epd.clear()?;
            Ok(())
        }

        fn sleep(&mut self) -> Result<()> {
            self.is_ready_for_partial = false;
            let Some(mut hat) = self.hat.take() else {
                return Ok(());
            };
            let asleep = hat.epd.sleep();
            sleep(POWER_OFF_DELAY);
            hat.power_off()?;
            Ok(asleep?)
        }
    }
}
