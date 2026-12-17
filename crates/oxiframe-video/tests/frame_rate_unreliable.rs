//! Bildrate im MP4 ohne `r_frame_rate` (mehrere `stts`-Einträge). Die CLI nimmt bei `avg > 2·r` die Rate
//! `r_frame_rate`, die ffprobe bei solchen Dateien aus den Zeitstempeln schätzt (nicht nachbaubar). Pakete
//! mit sehr kurzen Dauern treiben `avg` weit nach oben (JVT-Vektoren nach `ffmpeg -c copy`, z. B. 150 statt
//! 50): die Kette wählte dann ein anderes `N` und wich still von der CLI ab. Jetzt lehnt sie vorab mit
//! `unsupported:frame_rate_unreliable` ab, im Voll-Modus, bei Skip und bei Teilen (Befund: `docs/wasm-video.md`).
//!
//! Der Vektortest braucht einen solchen Strom: Er läuft nur, wenn `OXIFRAME_RATE_VECTOR` auf einen
//! Rohstrom zeigt (z. B. `BA2_Sony_F.jsv` aus den JVT-Vektoren) und `ffmpeg` da ist; sonst wird er
//! übersprungen. Der Clip-Test erzeugt seinen Clip selbst.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_video::{Mode, Options, SliceSource, VideoError, hash_video};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("oxiframe-rate-{tag}-{}", std::process::id()));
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

fn ffmpeg(args: &[&str]) {
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg {args:?}");
}

fn run(data: &[u8], mode: Mode, part: Option<(u32, u32)>) -> Result<usize, VideoError> {
    hash_video(
        &SliceSource(data),
        &Options {
            seconds_per_hash: 1.0,
            mode,
            part,
        },
    )
    .map(|r| r.frames.len())
}

fn reason(e: &VideoError) -> &str {
    match e {
        VideoError::Unsupported(r, _) => r,
        _ => "",
    }
}

#[test]
fn short_durations_rejected_in_all_modes() {
    let Some(vector) = std::env::var_os("OXIFRAME_RATE_VECTOR").map(PathBuf::from) else {
        eprintln!("OXIFRAME_RATE_VECTOR nicht gesetzt: Test übersprungen");
        return;
    };
    if !have_ffmpeg() || !Path::new(&vector).exists() {
        return;
    }
    let dir = TempDir::new("vec");
    let out = dir.0.join("v.mp4");
    ffmpeg(&[
        "-i",
        vector.to_str().unwrap(),
        "-c",
        "copy",
        out.to_str().unwrap(),
    ]);
    let data = std::fs::read(&out).unwrap();
    for (mode, part) in [
        (Mode::Full, None),
        (Mode::SkipNonRef, None),
        (Mode::Full, Some((0, 2))),
        (Mode::SkipNonRef, Some((1, 2))),
    ] {
        let err = run(&data, mode, part).unwrap_err();
        assert_eq!(reason(&err), "frame_rate_unreliable", "{err}");
    }
}

#[test]
fn regular_clip_not_rejected() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("cfr");
    let out = dir.0.join("cfr.mp4");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=160x96:r=25:d=4",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-bf",
        "2",
        out.to_str().unwrap(),
    ]);
    let data = std::fs::read(&out).unwrap();
    assert!(run(&data, Mode::Full, None).unwrap() >= 3);
    assert!(run(&data, Mode::SkipNonRef, None).is_ok());
    assert!(run(&data, Mode::Full, Some((0, 2))).is_ok());
}
