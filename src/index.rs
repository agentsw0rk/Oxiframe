//! Binärindex für PDQ-Hashes: Multi-Index-Hashing (MIH).
//!
//! Der 256-Bit-Hash wird in 16 Blöcke zu je 16 Bit geteilt, je Block gibt es eine Tabelle
//! `Blockwert -> Frame-IDs`. Nach dem Schubfachprinzip gilt: Liegt ein Hash höchstens `r` Bit
//! von der Anfrage entfernt, dann weicht mindestens ein Block um höchstens `r / 16` Bit ab.
//! Es genügt also, je Block alle Werte bis zu dieser Distanz nachzuschlagen und die Kandidaten
//! voll zu prüfen. Das Ergebnis ist exakt (kein Recall-Verlust). Für den Standard-Schwellwert 31
//! sind es je Block 17 Nachschläge. Bis Radius 47 wird der Index genutzt, darüber wird linear
//! gescannt.
//!
//! Der Index liegt im Arbeitsspeicher und ist nach dem Aufbau unveränderlich.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use crate::hash::{FrameHash, PdqHash};
use crate::matching::{MatchConfig, merge_similar};

const BLOCKS: usize = 16;
const BLOCK_VALUES: usize = 1 << 16;
const MAX_BLOCK_RADIUS: u32 = 2;
/// Größter Radius, für den der Index genutzt wird (darüber: linearer Scan).
pub const MAX_INDEXED_RADIUS: u32 = (MAX_BLOCK_RADIUS + 1) * BLOCKS as u32 - 1;

const MAGIC: &[u8; 8] = b"OXIIDX01";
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

/// Eine Tabelle im CSR-Format: `ids[offsets[k]..offsets[k + 1]]` sind die Frames mit Blockwert `k`.
struct Table {
    offsets: Vec<u32>,
    ids: Vec<u32>,
}

impl Table {
    fn build(frames: &[FrameHash], block: usize) -> Self {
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
        Self { offsets, ids }
    }

