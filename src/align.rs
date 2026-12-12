//! Zeitliches Alignment: wo und mit welchem Zeitversatz hängen zwei Videos zusammen?
//!
//! Grundlage ist die Ähnlichkeitsmatrix (Anfrage-Frames x Ziel-Frames), in der ein echter
//! gemeinsamer Abschnitt als Diagonale mit Steigung 1 erscheint. Statt die Matrix aufzubauen,
//! werden nur die Treffer-Paare `(Anfrage-Zeit, Ziel-Zeit)` betrachtet:
//!
//! 1. Jedes Paar stimmt für einen Zeitversatz `Ziel - Anfrage`. Das Fenster der Breite
//!    `offset_tolerance` mit den meisten Paaren ist eine Alignment-Hypothese.
//! 2. Die Paare der Hypothese werden nach Anfragezeit sortiert und an Lücken größer als
//!    `max_gap` getrennt. Jeder Teil ist ein [`Segment`].
//! 3. Hypothesen mit weniger als `min_matches` Frames fallen weg. Ein Anfrage-Frame gehört
//!    höchstens zu einem Segment (das mit den meisten Treffern gewinnt).
//!
//! Die Zeiten sind echte Sekunden (Frame-Nummer / Bildrate), nicht Frame-Indizes. Dadurch
//! stören unterschiedliche Bildraten und Abtastphasen nicht. Geschwindigkeitsänderungen
//! (Steigung ungleich 1) erkennt das Verfahren nicht.

use anyhow::{Result, ensure};

use crate::hash::FrameHash;
use crate::matching::MatchConfig;

/// Obergrenze für Treffer-Paare je Video. Standbilder erzeugen quadratisch viele Paare.
pub const MAX_PAIRS: usize = 50_000_000;
/// Höchstzahl der Hypothesen je Video.
const MAX_HYPOTHESES: usize = 100;

#[derive(Debug, Clone, Copy)]
pub struct AlignConfig {
    /// Streuung des Zeitversatzes innerhalb eines Segments in Sekunden. Sollte mindestens so
    /// groß sein wie der Abstand zweier gehashter Frames.
    pub offset_tolerance: f64,
    /// Größte Lücke (Sekunden ohne Treffer in der Anfrage), die ein Segment überbrückt.
    pub max_gap: f64,
    /// Mindestzahl verschiedener Anfrage-Frames je Segment.
    pub min_matches: usize,
}

impl Default for AlignConfig {
    fn default() -> Self {
        Self {
            offset_tolerance: 2.0,
            max_gap: 3.0,
            min_matches: 3,
        }
    }
}

/// Ein zusammenhängender gemeinsamer Abschnitt.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    /// Zeit des ersten und letzten Treffer-Frames in der Anfrage (Sekunden).
    pub query_start: f64,
    pub query_end: f64,
    /// Zeit des ersten und letzten Treffer-Frames im Ziel.
    pub target_start: f64,
    pub target_end: f64,
    /// Typischer Zeitversatz `Ziel - Anfrage` (Median).
    pub offset: f64,
    /// Zahl der verschiedenen Anfrage-Frames mit Treffer.
    pub matches: usize,
    /// Anteil der Anfrage-Frames zwischen `query_start` und `query_end`, die einen Treffer haben.
    /// Lücken (eingefügte, entfernte oder veränderte Stellen) senken die Dichte.
    pub density: f64,
}

/// Alignment zweier Frame-Listen. Bildet alle Paare mit Distanz höchstens `matching.max_distance`
/// (Brute Force, O(n*m)) und ruft [`align_pairs`] auf. Frames unter `matching.min_quality` zählen nicht.
pub fn align(
    query: &[FrameHash],
    target: &[FrameHash],
    matching: MatchConfig,
    config: AlignConfig,
) -> Result<Vec<Segment>> {
    let usable = |f: &&FrameHash| f.quality >= matching.min_quality;
    let query: Vec<_> = query.iter().filter(usable).collect();
    let target: Vec<_> = target.iter().filter(usable).collect();
    let mut pairs = Vec::new();
    for q in &query {
        for t in &target {
            if q.hash.distance(&t.hash) <= matching.max_distance {
                pairs.push((q.seconds, t.seconds));
                ensure!(pairs.len() <= MAX_PAIRS, too_many());
            }
        }
    }
    let times: Vec<f64> = query.iter().map(|f| f.seconds).collect();
    align_pairs(&pairs, &times, config)
}

