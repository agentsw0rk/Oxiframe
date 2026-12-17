//! MPEG-2 in der reinen Rust-Videokette (Etappe 1b): Hash-Liste der Pipeline auf einem
//! elementaren MPEG-2-Strom (Pakete = Zugriffseinheiten, Zeit = Anzeigeindex/25) muss Zeichen für
//! Zeichen gleich der Liste von `oxiframe hash` auf der MXF-Datei desselben Stroms sein
//! (ffmpeg `-cpuflags 0`). Der MXF-Demuxer ist nicht beteiligt: die Pakete kommen aus
//! `mpeg2::track_from_es`. Geprüft: Voll- und Überspring-Modus, Teile, 4:2:2 und 4:2:0, Halbbild-
//! Reihenfolge, nur I-Bilder, ohne B-Bilder, geschlossene GOPs, mit und ohne Farbangabe und ein
//! Strom, der in einer offenen GOP beginnt (führende B-Bilder ohne Referenz).
//!
//! Die Clips erzeugt `ffmpeg` zur Laufzeit; ohne `ffmpeg` überspringt sich der Test. Mit
//! `VIDEO_MPEG2_CLIPS=<Verzeichnis mit *.mxf und *.m2v>` laufen zusätzlich die großen Clips der Studie.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_ffmpeg_ref::hash_video;
use oxiframe_ffmpeg_ref::ingest::Sampling;
use oxiframe_video::mpeg2::{track_from_es, track_from_source};
use oxiframe_video::pipeline::hash_track;
use oxiframe_video::{Mode, Options, SliceSource};

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

struct TempDir(PathBuf);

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

/// Kodiert `testsrc2` mit `mpeg2video` und liefert (MXF-Datei, Elementarstrom).
fn encode(dir: &Path, name: &str, args: &[&str]) -> (PathBuf, PathBuf) {
    let mxf = dir.join(format!("{name}.mxf"));
    let mut all = vec!["-f", "lavfi", "-i", "testsrc2=s=320x240:r=25:d=6"];
    all.extend_from_slice(args);
    all.extend_from_slice(&["-an", "-f", "mxf", mxf.to_str().unwrap()]);
    ffmpeg(&all);
    let es = dir.join(format!("{name}.m2v"));
    extract_es(&mxf, &es);
    (mxf, es)
}

fn extract_es(mxf: &Path, es: &Path) {
    ffmpeg(&[
        "-i",
        mxf.to_str().unwrap(),
        "-map",
        "0:v:0",
        "-c",
        "copy",
        "-f",
        "mpeg2video",
        es.to_str().unwrap(),
    ]);
}

fn cli(path: &Path, seconds_per_hash: f64) -> String {
    let frames = hash_video(
        path,
        Sampling {
            seconds_per_hash,
            downsample: None,
        },
    )
    .unwrap();
    serde_json::to_string(&frames).unwrap()
}

fn rust(
    es: &[u8],
    seconds_per_hash: f64,
    mode: Mode,
    part: Option<(u32, u32)>,
) -> Result<String, String> {
    let track = track_from_es(es, Some((25, 1))).map_err(|e| e.to_string())?;
    hash_track(
        &SliceSource(es),
        &track,
        &Options {
            seconds_per_hash,
            mode,
            part,
        },
    )
    .map(|r| serde_json::to_string(&r.frames).unwrap())
    .map_err(|e| e.to_string())
}

/// Vergleicht Voll, Überspring-Modus und die Teile mit der CLI. Rückgabe: Zahl der Hash-Einträge.
fn check(mxf: &Path, es_path: &Path, sphs: &[f64], skip_may_fail: bool) {
    let es = std::fs::read(es_path).unwrap();
    // Die stückweise lesende Zerlegung (WASM) muss dieselbe Pakettabelle ergeben.
    assert_eq!(
        track_from_source(&SliceSource(&es), Some((25, 1)))
            .unwrap()
            .samples,
        track_from_es(&es, Some((25, 1))).unwrap().samples,
        "{es_path:?}: Pakettabelle"
    );
    for &sph in sphs {
        let expected = cli(mxf, sph);
        let name = mxf.file_name().unwrap().to_string_lossy();
        assert_eq!(
            rust(&es, sph, Mode::Full, None).unwrap(),
            expected,
            "{name} sph={sph} voll"
        );
        let skip = rust(&es, sph, Mode::SkipNonRef, None);
        match skip {
            Ok(s) => assert_eq!(s, expected, "{name} sph={sph} skip"),
            Err(e) if skip_may_fail => eprintln!("{name} sph={sph}: skip meldet {e}"),
            Err(e) => panic!("{name} sph={sph}: skip meldet {e}"),
        }
        // Teile hintereinander = ganze Liste (nur ohne verworfene führende Bilder).
        if !skip_may_fail {
            for mode in [Mode::Full, Mode::SkipNonRef] {
                let mut joined: Vec<serde_json::Value> = Vec::new();
                for k in 0..3 {
                    let part = rust(&es, sph, mode, Some((k, 3))).unwrap();
                    joined.extend(serde_json::from_str::<Vec<serde_json::Value>>(&part).unwrap());
                }
                assert_eq!(
                    joined,
                    serde_json::from_str::<Vec<serde_json::Value>>(&expected).unwrap(),
                    "{name} sph={sph} {mode:?} in 3 Teilen"
                );
            }
        }
    }
}

