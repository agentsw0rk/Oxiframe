//! Etappe 5 Stufe B (`docs/plan-weitere-formate.md`): HEVC in der reinen Rust-Videokette gegen die CLI (`oxiframe hash`,
//! ffmpeg 8.1.2 mit `-cpuflags 0`). Je Fall: voll, Überspring-Modus und in Teilen zusammengesetzt, MP4 und Matroska.
//!
//! - die 18 Clips aus `crates/oxiframe-video/tests/hevc_bitexact.rs` (320x180, `libx265`), `hvc1` und `hev1`,
//! - Farbe (VUI gilt, Container nicht), Drehung per `tkhd`, Zeiten (VFR, Startzeit, Schnitt bei einem CRA),
//! - Matroska mit Header-Stripping,
//! - Ablehnungen mit festen Fehlernamen (selbstgebaute Ströme: EOS, SEI 47, Schichten, reservierte NAL-Typen, PPS mit
//!   Slice-Header-Erweiterung, `no_output_of_prior_pics`, kaputter `hvcC`, CTB 16, `dvh1`, 4:2:2/4:4:4/12 Bit),
//! - mit `OXIFRAME_HEVC_VECTORS=<Ordner>` die Konformanzvektoren (FATE) als Matroska: bitgleich oder benannt abgelehnt,
//! - mit `OXIFRAME_HEVC_CLIPS=<Ordner>` große Clips (`scripts/hevc-clips.sh`).
//!
//! Ohne `ffmpeg`/`ffprobe`/`libx265` überspringt sich jeder Test.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_ffmpeg_ref::hash_video;
use oxiframe_ffmpeg_ref::ingest::Sampling;
use oxiframe_video::{FileSource, Mode, Options};

fn have() -> bool {
    let tools = ["ffmpeg", "ffprobe"].iter().all(|tool| {
        Command::new(tool)
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    });
    let x265 = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libx265"));
    if !(tools && x265) {
        eprintln!("ffmpeg/ffprobe/libx265 fehlen: Test übersprungen");
    }
    tools && x265
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let base = std::env::var_os("OXIFRAME_HEVC_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("oxiframe-hevc-{tag}-{}", std::process::id()));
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

/// Rust-Kette gleich CLI: voll, Überspring-Modus und in Teilen (voll und Überspringen).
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
        for parts in [3u32, 5] {
            let mut all = Vec::new();
            for k in 0..parts {
                let report =
                    oxiframe_video::hash_video(&src, &options(sph, mode, Some((k, parts))))
                        .unwrap_or_else(|e| panic!("{} Teil {k}/{parts}: {e}", name(path)));
                all.extend(report.frames);
            }
            all.sort_by_key(|f| f.frame);
            assert_eq!(
                serde_json::to_string(&all).unwrap(),
                expected,
                "{} {parts} Teile {mode:?}",
                name(path)
            );
        }
    }
}

fn remux(dir: &Path, input: &Path, out: &str, pre: &[&str]) -> PathBuf {
    let out = dir.join(out);
    let mut all: Vec<&str> = pre.to_vec();
    all.extend_from_slice(&["-i", input.to_str().unwrap(), "-c", "copy"]);
    all.push(out.to_str().unwrap());
    ffmpeg(&all);
    out
}

// ---------------------------------------------------------------------------------------------
// Clips

/// (Name, Pixelformat, x265-Parameter, ffmpeg-Zusatzargumente, Endung); wie in `hevc_bitexact.rs`.
const CASES: &[(&str, &str, &str, &[&str], &str)] = &[
    ("main8", "yuv420p", "", &[], "mp4"),
    ("main10", "yuv420p10le", "", &[], "mp4"),
    (
        "pyramid",
        "yuv420p",
        "bframes=8:b-pyramid=1:ref=5",
        &[],
        "mp4",
    ),
    ("slices", "yuv420p", "slices=4", &[], "mp4"),
    ("wpp", "yuv420p", "wpp=1", &[], "mp4"),
    ("nowpp_nosao", "yuv420p", "wpp=0:no-sao=1", &[], "mp4"),
    (
        "sao_deblock_off",
        "yuv420p",
        "sao=1:no-deblock=1",
        &[],
        "mkv",
    ),
    (
        "closed_gop",
        "yuv420p",
        "keyint=20:no-open-gop=1",
        &[],
        "mp4",
    ),
    (
        "open_gop",
        "yuv420p",
        "keyint=20:min-keyint=20:open-gop=1:bframes=6",
        &[],
        "mkv",
    ),
    ("interlaced", "yuv420p", "interlace=tff", &[], "mp4"),
    (
        "full_range",
        "yuv420p",
        "range=full",
        &["-color_range", "pc"],
        "mp4",
    ),
    (
        "bt2020_10",
        "yuv420p10le",
        "colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc",
        &[],
        "mkv",
    ),
    ("bt601", "yuv420p", "colormatrix=smpte170m", &[], "mp4"),
    ("bt709_10", "yuv420p10le", "colormatrix=bt709", &[], "mp4"),
    ("weighted", "yuv420p", "weightp=2:weightb=1", &[], "mp4"),
    (
        "tskip_amp_rect",
        "yuv420p",
        "tskip=1:amp=1:rect=1:tu-intra-depth=3",
        &[],
        "mp4",
    ),
    ("lossless", "yuv420p", "lossless=1", &[], "mp4"),
    ("scenecuts", "yuv420p", "scenecut=60:keyint=15", &[], "mp4"),
    ("ctu64_bframes0", "yuv420p", "ctu=64:bframes=0", &[], "mp4"),
];

