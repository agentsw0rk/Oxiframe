//! Binärindex für PDQ-Hashes: Multi-Index-Hashing (MIH), auf der Platte durchsuchbar.
//!
//! Der 256-Bit-Hash wird in 16 Blöcke zu je 16 Bit geteilt, je Block gibt es eine Tabelle
//! `Blockwert -> Frame-IDs`. Nach dem Schubfachprinzip gilt: Liegt ein Hash höchstens `r` Bit
//! von der Anfrage entfernt, dann weicht mindestens ein Block um höchstens `r / 16` Bit ab.
//! Es genügt also, je Block alle Werte bis zu dieser Distanz nachzuschlagen und die Kandidaten
//! voll zu prüfen. Das Ergebnis ist exakt (kein Recall-Verlust). Für den Standard-Schwellwert 31
//! sind es je Block 17 Nachschläge. Bis Radius 47 wird der Index genutzt, darüber wird linear
//! gescannt.
//!
//! # Dateiformat
//!
//! Der Index hat im Speicher und auf der Platte dasselbe Byte-Layout (alles little-endian). Beim
//! Laden wird die Datei mit `mmap` eingeblendet, die Suche liest direkt daraus, das Betriebssystem
//! holt nur die gebrauchten Seiten in den Arbeitsspeicher. Der Index muss also nicht in den RAM
//! passen. Er ist nach dem Aufbau unveränderlich.
//!
//! ```text
//! Kopf        32 Byte   "OXIIDX02", Frames u64, Videos u64, Flags u64 (Bit 0: Zeit aus PTS)
//! Hashes      32 * n    PDQ-Hash je Frame
//! Metadaten   32 * n    Frame-Nr u64, Sekunden f64, Video u32, run u32, Qualität u8, 7 Byte Füllung
//! Tabellen    16 mal    Offsets (65537 * u32, auf 8 Byte aufgefüllt), danach IDs (n * u32, aufgefüllt)
//! Videos      je Video  Länge u32, Frames u32, Name (UTF-8)
//! ```

use std::collections::{HashMap, HashSet};
#[cfg(feature = "mmap")]
use std::fs::{self, File};
#[cfg(feature = "mmap")]
use std::io::Write;
#[cfg(feature = "mmap")]
use std::path::Path;

use anyhow::{Context, Result, ensure};
#[cfg(feature = "mmap")]
use memmap2::Mmap;

use crate::align::{AlignConfig, Segment, align_pairs};
use crate::hash::{FrameHash, PdqHash};
use crate::matching::{MatchConfig, merge_similar};

const BLOCKS: usize = 16;
const BLOCK_VALUES: usize = 1 << 16;
const MAX_BLOCK_RADIUS: u32 = 2;
/// Größter Radius, für den der Index genutzt wird (darüber: linearer Scan).
pub const MAX_INDEXED_RADIUS: u32 = (MAX_BLOCK_RADIUS + 1) * BLOCKS as u32 - 1;

const MAGIC: &[u8; 8] = b"OXIIDX02";
const HEADER: usize = 32;
/// Flag im Kopf (Byte 24..32): Sekunden stammen aus den Zeitstempeln (PTS), nicht aus Frame/Bildrate.
const FLAG_PTS_TIME: u64 = 1;
const RECORD: usize = 32;
/// Offsets einer Tabelle: 65537 * u32, auf ein Vielfaches von 8 aufgefüllt.
const OFFSETS_BYTES: usize = (BLOCK_VALUES + 1) * 4 + 4;
const MAX_NAME_LEN: usize = 1 << 16;

fn block_key(hash: &PdqHash, block: usize) -> u16 {
    u16::from_le_bytes([hash.0[2 * block], hash.0[2 * block + 1]])
}

/// Ruft `f` für alle 16-Bit-Werte mit Hamming-Distanz höchstens `radius` (0..=2) zu `key` auf.
fn for_each_neighbor(key: u16, radius: u32, mut f: impl FnMut(u16)) {
    f(key);
    if radius >= 1 {
        for i in 0..16 {
            f(key ^ (1 << i));
            if radius >= 2 {
                for j in i + 1..16 {
                    f(key ^ (1 << i) ^ (1 << j));
                }
            }
        }
    }
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    let mut b = [0; 8];
    b.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(b)
}

/// Byte-Positionen der Abschnitte für `n` Frames.
#[derive(Clone, Copy)]
struct Layout {
    n: usize,
    meta: usize,
    tables: usize,
    /// Größe einer Tabelle (Offsets und IDs).
    region: usize,
    /// Beginn der Videoliste.
    names: usize,
}

impl Layout {
    fn new(n: usize) -> Option<Self> {
        let records = n.checked_mul(RECORD)?;
        let ids = n.checked_mul(4)?.checked_add(7)? / 8 * 8;
        let meta = HEADER.checked_add(records)?;
        let tables = meta.checked_add(records)?;
        let region = OFFSETS_BYTES.checked_add(ids)?;
        let names = tables.checked_add(region.checked_mul(BLOCKS)?)?;
        Some(Self {
            n,
            meta,
            tables,
            region,
            names,
        })
    }

    fn table(&self, block: usize) -> usize {
        self.tables + block * self.region
    }
}

enum Storage {
    Heap(Vec<u8>),
    #[cfg(feature = "mmap")]
    Mapped(Mmap),
}

impl Storage {
    fn bytes(&self) -> &[u8] {
        match self {
            Storage::Heap(v) => v,
            #[cfg(feature = "mmap")]
            Storage::Mapped(m) => m,
        }
    }
}