fn too_many() -> String {
    format!(
        "mehr als {MAX_PAIRS} Treffer-Paare (viele gleiche Frames, z. B. Standbilder); \
         --merge-distance fasst sie zusammen"
    )
}

struct Candidate {
    segment: Segment,
    /// Anfragezeiten der Treffer-Frames (als Bits, für exakten Vergleich).
    frames: Vec<u64>,
}

/// Kern des Alignments auf Treffer-Paaren.
///
/// `pairs`: `(Anfrage-Zeit, Ziel-Zeit)` je ähnlichem Frame-Paar. `query_times`: Zeiten aller
/// verwertbaren Anfrage-Frames (für die Dichte). Ergebnis nach Anfragezeit sortiert.
pub fn align_pairs(
    pairs: &[(f64, f64)],
    query_times: &[f64],
    config: AlignConfig,
) -> Result<Vec<Segment>> {
    ensure!(pairs.len() <= MAX_PAIRS, too_many());
    ensure!(
        config.min_matches >= 1,
        "min_matches muss mindestens 1 sein"
    );

    let mut sorted_times = query_times.to_vec();
    sorted_times.sort_by(f64::total_cmp);

    // (Anfrage, Ziel, Versatz), nach Versatz sortiert.
    let mut p: Vec<(f64, f64, f64)> = pairs.iter().map(|&(q, t)| (q, t, t - q)).collect();
    p.sort_by(|a, b| a.2.total_cmp(&b.2));
    let mut used = vec![false; p.len()];

    let mut candidates = Vec::new();
    for _ in 0..MAX_HYPOTHESES {
        let live: Vec<usize> = (0..p.len()).filter(|&i| !used[i]).collect();
        if live.len() < config.min_matches {
            break;
        }
        // Fenster der Breite `offset_tolerance` mit den meisten Paaren.
        let (mut best, mut lo) = ((0, 0), 0);
        for hi in 0..live.len() {
            while p[live[hi]].2 - p[live[lo]].2 > config.offset_tolerance {
                lo += 1;
            }
            if hi - lo > best.1 - best.0 {
                best = (lo, hi);
            }
        }
        if best.1 - best.0 + 1 < config.min_matches {
            break;
        }
        let mut cluster: Vec<(f64, f64, f64)> =
            live[best.0..=best.1].iter().map(|&i| p[i]).collect();
        for &i in &live[best.0..=best.1] {
            used[i] = true;
        }
        cluster.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        split_at_gaps(&cluster, &sorted_times, config, &mut candidates);
    }

    // Ein Anfrage-Frame gehört höchstens zu einem Segment: Segmente mit den meisten Treffern zuerst.
    candidates.sort_by(|a, b| {
        b.segment
            .matches
            .cmp(&a.segment.matches)
            .then(a.segment.query_start.total_cmp(&b.segment.query_start))
    });
    let mut claimed = std::collections::HashSet::new();
    let mut kept = Vec::new();
    for c in candidates {
        let unclaimed = c.frames.iter().filter(|f| !claimed.contains(*f)).count();
        if unclaimed >= config.min_matches && unclaimed * 2 > c.frames.len() {
            claimed.extend(c.frames.iter().copied());
            kept.push(c.segment);
        }
    }
    kept.sort_by(|a, b| a.query_start.total_cmp(&b.query_start));
    Ok(kept)
}

