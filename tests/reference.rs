//! Vergleich gegen Metas Referenz-Hashes (`vpdq/sample-hashes`) und -Videos (`tmk/sample-videos`).
//!
//! Läuft nur, wenn `THREATEXCHANGE_DIR` auf einen Checkout von facebook/ThreatExchange zeigt
//! (mit `vpdq/sample-hashes` und `tmk/sample-videos`) (ffmpeg wird nicht gebraucht).

use std::path::PathBuf;

use oxiframe::hash::{PdqHash, hash_video};
use oxiframe::ingest::{Sampling, reject_code};

struct Reference {
    frame: u64,
    quality: u8,
    hash: PdqHash,
}

fn load(path: &std::path::Path) -> Vec<Reference> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut f = line.split(',');
            Reference {
                frame: f.next().unwrap().parse().unwrap(),
                quality: f.next().unwrap().parse().unwrap(),
                hash: PdqHash::try_from(f.next().unwrap().to_owned()).unwrap(),
            }
        })
        .collect()
}

#[test]
fn matches_meta_reference_hashes() {
    let Some(root) = std::env::var_os("THREATEXCHANGE_DIR").map(PathBuf::from) else {
        eprintln!("THREATEXCHANGE_DIR nicht gesetzt, übersprungen");
        return;
    };
    let only = std::env::var("REF_ONLY").ok();
    let mut rejected: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(root.join("tmk/sample-videos")).unwrap() {
        let video = entry.unwrap().path();
        if video.extension().is_none_or(|e| e != "mp4") {
            continue;
        }
        let name = video.file_stem().unwrap().to_string_lossy().into_owned();
        if only.as_ref().is_some_and(|o| !name.contains(o.as_str())) {
            continue;
        }
        for (suffix, downsample) in [("", None), ("-128x128", Some((128, 128)))] {
            let reference_file = root.join(format!("vpdq/sample-hashes/{name}{suffix}.txt"));
            if !reference_file.exists() {
                println!("{name}{suffix}: keine Referenz, übersprungen");
                continue;
            }
            let reference = load(&reference_file);
            let ours = match hash_video(
                &video,
                Sampling {
                    seconds_per_hash: 0.0,
                    downsample,
                },
            ) {
                Ok(frames) => frames,
                Err(e) => {
                    // Die reine Rust-Kette lehnt manche Videos ab (z. B. nicht unterstützte Codecs oder
                    // unzuverlässige Bildrate): melden, nicht als Fehler zählen. Alles andere bleibt ein Fehler.
                    let code = reject_code(&e).unwrap_or_else(|| panic!("{name}{suffix}: {e:#}"));
                    println!("{name}{suffix}: ABGELEHNT ({code})");
                    rejected.push(format!("{name}{suffix}: {code}"));
                    continue;
                }
            };
            let mut dist = Vec::new();
            let mut quality_off = 0;
            for (o, r) in ours.iter().zip(&reference) {
                assert_eq!(o.frame, r.frame);
                let d = o.hash.distance(&r.hash);
                dist.push(d);
                quality_off = quality_off.max(o.quality.abs_diff(r.quality));
            }
            let exact = dist.iter().filter(|&&d| d == 0).count();
            let max = dist.iter().copied().max().unwrap_or(0);
            println!(
                "{name}{suffix}: Frames {}/{}, identisch {exact}, max. Distanz {max}, max. Qualitätsabw. {quality_off}",
                ours.len(),
                reference.len()
            );
            // Erlaubte Abweichung in Bit. Sonst sind die Hashes bit-genau:
            // - `test-padded-dimensions`: die Referenz stimmt nur mit den SIMD-Pfaden von swscale
            //   überein, wir nutzen bewusst den C-Pfad (plattformunabhängig).
            // - skalierte Varianten: vereinzelte Frames weichen um 2 Bit ab.
            let allowed = match (name.as_str(), downsample) {
                ("test-padded-dimensions", _) => 4,
                (_, Some(_)) => 2,
                _ => 0,
            };
            assert!(max <= allowed, "{name}{suffix}: Distanz {max} > {allowed}");
        }
    }
    println!("abgelehnte Videos: {} {rejected:?}", rejected.len());
}
