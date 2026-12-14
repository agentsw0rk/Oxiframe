//! Diagnose (Kalibrierung, Abschnitt 11 in docs/kalibrierung.md): Distanz Clip-Frame -> bester Indexframe im Fenster
//! ±0,6 s um `Start + t`, für beliebig abgetastete Filmindizes (z. B. 1 s) und Anfragen (z. B. 1 s oder 0,2 s).
//!
//! Aufruf: `cargo run --release --example phase_window -- CORPUS FILMINDEX.idx CLIP...`
//! `CORPUS` enthält `manifest.tsv` und `pdq/<clip>.json`; Frames mit Qualität < 50 werden übersprungen. Ausgabe:
//! Median, p90 und Anteile <= 10 / <= 31 der besten Distanz sowie Anteil der Frames ohne Indexframe im Fenster. Zweite Zeile: Sicht der Suche (jeder Indexframe im Clip gegen den
//! besten Anfrage-Frame im Fenster).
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

fn quantile(v: &[u32], p: f64) -> u32 {
    v[((v.len() - 1) as f64 * p) as usize]
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        bail!("Aufruf: phase_window CORPUS FILMINDEX.idx CLIP...");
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
    let (mut best, mut missing, mut rev) = (vec![], 0usize, vec![]);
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
        // Umgekehrte Richtung: Jeder Indexframe innerhalb des Clips sucht den besten Anfrage-Frame (Qualität >= 50)
        // im Fenster ±0,6 s. Das ist die Sicht der Suche (Index-Frames als Ziel).
        let good: Vec<&FrameHash> = data.frames.iter().filter(|q| q.quality >= 50).collect();
        if let (Some(a), Some(b)) = (good.first(), good.last()) {
            for x in frames
                .iter()
                .filter(|x| x.seconds >= start + a.seconds && x.seconds <= start + b.seconds)
            {
                if let Some(d) = good
                    .iter()
                    .filter(|q| (start + q.seconds - x.seconds).abs() <= 0.6)
                    .map(|q| q.hash.distance(&x.hash))
                    .min()
                {
                    rev.push(d);
                }
            }
        }
        for q in data.frames.iter().filter(|q| q.quality >= 50) {
            let t = start + q.seconds;
            match frames
                .iter()
                .filter(|x| (x.seconds - t).abs() <= 0.6)
                .map(|x| q.hash.distance(&x.hash))
                .min()
            {
                Some(d) => best.push(d),
                None => missing += 1,
            }
        }
    }
    if best.is_empty() {
        bail!("keine verwertbaren Frames");
    }
    best.sort_unstable();
    let n = best.len();
    let share = |lim: u32| best.iter().filter(|d| **d <= lim).count() as f64 / n as f64;
    println!(
        "n={n} (ohne Indexframe im Fenster: {missing}) med={} p90={} <=10: {:.3} <=31: {:.3}",
        quantile(&best, 0.5),
        quantile(&best, 0.9),
        share(10),
        share(31)
    );
    rev.sort_unstable();
    if !rev.is_empty() {
        let m = rev.len();
        let sh = |lim: u32| rev.iter().filter(|d| **d <= lim).count() as f64 / m as f64;
        println!(
            "Indexframe -> bester Anfrage-Frame: n={m} med={} p90={} <=10: {:.3} <=31: {:.3}",
            quantile(&rev, 0.5),
            quantile(&rev, 0.9),
            sh(10),
            sh(31)
        );
    }
    Ok(())
}
