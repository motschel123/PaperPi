//! Decides when to refresh the panel, and how. This is what protects it.
//!
//! Times are durations since the program started, so that tests can simulate them.

use std::time::Duration;

use rusty_waveshare_drivers::epd13in3k::Region;
use serde::Deserialize;

use crate::frame::{Change, Frame};

/// Waveshare's minimum between two refreshes. Applied to full ones.
pub const MIN_FULL_INTERVAL_SECS: u64 = 120;
/// The panel must not stay powered for long.
const MAX_SLEEP_AFTER_SECS: u64 = 10 * 60;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Limits {
    /// Seconds between two full refreshes.
    pub full_interval_secs: u64,
    /// Partial refreshes for touch until the next full one.
    pub touch_partials: u32,
    /// Partial refreshes for changes of the page itself until the next full one.
    pub page_partials: u32,
    /// Do a full refresh after this many partial ones, once nobody touches the panel.
    pub clean_up_after: u32,
    /// Share of the panel above which a change gets a full refresh.
    pub large_change: f32,
    /// Changes up to this many seconds after a touch belong to it.
    pub touch_window_secs: u64,
    /// Nobody touches the panel once this many seconds passed since the last touch.
    pub touch_idle_secs: u64,
    /// Cut the power after this many seconds without a refresh or touch.
    pub sleep_after_secs: u64,
    /// Refresh at least this often, in seconds.
    pub max_age_secs: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            full_interval_secs: MIN_FULL_INTERVAL_SECS,
            touch_partials: 5,
            page_partials: 5,
            clean_up_after: 5,
            large_change: 0.4,
            touch_window_secs: 5,
            touch_idle_secs: 30,
            sleep_after_secs: 60,
            max_age_secs: 24 * 60 * 60,
        }
    }
}

impl Limits {
    /// Refuses settings that can damage a real panel.
    pub fn check(&self) -> Result<(), String> {
        let default = Self::default();
        let problem = if self.full_interval_secs < MIN_FULL_INTERVAL_SECS {
            format!("fullIntervalSecs is at least {MIN_FULL_INTERVAL_SECS}")
        } else if self.touch_partials > default.touch_partials {
            format!("touchPartials is at most {}", default.touch_partials)
        } else if self.page_partials > default.page_partials {
            format!("pagePartials is at most {}", default.page_partials)
        } else if self.max_age_secs > default.max_age_secs {
            format!("maxAgeSecs is at most {}", default.max_age_secs)
        } else if self.sleep_after_secs > MAX_SLEEP_AFTER_SECS {
            format!("sleepAfterSecs is at most {MAX_SLEEP_AFTER_SECS}")
        } else {
            return Ok(());
        };
        Err(format!("{problem}, to protect the panel"))
    }
}

/// Something for the panel to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Job {
    Full(Frame),
    /// Changes `region` from what `old` has there to `new`.
    Partial {
        old: Frame,
        new: Frame,
        region: Region,
    },
    /// Deep sleep, then no power. The picture stays.
    Sleep,
    /// Turns the panel white, at the end of the program.
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Cause {
    Page,
    Touch,
}

pub struct Schedule {
    limits: Limits,
    /// On the panel, or about to be. Unknown at the start.
    shown: Option<Frame>,
    /// What the panel should show.
    wanted: Option<Frame>,
    /// From `shown` to `wanted`. Stored since comparing takes a while.
    change: Option<Change>,
    /// Why `wanted` differs from `shown`. Kept while the change waits, so that a touch
    /// can't use up the refreshes for the page.
    cause: Cause,
    touch_partials: u32,
    page_partials: u32,
    /// A change that deserved a full refresh only got a partial one.
    owes_full: bool,
    next_full: Duration,
    last_refresh: Duration,
    last_touch: Option<Duration>,
    has_power: bool,
    is_busy: bool,
}

impl Schedule {
    /// `since_full` is the time since the last full refresh, before the program started.
    pub fn new(limits: Limits, since_full: Option<Duration>) -> Self {
        let interval = Duration::from_secs(limits.full_interval_secs);
        let next_full =
            since_full.map_or(Duration::ZERO, |elapsed| interval.saturating_sub(elapsed));
        Self {
            limits,
            shown: None,
            wanted: None,
            change: None,
            cause: Cause::Page,
            touch_partials: 0,
            page_partials: 0,
            owes_full: false,
            next_full,
            last_refresh: Duration::ZERO,
            last_touch: None,
            has_power: false,
            is_busy: false,
        }
    }

