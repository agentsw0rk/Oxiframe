//! Feldbilder (PAFF/Field) im Überspring- und Teile-Modus. MP4/Matroska aus `ffmpeg -c copy` tragen ein
//! Halbbild je Paket; die Kette leitet im Überspring-Modus und bei Teilen die Bildnummern aus der
//! Pakettabelle ab (Paket = Bild) und lehnt solche Ströme deshalb vorab mit `unsupported:skip_field_pictures`
//! ab (Befund: `docs/wasm-video.md`). Der Voll-Modus bleibt bitgleich zur CLI. MBAFF-Ströme (ein Paket je Bild)
//! bleiben im Überspring-Modus erlaubt.
//!
//! Der Feldbild-Test braucht einen Strom mit `field_pic_flag` (x264 kann keine PAFF-Ströme erzeugen): Er
//! läuft nur, wenn `OXIFRAME_PAFF_VECTOR` auf einen solchen Strom zeigt (z. B. der JVT-Vektor `CVFI1_Sony_D.jsv`),
//! und braucht `ffmpeg`; sonst wird er übersprungen. Der MBAFF-Test erzeugt seinen Clip selbst.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_video::{Mode, Options, SliceSource, VideoError, hash_video};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("oxiframe-fieldskip-{tag}-{}", std::process::id()));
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

fn run(
    data: &[u8],
    seconds: f64,
    mode: Mode,
    part: Option<(u32, u32)>,
) -> Result<Vec<(u64, String)>, VideoError> {
    hash_video(
        &SliceSource(data),
        &Options {
            seconds_per_hash: seconds,
            mode,
            part,
        },
    )
    .map(|r| {
        r.frames
            .iter()
            .map(|f| (f.frame, format!("{:?}", f.hash)))
            .collect()
    })
}

fn reason(e: &VideoError) -> &str {
    match e {
        VideoError::Unsupported(r, _) => r,
        _ => "",
    }
}

#[test]
fn mbaff_stays_skippable() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("mbaff");
    let out = dir.0.join("mbaff.mp4");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=160x96:r=25:d=3",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-bf",
        "2",
        "-flags",
        "+ildct+ilme",
        "-x264-params",
        "tff=1:keyint=40",
        out.to_str().unwrap(),
    ]);
    let data = std::fs::read(&out).unwrap();
    let full = run(&data, 0.2, Mode::Full, None).unwrap();
    assert!(full.len() > 4);
    assert_eq!(run(&data, 0.2, Mode::SkipNonRef, None).unwrap(), full);
    let mut parts = Vec::new();
    for k in 0..3 {
        parts.extend(run(&data, 0.2, Mode::Full, Some((k, 3))).unwrap());
    }
    assert_eq!(parts, full);
}

#[test]
fn field_pictures_rejected_before_decoding() {
    let Some(vector) = std::env::var_os("OXIFRAME_PAFF_VECTOR").map(PathBuf::from) else {
        eprintln!("OXIFRAME_PAFF_VECTOR nicht gesetzt: Test übersprungen");
        return;
    };
    if !have_ffmpeg() || !Path::new(&vector).exists() {
        return;
    }
    let dir = TempDir::new("paff");
    for ext in ["mp4", "mkv"] {
        let out = dir.0.join(format!("field.{ext}"));
        ffmpeg(&[
            "-i",
            vector.to_str().unwrap(),
            "-c",
            "copy",
            out.to_str().unwrap(),
        ]);
        let data = std::fs::read(&out).unwrap();
        // Voll-Modus: weiter ein Ergebnis (bitgleich zur CLI, geprüft in der Release-Messung).
        assert!(!run(&data, 0.2, Mode::Full, None).unwrap().is_empty());
        let skip = run(&data, 0.2, Mode::SkipNonRef, None).unwrap_err();
        assert_eq!(reason(&skip), "skip_field_pictures", "{skip}");
        let part = run(&data, 0.2, Mode::Full, Some((0, 2))).unwrap_err();
        assert_eq!(reason(&part), "skip_field_pictures", "{part}");
    }
}
