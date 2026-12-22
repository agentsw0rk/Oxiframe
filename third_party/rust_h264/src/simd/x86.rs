//! x86-64 SIMD motion-compensation kernels.
//!
//! Adapted from PR #1 by codepaws. All kernels are bit-exact with the scalar
//! reference in `scalar.rs`:
//! - the 6-tap half-pel FIR accumulates in i16 (max |acc| is 42·255 =
//!   10,710; +16 rounding still fits),
//! - the diagonal filter stages its horizontal pass in i16 and finishes the
//!   vertical pass in i32 lanes (±449,820),
//! - quarter-pel averaging saturates each half-pel result to u8 *before*
//!   `pavgb` ((a+b+1)>>1), matching the scalar clip-then-average order,
//! - chroma bilinear weights sum to 64, so `(sum + 32) >> 6` is always in
//!   0..=255 and needs no saturation clamp.
//!
//! Loads are sized so SIMD chunks never read past the slice lengths callers
//! guarantee (`w + 5` bytes for horizontal-filter sources, `w` for vertical
//! row sets, `w + 1` per chroma row); tails below the chunk width run the
//! scalar reference. Luma blocks are at most 16 wide, so kernels process
//! 16-wide chunks, then one 8-wide chunk, then the scalar tail.
//!
//! SSE2 is part of the x86-64 baseline and needs no runtime check. Kernels
//! using newer instructions (`pmaddubsw` in chroma, 256/512-bit `pavgb` in
//! bi-pred) gate on a level detected once at runtime, which requires the
//! `std` feature; without it those kernels stay on the SSE2/scalar path.

// Whether an SSE2 intrinsic call needs an `unsafe` block depends on the
// toolchain's target_feature rules; keep the blocks and silence the lint
// where they turn out to be redundant.
#![allow(unused_unsafe)]

use core::arch::x86_64::*;

use crate::inter_pred::{avg, clip_u8, fir6};
use crate::once::OnceLock;

use super::scalar::{self, hv_sample, v_sample};

pub use super::scalar::weighted_uni;

/// Detected CPU capability level, in ascending order. `Scalar` is only
/// produced by the test-only force-scalar switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum SimdLevel {
    Scalar,
    Sse2,
    Ssse3,
    Sse41,
    Avx2,
    Avx512,
}

static LEVEL: OnceLock<SimdLevel> = OnceLock::new();

#[cfg(test)]
static FORCE_SCALAR: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Force (or re-enable) scalar code paths process-wide. Test-only: the
/// differential tests run every kernel both ways and compare.
#[cfg(test)]
pub(crate) fn set_force_scalar(force: bool) {
    FORCE_SCALAR.store(force, core::sync::atomic::Ordering::Release);
}

#[cfg(feature = "std")]
fn detect_level() -> SimdLevel {
    // AVX-512 needs BW (byte/word ops) + VL (128/256-bit forms) + F to be
    // useful for integer pixel work.
    if std::arch::is_x86_feature_detected!("avx512bw")
        && std::arch::is_x86_feature_detected!("avx512vl")
        && std::arch::is_x86_feature_detected!("avx512f")
    {
        SimdLevel::Avx512
    } else if std::arch::is_x86_feature_detected!("avx2") {
        SimdLevel::Avx2
    } else if std::arch::is_x86_feature_detected!("sse4.1") {
        SimdLevel::Sse41
    } else if std::arch::is_x86_feature_detected!("ssse3") {
        SimdLevel::Ssse3
    } else {
        SimdLevel::Sse2
    }
}

#[cfg(not(feature = "std"))]
fn detect_level() -> SimdLevel {
    // No runtime feature detection without std; SSE2 is guaranteed on x86-64.
    SimdLevel::Sse2
}

/// Effective SIMD level: detected level, or Scalar when forced (tests).
#[inline]
pub(crate) fn level() -> SimdLevel {
    #[cfg(test)]
    if FORCE_SCALAR.load(core::sync::atomic::Ordering::Acquire) {
        return SimdLevel::Scalar;
    }
    *LEVEL.get_or_init(detect_level)
}

// ---------------------------------------------------------------------------
// Shared building blocks
// ---------------------------------------------------------------------------

/// Widen the low 8 bytes of `x` to i16 lanes.
#[inline(always)]
fn widen8(x: __m128i) -> __m128i {
    unsafe { _mm_unpacklo_epi8(x, _mm_setzero_si128()) }
}

/// Widen the high 8 bytes of `x` to i16 lanes.
#[inline(always)]
fn widen8_hi(x: __m128i) -> __m128i {
    unsafe { _mm_unpackhi_epi8(x, _mm_setzero_si128()) }
}

/// 6-tap FIR accumulate over six already-widened i16x8 vectors:
/// `s0 - 5·s1 + 20·s2 + 20·s3 - 5·s4 + s5`, in i16 without rounding.
#[inline(always)]
unsafe fn fir6_acc_w(w: [__m128i; 6]) -> __m128i {
    let t05 = _mm_add_epi16(w[0], w[5]);
    let t14 = _mm_add_epi16(w[1], w[4]);
    let t23 = _mm_add_epi16(w[2], w[3]);
    let c20 = _mm_set1_epi16(20);
    let c5 = _mm_set1_epi16(5);
    _mm_add_epi16(
        t05,
        _mm_sub_epi16(_mm_mullo_epi16(t23, c20), _mm_mullo_epi16(t14, c5)),
    )
}

/// Round `(acc + 16) >> 5` and saturate an i16x8 accumulator to u8x8
/// (result in the low 8 bytes).
#[inline(always)]
unsafe fn round_pack5(acc: __m128i) -> __m128i {
    let r = _mm_srai_epi16(_mm_add_epi16(acc, _mm_set1_epi16(16)), 5);
    _mm_packus_epi16(r, r)
}

/// Round and saturate two i16x8 accumulators (low and high halves of a
/// 16-wide chunk) into one u8x16 vector.
#[inline(always)]
unsafe fn round_pack5_x2(lo: __m128i, hi: __m128i) -> __m128i {
    _mm_packus_epi16(
        _mm_srai_epi16(_mm_add_epi16(lo, _mm_set1_epi16(16)), 5),
        _mm_srai_epi16(_mm_add_epi16(hi, _mm_set1_epi16(16)), 5),
    )
}

/// Six overlapping 16-byte loads from `src[i..]` for the horizontal FIR.
/// Caller guarantees `i + 16 + 5 <= src.len()`.
#[inline(always)]
unsafe fn load_h16(src: &[u8], i: usize) -> [__m128i; 6] {
    let p = src.as_ptr().add(i);
    [
        _mm_loadu_si128(p as *const __m128i),
        _mm_loadu_si128(p.add(1) as *const __m128i),
        _mm_loadu_si128(p.add(2) as *const __m128i),
        _mm_loadu_si128(p.add(3) as *const __m128i),
        _mm_loadu_si128(p.add(4) as *const __m128i),
        _mm_loadu_si128(p.add(5) as *const __m128i),
    ]
}

/// Six 16-byte loads at column `i` of six rows for the vertical FIR.
/// Caller guarantees `i + 16 <= rows[k].len()`.
#[inline(always)]
unsafe fn load_v16(rows: [&[u8]; 6], i: usize) -> [__m128i; 6] {
    rows.map(|r| _mm_loadu_si128(r.as_ptr().add(i) as *const __m128i))
}

/// 6-tap horizontal FIR of one 8-wide chunk from `src[i..]`.
/// Caller guarantees `i + 8 + 5 <= src.len()`.
#[inline(always)]
unsafe fn fir6_h8(src: &[u8], i: usize) -> __m128i {
    let p = src.as_ptr().add(i);
    fir6_acc_w([
        widen8(_mm_loadl_epi64(p as *const __m128i)),
        widen8(_mm_loadl_epi64(p.add(1) as *const __m128i)),
        widen8(_mm_loadl_epi64(p.add(2) as *const __m128i)),
        widen8(_mm_loadl_epi64(p.add(3) as *const __m128i)),
        widen8(_mm_loadl_epi64(p.add(4) as *const __m128i)),
        widen8(_mm_loadl_epi64(p.add(5) as *const __m128i)),
    ])
}

/// 6-tap vertical FIR of one 8-wide chunk from six row slices at offset `i`.
/// Caller guarantees `i + 8 <= rows[k].len()`.
#[inline(always)]
unsafe fn fir6_v8(rows: [&[u8]; 6], i: usize) -> __m128i {
    fir6_acc_w(rows.map(|r| widen8(_mm_loadl_epi64(r.as_ptr().add(i) as *const __m128i))))
}

