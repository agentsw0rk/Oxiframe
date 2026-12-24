//! Bild-Threads im H.264- und HEVC-Dekoder (`hash_track_scaled_threads`): Ergebnis und Fehler müssen die des seriellen Laufs
//! sein, auch bei beschädigten Strömen (der parallele Dekoder arbeitet streng und wiederholt bei jedem Fehler seriell).
//! Mehrfach wiederholt, weil ein Rennen nur manchmal sichtbar wird.

use std::path::{Path, PathBuf};

use oxiframe_video::{
    FileSource, Mode, Options, demux, hash_track_scaled, hash_track_scaled_threads, to_json,
};

fn clip(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/golden/clips")
        .join(name)
}

/// Ergebnis als Text: JSON der Hashes oder die Fehlermeldung.
fn run(path: &Path, options: &Options, threads: usize) -> String {
    let result = (|| {
        let src = FileSource::open(path)?;
        let track = demux::open_with(&src, u64::MAX)?;
        if threads <= 1 {
            hash_track_scaled(&src, &track, options, None)
        } else {
            hash_track_scaled_threads(&src, &track, options, None, threads)
        }
    })();
    to_json(&result.map(|r| r.frames))
}

fn check(path: &Path, repeats: usize) {
    for (mode, sph) in [
        (Mode::Full, 1.0),
        (Mode::SkipNonRef, 1.0),
        (Mode::Full, 0.0),
    ] {
        let options = Options {
            seconds_per_hash: sph,
            mode,
            part: None,
        };
        let serial = run(path, &options, 1);
        for threads in [2, 3, 4] {
            for _ in 0..repeats {
                assert_eq!(
                    run(path, &options, threads),
                    serial,
                    "{}: {threads} Bild-Threads, {mode:?}, sph {sph}",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn threaded_decoding_equals_serial_on_golden_clips() {
    for name in [
        "h264_b3.mp4",
        "h264_b3.mkv",
        "h264_b3.ts",
        "h264_b3.m2ts",
        "h264_ntsc.mp4",
        "h264_odd.mp4",
        "h264_vfr.mkv",
        "h264_edit.mp4",
        "h264_sps_crop.mkv",
        "h264_mbaff.mp4",
        "h264_422.mkv",
        "h264_hi10.mkv",
        "h264_gray.mp4",
        "reject_444.mp4",
        "hevc_main.mp4",
        "hevc_main10.mkv",
        "reject_hevc.ts",
    ] {
        check(&clip(name), 5);
    }
}

/// Beschädigte Kopien (feste Zufallsfolge): gleiches Ergebnis, gleiche Fehlermeldung wie der serielle Lauf.
#[test]
fn threaded_decoding_equals_serial_on_damaged_streams() {
    for name in [
        "h264_b3.mp4",
        "h264_b3.mkv",
        "h264_b3.ts",
        "hevc_main.mp4",
        "hevc_main10.mkv",
    ] {
        damaged(&clip(name), 1..=10, 2);
    }
}

/// Beschädigte Kopien von `path` (je Startwert der festen Zufallsfolge 1 bis 5 überschriebene Bytes): Ergebnis und
/// Fehlertext gleich dem seriellen Lauf.
fn damaged(path: &Path, seeds: std::ops::RangeInclusive<u64>, repeats: usize) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("frame_threads");
    std::fs::create_dir_all(&dir).unwrap();
    let data = std::fs::read(path).unwrap();
    let name = path.file_stem().unwrap().to_string_lossy().to_string();
    let ext = path.extension().unwrap().to_string_lossy().to_string();
    for seed in seeds {
        let mut bytes = data.clone();
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..=(next() % 5) {
            let at = bytes.len() / 10 + (next() as usize) % (bytes.len() * 8 / 10);
            bytes[at] = next() as u8;
        }
        let copy = dir.join(format!("{name}_{seed}.{ext}"));
        std::fs::write(&copy, &bytes).unwrap();
        check(&copy, repeats);
        let _ = std::fs::remove_file(&copy);
    }
}

/// Optional (`OXIFRAME_THREAD_CLIPS` = Ordner mit `*.mp4`/`*.mkv`/`*.ts`, z. B. die 18 mit `libx265` erzeugten Clips von
/// `hevc_bitexact.rs`): jeder Clip und beschädigte Kopien davon, 2 bis 4 Bild-Threads.
#[test]
fn threaded_decoding_equals_serial_on_a_clip_directory() {
    let Some(dir) = std::env::var_os("OXIFRAME_THREAD_CLIPS") else {
        return;
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            matches!(
                p.extension().and_then(|e| e.to_str()),
                Some("mp4" | "mkv" | "ts")
            )
        })
        .collect();
    files.sort();
    assert!(!files.is_empty(), "keine Clips im Ordner");
    for path in &files {
        check(path, 3);
        damaged(path, 1..=4, 1);
    }
}
