//! Etappe 4 der Videokette (`docs/plan-weitere-formate.md`): die Fälle, in denen swscale nicht den Tabellenpfad,
//! sondern den allgemeinen Skalierer nimmt (`crates/oxiframe-video/src/swscale.rs`):
//!
//! - ungerade Höhe (8 und 10 Bit, mit gerader und ungerader Breite), auch über den Container-Beschnitt
//!   (SPS 146 Zeilen, MP4 145: wie Elephants Dream 720×405),
//! - H.264 4:2:0 mit 10 Bit (High10) mit begrenztem und vollem Bereich und allen Matrizen,
//! - 4:2:2 8 Bit mit ungerader Höhe, 4:2:2 mit 10 Bit und ungerader Breite oder Höhe,
//! - Beschnitt (`clap`) auf 10-Bit-4:2:0-Material (der Skalierer sieht den Rand des Ausschnitts).
//!
//! Geprüft wird (1) jedes Bild als RGB24 Byte für Byte gegen `ffmpeg -cpuflags 0 ... scale=lanczos,format=rgb24`
//! (dieselbe Kette wie `src/ingest.rs`) und (2) die Hash-Liste gegen die CLI, voll, Überspring-Modus und in
//! Teilen, MP4 und Matroska. Dazu die Fälle, die benannt abgelehnt bleiben. Die Clips (176×144, 75 Bilder,
//! Rauschen) erzeugt `ffmpeg` zur Laufzeit; ohne `ffmpeg`/`ffprobe` überspringt sich jeder Test.
//! Mit `OXIFRAME_SWS_DIR=<Ordner>` bleiben die Clips liegen (Messungen mit `scripts/wasmrun`).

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
        let (dir, keep) = match std::env::var_os("OXIFRAME_SWS_DIR") {
            Some(base) => (PathBuf::from(base).join(tag), true),
            None => (
                std::env::temp_dir().join(format!("oxiframe-sws-{tag}-{}", std::process::id())),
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

/// Clip aus `testsrc2` (3 s, 25 Bilder/s = 75 Bilder) mit Rauschen, x264, B-Bildern und den Optionen `args`.
fn make(dir: &Path, name: &str, size: &str, args: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let src = format!("testsrc2=s={size}:r=25:d=3");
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

fn rust(path: &Path, sph: f64, mode: Mode) -> String {
    let src = FileSource::open(path).unwrap();
    let result = oxiframe_video::hash_video(&src, &options(sph, mode, None)).map(|r| r.frames);
    oxiframe_video::to_json(&result)
}

fn rust_err(path: &Path) -> String {
    let src = FileSource::open(path).unwrap();
    oxiframe_video::hash_video(&src, &options(0.2, Mode::Full, None))
        .err()
        .unwrap_or_else(|| panic!("{path:?}: keine Ablehnung"))
        .to_string()
}

/// Jedes Bild (`seconds_per_hash` 0) als RGB24 gegen ffmpeg mit denselben Optionen wie `src/ingest.rs`.
/// Gibt die Zahl der verglichenen Bilder zurück.
fn assert_frames_equal(dir: &Path, path: &Path) -> usize {
    let src = FileSource::open(path).unwrap();
    let track = oxiframe_video::demux::open(&src).unwrap();
    let mut got: Vec<(u32, u32, Vec<u8>)> = Vec::new();
    oxiframe_video::hash_track_with_frames(
        &src,
        &track,
        &options(0.0, Mode::Full, None),
        &mut |_, w, h, rgb| got.push((w, h, rgb.to_vec())),
    )
    .unwrap();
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
        "scale=iw:ih:flags=lanczos,format=rgb24",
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
        "{}: Gesamtgröße der Bilder",
        name(path)
    );
    let mut offset = 0;
    for (n, (w, h, frame)) in got.iter().enumerate() {
        let want = &expected[offset..offset + frame.len()];
        if frame != want {
            let first = frame.iter().zip(want).position(|(a, b)| a != b).unwrap();
            panic!(
                "{} Bild {n} ({w}x{h}): {} Bytes anders, erstes bei Zeile {} Spalte {}",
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
fn assert_hashes_equal(path: &Path) {
    for sph in [1.0, 0.2] {
        let expected = cli(path, sph);
        for mode in [Mode::Full, Mode::SkipNonRef] {
            assert_eq!(
                rust(path, sph, mode),
                expected,
                "{} sph={sph} {mode:?}",
                name(path)
            );
        }
    }
    let expected = cli(path, 1.0);
    let src = FileSource::open(path).unwrap();
    for mode in [Mode::Full, Mode::SkipNonRef] {
        let mut all = Vec::new();
        for k in 0..3 {
            let report = oxiframe_video::hash_video(&src, &options(1.0, mode, Some((k, 3))))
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
}

/// Bilder und Hashes, MP4 und danach dieselben Pakete als Matroska.
fn assert_all(dir: &Path, mp4: &Path) {
    assert!(
        assert_frames_equal(dir, mp4) >= 50,
        "{}: zu wenige Bilder",
        name(mp4)
    );
    assert_hashes_equal(mp4);
    let mkv = remux(dir, mp4, &format!("{}.mkv", name(mp4)), &[]);
    assert_frames_equal(dir, &mkv);
    assert_hashes_equal(&mkv);
}

const P10: [&str; 2] = ["-pix_fmt", "yuv420p10le"];

#[test]
fn high10_all_matrices_and_ranges() {
    if !have() {
        return;
    }
    let t = TempDir::new("p10");
    for (name, extra) in [
        ("p10.mp4", vec![]),
        ("p10_pc.mp4", vec!["-color_range", "pc"]),
        (
            "p10_709.mp4",
            vec!["-colorspace", "bt709", "-color_range", "tv"],
        ),
        (
            "p10_709_pc.mp4",
            vec!["-colorspace", "bt709", "-color_range", "pc"],
        ),
        ("p10_601.mp4", vec!["-colorspace", "smpte170m"]),
        (
            "p10_2020.mp4",
            vec!["-colorspace", "bt2020nc", "-color_range", "pc"],
        ),
    ] {
        let mut args = P10.to_vec();
        args.extend(extra);
        let clip = make(&t.0, name, "176x144", &args);
        assert_all(&t.0, &clip);
    }
}

#[test]
fn odd_height_and_width_8_bit() {
    if !have() {
        return;
    }
    let t = TempDir::new("odd8");
    let plain = make(
        &t.0,
        "plain.mp4",
        "176x144",
        &["-pix_fmt", "yuv420p", "-colorspace", "bt709"],
    );
    let data = std::fs::read(&plain).unwrap();
    for (name, w, h) in [("odd_176x143.mp4", 176, 143), ("odd_175x143.mp4", 175, 143)] {
        let clip = write(&t.0, name, &patch_stsd_size(&data, w, h));
        assert_all(&t.0, &clip);
    }
    // Vollbereich und Matrix aus der Datei.
    let pc = make(
        &t.0,
        "pc.mp4",
        "176x144",
        &["-pix_fmt", "yuv420p", "-color_range", "pc"],
    );
    let clip = write(
        &t.0,
        "odd_pc.mp4",
        &patch_stsd_size(&std::fs::read(&pc).unwrap(), 175, 143),
    );
    assert_all(&t.0, &clip);
}

/// Wie Elephants Dream: SPS 176×146 (x264 beschneidet unten 2), der Container sagt 145 Zeilen.
#[test]
fn elephants_dream_like_container_crop() {
    if !have() {
        return;
    }
    let t = TempDir::new("ed");
    let base = make(&t.0, "ed146.mp4", "176x146", &["-pix_fmt", "yuv420p"]);
    let clip = write(
        &t.0,
        "ed145.mp4",
        &patch_stsd_size(&std::fs::read(&base).unwrap(), 176, 145),
    );
    assert_all(&t.0, &clip);
    // 10 Bit, wie ein Hi10P-Anime-Rip mit 1080 -> 1079.
    let base10 = make(&t.0, "ed146_10.mp4", "176x146", &P10);
    let clip10 = write(
        &t.0,
        "ed145_10.mp4",
        &patch_stsd_size(&std::fs::read(&base10).unwrap(), 176, 145),
    );
    assert_all(&t.0, &clip10);
    // Dieselbe Quelle mit `clap` (Apertur 145 Zeilen, unten 1 abgeschnitten) und als Matroska-Remux (PixelCrop).
    let clap = write(
        &t.0,
        "ed146_clap.mp4",
        &insert_clap(
            &std::fs::read(&base).unwrap(),
            [(176, 1), (145, 1), (0, 1), (0xFFFF_FFFF, 2)],
        ),
    );
    assert_all(&t.0, &clap);
}

#[test]
fn odd_10_bit_and_422() {
    if !have() {
        return;
    }
    let t = TempDir::new("odd10");
    let p10 = make(&t.0, "p10.mp4", "176x144", &P10);
    let d10 = std::fs::read(&p10).unwrap();
    for (name, w, h) in [
        ("p10_176x143.mp4", 176, 143),
        ("p10_175x143.mp4", 175, 143),
        ("p10_175x144.mp4", 175, 144),
    ] {
        let clip = write(&t.0, name, &patch_stsd_size(&d10, w, h));
        assert_all(&t.0, &clip);
    }
    let p422 = make(&t.0, "p422_10.mp4", "176x144", &["-pix_fmt", "yuv422p10le"]);
    let d422 = std::fs::read(&p422).unwrap();
    for (name, w, h) in [
        ("p422_10_175x144.mp4", 175, 144),
        ("p422_10_176x143.mp4", 176, 143),
        ("p422_10_175x143.mp4", 175, 143),
    ] {
        let clip = write(&t.0, name, &patch_stsd_size(&d422, w, h));
        assert_all(&t.0, &clip);
    }
    let p422_8 = make(&t.0, "p422.mp4", "176x144", &["-pix_fmt", "yuv422p"]);
    let clip = write(
        &t.0,
        "p422_176x143.mp4",
        &patch_stsd_size(&std::fs::read(&p422_8).unwrap(), 176, 143),
    );
    assert_all(&t.0, &clip);
}

#[test]
fn crop_on_10_bit_uses_the_cropped_planes() {
    if !have() {
        return;
    }
    let t = TempDir::new("crop10");
    let p10 = make(&t.0, "p10.mp4", "176x144", &P10);
    let data = std::fs::read(&p10).unwrap();
    for (name, v) in [
        ("c1.mp4", [(160, 1), (130, 1), (0, 1), (5, 2)]),
        ("c2.mp4", [(168, 1), (136, 1), (3, 1), (0, 1)]),
        ("c3.mp4", [(150, 1), (101, 1), (7, 2), (13, 2)]),
    ] {
        let clip = write(&t.0, name, &insert_clap(&data, v));
        assert_all(&t.0, &clip);
    }
}

/// Weiter benannt abgelehnt.
#[test]
fn still_rejected_cases_are_named() {
    if !have() {
        return;
    }
    let t = TempDir::new("rej");
    for (name, pix, reason) in [
        ("gray10.mp4", "gray10le", "unsupported:bit_depth"),
        ("p444.mp4", "yuv444p", "unsupported:pix_fmt"),
        ("p444_10.mp4", "yuv444p10le", "unsupported:pix_fmt"),
    ] {
        let clip = make(&t.0, name, "176x144", &["-pix_fmt", pix]);
        let err = rust_err(&clip);
        assert!(err.starts_with(reason), "{name}: {err}");
    }
    // 9, 12 und 14 Bit kann x264 hier nicht; die Ablehnung steckt in derselben Prüfung wie Grau 10 Bit.
    let p10 = make(&t.0, "p10.mp4", "176x144", &P10);
    let d10 = std::fs::read(&p10).unwrap();
    // 10 Bit 4:2:0 mit Drehung: der allgemeine Pfad rechnet auf der ungedrehten Ebene (nicht belegt).
    let rot = remux(&t.0, &p10, "p10_rot.mp4", &["-display_rotation", "90"]);
    assert!(
        rust_err(&rot).starts_with("unsupported:rotation"),
        "{}",
        rust_err(&rot)
    );
    // Ungerade Größe mit Drehung.
    let odd = write(&t.0, "p10_odd.mp4", &patch_stsd_size(&d10, 175, 143));
    let rot_odd = remux(&t.0, &odd, "p10_odd_rot.mp4", &["-display_rotation", "90"]);
    assert!(
        rust_err(&rot_odd).starts_with("unsupported:odd_size"),
        "{}",
        rust_err(&rot_odd)
    );
    // Ungerader Rahmen mit Beschnitt (nicht belegt).
    let odd_clap = write(
        &t.0,
        "p10_odd_clap.mp4",
        &insert_clap(
            &patch_stsd_size(&d10, 175, 143),
            [(160, 1), (130, 1), (0, 1), (0, 1)],
        ),
    );
    assert!(
        rust_err(&odd_clap).starts_with("unsupported:odd_size"),
        "{}",
        rust_err(&odd_clap)
    );
    // 4:2:2 8 Bit mit ungerader Breite (Tabellenpfad, nicht belegt).
    let p422 = make(&t.0, "p422.mp4", "176x144", &["-pix_fmt", "yuv422p"]);
    let odd422 = write(
        &t.0,
        "p422_175.mp4",
        &patch_stsd_size(&std::fs::read(&p422).unwrap(), 175, 144),
    );
    assert!(rust_err(&odd422).starts_with("unsupported:odd_size"));
}

/// Handarbeit: beliebige Dateien (`OXIFRAME_SWS_FILES=a.mp4:b.mkv`) Bild für Bild und als Hash-Liste gegen die CLI.
/// `cargo test --release --test video_swscale files_from_env -- --ignored --nocapture`
#[test]
#[ignore]
fn files_from_env() {
    if !have() {
        return;
    }
    let Some(list) = std::env::var_os("OXIFRAME_SWS_FILES") else {
        eprintln!("OXIFRAME_SWS_FILES nicht gesetzt");
        return;
    };
    let t = TempDir::new("env");
    for file in std::env::split_paths(&list) {
        let frames = assert_frames_equal(&t.0, &file);
        assert_hashes_equal(&file);
        eprintln!(
            "{}: {frames} Bilder bitgleich, Hash-Listen gleich",
            name(&file)
        );
    }
}

/// Edit-List mit negativen `ctts` (`dts_shift > 0`, `-movflags +negative_cts_offsets`) und einem Ende vor dem
/// letzten Bild: ffmpeg vergleicht `dts_roh + ctts` mit dem Ende (`mov_fix_index`, `current_dts -= dts_shift`),
/// nicht `dts_roh + dts_shift + ctts`. Der Fehler zeigte sich bei Elephants Dream (MOV, 24 Bilder am Ende fehlten).
#[test]
fn edit_list_end_with_negative_cts_offsets() {
    if !have() {
        return;
    }
    let t = TempDir::new("elstend");
    let clip = make(
        &t.0,
        "neg.mp4",
        "176x144",
        &[
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+negative_cts_offsets",
            "-use_editlist",
            "1",
        ],
    );
    let data = std::fs::read(&clip).unwrap();
    let path = box_path(&data, &[b"moov", b"trak", b"edts", b"elst"]);
    let elst = *path.last().unwrap();
    for (name, millis) in [
        ("neg_full.mp4", 3000u32),
        ("neg_cut2.mp4", 2500),
        ("neg_cut3.mp4", 1234),
    ] {
        let mut d = data.clone();
        d[elst + 16..elst + 20].copy_from_slice(&millis.to_be_bytes());
        let patched = write(&t.0, name, &d);
        assert_hashes_equal_all(&patched);
    }
    assert_hashes_equal_all(&clip);
}

/// Wie `assert_hashes_equal`, aber jedes Bild (`seconds_per_hash` 0) und gleiche Länge der Liste.
fn assert_hashes_equal_all(path: &Path) {
    let expected = cli(path, 0.0);
    for mode in [Mode::Full, Mode::SkipNonRef] {
        assert_eq!(rust(path, 0.0, mode), expected, "{} {mode:?}", name(path));
    }
    assert_hashes_equal(path);
}
