//! Index für Bild-Embeddings (SigLIP): exakte Suche, auf der Platte durchsuchbar.
//!
//! Die Vektoren liegen als Matrix in der Datei (f32 oder int8 mit Skala je Vektor), beim Laden
//! wird sie per `mmap` eingeblendet. Die Suche ist ein exakter, blockweiser Scan über alle
//! Frames eines Videos (kein ANN): Kacheln zu 256 Frames werden gegen alle Anfrage-Frames
//! gerechnet, Videos verteilen sich auf Threads. Das Ergebnis hat dieselbe Semantik wie
//! [`crate::embed::compare_embeddings`], nur je Video des Index.
//!
//! # Dateiformat `OXIEMB01`
//!
//! Alles little-endian. Die Vektoren eines Videos liegen zusammenhängend, die Videos in der
//! Reihenfolge der Videoliste (der Bereich eines Videos ist die Präfixsumme der Zähler).
//!
//! ```text
//! Kopf        64 Byte   "OXIEMB01", Frames n u64, Videos u64, Flags u64 (Bit 0: Zeit aus PTS),
//!                       dim u32, dtype u32 (0 = f32, 1 = i8), model_id 16 Byte, 8 Byte reserviert (0)
//! Vektoren    n*dim*Elementgröße Byte, ab Offset 64
//! Metadaten   16 * n    Sekunden f64, Video u32, Skala f32 (f32-Typ: 1.0)
//! Videoliste  je Video  Namenslänge u32, Frames u32, Abtastabstand f64, Name (UTF-8)
//! ```
//!
//! Bei int8 gilt je Vektor `Skala = max|x| / 127` und `q = round(x / Skala)`; der dequantisierte
//! Vektor hat die Norm 1 (bis auf Rundung). Geschrieben wird per Streaming
//! ([`EmbIndexWriter`]): Die Vektoren gehen direkt in eine `.tmp`-Datei, nur Metadaten (16 Byte
//! je Frame) und Videoliste bleiben im Arbeitsspeicher.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use memmap2::Mmap;

use crate::align::{AlignConfig, align_pairs};
use crate::embed::{FrameEmbedding, similarity};
use crate::index::{AlignedMatch, VideoMatch};

const MAGIC: &[u8; 8] = b"OXIEMB01";
const HEADER: usize = 64;
/// Flag im Kopf: Sekunden stammen aus den Zeitstempeln (PTS).
const FLAG_PTS_TIME: u64 = 1;
const META: usize = 16;
const MAX_DIM: usize = 1 << 16;
const MAX_NAME_LEN: usize = 1 << 16;
/// Frames je Kachel beim Scan.
const TILE: usize = 256;
/// Obergrenze der Threads bei der Suche.
const MAX_THREADS: usize = 16;

/// Elementtyp der gespeicherten Vektoren.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dtype {
    F32,
    I8,
}

impl Dtype {
    fn code(self) -> u32 {
        match self {
            Dtype::F32 => 0,
            Dtype::I8 => 1,
        }
    }

    fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Dtype::F32),
            1 => Some(Dtype::I8),
            _ => None,
        }
    }

    fn size(self) -> usize {
        match self {
            Dtype::F32 => 4,
            Dtype::I8 => 1,
        }
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut x = [0; 8];
    x.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(x)
}

fn f32_at(b: &[u8], at: usize) -> f32 {
    f32::from_bits(u32_at(b, at))
}

/// Quantisiert einen Vektor auf int8: `(q, Skala)` mit `Skala = max|x| / 127`.
fn quantize(v: &[f32]) -> (Vec<i8>, f32) {
    let max = v.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    let scale = max / 127.0;
    if scale == 0.0 {
        return (vec![0; v.len()], 0.0);
    }
    let q = v
        .iter()
        .map(|x| (x / scale).round().clamp(-127.0, 127.0) as i8)
        .collect();
    (q, scale)
}

/// Skalarprodukt zweier int8-Vektoren; `b` sind die Bytes direkt aus der Datei (als i8 gelesen).
/// Die Schleife über 32er-Blöcke lässt sich automatisch vektorisieren.
pub fn dot_i8(a: &[i8], b: &[u8]) -> i32 {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let ((ac, ar), (bc, br)) = (a.as_chunks::<32>(), b.as_chunks::<32>());
    let mut acc = 0i32;
    for (x, y) in ac.iter().zip(bc) {
        acc += x
            .iter()
            .zip(y)
            .map(|(&p, &q)| i32::from(p) * i32::from(q as i8))
            .sum::<i32>();
    }
    acc + ar
        .iter()
        .zip(br)
        .map(|(&p, &q)| i32::from(p) * i32::from(q as i8))
        .sum::<i32>()
}

/// Byte-Positionen der Abschnitte.
#[derive(Clone, Copy)]
struct Layout {
    n: usize,
    dim: usize,
    dtype: Dtype,
    meta: usize,
    names: usize,
}

impl Layout {
    fn new(n: usize, dim: usize, dtype: Dtype) -> Option<Self> {
        let vectors = n.checked_mul(dim)?.checked_mul(dtype.size())?;
        let meta = HEADER.checked_add(vectors)?;
        let names = meta.checked_add(n.checked_mul(META)?)?;
        Some(Self {
            n,
            dim,
            dtype,
            meta,
            names,
        })
    }
}

enum Storage {
    Heap(Vec<u8>),
    Mapped(Mmap),
}

impl Storage {
    fn bytes(&self) -> &[u8] {
        match self {
            Storage::Heap(v) => v,
            Storage::Mapped(m) => m,
        }
    }
}

struct VideoInfo {
    name: String,
    count: u32,
    step: f64,
}

/// Schreibt einen Embedding-Index im Streaming-Verfahren (siehe Moduldoku).
pub struct EmbIndexWriter {
    path: PathBuf,
    tmp: PathBuf,
    file: BufWriter<File>,
    dim: usize,
    dtype: Dtype,
    model_id: [u8; 16],
    n: u64,
    meta: Vec<u8>,
    videos: Vec<VideoInfo>,
    names: HashSet<String>,
    finished: bool,
}

impl EmbIndexWriter {
    /// Legt `<path>.tmp` an. Erst [`EmbIndexWriter::finish`] erzeugt `path`.
    pub fn create(path: &Path, dim: usize, dtype: Dtype, model_id: [u8; 16]) -> Result<Self> {
        ensure!(
            (1..=MAX_DIM).contains(&dim),
            "Vektorlänge {dim} nicht unterstützt"
        );
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let file =
            File::create(&tmp).with_context(|| format!("{} nicht beschreibbar", tmp.display()))?;
        let mut file = BufWriter::with_capacity(1 << 20, file);
        file.write_all(&[0; HEADER])
            .with_context(|| format!("{} nicht beschreibbar", tmp.display()))?;
        Ok(Self {
            path: path.to_owned(),
            tmp,
            file,
            dim,
            dtype,
            model_id,
            n: 0,
            meta: Vec::new(),
            videos: Vec::new(),
            names: HashSet::new(),
            finished: false,
        })
    }

