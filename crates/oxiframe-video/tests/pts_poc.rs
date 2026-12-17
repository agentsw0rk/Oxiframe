//! Überspringen und Teile leiten die Bildnummer aus dem Rang der Pakete nach PTS ab. Das stimmt nur, wenn
//! die PTS die Anzeigereihenfolge abbilden. Ein Strom mit B-Bildern, den `ffmpeg -c copy` mit PTS == DTS
//! ablegt (keine Umordnung in der Pakettabelle), lieferte im Überspring-Modus stumm falsche Hashes: die
//! übersprungenen B-Bilder fehlen in der Ausgabe, I/P kommen in Dekodierreihenfolge, also fällt nichts auf.
//! `check_rank_based` vergleicht deshalb vorab die POC (H.264) bzw. die Ausgabereihenfolge des Dekoders
//! (MPEG-2) mit den PTS und lehnt mit `unsupported:pts_poc_mismatch` ab. Der Voll-Modus bleibt unberührt
//! (er lehnt solche Ströme selbst mit `pts_not_monotonic` ab); Ströme mit richtigen PTS bleiben bitgleich.
//!
//! Die Clips erzeugt der Test mit `ffmpeg` selbst (fehlt es, wird er übersprungen). Der JVT-Vektor-Test läuft nur,
//! wenn `OXIFRAME_POC_VECTOR` auf einen H.264-Rohstrom mit B-Bildern zeigt (z. B. `CVSE3_Sony_H.jsv`).

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_video::{Mode, Options, SliceSource, VideoError, hash_video};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("oxiframe-ptspoc-{tag}-{}", std::process::id()));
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

const SRC: &str = "testsrc2=s=160x96:r=25:d=8";

/// Erzeugt `name` in `dir` aus dem Testbild mit den Kodierer-Argumenten `enc`.
fn encode(dir: &TempDir, name: &str, enc: &[&str]) -> PathBuf {
    let out = dir.0.join(name);
    let mut args = vec!["-f", "lavfi", "-i", SRC];
    args.extend_from_slice(enc);
    args.push(out.to_str().unwrap());
    ffmpeg(&args);
    out
}

/// Kopiert `src` nach `name` mit `PTS = DTS` (wie ein Muxer, der die Umordnung nicht kennt).
fn remux_pts_eq_dts(dir: &TempDir, src: &Path, name: &str) -> PathBuf {
    let out = dir.0.join(name);
    ffmpeg(&[
        "-i",
        src.to_str().unwrap(),
        "-c",
        "copy",
        "-bsf:v",
        "setts=pts=DTS",
        out.to_str().unwrap(),
    ]);
    out
}

/// Skip und Teile müssen bitgleich zum Voll-Modus sein (der bitgleich zur CLI ist).
fn assert_skippable(data: &[u8]) {
    for seconds in [0.2, 1.0] {
        let full = run(data, seconds, Mode::Full, None).unwrap();
        assert!(full.len() > 2, "zu wenige Hashes bei {seconds}");
        assert_eq!(run(data, seconds, Mode::SkipNonRef, None).unwrap(), full);
        let mut parts = Vec::new();
        for k in 0..3 {
            parts.extend(run(data, seconds, Mode::Full, Some((k, 3))).unwrap());
        }
        assert_eq!(parts, full);
        let mut parts = Vec::new();
        for k in 0..3 {
            parts.extend(run(data, seconds, Mode::SkipNonRef, Some((k, 3))).unwrap());
        }
        assert_eq!(parts, full);
    }
}

fn assert_mismatch(data: &[u8]) {
    // Voll-Modus: weiter die alte, benannte Ablehnung.
    let full = run(data, 0.2, Mode::Full, None).unwrap_err();
    assert_eq!(reason(&full), "pts_not_monotonic", "{full}");
    for seconds in [0.2, 1.0] {
        let skip = run(data, seconds, Mode::SkipNonRef, None).unwrap_err();
        assert_eq!(reason(&skip), "pts_poc_mismatch", "{skip}");
        let part = run(data, seconds, Mode::Full, Some((0, 2))).unwrap_err();
        assert_eq!(reason(&part), "pts_poc_mismatch", "{part}");
    }
}

