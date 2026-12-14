//! Embedding-Index (SigLIP) gegen lokale Testvideos in `testdata/`.
//!
//! Läuft nur, wenn `OXIFRAME_SIGLIP_DIR` auf einen Ordner mit `model.safetensors`
//! zeigt und `ffmpeg`/`ffprobe` installiert sind. Fehlende Videos werden übersprungen.

use std::path::{Path, PathBuf};

use oxiframe::embed::{Embedder, FrameEmbedding, embed_video};
use oxiframe::embindex::{Dtype, EmbIndex, EmbIndexWriter};

const STEP: f64 = 1.0;
const THRESHOLD: f32 = 0.90;
const MIN_SHARE: f64 = 0.1;

fn embed(embedder: &Embedder, name: &str) -> Option<Vec<FrameEmbedding>> {
    let path = Path::new("testdata").join(name);
    if !path.exists() {
        eprintln!("{name} fehlt, übersprungen");
        return None;
    }
    Some(embed_video(embedder, &path, STEP).unwrap())
}

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn index_finds_edited_copies() {
    let Ok(dir) = std::env::var("OXIFRAME_SIGLIP_DIR") else {
        return;
    };
    let embedder = Embedder::load(Path::new(&dir)).unwrap();
    let (Some(orig), Some(other)) = (embed(&embedder, "orig.mp4"), embed(&embedder, "other.mp4"))
    else {
        return;
    };

    for dtype in [Dtype::I8, Dtype::F32] {
        let file = TempFile(std::env::temp_dir().join(format!(
            "oxiframe-embed-index-{}-{dtype:?}.emb",
            std::process::id()
        )));
        let mut writer =
            EmbIndexWriter::create(&file.0, orig[0].vector.len(), dtype, embedder.model_id())
                .unwrap();
        writer.add_video("orig.mp4", STEP, &orig).unwrap();
        writer.add_video("other.mp4", STEP, &other).unwrap();
        writer.finish().unwrap();
        let index = EmbIndex::load(&file.0).unwrap();
        index.verify().unwrap();
        index.check_model(embedder.model_id()).unwrap();

        for name in ["reenc.mkv", "crop.mp4", "flip.mp4"] {
            let Some(query) = embed(&embedder, name) else {
                continue;
            };
            let found = index.query_video(&query, THRESHOLD, MIN_SHARE).unwrap();
            eprintln!("{dtype:?} {name}: {found:?}");
            assert_eq!(found[0].video, "orig.mp4", "{dtype:?} {name}");
            assert!(
                found[0].query_in_target >= 0.9,
                "{dtype:?} {name}: {}",
                found[0].query_in_target
            );
            assert!(
                found.iter().all(|m| m.video != "other.mp4"),
                "{dtype:?} {name}: other.mp4 über min_share"
            );
        }
    }
}