/// Load 8 bytes from `src[i..]` into the low half of a vector.
#[inline(always)]
unsafe fn load8(src: &[u8], i: usize) -> __m128i {
    _mm_loadl_epi64(src.as_ptr().add(i) as *const __m128i)
}

/// Store the low 8 bytes of `x` to `out[i..i+8]`.
#[inline(always)]
unsafe fn store8(out: &mut [u8], i: usize, x: __m128i) {
    _mm_storel_epi64(out.as_mut_ptr().add(i) as *mut __m128i, x);
}

/// Store 16 bytes of `x` to `out[i..i+16]`.
#[inline(always)]
unsafe fn store16(out: &mut [u8], i: usize, x: __m128i) {
    _mm_storeu_si128(out.as_mut_ptr().add(i) as *mut __m128i, x);
}

/// Stage-1 horizontal FIR (unrounded i16) of six rows at chunk offset `i`.
/// Each row must have `i + 8 + 5` accessible bytes.
#[inline(always)]
unsafe fn hv_stage1(rows_hv: &[&[u8]; 6], i: usize) -> [__m128i; 6] {
    [
        fir6_h8(rows_hv[0], i),
        fir6_h8(rows_hv[1], i),
        fir6_h8(rows_hv[2], i),
        fir6_h8(rows_hv[3], i),
        fir6_h8(rows_hv[4], i),
        fir6_h8(rows_hv[5], i),
    ]
}

/// Vertical FIR over six staged i16x8 rows, rounds `(v + 512) >> 10` and
/// clips to u8. Result in the low 8 bytes.
///
/// `madd` turns 8 i16 lanes into 4 i32 lanes, so the low and high halves of
/// each row pair are accumulated separately (outputs 0..3 and 4..7) and
/// concatenated by the final `packs_epi32`.
#[inline(always)]
unsafe fn hv_vertical(h: &[__m128i; 6]) -> __m128i {
    // madd weights as i16 pairs packed into i32 lanes: [1, -5], [20, 20], [-5, 1].
    let w01 = _mm_set1_epi32(1i32 | ((-5i32) << 16));
    let w23 = _mm_set1_epi32(20 | (20i32 << 16));
    let w45 = _mm_set1_epi32((-5i32 & 0xFFFF) | (1i32 << 16));
    let mut sum_lo = _mm_madd_epi16(_mm_unpacklo_epi16(h[0], h[1]), w01);
    let mut sum_hi = _mm_madd_epi16(_mm_unpackhi_epi16(h[0], h[1]), w01);
    sum_lo = _mm_add_epi32(sum_lo, _mm_madd_epi16(_mm_unpacklo_epi16(h[2], h[3]), w23));
    sum_hi = _mm_add_epi32(sum_hi, _mm_madd_epi16(_mm_unpackhi_epi16(h[2], h[3]), w23));
    sum_lo = _mm_add_epi32(sum_lo, _mm_madd_epi16(_mm_unpacklo_epi16(h[4], h[5]), w45));
    sum_hi = _mm_add_epi32(sum_hi, _mm_madd_epi16(_mm_unpackhi_epi16(h[4], h[5]), w45));
    let round = |s: __m128i| _mm_srai_epi32(_mm_add_epi32(s, _mm_set1_epi32(512)), 10);
    _mm_packus_epi16(
        _mm_packs_epi32(round(sum_lo), round(sum_hi)),
        _mm_setzero_si128(),
    )
}

// ---------------------------------------------------------------------------
// Kernels. Each dispatches on `level()`; SSE2 paths need no feature check.
// ---------------------------------------------------------------------------

/// Horizontal half-pel FIR for a row of `w` pixels; `src` has `w + 5` bytes.
#[inline(never)]
pub fn row_half_pel_h(src: &[u8], out: &mut [u8], w: usize) {
    if level() == SimdLevel::Scalar {
        return scalar::row_half_pel_h(src, out, w);
    }
    debug_assert!(src.len() >= w + 5 && out.len() >= w);
    let mut i = 0;
    // SAFETY: src has w + 5 bytes and out has w bytes; every chunk below
    // stays within i + chunk + 5 <= w + 5.
    unsafe {
        while i + 16 <= w {
            let l = load_h16(src, i);
            store16(
                out,
                i,
                round_pack5_x2(fir6_acc_w(l.map(widen8)), fir6_acc_w(l.map(widen8_hi))),
            );
            i += 16;
        }
        if i + 8 <= w {
            store8(out, i, round_pack5(fir6_h8(src, i)));
            i += 8;
        }
    }
    while i < w {
        out[i] = clip_u8((fir6(src, i) + 16) >> 5);
        i += 1;
    }
}

/// Vertical half-pel FIR for a row of `w` pixels; each of `rows` has `w` bytes.
#[inline(never)]
pub fn row_half_pel_v(rows: [&[u8]; 6], out: &mut [u8], w: usize) {
    if level() == SimdLevel::Scalar {
        return scalar::row_half_pel_v(rows, out, w);
    }
    debug_assert!(rows.iter().all(|r| r.len() >= w) && out.len() >= w);
    let mut i = 0;
    // SAFETY: every row has w bytes and out has w bytes.
    unsafe {
        while i + 16 <= w {
            let l = load_v16(rows, i);
            store16(
                out,
                i,
                round_pack5_x2(fir6_acc_w(l.map(widen8)), fir6_acc_w(l.map(widen8_hi))),
            );
            i += 16;
        }
        if i + 8 <= w {
            store8(out, i, round_pack5(fir6_v8(rows, i)));
            i += 8;
        }
    }
    while i < w {
        out[i] = v_sample(&rows, i);
        i += 1;
    }
}

/// Diagonal half-pel FIR for a row of `w` pixels; each of `rows` has
/// `w + 5` bytes. Two-stage: horizontal into i16, vertical in i32.
#[inline(never)]
pub fn row_half_pel_hv(rows: [&[u8]; 6], out: &mut [u8], w: usize) {
    if level() == SimdLevel::Scalar {
        return scalar::row_half_pel_hv(rows, out, w);
    }
    debug_assert!(rows.iter().all(|r| r.len() >= w + 5) && out.len() >= w);
    let mut i = 0;
    // SAFETY: every row has w + 5 bytes and out has w bytes.
    unsafe {
        while i + 8 <= w {
            store8(out, i, hv_vertical(&hv_stage1(&rows, i)));
            i += 8;
        }
    }
    while i < w {
        out[i] = hv_sample(&rows, i);
        i += 1;
    }
}

/// Quarter-pel `avg(integer_row, h_half_pel)` (arm (1,0)).
#[inline(never)]
pub fn row_avg_int_h(int_row: &[u8], src_h: &[u8], out: &mut [u8], w: usize) {
    if level() == SimdLevel::Scalar {
        return scalar::row_avg_int_h(int_row, src_h, out, w);
    }
    debug_assert!(int_row.len() >= w && src_h.len() >= w + 5 && out.len() >= w);
    let mut i = 0;
    // SAFETY: int_row has w bytes, src_h has w + 5 bytes, out has w bytes.
    unsafe {
        while i + 8 <= w {
            let hp = round_pack5(fir6_h8(src_h, i));
            store8(out, i, _mm_avg_epu8(load8(int_row, i), hp));
            i += 8;
        }
    }
    while i < w {
        let hp = clip_u8((fir6(src_h, i) + 16) >> 5);
        out[i] = avg(int_row[i], hp);
        i += 1;
    }
}

/// Quarter-pel `avg(h_half_pel, integer_row)` (arm (3,0), integer row at +1).
#[inline(never)]
pub fn row_avg_h_int(src_h: &[u8], int_row: &[u8], out: &mut [u8], w: usize) {
    // avg is symmetric, so this is the same computation with operands swapped.
    row_avg_int_h(int_row, src_h, out, w);
}

/// Quarter-pel `avg(integer_row, v_half_pel)` (arms (0,1) and (0,3)).
#[inline(never)]
pub fn row_avg_int_v(int_row: &[u8], rows: [&[u8]; 6], out: &mut [u8], w: usize) {
    if level() == SimdLevel::Scalar {
        return scalar::row_avg_int_v(int_row, rows, out, w);
    }
    debug_assert!(int_row.len() >= w && rows.iter().all(|r| r.len() >= w) && out.len() >= w);
    let mut i = 0;
    // SAFETY: int_row and every row have w bytes, out has w bytes.
    unsafe {
        while i + 8 <= w {
            let vp = round_pack5(fir6_v8(rows, i));
            store8(out, i, _mm_avg_epu8(load8(int_row, i), vp));
            i += 8;
        }
    }
    while i < w {
        out[i] = avg(int_row[i], v_sample(&rows, i));
        i += 1;
    }
}

