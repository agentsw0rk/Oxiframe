//! Zeitliches Alignment: wo und mit welchem Zeitversatz hängen zwei Videos zusammen?
//!
//! Grundlage ist die Ähnlichkeitsmatrix (Anfrage-Frames x Ziel-Frames), in der ein echter
//! gemeinsamer Abschnitt als Diagonale erscheint (Steigung 1, bei geänderter Geschwindigkeit
//! eine andere Steigung). Statt die Matrix aufzubauen, werden nur die Treffer-Paare
//! `(Anfrage-Zeit, Ziel-Zeit)` betrachtet:
//!
//! 1. **Gewichtete Stimmen.** Jedes Paar stimmt für einen Zeitversatz `Ziel - Anfrage` mit dem
//!    Gewicht `1 / sqrt(deg_q * deg_t)` (`deg` = Zahl der Paare, die der Anfrage- bzw. Ziel-Frame
//!    hat). Eine Diagonale aus eindeutigen Frames zählt so pro Frame etwa 1, ein Standbild-Block
//!    (k x k gleiche Frames, k^2 Paare) bringt nur etwa die Gewichtssumme eines kurzen Abschnitts
//!    und verdrängt echte Abschnitte nicht mehr.
//! 2. **Hypothesen.** Die Versätze werden einmal sortiert und in Klassen der Breite
//!    `offset_tolerance / 4` zusammengefasst. Ein Fenster aus vier benachbarten Klassen (Breite
//!    höchstens `offset_tolerance`) mit der größten Gewichtssumme ist die nächste Hypothese. Ein
//!    Max-Heap mit verzögerten Aktualisierungen liefert die Fenster nach Gewicht; nach jeder
//!    Hypothese werden nur die betroffenen Klassen neu bewertet (insgesamt etwa O(P log P)).
//!    Es gibt keine Obergrenze für die Zahl der Hypothesen; erst ab [`MAX_SEGMENTS`] Segmenten
//!    bricht das Alignment mit einem Fehler ab (statt still zu kürzen).
//! 3. Die Paare einer Hypothese werden nach Anfragezeit sortiert und an Lücken größer als
//!    `max_gap` getrennt. Jeder Teil mit mindestens `min_matches` verschiedenen Anfrage-Frames
//!    ist ein [`Segment`]. Ein Anfrage-Frame gehört normalerweise höchstens zu einem Segment
//!    (wer zuerst kommt, also das höhere Gewicht hat, gewinnt).
//!
//!    **Mehrere Kopien (F1).** Kommt dieselbe Anfrage-Stelle mehrfach im Ziel vor, darf ein
//!    weiteres Segment bereits vergebene Anfrage-Frames mitbenutzen, wenn (a) sein Zielbereich
//!    von dem jedes Segments, dessen Frames es mitbenutzt, um mehr als `offset_tolerance`
//!    getrennt ist (eine andere Stelle im Ziel, kein Rand oder Schatten desselben Abschnitts)
//!    und (b) es eigenständige Belege hat: eigene Gewichtssumme mindestens `min_matches`
//!    (doppelte Schwelle der Hypothesensuche) und mindestens `2 * min_matches` Frames, die frei
//!    oder nur von anderen Kopien belegt sind. Bei Standbild-Blöcken überlappen die Zielbereiche
//!    (k x k) oder das Gewicht bleibt unter etwa `2 * sqrt(k / K)` (k x K, k < K); sie liefern
//!    so keine Kopien. Kürzere Wiederholungen (3 bis 5 Frames) bleiben wie bisher unberücksichtigt.
//!    Ohne mitbenutzte Frames gilt die alte Regel unverändert.
//! 4. **Standbild gegen Standbild:** Liefert die gewichtete Suche gar kein Segment (die
//!    Gewichtssumme eines reinen Standbild-Blocks liegt bei etwa `offset_tolerance` + 1 und kann
//!    unter der Schwelle liegen), wird aus den ungewichteten Paaren genau ein Segment gebildet.
//!    Ein reines Standbild-Video liefert so wie bisher ein Segment; neben echten Abschnitten
//!    erscheint ein Standbild-Block nur, wenn er die Schwelle erreicht (höchstens als ein Segment,
//!    Zielbereich nicht gedehnt).
//!
//! **Geschwindigkeit (Steigung ungleich 1).** Zwei Wege, beide nur im Bereich
//! [`MIN_SPEED`]..[`MAX_SPEED`]:
//!
//! - *Standardsteigungen* (25/23,976, 25/24, 30/25, 1001/1000 und ihre Kehrwerte, siehe
//!   [`STANDARD_SPEEDS`]): vor der Suche mit Steigung 1 wird auf den Paaren in gescherten
//!   Koordinaten `o = Ziel - s * Anfrage` abgestimmt. Ein solches Segment gilt nur, wenn es
//!   mindestens 6 Frames hat und die Gerade mindestens 1,5-mal so viele Paare erklärt wie das
//!   beste Fenster mit Steigung 1.
//! - *Verkettung*: aufeinanderfolgende Segmente (Lücke in der Anfrage höchstens `2 * max_gap`,
//!   Ziel monoton) werden zu einer Geraden zusammengefasst, wenn eine Ausgleichsgerade
//!   (Steigung im Bereich, mindestens 95 % der Paare innerhalb `offset_tolerance / 2`) die Paare
//!   deutlich besser beschreibt als die einzelnen Stücke mit Steigung 1 (Rest-Streuung höchstens
//!   0,6-mal so groß). Eine Stufe im Versatz (Schnitt) bleibt dadurch getrennt. Stücke einer
//!   anderen Kopie (Segmente mit mitbenutzten Frames und weit entferntem Versatz) werden dabei
//!   übersprungen statt die Kette abzubrechen.
//!
//! Die Zeiten sind echte Sekunden (Frame-Nummer / Bildrate), nicht Frame-Indizes. Dadurch
//! stören unterschiedliche Bildraten und Abtastphasen nicht.