/// 320x180 mit Rauschen (Zufallsdaten decken Randfälle der Wandlung ab), `frames` Bilder bei 25/s.
fn encode(dir: &Path, name: &str, pix: &str, params: &str, tag: &str, extra: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let x265 = format!("log-level=error:{params}");
    let mut args = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=25",
        "-vf",
        "noise=alls=6:allf=t",
        "-frames:v",
        "48",
        "-pix_fmt",
        pix,
        "-c:v",
        "libx265",
        "-preset",
        "fast",
        "-crf",
        "26",
        "-tag:v",
        tag,
        "-x265-params",
        &x265,
    ];
    args.extend_from_slice(extra);
    args.push(out.to_str().unwrap());
    ffmpeg(&args);
    out
}

#[test]
fn eighteen_clips_equal_cli() {
    if !have() {
        return;
    }
    let t = TempDir::new("c18");
    for (n, pix, params, extra, ext) in CASES {
        let tag = if *n == "ctu64_bframes0" {
            "hev1"
        } else {
            "hvc1"
        };
        let clip = encode(&t.0, &format!("{n}.{ext}"), pix, params, tag, extra);
        assert_equal(&clip, &[0.2, 1.0]);
        // Dieselben Pakete im anderen Container.
        let other = if *ext == "mp4" { "mkv" } else { "mp4" };
        if *n != "ctu64_bframes0" {
            // (`hev1` im Matroska wäre dasselbe; die Quelle ist der Strom)
            let again = remux(&t.0, &clip, &format!("{n}_x.{other}"), &[]);
            assert_equal(&again, &[0.2]);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Farbe

#[test]
fn colour_comes_from_vui_not_container() {
    if !have() {
        return;
    }
    let t = TempDir::new("colour");
    let base = encode(&t.0, "base.mp4", "yuv420p", "", "hvc1", &[]);
    // Container ohne VUI: Bereich und Matrix des Containers gelten nicht (gemessen).
    for (i, args) in [
        &["-colorspace", "bt709", "-color_range", "pc"][..],
        &["-colorspace", "smpte170m", "-color_range", "pc"][..],
        &["-colorspace", "bt2020nc", "-color_range", "tv"][..],
    ]
    .iter()
    .enumerate()
    {
        let mkv = remux(&t.0, &base, &format!("c{i}.mkv"), args);
        assert_equal(&mkv, &[0.2]);
    }
    // VUI per Bitstrom-Filter: Vollbereich, BT.709 / BT.2020 / BT.601.
    for (i, md) in [
        "video_full_range_flag=1:colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1",
        "video_full_range_flag=0:colour_primaries=9:transfer_characteristics=14:matrix_coefficients=9",
        "video_full_range_flag=1:colour_primaries=5:transfer_characteristics=6:matrix_coefficients=5",
        "video_full_range_flag=0:colour_primaries=2:transfer_characteristics=2:matrix_coefficients=2",
    ]
    .iter()
    .enumerate()
    {
        let bsf = format!("hevc_metadata={md}");
        let mp4 = remux(&t.0, &base, &format!("v{i}.mp4"), &["-bsf:v", &bsf]);
        assert_equal(&mp4, &[0.2]);
    }
    // Matrix, die die Kette nicht kennt (RGB, 0): benannt abgelehnt wie bei H.264, die CLI rechnet trotzdem.
    let bsf = "hevc_metadata=video_full_range_flag=0:colour_primaries=1:transfer_characteristics=1:matrix_coefficients=0";
    let rgb = remux(&t.0, &base, "rgb.mp4", &["-bsf:v", bsf]);
    assert!(
        rust_err(&rgb).starts_with("unsupported:color_matrix"),
        "{}",
        rust_err(&rgb)
    );
}

#[test]
fn rotation_by_container_matrix() {
    if !have() {
        return;
    }
    let t = TempDir::new("rot");
    let base = encode(&t.0, "base.mp4", "yuv420p", "slices=2", "hvc1", &[]);
    for r in ["90", "180", "270"] {
        let out = t.0.join(format!("rot{r}.mp4"));
        ffmpeg(&[
            "-display_rotation",
            r,
            "-i",
            base.to_str().unwrap(),
            "-c",
            "copy",
            out.to_str().unwrap(),
        ]);
        assert_equal(&out, &[0.2]);
    }
    // 10 Bit mit Drehung: wie bei H.264 abgelehnt (allgemeiner swscale-Pfad).
    let ten = encode(&t.0, "ten.mp4", "yuv420p10le", "", "hvc1", &[]);
    let out = t.0.join("ten90.mp4");
    ffmpeg(&[
        "-display_rotation",
        "90",
        "-i",
        ten.to_str().unwrap(),
        "-c",
        "copy",
        out.to_str().unwrap(),
    ]);
    assert!(rust_err(&out).starts_with("unsupported:rotation"));
}

// ---------------------------------------------------------------------------------------------
// Zeiten

#[test]
fn timestamps_vfr_offset_and_cut() {
    if !have() {
        return;
    }
    let t = TempDir::new("time");
    let vfr = t.0.join("vfr.mkv");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=25",
        "-vf",
        "noise=alls=6:allf=t,select='lt(mod(n,10),7)'",
        "-fps_mode",
        "vfr",
        "-frames:v",
        "100",
        "-pix_fmt",
        "yuv420p",
        "-c:v",
        "libx265",
        "-preset",
        "fast",
        "-crf",
        "26",
        "-x265-params",
        "log-level=error:bframes=4:keyint=30",
        vfr.to_str().unwrap(),
    ]);
    assert_equal(&vfr, &[0.2]);
    let vfr_mp4 = t.0.join("vfr.mp4");
    ffmpeg(&[
        "-i",
        vfr.to_str().unwrap(),
        "-c",
        "copy",
        "-fps_mode",
        "passthrough",
        vfr_mp4.to_str().unwrap(),
    ]);
    assert_equal(&vfr_mp4, &[0.2]);
    // Startzeit ungleich 0 mit B-Bildern.
    let off_mkv = remux(&t.0, &vfr, "off.mkv", &["-itsoffset", "3.5"]);
    assert_equal(&off_mkv, &[0.2]);
    let off_mp4 = remux(&t.0, &vfr, "off.mp4", &["-output_ts_offset", "7.2"]);
    assert_equal(&off_mp4, &[0.2]);
    // Offene GOP, bei einem CRA geschnitten (Stromanfang mit RASL-Bildern, die ffmpeg verwirft).
    let open = encode(
        &t.0,
        "open.mp4",
        "yuv420p",
        "keyint=25:min-keyint=25:open-gop=1:bframes=6",
        "hvc1",
        &["-t", "4"],
    );
    let cut = remux(&t.0, &open, "cut.mp4", &["-ss", "1.0"]);
    assert_equal(&cut, &[0.04, 0.2]);
    // Matroska: Bilder vor dem ersten IRAP in Anzeigereihenfolge (Startzeit-Regel nicht belegt): benannt abgelehnt.
    let cut_mkv = remux(
        &t.0,
        &open,
        "cut.mkv",
        &["-ss", "1.0", "-avoid_negative_ts", "make_zero"],
    );
    let err = rust_err(&cut_mkv);
    assert!(err.starts_with("unsupported:start_time"), "{err}");
}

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
#[derive(Clone)]
struct Packet {
    pts_ms: i64,
    key: bool,
    data: Vec<u8>,
}

struct MkvSpec {
    width: u32,
    height: u32,
    /// `CodecPrivate` (`hvcC`).
    private: Vec<u8>,
    /// Header-Stripping: `ContentCompSettings` (Algorithmus 3).
    strip: Option<Vec<u8>>,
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
        element(0x86, b"V_MPEGH/ISO/HEVC"),
        element(0x63A2, &spec.private),
        uint_element(0x23_E383, spec.frame_ns),
    ];
    if let Some(settings) = &spec.strip {
        let compression = element(
            0x5034,
            &[uint_element(0x4254, 3), element(0x4255, settings)].concat(),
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
        let base = packets[i].pts_ms.max(0);
        let mut body = uint_element(0xE7, base.max(0) as u64);
        let mut n = 0;
        while i < packets.len() && n < 60 && (packets[i].pts_ms - base).abs() < 30_000 {
            let p = &packets[i];
            let mut block = vec![0x81];
            block.extend_from_slice(&((p.pts_ms - base) as i16).to_be_bytes());
            block.push(if p.key { 0x80 } else { 0 });
            block.extend_from_slice(&p.data);
            body.extend(element(0xA3, &block));
            i += 1;
            n += 1;
        }
        clusters.extend(element(0x1F43_B675, &body));
    }
    let segment = element(0x1853_8067, &[info, tracks, clusters].concat());
    [ebml, segment].concat()
}

fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

/// Pakete (Zeit in ms) und `hvcC` eines Clips, gelesen mit der Rust-Kette selbst.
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
fn nals(data: &[u8], ls: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut p = 0;
    while p + ls <= data.len() {
        let n = data[p..p + ls]
            .iter()
            .fold(0usize, |a, &b| a << 8 | b as usize);
        out.push(data[p + ls..p + ls + n].to_vec());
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

fn is_vcl(nal: &[u8]) -> bool {
    (nal[0] >> 1) & 0x3f <= 31
}

fn spec(private: Vec<u8>) -> MkvSpec {
    MkvSpec {
        width: 320,
        height: 180,
        private,
        strip: None,
        frame_ns: 40_000_000,
    }
}

/// `hvcC` ohne Parametersatz-Arrays (alles im Strom, wie `hev1`), Längenfeld 4 Bytes.
fn hvcc_empty() -> Vec<u8> {
    let mut d = vec![0u8; 23];
    d[0] = 1;
    d[1] = 1;
    d[2] = 0x60;
    d[12] = 93;
    d[13] = 0xF0;
    d[15] = 0xFC;
    d[16] = 0xFD;
    d[17] = 0xF8;
    d[18] = 0xF8;
    d[21] = 0x0F;
    d
}

/// Ändert die Pakete eines x265-Clips mit `edit(Paketnummer, NALs)` und schreibt Matroska.
fn mutated(t: &Path, clip: &Path, out: &str, edit: impl Fn(usize, &mut Vec<Vec<u8>>)) -> PathBuf {
    let (hvcc, packets) = packets_of(clip);
    let edited: Vec<Packet> = packets
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut list = nals(&p.data, 4);
            edit(i, &mut list);
            Packet {
                data: join(&list, 4),
                ..p.clone()
            }
        })
        .collect();
    write(t, out, &mkv_bytes(&spec(hvcc), &edited))
}

#[test]
fn matroska_header_stripping_and_inband_parameter_sets() {
    if !have() {
        return;
    }
    let t = TempDir::new("strip");
    let clip = encode(&t.0, "a.mp4", "yuv420p", "bframes=6:keyint=20", "hvc1", &[]);
    let (hvcc, packets) = packets_of(&clip);
    // Unverändert: gleiche Pakete, neuer Matroska-Rahmen.
    let plain = write(&t.0, "plain.mkv", &mkv_bytes(&spec(hvcc.clone()), &packets));
    assert_equal(&plain, &[0.2]);
    // Header-Stripping: das erste Längenbyte (immer 0) entfällt in jedem Paket.
    let stripped: Vec<Packet> = packets
        .iter()
        .map(|p| Packet {
            data: p.data[1..].to_vec(),
            ..p.clone()
        })
        .collect();
    let mut s = spec(hvcc.clone());
    s.strip = Some(vec![0]);
    let strip = write(&t.0, "strip.mkv", &mkv_bytes(&s, &stripped));
    assert_equal(&strip, &[0.2]);
    // `hvcC` ohne Arrays: VPS/SPS/PPS stehen im ersten Paket (`hev1`); hier aus dem `hvcC` in das Paket verschoben.
    let h = oxiframe_video::hevc::parse_hvcc(&hvcc).unwrap();
    let mut first = h.nals.clone();
    first.extend(nals(&packets[0].data, 4));
    let mut moved = packets.clone();
    moved[0].data = join(&first, 4);
    let inband = write(&t.0, "inband.mkv", &mkv_bytes(&spec(hvcc_empty()), &moved));
    assert_equal(&inband, &[0.2]);
}

// ---------------------------------------------------------------------------------------------
// Ablehnungen

/// NAL mit Kopf (Typ, Schicht, `temporal_id`) und Nutzdaten.
fn nal(ty: u8, layer: u8, tid: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![(ty << 1) | (layer >> 5), ((layer & 31) << 3) | (tid + 1)];
    v.extend_from_slice(payload);
    v
}

struct BitWriter {
    bytes: Vec<u8>,
    n: usize,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            n: 0,
        }
    }
    fn bit(&mut self, b: bool) {
        if self.n.is_multiple_of(8) {
            self.bytes.push(0);
        }
        if b {
            *self.bytes.last_mut().unwrap() |= 0x80 >> (self.n % 8);
        }
        self.n += 1;
    }
    fn bits(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.bit(v >> i & 1 == 1);
        }
    }
    fn ue(&mut self, v: u32) {
        let x = v as u64 + 1;
        let len = 64 - x.leading_zeros();
        self.bits(0, len - 1);
        for i in (0..len).rev() {
            self.bit(x >> i & 1 == 1);
        }
    }
    fn finish(mut self) -> Vec<u8> {
        self.bit(true);
        while !self.n.is_multiple_of(8) {
            self.bit(false);
        }
        // Emulation-Prevention
        let mut out = Vec::new();
        let mut zeros = 0;
        for b in self.bytes {
            if zeros >= 2 && b <= 3 {
                out.push(3);
                zeros = 0;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            out.push(b);
        }
        out
    }
}

