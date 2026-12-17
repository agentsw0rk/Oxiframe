//! Etappe 2 der Videokette (`docs/plan-weitere-formate.md`): Fälle, in denen die CLI das Bild nach dem
//! Dekodieren verändert oder ein anderes Pixelformat sieht, und die `oxiframe-video` jetzt bitgleich
//! nachbaut (voll, Überspring-Modus, Teile; MP4 und Matroska), plus die Fälle, die weiter mit einem
//! benannten Fehler abgelehnt werden:
//!
//! - H.264 interlaced (MBAFF) und `fake-interlaced`,
//! - Grau (4:0:0), 4:2:2 mit 8 und 10 Bit,
//! - ungerade Breite (letzte Spalte schwarz),
//! - Drehung und Spiegelung (MP4 `tkhd`/`mvhd`-Matrix, H.264-SEI Display Orientation),
//! - Container-Beschnitt (MP4 `clap`, Matroska `PixelCrop*`),
//! - Matroska Header-Stripping und Parametersätze nur im Strom (ohne SPS in der `avcC`).
//!
//! Die Clips erzeugt `ffmpeg` zur Laufzeit (klein, 176x144), Matroska-Sonderfälle ein kleiner eigener
//! Schreiber (`mkv_from`), weil `mkvmerge` fehlt. Ohne `ffmpeg`/`ffprobe` überspringt sich jeder Test.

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

/// Arbeitsordner; mit `OXIFRAME_GEO_DIR=<Ordner>` bleiben die Clips (je Test ein Unterordner) für
/// Messungen mit anderen Werkzeugen (z. B. `scripts/wasmrun`) liegen.
struct TempDir(PathBuf, bool);

