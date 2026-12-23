//! Stufe 0 des Plans `docs/plan-xclip-filter.md`: Offline-Auswertung der Kaskade SigLIP, dann X-CLIP (8, 4) gestaucht
//! als Gegenprüfung, auf den vorhandenen Vektoren der Stufe D. Keine Modellrechnung, nur Skalarprodukte und Zählen.
//!
//! ```text
//! kaskade <korpus> <vektorordner> <pdq-filmindex.idx> <ausgabeordner> [<teilmenge.txt>]
//! ```
//!
//! Der Bericht entsteht als `<ausgabeordner>/bericht.md` und auf der Standardausgabe. Die Auswertung rechnet die
//! Einzelreihen (SigLIP je Frame, X-CLIP gestaucht) mit denselben Bausteinen wie `stufe_d eval` (`oxiframe::eval`),
//! prüft sie gegen die veröffentlichten Werte (Reproduktionsprüfung) und wertet erst danach die Kaskade aus.
//!
//! Randbedingung: Die Kaskade ist eine optionale, native Zusatzfunktion (X-CLIP und SigLIP laufen nicht in WASM). Dieses
//! Beispiel liegt im Versuchscrate `oxiframe-xclip` (nicht in `default-members`) und berührt `oxiframe-core`,
//! `oxiframe-wasm` und `oxiframe-video-wasm` nicht; neue Abhängigkeiten gibt es nicht.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use oxiframe::align::{AlignConfig, Segment, align_pairs};
use oxiframe::eval::{
    Corpus, EvalCtx, FrameObs, HOLDOUT_MARGIN, ManifestRow, PairRec, PairRow, QueryFrame, RocRow,
    SAMEFILM, ScoredHit, TOTAL, TargetMeta, Truth, nearest_quality, parallel_map, recommend,
    sweep_frames, sweep_pairs, wilson,
};
use oxiframe::hash::hash_video;
use oxiframe::index::Index;
use oxiframe::ingest::Sampling;
use oxiframe_xclip::quant::{dequantise_i8, quantise_i8};

const FILMS: [&str; 3] = ["big_buck_bunny", "sintel", "tears_of_steel"];
const REJECTED_FILM: &str = "elephants_dream";
const FLOOR: f32 = 0.5;
const GRID: usize = 100;
fn thr_of(i: usize) -> f32 {
    (500 + 5 * i) as f32 / 1000.0
}
const MAX_FPR: f64 = 1e-3;
const SHARES: [f64; 5] = [0.05, 0.1, 0.2, 0.3, 0.5];
/// Erster Schwellenindex der Kaskadenauswertung (0,800 wie `EMB_MIN_THR` des Produkts).
const CASC_LO: usize = 60;
const SEG_L: f64 = 8.0;
const SEG_H: f64 = 4.0;
const QMIN: u8 = 50;
const RECALL_GOAL: f64 = 0.96;
const RECALL_SLACK: f64 = 0.01;
const NEG: f32 = f32::NEG_INFINITY;

// ------------------------------------------------------------------------------------------------
// Vektordateien (Format wie `examples/stufe_d.rs`)

