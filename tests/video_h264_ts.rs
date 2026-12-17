//! Etappe 6: H.264 in MPEG-Transportstrom (`.ts`) und M2TS (`.m2ts`/`.mts`). Die Hash-Liste von
//! `oxiframe-video` muss Zeichen für Zeichen gleich der von `oxiframe hash` sein (voll, Überspring-Modus,
//! Teile, gespeicherter Index), solange der Fall freigegeben ist; alles andere wird mit benanntem Fehler
//! abgelehnt (keine stummen Fehlhashes).
//!
//! Die Clips erzeugt `ffmpeg` zur Laufzeit (kleine Bilder, wenige Sekunden); ohne `ffmpeg`/`ffprobe` überspringt
//! sich jeder Test. Strukturfälle, die ffmpegs Muxer nicht erzeugt (kein AUD, mehrere Bilder in einer PES, PES
//! mit Zeitstempel mitten im Bild, andere Tabellen), baut ein kleiner Muxer in diesem Test aus den Zugriffseinheiten
//! eines ffmpeg-Clips; auch sie werden gegen die CLI verglichen.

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
        let dir =
            std::env::temp_dir().join(format!("oxiframe-h264ts-{tag}-{}", std::process::id()));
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
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ffmpeg {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn have_x264() -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libx264"))
}

/// H.264 aus `testsrc2` (mit Rauschen) in den Transportstrom `out`.
fn make(dir: &Path, name: &str, rate: &str, size: &str, venc: &[&str], mux: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let src = format!("testsrc2=s={size}:r={rate}:d=4");
    let mut all = vec![
        "-f",
        "lavfi",
        "-i",
        &src,
        "-vf",
        "noise=alls=25:allf=t+u",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-pix_fmt",
        "yuv420p",
        "-an",
    ];
    all.extend_from_slice(venc);
    all.extend_from_slice(mux);
    all.extend_from_slice(&["-f", "mpegts"]);
    if name.ends_with(".m2ts") {
        all.extend_from_slice(&["-mpegts_m2ts_mode", "1"]);
    }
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

fn name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// Alle Wege (voll, skip, 3 Teile, Index mit 4 Teilen) liefern die Bytes der CLI.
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
            let mut all = Vec::new();
            for k in 0..3 {
                let report = oxiframe_video::hash_video(&src, &options(sph, mode, Some((k, 3))))
                    .unwrap_or_else(|e| panic!("{} Teil {k}: {e}", name(path)));
                all.extend(report.frames);
            }
            assert_eq!(
                serde_json::to_string(&all).unwrap(),
                expected,
                "{} Teile {mode:?} sph={sph}",
                name(path)
            );
        }
    }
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

/// Fehlertext beider Modi (müssen gleich sein); Panik, wenn die Datei angenommen wird.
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

#[test]
fn cfr_rates_and_gop_structures() {
    if !have() || !have_x264() {
        return;
    }
    let dir = TempDir::new("eq");
    let d = &dir.0;
    let cases: Vec<(&str, &str, Vec<&str>)> = vec![
        ("bf3.ts", "25", vec!["-g", "12", "-bf", "3"]),
        ("bf0.ts", "25", vec!["-g", "12", "-bf", "0"]),
        (
            "pyr.ts",
            "25",
            vec!["-g", "24", "-bf", "4", "-b-pyramid", "normal"],
        ),
        ("intra.ts", "25", vec!["-g", "1"]),
        ("ntsc.ts", "30000/1001", vec!["-g", "15", "-bf", "2"]),
        ("f24.ts", "24", vec!["-g", "12", "-bf", "2"]),
        ("f23976.ts", "24000/1001", vec!["-g", "12", "-bf", "2"]),
        ("f50.ts", "50", vec!["-g", "25", "-bf", "2"]),
        ("f60.ts", "60", vec!["-g", "30", "-bf", "2"]),
        ("f5994.ts", "60000/1001", vec!["-g", "30", "-bf", "2"]),
        (
            "open.ts",
            "25",
            vec!["-g", "12", "-bf", "3", "-x264-params", "open-gop=1"],
        ),
        (
            "slices.ts",
            "25",
            vec!["-g", "12", "-bf", "3", "-x264-params", "slices=4"],
        ),
        (
            "cavlc.ts",
            "25",
            vec!["-g", "12", "-bf", "3", "-coder", "0", "-profile:v", "main"],
        ),
        ("zero.ts", "25", vec!["-g", "12", "-tune", "zerolatency"]),
        (
            "cbr.ts",
            "25",
            vec![
                "-g",
                "12",
                "-b:v",
                "1M",
                "-minrate",
                "1M",
                "-maxrate",
                "1M",
                "-bufsize",
                "1M",
                "-x264-params",
                "nal-hrd=cbr",
            ],
        ),
        ("m2ts.m2ts", "25", vec!["-g", "12", "-bf", "3"]),
    ];
    for (n, rate, venc) in cases {
        let clip = make(d, n, rate, "320x240", &venc, &[]);
        assert_equal(&clip, &[0.0, 1.0]);
    }
}