/// Sammelt Videos und baut daraus den Index.
#[derive(Default)]
pub struct IndexBuilder {
    videos: Vec<String>,
    owner: Vec<u32>,
    frames: Vec<FrameHash>,
}

impl IndexBuilder {
    /// Fügt ein Video hinzu. Frames mit Qualität unter `min_quality` werden nicht indexiert
    /// (wie beim vPDQ-Matching). Gibt die Zahl der indexierten Frames zurück.
    pub fn add_video(
        &mut self,
        name: impl Into<String>,
        frames: &[FrameHash],
        min_quality: u8,
    ) -> usize {
        let video = self.videos.len() as u32;
        self.videos.push(name.into());
        let before = self.frames.len();
        for f in frames.iter().filter(|f| f.quality >= min_quality) {
            self.frames.push(f.clone());
            self.owner.push(video);
        }
        self.frames.len() - before
    }

    pub fn build(self) -> Result<Index> {
        Index::from_parts(self.videos, self.owner, self.frames)
    }
}

struct VideoInfo {
    name: String,
    /// Zahl der indexierten Frames.
    count: u32,
}

pub struct Index {
    storage: Storage,
    layout: Layout,
    videos: Vec<VideoInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    /// Frame-ID im Index.
    pub id: u32,
    pub distance: u32,
}

/// Ergebnis der Videosuche, Anteile wie bei [`crate::matching::compare`].
#[derive(Debug, Clone, PartialEq)]
pub struct VideoMatch {
    pub video: String,
    /// Anteil der Anfrage-Frames, die im Video vorkommen.
    pub query_in_target: f64,
    /// Anteil der indexierten Frames des Videos, die in der Anfrage vorkommen.
    pub target_in_query: f64,
}

/// Treffer-Video der Suche mit den Frame-Paaren `(Anfrage-Zeit, Ziel-Zeit)`.
type FoundVideo = (VideoMatch, Vec<(f64, f64)>);

/// Videotreffer mit den gemeinsamen Abschnitten (siehe [`crate::align`]).
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedMatch {
    pub video: VideoMatch,
    pub segments: Vec<Segment>,
}

