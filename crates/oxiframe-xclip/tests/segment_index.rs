//! Stufe C: Segmentvektoren (dim 512) im `OXIEMB01`-Index. Reine Rechentests mit synthetischen Vektoren, ohne Modell:
//! sie prüfen, dass Schreiber und Leser keine feste Länge 768 annehmen, die Größenrechnung stimmt und
//! `query_video_aligned` bei Segmentabstand H den Versatz findet.

use oxiframe::align::AlignConfig;
use oxiframe::embed::FrameEmbedding;
use oxiframe::embindex::{Dtype, EmbIndex, EmbIndexWriter};
use oxiframe_xclip::quant::l2_normalise;
use oxiframe_xclip::segment::{index_bytes_per_second, index_file_size, segment_starts};

const DIM: usize = 512;

/// Deterministischer Pseudovektor je Zahl (gleiche Zahl, gleicher Vektor; verschiedene Zahlen nahezu orthogonal).
fn vec_of(seed: u64) -> Vec<f32> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut v: Vec<f32> = (0..DIM)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ((x >> 11) as f64 / (1u64 << 53) as f64 - 0.5) as f32
        })
        .collect();
    l2_normalise(&mut v);
    v
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("oxiframe-xclip-seg-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

#[test]
fn index_accepts_dim_512_and_has_expected_size() {
    let (len, hop, dur) = (4.0, 2.0, 20.0);
    let starts = segment_starts(0.0, len, hop, dur - 0.04);
    let frames: Vec<FrameEmbedding> = starts
        .iter()
        .map(|&s| FrameEmbedding {
            seconds: s,
            vector: vec_of(s as u64 + 1),
        })
        .collect();
    let path = tmp("size.oxiemb");
    let id = [7u8; 16];
    let mut w = EmbIndexWriter::create(&path, DIM, Dtype::I8, id).unwrap();
    w.add_video("a.mp4", hop, &frames).unwrap();
    w.finish().unwrap();
    let size = std::fs::metadata(&path).unwrap().len() as usize;
    assert_eq!(size, index_file_size(DIM, 1, starts.len(), &["a.mp4"]));
    let idx = EmbIndex::load(&path).unwrap();
    idx.verify().unwrap();
    assert_eq!((idx.dim(), idx.dtype(), idx.len()), (DIM, Dtype::I8, 9));
    idx.check_model(id).unwrap();
    assert!(idx.check_model([8u8; 16]).is_err());
    // 264 Byte je Sekunde bei 2 s Abstand (Plan), ohne Kopf und Videoliste.
    assert!((index_bytes_per_second(DIM, 1, hop) - 264.0).abs() < 1e-9);
    // Falsche Länge (768) wird abgelehnt.
    let bad = [FrameEmbedding {
        seconds: 0.0,
        vector: vec![0.1; 768],
    }];
    let mut w = EmbIndexWriter::create(&tmp("bad.oxiemb"), DIM, Dtype::I8, id).unwrap();
    assert!(w.add_video("b.mp4", 1.0, &bad).is_err());
}

#[test]
fn aligned_query_finds_offset_at_hop_spacing() {
    // Ziel: 10 Segmente im Abstand 2 s, jedes mit eigenem Vektor; Anfrage: Segmente 3 bis 6 (ab 6 s), Zeit ab 0.
    let hop = 2.0;
    let target: Vec<FrameEmbedding> = (0u32..10)
        .map(|k| FrameEmbedding {
            seconds: f64::from(k) * hop,
            vector: vec_of(100 + u64::from(k)),
        })
        .collect();
    let other: Vec<FrameEmbedding> = (0u32..10)
        .map(|k| FrameEmbedding {
            seconds: f64::from(k) * hop,
            vector: vec_of(900 + u64::from(k)),
        })
        .collect();
    let path = tmp("align.oxiemb");
    let id = [3u8; 16];
    let mut w = EmbIndexWriter::create(&path, DIM, Dtype::I8, id).unwrap();
    w.add_video("target.mp4", hop, &target).unwrap();
    w.add_video("other.mp4", hop, &other).unwrap();
    w.finish().unwrap();
    let idx = EmbIndex::load(&path).unwrap();
    let query: Vec<FrameEmbedding> = (3u32..7)
        .map(|k| FrameEmbedding {
            seconds: f64::from(k - 3) * hop,
            vector: vec_of(100 + u64::from(k)),
        })
        .collect();
    let cfg = AlignConfig {
        offset_tolerance: hop,
        max_gap: 5.0,
        min_matches: 2,
    };
    let res = idx.query_video_aligned(&query, 0.9, 0.05, cfg).unwrap();
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].video.video, "target.mp4");
    let s = &res[0].segments[0];
    assert!((s.offset - 6.0).abs() < 1e-9, "Versatz {}", s.offset);
    assert_eq!(s.matches, 4);
    // Fremde Vektoren: kein Treffer bei dieser Schwelle.
    let foreign: Vec<FrameEmbedding> = (0u32..4)
        .map(|k| FrameEmbedding {
            seconds: f64::from(k) * hop,
            vector: vec_of(5000 + u64::from(k)),
        })
        .collect();
    assert!(
        idx.query_video_aligned(&foreign, 0.9, 0.05, cfg)
            .unwrap()
            .is_empty()
    );
}
