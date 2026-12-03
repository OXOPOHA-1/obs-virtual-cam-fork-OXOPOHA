//! Pixel routines: packing frames into NV12 on the OBS side, and turning NV12 into the format and
//! size an application negotiated on the camera side.
//!
//! Everything here is plain safe Rust written so the compiler can vectorise the inner loops; there
//! is no FFmpeg and no other native dependency. All widths and heights are even.

use crate::placeholder::{self, Language};

/// Luma of video black and the neutral chroma value, limited range.
pub const BLACK_LUMA: u8 = 16;
pub const NEUTRAL_CHROMA: u8 = 128;

/// Output formats the camera can deliver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// Planar luma followed by interleaved chroma, 4:2:0.
    Nv12,
    /// Three planes (Y, U, V), 4:2:0.
    I420,
    /// Packed Y0 U Y1 V, 4:2:2.
    Yuy2,
}

impl PixelFormat {
    pub const ALL: [PixelFormat; 3] = [PixelFormat::Nv12, PixelFormat::I420, PixelFormat::Yuy2];

    /// Bytes needed for one frame.
    pub fn frame_size(self, width: u32, height: u32) -> usize {
        let pixels = width as usize * height as usize;
        match self {
            PixelFormat::Nv12 | PixelFormat::I420 => pixels * 3 / 2,
            PixelFormat::Yuy2 => pixels * 2,
        }
    }

