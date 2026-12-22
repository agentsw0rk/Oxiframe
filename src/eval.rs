//! Eval-Werkzeug für die Schwellen-Kalibrierung (`oxiframe eval`).
//!
//! Aufbau in drei Schichten:
//!
//! 1. Reine Logik, unabhängig von der Quelle der Scores: Parser für Manifest/Hold-outs/Filme,
//!    [`FrameObs`] und [`PairRec`], [`Confusion`], [`wilson`], [`sweep_frames`], [`sweep_pairs`],
//!    [`eval_align`], [`recommend`], [`Table`] (CSV/Markdown).
//! 2. [`EvalCtx::evaluate_clip`]: macht aus den Treffern eines Anfrage-Clips (beliebige Scores,
//!    "höher = ähnlicher") die Beobachtungen aus 1. Hier wird auch die Hold-out-Maske angewendet.
//! 3. Datenlieferanten: [`eval_pdq`] (PDQ-Index, Score = 256 - Hamming-Distanz). Ein Embedding-
//!    Lieferant (Kosinus) muss nur [`TargetMeta`] und [`QueryFrame`]s liefern und ein
//!    [`SourceData`] zurückgeben; [`analyze`] erzeugt daraus CSVs und den Bericht.
//!
//! Qualitätsstufen: Das echte System filtert mit `min_quality` sowohl die Anfrage-Frames als auch
//! (beim Indexbau) die Ziel-Frames. Der Index der Eval enthält alle Frames; je Stufe `m` gilt ein
//! Treffer deshalb nur, wenn Anfrage- und Ziel-Frame Qualität >= `m` haben. Jede Beobachtung trägt
//! die Stufe in `quality` und gilt nur für `min_quality == quality`.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::align::{AlignConfig, align_pairs};
use crate::embed::{Embedder, FrameEmbedding, cached_embed_video};
use crate::embindex::EmbIndex;
use crate::hash::{FrameHash, hash_video};
use crate::index::Index;
use crate::ingest::Sampling;
use crate::matching::merge_similar;

/// Kategorie der Gesamtzeile (alle Kategorien außer [`SAMEFILM`]).
pub const TOTAL: &str = "gesamt";
/// Negative aus dem Hold-out-Fenster des eigenen Films; getrennt ausgewiesen.
pub const SAMEFILM: &str = "samefilm";
/// Abstand in Sekunden, um den Hold-out-Fenster und Wahrheit ausgeblendet werden.
pub const HOLDOUT_MARGIN: f64 = 10.0;
/// Ein Frame der Wahrheit zählt als echter Treffer bis zu dieser Zeitabweichung (Sekunden).
pub const GENUINE_WINDOW: f64 = 0.5;
/// Zahl der Qualitätsstufen 0, 10, ..., 80 (Stufe `k` = Qualität >= 10 k, `k` = 8 für >= 80).
pub const LEVELS: usize = 9;
const NEG: f32 = f32::NEG_INFINITY;

fn level_of(quality: u8) -> usize {
    (quality as usize / 10).min(LEVELS - 1)
}

/// Hebt die Werte der Stufen `0..=top` auf mindestens `score`.
fn raise(arr: &mut [f32; LEVELS], top: usize, score: f32) {
    for v in &mut arr[..=top] {
        *v = v.max(score);
    }
}

fn in_total(category: &str) -> bool {
    category != SAMEFILM
}

// ------------------------------------------------------------------------------------------------
// Manifest, Hold-outs, Filme

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Pos,
    Neg,
}

/// Eine Zeile von `manifest.tsv`.
#[derive(Debug, Clone, PartialEq)]
pub struct ManifestRow {
    /// Dateiname relativ zu `<corpus>/clips/`.
    pub clip: String,
    pub kind: Kind,
    /// Quellfilm (`None` bei `-`, etwa synthetische Clips).
    pub film: Option<String>,
    /// Start und Länge im Quellfilm in Sekunden.
    pub start: f64,
    pub len: f64,
    /// Zielsekunden je Anfragesekunde (wie `Segment::speed`).
    pub tempo: f64,
    pub transform: String,
    pub group: String,
    /// Gehört zur Embedding-Teilmenge.
    pub emb: bool,
}

/// Wahrheit eines positiven Clips.
#[derive(Debug, Clone, PartialEq)]
pub struct Truth {
    pub film: String,
    pub start: f64,
    pub len: f64,
    pub tempo: f64,
}

impl Truth {
    /// Zeit im Film zur Anfragezeit `q`.
    pub fn target_time(&self, q: f64) -> f64 {
        self.start + self.tempo * q
    }

    /// Länge des Clips in Sekunden.
    pub fn query_len(&self) -> f64 {
        self.len / self.tempo
    }
}

impl ManifestRow {
    pub fn truth(&self) -> Option<Truth> {
        match (&self.kind, &self.film) {
            (Kind::Pos, Some(film)) => Some(Truth {
                film: film.clone(),
                start: self.start,
                len: self.len,
                tempo: self.tempo,
            }),
            _ => None,
        }
    }
}

/// Hold-out-Fenster eines Films (Sekunden).
#[derive(Debug, Clone, PartialEq)]
pub struct Holdout {
    pub film: String,
    pub start: f64,
    pub end: f64,
}

/// Eine Zeile von `films.tsv`.
#[derive(Debug, Clone, PartialEq)]
pub struct Film {
    pub film: String,
    pub path: String,
    pub duration: f64,
    pub fps: f64,
}

/// Datenzeilen (ohne Leer- und Kommentarzeilen) mit 1-basierter Zeilennummer, Tab-getrennt.
fn data_lines(text: &str) -> Vec<(usize, Vec<&str>)> {
    text.lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.trim_end_matches('\r')))
        .filter(|(_, l)| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|(i, l)| (i, l.split('\t').map(str::trim).collect()))
        .collect()
}

/// Zahl oder `-`/leer als `None`.
fn opt_num(s: &str, line: usize, what: &str) -> Result<Option<f64>> {
    if s.is_empty() || s == "-" {
        return Ok(None);
    }
    let v: f64 = s
        .parse()
        .with_context(|| format!("Zeile {line}: {what} ist keine Zahl: {s:?}"))?;
    ensure!(v.is_finite(), "Zeile {line}: {what} nicht endlich");
    Ok(Some(v))
}

pub fn parse_manifest(text: &str) -> Result<Vec<ManifestRow>> {
    let mut lines = data_lines(text).into_iter();
    let (_, header) = lines.next().context("Manifest ist leer")?;
    let col = |name: &str| -> Result<usize> {
        header
            .iter()
            .position(|h| *h == name)
            .with_context(|| format!("Spalte {name} fehlt im Manifest"))
    };
    let (c_clip, c_kind, c_film, c_start) =
        (col("clip")?, col("kind")?, col("film")?, col("start")?);
    let (c_len, c_tempo, c_tr) = (col("len")?, col("tempo")?, col("transform")?);
    let (c_group, c_emb) = (col("group")?, col("emb")?);

    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (no, f) in lines {
        let get = |c: usize| -> Result<&str> {
            f.get(c)
                .copied()
                .with_context(|| format!("Zeile {no}: zu wenige Spalten"))
        };
        let clip = get(c_clip)?.to_owned();
        ensure!(!clip.is_empty(), "Zeile {no}: leerer Clipname");
        ensure!(seen.insert(clip.clone()), "Zeile {no}: Clip {clip} doppelt");
        let kind = match get(c_kind)? {
            "pos" => Kind::Pos,
            "neg" => Kind::Neg,
            other => bail!("Zeile {no}: kind muss pos oder neg sein, nicht {other:?}"),
        };
        let film = match get(c_film)? {
            "-" | "" => None,
            id => Some(id.to_owned()),
        };
        let start = opt_num(get(c_start)?, no, "start")?;
        let len = opt_num(get(c_len)?, no, "len")?;
        let tempo = opt_num(get(c_tempo)?, no, "tempo")?;
        if kind == Kind::Pos {
            ensure!(film.is_some(), "Zeile {no}: positiver Clip ohne Film");
            ensure!(
                start.is_some() && len.is_some_and(|l| l > 0.0),
                "Zeile {no}: positiver Clip braucht start und len > 0"
            );
        }
        let tempo = tempo.unwrap_or(1.0);
        ensure!(tempo > 0.0, "Zeile {no}: tempo muss positiv sein");
        let emb = match get(c_emb)? {
            "1" => true,
            "0" | "" | "-" => false,
            other => bail!("Zeile {no}: emb muss 0 oder 1 sein, nicht {other:?}"),
        };
        rows.push(ManifestRow {
            clip,
            kind,
            film,
            start: start.unwrap_or(0.0),
            len: len.unwrap_or(0.0),
            tempo,
            transform: get(c_tr)?.to_owned(),
            group: get(c_group)?.to_owned(),
            emb,
        });
    }
    Ok(rows)
}

/// `holdouts.tsv`: `film start ende` (Kopfzeile optional).
pub fn parse_holdouts(text: &str) -> Result<Vec<Holdout>> {
    let mut out = Vec::new();
    for (no, f) in data_lines(text) {
        if f[0] == "film" {
            continue;
        }
        ensure!(f.len() >= 3, "Zeile {no}: film, start, ende erwartet");
        let num = |i: usize, what: &str| -> Result<f64> {
            opt_num(f[i], no, what)?.with_context(|| format!("Zeile {no}: {what} fehlt"))
        };
        let (start, end) = (num(1, "start")?, num(2, "ende")?);
        ensure!(end >= start, "Zeile {no}: Ende vor Start");
        out.push(Holdout {
            film: f[0].to_owned(),
            start,
            end,
        });
    }
    Ok(out)
}

/// `films.tsv`: `film pfad dauer fps` (Kopfzeile optional).
pub fn parse_films(text: &str) -> Result<Vec<Film>> {
    let mut out = Vec::new();
    for (no, f) in data_lines(text) {
        if f[0] == "film" {
            continue;
        }
        ensure!(f.len() >= 4, "Zeile {no}: film, pfad, dauer, fps erwartet");
        let num = |i: usize, what: &str| -> Result<f64> {
            opt_num(f[i], no, what)?.with_context(|| format!("Zeile {no}: {what} fehlt"))
        };
        out.push(Film {
            film: f[0].to_owned(),
            path: f[1].to_owned(),
            duration: num(2, "dauer")?,
            fps: num(3, "fps")?,
        });
    }
    Ok(out)
}

/// Liegt `t` im Hold-out-Fenster von `film` (mit [`HOLDOUT_MARGIN`])?
pub fn in_holdout(holdouts: &[Holdout], film: &str, t: f64) -> bool {
    holdouts
        .iter()
        .any(|h| h.film == film && t >= h.start - HOLDOUT_MARGIN && t <= h.end + HOLDOUT_MARGIN)
}

// ------------------------------------------------------------------------------------------------
// Beobachtungen

/// Beobachtung eines Anfrage-Frames für eine Qualitätsstufe. Scores: höher = ähnlicher, `-inf` =
/// kein Treffer.
#[derive(Debug, Clone)]
pub struct FrameObs {
    pub clip: String,
    /// Transform-Kategorie des Clips (Spalte `transform`).
    pub category: String,
    /// Stufe der Mindestqualität, für die die Beobachtung gilt.
    pub quality: u8,
    pub q_time: f64,
    /// Bester Score zu Film-Frames der Wahrheit (|t - target_time(q)| <= 0,5 s); `None` bei Negativen.
    pub genuine: Option<f32>,
    /// Bester Score in fremden Filmen.
    pub imp_cross: f32,
    /// Bester Score im eigenen Film außerhalb der Wahrheit +-10 s.
    pub imp_same: f32,
}

/// Beobachtung Clip gegen einen Film für eine Qualitätsstufe (Clip-Ebene).
#[derive(Debug, Clone)]
pub struct PairRec {
    pub clip: String,
    pub film: String,
    /// Der Film ist der Quellfilm des positiven Clips.
    pub label: bool,
    pub category: String,
    pub quality: u8,
    /// Wahrheit (nur bei `label`).
    pub truth: Option<Truth>,
    /// Je verwertbarem Anfrage-Frame: (bester Score im Film, Anfragezeit).
    pub q_best: Vec<(f32, f64)>,
    /// Je getroffenem Ziel-Frame des Films: bester Score über alle Anfrage-Frames.
    pub t_best: Vec<f32>,
    /// Zahl der Frames des Films (Stufe berücksichtigt).
    pub n_target: usize,
    /// (Anfragezeit, Zielzeit, Score) je Treffer; nur auf der Align-Stufe gefüllt.
    pub pairs: Vec<(f64, f64, f32)>,
}

// ------------------------------------------------------------------------------------------------
// Kennzahlen

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Confusion {
    pub tp: usize,
    pub fp: usize,
    pub tn: usize,
    pub fn_: usize,
}

fn ratio(a: usize, b: usize) -> Option<f64> {
    (b > 0).then(|| a as f64 / b as f64)
}

impl Confusion {
    pub fn precision(&self) -> Option<f64> {
        ratio(self.tp, self.tp + self.fp)
    }

    pub fn recall(&self) -> Option<f64> {
        ratio(self.tp, self.tp + self.fn_)
    }

    /// `2 tp / (2 tp + fp + fn)`; `None`, wenn es weder Treffer noch Fehler gibt.
    pub fn f1(&self) -> Option<f64> {
        ratio(2 * self.tp, 2 * self.tp + self.fp + self.fn_)
    }

    /// `None` ohne Negative.
    pub fn fpr(&self) -> Option<f64> {
        ratio(self.fp, self.fp + self.tn)
    }

    pub fn add(&mut self, other: &Confusion) {
        self.tp += other.tp;
        self.fp += other.fp;
        self.tn += other.tn;
        self.fn_ += other.fn_;
    }
}

/// Wilson-Intervall für `k` von `n` (z = 1,96 für 95 %). Ohne Stichprobe: (0, 1).
pub fn wilson(k: usize, n: usize, z: f64) -> (f64, f64) {
    if n == 0 {
        return (0.0, 1.0);
    }
    let (k, n) = (k.min(n) as f64, n as f64);
    let p = k / n;
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let centre = (p + z2 / (2.0 * n)) / denom;
    let half = z * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt() / denom;
    let lo = if k == 0.0 {
        0.0
    } else {
        (centre - half).max(0.0)
    };
    let hi = if k == n {
        1.0
    } else {
        (centre + half).min(1.0)
    };
    (lo, hi)
}

/// Anzahl der Werte in absteigend sortiertem `v` mit `>= thr`.
fn count_ge(v: &[f32], thr: f32) -> usize {
    v.partition_point(|&s| s >= thr)
}

fn sorted_desc(mut v: Vec<f32>) -> Vec<f32> {
    v.sort_by(|a, b| b.total_cmp(a));
    v
}

// ------------------------------------------------------------------------------------------------
// Frame-Ebene

/// Eine Zeile des ROC je Kategorie und Schwelle (Frame-Ebene).
#[derive(Debug, Clone, PartialEq)]
pub struct RocRow {
    pub category: String,
    pub thr: f32,
    /// Zahl der Frames (jeder ist ein Test gegen fremde Filme).
    pub n: usize,
    /// Frames positiver Clips.
    pub n_pos: usize,
    pub tp: usize,
    pub fp_cross: usize,
    pub fp_same: usize,
}

impl RocRow {
    pub fn tpr(&self) -> Option<f64> {
        ratio(self.tp, self.n_pos)
    }

    pub fn fpr_cross(&self) -> Option<f64> {
        ratio(self.fp_cross, self.n)
    }

    pub fn fpr_same(&self) -> Option<f64> {
        ratio(self.fp_same, self.n)
    }

    /// Frame-Ebene als Konfusionsmatrix: Positive gegen ihre Wahrheit, alle Frames gegen fremde
    /// Filme.
    pub fn confusion(&self) -> Confusion {
        Confusion {
            tp: self.tp,
            fn_: self.n_pos - self.tp,
            fp: self.fp_cross,
            tn: self.n - self.fp_cross,
        }
    }
}

#[derive(Default)]
struct FrameAcc {
    n: usize,
    genuine: Vec<f32>,
    cross: Vec<f32>,
    same: Vec<f32>,
}

impl FrameAcc {
    fn add(&mut self, o: &FrameObs) {
        self.n += 1;
        self.genuine.extend(o.genuine);
        self.cross.push(o.imp_cross);
        self.same.push(o.imp_same);
    }
}