/// PPS 0 (SPS 0) mit `slice_segment_header_extension_present_flag = 1`.
fn pps_with_extension() -> Vec<u8> {
    let mut w = BitWriter::new();
    w.ue(0); // pps id
    w.ue(0); // sps id
    w.bits(0, 1 + 1 + 3 + 1 + 1); // dependent, output_flag, extra bits, sign hiding, cabac_init
    w.ue(0);
    w.ue(0);
    w.ue(0); // init_qp_minus26 = se(0)
    w.bits(0, 2);
    w.bits(0, 1); // cu_qp_delta
    w.ue(0);
    w.ue(0); // cb, cr
    w.bits(0, 4);
    w.bits(0, 2); // tiles, entropy sync
    w.bits(0, 1); // loop filter across slices
    w.bits(0, 1); // deblocking control
    w.bits(0, 1); // scaling list
    w.bits(0, 1); // lists modification
    w.ue(0);
    w.bits(1, 1); // slice_segment_header_extension_present_flag
    w.bits(0, 1);
    nal(34, 0, 0, &w.finish())
}

#[test]
fn rejections_have_fixed_names() {
    if !have() {
        return;
    }
    let t = TempDir::new("rej");
    let clip = encode(
        &t.0,
        "a.mp4",
        "yuv420p",
        "bframes=6:keyint=20:min-keyint=20:no-open-gop=1",
        "hvc1",
        &[],
    );
    let first_vcl = |l: &Vec<Vec<u8>>| l.iter().position(|n| is_vcl(n)).unwrap();
    let cases: Vec<(&str, PathBuf, &str)> = vec![
        (
            "eos_mid",
            mutated(&t.0, &clip, "eos.mkv", |i, l| {
                if i == 10 {
                    l.push(nal(36, 0, 0, &[]));
                }
            }),
            "unsupported:hevc_eos",
        ),
        (
            "eob_mid",
            mutated(&t.0, &clip, "eob.mkv", |i, l| {
                if i == 10 {
                    l.push(nal(37, 0, 0, &[]));
                }
            }),
            "unsupported:hevc_eos",
        ),
        (
            "sei47",
            mutated(&t.0, &clip, "sei47.mkv", |i, l| {
                if i == 0 {
                    let at = first_vcl(l);
                    l.insert(at, nal(39, 0, 0, &[47, 3, 0x08, 0x00, 0x00, 0x80]));
                }
            }),
            "unsupported:hevc_sei47",
        ),
        (
            "layer1",
            mutated(&t.0, &clip, "layer1.mkv", |i, l| {
                if i == 3 {
                    l.push(nal(39, 1, 0, &[5, 1, 0, 0x80]));
                }
            }),
            "unsupported:hevc_layers",
        ),
        (
            "reserved_nut",
            mutated(&t.0, &clip, "nut41.mkv", |i, l| {
                if i == 3 {
                    l.push(nal(41, 0, 0, &[1, 2, 3]));
                }
            }),
            "unsupported:hevc_nal_type",
        ),
        (
            "unspecified_nut",
            mutated(&t.0, &clip, "nut62.mkv", |i, l| {
                if i == 3 {
                    l.push(nal(62, 0, 0, &[1, 2, 3]));
                }
            }),
            "unsupported:hevc_nal_type",
        ),
        (
            "reserved_vcl",
            mutated(&t.0, &clip, "vcl22.mkv", |i, l| {
                if i == 3 {
                    l.push(nal(22, 0, 0, &[0x80, 1, 2]));
                }
            }),
            "unsupported:hevc_nal_type",
        ),
        (
            "header_extension",
            mutated(&t.0, &clip, "ext.mkv", |i, l| {
                if i == 0 {
                    // PPS 0 ersetzen; die nächste Zeile nimmt die alte
                    let at = first_vcl(l);
                    l.insert(at, pps_with_extension());
                }
            }),
            "unsupported:hevc_slice_header_extension",
        ),
        (
            "no_output_of_prior_pics",
            mutated(&t.0, &clip, "noprior.mkv", |i, l| {
                // zweites IDR (Paket 20): Bit 6 von Byte 2 = no_output_of_prior_pics_flag
                if i == 20 {
                    let at = first_vcl(l);
                    if (l[at][0] >> 1) & 0x3f == 19 || (l[at][0] >> 1) & 0x3f == 20 {
                        l[at][2] |= 0x40;
                    }
                }
            }),
            "unsupported:hevc_no_output_of_prior_pics",
        ),
        (
            "no_leading_irap",
            {
                let (hvcc, packets) = packets_of(&clip);
                write(&t.0, "noirap.mkv", &mkv_bytes(&spec(hvcc), &packets[3..]))
            },
            "unsupported:no_leading_irap",
        ),
    ];
    for (n, path, want) in &cases {
        let err = rust_err(path);
        assert!(err.starts_with(want), "{n}: {err} (erwartet {want})");
    }
    // Kein Fall der Liste ist ein Panik-/Hänger-Fall der CLI; EOS am Ende dagegen ist erlaubt.
    let eos_end = mutated(&t.0, &clip, "eos_end.mkv", |i, l| {
        if i == 47 {
            l.push(nal(36, 0, 0, &[]));
        }
    });
    let ok = rust(&eos_end, 0.2, Mode::Full);
    assert!(ok.starts_with('['), "{ok}");
    assert_eq!(ok, cli(&eos_end, 0.2));
}

