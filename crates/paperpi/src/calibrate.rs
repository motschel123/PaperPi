//! Finds out where the touch panel sits, by asking for taps on crosses.

use std::error::Error;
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
const TICK: Duration = Duration::from_millis(100);
const WAIT_MESSAGE_INTERVAL: Duration = Duration::from_secs(15);
/// Cut the power of the display if nobody taps for this long.
const SLEEP_AFTER: Duration = Duration::from_secs(20);

/// Partial refreshes that have to stay possible, see `Session::has_spare_refresh`: twice
/// all crosses again after wrong taps, the second crosses, and the frame.
const RESERVED_FOR_FIRST: u32 = 4;
/// All crosses again, and the frame.
const RESERVED_FOR_SECOND: u32 = 2;

const WHITE: Luma<u8> = Luma([255]);
const BLACK: Luma<u8> = Luma([0]);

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
    /// The frame shows the result. A tap on the cross in its middle accepts it, and a tap on
    /// a number moves a side of the page.
    Check(Area),
    /// The page leaves out this many pixels at a side, or reaches further if negative.
    Margin(Side, i32),
    /// The tap was neither on the cross nor on a number.
    Missed,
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
        shown: None,
        partials: 0,
        max_partials: config.refresh.touch_partials + config.refresh.page_partials,
        has_power: false,
        touches,
        should_stop,
        prompt,
    };
    let result = session.calibrate(config);
    session.display.sleep()?;
    let result = result?;
    if let Some((calibration, margins)) = result {
        calibration.store(&config.state_dir)?;
        margins.store(&config.state_dir)?;
    }
    Ok(result)
}

struct Session<'a, D> {
    rotation: Rotation,
    display: &'a mut D,
    shown: Option<Frame>,
    /// Partial refreshes since the full one
    partials: u32,
    max_partials: u32,
    has_power: bool,
    touches: &'a Receiver<Touch>,
    should_stop: &'a AtomicBool,
    prompt: &'a mut dyn FnMut(Prompt),
}

