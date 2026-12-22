//! Messprogramm der Stufe D (Kalibrierung X-CLIP B/32 gegen SigLIP je Frame und gegen B0) auf dem Kalibrierkorpus,
//! Teilmenge `emb = 1`. Eval-Lieferant für Segmente: die Auswertung (`oxiframe::eval`) bleibt unverändert, hier entstehen nur
//! Anfrage-Segmente und Index-Segmente samt Treffern.
//!
//! ```text
//! OXIFRAME_XCLIP_DIR=<xclip> OXIFRAME_SIGLIP_DIR=<siglip> RAYON_NUM_THREADS=4 \
//!   stufe_d compute <korpus> <blender-ordner> <vektorordner>      # STUFE_D_LH="4:2,8:4", STUFE_D_MODE=main|crop
//! stufe_d eval <korpus> <vektorordner> <pdq-filmindex.idx> <ausgabeordner>
//! stufe_d bench <korpus> <clip>                                   # CPU-Sekunden je SigLIP-Frame und je Segment
//! ```
//!
//! `compute` ist wiederholbar (fertige Videos werden übersprungen). Je Video entsteht `<id>.<modus>.bin` mit den Vektoren
//! (SigLIP je Frame im 1-s-Raster, B0 und X-CLIP je Segment) und `<id>.<modus>.txt` mit den Zeiten. Elephants Dream wird von
//! der Videokette abgelehnt; seine Clips (Positive, `samefilm`) und der Film fehlen daher überall.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use image::RgbImage;
use oxiframe::align::AlignConfig;
use oxiframe::embed::Embedder;
use oxiframe::eval::{
    AnalysisOptions, Corpus, EvalCtx, ManifestRow, PairRec, PairRow, QueryFrame, RocRow, SAMEFILM,
    Scale, ScoredHit, SourceData, TOTAL, TargetMeta, analyze, eval_align_categories,
    nearest_quality, parallel_map, recommend, sweep_frames, sweep_pairs,
};
use oxiframe::hash::hash_video;
use oxiframe::index::Index;
use oxiframe::ingest::{Decode, Frame, Sampling, for_each_frame};
use oxiframe_xclip::preprocess::{Normalise, center_crop, pil_resize_bilinear, short_side_size};
use oxiframe_xclip::quant::l2_normalise;
use oxiframe_xclip::segment::{pick_frames, segment_starts};
use oxiframe_xclip::{Parts, XClip};

const SIZE: usize = 224;
const FILMS: [(&str, &str); 3] = [
    ("big_buck_bunny", "big_buck_bunny.mp4"),
    ("sintel", "sintel.mkv"),
    ("tears_of_steel", "tears_of_steel.mov"),
];
/// Dieser Film wird von der Videokette abgelehnt (`unsupported:frame_rate_unreliable`).
const REJECTED_FILM: &str = "elephants_dream";
/// Von den Filmen bleiben nur die Frames, die dem 0,5-s-Raster am nächsten liegen (Speicher; fps aus `films.tsv`, die
/// tatsächlichen Zeiten kommen aus den PTS). Abweichung größer als diese Grenze (s) bricht das Video ab.
const GRID_SECONDS: f64 = 0.5;
const GRID_TOLERANCE: f64 = 0.06;
/// Untere Grenze der Scores im Eval (Raster 0,500 bis 0,995 statt 0,800 bis 0,995, damit X-CLIP-Schwellen sichtbar sind).
const FLOOR: f32 = 0.5;
const GRID: usize = 100;
fn thr_of(i: usize) -> f32 {
    (500 + 5 * i) as f32 / 1000.0
}
const MAX_FPR: f64 = 1e-3;
const SHARES: [f64; 5] = [0.05, 0.1, 0.2, 0.3, 0.5];

// ------------------------------------------------------------------------------------------------
// Messung

/// CPU-Sekunden des Prozesses (Nutzer plus System, alle Threads), nach `/proc/self/stat` (100 Ticks je Sekunde angenommen).
fn cpu_seconds() -> f64 {
    let Ok(s) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let Some(pos) = s.rfind(')') else {
        return 0.0;
    };
    let f: Vec<&str> = s[pos + 2..].split(' ').collect();
    let get = |i: usize| f.get(i).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
    (get(11) + get(12)) / 100.0
}

