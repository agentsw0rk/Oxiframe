//! Etappe 3, Punkt 1: MPEG-2-Video in Matroska (`V_MPEG2`). Die Hash-Liste von `oxiframe-video` muss
//! Zeichen für Zeichen gleich der von `oxiframe hash` (ffmpeg) sein: voll, Überspring-Modus und in
//! 3 Teilen. Geprüft: 4:2:0 progressiv und interlaced (TFF/BFF), mit und ohne B-Bilder, offene und
//! geschlossene GOP, offener Anfang (führende B-Bilder werden verworfen), 25 und 29,97 Bilder/s,
//! Audio- und Untertitelspuren vor dem Video, Farbangaben im Container, Live-Matroska, dazu ein
//! eigener Matroska-Schreiber für Fälle ohne `CodecPrivate`, mit abweichender `DefaultDuration` und
//! für die Ablehnungen (Beschnitt, Header-Stripping, Größe, fehlende Bildrate).
//!
//! Die Clips erzeugt `ffmpeg` zur Laufzeit (klein, 320x240); ohne `ffmpeg`/`ffprobe` überspringt sich
//! jeder Test.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_ffmpeg_ref::hash_video;
use oxiframe_ffmpeg_ref::ingest::Sampling;
use oxiframe_video::demux::{self, KEY};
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

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("oxiframe-mkv2-{tag}-{}", std::process::id()));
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

/// Matroska mit MPEG-2 aus `testsrc2` (mit Rauschen), `vf` und Kodieroptionen `args`.
fn make(dir: &Path, name: &str, rate: &str, vf: &str, args: &[&str]) -> PathBuf {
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
    all.push(out.to_str().unwrap());
    ffmpeg(&all);
    out
}

