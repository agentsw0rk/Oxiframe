//! Duplikate und beste Fassung: reine Entscheidungslogik (docs/plan-duplikate.md, Stufe 1).
//!
//! Ohne Dateien, Prozesse und Uhr; baut für `wasm32-unknown-unknown`. Der Kern bekommt fertige
//! Frame-Hashes, das Ergebnis des Alignments ([`crate::align::Segment`]) und Dateimetadaten und
//! liefert einen Bericht. **Aufteilung:** Die Kandidatensuche (Index), das Alignment je Paar
//! (`Index::query_video_aligned` bzw. [`crate::align::align`], beides schon hier im Kern), das
//! Hashen, Prüfsummen, ffprobe-/Container-Lesen und alles mit Dateizugriff liegen außerhalb
//! (Haupt-Crate bzw. Beispielprogramm). Hier liegen:
//!
//! 1. [`classify_pair`]: Kante aus Segmenten (Abdeckung beider Seiten mit Randtoleranz, Tempo,
//!    Dauerverhältnis, Klasse Vollduplikat / Teilkopie / Schnittfassung / Überlappung / verändert).
//! 2. [`analyze`]: Union-Find über Vollduplikat-Kanten, Wahl der behaltenen Fassung (Bildrang,
//!    Spurkriterien, Pfad als Gleichstand), **Sternprüfung**, Spurschlüssel, Dominanz und Konflikt.
//! 3. [`pairs_to_confirm`]: Paare, die für die Sternprüfung noch ausgerichtet werden müssen.
//!
//! Alles ist reihenfolgeunabhängig: Dateien werden intern nach Pfad geordnet, Ergebnisse sind
//! sortiert; dieselbe Eingabe in anderer Reihenfolge (oder aus anderen Threads) ergibt denselben
//! Bericht. Das Programm löscht nichts; „entbehrlich“ ist nur ein Vorschlag.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::align::{STANDARD_SPEEDS, Segment};
use crate::hash::FrameHash;

/// Schwellen. Alle Werte sind Festlegungen aus dem Plan (Abschnitt 3.3, 7a) und stehen vor der
/// Messung auf Volllängen-Fassungen fest.
#[derive(Debug, Clone)]
pub struct DupConfig {
    /// Frames darunter zählen nicht (wie `MatchConfig::min_quality`).
    pub min_quality: u8,
    /// Abdeckung beider Seiten für ein Vollduplikat.
    pub min_coverage: f64,
    /// Randtoleranz der Abdeckung in Sekunden (Plan 7a: 0,5 s, aus der Stufe-0-Diagnose).
    pub margin: f64,
    /// Relative Abweichung vom Standardtempo (Liste: 1 und [`STANDARD_SPEEDS`]).
    pub speed_tol: f64,
    /// Dauerverhältnis nach Tempokorrektur 1 +- diese Zahl (dazu ein Abtastschritt je kürzerer Dauer).
    pub duration_tol: f64,
    /// Abstand der Index-Frames in Sekunden (für Dauertoleranz und Suchfenster der Distanz).
    pub sample_step: f64,
    /// `offset_tolerance` des Alignments (Segmente einer Geraden liegen höchstens so weit auseinander).
    pub align_tol: f64,
    /// Gemeinsamer Abschnitt in Sekunden, ab dem eine Überlappung gemeldet wird.
    pub overlap_min_span: f64,
    /// Mindestzahl verwertbarer Frames, damit eine Datei geprüft werden kann.
    pub min_frames: usize,
    /// Mittlere (Median) Distanz der ausgerichteten Frames darüber: Kante gilt als „verändert“
    /// (z. B. Logo) und nie als Vollduplikat. Startwert 16 = halbe Treffer-Schwelle (Festlegung,
    /// nicht an Daten angepasst).
    pub clean_median: f64,
    /// Zwei aufeinanderfolgende Frames mit höchstens dieser Distanz gelten als gleich (Standbild).
    pub static_pair_distance: u32,
    /// Anteil gleicher Folgeframes, ab dem eine Datei als Standbild/Diashow gilt und nie gruppiert wird.
    pub static_share: f64,
    /// Mehr Mitglieder als dies: Warnung (Verdacht auf Standbild- oder Vorspannmaterial).
    pub large_group: usize,
}

