//! Messprogramm der Stufe B: Selbstkonsistenz (einzeln und im Stapel, int8, Kopien gegen fremdes Video),
//! Vergleich zweier Läufe (1 gegen n Threads) und Tempo/Speicher gegen SigLIP.
//!
//! ```text
//! OXIFRAME_XCLIP_DIR=models/xclip-b32 lab selfcheck <testdata> [--dump datei]
//! lab compare <a.bin> <b.bin>
//! OXIFRAME_XCLIP_DIR=... [OXIFRAME_SIGLIP_DIR=...] lab bench <testdata>
//! ```
//! Die Threadzahl von candle steuert `RAYON_NUM_THREADS`.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Result, bail};
use image::RgbImage;
use oxiframe::ingest::{Decode, Frame, Sampling, for_each_frame};
use oxiframe_xclip::preprocess::Normalise;
use oxiframe_xclip::quant::{cosine, dequantise_i8, l2_normalise, quantise_i8};
use oxiframe_xclip::segment::pick_frames;
use oxiframe_xclip::{Parts, XClip};

const LEN: f64 = 4.0;

struct Decoded {
    times: Vec<f64>,
    images: Vec<RgbImage>,
}

fn decode(path: &Path) -> Result<Decoded> {
    let mut images = Vec::new();
    let ing = for_each_frame(
        path,
        Sampling {
            seconds_per_hash: 0.0,
            downsample: Some((224, 224)),
        },
        Decode::default(),
        Some(&mut |f: Frame| images.push(f.image)),
    )?;
    Ok(Decoded {
        times: ing.times,
        images,
    })
}

/// 8 gleichmäßig verteilte Frames des Segments `[start, start + LEN)`, gestaucht auf 224×224 und normiert.
fn segment_at(d: &Decoded, norm: &Normalise, start: f64) -> Result<Vec<Vec<f32>>> {
    let idx = pick_frames(&d.times, start, LEN, 8);
    if idx.len() != 8 {
        bail!("Segment bei {start} s nicht vorhanden");
    }
    idx.iter()
        .map(|&i| norm.to_chw(d.images[i].as_raw(), (224, 224)))
        .collect()
}

fn segment_starts(d: &Decoded) -> Vec<f64> {
    let last = d.times.last().copied().unwrap_or(0.0);
    (0..)
        .map(|i| f64::from(i) * LEN)
        .take_while(|s| s + LEN <= last + 0.05)
        .collect()
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn proc_kb(key: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with(key))
                .and_then(|l| l.split_whitespace().nth(1).and_then(|v| v.parse().ok()))
        })
        .unwrap_or(0)
}

fn model_dir() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var("OXIFRAME_XCLIP_DIR")?))
}

