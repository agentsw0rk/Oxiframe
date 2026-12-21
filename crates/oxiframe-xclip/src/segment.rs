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

/// Toleranz in Sekunden, mit der ein Segment noch als vorhanden gilt, wenn sein Ende knapp hinter dem letzten Frame liegt
/// (Frames sind Zeitpunkte, das letzte Bild liegt eine Bilddauer vor dem Dateiende).
pub const END_TOLERANCE: f64 = 0.05;

/// Anfänge der Segmente `first + k * hop` (k = 0, 1, ...), deren Ende `start + length` höchstens `last_time + END_TOLERANCE` ist.
/// `last_time` ist die Zeit des letzten Frames. Leer bei `hop <= 0` oder ungültigen Werten.
pub fn segment_starts(first: f64, length: f64, hop: f64, last_time: f64) -> Vec<f64> {
    if !(hop > 0.0 && length > 0.0 && first.is_finite() && last_time.is_finite()) {
        return Vec::new();
    }
    (0..)
        .map(|k| first + f64::from(k) * hop)
        .take_while(|s| s + length <= last_time + END_TOLERANCE)
        .collect()
}

/// Größe eines Eintrags im `OXIEMB01`-Index je Vektor in Byte: Vektor (`dim * elem_size`) plus 16 Byte Metadaten
/// (Sekunden f64, Video u32, Skala f32).
pub fn index_bytes_per_vector(dim: usize, elem_size: usize) -> usize {
    dim * elem_size + 16
}

/// Indexbytes je Sekunde Film bei einem Segmentabstand `hop` (nur die Vektoren samt Metadaten, ohne Kopf und Videoliste).
pub fn index_bytes_per_second(dim: usize, elem_size: usize, hop: f64) -> f64 {
    index_bytes_per_vector(dim, elem_size) as f64 / hop
}

/// Gesamtgröße der Indexdatei: Kopf 64 Byte, `n` Vektoren samt Metadaten, je Video 16 Byte plus Name.
pub fn index_file_size(dim: usize, elem_size: usize, n: usize, names: &[&str]) -> usize {
    64 + n * index_bytes_per_vector(dim, elem_size)
        + names.iter().map(|s| 16 + s.len()).sum::<usize>()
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

    #[test]
    fn segment_starts_follow_hop_and_end() {
        // 20 s bei 25 Bildern/s: letzter Frame bei 19,96 s.
        let s = segment_starts(0.0, 4.0, 2.0, 19.96);
        assert_eq!(s, vec![0.0, 2.0, 4.0, 6.0, 8.0, 10.0, 12.0, 14.0, 16.0]);
        assert_eq!(segment_starts(0.0, 8.0, 8.0, 19.96), vec![0.0, 8.0]);
        assert_eq!(
            segment_starts(5.0, 2.0, 1.0, 12.0),
            vec![5.0, 6.0, 7.0, 8.0, 9.0, 10.0]
        );
        assert_eq!(segment_starts(0.0, 4.0, 4.0, 4.0), vec![0.0]);
        assert!(segment_starts(0.0, 4.0, 0.0, 20.0).is_empty());
        assert!(segment_starts(0.0, 4.0, 2.0, 3.0).is_empty());
    }

    #[test]
    fn index_size_calculation() {
        // int8, dim 512: 528 Byte je Vektor, 264 Byte je Sekunde bei 2 s Abstand.
        assert_eq!(index_bytes_per_vector(512, 1), 528);
        assert!((index_bytes_per_second(512, 1, 2.0) - 264.0).abs() < 1e-12);
        assert!((index_bytes_per_second(768, 1, 1.0) - 784.0).abs() < 1e-12);
        assert_eq!(
            index_file_size(512, 1, 10, &["ab", "c"]),
            64 + 5280 + 18 + 17
        );
    }
}