const X264: [&str; 6] = ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "50"];

#[test]
fn h264_b_frames_pts_eq_dts_rejected() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("h264eq");
    let mut enc = X264.to_vec();
    enc.extend(["-bf", "3", "-b_strategy", "2"]);
    let good = encode(&dir, "b3.mkv", &enc);
    for ext in ["mkv", "mp4"] {
        let bad = remux_pts_eq_dts(&dir, &good, &format!("b3dts.{ext}"));
        assert_mismatch(&std::fs::read(&bad).unwrap());
    }
}

#[test]
fn h264_b_frames_with_correct_pts_stay_bitexact() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("h264ok");
    let cases: [(&str, &[&str]); 3] = [
        ("b3.mp4", &["-bf", "3", "-b_strategy", "2"]),
        ("b3.mkv", &["-bf", "3", "-b_strategy", "2"]),
        // Open GOP: führende B-Bilder nach einem I-Bild ohne IDR (keine Epochengrenze).
        (
            "open.mp4",
            &[
                "-bf",
                "3",
                "-x264-params",
                "open-gop=1:keyint=50:min-keyint=25",
            ],
        ),
    ];
    for (name, extra) in cases {
        let mut enc = X264.to_vec();
        enc.extend(extra);
        let path = encode(&dir, name, &enc);
        assert_skippable(&std::fs::read(&path).unwrap());
    }
}

#[test]
fn h264_low_delay_stays_skippable() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("h264ld");
    for (name, extra) in [
        ("bf0.mp4", vec!["-bf", "0"]),
        ("zl.mp4", vec!["-tune", "zerolatency"]),
    ] {
        let mut enc = X264.to_vec();
        enc.extend(extra);
        let path = encode(&dir, name, &enc);
        assert_skippable(&std::fs::read(&path).unwrap());
    }
}

#[test]
fn mpeg2_b_frames_pts_eq_dts_rejected_correct_pts_kept() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("mpeg2");
    let good = encode(
        &dir,
        "m2.mkv",
        &["-c:v", "mpeg2video", "-bf", "2", "-g", "12"],
    );
    assert_skippable(&std::fs::read(&good).unwrap());
    let bad = remux_pts_eq_dts(&dir, &good, "m2dts.mkv");
    assert_mismatch(&std::fs::read(&bad).unwrap());
}

#[test]
fn jvt_vector_remux_rejected() {
    let Some(vector) = std::env::var_os("OXIFRAME_POC_VECTOR").map(PathBuf::from) else {
        eprintln!("OXIFRAME_POC_VECTOR nicht gesetzt: Test übersprungen");
        return;
    };
    if !have_ffmpeg() || !vector.exists() {
        return;
    }
    let dir = TempDir::new("jvt");
    let out = dir.0.join("v.mp4");
    ffmpeg(&[
        "-i",
        vector.to_str().unwrap(),
        "-c",
        "copy",
        out.to_str().unwrap(),
    ]);
    let data = std::fs::read(&out).unwrap();
    let full = run(&data, 0.2, Mode::Full, None).unwrap_err();
    assert_eq!(reason(&full), "pts_not_monotonic", "{full}");
    let skip = run(&data, 0.2, Mode::SkipNonRef, None).unwrap_err();
    assert_eq!(reason(&skip), "pts_poc_mismatch", "{skip}");
    let part = run(&data, 0.2, Mode::Full, Some((0, 2))).unwrap_err();
    assert_eq!(reason(&part), "pts_poc_mismatch", "{part}");
}

#[test]
fn hevc_b_frames_pts_eq_dts_rejected_correct_pts_kept() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("hevc");
    let good = encode(
        &dir,
        "h5.mkv",
        &[
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p",
            "-x265-params",
            "bframes=3:keyint=50:log-level=error",
        ],
    );
    assert_skippable(&std::fs::read(&good).unwrap());
    let bad = remux_pts_eq_dts(&dir, &good, "h5dts.mkv");
    assert_mismatch(&std::fs::read(&bad).unwrap());
}