/// ROC über Schwellen `thrs` (Treffer, wenn Score >= Schwelle) für die Beobachtungen der Stufe
/// `min_quality`: je Kategorie und als [`TOTAL`] (ohne [`SAMEFILM`]), Gesamtzeilen zuerst.
///
/// Die FPR ist der Anteil der Frames, bei denen irgendein Frame des fremden Films (bzw. des eigenen
/// außerhalb der Wahrheit) die Schwelle erreicht, also je Frame gegen den ganzen Index.
pub fn sweep_frames(obs: &[FrameObs], thrs: &[f32], min_quality: u8) -> Vec<RocRow> {
    let mut total = FrameAcc::default();
    let mut by: BTreeMap<&str, FrameAcc> = BTreeMap::new();
    for o in obs.iter().filter(|o| o.quality == min_quality) {
        by.entry(&o.category).or_default().add(o);
        if in_total(&o.category) {
            total.add(o);
        }
    }
    let mut rows = Vec::new();
    let mut emit = |name: &str, acc: FrameAcc| {
        let n = acc.n;
        let (g, c, s) = (
            sorted_desc(acc.genuine),
            sorted_desc(acc.cross),
            sorted_desc(acc.same),
        );
        for &thr in thrs {
            rows.push(RocRow {
                category: name.to_owned(),
                thr,
                n,
                n_pos: g.len(),
                tp: count_ge(&g, thr),
                fp_cross: count_ge(&c, thr),
                fp_same: count_ge(&s, thr),
            });
        }
    };
    emit(TOTAL, total);
    for (name, acc) in by {
        emit(name, acc);
    }
    rows
}

/// Empfehlung auf Frame-Ebene.
#[derive(Debug, Clone, PartialEq)]
pub struct Recommendation {
    /// Kleinster Schwellenwert mit FPR_cross <= `max_fpr` (und oberer Wilson-Grenze <= 3 `max_fpr`).
    pub fpr_point: Option<RocRow>,
    /// Punkt mit größtem F1 (bei Gleichstand die strengere Schwelle).
    pub f1_point: Option<RocRow>,
    pub warnings: Vec<String>,
}

/// Empfehlung aus den [`TOTAL`]-Zeilen von `rows` (andere Kategorien, auch [`SAMEFILM`], werden
/// ignoriert).
pub fn recommend(rows: &[RocRow], max_fpr: f64) -> Recommendation {
    let mut total: Vec<&RocRow> = rows.iter().filter(|r| r.category == TOTAL).collect();
    total.sort_by(|a, b| a.thr.total_cmp(&b.thr));
    let mut warnings = Vec::new();
    let fpr_ok = |r: &RocRow| r.fpr_cross().is_some_and(|f| f <= max_fpr);
    let wilson_ok = |r: &RocRow| wilson(r.fp_cross, r.n, 1.96).1 <= 3.0 * max_fpr;
    let fpr_point = match total.iter().copied().find(|r| fpr_ok(r) && wilson_ok(r)) {
        Some(r) => Some(r.clone()),
        None => match total.iter().copied().find(|r| fpr_ok(r)) {
            Some(r) => {
                warnings.push(format!(
                    "zu wenig Negative: obere Wilson-Grenze {:.2e} liegt über 3 x max-fpr ({:.2e})",
                    wilson(r.fp_cross, r.n, 1.96).1,
                    3.0 * max_fpr
                ));
                Some(r.clone())
            }
            None => {
                warnings.push(format!("kein Schwellenwert erreicht FPR <= {max_fpr:.2e}"));
                None
            }
        },
    };
    let f1_point = total
        .iter()
        .filter_map(|r| r.confusion().f1().map(|f| (f, *r)))
        .max_by(|(fa, ra), (fb, rb)| fa.total_cmp(fb).then(ra.thr.total_cmp(&rb.thr)))
        .map(|(_, r)| r.clone());
    Recommendation {
        fpr_point,
        f1_point,
        warnings,
    }
}

// ------------------------------------------------------------------------------------------------
// Clip-Ebene

#[derive(Debug, Clone, PartialEq)]
pub struct PairRow {
    pub category: String,
    pub thr: f32,
    pub min_share: f64,
    pub c: Confusion,
}

/// Clip-Ebene: je Clip und Film wird "positiv" vorhergesagt, wenn
/// `max(query_in_target, target_in_query) >= min_share` bei Schwelle `thr`. Beobachtungen der Stufe
/// `min_quality`. Je Kategorie und [`TOTAL`] (ohne [`SAMEFILM`]); Gesamtzeilen zuerst.
pub fn sweep_pairs(
    recs: &[PairRec],
    thrs: &[f32],
    min_shares: &[f64],
    min_quality: u8,
) -> Vec<PairRow> {
    let cells = thrs.len() * min_shares.len();
    let mut total = vec![Confusion::default(); cells];
    let mut by: BTreeMap<&str, Vec<Confusion>> = BTreeMap::new();
    for r in recs.iter().filter(|r| r.quality == min_quality) {
        let q = sorted_desc(r.q_best.iter().map(|b| b.0).collect());
        let t = sorted_desc(r.t_best.clone());
        let acc = by
            .entry(&r.category)
            .or_insert_with(|| vec![Confusion::default(); cells]);
        for (ti, &thr) in thrs.iter().enumerate() {
            let qit = ratio(count_ge(&q, thr), q.len()).unwrap_or(0.0);
            let tiq = ratio(count_ge(&t, thr), r.n_target).unwrap_or(0.0);
            let best = qit.max(tiq);
            for (si, &share) in min_shares.iter().enumerate() {
                let predicted = best >= share;
                let mut c = Confusion::default();
                match (r.label, predicted) {
                    (true, true) => c.tp = 1,
                    (true, false) => c.fn_ = 1,
                    (false, true) => c.fp = 1,
                    (false, false) => c.tn = 1,
                }
                let cell = ti * min_shares.len() + si;
                acc[cell].add(&c);
                if in_total(&r.category) {
                    total[cell].add(&c);
                }
            }
        }
    }
    let mut rows = Vec::new();
    let mut emit = |name: &str, cs: &[Confusion]| {
        for (ti, &thr) in thrs.iter().enumerate() {
            for (si, &min_share) in min_shares.iter().enumerate() {
                rows.push(PairRow {
                    category: name.to_owned(),
                    thr,
                    min_share,
                    c: cs[ti * min_shares.len() + si],
                });
            }
        }
    };
    emit(TOTAL, &total);
    for (name, cs) in &by {
        emit(name, cs);
    }
    rows
}

/// Je `min_share` der kleinste Schwellenwert der [`TOTAL`]-Zeilen mit FPR <= `max_fpr` und oberer
/// Wilson-Grenze <= 3 `max_fpr`; gibt es keinen, ersatzweise der kleinste mit FPR <= `max_fpr` (die
/// Obergrenze zeigt dann den Mangel an Negativen). `None`, wenn auch das fehlt.
pub fn recommend_pairs(rows: &[PairRow], max_fpr: f64) -> Vec<(f64, Option<PairRow>)> {
    let mut shares: Vec<f64> = rows.iter().map(|r| r.min_share).collect();
    shares.sort_by(f64::total_cmp);
    shares.dedup();
    shares
        .into_iter()
        .map(|share| {
            let mut v: Vec<&PairRow> = rows
                .iter()
                .filter(|r| r.category == TOTAL && r.min_share == share)
                .collect();
            v.sort_by(|a, b| a.thr.total_cmp(&b.thr));
            let fpr_ok = |r: &&PairRow| r.c.fpr().is_some_and(|f| f <= max_fpr);
            let wilson_ok = |r: &&PairRow| wilson(r.c.fp, r.c.fp + r.c.tn, 1.96).1 <= 3.0 * max_fpr;
            // Ohne ausreichend viele Negative gilt ersatzweise die FPR allein (die Obergrenze
            // steht dann im Bericht über 3 x Ziel).
            let pick = v
                .iter()
                .find(|r| fpr_ok(r) && wilson_ok(r))
                .or_else(|| v.iter().find(|r| fpr_ok(r)))
                .copied();
            (share, pick.cloned())
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------
// Alignment

/// Ergebnis von [`eval_align`] für eine Gruppe von Beobachtungen.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignRow {
    pub category: String,
    pub thr: f32,
    pub config: AlignConfigRow,
    /// Beobachtungen mit `label` (Clips gegen ihren Quellfilm).
    pub n_pos: usize,
    /// Davon mit einem Segment mit IoU >= 0,5 zu [0, Clip-Länge].
    pub hits: usize,
    pub start_median: Option<f64>,
    pub start_p95: Option<f64>,
    pub speed_median: Option<f64>,
    pub speed_p95: Option<f64>,
    /// Mittlere Zahl Segmente je positiver Beobachtung.
    pub segments_per_pos: f64,
    /// Beobachtungen ohne `label`.
    pub n_neg: usize,
    /// Segmente auf diesen Negativen und Zahl der Negativen mit mindestens einem Segment.
    pub false_segments: usize,
    pub false_recs: usize,
}

/// [`AlignConfig`] mit Gleichheit für Tabellen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlignConfigRow {
    pub offset_tolerance: f64,
    pub max_gap: f64,
    pub min_matches: usize,
}

impl From<AlignConfig> for AlignConfigRow {
    fn from(c: AlignConfig) -> Self {
        Self {
            offset_tolerance: c.offset_tolerance,
            max_gap: c.max_gap,
            min_matches: c.min_matches,
        }
    }
}

impl AlignRow {
    pub fn recall(&self) -> Option<f64> {
        ratio(self.hits, self.n_pos)
    }
}

/// Ergebnis des Alignments einer Beobachtung.
#[derive(Debug, Clone)]
pub struct RecAlign {
    category: String,
    label: bool,
    hit: bool,
    start_err: Option<f64>,
    speed_err: Option<f64>,
    segments: usize,
}

fn iou(a0: f64, a1: f64, b0: f64, b1: f64) -> f64 {
    let inter = (a1.min(b1) - a0.max(b0)).max(0.0);
    let union = (a1 - a0) + (b1 - b0) - inter;
    if union > 0.0 { inter / union } else { 0.0 }
}

fn align_rec(rec: &PairRec, thr: f32, config: AlignConfig) -> Result<RecAlign> {
    let pairs: Vec<(f64, f64)> = rec
        .pairs
        .iter()
        .filter(|p| p.2 >= thr)
        .map(|p| (p.0, p.1))
        .collect();
    let times: Vec<f64> = rec.q_best.iter().map(|b| b.1).collect();
    let segments = if pairs.is_empty() {
        Vec::new()
    } else {
        align_pairs(&pairs, &times, config)
            .with_context(|| format!("Alignment {} gegen {}", rec.clip, rec.film))?
    };
    let mut out = RecAlign {
        category: rec.category.clone(),
        label: rec.label,
        hit: false,
        start_err: None,
        speed_err: None,
        segments: segments.len(),
    };
    if let (true, Some(truth)) = (rec.label, &rec.truth) {
        let best = segments
            .iter()
            .map(|s| (iou(s.query_start, s.query_end, 0.0, truth.query_len()), s))
            .max_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((overlap, s)) = best
            && overlap >= 0.5
        {
            out.hit = true;
            out.start_err = Some((s.target_start - truth.target_time(s.query_start)).abs());
            out.speed_err = Some((s.speed - truth.tempo).abs());
        }
    }
    Ok(out)
}

fn quantile(values: &mut [f64], q: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    if q == 0.5 {
        let n = values.len();
        return Some((values[(n - 1) / 2] + values[n / 2]) / 2.0);
    }
    // Nächster Rang.
    let rank = ((q * values.len() as f64).ceil() as usize).clamp(1, values.len());
    Some(values[rank - 1])
}

fn aggregate(category: &str, thr: f32, config: AlignConfig, results: &[&RecAlign]) -> AlignRow {
    let pos: Vec<&&RecAlign> = results.iter().filter(|r| r.label).collect();
    let neg: Vec<&&RecAlign> = results.iter().filter(|r| !r.label).collect();
    let mut start: Vec<f64> = pos.iter().filter_map(|r| r.start_err).collect();
    let mut speed: Vec<f64> = pos.iter().filter_map(|r| r.speed_err).collect();
    AlignRow {
        category: category.to_owned(),
        thr,
        config: config.into(),
        n_pos: pos.len(),
        hits: pos.iter().filter(|r| r.hit).count(),
        start_median: quantile(&mut start, 0.5),
        start_p95: quantile(&mut start, 0.95),
        speed_median: quantile(&mut speed, 0.5),
        speed_p95: quantile(&mut speed, 0.95),
        segments_per_pos: if pos.is_empty() {
            0.0
        } else {
            pos.iter().map(|r| r.segments).sum::<usize>() as f64 / pos.len() as f64
        },
        n_neg: neg.len(),
        false_segments: neg.iter().map(|r| r.segments).sum(),
        false_recs: neg.iter().filter(|r| r.segments > 0).count(),
    }
}

/// Alignment über die Paare mit Score >= `thr` aller `recs` (Kategorie der Zeile: "alle").
///
/// Treffer: ein Segment hat IoU >= 0,5 mit [0, Clip-Länge]. Startfehler =
/// `|seg.target_start - target_time(seg.query_start)|`, Tempofehler = `|seg.speed - tempo|`
/// (beide am besten überlappenden Segment). Nur Beobachtungen mit gefülltem `pairs` (Align-Stufe)
/// liefern Segmente.
pub fn eval_align<'a>(
    recs: impl IntoIterator<Item = &'a PairRec>,
    thr: f32,
    config: AlignConfig,
) -> Result<AlignRow> {
    let results = recs
        .into_iter()
        .map(|r| align_rec(r, thr, config))
        .collect::<Result<Vec<_>>>()?;
    let refs: Vec<&RecAlign> = results.iter().collect();
    Ok(aggregate("alle", thr, config, &refs))
}

/// Wie [`eval_align`], aber je Kategorie und als [`TOTAL`] (ohne [`SAMEFILM`]; Gesamtzeile zuerst).
pub fn eval_align_categories<'a>(
    recs: impl IntoIterator<Item = &'a PairRec>,
    thr: f32,
    config: AlignConfig,
) -> Result<Vec<AlignRow>> {
    let results = recs
        .into_iter()
        .map(|r| align_rec(r, thr, config))
        .collect::<Result<Vec<_>>>()?;
    let mut by: BTreeMap<&str, Vec<&RecAlign>> = BTreeMap::new();
    for r in &results {
        by.entry(&r.category).or_default().push(r);
    }
    let total: Vec<&RecAlign> = results.iter().filter(|r| in_total(&r.category)).collect();
    let mut rows = vec![aggregate(TOTAL, thr, config, &total)];
    for (name, v) in by {
        rows.push(aggregate(name, thr, config, &v));
    }
    Ok(rows)
}

// ------------------------------------------------------------------------------------------------
// Tabellen

/// Einfache Tabelle für CSV und Markdown.
#[derive(Debug, Clone, Default)]
pub struct Table {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    pub fn new(header: &[&str]) -> Self {
        Self {
            header: header.iter().map(|s| (*s).to_owned()).collect(),
            rows: Vec::new(),
        }
    }

    pub fn push(&mut self, row: Vec<String>) {
        debug_assert_eq!(row.len(), self.header.len());
        self.rows.push(row);
    }

    pub fn to_csv(&self) -> String {
        let esc = |s: &str| {
            if s.contains([',', '"', '\n']) {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s.to_owned()
            }
        };
        let line = |cells: &[String]| cells.iter().map(|c| esc(c)).collect::<Vec<_>>().join(",");
        let mut out = line(&self.header);
        for r in &self.rows {
            out.push('\n');
            out.push_str(&line(r));
        }
        out.push('\n');
        out
    }

    pub fn to_markdown(&self) -> String {
        let line = |cells: &[String]| {
            format!(
                "| {} |",
                cells
                    .iter()
                    .map(|c| c.replace('|', "\\|"))
                    .collect::<Vec<_>>()
                    .join(" | ")
            )
        };
        let mut out = line(&self.header);
        out.push('\n');
        out.push_str(&format!("|{}|\n", vec!["---"; self.header.len()].join("|")));
        for r in &self.rows {
            out.push_str(&line(r));
            out.push('\n');
        }
        out
    }
}

pub fn write_csv(path: &Path, table: &Table) -> Result<()> {
    std::fs::write(path, table.to_csv()).with_context(|| format!("{} schreiben", path.display()))
}

pub fn write_markdown(path: &Path, text: &str) -> Result<()> {
    std::fs::write(path, text).with_context(|| format!("{} schreiben", path.display()))
}

fn num(x: f64) -> String {
    format!("{x}")
}

fn rate_full(x: Option<f64>) -> String {
    x.map_or(String::new(), |v| format!("{v:.6}"))
}

fn rate(x: Option<f64>) -> String {
    match x {
        None => "-".into(),
        Some(0.0) => "0".into(),
        Some(v) if v < 0.001 => format!("{v:.1e}"),
        Some(v) => format!("{v:.4}"),
    }
}

