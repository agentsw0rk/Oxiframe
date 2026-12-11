//! vPDQ-Matching: Anteil übereinstimmender Frames in beide Richtungen.

use crate::hash::FrameHash;

#[derive(Debug, Clone, Copy)]
pub struct MatchConfig {
    /// Maximale Hamming-Distanz für einen Treffer.
    pub max_distance: u32,
    /// Frames mit geringerer Qualität werden verworfen.
    pub min_quality: u8,
}

impl Default for MatchConfig {
    fn default() -> Self {
        Self {
            max_distance: 31,
            min_quality: 50,
        }
    }
}

/// Anteile in 0.0..=1.0. `None`, wenn eine Seite keine verwertbaren Frames hat.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatchResult {
    pub query_in_target: f64,
    pub target_in_query: f64,
}

pub fn compare(
    query: &[FrameHash],
    target: &[FrameHash],
    config: MatchConfig,
) -> Option<MatchResult> {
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
    fn low_quality_frames_are_ignored() {
        let flat = [frame(0, 10)];
        assert_eq!(compare(&flat, &flat, MatchConfig::default()), None);
    }
}