use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::{BinaryHeap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

use anyhow::{Result, bail, ensure};

use crate::hash::FrameHash;
use crate::matching::MatchConfig;

/// Obergrenze für Treffer-Paare je Video. Standbilder erzeugen quadratisch viele Paare.
pub const MAX_PAIRS: usize = 50_000_000;
/// Sicherheitsgrenze für die Zahl der Segmente je Video. Bei Erreichen bricht das Alignment mit
/// einem Fehler ab, es kürzt nicht still.
pub const MAX_SEGMENTS: usize = 10_000;
/// Kleinste und größte erkannte Geschwindigkeit (Zielsekunden je Anfragesekunde).
pub const MIN_SPEED: f64 = 0.8;
pub const MAX_SPEED: f64 = 1.25;
/// Diskrete Standardsteigungen: PAL-Speedup und Gegenstück, 25/24, 24/25, 30/25 und 25/30,
/// NTSC-Faktor 1001/1000 und Kehrwert.
pub const STANDARD_SPEEDS: [f64; 8] = [
    25.0 / 23.976,
    23.976 / 25.0,
    25.0 / 24.0,
    24.0 / 25.0,
    30.0 / 25.0,
    25.0 / 30.0,
    1.001,
    1.0 / 1.001,
];
/// Klassen je `offset_tolerance`; ein Fenster besteht aus ebenso vielen Klassen.
const WINDOW: i64 = 4;
/// Schwelle der Hypothesensuche als Anteil von `min_matches` (Gewichtssumme).
const THRESHOLD_SHARE: f64 = 0.5;
/// Ein Segment, das vergebene Anfrage-Frames einer anderen Kopie mitbenutzt, braucht eine eigene
/// Gewichtssumme von mindestens diesem Anteil von `min_matches`.
const REUSE_SHARE: f64 = 1.0;
/// ... und mindestens so viele mal `min_matches` Frames (gemessen am Korpus: mit 1x kommen auf
/// `samefilm`-Negativen bei d <= 80 kurze 3-Frame-Segmente hinzu, mit 2x nicht).
const REUSE_FRAMES: usize = 2;
/// Geneigte Hypothesen brauchen mindestens so viele Frames.
const SLOPED_MIN_FRAMES: f64 = 6.0;
/// Lückentoleranz (Sekunden) für Tempo-Geraden und die Verkettung von Segmenten. Bewusst fest und
/// unabhängig von `max_gap`: Mit größerer Toleranz liest die Suche einen Schnitt (Stufe im Versatz)
/// als Tempo-Rampe (Test `step_in_offset_is_not_a_ramp`).
const SLOPE_GAP: f64 = 6.0;
/// Die Gerade muss so viel mehr Paare erklären als Steigung 1.
const SLOPED_GAIN: f64 = 1.5;
/// Steigungen näher an 1 gelten als 1.
const SPEED_EPS: f64 = 5e-4;
/// Größte Zahl Klassen für die dichte Zählung der Standardsteigungen.
const MAX_DENSE_CLASSES: usize = 1 << 25;

#[derive(Debug, Clone, Copy)]
pub struct AlignConfig {
    /// Streuung des Zeitversatzes innerhalb eines Segments in Sekunden. Sollte mindestens so
    /// groß sein wie der Abstand zweier gehashter Frames.
    pub offset_tolerance: f64,
    /// Größte Lücke (Sekunden ohne Treffer in der Anfrage), die ein Segment überbrückt.
    pub max_gap: f64,
    /// Mindestzahl verschiedener Anfrage-Frames je Segment.
    pub min_matches: usize,
}

impl Default for AlignConfig {
    fn default() -> Self {
        Self {
            offset_tolerance: 2.0,
            max_gap: 5.0,
            min_matches: 3,
        }
    }
}

/// Ein zusammenhängender gemeinsamer Abschnitt.
///
/// Die Zuordnung Anfrage zu Ziel ist `Ziel(q) = query_start + offset + speed * (q - query_start)`.
/// `offset` ist also der Zeitversatz `Ziel - Anfrage` bei `query_start` (bei `speed == 1` im
/// ganzen Segment). Bei `speed != 1` wächst oder schrumpft er entlang des Segments.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Segment {
    /// Zeit des ersten und letzten Treffer-Frames in der Anfrage (Sekunden).
    pub query_start: f64,
    pub query_end: f64,
    /// Zeit des ersten und letzten Treffer-Frames im Ziel.
    pub target_start: f64,
    pub target_end: f64,
    /// Zeitversatz `Ziel - Anfrage` bei `query_start` (bei `speed == 1` der Median).
    pub offset: f64,
    /// Geschwindigkeit: Zielsekunden je Anfragesekunde. Genau 1,0 bei gewöhnlichen Segmenten,
    /// sonst im Bereich [`MIN_SPEED`]..[`MAX_SPEED`] (z. B. 1,0427 für PAL-Speedup).
    pub speed: f64,
    /// Zahl der verschiedenen Anfrage-Frames mit Treffer.
    pub matches: usize,
    /// Anteil der Anfrage-Frames zwischen `query_start` und `query_end`, die einen Treffer haben.
    /// Lücken (eingefügte, entfernte oder veränderte Stellen) senken die Dichte.
    pub density: f64,
}

/// Alignment zweier Frame-Listen. Bildet alle Paare mit Distanz höchstens `matching.max_distance`
/// (Brute Force, O(n*m)) und ruft [`align_pairs`] auf. Frames unter `matching.min_quality` zählen nicht.
pub fn align(
    query: &[FrameHash],
    target: &[FrameHash],
    matching: MatchConfig,
    config: AlignConfig,
) -> Result<Vec<Segment>> {
    let usable = |f: &&FrameHash| f.quality >= matching.min_quality;
    let query: Vec<_> = query.iter().filter(usable).collect();
    let target: Vec<_> = target.iter().filter(usable).collect();
    let mut pairs = Vec::new();
    for q in &query {
        for t in &target {
            if q.hash.distance(&t.hash) <= matching.max_distance {
                pairs.push((q.seconds, t.seconds));
                ensure!(pairs.len() <= MAX_PAIRS, too_many());
            }
        }
    }
    let times: Vec<f64> = query.iter().map(|f| f.seconds).collect();
    align_pairs(&pairs, &times, config)
}

/// Wie [`align`], aber die Treffer-Paare kommen aus einem MIH-Index des Ziels im Speicher
/// ([`crate::index::for_each_similar`]) statt aus dem Vergleich aller Paare. Dieselben Paare in
/// derselben Reihenfolge, also dasselbe Ergebnis; lohnt bei großen Listen.
pub fn align_indexed(
    query: &[FrameHash],
    target: &[FrameHash],
    matching: MatchConfig,
    config: AlignConfig,
) -> Result<Vec<Segment>> {
    let usable = |f: &&FrameHash| f.quality >= matching.min_quality;
    let query: Vec<_> = query.iter().filter(usable).collect();
    let target: Vec<_> = target.iter().filter(usable).collect();
    let mut pairs = Vec::new();
    crate::index::for_each_similar(&query, &target, matching.max_distance, |i, j| {
        pairs.push((query[i].seconds, target[j].seconds));
        ensure!(pairs.len() <= MAX_PAIRS, too_many());
        Ok(())
    })?;
    let times: Vec<f64> = query.iter().map(|f| f.seconds).collect();
    align_pairs(&pairs, &times, config)
}

fn too_many() -> String {
    format!(
        "mehr als {MAX_PAIRS} Treffer-Paare (viele gleiche Frames, z. B. Standbilder); \
         --merge-distance fasst sie zusammen"
    )
}

/// Schneller Hasher für Zeit-Schlüssel (Bitmuster von `f64`), nur für interne Tabellen.
#[derive(Default)]
struct BitsHasher(u64);

