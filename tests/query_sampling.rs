//! `--query-seconds-per-hash`: Das Anfragevideo wird dichter abgetastet als der Index.
//!
//! Index aus `testdata/orig.mp4` mit 1 s Abstand, Anfrage `testdata/clip.mp4` (8 s, beginnt bei 5 s im Original).
//! Mit 1 s Abstand hat die Anfrage 8 Frames, mit 0,5 s etwa 16; der Versatz +5 s bleibt gefunden.
//! Ohne `ffmpeg` oder ohne die Testvideos überspringt sich der Test.

use std::path::{Path, PathBuf};
use std::process::Command;

fn ready() -> bool {
    let ffmpeg = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let videos = Path::new("testdata/orig.mp4").exists() && Path::new("testdata/clip.mp4").exists();
    if !(ffmpeg && videos) {
        eprintln!("ffmpeg oder testdata/{{orig,clip}}.mp4 fehlt, übersprungen");
    }
    ffmpeg && videos
}

fn run(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_oxiframe"))
        .args(args)
        .output()
        .expect("oxiframe starten");
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Anzahl der Anfrage-Frames aus der Segmentzeile ("…, 16 Frames, Dichte …").
fn frames_of(output: &str) -> usize {
    let line = output
        .lines()
        .find(|l| l.contains("Versatz"))
        .expect("Segmentzeile");
    let before = line.split(" Frames").next().expect("Frames");
    before
        .rsplit(", ")
        .next()
        .expect("Zahl")
        .trim()
        .parse()
        .expect("Zahl")
}

#[test]
fn dense_query_against_sparse_index() {
    if !ready() {
        return;
    }
    let dir: PathBuf = std::env::temp_dir().join("oxiframe-query-sampling");
    std::fs::create_dir_all(&dir).unwrap();
    let index = dir.join("orig.idx");
    let index = index.to_str().unwrap();
    run(&[
        "--seconds-per-hash",
        "1",
        "index",
        "build",
        index,
        "testdata/orig.mp4",
    ]);

    let sparse = run(&["index", "query", index, "testdata/clip.mp4", "--align"]);
    let dense = run(&[
        "--query-seconds-per-hash",
        "0.5",
        "index",
        "query",
        index,
        "testdata/clip.mp4",
        "--align",
    ]);
    assert!(sparse.contains("Versatz +5.0"), "{sparse}");
    assert!(dense.contains("Versatz +5.0"), "{dense}");
    assert!(
        frames_of(&dense) > frames_of(&sparse),
        "dicht {dense} / dünn {sparse}"
    );
}