/// Quarter-pel `avg(h_half_pel, v_half_pel)` (arms (1,1), (3,1), (1,3), (3,3)).
#[inline(never)]
pub fn row_avg_h_v(src_h: &[u8], rows_v: [&[u8]; 6], out: &mut [u8], w: usize) {
    if level() == SimdLevel::Scalar {
        return scalar::row_avg_h_v(src_h, rows_v, out, w);
    }
    debug_assert!(src_h.len() >= w + 5 && rows_v.iter().all(|r| r.len() >= w) && out.len() >= w);
    let mut i = 0;
    // SAFETY: src_h has w + 5 bytes, every row has w bytes, out has w bytes.
    unsafe {
        while i + 8 <= w {
            let hp = round_pack5(fir6_h8(src_h, i));
            let vp = round_pack5(fir6_v8(rows_v, i));
            store8(out, i, _mm_avg_epu8(hp, vp));
            i += 8;
        }
    }
    while i < w {
        let hp = clip_u8((fir6(src_h, i) + 16) >> 5);
        out[i] = avg(hp, v_sample(&rows_v, i));
        i += 1;
    }
}

/// Quarter-pel `avg(h_half_pel, hv_half_pel)` (arms (2,1) and (2,3)).
#[inline(never)]
pub fn row_avg_h_hv(src_h: &[u8], rows_hv: [&[u8]; 6], out: &mut [u8], w: usize) {
    if level() == SimdLevel::Scalar {
        return scalar::row_avg_h_hv(src_h, rows_hv, out, w);
    }
    debug_assert!(
        src_h.len() >= w + 5 && rows_hv.iter().all(|r| r.len() >= w + 5) && out.len() >= w
    );
    let mut i = 0;
    // SAFETY: src_h and every row have w + 5 bytes, out has w bytes.
    unsafe {
        while i + 8 <= w {
            let hp = round_pack5(fir6_h8(src_h, i));
            let hvp = hv_vertical(&hv_stage1(&rows_hv, i));
            store8(out, i, _mm_avg_epu8(hp, hvp));
            i += 8;
        }
    }
    while i < w {
        let hp = clip_u8((fir6(src_h, i) + 16) >> 5);
        out[i] = avg(hp, hv_sample(&rows_hv, i));
        i += 1;
    }
}

/// Quarter-pel `avg(v_half_pel, hv_half_pel)` (arms (1,2) and (3,2)).
#[inline(never)]
pub fn row_avg_v_hv(rows_v: [&[u8]; 6], rows_hv: [&[u8]; 6], out: &mut [u8], w: usize) {
    if level() == SimdLevel::Scalar {
        return scalar::row_avg_v_hv(rows_v, rows_hv, out, w);
    }
    debug_assert!(
        rows_v.iter().all(|r| r.len() >= w)
            && rows_hv.iter().all(|r| r.len() >= w + 5)
            && out.len() >= w
    );
    let mut i = 0;
    // SAFETY: rows_v have w bytes, rows_hv have w + 5 bytes, out has w bytes.
    unsafe {
        while i + 8 <= w {
            let vp = round_pack5(fir6_v8(rows_v, i));
            let hvp = hv_vertical(&hv_stage1(&rows_hv, i));
            store8(out, i, _mm_avg_epu8(vp, hvp));
            i += 8;
        }
    }
    while i < w {
        out[i] = avg(v_sample(&rows_v, i), hv_sample(&rows_hv, i));
        i += 1;
    }
}

/// Chroma bilinear interpolation block (in-bounds path). Reads
/// `block_w + 1` bytes from each of `block_h + 1` rows starting at
/// `top_off` in `ref_plane` (row stride `ref_width`). Weights sum to 64.
///
/// The SIMD path uses `pmaddubsw` (SSSE3) and runs only when SSSE3 was
/// detected at runtime; otherwise the scalar reference is used.
#[allow(clippy::too_many_arguments)]
pub fn chroma_bilinear_block(
    ref_plane: &[u8],
    top_off: usize,
    ref_width: usize,
    block_w: usize,
    block_h: usize,
    output: &mut [u8],
    c00: u8,
    c01: u8,
    c10: u8,
    c11: u8,
) {
    if level() >= SimdLevel::Ssse3 {
        debug_assert!(output.len() >= block_w * block_h);
        debug_assert!(ref_plane.len() > top_off + block_h * ref_width + block_w);
        // SAFETY: SSSE3 was detected; the caller guarantees block_h + 1 rows
        // of block_w + 1 bytes are readable from top_off (checked above in
        // debug builds).
        unsafe {
            ssse3_chroma_bilinear_block(
                ref_plane, top_off, ref_width, block_w, block_h, output, c00, c01, c10, c11,
            )
        }
    } else {
        scalar::chroma_bilinear_block(
            ref_plane, top_off, ref_width, block_w, block_h, output, c00, c01, c10, c11,
        );
    }
}

#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "ssse3")]
#[inline(never)]
unsafe fn ssse3_chroma_bilinear_block(
    ref_plane: &[u8],
    top_off: usize,
    ref_width: usize,
    block_w: usize,
    block_h: usize,
    output: &mut [u8],
    c00: u8,
    c01: u8,
    c10: u8,
    c11: u8,
) {
    // Weight vectors as u8 pairs for maddubs: [c00, c01] and [c10, c11].
    let wa = _mm_set1_epi16(((c01 as i16) << 8) | c00 as i16);
    let wb = _mm_set1_epi16(((c11 as i16) << 8) | c10 as i16);
    for row in 0..block_h {
        let top_p = ref_plane.as_ptr().add(top_off + row * ref_width);
        let bot_p = top_p.add(ref_width);
        let out_p = output.as_mut_ptr().add(row * block_w);
        let mut i = 0;
        while i + 8 <= block_w {
            // Interleave (top[i], top[i+1]) pairs so lane k holds pixel i+k.
            let t = _mm_loadl_epi64(top_p.add(i) as *const __m128i);
            let t1 = _mm_loadl_epi64(top_p.add(i + 1) as *const __m128i);
            let ta = _mm_unpacklo_epi8(t, t1);
            let b = _mm_loadl_epi64(bot_p.add(i) as *const __m128i);
            let b1 = _mm_loadl_epi64(bot_p.add(i + 1) as *const __m128i);
            let bb = _mm_unpacklo_epi8(b, b1);
            // (c00·t + c01·t1) + (c10·b + c11·b1), max 64·255 = 16320 (i16-safe)
            let acc = _mm_add_epi16(_mm_maddubs_epi16(ta, wa), _mm_maddubs_epi16(bb, wb));
            let res = _mm_srai_epi16(_mm_add_epi16(acc, _mm_set1_epi16(32)), 6);
            _mm_storel_epi64(out_p.add(i) as *mut __m128i, _mm_packus_epi16(res, res));
            i += 8;
        }
        while i < block_w {
            let val = c00 as i32 * *top_p.add(i) as i32
                + c01 as i32 * *top_p.add(i + 1) as i32
                + c10 as i32 * *bot_p.add(i) as i32
                + c11 as i32 * *bot_p.add(i + 1) as i32;
            *out_p.add(i) = ((val + 32) >> 6) as u8;
            i += 1;
        }
    }
}

/// Bi-prediction averaging (spec 8.4.2.3.2): `out[k] = (a[k] + b[k] + 1) >> 1`,
/// exactly `pavgb`. Uses the widest available variant with a scalar tail.
pub fn bi_pred_avg(pred_l0: &[u8], pred_l1: &[u8], output: &mut [u8]) {
    let n = output.len().min(pred_l0.len()).min(pred_l1.len());
    let lvl = level();
    // SAFETY: each variant only runs when its feature level was detected,
    // and all loads/stores stay below n.
    unsafe {
        if lvl >= SimdLevel::Avx512 {
            avx512_avg_bytes(pred_l0, pred_l1, output, n)
        } else if lvl >= SimdLevel::Avx2 {
            avx2_avg_bytes(pred_l0, pred_l1, output, n)
        } else if lvl >= SimdLevel::Sse2 {
            sse2_avg_bytes(pred_l0, pred_l1, output, n)
        } else {
            scalar::bi_pred_avg(pred_l0, pred_l1, output)
        }
    }
}

#[inline(always)]
unsafe fn sse_avg_tail(a: &[u8], b: &[u8], out: &mut [u8], mut i: usize, n: usize) {
    while i + 16 <= n {
        let va = _mm_loadu_si128(a.as_ptr().add(i) as *const __m128i);
        let vb = _mm_loadu_si128(b.as_ptr().add(i) as *const __m128i);
        store16(out, i, _mm_avg_epu8(va, vb));
        i += 16;
    }
    while i < n {
        out[i] = avg(a[i], b[i]);
        i += 1;
    }
}

