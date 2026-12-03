//! The streaming thread: paces delivery, pulls frames out of shared memory and hands media
//! samples to the downstream filter.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use windows::Win32::Media::DirectShow::{IMediaSample, IMemAllocator, IMemInputPin, ALLOCATOR_PROPERTIES};
use windows::Win32::Media::IReferenceClock;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use vcam_core::audio::{self, AudioReader};
use vcam_core::clock::{self, Sleeper, UNITS_PER_SECOND};
use vcam_core::convert::{Nv12, Renderer};
use vcam_core::placeholder::Language;
use vcam_core::video::{ReadResult, VideoReader};
use vcam_core::QueueState;

use crate::device::Device;
use crate::filter::Core;
use crate::media_type::{Format, VideoFormat};
use crate::ComSend;

/// How often to look for OBS when it is not sending: twice a second.
const REOPEN_INTERVAL: u64 = UNITS_PER_SECOND / 2;
/// A queue that has not moved for this long belongs to a writer that died without saying so.
const STALE_AFTER: u64 = UNITS_PER_SECOND * 2;
/// Wake up this long after OBS publishes a frame, so it is certain to be complete: 1.5 ms.
const PHASE_MARGIN: u64 = 15_000;

/// Default audio sample: 10 ms.
const AUDIO_CHUNK: usize = (audio::BYTES_PER_SECOND / 100) as usize;

/// Size of one audio sample, honouring what an application suggested through
/// `IAMBufferNegotiation` (that is how capture applications ask for lower latency).
pub(crate) fn audio_chunk_bytes(suggested: &ALLOCATOR_PROPERTIES) -> usize {
    let align = audio::BLOCK_ALIGN as usize;
    if suggested.cbBuffer > 0 {
        let wanted = (suggested.cbBuffer as usize / align * align).clamp(align * 64, audio::BYTES_PER_SECOND as usize / 5);
        return wanted;
    }
    AUDIO_CHUNK
}

pub(crate) struct Worker {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Worker {
    pub fn start(
        core: Arc<Core>,
        format: Format,
        input: IMemInputPin,
        allocator: IMemAllocator,
        reference_clock: Option<IReferenceClock>,
        suggested: ALLOCATOR_PROPERTIES,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let pointers = ComSend((input, allocator, reference_clock));
        let thread = std::thread::Builder::new()
            .name("obs-virtualcam stream".into())
            .spawn(move || {
                let pointers = pointers;
                let (input, allocator, reference_clock) = pointers.0;
                let initialised = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
                let output = Output { core, input, allocator, reference_clock, stop: thread_stop };
                match (output.core.device, format) {
                    (Device::Camera(index), Format::Video(video)) => output.run_video(index, video),
                    _ => output.run_audio(audio_chunk_bytes(&suggested)),
                }
                drop(output);
                if initialised {
                    unsafe { CoUninitialize() };
                }
            })
            .expect("spawn streaming thread");
        Worker { stop, thread }
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn join(self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.thread.join();
    }
}

/// A media sample together with the memory it owns.
struct Buffer {
    sample: IMediaSample,
    pointer: *mut u8,
    length: usize,
}

impl Buffer {
    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the allocator handed this block to us alone until the sample is delivered,
        // and `acquire` checked that it is at least `length` bytes long.
        unsafe { std::slice::from_raw_parts_mut(self.pointer, self.length) }
    }
}

struct Output {
    core: Arc<Core>,
    input: IMemInputPin,
    allocator: IMemAllocator,
    reference_clock: Option<IReferenceClock>,
    stop: Arc<AtomicBool>,
}

impl Output {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Stream time "now": time since `Run` on the graph's clock, or on ours if it has none.
    fn stream_time(&self) -> i64 {
        if let Some(reference) = &self.reference_clock {
            if let Ok(time) = unsafe { reference.GetTime() } {
                return (time - self.core.run_start.load(Ordering::SeqCst)).max(0);
            }
        }
        clock::now().saturating_sub(self.core.run_clock.load(Ordering::SeqCst)) as i64
    }

    /// Gets an empty sample, or `None` if the allocator is shutting down.
    fn acquire(&self, needed: usize) -> Option<Buffer> {
        let mut sample: Option<IMediaSample> = None;
        unsafe {
            self.allocator.GetBuffer(&mut sample, None, None, 0).ok()?;
            let sample = sample?;
            let pointer = sample.GetPointer().ok()?;
            if pointer.is_null() || (sample.GetSize() as usize) < needed {
                return None;
            }
            Some(Buffer { sample, pointer, length: needed })
        }
    }

    fn deliver(&self, sample: &IMediaSample, length: usize, start: i64, end: i64, discontinuity: bool) {
        unsafe {
            let _ = sample.SetActualDataLength(length as i32);
            let _ = sample.SetTime(Some(&start), Some(&end));
            let _ = sample.SetMediaTime(None, None);
            let _ = sample.SetSyncPoint(true);
            let _ = sample.SetPreroll(false);
            let _ = sample.SetDiscontinuity(discontinuity);
            // A failure here means the graph is stopping or flushing; the loop notices on its own.
            let _ = self.input.Receive(sample);
        }
    }