    pub fn bits_per_pixel(self) -> u16 {
        match self {
            PixelFormat::Nv12 | PixelFormat::I420 => 12,
            PixelFormat::Yuy2 => 16,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Writer side
// ---------------------------------------------------------------------------------------------

// BT.709, limited range, 16-bit fixed point.
const Y_R: i32 = 11_967;
const Y_G: i32 = 40_252;
const Y_B: i32 = 4_063;
const U_R: i32 = -6_593;
const U_G: i32 = -22_191;
const U_B: i32 = 28_784;
const V_R: i32 = 28_784;
const V_G: i32 = -26_142;
const V_B: i32 = -2_642;

#[inline]
fn bgra_luma_row(src: &[u8], dst: &mut [u8]) {
    const BIAS: i32 = (16 << 16) + (1 << 15);
    for (px, y) in src.chunks_exact(4).zip(dst.iter_mut()) {
        let value = Y_B * px[0] as i32 + Y_G * px[1] as i32 + Y_R * px[2] as i32 + BIAS;
        *y = (value >> 16) as u8;
    }
}

#[inline]
fn bgra_chroma_row(top: &[u8], bottom: &[u8], dst: &mut [u8]) {
    // Each chroma sample is the average of a 2x2 block; the sums carry two extra bits.
    const BIAS: i32 = (128 << 18) + (1 << 17);
    for ((t, b), uv) in top.chunks_exact(8).zip(bottom.chunks_exact(8)).zip(dst.chunks_exact_mut(2)) {
        let blue = t[0] as i32 + t[4] as i32 + b[0] as i32 + b[4] as i32;
        let green = t[1] as i32 + t[5] as i32 + b[1] as i32 + b[5] as i32;
        let red = t[2] as i32 + t[6] as i32 + b[2] as i32 + b[6] as i32;
        uv[0] = ((U_B * blue + U_G * green + U_R * red + BIAS) >> 18) as u8;
        uv[1] = ((V_B * blue + V_G * green + V_R * red + BIAS) >> 18) as u8;
    }
}

/// AVX2 version of the BGRA conversion: 32 pixels per step, 7-bit coefficients (the same
/// precision libyuv uses), which keeps every intermediate inside 16 bits.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod avx2 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    const fn coefficients(b: i8, g: i8, r: i8) -> i32 {
        i32::from_le_bytes([b as u8, g as u8, r as u8, 0])
    }

    /// Luma of 32 BGRA pixels starting at `src`.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn luma32(src: *const u8) -> __m256i {
        let k = _mm256_set1_epi32(coefficients(8, 79, 23));
        let bias = _mm256_set1_epi16((16 << 7) + 64);
        let m0 = _mm256_maddubs_epi16(_mm256_loadu_si256(src as *const __m256i), k);
        let m1 = _mm256_maddubs_epi16(_mm256_loadu_si256(src.add(32) as *const __m256i), k);
        let m2 = _mm256_maddubs_epi16(_mm256_loadu_si256(src.add(64) as *const __m256i), k);
        let m3 = _mm256_maddubs_epi16(_mm256_loadu_si256(src.add(96) as *const __m256i), k);
        let lo = _mm256_srli_epi16(_mm256_add_epi16(_mm256_hadd_epi16(m0, m1), bias), 7);
        let hi = _mm256_srli_epi16(_mm256_add_epi16(_mm256_hadd_epi16(m2, m3), bias), 7);
        // hadd and packus work per 128-bit lane; put the pixels back in order.
        _mm256_permutevar8x32_epi32(_mm256_packus_epi16(lo, hi), _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7))
    }

    /// Averages horizontally adjacent pixels of two registers holding 8 BGRA pixels each.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn pair_average(a: __m256i, b: __m256i) -> __m256i {
        let (a, b) = (_mm256_castsi256_ps(a), _mm256_castsi256_ps(b));
        let even = _mm256_castps_si256(_mm256_shuffle_ps(a, b, 0x88));
        let odd = _mm256_castps_si256(_mm256_shuffle_ps(a, b, 0xDD));
        _mm256_permute4x64_epi64(_mm256_avg_epu8(even, odd), 0xD8)
    }

    /// Converts two BGRA rows of `luma_top.len()` pixels (at least 32, even) to NV12.
    #[target_feature(enable = "avx2")]
    pub unsafe fn row_pair(top: &[u8], bottom: &[u8], luma_top: &mut [u8], luma_bottom: &mut [u8], chroma: &mut [u8]) {
        let width = luma_top.len();
        debug_assert!(width >= 32 && top.len() >= width * 4 && bottom.len() >= width * 4);
        debug_assert!(luma_bottom.len() >= width && chroma.len() >= width);

        let ku = _mm256_set1_epi32(coefficients(56, -43, -13));
        let kv = _mm256_set1_epi32(coefficients(-5, -51, 56));
        let chroma_bias = _mm256_set1_epi16((128 << 7) + 64);

        let mut x = 0usize;
        while x < width {
            // The last step overlaps the previous one instead of falling back to scalar code.
            if x + 32 > width {
                x = width - 32;
            }
            let t = top.as_ptr().add(x * 4);
            let b = bottom.as_ptr().add(x * 4);
            _mm256_storeu_si256(luma_top.as_mut_ptr().add(x) as *mut __m256i, luma32(t));
            _mm256_storeu_si256(luma_bottom.as_mut_ptr().add(x) as *mut __m256i, luma32(b));

            let load = |p: *const u8, offset: usize| _mm256_loadu_si256(p.add(offset) as *const __m256i);
            let v0 = _mm256_avg_epu8(load(t, 0), load(b, 0));
            let v1 = _mm256_avg_epu8(load(t, 32), load(b, 32));
            let v2 = _mm256_avg_epu8(load(t, 64), load(b, 64));
            let v3 = _mm256_avg_epu8(load(t, 96), load(b, 96));
            let (p01, p23) = (pair_average(v0, v1), pair_average(v2, v3));

            let u = _mm256_hadd_epi16(_mm256_maddubs_epi16(p01, ku), _mm256_maddubs_epi16(p23, ku));
            let v = _mm256_hadd_epi16(_mm256_maddubs_epi16(p01, kv), _mm256_maddubs_epi16(p23, kv));
            let u = _mm256_srli_epi16(_mm256_add_epi16(_mm256_permute4x64_epi64(u, 0xD8), chroma_bias), 7);
            let v = _mm256_srli_epi16(_mm256_add_epi16(_mm256_permute4x64_epi64(v, 0xD8), chroma_bias), 7);
            _mm256_storeu_si256(chroma.as_mut_ptr().add(x) as *mut __m256i, _mm256_or_si256(u, _mm256_slli_epi16(v, 8)));
            x += 32;
        }
    }
}

fn bgra_to_nv12_impl(src: &[u8], stride: usize, width: usize, height: usize, luma: &mut [u8], chroma: &mut [u8], simd: bool) {
    let row_bytes = width * 4;
    assert!(width % 2 == 0 && height % 2 == 0 && stride >= row_bytes);
    assert!(src.len() >= stride * (height - 1) + row_bytes);
    assert!(luma.len() >= width * height && chroma.len() >= width * height / 2);

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let simd = simd && width >= 32 && std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    let simd = false;

    for pair in 0..height / 2 {
        let top = &src[pair * 2 * stride..][..row_bytes];
        let bottom = &src[(pair * 2 + 1) * stride..][..row_bytes];
        let (luma_top, luma_bottom) = luma[pair * 2 * width..][..width * 2].split_at_mut(width);
        let chroma_row = &mut chroma[pair * width..][..width];
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if simd {
            // SAFETY: AVX2 was detected above and every slice is at least `width` pixels long.
            unsafe { avx2::row_pair(top, bottom, luma_top, luma_bottom, chroma_row) };
            continue;
        }
        let _ = simd;
        bgra_luma_row(top, luma_top);
        bgra_luma_row(bottom, luma_bottom);
        bgra_chroma_row(top, bottom, chroma_row);
    }
}

