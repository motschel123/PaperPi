//! Finds out where the touch panel sits, by asking for taps on crosses.

use std::error::Error;
use std::ops::{Range, RangeInclusive};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use image::{GrayImage, Luma};

use crate::app::Config;
use crate::calibration::{Area, Calibration, Margins};
use crate::display::Display;
use crate::frame::Frame;
use crate::last_refresh::LastRefresh;
use crate::orientation::{Point, Rotation};
use crate::touch::Touch;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// Close together at the bottom, so that a small touch panel there covers all of them.
const FIRST_TARGETS: [Point; 4] = [
    Point { x: 0.35, y: 0.65 },
    Point { x: 0.65, y: 0.65 },
    Point { x: 0.35, y: 0.92 },
    Point { x: 0.65, y: 0.92 },
];
/// On the area that the first ones found. Far apart, to be precise.
const SECOND_TARGETS: [Point; 5] = [
    Point { x: 0.1, y: 0.1 },
    Point { x: 0.9, y: 0.1 },
    Point { x: 0.1, y: 0.9 },
    Point { x: 0.9, y: 0.9 },
    Point { x: 0.5, y: 0.5 },
];
/// About 7 mm. A finger isn't more precise than about half of that.
const MAX_ERROR: f32 = 25.0;
/// Between a tap and what all others say about its position, about 8 mm.
const MAX_OUTLIER: f32 = 30.0;
/// Between two taps on the same cross that miss it for the same reason.
const SAME_TAP: f32 = 15.0;
/// How often to ask for single crosses before all of them are needed again.
const MAX_RETRIES: usize = 3;
const TICK: Duration = Duration::from_millis(100);
/// After a tap, as some touch panels report another one when the finger leaves.
const TAP_BREAK: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 500 });
const WAIT_MESSAGE_INTERVAL: Duration = Duration::from_secs(15);
/// Cut the power of the display if nobody taps for this long.
const SLEEP_AFTER: Duration = Duration::from_secs(20);

const WHITE: Luma<u8> = Luma([255]);

/// What the user has to know or do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Prompt {
    /// The panel needs a break between two full refreshes. Tells the remaining time now and
    /// then.
    Wait(Duration),
    Drawing,
    Tap {
        number: usize,
        total: usize,
        target: Point,
    },
    /// The taps don't fit to the crosses, so all of them are needed again.
    TapAgain,
    /// One tap doesn't fit to the others, so only this one is needed again.
    TapOneAgain,
    /// The largest distance in pixels between a tap and its cross.
    Precision(f32),
    /// The frame shows the result. A tap on the check mark in its middle accepts it, and a tap
    /// on a number moves a side of the page.
    Check(Area),
    /// The page leaves out this many pixels at a side, or reaches further if negative.
    /// Also tells which pixel was tapped.
    Margin(Side, i32, (i32, i32)),
    /// The tap was neither on the check mark nor on a number, but at this pixel of the
    /// display.
    Missed(i32, i32),
    Accepted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

/// Stores the calibration and returns it, or `None` if it was stopped. Leaves the display
/// without power.
pub fn run(
    config: &Config,
    display: &mut impl Display,
    touches: &Receiver<Touch>,
    should_stop: &AtomicBool,
    prompt: &mut dyn FnMut(Prompt),
) -> Result<Option<(Calibration, Margins)>> {
    std::fs::create_dir_all(&config.state_dir)?;
    let mut session = Session {
        rotation: config.rotation,
        display,
        last_refresh: LastRefresh::new(&config.state_dir),
        interval: Duration::from_secs(config.refresh.full_interval_secs),
        shown: None,
        partials: 0,
        max_partials: config.refresh.touch_partials + config.refresh.page_partials,
        has_power: false,
        last_tap: None,
        touches,
        should_stop,
        prompt,
    };
    let result = session.calibrate();
    session.display.sleep()?;
    let result = result?;
    if let Some((calibration, margins)) = result {
        calibration.store(&config.state_dir)?;
        margins.store(&config.state_dir)?;
    }
    Ok(result)
}

/// A position on the touch panel, and one on the display.
type Pair = (Point, Point);

struct Session<'a, D> {
    rotation: Rotation,
    display: &'a mut D,
    last_refresh: LastRefresh,
    /// Between two full refreshes
    interval: Duration,
    shown: Option<Frame>,
    /// Partial refreshes since the full one
    partials: u32,
    max_partials: u32,
    has_power: bool,
    last_tap: Option<Instant>,
    touches: &'a Receiver<Touch>,
    should_stop: &'a AtomicBool,
    prompt: &'a mut dyn FnMut(Prompt),
}

