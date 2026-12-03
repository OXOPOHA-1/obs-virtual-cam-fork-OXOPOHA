//! Lock-free video frame queue in shared memory.
//!
//! The writer (OBS) publishes NV12 frames into a small ring of slots. Readers (one per application
//! that opened the camera) never block the writer: each slot carries a sequence number that is odd
//! while the slot is being written, so a reader can tell when a frame it copied was torn and retry.
//!
//! Frames are stored tightly packed: `width * height` luma bytes followed by `width * height / 2`
//! interleaved chroma bytes. Width and height are always even.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::shm::{CreateError, Mapping};
use crate::{QueueState, MAX_CAMERAS};

const MAGIC: u32 = u32::from_le_bytes(*b"OVCV");
const VERSION: u32 = 1;

/// Smallest and largest frame the queue accepts.
pub const MIN_DIMENSION: u32 = 16;
pub const MAX_DIMENSION: u32 = 8192;

/// Largest value of the "buffered frames" setting.
pub const MAX_DELAY_FRAMES: u32 = 30;

/// Slots that exist on top of the configured delay, so the writer never laps a reader mid-copy.
const SPARE_SLOTS: u32 = 3;

#[repr(C)]
struct Header {
    magic: u32,
    version: u32,
    header_size: u32,
    slot_stride: u32,
    capacity: u32,
    max_width: u32,
    max_height: u32,
    state: AtomicU32,
    frame_interval_ns: AtomicU64,
    write_count: AtomicU64,
    delay_frames: AtomicU32,
    keep_aspect: AtomicU32,
    /// When the newest frame was published, on the [`crate::clock`] timeline.
    last_publish: AtomicU64,
}

#[repr(C)]
struct SlotHeader {
    /// `2 * n + 1` while frame `n` is being written, `2 * n + 2` once it is complete.
    seq: AtomicU64,
    timestamp_ns: AtomicU64,
    width: AtomicU32,
    height: AtomicU32,
    reserved: [u32; 2],
}

const HEADER_SIZE: usize = std::mem::size_of::<Header>();
const SLOT_HEADER_SIZE: usize = std::mem::size_of::<SlotHeader>();
const _: () = assert!(HEADER_SIZE == 64);
const _: () = assert!(SLOT_HEADER_SIZE == 32);

/// Name of the shared-memory section behind camera `index` (zero-based).
pub fn mapping_name(index: usize) -> String {
    format!("OBS-VirtualCam.v4.Video{}", index + 1)
}

fn nv12_size(width: u32, height: u32) -> usize {
    width as usize * height as usize * 3 / 2
}

fn valid_dimensions(width: u32, height: u32) -> bool {
    width >= MIN_DIMENSION
        && height >= MIN_DIMENSION
        && width <= MAX_DIMENSION
        && height <= MAX_DIMENSION
        && width % 2 == 0
        && height % 2 == 0
}

/// Returns `true` if some writer currently owns camera `index`.
pub fn in_use(index: usize) -> bool {
    index < MAX_CAMERAS && Mapping::exists(&mapping_name(index))
}

/// The producing side of the queue. Dropping it marks the queue as stopped.
pub struct VideoWriter {
    map: Mapping,
    capacity: u32,
    max_width: u32,
    max_height: u32,
    slot_stride: usize,
    count: u64,
}

impl VideoWriter {
    /// Creates the queue for camera `index`.
    ///
    /// `max_width` x `max_height` is the largest frame that will ever be written; smaller frames
    /// are fine. `delay_frames` is how many frames readers stay behind the newest one.
    pub fn create(index: usize, max_width: u32, max_height: u32, frame_interval_ns: u64, delay_frames: u32) -> Result<Self, CreateError> {
        if index >= MAX_CAMERAS || !valid_dimensions(max_width, max_height) {
            return Err(CreateError::InvalidSize);
        }
        let delay_frames = delay_frames.min(MAX_DELAY_FRAMES);
        let capacity = delay_frames + SPARE_SLOTS;
        let slot_stride = (SLOT_HEADER_SIZE + nv12_size(max_width, max_height) + 63) & !63;
        let total = HEADER_SIZE + slot_stride * capacity as usize;

        let map = Mapping::create(&mapping_name(index), total)?;
        unsafe {
            let header = map.as_ptr() as *mut Header;
            (*header).magic = MAGIC;
            (*header).version = VERSION;
            (*header).header_size = HEADER_SIZE as u32;
            (*header).slot_stride = slot_stride as u32;
            (*header).capacity = capacity;
            (*header).max_width = max_width;
            (*header).max_height = max_height;
            (*header).frame_interval_ns.store(frame_interval_ns, Ordering::Relaxed);
            (*header).delay_frames.store(delay_frames, Ordering::Relaxed);
            (*header).state.store(QueueState::Starting as u32, Ordering::Release);
        }
        Ok(VideoWriter { map, capacity, max_width, max_height, slot_stride, count: 0 })
    }

