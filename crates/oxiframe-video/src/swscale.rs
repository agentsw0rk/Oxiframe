//! Allgemeiner Skalierer von `swscale` (ffmpeg 8.1.2, reiner C-Pfad) für genau die Fälle, in denen
//! die CLI nicht den Tabellenkonverter von `yuv.rs` nimmt (Etappe 4).
//!
//! Wann ffmpeg den allgemeinen Pfad nimmt (`swscale_unscaled.c`, Zeile 2414): der Sonderkonverter
//! `yuv2rgb_c_24_rgb` nur bei `yuv420p`/`yuv422p` **8 Bit** und **gerader** Ausgabehöhe. Alles andere
//! läuft über `ff_swscale` mit Horizontal- und Vertikalfilter:
//!
//! * ungerade Höhe (8 Bit 4:2:0): Chroma von `ceil(h/2)` auf `h` Zeilen, Luma 1:1;
//! * 4:2:0 mit 10 Bit: Chroma von `h/2` auf `h` Zeilen, Luma 1:1; bei 4:2:2 mit 10 Bit ist die
//!   Chroma-Ausgabehöhe gleich der Eingabehöhe, der Vertikalfilter hat eine Stufe mit Koeffizient 4096 und ist
//!   die Identität; deshalb ist 4:2:2/10 Bit im Ergebnis gleich „auf 8 Bit runden, dann Tabelle“
//!   (`yuv.rs`, `decoder.rs`);
//! * ungerade Breite: `SWS_FULL_CHR_H_INT` (`utils.c`, „Forcing full internal H chroma due to odd output
//!   size“): Chroma auch horizontal von `ceil(w/2)` auf `w` Spalten gefiltert und ein anderer
//!   Ausgabewandler (`yuv2rgb24_full_X_c`, Festkomma statt Tabellen).
//!
//! Nachgebaut ist die Kette des C-Pfads:
//!
//! 1. `initFilter` (`utils.c`) mit `SWS_LANCZOS` (die CLI ruft `scale=iw:ih:flags=lanczos`), Parameter
//!    Standard (`p = 3`, Filtergröße `1 + 6`), Chroma-Position „Mitte“ (`vf_scale` setzt die Chroma-Lage des
//!    Eingangs immer auf „unbekannt“, `graph.c` macht daraus 128/256): Quell- und Zielposition sind
//!    gleich, deshalb gilt die Filtermitte `(dstPos·inc)>>7 − (srcPos·0x10000)>>7`;
//! 2. horizontale Skalierung (`hScale8To15_c`/`hScale16To15_c`, 15-Bit-Zwischenwerte; ohne Filter bloß
//!    `Probe << 7` bzw. `<< 5`);
//! 3. vertikale Skalierung und Ausgabe in einem Schritt (`yuv2rgb24_X_c` mit Tabellen bzw.
//!    `yuv2rgb24_full_X_c`): `(1<<18 + Σ Zeile·Koeffizient) >> 19`, Klemmung nur über die Tabellen.
//!
//! **Keine libm.** `initFilter` rechnet die Lanczos-Koeffizienten in `double` mit `sin`. Die Filter
//! hängen von Quell- und Zielgröße ab (bei 359 Zeilen hat jede Zeile eine eigene Phase), eine Tabelle
//! je Fall ist also nicht möglich. [`sin_det`] rechnet `sin` in Doppel-Doppel-Genauigkeit (etwa 100 Bit,
//! deterministisch, nur `+ − × ÷` auf `f64`) und rundet am Ende auf `f64`: das Ergebnis ist das auf
//! `f64` gerundete wahre `sin`. glibc liefert dasselbe bis auf seltene Ausnahmen (Fehlergrenze 0,55 ULP).
//! Dass das für die **fertigen Filter** keinen Unterschied macht, belegt der Test
//! `filters_equal_glibc_sin` für alle Größen bis [`MAX_DIM`] (Koeffizienten, Positionen, Größe), und die
//! Gleichheit der Bilder zu ffmpeg die Tests in `tests/video_swscale.rs`.

use crate::yuv::{HEAD, YuvToRgb};

/// Größte Kantenlänge, für die der Nachbau belegt ist (Filter gleich denen mit glibc-`sin`, siehe Test).
pub const MAX_DIM: usize = 4320;