    /// Fügt ein Video hinzu (Vektoren L2-normiert, Länge `dim`). `step` ist der Abtastabstand in
    /// Sekunden. Gibt die Zahl der Frames zurück. Bei einem Fehler wird nichts geschrieben.
    pub fn add_video(&mut self, name: &str, step: f64, frames: &[FrameEmbedding]) -> Result<usize> {
        for f in frames {
            ensure!(
                f.vector.len() == self.dim,
                "{name}: Vektorlänge {} statt {}",
                f.vector.len(),
                self.dim
            );
            ensure!(
                f.seconds.is_finite() && f.vector.iter().all(|x| x.is_finite()),
                "{name}: ungültige Werte im Embedding"
            );
            ensure!(
                f.vector.iter().any(|&x| x != 0.0),
                "{name}: Nullvektor als Embedding"
            );
        }
        let mut bytes = Vec::with_capacity(frames.len() * self.dim * self.dtype.size());
        let mut scales = Vec::with_capacity(frames.len());
        for f in frames {
            match self.dtype {
                Dtype::F32 => {
                    for x in &f.vector {
                        bytes.extend_from_slice(&x.to_le_bytes());
                    }
                    scales.push(1.0);
                }
                Dtype::I8 => {
                    let (q, scale) = quantize(&f.vector);
                    bytes.extend(q.iter().map(|&x| x as u8));
                    scales.push(scale);
                }
            }
        }
        let seconds: Vec<f64> = frames.iter().map(|f| f.seconds).collect();
        self.add_raw(name, step, &bytes, &seconds, &scales)?;
        Ok(frames.len())
    }

    /// Hängt ein Video aus fertig kodierten Vektoren, Sekunden und Skalen an (für `merge`).
    fn add_raw(
        &mut self,
        name: &str,
        step: f64,
        vectors: &[u8],
        seconds: &[f64],
        scales: &[f32],
    ) -> Result<()> {
        let count = seconds.len();
        ensure!(
            vectors.len() == count * self.dim * self.dtype.size() && scales.len() == count,
            "{name}: Größen passen nicht"
        );
        ensure!(name.len() <= MAX_NAME_LEN, "Videoname zu lang");
        ensure!(
            step.is_finite() && step >= 0.0,
            "{name}: Abtastabstand {step}"
        );
        ensure!(
            self.n + (count as u64) < u64::from(u32::MAX) && self.videos.len() < u32::MAX as usize,
            "zu viele Frames oder Videos für den Index"
        );
        ensure!(
            self.names.insert(name.to_owned()),
            "Videoname doppelt: {name}"
        );
        self.file.write_all(vectors)?;
        let video = self.videos.len() as u32;
        for (s, scale) in seconds.iter().zip(scales) {
            self.meta.extend_from_slice(&s.to_le_bytes());
            self.meta.extend_from_slice(&video.to_le_bytes());
            self.meta.extend_from_slice(&scale.to_le_bytes());
        }
        self.n += count as u64;
        self.videos.push(VideoInfo {
            name: name.to_owned(),
            count: count as u32,
            step,
        });
        Ok(())
    }

    /// Hängt Metadaten und Videoliste an, schreibt den Kopf, synchronisiert und benennt um.
    pub fn finish(mut self) -> Result<()> {
        self.file.write_all(&self.meta)?;
        for v in &self.videos {
            self.file.write_all(&(v.name.len() as u32).to_le_bytes())?;
            self.file.write_all(&v.count.to_le_bytes())?;
            self.file.write_all(&v.step.to_le_bytes())?;
            self.file.write_all(v.name.as_bytes())?;
        }
        let mut head = Vec::with_capacity(HEADER);
        head.extend_from_slice(MAGIC);
        head.extend_from_slice(&self.n.to_le_bytes());
        head.extend_from_slice(&(self.videos.len() as u64).to_le_bytes());
        head.extend_from_slice(&FLAG_PTS_TIME.to_le_bytes());
        head.extend_from_slice(&(self.dim as u32).to_le_bytes());
        head.extend_from_slice(&self.dtype.code().to_le_bytes());
        head.extend_from_slice(&self.model_id);
        head.resize(HEADER, 0);
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&head)?;
        self.file.flush()?;
        self.file.get_ref().sync_all()?;
        // Wie bei `Index::save`: Ersetzen per Umbenennen, damit eingeblendete alte Dateien heil bleiben.
        fs::rename(&self.tmp, &self.path)?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for EmbIndexWriter {
    fn drop(&mut self) {
        if !self.finished {
            let _ = fs::remove_file(&self.tmp);
        }
    }
}

/// Treffer der Einzelsuche [`EmbIndex::search`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmbHit {
    /// Frame-ID im Index.
    pub id: u32,
    /// Kosinus-Ähnlichkeit.
    pub score: f32,
}

/// Aufbereitete Anfrage: f32 unverändert, int8 quantisiert.
enum Prepared {
    F32(Vec<f32>),
    I8 { q: Vec<i8>, scales: Vec<f32> },
}

/// Ergebnis der Suche in einem Video.
struct VideoScan {
    video: usize,
    query_hits: usize,
    target_hits: usize,
    /// `(Index der Anfrage, Frame-ID)` je Anfrage-Frame mit Treffer, in Anfragereihenfolge.
    pairs: Vec<(usize, usize)>,
}

type FoundVideo = (VideoMatch, Vec<(f64, f64)>);

pub struct EmbIndex {
    storage: Storage,
    layout: Layout,
    model_id: [u8; 16],
    videos: Vec<VideoInfo>,
    /// Erster Frame jedes Videos, am Ende die Gesamtzahl (`videos.len() + 1` Einträge).
    starts: Vec<usize>,
}

impl EmbIndex {
    /// Prüft Kopf, Größen und Videoliste. Der Inhalt der Matrix wird nicht gelesen, siehe
    /// [`EmbIndex::verify`].
    fn from_storage(storage: Storage) -> Result<Self> {
        let b = storage.bytes();
        ensure!(
            b.len() >= HEADER && &b[..8] == MAGIC,
            "keine Embedding-Indexdatei in diesem Format (Kennung oder Version falsch)"
        );
        let n = u64_at(b, 8);
        let video_count = u64_at(b, 16);
        let dim = u32_at(b, 32) as usize;
        let dtype = Dtype::from_code(u32_at(b, 36)).context("unbekannter Vektortyp")?;
        ensure!(
            n < u64::from(u32::MAX) && video_count < u64::from(u32::MAX),
            "zu viele Frames oder Videos im Index"
        );
        ensure!(
            (1..=MAX_DIM).contains(&dim),
            "Vektorlänge {dim} unplausibel"
        );
        let layout = Layout::new(n as usize, dim, dtype).context("Indexkopf unplausibel")?;
        ensure!(b.len() >= layout.names, "Indexdatei abgeschnitten");
        let mut model_id = [0u8; 16];
        model_id.copy_from_slice(&b[40..56]);

        let mut videos = Vec::new();
        let mut starts = vec![0usize];
        let mut at = layout.names;
        for _ in 0..video_count {
            ensure!(b.len() - at >= 16, "Indexdatei abgeschnitten (Videoliste)");
            let len = u32_at(b, at) as usize;
            let count = u32_at(b, at + 4);
            let step = f64::from_bits(u64_at(b, at + 8));
            at += 16;
            ensure!(
                len <= MAX_NAME_LEN && b.len() - at >= len,
                "Indexdatei beschädigt (Videoname)"
            );
            ensure!(
                step.is_finite() && step >= 0.0,
                "Indexdatei beschädigt (Abtastabstand)"
            );
            let name = std::str::from_utf8(&b[at..at + len])
                .context("Videoname ist kein UTF-8")?
                .to_owned();
            at += len;
            let next = starts[starts.len() - 1] + count as usize;
            ensure!(next <= layout.n, "Indexdatei beschädigt (Frame-Zähler)");
            starts.push(next);
            videos.push(VideoInfo { name, count, step });
        }
        ensure!(at == b.len(), "unerwartete Daten am Dateiende");
        ensure!(
            starts[starts.len() - 1] == layout.n,
            "Indexdatei beschädigt (Frame-Zähler stimmen nicht mit der Frame-Zahl)"
        );
        Ok(Self {
            storage,
            layout,
            model_id,
            videos,
            starts,
        })
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::from_storage(Storage::Heap(bytes))
    }