impl<D: Display> Session<'_, D> {
    fn is_stopped(&self) -> bool {
        self.should_stop.load(Ordering::Relaxed)
    }

    fn calibrate(&mut self) -> Result<Option<(Calibration, Margins)>> {
        if !self.wait_for_panel()? {
            return Ok(None);
        }
        let Some((first_pairs, _, area)) = self.measure(&FIRST_TARGETS, &[])? else {
            return Ok(None);
        };
        let (width, height) = self.rotation.page_size();
        let targets = SECOND_TARGETS.map(|Point { x, y }| Point {
            x: (area.x as f32 + x * area.width as f32) / width as f32,
            y: (area.y as f32 + y * area.height as f32) / height as f32,
        });
        let Some((pairs, calibration, area)) = self.measure(&targets, &first_pairs)? else {
            return Ok(None);
        };
        (self.prompt)(Prompt::Precision(calibration.error(&pairs)));
        let margins = self.check(calibration, area)?;
        Ok(margins.map(|margins| (calibration, margins)))
    }

    /// Until the next full refresh is possible.
    fn remaining_break(&self) -> Result<Duration> {
        let elapsed = self.last_refresh.elapsed()?;
        Ok(elapsed.map_or(Duration::ZERO, |elapsed| {
            self.interval.saturating_sub(elapsed)
        }))
    }

    /// Returns whether to go on.
    fn wait_for_panel(&mut self) -> Result<bool> {
        let mut announced = None;
        while !self.is_stopped() {
            let wait = self.remaining_break()?;
            if wait.is_zero() {
                break;
            }
            if is_news(wait, announced) {
                announced = Some(wait);
                (self.prompt)(Prompt::Wait(wait));
            }
            std::thread::sleep(TICK);
        }
        Ok(!self.is_stopped())
    }

    /// Shows something new to look at.
    fn show(&mut self, picture: &GrayImage) -> Result<()> {
        (self.prompt)(Prompt::Drawing);
        self.update(picture)?;
        self.ignore_early_touches();
        Ok(())
    }

    /// Drops everything since the last tap: echoes of it, and taps on the old picture.
    fn ignore_early_touches(&self) {
        if let Some(last_tap) = self.last_tap {
            std::thread::sleep(TAP_BREAK.saturating_sub(last_tap.elapsed()));
        }
        while self.touches.try_recv().is_ok() {}
    }

    /// Unlike the dashboard, this may do more partial refreshes than the limit, so that every
    /// tap has a visible effect without a break of minutes. It makes up for that with a full
    /// refresh as soon as one is possible, and the dashboard starts with one, too.
    fn update(&mut self, picture: &GrayImage) -> Result<()> {
        let new = self.frame(picture)?;
        let is_due = self.partials >= self.max_partials && self.remaining_break()?.is_zero();
        if self.shown.is_none() || is_due {
            self.full(new)
        } else {
            self.partial(new)
        }
    }

    fn frame(&self, picture: &GrayImage) -> Result<Frame> {
        Ok(Frame::from_gray(
            &self.rotation.page_to_panel(picture.clone()),
        )?)
    }

    fn full(&mut self, new: Frame) -> Result<()> {
        self.last_refresh.is_now()?;
        self.has_power = true;
        self.display.full(&new)?;
        self.last_refresh.is_now()?;
        self.partials = 0;
        self.shown = Some(new);
        Ok(())
    }

    fn partial(&mut self, new: Frame) -> Result<()> {
        if let Some(old) = &self.shown
            && let Some(change) = old.change_to(&new)
        {
            self.partials += 1;
            self.has_power = true;
            self.display.partial(old, &new, change.region)?;
            self.shown = Some(new);
        }
        Ok(())
    }

    fn sleep(&mut self) -> Result<()> {
        if self.has_power {
            self.has_power = false;
            self.display.sleep()?;
        }
        Ok(())
    }

    /// Waits until someone accepts the frame, and returns the chosen margins.
    fn check(&mut self, calibration: Calibration, area: Area) -> Result<Option<Margins>> {
        let mut margins = Margins::default();
        self.show(&frame_picture(self.rotation, area, margins, false))?;
        (self.prompt)(Prompt::Check(area));
        loop {
            let Some(touch) = self.tap()? else {
                return Ok(None);
            };
            let (width, height) = self.rotation.page_size();
            let Point { x, y } = self.rotation.panel_to_page(calibration.apply(touch));
            let (x, y) = ((x * width as f32) as i32, (y * height as f32) as i32);
            let (middle_x, middle_y) = middle(area);
            if (x - middle_x).abs().max((y - middle_y).abs()) <= BUTTON_SIZE / 2 {
                (self.prompt)(Prompt::Accepted);
                self.update(&frame_picture(self.rotation, area, margins, true))?;
                return Ok(Some(margins));
            }
            let Some(step) = tapped_step(self.rotation, area, x, y) else {
                self.ignore_early_touches();
                (self.prompt)(Prompt::Missed(x, y));
                continue;
            };
            *side_of(&mut margins, step.side) = step.margin;
            self.update(&frame_picture(self.rotation, area, margins, false))?;
            self.ignore_early_touches();
            (self.prompt)(Prompt::Margin(step.side, step.margin, (x, y)));
        }
    }

    /// Asks for a tap on each target, until they fit together and to the `known` ones. Targets
    /// disappear once they were tapped. Returns all pairs that fit, with the result.
    fn measure(
        &mut self,
        targets: &[Point],
        known: &[Pair],
    ) -> Result<Option<(Vec<Pair>, Calibration, Area)>> {
        loop {
            self.show(&targets_picture(self.rotation, targets, 0..targets.len()))?;
            let mut pairs = vec![];
            for i in 0..targets.len() {
                let Some(pair) = self.tap_on(targets, i)? else {
                    return Ok(None);
                };
                pairs.push(pair);
                // The next picture replaces the last one anyway
                if i + 1 < targets.len() {
                    let picture = targets_picture(self.rotation, targets, i + 1..targets.len());
                    self.update(&picture)?;
                    self.ignore_early_touches();
                }
            }

            pairs.extend(known);
            let mut retries = 0;
            // Three others always fit together, and don't tell which one is wrong
            while pairs.len() > 4
                && retries < MAX_RETRIES
                && let Some((i, distance)) = Calibration::outlier(&pairs)
                && distance > MAX_OUTLIER
            {
                if i >= targets.len() {
                    pairs.remove(i);
                    continue;
                }
                retries += 1;
                (self.prompt)(Prompt::TapOneAgain);
                self.show(&targets_picture(self.rotation, targets, i..i + 1))?;
                let Some(pair) = self.tap_on(targets, i)? else {
                    return Ok(None);
                };
                let is_same = Calibration::fit(&pairs).is_some_and(|calibration| {
                    calibration.error(&[(pair.0, calibration.apply(pairs[i].0))]) <= SAME_TAP
                });
                pairs[i] = pair;
                if is_same {
                    // No accident, so the touch panel isn't more precise there
                    break;
                }
            }

            if let Some(calibration) = Calibration::fit(&pairs)
                && calibration.error(&pairs) <= MAX_ERROR
                && let Ok(area) = calibration.area(self.rotation)
            {
                return Ok(Some((pairs, calibration, area)));
            }
            (self.prompt)(Prompt::TapAgain);
        }
    }

    /// `None` if stopped.
    fn tap_on(&mut self, targets: &[Point], i: usize) -> Result<Option<Pair>> {
        let target = targets[i];
        (self.prompt)(Prompt::Tap {
            number: i + 1,
            total: targets.len(),
            target,
        });
        let touch = self.tap()?;
        Ok(touch.map(|touch| (touch, self.rotation.page_to_panel_point(target))))
    }

    /// The average position of the next touch, or `None` if stopped.
    fn tap(&mut self) -> Result<Option<Point>> {
        let mut points: Vec<Point> = vec![];
        let start = Instant::now();
        while !self.is_stopped() {
            match self.touches.recv_timeout(TICK) {
                Ok(Touch::Down(point)) => points = vec![point],
                Ok(Touch::Move(point)) if !points.is_empty() => points.push(point),
                Ok(Touch::Up) if !points.is_empty() => {
                    let average = |of: fn(&Point) -> f32| {
                        points.iter().map(of).sum::<f32>() / points.len() as f32
                    };
                    self.last_tap = Some(Instant::now());
                    return Ok(Some(Point {
                        x: average(|point| point.x),
                        y: average(|point| point.y),
                    }));
                }
                Ok(_) => {} // the end of a touch from before
                Err(RecvTimeoutError::Timeout) => {
                    if start.elapsed() >= SLEEP_AFTER {
                        self.sleep()?;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Err("there is no touch panel".into()),
            }
        }
        Ok(None)
    }
}

fn side_of(margins: &mut Margins, side: Side) -> &mut i32 {
    match side {
        Side::Top => &mut margins.top,
        Side::Right => &mut margins.right,
        Side::Bottom => &mut margins.bottom,
        Side::Left => &mut margins.left,
    }
}

/// Whether to tell about the remaining time, given what was told last.
fn is_news(remaining: Duration, announced: Option<Duration>) -> bool {
    announced.is_none_or(|last| remaining + WAIT_MESSAGE_INTERVAL <= last)
}

fn fill(picture: &mut GrayImage, x: i32, y: i32, width: i32, height: i32) {
    change(picture, [x, y, width, height], |_| 0);
}

fn invert(picture: &mut GrayImage, x: i32, y: i32, width: i32, height: i32) {
    change(picture, [x, y, width, height], |gray| 255 - gray);
}

/// Leaves out what is beyond the picture.
fn change(picture: &mut GrayImage, [x, y, width, height]: [i32; 4], new: fn(u8) -> u8) {
    for (x, y) in (y..y + height).flat_map(|y| (x..x + width).map(move |x| (x, y))) {
        if let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y))
            && let Some(Luma([gray])) = picture.get_pixel_mut_checked(x, y)
        {
            *gray = new(*gray);
        }
    }
}