// ------------------------------------------------------------------------------------------------
// sin in Doppel-Doppel-Genauigkeit
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Dd {
    hi: f64,
    lo: f64,
}

fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let bb = s - a;
    (s, (a - (s - bb)) + (b - bb))
}

fn quick_two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    (s, b - (s - a))
}

fn split(a: f64) -> (f64, f64) {
    let t = 134217729.0 * a;
    let hi = t - (t - a);
    (hi, a - hi)
}

fn two_prod(a: f64, b: f64) -> (f64, f64) {
    let p = a * b;
    let (ah, al) = split(a);
    let (bh, bl) = split(b);
    (p, ((ah * bh - p) + ah * bl + al * bh) + al * bl)
}

fn dd_add(a: Dd, b: Dd) -> Dd {
    let (s, e) = two_sum(a.hi, b.hi);
    let (t, f) = two_sum(a.lo, b.lo);
    let (s, e) = quick_two_sum(s, e + t);
    let (hi, lo) = quick_two_sum(s, e + f);
    Dd { hi, lo }
}

fn dd_mul(a: Dd, b: Dd) -> Dd {
    let (p, e) = two_prod(a.hi, b.hi);
    let (hi, lo) = quick_two_sum(p, e + (a.hi * b.lo + a.lo * b.hi));
    Dd { hi, lo }
}

fn dd_div_f(a: Dd, b: f64) -> Dd {
    let q1 = a.hi / b;
    let (p, e) = two_prod(q1, b);
    let (s, f) = two_sum(a.hi, -p);
    let q2 = (s + (f - e + a.lo)) / b;
    let (hi, lo) = quick_two_sum(q1, q2);
    Dd { hi, lo }
}

/// `π/2` in vier Stücken (fdlibm, `e_rem_pio2.c`): je 33 Bit, damit `n·pio2_k` für kleines `n` exakt ist.
const PIO2_1: f64 = f64::from_bits(0x3FF921FB54400000);
const PIO2_2: f64 = f64::from_bits(0x3DD0B4611A600000);
const PIO2_3: f64 = f64::from_bits(0x3BA3198A2E000000);
const PIO2_3T: f64 = f64::from_bits(0x397B839A252049C1);

/// `sin(x)` für `0 ≤ x < 2^20`, auf `f64` gerundet; nur `+ − × ÷`, auf jedem Ziel gleich.
pub fn sin_det(x: f64) -> f64 {
    if x < 0.0 {
        return -sin_det(-x);
    }
    if x.is_nan() || x >= 1048576.0 {
        return f64::NAN;
    }
    let n = (x * core::f64::consts::FRAC_2_PI + 0.5).floor();
    // r = x − n·π/2 in Doppel-Doppel (die ersten Produkte sind exakt).
    let (s, e) = two_sum(x, -(n * PIO2_1));
    let mut r = Dd { hi: s, lo: e };
    r = dd_add(
        r,
        Dd {
            hi: -(n * PIO2_2),
            lo: 0.0,
        },
    );
    r = dd_add(
        r,
        Dd {
            hi: -(n * PIO2_3),
            lo: 0.0,
        },
    );
    let (p, pe) = two_prod(n, PIO2_3T);
    r = dd_add(r, Dd { hi: -p, lo: -pe });
    let r2 = dd_mul(r, r);
    let one = Dd { hi: 1.0, lo: 0.0 };
    let neg = |a: Dd| Dd {
        hi: -a.hi,
        lo: -a.lo,
    };
    let q = (n as i64) & 3;
    let out = if q & 1 == 0 {
        // sin r = r · (1 − r²/(2·3) · (1 − r²/(4·5) · …))
        let mut t = one;
        for k in (1..=14).rev() {
            let d = (2 * k * (2 * k + 1)) as f64;
            t = dd_add(one, neg(dd_div_f(dd_mul(r2, t), d)));
        }
        dd_mul(r, t)
    } else {
        // cos r = 1 − r²/(1·2) · (1 − r²/(3·4) · …)
        let mut t = one;
        for k in (1..=14).rev() {
            let d = ((2 * k - 1) * (2 * k)) as f64;
            t = dd_add(one, neg(dd_div_f(dd_mul(r2, t), d)));
        }
        t
    };
    let v = out.hi + out.lo;
    if q >= 2 { -v } else { v }
}

