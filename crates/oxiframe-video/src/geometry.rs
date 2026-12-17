//! Bildgeometrie wie die CLI sie vor der Wandlung herstellt: Container-Beschnitt (`crop`-Filter) und
//! automatische Drehung (`transpose`/`hflip`/`vflip` nach der Display Matrix).
//!
//! Die CLI (ffmpeg 8, `autorotate` und `apply_cropping=all` sind Standard) baut vor `scale` zuerst
//! `crop=w=iw-L-R:h=ih-T-B:x=L:y=T` (Container-Beschnitt: Matroska `PixelCrop*`, MP4 `clap`), dann je nach
//! Display Matrix `transpose`, `hflip` oder `vflip` (`ffmpeg_filter.c`). Beides wirkt auf das YUV-Bild.
//! Weil `crop` ohne `exact` Ursprung und Maße auf das Chroma-Raster abrundet und `transpose`/`hflip`/`vflip`
//! bei geraden Maßen 2×2-Chromablöcke als Blöcke erhalten, ist „erst nach RGB wandeln, dann beschneiden und
//! drehen“ pixelgleich zu „erst YUV beschneiden und drehen, dann wandeln“ (die Tabellenwandlung ist
//! pixelweise). Gemessen gegen die CLI in `tests/geometry.rs`.

/// Container-Beschnitt in Pixeln (wie `AV_PKT_DATA_FRAME_CROPPING`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Crop {
    pub top: u32,
    pub bottom: u32,
    pub left: u32,
    pub right: u32,
}

/// Obergrenze je Rand; ffmpeg rechnet im Filtergraph mit `int`, alles darüber ist Unsinn.
const MAX_CROP: u32 = 1 << 16;

impl Crop {
    pub fn is_zero(&self) -> bool {
        self.top == 0 && self.bottom == 0 && self.left == 0 && self.right == 0
    }

    /// Rechteck `(x, y, w, h)` wie `vf_crop` (ohne `exact`) auf einem Bild `iw`×`ih`; `hsub`/`vsub` sind
    /// die log2-Chroma-Teiler des Pixelformats (4:2:0: 1/1, 4:2:2: 1/0). `None`, wenn ffmpeg den Filter
    /// ablehnt (Breite oder Höhe ≤ 0 oder größer als das Bild).
    pub fn rect(&self, iw: u32, ih: u32, hsub: u32, vsub: u32) -> Option<(u32, u32, u32, u32)> {
        if [self.top, self.bottom, self.left, self.right]
            .iter()
            .any(|&v| v > MAX_CROP)
        {
            return None;
        }
        let (iw, ih) = (i64::from(iw), i64::from(ih));
        let mask = |n: i64, sub: u32| n & !((1i64 << sub) - 1);
        let w = mask(iw - i64::from(self.left) - i64::from(self.right), hsub);
        let h = mask(ih - i64::from(self.top) - i64::from(self.bottom), vsub);
        if w <= 0 || h <= 0 || w > iw || h > ih {
            return None;
        }
        // Je Bild: x = L, y = T, begrenzt auf das Bild, dann abgerundet.
        let mut x = i64::from(self.left).max(0);
        let mut y = i64::from(self.top).max(0);
        if x + w > iw {
            x = iw - w;
        }
        if y + h > ih {
            y = ih - h;
        }
        Some((
            mask(x, hsub) as u32,
            mask(y, vsub) as u32,
            w as u32,
            h as u32,
        ))
    }
}

/// Drehung/Spiegelung, die die CLI per Display Matrix einfügt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transform {
    #[default]
    None,
    HFlip,
    VFlip,
    /// `hflip` plus `vflip`.
    Rot180,
    /// `transpose=clock`: 90° im Uhrzeigersinn.
    Clock,
    /// `transpose=cclock`: 90° gegen den Uhrzeigersinn.
    CClock,
    /// `transpose=cclock_flip` (Spiegelung an der Hauptdiagonale).
    CClockFlip,
    /// `transpose=clock_flip` (Spiegelung an der Nebendiagonale).
    ClockFlip,
}

const U: i32 = 1 << 16;

impl Transform {
    /// Vertauscht der Filter Breite und Höhe?
    pub fn swaps_dims(self) -> bool {
        matches!(
            self,
            Self::Clock | Self::CClock | Self::CClockFlip | Self::ClockFlip
        )
    }