    /// Blendet eine Indexdatei ein. Die Vektoren werden erst beim Suchen gelesen.
    pub fn load(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("{} nicht lesbar", path.display()))?;
        // SAFETY: Die Datei wird nur gelesen. Wird sie während der Laufzeit mit weniger Bytes
        // überschrieben (statt wie in `EmbIndexWriter::finish` ersetzt), kann der Zugriff
        // abstürzen; das ist bei jedem mmap so und wird hier in Kauf genommen. Alle Zugriffe
        // sind Bytezugriffe mit Bereichsprüfung, es werden keine Zeiger auf Strukturen umgedeutet.
        let map = unsafe { Mmap::map(&file) }
            .with_context(|| format!("{} nicht einblendbar", path.display()))?;
        Self::from_storage(Storage::Mapped(map))
            .with_context(|| format!("{} ist keine gültige Embedding-Indexdatei", path.display()))
    }

    fn bytes(&self) -> &[u8] {
        self.storage.bytes()
    }

    pub fn len(&self) -> usize {
        self.layout.n
    }

    pub fn is_empty(&self) -> bool {
        self.layout.n == 0
    }

    pub fn video_count(&self) -> usize {
        self.videos.len()
    }

    pub fn dim(&self) -> usize {
        self.layout.dim
    }

    pub fn dtype(&self) -> Dtype {
        self.layout.dtype
    }

    /// Kennung des Modells, mit dem die Embeddings entstanden sind.
    pub fn model_id(&self) -> [u8; 16] {
        self.model_id
    }

    /// Fehler, wenn `id` nicht zur Kennung des Index passt (Embeddings anderer Modelle sind
    /// nicht vergleichbar).
    pub fn check_model(&self, id: [u8; 16]) -> Result<()> {
        ensure!(
            id == self.model_id,
            "Anfrage und Index stammen von verschiedenen Modellen"
        );
        Ok(())
    }

    /// Größter Abtastabstand der Videos im Index (Sekunden).
    pub fn max_step(&self) -> f64 {
        self.videos.iter().map(|v| v.step).fold(0.0, f64::max)
    }

    fn meta_at(&self, id: usize) -> usize {
        self.layout.meta + id * META
    }

    /// Sekunden des Frames (`id < len()`).
    pub fn seconds(&self, id: u32) -> f64 {
        f64::from_bits(u64_at(self.bytes(), self.meta_at(id as usize)))
    }

    fn owner(&self, id: usize) -> u32 {
        u32_at(self.bytes(), self.meta_at(id) + 8)
    }

    fn scale(&self, id: usize) -> f32 {
        f32_at(self.bytes(), self.meta_at(id) + 12)
    }

    /// Name des Videos, zu dem der Frame gehört (`id < len()`).
    pub fn video_of(&self, id: u32) -> Option<&str> {
        let video = self.videos.get(self.owner(id as usize) as usize)?;
        Some(&video.name)
    }

    fn row(&self, id: usize) -> &[u8] {
        let size = self.layout.dim * self.layout.dtype.size();
        let at = HEADER + id * size;
        &self.bytes()[at..at + size]
    }

    fn decode_into(&self, id: usize, out: &mut [f32]) {
        let row = self.row(id);
        match self.layout.dtype {
            Dtype::F32 => {
                for (o, c) in out.iter_mut().zip(row.as_chunks::<4>().0) {
                    *o = f32::from_le_bytes(*c);
                }
            }
            Dtype::I8 => {
                let scale = self.scale(id);
                for (o, &c) in out.iter_mut().zip(row) {
                    *o = f32::from(c as i8) * scale;
                }
            }
        }
    }

    /// Der (bei int8 dequantisierte) Vektor des Frames (`id < len()`).
    pub fn vector(&self, id: u32) -> Vec<f32> {
        let mut v = vec![0.0; self.layout.dim];
        self.decode_into(id as usize, &mut v);
        v
    }

    /// Prüft den gesamten Inhalt (liest die ganze Datei): Zuordnung der Frames zu Videos
    /// (aufsteigend, passend zu den Zählern), Sekunden, Skalen und die Norm jedes Vektors
    /// (dequantisiert 1 ± 0,02).
    pub fn verify(&self) -> Result<()> {
        let n = self.layout.n;
        let mut counts = vec![0u32; self.videos.len()];
        let mut previous = 0usize;
        let mut v = vec![0.0f32; self.layout.dim];
        for id in 0..n {
            let owner = self.owner(id) as usize;
            ensure!(
                owner < self.videos.len(),
                "Frame {id} verweist auf unbekanntes Video"
            );
            ensure!(
                owner >= previous,
                "Frame {id}: Videozuordnung nicht aufsteigend"
            );
            previous = owner;
            counts[owner] += 1;
            let scale = self.scale(id);
            ensure!(
                scale.is_finite()
                    && scale > 0.0
                    && (self.layout.dtype != Dtype::F32 || scale == 1.0),
                "Frame {id}: ungültige Skala {scale}"
            );
            ensure!(
                self.seconds(id as u32).is_finite(),
                "Frame {id}: ungültige Sekunden"
            );
            self.decode_into(id, &mut v);
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            ensure!(
                norm.is_finite() && (norm - 1.0).abs() <= 0.02,
                "Frame {id}: Norm {norm} statt 1"
            );
        }
        for (info, &count) in self.videos.iter().zip(&counts) {
            ensure!(
                info.count == count,
                "Frame-Zähler von {} stimmt nicht",
                info.name
            );
        }
        Ok(())
    }

    /// Bereitet Anfrage-Vektoren auf (Länge und Werte prüfen, bei int8 quantisieren).
    fn prepare(&self, query: &[FrameEmbedding]) -> Result<Prepared> {
        let dim = self.layout.dim;
        for f in query {
            ensure!(
                f.vector.len() == dim,
                "Anfrage hat Vektorlänge {} statt {dim}",
                f.vector.len()
            );
            ensure!(
                f.vector.iter().all(|x| x.is_finite()),
                "Anfrage enthält ungültige Werte"
            );
        }
        Ok(match self.layout.dtype {
            Dtype::F32 => Prepared::F32(
                query
                    .iter()
                    .flat_map(|f| f.vector.iter().copied())
                    .collect(),
            ),
            Dtype::I8 => {
                let mut q = Vec::with_capacity(query.len() * dim);
                let mut scales = Vec::with_capacity(query.len());
                for f in query {
                    let (qq, s) = quantize(&f.vector);
                    q.extend(qq);
                    scales.push(s);
                }
                Prepared::I8 { q, scales }
            }
        })
    }

    /// Alle Frames mit Kosinus-Ähnlichkeit ≥ `threshold` zum Vektor `q`, aufsteigend nach ID.
    /// Bei falscher Vektorlänge oder ungültigen Werten ist das Ergebnis leer. Für Tests und
    /// einfache Abfragen; die Videosuche ist [`EmbIndex::query_video`].
    pub fn search(&self, q: &[f32], threshold: f32) -> Vec<EmbHit> {
        let probe = [FrameEmbedding {
            seconds: 0.0,
            vector: q.to_vec(),
        }];
        let Ok(prepared) = self.prepare(&probe) else {
            return Vec::new();
        };
        let mut row = vec![0.0f32; self.layout.dim];
        (0..self.layout.n)
            .filter_map(|id| {
                let score = self.score(&prepared, 0, id, &mut row);
                (score >= threshold).then_some(EmbHit {
                    id: id as u32,
                    score,
                })
            })
            .collect()
    }

    /// Ähnlichkeit von Anfrage `qi` zu Frame `id`. `row` ist Arbeitsspeicher für f32.
    fn score(&self, p: &Prepared, qi: usize, id: usize, row: &mut [f32]) -> f32 {
        let dim = self.layout.dim;
        match p {
            Prepared::F32(q) => {
                self.decode_into(id, row);
                similarity(&q[qi * dim..(qi + 1) * dim], row)
            }
            Prepared::I8 { q, scales } => {
                let dot = dot_i8(&q[qi * dim..(qi + 1) * dim], self.row(id));
                dot as f32 * (scales[qi] * self.scale(id))
            }
        }
    }

    /// Scan eines Videos (Frames `start..end`): je Anfrage-Frame der beste Frame, dazu die Zahl
    /// der Frames, die von irgendeiner Anfrage ≥ `threshold` getroffen werden. Der erste
    /// beste Frame gewinnt bei Gleichstand (wie `compare_embeddings`).
    fn scan_video(
        &self,
        p: &Prepared,
        (start, end): (usize, usize),
        threshold: f32,
        best: &mut [(f32, usize)],
        tile: &mut Vec<f32>,
    ) -> usize {
        let dim = self.layout.dim;
        best.fill((f32::NEG_INFINITY, usize::MAX));
        let mut target_hits = 0;
        let mut t0 = start;
        while t0 < end {
            let t1 = (t0 + TILE).min(end);
            match p {
                Prepared::F32(q) => {
                    tile.resize((t1 - t0) * dim, 0.0);
                    for (k, id) in (t0..t1).enumerate() {
                        self.decode_into(id, &mut tile[k * dim..(k + 1) * dim]);
                    }
                    for (k, id) in (t0..t1).enumerate() {
                        let row = &tile[k * dim..(k + 1) * dim];
                        let mut hit = false;
                        for (i, b) in best.iter_mut().enumerate() {
                            let s = similarity(&q[i * dim..(i + 1) * dim], row);
                            if s > b.0 {
                                *b = (s, id);
                            }
                            hit |= s >= threshold;
                        }
                        target_hits += usize::from(hit);
                    }
                }
                Prepared::I8 { q, scales } => {
                    for id in t0..t1 {
                        let row = self.row(id);
                        let rs = self.scale(id);
                        let mut hit = false;
                        for (i, b) in best.iter_mut().enumerate() {
                            let dot = dot_i8(&q[i * dim..(i + 1) * dim], row);
                            let s = dot as f32 * (scales[i] * rs);
                            if s > b.0 {
                                *b = (s, id);
                            }
                            hit |= s >= threshold;
                        }
                        target_hits += usize::from(hit);
                    }
                }
            }
            t0 = t1;
        }
        target_hits
    }

    /// Scan der Videos `videos` (zusammenhängender Bereich). Videos ohne Treffer fehlen.
    fn scan_videos(
        &self,
        p: &Prepared,
        nq: usize,
        videos: std::ops::Range<usize>,
        threshold: f32,
    ) -> Vec<VideoScan> {
        let mut best = vec![(f32::NEG_INFINITY, usize::MAX); nq];
        let mut tile = Vec::new();
        let mut out = Vec::new();
        for video in videos {
            let range = (self.starts[video], self.starts[video + 1]);
            if range.0 == range.1 {
                continue;
            }
            let target_hits = self.scan_video(p, range, threshold, &mut best, &mut tile);
            let pairs: Vec<(usize, usize)> = best
                .iter()
                .enumerate()
                .filter(|(_, b)| b.0 >= threshold)
                .map(|(i, b)| (i, b.1))
                .collect();
            if pairs.is_empty() {
                continue;
            }
            out.push(VideoScan {
                video,
                query_hits: pairs.len(),
                target_hits,
                pairs,
            });
        }
        out
    }

    /// Verteilt die Videos auf Threads (zusammenhängende Bereiche etwa gleicher Frame-Zahl).
    fn scan_all(&self, p: &Prepared, nq: usize, threshold: f32) -> Vec<VideoScan> {
        let videos = self.videos.len();
        let work = self
            .layout
            .n
            .saturating_mul(nq)
            .saturating_mul(self.layout.dim);
        let threads = if work < 20_000_000 {
            1
        } else {
            std::thread::available_parallelism()
                .map_or(1, |t| t.get())
                .min(MAX_THREADS)
                .min(videos.max(1))
        };
        if threads <= 1 {
            return self.scan_videos(p, nq, 0..videos, threshold);
        }
        let mut ranges = Vec::new();
        let mut from = 0;
        for t in 1..=threads {
            let goal = self.layout.n * t / threads;
            let mut to = from;
            while to < videos && (self.starts[to + 1] <= goal || t == threads) {
                to += 1;
            }
            if to > from {
                ranges.push(from..to);
                from = to;
            }
        }
        std::thread::scope(|s| {
            let handles: Vec<_> = ranges
                .into_iter()
                .map(|r| s.spawn(move || self.scan_videos(p, nq, r, threshold)))
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().expect("Suchthread abgestürzt"))
                .collect()
        })
    }

    /// Gemeinsamer Teil der Videosuche: Zeiten der Anfrage-Frames und je Treffer-Video die
    /// Anteile samt Frame-Paaren `(Anfrage-Zeit, Ziel-Zeit)`.
    fn run_query(
        &self,
        query: &[FrameEmbedding],
        threshold: f32,
        min_share: f64,
        collect_pairs: bool,
    ) -> Result<(Vec<f64>, Vec<FoundVideo>)> {
        let prepared = self.prepare(query)?;
        let times: Vec<f64> = query.iter().map(|f| f.seconds).collect();
        if query.is_empty() || self.layout.n == 0 {
            return Ok((times, Vec::new()));
        }
        let scans = self.scan_all(&prepared, query.len(), threshold);
        let best = |m: &VideoMatch| m.query_in_target.max(m.target_in_query);
        let mut found: Vec<FoundVideo> = scans
            .into_iter()
            .filter_map(|s| {
                let info = &self.videos[s.video];
                let m = VideoMatch {
                    video: info.name.clone(),
                    query_in_target: s.query_hits as f64 / query.len() as f64,
                    target_in_query: s.target_hits as f64 / f64::from(info.count.max(1)),
                };
                if best(&m) < min_share {
                    return None;
                }
                let pairs = if collect_pairs {
                    s.pairs
                        .iter()
                        .map(|&(i, id)| (query[i].seconds, self.seconds(id as u32)))
                        .collect()
                } else {
                    Vec::new()
                };
                Some((m, pairs))
            })
            .collect();
        found.sort_by(|(a, _), (b, _)| {
            best(b)
                .total_cmp(&best(a))
                .then_with(|| a.video.cmp(&b.video))
        });
        Ok((times, found))
    }

    /// Findet Videos, die der Anfrage ähneln. Je Video und Anfrage-Frame zählt der beste Frame
    /// des Videos, falls seine Ähnlichkeit ≥ `threshold` ist (wie `compare_embeddings`).
    /// `query_in_target` ist der Anteil der Anfrage-Frames mit Treffer, `target_in_query` der
    /// Anteil der Frames des Videos, die von irgendeinem Anfrage-Frame getroffen werden.
    /// Ausgegeben werden Videos, bei denen mindestens ein Anteil `min_share` erreicht,
    /// absteigend nach dem größeren Anteil. Fehler bei falscher Vektorlänge der Anfrage.
    pub fn query_video(
        &self,
        query: &[FrameEmbedding],
        threshold: f32,
        min_share: f64,
    ) -> Result<Vec<VideoMatch>> {
        let (_, found) = self.run_query(query, threshold, min_share, false)?;
        Ok(found.into_iter().map(|(m, _)| m).collect())
    }

    /// Wie [`EmbIndex::query_video`], dazu je Video die gemeinsamen Abschnitte mit Zeitversatz.
    pub fn query_video_aligned(
        &self,
        query: &[FrameEmbedding],
        threshold: f32,
        min_share: f64,
        align: AlignConfig,
    ) -> Result<Vec<AlignedMatch>> {
        let (mut times, found) = self.run_query(query, threshold, min_share, true)?;
        times.sort_by(f64::total_cmp);
        found
            .into_iter()
            .map(|(video, pairs)| {
                let segments = align_pairs(&pairs, &times, align)
                    .with_context(|| format!("Alignment mit {}", video.video))?;
                Ok(AlignedMatch { video, segments })
            })
            .collect()
    }
}