// ------------------------------------------------------------------------------------------------
// initFilter
// ------------------------------------------------------------------------------------------------

/// Ergebnis von `initFilter`: je Zielzeile/-spalte `size` Koeffizienten (Summe `one`) ab Position `pos`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub size: usize,
    pub pos: Vec<i32>,
    pub coef: Vec<i16>,
}

const MAX_REDUCE_CUTOFF: f64 = 0.002;
const PI: f64 = core::f64::consts::PI;

fn rounded_div(a: i64, b: i64) -> i64 {
    (if a >= 0 { a + (b >> 1) } else { a - (b >> 1) }) / b
}

/// `initFilter` aus `utils.c` für `SWS_LANCZOS` (Standardparameter) im C-Pfad (`filterAlign = 1`),
/// ohne Quell-/Zielfilter. `inc`: `((src << 16) + dst/2) / dst`; `one`: 1<<14 (horizontal), 1<<12 (vertikal).
/// `None` bei Größen, die ffmpeg mit einem Zwischenskalierer löst oder ablehnt.
pub fn init_filter(
    inc: i64,
    src_w: i64,
    dst_w: i64,
    one: i64,
    src_pos: i64,
    dst_pos: i64,
    sin: fn(f64) -> f64,
) -> Option<Filter> {
    if src_w < 1 || dst_w < 1 {
        return None;
    }
    let q = src_w / dst_w;
    let log2 = if q == 0 {
        0
    } else {
        63 - q.leading_zeros() as i64
    };
    let fone: i64 = 1i64 << (54 - log2.min(8));
    let dw = dst_w as usize;
    let mut pos = vec![0i32; dw];
    let mut filter_size;
    let mut filter: Vec<i64>;
    if (inc - 0x10000).abs() < 10 && src_pos == dst_pos {
        filter_size = 1usize;
        filter = vec![fone; dw];
        for (i, p) in pos.iter_mut().enumerate() {
            *p = i as i32;
        }
    } else {
        let size_factor = 6i64;
        let mut fs = if inc <= 1 << 16 {
            1 + size_factor
        } else {
            1 + (size_factor * src_w + dst_w - 1) / dst_w
        };
        fs = fs.min(src_w - 2).max(1);
        filter_size = fs as usize;
        filter = vec![0i64; dw * filter_size];
        let mut x_dst_in_src = ((dst_pos * inc) >> 7) - ((src_pos * 0x10000) >> 7);
        for i in 0..dw {
            let xx0 = (x_dst_in_src - (fs - 2) * (1i64 << 16)) / (1 << 17);
            pos[i] = xx0 as i32;
            for j in 0..filter_size {
                let xx = xx0 + j as i64;
                let mut d = ((xx * (1 << 17)) - x_dst_in_src).abs() << 13;
                if inc > 1 << 16 {
                    d = d * dst_w / src_w;
                }
                let floatd = d as f64 * (1.0 / (1i64 << 30) as f64);
                let p = 3.0f64;
                let mut coeff = (if d != 0 {
                    sin(floatd * PI) * sin(floatd * PI / p) / (floatd * floatd * PI * PI / p)
                } else {
                    1.0
                } * fone as f64) as i64;
                if floatd > p {
                    coeff = 0;
                }
                filter[i * filter_size + j] = coeff;
            }
            x_dst_in_src += 2 * inc;
        }
    }

    // Kein Quell-/Zielfilter: filter2 ist filter.
    let filter2_size = filter_size;
    let mut filter2 = filter;
    let mut min_filter_size = 0usize;
    for i in (0..dw).rev() {
        let mut min = filter2_size;
        let mut cut_off = 0i64;
        for _ in 0..filter2_size {
            cut_off += filter2[i * filter2_size].abs();
            if cut_off as f64 > MAX_REDUCE_CUTOFF * fone as f64 {
                break;
            }
            if i < dw - 1 && pos[i] >= pos[i + 1] {
                break;
            }
            for k in 1..filter2_size {
                filter2[i * filter2_size + k - 1] = filter2[i * filter2_size + k];
            }
            filter2[i * filter2_size + filter2_size - 1] = 0;
            pos[i] += 1;
        }
        cut_off = 0;
        for j in (1..filter2_size).rev() {
            cut_off += filter2[i * filter2_size + j].abs();
            if cut_off as f64 > MAX_REDUCE_CUTOFF * fone as f64 {
                break;
            }
            min -= 1;
        }
        min_filter_size = min_filter_size.max(min);
    }
    if min_filter_size == 0 {
        return None;
    }
    filter_size = min_filter_size;
    filter = vec![0i64; dw * filter_size];
    for i in 0..dw {
        for j in 0..filter_size {
            filter[i * filter_size + j] = if j >= filter2_size {
                0
            } else {
                filter2[i * filter2_size + j]
            };
        }
    }
    drop(filter2);

    // Ränder.
    let fs = filter_size as i64;
    for i in 0..dw {
        if pos[i] < 0 {
            for j in 1..filter_size {
                let left = (j as i64 + pos[i] as i64).max(0) as usize;
                let v = filter[i * filter_size + j];
                filter[i * filter_size + left] += v;
                filter[i * filter_size + j] = 0;
            }
            pos[i] = 0;
        }
        if pos[i] as i64 + fs > src_w {
            let shift = pos[i] as i64 + (fs - src_w).min(0);
            let mut acc = 0i64;
            for j in (0..filter_size).rev() {
                if pos[i] as i64 + j as i64 >= src_w {
                    acc += filter[i * filter_size + j];
                    filter[i * filter_size + j] = 0;
                }
            }
            for j in (0..filter_size).rev() {
                filter[i * filter_size + j] = if (j as i64) < shift {
                    0
                } else {
                    filter[i * filter_size + j - shift as usize]
                };
            }
            pos[i] -= shift as i32;
            let at = src_w - 1 - pos[i] as i64;
            if at < 0 || at >= fs {
                return None;
            }
            filter[i * filter_size + at as usize] += acc;
        }
        if pos[i] < 0 || pos[i] as i64 >= src_w {
            return None;
        }
        if pos[i] as i64 + fs > src_w {
            for j in 0..filter_size {
                if pos[i] as i64 + j as i64 >= src_w && filter[i * filter_size + j] != 0 {
                    return None;
                }
            }
        }
    }

    // Normieren.
    let mut coef = vec![0i16; dw * filter_size];
    for i in 0..dw {
        let mut sum: i64 = filter[i * filter_size..(i + 1) * filter_size].iter().sum();
        sum = (sum + one / 2) / one;
        if sum == 0 {
            sum = 1;
        }
        let mut error = 0i64;
        for j in 0..filter_size {
            let v = filter[i * filter_size + j] + error;
            let int_v = rounded_div(v, sum);
            coef[i * filter_size + j] = int_v as i16;
            error = v - int_v * sum;
        }
    }
    Some(Filter {
        size: filter_size,
        pos,
        coef,
    })
}

