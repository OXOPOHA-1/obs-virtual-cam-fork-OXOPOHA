//! Diagnostic: shows what OBS is currently sending to each virtual camera.
//!
//! `cargo run --release -p vcam-core --example probe [seconds] [dump.nv12]`
//! Exits with code 0 if at least one camera delivered moving frames. With a second argument the
//! newest frame of the first live camera is written to that file as raw NV12, to be viewed with
//! `ffmpeg -f rawvideo -pix_fmt nv12 -s WxH -i dump.nv12 frame.png`.

use std::time::{Duration, Instant};

use vcam_core::audio::AudioReader;
use vcam_core::video::{ReadResult, VideoReader};
use vcam_core::CAMERA_NAMES;

fn main() {
    let seconds: f64 = std::env::args().nth(1).and_then(|arg| arg.parse().ok()).unwrap_or(2.0);
    let mut dump = std::env::args().nth(2);
    let mut any_live = false;

    for (index, name) in CAMERA_NAMES.iter().enumerate() {
        let Some(mut reader) = VideoReader::open(index) else {
            println!("{name:<12} not in use");
            continue;
        };
        let info = reader.info();
        let begin = Instant::now();
        let (mut frames, mut size, mut luma_sum, mut distinct) = (0u32, (0, 0), 0u64, std::collections::BTreeSet::new());
        while begin.elapsed() < Duration::from_secs_f64(seconds) {
            let result = reader.read(false, |frame| {
                size = (frame.width, frame.height);
                // A cheap fingerprint: enough to tell a moving picture from a frozen one.
                let sample: u64 = frame.luma.iter().step_by(997).map(|&v| v as u64).sum();
                luma_sum = sample / (frame.luma.len() as u64 / 997).max(1);
                distinct.insert(sample);
            });
            if result == ReadResult::New {
                frames += 1;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let fps = frames as f64 / begin.elapsed().as_secs_f64();
        println!(
            "{:<12} {:?}: {}x{} (queue for up to {}x{}), source {:.2} fps, measured {:.2} fps, mean luma {}, {} distinct frames, keep aspect: {}",
            name,
            info.state,
            size.0,
            size.1,
            info.max_width,
            info.max_height,
            1e9 / info.frame_interval_ns.max(1) as f64,
            fps,
            luma_sum,
            distinct.len(),
            info.keep_aspect,
        );
        any_live |= frames > 1;
        if frames > 0 {
            if let Some(path) = dump.take() {
                let mut raw = Vec::new();
                reader.read(true, |frame| {
                    raw.clear();
                    raw.extend_from_slice(frame.luma);
                    raw.extend_from_slice(frame.chroma);
                });
                match std::fs::write(&path, &raw) {
                    Ok(()) => println!("             wrote {} bytes of NV12 to {path}", raw.len()),
                    Err(error) => println!("             could not write {path}: {error}"),
                }
            }
        }
    }

    match AudioReader::open() {
        Some(reader) => {
            let before = reader.write_position();
            std::thread::sleep(Duration::from_millis(500));
            let rate = (reader.write_position() - before) as f64 * 2.0;
            println!("{:<12} {:?}: {:.0} bytes/s (192000 expected)", vcam_core::AUDIO_NAME, reader.state(), rate);
        }
        None => println!("{:<12} not in use", vcam_core::AUDIO_NAME),
    }
    std::process::exit(if any_live { 0 } else { 1 });
}
