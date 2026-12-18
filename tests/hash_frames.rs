//! `hash_frames` (Kern-API, auch im WASM-Modul) muss dieselben Hashes und Qualitäten liefern wie
//! die CLI (`oxiframe::hash::hash_image`), und zwar bitgleich, auch als JSON-Text.

use image::RgbImage;
use oxiframe::hash::{FrameHash, PdqHash, hash_image};
use oxiframe_core::{api, base64};
use pdqhash::image::DynamicImage;

/// Referenz: `pdqhash` direkt, so rechnete die CLI (`hash_image`) vor der Umstellung auf den Port.
fn reference(img: RgbImage) -> (PdqHash, u8) {
    let (hash, quality) = pdqhash::generate_pdq_full_size(&DynamicImage::ImageRgb8(img));
    (PdqHash(hash), (quality * 100.0) as u8)
}

/// SplitMix64.
fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Bild aus Verlauf, Blöcken und Rauschen; `kind` wechselt die Art (Zufall, glatt, Blöcke).
fn image(seed: u64, w: u32, h: u32) -> RgbImage {
    let mut s = seed;
    let kind = next(&mut s) % 3;
    let (fx, fy) = (1 + next(&mut s) % 9, 1 + next(&mut s) % 9);
    let mut raw = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            for c in 0..3u64 {
                let v = match kind {
                    0 => next(&mut s) as u8,
                    1 => ((x as u64 * fx + y as u64 * fy * (c + 1)) % 256) as u8,
                    _ => ((((x / 16) as u64 * fx) ^ ((y / 16) as u64 * fy)) * 29 + c * 70) as u8,
                };
                raw.push(v);
            }
        }
    }
    RgbImage::from_raw(w, h, raw).unwrap()
}

