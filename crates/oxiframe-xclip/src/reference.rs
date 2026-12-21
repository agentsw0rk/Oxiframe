//! Veröffentlichter Testvektor der Transformers (`tests/models/x_clip/test_modeling_x_clip.py`) und die dafür
//! nötigen Hilfen: `.npy`-Eingabe lesen, Texte mit dem CLIP-BPE-Tokenizer in Token wandeln.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use candle_core::{DType, Device, Tensor};

use crate::preprocess::Normalise;

/// Texte des Tests `test_inference`.
pub const TEXTS: [&str; 3] = ["playing sports", "eating spaghetti", "go shopping"];
/// Erwartete `logits_per_video` des Tests `test_inference` (Toleranz 1e-3).
pub const EXPECTED_LOGITS: [f32; 3] = [14.0181, 20.2771, 14.4776];
/// Erwartetes `vision_model_output.last_hidden_state[0, :3, :3]` des Tests `test_inference_interpolate_pos_encoding`
/// (Eingabe 180×180, Toleranz 2e-4).
pub const EXPECTED_HIDDEN: [[f32; 3]; 3] = [
    [0.0126, 0.2109, 0.0609],
    [0.0448, 0.5862, -0.1688],
    [-0.0881, 0.8525, -0.3044],
];

/// Liest `eating_spaghetti_8_frames.npy` (uint8, `[F, H, W, 3]`) mit `candle_core::npy`; die Datei wird nur
/// als Zahlenfeld gelesen (candle lehnt Objekt-Arrays ab).
pub fn read_video_npy(path: &Path) -> Result<(Vec<u8>, [usize; 4])> {
    let t = Tensor::read_npy(path).with_context(|| format!("{} nicht lesbar", path.display()))?;
    ensure!(
        t.dtype() == DType::U8,
        "erwartet uint8, gefunden {:?}",
        t.dtype()
    );
    let d = t
        .dims4()
        .context("erwartet 4 Dimensionen [Frames, Höhe, Breite, 3]")?;
    ensure!(d.3 == 3, "erwartet 3 Kanäle");
    Ok((t.flatten_all()?.to_vec1::<u8>()?, [d.0, d.1, d.2, d.3]))
}

/// Verarbeitet rohe Frames wie der Prozessor (kurze Seite auf `size`, Zuschnitt, Normierung) zu `[1, F, 3, size, size]`.
pub fn video_tensor(
    raw: &[u8],
    dims: [usize; 4],
    norm: &Normalise,
    size: usize,
    device: &Device,
) -> Result<Tensor> {
    let [f, h, w, _] = dims;
    let frame_bytes = h * w * 3;
    ensure!(
        raw.len() == f * frame_bytes,
        "Puffer passt nicht zu den Maßen"
    );
    let mut data = Vec::with_capacity(f * 3 * size * size);
    for frame in raw.chunks_exact(frame_bytes) {
        data.extend(norm.process_raw(frame, (w, h), size)?);
    }
    Ok(Tensor::from_vec(data, (1, f, 3, size, size), device)?)
}

/// Token-Kennungen je Text mit Anfangs- und Endtoken (CLIP-BPE aus `tokenizer.json`).
pub fn tokenise(dir: &Path, texts: &[&str]) -> Result<Vec<Vec<u32>>> {
    let tok = tokenizers::Tokenizer::from_file(dir.join("tokenizer.json"))
        .map_err(|e| anyhow::anyhow!("tokenizer.json nicht lesbar: {e}"))?;
    texts
        .iter()
        .map(|t| {
            let enc = tok
                .encode(*t, true)
                .map_err(|e| anyhow::anyhow!("Tokenisieren: {e}"))?;
            Ok(enc.get_ids().to_vec())
        })
        .collect()
}
