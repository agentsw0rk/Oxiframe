//! Startzeit ungleich 0: ffmpeg zieht die Startzeit der Datei (`ts_offset = -start_time`, über
//! Mikrosekunden gerundet) als ganze Ticks von jeder PTS ab, bevor `seconds = pts * Zeitbasis`
//! entsteht. Wer erst `pts * Zeitbasis` rechnet und dann die Startzeit abzieht, weicht in der
//! letzten Gleitkommastelle ab (z. B. 1,9349999999999996 statt 1,935). Die Tests prüfen, dass die
//! Hash-Liste von `oxiframe-video` Zeichen für Zeichen gleich der von `oxiframe hash` (ffmpeg) ist:
//! Matroska (H.264 und MPEG-2) und MP4 (H.264), 24, 25 und 30000/1001 Bilder/s, Startzeiten 3 s,
//! 5 s, 0,04 s und 1/3 s, mit B-Bildern, mit Audiospur vor und nach dem Video; voll,
//! Überspring-Modus und in 4 Teilen. Die Clips erzeugt `ffmpeg` zur Laufzeit; ohne
//! `ffmpeg`/`ffprobe` überspringen sich die Tests.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_ffmpeg_ref::hash_video;
use oxiframe_ffmpeg_ref::ingest::Sampling;
use oxiframe_video::{FileSource, Mode, Options};

fn have() -> bool {
    let ok = ["ffmpeg", "ffprobe"].iter().all(|tool| {
        Command::new(tool)
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    });
    if !ok {
        eprintln!("ffmpeg/ffprobe fehlen: Test übersprungen");
    }
    ok
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("oxiframe-start-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ffmpeg(args: &[&str]) {
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg {args:?}");
}

/// Clip aus `testsrc2` (3 s). `video_offset` per `-itsoffset` (oder `-output_ts_offset`, wenn
/// `output_offset`), optional eine Sinus-Audiospur mit eigenem `-itsoffset`.
fn make(
    dir: &Path,
    name: &str,
    codec: &str,
    rate: &str,
    video_offset: &str,
    output_offset: bool,
    audio_offset: Option<&str>,
) -> PathBuf {
    let out = dir.join(name);
    let src = format!("testsrc2=s=256x192:r={rate}:d=3");
    let mut args: Vec<&str> = Vec::new();
    if !output_offset {
        args.extend(["-itsoffset", video_offset]);
    }
    args.extend(["-f", "lavfi", "-i", &src]);
    if let Some(audio) = audio_offset {
        args.extend([
            "-itsoffset",
            audio,
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=3",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:a",
            "aac",
        ]);
    }
    args.extend(["-c:v", codec, "-pix_fmt", "yuv420p", "-g", "12", "-bf", "2"]);
    if output_offset {
        args.extend(["-output_ts_offset", video_offset]);
    }
    args.push(out.to_str().unwrap());
    ffmpeg(&args);
    out
}

fn options(mode: Mode, part: Option<(u32, u32)>) -> Options {
    Options {
        seconds_per_hash: 1.0,
        mode,
        part,
    }
}

/// Rust-Kette gleich CLI: voll, Überspring-Modus und in 4 Teilen.
fn assert_equal(path: &Path) {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let frames = hash_video(
        path,
        Sampling {
            seconds_per_hash: 1.0,
            downsample: None,
        },
    )
    .unwrap();
    let expected = serde_json::to_string(&frames).unwrap();
    let src = FileSource::open(path).unwrap();
    for mode in [Mode::Full, Mode::SkipNonRef] {
        let whole = oxiframe_video::hash_video(&src, &options(mode, None)).map(|r| r.frames);
        assert_eq!(oxiframe_video::to_json(&whole), expected, "{name} {mode:?}");
        let mut all = Vec::new();
        for k in 0..4 {
            let report = oxiframe_video::hash_video(&src, &options(mode, Some((k, 4))))
                .unwrap_or_else(|e| panic!("{name} Teil {k}: {e}"));
            all.extend(report.frames);
        }
        assert_eq!(
            serde_json::to_string(&all).unwrap(),
            expected,
            "{name} Teile {mode:?}"
        );
    }
}

#[test]
fn matroska_start_offsets() {
    if !have() {
        return;
    }
    let dir = TempDir::new("mkv");
    for codec in ["libx264", "mpeg2video"] {
        for (rate, offset, output) in [
            ("30000/1001", "3", true),
            ("30000/1001", "5", false),
            ("30000/1001", "0.3333333", true),
            ("25", "0.3333333", false),
            ("24", "0.04", false),
            ("24", "5", true),
        ] {
            let name = format!("{codec}-{}-{offset}-{output}.mkv", rate.replace('/', "_"));
            let clip = make(&dir.0, &name, codec, rate, offset, output, None);
            assert_equal(&clip);
        }
    }
}

#[test]
fn matroska_audio_before_and_after_video() {
    if !have() {
        return;
    }
    let dir = TempDir::new("mkv-audio");
    for codec in ["libx264", "mpeg2video"] {
        for (video, audio) in [
            ("5.2", "1.7"),
            ("3", "0"),
            ("0.3333333", "2.5"),
            ("0", "1.7"),
        ] {
            let name = format!("{codec}-v{video}-a{audio}.mkv");
            let clip = make(
                &dir.0,
                &name,
                codec,
                "30000/1001",
                video,
                false,
                Some(audio),
            );
            assert_equal(&clip);
        }
    }
}

#[test]
fn mp4_start_offsets() {
    if !have() {
        return;
    }
    let dir = TempDir::new("mp4");
    for (rate, offset, output, audio) in [
        ("30000/1001", "3", true, None),
        ("30000/1001", "0.3333333", false, None),
        ("25", "5", false, None),
        ("24", "0.04", true, None),
        ("30000/1001", "5.2", false, Some("1.7")),
        ("25", "0", false, Some("0.3333333")),
    ] {
        let name = format!(
            "h264-{}-{offset}-{output}-{}.mp4",
            rate.replace('/', "_"),
            audio.unwrap_or("none")
        );
        let clip = make(&dir.0, &name, "libx264", rate, offset, output, audio);
        assert_equal(&clip);
    }
}