impl Default for DupConfig {
    fn default() -> Self {
        Self {
            min_quality: 50,
            min_coverage: 0.9,
            margin: 0.5,
            speed_tol: 0.005,
            duration_tol: 0.03,
            sample_step: 1.0,
            align_tol: 2.0,
            overlap_min_span: 30.0,
            min_frames: 3,
            clean_median: 16.0,
            static_pair_distance: 4,
            static_share: 0.9,
            large_group: 20,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Kante aus Segmenten
// ---------------------------------------------------------------------------------------------

/// Klasse einer Kante (Anfrage = kürzere Datei, Ziel = längere).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    /// Gleicher Bildinhalt von Anfang bis Ende (K2/K3): gruppiert.
    Full,
    /// Anfrage steckt (zusammenhängend) im Ziel: Teilkopie, nur Beziehung.
    Contained,
    /// Anfrage steckt in mehreren Stücken mit Versatzsprung im Ziel: Schnittfassung, nur Beziehung.
    Cut,
    /// Nur ein gemeinsamer Abschnitt (Intro, Abspann, Szene): nur Beziehung.
    Overlap,
    /// Abdeckung wie Vollduplikat, aber die Frames weichen deutlich ab (Logo, Einblendung): nur
    /// Beziehung, nie entbehrlich.
    Altered,
    /// Kein Beleg.
    Reject,
}

/// Messwerte und Urteil zu einem Paar.
#[derive(Debug, Clone, Serialize)]
pub struct Edge {
    pub kind: EdgeKind,
    /// Kurzer Grund bei `Reject`, sonst leer.
    pub reason: &'static str,
    /// Abdeckung der verwertbaren Frames der Anfrage und des Ziels durch die Hauptgerade.
    pub coverage_query: f64,
    pub coverage_target: f64,
    /// Abdeckung der Anfrage durch alle Segmente gleicher Steigung (auch mit anderem Versatz).
    pub coverage_query_any: f64,
    /// Zielsekunden je Anfragesekunde (Tempo) und Versatz der Hauptgeraden.
    pub speed: f64,
    pub offset: f64,
    /// Zahl der Segmente der Hauptgeraden und Summe ihrer Längen in der Anfrage.
    pub segments: usize,
    pub span: f64,
    /// Median der Distanz ausgerichteter Frame-Paare (None ohne Paare).
    pub median_distance: Option<f64>,
    /// Zeitbereich im Ziel (Teilkopie: wo die Anfrage steckt).
    pub range_target: Option<(f64, f64)>,
}

impl Edge {
    fn reject(reason: &'static str) -> Self {
        Self {
            kind: EdgeKind::Reject,
            reason,
            coverage_query: 0.0,
            coverage_target: 0.0,
            coverage_query_any: 0.0,
            speed: 1.0,
            offset: 0.0,
            segments: 0,
            span: 0.0,
            median_distance: None,
            range_target: None,
        }
    }
}

/// Eingabe für [`classify_pair`]. Die Anfrage ist die kürzere Datei.
pub struct PairInput<'a> {
    pub query: &'a [FrameHash],
    pub target: &'a [FrameHash],
    pub query_duration: f64,
    pub target_duration: f64,
    pub segments: &'a [Segment],
}

fn usable<'a>(frames: &'a [FrameHash], cfg: &DupConfig) -> Vec<&'a FrameHash> {
    let mut v: Vec<&FrameHash> = frames
        .iter()
        .filter(|f| f.quality >= cfg.min_quality)
        .collect();
    v.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
    v
}

fn covered(times: &[f64], ranges: &[(f64, f64)], eps: f64) -> usize {
    times
        .iter()
        .filter(|&&x| ranges.iter().any(|&(a, b)| x >= a - eps && x <= b + eps))
        .count()
}

fn near_standard_speed(speed: f64, tol: f64) -> bool {
    std::iter::once(1.0)
        .chain(STANDARD_SPEEDS)
        .any(|v| (speed / v - 1.0).abs() <= tol)
}

/// Gerade eines Segments: Ziel = speed * Anfrage + line.
fn line(s: &Segment) -> f64 {
    s.query_start * (1.0 - s.speed) + s.offset
}

/// Bildet die Kante aus dem Alignment (Plan 3.3).
///
/// Hauptgerade: das Segment mit den meisten Treffern und alle Segmente gleicher Steigung
/// (Abweichung höchstens 0,002), deren Gerade höchstens `align_tol` entfernt liegt. Die Abdeckung
/// einer Seite ist der Anteil ihrer verwertbaren Frames, die höchstens `margin` Sekunden außerhalb
/// eines Segments dieser Hauptgeraden liegen.
pub fn classify_pair(input: &PairInput, cfg: &DupConfig) -> Edge {
    let qf = usable(input.query, cfg);
    let tf = usable(input.target, cfg);
    if qf.len() < cfg.min_frames || tf.len() < cfg.min_frames {
        return Edge::reject("too_few_frames");
    }
    let mut best: Option<&Segment> = None;
    for s in input.segments {
        if best.is_none_or(|b| s.matches > b.matches) {
            best = Some(s);
        }
    }
    let Some(best) = best else {
        return Edge::reject("no_segment");
    };
    let same_slope = |s: &&Segment| (s.speed - best.speed).abs() <= 0.002;
    let any: Vec<&Segment> = input.segments.iter().filter(same_slope).collect();
    let cons: Vec<&Segment> = any
        .iter()
        .copied()
        .filter(|s| (line(s) - line(best)).abs() <= cfg.align_tol)
        .collect();
    let qt: Vec<f64> = qf.iter().map(|f| f.seconds).collect();
    let tt: Vec<f64> = tf.iter().map(|f| f.seconds).collect();
    let eps = 1e-9 + cfg.margin;
    let q_ranges: Vec<(f64, f64)> = cons.iter().map(|s| (s.query_start, s.query_end)).collect();
    let t_ranges: Vec<(f64, f64)> = cons
        .iter()
        .map(|s| (s.target_start, s.target_end))
        .collect();
    let q_any: Vec<(f64, f64)> = any.iter().map(|s| (s.query_start, s.query_end)).collect();
    let cov_q = covered(&qt, &q_ranges, eps) as f64 / qt.len() as f64;
    let cov_t = covered(&tt, &t_ranges, eps) as f64 / tt.len() as f64;
    let cov_q_any = covered(&qt, &q_any, eps) as f64 / qt.len() as f64;
    let span: f64 = cons.iter().map(|s| s.query_end - s.query_start).sum();
    let range_target = cons
        .iter()
        .map(|s| (s.target_start, s.target_end))
        .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)));

    let median = median_distance(&qf, &tf, &cons);
    let mut edge = Edge {
        kind: EdgeKind::Reject,
        reason: "",
        coverage_query: cov_q,
        coverage_target: cov_t,
        coverage_query_any: cov_q_any,
        speed: best.speed,
        offset: best.offset,
        segments: cons.len(),
        span,
        median_distance: median,
        range_target,
    };
    let thr = cfg.min_coverage;
    if cov_q >= thr && cov_t >= thr {
        let ratio = input.query_duration * best.speed / input.target_duration;
        let quant = cfg.sample_step / input.query_duration.min(input.target_duration);
        if !near_standard_speed(best.speed, cfg.speed_tol) {
            edge.reason = "speed_not_standard";
        } else if (ratio - 1.0).abs() > cfg.duration_tol + quant {
            edge.reason = "duration_ratio";
        } else if median.is_some_and(|m| m > cfg.clean_median) {
            edge.kind = EdgeKind::Altered;
        } else {
            edge.kind = EdgeKind::Full;
        }
    } else if cov_q >= thr {
        edge.kind = EdgeKind::Contained;
    } else if cov_q_any >= thr && any.len() > cons.len() {
        edge.kind = EdgeKind::Cut;
    } else if span >= cfg.overlap_min_span {
        edge.kind = EdgeKind::Overlap;
    } else {
        edge.reason = "coverage";
    }
    edge
}