    fn header(&self) -> &Header {
        unsafe { &*(self.map.as_ptr() as *const Header) }
    }

    pub fn max_size(&self) -> (u32, u32) {
        (self.max_width, self.max_height)
    }

    /// Changes how many frames readers stay behind. Clamped to what the ring was created for.
    pub fn set_delay(&self, delay_frames: u32) {
        let limit = self.capacity - SPARE_SLOTS;
        self.header().delay_frames.store(delay_frames.min(limit), Ordering::Relaxed);
    }

    /// Tells readers whether to letterbox (true) or stretch (false) when sizes differ.
    pub fn set_keep_aspect(&self, keep: bool) {
        self.header().keep_aspect.store(keep as u32, Ordering::Relaxed);
    }

    /// Publishes one frame. `fill` receives the luma plane and the interleaved chroma plane,
    /// both tightly packed for `width` x `height`. Returns `false` if the size is not acceptable.
    pub fn write(&mut self, width: u32, height: u32, timestamp_ns: u64, fill: impl FnOnce(&mut [u8], &mut [u8])) -> bool {
        if !valid_dimensions(width, height) || width > self.max_width || height > self.max_height {
            return false;
        }
        let slot_index = (self.count % self.capacity as u64) as usize;
        let luma_len = width as usize * height as usize;
        unsafe {
            let slot = self.map.as_ptr().add(HEADER_SIZE + slot_index * self.slot_stride);
            let slot_header = &*(slot as *const SlotHeader);
            slot_header.seq.store(self.count * 2 + 1, Ordering::SeqCst);
            slot_header.width.store(width, Ordering::Relaxed);
            slot_header.height.store(height, Ordering::Relaxed);
            slot_header.timestamp_ns.store(timestamp_ns, Ordering::Relaxed);

            let data = slot.add(SLOT_HEADER_SIZE);
            let luma = std::slice::from_raw_parts_mut(data, luma_len);
            let chroma = std::slice::from_raw_parts_mut(data.add(luma_len), luma_len / 2);
            fill(luma, chroma);

            slot_header.seq.store(self.count * 2 + 2, Ordering::SeqCst);
        }
        self.count += 1;
        let header = self.header();
        header.last_publish.store(crate::clock::now(), Ordering::Relaxed);
        header.write_count.store(self.count, Ordering::Release);
        header.state.store(QueueState::Ready as u32, Ordering::Release);
        true
    }
}

impl Drop for VideoWriter {
    fn drop(&mut self) {
        self.header().state.store(QueueState::Stopped as u32, Ordering::Release);
    }
}

/// Snapshot of the queue's parameters.
#[derive(Clone, Copy, Debug)]
pub struct VideoInfo {
    pub state: QueueState,
    pub max_width: u32,
    pub max_height: u32,
    pub frame_interval_ns: u64,
    pub keep_aspect: bool,
    pub write_count: u64,
    /// When the newest frame was published, in 100 ns units on the [`crate::clock`] timeline.
    pub last_publish: u64,
}

/// A frame borrowed from the queue for the duration of a read callback.
pub struct Frame<'a> {
    pub width: u32,
    pub height: u32,
    pub timestamp_ns: u64,
    pub luma: &'a [u8],
    pub chroma: &'a [u8],
}

/// Outcome of [`VideoReader::read`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadResult {
    /// Nothing has been written yet.
    Empty,
    /// The newest eligible frame is the one delivered last time.
    Unchanged,
    /// The callback was given a new, complete frame.
    New,
}

/// The consuming side of the queue.
pub struct VideoReader {
    map: Mapping,
    capacity: u32,
    max_width: u32,
    max_height: u32,
    slot_stride: usize,
    last: Option<u64>,
}

