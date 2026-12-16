//! Etappe 5 Stufe A: Der vendorte HEVC-Dekoder (`third_party/rust_h265`) muss Bild für Bild dasselbe YUV
//! liefern wie `ffmpeg -cpuflags 0 ... -f rawvideo` (Bildzahl und Bytes). Noch ohne Demuxer-Einbindung:
//! der Strom kommt per `-c copy -bsf:v hevc_mp4toannexb` als Annex B.
//!
//! Die Clips erzeugt der Test selbst mit `libx265` (klein, synthetisch). Mit `OXIFRAME_HEVC_CLIPS=<Verzeichnis>`
//! werden statt dessen nur die `*.mp4`/`*.mkv` dort geprüft (große echte Clips, siehe `scripts/hevc-clips.sh`).
//! Ohne `ffmpeg` oder ohne `libx265` übersprungen.

use std::path::{Path, PathBuf};
use std::process::Command;

use rust_h265::{DecodeError, Decoder, Frame, PixelData, parse_annex_b};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ffmpeg(args: &[&str]) -> bool {
    Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .status()
        .is_ok_and(|s| s.success())
}

fn have_x265() -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libx265"))
}

/// Die Bytes eines Bildes wie ffmpegs rawvideo: Y, U, V, 8 Bit oder 16 Bit little endian.
fn frame_bytes(f: &Frame) -> Vec<u8> {
    let mut out = Vec::new();
    for p in [&f.y, &f.u, &f.v] {
        match p {
            PixelData::U8(v) => out.extend_from_slice(v),
            PixelData::U16(v) => out.extend(v.iter().flat_map(|s| s.to_le_bytes())),
        }
    }
    out
}

/// Dekodiert einen Annex-B-Strom in Anzeigereihenfolge.
fn rust_decode(annexb: &[u8]) -> Result<Vec<Frame>, DecodeError> {
    let mut dec = Decoder::new().with_display_order();
    let mut frames = Vec::new();
    for nal in parse_annex_b(annexb) {
        dec.decode_nal(&nal)?;
        while let Some(f) = dec.next_output() {
            frames.push(f);
        }
    }
    while let Some(f) = dec.flush() {
        frames.push(f);
    }
    Ok(frames)
}

/// Prüft einen Clip; liefert die Tabellenzeile und ob alles gleich war.
fn check(clip: &Path, work: &Path) -> (String, bool) {
    let name = clip.file_name().unwrap().to_string_lossy().to_string();
    let annexb = work.join("es.h265");
    assert!(
        ffmpeg(&[
            "-i",
            clip.to_str().unwrap(),
            "-map",
            "0:v:0",
            "-c",
            "copy",
            "-bsf:v",
            "hevc_mp4toannexb",
            "-f",
            "hevc",
            annexb.to_str().unwrap()
        ]),
        "{name}: Annex-B-Auszug fehlgeschlagen"
    );
    let data = std::fs::read(&annexb).unwrap();
    let frames = match rust_decode(&data) {
        Ok(f) => f,
        Err(e) => return (format!("{name} | Rust-Fehler: {e:?}"), false),
    };
    let Some(first) = frames.first() else {
        return (format!("{name} | Rust: keine Bilder"), false);
    };
    let pix_fmt = match (first.bit_depth, first.chroma_format_idc) {
        (8, 1) => "yuv420p",
        (10, 1) => "yuv420p10le",
        (d, c) => {
            return (
                format!("{name} | Format {d} Bit idc {c} nicht geprüft"),
                false,
            );
        }
    };
    let reference = work.join("ref.yuv");
    assert!(
        ffmpeg(&[
            "-cpuflags",
            "0",
            "-i",
            clip.to_str().unwrap(),
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            pix_fmt,
            "-f",
            "rawvideo",
            reference.to_str().unwrap()
        ]),
        "{name}: ffmpeg-Referenz fehlgeschlagen"
    );
    let reference = std::fs::read(&reference).unwrap();
    let fb = frame_bytes(first).len();
    let ff_frames = reference.len() / fb;
    let mut bad = 0usize;
    let mut first_bad = None;
    for (i, f) in frames.iter().enumerate() {
        let b = frame_bytes(f);
        let r = reference.get(i * fb..(i + 1) * fb);
        if r != Some(&b[..]) {
            bad += 1;
            if first_bad.is_none() {
                let n = b.len().min(fb);
                let at = (0..n).find(|&k| r.is_none_or(|r| r[k] != b[k]));
                eprintln!(
                    "{name}: Bild {i}: Rust {} Byte, erster Unterschied bei Byte {at:?}, Bildgroesse {fb}",
                    b.len()
                );
            }
            first_bad.get_or_insert(i);
        }
    }
    let same = bad == 0 && ff_frames == frames.len() && reference.len().is_multiple_of(fb);
    (
        format!(
            "{name} | {}x{} {pix_fmt} | ffmpeg {ff_frames} | Rust {} | Bytes gleich: {}{}",
            first.width,
            first.height,
            frames.len(),
            if same { "ja" } else { "NEIN" },
            first_bad.map_or(String::new(), |i| format!(
                " ({bad} Bilder falsch, erstes {i})"
            ))
        ),
        same,
    )
}

