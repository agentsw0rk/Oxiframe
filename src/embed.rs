//! Bild-Embeddings mit SigLIP (rein in Rust über `candle`, ohne Python).
//!
//! Die Gewichte (`model.safetensors` von `google/siglip-base-patch16-224`,
//! Apache-2.0) liegen in einem lokalen Ordner und nicht im Repository.
//! Frames müssen bereits 224×224 groß sein (`Sampling::downsample`);
//! Skalieren übernimmt ffmpeg, wie es auch der HF-Prozessor tut (Stauchen,
//! kein Seitenverhältnis erhalten).

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::siglip;
use pdqhash::image::RgbImage;

/// Kantenlänge, die das Modell erwartet.
pub const INPUT_SIZE: u32 = 224;
/// Länge eines Embeddings.
pub const DIMENSIONS: usize = 768;

pub struct Embedder {
    model: siglip::Model,
    device: Device,
}

impl Embedder {
    /// Lädt `model.safetensors` aus `dir` (CPU).
    pub fn load(dir: &Path) -> Result<Self> {
        let file = dir.join("model.safetensors");
        let bytes = std::fs::read(&file)
            .with_context(|| format!("Modell {} nicht lesbar", file.display()))?;
        let device = Device::Cpu;
        let vb = VarBuilder::from_buffered_safetensors(bytes, DType::F32, &device)
            .context("Gewichte ungültig")?;
        let config = siglip::Config::base_patch16_224();
        let model =
            siglip::Model::new(&config, vb).context("Modell passt nicht zu den Gewichten")?;
        Ok(Self { model, device })
    }

    /// Embeddings (L2-normiert, Länge [`DIMENSIONS`]) für Bilder der Größe 224×224.
    pub fn embed(&self, images: &[RgbImage]) -> Result<Vec<Vec<f32>>> {
        if images.is_empty() {
            return Ok(Vec::new());
        }
        let size = INPUT_SIZE as usize;
        let mut data = Vec::with_capacity(images.len() * size * size * 3);
        for image in images {
            if image.dimensions() != (INPUT_SIZE, INPUT_SIZE) {
                bail!(
                    "Bild hat {}×{}, erwartet {INPUT_SIZE}×{INPUT_SIZE}",
                    image.width(),
                    image.height()
                );
            }
            // Wie der SigLIP-Prozessor: Pixel / 127.5 - 1 (Mittelwert und Streuung 0.5).
            data.extend(image.as_raw().iter().map(|&p| f32::from(p) / 127.5 - 1.0));
        }
        let batch = Tensor::from_vec(data, (images.len(), size, size, 3), &self.device)?
            .permute((0, 3, 1, 2))?
            .contiguous()?;
        let features = self.model.get_image_features(&batch)?;
        let norms = features.sqr()?.sum_keepdim(1)?.sqrt()?;
        let rows = features.broadcast_div(&norms)?.to_vec2::<f32>()?;
        ensure!(
            rows.iter().all(|row| row.len() == DIMENSIONS),
            "unerwartete Embedding-Länge"
        );
        Ok(rows)
    }
}