impl TempDir {
    fn new(tag: &str) -> Self {
        let (dir, keep) = match std::env::var_os("OXIFRAME_GEO_DIR") {
            Some(base) => (PathBuf::from(base).join(tag), true),
            None => (
                std::env::temp_dir().join(format!("oxiframe-geo-{tag}-{}", std::process::id())),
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

const SRC: &str = "testsrc2=s=176x144:r=25:d=4";

/// Clip aus `testsrc2` mit x264 und den Optionen `args` (B-Bilder, damit Umordnung vorkommt).
fn make(dir: &Path, name: &str, args: &[&str]) -> PathBuf {
    let out = dir.join(name);
    // Rauschen in Luma und Chroma: Zufallsdaten decken Randfälle der Wandlung und der Ausrichtung ab.
    let mut all = vec![
        "-f",
        "lavfi",
        "-i",
        SRC,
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

/// Fehlertext der Rust-Kette (Voll- und Überspring-Modus müssen gleich ablehnen).
fn rust_err(path: &Path) -> String {
    let src = FileSource::open(path).unwrap();
    let mut errors = Vec::new();
    for mode in [Mode::Full, Mode::SkipNonRef] {
        let e = oxiframe_video::hash_video(&src, &options(0.2, mode, None))
            .err()
            .unwrap_or_else(|| panic!("{path:?} {mode:?}: keine Ablehnung"));
        errors.push(e.to_string());
    }
    assert_eq!(errors[0], errors[1], "{path:?}");
    errors.remove(0)
}

fn name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// Rust-Kette gleich CLI: voll, Überspring-Modus und in 3 Teilen (voll und Überspringen).
fn assert_equal(path: &Path, steps: &[f64]) {
    for &sph in steps {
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
    let sph = steps[0];
    let expected = cli(path, sph);
    let src = FileSource::open(path).unwrap();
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
}

/// MP4 und danach dieselben Pakete als Matroska.
fn assert_equal_both(dir: &Path, mp4: &Path, steps: &[f64]) {
    assert_equal(mp4, steps);
    let mkv = remux(dir, mp4, &format!("{}.mkv", name(mp4)), &[]);
    assert_equal(&mkv, steps);
}

// ---------------------------------------------------------------------------------------------
// Bytes-Werkzeuge für MP4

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

/// Position der Box `path` (Ketten wie `moov/trak/mdia/minf/stbl/stsd`).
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

/// `clap`-Box (Werte als Brüche) hinter den `avc1`-Eintrag; passt alle Elternboxen an. Setzt voraus,
/// dass `mdat` vor `moov` liegt (ffmpeg-Standard).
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

fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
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

/// Schreibt die 2×2-Matrix `m` (16.16, Zeile für Zeile) in `tkhd` (`movie = false`) oder `mvhd`
/// (`movie = true`), Version 0.
fn patch_matrix(data: &[u8], movie: bool, m: [i32; 4]) -> Vec<u8> {
    let mut d = data.to_vec();
    let moov = box_path(&d, &[b"moov"])[0];
    let p = if movie {
        find_box(&d, moov + 8, moov + be32(&d, moov), b"mvhd") + 44
    } else {
        let trak = find_box(&d, moov + 8, moov + be32(&d, moov), b"trak");
        find_box(&d, trak + 8, trak + be32(&d, trak), b"tkhd") + 48
    };
    for (k, v) in [(0, m[0]), (1, m[1]), (3, m[2]), (4, m[3])] {
        d[p + 4 * k..p + 4 * k + 4].copy_from_slice(&v.to_be_bytes());
    }
    d
}

const U: i32 = 1 << 16;

// ---------------------------------------------------------------------------------------------
// Matroska-Schreiber für Sonderfälle (kein mkvmerge installiert)

fn ebml_uint(v: u64) -> Vec<u8> {
    let bytes = v.to_be_bytes();
    let skip = bytes.iter().take(7).take_while(|&&b| b == 0).count();
    bytes[skip..].to_vec()
}

fn element(id: u32, body: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = id
        .to_be_bytes()
        .into_iter()
        .skip_while(|&b| b == 0)
        .collect();
    out.push(0x01);
    out.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
    out.extend_from_slice(body);
    out
}

fn uint_element(id: u32, v: u64) -> Vec<u8> {
    element(id, &ebml_uint(v))
}

/// Ein Paket in Dekodierreihenfolge: Zeit in Millisekunden, Keyframe, Nutzdaten (länge-präfixiert).
struct Packet {
    pts_ms: i64,
    key: bool,
    data: Vec<u8>,
}

struct MkvSpec {
    width: u32,
    height: u32,
    /// `CodecPrivate` (`avcC`).
    private: Vec<u8>,
    /// Header-Stripping: `ContentCompSettings` (Algorithmus 3). `None`: keine Kodierung.
    strip: Option<Vec<u8>>,
    /// Anderer `ContentCompAlgo` (zum Testen der Ablehnung).
    algo: u64,
    frame_ns: u64,
}

fn mkv_bytes(spec: &MkvSpec, packets: &[Packet]) -> Vec<u8> {
    let ebml = element(
        0x1A45_DFA3,
        &[
            uint_element(0x4286, 1),
            uint_element(0x42F7, 1),
            uint_element(0x42F2, 4),
            uint_element(0x42F3, 8),
            element(0x4282, b"matroska"),
            uint_element(0x4287, 4),
            uint_element(0x4285, 2),
        ]
        .concat(),
    );
    let info = element(
        0x1549_A966,
        &[
            uint_element(0x2A_D7B1, 1_000_000),
            element(0x4D80, b"test"),
            element(0x5741, b"test"),
        ]
        .concat(),
    );
    let video = element(
        0xE0,
        &[
            uint_element(0xB0, spec.width.into()),
            uint_element(0xBA, spec.height.into()),
        ]
        .concat(),
    );
    let mut entry = vec![
        uint_element(0xD7, 1),
        uint_element(0x73C5, 1),
        uint_element(0x83, 1),
        element(0x86, b"V_MPEG4/ISO/AVC"),
        element(0x63A2, &spec.private),
        uint_element(0x23_E383, spec.frame_ns),
    ];
    if let Some(settings) = &spec.strip {
        let compression = element(
            0x5034,
            &[uint_element(0x4254, spec.algo), element(0x4255, settings)].concat(),
        );
        let encoding = element(
            0x6240,
            &[
                uint_element(0x5031, 0),
                uint_element(0x5032, 1),
                uint_element(0x5033, 0),
                compression,
            ]
            .concat(),
        );
        entry.push(element(0x6D80, &encoding));
    }
    entry.push(video);
    let tracks = element(0x1654_AE6B, &element(0xAE, &entry.concat()));
    let mut clusters = Vec::new();
    let mut i = 0;
    while i < packets.len() {
        let base = packets[i].pts_ms;
        let mut body = uint_element(0xE7, base.max(0) as u64);
        while i < packets.len() && packets[i].pts_ms - base < 2000 {
            let p = &packets[i];
            let mut block = vec![0x81]; // Spur 1
            block.extend_from_slice(&((p.pts_ms - base) as i16).to_be_bytes());
            block.push(if p.key { 0x80 } else { 0 });
            block.extend_from_slice(&p.data);
            body.extend(element(0xA3, &block));
            i += 1;
        }
        clusters.extend(element(0x1F43_B675, &body));
    }
    let segment = element(0x1853_8067, &[info, tracks, clusters].concat());
    [ebml, segment].concat()
}

/// Liest die Pakete (Nutzdaten, Zeit in ms) und die `avcC` eines Clips mit der Rust-Kette selbst.
fn packets_of(path: &Path) -> (Vec<u8>, Vec<Packet>) {
    let src = FileSource::open(path).unwrap();
    let track = oxiframe_video::demux::open(&src).unwrap();
    let (num, den) = track.time_base;
    let data = std::fs::read(path).unwrap();
    let packets = track
        .samples
        .iter()
        .map(|s| Packet {
            pts_ms: s.pts * 1000 * num / den,
            key: s.flags & oxiframe_video::demux::KEY != 0,
            data: data[s.offset as usize..s.offset as usize + s.size as usize].to_vec(),
        })
        .collect();
    (track.avcc, packets)
}

/// Zerlegt ein länge-präfixiertes Paket (Längenfeld `ls` Bytes) in NAL-Einheiten.
fn nals(data: &[u8], ls: usize) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut p = 0;
    while p + ls <= data.len() {
        let n = data[p..p + ls]
            .iter()
            .fold(0usize, |a, &b| a << 8 | b as usize);
        out.push(&data[p + ls..p + ls + n]);
        p += ls + n;
    }
    out
}

fn join(nals: &[Vec<u8>], ls: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for n in nals {
        out.extend_from_slice(&(n.len() as u64).to_be_bytes()[8 - ls..]);
        out.extend_from_slice(n);
    }
    out
}

/// SEI-NAL „Display Orientation“ (Typ 47) mit Winkel gegen den Uhrzeigersinn in 2⁻¹⁶ Umdrehungen.
fn sei_orientation(hflip: bool, vflip: bool, angle: u16) -> Vec<u8> {
    let b0 = (u8::from(hflip) << 6) | (u8::from(vflip) << 5) | (angle >> 11) as u8;
    let b1 = (angle >> 3) as u8;
    let b2 = (((angle & 7) as u8) << 5) | 0x14;
    vec![0x06, 47, 3, b0, b1, b2, 0x80]
}

/// Fügt `sei` vor dem ersten Slice jedes Pakets ein, für das `which(Paketnummer, Keyframe)` gilt.
fn with_sei(
    packets: &[Packet],
    ls: usize,
    sei: &[u8],
    which: impl Fn(usize, bool) -> bool,
) -> Vec<Packet> {
    packets
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut list: Vec<Vec<u8>> = nals(&p.data, ls).iter().map(|n| n.to_vec()).collect();
            if which(i, p.key) {
                let at = list
                    .iter()
                    .position(|n| matches!(n[0] & 0x1f, 1 | 5))
                    .unwrap();
                list.insert(at, sei.to_vec());
            }
            Packet {
                pts_ms: p.pts_ms,
                key: p.key,
                data: join(&list, ls),
            }
        })
        .collect()
}

fn spec(avcc: Vec<u8>) -> MkvSpec {
    MkvSpec {
        width: 176,
        height: 144,
        private: avcc,
        strip: None,
        algo: 3,
        frame_ns: 40_000_000,
    }
}

// ---------------------------------------------------------------------------------------------
// Tests

#[test]
fn interlaced_and_fake_interlaced() {
    if !have() {
        return;
    }
    let t = TempDir::new("ilace");
    // MBAFF (x264 `+ildct+ilme`), TFF; im Strom `frame_mbs_only_flag = 0`.
    let ilace = make(
        &t.0,
        "ilace.mp4",
        &["-pix_fmt", "yuv420p", "-flags", "+ildct+ilme", "-top", "1"],
    );
    assert_equal_both(&t.0, &ilace, &[1.0, 0.2]);
    // `fake-interlaced`: `frame_mbs_only = 0`, aber progressive Bilder.
    let fake = make(
        &t.0,
        "fakeil.mp4",
        &["-pix_fmt", "yuv420p", "-x264-params", "fake-interlaced=1"],
    );
    assert_equal_both(&t.0, &fake, &[1.0, 0.2]);
}

#[test]
fn gray_and_422() {
    if !have() {
        return;
    }
    let t = TempDir::new("pix");
    for (name, args) in [
        ("gray.mp4", vec!["-pix_fmt", "gray"]),
        (
            "gray_full.mp4",
            vec!["-pix_fmt", "gray", "-color_range", "pc"],
        ),
        ("p422.mp4", vec!["-pix_fmt", "yuv422p"]),
        (
            "p422_bt709.mp4",
            vec!["-pix_fmt", "yuv422p", "-colorspace", "bt709"],
        ),
        ("p422_full.mp4", vec!["-pix_fmt", "yuvj422p"]),
        ("p422_10.mp4", vec!["-pix_fmt", "yuv422p10le"]),
        (
            "p422_10_709.mp4",
            vec!["-pix_fmt", "yuv422p10le", "-colorspace", "bt709"],
        ),
        (
            "p422_10_full.mp4",
            vec!["-pix_fmt", "yuv422p10le", "-color_range", "pc"],
        ),
    ] {
        let clip = make(&t.0, name, &args);
        assert_equal_both(&t.0, &clip, &[1.0, 0.2]);
    }
}

#[test]
fn unsupported_pixel_formats_are_named() {
    if !have() {
        return;
    }
    let t = TempDir::new("pixrej");
    for (name, pix, reason) in [
        ("gray10.mp4", "gray10le", "unsupported:bit_depth"),
        ("p444.mp4", "yuv444p", "unsupported:pix_fmt"),
    ] {
        let clip = make(&t.0, name, &["-pix_fmt", pix]);
        let err = rust_err(&clip);
        assert!(err.starts_with(reason), "{name}: {err}");
    }
}

#[test]
fn odd_width() {
    if !have() {
        return;
    }
    let t = TempDir::new("odd");
    let plain = make(&t.0, "plain.mp4", &["-pix_fmt", "yuv420p"]);
    let data = std::fs::read(&plain).unwrap();
    // stsd sagt 175 statt 176 Spalten: libavcodec schneidet rechts ab, die CLI hasht 175x144.
    let odd = write(&t.0, "odd175.mp4", &patch_stsd_size(&data, 175, 144));
    assert_equal_both(&t.0, &odd, &[1.0, 0.2]);
    let odd = write(&t.0, "odd171.mp4", &patch_stsd_size(&data, 171, 144));
    assert_equal_both(&t.0, &odd, &[1.0]);
    // Ungerade Höhe (allgemeiner Skalierer, Etappe 4), auch mit ungerader Breite: bitgleich. Abgelehnt
    // bleibt ungerade Breite mit Drehung oder bei 4:2:2 (8 Bit, Tabellenpfad).
    let odd_h = write(&t.0, "odd_h.mp4", &patch_stsd_size(&data, 176, 143));
    assert_equal_both(&t.0, &odd_h, &[1.0, 0.2]);
    let both = write(&t.0, "odd_wh.mp4", &patch_stsd_size(&data, 175, 143));
    assert_equal_both(&t.0, &both, &[1.0, 0.2]);
    let rotated = remux(&t.0, &odd, "odd_rot.mp4", &["-display_rotation", "90"]);
    assert!(rust_err(&rotated).starts_with("unsupported:odd_size"));
    let p422 = make(&t.0, "p422.mp4", &["-pix_fmt", "yuv422p"]);
    let d422 = std::fs::read(&p422).unwrap();
    let odd422 = write(&t.0, "odd422.mp4", &patch_stsd_size(&d422, 175, 144));
    assert!(rust_err(&odd422).starts_with("unsupported:odd_size"));
}

#[test]
fn rotation_and_flips_in_mp4() {
    if !have() {
        return;
    }
    let t = TempDir::new("rot");
    let plain = make(&t.0, "plain.mp4", &["-pix_fmt", "yuv420p"]);
    for (name, pre) in [
        ("rot90.mp4", vec!["-display_rotation", "90"]),
        ("rot180.mp4", vec!["-display_rotation", "180"]),
        ("rot270.mp4", vec!["-display_rotation", "270"]),
        ("rot_m90.mp4", vec!["-display_rotation", "-90"]),
        ("hflip.mp4", vec!["-display_hflip"]),
        ("vflip.mp4", vec!["-display_vflip"]),
        (
            "rot90h.mp4",
            vec!["-display_rotation", "90", "-display_hflip"],
        ),
        (
            "rot90v.mp4",
            vec!["-display_rotation", "90", "-display_vflip"],
        ),
        (
            "rot270h.mp4",
            vec!["-display_rotation", "270", "-display_hflip"],
        ),
        (
            "rot180h.mp4",
            vec!["-display_rotation", "180", "-display_hflip"],
        ),
    ] {
        let clip = remux(&t.0, &plain, name, &pre);
        assert_equal(&clip, &[1.0, 0.2]);
    }
    // Drehung zusammen mit Grau und 4:2:2: Spiegelungen und 180 Grad gehen, 90 Grad bei 4:2:2 nicht
    // (ffmpeg macht aus der transponierten 4:2:2-Chroma erst 4:4:0 und rundet dabei anders).
    for pix in ["gray", "yuv422p", "yuv422p10le"] {
        let src = make(&t.0, &format!("s_{pix}.mp4"), &["-pix_fmt", pix]);
        for (tag, pre) in [
            ("r180", vec!["-display_rotation", "180"]),
            ("hflip", vec!["-display_hflip"]),
            ("vflip", vec!["-display_vflip"]),
            ("r90", vec!["-display_rotation", "90"]),
            ("r270h", vec!["-display_rotation", "270", "-display_hflip"]),
        ] {
            let clip = remux(&t.0, &src, &format!("{tag}_{pix}.mp4"), &pre);
            let transposes = tag == "r90" || tag == "r270h";
            if pix != "gray" && transposes {
                let err = rust_err(&clip);
                assert!(
                    err.starts_with("unsupported:rotation"),
                    "{tag} {pix}: {err}"
                );
            } else {
                assert_equal(&clip, &[1.0]);
            }
        }
    }
}

#[test]
fn movie_matrix_and_odd_matrices() {
    if !have() {
        return;
    }
    let t = TempDir::new("matrix");
    let plain = make(&t.0, "plain.mp4", &["-pix_fmt", "yuv420p"]);
    let data = std::fs::read(&plain).unwrap();
    // Drehung in der Film-Matrix (`mvhd`), `tkhd` neutral: ffmpeg multipliziert beide.
    let movie = write(
        &t.0,
        "movie90.mp4",
        &patch_matrix(&data, true, [0, U, -U, 0]),
    );
    assert_equal(&movie, &[1.0, 0.2]);
    // `tkhd` und `mvhd` je 90 Grad: zusammen 180.
    let both = write(
        &t.0,
        "both90.mp4",
        &patch_matrix(
            &patch_matrix(&data, true, [0, U, -U, 0]),
            false,
            [0, U, -U, 0],
        ),
    );
    assert_equal(&both, &[1.0]);
    // Andere Winkel (ffmpeg dreht mit Interpolation) und Skalierung: abgelehnt.
    let c = (f64::from(U) * std::f64::consts::FRAC_1_SQRT_2) as i32;
    for (name, m) in [
        ("rot45.mp4", [c, c, -c, c]),
        ("scale2.mp4", [2 * U, 0, 0, 2 * U]),
        ("shear.mp4", [U, U, 0, U]),
    ] {
        let clip = write(&t.0, name, &patch_matrix(&data, false, m));
        let err = rust_err(&clip);
        assert!(err.starts_with("unsupported:rotation"), "{name}: {err}");
    }
}

#[test]
fn sei_display_orientation_in_every_packet() {
    if !have() {
        return;
    }
    let t = TempDir::new("sei");
    let plain = make(&t.0, "plain.mp4", &["-pix_fmt", "yuv420p"]);
    let (avcc, packets) = packets_of(&plain);
    let ls = usize::from(avcc[4] & 3) + 1;
    // Winkel gegen den Uhrzeigersinn: 0x4000 = 90 Grad.
    for (name, h, v, angle) in [
        ("sei90.mkv", false, false, 0x4000),
        ("sei180.mkv", false, false, 0x8000),
        ("sei270.mkv", false, false, 0xC000),
        ("seih.mkv", true, false, 0),
        ("seiv.mkv", false, true, 0),
        ("sei90h.mkv", true, false, 0x4000),
        ("sei90v.mkv", false, true, 0x4000),
        ("sei270hv.mkv", true, true, 0xC000),
    ] {
        let sei = sei_orientation(h, v, angle);
        let packets = with_sei(&packets, ls, &sei, |_, _| true);
        let mkv = write(&t.0, name, &mkv_bytes(&spec(avcc.clone()), &packets));
        assert_equal(&mkv, &[1.0, 0.2]);
    }
    // Neutrale SEI (Winkel 0, keine Spiegelung) und aufgehobene: wie ohne.
    let neutral = with_sei(&packets, ls, &sei_orientation(false, false, 0), |_, _| true);
    let mkv = write(&t.0, "sei0.mkv", &mkv_bytes(&spec(avcc.clone()), &neutral));
    assert_equal(&mkv, &[1.0]);
    // Nur an Keyframes (wie `h264_metadata=display_orientation=insert`): ffmpeg baut den Filtergraph
    // beim ersten Bild ohne Matrix neu (die Auswahl `n` beginnt neu), das ist nicht nachgebaut.
    let sei = sei_orientation(false, false, 0x4000);
    let sparse = with_sei(&packets, ls, &sei, |_, key| key);
    let mkv = write(
        &t.0,
        "sei_key.mkv",
        &mkv_bytes(&spec(avcc.clone()), &sparse),
    );
    let err = rust_err(&mkv);
    assert!(err.starts_with("unsupported:rotation"), "{err}");
    // Winkel dazwischen: ablehnen.
    let odd = with_sei(
        &packets,
        ls,
        &sei_orientation(false, false, 0x2000),
        |_, _| true,
    );
    let mkv = write(&t.0, "sei45.mkv", &mkv_bytes(&spec(avcc.clone()), &odd));
    assert!(rust_err(&mkv).starts_with("unsupported:rotation"));
    // Mal 90 Grad, mal 180: Wechsel im Strom.
    let a = with_sei(&packets, ls, &sei, |i, _| i % 2 == 0);
    let b = with_sei(
        &packets,
        ls,
        &sei_orientation(false, false, 0x8000),
        |i, _| i % 2 == 1,
    );
    let mixed: Vec<Packet> = a
        .into_iter()
        .zip(b)
        .enumerate()
        .map(|(i, (x, y))| if i % 2 == 0 { x } else { y })
        .collect();
    let mkv = write(&t.0, "sei_mixed.mkv", &mkv_bytes(&spec(avcc), &mixed));
    assert!(rust_err(&mkv).starts_with("unsupported:rotation"));
}

#[test]
fn sei_and_container_matrix_together_are_rejected() {
    if !have() {
        return;
    }
    let t = TempDir::new("seimat");
    let plain = make(&t.0, "plain.mp4", &["-pix_fmt", "yuv420p"]);
    // Matrix im Container und SEI im ersten Paket: nicht eindeutig, also abgelehnt.
    let both = t.0.join("both.mp4");
    ffmpeg(&[
        "-display_rotation",
        "90",
        "-i",
        plain.to_str().unwrap(),
        "-c",
        "copy",
        "-bsf:v",
        "h264_metadata=display_orientation=insert:rotate=90",
        both.to_str().unwrap(),
    ]);
    let err = rust_err(&both);
    assert!(err.starts_with("unsupported:rotation"), "{err}");
}

#[test]
fn container_crop() {
    if !have() {
        return;
    }
    let t = TempDir::new("crop");
    let plain = make(&t.0, "plain.mp4", &["-pix_fmt", "yuv420p"]);
    let data = std::fs::read(&plain).unwrap();
    let f = |n: u32| (n, 1u32);
    // clap-Werte: Apertur B×H (Zähler/Nenner), Versatz horizontal, vertikal; Bild 176x144.
    // Rand oben/unten/links/rechts folgt aus Mitte (w-1)/2 + Versatz ± (Apertur-1)/2.
    let cases: [(&str, [(u32, u32); 4]); 7] = [
        // 10/10/10/10 mittig.
        ("c_all.mp4", [f(156), f(124), f(0), f(0)]),
        // Nur unten 8: Apertur 176x136, Versatz y = -4 ist negativ, also oben 0: Versatz 4/-.
        // Stattdessen Apertur-Rand über gerade Versätze: oben 5 unten 0.
        ("c_top5.mp4", [f(176), f(139), f(0), (5, 2)]),
        // Links 3, rechts 0.
        ("c_left3.mp4", [f(173), f(144), (3, 2), f(0)]),
        // Rechts 6, unten 4.
        ("c_rb.mp4", [f(170), f(140), (0, 1), (0, 1)]),
        // Links 1 und rechts 2, oben 3 und unten 1.
        ("c_odd.mp4", [f(173), f(140), (0, 2), (0, 2)]),
        // Nur links 2 (gerade).
        ("c_left2.mp4", [f(174), f(144), (1, 1), f(0)]),
        // Oben 7 unten 7.
        ("c_tb7.mp4", [f(176), f(130), f(0), f(0)]),
    ];
    for (name, v) in cases {
        let clip = write(&t.0, name, &insert_clap(&data, v));
        assert_equal_both(&t.0, &clip, &[1.0, 0.2]);
    }
    // Ungerade Breite vor dem Beschnitt (stsd 175): der Beschnitt macht sie gerade (175 - 2 - 2 = 171 -> 170).
    let odd = patch_stsd_size(&data, 175, 144);
    for (name, v) in [
        ("odd_crop.mp4", [f(171), f(144), f(0), f(0)]),
        ("odd_crop_rot.mp4", [f(171), f(140), f(0), f(0)]),
    ] {
        let clip = write(&t.0, name, &insert_clap(&odd, v));
        assert_equal_both(&t.0, &clip, &[1.0]);
        let turned = remux(
            &t.0,
            &clip,
            &format!("rot_{name}"),
            &["-display_rotation", "90"],
        );
        assert_equal(&turned, &[1.0]);
    }
    // Neutrale Apertur: ffmpeg legt nichts an. Zu große Apertur: von ffmpeg verworfen.
    for (name, v) in [
        ("c_neutral.mp4", [f(176), f(144), f(0), f(0)]),
        ("c_big.mp4", [f(200), f(144), f(0), f(0)]),
    ] {
        let clip = write(&t.0, name, &insert_clap(&data, v));
        assert_equal(&clip, &[1.0]);
    }
}

#[test]
fn container_crop_combined() {
    if !have() {
        return;
    }
    let t = TempDir::new("cropcombo");
    // Beschnitt zuerst, dann Drehung (Reihenfolge der CLI), bei 4:2:0, 4:2:2 und Grau.
    for (name, pix) in [
        ("a", "yuv420p"),
        ("b", "yuv422p"),
        ("c", "gray"),
        ("d", "yuv422p10le"),
    ] {
        let plain = make(&t.0, &format!("plain_{name}.mp4"), &["-pix_fmt", pix]);
        let data = std::fs::read(&plain).unwrap();
        let clip = write(
            &t.0,
            &format!("crop_{name}.mp4"),
            &insert_clap(&data, [(168, 1), (136, 1), (0, 1), (0, 1)]),
        );
        assert_equal_both(&t.0, &clip, &[1.0]);
        let is422 = name == "b" || name == "d";
        for (tag, pre) in [
            ("rot", vec!["-display_rotation", "90"]),
            ("flip", vec!["-display_rotation", "270", "-display_hflip"]),
            ("r180", vec!["-display_rotation", "180"]),
        ] {
            let turned = remux(&t.0, &clip, &format!("crop{tag}_{name}.mp4"), &pre);
            if is422 && tag != "r180" {
                assert!(rust_err(&turned).starts_with("unsupported:rotation"));
            } else {
                assert_equal(&turned, &[1.0]);
            }
        }
    }
    // 4:2:2 mit ungerader Höhe nach dem Beschnitt (vf_crop rundet die Höhe bei 4:2:2 nicht): der
    // Tabellenpfad passt nicht, seit Etappe 4 rechnet der allgemeine Pfad auf den beschnittenen Ebenen.
    let p422 = make(&t.0, "p422.mp4", &["-pix_fmt", "yuv422p"]);
    let data = std::fs::read(&p422).unwrap();
    let clip = write(
        &t.0,
        "crop422_odd.mp4",
        &insert_clap(&data, [(176, 1), (139, 1), (0, 1), (5, 2)]),
    );
    assert_equal_both(&t.0, &clip, &[1.0, 0.2]);
}

#[test]
fn matroska_header_stripping() {
    if !have() {
        return;
    }
    let t = TempDir::new("strip");
    let plain = make(&t.0, "plain.mp4", &["-pix_fmt", "yuv420p"]);
    let (avcc, packets) = packets_of(&plain);
    let ls = usize::from(avcc[4] & 3) + 1;
    // Gemeinsamer Anfang aller Pakete: bei 4-Byte-Längen und kleinen Paketen die ersten zwei Nullbytes,
    // wie mkvmerge ihn abtrennt.
    let common = 2usize.min(ls);
    assert!(
        packets
            .iter()
            .all(|p| p.data[..common].iter().all(|&b| b == 0))
    );
    let strip = vec![0u8; common];
    let stripped: Vec<Packet> = packets
        .iter()
        .map(|p| Packet {
            pts_ms: p.pts_ms,
            key: p.key,
            data: p.data[common..].to_vec(),
        })
        .collect();
    let mut s = spec(avcc.clone());
    s.strip = Some(strip);
    let mkv = write(&t.0, "strip.mkv", &mkv_bytes(&s, &stripped));
    assert_equal(&mkv, &[1.0, 0.2]);
    // Leerer Header: nichts zu tun.
    let mut s = spec(avcc.clone());
    s.strip = Some(Vec::new());
    let mkv = write(&t.0, "strip_empty.mkv", &mkv_bytes(&s, &packets));
    assert_equal(&mkv, &[1.0]);
    // Andere Algorithmen (zlib = 0) bleiben abgelehnt.
    let mut s = spec(avcc);
    s.strip = Some(vec![1, 2, 3]);
    s.algo = 0;
    let mkv = write(&t.0, "zlib.mkv", &mkv_bytes(&s, &packets));
    assert!(rust_err(&mkv).starts_with("unsupported:content_encoding"));
}

#[test]
fn parameter_sets_only_in_the_stream() {
    if !have() {
        return;
    }
    let t = TempDir::new("inband");
    // Mit wiederholten Parametersätzen an jedem Keyframe (x264 `repeat-headers`), aber `avcC` ohne SPS/PPS.
    let src = make(
        &t.0,
        "rep.mp4",
        &[
            "-pix_fmt",
            "yuv420p",
            "-x264-params",
            "repeat-headers=1:keyint=25",
        ],
    );
    let (avcc, packets) = packets_of(&src);
    let ls = usize::from(avcc[4] & 3) + 1;
    let first = nals(&packets[0].data, ls);
    assert!(
        first.iter().any(|n| n[0] & 0x1f == 7),
        "SPS im ersten Paket"
    );
    let empty_avcc = vec![1, avcc[1], avcc[2], avcc[3], 0xFC | (ls as u8 - 1), 0xE0, 0];
    // Parametersätze an jedem Keyframe.
    let mkv = write(
        &t.0,
        "inband_all.mkv",
        &mkv_bytes(&spec(empty_avcc.clone()), &packets),
    );
    assert_equal(&mkv, &[1.0, 0.2]);
    // Parametersätze nur im ersten Paket: spätere Teile kennen sie nur über das erste Paket.
    let only_first: Vec<Packet> = packets
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let list: Vec<Vec<u8>> = nals(&p.data, ls)
                .iter()
                .filter(|n| i == 0 || !matches!(n[0] & 0x1f, 7 | 8))
                .map(|n| n.to_vec())
                .collect();
            Packet {
                pts_ms: p.pts_ms,
                key: p.key,
                data: join(&list, ls),
            }
        })
        .collect();
    let mkv = write(
        &t.0,
        "inband_first.mkv",
        &mkv_bytes(&spec(empty_avcc.clone()), &only_first),
    );
    assert_equal(&mkv, &[1.0, 0.2]);
    // Ganz ohne Parametersätze: nicht dekodierbar.
    let none: Vec<Packet> = packets
        .iter()
        .map(|p| {
            let list: Vec<Vec<u8>> = nals(&p.data, ls)
                .iter()
                .filter(|n| !matches!(n[0] & 0x1f, 7 | 8))
                .map(|n| n.to_vec())
                .collect();
            Packet {
                pts_ms: p.pts_ms,
                key: p.key,
                data: join(&list, ls),
            }
        })
        .collect();
    let mkv = write(
        &t.0,
        "inband_none.mkv",
        &mkv_bytes(&spec(empty_avcc), &none),
    );
    let src = FileSource::open(&mkv).unwrap();
    let err = oxiframe_video::hash_video(&src, &options(1.0, Mode::Full, None)).err();
    assert!(err.is_some());
}