fn uptime() -> String {
    std::process::Command::new("uptime")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

// ------------------------------------------------------------------------------------------------
// Dekodieren

#[derive(Clone, Copy, PartialEq, Eq)]
enum Variant {
    Stretch,
    Crop,
}

struct Loaded {
    times: Vec<f64>,
    imgs: Vec<Vec<u8>>,
}

fn crop_frame(raw: &[u8], w: usize, h: usize) -> Result<Vec<u8>> {
    let (nw, nh) = short_side_size(w, h, SIZE);
    let resized = pil_resize_bilinear(raw, (w, h), (nw, nh))?;
    center_crop(&resized, (nw, nh), (SIZE, SIZE))
}

fn decode(path: &Path, v: Variant, grid_fps: Option<f64>) -> Result<Loaded> {
    let mut kept: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut err: Option<anyhow::Error> = None;
    let ing = for_each_frame(
        path,
        Sampling {
            seconds_per_hash: 0.0,
            downsample: match v {
                Variant::Stretch => Some((SIZE as u32, SIZE as u32)),
                Variant::Crop => None,
            },
        },
        if grid_fps.is_some() {
            Decode::fixed(4)
        } else {
            Decode::default()
        },
        Some(&mut |f: Frame| {
            let keep = grid_fps.is_none_or(|fps| {
                let step = GRID_SECONDS * fps;
                let k = (f.number as f64 / step).round();
                (f.number as f64 - k * step).abs() < 0.5
            });
            if err.is_some() || !keep {
                return;
            }
            let (w, h) = (f.image.width() as usize, f.image.height() as usize);
            let raw = f.image.into_raw();
            let out = match v {
                Variant::Stretch if (w, h) == (SIZE, SIZE) => Ok(raw),
                Variant::Stretch => Err(anyhow::anyhow!("Frame nicht {SIZE}x{SIZE}")),
                Variant::Crop => crop_frame(&raw, w, h),
            };
            match out {
                Ok(b) => kept.push((f.number, b)),
                Err(e) => err = Some(e),
            }
        }),
    )?;
    if let Some(e) = err {
        return Err(e);
    }
    let mut times = Vec::with_capacity(kept.len());
    let mut imgs = Vec::with_capacity(kept.len());
    for (n, b) in kept {
        times.push(
            *ing.times
                .get(n as usize)
                .context("Frame-Nummer ohne Zeit")?,
        );
        imgs.push(b);
    }
    ensure!(!times.is_empty(), "keine Frames");
    if grid_fps.is_some() {
        let worst = times
            .iter()
            .map(|t| (t - (t / GRID_SECONDS).round() * GRID_SECONDS).abs())
            .fold(0.0, f64::max);
        ensure!(
            worst <= GRID_TOLERANCE,
            "Zeitmodell weicht ab: Frame {worst:.3} s neben dem 0,5-s-Raster"
        );
    }
    Ok(Loaded { times, imgs })
}

// ------------------------------------------------------------------------------------------------
// Vektordateien

/// Ein berechneter Vektor: `F` SigLIP je Frame (1-s-Raster), `B` B0, `X` X-CLIP gestaucht, `C` X-CLIP Crop.
#[derive(Clone)]
struct Rec {
    kind: u8,
    l: f64,
    h: f64,
    start: f64,
    /// Zeiten der gewählten Frames (8 bei Segmenten, 1 bei `F`).
    times: Vec<f64>,
    vec: Vec<f32>,
}

fn encode(recs: &[Rec]) -> Vec<u8> {
    let mut b = Vec::new();
    for r in recs {
        b.push(r.kind);
        for x in [r.l, r.h, r.start] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.extend_from_slice(&(r.times.len() as u32).to_le_bytes());
        for t in &r.times {
            b.extend_from_slice(&t.to_le_bytes());
        }
        b.extend_from_slice(&(r.vec.len() as u32).to_le_bytes());
        for v in &r.vec {
            b.extend_from_slice(&v.to_le_bytes());
        }
    }
    b
}

fn decode_recs(b: &[u8]) -> Result<Vec<Rec>> {
    let p = std::cell::Cell::new(0usize);
    let take = |n: usize| -> Result<&[u8]> {
        let s = b.get(p.get()..p.get() + n).context("Datei abgeschnitten")?;
        p.set(p.get() + n);
        Ok(s)
    };
    let mut out = Vec::new();
    while p.get() < b.len() {
        let kind = take(1)?[0];
        let mut f64s = [0f64; 3];
        for x in &mut f64s {
            *x = f64::from_le_bytes(take(8)?.try_into()?);
        }
        let nt = u32::from_le_bytes(take(4)?.try_into()?) as usize;
        let times = (0..nt)
            .map(|_| Ok(f64::from_le_bytes(take(8)?.try_into()?)))
            .collect::<Result<Vec<_>>>()?;
        let nv = u32::from_le_bytes(take(4)?.try_into()?) as usize;
        let vec = (0..nv)
            .map(|_| Ok(f32::from_le_bytes(take(4)?.try_into()?)))
            .collect::<Result<Vec<_>>>()?;
        out.push(Rec {
            kind,
            l: f64s[0],
            h: f64s[1],
            start: f64s[2],
            times,
            vec,
        });
    }
    Ok(out)
}

// ------------------------------------------------------------------------------------------------
// Aufträge

#[derive(Clone)]
struct Job {
    id: String,
    path: PathBuf,
    /// Bilder je Sekunde bei Filmen (nur die Frames des 0,5-s-Rasters bleiben im Speicher).
    fps: Option<f64>,
}

fn clip_id(clip: &str) -> String {
    format!("clip_{}", clip.replace('/', "_"))
}

/// Zeilen der Teilmenge `emb = 1` ohne die Clips des abgelehnten Films. Ist `STUFE_D_SUBSET` gesetzt (Datei mit einem
/// Clipnamen je Zeile), bleiben nur diese Clips (Nachmessung); die Filme sind davon nicht betroffen.
fn rows_of(corpus: &Corpus) -> Vec<&ManifestRow> {
    let subset: Option<std::collections::HashSet<String>> =
        std::env::var("STUFE_D_SUBSET").ok().map(|p| {
            std::fs::read_to_string(&p)
                .unwrap_or_else(|e| panic!("STUFE_D_SUBSET {p}: {e}"))
                .lines()
                .map(|l| l.trim().to_owned())
                .filter(|l| !l.is_empty())
                .collect()
        });
    corpus
        .manifest
        .iter()
        .filter(|r| r.emb && r.film.as_deref() != Some(REJECTED_FILM))
        .filter(|r| subset.as_ref().is_none_or(|s| s.contains(&r.clip)))
        .collect()
}

fn jobs_of(corpus: &Corpus, blender: &Path) -> Result<Vec<Job>> {
    let mut v: Vec<Job> = FILMS
        .iter()
        .map(|(stem, file)| {
            let fps = corpus
                .films
                .iter()
                .find(|f| f.film == *stem)
                .map(|f| f.fps)
                .context("fps des Films fehlt in films.tsv")?;
            Ok(Job {
                id: format!("film_{stem}"),
                path: blender.join(file),
                fps: Some(fps),
            })
        })
        .collect::<Result<_>>()?;
    v.extend(rows_of(corpus).into_iter().map(|r| Job {
        id: clip_id(&r.clip),
        path: corpus.clip_path(&r.clip),
        fps: None,
    }));
    Ok(v)
}

fn parse_lh() -> Result<Vec<(f64, f64)>> {
    std::env::var("STUFE_D_LH")
        .unwrap_or_else(|_| "4:2,8:4".into())
        .split(',')
        .map(|p| {
            let (l, h) = p.split_once(':').context("STUFE_D_LH: L:H erwartet")?;
            Ok((l.parse()?, h.parse()?))
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------
// compute

struct Models {
    xclip: Option<(XClip, Normalise)>,
    siglip: Option<Embedder>,
}

/// Lädt nur, was der Teil braucht (`sig`: SigLIP, `xcl` und `crop`: X-CLIP), um Speicher zu sparen.
fn load_models(part: &str) -> Result<Models> {
    let need_x = part != "sig";
    let need_s = part == "sig" || part == "all";
    let xclip = if need_x {
        let dir =
            PathBuf::from(std::env::var("OXIFRAME_XCLIP_DIR").context("OXIFRAME_XCLIP_DIR fehlt")?);
        Some((
            XClip::load(&dir, Parts::VideoOnly)?,
            Normalise::from_json(&std::fs::read_to_string(
                dir.join("preprocessor_config.json"),
            )?)?,
        ))
    } else {
        None
    };
    let siglip = if need_s {
        let d = std::env::var("OXIFRAME_SIGLIP_DIR").context("OXIFRAME_SIGLIP_DIR fehlt")?;
        Some(Embedder::load(Path::new(&d))?)
    } else {
        None
    };
    Ok(Models { xclip, siglip })
}

fn image_of(ld: &Loaded, i: usize) -> Result<RgbImage> {
    RgbImage::from_raw(SIZE as u32, SIZE as u32, ld.imgs[i].clone()).context("Bildgröße")
}

/// Segmente `(L, H, Anfang, Frame-Indizes)` aller gewünschten Raster.
fn plan_segments(times: &[f64], lh: &[(f64, f64)]) -> Vec<(f64, f64, f64, Vec<usize>)> {
    let last = *times.last().unwrap_or(&0.0);
    let mut out = Vec::new();
    for &(l, h) in lh {
        for s in segment_starts(0.0, l, h, last) {
            let idx = pick_frames(times, s, l, 8);
            if idx.len() == 8 {
                out.push((l, h, s, idx));
            }
        }
    }
    out
}

fn xclip_recs(
    m: &Models,
    ld: &Loaded,
    kind: u8,
    lh: &[(f64, f64)],
    log: &mut String,
) -> Result<Vec<Rec>> {
    let (xclip, norm) = m.xclip.as_ref().context("X-CLIP nicht geladen")?;
    let segs = plan_segments(&ld.times, lh);
    let mut out = Vec::new();
    for &(l, h) in lh {
        let part: Vec<_> = segs
            .iter()
            .filter(|s| s.0 == l && s.1 == h)
            .cloned()
            .collect();
        let (t1, c1) = (Instant::now(), cpu_seconds());
        for chunk in part.chunks(4) {
            let batch: Vec<Vec<Vec<f32>>> = chunk
                .iter()
                .map(|(_, _, _, idx)| {
                    idx.iter()
                        .map(|&i| norm.to_chw(&ld.imgs[i], (SIZE, SIZE)))
                        .collect::<Result<_>>()
                })
                .collect::<Result<_>>()?;
            for ((l, h, s, idx), mut v) in chunk.iter().zip(xclip.embed_segments(&batch, SIZE)?) {
                l2_normalise(&mut v);
                out.push(Rec {
                    kind,
                    l: *l,
                    h: *h,
                    start: *s,
                    times: idx.iter().map(|&i| ld.times[i]).collect(),
                    vec: v,
                });
            }
        }
        writeln!(
            log,
            "xclip kind={} L={l} H={h} segs={} wall={:.2} cpu={:.2}",
            kind as char,
            part.len(),
            t1.elapsed().as_secs_f64(),
            cpu_seconds() - c1
        )?;
    }
    Ok(out)
}

/// Teil `sig`: SigLIP je Frame (1-s-Raster) und B0 je Segment. Zeiten (Wand, CPU) in `log`.
fn siglip_recs(m: &Models, ld: &Loaded, lh: &[(f64, f64)], log: &mut String) -> Result<Vec<Rec>> {
    let siglip = m.siglip.as_ref().context("SigLIP nicht geladen")?;
    let times = &ld.times;
    let last = *times.last().context("keine Frames")?;
    let mut ref_frames: Vec<(f64, usize)> = Vec::new();
    let mut k = 0.0;
    while k <= last {
        if let Some(&i) = pick_frames(times, k, 1.0, 1).first() {
            ref_frames.push((k, i));
        }
        k += 1.0;
    }
    let segs = plan_segments(times, lh);
    let mut need: Vec<usize> = ref_frames.iter().map(|r| r.1).collect();
    need.extend(segs.iter().flat_map(|s| s.3.iter().copied()));
    need.sort_unstable();
    need.dedup();
    let (t0, c0) = (Instant::now(), cpu_seconds());
    let mut emb: HashMap<usize, Vec<f32>> = HashMap::new();
    for chunk in need.chunks(16) {
        let images: Vec<RgbImage> = chunk
            .iter()
            .map(|&i| image_of(ld, i))
            .collect::<Result<_>>()?;
        for (&i, v) in chunk.iter().zip(siglip.embed(&images)?) {
            emb.insert(i, v);
        }
    }
    writeln!(
        log,
        "siglip frames={} wall={:.2} cpu={:.2}",
        need.len(),
        t0.elapsed().as_secs_f64(),
        cpu_seconds() - c0
    )?;
    let mut out = Vec::new();
    for &(k, i) in &ref_frames {
        out.push(Rec {
            kind: b'F',
            l: 1.0,
            h: 1.0,
            start: k,
            times: vec![times[i]],
            vec: emb[&i].clone(),
        });
    }
    for (l, h, s, idx) in &segs {
        let mut mean = vec![0f32; emb[&idx[0]].len()];
        for i in idx {
            for (a, x) in mean.iter_mut().zip(&emb[i]) {
                *a += x / 8.0;
            }
        }
        l2_normalise(&mut mean);
        out.push(Rec {
            kind: b'B',
            l: *l,
            h: *h,
            start: *s,
            times: idx.iter().map(|&i| times[i]).collect(),
            vec: mean,
        });
    }
    Ok(out)
}

/// Teile: `sig` (SigLIP je Frame und B0), `xcl` (X-CLIP gestaucht), `crop` (X-CLIP Crop). Mehrere Prozesse mit
/// demselben Teil teilen sich die Videos über Claim-Dateien `<id>.<teil>.claim`.
fn compute(args: &[String]) -> Result<()> {
    ensure!(args.len() == 3, "compute <korpus> <blender> <vektorordner>");
    let corpus = Corpus::load(Path::new(&args[0]))?;
    let out = PathBuf::from(&args[2]);
    std::fs::create_dir_all(&out)?;
    let lh = parse_lh()?;
    let part = std::env::var("STUFE_D_PART").context("STUFE_D_PART (sig|xcl|crop) fehlt")?;
    ensure!(
        ["sig", "xcl", "crop"].contains(&part.as_str()),
        "STUFE_D_PART: sig, xcl oder crop"
    );
    let variant = if part == "crop" {
        Variant::Crop
    } else {
        Variant::Stretch
    };
    let todo: Vec<Job> = jobs_of(&corpus, Path::new(&args[1]))?
        .into_iter()
        .filter(|j| {
            !out.join(format!("{}.{part}.bin", j.id)).exists()
                && !out.join(format!("{}.{part}.fail", j.id)).exists()
        })
        .collect();
    println!("Last: `{}`", uptime());
    println!(
        "Teil {part}, LH {lh:?}, {} Videos offen, RAYON_NUM_THREADS={}",
        todo.len(),
        std::env::var("RAYON_NUM_THREADS").unwrap_or_else(|_| "(Standard)".into())
    );
    let m = load_models(&part)?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<(Job, Result<Loaded>, f64)>(0);
    let claim_dir = out.clone();
    let part_c = part.clone();
    let producer = std::thread::spawn(move || {
        for j in todo {
            let claim = claim_dir.join(format!("{}.{part_c}.claim", j.id));
            if std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&claim)
                .is_err()
            {
                continue;
            }
            let t = Instant::now();
            let r = decode(&j.path, variant, j.fps);
            if tx.send((j, r, t.elapsed().as_secs_f64())).is_err() {
                break;
            }
        }
    });
    let (t_all, c_all) = (Instant::now(), cpu_seconds());
    let mut n = 0usize;
    for (job, ld, dec_s) in rx {
        n += 1;
        let base = |ext: &str| out.join(format!("{}.{part}.{ext}", job.id));
        let ld = match ld {
            Ok(l) => l,
            Err(e) => {
                eprintln!("{}: abgelehnt: {e:#}", job.id);
                std::fs::write(base("fail"), format!("{e:#}\n"))?;
                continue;
            }
        };
        let mut log = format!(
            "decode wall={dec_s:.2} frames={} last={:.3}\n",
            ld.times.len(),
            ld.times.last().copied().unwrap_or(0.0)
        );
        let t = Instant::now();
        let recs = match part.as_str() {
            "sig" => siglip_recs(&m, &ld, &lh, &mut log)?,
            "xcl" => xclip_recs(&m, &ld, b'X', &lh, &mut log)?,
            _ => xclip_recs(&m, &ld, b'C', &lh, &mut log)?,
        };
        let tmp = base("tmp");
        std::fs::write(&tmp, encode(&recs))?;
        std::fs::rename(&tmp, base("bin"))?;
        std::fs::write(base("txt"), &log)?;
        eprintln!(
            "[{n}] {} fertig in {:.1} s (Gesamt {:.0} s, CPU {:.0} s)",
            job.id,
            t.elapsed().as_secs_f64(),
            t_all.elapsed().as_secs_f64(),
            cpu_seconds() - c_all
        );
    }
    let _ = producer.join();
    println!(
        "Fertig: Wand {:.0} s, CPU {:.0} s dieses Laufs (inklusive Dekodieren). Last am Ende: `{}`",
        t_all.elapsed().as_secs_f64(),
        cpu_seconds() - c_all,
        uptime()
    );
    Ok(())
}

// ------------------------------------------------------------------------------------------------
// bench

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn bench(args: &[String]) -> Result<()> {
    ensure!(args.len() == 2, "bench <korpus> <clip>");
    let corpus = Corpus::load(Path::new(&args[0]))?;
    let m = load_models("all")?;
    let ld = decode(&corpus.clip_path(&args[1]), Variant::Stretch, None)?;
    let siglip = m.siglip.as_ref().context("SigLIP")?;
    let (xclip, norm) = m.xclip.as_ref().context("X-CLIP")?;
    println!("Last vorher: `{}`", uptime());
    println!(
        "RAYON_NUM_THREADS = {}",
        std::env::var("RAYON_NUM_THREADS").unwrap_or_else(|_| "(Standard)".into())
    );
    let imgs: Vec<RgbImage> = (0..16)
        .map(|i| image_of(&ld, i * 3))
        .collect::<Result<_>>()?;
    siglip.embed(&imgs)?;
    let (mut w, mut c) = (Vec::new(), Vec::new());
    for _ in 0..5 {
        let (t, c0) = (Instant::now(), cpu_seconds());
        siglip.embed(&imgs)?;
        w.push(t.elapsed().as_secs_f64() / 16.0);
        c.push((cpu_seconds() - c0) / 16.0);
    }
    println!(
        "SigLIP je Frame (16er Stapel, Median von 5): Wand {:.3} s, CPU {:.3} s",
        median(w),
        median(c)
    );
    let segs: Vec<Vec<Vec<f32>>> = (0..4)
        .map(|k| {
            (0..8)
                .map(|i| norm.to_chw(&ld.imgs[(k * 8 + i) * 2], (SIZE, SIZE)))
                .collect::<Result<_>>()
        })
        .collect::<Result<_>>()?;
    xclip.embed_segments(&segs, SIZE)?;
    let (mut w, mut c) = (Vec::new(), Vec::new());
    for _ in 0..5 {
        let (t, c0) = (Instant::now(), cpu_seconds());
        xclip.embed_segments(&segs, SIZE)?;
        w.push(t.elapsed().as_secs_f64() / 4.0);
        c.push((cpu_seconds() - c0) / 4.0);
    }
    println!(
        "X-CLIP je Segment (4er Stapel, Median von 5): Wand {:.3} s, CPU {:.3} s",
        median(w),
        median(c)
    );
    println!("Last nachher: `{}`", uptime());
    Ok(())
}

// ------------------------------------------------------------------------------------------------
// eval

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// Mindestens 5 von 8 Frames mit PDQ-Qualität >= Stufe (4.-kleinster Wert).
    Median,
    /// Alle Frames.
    Min,
}

#[derive(Clone)]
struct Series {
    name: String,
    kind: u8,
    l: f64,
    h: f64,
}

struct Data {
    /// Film -> Vektoren (aller Modi).
    films: BTreeMap<String, Vec<Rec>>,
    /// Clip -> Vektoren.
    clips: HashMap<String, Vec<Rec>>,
    /// Film -> (Sekunden, PDQ-Qualität).
    film_q: HashMap<String, Vec<(f64, u8)>>,
    clip_q: HashMap<String, Vec<(f64, u8)>>,
}

fn load_recs(dir: &Path, id: &str) -> Result<Vec<Rec>> {
    let mut all = Vec::new();
    for mode in ["sig", "xcl", "crop"] {
        let p = dir.join(format!("{id}.{mode}.bin"));
        if p.exists() {
            all.extend(decode_recs(&std::fs::read(&p)?).with_context(|| p.display().to_string())?);
        }
    }
    Ok(all)
}

fn seg_quality(v: &[(f64, u8)], r: &Rec, rule: Rule) -> u8 {
    let mut q: Vec<u8> = r
        .times
        .iter()
        .map(|&t| nearest_quality(v, t, 0.11).unwrap_or(0))
        .collect();
    q.sort_unstable();
    match rule {
        Rule::Median => q[(q.len() - 1) / 2],
        Rule::Min => q[0],
    }
}

fn load_data(
    corpus: &Corpus,
    dir: &Path,
    pdq_films: &Path,
    out: &Path,
    jobs: usize,
) -> Result<Data> {
    let mut films = BTreeMap::new();
    for (stem, _) in FILMS {
        films.insert(stem.to_owned(), load_recs(dir, &format!("film_{stem}"))?);
    }
    let rows = rows_of(corpus);
    let mut clips = HashMap::new();
    for r in &rows {
        let recs = load_recs(dir, &clip_id(&r.clip))?;
        if !recs.is_empty() {
            clips.insert(r.clip.clone(), recs);
        }
    }
    // PDQ-Qualität: Filme aus dem Index mit jedem Frame, Clips mit 0,5-s-Abstand (Hash-Cache unter `out/pdq`).
    let index = Index::load(pdq_films)?;
    let meta = TargetMeta::from_pdq(&index)?;
    let mut film_q: HashMap<String, Vec<(f64, u8)>> = HashMap::new();
    for id in 0..index.len() {
        film_q
            .entry(meta.films[meta.film_of[id] as usize].clone())
            .or_default()
            .push((meta.time[id], meta.quality[id]));
    }
    for v in film_q.values_mut() {
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    std::fs::create_dir_all(out.join("pdq"))?;
    let todo: Vec<&ManifestRow> = rows
        .iter()
        .copied()
        .filter(|r| clips.contains_key(&r.clip))
        .collect();
    let hashed = parallel_map(&todo, jobs, |_, r| -> Result<Vec<(f64, u8)>> {
        let cache = out.join("pdq").join(format!("{}.json", clip_id(&r.clip)));
        if let Ok(b) = std::fs::read(&cache)
            && let Ok(v) = serde_json::from_slice::<Vec<(f64, u8)>>(&b)
        {
            return Ok(v);
        }
        let h = hash_video(
            &corpus.clip_path(&r.clip),
            Sampling {
                seconds_per_hash: 0.5,
                downsample: None,
            },
        )?;
        let mut v: Vec<(f64, u8)> = h.iter().map(|x| (x.seconds, x.quality)).collect();
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        std::fs::write(&cache, serde_json::to_vec(&v)?)?;
        Ok(v)
    });
    let mut clip_q = HashMap::new();
    for (r, h) in todo.iter().zip(hashed) {
        clip_q.insert(
            r.clip.clone(),
            h.with_context(|| format!("PDQ {}", r.clip))?,
        );
    }
    Ok(Data {
        films,
        clips,
        film_q,
        clip_q,
    })
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Aufbau der Auswertung einer Reihe: Index aus den Film-Vektoren, Anfragen aus den Clip-Vektoren.
fn build_source(
    data: &Data,
    corpus: &Corpus,
    s: &Series,
    q50: bool,
    rule: Rule,
    jobs: usize,
) -> Result<SourceData> {
    let pick = |recs: &Vec<Rec>| -> Vec<Rec> {
        recs.iter()
            .filter(|r| r.kind == s.kind && r.l == s.l && r.h == s.h)
            .cloned()
            .collect()
    };
    let (mut film_names, mut film_of, mut time, mut quality) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut vecs: Vec<&[f32]> = Vec::new();
    let sel: Vec<(String, Vec<Rec>)> = data
        .films
        .iter()
        .map(|(f, r)| (f.clone(), pick(r)))
        .collect();
    for (fi, (f, recs)) in sel.iter().enumerate() {
        film_names.push(f.clone());
        let q = data.film_q.get(f).context("Qualität des Films fehlt")?;
        for r in recs {
            film_of.push(fi as u16);
            time.push(if s.kind == b'F' { r.times[0] } else { r.start });
            quality.push(if q50 { seg_quality(q, r, rule) } else { 0 });
            vecs.push(&r.vec);
        }
    }
    ensure!(!vecs.is_empty(), "keine Index-Vektoren für {}", s.name);
    let meta = TargetMeta::from_parts(film_names, film_of, time, quality);
    let levels: Vec<u8> = if q50 { vec![0, 50] } else { vec![0] };
    let min_q = if q50 { 50 } else { 0 };
    let window = if s.kind == b'F' { 0.5 } else { s.l / 2.0 };
    let ctx =
        EvalCtx::new(&meta, &corpus.holdouts, &levels, min_q, FLOOR).with_genuine_window(window);
    // Clips, die die Videokette ablehnt (kein Vektor), zählen nicht; zu kurze Clips (kein Segment) bleiben als Fehlschläge.
    let rows: Vec<&ManifestRow> = rows_of(corpus)
        .into_iter()
        .filter(|r| data.clips.contains_key(&r.clip))
        .collect();
    let results = parallel_map(&rows, jobs, |_, row| {
        let recs: Vec<&Rec> = data
            .clips
            .get(&row.clip)
            .map(|v| {
                v.iter()
                    .filter(|r| r.kind == s.kind && r.l == s.l && r.h == s.h)
                    .collect()
            })
            .unwrap_or_default();
        let q = data.clip_q.get(&row.clip);
        let frames: Vec<QueryFrame> = recs
            .iter()
            .map(|r| QueryFrame {
                time: if s.kind == b'F' { r.times[0] } else { r.start },
                quality: if q50 {
                    q.map_or(0, |q| seg_quality(q, r, rule))
                } else {
                    0
                },
                hits: vecs
                    .iter()
                    .enumerate()
                    .filter_map(|(id, v)| {
                        let sc = dot(&r.vec, v);
                        (sc >= FLOOR).then_some(ScoredHit {
                            id: id as u32,
                            score: sc,
                        })
                    })
                    .collect(),
            })
            .collect();
        ctx.evaluate_clip(row, frames)
    });
    let (mut frames, mut pairs, mut notes) = (Vec::new(), Vec::new(), Vec::new());
    let mut without = 0usize;
    for (row, r) in rows.iter().zip(results) {
        let has = data.clips.get(&row.clip).is_some_and(|v| {
            v.iter()
                .any(|r| r.kind == s.kind && r.l == s.l && r.h == s.h)
        });
        if !has {
            without += 1;
        }
        let (f, p) = r.with_context(|| row.clip.clone())?;
        frames.extend(f);
        pairs.extend(p);
    }
    notes.push(format!(
        "{without} von {} Clips ohne Anfrage-Einheit (zu kurz oder abgelehnt)",
        rows.len()
    ));
    let rep: Vec<f32> = [50, 60, 66, 70, 74, 78, 80, 84, 88, 90, 92, 94, 96, 98]
        .into_iter()
        .map(thr_of)
        .collect();
    Ok(SourceData {
        name: format!(
            "{}{}",
            s.name,
            if q50 {
                if rule == Rule::Median {
                    "_q50"
                } else {
                    "_q50min"
                }
            } else {
                "_q0"
            }
        ),
        scale: Scale::Cosine,
        thrs: (0..GRID).map(thr_of).collect(),
        levels,
        report_thrs: rep,
        default_thr: 0.90,
        frames,
        pairs,
        notes,
    })
}

fn fmt(x: Option<f64>) -> String {
    x.map_or("-".into(), |v| format!("{v:.3}"))
}

fn row_at<'a>(rows: &'a [RocRow], cat: &str, thr: f32) -> Option<&'a RocRow> {
    rows.iter()
        .find(|r| r.category == cat && (r.thr - thr).abs() < 1e-6)
}

fn pair_at(rows: &[PairRow], cat: &str, thr: f32, share: f64) -> Option<PairRow> {
    rows.iter()
        .find(|r| {
            r.category == cat && (r.thr - thr).abs() < 1e-6 && (r.min_share - share).abs() < 1e-9
        })
        .cloned()
}

fn categories(rows: &[RocRow]) -> Vec<String> {
    let mut v: Vec<String> = rows.iter().map(|r| r.category.clone()).collect();
    v.sort();
    v.dedup();
    let order = [
        "copy", "eq", "pal", "crop10", "scale50", "crop20", "crf35", "hflip", "logo", "combo_b",
    ];
    let mut out: Vec<String> = order
        .iter()
        .filter(|c| v.iter().any(|x| x == *c))
        .map(|c| (*c).to_owned())
        .collect();
    out.extend(
        v.into_iter()
            .filter(|c| !order.contains(&c.as_str()) && c != TOTAL && c != SAMEFILM),
    );
    out
}

/// Betriebspunkt: (Schwelle, erreichter Recall, samefilm-Rate, FPR cross Clip-Ebene).
type OpPoint = (f32, f64, Option<f64>, Option<f64>);

/// Kennzahlen einer Reihe für `summary.md` und die Bedingungsprüfung.
struct Summary {
    name: String,
    thr_a: Option<f32>,
    thr_f1: Option<f32>,
    text: String,
    /// TPR je Kategorie bei Ziel A.
    tpr_a: BTreeMap<String, f64>,
    /// Clip-Recall bei Ziel A und min_share 0,1.
    clip_recall_a: Option<f64>,
    /// Clip-Recall je Kategorie bei Ziel A und min_share 0,1.
    clip_cat_a: BTreeMap<String, f64>,
    clip_cat_cov_a: BTreeMap<String, f64>,
    samefilm_a: Option<f64>,
    /// Strengste Schwelle mit Clip-Recall (nur Clips mit Einheit) >= 0,96 bei min_share 0,1: (Schwelle, samefilm-Rate, FPR cross Clip-Ebene).
    op96: Option<(f32, Option<f64>, Option<f64>)>,
    /// Betriebspunkte (Ziel, Schwelle, erreichter Recall, samefilm-Rate, FPR cross Clip-Ebene) bei Clip-Recall (nur Clips mit Einheit), min_share 0,1.
    op_targets: Vec<(f64, Option<OpPoint>)>,
    fpr_cross_a: Option<f64>,
    wilson_a: Option<f64>,
    lofo_a: f32,
    lofo_f1: f32,
}

fn summarize(
    src: &SourceData,
    min_q: u8,
    clip_film: &HashMap<String, String>,
    h: f64,
) -> Result<Summary> {
    let roc = sweep_frames(&src.frames, &src.thrs, min_q);
    let rec = recommend(&roc, MAX_FPR);
    let thr_a = rec.fpr_point.as_ref().map(|r| r.thr);
    let thr_f1 = rec.f1_point.as_ref().map(|r| r.thr);
    let pr = sweep_pairs(&src.pairs, &src.thrs, &SHARES, min_q);
    // Nur Clips mit mindestens einer Anfrage-Einheit der Stufe (Positive ohne Einheit entfallen; Negative bleiben).
    let pairs_cov: Vec<PairRec> = src
        .pairs
        .iter()
        .filter(|r| !(r.label && r.quality == min_q && r.q_best.is_empty()))
        .cloned()
        .collect();
    let pr_cov = sweep_pairs(&pairs_cov, &src.thrs, &SHARES, min_q);
    let mut text = String::new();
    let cats = categories(&roc);
    let total_row = |thr: Option<f32>| thr.and_then(|t| row_at(&roc, TOTAL, t));
    writeln!(text, "#### {}\n", src.name)?;
    for n in &src.notes {
        writeln!(text, "- {n}")?;
    }
    for w in &rec.warnings {
        writeln!(text, "- Warnung: {w}")?;
    }
    writeln!(text)?;
    writeln!(
        text,
        "| Punkt | Schwelle | TPR (Frame/Segment) | FPR cross [Wilson 95 %] | FPR same | n Einheiten (Positive) |\n|---|---|---|---|---|---|"
    )?;
    for (label, thr) in [("Ziel A (FPR cross <= 1e-3)", thr_a), ("max F1", thr_f1)] {
        match total_row(thr) {
            Some(r) => {
                let w = oxiframe::eval::wilson(r.fp_cross, r.n, 1.96);
                writeln!(
                    text,
                    "| {label} | {:.3} | {} | {:.2e} [{:.1e}, {:.1e}] | {} | {} ({}) |",
                    r.thr,
                    fmt(r.tpr()),
                    r.fpr_cross().unwrap_or(f64::NAN),
                    w.0,
                    w.1,
                    fmt(r.fpr_same()),
                    r.n,
                    r.n_pos
                )?;
            }
            None => writeln!(text, "| {label} | nicht erreicht | | | | |")?,
        }
    }
    writeln!(text)?;
    // Je Kategorie bei Ziel A und max F1 (Frame/Segment) und Clip-Ebene bei Ziel A.
    writeln!(
        text,
        "| Kategorie | TPR Ziel A | TPR max F1 | Clip-Recall Ziel A (min_share 0,1) | Clip-Recall Ziel A (0,3) |\n|---|---|---|---|---|"
    )?;
    let mut tpr_a = BTreeMap::new();
    let mut clip_cat_a = BTreeMap::new();
    let mut clip_cat_cov_a = BTreeMap::new();
    for c in std::iter::once(TOTAL.to_owned()).chain(cats.iter().cloned()) {
        let a = thr_a
            .and_then(|t| row_at(&roc, &c, t))
            .and_then(|r| r.tpr());
        let f = thr_f1
            .and_then(|t| row_at(&roc, &c, t))
            .and_then(|r| r.tpr());
        let cl = |share: f64| {
            thr_a
                .and_then(|t| pair_at(&pr, &c, t, share))
                .and_then(|p| p.c.recall())
        };
        if let Some(a) = a {
            tpr_a.insert(c.clone(), a);
        }
        if let Some(v) = cl(0.1) {
            clip_cat_a.insert(c.clone(), v);
        }
        if let Some(v) = thr_a
            .and_then(|t| pair_at(&pr_cov, &c, t, 0.1))
            .and_then(|p| p.c.recall())
        {
            clip_cat_cov_a.insert(c.clone(), v);
        }
        writeln!(
            text,
            "| {c} | {} | {} | {} | {} |",
            fmt(a),
            fmt(f),
            fmt(cl(0.1)),
            fmt(cl(0.3))
        )?;
    }
    writeln!(text)?;
    // Clip-Ebene bei Ziel A: samefilm, FPR cross.
    let mut samefilm_a = None;
    let mut clip_recall_a = None;
    if let Some(t) = thr_a {
        writeln!(
            text,
            "| min_share | Clip-Recall (alle Positiven) | Clip-Recall (nur Clips mit Einheit) | FPR cross Clip [Wilson] | samefilm-Treffer (Paare) |\n|---|---|---|---|---|"
        )?;
        for share in SHARES {
            let tot = pair_at(&pr, TOTAL, t, share);
            let cov = pair_at(&pr_cov, TOTAL, t, share);
            let sf = pair_at(&pr, SAMEFILM, t, share);
            let w = tot
                .as_ref()
                .map(|p| oxiframe::eval::wilson(p.c.fp, p.c.fp + p.c.tn, 1.96));
            let sfr = sf
                .as_ref()
                .map(|p| p.c.fp as f64 / (p.c.fp + p.c.tn).max(1) as f64);
            writeln!(
                text,
                "| {share} | {} | {} | {} [{}] | {} ({}) |",
                fmt(tot.as_ref().and_then(|p| p.c.recall())),
                fmt(cov.as_ref().and_then(|p| p.c.recall())),
                fmt(tot.as_ref().and_then(|p| p.c.fpr())),
                w.map_or("-".into(), |w| format!("{:.1e}, {:.1e}", w.0, w.1)),
                fmt(sfr),
                sf.as_ref().map_or(0, |p| p.c.fp + p.c.tn)
            )?;
            if share == 0.1 {
                samefilm_a = sfr;
                clip_recall_a = tot.as_ref().and_then(|p| p.c.recall());
            }
        }
        writeln!(text)?;
    }
    // Strengste Schwelle mit Clip-Recall >= 0,96 bei min_share 0,1.
    let mut op96 = None;
    for &t in src.thrs.iter().rev() {
        if let Some(p) = pair_at(&pr_cov, TOTAL, t, 0.1)
            && p.c.recall().is_some_and(|r| r >= 0.96)
        {
            let sf = pair_at(&pr_cov, SAMEFILM, t, 0.1)
                .map(|p| p.c.fp as f64 / (p.c.fp + p.c.tn).max(1) as f64);
            op96 = Some((t, sf, p.c.fpr()));
            break;
        }
    }
    {
        let t = src.default_thr;
        let tot = pair_at(&pr, TOTAL, t, 0.1);
        let cov = pair_at(&pr_cov, TOTAL, t, 0.1);
        let sf =
            pair_at(&pr, SAMEFILM, t, 0.1).map(|p| p.c.fp as f64 / (p.c.fp + p.c.tn).max(1) as f64);
        writeln!(
            text,
            "Bei der festen Schwelle {t:.3} (heutiger SigLIP-Standard), min_share 0,1: Clip-Recall alle {}, nur Clips mit Einheit {}, FPR cross Clip-Ebene {}, samefilm-Treffer {}.\n",
            fmt(tot.as_ref().and_then(|p| p.c.recall())),
            fmt(cov.as_ref().and_then(|p| p.c.recall())),
            fmt(tot.as_ref().and_then(|p| p.c.fpr())),
            fmt(sf)
        )?;
    }
    let mut op_targets = Vec::new();
    for target in [0.90, 0.93, 0.95, 0.96] {
        let mut found = None;
        for &t in src.thrs.iter().rev() {
            if let Some(p) = pair_at(&pr_cov, TOTAL, t, 0.1)
                && let Some(r) = p.c.recall()
                && r >= target
            {
                let sf = pair_at(&pr_cov, SAMEFILM, t, 0.1)
                    .map(|p| p.c.fp as f64 / (p.c.fp + p.c.tn).max(1) as f64);
                found = Some((t, r, sf, p.c.fpr()));
                break;
            }
        }
        op_targets.push((target, found));
    }
    writeln!(
        text,
        "| Clip-Recall-Ziel (nur Clips mit Einheit, min_share 0,1) | Schwelle | erreichter Recall | samefilm-Treffer | FPR cross Clip-Ebene |\n|---|---|---|---|---|"
    )?;
    for (target, found) in &op_targets {
        match found {
            Some((t, r, sf, fpr)) => writeln!(
                text,
                "| >= {target} | {t:.3} | {r:.3} | {} | {} |",
                fmt(*sf),
                fmt(*fpr)
            )?,
            None => writeln!(text, "| >= {target} | nicht erreicht | | | |")?,
        }
    }
    writeln!(text)?;
    match op96 {
        Some((t, sf, fpr)) => writeln!(
            text,
            "Strengste Schwelle mit Clip-Recall >= 0,96 bei min_share 0,1: {t:.3}; samefilm-Treffer {}, FPR cross (Clip-Ebene) {}.\n",
            fmt(sf),
            fmt(fpr)
        )?,
        None => writeln!(
            text,
            "Kein Schwellenwert erreicht Clip-Recall (nur Clips mit Einheit) >= 0,96 bei min_share 0,1.\n"
        )?,
    }
    // Leave-one-film-out (Frame/Segment-Ebene).
    let mut films: Vec<&String> = clip_film.values().collect();
    films.sort();
    films.dedup();
    let (mut lofo_a, mut lofo_f1) = (0f32, 0f32);
    writeln!(
        text,
        "LOFO (Empfehlung ohne alle Clips eines Films, Schwelle Ziel A / max F1):"
    )?;
    for f in films {
        let sub: Vec<_> = src
            .frames
            .iter()
            .filter(|o| clip_film.get(&o.clip) != Some(f))
            .cloned()
            .collect();
        let r2 = recommend(&sweep_frames(&sub, &src.thrs, min_q), MAX_FPR);
        let (a2, f2) = (r2.fpr_point.map(|r| r.thr), r2.f1_point.map(|r| r.thr));
        let da = match (thr_a, a2) {
            (Some(a), Some(b)) => (a - b).abs(),
            _ => f32::INFINITY,
        };
        let df = match (thr_f1, f2) {
            (Some(a), Some(b)) => (a - b).abs(),
            _ => f32::INFINITY,
        };
        lofo_a = lofo_a.max(da);
        lofo_f1 = lofo_f1.max(df);
        writeln!(
            text,
            "- ohne {f}: Ziel A {} (Verschiebung {da:.3}), max F1 {} (Verschiebung {df:.3})",
            a2.map_or("-".into(), |x| format!("{x:.3}")),
            f2.map_or("-".into(), |x| format!("{x:.3}"))
        )?;
    }
    writeln!(
        text,
        "- größte Verschiebung: Ziel A {lofo_a:.3}, max F1 {lofo_f1:.3} (Bedingung <= 0,01)\n"
    )?;
    // Alignment mit auf das Raster angepassten Konfigurationen.
    let recs_q: Vec<&PairRec> = src.pairs.iter().filter(|r| r.quality == min_q).collect();
    if recs_q.iter().any(|r| !r.pairs.is_empty()) {
        let hh = h.max(1.0);
        let cfgs = [
            ("Standard (3, 5, 3)", AlignConfig::default()),
            (
                "Toleranz H, Lücke max(5, 2H), min 1",
                AlignConfig {
                    offset_tolerance: hh,
                    max_gap: (2.0 * hh).max(5.0),
                    min_matches: 1,
                },
            ),
            (
                "Toleranz H, Lücke max(5, 2H), min 2",
                AlignConfig {
                    offset_tolerance: hh,
                    max_gap: (2.0 * hh).max(5.0),
                    min_matches: 2,
                },
            ),
        ];
        writeln!(
            text,
            "| Alignment bei Schwelle | Konfiguration | Recall | Start med (s) | Start p95 (s) | Segmente je Treffer | falsche Segmente auf Negativen (Negative mit Segment) | falsche Segmente samefilm |\n|---|---|---|---|---|---|---|---|"
        )?;
        for (lab, thr) in [("Ziel A", thr_a), ("max F1", thr_f1)] {
            let Some(thr) = thr else { continue };
            for (cl, cfg) in &cfgs {
                let rows = eval_align_categories(recs_q.iter().copied(), thr, *cfg)?;
                let tot = rows.iter().find(|r| r.category == TOTAL);
                let sf = rows.iter().find(|r| r.category == SAMEFILM);
                if let Some(t) = tot {
                    writeln!(
                        text,
                        "| {lab} {thr:.3} | {cl} | {} | {} | {} | {:.2} | {} ({}/{}) | {} |",
                        fmt(t.recall()),
                        fmt(t.start_median),
                        fmt(t.start_p95),
                        t.segments_per_pos,
                        t.false_segments,
                        t.false_recs,
                        t.n_neg,
                        sf.map_or("-".into(), |s| format!(
                            "{} ({}/{})",
                            s.false_segments, s.false_recs, s.n_neg
                        )),
                    )?;
                }
            }
        }
        writeln!(text)?;
    }
    let tr = total_row(thr_a);
    Ok(Summary {
        name: src.name.clone(),
        thr_a,
        thr_f1,
        text,
        tpr_a,
        clip_recall_a,
        clip_cat_a,
        clip_cat_cov_a,
        samefilm_a,
        op96,
        op_targets,
        fpr_cross_a: tr.and_then(|r| r.fpr_cross()),
        wilson_a: tr.map(|r| oxiframe::eval::wilson(r.fp_cross, r.n, 1.96).1),
        lofo_a,
        lofo_f1,
    })
}

/// Kategorienweiser Vergleich (TPR bei Ziel A der jeweiligen Reihe; Clip-Recall bei Ziel A und min_share 0,1).
fn compare(summaries: &[Summary], lh: &[(f64, f64)]) -> String {
    let mut out = String::new();
    let cats: Vec<String> = [
        TOTAL, "copy", "eq", "pal", "crop10", "scale50", "crop20", "crf35", "hflip", "logo",
        "combo_b",
    ]
    .iter()
    .map(|c| (*c).to_owned())
    .collect();
    let find = |n: &str| summaries.iter().find(|s| s.name == n);
    for suffix in ["_q0", "_q50", "_q50min"] {
        for &(l, h) in lh {
            let names = [
                format!("siglip_frame{suffix}"),
                format!("b0_{l}_{h}{suffix}"),
                format!("xclip_{l}_{h}{suffix}"),
            ];
            let rows: Vec<Option<&Summary>> = names.iter().map(|n| find(n)).collect();
            if rows.iter().any(Option::is_none) {
                continue;
            }
            let mut rows: Vec<&Summary> = rows.into_iter().flatten().collect();
            // Optional: X-CLIP mit Center-Crop (Nachmessung) als vierte Reihe.
            rows.extend(find(&format!("xclipcrop_{l}_{h}{suffix}")));
            for (title, pick) in [
                ("TPR (Frame bzw. Segment) bei Ziel A", 0),
                ("Clip-Recall bei Ziel A und min_share 0,1", 1),
                (
                    "Clip-Recall (nur Clips mit Einheit) bei Ziel A und min_share 0,1",
                    2,
                ),
            ] {
                let get = |s: &Summary, c: &str| {
                    if pick == 0 {
                        s.tpr_a.get(c).copied()
                    } else if pick == 1 {
                        s.clip_cat_a.get(c).copied()
                    } else {
                        s.clip_cat_cov_a.get(c).copied()
                    }
                };
                let _ = writeln!(out, "#### {title}, L = {l}, H = {h}, Stufe {suffix}\n");
                let _ = write!(out, "| Reihe | Ziel A |");
                for c in &cats {
                    let _ = write!(out, " {c} |");
                }
                let _ = writeln!(out, "\n|---|---|{}", "---|".repeat(cats.len()));
                for s in &rows {
                    let _ = write!(
                        out,
                        "| {} | {} |",
                        s.name,
                        s.thr_a.map_or("-".into(), |x| format!("{x:.3}"))
                    );
                    for c in &cats {
                        let _ = write!(out, " {} |", fmt(get(s, c)));
                    }
                    let _ = writeln!(out);
                }
                let mut diffs = vec![("xclip minus siglip_frame", 2, 0), ("xclip minus b0", 2, 1)];
                if rows.len() > 3 {
                    diffs.extend([
                        ("xclipcrop minus siglip_frame", 3, 0),
                        ("xclipcrop minus b0", 3, 1),
                        ("xclipcrop minus xclip", 3, 2),
                    ]);
                }
                for (label, top, base) in diffs {
                    let _ = write!(out, "| {label} | |");
                    for c in &cats {
                        let d = match (get(rows[top], c), get(rows[base], c)) {
                            (Some(a), Some(b)) => format!("{:+.3}", a - b),
                            _ => "-".into(),
                        };
                        let _ = write!(out, " {d} |");
                    }
                    let _ = writeln!(out);
                }
                let _ = writeln!(out);
            }
            let _ = writeln!(
                out,
                "#### Betriebspunkte bei Clip-Recall-Ziel (nur Clips mit Einheit, min_share 0,1), L = {l}, H = {h}, Stufe {suffix}\n\n| Reihe | Ziel | Schwelle | Recall | samefilm-Treffer | FPR cross Clip |\n|---|---|---|---|---|---|"
            );
            for s in &rows {
                for (target, found) in &s.op_targets {
                    let _ = match found {
                        Some((t, r, sf, fpr)) => writeln!(
                            out,
                            "| {} | {target} | {t:.3} | {r:.3} | {} | {} |",
                            s.name,
                            fmt(*sf),
                            fmt(*fpr)
                        ),
                        None => writeln!(out, "| {} | {target} | nicht erreicht | | | |", s.name),
                    };
                }
            }
            let _ = writeln!(out);
        }
    }
    out
}

fn eval(args: &[String]) -> Result<()> {
    ensure!(
        args.len() == 4,
        "eval <korpus> <vektorordner> <pdq-filmindex> <ausgabe>"
    );
    let corpus = Corpus::load(Path::new(&args[0]))?;
    let out = PathBuf::from(&args[3]);
    std::fs::create_dir_all(&out)?;
    let jobs = 4;
    let data = load_data(
        &corpus,
        Path::new(&args[1]),
        Path::new(&args[2]),
        &out,
        jobs,
    )?;
    let clip_film: HashMap<String, String> = rows_of(&corpus)
        .iter()
        .filter_map(|r| r.film.clone().map(|f| (r.clip.clone(), f)))
        .collect();
    let lh = parse_lh()?;
    let mut series = vec![Series {
        name: "siglip_frame".into(),
        kind: b'F',
        l: 1.0,
        h: 1.0,
    }];
    for &(l, h) in &lh {
        for (n, k) in [("b0", b'B'), ("xclip", b'X'), ("xclipcrop", b'C')] {
            let present = data
                .films
                .values()
                .all(|v| v.iter().any(|r| r.kind == k && r.l == l && r.h == h));
            if present {
                series.push(Series {
                    name: format!("{n}_{l}_{h}"),
                    kind: k,
                    l,
                    h,
                });
            }
        }
    }
    let opts = |min_q: u8| AnalysisOptions {
        max_fpr: MAX_FPR,
        min_quality: min_q,
        shares: SHARES.to_vec(),
        align_grid: false,
        jobs,
        clip_film: clip_film.clone(),
    };
    let mut summaries = Vec::new();
    let mut md = String::from("# Stufe D: Ergebnisse je Reihe\n\n");
    for s in &series {
        for (q50, rule) in [
            (false, Rule::Median),
            (true, Rule::Median),
            (true, Rule::Min),
        ] {
            if s.kind == b'F' && rule == Rule::Min {
                continue;
            }
            let t = Instant::now();
            let src = build_source(&data, &corpus, s, q50, rule, jobs)?;
            let min_q = if q50 { 50 } else { 0 };
            let section = analyze(&src, &opts(min_q), &out.join("analyse"))?;
            std::fs::write(
                out.join(format!("analyse/section_{}.md", src.name)),
                section,
            )?;
            let sm = summarize(&src, min_q, &clip_film, s.h)?;
            eprintln!("{}: {:.1} s", src.name, t.elapsed().as_secs_f64());
            md.push_str(&sm.text);
            summaries.push(sm);
        }
    }
    std::fs::write(out.join("summary.md"), &md)?;
    // Kurztabelle.
    let mut k = String::from(
        "| Reihe | Ziel A | max F1 | TPR Ziel A | FPR cross A | Wilson oben | Clip-Recall A (0,1) | samefilm A (0,1) | op96 (Schwelle, samefilm, FPR Clip) | LOFO A | LOFO F1 |\n|---|---|---|---|---|---|---|---|---|---|---|\n",
    );
    for s in &summaries {
        writeln!(
            k,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.3} | {:.3} |",
            s.name,
            s.thr_a.map_or("-".into(), |x| format!("{x:.3}")),
            s.thr_f1.map_or("-".into(), |x| format!("{x:.3}")),
            fmt(s.tpr_a.get(TOTAL).copied()),
            s.fpr_cross_a.map_or("-".into(), |x| format!("{x:.2e}")),
            s.wilson_a.map_or("-".into(), |x| format!("{x:.1e}")),
            fmt(s.clip_recall_a),
            fmt(s.samefilm_a),
            s.op96.map_or("-".into(), |(t, sf, f)| format!(
                "{t:.3}, {}, {}",
                fmt(sf),
                fmt(f)
            )),
            s.lofo_a,
            s.lofo_f1
        )?;
    }
    std::fs::write(out.join("kurz.md"), &k)?;
    let cmp = compare(&summaries, &lh);
    std::fs::write(out.join("vergleich.md"), &cmp)?;
    println!("{cmp}");
    println!("{k}");
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((cmd, rest)) = args.split_first() else {
        bail!("Aufruf: stufe_d <compute|eval|bench> ...");
    };
    match cmd.as_str() {
        "compute" => compute(rest),
        "eval" => eval(rest),
        "bench" => bench(rest),
        _ => bail!("unbekannter Befehl {cmd}"),
    }
}
