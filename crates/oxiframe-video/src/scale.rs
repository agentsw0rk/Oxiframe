//! Skalierer von `swscale` (ffmpeg 8.1.2, reiner C-Pfad) für `scale=W:H:flags=lanczos,format=rgb24` mit
//! Größenänderung: ein Schritt YUV → RGB24, bitgleich zu `ffmpeg -cpuflags 0` (Plan-Variante B,
//! `docs/plan-ohne-ffmpeg.md` 1.3). Gleiche Größe bleibt bei [`crate::swscale`] und [`crate::yuv`].
//!
//! Aufbau wie `ff_swscale`:
//!
//! 1. Filter je Richtung und Ebene mit `initFilter` ([`crate::swscale::init_filter`], Lanczos, `p = 3`,
//!    Filtergröße `1 + 6·src/dst` beim Verkleinern, `1 + 6` sonst): Luma horizontal `src_w → dst_w` (14 Bit),
//!    Chroma horizontal `ceil(src_w/2) → ceil(dst_w/2)` (bei ungerader Zielbreite `dst_w`:
//!    `SWS_FULL_CHR_H_INT`), Luma vertikal `src_h → dst_h` (12 Bit), Chroma vertikal `ceil(src_h/2) → dst_h`
//!    (4:2:0) bzw. `src_h → dst_h` (4:2:2). Alle Positionen sind „Mitte“ (128), siehe [`crate::swscale`].
//! 2. Horizontal: `hScale8To15_c`/`hScale16To15_c` (15-Bit-Zwischenwerte je Zeile).
//! 3. Vertikal und Ausgabe in einem Schritt: `yuv2rgb24_X_c` (Tabellen, `(1<<18 + Σ)>>19`) bzw.
//!    `yuv2rgb24_full_X_c` (ungerade Zielbreite). Haben Luma- und Chromafilter beide nur eine Stufe, ist
//!    `yuv2rgb24_1_c` rechnerisch dasselbe. Haben beide genau zwei Stufen, nähme ffmpeg `yuv2rgb24_2_c`
//!    (Mischung ohne Rundungsanteil): nicht nachgebaut, [`ScaleError::Path`].
//!
//! Der Plan hängt nur von den Größen ab und wird einmal je (Quell-, Zielgröße) berechnet; die Umrechnung
//! hat keinen Zustand zwischen Bildern.

use crate::swscale::{Filter, init_filter, sin_det};
use crate::yuv::{HEAD, YuvToRgb};

/// Größte Zielkante (wie `MAX_DIM` der Pipeline-Prüfung).
pub const MAX_DST: usize = 16384;
/// Größte Quellkante, für die die Filter gegen glibc-`sin` geprüft sind (8K).
pub const MAX_SRC: usize = 8192;

/// `MAX_FILTER_SIZE` aus `swscale_internal.h`: hat einer der vier Filter nach dem Kürzen (`min_filter_size` in
/// `initFilter`) mindestens diese Größe, löst `sws_init_context` die Skalierung über zwei Schritte
/// (`RETCODE_USE_CASCADE`). Gemessen: Größe 255 geht direkt, 256 über den Zweischritt.
const MAX_FILTER_SIZE: usize = 256;

/// Fehler beim Aufbau des Plans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleError {
    /// Quelle oder Ziel außerhalb der Grenzen.
    Size,
    /// ffmpeg nähme hier einen Pfad, der nicht nachgebaut ist (zweistufiger Vertikalfilter, Kleinstbild).
    Path,
    /// Zweischritt-Skalierung (Faktor ab etwa 42) mit anderer Farbmatrix als BT.601 oder mit vollem Bereich:
    /// `swscale` wandelt den ersten Schritt über einen RGB-Zwischenschritt, nicht nachgebaut.
    Colorspace,
}

/// Filter eines Schritts (Quelle → Ziel, RGB24 oder `yuv420p`).
struct Stage {
    src_w: usize,
    dst_w: usize,
    dst_h: usize,
    /// Chroma-Spalten und -Zeilen der Quelle.
    cw: usize,
    cr: usize,
    /// Chroma-Spalten und -Zeilen der Zwischenebenen nach dem Horizontalfilter.
    dst_cw: usize,
    h_luma: Filter,
    h_chroma: Filter,
    v_luma: Filter,
    v_chroma: Filter,
}