/// Kosinus-Ähnlichkeit zweier normierter Embeddings (Skalarprodukt).
pub fn similarity(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Embedding eines Frames mit Zeitstempel.
#[derive(Debug, Clone)]
pub struct FrameEmbedding {
    pub seconds: f64,
    pub vector: Vec<f32>,
}

const BATCH: usize = 16;

/// Embeddings für ein Video, ein Frame alle `seconds_per_frame` Sekunden (0 = jeder Frame).
pub fn embed_video(
    embedder: &Embedder,
    path: &Path,
    seconds_per_frame: f64,
) -> Result<Vec<FrameEmbedding>> {
    let rate = crate::ingest::frame_rate(path)?;
    let sampling = crate::ingest::Sampling {
        seconds_per_hash: seconds_per_frame,
        downsample: Some((INPUT_SIZE, INPUT_SIZE)),
    };
    let mut vectors: Vec<Vec<f32>> = Vec::new();
    let mut pending: Vec<RgbImage> = Vec::new();
    let flush = |pending: &mut Vec<RgbImage>, vectors: &mut Vec<Vec<f32>>| {
        vectors.extend(embedder.embed(pending)?);
        pending.clear();
        Ok::<(), anyhow::Error>(())
    };
    let mut error = None;
    // Die Zeiten liegen erst nach dem Dekodieren vor und werden danach zugeordnet.
    let times = crate::ingest::for_each_frame(path, rate, sampling, |frame| {
        if error.is_some() {
            return;
        }
        pending.push(frame.image);
        if pending.len() >= BATCH
            && let Err(e) = flush(&mut pending, &mut vectors)
        {
            error = Some(e);
        }
    })?;
    if let Some(e) = error {
        return Err(e);
    }
    flush(&mut pending, &mut vectors)?;
    ensure!(
        times.len() == vectors.len(),
        "Zeitstempel passen nicht zu den Frames"
    );
    Ok(times
        .into_iter()
        .zip(vectors)
        .map(|(seconds, vector)| FrameEmbedding { seconds, vector })
        .collect())
}

/// Ergebnis eines Embedding-Vergleichs.
#[derive(Debug, Clone)]
pub struct EmbeddingComparison {
    /// Anteil der Anfrage-Frames mit einem ähnlichen Ziel-Frame.
    pub query_in_target: f64,
    /// Anteil der Ziel-Frames mit einem ähnlichen Anfrage-Frame.
    pub target_in_query: f64,
    /// `(Anfrage-Zeit, Ziel-Zeit)`: je Anfrage-Frame der beste Zielframe, falls
    /// seine Ähnlichkeit ≥ Schwelle ist (höchstens ein Paar je Anfrage-Frame).
    pub pairs: Vec<(f64, f64)>,
}

/// Brute-Force-Vergleich zweier Videos über Kosinus-Ähnlichkeit.
pub fn compare_embeddings(
    query: &[FrameEmbedding],
    target: &[FrameEmbedding],
    threshold: f32,
) -> Option<EmbeddingComparison> {
    if query.is_empty() || target.is_empty() {
        return None;
    }
    // Nur der beste Treffer je Frame zählt: ein Frame, der vielen Zielframes
    // ähnelt (selbstähnliches Material), erzeugt so ein Paar statt Dutzender.
    let best = |from: &[FrameEmbedding], to: &[FrameEmbedding]| -> Vec<Option<usize>> {
        from.iter()
            .map(|f| {
                let (j, s) = to
                    .iter()
                    .enumerate()
                    .map(|(j, t)| (j, similarity(&f.vector, &t.vector)))
                    .fold((0, f32::NEG_INFINITY), |a, b| if b.1 > a.1 { b } else { a });
                (s >= threshold).then_some(j)
            })
            .collect()
    };
    let q_best = best(query, target);
    let t_best = best(target, query);
    let pairs = q_best
        .iter()
        .enumerate()
        .filter_map(|(i, j)| j.map(|j| (query[i].seconds, target[j].seconds)))
        .collect();
    let query_hit: Vec<bool> = q_best.iter().map(|b| b.is_some()).collect();
    let target_hit: Vec<bool> = t_best.iter().map(|b| b.is_some()).collect();
    let share = |hits: &[bool]| hits.iter().filter(|&&h| h).count() as f64 / hits.len() as f64;
    Some(EmbeddingComparison {
        query_in_target: share(&query_hit),
        target_in_query: share(&target_hit),
        pairs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seconds: f64, vector: [f32; 2]) -> FrameEmbedding {
        FrameEmbedding {
            seconds,
            vector: vector.to_vec(),
        }
    }

    #[test]
    fn similarity_of_normalised_vectors() {
        let a = [1.0, 0.0];
        let b = [0.6, 0.8];
        assert!((similarity(&a, &a) - 1.0).abs() < 1e-6);
        assert!((similarity(&a, &b) - 0.6).abs() < 1e-6);
        assert!(similarity(&a, &[0.0, 1.0]).abs() < 1e-6);
    }

    #[test]
    fn compare_with_handmade_vectors() {
        let query = [frame(0.0, [1.0, 0.0]), frame(1.0, [0.0, 1.0])];
        let target = [
            frame(10.0, [1.0, 0.0]),
            frame(11.0, [0.6, 0.8]),
            frame(12.0, [-1.0, 0.0]),
        ];
        let result = compare_embeddings(&query, &target, 0.9).unwrap();
        assert_eq!(result.pairs, vec![(0.0, 10.0)]);
        assert!((result.query_in_target - 0.5).abs() < 1e-9);
        assert!((result.target_in_query - 1.0 / 3.0).abs() < 1e-9);

        let loose = compare_embeddings(&query, &target, 0.5).unwrap();
        assert_eq!(loose.pairs, vec![(0.0, 10.0), (1.0, 11.0)]);
        assert!((loose.query_in_target - 1.0).abs() < 1e-9);

        assert!(compare_embeddings(&[], &target, 0.9).is_none());
        assert!(compare_embeddings(&query, &[], 0.9).is_none());
    }

    #[test]
    fn only_best_hit_per_query_frame() {
        let query = [frame(0.0, [1.0, 0.0])];
        let target = [
            frame(5.0, [0.95, 0.312]),
            frame(6.0, [1.0, 0.0]),
            frame(7.0, [0.99, 0.141]),
        ];
        let r = compare_embeddings(&query, &target, 0.9).unwrap();
        assert_eq!(r.pairs, vec![(0.0, 6.0)]);
        assert!((r.target_in_query - 1.0).abs() < 1e-9);
    }
}