#[test]
fn broken_hvcc_is_named() {
    if !have() {
        return;
    }
    let t = TempDir::new("hvcc");
    let clip = encode(&t.0, "a.mp4", "yuv420p", "", "hvc1", &[]);
    let (hvcc, packets) = packets_of(&clip);
    let mk = |n: &str, private: Vec<u8>| {
        let p = write(&t.0, n, &mkv_bytes(&spec(private), &packets));
        rust_err(&p)
    };
    let mut v2 = hvcc.clone();
    v2[0] = 2;
    assert!(mk("v2.mkv", v2).starts_with("unsupported:hvcc"));
    let e = mk("short.mkv", hvcc[..20].to_vec());
    assert!(e.starts_with("invalid:hvcC"), "{e}");
    let e = mk("cut.mkv", hvcc[..hvcc.len() - 5].to_vec());
    assert!(e.starts_with("invalid:hvcC"), "{e}");
    // Array-Typ passt nicht zum NAL-Typ
    let mut bad = hvcc.clone();
    bad[23] = (bad[23] & 0xC0) | 34;
    let e = mk("type.mkv", bad);
    assert!(e.starts_with("invalid:hvcC"), "{e}");
    // Array mit fremdem Typ (VCL)
    let mut vcl = hvcc.clone();
    vcl[23] = (vcl[23] & 0xC0) | 1;
    let e = mk("vcl.mkv", vcl);
    assert!(e.starts_with("unsupported:hevc_nal_type"), "{e}");
    // ohne hvcC
    let mut s = spec(Vec::new());
    s.private = Vec::new();
    let p = write(&t.0, "none.mkv", &mkv_bytes(&s, &packets));
    assert!(rust_err(&p).starts_with("invalid:"), "{}", rust_err(&p));
}

