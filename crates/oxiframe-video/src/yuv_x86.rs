//! x86-64-Kern für die YUV→RGB-Tabellenumrechnung (`yuv.rs`, nur 8-Bit-Luma): bitgleich zum
//! Tabellenpfad, aber mit Ganzzahl-Arithmetik statt Tabellen.
//!
//! Die Tabellen des Skalarpfads sind linear: `clip[i] = clamp((K + i * cy) >> 16)` mit `K` fest und
//! `i = Chroma-Anteil + Luma`, und die Chroma-Anteile sind `c0 + ((u * inc) >> 16)`. Weil
//! `(K + (c + l) * cy) = (K + c * cy) + l * cy` in Ganzzahlen exakt ist, genügt je Pixel eine
//! Multiplikation (`l * cy`) und je Kanal eine Addition, ein Schieben und das Sättigen beim Packen
//! (`packssdw`/`packuswb` entsprechen `clamp(0, 255)`). Alles in `i32` ohne Überlauf (die Grenzen prüft
//! [`Params::new`]; sonst gibt es keinen SIMD-Pfad). Voraussetzung: SSSE3 und SSE4.1 zur Laufzeit.

use core::arch::x86_64::*;

/// Parameter in `i32`, aus den Tabellen des Skalarpfads abgeleitet.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Params {
    /// Steigung der Ergebnistabelle (`cy`).
    cy: i32,
    /// `K = Anfang der Tabelle + 0x8000` (Index 0 enthält schon den Rand `HEAD`).
    k: i32,
    /// Chroma-Steigungen (nach der Division durch `cy`).
    crv: i32,
    cbu: i32,
    cgu: i32,
    cgv: i32,
    /// Chroma-Grundwerte (`y_offset - (inc >> 9)`; für Grün die Summe beider Tabellen).
    r0: i32,
    b0: i32,
    g0: i32,
}

impl Params {
    /// `None`, wenn irgendeine Zwischengröße nicht sicher in `i32` passt.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        cy: i64,
        base0: i64,
        y_offset: i64,
        crv: i64,
        cbu: i64,
        cgu: i64,
        cgv: i64,
        table_len: i64,
    ) -> Option<Self> {
        let r0 = y_offset - (crv >> 9);
        let b0 = y_offset - (cbu >> 9);
        let g0 = y_offset - (cgu >> 9) - (cgv >> 9);
        let k = base0 + 0x8000;
        // Schranken: Chroma-Produkte, Index mal Steigung (Index höchstens `table_len`, mit Reserve).
        let prod = [crv, cbu, cgu, cgv].map(|c| c.abs() * 255);
        let idx = table_len + 4096;
        let bound = k.abs() + (idx + 1024) * cy.abs();
        let ok = cy > 0
            && prod.iter().all(|&p| p < (1 << 28))
            && bound < (1 << 30)
            && [r0, b0, g0].iter().all(|&c| c.abs() < 4096);
        if !ok {
            return None;
        }
        Some(Self {
            cy: cy as i32,
            k: k as i32,
            crv: crv as i32,
            cbu: cbu as i32,
            cgu: cgu as i32,
            cgv: cgv as i32,
            r0: r0 as i32,
            b0: b0 as i32,
            g0: g0 as i32,
        })
    }
}

/// Byte-Masken (`pshufb`) für das Verschachteln von 16 R-, G- und B-Bytes zu 48 Bytes RGB24:
/// `MASKS[j][c]` liefert für Ausgabevektor `j` die Bytes des Kanals `c` (Rest `0x80` = Null).
const MASKS: [[[u8; 16]; 3]; 3] = {
    let mut m = [[[0x80u8; 16]; 3]; 3];
    let mut j = 0;
    while j < 3 {
        let mut b = 0;
        while b < 16 {
            let k = 16 * j + b;
            m[j][k % 3][b] = (k / 3) as u8;
            b += 1;
        }
        j += 1;
    }
    m
};

