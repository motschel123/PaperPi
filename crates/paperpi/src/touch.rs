//! Input from the touch panel.

use std::path::PathBuf;

use serde::Deserialize;

use crate::calibration::{Calibration, Margins};
use crate::orientation::Point;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Settings {
    /// Input device, like `/dev/input/by-id/...-event`. Finds one if not set.
    pub device: Option<PathBuf>,
    /// Uses the result of `paperpi calibrate` if not set.
    pub calibration: Option<Calibration>,
    /// Uses the result of `paperpi calibrate` if not set.
    pub margins: Option<Margins>,
}

/// What a finger does, with its position on the panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Touch {
    Down(Point),
    Move(Point),
    Up,
}

// From linux/input-event-codes.h
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
const BTN_TOUCH: u16 = 0x14a;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;

/// Lowest and highest value of an axis.
#[derive(Debug, Clone, Copy)]
pub struct Axis {
    pub min: i32,
    pub max: i32,
}

impl Axis {
    fn scale(self, value: i32) -> f32 {
        (value - self.min) as f32 / (self.max - self.min).max(1) as f32
    }
}

/// Turns input events into touches. Follows one finger, which the kernel reports for
/// multi-touch panels too.
pub struct Decoder {
    axes: [Axis; 2],
    calibration: Calibration,
    position: [i32; 2],
    is_down: bool,
    was_down: bool,
    has_moved: bool,
}

impl Decoder {
    pub fn new(axes: [Axis; 2], calibration: Calibration) -> Self {
        Self {
            axes,
            calibration,
            position: axes.map(|axis| axis.min),
            is_down: false,
            was_down: false,
            has_moved: false,
        }
    }

    pub fn decode(&mut self, kind: u16, code: u16, value: i32) -> Option<Touch> {
        match (kind, code) {
            (EV_KEY, BTN_TOUCH) => self.is_down = value != 0,
            (EV_ABS, ABS_X | ABS_Y) => {
                self.position[usize::from(code)] = value;
                self.has_moved = true;
            }
            (EV_SYN, SYN_REPORT) => {
                let was_down = std::mem::replace(&mut self.was_down, self.is_down);
                let has_moved = std::mem::take(&mut self.has_moved);
                return match (was_down, self.is_down) {
                    (false, true) => Some(Touch::Down(self.point())),
                    (true, true) if has_moved => Some(Touch::Move(self.point())),
                    (true, false) => Some(Touch::Up),
                    _ => None,
                };
            }
            _ => {}
        }
        None
    }

    fn point(&self) -> Point {
        let [x, y] = [0, 1].map(|i| self.axes[i].scale(self.position[i]));
        let point = self.calibration.apply(Point { x, y });
        Point {
            x: point.x.clamp(0.0, 1.0),
            y: point.y.clamp(0.0, 1.0),
        }
    }
}

#[cfg(target_os = "linux")]
pub use device::listen;

#[cfg(target_os = "linux")]
mod device {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::Sender;
    use std::thread;
    use std::time::Duration;

    use evdev::{AbsoluteAxisCode, Device, KeyCode, PropType};

    use super::{ABS_X, ABS_Y, Axis, Decoder, EV_ABS, Touch};
    use crate::calibration::Calibration;

    const RETRY_DELAY: Duration = Duration::from_secs(5);

    /// Sends touches in the background. Waits for the device if it isn't there, so that it
    /// can be plugged in later.
    pub fn listen(path: Option<PathBuf>, calibration: Calibration, touches: Sender<Touch>) {
        thread::spawn(move || {
            let mut last_problem = String::new();
            loop {
                let problem = match open(path.as_deref()).and_then(|device| {
                    println!("Touch panel: {}", device.name().unwrap_or("unnamed"));
                    last_problem.clear();
                    forward(device, calibration, &touches)
                }) {
                    Ok(()) => return,
                    Err(error) => error.to_string(),
                };
                if problem != last_problem {
                    eprintln!("No touch input, still trying: {problem}");
                    last_problem = problem;
                }
                thread::sleep(RETRY_DELAY);
            }
        });
    }

    fn open(path: Option<&Path>) -> io::Result<Device> {
        if let Some(path) = path {
            return Device::open(path);
        }
        evdev::enumerate()
            .map(|(_, device)| device)
            .find(is_touch_panel)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "found no touch panel"))
    }

    fn is_touch_panel(device: &Device) -> bool {
        // Laptop touch pads don't have this property
        device.properties().contains(PropType::DIRECT)
            && device
                .supported_keys()
                .is_some_and(|keys| keys.contains(KeyCode::BTN_TOUCH))
            && device
                .supported_absolute_axes()
                .is_some_and(|axes| axes.contains(AbsoluteAxisCode::ABS_X))
    }

    /// Returns once nobody listens anymore.
    fn forward(
        mut device: Device,
        calibration: Calibration,
        touches: &Sender<Touch>,
    ) -> io::Result<()> {
        let state = device.get_abs_state()?;
        let axes = [AbsoluteAxisCode::ABS_X, AbsoluteAxisCode::ABS_Y].map(|code| {
            let axis = state[usize::from(code.0)];
            Axis {
                min: axis.minimum,
                max: axis.maximum,
            }
        });
        let mut decoder = Decoder::new(axes, calibration);
        // The kernel only tells about positions that differ from the last ones
        decoder.decode(EV_ABS, ABS_X, state[usize::from(ABS_X)].value);
        decoder.decode(EV_ABS, ABS_Y, state[usize::from(ABS_Y)].value);
        loop {
            for event in device.fetch_events()? {
                let touch = decoder.decode(event.event_type().0, event.code(), event.value());
                if touch.is_some_and(|touch| touches.send(touch).is_err()) {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AXES: [Axis; 2] = [
        Axis { min: 0, max: 4000 },
        Axis {
            min: 100,
            max: 1100,
        },
    ];
    const SYNC: (u16, u16, i32) = (EV_SYN, SYN_REPORT, 0);

    fn decode(calibration: Calibration, events: &[(u16, u16, i32)]) -> Vec<Touch> {
        let mut decoder = Decoder::new(AXES, calibration);
        events
            .iter()
            .filter_map(|&(kind, code, value)| decoder.decode(kind, code, value))
            .collect()
    }

    #[test]
    fn decodes_a_swipe() {
        let touches = decode(
            Calibration::default(),
            &[
                (EV_KEY, BTN_TOUCH, 1),
                (EV_ABS, ABS_X, 1000),
                (EV_ABS, ABS_Y, 600),
                SYNC,
                SYNC, // nothing new
                (EV_ABS, ABS_X, 2000),
                SYNC,
                (EV_KEY, BTN_TOUCH, 0),
                SYNC,
            ],
        );
        assert_eq!(
            touches,
            [
                Touch::Down(Point { x: 0.25, y: 0.5 }),
                Touch::Move(Point { x: 0.5, y: 0.5 }),
                Touch::Up,
            ]
        );
    }

    #[test]
    fn ignores_movement_without_a_touch() {
        assert_eq!(
            decode(Calibration::default(), &[(EV_ABS, ABS_X, 5), SYNC]),
            []
        );
    }

    #[test]
    fn calibrates_a_panel_with_swapped_and_mirrored_axes() {
        let touches = decode(
            Calibration([0.0, 1.0, 0.0, -1.0, 0.0, 1.0]),
            &[
                (EV_KEY, BTN_TOUCH, 1),
                (EV_ABS, ABS_X, 1000),
                (EV_ABS, ABS_Y, 600),
                SYNC,
            ],
        );
        assert_eq!(touches, [Touch::Down(Point { x: 0.5, y: 0.75 })]);
    }
}