fn remux(dir: &Path, input: &Path, name: &str, pre: &[&str], post: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let mut all: Vec<&str> = pre.to_vec();
    all.extend_from_slice(&["-i", input.to_str().unwrap()]);
    all.extend_from_slice(post);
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

const NOISE: &str = "noise=alls=30:allf=t+u";

fn interlaced(top_first: bool) -> String {
    format!(
        "{NOISE},tinterlace={}",
        if top_first {
            "interleave_top"
        } else {
            "interleave_bottom"
        }
    )
}

#[test]
fn progressive_and_b_frames() {
    if !have() {
        return;
    }
    let dir = TempDir::new("prog");
    let d = &dir.0;
    for (n, args) in [
        ("bf2.mkv", &["-g", "12", "-bf", "2"][..]),
        ("bf0.mkv", &["-g", "12", "-bf", "0"][..]),
        ("bf4.mkv", &["-g", "15", "-bf", "4"][..]),
        ("intra.mkv", &["-g", "1"][..]),
        (
            "cgop.mkv",
            &[
                "-g",
                "12",
                "-bf",
                "2",
                "-flags",
                "+cgop",
                "-sc_threshold",
                "1000000000",
            ][..],
        ),
    ] {
        let clip = make(d, n, "25", NOISE, args);
        assert_equal(&clip, &[0.0, 1.0]);
    }
}

#[test]
fn interlaced_tff_bff() {
    if !have() {
        return;
    }
    let dir = TempDir::new("ilace");
    let d = &dir.0;
    // Doppelte Rate in, tinterlace halbiert sie auf 25 Bilder/s.
    for (n, top) in [("tff.mkv", true), ("bff.mkv", false)] {
        let flags = ["-flags", "+ildct+ilme", "-top", if top { "1" } else { "0" }];
        let mut args = vec!["-g", "12", "-bf", "2"];
        args.extend_from_slice(&flags);
        let clip = make(d, n, "50", &interlaced(top), &args);
        assert_equal(&clip, &[0.0, 1.0, 0.3]);
    }
}

#[test]
fn ntsc_rates() {
    if !have() {
        return;
    }
    let dir = TempDir::new("ntsc");
    let d = &dir.0;
    let clip = make(
        d,
        "p2997.mkv",
        "30000/1001",
        NOISE,
        &["-g", "15", "-bf", "2"],
    );
    assert_equal(&clip, &[0.0, 1.0]);
    let clip = make(
        d,
        "i2997.mkv",
        "60000/1001",
        &interlaced(true),
        &["-g", "15", "-bf", "2", "-flags", "+ildct+ilme", "-top", "1"],
    );
    assert_equal(&clip, &[0.0, 1.0]);
}

#[test]
fn open_gop_at_the_start() {
    if !have() {
        return;
    }
    let dir = TempDir::new("open");
    let d = &dir.0;
    for (n, vf, extra) in [
        ("p", NOISE.to_string(), vec![]),
        (
            "i",
            interlaced(true),
            vec!["-flags", "+ildct+ilme", "-top", "1"],
        ),
    ] {
        let rate = if n == "p" { "25" } else { "50" };
        let mut args = vec!["-g", "12", "-bf", "2"];
        args.extend_from_slice(&extra);
        let full = make(d, &format!("{n}_full.mkv"), rate, &vf, &args);
        // Ab dem zweiten GOP, ohne den Vorgänger: die B-Bilder hinter dem ersten I-Bild fehlen
        // ihre Vorwärtsreferenz (ffmpeg gibt sie nicht aus).
        let cut = remux(
            d,
            &full,
            &format!("{n}_open.mkv"),
            &["-ss", "1"],
            &["-c", "copy", "-avoid_negative_ts", "make_zero"],
        );
        let (track, _) = packets(&cut);
        assert!(!track.is_empty());
        assert_equal(&cut, &[0.0, 1.0]);
        let src = FileSource::open(&cut).unwrap();
        let report = oxiframe_video::hash_video(&src, &options(0.0, Mode::Full, None)).unwrap();
        assert_eq!(
            report.stats.packets - report.stats.output_frames,
            2,
            "zwei führende B-Bilder verworfen"
        );
    }
}

#[test]
fn other_tracks_and_tags() {
    if !have() {
        return;
    }
    let dir = TempDir::new("tracks");
    let d = &dir.0;
    let base = make(d, "base.mkv", "25", NOISE, &["-g", "12", "-bf", "2"]);
    // Audio vor dem Video, dazu ein Untertitel: das Video ist die zweite Spur.
    std::fs::write(d.join("s.srt"), "1\n00:00:01,000 --> 00:00:03,000\nHallo\n").unwrap();
    let out = d.join("av.mkv");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-t",
        "4",
        "-i",
        "sine=f=440:r=48000",
        "-i",
        base.to_str().unwrap(),
        "-i",
        d.join("s.srt").to_str().unwrap(),
        "-map",
        "0:a",
        "-map",
        "1:v",
        "-map",
        "2",
        "-c:v",
        "copy",
        "-c:a",
        "ac3",
        "-c:s",
        "srt",
        out.to_str().unwrap(),
    ]);
    assert_equal(&out, &[0.0, 1.0]);
    // Farbe im Container (BT.709 und Bereich "voll": MPEG-2 hat immer begrenzten Bereich).
    let c709 = remux(
        d,
        &base,
        "c709.mkv",
        &[],
        &["-c", "copy", "-colorspace", "bt709"],
    );
    assert_equal(&c709, &[0.0]);
    assert_ne!(rust(&c709, 0.0, Mode::Full), rust(&base, 0.0, Mode::Full));
    let full = remux(
        d,
        &base,
        "pc.mkv",
        &[],
        &[
            "-c",
            "copy",
            "-colorspace",
            "smpte170m",
            "-color_range",
            "pc",
        ],
    );
    assert_equal(&full, &[0.0]);
    // Live-Matroska (Cluster unbekannter Größe), kleine Cluster, Cues vorn.
    let live = remux(d, &base, "live.mkv", &[], &["-c", "copy", "-live", "1"]);
    assert_equal(&live, &[0.0]);
    let clus = remux(
        d,
        &base,
        "clus.mkv",
        &[],
        &[
            "-c",
            "copy",
            "-cluster_time_limit",
            "300",
            "-cluster_size_limit",
            "20000",
            "-reserve_index_space",
            "4000",
        ],
    );
    assert_equal(&clus, &[0.0]);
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

