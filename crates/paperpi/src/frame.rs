//! Black/white pictures of the panel, and what changed between two of them.

use image::GrayImage;
use rusty_waveshare_drivers::epd13in3k::Region;
use rusty_waveshare_drivers::epd13in3k::protocol::{BYTES_PER_ROW, HEIGHT, MONO_BUFFER_LEN, WIDTH};

/// Shades up to this one become black, and from `WHITE_FROM` on white, without a pattern.
const BLACK_UP_TO: u8 = 24;
const WHITE_FROM: u8 = 232;
/// Areas with less contrast than this between neighbors are dithered. Others are text or
/// lines, which are sharper without a pattern.
const FLAT_CONTRAST: u8 = 48;
/// Changes are counted in squares of this size.
const TILE: usize = 8;

/// Order in which the pixels of an 8 x 8 square turn white as it gets brighter.
const BAYER: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

/// A picture with one bit per pixel, as the panel stores it. 1 is white.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame(Vec<u8>);

/// What differs between two frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Change {
    /// Covers all differences, in horizontal steps of eight pixels.
    pub region: Region,
    /// Share of the panel that changed, from 0 to 1. Unlike the size of the region, this
    /// stays small for two small changes in opposite corners.
    pub share: f32,
}

impl Frame {
    /// Converts a picture of the size of the panel.
    ///
    /// Each pixel only depends on its direct neighbors, so a small change of the picture
    /// stays a small change of the frame.
    pub fn from_gray(picture: &GrayImage) -> Result<Self, String> {
        let (width, height) = (usize::from(WIDTH), usize::from(HEIGHT));
        if picture.dimensions() != (WIDTH.into(), HEIGHT.into()) {
            let (width, height) = picture.dimensions();
            return Err(format!(
                "expected {WIDTH} x {HEIGHT} pixels, got {width} x {height}"
            ));
        }
        let shades = picture.as_raw();
        let is_white = |x: usize, y: usize| {
            let shade = shades[y * width + x];
            if shade <= BLACK_UP_TO {
                return false;
            }
            if shade >= WHITE_FROM {
                return true;
            }
            let columns = x.saturating_sub(1)..(x + 2).min(width);
            let neighbors = (y.saturating_sub(1)..(y + 2).min(height))
                .flat_map(|y| &shades[y * width + columns.start..y * width + columns.end]);
            let (darkest, brightest) = neighbors.fold((u8::MAX, 0), |(low, high), &shade| {
                (low.min(shade), high.max(shade))
            });
            if brightest - darkest >= FLAT_CONTRAST {
                shade >= 128
            } else {
                u16::from(shade) > u16::from(BAYER[y % 8][x % 8]) * 4 + 2
            }
        };
        let packed = (0..height)
            .flat_map(|y| (0..width).step_by(8).map(move |x| (x, y)))
            .map(|(x, y)| (x..x + 8).fold(0, |byte, x| byte << 1 | u8::from(is_white(x, y))))
            .collect();
        Ok(Self(packed))
    }

    pub fn white() -> Self {
        Self(vec![u8::MAX; MONO_BUFFER_LEN])
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// `None` if both are the same.
    pub fn change_to(&self, new: &Self) -> Option<Change> {
        let mut tiles = vec![false; BYTES_PER_ROW * usize::from(HEIGHT).div_ceil(TILE)];
        let (mut left, mut right) = (usize::MAX, 0);
        let (mut top, mut bottom) = (usize::MAX, 0);
        for (i, _) in self
            .0
            .iter()
            .zip(&new.0)
            .enumerate()
            .filter(|(_, (old, new))| old != new)
        {
            let (column, y) = (i % BYTES_PER_ROW, i / BYTES_PER_ROW);
            (left, right) = (left.min(column), right.max(column));
            (top, bottom) = (top.min(y), bottom.max(y));
            tiles[y / TILE * BYTES_PER_ROW + column] = true;
        }
        if left == usize::MAX {
            return None;
        }
        let changed = tiles.iter().filter(|&&changed| changed).count();
        Some(Change {
            region: Region::new(
                (left * 8) as u16,
                top as u16,
                ((right - left + 1) * 8) as u16,
                (bottom - top + 1) as u16,
            ),
            share: changed as f32 / tiles.len() as f32,
        })
    }

    /// The part of the picture that `region` covers, as sent to the panel.
    pub fn crop(&self, region: Region) -> Vec<u8> {
        self.rows(region)
            .flat_map(|row| &self.0[row])
            .copied()
            .collect()
    }

    /// Replaces the part that `region` covers.
    pub fn paste(&mut self, cropped: &[u8], region: Region) {
        let width = usize::from(region.width) / 8;
        for (row, new) in self.rows(region).zip(cropped.chunks(width)) {
            self.0[row].copy_from_slice(new);
        }
    }

    fn rows(&self, region: Region) -> impl Iterator<Item = std::ops::Range<usize>> + use<> {
        let (left, width) = (usize::from(region.x) / 8, usize::from(region.width) / 8);
        let top = usize::from(region.y);
        (top..top + usize::from(region.height)).map(move |y| {
            let start = y * BYTES_PER_ROW + left;
            start..start + width
        })
    }

    pub fn to_gray(&self) -> GrayImage {
        GrayImage::from_fn(WIDTH.into(), HEIGHT.into(), |x, y| {
            let byte = self.0[y as usize * BYTES_PER_ROW + x as usize / 8];
            image::Luma([if byte >> (7 - x % 8) & 1 == 1 { 255 } else { 0 }])
        })
    }
}

#[cfg(test)]
mod tests {
    use image::Luma;