impl<D: Display> Session<'_, D> {
    fn is_stopped(&self) -> bool {
        self.should_stop.load(Ordering::Relaxed)
    }

    fn calibrate(&mut self, config: &Config) -> Result<Option<(Calibration, Margins)>> {
        let last_refresh = LastRefresh::new(&config.state_dir);
        if !self.wait_for_panel(config, &last_refresh)? {
            return Ok(None);
        }

        last_refresh.is_now()?;
        self.show(&targets_picture(self.rotation, &FIRST_TARGETS, 0))?;
        last_refresh.is_now()?;
        let Some((_, area)) = self.measure(&FIRST_TARGETS, RESERVED_FOR_FIRST)? else {
            return Ok(None);
        };

        let (width, height) = self.rotation.page_size();
        let targets = SECOND_TARGETS.map(|Point { x, y }| Point {
            x: (area.x as f32 + x * area.width as f32) / width as f32,
            y: (area.y as f32 + y * area.height as f32) / height as f32,
        });
        self.show(&targets_picture(self.rotation, &targets, 0))?;
        let Some((calibration, area)) = self.measure(&targets, RESERVED_FOR_SECOND)? else {
            return Ok(None);
        };

        self.show(&frame_picture(self.rotation, area))?;
        let margins = self.check(calibration, area)?;
        Ok(margins.map(|margins| (calibration, margins)))
    }

    /// Returns whether to go on.
    fn wait_for_panel(&mut self, config: &Config, last_refresh: &LastRefresh) -> Result<bool> {
        let interval = Duration::from_secs(config.refresh.full_interval_secs);
        let remaining = || -> Result<Duration> {
            Ok(last_refresh
                .elapsed()?
                .map_or(Duration::ZERO, |elapsed| interval.saturating_sub(elapsed)))
        };
        let mut announced = None;
        while !self.is_stopped() {
            let wait = remaining()?;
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
        self.draw(picture)?;
        // Of someone who was too early
        while self.touches.try_recv().is_ok() {}
        Ok(())
    }

    /// The first picture gets a full refresh.
    fn draw(&mut self, picture: &GrayImage) -> Result<()> {
        let new = Frame::from_gray(&self.rotation.page_to_panel(picture.clone()))?;
        self.has_power = true;
        match &self.shown {
            None => self.display.full(&new)?,
            Some(old) => {
                if let Some(change) = old.change_to(&new) {
                    self.partials += 1;
                    self.display.partial(old, &new, change.region)?;
                }
            }
        }
        self.shown = Some(new);
        Ok(())
    }

    /// Whether a partial refresh is possible that isn't strictly needed. The panel only
    /// allows a few until the next full one.
    fn has_spare_refresh(&self, reserved: u32) -> bool {
        self.partials + 1 + reserved <= self.max_partials
    }

    /// Waits until someone accepts the frame, and returns the chosen margins.
    fn check(&mut self, calibration: Calibration, area: Area) -> Result<Option<Margins>> {
        (self.prompt)(Prompt::Check(area));
        let mut margins = Margins::default();
        loop {
            let Some(touch) = self.tap()? else {
                return Ok(None);
            };
            let (width, height) = self.rotation.page_size();
            let Point { x, y } = self.rotation.panel_to_page(calibration.apply(touch));
            let is_hit = |target: (i32, i32)| {
                let distance =
                    (x * width as f32 - target.0 as f32).hypot(y * height as f32 - target.1 as f32);
                distance <= MAX_ERROR
            };
            if is_hit(middle(area)) {
                return Ok(Some(margins));
            }
            let Some(step) = steps(self.rotation, area).find(|step| is_hit(step.target)) else {
                (self.prompt)(Prompt::Missed);
                continue;
            };
            *match step.side {
                Side::Top => &mut margins.top,
                Side::Right => &mut margins.right,
                Side::Bottom => &mut margins.bottom,
                Side::Left => &mut margins.left,
            } = step.margin;
            (self.prompt)(Prompt::Margin(step.side, step.margin));
        }
    }

    /// Asks for a tap on each target, until they fit together. Targets disappear once they
    /// were tapped.
    fn measure(&mut self, targets: &[Point], reserved: u32) -> Result<Option<(Calibration, Area)>> {
        loop {
            let mut pairs = vec![];
            for (i, &target) in targets.iter().enumerate() {
                (self.prompt)(Prompt::Tap {
                    number: i + 1,
                    total: targets.len(),
                    target,
                });
                let Some(touch) = self.tap()? else {
                    return Ok(None);
                };
                pairs.push((touch, self.rotation.page_to_panel_point(target)));
                // The next picture replaces the last one anyway
                if i + 1 < targets.len() && self.has_spare_refresh(reserved) {
                    self.draw(&targets_picture(self.rotation, targets, i + 1))?;
                }
            }
            if let Some(calibration) = Calibration::fit(&pairs)
                && calibration.error(&pairs) <= MAX_ERROR
                && let Ok(area) = calibration.area(self.rotation)
            {
                return Ok(Some((calibration, area)));
            }
            (self.prompt)(Prompt::TapAgain);
            self.draw(&targets_picture(self.rotation, targets, 0))?;
        }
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
                    return Ok(Some(Point {
                        x: average(|point| point.x),
                        y: average(|point| point.y),
                    }));
                }
                Ok(_) => {} // the end of a touch from before
                Err(RecvTimeoutError::Timeout) => {
                    if self.has_power && start.elapsed() >= SLEEP_AFTER {
                        self.has_power = false;
                        self.display.sleep()?;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Err("there is no touch panel".into()),
            }
        }
        Ok(None)
    }
}

/// Whether to tell about the remaining time, given what was told last.
fn is_news(remaining: Duration, announced: Option<Duration>) -> bool {
    announced.is_none_or(|last| remaining + WAIT_MESSAGE_INTERVAL <= last)
}

