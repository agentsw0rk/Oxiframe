//! Duplikatplan Stufe 0 (docs/plan-duplikate.md, Abschnitt 7): Taugen die vorhandenen Bausteine als
//! Duplikatsuche? Offline auf den PDQ-Hash-Caches des Korpus, ohne Dekodieren.
//!
//! Aufruf: `cargo run --release --example dup_stage0 -- CORPUS INDEX_PDQ QUERY_PDQ [JOBS]`
//! - `CORPUS`: Ordner mit `manifest.tsv` (Wahrheit: `group`, `transform`, `film`, `start`, `len`).
//! - `INDEX_PDQ`: Ordner der Hash-Caches (`<clip>.json`) für den Index, z. B. `CORPUS/pdq` (1 s).
//! - `QUERY_PDQ`: Ordner der Hash-Caches der Anfragen, gleich (Phase 1 s gegen 1 s) oder dichter
//!   (z. B. `corpus-q02/pdq`, 0,2 s). Der Index hat immer Qualität >= 50.
//!
//! Ablauf wie im Plan 3.2 bis 3.4: Index über alle Clips, Selbstabgleich (die kürzere Datei fragt,
//! Kandidat bei `min_share` 0,1, PDQ d <= 31), Alignment mit 2 / 5 / 3, Abdeckung beider Seiten,
//! Kantenklassen, Union-Find, Sternprüfung. Wahrheit: gleicher Quellbereich (Film, `start`, `len`).
//! Schwellen stehen vorab fest (Abdeckung 0,9); 0,8 und 0,95 sind nur eine Streuung.
use anyhow::{Context, Result, bail};
use oxiframe::align::{AlignConfig, Segment};
use oxiframe::eval::{ManifestRow, parallel_map, parse_manifest, wilson};
use oxiframe::hash::FrameHash;
use oxiframe::index::{Index, IndexBuilder};
use oxiframe::matching::MatchConfig;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

const MIN_SHARE: f64 = 0.1;
const PRIMARY: f64 = 0.9;
const SPREAD: [f64; 2] = [0.8, 0.95];
/// Tempo-Liste aus Plan 3.3 (25/23,976, 25/24, 30/25, 1001/1000) und Kehrwerte, dazu 1.
const SPEEDS: [f64; 9] = [
    1.0,
    25.0 / 23.976,
    25.0 / 24.0,
    30.0 / 25.0,
    1.001,
    23.976 / 25.0,
    24.0 / 25.0,
    25.0 / 30.0,
    1.0 / 1.001,
];
const SPEED_TOL: f64 = 0.005;
const OVERLAP_MIN_SPAN: f64 = 30.0;

