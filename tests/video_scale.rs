//! Plan-Variante B (`docs/plan-ohne-ffmpeg.md` 1.3): die Skalierung der Videokette (`crates/oxiframe-video/src/scale.rs`)
//! gegen die CLI (`oxiframe hash` mit `--downsample`, ffmpeg 8.1.2 mit `-cpuflags 0`, `scale=W:H:flags=lanczos,format=rgb24`):
//!
//! 1. jedes skalierte Bild als RGB24 Byte für Byte gegen ffmpeg (`hash_track_with_frames_scaled`),
//! 2. die Hash-Liste gleich der CLI: voll, Überspring-Modus (sph 1,0 und 0,2) und in 3 Teilen.
//!
//! Quellen: H.264 4:2:0, 4:2:2 und 10 Bit, ungerade Größen (Container), Drehung, Beschnitt, Farbmarken, HD und UHD.
//! Zielgrößen: `--downsample N` (16 bis 512), Embeddings (224), nicht quadratisch, Vergrößern. Dazu die benannten
//! Ablehnungen (`unsupported:scale_*`). Die Clips erzeugt `ffmpeg` zur Laufzeit; ohne `ffmpeg`/`ffprobe` überspringt sich
//! jeder Test. Mit `OXIFRAME_SCALE_DIR=<Ordner>` bleiben die Clips liegen.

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

struct TempDir(PathBuf, bool);