#[test]
fn sizes_and_audio_and_muxer_options() {
    if !have() || !have_x264() {
        return;
    }
    let dir = TempDir::new("mux");
    let d = &dir.0;
    for (n, size, mux) in [
        ("hd.ts", "1280x720", vec![]),
        ("pal.ts", "720x576", vec![]),
        ("small.ts", "176x144", vec![]),
        ("odd.ts", "322x242", vec![]),
        (
            "pid.ts",
            "320x240",
            vec![
                "-mpegts_start_pid",
                "0x100",
                "-mpegts_pmt_start_pid",
                "0x1000",
            ],
        ),
        ("off.ts", "320x240", vec!["-output_ts_offset", "10"]),
        ("off2.m2ts", "320x240", vec!["-output_ts_offset", "5000"]),
        ("late.ts", "320x240", vec!["-output_ts_offset", "50000"]),
        (
            "delay0.ts",
            "320x240",
            vec!["-muxdelay", "0", "-muxpreload", "0"],
        ),
        (
            "resend.ts",
            "320x240",
            vec!["-mpegts_flags", "+resend_headers+pat_pmt_at_frames"],
        ),
        ("rate.ts", "320x240", vec!["-muxrate", "3M"]),
    ] {
        let clip = make(d, n, "25", size, &["-g", "12", "-bf", "2"], &mux);
        assert_equal(&clip, &[0.0, 1.0]);
    }
    // Mit mehreren Audiospuren daneben (Video bleibt die erste Spur).
    let out = d.join("av.ts");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x240:r=25:d=4",
        "-f",
        "lavfi",
        "-i",
        "sine=f=440:r=48000:d=4",
        "-f",
        "lavfi",
        "-i",
        "sine=f=880:r=44100:d=4",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "2:a",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-g",
        "12",
        "-bf",
        "2",
        "-c:a",
        "mp2",
        "-f",
        "mpegts",
        out.to_str().unwrap(),
    ]);
    assert_equal(&out, &[0.0, 1.0]);
}

// ---------------------------------------------------------------------------------------------------
// Kleiner Transportstrom-Muxer für Strukturfälle.

fn crc32_mpeg(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn section(table_id: u8, id: u16, body: &[u8]) -> Vec<u8> {
    let mut s = vec![table_id, 0xB0, 0, (id >> 8) as u8, id as u8, 0xC1, 0, 0];
    s.extend_from_slice(body);
    let len = s.len() - 3 + 4;
    s[1] = 0xB0 | (len >> 8) as u8;
    s[2] = len as u8;
    let crc = crc32_mpeg(&s);
    s.extend_from_slice(&crc.to_be_bytes());
    s
}

/// Ein PES-Paket des Videostroms: Nutzdaten und Zeitstempel.
#[derive(Clone)]
struct Pes {
    data: Vec<u8>,
    pts: Option<i64>,
    dts: Option<i64>,
}

fn ts_field(marker: u8, v: i64) -> [u8; 5] {
    [
        marker | (((v >> 30) & 7) as u8) << 1 | 1,
        (v >> 22) as u8,
        (((v >> 15) & 0x7f) as u8) << 1 | 1,
        (v >> 7) as u8,
        ((v & 0x7f) as u8) << 1 | 1,
    ]
}

fn pes_bytes(p: &Pes) -> Vec<u8> {
    let mut hdr = Vec::new();
    let flags = match (p.pts, p.dts) {
        (Some(pts), Some(dts)) => {
            hdr.extend_from_slice(&ts_field(0x30, pts));
            hdr.extend_from_slice(&ts_field(0x10, dts));
            0xC0
        }
        (Some(pts), None) => {
            hdr.extend_from_slice(&ts_field(0x20, pts));
            0x80
        }
        _ => 0,
    };
    let mut out = vec![0, 0, 1, 0xE0, 0, 0, 0x84, flags, hdr.len() as u8];
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&p.data);
    out
}