#[test]
fn hash_frames_json_is_byte_equal_to_cli_output() {
    let sizes = [
        (5, 5),
        (17, 91),
        (128, 128),
        (200, 113),
        (320, 180),
        (512, 512),
        (640, 360),
    ];
    let mut expected = Vec::new();
    let mut images = Vec::new();
    for n in 0..60u64 {
        let (w, h) = sizes[n as usize % sizes.len()];
        let img = image(n, w, h);
        let raw = img.as_raw().clone();
        let (hash, quality) = reference(img);
        expected.push(FrameHash {
            frame: n,
            seconds: n as f64 * 0.5,
            quality,
            hash,
            run: 1,
        });
        images.push(format!(
            r#"{{"width":{w},"height":{h},"pixels":"{}","seconds":{}}}"#,
            base64::encode(&raw),
            n as f64 * 0.5
        ));
    }
    let request = format!(r#"{{"op":"hash_frames","images":[{}]}}"#, images.join(","));
    let answer = api::run(request.as_bytes()).unwrap();
    // CLI: `serde_json::to_string(&Vec<FrameHash>)`; das Modul packt es in {"frames": …}.
    let cli = serde_json::to_string(&expected).unwrap();
    assert_eq!(answer, format!(r#"{{"frames":{cli}}}"#));
}

/// Vergleicht Hashes und Qualität von `hash_frames` für alle Frames mit der CLI-Funktion.
fn check_frames(frames: Vec<(u32, u32, Vec<u8>)>) -> usize {
    let mut mismatches = 0;
    // Päckchen, die unter dem Größenlimit je Aufruf bleiben.
    let per_call = (8 << 20) / frames.first().map_or(1, |f| f.2.len()).max(1);
    for chunk in frames.chunks(per_call.clamp(1, 20)) {
        let images: Vec<String> = chunk
            .iter()
            .map(|(w, h, raw)| {
                format!(
                    r#"{{"width":{w},"height":{h},"pixels":"{}"}}"#,
                    base64::encode(raw)
                )
            })
            .collect();
        let request = format!(r#"{{"op":"hash_frames","images":[{}]}}"#, images.join(","));
        let answer: serde_json::Value =
            serde_json::from_str(&api::run(request.as_bytes()).unwrap()).unwrap();
        for (got, (w, h, raw)) in answer["frames"].as_array().unwrap().iter().zip(chunk) {
            let (hash, quality) = reference(RgbImage::from_raw(*w, *h, raw.clone()).unwrap());
            if got["hash"] != hash.to_hex() || got["quality"] != quality {
                mismatches += 1;
            }
        }
    }
    mismatches
}

/// Manueller Gleichheitslauf (nur mit gesetzten Variablen, sonst übersprungen):
/// `HASH_FRAMES_RAW=<Datei mit RGB24-Frames hintereinander> HASH_FRAMES_SIZE=<B>x<H>` prüft echte
/// Frames (z. B. `ffmpeg -i video -vf scale=…,format=rgb24 -f rawvideo datei`);
/// `HASH_FRAMES_RANDOM=<n>` prüft n Zufallsbilder verschiedener Größen und Arten.
#[test]
fn manual_equality_run() {
    if let (Some(raw), Ok(size)) = (
        std::env::var_os("HASH_FRAMES_RAW"),
        std::env::var("HASH_FRAMES_SIZE"),
    ) {
        let (w, h) = size.split_once('x').unwrap();
        let (w, h): (u32, u32) = (w.parse().unwrap(), h.parse().unwrap());
        let data = std::fs::read(raw).unwrap();
        let frames: Vec<_> = data
            .chunks_exact((w * h * 3) as usize)
            .map(|c| (w, h, c.to_vec()))
            .collect();
        let bad = check_frames(frames.clone());
        eprintln!(
            "echte Frames {size}: {} geprüft, {bad} Abweichungen",
            frames.len()
        );
        assert_eq!(bad, 0);
    }
    if let Some(n) = std::env::var("HASH_FRAMES_RANDOM")
        .ok()
        .and_then(|n| n.parse::<u64>().ok())
    {
        let mut state = 99;
        let frames: Vec<_> = (0..n)
            .map(|i| {
                let (w, h) = (
                    5 + next(&mut state) as u32 % 700,
                    5 + next(&mut state) as u32 % 400,
                );
                let img = image(1000 + i, w, h);
                (w, h, img.into_raw())
            })
            .collect();
        let bad = check_frames(frames);
        eprintln!("Zufallsbilder: {n} geprüft, {bad} Abweichungen");
        assert_eq!(bad, 0);
    }
}

/// Zeit je Frame (nativ): `pdqhash` (CLI) gegen den Port im Kern (`oxiframe_core::pdq`), jeweils
/// gleiche Ergebnisse. Nur mit `HASH_FRAMES_BENCH=<Wiederholungen>`, sonst übersprungen
/// (`cargo test --release --test hash_frames bench -- --nocapture`).
#[test]
fn bench_native_time_per_frame() {
    let Some(reps) = std::env::var("HASH_FRAMES_BENCH")
        .ok()
        .and_then(|n| n.parse::<u32>().ok())
    else {
        return;
    };
    for (w, h) in [(640u32, 360u32), (1280, 720), (1920, 1080)] {
        let img = image(7, w, h);
        let raw = img.as_raw().clone();
        let time = |f: &dyn Fn() -> (PdqHash, u8)| {
            let started = std::time::Instant::now();
            let mut last = f();
            for _ in 1..reps {
                last = f();
            }
            (
                started.elapsed().as_secs_f64() * 1e3 / f64::from(reps),
                last,
            )
        };
        let (t_ref, r_ref) = time(&|| reference(img.clone()));
        let (t_fast, r_fast) = time(&|| {
            let (h, q) = oxiframe_core::pdq::hash_rgb24(w, h, &raw).unwrap();
            (PdqHash(h.0), q)
        });
        assert_eq!((r_ref.0.0, r_ref.1), (r_fast.0.0, r_fast.1));
        eprintln!("{w}x{h}: pdqhash {t_ref:.2} ms, Port {t_fast:.2} ms je Frame");
    }
}

/// Die CLI-Funktion `hash_image` (Port im Kern) liefert Hash und Qualität wie `pdqhash`, auf
/// synthetischen Bildern aller drei Arten und vieler Größen, auch als Hex-Text und JSON.
#[test]
fn cli_hash_image_equals_pdqhash_on_random_images() {
    let mut state = 4242;
    let mut bad = 0;
    let count = 300u64;
    for i in 0..count {
        let (w, h) = if i < 20 {
            [(5, 5), (5, 40), (40, 5), (64, 64), (65, 63), (1280, 720)][i as usize % 6]
        } else {
            (
                5 + next(&mut state) as u32 % 400,
                5 + next(&mut state) as u32 % 300,
            )
        };
        let img = image(7000 + i, w, h);
        let (hash, quality) = hash_image(&img).unwrap();
        let (ref_hash, ref_quality) = reference(img);
        if hash != ref_hash || quality != ref_quality {
            bad += 1;
        }
        assert_eq!(hash.to_hex(), ref_hash.to_hex());
    }
    assert_eq!(bad, 0, "Abweichungen bei {count} Zufallsbildern");
}

/// Echte Frames: Die Videokette (`for_each_frame`, ohne ffmpeg) liefert RGB24-Frames (jeden 10. bei 25 Bildern/s)
/// aus den eingecheckten Golden-Clips und den Testvideos in `testdata/`; jeder wird mit `hash_image` und mit
/// `pdqhash` gehasht. Fehlende Testvideos werden übersprungen, die Golden-Clips sind immer da.
#[test]
fn cli_hash_image_equals_pdqhash_on_real_frames() {
    use oxiframe::ingest::{Decode, Sampling, for_each_frame};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let paths = [
        root.join("tests/golden/clips/h264_b3.mp4"),
        root.join("tests/golden/clips/h264_odd.mp4"),
        root.join("testdata/orig.mp4"),
        root.join("testdata/crop.mp4"),
        root.join("testdata/clip.mp4"),
    ];
    let mut checked = 0;
    for path in paths {
        if !path.exists() {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let sampling = Sampling {
            seconds_per_hash: 0.4,
            downsample: None,
        };
        let mut on_frame = |f: oxiframe::ingest::Frame| {
            let got = hash_image(&f.image).unwrap();
            assert_eq!(got, reference(f.image), "{name}");
            checked += 1;
        };
        for_each_frame(&path, sampling, Decode::fixed(1), Some(&mut on_frame)).unwrap();
    }
    assert!(checked > 0, "keine echten Frames geprüft");
    eprintln!("echte Frames geprüft: {checked}");
}