    pub fn touched(&mut self, now: Duration) {
        self.last_touch = Some(now);
    }

    /// The page looks like this now.
    pub fn page_shows(&mut self, now: Duration, frame: Frame) {
        if self.wanted.as_ref() == Some(&frame) {
            return;
        }
        let cause = if self.touched_within(now, self.limits.touch_window_secs) {
            Cause::Touch
        } else {
            Cause::Page
        };
        let was_waiting = self.change.is_some();
        self.cause = if was_waiting {
            self.cause.max(cause)
        } else {
            cause
        };
        self.change = self
            .shown
            .as_ref()
            .and_then(|shown| shown.change_to(&frame));
        self.wanted = Some(frame);
    }

    /// The next job, if it is time for one. Call [`done`](Self::done) after it.
    pub fn next_job(&mut self, now: Duration) -> Option<Job> {
        if self.is_busy {
            return None;
        }
        let job = self.decide(now)?;
        self.is_busy = true;
        if job != Job::Sleep {
            self.change = None; // Both jobs show all of `wanted`
        }
        match &job {
            Job::Full(frame) => {
                self.shown = Some(frame.clone());
                self.touch_partials = 0;
                self.page_partials = 0;
                self.owes_full = false;
                self.has_power = true;
            }
            Job::Partial { new, .. } => {
                match self.cause {
                    Cause::Touch => self.touch_partials += 1,
                    Cause::Page => self.page_partials += 1,
                }
                self.shown = Some(new.clone());
                self.has_power = true;
            }
            Job::Sleep | Job::Clear => self.has_power = false,
        }
        Some(job)
    }

    /// The panel finished `job`.
    pub fn done(&mut self, now: Duration, job: &Job) {
        self.is_busy = false;
        if *job != Job::Sleep {
            self.last_refresh = now;
        }
        if matches!(job, Job::Full(_)) {
            self.next_full = now + Duration::from_secs(self.limits.full_interval_secs);
        }
    }

    pub fn has_power(&self) -> bool {
        self.has_power
    }

    fn decide(&mut self, now: Duration) -> Option<Job> {
        let may_do_full = now >= self.next_full;
        if let Some(wanted) = &self.wanted {
            let full = || may_do_full.then(|| Job::Full(wanted.clone()));
            let Some(shown) = &self.shown else {
                return full();
            };

            let partials = self.touch_partials + self.page_partials;
            let needs_clean_up = self.owes_full || partials >= self.limits.clean_up_after;
            let is_idle = !self.touched_within(now, self.limits.touch_idle_secs);
            let is_old = now >= self.last_refresh + Duration::from_secs(self.limits.max_age_secs);
            if may_do_full && (needs_clean_up && is_idle || is_old) {
                return full();
            }

            if let Some(change) = self.change {
                let is_large = change.share > self.limits.large_change;
                if is_large && may_do_full {
                    return full();
                }
                let has_partials = match self.cause {
                    Cause::Touch => self.touch_partials < self.limits.touch_partials,
                    Cause::Page => self.page_partials < self.limits.page_partials,
                };
                if has_partials {
                    let job = Job::Partial {
                        old: shown.clone(),
                        new: wanted.clone(),
                        region: change.region,
                    };
                    self.owes_full |= is_large;
                    return Some(job);
                }
                if may_do_full {
                    return full();
                }
            }
        }

        let sleep_after = Duration::from_secs(self.limits.sleep_after_secs);
        let last_use = self
            .last_touch
            .map_or(self.last_refresh, |touch| touch.max(self.last_refresh));
        (self.has_power && now >= last_use + sleep_after).then_some(Job::Sleep)
    }

    fn touched_within(&self, now: Duration, secs: u64) -> bool {
        self.last_touch
            .is_some_and(|touch| now < touch + Duration::from_secs(secs))
    }
}

#[cfg(test)]
mod tests {
    use rusty_waveshare_drivers::epd13in3k::protocol::{HEIGHT, MONO_BUFFER_LEN, WIDTH};

    use super::*;

    /// A panel that finishes every job at once.
    struct Panel {
        schedule: Schedule,
        now: Duration,
        /// Time in seconds, and `F`ull, `P`artial or `S`leep
        log: Vec<(u64, char)>,
    }

    impl Panel {
        fn new(since_full: Option<u64>) -> Self {
            let schedule = Schedule::new(Limits::default(), since_full.map(Duration::from_secs));
            Self {
                schedule,
                now: Duration::ZERO,
                log: vec![],
            }
        }

