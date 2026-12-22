//! YUV 4:2:0 und 4:2:2 (8 Bit, planar) nach RGB24, bit-genau wie `swscale` von ffmpeg im reinen C-Pfad.
//!
//! Herkunft: übernommen aus `src/yuv.rs` des Branches `rust-decoder` (Commit 272fac2, „Dekodieren
//! mit SIMD und YUV→RGB in Rust“), dort gegen die alte Kette (`ffmpeg -cpuflags 0`, `scale`)
//! geprüft. Geändert: Ebenen einzeln statt als ein Puffer, Fehler als `&'static str` statt
//! `anyhow`, Farbmatrix aus den H.264-Codes (`matrix_coefficients`) statt ffprobe-Namen.
//!
//! Für den Standardfall (yuv420p, gerade Breite und Höhe, keine Skalierung) nimmt `swscale` keinen
//! Lanczos-Filter, sondern den Ganzzahl-Tabellenkonverter `yuv2rgb.c` (`yuv2rgb_c_24_rgb`): je ein
//! U/V-Paar für einen 2×2-Block (Chroma ohne Interpolation verdoppelt), kein Dithering bei 24 Bit,
//! alles in Ganzzahlen. Das Ergebnis ist auf jedem Prozessor gleich.
//! Quelle der Koeffizienten ist `ff_yuv2rgb_coeffs` in `libswscale/yuv2rgb.c`
//! (ffmpeg, LGPL-2.1 oder neuer).
//!
//! **Nicht in diesem Modul:** ungerade Höhe, 4:2:0 mit 10 Bit und 4:2:2 mit 10 Bit bei ungerader Breite oder Höhe nehmen bei ffmpeg
//! nicht diesen Tabellenpfad (er gilt nur für 8 Bit und gerade Höhe, `swscale_unscaled.c`), sondern den allgemeinen
//! Skalierer mit Lanczos-Chroma; den baut `swscale.rs` nach (Etappe 4, [`crate::swscale`]). 4:2:2 mit 10 Bit und
//! geraden Maßen läuft zwar auch dort, ist dort aber im Ergebnis gleich „auf 8 Bit runden, dann dieser Pfad“: der
//! Vertikalfilter von 4:2:2 ist die Identität (Chroma-Höhe gleich Ausgabehöhe, eine Stufe mit 4096).
//!
//! 4:2:2 (`yuv422p`, Etappe 1b, MPEG-2/XDCAM HD422): bei gerader Höhe nimmt `swscale` den Sonderkonverter
//! `yuv422p_rgb24_c` (`swscale_unscaled.c`, `yuv2rgb.c` `YUV422FUNC`): dieselben Tabellen, aber jede
//! Luma-Zeile nutzt ihre eigene Chroma-Zeile (nicht je zwei Zeilen eine); horizontal deckt ein
//! Chroma-Paar zwei Pixel ab, ohne Interpolation. Interlace-Merker und Halbbilder haben keinen
//! Einfluss. Gegen ffmpeg bitgleich geprüft (`tests/mpeg2_es.rs`, `tests/yuv422.rs`).

/// Farbmatrix, für die der Nachbau gegen die alte Kette geprüft ist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMatrix {
    Bt709,
    /// BT.601 (`bt470bg`, `smpte170m`, `unknown`).
    Bt601,
    Fcc,
    Smpte240m,
    Bt2020Nc,
}

impl ColorMatrix {
    /// Aus `matrix_coefficients` (H.264-VUI, ISO/IEC 23091-2). `None` bei allem, was nicht
    /// geprüft ist (0 = GBR, 8 = YCgCo, 10 = BT.2020 c, 3 = reserviert, ab 11).
    /// Zuordnung wie auf dem Branch `rust-decoder` (dort über die ffprobe-Namen): 2 (unbekannt),
    /// 5 (`bt470bg`) und 6 (`smpte170m`) nutzen in `swscale` dieselben BT.601-Werte.
    pub fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            1 => Self::Bt709,
            2 | 5 | 6 => Self::Bt601,
            4 => Self::Fcc,
            7 => Self::Smpte240m,
            9 => Self::Bt2020Nc,
            _ => return None,
        })
    }

    /// Koeffizienten `[crv, cbu, cgu, cgv]` aus `ff_yuv2rgb_coeffs`.
    fn coefficients(self) -> [i64; 4] {
        match self {
            Self::Bt709 => [117489, 138438, 13975, 34925],
            Self::Bt601 => [104597, 132201, 25675, 53279],
            Self::Fcc => [104448, 132798, 24759, 53109],
            Self::Smpte240m => [117579, 136230, 16907, 35559],
            Self::Bt2020Nc => [110013, 140363, 12277, 42626],
        }
    }
}

