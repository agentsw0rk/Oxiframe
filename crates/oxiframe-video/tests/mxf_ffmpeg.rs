//! MXF-Demuxer gegen `ffprobe -show_packets`: Anzahl, pts, dts, size, pos und Keyframe-Flag
//! müssen je Paket gleich sein. Kleine Clips (<= ca. 300 KB) erzeugt `ffmpeg` zur Laufzeit; fehlt
//! `ffmpeg`/`ffprobe`, werden die Tests übersprungen.
//!
//! `OXIFRAME_MXF_CLIPS=<Verzeichnis>` vergleicht zusätzlich alle `*.mxf` darin (große Clips,
//! nicht im Repo). `OXIFRAME_MXF_CLIPS` fehlt oder ist leer: dieser Test wird übersprungen.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_video::demux;
use oxiframe_video::mxf::{self, MxfTrack};
use oxiframe_video::{SliceSource, VideoError};

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("oxiframe-mxf-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn have_tools() -> bool {
    let ok = ["ffmpeg", "ffprobe"].iter().all(|t| {
        Command::new(t)
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    });
    if !ok {
        eprintln!("ffmpeg/ffprobe fehlt: Test übersprungen");
    }
    ok
}

fn ffmpeg(args: &[&str]) {
    let st = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .status()
        .unwrap();
    assert!(st.success(), "ffmpeg {args:?}");
}

/// Kleiner XDCAM-artiger Clip (MPEG-2 4:2:2 Long GOP, 8 x PCM) mit zusätzlichen Videooptionen.
pub fn make_xd(dir: &Path, name: &str, size: &str, frames: u32, extra: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let src = format!("testsrc2=s={size}:r=25:d=4");
    let nf = frames.to_string();
    let mut a: Vec<&str> = vec!["-f", "lavfi", "-i", &src];
    a.extend_from_slice(&["-f", "lavfi", "-i", "sine=f=440:r=48000:d=4"]);
    a.extend_from_slice(&["-frames:v", &nf, "-map", "0:v"]);
    for _ in 0..4 {
        a.extend_from_slice(&["-map", "1:a"]);
    }
    a.extend_from_slice(&[
        "-c:v",
        "mpeg2video",
        "-pix_fmt",
        "yuv422p",
        "-b:v",
        "4M",
        "-minrate",
        "4M",
        "-maxrate",
        "4M",
        "-bufsize",
        "2M",
        "-c:a",
        "pcm_s24le",
        "-ar",
        "48000",
        "-ac",
        "1",
    ]);
    a.extend_from_slice(extra);
    a.extend_from_slice(&["-f", "mxf", out.to_str().unwrap()]);
    ffmpeg(&a);
    out
}

/// Pakete laut `ffprobe` für `-select_streams v:0`: (pts, dts, size, pos, key).
pub fn ffprobe_packets(path: &Path) -> Vec<(i64, i64, u32, u64, bool)> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_packets", "-select_streams", "v:0"])
        .args(["-of", "json"])
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success(), "ffprobe {}", path.display());
    let j: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    j["packets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let n = |k: &str| p[k].as_i64().unwrap_or(i64::MIN);
            let s = |k: &str| p[k].as_str().unwrap().parse::<u64>().unwrap();
            (
                n("pts"),
                n("dts"),
                s("size") as u32,
                s("pos"),
                p["flags"].as_str().unwrap().starts_with('K'),
            )
        })
        .collect()
}

/// Vergleicht den Demuxer mit ffprobe; Rückgabe: Zahl der Pakete.
pub fn compare(path: &Path) -> usize {
    let want = ffprobe_packets(path);
    let data_len = std::fs::metadata(path).unwrap().len();
    let src = oxiframe_video::FileSource::open(path).unwrap();
    let counting = oxiframe_video::source::CountingSource::new(&src);
    let t0 = std::time::Instant::now();
    let t = mxf::open(&counting).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    eprintln!(
        "  open: {:?}, {} read_at, {} Bytes gelesen von {} ({:.4} %)",
        t0.elapsed(),
        counting.calls.get(),
        counting.bytes.get(),
        data_len,
        counting.bytes.get() as f64 * 100.0 / data_len as f64
    );
    assert_eq!(data_len, oxiframe_video::ByteSource::len(&src));
    assert_eq!(t.packets.len(), want.len(), "{}: Anzahl", path.display());
    for (i, (p, w)) in t.packets.iter().zip(&want).enumerate() {
        let got = (
            p.pts,
            p.dts,
            p.size,
            p.klv_offset,
            p.flags & demux::KEY != 0,
        );
        assert_eq!(
            got,
            *w,
            "{}: Paket {i} (pts,dts,size,pos,key)",
            path.display()
        );
        assert!(p.offset - p.klv_offset >= 17);
    }
    t.packets.len()
}

