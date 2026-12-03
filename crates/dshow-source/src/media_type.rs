//! Building, parsing and freeing `AM_MEDIA_TYPE` structures.

use std::mem::{size_of, ManuallyDrop};

use windows::core::GUID;
use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVE_FORMAT_PCM};
use windows::Win32::Media::MediaFoundation::{
    FORMAT_VideoInfo, FORMAT_WaveFormatEx, MEDIATYPE_Audio, MEDIATYPE_Video, AM_MEDIA_TYPE, MEDIASUBTYPE_I420, MEDIASUBTYPE_IYUV,
    MEDIASUBTYPE_NV12, MEDIASUBTYPE_PCM, MEDIASUBTYPE_YUY2, VIDEOINFOHEADER,
};
use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree};

use vcam_core::audio;
use vcam_core::convert::PixelFormat;

const GUID_NULL: GUID = GUID::zeroed();

/// Frame interval used when nothing better is known: 30 fps, in 100 ns units.
pub const DEFAULT_INTERVAL: i64 = 333_333;
const MIN_INTERVAL: i64 = 83_333; // 120 fps
const MAX_INTERVAL: i64 = 10_000_000; // 1 fps
const MIN_SIZE: i32 = 32;
const MAX_SIZE: i32 = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoFormat {
    pub pixel: PixelFormat,
    pub width: u32,
    pub height: u32,
    /// Frame duration in 100 ns units.
    pub interval: i64,
}

impl VideoFormat {
    pub fn frame_size(&self) -> usize {
        self.pixel.frame_size(self.width, self.height)
    }
}

/// What a pin is (or would be) connected with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Video(VideoFormat),
    /// The one audio format: 48 kHz, stereo, 16-bit PCM.
    Audio,
}

fn subtype_of(pixel: PixelFormat) -> GUID {
    match pixel {
        PixelFormat::Nv12 => MEDIASUBTYPE_NV12,
        PixelFormat::I420 => MEDIASUBTYPE_I420,
        PixelFormat::Yuy2 => MEDIASUBTYPE_YUY2,
    }
}

fn pixel_of(subtype: &GUID) -> Option<PixelFormat> {
    if *subtype == MEDIASUBTYPE_NV12 {
        Some(PixelFormat::Nv12)
    } else if *subtype == MEDIASUBTYPE_I420 || *subtype == MEDIASUBTYPE_IYUV {
        Some(PixelFormat::I420)
    } else if *subtype == MEDIASUBTYPE_YUY2 {
        Some(PixelFormat::Yuy2)
    } else {
        None
    }
}

fn fourcc(pixel: PixelFormat) -> u32 {
    u32::from_le_bytes(match pixel {
        PixelFormat::Nv12 => *b"NV12",
        PixelFormat::I420 => *b"I420",
        PixelFormat::Yuy2 => *b"YUY2",
    })
}

fn wave_format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: audio::CHANNELS as u16,
        nSamplesPerSec: audio::SAMPLE_RATE,
        nAvgBytesPerSec: audio::BYTES_PER_SECOND,
        nBlockAlign: audio::BLOCK_ALIGN as u16,
        wBitsPerSample: audio::BITS_PER_SAMPLE as u16,
        cbSize: 0,
    }
}

/// Copies `value` into a block from the COM task allocator.
unsafe fn task_alloc<T>(value: T) -> *mut T {
    let block = CoTaskMemAlloc(size_of::<T>()) as *mut T;
    if !block.is_null() {
        block.write(value);
    }
    block
}

