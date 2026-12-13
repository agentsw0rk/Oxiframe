//! Tests des Alignments für lange Videos (Stufe 1 des Testkonzepts).
//!
//! Die Treffer-Paare `(Anfragezeit, Zielzeit)` werden synthetisch erzeugt (fester Seed, daher
//! reproduzierbar) und mit `align_pairs` ausgewertet. Geprüft wird per IoU-Zuordnung gegen die
//! erwarteten Segmente (Anfrage- UND Zielintervall, IoU >= 0,5) sowie über den Grenzfehler in
//! Sekunden.
//!
//! - Normale Tests (schnell) laufen bei `cargo test`.
//! - Bekannte Lücken sind `#[ignore = "bekannte Lücke: ..."]`: sie prüfen die GEWÜNSCHTE Eigenschaft
//!   und schlagen heute fehl. Ausführen mit `cargo test --release --test align_long -- --ignored`.
//! - Skalierungstest (`scaling_*`): `... -- --ignored --nocapture --test-threads=1`.

use std::time::Instant;

use oxiframe::align::{AlignConfig, Segment, align_pairs};

// ---------------------------------------------------------------- Zufall

/// xorshift64* mit festem Seed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Gleichverteilt in [0, 1).
    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    /// Ganzzahl in lo..hi (hi ausgeschlossen).
    fn int(&mut self, lo: usize, hi: usize) -> usize {
        lo + (self.next_u64() % (hi - lo) as u64) as usize
    }
}

// ---------------------------------------------------------------- Paar-Generator

/// Erwartetes Segment (Sekunden, Anfang und Ende jeweils einschließlich).
#[derive(Debug, Clone, Copy)]
struct Expected {
    q0: f64,
    q1: f64,
    t0: f64,
    t1: f64,
}

/// Diagonale: Anfrage-Sekunden `q0..q0+len`, Ziel `q + offset`. Je Sekunde ein Paar.
/// `dropout`: Ausfallwahrscheinlichkeit, höchstens 2 Ausfälle hintereinander (Standard-`max_gap` ist
/// 3 s, mehr würde das Segment legitim trennen); erstes und letztes Paar bleiben erhalten.
/// `jitter`: Versatz je Paar gleichverteilt in +-jitter.
fn diagonal(
    rng: &mut Rng,
    pairs: &mut Vec<(f64, f64)>,
    q0: f64,
    len: usize,
    offset: f64,
    dropout: f64,
    jitter: f64,
) -> Expected {
    let mut misses = 0;
    for i in 0..len {
        let edge = i == 0 || i == len - 1;
        if !edge && misses < 2 && rng.unit() < dropout {
            misses += 1;
            continue;
        }
        misses = 0;
        let q = q0 + i as f64;
        pairs.push((q, q + offset + rng.range(-jitter, jitter)));
    }
    Expected {
        q0,
        q1: q0 + (len - 1) as f64,
        t0: q0 + offset,
        t1: q0 + (len - 1) as f64 + offset,
    }
}

/// Zufällige Paare im Hintergrund.
fn noise(rng: &mut Rng, pairs: &mut Vec<(f64, f64)>, count: usize, q_max: f64, t_max: f64) {
    for _ in 0..count {
        pairs.push((rng.range(0.0, q_max).floor(), rng.range(0.0, t_max).floor()));
    }
}

/// Alle Paare zwischen zwei Standbild-Blöcken (k x k).
fn still_block(pairs: &mut Vec<(f64, f64)>, q0: f64, t0: f64, k: usize) {
    for q in 0..k {
        for t in 0..k {
            pairs.push((q0 + q as f64, t0 + t as f64));
        }
    }
}

fn query_times(from: f64, to: f64) -> Vec<f64> {
    let mut t = Vec::new();
    let mut x = from;
    while x < to {
        t.push(x);
        x += 1.0;
    }
    t
}

// ---------------------------------------------------------------- Auswertung

fn iou(a0: f64, a1: f64, b0: f64, b1: f64) -> f64 {
    // Intervalle einschließlich der Endpunkte, jede Sekunde zählt (daher +1).
    let inter = (a1.min(b1) - a0.max(b0) + 1.0).max(0.0);
    let union = (a1 - a0 + 1.0) + (b1 - b0 + 1.0) - inter;
    inter / union
}