    use super::*;

    fn filled(shade: u8) -> GrayImage {
        GrayImage::from_pixel(WIDTH.into(), HEIGHT.into(), Luma([shade]))
    }

    fn draw(picture: &mut GrayImage, (x, y): (u32, u32), (width, height): (u32, u32), shade: u8) {
        for (x, y) in (x..x + width).flat_map(|x| (y..y + height).map(move |y| (x, y))) {
            picture.put_pixel(x, y, Luma([shade]));
        }
    }

    fn frame(picture: &GrayImage) -> Frame {
        Frame::from_gray(picture).unwrap()
    }

    #[test]
    fn same_pictures_have_no_change() {
        let mut picture = filled(180);
        draw(&mut picture, (100, 100), (300, 20), 0);
        assert_eq!(frame(&picture).change_to(&frame(&picture)), None);
    }

    #[test]
    fn a_checkbox_changes_a_small_region_even_on_a_dithered_background() {
        let mut picture = filled(150);
        draw(&mut picture, (0, 300), (960, 200), 90);
        let before = frame(&picture);
        draw(&mut picture, (103, 201), (14, 14), 0);

        let change = before.change_to(&frame(&picture)).unwrap();
        let Region {
            x,
            y,
            width,
            height,
        } = change.region;
        // One pixel around it can change too, since the contrast there does
        assert!((96..=104).contains(&x) && width <= 24, "{change:?}");
        assert!((200..=201).contains(&y) && height <= 16, "{change:?}");
        assert!(change.share < 0.002, "{change:?}");
    }

    #[test]
    fn distant_small_changes_have_a_large_region_but_a_small_share() {
        let before = frame(&filled(255));
        let mut picture = filled(255);
        draw(&mut picture, (0, 0), (8, 8), 0);
        draw(&mut picture, (952, 672), (8, 8), 0);
        let change = before.change_to(&frame(&picture)).unwrap();
        assert_eq!(change.region, Region::new(0, 0, WIDTH, HEIGHT));
        assert_eq!(change.share, 2.0 / (120.0 * 85.0));
    }

    #[test]
    fn a_changed_panel_has_a_share_of_one() {
        let change = frame(&filled(0)).change_to(&Frame::white()).unwrap();
        assert_eq!(change.share, 1.0);
    }

    #[test]
    fn pasting_the_changed_region_gives_the_new_picture() {
        let mut picture = filled(200);
        let mut shown = frame(&picture);
        draw(&mut picture, (333, 77), (130, 45), 20);
        let new = frame(&picture);
        let region = shown.change_to(&new).unwrap().region;
        let cropped = new.crop(region);
        assert_eq!(Some(cropped.len()), region.buffer_len());
        shown.paste(&cropped, region);
        assert_eq!(shown, new);
    }

    #[test]
    fn grays_are_dithered_to_their_brightness() {
        for shade in [40u8, 100, 128, 200] {
            let gray = frame(&filled(shade)).to_gray();
            let white = gray.as_raw().iter().filter(|&&shade| shade == 255).count();
            let brightness = white as f32 / gray.as_raw().len() as f32;
            assert!(
                (brightness - f32::from(shade) / 255.0).abs() < 0.02,
                "{shade}: {brightness}"
            );
        }
    }

    #[test]
    fn text_edges_and_near_white_backgrounds_have_no_pattern() {
        let mut picture = filled(245);
        draw(&mut picture, (100, 100), (1, 50), 110); // antialiased edge
        draw(&mut picture, (101, 100), (3, 50), 0);
        draw(&mut picture, (104, 100), (1, 50), 160);
        let gray = frame(&picture).to_gray();
        for y in 101..149 {
            let row: Vec<_> = (98..107).map(|x| gray.get_pixel(x, y)[0]).collect();
            assert_eq!(row, [255, 255, 0, 0, 0, 0, 255, 255, 255]);
        }
    }

    #[test]
    fn packs_the_leftmost_pixel_into_the_highest_bit() {
        let mut picture = filled(255);
        draw(&mut picture, (0, 0), (1, 1), 0);
        assert_eq!(frame(&picture).bytes()[0], 0b0111_1111);
        assert_eq!(frame(&picture).to_gray().get_pixel(0, 0)[0], 0);
        assert_eq!(frame(&picture).to_gray().get_pixel(1, 0)[0], 255);
    }

    #[test]
    fn rejects_other_sizes() {
        assert!(Frame::from_gray(&GrayImage::new(680, 960)).is_err());
    }
}
