//! 8x8 inverse DCT, bit-exact rebuild of ffmpeg's `ff_simple_idct_{put,add}_int16_8bit`
//! (libavcodec/simple_idct_template.c with BIT_DEPTH 8, C path; ffmpeg 8.1.2).
//!
//! oxiframe addition, not part of the original crate. MPEG-2 does not prescribe an exact IDCT (only
//! the accuracy of IEEE 1180), so bit-identical output with ffmpeg needs ffmpeg's integer IDCT:
//! `ff_idctdsp_init` picks it for 8 bit with `idct_algo` auto. Origin of the algorithm and the
//! constants W1..W7: ffmpeg (LGPL-2.1-or-later), as for `crates/oxiframe-video/src/yuv.rs`.
//! The result is not clamped here; the caller clamps like `av_clip_pixel` (put: 0..255; add:
//! destination plus value, clamped). All arithmetic wraps like the `int` arithmetic of the C code
//! on two's-complement machines, so hostile coefficients cannot panic (also not in debug builds).

use std::num::Wrapping as Wr;

const W1: i32 = 22725;
const W2: i32 = 21407;
const W3: i32 = 19266;
const W4: i32 = 16383;
const W5: i32 = 12873;
const W6: i32 = 8867;
const W7: i32 = 4520;
const ROW_SHIFT: usize = 11;
const COL_SHIFT: usize = 20;

fn w(v: i32) -> Wr<i32> {
    Wr(v)
}

/// One row, in place; the intermediate values are `int16` like ffmpeg's block.
fn row(r: &mut [i16]) {
    if r[1..].iter().all(|&c| c == 0) {
        // DC_SHIFT = 3: (row[0] << 3) & 0xffff in every position.
        let t = (i32::from(r[0]) << 3) as i16;
        r.fill(t);
        return;
    }
    let x = |i: usize| w(i32::from(r[i]));
    let mut a0 = w(W4) * x(0) + w(1 << (ROW_SHIFT - 1));
    let (mut a1, mut a2, mut a3) = (a0, a0, a0);
    a0 += w(W2) * x(2);
    a1 += w(W6) * x(2);
    a2 -= w(W6) * x(2);
    a3 -= w(W2) * x(2);
    let mut b0 = w(W1) * x(1) + w(W3) * x(3);
    let mut b1 = w(W3) * x(1) - w(W7) * x(3);
    let mut b2 = w(W5) * x(1) - w(W1) * x(3);
    let mut b3 = w(W7) * x(1) - w(W5) * x(3);
    if r[4] != 0 || r[5] != 0 || r[6] != 0 || r[7] != 0 {
        a0 += w(W4) * x(4) + w(W6) * x(6);
        a1 += -w(W4) * x(4) - w(W2) * x(6);
        a2 += -w(W4) * x(4) + w(W2) * x(6);
        a3 += w(W4) * x(4) - w(W6) * x(6);
        b0 += w(W5) * x(5) + w(W7) * x(7);
        b1 += -w(W1) * x(5) - w(W5) * x(7);
        b2 += w(W7) * x(5) + w(W3) * x(7);
        b3 += w(W3) * x(5) - w(W1) * x(7);
    }
    let out = [
        (a0 + b0) >> ROW_SHIFT,
        (a1 + b1) >> ROW_SHIFT,
        (a2 + b2) >> ROW_SHIFT,
        (a3 + b3) >> ROW_SHIFT,
        (a3 - b3) >> ROW_SHIFT,
        (a2 - b2) >> ROW_SHIFT,
        (a1 - b1) >> ROW_SHIFT,
        (a0 - b0) >> ROW_SHIFT,
    ];
    for (dst, v) in r.iter_mut().zip(out) {
        *dst = v.0 as i16;
    }
}

/// One column of `b` into `out` (without clamping).
fn col(b: &[i16; 64], c: usize, out: &mut [i32; 64]) {
    let x = |i: usize| w(i32::from(b[8 * i + c]));
    let mut a0 = w(W4) * (x(0) + w((1 << (COL_SHIFT - 1)) / W4));
    let (mut a1, mut a2, mut a3) = (a0, a0, a0);
    a0 += w(W2) * x(2);
    a1 += w(W6) * x(2);
    a2 -= w(W6) * x(2);
    a3 -= w(W2) * x(2);
    let mut b0 = w(W1) * x(1) + w(W3) * x(3);
    let mut b1 = w(W3) * x(1) - w(W7) * x(3);
    let mut b2 = w(W5) * x(1) - w(W1) * x(3);
    let mut b3 = w(W7) * x(1) - w(W5) * x(3);
    if b[32 + c] != 0 {
        a0 += w(W4) * x(4);
        a1 -= w(W4) * x(4);
        a2 -= w(W4) * x(4);
        a3 += w(W4) * x(4);
    }
    if b[40 + c] != 0 {
        b0 += w(W5) * x(5);
        b1 -= w(W1) * x(5);
        b2 += w(W7) * x(5);
        b3 += w(W3) * x(5);
    }
    if b[48 + c] != 0 {
        a0 += w(W6) * x(6);
        a1 -= w(W2) * x(6);
        a2 += w(W2) * x(6);
        a3 -= w(W6) * x(6);
    }
    if b[56 + c] != 0 {
        b0 += w(W7) * x(7);
        b1 -= w(W5) * x(7);
        b2 += w(W3) * x(7);
        b3 -= w(W1) * x(7);
    }
    let v = [
        a0 + b0,
        a1 + b1,
        a2 + b2,
        a3 + b3,
        a3 - b3,
        a2 - b2,
        a1 - b1,
        a0 - b0,
    ];
    for (y, s) in v.iter().enumerate() {
        out[8 * y + c] = (*s >> COL_SHIFT).0;
    }
}

/// In-place IDCT of a block of dequantised coefficients (raster order). Coefficients are taken as
/// `int16` like ffmpeg's `int16_t block[64]`; `_dc_only` is ignored (ffmpeg has no DC shortcut for
/// MPEG-2 blocks, and the integer rows/columns give the same value for them anyway).
pub(crate) fn idct(blk: &mut [i32; 64], _dc_only: bool) {
    let mut b = [0i16; 64];
    for (d, s) in b.iter_mut().zip(blk.iter()) {
        *d = *s as i16;
    }
    for r in b.chunks_exact_mut(8) {
        row(r);
    }
    for c in 0..8 {
        col(&b, c, blk);
    }
}