/// Kleinste Distanz von `h` zu einem Frame aus `list` (nach Zeit sortiert) bis `half` Sekunden
/// neben `center`.
fn nearest_distance(list: &[&FrameHash], center: f64, half: f64, h: &FrameHash) -> Option<u32> {
    let lo = list.partition_point(|t| t.seconds < center - half);
    list[lo..]
        .iter()
        .take_while(|t| t.seconds <= center + half)
        .map(|t| h.hash.distance(&t.hash))
        .min()
}

fn spacing(v: &[&FrameHash]) -> f64 {
    match (v.first(), v.last()) {
        (Some(a), Some(b)) if v.len() >= 2 => (b.seconds - a.seconds) / (v.len() - 1) as f64,
        _ => f64::INFINITY,
    }
}

/// Median der Distanz ausgerichteter Frame-Paare der Hauptgeraden.
///
/// Es wird über die **gröbere** der beiden Frame-Listen gelaufen und je Frame der nächste Frame der
/// feineren Liste gesucht (höchstens 1,5 Abstände der feineren Liste neben der erwarteten Zeit).
/// Sonst wäre eine dichte Anfrage gegen einen 1-s-Index nur wegen des Zeitabstands „verändert“.
/// Frame-Listen müssen nach Zeit sortiert sein.
fn median_distance(qf: &[&FrameHash], tf: &[&FrameHash], cons: &[&Segment]) -> Option<f64> {
    let (sq, st) = (spacing(qf), spacing(tf));
    let mut dists: Vec<u32> = Vec::new();
    if sq >= st {
        // Anfrage grob (oder gleich): je Anfrage-Frame im Ziel suchen
        let half = 1.5 * st.min(sq).max(1e-3);
        for q in qf {
            let Some(s) = cons
                .iter()
                .find(|s| q.seconds >= s.query_start - 1e-9 && q.seconds <= s.query_end + 1e-9)
            else {
                continue;
            };
            let expect = s.query_start + s.offset + s.speed * (q.seconds - s.query_start);
            dists.extend(nearest_distance(tf, expect, half, q));
        }
    } else {
        // Ziel grob: je Ziel-Frame in der dichten Anfrage suchen (Umkehrung der Abbildung)
        let half = 1.5 * sq.max(1e-3);
        for t in tf {
            let Some(s) = cons
                .iter()
                .find(|s| t.seconds >= s.target_start - 1e-9 && t.seconds <= s.target_end + 1e-9)
            else {
                continue;
            };
            let expect = s.query_start + (t.seconds - s.query_start - s.offset) / s.speed;
            dists.extend(nearest_distance(qf, expect, half, t));
        }
    }
    if dists.is_empty() {
        return None;
    }
    dists.sort_unstable();
    let n = dists.len();
    Some(if n % 2 == 1 {
        f64::from(dists[n / 2])
    } else {
        f64::from(dists[n / 2 - 1] + dists[n / 2]) / 2.0
    })
}

/// Kennzahlen einer Frame-Liste (für Leere, Schwarzbilder, Standbilder).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FrameStats {
    pub total: usize,
    pub usable: usize,
    /// Anteil aufeinanderfolgender verwertbarer Frames mit Distanz höchstens
    /// `static_pair_distance` (1,0 bei Standbild, 0 bei lauter verschiedenen Bildern).
    pub static_share: f64,
}