/// Returns its position in pixels.
fn draw_cross(picture: &mut GrayImage, target: Point) -> (i32, i32) {
    let x = (target.x * picture.width() as f32) as i32;
    let y = (target.y * picture.height() as f32) as i32;
    fill(picture, x - 20, y - 1, 41, 3);
    fill(picture, x - 1, y - 20, 3, 41);
    (x, y)
}

/// 3 x 5 pixels each, one number per row.
const DIGITS: [[u8; 5]; 7] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
];
const DIGIT_SCALE: i32 = 5;

fn draw_digit(picture: &mut GrayImage, x: i32, y: i32, digit: usize) {
    for (row, bits) in (0..).zip(DIGITS[digit]) {
        for column in (0..3).filter(|column| bits & (0b100 >> column) != 0) {
            let (left, top) = (x + column * DIGIT_SCALE, y + row * DIGIT_SCALE);
            fill(picture, left, top, DIGIT_SCALE, DIGIT_SCALE);
        }
    }
}

/// Only shows some of the targets, with the numbers that they have among all.
fn targets_picture(rotation: Rotation, targets: &[Point], shown: Range<usize>) -> GrayImage {
    let (width, height) = rotation.page_size();
    let mut picture = GrayImage::from_pixel(width, height, WHITE);
    for (i, &target) in targets.iter().enumerate().take(shown.end).skip(shown.start) {
        let (x, y) = draw_cross(&mut picture, target);
        // Not too close, or fingers aim between the number and the cross
        draw_digit(&mut picture, x + 35, y - 5 * DIGIT_SCALE / 2, i + 1);
    }
    picture
}

