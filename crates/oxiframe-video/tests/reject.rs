//! Fälle, in denen die CLI (ffmpeg) das Bild verändert: Container-Beschnitt (Matroska `PixelCrop*`,
//! MP4 `clap`) und H.264-SEI „Display Orientation“. Seit Etappe 2 baut die Rust-Kette Beschnitt und
//! Drehung nach (Gleichheit mit der CLI: `tests/video_geometry.rs` im Wurzelcrate); hier bleiben die
//! Größen des Ergebnisses und die Fälle, die weiter abgelehnt werden (unklare `clap`-Angaben, SEI nur
//! an einzelnen Paketen). Die Clips erzeugt `ffmpeg` zur Laufzeit (klein, 160x90); fehlt `ffmpeg`,
//! werden die Tests übersprungen.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe_video::{Mode, Options, SliceSource, hash_video};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("oxiframe-reject-{tag}-{}", std::process::id()));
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

fn make(dir: &Path, name: &str, extra: &[&str]) -> Vec<u8> {
    let out = dir.join(name);
    let mut args = vec!["-f", "lavfi", "-i", "testsrc2=s=160x90:r=25:d=2"];
    args.extend_from_slice(&["-c:v", "libx264", "-pix_fmt", "yuv420p", "-bf", "2"]);
    args.extend_from_slice(extra);
    args.push(out.to_str().unwrap());
    ffmpeg(&args);
    std::fs::read(out).unwrap()
}

fn be32(d: &[u8], p: usize) -> usize {
    u32::from_be_bytes(d[p..p + 4].try_into().unwrap()) as usize
}

fn find_box(d: &[u8], mut p: usize, end: usize, name: &[u8; 4]) -> usize {
    while p + 8 <= end {
        let size = be32(d, p);
        if &d[p + 4..p + 8] == name {
            return p;
        }
        assert!(size >= 8);
        p += size;
    }
    panic!("Box {} fehlt", String::from_utf8_lossy(name));
}