/// Teilt die nach Anfragezeit sortierten Paare einer Hypothese an Lücken und macht Segmente daraus.
fn split_at_gaps(
    cluster: &[(f64, f64, f64)],
    sorted_times: &[f64],
    config: AlignConfig,
    out: &mut Vec<Candidate>,
) {
    let mut start = 0;
    for end in 1..=cluster.len() {
        if end < cluster.len() && cluster[end].0 - cluster[end - 1].0 <= config.max_gap {
            continue;
        }
        let part = &cluster[start..end];
        start = end;

        let mut frames: Vec<u64> = part.iter().map(|p| p.0.to_bits()).collect();
        frames.dedup(); // nach Anfragezeit sortiert, gleiche Frames stehen nebeneinander
        if frames.len() < config.min_matches {
            continue;
        }
        let mut offsets: Vec<f64> = part.iter().map(|p| p.2).collect();
        offsets.sort_by(f64::total_cmp);
        let (query_start, query_end) = (part[0].0, part[part.len() - 1].0);
        let offset = offsets[offsets.len() / 2];
        // Zielbereich: je Anfrage-Frame das Paar, dessen Versatz dem typischen am nächsten liegt.
        // Sonst würden gleiche Frames (Standbilder) im Ziel den Bereich über das Segment hinaus dehnen.
        let (mut target_start, mut target_end) = (f64::INFINITY, f64::NEG_INFINITY);
        for group in part.chunk_by(|a, b| a.0 == b.0) {
            let nearest = group
                .iter()
                .min_by(|a, b| (a.2 - offset).abs().total_cmp(&(b.2 - offset).abs()))
                .expect("Gruppe ist nicht leer");
            target_start = target_start.min(nearest.1);
            target_end = target_end.max(nearest.1);
        }
        let in_range = sorted_times.partition_point(|&t| t <= query_end)
            - sorted_times.partition_point(|&t| t < query_start);
        out.push(Candidate {
            segment: Segment {
                query_start,
                query_end,
                target_start,
                target_end,
                offset,
                matches: frames.len(),
                density: frames.len() as f64 / in_range.max(frames.len()) as f64,
            },
            frames,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::PdqHash;

    /// Paare für Frames 0..n mit Zeitversatz `offset`, ohne die Frames in `skip`.
    fn diagonal(n: usize, offset: f64, skip: &[usize]) -> Vec<(f64, f64)> {
        (0..n)
            .filter(|i| !skip.contains(i))
            .map(|i| (i as f64, i as f64 + offset))
            .collect()
    }

    fn times(n: usize) -> Vec<f64> {
        (0..n).map(|i| i as f64).collect()
    }

    fn cfg() -> AlignConfig {
        AlignConfig::default()
    }

    #[test]
    fn identical_videos_give_one_full_segment() {
        let s = align_pairs(&diagonal(20, 0.0, &[]), &times(20), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].query_start, s[0].query_end), (0.0, 19.0));
        assert_eq!(s[0].offset, 0.0);
        assert_eq!(s[0].matches, 20);
        assert_eq!(s[0].density, 1.0);
    }

    #[test]
    fn clip_gets_offset_and_range() {
        // Anfrage 20 s lang, nur Sekunden 5..13 kommen im Ziel bei 40..48 vor.
        let pairs: Vec<_> = (5..13).map(|i| (i as f64, i as f64 + 35.0)).collect();
        let s = align_pairs(&pairs, &times(20), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].query_start, s[0].query_end), (5.0, 12.0));
        assert_eq!((s[0].target_start, s[0].target_end), (40.0, 47.0));
        assert_eq!(s[0].offset, 35.0);
        assert_eq!(s[0].matches, 8);
        assert_eq!(s[0].density, 1.0);
    }

    #[test]
    fn small_gap_is_bridged_and_lowers_density() {
        // Sekunden 8 und 9 fehlen (veränderte Stelle), Lücke 3 s <= max_gap.
        let s = align_pairs(&diagonal(20, 0.0, &[8, 9]), &times(20), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].matches, 18);
        assert!((s[0].density - 18.0 / 20.0).abs() < 1e-9);
    }

    #[test]
    fn large_gap_splits_segments() {
        let s = align_pairs(&diagonal(20, 0.0, &[8, 9, 10, 11]), &times(20), cfg()).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].query_start, s[0].query_end), (0.0, 7.0));
        assert_eq!((s[1].query_start, s[1].query_end), (12.0, 19.0));
    }

    #[test]
    fn two_different_offsets_in_one_query() {
        // Erste Hälfte stammt aus Ziel-Sekunde 100, zweite aus Sekunde 300 (z. B. Kompilation).
        let mut pairs: Vec<_> = (0..10).map(|i| (i as f64, 100.0 + i as f64)).collect();
        pairs.extend((10..20).map(|i| (i as f64, 290.0 + i as f64)));
        let s = align_pairs(&pairs, &times(20), cfg()).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].offset, s[1].offset), (100.0, 290.0));
    }

    #[test]
    fn sampling_jitter_stays_one_segment() {
        // Ziel wird versetzt abgetastet: Versatz schwankt zwischen 0,3 und 0,9 s.
        let pairs: Vec<_> = (0..20)
            .map(|i| (i as f64, i as f64 + 0.3 + 0.6 * ((i % 3) as f64 / 2.0)))
            .collect();
        let s = align_pairs(&pairs, &times(20), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].matches, 20);
    }

    #[test]
    fn static_scene_does_not_create_phantom_segments() {
        // 10 gleiche Frames gegen 10 gleiche Frames: alle 100 Paare passen.
        let pairs: Vec<_> = (0..10)
            .flat_map(|q| (0..10).map(move |t| (q as f64, t as f64)))
            .collect();
        let s = align_pairs(&pairs, &times(10), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].matches, 10);
    }

    #[test]
    fn target_range_ignores_identical_frames_before_the_segment() {
        // Im Ziel steht vor dem eigentlichen Abschnitt (Versatz 15) ein Standbild, das dem
        // ersten Anfrage-Frame ebenfalls gleicht (Versatz 13 und 14).
        let mut pairs = vec![(0.0, 13.0), (0.0, 14.0)];
        pairs.extend((0..10).map(|i| (i as f64, 15.0 + i as f64)));
        let s = align_pairs(&pairs, &times(10), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].offset, 15.0);
        assert_eq!((s[0].target_start, s[0].target_end), (15.0, 24.0));
        assert_eq!(s[0].matches, 10);
    }

    #[test]
    fn too_few_matches_give_nothing() {
        assert!(
            align_pairs(&diagonal(2, 0.0, &[]), &times(20), cfg())
                .unwrap()
                .is_empty()
        );
        assert!(align_pairs(&[], &times(5), cfg()).unwrap().is_empty());
        // Zufällig verstreute Paare ohne gemeinsamen Versatz.
        let scattered = [(0.0, 50.0), (3.0, 7.0), (9.0, 200.0), (14.0, 31.0)];
        assert!(
            align_pairs(&scattered, &times(20), cfg())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rejects_bad_config() {
        let bad = AlignConfig {
            min_matches: 0,
            ..cfg()
        };
        assert!(align_pairs(&[], &[], bad).is_err());
    }

    fn frame(byte: u8, seconds: f64) -> FrameHash {
        FrameHash {
            frame: 0,
            seconds,
            quality: 100,
            hash: PdqHash([byte; 32]),
            run: 1,
        }
    }

    #[test]
    fn align_from_frames() {
        // Ziel: 12 verschiedene Frames bei 0..11 s. Anfrage: Frames 4..9, bei 0..5 s.
        let target: Vec<_> = (0..12)
            .map(|i| frame(1 << (i % 8) | (i as u8) << 4, i as f64))
            .collect();
        let query: Vec<_> = (4..10)
            .map(|i| frame(1 << (i % 8) | (i as u8) << 4, (i - 4) as f64))
            .collect();
        // Die Hashes sind byteweise konstant; verschiedene Bytes liegen weit genug auseinander.
        let m = MatchConfig {
            max_distance: 0,
            ..MatchConfig::default()
        };
        let s = align(&query, &target, m, cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].offset, 4.0);
        assert_eq!((s[0].query_start, s[0].query_end), (0.0, 5.0));
        assert_eq!((s[0].target_start, s[0].target_end), (4.0, 9.0));
    }
}
