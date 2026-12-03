//! Audio ring buffer in shared memory: 16-bit stereo PCM at 48 kHz.
//!
//! The writer appends bytes and advances a single monotonically increasing position. Each reader
//! keeps its own position and stays a small, fixed distance behind the writer.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::shm::{CreateError, Mapping};
use crate::QueueState;

const MAGIC: u32 = u32::from_le_bytes(*b"OVCA");
const VERSION: u32 = 1;

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
pub const BITS_PER_SAMPLE: u32 = 16;
/// Bytes per sample frame (all channels).
pub const BLOCK_ALIGN: u32 = CHANNELS * BITS_PER_SAMPLE / 8;
pub const BYTES_PER_SECOND: u32 = SAMPLE_RATE * BLOCK_ALIGN;

/// One second of audio.
const CAPACITY: u32 = BYTES_PER_SECOND;
/// How far behind the writer a reader starts: 40 ms.
const TARGET_LATENCY: u64 = (BYTES_PER_SECOND / 25) as u64;
/// A reader that fell further behind than this jumps forward: 250 ms.
const MAX_LATENCY: u64 = (BYTES_PER_SECOND / 4) as u64;

#[repr(C)]
struct Header {
    magic: u32,
    version: u32,
    header_size: u32,
    capacity: u32,
    sample_rate: u32,
    channels: u32,
    state: AtomicU32,
    reserved0: u32,
    write_pos: AtomicU64,
    reserved1: [u64; 3],
}

const HEADER_SIZE: usize = std::mem::size_of::<Header>();
const _: () = assert!(HEADER_SIZE == 64);

pub const MAPPING_NAME: &str = "OBS-VirtualCam.v4.Audio";

/// The producing side. Dropping it marks the queue as stopped.
pub struct AudioWriter {
    map: Mapping,
    pos: u64,
}

impl AudioWriter {
    pub fn create() -> Result<Self, CreateError> {
        let map = Mapping::create(MAPPING_NAME, HEADER_SIZE + CAPACITY as usize)?;
        unsafe {
            let header = map.as_ptr() as *mut Header;
            (*header).magic = MAGIC;
            (*header).version = VERSION;
            (*header).header_size = HEADER_SIZE as u32;
            (*header).capacity = CAPACITY;
            (*header).sample_rate = SAMPLE_RATE;
            (*header).channels = CHANNELS;
            (*header).state.store(QueueState::Starting as u32, Ordering::Release);
        }
        Ok(AudioWriter { map, pos: 0 })
    }

    fn header(&self) -> &Header {
        unsafe { &*(self.map.as_ptr() as *const Header) }
    }

    /// Appends interleaved PCM. `data.len()` should be a multiple of [`BLOCK_ALIGN`].
    pub fn push(&mut self, data: &[u8]) {
        let capacity = CAPACITY as usize;
        // More than the ring holds: only the tail can survive anyway.
        let data = if data.len() > capacity { &data[data.len() - capacity..] } else { data };
        let offset = (self.pos % capacity as u64) as usize;
        let first = data.len().min(capacity - offset);
        unsafe {
            let ring = self.map.as_ptr().add(HEADER_SIZE);
            std::ptr::copy_nonoverlapping(data.as_ptr(), ring.add(offset), first);
            std::ptr::copy_nonoverlapping(data.as_ptr().add(first), ring, data.len() - first);
        }
        self.pos += data.len() as u64;
        let header = self.header();
        header.write_pos.store(self.pos, Ordering::Release);
        header.state.store(QueueState::Ready as u32, Ordering::Release);
    }
}

impl Drop for AudioWriter {
    fn drop(&mut self) {
        self.header().state.store(QueueState::Stopped as u32, Ordering::Release);
    }
}

/// The consuming side.
pub struct AudioReader {
    map: Mapping,
    pos: Option<u64>,
}