/// Hängt eine `clap`-Box (Werte als Zähler, Nenner 1) hinter den `avc1`-Eintrag und passt alle
/// Elternboxen an. Setzt voraus, dass `mdat` vor `moov` liegt (ffmpeg-Standard ohne faststart).
fn insert_clap(data: &[u8], aperture: (u32, u32), offset: (u32, u32)) -> Vec<u8> {
    let mut d = data.to_vec();
    let mut path = Vec::new();
    let (mut start, mut end) = (0, d.len());
    for name in [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"] {
        let p = find_box(&d, start, end, name);
        path.push(p);
        (start, end) = (p + 8, p + be32(&d, p));
    }
    let entry = find_box(&d, start + 8, end, b"avc1");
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

/// Größe der Ausgabe (Breite, Höhe) laut Statistik.
fn size(data: &[u8]) -> (u32, u32) {
    let r = hash_video(
        &SliceSource(data),
        &Options {
            seconds_per_hash: 0.2,
            mode: Mode::Full,
            part: None,
        },
    )
    .unwrap();
    (r.stats.width, r.stats.height)
}

fn run(data: &[u8], mode: Mode) -> Result<usize, String> {
    hash_video(
        &SliceSource(data),
        &Options {
            seconds_per_hash: 0.2,
            mode,
            part: None,
        },
    )
    .map(|r| r.frames.len())
    .map_err(|e| e.to_string())
}

fn expect_rejected(data: &[u8], reason: &str, what: &str) {
    for mode in [Mode::Full, Mode::SkipNonRef] {
        let err = run(data, mode).expect_err(what);
        assert!(err.starts_with(reason), "{what}: {err}");
    }
}

#[test]
fn mp4_clap_is_applied() {
    if !have_ffmpeg() {
        return;
    }
    let t = TempDir::new("clap");
    let plain = make(&t.0, "plain.mp4", &[]);
    assert_eq!(size(&plain), (160, 90));
    // 160x90, Apertur 140x70 mittig: ffmpeg beschneidet 10/10/10/10, die Ausgabe ist 140x70.
    let clap = insert_clap(&plain, (140, 70), (0, 0));
    assert_eq!(size(&clap), (140, 70));
    // Neutrale Apertur (volle Größe): ffmpeg legt nichts an, Hash wie ohne `clap`.
    let neutral = insert_clap(&plain, (160, 90), (0, 0));
    assert_eq!(size(&neutral), (160, 90));
    // Größer als das Bild: ffmpeg verwirft die Box als ungültig, kein Beschnitt.
    let too_big = insert_clap(&plain, (200, 90), (0, 0));
    assert_eq!(size(&too_big), (160, 90));
    // Der Rand rundet wie der `crop`-Filter auf das Chroma-Raster (hier: Breite 139 -> 138).
    let odd = insert_clap(&plain, (139, 90), (0, 0));
    assert_eq!(size(&odd), (138, 90));
}

#[test]
fn mp4_clap_unclear_is_rejected() {
    if !have_ffmpeg() {
        return;
    }
    let t = TempDir::new("clapbad");
    let plain = make(&t.0, "plain.mp4", &[]);
    // Nenner 0 in der Apertur: nicht auswertbar, also abgelehnt statt geraten.
    let mut clap = insert_clap(&plain, (140, 70), (0, 0));
    let at = clap.windows(4).position(|w| w == b"clap").unwrap() + 4;
    clap[at + 4..at + 8].copy_from_slice(&0u32.to_be_bytes());
    expect_rejected(&clap, "unsupported:container_crop", "clap Nenner 0");
}

#[test]
fn mkv_pixel_crop_is_applied() {
    if !have_ffmpeg() {
        return;
    }
    let t = TempDir::new("mkvcrop");
    let plain = make(&t.0, "plain.mp4", &[]);
    // Der Matroska-Muxer schreibt `PixelCrop*` aus dem Frame-Cropping der `clap`-Box.
    let clap = t.0.join("clap.mp4");
    std::fs::write(&clap, insert_clap(&plain, (140, 70), (0, 0))).unwrap();
    let mkv = t.0.join("crop.mkv");
    ffmpeg(&[
        "-i",
        clap.to_str().unwrap(),
        "-c",
        "copy",
        mkv.to_str().unwrap(),
    ]);
    assert_eq!(size(&std::fs::read(&mkv).unwrap()), (140, 70));
    // Gleicher Strom ohne Beschnitt.
    let ok = t.0.join("ok.mkv");
    ffmpeg(&[
        "-i",
        t.0.join("plain.mp4").to_str().unwrap(),
        "-c",
        "copy",
        ok.to_str().unwrap(),
    ]);
    assert_eq!(size(&std::fs::read(ok).unwrap()), (160, 90));
}

#[test]
fn sei_display_orientation_is_rejected() {
    if !have_ffmpeg() {
        return;
    }
    let t = TempDir::new("sei");
    for (name, bsf, rejected) in [
        (
            "r90.mp4",
            "h264_metadata=display_orientation=insert:rotate=90",
            true,
        ),
        (
            "flip.mkv",
            "h264_metadata=display_orientation=insert:flip=horizontal",
            true,
        ),
        (
            "r90.mkv",
            "h264_metadata=display_orientation=insert:rotate=90",
            true,
        ),
        // Drehung 0 ohne Spiegelung: ffmpeg legt keine Matrix an.
        (
            "r0.mp4",
            "h264_metadata=display_orientation=insert:rotate=0",
            false,
        ),
    ] {
        let data = make(&t.0, name, &["-bsf:v", bsf]);
        if rejected {
            expect_rejected(&data, "unsupported:rotation", name);
        } else {
            assert!(run(&data, Mode::Full).unwrap() > 0, "{name}");
        }
    }
}
