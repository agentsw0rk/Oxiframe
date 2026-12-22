//! Bild-Threads im H.264-Dekoder (`hash_track_scaled_threads`): Ergebnis und Fehler müssen die des seriellen Laufs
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
    ] {
        check(&clip(name), 5);
    }
}

/// Beschädigte Kopien (feste Zufallsfolge): gleiches Ergebnis, gleiche Fehlermeldung wie der serielle Lauf.
#[test]
fn threaded_decoding_equals_serial_on_damaged_streams() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("frame_threads");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["h264_b3.mp4", "h264_b3.mkv", "h264_b3.ts"] {
        let data = std::fs::read(clip(name)).unwrap();
        let ext = name.rsplit('.').next().unwrap();
        for seed in 1..=10u64 {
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
            let path = dir.join(format!("{seed}.{ext}"));
            std::fs::write(&path, &bytes).unwrap();
            check(&path, 2);
        }
    }
}
