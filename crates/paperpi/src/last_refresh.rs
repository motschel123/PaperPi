//! Remembers the last full refresh across restarts.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// A moment, on two clocks.
///
/// The Raspberry Pi has no battery for its clock, so the time of day can jump once the
/// network is there. The time since the start of the computer can't.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Moment {
    unix_secs: u64,
    boot: Option<Boot>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Boot {
    id: String,
    uptime_secs: u64,
}

impl Moment {
    fn now() -> Self {
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
        Self {
            unix_secs: since_epoch.map_or(0, |elapsed| elapsed.as_secs()),
            boot: Boot::now(),
        }
    }

    /// Zero if unknown, which means waiting for the full interval.
    fn elapsed_until(&self, now: &Self) -> Duration {
        let secs = match (&self.boot, &now.boot) {
            (Some(then), Some(now)) if then.id == now.id => {
                now.uptime_secs.saturating_sub(then.uptime_secs)
            }
            _ => now.unix_secs.saturating_sub(self.unix_secs),
        };
        Duration::from_secs(secs)
    }
}

impl Boot {
    /// `None` on other systems than Linux.
    fn now() -> Option<Self> {
        let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let uptime = fs::read_to_string("/proc/uptime").ok()?;
        let uptime_secs = uptime.split('.').next()?.parse().ok()?;
        Some(Self {
            id: id.trim().into(),
            uptime_secs,
        })
    }
}

pub struct LastRefresh {
    path: PathBuf,
}

impl LastRefresh {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join("last-full-refresh.json"),
        }
    }

    /// `None` if there was none yet.
    pub fn elapsed(&self) -> io::Result<Option<Duration>> {
        let content = match fs::read(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            content => content?,
        };
        // Can be cut off if the power went out. There was a refresh then, maybe just now.
        let elapsed = serde_json::from_slice::<Moment>(&content)
            .map_or(Duration::ZERO, |then| then.elapsed_until(&Moment::now()));
        Ok(Some(elapsed))
    }

    /// Allows a full refresh right away.
    pub fn forget(&self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    pub fn is_now(&self) -> io::Result<()> {
        let new = self.path.with_extension("new");
        fs::write(&new, serde_json::to_vec(&Moment::now())?)?;
        fs::File::open(&new)?.sync_all()?;
        fs::rename(new, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moment(unix_secs: u64, boot: &str, uptime_secs: u64) -> Moment {
        Moment {
            unix_secs,
            boot: Some(Boot {
                id: boot.into(),
                uptime_secs,
            }),
        }
    }

    #[test]
    fn ignores_jumps_of_the_time_of_day() {
        let then = moment(1_000, "a", 50);
        assert_eq!(
            then.elapsed_until(&moment(9_999_999, "a", 60)).as_secs(),
            10
        );
        assert_eq!(then.elapsed_until(&moment(5, "a", 60)).as_secs(), 10);
    }

    #[test]
    fn uses_the_time_of_day_after_a_reboot() {
        let then = moment(1_000, "a", 5_000);
        assert_eq!(then.elapsed_until(&moment(1_090, "b", 20)).as_secs(), 90);
    }

    #[test]
    fn a_clock_that_is_behind_means_no_time_passed() {
        let then = moment(1_000, "a", 5_000);
        assert_eq!(then.elapsed_until(&moment(900, "b", 20)), Duration::ZERO);
    }

    #[test]
    fn stores_the_last_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let last = LastRefresh::new(dir.path());
        assert_eq!(last.elapsed().unwrap(), None);
        last.is_now().unwrap();
        assert!(last.elapsed().unwrap().unwrap() < Duration::from_secs(5));
    }

    #[test]
    fn a_damaged_file_counts_as_a_refresh_just_now() {
        let dir = tempfile::tempdir().unwrap();
        let last = LastRefresh::new(dir.path());
        fs::write(&last.path, "{\"unix").unwrap();
        assert_eq!(last.elapsed().unwrap(), Some(Duration::ZERO));
    }
}