fn selfcheck(testdata: &Path, dump: Option<&Path>) -> Result<()> {
    let dir = model_dir()?;
    let model = XClip::load(&dir, Parts::VideoOnly)?;
    let norm = Normalise::from_json(&std::fs::read_to_string(
        dir.join("preprocessor_config.json"),
    )?)?;
    let names = ["orig.mp4", "flip.mp4", "reenc.mkv", "crop.mp4", "other.mp4"];
    let mut vecs: Vec<Vec<Vec<f32>>> = Vec::new(); // je Video: je Segment ein Vektor (normiert)
    let mut dumped: Vec<f32> = Vec::new();
    for name in names {
        let d = decode(&testdata.join(name))?;
        let starts = segment_starts(&d);
        let segs: Vec<_> = starts
            .iter()
            .map(|&s| segment_at(&d, &norm, s))
            .collect::<Result<_>>()?;
        // Einzeln und im Stapel.
        let batch = model.embed_segments(&segs, 224)?;
        let mut worst = 1.0f64;
        let mut worst_abs = 0f32;
        let mut single_vecs = Vec::new();
        for (seg, b) in segs.iter().zip(&batch) {
            let one = model
                .embed_segments(std::slice::from_ref(seg), 224)?
                .remove(0);
            worst = worst.min(cosine(&one, b));
            worst_abs = worst_abs.max(
                one.iter()
                    .zip(b)
                    .map(|(x, y)| (x - y).abs())
                    .fold(0f32, f32::max),
            );
            single_vecs.push(one);
        }
        println!(
            "{name}: {} Segmente, einzeln gegen Stapel: min Kosinus {:.9}, max |Abw.| {:.2e}",
            segs.len(),
            worst,
            worst_abs
        );
        let mut normed = single_vecs.clone();
        for v in &mut normed {
            dumped.extend_from_slice(v);
            l2_normalise(v);
        }
        // int8 gegen f32.
        let mut q_worst = 1.0f64;
        for v in &normed {
            let (q, s) = quantise_i8(v);
            q_worst = q_worst.min(cosine(v, &dequantise_i8(&q, s)));
        }
        println!("{name}: int8 gegen f32 (je Segment): min Kosinus {q_worst:.6}");
        vecs.push(normed);
    }
    if let Some(p) = dump {
        let bytes: Vec<u8> = dumped.iter().flat_map(|x| x.to_le_bytes()).collect();
        std::fs::write(p, bytes)?;
    }
    // Kosinus Original gegen Kopien, Segment für Segment, und gegen `other`.
    println!("\nKosinus Original gegen ... je Segment (gleicher Index), dazu alle Paare:");
    let orig = &vecs[0];
    for (k, name) in names.iter().enumerate().skip(1) {
        let same: Vec<f64> = orig
            .iter()
            .zip(&vecs[k])
            .map(|(a, b)| cosine(a, b))
            .collect();
        let all: Vec<f64> = orig
            .iter()
            .flat_map(|a| vecs[k].iter().map(move |b| cosine(a, b)))
            .collect();
        let fmt = |v: &[f64]| {
            v.iter()
                .map(|x| format!("{x:.3}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        println!(
            "{name:10} gleicher Index: [{}] min {:.3}; alle Paare max {:.3}",
            fmt(&same),
            same.iter().cloned().fold(f64::MAX, f64::min),
            all.iter().cloned().fold(f64::MIN, f64::max)
        );
    }
    // Wie oben, aber mit int8-Vektoren (Skala je Vektor), gemessen als Kosinus der dequantisierten Vektoren.
    let q = |v: &Vec<f32>| {
        let (q, s) = quantise_i8(v);
        dequantise_i8(&q, s)
    };
    let mut max_dev = 0f64;
    for other in vecs.iter().skip(1) {
        for (a, b) in orig.iter().zip(other) {
            max_dev = max_dev.max((cosine(a, b) - cosine(&q(a), &q(b))).abs());
        }
    }
    println!(
        "int8: größte Abweichung der Ähnlichkeit gegenüber f32 über alle Paare: {max_dev:.2e}"
    );
    let others = vecs.last().unwrap();
    let copy_min = (1..names.len() - 1)
        .flat_map(|k| orig.iter().zip(&vecs[k]).map(|(a, b)| cosine(a, b)))
        .fold(f64::MAX, f64::min);
    let other_max = orig
        .iter()
        .flat_map(|a| others.iter().map(move |b| cosine(a, b)))
        .fold(f64::MIN, f64::max);
    println!(
        "kleinste Ähnlichkeit einer Kopie (gleicher Index) {copy_min:.3} gegen größte Ähnlichkeit zu other {other_max:.3}"
    );

    // Versatz: clip.mp4 ist ab 5 s aus orig geschnitten (Segment 0 von clip = orig bei 5 s).
    let clip = decode(&testdata.join("clip.mp4"))?;
    let c0 = {
        let mut v = model
            .embed_segments(&[segment_at(&clip, &norm, 0.0)?], 224)?
            .remove(0);
        l2_normalise(&mut v);
        v
    };
    let od = decode(&testdata.join("orig.mp4"))?;
    println!("\nPhase: clip.mp4 Segment 0 gegen orig.mp4 mit Anfang 5 s + Versatz");
    for delta in [0.0, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0] {
        let mut v = model
            .embed_segments(&[segment_at(&od, &norm, 5.0 + delta)?], 224)?
            .remove(0);
        l2_normalise(&mut v);
        println!("  Versatz {delta:>4} s: Kosinus {:.3}", cosine(&c0, &v));
    }
    println!(
        "\nSpeicher: VmRSS {} MB, VmHWM {} MB",
        proc_kb("VmRSS") / 1024,
        proc_kb("VmHWM") / 1024
    );
    Ok(())
}

fn compare(a: &Path, b: &Path) -> Result<()> {
    let read = |p: &Path| -> Result<Vec<f32>> {
        Ok(std::fs::read(p)?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect())
    };
    let (x, y) = (read(a)?, read(b)?);
    if x.len() != y.len() || x.len() % 512 != 0 {
        bail!("Längen verschieden");
    }
    let mut worst = 1.0f64;
    let mut worst_abs = 0f32;
    for (u, v) in x.chunks(512).zip(y.chunks(512)) {
        worst = worst.min(cosine(u, v));
        worst_abs = worst_abs.max(
            u.iter()
                .zip(v)
                .map(|(p, q)| (p - q).abs())
                .fold(0f32, f32::max),
        );
    }
    println!(
        "{} Vektoren: min Kosinus {worst:.9} (1 - Kosinus {:.2e}), max |Abw.| {worst_abs:.2e}, bitgleich: {}",
        x.len() / 512,
        1.0 - worst,
        x == y
    );
    Ok(())
}

fn bench(testdata: &Path) -> Result<()> {
    let dir = model_dir()?;
    let rayon = std::env::var("RAYON_NUM_THREADS").unwrap_or_else(|_| "(Standard)".into());
    println!("RAYON_NUM_THREADS = {rayon}");
    let before = proc_kb("VmRSS") / 1024;
    let t0 = Instant::now();
    let model = XClip::load(&dir, Parts::VideoOnly)?;
    println!(
        "Laden (nur Videozweig): {:.2} s, VmRSS {} MB -> {} MB, VmHWM {} MB",
        t0.elapsed().as_secs_f64(),
        before,
        proc_kb("VmRSS") / 1024,
        proc_kb("VmHWM") / 1024
    );
    let norm = Normalise::from_json(&std::fs::read_to_string(
        dir.join("preprocessor_config.json"),
    )?)?;
    let t0 = Instant::now();
    let d = decode(&testdata.join("orig.mp4"))?;
    println!(
        "Dekodieren orig.mp4 (20 s, alle {} Frames, 224×224): {:.2} s",
        d.images.len(),
        t0.elapsed().as_secs_f64()
    );
    let segs: Vec<_> = segment_starts(&d)
        .iter()
        .map(|&s| segment_at(&d, &norm, s))
        .collect::<Result<_>>()?;
    let runs = 5;
    model.embed_segments(&segs[..1], 224)?; // Aufwärmen
    for n in [1usize, 5] {
        let times: Vec<f64> = (0..runs)
            .map(|_| {
                let t = Instant::now();
                model
                    .embed_segments(&segs[..n], 224)
                    .map(|_| t.elapsed().as_secs_f64())
            })
            .collect::<Result<_>>()?;
        let m = median(times.clone());
        println!(
            "X-CLIP B/32 Stapel {n}: Median {m:.3} s (Läufe {}), je Segment {:.3} s",
            times
                .iter()
                .map(|t| format!("{t:.3}"))
                .collect::<Vec<_>>()
                .join(" "),
            m / n as f64
        );
    }
    println!(
        "nach Messung: VmRSS {} MB, VmHWM {} MB",
        proc_kb("VmRSS") / 1024,
        proc_kb("VmHWM") / 1024
    );
    if let Ok(siglip) = std::env::var("OXIFRAME_SIGLIP_DIR") {
        let emb = oxiframe::embed::Embedder::load(Path::new(&siglip))?;
        let frames: Vec<RgbImage> = d.images.iter().take(16).cloned().collect();
        emb.embed(&frames[..2])?; // Aufwärmen
        let times: Vec<f64> = (0..runs)
            .map(|_| {
                let t = Instant::now();
                emb.embed(&frames).map(|_| t.elapsed().as_secs_f64())
            })
            .collect::<Result<_>>()?;
        let m = median(times.clone());
        println!(
            "SigLIP B/16 Stapel 16: Median {m:.3} s (Läufe {}), je Frame {:.3} s",
            times
                .iter()
                .map(|t| format!("{t:.3}"))
                .collect::<Vec<_>>()
                .join(" "),
            m / 16.0
        );
        println!(
            "SigLIP geladen: VmRSS {} MB, VmHWM {} MB",
            proc_kb("VmRSS") / 1024,
            proc_kb("VmHWM") / 1024
        );
    } else {
        println!("OXIFRAME_SIGLIP_DIR nicht gesetzt: SigLIP nicht gemessen");
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("selfcheck") if args.len() >= 2 => {
            let dump = args
                .iter()
                .position(|a| a == "--dump")
                .and_then(|i| args.get(i + 1))
                .map(PathBuf::from);
            selfcheck(Path::new(&args[1]), dump.as_deref())
        }
        Some("compare") if args.len() == 3 => compare(Path::new(&args[1]), Path::new(&args[2])),
        Some("bench") if args.len() == 2 => bench(Path::new(&args[1])),
        _ => bail!(
            "Aufruf: lab selfcheck <testdata> [--dump datei] | lab compare <a> <b> | lab bench <testdata>"
        ),
    }
}