fn fill(picture: &mut GrayImage, x: i32, y: i32, width: i32, height: i32) {
    for (x, y) in (y..y + height).flat_map(|y| (x..x + width).map(move |x| (x, y))) {
        if let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y))
            && let Some(pixel) = picture.get_pixel_mut_checked(x, y)
        {
            *pixel = BLACK;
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
const DIGITS: [[u8; 5]; 6] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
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

/// Leaves out the first `done` targets.
fn targets_picture(rotation: Rotation, targets: &[Point], done: usize) -> GrayImage {
    let (width, height) = rotation.page_size();
    let mut picture = GrayImage::from_pixel(width, height, WHITE);
    for (i, &target) in targets.iter().enumerate().skip(done) {
        let (x, y) = draw_cross(&mut picture, target);
        draw_digit(&mut picture, x + 10, y - 35, i + 1);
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
}

/// From -2 to 2 for every side, like a staircase that crosses it. Leaves out those that
/// aren't on the display.
fn steps(rotation: Rotation, area: Area) -> impl Iterator<Item = Step> {
    const RISE: i32 = 8;
    const NUMBER_DISTANCE: i32 = 50;

    let (middle_x, middle_y) = middle(area);
    let [left, top, width, height] =
        [area.x, area.y, area.width, area.height].map(|size| size as i32);
    let (right, bottom) = (left + width, top + height);
    let (page_width, page_height) = rotation.page_size();
    let (page_width, page_height) = (page_width as i32, page_height as i32);
    let distance = (width.min(height) / 8).min(60);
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
            let numbers = (-2..=2).filter(move |number| -number * RISE <= space);
            numbers.map(move |number| {
                let margin = number * RISE;
                let along = distance * number;
                let (x, y) = (middle_x + along, middle_y + along);
                let (target, line) = match side {
                    Side::Top => (
                        (x, top + NUMBER_DISTANCE),
                        [x - length / 2, top + margin, length, LINE],
                    ),
                    Side::Bottom => (
                        (x, bottom - NUMBER_DISTANCE),
                        [x - length / 2, bottom - margin - LINE, length, LINE],
                    ),
                    Side::Left => (
                        (left + NUMBER_DISTANCE, y),
                        [left + margin, y - length / 2, LINE, length],
                    ),
                    Side::Right => (
                        (right - NUMBER_DISTANCE, y),
                        [right - margin - LINE, y - length / 2, LINE, length],
                    ),
                };
                Step {
                    side,
                    number,
                    margin,
                    target,
                    line,
                }
            })
        })
}

/// In pixels
fn middle(area: Area) -> (i32, i32) {
    let x = area.x + area.width / 2;
    let y = area.y + area.height / 2;
    (x as i32, y as i32)
}

