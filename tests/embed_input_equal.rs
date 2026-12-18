//! Belegt, dass die Eingabebilder der Embeddings (224x224 RGB) aus der neuen Kette bitgleich zur
//! ffmpeg-Referenz (Dev-Crate `oxiframe-ffmpeg-ref`) sind: gleiche Frame-Nummern, gleiche Zeiten
//! (bitgleich), gleiche Bytes. Clips, die die Kette ablehnt, zählen als Ablehnung (mit Grund), nie als
//! Gleichheit. Ohne `ffmpeg`/`ffprobe` überspringt sich der Test. Größere Clips unter
//! `/work/ahornblatt-target/clips` (oder `$OXIFRAME_BIG_CLIPS`) kommen dazu, falls vorhanden.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe::ingest::{Decode, Frame, for_each_frame, reject_code};
use oxiframe_ffmpeg_ref::ingest as reference;

const SIZE: u32 = 224;

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

type Images = (Vec<(u64, Vec<u8>)>, Vec<f64>);

fn new_chain(path: &Path, sph: f64) -> Result<Images, String> {
    let mut images = Vec::new();
    let sampling = oxiframe::ingest::Sampling {
        seconds_per_hash: sph,
        downsample: Some((SIZE, SIZE)),
    };
    let result = for_each_frame(
        path,
        sampling,
        Decode::default(),
        Some(&mut |f: Frame| {
            assert_eq!(f.image.dimensions(), (SIZE, SIZE));
            images.push((f.number, f.image.into_raw()));
        }),
    );
    match result {
        Ok(r) => Ok((images, r.times)),
        Err(e) => Err(reject_code(&e).unwrap_or_else(|| format!("{e:#}"))),
    }
}

fn ffmpeg_ref(path: &Path, sph: f64) -> Images {
    let rate = reference::frame_rate(path).unwrap();
    let mut images = Vec::new();
    let sampling = reference::Sampling {
        seconds_per_hash: sph,
        downsample: Some((SIZE, SIZE)),
    };
    let times = reference::for_each_frame(path, rate, sampling, |f| {
        images.push((f.number, f.image.into_raw()));
    })
    .unwrap();
    (images, times)
}

#[test]
fn embedding_inputs_equal_ffmpeg() {
    if !have("ffmpeg") || !have("ffprobe") {
        eprintln!("ffmpeg/ffprobe fehlen: Test übersprungen");
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut jobs: Vec<(PathBuf, f64)> = std::fs::read_dir(root.join("tests/golden/clips"))
        .unwrap()
        .map(|e| (e.unwrap().path(), 0.0))
        .collect();
    let big = std::env::var("OXIFRAME_BIG_CLIPS")
        .unwrap_or_else(|_| "/work/ahornblatt-target/clips".to_owned());
    if let Ok(dir) = std::fs::read_dir(&big) {
        jobs.extend(dir.map(|e| (e.unwrap().path(), 2.0)));
    }
    jobs.sort_by(|a, b| a.0.cmp(&b.0));
    let (mut equal, mut rejected, mut frames_total) = (0, Vec::new(), 0);
    for (path, sph) in &jobs {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let new = match new_chain(path, *sph) {
            Ok(r) => r,
            Err(code) => {
                assert!(code.starts_with("unsupported:"), "{name}: {code}");
                eprintln!("{name}: abgelehnt ({code})");
                rejected.push((name, code));
                continue;
            }
        };
        let old = ffmpeg_ref(path, *sph);
        assert_eq!(new.0.len(), old.0.len(), "{name}: Zahl der Frames");
        assert!(!new.0.is_empty(), "{name}: keine Frames");
        for (i, (a, b)) in new.0.iter().zip(&old.0).enumerate() {
            assert_eq!(a.0, b.0, "{name}: Frame-Nummer an Stelle {i}");
            assert!(a.1 == b.1, "{name}: Bild {} (Frame {}) weicht ab", i, a.0);
        }
        assert_eq!(new.1.len(), old.1.len(), "{name}: Zahl der Zeiten");
        for (i, (a, b)) in new.1.iter().zip(&old.1).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "{name}: Zeit {i}: {a} gegen {b}");
        }
        eprintln!("{name}: {} Frames bytegleich, Zeiten gleich", new.0.len());
        frames_total += new.0.len();
        equal += 1;
    }
    println!(
        "Embedding-Eingaben: {equal} Clips bitgleich ({frames_total} Frames), {} abgelehnt: {rejected:?}",
        rejected.len()
    );
    assert!(equal >= 15, "zu wenige verglichene Clips: {equal}");
}

/// Mit Modell (`OXIFRAME_SIGLIP_DIR`): Embeddings aus den Bildern der ffmpeg-Referenz gegen die der neuen Kette.
/// Bei bitgleichen Bildern sind die Vektoren bitgleich, der Kosinus ist der des Vektors gegen sich selbst (1 bis auf f32-Rundung).
#[test]
fn embeddings_old_and_new_chain_are_identical() {
    let Ok(model) = std::env::var("OXIFRAME_SIGLIP_DIR") else {
        eprintln!("OXIFRAME_SIGLIP_DIR fehlt: Test übersprungen");
        return;
    };
    if !have("ffmpeg") || !have("ffprobe") {
        eprintln!("ffmpeg/ffprobe fehlen: Test übersprungen");
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let clip = root.join("testdata/orig.mp4");
    if !clip.exists() {
        eprintln!("testdata/orig.mp4 fehlt: Test übersprungen");
        return;
    }
    let embedder = oxiframe::embed::Embedder::load(Path::new(&model)).unwrap();
    let to_images = |images: Vec<(u64, Vec<u8>)>| -> Vec<image::RgbImage> {
        images
            .into_iter()
            .map(|(_, raw)| image::RgbImage::from_raw(SIZE, SIZE, raw).unwrap())
            .collect()
    };
    let new = to_images(new_chain(&clip, 5.0).unwrap().0);
    let old = to_images(ffmpeg_ref(&clip, 5.0).0);
    assert_eq!(new.len(), old.len());
    assert!(!new.is_empty());
    let (a, b) = (embedder.embed(&new).unwrap(), embedder.embed(&old).unwrap());
    let mut min = f32::INFINITY;
    let mut self_min = f32::INFINITY;
    for (x, y) in a.iter().zip(&b) {
        min = min.min(oxiframe::embed::similarity(x, y));
        self_min = self_min.min(oxiframe::embed::similarity(x, x));
        // Gleiche Eingabebytes, gleiches Modell: die Vektoren müssen Bit für Bit gleich sein.
        assert!(x == y, "Vektoren weichen ab");
    }
    println!(
        "Kosinus alt gegen neu: {} Frames, Vektoren bitgleich, kleinster Kosinus {min} (Vektor gegen sich selbst: {self_min}, Rundung von f32)",
        a.len()
    );
    assert!((min - self_min).abs() < 1e-9, "Kosinus {min}");
}