/// Chroma-Unterabtastung der Eingabe (8 Bit, planar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subsampling {
    /// `yuv420p`: Chroma halbe Breite, halbe Höhe.
    Yuv420,
    /// `yuv422p`: Chroma halbe Breite, volle Höhe.
    Yuv422,
}

/// Rand der Tabellen (`YUVRGB_TABLE_HEADROOM`), damit ohne Begrenzung indiziert werden kann.
pub(crate) const HEAD: i64 = 512;

fn clip_u8(v: i64) -> i64 {
    v.clamp(0, 255)
}

/// Umrechner für eine feste Kombination aus Farbmatrix und Wertebereich.
pub struct YuvToRgb {
    /// Ergebnistabelle (Summe aus Luma-Anteil und Chroma-Anteil -> Farbwert).
    pub(crate) clip: Vec<u8>,
    pub(crate) rv: Vec<i32>,
    pub(crate) gu: Vec<i32>,
    pub(crate) gv: Vec<i32>,
    pub(crate) bu: Vec<i32>,
    /// Festkomma-Koeffizienten des Wandlers `yuv2rgb24_full_X_c` (ungerade Breite, `swscale.rs`).
    pub(crate) full: FullCoeffs,
    /// Matrix und Bereich, bei denen ffmpegs Zweischritt-Skalierer (`scale.rs`) ohne Zwischen-RGB läuft
    /// (BT.601, begrenzter Bereich); sonst wandelt `swscale` den ersten Schritt über RGB.
    pub(crate) cascade_ok: bool,
    /// Parameter des SIMD-Kerns (`yuv_x86.rs`), wenn alle Größen sicher in `i32` passen.
    #[cfg(target_arch = "x86_64")]
    simd: Option<crate::yuv_x86::Params>,
}

/// `c->yuv2rgb_*_coeff` aus `ff_yuv2rgb_c_init_tables` (`yuv2rgb.c`): 13 Bit Nachkomma, Offset 9 Bit.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FullCoeffs {
    pub y_coeff: i32,
    pub y_offset: i32,
    pub v2r: i32,
    pub v2g: i32,
    pub u2g: i32,
    pub u2b: i32,
}

