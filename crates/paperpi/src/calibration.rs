//! Where the touch panel sits on the display.

use std::error::Error;
use std::fs;
use std::io;
use std::path::Path;

use rusty_waveshare_drivers::epd13in3k::protocol::{HEIGHT, WIDTH};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::orientation::{Point, Rotation};

const FILE_NAME: &str = "touch-calibration.json";
const MARGINS_FILE_NAME: &str = "touch-margins.json";
const STRIP_FILE_NAME: &str = "strip.json";
/// A smaller area can only be a mistake.
pub const MIN_AREA_SIZE: u32 = 100;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// The first two rows of a matrix that turns positions on the touch panel into positions
/// on the display, as in `LIBINPUT_CALIBRATION_MATRIX`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Calibration(pub [f32; 6]);

impl Default for Calibration {
    /// The touch panel covers the whole display.
    fn default() -> Self {
        Self([1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
    }
}

impl Calibration {
    /// The result can be outside of the display.
    pub fn apply(self, Point { x, y }: Point) -> Point {
        let [a, b, c, d, e, f] = self.0;
        Point {
            x: a * x + b * y + c,
            y: d * x + e * y + f,
        }
    }

    /// The best fit for pairs of a position on the touch panel and one on the display.
    /// `None` if they are on one line.
    pub fn fit(pairs: &[(Point, Point)]) -> Option<Self> {
        // Least squares: solves `squares * row = products` for both rows
        let mut squares = [[0.0; 3]; 3];
        let mut products = [[0.0; 3]; 2];
        for (touch, display) in pairs {
            let touch = [f64::from(touch.x), f64::from(touch.y), 1.0];
            for i in 0..3 {
                for j in 0..3 {
                    squares[i][j] += touch[i] * touch[j];
                }
                products[0][i] += touch[i] * f64::from(display.x);
                products[1][i] += touch[i] * f64::from(display.y);
            }
        }
        let scale = determinant(&squares);
        if scale.abs() < 1e-6 {
            return None;
        }
        let mut matrix = [0.0; 6];
        for (row, product) in products.iter().enumerate() {
            for column in 0..3 {
                let mut replaced = squares;
                for i in 0..3 {
                    replaced[i][column] = product[i];
                }
                matrix[row * 3 + column] = (determinant(&replaced) / scale) as f32;
            }
        }
        Some(Self(matrix))
    }

    /// The largest distance in pixels between a touch and where it should be.
    pub fn error(self, pairs: &[(Point, Point)]) -> f32 {
        let distance = |&(touch, display): &(Point, Point)| {
            let result = self.apply(touch);
            let x = (result.x - display.x) * f32::from(WIDTH);
            let y = (result.y - display.y) * f32::from(HEIGHT);
            x.hypot(y)
        };
        pairs.iter().map(distance).fold(0.0, f32::max)
    }

    /// The pair that fits the least to all others, and its distance to them in pixels. More
    /// strict than `error`, as a wrong pair in a corner bends the whole fit towards it.
    pub fn outlier(pairs: &[(Point, Point)]) -> Option<(usize, f32)> {
        let distance = |i: usize| {
            let mut others = pairs.to_vec();
            let pair = others.remove(i);
            Some((i, Self::fit(&others)?.error(&[pair])))
        };
        (0..pairs.len())
            .filter_map(distance)
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
    }

    /// The part of the display below the touch panel.
    pub fn area(self, rotation: Rotation) -> Result<Area> {
        let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]
            .map(|(x, y)| rotation.panel_to_page(self.apply(Point { x, y })));
        let (width, height) = rotation.page_size();
        // The inner two, as a touch panel is never perfectly straight
        let inner = |mut positions: [f32; 4], size: u32| {
            positions.sort_by(f32::total_cmp);
            let pixel = |position: f32| (position.clamp(0.0, 1.0) * size as f32).round() as u32;
            (pixel(positions[1]), pixel(positions[2]))
        };
        let (left, right) = inner(corners.map(|corner| corner.x), width);
        let (top, bottom) = inner(corners.map(|corner| corner.y), height);
        let area = Area {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        };
        area.check()
    }

    /// The result of the last calibration, if any.
    pub fn load(state_dir: &Path) -> Result<Option<Self>> {
        load(&state_dir.join(FILE_NAME))
    }

    pub fn store(&self, state_dir: &Path) -> io::Result<()> {
        store(self, &state_dir.join(FILE_NAME))
    }
}

/// Pixels at the sides of the touch panel that the page leaves out, seen upright. For
/// touch panels that reach below their frame, where nobody can see them. Negative ones let
/// the page reach further than the touch panel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Margins {
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

impl Margins {
    /// The opposite of `Area::without`: what turns `area` into `page`.
    pub fn between(area: Area, page: Area) -> Self {
        let distance = |from: u32, to: u32| to as i32 - from as i32;
        Self {
            top: distance(area.y, page.y),
            right: distance(page.x + page.width, area.x + area.width),
            bottom: distance(page.y + page.height, area.y + area.height),
            left: distance(area.x, page.x),
        }
    }