#[derive(Clone)]
struct Rec {
    kind: u8,
    l: f64,
    h: f64,
    start: f64,
    times: Vec<f64>,
    vec: Vec<f32>,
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

fn clip_id(clip: &str) -> String {
    format!("clip_{}", clip.replace('/', "_"))
}

fn load_recs(dir: &Path, id: &str) -> Result<Vec<Rec>> {
    let mut all = Vec::new();
    for mode in ["sig", "xcl"] {
        let p = dir.join(format!("{id}.{mode}.bin"));
        if p.exists() {
            all.extend(decode_recs(&std::fs::read(&p)?).with_context(|| p.display().to_string())?);
        }
    }
    Ok(all)
}

/// Mindestens 5 von 8 Frames mit PDQ-Qualität >= Stufe (Regel Median, 4.-kleinster Wert).
fn seg_quality(v: &[(f64, u8)], r: &Rec) -> u8 {
    let mut q: Vec<u8> = r
        .times
        .iter()
        .map(|&t| nearest_quality(v, t, 0.11).unwrap_or(0))
        .collect();
    q.sort_unstable();
    q[(q.len() - 1) / 2]
}

struct Data {
    films: BTreeMap<String, Vec<Rec>>,
    clips: HashMap<String, Vec<Rec>>,
    film_q: HashMap<String, Vec<(f64, u8)>>,
    clip_q: HashMap<String, Vec<(f64, u8)>>,
}

fn all_rows(corpus: &Corpus) -> Vec<&ManifestRow> {
    corpus
        .manifest
        .iter()
        .filter(|r| r.emb && r.film.as_deref() != Some(REJECTED_FILM))
        .collect()
}

fn load_data(
    corpus: &Corpus,
    dir: &Path,
    pdq_films: &Path,
    out: &Path,
    jobs: usize,
) -> Result<Data> {
    let mut films = BTreeMap::new();
    for stem in FILMS {
        films.insert(stem.to_owned(), load_recs(dir, &format!("film_{stem}"))?);
    }
    let rows = all_rows(corpus);
    let mut clips = HashMap::new();
    for r in &rows {
        let recs = load_recs(dir, &clip_id(&r.clip))?;
        if !recs.is_empty() {
            clips.insert(r.clip.clone(), recs);
        }
    }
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

// ------------------------------------------------------------------------------------------------
// Einzelreihen (SigLIP je Frame, X-CLIP gestaucht (8, 4)) mit denselben Bausteinen wie `stufe_d eval`

struct Unit {
    time: f64,
    q: u8,
    v: Vec<f32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ser {
    Sig,
    Xcl,
}

impl Ser {
    fn kind_l_h(self) -> (u8, f64, f64) {
        match self {
            Ser::Sig => (b'F', 1.0, 1.0),
            Ser::Xcl => (b'X', SEG_L, SEG_H),
        }
    }
}

fn make_units(recs: &[Rec], s: Ser, q: Option<&Vec<(f64, u8)>>, quant: bool) -> Vec<Unit> {
    let (kind, l, h) = s.kind_l_h();
    recs.iter()
        .filter(|r| r.kind == kind && r.l == l && r.h == h)
        .map(|r| {
            let v = if quant {
                let (qv, sc) = quantise_i8(&r.vec);
                dequantise_i8(&qv, sc)
            } else {
                r.vec.clone()
            };
            Unit {
                time: if kind == b'F' { r.times[0] } else { r.start },
                q: q.map_or(0, |q| seg_quality(q, r)),
                v,
            }
        })
        .collect()
}

struct SerEval {
    film_units: Vec<Vec<Unit>>,
    clip_units: Vec<Vec<Unit>>,
    obs: Vec<Vec<FrameObs>>,
    recs: Vec<Vec<PairRec>>,
}

fn eval_series(
    data: &Data,
    corpus: &Corpus,
    rows: &[&ManifestRow],
    s: Ser,
    quant: bool,
    jobs: usize,
) -> Result<SerEval> {
    let (kind, l, _) = s.kind_l_h();
    let mut film_units = Vec::new();
    let (mut names, mut film_of, mut time, mut quality) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (fi, stem) in FILMS.iter().enumerate() {
        let recs = data.films.get(*stem).context("Film fehlt")?;
        let q = data.film_q.get(*stem).context("Qualität des Films fehlt")?;
        let u = make_units(recs, s, Some(q), quant);
        names.push((*stem).to_owned());
        for x in &u {
            film_of.push(fi as u16);
            time.push(x.time);
            quality.push(x.q);
        }
        film_units.push(u);
    }
    let meta = TargetMeta::from_parts(names, film_of, time, quality);
    let levels = [QMIN];
    let window = if kind == b'F' { 0.5 } else { l / 2.0 };
    let ctx =
        EvalCtx::new(&meta, &corpus.holdouts, &levels, QMIN, FLOOR).with_genuine_window(window);
    let flat: Vec<&[f32]> = film_units
        .iter()
        .flat_map(|u| u.iter().map(|x| x.v.as_slice()))
        .collect();
    let clip_units: Vec<Vec<Unit>> = rows
        .iter()
        .map(|row| {
            let recs = data.clips.get(&row.clip).map(Vec::as_slice).unwrap_or(&[]);
            make_units(recs, s, data.clip_q.get(&row.clip), false)
        })
        .collect();
    let results = parallel_map(rows, jobs, |i, row| {
        let frames: Vec<QueryFrame> = clip_units[i]
            .iter()
            .map(|u| QueryFrame {
                time: u.time,
                quality: u.q,
                hits: flat
                    .iter()
                    .enumerate()
                    .filter_map(|(id, v)| {
                        let sc = dot(&u.v, v);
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
    let (mut obs, mut recs) = (Vec::new(), Vec::new());
    for (row, r) in rows.iter().zip(results) {
        let (o, p) = r.with_context(|| row.clip.clone())?;
        obs.push(o);
        recs.push(p);
    }
    Ok(SerEval {
        film_units,
        clip_units,
        obs,
        recs,
    })
}

// ------------------------------------------------------------------------------------------------
// Paare Clip gegen Film

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Why {
    /// Anfrage ohne jedes X-CLIP-Segment (zu kurz).
    Short,
    /// Segmente vorhanden, keines mit Qualität >= 50.
    Quality,
    /// Kein Anfrage-Segment liegt im Bereich eines SigLIP-Abschnitts.
    NoMap,
    /// Kein Indexsegment innerhalb tau um den erwarteten Zielanfang.
    NoIdx,
}

impl Why {
    fn label(self) -> &'static str {
        match self {
            Why::Short => "Anfrage kürzer als ein Segment",
            Why::Quality => "kein Segment mit Qualität",
            Why::NoMap => "kein Segment im SigLIP-Abschnitt",
            Why::NoIdx => "kein Indexsegment am Versatz",
        }
    }
}

#[derive(Clone, Copy)]
struct G1v {
    max: Option<f32>,
    med: Option<f32>,
    why: Option<Why>,
}

#[derive(Clone)]
struct G1 {
    /// 1 Abschnitte, 2 Mehrheitsversatz, 3 keine Ortung (Rückfall G0).
    src: u8,
    /// Index 0: tau = H/2, Index 1: tau = H.
    v: [G1v; 2],
    /// Erkundend: tau = H/2 mit Rückfall auf den Mehrheitsversatz, wenn kein Segment im Abschnitt liegt.
    fb: G1v,
    /// Betrag des Fehlers des übergebenen Versatzes gegen die Wahrheit je abgebildetem Segment (nur Positive).
    errs: Vec<f64>,
}

struct P {
    ri: usize,
    film: usize,
    label: bool,
    cat: String,
    group: String,
    clip_film: Option<usize>,
    s_q: Vec<f32>,
    s_t: Vec<f32>,
    s_n: usize,
    x_q: Vec<f32>,
    x_t: Vec<f32>,
    x_n: usize,
    /// G0: größter Segmentscore des Paares (`None`, wenn die Anfrage kein verwertbares Segment hat).
    x0: Option<f32>,
    x_any: usize,
    x_q50: usize,
    g1: Vec<Option<G1>>,
}

fn cnt_ge(v: &[f32], thr: f32) -> usize {
    v.partition_point(|&x| x >= thr)
}

fn best_share(q: &[f32], t: &[f32], n: usize, thr: f32) -> f64 {
    let qit = if q.is_empty() {
        0.0
    } else {
        cnt_ge(q, thr) as f64 / q.len() as f64
    };
    let tiq = if n == 0 {
        0.0
    } else {
        cnt_ge(t, thr) as f64 / n as f64
    };
    qit.max(tiq)
}

fn sorted_desc(mut v: Vec<f32>) -> Vec<f32> {
    v.sort_by(|a, b| b.total_cmp(a));
    v
}

fn median_f64(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    (v[(n - 1) / 2] + v[n / 2]) / 2.0
}

fn median_f32(v: &mut [f32]) -> f32 {
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    if (v[(n - 1) / 2] == NEG) || (v[n / 2] == NEG) {
        return NEG;
    }
    (v[(n - 1) / 2] + v[n / 2]) / 2.0
}

enum Map {
    Sections(Vec<Segment>),
    Offset(f64),
}

/// Mehrheitsversatz: Klassen der Breite H/2, meiste Paare, Gleichstand kleinere |d|, dann kleineres d.
fn majority_offset(pairs: &[(f64, f64)]) -> f64 {
    let mut classes: BTreeMap<i64, Vec<f64>> = BTreeMap::new();
    for &(q, t) in pairs {
        let d = t - q;
        classes
            .entry((d / (SEG_H / 2.0)).floor() as i64)
            .or_default()
            .push(d);
    }
    let mut cands: Vec<(usize, f64)> = classes
        .into_values()
        .map(|mut v| (v.len(), median_f64(&mut v)))
        .collect();
    cands.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.abs().total_cmp(&b.1.abs()))
            .then(a.1.total_cmp(&b.1))
    });
    cands[0].1
}

/// Erwarteter Zielanfang für das Anfrage-Segment mit Anfang `s`.
fn expected_start(m: &Map, s: f64) -> Option<f64> {
    match m {
        Map::Offset(d) => Some(s + d),
        Map::Sections(segs) => {
            let mut best: Option<(f64, &Segment)> = None;
            for g in segs {
                let ov = (s + SEG_L).min(g.query_end) - s.max(g.query_start);
                if ov >= SEG_L / 2.0 && best.is_none_or(|(b, _)| ov > b) {
                    best = Some((ov, g));
                }
            }
            best.map(|(_, g)| g.query_start + g.offset + g.speed * (s - g.query_start))
        }
    }
}

struct Build {
    rows: Vec<ManifestRow>,
    sig: SerEval,
    xcl: SerEval,
    ps: Vec<P>,
}

fn build(
    data: &Data,
    corpus: &Corpus,
    rows: Vec<ManifestRow>,
    quant: bool,
    jobs: usize,
) -> Result<Build> {
    let refs: Vec<&ManifestRow> = rows.iter().collect();
    let sig = eval_series(data, corpus, &refs, Ser::Sig, quant, jobs)?;
    let xcl = eval_series(data, corpus, &refs, Ser::Xcl, quant, jobs)?;
    let mut ps = Vec::new();
    for (ri, row) in rows.iter().enumerate() {
        let clip_film = row
            .film
            .as_ref()
            .and_then(|f| FILMS.iter().position(|x| x == f));
        let x_any = xcl.clip_units[ri].len();
        for f in 0..FILMS.len() {
            let sp = &sig.recs[ri][f];
            let xp = &xcl.recs[ri][f];
            ensure!(sp.quality == QMIN && xp.quality == QMIN);
            let x_q = sorted_desc(xp.q_best.iter().map(|b| b.0).collect());
            let x0 = x_q.first().copied();
            ps.push(P {
                ri,
                film: f,
                label: sp.label,
                cat: row.transform.clone(),
                group: row.group.clone(),
                clip_film,
                s_q: sorted_desc(sp.q_best.iter().map(|b| b.0).collect()),
                s_t: sorted_desc(sp.t_best.clone()),
                s_n: sp.n_target,
                x_t: sorted_desc(xp.t_best.clone()),
                x_n: xp.n_target,
                x_q,
                x0,
                x_any,
                x_q50: xp.q_best.len(),
                g1: vec![None; GRID - CASC_LO],
            });
        }
    }
    let mut b = Build { rows, sig, xcl, ps };
    b.fill_g1(corpus, jobs)?;
    Ok(b)
}

impl Build {
    fn fill_g1(&mut self, corpus: &Corpus, jobs: usize) -> Result<()> {
        let idx: Vec<usize> = (0..self.ps.len()).collect();
        let this = &*self;
        let res = parallel_map(&idx, jobs, |_, &pi| -> Result<Vec<Option<G1>>> {
            let p = &this.ps[pi];
            let row = &this.rows[p.ri];
            let sp = &this.sig.recs[p.ri][p.film];
            let truth = row.truth();
            let xq: Vec<&Unit> = this.xcl.clip_units[p.ri]
                .iter()
                .filter(|u| u.q >= QMIN)
                .collect();
            let may_mask = row.film.is_none() || p.clip_film == Some(p.film);
            let wins: Vec<(f64, f64)> = corpus
                .holdouts
                .iter()
                .filter(|h| h.film == FILMS[p.film])
                .map(|h| (h.start - HOLDOUT_MARGIN, h.end + HOLDOUT_MARGIN))
                .collect();
            let xi: Vec<&Unit> = this.xcl.film_units[p.film]
                .iter()
                .filter(|u| {
                    u.q >= QMIN
                        && !(may_mask && wins.iter().any(|&(a, b)| u.time >= a && u.time <= b))
                })
                .collect();
            let times: Vec<f64> = sp.q_best.iter().map(|b| b.1).collect();
            let mut out = Vec::with_capacity(GRID - CASC_LO);
            for ti in CASC_LO..GRID {
                let thr = thr_of(ti);
                if best_share(&p.s_q, &p.s_t, p.s_n, thr) < SHARES[0] {
                    out.push(None);
                    continue;
                }
                let pairs: Vec<(f64, f64)> = sp
                    .pairs
                    .iter()
                    .filter(|x| x.2 >= thr)
                    .map(|x| (x.0, x.1))
                    .collect();
                out.push(Some(g1_of(p, &pairs, &times, &xq, &xi, truth.as_ref())?));
            }
            Ok(out)
        });
        for (p, r) in self.ps.iter_mut().zip(res) {
            p.g1 = r?;
        }
        Ok(())
    }
}

/// X für eine feste Abbildung: größter Kosinus je Anfrage-Segment zu den Indexsegmenten innerhalb `tau` um den
/// erwarteten Zielanfang, dann Maximum und Median über die Segmente.
fn eval_map(map: &Map, xq: &[&Unit], xi: &[&Unit], tau: f64, none_why: Why) -> G1v {
    let mut v = G1v {
        max: None,
        med: None,
        why: None,
    };
    if xq.is_empty() {
        v.why = Some(none_why);
        return v;
    }
    let expected: Vec<Option<f64>> = xq.iter().map(|u| expected_start(map, u.time)).collect();
    if expected.iter().all(|e| e.is_none()) {
        v.why = Some(Why::NoMap);
        return v;
    }
    let mut xs: Vec<f32> = Vec::new();
    for (u, e) in xq.iter().zip(&expected) {
        let Some(e) = e else { continue };
        let mut best: Option<f32> = None;
        for w in xi {
            if (w.time - e).abs() <= tau + 1e-9 {
                let d = dot(&u.v, &w.v);
                let d = if d < FLOOR { NEG } else { d };
                best = Some(best.map_or(d, |b| b.max(d)));
            }
        }
        if let Some(b) = best {
            xs.push(b);
        }
    }
    if xs.is_empty() {
        v.why = Some(Why::NoIdx);
    } else {
        v.max = xs.iter().copied().reduce(f32::max);
        v.med = Some(median_f32(&mut xs));
    }
    v
}

fn g1_of(
    p: &P,
    pairs: &[(f64, f64)],
    times: &[f64],
    xq: &[&Unit],
    xi: &[&Unit],
    truth: Option<&Truth>,
) -> Result<G1> {
    let none_why = if p.x_any == 0 {
        Why::Short
    } else {
        Why::Quality
    };
    if pairs.is_empty() {
        // Quelle 3: keine Ortung, Rückfall auf G0.
        let v = G1v {
            max: p.x0,
            med: p.x0,
            why: if p.x0.is_none() { Some(none_why) } else { None },
        };
        return Ok(G1 {
            src: 3,
            v: [v, v],
            fb: v,
            errs: Vec::new(),
        });
    }
    let segs = align_pairs(pairs, times, AlignConfig::default())?;
    let (src, map) = if segs.is_empty() {
        (2, Map::Offset(majority_offset(pairs)))
    } else {
        (1, Map::Sections(segs))
    };
    let mut errs = Vec::new();
    if let Some(t) = truth {
        for u in xq {
            if let Some(e) = expected_start(&map, u.time) {
                errs.push((e - t.target_time(u.time)).abs());
            }
        }
    }
    let v = [
        eval_map(&map, xq, xi, SEG_H / 2.0, none_why),
        eval_map(&map, xq, xi, SEG_H, none_why),
    ];
    // Erkundend: Rückfall auf den Mehrheitsversatz, wenn kein Segment im Abschnitt liegt.
    let fb = if v[0].why == Some(Why::NoMap) {
        eval_map(
            &Map::Offset(majority_offset(pairs)),
            xq,
            xi,
            SEG_H / 2.0,
            none_why,
        )
    } else {
        v[0]
    };
    Ok(G1 { src, v, fb, errs })
}

// ------------------------------------------------------------------------------------------------
// Regeln

#[derive(Clone, Copy, PartialEq, Eq)]
enum Var {
    G0,
    /// (Index tau, Median statt Maximum)
    G1(usize, bool),
    /// Erkundend: G1 mit Rückfall auf den Mehrheitsversatz.
    G1fb,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Abst {
    /// A1: durchlassen.
    Pass,
    /// A2: verwerfen.
    Drop,
    /// A3: SigLIP strenger (Anteil >= 0,3).
    Strict,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Combo {
    MinRank,
    Product,
    Logit,
}

#[derive(Clone)]
enum Rule {
    Sig {
        ti: usize,
        share: f64,
    },
    XAlone {
        ti: usize,
        share: f64,
    },
    Casc {
        ti: usize,
        share: f64,
        var: Var,
        xthr: f32,
        abst: Abst,
    },
    Comb {
        ti: usize,
        share: f64,
        kind: Combo,
        cut: f64,
        neg_s: Vec<f64>,
        neg_x: Vec<f64>,
        w: [f64; 3],
        mu: [f64; 2],
        sd: [f64; 2],
    },
}

#[derive(Clone, Copy)]
struct Pr {
    pos: bool,
    abst: Option<Why>,
}

fn sig_pos(p: &P, ti: usize, share: f64) -> (bool, f64) {
    let b = best_share(&p.s_q, &p.s_t, p.s_n, thr_of(ti));
    (b >= share, b)
}

fn x_of(p: &P, ti: usize, var: Var) -> (Option<f32>, Option<Why>) {
    match var {
        Var::G0 => (
            p.x0,
            p.x0.is_none().then_some(if p.x_any == 0 {
                Why::Short
            } else {
                Why::Quality
            }),
        ),
        Var::G1fb => match &p.g1[ti - CASC_LO] {
            Some(g) => (g.fb.max, g.fb.why),
            None => (None, Some(Why::NoMap)),
        },
        Var::G1(tau, med) => match &p.g1[ti - CASC_LO] {
            Some(g) => {
                let v = g.v[tau];
                (if med { v.med } else { v.max }, v.why)
            }
            None => (None, Some(Why::NoMap)),
        },
    }
}

fn cdf(sorted: &[f64], v: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted.partition_point(|&x| x < v) as f64 / sorted.len() as f64
}

fn sigmoid(z: f64) -> f64 {
    1.0 / (1.0 + (-z).exp())
}

fn predict(p: &P, rule: &Rule) -> Pr {
    match rule {
        Rule::Sig { ti, share } => Pr {
            pos: sig_pos(p, *ti, *share).0,
            abst: None,
        },
        Rule::XAlone { ti, share } => Pr {
            pos: best_share(&p.x_q, &p.x_t, p.x_n, thr_of(*ti)) >= *share,
            abst: None,
        },
        Rule::Casc {
            ti,
            share,
            var,
            xthr,
            abst,
        } => {
            let (cand, b) = sig_pos(p, *ti, *share);
            if !cand {
                return Pr {
                    pos: false,
                    abst: None,
                };
            }
            let (x, why) = x_of(p, *ti, *var);
            match x {
                Some(x) => Pr {
                    pos: x >= *xthr,
                    abst: None,
                },
                None => Pr {
                    pos: match abst {
                        Abst::Pass => true,
                        Abst::Drop => false,
                        Abst::Strict => b >= share.max(0.3),
                    },
                    abst: why,
                },
            }
        }
        Rule::Comb {
            ti,
            share,
            kind,
            cut,
            neg_s,
            neg_x,
            w,
            mu,
            sd,
        } => {
            let (cand, b) = sig_pos(p, *ti, *share);
            if !cand {
                return Pr {
                    pos: false,
                    abst: None,
                };
            }
            let (x, why) = x_of(p, *ti, Var::G1(0, false));
            match x {
                None => Pr {
                    pos: true,
                    abst: why,
                },
                Some(x) => {
                    let xf = f64::from(x);
                    let score = match kind {
                        Combo::MinRank => cdf(neg_s, b).min(cdf(neg_x, xf)),
                        Combo::Product => b * xf.max(0.0),
                        Combo::Logit => sigmoid(
                            w[0] + w[1] * (b - mu[0]) / sd[0]
                                + w[2] * (xf.max(0.0) - mu[1]) / sd[1],
                        ),
                    };
                    Pr {
                        pos: score >= *cut,
                        abst: None,
                    }
                }
            }
        }
    }
}

fn describe(rule: &Rule) -> (String, String) {
    match rule {
        Rule::Sig { ti, share } => (format!("{:.3} / {share}", thr_of(*ti)), "-".into()),
        Rule::XAlone { ti, share } => ("-".into(), format!("{:.3} / {share}", thr_of(*ti))),
        Rule::Casc {
            ti, share, xthr, ..
        } => (
            format!("{:.3} / {share}", thr_of(*ti)),
            if *xthr == NEG {
                "kein Filter".into()
            } else {
                format!("{xthr:.3}")
            },
        ),
        Rule::Comb { ti, share, cut, .. } => (
            format!("{:.3} / {share}", thr_of(*ti)),
            format!("Grenze {cut:.3}"),
        ),
    }
}

// ------------------------------------------------------------------------------------------------
// Kennzahlen

#[derive(Clone, Default)]
struct M {
    pos: usize,
    pos_hit: usize,
    cov: usize,
    cov_hit: usize,
    short: usize,
    short_hit: usize,
    cat: BTreeMap<String, (usize, usize)>,
    sf_n: usize,
    sf_hit: usize,
    sf_own_n: usize,
    sf_own_hit: usize,
    win: BTreeMap<String, bool>,
    neg_n: usize,
    neg_fp: usize,
    abst: BTreeMap<&'static str, usize>,
    abst_cat: BTreeMap<String, usize>,
    /// Positive Paare, die der Vergleichsfilter (SigLIP bei gleicher Schwelle) behält, die Regel aber streicht.
    lost: usize,
    lost_cat: BTreeMap<String, usize>,
}

impl M {
    fn add(&mut self, o: &M) {
        self.pos += o.pos;
        self.pos_hit += o.pos_hit;
        self.cov += o.cov;
        self.cov_hit += o.cov_hit;
        self.short += o.short;
        self.short_hit += o.short_hit;
        for (k, v) in &o.cat {
            let e = self.cat.entry(k.clone()).or_default();
            e.0 += v.0;
            e.1 += v.1;
        }
        self.sf_n += o.sf_n;
        self.sf_hit += o.sf_hit;
        self.sf_own_n += o.sf_own_n;
        self.sf_own_hit += o.sf_own_hit;
        for (k, v) in &o.win {
            let e = self.win.entry(k.clone()).or_default();
            *e |= *v;
        }
        self.neg_n += o.neg_n;
        self.neg_fp += o.neg_fp;
        for (k, v) in &o.abst {
            *self.abst.entry(k).or_default() += v;
        }
        for (k, v) in &o.abst_cat {
            *self.abst_cat.entry(k.clone()).or_default() += v;
        }
        self.lost += o.lost;
        for (k, v) in &o.lost_cat {
            *self.lost_cat.entry(k.clone()).or_default() += v;
        }
    }

    fn recall(&self) -> f64 {
        self.pos_hit as f64 / self.pos.max(1) as f64
    }

    fn windows_hit(&self) -> (usize, usize) {
        (self.win.values().filter(|v| **v).count(), self.win.len())
    }

    fn abst_total(&self) -> usize {
        self.abst.values().sum()
    }
}

fn metrics(ps: &[P], idx: &[usize], prs: &[Pr], base: Option<&[Pr]>) -> M {
    let mut m = M::default();
    for &i in idx {
        let p = &ps[i];
        let pr = prs[i];
        let own = p.clip_film == Some(p.film);
        if p.label {
            m.pos += 1;
            m.pos_hit += usize::from(pr.pos);
            let c = m.cat.entry(p.cat.clone()).or_default();
            c.0 += 1;
            c.1 += usize::from(pr.pos);
            if p.x_q50 > 0 {
                m.cov += 1;
                m.cov_hit += usize::from(pr.pos);
            }
            if p.x_any == 0 {
                m.short += 1;
                m.short_hit += usize::from(pr.pos);
            }
            if let Some(b) = base
                && b[i].pos
                && !pr.pos
            {
                m.lost += 1;
                *m.lost_cat.entry(p.cat.clone()).or_default() += 1;
            }
        } else if p.cat == SAMEFILM {
            m.sf_n += 1;
            m.sf_hit += usize::from(pr.pos);
            if own {
                m.sf_own_n += 1;
                m.sf_own_hit += usize::from(pr.pos);
                *m.win.entry(p.group.clone()).or_default() |= pr.pos;
            }
        } else {
            m.neg_n += 1;
            m.neg_fp += usize::from(pr.pos);
        }
        if let Some(w) = pr.abst {
            *m.abst.entry(w.label()).or_default() += 1;
            *m.abst_cat.entry(p.cat.clone()).or_default() += 1;
        }
    }
    m
}

fn predict_all(ps: &[P], rule: &Rule) -> Vec<Pr> {
    ps.iter().map(|p| predict(p, rule)).collect()
}

fn recall_on(ps: &[P], train: &[usize], rule: &Rule) -> f64 {
    let (mut n, mut h) = (0usize, 0usize);
    for &i in train {
        if ps[i].label {
            n += 1;
            h += usize::from(predict(&ps[i], rule).pos);
        }
    }
    h as f64 / n.max(1) as f64
}

// ------------------------------------------------------------------------------------------------
// Anpassung (nur auf Trainingspaaren)

fn thr_index(t: f32) -> usize {
    ((t - 0.5) / 0.005).round() as usize
}

fn ziel_a(obs: &[Vec<FrameObs>], rows: &BTreeSet<usize>) -> Option<usize> {
    let sel: Vec<FrameObs> = rows.iter().flat_map(|&r| obs[r].iter().cloned()).collect();
    let thrs: Vec<f32> = (0..GRID).map(thr_of).collect();
    let roc = sweep_frames(&sel, &thrs, QMIN);
    recommend(&roc, MAX_FPR).fpr_point.map(|r| thr_index(r.thr))
}

fn pick_x(ps: &[P], train: &[usize], base: &Rule, mk: impl Fn(f32) -> Rule) -> f32 {
    let rs = recall_on(ps, train, base);
    for i in (0..GRID).rev() {
        let x = thr_of(i);
        if recall_on(ps, train, &mk(x)) >= rs - RECALL_SLACK - 1e-9 {
            return x;
        }
    }
    NEG
}

fn solve3(a: [[f64; 3]; 3], b: [f64; 3]) -> [f64; 3] {
    let mut m = [[0f64; 4]; 3];
    for i in 0..3 {
        m[i][..3].copy_from_slice(&a[i]);
        m[i][3] = b[i];
    }
    for c in 0..3 {
        let piv = (c..3)
            .max_by(|&x, &y| m[x][c].abs().total_cmp(&m[y][c].abs()))
            .unwrap_or(c);
        m.swap(c, piv);
        let d = m[c][c];
        if d.abs() < 1e-12 {
            continue;
        }
        for x in m[c].iter_mut().skip(c) {
            *x /= d;
        }
        let pivot_row = m[c];
        for (r, row) in m.iter_mut().enumerate() {
            if r != c {
                let f = row[c];
                for (x, p) in row.iter_mut().zip(pivot_row.iter()).skip(c) {
                    *x -= f * p;
                }
            }
        }
    }
    [m[0][3], m[1][3], m[2][3]]
}

const LOGIT_LAMBDA: f64 = 1.0;
const LOGIT_ITERS: usize = 25;

/// Kombinationen (nur auf SigLIP-Kandidaten mit X, Rest wird durchgelassen); Grenze nach derselben Regel wie `pick_x`.
fn fit_combo(ps: &[P], train: &[usize], ti: usize, share: f64, kind: Combo, base: &Rule) -> Rule {
    let mut s_all = Vec::new();
    let mut x_all = Vec::new();
    let mut y_all = Vec::new();
    for &i in train {
        let p = &ps[i];
        let (cand, b) = sig_pos(p, ti, share);
        if !cand {
            continue;
        }
        if let (Some(x), _) = x_of(p, ti, Var::G1(0, false)) {
            s_all.push(b);
            x_all.push(f64::from(x).max(0.0));
            y_all.push(if p.label { 1.0 } else { 0.0 });
        }
    }
    let mut neg_s: Vec<f64> = Vec::new();
    let mut neg_x: Vec<f64> = Vec::new();
    for k in 0..y_all.len() {
        if y_all[k] == 0.0 {
            neg_s.push(s_all[k]);
            neg_x.push(x_all[k]);
        }
    }
    neg_s.sort_by(f64::total_cmp);
    neg_x.sort_by(f64::total_cmp);
    let n = s_all.len().max(1) as f64;
    let mu = [s_all.iter().sum::<f64>() / n, x_all.iter().sum::<f64>() / n];
    let sd = [
        (s_all.iter().map(|v| (v - mu[0]).powi(2)).sum::<f64>() / n)
            .sqrt()
            .max(1e-6),
        (x_all.iter().map(|v| (v - mu[1]).powi(2)).sum::<f64>() / n)
            .sqrt()
            .max(1e-6),
    ];
    let mut w = [0f64; 3];
    if kind == Combo::Logit && !s_all.is_empty() {
        for _ in 0..LOGIT_ITERS {
            let mut g = [0f64; 3];
            let mut h = [[0f64; 3]; 3];
            for k in 0..s_all.len() {
                let z = [1.0, (s_all[k] - mu[0]) / sd[0], (x_all[k] - mu[1]) / sd[1]];
                let pr = sigmoid(w[0] * z[0] + w[1] * z[1] + w[2] * z[2]);
                let wt = (pr * (1.0 - pr)).max(1e-6);
                for a in 0..3 {
                    g[a] += (y_all[k] - pr) * z[a];
                    for b in 0..3 {
                        h[a][b] += wt * z[a] * z[b];
                    }
                }
            }
            for a in 1..3 {
                g[a] -= LOGIT_LAMBDA * w[a];
                h[a][a] += LOGIT_LAMBDA;
            }
            h[0][0] += 1e-9;
            let d = solve3(h, g);
            for a in 0..3 {
                w[a] += d[a];
            }
        }
    }
    let mk = |cut: f64| Rule::Comb {
        ti,
        share,
        kind,
        cut,
        neg_s: neg_s.clone(),
        neg_x: neg_x.clone(),
        w,
        mu,
        sd,
    };
    let rs = recall_on(ps, train, base);
    for k in (0..=200).rev() {
        let cut = f64::from(k) * 0.005;
        if recall_on(ps, train, &mk(cut)) >= rs - RECALL_SLACK - 1e-9 {
            return mk(cut);
        }
    }
    mk(0.0)
}

/// Sortierschlüssel für R: kleiner ist besser (samefilm-Paare, -Recall, -Schwellenindex, -`min_share`-Index).
type RKey = (usize, f64, usize, usize);

/// Eine angepasste Regel samt Vergleichsregel (SigLIP bei gleicher Schwelle).
struct Named {
    name: String,
    rule: Rule,
    base: Option<String>,
}

/// Alle Regeln, nur aus `train` angepasst.
fn fit_all(b: &Build, train: &[usize]) -> Result<Vec<Named>> {
    let rows: BTreeSet<usize> = train.iter().map(|&i| b.ps[i].ri).collect();
    let ps = &b.ps;
    let ta = ziel_a(&b.sig.obs, &rows)
        .context("Ziel A (SigLIP) in der Trainingsmenge nicht erreicht")?;
    let tx = ziel_a(&b.xcl.obs, &rows)
        .context("Ziel A (X-CLIP) in der Trainingsmenge nicht erreicht")?;
    ensure!(
        ta >= CASC_LO,
        "Ziel A (SigLIP) {} unter dem Raster der Kaskade",
        thr_of(ta)
    );
    let mut out: Vec<Named> = Vec::new();
    let mut push = |name: &str, rule: Rule, base: Option<&str>| {
        out.push(Named {
            name: name.to_owned(),
            rule,
            base: base.map(str::to_owned),
        });
    };
    // Vergleichspunkte von SigLIP allein.
    push("sig_a01", Rule::Sig { ti: ta, share: 0.1 }, None);
    // Strengste Schwelle mit Recall >= 0,96 bei min_share 0,1.
    let t96 = (CASC_LO..GRID)
        .rev()
        .find(|&ti| recall_on(ps, train, &Rule::Sig { ti, share: 0.1 }) >= RECALL_GOAL)
        .context("kein SigLIP-Punkt mit Recall >= 0,96")?;
    push(
        "sig_op96",
        Rule::Sig {
            ti: t96,
            share: 0.1,
        },
        None,
    );
    // Referenz R: Recall >= 0,96, kleinste samefilm-Zahl über Schwelle und min_share.
    let mut r_best: Option<(RKey, usize, f64)> = None;
    for ti in CASC_LO..GRID {
        for (si, &share) in SHARES.iter().enumerate() {
            let rule = Rule::Sig { ti, share };
            let (mut pos, mut hit, mut sf) = (0usize, 0usize, 0usize);
            for &i in train {
                let p = &ps[i];
                let pr = predict(p, &rule).pos;
                if p.label {
                    pos += 1;
                    hit += usize::from(pr);
                } else if p.cat == SAMEFILM {
                    sf += usize::from(pr);
                }
            }
            let rc = hit as f64 / pos.max(1) as f64;
            if rc >= RECALL_GOAL {
                // Schlüssel: kleiner ist besser (samefilm, -Recall, -Schwelle, -min_share).
                let key: RKey = (sf, -rc, usize::MAX - ti, usize::MAX - si);
                let better = r_best
                    .as_ref()
                    .is_none_or(|(k, _, _)| key.partial_cmp(k) == Some(std::cmp::Ordering::Less));
                if better {
                    r_best = Some((key, ti, share));
                }
            }
        }
    }
    let (_, r_ti, r_share) = r_best.context("kein SigLIP-Punkt für R")?;
    push(
        "R",
        Rule::Sig {
            ti: r_ti,
            share: r_share,
        },
        None,
    );
    // X-CLIP allein bei Ziel A.
    push("xclip_a01", Rule::XAlone { ti: tx, share: 0.1 }, None);

    let casc = |ti: usize, share: f64, var: Var, abst: Abst, xthr: f32| Rule::Casc {
        ti,
        share,
        var,
        xthr,
        abst,
    };
    let x_for = |ti: usize, share: f64, var: Var| -> f32 {
        pick_x(ps, train, &Rule::Sig { ti, share }, |x| {
            casc(ti, share, var, Abst::Pass, x)
        })
    };
    let g1m = Var::G1(0, false);
    // Stufe A (Hauptstufe): SigLIP bei Ziel A, min_share 0,1.
    let xg0 = x_for(ta, 0.1, Var::G0);
    let xg1 = x_for(ta, 0.1, g1m);
    let xg1b = x_for(ta, 0.1, Var::G1(1, false));
    let xg1m = x_for(ta, 0.1, Var::G1(0, true));
    push(
        "casc_G0",
        casc(ta, 0.1, Var::G0, Abst::Pass, xg0),
        Some("sig_a01"),
    );
    push(
        "casc_G1t2",
        casc(ta, 0.1, g1m, Abst::Pass, xg1),
        Some("sig_a01"),
    );
    push(
        "casc_G1t4",
        casc(ta, 0.1, Var::G1(1, false), Abst::Pass, xg1b),
        Some("sig_a01"),
    );
    let xfb = x_for(ta, 0.1, Var::G1fb);
    push(
        "casc_G1fb",
        casc(ta, 0.1, Var::G1fb, Abst::Pass, xfb),
        Some("sig_a01"),
    );
    push(
        "casc_G1med",
        casc(ta, 0.1, Var::G1(0, true), Abst::Pass, xg1m),
        Some("sig_a01"),
    );
    push(
        "casc_G1t2_A2",
        casc(ta, 0.1, g1m, Abst::Drop, xg1),
        Some("sig_a01"),
    );
    push(
        "casc_G1t2_A3",
        casc(ta, 0.1, g1m, Abst::Strict, xg1),
        Some("sig_a01"),
    );
    for (kind, name) in [
        (Combo::MinRank, "comb_min"),
        (Combo::Product, "comb_prod"),
        (Combo::Logit, "comb_logit"),
    ] {
        let base = Rule::Sig { ti: ta, share: 0.1 };
        push(
            name,
            fit_combo(ps, train, ta, 0.1, kind, &base),
            Some("sig_a01"),
        );
    }
    // Erkundend: andere min_share bei Ziel A.
    for share in [0.05, 0.2, 0.3, 0.5] {
        let x = x_for(ta, share, g1m);
        let nb = format!("sig_a_s{share}");
        push(&nb, Rule::Sig { ti: ta, share }, None);
        push(
            &format!("casc_G1t2_s{share}"),
            casc(ta, share, g1m, Abst::Pass, x),
            Some(&nb),
        );
    }
    // Erkundend: SigLIP-Stufe am Punkt op96 und am Punkt R.
    let x96 = x_for(t96, 0.1, g1m);
    push(
        "casc_op96_G1t2",
        casc(t96, 0.1, g1m, Abst::Pass, x96),
        Some("sig_op96"),
    );
    let xr = x_for(r_ti, r_share, g1m);
    push(
        "casc_R_G1t2",
        casc(r_ti, r_share, g1m, Abst::Pass, xr),
        Some("R"),
    );
    let xr0 = x_for(r_ti, r_share, Var::G0);
    push(
        "casc_R_G0",
        casc(r_ti, r_share, Var::G0, Abst::Pass, xr0),
        Some("R"),
    );
    Ok(out)
}

// ------------------------------------------------------------------------------------------------
// Auswertung mit Leave-one-film-out

struct Res {
    /// Rege je Falte (0..3) und auf allen Daten.
    rules: Vec<Rule>,
    all_rule: Rule,
    folds: Vec<M>,
    oof: M,
    all: M,
    /// Entscheidung je Paar außerhalb der Falte (nicht synthetische Paare).
    oof_pos: Vec<bool>,
}

fn run_cascade(b: &Build) -> Result<BTreeMap<String, Res>> {
    let ps = &b.ps;
    let nf = FILMS.len();
    let mut tests: Vec<Vec<usize>> = Vec::new();
    let mut trains: Vec<Vec<usize>> = Vec::new();
    for f in 0..nf {
        trains.push(
            (0..ps.len())
                .filter(|&i| ps[i].clip_film.is_some_and(|g| g != f))
                .collect(),
        );
        tests.push(
            (0..ps.len())
                .filter(|&i| ps[i].clip_film.is_none_or(|g| g == f))
                .collect(),
        );
    }
    let all_train: Vec<usize> = (0..ps.len())
        .filter(|&i| ps[i].clip_film.is_some())
        .collect();
    let all_idx: Vec<usize> = (0..ps.len()).collect();
    let fold_fits: Vec<Vec<Named>> = trains
        .iter()
        .map(|t| fit_all(b, t))
        .collect::<Result<_>>()?;
    let all_fit = fit_all(b, &all_train)?;
    let mut res: BTreeMap<String, Res> = BTreeMap::new();
    for (k, a) in all_fit.iter().enumerate() {
        let mut rules = Vec::new();
        let mut folds = Vec::new();
        let mut oof = M::default();
        let mut oof_pos = vec![false; ps.len()];
        for f in 0..nf {
            let nm = &fold_fits[f][k];
            ensure!(nm.name == a.name);
            let prs = predict_all(ps, &nm.rule);
            let base_prs = a.base.as_ref().map(|bn| {
                let bi = fold_fits[f].iter().position(|x| &x.name == bn).unwrap_or(0);
                predict_all(ps, &fold_fits[f][bi].rule)
            });
            let m = metrics(ps, &tests[f], &prs, base_prs.as_deref());
            for &i in &tests[f] {
                if ps[i].clip_film.is_some() {
                    oof_pos[i] = prs[i].pos;
                }
            }
            oof.add(&m);
            folds.push(m);
            rules.push(nm.rule.clone());
        }
        let prs = predict_all(ps, &a.rule);
        let base_prs = a.base.as_ref().map(|bn| {
            let bi = all_fit.iter().position(|x| &x.name == bn).unwrap_or(0);
            predict_all(ps, &all_fit[bi].rule)
        });
        let all = metrics(ps, &all_idx, &prs, base_prs.as_deref());
        res.insert(
            a.name.clone(),
            Res {
                rules,
                all_rule: a.rule.clone(),
                folds,
                oof,
                all,
                oof_pos,
            },
        );
    }
    Ok(res)
}

// ------------------------------------------------------------------------------------------------
// Einzelreihen und Reproduktionsprüfung

fn pair_at(rows: &[PairRow], cat: &str, thr: f32, share: f64) -> Option<PairRow> {
    rows.iter()
        .find(|r| {
            r.category == cat && (r.thr - thr).abs() < 1e-6 && (r.min_share - share).abs() < 1e-9
        })
        .cloned()
}

fn row_at<'a>(rows: &'a [RocRow], cat: &str, thr: f32) -> Option<&'a RocRow> {
    rows.iter()
        .find(|r| r.category == cat && (r.thr - thr).abs() < 1e-6)
}

struct Single {
    thr_a: f32,
    sf_a: f64,
    recall_a: f64,
    recall_a_cov: f64,
    tpr_crop20: Option<f64>,
    op96: Option<(f32, f64)>,
    tpr_frame: f64,
    fpr_frame: f64,
}

fn single(ev: &SerEval) -> Result<Single> {
    let obs: Vec<FrameObs> = ev.obs.iter().flatten().cloned().collect();
    let pairs: Vec<PairRec> = ev.recs.iter().flatten().cloned().collect();
    let thrs: Vec<f32> = (0..GRID).map(thr_of).collect();
    let roc = sweep_frames(&obs, &thrs, QMIN);
    let thr_a = recommend(&roc, MAX_FPR)
        .fpr_point
        .context("Ziel A nicht erreicht")?
        .thr;
    let pr = sweep_pairs(&pairs, &thrs, &SHARES, QMIN);
    let cov: Vec<PairRec> = pairs
        .iter()
        .filter(|r| !(r.label && r.quality == QMIN && r.q_best.is_empty()))
        .cloned()
        .collect();
    let pr_cov = sweep_pairs(&cov, &thrs, &SHARES, QMIN);
    let sf = |rows: &[PairRow], t: f32| {
        pair_at(rows, SAMEFILM, t, 0.1).map_or(f64::NAN, |p| {
            p.c.fp as f64 / (p.c.fp + p.c.tn).max(1) as f64
        })
    };
    let mut op96 = None;
    for &t in thrs.iter().rev() {
        if let Some(p) = pair_at(&pr_cov, TOTAL, t, 0.1)
            && p.c.recall().is_some_and(|r| r >= RECALL_GOAL)
        {
            op96 = Some((t, sf(&pr_cov, t)));
            break;
        }
    }
    let tot = pair_at(&pr, TOTAL, thr_a, 0.1).context("Gesamtzeile")?;
    Ok(Single {
        thr_a,
        sf_a: sf(&pr, thr_a),
        recall_a: tot.c.recall().unwrap_or(f64::NAN),
        recall_a_cov: pair_at(&pr_cov, TOTAL, thr_a, 0.1)
            .and_then(|p| p.c.recall())
            .unwrap_or(f64::NAN),
        tpr_crop20: row_at(&roc, "crop20", thr_a).and_then(|r| r.tpr()),
        op96,
        tpr_frame: row_at(&roc, TOTAL, thr_a)
            .and_then(|r| r.tpr())
            .unwrap_or(f64::NAN),
        fpr_frame: row_at(&roc, TOTAL, thr_a)
            .and_then(|r| r.fpr_cross())
            .unwrap_or(f64::NAN),
    })
}

fn f3(x: f64) -> String {
    if x.is_nan() {
        "-".into()
    } else {
        format!("{x:.3}")
    }
}

// ------------------------------------------------------------------------------------------------
// Darstellung

fn rate(h: usize, n: usize) -> String {
    format!("{:.3} ({h}/{n})", h as f64 / n.max(1) as f64)
}

fn wil(k: usize, n: usize) -> String {
    let w = wilson(k, n, 1.96);
    format!(
        "{:.3} ({k}/{n}) [{:.3}; {:.3}]",
        k as f64 / n.max(1) as f64,
        w.0,
        w.1
    )
}

fn cat_rate(m: &M, c: &str) -> String {
    m.cat.get(c).map_or("-".into(), |(n, h)| format!("{h}/{n}"))
}

fn abst_text(m: &M) -> String {
    if m.abst.is_empty() {
        return "0".into();
    }
    let parts: Vec<String> = m.abst.iter().map(|(k, v)| format!("{v} {k}")).collect();
    format!("{} ({})", m.abst_total(), parts.join("; "))
}

fn main_header() -> &'static str {
    "| Verfahren | SigLIP: Schwelle / `min_share` | `x_threshold` | Recall alle | Recall mit Segment | `crop20` (von 16) | `samefilm` Paare (von 108) | Fenster mit Treffer (von 12) | FPR cross Clip [Wilson 95 %] | Enthaltungen |\n|---|---|---|---|---|---|---|---|---|---|\n"
}

fn fold_join(r: &Res, pick: usize) -> String {
    let v: Vec<String> = r
        .rules
        .iter()
        .map(|x| {
            let d = describe(x);
            if pick == 0 { d.0 } else { d.1 }
        })
        .collect();
    v.join(" ; ")
}

fn row_md(label: &str, r: &Res, m: &M, fold_desc: bool) -> String {
    let (sd, xd) = if fold_desc {
        (fold_join(r, 0), fold_join(r, 1))
    } else {
        describe(&r.all_rule)
    };
    let (wh, wn) = m.windows_hit();
    format!(
        "| {label} | {sd} | {xd} | {} | {} | {} | {} | {wh}/{wn} | {} | {} |\n",
        rate(m.pos_hit, m.pos),
        rate(m.cov_hit, m.cov),
        cat_rate(m, "crop20"),
        rate(m.sf_hit, m.sf_n),
        wil(m.neg_fp, m.neg_n),
        abst_text(m)
    )
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn quantile(v: &mut [f64], q: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(f64::total_cmp);
    let rank = ((q * v.len() as f64).ceil() as usize).clamp(1, v.len());
    v[rank - 1]
}

/// Zusammenfassung der Hauptvariante gegen die Bedingungen in 4.6, getrennt von den Tabellen.
struct Decision {
    text: String,
}

fn window_counts(b: &Build, oof: &[bool]) -> BTreeMap<String, (usize, usize)> {
    let mut w: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (i, p) in b.ps.iter().enumerate() {
        if p.cat == SAMEFILM && !p.label && p.clip_film.is_some() {
            let e = w.entry(p.group.clone()).or_default();
            e.0 += 1;
            e.1 += usize::from(oof[i]);
        }
    }
    w
}

fn group_counts(b: &Build, oof: &[bool]) -> BTreeMap<String, (usize, usize)> {
    let mut w: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (i, p) in b.ps.iter().enumerate() {
        if p.label {
            let e = w.entry(p.group.clone()).or_default();
            e.0 += 1;
            e.1 += usize::from(oof[i]);
        }
    }
    w
}

fn decide(b: &Build, res: &BTreeMap<String, Res>, name: &str) -> Result<Decision> {
    let main = &res[name];
    let is_main = name == "casc_G1t2";
    let r = &res["R"];
    let sa = &res["sig_a01"];
    let s96 = &res["sig_op96"];
    let g0 = &res["casc_G0"];
    let mut t = String::new();
    let tol = 1e-9;
    // 4.6 Punkt 2.
    let (m_sf, r_sf, a_sf, s96_sf) = (main.oof.sf_hit, r.oof.sf_hit, sa.oof.sf_hit, s96.oof.sf_hit);
    let half_r = (m_sf * 2 <= r_sf) && main.oof.recall() >= RECALL_GOAL - tol;
    let _ = writeln!(
        t,
        "- Punkt 2 (samefilm bei Recall >= 0,96 höchstens die Hälfte von R): Kaskade ({name}) {} Paare (Recall {}), R {} Paare (Recall {}); Hälfte von R = {:.1}. Zusätzlich gegen SigLIP bei Ziel A / 0,1: {} Paare, gegen `sig_op96` (Standardpunkt 0,1): {} Paare. **{}**",
        m_sf,
        f3(main.oof.recall()),
        r_sf,
        f3(r.oof.recall()),
        r_sf as f64 / 2.0,
        a_sf,
        s96_sf,
        if half_r { "erfüllt" } else { "nicht erfüllt" }
    );
    // Punkt 3.
    let lost = main.oof.lost;
    let loss_ok = lost as f64 / main.oof.pos.max(1) as f64 <= 0.02 + tol;
    let _ = writeln!(
        t,
        "- Punkt 3 (Recall-Verlust gegen SigLIP bei gleicher Schwelle höchstens 0,02): verloren {} von {} Positiven = {:.4} (je Falte {:?}). **{}**",
        lost,
        main.oof.pos,
        lost as f64 / main.oof.pos.max(1) as f64,
        main.folds.iter().map(|m| m.lost).collect::<Vec<_>>(),
        if loss_ok {
            "erfüllt"
        } else {
            "nicht erfüllt"
        }
    );
    // Punkt 4.
    let c20 = main.oof.lost_cat.get("crop20").copied().unwrap_or(0);
    let c10 = main.oof.lost_cat.get("crop10").copied().unwrap_or(0);
    let _ = writeln!(
        t,
        "- Punkt 4 (`crop20` verliert höchstens 2 von 16 Basisclips): verloren {c20} (`crop10`: {c10}). **{}**",
        if c20 <= 2 {
            "erfüllt"
        } else {
            "nicht erfüllt"
        }
    );
    // Punkt 5: Falten und Ein-Fenster-weg.
    let mut better_folds = 0;
    let mut fold_txt = Vec::new();
    for (f, name) in FILMS.iter().enumerate() {
        let (a, bb) = (main.folds[f].sf_hit, r.folds[f].sf_hit);
        if a < bb {
            better_folds += 1;
        }
        fold_txt.push(format!("{name}: Kaskade {a}, R {bb}"));
    }
    let wm = window_counts(b, &main.oof_pos);
    let wr = window_counts(b, &r.oof_pos);
    let keys: Vec<String> = wm.keys().cloned().collect();
    let crit = |rm: &[&String]| -> bool {
        let (mut a, mut c) = (0, 0);
        for k in keys.iter().filter(|k| !rm.contains(k)) {
            a += wm[k].1;
            c += wr[k].1;
        }
        a * 2 <= c
    };
    let single_ok = keys.iter().filter(|k| crit(&[k])).count();
    let mut pair_ok = 0;
    let mut pair_n = 0;
    for i in 0..keys.len() {
        for j in i + 1..keys.len() {
            pair_n += 1;
            if crit(&[&keys[i], &keys[j]]) {
                pair_ok += 1;
            }
        }
    }
    let all_ok = crit(&[]);
    let lowo_ok = all_ok && single_ok == keys.len() && pair_ok == pair_n;
    let _ = writeln!(
        t,
        "- Punkt 5 (Filmfalten, Ein-Fenster-weg): Falten mit weniger samefilm-Paaren als R: {better_folds} von 3 ({}); Halbierungsbedingung ohne ein Fenster erfüllt in {single_ok} von {} Fällen, ohne zwei Fenster in {pair_ok} von {pair_n}, ohne Entfernung {}. **{}**",
        fold_txt.join("; "),
        keys.len(),
        if all_ok { "erfüllt" } else { "nicht erfüllt" },
        if better_folds >= 2 && lowo_ok {
            "erfüllt"
        } else {
            "nicht erfüllt"
        }
    );
    if !is_main {
        let go = half_r && loss_ok && c20 <= 2 && better_folds >= 2 && lowo_ok;
        let _ = writeln!(
            t,
            "\n**Erkundend, ohne Gewicht für die Entscheidung ({name}): {}**",
            if go {
                "kein Abbruchkriterium 2 bis 5 erfüllt"
            } else {
                "mindestens ein Abbruchkriterium 2 bis 5 erfüllt"
            }
        );
        return Ok(Decision { text: t });
    }
    // H-A': G1 gegen G0.
    let mut a_folds = 0;
    let mut ap_txt = Vec::new();
    for (f, name) in FILMS.iter().enumerate() {
        let (a, bb) = (g0.folds[f].sf_hit, main.folds[f].sf_hit);
        if a >= bb + 3 {
            a_folds += 1;
        }
        ap_txt.push(format!("{name}: G0 {a}, G1 {bb}"));
    }
    let _ = writeln!(
        t,
        "- H-A' (G1 mindestens 3 Paare weniger als G0 in mindestens 2 von 3 Falten): {} ({a_folds} Falten); Recall G0 {}, G1 {}. Gesamt: G0 {} Paare, G1 {} Paare. **{}**",
        ap_txt.join("; "),
        f3(g0.oof.recall()),
        f3(main.oof.recall()),
        g0.oof.sf_hit,
        main.oof.sf_hit,
        if a_folds >= 2 {
            "bestätigt"
        } else {
            "nicht bestätigt"
        }
    );
    // H-B.
    for name in ["comb_min", "comb_prod", "comb_logit"] {
        let c = &res[name];
        let mut nf = 0;
        let mut txt = Vec::new();
        for (f, fname) in FILMS.iter().enumerate() {
            let (a, bb) = (main.folds[f].sf_hit, c.folds[f].sf_hit);
            if a >= bb + 3 {
                nf += 1;
            }
            txt.push(format!("{fname}: Filter {a}, Kombination {bb}"));
        }
        let fpr_ok = (c.oof.neg_fp as f64 / c.oof.neg_n.max(1) as f64)
            <= (main.oof.neg_fp as f64 / main.oof.neg_n.max(1) as f64) + tol;
        let _ = writeln!(
            t,
            "- H-B {name} (mindestens 3 Paare weniger als der Filter in mindestens 2 von 3 Falten, FPR cross nicht höher): {} ({nf} Falten), FPR cross nicht höher: {}. **{}**",
            txt.join("; "),
            if fpr_ok { "ja" } else { "nein" },
            if nf >= 2 && fpr_ok {
                "bestätigt"
            } else {
                "nicht bestätigt"
            }
        );
    }
    // H-D.
    let _ = writeln!(
        t,
        "- H-D (Recall der Clips ohne Segment gleich SigLIP allein): Hauptvariante {}/{} gegen SigLIP {}/{} der Positiven ohne Segment.",
        main.oof.short_hit, main.oof.short, sa.oof.short_hit, sa.oof.short
    );
    // Gesamtaussage.
    let go = half_r && loss_ok && c20 <= 2 && better_folds >= 2 && lowo_ok;
    let _ = writeln!(
        t,
        "\n**Ergebnis nach 4.6 (Hauptvariante, außerhalb der Falte): {}**",
        if go {
            "kein Abbruchkriterium 2 bis 5 erfüllt, weiterverfolgen (Stufe 1)"
        } else {
            "mindestens ein Abbruchkriterium erfüllt, Plan beenden"
        }
    );
    Ok(Decision { text: t })
}

fn bootstrap(b: &Build, res: &BTreeMap<String, Res>, a: &str, bname: &str, seed: u64) -> String {
    let (ra, rb) = (&res[a], &res[bname]);
    let wa = window_counts(b, &ra.oof_pos);
    let wb = window_counts(b, &rb.oof_pos);
    let keys: Vec<&String> = wa.keys().collect();
    let ga = group_counts(b, &ra.oof_pos);
    let gb = group_counts(b, &rb.oof_pos);
    let gkeys: Vec<&String> = ga.keys().collect();
    let mut rng = Rng(seed);
    let (mut d_sf, mut d_rc) = (Vec::new(), Vec::new());
    for _ in 0..2000 {
        let (mut na, mut ha, mut hb) = (0usize, 0usize, 0usize);
        for _ in 0..keys.len() {
            let k = keys[rng.below(keys.len())];
            na += wa[k].0;
            ha += wa[k].1;
            hb += wb[k].1;
        }
        d_sf.push((ha as f64 - hb as f64) / na.max(1) as f64);
        let (mut np, mut pa, mut pb) = (0usize, 0usize, 0usize);
        for _ in 0..gkeys.len() {
            let k = gkeys[rng.below(gkeys.len())];
            np += ga[k].0;
            pa += ga[k].1;
            pb += gb[k].1;
        }
        d_rc.push((pa as f64 - pb as f64) / np.max(1) as f64);
    }
    let neg = d_sf.iter().filter(|&&x| x < 0.0).count() as f64 / d_sf.len() as f64;
    let (sf_lo, sf_hi) = (
        quantile(&mut d_sf.clone(), 0.025),
        quantile(&mut d_sf.clone(), 0.975),
    );
    let (rc_lo, rc_hi) = (
        quantile(&mut d_rc.clone(), 0.025),
        quantile(&mut d_rc.clone(), 0.975),
    );
    format!(
        "| {a} minus {bname} | {} | [{:.3}; {:.3}] | {:.3} | {} | [{:.3}; {:.3}] |\n",
        f3((ra.oof.sf_hit as f64 - rb.oof.sf_hit as f64) / ra.oof.sf_n.max(1) as f64),
        sf_lo,
        sf_hi,
        neg,
        f3(ra.oof.recall() - rb.oof.recall()),
        rc_lo,
        rc_hi
    )
}

fn quant_row(v: &mut [f64]) -> String {
    if v.is_empty() {
        return "-".into();
    }
    format!(
        "{:.3} / {:.3} / {:.3} / {:.3} / {:.3}",
        quantile(v, 0.05),
        quantile(v, 0.25),
        quantile(v, 0.5),
        quantile(v, 0.75),
        quantile(v, 0.95)
    )
}

fn x_distribution(b: &Build, res: &BTreeMap<String, Res>) -> String {
    let ta = match &res["sig_a01"].all_rule {
        Rule::Sig { ti, .. } => *ti,
        _ => 0,
    };
    let mut out = format!(
        "Kandidaten: SigLIP-Treffer bei {:.3} und `min_share` 0,1 (Anpassung auf allen Daten). Quantile 5 / 25 / 50 / 75 / 95 %; Zahl in Klammern. `-inf` (kein Treffer über 0,5) steht ganz unten.\n\n| Menge | G0 (alle Paare) | G0 (Kandidaten) | G1 tau = H/2 (Kandidaten) | G1 tau = H (Kandidaten) |\n|---|---|---|---|---|\n",
        thr_of(ta)
    );
    type Sel = (&'static str, fn(&P) -> bool);
    let sets: [Sel; 4] = [
        ("Positive (Kopie im Quellfilm)", |p| p.label),
        ("`samefilm`, eigener Film", |p| {
            p.cat == SAMEFILM && p.clip_film == Some(p.film)
        }),
        ("`samefilm`, fremder Film", |p| {
            p.cat == SAMEFILM && p.clip_film != Some(p.film)
        }),
        (
            "Fremdpaare (Positive und synthetisch gegen andere Filme)",
            |p| !p.label && p.cat != SAMEFILM,
        ),
    ];
    for (name, sel) in sets {
        let mut cols: Vec<Vec<f64>> = vec![Vec::new(); 4];
        for p in b.ps.iter().filter(|p| sel(p)) {
            if let Some(x) = p.x0 {
                cols[0].push(f64::from(x));
            }
            let (cand, _) = sig_pos(p, ta, 0.1);
            if !cand {
                continue;
            }
            if let Some(x) = p.x0 {
                cols[1].push(f64::from(x));
            }
            for (k, tau) in [0usize, 1].into_iter().enumerate() {
                if let (Some(x), _) = x_of(p, ta, Var::G1(tau, false)) {
                    cols[2 + k].push(f64::from(x));
                }
            }
        }
        let cells: Vec<String> = cols
            .iter_mut()
            .map(|c| format!("{} ({})", quant_row(c), c.len()))
            .collect();
        let _ = writeln!(out, "| {name} | {} |", cells.join(" | "));
    }
    out
}

fn localisation(b: &Build, res: &BTreeMap<String, Res>) -> String {
    let ta = match &res["sig_a01"].all_rule {
        Rule::Sig { ti, .. } => *ti,
        _ => 0,
    };
    let mut out = String::new();
    let mut by: BTreeMap<&str, [usize; 4]> = BTreeMap::new();
    let mut errs: Vec<f64> = Vec::new();
    for p in &b.ps {
        let (cand, _) = sig_pos(p, ta, 0.1);
        if !cand {
            continue;
        }
        let Some(g) = &p.g1[ta - CASC_LO] else {
            continue;
        };
        let kind = if p.label {
            "Positive"
        } else if p.cat == SAMEFILM {
            "samefilm"
        } else {
            "Fremd"
        };
        by.entry(kind).or_default()[g.src as usize] += 1;
        if p.label {
            errs.extend(&g.errs);
        }
    }
    let _ = writeln!(
        out,
        "Kandidaten bei SigLIP-Schwelle {:.3}, `min_share` 0,1 (alle Daten). Quelle 1 = Alignment-Abschnitte, 2 = Mehrheitsversatz, 3 = keine Ortung.\n\n| Menge | Quelle 1 | Quelle 2 | Quelle 3 |\n|---|---|---|---|",
        thr_of(ta)
    );
    for (k, v) in &by {
        let _ = writeln!(out, "| {k} | {} | {} | {} |", v[1], v[2], v[3]);
    }
    let n = errs.len();
    let within2 = errs.iter().filter(|&&e| e <= 2.0).count();
    let _ = writeln!(
        out,
        "\nFehler des übergebenen Versatzes gegen die Wahrheit je abgebildetem Anfrage-Segment der positiven Kandidaten (s): n = {n}, Median {}, 95 % {}, Anteil <= 2 s (tau = H/2): {}.",
        f3(quantile(&mut errs.clone(), 0.5)),
        f3(quantile(&mut errs.clone(), 0.95)),
        f3(within2 as f64 / n.max(1) as f64)
    );
    out
}

// ------------------------------------------------------------------------------------------------
// Prüfung der Framezeiten (4.2)

fn frame_check(data: &Data) -> String {
    let mut total = 0usize;
    let mut equal = 0usize;
    let mut worst = 0f64;
    let mut videos = 0usize;
    let check = |recs: &[Rec], total: &mut usize, equal: &mut usize, worst: &mut f64| {
        let mut f: Vec<f64> = recs
            .iter()
            .filter(|r| r.kind == b'F')
            .map(|r| r.times[0])
            .collect();
        f.sort_by(f64::total_cmp);
        for r in recs
            .iter()
            .filter(|r| r.kind == b'X' && r.l == SEG_L && r.h == SEG_H)
        {
            *total += 1;
            let mut all = true;
            for &t in &r.times {
                let k = f.partition_point(|&x| x < t);
                let d = [k.checked_sub(1), Some(k)]
                    .into_iter()
                    .flatten()
                    .filter_map(|i| f.get(i))
                    .map(|x| (x - t).abs())
                    .fold(f64::INFINITY, f64::min);
                *worst = worst.max(d);
                if d > 1e-9 {
                    all = false;
                }
            }
            *equal += usize::from(all);
        }
    };
    for r in data.films.values() {
        videos += 1;
        check(r, &mut total, &mut equal, &mut worst);
    }
    for r in data.clips.values() {
        videos += 1;
        check(r, &mut total, &mut equal, &mut worst);
    }
    format!(
        "{videos} Videos (3 Filme, {} Clips), {total} X-CLIP-Segmente (8, 4); bei {equal} stimmen alle 8 Framezeiten mit Zeiten von SigLIP-Frames desselben Videos überein (Abstand höchstens 1e-9 s); größter Abstand überhaupt {worst:.2e} s.",
        videos - 3
    )
}

// ------------------------------------------------------------------------------------------------

// Ablauf

struct Pub {
    thr_a: &'static str,
    sf_a: &'static str,
    op96_thr: &'static str,
    op96_sf: &'static str,
    recall_a: Option<&'static str>,
    recall_cov: Option<&'static str>,
    tpr_crop20: Option<&'static str>,
    tpr_frame: &'static str,
    fpr_frame: &'static str,
}

fn repro_md(title: &str, s: &Single, publ: &Pub, label: &str, out: &mut String) -> bool {
    let mut ok = true;
    let mut row = |what: &str, p: &str, got: String| {
        let same = p == got;
        ok &= same;
        let _ = writeln!(
            out,
            "| {label} | {what} | {p} | {got} | {} |",
            if same { "ja" } else { "NEIN" }
        );
    };
    let _ = title;
    row("Ziel A (Schwelle)", publ.thr_a, f3(f64::from(s.thr_a)));
    row(
        "`samefilm` bei Ziel A, `min_share` 0,1",
        publ.sf_a,
        f3(s.sf_a),
    );
    row(
        "Schwelle bei Recall >= 0,96 (nur Clips mit Einheit)",
        publ.op96_thr,
        s.op96.map_or("-".into(), |o| f3(f64::from(o.0))),
    );
    row(
        "`samefilm` bei Recall >= 0,96",
        publ.op96_sf,
        s.op96.map_or("-".into(), |o| f3(o.1)),
    );
    row(
        "TPR Frame/Segment bei Ziel A (alle Positiven)",
        publ.tpr_frame,
        f3(s.tpr_frame),
    );
    row(
        "FPR cross Frame/Segment bei Ziel A",
        publ.fpr_frame,
        format!("{:.2e}", s.fpr_frame),
    );
    if let Some(p) = publ.recall_a {
        row("Clip-Recall bei Ziel A (alle Positiven)", p, f3(s.recall_a));
    }
    if let Some(p) = publ.recall_cov {
        row(
            "Clip-Recall bei Ziel A (nur Clips mit Segment)",
            p,
            f3(s.recall_a_cov),
        );
    }
    if let Some(p) = publ.tpr_crop20 {
        row(
            "TPR `crop20` bei Ziel A (Frame/Segment)",
            p,
            f3(s.tpr_crop20.unwrap_or(f64::NAN)),
        );
    }
    ok
}

fn owned_rows(data: &Data, corpus: &Corpus, subset: Option<&HashSet<String>>) -> Vec<ManifestRow> {
    all_rows(corpus)
        .into_iter()
        .filter(|r| data.clips.contains_key(&r.clip))
        .filter(|r| subset.is_none_or(|s| s.contains(&r.clip)))
        .cloned()
        .collect()
}

fn compact(res: &BTreeMap<String, Res>, names: &[(&str, &str)]) -> String {
    let mut t = String::from(main_header());
    for (n, label) in names {
        t.push_str(&row_md(label, &res[*n], &res[*n].oof, true));
    }
    t
}

fn shell(cmd: &str) -> String {
    std::process::Command::new(cmd)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

const LABELS: [(&str, &str); 20] = [
    ("sig_a01", "SigLIP allein, Ziel A, `min_share` 0,1"),
    (
        "sig_op96",
        "SigLIP allein, strengste Schwelle mit Recall >= 0,96, `min_share` 0,1",
    ),
    (
        "R",
        "**SigLIP allein, bester Punkt über Schwelle und `min_share` (Referenz R)**",
    ),
    ("xclip_a01", "X-CLIP (8, 4) allein, Ziel A, `min_share` 0,1"),
    ("casc_G0", "Kaskade G0 (ohne Ortung), A1"),
    ("casc_G1t2", "**Kaskade G1, A1, tau = H/2 (Hauptvariante)**"),
    ("casc_G1t4", "Kaskade G1, A1, tau = H"),
    (
        "casc_G1med",
        "Kaskade G1, A1, tau = H/2, Median statt Maximum",
    ),
    (
        "casc_G1fb",
        "erkundend: Kaskade G1 mit Rückfall auf Mehrheitsversatz bei fehlender Abbildung",
    ),
    ("casc_G1t2_A2", "Kaskade G1, A2 (Enthaltung verwerfen)"),
    (
        "casc_G1t2_A3",
        "Kaskade G1, A3 (Enthaltung nur bei Anteil >= 0,3)",
    ),
    ("comb_min", "Kombination Minimum der Rangwerte"),
    ("comb_prod", "Kombination Produkt S mal X"),
    ("comb_logit", "Kombination logistisch"),
    ("casc_G1t2_s0.05", "erkundend: Kaskade G1, `min_share` 0,05"),
    ("casc_G1t2_s0.2", "erkundend: Kaskade G1, `min_share` 0,2"),
    ("casc_G1t2_s0.3", "erkundend: Kaskade G1, `min_share` 0,3"),
    ("casc_G1t2_s0.5", "erkundend: Kaskade G1, `min_share` 0,5"),
    (
        "casc_op96_G1t2",
        "erkundend: Kaskade G1 auf dem Punkt `sig_op96`",
    ),
    ("casc_R_G1t2", "erkundend: Kaskade G1 auf dem Punkt R"),
];

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    ensure!(
        args.len() == 4 || args.len() == 5,
        "kaskade <korpus> <vektorordner> <pdq-filmindex.idx> <ausgabeordner> [<teilmenge.txt>]"
    );
    let corpus = Corpus::load(Path::new(&args[0]))?;
    let out = PathBuf::from(&args[3]);
    std::fs::create_dir_all(&out)?;
    let jobs = 2;
    let subset: Option<HashSet<String>> = match args.get(4) {
        Some(p) => Some(
            std::fs::read_to_string(p)?
                .lines()
                .map(|l| l.trim().to_owned())
                .filter(|l| !l.is_empty())
                .collect(),
        ),
        None => None,
    };
    let data = load_data(
        &corpus,
        Path::new(&args[1]),
        Path::new(&args[2]),
        &out,
        jobs,
    )?;
    let mut md = String::new();
    let _ = writeln!(
        md,
        "# Stufe 0: Auswertung der Kaskade (Rohbericht)\n\nDatum {}, Last `{}`.\n",
        shell("date"),
        shell("uptime")
    );
    // Framezeiten.
    let _ = writeln!(md, "## Framezeiten (Plan 4.2)\n\n{}\n", frame_check(&data));

    // Reproduktion.
    let mut all_ok = true;
    let mut repro = String::from(
        "| Reihe | Größe | veröffentlicht | gemessen | gleich |\n|---|---|---|---|---|\n",
    );
    let b202 = build(
        &data,
        &corpus,
        owned_rows(&data, &corpus, None),
        false,
        jobs,
    )?;
    let (s202, x202) = (single(&b202.sig)?, single(&b202.xcl)?);
    all_ok &= repro_md(
        "202",
        &s202,
        &Pub {
            thr_a: "0.870",
            sf_a: "0.250",
            op96_thr: "0.910",
            op96_sf: "0.176",
            recall_a: Some("0.994"),
            recall_cov: None,
            tpr_crop20: None,
            tpr_frame: "0.886",
            fpr_frame: "7.39e-4",
        },
        "SigLIP, 202 Clips",
        &mut repro,
    );
    all_ok &= repro_md(
        "202",
        &x202,
        &Pub {
            thr_a: "0.875",
            sf_a: "0.083",
            op96_thr: "0.880",
            op96_sf: "0.056",
            recall_a: None,
            recall_cov: None,
            tpr_crop20: None,
            tpr_frame: "0.812",
            fpr_frame: "0.00e0",
        },
        "X-CLIP (8, 4), 202 Clips",
        &mut repro,
    );
    let sub: Option<HashSet<String>> = subset.clone();
    let b138 = match &sub {
        Some(s) => Some(build(
            &data,
            &corpus,
            owned_rows(&data, &corpus, Some(s)),
            false,
            jobs,
        )?),
        None => None,
    };
    if let Some(b) = &b138 {
        let (s, x) = (single(&b.sig)?, single(&b.xcl)?);
        all_ok &= repro_md(
            "138",
            &s,
            &Pub {
                thr_a: "0.895",
                sf_a: "0.241",
                op96_thr: "0.910",
                op96_sf: "0.176",
                recall_a: Some("0.979"),
                recall_cov: Some("0.979"),
                tpr_crop20: Some("0.846"),
                tpr_frame: "0.824",
                fpr_frame: "0.00e0",
            },
            "SigLIP, 138 Clips",
            &mut repro,
        );
        all_ok &= repro_md(
            "138",
            &x,
            &Pub {
                thr_a: "0.875",
                sf_a: "0.083",
                op96_thr: "0.885",
                op96_sf: "0.056",
                recall_a: Some("0.719"),
                recall_cov: Some("0.986"),
                tpr_crop20: Some("0.583"),
                tpr_frame: "0.804",
                fpr_frame: "0.00e0",
            },
            "X-CLIP (8, 4), 138 Clips",
            &mut repro,
        );
    }
    let _ = writeln!(
        md,
        "## Tabelle 1: Reproduktionsprüfung\n\n{repro}\nErgebnis: **{}**\n",
        if all_ok {
            "bestanden, alle Werte gleich"
        } else {
            "NICHT bestanden"
        }
    );
    if !all_ok {
        std::fs::write(out.join("bericht.md"), &md)?;
        println!("{md}");
        bail!("Reproduktionsprüfung nicht bestanden; keine Kaskadenzahlen");
    }

    // Kaskade, volle Menge.
    let res = run_cascade(&b202)?;
    let dec = decide(&b202, &res, "casc_G1t2")?;
    let _ = writeln!(
        md,
        "## Tabelle 2: Hauptergebnis außerhalb der Falte (LOFO, 202 Clips)\n\n`SigLIP: Schwelle / min_share` und `x_threshold` stehen je Falte (Testfilm in der Reihenfolge {}). FPR cross zählt je Falte die synthetischen Clips (18 Paare) mit.\n",
        FILMS.join(", ")
    );
    md.push_str(main_header());
    for (n, l) in LABELS {
        md.push_str(&row_md(l, &res[n], &res[n].oof, true));
    }
    let _ = writeln!(
        md,
        "\n### Tabelle 2b: dieselben Verfahren, Anpassung auf allen Daten (Überanpassungsabstand)\n"
    );
    md.push_str(main_header());
    for (n, l) in LABELS {
        md.push_str(&row_md(l, &res[n], &res[n].all, false));
    }
    // Falten.
    let _ = writeln!(md, "\n## Tabelle 3: je Falte (Testfilm)\n");
    md.push_str(
        "| Testfilm | Verfahren | Recall alle | `crop20` | `samefilm` Paare (von 36) | Fenster mit Treffer (von 4) | verloren gegen SigLIP gleicher Schwelle |\n|---|---|---|---|---|---|---|\n",
    );
    for (f, film) in FILMS.iter().enumerate() {
        for n in ["sig_a01", "sig_op96", "R", "casc_G0", "casc_G1t2"] {
            let m = &res[n].folds[f];
            let (wh, wn) = m.windows_hit();
            let _ = writeln!(
                md,
                "| {film} | {n} | {} | {} | {} | {wh}/{wn} | {} |",
                rate(m.pos_hit, m.pos),
                cat_rate(m, "crop20"),
                rate(m.sf_hit, m.sf_n),
                m.lost
            );
        }
    }
    // Fenster.
    let _ = writeln!(
        md,
        "\n## Tabelle 4: Fenster (je 9 Paare, außerhalb der Falte) und Ein-Fenster-weg\n"
    );
    md.push_str("| Fenster | sig_a01 | sig_op96 | R | G0 | G1 (Hauptvariante) |\n|---|---|---|---|---|---|\n");
    let wn: Vec<BTreeMap<String, (usize, usize)>> =
        ["sig_a01", "sig_op96", "R", "casc_G0", "casc_G1t2"]
            .iter()
            .map(|n| window_counts(&b202, &res[*n].oof_pos))
            .collect();
    for k in wn[0].keys() {
        let _ = writeln!(
            md,
            "| {k} | {} | {} | {} | {} | {} |",
            wn[0][k].1, wn[1][k].1, wn[2][k].1, wn[3][k].1, wn[4][k].1
        );
    }
    // Kategorien.
    let _ = writeln!(
        md,
        "\n## Tabelle 5: Clip-Recall je Kategorie (außerhalb der Falte, Treffer/Clips)\n"
    );
    let cats = [
        "copy", "eq", "pal", "crop10", "scale50", "crop20", "crf35", "hflip", "logo", "combo_b",
    ];
    let names5 = ["sig_a01", "R", "xclip_a01", "casc_G0", "casc_G1t2"];
    let _ = writeln!(
        md,
        "| Kategorie | {} |\n|---|{}|",
        names5.join(" | "),
        "---|".repeat(names5.len())
    );
    for c in cats {
        let cells: Vec<String> = names5.iter().map(|n| cat_rate(&res[*n].oof, c)).collect();
        let _ = writeln!(md, "| {c} | {} |", cells.join(" | "));
    }
    let _ = writeln!(
        md,
        "\nVerlust der Hauptvariante gegen SigLIP bei gleicher Schwelle je Kategorie (Clips): {:?}",
        res["casc_G1t2"].oof.lost_cat
    );
    let _ = writeln!(
        md,
        "\n## Tabelle 6: Verteilung von X\n\n{}",
        x_distribution(&b202, &res)
    );
    let _ = writeln!(
        md,
        "## Ortung und Enthaltungen\n\n{}",
        localisation(&b202, &res)
    );
    let _ = writeln!(
        md,
        "\nEnthaltungen der Hauptvariante nach Kategorie (außerhalb der Falte): {:?}\n",
        res["casc_G1t2"].oof.abst_cat
    );
    let _ = writeln!(
        md,
        "Enthaltungen der Hauptvariante nach Grund: {:?}\n",
        res["casc_G1t2"].oof.abst
    );
    let _ = writeln!(
        md,
        "## Unsicherheit: Cluster-Bootstrap (2000 Ziehungen, Startwert 20261223)\n\nCluster: 12 `samefilm`-Fenster, 16 Basisclips. Differenz Kaskade minus Vergleich, Verhältnis der Paare bzw. Recall. Außerhalb der Falte.\n\n| Differenz | `samefilm` | 95 %-Intervall | Anteil Ziehungen < 0 | Recall | 95 %-Intervall |\n|---|---|---|---|---|---|"
    );
    for other in ["R", "sig_a01", "sig_op96", "casc_G0"] {
        md.push_str(&bootstrap(&b202, &res, "casc_G1t2", other, 20_261_223));
    }
    let _ = writeln!(
        md,
        "\n## Entscheidung nach 4.6 (Hauptvariante, außerhalb der Falte)\n\n{}",
        dec.text
    );
    for n in ["casc_G0", "casc_G1fb"] {
        let d = decide(&b202, &res, n)?;
        let _ = writeln!(
            md,
            "\nErkundend, dieselben Bedingungen für `{n}` (nicht die Hauptvariante):\n\n{}",
            d.text
        );
    }

    // 138er-Teilmenge.
    if let Some(b) = &b138 {
        let r138 = run_cascade(b)?;
        let _ = writeln!(
            md,
            "\n## Tabelle 7: 138er-Teilmenge (kein unabhängiger Test)\n"
        );
        md.push_str(&compact(
            &r138,
            &[
                ("sig_a01", "SigLIP allein, Ziel A, 0,1"),
                ("sig_op96", "SigLIP allein, Recall >= 0,96, 0,1"),
                ("R", "SigLIP allein, bester Punkt (R)"),
                ("xclip_a01", "X-CLIP allein, Ziel A"),
                ("casc_G0", "Kaskade G0"),
                ("casc_G1t2", "Kaskade G1 (Hauptvariante)"),
            ],
        ));
        let d138 = decide(b, &r138, "casc_G1t2")?;
        let _ = writeln!(
            md,
            "\nBedingungen auf der Teilmenge (nur Abgleich):\n\n{}",
            d138.text
        );
    }

    // int8.
    let b8 = build(&data, &corpus, owned_rows(&data, &corpus, None), true, jobs)?;
    let (s8, x8) = (single(&b8.sig)?, single(&b8.xcl)?);
    let r8 = run_cascade(&b8)?;
    let _ = writeln!(
        md,
        "\n## int8-Gegenprobe (Index beider Modelle int8 quantisiert, Anfragen f32)\n\nEinzelreihen: SigLIP Ziel A {} (f32 {}), `samefilm` {} ({}); X-CLIP Ziel A {} ({}), `samefilm` {} ({}).\n",
        f3(f64::from(s8.thr_a)),
        f3(f64::from(s202.thr_a)),
        f3(s8.sf_a),
        f3(s202.sf_a),
        f3(f64::from(x8.thr_a)),
        f3(f64::from(x202.thr_a)),
        f3(x8.sf_a),
        f3(x202.sf_a)
    );
    md.push_str(
        "| Verfahren | Recall alle f32 | int8 | `samefilm` Paare f32 | int8 | FPR cross Paare f32 | int8 |\n|---|---|---|---|---|---|---|\n",
    );
    for n in [
        "sig_a01",
        "sig_op96",
        "R",
        "xclip_a01",
        "casc_G0",
        "casc_G1t2",
    ] {
        let (a, c) = (&res[n].oof, &r8[n].oof);
        let _ = writeln!(
            md,
            "| {n} | {}/{} | {}/{} | {} | {} | {} | {} |",
            a.pos_hit, a.pos, c.pos_hit, c.pos, a.sf_hit, c.sf_hit, a.neg_fp, c.neg_fp
        );
    }
    let d8 = decide(&b8, &r8, "casc_G1t2")?;
    let _ = writeln!(md, "\nBedingungen mit int8:\n\n{}", d8.text);

    std::fs::write(out.join("bericht.md"), &md)?;
    println!("{md}");
    Ok(())
}