#[target_feature(enable = "sse2")]
#[inline(never)]
unsafe fn sse2_avg_bytes(a: &[u8], b: &[u8], out: &mut [u8], n: usize) {
    sse_avg_tail(a, b, out, 0, n);
}

#[target_feature(enable = "avx2")]
#[inline(never)]
unsafe fn avx2_avg_bytes(a: &[u8], b: &[u8], out: &mut [u8], n: usize) {
    let mut i = 0;
    while i + 32 <= n {
        let va = _mm256_loadu_si256(a.as_ptr().add(i) as *const __m256i);
        let vb = _mm256_loadu_si256(b.as_ptr().add(i) as *const __m256i);
        _mm256_storeu_si256(
            out.as_mut_ptr().add(i) as *mut __m256i,
            _mm256_avg_epu8(va, vb),
        );
        i += 32;
    }
    sse_avg_tail(a, b, out, i, n);
}

#[target_feature(enable = "avx512bw,avx512vl,avx512f")]
#[inline(never)]
unsafe fn avx512_avg_bytes(a: &[u8], b: &[u8], out: &mut [u8], n: usize) {
    let mut i = 0;
    while i + 64 <= n {
        let va = _mm512_loadu_si512(a.as_ptr().add(i) as *const __m512i);
        let vb = _mm512_loadu_si512(b.as_ptr().add(i) as *const __m512i);
        _mm512_storeu_si512(
            out.as_mut_ptr().add(i) as *mut __m512i,
            _mm512_avg_epu8(va, vb),
        );
        i += 64;
    }
    // Buffers are at most 16x16 (256 bytes); finish with SSE-wide chunks.
    sse_avg_tail(a, b, out, i, n);
}

// ---------------------------------------------------------------------------
// Weighted bi-prediction (8-bit)
// ---------------------------------------------------------------------------
//
// `out = clip(((a * w0 + b * w1 + round) >> shift) + offset)` in i32 lanes: `pmaddwd` on the
// interleaved (a, b) words gives the exact `a * w0 + b * w1` (weights must fit i16, else the scalar
// reference runs), then add, arithmetic shift, add and saturating packs (`packssdw` + `packuswb` equal
// `clamp(0, 255)` for any i32). SSE2 only (x86-64 baseline, no runtime check). Bit-exact with
// `scalar::weighted_bi` / `weighted_bi_implicit`.

/// Shared body: `((a * w0 + b * w1 + round) >> shift) + offset` clipped to u8 for the first `n`
/// samples (multiples of 16 only; the caller finishes the tail with the scalar loop).
#[inline(always)]
unsafe fn weighted_bi_sse2(
    a: &[u8],
    b: &[u8],
    out: &mut [u8],
    n: usize,
    (w0, w1): (i32, i32),
    (round, shift, offset): (i32, i32, i32),
) -> usize {
    let wv = _mm_set1_epi32((w0 as u16 as i32) | (w1 << 16));
    let (rv, ov) = (_mm_set1_epi32(round), _mm_set1_epi32(offset));
    let sh = _mm_cvtsi32_si128(shift);
    let zero = _mm_setzero_si128();
    let mut i = 0;
    while i + 16 <= n {
        let va = _mm_loadu_si128(a.as_ptr().add(i) as *const __m128i);
        let vb = _mm_loadu_si128(b.as_ptr().add(i) as *const __m128i);
        let (a_lo, a_hi) = (_mm_unpacklo_epi8(va, zero), _mm_unpackhi_epi8(va, zero));
        let (b_lo, b_hi) = (_mm_unpacklo_epi8(vb, zero), _mm_unpackhi_epi8(vb, zero));
        let f = |x: __m128i| {
            let t = _mm_add_epi32(_mm_madd_epi16(x, wv), rv);
            _mm_add_epi32(_mm_sra_epi32(t, sh), ov)
        };
        let r0 = f(_mm_unpacklo_epi16(a_lo, b_lo));
        let r1 = f(_mm_unpackhi_epi16(a_lo, b_lo));
        let r2 = f(_mm_unpacklo_epi16(a_hi, b_hi));
        let r3 = f(_mm_unpackhi_epi16(a_hi, b_hi));
        store16(
            out,
            i,
            _mm_packus_epi16(_mm_packs_epi32(r0, r1), _mm_packs_epi32(r2, r3)),
        );
        i += 16;
    }
    i
}

/// Apply explicit weighted bi-prediction (spec 8.4.2.3.2).
/// Formula: `clip((p0*w0 + p1*w1 + round) >> (denom+1) + (o0+o1+1)>>1)`
#[allow(clippy::too_many_arguments)]
pub fn weighted_bi(
    pred_l0: &[u8],
    pred_l1: &[u8],
    output: &mut [u8],
    log2_denom: u32,
    w0: i32,
    o0: i32,
    w1: i32,
    o1: i32,
) {
    let n = output.len().min(pred_l0.len()).min(pred_l1.len());
    let fits = i16::try_from(w0).is_ok() && i16::try_from(w1).is_ok() && log2_denom <= 7;
    if level() < SimdLevel::Sse2 || !fits || n < 16 {
        return scalar::weighted_bi(pred_l0, pred_l1, output, log2_denom, w0, o0, w1, o1);
    }
    let offset = (o0 + o1 + 1) >> 1;
    // SAFETY: SSE2 is the x86-64 baseline; loads and stores stay below `n`.
    let done = unsafe {
        weighted_bi_sse2(
            pred_l0,
            pred_l1,
            output,
            n,
            (w0, w1),
            (1i32 << log2_denom, log2_denom as i32 + 1, offset),
        )
    };
    scalar::weighted_bi(
        &pred_l0[done..n],
        &pred_l1[done..n],
        &mut output[done..n],
        log2_denom,
        w0,
        o0,
        w1,
        o1,
    );
}

/// Apply implicit weighted bi-prediction for B-slices (spec 8.4.2.3.2).
/// Uses POC-distance-derived weights with fixed log2_denom=5.
pub fn weighted_bi_implicit(pred_l0: &[u8], pred_l1: &[u8], output: &mut [u8], w0: i32, w1: i32) {
    let n = output.len().min(pred_l0.len()).min(pred_l1.len());
    if level() < SimdLevel::Sse2
        || i16::try_from(w0).is_err()
        || i16::try_from(w1).is_err()
        || n < 16
    {
        return scalar::weighted_bi_implicit(pred_l0, pred_l1, output, w0, w1);
    }
    // SAFETY: SSE2 is the x86-64 baseline; loads and stores stay below `n`.
    let done = unsafe { weighted_bi_sse2(pred_l0, pred_l1, output, n, (w0, w1), (1 << 5, 6, 0)) };
    scalar::weighted_bi_implicit(
        &pred_l0[done..n],
        &pred_l1[done..n],
        &mut output[done..n],
        w0,
        w1,
    );
}

// ---------------------------------------------------------------------------
// H.264 deblocking (16 lines across one edge, 8-bit)
// ---------------------------------------------------------------------------
//
// SSE2 only (x86-64 baseline, no runtime check): one 128-bit register holds
// sample k of all 16 lines, so a wider vector has nothing to add. Per-line
// decisions are lane masks, as in the NEON and WASM kernels. Bit-exact with
// `scalar::deblock_*_lines`; inputs the kernels do not model (thresholds
// beyond u8, negative tC0) go to the scalar reference.

/// Per-lane `a < b` for unsigned bytes (0xFF where true).
#[inline(always)]
unsafe fn lt_u8(a: __m128i, b: __m128i) -> __m128i {
    let ge = _mm_cmpeq_epi8(_mm_subs_epu8(b, a), _mm_setzero_si128());
    _mm_xor_si128(ge, _mm_set1_epi8(-1))
}

/// `|a - b|` per unsigned byte lane.
#[inline(always)]
unsafe fn absdiff_u8(a: __m128i, b: __m128i) -> __m128i {
    _mm_or_si128(_mm_subs_epu8(a, b), _mm_subs_epu8(b, a))
}

/// `(a & m) | (b & !m)`.
#[inline(always)]
unsafe fn select(m: __m128i, a: __m128i, b: __m128i) -> __m128i {
    _mm_or_si128(_mm_and_si128(m, a), _mm_andnot_si128(m, b))
}

/// `(a + b) >> 1` per u8 lane, without rounding.
#[inline(always)]
unsafe fn halfsum_u8(a: __m128i, b: __m128i) -> __m128i {
    // a + b = 2 (a & b) + (a ^ b); the shifted half cannot cross byte lanes
    // once the low bit of every byte is cleared first
    let x = _mm_and_si128(_mm_xor_si128(a, b), _mm_set1_epi8(-2));
    _mm_add_epi8(_mm_and_si128(a, b), _mm_srli_epi16(x, 1))
}

