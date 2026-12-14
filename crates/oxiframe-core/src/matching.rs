//! vPDQ-Matching: Anteil übereinstimmender Frames in beide Richtungen.

use crate::hash::FrameHash;

#[derive(Debug, Clone, Copy)]
pub struct MatchConfig {
    /// Maximale Hamming-Distanz für einen Treffer.
    pub max_distance: u32,
    /// Frames mit geringerer Qualität werden verworfen.
    pub min_quality: u8,
    /// Aufeinanderfolgende nahezu gleiche Frames (Distanz höchstens so groß) vor dem Vergleich
    /// zusammenfassen. `None`: nicht zusammenfassen.
    pub merge_distance: Option<u32>,
}

impl Default for MatchConfig {
    fn default() -> Self {
        Self {
            max_distance: 31,
            min_quality: 50,
            merge_distance: None,
        }
    }
}

/// Anteile in 0.0..=1.0. `None`, wenn eine Seite keine verwertbaren Frames hat.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatchResult {
    pub query_in_target: f64,
    pub target_in_query: f64,
}

/// Fasst aufeinanderfolgende nahezu gleiche Frames zusammen (Standbilder, Folien, ruhige Szenen).
///
/// Ein Frame gehört zur laufenden Gruppe, wenn seine Hamming-Distanz zum **ersten** Frame der Gruppe
/// höchstens `max_distance` beträgt. Der Vergleich mit dem Gruppenanfang statt mit dem Vorgänger
/// verhindert, dass langsame Überblendungen Kette für Kette zu einer Gruppe verschmelzen.
/// Von jeder Gruppe bleibt der erste Frame; `run` zählt die Frames der Gruppe.
pub fn merge_similar(frames: &[FrameHash], max_distance: u32) -> Vec<FrameHash> {
    let mut merged: Vec<FrameHash> = Vec::new();
    for frame in frames {
        match merged.last_mut() {
            Some(anchor) if anchor.hash.distance(&frame.hash) <= max_distance => {
                anchor.run += frame.run;
            }
            _ => merged.push(frame.clone()),
        }
    }
    merged
}

pub fn compare(
    query: &[FrameHash],
    target: &[FrameHash],
    config: MatchConfig,
) -> Option<MatchResult> {
    let prepare = |frames: &[FrameHash]| -> Vec<FrameHash> {
        match config.merge_distance {
            Some(d) => merge_similar(frames, d),
            None => frames.to_vec(),
        }
    };
    // Erst zusammenfassen, dann filtern: Frames geringer Qualität dürfen die Gruppierung nicht
    // unterbrechen.
    let (query, target) = (prepare(query), prepare(target));
    let usable = |f: &&FrameHash| f.quality >= config.min_quality;
    let query: Vec<_> = query.iter().filter(usable).collect();
    let target: Vec<_> = target.iter().filter(usable).collect();
    if query.is_empty() || target.is_empty() {
        return None;
    }

    // Brute Force, O(n*m). Der Binärindex folgt in Phase 2.
    let share = |from: &[&FrameHash], to: &[&FrameHash]| {
        let hits = from
            .iter()
            .filter(|a| {
                to.iter()
                    .any(|b| a.hash.distance(&b.hash) <= config.max_distance)
            })
            .count();
        hits as f64 / from.len() as f64
    };

    Some(MatchResult {
        query_in_target: share(&query, &target),
        target_in_query: share(&target, &query),
    })
}

