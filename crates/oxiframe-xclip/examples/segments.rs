//! Messprogramm der Stufe C: Segmentierung, Vorverarbeitung (Stauchen gegen Center-Crop), Vergleichsbasis B0
//! (Mittel der SigLIP-Vektoren je Segment), Phase, Index im Format `OXIEMB01` mit 512 Dimensionen und
//! Abbruchkriterien. Alle Pfade kommen als Argumente; im Arbeitsbaum wird nichts angelegt.
//!
//! ```text
//! OXIFRAME_XCLIP_DIR=models/xclip-b32 OXIFRAME_SIGLIP_DIR=<siglip> \
//!   segments <abschnitt> <testdata> <blender-ordner|-> <ausgabeordner>
//! ```
//! Abschnitte: `phase`, `copies`, `foreign`, `align`, `bench`, `all` (ohne `bench`). Berechnete Vektoren
//! landen in `<ausgabeordner>/vectors.txt` und werden bei erneutem Lauf wiederverwendet.
//! Die Threadzahl von candle steuert `RAYON_NUM_THREADS`.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use image::RgbImage;
use oxiframe::align::AlignConfig;
use oxiframe::embed::{Embedder, Fnv128, FrameEmbedding};
use oxiframe::embindex::{Dtype, EmbIndex, EmbIndexWriter};
use oxiframe::ingest::{Decode, Frame, Sampling, for_each_frame};
use oxiframe_xclip::preprocess::{Normalise, center_crop, pil_resize_bilinear, short_side_size};
use oxiframe_xclip::quant::{cosine, l2_normalise};
use oxiframe_xclip::segment::{index_bytes_per_second, pick_frames, segment_starts};
use oxiframe_xclip::{Parts, XClip};

const SIZE: usize = 224;
const DIM: usize = 512;

/// Länge der Vektoren je Merkmal: X-CLIP 512, B0 (Mittel von SigLIP-Vektoren) 768.
fn f_dim(f: Feat) -> usize {
    if f == Feat::B0 { 768 } else { DIM }
}
/// Lage von `clip.mp4` in `orig.mp4` (Stufe B: ab 5 s geschnitten).
const CLIP_AT: f64 = 5.0;
const COPIES: [&str; 3] = ["flip.mp4", "crop.mp4", "reenc.mkv"];
const FILMS: [&str; 4] = [
    "big_buck_bunny.mp4",
    "elephants_dream.mov",
    "sintel.mkv",
    "tears_of_steel.mov",
];
/// (Länge L, Abstand H) der Stufe C.
const LH: [(f64, f64); 6] = [
    (2.0, 1.0),
    (2.0, 2.0),
    (4.0, 2.0),
    (4.0, 4.0),
    (8.0, 4.0),
    (8.0, 8.0),
];
const LS: [f64; 3] = [2.0, 4.0, 8.0];
/// Fremdsegmente je Film: Anfang 30 s, Abstand 25 s, 20 Stück.
const FILM_SEGS: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Variant {
    Stretch,
    Crop,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Feat {
    XStretch,
    XCrop,
    B0,
}
const FEATS: [Feat; 3] = [Feat::XStretch, Feat::XCrop, Feat::B0];

impl Feat {
    fn name(self) -> &'static str {
        match self {
            Feat::XStretch => "X-CLIP gestaucht",
            Feat::XCrop => "X-CLIP Crop",
            Feat::B0 => "B0 (SigLIP-Mittel)",
        }
    }
    fn short(self) -> &'static str {
        match self {
            Feat::XStretch => "xs",
            Feat::XCrop => "xc",
            Feat::B0 => "b0",
        }
    }
    fn key(self, label: &str, l: f64, s: f64) -> String {
        match self {
            Feat::XStretch => format!("x|{label}|s|{l}|{s:.3}"),
            Feat::XCrop => format!("x|{label}|c|{l}|{s:.3}"),
            Feat::B0 => format!("b|{label}|{l}|{s:.3}"),
        }
    }
}

/// Vektoren auf der Platte (Textzeilen `Schlüssel<Tab>Werte`), `f32` mit kürzester umkehrbarer Schreibweise.
struct Store {
    file: std::fs::File,
    map: HashMap<String, Vec<f32>>,
}

impl Store {
    fn open(path: &Path) -> Result<Self> {
        let mut map = HashMap::new();
        if path.exists() {
            for line in std::fs::read_to_string(path)?.lines() {
                let (k, v) = line.split_once('\t').context("Zeile ohne Tab")?;
                let vals: Result<Vec<f32>, _> = v.split(' ').map(str::parse).collect();
                map.insert(k.to_owned(), vals?);
            }
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Self { file, map })
    }
    fn has(&self, k: &str) -> bool {
        self.map.contains_key(k)
    }
    fn put(&mut self, k: String, v: Vec<f32>) -> Result<()> {
        let text: Vec<String> = v.iter().map(f32::to_string).collect();
        writeln!(self.file, "{k}\t{}", text.join(" "))?;
        self.file.flush()?;
        self.map.insert(k, v);
        Ok(())
    }
}

/// Dekodierte Frames eines Videos, je Frame 224×224 RGB (Stauchung der Videokette oder Resize der kurzen Seite plus Zuschnitt).
struct Loaded {
    times: Vec<f64>,
    imgs: Vec<Vec<u8>>,
}