fn frame_picture(rotation: Rotation, area: Area) -> GrayImage {
    let (page_width, page_height) = rotation.page_size();
    let mut picture = GrayImage::from_pixel(page_width, page_height, WHITE);
    let [x, y, width, height] = [area.x, area.y, area.width, area.height].map(|size| size as i32);
    fill(&mut picture, x, y, width, LINE);
    fill(&mut picture, x, y + height - LINE, width, LINE);
    fill(&mut picture, x, y, LINE, height);
    fill(&mut picture, x + width - LINE, y, LINE, height);
    for step in steps(rotation, area) {
        let [x, y, width, height] = step.line;
        fill(&mut picture, x, y, width, height);
        let (x, y) = step.target;
        let (left, top) = (x - 3 * DIGIT_SCALE / 2, y - 5 * DIGIT_SCALE / 2);
        draw_digit(&mut picture, left, top, step.number.unsigned_abs() as usize);
        if step.number < 0 {
            let (left, top) = (left - 3 * DIGIT_SCALE, y - DIGIT_SCALE / 2);
            fill(&mut picture, left, top, 2 * DIGIT_SCALE, DIGIT_SCALE);
        }
    }
    let (x, y) = middle(area);
    fill(&mut picture, x - 20, y - 1, 41, LINE);
    fill(&mut picture, x - 1, y - 20, LINE, 41);
    picture
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use rusty_waveshare_drivers::epd13in3k::Region;
    use serde_json::json;

    use super::*;

    #[derive(Default)]
    struct TestDisplay {
        shown: Option<Frame>,
        partials: u32,
        has_power: bool,
    }

    impl Display for TestDisplay {
        fn full(&mut self, new: &Frame) -> Result<()> {
            assert!(self.shown.is_none(), "two full refreshes");
            self.shown = Some(new.clone());
            self.has_power = true;
            Ok(())
        }

        fn partial(&mut self, old: &Frame, new: &Frame, region: Region) -> Result<()> {
            let shown = self.shown.as_mut().unwrap();
            assert!(shown == old);
            shown.paste(&new.crop(region), region);
            assert!(shown == new);
            self.partials += 1;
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
        let state = tempfile::tempdir().unwrap();
        let config: Config = serde_json::from_value(json!({
            "url": "", "browser": "", "stateDir": state.path(), "rotation": degrees,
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
                let targets = match prompt {
                    Prompt::Tap { target, .. } => vec![target],
                    Prompt::Check(area) => {
                        let number = |&(side, number): &(Side, i32)| {
                            let mut steps = steps(rotation, area);
                            let is_chosen =
                                |step: &Step| step.side == side && step.number == number;
                            pixel(steps.find(is_chosen).unwrap().target)
                        };
                        let mut targets: Vec<_> = chosen.iter().map(number).collect();
                        targets.push(pixel(middle(area)));
                        targets
                    }
                    Prompt::Missed => {
                        should_stop.store(true, Ordering::Relaxed);
                        vec![]
                    }
                    _ => vec![],
                };
                for target in targets {
                    taps += 1;
                    let touch = finger(taps, inverse.apply(rotation.page_to_panel_point(target)));
                    for touch in [Touch::Down(touch), Touch::Move(touch), Touch::Up] {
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
            // Three crosses, the second ones, four crosses, the frame
            assert_eq!(display.partials, 9);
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
    fn asks_again_after_wrong_taps_within_the_limit_of_the_panel() {
        // The first tap of every round, with one and with two wrong rounds
        for wrong in [
            vec![1],
            vec![4],
            vec![5],
            vec![9],
            vec![2, 10],
            vec![2, 6],
            vec![2, 6, 14, 19],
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
            let again = prompts
                .iter()
                .filter(|prompt| **prompt == Prompt::TapAgain)
                .count();
            assert_eq!(again, wrong.len(), "{wrong:?}");
            assert!(display.partials <= 10, "{wrong:?}: {}", display.partials);
        }
    }

    #[test]
    fn trims_the_sides_that_the_frame_hides() {
        // Changes the mind about the top
        let chosen = [
            (Side::Top, 1),
            (Side::Left, 2),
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
            let (result, _, _, state) = calibrate(degrees, panel, &chosen, |_, point| point);
            let expected = Margins {
                top: -16,
                right: -8,
                left: 16,
                ..Margins::default()
            };
            assert_eq!(result.unwrap().unwrap().1, expected);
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
        assert_eq!(numbers(Side::Top), [-2, -1, 0, 1, 2]);
        assert_eq!(numbers(Side::Bottom), [0, 1, 2]);
    }

    #[test]
    fn numbers_can_be_told_apart() {
        let area = SMALL.area(Rotation::None).unwrap();
        let mut targets: Vec<_> = steps(Rotation::None, area)
            .map(|step| step.target)
            .collect();
        targets.push(middle(area));
        for (i, a) in targets.iter().enumerate() {
            for b in &targets[..i] {
                let distance = ((a.0 - b.0) as f32).hypot((a.1 - b.1) as f32);
                assert!(distance > 2.0 * MAX_ERROR, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn saves_nothing_if_nobody_accepts_the_frame() {
        let (result, prompts, display, state) = calibrate(0, SMALL, &[], |tap, point| match tap {
            10 => Point { x: 0.3, y: 0.3 },
            _ => point,
        });
        assert_eq!(result.unwrap(), None);
        assert_eq!(prompts.last(), Some(&Prompt::Missed));
        assert!(!display.has_power);
        assert_eq!(Calibration::load(state.path()).unwrap(), None);
    }
}
