//! Finds out where the touch panel sits, by asking for taps on crosses.

use std::error::Error;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use image::{GrayImage, Luma};

use crate::app::Config;
use crate::calibration::{Area, Calibration, MIN_AREA_SIZE, Margins};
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
/// Cut the power of the display if nobody taps for this long.
const SLEEP_AFTER: Duration = Duration::from_secs(20);

const WHITE: Luma<u8> = Luma([255]);

/// What the user has to know or do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Prompt {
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
    /// The frame shows where the page will be. A tap on an arrow moves one of its borders, and
    /// a tap on the check mark accepts it.
    Page(Area),
    /// The same for the strip above the touch panel. The arrows are still on the `page`.
    Strip {
        strip: Area,
        page: Area,
    },
    /// The page or the strip, after a tap on an arrow for this border.
    Border(Side, Area),
    /// The tap was on nothing that reacts, but at this pixel of the display.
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Findings {
    pub calibration: Calibration,
    pub margins: Margins,
    /// The visible part of the display above the touch panel, if there is space for one.
    pub strip: Option<Area>,
}

/// Stores the calibration and returns it, or `None` if it was stopped. Leaves the display
/// without power.
pub fn run(
    config: &Config,
    display: &mut impl Display,
    touches: &Receiver<Touch>,
    should_stop: &AtomicBool,
    prompt: &mut dyn FnMut(Prompt),
) -> Result<Option<Findings>> {
    std::fs::create_dir_all(&config.state_dir)?;
    // The dashboard comes back without a break, however this ends
    LastRefresh::new(&config.state_dir).forget()?;
    let mut session = Session {
        rotation: config.rotation,
        display,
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
    if let Some(findings) = result {
        findings.calibration.store(&config.state_dir)?;
        findings.margins.store(&config.state_dir)?;
        Area::store_strip(findings.strip, &config.state_dir)?;
    }
    Ok(result)
}

/// A position on the touch panel, and one on the display.
type Pair = (Point, Point);

struct Session<'a, D> {
    rotation: Rotation,
    display: &'a mut D,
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

    fn calibrate(&mut self) -> Result<Option<Findings>> {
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
        let display = Area {
            x: 0,
            y: 0,
            width,
            height,
        };
        self.show(&borders_picture(self.rotation, area, area, None))?;
        (self.prompt)(Prompt::Page(area));
        let Some(page) = self.move_borders(calibration, area, area, display, MIN_AREA_SIZE)? else {
            return Ok(None);
        };

        let above = Area {
            height: page.y,
            ..display
        };
        let mut strip = None;
        if above.height >= MIN_STRIP_SIZE {
            self.show(&borders_picture(self.rotation, page, above, None))?;
            (self.prompt)(Prompt::Strip { strip: above, page });
            strip = self.move_borders(calibration, page, above, above, MIN_STRIP_SIZE)?;
            if strip.is_none() {
                return Ok(None);
            }
        }
        Ok(Some(Findings {
            calibration,
            margins: Margins::between(area, page),
            strip,
        }))
    }

    /// Shows something new to look at. A good moment for a full refresh, which takes longer.
    fn show(&mut self, picture: &GrayImage) -> Result<()> {
        (self.prompt)(Prompt::Drawing);
        self.refresh(picture, self.max_partials)?;
        self.ignore_early_touches();
        Ok(())
    }

    /// Shows the effect of a tap. This may exceed the limit of partial refreshes, but not by
    /// much, and the dashboard starts with a full one.
    fn update(&mut self, picture: &GrayImage) -> Result<()> {
        self.refresh(picture, 2 * self.max_partials)
    }

    fn refresh(&mut self, picture: &GrayImage, max_partials: u32) -> Result<()> {
        let new = self.frame(picture)?;
        if self.shown.is_none() || self.partials >= max_partials {
            self.full(new)
        } else {
            self.partial(new)
        }
    }

    /// Drops everything since the last tap: echoes of it, and taps on the old picture.
    fn ignore_early_touches(&self) {
        if let Some(last_tap) = self.last_tap {
            std::thread::sleep(TAP_BREAK.saturating_sub(last_tap.elapsed()));
        }
        while self.touches.try_recv().is_ok() {}
    }

    fn frame(&self, picture: &GrayImage) -> Result<Frame> {
        Ok(Frame::from_gray(
            &self.rotation.page_to_panel(picture.clone()),
        )?)
    }

    fn full(&mut self, new: Frame) -> Result<()> {
        self.has_power = true;
        self.display.full(&new)?;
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

    /// Waits until someone accepts the `frame` that is shown, and returns it with the borders
    /// moved. It stays inside of `space` and at least `min` pixels large.
    fn move_borders(
        &mut self,
        calibration: Calibration,
        controls: Area,
        mut frame: Area,
        space: Area,
        min: u32,
    ) -> Result<Option<Area>> {
        let rotation = self.rotation;
        let picture = |frame, pressed| borders_picture(rotation, controls, frame, pressed);
        loop {
            let Some(touch) = self.press()? else {
                return Ok(None);
            };
            let (x, y) = self.pixel(calibration, touch);
            let pressed = buttons(controls)
                .into_iter()
                .find(|button| button.is_hit(x, y))
                .map(|button| button.action);
            // Turns black right away. Not if the next one is a full refresh, which would only
            // delay the change. Nobody can miss that one anyway
            if pressed.is_some() && self.partials < 2 * self.max_partials {
                self.update(&picture(frame, pressed))?;
            }
            self.release()?;
            match pressed {
                Some(Action::Accept) => {
                    (self.prompt)(Prompt::Accepted);
                    return Ok(Some(frame));
                }
                Some(Action::Move(side, change)) => {
                    frame = move_border(frame, space, min, side, change);
                    self.update(&picture(frame, None))?;
                    self.ignore_early_touches();
                    (self.prompt)(Prompt::Border(side, frame));
                }
                None => {
                    self.ignore_early_touches();
                    (self.prompt)(Prompt::Missed(x, y));
                }
            }
        }
    }

    /// Where a touch is on the upright picture.
    fn pixel(&self, calibration: Calibration, touch: Point) -> (i32, i32) {
        let (width, height) = self.rotation.page_size();
        let Point { x, y } = self.rotation.panel_to_page(calibration.apply(touch));
        ((x * width as f32) as i32, (y * height as f32) as i32)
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
        loop {
            match self.next_touch(start)? {
                Some(Touch::Down(point)) => points = vec![point],
                Some(Touch::Move(point)) if !points.is_empty() => points.push(point),
                Some(Touch::Up) if !points.is_empty() => {
                    let average = |of: fn(&Point) -> f32| {
                        points.iter().map(of).sum::<f32>() / points.len() as f32
                    };
                    self.last_tap = Some(Instant::now());
                    return Ok(Some(Point {
                        x: average(|point| point.x),
                        y: average(|point| point.y),
                    }));
                }
                Some(_) => {} // the end of a touch from before
                None => return Ok(None),
            }
        }
    }

    /// Where the next touch starts, or `None` if stopped. `release` has to follow.
    fn press(&mut self) -> Result<Option<Point>> {
        let start = Instant::now();
        loop {
            match self.next_touch(start)? {
                Some(Touch::Down(point)) => return Ok(Some(point)),
                Some(_) => {}
                None => return Ok(None),
            }
        }
    }

    /// Waits for the end of a touch.
    fn release(&mut self) -> Result<()> {
        let start = Instant::now();
        while !matches!(self.next_touch(start)?, Some(Touch::Up) | None) {}
        self.last_tap = Some(Instant::now());
        Ok(())
    }

    /// `None` if stopped. Cuts the power of the display if nothing happens for long after
    /// `start`.
    fn next_touch(&mut self, start: Instant) -> Result<Option<Touch>> {
        while !self.is_stopped() {
            match self.touches.recv_timeout(TICK) {
                Ok(touch) => return Ok(Some(touch)),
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

/// In pixels
fn middle(area: Area) -> (i32, i32) {
    let x = area.x + area.width / 2;
    let y = area.y + area.height / 2;
    (x as i32, y as i32)
}

/// Of the check mark
const BUTTON_SIZE: i32 = 64;

fn draw_check_mark(picture: &mut GrayImage, (x, y): (i32, i32), is_accepted: bool) {
    let (left, top) = (x - BUTTON_SIZE / 2, y - BUTTON_SIZE / 2);
    draw_frame(picture, left, top, BUTTON_SIZE, BUTTON_SIZE);
    // A short stroke down, and a long one up
    for i in 0..12 {
        fill(picture, x - 20 + i, y + i, 7, 7);
    }
    for i in 0..24 {
        fill(picture, x - 9 + i, y + 11 - i, 7, 7);
    }
    if is_accepted {
        invert(picture, left, top, BUTTON_SIZE, BUTTON_SIZE);
    }
}

/// A smaller strip can't show anything.
const MIN_STRIP_SIZE: u32 = 24;
/// Pixels per tap on an arrow, about 1 mm.
const STEP: i32 = 4;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    Accept,
    /// Moves a border by this many pixels, to the right or down if positive.
    Move(Side, i32),
}

struct Button {
    action: Action,
    /// Its middle, in pixels
    target: (i32, i32),
    /// Reacts to taps up to this far from the middle, a bit outside of the button too
    reach: i32,
}

impl Button {
    fn is_hit(&self, x: i32, y: i32) -> bool {
        (x - self.target.0).abs().max((y - self.target.1).abs()) <= self.reach
    }
}

/// Where the arrows for a border are. They are arranged like the borders.
fn controls_of(controls: Area, side: Side) -> (i32, i32) {
    let (x, y) = middle(controls);
    // Leaves space outside, as the frame moves inwards
    let across = controls.width as i32 * 3 / 10;
    let down = controls.height as i32 * 27 / 100;
    match side {
        Side::Top => (x, y - down),
        Side::Right => (x + across, y),
        Side::Bottom => (x, y + down),
        Side::Left => (x - across, y),
    }
}

/// From the middle of the controls to their arrows. Smaller on a small touch panel.
fn controls_distance(controls: Area) -> i32 {
    (controls.width as i32 / 9)
        .min(controls.height as i32 / 10)
        .min(BUTTON_SIZE + 8)
}

const SIDES: [Side; 4] = [Side::Top, Side::Right, Side::Bottom, Side::Left];

/// They don't move with the borders, so that several taps on one arrow are easy.
fn buttons(controls: Area) -> Vec<Button> {
    let distance = controls_distance(controls);
    let reach = distance * 7 / 10;
    let mut buttons = vec![Button {
        action: Action::Accept,
        target: middle(controls),
        reach,
    }];
    for side in SIDES {
        let (x, y) = controls_of(controls, side);
        for direction in [-1, 1] {
            let away = direction * distance;
            buttons.push(Button {
                action: Action::Move(side, direction * STEP),
                target: match side {
                    Side::Top | Side::Bottom => (x, y + away),
                    Side::Left | Side::Right => (x + away, y),
                },
                reach,
            });
        }
    }
    buttons
}

/// Stays inside of `space`, which starts at the top left, and at least `min` pixels large.
fn move_border(area: Area, space: Area, min: u32, side: Side, change: i32) -> Area {
    let (mut left, mut top) = (area.x as i32, area.y as i32);
    let (mut right, mut bottom) = (left + area.width as i32, top + area.height as i32);
    let min = min as i32;
    match side {
        Side::Top => top = (top + change).clamp(0, bottom - min),
        Side::Right => right = (right + change).clamp(left + min, space.width as i32),
        Side::Bottom => bottom = (bottom + change).clamp(top + min, space.height as i32),
        Side::Left => left = (left + change).clamp(0, right - min),
    }
    Area {
        x: left as u32,
        y: top as u32,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    }
}

/// Points into the direction that the border moves to.
fn draw_arrow(picture: &mut GrayImage, (x, y): (i32, i32), size: i32, side: Side, change: i32) {
    let direction = change.signum();
    let (length, head) = (size * 3 / 5, size * 3 / 10);
    // From the tip to the other end
    for i in 0..length {
        let half = if i < head { i } else { 3 };
        let along = direction * (length / 2 - i);
        match side {
            Side::Top | Side::Bottom => fill(picture, x - half, y + along, 2 * half + 1, 1),
            Side::Left | Side::Right => fill(picture, x + along, y - half, 1, 2 * half + 1),
        }
    }
}

/// The frame, and two arrows for each of its borders around the check mark. The pressed
/// button is black.
fn borders_picture(
    rotation: Rotation,
    controls: Area,
    frame: Area,
    pressed: Option<Action>,
) -> GrayImage {
    let (page_width, page_height) = rotation.page_size();
    let mut picture = GrayImage::from_pixel(page_width, page_height, WHITE);
    let [x, y, width, height] =
        [frame.x, frame.y, frame.width, frame.height].map(|size| size as i32);
    draw_frame(&mut picture, x, y, width, height);

    let size = controls_distance(controls) - 8;
    for side in SIDES {
        // A small frame, with a thick line at the border that moves
        const THICK: i32 = 9;
        let (x, y) = controls_of(controls, side);
        let (width, height) = (size * 3 / 4, size / 2);
        let (left, top) = (x - width / 2, y - height / 2);
        draw_frame(&mut picture, left, top, width, height);
        let [x, y, width, height] = match side {
            Side::Top => [left, top, width, THICK],
            Side::Right => [left + width - THICK, top, THICK, height],
            Side::Bottom => [left, top + height - THICK, width, THICK],
            Side::Left => [left, top, THICK, height],
        };
        fill(&mut picture, x, y, width, height);
    }
    for Button { action, target, .. } in buttons(controls) {
        let (x, y) = target;
        match action {
            Action::Accept => draw_check_mark(&mut picture, target, pressed == Some(action)),
            Action::Move(side, change) => {
                let (left, top) = (x - size / 2, y - size / 2);
                draw_frame(&mut picture, left, top, size, size);
                draw_arrow(&mut picture, target, size, side, change);
                if pressed == Some(action) {
                    invert(&mut picture, left, top, size, size);
                }
            }
        }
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
            assert!(*partials <= 20, "too many partial refreshes");
            self.has_power = true;
            Ok(())
        }

        fn clear(&mut self) -> Result<()> {
            unreachable!("the calibration ends with a picture")
        }

        fn sleep(&mut self) -> Result<()> {
            self.has_power = false;
            Ok(())
        }
    }

    type Outcome = Result<Option<Findings>>;

    /// Someone who taps on the crosses of a display with this touch panel. `finger` moves
    /// the position on the touch panel, given the number of the tap. Moves the borders of the
    /// page and of the strip before accepting them.
    fn calibrate_with_moves(
        degrees: u16,
        panel: Calibration,
        page_moves: &[(Side, i32)],
        strip_moves: &[(Side, i32)],
        finger: impl Fn(usize, Point) -> Point,
    ) -> (Outcome, Vec<Prompt>, TestDisplay, tempfile::TempDir) {
        let state = tempfile::tempdir().unwrap();
        // The dashboard did a full refresh just now
        let last_refresh = LastRefresh::new(state.path());
        last_refresh.is_now().unwrap();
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
        let mut last_targets: VecDeque<Point> = VecDeque::new();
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
                let taps_on = |controls: Area, moves: &[(Side, i32)]| {
                    let moves = moves.iter().map(|&(side, step)| Action::Move(side, step));
                    let position = |action| {
                        let mut buttons = buttons(controls).into_iter();
                        let button = buttons.find(|button| button.action == action);
                        pixel(button.unwrap().target)
                    };
                    moves.chain([Action::Accept]).map(position).collect()
                };
                match prompt {
                    Prompt::Page(area) => last_targets = taps_on(area, page_moves),
                    Prompt::Strip { page, .. } => last_targets = taps_on(page, strip_moves),
                    _ => {}
                }
                let target = match prompt {
                    Prompt::Tap { target, .. } => Some(target),
                    Prompt::Page(_) | Prompt::Strip { .. } | Prompt::Border(..) => {
                        last_targets.pop_front()
                    }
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
        assert_eq!(
            last_refresh.elapsed().unwrap(),
            None,
            "the dashboard has to wait"
        );
        (result, prompts, display, state)
    }

    fn calibrate(
        degrees: u16,
        panel: Calibration,
        finger: impl Fn(usize, Point) -> Point,
    ) -> (Outcome, Vec<Prompt>, TestDisplay, tempfile::TempDir) {
        calibrate_with_moves(degrees, panel, &[], &[], finger)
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
            let (result, prompts, display, state) = calibrate(0, panel, |_, point| point);
            let Findings {
                calibration: found,
                margins,
                strip,
            } = result.unwrap().unwrap();
            assert_close(found, panel, 1.0);
            assert_eq!(margins, Margins::default());
            assert_eq!(strip, Some(STRIP));
            // Three crosses, the second ones, four crosses, the frame, the check mark. Then the
            // strip, and the check mark
            assert_eq!(display.partials, [10, 1]);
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
            let (result, ..) = calibrate(degrees, panel, |_, point| point);
            assert_close(result.unwrap().unwrap().calibration, panel, 1.0);
        }
    }

    #[test]
    fn a_shaky_finger_is_good_enough() {
        // Up to 7 pixels in each direction
        let (result, prompts, ..) = calibrate(0, SMALL, |tap, Point { x, y }| Point {
            x: x + [0.01, -0.01, 0.005, -0.005][tap % 4],
            y: y + [-0.01, 0.005, 0.01][tap % 3],
        });
        assert_close(result.unwrap().unwrap().calibration, SMALL, 15.0);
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
            let (result, prompts, display, _) = calibrate(0, SMALL, |tap, point| {
                if wrong.contains(&tap) {
                    Point {
                        x: 1.0 - point.x,
                        y: point.y + 0.3,
                    }
                } else {
                    point
                }
            });
            assert_close(result.unwrap().unwrap().calibration, SMALL, 1.0);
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
            // the check mark, the strip and the check mark. The last cross is still there if it is needed again
            let taps = count(|prompt| matches!(prompt, Prompt::Tap { .. }));
            let stays = u32::from(wrong == [9]);
            let refreshes = display.partials.len() as u32 + display.partials.iter().sum::<u32>();
            assert_eq!(refreshes, taps as u32 + 4 - stays, "{wrong:?}");
        }
    }

    #[test]
    fn notices_a_tap_beside_a_cross_in_a_corner() {
        for corner in 5..=8 {
            // A bit more than 1 cm too high
            let (result, prompts, ..) = calibrate(0, SMALL, |tap, Point { x, y }| Point {
                x,
                y: if tap == corner { y - 0.08 } else { y },
            });
            assert_close(result.unwrap().unwrap().calibration, SMALL, 1.0);
            let retries = prompts
                .iter()
                .filter(|prompt| **prompt == Prompt::TapOneAgain);
            assert_eq!(retries.count(), 1, "{corner}");
        }
    }

    #[test]
    fn accepts_a_touch_panel_that_is_wrong_in_a_corner() {
        // Always 1 cm too high there
        let (result, prompts, ..) = calibrate(0, SMALL, |_, Point { x, y }| Point {
            x,
            y: if x > 0.7 && y < 0.3 { y - 0.07 } else { y },
        });
        assert_close(result.unwrap().unwrap().calibration, SMALL, 40.0);
        let retries = prompts
            .iter()
            .filter(|prompt| **prompt == Prompt::TapOneAgain);
        assert_eq!(retries.count(), 1);
        assert!(!prompts.contains(&Prompt::TapAgain));
    }

    #[test]
    fn makes_up_for_many_partial_refreshes() {
        let wrong = |tap, point| match tap {
            2 | 6 => Point { x: 0.1, y: 0.1 },
            _ => point,
        };
        let (result, _, display, _) = calibrate(0, SMALL, wrong);
        assert_close(result.unwrap().unwrap().calibration, SMALL, 1.0);
        assert_eq!(display.partials, [11, 8]);
    }

    #[test]
    fn trims_the_sides_that_the_frame_hides() {
        // Changes the mind about the left side, and can't leave the display at the bottom
        let moves = [
            (Side::Top, -STEP),
            (Side::Left, STEP),
            (Side::Left, STEP),
            (Side::Right, STEP),
            (Side::Bottom, STEP),
            (Side::Left, -STEP),
        ];
        for degrees in [0, 180] {
            let rotation = Rotation::try_from(degrees).unwrap();
            let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)].map(|(x, y)| Point { x, y });
            let panel = Calibration::fit(
                &corners.map(|touch| (touch, rotation.page_to_panel_point(SMALL.apply(touch)))),
            )
            .unwrap();
            let (result, _, display, state) =
                calibrate_with_moves(degrees, panel, &moves, &[], |_, point| point);
            let expected = Margins {
                top: -STEP,
                right: -STEP,
                bottom: 0,
                left: STEP,
            };
            assert_eq!(result.unwrap().unwrap().margins, expected);
            assert!(display.partials.iter().all(|&partials| partials <= 20));
            assert_eq!(Margins::load(state.path()).unwrap(), Some(expected));
        }
    }

    /// Above `SMALL`
    const STRIP: Area = Area {
        x: 0,
        y: 0,
        width: 960,
        height: 136,
    };

    #[test]
    fn moves_the_borders_of_the_strip() {
        let (back, forth) = (-STEP, STEP);
        let moves = [
            (Side::Left, forth),
            (Side::Left, forth),
            (Side::Top, forth),
            (Side::Right, back),
            (Side::Left, back),
            (Side::Bottom, back),
            // It can't leave the display
            (Side::Top, back),
            (Side::Top, back),
        ];
        let expected = Area {
            x: 4,
            y: 0,
            width: 952,
            height: 132,
        };
        for degrees in [0, 180] {
            let rotation = Rotation::try_from(degrees).unwrap();
            let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)].map(|(x, y)| Point { x, y });
            let panel = Calibration::fit(
                &corners.map(|touch| (touch, rotation.page_to_panel_point(SMALL.apply(touch)))),
            )
            .unwrap();
            let (result, prompts, display, state) =
                calibrate_with_moves(degrees, panel, &[], &moves, |_, point| point);
            assert_eq!(result.unwrap().unwrap().strip, Some(expected));
            assert_eq!(Area::load_strip(state.path()).unwrap(), Some(expected));
            let moved = prompts
                .iter()
                .filter(|prompt| matches!(prompt, Prompt::Border(..)));
            assert_eq!(moved.count(), moves.len());
            // Two per tap: the button turns black, then white with the new border. And the
            // check mark
            assert_eq!(display.partials, [10, 17]);
        }
    }

    #[test]
    fn a_strip_keeps_a_minimum_size() {
        for side in SIDES {
            let outwards = match side {
                Side::Top | Side::Left => -STEP,
                Side::Bottom | Side::Right => STEP,
            };
            let strip = (0..500).fold(STRIP, |strip, _| {
                move_border(strip, STRIP, MIN_STRIP_SIZE, side, -outwards)
            });
            assert_eq!(strip.width.min(strip.height), MIN_STRIP_SIZE);
            let back = (0..500).fold(strip, |strip, _| {
                move_border(strip, STRIP, MIN_STRIP_SIZE, side, outwards)
            });
            assert_eq!(back, STRIP);
        }
    }

    #[test]
    fn there_is_no_strip_without_space() {
        let full = Calibration::default();
        let (result, prompts, ..) = calibrate(0, full, |_, point| point);
        assert_eq!(result.unwrap().unwrap().strip, None);
        assert_eq!(prompts.last(), Some(&Prompt::Accepted));
        assert!(
            !prompts
                .iter()
                .any(|prompt| matches!(prompt, Prompt::Strip { .. }))
        );
    }

    #[test]
    fn saves_nothing_if_nobody_accepts_the_strip() {
        let (result, _, display, state) = calibrate(0, SMALL, |tap, point| match tap {
            11 => Point { x: 0.3, y: 0.35 },
            _ => point,
        });
        assert_eq!(result.unwrap(), None);
        assert!(!display.has_power);
        assert_eq!(Calibration::load(state.path()).unwrap(), None);
        assert_eq!(Area::load_strip(state.path()).unwrap(), None);
    }

    #[test]
    fn controls_fit_next_to_each_other() {
        for (width, height) in [(907, 566), (510, 700), (960, 300), (300, 300)] {
            let page = Area {
                x: 20,
                y: 100,
                width,
                height,
            };
            let buttons = buttons(page);
            for button in &buttons {
                let (x, y) = button.target;
                let hits = buttons.iter().filter(|other| other.is_hit(x, y)).count();
                assert_eq!(hits, 1, "{width} x {height}: {:?}", button.action);
                for (dx, dy) in [(-1, -1), (1, 1)] {
                    let (x, y) = (x + dx * button.reach, y + dy * button.reach);
                    let hit = buttons.iter().filter(|other| other.is_hit(x, y));
                    assert_eq!(hit.count(), 1, "{width} x {height}: {:?}", button.action);
                }
                let half = controls_distance(page) / 2;
                assert!(x - half >= 20 && x + half <= 20 + width as i32);
                assert!(y - half >= 100 && y + half <= 100 + height as i32);
            }
        }
    }

    #[test]
    fn saves_nothing_if_nobody_accepts_the_page() {
        let (result, prompts, display, state) = calibrate(0, SMALL, |tap, point| match tap {
            10 => Point { x: 0.3, y: 0.35 },
            _ => point,
        });
        assert_eq!(result.unwrap(), None);
        assert!(matches!(prompts.last(), Some(Prompt::Missed(..))));
        assert!(!display.has_power);
        assert_eq!(Calibration::load(state.path()).unwrap(), None);
    }
}
