//! Renders an SVG file to a PNG at a given scale, for documentation images.
//!
//! `cargo run --release --manifest-path tools/placeholder-gen/Cargo.toml --bin render-svg -- in.svg out.png 2`

use resvg::{tiny_skia, usvg};

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [input, output, scale] = arguments.as_slice() else {
        eprintln!("usage: render-svg <input.svg> <output.png> <scale>");
        std::process::exit(2);
    };
    let scale: f32 = scale.parse().expect("scale must be a number");
    let mut options = usvg::Options::default();
    options.fontdb_mut().load_system_fonts();
    let tree = usvg::Tree::from_str(&std::fs::read_to_string(input).expect("read input"), &options).expect("valid SVG");
    let size = tree.size();
    let (width, height) = ((size.width() * scale).round() as u32, (size.height() * scale).round() as u32);
    let mut pixmap = tiny_skia::Pixmap::new(width, height).expect("pixmap");
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap.save_png(output).expect("write output");
    println!("wrote {output} ({width}x{height})");
}
