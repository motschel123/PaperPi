//! How the panel is mounted.

use image::{GrayImage, imageops};
use rusty_waveshare_drivers::epd13in3k::protocol::{HEIGHT, WIDTH};
use serde::Deserialize;

/// A position on a surface, from 0 to 1 in both directions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

/// Clockwise rotation of the page on the panel, in degrees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(try_from = "u16")]
pub enum Rotation {
    #[default]
    None,
    Quarter,
    Half,
    ThreeQuarters,
}

impl TryFrom<u16> for Rotation {
    type Error = String;

    fn try_from(degrees: u16) -> Result<Self, String> {
        match degrees {
            0 => Ok(Self::None),
            90 => Ok(Self::Quarter),
            180 => Ok(Self::Half),
            270 => Ok(Self::ThreeQuarters),
            _ => Err(format!("rotation is 0, 90, 180 or 270, not {degrees}")),
        }
    }
}

impl Rotation {
    /// Width and height of the page in pixels.
    pub fn page_size(self) -> (u32, u32) {
        match self {
            Self::None | Self::Half => (WIDTH.into(), HEIGHT.into()),
            Self::Quarter | Self::ThreeQuarters => (HEIGHT.into(), WIDTH.into()),
        }
    }

    pub fn page_to_panel(self, page: GrayImage) -> GrayImage {
        match self {
            Self::None => page,
            Self::Quarter => imageops::rotate90(&page),
            Self::Half => imageops::rotate180(&page),
            Self::ThreeQuarters => imageops::rotate270(&page),
        }
    }

    /// The opposite of `panel_to_page`.
    pub fn page_to_panel_point(self, point: Point) -> Point {
        let opposite = match self {
            Self::Quarter => Self::ThreeQuarters,
            Self::ThreeQuarters => Self::Quarter,
            Self::None | Self::Half => self,
        };
        opposite.panel_to_page(point)
    }

    pub fn panel_to_page(self, Point { x, y }: Point) -> Point {
        match self {
            Self::None => Point { x, y },
            Self::Quarter => Point { x: y, y: 1.0 - x },
            Self::Half => Point {
                x: 1.0 - x,
                y: 1.0 - y,
            },
            Self::ThreeQuarters => Point { x: 1.0 - y, y: x },
        }
    }
}

#[cfg(test)]
mod tests {
    use image::Luma;

    use super::*;

    #[test]
    fn a_touch_hits_what_the_panel_shows_there() {
        for degrees in [0, 90, 180, 270] {
            let rotation = Rotation::try_from(degrees).unwrap();
            let (width, height) = rotation.page_size();
            let mut page = GrayImage::new(width, height);
            page.put_pixel(100, 250, Luma([255]));

            let panel = rotation.page_to_panel(page);
            assert_eq!(panel.dimensions(), (WIDTH.into(), HEIGHT.into()));
            let (x, y, _) = panel
                .enumerate_pixels()
                .find(|(.., shade)| shade[0] == 255)
                .unwrap();
            let touch = Point {
                x: (x as f32 + 0.5) / f32::from(WIDTH),
                y: (y as f32 + 0.5) / f32::from(HEIGHT),
            };
            let on_page = rotation.panel_to_page(touch);
            let pixel = (
                (on_page.x * width as f32) as u32,
                (on_page.y * height as f32) as u32,
            );
            assert_eq!(pixel, (100, 250), "{degrees} degrees");
            let back = rotation.page_to_panel_point(on_page);
            assert!((back.x - touch.x).abs() < 1e-6 && (back.y - touch.y).abs() < 1e-6);
        }
    }
}
