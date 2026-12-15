//! WebAssembly simd128 kernels (`core::arch::wasm32`).
//!
//! Selected only for `wasm32` builds with `-C target-feature=+simd128`; all
//! other wasm32 builds keep the scalar reference. Every kernel is bit-exact
//! with `scalar.rs` (checked on random input by `simd::wasm_selftest`, and by
//! the conformance vectors). The design follows `x86.rs` (SSE2 baseline) and
//! `neon.rs`:
//! - the 6-tap half-pel FIR accumulates in i16 (|acc| <= 42 * 255 = 10 710),
//! - the diagonal filter stages its horizontal pass in i16 and finishes the
//!   vertical pass in i32 lanes with `i32x4.dot_i16x8` (the `pmaddwd` of
//!   SSE2),
//! - quarter-pel averaging saturates each half-pel result to u8 *before*
//!   `i8x16.avgr_u` ((a + b + 1) >> 1),
//! - chroma bilinear weights sum to 64, so `(sum + 32) >> 6` needs no clamp
//!   and the i16 lanes do not overflow (<= 16 320),
//! - the deblocking filters process all 16 lines of an edge in one vector,
//!   as the NEON kernels do (per-line decisions are lane masks).
//!
//! Loads are sized so that SIMD chunks never read past the slice lengths the
//! callers guarantee (`w + 5` bytes for horizontal-filter sources, `w` for
//! vertical row sets, `w + 1` per chroma row); chunk widths are 16, 8 and 4,
//! the remainder runs the scalar reference.

#![allow(unused_unsafe)]

use core::arch::wasm32::*;

use crate::inter_pred::{avg, clip_u8, fir6};

use super::scalar::{self, hv_sample, v_sample};

// ---------------------------------------------------------------------------
// Loads and stores
// ---------------------------------------------------------------------------

#[inline(always)]
unsafe fn ld16(p: *const u8) -> v128 {
    v128_load(p as *const v128)
}
#[inline(always)]
unsafe fn ld8(p: *const u8) -> v128 {
    v128_load64_zero(p as *const u64)
}
#[inline(always)]
unsafe fn ld4(p: *const u8) -> v128 {
    v128_load32_zero(p as *const u32)
}
#[inline(always)]
unsafe fn st16(p: *mut u8, v: v128) {
    v128_store(p as *mut v128, v)
}
#[inline(always)]
unsafe fn st8(p: *mut u8, v: v128) {
    v128_store64_lane::<0>(v, p as *mut u64)
}
#[inline(always)]
unsafe fn st4(p: *mut u8, v: v128) {
    v128_store32_lane::<0>(v, p as *mut u32)
}

/// Load `N` (8 or 4) bytes, zero-extended to the low lanes.
#[inline(always)]
unsafe fn ldn<const N: usize>(p: *const u8) -> v128 {
    if N == 8 {
        ld8(p)
    } else {
        ld4(p)
    }
}
#[inline(always)]
fn widen_lo(x: v128) -> v128 {
    u16x8_extend_low_u8x16(x)
}
#[inline(always)]
fn widen_hi(x: v128) -> v128 {
    u16x8_extend_high_u8x16(x)
}

// ---------------------------------------------------------------------------
// Shared building blocks of the luma interpolation
// ---------------------------------------------------------------------------

/// `s0 - 5*s1 + 20*s2 + 20*s3 - 5*s4 + s5` in i16 lanes, no rounding.
#[inline(always)]
fn fir6_acc(w: [v128; 6]) -> v128 {
    let t05 = i16x8_add(w[0], w[5]);
    let t14 = i16x8_add(w[1], w[4]);
    let t23 = i16x8_add(w[2], w[3]);
    i16x8_add(
        t05,
        i16x8_sub(
            i16x8_mul(t23, i16x8_splat(20)),
            i16x8_mul(t14, i16x8_splat(5)),
        ),
    )
}

/// `(acc + 16) >> 5`, saturated to u8; result in the low 8 bytes.
#[inline(always)]
fn round_pack5(acc: v128) -> v128 {
    let r = i16x8_shr(i16x8_add(acc, i16x8_splat(16)), 5);
    u8x16_narrow_i16x8(r, r)
}

/// Same for two accumulators (low and high half of a 16-wide chunk).
#[inline(always)]
fn round_pack5_x2(lo: v128, hi: v128) -> v128 {
    u8x16_narrow_i16x8(
        i16x8_shr(i16x8_add(lo, i16x8_splat(16)), 5),
        i16x8_shr(i16x8_add(hi, i16x8_splat(16)), 5),
    )
}

/// Horizontal FIR accumulator of `N` (8 or 4) pixels from `src[i..]`.
/// Caller guarantees `i + N + 5 <= src.len()`.
#[inline(always)]
unsafe fn fir_h<const N: usize>(src: *const u8, i: usize) -> v128 {
    let p = src.add(i);
    fir6_acc([
        widen_lo(ldn::<N>(p)),
        widen_lo(ldn::<N>(p.add(1))),
        widen_lo(ldn::<N>(p.add(2))),
        widen_lo(ldn::<N>(p.add(3))),
        widen_lo(ldn::<N>(p.add(4))),
        widen_lo(ldn::<N>(p.add(5))),
    ])
}

/// Vertical FIR accumulator of `N` (8 or 4) pixels at column `i`.
#[inline(always)]
unsafe fn fir_v<const N: usize>(rows: &[*const u8; 6], i: usize) -> v128 {
    fir6_acc([
        widen_lo(ldn::<N>(rows[0].add(i))),
        widen_lo(ldn::<N>(rows[1].add(i))),
        widen_lo(ldn::<N>(rows[2].add(i))),
        widen_lo(ldn::<N>(rows[3].add(i))),
        widen_lo(ldn::<N>(rows[4].add(i))),
        widen_lo(ldn::<N>(rows[5].add(i))),
    ])
}

/// 16-wide horizontal FIR: (low accumulators, high accumulators).
#[inline(always)]
unsafe fn fir_h16(src: *const u8, i: usize) -> (v128, v128) {
    let p = src.add(i);
    let l = [
        ld16(p),
        ld16(p.add(1)),
        ld16(p.add(2)),
        ld16(p.add(3)),
        ld16(p.add(4)),
        ld16(p.add(5)),
    ];
    (fir6_acc(l.map(widen_lo)), fir6_acc(l.map(widen_hi)))
}

#[inline(always)]
unsafe fn fir_v16(rows: &[*const u8; 6], i: usize) -> (v128, v128) {
    let l = rows.map(|r| ld16(r.add(i)));
    (fir6_acc(l.map(widen_lo)), fir6_acc(l.map(widen_hi)))
}

#[inline(always)]
fn row_ptrs(rows: &[&[u8]; 6]) -> [*const u8; 6] {
    [
        rows[0].as_ptr(),
        rows[1].as_ptr(),
        rows[2].as_ptr(),
        rows[3].as_ptr(),
        rows[4].as_ptr(),
        rows[5].as_ptr(),
    ]
}

/// Horizontal pass (unrounded i16) of the six rows for the hv filter.
#[inline(always)]
unsafe fn hv_stage1<const N: usize>(rows: &[*const u8; 6], i: usize) -> [v128; 6] {
    [
        fir_h::<N>(rows[0], i),
        fir_h::<N>(rows[1], i),
        fir_h::<N>(rows[2], i),
        fir_h::<N>(rows[3], i),
        fir_h::<N>(rows[4], i),
        fir_h::<N>(rows[5], i),
    ]
}

