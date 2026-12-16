//! Vergleich von Bild-Embeddings (Kosinus-Ähnlichkeit) ohne Modell. Das Embedden selbst
//! (SigLIP, candle) liegt in `oxiframe::embed`, der Index auf der Platte in `oxiframe::embindex`.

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
///
/// Jede Ähnlichkeit wird nur einmal gerechnet und für beide Richtungen genutzt (das Skalarprodukt
/// ist in f32 symmetrisch, das Ergebnis also dasselbe wie mit zwei getrennten Durchläufen).
pub fn compare_embeddings(
    query: &[FrameEmbedding],
    target: &[FrameEmbedding],
    threshold: f32,
) -> Option<EmbeddingComparison> {
    if query.is_empty() || target.is_empty() {
        return None;
    }
    Some(compare_scored(
        query.len(),
        target.len(),
        threshold,
        |i, j| similarity(&query[i].vector, &target[j].vector),
        |i| query[i].seconds,
        |j| target[j].seconds,
    ))
}

/// Embeddings als int8 (wie im Embedding-Index `OXIEMB01`): Vektor `i` ist
/// `vectors[i * dim..(i + 1) * dim]` mal `scales[i]`.
#[derive(Debug, Clone, Copy)]
pub struct I8Embeddings<'a> {
    pub dim: usize,
    pub seconds: &'a [f64],
    /// int8-Werte als Bytes (Zweierkomplement), `seconds.len() * dim` Stück.
    pub vectors: &'a [u8],
    pub scales: &'a [f32],
}

impl I8Embeddings<'_> {
    fn len(&self) -> usize {
        self.seconds.len()
    }

    fn row(&self, i: usize) -> &[u8] {
        &self.vectors[i * self.dim..(i + 1) * self.dim]
    }

    fn valid(&self) -> bool {
        self.scales.len() == self.len()
            && Some(self.vectors.len()) == self.len().checked_mul(self.dim)
    }
}

/// Wie [`compare_embeddings`] auf int8-Vektoren. Ähnlichkeit wie im Embedding-Index:
/// `dot_i8(q, t) * (Skala_q * Skala_t)`. `None`, wenn eine Seite leer ist oder Längen nicht passen.
pub fn compare_embeddings_i8(
    query: &I8Embeddings,
    target: &I8Embeddings,
    threshold: f32,
) -> Option<EmbeddingComparison> {
    if query.len() == 0 || target.len() == 0 || !query.valid() || !target.valid() {
        return None;
    }
    if query.dim != target.dim {
        return None;
    }
    let q: Vec<i8> = query.vectors.iter().map(|&b| b as i8).collect();
    let dim = query.dim;
    Some(compare_scored(
        query.len(),
        target.len(),
        threshold,
        |i, j| {
            let dot = dot_i8(&q[i * dim..(i + 1) * dim], target.row(j));
            dot as f32 * (query.scales[i] * target.scales[j])
        },
        |i| query.seconds[i],
        |j| target.seconds[j],
    ))
}

/// Gemeinsamer Kern: je Anfrage- und je Ziel-Frame der beste Partner (bei Gleichstand der erste),
/// Treffer ab `threshold`.
fn compare_scored(
    nq: usize,
    nt: usize,
    threshold: f32,
    score: impl Fn(usize, usize) -> f32,
    query_seconds: impl Fn(usize) -> f64,
    target_seconds: impl Fn(usize) -> f64,
) -> EmbeddingComparison {
    // Nur der beste Treffer je Frame zählt: ein Frame, der vielen Zielframes
    // ähnelt (selbstähnliches Material), erzeugt so ein Paar statt Dutzender.
    let mut q_best = vec![(0usize, f32::NEG_INFINITY); nq];
    let mut t_best = vec![(0usize, f32::NEG_INFINITY); nt];
    for (i, qb) in q_best.iter_mut().enumerate() {
        for (j, tb) in t_best.iter_mut().enumerate() {
            let s = score(i, j);
            if s > qb.1 {
                *qb = (j, s);
            }
            if s > tb.1 {
                *tb = (i, s);
            }
        }
    }
    let pairs = q_best
        .iter()
        .enumerate()
        .filter(|(_, b)| b.1 >= threshold)
        .map(|(i, b)| (query_seconds(i), target_seconds(b.0)))
        .collect();
    let share = |best: &[(usize, f32)]| {
        best.iter().filter(|b| b.1 >= threshold).count() as f64 / best.len() as f64
    };
    EmbeddingComparison {
        query_in_target: share(&q_best),
        target_in_query: share(&t_best),
        pairs,
    }
}

/// Quantisiert einen Vektor auf int8: `(q, Skala)` mit `Skala = max|x| / 127`.
pub fn quantize(v: &[f32]) -> (Vec<i8>, f32) {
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
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        dot_i8_simd128(a, b)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        dot_i8_scalar(a, b)
    }
}

