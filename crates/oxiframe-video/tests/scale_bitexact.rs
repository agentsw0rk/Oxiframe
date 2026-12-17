//! Der Skalierer (`scale.rs`) gegen `ffmpeg -cpuflags 0 ... scale=W:H:flags=lanczos,format=rgb24`, Byte für Byte,
//! auf Zufallsebenen mit Extremwerten (Rohdaten, kein Codec). Quellformate yuv420p, yuv422p, yuv420p10le,
//! yuv422p10le; Quell- und Zielgrößen quer durch die Liste der CLI (`--downsample`, Embeddings 224).
//! Ohne `ffmpeg` übersprungen. `TMPDIR` bestimmt, wo die Rohdateien liegen.

use std::path::PathBuf;
use std::process::Command;

use oxiframe_video::scale::ScalePlan;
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

/// Ebene: Modus 0 Zufall, 1 harte Kanten, 2 Randwerte, 3 glatter Verlauf mit etwas Rauschen.
fn plane(len: usize, width: usize, max: u32, seed: u32, mode: u32) -> Vec<u16> {
    let mut rng = Lcg(seed);
    (0..len)
        .map(|i| {
            let (x, y) = (i % width, i / width);
            match mode {
                0 => (rng.next() % (max + 1)) as u16,
                1 => match ((x / 3) + (y / 2)) % 4 {
                    0 => 0,
                    1 => max as u16,
                    2 => (rng.next() % (max + 1)) as u16,
                    _ => (max / 2) as u16,
                },
                2 => {
                    let pick = [0u32, 1, 16, 17, 234, 235, 240, 241, 254, max];
                    (pick[(rng.next() % 10) as usize] * (max + 1) / 256).min(max) as u16
                }
                _ => {
                    let v = ((x * 3 + y * 5) as u32 % (max + 1)) + rng.next() % 5;
                    v.min(max) as u16
                }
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

/// `(Name, vsub, Tiefe)`
const FORMATS: [(&str, u32, u8); 4] = [
    ("yuv420p", 1, 8),
    ("yuv422p", 0, 8),
    ("yuv420p10le", 1, 10),
    ("yuv422p10le", 0, 10),
];

fn ffmpeg_scaled(
    dir: &std::path::Path,
    pix_fmt: &str,
    (w, h): (usize, usize),
    (dw, dh): (usize, usize),
    input: &std::path::Path,
    matrix: &str,
    range: &str,
) -> Option<Vec<u8>> {
    let out = dir.join("out.rgb");
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y", "-cpuflags", "0"])
        .args(["-f", "rawvideo", "-pix_fmt", pix_fmt])
        .args(["-s", &format!("{w}x{h}"), "-i"])
        .arg(input)
        .args([
            "-vf",
            &format!(
                "setparams=colorspace={matrix}:range={range},scale={dw}:{dh}:flags=lanczos,format=rgb24"
            ),
            "-f",
            "rawvideo",
        ])
        .arg(&out)
        .status()
        .unwrap();
    if !status.success() {
        return None;
    }
    let v = std::fs::read(&out).unwrap();
    let _ = std::fs::remove_file(&out);
    Some(v)
}

/// Ein Fall: Bild erzeugen, beide Wege rechnen; `Err(Text)` bei Abweichung, `Ok(true)` bitgleich,
/// `Ok(false)` benannt abgelehnt.
fn check(
    dir: &std::path::Path,
    fmt: (&str, u32, u8),
    src: (usize, usize),
    dst: (usize, usize),
    seed: u32,
    mode: u32,
    matrix: (ColorMatrix, &str, bool),
) -> Result<bool, String> {
    let (pix_fmt, vsub, depth) = fmt;
    let (w, h) = src;
    if src == dst {
        return Ok(true);
    }
    let plan = match ScalePlan::new(src, vsub, dst, &YuvToRgb::new(matrix.0, matrix.2)) {
        Ok(p) => p,
        Err(_) => return Ok(false),
    };
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(1 << vsub));
    let max = (1u32 << depth) - 1;
    let y = plane(w * h, w, max, seed, mode);
    let u = plane(cw * ch, cw, max, seed + 1, mode);
    let v = plane(cw * ch, cw, max, seed + 2, (mode + 1) % 4);
    let input = dir.join("in.yuv");
    std::fs::write(
        &input,
        [bytes(&y, depth), bytes(&u, depth), bytes(&v, depth)].concat(),
    )
    .unwrap();
    let (m, name, full) = matrix;
    let range = if full { "pc" } else { "tv" };
    let expected = ffmpeg_scaled(dir, pix_fmt, src, dst, &input, name, range)
        .ok_or_else(|| format!("{pix_fmt} {src:?}->{dst:?}: ffmpeg lehnt ab, Kette nahm an"))?;
    let conv = YuvToRgb::new(m, full);
    let mut rgb = vec![0u8; dst.0 * dst.1 * 3];
    if depth == 8 {
        let f = |p: &[u16]| p.iter().map(|&x| x as u8).collect::<Vec<u8>>();
        conv.convert_scaled(&plan, 8, &f(&y), &f(&u), &f(&v), &mut rgb)
    } else {
        conv.convert_scaled(&plan, 10, &y, &u, &v, &mut rgb)
    }
    .unwrap();
    if rgb != expected {
        let first = rgb.iter().zip(&expected).position(|(a, b)| a != b).unwrap();
        let diff = rgb.iter().zip(&expected).filter(|(a, b)| a != b).count();
        return Err(format!(
            "{pix_fmt} {src:?}->{dst:?} {name} {range} Modus {mode}: {diff} von {} Bytes anders, erstes bei Zeile {}, Spalte {}, Kanal {}: {} statt {}",
            rgb.len(),
            first / 3 / dst.0,
            first / 3 % dst.0,
            first % 3,
            rgb[first],
            expected[first]
        ));
    }
    Ok(true)
}

fn tempdir(tag: &str) -> TempDir {
    let d = std::env::temp_dir().join(format!("oxiframe-scale-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

const BT709: (ColorMatrix, &str, bool) = (ColorMatrix::Bt709, "bt709", false);

fn run(tag: &str, fmts: &[usize], srcs: &[(usize, usize)], dsts: &[(usize, usize)], modes: &[u32]) {
    run_with(tag, fmts, srcs, dsts, modes, BT709);
}

fn run_with(
    tag: &str,
    fmts: &[usize],
    srcs: &[(usize, usize)],
    dsts: &[(usize, usize)],
    modes: &[u32],
    matrix: (ColorMatrix, &str, bool),
) {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempdir(tag);
    let (mut exact, mut rejected) = (0, 0);
    let mut errors = Vec::new();
    for &f in fmts {
        for &s in srcs {
            for &d in dsts {
                for &mode in modes {
                    match check(
                        &dir.0,
                        FORMATS[f],
                        s,
                        d,
                        (s.0 * 7 + d.0) as u32,
                        mode,
                        matrix,
                    ) {
                        Ok(true) => exact += 1,
                        Ok(false) => {
                            rejected += 1;
                            eprintln!("abgelehnt: {} {s:?}->{d:?}", FORMATS[f].0);
                        }
                        Err(e) => errors.push(e),
                    }
                }
            }
        }
    }
    eprintln!(
        "{tag}: bitgleich {exact}, abgelehnt {rejected}, abweichend {}",
        errors.len()
    );
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn small_matrix() {
    run(
        "small",
        &[0, 1, 2, 3],
        &[(64, 48), (65, 49), (100, 60), (30, 20)],
        &[
            (16, 16),
            (32, 32),
            (24, 40),
            (33, 17),
            (64, 64),
            (100, 100),
            (200, 120),
        ],
        &[0, 3],
    );
}

/// Quellgrößen der Aufgabe (Kantenfälle zuerst).
const SRCS_TINY: &[(usize, usize)] = &[
    (1, 1),
    (2, 2),
    (3, 3),
    (4, 4),
    (5, 3),
    (2, 7),
    (7, 2),
    (9, 9),
];
const SRCS: &[(usize, usize)] = &[
    (1920, 1080),
    (1280, 720),
    (1280, 534),
    (720, 576),
    (720, 480),
    (640, 360),
    (320, 240),
    (853, 480),
    (1279, 719),
];
/// Zielgrößen: Embeddings, `--downsample N` und nicht quadratische.
const DSTS: &[(usize, usize)] = &[
    (224, 224),
    (16, 16),
    (32, 32),
    (64, 64),
    (128, 128),
    (256, 256),
    (512, 512),
    (640, 360),
    (100, 300),
    (101, 55),
];

#[test]
fn sources_420() {
    run("s420", &[0], SRCS, DSTS, &[0, 3]);
}

#[test]
fn sources_422() {
    run("s422", &[1], SRCS, DSTS, &[0, 3]);
}

#[test]
fn sources_10bit() {
    run("s10", &[2, 3], &SRCS[1..], DSTS, &[3]);
}

#[test]
fn tiny_sources() {
    run(
        "tiny",
        &[0, 1, 2, 3],
        SRCS_TINY,
        &[(16, 16), (224, 224), (5, 5), (33, 17), (2, 2), (1, 1)],
        &[0],
    );
}

#[test]
fn uhd_4k() {
    run(
        "uhd",
        &[0],
        &[(3840, 2160)],
        &[(224, 224), (64, 64), (512, 512), (1920, 1080)],
        &[3],
    );
}

/// Erster Schritt allein gegen `format=yuv420p` (Planarausgabe, mit Dither bei 10 Bit).
fn check_planar(
    fmt: (&str, u32, u8),
    src: (usize, usize),
    dst: (usize, usize),
    mode: u32,
) -> Result<(), String> {
    let (pix_fmt, vsub, depth) = fmt;
    let dir = tempdir("planar");
    let (w, h) = src;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(1 << vsub));
    let max = (1u32 << depth) - 1;
    let y = plane(w * h, w, max, 5, mode);
    let u = plane(cw * ch, cw, max, 6, mode);
    let v = plane(cw * ch, cw, max, 7, (mode + 1) % 4);
    let input = dir.0.join("in.yuv");
    std::fs::write(
        &input,
        [bytes(&y, depth), bytes(&u, depth), bytes(&v, depth)].concat(),
    )
    .unwrap();
    let out = dir.0.join("out.yuv");
    let status = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-y",
            "-cpuflags",
            "0",
            "-f",
            "rawvideo",
            "-pix_fmt",
            pix_fmt,
        ])
        .args(["-s", &format!("{w}x{h}"), "-i"])
        .arg(&input)
        .args([
            "-vf",
            &format!("scale={}:{}:flags=lanczos,format=yuv420p", dst.0, dst.1),
            "-f",
            "rawvideo",
        ])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    let expected = std::fs::read(&out).unwrap();
    let mine = if depth == 8 {
        let f = |p: &[u16]| p.iter().map(|&x| x as u8).collect::<Vec<u8>>();
        oxiframe_video::scale::scale_to_yuv420p(src, vsub, dst, 8, &f(&y), &f(&u), &f(&v))
    } else {
        oxiframe_video::scale::scale_to_yuv420p(src, vsub, dst, 10, &y, &u, &v)
    }
    .map_err(|e| format!("{e:?}"))?;
    let got = mine.concat();
    if got == expected {
        return Ok(());
    }
    let (dcw, dcr) = (dst.0.div_ceil(2), dst.1.div_ceil(2));
    let sizes = [dst.0 * dst.1, dcw * dcr, dcw * dcr];
    let mut off = 0;
    let mut msg = String::new();
    for (i, n) in sizes.iter().enumerate() {
        let a = &got[off..off + n];
        let b = &expected[off..off + n];
        let diff = a.iter().zip(b).filter(|(x, y)| x != y).count();
        msg += &format!(" Ebene {i}: {diff}/{n} anders;");
        off += n;
    }
    Err(format!("{pix_fmt} {src:?}->{dst:?} Modus {mode}:{msg}"))
}

#[test]
fn planar_stage() {
    if !have_ffmpeg() {
        return;
    }
    let mut errs = Vec::new();
    for fmt in FORMATS {
        for (src, dst) in [
            ((200, 120), (100, 60)),
            ((200, 120), (51, 33)),
            ((1920, 1080), (175, 131)),
            ((90, 70), (180, 140)),
        ] {
            for mode in [0, 3] {
                if let Err(e) = check_planar(fmt, src, dst, mode) {
                    errs.push(e);
                }
            }
        }
    }
    assert!(errs.is_empty(), "{}", errs.join("\n"));
}

const BT601: (ColorMatrix, &str, bool) = (ColorMatrix::Bt601, "smpte170m", false);

/// Zweischritt (Faktor ab etwa 42): bei BT.601, begrenztem Bereich nachgebaut.
#[test]
fn cascade_bt601() {
    let srcs = &[
        (1920, 1080),
        (1280, 720),
        (1280, 534),
        (720, 576),
        (853, 480),
        (1279, 719),
        (640, 360),
    ];
    let dsts = &[(16, 16), (32, 32), (24, 40), (17, 15)];
    run_with("c601", &[0, 1], srcs, dsts, &[0, 3], BT601);
    run_with("c601-10", &[2, 3], &srcs[..3], &dsts[..2], &[3], BT601);
}

/// Alle Matrizen und beide Bereiche beim direkten Pfad.
#[test]
fn matrices_and_ranges() {
    let all = [
        (ColorMatrix::Bt709, "bt709"),
        (ColorMatrix::Bt601, "smpte170m"),
        (ColorMatrix::Fcc, "fcc"),
        (ColorMatrix::Smpte240m, "smpte240m"),
        (ColorMatrix::Bt2020Nc, "bt2020nc"),
    ];
    for (m, name) in all {
        for full in [false, true] {
            run_with(
                "mat",
                &[0, 3],
                &[(320, 240), (67, 35)],
                &[(64, 64), (101, 55)],
                &[0],
                (m, name, full),
            );
        }
    }
}

/// Grenze des Zweischritts: Filtergröße 256 läuft direkt, 257 über den Zweischritt (BT.601, begrenzt).
#[test]
fn cascade_boundary() {
    // Nach dem Kürzen der Filter: Breite 1316 -> 30 hat Größe 255 (direkt), 1317 Größe 256 (Zweischritt); entsprechend 746/747 -> 17.
    let srcs = &[(1316, 64), (1317, 64), (746, 64), (747, 64)];
    run_with(
        "cb",
        &[0, 1, 2],
        srcs,
        &[(30, 30), (17, 17)],
        &[0, 3],
        BT601,
    );
}

/// Laufzeit je Bild (`cargo test --release -- --ignored --nocapture bench`): Skalierer gegen ffmpeg (C-Pfad).
#[test]
#[ignore]
fn bench() {
    let conv = YuvToRgb::new(ColorMatrix::Bt601, false);
    for (src, dst) in [
        ((3840usize, 2160usize), (224usize, 224usize)),
        ((3840, 2160), (64, 64)),
        ((1920, 1080), (224, 224)),
        ((1920, 1080), (16, 16)),
        ((1280, 720), (224, 224)),
    ] {
        let plan = ScalePlan::new(src, 1, dst, &conv).unwrap();
        let (cw, cr) = (src.0.div_ceil(2), src.1.div_ceil(2));
        let y = plane(src.0 * src.1, src.0, 255, 1, 3)
            .iter()
            .map(|&x| x as u8)
            .collect::<Vec<u8>>();
        let u = plane(cw * cr, cw, 255, 2, 3)
            .iter()
            .map(|&x| x as u8)
            .collect::<Vec<u8>>();
        let v = plane(cw * cr, cw, 255, 3, 3)
            .iter()
            .map(|&x| x as u8)
            .collect::<Vec<u8>>();
        let mut rgb = vec![0u8; dst.0 * dst.1 * 3];
        let t = std::time::Instant::now();
        let n = 10;
        for _ in 0..n {
            conv.convert_scaled(&plan, 8, &y, &u, &v, &mut rgb).unwrap();
        }
        let mine = t.elapsed().as_secs_f64() / n as f64 * 1000.0;
        let dir = tempdir("bench");
        let input = dir.0.join("in.yuv");
        std::fs::write(
            &input,
            [
                y.clone(),
                u.clone(),
                v.clone(),
                y.clone(),
                u.clone(),
                v.clone(),
                y.clone(),
                u.clone(),
                v.clone(),
                y.clone(),
                u.clone(),
                v.clone(),
                y.clone(),
                u.clone(),
                v.clone(),
                y.clone(),
                u.clone(),
                v.clone(),
                y.clone(),
                u.clone(),
                v.clone(),
                y.clone(),
                u.clone(),
                v.clone(),
                y.clone(),
                u.clone(),
                v.clone(),
                y.clone(),
                u.clone(),
                v.clone(),
            ]
            .concat(),
        )
        .unwrap();
        let t = std::time::Instant::now();
        let st = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-nostdin",
                "-y",
                "-cpuflags",
                "0",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "yuv420p",
                "-s",
                &format!("{}x{}", src.0, src.1),
                "-i",
            ])
            .arg(&input)
            .args([
                "-vf",
                &format!("scale={}:{}:flags=lanczos,format=rgb24", dst.0, dst.1),
                "-threads",
                "1",
                "-f",
                "null",
                "-",
            ])
            .status()
            .unwrap();
        assert!(st.success());
        let ff = t.elapsed().as_secs_f64() / 10.0 * 1000.0;
        eprintln!(
            "{src:?} -> {dst:?}: Rust {mine:.1} ms/Bild, ffmpeg (C, inkl. Start) {ff:.1} ms/Bild"
        );
    }
}