impl VideoReader {
    /// Opens camera `index` if a writer has created it and the layout is one we understand.
    pub fn open(index: usize) -> Option<Self> {
        if index >= MAX_CAMERAS {
            return None;
        }
        let map = Mapping::open(&mapping_name(index))?;
        if map.len() < HEADER_SIZE {
            return None;
        }
        let (capacity, max_width, max_height, slot_stride) = unsafe {
            let header = &*(map.as_ptr() as *const Header);
            if header.magic != MAGIC || header.version != VERSION || header.header_size as usize != HEADER_SIZE {
                return None;
            }
            (header.capacity, header.max_width, header.max_height, header.slot_stride as usize)
        };
        // Never trust sizes read from shared memory: check they fit inside the view we mapped.
        if !(SPARE_SLOTS..=MAX_DELAY_FRAMES + SPARE_SLOTS).contains(&capacity) || !valid_dimensions(max_width, max_height) {
            return None;
        }
        if slot_stride < SLOT_HEADER_SIZE + nv12_size(max_width, max_height) {
            return None;
        }
        let needed = slot_stride.checked_mul(capacity as usize)?.checked_add(HEADER_SIZE)?;
        if needed > map.len() {
            return None;
        }
        Some(VideoReader { map, capacity, max_width, max_height, slot_stride, last: None })
    }

    /// Reads the parameters of camera `index` without keeping the queue open.
    pub fn peek(index: usize) -> Option<VideoInfo> {
        Self::open(index).map(|reader| reader.info())
    }

    fn header(&self) -> &Header {
        unsafe { &*(self.map.as_ptr() as *const Header) }
    }

    pub fn info(&self) -> VideoInfo {
        let header = self.header();
        VideoInfo {
            state: QueueState::from_raw(header.state.load(Ordering::Acquire)),
            max_width: self.max_width,
            max_height: self.max_height,
            frame_interval_ns: header.frame_interval_ns.load(Ordering::Relaxed),
            keep_aspect: header.keep_aspect.load(Ordering::Relaxed) != 0,
            write_count: header.write_count.load(Ordering::Acquire),
            last_publish: header.last_publish.load(Ordering::Relaxed),
        }
    }