    /// Wie `fftools` (`get_rotation` und die Auswahl in `ffmpeg_filter.c`) aus einer Display Matrix.
    /// Nur Matrizen, deren 2×2-Teil genau eine der acht Dreh-/Spiegelmatrizen mit Einheitsbeträgen ist,
    /// werden angenommen; andere Winkel (ffmpeg dreht dann mit `rotate` und Interpolation) und
    /// Skalierungen sind `Err`. Eine Matrix mit einer Nullspalte (ffmpeg: NaN-Winkel) ändert nichts.
    pub fn from_matrix(m: &[i32; 9]) -> Result<Self, &'static str> {
        let (a, b, c, d) = (m[0], m[1], m[3], m[4]);
        if (a == 0 && c == 0) || (b == 0 && d == 0) {
            return Ok(Self::None);
        }
        Ok(match (a, b, c, d) {
            (U, 0, 0, U) => Self::None,
            (U, 0, 0, v) if v == -U => Self::VFlip,
            (h, 0, 0, U) if h == -U => Self::HFlip,
            (h, 0, 0, v) if h == -U && v == -U => Self::Rot180,
            (0, U, c, 0) if c == -U => Self::Clock,
            (0, U, U, 0) => Self::CClockFlip,
            (0, b, U, 0) if b == -U => Self::CClock,
            (0, b, c, 0) if b == -U && c == -U => Self::ClockFlip,
            _ => return Err("Display Matrix ist keine Drehung um 90 Grad oder Spiegelung"),
        })
    }

    /// Aus H.264-SEI „Display Orientation“ (`hflip`, `vflip`, Winkel gegen den Uhrzeigersinn in
    /// 2⁻¹⁶ Umdrehungen). Die Matrix entsteht wie in `ff_h2645_sei_to_frame`
    /// (`av_display_rotation_set` plus `av_display_matrix_flip`), nur in ganzen Vierteldrehungen.
    pub fn from_sei(hflip: bool, vflip: bool, anticlockwise: u32) -> Result<Self, &'static str> {
        if !anticlockwise.is_multiple_of(16384) {
            return Err("SEI Display Orientation: Winkel kein Vielfaches von 90 Grad");
        }
        let quarter = (anticlockwise / 16384) as i32;
        let hs = if hflip { -1 } else { 1 };
        let vs = if vflip { -1 } else { 1 };
        // angle' = -angle * hs * vs (Grad), als Vierteldrehungen modulo 4.
        let k = (-quarter * hs * vs).rem_euclid(4);
        let (cos, sin) = [(1, 0), (0, 1), (-1, 0), (0, -1)][k as usize];
        let mut m = [0i32; 9];
        m[0] = cos * U * hs;
        m[1] = sin * U * vs;
        m[3] = -sin * U * hs;
        m[4] = cos * U * vs;
        m[8] = 1 << 30;
        Self::from_matrix(&m)
    }

    /// Wendet die Abbildung auf ein RGB24-Bild `w`×`h` an; `out` hat dieselbe Größe (Breite und Höhe
    /// vertauscht bei [`swaps_dims`](Self::swaps_dims)).
    pub fn apply(self, rgb: &[u8], w: usize, h: usize, out: &mut [u8]) {
        debug_assert!(rgb.len() == w * h * 3 && out.len() == rgb.len());
        let ow = if self.swaps_dims() { h } else { w };
        for y in 0..(if self.swaps_dims() { w } else { h }) {
            for x in 0..ow {
                let (sx, sy) = self.source(x, y, w, h);
                let (s, d) = (3 * (sy * w + sx), 3 * (y * ow + x));
                out[d..d + 3].copy_from_slice(&rgb[s..s + 3]);
            }
        }
    }

    /// Wie [`apply`](Self::apply) für eine Ebene mit einer Probe je Punkt (Beschnitt und Drehung auf den
    /// YUV-Ebenen vor dem Skalieren, `scale.rs`). Bei 4:2:0 und geraden Maßen dreht ffmpeg die Chroma-Ebenen
    /// je für sich, genau so.
    pub fn apply_plane<T: Copy>(self, plane: &[T], w: usize, h: usize, out: &mut [T]) {
        debug_assert!(plane.len() == w * h && out.len() == plane.len());
        let ow = if self.swaps_dims() { h } else { w };
        for y in 0..(if self.swaps_dims() { w } else { h }) {
            for x in 0..ow {
                let (sx, sy) = self.source(x, y, w, h);
                out[y * ow + x] = plane[sy * w + sx];
            }
        }
    }

    /// Quellpunkt `(sx, sy)` für den Ausgabepunkt `(x, y)` eines Bildes `w`×`h`.
    fn source(self, x: usize, y: usize, w: usize, h: usize) -> (usize, usize) {
        match self {
            Self::None => (x, y),
            Self::HFlip => (w - 1 - x, y),
            Self::VFlip => (x, h - 1 - y),
            Self::Rot180 => (w - 1 - x, h - 1 - y),
            Self::Clock => (y, h - 1 - x),
            Self::CClock => (w - 1 - y, x),
            Self::CClockFlip => (y, x),
            Self::ClockFlip => (w - 1 - y, h - 1 - x),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_rounding_like_vf_crop() {
        // 4:2:0, 640x360: oben 5 -> y 4, Höhe 355 -> 354.
        let c = Crop {
            top: 5,
            ..Default::default()
        };
        assert_eq!(c.rect(640, 360, 1, 1), Some((0, 4, 640, 354)));
        let c = Crop {
            bottom: 8,
            ..Default::default()
        };
        assert_eq!(c.rect(640, 360, 1, 1), Some((0, 0, 640, 352)));
        let c = Crop {
            left: 3,
            right: 2,
            top: 1,
            bottom: 1,
        };
        assert_eq!(c.rect(640, 360, 1, 1), Some((2, 0, 634, 358)));
        // 4:2:2: Höhe wird nicht abgerundet.
        assert_eq!(c.rect(640, 360, 1, 0), Some((2, 1, 634, 358)));
        // Unsinn.
        let c = Crop {
            left: 700,
            ..Default::default()
        };
        assert_eq!(c.rect(640, 360, 1, 1), None);
        let c = Crop {
            top: 360,
            ..Default::default()
        };
        assert_eq!(c.rect(640, 360, 1, 1), None);
    }

    #[test]
    fn matrices_like_ffmpeg() {
        let m = |a, b, c, d| [a, b, 0, c, d, 0, 0, 0, 1 << 30];
        assert_eq!(Transform::from_matrix(&m(U, 0, 0, U)), Ok(Transform::None));
        assert_eq!(
            Transform::from_matrix(&m(U, 0, 0, -U)),
            Ok(Transform::VFlip)
        );
        assert_eq!(
            Transform::from_matrix(&m(-U, 0, 0, U)),
            Ok(Transform::HFlip)
        );
        assert_eq!(
            Transform::from_matrix(&m(-U, 0, 0, -U)),
            Ok(Transform::Rot180)
        );
        assert_eq!(
            Transform::from_matrix(&m(0, U, -U, 0)),
            Ok(Transform::Clock)
        );
        assert_eq!(
            Transform::from_matrix(&m(0, U, U, 0)),
            Ok(Transform::CClockFlip)
        );
        assert_eq!(
            Transform::from_matrix(&m(0, -U, U, 0)),
            Ok(Transform::CClock)
        );
        assert_eq!(
            Transform::from_matrix(&m(0, -U, -U, 0)),
            Ok(Transform::ClockFlip)
        );
        assert!(Transform::from_matrix(&m(2 * U, 0, 0, 2 * U)).is_err());
        assert!(Transform::from_matrix(&m(U, U, 0, U)).is_err());
        // Nullspalte: ffmpeg-Winkel NaN, keine Drehung.
        assert_eq!(Transform::from_matrix(&m(0, 0, 0, 0)), Ok(Transform::None));
    }

    #[test]
    fn sei_angles() {
        // 90 Grad gegen den Uhrzeigersinn = transpose=cclock.
        assert_eq!(
            Transform::from_sei(false, false, 16384),
            Ok(Transform::CClock)
        );
        assert_eq!(
            Transform::from_sei(false, false, 32768),
            Ok(Transform::Rot180)
        );
        assert_eq!(
            Transform::from_sei(false, false, 49152),
            Ok(Transform::Clock)
        );
        assert_eq!(Transform::from_sei(true, false, 0), Ok(Transform::HFlip));
        assert_eq!(Transform::from_sei(false, true, 0), Ok(Transform::VFlip));
        assert_eq!(Transform::from_sei(true, true, 0), Ok(Transform::Rot180));
        assert!(Transform::from_sei(false, false, 100).is_err());
    }

    #[test]
    fn apply_maps_pixels() {
        // 3x2: Pixel i hat den Wert i.
        let img: Vec<u8> = (0..6u8).flat_map(|v| [v, v, v]).collect();
        let run = |t: Transform| -> Vec<u8> {
            let mut out = vec![0; img.len()];
            t.apply(&img, 3, 2, &mut out);
            out.chunks(3).map(|p| p[0]).collect()
        };
        assert_eq!(run(Transform::HFlip), [2, 1, 0, 5, 4, 3]);
        assert_eq!(run(Transform::VFlip), [3, 4, 5, 0, 1, 2]);
        assert_eq!(run(Transform::Rot180), [5, 4, 3, 2, 1, 0]);
        // Ausgabe 2 breit, 3 hoch.
        assert_eq!(run(Transform::Clock), [3, 0, 4, 1, 5, 2]);
        assert_eq!(run(Transform::CClock), [2, 5, 1, 4, 0, 3]);
        assert_eq!(run(Transform::CClockFlip), [0, 3, 1, 4, 2, 5]);
        assert_eq!(run(Transform::ClockFlip), [5, 2, 4, 1, 3, 0]);
    }
}