struct Mux {
    out: Vec<u8>,
    m2ts: bool,
    cc: std::collections::HashMap<u16, u8>,
}

impl Mux {
    fn packet(&mut self, pid: u16, start: bool, payload: &[u8]) {
        assert!(payload.len() <= 184);
        let cc = self.cc.entry(pid).or_insert(0);
        let mut p = vec![0x47, (u8::from(start) << 6) | (pid >> 8) as u8, pid as u8];
        let stuffing = 184 - payload.len();
        if stuffing == 0 {
            p.push(0x10 | *cc);
        } else {
            p.push(0x30 | *cc);
            p.push((stuffing - 1) as u8);
            if stuffing > 1 {
                p.push(0);
                p.extend(std::iter::repeat_n(0xFF, stuffing - 2));
            }
        }
        p.extend_from_slice(payload);
        *cc = (*cc + 1) & 15;
        if self.m2ts {
            self.out.extend_from_slice(&[0, 0, 0, 0]);
        }
        self.out.extend_from_slice(&p);
    }

    fn psi(&mut self, pid: u16, sec: &[u8]) {
        let mut payload = vec![0];
        payload.extend_from_slice(sec);
        payload.resize(184, 0xFF);
        self.packet(pid, true, &payload);
    }
}

/// Transportstrom aus PES-Paketen. `streams`: (PID, stream_type) in PMT-Reihenfolge, das erste ist das Video,
/// dessen PES `pes` sind. `gap_at`: lässt das n-te Videopaket aus (Continuity-Counter-Sprung).
fn mux_ts(streams: &[(u16, u8)], pes: &[Pes], m2ts: bool, gap_at: Option<usize>) -> Vec<u8> {
    let vpid = streams[0].0;
    let mut m = Mux {
        out: Vec::new(),
        m2ts,
        cc: Default::default(),
    };
    let pat = section(0, 1, &[0, 1, 0xF0, 0x00]);
    let mut pmt_body = vec![0xE0 | (vpid >> 8) as u8, vpid as u8, 0xF0, 0];
    for &(pid, ty) in streams {
        pmt_body.extend_from_slice(&[ty, 0xE0 | (pid >> 8) as u8, pid as u8, 0xF0, 0]);
    }
    let pmt = section(2, 1, &pmt_body);
    let mut count = 0usize;
    for (i, p) in pes.iter().enumerate() {
        if i % 25 == 0 {
            m.psi(0, &pat);
            m.psi(0x1000, &pmt);
        }
        let bytes = pes_bytes(p);
        for (k, chunk) in bytes.chunks(184).enumerate() {
            if gap_at == Some(count) {
                let c = m.cc.entry(vpid).or_insert(0);
                *c = (*c + 1) & 15;
            }
            count += 1;
            m.packet(vpid, k == 0, chunk);
        }
    }
    m.out
}

/// Zugriffseinheiten eines Clips (Bytes) mit PTS und DTS des PES, in dem sie beginnen.
fn access_units(path: &Path) -> Vec<Pes> {
    let src = FileSource::open(path).unwrap();
    let track = oxiframe_video::demux::open(&src).unwrap();
    let map = track.es_map.clone().unwrap();
    let mapped = oxiframe_video::pes::MappedSource::new(&src, &map);
    track
        .samples
        .iter()
        .map(|s| {
            let mut data = vec![0u8; s.size as usize];
            let mut done = 0;
            while done < data.len() {
                let n = mapped
                    .read_at(s.offset + done as u64, &mut data[done..])
                    .unwrap();
                assert!(n > 0);
                done += n;
            }
            let e = map
                .extents
                .iter()
                .find(|e| e.virt >= s.offset && e.virt <= s.offset + 4)
                .expect("PES am Anfang");
            Pes {
                data,
                pts: Some(e.pts),
                dts: (e.dts != oxiframe_video::pes::NO_TS).then_some(e.dts),
            }
        })
        .collect()
}

/// NAL-Einheiten eines Annex-B-Stücks: (Bytes ab Startcode ohne Nullbytes davor).
fn nals(data: &[u8]) -> Vec<(usize, usize)> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..i + 3] == [0, 0, 1] {
            starts.push(i);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut e = starts.get(k + 1).copied().unwrap_or(data.len());
        while e > s + 3 && data[e - 1] == 0 {
            e -= 1;
        }
        out.push((s, e));
    }
    out
}

