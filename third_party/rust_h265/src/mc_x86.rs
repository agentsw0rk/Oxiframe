//! x86-64-Kerne für die Interpolationsfilter der Bewegungskompensation (`inter_pred.rs`), bitgleich
//! zu den skalaren Schleifen dort (oxiframe, Performance Stufe 2): Ganzzahl-Arithmetik, kein
//! Sättigen an Stellen, an denen die skalare Fassung umläuft.
//!
//! - [`filter_u8`]: 8-Bit-Pixel, Summe in `i16` (genau wie skalar; der Betrag bleibt dank
//!   `MAX_FILTER_ABS_SUM` unter 32767, also sättigt `pmaddubsw` nie). Braucht SSSE3, Laufzeiterkennung.
//! - [`filter_i16`]: zweite Stufe eines 2D-Filters, `i16`-Zwischenwerte, Summe in `i32` (`pmaddwd`, SSE2),
//!   Ergebnis wie skalar `(acc >> shift) as i16` (Abschneiden, nicht Sättigen).
//!
//! Beide verarbeiten nur ganze Gruppen zu 8 Ausgaben und geben deren Zahl zurück; den Rest rechnet
//! der Aufrufer skalar. `selftest` vergleicht beide gegen eine Referenz auf Zufallsdaten.

use core::arch::x86_64::*;

/// Koeffizienten als Byte-Paare (`pmaddubsw`): Byte 0 gehört zum ersten, Byte 1 zum zweiten Pixel.
#[inline(always)]
fn pair_u8(a: i16, b: i16) -> i16 {
    ((a as u8 as u16) | ((b as u8 as u16) << 8)) as i16
}

/// 8-Bit-Pixel: `out[i] = (Σ f[k] * rows[k][i]) >> shift` (i16, wie skalar). Rückgabe: Zahl der
/// fertigen Ausgaben (Vielfaches von 8), 0 ohne SSSE3 oder wenn ein Koeffizient nicht in `i8` passt.
pub(crate) fn filter_u8<const N: usize>(
    out: &mut [i16],
    rows: &[&[u8]; N],
    f: &[i16; N],
    shift: u32,
) -> usize {
    const { assert!(N.is_multiple_of(2)) };
    if !is_x86_feature_detected!("ssse3") || !f.iter().all(|&c| (-128..=127).contains(&c)) {
        return 0;
    }
    let n8 = out.len() / 8 * 8;
    assert!(rows.iter().all(|r| r.len() >= out.len()));
    // SAFETY: SSSE3 erkannt; alle Zugriffe unten liegen unter `n8 <= out.len() <= rows[k].len()`.
    unsafe { filter_u8_ssse3(out, rows, f, shift, n8) };
    n8
}

#[target_feature(enable = "ssse3")]
unsafe fn filter_u8_ssse3<const N: usize>(
    out: &mut [i16],
    rows: &[&[u8]; N],
    f: &[i16; N],
    shift: u32,
    n8: usize,
) {
    let coef: [__m128i; N] = core::array::from_fn(|p| {
        // Nur die Paare `p < N / 2` werden benutzt.
        let (a, b) = if 2 * p + 1 < N {
            (f[2 * p], f[2 * p + 1])
        } else {
            (0, 0)
        };
        _mm_set1_epi16(pair_u8(a, b))
    });
    let sh = _mm_cvtsi32_si128(shift as i32);
    let mut i = 0;
    // 16 Ausgaben je Durchlauf.
    while i + 16 <= n8 {
        let mut lo = _mm_setzero_si128();
        let mut hi = _mm_setzero_si128();
        for p in 0..N / 2 {
            // SAFETY: i + 16 <= n8 <= Länge jeder Zeile.
            let (a, b) = unsafe {
                (
                    _mm_loadu_si128(rows[2 * p].as_ptr().add(i).cast()),
                    _mm_loadu_si128(rows[2 * p + 1].as_ptr().add(i).cast()),
                )
            };
            lo = _mm_add_epi16(lo, _mm_maddubs_epi16(_mm_unpacklo_epi8(a, b), coef[p]));
            hi = _mm_add_epi16(hi, _mm_maddubs_epi16(_mm_unpackhi_epi8(a, b), coef[p]));
        }
        // SAFETY: i + 16 <= n8 <= out.len().
        unsafe {
            _mm_storeu_si128(out.as_mut_ptr().add(i).cast(), _mm_sra_epi16(lo, sh));
            _mm_storeu_si128(out.as_mut_ptr().add(i + 8).cast(), _mm_sra_epi16(hi, sh));
        }
        i += 16;
    }
    if i + 8 <= n8 {
        let mut acc = _mm_setzero_si128();
        for p in 0..N / 2 {
            // SAFETY: i + 8 <= n8 <= Länge jeder Zeile.
            let (a, b) = unsafe {
                (
                    _mm_loadl_epi64(rows[2 * p].as_ptr().add(i).cast()),
                    _mm_loadl_epi64(rows[2 * p + 1].as_ptr().add(i).cast()),
                )
            };
            acc = _mm_add_epi16(acc, _mm_maddubs_epi16(_mm_unpacklo_epi8(a, b), coef[p]));
        }
        // SAFETY: i + 8 <= n8 <= out.len().
        unsafe { _mm_storeu_si128(out.as_mut_ptr().add(i).cast(), _mm_sra_epi16(acc, sh)) };
    }
}

