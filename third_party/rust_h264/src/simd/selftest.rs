//! Randomised self-test of the wasm simd128 kernels against the scalar
//! reference (`scalar.rs`). It is compiled for wasm32 + simd128 only, with
//! the `simd-selftest` feature, and is called from a small host (a wasm
//! module export), because `cargo test` cannot run wasm32 code here.
//!
//! Inputs are biased to the extremes (0 and 255) so that clipping and
//! saturation are hit; block sizes cover every width the decoder uses and
//! the scalar tails (1..=16); buffers are allocated with exactly the length
//! a caller guarantees, so a kernel that reads or writes past it panics
//! (bounds check in the scalar remainder or `assert!` in the kernel) or
//! shows up as a mismatch.

#![allow(unused_variables)]

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::scalar as s;

pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 11) % n
    }
    pub fn range(&mut self, lo: i32, hi: i32) -> i32 {
        lo + self.below((hi - lo + 1) as u64) as i32
    }
    /// A byte, biased to 0 and 255.
    pub fn byte(&mut self) -> u8 {
        let r = self.next();
        match (r >> 59) & 7 {
            0 => 0,
            1 => 255,
            _ => (r >> 20) as u8,
        }
    }
    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.byte()).collect()
    }
}

/// One kernel's tally.
pub struct Tally {
    pub name: &'static str,
    pub cases: u64,
    pub fails: u64,
    pub first: String,
}

impl Tally {
    fn new(name: &'static str) -> Self {
        Tally {
            name,
            cases: 0,
            fails: 0,
            first: String::new(),
        }
    }
    fn check<T: PartialEq + core::fmt::Debug>(&mut self, a: &T, b: &T, what: impl Fn() -> String) {
        self.cases += 1;
        if a != b {
            self.fails += 1;
            if self.first.is_empty() {
                self.first = format!("{}: {:?} != {:?}", what(), a, b);
            }
        }
    }
}

fn rows6(rng: &mut Rng, len: usize) -> Vec<Vec<u8>> {
    // Either independent random rows or smooth ones (so that filter outputs
    // are not always clipped).
    let smooth = rng.below(3) == 0;
    (0..6)
        .map(|_| {
            if smooth {
                let b = rng.byte() as i32;
                (0..len)
                    .map(|_| (b + rng.range(-12, 12)).clamp(0, 255) as u8)
                    .collect()
            } else {
                rng.bytes(len)
            }
        })
        .collect()
}

