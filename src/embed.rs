//! Bild-Embeddings mit SigLIP (rein in Rust über `candle`, ohne Python).
//!
//! Die Gewichte (`model.safetensors` von `google/siglip-base-patch16-224`,
//! Apache-2.0) liegen in einem lokalen Ordner und nicht im Repository.
//! Frames müssen bereits 224×224 groß sein (`Sampling::downsample`);
//! Skalieren übernimmt ffmpeg, wie es auch der HF-Prozessor tut (Stauchen,
//! kein Seitenverhältnis erhalten).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::siglip;
use pdqhash::image::RgbImage;

/// Kantenlänge, die das Modell erwartet.
pub const INPUT_SIZE: u32 = 224;
/// Länge eines Embeddings.
pub const DIMENSIONS: usize = 768;

/// FNV-1a mit 128 Bit (keine Kryptografie: Kennung von Modell und Cache-Schlüsseln).
#[derive(Debug, Clone)]
pub struct Fnv128(u128);

impl Default for Fnv128 {
    fn default() -> Self {
        Self(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d)
    }
}

impl Fnv128 {
    pub fn update(&mut self, bytes: &[u8]) {
        const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
        for &b in bytes {
            self.0 = (self.0 ^ u128::from(b)).wrapping_mul(PRIME);
        }
    }

    pub fn finish(&self) -> [u8; 16] {
        self.0.to_le_bytes()
    }
}

/// Kleinbuchstaben-Hex einer Bytefolge.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub struct Embedder {
    model: siglip::Model,
    device: Device,
    model_id: [u8; 16],
}

impl Embedder {
    /// Lädt `model.safetensors` aus `dir` (CPU).
    pub fn load(dir: &Path) -> Result<Self> {
        let file = dir.join("model.safetensors");
        let bytes = std::fs::read(&file)
            .with_context(|| format!("Modell {} nicht lesbar", file.display()))?;
        let mut fnv = Fnv128::default();
        fnv.update(&bytes);
        let model_id = fnv.finish();
        let device = Device::Cpu;
        let vb = VarBuilder::from_buffered_safetensors(bytes, DType::F32, &device)
            .context("Gewichte ungültig")?;
        let config = siglip::Config::base_patch16_224();
        let model =
            siglip::Model::new(&config, vb).context("Modell passt nicht zu den Gewichten")?;
        Ok(Self {
            model,
            device,
            model_id,
        })
    }