/// Fügt Embedding-Indizes zusammen, ohne Vektoren neu zu quantisieren (Bytes werden kopiert,
/// gestreamt über [`EmbIndexWriter`]). Das Ergebnis ist byte-identisch zu einem Aufbau aus der
/// Vereinigung der Videos in derselben Reihenfolge. Pflicht: gleiche Vektorlänge, gleicher Typ,
/// gleiche Modellkennung; doppelte Videonamen sind ein Fehler.
pub fn merge(inputs: &[&Path], out: &Path) -> Result<()> {
    let Some(first) = inputs.first() else {
        bail!("keine Eingabe-Indizes");
    };
    let head = EmbIndex::load(first)?;
    let (dim, dtype, model_id) = (head.dim(), head.dtype(), head.model_id());
    let mut writer = EmbIndexWriter::create(out, dim, dtype, model_id)?;
    for (k, path) in inputs.iter().enumerate() {
        let loaded;
        let index = if k == 0 {
            &head
        } else {
            loaded = EmbIndex::load(path)?;
            &loaded
        };
        ensure!(
            index.dim() == dim && index.dtype() == dtype,
            "{}: Vektorlänge oder Typ passt nicht zu {}",
            path.display(),
            first.display()
        );
        ensure!(
            index.model_id() == model_id,
            "{}: anderes Modell als {}",
            path.display(),
            first.display()
        );
        let size = dim * dtype.size();
        for (v, info) in index.videos.iter().enumerate() {
            let (a, b) = (index.starts[v], index.starts[v + 1]);
            let seconds: Vec<f64> = (a..b).map(|id| index.seconds(id as u32)).collect();
            let scales: Vec<f32> = (a..b).map(|id| index.scale(id)).collect();
            let bytes = &index.bytes()[HEADER + a * size..HEADER + b * size];
            writer
                .add_raw(&info.name, info.step, bytes, &seconds, &scales)
                .with_context(|| format!("{}: Video {}", path.display(), info.name))?;
        }
    }
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::compare_embeddings;

    /// Kleiner deterministischer Zufallsgenerator (xorshift64*).
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        /// Näherungsweise normalverteilt (Summe von 4 Gleichverteilten, Mittelwert 0).
        fn gauss(&mut self) -> f32 {
            let r = self.next();
            let u = |k: u32| ((r >> (16 * k)) & 0xffff) as f32 / 65535.0;
            u(0) + u(1) + u(2) + u(3) - 2.0
        }

        fn unit(&mut self, dim: usize) -> Vec<f32> {
            normalised((0..dim).map(|_| self.gauss()).collect())
        }
    }

    fn normalised(mut v: Vec<f32>) -> Vec<f32> {
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter_mut().for_each(|x| *x /= norm);
        v
    }

    /// Anisotrope Vektoren: gemeinsame Komponente plus Rauschen, fremde Paare ≈ 0,68.
    struct Source {
        rng: Rng,
        common: Vec<f32>,
        dim: usize,
    }

    impl Source {
        fn new(seed: u64, dim: usize) -> Self {
            let mut rng = Rng(seed);
            let common = rng.unit(dim);
            Self { rng, common, dim }
        }

        fn fresh(&mut self) -> Vec<f32> {
            let noise = self.rng.unit(self.dim);
            let (a, b) = (0.68f32.sqrt(), 0.32f32.sqrt());
            normalised(
                self.common
                    .iter()
                    .zip(&noise)
                    .map(|(c, n)| a * c + b * n)
                    .collect(),
            )
        }

        /// Kopie mit Rauschen, Kosinus zum Original etwa `1 / sqrt(1 + delta²)`.
        fn copy(&mut self, v: &[f32], delta: f32) -> Vec<f32> {
            let noise = self.rng.unit(self.dim);
            normalised(v.iter().zip(&noise).map(|(x, n)| x + delta * n).collect())
        }

        fn video(&mut self, frames: usize) -> Vec<FrameEmbedding> {
            (0..frames)
                .map(|i| FrameEmbedding {
                    seconds: i as f64,
                    vector: self.fresh(),
                })
                .collect()
        }
    }

    struct TempFile(PathBuf);

    impl TempFile {
        fn new(tag: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!(
                "oxiframe-test-{}-{tag}-{n}.emb",
                std::process::id()
            )))
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    const ID: [u8; 16] = [9; 16];

    fn write(path: &Path, dtype: Dtype, dim: usize, videos: &[(&str, &Vec<FrameEmbedding>)]) {
        let mut w = EmbIndexWriter::create(path, dim, dtype, ID).unwrap();
        for (name, frames) in videos {
            assert_eq!(w.add_video(name, 1.0, frames).unwrap(), frames.len());
        }
        w.finish().unwrap();
    }

    #[test]
    fn roundtrip_f32_and_i8() {
        let mut src = Source::new(1, 64);
        let a = src.video(10);
        let b = src.video(7);
        for dtype in [Dtype::F32, Dtype::I8] {
            let file = TempFile::new("roundtrip");
            write(&file.0, dtype, 64, &[("ä.mp4", &a), ("b.mp4", &b)]);
            assert!(!file.0.with_extension("emb.tmp").exists());
            for index in [
                EmbIndex::load(&file.0).unwrap(),
                EmbIndex::from_bytes(fs::read(&file.0).unwrap()).unwrap(),
            ] {
                index.verify().unwrap();
                assert_eq!((index.len(), index.video_count()), (17, 2));
                assert_eq!(
                    (index.dim(), index.dtype(), index.model_id()),
                    (64, dtype, ID)
                );
                assert_eq!(index.max_step(), 1.0);
                assert_eq!(index.video_of(3), Some("ä.mp4"));
                assert_eq!(index.video_of(10), Some("b.mp4"));
                assert_eq!(index.seconds(12), 2.0);
                let all = a.iter().chain(&b);
                for (id, f) in all.enumerate() {
                    let v = index.vector(id as u32);
                    let tolerance = if dtype == Dtype::F32 { 0.0 } else { 0.004 };
                    assert!(
                        v.iter()
                            .zip(&f.vector)
                            .all(|(x, y)| (x - y).abs() <= tolerance),
                        "Frame {id}"
                    );
                }
            }
        }
        // Leerer Index und Video ohne Frames.
        let file = TempFile::new("empty");
        let none = Vec::new();
        write(&file.0, Dtype::I8, 8, &[("leer", &none)]);
        let index = EmbIndex::load(&file.0).unwrap();
        index.verify().unwrap();
        assert!(index.is_empty());
        assert!(index.query_video(&[], 0.9, 0.0).unwrap().is_empty());
    }

    #[test]
    fn writer_rejects_bad_input_and_cleans_up() {
        let mut src = Source::new(2, 16);
        let a = src.video(3);
        let file = TempFile::new("writer");
        assert!(EmbIndexWriter::create(&file.0, 0, Dtype::F32, ID).is_err());
        let mut w = EmbIndexWriter::create(&file.0, 16, Dtype::I8, ID).unwrap();
        w.add_video("a", 1.0, &a).unwrap();
        assert!(w.add_video("a", 1.0, &a).is_err(), "doppelter Name");
        let mut short = a.clone();
        short[1].vector.pop();
        assert!(w.add_video("b", 1.0, &short).is_err());
        let mut zero = a.clone();
        zero[0].vector.fill(0.0);
        assert!(w.add_video("c", 1.0, &zero).is_err());
        let mut nan = a.clone();
        nan[2].seconds = f64::NAN;
        assert!(w.add_video("d", 1.0, &nan).is_err());
        assert!(w.add_video("e", -1.0, &a).is_err());
        // Nach den Fehlern ist der Index noch heil.
        w.add_video("ok", 2.0, &a).unwrap();
        let tmp = file.0.with_extension("emb.tmp");
        assert!(tmp.exists());
        drop(w);
        assert!(!tmp.exists(), "abgebrochenes Schreiben räumt auf");
        assert!(!file.0.exists());
    }

    #[test]
    fn broken_files_are_rejected() {
        let mut src = Source::new(3, 32);
        let a = src.video(5);
        let b = src.video(4);
        let file = TempFile::new("broken");
        write(&file.0, Dtype::I8, 32, &[("a", &a), ("b", &b)]);
        let bytes = fs::read(&file.0).unwrap();
        EmbIndex::from_bytes(bytes.clone())
            .unwrap()
            .verify()
            .unwrap();

        // Jede Abkürzung und Dateiende mit Zusatz.
        for cut in 0..bytes.len() {
            assert!(
                EmbIndex::from_bytes(bytes[..cut].to_vec()).is_err(),
                "Länge {cut}"
            );
        }
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(EmbIndex::from_bytes(trailing).is_err());

        let patched = |at: usize, with: &[u8]| {
            let mut b = bytes.clone();
            b[at..at + with.len()].copy_from_slice(with);
            EmbIndex::from_bytes(b)
        };
        assert!(patched(0, b"OXIEMB00").is_err(), "Magic");
        assert!(patched(0, b"OXIIDX02").is_err(), "fremdes Format");
        assert!(patched(32, &0u32.to_le_bytes()).is_err(), "dim 0");
        assert!(patched(32, &31u32.to_le_bytes()).is_err(), "falsche dim");
        assert!(patched(32, &u32::MAX.to_le_bytes()).is_err(), "riesige dim");
        assert!(
            patched(36, &2u32.to_le_bytes()).is_err(),
            "unbekannter dtype"
        );
        assert!(patched(36, &0u32.to_le_bytes()).is_err(), "falscher dtype");
        assert!(patched(8, &u64::MAX.to_le_bytes()).is_err(), "riesiges n");
        assert!(
            patched(16, &u64::MAX.to_le_bytes()).is_err(),
            "riesige Videozahl"
        );

        // Falscher Owner: öffnet, verify meldet es (aufsteigend verletzt bzw. Zähler falsch).
        let meta = 64 + 9 * 32;
        let bad_owner = patched(meta + 2 * META + 8, &1u32.to_le_bytes()).unwrap();
        assert!(bad_owner.verify().is_err());
        let bad_owner = patched(meta + 7 * META + 8, &0u32.to_le_bytes()).unwrap();
        assert!(bad_owner.verify().is_err());
        let unknown = patched(meta + 8, &9u32.to_le_bytes()).unwrap();
        assert!(unknown.verify().is_err());
        assert_eq!(unknown.video_of(0), None);
        let _ = unknown.query_video(&a, 0.9, 0.0); // kein Absturz

        // Skala 0, NaN und falsche Norm.
        assert!(
            patched(meta + 12, &0f32.to_le_bytes())
                .unwrap()
                .verify()
                .is_err()
        );
        assert!(
            patched(meta + 12, &f32::NAN.to_le_bytes())
                .unwrap()
                .verify()
                .is_err()
        );
        assert!(
            patched(meta + 12, &9f32.to_le_bytes())
                .unwrap()
                .verify()
                .is_err()
        );
        let mut flattened = bytes.clone();
        flattened[64..64 + 32].fill(0);
        assert!(EmbIndex::from_bytes(flattened).unwrap().verify().is_err());
    }

    #[test]
    fn merge_equals_build_from_union() {
        let mut src = Source::new(4, 48);
        let (a, b, c) = (src.video(20), src.video(15), src.video(1));
        for dtype in [Dtype::F32, Dtype::I8] {
            let (f1, f2, f3) = (
                TempFile::new("m1"),
                TempFile::new("m2"),
                TempFile::new("m3"),
            );
            write(&f1.0, dtype, 48, &[("a", &a), ("b", &b)]);
            write(&f2.0, dtype, 48, &[("c", &c)]);
            write(&f3.0, dtype, 48, &[("a", &a)]);
            let (merged, union) = (TempFile::new("merged"), TempFile::new("union"));
            merge(&[&f1.0, &f2.0], &merged.0).unwrap();
            write(&union.0, dtype, 48, &[("a", &a), ("b", &b), ("c", &c)]);
            assert_eq!(fs::read(&merged.0).unwrap(), fs::read(&union.0).unwrap());
            EmbIndex::load(&merged.0).unwrap().verify().unwrap();

            // Doppelte Namen, andere Modellkennung, andere dim, keine Eingabe.
            assert!(merge(&[&f1.0, &f3.0], &merged.0).is_err());
            assert!(!merged.0.with_extension("emb.tmp").exists());
            let other_model = TempFile::new("model");
            let mut w = EmbIndexWriter::create(&other_model.0, 48, dtype, [1; 16]).unwrap();
            w.add_video("x", 1.0, &c).unwrap();
            w.finish().unwrap();
            assert!(merge(&[&f1.0, &other_model.0], &merged.0).is_err());
            let other_dim = TempFile::new("dim");
            let mut small = Source::new(5, 8);
            write(&other_dim.0, dtype, 8, &[("y", &small.video(2))]);
            assert!(merge(&[&f1.0, &other_dim.0], &merged.0).is_err());
            let none: [&Path; 0] = [];
            assert!(merge(&none, &merged.0).is_err());
        }
    }

    #[test]
    fn quantisation_error_is_small() {
        let mut src = Source::new(6, 768);
        let frames = src.video(317);
        let file = TempFile::new("quant");
        write(&file.0, Dtype::I8, 768, &[("v", &frames)]);
        let index = EmbIndex::load(&file.0).unwrap();
        index.verify().unwrap();
        let mut worst = 0.0f32;
        let mut pairs = 0;
        for q in &frames {
            let hits = index.search(&q.vector, -2.0);
            assert_eq!(hits.len(), frames.len());
            for (h, f) in hits.iter().zip(&frames) {
                worst = worst.max((h.score - similarity(&q.vector, &f.vector)).abs());
                pairs += 1;
            }
        }
        assert!(pairs >= 100_000);
        eprintln!("max |s_i8 - s_f32| über {pairs} Paare: {worst:.5}");
        assert!(worst <= 0.003, "{worst}");
    }

    /// Anfrage aus Kopien von Videos des Index; `delta` bestimmt den Kosinus (0,2 bis 0,4: 0,98 bis 0,93).
    fn make_query(
        src: &mut Source,
        parts: &[(&Vec<FrameEmbedding>, std::ops::Range<usize>, f64)],
        foreign: usize,
    ) -> Vec<FrameEmbedding> {
        let mut q = Vec::new();
        for (video, range, shift) in parts {
            for i in range.clone() {
                let delta = 0.2 + 0.2 * (i % 5) as f32 / 4.0;
                q.push(FrameEmbedding {
                    seconds: video[i].seconds - shift,
                    vector: src.copy(&video[i].vector, delta),
                });
            }
        }
        for k in 0..foreign {
            q.push(FrameEmbedding {
                seconds: 100.0 + k as f64,
                vector: src.fresh(),
            });
        }
        q
    }

    #[test]
    fn f32_query_equals_compare_embeddings() {
        let mut src = Source::new(7, 64);
        let (a, b, c) = (src.video(80), src.video(60), src.video(40));
        let query = make_query(&mut src, &[(&a, 10..40, 0.0), (&b, 0..12, 5.0)], 8);
        let file = TempFile::new("equal");
        write(&file.0, Dtype::F32, 64, &[("a", &a), ("b", &b), ("c", &c)]);
        let index = EmbIndex::load(&file.0).unwrap();
        for threshold in [0.5f32, 0.9, 0.95] {
            let found = index.query_video(&query, threshold, 0.0).unwrap();
            let aligned = index
                .query_video_aligned(&query, threshold, 0.0, AlignConfig::default())
                .unwrap();
            assert_eq!(aligned.len(), found.len());
            for (name, video) in [("a", &a), ("b", &b), ("c", &c)] {
                let reference = compare_embeddings(&query, video, threshold).unwrap();
                let mine = found.iter().find(|m| m.video == name);
                match mine {
                    Some(m) => {
                        assert_eq!(m.query_in_target, reference.query_in_target, "{name}");
                        assert_eq!(m.target_in_query, reference.target_in_query, "{name}");
                    }
                    None => {
                        assert_eq!(reference.query_in_target, 0.0, "{name} @ {threshold}");
                        assert_eq!(reference.target_in_query, 0.0);
                    }
                }
                // Die Paare der Alignment-Variante sind dieselben wie bei compare_embeddings.
                let (_, pairs) = index.run_query(&query, threshold, 0.0, true).unwrap();
                let got = pairs.iter().find(|(m, _)| m.video == name);
                assert_eq!(
                    got.map_or(&[][..], |(_, p)| &p[..]),
                    &reference.pairs[..],
                    "{name} @ {threshold}"
                );
            }
        }
        // Sortierung: absteigend nach dem größeren Anteil.
        let found = index.query_video(&query, 0.9, 0.0).unwrap();
        assert_eq!(found[0].video, "a");
        assert!(found.windows(2).all(|w| {
            w[0].query_in_target.max(w[0].target_in_query)
                >= w[1].query_in_target.max(w[1].target_in_query)
        }));
        // Falsche Vektorlänge: Fehler statt Absturz.
        let bad = [FrameEmbedding {
            seconds: 0.0,
            vector: vec![1.0; 63],
        }];
        assert!(index.query_video(&bad, 0.9, 0.0).is_err());
        assert!(index.search(&bad[0].vector, 0.0).is_empty());
    }

    #[test]
    fn i8_matches_f32_except_near_threshold() {
        let mut src = Source::new(8, 256);
        let (a, b) = (src.video(120), src.video(90));
        let query = make_query(&mut src, &[(&a, 0..50, 0.0), (&b, 20..45, 0.0)], 10);
        let (ff, fi) = (TempFile::new("f32"), TempFile::new("i8"));
        write(&ff.0, Dtype::F32, 256, &[("a", &a), ("b", &b)]);
        write(&fi.0, Dtype::I8, 256, &[("a", &a), ("b", &b)]);
        let (exact, quant) = (
            EmbIndex::load(&ff.0).unwrap(),
            EmbIndex::load(&fi.0).unwrap(),
        );

        // Einzelsuche: Unterschiede nur bei |s - Schwelle| <= 0,005.
        let mut compared = 0;
        for threshold in [0.68f32, 0.9, 0.95] {
            for q in &query {
                let e = exact.search(&q.vector, threshold);
                let i = quant.search(&q.vector, threshold);
                let ids = |h: &[EmbHit]| h.iter().map(|x| x.id).collect::<HashSet<_>>();
                for id in ids(&e).symmetric_difference(&ids(&i)) {
                    let s = similarity(&q.vector, &exact.vector(*id));
                    assert!(
                        (s - threshold).abs() <= 0.005,
                        "id {id}: {s} bei {threshold}"
                    );
                }
                compared += e.len();
            }
        }
        assert!(compared > 100);

        // Videosuche mit sauberem Abstand zur Schwelle: gleiche Ergebnisse.
        let (fe, fq) = (
            exact
                .query_video_aligned(&query, 0.9, 0.0, AlignConfig::default())
                .unwrap(),
            quant
                .query_video_aligned(&query, 0.9, 0.0, AlignConfig::default())
                .unwrap(),
        );
        assert_eq!(fe, fq);
        assert_eq!(fe[0].video.video, "a");
    }

    #[test]
    fn alignment_finds_planted_offset() {
        let mut src = Source::new(9, 256);
        let target = src.video(150);
        let other = src.video(150);
        // Sekunden 37..67 des Ziels, mit einer Lücke (2 fremde Frames), Zeit ab 0: Versatz +37.
        let mut query = make_query(&mut src, &[(&target, 37..67, 37.0)], 0);
        for f in &mut query[10..12] {
            f.vector = src.fresh();
        }
        for dtype in [Dtype::F32, Dtype::I8] {
            let file = TempFile::new("align");
            write(
                &file.0,
                dtype,
                256,
                &[("target", &target), ("other", &other)],
            );
            let index = EmbIndex::load(&file.0).unwrap();
            let found = index
                .query_video_aligned(&query, 0.9, 0.2, AlignConfig::default())
                .unwrap();
            assert_eq!(
                found.len(),
                1,
                "fremdes Video bleibt unter min_share ({dtype:?})"
            );
            assert_eq!(found[0].video.video, "target");
            assert!(found[0].video.query_in_target >= 0.85);
            let segments = &found[0].segments;
            assert_eq!(segments.len(), 1, "{segments:?}");
            assert!(
                (segments[0].offset - 37.0).abs() <= 1.0,
                "{:?}",
                segments[0]
            );
            assert!((segments[0].target_start - 37.0).abs() <= 1.0);
            assert!(segments[0].matches >= 25);
            // Fremdes Video allein: auch ohne min_share kaum Treffer.
            let all = index.query_video(&query, 0.9, 0.0).unwrap();
            assert!(
                all.iter()
                    .all(|m| m.video != "other" || m.query_in_target < 0.05)
            );
        }
    }

    #[test]
    fn dot_i8_matches_naive() {
        let mut rng = Rng(11);
        for len in [0usize, 1, 31, 32, 33, 64, 100, 768] {
            let a: Vec<i8> = (0..len).map(|_| rng.next() as i8).collect();
            let b: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            let naive: i32 = a
                .iter()
                .zip(&b)
                .map(|(&x, &y)| i32::from(x) * i32::from(y as i8))
                .sum();
            assert_eq!(dot_i8(&a, &b), naive, "Länge {len}");
        }
    }

    /// Spitzenwert des Speichers (VmHWM) in MB.
    fn peak_rss_mb() -> f64 {
        fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                let line = s.lines().find(|l| l.starts_with("VmHWM:"))?.to_owned();
                line.split_whitespace().nth(1)?.parse::<f64>().ok()
            })
            .map_or(f64::NAN, |kb| kb / 1024.0)
    }

    /// Skalierung: Standard 1 Mio. Frames int8 (768 Werte), per `OXIFRAME_BENCH_FRAMES`
    /// änderbar; Datei in `OXIFRAME_BENCH_DIR` bzw. `$CARGO_TARGET_DIR/bench` (sonst Temp-Ordner),
    /// wird am Ende gelöscht. Ausführen:
    /// `cargo test --release -- --ignored --nocapture --test-threads=1 bench_embindex`
    #[test]
    #[ignore = "Langläufer"]
    fn bench_embindex() {
        use std::time::Instant;
        let total: usize = std::env::var("OXIFRAME_BENCH_FRAMES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1_000_000);
        let dir = std::env::var_os("OXIFRAME_BENCH_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("CARGO_TARGET_DIR").map(|d| PathBuf::from(d).join("bench"))
            })
            .unwrap_or_else(std::env::temp_dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("oxiframe-bench-emb-{}.emb", std::process::id()));
        let _cleanup = TempFile(path.clone());
        let dim = 768;
        println!("Frames: {total}, Datei: {}", path.display());

        let mut src = Source::new(42, dim);
        let started = Instant::now();
        let mut writer = EmbIndexWriter::create(&path, dim, Dtype::I8, ID).unwrap();
        let mut planted: Vec<(usize, FrameEmbedding)> = Vec::new();
        let (mut made, mut v) = (0, 0usize);
        while made < total {
            let n = 1000.min(total - made);
            let frames = src.video(n);
            if v % (total / 1000 / 100).max(1) == 0 && planted.len() < 100 {
                // Anfrage-Vorlagen: Frame 500 (falls vorhanden) dieses Videos.
                let k = 500.min(n - 1);
                planted.push((v, frames[k].clone()));
            }
            writer
                .add_video(&format!("video-{v}"), 1.0, &frames)
                .unwrap();
            made += n;
            v += 1;
        }
        println!(
            "Erzeugen + Streaming-Schreiben ({v} Videos): {:?}, Max-RSS {:.0} MB",
            started.elapsed(),
            peak_rss_mb()
        );
        let started = Instant::now();
        writer.finish().unwrap();
        println!(
            "finish (Meta, Videoliste, fsync, rename): {:?}",
            started.elapsed()
        );
        let size = fs::metadata(&path).unwrap().len();
        println!(
            "Dateigröße {} MB ({:.1} Byte je Frame), Max-RSS {:.0} MB",
            size >> 20,
            size as f64 / total as f64,
            peak_rss_mb()
        );

        let started = Instant::now();
        let index = EmbIndex::load(&path).unwrap();
        let load = started.elapsed();
        println!("Laden (mmap): {load:?}, Max-RSS {:.0} MB", peak_rss_mb());
        assert_eq!(index.len(), total);
        assert!(load.as_millis() <= 50, "Laden {load:?}");

        let query: Vec<FrameEmbedding> = planted
            .iter()
            .take(100)
            .enumerate()
            .map(|(i, (_, f))| FrameEmbedding {
                seconds: i as f64,
                vector: src.copy(&f.vector, 0.25),
            })
            .collect();
        assert_eq!(query.len(), 100.min(planted.len()));
        let threshold = 0.9;
        for round in ["erste Anfrage (kalt)", "zweite Anfrage"] {
            let started = Instant::now();
            let found = index.query_video(&query, threshold, 0.005).unwrap();
            println!(
                "{round}: {:?}, {} Videos über 0,5 %, Max-RSS {:.0} MB",
                started.elapsed(),
                found.len(),
                peak_rss_mb()
            );
            // Jede Vorlage muss ihr Video finden.
            for (v, _) in &planted {
                assert!(
                    found.iter().any(|m| m.video == format!("video-{v}")),
                    "video-{v} fehlt"
                );
            }
        }
        let started = Instant::now();
        index.verify().unwrap();
        println!("verify: {:?}", started.elapsed());
    }
}