/// Run every kernel on `blocks` random blocks. Returns the tallies.
pub fn run(blocks: u32, seed: u64) -> Vec<Tally> {
    let mut rng = Rng(seed | 1);
    let mut out = Vec::new();
    let n = blocks as u64;

    // ---- luma row kernels (widths 1..=16, the decoder uses 4, 8, 16) ----
    macro_rules! luma_row_test {
        ($name:literal, $act:path, $refk:path, $kind:ident) => {{
            let mut t = Tally::new($name);
            for i in 0..n {
                // 2/3 of the cases at the decoder's widths
                let w = match rng.below(6) {
                    0 | 1 => 4,
                    2 | 3 => 8,
                    4 => 16,
                    _ => rng.range(1, 16) as usize,
                };
                let hw = w + 5;
                let rb = rows6(&mut rng, hw);
                let rb2 = rows6(&mut rng, hw);
                let rows: [&[u8]; 6] = core::array::from_fn(|k| &rb[k][..hw]);
                let rows_w: [&[u8]; 6] = core::array::from_fn(|k| &rb[k][..w]);
                let rows2: [&[u8]; 6] = core::array::from_fn(|k| &rb2[k][..hw]);
                let src = &rb[2][..hw];
                let int_row = rng.bytes(w);
                let (mut a, mut b) = (vec![0u8; w], vec![0u8; w]);
                luma_row_test!(@call $kind, $act, $refk, src, int_row, rows, rows_w, rows2, a, b, w);
                t.check(&a, &b, || format!("w={w} case={i}"));
            }
            out.push(t);
        }};
        (@call h, $act:path, $refk:path, $src:ident, $int:ident, $rows:ident, $rw:ident, $rows2:ident, $a:ident, $b:ident, $w:ident) => {
            $act($src, &mut $a, $w);
            $refk($src, &mut $b, $w);
        };
        (@call v, $act:path, $refk:path, $src:ident, $int:ident, $rows:ident, $rw:ident, $rows2:ident, $a:ident, $b:ident, $w:ident) => {
            $act($rw, &mut $a, $w);
            $refk($rw, &mut $b, $w);
        };
        (@call hv, $act:path, $refk:path, $src:ident, $int:ident, $rows:ident, $rw:ident, $rows2:ident, $a:ident, $b:ident, $w:ident) => {
            $act($rows, &mut $a, $w);
            $refk($rows, &mut $b, $w);
        };
        (@call int_v, $act:path, $refk:path, $src:ident, $int:ident, $rows:ident, $rw:ident, $rows2:ident, $a:ident, $b:ident, $w:ident) => {
            $act(&$int, $rw, &mut $a, $w);
            $refk(&$int, $rw, &mut $b, $w);
        };
        (@call h_v, $act:path, $refk:path, $src:ident, $int:ident, $rows:ident, $rw:ident, $rows2:ident, $a:ident, $b:ident, $w:ident) => {
            $act($src, $rw, &mut $a, $w);
            $refk($src, $rw, &mut $b, $w);
        };
        (@call int_h, $act:path, $refk:path, $src:ident, $int:ident, $rows:ident, $rw:ident, $rows2:ident, $a:ident, $b:ident, $w:ident) => {
            $act(&$int, $src, &mut $a, $w);
            $refk(&$int, $src, &mut $b, $w);
        };
        (@call h_int, $act:path, $refk:path, $src:ident, $int:ident, $rows:ident, $rw:ident, $rows2:ident, $a:ident, $b:ident, $w:ident) => {
            $act($src, &$int, &mut $a, $w);
            $refk($src, &$int, &mut $b, $w);
        };
        (@call h_hv, $act:path, $refk:path, $src:ident, $int:ident, $rows:ident, $rw:ident, $rows2:ident, $a:ident, $b:ident, $w:ident) => {
            $act($src, $rows2, &mut $a, $w);
            $refk($src, $rows2, &mut $b, $w);
        };
        (@call v_hv, $act:path, $refk:path, $src:ident, $int:ident, $rows:ident, $rw:ident, $rows2:ident, $a:ident, $b:ident, $w:ident) => {
            $act($rw, $rows2, &mut $a, $w);
            $refk($rw, $rows2, &mut $b, $w);
        };
    }
    luma_row_test!(
        "row_half_pel_h",
        super::row_half_pel_h,
        s::row_half_pel_h,
        h
    );
    luma_row_test!(
        "row_half_pel_v",
        super::row_half_pel_v,
        s::row_half_pel_v,
        v
    );
    luma_row_test!(
        "row_half_pel_hv",
        super::row_half_pel_hv,
        s::row_half_pel_hv,
        hv
    );
    luma_row_test!(
        "row_avg_int_v",
        super::row_avg_int_v,
        s::row_avg_int_v,
        int_v
    );
    luma_row_test!("row_avg_h_v", super::row_avg_h_v, s::row_avg_h_v, h_v);
    luma_row_test!(
        "row_avg_int_h",
        super::row_avg_int_h,
        s::row_avg_int_h,
        int_h
    );
    luma_row_test!(
        "row_avg_h_int",
        super::row_avg_h_int,
        s::row_avg_h_int,
        h_int
    );
    luma_row_test!("row_avg_h_hv", super::row_avg_h_hv, s::row_avg_h_hv, h_hv);
    luma_row_test!("row_avg_v_hv", super::row_avg_v_hv, s::row_avg_v_hv, v_hv);

    // ---- chroma bilinear: all block sizes, fractions, tightest plane ----
    {
        let mut t = Tally::new("chroma_bilinear_block");
        const SIZES: [(usize, usize); 10] = [
            (2, 2),
            (2, 4),
            (4, 2),
            (4, 4),
            (4, 8),
            (8, 4),
            (8, 8),
            (8, 16),
            (4, 16),
            (16, 16),
        ];
        for i in 0..n {
            let (bw, bh) = if rng.below(4) == 0 {
                (rng.range(1, 16) as usize, rng.range(1, 8) as usize)
            } else {
                SIZES[rng.below(SIZES.len() as u64) as usize]
            };
            let stride = bw + 1 + rng.below(6) as usize;
            let top_off = rng.below(20) as usize;
            // exactly as long as the last read needs
            let len = top_off + bh * stride + bw + 1;
            let plane = rng.bytes(len);
            let (fx, fy) = (rng.below(8) as u8, rng.below(8) as u8);
            let c = [(8 - fx) * (8 - fy), fx * (8 - fy), (8 - fx) * fy, fx * fy];
            let (mut a, mut b) = (vec![0u8; bw * bh], vec![0u8; bw * bh]);
            super::chroma_bilinear_block(
                &plane, top_off, stride, bw, bh, &mut a, c[0], c[1], c[2], c[3],
            );
            s::chroma_bilinear_block(
                &plane, top_off, stride, bw, bh, &mut b, c[0], c[1], c[2], c[3],
            );
            t.check(&a, &b, || format!("{bw}x{bh} f=({fx},{fy}) case={i}"));
        }
        out.push(t);
    }

    // ---- bi-prediction average ----
    {
        let mut t = Tally::new("bi_pred_avg");
        for i in 0..n {
            let len = match rng.below(4) {
                0 => rng.range(1, 300) as usize,
                _ => [8usize, 16, 32, 64, 128, 256][rng.below(6) as usize],
            };
            let (x, y) = (rng.bytes(len), rng.bytes(len));
            let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
            super::bi_pred_avg(&x, &y, &mut a);
            s::bi_pred_avg(&x, &y, &mut b);
            t.check(&a, &b, || format!("len={len} case={i}"));
        }
        out.push(t);
    }

    // ---- weighted prediction ----
    {
        let mut t = Tally::new("weighted_uni");
        for i in 0..n {
            let len = match rng.below(4) {
                0 => rng.range(1, 300) as usize,
                _ => [8usize, 16, 32, 64, 128, 256][rng.below(6) as usize],
            };
            let denom = rng.below(8) as u32;
            let (w, o) = if rng.below(8) == 0 {
                (rng.range(-70000, 70000), rng.range(-70000, 70000))
            } else {
                (rng.range(-128, 127), rng.range(-128, 127))
            };
            let src = rng.bytes(len);
            let (mut a, mut b) = (src.clone(), src.clone());
            super::weighted_uni(&mut a, denom, w, o);
            s::weighted_uni(&mut b, denom, w, o);
            t.check(&a, &b, || {
                format!("len={len} d={denom} w={w} o={o} case={i}")
            });
        }
        out.push(t);
        let mut t = Tally::new("weighted_bi");
        for i in 0..n {
            let len = match rng.below(4) {
                0 => rng.range(1, 300) as usize,
                _ => [8usize, 16, 32, 64, 128, 256][rng.below(6) as usize],
            };
            let denom = rng.below(8) as u32;
            let (w0, w1, o0, o1) = if rng.below(8) == 0 {
                (
                    rng.range(-70000, 70000),
                    rng.range(-70000, 70000),
                    rng.range(-300, 300),
                    rng.range(-300, 300),
                )
            } else {
                (
                    rng.range(-128, 127),
                    rng.range(-128, 127),
                    rng.range(-128, 127),
                    rng.range(-128, 127),
                )
            };
            let (x, y) = (rng.bytes(len), rng.bytes(len));
            let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
            super::weighted_bi(&x, &y, &mut a, denom, w0, o0, w1, o1);
            s::weighted_bi(&x, &y, &mut b, denom, w0, o0, w1, o1);
            t.check(&a, &b, || {
                format!("len={len} d={denom} w=({w0},{w1}) o=({o0},{o1}) case={i}")
            });
        }
        out.push(t);
        let mut t = Tally::new("weighted_bi_implicit");
        for i in 0..n {
            let len = match rng.below(4) {
                0 => rng.range(1, 300) as usize,
                _ => [8usize, 16, 32, 64, 128, 256][rng.below(6) as usize],
            };
            let w0 = if rng.below(8) == 0 {
                rng.range(-70000, 70000)
            } else {
                rng.range(-64, 128)
            };
            let w1 = 64 - w0;
            let (x, y) = (rng.bytes(len), rng.bytes(len));
            let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
            super::weighted_bi_implicit(&x, &y, &mut a, w0, w1);
            s::weighted_bi_implicit(&x, &y, &mut b, w0, w1);
            t.check(&a, &b, || format!("len={len} w=({w0},{w1}) case={i}"));
        }
        out.push(t);
    }

    // ---- deblocking ----
    {
        let mut tl = Tally::new("deblock_luma_lines");
        let mut tc = Tally::new("deblock_chroma_lines");
        for i in 0..n {
            // lines: smooth steps (so the filters trigger) or random
            let lines: [[u8; 16]; 8] = if rng.below(4) == 0 {
                core::array::from_fn(|_| core::array::from_fn(|_| rng.byte()))
            } else {
                let base: [i32; 16] = core::array::from_fn(|_| rng.range(0, 255));
                let step: [i32; 16] = core::array::from_fn(|_| rng.range(-40, 40));
                let noise = rng.range(0, 14);
                core::array::from_fn(|k| {
                    core::array::from_fn(|l| {
                        let side = if k >= 4 { step[l] } else { 0 };
                        (base[l] + side + rng.range(-noise, noise)).clamp(0, 255) as u8
                    })
                })
            };
            let bs: [i8; 16] = core::array::from_fn(|_| rng.below(5) as i8);
            let tc0: [i8; 16] =
                core::array::from_fn(|l| if bs[l] < 4 { rng.below(26) as i8 } else { 0 });
            let (alpha, beta) = match rng.below(4) {
                0 => (rng.range(0, 255), rng.range(0, 18)),
                1 => (255, 18),
                _ => (rng.range(4, 90), rng.range(2, 18)),
            };
            for luma in [true, false] {
                let (mut a, mut b) = (lines, lines);
                if luma {
                    super::deblock_luma_lines(&mut a, &bs, &tc0, alpha, beta);
                    s::deblock_luma_lines(&mut b, &bs, &tc0, alpha, beta);
                    tl.check(&a, &b, || format!("alpha={alpha} beta={beta} case={i}"));
                } else {
                    super::deblock_chroma_lines(&mut a, &bs, &tc0, alpha, beta);
                    s::deblock_chroma_lines(&mut b, &bs, &tc0, alpha, beta);
                    tc.check(&a, &b, || format!("alpha={alpha} beta={beta} case={i}"));
                }
            }
        }
        out.push(tl);
        out.push(tc);

        let mut t8 = Tally::new("load/store_edge_lines_v8");
        for i in 0..n {
            let stride = 8 + rng.below(40) as usize;
            let base = rng.below(5) as usize;
            let plane = rng.bytes(base + 7 * stride + 8);
            let a: [[u8; 16]; 8] = super::load_edge_lines_v8(&plane, base, stride);
            let b: [[u8; 16]; 8] = s::load_edge_lines_v8(&plane, base, stride);
            t8.check(&a, &b, || {
                format!("load stride={stride} base={base} case={i}")
            });
            let mut lanes: [[u8; 16]; 8] =
                core::array::from_fn(|_| core::array::from_fn(|_| rng.byte()));
            let (mut pa, mut pb) = (plane.clone(), plane.clone());
            super::store_edge_lines_v8(&mut pa, base, stride, &lanes);
            s::store_edge_lines_v8(&mut pb, base, stride, &lanes);
            t8.check(&pa, &pb, || {
                format!("store stride={stride} base={base} case={i}")
            });
        }
        out.push(t8);
        let mut t = Tally::new("load/store_edge_lines_v");
        for i in 0..n {
            let stride = 8 + rng.below(40) as usize;
            let base = rng.below(5) as usize;
            // exactly as long as the 16 rows need
            let plane = rng.bytes(base + 15 * stride + 8);
            let a: [[u8; 16]; 8] = super::load_edge_lines_v(&plane, base, stride);
            let b: [[u8; 16]; 8] = s::load_edge_lines_v(&plane, base, stride);
            t.check(&a, &b, || {
                format!("load stride={stride} base={base} case={i}")
            });
            let lanes: [[u8; 16]; 8] =
                core::array::from_fn(|_| core::array::from_fn(|_| rng.byte()));
            let (mut pa, mut pb) = (plane.clone(), plane.clone());
            super::store_edge_lines_v(&mut pa, base, stride, &lanes);
            s::store_edge_lines_v(&mut pb, base, stride, &lanes);
            t.check(&pa, &pb, || {
                format!("store stride={stride} base={base} case={i}")
            });
        }
        out.push(t);
    }

    // ---- inverse transforms and residual addition (extreme coefficients wrap like the scalar code) ----
    {
        let coef = |rng: &mut Rng| -> i32 {
            match rng.below(6) {
                0 => i32::MAX - rng.below(4) as i32,
                1 => i32::MIN + rng.below(4) as i32,
                2 => rng.range(-40000, 40000),
                3 => 0,
                4 => rng.range(-300, 300),
                _ => rng.next() as i32,
            }
        };
        let mut t4 = Tally::new("inverse_dct_4x4");
        for i in 0..n {
            let mut a: [i32; 16] = core::array::from_fn(|_| coef(&mut rng));
            let mut b = a;
            super::inverse_dct_4x4(&mut a);
            crate::residual::inverse_dct_4x4_scalar(&mut b);
            t4.check(&a, &b, || format!("case={i}"));
        }
        out.push(t4);
        let mut t8 = Tally::new("inverse_dct_8x8");
        for i in 0..n {
            let mut a: [i32; 64] = core::array::from_fn(|_| coef(&mut rng));
            let mut b = a;
            super::inverse_dct_8x8(&mut a);
            crate::residual::inverse_dct_8x8_scalar(&mut b);
            t8.check(&a, &b, || format!("case={i}"));
        }
        out.push(t8);
        let mut tr = Tally::new("add_residual_row");
        let mut tp = Tally::new("put_pred_residual_row");
        for i in 0..n {
            let len = [4usize, 8, 16, 2, 12, 1][rng.below(6) as usize];
            let off = rng.below(5) as usize;
            let extra = rng.below(3) as usize;
            let plane = rng.bytes(off + len + extra);
            let pred = rng.bytes(len);
            let res: Vec<i32> = (0..len).map(|_| coef(&mut rng)).collect();
            let (mut a, mut b) = (plane.clone(), plane.clone());
            super::add_residual_row(&mut a, off, &res);
            for k in 0..len {
                b[off + k] = (b[off + k] as i32).wrapping_add(res[k]).clamp(0, 255) as u8;
            }
            tr.check(&a, &b, || format!("len={len} case={i}"));
            let (mut a, mut b) = (plane.clone(), plane.clone());
            super::put_pred_residual_row(&mut a, off, &pred, &res);
            for k in 0..len {
                b[off + k] = (pred[k] as i32).wrapping_add(res[k]).clamp(0, 255) as u8;
            }
            tp.check(&a, &b, || format!("len={len} case={i}"));
        }
        out.push(tr);
        out.push(tp);
    }

    // ---- whole-block luma motion compensation vs the scalar row kernels ----
    {
        let mut t = Tally::new("luma_mc_block");
        for i in 0..n {
            let w = [4usize, 8, 16][rng.below(3) as usize];
            let h = [4usize, 8, 16, 2, 6][rng.below(5) as usize];
            let (fx, fy) = (rng.below(4) as i32, rng.below(4) as i32);
            let stride = w + 8 + rng.below(30) as usize;
            let (left, above) = (if fx != 0 { 2 } else { 0 }, if fy != 0 { 2 } else { 0 });
            let (right, below) = (if fx != 0 { 3 } else { 0 }, if fy != 0 { 3 } else { 0 });
            // block position with the window touching the buffer start or end
            let (x, y) = (left + rng.below(3) as usize, above + rng.below(3) as usize);
            let len = (y + h - 1 + below) * stride + x + w + right + rng.below(2) as usize;
            let plane = if rng.below(3) == 0 {
                let b = rng.byte() as i32;
                (0..len)
                    .map(|_| (b + rng.range(-10, 10)).clamp(0, 255) as u8)
                    .collect::<Vec<u8>>()
            } else {
                rng.bytes(len)
            };
            let (mut a, mut b) = (vec![0u8; w * h], vec![0u8; w * h]);
            let done = super::luma_mc_block(&plane, stride, x, y, w, h, fx, fy, &mut a);
            ref_luma_mc(&plane, stride, x, y, w, h, fx, fy, &mut b);
            t.check(&(done, a), &(true, b), || {
                format!("{w}x{h} f=({fx},{fy}) stride={stride} pos=({x},{y}) case={i}")
            });
        }
        out.push(t);
    }

    out
}