#[derive(Deserialize)]
struct Cache {
    frames: Vec<FrameHash>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cls {
    K2,
    K3,
    K5,
}

fn classify_variant(v: &str) -> Cls {
    match v {
        "copy" | "crf23" | "crf28" | "crf35" => Cls::K2,
        "scale50" | "res360" | "fps15" | "pal" | "eq" | "noise" | "combo_c" => Cls::K3,
        _ => Cls::K5,
    }
}

struct Clip {
    name: String,
    row: ManifestRow,
    cls: Cls,
    variant: String,
    content: usize,
    idx_frames: Vec<FrameHash>,
    q_frames: Vec<FrameHash>,
    /// Geschätzte Dauer (letzte Zeit + 1 Schritt des 1-s-Index-Caches).
    dur: f64,
    usable_idx: usize,
}

fn variant_of(row: &ManifestRow) -> String {
    if row.transform == "samefilm" {
        let stem = row.clip.trim_end_matches(".mp4");
        stem.rsplit("samefilm_").next().unwrap_or("").to_string()
    } else if row.transform == "synthetic" {
        "copy".to_string()
    } else {
        row.transform.clone()
    }
}

fn load_frames(dir: &Path, clip: &str) -> Result<Vec<FrameHash>> {
    let p = dir.join(format!("{clip}.json"));
    let c: Cache =
        serde_json::from_slice(&std::fs::read(&p).with_context(|| p.display().to_string())?)
            .with_context(|| p.display().to_string())?;
    Ok(c.frames)
}

fn find(p: &mut [usize], x: usize) -> usize {
    let mut r = x;
    while p[r] != r {
        r = p[r];
    }
    let mut c = x;
    while p[c] != r {
        let n = p[c];
        p[c] = r;
        c = n;
    }
    r
}

fn union(p: &mut [usize], a: usize, b: usize) {
    let (ra, rb) = (find(p, a), find(p, b));
    if ra != rb {
        p[ra] = rb;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rel {
    Same,
    Contained,
    Overlap,
    Disjoint,
}

fn rel(clips: &[Clip], a: usize, b: usize) -> Rel {
    if clips[a].content == clips[b].content {
        return Rel::Same;
    }
    let (ra, rb) = (&clips[a].row, &clips[b].row);
    match (&ra.film, &rb.film) {
        (Some(fa), Some(fb)) if fa == fb => {
            let ov = (ra.start + ra.len).min(rb.start + rb.len) - ra.start.max(rb.start);
            if ov <= 0.0 {
                Rel::Disjoint
            } else if ov / ra.len.min(rb.len) >= 0.9 {
                Rel::Contained
            } else {
                Rel::Overlap
            }
        }
        _ => Rel::Disjoint,
    }
}

/// Messwerte eines Kandidatenpaars (Anfrage = kürzere Datei).
#[derive(Clone)]
struct Pair {
    q: usize,
    t: usize,
    segments: usize,
    cov_q: f64,
    cov_t: f64,
    speed_ok: bool,
    dur_ok: bool,
    dur_ok_strict: bool,
    span: f64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Edge {
    Full,
    Contained,
    Overlap,
    Reject,
}

fn judge(p: &Pair, thr: f64) -> (Edge, &'static str) {
    if p.segments == 0 {
        return (Edge::Reject, "kein Segment");
    }
    if p.cov_q >= thr && p.cov_t >= thr {
        if !p.speed_ok {
            return (Edge::Reject, "Tempo nicht in Liste");
        }
        if !p.dur_ok {
            return (Edge::Reject, "Dauerverhältnis");
        }
        return (Edge::Full, "");
    }
    if p.cov_q >= thr {
        return (Edge::Contained, "Abdeckung Ziel < Schwelle");
    }
    if p.span >= OVERLAP_MIN_SPAN {
        return (Edge::Overlap, "Abdeckung Anfrage < Schwelle");
    }
    (Edge::Reject, "Abdeckung Anfrage < Schwelle")
}

fn near_speed(s: f64) -> bool {
    SPEEDS.iter().any(|v| (s / v - 1.0).abs() <= SPEED_TOL)
}

fn pair_of(clips: &[Clip], q: usize, t: usize, segs: &[Segment], tol: f64, margin: f64) -> Pair {
    let usable = |f: &&FrameHash| f.quality >= 50;
    let qf: Vec<f64> = clips[q]
        .q_frames
        .iter()
        .filter(usable)
        .map(|f| f.seconds)
        .collect();
    let tf: Vec<f64> = clips[t]
        .idx_frames
        .iter()
        .filter(usable)
        .map(|f| f.seconds)
        .collect();
    let line = |s: &Segment| s.query_start * (1.0 - s.speed) + s.offset;
    let (cons, speed): (Vec<&Segment>, f64) = match segs.iter().max_by_key(|s| s.matches) {
        None => (Vec::new(), 1.0),
        Some(a) => (
            segs.iter()
                .filter(|s| (s.speed - a.speed).abs() <= 0.002 && (line(s) - line(a)).abs() <= tol)
                .collect(),
            a.speed,
        ),
    };
    let eps = 1e-9 + margin;
    let cq = qf
        .iter()
        .filter(|x| {
            cons.iter()
                .any(|s| **x >= s.query_start - eps && **x <= s.query_end + eps)
        })
        .count();
    let ct = tf
        .iter()
        .filter(|x| {
            cons.iter()
                .any(|s| **x >= s.target_start - eps && **x <= s.target_end + eps)
        })
        .count();
    let mut span = 0.0;
    for s in &cons {
        span += s.query_end - s.query_start;
    }
    // Dauerverhältnis nach Tempokorrektur: Dauer der Anfrage mal Tempo gegen Dauer des Ziels.
    // Streng 0,97 bis 1,03; bei 1-s-Abtastung ist die Dauer nur auf einen Schritt genau, daher
    // zusätzlich eine Toleranz von einem Schritt je kürzerer Dauer.
    let ratio = clips[q].dur * speed / clips[t].dur;
    let quant = 1.0 / clips[q].dur.min(clips[t].dur);
    Pair {
        q,
        t,
        segments: cons.len(),
        cov_q: cq as f64 / qf.len().max(1) as f64,
        cov_t: ct as f64 / tf.len().max(1) as f64,
        speed_ok: near_speed(speed),
        dur_ok: (ratio - 1.0).abs() <= 0.03 + quant,
        dur_ok_strict: (ratio - 1.0).abs() <= 0.03,
        span,
    }
}

fn pct(x: f64) -> String {
    format!("{:.1} %", 100.0 * x)
}

fn ratio_ci(k: usize, n: usize) -> String {
    if n == 0 {
        return "-".into();
    }
    let (lo, hi) = wilson(k, n, 1.96);
    format!(
        "{}/{} = {} [{}; {}]",
        k,
        n,
        pct(k as f64 / n as f64),
        pct(lo),
        pct(hi)
    )
}

struct Ctx<'a> {
    clips: &'a [Clip],
    pairs: &'a [Pair],
}

/// Zahlen einer Auswertung bei einer Abdeckungsschwelle (für die Streuungszeile).
struct Summary {
    thr: f64,
    rec_k2: (usize, usize),
    rec_k3: (usize, usize),
    fp_edges: usize,
    bcubed: (f64, f64),
    bcubed_star: (f64, f64),
    false_disp_proxy: (usize, usize),
    false_disp_any: (usize, usize),
}

fn evaluate(ctx: &Ctx, thr: f64, verbose: bool) -> Summary {
    let clips = ctx.clips;
    let n = clips.len();
    let edges: HashMap<(usize, usize), (Edge, &'static str)> = ctx
        .pairs
        .iter()
        .map(|p| ((p.q.min(p.t), p.q.max(p.t)), judge(p, thr)))
        .collect();
    let edge_of = |a: usize, b: usize| edges.get(&(a.min(b), a.max(b))).copied();
    let is_full = |a: usize, b: usize| matches!(edge_of(a, b), Some((Edge::Full, _)));
    let in_e = |i: usize| clips[i].cls != Cls::K5;

    // ---- Kantenebene ----
    let (mut k2, mut k3) = ((0, 0), (0, 0)); // (gefunden, Wahrheit)
    let mut fn_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let (mut k5_found, mut k5_truth) = (0usize, 0usize);
    let (mut k4_truth, mut k4_found, mut k4_pred, mut k4_pred_ok) =
        (0usize, 0usize, 0usize, 0usize);
    let (mut fp_e, mut fp_k5) = (0usize, 0usize);
    let mut dur_strict_fail = 0usize;
    let mut by_variant: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut by_len: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for a in 0..n {
        for b in a + 1..n {
            let r = rel(clips, a, b);
            let e = edge_of(a, b);
            let full = matches!(e, Some((Edge::Full, _)));
            let both_e = in_e(a) && in_e(b);
            match r {
                Rel::Same if both_e => {
                    let class_k2 = clips[a].cls == Cls::K2 && clips[b].cls == Cls::K2;
                    let slot = if class_k2 { &mut k2 } else { &mut k3 };
                    slot.1 += 1;
                    for v in [&clips[a].variant, &clips[b].variant] {
                        let s = by_variant.entry(v.clone()).or_default();
                        s.1 += 1;
                        s.0 += usize::from(full);
                    }
                    let same_tempo = (clips[a].row.tempo - clips[b].row.tempo).abs() < 1e-3;
                    let s = by_len
                        .entry(
                            if same_tempo {
                                "Tempo gleich"
                            } else {
                                "Tempo verschieden (PAL)"
                            }
                            .to_string(),
                        )
                        .or_default();
                    s.1 += 1;
                    s.0 += usize::from(full);
                    let lk = format!("{:.0} s", clips[a].row.len);
                    let s = by_len.entry(lk).or_default();
                    s.1 += 1;
                    s.0 += usize::from(full);
                    if full {
                        slot.0 += 1;
                        if let Some(p) = ctx
                            .pairs
                            .iter()
                            .find(|p| p.q.min(p.t) == a && p.q.max(p.t) == b)
                            && !p.dur_ok_strict
                        {
                            dur_strict_fail += 1;
                        }
                    } else {
                        let why = match e {
                            None => "kein Kandidat (min_share < 0,1)".to_string(),
                            Some((Edge::Contained, w)) => format!("als K4 enthalten: {w}"),
                            Some((_, w)) => w.to_string(),
                        };
                        *fn_reasons.entry(why).or_default() += 1;
                    }
                }
                Rel::Same => {
                    k5_truth += 1;
                    k5_found += usize::from(full);
                }
                _ => {
                    if full {
                        if both_e {
                            fp_e += 1;
                        } else {
                            fp_k5 += 1;
                        }
                    }
                    if both_e && r == Rel::Contained {
                        k4_truth += 1;
                        k4_found += usize::from(matches!(e, Some((Edge::Contained, _))));
                    }
                }
            }
            if both_e && matches!(e, Some((Edge::Contained, _))) && r != Rel::Same {
                k4_pred += 1;
                k4_pred_ok += usize::from(r == Rel::Contained);
            }
        }
    }
    let full_total = edges.values().filter(|e| e.0 == Edge::Full).count();
    let full_tp = k2.0 + k3.0;

    // ---- Gruppen: Union-Find, Sternprüfung ----
    let mut parent: Vec<usize> = (0..n).collect();
    for (&(a, b), e) in &edges {
        if e.0 == Edge::Full {
            union(&mut parent, a, b);
        }
    }
    let mut comps: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let r = find(&mut parent, i);
        comps.entry(r).or_default().push(i);
    }
    // Vorschlag „behalten“ ohne Qualitätsangaben: längste Dauer, dann mehr Frames, dann Name (nur K2/K3).
    let pick = |m: &Vec<usize>| -> Option<usize> {
        m.iter().copied().filter(|&i| in_e(i)).max_by(|&a, &b| {
            clips[a]
                .dur
                .total_cmp(&clips[b].dur)
                .then(clips[a].usable_idx.cmp(&clips[b].usable_idx))
                .then(clips[b].name.cmp(&clips[a].name))
        })
    };
    let mut star_parent: Vec<usize> = (0..n).collect();
    let (mut fd_proxy_no, mut fd_proxy_star) = (0usize, 0usize);
    let (mut fd_k5_no, mut fd_k5_star) = (0usize, 0usize);
    let (mut fd_any_no, mut fd_any_star) = (0usize, 0usize);
    let (mut fd_any_k5_no, mut fd_any_k5_star) = (0usize, 0usize);
    let (mut disp_proxy_no, mut disp_proxy_star) = (0usize, 0usize);
    let (mut multi_comps, mut star_changed, mut dropped_true, mut dropped_false) =
        (0usize, 0usize, 0usize, 0usize);
    let (mut comps_unsafe_no, mut comps_unsafe_star) = (0usize, 0usize);
    let mut mixed: Vec<String> = Vec::new();
    let mut k5_variants: BTreeMap<String, usize> = BTreeMap::new();
    let mut big = 0usize;
    let kind = |m: usize, k: usize| -> u8 {
        // 0 ok, 1 anderer Inhalt, 2 gleicher Inhalt, aber K5-Variante
        if rel(clips, m, k) != Rel::Same {
            1
        } else if !in_e(m) {
            2
        } else {
            0
        }
    };
    for members in comps.values() {
        if members.len() < 2 {
            continue;
        }
        multi_comps += 1;
        big += usize::from(members.len() > 20);
        let contents: HashSet<usize> = members
            .iter()
            .filter(|&&i| in_e(i))
            .map(|&i| clips[i].content)
            .collect();
        if contents.len() > 1 {
            let mut names: Vec<&str> = members.iter().map(|&i| clips[i].name.as_str()).collect();
            names.sort();
            mixed.push(format!(
                "{} Clips, {} Inhalte, z. B. {}",
                members.len(),
                contents.len(),
                names[0]
            ));
        }
        let Some(keep) = pick(members) else { continue };
        let direct: Vec<usize> = members
            .iter()
            .copied()
            .filter(|&m| m != keep && is_full(keep, m))
            .collect();
        let others: Vec<usize> = members.iter().copied().filter(|&m| m != keep).collect();
        if direct.len() != others.len() {
            star_changed += 1;
        }
        disp_proxy_no += others.len();
        disp_proxy_star += direct.len();
        for &m in &others {
            match kind(m, keep) {
                1 => fd_proxy_no += 1,
                2 => fd_k5_no += 1,
                _ => {}
            }
            if !direct.contains(&m) {
                if rel(clips, m, keep) == Rel::Same {
                    dropped_true += 1;
                } else {
                    dropped_false += 1;
                }
            }
        }
        for &m in &direct {
            match kind(m, keep) {
                1 => fd_proxy_star += 1,
                2 => {
                    fd_k5_star += 1;
                    *k5_variants.entry(clips[m].variant.clone()).or_default() += 1;
                }
                _ => {}
            }
        }
        // Sterngruppe (nur Behaltene und direkte Nachbarn) für B-Cubed nach Sternprüfung.
        for &m in &direct {
            union(&mut star_parent, keep, m);
        }
        // Jede Fassung der Komponente als mögliche behaltene Fassung.
        let (mut u_no, mut u_star) = (false, false);
        for &k in members.iter().filter(|&&i| in_e(i)) {
            for &m in members.iter().filter(|&&m| m != k) {
                let kd = kind(m, k);
                if kd != 0 {
                    let (c_no, c_k5) = (&mut fd_any_no, &mut fd_any_k5_no);
                    if kd == 1 {
                        *c_no += 1;
                        u_no = true;
                    } else {
                        *c_k5 += 1;
                    }
                    if is_full(k, m) {
                        if kd == 1 {
                            fd_any_star += 1;
                            u_star = true;
                        } else {
                            fd_any_k5_star += 1;
                        }
                    }
                }
            }
        }
        comps_unsafe_no += usize::from(u_no);
        comps_unsafe_star += usize::from(u_star);
    }

    // ---- B-Cubed ----
    let bcubed = |parent: &mut Vec<usize>, subset: &dyn Fn(usize) -> bool| -> (f64, f64, f64) {
        let ids: Vec<usize> = (0..n).filter(|&i| subset(i)).collect();
        let mut by_cluster: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut by_content: HashMap<usize, Vec<usize>> = HashMap::new();
        for &i in &ids {
            by_cluster.entry(find(parent, i)).or_default().push(i);
            by_content.entry(clips[i].content).or_default().push(i);
        }
        let (mut p, mut r, mut exact) = (0.0, 0.0, 0usize);
        for &i in &ids {
            let cl = &by_cluster[&find(parent, i)];
            let ct = &by_content[&clips[i].content];
            let inter = cl
                .iter()
                .filter(|&&j| clips[j].content == clips[i].content)
                .count() as f64;
            p += inter / cl.len() as f64;
            r += inter / ct.len() as f64;
        }
        for ct in by_content.values() {
            let r0 = find(parent, ct[0]);
            let same_cluster = ct.iter().all(|&j| find(parent, j) == r0);
            if same_cluster && by_cluster[&r0].len() == ct.len() {
                exact += 1;
            }
        }
        let m = ids.len().max(1) as f64;
        (p / m, r / m, exact as f64)
    };
    let sub_e = |i: usize| in_e(i);
    let sub_all = |_i: usize| true;
    let b_e = bcubed(&mut parent.clone(), &sub_e);
    let b_e_star = bcubed(&mut star_parent.clone(), &sub_e);
    let b_all = bcubed(&mut parent.clone(), &sub_all);
    let contents_e: HashSet<usize> = (0..n)
        .filter(|&i| in_e(i))
        .map(|i| clips[i].content)
        .collect();

    if verbose {
        println!("\n### Kantenebene (Abdeckungsschwelle {thr}, gemessen)\n");
        println!("| Klasse | gefunden / Wahrheit (Recall, Wilson 95 %, Paare abhängig) |");
        println!("|---|---|");
        println!("| K2 (copy, crf*) | {} |", ratio_ci(k2.0, k2.1));
        println!(
            "| K3 (Skalierung, Bildrate, PAL, eq, noise, combo_c) | {} |",
            ratio_ci(k3.0, k3.1)
        );
        println!("| K2+K3 | {} |", ratio_ci(k2.0 + k3.0, k2.1 + k3.1));
        println!(
            "| K4 enthalten (Wahrheit: Quellbereich zu >= 90 % im anderen), als Beziehung gemeldet | {} |",
            ratio_ci(k4_found, k4_truth)
        );
        println!(
            "| K5-Bonus (gleicher Inhalt, eine Seite crop/pad/hflip/logo/combo_a/b) als Vollduplikat | {} |",
            ratio_ci(k5_found, k5_truth)
        );
        println!(
            "\n| Vollduplikat-Kanten gesamt | davon richtig (K2/K3) | falsch (anderer Inhalt, beide K2/K3) | falsch (anderer Inhalt, K5 beteiligt) | Precision |"
        );
        println!("|---|---|---|---|---|");
        println!(
            "| {} | {} | {} | {} | {} |",
            full_total,
            full_tp,
            fp_e,
            fp_k5,
            ratio_ci(full_tp, full_tp + fp_e)
        );
        println!(
            "\nK4-Kanten (nur K2/K3-Clips, anderer Inhalt): gemeldet {}, davon Wahrheit \"enthalten\": {}. Streng: {} der {} gefundenen K2/K3-Kanten bestehen das Dauerverhältnis 0,97 bis 1,03 nicht (mit Abtasttoleranz bestanden).",
            k4_pred, k4_pred_ok, dur_strict_fail, full_tp
        );
        println!("\nVerpasste K2/K3-Kanten nach Grund:\n");
        println!("| Grund | Paare |\n|---|---|");
        for (k, v) in &fn_reasons {
            println!("| {k} | {v} |");
        }
        println!(
            "\nRecall der K2/K3-Kanten nach beteiligter Variante (jedes Paar zählt für beide Seiten) und nach Cliplänge:\n"
        );
        println!("| Gruppe | gefunden / Wahrheit |\n|---|---|");
        for (k, v) in by_variant.iter().chain(by_len.iter()) {
            println!("| {k} | {} |", ratio_ci(v.0, v.1));
        }
        println!("\n### Gruppenebene (gemessen)\n");
        println!("| Auswertung | B-Cubed-Precision | B-Cubed-Recall | exakt richtige Inhalte |");
        println!("|---|---|---|---|");
        let nc = contents_e.len();
        println!(
            "| K2/K3-Clips, Union-Find | {} | {} | {}/{} |",
            pct(b_e.0),
            pct(b_e.1),
            b_e.2,
            nc
        );
        println!(
            "| K2/K3-Clips, nach Sternprüfung | {} | {} | {}/{} |",
            pct(b_e_star.0),
            pct(b_e_star.1),
            b_e_star.2,
            nc
        );
        println!(
            "| alle 1206 Clips (K5-Varianten zählen als Zugehörige), Union-Find | {} | {} | {}/{} |",
            pct(b_all.0),
            pct(b_all.1),
            b_all.2,
            contents_e.len()
        );
        println!(
            "\nKomponenten mit >= 2 Clips: {multi_comps}; davon mit Clips verschiedener Inhalte (K2/K3): {}; über 20 Mitglieder: {big}.",
            mixed.len()
        );
        for m in mixed.iter().take(10) {
            println!("- gemischt: {m}");
        }
        println!(
            "\n### Sicherheitsmaß: falsch-entbehrlich (gerechnet aus den Gruppen, gemessen am Korpus)\n"
        );
        println!(
            "Behaltene Fassung je Gruppe ohne Qualitätsdaten: längste Dauer, dann Frames, dann Name (nur K2/K3-Clips). \"Falsch\" = anderer Inhalt als die behaltene Fassung; \"K5\" = gleicher Inhalt, aber eine Crop/Spiegel/Letterbox/Logo-Variante (nach Plan kein Duplikat).\n"
        );
        println!("| Fall | als entbehrlich markiert | falsch (anderer Inhalt) | K5-Variante |");
        println!("|---|---|---|---|");
        println!(
            "| Behaltene Fassung per Vorschlag, ohne Sternprüfung | {disp_proxy_no} | {fd_proxy_no} | {fd_k5_no} |"
        );
        println!(
            "| Behaltene Fassung per Vorschlag, mit Sternprüfung | {disp_proxy_star} | {fd_proxy_star} | {fd_k5_star} |"
        );
        println!(
            "| jede K2/K3-Fassung einmal als behaltene (Summe aller Wahlen), ohne Sternprüfung | - | {fd_any_no} | {fd_any_k5_no} |"
        );
        println!(
            "| jede K2/K3-Fassung einmal als behaltene (Summe aller Wahlen), mit Sternprüfung | - | {fd_any_star} | {fd_any_k5_star} |"
        );
        println!(
            "\nKomponenten, in denen irgendeine Wahl der behaltenen Fassung einen falschen Treffer ergibt: ohne Sternprüfung {comps_unsafe_no}, mit {comps_unsafe_star}."
        );
        println!(
            "K5-Varianten, die beim Vorschlag mit Sternprüfung als entbehrlich gelten, nach Variante: {k5_variants:?}"
        );
        println!(
            "Sternprüfung verändert {star_changed} von {multi_comps} Gruppen; fallen heraus: {dropped_true} richtige Duplikate (bei dem Vorschlag), {dropped_false} falsche."
        );
    }
    Summary {
        thr,
        rec_k2: k2,
        rec_k3: k3,
        fp_edges: fp_e + fp_k5,
        bcubed: (b_e.0, b_e.1),
        bcubed_star: (b_e_star.0, b_e_star.1),
        false_disp_proxy: (fd_proxy_no, fd_proxy_star),
        false_disp_any: (fd_any_no, fd_any_star),
    }
}

/// Überlappende Basis-Clips: Kettenrisiko.
fn overlaps(ctx: &Ctx, thr: f64) {
    let clips = ctx.clips;
    let n = clips.len();
    let edges: HashMap<(usize, usize), Edge> = ctx
        .pairs
        .iter()
        .map(|p| ((p.q.min(p.t), p.q.max(p.t)), judge(p, thr).0))
        .collect();
    // Inhalts-Paare mit zeitlicher Überlappung (Wahrheit), je ein Vertreter-Paar aus K2/K3-Varianten.
    let mut content_pairs: BTreeMap<(usize, usize), (Rel, f64)> = BTreeMap::new();
    let mut tally: BTreeMap<(usize, usize), HashMap<&'static str, usize>> = BTreeMap::new();
    for a in 0..n {
        for b in a + 1..n {
            if clips[a].cls == Cls::K5 || clips[b].cls == Cls::K5 {
                continue;
            }
            let r = rel(clips, a, b);
            if !matches!(r, Rel::Overlap | Rel::Contained) {
                continue;
            }
            let (ra, rb) = (&clips[a].row, &clips[b].row);
            let ov = (ra.start + ra.len).min(rb.start + rb.len) - ra.start.max(rb.start);
            let key = (
                clips[a].content.min(clips[b].content),
                clips[a].content.max(clips[b].content),
            );
            content_pairs.insert(key, (r, ov / ra.len.min(rb.len)));
            let lab = match edges.get(&(a, b)) {
                None => "kein Kandidat",
                Some(Edge::Full) => "Vollduplikat (FALSCH)",
                Some(Edge::Contained) => "enthalten (K4)",
                Some(Edge::Overlap) => "Überlappung (K4 schwach)",
                Some(Edge::Reject) => "verworfen",
            };
            *tally.entry(key).or_default().entry(lab).or_default() += 1;
        }
    }
    println!("\n### Kettenrisiko an zeitlich überlappenden Inhalten (Abdeckung {thr}, gemessen)\n");
    let contained = content_pairs
        .values()
        .filter(|v| v.0 == Rel::Contained)
        .count();
    println!(
        "Inhaltspaare (ohne K5-Varianten) mit zeitlicher Überlappung: {} (davon \"enthalten\" >= 90 %: {contained}). Je Inhaltspaar werden alle Clip-Paare der K2/K3-Varianten gezählt.\n",
        content_pairs.len()
    );
    let mut total: BTreeMap<&str, usize> = BTreeMap::new();
    for t in tally.values() {
        for (k, v) in t {
            *total.entry(k).or_default() += v;
        }
    }
    println!("| Urteil über Clip-Paare mit überlappendem Inhalt | Paare |\n|---|---|");
    for (k, v) in &total {
        println!("| {k} | {v} |");
    }
    println!(
        "\n| Überlappung des kürzeren Bereichs | Inhaltspaare | davon mit mindestens einer Vollduplikat-Kante |\n|---|---|---|"
    );
    for (lo, hi) in [
        (0.0, 0.25),
        (0.25, 0.5),
        (0.5, 0.75),
        (0.75, 0.9),
        (0.9, 1.01),
    ] {
        let sel: Vec<_> = content_pairs
            .iter()
            .filter(|(_, v)| v.1 >= lo && v.1 < hi)
            .collect();
        let bad = sel
            .iter()
            .filter(|(k, _)| tally[*k].contains_key("Vollduplikat (FALSCH)"))
            .count();
        println!("| {lo:.2} bis {hi:.2} | {} | {bad} |", sel.len());
    }
}

fn peak_rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| {
                l.split_whitespace()
                    .nth(1)
                    .and_then(|v| v.parse::<f64>().ok())
            })
        })
        .map_or(0.0, |kb| kb / 1024.0)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        bail!("Aufruf: dup_stage0 CORPUS INDEX_PDQ QUERY_PDQ [JOBS]");
    }
    let jobs: usize = args.get(4).map_or(Ok(3), |s| s.parse()).context("JOBS")?;
    let t0 = Instant::now();
    let manifest = parse_manifest(&std::fs::read_to_string(
        Path::new(&args[1]).join("manifest.tsv"),
    )?)?;
    let (idx_dir, q_dir) = (Path::new(&args[2]), Path::new(&args[3]));

    // Wahrheit: Inhalt = Quellbereich; Bereiche mit gegenseitiger Überdeckung >= 90 % sind derselbe Inhalt.
    let mut parent: Vec<usize> = (0..manifest.len()).collect();
    for a in 0..manifest.len() {
        for b in a + 1..manifest.len() {
            let (ra, rb) = (&manifest[a], &manifest[b]);
            let same = match (&ra.film, &rb.film) {
                (Some(fa), Some(fb)) if fa == fb => {
                    let ov = (ra.start + ra.len).min(rb.start + rb.len) - ra.start.max(rb.start);
                    ov > 0.0 && ov / ra.len >= 0.9 && ov / rb.len >= 0.9
                }
                _ => false,
            };
            if same {
                union(&mut parent, a, b);
            }
        }
    }
    let mut clips = Vec::with_capacity(manifest.len());
    for (i, row) in manifest.iter().enumerate() {
        let idx_frames = load_frames(idx_dir, &row.clip)?;
        let q_frames = load_frames(q_dir, &row.clip)?;
        let last = idx_frames.iter().map(|f| f.seconds).fold(0.0, f64::max);
        let usable_idx = idx_frames.iter().filter(|f| f.quality >= 50).count();
        let v = variant_of(row);
        clips.push(Clip {
            name: row.clip.clone(),
            row: row.clone(),
            cls: classify_variant(&v),
            variant: v,
            content: find(&mut parent, i),
            idx_frames,
            q_frames,
            dur: last + 1.0,
            usable_idx,
        });
    }
    let t_load = t0.elapsed().as_secs_f64();

    // Index über alle Clips (Qualität >= 50).
    let t1 = Instant::now();
    let mut builder = IndexBuilder::default();
    for c in &clips {
        builder.add_video(c.name.clone(), &c.idx_frames, 50);
    }
    let index: Index = builder.build()?;
    let by_name: HashMap<&str, usize> = clips
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.as_str(), i))
        .collect();
    let t_index = t1.elapsed().as_secs_f64();

    // Selbstabgleich: die kürzere Datei fragt (Dauer, dann nutzbare Frames, dann Name).
    let t2 = Instant::now();
    let shorter = |a: usize, b: usize| {
        (clips[a].dur, clips[a].usable_idx, &clips[b].name).partial_cmp(&(
            clips[b].dur,
            clips[b].usable_idx,
            &clips[a].name,
        )) == Some(std::cmp::Ordering::Less)
    };
    // Randtoleranz der Abdeckung in Sekunden (Vorab-Wert 0 = Segment genau von erstem bis letztem Treffer).
    let margin: f64 = std::env::var("DUP_MARGIN")
        .ok()
        .map_or(Ok(0.0), |s| s.parse())
        .context("DUP_MARGIN")?;
    let cfg = MatchConfig::default();
    let align = AlignConfig::default();
    let ids: Vec<usize> = (0..clips.len()).collect();
    let results = parallel_map(&ids, jobs, |_, &q| -> Result<Vec<Pair>> {
        let found = index.query_video_aligned(&clips[q].q_frames, cfg, MIN_SHARE, align)?;
        let mut out = Vec::new();
        for m in found {
            let t = by_name[m.video.video.as_str()];
            if t == q || !shorter(q, t) {
                continue;
            }
            if let Ok(spec) = std::env::var("DUP_TRACE")
                && let Some((x, y)) = spec.split_once(',')
                && clips[q].name.contains(x)
                && clips[t].name.contains(y)
            {
                eprintln!(
                    "TRACE {} -> {}: share_q {:.2} share_t {:.2}, dur {:.0}/{:.0}",
                    clips[q].name,
                    clips[t].name,
                    m.video.query_in_target,
                    m.video.target_in_query,
                    clips[q].dur,
                    clips[t].dur
                );
                for s in &m.segments {
                    eprintln!("  {s:?}");
                }
            }
            out.push(pair_of(
                &clips,
                q,
                t,
                &m.segments,
                align.offset_tolerance,
                margin,
            ));
        }
        Ok(out)
    });
    let mut pairs = Vec::new();
    let mut failed = 0;
    for r in results {
        match r {
            Ok(p) => pairs.extend(p),
            Err(e) => {
                failed += 1;
                eprintln!("Anfrage gescheitert: {e:#}");
            }
        }
    }
    let t_query = t2.elapsed().as_secs_f64();

    let e_clips = clips.iter().filter(|c| c.cls != Cls::K5).count();
    println!(
        "## Lauf: Index {} / Anfrage {} / Randtoleranz {margin} s\n",
        args[2], args[3]
    );
    println!(
        "Clips {} (K2/K3 {}, K5-Varianten {}); Inhalte (Wahrheit) {}; bei der Wahrheit zusammengelegte Gruppen (gleicher Quellbereich, andere `group`): {}; Index {} Frames in {} Videos; Kandidatenpaare (kürzere Datei fragt): {}; gescheiterte Anfragen: {}.",
        clips.len(),
        e_clips,
        clips.len() - e_clips,
        clips
            .iter()
            .map(|c| c.content)
            .collect::<HashSet<_>>()
            .len(),
        manifest
            .iter()
            .map(|r| &r.group)
            .collect::<HashSet<_>>()
            .len()
            - clips
                .iter()
                .map(|c| c.content)
                .collect::<HashSet<_>>()
                .len(),
        index.len(),
        index.video_count(),
        pairs.len(),
        failed
    );
    println!(
        "\nLaufzeit (Wand, {jobs} Threads): Laden {t_load:.1} s, Index {t_index:.2} s, Selbstabgleich mit Alignment {t_query:.1} s; Spitzen-RAM {:.0} MB.",
        peak_rss_mb()
    );
    let ctx = Ctx {
        clips: &clips,
        pairs: &pairs,
    };
    let main = evaluate(&ctx, PRIMARY, true);
    overlaps(&ctx, PRIMARY);
    println!(
        "\n### Streuung der Abdeckungsschwelle (Vorab-Wert {PRIMARY}; die anderen nur zur Beurteilung der Empfindlichkeit)\n"
    );
    println!(
        "| Schwelle | Recall K2 | Recall K3 | falsche Kanten | B-Cubed P / R | nach Stern P / R | falsch-entbehrlich Vorschlag (ohne / mit Stern) | jede Wahl (ohne / mit) |"
    );
    println!("|---|---|---|---|---|---|---|---|");
    let mut all = vec![main];
    for t in SPREAD {
        all.push(evaluate(&ctx, t, false));
    }
    all.sort_by(|a, b| a.thr.total_cmp(&b.thr));
    for s in &all {
        println!(
            "| {} | {}/{} | {}/{} | {} | {} / {} | {} / {} | {} / {} | {} / {} |",
            s.thr,
            s.rec_k2.0,
            s.rec_k2.1,
            s.rec_k3.0,
            s.rec_k3.1,
            s.fp_edges,
            pct(s.bcubed.0),
            pct(s.bcubed.1),
            pct(s.bcubed_star.0),
            pct(s.bcubed_star.1),
            s.false_disp_proxy.0,
            s.false_disp_proxy.1,
            s.false_disp_any.0,
            s.false_disp_any.1
        );
    }
    println!(
        "\nGesamtlaufzeit {:.1} s, Spitzen-RAM {:.0} MB.",
        t0.elapsed().as_secs_f64(),
        peak_rss_mb()
    );
    Ok(())
}