/// Zweischritt-Lösung bei Faktoren ab etwa 42 (`sws_init_context`, `RETCODE_USE_CASCADE`): erst auf
/// `sqrt(src·dst)` je Kante nach `yuv420p` 8 Bit, dann nach RGB24.
struct Cascade {
    first: Stage,
    second: Stage,
}

enum Kind {
    Direct(Box<Stage>),
    Cascade(Box<Cascade>),
}

/// Für eine (Quell-, Zielgröße) vorberechnete Filter.
pub struct ScalePlan {
    src: (usize, usize),
    dst: (usize, usize),
    vsub: u32,
    kind: Kind,
}

fn inc(src: usize, dst: usize) -> i64 {
    (((src as i64) << 16) + (dst as i64 >> 1)) / dst as i64
}

fn isqrt(n: u64) -> u64 {
    let mut r = (n as f64).sqrt() as u64;
    while r * r > n {
        r -= 1;
    }
    while (r + 1) * (r + 1) <= n {
        r += 1;
    }
    r
}

impl Stage {
    /// `dst_cw`: Chroma-Spalten des Ergebnisses dieses Schritts.
    fn new(
        (src_w, src_h): (usize, usize),
        vsub: u32,
        (dst_w, dst_h): (usize, usize),
        dst_cw: usize,
        dst_cr: usize,
        sin: fn(f64) -> f64,
    ) -> Result<Self, ScaleError> {
        let cw = src_w.div_ceil(2);
        let cr = src_h.div_ceil(1 << vsub);
        let make = |s: usize, d: usize, one: i64| {
            init_filter(inc(s, d), s as i64, d as i64, one, 128, 128, sin).ok_or(ScaleError::Path)
        };
        let h_luma = make(src_w, dst_w, 1 << 14)?;
        let h_chroma = make(cw, dst_cw, 1 << 14)?;
        let v_luma = make(src_h, dst_h, 1 << 12)?;
        let v_chroma = make(cr, dst_cr, 1 << 12)?;
        Ok(Self {
            src_w,
            dst_w,
            dst_h,
            cw,
            cr,
            dst_cw,
            h_luma,
            h_chroma,
            v_luma,
            v_chroma,
        })
    }

    /// Hat einer der Filter die Größe, ab der ffmpeg den Zweischritt nimmt?
    fn too_big(&self) -> bool {
        [&self.h_luma, &self.h_chroma, &self.v_luma, &self.v_chroma]
            .iter()
            .any(|f| f.size >= MAX_FILTER_SIZE)
    }
}

impl ScalePlan {
    /// `vsub`: 1 für 4:2:0, 0 für 4:2:2. Bei gleicher Größe nehmen die Aufrufer die bestehenden Pfade
    /// (`yuv.rs`, `swscale.rs`): ffmpeg nimmt dort den Sonderkonverter, nicht diesen Skalierer.
    pub fn new(
        src: (usize, usize),
        vsub: u32,
        dst: (usize, usize),
        converter: &YuvToRgb,
    ) -> Result<Self, ScaleError> {
        Self::with_sin(src, vsub, dst, converter, sin_det)
    }

    pub fn with_sin(
        src: (usize, usize),
        vsub: u32,
        dst: (usize, usize),
        converter: &YuvToRgb,
        sin: fn(f64) -> f64,
    ) -> Result<Self, ScaleError> {
        if !(1..=MAX_SRC).contains(&src.0)
            || !(1..=MAX_SRC).contains(&src.1)
            || !(1..=MAX_DST).contains(&dst.0)
            || !(1..=MAX_DST).contains(&dst.1)
        {
            return Err(ScaleError::Size);
        }
        // Ziel RGB24: Chroma-Zwischenebene halbe Breite (ungerade Zielbreite: volle, `SWS_FULL_CHR_H_INT`),
        // volle Höhe.
        let dst_cw = if dst.0 % 2 == 1 { dst.0 } else { dst.0 / 2 };
        let direct = Stage::new(src, vsub, dst, dst_cw, dst.1, sin)?;
        let kind = if direct.too_big() {
            if (src.0 as u64) * (src.1 as u64) <= 4 * (dst.0 as u64) * (dst.1 as u64) {
                return Err(ScaleError::Path);
            }
            let tmp = (
                isqrt(src.0 as u64 * dst.0 as u64) as usize,
                isqrt(src.1 as u64 * dst.1 as u64) as usize,
            );
            if tmp.0 == 0 || tmp.1 == 0 {
                return Err(ScaleError::Path);
            }
            if !converter.cascade_ok {
                return Err(ScaleError::Colorspace);
            }
            let (tcw, tcr) = (tmp.0.div_ceil(2), tmp.1.div_ceil(2));
            let first = Stage::new(src, vsub, tmp, tcw, tcr, sin)?;
            let second = Stage::new(tmp, 1, dst, dst_cw, dst.1, sin)?;
            // Jeder Schritt muss selbst ohne Zweischritt gehen.
            if first.too_big() || second.too_big() {
                return Err(ScaleError::Path);
            }
            check_output(&second)?;
            Kind::Cascade(Box::new(Cascade { first, second }))
        } else {
            check_output(&direct)?;
            Kind::Direct(Box::new(direct))
        };
        Ok(Self {
            src,
            dst,
            vsub,
            kind,
        })
    }

