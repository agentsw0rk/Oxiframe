//! Diagnose (Kalibrierung, Abschnitt 9 in docs/kalibrierung.md): Wie weit liegen Clip-Frames vom zeitgleichen
//! Film-Frame, vom nächsten Frame eines 0,2-s-Rasters und vom besten Frame im Fenster ±0,6 s?
//! Belegt, dass das 0,2-s-Raster des Filmindex die PDQ-Zahlen verfälscht hat.
//!
//! Aufruf: `cargo run --release --example phase_check -- CORPUS FILMINDEX.idx CLIP...`
//! `CORPUS` enthält `manifest.tsv` und `pdq/<clip>.json` (siehe `scripts/make-corpus.sh`); `FILMINDEX.idx` ist ein
//! Index mit jedem Frame (`--seconds-per-hash 0`). Die Rasterschritte unten gelten für die vier Blender-Filme
//! (Bildraten 24/30/23,39 fps); für andere Filme anpassen.
use anyhow::{Context, Result, bail};
use oxiframe::hash::FrameHash;
use oxiframe::index::Index;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Deserialize)]
struct Clip {
    frames: Vec<FrameHash>,
}

fn quantile(v: &mut [u32], p: f64) -> u32 {
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p) as usize]
}

fn report(name: &str, v: &mut [u32]) {
    let n = v.len();
    let le10 = v.iter().filter(|d| **d <= 10).count();
    let le31 = v.iter().filter(|d| **d <= 31).count();
    println!(
        "{name:28} n={n} med={} p90={} <=10: {:.3} <=31: {:.3}",
        quantile(v, 0.5),
        quantile(v, 0.9),
        le10 as f64 / n as f64,
        le31 as f64 / n as f64
    );
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        bail!("Aufruf: phase_check CORPUS FILMINDEX.idx CLIP...");
    }
    let corpus = &args[1];
    let index = Index::load(Path::new(&args[2]))?;
    let mut films: HashMap<String, Vec<FrameHash>> = HashMap::new();
    for id in 0..index.len() as u32 {
        let video = index.video_of(id).context("Frame ohne Video")?;
        let name = Path::new(video)
            .file_stem()
            .context("Videoname")?
            .to_string_lossy()
            .into_owned();
        films.entry(name).or_default().push(index.frame(id));
    }
    let manifest = std::fs::read_to_string(format!("{corpus}/manifest.tsv"))?;
    let rows: HashMap<&str, Vec<&str>> = manifest
        .lines()
        .skip(1)
        .map(|l| {
            let cols: Vec<&str> = l.split('\t').collect();
            (cols[0], cols)
        })
        .collect();
    // Jeder N-te Frame entspricht einem 0,2-s-Raster (N = trunc(0,2 · fps)).
    let stride: HashMap<&str, u64> = [
        ("big_buck_bunny", 6),
        ("elephants_dream", (0.2f64 * 23.393) as u64),
        ("sintel", 4),
        ("tears_of_steel", 4),
    ]
    .into_iter()
    .collect();
    let (mut exact, mut raster, mut best, mut offsets) = (vec![], vec![], vec![], vec![]);
    for clip in &args[3..] {
        let row = rows
            .get(clip.as_str())
            .with_context(|| format!("{clip} fehlt im Manifest"))?;
        let (film, start): (&str, f64) = (row[2], row[3].parse()?);
        let data: Clip =
            serde_json::from_slice(&std::fs::read(format!("{corpus}/pdq/{clip}.json"))?)?;
        let frames = films
            .get(film)
            .with_context(|| format!("Film {film} fehlt im Index"))?;
        let n = *stride
            .get(film)
            .with_context(|| format!("kein Rasterschritt für {film}"))?;
        let (mut ce, mut cr, mut cb) = (vec![], vec![], vec![]);
        for q in data.frames.iter().filter(|q| q.quality >= 50) {
            let t = start + q.seconds;
            let nearest = |pred: &dyn Fn(&FrameHash) -> bool| {
                frames
                    .iter()
                    .filter(|x| pred(x))
                    .min_by(|x, y| (x.seconds - t).abs().total_cmp(&(y.seconds - t).abs()))
            };
            let (Some(ex), Some(rs)) = (nearest(&|_| true), nearest(&|x| x.frame % n == 0)) else {
                continue;
            };
            ce.push(q.hash.distance(&ex.hash));
            cr.push(q.hash.distance(&rs.hash));
            let Some((d, off)) = frames
                .iter()
                .filter(|x| (x.seconds - t).abs() <= 0.6)
                .map(|x| (q.hash.distance(&x.hash), x.seconds - t))
                .min_by_key(|p| p.0)
            else {
                continue;
            };
            cb.push(d);
            offsets.push(off);
        }
        if cb.is_empty() {
            continue;
        }
        println!(
            "{clip}: exakt med {} | raster med {} | best-in-±0,6 s med {}",
            quantile(&mut ce.clone(), 0.5),
            quantile(&mut cr.clone(), 0.5),
            quantile(&mut cb.clone(), 0.5)
        );
        exact.extend(ce);
        raster.extend(cr);
        best.extend(cb);
    }
    if exact.is_empty() {
        bail!("keine verwertbaren Frames");
    }
    report("exakte Zeit", &mut exact);
    report("naechster 0,2s-Rasterframe", &mut raster);
    report("Minimum in ±0,6 s", &mut best);
    let mut o: Vec<i64> = offsets
        .iter()
        .map(|x| (x * 1000.0).round() as i64)
        .collect();
    o.sort_unstable();
    println!(
        "Offset des Minimums [ms]: p10 {} med {} p90 {}",
        o[o.len() / 10],
        o[o.len() / 2],
        o[o.len() * 9 / 10]
    );
    Ok(())
}