const LINE: i32 = 3;

/// A line near a side of the frame, with a number to tap. It is where the page would end.
struct Step {
    side: Side,
    number: i32,
    /// Distance from the side, negative outside of the frame
    margin: i32,
    /// Middle of the number, in pixels
    target: (i32, i32),
    /// Left, top, width and height
    line: [i32; 4],
    /// Reacts to taps, from the edge of the display to well behind the number. Left, top,
    /// right and bottom
    zone: [i32; 4],
}

impl Step {
    fn is_hit(&self, x: i32, y: i32) -> bool {
        let [left, top, right, bottom] = self.zone;
        (left..right).contains(&x) && (top..bottom).contains(&y)
    }
}

/// From -2 to 4 for every side, like a staircase that crosses it. Leaves out those that
/// aren't on the display.
fn steps(rotation: Rotation, area: Area) -> impl Iterator<Item = Step> {
    const RISE: i32 = 8;
    const NUMBERS: RangeInclusive<i32> = -2..=4;
    const MIDDLE_NUMBER: i32 = 1;
    const NUMBER_DISTANCE: i32 = 65;
    const ZONE_DEPTH: i32 = 120;

    let (middle_x, middle_y) = middle(area);
    let [left, top, width, height] =
        [area.x, area.y, area.width, area.height].map(|size| size as i32);
    let (right, bottom) = (left + width, top + height);
    let (page_width, page_height) = rotation.page_size();
    let (page_width, page_height) = (page_width as i32, page_height as i32);
    let distance = (width.min(height) / 8).min(75);
    let length = distance - 10;

    [Side::Top, Side::Right, Side::Bottom, Side::Left]
        .into_iter()
        .flat_map(move |side| {
            let space = match side {
                Side::Top => top,
                Side::Right => page_width - right,
                Side::Bottom => page_height - bottom,
                Side::Left => left,
            };
            let numbers = NUMBERS.filter(move |number| -number * RISE <= space);
            numbers.map(move |number| {
                let margin = number * RISE;
                let along = distance * (number - MIDDLE_NUMBER);
                let (x, y) = (middle_x + along, middle_y + along);
                let half = distance / 2;
                let (target, line, zone) = match side {
                    Side::Top => (
                        (x, top + NUMBER_DISTANCE),
                        [x - length / 2, top + margin, length, LINE],
                        [x - half, 0, x + half, top + ZONE_DEPTH],
                    ),
                    Side::Bottom => (
                        (x, bottom - NUMBER_DISTANCE),
                        [x - length / 2, bottom - margin - LINE, length, LINE],
                        [x - half, bottom - ZONE_DEPTH, x + half, page_height],
                    ),
                    Side::Left => (
                        (left + NUMBER_DISTANCE, y),
                        [left + margin, y - length / 2, LINE, length],
                        [0, y - half, left + ZONE_DEPTH, y + half],
                    ),
                    Side::Right => (
                        (right - NUMBER_DISTANCE, y),
                        [right - margin - LINE, y - length / 2, LINE, length],
                        [right - ZONE_DEPTH, y - half, page_width, y + half],
                    ),
                };
                Step {
                    side,
                    number,
                    margin,
                    target,
                    line,
                    zone,
                }
            })
        })
}

