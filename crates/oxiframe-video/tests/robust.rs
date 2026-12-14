//! Fehlerfälle der Videokette: abgeschnittene und verstümmelte Dateien, fremde Codecs, nicht
//! unterstützte Formate. Erwartet wird immer ein Fehler als Wert (JSON `{"err":…}`), nie eine
//! Panik. Die Clips erzeugt `ffmpeg` zur Laufzeit; fehlt `ffmpeg`, werden die Tests übersprungen.
//!
//! `VIDEO_FUZZ=<n>` ändert die Zahl der verstümmelten Kopien je Container (Standard 200).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_video::{Mode, Options, SliceSource, VideoError, api, hash_video};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("oxiframe-video-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn have_ffmpeg() -> bool {
    let ok = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("ffmpeg fehlt: Test übersprungen");
    }
    ok
}

/// Erzeugt einen Clip aus `testsrc2` mit den Kodier-Optionen `args`.
fn clip(dir: &Path, name: &str, size: &str, args: &[&str]) -> Vec<u8> {
    let out = dir.join(name);
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc2=s={size}:r=25:d=2"))
        .args(args)
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg für {name}");
    std::fs::read(out).unwrap()
}

fn run(data: &[u8], mode: Mode) -> Result<usize, VideoError> {
    run_part(data, mode, None)
}

fn run_part(data: &[u8], mode: Mode, part: Option<(u32, u32)>) -> Result<usize, VideoError> {
    hash_video(
        &SliceSource(data),
        &Options {
            seconds_per_hash: 0.2,
            mode,
            part,
        },
    )
    .map(|r| r.frames.len())
}

/// SplitMix64.
fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Verstümmelt eine Kopie: Bits kippen, Bereiche nullen oder mit Zufall füllen, abschneiden.
fn mutate(data: &[u8], seed: u64) -> Vec<u8> {
    let mut s = seed;
    let mut out = data.to_vec();
    let len = out.len() as u64;
    match next(&mut s) % 4 {
        0 => {
            for _ in 0..1 + next(&mut s) % 20 {
                let i = (next(&mut s) % len) as usize;
                out[i] ^= 1 << (next(&mut s) % 8);
            }
        }
        1 => {
            let i = (next(&mut s) % len) as usize;
            let n = (1 + next(&mut s) % 256) as usize;
            for b in out.iter_mut().skip(i).take(n) {
                *b = 0;
            }
        }
        2 => {
            for _ in 0..1 + next(&mut s) % 8 {
                let i = (next(&mut s) % len) as usize;
                let n = (1 + next(&mut s) % 64) as usize;
                for b in out.iter_mut().skip(i).take(n) {
                    *b = next(&mut s) as u8;
                }
            }
        }
        _ => {
            // Kopf (erste 4 KiB) gezielt treffen: Boxgrößen, EBML-Längen, avcC.
            for _ in 0..1 + next(&mut s) % 6 {
                let i = (next(&mut s) % len.min(4096)) as usize;
                out[i] = next(&mut s) as u8;
            }
        }
    }
    out
}

#[test]
fn truncated_files_are_errors() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("trunc");
    for (name, args) in [
        ("a.mp4", &["-c:v", "libx264", "-pix_fmt", "yuv420p"][..]),
        (
            "b.mp4",
            &[
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
            ][..],
        ),
        ("c.mkv", &["-c:v", "libx264", "-pix_fmt", "yuv420p"][..]),
    ] {
        let data = clip(&dir.0, name, "96x64", args);
        assert!(run(&data, Mode::Full).is_ok(), "{name} ganz");
        for k in 0..64 {
            let cut = data.len() * k / 64;
            let result = catch_unwind(AssertUnwindSafe(|| run(&data[..cut], Mode::Full)));
            let result = result.unwrap_or_else(|_| panic!("Panik bei {name} auf {cut} Bytes"));
            assert!(
                result.is_err(),
                "{name} auf {cut} von {} Bytes: {result:?}",
                data.len()
            );
        }
    }
}