impl AudioReader {
    pub fn open() -> Option<Self> {
        let map = Mapping::open(MAPPING_NAME)?;
        if map.len() < HEADER_SIZE + CAPACITY as usize {
            return None;
        }
        unsafe {
            let header = &*(map.as_ptr() as *const Header);
            if header.magic != MAGIC
                || header.version != VERSION
                || header.header_size as usize != HEADER_SIZE
                || header.capacity != CAPACITY
                || header.sample_rate != SAMPLE_RATE
                || header.channels != CHANNELS
            {
                return None;
            }
        }
        Some(AudioReader { map, pos: None })
    }

    fn header(&self) -> &Header {
        unsafe { &*(self.map.as_ptr() as *const Header) }
    }

    pub fn state(&self) -> QueueState {
        QueueState::from_raw(self.header().state.load(Ordering::Acquire))
    }

    /// Total number of bytes the writer has produced so far.
    pub fn write_position(&self) -> u64 {
        self.header().write_pos.load(Ordering::Acquire)
    }

    /// Fills `dst` completely with the next audio, or returns `false` (leaving `dst` untouched)
    /// if the writer has not produced enough yet.
    pub fn read(&mut self, dst: &mut [u8]) -> bool {
        let capacity = CAPACITY as u64;
        let wanted = dst.len() as u64;
        if wanted == 0 || wanted > capacity / 2 {
            return false;
        }
        let header = self.header();
        let written = header.write_pos.load(Ordering::Acquire);

        let start_behind = |written: u64| written.saturating_sub(TARGET_LATENCY.max(wanted)) / BLOCK_ALIGN as u64 * BLOCK_ALIGN as u64;
        let mut pos = match self.pos {
            Some(pos) if pos <= written && written - pos <= MAX_LATENCY.max(wanted * 2) => pos,
            _ => start_behind(written),
        };
        if written - pos < wanted {
            self.pos = Some(pos);
            return false;
        }

        for _ in 0..2 {
            let offset = (pos % capacity) as usize;
            let first = dst.len().min(capacity as usize - offset);
            unsafe {
                let ring = self.map.as_ptr().add(HEADER_SIZE) as *const u8;
                std::ptr::copy_nonoverlapping(ring.add(offset), dst.as_mut_ptr(), first);
                std::ptr::copy_nonoverlapping(ring, dst.as_mut_ptr().add(first), dst.len() - first);
            }
            // If the writer lapped us while we were copying, the data is garbage: resync once.
            let now = header.write_pos.load(Ordering::Acquire);
            if now - pos <= capacity {
                self.pos = Some(pos + wanted);
                return true;
            }
            pos = start_behind(now);
            if now - pos < wanted {
                break;
            }
        }
        self.pos = Some(pos);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_is_continuous_across_wraparound() {
        let mut writer = AudioWriter::create().expect("create");
        assert!(AudioWriter::create().is_err());
        let mut reader = AudioReader::open().expect("open");
        assert_eq!(reader.state(), QueueState::Starting);

        let mut chunk = [0u8; 1920];
        assert!(!reader.read(&mut chunk), "nothing written yet");

        // Write a recognisable ramp of 16-bit values for two and a half seconds.
        let mut next_written: u16 = 0;
        let mut expected: Option<u16> = None;
        let mut delivered = 0usize;
        for _ in 0..250 {
            let mut block = [0u8; 1920];
            for sample in block.chunks_exact_mut(2) {
                sample.copy_from_slice(&next_written.to_le_bytes());
                next_written = next_written.wrapping_add(1);
            }
            writer.push(&block);

            while reader.read(&mut chunk) {
                for sample in chunk.chunks_exact(2) {
                    let value = u16::from_le_bytes([sample[0], sample[1]]);
                    if let Some(want) = expected {
                        assert_eq!(value, want, "gap in the audio stream");
                    }
                    expected = Some(value.wrapping_add(1));
                }
                delivered += chunk.len();
            }
        }
        assert!(delivered > BYTES_PER_SECOND as usize * 2);
        assert_eq!(reader.state(), QueueState::Ready);
        drop(writer);
        assert_eq!(reader.state(), QueueState::Stopped);
    }
}