    /// Kennung der Gewichte (FNV-1a-128 über `model.safetensors`). Embeddings verschiedener
    /// Modelle sind nicht vergleichbar; der Embedding-Index und der Cache prüfen diese Kennung.
    pub fn model_id(&self) -> [u8; 16] {
        self.model_id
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

const CACHE_MAGIC: &[u8; 8] = b"OXIEMBC1";
/// Magic 8, model_id 16, step f64, n u64, dim u32, Füllung u32.
const CACHE_HEADER: usize = 48;
const MAX_CACHE_DIM: usize = 1 << 16;

/// Schreibt Embeddings eines Videos in eine Cache-Datei (atomar: erst `.tmp`, dann umbenennen).
/// Format `OXIEMBC1` (little-endian): Kopf (Kennung, `model_id`, Abtastabstand `step`, Zahl der
/// Frames, Länge der Vektoren), danach je Frame Sekunden (f64) und die Vektorwerte (f32).
/// Größe und Änderungszeit des Videos stecken im Dateinamen (siehe [`cache_file`]).
pub fn save_embeddings(
    path: &Path,
    model_id: [u8; 16],
    step: f64,
    frames: &[FrameEmbedding],
) -> Result<()> {
    let dim = frames.first().map_or(0, |f| f.vector.len());
    ensure!(dim <= MAX_CACHE_DIM, "Embedding zu lang");
    ensure!(
        frames.iter().all(|f| f.vector.len() == dim),
        "Embeddings haben verschiedene Längen"
    );
    let mut buf = Vec::with_capacity(CACHE_HEADER + frames.len() * (8 + 4 * dim));
    buf.extend_from_slice(CACHE_MAGIC);
    buf.extend_from_slice(&model_id);
    buf.extend_from_slice(&step.to_le_bytes());
    buf.extend_from_slice(&(frames.len() as u64).to_le_bytes());
    buf.extend_from_slice(&(dim as u32).to_le_bytes());
    buf.extend_from_slice(&[0; 4]);
    for f in frames {
        buf.extend_from_slice(&f.seconds.to_le_bytes());
        for x in &f.vector {
            buf.extend_from_slice(&x.to_le_bytes());
        }
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, &buf).with_context(|| format!("{} nicht beschreibbar", tmp.display()))?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    Ok(())
}

/// Liest eine Cache-Datei (`model_id`, `step`, Embeddings). Beschädigte oder abgeschnittene
/// Dateien ergeben einen Fehler, nie einen Absturz.
#[allow(clippy::type_complexity)]
pub fn load_embeddings(path: &Path) -> Result<([u8; 16], f64, Vec<FrameEmbedding>)> {
    let b = fs::read(path).with_context(|| format!("{} nicht lesbar", path.display()))?;
    ensure!(
        b.len() >= CACHE_HEADER && &b[..8] == CACHE_MAGIC,
        "keine Embedding-Cache-Datei"
    );
    let le8 = |at: usize| -> [u8; 8] { b[at..at + 8].try_into().unwrap() };
    let mut model_id = [0u8; 16];
    model_id.copy_from_slice(&b[8..24]);
    let step = f64::from_le_bytes(le8(24));
    let n = u64::from_le_bytes(le8(32));
    let dim = u32::from_le_bytes(b[40..44].try_into().unwrap()) as usize;
    ensure!(
        step.is_finite() && step >= 0.0 && dim <= MAX_CACHE_DIM,
        "Cache-Kopf unplausibel"
    );
    let row = 8 + 4 * dim;
    let expected = usize::try_from(n)
        .ok()
        .and_then(|n| n.checked_mul(row))
        .and_then(|v| v.checked_add(CACHE_HEADER));
    ensure!(
        expected == Some(b.len()),
        "Cache-Datei abgeschnitten oder beschädigt"
    );
    let mut frames = Vec::with_capacity(n as usize);
    for rec in b[CACHE_HEADER..].chunks_exact(row.max(1)).take(n as usize) {
        let seconds = f64::from_le_bytes(rec[..8].try_into().unwrap());
        let vector: Vec<f32> = rec[8..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        ensure!(
            seconds.is_finite() && vector.iter().all(|x| x.is_finite()),
            "Cache-Datei enthält ungültige Werte"
        );
        frames.push(FrameEmbedding { seconds, vector });
    }
    ensure!(frames.len() as u64 == n, "Cache-Datei beschädigt");
    Ok((model_id, step, frames))
}

/// Standard-Cache-Ordner: `$XDG_CACHE_HOME/oxiframe/emb`, sonst `$HOME/.cache/oxiframe/emb`.
pub fn default_cache_dir() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        Some(x) => PathBuf::from(x),
        None => PathBuf::from(std::env::var_os("HOME").filter(|v| !v.is_empty())?).join(".cache"),
    };
    Some(base.join("oxiframe").join("emb"))
}

/// Pfad der Cache-Datei: FNV-Hex aus kanonischem Pfad, Größe, Änderungszeit, Modell und Abstand.
/// Ändert sich eines davon, entsteht ein anderer Name (der alte Eintrag wird nie wiederverwendet).
pub fn cache_file(
    cache_dir: &Path,
    video: &Path,
    step: f64,
    model_id: [u8; 16],
) -> Result<PathBuf> {
    let canonical = fs::canonicalize(video)
        .with_context(|| format!("Video {} nicht lesbar", video.display()))?;
    let meta = fs::metadata(&canonical)?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let mut fnv = Fnv128::default();
    fnv.update(canonical.as_os_str().as_encoded_bytes());
    fnv.update(&[0]);
    fnv.update(&meta.len().to_le_bytes());
    fnv.update(&mtime.to_le_bytes());
    fnv.update(&model_id);
    fnv.update(&step.to_bits().to_le_bytes());
    Ok(cache_dir.join(format!("{}.emb", hex(&fnv.finish()))))
}

/// Wie [`embed_video`], aber mit Cache: Ein passender Eintrag wird gelesen, sonst wird berechnet
/// und gespeichert. Ein Fehler beim Speichern ist nur eine Warnung (Ausgabe auf stderr).
pub fn cached_embed_video(
    embedder: &Embedder,
    video: &Path,
    step: f64,
    cache_dir: &Path,
) -> Result<Vec<FrameEmbedding>> {
    let file = cache_file(cache_dir, video, step, embedder.model_id())?;
    if let Ok((id, s, frames)) = load_embeddings(&file)
        && id == embedder.model_id()
        && s == step
    {
        return Ok(frames);
    }
    let frames = embed_video(embedder, video, step)?;
    let saved = fs::create_dir_all(cache_dir)
        .map_err(anyhow::Error::from)
        .and_then(|()| save_embeddings(&file, embedder.model_id(), step, &frames));
    if let Err(e) = saved {
        eprintln!("Warnung: Embedding-Cache nicht geschrieben: {e:#}");
    }
    Ok(frames)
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

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oxiframe-embc-{}-{tag}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fnv128_known_values() {
        let empty = Fnv128::default();
        assert_eq!(
            empty.finish(),
            0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128.to_le_bytes()
        );
        let (mut a, mut b) = (Fnv128::default(), Fnv128::default());
        a.update(b"abc");
        b.update(b"ab");
        b.update(b"c");
        assert_eq!(a.finish(), b.finish());
        assert_ne!(a.finish(), empty.finish());
    }

    #[test]
    fn cache_roundtrip_and_broken_files() {
        let dir = temp_dir("roundtrip");
        let frames: Vec<FrameEmbedding> = (0..5)
            .map(|i| FrameEmbedding {
                seconds: i as f64 * 0.5,
                vector: (0..7).map(|k| (i * 7 + k) as f32 / 10.0 - 1.0).collect(),
            })
            .collect();
        let id = [7u8; 16];
        let file = dir.join("a.emb");
        save_embeddings(&file, id, 0.5, &frames).unwrap();
        let (id2, step, back) = load_embeddings(&file).unwrap();
        assert_eq!((id2, step), (id, 0.5));
        assert_eq!(back.len(), 5);
        for (a, b) in frames.iter().zip(&back) {
            assert_eq!(a.seconds, b.seconds);
            assert_eq!(a.vector, b.vector);
        }
        // Leere Liste ist gültig.
        save_embeddings(&file, id, 1.0, &[]).unwrap();
        assert!(load_embeddings(&file).unwrap().2.is_empty());
        // Verschiedene Längen werden abgelehnt.
        let mut bad = frames.clone();
        bad[2].vector.pop();
        assert!(save_embeddings(&file, id, 1.0, &bad).is_err());

        // Jede Abkürzung, Müll und falsche Kennung: Fehler, kein Absturz.
        save_embeddings(&file, id, 0.5, &frames).unwrap();
        let bytes = fs::read(&file).unwrap();
        let broken = dir.join("b.emb");
        for cut in (0..bytes.len()).step_by(13) {
            fs::write(&broken, &bytes[..cut]).unwrap();
            assert!(load_embeddings(&broken).is_err(), "Länge {cut}");
        }
        let mut more = bytes.clone();
        more.push(0);
        fs::write(&broken, &more).unwrap();
        assert!(load_embeddings(&broken).is_err());
        let mut wrong = bytes.clone();
        wrong[0] = b'X';
        fs::write(&broken, &wrong).unwrap();
        assert!(load_embeddings(&broken).is_err());
        let mut huge = bytes.clone();
        huge[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        fs::write(&broken, &huge).unwrap();
        assert!(load_embeddings(&broken).is_err());
        let mut nan = bytes.clone();
        nan[CACHE_HEADER..CACHE_HEADER + 8].copy_from_slice(&f64::NAN.to_le_bytes());
        fs::write(&broken, &nan).unwrap();
        assert!(load_embeddings(&broken).is_err());
        assert!(load_embeddings(&dir.join("fehlt.emb")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_file_name_depends_on_inputs() {
        let dir = temp_dir("names");
        let video = dir.join("v.bin");
        fs::write(&video, b"12345").unwrap();
        let a = cache_file(&dir, &video, 1.0, [1; 16]).unwrap();
        assert_eq!(a, cache_file(&dir, &video, 1.0, [1; 16]).unwrap());
        assert_ne!(a, cache_file(&dir, &video, 2.0, [1; 16]).unwrap());
        assert_ne!(a, cache_file(&dir, &video, 1.0, [2; 16]).unwrap());
        fs::write(&video, b"123456").unwrap(); // andere Größe
        assert_ne!(a, cache_file(&dir, &video, 1.0, [1; 16]).unwrap());
        assert!(cache_file(&dir, &dir.join("fehlt"), 1.0, [1; 16]).is_err());
        let _ = fs::remove_dir_all(&dir);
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