#[test]
fn format_rejections() {
    if !have() {
        return;
    }
    let t = TempDir::new("fmt");
    // CTB 16 (Dekoder rechnet mit SAO + Deblocking nicht bitgleich)
    let ctb16 = encode(
        &t.0,
        "ctb16.mp4",
        "yuv420p",
        "ctu=16:min-cu-size=8",
        "hvc1",
        &[],
    );
    assert!(rust_err(&ctb16).starts_with("unsupported:hevc_ctb16"));
    // Pixelformate und Tiefen (x265 schreibt dafür RExt-Profile, geprüft wird zuerst das Format)
    for (n, pix, want) in [
        ("p422.mp4", "yuv422p", "unsupported:pix_fmt"),
        ("p444.mp4", "yuv444p", "unsupported:pix_fmt"),
        ("p12.mp4", "yuv420p12le", "unsupported:bit_depth"),
        ("p422_10.mp4", "yuv422p10le", "unsupported:pix_fmt"),
        ("gray.mp4", "gray", "unsupported:pix_fmt"),
    ] {
        let clip = encode(&t.0, n, pix, "", "hvc1", &[]);
        let e = rust_err(&clip);
        assert!(e.starts_with(want), "{n}: {e}");
    }
    // Dolby Vision (Sample-Eintrag dvh1): Name im Eintrag ersetzen
    let ok = encode(&t.0, "dv.mp4", "yuv420p", "", "hvc1", &[]);
    let mut d = std::fs::read(&ok).unwrap();
    let at = d.windows(4).rposition(|w| w == b"hvc1").unwrap();
    d[at..at + 4].copy_from_slice(b"dvh1");
    let p = write(&t.0, "dvh1.mp4", &d);
    assert!(rust_err(&p).starts_with("unsupported:dolby_vision"));
    // Andere Sample-Einträge als hvc1/hev1
    d[at..at + 4].copy_from_slice(b"hvc2");
    let p = write(&t.0, "hvc2.mp4", &d);
    assert!(rust_err(&p).starts_with("unsupported:codec"));
}