    /// The result of the last calibration, if any.
    pub fn load(state_dir: &Path) -> Result<Option<Self>> {
        load(&state_dir.join(MARGINS_FILE_NAME))
    }

    pub fn store(&self, state_dir: &Path) -> io::Result<()> {
        store(self, &state_dir.join(MARGINS_FILE_NAME))
    }
}

fn load<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        content => serde_json::from_slice(&content?)
            .map(Some)
            .map_err(|error| format!("{}: {error}", path.display()).into()),
    }
}

fn store(value: &impl Serialize, path: &Path) -> io::Result<()> {
    let new = path.with_extension("new");
    fs::write(&new, serde_json::to_vec(value)?)?;
    fs::File::open(&new)?.sync_all()?;
    fs::rename(new, path)
}

fn determinant(m: &[[f64; 3]; 3]) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

/// A part of the display in pixels, seen upright.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Area {
    /// Never reaches beyond the display.
    pub fn without(self, margins: Margins, rotation: Rotation) -> Result<Self> {
        let Margins {
            top,
            right,
            bottom,
            left,
        } = margins;
        let (page_width, page_height) = rotation.page_size();
        // Start and size, without leaving the display
        let shrink = |start: u32, size: u32, before: i32, after: i32, max: u32| {
            let end = (i64::from(start + size) - i64::from(after)).clamp(0, max.into());
            let start = (i64::from(start) + i64::from(before)).clamp(0, max.into());
            (start as u32, (end - start).max(0) as u32)
        };
        let (x, width) = shrink(self.x, self.width, left, right, page_width);
        let (y, height) = shrink(self.y, self.height, top, bottom, page_height);
        Self {
            x,
            y,
            width,
            height,
        }
        .check()
    }

    /// The part above the touch panel that can be seen, as the last calibration found it.
    pub fn load_strip(state_dir: &Path) -> Result<Option<Self>> {
        load(&state_dir.join(STRIP_FILE_NAME))
    }

    /// Forgets the last one if there is none anymore.
    pub fn store_strip(strip: Option<Self>, state_dir: &Path) -> io::Result<()> {
        let path = state_dir.join(STRIP_FILE_NAME);
        match strip {
            Some(strip) => store(&strip, &path),
            None => match fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            },
        }
    }

    fn check(self) -> Result<Self> {
        if self.width < MIN_AREA_SIZE || self.height < MIN_AREA_SIZE {
            return Err(format!("there is only space for {self}").into());
        }
        Ok(self)
    }
}