/// Chroma-Position (`get_local_pos` in `utils.c`): in allen betrachteten Fällen 128. Eingang 4:2:0: `(128 + 128) >> 1`;
/// Eingang ohne Unterabtastung und Ziel RGB: Position nicht gesetzt (−513), `((128 << 0) − 128 + 128) >> 0`.
const CHROMA_POS: i64 = 128;

// ------------------------------------------------------------------------------------------------
// Plan und Umrechnung
// ------------------------------------------------------------------------------------------------

/// Für eine Bildgröße und Unterabtastung vorberechnete Filter des allgemeinen Pfads.
pub struct GeneralPlan {
    width: usize,
    height: usize,
    /// Chroma-Zeilen der Eingabe (`ceil(h/2)` bei 4:2:0, sonst `h`).
    chroma_rows: usize,
    /// Ungerade Breite: `SWS_FULL_CHR_H_INT`, Chroma-Spalten auf `w` gefiltert, anderer Wandler.
    full_chroma: bool,
    vertical: Filter,
    horizontal: Option<Filter>,
}

/// Fehler beim Aufbau des Plans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanError {
    /// Größe oberhalb von [`MAX_DIM`] oder zu klein.
    Size,
    /// ffmpeg nähme hier einen anderen Ausgabepfad (zweistufiger Vertikalfilter) oder einen Zwischenskalierer.
    Path,
}

impl GeneralPlan {
    /// `vsub`: 1 für 4:2:0, 0 für 4:2:2.
    pub fn new(width: usize, height: usize, vsub: u32) -> Result<Self, PlanError> {
        Self::with_sin(width, height, vsub, sin_det)
    }

