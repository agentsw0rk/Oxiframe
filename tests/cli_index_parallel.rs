//! `index build` mit mehreren Videos gleichzeitig (Stufe 1 in `docs/plan-performance.md`): Die Indexdatei, die Ausgabe
//! auf stdout und stderr und der Exit-Code sind für 1, 2 und 3 gleichzeitige Videos byte-gleich zum seriellen Lauf,
//! auch mit einer unlesbaren Datei in der Mitte (Reihenfolge der Meldungen) und mit parallelen Teilen je Video
//! (`OXIFRAME_MIN_PACKETS_FOR_PARTS=1`). Die CLI läuft mit leerem `PATH`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn cli(args: &[&str], workers: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oxiframe"))
        .env_clear()
        .env("PATH", "/nonexistent-oxiframe-test")
        .env("OXIFRAME_VIDEO_WORKERS", workers)
        .env("OXIFRAME_MIN_PACKETS_FOR_PARTS", "1")
        .args(args)
        .output()
        .expect("oxiframe starten")
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oxiframe-idxpar-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Baut den Index mit `workers` gleichzeitigen Videos; liefert (Indexbytes, stdout ohne Pfad, stderr, Exit-Code).
fn build(
    videos: &[String],
    threads: &str,
    workers: &str,
    dir: &Path,
) -> (Vec<u8>, String, String, i32) {
    let out = dir.join(format!("idx-{threads}-{workers}.bin"));
    let out_s = out.to_string_lossy().into_owned();
    let mut args = vec![
        "--threads",
        threads,
        "--seconds-per-hash",
        "0.5",
        "index",
        "build",
        &out_s,
    ];
    args.extend(videos.iter().map(String::as_str));
    let o = cli(&args, workers);
    let stdout = String::from_utf8_lossy(&o.stdout).replace(&out_s, "<index>");
    let stderr = String::from_utf8_lossy(&o.stderr).into_owned();
    (
        fs::read(&out).unwrap_or_default(),
        stdout,
        stderr,
        o.status.code().unwrap_or(-1),
    )
}

fn clips() -> Vec<String> {
    [
        "clip.mp4",
        "orig.mp4",
        "flip.mp4",
        "crop.mp4",
        "other.mp4",
        "reenc.mkv",
    ]
    .iter()
    .map(|n| {
        root()
            .join("testdata")
            .join(n)
            .to_string_lossy()
            .into_owned()
    })
    .collect()
}

#[test]
fn index_is_byte_equal_for_any_number_of_simultaneous_videos() {
    let dir = scratch("ok");
    let videos = clips();
    for threads in ["1", "4"] {
        let serial = build(&videos, threads, "1", &dir);
        assert_eq!(serial.3, 0, "{}", serial.2);
        assert!(!serial.0.is_empty());
        for workers in ["2", "3", "6"] {
            let parallel = build(&videos, threads, workers, &dir);
            assert_eq!(
                parallel.0, serial.0,
                "Indexdatei, threads {threads}, workers {workers}"
            );
            assert_eq!(
                parallel.1, serial.1,
                "stdout, threads {threads}, workers {workers}"
            );
            assert_eq!(
                parallel.2, serial.2,
                "stderr, threads {threads}, workers {workers}"
            );
            assert_eq!(parallel.3, serial.3);
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn skipped_video_keeps_order_and_exit_code() {
    let dir = scratch("skip");
    let broken = dir.join("kaputt.mp4");
    fs::write(&broken, b"das ist kein Video").unwrap();
    let mut videos = clips();
    videos.insert(2, broken.to_string_lossy().into_owned());
    videos.push(dir.join("fehlt.mp4").to_string_lossy().into_owned());
    let serial = build(&videos, "4", "1", &dir);
    assert_eq!(serial.3, 1, "{}", serial.2);
    for workers in ["2", "3"] {
        let parallel = build(&videos, "4", workers, &dir);
        assert_eq!(parallel.0, serial.0, "Indexdatei, workers {workers}");
        assert_eq!(parallel.1, serial.1, "stdout, workers {workers}");
        assert_eq!(
            parallel
                .2
                .replace(&dir.to_string_lossy().into_owned(), "<dir>"),
            serial
                .2
                .replace(&dir.to_string_lossy().into_owned(), "<dir>"),
            "stderr, workers {workers}"
        );
        assert_eq!(parallel.3, 1);
    }
    let _ = fs::remove_dir_all(&dir);
}