impl Index {
    fn from_parts(videos: Vec<String>, owner: Vec<u32>, frames: Vec<FrameHash>) -> Result<Self> {
        ensure!(owner.len() == frames.len(), "Index inkonsistent");
        ensure!(
            frames.len() < u32::MAX as usize,
            "zu viele Frames für den Index"
        );
        ensure!(
            videos.len() < u32::MAX as usize,
            "zu viele Videos für den Index"
        );
        let n = frames.len();
        let layout = Layout::new(n).context("Index zu groß")?;

        let mut counts = vec![0u32; videos.len()];
        for &v in &owner {
            *counts
                .get_mut(v as usize)
                .context("Frame verweist auf unbekanntes Video")? += 1;
        }

        // Mit der Videoliste, sonst verdoppelt der letzte Teil den Puffer (im WASM-Modul doppelter
        // Spitzenspeicher).
        let names: usize = videos.iter().map(|name| 8 + name.len()).sum();
        let mut buf = Vec::with_capacity(layout.names + names);
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&(n as u64).to_le_bytes());
        buf.extend_from_slice(&(videos.len() as u64).to_le_bytes());
        buf.extend_from_slice(&FLAG_PTS_TIME.to_le_bytes());
        for f in &frames {
            buf.extend_from_slice(&f.hash.0);
        }
        for (f, &owner) in frames.iter().zip(&owner) {
            buf.extend_from_slice(&f.frame.to_le_bytes());
            buf.extend_from_slice(&f.seconds.to_le_bytes());
            buf.extend_from_slice(&owner.to_le_bytes());
            buf.extend_from_slice(&f.run.to_le_bytes());
            buf.push(f.quality);
            buf.extend_from_slice(&[0; 7]);
        }
        for block in 0..BLOCKS {
            write_table(&mut buf, &frames, block);
        }
        for (name, count) in videos.iter().zip(&counts) {
            ensure!(name.len() <= MAX_NAME_LEN, "Videoname zu lang");
            buf.extend_from_slice(&(name.len() as u32).to_le_bytes());
            buf.extend_from_slice(&count.to_le_bytes());
            buf.extend_from_slice(name.as_bytes());
        }
        // Selbst gebaut: die Offset-Tabellen sind richtig, ihre Prüfung (16 x 65 537 Werte) entfällt.
        Self::from_storage_checked(Storage::Heap(buf), false)
    }

    /// Prüft Kopf, Größen, Offset-Tabellen und Videoliste. Die Frame-IDs in den Tabellen werden
    /// hier nicht gelesen (das würde die ganze Datei einlesen), siehe [`Index::verify`].
    fn from_storage(storage: Storage) -> Result<Self> {
        Self::from_storage_checked(storage, true)
    }

    /// Wie [`Index::from_storage`]; `check_tables: false` überspringt die Offset-Tabellen (nur für
    /// Daten aus [`Index::from_parts`]).
    fn from_storage_checked(storage: Storage, check_tables: bool) -> Result<Self> {
        let b = storage.bytes();
        ensure!(
            b.len() >= HEADER && &b[..8] == MAGIC,
            "keine Indexdatei in diesem Format (Kennung oder Version falsch, Index neu bauen)"
        );
        let n = u64_at(b, 8);
        let video_count = u64_at(b, 16);
        ensure!(n < u32::MAX as u64, "zu viele Frames im Index");
        let layout = Layout::new(n as usize).context("Indexkopf unplausibel")?;
        ensure!(b.len() >= layout.names, "Indexdatei abgeschnitten");

        for block in (0..BLOCKS).filter(|_| check_tables) {
            let base = layout.table(block);
            let mut previous = 0;
            for k in 0..=BLOCK_VALUES {
                let offset = u32_at(b, base + 4 * k);
                ensure!(
                    offset >= previous && offset as usize <= layout.n,
                    "Indexdatei beschädigt (Tabelle {block})"
                );
                previous = offset;
            }
            ensure!(
                previous as usize == layout.n,
                "Indexdatei beschädigt (Tabelle {block})"
            );
        }

        let mut videos = Vec::new();
        let mut at = layout.names;
        for _ in 0..video_count {
            ensure!(b.len() - at >= 8, "Indexdatei abgeschnitten (Videoliste)");
            let len = u32_at(b, at) as usize;
            let count = u32_at(b, at + 4);
            at += 8;
            ensure!(
                len <= MAX_NAME_LEN && b.len() - at >= len,
                "Indexdatei beschädigt (Videoname)"
            );
            let name = std::str::from_utf8(&b[at..at + len])
                .context("Videoname ist kein UTF-8")?
                .to_owned();
            at += len;
            videos.push(VideoInfo { name, count });
        }
        ensure!(at == b.len(), "unerwartete Daten am Dateiende");
        Ok(Self {
            storage,
            layout,
            videos,
        })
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

    fn hash(&self, id: usize) -> PdqHash {
        let at = HEADER + id * RECORD;
        let mut h = [0; 32];
        h.copy_from_slice(&self.bytes()[at..at + 32]);
        PdqHash(h)
    }

    fn seconds(&self, id: usize) -> f64 {
        f64::from_bits(u64_at(self.bytes(), self.layout.meta + id * RECORD + 8))
    }

    fn owner(&self, id: usize) -> u32 {
        u32_at(self.bytes(), self.layout.meta + id * RECORD + 16)
    }

    /// Der indexierte Frame mit dieser ID (`id < len()`).
    pub fn frame(&self, id: u32) -> FrameHash {
        let id = id as usize;
        let b = self.bytes();
        let at = self.layout.meta + id * RECORD;
        FrameHash {
            frame: u64_at(b, at),
            seconds: f64::from_bits(u64_at(b, at + 8)),
            quality: b[at + 24],
            hash: self.hash(id),
            run: u32_at(b, at + 20),
        }
    }

    /// Name des Videos, zu dem der Frame gehört (`id < len()`).
    pub fn video_of(&self, id: u32) -> Option<&str> {
        let video = self.videos.get(self.owner(id as usize) as usize)?;
        Some(&video.name)
    }

    /// Alle indexierten Frames mit Hamming-Distanz höchstens `radius`, sortiert nach ID.
    pub fn search(&self, query: &PdqHash, radius: u32) -> Vec<Hit> {
        let block_radius = radius / BLOCKS as u32;
        if block_radius > MAX_BLOCK_RADIUS {
            return self.scan(query, radius);
        }
        let b = self.bytes();
        let mut candidates = Vec::new();
        for block in 0..BLOCKS {
            let base = self.layout.table(block);
            let ids = base + OFFSETS_BYTES;
            for_each_neighbor(block_key(query, block), block_radius, |key| {
                let k = base + 4 * key as usize;
                let (start, end) = (u32_at(b, k) as usize, u32_at(b, k + 4) as usize);
                candidates.extend(
                    b[ids + 4 * start..ids + 4 * end]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| u32::from_le_bytes(*c)),
                );
            });
        }
        candidates.sort_unstable();
        candidates.dedup();
        candidates
            .into_iter()
            // Eine beschädigte Datei kann ungültige IDs enthalten, siehe `verify`.
            .filter(|&id| (id as usize) < self.layout.n)
            .filter_map(|id| {
                let distance = query.distance(&self.hash(id as usize));
                (distance <= radius).then_some(Hit { id, distance })
            })
            .collect()
    }

    /// Linearer Scan, für große Radien und als Gegenprobe in Tests.
    fn scan(&self, query: &PdqHash, radius: u32) -> Vec<Hit> {
        (0..self.layout.n)
            .filter_map(|id| {
                let distance = query.distance(&self.hash(id));
                (distance <= radius).then_some(Hit {
                    id: id as u32,
                    distance,
                })
            })
            .collect()
    }

    /// Findet Videos, die Frames der Anfrage enthalten (Stimmen pro Video, Abschnitt 5.3).
    ///
    /// Die Anteile sind dieselben wie bei `compare` (ohne Zusammenfassen im Ziel; die
    /// Qualitätsschwelle gilt für die Anfrage hier und für das Ziel beim Aufbau des Index).
    /// Ausgegeben werden Videos, bei denen mindestens einer der beiden Anteile `min_share`
    /// erreicht, absteigend nach dem größeren Anteil.
    pub fn query_video(
        &self,
        frames: &[FrameHash],
        config: MatchConfig,
        min_share: f64,
    ) -> Vec<VideoMatch> {
        let (_, found) = self.run_query(frames, config, min_share, false);
        found.into_iter().map(|(m, _)| m).collect()
    }

    /// Wie [`Index::query_video`], dazu je Video die gemeinsamen Abschnitte mit Zeitversatz
    /// (Phase 3). Die Treffer der Suche sind schon die Frame-Paare für das Alignment.
    pub fn query_video_aligned(
        &self,
        frames: &[FrameHash],
        config: MatchConfig,
        min_share: f64,
        align: AlignConfig,
    ) -> Result<Vec<AlignedMatch>> {
        let (mut times, found) = self.run_query(frames, config, min_share, true);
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

    /// Gemeinsamer Teil der Videosuche. Liefert die Zeiten der verwertbaren Anfrage-Frames und je
    /// Treffer-Video die Anteile samt Frame-Paaren (nur mit `collect_pairs`, sonst leer).
    fn run_query(
        &self,
        frames: &[FrameHash],
        config: MatchConfig,
        min_share: f64,
        collect_pairs: bool,
    ) -> (Vec<f64>, Vec<FoundVideo>) {
        let merged;
        let frames = match config.merge_distance {
            Some(d) => {
                merged = merge_similar(frames, d);
                &merged[..]
            }
            None => frames,
        };
        let usable: Vec<&FrameHash> = frames
            .iter()
            .filter(|f| f.quality >= config.min_quality)
            .collect();
        let times: Vec<f64> = usable.iter().map(|f| f.seconds).collect();
        if usable.is_empty() {
            return (times, Vec::new());
        }

        struct Votes {
            query_hits: usize,
            last_query: usize,
            targets: HashSet<u32>,
            pairs: Vec<(f64, f64)>,
        }
        let mut votes: HashMap<u32, Votes> = HashMap::new();
        for (qi, f) in usable.iter().enumerate() {
            for hit in self.search(&f.hash, config.max_distance) {
                let owner = self.owner(hit.id as usize);
                if owner as usize >= self.videos.len() {
                    continue; // beschädigte Datei, siehe `verify`
                }
                let v = votes.entry(owner).or_insert(Votes {
                    query_hits: 0,
                    last_query: usize::MAX,
                    targets: HashSet::new(),
                    pairs: Vec::new(),
                });
                if v.last_query != qi {
                    v.last_query = qi;
                    v.query_hits += 1;
                }
                v.targets.insert(hit.id);
                if collect_pairs {
                    v.pairs.push((f.seconds, self.seconds(hit.id as usize)));
                }
            }
        }

        let best = |m: &VideoMatch| m.query_in_target.max(m.target_in_query);
        let mut found: Vec<FoundVideo> = votes
            .into_iter()
            .map(|(video, v)| {
                let info = &self.videos[video as usize];
                let m = VideoMatch {
                    video: info.name.clone(),
                    query_in_target: v.query_hits as f64 / usable.len() as f64,
                    target_in_query: v.targets.len() as f64 / info.count.max(1) as f64,
                };
                (m, v.pairs)
            })
            .filter(|(m, _)| best(m) >= min_share)
            .collect();
        found.sort_by(|(a, _), (b, _)| {
            best(b)
                .total_cmp(&best(a))
                .then_with(|| a.video.cmp(&b.video))
        });
        (times, found)
    }

    /// Prüft den gesamten Inhalt (liest die ganze Datei): Videozuordnung, Frame-Zähler und dass
    /// jede Frame-ID in jeder Tabelle genau einmal im Eimer ihres Blockwerts liegt.
    pub fn verify(&self) -> Result<()> {
        let n = self.layout.n;
        let b = self.bytes();
        let mut counts = vec![0u32; self.videos.len()];
        for id in 0..n {
            let owner = self.owner(id) as usize;
            *counts
                .get_mut(owner)
                .with_context(|| format!("Frame {id} verweist auf unbekanntes Video"))? += 1;
        }
        for (info, &count) in self.videos.iter().zip(&counts) {
            ensure!(
                info.count == count,
                "Frame-Zähler von {} stimmt nicht",
                info.name
            );
        }
        for block in 0..BLOCKS {
            let base = self.layout.table(block);
            let ids = base + OFFSETS_BYTES;
            let mut seen = vec![false; n];
            for key in 0..BLOCK_VALUES {
                let (start, end) = (
                    u32_at(b, base + 4 * key) as usize,
                    u32_at(b, base + 4 * key + 4) as usize,
                );
                for c in b[ids + 4 * start..ids + 4 * end].as_chunks::<4>().0 {
                    let id = u32::from_le_bytes(*c) as usize;
                    ensure!(id < n, "Tabelle {block}: ungültige Frame-ID {id}");
                    ensure!(!seen[id], "Tabelle {block}: Frame {id} doppelt");
                    seen[id] = true;
                    ensure!(
                        block_key(&self.hash(id), block) as usize == key,
                        "Tabelle {block}: Frame {id} im falschen Eimer"
                    );
                }
            }
        }
        Ok(())
    }

    /// Stammen die Sekunden im Index aus den Zeitstempeln (PTS)? Ältere Dateien (Flag 0) rechneten
    /// mit Frame-Nummer / Bildrate; bei Material mit wechselnder Bildrate ist ihre Zeit ungenau.
    pub fn has_pts_time_base(&self) -> bool {
        u64_at(self.bytes(), 24) & FLAG_PTS_TIME != 0
    }

    /// Der Index im Dateiformat.
    pub fn to_bytes(&self) -> &[u8] {
        self.bytes()
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::from_storage(Storage::Heap(bytes))
    }

    /// Schreibt den Index (Feature `mmap`). Die Datei entsteht unter anderem Namen und wird dann umbenannt, damit
    /// ein anderer Prozess, der die alte Datei gerade eingeblendet hat, nicht abstürzt.
    #[cfg(feature = "mmap")]
    pub fn save(&self, path: &Path) -> Result<()> {
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = std::path::PathBuf::from(tmp);
        let write = || -> Result<()> {
            let mut file = File::create(&tmp)
                .with_context(|| format!("{} nicht beschreibbar", tmp.display()))?;
            file.write_all(self.bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, path)?;
            Ok(())
        };
        write().inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }

    /// Blendet eine Indexdatei ein (Feature `mmap`). Die Daten werden erst beim Suchen gelesen.
    #[cfg(feature = "mmap")]
    pub fn load(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("{} nicht lesbar", path.display()))?;
        // SAFETY: Die Datei wird nur gelesen. Wird sie während der Laufzeit mit weniger Bytes
        // überschrieben (statt wie in `save` ersetzt), kann der Zugriff abstürzen; das ist bei
        // jedem mmap so und wird hier in Kauf genommen. Alle Zugriffe sind Bytezugriffe mit
        // Bereichsprüfung, es werden keine Zeiger auf Strukturen umgedeutet.
        let map = unsafe { Mmap::map(&file) }
            .with_context(|| format!("{} nicht einblendbar", path.display()))?;
        Self::from_storage(Storage::Mapped(map))
            .with_context(|| format!("{} ist keine gültige Indexdatei", path.display()))
    }
}

