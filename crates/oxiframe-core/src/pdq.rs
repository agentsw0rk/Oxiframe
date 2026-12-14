//! PDQ-Hash und Qualität eines RGB24-Frames (Hashen aus Pixeln, ohne Dekodieren).
//!
//! Das ist genau der Aufruf, den die CLI (`oxiframe hash`) für jeden Frame macht:
//! `pdqhash::generate_pdq_full_size` auf dem Frame in seiner Größe (ohne weiteres Skalieren;
//! `ffmpeg` skaliert vorher) und Qualität `(q * 100) as u8`. `pdqhash` baut für
//! `wasm32-unknown-unknown`, importfrei; die Ergebnisse sind also dieselben Bits wie nativ.

use pdqhash::image::{DynamicImage, RgbImage};

use crate::hash::PdqHash;

/// Kleinste Kantenlänge (wie in `pdqhash`).
pub const MIN_DIM: u32 = 5;

/// Hasht einen RGB24-Frame (`width * height * 3` Bytes, Zeile für Zeile, R-G-B). Gibt Hash und
/// Qualität 0..=100 zurück; `None`, wenn die Größe nicht zu den Pixeln passt oder eine Kante
/// kleiner als [`MIN_DIM`] ist. Das Ergebnis ist bitgleich zu `oxiframe::hash::hash_image`.
pub fn hash_rgb24(width: u32, height: u32, pixels: Vec<u8>) -> Option<(PdqHash, u8)> {
    if width < MIN_DIM || height < MIN_DIM {
        return None;
    }
    let image = RgbImage::from_raw(width, height, pixels)?;
    let (hash, quality) = pdqhash::generate_pdq_full_size(&DynamicImage::ImageRgb8(image));
    Some((PdqHash(hash), (quality * 100.0) as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_sizes() {
        assert!(hash_rgb24(4, 8, vec![0; 96]).is_none());
        assert!(hash_rgb24(8, 8, vec![0; 100]).is_none());
        assert!(hash_rgb24(8, 8, vec![0; 192]).is_some());
    }
}