#[inline(always)]
unsafe fn ld_lines(s: &[[u8; 16]; 8], k: usize) -> __m128i {
    _mm_loadu_si128(s[k].as_ptr() as *const __m128i)
}

#[inline(always)]
unsafe fn st_lines(s: &mut [[u8; 16]; 8], k: usize, v: __m128i) {
    _mm_storeu_si128(s[k].as_mut_ptr() as *mut __m128i, v)
}

/// Delta of the normal filter on i16 lanes:
/// `clamp((((q0 - p0) << 2) + (p1 - q1) + 4) >> 3, -tc, tc)`.
#[inline(always)]
unsafe fn normal_delta(p0: __m128i, q0: __m128i, p1: __m128i, q1: __m128i, tc: __m128i) -> __m128i {
    let d = _mm_add_epi16(
        _mm_slli_epi16(_mm_sub_epi16(q0, p0), 2),
        _mm_sub_epi16(p1, q1),
    );
    let d = _mm_srai_epi16(_mm_add_epi16(d, _mm_set1_epi16(4)), 3);
    _mm_min_epi16(_mm_max_epi16(d, _mm_sub_epi16(_mm_setzero_si128(), tc)), tc)
}

/// Luma deblocking of 16 lines across one edge; see
/// `scalar::deblock_luma_lines`.
#[inline(never)]
pub fn deblock_luma_lines(
    s: &mut [[u8; 16]; 8],
    bs: &[i8; 16],
    tc0: &[i8; 16],
    alpha: i32,
    beta: i32,
) {
    if level() == SimdLevel::Scalar || (alpha as u32) > 255 || (beta as u32) > 255 {
        return scalar::deblock_luma_lines(s, bs, tc0, alpha, beta);
    }
    // SAFETY: SSE2 is part of the x86-64 baseline. Every load and store is
    // an unaligned 16-byte access to one fixed-size row of `s`, `bs` or `tc0`.
    unsafe {
        let zero = _mm_setzero_si128();
        let bsv = _mm_loadu_si128(bs.as_ptr() as *const __m128i);
        let tc0v = _mm_loadu_si128(tc0.as_ptr() as *const __m128i);
        if _mm_movemask_epi8(tc0v) != 0 {
            return scalar::deblock_luma_lines(s, bs, tc0, alpha, beta);
        }
        let (p3, p2, p1, p0) = (
            ld_lines(s, 0),
            ld_lines(s, 1),
            ld_lines(s, 2),
            ld_lines(s, 3),
        );
        let (q0, q1, q2, q3) = (
            ld_lines(s, 4),
            ld_lines(s, 5),
            ld_lines(s, 6),
            ld_lines(s, 7),
        );
        let alpha_v = _mm_set1_epi8(alpha as u8 as i8);
        let beta_v = _mm_set1_epi8(beta as u8 as i8);

        // Line test: bS > 0, |p0 - q0| < alpha, |p1 - p0| < beta, |q1 - q0| < beta
        let mut filt = _mm_cmpgt_epi8(bsv, zero);
        filt = _mm_and_si128(filt, lt_u8(absdiff_u8(p0, q0), alpha_v));
        filt = _mm_and_si128(filt, lt_u8(absdiff_u8(p1, p0), beta_v));
        filt = _mm_and_si128(filt, lt_u8(absdiff_u8(q1, q0), beta_v));
        if _mm_movemask_epi8(filt) == 0 {
            return;
        }
        let ap = lt_u8(absdiff_u8(p2, p0), beta_v);
        let aq = lt_u8(absdiff_u8(q2, q0), beta_v);
        let strong = _mm_and_si128(filt, _mm_cmpeq_epi8(bsv, _mm_set1_epi8(4)));
        let normal = _mm_andnot_si128(strong, filt);

        // --- Normal filter (bS 1..3) ---
        let avg = _mm_avg_epu8(p0, q0);
        let np1 = _mm_min_epu8(
            _mm_max_epu8(halfsum_u8(p2, avg), _mm_subs_epu8(p1, tc0v)),
            _mm_adds_epu8(p1, tc0v),
        );
        let nq1 = _mm_min_epu8(
            _mm_max_epu8(halfsum_u8(q2, avg), _mm_subs_epu8(q1, tc0v)),
            _mm_adds_epu8(q1, tc0v),
        );
        // tc = tc0 + ap + aq in i16 (masks are -1 per 16-bit lane once
        // unpacked with themselves)
        let tc = |hi: bool| {
            let un = |a: __m128i, b: __m128i| {
                if hi {
                    _mm_unpackhi_epi8(a, b)
                } else {
                    _mm_unpacklo_epi8(a, b)
                }
            };
            _mm_sub_epi16(_mm_sub_epi16(un(tc0v, zero), un(ap, ap)), un(aq, aq))
        };
        let (tc_lo, tc_hi) = (tc(false), tc(true));
        let dl = normal_delta(widen8(p0), widen8(q0), widen8(p1), widen8(q1), tc_lo);
        let dh = normal_delta(
            widen8_hi(p0),
            widen8_hi(q0),
            widen8_hi(p1),
            widen8_hi(q1),
            tc_hi,
        );
        let np0 = _mm_packus_epi16(
            _mm_add_epi16(widen8(p0), dl),
            _mm_add_epi16(widen8_hi(p0), dh),
        );
        let nq0 = _mm_packus_epi16(
            _mm_sub_epi16(widen8(q0), dl),
            _mm_sub_epi16(widen8_hi(q0), dh),
        );

        // --- Strong filter (bS 4), sums in u16 ---
        let small = _mm_set1_epi8(((alpha >> 2) + 2) as u8 as i8);
        let gap = lt_u8(absdiff_u8(p0, q0), small);
        let sp = _mm_and_si128(gap, ap);
        let sq = _mm_and_si128(gap, aq);
        let strong_side = |a3: __m128i,
                           a2: __m128i,
                           a1: __m128i,
                           a0: __m128i,
                           b0: __m128i,
                           b1: __m128i|
         -> [__m128i; 4] {
            let half = |hi: bool| {
                let w = |v: __m128i| if hi { widen8_hi(v) } else { widen8(v) };
                let (a3, a2, a1, a0, b0, b1) = (w(a3), w(a2), w(a1), w(a0), w(b0), w(b1));
                let a1a0b0 = _mm_add_epi16(_mm_add_epi16(a1, a0), b0);
                // (a2 + 2 (a1 + a0 + b0) + b1 + 4) >> 3
                let x0 = _mm_add_epi16(
                    _mm_add_epi16(a2, _mm_slli_epi16(a1a0b0, 1)),
                    _mm_add_epi16(b1, _mm_set1_epi16(4)),
                );
                // (a2 + a1 + a0 + b0 + 2) >> 2
                let x1 = _mm_add_epi16(_mm_add_epi16(a2, a1a0b0), _mm_set1_epi16(2));
                // (2 a3 + 3 a2 + a1 + a0 + b0 + 4) >> 3
                let x2 = _mm_add_epi16(
                    _mm_add_epi16(
                        _mm_slli_epi16(a3, 1),
                        _mm_mullo_epi16(a2, _mm_set1_epi16(3)),
                    ),
                    _mm_add_epi16(a1a0b0, _mm_set1_epi16(4)),
                );
                // (2 a1 + a0 + b1 + 2) >> 2
                let w0 = _mm_add_epi16(
                    _mm_add_epi16(_mm_slli_epi16(a1, 1), a0),
                    _mm_add_epi16(b1, _mm_set1_epi16(2)),
                );
                [
                    _mm_srli_epi16(x0, 3),
                    _mm_srli_epi16(x1, 2),
                    _mm_srli_epi16(x2, 3),
                    _mm_srli_epi16(w0, 2),
                ]
            };
            let (l, h) = (half(false), half(true));
            core::array::from_fn(|k| _mm_packus_epi16(l[k], h[k]))
        };
        let [sp0, sp1, sp2, wp0] = strong_side(p3, p2, p1, p0, q0, q1);
        let [sq0, sq1, sq2, wq0] = strong_side(q3, q2, q1, q0, p0, p1);

        // --- Select ---
        let out_p0 = select(normal, np0, select(strong, select(sp, sp0, wp0), p0));
        let out_q0 = select(normal, nq0, select(strong, select(sq, sq0, wq0), q0));
        let out_p1 = select(
            _mm_and_si128(normal, ap),
            np1,
            select(_mm_and_si128(strong, sp), sp1, p1),
        );
        let out_q1 = select(
            _mm_and_si128(normal, aq),
            nq1,
            select(_mm_and_si128(strong, sq), sq1, q1),
        );
        let out_p2 = select(_mm_and_si128(strong, sp), sp2, p2);
        let out_q2 = select(_mm_and_si128(strong, sq), sq2, q2);
        st_lines(s, 1, out_p2);
        st_lines(s, 2, out_p1);
        st_lines(s, 3, out_p0);
        st_lines(s, 4, out_q0);
        st_lines(s, 5, out_q1);
        st_lines(s, 6, out_q2);
    }
}

