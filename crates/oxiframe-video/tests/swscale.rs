//! Der allgemeine swscale-Pfad (`swscale.rs`, Etappe 4) muss `ffmpeg -cpuflags 0 ... scale=lanczos,
//! format=rgb24` Byte für Byte treffen: ungerade Höhe und Breite bei 4:2:0 8 Bit, 4:2:0 10 Bit, 4:2:2 mit
//! ungerader Breite oder Höhe; alle fünf Farbmatrizen, begrenzter und voller Bereich, Zufallsbilder mit
//! vollem Wertebereich und harten Kanten. Ohne `ffmpeg` übersprungen. Dazu die Tabellen-Absicherung:
//! die Koeffizienten (`init_filter`) gegen eine eingebaute Referenz.

use std::path::PathBuf;
use std::process::Command;

use oxiframe_video::swscale::{GeneralPlan, init_filter, sin_det};
use oxiframe_video::yuv::{ColorMatrix, YuvToRgb};

struct TempDir(PathBuf);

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

struct Lcg(u32);

impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        self.0 >> 8
    }
}

/// Zufallsebene mit Extremwerten und harten Kanten (Streifen) bis `max`.
fn plane(len: usize, width: usize, max: u32, seed: u32, mode: u32) -> Vec<u16> {
    let mut rng = Lcg(seed);
    (0..len)
        .map(|i| match mode {
            // reiner Zufall
            0 => (rng.next() % (max + 1)) as u16,
            // harte Kanten: Blöcke 0 oder max, dazwischen Zufall
            1 => {
                let (x, y) = (i % width, i / width);
                match ((x / 3) + (y / 2)) % 4 {
                    0 => 0,
                    1 => max as u16,
                    2 => (rng.next() % (max + 1)) as u16,
                    _ => (max / 2) as u16,
                }
            }
            // Randbereiche (16/235/240 und knapp daneben)
            _ => {
                let pick = [0u32, 1, 16, 17, 234, 235, 240, 241, 254, max];
                (pick[(rng.next() % 10) as usize] * (max + 1) / 256).min(max) as u16
            }
        })
        .collect()
}

fn bytes(p: &[u16], depth: u8) -> Vec<u8> {
    if depth == 8 {
        p.iter().map(|&v| v as u8).collect()
    } else {
        p.iter().flat_map(|v| v.to_le_bytes()).collect()
    }
}

const MATRICES: [(ColorMatrix, &str); 5] = [
    (ColorMatrix::Bt709, "bt709"),
    (ColorMatrix::Bt601, "smpte170m"),
    (ColorMatrix::Fcc, "fcc"),
    (ColorMatrix::Smpte240m, "smpte240m"),
    (ColorMatrix::Bt2020Nc, "bt2020nc"),
];

fn ffmpeg_rgb(
    dir: &std::path::Path,
    cpuflags: Option<&str>,
    pix_fmt: &str,
    (w, h): (usize, usize),
    input: &std::path::Path,
    name: &str,
    range: &str,
) -> Vec<u8> {
    let out = dir.join("out.rgb");
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin", "-y"]);
    if let Some(flags) = cpuflags {
        cmd.args(["-cpuflags", flags]);
    }
    let status = cmd
        .args(["-f", "rawvideo", "-pix_fmt", pix_fmt])
        .args(["-s", &format!("{w}x{h}"), "-i"])
        .arg(input)
        .args([
            "-vf",
            &format!(
                "setparams=colorspace={name}:range={range},scale=iw:ih:flags=lanczos,format=rgb24"
            ),
            "-f",
            "rawvideo",
        ])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg {pix_fmt} {w}x{h}");
    let v = std::fs::read(&out).unwrap();
    let _ = std::fs::remove_file(&out);
    v
}