fn nal_type(data: &[u8], at: usize) -> u8 {
    data[at + 3] & 0x1f
}

fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

fn base_clip(d: &Path) -> (PathBuf, Vec<Pes>) {
    let clip = make(
        d,
        "base.ts",
        "25",
        "320x240",
        &["-g", "12", "-bf", "3"],
        &[],
    );
    let aus = access_units(&clip);
    (clip, aus)
}

#[test]
fn own_muxer_reproduces_the_clip() {
    if !have() || !have_x264() {
        return;
    }
    let dir = TempDir::new("own");
    let d = &dir.0;
    let (_, aus) = base_clip(d);
    // Unverändert neu gemuxt (188 und 192 Byte): gleich der CLI.
    for (n, m2ts) in [("own.ts", false), ("own.m2ts", true)] {
        let f = write(d, n, &mux_ts(&[(0x100, 0x1b)], &aus, m2ts, None));
        assert_equal(&f, &[0.0, 1.0]);
    }
}

#[test]
fn structure_variants_match_the_cli() {
    if !have() || !have_x264() {
        return;
    }
    let dir = TempDir::new("struct");
    let d = &dir.0;
    let (_, aus) = base_clip(d);

    // Ohne Access-Unit-Delimiter (NAL 9).
    let no_aud: Vec<Pes> = aus
        .iter()
        .map(|p| {
            let mut data = Vec::new();
            for (s, e) in nals(&p.data) {
                if nal_type(&p.data, s) != 9 {
                    data.extend_from_slice(&[0, 0, 0, 1]);
                    data.extend_from_slice(&p.data[s + 3..e]);
                }
            }
            Pes { data, ..p.clone() }
        })
        .collect();
    let f = write(
        d,
        "noaud.ts",
        &mux_ts(&[(0x100, 0x1b)], &no_aud, false, None),
    );
    assert_equal(&f, &[0.0, 1.0]);

    // 3-Byte-Startcodes und Nullbytes zwischen den NAL-Einheiten.
    let three: Vec<Pes> = aus
        .iter()
        .map(|p| {
            let mut data = Vec::new();
            for (s, e) in nals(&p.data) {
                data.extend_from_slice(&[0, 0, 0, 0, 0, 1]);
                data.extend_from_slice(&p.data[s + 3..e]);
            }
            Pes { data, ..p.clone() }
        })
        .collect();
    let f = write(
        d,
        "zeros.ts",
        &mux_ts(&[(0x100, 0x1b)], &three, false, None),
    );
    assert_equal(&f, &[0.0, 1.0]);

    // Füllbytes-NAL (12) am Ende jeder Einheit.
    let filler: Vec<Pes> = aus
        .iter()
        .map(|p| {
            let mut data = p.data.clone();
            data.extend_from_slice(&[0, 0, 1, 0x0C, 0xFF, 0xFF, 0xFF, 0x80]);
            Pes { data, ..p.clone() }
        })
        .collect();
    let f = write(
        d,
        "filler.ts",
        &mux_ts(&[(0x100, 0x1b)], &filler, false, None),
    );
    assert_equal(&f, &[0.0, 1.0]);

    // Jede Einheit in drei PES: Anfang mit Zeitstempeln, die Fortsetzungen ohne.
    let mut split = Vec::new();
    for p in &aus {
        let third = p.data.len() / 3;
        let cuts = [0, third, 2 * third, p.data.len()];
        for k in 0..3 {
            split.push(Pes {
                data: p.data[cuts[k]..cuts[k + 1]].to_vec(),
                pts: (k == 0).then_some(p.pts.unwrap()),
                dts: if k == 0 { p.dts } else { None },
            });
        }
    }
    let f = write(
        d,
        "split.ts",
        &mux_ts(&[(0x100, 0x1b)], &split, false, None),
    );
    assert_equal(&f, &[0.0, 1.0]);

    // PES-Grenzen mitten im Startcode der nächsten Einheit sind nicht freigegeben, werden aber nie still falsch:
    // entweder gleich der CLI oder benannt abgelehnt.
    let mut odd = Vec::new();
    for (i, p) in aus.iter().enumerate() {
        let mut data = p.data.clone();
        if let Some(next) = aus.get(i + 1) {
            data.extend_from_slice(&next.data[..2]);
        }
        let skip = if i > 0 { 2 } else { 0 };
        odd.push(Pes {
            data: data[skip..].to_vec(),
            ..p.clone()
        });
    }
    let f = write(
        d,
        "midcode.ts",
        &mux_ts(&[(0x100, 0x1b)], &odd, false, None),
    );
    match oxiframe_video::hash_video(
        &FileSource::open(&f).unwrap(),
        &options(1.0, Mode::Full, None),
    ) {
        Ok(r) => assert_eq!(serde_json::to_string(&r.frames).unwrap(), cli(&f, 1.0)),
        Err(e) => assert!(e.to_string().starts_with("unsupported:"), "{e}"),
    }
}