/// The closest one, if any.
fn tapped_step(rotation: Rotation, area: Area, x: i32, y: i32) -> Option<Step> {
    steps(rotation, area)
        .filter(|step| step.is_hit(x, y))
        .min_by_key(|step| (step.target.0 - x).pow(2) + (step.target.1 - y).pow(2))
}

/// In pixels
fn middle(area: Area) -> (i32, i32) {
    let x = area.x + area.width / 2;
    let y = area.y + area.height / 2;
    (x as i32, y as i32)
}

/// Of the check mark
const BUTTON_SIZE: i32 = 64;

/// The chosen numbers are white on black, and the check mark as well once it is accepted.
fn frame_picture(
    rotation: Rotation,
    area: Area,
    mut margins: Margins,
    is_accepted: bool,
) -> GrayImage {
    let (page_width, page_height) = rotation.page_size();
    let mut picture = GrayImage::from_pixel(page_width, page_height, WHITE);
    let [x, y, width, height] = [area.x, area.y, area.width, area.height].map(|size| size as i32);
    draw_frame(&mut picture, x, y, width, height);
    for step in steps(rotation, area) {
        let [x, y, width, height] = step.line;
        fill(&mut picture, x, y, width, height);
        let (x, y) = step.target;
        let (left, top) = (x - 3 * DIGIT_SCALE / 2, y - 5 * DIGIT_SCALE / 2);
        draw_digit(&mut picture, left, top, step.number.unsigned_abs() as usize);
        let mut sign = 0;
        if step.number < 0 {
            sign = 3 * DIGIT_SCALE;
            let top = y - DIGIT_SCALE / 2;
            fill(&mut picture, left - sign, top, 2 * DIGIT_SCALE, DIGIT_SCALE);
        }
        if *side_of(&mut margins, step.side) == step.margin {
            const SPACE: i32 = 7;
            let (left, top) = (left - sign - SPACE, top - SPACE);
            let (width, height) = (3 * DIGIT_SCALE + sign, 5 * DIGIT_SCALE);
            invert(
                &mut picture,
                left,
                top,
                width + 2 * SPACE,
                height + 2 * SPACE,
            );
        }
    }

    let (x, y) = middle(area);
    let (left, top) = (x - BUTTON_SIZE / 2, y - BUTTON_SIZE / 2);
    draw_frame(&mut picture, left, top, BUTTON_SIZE, BUTTON_SIZE);
    // A short stroke down, and a long one up
    for i in 0..12 {
        fill(&mut picture, x - 20 + i, y + i, 7, 7);
    }
    for i in 0..24 {
        fill(&mut picture, x - 9 + i, y + 11 - i, 7, 7);
    }
    if is_accepted {
        invert(&mut picture, left, top, BUTTON_SIZE, BUTTON_SIZE);
    }
    picture
}