impl TempDir {
    fn new(tag: &str) -> Self {
        let (dir, keep) = match std::env::var_os("OXIFRAME_SCALE_DIR") {
            Some(base) => (PathBuf::from(base).join(tag), true),
            None => (
                std::env::temp_dir().join(format!("oxiframe-scale-{tag}-{}", std::process::id())),
                false,
            ),
        };
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir, keep)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if !self.1 {
            let _ = std::fs::remove_dir_all(&self.0);
        }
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

/// Clip aus `testsrc2` (`secs` Sekunden, 25 Bilder/s) mit Rauschen, x264, B-Bildern und den Optionen `args`.
fn make(dir: &Path, name: &str, size: &str, secs: u32, args: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let src = format!("testsrc2=s={size}:r=25:d={secs}");
    let mut all = vec![
        "-f",
        "lavfi",
        "-i",
        &src,
        "-vf",
        "noise=alls=40:allf=t+u",
        "-c:v",
        "libx264",
        "-bf",
        "2",
        "-preset",
        "ultrafast",
    ];
    all.extend_from_slice(args);
    all.push(out.to_str().unwrap());
    ffmpeg(&all);
    out
}

fn remux(dir: &Path, input: &Path, name: &str, pre: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let mut all: Vec<&str> = pre.to_vec();
    all.extend_from_slice(&["-i", input.to_str().unwrap(), "-c", "copy"]);
    all.push(out.to_str().unwrap());
    ffmpeg(&all);
    out
}

fn name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

fn be32(d: &[u8], p: usize) -> usize {
    u32::from_be_bytes(d[p..p + 4].try_into().unwrap()) as usize
}

fn find_box(d: &[u8], mut p: usize, end: usize, kind: &[u8; 4]) -> usize {
    while p + 8 <= end {
        if &d[p + 4..p + 8] == kind {
            return p;
        }
        p += be32(d, p);
    }
    panic!("Box {} fehlt", String::from_utf8_lossy(kind));
}

fn box_path(d: &[u8], path: &[&[u8; 4]]) -> Vec<usize> {
    let (mut start, mut end) = (0, d.len());
    let mut out = Vec::new();
    for kind in path {
        let p = find_box(d, start, end, kind);
        out.push(p);
        (start, end) = (p + 8, p + be32(d, p));
    }
    out
}

/// Setzt Breite und Höhe im `avc1`-Eintrag (`stsd`).
fn patch_stsd_size(data: &[u8], width: u16, height: u16) -> Vec<u8> {
    let mut d = data.to_vec();
    let path = box_path(&d, &[b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"]);
    let stsd = *path.last().unwrap();
    let entry = find_box(&d, stsd + 16, stsd + be32(&d, stsd), b"avc1");
    d[entry + 32..entry + 34].copy_from_slice(&width.to_be_bytes());
    d[entry + 34..entry + 36].copy_from_slice(&height.to_be_bytes());
    d
}

/// `clap`-Box (Werte als Brüche) hinter den `avc1`-Eintrag; passt alle Elternboxen an.
fn insert_clap(data: &[u8], v: [(u32, u32); 4]) -> Vec<u8> {
    let mut d = data.to_vec();
    let mut path = box_path(&d, &[b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"]);
    let stsd = *path.last().unwrap();
    let entry = find_box(&d, stsd + 16, stsd + be32(&d, stsd), b"avc1");
    path.push(entry);
    let at = entry + be32(&d, entry);
    let mut clap = vec![0, 0, 0, 40];
    clap.extend(b"clap");
    for (n, den) in v {
        clap.extend(n.to_be_bytes());
        clap.extend(den.to_be_bytes());
    }
    d.splice(at..at, clap);
    for p in path {
        let size = (be32(&d, p) + 40) as u32;
        d[p..p + 4].copy_from_slice(&size.to_be_bytes());
    }
    d
}

type Target = (u32, u32);

fn cli(path: &Path, seconds_per_hash: f64, dst: Target) -> String {
    let frames = hash_video(
        path,
        Sampling {
            seconds_per_hash,
            downsample: Some(dst),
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

fn rust(path: &Path, sph: f64, mode: Mode, dst: Target) -> String {
    let src = FileSource::open(path).unwrap();
    let result = oxiframe_video::hash_video_scaled(&src, &options(sph, mode, None), Some(dst))
        .map(|r| r.frames);
    oxiframe_video::to_json(&result)
}

/// Fehlertext der Rust-Kette (Voll- und Überspring-Modus müssen gleich ablehnen).
fn rust_err(path: &Path, dst: Target) -> String {
    let src = FileSource::open(path).unwrap();
    let mut errors = Vec::new();
    for mode in [Mode::Full, Mode::SkipNonRef] {
        let e = oxiframe_video::hash_video_scaled(&src, &options(0.2, mode, None), Some(dst))
            .err()
            .unwrap_or_else(|| panic!("{path:?} {dst:?} {mode:?}: keine Ablehnung"));
        errors.push(e.to_string());
    }
    assert_eq!(errors[0], errors[1], "{path:?}");
    errors.remove(0)
}

/// Jedes Bild (`seconds_per_hash` 0) skaliert als RGB24 gegen ffmpeg mit denselben Optionen wie `src/ingest.rs`.
/// Gibt die Zahl der verglichenen Bilder zurück.
fn assert_frames_equal(dir: &Path, path: &Path, dst: Target) -> usize {
    let src = FileSource::open(path).unwrap();
    let track = oxiframe_video::demux::open(&src).unwrap();
    let mut got: Vec<(u32, u32, Vec<u8>)> = Vec::new();
    oxiframe_video::hash_track_with_frames_scaled(
        &src,
        &track,
        &options(0.0, Mode::Full, None),
        Some(dst),
        &mut |_, w, h, rgb| got.push((w, h, rgb.to_vec())),
    )
    .unwrap_or_else(|e| panic!("{} {dst:?}: {e}", name(path)));
    let raw = dir.join("ref.rgb");
    ffmpeg(&[
        "-cpuflags",
        "0",
        "-i",
        path.to_str().unwrap(),
        "-map",
        "0:v:0",
        "-fps_mode",
        "passthrough",
        "-vf",
        &format!("scale={}:{}:flags=lanczos,format=rgb24", dst.0, dst.1),
        "-f",
        "rawvideo",
        raw.to_str().unwrap(),
    ]);
    let expected = std::fs::read(&raw).unwrap();
    let _ = std::fs::remove_file(&raw);
    let total: usize = got.iter().map(|(_, _, f)| f.len()).sum();
    assert_eq!(
        total,
        expected.len(),
        "{} {dst:?}: Gesamtgröße der Bilder",
        name(path)
    );
    let mut offset = 0;
    for (n, (w, h, frame)) in got.iter().enumerate() {
        assert_eq!((*w, *h), dst, "{}: Bildgröße", name(path));
        let want = &expected[offset..offset + frame.len()];
        if frame != want {
            let first = frame.iter().zip(want).position(|(a, b)| a != b).unwrap();
            panic!(
                "{} {dst:?} Bild {n}: {} Bytes anders, erstes bei Zeile {} Spalte {}",
                name(path),
                frame.iter().zip(want).filter(|(a, b)| a != b).count(),
                first / 3 / *w as usize,
                first / 3 % *w as usize
            );
        }
        offset += frame.len();
    }
    got.len()
}

/// Hash-Liste gleich CLI: voll, Überspring-Modus (sph 1,0 und 0,2) und in 3 Teilen.
fn assert_hashes_equal(path: &Path, dst: Target) {
    for sph in [1.0, 0.2] {
        let expected = cli(path, sph, dst);
        for mode in [Mode::Full, Mode::SkipNonRef] {
            assert_eq!(
                rust(path, sph, mode, dst),
                expected,
                "{} {dst:?} sph={sph} {mode:?}",
                name(path)
            );
        }
    }
    let expected = cli(path, 1.0, dst);
    let src = FileSource::open(path).unwrap();
    for mode in [Mode::Full, Mode::SkipNonRef] {
        let mut all = Vec::new();
        for k in 0..3 {
            let report = oxiframe_video::hash_video_scaled(
                &src,
                &options(1.0, mode, Some((k, 3))),
                Some(dst),
            )
            .unwrap_or_else(|e| panic!("{} {dst:?} Teil {k}: {e}", name(path)));
            all.extend(report.frames);
        }
        assert_eq!(
            serde_json::to_string(&all).unwrap(),
            expected,
            "{} {dst:?} Teile {mode:?}",
            name(path)
        );
    }
}

/// Bilder (alle Ziele) und Hashes (`hash_targets`) für einen Clip.
fn assert_clip(dir: &Path, clip: &Path, targets: &[Target], hash_targets: &[Target]) {
    for &dst in targets {
        assert!(
            assert_frames_equal(dir, clip, dst) >= 4,
            "{}: zu wenige Bilder",
            name(clip)
        );
    }
    for &dst in hash_targets {
        assert_hashes_equal(clip, dst);
    }
}

const SQUARE: [Target; 6] = [
    (16, 16),
    (32, 32),
    (64, 64),
    (128, 128),
    (224, 224),
    (512, 512),
];

#[test]
fn h264_420_sources_and_targets() {
    if !have() {
        return;
    }
    let t = TempDir::new("s420");
    for size in ["176x144", "320x240", "640x360"] {
        let clip = make(
            &t.0,
            &format!("s_{size}.mp4"),
            size,
            2,
            &["-pix_fmt", "yuv420p"],
        );
        let mut targets = SQUARE.to_vec();
        targets.extend([(100, 300), (51, 37), (640, 360)]);
        assert_clip(&t.0, &clip, &targets, &[(64, 64), (224, 224), (100, 300)]);
    }
    // Matroska mit denselben Paketen.
    let clip = t.0.join("s_320x240.mp4");
    let mkv = remux(&t.0, &clip, "s_320x240.mkv", &[]);
    assert_clip(&t.0, &mkv, &[(64, 64), (224, 224)], &[(128, 128)]);
}

#[test]
fn hd_sources() {
    if !have() {
        return;
    }
    let t = TempDir::new("hd");
    for (size, secs) in [("1280x720", 2), ("1920x1080", 1)] {
        let clip = make(
            &t.0,
            &format!("hd_{size}.mp4"),
            size,
            secs,
            &["-pix_fmt", "yuv420p"],
        );
        // 1920x1080 -> 16 und 32 laufen über den Zweischritt von ffmpeg (Faktor über 42).
        assert_clip(&t.0, &clip, &SQUARE, &[(16, 16), (224, 224), (32, 32)]);
    }
}

#[test]
fn pal_ntsc_and_odd_container_sizes() {
    if !have() {
        return;
    }
    let t = TempDir::new("odd");
    for (size, secs) in [("720x576", 2), ("720x480", 2), ("1280x544", 1)] {
        let clip = make(
            &t.0,
            &format!("sd_{size}.mp4"),
            size,
            secs,
            &["-pix_fmt", "yuv420p"],
        );
        assert_clip(
            &t.0,
            &clip,
            &[(64, 64), (224, 224), (16, 16)],
            &[(224, 224)],
        );
    }
    // 1280x534 (Container) aus 1280x544 (SPS), 853x479 aus 864x480, 175x143 aus 176x144, 1279x719.
    for (size, secs, odd) in [
        ("1280x544", 1, (1280u16, 534u16)),
        ("864x480", 2, (853, 479)),
        ("176x144", 2, (175, 143)),
        ("1296x720", 1, (1279, 719)),
    ] {
        let plain = make(
            &t.0,
            &format!("p_{size}.mp4"),
            size,
            secs,
            &["-pix_fmt", "yuv420p"],
        );
        let data = std::fs::read(&plain).unwrap();
        let clip = write(
            &t.0,
            &format!("o_{}x{}.mp4", odd.0, odd.1),
            &patch_stsd_size(&data, odd.0, odd.1),
        );
        assert_clip(
            &t.0,
            &clip,
            &[(16, 16), (64, 64), (224, 224), (100, 300)],
            &[(64, 64), (224, 224)],
        );
    }
}

#[test]
fn yuv422_and_10_bit() {
    if !have() {
        return;
    }
    let t = TempDir::new("fmt");
    for pix in ["yuv422p", "yuv420p10le", "yuv422p10le"] {
        let clip = make(
            &t.0,
            &format!("f_{pix}.mp4"),
            "320x240",
            2,
            &["-pix_fmt", pix],
        );
        assert_clip(
            &t.0,
            &clip,
            &[
                (16, 16),
                (64, 64),
                (224, 224),
                (100, 300),
                (33, 17),
                (512, 512),
            ],
            &[(64, 64), (224, 224)],
        );
    }
    // Ungerade Höhe über den Container: 4:2:2 8 Bit und 10 Bit.
    for pix in ["yuv422p", "yuv420p10le"] {
        let plain = make(
            &t.0,
            &format!("g_{pix}.mp4"),
            "176x144",
            2,
            &["-pix_fmt", pix],
        );
        let data = std::fs::read(&plain).unwrap();
        let clip = write(
            &t.0,
            &format!("odd_{pix}.mp4"),
            &patch_stsd_size(&data, 175, 143),
        );
        assert_clip(&t.0, &clip, &[(64, 64), (224, 224)], &[(64, 64)]);
    }
}

#[test]
fn color_tags_and_cascade() {
    if !have() {
        return;
    }
    let t = TempDir::new("color");
    // Farbmarken ändern Matrix und Bereich der Umrechnung. Bei Faktoren über 42 (Zweischritt von ffmpeg) ist nur
    // BT.601 mit begrenztem Bereich nachgebaut, alles andere wird benannt abgelehnt.
    let cases: [(&str, Vec<&str>, bool); 7] = [
        ("untagged", vec![], true),
        ("bt601", vec!["-colorspace", "smpte170m"], true),
        ("bt470bg", vec!["-colorspace", "bt470bg"], true),
        ("bt709", vec!["-colorspace", "bt709"], false),
        (
            "bt709_pc",
            vec!["-colorspace", "bt709", "-color_range", "pc"],
            false,
        ),
        ("pc", vec!["-color_range", "pc"], false),
        ("bt2020", vec!["-colorspace", "bt2020nc"], false),
    ];
    for (tag, extra, cascade_ok) in cases {
        let mut args = vec!["-pix_fmt", "yuv420p"];
        args.extend(extra);
        let clip = make(&t.0, &format!("c_{tag}.mp4"), "1920x1080", 1, &args);
        // Ohne Zweischritt (Faktor 30 und 8,6): immer bitgleich.
        assert_clip(&t.0, &clip, &[(64, 64), (224, 224)], &[(64, 64)]);
        // Mit Zweischritt (Faktor 60 und 120).
        for dst in [(32, 32), (16, 16)] {
            if cascade_ok {
                assert_clip(&t.0, &clip, &[dst], &[dst]);
            } else {
                let err = rust_err(&clip, dst);
                assert!(
                    err.starts_with("unsupported:scale_colorspace"),
                    "{tag}: {err}"
                );
            }
        }
    }
}

#[test]
fn rotation_and_crop() {
    if !have() {
        return;
    }
    let t = TempDir::new("geo");
    let plain = make(&t.0, "plain.mp4", "640x360", 2, &["-pix_fmt", "yuv420p"]);
    for (name, pre) in [
        ("rot90.mp4", vec!["-display_rotation", "90"]),
        ("rot180.mp4", vec!["-display_rotation", "180"]),
        ("rot270.mp4", vec!["-display_rotation", "270"]),
        ("hflip.mp4", vec!["-display_hflip"]),
        ("vflip.mp4", vec!["-display_vflip"]),
        (
            "rot90h.mp4",
            vec!["-display_rotation", "90", "-display_hflip"],
        ),
        (
            "rot270v.mp4",
            vec!["-display_rotation", "270", "-display_vflip"],
        ),
    ] {
        let clip = remux(&t.0, &plain, name, &pre);
        assert_clip(
            &t.0,
            &clip,
            &[(16, 16), (64, 64), (224, 224), (100, 300)],
            &[(64, 64), (100, 300)],
        );
    }
    // 4:2:2 und 10 Bit: Spiegelungen und 180 Grad, bei 10 Bit 4:2:0 auch 90 Grad (90 Grad bei 4:2:2 bleibt abgelehnt).
    for pix in ["yuv422p", "yuv420p10le"] {
        let src = make(
            &t.0,
            &format!("r_{pix}.mp4"),
            "320x240",
            2,
            &["-pix_fmt", pix],
        );
        let mut cases = vec![
            ("r180", vec!["-display_rotation", "180"]),
            ("hflip", vec!["-display_hflip"]),
            ("vflip", vec!["-display_vflip"]),
        ];
        if pix == "yuv420p10le" {
            cases.push(("r90", vec!["-display_rotation", "90"]));
            cases.push(("r270h", vec!["-display_rotation", "270", "-display_hflip"]));
        }
        for (tag, pre) in cases {
            let clip = remux(&t.0, &src, &format!("{tag}_{pix}.mp4"), &pre);
            assert_clip(&t.0, &clip, &[(64, 64), (224, 224)], &[(64, 64)]);
        }
    }
    // Container-Beschnitt (`clap`) auf dem YUV-Bild, mit und ohne Drehung.
    let data = std::fs::read(&plain).unwrap();
    let f = |n: u32| (n, 1u32);
    for (name, v) in [
        ("c_all.mp4", [f(600), f(320), f(0), f(0)]),
        ("c_top.mp4", [f(640), f(350), f(0), (10, 2)]),
        ("c_left.mp4", [f(634), f(360), (6, 2), f(0)]),
        ("c_rb.mp4", [f(630), f(350), (0, 1), (0, 1)]),
    ] {
        let clip = write(&t.0, name, &insert_clap(&data, v));
        assert_clip(
            &t.0,
            &clip,
            &[(64, 64), (224, 224), (100, 300)],
            &[(64, 64)],
        );
        let turned = remux(
            &t.0,
            &clip,
            &format!("rot_{name}"),
            &["-display_rotation", "90"],
        );
        assert_clip(&t.0, &turned, &[(64, 64), (224, 224)], &[(224, 224)]);
    }
    // 1920x1080 aus einem Strom mit 1088 Zeilen (Beschnitt rechts/unten).
    let big = make(&t.0, "b1088.mp4", "1920x1088", 1, &["-pix_fmt", "yuv420p"]);
    let data = std::fs::read(&big).unwrap();
    let clip = write(
        &t.0,
        "c1080.mp4",
        &insert_clap(&data, [f(1920), f(1080), f(0), (-4i32 as u32, 1)]),
    );
    // Versatz negativ ist unüblich; der Standardfall ist der SPS-Beschnitt, `patch_stsd_size` bildet ihn nach.
    let _ = clip;
    let clip = write(&t.0, "d1080.mp4", &patch_stsd_size(&data, 1920, 1080));
    assert_clip(
        &t.0,
        &clip,
        &[(64, 64), (224, 224), (32, 32)],
        &[(224, 224)],
    );
}

#[test]
fn equal_size_and_rejections() {
    if !have() {
        return;
    }
    let t = TempDir::new("eq");
    let clip = make(&t.0, "e.mp4", "176x144", 2, &["-pix_fmt", "yuv420p"]);
    // Gleiche Größe: kein Skalierer, Bilder und Hashes wie bisher.
    assert_clip(&t.0, &clip, &[(176, 144)], &[(176, 144)]);
    for dst in [(0, 64), (64, 0), (20000, 64), (64, 16385), (4, 4), (4, 64)] {
        let err = rust_err(&clip, dst);
        assert!(err.starts_with("unsupported:scale_size"), "{dst:?}: {err}");
    }
}

#[test]
fn uhd_4k() {
    if !have() {
        return;
    }
    let t = TempDir::new("uhd");
    let clip = make(
        &t.0,
        "u.mp4",
        "3840x2160",
        1,
        &["-pix_fmt", "yuv420p", "-frames:v", "6"],
    );
    let started = std::time::Instant::now();
    assert_clip(
        &t.0,
        &clip,
        &[(224, 224), (64, 64), (128, 128)],
        &[(224, 224)],
    );
    eprintln!("4K: {:.1} s", started.elapsed().as_secs_f64());
    // 3840 -> 16/32/64: Faktor 240/120/60 (Zweischritt).
    assert_clip(&t.0, &clip, &[(32, 32), (64, 64), (16, 16)], &[(32, 32)]);
}