    pub fn with_sin(
        width: usize,
        height: usize,
        vsub: u32,
        sin: fn(f64) -> f64,
    ) -> Result<Self, PlanError> {
        if !(3..=MAX_DIM).contains(&width) || !(3..=MAX_DIM).contains(&height) {
            return Err(PlanError::Size);
        }
        let chroma_rows = height.div_ceil(1 << vsub);
        let (h, ch) = (height as i64, chroma_rows as i64);
        let inc = ((ch << 16) + (h >> 1)) / h;
        let vertical =
            init_filter(inc, ch, h, 1 << 12, CHROMA_POS, CHROMA_POS, sin).ok_or(PlanError::Path)?;
        // Eine Stufe (4:2:2, Koeffizient 4096): ffmpeg nimmt `yuv2rgb24_1_c`, rechnerisch gleich `_X_c` mit
        // derselben Stufe (`(u+64)>>7` gegen `(1<<18 + u·4096)>>19`). Mehr als zwei Stufen: `yuv2rgb24_X_c`.
        // Genau zwei Stufen nähme ffmpeg `yuv2rgb24_2_c` (Mischung mit `chrAlpha`): nicht nachgebaut.
        if vertical.size == 2 || (vertical.size == 1 && vertical.coef[0] != 4096) {
            return Err(PlanError::Path);
        }
        let full_chroma = width % 2 == 1;
        let horizontal = if full_chroma {
            let (cs, cd) = (width.div_ceil(2) as i64, width as i64);
            let inc = ((cs << 16) + (cd >> 1)) / cd;
            let f = init_filter(inc, cs, cd, 1 << 14, CHROMA_POS, CHROMA_POS, sin)
                .ok_or(PlanError::Path)?;
            Some(f)
        } else {
            None
        };
        Ok(Self {
            width,
            height,
            chroma_rows,
            full_chroma,
            vertical,
            horizontal,
        })
    }

    /// Filter des vertikalen Chroma-Skalierers (für Tests).
    pub fn vertical(&self) -> &Filter {
        &self.vertical
    }

    /// Filter des horizontalen Chroma-Skalierers bei ungerader Breite (für Tests).
    pub fn horizontal(&self) -> Option<&Filter> {
        self.horizontal.as_ref()
    }
}

impl YuvToRgb {
    /// Wandelt ein Bild über den allgemeinen Pfad um. `depth`: 8 oder 10 (Proben als `T`); Ebenen eng
    /// gepackt, Chroma `ceil(w/2)` Spalten und `plan.chroma_rows` Zeilen; `rgb` hat `w·h·3` Bytes.
    pub fn convert_general<T: Copy + Into<i32>>(
        &self,
        plan: &GeneralPlan,
        depth: u8,
        luma: &[T],
        u_plane: &[T],
        v_plane: &[T],
        rgb: &mut [u8],
    ) -> Result<(), &'static str> {
        let (w, h) = (plan.width, plan.height);
        let cw = w.div_ceil(2);
        let cr = plan.chroma_rows;
        if !(depth == 8 || depth == 10)
            || luma.len() != w * h
            || u_plane.len() != cw * cr
            || v_plane.len() != cw * cr
            || rgb.len() != w * h * 3
        {
            return Err("falsche Puffergrößen für die YUV-Umrechnung");
        }
        // Horizontal: 15-Bit-Chroma-Ebenen (`hScale8To15_c`/`hScale16To15_c`).
        let out_cw = if plan.full_chroma { w } else { cw };
        let sh = depth as u32 - 1;
        let scale = |plane: &[T]| -> Vec<i16> {
            let mut out = vec![0i16; out_cw * cr];
            match &plan.horizontal {
                None => {
                    for (o, &s) in out.iter_mut().zip(plane) {
                        let s: i32 = s.into();
                        *o = (s << (15 - depth as u32)) as i16;
                    }
                }
                Some(f) => {
                    for (row, o) in plane.chunks_exact(cw).zip(out.chunks_exact_mut(out_cw)) {
                        for (x, o) in o.iter_mut().enumerate() {
                            let p = f.pos[x] as usize;
                            let mut val = 0i32;
                            for j in 0..f.size {
                                let s: i32 = row[p + j].into();
                                val += s * f.coef[x * f.size + j] as i32;
                            }
                            // `val >> 7` (8 Bit) bzw. `val >> (Tiefe − 1)` (10 Bit), nach oben auf 32767 begrenzt.
                            *o = (val >> sh).min(32767) as i16;
                        }
                    }
                }
            }
            out
        };
        let (cu, cv) = (scale(u_plane), scale(v_plane));

