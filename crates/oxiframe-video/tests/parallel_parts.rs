//! Thread-Tauglichkeit der Teile (`Options::part`): K Teile laufen in `std::thread::scope`, jeder mit eigener
//! `FileSource` und gemeinsamem `&Track`, im Modus `SkipNonRef`. Die nach Teil geordnet zusammengesetzten Hashes
//! (und RGB-Bilder) müssen bytegleich zum einkernigen Voll-Lauf sein. Das ist der Nachweis für Schritt 5 des
//! Plans `docs/plan-ohne-ffmpeg.md` (parallele Teile in der CLI).
//!
//! Clips: `tests/golden/clips` im Wurzelverzeichnis des Workspaces.

use std::collections::BTreeMap;
use std::path::PathBuf;

use oxiframe_video::{
    FileSource, FrameHash, Mode, Options, Report, VideoError, demux, hash_track_with_frames_scaled,
    to_json,
};

type Images = BTreeMap<u64, (u32, u32, Vec<u8>)>;

fn clip(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/golden/clips")
        .join(name)
}

/// Ein Lauf (ganz oder ein Teil) mit eigener Quelle; sammelt die Bilder und prüft die Reihenfolge.
fn run(
    path: &std::path::Path,
    track: &demux::Track,
    options: &Options,
    scale: Option<(u32, u32)>,
) -> Result<(Report, Images), VideoError> {
    let src = FileSource::open(path)?;
    let mut images = Images::new();
    let mut last = None;
    let report =
        hash_track_with_frames_scaled(&src, track, options, scale, &mut |n, w, h, rgb| {
            assert_eq!(rgb.len(), (w * h * 3) as usize);
            assert!(last.is_none_or(|l| n > l), "Bildnummern aufsteigend");
            last = Some(n);
            assert!(images.insert(n, (w, h, rgb.to_vec())).is_none());
        })?;
    Ok((report, images))
}

fn json(frames: &[FrameHash]) -> String {
    to_json(&Ok(frames.to_vec()))
}

/// Gibt die Zahl der nicht leeren Teile zurück.
fn check(name: &str, scale: Option<(u32, u32)>, parts: u32, seconds_per_hash: f64) -> usize {
    let path = clip(name);
    let src = FileSource::open(&path).unwrap();
    let track = demux::open_with(&src, u64::MAX).unwrap();
    drop(src);
    let full = Options {
        seconds_per_hash,
        mode: Mode::Full,
        part: None,
    };
    let (reference, ref_images) = run(&path, &track, &full, scale).unwrap();
    assert!(!reference.frames.is_empty(), "{name}: leerer Lauf");
    assert_eq!(ref_images.len(), reference.frames.len());
    for f in &reference.frames {
        assert!(ref_images.contains_key(&f.frame));
    }

    // Der Voll-Lauf im Modus SkipNonRef ohne Teile ist schon dieselbe Ausgabe.
    let skip = Options {
        mode: Mode::SkipNonRef,
        ..full
    };
    let (skipped, skip_images) = run(&path, &track, &skip, scale).unwrap();
    assert_eq!(
        json(&skipped.frames),
        json(&reference.frames),
        "{name}: skip"
    );
    assert_eq!(skip_images, ref_images, "{name}: skip Bilder");

    // K Teile, je ein Thread mit eigener FileSource, gemeinsamem &Track.
    let results: Vec<Result<(Report, Images), VideoError>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..parts)
            .map(|k| {
                let (path, track) = (&path, &track);
                s.spawn(move || {
                    let options = Options {
                        part: Some((k, parts)),
                        ..skip
                    };
                    run(path, track, &options, scale)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    let mut frames = Vec::new();
    let mut images = Images::new();
    let mut non_empty = 0;
    for (k, result) in results.into_iter().enumerate() {
        let (report, part_images) =
            result.unwrap_or_else(|e| panic!("{name}: Teil {k}/{parts}: {e}"));
        // Alle Teile haben dieselben Zähler für Bildrate und Abstand wie der Voll-Lauf.
        assert_eq!(report.stats.every, reference.stats.every);
        assert_eq!(report.stats.frame_rate, reference.stats.frame_rate);
        assert_eq!(report.stats.packets, reference.stats.packets);
        assert_eq!(report.stats.time_warning, reference.stats.time_warning);
        assert_eq!(part_images.len(), report.frames.len());
        non_empty += usize::from(!report.frames.is_empty());
        frames.extend(report.frames);
        for (n, v) in part_images {
            assert!(images.insert(n, v).is_none(), "{name}: Bild {n} doppelt");
        }
    }
    // Nach Teil geordnet ist die Liste schon aufsteigend; sortiert nach `frame` ändert sich nichts.
    let mut sorted = frames.clone();
    sorted.sort_by_key(|f| f.frame);
    assert_eq!(
        json(&frames),
        json(&sorted),
        "{name}: Reihenfolge der Teile"
    );
    assert_eq!(json(&frames), json(&reference.frames), "{name}: Hashes");
    assert_eq!(images, ref_images, "{name}: Bilder");
    if let Some((w, h)) = scale {
        assert!(images.values().all(|(iw, ih, _)| (*iw, *ih) == (w, h)));
    }
    eprintln!(
        "{name}: scale {scale:?}, K={parts}: {non_empty} nicht leere Teile, {} Hashes",
        frames.len()
    );
    non_empty
}

#[test]
fn h264_mp4() {
    assert!(check("h264_b3.mp4", None, 4, 0.2) > 1, "mehrere Teile");
    check("h264_b3.mp4", None, 4, 1.0);
}

#[test]
fn h264_ts() {
    assert!(check("h264_b3.ts", None, 4, 0.2) > 1, "mehrere Teile");
}

#[test]
fn mpeg2_ts() {
    assert!(check("mpeg2.ts", None, 4, 0.2) > 1, "mehrere Teile");
}

#[test]
fn hevc_mp4() {
    // Der HEVC-Clip hat nur einen IDR: ein einziger nicht leerer Teil, trotzdem gleich.
    assert_eq!(check("hevc_main.mp4", None, 4, 0.2), 1);
}

#[test]
fn scaled() {
    assert!(check("h264_b3.mp4", Some((128, 128)), 4, 0.2) > 1);
}

#[test]
fn single_part_clip_is_equal() {
    // Ein Teil über alles (K = 1) und viel mehr Teile als IDR: gleich dem Voll-Lauf.
    assert_eq!(check("h264_b3.mp4", None, 1, 1.0), 1);
    check("h264_b3.mp4", None, 16, 0.2);
}