    fn bucket(&self, key: u16) -> &[u32] {
        let key = key as usize;
        &self.ids[self.offsets[key] as usize..self.offsets[key + 1] as usize]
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

pub struct Index {
    videos: Vec<String>,
    /// Zu jedem Frame das Video, zu dem er gehört.
    owner: Vec<u32>,
    frames: Vec<FrameHash>,
    /// Zahl der indexierten Frames je Video.
    counts: Vec<u32>,
    tables: Vec<Table>,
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
        let mut counts = vec![0u32; videos.len()];
        for &v in &owner {
            *counts
                .get_mut(v as usize)
                .context("Frame verweist auf unbekanntes Video")? += 1;
        }
        let tables = (0..BLOCKS).map(|b| Table::build(&frames, b)).collect();
        Ok(Self {
            videos,
            owner,
            frames,
            counts,
            tables,
        })
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn video_count(&self) -> usize {
        self.videos.len()
    }

    pub fn frame(&self, id: u32) -> &FrameHash {
        &self.frames[id as usize]
    }

    pub fn video_of(&self, id: u32) -> &str {
        &self.videos[self.owner[id as usize] as usize]
    }

    /// Alle indexierten Frames mit Hamming-Distanz höchstens `radius`, sortiert nach ID.
    pub fn search(&self, query: &PdqHash, radius: u32) -> Vec<Hit> {
        let block_radius = radius / BLOCKS as u32;
        if block_radius > MAX_BLOCK_RADIUS {
            return self.scan(query, radius);
        }
        let mut candidates = Vec::new();
        for (block, table) in self.tables.iter().enumerate() {
            for_each_neighbor(block_key(query, block), block_radius, |key| {
                candidates.extend_from_slice(table.bucket(key));
            });
        }
        candidates.sort_unstable();
        candidates.dedup();
        candidates
            .into_iter()
            .filter_map(|id| {
                let distance = query.distance(&self.frames[id as usize].hash);
                (distance <= radius).then_some(Hit { id, distance })
            })
            .collect()
    }

    /// Linearer Scan, für große Radien und als Gegenprobe in Tests.
    fn scan(&self, query: &PdqHash, radius: u32) -> Vec<Hit> {
        self.frames
            .iter()
            .enumerate()
            .filter_map(|(id, f)| {
                let distance = query.distance(&f.hash);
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
        if usable.is_empty() {
            return Vec::new();
        }

        struct Votes {
            query_hits: usize,
            last_query: usize,
            targets: HashSet<u32>,
        }
        let mut votes: HashMap<u32, Votes> = HashMap::new();
        for (qi, f) in usable.iter().enumerate() {
            for hit in self.search(&f.hash, config.max_distance) {
                let v = votes.entry(self.owner[hit.id as usize]).or_insert(Votes {
                    query_hits: 0,
                    last_query: usize::MAX,
                    targets: HashSet::new(),
                });
                if v.last_query != qi {
                    v.last_query = qi;
                    v.query_hits += 1;
                }
                v.targets.insert(hit.id);
            }
        }

        let mut matches: Vec<VideoMatch> = votes
            .into_iter()
            .map(|(video, v)| VideoMatch {
                video: self.videos[video as usize].clone(),
                query_in_target: v.query_hits as f64 / usable.len() as f64,
                target_in_query: v.targets.len() as f64 / self.counts[video as usize] as f64,
            })
            .filter(|m| m.query_in_target.max(m.target_in_query) >= min_share)
            .collect();
        let best = |m: &VideoMatch| m.query_in_target.max(m.target_in_query);
        matches.sort_by(|a, b| {
            best(b)
                .total_cmp(&best(a))
                .then_with(|| a.video.cmp(&b.video))
        });
        matches
    }

    pub fn write_to(&self, w: &mut impl Write) -> io::Result<()> {
        w.write_all(MAGIC)?;
        w.write_all(&(self.videos.len() as u32).to_le_bytes())?;
        for name in &self.videos {
            w.write_all(&(name.len() as u32).to_le_bytes())?;
            w.write_all(name.as_bytes())?;
        }
        w.write_all(&(self.frames.len() as u64).to_le_bytes())?;
        for (f, &owner) in self.frames.iter().zip(&self.owner) {
            w.write_all(&owner.to_le_bytes())?;
            w.write_all(&f.hash.0)?;
            w.write_all(&f.frame.to_le_bytes())?;
            w.write_all(&f.seconds.to_le_bytes())?;
            w.write_all(&[f.quality])?;
            w.write_all(&f.run.to_le_bytes())?;
        }
        Ok(())
    }

    pub fn read_from(r: &mut impl Read) -> Result<Self> {
        fn array<const N: usize>(r: &mut impl Read) -> Result<[u8; N]> {
            let mut buf = [0; N];
            r.read_exact(&mut buf).context("Indexdatei abgeschnitten")?;
            Ok(buf)
        }
        ensure!(
            &array::<8>(r)? == MAGIC,
            "keine Indexdatei (falsche Kennung oder Version)"
        );

        let video_count = u32::from_le_bytes(array(r)?) as usize;
        let mut videos = Vec::with_capacity(video_count.min(1 << 16));
        for _ in 0..video_count {
            let len = u32::from_le_bytes(array(r)?) as usize;
            ensure!(len <= MAX_NAME_LEN, "Videoname zu lang");
            let mut name = vec![0; len];
            r.read_exact(&mut name)
                .context("Indexdatei abgeschnitten")?;
            videos.push(String::from_utf8(name).context("Videoname ist kein UTF-8")?);
        }

        let frame_count = u64::from_le_bytes(array(r)?);
        ensure!(
            frame_count < u32::MAX as u64,
            "zu viele Frames für den Index"
        );
        let cap = (frame_count as usize).min(1 << 20);
        let (mut owner, mut frames) = (Vec::with_capacity(cap), Vec::with_capacity(cap));
        for _ in 0..frame_count {
            owner.push(u32::from_le_bytes(array(r)?));
            frames.push(FrameHash {
                hash: PdqHash(array(r)?),
                frame: u64::from_le_bytes(array(r)?),
                seconds: f64::from_le_bytes(array(r)?),
                quality: array::<1>(r)?[0],
                run: u32::from_le_bytes(array(r)?),
            });
        }
        Self::from_parts(videos, owner, frames)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let mut w = BufWriter::new(
            File::create(path).with_context(|| format!("{} nicht beschreibbar", path.display()))?,
        );
        self.write_to(&mut w)?;
        w.flush()?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("{} nicht lesbar", path.display()))?;
        match Self::read_from(&mut BufReader::new(file)) {
            Ok(index) => Ok(index),
            Err(e) => bail!("{}: {e:#}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matching::compare;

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

    #[test]
    fn save_and_load_roundtrip() {
        let mut rng = Rng(11);
        let hashes: Vec<_> = (0..300).map(|_| rng.hash()).collect();
        let index = index_of(&[
            ("ä.mp4", hashes[..100].to_vec()),
            ("b.mp4", hashes[100..].to_vec()),
        ]);

        let mut bytes = Vec::new();
        index.write_to(&mut bytes).unwrap();
        let loaded = Index::read_from(&mut &bytes[..]).unwrap();
        assert_eq!(loaded.len(), 300);
        assert_eq!(loaded.video_count(), 2);
        let query = rng.flipped(&hashes[150], 12);
        assert_eq!(loaded.search(&query, 31), index.search(&query, 31));
        let hit = loaded.search(&query, 31)[0];
        assert_eq!(loaded.video_of(hit.id), "b.mp4");
        assert_eq!(loaded.frame(hit.id).hash, hashes[150]);

        // Beschädigte Dateien liefern Fehler statt Absturz.
        assert!(Index::read_from(&mut &bytes[..bytes.len() - 1]).is_err());
        assert!(Index::read_from(&mut &bytes[..20]).is_err());
        assert!(Index::read_from(&mut &b"kein Index"[..]).is_err());
        let mut bad_owner = bytes.clone();
        let first_record = bytes.len() - 300 * 57;
        bad_owner[first_record..first_record + 4].copy_from_slice(&9u32.to_le_bytes());
        assert!(Index::read_from(&mut &bad_owner[..]).is_err());
    }

    /// Messung mit 1 Mio. Hashes: `cargo test --release -- --ignored --nocapture bench`
    #[test]
    #[ignore]
    fn bench_one_million() {
        use std::time::Instant;
        let mut rng = Rng(42);
        let hashes: Vec<_> = (0..1_000_000).map(|_| rng.hash()).collect();
        let started = Instant::now();
        let index = index_of(&[("bench", hashes.clone())]);
        println!("Aufbau: {:?}", started.elapsed());

        let queries: Vec<_> = (0..1000)
            .map(|i| rng.flipped(&hashes[i * 997], 20))
            .collect();
        let started = Instant::now();
        let hits: usize = queries.iter().map(|q| index.search(q, 31).len()).sum();
        let indexed = started.elapsed();
        println!("1000 Anfragen (Index): {indexed:?}, Treffer {hits}");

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
        assert!(hits >= 1000);
    }
}
