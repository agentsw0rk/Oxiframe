//! Schneller PDQ-Port, bitgleich zu `pdqhash::generate_pdq_full_size` (Hash und Qualität).
//!
//! Der Ablauf ist der von `pdqhash` 0.1.1 (Graustufen, zwei Jarosz-Box-Filter in beide
//! Richtungen, Dezimieren auf 64 × 64, DCT 64 → 16, Median, Gradienten-Qualität), aber so
//! umgebaut, dass vier (oder acht) unabhängige Zeilen bzw. Spalten gleichzeitig laufen. Jede
//! Lane rechnet exakt dieselben f32-Operationen in derselben Reihenfolge wie die Referenz
//! (kein FMA, keine Umordnung der Summen, keine f64-Zwischenschritte); nur Dinge, die der
//! Aufrufer nie sieht, entfallen:
//!
//! - Die gleitende Summe läuft über die ganze Zeile bzw. Spalte (ihre Rundung hängt am Verlauf),
//!   aber geteilt und gespeichert wird im letzten Filterdurchgang nur an den 64 · 64 Stellen,
//!   die das Dezimieren später liest; der letzte Zeilenfilter schreibt nur 64 Spalten, der
//!   letzte Spaltenfilter rechnet nur diese 64 Spalten.
//! - Base64-Dekodieren und Graustufen sind zusammengelegt ([`hash_base64`]), ohne den RGB-Puffer.
//!
//! Mit `target_feature = "simd128"` auf `wasm32` laufen die Lanes in `v128`, sonst als `[f32; 4]`
//! (bitgleich, nur ohne WASM-SIMD). Der Beleg (Tests, Zufallsbilder, echte Frames) steht in
//! `docs/wasm-kern.md`, Abschnitt 9.

use crate::hash::PdqHash;
use crate::pdq_dct::DCT_BITS;

/// Kleinste Kantenlänge (wie in `pdqhash`).
pub const MIN_DIM: u32 = 5;

const LUMA_R: f32 = 0.299;
const LUMA_G: f32 = 0.587;
const LUMA_B: f32 = 0.114;

/// Kantenlänge des dezimierten Bildes.
const OUT: usize = 64;
/// Vektoren (je 4 Lanes), die ein Filterdurchlauf gleichzeitig verarbeitet.
const N: usize = 4;
/// Lanes je Durchlauf.
const LANES: usize = 4 * N;

const LENGTH_ERROR: &str = "Länge der Pixeldaten passt nicht zu Breite und Höhe";
const BASE64_ERROR: &str = "ungültiges Base64";

// ---------------------------------------------------------------------------------------------
// Vier f32-Lanes: `v128` im WASM-Modul mit SIMD, sonst ein Array. Jede Operation rechnet je Lane
// genau eine IEEE-754-Operation in f32, die Lanes sind unabhängig.

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod lane {
    use core::arch::wasm32::*;

    #[derive(Clone, Copy)]
    pub struct F4(pub v128);

    impl F4 {
        #[inline(always)]
        pub fn splat(x: f32) -> F4 {
            F4(f32x4_splat(x))
        }
        #[inline(always)]
        pub fn add(self, o: F4) -> F4 {
            F4(f32x4_add(self.0, o.0))
        }
        #[inline(always)]
        pub fn sub(self, o: F4) -> F4 {
            F4(f32x4_sub(self.0, o.0))
        }
        #[inline(always)]
        pub fn mul(self, o: F4) -> F4 {
            F4(f32x4_mul(self.0, o.0))
        }
        #[inline(always)]
        pub fn div(self, o: F4) -> F4 {
            F4(f32x4_div(self.0, o.0))
        }
        /// # Safety
        /// `p` muss auf 4 lesbare `f32` zeigen.
        #[inline(always)]
        pub unsafe fn load(p: *const f32) -> F4 {
            F4(unsafe { v128_load(p as *const v128) })
        }
        /// # Safety
        /// `p` muss auf 4 beschreibbare `f32` zeigen.
        #[inline(always)]
        pub unsafe fn store(self, p: *mut f32) {
            unsafe { v128_store(p as *mut v128, self.0) }
        }
        /// Transponiert die 4 × 4-Matrix aus den vier Vektoren (Zeilen).
        #[inline(always)]
        pub fn transpose(m: [F4; 4]) -> [F4; 4] {
            let t0 = i32x4_shuffle::<0, 4, 1, 5>(m[0].0, m[1].0);
            let t1 = i32x4_shuffle::<2, 6, 3, 7>(m[0].0, m[1].0);
            let t2 = i32x4_shuffle::<0, 4, 1, 5>(m[2].0, m[3].0);
            let t3 = i32x4_shuffle::<2, 6, 3, 7>(m[2].0, m[3].0);
            [
                F4(i64x2_shuffle::<0, 2>(t0, t2)),
                F4(i64x2_shuffle::<1, 3>(t0, t2)),
                F4(i64x2_shuffle::<0, 2>(t1, t3)),
                F4(i64x2_shuffle::<1, 3>(t1, t3)),
            ]
        }
        /// `*p.add(l * stride) = Lane l`.
        /// # Safety
        /// Alle vier Adressen müssen beschreibbar sein.
        #[inline(always)]
        pub unsafe fn scatter(self, p: *mut f32, stride: usize) {
            unsafe {
                v128_store32_lane::<0>(self.0, p as *mut u32);
                v128_store32_lane::<1>(self.0, p.add(stride) as *mut u32);
                v128_store32_lane::<2>(self.0, p.add(2 * stride) as *mut u32);
                v128_store32_lane::<3>(self.0, p.add(3 * stride) as *mut u32);
            }
        }
    }
}

/// x86-64: vier Lanes in einem SSE-Register (SSE gehört zur x86-64-Grundausstattung, keine
/// Laufzeiterkennung nötig). Je Lane genau eine IEEE-754-Operation in f32 (`addps`, `subps`,
/// `mulps`, `divps`), nie FMA.
#[cfg(target_arch = "x86_64")]
mod lane {
    use core::arch::x86_64::*;

    #[derive(Clone, Copy)]
    pub struct F4(pub __m128);