fn secs(x: Option<f64>) -> String {
    x.map_or("-".into(), |v| format!("{v:.2}"))
}

// ------------------------------------------------------------------------------------------------
// Auswertung eines Clips gegen einen Index (quellenunabhängig)

/// Metadaten der Ziel-Frames eines Index, unabhängig vom Indextyp (PDQ oder Embedding).
#[derive(Debug, Clone)]
pub struct TargetMeta {
    /// Film-IDs (Dateistamm des Videonamens).
    pub films: Vec<String>,
    pub film_of: Vec<u16>,
    pub time: Vec<f64>,
    pub quality: Vec<u8>,
    /// Frames je Film und Qualitätsstufe (Qualität >= 10 k).
    pub count: Vec<[usize; LEVELS]>,
}

impl TargetMeta {
    pub fn from_parts(
        films: Vec<String>,
        film_of: Vec<u16>,
        time: Vec<f64>,
        quality: Vec<u8>,
    ) -> Self {
        let mut count = vec![[0; LEVELS]; films.len()];
        for (f, q) in film_of.iter().zip(&quality) {
            for c in &mut count[*f as usize][..=level_of(*q)] {
                *c += 1;
            }
        }
        Self {
            films,
            film_of,
            time,
            quality,
            count,
        }
    }

    /// Liest alle Frames eines Embedding-Index (Qualität aus `quality`, sonst 0). Film-ID = Dateistamm des
    /// Videonamens.
    pub fn from_emb(index: &EmbIndex, quality: Option<&EmbQuality>) -> Result<Self> {
        let mut films: Vec<String> = Vec::new();
        let mut names: HashMap<String, u16> = HashMap::new();
        let (mut film_of, mut time) = (Vec::new(), Vec::new());
        for id in 0..index.len() as u32 {
            let name = index.video_of(id).context("Frame ohne Video")?;
            let film = match names.get(name) {
                Some(&f) => f,
                None => {
                    let stem = Path::new(name)
                        .file_stem()
                        .map_or_else(|| name.to_owned(), |s| s.to_string_lossy().into_owned());
                    ensure!(
                        !films.contains(&stem),
                        "zwei Videos im Index mit dem Namensstamm {stem}"
                    );
                    films.push(stem);
                    let f = u16::try_from(films.len() - 1).context("zu viele Filme")?;
                    names.insert(name.to_owned(), f);
                    f
                }
            };
            film_of.push(film);
            time.push(index.seconds(id));
        }
        let quality = film_of
            .iter()
            .zip(&time)
            .map(|(&f, &t)| {
                quality
                    .and_then(|q| q.films.get(&films[f as usize]))
                    .and_then(|v| nearest_quality(v, t, QUALITY_TOLERANCE))
                    .unwrap_or(0)
            })
            .collect();
        Ok(Self::from_parts(films, film_of, time, quality))
    }

    /// Liest alle Frames des PDQ-Index. Film-ID = Dateistamm des Videonamens.
    pub fn from_pdq(index: &Index) -> Result<Self> {
        let mut films: Vec<String> = Vec::new();
        let mut names: HashMap<String, u16> = HashMap::new();
        let (mut film_of, mut time, mut quality) = (Vec::new(), Vec::new(), Vec::new());
        for id in 0..index.len() as u32 {
            let name = index.video_of(id).context("Frame ohne Video")?;
            let film = match names.get(name) {
                Some(&f) => f,
                None => {
                    let stem = Path::new(name)
                        .file_stem()
                        .map_or_else(|| name.to_owned(), |s| s.to_string_lossy().into_owned());
                    ensure!(
                        !films.contains(&stem),
                        "zwei Videos im Index mit dem Namensstamm {stem}"
                    );
                    films.push(stem);
                    let f = u16::try_from(films.len() - 1).context("zu viele Filme")?;
                    names.insert(name.to_owned(), f);
                    f
                }
            };
            let frame = index.frame(id);
            film_of.push(film);
            time.push(frame.seconds);
            quality.push(frame.quality);
        }
        Ok(Self::from_parts(films, film_of, time, quality))
    }
}

/// Ein Treffer: Frame-ID im Ziel und Score (höher = ähnlicher).
#[derive(Debug, Clone, Copy)]
pub struct ScoredHit {
    pub id: u32,
    pub score: f32,
}

/// Ein Anfrage-Frame mit seinen Treffern.
#[derive(Debug, Clone)]
pub struct QueryFrame {
    pub time: f64,
    pub quality: u8,
    pub hits: Vec<ScoredHit>,
}

/// Gemeinsamer Kontext für [`EvalCtx::evaluate_clip`].
pub struct EvalCtx<'a> {
    meta: &'a TargetMeta,
    /// Hold-out-Fenster je Film (schon um [`HOLDOUT_MARGIN`] erweitert).
    holdouts: Vec<Vec<(f64, f64)>>,
    levels: &'a [u8],
    align_quality: u8,
    floor: f32,
    /// Zeitabweichung (Sekunden), bis zu der ein Ziel-Frame als echter Treffer gilt; Standard [`GENUINE_WINDOW`].
    genuine_window: f64,
}

impl<'a> EvalCtx<'a> {
    /// `levels`: auszuwertende Mindestqualitäten; `align_quality`: Stufe, für die `pairs` gefüllt
    /// werden; `floor`: Treffer mit kleinerem Score werden ignoriert (niedrigste Schwelle).
    pub fn new(
        meta: &'a TargetMeta,
        holdouts: &[Holdout],
        levels: &'a [u8],
        align_quality: u8,
        floor: f32,
    ) -> Self {
        let per_film = meta
            .films
            .iter()
            .map(|f| {
                holdouts
                    .iter()
                    .filter(|h| &h.film == f)
                    .map(|h| (h.start - HOLDOUT_MARGIN, h.end + HOLDOUT_MARGIN))
                    .collect()
            })
            .collect();
        Self {
            meta,
            holdouts: per_film,
            levels,
            align_quality,
            floor,
            genuine_window: GENUINE_WINDOW,
        }
    }

    /// Anderes Fenster für echte Treffer. Nur für Lieferanten mit längeren Einheiten (Videosegmente der
    /// Studie `docs/plan-video-embeddings.md`, Stufe D); der Standard bleibt [`GENUINE_WINDOW`].
    pub fn with_genuine_window(mut self, seconds: f64) -> Self {
        self.genuine_window = seconds;
        self
    }

    /// Beobachtungen eines Clips. Treffer im Hold-out-Fenster (+-10 s) eines Films werden
    /// ausgeblendet, wenn der Clip aus diesem Film stammt oder keinen Film hat.
    pub fn evaluate_clip(
        &self,
        row: &ManifestRow,
        frames: impl IntoIterator<Item = QueryFrame>,
    ) -> Result<(Vec<FrameObs>, Vec<PairRec>)> {
        let meta = self.meta;
        let nf = meta.films.len();
        let own = row
            .film
            .as_ref()
            .and_then(|f| meta.films.iter().position(|x| x == f));
        let truth = row.truth();
        if let (Some(t), None) = (&truth, own) {
            bail!("Film {} von {} fehlt im Index", t.film, row.clip);
        }
        // Wahrheit +-10 s im eigenen Film.
        let excluded = own.map(|_| {
            (
                row.start - HOLDOUT_MARGIN,
                row.start + row.len + HOLDOUT_MARGIN,
            )
        });
        let align_k = level_of(self.align_quality);

        let mut obs = Vec::new();
        // Je Film und Anfrage-Frame: (Zeit, Qualität, beste Scores je Stufe).
        let mut q_best: Vec<Vec<(f64, u8, [f32; LEVELS])>> = vec![Vec::new(); nf];
        let mut t_best: HashMap<u32, [f32; LEVELS]> = HashMap::new();
        let mut raw_pairs: Vec<Vec<(f64, f64, f32, usize)>> = vec![Vec::new(); nf];

        for qf in frames {
            let lq = level_of(qf.quality);
            let target = truth.as_ref().map(|t| t.target_time(qf.time));
            let (mut genuine, mut cross, mut same) = ([NEG; LEVELS], [NEG; LEVELS], [NEG; LEVELS]);
            let mut per_film = vec![[NEG; LEVELS]; nf];
            for h in &qf.hits {
                if h.score < self.floor {
                    continue;
                }
                let id = h.id as usize;
                let f = meta.film_of[id] as usize;
                let t = meta.time[id];
                let may_mask = row.film.is_none() || Some(f) == own;
                if may_mask && self.holdouts[f].iter().any(|&(a, b)| t >= a && t <= b) {
                    continue;
                }
                let top = level_of(meta.quality[id]).min(lq);
                let class: Option<&mut [f32; LEVELS]> = if Some(f) != own {
                    Some(&mut cross)
                } else if target.is_some_and(|tt| (t - tt).abs() <= self.genuine_window) {
                    Some(&mut genuine)
                } else if excluded.is_some_and(|(a, b)| t >= a && t <= b) {
                    None
                } else {
                    Some(&mut same)
                };
                if let Some(c) = class {
                    raise(c, top, h.score);
                }
                raise(&mut per_film[f], top, h.score);
                raise(t_best.entry(h.id).or_insert([NEG; LEVELS]), top, h.score);
                if top >= align_k {
                    raw_pairs[f].push((qf.time, t, h.score, top));
                }
            }
            for &m in self.levels {
                if m > qf.quality {
                    continue;
                }
                let k = level_of(m);
                obs.push(FrameObs {
                    clip: row.clip.clone(),
                    category: row.transform.clone(),
                    quality: m,
                    q_time: qf.time,
                    genuine: truth.is_some().then_some(genuine[k]),
                    imp_cross: cross[k],
                    imp_same: same[k],
                });
            }
            for (f, best) in per_film.into_iter().enumerate() {
                q_best[f].push((qf.time, qf.quality, best));
            }
        }

        let mut t_by_film: Vec<Vec<[f32; LEVELS]>> = vec![Vec::new(); nf];
        let mut ids: Vec<&u32> = t_best.keys().collect();
        ids.sort_unstable();
        for id in ids {
            t_by_film[meta.film_of[*id as usize] as usize].push(t_best[id]);
        }

        let mut recs = Vec::new();
        for f in 0..nf {
            let label = Some(f) == own && row.kind == Kind::Pos;
            for &m in self.levels {
                let k = level_of(m);
                let q: Vec<(f32, f64)> = q_best[f]
                    .iter()
                    .filter(|(_, qq, _)| m <= *qq)
                    .map(|(t, _, b)| (b[k], *t))
                    .collect();
                let t: Vec<f32> = t_by_film[f]
                    .iter()
                    .map(|b| b[k])
                    .filter(|s| *s > NEG)
                    .collect();
                let pairs = if m == self.align_quality {
                    raw_pairs[f]
                        .iter()
                        .filter(|p| p.3 >= k)
                        .map(|p| (p.0, p.1, p.2))
                        .collect()
                } else {
                    Vec::new()
                };
                recs.push(PairRec {
                    clip: row.clip.clone(),
                    film: meta.films[f].clone(),
                    label,
                    category: row.transform.clone(),
                    quality: m,
                    truth: if label { truth.clone() } else { None },
                    q_best: q,
                    t_best: t,
                    n_target: meta.count[f][k],
                    pairs,
                });
            }
        }
        Ok((obs, recs))
    }
}

// ------------------------------------------------------------------------------------------------
// Parallelität

/// Wendet `f` auf alle Elemente mit `jobs` Threads an; Ergebnisse in der Reihenfolge von `items`.
pub fn parallel_map<T: Sync, R: Send>(
    items: &[T],
    jobs: usize,
    f: impl Fn(usize, &T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..jobs.clamp(1, items.len().max(1)) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let r = f(i, item);
                    *slots[i].lock().unwrap() = Some(r);
                }
            });
        }
    });
    slots
        .into_iter()
        .map(|m| m.into_inner().unwrap().expect("Ergebnis fehlt"))
        .collect()
}

// ------------------------------------------------------------------------------------------------
// Korpus und PDQ-Lieferant

/// Gelesener Korpus (`manifest.tsv`, `holdouts.tsv`, `films.tsv`).
pub struct Corpus {
    pub dir: PathBuf,
    pub manifest: Vec<ManifestRow>,
    pub holdouts: Vec<Holdout>,
    pub films: Vec<Film>,
}

impl Corpus {
    pub fn load(dir: &Path) -> Result<Self> {
        let read = |name: &str| -> Result<String> {
            std::fs::read_to_string(dir.join(name))
                .with_context(|| format!("{} lesen", dir.join(name).display()))
        };
        let manifest = parse_manifest(&read("manifest.tsv")?).context("manifest.tsv")?;
        let holdouts = parse_holdouts(&read("holdouts.tsv")?).context("holdouts.tsv")?;
        // films.tsv ist nur Information.
        let films = match std::fs::read_to_string(dir.join("films.tsv")) {
            Ok(text) => parse_films(&text).context("films.tsv")?,
            Err(_) => Vec::new(),
        };
        Ok(Self {
            dir: dir.to_owned(),
            manifest,
            holdouts,
            films,
        })
    }

    pub fn clip_path(&self, clip: &str) -> PathBuf {
        self.dir.join("clips").join(clip)
    }
}

/// Stand der Videokette für den Hash-Cache. Einträge mit anderem Stand (auch alte ohne das Feld, Wert 0, aus der
/// Zeit der ffmpeg-Kette) gelten nicht als Treffer: Sie könnten Videos enthalten, die die neue Kette ablehnt.
const FRONTEND: u32 = 1;

/// Inhalt einer Cache-Datei `<corpus>/pdq/<clip>.json`.
#[derive(Serialize, Deserialize)]
struct HashCache {
    /// Siehe [`FRONTEND`]; fehlt das Feld, ist es 0.
    #[serde(default)]
    frontend: u32,
    seconds_per_hash: f64,
    downsample: Option<(u32, u32)>,
    frames: Vec<FrameHash>,
}

/// Hasht einen Clip oder liest das Ergebnis aus dem Cache (gültig nur bei gleicher Abtastung).
fn cached_hash(video: &Path, cache: &Path, sampling: Sampling) -> Result<Vec<FrameHash>> {
    if let Ok(text) = std::fs::read(cache)
        && let Ok(c) = serde_json::from_slice::<HashCache>(&text)
        && c.frontend == FRONTEND
        && c.seconds_per_hash == sampling.seconds_per_hash
        && c.downsample == sampling.downsample
    {
        return Ok(c.frames);
    }
    let frames = hash_video(video, sampling)?;
    if let Some(dir) = cache.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = cache.with_extension("json.tmp");
    let body = serde_json::to_vec(&HashCache {
        frontend: FRONTEND,
        seconds_per_hash: sampling.seconds_per_hash,
        downsample: sampling.downsample,
        frames: frames.clone(),
    })?;
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, cache)?;
    Ok(frames)
}

/// Ergebnis eines Lieferanten: Beobachtungen und Angaben zur Darstellung.
pub struct SourceData {
    /// Kurzname für Dateinamen (`pdq`, `emb_i8`, `emb_f32`).
    pub name: String,
    pub scale: Scale,
    /// Alle Schwellen des Sweeps, aufsteigend (Score >= Schwelle).
    pub thrs: Vec<f32>,
    /// Qualitätsstufen der Beobachtungen.
    pub levels: Vec<u8>,
    /// Schwellen für die Übersichtstabellen im Bericht.
    pub report_thrs: Vec<f32>,
    /// Heutige Standardschwelle.
    pub default_thr: f32,
    pub frames: Vec<FrameObs>,
    pub pairs: Vec<PairRec>,
    /// Hinweise für den Bericht (übersprungene Clips usw.).
    pub notes: Vec<String>,
}

/// Skala der Scores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    /// Score = 256 - Hamming-Distanz.
    Pdq,
    /// Score = Kosinus-Ähnlichkeit.
    Cosine,
}

impl Scale {
    pub fn label(&self, thr: f32) -> String {
        match self {
            Scale::Pdq => format!("d<={}", (256.0 - thr).round() as i32),
            Scale::Cosine => format!("{thr:.3}"),
        }
    }
}

/// Einstellungen für [`eval_pdq`].
pub struct PdqEvalOptions<'a> {
    pub corpus: &'a Corpus,
    pub index: &'a Path,
    pub sampling: Sampling,
    pub merge_distance: Option<u32>,
    pub jobs: usize,
    /// Stufe, auf der `pairs` für das Alignment gefüllt werden.
    pub align_quality: u8,
}

/// Größter Radius der PDQ-Suche (Schwelle d <= 80; über 47 sucht der Index linear, siehe `Index::search`).
pub const PDQ_MAX_D: u32 = 80;

