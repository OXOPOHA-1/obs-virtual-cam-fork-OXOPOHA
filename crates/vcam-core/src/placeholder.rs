//! The "camera is off" picture applications see while OBS is not sending anything: a line
//! drawing of a cat with a short caption in the user's language.
//!
//! The art lives in `assets/placeholder.bin` as run-length encoded coverage masks, produced from
//! `assets/camera-off-cat.svg` by `tools/placeholder-gen`. Here they are only scaled to the frame
//! and blended in, so the camera needs neither an SVG renderer nor a font.

use windows::Win32::Globalization::GetUserDefaultUILanguage;

use crate::convert::{halve_plane, Renderer};

static DATA: &[u8] = include_bytes!("../assets/placeholder.bin");

/// Luma of the background and of the drawing (limited range).
pub const BACKGROUND: u8 = 28;
const FOREGROUND: u8 = 120;

/// Diameter of the icon relative to the shorter side of the frame.
const ICON_SHARE: f32 = 0.38;
/// Space between the icon and the caption mask, as a share of the icon's size. (The mask has
/// some blank space of its own above the letters, so the visible gap is a little larger.)
const CAPTION_GAP: f32 = 0.10;

/// Languages the caption exists in. The numbering matches the order of the masks in the asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    English = 0,
    Russian = 1,
    Ukrainian = 2,
}