const COLOR: [&str; 6] = [
    "-colorspace",
    "bt709",
    "-color_primaries",
    "bt709",
    "-color_trc",
    "bt709",
];

fn mpeg2(extra: &[&'static str]) -> Vec<&'static str> {
    let mut v = vec![
        "-c:v",
        "mpeg2video",
        "-b:v",
        "6M",
        "-qmin",
        "1",
        "-qmax",
        "20",
        "-flags",
        "+ildct+ilme",
    ];
    v.extend_from_slice(extra);
    v
}

#[test]
fn rust_mpeg2_chain_equals_cli() {
    if !have("ffmpeg") || !have("ffprobe") {
        eprintln!("ffmpeg/ffprobe fehlen: Test übersprungen");
        return;
    }
    let dir =
        TempDir(std::env::temp_dir().join(format!("oxiframe-video-mpeg2-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let d = &dir.0;
    let hd = |extra: &[&'static str]| {
        let mut v = mpeg2(&["-pix_fmt", "yuv422p", "-profile:v", "0", "-level:v", "2"]);
        v.extend_from_slice(extra);
        v
    };
    let with = |a: &[&'static str], b: &[&'static str]| {
        let mut v = a.to_vec();
        v.extend_from_slice(b);
        v
    };
    let all = [1.0, 0.2, 0.0];
    // 4:2:2, TFF, Long GOP (N=12, M=3), BT.709 aus dem Strom (Sequence Display Extension).
    let (m, e) = encode(
        d,
        "long",
        &hd(&with(&["-g", "12", "-bf", "2", "-top", "1"], &COLOR)),
    );
    check(&m, &e, &all, false);
    // Ohne Farbangabe: swscale rechnet mit BT.601.
    let (m, e) = encode(d, "nocolor", &hd(&["-g", "12", "-bf", "2", "-top", "1"]));
    check(&m, &e, &[0.2], false);
    // BFF.
    let (m, e) = encode(
        d,
        "bff",
        &hd(&with(&["-g", "12", "-bf", "2", "-top", "0"], &COLOR)),
    );
    check(&m, &e, &[0.2], false);
    // Nur I-Bilder, ohne B-Bilder, geschlossene GOPs.
    let (m, e) = encode(d, "intra", &hd(&["-g", "1", "-bf", "0"]));
    check(&m, &e, &[0.2], false);
    let (m, e) = encode(d, "nob", &hd(&["-g", "12", "-bf", "0"]));
    check(&m, &e, &[0.2], false);
    let (m, e) = encode(
        d,
        "cgop",
        &hd(&[
            "-g",
            "12",
            "-bf",
            "2",
            "-flags",
            "+cgop",
            "-sc_threshold",
            "1000000000",
        ]),
    );
    check(&m, &e, &[0.2], false);
    // 4:2:0 (Main Profile), progressiv und mit Feld-DCT.
    let (m, e) = encode(
        d,
        "main",
        &mpeg2(&["-pix_fmt", "yuv420p", "-g", "12", "-bf", "2"]),
    );
    check(&m, &e, &[0.2], false);
    // Beginn in einer offenen GOP: Strom ab dem zweiten Sequenzkopf; die B-Bilder vor dem ersten
    // I-Bild haben keine Referenz und fehlen bei ffmpeg in der Ausgabe.
    let (_, e) = encode(d, "open_src", &hd(&["-g", "12", "-bf", "2"]));
    let es = std::fs::read(&e).unwrap();
    let seq: Vec<usize> = es
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == [0, 0, 1, 0xB3])
        .map(|(i, _)| i)
        .collect();
    assert!(seq.len() >= 3, "zu wenige Sequenzköpfe");
    let cut_es = d.join("open.m2v");
    std::fs::write(&cut_es, &es[seq[1]..]).unwrap();
    let cut_mxf = d.join("open.mxf");
    ffmpeg(&[
        "-framerate",
        "25",
        "-i",
        cut_es.to_str().unwrap(),
        "-c",
        "copy",
        "-f",
        "mxf",
        cut_mxf.to_str().unwrap(),
    ]);
    check(&cut_mxf, &cut_es, &[0.0], false);

    if let Ok(clips) = std::env::var("VIDEO_MPEG2_CLIPS") {
        for name in ["xd10", "xd_g1", "xd_bf0", "xd_cgop", "xd_bff", "xd_nocol"] {
            let (m, e) = (
                Path::new(&clips).join(format!("{name}.mxf")),
                Path::new(&clips).join(format!("{name}.m2v")),
            );
            check(&m, &e, &[0.0, 1.0], false);
        }
    }
}