        /// Shows number 0 with a full refresh at 0 s.
        fn started() -> Self {
            let mut panel = Self::new(None);
            panel.show(0);
            assert_eq!(panel.take_log(), [(0, 'F')]);
            panel
        }

        fn run(&mut self) {
            while let Some(job) = self.schedule.next_job(self.now) {
                self.log.push((
                    self.now.as_secs(),
                    match job {
                        Job::Full(_) => 'F',
                        Job::Partial { .. } => 'P',
                        Job::Sleep => 'S',
                        Job::Clear => unreachable!("the schedule never ends"),
                    },
                ));
                self.schedule.done(self.now, &job);
            }
        }

        fn wait(&mut self, secs: u64) {
            for _ in 0..secs {
                self.now += Duration::from_secs(1);
                self.run();
            }
        }

        /// The page shows a small picture that depends on `number`.
        fn show(&mut self, number: u32) {
            self.schedule.page_shows(self.now, small(number));
            self.run();
        }

        fn tap(&mut self, number: u32) {
            self.schedule.touched(self.now);
            self.show(number);
        }

        fn take_log(&mut self) -> Vec<(u64, char)> {
            std::mem::take(&mut self.log)
        }

        fn take_refreshes(&mut self) -> Vec<(u64, char)> {
            self.take_log()
                .into_iter()
                .filter(|&(_, kind)| kind != 'S')
                .collect()
        }

        fn is_up_to_date(&self) -> bool {
            self.schedule.shown == self.schedule.wanted
        }
    }

    fn small(number: u32) -> Frame {
        let mut frame = Frame::white();
        frame.paste(&[0], Region::new(number as u16 * 8, 0, 8, 1));
        frame
    }

    fn black() -> Frame {
        let mut frame = Frame::white();
        frame.paste(&[0; MONO_BUFFER_LEN], Region::new(0, 0, WIDTH, HEIGHT));
        frame
    }

