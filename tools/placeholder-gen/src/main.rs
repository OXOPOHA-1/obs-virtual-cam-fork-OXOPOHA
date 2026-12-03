//! Turns `crates/vcam-core/assets/camera-off-cat.svg` and the caption in each language into
//! `crates/vcam-core/assets/placeholder.bin`, which the camera embeds.
//!
//! The camera DLL must stay tiny and dependency-free, so it cannot render SVG or text itself.
//! This tool does that once, on the developer's machine, and stores plain coverage masks
//! (0 = background, 255 = fully inside the drawing), run-length encoded.
//!
//! Run from the repository root after changing the art or the captions:
//!
//! ```text
//! cargo run --release --manifest-path tools/placeholder-gen/Cargo.toml
//! ```
//!
//! File layout: `"VCPH"`, u16 entry count, then per entry `u16 width, u16 height, u32 length`,
//! then the encoded masks back to back. Entry 0 is the icon, the rest are captions in the
//! order of `CAPTIONS`. All integers are little-endian.

use resvg::{tiny_skia, usvg};

/// Side of the square icon mask. The camera scales it to about a third of the frame height.
const ICON_SIZE: u32 = 640;
/// Caption font size in mask pixels, matching the proportions of the reference design.
const FONT_SIZE: u32 = 104;
/// Height of every caption mask, so all languages share one baseline.
const CAPTION_HEIGHT: u32 = 152;
const CAPTION_CANVAS_WIDTH: u32 = 1800;

/// Captions in the order `vcam_core::placeholder::Language` numbers them.
const CAPTIONS: [&str; 3] = ["Camera is off", "Не включена", "Не ввімкнена"];

fn render(svg: &str, width: u32, height: u32, options: &usvg::Options) -> Vec<u8> {
    let tree = usvg::Tree::from_str(svg, options).expect("valid SVG");
    let size = tree.size();
    let mut pixmap = tiny_skia::Pixmap::new(width, height).expect("pixmap");
    let transform = tiny_skia::Transform::from_scale(width as f32 / size.width(), height as f32 / size.height());
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    pixmap.pixels().iter().map(|pixel| pixel.alpha()).collect()
}

/// PackBits-style encoding: a control byte below 128 is followed by that many plus one literal
/// bytes; a control byte of 128 or more repeats the next byte `control - 126` times.
fn encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let mut run = 1;
        while i + run < data.len() && data[i + run] == data[i] && run < 129 {
            run += 1;
        }
        if run >= 2 {
            out.push((run + 126) as u8);
            out.push(data[i]);
            i += run;
            continue;
        }
        let start = i;
        while i < data.len() && i - start < 128 && !(i + 1 < data.len() && data[i + 1] == data[i]) {
            i += 1;
        }
        out.push((i - start - 1) as u8);
        out.extend_from_slice(&data[start..i]);
    }
    out
}

fn main() {
    let assets = std::path::Path::new("crates/vcam-core/assets");
    let mut options = usvg::Options::default();
    options.fontdb_mut().load_system_fonts();

    let mut masks: Vec<(u32, u32, Vec<u8>)> = Vec::new();

    // The drawing is translucent white in the source file; the mask wants plain coverage.
    let icon = std::fs::read_to_string(assets.join("camera-off-cat.svg")).expect("read the icon (run from the repository root)");
    let icon = icon.replace("opacity=\".445\"", "opacity=\"1\"");
    masks.push((ICON_SIZE, ICON_SIZE, render(&icon, ICON_SIZE, ICON_SIZE, &options)));

    for caption in CAPTIONS {
        let svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\
             <text x=\"{x}\" y=\"{y}\" text-anchor=\"middle\" font-family=\"Segoe UI\" font-size=\"{FONT_SIZE}\" fill=\"white\">{caption}</text></svg>",
            w = CAPTION_CANVAS_WIDTH,
            h = CAPTION_HEIGHT,
            x = CAPTION_CANVAS_WIDTH / 2,
            y = CAPTION_HEIGHT * 7 / 10,
        );
        let full = render(&svg, CAPTION_CANVAS_WIDTH, CAPTION_HEIGHT, &options);
        // Trim the empty margins left and right, keeping the width even.
        let column_used = |x: u32| (0..CAPTION_HEIGHT).any(|y| full[(y * CAPTION_CANVAS_WIDTH + x) as usize] != 0);
        let left = (0..CAPTION_CANVAS_WIDTH).find(|&x| column_used(x)).expect("the caption rendered nothing: is Segoe UI installed?");
        let right = (0..CAPTION_CANVAS_WIDTH).rev().find(|&x| column_used(x)).unwrap();
        let left = left.saturating_sub(2) & !1;
        let width = ((right + 3 - left) + 1) & !1;
        let mut cropped = Vec::with_capacity((width * CAPTION_HEIGHT) as usize);
        for y in 0..CAPTION_HEIGHT {
            let row = (y * CAPTION_CANVAS_WIDTH + left) as usize;
            cropped.extend_from_slice(&full[row..row + width as usize]);
        }
        masks.push((width, CAPTION_HEIGHT, cropped));
    }

    let mut file = Vec::from(*b"VCPH");
    file.extend_from_slice(&(masks.len() as u16).to_le_bytes());
    let encoded: Vec<Vec<u8>> = masks.iter().map(|(_, _, pixels)| encode(pixels)).collect();
    for ((width, height, _), data) in masks.iter().zip(&encoded) {
        file.extend_from_slice(&(*width as u16).to_le_bytes());
        file.extend_from_slice(&(*height as u16).to_le_bytes());
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    }
    for data in &encoded {
        file.extend_from_slice(data);
    }
    let path = assets.join("placeholder.bin");
    std::fs::write(&path, &file).expect("write placeholder.bin");
    for (index, (width, height, _)) in masks.iter().enumerate() {
        println!("mask {index}: {width}x{height}, {} bytes encoded", encoded[index].len());
    }
    println!("wrote {} ({} bytes)", path.display(), file.len());
}
