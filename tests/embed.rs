//! SigLIP-Embeddings gegen lokale Testvideos in `testdata/`.
//!
//! Läuft nur, wenn `OXIFRAME_SIGLIP_DIR` auf einen Ordner mit `model.safetensors`
//! zeigt und `ffmpeg`/`ffprobe` installiert sind. Fehlende Videos werden übersprungen.

use std::path::Path;

use oxiframe::embed::{Embedder, FrameEmbedding, compare_embeddings, embed_video, similarity};

fn embed(embedder: &Embedder, name: &str) -> Option<Vec<FrameEmbedding>> {
    let path = Path::new("testdata").join(name);
    if !path.exists() {
        eprintln!("{name} fehlt, übersprungen");
        return None;
    }
    Some(embed_video(embedder, &path, 5.0).unwrap())
}

#[test]
fn embeddings_survive_edits() {
    let Ok(dir) = std::env::var("OXIFRAME_SIGLIP_DIR") else {
        return;
    };
    let embedder = Embedder::load(Path::new(&dir)).unwrap();
    let Some(orig) = embed(&embedder, "orig.mp4") else {
        return;
    };
    assert!(!orig.is_empty());

    for name in ["reenc.mkv", "crop.mp4", "flip.mp4"] {
        let Some(other) = embed(&embedder, name) else {
            continue;
        };
        for (a, b) in orig.iter().zip(&other) {
            let s = similarity(&a.vector, &b.vector);
            eprintln!("{name} @ {:.0}s: {s:.3}", a.seconds);
            assert!(s >= 0.90, "{name} @ {:.0}s: {s}", a.seconds);
        }
    }

    if let Some(other) = embed(&embedder, "other.mp4") {
        for (a, b) in orig.iter().zip(&other) {
            let s = similarity(&a.vector, &b.vector);
            eprintln!("other.mp4 @ {:.0}s: {s:.3}", a.seconds);
            assert!(s < 0.80, "other.mp4 @ {:.0}s: {s}", a.seconds);
        }
    }

    if let Some(flip) = embed(&embedder, "flip.mp4") {
        let result = compare_embeddings(&orig, &flip, 0.90).unwrap();
        eprintln!("orig vs flip: {result:?}");
        assert!(result.query_in_target >= 0.9, "{}", result.query_in_target);
    }
}