/// Vertical pass of the hv filter over six staged i16x8 rows:
/// `(v + 512) >> 10` saturated to u8, result in the low 8 bytes.
#[inline(always)]
fn hv_vertical(h: &[v128; 6]) -> v128 {
    // dot-product weights as i16 pairs: [1, -5], [20, 20], [-5, 1]
    let w01 = i32x4_splat(1 | (-5i32 << 16));
    let w23 = i32x4_splat(20 | (20i32 << 16));
    let w45 = i32x4_splat((-5i32 & 0xFFFF) | (1i32 << 16));
    let lo = |a: v128, b: v128| i16x8_shuffle::<0, 8, 1, 9, 2, 10, 3, 11>(a, b);
    let hi = |a: v128, b: v128| i16x8_shuffle::<4, 12, 5, 13, 6, 14, 7, 15>(a, b);
    let s_lo = i32x4_add(
        i32x4_add(
            i32x4_dot_i16x8(lo(h[0], h[1]), w01),
            i32x4_dot_i16x8(lo(h[2], h[3]), w23),
        ),
        i32x4_dot_i16x8(lo(h[4], h[5]), w45),
    );
    let s_hi = i32x4_add(
        i32x4_add(
            i32x4_dot_i16x8(hi(h[0], h[1]), w01),
            i32x4_dot_i16x8(hi(h[2], h[3]), w23),
        ),
        i32x4_dot_i16x8(hi(h[4], h[5]), w45),
    );
    let r512 = i32x4_splat(512);
    let a = i32x4_shr(i32x4_add(s_lo, r512), 10);
    let b = i32x4_shr(i32x4_add(s_hi, r512), 10);
    let w = i16x8_narrow_i32x4(a, b);
    u8x16_narrow_i16x8(w, w)
}

// ---------------------------------------------------------------------------
// Luma kernels
// ---------------------------------------------------------------------------