impl Hasher for BitsHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn write_u64(&mut self, x: u64) {
        let x = (x ^ (x >> 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = x ^ (x >> 29);
    }
}

type Bits = BuildHasherDefault<BitsHasher>;

/// Ein Treffer-Paar mit Gewicht. `pos` ist die Stelle in der Liste, aus der das Paar stammt.
#[derive(Clone, Copy)]
struct Item {
    q: f64,
    t: f64,
    w: f32,
    pos: u32,
}

/// Gefundenes Segment samt je einem Paar `(Anfrage, Ziel)` je Anfrage-Frame (für Verkettung).
#[derive(Clone)]
struct Kept {
    segment: Segment,
    reps: Vec<(f64, f64)>,
    /// Teilt Anfrage-Frames mit einer anderen Kopie (Segment mit getrenntem Zielbereich).
    shared: bool,
}

struct Candidate {
    segment: Segment,
    /// Anfragezeiten der Treffer-Frames (als Bits, für exakten Vergleich).
    frames: Vec<u64>,
    reps: Vec<(f64, f64)>,
    /// Summe der Paar-Gewichte des Teils.
    weight: f64,
}

/// Kern des Alignments auf Treffer-Paaren.
///
/// `pairs`: `(Anfrage-Zeit, Ziel-Zeit)` je ähnlichem Frame-Paar. `query_times`: Zeiten aller
/// verwertbaren Anfrage-Frames (für die Dichte). Ergebnis nach Anfragezeit sortiert.
pub fn align_pairs(
    pairs: &[(f64, f64)],
    query_times: &[f64],
    config: AlignConfig,
) -> Result<Vec<Segment>> {
    ensure!(pairs.len() <= MAX_PAIRS, too_many());
    ensure!(
        config.min_matches >= 1,
        "min_matches muss mindestens 1 sein"
    );
    ensure!(
        config.offset_tolerance > 0.0 && config.offset_tolerance.is_finite(),
        "offset_tolerance muss größer als 0 sein"
    );

    let mut sorted_times = query_times.to_vec();
    sorted_times.sort_by(f64::total_cmp);
    let mut state = State {
        config,
        sorted_times,
        claimed: HashMap::default(),
        more_claims: HashMap::default(),
        kept: Vec::new(),
        deferred: Vec::new(),
    };
    let mut items = weighted_items(pairs);
    let threshold = THRESHOLD_SHARE * config.min_matches as f64;

    state.sloped_stage(&mut items)?;
    search(
        &mut items,
        1.0,
        true,
        threshold,
        config.offset_tolerance,
        |cluster| state.take(cluster, 1.0, threshold, true).map(|_| true),
    )?;
    state.flush_deferred()?;
    if state.kept.is_empty() {
        // Nichts als Beleg, etwa ein reines Standbild-Video: ein Segment aus den ungewichteten
        // Paaren (die Gewichtssumme eines Blocks reicht bei großem `min_matches` nicht).
        search(
            &mut items,
            1.0,
            false,
            config.min_matches as f64,
            config.offset_tolerance,
            |cluster| Ok(state.take(cluster, 1.0, 0.0, false)? == 0),
        )?;
        state.kept.truncate(1);
    } else {
        state.chain();
    }

    let mut out: Vec<Segment> = state.kept.into_iter().map(|k| k.segment).collect();
    out.sort_by(|a, b| a.query_start.total_cmp(&b.query_start));
    Ok(out)
}

/// Paare mit Gewicht `1 / sqrt(deg_q * deg_t)`.
fn weighted_items(pairs: &[(f64, f64)]) -> Vec<Item> {
    let mut deg_q: HashMap<u64, u32, Bits> = HashMap::default();
    let mut deg_t: HashMap<u64, u32, Bits> = HashMap::default();
    for &(q, t) in pairs {
        *deg_q.entry(q.to_bits()).or_default() += 1;
        *deg_t.entry(t.to_bits()).or_default() += 1;
    }
    pairs
        .iter()
        .map(|&(q, t)| {
            let d = f64::from(deg_q[&q.to_bits()]) * f64::from(deg_t[&t.to_bits()]);
            Item {
                q,
                t,
                w: (1.0 / d.sqrt()) as f32,
                pos: 0,
            }
        })
        .collect()
}

/// Sucht Hypothesen auf `items` im Versatz `o = t - speed * q`: Fenster aus [`WINDOW`] Klassen der
/// Breite `tolerance / WINDOW` mit der größten Gewichtssumme (mindestens `threshold`), absteigend.
/// Für jede Hypothese ruft sie `on_hypothesis` mit ihren noch freien Paaren auf; die Paare sind
/// danach verbraucht. Der Aufruf gibt `false` zurück, wenn die Suche enden soll.
fn search(
    items: &mut [Item],
    speed: f64,
    weighted: bool,
    threshold: f64,
    tolerance: f64,
    mut on_hypothesis: impl FnMut(&mut [Item]) -> Result<bool>,
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let off = |it: &Item| it.t - speed * it.q;
    let weight = |it: &Item| if weighted { f64::from(it.w) } else { 1.0 };
    items.sort_unstable_by(|a, b| off(a).total_cmp(&off(b)));

    // Klassen (nur nicht leere): Nummer, erster Index, Gewichtssumme.
    let width = tolerance / WINDOW as f64;
    let o0 = off(&items[0]);
    let mut cid: Vec<i64> = Vec::new();
    let mut cstart: Vec<u32> = Vec::new();
    let mut csum: Vec<f64> = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let id = ((off(it) - o0) / width).floor() as i64;
        if cid.last() != Some(&id) {
            cid.push(id);
            cstart.push(i as u32);
            csum.push(0.0);
        }
        *csum.last_mut().expect("Klasse angelegt") += weight(it);
    }
    cstart.push(items.len() as u32);
    let nc = cid.len();
    let score = |csum: &[f64], k: usize| -> f64 {
        let mut s = 0.0;
        let mut j = k;
        while j < nc && cid[j] < cid[k] + WINDOW {
            s += csum[j];
            j += 1;
        }
        s
    };

    // Max-Heap mit verzögerten Aktualisierungen: Einträge mit veralteter Version werden übersprungen.
    let mut version = vec![0u32; nc];
    let mut heap: BinaryHeap<(u64, Reverse<usize>, u32)> = BinaryHeap::new();
    for k in 0..nc {
        let s = score(&csum, k);
        if s >= threshold {
            heap.push((s.to_bits(), Reverse(k), 0));
        }
    }
    let mut dead = vec![false; items.len()];
    while let Some((_, Reverse(k), v)) = heap.pop() {
        if version[k] != v {
            continue;
        }
        let mut cluster = Vec::new();
        let mut last = k;
        let mut j = k;
        while j < nc && cid[j] < cid[k] + WINDOW {
            for i in cstart[j] as usize..cstart[j + 1] as usize {
                if !dead[i] {
                    dead[i] = true;
                    cluster.push(items[i]);
                }
            }
            csum[j] = 0.0;
            last = j;
            j += 1;
        }
        if cluster.is_empty() {
            continue;
        }
        if !on_hypothesis(&mut cluster)? {
            break;
        }
        // Fenster, die verbrauchte Klassen enthielten, neu bewerten.
        let mut lo = k;
        while lo > 0 && cid[lo - 1] + WINDOW > cid[k] {
            lo -= 1;
        }
        for (m, v) in version.iter_mut().enumerate().take(last + 1).skip(lo) {
            *v += 1;
            let s = score(&csum, m);
            if s >= threshold {
                heap.push((s.to_bits(), Reverse(m), *v));
            }
        }
    }
    Ok(())
}