impl Language {
    /// The language of the user's Windows interface, falling back to English.
    pub fn system() -> Self {
        // The low ten bits of a LANGID are the primary language.
        match unsafe { GetUserDefaultUILanguage() } & 0x3FF {
            0x19 => Language::Russian,
            0x22 => Language::Ukrainian,
            _ => Language::English,
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code.to_ascii_lowercase().as_str() {
            "en" => Some(Language::English),
            "ru" => Some(Language::Russian),
            "uk" | "ua" => Some(Language::Ukrainian),
            _ => None,
        }
    }
}

struct Mask {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

/// Undoes the PackBits-style encoding described in `tools/placeholder-gen`.
fn decode(mut data: &[u8], length: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(length);
    while let [control, rest @ ..] = data {
        if *control < 128 {
            let count = *control as usize + 1;
            out.extend_from_slice(rest.get(..count)?);
            data = &rest[count..];
        } else {
            let value = *rest.first()?;
            out.resize(out.len() + *control as usize - 126, value);
            data = &rest[1..];
        }
        if out.len() > length {
            return None;
        }
    }
    (out.len() == length).then_some(out)
}

/// Reads mask `index` out of the embedded asset.
fn load(index: usize) -> Option<Mask> {
    let u16_at = |offset: usize| Some(u16::from_le_bytes(DATA.get(offset..offset + 2)?.try_into().ok()?) as usize);
    let u32_at = |offset: usize| Some(u32::from_le_bytes(DATA.get(offset..offset + 4)?.try_into().ok()?) as usize);
    if DATA.get(..4)? != b"VCPH" {
        return None;
    }
    let count = u16_at(4)?;
    if index >= count {
        return None;
    }
    // Entries are 8 bytes each; the encoded masks follow the table in the same order.
    let mut offset = 6 + count * 8;
    for entry in 0..index {
        offset += u32_at(6 + entry * 8 + 4)?;
    }
    let entry = 6 + index * 8;
    let (width, height, length) = (u16_at(entry)?, u16_at(entry + 2)?, u32_at(entry + 4)?);
    let pixels = decode(DATA.get(offset..offset + length)?, width * height)?;
    Some(Mask { width, height, pixels })
}

/// Scales a mask, box-filtering first when shrinking a lot so thin lines do not break up.
fn resize(renderer: &mut Renderer, mut mask: Mask, width: usize, height: usize) -> Mask {
    while mask.width >= width * 2 && mask.height >= height * 2 && mask.width % 2 == 0 && mask.height % 2 == 0 {
        let mut smaller = Vec::new();
        halve_plane(&mask.pixels, mask.width, mask.height, 1, &mut smaller);
        mask = Mask { width: mask.width / 2, height: mask.height / 2, pixels: smaller };
    }
    if (mask.width, mask.height) == (width, height) {
        return mask;
    }
    let mut pixels = vec![0u8; width * height];
    renderer.scale_plane(&mask.pixels, mask.width, mask.height, 1, &mut pixels, width, width, height);
    Mask { width, height, pixels }
}

/// Blends a mask into the luma plane with its top-left corner at (`left`, `top`), clipped.
fn blend(luma: &mut [u8], frame_width: usize, frame_height: usize, mask: &Mask, left: isize, top: isize) {
    let range = (FOREGROUND - BACKGROUND) as u32;
    for row in 0..mask.height {
        let y = top + row as isize;
        if y < 0 || y >= frame_height as isize {
            continue;
        }
        let line = &mut luma[y as usize * frame_width..][..frame_width];
        for (column, &coverage) in mask.pixels[row * mask.width..][..mask.width].iter().enumerate() {
            let x = left + column as isize;
            if coverage != 0 && x >= 0 && (x as usize) < frame_width {
                // Where two masks touch, keep whichever is brighter.
                let value = BACKGROUND + ((range * coverage as u32 + 127) / 255) as u8;
                line[x as usize] = line[x as usize].max(value);
            }
        }
    }
}

/// Draws the icon and the caption, centred, onto a luma plane already filled with [`BACKGROUND`].
pub(crate) fn draw(renderer: &mut Renderer, luma: &mut [u8], width: usize, height: usize, language: Language) {
    let (Some(icon), Some(caption)) = (load(0), load(1 + language as usize)) else {
        return; // A damaged asset costs the drawing, never the camera.
    };
    let mut icon_size = ((width.min(height) as f32 * ICON_SHARE) as usize).max(16);
    let mut scale = icon_size as f32 / icon.width as f32;
    // On a very narrow frame the caption decides the size, not the icon.
    let widest = width as f32 * 0.92;
    if caption.width as f32 * scale > widest {
        scale = widest / caption.width as f32;
        icon_size = ((icon.width as f32 * scale) as usize).max(16);
    }
    let caption_width = ((caption.width as f32 * scale) as usize).max(2);
    let caption_height = ((caption.height as f32 * scale) as usize).max(2);

    let caption_offset = icon_size as isize + (icon_size as f32 * CAPTION_GAP) as isize;
    let total = caption_offset + caption_height as isize;
    let top = (height as isize - total) / 2;

    let icon = resize(renderer, icon, icon_size, icon_size);
    blend(luma, width, height, &icon, (width as isize - icon_size as isize) / 2, top);
    let caption = resize(renderer, caption, caption_width, caption_height);
    blend(luma, width, height, &caption, (width as isize - caption_width as isize) / 2, top + caption_offset);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_is_complete() {
        let icon = load(0).expect("icon");
        assert_eq!((icon.width, icon.height), (640, 640));
        assert!(icon.pixels.contains(&255) && icon.pixels.contains(&0));
        for language in [Language::English, Language::Russian, Language::Ukrainian] {
            let caption = load(1 + language as usize).expect("caption");
            assert!(caption.width > 200 && caption.height == 152, "{language:?}");
            assert!(caption.pixels.contains(&255));
        }
        assert!(load(4).is_none());
    }

    #[test]
    fn decoder_rejects_garbage() {
        assert_eq!(decode(&[1, 7, 8, 130, 9], 6), Some(vec![7, 8, 9, 9, 9, 9]));
        assert_eq!(decode(&[1, 7], 2), None, "literal run cut short");
        assert_eq!(decode(&[200], 74), None, "repeat without a value");
        assert_eq!(decode(&[130, 9], 3), None, "more data than declared");
        assert_eq!(decode(&[0, 5], 2), None, "less data than declared");
    }

    #[test]
    fn drawing_is_centred_and_fits_every_size() {
        let mut renderer = Renderer::new();
        for &(width, height) in &[(1920usize, 1080usize), (640, 360), (320, 240), (64, 64), (1080, 1920), (32, 32)] {
            for language in [Language::English, Language::Russian, Language::Ukrainian] {
                let mut luma = vec![BACKGROUND; width * height];
                draw(&mut renderer, &mut luma, width, height, language);
                let lit: Vec<usize> = (0..width * height).filter(|&i| luma[i] > BACKGROUND + 40).collect();
                assert!(!lit.is_empty(), "{width}x{height} {language:?}: nothing drawn");
                let (min_x, max_x) = lit.iter().fold((width, 0), |(lo, hi), &i| (lo.min(i % width), hi.max(i % width)));
                let centre = (min_x + max_x) as f32 / 2.0;
                assert!((centre - width as f32 / 2.0).abs() <= width as f32 * 0.03 + 2.0, "{width}x{height} {language:?}: off centre");
                assert!(luma.iter().all(|&v| (BACKGROUND..=FOREGROUND).contains(&v)));
            }
        }
    }
}
