//! PDQ-Hash pro Frame und Video-Fingerprint.

use std::fmt::Write;
use std::path::Path;

use anyhow::{Result, ensure};
use pdqhash::image::{DynamicImage, RgbImage};
use serde::{Deserialize, Serialize};

use crate::ingest::{self, Sampling};

/// PDQ-Hash, 256 Bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct PdqHash(pub [u8; 32]);

impl From<PdqHash> for String {
    fn from(hash: PdqHash) -> Self {
        hash.to_hex()
    }
}

impl TryFrom<String> for PdqHash {
    type Error = &'static str;

    fn try_from(hex: String) -> Result<Self, Self::Error> {
        const ERROR: &str = "PDQ-Hash muss aus 64 Hex-Zeichen bestehen";
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ERROR);
        }
        let mut bytes = [0; 32];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|_| ERROR)?;
        }
        Ok(Self(bytes))
    }
}

impl PdqHash {
    /// Hamming-Distanz (0..=256).
    pub fn distance(&self, other: &Self) -> u32 {
        self.0
            .iter()
            .zip(&other.0)
            .map(|(a, b)| (a ^ b).count_ones())
            .sum()
    }

    pub fn to_hex(&self) -> String {
        self.0.iter().fold(String::with_capacity(64), |mut s, b| {
            // Schreiben in einen String kann nicht fehlschlagen.
            let _ = write!(s, "{b:02x}");
            s
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameHash {
    pub frame: u64,
    pub seconds: f64,
    /// PDQ-Qualität 0..=100 (Skala wie bei Meta).
    pub quality: u8,
    pub hash: PdqHash,
    /// Anzahl aufeinanderfolgender gehashter Frames, die hier zusammengefasst sind (siehe
    /// [`crate::matching::merge_similar`]). Einzelne Frames haben 1.
    #[serde(default = "one")]
    pub run: u32,
}

fn one() -> u32 {
    1
}

pub fn hash_image(image: RgbImage) -> (PdqHash, u8) {
    let (hash, quality) = pdqhash::generate_pdq_full_size(&DynamicImage::ImageRgb8(image));
    (PdqHash(hash), (quality * 100.0) as u8)
}

/// Hasht ein Video. Siehe [`Sampling`] für die Frame-Auswahl; `seconds` stammt aus den Zeitstempeln
/// (siehe [`ingest::for_each_frame`]), `frame` ist die Nummer des dekodierten Frames.
pub fn hash_video(path: &Path, sampling: Sampling) -> Result<Vec<FrameHash>> {
    let rate = ingest::frame_rate(path)?;
    let mut frames = Vec::new();
    // Die Zeiten liegen erst nach dem Dekodieren vor und werden dann eingetragen.
    let times = ingest::for_each_frame(path, rate, sampling, |frame| {
        let (hash, quality) = hash_image(frame.image);
        frames.push(FrameHash {
            frame: frame.number,
            seconds: 0.0,
            quality,
            hash,
            run: 1,
        });
    })?;
    ensure!(!frames.is_empty(), "keine Frames in {}", path.display());
    ensure!(
        times.len() == frames.len(),
        "Zeitstempel passen nicht zu den Frames"
    );
    for (frame, seconds) in frames.iter_mut().zip(times) {
        frame.seconds = seconds;
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdqhash::image::Rgb;

    /// Glattes, unregelmäßiges Muster, unabhängig von der Auflösung.
    fn pattern(size: u32) -> RgbImage {
        RgbImage::from_fn(size, size, |x, y| {
            let (x, y) = (x as f32 / size as f32, y as f32 / size as f32);
            let wave = (13.0 * x * x + 5.0 * y).sin()
                + (17.0 * x * y + 3.0 * x).cos()
                + (11.0 * y * y - 7.0 * x).sin();
            Rgb([(128.0 + 40.0 * wave) as u8; 3])
        })
    }

    #[test]
    fn scaled_image_stays_close() {
        let (a, _) = hash_image(pattern(512));
        let (b, _) = hash_image(pattern(256));
        assert!(a.distance(&b) <= 31, "Distanz {}", a.distance(&b));
    }

    #[test]
    fn flat_image_has_no_quality() {
        let (_, quality) = hash_image(RgbImage::from_pixel(128, 128, Rgb([0, 0, 0])));
        assert_eq!(quality, 0);
    }

    #[test]
    fn distance_and_hex() {
        let zero = PdqHash([0; 32]);
        let ones = PdqHash([0xff; 32]);
        assert_eq!(zero.distance(&ones), 256);
        assert_eq!(ones.to_hex(), "f".repeat(64));
        assert_eq!(PdqHash::try_from(ones.to_hex()), Ok(ones));
        assert!(PdqHash::try_from("ff".to_owned()).is_err());
    }
}