    impl F4 {
        #[inline(always)]
        pub fn from_array(a: [f32; 4]) -> F4 {
            // SAFETY: SSE ist auf x86-64 vorhanden; `a` hat 4 lesbare f32.
            F4(unsafe { _mm_loadu_ps(a.as_ptr()) })
        }
        #[inline(always)]
        pub fn splat(x: f32) -> F4 {
            // SAFETY: SSE ist auf x86-64 vorhanden.
            F4(unsafe { _mm_set1_ps(x) })
        }
        #[inline(always)]
        pub fn add(self, o: F4) -> F4 {
            // SAFETY: SSE ist auf x86-64 vorhanden.
            F4(unsafe { _mm_add_ps(self.0, o.0) })
        }
        #[inline(always)]
        pub fn sub(self, o: F4) -> F4 {
            // SAFETY: wie `add`.
            F4(unsafe { _mm_sub_ps(self.0, o.0) })
        }
        #[inline(always)]
        pub fn mul(self, o: F4) -> F4 {
            // SAFETY: wie `add`.
            F4(unsafe { _mm_mul_ps(self.0, o.0) })
        }
        #[inline(always)]
        pub fn div(self, o: F4) -> F4 {
            // SAFETY: wie `add`.
            F4(unsafe { _mm_div_ps(self.0, o.0) })
        }
        /// # Safety
        /// `p` muss auf 4 lesbare `f32` zeigen.
        #[inline(always)]
        pub unsafe fn load(p: *const f32) -> F4 {
            // SAFETY: Vorbedingung des Aufrufers; `loadu` verlangt keine Ausrichtung.
            F4(unsafe { _mm_loadu_ps(p) })
        }
        /// # Safety
        /// `p` muss auf 4 beschreibbare `f32` zeigen.
        #[inline(always)]
        pub unsafe fn store(self, p: *mut f32) {
            // SAFETY: Vorbedingung des Aufrufers; `storeu` verlangt keine Ausrichtung.
            unsafe { _mm_storeu_ps(p, self.0) }
        }
        /// Transponiert die 4 x 4-Matrix aus den vier Vektoren (Zeilen).
        #[inline(always)]
        pub fn transpose(m: [F4; 4]) -> [F4; 4] {
            // SAFETY: SSE ist auf x86-64 vorhanden; reine Umordnung ohne Rechnung.
            unsafe {
                let t0 = _mm_unpacklo_ps(m[0].0, m[1].0);
                let t1 = _mm_unpacklo_ps(m[2].0, m[3].0);
                let t2 = _mm_unpackhi_ps(m[0].0, m[1].0);
                let t3 = _mm_unpackhi_ps(m[2].0, m[3].0);
                [
                    F4(_mm_movelh_ps(t0, t1)),
                    F4(_mm_movehl_ps(t1, t0)),
                    F4(_mm_movelh_ps(t2, t3)),
                    F4(_mm_movehl_ps(t3, t2)),
                ]
            }
        }
        /// `*p.add(l * stride) = Lane l`.
        /// # Safety
        /// Alle vier Adressen müssen beschreibbar sein.
        #[inline(always)]
        pub unsafe fn scatter(self, p: *mut f32, stride: usize) {
            let mut a = [0.0f32; 4];
            // SAFETY: `a` hat 4 beschreibbare f32; die Adressen prüft der Aufrufer.
            unsafe { _mm_storeu_ps(a.as_mut_ptr(), self.0) };
            for (l, v) in a.into_iter().enumerate() {
                // SAFETY: Vorbedingung des Aufrufers.
                unsafe { *p.add(l * stride) = v };
            }
        }
    }
}

#[cfg(not(any(
    all(target_arch = "wasm32", target_feature = "simd128"),
    target_arch = "x86_64"
)))]
mod lane {
    #[derive(Clone, Copy)]
    pub struct F4(pub [f32; 4]);

    impl F4 {
        #[inline(always)]
        pub fn from_array(a: [f32; 4]) -> F4 {
            F4(a)
        }
        #[inline(always)]
        pub fn splat(x: f32) -> F4 {
            F4([x; 4])
        }
        #[inline(always)]
        pub fn add(self, o: F4) -> F4 {
            F4(core::array::from_fn(|i| self.0[i] + o.0[i]))
        }
        #[inline(always)]
        pub fn sub(self, o: F4) -> F4 {
            F4(core::array::from_fn(|i| self.0[i] - o.0[i]))
        }
        #[inline(always)]
        pub fn mul(self, o: F4) -> F4 {
            F4(core::array::from_fn(|i| self.0[i] * o.0[i]))
        }
        #[inline(always)]
        pub fn div(self, o: F4) -> F4 {
            F4(core::array::from_fn(|i| self.0[i] / o.0[i]))
        }
        /// # Safety
        /// `p` muss auf 4 lesbare `f32` zeigen.
        #[inline(always)]
        pub unsafe fn load(p: *const f32) -> F4 {
            F4(unsafe { p.cast::<[f32; 4]>().read_unaligned() })
        }
        /// # Safety
        /// `p` muss auf 4 beschreibbare `f32` zeigen.
        #[inline(always)]
        pub unsafe fn store(self, p: *mut f32) {
            unsafe { p.cast::<[f32; 4]>().write_unaligned(self.0) }
        }
        /// Transponiert die 4 × 4-Matrix aus den vier Vektoren (Zeilen).
        #[inline(always)]
        pub fn transpose(m: [F4; 4]) -> [F4; 4] {
            core::array::from_fn(|i| F4(core::array::from_fn(|j| m[j].0[i])))
        }
        /// `*p.add(l * stride) = Lane l`.
        /// # Safety
        /// Alle vier Adressen müssen beschreibbar sein.
        #[inline(always)]
        pub unsafe fn scatter(self, p: *mut f32, stride: usize) {
            for l in 0..4 {
                unsafe { *p.add(l * stride) = self.0[l] };
            }
        }
    }
}

use lane::F4;

type W = [F4; N];

/// Puffer aus `f32` ohne Vorbelegung. Im WASM-Modul kostet Nullen schreiben 1 Fuel je Byte (4 je
/// Pixel und Puffer); beschrieben wird deshalb nur, was die Durchgänge nicht selbst schreiben
/// (Auffüllung), und gelesen wird nur Beschriebenes (siehe `pdq`). Zugriff nur über Zeiger.
struct Buf(Vec<core::mem::MaybeUninit<f32>>);

impl Buf {
    fn new(len: usize) -> Buf {
        let mut v: Vec<core::mem::MaybeUninit<f32>> = Vec::with_capacity(len);
        // SAFETY: `MaybeUninit` braucht keine Initialisierung.
        unsafe { v.set_len(len) };
        // Tests: Gift statt Nullen, damit jedes Lesen von Unbeschriebenem als NaN im Ergebnis auffällt.
        #[cfg(test)]
        unsafe {
            core::ptr::write_bytes(v.as_mut_ptr().cast::<f32>(), 0xff, len)
        };
        Buf(v)
    }
    fn len(&self) -> usize {
        self.0.len()
    }
    fn ptr(&self) -> *const f32 {
        self.0.as_ptr().cast()
    }
    fn ptr_mut(&mut self) -> *mut f32 {
        self.0.as_mut_ptr().cast()
    }
    /// Setzt `n` Werte ab `start` auf 0.
    fn zero(&mut self, start: usize, n: usize) {
        assert!(start.checked_add(n).is_some_and(|end| end <= self.len()));
        // SAFETY: im Puffer (siehe `assert`).
        unsafe { core::ptr::write_bytes(self.ptr_mut().add(start), 0, n) };
    }
}