#[test]
fn mutated_files_never_panic() {
    if !have_ffmpeg() {
        return;
    }
    let copies: u64 = std::env::var("VIDEO_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let dir = TempDir::new("fuzz");
    let x264 = [
        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-bf", "3", "-g", "12",
    ];
    let mut panics = Vec::new();
    let (mut ok, mut err) = (0, 0);
    for name in ["f.mp4", "f.mkv"] {
        let data = clip(&dir.0, name, "96x64", &x264);
        for seed in 0..copies {
            let bad = mutate(&data, seed);
            let variants = [
                (Mode::Full, None),
                (Mode::SkipNonRef, None),
                (Mode::SkipNonRef, Some((1, 3))),
            ];
            for (mode, part) in variants {
                match catch_unwind(AssertUnwindSafe(|| run_part(&bad, mode, part))) {
                    Ok(Ok(_)) => ok += 1,
                    Ok(Err(_)) => err += 1,
                    Err(_) => panics.push((name, seed, mode, part)),
                }
            }
        }
    }
    eprintln!(
        "verstümmelt: {ok} ok, {err} Fehler, {} Paniken",
        panics.len()
    );
    assert!(panics.is_empty(), "Paniken: {panics:?}");
}

#[test]
fn unsupported_formats_are_named() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("unsup");
    let x264 = |pix: &'static str| vec!["-c:v", "libx264", "-pix_fmt", pix];
    let cases: Vec<(&str, &str, Vec<&str>, &str)> = vec![
        ("422.mp4", "96x64", x264("yuv422p"), "unsupported:pix_fmt"),
        ("444.mkv", "96x64", x264("yuv444p"), "unsupported:pix_fmt"),
        ("gray.mp4", "96x64", x264("gray"), "unsupported:pix_fmt"),
        (
            "10bit.mp4",
            "96x64",
            x264("yuv420p10le"),
            "unsupported:bit_depth",
        ),
        (
            "interlaced.mp4",
            "96x64",
            vec![
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-flags",
                "+ildct+ilme",
            ],
            "unsupported:interlaced",
        ),
        (
            "hevc.mp4",
            "96x64",
            vec!["-c:v", "libx265", "-pix_fmt", "yuv420p"],
            "unsupported:codec",
        ),
        (
            "hevc.mkv",
            "96x64",
            vec!["-c:v", "libx265", "-pix_fmt", "yuv420p"],
            "unsupported:codec",
        ),
        (
            "mpeg4.mp4",
            "96x64",
            vec!["-c:v", "mpeg4"],
            "unsupported:codec",
        ),
        (
            "ycgco.mp4",
            "96x64",
            vec![
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-bsf:v",
                "h264_metadata=matrix_coefficients=8",
            ],
            "unsupported:color_matrix",
        ),
    ];
    for (name, size, args, expected) in cases {
        let data = clip(&dir.0, name, size, &args);
        let err = run(&data, Mode::Full).expect_err(name).to_string();
        assert!(err.starts_with(expected), "{name}: {err}");
        // Über die JSON-Schnittstelle: Fehler als Text.
        let request = format!(
            r#"{{"op":"hash_video_bytes","data":"{}"}}"#,
            oxiframe_core::base64::encode(&data)
        );
        assert_eq!(api::run(request.as_bytes(), None), Err(err));
    }
    // Ungerade Größe: H.264 4:2:0 kann sie nur über den Container-Beschnitt (MP4 `stsd` 63 statt
    // 64 Zeilen, wie Elephants Dream 720×405).
    let plain = dir.0.join("plain.mp4");
    let mut odd = clip(&dir.0, "plain.mp4", "96x64", &x264("yuv420p"));
    let stsd = odd.windows(4).position(|w| w == b"stsd").unwrap();
    let pos = stsd + odd[stsd..].windows(4).position(|w| w == b"avc1").unwrap();
    odd[pos + 30..pos + 32].copy_from_slice(&63u16.to_be_bytes());
    assert_eq!(
        run(&odd, Mode::Full).unwrap_err().to_string(),
        "unsupported:odd_size (96x63)"
    );
    // Drehung (Display Matrix im tkhd).
    let rotated = dir.0.join("rot.mp4");
    let status = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-y",
            "-display_rotation",
            "90",
            "-i",
        ])
        .arg(&plain)
        .args(["-c", "copy"])
        .arg(&rotated)
        .status()
        .unwrap();
    assert!(status.success());
    let err = run(&std::fs::read(rotated).unwrap(), Mode::Full).unwrap_err();
    assert!(err.to_string().starts_with("unsupported:rotation"), "{err}");
    // Kein Video, leere Datei, Zufall.
    for data in [
        &b""[..],
        b"\x00\x00\x00\x08free",
        b"hello world, kein Video",
        &[0x1a, 0x45, 0xdf, 0xa3],
    ] {
        assert!(run(data, Mode::Full).is_err());
    }
    let audio = dir.0.join("audio.mp4");
    let status = Command::new("ffmpeg")
        .args([
            "-v", "error", "-nostdin", "-y", "-f", "lavfi", "-i", "sine=d=1", "-c:a", "aac",
        ])
        .arg(&audio)
        .status()
        .unwrap();
    assert!(status.success());
    let err = run(&std::fs::read(audio).unwrap(), Mode::Full).unwrap_err();
    assert!(err.to_string().starts_with("unsupported:no_video"), "{err}");
}