impl std::fmt::Display for Area {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            x,
            y,
            width,
            height,
        } = self;
        write!(
            f,
            "{width} x {height} pixels, {x} from the left and {y} from the top"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn at(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    /// In the middle at the bottom, with a strip above it
    const SMALL: Calibration = Calibration([0.75, 0.0, 0.125, 0.0, 0.8, 0.2]);

    #[test]
    fn finds_the_area_of_a_small_touch_panel() {
        let area = SMALL.area(Rotation::None).unwrap();
        assert_eq!(
            area,
            Area {
                x: 120,
                y: 136,
                width: 720,
                height: 544
            }
        );
        // Upside down, the strip is at the bottom
        let area = SMALL.area(Rotation::Half).unwrap();
        assert_eq!(
            area,
            Area {
                x: 120,
                y: 0,
                width: 720,
                height: 544
            }
        );
    }

    #[test]
    fn covers_everything_without_a_calibration() {
        for (rotation, width, height) in [(Rotation::None, 960, 680), (Rotation::Quarter, 680, 960)]
        {
            let area = Calibration::default().area(rotation).unwrap();
            assert_eq!(
                area,
                Area {
                    x: 0,
                    y: 0,
                    width,
                    height
                }
            );
        }
    }

    #[test]
    fn stays_on_the_display() {
        let area = Calibration([1.2, 0.0, -0.1, 0.0, 0.9, 0.15])
            .area(Rotation::None)
            .unwrap();
        assert_eq!(
            area,
            Area {
                x: 0,
                y: 102,
                width: 960,
                height: 578
            }
        );
        assert!(
            Calibration([0.05, 0.0, 0.5, 0.0, 0.8, 0.2])
                .area(Rotation::None)
                .is_err()
        );
    }

    #[test]
    fn fits_shifted_mirrored_and_tilted_panels() {
        let touches = [
            at(0.1, 0.1),
            at(0.9, 0.1),
            at(0.1, 0.9),
            at(0.9, 0.9),
            at(0.5, 0.5),
        ];
        for original in [
            SMALL,
            Calibration([-0.75, 0.01, 0.875, -0.02, -0.8, 1.0]),
            Calibration([0.0, 0.75, 0.125, -0.8, 0.0, 1.0]),
        ] {
            let pairs = touches.map(|touch| (touch, original.apply(touch)));
            let fitted = Calibration::fit(&pairs).unwrap();
            assert!(fitted.error(&pairs) < 0.1);
            for (a, b) in original.0.iter().zip(fitted.0) {
                assert!((a - b).abs() < 1e-4, "{original:?} {fitted:?}");
            }
        }
    }

    #[test]
    fn notices_swapped_taps_and_lines() {
        let mut pairs = [at(0.1, 0.1), at(0.9, 0.1), at(0.1, 0.9), at(0.9, 0.9)]
            .map(|touch| (touch, SMALL.apply(touch)));
        (pairs[0].0, pairs[1].0) = (pairs[1].0, pairs[0].0);
        assert!(Calibration::fit(&pairs).unwrap().error(&pairs) > 100.0);

        let line = [0.1, 0.5, 0.9].map(|x| (at(x, x), at(x, x)));
        assert_eq!(Calibration::fit(&line), None);
    }

    #[test]
    fn leaves_out_the_margins() {
        let area = SMALL.area(Rotation::None).unwrap();
        let margins = Margins {
            top: 10,
            right: 5,
            bottom: 0,
            left: 20,
        };
        let expected = Area {
            x: 140,
            y: 146,
            width: 695,
            height: 534,
        };
        assert_eq!(area.without(margins, Rotation::None).unwrap(), expected);
        assert_eq!(Margins::between(area, expected), margins);
        assert_eq!(
            area.without(Margins::default(), Rotation::None).unwrap(),
            area
        );
        for top in [9999, i32::MAX] {
            let margins = Margins { top, ..margins };
            assert!(area.without(margins, Rotation::None).is_err());
        }

        // Larger than the touch panel, but not than the display
        let margins = Margins {
            top: -16,
            right: i32::MIN,
            bottom: -16,
            left: -8,
        };
        let expected = Area {
            x: 112,
            y: 120,
            width: 848,
            height: 560,
        };
        assert_eq!(area.without(margins, Rotation::None).unwrap(), expected);
        let margins = Margins {
            top: 10,
            right: -5,
            bottom: 0,
            left: 20,
        };

        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Margins::load(dir.path()).unwrap(), None);
        margins.store(dir.path()).unwrap();
        assert_eq!(Margins::load(dir.path()).unwrap(), Some(margins));
    }

    #[test]
    fn remembers_the_strip_until_there_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let strip = Some(Area {
            x: 8,
            y: 4,
            width: 900,
            height: 90,
        });
        for strip in [None, strip, None] {
            Area::store_strip(strip, dir.path()).unwrap();
            assert_eq!(Area::load_strip(dir.path()).unwrap(), strip);
        }
    }

    #[test]
    fn remembers_the_calibration() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Calibration::load(dir.path()).unwrap(), None);
        SMALL.store(dir.path()).unwrap();
        assert_eq!(Calibration::load(dir.path()).unwrap(), Some(SMALL));
    }
}