    /// Größe der Quelle.
    pub fn src(&self) -> (usize, usize) {
        self.src
    }

    /// Größe des Ergebnisses.
    pub fn dst(&self) -> (usize, usize) {
        self.dst
    }

    /// Chroma-Zeilen der Quelle.
    pub fn chroma_rows(&self) -> usize {
        self.src.1.div_ceil(1 << self.vsub)
    }

    /// Läuft die Skalierung über den Zweischritt?
    pub fn is_cascade(&self) -> bool {
        matches!(self.kind, Kind::Cascade(_))
    }
}

/// Zwei Stufen in beiden Vertikalfiltern: ffmpeg nähme `yuv2rgb24_2_c`, nicht nachgebaut.
fn check_output(s: &Stage) -> Result<(), ScaleError> {
    if s.v_luma.size == 2 && s.v_chroma.size == 2 {
        return Err(ScaleError::Path);
    }
    Ok(())
}

/// `ff_dither_8x8_128` (`swscale.c`).
const DITHER: [[u8; 8]; 8] = [
    [36, 68, 60, 92, 34, 66, 58, 90],
    [100, 4, 124, 28, 98, 2, 122, 26],
    [52, 84, 44, 76, 50, 82, 42, 74],
    [116, 20, 108, 12, 114, 18, 106, 10],
    [32, 64, 56, 88, 38, 70, 62, 94],
    [96, 0, 120, 24, 102, 6, 126, 30],
    [48, 80, 40, 72, 54, 86, 46, 78],
    [112, 16, 104, 8, 118, 22, 110, 14],
];

/// `hScale8To15_c`/`hScale16To15_c` über alle Zeilen einer Ebene.
fn h_scale<T: Copy + Into<i32>>(plane: &[T], row_len: usize, f: &Filter, sh: u32) -> Vec<i16> {
    let out_len = f.pos.len();
    let rows = plane.len() / row_len;
    let mut out = vec![0i16; rows * out_len];
    for (row, o) in plane
        .chunks_exact(row_len)
        .zip(out.chunks_exact_mut(out_len))
    {
        for (x, o) in o.iter_mut().enumerate() {
            let p = f.pos[x] as usize;
            let taps = &row[p..p + f.size];
            let coefs = &f.coef[x * f.size..(x + 1) * f.size];
            let mut val = 0i32;
            for (&s, &c) in taps.iter().zip(coefs) {
                val = val.wrapping_add(Into::<i32>::into(s).wrapping_mul(c as i32));
            }
            *o = (val >> sh).min(32767) as i16;
        }
    }
    out
}

/// Σ Zeile·Koeffizient einer Zielzeile (Ausgangswert `init`) in `acc`.
fn v_sum(acc: &mut [i32], plane: &[i16], row_len: usize, f: &Filter, y: usize, init: i32) {
    acc.fill(init);
    let first = f.pos[y] as usize;
    for (j, &c) in f.coef[y * f.size..(y + 1) * f.size].iter().enumerate() {
        let c = c as i32;
        let row = &plane[(first + j) * row_len..(first + j + 1) * row_len];
        for (a, &s) in acc.iter_mut().zip(row) {
            *a = a.wrapping_add((s as i32).wrapping_mul(c));
        }
    }
}