/// Horizontal half-pel FIR for a row of `w` pixels; `src` has `w + 5` bytes.
#[inline(never)]
pub fn row_half_pel_h(src: &[u8], out: &mut [u8], w: usize) {
    assert!(src.len() >= w + 5 && out.len() >= w);
    let (s, o) = (src.as_ptr(), out.as_mut_ptr());
    let mut i = 0;
    // SAFETY: src has w + 5 bytes and out has w bytes; every chunk below
    // stays within i + chunk + 5 <= w + 5.
    unsafe {
        while i + 16 <= w {
            let (lo, hi) = fir_h16(s, i);
            st16(o.add(i), round_pack5_x2(lo, hi));
            i += 16;
        }
        if i + 8 <= w {
            st8(o.add(i), round_pack5(fir_h::<8>(s, i)));
            i += 8;
        }
        if i + 4 <= w {
            st4(o.add(i), round_pack5(fir_h::<4>(s, i)));
            i += 4;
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
    assert!(rows.iter().all(|r| r.len() >= w) && out.len() >= w);
    let (r, o) = (row_ptrs(&rows), out.as_mut_ptr());
    let mut i = 0;
    // SAFETY: every row has w bytes and out has w bytes.
    unsafe {
        while i + 16 <= w {
            let (lo, hi) = fir_v16(&r, i);
            st16(o.add(i), round_pack5_x2(lo, hi));
            i += 16;
        }
        if i + 8 <= w {
            st8(o.add(i), round_pack5(fir_v::<8>(&r, i)));
            i += 8;
        }
        if i + 4 <= w {
            st4(o.add(i), round_pack5(fir_v::<4>(&r, i)));
            i += 4;
        }
    }
    while i < w {
        out[i] = v_sample(&rows, i);
        i += 1;
    }
}

/// Diagonal half-pel FIR for a row of `w` pixels; each of `rows` has `w + 5`
/// bytes.
#[inline(never)]
pub fn row_half_pel_hv(rows: [&[u8]; 6], out: &mut [u8], w: usize) {
    assert!(rows.iter().all(|r| r.len() >= w + 5) && out.len() >= w);
    let (r, o) = (row_ptrs(&rows), out.as_mut_ptr());
    let mut i = 0;
    // SAFETY: every row has w + 5 bytes and out has w bytes.
    unsafe {
        while i + 8 <= w {
            st8(o.add(i), hv_vertical(&hv_stage1::<8>(&r, i)));
            i += 8;
        }
        if i + 4 <= w {
            st4(o.add(i), hv_vertical(&hv_stage1::<4>(&r, i)));
            i += 4;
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
    assert!(int_row.len() >= w && src_h.len() >= w + 5 && out.len() >= w);
    let (a, s, o) = (int_row.as_ptr(), src_h.as_ptr(), out.as_mut_ptr());
    let mut i = 0;
    // SAFETY: int_row has w bytes, src_h has w + 5 bytes, out has w bytes.
    unsafe {
        while i + 16 <= w {
            let (lo, hi) = fir_h16(s, i);
            st16(o.add(i), u8x16_avgr(ld16(a.add(i)), round_pack5_x2(lo, hi)));
            i += 16;
        }
        if i + 8 <= w {
            st8(
                o.add(i),
                u8x16_avgr(ld8(a.add(i)), round_pack5(fir_h::<8>(s, i))),
            );
            i += 8;
        }
        if i + 4 <= w {
            st4(
                o.add(i),
                u8x16_avgr(ld4(a.add(i)), round_pack5(fir_h::<4>(s, i))),
            );
            i += 4;
        }
    }
    while i < w {
        let hp = clip_u8((fir6(src_h, i) + 16) >> 5);
        out[i] = avg(int_row[i], hp);
        i += 1;
    }
}

/// Quarter-pel `avg(h_half_pel, integer_row)` (arm (3,0)); avg is symmetric.
#[inline(never)]
pub fn row_avg_h_int(src_h: &[u8], int_row: &[u8], out: &mut [u8], w: usize) {
    row_avg_int_h(int_row, src_h, out, w);
}

/// Quarter-pel `avg(integer_row, v_half_pel)` (arms (0,1) and (0,3)).
#[inline(never)]
pub fn row_avg_int_v(int_row: &[u8], rows: [&[u8]; 6], out: &mut [u8], w: usize) {
    assert!(int_row.len() >= w && rows.iter().all(|r| r.len() >= w) && out.len() >= w);
    let (a, r, o) = (int_row.as_ptr(), row_ptrs(&rows), out.as_mut_ptr());
    let mut i = 0;
    // SAFETY: int_row and every row have w bytes, out has w bytes.
    unsafe {
        while i + 16 <= w {
            let (lo, hi) = fir_v16(&r, i);
            st16(o.add(i), u8x16_avgr(ld16(a.add(i)), round_pack5_x2(lo, hi)));
            i += 16;
        }
        if i + 8 <= w {
            st8(
                o.add(i),
                u8x16_avgr(ld8(a.add(i)), round_pack5(fir_v::<8>(&r, i))),
            );
            i += 8;
        }
        if i + 4 <= w {
            st4(
                o.add(i),
                u8x16_avgr(ld4(a.add(i)), round_pack5(fir_v::<4>(&r, i))),
            );
            i += 4;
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
    assert!(src_h.len() >= w + 5 && rows_v.iter().all(|r| r.len() >= w) && out.len() >= w);
    let (s, r, o) = (src_h.as_ptr(), row_ptrs(&rows_v), out.as_mut_ptr());
    let mut i = 0;
    // SAFETY: src_h has w + 5 bytes, every row has w bytes, out has w bytes.
    unsafe {
        while i + 16 <= w {
            let (hl, hh) = fir_h16(s, i);
            let (vl, vh) = fir_v16(&r, i);
            st16(
                o.add(i),
                u8x16_avgr(round_pack5_x2(hl, hh), round_pack5_x2(vl, vh)),
            );
            i += 16;
        }
        if i + 8 <= w {
            let hp = round_pack5(fir_h::<8>(s, i));
            let vp = round_pack5(fir_v::<8>(&r, i));
            st8(o.add(i), u8x16_avgr(hp, vp));
            i += 8;
        }
        if i + 4 <= w {
            let hp = round_pack5(fir_h::<4>(s, i));
            let vp = round_pack5(fir_v::<4>(&r, i));
            st4(o.add(i), u8x16_avgr(hp, vp));
            i += 4;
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
    assert!(src_h.len() >= w + 5 && rows_hv.iter().all(|r| r.len() >= w + 5) && out.len() >= w);
    let (s, r, o) = (src_h.as_ptr(), row_ptrs(&rows_hv), out.as_mut_ptr());
    let mut i = 0;
    // SAFETY: src_h and every row have w + 5 bytes, out has w bytes.
    unsafe {
        while i + 8 <= w {
            let hp = round_pack5(fir_h::<8>(s, i));
            let hvp = hv_vertical(&hv_stage1::<8>(&r, i));
            st8(o.add(i), u8x16_avgr(hp, hvp));
            i += 8;
        }
        if i + 4 <= w {
            let hp = round_pack5(fir_h::<4>(s, i));
            let hvp = hv_vertical(&hv_stage1::<4>(&r, i));
            st4(o.add(i), u8x16_avgr(hp, hvp));
            i += 4;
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
    assert!(
        rows_v.iter().all(|r| r.len() >= w)
            && rows_hv.iter().all(|r| r.len() >= w + 5)
            && out.len() >= w
    );
    let (rv, rh, o) = (row_ptrs(&rows_v), row_ptrs(&rows_hv), out.as_mut_ptr());
    let mut i = 0;
    // SAFETY: rows_v have w bytes, rows_hv have w + 5 bytes, out has w bytes.
    unsafe {
        while i + 8 <= w {
            let vp = round_pack5(fir_v::<8>(&rv, i));
            let hvp = hv_vertical(&hv_stage1::<8>(&rh, i));
            st8(o.add(i), u8x16_avgr(vp, hvp));
            i += 8;
        }
        if i + 4 <= w {
            let vp = round_pack5(fir_v::<4>(&rv, i));
            let hvp = hv_vertical(&hv_stage1::<4>(&rh, i));
            st4(o.add(i), u8x16_avgr(vp, hvp));
            i += 4;
        }
    }
    while i < w {
        out[i] = avg(v_sample(&rows_v, i), hv_sample(&rows_hv, i));
        i += 1;
    }
}

// ---------------------------------------------------------------------------
// Chroma bilinear, bi-prediction average, weighted prediction
// ---------------------------------------------------------------------------

/// Chroma bilinear interpolation block (in-bounds path). Reads
/// `block_w + 1` bytes from each of `block_h + 1` rows starting at `top_off`
/// in `ref_plane` (row stride `ref_width`). The weights sum to 64.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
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
    // Everything a row reads and writes must lie inside the slices (the
    // scalar reference panics on a violation, so does this).
    assert!(output.len() >= block_w * block_h);
    assert!(block_h == 0 || ref_plane.len() >= top_off + block_h * ref_width + block_w + 1);
    // The weights are non-negative and sum to 64 for every caller, which
    // keeps the i16 lanes (<= 64 * 255) exact; anything else stays scalar.
    if c00 as u32 + c01 as u32 + c10 as u32 + c11 as u32 > 64 {
        return scalar::chroma_bilinear_block(
            ref_plane, top_off, ref_width, block_w, block_h, output, c00, c01, c10, c11,
        );
    }
    let (w00, w01) = (i16x8_splat(c00 as i16), i16x8_splat(c01 as i16));
    let (w10, w11) = (i16x8_splat(c10 as i16), i16x8_splat(c11 as i16));
    let r32 = i16x8_splat(32);
    #[inline(always)]
    unsafe fn pass<const N: usize>(tp: *const u8, bp: *const u8, w: [v128; 4], r32: v128) -> v128 {
        let acc = i16x8_add(
            i16x8_add(
                i16x8_mul(widen_lo(ldn::<N>(tp)), w[0]),
                i16x8_mul(widen_lo(ldn::<N>(tp.add(1))), w[1]),
            ),
            i16x8_add(
                i16x8_mul(widen_lo(ldn::<N>(bp)), w[2]),
                i16x8_mul(widen_lo(ldn::<N>(bp.add(1))), w[3]),
            ),
        );
        let r = u16x8_shr(i16x8_add(acc, r32), 6);
        u8x16_narrow_i16x8(r, r)
    }
    let wv = [w00, w01, w10, w11];
    for row in 0..block_h {
        // SAFETY: the asserts above cover block_w + 1 bytes of rows
        // `row` and `row + 1`, and block_w bytes of output row `row`.
        unsafe {
            let tp = ref_plane.as_ptr().add(top_off + row * ref_width);
            let bp = tp.add(ref_width);
            let op = output.as_mut_ptr().add(row * block_w);
            let mut i = 0;
            while i + 8 <= block_w {
                st8(op.add(i), pass::<8>(tp.add(i), bp.add(i), wv, r32));
                i += 8;
            }
            if i + 4 <= block_w {
                st4(op.add(i), pass::<4>(tp.add(i), bp.add(i), wv, r32));
                i += 4;
            }
            while i < block_w {
                let val = c00 as i32 * *tp.add(i) as i32
                    + c01 as i32 * *tp.add(i + 1) as i32
                    + c10 as i32 * *bp.add(i) as i32
                    + c11 as i32 * *bp.add(i + 1) as i32;
                *op.add(i) = ((val + 32) >> 6) as u8;
                i += 1;
            }
        }
    }
}

/// Bi-prediction averaging (spec 8.4.2.3.2): `out[k] = (a[k] + b[k] + 1) >> 1`.
pub fn bi_pred_avg(pred_l0: &[u8], pred_l1: &[u8], output: &mut [u8]) {
    let n = output.len().min(pred_l0.len()).min(pred_l1.len());
    let (a, b, o) = (pred_l0.as_ptr(), pred_l1.as_ptr(), output.as_mut_ptr());
    let mut i = 0;
    // SAFETY: all three slices have at least n bytes, every access is below n.
    unsafe {
        while i + 16 <= n {
            st16(o.add(i), u8x16_avgr(ld16(a.add(i)), ld16(b.add(i))));
            i += 16;
        }
        if i + 8 <= n {
            st8(o.add(i), u8x16_avgr(ld8(a.add(i)), ld8(b.add(i))));
            i += 8;
        }
        if i + 4 <= n {
            st4(o.add(i), u8x16_avgr(ld4(a.add(i)), ld4(b.add(i))));
            i += 4;
        }
    }
    while i < n {
        output[i] = avg(pred_l0[i], pred_l1[i]);
        i += 1;
    }
}

/// `(a * wa + b * wb + round) >> shift + offset`, saturated to u8, for 8
/// pixels (low 8 bytes of `a8`/`b8` zero-extended to u16 lanes). `wv` holds
/// the weights as i16 pairs, `[wa, wb]`, in every i32 lane.
#[inline(always)]
fn weigh8(a8: v128, b8: v128, wv: v128, round: v128, shift: u32, offset: v128) -> v128 {
    let lo = i16x8_shuffle::<0, 8, 1, 9, 2, 10, 3, 11>(a8, b8);
    let hi = i16x8_shuffle::<4, 12, 5, 13, 6, 14, 7, 15>(a8, b8);
    let l = i32x4_add(
        i32x4_shr(i32x4_add(i32x4_dot_i16x8(lo, wv), round), shift),
        offset,
    );
    let h = i32x4_add(
        i32x4_shr(i32x4_add(i32x4_dot_i16x8(hi, wv), round), shift),
        offset,
    );
    let w = i16x8_narrow_i32x4(l, h);
    u8x16_narrow_i16x8(w, w)
}

#[inline(always)]
fn fits_i16(v: i32) -> bool {
    v >= i16::MIN as i32 && v <= i16::MAX as i32
}

/// Shared body: `out[k] = clamp(((a[k]*wa + b[k]*wb + round) >> shift) + offset)`
/// for `k < n`; `BI = false` ignores `b` (explicit uni-directional weighting).
/// Every chunk is loaded completely before it is stored, so `out` may be the
/// same buffer as `a`.
///
/// # Safety
/// `a`, `b` (when `BI`) and `out` must be valid for `n` bytes.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn weigh_raw<const BI: bool>(
    a: *const u8,
    b: *const u8,
    out: *mut u8,
    n: usize,
    (wa, wb): (i32, i32),
    round: i32,
    shift: u32,
    offset: i32,
) {
    let wv = i32x4_splat((wa & 0xFFFF) | (wb << 16));
    let (rv, ov) = (i32x4_splat(round), i32x4_splat(offset));
    let zero = i8x16_splat(0);
    let mut i = 0;
    while i + 8 <= n {
        let bb = if BI { widen_lo(ld8(b.add(i))) } else { zero };
        st8(
            out.add(i),
            weigh8(widen_lo(ld8(a.add(i))), bb, wv, rv, shift, ov),
        );
        i += 8;
    }
    if i + 4 <= n {
        let bb = if BI { widen_lo(ld4(b.add(i))) } else { zero };
        st4(
            out.add(i),
            weigh8(widen_lo(ld4(a.add(i))), bb, wv, rv, shift, ov),
        );
        i += 4;
    }
    // Remainder (n % 4): the same arithmetic in scalar.
    while i < n {
        let bv = if BI { *b.add(i) as i32 } else { 0 };
        let v = ((*a.add(i) as i32 * wa + bv * wb + round) >> shift).wrapping_add(offset);
        *out.add(i) = v.clamp(0, 255) as u8;
        i += 1;
    }
}

/// Explicit weighted uni-directional prediction, in place (spec 8.4.2.3.1).
pub fn weighted_uni(pred: &mut [u8], log2_denom: u32, weight: i32, offset: i32) {
    if log2_denom > 7 || !fits_i16(weight) || !fits_i16(offset) {
        return scalar::weighted_uni(pred, log2_denom, weight, offset);
    }
    let round = if log2_denom == 0 {
        0
    } else {
        1i32 << (log2_denom - 1)
    };
    let (p, n) = (pred.as_mut_ptr(), pred.len());
    // SAFETY: `pred` is valid for `n` bytes; weigh_raw reads a chunk before
    // writing it.
    unsafe { weigh_raw::<false>(p, p, p, n, (weight, 0), round, log2_denom, offset) }
}

/// Explicit weighted bi-prediction (spec 8.4.2.3.2).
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
    let offset = (o0 + o1 + 1) >> 1;
    if log2_denom > 7 || !fits_i16(w0) || !fits_i16(w1) || !fits_i16(offset) {
        return scalar::weighted_bi(pred_l0, pred_l1, output, log2_denom, w0, o0, w1, o1);
    }
    let n = output.len().min(pred_l0.len()).min(pred_l1.len());
    // SAFETY: all three slices are valid for n bytes.
    unsafe {
        weigh_raw::<true>(
            pred_l0.as_ptr(),
            pred_l1.as_ptr(),
            output.as_mut_ptr(),
            n,
            (w0, w1),
            1 << log2_denom,
            log2_denom + 1,
            offset,
        )
    }
}

/// Implicit weighted bi-prediction (log2_denom 5).
pub fn weighted_bi_implicit(pred_l0: &[u8], pred_l1: &[u8], output: &mut [u8], w0: i32, w1: i32) {
    if !fits_i16(w0) || !fits_i16(w1) {
        return scalar::weighted_bi_implicit(pred_l0, pred_l1, output, w0, w1);
    }
    let n = output.len().min(pred_l0.len()).min(pred_l1.len());
    // SAFETY: all three slices are valid for n bytes.
    unsafe {
        weigh_raw::<true>(
            pred_l0.as_ptr(),
            pred_l1.as_ptr(),
            output.as_mut_ptr(),
            n,
            (w0, w1),
            1 << 5,
            6,
            0,
        )
    }
}

// ---------------------------------------------------------------------------
// Deblocking (16 lines of an edge per vector) and the vertical-edge transposes
// ---------------------------------------------------------------------------

#[inline(always)]
fn absdiff(a: v128, b: v128) -> v128 {
    v128_or(u8x16_sub_sat(a, b), u8x16_sub_sat(b, a))
}

/// `(a + b) >> 1` per u8 lane, without rounding.
#[inline(always)]
fn hadd(a: v128, b: v128) -> v128 {
    i8x16_add(v128_and(a, b), u8x16_shr(v128_xor(a, b), 1))
}

#[inline(always)]
unsafe fn load_lines(s: &[[u8; 16]; 8], k: usize) -> v128 {
    ld16(s[k].as_ptr())
}

/// Luma deblocking of 16 lines across one edge; see
/// `scalar::deblock_luma_lines`. Per-line decisions are applied as lane
/// masks (as the NEON kernel and FFmpeg's SIMD filters do).
#[inline(never)]
pub fn deblock_luma_lines(
    s: &mut [[u8; 16]; 8],
    bs: &[i8; 16],
    tc0: &[i8; 16],
    alpha: i32,
    beta: i32,
) {
    // Thresholds beyond u8 (not reachable at 8 bit) and negative tC0 stay on
    // the scalar reference.
    if (alpha as u32) > 255 || (beta as u32) > 255 {
        return scalar::deblock_luma_lines(s, bs, tc0, alpha, beta);
    }
    // SAFETY: every load and store is 16 bytes within one of the fixed-size
    // rows of `s`, `bs` or `tc0`.
    unsafe {
        let (p3, p2, p1, p0) = (
            load_lines(s, 0),
            load_lines(s, 1),
            load_lines(s, 2),
            load_lines(s, 3),
        );
        let (q0, q1, q2, q3) = (
            load_lines(s, 4),
            load_lines(s, 5),
            load_lines(s, 6),
            load_lines(s, 7),
        );
        let bsv = ld16(bs.as_ptr() as *const u8);
        let tc0v = ld16(tc0.as_ptr() as *const u8);
        if i8x16_bitmask(tc0v) != 0 {
            return scalar::deblock_luma_lines(s, bs, tc0, alpha, beta);
        }
        let alpha_v = u8x16_splat(alpha as u8);
        let beta_v = u8x16_splat(beta as u8);

        // Line test: bS > 0, |p0 - q0| < alpha, |p1 - p0| < beta, |q1 - q0| < beta
        let mut filt = i8x16_gt(bsv, i8x16_splat(0));
        filt = v128_and(filt, u8x16_lt(absdiff(p0, q0), alpha_v));
        filt = v128_and(filt, u8x16_lt(absdiff(p1, p0), beta_v));
        filt = v128_and(filt, u8x16_lt(absdiff(q1, q0), beta_v));
        let ap = u8x16_lt(absdiff(p2, p0), beta_v);
        let aq = u8x16_lt(absdiff(q2, q0), beta_v);
        let strong = v128_and(filt, i8x16_eq(bsv, i8x16_splat(4)));
        let normal = v128_andnot(filt, strong);

        // --- Normal filter (bS 1..3) ---
        let avg = u8x16_avgr(p0, q0);
        let np1 = u8x16_min(
            u8x16_max(hadd(p2, avg), u8x16_sub_sat(p1, tc0v)),
            u8x16_add_sat(p1, tc0v),
        );
        let nq1 = u8x16_min(
            u8x16_max(hadd(q2, avg), u8x16_sub_sat(q1, tc0v)),
            u8x16_add_sat(q1, tc0v),
        );
        // tc = tc0 + ap + aq (masks are 0xFF: subtracting them adds one)
        let tc = i8x16_sub(i8x16_sub(tc0v, ap), aq);
        let delta = |wp0: v128, wq0: v128, wp1: v128, wq1: v128, wtc: v128| {
            let d = i16x8_add(i16x8_shl(i16x8_sub(wq0, wp0), 2), i16x8_sub(wp1, wq1));
            let d = i16x8_shr(i16x8_add(d, i16x8_splat(4)), 3);
            i16x8_min(i16x8_max(d, i16x8_neg(wtc)), wtc)
        };
        let dl = delta(
            widen_lo(p0),
            widen_lo(q0),
            widen_lo(p1),
            widen_lo(q1),
            widen_lo(tc),
        );
        let dh = delta(
            widen_hi(p0),
            widen_hi(q0),
            widen_hi(p1),
            widen_hi(q1),
            widen_hi(tc),
        );
        let np0 = u8x16_narrow_i16x8(i16x8_add(widen_lo(p0), dl), i16x8_add(widen_hi(p0), dh));
        let nq0 = u8x16_narrow_i16x8(i16x8_sub(widen_lo(q0), dl), i16x8_sub(widen_hi(q0), dh));

        // --- Strong filter (bS 4), sums in u16 ---
        let small = u8x16_splat(((alpha >> 2) + 2) as u8);
        let gap = u8x16_lt(absdiff(p0, q0), small);
        let sp = v128_and(gap, ap);
        let sq = v128_and(gap, aq);
        let strong_side =
            |a3: v128, a2: v128, a1: v128, a0: v128, b0: v128, b1: v128| -> [v128; 4] {
                let half = |hi: bool| {
                    let w = |v: v128| if hi { widen_hi(v) } else { widen_lo(v) };
                    let (a3, a2, a1, a0, b0, b1) = (w(a3), w(a2), w(a1), w(a0), w(b0), w(b1));
                    let a1a0b0 = i16x8_add(i16x8_add(a1, a0), b0);
                    // (a2 + 2(a1 + a0 + b0) + b1 + 4) >> 3
                    let x0 = i16x8_add(
                        i16x8_add(a2, i16x8_shl(a1a0b0, 1)),
                        i16x8_add(b1, i16x8_splat(4)),
                    );
                    // (a2 + a1 + a0 + b0 + 2) >> 2
                    let x1 = i16x8_add(i16x8_add(a2, a1a0b0), i16x8_splat(2));
                    // (2 a3 + 3 a2 + a1 + a0 + b0 + 4) >> 3
                    let x2 = i16x8_add(
                        i16x8_add(i16x8_shl(a3, 1), i16x8_mul(a2, i16x8_splat(3))),
                        i16x8_add(a1a0b0, i16x8_splat(4)),
                    );
                    // (2 a1 + a0 + b1 + 2) >> 2
                    let w0 = i16x8_add(
                        i16x8_add(i16x8_shl(a1, 1), a0),
                        i16x8_add(b1, i16x8_splat(2)),
                    );
                    [
                        u16x8_shr(x0, 3),
                        u16x8_shr(x1, 2),
                        u16x8_shr(x2, 3),
                        u16x8_shr(w0, 2),
                    ]
                };
                let (l, h) = (half(false), half(true));
                core::array::from_fn(|k| u8x16_narrow_i16x8(l[k], h[k]))
            };
        let [sp0, sp1, sp2, wp0] = strong_side(p3, p2, p1, p0, q0, q1);
        let [sq0, sq1, sq2, wq0] = strong_side(q3, q2, q1, q0, p0, p1);

        // --- Select ---
        let sel = |m: v128, a: v128, b: v128| v128_bitselect(a, b, m);
        let out_p0 = sel(normal, np0, sel(strong, sel(sp, sp0, wp0), p0));
        let out_q0 = sel(normal, nq0, sel(strong, sel(sq, sq0, wq0), q0));
        let out_p1 = sel(
            v128_and(normal, ap),
            np1,
            sel(v128_and(strong, sp), sp1, p1),
        );
        let out_q1 = sel(
            v128_and(normal, aq),
            nq1,
            sel(v128_and(strong, sq), sq1, q1),
        );
        let out_p2 = sel(v128_and(strong, sp), sp2, p2);
        let out_q2 = sel(v128_and(strong, sq), sq2, q2);
        st16(s[1].as_mut_ptr(), out_p2);
        st16(s[2].as_mut_ptr(), out_p1);
        st16(s[3].as_mut_ptr(), out_p0);
        st16(s[4].as_mut_ptr(), out_q0);
        st16(s[5].as_mut_ptr(), out_q1);
        st16(s[6].as_mut_ptr(), out_q2);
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
    if (alpha as u32) > 255 || (beta as u32) > 255 {
        return scalar::deblock_chroma_lines(s, bs, tc0, alpha, beta);
    }
    // SAFETY: as in `deblock_luma_lines`.
    unsafe {
        let (p1, p0, q0, q1) = (
            load_lines(s, 2),
            load_lines(s, 3),
            load_lines(s, 4),
            load_lines(s, 5),
        );
        let bsv = ld16(bs.as_ptr() as *const u8);
        let tc0v = ld16(tc0.as_ptr() as *const u8);
        if i8x16_bitmask(tc0v) != 0 {
            return scalar::deblock_chroma_lines(s, bs, tc0, alpha, beta);
        }
        let tc = i8x16_add(tc0v, i8x16_splat(1));
        let alpha_v = u8x16_splat(alpha as u8);
        let beta_v = u8x16_splat(beta as u8);
        let mut filt = i8x16_gt(bsv, i8x16_splat(0));
        filt = v128_and(filt, u8x16_lt(absdiff(p0, q0), alpha_v));
        filt = v128_and(filt, u8x16_lt(absdiff(p1, p0), beta_v));
        filt = v128_and(filt, u8x16_lt(absdiff(q1, q0), beta_v));
        let strong = v128_and(filt, i8x16_eq(bsv, i8x16_splat(4)));
        let half = |hi: bool| {
            let w = |v: v128| if hi { widen_hi(v) } else { widen_lo(v) };
            let (wp1, wp0, wq0, wq1, wtc) = (w(p1), w(p0), w(q0), w(q1), w(tc));
            // Normal: delta = clamp((((q0 - p0) << 2) + (p1 - q1) + 4) >> 3, -tc, tc)
            let d = i16x8_add(i16x8_shl(i16x8_sub(wq0, wp0), 2), i16x8_sub(wp1, wq1));
            let d = i16x8_shr(i16x8_add(d, i16x8_splat(4)), 3);
            let d = i16x8_min(i16x8_max(d, i16x8_neg(wtc)), wtc);
            let np0 = i16x8_add(wp0, d);
            let nq0 = i16x8_sub(wq0, d);
            // Strong: (2 p1 + p0 + q1 + 2) >> 2 and (2 q1 + q0 + p1 + 2) >> 2
            let two = i16x8_splat(2);
            let sp0 = u16x8_shr(
                i16x8_add(i16x8_add(i16x8_shl(wp1, 1), wp0), i16x8_add(wq1, two)),
                2,
            );
            let sq0 = u16x8_shr(
                i16x8_add(i16x8_add(i16x8_shl(wq1, 1), wq0), i16x8_add(wp1, two)),
                2,
            );
            [np0, nq0, sp0, sq0]
        };
        let (l, h) = (half(false), half(true));
        let [np0, nq0, sp0, sq0] = core::array::from_fn(|k| u8x16_narrow_i16x8(l[k], h[k]));
        let out_p0 = v128_bitselect(v128_bitselect(sp0, np0, strong), p0, filt);
        let out_q0 = v128_bitselect(v128_bitselect(sq0, nq0, strong), q0, filt);
        st16(s[3].as_mut_ptr(), out_p0);
        st16(s[4].as_mut_ptr(), out_q0);
    }
}

/// Transpose two 8x8 byte matrices at once: vector `i` holds row `i` of the
/// first matrix in its low 8 bytes and of the second in its high 8 bytes;
/// the result holds the columns the same way.
#[inline(always)]
fn transpose16x8(a: [v128; 8]) -> [v128; 8] {
    // Interleave bytes of row pairs: columns 0..4 (l) and 4..8 (h)
    let l = |x: v128, y: v128| {
        i8x16_shuffle::<0, 16, 1, 17, 2, 18, 3, 19, 8, 24, 9, 25, 10, 26, 11, 27>(x, y)
    };
    let h = |x: v128, y: v128| {
        i8x16_shuffle::<4, 20, 5, 21, 6, 22, 7, 23, 12, 28, 13, 29, 14, 30, 15, 31>(x, y)
    };
    let (l0, l1, l2, l3) = (l(a[0], a[1]), l(a[2], a[3]), l(a[4], a[5]), l(a[6], a[7]));
    let (h0, h1, h2, h3) = (h(a[0], a[1]), h(a[2], a[3]), h(a[4], a[5]), h(a[6], a[7]));
    // Interleave 16-bit units: four rows of columns (c, c + 1)
    let e = |x: v128, y: v128| {
        i8x16_shuffle::<0, 1, 16, 17, 2, 3, 18, 19, 8, 9, 24, 25, 10, 11, 26, 27>(x, y)
    };
    let o = |x: v128, y: v128| {
        i8x16_shuffle::<4, 5, 20, 21, 6, 7, 22, 23, 12, 13, 28, 29, 14, 15, 30, 31>(x, y)
    };
    let (x01, x23, x45, x67) = (e(l0, l1), o(l0, l1), e(h0, h1), o(h0, h1));
    let (y01, y23, y45, y67) = (e(l2, l3), o(l2, l3), e(h2, h3), o(h2, h3));
    // Interleave 32-bit units: rows 0..4 with rows 4..8 of one column
    let c0 = |x: v128, y: v128| {
        i8x16_shuffle::<0, 1, 2, 3, 16, 17, 18, 19, 8, 9, 10, 11, 24, 25, 26, 27>(x, y)
    };
    let c1 = |x: v128, y: v128| {
        i8x16_shuffle::<4, 5, 6, 7, 20, 21, 22, 23, 12, 13, 14, 15, 28, 29, 30, 31>(x, y)
    };
    [
        c0(x01, y01),
        c1(x01, y01),
        c0(x23, y23),
        c1(x23, y23),
        c0(x45, y45),
        c1(x45, y45),
        c0(x67, y67),
        c1(x67, y67),
    ]
}

/// See `scalar::load_edge_lines_v`: 16 rows of 8 bytes, transposed.
#[inline(never)]
pub fn load_edge_lines_v(plane: &[u8], base: usize, stride: usize) -> [[u8; 16]; 8] {
    assert!(base + 15 * stride + 8 <= plane.len());
    let mut s = [[0u8; 16]; 8];
    // SAFETY: the assert covers the 8 bytes read from each of the 16 rows;
    // stores are 16 bytes into the rows of `s`.
    unsafe {
        let p = plane.as_ptr().add(base);
        let a: [v128; 8] = core::array::from_fn(|i| {
            v128_load64_lane::<1>(
                ld8(p.add(i * stride)),
                p.add((i + 8) * stride) as *const u64,
            )
        });
        let t = transpose16x8(a);
        for k in 0..8 {
            st16(s[k].as_mut_ptr(), t[k]);
        }
    }
    s
}

/// See `scalar::store_edge_lines_v`.
#[inline(never)]
pub fn store_edge_lines_v(plane: &mut [u8], base: usize, stride: usize, s: &[[u8; 16]; 8]) {
    assert!(base + 15 * stride + 8 <= plane.len());
    // SAFETY: loads are 16 bytes from the rows of `s`; the assert covers the
    // 8 bytes written to each of the 16 rows.
    unsafe {
        let cols: [v128; 8] = core::array::from_fn(|k| ld16(s[k].as_ptr()));
        let t = transpose16x8(cols);
        let p = plane.as_mut_ptr().add(base);
        for i in 0..8 {
            v128_store64_lane::<0>(t[i], p.add(i * stride) as *mut u64);
            v128_store64_lane::<1>(t[i], p.add((i + 8) * stride) as *mut u64);
        }
    }
}

// ---------------------------------------------------------------------------
// Whole-block luma motion compensation
// ---------------------------------------------------------------------------
//
// The row kernels above are called once per output row by the scalar block
// loop, which builds six row slices (bounds-checked) per call; in wasm that
// glue costs several times the SIMD kernel itself. `luma_mc_block` does the
// whole block with raw pointers after a single bounds check, loads each
// source row once for the diagonal filter (sliding window over the six
// horizontally filtered rows, instead of refiltering them for every output
// row), and keeps the arithmetic of the row kernels exactly.

const K_INT: u8 = 0;
const K_H: u8 = 1;
const K_V: u8 = 2;
const NONE: u8 = 255;

/// A source primitive: kind, extra row (`dr`, 0 or 1) and extra column (`dc`).
const fn pc(kind: u8, dr: u8, dc: u8) -> u8 {
    kind | (dr << 2) | (dc << 3)
}

#[inline(always)]
unsafe fn ldw<const W: usize>(p: *const u8) -> v128 {
    if W == 16 {
        ld16(p)
    } else if W == 8 {
        ld8(p)
    } else {
        ld4(p)
    }
}

#[inline(always)]
unsafe fn stw<const W: usize>(p: *mut u8, v: v128) {
    if W == 16 {
        st16(p, v)
    } else if W == 8 {
        st8(p, v)
    } else {
        st4(p, v)
    }
}

/// One primitive for output row `r`; `base` points at (row 0, column 0) of
/// the block in the reference plane.
#[inline(always)]
unsafe fn prim<const W: usize, const CODE: u8>(base: *const u8, stride: usize, r: usize) -> v128 {
    let kind = CODE & 3;
    let p = base.add((r + ((CODE >> 2) & 1) as usize) * stride + ((CODE >> 3) & 1) as usize);
    if kind == K_INT {
        ldw::<W>(p)
    } else if kind == K_H {
        let s = p.sub(2);
        if W == 16 {
            let (lo, hi) = fir_h16(s, 0);
            round_pack5_x2(lo, hi)
        } else if W == 8 {
            round_pack5(fir_h::<8>(s, 0))
        } else {
            round_pack5(fir_h::<4>(s, 0))
        }
    } else {
        let rows = [
            p.sub(2 * stride),
            p.sub(stride),
            p,
            p.add(stride),
            p.add(2 * stride),
            p.add(3 * stride),
        ];
        if W == 16 {
            let (lo, hi) = fir_v16(&rows, 0);
            round_pack5_x2(lo, hi)
        } else if W == 8 {
            round_pack5(fir_v::<8>(&rows, 0))
        } else {
            round_pack5(fir_v::<4>(&rows, 0))
        }
    }
}

/// `out[r] = A(r)` or `avg(A(r), B(r))` for every row.
#[inline(always)]
unsafe fn rows_ab<const W: usize, const A: u8, const B: u8>(
    base: *const u8,
    stride: usize,
    h: usize,
    out: *mut u8,
) {
    for r in 0..h {
        let a = prim::<W, A>(base, stride, r);
        let v = if B == NONE {
            a
        } else {
            u8x16_avgr(a, prim::<W, B>(base, stride, r))
        };
        stw::<W>(out.add(r * W), v);
    }
}

/// `out[r] = avg(tmp[r], B(r))`.
#[inline(always)]
unsafe fn rows_tmp<const W: usize, const B: u8>(
    tmp: *const u8,
    base: *const u8,
    stride: usize,
    h: usize,
    out: *mut u8,
) {
    for r in 0..h {
        let v = u8x16_avgr(ldw::<W>(tmp.add(r * W)), prim::<W, B>(base, stride, r));
        stw::<W>(out.add(r * W), v);
    }
}

/// Diagonal half-pel of one column chunk of `N` (8 or 4) pixels over `h`
/// rows into `dst` (row pitch `W`). `base` is the chunk's (row 0, column 0).
#[inline(always)]
unsafe fn hv_chunk<const N: usize>(
    base: *const u8,
    stride: usize,
    h: usize,
    dst: *mut u8,
    dst_pitch: usize,
) {
    let at = |k: usize| base.add(k * stride).sub(2 * stride + 2); // row k - 2, column -2
    let mut hs = [
        fir_h::<N>(at(0), 0),
        fir_h::<N>(at(1), 0),
        fir_h::<N>(at(2), 0),
        fir_h::<N>(at(3), 0),
        fir_h::<N>(at(4), 0),
        fir_h::<N>(at(5), 0),
    ];
    let mut r = 0;
    loop {
        let v = hv_vertical(&hs);
        if N == 8 {
            st8(dst.add(r * dst_pitch), v);
        } else {
            st4(dst.add(r * dst_pitch), v);
        }
        r += 1;
        if r == h {
            break;
        }
        hs = [hs[1], hs[2], hs[3], hs[4], hs[5], fir_h::<N>(at(r + 5), 0)];
    }
}

#[inline(always)]
unsafe fn hv_block<const W: usize>(base: *const u8, stride: usize, h: usize, dst: *mut u8) {
    if W == 16 {
        hv_chunk::<8>(base, stride, h, dst, W);
        hv_chunk::<8>(base.add(8), stride, h, dst.add(8), W);
    } else if W == 8 {
        hv_chunk::<8>(base, stride, h, dst, W);
    } else {
        hv_chunk::<4>(base, stride, h, dst, W);
    }
}

#[inline(always)]
unsafe fn mc_w<const W: usize>(
    base: *const u8,
    stride: usize,
    h: usize,
    (fx, fy): (i32, i32),
    out: *mut u8,
) {
    const I: u8 = pc(K_INT, 0, 0);
    const I_C: u8 = pc(K_INT, 0, 1);
    const I_R: u8 = pc(K_INT, 1, 0);
    const H0: u8 = pc(K_H, 0, 0);
    const H_R: u8 = pc(K_H, 1, 0);
    const V0: u8 = pc(K_V, 0, 0);
    const V_C: u8 = pc(K_V, 0, 1);
    let mut tmp = core::mem::MaybeUninit::<[u8; 256]>::uninit();
    let t = tmp.as_mut_ptr() as *mut u8;
    match (fx, fy) {
        (0, 0) => rows_ab::<W, I, NONE>(base, stride, h, out),
        (2, 0) => rows_ab::<W, H0, NONE>(base, stride, h, out),
        (0, 2) => rows_ab::<W, V0, NONE>(base, stride, h, out),
        (2, 2) => hv_block::<W>(base, stride, h, out),
        (1, 0) => rows_ab::<W, I, H0>(base, stride, h, out),
        (3, 0) => rows_ab::<W, H0, I_C>(base, stride, h, out),
        (0, 1) => rows_ab::<W, I, V0>(base, stride, h, out),
        (0, 3) => rows_ab::<W, V0, I_R>(base, stride, h, out),
        (1, 1) => rows_ab::<W, H0, V0>(base, stride, h, out),
        (3, 1) => rows_ab::<W, H0, V_C>(base, stride, h, out),
        (1, 3) => rows_ab::<W, H_R, V0>(base, stride, h, out),
        (3, 3) => rows_ab::<W, H_R, V_C>(base, stride, h, out),
        (2, 1) => {
            hv_block::<W>(base, stride, h, t);
            rows_tmp::<W, H0>(t, base, stride, h, out)
        }
        (2, 3) => {
            hv_block::<W>(base, stride, h, t);
            rows_tmp::<W, H_R>(t, base, stride, h, out)
        }
        (1, 2) => {
            hv_block::<W>(base, stride, h, t);
            rows_tmp::<W, V0>(t, base, stride, h, out)
        }
        _ => {
            // (3, 2)
            hv_block::<W>(base, stride, h, t);
            rows_tmp::<W, V_C>(t, base, stride, h, out)
        }
    }
}

/// Luma motion compensation of a `w` x `h` block (w in 4, 8, 16; h <= 16) at
/// integer position (`x`, `y`) of `ref_y` (row pitch `stride`) with
/// quarter-pel fraction (`frac_x`, `frac_y`); `output` has row pitch `w`.
/// The caller guarantees the filter window lies inside the picture (as for
/// the row kernels); it is re-checked against the slice length once here.
/// Returns false (and does nothing) for sizes it does not handle.
#[allow(clippy::too_many_arguments)]
pub fn luma_mc_block(
    ref_y: &[u8],
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    frac_x: i32,
    frac_y: i32,
    output: &mut [u8],
) -> bool {
    if !(w == 16 || w == 8 || w == 4)
        || h == 0
        || h > 16
        || !(0..4).contains(&frac_x)
        || !(0..4).contains(&frac_y)
    {
        return false;
    }
    assert!(output.len() >= w * h);
    // Window: 2 samples before and 3 after in each filtered direction.
    let (left, right) = if frac_x != 0 { (2, 3) } else { (0, 0) };
    let (above, below) = if frac_y != 0 { (2, 3) } else { (0, 0) };
    assert!(x >= left && y >= above);
    assert!((y + h - 1 + below) * stride + x + w + right <= ref_y.len());
    // SAFETY: the asserts above cover every byte read (rows y - above ..=
    // y + h - 1 + below, columns x - left .. x + w + right) and written.
    unsafe {
        let base = ref_y.as_ptr().add(y * stride + x);
        let out = output.as_mut_ptr();
        let f = (frac_x, frac_y);
        match w {
            16 => mc_w::<16>(base, stride, h, f, out),
            8 => mc_w::<8>(base, stride, h, f, out),
            _ => mc_w::<4>(base, stride, h, f, out),
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Inverse transform and residual addition
// ---------------------------------------------------------------------------

/// Transpose a 4x4 matrix of i32 held as four row vectors.
#[inline(always)]
fn transpose4x4(r: [v128; 4]) -> [v128; 4] {
    let t0 = i32x4_shuffle::<0, 4, 1, 5>(r[0], r[1]);
    let t1 = i32x4_shuffle::<2, 6, 3, 7>(r[0], r[1]);
    let t2 = i32x4_shuffle::<0, 4, 1, 5>(r[2], r[3]);
    let t3 = i32x4_shuffle::<2, 6, 3, 7>(r[2], r[3]);
    [
        i32x4_shuffle::<0, 1, 4, 5>(t0, t2),
        i32x4_shuffle::<2, 3, 6, 7>(t0, t2),
        i32x4_shuffle::<0, 1, 4, 5>(t1, t3),
        i32x4_shuffle::<2, 3, 6, 7>(t1, t3),
    ]
}

/// One 4-point inverse butterfly (spec 8.5.12.1) on four vectors, with the
/// wrapping i32 arithmetic of the scalar code.
#[inline(always)]
fn idct4_butterfly(x: [v128; 4]) -> [v128; 4] {
    let z0 = i32x4_add(x[0], x[2]);
    let z1 = i32x4_sub(x[0], x[2]);
    let z2 = i32x4_sub(i32x4_shr(x[1], 1), x[3]);
    let z3 = i32x4_add(x[1], i32x4_shr(x[3], 1));
    [
        i32x4_add(z0, z3),
        i32x4_add(z1, z2),
        i32x4_sub(z1, z2),
        i32x4_sub(z0, z3),
    ]
}

/// Inverse 4x4 integer transform in place (see `residual::inverse_dct_4x4`):
/// rows first, then columns with the `>> 6` normalisation.
#[inline(never)]
pub fn inverse_dct_4x4(block: &mut [i32; 16]) {
    // SAFETY: the 16 i32 of `block` are read and written as four v128.
    unsafe {
        let p = block.as_mut_ptr() as *mut v128;
        let rows = [
            i32x4_add(v128_load(p), i32x4(32, 0, 0, 0)),
            v128_load(p.add(1)),
            v128_load(p.add(2)),
            v128_load(p.add(3)),
        ];
        // Horizontal pass: with the matrix transposed, the butterfly runs
        // across the vectors for all four rows at once.
        let cols = idct4_butterfly(transpose4x4(rows));
        let r = idct4_butterfly(transpose4x4(cols));
        v128_store(p, i32x4_shr(r[0], 6));
        v128_store(p.add(1), i32x4_shr(r[1], 6));
        v128_store(p.add(2), i32x4_shr(r[2], 6));
        v128_store(p.add(3), i32x4_shr(r[3], 6));
    }
}

/// `plane[i + k] = clip(plane[i + k] + res[k])` for a row of 4, 8 or 16
/// samples (other lengths use the scalar loop).
#[inline(never)]
pub fn add_residual_row(plane: &mut [u8], i: usize, res: &[i32]) {
    let n = res.len();
    let px = &mut plane[i..i + n];
    // SAFETY: px has n bytes, res has n i32; every access is below n.
    unsafe {
        let (pp, rp) = (px.as_mut_ptr(), res.as_ptr() as *const v128);
        if n == 4 {
            let a = u32x4_extend_low_u16x8(widen_lo(ld4(pp)));
            let s = i32x4_add(a, v128_load(rp));
            let w = i16x8_narrow_i32x4(s, s);
            st4(pp, u8x16_narrow_i16x8(w, w));
        } else if n == 8 || n == 16 {
            let mut k = 0;
            while k < n {
                let a = widen_lo(ld8(pp.add(k)));
                let lo = i32x4_add(u32x4_extend_low_u16x8(a), v128_load(rp.add(k / 4)));
                let hi = i32x4_add(u32x4_extend_high_u16x8(a), v128_load(rp.add(k / 4 + 1)));
                let w = i16x8_narrow_i32x4(lo, hi);
                st8(pp.add(k), u8x16_narrow_i16x8(w, w));
                k += 8;
            }
        } else {
            for (p, &v) in px.iter_mut().zip(res) {
                *p = (*p as i32 + v).clamp(0, 255) as u8;
            }
        }
    }
}

/// `plane[i + k] = clip(pred[k] + res[k])` for a row of 4, 8 or 16 samples.
#[inline(never)]
pub fn put_pred_residual_row(plane: &mut [u8], i: usize, pred: &[u8], res: &[i32]) {
    let n = pred.len().min(res.len());
    let px = &mut plane[i..i + n];
    // SAFETY: px, pred have >= n bytes and res has >= n i32.
    unsafe {
        let (pp, ap, rp) = (px.as_mut_ptr(), pred.as_ptr(), res.as_ptr() as *const v128);
        if n == 4 {
            let a = u32x4_extend_low_u16x8(widen_lo(ld4(ap)));
            let s = i32x4_add(a, v128_load(rp));
            let w = i16x8_narrow_i32x4(s, s);
            st4(pp, u8x16_narrow_i16x8(w, w));
        } else if n == 8 || n == 16 {
            let mut k = 0;
            while k < n {
                let a = widen_lo(ld8(ap.add(k)));
                let lo = i32x4_add(u32x4_extend_low_u16x8(a), v128_load(rp.add(k / 4)));
                let hi = i32x4_add(u32x4_extend_high_u16x8(a), v128_load(rp.add(k / 4 + 1)));
                let w = i16x8_narrow_i32x4(lo, hi);
                st8(pp.add(k), u8x16_narrow_i16x8(w, w));
                k += 8;
            }
        } else {
            for ((p, &a), &v) in px.iter_mut().zip(pred).zip(res) {
                *p = (a as i32 + v).clamp(0, 255) as u8;
            }
        }
    }
}

/// One 8-point inverse butterfly (spec 8.5.12.2) on eight vectors, with the
/// wrapping i32 arithmetic of `residual::idct8_butterfly`; results in output
/// order 0..8.
#[inline(always)]
fn idct8_butterfly(x: [v128; 8]) -> [v128; 8] {
    let a0 = i32x4_add(x[0], x[4]);
    let a2 = i32x4_sub(x[0], x[4]);
    let a4 = i32x4_sub(i32x4_shr(x[2], 1), x[6]);
    let a6 = i32x4_add(i32x4_shr(x[6], 1), x[2]);
    let b0 = i32x4_add(a0, a6);
    let b2 = i32x4_add(a2, a4);
    let b4 = i32x4_sub(a2, a4);
    let b6 = i32x4_sub(a0, a6);
    // a1 = -x3 + x5 - x7 - (x7 >> 1)
    let a1 = i32x4_sub(i32x4_sub(i32x4_sub(x[5], x[3]), x[7]), i32x4_shr(x[7], 1));
    // a3 = x1 + x7 - x3 - (x3 >> 1)
    let a3 = i32x4_sub(i32x4_sub(i32x4_add(x[1], x[7]), x[3]), i32x4_shr(x[3], 1));
    // a5 = -x1 + x7 + x5 + (x5 >> 1)
    let a5 = i32x4_add(i32x4_add(i32x4_sub(x[7], x[1]), x[5]), i32x4_shr(x[5], 1));
    // a7 = x3 + x5 + x1 + (x1 >> 1)
    let a7 = i32x4_add(i32x4_add(i32x4_add(x[3], x[5]), x[1]), i32x4_shr(x[1], 1));
    let b1 = i32x4_add(i32x4_shr(a7, 2), a1);
    let b3 = i32x4_add(a3, i32x4_shr(a5, 2));
    let b5 = i32x4_sub(i32x4_shr(a3, 2), a5);
    let b7 = i32x4_sub(a7, i32x4_shr(a1, 2));
    [
        i32x4_add(b0, b7),
        i32x4_add(b2, b5),
        i32x4_add(b4, b3),
        i32x4_add(b6, b1),
        i32x4_sub(b6, b1),
        i32x4_sub(b4, b3),
        i32x4_sub(b2, b5),
        i32x4_sub(b0, b7),
    ]
}

/// Inverse 8x8 integer transform in place (see `residual::inverse_dct_8x8`).
#[inline(never)]
pub fn inverse_dct_8x8(block: &mut [i32; 64]) {
    // SAFETY: the 64 i32 of `block` are read and written as 16 v128; row r
    // is vectors 2r (columns 0..4) and 2r + 1 (columns 4..8).
    unsafe {
        let p = block.as_mut_ptr() as *mut v128;
        let ld = |r: usize, h: usize| v128_load(p.add(2 * r + h));
        let first = i32x4_add(ld(0, 0), i32x4(32, 0, 0, 0));
        // Horizontal pass: transpose each 4x4 quadrant, so that vector
        // `c.lo[k]` holds column k of rows 0..4 and `c.hi[k]` of rows 4..8.
        let a = transpose4x4([first, ld(1, 0), ld(2, 0), ld(3, 0)]);
        let b = transpose4x4([ld(0, 1), ld(1, 1), ld(2, 1), ld(3, 1)]);
        let c = transpose4x4([ld(4, 0), ld(5, 0), ld(6, 0), ld(7, 0)]);
        let d = transpose4x4([ld(4, 1), ld(5, 1), ld(6, 1), ld(7, 1)]);
        let lo = idct8_butterfly([a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3]]);
        let hi = idct8_butterfly([c[0], c[1], c[2], c[3], d[0], d[1], d[2], d[3]]);
        // Back to rows: output column j (lanes = rows) -> row vectors.
        let a2 = transpose4x4([lo[0], lo[1], lo[2], lo[3]]); // rows 0..4, cols 0..4
        let b2 = transpose4x4([lo[4], lo[5], lo[6], lo[7]]); // rows 0..4, cols 4..8
        let c2 = transpose4x4([hi[0], hi[1], hi[2], hi[3]]); // rows 4..8, cols 0..4
        let d2 = transpose4x4([hi[4], hi[5], hi[6], hi[7]]); // rows 4..8, cols 4..8
                                                             // Vertical pass: elementwise across the eight rows, per column half.
        let left = idct8_butterfly([a2[0], a2[1], a2[2], a2[3], c2[0], c2[1], c2[2], c2[3]]);
        let right = idct8_butterfly([b2[0], b2[1], b2[2], b2[3], d2[0], d2[1], d2[2], d2[3]]);
        for r in 0..8 {
            v128_store(p.add(2 * r), i32x4_shr(left[r], 6));
            v128_store(p.add(2 * r + 1), i32x4_shr(right[r], 6));
        }
    }
}

/// See `scalar::load_edge_lines_v8`: 8 rows of 8 bytes, transposed (lanes
/// 8..16 are zero).
#[inline(never)]
pub fn load_edge_lines_v8(plane: &[u8], base: usize, stride: usize) -> [[u8; 16]; 8] {
    assert!(base + 7 * stride + 8 <= plane.len());
    let mut s = [[0u8; 16]; 8];
    // SAFETY: the assert covers the 8 bytes read from each of the 8 rows;
    // stores are 16 bytes into the rows of `s`.
    unsafe {
        let p = plane.as_ptr().add(base);
        let a: [v128; 8] = core::array::from_fn(|i| ld8(p.add(i * stride)));
        let t = transpose16x8(a);
        for k in 0..8 {
            st16(s[k].as_mut_ptr(), t[k]);
        }
    }
    s
}

/// See `scalar::store_edge_lines_v8`.
#[inline(never)]
pub fn store_edge_lines_v8(plane: &mut [u8], base: usize, stride: usize, s: &[[u8; 16]; 8]) {
    assert!(base + 7 * stride + 8 <= plane.len());
    // SAFETY: loads are 16 bytes from the rows of `s`; the assert covers the
    // 8 bytes written to each of the 8 rows.
    unsafe {
        let cols: [v128; 8] = core::array::from_fn(|k| ld16(s[k].as_ptr()));
        let t = transpose16x8(cols);
        let p = plane.as_mut_ptr().add(base);
        for i in 0..8 {
            st8(p.add(i * stride), t[i]);
        }
    }
}