// ---------------------------------------------------------------------------------------------
// Konformanzvektoren (FATE) und große Clips

/// Annex-B-Strom in NAL-Einheiten (ohne Startcodes).
fn split_annexb(d: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= d.len() {
        if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut e = starts.get(k + 1).map_or(d.len(), |&n| n - 3);
        while e > s && d[e - 1] == 0 {
            e -= 1;
        }
        if e > s + 2 {
            out.push(&d[s..e]);
        }
    }
    out
}

/// Zugriffseinheiten: ein Bild je Paket (Dekodierreihenfolge).
fn access_units(nals: &[&[u8]]) -> Vec<Vec<Vec<u8>>> {
    let mut aus: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut seen_vcl = false;
    for n in nals {
        let ty = (n[0] >> 1) & 0x3f;
        let first_slice = ty <= 31 && n.len() > 2 && n[2] & 0x80 != 0;
        let starts_au = if ty <= 31 {
            first_slice && seen_vcl
        } else {
            matches!(ty, 32..=35 | 39 | 41..=44 | 48..=55) && seen_vcl
        };
        if aus.is_empty() || starts_au {
            aus.push(Vec::new());
            seen_vcl = false;
        }
        if ty <= 31 {
            seen_vcl = true;
        }
        aus.last_mut().unwrap().push(n.to_vec());
    }
    aus
}