/// WASM-SIMD-Fassung von [`dot_i8`]: je 16 Werte zwei Produkte zu i16 (passt: höchstens 128²)
/// und paarweise Summen zu i32. Ganzzahlig, also genau dasselbe Ergebnis; im WASM-Modul etwa
/// ein Zehntel der Befehle (LLVM vektorisiert die skalare Schleife dort nicht).
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn dot_i8_simd128(a: &[i8], b: &[u8]) -> i32 {
    use core::arch::wasm32::{
        i16x8_extmul_high_i8x16, i16x8_extmul_low_i8x16, i32x4_add, i32x4_extadd_pairwise_i16x8,
        i32x4_extract_lane, i32x4_splat, v128, v128_load,
    };
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let ((ac, ar), (bc, br)) = (a.as_chunks::<16>(), b.as_chunks::<16>());
    let mut acc = i32x4_splat(0);
    for (x, y) in ac.iter().zip(bc) {
        // SAFETY: `x` und `y` sind je 16 Byte groß; `v128_load` verlangt keine Ausrichtung.
        let (x, y) = unsafe {
            (
                v128_load(x.as_ptr().cast::<v128>()),
                v128_load(y.as_ptr().cast::<v128>()),
            )
        };
        acc = i32x4_add(
            acc,
            i32x4_add(
                i32x4_extadd_pairwise_i16x8(i16x8_extmul_low_i8x16(x, y)),
                i32x4_extadd_pairwise_i16x8(i16x8_extmul_high_i8x16(x, y)),
            ),
        );
    }
    let lanes = i32x4_extract_lane::<0>(acc)
        .wrapping_add(i32x4_extract_lane::<1>(acc))
        .wrapping_add(i32x4_extract_lane::<2>(acc))
        .wrapping_add(i32x4_extract_lane::<3>(acc));
    lanes.wrapping_add(dot_i8_scalar(ar, br))
}

fn dot_i8_scalar(a: &[i8], b: &[u8]) -> i32 {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Die frühere Fassung mit zwei getrennten Durchläufen (je Richtung einer), als Gegenprobe.
    fn two_pass(
        query: &[FrameEmbedding],
        target: &[FrameEmbedding],
        threshold: f32,
    ) -> Option<EmbeddingComparison> {
        if query.is_empty() || target.is_empty() {
            return None;
        }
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
        let share =
            |b: &[Option<usize>]| b.iter().filter(|x| x.is_some()).count() as f64 / b.len() as f64;
        Some(EmbeddingComparison {
            query_in_target: share(&q_best),
            target_in_query: share(&t_best),
            pairs,
        })
    }

    fn random_frames(seed: u64, n: usize, dim: usize) -> Vec<FrameEmbedding> {
        let mut state = seed;
        let mut next = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            // Wenige Stufen, damit Gleichstände vorkommen.
            ((state >> 60) as f32 - 7.5) / 8.0
        };
        (0..n)
            .map(|i| FrameEmbedding {
                seconds: i as f64 * 0.5,
                vector: (0..dim).map(|_| next()).collect(),
            })
            .collect()
    }

    #[test]
    fn single_pass_matches_two_passes() {
        for seed in 0..20 {
            let query = random_frames(seed, 1 + seed as usize % 7, 5);
            let target = random_frames(seed + 100, 1 + seed as usize % 11, 5);
            for threshold in [-1.0, 0.0, 0.3, 0.9, f32::INFINITY] {
                let a = compare_embeddings(&query, &target, threshold).unwrap();
                let b = two_pass(&query, &target, threshold).unwrap();
                assert_eq!(a.pairs, b.pairs);
                assert_eq!(a.query_in_target.to_bits(), b.query_in_target.to_bits());
                assert_eq!(a.target_in_query.to_bits(), b.target_in_query.to_bits());
            }
        }
    }

    #[test]
    fn i8_comparison_finds_same_vectors() {
        let frames = random_frames(3, 6, 40);
        let (mut bytes, mut scales) = (Vec::new(), Vec::new());
        for f in &frames {
            let (q, s) = quantize(&f.vector);
            bytes.extend(q.iter().map(|&x| x as u8));
            scales.push(s);
        }
        let seconds: Vec<f64> = frames.iter().map(|f| f.seconds).collect();
        let set = I8Embeddings {
            dim: 40,
            seconds: &seconds,
            vectors: &bytes,
            scales: &scales,
        };
        // Gegen sich selbst: jeder Frame findet sich (die Vektoren sind nicht normiert, daher
        // eine niedrige Schwelle).
        let r = compare_embeddings_i8(&set, &set, 0.1).unwrap();
        assert_eq!(r.query_in_target, 1.0);
        let bad = I8Embeddings {
            scales: &scales[1..],
            ..set
        };
        assert!(compare_embeddings_i8(&bad, &set, 0.1).is_none());
    }
}