/// PDQ-Lieferant: hasht die Clips (mit Cache), sucht je Frame im Filmindex und wertet aus.
pub fn eval_pdq(opts: &PdqEvalOptions) -> Result<SourceData> {
    let corpus = opts.corpus;
    let index = Index::load(opts.index)?;
    ensure!(
        index.len() <= u32::MAX as usize,
        "Index zu groß für Frame-IDs"
    );
    let meta = TargetMeta::from_pdq(&index)?;
    eprintln!(
        "Index: {} Filme ({}), {} Frames",
        meta.films.len(),
        meta.films.join(", "),
        index.len()
    );
    for h in &corpus.holdouts {
        if !meta.films.contains(&h.film) {
            eprintln!("Warnung: Hold-out für unbekannten Film {}", h.film);
        }
    }

    let t0 = Instant::now();
    let done = AtomicUsize::new(0);
    let total = corpus.manifest.len();
    let hashed: Vec<Result<Vec<FrameHash>>> =
        parallel_map(&corpus.manifest, opts.jobs, |_, row| {
            let cache = corpus.dir.join("pdq").join(format!("{}.json", row.clip));
            let r = cached_hash(&corpus.clip_path(&row.clip), &cache, opts.sampling)
                .with_context(|| format!("Clip {}", row.clip));
            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_multiple_of(50) || n == total {
                eprintln!("Hashen: {n}/{total} ({:.0} s)", t0.elapsed().as_secs_f64());
            }
            r
        });

    let levels: Vec<u8> = (0..LEVELS as u8).map(|k| k * 10).collect();
    let floor = (256 - PDQ_MAX_D) as f32;
    let ctx = EvalCtx::new(&meta, &corpus.holdouts, &levels, opts.align_quality, floor);
    let items: Vec<(&ManifestRow, &Result<Vec<FrameHash>>)> =
        corpus.manifest.iter().zip(&hashed).collect();
    let t1 = Instant::now();
    let results = parallel_map(&items, opts.jobs, |_, (row, frames)| {
        let frames = match frames {
            Ok(f) => f,
            Err(e) => bail!("{e:#}"),
        };
        let merged;
        let frames: &[FrameHash] = match opts.merge_distance {
            Some(d) => {
                merged = merge_similar(frames, d);
                &merged
            }
            None => frames,
        };
        ctx.evaluate_clip(
            row,
            frames.iter().map(|f| QueryFrame {
                time: f.seconds,
                quality: f.quality,
                hits: index
                    .search(&f.hash, PDQ_MAX_D)
                    .into_iter()
                    .map(|h| ScoredHit {
                        id: h.id,
                        score: (256 - h.distance) as f32,
                    })
                    .collect(),
            }),
        )
    });
    eprintln!("Suche und Auswertung: {:.1} s", t1.elapsed().as_secs_f64());

    let (mut frames, mut pairs, mut notes) = (Vec::new(), Vec::new(), Vec::new());
    for (row, r) in corpus.manifest.iter().zip(results) {
        match r {
            Ok((f, p)) => {
                frames.extend(f);
                pairs.extend(p);
            }
            Err(e) => {
                eprintln!("Warnung: Clip {} übersprungen: {e:#}", row.clip);
                notes.push(format!("Clip {} übersprungen: {e:#}", row.clip));
            }
        }
    }
    ensure!(!frames.is_empty(), "keine auswertbaren Clips");
    Ok(SourceData {
        name: "pdq".into(),
        scale: Scale::Pdq,
        thrs: (0..=PDQ_MAX_D).rev().map(|d| (256 - d) as f32).collect(),
        levels,
        report_thrs: [10, 15, 20, 25, 28, 31, 34, 37, 40, 47, 56, 64, 80]
            .iter()
            .map(|d| (256 - d) as f32)
            .collect(),
        default_thr: 225.0,
        frames,
        pairs,
        notes,
    })
}

// ------------------------------------------------------------------------------------------------
// Embedding-Lieferant

/// Kleinste Schwelle des Embedding-Rasters (Kosinus).
pub const EMB_MIN_THR: f32 = 0.80;
/// Zahl der Rasterpunkte 0,800, 0,805, ..., 0,995.
pub const EMB_GRID: usize = 40;
/// Heutige Standardschwelle der Embedding-Suche (CLI `--threshold`).
pub const EMB_DEFAULT_THR: f32 = 0.90;

/// Schwelle des Rasterpunkts `i` (ganzzahlig gerechnet, damit Vergleiche exakt sind).
pub fn emb_thr(i: usize) -> f32 {
    (800 + 5 * i) as f32 / 1000.0
}

/// Größter Zeitabstand, mit dem ein Embedding-Frame einem PDQ-Frame zugeordnet wird (Sekunden).
const QUALITY_TOLERANCE: f64 = 0.11;

/// PDQ-Qualität zu den Embedding-Frames: Embeddings haben keine eigene Qualität, aber flache
/// Frames (Schwarzbild, Abspann) sind für beide Verfahren Problemfälle. Die Qualität kommt vom
/// PDQ-Hash des Frames zur selben Zeit (Clips: Hash-Cache mit gleichem Abstand; Filme: dichter
/// PDQ-Index, Zuordnung zum nächsten Frame bis [`QUALITY_TOLERANCE`]).
#[derive(Debug, Default, Clone)]
pub struct EmbQuality {
    /// Clip-Name -> (Sekunden, Qualität), aufsteigend nach Zeit.
    pub clips: HashMap<String, Vec<(f64, u8)>>,
    /// Film-ID -> (Sekunden, Qualität), aufsteigend nach Zeit.
    pub films: HashMap<String, Vec<(f64, u8)>>,
}

/// Qualität des zeitlich nächsten Eintrags in `v` (aufsteigend nach Zeit), falls höchstens `tol`
/// Sekunden entfernt.
pub fn nearest_quality(v: &[(f64, u8)], t: f64, tol: f64) -> Option<u8> {
    let i = v.partition_point(|e| e.0 < t);
    [i.checked_sub(1), Some(i)]
        .into_iter()
        .flatten()
        .filter_map(|k| v.get(k))
        .map(|e| ((e.0 - t).abs(), e.1))
        .filter(|(d, _)| *d <= tol)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, q)| q)
}

/// Liest die Qualitäten für [`eval_emb`]: Filme aus dem PDQ-Index, Clips der Embedding-Teilmenge
/// aus dem Hash-Cache (wird bei Bedarf gefüllt; `sampling` muss dem der Embeddings entsprechen).
pub fn pdq_quality(
    corpus: &Corpus,
    pdq_index: &Path,
    sampling: Sampling,
    jobs: usize,
) -> Result<EmbQuality> {
    let index = Index::load(pdq_index)?;
    let meta = TargetMeta::from_pdq(&index)?;
    let mut films: HashMap<String, Vec<(f64, u8)>> = HashMap::new();
    for id in 0..index.len() {
        let f = &meta.films[meta.film_of[id] as usize];
        films
            .entry(f.clone())
            .or_default()
            .push((meta.time[id], meta.quality[id]));
    }
    for v in films.values_mut() {
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    let rows: Vec<&ManifestRow> = corpus.manifest.iter().filter(|r| r.emb).collect();
    let hashed = parallel_map(&rows, jobs, |_, row| {
        let cache = corpus.dir.join("pdq").join(format!("{}.json", row.clip));
        cached_hash(&corpus.clip_path(&row.clip), &cache, sampling)
            .map(|f| f.iter().map(|h| (h.seconds, h.quality)).collect::<Vec<_>>())
            .with_context(|| format!("Clip {}", row.clip))
    });
    let mut clips = HashMap::new();
    for (row, h) in rows.iter().zip(hashed) {
        // Lehnt die Kette einen Clip ab, fehlt nur seine Qualität (0); der Clip selbst wird beim Einbetten
        // übersprungen und im Bericht vermerkt.
        let mut v = match h {
            Ok(v) => v,
            Err(e) => {
                eprintln!("Warnung: Qualität für Clip {} fehlt: {e:#}", row.clip);
                continue;
            }
        };
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        clips.insert(row.clip.clone(), v);
    }
    Ok(EmbQuality { clips, films })
}

/// Clips der Embedding-Teilmenge (`emb = 1`) mit ihren Embeddings.
pub struct ClipEmbeddings {
    /// Zeilen des Manifests (Index in `Corpus::manifest`) und ihr Ergebnis.
    pub rows: Vec<(usize, Result<Vec<FrameEmbedding>>)>,
    /// Sekunden für das Einbetten (bei reinem Cache-Lauf nahezu 0).
    pub seconds: f64,
}

/// Bettet die Clips mit `emb = 1` ein (über den Cache). Nacheinander, weil das Modell selbst
/// mehrere Kerne nutzt und der Speicher knapp ist.
pub fn embed_clips(
    corpus: &Corpus,
    embedder: &Embedder,
    step: f64,
    cache_dir: &Path,
) -> ClipEmbeddings {
    let t0 = Instant::now();
    let todo: Vec<usize> = corpus
        .manifest
        .iter()
        .enumerate()
        .filter(|(_, r)| r.emb)
        .map(|(i, _)| i)
        .collect();
    let mut rows = Vec::new();
    for (n, &i) in todo.iter().enumerate() {
        let row = &corpus.manifest[i];
        let r = cached_embed_video(embedder, &corpus.clip_path(&row.clip), step, cache_dir)
            .with_context(|| format!("Clip {}", row.clip));
        rows.push((i, r));
        let n = n + 1;
        if n.is_multiple_of(25) || n == todo.len() {
            eprintln!(
                "Embeddings: {n}/{} ({:.0} s)",
                todo.len(),
                t0.elapsed().as_secs_f64()
            );
        }
    }
    ClipEmbeddings {
        rows,
        seconds: t0.elapsed().as_secs_f64(),
    }
}

/// Wertet vorhandene Clip-Embeddings gegen einen Embedding-Index aus. `name` ist der Kurzname
/// (`emb_i8`, `emb_f32`). Je Anfrage-Frame wird der ganze Index durchsucht; Scores unter
/// [`EMB_MIN_THR`] zählen nicht. Mit `quality = Some((q, m))` gelten die Stufen 0 und `m`
/// (Qualität aus PDQ, siehe [`EmbQuality`]), sonst nur Stufe 0.
pub fn eval_emb(
    corpus: &Corpus,
    clips: &ClipEmbeddings,
    index: &EmbIndex,
    name: &str,
    jobs: usize,
    quality: Option<(&EmbQuality, u8)>,
) -> Result<SourceData> {
    ensure!(
        index.len() <= u32::MAX as usize,
        "Index zu groß für Frame-IDs"
    );
    let meta = TargetMeta::from_emb(index, quality.map(|q| q.0))?;
    eprintln!(
        "Embedding-Index {name}: {} Filme ({}), {} Frames",
        meta.films.len(),
        meta.films.join(", "),
        index.len()
    );
    let min_q = quality.map_or(0, |q| q.1);
    let mut levels = vec![0u8];
    if min_q > 0 {
        levels.push(min_q);
    }
    let ctx = EvalCtx::new(&meta, &corpus.holdouts, &levels, min_q, EMB_MIN_THR);
    let t1 = Instant::now();
    let results = parallel_map(&clips.rows, jobs, |_, (i, emb)| {
        let row = &corpus.manifest[*i];
        let emb = match emb {
            Ok(e) => e,
            Err(e) => bail!("{e:#}"),
        };
        ctx.evaluate_clip(
            row,
            emb.iter().map(|f| QueryFrame {
                time: f.seconds,
                quality: quality
                    .and_then(|q| q.0.clips.get(&row.clip))
                    .and_then(|v| nearest_quality(v, f.seconds, QUALITY_TOLERANCE))
                    .unwrap_or(0),
                hits: index
                    .search(&f.vector, EMB_MIN_THR)
                    .into_iter()
                    .map(|h| ScoredHit {
                        id: h.id,
                        score: h.score,
                    })
                    .collect(),
            }),
        )
    });
    eprintln!(
        "Suche und Auswertung ({name}): {:.1} s",
        t1.elapsed().as_secs_f64()
    );
    let (mut frames, mut pairs, mut notes) = (Vec::new(), Vec::new(), Vec::new());
    for ((i, _), r) in clips.rows.iter().zip(results) {
        match r {
            Ok((f, p)) => {
                frames.extend(f);
                pairs.extend(p);
            }
            Err(e) => {
                let clip = &corpus.manifest[*i].clip;
                eprintln!("Warnung: Clip {clip} übersprungen: {e:#}");
                notes.push(format!("Clip {clip} übersprungen: {e:#}"));
            }
        }
    }
    ensure!(!frames.is_empty(), "keine auswertbaren Clips ({name})");
    let report_thrs: Vec<f32> = [0, 10, 16, 20, 24, 28, 32, 36, 39]
        .into_iter()
        .map(emb_thr)
        .collect();
    Ok(SourceData {
        name: name.into(),
        scale: Scale::Cosine,
        thrs: (0..EMB_GRID).map(emb_thr).collect(),
        levels,
        report_thrs,
        default_thr: EMB_DEFAULT_THR,
        frames,
        pairs,
        notes,
    })
}

// ------------------------------------------------------------------------------------------------
// Analyse und Bericht (quellenunabhängig)

/// Einstellungen für [`analyze`].
pub struct AnalysisOptions {
    pub max_fpr: f64,
    /// Stufe für Empfehlung, Clip-Ebene und Alignment.
    pub min_quality: u8,
    /// `min_share`-Werte der Clip-Ebene.
    pub shares: Vec<f64>,
    /// Raster `offset_tolerance` x `max_gap` x `min_matches` statt nur der Standardkonfiguration.
    pub align_grid: bool,
    pub jobs: usize,
    /// Quellfilm je Clip (für Leave-one-film-out); leer = ohne diese Auswertung. Clips ohne
    /// Eintrag (synthetisch) bleiben in jeder Runde.
    pub clip_film: HashMap<String, String>,
}

/// Erlaubte Verschiebung einer Empfehlung bei Leave-one-film-out: 2 Bit bzw. 0,01 Kosinus.
pub fn loo_tolerance(scale: Scale) -> f32 {
    match scale {
        Scale::Pdq => 2.0,
        Scale::Cosine => 0.0101,
    }
}

fn roc_table(src: &SourceData, rows: &[(u8, Vec<RocRow>)]) -> Table {
    let mut t = Table::new(&[
        "quality",
        "category",
        "thr",
        "label",
        "n",
        "n_pos",
        "tp",
        "tpr",
        "fp_cross",
        "fpr_cross",
        "fpr_cross_lo",
        "fpr_cross_hi",
        "fp_same",
        "fpr_same",
    ]);
    for (q, rs) in rows {
        for r in rs {
            let (lo, hi) = wilson(r.fp_cross, r.n, 1.96);
            t.push(vec![
                q.to_string(),
                r.category.clone(),
                num(r.thr as f64),
                src.scale.label(r.thr),
                r.n.to_string(),
                r.n_pos.to_string(),
                r.tp.to_string(),
                rate(r.tpr()),
                r.fp_cross.to_string(),
                rate(r.fpr_cross()),
                rate(Some(lo)),
                rate(Some(hi)),
                r.fp_same.to_string(),
                rate(r.fpr_same()),
            ]);
        }
    }
    t
}

fn pair_table(src: &SourceData, rows: &[(u8, Vec<PairRow>)]) -> Table {
    let mut t = Table::new(&[
        "quality",
        "category",
        "thr",
        "label",
        "min_share",
        "tp",
        "fp",
        "tn",
        "fn",
        "precision",
        "recall",
        "f1",
        "fpr",
    ]);
    for (q, rs) in rows {
        for r in rs {
            t.push(vec![
                q.to_string(),
                r.category.clone(),
                num(r.thr as f64),
                src.scale.label(r.thr),
                num(r.min_share),
                r.c.tp.to_string(),
                r.c.fp.to_string(),
                r.c.tn.to_string(),
                r.c.fn_.to_string(),
                rate(r.c.precision()),
                rate(r.c.recall()),
                rate(r.c.f1()),
                rate(r.c.fpr()),
            ]);
        }
    }
    t
}

fn align_table(src: &SourceData, rows: &[AlignRow]) -> Table {
    let mut t = Table::new(&[
        "category",
        "thr",
        "label",
        "offset_tolerance",
        "max_gap",
        "min_matches",
        "n_pos",
        "hits",
        "recall",
        "start_err_median",
        "start_err_p95",
        "speed_err_median",
        "speed_err_p95",
        "segments_per_pos",
        "n_neg",
        "false_segments",
        "false_recs",
    ]);
    for r in rows {
        t.push(vec![
            r.category.clone(),
            num(r.thr as f64),
            src.scale.label(r.thr),
            num(r.config.offset_tolerance),
            num(r.config.max_gap),
            r.config.min_matches.to_string(),
            r.n_pos.to_string(),
            r.hits.to_string(),
            rate(r.recall()),
            secs(r.start_median),
            secs(r.start_p95),
            secs(r.speed_median),
            secs(r.speed_p95),
            format!("{:.2}", r.segments_per_pos),
            r.n_neg.to_string(),
            r.false_segments.to_string(),
            r.false_recs.to_string(),
        ]);
    }
    t
}

fn find_row<'a>(rows: &'a [RocRow], category: &str, thr: f32) -> Option<&'a RocRow> {
    rows.iter().find(|r| r.category == category && r.thr == thr)
}

