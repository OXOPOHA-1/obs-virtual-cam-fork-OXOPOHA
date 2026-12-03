//! Writes the "camera is off" picture as raw NV12, for documentation screenshots.
//!
//! `cargo run --release -p vcam-core --example placeholder -- en 1280 720 out.nv12`
//! then `ffmpeg -f rawvideo -pix_fmt nv12 -s 1280x720 -i out.nv12 out.png`.

use vcam_core::convert::{PixelFormat, Renderer};
use vcam_core::placeholder::Language;

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [language, width, height, path] = arguments.as_slice() else {
        eprintln!("usage: placeholder <en|ru|uk> <width> <height> <output.nv12>");
        std::process::exit(2);
    };
    let language = Language::from_code(language).expect("language must be en, ru or uk");
    let (width, height): (u32, u32) = (width.parse().expect("width"), height.parse().expect("height"));
    let mut frame = vec![0u8; PixelFormat::Nv12.frame_size(width, height)];
    Renderer::new().render_placeholder(PixelFormat::Nv12, width, height, language, &mut frame);
    std::fs::write(path, frame).expect("write output");
}