struct State {
    config: AlignConfig,
    sorted_times: Vec<f64>,
    /// Bereits vergebene Anfrage-Frames (als Bits) mit dem ersten Segment (Index in `kept`).
    claimed: HashMap<u64, u32, Bits>,
    /// Weitere Segmente je Anfrage-Frame (nur bei mehreren Kopien, sonst leer).
    more_claims: HashMap<u64, Vec<u32>, Bits>,
    kept: Vec<Kept>,
    /// Teile mit viel kleinerem Gewicht als ihre Hypothese; sie kommen erst nach allen anderen dran.
    deferred: Vec<Candidate>,
}

impl State {
    /// Macht aus den Paaren einer Hypothese (Versatz mit Steigung `speed`) Segmente und behält die,
    /// die genug freie Frames haben. Gibt die Zahl der behaltenen Segmente zurück.
    fn take(
        &mut self,
        cluster: &mut [Item],
        speed: f64,
        min_weight: f64,
        defer: bool,
    ) -> Result<usize> {
        cluster.sort_by(|a, b| a.q.total_cmp(&b.q).then(a.t.total_cmp(&b.t)));
        let total: f64 = cluster.iter().map(|it| f64::from(it.w)).sum();
        let mut n = 0;
        for c in self.parts(cluster, speed, self.config.max_gap) {
            if c.weight < min_weight {
                continue;
            }
            if defer && c.weight * 2.0 < total {
                // Ein Teil, der nur im Fenster eines viel gewichtigeren Abschnitts mitgekommen ist
                // (z. B. ein Standbild-Block mit zufällig gleichem Versatz), darf dessen Frames
                // nicht vor besseren Hypothesen besetzen.
                self.deferred.push(c);
            } else {
                n += usize::from(self.keep(c)?);
            }
        }
        Ok(n)
    }

    /// Verarbeitet die zurückgestellten Teile nach Gewicht absteigend.
    fn flush_deferred(&mut self) -> Result<()> {
        let mut deferred = std::mem::take(&mut self.deferred);
        deferred.sort_by(|a, b| b.weight.total_cmp(&a.weight));
        for c in deferred {
            self.keep(c)?;
        }
        Ok(())
    }

    /// Ein Anfrage-Frame gehört höchstens zu einem Segment: Wer zuerst kommt, behält ihn. Ausnahme
    /// (F1, siehe Moduldoku): eine weitere Kopie an einer getrennten Stelle im Ziel mit eigenem
    /// Gewicht von mindestens `REUSE_SHARE * min_matches` und mindestens `REUSE_FRAMES * min_matches`
    /// nutzbaren Frames darf vergebene Frames mitbenutzen.
    fn keep(&mut self, c: Candidate) -> Result<bool> {
        let min = self.config.min_matches;
        let enough = |n: usize| n >= min && n * 2 > c.frames.len();
        // `unclaimed`: freie Frames wie bisher; `free`: zusätzlich Frames, deren Segmente alle einen
        // getrennten Zielbereich haben (andere Kopie); `partners`: diese Segmente.
        let (mut unclaimed, mut free) = (0, 0);
        let mut partners: Vec<u32> = Vec::new();
        for f in &c.frames {
            let Some(&first) = self.claimed.get(f) else {
                unclaimed += 1;
                free += 1;
                continue;
            };
            let more = self.more_claims.get(f).map_or(&[][..], Vec::as_slice);
            let owners = || std::iter::once(&first).chain(more);
            if owners().all(|&k| self.apart(k, &c.segment)) {
                free += 1;
                partners.extend(owners());
            }
        }
        let reuse = !enough(unclaimed);
        let own =
            enough(free) && free >= REUSE_FRAMES * min && c.weight >= REUSE_SHARE * min as f64;
        if reuse && !own {
            return Ok(false);
        }
        if self.kept.len() >= MAX_SEGMENTS {
            bail!(
                "mehr als {MAX_SEGMENTS} Segmente; das deutet auf ungeeignete Parameter oder \
                 Material hin (erhöhen Sie --min-matches oder --merge-distance)"
            );
        }
        let idx = self.kept.len() as u32;
        for &f in &c.frames {
            match self.claimed.entry(f) {
                Entry::Vacant(e) => {
                    e.insert(idx);
                }
                Entry::Occupied(_) => self.more_claims.entry(f).or_default().push(idx),
            }
        }
        partners.sort_unstable();
        partners.dedup();
        for &p in &partners {
            self.kept[p as usize].shared = true;
        }
        self.kept.push(Kept {
            segment: c.segment,
            reps: c.reps,
            shared: !partners.is_empty(),
        });
        Ok(true)
    }

    /// Liegen die Zielbereiche des behaltenen Segments `k` und von `s` um mehr als
    /// `offset_tolerance` auseinander (andere Stelle im Ziel)?
    fn apart(&self, k: u32, s: &Segment) -> bool {
        let o = &self.kept[k as usize].segment;
        let tol = self.config.offset_tolerance;
        s.target_start > o.target_end + tol || o.target_start > s.target_end + tol
    }

    /// Teilt die nach Anfragezeit sortierten Paare einer Hypothese an Lücken und macht Kandidaten daraus.
    fn parts(&self, cluster: &[Item], speed: f64, max_gap: f64) -> Vec<Candidate> {
        let config = self.config;
        let mut out = Vec::new();
        let mut start = 0;
        for end in 1..=cluster.len() {
            if end < cluster.len() && cluster[end].q - cluster[end - 1].q <= max_gap {
                continue;
            }
            let part = &cluster[start..end];
            start = end;

            let groups = part.chunk_by(|a, b| a.q == b.q).count();
            if groups < config.min_matches {
                continue;
            }
            let mut offsets: Vec<f64> = part.iter().map(|p| p.t - speed * p.q).collect();
            offsets.sort_by(f64::total_cmp);
            let median = offsets[offsets.len() / 2];
            // Zielbereich: je Anfrage-Frame das Paar, dessen Versatz dem typischen am nächsten liegt.
            // Sonst würden gleiche Frames (Standbilder) im Ziel den Bereich über das Segment hinaus dehnen.
            let mut frames = Vec::with_capacity(groups);
            let mut reps = Vec::with_capacity(groups);
            for group in part.chunk_by(|a, b| a.q == b.q) {
                let nearest = group
                    .iter()
                    .min_by(|a, b| {
                        (a.t - speed * a.q - median)
                            .abs()
                            .total_cmp(&(b.t - speed * b.q - median).abs())
                    })
                    .expect("Gruppe ist nicht leer");
                frames.push(nearest.q.to_bits());
                reps.push((nearest.q, nearest.t));
            }
            let (query_start, query_end) = (part[0].q, part[part.len() - 1].q);
            let target_start = reps.iter().map(|r| r.1).fold(f64::INFINITY, f64::min);
            let target_end = reps.iter().map(|r| r.1).fold(f64::NEG_INFINITY, f64::max);
            out.push(Candidate {
                segment: Segment {
                    query_start,
                    query_end,
                    target_start,
                    target_end,
                    offset: median + (speed - 1.0) * query_start,
                    speed,
                    matches: frames.len(),
                    density: self.density(query_start, query_end, frames.len()),
                },
                frames,
                reps,
                weight: part.iter().map(|p| f64::from(p.w)).sum(),
            });
        }
        out
    }