impl Format {
    /// Builds a media type whose format block is owned by the caller (see [`free_contents`]).
    pub fn to_media_type(self) -> AM_MEDIA_TYPE {
        match self {
            Format::Video(video) => {
                let size = video.frame_size() as u32;
                let fps = 10_000_000 / video.interval.max(1) as u64;
                let header = VIDEOINFOHEADER {
                    dwBitRate: (size as u64 * 8 * fps).min(u32::MAX as u64) as u32,
                    AvgTimePerFrame: video.interval,
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: video.width as i32,
                        biHeight: video.height as i32,
                        biPlanes: 1,
                        biBitCount: video.pixel.bits_per_pixel(),
                        biCompression: fourcc(video.pixel),
                        biSizeImage: size,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                AM_MEDIA_TYPE {
                    majortype: MEDIATYPE_Video,
                    subtype: subtype_of(video.pixel),
                    bFixedSizeSamples: true.into(),
                    bTemporalCompression: false.into(),
                    lSampleSize: size,
                    formattype: FORMAT_VideoInfo,
                    pUnk: ManuallyDrop::new(None),
                    cbFormat: size_of::<VIDEOINFOHEADER>() as u32,
                    pbFormat: unsafe { task_alloc(header) } as *mut u8,
                }
            }
            Format::Audio => AM_MEDIA_TYPE {
                majortype: MEDIATYPE_Audio,
                subtype: MEDIASUBTYPE_PCM,
                bFixedSizeSamples: true.into(),
                bTemporalCompression: false.into(),
                lSampleSize: audio::BLOCK_ALIGN,
                formattype: FORMAT_WaveFormatEx,
                pUnk: ManuallyDrop::new(None),
                cbFormat: size_of::<WAVEFORMATEX>() as u32,
                pbFormat: unsafe { task_alloc(wave_format()) } as *mut u8,
            },
        }
    }

    /// Builds a media type entirely on the COM heap, for out-parameters the caller frees.
    pub fn to_heap(self) -> *mut AM_MEDIA_TYPE {
        unsafe { task_alloc(self.to_media_type()) }
    }

    /// Interprets a complete media type offered by another filter.
    ///
    /// # Safety
    /// `media_type` must be null or point to a valid `AM_MEDIA_TYPE`.
    pub unsafe fn parse(media_type: *const AM_MEDIA_TYPE, video: bool) -> Option<Format> {
        let mt = media_type.as_ref()?;
        if mt.pbFormat.is_null() {
            return None;
        }
        if video {
            if mt.majortype != MEDIATYPE_Video || mt.formattype != FORMAT_VideoInfo || (mt.cbFormat as usize) < size_of::<VIDEOINFOHEADER>()
            {
                return None;
            }
            let header = (mt.pbFormat as *const VIDEOINFOHEADER).read_unaligned();
            let pixel = pixel_of(&mt.subtype)?;
            let (width, height) = (header.bmiHeader.biWidth, header.bmiHeader.biHeight.checked_abs()?);
            if !(MIN_SIZE..=MAX_SIZE).contains(&width) || !(MIN_SIZE..=MAX_SIZE).contains(&height) || width % 2 != 0 || height % 2 != 0 {
                return None;
            }
            let interval = if header.AvgTimePerFrame <= 0 { DEFAULT_INTERVAL } else { header.AvgTimePerFrame };
            if !(MIN_INTERVAL..=MAX_INTERVAL).contains(&interval) {
                return None;
            }
            Some(Format::Video(VideoFormat { pixel, width: width as u32, height: height as u32, interval }))
        } else {
            if mt.majortype != MEDIATYPE_Audio || mt.formattype != FORMAT_WaveFormatEx || (mt.cbFormat as usize) < size_of::<WAVEFORMATEX>()
            {
                return None;
            }
            let offered = (mt.pbFormat as *const WAVEFORMATEX).read_unaligned();
            let ours = wave_format();
            let same = offered.wFormatTag == ours.wFormatTag
                && offered.nChannels == ours.nChannels
                && offered.nSamplesPerSec == ours.nSamplesPerSec
                && offered.wBitsPerSample == ours.wBitsPerSample;
            same.then_some(Format::Audio)
        }
    }

    /// Checks a possibly partial media type (GUID_NULL means "any") against this format.
    ///
    /// # Safety
    /// `media_type` must point to a valid `AM_MEDIA_TYPE`.
    pub unsafe fn matches_partial(&self, media_type: &AM_MEDIA_TYPE) -> bool {
        let ours = match self {
            Format::Video(video) => (MEDIATYPE_Video, subtype_of(video.pixel), FORMAT_VideoInfo),
            Format::Audio => (MEDIATYPE_Audio, MEDIASUBTYPE_PCM, FORMAT_WaveFormatEx),
        };
        let field_ok = |wanted: &GUID, have: &GUID| *wanted == GUID_NULL || wanted == have;
        let subtype_ok = field_ok(&media_type.subtype, &ours.1) || (media_type.subtype == MEDIASUBTYPE_IYUV && ours.1 == MEDIASUBTYPE_I420);
        field_ok(&media_type.majortype, &ours.0) && subtype_ok && field_ok(&media_type.formattype, &ours.2)
    }
}

/// `true` if the media type leaves the format open, so we should offer our own candidates.
pub fn is_partial(media_type: &AM_MEDIA_TYPE) -> bool {
    media_type.majortype == GUID_NULL || media_type.formattype == GUID_NULL || media_type.pbFormat.is_null()
}

/// Releases what a media type built by [`Format::to_media_type`] owns.
///
/// # Safety
/// `media_type.pbFormat` must be null or a block from the COM task allocator.
pub unsafe fn free_contents(media_type: &mut AM_MEDIA_TYPE) {
    if !media_type.pbFormat.is_null() {
        CoTaskMemFree(Some(media_type.pbFormat as *const _));
        media_type.pbFormat = std::ptr::null_mut();
        media_type.cbFormat = 0;
    }
    ManuallyDrop::drop(&mut media_type.pUnk);
}

/// A media type that frees its format block when dropped.
pub struct OwnedMediaType(pub AM_MEDIA_TYPE);

impl OwnedMediaType {
    pub fn new(format: &Format) -> Self {
        OwnedMediaType(format.to_media_type())
    }
}

impl Drop for OwnedMediaType {
    fn drop(&mut self) {
        unsafe { free_contents(&mut self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_round_trip() {
        for pixel in PixelFormat::ALL {
            let format = Format::Video(VideoFormat { pixel, width: 1280, height: 720, interval: 166_666 });
            let owned = OwnedMediaType::new(&format);
            assert_eq!(owned.0.lSampleSize as usize, pixel.frame_size(1280, 720));
            assert_eq!(unsafe { Format::parse(&owned.0, true) }, Some(format));
            assert_eq!(unsafe { Format::parse(&owned.0, false) }, None);
            assert!(unsafe { format.matches_partial(&owned.0) });
        }
    }

    #[test]
    fn rejects_nonsense() {
        let format = Format::Video(VideoFormat { pixel: PixelFormat::Yuy2, width: 640, height: 480, interval: DEFAULT_INTERVAL });
        let mut owned = OwnedMediaType::new(&format);
        unsafe {
            let header = owned.0.pbFormat as *mut VIDEOINFOHEADER;
            (*header).bmiHeader.biWidth = 641;
            assert_eq!(Format::parse(&owned.0, true), None, "odd width");
            (*header).bmiHeader.biWidth = 640;
            (*header).bmiHeader.biHeight = -480;
            assert_eq!(Format::parse(&owned.0, true), Some(format), "top-down height is fine");
            (*header).AvgTimePerFrame = 1;
            assert_eq!(Format::parse(&owned.0, true), None, "absurd frame rate");
            (*header).AvgTimePerFrame = 0;
            assert_eq!(Format::parse(&owned.0, true), Some(format), "missing frame rate falls back to 30 fps");
        }
        owned.0.cbFormat = 4;
        assert_eq!(unsafe { Format::parse(&owned.0, true) }, None, "truncated header");
        assert_eq!(unsafe { Format::parse(std::ptr::null(), true) }, None);
    }

    #[test]
    fn audio_round_trip() {
        let owned = OwnedMediaType::new(&Format::Audio);
        assert_eq!(unsafe { Format::parse(&owned.0, false) }, Some(Format::Audio));
        unsafe { (*(owned.0.pbFormat as *mut WAVEFORMATEX)).nSamplesPerSec = 44_100 };
        assert_eq!(unsafe { Format::parse(&owned.0, false) }, None);
    }
}