/// `i16`-Zwischenwerte: `out[i] = ((Σ f[k] * rows[k][i]) >> shift) as i16`, Summe in `i32`.
/// Rückgabe: Zahl der fertigen Ausgaben (Vielfaches von 8).
pub(crate) fn filter_i16<const N: usize>(
    out: &mut [i16],
    rows: &[&[i16]; N],
    f: &[i16; N],
    shift: u32,
) -> usize {
    const { assert!(N.is_multiple_of(2)) };
    let n8 = out.len() / 8 * 8;
    assert!(rows.iter().all(|r| r.len() >= out.len()));
    // SAFETY: SSE2 gehört zu x86-64; alle Zugriffe liegen unter `n8 <= out.len() <= rows[k].len()`.
    unsafe {
        let coef: [__m128i; N] = core::array::from_fn(|p| {
            let (a, b) = if 2 * p + 1 < N {
                (f[2 * p], f[2 * p + 1])
            } else {
                (0, 0)
            };
            _mm_set1_epi32(i32::from(a as u16) | (i32::from(b) << 16))
        });
        let sh = _mm_cvtsi32_si128(shift as i32);
        let mut i = 0;
        while i + 8 <= n8 {
            let mut lo = _mm_setzero_si128();
            let mut hi = _mm_setzero_si128();
            for p in 0..N / 2 {
                let a = _mm_loadu_si128(rows[2 * p].as_ptr().add(i).cast());
                let b = _mm_loadu_si128(rows[2 * p + 1].as_ptr().add(i).cast());
                lo = _mm_add_epi32(lo, _mm_madd_epi16(_mm_unpacklo_epi16(a, b), coef[p]));
                hi = _mm_add_epi32(hi, _mm_madd_epi16(_mm_unpackhi_epi16(a, b), coef[p]));
            }
            // `as i16` schneidet ab: erst die oberen 16 Bit durch Vorzeichenerweiterung der unteren
            // ersetzen, dann ohne Sättigung packen.
            let t = |x: __m128i| _mm_srai_epi32::<16>(_mm_slli_epi32::<16>(_mm_sra_epi32(x, sh)));
            _mm_storeu_si128(
                out.as_mut_ptr().add(i).cast(),
                _mm_packs_epi32(t(lo), t(hi)),
            );
            i += 8;
        }
    }
    n8
}