    fn density(&self, query_start: f64, query_end: f64, matches: usize) -> f64 {
        let in_range = self.sorted_times.partition_point(|&t| t <= query_end)
            - self.sorted_times.partition_point(|&t| t < query_start);
        matches as f64 / in_range.max(matches) as f64
    }

    /// Abstimmung in gescherten Koordinaten `o = Ziel - s * Anfrage` für die Standardsteigungen
    /// auf allen noch freien Paaren. Nimmt nur Geraden an, die deutlich mehr Paare erklären als
    /// Steigung 1; verbrauchte Paare werden aus `items` entfernt.
    fn sloped_stage(&mut self, items: &mut Vec<Item>) -> Result<()> {
        let tol = self.config.offset_tolerance;
        let width = tol / WINDOW as f64;
        let max_gap = SLOPE_GAP / 2.0;
        let min_frames = SLOPED_MIN_FRAMES.max(2.0 * self.config.min_matches as f64);
        let mut dead = vec![false; items.len()];
        let mut any = false;
        for (i, it) in items.iter_mut().enumerate() {
            it.pos = i as u32;
        }
        for &speed in &STANDARD_SPEEDS {
            let off = |it: &Item| it.t - speed * it.q;
            let (mut lo, mut hi, mut live) = (f64::INFINITY, f64::NEG_INFINITY, 0usize);
            for (it, _) in items.iter().zip(&dead).filter(|(_, d)| !**d) {
                lo = lo.min(off(it));
                hi = hi.max(off(it));
                live += 1;
            }
            if live < self.config.min_matches {
                break;
            }
            let classes = ((hi - lo) / width).floor() as usize + 1;
            if classes > MAX_DENSE_CLASSES {
                continue;
            }
            let class = |it: &Item| (((off(it) - lo) / width).floor() as usize).min(classes - 1);
            let mut sums = vec![0f32; classes];
            for (it, _) in items.iter().zip(&dead).filter(|(_, d)| !**d) {
                sums[class(it)] += it.w;
            }
            // Fenster mit genug Gewicht markieren.
            let mut hot = vec![false; classes];
            let w = WINDOW as usize;
            let mut window: f64 = sums[..w.min(classes)].iter().map(|&x| f64::from(x)).sum();
            let mut any_hot = false;
            for j in 0..classes {
                // Fenster [j, j + WINDOW)
                if window >= min_frames {
                    hot[j..(j + w).min(classes)].fill(true);
                    any_hot = true;
                }
                window -= f64::from(sums[j]);
                if j + w < classes {
                    window += f64::from(sums[j + w]);
                }
            }
            drop(sums);
            if !any_hot {
                continue;
            }
            let mut sub: Vec<Item> = items
                .iter()
                .zip(&dead)
                .filter(|(it, d)| !**d && hot[class(it)])
                .map(|(it, _)| *it)
                .collect();
            drop(hot);
            search(&mut sub, speed, true, min_frames, tol, |cluster| {
                cluster.sort_by(|a, b| a.q.total_cmp(&b.q).then(a.t.total_cmp(&b.t)));
                // Bei konsistenter Geraden gilt die doppelte Lückentoleranz (Lücken von 4 bis 5 s
                // zwischen den Treffern kommen bei echtem Material vor, z. B. an Szenenwechseln).
                for mut c in self.parts(cluster, speed, 2.0 * max_gap) {
                    if !self.sloped_ok(&mut c, min_frames) {
                        continue;
                    }
                    let (q0, q1) = (c.segment.query_start, c.segment.query_end);
                    if self.keep(c)? {
                        // Nur die Paare des angenommenen Teils sind verbraucht, nicht die Stücke
                        // anderer Abschnitte, die zufällig im selben gescherten Fenster liegen.
                        let from = cluster.partition_point(|it| it.q < q0);
                        let to = cluster.partition_point(|it| it.q <= q1);
                        for it in &cluster[from..to] {
                            dead[it.pos as usize] = true;
                        }
                        any = true;
                    }
                }
                Ok(true)
            })?;
        }
        if any {
            let mut i = 0;
            items.retain(|_| {
                i += 1;
                !dead[i - 1]
            });
        }
        Ok(())
    }

    /// Prüft einen geneigten Kandidaten: genug Frames, deutlich besser als Steigung 1, brauchbare
    /// Ausgleichsgerade. Setzt dann Geschwindigkeit und Versatz aus der Geraden.
    fn sloped_ok(&self, c: &mut Candidate, min_frames: f64) -> bool {
        let tol = self.config.offset_tolerance;
        let m = c.reps.len() as f64;
        if m < min_frames
            || c.weight < min_frames
            || m < SLOPED_GAIN * best_window(&c.reps, tol) as f64
        {
            return false;
        }
        let Some((a, s)) = fit_line(&c.reps) else {
            return false;
        };
        if !(MIN_SPEED..=MAX_SPEED).contains(&s) || (s - 1.0).abs() < SPEED_EPS {
            return false;
        }
        let inliers = c
            .reps
            .iter()
            .filter(|r| (r.1 - (a + s * r.0)).abs() <= tol / 2.0)
            .count();
        if (inliers as f64) < 0.9 * m {
            return false;
        }
        c.segment.speed = s;
        c.segment.offset = a + s * c.segment.query_start - c.segment.query_start;
        true
    }

