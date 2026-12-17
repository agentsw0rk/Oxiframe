//! Entwicklungswerkzeug: die alte ffmpeg-Hashkette von `oxiframe` als Referenz für Tests.
//!
//! `ingest` ist eine Kopie des alten `src/ingest.rs` (ffmpeg/ffprobe als Unterprozess), [`hash_video`]
//! die des alten `src/hash.rs::hash_video`. Das Crate hängt nur von `oxiframe-core` und `image` ab (kein Zyklus
//! zum Wurzelcrate, das es als `[dev-dependencies]` einbindet); `Sampling` ist daher ein eigener, gleich
//! aufgebauter Typ. Nie Teil der Release-Binärdatei `oxiframe`.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use image::RgbImage;

pub use oxiframe_core::hash::{FrameHash, PdqHash};

pub mod ingest;

pub use ingest::Sampling;

/// PDQ-Hash und Qualität eines Frames in seiner Originalgröße (Kopie von `oxiframe::hash::hash_image`).
pub fn hash_image(image: &RgbImage) -> Result<(PdqHash, u8)> {
    let (w, h) = image.dimensions();
    oxiframe_core::pdq::hash_rgb24(w, h, image.as_raw()).with_context(|| {
        format!(
            "Frame {w}x{h} zu klein für PDQ (mindestens {} Pixel je Kante)",
            oxiframe_core::pdq::MIN_DIM
        )
    })
}

/// Hasht ein Video über ffmpeg (Kopie des alten `oxiframe::hash::hash_video`). Siehe [`Sampling`] für die
/// Frame-Auswahl; `seconds` stammt aus den Zeitstempeln (siehe [`ingest::for_each_frame`]), `frame` ist die
/// Nummer des dekodierten Frames.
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
