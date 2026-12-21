//! L2-Norm, Kosinus und int8-Quantisierung wie im Embedding-Index (`Skala = max|x| / 127`, `q = round(x / Skala)`).

/// Kosinus-Ähnlichkeit zweier Vektoren gleicher Länge (0 bei Nullvektor).
pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let (mut dot, mut na, mut nb) = (0f64, 0f64, 0f64);
    for (&x, &y) in a.iter().zip(b) {
        let (x, y) = (f64::from(x), f64::from(y));
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/// Auf Länge 1 normieren (Nullvektor bleibt unverändert).
pub fn l2_normalise(v: &mut [f32]) {
    let n = v
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt();
    if n > 0.0 {
        for x in v {
            *x = (f64::from(*x) / n) as f32;
        }
    }
}

/// int8-Quantisierung eines Vektors: Werte und Skala.
pub fn quantise_i8(v: &[f32]) -> (Vec<i8>, f32) {
    let max = v.iter().fold(0f32, |m, &x| m.max(x.abs()));
    if max == 0.0 {
        return (vec![0; v.len()], 0.0);
    }
    let scale = max / 127.0;
    let q = v
        .iter()
        .map(|&x| (x / scale).round().clamp(-127.0, 127.0) as i8)
        .collect();
    (q, scale)
}

/// Rückrechnung `q * Skala`.
pub fn dequantise_i8(q: &[i8], scale: f32) -> Vec<f32> {
    q.iter().map(|&x| f32::from(x) * scale).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_basics() {
        assert!((cosine(&[1.0, 0.0], &[2.0, 0.0]) - 1.0).abs() < 1e-12);
        assert!(cosine(&[1.0, 0.0], &[0.0, 3.0]).abs() < 1e-12);
        assert!((cosine(&[1.0, 0.0], &[-1.0, 0.0]) + 1.0).abs() < 1e-12);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 1.0]), 0.0);
    }

    #[test]
    fn normalise_gives_unit_length() {
        let mut v = [3.0f32, 4.0];
        l2_normalise(&mut v);
        assert!((v[0] - 0.6).abs() < 1e-6 && (v[1] - 0.8).abs() < 1e-6);
        let mut z = [0.0f32; 3];
        l2_normalise(&mut z);
        assert_eq!(z, [0.0; 3]);
    }

    #[test]
    fn int8_roundtrip_is_close() {
        let v: Vec<f32> = (0..512).map(|i| ((i as f32) * 0.37).sin() * 0.2).collect();
        let (q, s) = quantise_i8(&v);
        assert!(q.iter().any(|&x| x.abs() == 127));
        let back = dequantise_i8(&q, s);
        assert!(cosine(&v, &back) > 0.9999);
        for (a, b) in v.iter().zip(&back) {
            assert!((a - b).abs() <= s * 0.5 + 1e-7);
        }
        assert_eq!(quantise_i8(&[0.0; 4]).0, vec![0; 4]);
    }
}
