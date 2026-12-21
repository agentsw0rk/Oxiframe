//! Auswahl der 8 Frames eines Segments aus einer Liste von Bildzeiten.

/// Indizes von `n` gleichmäßig über das Segment `[start, start + length)` verteilten Frames: Zielzeit
/// `start + i * length / n`, gewählt wird der Frame mit der nächsten Zeit (bei Gleichstand der frühere).
/// `times` muss aufsteigend sein. Leer, wenn `times` leer ist oder das Segment hinter dem letzten Frame beginnt.
pub fn pick_frames(times: &[f64], start: f64, length: f64, n: usize) -> Vec<usize> {
    let Some(&last) = times.last() else {
        return Vec::new();
    };
    if start > last || n == 0 {
        return Vec::new();
    }
    (0..n)
        .map(|i| {
            let target = start + i as f64 * length / n as f64;
            let after = times.partition_point(|&t| t < target);
            if after == 0 {
                0
            } else if after == times.len() {
                times.len() - 1
            } else if target - times[after - 1] <= times[after] - target {
                after - 1
            } else {
                after
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_nearest_frames() {
        let times: Vec<f64> = (0..100).map(|i| f64::from(i) * 0.04).collect(); // 25 fps
        let idx = pick_frames(&times, 0.0, 4.0, 8);
        assert_eq!(idx, vec![0, 12, 25, 37, 50, 62, 75, 87]);
        let idx = pick_frames(&times, 2.0, 2.0, 4);
        assert_eq!(idx, vec![50, 62, 75, 87]);
        assert!(pick_frames(&times, 5.0, 4.0, 8).is_empty());
        assert!(pick_frames(&[], 0.0, 4.0, 8).is_empty());
    }
}