/// `(Breite, Höhe, vsub, Tiefe, pix_fmt)`
type Case = (usize, usize, u32, u8, &'static str);

const CASES: &[Case] = &[
    (64, 35, 1, 8, "yuv420p"),
    (63, 35, 1, 8, "yuv420p"),
    (66, 37, 1, 8, "yuv420p"),
    (67, 9, 1, 8, "yuv420p"),
    (64, 36, 1, 10, "yuv420p10le"),
    (66, 34, 1, 10, "yuv420p10le"),
    (65, 36, 1, 10, "yuv420p10le"),
    (65, 35, 1, 10, "yuv420p10le"),
    (64, 35, 1, 10, "yuv420p10le"),
    (64, 35, 0, 8, "yuv422p"),
    (63, 36, 0, 10, "yuv422p10le"),
    (64, 35, 0, 10, "yuv422p10le"),
];

fn run_cases(cpuflags: Option<&str>, frames: u32) {
    let dir = TempDir(std::env::temp_dir().join(format!(
        "oxiframe-sws-{}-{}",
        std::process::id(),
        cpuflags.unwrap_or("default")
    )));
    std::fs::create_dir_all(&dir.0).unwrap();
    for &(w, h, vsub, depth, pix_fmt) in CASES {
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(1 << vsub);
        let plan = GeneralPlan::new(w, h, vsub).unwrap();
        let max = (1u32 << depth) - 1;
        for frame in 0..frames {
            let mode = frame % 3;
            let seed = 1000 * frame + (w * 31 + h) as u32;
            let y = plane(w * h, w, max, seed, mode);
            let u = plane(cw * ch, cw, max, seed + 1, mode);
            let v = plane(cw * ch, cw, max, seed + 2, (mode + 1) % 3);
            let input = dir.0.join("in.yuv");
            std::fs::write(
                &input,
                [bytes(&y, depth), bytes(&u, depth), bytes(&v, depth)].concat(),
            )
            .unwrap();
            for (mi, (matrix, name)) in MATRICES.iter().enumerate() {
                if frame % 5 != mi as u32 % 5 && frame >= 5 {
                    continue;
                }
                for (full, range) in [(false, "tv"), (true, "pc")] {
                    let expected =
                        ffmpeg_rgb(&dir.0, cpuflags, pix_fmt, (w, h), &input, name, range);
                    let mut rgb = vec![0u8; w * h * 3];
                    let conv = YuvToRgb::new(*matrix, full);
                    if depth == 8 {
                        let (y8, u8_, v8): (Vec<u8>, Vec<u8>, Vec<u8>) = (
                            y.iter().map(|&x| x as u8).collect(),
                            u.iter().map(|&x| x as u8).collect(),
                            v.iter().map(|&x| x as u8).collect(),
                        );
                        conv.convert_general(&plan, 8, &y8, &u8_, &v8, &mut rgb)
                            .unwrap();
                    } else {
                        conv.convert_general(&plan, 10, &y, &u, &v, &mut rgb)
                            .unwrap();
                    }
                    if rgb != expected {
                        let first = rgb.iter().zip(&expected).position(|(a, b)| a != b).unwrap();
                        let diff = rgb.iter().zip(&expected).filter(|(a, b)| a != b).count();
                        panic!(
                            "{pix_fmt} {w}x{h} {name} {range} Bild {frame} Modus {mode}: {diff} von {} Bytes anders, erstes bei {first} (Zeile {}, Spalte {}): {} statt {}",
                            rgb.len(),
                            first / 3 / w,
                            first / 3 % w,
                            rgb[first],
                            expected[first]
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn general_path_equals_swscale_c() {
    if have_ffmpeg() {
        run_cases(Some("0"), 6);
    }
}

#[test]
fn sin_det_matches_known_values() {
    // Referenzwerte (glibc): sin(M_PI) und Nachbarn, in denen die Reduktion alle Bits braucht.
    assert_eq!(sin_det(std::f64::consts::PI), 1.2246467991473532e-16);
    assert_eq!(sin_det(0.0), 0.0);
    assert_eq!(sin_det(std::f64::consts::FRAC_PI_2), 1.0);
    assert_eq!(sin_det(1.0), 0.8414709848078965);
    assert_eq!(sin_det(2.0 * std::f64::consts::PI), -2.4492935982947064e-16);
    assert_eq!(sin_det(3.0 * std::f64::consts::PI), 3.6739403974420594e-16);
}

#[test]
fn two_to_one_filters_are_stable() {
    // 180 -> 360 Chroma-Zeilen: exakt zwei Phasen (Abstand 1/4 und 3/4), Summe je Zeile 4096.
    let f = init_filter((180 << 16) / 360, 180, 360, 1 << 12, 128, 128, sin_det).unwrap();
    for i in 0..360 {
        let s: i32 = f.coef[i * f.size..(i + 1) * f.size]
            .iter()
            .map(|&c| c as i32)
            .sum();
        assert_eq!(s, 4096, "Zeile {i}");
    }
    assert!(f.size > 2);
}

/// Größen wie in Clips: die Filter haben dort viele Phasen, ffmpeg teilt das Bild auf Slice-Threads auf.
const LARGE: &[Case] = &[
    (640, 359, 1, 8, "yuv420p"),
    (639, 359, 1, 8, "yuv420p"),
    (720, 405, 1, 8, "yuv420p"),
    (1280, 720, 1, 10, "yuv420p10le"),
    (639, 359, 1, 10, "yuv420p10le"),
    (1920, 1080, 1, 10, "yuv420p10le"),
];

fn run_large(cpuflags: Option<&str>, report_only: bool) {
    let dir = TempDir(std::env::temp_dir().join(format!(
        "oxiframe-swsl-{}-{}",
        std::process::id(),
        cpuflags.unwrap_or("default")
    )));
    std::fs::create_dir_all(&dir.0).unwrap();
    for &(w, h, vsub, depth, pix_fmt) in LARGE {
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(1 << vsub);
        let plan = GeneralPlan::new(w, h, vsub).unwrap();
        let max = (1u32 << depth) - 1;
        for frame in 0..2u32 {
            let seed = 77 * frame + (w * 31 + h) as u32;
            let y = plane(w * h, w, max, seed, frame);
            let u = plane(cw * ch, cw, max, seed + 1, frame);
            let v = plane(cw * ch, cw, max, seed + 2, frame + 1);
            let input = dir.0.join("in.yuv");
            std::fs::write(
                &input,
                [bytes(&y, depth), bytes(&u, depth), bytes(&v, depth)].concat(),
            )
            .unwrap();
            let expected = ffmpeg_rgb(&dir.0, cpuflags, pix_fmt, (w, h), &input, "bt709", "tv");
            let mut rgb = vec![0u8; w * h * 3];
            let conv = YuvToRgb::new(ColorMatrix::Bt709, false);
            if depth == 8 {
                let f = |p: &[u16]| p.iter().map(|&x| x as u8).collect::<Vec<u8>>();
                conv.convert_general(&plan, 8, &f(&y), &f(&u), &f(&v), &mut rgb)
                    .unwrap();
            } else {
                conv.convert_general(&plan, 10, &y, &u, &v, &mut rgb)
                    .unwrap();
            }
            let diff = rgb.iter().zip(&expected).filter(|(a, b)| a != b).count();
            let maxd = rgb
                .iter()
                .zip(&expected)
                .map(|(&a, &b)| (a as i32 - b as i32).abs())
                .max()
                .unwrap();
            if report_only {
                eprintln!(
                    "{pix_fmt} {w}x{h} cpuflags={cpuflags:?} Bild {frame}: {diff} von {} Bytes anders, größte Abweichung {maxd}",
                    rgb.len()
                );
            } else {
                assert_eq!(diff, 0, "{pix_fmt} {w}x{h} Bild {frame}");
            }
        }
    }
}

#[test]
fn general_path_equals_swscale_c_large() {
    if have_ffmpeg() {
        run_large(Some("0"), false);
    }
}

/// Bericht (kein Test im eigentlichen Sinn): SIMD-Pfad von ffmpeg (Standard-CPU-Flags) gegen den Nachbau.
/// `cargo test --release -p oxiframe-video --test swscale simd_report -- --ignored --nocapture`
#[test]
#[ignore]
fn simd_report() {
    if have_ffmpeg() {
        run_large(None, true);
    }
}

fn glibc_sin(x: f64) -> f64 {
    x.sin()
}

/// Filter für Größe `n` (Chroma `ceil(n/2)` -> `n`) mit beiden `sin`-Rechnungen, vertikal (`one = 1<<12`) und
/// horizontal (`one = 1<<14`). Gibt die Größen zurück, bei denen sie sich unterscheiden.
fn filter_mismatches(sizes: impl Iterator<Item = i64>) -> Vec<(i64, i64)> {
    let mut bad = Vec::new();
    for n in sizes {
        let cs = (n + 1) / 2;
        let inc = ((cs << 16) + (n >> 1)) / n;
        for one in [1i64 << 12, 1 << 14] {
            let a = init_filter(inc, cs, n, one, 128, 128, sin_det);
            let b = init_filter(inc, cs, n, one, 128, 128, glibc_sin);
            if a != b {
                bad.push((n, one));
            }
        }
    }
    bad
}

/// Die Filter mit eigenem `sin` sind gleich denen mit dem `sin` der C-Bibliothek (glibc; auf anderen Hosts
/// kann `f64::sin` in der letzten Stelle abweichen, dann ist dieser Test nicht aussagekräftig).
#[test]
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn filters_equal_glibc_sin() {
    let mut sizes: Vec<i64> = (3..=400).collect();
    sizes.extend([
        405, 406, 479, 480, 481, 575, 576, 577, 719, 720, 721, 1079, 1080, 1081, 1439, 1440, 2159,
        2160, 2161, 4319, 4320,
    ]);
    assert_eq!(filter_mismatches(sizes.into_iter()), vec![]);
}

/// Alle Größen bis `MAX_DIM` (rund eine Minute): `cargo test --release -p oxiframe-video --test swscale -- --ignored`.
#[test]
#[ignore]
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn filters_equal_glibc_sin_exhaustive() {
    let bad = filter_mismatches(3..=oxiframe_video::swscale::MAX_DIM as i64);
    assert_eq!(bad, vec![]);
}

/// `sin_det` gegen `f64::sin` auf den Argumenten, die `initFilter` bildet (Vielfache von 2^-17·π und
/// 2^-17·π/3 bis 3,5·π): Abweichungen höchstens 1 ULP, Anzahl gezählt.
#[test]
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn sin_det_is_within_one_ulp() {
    let (mut diff, mut total) = (0u32, 0u32);
    for k in 0..20000u64 {
        let floatd = (k * 977 % (1 << 19)) as f64 / (1u64 << 17) as f64;
        for x in [
            floatd * std::f64::consts::PI,
            floatd * std::f64::consts::PI / 3.0,
        ] {
            let (a, b) = (sin_det(x), x.sin());
            total += 1;
            if a != b {
                diff += 1;
                assert!(
                    (a.to_bits() as i64 - b.to_bits() as i64).abs() <= 1,
                    "sin({x}) = {a} gegen {b}"
                );
            }
        }
    }
    eprintln!("sin_det weicht bei {diff} von {total} Argumenten um 1 ULP von glibc ab");
}