/// Rechnet von Paar `0` an so viele ganze Blöcke zu je 8 Paaren (16 Pixel) einer Zeile um, wie
/// passen; gibt die Zahl der erledigten Paare zurück. `rgb_row` hat `6 * pairs` Bytes oder mehr,
/// `luma_row` mindestens `2 * pairs`, die Chroma-Zeilen mindestens `pairs`.
///
/// # Safety
/// SSSE3 und SSE4.1 müssen vorhanden sein.
#[target_feature(enable = "ssse3,sse4.1")]
pub(crate) unsafe fn convert_row(
    p: &Params,
    pairs: usize,
    luma_row: &[u8],
    u_row: &[u8],
    v_row: &[u8],
    rgb_row: &mut [u8],
) -> usize {
    let blocks = pairs / 8;
    assert!(luma_row.len() >= 2 * pairs && u_row.len() >= pairs && v_row.len() >= pairs);
    assert!(rgb_row.len() >= 6 * pairs);
    let (cy, k) = (_mm_set1_epi32(p.cy), _mm_set1_epi32(p.k));
    let masks: [[__m128i; 3]; 3] = MASKS.map(|r| {
        // SAFETY: jede Maske hat 16 Bytes.
        r.map(|m| unsafe { _mm_loadu_si128(m.as_ptr().cast()) })
    });
    for blk in 0..blocks {
        let cx = 8 * blk;
        let (lp, up, vp) = (
            luma_row[2 * cx..2 * cx + 16].as_ptr(),
            u_row[cx..cx + 8].as_ptr(),
            v_row[cx..cx + 8].as_ptr(),
        );
        let op = rgb_row[6 * cx..6 * cx + 48].as_mut_ptr();
        // SAFETY: die Teilstücke oben haben genau 16, 8, 8 und 48 Bytes; SSE4.1 ist laut
        // Vorbedingung vorhanden.
        unsafe {
            let ub = _mm_loadl_epi64(up.cast());
            let vb = _mm_loadl_epi64(vp.cast());
            // Chroma-Anteile je Paar (8 Paare in zwei Vierergruppen), skaliert mit `cy`, plus K.
            let term = |x: __m128i, inc: i32, c0: i32| {
                let t = _mm_add_epi32(
                    _mm_srai_epi32::<16>(_mm_mullo_epi32(x, _mm_set1_epi32(inc))),
                    _mm_set1_epi32(c0),
                );
                _mm_add_epi32(_mm_mullo_epi32(t, cy), k)
            };
            let mut ch = [[_mm_setzero_si128(); 4]; 3]; // [Kanal][Pixelvektor]
            for half in 0..2 {
                let (uu, vv) = if half == 0 {
                    (_mm_cvtepu8_epi32(ub), _mm_cvtepu8_epi32(vb))
                } else {
                    (
                        _mm_cvtepu8_epi32(_mm_srli_si128::<4>(ub)),
                        _mm_cvtepu8_epi32(_mm_srli_si128::<4>(vb)),
                    )
                };
                let cr = term(vv, p.crv, p.r0);
                let cb = term(uu, p.cbu, p.b0);
                // Grün: beide Anteile einzeln geschoben, dann Summe.
                let g_u = _mm_srai_epi32::<16>(_mm_mullo_epi32(uu, _mm_set1_epi32(p.cgu)));
                let g_v = _mm_srai_epi32::<16>(_mm_mullo_epi32(vv, _mm_set1_epi32(p.cgv)));
                let tg = _mm_add_epi32(_mm_add_epi32(g_u, g_v), _mm_set1_epi32(p.g0));
                let cg = _mm_add_epi32(_mm_mullo_epi32(tg, cy), k);
                for (c, v) in [cr, cg, cb].into_iter().enumerate() {
                    ch[c][2 * half] = _mm_unpacklo_epi32(v, v);
                    ch[c][2 * half + 1] = _mm_unpackhi_epi32(v, v);
                }
            }
            let lb = _mm_loadu_si128(lp.cast());
            let mut lcy = [_mm_setzero_si128(); 4];
            for (j, l) in lcy.iter_mut().enumerate() {
                let piece = match j {
                    0 => lb,
                    1 => _mm_srli_si128::<4>(lb),
                    2 => _mm_srli_si128::<8>(lb),
                    _ => _mm_srli_si128::<12>(lb),
                };
                *l = _mm_mullo_epi32(_mm_cvtepu8_epi32(piece), cy);
            }
            let mut planes = [_mm_setzero_si128(); 3];
            for c in 0..3 {
                let s = |j: usize| _mm_srai_epi32::<16>(_mm_add_epi32(ch[c][j], lcy[j]));
                planes[c] =
                    _mm_packus_epi16(_mm_packs_epi32(s(0), s(1)), _mm_packs_epi32(s(2), s(3)));
            }
            for (j, m) in masks.iter().enumerate() {
                let o = _mm_or_si128(
                    _mm_or_si128(
                        _mm_shuffle_epi8(planes[0], m[0]),
                        _mm_shuffle_epi8(planes[1], m[1]),
                    ),
                    _mm_shuffle_epi8(planes[2], m[2]),
                );
                _mm_storeu_si128(op.add(16 * j).cast(), o);
            }
        }
    }
    8 * blocks
}