#[inline(always)]
fn w_add(a: &mut W, b: &W) {
    for n in 0..N {
        a[n] = a[n].add(b[n]);
    }
}

#[inline(always)]
fn w_sub(a: &mut W, b: &W) {
    for n in 0..N {
        a[n] = a[n].sub(b[n]);
    }
}

// ---------------------------------------------------------------------------------------------
// Graustufen aus RGB24 bzw. aus Base64; vier Zeilen gleichzeitig, transponiert abgelegt.

#[inline(always)]
fn luma(r: u8, g: u8, b: u8) -> f32 {
    (r as f32) * LUMA_R + (g as f32) * LUMA_G + (b as f32) * LUMA_B
}

/// Pixelquelle für `fill_t`: Gruppen zu 4 Pixeln als Vektor (SIMD) und einzelne Pixel (Reste).
trait Rows {
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    /// Zahl der Gruppen zu 4 Pixeln je Zeile, die `chunk` liefern darf (je höchstens `width / 4`).
    fn groups(&self) -> usize;
    /// Graustufen der Pixel `4 * g .. 4 * g + 4` von Zeile `y`.
    ///
    /// # Safety
    /// `y < height()` und `g < groups()`.
    unsafe fn chunk(&mut self, y: usize, g: usize) -> F4;
    /// Graustufe von Pixel `x` in Zeile `y` (`y < height()`, `x < width()`).
    fn pixel(&mut self, y: usize, x: usize) -> f32;
    /// Fehler beim Lesen der Quelle (Base64).
    fn check(&self) -> Result<(), &'static str>;
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod rows {
    use super::{BASE64_ERROR, F4, LUMA_B, LUMA_G, LUMA_R, Rows, luma};
    use core::arch::wasm32::*;

    /// Auswahlmuster: Byte `a`, `b`, `c`, `d` des Quellvektors in die u32-Lanes 0..3 (obere Bytes 0).
    macro_rules! pick {
        ($a:expr, $b:expr, $c:expr, $d:expr) => {
            u8x16(
                $a, 128, 128, 128, $b, 128, 128, 128, $c, 128, 128, 128, $d, 128, 128, 128,
            )
        };
    }

    /// Graustufen von vier Pixeln aus je einem Vektor mit R-, G-, B-Werten als u32-Lanes.
    #[inline(always)]
    fn luma4(v_r: v128, v_g: v128, v_b: v128) -> F4 {
        let r = f32x4_mul(f32x4_convert_u32x4(v_r), f32x4_splat(LUMA_R));
        let g = f32x4_mul(f32x4_convert_u32x4(v_g), f32x4_splat(LUMA_G));
        let b = f32x4_mul(f32x4_convert_u32x4(v_b), f32x4_splat(LUMA_B));
        F4(f32x4_add(f32x4_add(r, g), b))
    }

    pub struct RgbRows<'a> {
        rgb: &'a [u8],
        w: usize,
        h: usize,
    }

    impl<'a> RgbRows<'a> {
        pub fn new(rgb: &'a [u8], w: usize, h: usize) -> Self {
            assert_eq!(rgb.len(), w * h * 3);
            RgbRows { rgb, w, h }
        }
    }

    impl Rows for RgbRows<'_> {
        fn width(&self) -> usize {
            self.w
        }
        fn height(&self) -> usize {
            self.h
        }
        fn groups(&self) -> usize {
            // Je Gruppe 12 Bytes, geladen werden 16: die Gruppe muss ganz in der Zeile liegen.
            (3 * self.w).checked_sub(16).map_or(0, |n| n / 12 + 1)
        }
        #[inline(always)]
        unsafe fn chunk(&mut self, y: usize, g: usize) -> F4 {
            debug_assert!(y < self.h && 12 * g + 16 <= 3 * self.w);
            // SAFETY: Zeile y liegt in `rgb`, 12 * g + 16 <= 3 * w (groups()).
            unsafe {
                let v = v128_load(self.rgb.as_ptr().add(y * 3 * self.w + 12 * g) as *const v128);
                luma4(
                    i8x16_swizzle(v, pick!(0, 3, 6, 9)),
                    i8x16_swizzle(v, pick!(1, 4, 7, 10)),
                    i8x16_swizzle(v, pick!(2, 5, 8, 11)),
                )
            }
        }
        fn pixel(&mut self, y: usize, x: usize) -> f32 {
            let i = (y * self.w + x) * 3;
            luma(self.rgb[i], self.rgb[i + 1], self.rgb[i + 2])
        }
        fn check(&self) -> Result<(), &'static str> {
            Ok(())
        }
    }

    pub struct B64Rows<'a> {
        text: &'a [u8],
        w: usize,
        h: usize,
        /// Ungültige Zeichen der SIMD-Gruppen (Bits ungleich 0) und der Reste.
        bad: v128,
        bad_scalar: u8,
    }

    impl<'a> B64Rows<'a> {
        /// `text`: genau `4 * w * h` Zeichen ohne `=`.
        pub fn new(text: &'a [u8], w: usize, h: usize) -> Self {
            assert_eq!(text.len(), 4 * w * h);
            B64Rows {
                text,
                w,
                h,
                bad: u8x16_splat(0),
                bad_scalar: 0,
            }
        }
    }

    impl Rows for B64Rows<'_> {
        fn width(&self) -> usize {
            self.w
        }
        fn height(&self) -> usize {
            self.h
        }
        fn groups(&self) -> usize {
            self.w / 4
        }
        #[inline(always)]
        unsafe fn chunk(&mut self, y: usize, g: usize) -> F4 {
            debug_assert!(y < self.h && 4 * g + 4 <= self.w);
            let lut_lo = u8x16(
                0x15, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x13, 0x1A, 0x1B, 0x1B,
                0x1B, 0x1A,
            );
            let lut_hi = u8x16(
                0x10, 0x10, 0x01, 0x02, 0x04, 0x08, 0x04, 0x08, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
                0x10, 0x10,
            );
            let lut_roll = i8x16(0, 16, 19, 4, -65, -65, -71, -71, 0, 0, 0, 0, 0, 0, 0, 0);
            // SAFETY: 16 * (y * (w / 4) ... siehe unten: Zeile y beginnt bei 4 * w * y, die
            // Gruppe g bei 16 * g, und 16 * g + 16 <= 4 * w.
            unsafe {
                let c = v128_load(self.text.as_ptr().add(4 * self.w * y + 16 * g) as *const v128);
                let hi = u8x16_shr(c, 4);
                let lo = v128_and(c, u8x16_splat(0x0f));
                // Gültig sind genau die Zeichen, bei denen die Klassen von Hi- und Lo-Nibble
                // keine gemeinsame Bitmaske haben.
                self.bad = v128_or(
                    self.bad,
                    v128_and(i8x16_swizzle(lut_lo, lo), i8x16_swizzle(lut_hi, hi)),
                );
                // Wert = Zeichen + Verschiebung (nach Hi-Nibble, bei `/` eine Zeile weiter).
                let roll = i8x16_swizzle(lut_roll, i8x16_add(hi, i8x16_eq(c, u8x16_splat(b'/'))));
                let v = i8x16_add(c, roll);
                // 4 × 6 Bit je 32-Bit-Lane (a, b, c, d) -> 24 Bit (a << 18 | b << 12 | c << 6 | d).
                let t = v128_or(
                    i16x8_shl(v128_and(v, u16x8_splat(0x00ff)), 6),
                    u16x8_shr(v, 8),
                );
                let u = v128_or(
                    i32x4_shl(v128_and(t, u32x4_splat(0xffff)), 12),
                    u32x4_shr(t, 16),
                );
                // Bytes je Lane (klein-endian): [B, G, R, 0].
                luma4(
                    i8x16_swizzle(u, pick!(2, 6, 10, 14)),
                    i8x16_swizzle(u, pick!(1, 5, 9, 13)),
                    i8x16_swizzle(u, pick!(0, 4, 8, 12)),
                )
            }
        }
        fn pixel(&mut self, y: usize, x: usize) -> f32 {
            let i = (y * self.w + x) * 4;
            let [a, b, c, d] = [0, 1, 2, 3].map(|k| crate::base64::value(self.text[i + k]));
            self.bad_scalar |= a | b | c | d;
            let n = u32::from(a) << 18 | u32::from(b) << 12 | u32::from(c) << 6 | u32::from(d);
            luma((n >> 16) as u8, (n >> 8) as u8, n as u8)
        }
        fn check(&self) -> Result<(), &'static str> {
            if v128_any_true(self.bad) || self.bad_scalar & 0xc0 != 0 {
                return Err(BASE64_ERROR);
            }
            Ok(())
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
mod rows {
    use super::{BASE64_ERROR, F4, Rows, luma};
    #[cfg(target_arch = "x86_64")]
    use super::{LUMA_B, LUMA_G, LUMA_R};