fn categories(rows: &[RocRow]) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for r in rows {
        if !v.contains(&r.category) {
            v.push(r.category.clone());
        }
    }
    v
}

fn point_row(src: &SourceData, name: &str, r: &RocRow) -> Vec<String> {
    let (lo, hi) = wilson(r.fp_cross, r.n, 1.96);
    vec![
        name.to_owned(),
        src.scale.label(r.thr),
        rate(r.tpr()),
        format!(
            "{} [{}, {}]",
            rate(r.fpr_cross()),
            rate(Some(lo)),
            rate(Some(hi))
        ),
        rate(r.fpr_same()),
        rate(r.confusion().f1()),
    ]
}

/// Schwelle eines Punkts oder "-".
fn thr_str(src: &SourceData, r: Option<&RocRow>) -> String {
    r.map_or("-".into(), |r| src.scale.label(r.thr))
}

/// Leave-one-film-out-Tabelle (CSV-Fassung und Markdown-Fassung samt Urteil). `None` ohne
/// Zuordnung Clip -> Film.
fn loo_table(
    src: &SourceData,
    opts: &AnalysisOptions,
    q: u8,
    rec: &Recommendation,
    pair_rec: &[(f64, Option<PairRow>)],
) -> Result<Option<(Table, String)>> {
    let mut films: Vec<&String> = opts.clip_film.values().collect();
    films.sort();
    films.dedup();
    if films.len() < 2 {
        return Ok(None);
    }
    let tol = loo_tolerance(src.scale);
    let mut header = vec![
        "ohne Film".to_owned(),
        "Schwelle FPR-Punkt".to_owned(),
        "Schwelle max-F1".to_owned(),
    ];
    header.extend(
        opts.shares
            .iter()
            .map(|s| format!("Clip-Schwelle min_share {s}")),
    );
    header.extend([
        "max Verschiebung".to_owned(),
        "innerhalb Toleranz".to_owned(),
    ]);
    let mut csv = Table {
        header: header.clone(),
        rows: Vec::new(),
    };
    let mut md = Table {
        header,
        rows: Vec::new(),
    };
    let base_thr = |r: &Option<RocRow>| r.as_ref().map(|r| r.thr);
    let mut base_row = vec![
        "(alle Filme)".to_owned(),
        thr_str(src, rec.fpr_point.as_ref()),
        thr_str(src, rec.f1_point.as_ref()),
    ];
    for (_, p) in pair_rec {
        base_row.push(thr_str_pair(src, p.as_ref()));
    }
    base_row.extend(["-".into(), "-".into()]);
    md.push(base_row);
    let mut worst = 0.0f32;
    let mut missing = false;
    for film in films {
        let keep = |clip: &str| opts.clip_film.get(clip) != Some(film);
        let frames: Vec<FrameObs> = src
            .frames
            .iter()
            .filter(|o| o.quality == q && keep(&o.clip))
            .cloned()
            .collect();
        let r = recommend(&sweep_frames(&frames, &src.thrs, q), opts.max_fpr);
        drop(frames);
        let recs: Vec<PairRec> = src
            .pairs
            .iter()
            .filter(|r| r.quality == q && keep(&r.clip))
            .map(|r| PairRec {
                pairs: Vec::new(),
                ..r.clone()
            })
            .collect();
        let pr = recommend_pairs(
            &sweep_pairs(&recs, &src.thrs, &opts.shares, q),
            opts.max_fpr,
        );
        let mut row = vec![
            film.clone(),
            thr_str(src, r.fpr_point.as_ref()),
            thr_str(src, r.f1_point.as_ref()),
        ];
        let mut shift = 0.0f32;
        let mut gone = false;
        let mut cmp = |a: Option<f32>, b: Option<f32>| match (a, b) {
            (Some(a), Some(b)) => shift = shift.max((a - b).abs()),
            (None, None) => {}
            _ => gone = true,
        };
        cmp(base_thr(&rec.fpr_point), base_thr(&r.fpr_point));
        cmp(base_thr(&rec.f1_point), base_thr(&r.f1_point));
        for ((_, base), (_, now)) in pair_rec.iter().zip(&pr) {
            row.push(thr_str_pair(src, now.as_ref()));
            cmp(base.as_ref().map(|p| p.thr), now.as_ref().map(|p| p.thr));
        }
        // Spalten: erst FPR/F1, dann die Clip-Schwellen.
        worst = worst.max(shift);
        missing |= gone;
        let ok = !gone && shift <= tol;
        let unit = |x: f32| match src.scale {
            Scale::Pdq => format!("{x:.0} Bit"),
            Scale::Cosine => format!("{x:.3}"),
        };
        row.push(if gone {
            "Punkt fehlt".into()
        } else {
            unit(shift)
        });
        row.push(if ok { "ja".into() } else { "nein".into() });
        csv.push(row.clone());
        md.push(row);
    }
    let verdict = format!(
        "Größte Verschiebung einer Empfehlung: {}{} (Toleranz {}). Stabilitätsbedingung {}.",
        match src.scale {
            Scale::Pdq => format!("{worst:.0} Bit"),
            Scale::Cosine => format!("{worst:.3}"),
        },
        if missing {
            ", mindestens ein Punkt fehlt"
        } else {
            ""
        },
        match src.scale {
            Scale::Pdq => "2 Bit".to_owned(),
            Scale::Cosine => "0,01".to_owned(),
        },
        if !missing && worst <= tol {
            "erfüllt"
        } else {
            "NICHT erfüllt"
        }
    );
    let mut text = String::new();
    writeln!(
        text,
        "### Leave-one-film-out (Qualität {q})\n\nJe Zeile ohne alle Clips des genannten Films neu empfohlen \
         (FPR <= {:.1e}; Clip-Ebene je min_share). Gegenüber der Zeile \"alle Filme\" soll sich keine \
         Schwelle um mehr als die Toleranz verschieben.\n",
        opts.max_fpr
    )?;
    text.push_str(&md.to_markdown());
    writeln!(text, "\n{verdict}\n")?;
    Ok(Some((csv, text)))
}

fn thr_str_pair(src: &SourceData, p: Option<&PairRow>) -> String {
    p.map_or("-".into(), |p| src.scale.label(p.thr))
}

/// Schreibt `frames_`, `roc_`, `pairs_`, `align_<name>.csv` nach `out` und liefert den
/// Markdown-Abschnitt dieser Quelle für `report.md`.
pub fn analyze(src: &SourceData, opts: &AnalysisOptions, out: &Path) -> Result<String> {
    std::fs::create_dir_all(out)?;
    let name = &src.name;
    let q = opts.min_quality;

    // Rohbeobachtungen.
    let mut ft = Table::new(&[
        "clip",
        "category",
        "quality",
        "q_time",
        "genuine",
        "imp_cross",
        "imp_same",
    ]);
    for o in &src.frames {
        ft.push(vec![
            o.clip.clone(),
            o.category.clone(),
            o.quality.to_string(),
            num(o.q_time),
            o.genuine.map_or(String::new(), |g| g.to_string()),
            o.imp_cross.to_string(),
            o.imp_same.to_string(),
        ]);
    }
    write_csv(&out.join(format!("frames_{name}.csv")), &ft)?;
    drop(ft);

    // Frame-Ebene.
    let roc: Vec<(u8, Vec<RocRow>)> = src
        .levels
        .iter()
        .map(|&m| (m, sweep_frames(&src.frames, &src.thrs, m)))
        .collect();
    write_csv(&out.join(format!("roc_{name}.csv")), &roc_table(src, &roc))?;
    let roc_q: &[RocRow] = roc
        .iter()
        .find(|(m, _)| *m == q)
        .map_or(&[], |(_, r)| r.as_slice());
    let rec = recommend(roc_q, opts.max_fpr);

    // Clip-Ebene.
    let pr: Vec<(u8, Vec<PairRow>)> = src
        .levels
        .iter()
        .map(|&m| (m, sweep_pairs(&src.pairs, &src.thrs, &opts.shares, m)))
        .collect();
    write_csv(
        &out.join(format!("pairs_{name}.csv")),
        &pair_table(src, &pr),
    )?;
    let pr_q: Vec<PairRow> = pr
        .iter()
        .find(|(m, _)| *m == q)
        .map(|(_, r)| r.clone())
        .unwrap_or_default();
    let pair_rec = recommend_pairs(&pr_q, opts.max_fpr);

    // Anteile je Clip und Film bei der Standardschwelle (zum Abgleich mit `index query`).
    let mut ct = Table::new(&[
        "clip",
        "film",
        "label",
        "category",
        "query_in_target",
        "target_in_query",
        "n_query",
        "n_target",
    ]);
    for r in src.pairs.iter().filter(|r| r.quality == q) {
        let hits = r.q_best.iter().filter(|b| b.0 >= src.default_thr).count();
        let tgt = r.t_best.iter().filter(|&&s| s >= src.default_thr).count();
        ct.push(vec![
            r.clip.clone(),
            r.film.clone(),
            r.label.to_string(),
            r.category.clone(),
            rate_full(ratio(hits, r.q_best.len())),
            rate_full(ratio(tgt, r.n_target)),
            r.q_best.len().to_string(),
            r.n_target.to_string(),
        ]);
    }
    write_csv(&out.join(format!("clips_{name}.csv")), &ct)?;
    drop(ct);

    // Leave-one-film-out: Empfehlungen ohne die Clips je eines Films.
    let loo = loo_table(src, opts, q, &rec, &pair_rec)?;
    if let Some((t, _)) = &loo {
        write_csv(&out.join(format!("loo_{name}.csv")), t)?;
    }

    // Alignment.
    let mut thrs = vec![src.default_thr];
    for p in [&rec.fpr_point, &rec.f1_point].into_iter().flatten() {
        if !thrs.contains(&p.thr) {
            thrs.push(p.thr);
        }
    }
    let recs_q: Vec<&PairRec> = src.pairs.iter().filter(|r| r.quality == q).collect();
    let has_pairs = recs_q.iter().any(|r| !r.pairs.is_empty());
    let mut cells: Vec<(f32, AlignConfig)> = Vec::new();
    let std_cfg = AlignConfig::default();
    for &thr in &thrs {
        cells.push((thr, std_cfg));
        if opts.align_grid {
            for tol in [1.0, 2.0, 3.0] {
                for gap in [2.0, 3.0, 5.0] {
                    for min in [2, 3, 5] {
                        let c = AlignConfig {
                            offset_tolerance: tol,
                            max_gap: gap,
                            min_matches: min,
                        };
                        if (tol, gap, min)
                            != (
                                std_cfg.offset_tolerance,
                                std_cfg.max_gap,
                                std_cfg.min_matches,
                            )
                        {
                            cells.push((thr, c));
                        }
                    }
                }
            }
        }
    }
    let t_align = Instant::now();
    let aligned: Vec<Result<Vec<AlignRow>>> = if has_pairs {
        parallel_map(&cells, opts.jobs, |_, (thr, cfg)| {
            eval_align_categories(recs_q.iter().copied(), *thr, *cfg)
        })
    } else {
        cells.iter().map(|_| Ok(Vec::new())).collect()
    };
    let mut align_rows: Vec<AlignRow> = Vec::new();
    for r in aligned {
        align_rows.extend(r?);
    }
    eprintln!(
        "Alignment-Auswertung: {:.1} s",
        t_align.elapsed().as_secs_f64()
    );
    write_csv(
        &out.join(format!("align_{name}.csv")),
        &align_table(src, &align_rows),
    )?;

    // Bericht.
    let mut md = String::new();
    let l = |thr: f32| src.scale.label(thr);
    writeln!(md, "## Quelle {name}\n")?;
    let n_clips = {
        let mut c: Vec<&str> = src.frames.iter().map(|o| o.clip.as_str()).collect();
        c.sort_unstable();
        c.dedup();
        c.len()
    };
    writeln!(
        md,
        "{n_clips} Clips, {} Frame-Beobachtungen, Mindestqualität {q} (Empfehlung, Clip-Ebene, \
         Alignment), Standardschwelle {}, Ziel-FPR {:.1e}. Treffer = Score >= Schwelle.\n",
        src.frames.iter().filter(|o| o.quality == q).count(),
        l(src.default_thr),
        opts.max_fpr
    )?;
    for n in &src.notes {
        writeln!(md, "- Hinweis: {n}")?;
    }
    if !src.notes.is_empty() {
        writeln!(md)?;
    }

    writeln!(md, "### Empfehlung (Frame-Ebene, gesamt ohne samefilm)\n")?;
    let mut t = Table::new(&[
        "Punkt",
        "Schwelle",
        "TPR",
        "FPR cross [95 % Wilson]",
        "FPR same",
        "F1",
    ]);
    if let Some(r) = &rec.fpr_point {
        t.push(point_row(src, "kleinste Schwelle mit FPR <= Ziel", r));
    }
    if let Some(r) = &rec.f1_point {
        t.push(point_row(src, "maximales F1", r));
    }
    if let Some(r) = find_row(roc_q, TOTAL, src.default_thr) {
        t.push(point_row(src, "heutiger Standard", r));
    }
    md.push_str(&t.to_markdown());
    for w in &rec.warnings {
        writeln!(md, "\nWarnung: {w}")?;
    }
    writeln!(
        md,
        "\nF1 auf Frame-Ebene: Positive = Frames positiver Clips gegen ihre Wahrheit, Negative = alle \
         Frames gegen fremde Filme; die Frames sind nicht unabhängig (Intervalle eher zu eng).\n"
    )?;

    writeln!(md, "### Qualitätsraster (gesamt: TPR / FPR cross)\n")?;
    let mut hdr = vec!["min_quality".to_owned()];
    hdr.extend(src.report_thrs.iter().map(|&t| l(t)));
    let mut t = Table {
        header: hdr,
        rows: Vec::new(),
    };
    for (m, rs) in &roc {
        let mut row = vec![m.to_string()];
        for &thr in &src.report_thrs {
            row.push(find_row(rs, TOTAL, thr).map_or("-".into(), |r| {
                format!("{} / {}", rate(r.tpr()), rate(r.fpr_cross()))
            }));
        }
        t.push(row);
    }
    md.push_str(&t.to_markdown());

    let cats = categories(roc_q);
    for (title, pick) in [
        ("TPR je Kategorie", 0),
        ("FPR cross je Kategorie (Frames gegen fremde Filme)", 1),
        (
            "FPR same je Kategorie (eigener Film außerhalb der Wahrheit +-10 s)",
            2,
        ),
    ] {
        writeln!(md, "\n### {title} (Qualität {q})\n")?;
        let mut hdr = vec!["Kategorie".to_owned(), "Frames".to_owned()];
        hdr.extend(src.report_thrs.iter().map(|&t| l(t)));
        let mut t = Table {
            header: hdr,
            rows: Vec::new(),
        };
        for c in &cats {
            let n = find_row(roc_q, c, src.report_thrs[0]).map_or(0, |r| r.n);
            if pick == 0 && find_row(roc_q, c, src.report_thrs[0]).is_none_or(|r| r.n_pos == 0) {
                continue;
            }
            let mut row = vec![c.clone(), n.to_string()];
            for &thr in &src.report_thrs {
                row.push(match find_row(roc_q, c, thr) {
                    None => "-".into(),
                    Some(r) => match pick {
                        0 => rate(r.tpr()),
                        1 => rate(r.fpr_cross()),
                        _ => rate(r.fpr_same()),
                    },
                });
            }
            t.push(row);
        }
        md.push_str(&t.to_markdown());
    }

    // Clip-Ebene.
    writeln!(
        md,
        "\n### Clip-Ebene (Qualität {q}): Recall je Kategorie bei Standardschwelle {}\n",
        l(src.default_thr)
    )?;
    let mut hdr = vec!["Kategorie".to_owned()];
    hdr.extend(opts.shares.iter().map(|s| format!("min_share {s}")));
    let mut t = Table {
        header: hdr,
        rows: Vec::new(),
    };
    let pcats: Vec<String> = {
        let mut v: Vec<String> = Vec::new();
        for r in &pr_q {
            if !v.contains(&r.category) {
                v.push(r.category.clone());
            }
        }
        v
    };
    for c in &pcats {
        let mut row = vec![c.clone()];
        for &s in &opts.shares {
            row.push(
                pr_q.iter()
                    .find(|r| &r.category == c && r.thr == src.default_thr && r.min_share == s)
                    .map_or("-".into(), |r| {
                        // Positive Kategorien: Recall, Negative: FPR.
                        if r.c.tp + r.c.fn_ > 0 {
                            format!("R {}", rate(r.c.recall()))
                        } else {
                            format!("FPR {}", rate(r.c.fpr()))
                        }
                    }),
            );
        }
        t.push(row);
    }
    md.push_str(&t.to_markdown());
    writeln!(
        md,
        "\nR = Recall (Clip gegen Quellfilm), FPR = Anteil der Clip-gegen-Film-Paare ohne Wahrheit mit Vorhersage \"positiv\" \
         (jeder Clip zählt gegen jeden Film, positive Clips auch gegen die fremden Filme).\n"
    )?;

    writeln!(
        md,
        "### Clip-Ebene gesamt bei Standardschwelle und empfohlener Schwelle\n"
    )?;
    let mut t = Table::new(&[
        "Schwelle",
        "min_share",
        "Precision",
        "Recall",
        "F1",
        "FPR [95 % Wilson]",
    ]);
    let mut shown: Vec<f32> = vec![src.default_thr];
    if let Some(p) = &rec.fpr_point
        && p.thr != src.default_thr
    {
        shown.push(p.thr);
    }
    for thr in shown {
        for &s in &opts.shares {
            if let Some(r) = pr_q
                .iter()
                .find(|r| r.category == TOTAL && r.thr == thr && r.min_share == s)
            {
                let (lo, hi) = wilson(r.c.fp, r.c.fp + r.c.tn, 1.96);
                t.push(vec![
                    l(thr),
                    num(s),
                    rate(r.c.precision()),
                    rate(r.c.recall()),
                    rate(r.c.f1()),
                    format!(
                        "{} [{}, {}]",
                        rate(r.c.fpr()),
                        rate(Some(lo)),
                        rate(Some(hi))
                    ),
                ]);
            }
        }
    }
    md.push_str(&t.to_markdown());

    writeln!(
        md,
        "\n### Clip-Ebene: kleinste Schwelle mit FPR <= {:.1e} je min_share\n",
        opts.max_fpr
    )?;
    let mut t = Table::new(&["min_share", "Schwelle", "Recall", "FPR", "FPR obere Grenze"]);
    for (share, pick) in &pair_rec {
        match pick {
            Some(r) => t.push(vec![
                num(*share),
                l(r.thr),
                rate(r.c.recall()),
                rate(r.c.fpr()),
                rate(Some(wilson(r.c.fp, r.c.fp + r.c.tn, 1.96).1)),
            ]),
            None => t.push(vec![
                num(*share),
                "keine".into(),
                "-".into(),
                "-".into(),
                "-".into(),
            ]),
        }
    }
    md.push_str(&t.to_markdown());
    if pair_rec.iter().any(|(_, p)| {
        p.as_ref()
            .is_some_and(|r| wilson(r.c.fp, r.c.fp + r.c.tn, 1.96).1 > 3.0 * opts.max_fpr)
    }) {
        writeln!(
            md,
            "\nWarnung: zu wenig Negative: bei mindestens einer Zeile liegt die obere Wilson-Grenze über 3 x Ziel-FPR ({:.1e}).",
            3.0 * opts.max_fpr
        )?;
    }

    if let Some((_, text)) = &loo {
        md.push('\n');
        md.push_str(text);
    }

    // Alignment.
    writeln!(md, "\n### Alignment (Qualität {q})\n")?;
    if !has_pairs {
        writeln!(md, "Keine Paare auf der Align-Stufe vorhanden.")?;
    } else {
        let std_row = AlignConfigRow::from(std_cfg);
        for &thr in &thrs {
            writeln!(md, "\nStandardkonfiguration bei Schwelle {}:\n", l(thr))?;
            let mut t = Table::new(&[
                "Kategorie",
                "Positive",
                "Recall",
                "Startfehler med/p95 [s]",
                "Tempofehler med/p95",
                "Segmente je Positiv",
                "Negative",
                "falsche Segmente",
            ]);
            for r in align_rows
                .iter()
                .filter(|r| r.thr == thr && r.config == std_row)
            {
                t.push(vec![
                    r.category.clone(),
                    r.n_pos.to_string(),
                    rate(r.recall()),
                    format!("{} / {}", secs(r.start_median), secs(r.start_p95)),
                    format!("{} / {}", secs(r.speed_median), secs(r.speed_p95)),
                    format!("{:.2}", r.segments_per_pos),
                    r.n_neg.to_string(),
                    format!("{} ({} Paare)", r.false_segments, r.false_recs),
                ]);
            }
            md.push_str(&t.to_markdown());
        }
        if opts.align_grid {
            writeln!(md, "\nRaster (gesamt):\n")?;
            let mut t = Table::new(&[
                "Schwelle",
                "offset_tolerance",
                "max_gap",
                "min_matches",
                "Recall",
                "Startfehler p95 [s]",
                "Segmente je Positiv",
                "falsche Segmente",
            ]);
            for r in align_rows.iter().filter(|r| r.category == TOTAL) {
                t.push(vec![
                    l(r.thr),
                    num(r.config.offset_tolerance),
                    num(r.config.max_gap),
                    r.config.min_matches.to_string(),
                    rate(r.recall()),
                    secs(r.start_p95),
                    format!("{:.2}", r.segments_per_pos),
                    r.false_segments.to_string(),
                ]);
            }
            md.push_str(&t.to_markdown());
        }
    }
    Ok(md)
}