/// Erster Schritt des Zweischritts: Ebenen nach `yuv420p` 8 Bit (`yuv2planeX_8_c`, Dither nur bei
/// Quellen über 8 Bit, `should_dither` in `ff_swscale`).
fn to_planar_8<T: Copy + Into<i32>>(
    s: &Stage,
    depth: u8,
    luma: &[T],
    u_plane: &[T],
    v_plane: &[T],
) -> [Vec<u8>; 3] {
    let sh = depth as u32 - 1;
    let yl = h_scale(luma, s.src_w, &s.h_luma, sh);
    let cu = h_scale(u_plane, s.cw, &s.h_chroma, sh);
    let cv = h_scale(v_plane, s.cw, &s.h_chroma, sh);
    let dither = depth > 8;
    let flat = [64u8; 8];
    let plane = |src: &[i16], row_len: usize, f: &Filter, rows: usize, v_offset: usize| {
        let mut out = vec![0u8; rows * row_len];
        let mut acc = vec![0i32; row_len];
        for y in 0..rows {
            let d = if dither { &DITHER[y & 7] } else { &flat };
            let first = f.pos[y] as usize;
            for (x, a) in acc.iter_mut().enumerate() {
                *a = (d[(x + v_offset) & 7] as i32) << 12;
            }
            for (j, &c) in f.coef[y * f.size..(y + 1) * f.size].iter().enumerate() {
                let row = &src[(first + j) * row_len..(first + j + 1) * row_len];
                for (a, &sv) in acc.iter_mut().zip(row) {
                    *a = a.wrapping_add((sv as i32).wrapping_mul(c as i32));
                }
            }
            for (o, &a) in out[y * row_len..(y + 1) * row_len].iter_mut().zip(&acc) {
                *o = (a >> 19).clamp(0, 255) as u8;
            }
        }
        out
    };
    [
        plane(&yl, s.dst_w, &s.v_luma, s.dst_h, 0),
        plane(&cu, s.dst_cw, &s.v_chroma, s.dst_h.div_ceil(2), 0),
        plane(
            &cv,
            s.dst_cw,
            &s.v_chroma,
            s.dst_h.div_ceil(2),
            V_DITHER_OFFSET,
        ),
    ]
}

/// Versatz des Dithers für V (`chrDither8`, Offset 3).
const V_DITHER_OFFSET: usize = 3;

impl YuvToRgb {
    /// Skaliert und wandelt ein Bild (`yuv2rgb24_X_c`/`yuv2rgb24_full_X_c`, bei großem Faktor über den
    /// Zwischenschritt `yuv420p`). `depth`: 8 oder 10; die Ebenen sind eng gepackt: Luma `src_w·src_h`,
    /// Chroma `ceil(src_w/2) · plan.chroma_rows()`; `rgb` hat `dst_w·dst_h·3` Bytes.
    pub fn convert_scaled<T: Copy + Into<i32>>(
        &self,
        plan: &ScalePlan,
        depth: u8,
        luma: &[T],
        u_plane: &[T],
        v_plane: &[T],
        rgb: &mut [u8],
    ) -> Result<(), &'static str> {
        let (sw, sh_) = plan.src;
        let (dw, dh) = plan.dst;
        let cr = plan.chroma_rows();
        if !(depth == 8 || depth == 10)
            || luma.len() != sw * sh_
            || u_plane.len() != sw.div_ceil(2) * cr
            || v_plane.len() != sw.div_ceil(2) * cr
            || rgb.len() != dw * dh * 3
        {
            return Err("falsche Puffergrößen für den Skalierer");
        }
        match &plan.kind {
            Kind::Direct(s) => self.stage_to_rgb(s, depth, luma, u_plane, v_plane, rgb),
            Kind::Cascade(c) => {
                let [y, u, v] = to_planar_8(&c.first, depth, luma, u_plane, v_plane);
                self.stage_to_rgb(&c.second, 8, &y, &u, &v, rgb);
            }
        }
        Ok(())
    }

    fn stage_to_rgb<T: Copy + Into<i32>>(
        &self,
        s: &Stage,
        depth: u8,
        luma: &[T],
        u_plane: &[T],
        v_plane: &[T],
        rgb: &mut [u8],
    ) {
        let (dw, dh) = (s.dst_w, s.dst_h);
        let full_chroma = dw % 2 == 1;
        let sh = depth as u32 - 1;
        let yl = h_scale(luma, s.src_w, &s.h_luma, sh);
        let cu = h_scale(u_plane, s.cw, &s.h_chroma, sh);
        let cv = h_scale(v_plane, s.cw, &s.h_chroma, sh);
        let (init_y, init_c, shift) = if full_chroma {
            (1i32 << 9, (1i32 << 9).wrapping_sub(128 << 19), 10)
        } else {
            (1i32 << 18, 1i32 << 18, 19)
        };
        let mut ya = vec![0i32; dw];
        let mut ua = vec![0i32; s.dst_cw];
        let mut va = vec![0i32; s.dst_cw];
        for y in 0..dh {
            v_sum(&mut ya, &yl, dw, &s.v_luma, y, init_y);
            v_sum(&mut ua, &cu, s.dst_cw, &s.v_chroma, y, init_c);
            v_sum(&mut va, &cv, s.dst_cw, &s.v_chroma, y, init_c);
            let out = &mut rgb[y * dw * 3..(y + 1) * dw * 3];
            if full_chroma {
                for (x, o) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    self.write_full(ya[x] >> shift, ua[x] >> shift, va[x] >> shift, o);
                }
            } else {
                for cx in 0..s.dst_cw {
                    let (u, v) = (ua[cx] >> shift, va[cx] >> shift);
                    let ui = (u + HEAD as i32).clamp(0, 255 + 2 * HEAD as i32) as usize;
                    let vi = (v + HEAD as i32).clamp(0, 255 + 2 * HEAD as i32) as usize;
                    let (r, g, b) = (self.rv[vi], self.gu[ui] + self.gv[vi], self.bu[ui]);
                    for dx in 0..2 {
                        let x = 2 * cx + dx;
                        let l = ya[x] >> shift;
                        let o = &mut out[3 * x..3 * x + 3];
                        o[0] = self.clip_at(r + l);
                        o[1] = self.clip_at(g + l);
                        o[2] = self.clip_at(b + l);
                    }
                }
            }
        }
    }

    fn clip_at(&self, i: i32) -> u8 {
        self.clip[(i.max(0) as usize).min(self.clip.len() - 1)]
    }
}