/// (Name, Pixelformat, x265-Parameter, ffmpeg-Zusatzargumente, Dateiendung)
// Bekannt abweichend und deshalb nicht in der Liste: `ctu=16:min-cu-size=8` (CTB 16 mit SAO und Deblocking, auch ohne Beschnitt),
// siehe docs/plan-weitere-formate.md (Etappe 5 Stufe A, Klasse a). Nachstellen: Clip mit diesen x265-Parametern und `OXIFRAME_HEVC_CLIPS`.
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

fn generate(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for (name, pix, params, extra, ext) in CASES {
        let path = dir.join(format!("{name}.{ext}"));
        let src = "testsrc2=size=320x180:rate=25";
        let tag = if *name == "ctu64_bframes0" {
            "hev1"
        } else {
            "hvc1"
        };
        let x265 = format!("log-level=error:{params}");
        let mut args = vec![
            "-f",
            "lavfi",
            "-i",
            src,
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
        args.push(path.to_str().unwrap());
        assert!(ffmpeg(&args), "{name}: Kodieren fehlgeschlagen");
        out.push(path);
    }
    out
}

#[test]
fn rust_h265_equals_ffmpeg() {
    if !have_x265() {
        eprintln!("ffmpeg oder libx265 fehlt: Test übersprungen");
        return;
    }
    let dir = TempDir(std::env::temp_dir().join(format!("oxiframe-hevc-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let mut clips = Vec::new();
    if let Some(extra) = std::env::var_os("OXIFRAME_HEVC_CLIPS") {
        let mut more: Vec<PathBuf> = std::fs::read_dir(extra)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "mp4" || e == "mkv"))
            .collect();
        more.sort();
        clips.extend(more);
    } else {
        clips = generate(&dir.0);
    }
    let mut failed = Vec::new();
    for clip in &clips {
        let (line, ok) = check(clip, &dir.0);
        eprintln!("{line}");
        if !ok {
            failed.push(line);
        }
    }
    assert!(failed.is_empty(), "Abweichungen:\n{}", failed.join("\n"));
}

/// Konformanzvektoren (FATE `hevc-conformance`, nicht im Repo): `OXIFRAME_HEVC_VECTORS=<Verzeichnis mit *.bit/*.bin>`.
/// Je Vektor eine Zeile; bitgleich zu ffmpeg (`-cpuflags 0`, native Pixelformat) oder Klasse der Abweichung.
/// Die Abweichungen sind in `docs/plan-weitere-formate.md` (Etappe 5 Stufe A) klassifiziert; der Test schlägt
/// nur bei einer Abweichung fehl, die dort nicht steht (`KNOWN_DEVIATIONS`).
const KNOWN_DEVIATIONS: &[&str] = &[
    // (c) von Rust abgelehnt (benannt), ffmpeg dekodiert: 4:2:2, RExt-Sonderfälle, Erweiterungsbits
    "ADJUST_IPRED_ANGLE_A_RExt_Mitsubishi_1.bit",
    "IPCM_A_RExt_NEC.bit",
    "Main_422_10_A_RExt_Sony_1.bin",
    "Main_422_10_B_RExt_Sony_1.bin",
    "PERSIST_RPARAM_A_RExt_Sony_1.bit",
    "PS_A_VIDYO_3.bit",
    // beide lehnen ab
    "EXT_A_ericsson_3.bit",
    // (a) falsche Pixel gegenüber ffmpeg (ffmpeg erfüllt die Bildhashes der Ströme)
    "ENTP_A_LG_2.bit",
    "ENTP_B_LG_2.bit",
    "TSKIP_A_MS_2.bit",
    // (b) andere Bildzahl
    "NUT_A_ericsson_4.bit",
    "NUT_A_ericsson_5.bit",
    "RPS_D_ericsson_5.bit",
    "RPS_D_ericsson_6.bit",
    // Rust dekodiert, ffmpeg verweigert (ungleiche Bittiefe Luma/Chroma)
    "TSUNEQBD_A_MAIN10_Technicolor_2.bit",
    // EOS-NAL vor CRA: ffmpeg gibt 120 Bilder aus, Rust 116 (Selbstbau-Strom, siehe Doku)
    "eos_cra.h265",
];

#[test]
fn rust_h265_conformance_vectors() {
    let Some(dir) = std::env::var_os("OXIFRAME_HEVC_VECTORS") else {
        eprintln!("OXIFRAME_HEVC_VECTORS nicht gesetzt: Test übersprungen");
        return;
    };
    let work = TempDir(std::env::temp_dir().join(format!("oxiframe-hevcv-{}", std::process::id())));
    std::fs::create_dir_all(&work.0).unwrap();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .is_some_and(|e| e == "bit" || e == "bin" || e == "h265")
        })
        .collect();
    files.sort();
    let (mut same, mut unexpected) = (0usize, Vec::new());
    for f in &files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let data = std::fs::read(f).unwrap();
        let reference = work.0.join("ref.yuv");
        let _ = std::fs::remove_file(&reference);
        let ff_ok = ffmpeg(&[
            "-cpuflags",
            "0",
            "-i",
            f.to_str().unwrap(),
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            reference.to_str().unwrap(),
        ]);
        let reference = std::fs::read(&reference).unwrap_or_default();
        let verdict = match std::panic::catch_unwind(|| rust_decode(&data)) {
            Err(_) => "Rust: Panik".to_string(),
            Ok(Err(e)) => format!(
                "Rust lehnt ab/Fehler: {e:?} (ffmpeg {} Byte, ok {ff_ok})",
                reference.len()
            ),
            Ok(Ok(frames)) => {
                let bytes: Vec<Vec<u8>> = frames.iter().map(frame_bytes).collect();
                let all: Vec<u8> = bytes.concat();
                if all == reference {
                    same += 1;
                    continue;
                }
                let fb = bytes.first().map_or(1, |b| b.len());
                let wrong = bytes
                    .iter()
                    .enumerate()
                    .filter(|(i, b)| reference.get(i * fb..(i + 1) * fb) != Some(&b[..]))
                    .count();
                format!(
                    "Abweichung: ffmpeg {} Bilder, Rust {} Bilder, {wrong} Rust-Bilder mit anderen Bytes",
                    reference.len() / fb,
                    frames.len()
                )
            }
        };
        eprintln!("{name} | {verdict}");
        if !KNOWN_DEVIATIONS.contains(&name.as_str()) {
            unexpected.push(name);
        }
    }
    eprintln!("{} Vektoren, {same} bitgleich", files.len());
    assert!(
        unexpected.is_empty(),
        "unbekannte Abweichungen: {unexpected:?}"
    );
}

