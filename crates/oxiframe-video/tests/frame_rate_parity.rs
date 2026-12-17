//! Bildrate und `N` über Container und Codecs: Die Kette wählt entweder dasselbe `N` wie die CLI oder lehnt benannt
//! ab, sie weicht nie still ab. Die CLI rechnet `N = max(1, ⌊seconds_per_hash · Rate⌋)` mit der Rate aus ffprobe
//! (`avg_frame_rate`, bei `avg > 2·r_frame_rate` gilt `r_frame_rate`, siehe `src/ingest.rs`). Der Test fragt ffprobe
//! und vergleicht mit `Stats::every` der Kette.
//!
//! Befund der Untersuchung (`docs/wasm-video.md`, Punkt Bildrate): Matroska (H.264, HEVC, MPEG-2), HEVC in MP4/MKV,
//! MPEG-2 in PS/TS und MXF zeigten bei 726 Dateien (4356 Läufe) keine stille Abweichung; ffprobe setzt dort `r_frame_rate`
//! gleich `avg_frame_rate` (Matroska, auch HEVC) oder die Kette lehnt vorab ab (PS/TS: `irregular_timestamps`).
//! Der Test sichert das mit kleinen Clips, die `ffmpeg` selbst erzeugt (Zeitstempel per `setts` verzerrt, Rohströme mit
//! fremder `-framerate`); fehlen `ffmpeg`/`ffprobe`, wird er übersprungen.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_video::{Mode, Options, SliceSource, VideoError, hash_video};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("oxiframe-parity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn file(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_string()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn have_tools() -> bool {
    let ok = ["ffmpeg", "ffprobe"].iter().all(|t| {
        Command::new(t)
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    });
    if !ok {
        eprintln!("ffmpeg/ffprobe fehlt: Test übersprungen");
    }
    ok
}

/// Führt ffmpeg aus; `false`, wenn der Clip nicht entsteht (dann wird er übersprungen).
fn ffmpeg(args: &[&str]) -> bool {
    Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Wie `ingest::parse_frame_rate` auf ffprobes `r_frame_rate,avg_frame_rate` (erste Zeile).
fn cli_rate(path: &str) -> Option<f64> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=r_frame_rate,avg_frame_rate"])
        .args(["-of", "csv=p=0", "-i", path])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = text.lines().next()?;
    let rate = |field: &str| -> Option<f64> {
        let (n, d) = field.trim().split_once('/')?;
        let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
        let rate = n / d;
        (n > 0.0 && d > 0.0 && rate.is_finite()).then_some(rate)
    };
    let mut fields = line.split(',');
    let (r, avg) = (rate(fields.next()?), rate(fields.next().unwrap_or("")));
    match (avg, r) {
        (Some(avg), Some(r)) if avg > 2.0 * r => Some(r),
        (Some(avg), _) => Some(avg),
        (None, r) => r,
    }
}

const SOURCES: [(&str, &[&str]); 3] = [
    (
        "h264",
        &["-c:v", "libx264", "-preset", "ultrafast", "-bf", "2"],
    ),
    (
        "hevc",
        &[
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-x265-params",
            "log-level=error:bframes=2",
        ],
    ),
    ("mpeg2", &["-c:v", "mpeg2video", "-bf", "2"]),
];

fn check(path: &str, name: &str, ok_count: &mut usize) {
    let Some(rate) = cli_rate(path) else {
        eprintln!("{name}: ffprobe liefert keine Rate, übersprungen");
        return;
    };
    let data = std::fs::read(path).unwrap();
    for sph in [1.0, 0.5, 5.0] {
        let every = ((sph * rate) as u64).max(1);
        for (mode, part) in [
            (Mode::Full, None),
            (Mode::SkipNonRef, None),
            (Mode::Full, Some((0, 2))),
        ] {
            let result = hash_video(
                &SliceSource(&data),
                &Options {
                    seconds_per_hash: sph,
                    mode,
                    part,
                },
            );
            match result {
                Ok(report) => {
                    *ok_count += 1;
                    assert_eq!(
                        report.stats.every, every,
                        "{name}: sph {sph} {mode:?} {part:?}: Kette wählt N={}, CLI N={every} (Rate {rate})",
                        report.stats.every
                    );
                }
                // Benannte Ablehnung ist erlaubt; ein anderer Fehler wäre ein Befund.
                Err(VideoError::Unsupported(..)) => {}
                Err(e) => panic!("{name}: sph {sph} {mode:?} {part:?}: {e}"),
            }
        }
    }
}