/// Der erste Schritt des Zweischritts allein: skaliert nach `yuv420p` 8 Bit (Ebenen Y, U, V; Chroma
/// `ceil(w/2) × ceil(h/2)`). Für Messungen gegen `scale=W:H:flags=lanczos,format=yuv420p`.
pub fn scale_to_yuv420p<T: Copy + Into<i32>>(
    src: (usize, usize),
    vsub: u32,
    dst: (usize, usize),
    depth: u8,
    luma: &[T],
    u_plane: &[T],
    v_plane: &[T],
) -> Result<[Vec<u8>; 3], ScaleError> {
    if !(1..=MAX_SRC).contains(&src.0)
        || !(1..=MAX_SRC).contains(&src.1)
        || !(1..=MAX_DST).contains(&dst.0)
        || !(1..=MAX_DST).contains(&dst.1)
        || !(depth == 8 || depth == 10)
    {
        return Err(ScaleError::Size);
    }
    let (dcw, dcr) = (dst.0.div_ceil(2), dst.1.div_ceil(2));
    let s = Stage::new(src, vsub, dst, dcw, dcr, sin_det)?;
    if s.too_big() {
        return Err(ScaleError::Path);
    }
    if luma.len() != src.0 * src.1 || u_plane.len() != s.cw * s.cr || v_plane.len() != s.cw * s.cr {
        return Err(ScaleError::Size);
    }
    Ok(to_planar_8(&s, depth, luma, u_plane, v_plane))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yuv::ColorMatrix;

    fn conv() -> YuvToRgb {
        YuvToRgb::new(ColorMatrix::Bt601, false)
    }

    struct Lcg(u32);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
            self.0 >> 8
        }
    }

    fn run8(
        src: (usize, usize),
        vsub: u32,
        dst: (usize, usize),
        y: u8,
        u: u8,
        v: u8,
    ) -> Result<Vec<u8>, ScaleError> {
        let plan = ScalePlan::new(src, vsub, dst, &conv())?;
        let cr = plan.chroma_rows();
        let cw = src.0.div_ceil(2);
        let mut rgb = vec![0u8; dst.0 * dst.1 * 3];
        conv()
            .convert_scaled(
                &plan,
                8,
                &vec![y; src.0 * src.1],
                &vec![u; cw * cr],
                &vec![v; cw * cr],
                &mut rgb,
            )
            .unwrap();
        Ok(rgb)
    }

    #[test]
    fn constant_image_stays_constant() {
        // Verkleinern (auch Zweischritt, Faktor über 42), Vergrößern, ungerade Ziele, 4:2:0 und 4:2:2.
        let cases = [
            ((64, 48), (16, 16)),
            ((640, 360), (224, 224)),
            ((1920, 1080), (16, 16)),
            ((1920, 1080), (17, 15)),
            ((853, 479), (64, 64)),
            ((16, 16), (224, 224)),
            ((5, 3), (33, 17)),
            ((2, 2), (16, 16)),
            ((1, 1), (7, 9)),
            ((100, 60), (100, 61)),
        ];
        for vsub in [0, 1] {
            for (src, dst) in cases {
                for (y, u, v) in [
                    (16, 128, 128),
                    (100, 90, 160),
                    (235, 128, 128),
                    (180, 240, 16),
                ] {
                    let rgb = run8(src, vsub, dst, y, u, v).unwrap_or_else(|e| {
                        panic!("{src:?}->{dst:?} vsub {vsub}: {e:?}");
                    });
                    let first = &rgb[..3];
                    assert!(
                        rgb.as_chunks::<3>().0.iter().all(|p| p == first),
                        "{src:?}->{dst:?} vsub {vsub} ({y},{u},{v}): Bild nicht einfarbig"
                    );
                }
            }
        }
    }

    #[test]
    fn same_size_equals_general_path() {
        // Gleiche Größe: dieselbe Rechnung wie der allgemeine Pfad (`swscale.rs`), wo ffmpeg keinen Sonderkonverter nimmt.
        let mut rng = Lcg(7);
        for (w, h, vsub, depth) in [
            (66usize, 35usize, 1u32, 10u8),
            (64, 35, 1, 8),
            (65, 36, 1, 10),
            (64, 35, 0, 8),
        ] {
            let (cw, cr) = (w.div_ceil(2), h.div_ceil(1 << vsub));
            let max = (1u32 << depth) - 1;
            let mut plane = |n: usize| -> Vec<u16> {
                (0..n).map(|_| (rng.next() % (max + 1)) as u16).collect()
            };
            let (y, u, v) = (plane(w * h), plane(cw * cr), plane(cw * cr));
            let general = crate::swscale::GeneralPlan::new(w, h, vsub).unwrap();
            let mut a = vec![0u8; w * h * 3];
            let mut b = vec![0u8; w * h * 3];
            let c = conv();
            let plan = ScalePlan::new((w, h), vsub, (w, h), &c).unwrap();
            if depth == 8 {
                let f = |p: &[u16]| p.iter().map(|&x| x as u8).collect::<Vec<u8>>();
                c.convert_general(&general, 8, &f(&y), &f(&u), &f(&v), &mut a)
                    .unwrap();
                c.convert_scaled(&plan, 8, &f(&y), &f(&u), &f(&v), &mut b)
                    .unwrap();
            } else {
                c.convert_general(&general, 10, &y, &u, &v, &mut a).unwrap();
                c.convert_scaled(&plan, 10, &y, &u, &v, &mut b).unwrap();
            }
            assert_eq!(a, b, "{w}x{h} vsub {vsub} {depth} Bit");
        }
    }

    #[test]
    fn tiny_sizes_do_not_panic() {
        let mut rng = Lcg(3);
        for vsub in [0, 1] {
            for src in [(1, 1), (2, 1), (1, 2), (2, 2), (3, 3), (5, 1)] {
                for dst in [(1, 1), (2, 2), (5, 5), (16, 16), (31, 7)] {
                    let Ok(plan) = ScalePlan::new(src, vsub, dst, &conv()) else {
                        continue;
                    };
                    let cw = src.0.div_ceil(2);
                    let cr = plan.chroma_rows();
                    let y: Vec<u8> = (0..src.0 * src.1).map(|_| rng.next() as u8).collect();
                    let u: Vec<u8> = (0..cw * cr).map(|_| rng.next() as u8).collect();
                    let v: Vec<u8> = (0..cw * cr).map(|_| rng.next() as u8).collect();
                    let mut rgb = vec![0u8; dst.0 * dst.1 * 3];
                    conv()
                        .convert_scaled(&plan, 8, &y, &u, &v, &mut rgb)
                        .unwrap();
                }
            }
        }
    }

    #[test]
    fn rejects_sizes_and_buffers() {
        let c = conv();
        assert_eq!(
            ScalePlan::new((0, 10), 1, (16, 16), &c).err(),
            Some(ScaleError::Size)
        );
        assert_eq!(
            ScalePlan::new((10, 10), 1, (0, 16), &c).err(),
            Some(ScaleError::Size)
        );
        assert_eq!(
            ScalePlan::new((10, 10), 1, (16, MAX_DST + 1), &c).err(),
            Some(ScaleError::Size)
        );
        assert_eq!(
            ScalePlan::new((MAX_SRC + 1, 10), 1, (16, 16), &c).err(),
            Some(ScaleError::Size)
        );
        let plan = ScalePlan::new((8, 8), 1, (4, 4), &c).unwrap();
        let mut rgb = vec![0u8; 4 * 4 * 3];
        // Falsche Ebenengrößen und Tiefen.
        assert!(
            c.convert_scaled(&plan, 8, &[0u8; 63], &[0u8; 16], &[0u8; 16], &mut rgb)
                .is_err()
        );
        assert!(
            c.convert_scaled(&plan, 9, &[0u8; 64], &[0u8; 16], &[0u8; 16], &mut rgb)
                .is_err()
        );
        assert!(
            c.convert_scaled(&plan, 8, &[0u8; 64], &[0u8; 16], &[0u8; 16], &mut rgb[..10])
                .is_err()
        );
    }

    #[test]
    fn cascade_needs_bt601_limited() {
        // 1920 -> 16: Faktor 120, Zweischritt. Nur BT.601 mit begrenztem Bereich ist nachgebaut.
        for (m, full, ok) in [
            (ColorMatrix::Bt601, false, true),
            (ColorMatrix::Bt601, true, false),
            (ColorMatrix::Bt709, false, false),
        ] {
            let r = ScalePlan::new((1920, 1080), 1, (16, 16), &YuvToRgb::new(m, full));
            assert_eq!(r.is_ok(), ok, "{m:?} full={full}");
            if !ok {
                assert_eq!(r.err(), Some(ScaleError::Colorspace));
            }
        }
        // Ohne Zweischritt hängt es nicht an der Farbe.
        assert!(
            ScalePlan::new(
                (1920, 1080),
                1,
                (64, 64),
                &YuvToRgb::new(ColorMatrix::Bt709, true)
            )
            .is_ok()
        );
        // Genau an der Grenze: Breite 1316 -> 30 direkt, 1317 -> 30 Zweischritt (Filter nach dem Kürzen 255 / 256).
        let direct = ScalePlan::new((1316, 64), 1, (30, 30), &conv()).unwrap();
        let cascade = ScalePlan::new((1317, 64), 1, (30, 30), &conv()).unwrap();
        assert!(!direct.is_cascade() && cascade.is_cascade());
    }

    #[test]
    fn filters_equal_glibc_sin() {
        // Die Filter mit `sin_det` sind dieselben wie mit der `sin` der C-Bibliothek (die ffmpeg benutzt).
        use crate::swscale::init_filter;
        let inc = |s: usize, d: usize| (((s as i64) << 16) + (d as i64 >> 1)) / d as i64;
        let sources = [
            1, 2, 3, 5, 9, 64, 176, 320, 359, 360, 480, 534, 576, 640, 719, 720, 853, 1080, 1279,
            1280, 1440, 1920, 2160, 2560, 3840, 4320, 7680, 8192,
        ];
        let targets = [
            1, 2, 5, 16, 17, 32, 33, 64, 100, 101, 128, 224, 256, 300, 360, 512, 640, 1000,
        ];
        let mut checked = 0;
        let mut pairs: Vec<(usize, usize)> = sources
            .iter()
            .flat_map(|&s| targets.iter().map(move |&d| (s, d)))
            .collect();
        // Dazu Zufallspaare im ganzen Bereich.
        let mut rng = Lcg(99);
        for _ in 0..60 {
            pairs.push((
                1 + rng.next() as usize % MAX_SRC,
                1 + rng.next() as usize % 1100,
            ));
        }
        for (s, d) in pairs {
            let dc = if d % 2 == 1 { d } else { d / 2 };
            for (a, b, one) in [
                (s, d, 1i64 << 14),
                (s.div_ceil(2), dc, 1 << 14),
                (s, d, 1 << 12),
            ] {
                let x = init_filter(inc(a, b), a as i64, b as i64, one, 128, 128, sin_det);
                let y = init_filter(inc(a, b), a as i64, b as i64, one, 128, 128, f64::sin);
                assert_eq!(x, y, "{a}->{b} one={one}");
                checked += 1;
            }
        }
        assert!(checked > 1500);
    }
}