    /// Verkettet aufeinanderfolgende Segmente mit Steigung 1, die zusammen auf einer Geraden mit
    /// Steigung ungleich 1 liegen (siehe Moduldoku).
    fn chain(&mut self) {
        let mut kept = std::mem::take(&mut self.kept);
        kept.sort_by(|a, b| a.segment.query_start.total_cmp(&b.segment.query_start));
        let link = SLOPE_GAP;
        // Stück einer anderen Kopie: teilt Frames mit einer Kopie und hat einen weit entfernten
        // Versatz. Es wird übersprungen (bleibt für seine eigene Kette), statt die Kette abzubrechen.
        let other_copy = |prev: &Segment, k: &Kept| {
            let s = &k.segment;
            k.shared
                && ((s.target_start - s.query_start) - (prev.target_end - prev.query_end)).abs()
                    > link
        };
        let mut used = vec![false; kept.len()];
        let mut out = Vec::with_capacity(kept.len());
        for i in 0..kept.len() {
            if used[i] {
                continue;
            }
            used[i] = true;
            let mut pieces = vec![&kept[i]];
            let mut merged = None;
            for j in i + 1..kept.len() {
                let prev = &pieces[pieces.len() - 1].segment;
                if used[j] || other_copy(prev, &kept[j]) {
                    continue;
                }
                let s = &kept[j].segment;
                if s.query_start - prev.query_end > link || s.target_start < prev.target_start {
                    break;
                }
                pieces.push(&kept[j]);
                match self.fit_chain(&pieces) {
                    Some(m) => {
                        merged = Some(m);
                        used[j] = true;
                    }
                    None => break,
                }
            }
            out.push(merged.unwrap_or_else(|| kept[i].clone()));
        }
        self.kept = out;
    }

    /// Ausgleichsgerade über die Paare der Kette; `None`, wenn sie die Paare nicht deutlich besser
    /// erklärt als die einzelnen Stücke mit Steigung 1.
    fn fit_chain(&self, pieces: &[&Kept]) -> Option<Kept> {
        let tol = self.config.offset_tolerance;
        let all: Vec<(f64, f64)> = pieces.iter().flat_map(|p| p.reps.iter().copied()).collect();
        let (a, s) = fit_line(&all)?;
        let inliers = |a: f64, s: f64| -> Vec<(f64, f64)> {
            all.iter()
                .copied()
                .filter(|r| (r.1 - (a + s * r.0)).abs() <= tol / 2.0)
                .collect()
        };
        let (a, s) = fit_line(&inliers(a, s))?;
        let inl = inliers(a, s);
        if !(MIN_SPEED..=MAX_SPEED).contains(&s)
            || (s - 1.0).abs() < SPEED_EPS
            || (inl.len() as f64) < 0.95 * all.len() as f64
        {
            return None;
        }
        // Streuung um die Gerade gegen die Streuung innerhalb der Stücke (Stücke mit Steigung 1:
        // Versatz je Stück konstant, geneigte Stücke: um ihre eigene Gerade).
        let rms_line = (inl
            .iter()
            .map(|r| (r.1 - (a + s * r.0)).powi(2))
            .sum::<f64>()
            / inl.len() as f64)
            .sqrt();
        let (mut sum, mut n) = (0.0, 0usize);
        for p in pieces {
            let seg = &p.segment;
            if seg.speed == 1.0 {
                let mut o: Vec<f64> = p.reps.iter().map(|r| r.1 - r.0).collect();
                o.sort_by(f64::total_cmp);
                let median = o[o.len() / 2];
                sum += o.iter().map(|x| (x - median).powi(2)).sum::<f64>();
            } else {
                let at = |q: f64| seg.query_start + seg.offset + seg.speed * (q - seg.query_start);
                sum += p.reps.iter().map(|r| (r.1 - at(r.0)).powi(2)).sum::<f64>();
            }
            n += p.reps.len();
        }
        let rms_ref = (sum / n as f64).sqrt();
        let flat = pieces.iter().all(|p| p.segment.speed == 1.0);
        // Nur flache Stücke: die Gerade muss deutlich besser sein (sonst ist es eine Stufe, ein Schnitt).
        // Mit geneigten Stücken genügt Verträglichkeit mit deren eigener Streuung.
        let limit = if flat {
            0.6 * rms_ref
        } else {
            1.3 * rms_ref + 0.05
        };
        if rms_line > limit {
            return None;
        }
        let query_start = inl.iter().map(|r| r.0).fold(f64::INFINITY, f64::min);
        let query_end = inl.iter().map(|r| r.0).fold(f64::NEG_INFINITY, f64::max);
        let segment = Segment {
            query_start,
            query_end,
            target_start: inl.iter().map(|r| r.1).fold(f64::INFINITY, f64::min),
            target_end: inl.iter().map(|r| r.1).fold(f64::NEG_INFINITY, f64::max),
            offset: a + s * query_start - query_start,
            speed: s,
            matches: inl.len(),
            density: self.density(query_start, query_end, inl.len()),
        };
        let shared = pieces.iter().any(|p| p.shared);
        Some(Kept {
            segment,
            reps: inl,
            shared,
        })
    }
}

/// Kleinste Quadrate `t = a + s * q`; `None` bei weniger als 2 verschiedenen Anfragezeiten.
fn fit_line(reps: &[(f64, f64)]) -> Option<(f64, f64)> {
    let n = reps.len() as f64;
    let mq = reps.iter().map(|r| r.0).sum::<f64>() / n;
    let mt = reps.iter().map(|r| r.1).sum::<f64>() / n;
    let sxx: f64 = reps.iter().map(|r| (r.0 - mq).powi(2)).sum();
    if sxx <= 0.0 || !sxx.is_finite() {
        return None;
    }
    let sxy: f64 = reps.iter().map(|r| (r.0 - mq) * (r.1 - mt)).sum();
    let s = sxy / sxx;
    Some((mt - s * mq, s))
}

