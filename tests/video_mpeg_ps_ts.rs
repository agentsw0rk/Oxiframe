//! Etappe 3, Punkte 2 und 3: MPEG-2-Video in MPEG-Programmstrom (`.vob`/`.mpg`) und
//! Transportstrom (`.ts`/`.m2ts`). Die Hash-Liste von `oxiframe-video` muss Zeichen für Zeichen gleich
//! der von `oxiframe hash` sein (voll, Überspring-Modus, 3 Teile), solange der Fall freigegeben ist;
//! alles andere wird mit benanntem Fehler abgelehnt (keine stummen Fehlhashes).
//!
//! Die Clips erzeugt `ffmpeg` zur Laufzeit (320x240, 4 s); ohne `ffmpeg`/`ffprobe` überspringt sich
//! jeder Test.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_ffmpeg_ref::hash_video;
use oxiframe_ffmpeg_ref::ingest::Sampling;
use oxiframe_video::{ByteSource, FileSource, Mode, Options, SliceSource};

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
        let dir = std::env::temp_dir().join(format!("oxiframe-pst-{tag}-{}", std::process::id()));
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

/// MPEG-2 aus `testsrc2` (mit Rauschen) direkt in das Containerformat `format`.
fn make(dir: &Path, name: &str, format: &str, rate: &str, vf: &str, args: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let src = format!("testsrc2=s=320x240:r={rate}:d=4");
    let mut all = vec![
        "-f",
        "lavfi",
        "-i",
        &src,
        "-vf",
        vf,
        "-c:v",
        "mpeg2video",
        "-pix_fmt",
        "yuv420p",
        "-b:v",
        "2M",
        "-an",
    ];
    all.extend_from_slice(args);
    all.extend_from_slice(&["-f", format, out.to_str().unwrap()]);
    ffmpeg(&all);
    out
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

fn options(sph: f64, mode: Mode, part: Option<(u32, u32)>) -> Options {
    Options {
        seconds_per_hash: sph,
        mode,
        part,
    }
}

fn name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

fn assert_equal(path: &Path, steps: &[f64]) {
    let src = FileSource::open(path).unwrap();
    for &sph in steps {
        let expected = cli(path, sph);
        for mode in [Mode::Full, Mode::SkipNonRef] {
            let r = oxiframe_video::hash_video(&src, &options(sph, mode, None))
                .unwrap_or_else(|e| panic!("{} sph={sph} {mode:?}: {e}", name(path)));
            assert_eq!(
                serde_json::to_string(&r.frames).unwrap(),
                expected,
                "{} sph={sph} {mode:?}",
                name(path)
            );
        }
    }
    let sph = steps[0];
    let expected = cli(path, sph);
    for mode in [Mode::Full, Mode::SkipNonRef] {
        let mut all = Vec::new();
        for k in 0..3 {
            let report = oxiframe_video::hash_video(&src, &options(sph, mode, Some((k, 3))))
                .unwrap_or_else(|e| panic!("{} Teil {k}: {e}", name(path)));
            all.extend(report.frames);
        }
        assert_eq!(
            serde_json::to_string(&all).unwrap(),
            expected,
            "{} Teile {mode:?}",
            name(path)
        );
    }
    // Gespeicherter Index: gleiche Bytes wie die CLI (voll, skip, 4 Teile), Index deterministisch.
    let index =
        oxiframe_video::index::create(&src).unwrap_or_else(|e| panic!("{} Index: {e}", name(path)));
    assert_eq!(
        index,
        oxiframe_video::index::create(&src).unwrap(),
        "{} Index nicht deterministisch",
        name(path)
    );
    for &sph in steps {
        let expected = cli(path, sph);
        for mode in [Mode::Full, Mode::SkipNonRef] {
            let r = oxiframe_video::hash_video_indexed(&src, &index, &options(sph, mode, None))
                .unwrap_or_else(|e| panic!("{} Index sph={sph} {mode:?}: {e}", name(path)));
            assert_eq!(
                serde_json::to_string(&r.frames).unwrap(),
                expected,
                "{} Index sph={sph} {mode:?}",
                name(path)
            );
            let mut all = Vec::new();
            for k in 0..4 {
                let report = oxiframe_video::hash_video_indexed(
                    &src,
                    &index,
                    &options(sph, mode, Some((k, 4))),
                )
                .unwrap_or_else(|e| panic!("{} Index Teil {k}: {e}", name(path)));
                all.extend(report.frames);
            }
            assert_eq!(
                serde_json::to_string(&all).unwrap(),
                expected,
                "{} Index Teile {mode:?} sph={sph}",
                name(path)
            );
        }
    }
}

#[track_caller]
fn rejection(data: &[u8]) -> String {
    let mut errors = Vec::new();
    for mode in [Mode::Full, Mode::SkipNonRef] {
        let e = oxiframe_video::hash_video(&SliceSource(data), &options(0.2, mode, None))
            .err()
            .expect("keine Ablehnung");
        errors.push(e.to_string());
    }
    assert_eq!(errors[0], errors[1]);
    errors.remove(0)
}

const NOISE: &str = "noise=alls=30:allf=t+u";
const ILACE: &str = "noise=alls=30:allf=t+u,tinterlace=interleave_top";
const ILACE_FLAGS: [&str; 6] = ["-flags", "+ildct+ilme", "-top", "1", "-g", "12"];

#[test]
fn program_stream_and_transport_stream() {
    if !have() {
        return;
    }
    let dir = TempDir::new("eq");
    let d = &dir.0;
    for (container, ext) in [("vob", "vob"), ("mpegts", "ts")] {
        let cases: Vec<(&str, &str, &str, Vec<&str>)> = vec![
            ("bf2", "25", NOISE, vec!["-g", "12", "-bf", "2"]),
            ("bf0", "25", NOISE, vec!["-g", "12", "-bf", "0"]),
            ("intra", "25", NOISE, vec!["-g", "1"]),
            (
                "cgop",
                "25",
                NOISE,
                vec![
                    "-g",
                    "12",
                    "-bf",
                    "2",
                    "-flags",
                    "+cgop",
                    "-sc_threshold",
                    "1000000000",
                ],
            ),
            ("ntsc", "30000/1001", NOISE, vec!["-g", "15", "-bf", "2"]),
            ("tff", "50", ILACE, {
                let mut v = vec!["-bf", "2"];
                v.extend_from_slice(&ILACE_FLAGS);
                v
            }),
        ];
        for (n, rate, vf, args) in cases {
            let clip = make(d, &format!("{n}.{ext}"), container, rate, vf, &args);
            assert_equal(&clip, &[0.0, 1.0]);
        }
    }
}

#[test]
fn open_gop_at_the_start_and_other_streams() {
    if !have() {
        return;
    }
    let dir = TempDir::new("open");
    let d = &dir.0;
    let mkv = make(
        d,
        "src.mkv",
        "matroska",
        "25",
        NOISE,
        &["-g", "12", "-bf", "2"],
    );
    for (container, ext) in [("vob", "vob"), ("mpegts", "ts")] {
        // Ab dem zweiten I-Bild geschnitten (führende B-Bilder ohne Vorwärtsreferenz).
        let out = d.join(format!("cut.{ext}"));
        ffmpeg(&[
            "-ss",
            "1",
            "-i",
            mkv.to_str().unwrap(),
            "-c",
            "copy",
            "-avoid_negative_ts",
            "make_zero",
            "-f",
            container,
            out.to_str().unwrap(),
        ]);
        assert_equal(&out, &[0.0, 1.0]);
        // Mit Audio- und Untertitelspur daneben.
        let av = d.join(format!("av.{ext}"));
        ffmpeg(&[
            "-i",
            mkv.to_str().unwrap(),
            "-f",
            "lavfi",
            "-t",
            "4",
            "-i",
            "sine=f=440:r=48000",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:v",
            "copy",
            "-c:a",
            "mp2",
            "-f",
            container,
            av.to_str().unwrap(),
        ]);
        assert_equal(&av, &[0.0]);
    }
    // M2TS (192-Byte-Pakete).
    let m2ts = d.join("a.m2ts");
    ffmpeg(&[
        "-i",
        mkv.to_str().unwrap(),
        "-c",
        "copy",
        "-f",
        "mpegts",
        "-mpegts_m2ts_mode",
        "1",
        m2ts.to_str().unwrap(),
    ]);
    assert_equal(&m2ts, &[0.0, 1.0]);
}

/// Ersetzt die PTS/DTS in allen PES-Köpfen des Programmstroms (Stream-ID `0xE0`) durch `f(pts)`.
fn patch_ps_times(data: &mut [u8], mut f: impl FnMut(i64) -> i64) {
    fn put(b: &mut [u8], marker: u8, v: i64) {
        b[0] = marker | (((v >> 30) & 7) as u8) << 1 | 1;
        b[1] = (v >> 22) as u8;
        b[2] = (((v >> 15) & 0x7f) as u8) << 1 | 1;
        b[3] = (v >> 7) as u8;
        b[4] = ((v & 0x7f) as u8) << 1 | 1;
    }
    let mut i = 0;
    while i + 20 < data.len() {
        if data[i..i + 4] == [0, 0, 1, 0xE0] && data[i + 6] >> 6 == 2 {
            let flags = data[i + 7] >> 6;
            if flags >= 2 {
                let p = i + 9;
                let pts = oxiframe_video::mpegps::read_ts(&data[p..p + 5]);
                put(
                    &mut data[p..p + 5],
                    if flags == 3 { 0x30 } else { 0x20 },
                    f(pts),
                );
                if flags == 3 {
                    let dts = oxiframe_video::mpegps::read_ts(&data[p + 5..p + 10]);
                    put(&mut data[p + 5..p + 10], 0x10, f(dts));
                }
            }
        }
        i += 1;
    }
}

#[test]
fn rejected_cases_are_named() {
    if !have() {
        return;
    }
    let dir = TempDir::new("reject");
    let d = &dir.0;
    let vob = make(d, "a.vob", "vob", "25", NOISE, &["-g", "12", "-bf", "2"]);
    let data = std::fs::read(&vob).unwrap();
    // Gleichmäßig verschobene Zeiten sind gleich (Zeitversatz wird abgezogen), aber ein Überlauf der
    // 33 Bit mitten im Strom bricht das Raster.
    let mut wrapped = data.clone();
    patch_ps_times(&mut wrapped, |t| (t + (1 << 33) - 90_000) & ((1 << 33) - 1));
    let e = rejection(&wrapped);
    assert!(e.starts_with("unsupported:"), "{e}");
    // Eine PTS, die nicht aufs Raster fällt.
    let mut jitter = data.clone();
    patch_ps_times(&mut jitter, |t| t + 7 * i64::from((t / 3600) % 5 == 2));
    let e = rejection(&jitter);
    assert!(e.starts_with("unsupported:"), "{e}");
    // MPEG-1-Systemstrom.
    let mpeg1 = make(d, "m1.mpg", "mpeg", "25", NOISE, &["-c:v", "mpeg1video"]);
    let e = rejection(&std::fs::read(&mpeg1).unwrap());
    assert!(e.starts_with("unsupported:ps_mpeg1_system"), "{e}");
    // Datei über der Grenze für den Durchlauf.
    struct Big(Vec<u8>);
    impl ByteSource for Big {
        fn len(&self) -> u64 {
            oxiframe_video::pes::MAX_SCAN + 1
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, String> {
            let start = offset as usize;
            if start >= self.0.len() {
                buf.fill(0);
                return Ok(buf.len());
            }
            let n = buf.len().min(self.0.len() - start);
            buf[..n].copy_from_slice(&self.0[start..start + n]);
            Ok(n)
        }
    }
    let e = oxiframe_video::hash_video(&Big(data.clone()), &options(1.0, Mode::Full, None))
        .err()
        .unwrap()
        .to_string();
    assert!(e.starts_with("unsupported:scan_size"), "{e}");
    assert!(
        e.contains("Index"),
        "Ablehnung weist nicht auf den Index hin: {e}"
    );
    // Transportstrom mit HEVC: erster Videostrom ist nicht MPEG-2 (H.264 ist seit Etappe 6 freigegeben, `video_h264_ts.rs`).
    let ts = d.join("hevc.ts");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x240:r=25:d=2",
        "-c:v",
        "libx265",
        "-f",
        "mpegts",
        ts.to_str().unwrap(),
    ]);
    let e = rejection(&std::fs::read(&ts).unwrap());
    assert!(e.starts_with("unsupported:codec"), "{e}");
    // Beschädigter Transportstrom: Sync verloren.
    let mpegts = make(d, "a.ts", "mpegts", "25", NOISE, &["-g", "12", "-bf", "2"]);
    let mut bad = std::fs::read(&mpegts).unwrap();
    bad[188 * 400] = 0;
    let e = rejection(&bad);
    assert!(e.starts_with("invalid:"), "{e}");
    // Continuity-Counter-Sprung (ein Paket der Video-PID fehlt).
    let mut gap = std::fs::read(&mpegts).unwrap();
    let pid_of = |p: &[u8]| u16::from(p[1] & 0x1f) << 8 | u16::from(p[2]);
    let video = (0..gap.len() / 188)
        .find(|&k| gap[k * 188 + 1] & 0x40 != 0 && gap[k * 188 + 4..k * 188 + 8] == [0, 0, 1, 0xE0])
        .map(|k| pid_of(&gap[k * 188..]))
        .unwrap();
    let k = (200..gap.len() / 188)
        .find(|&k| pid_of(&gap[k * 188..]) == video && gap[k * 188 + 1] & 0x40 == 0)
        .unwrap();
    gap.drain(k * 188..(k + 1) * 188);
    let e = rejection(&gap);
    assert!(e.starts_with("invalid:"), "{e}");
}