/// Matroska aus einem Annex-B-Strom. Die Zeiten (Anzeigereihenfolge) kommen aus der POC, die der Scan der Kette liefert
/// (zwei Läufe: erst mit Platzhalterzeiten, dann mit den berechneten).
fn mkv_from_annexb(dir: &Path, name: &str, data: &[u8]) -> Option<PathBuf> {
    let nals = split_annexb(data);
    let aus = access_units(&nals);
    if aus.is_empty() {
        return None;
    }
    let mut packets: Vec<Packet> = aus
        .iter()
        .enumerate()
        .map(|(i, au)| {
            let key = au.iter().any(|n| {
                let ty = (n[0] >> 1) & 0x3f;
                (16..=23).contains(&ty)
            });
            Packet {
                pts_ms: i as i64 * 40,
                key,
                data: join(au, 4),
            }
        })
        .collect();
    let private = hvcc_empty();
    let path = write(dir, name, &mkv_bytes(&spec(private.clone()), &packets));
    // Scan für POC und Sequenzgrenzen; scheitert er, bleibt die Reihenfolge, die Kette lehnt dann ohnehin ab.
    let src = FileSource::open(&path).ok()?;
    let track = oxiframe_video::demux::open(&src).ok()?;
    if let Ok(scan) = oxiframe_video::hevc::scan(&src, &track) {
        let mut base = 0i64;
        let mut max = i64::MIN;
        let mut times = Vec::new();
        for p in &scan.pics {
            if p.new_cvs {
                base = if max == i64::MIN { 0 } else { max + 1 };
            }
            let v = base + i64::from(p.poc);
            max = max.max(v);
            times.push(v);
        }
        let min = times.iter().copied().min().unwrap_or(0);
        for (p, v) in packets.iter_mut().zip(times) {
            p.pts_ms = (v - min) * 40;
        }
        std::fs::write(&path, mkv_bytes(&spec(private), &packets)).unwrap();
    }
    Some(path)
}

/// Bekannte Abweichungen des Dekoders (`docs/plan-weitere-formate.md`, Etappe 5 Stufe A/B), die die Kette benannt ablehnen muss.
const MUST_REJECT: &[(&str, &str)] = &[
    ("ENTP_A_LG_2.bit", "unsupported:hevc_missing_reference"),
    ("ENTP_B_LG_2.bit", "unsupported:hevc_missing_reference"),
    ("NUT_A_ericsson_4.bit", "unsupported:hevc_missing_reference"),
    ("TSKIP_A_MS_2.bit", "unsupported:hevc_missing_reference"),
    ("NUT_A_ericsson_5.bit", "unsupported:hevc_missing_reference"),
    ("RPS_D_ericsson_5.bit", "unsupported:hevc_missing_reference"),
    ("RPS_D_ericsson_6.bit", "unsupported:hevc_missing_reference"),
    (
        "TSUNEQBD_A_MAIN10_Technicolor_2.bit",
        "unsupported:bit_depth",
    ),
];

