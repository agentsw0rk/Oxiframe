//! Die CLI `oxiframe` hasht nur mit der reinen Rust-Kette (`oxiframe-video`), ohne ffmpeg/ffprobe (Schritt 4 in
//! `docs/plan-ohne-ffmpeg.md`): Ausgabe byte-gleich zu den Golden-Dateien, Ablehnungen mit Exit-Code 3 und dem
//! Grund im Text, und der Lauf klappt auch ganz ohne Programme im `PATH`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// Startet die CLI mit leerem `PATH` (kein ffmpeg, ffprobe oder sonstiges Programm findbar).
fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oxiframe"))
        .env_clear()
        .env("PATH", "/nonexistent-oxiframe-test")
        .args(args)
        .output()
        .expect("oxiframe starten")
}

/// Zerlegt `<clip>.sph<S>[.ds<N>].json` in Clip, Sekunden und Skalierung.
fn parse_name(name: &str) -> Option<(&str, &str, Option<&str>)> {
    let stem = name.strip_suffix(".json")?;
    let (clip, rest) = stem.split_once(".sph")?;
    match rest.split_once(".ds") {
        Some((s, n)) => Some((clip, s, Some(n))),
        None => Some((clip, rest, None)),
    }
}

#[test]
fn golden_expectations_are_byte_identical_without_ffmpeg() {
    let mut checked = 0;
    for entry in fs::read_dir(golden().join("expected")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        let Some((clip, sph, ds)) = parse_name(&name) else {
            continue;
        };
        if name.ends_with(".ffmpeg.json") {
            continue;
        }
        let clip_path = golden().join("clips").join(clip);
        let reject = golden()
            .join("expected")
            .join(format!("{clip}.sph{sph}.reject"));
        if reject.exists() {
            continue;
        }
        let mut args = vec!["--seconds-per-hash", sph];
        if let Some(n) = ds {
            args.extend(["--downsample", n]);
        }
        args.extend(["hash", clip_path.to_str().unwrap()]);
        let out = cli(&args);
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let expected = fs::read(&path).unwrap();
        assert_eq!(
            out.stdout, expected,
            "{name}: Ausgabe weicht von der Golden-Datei ab"
        );
        checked += 1;
    }
    assert!(checked >= 60, "nur {checked} Golden-Dateien geprüft");
}

#[test]
fn rejected_clips_exit_with_code_3_and_name_the_reason() {
    let mut checked = 0;
    for entry in fs::read_dir(golden().join("expected")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        let Some(stem) = name.strip_suffix(".reject") else {
            continue;
        };
        let (clip, sph) = stem.split_once(".sph").unwrap();
        let reason = fs::read_to_string(&path).unwrap();
        let reason = reason.trim();
        let clip_path = golden().join("clips").join(clip);
        let out = cli(&[
            "--seconds-per-hash",
            sph,
            "hash",
            clip_path.to_str().unwrap(),
        ]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{clip}: {stderr}");
        assert!(out.stdout.is_empty(), "{clip}: keine Hashes bei Ablehnung");
        assert!(
            stderr.contains("Video nicht unterstützt"),
            "{clip}: {stderr}"
        );
        assert!(stderr.contains(clip), "{clip}: Dateiname fehlt: {stderr}");
        assert!(
            stderr.contains(reason),
            "{clip}: Grund {reason} fehlt: {stderr}"
        );
        checked += 1;
    }
    assert_eq!(checked, 3);
}

#[test]
fn missing_file_is_an_ordinary_error_with_exit_code_1() {
    let out = cli(&["hash", "/nonexistent-oxiframe/film.mp4"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Lesefehler"));
}

#[test]
fn index_build_skips_rejected_videos_and_summarizes_reasons() {
    let dir = std::env::temp_dir().join(format!("oxiframe-cli-chain-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let index = dir.join("x.idx");
    let clips = golden().join("clips");
    let out = cli(&[
        "index",
        "build",
        index.to_str().unwrap(),
        clips.join("h264_b3.mp4").to_str().unwrap(),
        clips.join("reject_hevc.ts").to_str().unwrap(),
        clips.join("reject_444.mp4").to_str().unwrap(),
    ]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("übersprungen"), "{stderr}");
    assert!(stderr.contains("1x unsupported:codec"), "{stderr}");
    assert!(stderr.contains("1x unsupported:pix_fmt"), "{stderr}");
}