/// Schreibt `report.md` aus den Abschnitten der Quellen.
pub fn write_report(out: &Path, corpus: &Corpus, sections: &[String]) -> Result<()> {
    let mut md = String::from("# Kalibrierung: Eval-Bericht\n\n");
    let pos = corpus
        .manifest
        .iter()
        .filter(|r| r.kind == Kind::Pos)
        .count();
    let mut cats: BTreeMap<&str, usize> = BTreeMap::new();
    for r in &corpus.manifest {
        *cats.entry(&r.transform).or_default() += 1;
    }
    writeln!(
        md,
        "Korpus `{}`: {} Clips ({pos} positiv, {} negativ), {} Hold-out-Fenster, {} Filme. \
         Kategorien: {}.\n",
        corpus.dir.display(),
        corpus.manifest.len(),
        corpus.manifest.len() - pos,
        corpus.holdouts.len(),
        corpus.films.len(),
        cats.iter()
            .map(|(k, v)| format!("{k} ({v})"))
            .collect::<Vec<_>>()
            .join(", ")
    )?;
    writeln!(
        md,
        "Methodik: Score höher = ähnlicher (PDQ: 256 - Hamming-Distanz, Embedding: Kosinus). Treffer in Hold-out-Fenstern \
         (+-{HOLDOUT_MARGIN} s) des Quellfilms sind ausgeblendet. `gesamt` enthält alle Kategorien außer \
         `{SAMEFILM}`; `{SAMEFILM}` (Negative aus Hold-out-Fenstern des eigenen Films) wird getrennt \
         ausgewiesen. Echter Treffer: Frame der Wahrheit innerhalb von {GENUINE_WINDOW} s. Mit nur wenigen \
         Filmen sind die Aussagen filmabhängig.\n"
    )?;
    for s in sections {
        md.push_str(s);
        md.push('\n');
    }
    write_markdown(&out.join("report.md"), &md)
}

/// Aufruf von `oxiframe eval`.
pub struct EvalRun {
    pub corpus: PathBuf,
    pub pdq_index: Option<PathBuf>,
    pub emb_index: Vec<PathBuf>,
    pub model: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub out: PathBuf,
    pub max_fpr: f64,
    pub emb_only_subset: bool,
    pub align_grid: bool,
    pub jobs: usize,
    pub min_quality: u8,
    pub sampling: Sampling,
    pub merge_distance: Option<u32>,
}

/// Kurzname einer Embedding-Quelle nach dem Elementtyp des Index.
fn emb_source_name(index: &EmbIndex) -> &'static str {
    match index.dtype() {
        crate::embindex::Dtype::I8 => "emb_i8",
        crate::embindex::Dtype::F32 => "emb_f32",
    }
}

pub fn run_eval(run: &EvalRun) -> Result<()> {
    ensure!(
        run.pdq_index.is_some() || !run.emb_index.is_empty(),
        "weder --pdq-index noch --emb-index angegeben"
    );
    ensure!(
        run.min_quality.is_multiple_of(10) && run.min_quality <= 80,
        "--min-quality muss 0, 10, ..., 80 sein"
    );
    let mut corpus = Corpus::load(&run.corpus)?;
    std::fs::create_dir_all(&run.out)?;
    let jobs = run.jobs.max(1);
    let shares = vec![0.05, 0.1, 0.2, 0.3, 0.5];
    let mut sections = Vec::new();
    let clip_film: HashMap<String, String> = corpus
        .manifest
        .iter()
        .filter_map(|r| r.film.clone().map(|f| (r.clip.clone(), f)))
        .collect();

    if let Some(pdq_index) = &run.pdq_index {
        // Die Teilmenge bei PDQ nur auf Wunsch, damit die Quellen vergleichbar sind.
        let full = corpus.manifest.clone();
        if run.emb_only_subset {
            corpus.manifest.retain(|r| r.emb);
        }
        let src = eval_pdq(&PdqEvalOptions {
            corpus: &corpus,
            index: pdq_index,
            sampling: run.sampling,
            merge_distance: run.merge_distance,
            jobs,
            align_quality: run.min_quality,
        })?;
        let opts = AnalysisOptions {
            max_fpr: run.max_fpr,
            min_quality: run.min_quality,
            shares: shares.clone(),
            align_grid: run.align_grid,
            jobs,
            clip_film: clip_film.clone(),
        };
        sections.push(analyze(&src, &opts, &run.out)?);
        corpus.manifest = full;
    }

    if !run.emb_index.is_empty() {
        let model = run
            .model
            .as_deref()
            .context("--model (oder OXIFRAME_MODEL_DIR) fehlt für den Embedding-Teil")?;
        let cache = match &run.cache_dir {
            Some(d) => d.clone(),
            None => crate::embed::default_cache_dir().context("kein Cache-Ordner (--cache-dir)")?,
        };
        let step = run.sampling.seconds_per_hash;
        ensure!(step > 0.0, "Embedding-Teil braucht --seconds-per-hash > 0");
        let embedder = Embedder::load(model)?;
        let indexes: Vec<EmbIndex> = run
            .emb_index
            .iter()
            .map(|p| EmbIndex::load(p).with_context(|| format!("Index {}", p.display())))
            .collect::<Result<_>>()?;
        let mut names: Vec<&str> = Vec::new();
        for (ix, p) in indexes.iter().zip(&run.emb_index) {
            ix.check_model(embedder.model_id())
                .with_context(|| format!("Index {}", p.display()))?;
            let n = emb_source_name(ix);
            ensure!(!names.contains(&n), "zwei Embedding-Indizes vom Typ {n}");
            names.push(n);
        }
        let clips = embed_clips(&corpus, &embedder, step, &cache);
        drop(embedder);
        // Qualität der Frames aus PDQ, wenn der PDQ-Index mit angegeben ist.
        let quality = match &run.pdq_index {
            Some(p) => Some(pdq_quality(&corpus, p, run.sampling, jobs)?),
            None => None,
        };
        let min_q = if quality.is_some() {
            run.min_quality
        } else {
            0
        };
        let opts = AnalysisOptions {
            max_fpr: run.max_fpr,
            min_quality: min_q,
            shares,
            align_grid: run.align_grid,
            jobs,
            clip_film,
        };
        for (ix, name) in indexes.iter().zip(names) {
            let src = eval_emb(
                &corpus,
                &clips,
                ix,
                name,
                jobs,
                quality.as_ref().map(|q| (q, min_q)),
            )?;
            sections.push(analyze(&src, &opts, &run.out)?);
        }
    }

    write_report(&run.out, &corpus, &sections)?;
    eprintln!("Bericht: {}", run.out.join("report.md").display());
    Ok(())
}