impl YuvToRgb {
    /// `full_range`: Y und UV nutzen 0..=255 (`pc`); sonst 16..=235 bzw. 16..=240 (`tv`).
    pub fn new(matrix: ColorMatrix, full_range: bool) -> Self {
        let [crv, cbu, cgu, cgv] = matrix.coefficients();
        let (mut crv, mut cbu, mut cgu, mut cgv) = (crv, cbu, -cgu, -cgv);
        let (mut cy, oy) = if full_range {
            for c in [&mut crv, &mut cbu, &mut cgu, &mut cgv] {
                *c = *c * 224 / 255;
            }
            (1i64 << 16, 0i64)
        } else {
            ((1i64 << 16) * 255 / 219, 16i64 << 16)
        };
        // Kontrast und Sättigung 1,0 (je 1 << 16), Helligkeit 0.
        let (contrast, saturation) = (1i64 << 16, 1i64 << 16);
        cy = (cy * contrast) >> 16;
        for c in [&mut crv, &mut cbu, &mut cgu, &mut cgv] {
            *c = (*c * contrast * saturation) >> 32;
        }
        // roundToInt16 aus yuv2rgb.c (vor der Division durch cy).
        let round16 = |f: i64| -> i32 { (((f + (1 << 15)) >> 16).clamp(-0x7FFF, 0x7FFF)) as i32 };
        let full = FullCoeffs {
            y_coeff: round16(cy * (1 << 13)),
            y_offset: round16(oy * (1 << 9)),
            v2r: round16(crv * (1 << 13)),
            v2g: round16(cgv * (1 << 13)),
            u2g: round16(cgu * (1 << 13)),
            u2b: round16(cbu * (1 << 13)),
        };
        let divisor = cy.max(1);
        for c in [&mut crv, &mut cbu, &mut cgu, &mut cgv] {
            *c = ((*c << 16) + 0x8000) / divisor;
        }

        let size = 1024 + 2 * HEAD;
        let y_offset = (if full_range { 384 } else { 326 }) + HEAD;
        let mut clip = Vec::with_capacity(size as usize);
        let mut base = -(384i64 << 16) - HEAD * cy - oy;
        #[cfg(target_arch = "x86_64")]
        let simd = crate::yuv_x86::Params::new(cy, base, y_offset, crv, cbu, cgu, cgv, size);
        for _ in 0..size {
            clip.push(clip_u8((base + 0x8000) >> 16) as u8);
            base += cy;
        }
        let n = 256 + 2 * HEAD;
        let table = |inc: i64, start: i64| -> Vec<i32> {
            (0..n)
                .map(|i| (start + ((clip_u8(i - HEAD) * inc) >> 16)) as i32)
                .collect()
        };
        let chroma = |inc: i64| table(inc, y_offset - (inc >> 9));
        Self {
            rv: chroma(crv),
            bu: chroma(cbu),
            gu: chroma(cgu),
            gv: table(cgv, -(cgv >> 9)),
            clip,
            full,
            cascade_ok: matrix == ColorMatrix::Bt601 && !full_range,
            #[cfg(target_arch = "x86_64")]
            simd,
        }
    }