        let vf = &plan.vertical;
        let mut us = vec![0i32; out_cw];
        let mut vs = vec![0i32; out_cw];
        for y in 0..h {
            let first = vf.pos[y] as usize;
            let coefs = &vf.coef[y * vf.size..(y + 1) * vf.size];
            let (init, shift) = if plan.full_chroma {
                ((1i32 << 9).wrapping_sub(128 << 19), 10)
            } else {
                (1i32 << 18, 19)
            };
            us.fill(init);
            vs.fill(init);
            for (j, &c) in coefs.iter().enumerate() {
                let c = c as i32;
                let row = (first + j) * out_cw;
                for (a, &s) in us.iter_mut().zip(&cu[row..row + out_cw]) {
                    *a = a.wrapping_add((s as i32).wrapping_mul(c));
                }
                for (a, &s) in vs.iter_mut().zip(&cv[row..row + out_cw]) {
                    *a = a.wrapping_add((s as i32).wrapping_mul(c));
                }
            }
            let luma_row = &luma[y * w..(y + 1) * w];
            let out = &mut rgb[y * w * 3..(y + 1) * w * 3];
            if plan.full_chroma {
                for (x, (&l, o)) in luma_row.iter().zip(out.as_chunks_mut::<3>().0).enumerate() {
                    let l15 = (Into::<i32>::into(l)) << (15 - depth as u32);
                    // Y: (1<<9 + l15·4096) >> 10 (Luma-Filter: eine Stufe mit 4096).
                    let yv = (1i32 << 9).wrapping_add(l15.wrapping_mul(4096)) >> 10;
                    let (u, v) = (us[x] >> shift, vs[x] >> shift);
                    self.write_full(yv, u, v, o);
                }
            } else {
                for (cx, (&u, &v)) in us.iter().zip(&vs).enumerate() {
                    let (u, v) = (u >> shift, v >> shift);
                    let ui = (u + HEAD as i32).clamp(0, 255 + 2 * HEAD as i32) as usize;
                    let vi = (v + HEAD as i32).clamp(0, 255 + 2 * HEAD as i32) as usize;
                    let (r, g, b) = (self.rv[vi], self.gu[ui] + self.gv[vi], self.bu[ui]);
                    for dx in 0..2 {
                        let x = 2 * cx + dx;
                        let l: i32 = luma_row[x].into();
                        // Y: (1<<18 + l15·4096) >> 19.
                        let yv = ((1i32 << 18)
                            .wrapping_add((l << (15 - depth as u32)).wrapping_mul(4096)))
                            >> 19;
                        let o = &mut out[3 * x..3 * x + 3];
                        o[0] = self.clip[(r + yv) as usize];
                        o[1] = self.clip[(g + yv) as usize];
                        o[2] = self.clip[(b + yv) as usize];
                    }
                }
            }
        }
        Ok(())
    }

    /// `yuv2rgb_write_full` für RGB24 (`output.c`).
    pub(crate) fn write_full(&self, y: i32, u: i32, v: i32, o: &mut [u8]) {
        let yy = (y - self.full.y_offset)
            .wrapping_mul(self.full.y_coeff)
            .wrapping_add(1 << 21);
        let mut r = yy.wrapping_add(v.wrapping_mul(self.full.v2r));
        let mut g = yy
            .wrapping_add(v.wrapping_mul(self.full.v2g))
            .wrapping_add(u.wrapping_mul(self.full.u2g));
        let mut b = yy.wrapping_add(u.wrapping_mul(self.full.u2b));
        if (r | g | b) as u32 & 0xC000_0000 != 0 {
            let clip30 = |a: i32| a.clamp(0, (1 << 30) - 1);
            r = clip30(r);
            g = clip30(g);
            b = clip30(b);
        }
        o[0] = (r >> 22) as u8;
        o[1] = (g >> 22) as u8;
        o[2] = (b >> 22) as u8;
    }
}