    fn run_video(&self, index: usize, format: VideoFormat) {
        let sleeper = Sleeper::new();
        let interval = format.interval.max(1) as u64;
        let frame_size = format.frame_size();
        let mut renderer = Renderer::new();
        let mut placeholder: Vec<u8> = Vec::new();

        let mut reader: Option<VideoReader> = None;
        let mut next_open = 0u64;
        let mut last_progress = 0u64;
        let mut last_count = 0u64;

        let mut deadline = clock::now();
        let mut generation = u32::MAX;
        let mut previous_start = -1i64;

        while !self.stopping() {
            deadline += interval;
            let now = clock::now();
            // After a stall (debugger, suspended laptop) start a fresh schedule instead of bursting.
            if deadline + interval * 4 < now || deadline > now + interval * 4 {
                deadline = now + interval;
            }

            // Phase lock: when OBS runs at our frame rate, wake up just after it publishes, so
            // every frame is delivered once with minimal delay instead of drifting through it.
            if let Some(info) = reader.as_ref().map(|reader| reader.info()) {
                let source_interval = info.frame_interval_ns / 100;
                let same_rate = source_interval > 0 && source_interval.abs_diff(interval) * 50 < interval;
                if info.state == QueueState::Ready && same_rate && info.last_publish > 0 {
                    let target = info.last_publish + PHASE_MARGIN;
                    let offset = (deadline as i64 - target as i64).rem_euclid(interval as i64);
                    let error = if offset > interval as i64 / 2 { offset - interval as i64 } else { offset };
                    // Correct gradually; a hard jump would show up as jitter downstream.
                    let step = error.clamp(-(interval as i64) / 8, interval as i64 / 8);
                    deadline = (deadline as i64 - step) as u64;
                }
            }

            sleeper.sleep_until(deadline);
            if self.stopping() {
                break;
            }
            if !self.core.running.load(Ordering::SeqCst) {
                continue; // Paused: a live source produces nothing until Run.
            }

            let Some(mut acquired) = self.acquire(frame_size) else {
                continue;
            };
            let buffer = acquired.bytes();

            let now = clock::now();
            if reader.is_none() && now >= next_open {
                next_open = now + REOPEN_INTERVAL;
                reader = VideoReader::open(index);
                last_progress = now;
                last_count = 0;
            }

            let mut drawn = false;
            if let Some(active) = reader.as_mut() {
                let info = active.info();
                if info.write_count != last_count {
                    last_count = info.write_count;
                    last_progress = now;
                }
                if info.state == QueueState::Stopped || now.saturating_sub(last_progress) > STALE_AFTER {
                    // Let go of the mapping so OBS can create a fresh one.
                    reader = None;
                    next_open = now + REOPEN_INTERVAL;
                } else {
                    let result = active.read(true, |frame| {
                        let source = Nv12 { width: frame.width, height: frame.height, luma: frame.luma, chroma: frame.chroma };
                        renderer.render(source, format.pixel, format.width, format.height, info.keep_aspect, buffer);
                    });
                    drawn = result != ReadResult::Empty;
                }
            }
            if !drawn {
                if placeholder.len() != frame_size {
                    placeholder.resize(frame_size, 0);
                    renderer.render_placeholder(format.pixel, format.width, format.height, Language::system(), &mut placeholder);
                }
                buffer.copy_from_slice(&placeholder);
            }

            let current_generation = self.core.run_generation.load(Ordering::SeqCst);
            let discontinuity = current_generation != generation;
            if discontinuity {
                generation = current_generation;
                previous_start = -1;
            }
            let start = self.stream_time().max(previous_start + 1);
            previous_start = start;
            self.deliver(&acquired.sample, frame_size, start, start + format.interval, discontinuity);
        }
    }

    fn run_audio(&self, chunk: usize) {
        let sleeper = Sleeper::new();
        let duration = chunk as u64 * UNITS_PER_SECOND / audio::BYTES_PER_SECOND as u64;

        let mut reader: Option<AudioReader> = None;
        let mut next_open = 0u64;
        let mut last_progress = 0u64;
        let mut last_position = 0u64;

        let mut deadline = clock::now();
        let mut generation = u32::MAX;
        let mut next_start = 0i64;

        while !self.stopping() {
            deadline += duration;
            let now = clock::now();
            if deadline + duration * 8 < now || deadline > now + duration * 8 {
                deadline = now + duration;
            }
            sleeper.sleep_until(deadline);
            if self.stopping() {
                break;
            }
            if !self.core.running.load(Ordering::SeqCst) {
                continue;
            }

            let Some(mut acquired) = self.acquire(chunk) else {
                continue;
            };
            let buffer = acquired.bytes();

            let now = clock::now();
            if reader.is_none() && now >= next_open {
                next_open = now + REOPEN_INTERVAL;
                reader = AudioReader::open();
                last_progress = now;
                last_position = 0;
            }

            let mut filled = false;
            if let Some(active) = reader.as_mut() {
                let position = active.write_position();
                if position != last_position {
                    last_position = position;
                    last_progress = now;
                }
                if active.state() == QueueState::Stopped || now.saturating_sub(last_progress) > STALE_AFTER {
                    reader = None;
                    next_open = now + REOPEN_INTERVAL;
                } else {
                    filled = active.read(buffer);
                }
            }
            if !filled {
                buffer.fill(0); // Silence keeps downstream clocks running.
            }

            let current_generation = self.core.run_generation.load(Ordering::SeqCst);
            let discontinuity = current_generation != generation;
            if discontinuity {
                generation = current_generation;
                next_start = self.stream_time();
            }
            // Audio timestamps are contiguous: each sample starts where the previous one ended.
            let stream = self.stream_time();
            if (stream - next_start).abs() > UNITS_PER_SECOND as i64 / 2 {
                next_start = stream;
            }
            let start = next_start;
            next_start += duration as i64;
            self.deliver(&acquired.sample, chunk, start, next_start, discontinuity);
        }
    }
}