/// Ruft `f(i, j)` für alle Paare mit `query[i].hash.distance(&target[j].hash) <= max_distance`
/// auf, in derselben Reihenfolge wie die Brute-Force-Schleife (nach `i`, dann nach `j`).
///
/// Sucht über einen MIH-Index des Ziels im Speicher (exakt, siehe Modulkopf). Der Aufbau kostet
/// fest etwa 4,2 MB und 16 Tabellen mit je 65 537 Offsets; das lohnt erst ab etwa 10^5 bis 10^6
/// Vergleichen (im WASM-Modul gemessen, siehe `docs/wasm-kern.md`). Bricht ab, sobald `f` einen
/// Fehler liefert.
pub fn for_each_similar(
    query: &[&FrameHash],
    target: &[&FrameHash],
    max_distance: u32,
    mut f: impl FnMut(usize, usize) -> Result<()>,
) -> Result<()> {
    if query.is_empty() || target.is_empty() {
        return Ok(());
    }
    let frames: Vec<FrameHash> = target.iter().map(|&t| t.clone()).collect();
    let index = Index::from_parts(vec![String::new()], vec![0; frames.len()], frames)?;
    for (i, q) in query.iter().enumerate() {
        for hit in index.search(&q.hash, max_distance) {
            f(i, hit.id as usize)?;
        }
    }
    Ok(())
}