/// Chroma deblocking of 16 lines across one edge; see
/// `scalar::deblock_chroma_lines`.
#[inline(never)]
pub fn deblock_chroma_lines(
    s: &mut [[u8; 16]; 8],
    bs: &[i8; 16],
    tc0: &[i8; 16],
    alpha: i32,
    beta: i32,
) {
    if level() == SimdLevel::Scalar || (alpha as u32) > 255 || (beta as u32) > 255 {
        return scalar::deblock_chroma_lines(s, bs, tc0, alpha, beta);
    }
    // SAFETY: as in `deblock_luma_lines`.
    unsafe {
        let zero = _mm_setzero_si128();
        let bsv = _mm_loadu_si128(bs.as_ptr() as *const __m128i);
        let tc0v = _mm_loadu_si128(tc0.as_ptr() as *const __m128i);
        if _mm_movemask_epi8(tc0v) != 0 {
            return scalar::deblock_chroma_lines(s, bs, tc0, alpha, beta);
        }
        let (p1, p0, q0, q1) = (
            ld_lines(s, 2),
            ld_lines(s, 3),
            ld_lines(s, 4),
            ld_lines(s, 5),
        );
        let alpha_v = _mm_set1_epi8(alpha as u8 as i8);
        let beta_v = _mm_set1_epi8(beta as u8 as i8);
        let mut filt = _mm_cmpgt_epi8(bsv, zero);
        filt = _mm_and_si128(filt, lt_u8(absdiff_u8(p0, q0), alpha_v));
        filt = _mm_and_si128(filt, lt_u8(absdiff_u8(p1, p0), beta_v));
        filt = _mm_and_si128(filt, lt_u8(absdiff_u8(q1, q0), beta_v));
        if _mm_movemask_epi8(filt) == 0 {
            return;
        }
        let strong = _mm_and_si128(filt, _mm_cmpeq_epi8(bsv, _mm_set1_epi8(4)));
        let half = |hi: bool| {
            let w = |v: __m128i| if hi { widen8_hi(v) } else { widen8(v) };
            let (wp1, wp0, wq0, wq1) = (w(p1), w(p0), w(q0), w(q1));
            let wtc = _mm_add_epi16(w(tc0v), _mm_set1_epi16(1));
            let d = normal_delta(wp0, wq0, wp1, wq1, wtc);
            let np0 = _mm_add_epi16(wp0, d);
            let nq0 = _mm_sub_epi16(wq0, d);
            // Strong: (2 p1 + p0 + q1 + 2) >> 2 and (2 q1 + q0 + p1 + 2) >> 2
            let two = _mm_set1_epi16(2);
            let sp0 = _mm_srli_epi16(
                _mm_add_epi16(
                    _mm_add_epi16(_mm_slli_epi16(wp1, 1), wp0),
                    _mm_add_epi16(wq1, two),
                ),
                2,
            );
            let sq0 = _mm_srli_epi16(
                _mm_add_epi16(
                    _mm_add_epi16(_mm_slli_epi16(wq1, 1), wq0),
                    _mm_add_epi16(wp1, two),
                ),
                2,
            );
            [np0, nq0, sp0, sq0]
        };
        let (l, h) = (half(false), half(true));
        let [np0, nq0, sp0, sq0] = core::array::from_fn(|k| _mm_packus_epi16(l[k], h[k]));
        let out_p0 = select(filt, select(strong, sp0, np0), p0);
        let out_q0 = select(filt, select(strong, sq0, nq0), q0);
        st_lines(s, 3, out_p0);
        st_lines(s, 4, out_q0);
    }
}

/// Transpose 16 rows of 8 bytes (low half of each vector; high halves are
/// ignored) into 8 vectors of 16 lanes: result `k` holds byte `k` of rows 0..16.
#[inline(always)]
unsafe fn transpose16x8(r: [__m128i; 16]) -> [__m128i; 8] {
    let u: [__m128i; 8] = core::array::from_fn(|j| _mm_unpacklo_epi8(r[2 * j], r[2 * j + 1]));
    // 16-bit interleave: columns 0..4 (a) and 4..8 (b) of four rows
    let a: [__m128i; 4] = core::array::from_fn(|j| _mm_unpacklo_epi16(u[2 * j], u[2 * j + 1]));
    let b: [__m128i; 4] = core::array::from_fn(|j| _mm_unpackhi_epi16(u[2 * j], u[2 * j + 1]));
    // 32-bit interleave: eight rows of two columns (lo: 0/1, hi: 2/3)
    let (a0l, a0h) = (
        _mm_unpacklo_epi32(a[0], a[1]),
        _mm_unpackhi_epi32(a[0], a[1]),
    );
    let (a1l, a1h) = (
        _mm_unpacklo_epi32(a[2], a[3]),
        _mm_unpackhi_epi32(a[2], a[3]),
    );
    let (b0l, b0h) = (
        _mm_unpacklo_epi32(b[0], b[1]),
        _mm_unpackhi_epi32(b[0], b[1]),
    );
    let (b1l, b1h) = (
        _mm_unpacklo_epi32(b[2], b[3]),
        _mm_unpackhi_epi32(b[2], b[3]),
    );
    [
        _mm_unpacklo_epi64(a0l, a1l),
        _mm_unpackhi_epi64(a0l, a1l),
        _mm_unpacklo_epi64(a0h, a1h),
        _mm_unpackhi_epi64(a0h, a1h),
        _mm_unpacklo_epi64(b0l, b1l),
        _mm_unpackhi_epi64(b0l, b1l),
        _mm_unpacklo_epi64(b0h, b1h),
        _mm_unpackhi_epi64(b0h, b1h),
    ]
}

/// Inverse of [`transpose16x8`]: 8 vectors of 16 lanes into 8 vectors where
/// vector `j` holds row `2j` in its low half and row `2j + 1` in its high half.
#[inline(always)]
unsafe fn transpose8x16(c: [__m128i; 8]) -> [__m128i; 8] {
    // Byte pairs (c[2j][i], c[2j+1][i]): lo for rows 0..8, hi for rows 8..16
    let (p0l, p0h) = (_mm_unpacklo_epi8(c[0], c[1]), _mm_unpackhi_epi8(c[0], c[1]));
    let (p1l, p1h) = (_mm_unpacklo_epi8(c[2], c[3]), _mm_unpackhi_epi8(c[2], c[3]));
    let (p2l, p2h) = (_mm_unpacklo_epi8(c[4], c[5]), _mm_unpackhi_epi8(c[4], c[5]));
    let (p3l, p3h) = (_mm_unpacklo_epi8(c[6], c[7]), _mm_unpackhi_epi8(c[6], c[7]));
    // Four columns of rows 0..4, 4..8, 8..12, 12..16
    let q0 = _mm_unpacklo_epi16(p0l, p1l);
    let q1 = _mm_unpackhi_epi16(p0l, p1l);
    let q2 = _mm_unpacklo_epi16(p0h, p1h);
    let q3 = _mm_unpackhi_epi16(p0h, p1h);
    let q4 = _mm_unpacklo_epi16(p2l, p3l);
    let q5 = _mm_unpackhi_epi16(p2l, p3l);
    let q6 = _mm_unpacklo_epi16(p2h, p3h);
    let q7 = _mm_unpackhi_epi16(p2h, p3h);
    [
        _mm_unpacklo_epi32(q0, q4),
        _mm_unpackhi_epi32(q0, q4),
        _mm_unpacklo_epi32(q1, q5),
        _mm_unpackhi_epi32(q1, q5),
        _mm_unpacklo_epi32(q2, q6),
        _mm_unpackhi_epi32(q2, q6),
        _mm_unpacklo_epi32(q3, q7),
        _mm_unpackhi_epi32(q3, q7),
    ]
}

/// See `scalar::load_edge_lines_v`: 16 rows of 8 bytes, transposed.
#[inline(never)]
pub fn load_edge_lines_v(plane: &[u8], base: usize, stride: usize) -> [[u8; 16]; 8] {
    assert!(base + 15 * stride + 8 <= plane.len());
    let mut s = [[0u8; 16]; 8];
    // SAFETY: SSE2 is baseline; the assert covers the 8 bytes read from each
    // of the 16 rows; stores are 16 bytes into the rows of `s`.
    unsafe {
        let p = plane.as_ptr().add(base);
        let r: [__m128i; 16] =
            core::array::from_fn(|i| _mm_loadl_epi64(p.add(i * stride) as *const __m128i));
        let t = transpose16x8(r);
        for k in 0..8 {
            _mm_storeu_si128(s[k].as_mut_ptr() as *mut __m128i, t[k]);
        }
    }
    s
}