    pub struct RgbRows<'a> {
        rgb: &'a [u8],
        w: usize,
        h: usize,
    }

    impl<'a> RgbRows<'a> {
        pub fn new(rgb: &'a [u8], w: usize, h: usize) -> Self {
            assert_eq!(rgb.len(), w * h * 3);
            RgbRows { rgb, w, h }
        }
    }

    impl Rows for RgbRows<'_> {
        fn width(&self) -> usize {
            self.w
        }
        fn height(&self) -> usize {
            self.h
        }
        fn groups(&self) -> usize {
            self.w / 4
        }
        #[inline(always)]
        unsafe fn chunk(&mut self, y: usize, g: usize) -> F4 {
            #[cfg(target_arch = "x86_64")]
            {
                use core::arch::x86_64::*;
                let i = (y * self.w + 4 * g) * 3;
                let p = &self.rgb[i..i + 12];
                let px = |k: usize| {
                    [
                        i32::from(p[k]),
                        i32::from(p[3 + k]),
                        i32::from(p[6 + k]),
                        i32::from(p[9 + k]),
                    ]
                };
                // SAFETY: SSE2 ist auf x86-64 vorhanden; die Arrays haben je 4 i32 (16 Bytes).
                unsafe {
                    let ld = |a: [i32; 4]| _mm_cvtepi32_ps(_mm_loadu_si128(a.as_ptr().cast()));
                    // Wie `luma`: (r * R + g * G) + b * B, jede Operation einzeln gerundet.
                    let r = _mm_mul_ps(ld(px(0)), _mm_set1_ps(LUMA_R));
                    let gg = _mm_mul_ps(ld(px(1)), _mm_set1_ps(LUMA_G));
                    let b = _mm_mul_ps(ld(px(2)), _mm_set1_ps(LUMA_B));
                    F4(_mm_add_ps(_mm_add_ps(r, gg), b))
                }
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                F4::from_array(core::array::from_fn(|k| self.pixel(y, 4 * g + k)))
            }
        }
        #[inline(always)]
        fn pixel(&mut self, y: usize, x: usize) -> f32 {
            let i = (y * self.w + x) * 3;
            luma(self.rgb[i], self.rgb[i + 1], self.rgb[i + 2])
        }
        fn check(&self) -> Result<(), &'static str> {
            Ok(())
        }
    }

    pub struct B64Rows<'a> {
        text: &'a [u8],
        w: usize,
        h: usize,
        bad: u8,
    }

    impl<'a> B64Rows<'a> {
        /// `text`: genau `4 * w * h` Zeichen ohne `=`.
        pub fn new(text: &'a [u8], w: usize, h: usize) -> Self {
            assert_eq!(text.len(), 4 * w * h);
            B64Rows { text, w, h, bad: 0 }
        }
    }

    impl Rows for B64Rows<'_> {
        fn width(&self) -> usize {
            self.w
        }
        fn height(&self) -> usize {
            self.h
        }
        fn groups(&self) -> usize {
            self.w / 4
        }
        #[inline(always)]
        unsafe fn chunk(&mut self, y: usize, g: usize) -> F4 {
            F4::from_array(core::array::from_fn(|k| self.pixel(y, 4 * g + k)))
        }
        #[inline(always)]
        fn pixel(&mut self, y: usize, x: usize) -> f32 {
            let i = (y * self.w + x) * 4;
            let [a, b, c, d] = [0, 1, 2, 3].map(|k| crate::base64::value(self.text[i + k]));
            self.bad |= a | b | c | d;
            let n = u32::from(a) << 18 | u32::from(b) << 12 | u32::from(c) << 6 | u32::from(d);
            luma((n >> 16) as u8, (n >> 8) as u8, n as u8)
        }
        fn check(&self) -> Result<(), &'static str> {
            if self.bad & 0xc0 != 0 {
                return Err(BASE64_ERROR);
            }
            Ok(())
        }
    }
}

use rows::{B64Rows, RgbRows};