// ------------------------------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;

    fn cache_dir(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("oxiframe-eval-hash-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const SAMPLING: Sampling = Sampling {
        seconds_per_hash: 1.0,
        downsample: None,
    };

    #[test]
    fn old_hash_cache_without_frontend_is_not_used() {
        let dir = cache_dir("old");
        let cache = dir.join("x.json");
        // Altes Format ohne `frontend`; das Video fehlt, ein Treffer wäre also der einzige Weg zu Ok.
        std::fs::write(
            &cache,
            br#"{"seconds_per_hash":1.0,"downsample":null,"frames":[]}"#,
        )
        .unwrap();
        assert!(cached_hash(&dir.join("fehlt.mp4"), &cache, SAMPLING).is_err());
        // Anderer Stand der Kette zählt ebenso nicht.
        std::fs::write(
            &cache,
            br#"{"frontend":0,"seconds_per_hash":1.0,"downsample":null,"frames":[]}"#,
        )
        .unwrap();
        assert!(cached_hash(&dir.join("fehlt.mp4"), &cache, SAMPLING).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn current_hash_cache_is_used() {
        let dir = cache_dir("new");
        let cache = dir.join("x.json");
        let body = format!(
            r#"{{"frontend":{FRONTEND},"seconds_per_hash":1.0,"downsample":null,"frames":[]}}"#
        );
        std::fs::write(&cache, body).unwrap();
        let frames = cached_hash(&dir.join("fehlt.mp4"), &cache, SAMPLING).unwrap();
        assert!(frames.is_empty());
        // Andere Abtastung ist weiterhin kein Treffer.
        let other = Sampling {
            seconds_per_hash: 2.0,
            ..SAMPLING
        };
        assert!(cached_hash(&dir.join("fehlt.mp4"), &cache, other).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hash_cache_writes_frontend() {
        let dir = cache_dir("write");
        let cache = dir.join("sub/x.json");
        let video = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/clips/h264_b3.mp4");
        let frames = cached_hash(&video, &cache, SAMPLING).unwrap();
        assert!(!frames.is_empty());
        let c: HashCache = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        assert_eq!(c.frontend, FRONTEND);
        assert_eq!(FRONTEND, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    const MANIFEST: &str = "clip\tkind\tfilm\tstart\tlen\ttempo\ttransform\tgroup\temb\n\
        a/p1.mp4\tpos\tfa\t12.5\t15\t1\tcrf28\tg1\t1\n\
        p2.mp4\tpos\tfb\t0\t6\t1.04271\tpal\tg2\t0\n\
        n1.mp4\tneg\tfa\t100\t20\t1\tsamefilm\tfa-h1\t1\n\
        s1.mp4\tneg\t-\t-\t10\t-\tsynthetic\ts\t1\n";

    #[test]
    fn parses_manifest() {
        let rows = parse_manifest(MANIFEST).unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].clip, "a/p1.mp4");
        assert_eq!(rows[0].kind, Kind::Pos);
        assert_eq!(rows[0].film.as_deref(), Some("fa"));
        assert_eq!(
            (rows[0].start, rows[0].len, rows[0].tempo),
            (12.5, 15.0, 1.0)
        );
        assert!(rows[0].emb && !rows[1].emb);
        let t = rows[1].truth().unwrap();
        assert!((t.target_time(10.0) - 10.4271).abs() < 1e-9);
        assert!((t.query_len() - 6.0 / 1.04271).abs() < 1e-9);
        assert_eq!(rows[2].kind, Kind::Neg);
        assert!(rows[2].truth().is_none());
        // Synthetisch: kein Film, Start und Tempo fehlen.
        assert_eq!(rows[3].film, None);
        assert_eq!(
            (rows[3].start, rows[3].len, rows[3].tempo),
            (0.0, 10.0, 1.0)
        );
    }

    #[test]
    fn manifest_errors() {
        assert!(parse_manifest("").is_err());
        assert!(parse_manifest("clip\tkind\n").is_err());
        let head = "clip\tkind\tfilm\tstart\tlen\ttempo\ttransform\tgroup\temb\n";
        assert!(parse_manifest(&format!("{head}a\tmaybe\tf\t0\t1\t1\tx\tg\t0\n")).is_err());
        assert!(parse_manifest(&format!("{head}a\tpos\t-\t0\t1\t1\tx\tg\t0\n")).is_err());
        assert!(parse_manifest(&format!("{head}a\tpos\tf\t0\t0\t1\tx\tg\t0\n")).is_err());
        assert!(parse_manifest(&format!("{head}a\tpos\tf\t0\t1\t0\tx\tg\t0\n")).is_err());
        assert!(parse_manifest(&format!("{head}a\tpos\tf\t0\t1\t1\tx\tg\t2\n")).is_err());
        assert!(parse_manifest(&format!("{head}a\tpos\tf\t0\t1\n")).is_err());
        let dup = format!("{head}a\tneg\t-\t-\t1\t-\tx\tg\t0\na\tneg\t-\t-\t1\t-\tx\tg\t0\n");
        assert!(parse_manifest(&dup).is_err());
    }

    #[test]
    fn parses_holdouts_and_films() {
        let h = parse_holdouts("film\tstart\tende\nfa\t10\t30.5\nfb\t0\t20\n").unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(
            h[0],
            Holdout {
                film: "fa".into(),
                start: 10.0,
                end: 30.5
            }
        );
        assert!(parse_holdouts("fa\t30\t10\n").is_err());
        let f = parse_films("film\tpfad\tdauer\tfps\nfa\t/x/fa.mp4\t600.5\t24\n").unwrap();
        assert_eq!(f[0].duration, 600.5);
        assert_eq!(f[0].fps, 24.0);
    }

    #[test]
    fn confusion_edges() {
        let c = Confusion::default();
        assert_eq!(c.precision(), None);
        assert_eq!(c.recall(), None);
        assert_eq!(c.f1(), None);
        assert_eq!(c.fpr(), None);
        let c = Confusion {
            tp: 3,
            fp: 1,
            tn: 7,
            fn_: 2,
        };
        assert_eq!(c.precision(), Some(0.75));
        assert_eq!(c.recall(), Some(0.6));
        assert_eq!(c.fpr(), Some(0.125));
        assert!((c.f1().unwrap() - 6.0 / 9.0).abs() < 1e-12);
        // Keine Negativen: FPR undefiniert, Recall definiert.
        let c = Confusion {
            tp: 2,
            fp: 0,
            tn: 0,
            fn_: 0,
        };
        assert_eq!(c.fpr(), None);
        assert_eq!(c.recall(), Some(1.0));
    }

    #[test]
    fn wilson_known_values() {
        let (lo, hi) = wilson(0, 100, 1.96);
        assert_eq!(lo, 0.0);
        assert!((hi - 0.0370).abs() < 5e-4, "{hi}");
        let (lo, hi) = wilson(50, 100, 1.96);
        assert!((lo - 0.4038).abs() < 5e-4 && (hi - 0.5962).abs() < 5e-4);
        let (lo, hi) = wilson(100, 100, 1.96);
        assert!((lo - 0.9630).abs() < 5e-4);
        assert!(hi <= 1.0);
        assert_eq!(wilson(0, 0, 1.96), (0.0, 1.0));
    }

    fn obs(cat: &str, q: u8, genuine: Option<f32>, cross: f32, same: f32) -> FrameObs {
        FrameObs {
            clip: "c".into(),
            category: cat.into(),
            quality: q,
            q_time: 0.0,
            genuine,
            imp_cross: cross,
            imp_same: same,
        }
    }

    #[test]
    fn sweep_frames_five_frames() {
        let o = vec![
            obs("a", 50, Some(250.0), 200.0, NEG),
            obs("a", 50, Some(230.0), 226.0, 210.0),
            obs("a", 50, Some(NEG), NEG, NEG),
            obs("samefilm", 50, None, 240.0, NEG),
            obs("synthetic", 50, None, 225.0, NEG),
            // andere Stufe: ignoriert
            obs("a", 60, Some(256.0), 256.0, 256.0),
        ];
        let rows = sweep_frames(&o, &[225.0, 240.0], 50);
        let get = |c: &str, t: f32| {
            rows.iter()
                .find(|r| r.category == c && r.thr == t)
                .unwrap()
                .clone()
        };
        // gesamt ohne samefilm: 4 Frames, 3 positiv.
        let g = get(TOTAL, 225.0);
        assert_eq!((g.n, g.n_pos, g.tp, g.fp_cross, g.fp_same), (4, 3, 2, 2, 0));
        assert_eq!(g.tpr(), Some(2.0 / 3.0));
        assert_eq!(g.fpr_cross(), Some(0.5));
        let g = get(TOTAL, 240.0);
        assert_eq!((g.tp, g.fp_cross), (1, 0));
        // Kante: Score == Schwelle zählt.
        assert_eq!(get("synthetic", 225.0).fp_cross, 1);
        assert_eq!(get("synthetic", 240.0).fp_cross, 0);
        // samefilm getrennt, ohne TPR.
        let s = get(SAMEFILM, 225.0);
        assert_eq!((s.n, s.n_pos, s.fp_cross), (1, 0, 1));
        assert_eq!(s.tpr(), None);
        assert_eq!(get("a", 225.0).fp_same, 0);
    }

    fn rec(label: bool, cat: &str, q: &[f32], t: &[f32], n_target: usize) -> PairRec {
        PairRec {
            clip: "c".into(),
            film: "f".into(),
            label,
            category: cat.into(),
            quality: 50,
            truth: None,
            q_best: q.iter().enumerate().map(|(i, s)| (*s, i as f64)).collect(),
            t_best: t.to_vec(),
            n_target,
            pairs: Vec::new(),
        }
    }

    #[test]
    fn sweep_pairs_share_edge() {
        // 10 Anfrage-Frames, 1 davon mit Treffer: query_in_target = 0,1 (genau an der Kante).
        let mut q = vec![NEG; 10];
        q[0] = 230.0;
        let recs = vec![
            rec(true, "a", &q, &[230.0], 1000),
            // 9 von 10 Frames: 0,9; target_in_query winzig.
            rec(
                false,
                "b",
                &[230.0; 9].iter().chain(&[NEG]).copied().collect::<Vec<_>>(),
                &[230.0],
                1000,
            ),
            // nur target_in_query: 3 von 10 Ziel-Frames
            rec(false, "b", &[NEG; 4], &[230.0, 231.0, 232.0], 10),
        ];
        let rows = sweep_pairs(&recs, &[225.0, 235.0], &[0.1, 0.11, 0.3, 0.95], 50);
        let get = |c: &str, t: f32, s: f64| {
            rows.iter()
                .find(|r| r.category == c && r.thr == t && r.min_share == s)
                .unwrap()
                .c
        };
        assert_eq!(get("a", 225.0, 0.1).tp, 1, "0,1 >= 0,1");
        assert_eq!(get("a", 225.0, 0.11).fn_, 1, "0,1 < 0,11");
        assert_eq!(get("a", 235.0, 0.1).fn_, 1, "Schwelle zu hoch");
        assert_eq!(
            get("b", 225.0, 0.3),
            Confusion {
                tp: 0,
                fp: 2,
                tn: 0,
                fn_: 0
            }
        );
        assert_eq!(
            get("b", 225.0, 0.95),
            Confusion {
                tp: 0,
                fp: 0,
                tn: 2,
                fn_: 0
            }
        );
        assert_eq!(get(TOTAL, 225.0, 0.3).fp, 2);
        // Empfehlung je Share: bei 0,95 reicht die kleinste Schwelle nicht aus (zu wenige Negative).
        let r = recommend_pairs(&rows, 0.5);
        assert_eq!(r.len(), 4);
    }

    #[test]
    fn holdout_mask_margin() {
        let h = vec![Holdout {
            film: "fa".into(),
            start: 100.0,
            end: 120.0,
        }];
        assert!(in_holdout(&h, "fa", 90.0));
        assert!(in_holdout(&h, "fa", 130.0));
        assert!(!in_holdout(&h, "fa", 89.9));
        assert!(!in_holdout(&h, "fa", 130.1));
        assert!(!in_holdout(&h, "fb", 110.0));
    }

    fn meta() -> TargetMeta {
        // Film fa: ids 0..5 bei 100..105 s, Qualität 90; id 5 bei 300 s, Qualität 30;
        // id 6 bei 505 s (Hold-out 500..520). Film fb: ids 7, 8 bei 10 s, 11 s.
        let times = [100.0, 101.0, 102.0, 103.0, 104.0, 300.0, 505.0, 10.0, 11.0];
        let film_of = vec![0, 0, 0, 0, 0, 0, 0, 1, 1];
        let quality = vec![90, 90, 90, 90, 90, 30, 90, 90, 90];
        TargetMeta::from_parts(
            vec!["fa".into(), "fb".into()],
            film_of,
            times.to_vec(),
            quality,
        )
    }

    fn hit(id: u32, score: f32) -> ScoredHit {
        ScoredHit { id, score }
    }

    #[test]
    fn target_meta_counts() {
        let m = meta();
        assert_eq!(m.count[0][0], 7);
        assert_eq!(m.count[0][3], 7); // Qualität >= 30
        assert_eq!(m.count[0][4], 6); // >= 40: ohne id 5
        assert_eq!(m.count[1][8], 2);
    }

    #[test]
    fn genuine_window_is_configurable() {
        let m = meta();
        let levels = [0u8];
        let row = parse_manifest(
            "clip\tkind\tfilm\tstart\tlen\ttempo\ttransform\tgroup\temb\nc\tpos\tfa\t100\t5\t1\tx\tg\t0\n",
        )
        .unwrap()
        .remove(0);
        let frame = || QueryFrame {
            time: 1.0,
            quality: 80,
            hits: vec![hit(1, 250.0), hit(3, 255.0)],
        };
        // Wahrheit bei 101 s: id 3 (103 s) liegt außerhalb von 0,5 s, aber innerhalb von 2,5 s.
        let ctx = EvalCtx::new(&m, &[], &levels, 0, 200.0);
        let (obs, _) = ctx.evaluate_clip(&row, [frame()]).unwrap();
        assert_eq!(obs[0].genuine, Some(250.0));
        let ctx = EvalCtx::new(&m, &[], &levels, 0, 200.0).with_genuine_window(2.5);
        let (obs, _) = ctx.evaluate_clip(&row, [frame()]).unwrap();
        assert_eq!(obs[0].genuine, Some(255.0));
    }

    #[test]
    fn evaluate_clip_classes_and_mask() {
        let m = meta();
        let holdouts = vec![Holdout {
            film: "fa".into(),
            start: 500.0,
            end: 520.0,
        }];
        let levels = [0u8, 50];
        let ctx = EvalCtx::new(&m, &holdouts, &levels, 50, 200.0);
        let row = parse_manifest(
            "clip\tkind\tfilm\tstart\tlen\ttempo\ttransform\tgroup\temb\nc\tpos\tfa\t100\t5\t1\tx\tg\t0\n",
        )
        .unwrap()
        .remove(0);
        let frames = vec![
            QueryFrame {
                time: 1.0,
                quality: 80,
                hits: vec![
                    hit(1, 250.0), // echt (101 s)
                    hit(3, 255.0), // eigener Film, in Wahrheit +-10 s, nicht +-0,5 s: ausgeblendet
                    hit(5, 230.0), // eigener Film weit weg, Qualität 30: nur Stufe 0 und 30
                    hit(6, 256.0), // im Hold-out maskiert
                    hit(7, 220.0), // fremder Film
                    hit(8, 100.0), // unter dem Boden
                ],
            },
            QueryFrame {
                time: 2.0,
                quality: 20,
                hits: vec![hit(2, 240.0)],
            },
        ];
        let (obs, recs) = ctx.evaluate_clip(&row, frames).unwrap();
        // Frame 1: Stufen 0 und 50; Frame 2: nur Stufe 0.
        assert_eq!(obs.len(), 3);
        let o50 = obs.iter().find(|o| o.quality == 50).unwrap();
        assert_eq!(o50.genuine, Some(250.0));
        assert_eq!(o50.imp_cross, 220.0);
        assert_eq!(o50.imp_same, NEG, "id 5 hat Qualität 30 < 50");
        let o0 = obs
            .iter()
            .find(|o| o.quality == 0 && o.q_time == 1.0)
            .unwrap();
        assert_eq!(o0.imp_same, 230.0);
        // Frame 2 bei Stufe 0: Wahrheit bei 102 s, Treffer id 2 echt.
        let o2 = obs.iter().find(|o| o.q_time == 2.0).unwrap();
        assert_eq!(o2.genuine, Some(240.0));
        // Clip-Ebene: 2 Filme x 2 Stufen.
        assert_eq!(recs.len(), 4);
        let r = recs
            .iter()
            .find(|r| r.film == "fa" && r.quality == 50)
            .unwrap();
        assert!(r.label && r.truth.is_some());
        assert_eq!(r.q_best, vec![(255.0, 1.0)]);
        assert_eq!(r.n_target, 6);
        // Treffer 1 und 3 auf dieser Stufe; maskiert wurde id 6.
        assert_eq!(r.t_best.len(), 2);
        assert_eq!(r.pairs.len(), 2);
        let rb = recs
            .iter()
            .find(|r| r.film == "fb" && r.quality == 50)
            .unwrap();
        assert!(!rb.label && rb.truth.is_none());
        assert_eq!(rb.q_best, vec![(220.0, 1.0)]);
        let r0 = recs
            .iter()
            .find(|r| r.film == "fa" && r.quality == 0)
            .unwrap();
        assert_eq!(r0.q_best.len(), 2);
        assert!(r0.pairs.is_empty(), "Paare nur auf der Align-Stufe");
    }

    #[test]
    fn mask_does_not_hide_foreign_film_holdout() {
        let m = meta();
        let holdouts = vec![Holdout {
            film: "fa".into(),
            start: 500.0,
            end: 520.0,
        }];
        let levels = [0u8];
        let ctx = EvalCtx::new(&m, &holdouts, &levels, 0, 200.0);
        let rows = parse_manifest(
            "clip\tkind\tfilm\tstart\tlen\ttempo\ttransform\tgroup\temb\n\
             own\tneg\tfa\t500\t20\t1\tsamefilm\tg\t0\n\
             syn\tneg\t-\t-\t5\t-\tsynthetic\tg\t0\n\
             other\tneg\tfb\t0\t5\t1\tsamefilm\tg\t0\n",
        )
        .unwrap();
        let frame = || {
            vec![QueryFrame {
                time: 0.0,
                quality: 90,
                hits: vec![hit(6, 250.0)],
            }]
        };
        let get = |i: usize| ctx.evaluate_clip(&rows[i], frame()).unwrap().0[0].clone();
        // Eigener Film: maskiert. Ohne Film: maskiert. Anderer Film (fb): Treffer in fa zählt.
        assert_eq!(get(0).imp_same, NEG);
        assert_eq!(get(0).imp_cross, NEG);
        assert_eq!(get(1).imp_cross, NEG);
        assert_eq!(get(2).imp_cross, 250.0);
    }

    #[test]
    fn eval_align_diagonal_with_tempo() {
        // Clip aus Film ab 12 s, Tempo 1,0427, 30 s lang; ein Treffer je Sekunde.
        let tempo = 1.0427;
        let truth = Truth {
            film: "f".into(),
            start: 12.0,
            len: 30.0 * tempo,
            tempo,
        };
        let pairs: Vec<(f64, f64, f32)> = (0..30)
            .map(|q| (q as f64, 12.0 + tempo * q as f64, 240.0))
            .collect();
        let q_best: Vec<(f32, f64)> = (0..30).map(|q| (240.0, q as f64)).collect();
        let good = PairRec {
            clip: "c".into(),
            film: "f".into(),
            label: true,
            category: "pal".into(),
            quality: 50,
            truth: Some(truth),
            q_best: q_best.clone(),
            t_best: vec![240.0; 30],
            n_target: 100,
            pairs: pairs.clone(),
        };
        let mut bad = good.clone();
        bad.label = false;
        bad.truth = None;
        bad.category = "other".into();
        let row = eval_align([&good, &bad], 225.0, AlignConfig::default()).unwrap();
        assert_eq!((row.n_pos, row.hits), (1, 1));
        assert!(row.start_median.unwrap() < 0.5, "{:?}", row.start_median);
        // Bei 30 s Länge bleibt die Drift unter der Toleranz: Tempo 1,0 oder 1,0427 sind beide möglich.
        assert!(row.speed_median.unwrap() < 0.05, "{:?}", row.speed_median);
        assert_eq!(row.n_neg, 1);
        assert!(row.false_segments >= 1);
        // Schwelle darüber: keine Paare, kein Treffer.
        let none = eval_align([&good], 250.0, AlignConfig::default()).unwrap();
        assert_eq!(none.hits, 0);
        assert_eq!(none.start_median, None);
        let by = eval_align_categories([&good, &bad], 225.0, AlignConfig::default()).unwrap();
        assert_eq!(by[0].category, TOTAL);
        assert_eq!(by.len(), 3);
    }

    fn roc(thr: f32, n: usize, n_pos: usize, tp: usize, fp: usize) -> RocRow {
        RocRow {
            category: TOTAL.into(),
            thr,
            n,
            n_pos,
            tp,
            fp_cross: fp,
            fp_same: 0,
        }
    }

    #[test]
    fn recommend_points() {
        let rows = vec![
            roc(209.0, 20000, 8000, 7800, 60),
            roc(215.0, 20000, 8000, 7700, 15),
            roc(225.0, 20000, 8000, 7000, 2),
            roc(240.0, 20000, 8000, 3000, 0),
            // andere Kategorie wird ignoriert
            RocRow {
                category: SAMEFILM.into(),
                ..roc(209.0, 10, 0, 0, 0)
            },
        ];
        let r = recommend(&rows, 1e-3);
        // FPR <= 1e-3 bedeutet <= 20 von 20000: 215 (15/20000 = 7,5e-4), obere Wilson-Grenze ~1,2e-3 <= 3e-3.
        assert_eq!(r.fpr_point.as_ref().unwrap().thr, 215.0);
        assert!(r.warnings.is_empty());
        assert_eq!(r.f1_point.as_ref().unwrap().thr, 209.0);
        // Zu wenige Negative: Wilson-Grenze zu hoch.
        let small = vec![roc(209.0, 100, 50, 49, 0), roc(225.0, 100, 50, 40, 0)];
        let r = recommend(&small, 1e-3);
        assert_eq!(r.fpr_point.unwrap().thr, 209.0);
        assert_eq!(r.warnings.len(), 1);
        assert!(r.warnings[0].contains("zu wenig Negative"));
        // Nichts erfüllt.
        let r = recommend(&[roc(209.0, 1000, 10, 10, 500)], 1e-3);
        assert!(r.fpr_point.is_none());
        assert_eq!(r.warnings.len(), 1);
    }

    #[test]
    fn table_csv_and_markdown() {
        let mut t = Table::new(&["a", "b"]);
        t.push(vec!["x,y".into(), "q\"r".into()]);
        assert_eq!(t.to_csv(), "a,b\n\"x,y\",\"q\"\"r\"\n");
        assert!(t.to_markdown().starts_with("| a | b |\n|---|---|\n"));
    }

    #[test]
    fn parallel_map_keeps_order() {
        let items: Vec<usize> = (0..50).collect();
        let r = parallel_map(&items, 4, |i, x| (i, x * 2));
        assert!(
            r.iter()
                .enumerate()
                .all(|(i, (j, d))| i == *j && *d == i * 2)
        );
        assert!(parallel_map::<usize, usize>(&[], 4, |_, x| *x).is_empty());
    }

    #[test]
    fn scale_labels() {
        assert_eq!(Scale::Pdq.label(225.0), "d<=31");
        assert_eq!(Scale::Cosine.label(0.9), "0.900");
    }

    #[test]
    fn emb_threshold_grid() {
        assert_eq!(emb_thr(0), 0.80);
        assert_eq!(emb_thr(20), 0.90);
        assert_eq!(emb_thr(20), EMB_DEFAULT_THR);
        assert_eq!(emb_thr(EMB_GRID - 1), 0.995);
        assert!((1..EMB_GRID).all(|i| emb_thr(i) > emb_thr(i - 1)));
    }

    fn emb_frames(seconds: &[f64], vectors: &[[f32; 4]]) -> Vec<FrameEmbedding> {
        seconds
            .iter()
            .zip(vectors)
            .map(|(&seconds, v)| FrameEmbedding {
                seconds,
                vector: v.to_vec(),
            })
            .collect()
    }

    fn emb_index(dtype: crate::embindex::Dtype, tag: &str) -> EmbIndex {
        let dir =
            std::env::temp_dir().join(format!("oxiframe-eval-emb-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.emb");
        let mut w = crate::embindex::EmbIndexWriter::create(&path, 4, dtype, [7; 16]).unwrap();
        let unit = |k: usize| {
            let mut v = [0.0f32; 4];
            v[k] = 1.0;
            v
        };
        // Film fa: vier orthogonale Frames bei 0..3 s; Film fb: ein Frame mit Kosinus 0,9 zu
        // Frame 0 von fa, einer mit Kosinus 0,5.
        let fa = emb_frames(&[0.0, 1.0, 2.0, 3.0], &[unit(0), unit(1), unit(2), unit(3)]);
        let near = [0.9, (1.0f32 - 0.81).sqrt(), 0.0, 0.0];
        let far = [0.5, 0.0, (1.0f32 - 0.25).sqrt(), 0.0];
        let fb = emb_frames(&[0.0, 1.0], &[near, far]);
        w.add_video("/x/fa.mp4", 1.0, &fa).unwrap();
        w.add_video("/x/fb.mkv", 1.0, &fb).unwrap();
        w.finish().unwrap();
        let ix = EmbIndex::load(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        ix
    }

    fn emb_corpus() -> (Corpus, ClipEmbeddings) {
        let manifest = parse_manifest(
            "clip\tkind\tfilm\tstart\tlen\ttempo\ttransform\tgroup\temb\n\
             p.mp4\tpos\tfa\t0\t4\t1\tcopy\tg\t1\n\
             skip.mp4\tpos\tfa\t0\t4\t1\tcopy\tg\t0\n\
             n.mp4\tneg\t-\t-\t2\t-\tsynthetic\ts\t1\n",
        )
        .unwrap();
        let unit = |k: usize| {
            let mut v = [0.0f32; 4];
            v[k] = 1.0;
            v
        };
        // Positiver Clip = Frames von fa; Negativ: Vektor mit Kosinus höchstens 0,5 zu allem Bekannten.
        let p = emb_frames(&[0.0, 1.0, 2.0, 3.0], &[unit(0), unit(1), unit(2), unit(3)]);
        let nv = [0.5f32, -0.5, -0.5, 0.5];
        let n = emb_frames(&[0.0, 1.0], &[nv, nv]);
        let corpus = Corpus {
            dir: PathBuf::from("."),
            manifest,
            holdouts: Vec::new(),
            films: Vec::new(),
        };
        let clips = ClipEmbeddings {
            rows: vec![(0, Ok(p)), (2, Ok(n))],
            seconds: 0.0,
        };
        (corpus, clips)
    }

    #[test]
    fn eval_emb_hand_made_vectors() {
        let ix = emb_index(crate::embindex::Dtype::F32, "f32");
        let meta = TargetMeta::from_emb(&ix, None).unwrap();
        assert_eq!(meta.films, vec!["fa".to_owned(), "fb".to_owned()]);
        assert_eq!(meta.count[0][0], 4);
        assert_eq!(meta.count[1][0], 2);
        let (corpus, clips) = emb_corpus();
        let src = eval_emb(&corpus, &clips, &ix, "emb_f32", 2, None).unwrap();
        assert_eq!(src.thrs.len(), EMB_GRID);
        assert!(src.report_thrs.iter().all(|t| src.thrs.contains(t)));
        assert!(src.report_thrs.contains(&src.default_thr));
        // 4 + 2 Frames; der Clip ohne emb=1 fehlt.
        assert_eq!(src.frames.len(), 6);
        assert!(src.frames.iter().all(|o| o.clip != "skip.mp4"));
        let p0 = src
            .frames
            .iter()
            .find(|o| o.clip == "p.mp4" && o.q_time == 0.0)
            .unwrap();
        assert!((p0.genuine.unwrap() - 1.0).abs() < 1e-6);
        assert!((p0.imp_cross - 0.9).abs() < 1e-6, "{}", p0.imp_cross);
        // Frame 1 des Positivs: fb hat dort nur Kosinus 0 bzw. unter dem Boden.
        let p1 = src
            .frames
            .iter()
            .find(|o| o.clip == "p.mp4" && o.q_time == 1.0)
            .unwrap();
        assert!(p1.imp_cross < 0.0 || p1.imp_cross == f32::NEG_INFINITY);
        // Negativ: alle Scores unter 0,8 -> kein Treffer.
        for o in src.frames.iter().filter(|o| o.clip == "n.mp4") {
            assert!(o.genuine.is_none());
            assert_eq!(o.imp_cross, f32::NEG_INFINITY);
        }
        // Clip-Ebene: p.mp4 gegen fa: alle 4 Frames getroffen, gegen fb: 1 von 4 bei 0,9.
        let rows = sweep_pairs(&src.pairs, &src.thrs, &[0.5], 0);
        let total = |thr: f32| {
            rows.iter()
                .find(|r| r.category == TOTAL && r.thr == thr && r.min_share == 0.5)
                .unwrap()
                .c
        };
        // Bei 0,90 trifft p.mp4 fb mit 1/4 der Frames (und 1/2 von fb): ab Anteil 0,5 positiv.
        let c = total(0.90);
        assert_eq!((c.tp, c.fn_), (1, 0));
        assert_eq!(c.fp, 1, "p.mp4 gegen fb: target_in_query = 1/2");
        // Bei 0,95 nur noch der echte Film.
        let c = total(0.95);
        assert_eq!((c.tp, c.fp), (1, 0));
        assert_eq!(c.tn, 3);
    }

    #[test]
    fn eval_emb_i8_matches_f32_closely() {
        let (corpus, clips) = emb_corpus();
        let f = eval_emb(
            &corpus,
            &clips,
            &emb_index(crate::embindex::Dtype::F32, "cmp32"),
            "emb_f32",
            1,
            None,
        )
        .unwrap();
        let q = eval_emb(
            &corpus,
            &clips,
            &emb_index(crate::embindex::Dtype::I8, "cmp8"),
            "emb_i8",
            1,
            None,
        )
        .unwrap();
        assert_eq!(f.frames.len(), q.frames.len());
        for (a, b) in f.frames.iter().zip(&q.frames) {
            assert_eq!(a.genuine.is_some(), b.genuine.is_some());
            if let (Some(x), Some(y)) = (a.genuine, b.genuine) {
                assert!((x - y).abs() < 0.02, "{x} {y}");
            }
        }
    }

    #[test]
    fn eval_emb_masks_holdout() {
        let ix = emb_index(crate::embindex::Dtype::F32, "mask");
        let (mut corpus, clips) = emb_corpus();
        // Hold-out von fa deckt die Zeiten 1..2 s ab; Rand +-10 s deckt den ganzen Film ab.
        corpus.holdouts = vec![Holdout {
            film: "fa".into(),
            start: 1.0,
            end: 2.0,
        }];
        let src = eval_emb(&corpus, &clips, &ix, "emb_f32", 1, None).unwrap();
        // Der Positiv-Clip stammt aus fa: alle Treffer in fa sind maskiert.
        for o in src.frames.iter().filter(|o| o.clip == "p.mp4") {
            assert_eq!(o.genuine, Some(f32::NEG_INFINITY));
        }
    }

    #[test]
    fn loo_detects_unstable_recommendation() {
        let mk = |clip: &'static str, cross: f32| {
            (0..1500).map(move |k| FrameObs {
                clip: clip.to_owned(),
                category: "copy".into(),
                quality: 0,
                q_time: k as f64,
                genuine: Some(250.0),
                imp_cross: cross,
                imp_same: NEG,
            })
        };
        // Film b hat harte Fremdtreffer (235), Film a nur 215: ohne b wandert die Schwelle.
        let frames: Vec<FrameObs> = mk("a1", 215.0).chain(mk("b1", 235.0)).collect();
        let src = SourceData {
            name: "pdq".into(),
            scale: Scale::Pdq,
            thrs: vec![210.0, 220.0, 230.0, 240.0, 250.0],
            levels: vec![0],
            report_thrs: vec![220.0],
            default_thr: 225.0,
            frames,
            pairs: Vec::new(),
            notes: Vec::new(),
        };
        let clip_film: HashMap<String, String> = [("a1", "a"), ("b1", "b")]
            .iter()
            .map(|(c, f)| (c.to_string(), f.to_string()))
            .collect();
        let opts = AnalysisOptions {
            max_fpr: 1e-3,
            min_quality: 0,
            shares: vec![0.1],
            align_grid: false,
            jobs: 1,
            clip_film,
        };
        let roc = sweep_frames(&src.frames, &src.thrs, 0);
        let rec = recommend(&roc, 1e-3);
        assert_eq!(rec.fpr_point.as_ref().unwrap().thr, 240.0);
        let (csv, text) = loo_table(&src, &opts, 0, &rec, &[]).unwrap().unwrap();
        assert_eq!(csv.rows.len(), 2);
        // Ohne a bleibt 240, ohne b: 220 (Fremdtreffer 215 liegt darunter).
        assert_eq!(csv.rows[0][0], "a");
        assert_eq!(csv.rows[0][1], "d<=16");
        assert_eq!(csv.rows[1][1], "d<=36");
        assert!(text.contains("NICHT erfüllt"), "{text}");
        assert!(loo_tolerance(Scale::Cosine) > 0.01);
    }

    #[test]
    fn nearest_quality_lookup() {
        let v = [(0.0, 10), (1.0, 60), (2.0, 90)];
        assert_eq!(nearest_quality(&v, 1.05, 0.11), Some(60));
        assert_eq!(nearest_quality(&v, 0.96, 0.11), Some(60));
        assert_eq!(nearest_quality(&v, 1.5, 0.11), None);
        assert_eq!(nearest_quality(&v, -0.05, 0.11), Some(10));
        assert_eq!(nearest_quality(&v, 2.1, 0.11), Some(90));
        assert_eq!(nearest_quality(&[], 0.0, 1.0), None);
    }

    #[test]
    fn eval_emb_uses_pdq_quality() {
        let ix = emb_index(crate::embindex::Dtype::F32, "qual");
        let (corpus, clips) = emb_corpus();
        let mut q = EmbQuality::default();
        // Film fa: Frame bei 0 s flach (Qualität 10), Rest 90; Film fb: alles 90.
        q.films.insert(
            "fa".into(),
            vec![(0.0, 10), (1.0, 90), (2.0, 90), (3.0, 90)],
        );
        q.films.insert("fb".into(), vec![(0.0, 90), (1.0, 90)]);
        q.clips.insert(
            "p.mp4".into(),
            vec![(0.0, 90), (1.0, 20), (2.0, 90), (3.0, 90)],
        );
        let src = eval_emb(&corpus, &clips, &ix, "emb_f32", 1, Some((&q, 50))).unwrap();
        assert_eq!(src.levels, vec![0, 50]);
        let at = |t: f64, level: u8| {
            src.frames
                .iter()
                .find(|o| o.clip == "p.mp4" && o.q_time == t && o.quality == level)
                .cloned()
        };
        // Frame 0: Ziel flach -> auf Stufe 50 kein echter Treffer, Fremdtreffer bleibt (fb Qualität 90).
        let o = at(0.0, 50).unwrap();
        assert_eq!(o.genuine, Some(f32::NEG_INFINITY));
        assert!((o.imp_cross - 0.9).abs() < 1e-6);
        assert!((at(0.0, 0).unwrap().genuine.unwrap() - 1.0).abs() < 1e-6);
        // Frame 1: Anfrage-Qualität 20 -> es gibt keine Beobachtung auf Stufe 50.
        assert!(at(1.0, 50).is_none() && at(1.0, 0).is_some());
        // Clip ohne Eintrag (Negativ) hat Qualität 0: nur Stufe 0.
        assert!(
            src.frames
                .iter()
                .all(|o| o.clip != "n.mp4" || o.quality == 0)
        );
    }

    #[test]
    fn recommend_pairs_falls_back_without_enough_negatives() {
        let row = |thr: f32, fp: usize, tn: usize| PairRow {
            category: TOTAL.into(),
            thr,
            min_share: 0.1,
            c: Confusion {
                tp: 5,
                fp,
                tn,
                fn_: 0,
            },
        };
        // Nur 10 Negative: die Wilson-Obergrenze liegt weit über 3 x 1e-3, trotzdem wird die
        // kleinste Schwelle mit FPR 0 genannt.
        let rows = vec![row(210.0, 3, 7), row(220.0, 0, 10), row(230.0, 0, 10)];
        let r = recommend_pairs(&rows, 1e-3);
        assert_eq!(r[0].1.as_ref().unwrap().thr, 220.0);
        // Mit genug Negativen gilt die Wilson-Bedingung zusätzlich.
        let rows = vec![row(210.0, 0, 100), row(220.0, 0, 5000)];
        assert_eq!(
            recommend_pairs(&rows, 1e-3)[0].1.as_ref().unwrap().thr,
            220.0
        );
    }
}