/// See `scalar::store_edge_lines_v`.
#[inline(never)]
pub fn store_edge_lines_v(plane: &mut [u8], base: usize, stride: usize, s: &[[u8; 16]; 8]) {
    assert!(base + 15 * stride + 8 <= plane.len());
    // SAFETY: SSE2 is baseline; loads are 16 bytes from the rows of `s`; the
    // assert covers the 8 bytes written to each of the 16 rows.
    unsafe {
        let c: [__m128i; 8] =
            core::array::from_fn(|k| _mm_loadu_si128(s[k].as_ptr() as *const __m128i));
        let t = transpose8x16(c);
        let p = plane.as_mut_ptr().add(base);
        for j in 0..8 {
            _mm_storel_epi64(p.add(2 * j * stride) as *mut __m128i, t[j]);
            _mm_storel_epi64(
                p.add((2 * j + 1) * stride) as *mut __m128i,
                _mm_unpackhi_epi64(t[j], t[j]),
            );
        }
    }
}

/// See `scalar::load_edge_lines_v8`: 8 rows of 8 bytes, transposed (lanes
/// 8..16 are zero).
#[inline(never)]
pub fn load_edge_lines_v8(plane: &[u8], base: usize, stride: usize) -> [[u8; 16]; 8] {
    assert!(base + 7 * stride + 8 <= plane.len());
    let mut s = [[0u8; 16]; 8];
    // SAFETY: as in `load_edge_lines_v`, for 8 rows.
    unsafe {
        let p = plane.as_ptr().add(base);
        let r: [__m128i; 16] = core::array::from_fn(|i| {
            if i < 8 {
                _mm_loadl_epi64(p.add(i * stride) as *const __m128i)
            } else {
                _mm_setzero_si128()
            }
        });
        let t = transpose16x8(r);
        for k in 0..8 {
            _mm_storeu_si128(s[k].as_mut_ptr() as *mut __m128i, t[k]);
        }
    }
    s
}