/// Schreibt die Graustufen transponiert nach `t` (`t[x * r4 + y]`), vier Zeilen je Durchlauf.
fn fill_t(src: &mut impl Rows, r4: usize, t: &mut Buf) {
    let (w, h) = (src.width(), src.height());
    assert!(r4 >= h && t.len() >= w * r4);
    let groups = src.groups();
    assert!(4 * groups <= w);
    let tp = t.ptr_mut();
    for y0 in (0..h).step_by(4) {
        if y0 + 4 <= h {
            for g in 0..groups {
                // SAFETY: y0 + 3 < h, g < groups.
                let rows = unsafe {
                    [
                        src.chunk(y0, g),
                        src.chunk(y0 + 1, g),
                        src.chunk(y0 + 2, g),
                        src.chunk(y0 + 3, g),
                    ]
                };
                for (j, v) in F4::transpose(rows).into_iter().enumerate() {
                    // SAFETY: x = 4 * g + j < w, y0 + 4 <= h <= r4: Index + 4 <= t.len().
                    unsafe { v.store(tp.add((4 * g + j) * r4 + y0)) };
                }
            }
            for x in 4 * groups..w {
                for l in 0..4 {
                    // SAFETY: x < w, y0 + l < h <= r4: Index < t.len().
                    unsafe { *tp.add(x * r4 + y0 + l) = src.pixel(y0 + l, x) };
                }
            }
        } else {
            for y in y0..h {
                for x in 0..w {
                    // SAFETY: wie oben.
                    unsafe { *tp.add(x * r4 + y) = src.pixel(y, x) };
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Jarosz-Box-Filter (gleitende Summe), Lane für Lane wie `box_one_d_float` in pdqhash.

fn window_size(old_dimension: usize) -> usize {
    old_dimension.div_ceil(2 * OUT)
}

/// Läuft entlang einer Folge der Länge `len`; `get(i)` liefert die Eingabe an Stelle `i`,
/// `put(i, summe, fensterbreite)` wird für jede Ausgabestelle in aufsteigender Reihenfolge
/// aufgerufen und teilt (oder nicht). Die vier Phasen und ihre Additionen/Subtraktionen sind die
/// der Referenz; die Fensterbreite zählt als f32 hoch bzw. runter.
#[inline(always)]
fn box_seq(
    len: usize,
    window: usize,
    mut get: impl FnMut(usize) -> W,
    mut put: impl FnMut(usize, &W, F4),
) {
    let half = (window + 2) / 2; // 7 -> 4, 8 -> 5
    let phase1 = half - 1;
    let mut sum = [F4::splat(0.0); N];
    let mut count = 0.0f32;
    // Phase 1: erste Summe, keine Ausgabe.
    for i in 0..phase1 {
        w_add(&mut sum, &get(i));
        count += 1.0;
    }
    // Phase 2: Anfang mit kleinem Fenster.
    for ri in phase1..window {
        w_add(&mut sum, &get(ri));
        count += 1.0;
        put(ri - phase1, &sum, F4::splat(count));
    }
    // Phase 3: volles Fenster; die Fensterbreite ist `count` (= window) und bleibt.
    let full = F4::splat(count);
    for ri in window..len {
        w_add(&mut sum, &get(ri));
        w_sub(&mut sum, &get(ri - window));
        put(ri - phase1, &sum, full);
    }
    // Phase 4: Ende mit kleinem Fenster.
    for oi in len - phase1..len {
        w_sub(&mut sum, &get(oi - (window - phase1)));
        count -= 1.0;
        put(oi, &sum, F4::splat(count));
    }
}

#[inline(always)]
fn load_w(p: *const f32) -> W {
    // SAFETY: Aufrufer garantieren 4 * N lesbare Werte ab `p`.
    core::array::from_fn(|n| unsafe { F4::load(p.add(4 * n)) })
}

#[inline(always)]
fn store_w(q: &W, p: *mut f32) {
    for (n, v) in q.iter().enumerate() {
        // SAFETY: Aufrufer garantieren 4 * N beschreibbare Werte ab `p`.
        unsafe { v.store(p.add(4 * n)) };
    }
}

/// Filter entlang x für alle Zeilen: `src`/`dst` sind transponiert (`[x * r4 + y]`, x < c),
/// je Durchlauf `LANES` Zeilen (Lanes).
fn pass_x(src: &Buf, dst: &mut Buf, r4: usize, c: usize, window: usize) {
    assert!(r4.is_multiple_of(LANES) && src.len() >= c * r4 && dst.len() >= c * r4);
    let (sp, dp) = (src.ptr(), dst.ptr_mut());
    for y0 in (0..r4).step_by(LANES) {
        box_seq(
            c,
            window,
            // SAFETY (beide): x < c, y0 + LANES <= r4: Index + LANES <= c * r4.
            |x| load_w(unsafe { sp.add(x * r4 + y0) }),
            |x, sum, cw| {
                store_w(&core::array::from_fn(|n| sum[n].div(cw)), unsafe {
                    dp.add(x * r4 + y0)
                })
            },
        );
    }
}

/// Filter entlang y für alle Spalten: `src`/`dst` zeilenweise (`[y * s + x]`, y < r), je
/// Durchlauf `LANES` Spalten (Lanes).
fn pass_y(src: &Buf, dst: &mut Buf, s: usize, r: usize, window: usize) {
    assert!(s.is_multiple_of(LANES) && src.len() >= r * s && dst.len() >= r * s);
    let (sp, dp) = (src.ptr(), dst.ptr_mut());
    for x0 in (0..s).step_by(LANES) {
        box_seq(
            r,
            window,
            // SAFETY (beide): y < r, x0 + LANES <= s: Index + LANES <= r * s.
            |y| load_w(unsafe { sp.add(y * s + x0) }),
            |y, sum, cw| {
                store_w(&core::array::from_fn(|n| sum[n].div(cw)), unsafe {
                    dp.add(y * s + x0)
                })
            },
        );
    }
}

/// Wie `decimate_float`: Eingangsindex für Ausgabe `i` (Mitte, nicht Ecke).
fn decimate_index(i: usize, len: usize) -> usize {
    ((i * 2 + 1) * len) / (OUT * 2)
}

/// Letzter Filter entlang x, nur an den 64 gelesenen Spalten `xs`: `p3[y * 64 + k]` = Wert in
/// Zeile `y` an Spalte `xs[k]`. `src` transponiert wie bei [`pass_x`].
fn pass_x_decimated(
    src: &Buf,
    p3: &mut Buf,
    r4: usize,
    c: usize,
    window: usize,
    xs: &[usize; OUT],
) {
    assert!(r4.is_multiple_of(LANES) && src.len() >= c * r4 && p3.len() >= r4 * OUT);
    let (sp, pp) = (src.ptr(), p3.ptr_mut());
    for y0 in (0..r4).step_by(LANES) {
        let mut k = 0;
        box_seq(
            c,
            window,
            // SAFETY: wie in `pass_x`.
            |x| load_w(unsafe { sp.add(x * r4 + y0) }),
            |x, sum, cw| {
                if k < OUT && xs[k] == x {
                    let q: W = core::array::from_fn(|n| sum[n].div(cw));
                    while k < OUT && xs[k] == x {
                        for (n, v) in q.iter().enumerate() {
                            // SAFETY: Zeilen y0 .. y0 + LANES <= r4, k < OUT: Index < r4 * OUT.
                            unsafe { v.scatter(pp.add((y0 + 4 * n) * OUT + k), OUT) };
                        }
                        k += 1;
                    }
                }
            },
        );
    }
}

/// Letzter Filter entlang y, nur für die 64 Spalten von `p3` und nur an den 64 gelesenen Zeilen
/// `ys`: ergibt das dezimierte 64 × 64-Bild `out[i * 64 + j]`.
fn pass_y_decimated(
    p3: &Buf,
    out: &mut [f32; OUT * OUT],
    r: usize,
    window: usize,
    ys: &[usize; OUT],
) {
    assert!(OUT.is_multiple_of(LANES) && p3.len() >= r * OUT);
    let (pp, op) = (p3.ptr(), out.as_mut_ptr());
    for k0 in (0..OUT).step_by(LANES) {
        let mut i = 0;
        box_seq(
            r,
            window,
            // SAFETY: y < r, k0 + LANES <= OUT: Index + LANES <= r * OUT.
            |y| load_w(unsafe { pp.add(y * OUT + k0) }),
            |y, sum, cw| {
                if i < OUT && ys[i] == y {
                    let q: W = core::array::from_fn(|n| sum[n].div(cw));
                    while i < OUT && ys[i] == y {
                        // SAFETY: i < OUT, k0 + LANES <= OUT: Index + LANES <= OUT * OUT.
                        store_w(&q, unsafe { op.add(i * OUT + k0) });
                        i += 1;
                    }
                }
            },
        );
    }
}

/// Transponiert: `dst[j * dst_stride + i] = src[i * src_stride + j]` für `i < rows`, `j < cols`
/// (beide Vielfache von 4).
fn transpose(
    src: &Buf,
    src_stride: usize,
    dst: &mut Buf,
    dst_stride: usize,
    rows: usize,
    cols: usize,
) {
    assert!(rows.is_multiple_of(4) && cols.is_multiple_of(4));
    assert!(rows == 0 || src.len() >= (rows - 1) * src_stride + cols);
    assert!(cols == 0 || dst.len() >= (cols - 1) * dst_stride + rows);
    let (sp, dp) = (src.ptr(), dst.ptr_mut());
    for i in (0..rows).step_by(4) {
        for j in (0..cols).step_by(4) {
            // SAFETY: Zeilen i .. i + 4 <= rows, Spalten j .. j + 4 <= cols (siehe `assert`).
            unsafe {
                let m = [
                    F4::load(sp.add(i * src_stride + j)),
                    F4::load(sp.add((i + 1) * src_stride + j)),
                    F4::load(sp.add((i + 2) * src_stride + j)),
                    F4::load(sp.add((i + 3) * src_stride + j)),
                ];
                for (k, v) in F4::transpose(m).into_iter().enumerate() {
                    v.store(dp.add((j + k) * dst_stride + i));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// DCT 64 -> 16, Median, Bits, Qualität (wie `pdqhash`).

const DCT: [f32; 16 * 64] = {
    let mut m = [0.0; 16 * 64];
    let mut i = 0;
    while i < 16 * 64 {
        m[i] = f32::from_bits(DCT_BITS[i]);
        i += 1;
    }
    m
};

/// `DCT_T[k * 16 + j] = DCT[j * 64 + k]` (für Vektoren über `j`).
const DCT_T: [f32; 64 * 16] = {
    let mut m = [0.0; 64 * 16];
    let mut k = 0;
    while k < 64 {
        let mut j = 0;
        while j < 16 {
            m[k * 16 + j] = DCT[j * 64 + k];
            j += 1;
        }
        k += 1;
    }
    m
};

/// `output[i][j] = Σk (Σk' DCT[i][k'] · in[k'][·])[k] · DCT[j][k]`, jede Summe von k = 0 an in
/// aufsteigender Reihenfolge mit Start 0.0, Multiplikation und Addition einzeln gerundet.
fn dct64_to_16(input: &[f32; OUT * OUT]) -> [f32; 256] {
    let mut inter = [0.0f32; 16 * OUT];
    for i in 0..16 {
        for jb in (0..OUT).step_by(4) {
            let mut sum = F4::splat(0.0);
            for k in 0..OUT {
                // SAFETY: k * 64 + jb + 4 <= 4096; Index in `input` bzw. `inter` liegt im Array.
                let b = unsafe { F4::load(input.as_ptr().add(k * OUT + jb)) };
                sum = sum.add(F4::splat(DCT[i * OUT + k]).mul(b));
            }
            // SAFETY: i * 64 + jb + 4 <= 1024.
            unsafe { sum.store(inter.as_mut_ptr().add(i * OUT + jb)) };
        }
    }
    let mut output = [0.0f32; 256];
    for i in 0..16 {
        for jb in (0..16).step_by(4) {
            let mut sum = F4::splat(0.0);
            for k in 0..OUT {
                // SAFETY: k * 16 + jb + 4 <= 1024.
                let b = unsafe { F4::load(DCT_T.as_ptr().add(k * 16 + jb)) };
                sum = sum.add(F4::splat(inter[i * OUT + k]).mul(b));
            }
            // SAFETY: i * 16 + jb + 4 <= 256.
            unsafe { sum.store(output.as_mut_ptr().add(i * 16 + jb)) };
        }
    }
    output
}

/// Median wie in `pdqhash` (Torben).
fn torben_median(m: &[f32]) -> f32 {
    let mut min = m.iter().cloned().reduce(f32::min).unwrap();
    let mut max = m.iter().cloned().reduce(f32::max).unwrap();
    let half = m.len().div_ceil(2);
    loop {
        let guess = (min + max) / 2.0;
        let mut less = 0;
        let mut greater = 0;
        let mut equal = 0;
        let mut maxltguess = min;
        let mut mingtguess = max;
        for val in m {
            if *val < guess {
                less += 1;
                if *val > maxltguess {
                    maxltguess = *val;
                }
            } else if *val > guess {
                greater += 1;
                if *val < mingtguess {
                    mingtguess = *val;
                }
            } else {
                equal += 1;
            }
        }
        if less <= half && greater <= half {
            return if less >= half {
                maxltguess
            } else if less + equal >= half {
                guess
            } else {
                mingtguess
            };
        } else if less > greater {
            max = maxltguess;
        } else {
            min = mingtguess;
        }
    }
}

fn buffer16x16_to_bits(input: &[f32; 256]) -> [u8; 32] {
    let median = torben_median(input);
    let mut hash = [0u8; 32];
    for i in 0..32 {
        let mut byte = 0;
        for j in 0..8 {
            if input[i * 8 + j] > median {
                byte |= 1 << j;
            }
        }
        hash[32 - i - 1] = byte;
    }
    hash
}

/// Qualität aus den Gradienten des 64 × 64-Bildes (Reihenfolge der Summe wie in `pdqhash`:
/// zuerst alle senkrechten, dann alle waagerechten Nachbarn).
fn quality_metric(b: &[f32; OUT * OUT]) -> f32 {
    let mut gradient_sum = 0.0f32;
    for i in 0..OUT - 1 {
        for j in 0..OUT {
            let d = (b[i * OUT + j] - b[(i + 1) * OUT + j]) / 255.;
            gradient_sum += d.abs();
        }
    }
    for i in 0..OUT {
        for j in 0..OUT - 1 {
            let d = (b[i * OUT + j] - b[i * OUT + j + 1]) / 255.;
            gradient_sum += d.abs();
        }
    }
    let quality = gradient_sum / 90.;
    if quality > 1.0 { 1.0 } else { quality }
}

// ---------------------------------------------------------------------------------------------

/// Gemeinsamer Ablauf für beide Quellen.
fn pdq(src: &mut impl Rows) -> Result<([u8; 32], f32), &'static str> {
    let (c, r) = (src.width(), src.height());
    // Abstände auf Vielfache von LANES; die Auffüllung beeinflusst keine echte Lane.
    let s = c.next_multiple_of(LANES);
    let r4 = r.next_multiple_of(LANES);
    let (c4, r_up) = (c.next_multiple_of(4), r.next_multiple_of(4));
    let (window_x, window_y) = (window_size(c), window_size(r));
    let xs: [usize; OUT] = core::array::from_fn(|i| decimate_index(i, c));
    let ys: [usize; OUT] = core::array::from_fn(|i| decimate_index(i, r));

    // Zwei Wiederholungen (Zeilen, Spalten); die letzten beiden Durchgänge nur dezimiert.
    // T = transponiert (`[x * r4 + y]`), A = zeilenweise (`[y * s + x]`). Die Puffer sind nicht
    // vorbelegt: alles, was ein Durchgang liest und der vorige nicht schreibt, wird hier
    // ausdrücklich auf 0 gesetzt (Auffüllung bis zu den Vielfachen von 4 bzw. LANES).
    let mut a = Buf::new(r4 * s);
    fill_t(src, r4, &mut a); // schreibt [x < c][y < r]
    src.check()?;
    for x in 0..c {
        a.zero(x * r4 + r, r4 - r);
    }
    let mut b = Buf::new(r4 * s);
    pass_x(&a, &mut b, r4, c, window_x); // T -> T, schreibt [x < c][y < r4]
    b.zero(c * r4, (c4 - c) * r4);
    transpose(&b, r4, &mut a, s, c4, r_up); // T -> A, schreibt [y < r_up][x < c4]
    for y in 0..r {
        a.zero(y * s + c4, s - c4);
    }
    pass_y(&a, &mut b, s, r, window_y); // A -> A, schreibt [y < r][x < s]
    b.zero(r * s, (r_up - r) * s);
    transpose(&b, s, &mut a, r4, r_up, c4); // A -> T, schreibt [x < c4][y < r_up]
    drop(b);
    for x in 0..c {
        a.zero(x * r4 + r_up, r4 - r_up);
    }
    let mut p3 = Buf::new(r4 * OUT);
    pass_x_decimated(&a, &mut p3, r4, c, window_x, &xs); // schreibt [y < r4][k < OUT]
    drop(a);
    let mut buffer = [0.0f32; OUT * OUT];
    pass_y_decimated(&p3, &mut buffer, r, window_y, &ys);

    let dct = dct64_to_16(&buffer);
    Ok((buffer16x16_to_bits(&dct), quality_metric(&buffer)))
}

/// Hasht einen RGB24-Frame (`width * height * 3` Bytes, Zeile für Zeile, R-G-B). Gibt Hash und
/// Qualität 0..=100 zurück; `None`, wenn die Größe nicht zu den Pixeln passt oder eine Kante
/// kleiner als [`MIN_DIM`] ist. Bitgleich zu `pdqhash::generate_pdq_full_size` mit
/// `(q * 100) as u8`.
pub fn hash_rgb24(width: u32, height: u32, rgb: &[u8]) -> Option<(PdqHash, u8)> {
    if width < MIN_DIM || height < MIN_DIM {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    if w.checked_mul(h)?.checked_mul(3)? != rgb.len() {
        return None;
    }
    let (hash, quality) = pdq(&mut RgbRows::new(rgb, w, h)).ok()?;
    Some((PdqHash(hash), (quality * 100.0) as u8))
}

/// Wie [`hash_rgb24`], aber aus den Pixeln als Base64-Text (RGB24; `=` am Ende erlaubt). Dekodiert
/// ohne Zwischenpuffer. Fehler wie `base64::decode_exact`.
pub fn hash_base64(width: u32, height: u32, text: &[u8]) -> Result<(PdqHash, u8), &'static str> {
    let (w, h) = (width as usize, height as usize);
    let Some(len) = w.checked_mul(h).and_then(|p| p.checked_mul(3)) else {
        return Err(LENGTH_ERROR);
    };
    let text = &text[..text.iter().rposition(|&b| b != b'=').map_or(0, |p| p + 1)];
    let decoded = text.len() / 4 * 3 + [0, 0, 1, 2][text.len() % 4];
    if text.len() % 4 == 1 || decoded != len || w < MIN_DIM as usize || h < MIN_DIM as usize {
        return Err(LENGTH_ERROR);
    }
    let (hash, quality) = pdq(&mut B64Rows::new(text, w, h))?;
    Ok((PdqHash(hash), (quality * 100.0) as u8))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base64;
    use pdqhash::image::{DynamicImage, RgbImage};

    /// SplitMix64.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }
    }

    /// Referenz: `pdqhash` auf dem Frame, Qualität roh (f32) und als Byte.
    fn reference(w: u32, h: u32, rgb: &[u8]) -> ([u8; 32], f32) {
        let image = RgbImage::from_raw(w, h, rgb.to_vec()).unwrap();
        pdqhash::generate_pdq_full_size(&DynamicImage::ImageRgb8(image))
    }

    /// Vergleicht beide Wege (RGB und Base64) bitgleich mit der Referenz; Zahl der Abweichungen.
    fn mismatches(w: u32, h: u32, rgb: &[u8]) -> usize {
        let (hash, quality) = reference(w, h, rgb);
        let want = (PdqHash(hash), (quality * 100.0) as u8);
        let mut bad = 0;
        if hash_rgb24(w, h, rgb) != Some(want) {
            bad += 1;
        }
        if hash_base64(w, h, base64::encode(rgb).as_bytes()) != Ok(want) {
            bad += 1;
        }
        // Rohe Qualität (f32-Bits) und Hash, nicht nur das Byte.
        let (fh, fq) = pdq(&mut RgbRows::new(rgb, w as usize, h as usize)).unwrap();
        if fh != hash || fq.to_bits() != quality.to_bits() {
            bad += 1;
        }
        bad
    }

    fn image(rng: &mut Rng, w: u32, h: u32, kind: u64) -> Vec<u8> {
        let (fx, fy) = (1 + rng.next() % 9, 1 + rng.next() % 9);
        let mut raw = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                for c in 0..3u64 {
                    let (x, y) = (x as u64, y as u64);
                    raw.push(match kind {
                        0 => rng.next() as u8,                                          // Rauschen
                        1 => ((x * fx + y * fy * (c + 1)) % 256) as u8,                 // Verlauf
                        2 => ((((x / 16) * fx) ^ ((y / 16) * fy)) * 29 + c * 70) as u8, // Blöcke
                        3 => {
                            if (x / 7 + y / 5) % 2 == 0 {
                                255
                            } else {
                                0
                            }
                        } // Kanten
                        4 => 77,                                                        // einfarbig
                        5 => (rng.next() % 6) as u8,       // sehr dunkel
                        6 => 250 + (rng.next() % 6) as u8, // sehr hell
                        7 => (x * 255 / w.max(1) as u64) as u8, // Rampe
                        _ => ((rng.next() % 3) * 127) as u8, // drei Stufen
                    });
                }
            }
        }
        raw
    }

    #[test]
    fn dct_table_is_a_dct() {
        // Stichproben und Normierung der Zeilen (Plausibilität der Abschrift; die Bitgleichheit prüfen die
        // Vergleiche mit `pdqhash`).
        assert_eq!(DCT[0], f32::from_bits(0x3e34f6fe));
        assert_eq!(DCT[16 * 64 - 1], f32::from_bits(0x3e273d75));
        for i in 0..16 {
            let norm: f32 = (0..64).map(|k| DCT[i * 64 + k].powi(2)).sum();
            assert!((norm - 1.0).abs() < 1e-3, "Zeile {i}: {norm}");
        }
    }

    #[test]
    fn all_patterns_all_small_sizes() {
        let mut rng = Rng(1);
        let mut bad = 0;
        for w in 5..=40 {
            for h in [5, 6, 7, 8, 9, 31, 64, 65, 130] {
                for kind in 0..9 {
                    let rgb = image(&mut rng, w, h, kind);
                    bad += mismatches(w, h, &rgb);
                }
            }
        }
        assert_eq!(bad, 0);
    }

    #[test]
    fn random_images_5000_bit_equal() {
        let mut rng = Rng(0xfeed);
        let (mut bad, mut n) = (0, 0);
        while n < 5000 {
            // Meist klein, dazu große und extreme Seitenverhältnisse (Fenster > 1).
            let (w, h) = match n % 10 {
                0 => (5 + rng.next() as u32 % 700, 5 + rng.next() as u32 % 400),
                1 => (5 + rng.next() as u32 % 6, 120 + rng.next() as u32 % 600),
                2 => (120 + rng.next() as u32 % 600, 5 + rng.next() as u32 % 6),
                _ => (5 + rng.next() as u32 % 150, 5 + rng.next() as u32 % 150),
            };
            let kind = rng.next() % 9;
            let rgb = image(&mut rng, w, h, kind);
            bad += mismatches(w, h, &rgb);
            n += 1;
        }
        assert_eq!(bad, 0, "{n} Bilder");
    }

    #[test]
    fn large_frames_bit_equal() {
        let mut rng = Rng(7);
        for (w, h, kind) in [
            (640, 360, 2),
            (1280, 720, 0),
            (1920, 1080, 7),
            (257, 1031, 1),
        ] {
            let rgb = image(&mut rng, w, h, kind);
            assert_eq!(mismatches(w, h, &rgb), 0, "{w}x{h}");
        }
    }

    #[test]
    fn base64_errors_match_decode_exact() {
        let mut rng = Rng(3);
        let (w, h) = (9u32, 6u32);
        let rgb = image(&mut rng, w, h, 0);
        let good = base64::encode(&rgb);
        assert!(hash_base64(w, h, good.as_bytes()).is_ok());
        assert!(hash_base64(w, h, good.trim_end_matches('=').as_bytes()).is_ok());
        // Jede Zeichenstelle mit jedem Byte: gleiche Annahme/Ablehnung und gleiche Fehlermeldung
        // wie `decode_exact`.
        for pos in 0..good.len() {
            for byte in [
                b'=', b'!', b' ', b'-', b'_', 0u8, 0x80, 0xff, b'A', b'/', b'+',
            ] {
                let mut bytes = good.clone().into_bytes();
                bytes[pos] = byte;
                let Ok(text) = String::from_utf8(bytes) else {
                    continue;
                };
                let slow = base64::decode_exact(&text, rgb.len());
                let fast = hash_base64(w, h, text.as_bytes());
                assert_eq!(slow.is_ok(), fast.is_ok(), "{pos} {byte}");
                if let (Err(a), Err(b)) = (&slow, &fast) {
                    assert_eq!(a, b);
                }
                if let Ok(decoded) = slow {
                    assert_eq!(Some(fast.unwrap()), hash_rgb24(w, h, &decoded));
                }
            }
        }
        for text in ["", "AAAA", &good[..good.len() - 4], &good[..good.len() - 1]] {
            assert_eq!(
                hash_base64(w, h, text.as_bytes()).unwrap_err(),
                base64::decode_exact(text, rgb.len()).unwrap_err()
            );
        }
        assert!(hash_base64(4, 8, b"").is_err());
        assert!(hash_rgb24(8, 8, &[0; 100]).is_none());
        assert!(hash_rgb24(4, 8, &[0; 96]).is_none());
    }
}