fn crop_frame(raw: &[u8], w: usize, h: usize) -> Result<Vec<u8>> {
    let (nw, nh) = short_side_size(w, h, SIZE);
    let resized = pil_resize_bilinear(raw, (w, h), (nw, nh))?;
    center_crop(&resized, (nw, nh), (SIZE, SIZE))
}

/// Jeden `keep_every`-ten Frame behalten (bei langen Filmen wegen des Speichers).
fn decode(path: &Path, v: Variant, keep_every: u64) -> Result<Loaded> {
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
        // Lange Filme (nur jeder n-te Frame bleibt) in 4 parallelen Teilen, sonst einkernig.
        if keep_every > 1 {
            Decode::fixed(4)
        } else {
            Decode::default()
        },
        Some(&mut |f: Frame| {
            if err.is_some() || !f.number.is_multiple_of(keep_every) {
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
    Ok(Loaded { times, imgs })
}

struct Ctx {
    xclip: XClip,
    norm: Normalise,
    siglip: Option<Embedder>,
    store: Store,
    frames: HashMap<String, Vec<f32>>,
    td: PathBuf,
    blender: Option<PathBuf>,
    /// Zuletzt dekodiertes Video (Name, Variante, jeder wievielte Frame), damit X-CLIP gestaucht und B0 nur einmal dekodieren.
    cache: Option<(String, Variant, u64, Loaded)>,
}

impl Ctx {
    fn path_of(&self, label: &str) -> Result<PathBuf> {
        if let Some(stem) = label.strip_prefix("bl:") {
            let dir = self.blender.as_ref().context("Blender-Ordner fehlt")?;
            let f = FILMS
                .iter()
                .find(|f| f.starts_with(stem) && f[stem.len()..].starts_with('.'))
                .context("unbekannter Film")?;
            Ok(dir.join(f))
        } else {
            Ok(self.td.join(label))
        }
    }

    /// Zeit des letzten Frames (aus dem Speicher oder durch ein Dekodieren).
    fn last_time(&mut self, label: &str) -> Result<f64> {
        let key = format!("dur|{label}");
        if let Some(v) = self.store.map.get(&key) {
            return Ok(f64::from(v[0]));
        }
        let ld = decode(&self.path_of(label)?, Variant::Stretch, 1)?;
        let t = *ld.times.last().context("keine Frames")?;
        self.store.put(key, vec![t as f32])?;
        Ok(t)
    }

    /// Stellt sicher, dass die Vektoren der Segmente `specs = (L, Anfang)` für `feat` im Speicher liegen.
    fn ensure(
        &mut self,
        label: &str,
        feat: Feat,
        keep_every: u64,
        specs: &[(f64, f64)],
    ) -> Result<()> {
        let mut seen = HashSet::new();
        let want: Vec<(f64, f64)> = specs
            .iter()
            .copied()
            .filter(|&(l, s)| {
                !self.store.has(&feat.key(label, l, s)) && seen.insert(feat.key(label, l, s))
            })
            .collect();
        if want.is_empty() {
            return Ok(());
        }
        let path = self.path_of(label)?;
        let variant = if feat == Feat::XCrop {
            Variant::Crop
        } else {
            Variant::Stretch
        };
        let t0 = Instant::now();
        let ld = match self.cache.take() {
            Some((l, v, k, ld)) if l == label && v == variant && k == keep_every => ld,
            _ => decode(&path, variant, keep_every)?,
        };
        eprintln!("  {label}: Dekodieren {:.1} s", t0.elapsed().as_secs_f64());
        let picks: Vec<Vec<usize>> = want
            .iter()
            .map(|&(l, s)| {
                let idx = pick_frames(&ld.times, s, l, 8);
                ensure!(idx.len() == 8, "{label}: Segment {s} + {l} nicht vorhanden");
                Ok(idx)
            })
            .collect::<Result<_>>()?;
        if feat == Feat::B0 {
            let siglip = self.siglip.as_ref().context("OXIFRAME_SIGLIP_DIR fehlt")?;
            let mut need: Vec<usize> = picks
                .iter()
                .flatten()
                .copied()
                .filter(|i| !self.frames.contains_key(&format!("{label}|{i}")))
                .collect();
            need.sort_unstable();
            need.dedup();
            for chunk in need.chunks(16) {
                let images: Vec<RgbImage> = chunk
                    .iter()
                    .map(|&i| {
                        RgbImage::from_raw(SIZE as u32, SIZE as u32, ld.imgs[i].clone())
                            .context("Bildgröße")
                    })
                    .collect::<Result<_>>()?;
                for (&i, v) in chunk.iter().zip(siglip.embed(&images)?) {
                    self.frames.insert(format!("{label}|{i}"), v);
                }
            }
            for (&(l, s), idx) in want.iter().zip(&picks) {
                let mut mean = vec![0f32; self.frames[&format!("{label}|{}", idx[0])].len()];
                for i in idx {
                    for (m, x) in mean.iter_mut().zip(&self.frames[&format!("{label}|{i}")]) {
                        *m += x / 8.0;
                    }
                }
                l2_normalise(&mut mean);
                self.store.put(feat.key(label, l, s), mean)?;
            }
        } else {
            for (chunk, pchunk) in want.chunks(4).zip(picks.chunks(4)) {
                let segs: Vec<Vec<Vec<f32>>> = pchunk
                    .iter()
                    .map(|idx| {
                        idx.iter()
                            .map(|&i| self.norm.to_chw(&ld.imgs[i], (SIZE, SIZE)))
                            .collect::<Result<_>>()
                    })
                    .collect::<Result<_>>()?;
                let vecs = self.xclip.embed_segments(&segs, SIZE)?;
                for (&(l, s), mut v) in chunk.iter().zip(vecs) {
                    l2_normalise(&mut v);
                    self.store.put(feat.key(label, l, s), v)?;
                }
            }
        }
        self.cache = Some((label.to_owned(), variant, keep_every, ld));
        eprintln!(
            "  {label} {}: {} Segmente in {:.1} s",
            feat.short(),
            want.len(),
            t0.elapsed().as_secs_f64()
        );
        Ok(())
    }

    fn vec(&self, feat: Feat, label: &str, l: f64, s: f64) -> Result<&Vec<f32>> {
        self.store
            .map
            .get(&feat.key(label, l, s))
            .with_context(|| format!("Vektor fehlt: {}", feat.key(label, l, s)))
    }

    /// Alle drei Merkmale für ein Video (B0 und gestauchtes X-CLIP teilen sich die Frames).
    fn ensure_all(&mut self, label: &str, keep_every: u64, specs: &[(f64, f64)]) -> Result<()> {
        for f in FEATS {
            self.ensure(label, f, keep_every, specs)?;
        }
        Ok(())
    }
}

fn cos(a: &[f32], b: &[f32]) -> f64 {
    cosine(a, b)
}

fn quantile_top(sorted: &[f64], frac_above: f64) -> f64 {
    // Wert, den höchstens der Anteil `frac_above` der Werte überschreitet.
    let n = sorted.len();
    let k = ((n as f64) * (1.0 - frac_above)).ceil() as usize;
    sorted[k.clamp(1, n) - 1]
}

fn f3(x: f64) -> String {
    format!("{x:.3}")
}

fn ok_cmp(a: &f64, b: &f64) -> std::cmp::Ordering {
    a.total_cmp(b)
}

// ---------------------------------------------------------------------------------------------------------
// Phase

type PhaseResult = HashMap<(u32, u32, Feat), f64>; // (L, H) -> kleinster Kosinus bei |Versatz| <= H/2 ... (Versatz H/2: siehe unten)
type PhaseEdge = HashMap<(u32, u32, Feat), (f64, f64)>; // Mittel und Minimum bei |Versatz| = H/2

fn phase(ctx: &mut Ctx) -> Result<(PhaseResult, PhaseEdge)> {
    println!(
        "\n## Phase: clip.mp4 (Segment bei c) gegen orig.mp4 (Segment bei {CLIP_AT} + c + d), Versatz d in 0,25-s-Schritten\n"
    );
    let mut worst = PhaseResult::new();
    let mut edge = PhaseEdge::new();
    let clip_last = ctx.last_time("clip.mp4")?;
    println!("clip.mp4: letzter Frame bei {clip_last:.2} s");
    for l in LS {
        let cs: Vec<f64> = segment_starts(0.0, l, 1.0, clip_last)
            .into_iter()
            .filter(|c| *c <= 6.0)
            .collect();
        let half = l / 2.0;
        let deltas: Vec<f64> = (0..=(2.0 * half / 0.25) as i32)
            .map(|k| -half + 0.25 * f64::from(k))
            .collect();
        let cspecs: Vec<(f64, f64)> = cs.iter().map(|&c| (l, c)).collect();
        let mut ospecs = Vec::new();
        for &c in &cs {
            for &d in &deltas {
                ospecs.push((l, CLIP_AT + c + d));
            }
        }
        ctx.ensure_all("clip.mp4", 1, &cspecs)?;
        ctx.ensure_all("orig.mp4", 1, &ospecs)?;
        // cos je (Merkmal, c, d)
        let mut tab: HashMap<(Feat, i32), Vec<f64>> = HashMap::new(); // Schlüssel: |d| in Viertelsekunden
        for f in FEATS {
            for &c in &cs {
                let q = ctx.vec(f, "clip.mp4", l, c)?;
                for &d in &deltas {
                    let t = ctx.vec(f, "orig.mp4", l, CLIP_AT + c + d)?;
                    tab.entry((f, (d.abs() / 0.25).round() as i32))
                        .or_default()
                        .push(cos(q, t));
                }
            }
        }
        println!(
            "\nL = {l} s ({} Anfragesegmente aus clip.mp4 bei c = {:?}); Zelle: Mittel (Minimum) über c und beide Vorzeichen von d\n",
            cs.len(),
            cs
        );
        println!("| Versatz d | {} |", FEATS.map(Feat::name).join(" | "));
        println!("|---|---|---|---|");
        for k in 0..=(half / 0.25) as i32 {
            let cells: Vec<String> = FEATS
                .iter()
                .map(|f| {
                    let v = &tab[&(*f, k)];
                    format!(
                        "{:.3} ({:.3})",
                        v.iter().sum::<f64>() / v.len() as f64,
                        v.iter().cloned().fold(f64::MAX, f64::min)
                    )
                })
                .collect();
            println!("| {:.2} s | {} |", f64::from(k) * 0.25, cells.join(" | "));
        }
        for h in [l / 2.0, l] {
            for f in FEATS {
                let kmax = (h / 2.0 / 0.25).round() as i32;
                let min_all = (0..=kmax)
                    .flat_map(|k| tab[&(f, k)].clone())
                    .fold(f64::MAX, f64::min);
                let at = &tab[&(f, kmax)];
                worst.insert((l as u32, h as u32, f), min_all);
                edge.insert(
                    (l as u32, h as u32, f),
                    (
                        at.iter().sum::<f64>() / at.len() as f64,
                        at.iter().cloned().fold(f64::MAX, f64::min),
                    ),
                );
            }
        }
    }
    Ok((worst, edge))
}

// ---------------------------------------------------------------------------------------------------------
// Kopien gegen fremdes Video, phasengleich

struct CopyRow {
    sep: f64,
}

fn copies(ctx: &mut Ctx) -> Result<HashMap<(u32, Feat), CopyRow>> {
    println!(
        "\n## Kopien (gleicher Anfang, phasengleich) gegen orig.mp4, Segmente bei Vielfachen von L\n"
    );
    let mut out = HashMap::new();
    let last = ctx.last_time("orig.mp4")?;
    for l in LS {
        let starts = segment_starts(0.0, l, l, last);
        let specs: Vec<(f64, f64)> = starts.iter().map(|&s| (l, s)).collect();
        for v in ["orig.mp4", "flip.mp4", "crop.mp4", "reenc.mkv", "other.mp4"] {
            ctx.ensure_all(v, 1, &specs)?;
        }
        println!("L = {l} s, {} Segmente je Video\n", starts.len());
        println!(
            "| Merkmal | flip min-max | crop min-max | reenc min-max | other max (alle {} Paare) | other Mittel | Trennabstand |",
            starts.len() * starts.len()
        );
        println!("|---|---|---|---|---|---|---|");
        for f in FEATS {
            let mut cells = Vec::new();
            let mut min_copy = f64::MAX;
            for c in COPIES {
                let v: Vec<f64> = starts
                    .iter()
                    .map(|&s| Ok(cos(ctx.vec(f, "orig.mp4", l, s)?, ctx.vec(f, c, l, s)?)))
                    .collect::<Result<_>>()?;
                let (mn, mx) = (
                    v.iter().cloned().fold(f64::MAX, f64::min),
                    v.iter().cloned().fold(f64::MIN, f64::max),
                );
                min_copy = min_copy.min(mn);
                cells.push(format!("{}-{}", f3(mn), f3(mx)));
            }
            let mut oth = Vec::new();
            for &a in &starts {
                for &b in &starts {
                    oth.push(cos(
                        ctx.vec(f, "orig.mp4", l, a)?,
                        ctx.vec(f, "other.mp4", l, b)?,
                    ));
                }
            }
            let omax = oth.iter().cloned().fold(f64::MIN, f64::max);
            let omean = oth.iter().sum::<f64>() / oth.len() as f64;
            let sep = min_copy - omax;
            println!(
                "| {} | {} | {} | {} | {} | {} | {:+.3} |",
                f.name(),
                cells[0],
                cells[1],
                cells[2],
                f3(omax),
                f3(omean),
                sep
            );
            out.insert((l as u32, f), CopyRow { sep });
        }
        println!();
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------------------
// Fremde Videos und Schwelle (Näherung)

struct Foreign {
    max: f64,
    q999: f64,
    n: usize,
}

fn film_starts() -> Vec<f64> {
    (0..FILM_SEGS).map(|i| 30.0 + 25.0 * i as f64).collect()
}

fn foreign(ctx: &mut Ctx) -> Result<HashMap<(u32, Feat), Foreign>> {
    println!(
        "\n## Fremde Videos: größte Ähnlichkeit zwischen Segmenten verschiedener Videos (Näherung für die Schwelle FPR cross)\n"
    );
    let mut out = HashMap::new();
    let have_films = ctx.blender.is_some();
    let last = ctx.last_time("orig.mp4")?;
    let fs = film_starts();
    if have_films {
        let all: Vec<(f64, f64)> = LS
            .iter()
            .flat_map(|&l| fs.iter().map(move |&s| (l, s)))
            .collect();
        for stem in ["big_buck_bunny", "sintel", "tears_of_steel"] {
            for f in [Feat::XStretch, Feat::B0, Feat::XCrop] {
                ctx.ensure(&format!("bl:{stem}"), f, 8, &all)?;
            }
        }
    }
    for l in LS {
        let h = l / 2.0;
        let starts = segment_starts(0.0, l, h, last);
        let specs: Vec<(f64, f64)> = starts.iter().map(|&s| (l, s)).collect();
        ctx.ensure_all("orig.mp4", 1, &specs)?;
        ctx.ensure_all("other.mp4", 1, &specs)?;
        println!(
            "L = {l} s: orig und other je {} Segmente (Abstand {h} s), {} Filme mit je {FILM_SEGS} Segmenten\n",
            starts.len(),
            if have_films { 3 } else { 0 }
        );
        println!(
            "| Merkmal | Paare | orig-other max | Film-orig/other max | Film-Film max | alle fremd: max | alle fremd: 99,9 % | gleiches Video (orig, Abstand >= L) max |"
        );
        println!("|---|---|---|---|---|---|---|---|");
        for f in FEATS {
            let mut oo = Vec::new();
            for &a in &starts {
                for &b in &starts {
                    oo.push(cos(
                        ctx.vec(f, "orig.mp4", l, a)?,
                        ctx.vec(f, "other.mp4", l, b)?,
                    ));
                }
            }
            let mut ob = Vec::new();
            let mut bb = Vec::new();
            if have_films {
                let stems = ["big_buck_bunny", "sintel", "tears_of_steel"];
                for (i, si) in stems.iter().enumerate() {
                    for &s in &fs {
                        let v = ctx.vec(f, &format!("bl:{si}"), l, s)?;
                        for lab in ["orig.mp4", "other.mp4"] {
                            for &a in &starts {
                                ob.push(cos(ctx.vec(f, lab, l, a)?, v));
                            }
                        }
                        for sj in &stems[i + 1..] {
                            for &t in &fs {
                                bb.push(cos(v, ctx.vec(f, &format!("bl:{sj}"), l, t)?));
                            }
                        }
                    }
                }
            }
            let mut same = Vec::new();
            for &a in &starts {
                for &b in &starts {
                    if b - a >= l - 1e-9 {
                        same.push(cos(
                            ctx.vec(f, "orig.mp4", l, a)?,
                            ctx.vec(f, "orig.mp4", l, b)?,
                        ));
                    }
                }
            }
            let mut all: Vec<f64> = oo.iter().chain(&ob).chain(&bb).copied().collect();
            all.sort_by(ok_cmp);
            let mx = |v: &[f64]| {
                if v.is_empty() {
                    f64::NAN
                } else {
                    v.iter().cloned().fold(f64::MIN, f64::max)
                }
            };
            let row = Foreign {
                max: *all.last().unwrap(),
                q999: quantile_top(&all, 1e-3),
                n: all.len(),
            };
            println!(
                "| {} | {} | {} | {} | {} | {} | {} | {} |",
                f.name(),
                row.n,
                f3(mx(&oo)),
                f3(mx(&ob)),
                f3(mx(&bb)),
                f3(row.max),
                f3(row.q999),
                f3(mx(&same))
            );
            out.insert((l as u32, f), row);
        }
        println!();
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------------------
// Index und Alignment

fn model_id(feat: Feat, l: f64) -> [u8; 16] {
    let mut h = Fnv128::default();
    h.update(format!("oxiframe-xclip-b32-segment-v1|{}|L{l}", feat.short()).as_bytes());
    h.finish()
}

fn write_index(
    path: &Path,
    dim: usize,
    id: [u8; 16],
    videos: &[(String, f64, Vec<FrameEmbedding>)],
) -> Result<()> {
    let mut w = EmbIndexWriter::create(path, dim, Dtype::I8, id)?;
    for (name, step, frames) in videos {
        w.add_video(name, *step, frames)?;
    }
    w.finish()
}

struct Query {
    name: String,
    label: String,
    cut: f64,
    len: f64,
    positive: bool,
}

fn queries() -> Vec<Query> {
    let mut q = vec![Query {
        name: "clip.mp4".into(),
        label: "clip.mp4".into(),
        cut: 0.0,
        len: 8.0,
        positive: true,
    }];
    for l in ["flip.mp4", "crop.mp4", "reenc.mkv", "orig.mp4"] {
        for cut in [5.0, 6.5] {
            q.push(Query {
                name: format!("{l}@{cut}"),
                label: l.into(),
                cut,
                len: 12.0,
                positive: true,
            });
        }
    }
    for cut in [5.0, 6.5] {
        q.push(Query {
            name: format!("other.mp4@{cut}"),
            label: "other.mp4".into(),
            cut,
            len: 12.0,
            positive: false,
        });
    }
    q
}

/// Erwarteter Versatz Ziel minus Anfrage (clip.mp4 liegt ab 5 s in orig.mp4, geschnittene Anfragen ab `cut`).
fn expected_offset(q: &Query) -> f64 {
    if q.label == "clip.mp4" {
        CLIP_AT
    } else {
        q.cut
    }
}

fn align(ctx: &mut Ctx, out: &Path, fo: &HashMap<(u32, Feat), Foreign>) -> Result<()> {
    println!(
        "\n## Index (OXIEMB01, dim 512 (X-CLIP) oder 768 (B0), int8) und query_video_aligned\n"
    );
    let last = ctx.last_time("orig.mp4")?;
    let qs = queries();
    let fs = film_starts();
    let have_films = ctx.blender.is_some();
    let stems = ["big_buck_bunny", "sintel", "tears_of_steel"];
    let mut rows: Vec<String> = Vec::new();
    let mut size_rows: Vec<String> = Vec::new();
    // Vektoren bereitstellen.
    for &(l, h) in &LH {
        let ostarts = segment_starts(0.0, l, h, last);
        let ospecs: Vec<(f64, f64)> = ostarts.iter().map(|&s| (l, s)).collect();
        ctx.ensure_all("orig.mp4", 1, &ospecs)?;
        for q in &qs {
            let ql = if q.label == "clip.mp4" {
                ctx.last_time("clip.mp4")?
            } else {
                q.cut + q.len
            };
            let st = segment_starts(
                q.cut,
                l,
                h,
                if q.label == "clip.mp4" {
                    ql
                } else {
                    q.cut + q.len
                },
            );
            let specs: Vec<(f64, f64)> = st.iter().map(|&s| (l, s)).collect();
            ctx.ensure_all(&q.label, 1, &specs)?;
        }
    }
    std::fs::create_dir_all(out.join("index"))?;
    for &(l, h) in &LH {
        for f in FEATS {
            let id = model_id(f, l);
            let dim = f_dim(f);
            let ostarts = segment_starts(0.0, l, h, last);
            let orig: Vec<FrameEmbedding> = ostarts
                .iter()
                .map(|&s| {
                    Ok(FrameEmbedding {
                        seconds: s,
                        vector: ctx.vec(f, "orig.mp4", l, s)?.clone(),
                    })
                })
                .collect::<Result<_>>()?;
            // Nur orig: Größe und Bytes je Sekunde.
            let solo = out.join(format!("index/orig-L{l}-H{h}-{}.oxiemb", f.short()));
            write_index(&solo, dim, id, &[("orig.mp4".into(), h, orig.clone())])?;
            let size = std::fs::metadata(&solo)?.len();
            size_rows.push(format!(
                "| {} | {l} | {h} | {} | {size} | {:.1} | {:.1} | {:.2} |",
                f.name(),
                orig.len(),
                size as f64 / last,
                index_bytes_per_second(dim, 1, h),
                orig.len() as f64 / last
            ));
            // Mit Ablenkern (4 Filme, dünn besetzt).
            let mut vids = vec![("orig.mp4".to_owned(), h, orig)];
            if have_films {
                for s in stems {
                    let fr: Vec<FrameEmbedding> = fs
                        .iter()
                        .map(|&t| {
                            Ok(FrameEmbedding {
                                seconds: t,
                                vector: ctx.vec(f, &format!("bl:{s}"), l, t)?.clone(),
                            })
                        })
                        .collect::<Result<_>>()?;
                    vids.push((format!("bl:{s}"), 25.0, fr));
                }
            }
            let path = out.join(format!("index/full-L{l}-H{h}-{}.oxiemb", f.short()));
            write_index(&path, dim, id, &vids)?;
            let index = EmbIndex::load(&path)?;
            index.verify()?;
            index.check_model(id)?;
            ensure!(
                index.dim() == dim && index.dtype() == Dtype::I8,
                "Index-Kopf"
            );
            let tol = h;
            let cfg = AlignConfig {
                offset_tolerance: tol,
                max_gap: (2.0 * h).max(5.0),
                min_matches: std::env::var("SEG_MIN_MATCHES")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(if h <= 2.0 { 2 } else { 1 }),
            };
            let fr = &fo[&(l as u32, f)];
            for (tau_name, tau) in [("max+0,005", fr.max + 0.005), ("99,9 %", fr.q999)] {
                let (mut correct, mut strict, mut npos, mut falsepos, mut nneg) = (0, 0, 0, 0, 0);
                let mut errs = Vec::new();
                let mut segs_n = Vec::new();
                let mut dens = Vec::new();
                let mut detail = Vec::new();
                for q in &qs {
                    let st = segment_starts(
                        q.cut,
                        l,
                        h,
                        if q.label == "clip.mp4" {
                            ctx.last_time("clip.mp4")?
                        } else {
                            q.cut + q.len
                        },
                    );
                    let query: Vec<FrameEmbedding> = st
                        .iter()
                        .map(|&s| {
                            Ok(FrameEmbedding {
                                seconds: s - q.cut,
                                vector: ctx.vec(f, &q.label, l, s)?.clone(),
                            })
                        })
                        .collect::<Result<_>>()?;
                    let res = index.query_video_aligned(&query, tau as f32, 0.05, cfg)?;
                    let exp = expected_offset(q);
                    if q.positive {
                        npos += 1;
                        let top = res.first();
                        let good = top.filter(|m| m.video.video == "orig.mp4").and_then(|m| {
                            m.segments
                                .iter()
                                .max_by_key(|s| s.matches)
                                .filter(|s| (s.offset - exp).abs() <= h)
                        });
                        if let Some(s) = good {
                            correct += 1;
                            strict += usize::from((s.offset - exp).abs() <= h / 2.0 + 1e-9);
                            errs.push((s.offset - exp).abs());
                            segs_n.push(top.unwrap().segments.len() as f64);
                            dens.push(s.density);
                            detail.push(format!("{}:{:+.2}", q.name, s.offset - exp));
                        } else {
                            let why = match top {
                                None => "kein Treffer".to_owned(),
                                Some(m) => match m.segments.iter().max_by_key(|s| s.matches) {
                                    Some(s) => format!("{} {:+.2}", m.video.video, s.offset - exp),
                                    None => "ohne Segment".to_owned(),
                                },
                            };
                            detail.push(format!("{}:MISS({why})", q.name));
                        }
                    } else {
                        nneg += 1;
                        if res.iter().any(|m| !m.segments.is_empty()) {
                            falsepos += 1;
                            detail.push(format!("{}:FALSCH", q.name));
                        }
                    }
                }
                errs.sort_by(ok_cmp);
                let med = errs.get(errs.len() / 2).copied().unwrap_or(f64::NAN);
                let mx = errs.last().copied().unwrap_or(f64::NAN);
                let avg = |v: &[f64]| {
                    if v.is_empty() {
                        f64::NAN
                    } else {
                        v.iter().sum::<f64>() / v.len() as f64
                    }
                };
                rows.push(format!(
                    "| {} | {l} | {h} | {tau_name} {:.3} | {correct}/{npos} ({strict}) | {} / {} | {:.1} | {} | {falsepos}/{nneg} | {} |",
                    f.name(), tau, f3(med), f3(mx), avg(&segs_n), f3(avg(&dens)), detail.join(" ")
                ));
            }
        }
    }
    println!("Indexgröße nur orig.mp4 ({last:.2} s), int8, 512 Dimensionen:\n");
    println!(
        "| Merkmal | L | H | Segmente | Datei (Byte) | Datei Byte/s | Vektoren Byte/s (528/H) | Segmente/s |"
    );
    println!("|---|---|---|---|---|---|---|---|");
    for r in &size_rows {
        println!("{r}");
    }
    println!(
        "\nAlignment (Index: orig.mp4 plus 3 dünn besetzte Filme; Toleranz = H; Anfragen: 1 clip.mp4, 3x2 geschnittene Kopien, 2 orig.mp4-Schnitte, 2 Negative other.mp4). Versatzfehler = |Versatz - erwartet| des Segments mit den meisten Treffern:\n"
    );
    println!(
        "| Merkmal | L | H | Schwelle | richtig (davon Fehler <= H/2) | Versatzfehler Median / max (s) | Segmente je Treffer | Dichte | Fehlalarm other | Einzelheiten |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|");
    for r in &rows {
        println!("{r}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------
// Rechenzeit

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(ok_cmp);
    v[v.len() / 2]
}

fn uptime() -> String {
    std::process::Command::new("uptime")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

fn bench(ctx: &mut Ctx) -> Result<()> {
    println!(
        "\n## Rechenzeit (Median über 5 Läufe nach einem Aufwärmlauf, Frames schon dekodiert)\n"
    );
    println!("Last vorher: `{}`", uptime());
    println!(
        "RAYON_NUM_THREADS = {}",
        std::env::var("RAYON_NUM_THREADS").unwrap_or_else(|_| "(Standard)".into())
    );
    let ld = decode(&ctx.path_of("orig.mp4")?, Variant::Stretch, 1)?;
    let segs: Vec<Vec<Vec<f32>>> = (0..5)
        .map(|k| {
            pick_frames(&ld.times, 4.0 * f64::from(k), 4.0, 8)
                .iter()
                .map(|&i| ctx.norm.to_chw(&ld.imgs[i], (SIZE, SIZE)))
                .collect::<Result<_>>()
        })
        .collect::<Result<_>>()?;
    ctx.xclip.embed_segments(&segs[..1], SIZE)?;
    let runs = 5;
    let mut times = Vec::new();
    for _ in 0..runs {
        let t = Instant::now();
        ctx.xclip.embed_segments(&segs, SIZE)?;
        times.push(t.elapsed().as_secs_f64());
    }
    let x_seg = median(times.clone()) / 5.0;
    println!(
        "X-CLIP B/32, Stapel 5: Median {:.3} s, je Segment {x_seg:.3} s (Läufe {})",
        median(times.clone()),
        times
            .iter()
            .map(|t| format!("{t:.3}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut x_one = Vec::new();
    for _ in 0..runs {
        let t = Instant::now();
        ctx.xclip.embed_segments(&segs[..1], SIZE)?;
        x_one.push(t.elapsed().as_secs_f64());
    }
    println!(
        "X-CLIP B/32, einzelnes Segment: Median {:.3} s (Läufe {})",
        median(x_one.clone()),
        x_one
            .iter()
            .map(|t| format!("{t:.3}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut b_seg = f64::NAN;
    if let Some(siglip) = &ctx.siglip {
        let images: Vec<RgbImage> = ld
            .imgs
            .iter()
            .take(8)
            .map(|b| RgbImage::from_raw(SIZE as u32, SIZE as u32, b.clone()).unwrap())
            .collect();
        siglip.embed(&images[..2])?;
        let mut t8 = Vec::new();
        for _ in 0..runs {
            let t = Instant::now();
            siglip.embed(&images)?;
            t8.push(t.elapsed().as_secs_f64());
        }
        b_seg = median(t8.clone());
        println!(
            "SigLIP B/16, 8 Frames (= ein B0-Segment): Median {b_seg:.3} s (Läufe {})",
            t8.iter()
                .map(|t| format!("{t:.3}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    // Vorverarbeitung Crop (8 Frames 640x360 -> 224x224 mit PIL-Bilinear), nur der Mehraufwand gegenüber der Stauchung der Videokette.
    let native = {
        let mut fr = Vec::new();
        for_each_frame(
            &ctx.path_of("orig.mp4")?,
            Sampling {
                seconds_per_hash: 0.0,
                downsample: None,
            },
            Decode::default(),
            Some(&mut |f: Frame| {
                if fr.len() < 8 {
                    fr.push(f.image);
                }
            }),
        )?;
        fr
    };
    let mut tp = Vec::new();
    for _ in 0..runs {
        let t = Instant::now();
        for im in &native {
            crop_frame(im.as_raw(), im.width() as usize, im.height() as usize)?;
        }
        tp.push(t.elapsed().as_secs_f64());
    }
    let crop_pre = median(tp.clone());
    println!(
        "Crop-Vorverarbeitung (8 Frames 640x360, PIL-Bilinear plus Zuschnitt): Median {crop_pre:.4} s (Läufe {})",
        tp.iter()
            .map(|t| format!("{t:.4}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    println!(
        "\nModellzeit je Sekunde Film (Segment alle H s; Dekodieren nicht eingerechnet, gleich für alle):\n"
    );
    println!(
        "| H (s) | X-CLIP gestaucht | X-CLIP Crop (mit Vorverarbeitung) | B0 (8 SigLIP-Frames je Segment) |"
    );
    println!("|---|---|---|---|");
    for h in [1.0, 2.0, 4.0, 8.0] {
        println!(
            "| {h} | {:.3} s | {:.3} s | {:.3} s |",
            x_seg / h,
            (x_seg + crop_pre) / h,
            b_seg / h
        );
    }
    println!(
        "\nZum Vergleich SigLIP je Frame (Index mit 1 Bild/s): {:.3} s je Filmsekunde (aus 8 Frames: {:.3} s je Frame).",
        b_seg / 8.0,
        b_seg / 8.0
    );
    println!("Last nachher: `{}`", uptime());
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 4 {
        bail!(
            "Aufruf: segments <phase|copies|foreign|align|bench|all> <testdata> <blender-ordner|-> <ausgabeordner>"
        );
    }
    let dir =
        PathBuf::from(std::env::var("OXIFRAME_XCLIP_DIR").context("OXIFRAME_XCLIP_DIR fehlt")?);
    let out = PathBuf::from(&args[3]);
    std::fs::create_dir_all(&out)?;
    let siglip = match std::env::var("OXIFRAME_SIGLIP_DIR") {
        Ok(d) => Some(Embedder::load(Path::new(&d))?),
        Err(_) => None,
    };
    let mut ctx = Ctx {
        xclip: XClip::load(&dir, Parts::VideoOnly)?,
        norm: Normalise::from_json(&std::fs::read_to_string(
            dir.join("preprocessor_config.json"),
        )?)?,
        siglip,
        store: Store::open(&out.join("vectors.txt"))?,
        frames: HashMap::new(),
        td: PathBuf::from(&args[1]),
        blender: (args[2] != "-").then(|| PathBuf::from(&args[2])),
        cache: None,
    };
    println!("Last: `{}`", uptime());
    match args[0].as_str() {
        "phase" => {
            phase(&mut ctx)?;
        }
        "copies" => {
            copies(&mut ctx)?;
        }
        "foreign" => {
            foreign(&mut ctx)?;
        }
        "bench" => bench(&mut ctx)?,
        // Nur Fremdsegmente einzelner Filme berechnen (Umgebungsvariable `FILMS`, Namen mit Komma), zum Aufteilen auf Prozesse.
        "films" => {
            let all: Vec<(f64, f64)> = LS
                .iter()
                .flat_map(|&l| film_starts().into_iter().map(move |s| (l, s)))
                .collect();
            for stem in std::env::var("FILMS")?.split(',') {
                for f in [Feat::XStretch, Feat::B0, Feat::XCrop] {
                    ctx.ensure(&format!("bl:{stem}"), f, 8, &all)?;
                }
            }
        }
        "align" | "all" => {
            let (worst, edge) = phase(&mut ctx)?;
            let cp = copies(&mut ctx)?;
            let fo = foreign(&mut ctx)?;
            align(&mut ctx, &out, &fo)?;
            criteria(&worst, &edge, &cp, &fo);
        }
        _ => bail!("unbekannter Abschnitt"),
    }
    println!("\nLast am Ende: `{}`", uptime());
    Ok(())
}

fn criteria(
    worst: &PhaseResult,
    edge: &PhaseEdge,
    cp: &HashMap<(u32, Feat), CopyRow>,
    fo: &HashMap<(u32, Feat), Foreign>,
) {
    println!("\n## Abbruchkriterien (Näherung, siehe Plan)\n");
    println!(
        "(i) Kosinus einer Kopie bei Versatz H/2 (Mittel / Minimum über die Anfragesegmente und beide Vorzeichen; kleinster Wert bei allen |Versatz| <= H/2) gegen die Näherung der FPR-Schwelle:\n"
    );
    println!(
        "| Merkmal | L | H | bei H/2 Mittel | bei H/2 Min | Min bei <= H/2 | Schwelle max fremd | Schwelle 99,9 % | Min - max fremd | unter max fremd? | unter 99,9 %? |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|");
    for &(l, h) in &LH {
        for f in FEATS {
            let (lu, hu) = (l as u32, h as u32);
            let (mean, min) = edge[&(lu, hu, f)];
            let w = worst[&(lu, hu, f)];
            let fr = &fo[&(lu, f)];
            println!(
                "| {} | {l} | {h} | {} | {} | {} | {} | {} | {:+.3} | {} | {} |",
                f.name(),
                f3(mean),
                f3(min),
                f3(w),
                f3(fr.max),
                f3(fr.q999),
                w - fr.max,
                if w < fr.max { "ja" } else { "nein" },
                if w < fr.q999 { "ja" } else { "nein" }
            );
        }
    }
    println!(
        "\n(ii) Trennabstand (kleinster Kopienwert flip/crop/reenc minus größter other-Wert, phasengleich):\n"
    );
    println!("| L | X-CLIP gestaucht | X-CLIP Crop | B0 |");
    println!("|---|---|---|---|");
    for l in LS {
        let g = |f| cp.get(&(l as u32, f)).map_or(f64::NAN, |r: &CopyRow| r.sep);
        println!(
            "| {l} | {:+.3} | {:+.3} | {:+.3} |",
            g(Feat::XStretch),
            g(Feat::XCrop),
            g(Feat::B0)
        );
    }
}