pub fn frame_stats(frames: &[FrameHash], cfg: &DupConfig) -> FrameStats {
    let mut u: Vec<&FrameHash> = usable(frames, cfg);
    u.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
    let same = u
        .windows(2)
        .filter(|w| w[0].hash.distance(&w[1].hash) <= cfg.static_pair_distance)
        .count();
    FrameStats {
        total: frames.len(),
        usable: u.len(),
        static_share: if u.len() < 2 {
            0.0
        } else {
            same as f64 / (u.len() - 1) as f64
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Dateien und Spuren
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoCodec {
    Hevc,
    H264,
    Mpeg2,
    #[default]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Container {
    Mp4,
    Mkv,
    Ts,
    Ps,
    Mxf,
    #[default]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioTrack {
    pub codec: String,
    pub channels: u32,
    pub rate: u32,
    pub kbps: Option<u32>,
    /// Sprache wie im Container (wird normalisiert, `und`/leer = unbekannt).
    pub lang: String,
    pub commentary: bool,
    pub visual_impaired: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubTrack {
    pub format: String,
    pub lang: String,
    pub forced: bool,
    pub sdh: bool,
}

/// Spurliste einer Datei. `checked == false`: nicht (vollständig) gelesen; dann ist die Datei
/// nie entbehrlich.
#[derive(Debug, Clone, Default)]
pub struct Tracks {
    pub checked: bool,
    pub audio: Vec<AudioTrack>,
    pub subtitles: Vec<SubTrack>,
}

/// Eine Datei samt Metadaten (alles aus Container und Hash-Lauf; kein Dateizugriff hier).
#[derive(Debug, Clone)]
pub struct FileInfo {
    pub path: String,
    pub size: u64,
    /// Inhaltsprüfsumme; gleiche Größe und Prüfsumme = bitgleich (Spuren dann gleich).
    pub checksum: Option<u128>,
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    /// 0 = unbekannt.
    pub bit_depth: u8,
    pub video_kbps: Option<f64>,
    pub codec: VideoCodec,
    pub container: Container,
    pub stats: FrameStats,
    /// `Some(grund)`: die Kette hat die Datei abgelehnt (`unsupported:<grund>`).
    pub unsupported: Option<String>,
    pub tracks: Tracks,
}

/// Ein Kandidatenpaar mit Urteil; `query` ist die kürzere Datei. Indizes in der Dateiliste.
#[derive(Debug, Clone)]
pub struct PairEdge {
    pub query: usize,
    pub target: usize,
    pub edge: Edge,
}

/// Sprache auf drei Kleinbuchstaben (ISO 639-2/T), `None` = unbekannt (`und`, leer, `mis`, `zxx`).
pub fn normalize_lang(raw: &str) -> Option<String> {
    let l = raw.trim().to_ascii_lowercase();
    let l = l.split(['-', '_']).next().unwrap_or("");
    const MAP: &[(&str, &str)] = &[
        ("de", "deu"),
        ("ger", "deu"),
        ("en", "eng"),
        ("fr", "fra"),
        ("fre", "fra"),
        ("es", "spa"),
        ("it", "ita"),
        ("ja", "jpn"),
        ("nl", "nld"),
        ("dut", "nld"),
        ("pt", "por"),
        ("ru", "rus"),
        ("zh", "zho"),
        ("chi", "zho"),
        ("cs", "ces"),
        ("cze", "ces"),
        ("pl", "pol"),
        ("tr", "tur"),
        ("sv", "swe"),
        ("da", "dan"),
        ("fi", "fin"),
        ("el", "ell"),
        ("gre", "ell"),
        ("hu", "hun"),
        ("ko", "kor"),
        ("ar", "ara"),
    ];
    match l {
        "" | "und" | "mis" | "zxx" | "mul" | "un" => None,
        _ => Some(
            MAP.iter()
                .find(|(a, _)| *a == l)
                .map_or_else(|| l.to_owned(), |(_, b)| (*b).to_owned()),
        ),
    }
}

/// Spurschlüssel: Art, Sprache (None = unbekannt) und Kennzeichen.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    audio: bool,
    lang: Option<String>,
    flags: u8,
}

impl Key {
    fn label(&self) -> String {
        let lang = self.lang.as_deref().unwrap_or("und");
        let mut s = lang.to_owned();
        if self.audio {
            if self.flags & 1 != 0 {
                s.push_str(":commentary");
            }
            if self.flags & 2 != 0 {
                s.push_str(":visual_impaired");
            }
        } else {
            if self.flags & 1 != 0 {
                s.push_str(":forced");
            }
            if self.flags & 2 != 0 {
                s.push_str(":sdh");
            }
        }
        s
    }
}

/// Codecklasse für die Tonqualität (Faustreihenfolge des Plans 2.2, nicht gemessen).
fn audio_class(codec: &str) -> u8 {
    let c = codec.to_ascii_lowercase();
    match c.as_str() {
        "flac" | "truehd" | "mlp" | "alac" | "dts_hd_ma" | "dtshd_ma" => 5,
        c if c.starts_with("pcm") => 5,
        "eac3" | "ec3" | "dts_hd" | "dtshd" => 4,
        "ac3" | "dts" => 3,
        "aac" | "opus" | "vorbis" => 2,
        "mp3" | "mp2" | "mp1" => 1,
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Quality {
    class: u8,
    channels: u32,
    kbps: Option<u32>,
}

impl Quality {
    fn of(t: &AudioTrack) -> Self {
        Self {
            class: audio_class(&t.codec),
            channels: t.channels,
            kbps: t.kbps,
        }
    }

    /// Gesamte Ordnung (für „beste Spur je Schlüssel“): Klasse, Kanäle, Bitrate.
    fn order(&self, o: &Self) -> Ordering {
        self.class
            .cmp(&o.class)
            .then(self.channels.cmp(&o.channels))
            .then(self.kbps.cmp(&o.kbps))
    }

    /// `self` ist nicht schlechter als `o`; unbekannte Bitraten entscheiden nie, Bitraten
    /// bis 10 % darunter zählen als gleich.
    fn not_worse(&self, o: &Self) -> bool {
        match self
            .class
            .cmp(&o.class)
            .then(self.channels.cmp(&o.channels))
        {
            Ordering::Greater => true,
            Ordering::Less => false,
            Ordering::Equal => match (self.kbps, o.kbps) {
                (Some(a), Some(b)) => f64::from(a) >= 0.9 * f64::from(b),
                _ => true,
            },
        }
    }
}

/// Spuren einer Datei nach Schlüsseln; Ton mit bester Qualität je Schlüssel.
struct KeyedTracks {
    checked: bool,
    audio: BTreeMap<Key, Quality>,
    subs: BTreeSet<Key>,
    /// Zahl der Spuren ohne Sprache (nie als Entsprechung gezählt).
    unknown_audio: usize,
    unknown_subs: usize,
}

fn keyed(t: &Tracks) -> KeyedTracks {
    let mut k = KeyedTracks {
        checked: t.checked,
        audio: BTreeMap::new(),
        subs: BTreeSet::new(),
        unknown_audio: 0,
        unknown_subs: 0,
    };
    for a in &t.audio {
        let lang = normalize_lang(&a.lang);
        if lang.is_none() {
            k.unknown_audio += 1;
            continue;
        }
        let key = Key {
            audio: true,
            lang,
            flags: u8::from(a.commentary) | u8::from(a.visual_impaired) << 1,
        };
        let q = Quality::of(a);
        let e = k.audio.entry(key).or_insert(q);
        if q.order(e) == Ordering::Greater {
            *e = q;
        }
    }
    for s in &t.subtitles {
        let lang = normalize_lang(&s.lang);
        if lang.is_none() {
            k.unknown_subs += 1;
            continue;
        }
        k.subs.insert(Key {
            audio: false,
            lang,
            flags: u8::from(s.forced) | u8::from(s.sdh) << 1,
        });
    }
    k
}

/// Hat `x` für jede Spur von `y` eine Entsprechung (Schlüssel, nicht schlechtere Tonqualität)?
/// Spuren ohne Sprache sind nie zuordenbar; nicht gelesene Listen decken nichts ab.
fn tracks_cover(x: &KeyedTracks, y: &KeyedTracks) -> bool {
    if !x.checked || !y.checked || y.unknown_audio > 0 || y.unknown_subs > 0 {
        return false;
    }
    y.audio
        .iter()
        .all(|(k, q)| x.audio.get(k).is_some_and(|xq| xq.not_worse(q)))
        && y.subs.iter().all(|k| x.subs.contains(k))
}

// ---------------------------------------------------------------------------------------------
// Rang
// ---------------------------------------------------------------------------------------------

/// Stufen des Rangs (Plan 2.2), in Reihenfolge.
const STAGES: [&str; 9] = [
    "completeness",
    "resolution",
    "bit_depth",
    "video_bitrate",
    "container",
    "audio_languages",
    "subtitle_languages",
    "audio_quality",
    "path",
];

fn codec_weight(c: VideoCodec) -> f64 {
    match c {
        VideoCodec::Hevc => 1.5,
        VideoCodec::H264 | VideoCodec::Other => 1.0,
        VideoCodec::Mpeg2 => 0.5,
    }
}

fn container_rank(c: Container) -> u8 {
    match c {
        Container::Mp4 | Container::Mkv => 1,
        _ => 0,
    }
}

/// Eimer der Größe 1,03 bzw. 1,05 (Logarithmus), damit kleine Abweichungen nie entscheiden und die
/// Ordnung trotzdem total und reihenfolgeunabhängig bleibt.
fn bucket(x: f64, base: f64) -> i64 {
    if x.is_finite() && x > 0.0 {
        (x.ln() / base.ln()).floor() as i64
    } else {
        i64::MIN
    }
}

struct Ranked<'a> {
    file: &'a FileInfo,
    tracks: KeyedTracks,
    /// Dauer im Tempo der Wurzel der Komponente.
    norm_duration: f64,
}

impl Ranked<'_> {
    fn pixels(&self) -> u64 {
        u64::from(self.file.width) * u64::from(self.file.height)
    }

    fn weighted_kbps(&self) -> f64 {
        self.file.video_kbps.unwrap_or(0.0) * codec_weight(self.file.codec)
    }

    /// Bild nicht schlechter als `o` (Stufen 1 bis 5).
    fn image_cmp(&self, o: &Self) -> (Ordering, usize) {
        let stages = [
            bucket(self.norm_duration, 1.03).cmp(&bucket(o.norm_duration, 1.03)),
            self.pixels().cmp(&o.pixels()),
            self.file.bit_depth.cmp(&o.file.bit_depth),
            bucket(self.weighted_kbps(), 1.05).cmp(&bucket(o.weighted_kbps(), 1.05)),
            container_rank(self.file.container).cmp(&container_rank(o.file.container)),
        ];
        first_diff(&stages)
    }

    /// Gesamter Rang, Ordnung total (Pfad am Ende; kürzerer Pfad ist besser).
    fn cmp(&self, o: &Self) -> (Ordering, usize) {
        let (c, s) = self.image_cmp(o);
        if c != Ordering::Equal {
            return (c, s);
        }
        let q = |r: &Self| {
            r.tracks.audio.values().fold((0u32, 0u32, 0u32), |a, q| {
                (
                    a.0 + u32::from(q.class),
                    a.1 + q.channels,
                    a.2 + q.kbps.unwrap_or(0),
                )
            })
        };
        let stages = [
            (self.tracks.audio.len() + self.tracks.unknown_audio)
                .cmp(&(o.tracks.audio.len() + o.tracks.unknown_audio)),
            (self.tracks.subs.len() + self.tracks.unknown_subs)
                .cmp(&(o.tracks.subs.len() + o.tracks.unknown_subs)),
            q(self).cmp(&q(o)),
            o.file
                .path
                .len()
                .cmp(&self.file.path.len())
                .then_with(|| o.file.path.cmp(&self.file.path)),
        ];
        let (c, s) = first_diff(&stages);
        (c, s + 5)
    }
}

fn first_diff(stages: &[Ordering]) -> (Ordering, usize) {
    stages
        .iter()
        .enumerate()
        .find(|(_, o)| **o != Ordering::Equal)
        .map_or((Ordering::Equal, stages.len()), |(i, o)| (*o, i))
}

/// X dominiert Y: Bild nicht schlechter und Spuren von Y in X enthalten (bitgleiche Dateien: immer).
fn dominates(x: &Ranked, y: &Ranked) -> bool {
    let identical = x.file.checksum.is_some()
        && x.file.checksum == y.file.checksum
        && x.file.size == y.file.size;
    identical || (x.image_cmp(y).0 != Ordering::Less && tracks_cover(&x.tracks, &y.tracks))
}

// ---------------------------------------------------------------------------------------------
// Bericht
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Die behaltene Fassung dominiert alle anderen.
    Ok,
    /// Andere Fassungen haben Spuren (oder Tonqualität), die der behaltenen fehlen.
    Conflict,
    /// Spuren einer Datei nicht gelesen; diese Datei ist nie entbehrlich.
    TracksUnchecked,
}

#[derive(Debug, Clone, Serialize)]
pub struct EdgeSummary {
    pub kind: EdgeKind,
    pub coverage_query: f64,
    pub coverage_target: f64,
    pub speed: f64,
    pub offset: f64,
    pub segments: usize,
    pub median_distance: Option<f64>,
}

impl From<&Edge> for EdgeSummary {
    fn from(e: &Edge) -> Self {
        Self {
            kind: e.kind,
            coverage_query: e.coverage_query,
            coverage_target: e.coverage_target,
            speed: e.speed,
            offset: e.offset,
            segments: e.segments,
            median_distance: e.median_distance,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Member {
    pub path: String,
    pub size: u64,
    pub role: &'static str,
    pub dispensable: bool,
    /// Kante zur behaltenen Fassung (bei dieser selbst leer).
    pub edge: Option<EdgeSummary>,
    pub tracks_checked: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UnionTracks {
    pub audio: Vec<String>,
    pub subtitle: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NeedsDecision {
    pub path: String,
    /// Spuren, die in keiner anderen Fassung der Gruppe vorkommen.
    pub only_here: UnionTracks,
    /// Spuren dieser Fassung, die der behaltenen fehlen (auch wenn eine dritte sie hat).
    pub missing_in_keep: UnionTracks,
    /// Gründe: `tracks_unchecked`, `unmatched_unknown_language`, `tracks_missing_in_keep`,
    /// `audio_quality_lower_in_keep`.
    pub reasons: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Group {
    pub id: usize,
    pub suggested_keep: String,
    /// Stufe des Rangs, die die behaltene Fassung von der zweitbesten trennt.
    pub decided_by: &'static str,
    pub status: Status,
    pub members: Vec<Member>,
    pub union_tracks: UnionTracks,
    pub needs_decision: Vec<NeedsDecision>,
    /// Pfade ohne direkte Vollduplikat-Kante zur behaltenen Fassung (Sternprüfung): nicht in der
    /// Gruppe, nie entbehrlich.
    pub transitive_only: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Relation {
    pub kind: EdgeKind,
    /// Kürzere Datei (Teilkopie, Schnittfassung, verändert, Überlappung: die Anfrage).
    pub query: String,
    pub target: String,
    pub coverage_query: f64,
    pub range_target: Option<(f64, f64)>,
    pub median_distance: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Unchecked {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub format: &'static str,
    pub groups: Vec<Group>,
    pub relations: Vec<Relation>,
    pub unchecked: Vec<Unchecked>,
    pub warnings: Vec<String>,
}

fn union_of(keys: &BTreeSet<Key>) -> UnionTracks {
    let mut u = UnionTracks::default();
    for k in keys {
        if k.audio {
            u.audio.push(k.label());
        } else {
            u.subtitle.push(k.label());
        }
    }
    u
}

fn all_keys(t: &KeyedTracks) -> BTreeSet<Key> {
    t.audio
        .keys()
        .cloned()
        .chain(t.subs.iter().cloned())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Analyse
// ---------------------------------------------------------------------------------------------

struct Built<'a> {
    /// Dateien in kanonischer Reihenfolge (Pfad, dann ursprünglicher Index).
    order: Vec<usize>,
    files: &'a [FileInfo],
    /// Kanten nach kanonischen Indizes (kleinerer zuerst), je Paar die beste.
    edges: BTreeMap<(usize, usize), &'a PairEdge>,
    unchecked: Vec<Unchecked>,
    /// Komponenten (>= 2) aus kanonischen Indizes, sortiert.
    comps: Vec<Vec<usize>>,
}

fn edge_rank(e: &Edge) -> (u8, f64) {
    let k = match e.kind {
        EdgeKind::Full => 5,
        EdgeKind::Altered => 4,
        EdgeKind::Contained => 3,
        EdgeKind::Cut => 2,
        EdgeKind::Overlap => 1,
        EdgeKind::Reject => 0,
    };
    (k, e.coverage_query + e.coverage_target)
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

fn build<'a>(files: &'a [FileInfo], pairs: &'a [PairEdge], cfg: &DupConfig) -> Built<'a> {
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by(|&a, &b| files[a].path.cmp(&files[b].path).then(a.cmp(&b)));
    let mut canon = vec![0usize; files.len()];
    for (c, &o) in order.iter().enumerate() {
        canon[o] = c;
    }
    let mut eligible = vec![true; files.len()];
    let mut unchecked = Vec::new();
    for (c, &o) in order.iter().enumerate() {
        let f = &files[o];
        let reason = if let Some(r) = &f.unsupported {
            Some(format!("unsupported:{r}"))
        } else if f.stats.usable == 0 {
            Some("no_usable_frames".to_owned())
        } else if f.stats.usable < cfg.min_frames {
            Some("too_few_frames".to_owned())
        } else if f.stats.static_share >= cfg.static_share {
            Some("static_image".to_owned())
        } else {
            None
        };
        if let Some(reason) = reason {
            eligible[c] = false;
            unchecked.push(Unchecked {
                path: f.path.clone(),
                reason,
            });
        }
    }
    let mut edges: BTreeMap<(usize, usize), &PairEdge> = BTreeMap::new();
    for p in pairs {
        let (a, b) = (canon[p.query], canon[p.target]);
        if a == b || !eligible[a] || !eligible[b] {
            continue;
        }
        let key = (a.min(b), a.max(b));
        let better = match edges.get(&key) {
            None => true,
            Some(old) => {
                let (ro, rn) = (edge_rank(&old.edge), edge_rank(&p.edge));
                rn.0.cmp(&ro.0)
                    .then(rn.1.total_cmp(&ro.1))
                    .then(canon[old.query].cmp(&canon[p.query]))
                    == Ordering::Greater
            }
        };
        if better {
            edges.insert(key, p);
        }
    }
    let mut parent: Vec<usize> = (0..files.len()).collect();
    for (&(a, b), p) in &edges {
        if p.edge.kind == EdgeKind::Full {
            let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
            if ra != rb {
                parent[ra.max(rb)] = ra.min(rb);
            }
        }
    }
    let mut by_root: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (c, &ok) in eligible.iter().enumerate() {
        if ok {
            let r = find(&mut parent, c);
            by_root.entry(r).or_default().push(c);
        }
    }
    let comps = by_root.into_values().filter(|m| m.len() >= 2).collect();
    unchecked.sort_by(|a, b| a.path.cmp(&b.path));
    Built {
        order,
        files,
        edges,
        unchecked,
        comps,
    }
}

impl<'a> Built<'a> {
    fn file(&self, c: usize) -> &'a FileInfo {
        &self.files[self.order[c]]
    }

    fn edge(&self, a: usize, b: usize) -> Option<&'a PairEdge> {
        self.edges.get(&(a.min(b), a.max(b))).copied()
    }

    fn full(&self, a: usize, b: usize) -> bool {
        self.edge(a, b)
            .is_some_and(|e| e.edge.kind == EdgeKind::Full)
    }

    /// Dauer jedes Mitglieds im Tempo des ersten (Pfadreihenfolge) über Vollduplikat-Kanten
    /// (Breitensuche; Tempo einer Kante: Zielsekunden je Anfragesekunde).
    fn norm_durations(&self, members: &[usize]) -> BTreeMap<usize, f64> {
        let mut scale: BTreeMap<usize, f64> = BTreeMap::new();
        scale.insert(members[0], 1.0);
        let mut queue = std::collections::VecDeque::from([members[0]]);
        while let Some(c) = queue.pop_front() {
            let kc = scale[&c];
            for &m in members {
                if scale.contains_key(&m) {
                    continue;
                }
                let Some(pe) = self.edge(c, m) else { continue };
                if pe.edge.kind != EdgeKind::Full {
                    continue;
                }
                let s = pe.edge.speed;
                // Kante Anfrage -> Ziel: dur_q * s entspricht dur_t.
                let k = if self.order[c] == pe.query {
                    // c ist die Anfrage, m das Ziel: k_m = k_c / s
                    kc / s
                } else {
                    // c ist das Ziel, m die Anfrage: k_m = k_c * s
                    kc * s
                };
                scale.insert(m, k);
                queue.push_back(m);
            }
        }
        members
            .iter()
            .map(|&m| {
                (
                    m,
                    self.file(m).duration * scale.get(&m).copied().unwrap_or(1.0),
                )
            })
            .collect()
    }

    fn ranked(&self, members: &[usize]) -> Vec<(usize, Ranked<'a>)> {
        let norm = self.norm_durations(members);
        members
            .iter()
            .map(|&m| {
                let f = self.file(m);
                (
                    m,
                    Ranked {
                        file: f,
                        tracks: keyed(&f.tracks),
                        norm_duration: norm[&m],
                    },
                )
            })
            .collect()
    }
}

fn best_of<'r, 'a>(r: &'r [(usize, Ranked<'a>)]) -> usize {
    let mut best = 0;
    for i in 1..r.len() {
        if r[i].1.cmp(&r[best].1).0 == Ordering::Greater {
            best = i;
        }
    }
    best
}

/// Paare `(Index a, Index b)` in `files`, die die Sternprüfung braucht, aber für die keine Kante
/// vorliegt (kein Kandidat oder noch nicht ausgerichtet). Das Alignment dafür rechnet der Aufrufer
/// (kürzere Datei als Anfrage) und ruft danach [`analyze`] mit den zusätzlichen Kanten erneut auf.
pub fn pairs_to_confirm(
    files: &[FileInfo],
    pairs: &[PairEdge],
    cfg: &DupConfig,
) -> Vec<(usize, usize)> {
    let b = build(files, pairs, cfg);
    let mut out = Vec::new();
    for comp in &b.comps {
        let ranked = b.ranked(comp);
        let keep = ranked[best_of(&ranked)].0;
        for &m in comp {
            if m != keep && b.edge(keep, m).is_none() {
                out.push((b.order[keep], b.order[m]));
            }
        }
    }
    out.sort();
    out
}

/// Gruppen, Beziehungen und Vorschläge.
///
/// `pairs` enthält die Kanten der Kandidatenpaare (`classify_pair`), je Paar höchstens einmal je
/// Richtung. Mitglieder einer Komponente (Vollduplikat-Kanten, Union-Find) ohne direkte
/// Vollduplikat-Kante zur behaltenen Fassung (Sternprüfung) werden nicht als entbehrlich
/// geführt, sondern unter `transitive_only` ausgewiesen.
pub fn analyze(files: &[FileInfo], pairs: &[PairEdge], cfg: &DupConfig) -> Report {
    let b = build(files, pairs, cfg);
    let mut groups: Vec<Group> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for comp in &b.comps {
        let ranked = b.ranked(comp);
        let ki = best_of(&ranked);
        let keep = ranked[ki].0;
        // Sternprüfung
        let mut star: Vec<usize> = vec![ki];
        let mut dropped: Vec<String> = Vec::new();
        for (i, (m, _)) in ranked.iter().enumerate() {
            if i == ki {
                continue;
            }
            if b.full(keep, *m) {
                star.push(i);
            } else {
                dropped.push(b.file(*m).path.clone());
            }
        }
        if star.len() < 2 {
            warnings.push(format!(
                "{}: nur transitiv verbunden mit {}, keine direkte Kante zur behaltenen Fassung",
                dropped.join(", "),
                b.file(keep).path
            ));
            continue;
        }
        star.sort_unstable();
        let rs: Vec<&Ranked> = star.iter().map(|&i| &ranked[i].1).collect();
        let k = star.iter().position(|&i| i == ki).unwrap_or(0);
        // zweitbester: Stufe der Entscheidung
        let decided = rs
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != k)
            .map(|(_, r)| rs[k].cmp(r))
            .min_by_key(|(_, s)| std::cmp::Reverse(*s))
            .map_or("path", |(_, s)| STAGES[s.min(STAGES.len() - 1)]);
        let all: Vec<BTreeSet<Key>> = rs.iter().map(|r| all_keys(&r.tracks)).collect();
        let mut union: BTreeSet<Key> = BTreeSet::new();
        for s in &all {
            union.extend(s.iter().cloned());
        }
        let mut union_tracks = union_of(&union);
        let unknown_a: usize = rs.iter().map(|r| r.tracks.unknown_audio).sum();
        let unknown_s: usize = rs.iter().map(|r| r.tracks.unknown_subs).sum();
        if unknown_a > 0 {
            union_tracks
                .audio
                .push(format!("und (x{unknown_a}, nicht zuordenbar)"));
        }
        if unknown_s > 0 {
            union_tracks
                .subtitle
                .push(format!("und (x{unknown_s}, nicht zuordenbar)"));
        }
        let mut members = Vec::new();
        let mut needs = Vec::new();
        let mut any_unchecked = false;
        for (j, r) in rs.iter().enumerate() {
            let m = star[j];
            let path = b.file(ranked[m].0).path.clone();
            let is_keep = j == k;
            let edge = if is_keep {
                None
            } else {
                b.edge(keep, ranked[m].0)
                    .map(|p| EdgeSummary::from(&p.edge))
            };
            any_unchecked |= !r.tracks.checked;
            let dispensable = !is_keep && dominates(rs[k], r);
            if !is_keep && !dispensable {
                let mut reasons = Vec::new();
                if !r.tracks.checked || !rs[k].tracks.checked {
                    reasons.push("tracks_unchecked");
                } else {
                    if r.tracks.unknown_audio + r.tracks.unknown_subs > 0 {
                        reasons.push("unmatched_unknown_language");
                    }
                    let missing_keys = missing_keys(&rs[k].tracks, &r.tracks);
                    if missing_keys.0 {
                        reasons.push("tracks_missing_in_keep");
                    }
                    if missing_keys.1 {
                        reasons.push("audio_quality_lower_in_keep");
                    }
                }
                let others: BTreeSet<Key> = all
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != j)
                    .flat_map(|(_, s)| s.iter().cloned())
                    .collect();
                let only: BTreeSet<Key> = all[j].difference(&others).cloned().collect();
                let missing: BTreeSet<Key> = all[j].difference(&all[k]).cloned().collect();
                needs.push(NeedsDecision {
                    path: path.clone(),
                    only_here: union_of(&only),
                    missing_in_keep: union_of(&missing),
                    reasons,
                });
            }
            members.push(Member {
                path,
                size: r.file.size,
                role: if is_keep {
                    "keep"
                } else if dispensable {
                    "dispensable"
                } else {
                    "needs_decision"
                },
                dispensable,
                edge,
                tracks_checked: r.tracks.checked,
            });
        }
        let status = if needs
            .iter()
            .any(|n| !n.reasons.contains(&"tracks_unchecked"))
        {
            Status::Conflict
        } else if any_unchecked {
            Status::TracksUnchecked
        } else {
            Status::Ok
        };
        let mut gw = Vec::new();
        if rs.len() > cfg.large_group {
            gw.push(format!(
                "Gruppe mit {} Mitgliedern (mehr als {}): Verdacht auf Standbild-, Vorspann- oder Serienmaterial",
                rs.len(),
                cfg.large_group
            ));
        }
        if members.iter().any(|m| {
            m.edge
                .as_ref()
                .is_some_and(|e| (e.speed - 1.0).abs() > 0.002)
        }) {
            gw.push("Tempo ungleich 1: inhaltsgleich, aber nicht für jeden Zweck austauschbar (Ton evtl. mit anderem Tempo)".to_owned());
        }
        if unknown_a + unknown_s > 0 {
            gw.push(
                "Spuren ohne Sprache sind nie zuordenbar; solche Fassungen sind nie entbehrlich"
                    .to_owned(),
            );
        }
        if !dropped.is_empty() {
            gw.push(format!(
                "{} Datei(en) nur transitiv verbunden, bitte prüfen",
                dropped.len()
            ));
        }
        groups.push(Group {
            id: 0,
            suggested_keep: b.file(keep).path.clone(),
            decided_by: decided,
            status,
            members,
            union_tracks,
            needs_decision: needs,
            transitive_only: dropped,
            warnings: gw,
        });
    }
    groups.sort_by(|a, b| a.suggested_keep.cmp(&b.suggested_keep));
    for (i, g) in groups.iter_mut().enumerate() {
        g.id = i + 1;
        g.needs_decision.sort_by(|a, b| a.path.cmp(&b.path));
        g.members.sort_by(|a, b| {
            (a.role != "keep")
                .cmp(&(b.role != "keep"))
                .then(a.path.cmp(&b.path))
        });
    }
    // Beziehungen (alles außer Vollduplikat und Reject)
    let mut relations: Vec<Relation> = Vec::new();
    for p in b.edges.values() {
        if matches!(p.edge.kind, EdgeKind::Full | EdgeKind::Reject) {
            continue;
        }
        relations.push(Relation {
            kind: p.edge.kind,
            query: files[p.query].path.clone(),
            target: files[p.target].path.clone(),
            coverage_query: p.edge.coverage_query,
            range_target: p.edge.range_target,
            median_distance: p.edge.median_distance,
        });
    }
    let kind_rank = |k: EdgeKind| match k {
        EdgeKind::Contained => 0,
        EdgeKind::Cut => 1,
        EdgeKind::Altered => 2,
        EdgeKind::Overlap => 3,
        _ => 4,
    };
    relations.sort_by(|x, y| {
        kind_rank(x.kind)
            .cmp(&kind_rank(y.kind))
            .then(x.query.cmp(&y.query))
            .then(x.target.cmp(&y.target))
    });
    for u in &b.unchecked {
        if u.reason == "static_image" {
            warnings.push(format!(
                "{}: Standbild/Diashow (viele gleiche Frames), wird nie gruppiert",
                u.path
            ));
        }
    }
    warnings.sort();
    Report {
        format: "oxiframe-dup/1",
        groups,
        relations,
        unchecked: b.unchecked,
        warnings,
    }
}

/// (Spur fehlt in `keep`, Tonqualität in `keep` niedriger) für die Spuren von `x`.
fn missing_keys(keep: &KeyedTracks, x: &KeyedTracks) -> (bool, bool) {
    let mut missing = x.subs.iter().any(|k| !keep.subs.contains(k));
    let mut lower = false;
    for (k, q) in &x.audio {
        match keep.audio.get(k) {
            None => missing = true,
            Some(kq) if !kq.not_worse(q) => lower = true,
            _ => {}
        }
    }
    (missing, lower)
}

#[cfg(test)]
#[path = "dup_tests.rs"]
mod dup_tests;