    /// Hands the newest eligible frame to `consume`, unless it was already delivered.
    ///
    /// With `repeat` set the frame is handed over even if it was delivered before, and the result
    /// says whether it was new. That lets a caller render straight from shared memory into a
    /// fresh output buffer every time, without keeping a private copy of the last frame.
    ///
    /// `consume` may be called more than once if the writer overwrote the slot mid-copy; only the
    /// last call is guaranteed to have seen a consistent frame.
    pub fn read(&mut self, repeat: bool, mut consume: impl FnMut(&Frame<'_>)) -> ReadResult {
        let header = self.header();
        for _ in 0..4 {
            let count = header.write_count.load(Ordering::Acquire);
            if count == 0 {
                return ReadResult::Empty;
            }
            let delay = (header.delay_frames.load(Ordering::Relaxed)).min(self.capacity - SPARE_SLOTS) as u64;
            let target = (count - 1).saturating_sub(delay);
            let seen = self.last == Some(target);
            if seen && !repeat {
                return ReadResult::Unchanged;
            }

            let slot_index = (target % self.capacity as u64) as usize;
            let expected = target * 2 + 2;
            unsafe {
                let slot = self.map.as_ptr().add(HEADER_SIZE + slot_index * self.slot_stride);
                let slot_header = &*(slot as *const SlotHeader);
                if slot_header.seq.load(Ordering::SeqCst) != expected {
                    continue;
                }
                let width = slot_header.width.load(Ordering::Relaxed);
                let height = slot_header.height.load(Ordering::Relaxed);
                let timestamp_ns = slot_header.timestamp_ns.load(Ordering::Relaxed);
                if !valid_dimensions(width, height) || width > self.max_width || height > self.max_height {
                    continue;
                }
                let luma_len = width as usize * height as usize;
                let data = slot.add(SLOT_HEADER_SIZE) as *const u8;
                let frame = Frame {
                    width,
                    height,
                    timestamp_ns,
                    luma: std::slice::from_raw_parts(data, luma_len),
                    chroma: std::slice::from_raw_parts(data.add(luma_len), luma_len / 2),
                };
                consume(&frame);
                if slot_header.seq.load(Ordering::SeqCst) == expected {
                    self.last = Some(target);
                    return if seen { ReadResult::Unchanged } else { ReadResult::New };
                }
            }
        }
        // The writer kept overwriting the slot under us; whatever `consume` saw may be torn.
        ReadResult::Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each test uses its own camera index so they can run in parallel.

    #[test]
    fn round_trip_and_delay() {
        let mut writer = VideoWriter::create(0, 64, 32, 33_333_333, 1).expect("create");
        assert!(in_use(0));
        assert_eq!(VideoWriter::create(0, 64, 32, 1, 0).err(), Some(CreateError::InUse));

        let mut reader = VideoReader::open(0).expect("open");
        assert_eq!(reader.info().state, QueueState::Starting);
        assert_eq!(reader.read(false, |_| panic!("no frame yet")), ReadResult::Empty);

        for n in 0..10u8 {
            assert!(writer.write(64, 32, n as u64, |luma, chroma| {
                luma.fill(n);
                chroma.fill(100 + n);
            }));
        }
        assert_eq!(reader.info().state, QueueState::Ready);

        // With a delay of one frame the reader sees frame 8 while 9 is the newest.
        let mut seen = None;
        assert_eq!(
            reader.read(false, |frame| {
                assert_eq!((frame.width, frame.height), (64, 32));
                assert_eq!(frame.luma.len(), 64 * 32);
                assert_eq!(frame.chroma.len(), 64 * 16);
                assert!(frame.luma.iter().all(|&v| v == frame.luma[0]));
                seen = Some((frame.luma[0], frame.chroma[0], frame.timestamp_ns));
            }),
            ReadResult::New
        );
        assert_eq!(seen, Some((8, 108, 8)));
        assert_eq!(reader.read(false, |_| panic!("unchanged")), ReadResult::Unchanged);
        let mut repeated = 0;
        assert_eq!(reader.read(true, |frame| repeated = frame.luma[0]), ReadResult::Unchanged);
        assert_eq!(repeated, 8);
        assert!(reader.info().last_publish > 0);

        writer.set_delay(0);
        assert_eq!(reader.read(false, |frame| seen = Some((frame.luma[0], frame.chroma[0], frame.timestamp_ns))), ReadResult::New);
        assert_eq!(seen, Some((9, 109, 9)));

        drop(writer);
        assert_eq!(reader.info().state, QueueState::Stopped);
        drop(reader);
        assert!(!in_use(0));
    }

    #[test]
    fn rejects_bad_sizes() {
        assert_eq!(VideoWriter::create(1, 63, 32, 1, 0).err(), Some(CreateError::InvalidSize));
        assert_eq!(VideoWriter::create(1, 64, 0, 1, 0).err(), Some(CreateError::InvalidSize));
        assert_eq!(VideoWriter::create(9, 64, 32, 1, 0).err(), Some(CreateError::InvalidSize));

        let mut writer = VideoWriter::create(1, 64, 32, 1, 0).expect("create");
        assert!(!writer.write(128, 32, 0, |_, _| panic!("too wide")));
        assert!(!writer.write(62, 31, 0, |_, _| panic!("odd height")));
        // Smaller frames than the maximum are accepted and reported with their own size.
        assert!(writer.write(32, 16, 0, |luma, _| luma.fill(7)));
        let mut reader = VideoReader::open(1).expect("open");
        let mut size = (0, 0);
        assert_eq!(reader.read(false, |frame| size = (frame.width, frame.height)), ReadResult::New);
        assert_eq!(size, (32, 16));
    }

    #[test]
    fn concurrent_reader_never_sees_a_torn_frame() {
        let mut writer = VideoWriter::create(2, 320, 240, 1, 0).expect("create");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader_stop = stop.clone();
        let reader_thread = std::thread::spawn(move || {
            let mut reader = VideoReader::open(2).expect("open");
            let mut scratch = vec![0u8; 320 * 240];
            let mut frames = 0u32;
            while !reader_stop.load(Ordering::Relaxed) {
                let result = reader.read(false, |frame| scratch.copy_from_slice(frame.luma));
                if result == ReadResult::New {
                    let first = scratch[0];
                    assert!(scratch.iter().all(|&v| v == first), "torn frame delivered");
                    frames += 1;
                }
            }
            frames
        });
        for n in 0..3000u32 {
            writer.write(320, 240, n as u64, |luma, _| luma.fill(n as u8));
        }
        stop.store(true, Ordering::Relaxed);
        assert!(reader_thread.join().expect("reader thread") > 0);
    }
}