#[test]
fn small_variants_match_ffprobe() {
    if !have_tools() {
        return;
    }
    let dir = TempDir::new("cmp");
    let cases: &[(&str, &[&str])] = &[
        ("long.mxf", &["-g", "12", "-bf", "2"]),
        ("g1.mxf", &["-g", "1"]),
        ("bf0.mxf", &["-g", "12", "-bf", "0"]),
        (
            "cgop.mxf",
            &[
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
        (
            "bff.mxf",
            &["-g", "12", "-bf", "2", "-flags", "+ildct+ilme", "-top", "0"],
        ),
        ("bf4.mxf", &["-g", "15", "-bf", "4"]),
        (
            "lowdelay.mxf",
            &["-g", "12", "-bf", "0", "-flags", "+low_delay"],
        ),
    ];
    for (name, extra) in cases {
        let p = make_xd(&dir.0, name, "320x180", 60, extra);
        let n = compare(&p);
        assert_eq!(n, 60, "{name}");
    }
}

#[test]
fn one_second_and_no_audio() {
    if !have_tools() {
        return;
    }
    let dir = TempDir::new("one");
    let p = make_xd(&dir.0, "one.mxf", "320x180", 25, &["-g", "12", "-bf", "2"]);
    assert_eq!(compare(&p), 25);
    // ohne Audio
    let out = dir.0.join("noaudio.mxf");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x180:r=25:d=2",
        "-c:v",
        "mpeg2video",
        "-pix_fmt",
        "yuv422p",
        "-b:v",
        "3M",
        "-g",
        "12",
        "-bf",
        "2",
        "-f",
        "mxf",
        out.to_str().unwrap(),
    ]);
    assert_eq!(compare(&out), 50);
}

#[test]
fn rejects_by_name() {
    if !have_tools() {
        return;
    }
    let dir = TempDir::new("rej");
    let opatom = dir.0.join("atom.mxf");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x180:r=25:d=2",
        "-c:v",
        "mpeg2video",
        "-pix_fmt",
        "yuv422p",
        "-b:v",
        "3M",
        "-f",
        "mxf_opatom",
        opatom.to_str().unwrap(),
    ]);
    let data = std::fs::read(&opatom).unwrap();
    let err = mxf::open(&SliceSource(&data)).unwrap_err();
    assert!(
        matches!(&err, VideoError::Unsupported(r, _) if r == "mxf_op_atom"),
        "{err}"
    );

    let good = make_xd(&dir.0, "g.mxf", "320x180", 30, &["-g", "12", "-bf", "2"]);
    let good = std::fs::read(good).unwrap();
    assert_eq!(mxf::open(&SliceSource(&good)).unwrap().packets.len(), 30);
    let ec = [
        0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x02, 0x0d, 0x01, 0x03, 0x01, 0x02, 0x04, 0x60,
        0x01,
    ];
    let reason = |d: &[u8]| match mxf::open(&SliceSource(d)).unwrap_err() {
        VideoError::Unsupported(r, _) => r,
        e => panic!("{e}"),
    };
    // Clip-Wrapping: letztes Byte des Essence-Container-Labels 1 -> 2.
    let mut d = good.clone();
    let n = replace_all(
        &mut d,
        &ec,
        &[
            ec[0], ec[1], ec[2], ec[3], ec[4], ec[5], ec[6], ec[7], ec[8], ec[9], ec[10], ec[11],
            ec[12], ec[13], ec[14], 2,
        ],
    );
    assert!(n > 0);
    assert_eq!(reason(&d), "mxf_clip_wrapped");
    // D-10-Mapping.
    let mut d = good.clone();
    replace_all(
        &mut d,
        &ec,
        &[
            0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x01, 0x0d, 0x01, 0x03, 0x01, 0x02, 0x01,
            0x01, 0x01,
        ],
    );
    assert_eq!(reason(&d), "mxf_codec");
    // Index-Segmente unkenntlich machen: ohne Index Table.
    let mut d = good.clone();
    let ix = [
        0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, 0x10, 0x01,
        0x00,
    ];
    let mut ix2 = ix;
    ix2[13] = 0x7f;
    assert!(replace_all(&mut d, &ix, &ix2) > 0);
    assert_eq!(reason(&d), "mxf_no_index");
}

fn replace_all(d: &mut [u8], from: &[u8], to: &[u8]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i + from.len() <= d.len() {
        if &d[i..i + from.len()] == from {
            d[i..i + from.len()].copy_from_slice(to);
            n += 1;
            i += from.len();
        } else {
            i += 1;
        }
    }
    n
}

#[test]
fn big_clips_match_ffprobe() {
    let Some(dir) = std::env::var_os("OXIFRAME_MXF_CLIPS") else {
        eprintln!("OXIFRAME_MXF_CLIPS nicht gesetzt: übersprungen");
        return;
    };
    if !have_tools() {
        return;
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "mxf"))
        .collect();
    files.sort();
    let mut total = 0;
    for f in &files {
        let t0 = std::time::Instant::now();
        let n = compare(f);
        total += n;
        eprintln!("{}: {n} Pakete gleich ({:?})", f.display(), t0.elapsed());
    }
    eprintln!("gesamt {total} Pakete in {} Dateien", files.len());
}

#[allow(dead_code)]
fn _use(_: &MxfTrack) {}