#[test]
fn rejections_are_named() {
    if !have() || !have_x264() {
        return;
    }
    let dir = TempDir::new("reject");
    let d = &dir.0;
    let (clip, aus) = base_clip(d);
    let ok = |pes: &[Pes]| mux_ts(&[(0x100, 0x1b)], pes, false, None);

    // Zwei Zugriffseinheiten in einer PES (die zweite ohne Zeitstempel).
    let mut two = Vec::new();
    for pair in aus.chunks(2) {
        let mut data = pair[0].data.clone();
        if let Some(n) = pair.get(1) {
            data.extend_from_slice(&n.data);
        }
        two.push(pair[0].clone());
        two.last_mut().unwrap().data = data;
    }
    let e = rejection(&ok(&two));
    assert!(e.starts_with("unsupported:pes_timestamps"), "{e}");

    // PES mit Zeitstempel mitten in einer Einheit.
    let mut mid = Vec::new();
    for p in &aus {
        let half = p.data.len() / 2;
        mid.push(Pes {
            data: p.data[..half].to_vec(),
            ..p.clone()
        });
        mid.push(Pes {
            data: p.data[half..].to_vec(),
            pts: Some(p.pts.unwrap()),
            dts: None,
        });
    }
    let e = rejection(&ok(&mid));
    assert!(e.starts_with("unsupported:pes_timestamps"), "{e}");

    // Eine Einheit ohne PTS.
    let mut nopts = aus.clone();
    nopts[3].pts = None;
    nopts[3].dts = None;
    let e = rejection(&ok(&nopts));
    assert!(e.starts_with("unsupported:pes_timestamps"), "{e}");

    // DTS nach PTS.
    let mut late = aus.clone();
    late[5].dts = Some(late[5].pts.unwrap() + 1);
    let e = rejection(&ok(&late));
    assert!(e.starts_with("unsupported:pes_timestamps"), "{e}");

    // Zeitstempel nicht gleichmäßig.
    let mut jitter = aus.clone();
    for p in jitter.iter_mut().skip(7).step_by(5) {
        p.pts = Some(p.pts.unwrap() + 9);
        if let Some(d) = p.dts.as_mut() {
            *d += 9;
        }
    }
    let e = rejection(&ok(&jitter));
    assert!(e.starts_with("unsupported:irregular_timestamps"), "{e}");

    // Strom beginnt mitten im Bild / ohne IDR.
    let mut cut = aus.clone();
    cut.remove(0);
    let e = rejection(&ok(&cut));
    assert!(
        e.starts_with("unsupported:no_leading_idr") || e.starts_with("unsupported:h264_params"),
        "{e}"
    );
    let mut junk = aus.clone();
    junk[0].data.splice(0..0, [0x12, 0x34, 0x56]);
    let e = rejection(&ok(&junk));
    assert!(e.starts_with("unsupported:es_start"), "{e}");

    // NAL-Typen, die nicht nachgebaut sind: Ende der Sequenz, SVC, Datenpartition.
    for (label, nal, want) in [
        ("eos", [0, 0, 1, 0x0A], "unsupported:h264_nal_type"),
        ("svc", [0, 0, 1, 0x6E], "unsupported:svc_mvc"),
        ("part", [0, 0, 1, 0x62], "unsupported:h264_nal_type"),
    ] {
        let mut v = aus.clone();
        v[4].data.extend_from_slice(&nal);
        v[4].data.push(0x80);
        let e = rejection(&ok(&v));
        assert!(e.starts_with(want), "{label}: {e}");
    }

    // Zwei Videostreams in der PMT (zweiter H.264) und ein Fremdtyp (HEVC bleibt `codec`).
    let two_video = mux_ts(&[(0x100, 0x1b), (0x101, 0x1b)], &aus, false, None);
    let e = rejection(&two_video);
    assert!(e.starts_with("unsupported:ts_video_streams"), "{e}");
    let hevc = mux_ts(&[(0x100, 0x24)], &aus, false, None);
    let e = rejection(&hevc);
    assert!(e.starts_with("unsupported:codec"), "{e}");

    // Continuity-Counter-Sprung.
    let gap = mux_ts(&[(0x100, 0x1b)], &aus, false, Some(40));
    let e = rejection(&gap);
    assert!(
        e.starts_with("invalid:") || e.starts_with("unsupported:"),
        "{e}"
    );

    // Fehlendes Stück am Ende der Datei und Sync verloren.
    let data = std::fs::read(&clip).unwrap();
    let e = rejection(&data[..data.len() - 100]);
    assert!(
        ["invalid:", "unsupported:", "decode:"]
            .iter()
            .any(|p| e.starts_with(p)),
        "{e}"
    );
    let mut bad = data.clone();
    bad[188 * 100] = 0;
    let e = rejection(&bad);
    assert!(e.starts_with("invalid:"), "{e}");

    // Der gespeicherte Index lehnt dieselben Dateien ab (es entsteht keiner).
    let src = SliceSource(&two_video);
    let e = oxiframe_video::index::create(&src)
        .err()
        .unwrap()
        .to_string();
    assert!(e.starts_with("unsupported:ts_video_streams"), "{e}");
}