    /// Rechnet ein 4:2:0-Bild um: Ebenen Y (`width·height`), U und V (je `width/2 · height/2`, ohne
    /// Zeilenpolster); `rgb` bekommt `width · height · 3` Bytes. Breite und Höhe müssen gerade sein.
    pub fn convert(
        &self,
        width: usize,
        height: usize,
        luma: &[u8],
        u_plane: &[u8],
        v_plane: &[u8],
        rgb: &mut [u8],
    ) -> Result<(), &'static str> {
        self.convert_planar(
            Subsampling::Yuv420,
            width,
            height,
            luma,
            u_plane,
            v_plane,
            rgb,
        )
    }

    /// Wie [`convert`](Self::convert) für 4:2:2: U und V haben je `width/2 · height` Bytes, jede
    /// Luma-Zeile nutzt die Chroma-Zeile mit derselben Nummer.
    pub fn convert_422(
        &self,
        width: usize,
        height: usize,
        luma: &[u8],
        u_plane: &[u8],
        v_plane: &[u8],
        rgb: &mut [u8],
    ) -> Result<(), &'static str> {
        self.convert_planar(
            Subsampling::Yuv422,
            width,
            height,
            luma,
            u_plane,
            v_plane,
            rgb,
        )
    }

    /// Umrechnung für beide Unterabtastungen (die Chroma-Zeile einer Luma-Zeile `y` ist bei 4:2:0
    /// `y / 2`, bei 4:2:2 `y`).
    ///
    /// Die Luma-Proben dürfen `u16` sein (10-Bit-Eingabe, auf `(x + 2) >> 2` gerundet, also bis 256: swscale
    /// klemmt den Luma-Wert vor der Tabelle nicht, die Chroma-Werte schon).
    #[allow(clippy::too_many_arguments)]
    pub fn convert_planar<L: Copy + Into<usize> + 'static>(
        &self,
        subsampling: Subsampling,
        width: usize,
        height: usize,
        luma: &[L],
        u_plane: &[u8],
        v_plane: &[u8],
        rgb: &mut [u8],
    ) -> Result<(), &'static str> {
        if width == 0 || height == 0 || !height.is_multiple_of(2) {
            return Err("YUV-Umrechnung braucht positive Maße und gerade Höhe");
        }
        // Ungerade Breite (nur 4:2:0, Tabellenpfad): die letzte Spalte schreibt swscale nie, sie
        // bleibt 0 (frischer Puffer). Die Chroma-Zeile hat `ceil(width/2)` Proben, die letzte ungenutzt.
        let (pairs, cw) = (width / 2, width.div_ceil(2));
        let (ch, row_shift) = match subsampling {
            Subsampling::Yuv420 => (height / 2, 1),
            Subsampling::Yuv422 => (height, 0),
        };
        if luma.len() != width * height
            || u_plane.len() != cw * ch
            || v_plane.len() != cw * ch
            || rgb.len() != width * height * 3
        {
            return Err("falsche Puffergrößen für die YUV-Umrechnung");
        }
        let row_bytes = width * 3;
        // 8-Bit-Luma auf x86-64 mit SSSE3 und SSE4.1: SIMD-Kern für ganze Blöcke, Rest skalar.
        #[cfg(target_arch = "x86_64")]
        let simd_luma: Option<&[u8]> = if is_x86_feature_detected!("ssse3")
            && is_x86_feature_detected!("sse4.1")
        {
            if core::any::TypeId::of::<L>() == core::any::TypeId::of::<u8>() {
                // SAFETY: `L` ist `u8` (TypeId), also gleiche Größe, Ausrichtung und Länge.
                Some(unsafe { core::slice::from_raw_parts(luma.as_ptr().cast::<u8>(), luma.len()) })
            } else {
                None
            }
        } else {
            None
        };
        if !width.is_multiple_of(2) {
            rgb.fill(0);
        }
        for (y, (rgb_row, luma_row)) in rgb
            .chunks_exact_mut(row_bytes)
            .zip(luma.chunks_exact(width))
            .enumerate()
        {
            let c = (y >> row_shift) * cw;
            let (u_row, v_row) = (&u_plane[c..c + cw], &v_plane[c..c + cw]);
            #[cfg(target_arch = "x86_64")]
            let done = match (simd_luma, &self.simd) {
                // SAFETY: `simd_luma` ist nur `Some`, wenn SSSE3 und SSE4.1 erkannt wurden.
                (Some(l8), Some(p)) => unsafe {
                    crate::yuv_x86::convert_row(
                        p,
                        pairs,
                        &l8[y * width..(y + 1) * width],
                        u_row,
                        v_row,
                        rgb_row,
                    )
                },
                _ => 0,
            };
            #[cfg(not(target_arch = "x86_64"))]
            let done = 0;
            for (cx, (&u, &v)) in u_row.iter().zip(v_row).take(pairs).enumerate().skip(done) {
                let (u, v) = (u as usize + HEAD as usize, v as usize + HEAD as usize);
                let (r, g, b) = (self.rv[v], self.gu[u] + self.gv[v], self.bu[u]);
                let out = &mut rgb_row[6 * cx..6 * cx + 6];
                for (dx, &l) in luma_row[2 * cx..2 * cx + 2].iter().enumerate() {
                    let l: usize = l.into();
                    let l = l as i32;
                    out[3 * dx] = self.clip[(r + l) as usize];
                    out[3 * dx + 1] = self.clip[(g + l) as usize];
                    out[3 * dx + 2] = self.clip[(b + l) as usize];
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 64-Bit-FNV-1a als kompakte Prüfsumme.
    fn fnv(data: &[u8]) -> u64 {
        data.iter().fold(0xcbf29ce484222325, |h, &b| {
            (h ^ b as u64).wrapping_mul(0x100000001b3)
        })
    }

    /// Prüfmuster 16x4 yuv420p (Y 64, U 16, V 16 Bytes) mit Extremwerten, deterministisch.
    fn pattern() -> Vec<u8> {
        let mut state = 12345u32;
        let mut next = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 24) as u8
        };
        let mut v: Vec<u8> = (0..64 + 16 + 16).map(|_| next()).collect();
        v[0] = 0;
        v[1] = 255;
        v[2] = 16;
        v[3] = 235;
        v[64] = 0;
        v[65] = 255;
        v[80] = 255;
        v[81] = 0;
        v
    }

    fn run(matrix: ColorMatrix, full: bool) -> Vec<u8> {
        let mut out = vec![0; 16 * 4 * 3];
        let p = pattern();
        YuvToRgb::new(matrix, full)
            .convert(16, 4, &p[..64], &p[64..80], &p[80..], &mut out)
            .unwrap();
        out
    }

    /// Referenz (vom Branch `rust-decoder` übernommen): Ausgabe der alten Kette
    /// `ffmpeg -cpuflags 0 ... scale=lanczos,format=rgb24` (ffmpeg 8.1.2) auf demselben Muster
    /// (`setparams` setzt Matrix und Bereich), als FNV-1a-Prüfsumme der 192 RGB-Bytes. Der Test
    /// `yuv_matches_ffmpeg` in `tests/pipeline.rs` prüft zusätzlich zur Laufzeit gegen ffmpeg.
    #[test]
    fn matches_old_chain() {
        use ColorMatrix::*;
        let cases = [
            (Bt709, false, 0x0714783453ffd707u64),
            (Bt709, true, 0x3b83cc277c5127a3),
            (Bt601, false, 0x2932b5c1540a501b),
            (Bt601, true, 0x201fdad5924db74c),
            (Fcc, false, 0x7f791889e65ba469),
            (Fcc, true, 0xd4c7fa3009c64c67),
            (Smpte240m, false, 0x6a8c222583dd7c49),
            (Smpte240m, true, 0x717e3fcdb6af33c1),
            (Bt2020Nc, false, 0x885982f22d68a59e),
            (Bt2020Nc, true, 0x0313d70636937206),
        ];
        for (matrix, full, expected) in cases {
            assert_eq!(fnv(&run(matrix, full)), expected, "{matrix:?} full={full}");
        }
    }

    #[test]
    fn black_and_white_levels() {
        let conv = YuvToRgb::new(ColorMatrix::Bt709, false);
        let mut rgb = [0u8; 12];
        conv.convert(2, 2, &[16, 235, 16, 235], &[128], &[128], &mut rgb)
            .unwrap();
        assert_eq!(rgb, [0, 0, 0, 253, 253, 253, 0, 0, 0, 253, 253, 253]);
        let conv = YuvToRgb::new(ColorMatrix::Bt601, true);
        conv.convert(2, 2, &[0, 255, 16, 235], &[128], &[128], &mut rgb)
            .unwrap();
        assert_eq!(&rgb[..6], &[0, 0, 0, 255, 255, 255]);
    }

    #[test]
    fn rejects_odd_or_wrong_sizes() {
        let conv = YuvToRgb::new(ColorMatrix::Bt601, false);
        let mut rgb = vec![0; 3 * 3 * 3];
        assert!(
            conv.convert(3, 3, &[0; 9], &[0; 1], &[0; 1], &mut rgb)
                .is_err()
        );
        let mut rgb = vec![0; 2 * 2 * 3];
        assert!(conv.convert(2, 2, &[0; 3], &[0], &[0], &mut rgb).is_err());
    }

    #[test]
    fn matrix_codes() {
        assert_eq!(ColorMatrix::from_code(2), Some(ColorMatrix::Bt601));
        assert_eq!(ColorMatrix::from_code(6), Some(ColorMatrix::Bt601));
        assert_eq!(ColorMatrix::from_code(1), Some(ColorMatrix::Bt709));
        assert_eq!(ColorMatrix::from_code(0), None);
        assert_eq!(ColorMatrix::from_code(8), None);
        assert_eq!(ColorMatrix::from_code(10), None);
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod simd_tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    /// Der SIMD-Kern (8-Bit-Luma) gegen den Tabellenpfad (`u16`-Luma läuft nie über SIMD): alle Matrizen,
    /// beide Bereiche, 4:2:0 und 4:2:2, Breiten um die Blockgrenzen (16 Pixel), Zufall und Randwerte.
    #[test]
    fn simd_matches_table_path() {
        let iters: u64 = std::env::var("YUV_ITERS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(300);
        if !is_x86_feature_detected!("sse4.1") || !is_x86_feature_detected!("ssse3") {
            return;
        }
        let mut rng = Rng(0x9e3779b97f4a7c15);
        let matrices = [
            ColorMatrix::Bt709,
            ColorMatrix::Bt601,
            ColorMatrix::Fcc,
            ColorMatrix::Smpte240m,
            ColorMatrix::Bt2020Nc,
        ];
        let widths = [
            2usize, 4, 14, 16, 18, 30, 32, 34, 46, 47, 48, 50, 64, 66, 100,
        ];
        for _ in 0..iters {
            let matrix = matrices[(rng.next() % 5) as usize];
            let full = rng.next() & 1 == 1;
            let conv = YuvToRgb::new(matrix, full);
            assert!(
                conv.simd.is_some(),
                "{matrix:?} full={full}: kein SIMD-Pfad"
            );
            let width = widths[(rng.next() % widths.len() as u64) as usize];
            let height = 2 * (1 + (rng.next() % 3) as usize);
            for sub in [Subsampling::Yuv420, Subsampling::Yuv422] {
                let cw = width.div_ceil(2);
                let ch = if sub == Subsampling::Yuv420 {
                    height / 2
                } else {
                    height
                };
                // Muster: Rauschen, Randwerte (0/255, 16/235/240), glatt.
                let kind = rng.next() % 4;
                let mut px = |_: usize| -> u8 {
                    let r = rng.next();
                    match kind {
                        0 => r as u8,
                        1 => [0u8, 255, 16, 235, 240, 128, 1, 254][(r % 8) as usize],
                        2 => ((r >> 8) % 3) as u8 * 127,
                        _ => (r >> 20) as u8 / 4 + 100,
                    }
                };
                let y: Vec<u8> = (0..width * height).map(&mut px).collect();
                let u: Vec<u8> = (0..cw * ch).map(&mut px).collect();
                let v: Vec<u8> = (0..cw * ch).map(&mut px).collect();
                let y16: Vec<u16> = y.iter().map(|&b| u16::from(b)).collect();
                let mut a = vec![7u8; width * height * 3];
                let mut b = vec![9u8; width * height * 3];
                conv.convert_planar(sub, width, height, &y, &u, &v, &mut a)
                    .unwrap();
                conv.convert_planar(sub, width, height, &y16, &u, &v, &mut b)
                    .unwrap();
                assert_eq!(
                    a, b,
                    "{matrix:?} full={full} {sub:?} {width}x{height} kind={kind}"
                );
            }
        }
    }

    /// Alle 256 Luma-Werte mal alle 256 U und V (je Matrix und Bereich) in einem Bild je U-Wert.
    #[test]
    fn simd_matches_table_path_exhaustive() {
        if !is_x86_feature_detected!("sse4.1") || !is_x86_feature_detected!("ssse3") {
            return;
        }
        for matrix in [
            ColorMatrix::Bt709,
            ColorMatrix::Bt601,
            ColorMatrix::Fcc,
            ColorMatrix::Smpte240m,
            ColorMatrix::Bt2020Nc,
        ] {
            for full in [false, true] {
                let conv = YuvToRgb::new(matrix, full);
                // Breite 32 (16 Paare): zwei Blöcke; Höhe 2 (eine Chroma-Zeile). Je Bild 16 feste Paare.
                let (width, height) = (32usize, 2usize);
                for uu in 0..256usize {
                    for v0 in (0..256usize).step_by(16) {
                        let u = vec![uu as u8; 16];
                        let v: Vec<u8> = (0..16).map(|i| (v0 + i) as u8).collect();
                        for l0 in (0..256usize).step_by(64) {
                            let y: Vec<u8> = (0..64).map(|i| ((l0 + i * 5) & 255) as u8).collect();
                            let y16: Vec<u16> = y.iter().map(|&b| u16::from(b)).collect();
                            let mut a = vec![0u8; 192];
                            let mut b = vec![1u8; 192];
                            conv.convert_planar(
                                Subsampling::Yuv420,
                                width,
                                height,
                                &y,
                                &u,
                                &v,
                                &mut a,
                            )
                            .unwrap();
                            conv.convert_planar(
                                Subsampling::Yuv420,
                                width,
                                height,
                                &y16,
                                &u,
                                &v,
                                &mut b,
                            )
                            .unwrap();
                            assert_eq!(a, b, "{matrix:?} full={full} u={uu} v0={v0} l0={l0}");
                        }
                    }
                }
            }
        }
    }
}