fn draw_frame(picture: &mut GrayImage, x: i32, y: i32, width: i32, height: i32) {
    fill(picture, x, y, width, LINE);
    fill(picture, x, y + height - LINE, width, LINE);
    fill(picture, x, y, LINE, height);
    fill(picture, x + width - LINE, y, LINE, height);
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::mpsc::channel;

    use rusty_waveshare_drivers::epd13in3k::Region;
    use serde_json::json;

    use super::*;

    #[derive(Default)]
    struct TestDisplay {
        shown: Option<Frame>,
        /// Partial refreshes after each full one
        partials: Vec<u32>,
        has_power: bool,
    }

    impl Display for TestDisplay {
        fn full(&mut self, new: &Frame) -> Result<()> {
            self.partials.push(0);
            self.shown = Some(new.clone());
            self.has_power = true;
            Ok(())
        }

        fn partial(&mut self, old: &Frame, new: &Frame, region: Region) -> Result<()> {
            let shown = self.shown.as_mut().unwrap();
            assert!(shown == old);
            shown.paste(&new.crop(region), region);
            assert!(shown == new);
            let partials = self.partials.last_mut().unwrap();
            *partials += 1;
            self.has_power = true;
            Ok(())
        }

        fn sleep(&mut self) -> Result<()> {
            self.has_power = false;
            Ok(())
        }
    }

    type Outcome = Result<Option<(Calibration, Margins)>>;

    /// Someone who taps on the crosses of a display with this touch panel. `finger` moves
    /// the position on the touch panel, given the number of the tap. Taps on the numbers of
    /// `chosen` before accepting the frame.
    fn calibrate(
        degrees: u16,
        panel: Calibration,
        chosen: &[(Side, i32)],
        finger: impl Fn(usize, Point) -> Point,
    ) -> (Outcome, Vec<Prompt>, TestDisplay, tempfile::TempDir) {
        calibrate_with_interval(120, degrees, panel, chosen, finger)
    }

    fn calibrate_with_interval(
        interval_secs: u64,
        degrees: u16,
        panel: Calibration,
        chosen: &[(Side, i32)],
        finger: impl Fn(usize, Point) -> Point,
    ) -> (Outcome, Vec<Prompt>, TestDisplay, tempfile::TempDir) {
        let state = tempfile::tempdir().unwrap();
        let config: Config = serde_json::from_value(json!({
            "url": "", "browser": "", "stateDir": state.path(), "rotation": degrees,
            "refresh": {"fullIntervalSecs": interval_secs},
        }))
        .unwrap();
        let rotation = config.rotation;
        let (width, height) = rotation.page_size();
        // Turns positions on the display into ones on the touch panel
        let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)].map(|(x, y)| Point { x, y });
        let inverse = Calibration::fit(&corners.map(|touch| (panel.apply(touch), touch))).unwrap();

        let (sender, touches) = channel();
        let mut prompts = vec![];
        let mut taps = 0;
        let mut last_targets = VecDeque::new();
        let should_stop = AtomicBool::new(false);
        let mut display = TestDisplay::default();
        let result = run(
            &config,
            &mut display,
            &touches,
            &should_stop,
            &mut |prompt| {
                prompts.push(prompt);
                let pixel = |(x, y): (i32, i32)| Point {
                    x: x as f32 / width as f32,
                    y: y as f32 / height as f32,
                };
                if let Prompt::Check(area) = prompt {
                    let number = |&(side, number): &(Side, i32)| {
                        let is_chosen = |step: &Step| step.side == side && step.number == number;
                        let step = steps(rotation, area).find(is_chosen).unwrap();
                        pixel(step.target)
                    };
                    last_targets = chosen.iter().map(number).collect();
                    last_targets.push_back(pixel(middle(area)));
                }
                let target = match prompt {
                    Prompt::Tap { target, .. } => Some(target),
                    Prompt::Check(_) | Prompt::Margin(..) => last_targets.pop_front(),
                    Prompt::Missed(..) => {
                        should_stop.store(true, Ordering::Relaxed);
                        None
                    }
                    _ => None,
                };
                if let Some(target) = target {
                    taps += 1;
                    let touch = finger(taps, inverse.apply(rotation.page_to_panel_point(target)));
                    let tap = [Touch::Down(touch), Touch::Move(touch), Touch::Up];
                    // Has an echo
                    for touch in tap.into_iter().chain(tap) {
                        sender.send(touch).unwrap();
                    }
                }
            },
        );
        (result, prompts, display, state)
    }

    const SMALL: Calibration = Calibration([0.75, 0.0, 0.125, 0.0, 0.8, 0.2]);

    fn assert_close(found: Calibration, expected: Calibration, max_pixels: f32) {
        let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].map(|(x, y)| Point { x, y });
        let error = found.error(&corners.map(|touch| (touch, expected.apply(touch))));
        assert!(error < max_pixels, "{error} pixels: {found:?} {expected:?}");
    }

    #[test]
    fn finds_a_small_touch_panel_however_it_is_mounted() {
        let mirrored = Calibration([-0.75, 0.0, 0.875, 0.0, -0.8, 1.0]);
        let turned = Calibration([0.0, 0.75, 0.125, -0.8, 0.0, 1.0]);
        for panel in [SMALL, mirrored, turned] {
            let (result, prompts, display, state) = calibrate(0, panel, &[], |_, point| point);
            let (found, margins) = result.unwrap().unwrap();
            assert_close(found, panel, 1.0);
            assert_eq!(margins, Margins::default());
            // Three crosses, the second ones, four crosses, the frame, the check mark
            assert_eq!(display.partials, [10]);
            assert!(!display.has_power);
            assert!(!prompts.contains(&Prompt::TapAgain));
            assert_eq!(Calibration::load(state.path()).unwrap(), Some(found));
        }
    }

    #[test]
    fn works_on_a_rotated_display() {
        for degrees in [90, 180, 270] {
            // Covers the lower part in every orientation
            let rotation = Rotation::try_from(degrees).unwrap();
            let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)].map(|(x, y)| Point { x, y });
            let panel = Calibration::fit(
                &corners.map(|touch| (touch, rotation.page_to_panel_point(SMALL.apply(touch)))),
            )
            .unwrap();
            let (result, ..) = calibrate(degrees, panel, &[], |_, point| point);
            assert_close(result.unwrap().unwrap().0, panel, 1.0);
        }
    }

    #[test]
    fn a_shaky_finger_is_good_enough() {
        // Up to 7 pixels in each direction
        let (result, prompts, ..) = calibrate(0, SMALL, &[], |tap, Point { x, y }| Point {
            x: x + [0.01, -0.01, 0.005, -0.005][tap % 4],
            y: y + [-0.01, 0.005, 0.01][tap % 3],
        });
        assert_close(result.unwrap().unwrap().0, SMALL, 15.0);
        assert!(!prompts.contains(&Prompt::TapAgain));
    }

    #[test]
    fn crosses_also_disappear_after_wrong_taps() {
        // Wrong taps, and how often all crosses and single ones are needed again
        for (wrong, all, single) in [
            (vec![1], 1, 0),
            (vec![4], 1, 0),
            (vec![2, 6], 2, 0),
            (vec![5], 0, 1),
            (vec![9], 0, 1),
            (vec![7, 10], 1, 1),
            (vec![2, 10], 1, 1),
        ] {
            let (result, prompts, display, _) = calibrate(0, SMALL, &[], |tap, point| {
                if wrong.contains(&tap) {
                    Point {
                        x: 1.0 - point.x,
                        y: point.y + 0.3,
                    }
                } else {
                    point
                }
            });
            assert_close(result.unwrap().unwrap().0, SMALL, 1.0);
            let count = |wanted: fn(&Prompt) -> bool| {
                prompts.iter().filter(|prompt| wanted(prompt)).count()
            };
            assert_eq!(
                count(|prompt| *prompt == Prompt::TapAgain),
                all,
                "{wrong:?}"
            );
            assert_eq!(
                count(|prompt| *prompt == Prompt::TapOneAgain),
                single,
                "{wrong:?}"
            );
            // One refresh per cross, as the last one goes along with the next picture. Then
            // the check mark. The last cross is still there if it is needed again
            let taps = count(|prompt| matches!(prompt, Prompt::Tap { .. }));
            let stays = u32::from(wrong == [9]);
            assert_eq!(display.partials, [taps as u32 + 1 - stays], "{wrong:?}");
        }
    }

    #[test]
    fn notices_a_tap_beside_a_cross_in_a_corner() {
        for corner in 5..=8 {
            // A bit more than 1 cm too high
            let (result, prompts, ..) = calibrate(0, SMALL, &[], |tap, Point { x, y }| Point {
                x,
                y: if tap == corner { y - 0.08 } else { y },
            });
            assert_close(result.unwrap().unwrap().0, SMALL, 1.0);
            let retries = prompts
                .iter()
                .filter(|prompt| **prompt == Prompt::TapOneAgain);
            assert_eq!(retries.count(), 1, "{corner}");
        }
    }

    #[test]
    fn accepts_a_touch_panel_that_is_wrong_in_a_corner() {
        // Always 1 cm too high there
        let (result, prompts, ..) = calibrate(0, SMALL, &[], |_, Point { x, y }| Point {
            x,
            y: if x > 0.7 && y < 0.3 { y - 0.07 } else { y },
        });
        assert_close(result.unwrap().unwrap().0, SMALL, 40.0);
        let retries = prompts
            .iter()
            .filter(|prompt| **prompt == Prompt::TapOneAgain);
        assert_eq!(retries.count(), 1);
        assert!(!prompts.contains(&Prompt::TapAgain));
    }

    #[test]
    fn makes_up_for_many_partial_refreshes_once_it_can() {
        let wrong = |tap, point| match tap {
            2 | 6 => Point { x: 0.1, y: 0.1 },
            _ => point,
        };
        let (result, _, display, _) = calibrate_with_interval(0, 0, SMALL, &[], wrong);
        assert_close(result.unwrap().unwrap().0, SMALL, 1.0);
        assert_eq!(display.partials, [10, 7]);
    }

    #[test]
    fn trims_the_sides_that_the_frame_hides() {
        // Changes the mind about the top
        let chosen = [
            (Side::Top, 1),
            (Side::Left, 4),
            (Side::Top, -2),
            (Side::Right, -1),
            (Side::Bottom, 0),
        ];
        for degrees in [0, 180] {
            let rotation = Rotation::try_from(degrees).unwrap();
            let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)].map(|(x, y)| Point { x, y });
            let panel = Calibration::fit(
                &corners.map(|touch| (touch, rotation.page_to_panel_point(SMALL.apply(touch)))),
            )
            .unwrap();
            let (result, _, display, state) = calibrate(degrees, panel, &chosen, |_, point| point);
            let expected = Margins {
                top: -16,
                right: -8,
                left: 32,
                ..Margins::default()
            };
            assert_eq!(result.unwrap().unwrap().1, expected);
            // Every tap but the one on the 0 that was chosen already
            assert_eq!(display.partials, [14]);
            assert_eq!(Margins::load(state.path()).unwrap(), Some(expected));
        }
    }

    #[test]
    fn tells_the_remaining_time_every_15_seconds() {
        let mut announced = None;
        let mut messages = vec![];
        for tenths in (1..=500).rev() {
            let remaining = Duration::from_millis(tenths * 100);
            if is_news(remaining, announced) {
                announced = Some(remaining);
                messages.push(remaining.as_secs());
            }
        }
        assert_eq!(messages, [50, 35, 20, 5]);
    }

    #[test]
    fn only_offers_steps_on_the_display() {
        // Its lower side is the one of the display
        let area = SMALL.area(Rotation::None).unwrap();
        let numbers = |side| -> Vec<i32> {
            steps(Rotation::None, area)
                .filter(|step| step.side == side)
                .map(|step| step.number)
                .collect()
        };
        assert_eq!(numbers(Side::Top), [-2, -1, 0, 1, 2, 3, 4]);
        assert_eq!(numbers(Side::Bottom), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn numbers_react_to_taps_around_them() {
        let area = SMALL.area(Rotation::None).unwrap();
        let hit =
            |x, y| tapped_step(Rotation::None, area, x, y).map(|step| (step.side, step.number));
        for step in steps(Rotation::None, area) {
            let expected = Some((step.side, step.number));
            let (x, y) = step.target;
            for (dx, dy) in [(0, 0), (25, 25), (-25, 25), (25, -25), (-25, -25)] {
                assert_eq!(hit(x + dx, y + dy), expected);
            }
            let [left, top, width, height] = step.line;
            assert_eq!(hit(left + width / 2, top + height / 2), expected);
        }
        let (x, y) = middle(area);
        assert_eq!(hit(x, y), None);
    }

    #[test]
    fn saves_nothing_if_nobody_accepts_the_frame() {
        let (result, prompts, display, state) = calibrate(0, SMALL, &[], |tap, point| match tap {
            10 => Point { x: 0.3, y: 0.3 },
            _ => point,
        });
        assert_eq!(result.unwrap(), None);
        assert!(matches!(prompts.last(), Some(Prompt::Missed(..))));
        assert!(!display.has_power);
        assert_eq!(Calibration::load(state.path()).unwrap(), None);
    }
}