    #[test]
    fn refuses_settings_that_can_damage_the_panel() {
        let check = |json| serde_json::from_str::<Limits>(json).unwrap().check();
        assert_eq!(check("{}"), Ok(()));
        assert_eq!(
            check(r#"{"fullIntervalSecs": 600, "touchPartials": 3}"#),
            Ok(())
        );
        for json in [
            r#"{"fullIntervalSecs": 119}"#,
            r#"{"touchPartials": 6}"#,
            r#"{"pagePartials": 6}"#,
            r#"{"maxAgeSecs": 86401}"#,
            r#"{"sleepAfterSecs": 601}"#,
        ] {
            assert!(check(json).is_err(), "{json}");
        }
    }

    #[test]
    fn starts_with_a_full_refresh() {
        Panel::started();
    }

    #[test]
    fn a_restart_keeps_the_interval_between_full_refreshes() {
        let mut panel = Panel::new(Some(50));
        panel.show(0);
        panel.wait(200);
        assert_eq!(panel.take_refreshes(), [(70, 'F')]);
    }

    #[test]
    fn small_changes_get_a_partial_refresh_at_once() {
        let mut panel = Panel::started();
        panel.wait(10);
        panel.show(1);
        assert_eq!(panel.take_log(), [(10, 'P')]);
    }

    #[test]
    fn an_unchanged_page_does_nothing() {
        let mut panel = Panel::started();
        panel.wait(10);
        panel.show(0);
        assert_eq!(panel.take_log(), []);
    }

    #[test]
    fn a_change_that_is_undone_before_its_turn_is_dropped() {
        let mut panel = Panel::started();
        for number in 1..=5 {
            panel.show(number);
        }
        panel.take_log();
        panel.show(6);
        panel.show(5);
        assert!(panel.is_up_to_date());
        assert_eq!(panel.take_log(), []);
    }

    #[test]
    fn the_sixth_tap_waits_for_the_next_full_refresh() {
        let mut panel = Panel::started();
        for number in 1..=6 {
            panel.wait(1);
            panel.tap(number);
        }
        assert_eq!(panel.take_log(), [1, 2, 3, 4, 5].map(|at| (at, 'P')));
        assert!(!panel.is_up_to_date());
        panel.wait(300);
        assert_eq!(panel.take_refreshes(), [(120, 'F')]);
        assert!(panel.is_up_to_date());
    }

    #[test]
    fn a_waiting_tap_does_not_need_touch_to_be_idle() {
        let mut panel = Panel::started();
        for number in 1..=100 {
            panel.wait(2);
            panel.tap(number);
        }
        let refreshes = panel.take_refreshes();
        assert_eq!(
            refreshes
                .iter()
                .filter(|(_, kind)| *kind == 'F')
                .collect::<Vec<_>>(),
            [&(120, 'F')]
        );
    }

    #[test]
    fn touch_and_page_have_separate_budgets() {
        let mut panel = Panel::started();
        for number in 1..=9 {
            panel.wait(1);
            panel.show(number);
        }
        assert_eq!(panel.take_log().len(), 5);
        for number in 11..=19 {
            panel.wait(1);
            panel.tap(number);
        }
        assert_eq!(panel.take_log().len(), 5);
    }

    #[test]
    fn a_waiting_tap_does_not_use_the_budget_of_the_page() {
        let mut panel = Panel::started();
        for number in 1..=6 {
            panel.tap(number);
        }
        panel.take_log();
        // Longer than the time in which changes count as touch
        panel.wait(20);
        panel.show(7);
        panel.wait(20);
        assert_eq!(panel.take_refreshes(), []);
    }

    #[test]
    fn never_more_than_ten_partials_or_two_close_full_refreshes() {
        let mut panel = Panel::started();
        let mut random = 1u32;
        for step in 0..20_000 {
            random = random.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            match random >> 16 & 15 {
                0..4 => panel.tap(step % 100),
                4..8 => panel.show(step % 100),
                8 => {
                    panel.schedule.page_shows(panel.now, black());
                    panel.run();
                }
                _ => {}
            }
            panel.wait(u64::from(random >> 20 & 7));
        }
        let refreshes = panel.take_refreshes();
        let (mut last_full, mut partials, mut fulls) = (0, 0, 0);
        for (at, kind) in refreshes {
            if kind == 'F' {
                assert!(
                    at - last_full >= 120,
                    "full refreshes at {last_full} and {at} s"
                );
                (last_full, partials, fulls) = (at, 0, fulls + 1);
            } else {
                partials += 1;
                assert!(partials <= 10, "too many partial refreshes at {at} s");
            }
        }
        assert!(fulls > 100);
    }

    #[test]
    fn cleans_up_after_five_partials_once_touch_is_idle() {
        let mut panel = Panel::started();
        for number in 1..=5 {
            panel.wait(1);
            panel.show(number);
        }
        panel.wait(105);
        panel.schedule.touched(panel.now); // at 110 s
        panel.take_log();
        panel.wait(200);
        assert_eq!(panel.take_refreshes(), [(140, 'F')]);
    }

    #[test]
    fn does_not_clean_up_after_fewer_partials() {
        let mut panel = Panel::started();
        for number in 1..=4 {
            panel.show(number);
        }
        panel.take_log();
        panel.wait(1000);
        assert_eq!(panel.take_refreshes(), []);
    }

    #[test]
    fn large_changes_are_partial_now_and_full_later() {
        let mut panel = Panel::started();
        panel.wait(10);
        panel.schedule.page_shows(panel.now, black());
        panel.wait(400);
        assert_eq!(panel.take_refreshes(), [(11, 'P'), (120, 'F')]);
        panel.show(0);
        assert_eq!(panel.take_refreshes(), [(410, 'F')]);
    }

    #[test]
    fn sleeps_when_idle_and_only_once() {
        let mut panel = Panel::started();
        panel.wait(30);
        panel.schedule.touched(panel.now);
        panel.wait(500);
        assert_eq!(panel.take_log(), [(90, 'S')]);
        panel.show(1);
        assert!(panel.schedule.has_power());
        panel.wait(500);
        assert_eq!(panel.take_log(), [(530, 'P'), (590, 'S')]);
    }

    #[test]
    fn refreshes_once_a_day() {
        let mut panel = Panel::started();
        panel.wait(2 * 86_400 + 10);
        assert_eq!(panel.take_refreshes(), [(86_400, 'F'), (172_800, 'F')]);
    }

    #[test]
    fn the_interval_starts_when_the_refresh_is_done() {
        let mut schedule = Schedule::new(Limits::default(), None);
        let at = Duration::from_secs;
        schedule.page_shows(at(0), small(0));
        let job = schedule.next_job(at(0)).unwrap();
        schedule.page_shows(at(1), black());
        assert_eq!(schedule.next_job(at(1)), None, "the panel is busy");
        schedule.done(at(10), &job);
        assert!(matches!(
            schedule.next_job(at(129)),
            Some(Job::Partial { .. })
        ));
    }
}