#[derive(Debug)]
struct Report {
    expected: usize,
    found: usize,
    /// Erwartete Segmente mit passendem gefundenem Segment (IoU >= 0,5 in Anfrage UND Ziel).
    matched: usize,
    /// Gefundene Segmente, die zu keinem erwarteten Segment gehören.
    phantoms: usize,
    /// Größter Grenzfehler (Anfang/Ende, Anfrage/Ziel) über alle zugeordneten Paare, Sekunden.
    max_boundary_error: f64,
}

fn evaluate(found: &[Segment], expected: &[Expected]) -> Report {
    let mut used = vec![false; found.len()];
    let (mut matched, mut max_err) = (0, 0.0f64);
    for e in expected {
        let best = found
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let iq = iou(e.q0, e.q1, s.query_start, s.query_end);
                let it = iou(e.t0, e.t1, s.target_start, s.target_end);
                (i, iq, it)
            })
            .filter(|&(_, iq, it)| iq >= 0.5 && it >= 0.5)
            .max_by(|a, b| (a.1 + a.2).total_cmp(&(b.1 + b.2)));
        if let Some((i, _, _)) = best {
            let s = &found[i];
            used[i] = true;
            matched += 1;
            for err in [
                (s.query_start - e.q0).abs(),
                (s.query_end - e.q1).abs(),
                (s.target_start - e.t0).abs(),
                (s.target_end - e.t1).abs(),
            ] {
                max_err = max_err.max(err);
            }
        }
    }
    Report {
        expected: expected.len(),
        found: found.len(),
        matched,
        phantoms: used.iter().filter(|u| !**u).count(),
        max_boundary_error: max_err,
    }
}

fn cfg() -> AlignConfig {
    AlignConfig::default()
}

// ---------------------------------------------------------------- F8: Schnittliste 2 h

/// Baut aus einer Referenz von 7200 s mit 40 Szenen eine bearbeitete Fassung: 5 Einfügungen
/// (neues Material), 3 Löschungen, 2 Vertauschungen. Gibt Paare, Anfragezeiten und erwartete
/// Segmente zurück.
fn edit_list(seed: u64) -> (Vec<(f64, f64)>, Vec<f64>, Vec<Expected>) {
    let mut rng = Rng::new(seed);
    // 40 Szenen, Länge 150..=210 s; die letzte füllt auf 7200 s auf (Ziehung wiederholen, falls
    // sie unter 100 s oder über 300 s fällt).
    let lens = loop {
        let mut lens: Vec<usize> = (0..39).map(|_| rng.int(150, 211)).collect();
        let used: usize = lens.iter().sum();
        if (7200 - 300..=7200 - 100).contains(&used) {
            lens.push(7200 - used);
            break lens;
        }
    };

    // Szene = (Start in der Referenz, Länge).
    let mut start = 0;
    let mut scenes: Vec<(f64, usize)> = Vec::new();
    for &l in &lens {
        scenes.push((start as f64, l));
        start += l;
    }
    // Zwei Vertauschungen (nicht benachbart, verschiedene Szenen).
    for _ in 0..2 {
        let i = rng.int(1, 18);
        let j = rng.int(22, 38);
        scenes.swap(i, j);
    }
    // Drei Löschungen.
    for _ in 0..3 {
        let i = rng.int(1, scenes.len() - 1);
        scenes.remove(i);
    }
    // Fünf Einfügungen von neuem Material (`None`) an verschiedenen Stellen.
    // Eintrag = (Referenzstart oder None, Länge).
    let mut items: Vec<(Option<f64>, usize)> = scenes.iter().map(|&(s, l)| (Some(s), l)).collect();
    let mut inserted = Vec::new();
    while inserted.len() < 5 {
        let at = rng.int(1, items.len());
        if !inserted.contains(&at) {
            inserted.push(at);
        }
    }
    inserted.sort_unstable_by(|a, b| b.cmp(a)); // von hinten einfügen, Positionen bleiben gültig
    for at in inserted {
        items.insert(at, (None, rng.int(10, 61)));
    }

    let mut pairs = Vec::new();
    let mut expected: Vec<Expected> = Vec::new();
    let mut q = 0.0;
    let mut prev_end: Option<f64> = None; // Referenzende des vorigen, unmittelbar anschließenden Eintrags
    for (src, len) in items {
        match src {
            None => prev_end = None,
            Some(r) => {
                let dropout = rng.range(0.01, 0.10);
                let e = diagonal(&mut rng, &mut pairs, q, len, r - q, dropout, 0.5);
                if prev_end == Some(r) {
                    // Schließt in Anfrage und Referenz lückenlos an: ein gemeinsames Segment.
                    let last = expected.last_mut().unwrap();
                    last.q1 = e.q1;
                    last.t1 = e.t1;
                } else {
                    expected.push(e);
                }
                prev_end = Some(r + len as f64);
            }
        }
        q += len as f64;
    }
    noise(&mut rng, &mut pairs, (q * 0.3) as usize, q, 7200.0);
    (pairs, query_times(0.0, q), expected)
}