#[test]
fn conformance_vectors() {
    let Some(dir) = std::env::var_os("OXIFRAME_HEVC_VECTORS") else {
        eprintln!("OXIFRAME_HEVC_VECTORS nicht gesetzt: Test übersprungen");
        return;
    };
    if !have() {
        return;
    }
    let t = TempDir::new("vec");
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    // `OXIFRAME_HEVC_FROM=<Name>` setzt nach einem Abbruch an dieser Stelle fort; `OXIFRAME_HEVC_ONLY=<Teilname>` wählt aus.
    if let Some(from) = std::env::var_os("OXIFRAME_HEVC_FROM") {
        let from = from.to_string_lossy().into_owned();
        files.retain(|f| name(f) >= from);
    }
    if let Some(only) = std::env::var_os("OXIFRAME_HEVC_ONLY") {
        let only = only.to_string_lossy().into_owned();
        files.retain(|f| name(f).contains(&only));
    }
    let (mut same, mut rejected, mut bad) = (0, 0, Vec::new());
    for f in &files {
        let n = name(f);
        let data = std::fs::read(f).unwrap();
        let Some(mkv) = mkv_from_annexb(&t.0, "v.mkv", &data) else {
            eprintln!("{n}: kein Strom");
            continue;
        };
        if let Some(keep) = std::env::var_os("OXIFRAME_HEVC_KEEP") {
            let _ = std::fs::create_dir_all(&keep);
            let _ = std::fs::copy(&mkv, PathBuf::from(&keep).join(format!("{n}.mkv")));
        }
        let src = FileSource::open(&mkv).unwrap();
        let mine = oxiframe_video::hash_video(&src, &options(0.0, Mode::Full, None));
        let reference = hash_video(
            &mkv,
            Sampling {
                seconds_per_hash: 0.0,
                downsample: None,
            },
        )
        .ok()
        .map(|f| serde_json::to_string(&f).unwrap());
        let line = match (&mine, &reference) {
            (Ok(r), Some(c)) if serde_json::to_string(&r.frames).unwrap() == *c => {
                same += 1;
                // Überspringen und Teile auf denselben Vektoren
                let skip = oxiframe_video::hash_video(&src, &options(0.0, Mode::SkipNonRef, None))
                    .map(|r| serde_json::to_string(&r.frames).unwrap());
                let mut parts = Vec::new();
                for k in 0..4 {
                    if let Ok(r) =
                        oxiframe_video::hash_video(&src, &options(0.0, Mode::Full, Some((k, 4))))
                    {
                        parts.extend(r.frames);
                    }
                }
                parts.sort_by_key(|f: &oxiframe_core::hash::FrameHash| f.frame);
                let ok_skip = skip.as_ref().is_ok_and(|s| s == c);
                let ok_parts = serde_json::to_string(&parts).unwrap() == *c;
                if !(ok_skip && ok_parts) {
                    bad.push(format!("{n}: skip {ok_skip} teile {ok_parts}"));
                }
                format!("{n}: gleich (skip {ok_skip}, 4 Teile {ok_parts})")
            }
            (Err(e), _) => {
                rejected += 1;
                format!("{n}: abgelehnt {e}")
            }
            (Ok(_), None) => {
                bad.push(format!("{n}: CLI scheitert, Kette liefert"));
                format!("{n}: CLI scheitert, Kette liefert Hashes")
            }
            (Ok(_), Some(_)) => {
                bad.push(format!("{n}: ABWEICHUNG"));
                format!("{n}: ABWEICHUNG")
            }
        };
        eprintln!("{line}");
    }
    for (n, want) in MUST_REJECT {
        let Some(f) = files.iter().find(|f| name(f) == *n) else {
            continue;
        };
        let data = std::fs::read(f).unwrap();
        let mkv = mkv_from_annexb(&t.0, "r.mkv", &data).unwrap();
        let src = FileSource::open(&mkv).unwrap();
        let e = oxiframe_video::hash_video(&src, &options(0.0, Mode::Full, None))
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        if !e.starts_with(want) {
            bad.push(format!("{n}: erwartet {want}, war {e:?}"));
        }
    }
    eprintln!(
        "{} Vektoren: {same} bitgleich, {rejected} abgelehnt, {} Abweichungen",
        files.len(),
        bad.len()
    );
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn big_clips() {
    let Some(dir) = std::env::var_os("OXIFRAME_HEVC_CLIPS") else {
        eprintln!("OXIFRAME_HEVC_CLIPS nicht gesetzt: Test übersprungen");
        return;
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "mp4" || e == "mkv"))
        .collect();
    files.sort();
    for f in &files {
        assert_equal(f, &[0.5, 2.0]);
        eprintln!("{}: gleich", name(f));
    }
}

// ---------------------------------------------------------------------------------------------
// Container-Beschnitt (MP4 `clap`)

fn be32(d: &[u8], p: usize) -> usize {
    u32::from_be_bytes(d[p..p + 4].try_into().unwrap()) as usize
}

fn find_box(d: &[u8], mut p: usize, end: usize, name: &[u8; 4]) -> usize {
    while p + 8 <= end {
        if &d[p + 4..p + 8] == name {
            return p;
        }
        p += be32(d, p);
    }
    panic!("Box {} fehlt", String::from_utf8_lossy(name));
}

/// Hängt eine `clap`-Box hinter den `hvc1`-Eintrag (wie `insert_clap` in `reject.rs`); `mdat` muss vor `moov` liegen.
fn insert_clap(data: &[u8], aperture: (u32, u32), offset: (u32, u32)) -> Vec<u8> {
    let mut d = data.to_vec();
    let mut path = Vec::new();
    let (mut start, mut end) = (0, d.len());
    for name in [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"] {
        let p = find_box(&d, start, end, name);
        path.push(p);
        (start, end) = (p + 8, p + be32(&d, p));
    }
    let entry = find_box(&d, start + 8, end, b"hvc1");
    path.push(entry);
    let at = entry + be32(&d, entry);
    let mut clap = vec![0, 0, 0, 40];
    clap.extend(b"clap");
    for n in [aperture.0, aperture.1, offset.0, offset.1] {
        clap.extend(n.to_be_bytes());
        clap.extend(1u32.to_be_bytes());
    }
    d.splice(at..at, clap);
    for p in path {
        let size = (be32(&d, p) + 40) as u32;
        d[p..p + 4].copy_from_slice(&size.to_be_bytes());
    }
    d
}

#[test]
fn container_crop_clap() {
    if !have() {
        return;
    }
    let t = TempDir::new("clap");
    for (pix, name) in [("yuv420p", "c8.mp4"), ("yuv420p10le", "c10.mp4")] {
        let base = encode(&t.0, name, pix, "slices=2", "hvc1", &[]);
        let data = std::fs::read(&base).unwrap();
        let cropped = write(
            &t.0,
            &format!("clap_{name}"),
            &insert_clap(&data, (300, 170), (0, 0)),
        );
        assert_equal(&cropped, &[0.2]);
        let src = FileSource::open(&cropped).unwrap();
        let r = oxiframe_video::hash_video(&src, &options(0.2, Mode::Full, None)).unwrap();
        assert_eq!((r.stats.width, r.stats.height), (300, 170), "{name}");
    }
}