/// Wie [`compare`], aber die Treffer kommen aus einem MIH-Index des Ziels im Speicher statt aus
/// dem Vergleich aller Paare. Ergebnis bitgleich zu [`compare`] (die Treffer-Relation ist
/// symmetrisch, beide Anteile folgen aus denselben Paaren). Lohnt bei großen Listen, siehe
/// [`crate::index::for_each_similar`].
pub fn compare_indexed(
    query: &[FrameHash],
    target: &[FrameHash],
    config: MatchConfig,
) -> Option<MatchResult> {
    let prepare = |frames: &[FrameHash]| -> Vec<FrameHash> {
        match config.merge_distance {
            Some(d) => merge_similar(frames, d),
            None => frames.to_vec(),
        }
    };
    let (query, target) = (prepare(query), prepare(target));
    let usable = |f: &&FrameHash| f.quality >= config.min_quality;
    let query: Vec<_> = query.iter().filter(usable).collect();
    let target: Vec<_> = target.iter().filter(usable).collect();
    if query.is_empty() || target.is_empty() {
        return None;
    }
    let (mut query_hit, mut target_hit) = (vec![false; query.len()], vec![false; target.len()]);
    // Der Index kann nur bei zu vielen Frames scheitern (mehr als u32::MAX); dann Brute Force.
    let indexed = crate::index::for_each_similar(&query, &target, config.max_distance, |i, j| {
        query_hit[i] = true;
        target_hit[j] = true;
        Ok(())
    });
    if indexed.is_err() {
        return compare(
            &query.into_iter().cloned().collect::<Vec<_>>(),
            &target.into_iter().cloned().collect::<Vec<_>>(),
            MatchConfig {
                merge_distance: None,
                ..config
            },
        );
    }
    let share = |hits: &[bool]| hits.iter().filter(|&&h| h).count() as f64 / hits.len() as f64;
    Some(MatchResult {
        query_in_target: share(&query_hit),
        target_in_query: share(&target_hit),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::PdqHash;

    fn frame(byte: u8, quality: u8) -> FrameHash {
        FrameHash {
            frame: 0,
            seconds: 0.0,
            quality,
            hash: PdqHash([byte; 32]),
            run: 1,
        }
    }

    #[test]
    fn clip_inside_longer_video() {
        let clip = [frame(0x0f, 100)];
        let long = [frame(0x0f, 100), frame(0xf0, 100)];
        let result = compare(&clip, &long, MatchConfig::default()).unwrap();
        assert_eq!(result.query_in_target, 1.0);
        assert_eq!(result.target_in_query, 0.5);
    }

    #[test]
    fn merges_runs_of_similar_frames() {
        let frames = [
            frame(0x0f, 100),
            frame(0x0f, 100),
            frame(0xf0, 100),
            frame(0xf0, 100),
            frame(0xf0, 100),
        ];
        let merged = merge_similar(&frames, 0);
        assert_eq!(merged.len(), 2);
        assert_eq!((merged[0].run, merged[1].run), (2, 3));
        // Distanz 256 bis 0 gerade noch gruppiert, darunter nicht.
        assert_eq!(merge_similar(&frames, 255).len(), 2);
        assert_eq!(merge_similar(&frames, 256).len(), 1);
    }

    #[test]
    fn merging_compares_against_group_start() {
        let first = |bits: u8| {
            let mut f = frame(0, 100);
            f.hash.0[0] = bits;
            f
        };
        // Je Schritt 4 Bit Abstand (0x00 -> 0x0f -> 0xff), vom ersten Frame aus 8 Bit.
        let frames = [first(0x00), first(0x0f), first(0xff)];
        // Vergleich mit dem Vorgänger würde alle drei verketten; mit dem Gruppenanfang nicht.
        let merged = merge_similar(&frames, 4);
        assert_eq!(merged.len(), 2);
        assert_eq!((merged[0].run, merged[1].run), (2, 1));
        assert_eq!(merge_similar(&frames, 8).len(), 1);
        assert_eq!(merge_similar(&frames, 3).len(), 3);
    }

    #[test]
    fn merging_stops_static_scene_from_dominating() {
        let still = frame(0x0f, 100);
        let query: Vec<_> = (0..9)
            .map(|_| still.clone())
            .chain([frame(0xf0, 100)])
            .collect();
        let target = [still];
        let plain = compare(&query, &target, MatchConfig::default()).unwrap();
        assert_eq!(plain.query_in_target, 0.9);
        let config = MatchConfig {
            merge_distance: Some(0),
            ..MatchConfig::default()
        };
        let merged = compare(&query, &target, config).unwrap();
        assert_eq!(merged.query_in_target, 0.5);
    }

    #[test]
    fn low_quality_frames_are_ignored() {
        let flat = [frame(0, 10)];
        assert_eq!(compare(&flat, &flat, MatchConfig::default()), None);
    }
}