#[test]
fn f8_edit_list_two_hours() {
    for seed in 1..=5 {
        let (pairs, times, expected) = edit_list(seed);
        let found = align_pairs(&pairs, &times, cfg()).unwrap();
        let r = evaluate(&found, &expected);
        println!("F8 Seed {seed}: {r:?} ({} Paare)", pairs.len());
        assert_eq!(r.matched, r.expected, "Seed {seed}: {r:?}");
        assert_eq!(r.phantoms, 0, "Seed {seed}: {r:?}");
        assert!(r.max_boundary_error <= 2.0, "Seed {seed}: {r:?}");
        assert_eq!(r.found, r.expected, "Seed {seed}: {r:?}");
        assert!(
            found.iter().all(|s| s.speed == 1.0),
            "Seed {seed}: Scheinsteigung"
        );
    }
}

// ---------------------------------------------------------------- F9: 30-s-Clip in 3-h-Ziel

#[test]
fn f9_thirty_second_clip_in_three_hour_target() {
    let target_len = 3.0 * 3600.0;
    for seed in 1..=50 {
        let mut rng = Rng::new(1000 + seed);
        let offset = rng.range(0.0, target_len - 30.0).floor();
        let mut pairs = Vec::new();
        let e = diagonal(&mut rng, &mut pairs, 0.0, 30, offset, 0.05, 0.5);
        // Jeder Anfrage-Frame ähnelt zufällig auch ein paar Ziel-Frames.
        noise(&mut rng, &mut pairs, 30 * 4, 30.0, target_len);
        let found = align_pairs(&pairs, &query_times(0.0, 30.0), cfg()).unwrap();
        let r = evaluate(&found, &[e]);
        assert_eq!(r.matched, 1, "Seed {seed}: {r:?} {found:?}");
        assert_eq!(r.phantoms, 0, "Seed {seed}: {r:?} {found:?}");
        assert!(r.max_boundary_error <= 2.0, "Seed {seed}: {r:?}");
        assert!((found[0].offset - offset).abs() <= 0.5, "Seed {seed}");
        assert_eq!(found[0].speed, 1.0, "Seed {seed}");
    }
}

// ---------------------------------------------------------------- F3: Standbild-Block

#[test]
fn f3_still_block_600_by_600() {
    // Anfrage 3600 s. Davor und danach echte Diagonale (Versatz +100), mittendrin ein Standbild
    // (Sekunden 1000..1600), das im Ziel ebenfalls 600 gleiche Frames (5000..5600) hat.
    let mut rng = Rng::new(7);
    let mut pairs = Vec::new();
    let a = diagonal(&mut rng, &mut pairs, 0.0, 1000, 100.0, 0.02, 0.5);
    let b = diagonal(&mut rng, &mut pairs, 1600.0, 2000, 100.0, 0.02, 0.5);
    still_block(&mut pairs, 1000.0, 5000.0, 600);
    let found = align_pairs(&pairs, &query_times(0.0, 3600.0), cfg())
        .expect("Standbild-Block darf das Alignment nicht abbrechen");
    for s in &found {
        println!("F3 Segment {s:?}");
    }
    // Das Standbild darf höchstens ein Segment liefern, dessen Zielbereich im Standbild liegt und
    // nicht über 5000..5600 hinaus gedehnt ist; alles andere wäre ein Phantom.
    let mut still = 0;
    for s in &found {
        if s.query_start >= 999.0 && s.query_end <= 1600.0 {
            still += 1;
            assert!(
                s.target_start >= 5000.0 && s.target_end <= 5599.0,
                "Zielbereich gedehnt: {s:?}"
            );
        }
    }
    assert!(still <= 1, "{still} Segmente im Standbild: {found:?}");
    // Die echten Segmente bleiben erhalten (Standbild-Paare dürfen sie nicht verdrängen).
    let r = evaluate(&found, &[a, b]);
    assert_eq!(r.matched, 2, "{r:?}");
    assert!(r.max_boundary_error <= 2.0, "{r:?}");
    assert_eq!(found.len() - still, 2, "Phantomsegmente: {found:?}");
}