/// The scalar block loop of `inter_pred::luma_mc_inner`, on the scalar row kernels.
#[allow(clippy::too_many_arguments)]
fn ref_luma_mc(
    ref_y: &[u8],
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    fx: i32,
    fy: i32,
    output: &mut [u8],
) {
    let row = |dy: isize, dx: isize, len: usize| -> &[u8] {
        let off = (y as isize + dy) as usize * stride + (x as isize + dx) as usize;
        &ref_y[off..off + len]
    };
    let vrows = |dx: isize, dy_base: isize, len: usize| -> [&[u8]; 6] {
        [
            row(dy_base - 2, dx, len),
            row(dy_base - 1, dx, len),
            row(dy_base, dx, len),
            row(dy_base + 1, dx, len),
            row(dy_base + 2, dx, len),
            row(dy_base + 3, dx, len),
        ]
    };
    for r in 0..h {
        let ri = r as isize;
        let o = &mut output[r * w..];
        match (fx, fy) {
            (0, 0) => o[..w].copy_from_slice(row(ri, 0, w)),
            (2, 0) => s::row_half_pel_h(row(ri, -2, w + 5), o, w),
            (0, 2) => s::row_half_pel_v(vrows(0, ri, w), o, w),
            (2, 2) => s::row_half_pel_hv(vrows(-2, ri, w + 5), o, w),
            (1, 0) => s::row_avg_int_h(row(ri, 0, w), row(ri, -2, w + 5), o, w),
            (3, 0) => s::row_avg_h_int(row(ri, -2, w + 5), row(ri, 1, w), o, w),
            (0, 1) => s::row_avg_int_v(row(ri, 0, w), vrows(0, ri, w), o, w),
            (0, 3) => s::row_avg_int_v(row(ri + 1, 0, w), vrows(0, ri, w), o, w),
            (2, 1) => s::row_avg_h_hv(row(ri, -2, w + 5), vrows(-2, ri, w + 5), o, w),
            (2, 3) => s::row_avg_h_hv(row(ri + 1, -2, w + 5), vrows(-2, ri, w + 5), o, w),
            (1, 2) => s::row_avg_v_hv(vrows(0, ri, w), vrows(-2, ri, w + 5), o, w),
            (3, 2) => s::row_avg_v_hv(vrows(1, ri, w), vrows(-2, ri, w + 5), o, w),
            (1, 1) => s::row_avg_h_v(row(ri, -2, w + 5), vrows(0, ri, w), o, w),
            (3, 1) => s::row_avg_h_v(row(ri, -2, w + 5), vrows(1, ri, w), o, w),
            (1, 3) => s::row_avg_h_v(row(ri + 1, -2, w + 5), vrows(0, ri, w), o, w),
            _ => s::row_avg_h_v(row(ri + 1, -2, w + 5), vrows(1, ri, w), o, w),
        }
    }
}

/// Summary line per kernel; returns the total number of failures.
pub fn report(tallies: &[Tally], text: &mut String) -> u64 {
    let mut fails = 0;
    for t in tallies {
        text.push_str(&format!(
            "{:<28} cases={:<9} fails={}{}\n",
            t.name,
            t.cases,
            t.fails,
            if t.first.is_empty() {
                String::new()
            } else {
                format!("  first: {}", t.first)
            }
        ));
        fails += t.fails;
    }
    fails
}