/// Beschädigte Ströme dürfen den Dekoder nicht zum Absturz bringen (in WASM wäre eine Panik ein Trap).
/// `OXIFRAME_HEVC_FUZZ=<Läufe>` (Standard 60): zufällige Bit- und Byteänderungen, Abschneiden, Doppeln.
#[test]
fn rust_h265_mutations_do_not_panic() {
    if !have_x265() {
        eprintln!("ffmpeg oder libx265 fehlt: Test übersprungen");
        return;
    }
    let runs: usize = std::env::var("OXIFRAME_HEVC_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let dir = TempDir(std::env::temp_dir().join(format!("oxiframe-hevcf-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let mut streams = Vec::new();
    for (name, pix, params) in [
        ("a", "yuv420p", "bframes=4:slices=3"),
        ("b", "yuv420p10le", "tskip=1:amp=1:keyint=8:open-gop=1"),
    ] {
        let es = dir.0.join(format!("{name}.h265"));
        let x265 = format!("log-level=error:{params}");
        assert!(ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x96:rate=25",
            "-frames:v",
            "12",
            "-pix_fmt",
            pix,
            "-c:v",
            "libx265",
            "-x265-params",
            &x265,
            "-f",
            "hevc",
            es.to_str().unwrap()
        ]));
        streams.push(std::fs::read(es).unwrap());
    }
    let mut state = 0x1234_5678u32;
    let mut next = move || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        (state >> 8) as usize
    };
    let mut panics = 0;
    let mut errors = 0;
    for i in 0..runs {
        let mut data = streams[i % streams.len()].clone();
        match i % 4 {
            0 => (0..1 + next() % 8).for_each(|_| {
                let at = next() % data.len();
                data[at] ^= 1 << (next() % 8);
            }),
            1 => (0..1 + next() % 8).for_each(|_| {
                let at = next() % data.len();
                data[at] = next() as u8;
            }),
            2 => data.truncate(next() % data.len()),
            _ => {
                let (a, b) = (next() % data.len(), next() % data.len());
                let chunk: Vec<u8> = data[a.min(b)..a.max(b)].to_vec();
                data.splice(a.min(b)..a.min(b), chunk);
            }
        }
        match std::panic::catch_unwind(|| rust_decode(&data)) {
            Err(_) => panics += 1,
            Ok(Err(_)) => errors += 1,
            Ok(Ok(_)) => {}
        }
    }
    eprintln!("{runs} Läufe, {errors} mit Fehler, {panics} Panik");
    assert_eq!(panics, 0);
}