#[test]
fn chain_picks_same_n_or_rejects() {
    if !have_tools() {
        return;
    }
    let dir = TempDir::new();
    let mut ok_count = 0usize;
    let mut made = 0usize;
    for (codec, enc) in SOURCES {
        // Basisclip mit 25 Bildern/s; mpeg2 als TS (90-kHz-Zeitbasis für `setts`), sonst als MP4.
        let base_ext = if codec == "mpeg2" { "ts" } else { "mp4" };
        let base = dir.file(&format!("base_{codec}.{base_ext}"));
        let mut args = vec!["-f", "lavfi", "-i", "testsrc2=s=160x96:r=25:d=6"];
        args.extend(enc);
        args.extend(["-pix_fmt", "yuv420p", "-g", "25", "-an", &base]);
        if !ffmpeg(&args) {
            eprintln!("{codec}: Basisclip nicht erzeugbar, übersprungen");
            continue;
        }
        // Ziele je Codec: Matroska für alle, MP4 für H.264/HEVC, TS und VOB für MPEG-2.
        let targets: &[&str] = if codec == "mpeg2" {
            &["mkv", "ts", "vob"]
        } else {
            &["mkv", "mp4"]
        };
        for k in ["1", "4", "0.25", "2.5"] {
            for ext in targets {
                let out = dir.file(&format!("{codec}_x{k}.{ext}"));
                let bsf = format!("setts=pts=PTS*{k}:dts=DTS*{k}");
                let mut args = vec!["-i", &base, "-c", "copy", "-bsf:v", &bsf];
                if *ext == "vob" {
                    args.extend(["-f", "vob"]);
                }
                args.push(&out);
                if ffmpeg(&args) && Path::new(&out).exists() {
                    made += 1;
                    check(&out, &format!("{codec} x{k} {ext}"), &mut ok_count);
                }
            }
        }
    }
    // Rohströme mit fremder `-framerate` (Matroska: DefaultDuration und Zeitstempel folgen ihr).
    for (codec, ext, enc) in [
        ("h264", "h264", SOURCES[0].1),
        ("hevc", "hevc", SOURCES[1].1),
    ] {
        let raw = dir.file(&format!("raw.{ext}"));
        let mut args = vec!["-f", "lavfi", "-i", "testsrc2=s=160x96:r=25:d=6"];
        args.extend(enc.iter().copied().filter(|a| *a != "bframes=2"));
        args.extend(["-bf", "0", "-pix_fmt", "yuv420p", "-an", "-f", ext, &raw]);
        if codec == "hevc" {
            // x265 kennt `-bf` nicht als B-Bilder-Schalter; die Rohstrom-Variante ohne B-Bilder per Parameter.
            args = vec![
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=160x96:r=25:d=6",
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-x265-params",
                "log-level=error:bframes=0",
                "-pix_fmt",
                "yuv420p",
                "-an",
                "-f",
                "hevc",
                &raw,
            ];
        }
        if !ffmpeg(&args) {
            eprintln!("{codec}: Rohstrom nicht erzeugbar, übersprungen");
            continue;
        }
        for fr in ["1", "5", "12.5", "30000/1001", "60", "200"] {
            let out = dir.file(&format!("raw_{codec}_{}.mkv", fr.replace('/', "_")));
            if ffmpeg(&["-framerate", fr, "-i", &raw, "-c", "copy", &out]) {
                made += 1;
                check(&out, &format!("{codec} raw {fr} fps mkv"), &mut ok_count);
            }
        }
    }
    eprintln!("{made} Clips, {ok_count} Läufe mit gleichem N");
    if made > 0 {
        assert!(ok_count > 0, "kein Lauf ohne Ablehnung: Test sagt nichts");
    }
}