#[test]
fn interlaced_and_field_streams() {
    if !have() || !have_x264() {
        return;
    }
    let dir = TempDir::new("ilace");
    let d = &dir.0;
    // MBAFF (frame_mbs_only_flag = 0, Vollbilder), obere Zeile zuerst und umgekehrt.
    for (n, field) in [("tff.ts", "tff"), ("bff.ts", "bff")] {
        let out = d.join(n);
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x240:r=50:d=4",
            "-vf",
            &format!("noise=alls=25:allf=t+u,interlace=scan={field}"),
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-g",
            "12",
            "-bf",
            "2",
            "-flags",
            "+ilme+ildct",
            "-x264-params",
            &format!("{field}=1"),
            "-f",
            "mpegts",
            out.to_str().unwrap(),
        ]);
        let src = FileSource::open(&out).unwrap();
        match oxiframe_video::hash_video(&src, &options(1.0, Mode::Full, None)) {
            Ok(_) => assert_equal(&out, &[0.0, 1.0]),
            Err(e) => assert!(e.to_string().starts_with("unsupported:"), "{n}: {e}"),
        }
    }
}

/// SEI „Display Orientation“ (90 Grad gegen den Uhrzeigersinn) hinter dem AUD jeder Einheit: die Kette dreht wie ffmpeg
/// (die CLI dreht per `transpose`).
#[test]
fn display_orientation_sei() {
    if !have() || !have_x264() {
        return;
    }
    let dir = TempDir::new("sei");
    let d = &dir.0;
    let (_, aus) = base_clip(d);
    let sei: [u8; 10] = [0, 0, 1, 0x06, 47, 3, 0x08, 0x00, 0x09, 0x80];
    let rotated: Vec<Pes> = aus
        .iter()
        .map(|p| {
            let (s, e) = nals(&p.data)
                .into_iter()
                .find(|&(s, _)| nal_type(&p.data, s) == 9)
                .expect("AUD");
            let mut data = p.data[..e].to_vec();
            data.extend_from_slice(&sei);
            data.extend_from_slice(&p.data[e..]);
            let _ = s;
            Pes { data, ..p.clone() }
        })
        .collect();
    let f = write(
        d,
        "rot90.ts",
        &mux_ts(&[(0x100, 0x1b)], &rotated, false, None),
    );
    assert_equal(&f, &[0.0, 1.0]);
    // Die SEI nur in einer Einheit: wechselt die Drehung im Strom, lehnt die Kette ab.
    let mut some = aus.clone();
    let p = &mut some[5];
    let (_, e) = nals(&p.data)
        .into_iter()
        .find(|&(s, _)| nal_type(&p.data, s) == 9)
        .unwrap();
    let mut data = p.data[..e].to_vec();
    data.extend_from_slice(&sei);
    data.extend_from_slice(&p.data[e..]);
    p.data = data;
    let f = write(
        d,
        "rot_once.ts",
        &mux_ts(&[(0x100, 0x1b)], &some, false, None),
    );
    let e = rejection(&std::fs::read(&f).unwrap());
    assert!(e.starts_with("unsupported:rotation"), "{e}");
}