/// Selbsttest: beide Kerne gegen die skalaren Formeln auf Zufallsdaten (alle Breiten 1..=70, N = 8 und 4,
/// die echten Luma- und Chroma-Filter sowie beliebige Koeffizienten im erlaubten Bereich).
#[doc(hidden)]
pub fn selftest(rounds: u64) -> Result<(), String> {
    const LUMA: [[i16; 8]; 3] = [
        [-1, 4, -10, 58, 17, -5, 1, 0],
        [-1, 4, -11, 40, 40, -11, 4, -1],
        [0, 1, -5, 17, 58, -10, 4, -1],
    ];
    let mut s = 0x2545f4914f6cdd1du64;
    let mut next = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    for round in 0..rounds {
        let w = 1 + (next() % 70) as usize;
        let kind = next() % 4;
        let px = |r: u64| -> u8 {
            match kind {
                0 => r as u8,
                1 => [0u8, 255][(r & 1) as usize],
                2 => (r >> 9) as u8 / 8 + 120,
                _ => ((r >> 5) % 3) as u8 * 127,
            }
        };
        // Zwischenwerte (14-Bit-Bereich plus Ausreißer bis zum vollen i16-Bereich).
        let mid = |r: u64| -> i16 {
            match kind {
                0 => (r as i16) >> (r >> 60),
                1 => [i16::MIN, i16::MAX][(r & 1) as usize],
                2 => ((r >> 9) as i16) >> 2,
                _ => (r >> 20) as i16 % 100,
            }
        };
        // Eigene Rechnung für N = 8 und N = 4.
        macro_rules! check {
            ($n:literal, $f:expr) => {{
                let f: [i16; $n] = $f;
                let shift = (next() % 7) as u32;
                let rows8: Vec<Vec<u8>> = (0..$n).map(|_| (0..w + 3).map(|_| px(next())).collect()).collect();
                let rows16: Vec<Vec<i16>> = (0..$n).map(|_| (0..w + 3).map(|_| mid(next())).collect()).collect();
                // 8 Bit: Summe in i16 (umlaufend), Eingaben nur dann, wenn der Betrag der Koeffizienten passt.
                let abs: i32 = f.iter().map(|c| i32::from(c.abs())).sum();
                if abs * 255 <= i16::MAX as i32 {
                    let r: [&[u8]; $n] = core::array::from_fn(|k| &rows8[k][1..]);
                    let mut out = vec![0x5555i16; w];
                    let done = filter_u8(&mut out, &r, &f, shift);
                    if done == 0 && is_x86_feature_detected!("ssse3") && w >= 8 {
                        return Err(format!("filter_u8 hat nichts getan (w={w})"));
                    }
                    for i in 0..done {
                        let mut a = 0i16;
                        for k in 0..$n {
                            a = a.wrapping_add(f[k].wrapping_mul(i16::from(r[k][i])));
                        }
                        if out[i] != a >> shift {
                            return Err(format!("filter_u8 N={} Runde {round} i={i} w={w}: {} statt {}", $n, out[i], a >> shift));
                        }
                    }
                    if out[done..].iter().any(|&v| v != 0x5555) {
                        return Err("filter_u8 schreibt über done hinaus".into());
                    }
                }
                let r: [&[i16]; $n] = core::array::from_fn(|k| &rows16[k][2..]);
                let mut out = vec![0x5555i16; w];
                let done = filter_i16(&mut out, &r, &f, shift);
                for i in 0..done {
                    let mut a = 0i32;
                    for k in 0..$n {
                        a = a.wrapping_add(i32::from(f[k]).wrapping_mul(i32::from(r[k][i])));
                    }
                    if out[i] != (a >> shift) as i16 {
                        return Err(format!("filter_i16 N={} Runde {round} i={i} w={w}: {} statt {}", $n, out[i], (a >> shift) as i16));
                    }
                }
                if out[done..].iter().any(|&v| v != 0x5555) {
                    return Err("filter_i16 schreibt über done hinaus".into());
                }
            }};
        }
        let pick = (next() % 6) as usize;
        let f8: [i16; 8] = if pick < 3 {
            LUMA[pick]
        } else {
            core::array::from_fn(|_| (next() % 41) as i16 - 20)
        };
        check!(8, f8);
        let f4: [i16; 4] = if pick < 3 {
            [[-2, 58, 10, -2], [-4, 54, 16, -2], [-6, 46, 28, -4]][pick]
        } else {
            core::array::from_fn(|_| (next() % 101) as i16 - 50)
        };
        check!(4, f4);
    }
    Ok(())
}