/// See `scalar::store_edge_lines_v8`.
#[inline(never)]
pub fn store_edge_lines_v8(plane: &mut [u8], base: usize, stride: usize, s: &[[u8; 16]; 8]) {
    assert!(base + 7 * stride + 8 <= plane.len());
    // SAFETY: as in `store_edge_lines_v`, for the 8 rows of lanes 0..8.
    unsafe {
        let c: [__m128i; 8] =
            core::array::from_fn(|k| _mm_loadu_si128(s[k].as_ptr() as *const __m128i));
        let t = transpose8x16(c);
        let p = plane.as_mut_ptr().add(base);
        for j in 0..4 {
            _mm_storel_epi64(p.add(2 * j * stride) as *mut __m128i, t[j]);
            _mm_storel_epi64(
                p.add((2 * j + 1) * stride) as *mut __m128i,
                _mm_unpackhi_epi64(t[j], t[j]),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    /// Deterministic xorshift PRNG for differential tests.
    struct Rng(u64);
    impl Rng {
        fn next_u32(&mut self) -> u32 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x as u32
        }
        fn byte(&mut self) -> u8 {
            (self.next_u32() >> 24) as u8
        }
        /// Biased towards 0 and 255 to exercise saturation paths.
        fn byte_biased(&mut self) -> u8 {
            match self.next_u32() % 4 {
                0 => 0,
                1 => 255,
                _ => self.byte(),
            }
        }
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| self.byte_biased()).collect()
        }
    }

    /// Serialize tests that toggle the global force-scalar switch.
    static PATH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn with_both_paths<T>(f: impl Fn() -> T) -> (T, T) {
        let _guard = PATH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_force_scalar(true);
        let scalar = f();
        set_force_scalar(false);
        let simd = f();
        (scalar, simd)
    }

    fn cmp(name: &str, w: usize, a: &[u8], b: &[u8]) {
        assert_eq!(a.len(), b.len(), "{name} length mismatch at w={w}");
        for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
            assert_eq!(x, y, "{name} mismatch at w={w} index {i}: {x} != {y}");
        }
    }

    fn rows6(bufs: &[Vec<u8>]) -> [&[u8]; 6] {
        [&bufs[0], &bufs[1], &bufs[2], &bufs[3], &bufs[4], &bufs[5]]
    }

    #[test]
    fn differential_row_half_pel_h() {
        let mut rng = Rng(0x5eed_1234);
        for w in 1..=33usize {
            let src = rng.bytes(w + 5);
            let (a, b) = with_both_paths(|| {
                let mut out = vec![0u8; w];
                row_half_pel_h(&src, &mut out, w);
                out
            });
            cmp("row_half_pel_h", w, &a, &b);
        }
    }

    #[test]
    fn differential_row_half_pel_v() {
        let mut rng = Rng(0x5eed_5678);
        for w in 1..=33usize {
            let bufs: Vec<Vec<u8>> = (0..6).map(|_| rng.bytes(w)).collect();
            let rows = rows6(&bufs);
            let (a, b) = with_both_paths(|| {
                let mut out = vec![0u8; w];
                row_half_pel_v(rows, &mut out, w);
                out
            });
            cmp("row_half_pel_v", w, &a, &b);
        }
    }

    #[test]
    fn differential_row_half_pel_hv() {
        let mut rng = Rng(0x5eed_9abc);
        for w in 1..=33usize {
            let bufs: Vec<Vec<u8>> = (0..6).map(|_| rng.bytes(w + 5)).collect();
            let rows = rows6(&bufs);
            let (a, b) = with_both_paths(|| {
                let mut out = vec![0u8; w];
                row_half_pel_hv(rows, &mut out, w);
                out
            });
            cmp("row_half_pel_hv", w, &a, &b);
        }
    }

    #[test]
    fn differential_qpel_avg_kernels() {
        let mut rng = Rng(0x5eed_def0);
        for w in 1..=33usize {
            let int_row = rng.bytes(w);
            let src_h = rng.bytes(w + 5);
            let rv: Vec<Vec<u8>> = (0..6).map(|_| rng.bytes(w)).collect();
            let rhv: Vec<Vec<u8>> = (0..6).map(|_| rng.bytes(w + 5)).collect();
            let rows_v = rows6(&rv);
            let rows_hv = rows6(&rhv);

            let run = |name: &str, f: &dyn Fn(&mut [u8])| {
                let (a, b) = with_both_paths(|| {
                    let mut out = vec![0u8; w];
                    f(&mut out);
                    out
                });
                cmp(name, w, &a, &b);
            };
            run("row_avg_int_h", &|o| row_avg_int_h(&int_row, &src_h, o, w));
            run("row_avg_h_int", &|o| row_avg_h_int(&src_h, &int_row, o, w));
            run("row_avg_int_v", &|o| row_avg_int_v(&int_row, rows_v, o, w));
            run("row_avg_h_v", &|o| row_avg_h_v(&src_h, rows_v, o, w));
            run("row_avg_h_hv", &|o| row_avg_h_hv(&src_h, rows_hv, o, w));
            run("row_avg_v_hv", &|o| row_avg_v_hv(rows_v, rows_hv, o, w));
        }
    }

    #[test]
    fn differential_chroma_bilinear_block() {
        let mut rng = Rng(0x5eed_1111);
        for frac_x in 0..8i32 {
            for frac_y in 0..8i32 {
                if frac_x == 0 && frac_y == 0 {
                    continue;
                }
                let c00 = ((8 - frac_x) * (8 - frac_y)) as u8;
                let c01 = (frac_x * (8 - frac_y)) as u8;
                let c10 = ((8 - frac_x) * frac_y) as u8;
                let c11 = (frac_x * frac_y) as u8;
                let (bw, bh, w) = (8usize, 8usize, 64usize);
                let plane: Vec<u8> = (0..(bh + 2) * w).map(|_| rng.byte()).collect();
                let top_off = w + 3; // deliberately not row-aligned
                let (a, b) = with_both_paths(|| {
                    let mut out = vec![0u8; bw * bh];
                    chroma_bilinear_block(&plane, top_off, w, bw, bh, &mut out, c00, c01, c10, c11);
                    out
                });
                cmp(
                    "chroma_bilinear_block",
                    frac_x as usize * 8 + frac_y as usize,
                    &a,
                    &b,
                );
            }
        }
    }

    #[test]
    fn differential_bi_pred_avg() {
        let mut rng = Rng(0x5eed_2222);
        for n in [1usize, 2, 7, 15, 16, 17, 31, 32, 33, 255, 256] {
            let a = rng.bytes(n);
            let b = rng.bytes(n);
            let (x, y) = with_both_paths(|| {
                let mut out = vec![0u8; n];
                bi_pred_avg(&a, &b, &mut out);
                out
            });
            cmp("bi_pred_avg", n, &x, &y);
        }
    }

    /// Weighted bi-prediction kernels against `scalar` on random data: lengths around the 16-byte block,
    /// weights in and beyond the i16 range, denominators 0..=9 (beyond 7 falls back), offsets, extremes.
    /// Rounds: env `WEIGHTED_ITERS` (default 100 000).
    #[test]
    fn differential_weighted_bi() {
        let iters: u32 = std::env::var("WEIGHTED_ITERS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(100_000);
        let mut rng = Rng(0x5eed_3e1d);
        for round in 0..iters {
            let n =
                [1usize, 4, 15, 16, 17, 31, 32, 48, 64, 100, 256][(rng.next_u32() % 11) as usize];
            let a = rng.bytes(n);
            let b = rng.bytes(n);
            let w = |rng: &mut Rng| -> i32 {
                match rng.next_u32() % 8 {
                    0 => (rng.next_u32() % 256) as i32 - 128,
                    1 => (rng.next_u32() % 65536) as i32 - 32768,
                    2 => (rng.next_u32() % 400) as i32 - 200,
                    3 => 32767 - (rng.next_u32() % 3) as i32,
                    4 => -32768 + (rng.next_u32() % 3) as i32,
                    5 => 32768 + (rng.next_u32() % 100) as i32,
                    _ => (rng.next_u32() % 160) as i32 - 64,
                }
            };
            let (w0, w1) = (w(&mut rng), w(&mut rng));
            let (o0, o1) = (
                (rng.next_u32() % 256) as i32 - 128,
                (rng.next_u32() % 256) as i32 - 128,
            );
            let denom = rng.next_u32() % 10;
            let mut x = vec![0xa5u8; n + 3];
            let mut y = vec![0xa5u8; n + 3];
            weighted_bi(&a, &b, &mut x[..n], denom, w0, o0, w1, o1);
            scalar::weighted_bi(&a, &b, &mut y[..n], denom, w0, o0, w1, o1);
            assert_eq!(
                x, y,
                "weighted_bi round {round} n={n} w=({w0},{w1}) o=({o0},{o1}) denom={denom}"
            );
            weighted_bi_implicit(&a, &b, &mut x[..n], w0, w1);
            scalar::weighted_bi_implicit(&a, &b, &mut y[..n], w0, w1);
            assert_eq!(
                x, y,
                "weighted_bi_implicit round {round} n={n} w=({w0},{w1})"
            );
        }
    }

    /// Deblocking kernels against the scalar reference on random lines and
    /// parameters: smooth data (so the filters fire), pure noise, extremes.
    #[test]
    fn differential_deblock_lines() {
        let mut rng = Rng(0x5eed_deb1);
        let iters: u32 = std::env::var("DEBLOCK_ITERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(200_000);
        for it in 0..iters {
            let mut s = [[0u8; 16]; 8];
            let mode = rng.next_u32() % 4;
            for i in 0..16 {
                let base = rng.byte_biased() as i32;
                let spread = [2, 6, 24, 255][(rng.next_u32() % 4) as usize];
                let step = (rng.next_u32() % 9) as i32 - 4;
                for (k, row) in s.iter_mut().enumerate() {
                    let jitter = (rng.next_u32() % (spread as u32 + 1)) as i32 - spread / 2;
                    let v = match mode {
                        0 => rng.byte_biased() as i32,
                        1 => base + jitter,
                        2 => base + if k >= 4 { step * 3 } else { 0 } + jitter,
                        _ => base + (k as i32) * step + jitter,
                    };
                    row[i] = v.clamp(0, 255) as u8;
                }
            }
            let tcmax = [26u32, 26, 128, 26][(rng.next_u32() % 4) as usize];
            let bs: [i8; 16] = core::array::from_fn(|_| match rng.next_u32() % 12 {
                0 => 0,
                1 => 4,
                2 if it % 7 == 0 => (rng.next_u32() % 256) as u8 as i8,
                _ => (rng.next_u32() % 5) as i8,
            });
            let neg = it % 11 == 0 && (bs[3] == 0 || bs[3] == 4);
            let tc0: [i8; 16] = core::array::from_fn(|i| {
                if neg && i == 3 {
                    -1 - (rng.next_u32() % 100) as i8
                } else if bs[i] > 0 && bs[i] < 4 {
                    (rng.next_u32() % tcmax) as i8
                } else if it % 5 == 0 {
                    (rng.next_u32() % 26) as i8
                } else {
                    0
                }
            });
            let alpha = match rng.next_u32() % 6 {
                0 => (rng.next_u32() % 300) as i32,
                1 => 255,
                2 => 0,
                _ => (rng.next_u32() % 80) as i32,
            };
            let beta = match rng.next_u32() % 6 {
                0 => (rng.next_u32() % 300) as i32,
                1 => 255,
                2 => 0,
                _ => (rng.next_u32() % 19) as i32,
            };
            let (mut a, mut b) = (s, s);
            deblock_luma_lines(&mut a, &bs, &tc0, alpha, beta);
            scalar::deblock_luma_lines(&mut b, &bs, &tc0, alpha, beta);
            assert_eq!(
                a, b,
                "luma it={it} bs={bs:?} tc0={tc0:?} alpha={alpha} beta={beta}"
            );
            let (mut a, mut b) = (s, s);
            deblock_chroma_lines(&mut a, &bs, &tc0, alpha, beta);
            scalar::deblock_chroma_lines(&mut b, &bs, &tc0, alpha, beta);
            assert_eq!(
                a, b,
                "chroma it={it} bs={bs:?} tc0={tc0:?} alpha={alpha} beta={beta}"
            );
        }
    }

    #[test]
    fn differential_edge_transposes() {
        let mut rng = Rng(0x5eed_7a45);
        for it in 0..20_000usize {
            let stride = 8 + (rng.next_u32() % 40) as usize;
            let base = (rng.next_u32() % 5) as usize;
            let plane = rng.bytes(base + 15 * stride + 8 + (it % 3));
            assert_eq!(
                load_edge_lines_v(&plane, base, stride),
                scalar::load_edge_lines_v::<u8>(&plane, base, stride)
            );
            assert_eq!(
                load_edge_lines_v8(&plane, base, stride),
                scalar::load_edge_lines_v8::<u8>(&plane, base, stride)
            );
            let s: [[u8; 16]; 8] = core::array::from_fn(|_| {
                let v = rng.bytes(16);
                core::array::from_fn(|i| v[i])
            });
            let (mut a, mut b) = (plane.clone(), plane.clone());
            store_edge_lines_v(&mut a, base, stride, &s);
            scalar::store_edge_lines_v::<u8>(&mut b, base, stride, &s);
            assert_eq!(a, b);
            let (mut a, mut b) = (plane.clone(), plane.clone());
            store_edge_lines_v8(&mut a, base, stride, &s);
            scalar::store_edge_lines_v8::<u8>(&mut b, base, stride, &s);
            assert_eq!(a, b);
        }
    }

    #[test]
    fn saturation_extremes() {
        fn mk6(row: &[u8]) -> [&[u8]; 6] {
            [row, row, row, row, row, row]
        }
        for w in [4usize, 8, 16] {
            let zeros_h = vec![0u8; w + 5];
            let maxs_h = vec![255u8; w + 5];
            let zeros_r = vec![0u8; w];
            let maxs_r = vec![255u8; w];
            for src in [&zeros_h, &maxs_h] {
                let (a, b) = with_both_paths(|| {
                    let mut out = vec![0u8; w];
                    row_half_pel_h(src, &mut out, w);
                    out
                });
                cmp("h extreme", w, &a, &b);
            }
            for rows in [mk6(&zeros_r), mk6(&maxs_r)] {
                let (a, b) = with_both_paths(|| {
                    let mut out = vec![0u8; w];
                    row_half_pel_v(rows, &mut out, w);
                    out
                });
                cmp("v extreme", w, &a, &b);
            }
            for rows in [mk6(&zeros_h), mk6(&maxs_h)] {
                let (a, b) = with_both_paths(|| {
                    let mut out = vec![0u8; w];
                    row_half_pel_hv(rows, &mut out, w);
                    out
                });
                cmp("hv extreme", w, &a, &b);
            }
        }
    }
}