// ---------------------------------------------------------------- Bekannte Lücken

/// F3b: Ein sehr großer Standbild-Block (2,25 Mio. Paare) darf die echten Segmente nicht verdrängen
/// (früher: je Runde das Fenster mit den meisten Paaren, der Block belegte alle 100 Hypothesen).
/// Die Gewichtung `1/sqrt(deg_q*deg_t)` macht den Block gleichwertig mit einem kurzen Abschnitt.
#[test]
fn f3b_big_still_block_starves_real_segments() {
    let mut rng = Rng::new(33);
    let mut pairs = Vec::new();
    let mut expected = Vec::new();
    for k in 0..100 {
        let q0 = k as f64 * 400.0;
        expected.push(diagonal(
            &mut rng,
            &mut pairs,
            q0,
            300,
            50_000.0 + k as f64 * 10.0,
            0.02,
            0.5,
        ));
    }
    still_block(&mut pairs, 100_000.0, 200_000.0, 1500);
    let found = align_pairs(&pairs, &query_times(0.0, 102_000.0), cfg()).unwrap();
    let r = evaluate(&found, &expected);
    println!("F3b: {r:?}");
    assert_eq!(r.matched, 100, "{r:?}");
    assert!(r.max_boundary_error <= 2.0, "{r:?}");
    assert!(found.len() <= 101, "höchstens ein Block-Segment: {r:?}");
}

/// F11: 150 Clips mit 150 verschiedenen Versätzen in einer Anfrage: 150 Segmente (früher durch
/// eine Obergrenze von 100 Hypothesen auf 100 beschränkt).
#[test]
fn f11_150_clips_with_150_offsets() {
    let mut rng = Rng::new(11);
    let mut pairs = Vec::new();
    let mut expected = Vec::new();
    // 150 Clips à 20 s hintereinander in der Anfrage (Abstand 10 s). Die Versätze sind alle
    // verschieden und liegen mindestens 10 s auseinander (also weit außerhalb von `offset_tolerance`),
    // in zufälliger Reihenfolge.
    let mut slots: Vec<usize> = (0..150).collect();
    for i in (1..slots.len()).rev() {
        let j = rng.int(0, i + 1);
        slots.swap(i, j);
    }
    for (k, slot) in slots.iter().enumerate() {
        let q0 = k as f64 * 30.0;
        let offset = 1000.0 + *slot as f64 * 10.0;
        expected.push(diagonal(&mut rng, &mut pairs, q0, 20, offset, 0.02, 0.5));
    }
    let found = align_pairs(&pairs, &query_times(0.0, 4500.0), cfg()).unwrap();
    let r = evaluate(&found, &expected);
    println!("F11: {r:?}");
    assert_eq!(r.matched, 150, "{r:?}");
    assert_eq!(r.phantoms, 0, "{r:?}");
}

/// F1: Dieselbe Anfrage-Stelle kommt 3x im Ziel vor. Gewünscht: 3 Segmente (je Kopie eins).
#[test]
#[ignore = "bekannte Lücke (F1): ein Anfrage-Frame gehört nur einem Segment, gemessen: 1 statt 3 Segmente (2 Kopien fehlen); nicht Teil der Steigungs-/Gewichtungsarbeit"]
fn f1_same_query_passage_three_times_in_target() {
    let mut rng = Rng::new(1);
    let mut pairs = Vec::new();
    let mut expected = Vec::new();
    for offset in [1000.0, 3000.0, 5000.0] {
        expected.push(diagonal(&mut rng, &mut pairs, 0.0, 100, offset, 0.02, 0.5));
    }
    let found = align_pairs(&pairs, &query_times(0.0, 100.0), cfg()).unwrap();
    let r = evaluate(&found, &expected);
    println!("F1: {r:?}");
    assert_eq!(found.len(), 3, "{r:?}");
    assert_eq!(r.matched, 3, "{r:?}");
}