/// Converts a BGRA image (as read back from the GPU) to tightly packed NV12, BT.709 limited range.
///
/// `src` holds `height` rows of `stride` bytes; only the first `width * 4` of each are used.
pub fn bgra_to_nv12(src: &[u8], stride: usize, width: usize, height: usize, luma: &mut [u8], chroma: &mut [u8]) {
    bgra_to_nv12_impl(src, stride, width, height, luma, chroma, true);
}

/// Copies `rows` rows of `row_bytes` bytes from a padded plane into a tightly packed one.
///
/// With `mirror_unit` set the rows are mirrored horizontally in units of that many bytes
/// (1 for luma, 2 for interleaved chroma pairs).
pub fn copy_plane(src: &[u8], stride: usize, dst: &mut [u8], row_bytes: usize, rows: usize, mirror_unit: Option<usize>) {
    assert!(stride >= row_bytes && rows > 0);
    assert!(src.len() >= stride * (rows - 1) + row_bytes && dst.len() >= row_bytes * rows);

    match mirror_unit {
        None if stride == row_bytes => dst[..row_bytes * rows].copy_from_slice(&src[..row_bytes * rows]),
        None => {
            for (out, row) in dst.chunks_exact_mut(row_bytes).zip(src.chunks(stride)).take(rows) {
                out.copy_from_slice(&row[..row_bytes]);
            }
        }
        Some(1) => {
            for (out, row) in dst.chunks_exact_mut(row_bytes).zip(src.chunks(stride)).take(rows) {
                for (d, s) in out.iter_mut().zip(row[..row_bytes].iter().rev()) {
                    *d = *s;
                }
            }
        }
        Some(unit) => {
            for (out, row) in dst.chunks_exact_mut(row_bytes).zip(src.chunks(stride)).take(rows) {
                for (d, s) in out.chunks_exact_mut(unit).zip(row[..row_bytes].chunks_exact(unit).rev()) {
                    d.copy_from_slice(s);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Reader side
// ---------------------------------------------------------------------------------------------

/// A borrowed, tightly packed NV12 image.
#[derive(Clone, Copy)]
pub struct Nv12<'a> {
    pub width: u32,
    pub height: u32,
    pub luma: &'a [u8],
    pub chroma: &'a [u8],
}

fn nv12_to_yuy2(src: Nv12<'_>, dst: &mut [u8]) {
    let width = src.width as usize;
    for (row, out) in dst.chunks_exact_mut(width * 2).take(src.height as usize).enumerate() {
        let luma = &src.luma[row * width..][..width];
        let chroma = &src.chroma[(row / 2) * width..][..width];
        for ((o, y), c) in out.chunks_exact_mut(4).zip(luma.chunks_exact(2)).zip(chroma.chunks_exact(2)) {
            o[0] = y[0];
            o[1] = c[0];
            o[2] = y[1];
            o[3] = c[1];
        }
    }
}

fn nv12_to_i420(src: Nv12<'_>, dst: &mut [u8]) {
    let pixels = src.width as usize * src.height as usize;
    let (luma, rest) = dst.split_at_mut(pixels);
    let (u, v) = rest.split_at_mut(pixels / 4);
    luma.copy_from_slice(&src.luma[..pixels]);
    // Two simple passes vectorise far better than one loop writing both planes.
    let chroma = &src.chroma[..pixels / 2];
    for (c, u) in chroma.chunks_exact(2).zip(u.iter_mut()) {
        *u = c[0];
    }
    for (c, v) in chroma.chunks_exact(2).zip(v.iter_mut()) {
        *v = c[1];
    }
}

/// Averages 2x2 blocks: one mip level down. `channels` is 1 for luma, 2 for interleaved chroma.
pub(crate) fn halve_plane(src: &[u8], src_width: usize, src_height: usize, channels: usize, dst: &mut Vec<u8>) {
    let (dst_width, dst_height) = (src_width / 2, src_height / 2);
    let src_row = src_width * channels;
    let dst_row = dst_width * channels;
    dst.resize(dst_row * dst_height, 0);
    for (row, out) in dst.chunks_exact_mut(dst_row).enumerate() {
        let top = &src[row * 2 * src_row..][..dst_row * 2];
        let bottom = &src[(row * 2 + 1) * src_row..][..dst_row * 2];
        if channels == 1 {
            for ((o, t), b) in out.iter_mut().zip(top.chunks_exact(2)).zip(bottom.chunks_exact(2)) {
                *o = ((t[0] as u16 + t[1] as u16 + b[0] as u16 + b[1] as u16 + 2) >> 2) as u8;
            }
        } else {
            for ((o, t), b) in out.chunks_exact_mut(2).zip(top.chunks_exact(4)).zip(bottom.chunks_exact(4)) {
                o[0] = ((t[0] as u16 + t[2] as u16 + b[0] as u16 + b[2] as u16 + 2) >> 2) as u8;
                o[1] = ((t[1] as u16 + t[3] as u16 + b[1] as u16 + b[3] as u16 + 2) >> 2) as u8;
            }
        }
    }
}

/// Where a `src` image lands inside a `dst` frame when its aspect ratio is preserved.
/// Returns `(width, height, x, y)`, all even.
pub fn fit_inside(src_width: u32, src_height: u32, dst_width: u32, dst_height: u32) -> (u32, u32, u32, u32) {
    let (sw, sh, dw, dh) = (src_width as u64, src_height as u64, dst_width as u64, dst_height as u64);
    let (mut width, mut height) = if sw * dh >= sh * dw {
        (dw, (sh * dw + sw / 2) / sw) // bars above and below
    } else {
        ((sw * dh + sh / 2) / sh, dh) // bars left and right
    };
    width = (width & !1).clamp(2, dw);
    height = (height & !1).clamp(2, dh);
    let x = ((dw - width) / 2) & !1;
    let y = ((dh - height) / 2) & !1;
    (width as u32, height as u32, x as u32, y as u32)
}

/// Reusable scratch space for [`Renderer::render`]; nothing is allocated per frame once warm.
#[derive(Default)]
pub struct Renderer {
    column_index: Vec<u32>,
    column_weight: Vec<u16>,
    row_a: Vec<u8>,
    row_b: Vec<u8>,
    /// Box-filtered copies of the source, one per halving: (luma, chroma).
    mips: Vec<(Vec<u8>, Vec<u8>)>,
    scaled_luma: Vec<u8>,
    scaled_chroma: Vec<u8>,
}

impl Renderer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Horizontal pass of the bilinear filter for one source row.
    #[inline]
    fn scale_row(src: &[u8], channels: usize, index: &[u32], weight: &[u16], out: &mut [u8]) {
        if channels == 1 {
            for ((o, &i), &w) in out.iter_mut().zip(index).zip(weight) {
                let (a, b) = (src[i as usize] as u32, src[i as usize + 1] as u32);
                *o = ((a * (256 - w as u32) + b * w as u32 + 128) >> 8) as u8;
            }
        } else {
            for ((o, &i), &w) in out.chunks_exact_mut(2).zip(index).zip(weight) {
                let base = i as usize * 2;
                let w = w as u32;
                o[0] = ((src[base] as u32 * (256 - w) + src[base + 2] as u32 * w + 128) >> 8) as u8;
                o[1] = ((src[base + 1] as u32 * (256 - w) + src[base + 3] as u32 * w + 128) >> 8) as u8;
            }
        }
    }

    /// Separable bilinear resize of one plane into a `dst_width` x `dst_height` window of `dst`.
    ///
    /// The horizontal pass runs once per source row and is cached, so the vertical pass (which the
    /// compiler vectorises) does most of the work.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn scale_plane(
        &mut self,
        src: &[u8],
        src_width: usize,
        src_height: usize,
        channels: usize,
        dst: &mut [u8],
        dst_stride: usize,
        dst_width: usize,
        dst_height: usize,
    ) {
        let src_row = src_width * channels;
        let out_row = dst_width * channels;

        // Sample positions are pixel-centre aligned and expressed in 1/256ths of a source pixel.
        let position = |i: usize, src_len: usize, dst_len: usize| -> (usize, u32) {
            let pos = ((2 * i as i64 + 1) * src_len as i64 * 256) / (2 * dst_len as i64) - 128;
            let pos = pos.max(0);
            let (index, weight) = ((pos >> 8) as usize, (pos & 255) as u32);
            if index + 1 >= src_len {
                (src_len - 2, 256)
            } else {
                (index, weight)
            }
        };

        self.column_index.clear();
        self.column_weight.clear();
        for i in 0..dst_width {
            let (index, weight) = position(i, src_width, dst_width);
            self.column_index.push(index as u32);
            self.column_weight.push(weight as u16);
        }
        self.row_a.resize(out_row, 0);
        self.row_b.resize(out_row, 0);

        // Which source rows the two cached buffers currently hold.
        let (mut have_a, mut have_b) = (usize::MAX, usize::MAX);
        for row in 0..dst_height {
            let (y0, weight) = position(row, src_height, dst_height);
            let y1 = y0 + 1;

            if have_a != y0 {
                if have_b == y0 {
                    std::mem::swap(&mut self.row_a, &mut self.row_b);
                    std::mem::swap(&mut have_a, &mut have_b);
                } else {
                    Self::scale_row(&src[y0 * src_row..][..src_row], channels, &self.column_index, &self.column_weight, &mut self.row_a);
                    have_a = y0;
                }
            }
            if have_b != y1 {
                Self::scale_row(&src[y1 * src_row..][..src_row], channels, &self.column_index, &self.column_weight, &mut self.row_b);
                have_b = y1;
            }

            let out = &mut dst[row * dst_stride..][..out_row];
            let inverse = 256 - weight;
            for ((o, &a), &b) in out.iter_mut().zip(&self.row_a).zip(&self.row_b) {
                *o = ((a as u32 * inverse + b as u32 * weight + 128) >> 8) as u8;
            }
        }
    }

    /// Resizes `src` into the `window` (width, height, x, y) of an NV12 destination whose rows are
    /// `stride` bytes apart. Pixels outside the window are left alone.
    fn scale_into(&mut self, src: Nv12<'_>, luma: &mut [u8], chroma: &mut [u8], stride: usize, window: (u32, u32, u32, u32)) {
        let (width, height, x, y) = (window.0 as usize, window.1 as usize, window.2 as usize, window.3 as usize);
        let (mut src_width, mut src_height) = (src.width as usize, src.height as usize);

        // Bilinear only looks at two neighbours, so shrinking by more than 2x would alias badly.
        // Drop whole mip levels first (a cheap box filter), then finish with bilinear.
        let mut mips = std::mem::take(&mut self.mips);
        let mut levels = 0usize;
        while src_width >= width * 2 && src_height >= height * 2 && src_width % 4 == 0 && src_height % 4 == 0 {
            if mips.len() <= levels {
                mips.push((Vec::new(), Vec::new()));
            }
            let (done, rest) = mips.split_at_mut(levels);
            let (from_luma, from_chroma): (&[u8], &[u8]) = match done.last() {
                Some(previous) => (&previous.0, &previous.1),
                None => (src.luma, src.chroma),
            };
            halve_plane(from_luma, src_width, src_height, 1, &mut rest[0].0);
            halve_plane(from_chroma, src_width / 2, src_height / 2, 2, &mut rest[0].1);
            src_width /= 2;
            src_height /= 2;
            levels += 1;
        }
        let (src_luma, src_chroma): (&[u8], &[u8]) = match levels {
            0 => (src.luma, src.chroma),
            n => (&mips[n - 1].0, &mips[n - 1].1),
        };

        let luma_window = &mut luma[y * stride + x..];
        let chroma_window = &mut chroma[(y / 2) * stride + x..];
        if src_width == width && src_height == height {
            for row in 0..height {
                luma_window[row * stride..][..width].copy_from_slice(&src_luma[row * width..][..width]);
            }
            for row in 0..height / 2 {
                chroma_window[row * stride..][..width].copy_from_slice(&src_chroma[row * width..][..width]);
            }
        } else {
            self.scale_plane(src_luma, src_width, src_height, 1, luma_window, stride, width, height);
            self.scale_plane(src_chroma, src_width / 2, src_height / 2, 2, chroma_window, stride, width / 2, height / 2);
        }
        self.mips = mips;
    }

    /// Renders `src` into `dst` as a `width` x `height` frame of `format`.
    ///
    /// When the sizes differ the picture is resized; with `keep_aspect` it is letterboxed instead
    /// of stretched. `dst` must hold at least `format.frame_size(width, height)` bytes.
    pub fn render(&mut self, src: Nv12<'_>, format: PixelFormat, width: u32, height: u32, keep_aspect: bool, dst: &mut [u8]) {
        let frame_size = format.frame_size(width, height);
        let dst = &mut dst[..frame_size];
        let pixels = width as usize * height as usize;

        if src.width == width && src.height == height {
            match format {
                PixelFormat::Nv12 => {
                    dst[..pixels].copy_from_slice(&src.luma[..pixels]);
                    dst[pixels..].copy_from_slice(&src.chroma[..pixels / 2]);
                }
                PixelFormat::I420 => nv12_to_i420(src, dst),
                PixelFormat::Yuy2 => nv12_to_yuy2(src, dst),
            }
            return;
        }

        let window = if keep_aspect { fit_inside(src.width, src.height, width, height) } else { (width, height, 0, 0) };
        let bars = window.0 != width || window.1 != height;
        let stride = width as usize;

        match format {
            PixelFormat::Nv12 => {
                let (luma, chroma) = dst.split_at_mut(pixels);
                if bars {
                    luma.fill(BLACK_LUMA);
                    chroma.fill(NEUTRAL_CHROMA);
                }
                self.scale_into(src, luma, chroma, stride, window);
            }
            PixelFormat::I420 | PixelFormat::Yuy2 => {
                let mut luma = std::mem::take(&mut self.scaled_luma);
                let mut chroma = std::mem::take(&mut self.scaled_chroma);
                luma.resize(pixels, 0);
                chroma.resize(pixels / 2, 0);
                if bars {
                    luma.fill(BLACK_LUMA);
                    chroma.fill(NEUTRAL_CHROMA);
                }
                self.scale_into(src, &mut luma, &mut chroma, stride, window);
                let scaled = Nv12 { width, height, luma: &luma, chroma: &chroma };
                if format == PixelFormat::I420 {
                    nv12_to_i420(scaled, dst);
                } else {
                    nv12_to_yuy2(scaled, dst);
                }
                self.scaled_luma = luma;
                self.scaled_chroma = chroma;
            }
        }
    }

    /// Renders the picture shown while OBS is not sending anything (see [`crate::placeholder`]).
    pub fn render_placeholder(&mut self, format: PixelFormat, width: u32, height: u32, language: Language, dst: &mut [u8]) {
        let (w, h) = (width as usize, height as usize);
        let mut luma = vec![placeholder::BACKGROUND; w * h];
        let chroma = vec![NEUTRAL_CHROMA; w * h / 2];
        placeholder::draw(self, &mut luma, w, h, language);
        let image = Nv12 { width, height, luma: &luma, chroma: &chroma };
        self.render(image, format, width, height, false, dst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_bgra(width: usize, height: usize, bgra: [u8; 4]) -> Vec<u8> {
        bgra.iter().copied().cycle().take(width * height * 4).collect()
    }

    fn convert(bgra: [u8; 4]) -> (u8, u8, u8) {
        let (w, h) = (16, 16);
        let src = solid_bgra(w, h, bgra);
        let mut luma = vec![0; w * h];
        let mut chroma = vec![0; w * h / 2];
        bgra_to_nv12(&src, w * 4, w, h, &mut luma, &mut chroma);
        assert!(luma.iter().all(|&v| v == luma[0]));
        (luma[0], chroma[0], chroma[1])
    }

    #[test]
    fn bgra_reference_colours() {
        // BT.709 limited-range reference values.
        assert_eq!(convert([0, 0, 0, 255]), (16, 128, 128));
        assert_eq!(convert([255, 255, 255, 255]), (235, 128, 128));
        let (y, u, v) = convert([0, 0, 255, 255]); // red
        assert!((y as i32 - 63).abs() <= 1 && (u as i32 - 102).abs() <= 1 && (v as i32 - 240).abs() <= 1, "{y} {u} {v}");
        let (y, u, v) = convert([255, 0, 0, 255]); // blue
        assert!((y as i32 - 32).abs() <= 1 && (u as i32 - 240).abs() <= 1 && (v as i32 - 118).abs() <= 1, "{y} {u} {v}");
    }

    #[test]
    fn bgra_honours_stride() {
        let (w, h, stride) = (4usize, 2usize, 24usize);
        let mut src = vec![0xEEu8; stride * h];
        for row in 0..h {
            src[row * stride..][..w * 4].copy_from_slice(&solid_bgra(w, 1, [255, 255, 255, 255]));
        }
        let mut luma = vec![0; w * h];
        let mut chroma = vec![0; w * h / 2];
        bgra_to_nv12(&src, stride, w, h, &mut luma, &mut chroma);
        assert!(luma.iter().all(|&v| v == 235));
    }

    #[test]
    fn simd_matches_scalar() {
        // Odd-ish width so the overlapping last step of the vector loop is exercised too.
        let (w, h, stride) = (70usize, 6usize, 70 * 4 + 12);
        let src: Vec<u8> = (0..stride * h).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let run = |simd: bool| {
            let mut luma = vec![0u8; w * h];
            let mut chroma = vec![0u8; w * h / 2];
            bgra_to_nv12_impl(&src, stride, w, h, &mut luma, &mut chroma, simd);
            (luma, chroma)
        };
        let (fast, exact) = (run(true), run(false));
        let worst = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(x, y)| (*x as i32 - *y as i32).abs()).max().unwrap();
        assert!(worst(&fast.0, &exact.0) <= 2, "luma differs by {}", worst(&fast.0, &exact.0));
        assert!(worst(&fast.1, &exact.1) <= 3, "chroma differs by {}", worst(&fast.1, &exact.1));
    }

    #[test]
    fn simd_reference_colours() {
        for (bgra, want) in [([0u8, 0, 0, 255], (16u8, 128u8, 128u8)), ([255, 255, 255, 255], (235, 128, 128))] {
            let (w, h) = (64, 2);
            let src = solid_bgra(w, h, bgra);
            let mut luma = vec![0; w * h];
            let mut chroma = vec![0; w * h / 2];
            bgra_to_nv12(&src, w * 4, w, h, &mut luma, &mut chroma);
            assert!(luma.iter().all(|&v| v == want.0), "{:?}", &luma[..4]);
            assert!(chroma.chunks_exact(2).all(|c| c[0] == want.1 && c[1] == want.2), "{:?}", &chroma[..4]);
        }
    }

    #[test]
    fn copy_plane_mirrors() {
        let src = [1u8, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0];
        let mut dst = [0u8; 8];
        copy_plane(&src, 6, &mut dst, 4, 2, None);
        assert_eq!(dst, [1, 2, 3, 4, 5, 6, 7, 8]);
        copy_plane(&src, 6, &mut dst, 4, 2, Some(1));
        assert_eq!(dst, [4, 3, 2, 1, 8, 7, 6, 5]);
        copy_plane(&src, 6, &mut dst, 4, 2, Some(2));
        assert_eq!(dst, [3, 4, 1, 2, 7, 8, 5, 6]);
    }

    fn gradient(width: u32, height: u32) -> (Vec<u8>, Vec<u8>) {
        let (w, h) = (width as usize, height as usize);
        let luma = (0..w * h).map(|i| ((i % w) * 255 / (w - 1)) as u8).collect();
        let chroma = (0..w * h / 2).map(|i| if i % 2 == 0 { 90 } else { 200 }).collect();
        (luma, chroma)
    }

    #[test]
    fn same_size_formats() {
        let (luma, chroma) = gradient(8, 4);
        let src = Nv12 { width: 8, height: 4, luma: &luma, chroma: &chroma };
        let mut renderer = Renderer::new();

        let mut nv12 = vec![0; PixelFormat::Nv12.frame_size(8, 4)];
        renderer.render(src, PixelFormat::Nv12, 8, 4, false, &mut nv12);
        assert_eq!(&nv12[..32], &luma[..]);
        assert_eq!(&nv12[32..], &chroma[..]);

        let mut i420 = vec![0; PixelFormat::I420.frame_size(8, 4)];
        renderer.render(src, PixelFormat::I420, 8, 4, false, &mut i420);
        assert_eq!(&i420[..32], &luma[..]);
        assert!(i420[32..40].iter().all(|&v| v == 90) && i420[40..].iter().all(|&v| v == 200));

        let mut yuy2 = vec![0; PixelFormat::Yuy2.frame_size(8, 4)];
        renderer.render(src, PixelFormat::Yuy2, 8, 4, false, &mut yuy2);
        for (i, px) in yuy2.chunks_exact(4).enumerate() {
            assert_eq!((px[0], px[1], px[2], px[3]), (luma[i * 2], 90, luma[i * 2 + 1], 200));
        }
    }

    #[test]
    fn scaling_preserves_flat_colour_and_gradient_direction() {
        let mut renderer = Renderer::new();
        for &(sw, sh, dw, dh) in
            &[(64u32, 36u32, 128u32, 72u32), (1920, 1080, 640, 360), (1280, 720, 1920, 1080), (1920, 1080, 960, 540), (100, 60, 62, 38)]
        {
            let luma = vec![77u8; (sw * sh) as usize];
            let chroma = vec![140u8; (sw * sh / 2) as usize];
            let src = Nv12 { width: sw, height: sh, luma: &luma, chroma: &chroma };
            for format in PixelFormat::ALL {
                let mut out = vec![0; format.frame_size(dw, dh)];
                renderer.render(src, format, dw, dh, false, &mut out);
                match format {
                    PixelFormat::Yuy2 => assert!(out.chunks_exact(2).all(|p| p[0] == 77 && p[1] == 140), "{sw}x{sh}->{dw}x{dh}"),
                    _ => {
                        let pixels = (dw * dh) as usize;
                        assert!(out[..pixels].iter().all(|&v| v == 77), "{sw}x{sh}->{dw}x{dh} {format:?}");
                        assert!(out[pixels..].iter().all(|&v| v == 140), "{sw}x{sh}->{dw}x{dh} {format:?}");
                    }
                }
            }

            let (luma, chroma) = gradient(sw, sh);
            let src = Nv12 { width: sw, height: sh, luma: &luma, chroma: &chroma };
            let mut out = vec![0; PixelFormat::Nv12.frame_size(dw, dh)];
            renderer.render(src, PixelFormat::Nv12, dw, dh, false, &mut out);
            let row = &out[..dw as usize];
            assert!(row.windows(2).all(|p| p[0] <= p[1]), "gradient must stay monotonic");
            assert!(row[0] < 8 && row[dw as usize - 1] > 247);
        }
    }

    #[test]
    fn letterbox_adds_black_bars() {
        assert_eq!(fit_inside(1920, 1080, 640, 480), (640, 360, 0, 60));
        assert_eq!(fit_inside(1080, 1920, 1920, 1080), (608, 1080, 656, 0));
        assert_eq!(fit_inside(1920, 1080, 1280, 720), (1280, 720, 0, 0));

        let luma = vec![200u8; 1920 * 1080];
        let chroma = vec![60u8; 1920 * 1080 / 2];
        let src = Nv12 { width: 1920, height: 1080, luma: &luma, chroma: &chroma };
        let mut renderer = Renderer::new();
        for format in [PixelFormat::Nv12, PixelFormat::Yuy2] {
            let mut out = vec![0; format.frame_size(640, 480)];
            renderer.render(src, format, 640, 480, true, &mut out);
            let luma_at = |x: usize, y: usize| match format {
                PixelFormat::Yuy2 => out[y * 640 * 2 + x * 2],
                _ => out[y * 640 + x],
            };
            assert_eq!(luma_at(320, 10), BLACK_LUMA, "top bar");
            assert_eq!(luma_at(320, 470), BLACK_LUMA, "bottom bar");
            assert_eq!(luma_at(320, 240), 200, "picture");
            assert_eq!(luma_at(0, 60), 200, "first picture row");
            assert_eq!(luma_at(639, 419), 200, "last picture row");
        }
        // Stretching instead fills the whole frame.
        let mut out = vec![0; PixelFormat::Nv12.frame_size(640, 480)];
        renderer.render(src, PixelFormat::Nv12, 640, 480, false, &mut out);
        assert!(out[..640 * 480].iter().all(|&v| v == 200));
    }

    #[test]
    fn placeholder_is_dark_with_a_drawing() {
        let mut renderer = Renderer::new();
        let mut out = vec![0; PixelFormat::Nv12.frame_size(640, 360)];
        renderer.render_placeholder(PixelFormat::Nv12, 640, 360, Language::English, &mut out);
        assert_eq!(out[0], 28);
        assert!(out[..640 * 360].iter().any(|&v| v > 100));
        assert!(out[640 * 360..].iter().all(|&v| v == NEUTRAL_CHROMA));
    }

    /// Run with `cargo test --release -p vcam-core -- --ignored --nocapture bench`.
    #[test]
    #[ignore]
    fn bench_1080p() {
        use std::time::Instant;
        const RUNS: u32 = 200;
        let (w, h) = (1920usize, 1080usize);
        let bgra: Vec<u8> = (0..w * h * 4).map(|i| (i * 31 % 251) as u8).collect();
        let mut luma = vec![0u8; w * h];
        let mut chroma = vec![0u8; w * h / 2];
        let time = |name: &str, mut f: Box<dyn FnMut() + '_>| {
            f();
            let start = Instant::now();
            for _ in 0..RUNS {
                f();
            }
            println!("{name:<34} {:>7.3} ms/frame", start.elapsed().as_secs_f64() * 1000.0 / RUNS as f64);
        };

        time("BGRA -> NV12 1080p", Box::new(|| bgra_to_nv12(&bgra, w * 4, w, h, &mut luma, &mut chroma)));
        let src = Nv12 { width: w as u32, height: h as u32, luma: &luma, chroma: &chroma };
        let mut renderer = Renderer::new();
        let mut out = vec![0u8; w * h * 2];
        for format in PixelFormat::ALL {
            time(&format!("NV12 -> {format:?} 1080p"), Box::new(|| renderer.render(src, format, 1920, 1080, false, &mut out)));
        }
        time("NV12 1080p -> NV12 720p", Box::new(|| renderer.render(src, PixelFormat::Nv12, 1280, 720, false, &mut out)));
        time("NV12 1080p -> YUY2 720p", Box::new(|| renderer.render(src, PixelFormat::Yuy2, 1280, 720, false, &mut out)));
        time("NV12 1080p -> NV12 540p", Box::new(|| renderer.render(src, PixelFormat::Nv12, 960, 540, false, &mut out)));
        time("NV12 1080p -> NV12 360p", Box::new(|| renderer.render(src, PixelFormat::Nv12, 640, 360, false, &mut out)));
        time("NV12 1080p -> 640x480 letterbox", Box::new(|| renderer.render(src, PixelFormat::Nv12, 640, 480, true, &mut out)));
        let mut mirrored = vec![0u8; w * h];
        time("mirror luma 1080p", Box::new(|| copy_plane(&luma, w, &mut mirrored, w, h, Some(1))));
    }
}
