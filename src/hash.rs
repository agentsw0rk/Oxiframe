//! PDQ-Hash pro Frame und Video-Fingerprint. Die Typen [`PdqHash`] und [`FrameHash`] liegen im
//! Kern (`oxiframe-core`), hier steht das Hashen aus Bildern und Videos.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use image::RgbImage;

pub use oxiframe_core::hash::{FrameHash, PdqHash};

use crate::ingest::{self, Sampling};

/// PDQ-Hash und Qualität eines Frames in seiner Originalgröße (kein Skalieren). Rechnet mit dem schnelleren
/// Port im Kern (`oxiframe_core::pdq`), der bitgleich zu `pdqhash::generate_pdq_full_size` ist (Qualität
/// `(q * 100) as u8`); `pdqhash` selbst dient nur noch als Referenz in den Tests. Fehler bei Kanten unter
/// [`oxiframe_core::pdq::MIN_DIM`] Pixeln.
pub fn hash_image(image: &RgbImage) -> Result<(PdqHash, u8)> {
    let (w, h) = image.dimensions();
    oxiframe_core::pdq::hash_rgb24(w, h, image.as_raw()).with_context(|| {
        format!(
            "Frame {w}x{h} zu klein für PDQ (mindestens {} Pixel je Kante)",
            oxiframe_core::pdq::MIN_DIM
        )
    })
}

/// Hasht ein Video. Siehe [`Sampling`] für die Frame-Auswahl; `seconds` stammt aus den Zeitstempeln
/// (siehe [`ingest::for_each_frame`]), `frame` ist die Nummer des dekodierten Frames.
pub fn hash_video(path: &Path, sampling: Sampling) -> Result<Vec<FrameHash>> {
    let rate = ingest::frame_rate(path)?;
    let mut frames = Vec::new();
    let mut failure = None;
    // Die Zeiten liegen erst nach dem Dekodieren vor und werden dann eingetragen.
    let times = ingest::for_each_frame(path, rate, sampling, |frame| {
        let (hash, quality) = match hash_image(&frame.image) {
            Ok(result) => result,
            Err(error) => {
                failure.get_or_insert(error);
                return;
            }
        };
        frames.push(FrameHash {
            frame: frame.number,
            seconds: 0.0,
            quality,
            hash,
            run: 1,
        });
    })?;
    if let Some(error) = failure {
        return Err(error);
    }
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
    use image::Rgb;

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
        let (a, _) = hash_image(&pattern(512)).unwrap();
        let (b, _) = hash_image(&pattern(256)).unwrap();
        assert!(a.distance(&b) <= 31, "Distanz {}", a.distance(&b));
    }

    #[test]
    fn flat_image_has_no_quality() {
        let (_, quality) = hash_image(&RgbImage::from_pixel(128, 128, Rgb([0, 0, 0]))).unwrap();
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