/// Größte Zahl Paare in einem Versatzfenster (Steigung 1) der Breite `tol`.
fn best_window(reps: &[(f64, f64)], tol: f64) -> usize {
    let mut o: Vec<f64> = reps.iter().map(|r| r.1 - r.0).collect();
    o.sort_by(f64::total_cmp);
    let (mut best, mut lo) = (0, 0);
    for hi in 0..o.len() {
        while o[hi] - o[lo] > tol {
            lo += 1;
        }
        best = best.max(hi - lo + 1);
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::PdqHash;

    /// Paare für Frames 0..n mit Zeitversatz `offset`, ohne die Frames in `skip`.
    fn diagonal(n: usize, offset: f64, skip: &[usize]) -> Vec<(f64, f64)> {
        (0..n)
            .filter(|i| !skip.contains(i))
            .map(|i| (i as f64, i as f64 + offset))
            .collect()
    }

    fn times(n: usize) -> Vec<f64> {
        (0..n).map(|i| i as f64).collect()
    }

    fn cfg() -> AlignConfig {
        AlignConfig::default()
    }

    #[test]
    fn identical_videos_give_one_full_segment() {
        let s = align_pairs(&diagonal(20, 0.0, &[]), &times(20), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].query_start, s[0].query_end), (0.0, 19.0));
        assert_eq!(s[0].offset, 0.0);
        assert_eq!(s[0].matches, 20);
        assert_eq!(s[0].density, 1.0);
    }

    #[test]
    fn clip_gets_offset_and_range() {
        // Anfrage 20 s lang, nur Sekunden 5..13 kommen im Ziel bei 40..48 vor.
        let pairs: Vec<_> = (5..13).map(|i| (i as f64, i as f64 + 35.0)).collect();
        let s = align_pairs(&pairs, &times(20), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].query_start, s[0].query_end), (5.0, 12.0));
        assert_eq!((s[0].target_start, s[0].target_end), (40.0, 47.0));
        assert_eq!(s[0].offset, 35.0);
        assert_eq!(s[0].matches, 8);
        assert_eq!(s[0].density, 1.0);
    }

    #[test]
    fn small_gap_is_bridged_and_lowers_density() {
        // Sekunden 8 und 9 fehlen (veränderte Stelle), Lücke 2 s <= max_gap.
        let s = align_pairs(&diagonal(20, 0.0, &[8, 9]), &times(20), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].matches, 18);
        assert!((s[0].density - 18.0 / 20.0).abs() < 1e-9);
    }

    #[test]
    fn large_gap_splits_segments() {
        let s = align_pairs(
            &diagonal(20, 0.0, &[8, 9, 10, 11, 12, 13]),
            &times(20),
            cfg(),
        )
        .unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].query_start, s[0].query_end), (0.0, 7.0));
        assert_eq!((s[1].query_start, s[1].query_end), (14.0, 19.0));
    }

    #[test]
    fn two_different_offsets_in_one_query() {
        // Erste Hälfte stammt aus Ziel-Sekunde 100, zweite aus Sekunde 300 (z. B. Kompilation).
        let mut pairs: Vec<_> = (0..10).map(|i| (i as f64, 100.0 + i as f64)).collect();
        pairs.extend((10..20).map(|i| (i as f64, 290.0 + i as f64)));
        let s = align_pairs(&pairs, &times(20), cfg()).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].offset, s[1].offset), (100.0, 290.0));
    }

    #[test]
    fn sampling_jitter_stays_one_segment() {
        // Ziel wird versetzt abgetastet: Versatz schwankt zwischen 0,3 und 0,9 s.
        let pairs: Vec<_> = (0..20)
            .map(|i| (i as f64, i as f64 + 0.3 + 0.6 * ((i % 3) as f64 / 2.0)))
            .collect();
        let s = align_pairs(&pairs, &times(20), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].matches, 20);
    }

    #[test]
    fn static_scene_does_not_create_phantom_segments() {
        // 10 gleiche Frames gegen 10 gleiche Frames: alle 100 Paare passen.
        let pairs: Vec<_> = (0..10)
            .flat_map(|q| (0..10).map(move |t| (q as f64, t as f64)))
            .collect();
        let s = align_pairs(&pairs, &times(10), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].matches, 10);
    }

    #[test]
    fn target_range_ignores_identical_frames_before_the_segment() {
        // Im Ziel steht vor dem eigentlichen Abschnitt (Versatz 15) ein Standbild, das dem
        // ersten Anfrage-Frame ebenfalls gleicht (Versatz 13 und 14).
        let mut pairs = vec![(0.0, 13.0), (0.0, 14.0)];
        pairs.extend((0..10).map(|i| (i as f64, 15.0 + i as f64)));
        let s = align_pairs(&pairs, &times(10), cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].offset, 15.0);
        assert_eq!((s[0].target_start, s[0].target_end), (15.0, 24.0));
        assert_eq!(s[0].matches, 10);
    }

    #[test]
    fn too_few_matches_give_nothing() {
        assert!(
            align_pairs(&diagonal(2, 0.0, &[]), &times(20), cfg())
                .unwrap()
                .is_empty()
        );
        assert!(align_pairs(&[], &times(5), cfg()).unwrap().is_empty());
        // Zufällig verstreute Paare ohne gemeinsamen Versatz.
        let scattered = [(0.0, 50.0), (3.0, 7.0), (9.0, 200.0), (14.0, 31.0)];
        assert!(
            align_pairs(&scattered, &times(20), cfg())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rejects_bad_config() {
        let bad = AlignConfig {
            min_matches: 0,
            ..cfg()
        };
        assert!(align_pairs(&[], &[], bad).is_err());
    }

    /// Einfacher xorshift-Zufall für die Tests, gleichverteilt in [0, 1).
    struct Rng(u64);

    impl Rng {
        fn unit(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// Paare auf der Geraden `Ziel = start + speed * q` für q = 0..n, Versatz je Paar +-`jitter`.
    fn line(n: usize, start: f64, speed: f64, jitter: f64, seed: u64) -> Vec<(f64, f64)> {
        let mut rng = Rng(seed);
        (0..n)
            .map(|i| {
                let q = i as f64;
                (q, start + speed * q + (rng.unit() * 2.0 - 1.0) * jitter)
            })
            .collect()
    }

    fn assert_speed(pairs: &[(f64, f64)], n: usize, speed: f64) {
        let s = align_pairs(pairs, &times(n), cfg()).unwrap();
        assert_eq!(s.len(), 1, "{s:?}");
        assert!((s[0].speed - speed).abs() < 0.003, "{:?}", s[0]);
        assert_eq!((s[0].query_start, s[0].query_end), (0.0, (n - 1) as f64));
        assert!(s[0].matches >= n * 95 / 100, "{:?}", s[0]);
        // Zielbereich folgt der Geraden.
        assert!((s[0].target_end - (10.0 + speed * (n - 1) as f64)).abs() < 1.5);
        // `offset` ist der Versatz bei query_start.
        assert!((s[0].offset - 10.0).abs() < 1.0, "{:?}", s[0]);
    }

    #[test]
    fn pal_speedup_with_jitter_is_one_segment() {
        for seed in 1..=5 {
            assert_speed(&line(600, 10.0, 25.0 / 23.976, 0.4, seed), 600, 1.0427);
        }
    }

    #[test]
    fn speed_25_over_24_with_jitter_is_one_segment() {
        for seed in 1..=5 {
            assert_speed(&line(600, 10.0, 25.0 / 24.0, 0.4, seed), 600, 25.0 / 24.0);
        }
        // Verlangsamung: 24/25
        assert_speed(&line(600, 10.0, 0.96, 0.4, 9), 600, 0.96);
    }

    #[test]
    fn gaps_of_four_to_five_seconds_do_not_break_a_sloped_line() {
        // Wie bei echtem Material: Treffer fehlen an Szenenwechseln (Lücken über `max_gap`).
        let mut pairs = line(120, 10.0, 25.0 / 23.976, 0.4, 3);
        pairs.retain(|p| !(11.0..=13.0).contains(&p.0) && !(35.0..=38.0).contains(&p.0));
        let s = align_pairs(&pairs, &times(120), cfg()).unwrap();
        assert_eq!(s.len(), 1, "{s:?}");
        assert!((s[0].speed - 1.0427).abs() < 0.005, "{:?}", s[0]);
    }

    #[test]
    fn unusual_speed_is_chained_from_pieces() {
        // 1,1 ist keine Standardsteigung: erst die Verkettung der Stücke findet die Gerade.
        let pairs = line(400, 5.0, 1.1, 0.3, 4);
        let s = align_pairs(&pairs, &times(400), cfg()).unwrap();
        assert_eq!(s.len(), 1, "{s:?}");
        assert!((s[0].speed - 1.1).abs() < 0.005, "{:?}", s[0]);
        assert!(s[0].matches >= 380);
    }

    #[test]
    fn ordinary_segments_keep_speed_exactly_one() {
        for seed in 1..=10 {
            let s = align_pairs(&line(300, 40.0, 1.0, 0.5, seed), &times(300), cfg()).unwrap();
            assert_eq!(s.len(), 1);
            assert_eq!(s[0].speed, 1.0);
        }
        // Mehrere Abschnitte mit verschiedenen Versätzen und Lücken: nie eine Scheinsteigung.
        let mut pairs = diagonal(60, 100.0, &[20, 21, 22, 23]);
        pairs.extend((70..140).map(|i| (i as f64, i as f64 + 103.0)));
        let s = align_pairs(&pairs, &times(140), cfg()).unwrap();
        assert!(s.len() >= 2);
        assert!(s.iter().all(|x| x.speed == 1.0), "{s:?}");
    }

    #[test]
    fn step_in_offset_is_not_a_ramp() {
        // Zwei Stücke mit Versatz 0 und 3 (ein Schnitt), Lücke 6 s: bleiben zwei Segmente.
        let mut pairs: Vec<_> = (0..40).map(|i| (i as f64, i as f64)).collect();
        pairs.extend((46..86).map(|i| (i as f64, i as f64 + 3.0)));
        let s = align_pairs(&pairs, &times(86), cfg()).unwrap();
        assert_eq!(s.len(), 2, "{s:?}");
        assert!(s.iter().all(|x| x.speed == 1.0));
    }

    #[test]
    fn half_and_double_speed_are_not_forced_into_one_segment() {
        for speed in [0.5, 2.0] {
            let pairs: Vec<_> = (0..600)
                .map(|i| (i as f64, 10.0 + speed * i as f64))
                .collect();
            let s = align_pairs(&pairs, &times(600), cfg()).unwrap();
            assert!(s.iter().all(|x| x.speed == 1.0), "{speed}: {s:?}");
            assert!(s.iter().all(|x| x.matches < 10), "{speed}: {s:?}");
        }
    }

    #[test]
    fn more_than_100_offsets_give_more_than_100_segments() {
        // 150 Clips à 6 s; jeder stammt aus einer anderen Stelle des Ziels (verschiedene Versätze).
        let mut pairs = Vec::new();
        let mut offsets = Vec::new();
        for k in 0..150 {
            let target = 20_000.0 + 50.0 * ((k * 37) % 150) as f64;
            offsets.push(target - 10.0 * k as f64);
            for i in 0..6 {
                pairs.push(((k * 10 + i) as f64, target + i as f64));
            }
        }
        offsets.sort_by(f64::total_cmp);
        assert!(offsets.windows(2).all(|w| w[1] - w[0] >= 5.0), "Testdaten");
        let s = align_pairs(&pairs, &times(1500), cfg()).unwrap();
        assert_eq!(s.len(), 150);
    }

    #[test]
    fn still_block_does_not_displace_real_segments() {
        // 120 echte Abschnitte à 4 Frames (je 4 Paare) und ein Block 80 x 80 (6400 Paare).
        // Ohne Gewichtung belegt der Block (viele Fenster mit je mehr Paaren) die Hypothesen.
        let mut pairs = Vec::new();
        for k in 0..120 {
            for i in 0..4 {
                let q = (k * 10 + i) as f64;
                pairs.push((q, q + 5000.0 + 10.0 * k as f64));
            }
        }
        for q in 0..80 {
            for t in 0..80 {
                pairs.push((2000.0 + q as f64, 20000.0 + t as f64));
            }
        }
        let s = align_pairs(&pairs, &times(2100), cfg()).unwrap();
        let real: Vec<_> = s.iter().filter(|x| x.query_start < 1500.0).collect();
        assert_eq!(real.len(), 120, "{}", s.len());
        let block: Vec<_> = s.iter().filter(|x| x.query_start >= 1500.0).collect();
        assert!(block.len() <= 1, "{block:?}");
        for b in block {
            assert!(
                b.target_start >= 20000.0 && b.target_end <= 20079.0,
                "{b:?}"
            );
            assert_eq!(b.speed, 1.0);
        }
    }

    #[test]
    fn still_block_next_to_real_segment_gives_at_most_one_extra() {
        let mut pairs = diagonal(50, 10.0, &[]);
        for q in 0..30 {
            for t in 0..30 {
                pairs.push((100.0 + q as f64, 500.0 + t as f64));
            }
        }
        let s = align_pairs(&pairs, &times(140), cfg()).unwrap();
        assert!(
            s.iter().any(|x| x.offset == 10.0 && x.matches == 50),
            "{s:?}"
        );
        assert!(s.len() <= 2, "{s:?}");
    }

    #[test]
    fn pure_static_scene_gives_one_segment_even_with_high_min_matches() {
        // Ohne anderen Beleg (Fallback auf ungewichtete Paare): genau ein Segment.
        let pairs: Vec<_> = (0..10)
            .flat_map(|q| (0..10).map(move |t| (q as f64, t as f64)))
            .collect();
        let c = AlignConfig {
            min_matches: 10,
            ..cfg()
        };
        let s = align_pairs(&pairs, &times(10), c).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].matches, 10);
        assert_eq!(s[0].speed, 1.0);
    }

    fn frame(byte: u8, seconds: f64) -> FrameHash {
        FrameHash {
            frame: 0,
            seconds,
            quality: 100,
            hash: PdqHash([byte; 32]),
            run: 1,
        }
    }

    #[test]
    fn align_from_frames() {
        // Ziel: 12 verschiedene Frames bei 0..11 s. Anfrage: Frames 4..9, bei 0..5 s.
        let target: Vec<_> = (0..12)
            .map(|i| frame(1 << (i % 8) | (i as u8) << 4, i as f64))
            .collect();
        let query: Vec<_> = (4..10)
            .map(|i| frame(1 << (i % 8) | (i as u8) << 4, (i - 4) as f64))
            .collect();
        // Die Hashes sind byteweise konstant; verschiedene Bytes liegen weit genug auseinander.
        let m = MatchConfig {
            max_distance: 0,
            ..MatchConfig::default()
        };
        let s = align(&query, &target, m, cfg()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].offset, 4.0);
        assert_eq!((s[0].query_start, s[0].query_end), (0.0, 5.0));
        assert_eq!((s[0].target_start, s[0].target_end), (4.0, 9.0));
    }
}