/// F7: Geschwindigkeitsänderung (PAL-Speedup +4,27 %): die Paare liegen auf einer Geraden mit
/// Steigung 1,0427 statt 1. Erwartet: 1 Segment über die ganze Länge mit Tempo 1,0427.
#[test]
fn f7_pal_speedup_slope() {
    let mut pairs = Vec::new();
    let (slope, n) = (1.0427, 1800usize);
    for i in 0..n {
        let q = i as f64;
        pairs.push((q, 10.0 + slope * q));
    }
    let expected = Expected {
        q0: 0.0,
        q1: (n - 1) as f64,
        t0: 10.0,
        t1: 10.0 + slope * (n - 1) as f64,
    };
    let found = align_pairs(&pairs, &query_times(0.0, n as f64), cfg()).unwrap();
    let r = evaluate(&found, &[expected]);
    println!("F7: {r:?}");
    assert_eq!(found.len(), 1, "{r:?}");
    assert_eq!(r.matched, 1, "{r:?}");
    assert!((found[0].speed - slope).abs() < 1e-3, "{:?}", found[0]);
    assert!(r.max_boundary_error <= 2.0, "{r:?}");
}

// ---------------------------------------------------------------- Skalierung (Langläufer)

/// Höchster Speicherverbrauch (VmHWM) in MB. `None` ohne /proc (nicht Linux).
fn max_rss_mb() -> Option<f64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = s.lines().find(|l| l.starts_with("VmHWM:"))?;
    let kb: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024.0)
}

/// Setzt den Spitzenwert (VmHWM) auf den aktuellen Wert zurück (Linux >= 4.0).
fn reset_peak_rss() -> bool {
    std::fs::write("/proc/self/clear_refs", "5").is_ok()
}

/// Synthetische Paare: 300 Diagonalen (je 600 s, verschiedene Versätze) plus Füllung bis `n`
/// Paare, entweder als Zufallsrauschen oder als Standbild-Block (k x k).
fn scaling_pairs(n: usize, still: bool) -> (Vec<(f64, f64)>, Vec<Expected>) {
    let mut rng = Rng::new(99);
    let mut pairs = Vec::with_capacity(n);
    let mut expected = Vec::new();
    // Anfrage- und Zielzeit bis 3e5 s; Segmente in der Anfrage nebeneinander (300 x 1000 s Raster).
    for k in 0..300 {
        let q0 = k as f64 * 1000.0;
        let offset = rng.range(-q0, 300_000.0 - q0 - 600.0).floor();
        expected.push(diagonal(&mut rng, &mut pairs, q0, 600, offset, 0.02, 0.5));
    }
    let rest = n.saturating_sub(pairs.len());
    if still {
        let k = (rest as f64).sqrt() as usize;
        still_block(&mut pairs, 150_000.0, 10_000.0, k);
    }
    let rest = n.saturating_sub(pairs.len());
    noise(&mut rng, &mut pairs, rest, 300_000.0, 300_000.0);
    (pairs, expected)
}

#[test]
#[ignore = "Langläufer"]
fn scaling_align_pairs() {
    let reset = reset_peak_rss();
    println!("Max-RSS-Rücksetzen per /proc/self/clear_refs: {reset}");
    let times = query_times(0.0, 300_000.0);
    for (n, limit_s) in [
        (1_000_000usize, Some(10.0)),
        (10_000_000, None),
        (50_000_000, Some(300.0)),
    ] {
        for still in [false, true] {
            reset_peak_rss();
            let (pairs, expected) = scaling_pairs(n, still);
            let rss_input = max_rss_mb();
            let started = Instant::now();
            let found = align_pairs(&pairs, &times, cfg());
            let secs = started.elapsed().as_secs_f64();
            let rss = max_rss_mb();
            let desc = match &found {
                Ok(f) => {
                    let r = evaluate(f, &expected);
                    format!(
                        "{} Segmente ({} von {} zugeordnet, {} ohne Zuordnung)",
                        f.len(),
                        r.matched,
                        r.expected,
                        r.phantoms
                    )
                }
                Err(e) => format!("Fehler: {e}"),
            };
            println!(
                "SKALIERUNG {n:>10} Paare ({}): {secs:7.2} s, {desc}, Max-RSS {:.0} MB (nur Eingabe: {:.0} MB)",
                if still {
                    "300 Versätze + Standbild"
                } else {
                    "300 Versätze + Rauschen"
                },
                rss.unwrap_or(f64::NAN),
                rss_input.unwrap_or(f64::NAN),
            );
            if let Some(limit) = limit_s {
                assert!(secs < limit, "{n} Paare: {secs:.1} s >= {limit} s");
            }
            drop(pairs);
        }
    }
}