/// Schreibt Offsets und IDs der Tabelle für `block` (CSR-Format) an das Ende von `buf`.
fn write_table(buf: &mut Vec<u8>, frames: &[FrameHash], block: usize) {
    let mut offsets = vec![0u32; BLOCK_VALUES + 1];
    for f in frames {
        offsets[block_key(&f.hash, block) as usize + 1] += 1;
    }
    for i in 0..BLOCK_VALUES {
        offsets[i + 1] += offsets[i];
    }
    let mut cursor = offsets.clone();
    let mut ids = vec![0u32; frames.len()];
    for (id, f) in frames.iter().enumerate() {
        let key = block_key(&f.hash, block) as usize;
        ids[cursor[key] as usize] = id as u32;
        cursor[key] += 1;
    }
    for o in &offsets {
        buf.extend_from_slice(&o.to_le_bytes());
    }
    buf.extend_from_slice(&[0; 4]);
    for id in &ids {
        buf.extend_from_slice(&id.to_le_bytes());
    }
    if frames.len() % 2 == 1 {
        buf.extend_from_slice(&[0; 4]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matching::compare;
    #[cfg(feature = "mmap")]
    use std::fs;

    /// Kleiner deterministischer Zufallsgenerator (SplitMix64).
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn hash(&mut self) -> PdqHash {
            let mut h = [0u8; 32];
            for chunk in h.chunks_mut(8) {
                chunk.copy_from_slice(&self.next().to_le_bytes());
            }
            PdqHash(h)
        }

        /// Kopie von `base` mit genau `bits` verschiedenen gekippten Bits.
        fn flipped(&mut self, base: &PdqHash, bits: usize) -> PdqHash {
            let mut h = *base;
            let mut positions: Vec<usize> = (0..256).collect();
            for i in 0..bits {
                let j = i + (self.next() % (256 - i) as u64) as usize;
                positions.swap(i, j);
                h.0[positions[i] / 8] ^= 1 << (positions[i] % 8);
            }
            h
        }
    }

    fn frame(hash: PdqHash, quality: u8) -> FrameHash {
        FrameHash {
            frame: 0,
            seconds: 0.0,
            quality,
            hash,
            run: 1,
        }
    }

    fn index_of(videos: &[(&str, Vec<PdqHash>)]) -> Index {
        let mut builder = IndexBuilder::default();
        for (name, hashes) in videos {
            let frames: Vec<_> = hashes.iter().map(|&h| frame(h, 100)).collect();
            builder.add_video(*name, &frames, 50);
        }
        builder.build().unwrap()
    }

    #[test]
    fn matches_linear_scan() {
        let mut rng = Rng(1);
        let hashes: Vec<_> = (0..4000).map(|_| rng.hash()).collect();
        // Nahe Kopien, damit es bei jedem Radius echte Treffer gibt.
        let mut all = hashes.clone();
        for (i, base) in hashes.iter().enumerate().take(400) {
            all.push(rng.flipped(base, (i % 60) + 1));
        }
        let index = index_of(&[("a", all.clone())]);

        for radius in [0, 1, 5, 16, 31, 32, 47, 48, 60, 255] {
            let mut found_any = false;
            for i in 0..60 {
                let query = rng.flipped(&all[i * 50], i % 40);
                let fast = index.search(&query, radius);
                let slow = index.scan(&query, radius);
                assert_eq!(fast, slow, "Radius {radius}, Anfrage {i}");
                found_any |= fast.len() > 1;
            }
            if radius >= 5 {
                assert!(found_any, "Test ohne Treffer bei Radius {radius}");
            }
        }
    }

    #[test]
    fn neighbors_cover_all_values_within_radius() {
        for radius in 0..=2u32 {
            let key = 0b1010_0110_0101_1001u16;
            let mut seen = HashSet::new();
            for_each_neighbor(key, radius, |k| assert!(seen.insert(k), "doppelt: {k:#x}"));
            let expected = (0..=u16::MAX)
                .filter(|v| (v ^ key).count_ones() <= radius)
                .count();
            assert_eq!(seen.len(), expected);
        }
    }

    #[test]
    fn video_query_agrees_with_compare() {
        let mut rng = Rng(7);
        let long: Vec<_> = (0..40).map(|_| rng.hash()).collect();
        let other: Vec<_> = (0..40).map(|_| rng.hash()).collect();
        // Anfrage: 10 leicht veränderte Frames aus `long`, 5 fremde.
        let mut query: Vec<_> = (0..10).map(|i| rng.flipped(&long[i * 3], 10)).collect();
        query.extend((0..5).map(|_| rng.hash()));
        let index = index_of(&[("long", long.clone()), ("other", other.clone())]);

        let to_frames = |hashes: &[PdqHash]| -> Vec<FrameHash> {
            hashes.iter().map(|&h| frame(h, 100)).collect()
        };
        let config = MatchConfig::default();
        let matches = index.query_video(&to_frames(&query), config, 0.0);
        let reference = compare(&to_frames(&query), &to_frames(&long), config).unwrap();

        let long_match = matches.iter().find(|m| m.video == "long").unwrap();
        assert_eq!(long_match.query_in_target, reference.query_in_target);
        assert_eq!(long_match.target_in_query, reference.target_in_query);
        assert!((long_match.query_in_target - 10.0 / 15.0).abs() < 1e-9);
        // Das fremde Video taucht nicht auf, und `long` steht vorn.
        assert!(matches.iter().all(|m| m.video != "other"));
        assert_eq!(matches[0].video, "long");
    }

    fn timed(hash: PdqHash, seconds: f64) -> FrameHash {
        FrameHash {
            seconds,
            ..frame(hash, 100)
        }
    }

    #[test]
    fn aligned_query_finds_offset_and_range() {
        let mut rng = Rng(21);
        let long: Vec<_> = (0..60).map(|_| rng.hash()).collect();
        let other: Vec<_> = (0..60).map(|_| rng.hash()).collect();
        let mut builder = IndexBuilder::default();
        for (name, hashes) in [("long", &long), ("other", &other)] {
            let frames: Vec<_> = hashes
                .iter()
                .enumerate()
                .map(|(i, &h)| timed(h, i as f64))
                .collect();
            builder.add_video(name, &frames, 50);
        }
        let index = builder.build().unwrap();

        // Anfrage: Sekunden 20..30 von `long`, leicht verändert, als eigenes Video ab Sekunde 0.
        let mut query: Vec<_> = (20..30)
            .map(|i| timed(rng.flipped(&long[i], 8), (i - 20) as f64))
            .collect();
        // Dazu ein fremder Frame mitten drin (Lücke von einer Sekunde).
        query[4] = timed(rng.hash(), 4.0);

        let found = index
            .query_video_aligned(&query, MatchConfig::default(), 0.1, AlignConfig::default())
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].video.video, "long");
        let segments = &found[0].segments;
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].offset, 20.0);
        assert_eq!((segments[0].query_start, segments[0].query_end), (0.0, 9.0));
        assert_eq!(
            (segments[0].target_start, segments[0].target_end),
            (20.0, 29.0)
        );
        assert_eq!(segments[0].matches, 9);
        assert!((segments[0].density - 0.9).abs() < 1e-9);

        // Ohne Alignment dieselben Anteile.
        let plain = index.query_video(&query, MatchConfig::default(), 0.1);
        assert_eq!(plain, vec![found[0].video.clone()]);
    }

    #[test]
    fn min_share_and_quality_filter() {
        let mut rng = Rng(3);
        let hashes: Vec<_> = (0..20).map(|_| rng.hash()).collect();
        let mut builder = IndexBuilder::default();
        let frames: Vec<_> = hashes
            .iter()
            .enumerate()
            .map(|(i, &h)| frame(h, if i < 5 { 10 } else { 100 }))
            .collect();
        // Frames mit geringer Qualität kommen nicht in den Index.
        assert_eq!(builder.add_video("v", &frames, 50), 15);
        let index = builder.build().unwrap();
        assert_eq!(index.len(), 15);

        let query = [frame(hashes[10], 100)];
        let config = MatchConfig::default();
        assert_eq!(index.query_video(&query, config, 0.5).len(), 1);
        assert!(index.query_video(&query, config, 1.1).is_empty());
        // Anfrage mit zu geringer Qualität: keine Treffer.
        assert!(
            index
                .query_video(&[frame(hashes[10], 10)], config, 0.0)
                .is_empty()
        );
    }

    /// Eindeutiger Dateiname im Temp-Verzeichnis, wird beim Ende gelöscht.
    #[cfg(feature = "mmap")]
    struct TempFile(std::path::PathBuf);

    #[cfg(feature = "mmap")]
    impl TempFile {
        fn new(tag: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!(
                "oxiframe-test-{}-{tag}-{n}.idx",
                std::process::id()
            )))
        }
    }

    #[cfg(feature = "mmap")]
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn sample_index(seed: u64) -> (Index, Vec<PdqHash>, Rng) {
        let mut rng = Rng(seed);
        let hashes: Vec<_> = (0..301).map(|_| rng.hash()).collect(); // ungerade Zahl: Füllbytes
        let index = index_of(&[
            ("ä.mp4", hashes[..100].to_vec()),
            ("b.mp4", hashes[100..].to_vec()),
        ]);
        (index, hashes, rng)
    }

    #[test]
    fn bytes_roundtrip_and_verify() {
        let (index, hashes, mut rng) = sample_index(11);
        index.verify().unwrap();
        let loaded = Index::from_bytes(index.to_bytes().to_vec()).unwrap();
        loaded.verify().unwrap();
        assert_eq!(loaded.len(), 301);
        assert_eq!(loaded.video_count(), 2);
        let query = rng.flipped(&hashes[150], 12);
        let hits = loaded.search(&query, 31);
        assert_eq!(hits, index.search(&query, 31));
        assert_eq!(loaded.video_of(hits[0].id), Some("b.mp4"));
        assert_eq!(loaded.frame(hits[0].id).hash, hashes[150]);
        assert_eq!(loaded.video_of(5), Some("ä.mp4"));
    }

    #[test]
    fn empty_index_works() {
        let index = IndexBuilder::default().build().unwrap();
        index.verify().unwrap();
        assert!(index.is_empty());
        assert!(index.search(&PdqHash([0; 32]), 31).is_empty());
        let again = Index::from_bytes(index.to_bytes().to_vec()).unwrap();
        assert_eq!(again.len(), 0);
    }

    #[cfg(feature = "mmap")]
    #[test]
    fn file_is_memory_mapped_and_replaceable() {
        let (index, hashes, mut rng) = sample_index(12);
        let file = TempFile::new("roundtrip");
        index.save(&file.0).unwrap();
        assert!(!file.0.with_extension("idx.tmp").exists());

        let mapped = Index::load(&file.0).unwrap();
        mapped.verify().unwrap();
        let query = rng.flipped(&hashes[7], 9);
        assert_eq!(mapped.search(&query, 31), index.search(&query, 31));

        // Neuer Index an derselben Stelle, während der alte noch eingeblendet ist.
        let other = index_of(&[("neu.mp4", vec![rng.hash(); 3])]);
        other.save(&file.0).unwrap();
        assert_eq!(mapped.search(&query, 31), index.search(&query, 31));
        assert_eq!(Index::load(&file.0).unwrap().len(), 3);
    }

    #[test]
    fn time_base_flag_is_set_and_old_files_still_load() {
        let (index, _, _) = sample_index(13);
        assert!(index.has_pts_time_base());
        let mut old = index.to_bytes().to_vec();
        old[24..32].fill(0);
        let loaded = Index::from_bytes(old).unwrap();
        assert!(!loaded.has_pts_time_base());
        loaded.verify().unwrap();
        assert_eq!(loaded.len(), index.len());
    }

    #[test]
    fn broken_files_are_rejected_or_harmless() {
        let (index, hashes, _) = sample_index(13);
        let bytes = index.to_bytes().to_vec();
        let layout = index.layout;

        // Abgeschnitten, falsche Kennung, Müll, alte Version.
        assert!(Index::from_bytes(bytes[..bytes.len() - 1].to_vec()).is_err());
        assert!(Index::from_bytes(bytes[..40].to_vec()).is_err());
        assert!(Index::from_bytes(b"kein Index".to_vec()).is_err());
        assert!(Index::from_bytes(Vec::new()).is_err());
        let mut old = bytes.clone();
        old[..8].copy_from_slice(b"OXIIDX01");
        assert!(Index::from_bytes(old).is_err());
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(Index::from_bytes(trailing).is_err());

        // Offsets nicht aufsteigend: schon beim Öffnen erkannt.
        let mut bad_offsets = bytes.clone();
        let at = layout.table(3) + 4 * 100;
        bad_offsets[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Index::from_bytes(bad_offsets).is_err());

        // Ungültiges Video bei einem Frame: öffnet, `verify` meldet es, Suche stürzt nicht ab.
        let mut bad_owner = bytes.clone();
        let at = layout.meta + 5 * RECORD + 16;
        bad_owner[at..at + 4].copy_from_slice(&9u32.to_le_bytes());
        let broken = Index::from_bytes(bad_owner).unwrap();
        assert!(broken.verify().is_err());
        assert_eq!(broken.video_of(5), None);
        let frames = [frame(hashes[5], 100)];
        let _ = broken.query_video(&frames, MatchConfig::default(), 0.0);

        // Ungültige Frame-ID in einer Tabelle.
        let mut bad_id = bytes.clone();
        let at = layout.table(0) + OFFSETS_BYTES;
        bad_id[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let broken = Index::from_bytes(bad_id).unwrap();
        assert!(broken.verify().is_err());
        let _ = broken.search(&hashes[0], 31);

        // Frame im falschen Eimer.
        let mut bad_hash = bytes.clone();
        bad_hash[HEADER..HEADER + 32].fill(0xAA);
        assert!(Index::from_bytes(bad_hash).unwrap().verify().is_err());
    }

    /// Messung mit 1 Mio. Hashes: `cargo test --release -- --ignored --nocapture bench`
    #[cfg(feature = "mmap")]
    #[test]
    #[ignore]
    fn bench_one_million() {
        use std::time::Instant;
        let rss = || -> String {
            fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|s| {
                    s.lines()
                        .find(|l| l.starts_with("VmRSS"))
                        .map(str::to_owned)
                })
                .unwrap_or_default()
        };
        let mut rng = Rng(42);
        let hashes: Vec<_> = (0..1_000_000).map(|_| rng.hash()).collect();
        let started = Instant::now();
        let index = index_of(&[("bench", hashes.clone())]);
        println!("Aufbau: {:?}", started.elapsed());

        let file = TempFile::new("bench");
        let started = Instant::now();
        index.save(&file.0).unwrap();
        println!(
            "Speichern: {:?}, {} MB",
            started.elapsed(),
            index.to_bytes().len() >> 20
        );
        drop(index);
        drop(hashes.clone());

        let started = Instant::now();
        let index = Index::load(&file.0).unwrap();
        println!(
            "Laden (mmap + Prüfung des Kopfs): {:?}, {}",
            started.elapsed(),
            rss()
        );

        let queries: Vec<_> = (0..1000)
            .map(|i| rng.flipped(&hashes[i * 997], 20))
            .collect();
        let started = Instant::now();
        let first: usize = queries
            .iter()
            .take(10)
            .map(|q| index.search(q, 31).len())
            .sum();
        println!(
            "erste 10 Anfragen: {:?} (Treffer {first})",
            started.elapsed()
        );
        let started = Instant::now();
        let hits: usize = queries.iter().map(|q| index.search(q, 31).len()).sum();
        println!(
            "1000 Anfragen (Index): {:?}, Treffer {hits}, {}",
            started.elapsed(),
            rss()
        );

        let started = Instant::now();
        let slow: usize = queries
            .iter()
            .take(100)
            .map(|q| index.scan(q, 31).len())
            .sum();
        println!(
            "100 Anfragen (linear): {:?}, Treffer {slow}",
            started.elapsed()
        );
        let started = Instant::now();
        index.verify().unwrap();
        println!("verify: {:?}", started.elapsed());
        assert!(hits >= 1000);
    }

    /// Spitzenwert des Speichers (VmHWM) in MB.
    #[cfg(feature = "mmap")]
    fn peak_rss_mb() -> f64 {
        fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                let line = s.lines().find(|l| l.starts_with("VmHWM:"))?.to_owned();
                line.split_whitespace().nth(1)?.parse::<f64>().ok()
            })
            .map_or(f64::NAN, |kb| kb / 1024.0)
    }

    /// Skalierung: Standard 36 Mio. Zufalls-Hashes (ca. 10 000 h bei 1 Frame/s), per
    /// `OXIFRAME_BENCH_FRAMES` änderbar. Die Indexdatei liegt in `OXIFRAME_BENCH_DIR` (Standard:
    /// Temp-Ordner; bei tmpfs belegt sie Arbeitsspeicher). Ausführen:
    /// `cargo test --release -- --ignored --nocapture --test-threads=1 bench_large_index`
    #[cfg(feature = "mmap")]
    #[test]
    #[ignore = "Langläufer"]
    fn bench_large_index() {
        use std::time::Instant;
        let total: usize = std::env::var("OXIFRAME_BENCH_FRAMES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(36_000_000);
        let dir = std::env::var_os("OXIFRAME_BENCH_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = dir.join(format!("oxiframe-bench-large-{}.idx", std::process::id()));
        let _cleanup = TempFile(path.clone());
        println!("Frames: {total}, Datei: {}", path.display());

        // Videos zu 3600 Frames (1 h bei 1 Frame/s). Jede 360 000ste Anfrage-Vorlage wird gemerkt.
        let mut rng = Rng(7);
        let started = Instant::now();
        let mut builder = IndexBuilder::default();
        let mut samples = Vec::new();
        let mut made = 0;
        let mut v = 0;
        while made < total {
            let n = 3600.min(total - made);
            let frames: Vec<_> = (0..n)
                .map(|i| {
                    let h = rng.hash();
                    if (made + i) % (total / 100).max(1) == 0 {
                        samples.push(h);
                    }
                    FrameHash {
                        frame: i as u64,
                        seconds: i as f64,
                        quality: 100,
                        hash: h,
                        run: 1,
                    }
                })
                .collect();
            builder.add_video(format!("video-{v}"), &frames, 50);
            made += n;
            v += 1;
        }
        println!(
            "Erzeugen der Frames: {:?}, {v} Videos, Max-RSS {:.0} MB",
            started.elapsed(),
            peak_rss_mb()
        );
        let started = Instant::now();
        let index = builder.build().unwrap();
        println!(
            "Aufbau: {:?}, Max-RSS {:.0} MB",
            started.elapsed(),
            peak_rss_mb()
        );
        let size = index.to_bytes().len();
        let started = Instant::now();
        index.save(&path).unwrap();
        println!(
            "Speichern: {:?}, Dateigröße {} MB ({:.1} Byte je Frame)",
            started.elapsed(),
            size >> 20,
            size as f64 / total as f64
        );
        drop(index);

        let started = Instant::now();
        let index = Index::load(&path).unwrap();
        println!(
            "Laden (mmap): {:?}, Max-RSS {:.0} MB",
            started.elapsed(),
            peak_rss_mb()
        );
        assert_eq!(index.len(), total);

        let queries: Vec<_> = samples
            .iter()
            .take(100)
            .map(|h| rng.flipped(h, 20))
            .collect();
        assert_eq!(queries.len(), 100);
        let started = Instant::now();
        let hits: usize = queries.iter().map(|q| index.search(q, 31).len()).sum();
        let elapsed = started.elapsed();
        println!(
            "100 Anfragen Radius 31: {elapsed:?} ({:?} je Anfrage), {hits} Treffer, Max-RSS {:.0} MB",
            elapsed / 100,
            peak_rss_mb()
        );
        // Zweiter Durchlauf (Seiten im Cache)
        let started = Instant::now();
        let again: usize = queries.iter().map(|q| index.search(q, 31).len()).sum();
        println!("100 Anfragen, zweiter Durchlauf: {:?}", started.elapsed());
        assert_eq!(hits, again);
        assert!(hits >= 100, "jede Anfrage muss ihre Vorlage finden");
    }
}