struct Packet {
    pts_ms: i64,
    key: bool,
    data: Vec<u8>,
}

struct Spec {
    codec: &'static str,
    width: u32,
    height: u32,
    private: Option<Vec<u8>>,
    frame_ns: Option<u64>,
    /// `PixelCropLeft`.
    crop_left: Option<u64>,
    /// Header-Stripping mit diesen Bytes.
    strip: Option<Vec<u8>>,
    /// `Projection`-Element im Video.
    projection: bool,
    /// Als `BlockGroup` (mit `ReferenceBlock` bei Nicht-Keyframes) statt `SimpleBlock`.
    block_groups: bool,
}

fn mkv_bytes(spec: &Spec, packets: &[Packet]) -> Vec<u8> {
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
    let mut video_body = vec![
        uint_element(0xB0, spec.width.into()),
        uint_element(0xBA, spec.height.into()),
    ];
    if let Some(c) = spec.crop_left {
        video_body.push(uint_element(0x54CC, c));
    }
    if spec.projection {
        video_body.push(element(0x7670, &uint_element(0x7671, 0)));
    }
    let mut entry = vec![
        uint_element(0xD7, 1),
        uint_element(0x73C5, 1),
        uint_element(0x83, 1),
        element(0x86, spec.codec.as_bytes()),
    ];
    if let Some(p) = &spec.private {
        entry.push(element(0x63A2, p));
    }
    if let Some(d) = spec.frame_ns {
        entry.push(uint_element(0x23_E383, d));
    }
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
    entry.push(element(0xE0, &video_body.concat()));
    let tracks = element(0x1654_AE6B, &element(0xAE, &entry.concat()));
    let mut clusters = Vec::new();
    let mut i = 0;
    while i < packets.len() {
        let base = packets[i].pts_ms;
        let mut body = uint_element(0xE7, base.max(0) as u64);
        while i < packets.len() && packets[i].pts_ms - base < 2000 {
            let p = &packets[i];
            let mut block = vec![0x81];
            block.extend_from_slice(&((p.pts_ms - base) as i16).to_be_bytes());
            if spec.block_groups {
                block.push(0);
                block.extend_from_slice(&p.data);
                let mut group = element(0xA1, &block);
                if !p.key {
                    group.extend(element(0xFB, &[0x7f]));
                }
                body.extend(element(0xA0, &group));
            } else {
                block.push(if p.key { 0x80 } else { 0 });
                block.extend_from_slice(&p.data);
                body.extend(element(0xA3, &block));
            }
            i += 1;
        }
        clusters.extend(element(0x1F43_B675, &body));
    }
    let segment = element(0x1853_8067, &[info, tracks, clusters].concat());
    [ebml, segment].concat()
}

/// Die Pakete (Nutzdaten, Zeit in ms) eines Matroska-Clips, gelesen mit der Rust-Kette selbst.
fn packets(path: &Path) -> (Vec<Packet>, (u32, u32)) {
    let src = FileSource::open(path).unwrap();
    let track = demux::open(&src).unwrap();
    let (num, den) = track.time_base;
    let data = std::fs::read(path).unwrap();
    let packets = track
        .samples
        .iter()
        .map(|s| Packet {
            pts_ms: s.pts * 1000 * num / den,
            key: s.flags & KEY != 0,
            data: data[s.offset as usize..s.offset as usize + s.size as usize].to_vec(),
        })
        .collect();
    (packets, track.dims.unwrap())
}

fn spec(dims: (u32, u32)) -> Spec {
    Spec {
        codec: "V_MPEG2",
        width: dims.0,
        height: dims.1,
        private: None,
        frame_ns: Some(40_000_000),
        crop_left: None,
        strip: None,
        projection: false,
        block_groups: false,
    }
}

fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    path
}

fn rejection(path: &Path) -> String {
    let src = FileSource::open(path).unwrap();
    let mut errors = Vec::new();
    for mode in [Mode::Full, Mode::SkipNonRef] {
        let e = oxiframe_video::hash_video(&src, &options(0.2, mode, None))
            .err()
            .unwrap_or_else(|| panic!("{}: keine Ablehnung", name(path)));
        errors.push(e.to_string());
    }
    assert_eq!(errors[0], errors[1]);
    errors.remove(0)
}

#[test]
fn own_writer_variants() {
    if !have() {
        return;
    }
    let dir = TempDir::new("writer");
    let d = &dir.0;
    let base = make(d, "base.mkv", "25", NOISE, &["-g", "12", "-bf", "2"]);
    let (pk, dims) = packets(&base);
    // Ohne CodecPrivate (Sequenzkopf nur im Strom): wie mit.
    let plain = write(d, "plain.mkv", &mkv_bytes(&spec(dims), &pk));
    assert_equal(&plain, &[0.0, 1.0]);
    // Mit CodecPrivate = Sequenzkopf des ersten Pakets (wie mkvmerge) und als BlockGroup.
    let mut s = spec(dims);
    s.private = Some(pk[0].data[..12].to_vec());
    s.block_groups = true;
    let with_private = write(d, "private.mkv", &mkv_bytes(&s, &pk));
    assert_equal(&with_private, &[0.0, 1.0]);
    // Leerer Header (Header-Stripping ohne Bytes) ändert nichts.
    let mut s = spec(dims);
    s.strip = Some(Vec::new());
    let empty_strip = write(d, "emptystrip.mkv", &mkv_bytes(&s, &pk));
    assert_equal(&empty_strip, &[0.0]);
    // DefaultDuration weicht von der Bildrate im Sequenzkopf ab (20 Bilder/s im Container, 25 im
    // Strom): die CLI rechnet mit dem Container (`r_frame_rate`), die Pipeline auch.
    let mut s = spec(dims);
    s.frame_ns = Some(50_000_000);
    let slow = write(d, "slow.mkv", &mkv_bytes(&s, &pk));
    assert_equal(&slow, &[0.0, 1.0]);
}

#[test]
fn unsupported_cases_are_named() {
    if !have() {
        return;
    }
    let dir = TempDir::new("reject");
    let d = &dir.0;
    let base = make(d, "base.mkv", "25", NOISE, &["-g", "12", "-bf", "2"]);
    let (pk, dims) = packets(&base);
    let check = |name: &str, s: &Spec, reason: &str| {
        let path = write(d, name, &mkv_bytes(s, &pk));
        let err = rejection(&path);
        assert!(err.starts_with(reason), "{name}: {err}");
    };
    let mut s = spec(dims);
    s.crop_left = Some(16);
    check("crop.mkv", &s, "unsupported:container_crop");
    let mut s = spec(dims);
    s.strip = Some(vec![0, 0, 1]);
    check("strip.mkv", &s, "unsupported:content_encoding");
    let mut s = spec(dims);
    s.projection = true;
    check("projection.mkv", &s, "unsupported:projection");
    let mut s = spec(dims);
    s.frame_ns = None;
    check("nodur.mkv", &s, "unsupported:no_default_duration");
    let mut s = spec(dims);
    s.width += 16;
    check("size.mkv", &s, "unsupported:container_size");
    let mut s = spec(dims);
    s.codec = "V_MPEG1";
    check("mpeg1.mkv", &s, "unsupported:codec");
    // Kein Sequenzkopf im ersten Paket: benannter Fehler statt falscher Hashes.
    let mut tail = pk
        .iter()
        .map(|p| Packet {
            pts_ms: p.pts_ms,
            key: p.key,
            data: p.data.clone(),
        })
        .collect::<Vec<_>>();
    let first = tail[0].data.clone();
    let seq_end = first
        .windows(4)
        .position(|w| w == [0, 0, 1, 0xb8] || w == [0, 0, 1, 0x00])
        .unwrap();
    tail[0].data = first[seq_end..].to_vec();
    let path = write(d, "noseq.mkv", &mkv_bytes(&spec(dims), &tail));
    let err = rejection(&path);
    assert!(err.starts_with("invalid:MPEG-2"), "{err}");
}
