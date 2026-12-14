//! JSON-Schnittstelle des Kerns (für das WASM-Tool `oxiframe-wasm`, nativ genauso nutzbar).
//!
//! Eine Anfrage ist ein JSON-Objekt mit `op` und flachen Parametern, die Antwort ein JSON-Text
//! (Aufbau und Beispiele: `docs/wasm-kern.md`). [`run`] liefert den Antworttext oder eine
//! Fehlermeldung und stürzt bei keiner Eingabe ab. Operationen:
//!
//! - `compare`: zwei Hash-Listen, Anteile wie [`crate::matching::compare`], optional Alignment.
//! - `align`: Abschnitte mit Zeitversatz aus zwei Hash-Listen ([`crate::align::align`]) oder aus
//!   fertigen Paaren ([`crate::align::align_pairs`]).
//! - `index_query`: Hash-Listen mehrerer Videos im Speicher indexieren ([`crate::index`]) und
//!   eine Anfrage suchen, Anteile und optional Abschnitte je Video.
//! - `merge_similar`: gleiche aufeinanderfolgende Frames zusammenfassen.
//! - `compare_embeddings`: Vektoren vergleichen ([`crate::embed::compare_embeddings`]).
//! - `hash_frames`: RGB24-Frames (Base64) zu PDQ-Hash und Qualität ([`crate::pdq`]).
//! - `info`: Version und Operationen.
//!
//! Hash-Listen sind JSON-Arrays; jedes Element ist entweder ein Frame-Objekt wie in der Ausgabe
//! von `oxiframe hash` (`frame`, `seconds`, `quality`, `hash`, `run`) oder nur der Hash als
//! 64 Hex-Zeichen (dann: Frame `i`, Sekunden `i * seconds_per_hash`, Qualität 100).
//!
//! Bei großen Listen werden die Treffer über einen MIH-Index des Ziels im Speicher gesucht statt
//! alle Paare zu vergleichen (`method`: `auto`, `brute`, `index`); das Ergebnis ist dasselbe.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};

use crate::align::{self, AlignConfig, Segment};
use crate::base64;
use crate::embed::{self, FrameEmbedding, I8Embeddings};
use crate::hash::{FrameHash, PdqHash};
use crate::index::IndexBuilder;
use crate::matching::{self, MatchConfig, merge_similar};
use crate::pdq;
use crate::strip;

/// Ab so vielen Vergleichen (Anfrage-Frames mal Ziel-Frames) nutzt `method: auto` den Index.
/// Im WASM-Modul gemessen (`docs/wasm-kern.md`): Brute Force kostet etwa 50 Fuel je Vergleich,
/// der Index fest etwa 40 Mio. Fuel plus je Anfrage-Frame bis 8·10^4 (bei dichtem, ähnlichem
/// Material); gleich teuer bei etwa 2300 x 2300 Frames.
pub const INDEX_MIN_COMPARISONS: u64 = 1 << 22;

/// Antwort für `info`: Version und Operationen.
pub const OPS: [&str; 7] = [
    "compare",
    "align",
    "index_query",
    "merge_similar",
    "compare_embeddings",
    "hash_frames",
    "info",
];

/// Führt eine Anfrage aus: JSON-Text der Antwort oder Fehlermeldung.
///
/// Die Anfrage darf auch in der Hülle `{"args": {...}, "config": ...}` stecken, die ahornblatt bei
/// Paketen mit `config` schickt (`config` wird ignoriert).
pub fn run(input: &[u8]) -> Result<String, String> {
    // Schneller Weg für `hash_frames` mit langen Pixel-Strings (siehe `strip`); nur bei Erfolg der
    // Vorprüfung, sonst der gewöhnliche Weg (auch für jede Fehlermeldung).
    if let Some(result) = strip::strip(input).and_then(|stripped| run_stripped(&stripped)) {
        return result;
    }
    let request = parse(input)?;
    answer(dispatch(request, &[]))
}

fn parse(input: &[u8]) -> Result<Request<'_>, String> {
    let mut request: Request =
        serde_json::from_slice(input).map_err(|e| format!("ungültige Anfrage: {e}"))?;
    if let Some(args) = request.args.take() {
        if request.op.is_some() {
            return Err("ungültige Anfrage: `args` und `op` zusammen".into());
        }
        request = *args;
    }
    Ok(request)
}

fn answer(result: anyhow::Result<Answer>) -> Result<String, String> {
    let answer = result.map_err(|e| format!("{e:#}"))?;
    serde_json::to_string(&answer).map_err(|e| format!("Antwort nicht darstellbar: {e}"))
}

/// `hash_frames` auf der Anfrage ohne die langen Pixel-Strings; `None`, wenn irgendetwas nicht
/// eindeutig ist (dann läuft der gewöhnliche Weg auf der Originalanfrage).
fn run_stripped(stripped: &strip::Stripped) -> Option<Result<String, String>> {
    let request = parse(&stripped.doc).ok()?;
    if request.op.as_deref() != Some("hash_frames") {
        return None;
    }
    // Jedes Kennzeichen muss genau einmal im Text stehen und genau einmal als Pixelwert benutzt
    // werden (sonst stand der lange String an anderer Stelle oder ein Kennzeichen im Original).
    let mut counts = vec![0u32; stripped.spans.len()];
    strip::count_tokens(&stripped.doc, &mut counts);
    let mut used = vec![0u32; counts.len()];
    let texts = request
        .pixels
        .iter()
        .map(|p| p.as_ref())
        .chain(request.images.iter().flatten().map(|i| i.pixels.as_ref()));
    for text in texts {
        if let Some(k) = strip::token_index(text).filter(|&k| k < used.len()) {
            used[k] += 1;
        }
    }
    if counts.iter().chain(&used).any(|&n| n != 1) {
        return None;
    }
    match dispatch(request, &stripped.spans) {
        // Ein Pixeltext ließ sich nicht dekodieren: der gewöhnliche Weg entscheidet (und meldet).
        Err(e) if e.is::<NeedsPlain>() => None,
        result => Some(answer(result)),
    }
}

/// Fehler des schnellen Wegs: Ergebnis nicht verwenden, gewöhnlichen Weg gehen.
#[derive(Debug)]
struct NeedsPlain;

impl fmt::Display for NeedsPlain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Rückfall auf den gewöhnlichen Weg")
    }
}

impl std::error::Error for NeedsPlain {}

fn dispatch(r: Request, spans: &[&[u8]]) -> anyhow::Result<Answer> {
    let op = r.op.as_deref().unwrap_or("");
    let answer = match op {
        "compare" => Answer::Compare(compare(r)?),
        "align" => Answer::Align(AlignAnswer {
            segments: align_op(r)?,
        }),
        "index_query" => Answer::IndexQuery(index_query(r)?),
        "merge_similar" => Answer::Merge(merge_op(r)?),
        "compare_embeddings" => Answer::Embeddings(compare_embeddings(r)?),
        "hash_frames" => Answer::Hash(hash_frames(r, spans)?),
        "info" => Answer::Info(Info {
            name: "oxiframe-core",
            version: env!("CARGO_PKG_VERSION"),
            ops: OPS.to_vec(),
        }),
        "" => anyhow::bail!("`op` fehlt (eine von: {})", OPS.join(", ")),
        other => anyhow::bail!(
            "unbekannte Operation `{other}` (eine von: {})",
            OPS.join(", ")
        ),
    };
    Ok(answer)
}

// ---------------------------------------------------------------------------------------------
// Anfrage

/// Alle Parameter aller Operationen, flach (so beschreibt sie auch das Argument-Schema des Tools).
/// Unbekannte Felder sind ein Fehler, damit Tippfehler nicht still Standardwerte ergeben.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Request<'a> {
    op: Option<String>,
    #[serde(borrow)]
    query: Option<Input<'a>>,
    #[serde(borrow)]
    target: Option<Input<'a>>,
    frames: Option<Vec<FrameItem>>,
    videos: Option<Vec<VideoInput>>,
    pairs: Option<Vec<(f64, f64)>>,
    query_times: Option<Vec<f64>>,
    seconds_per_hash: Option<f64>,
    max_distance: Option<u32>,
    min_quality: Option<u8>,
    merge_distance: Option<u32>,
    align: Option<bool>,
    offset_tolerance: Option<f64>,
    max_gap: Option<f64>,
    min_matches: Option<usize>,
    min_share: Option<f64>,
    threshold: Option<f32>,
    method: Option<String>,
    // hash_frames
    width: Option<u32>,
    height: Option<u32>,
    #[serde(borrow)]
    pixels: Option<Cow<'a, str>>,
    #[serde(borrow)]
    images: Option<Vec<ImageInput<'a>>>,
    frame: Option<u64>,
    seconds: Option<f64>,
    first_frame: Option<u64>,
    #[serde(borrow)]
    args: Option<Box<Request<'a>>>,
    #[allow(dead_code)]
    config: Option<IgnoredAny>,
}

impl Request<'_> {
    fn matching(&self) -> MatchConfig {
        let d = MatchConfig::default();
        MatchConfig {
            max_distance: self.max_distance.unwrap_or(d.max_distance),
            min_quality: self.min_quality.unwrap_or(d.min_quality),
            merge_distance: self.merge_distance,
        }
    }

    fn align_config(&self) -> AlignConfig {
        let d = AlignConfig::default();
        AlignConfig {
            offset_tolerance: self.offset_tolerance.unwrap_or(d.offset_tolerance),
            max_gap: self.max_gap.unwrap_or(d.max_gap),
            min_matches: self.min_matches.unwrap_or(d.min_matches),
        }
    }

    fn step(&self) -> anyhow::Result<f64> {
        let step = self.seconds_per_hash.unwrap_or(1.0);
        anyhow::ensure!(
            step.is_finite() && step >= 0.0,
            "seconds_per_hash muss endlich und nicht negativ sein"
        );
        Ok(step)
    }

    /// Hash-Liste aus `query` oder `target`.
    fn frames(&self, input: &Option<Input>, name: &str) -> anyhow::Result<Vec<FrameHash>> {
        match input {
            Some(Input::Frames(items)) => Ok(to_frames(items, self.step()?)),
            Some(Input::Embeddings(_)) => {
                anyhow::bail!("`{name}` muss eine Hash-Liste (JSON-Array) sein")
            }
            None => anyhow::bail!("`{name}` fehlt"),
        }
    }

    /// Index statt Brute Force?
    fn use_index(&self, comparisons: u64) -> anyhow::Result<bool> {
        match self.method.as_deref().unwrap_or("auto") {
            "auto" => Ok(comparisons >= INDEX_MIN_COMPARISONS),
            "index" => Ok(true),
            "brute" => Ok(false),
            other => anyhow::bail!("unbekannte method `{other}` (auto, brute, index)"),
        }
    }
}

/// Ein Element einer Hash-Liste: nur der Hash oder ein ganzer Frame.
enum FrameItem {
    Hash(PdqHash),
    Frame(FrameHash),
}

impl<'de> Deserialize<'de> for FrameItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ItemVisitor;
        impl<'de> Visitor<'de> for ItemVisitor {
            type Value = FrameItem;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("Hash (64 Hex-Zeichen) oder Frame-Objekt")
            }

            fn visit_str<E: de::Error>(self, hex: &str) -> Result<FrameItem, E> {
                PdqHash::from_hex(hex)
                    .map(FrameItem::Hash)
                    .map_err(E::custom)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<FrameItem, A::Error> {
                FrameHash::deserialize(MapAccessDeserializer::new(map)).map(FrameItem::Frame)
            }
        }
        deserializer.deserialize_any(ItemVisitor)
    }
}

fn to_frames(items: &[FrameItem], step: f64) -> Vec<FrameHash> {
    items
        .iter()
        .enumerate()
        .map(|(i, item)| match item {
            FrameItem::Frame(f) => f.clone(),
            FrameItem::Hash(hash) => FrameHash {
                frame: i as u64,
                seconds: i as f64 * step,
                quality: 100,
                hash: *hash,
                run: 1,
            },
        })
        .collect()
}

/// `query`/`target`: Hash-Liste (Array) bei den Hash-Operationen, Vektoren (Objekt) bei
/// `compare_embeddings`. Ohne Zwischenspeicher als `serde_json::Value` gelesen (Speicher).
enum Input<'a> {
    Frames(Vec<FrameItem>),
    Embeddings(EmbeddingInput<'a>),
}

impl<'de: 'a, 'a> Deserialize<'de> for Input<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct InputVisitor<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for InputVisitor<'a> {
            type Value = Input<'a>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("Hash-Liste (Array) oder Embeddings (Objekt)")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Input<'a>, A::Error> {
                let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(1 << 16));
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Input::Frames(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Input<'a>, A::Error> {
                EmbeddingInput::deserialize(MapAccessDeserializer::new(map)).map(Input::Embeddings)
            }
        }
        deserializer.deserialize_any(InputVisitor(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VideoInput {
    name: String,
    frames: Vec<FrameItem>,
    seconds_per_hash: Option<f64>,
}

/// Vektoren für `compare_embeddings`: `vectors` (Zahlenlisten, f32) oder `data` (Base64 der
/// Werte, little-endian f32 bzw. int8 mit `scales`). Zeiten aus `seconds` oder `i * step`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmbeddingInput<'a> {
    vectors: Option<Vec<Vec<f32>>>,
    #[serde(borrow)]
    data: Option<Cow<'a, str>>,
    dtype: Option<String>,
    dim: Option<usize>,
    scales: Option<Vec<f32>>,
    seconds: Option<Vec<f64>>,
    step: Option<f64>,
}

/// Größte Vektorlänge (wie im Embedding-Index).
const MAX_DIM: usize = 1 << 16;

/// Gelesene Vektoren: f32 je Frame oder int8 am Stück.
enum Vectors {
    F32(Vec<FrameEmbedding>),
    I8 {
        dim: usize,
        seconds: Vec<f64>,
        bytes: Vec<u8>,
        scales: Vec<f32>,
    },
}

impl Vectors {
    fn len(&self) -> usize {
        match self {
            Vectors::F32(v) => v.len(),
            Vectors::I8 { seconds, .. } => seconds.len(),
        }
    }

    /// Als int8 (f32 wird je Vektor quantisiert wie im Embedding-Index).
    fn into_i8(self) -> Vectors {
        match self {
            Vectors::F32(frames) => {
                let dim = frames.first().map_or(0, |f| f.vector.len());
                let mut bytes = Vec::with_capacity(frames.len() * dim);
                let mut scales = Vec::with_capacity(frames.len());
                let mut seconds = Vec::with_capacity(frames.len());
                for f in frames {
                    let (q, s) = embed::quantize(&f.vector);
                    bytes.extend(q.iter().map(|&x| x as u8));
                    scales.push(s);
                    seconds.push(f.seconds);
                }
                Vectors::I8 {
                    dim,
                    seconds,
                    bytes,
                    scales,
                }
            }
            i8 => i8,
        }
    }
}

fn read_vectors(input: EmbeddingInput, name: &str) -> anyhow::Result<Vectors> {
    use anyhow::{bail, ensure};
    let dtype = input.dtype.as_deref().unwrap_or("f32");
    ensure!(
        dtype == "f32" || dtype == "i8",
        "{name}.dtype muss f32 oder i8 sein"
    );
    let times = |n: usize| -> anyhow::Result<Vec<f64>> {
        match (&input.seconds, input.step) {
            (Some(_), Some(_)) => bail!("{name}: nur eines von seconds und step"),
            (Some(s), None) => {
                ensure!(
                    s.len() == n,
                    "{name}.seconds hat {} statt {n} Werte",
                    s.len()
                );
                Ok(s.clone())
            }
            (None, step) => {
                let step = step.unwrap_or(1.0);
                ensure!(step.is_finite(), "{name}.step muss endlich sein");
                Ok((0..n).map(|i| i as f64 * step).collect())
            }
        }
    };
    let vectors = match (input.vectors, input.data) {
        (Some(_), Some(_)) => bail!("{name}: nur eines von vectors und data"),
        (None, None) => bail!("{name}: vectors oder data fehlt"),
        (Some(vectors), None) => {
            ensure!(
                dtype == "f32",
                "{name}: vectors sind f32, für i8 data nutzen"
            );
            ensure!(input.scales.is_none(), "{name}: scales nur mit dtype i8");
            let dim = vectors.first().map_or(0, Vec::len);
            ensure!(
                input.dim.is_none_or(|d| d == dim),
                "{name}.dim passt nicht zu den Vektoren"
            );
            ensure!(
                vectors.iter().all(|v| v.len() == dim),
                "{name}: Vektoren verschieden lang"
            );
            let seconds = times(vectors.len())?;
            Vectors::F32(
                vectors
                    .into_iter()
                    .zip(seconds)
                    .map(|(vector, seconds)| FrameEmbedding { seconds, vector })
                    .collect(),
            )
        }
        (None, Some(data)) => {
            let dim = input
                .dim
                .ok_or_else(|| anyhow::anyhow!("{name}.dim fehlt"))?;
            ensure!(
                dim > 0 && dim <= MAX_DIM,
                "{name}.dim muss 1..={MAX_DIM} sein"
            );
            if dtype == "f32" {
                ensure!(input.scales.is_none(), "{name}: scales nur mit dtype i8");
                let mut rows = Vec::new();
                base64::decode_chunks(&data, 4 * dim, |row| {
                    rows.push(
                        row.as_chunks::<4>()
                            .0
                            .iter()
                            .map(|b| f32::from_le_bytes(*b))
                            .collect::<Vec<f32>>(),
                    );
                })
                .map_err(|e| anyhow::anyhow!("{name}.data: {e}"))?;
                let seconds = times(rows.len())?;
                Vectors::F32(
                    rows.into_iter()
                        .zip(seconds)
                        .map(|(vector, seconds)| FrameEmbedding { seconds, vector })
                        .collect(),
                )
            } else {
                let bytes =
                    base64::decode(&data).map_err(|e| anyhow::anyhow!("{name}.data: {e}"))?;
                ensure!(
                    bytes.len() % dim == 0,
                    "{name}.data: Länge kein Vielfaches von dim"
                );
                let n = bytes.len() / dim;
                let scales = input
                    .scales
                    .ok_or_else(|| anyhow::anyhow!("{name}.scales fehlt (dtype i8)"))?;
                ensure!(
                    scales.len() == n,
                    "{name}.scales hat {} statt {n} Werte",
                    scales.len()
                );
                Vectors::I8 {
                    dim,
                    seconds: times(n)?,
                    bytes,
                    scales,
                }
            }
        }
    };
    Ok(vectors)
}

// ---------------------------------------------------------------------------------------------
// Antworten

#[derive(Serialize)]
#[serde(untagged)]
enum Answer {
    Compare(CompareAnswer),
    Align(AlignAnswer),
    IndexQuery(IndexAnswer),
    Merge(MergeAnswer),
    Embeddings(EmbeddingAnswer),
    Hash(MergeAnswer),
    Info(Info),
}

#[derive(Serialize)]
struct CompareAnswer {
    /// `null`, wenn eine Seite keine Frames mit ausreichender Qualität hat.
    query_in_target: Option<f64>,
    target_in_query: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    segments: Option<Vec<Segment>>,
}

#[derive(Serialize)]
struct AlignAnswer {
    segments: Vec<Segment>,
}

#[derive(Serialize)]
struct IndexAnswer {
    /// Zahl der indexierten Frames (nach Qualitätsfilter und Zusammenfassen).
    indexed_frames: usize,
    matches: Vec<VideoAnswer>,
}

#[derive(Serialize)]
struct VideoAnswer {
    video: String,
    query_in_target: f64,
    target_in_query: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    segments: Option<Vec<Segment>>,
}

#[derive(Serialize)]
struct MergeAnswer {
    frames: Vec<FrameHash>,
}

#[derive(Serialize)]
struct EmbeddingAnswer {
    query_in_target: Option<f64>,
    target_in_query: Option<f64>,
    /// `[Anfrage-Zeit, Ziel-Zeit]` je Anfrage-Frame mit Treffer (bester Zielframe).
    pairs: Vec<(f64, f64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    segments: Option<Vec<Segment>>,
}

#[derive(Serialize)]
struct Info {
    name: &'static str,
    version: &'static str,
    ops: Vec<&'static str>,
}

// ---------------------------------------------------------------------------------------------
// Operationen

/// Fasst zusammen, falls `merge_distance` gesetzt ist (wie die CLI beim Hashen).
fn merged(frames: Vec<FrameHash>, config: MatchConfig) -> Vec<FrameHash> {
    match config.merge_distance {
        Some(d) => merge_similar(&frames, d),
        None => frames,
    }
}

fn compare(r: Request) -> anyhow::Result<CompareAnswer> {
    let config = r.matching();
    let query = merged(r.frames(&r.query, "query")?, config);
    let target = merged(r.frames(&r.target, "target")?, config);
    let index = r.use_index(query.len() as u64 * target.len() as u64)?;
    let result = if index {
        matching::compare_indexed(&query, &target, config)
    } else {
        matching::compare(&query, &target, config)
    };
    let segments = if r.align.unwrap_or(false) {
        Some(align_frames(&r, &query, &target, index)?)
    } else {
        None
    };
    Ok(CompareAnswer {
        query_in_target: result.map(|m| m.query_in_target),
        target_in_query: result.map(|m| m.target_in_query),
        segments,
    })
}

fn align_frames(
    r: &Request,
    query: &[FrameHash],
    target: &[FrameHash],
    index: bool,
) -> anyhow::Result<Vec<Segment>> {
    if index {
        align::align_indexed(query, target, r.matching(), r.align_config())
    } else {
        align::align(query, target, r.matching(), r.align_config())
    }
}

fn align_op(r: Request) -> anyhow::Result<Vec<Segment>> {
    if let Some(pairs) = &r.pairs {
        anyhow::ensure!(
            r.query.is_none() && r.target.is_none(),
            "align: entweder pairs (mit query_times) oder query und target"
        );
        let times = r
            .query_times
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("align mit pairs braucht query_times"))?;
        anyhow::ensure!(
            pairs.iter().all(|(q, t)| q.is_finite() && t.is_finite())
                && times.iter().all(|t| t.is_finite()),
            "pairs und query_times müssen endliche Zahlen sein"
        );
        return align::align_pairs(pairs, times, r.align_config());
    }
    let config = r.matching();
    let query = merged(r.frames(&r.query, "query")?, config);
    let target = merged(r.frames(&r.target, "target")?, config);
    let index = r.use_index(query.len() as u64 * target.len() as u64)?;
    align_frames(&r, &query, &target, index)
}

fn index_query(r: Request) -> anyhow::Result<IndexAnswer> {
    let config = r.matching();
    let videos = r
        .videos
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("index_query braucht videos"))?;
    let query = r.frames(&r.query, "query")?;
    let mut builder = IndexBuilder::default();
    let mut indexed_frames = 0;
    for video in videos {
        let step = match video.seconds_per_hash {
            Some(s) => {
                anyhow::ensure!(s.is_finite() && s >= 0.0, "seconds_per_hash ungültig");
                s
            }
            None => r.step()?,
        };
        let frames = merged(to_frames(&video.frames, step), config);
        indexed_frames += builder.add_video(video.name.clone(), &frames, config.min_quality);
    }
    let index = builder.build()?;
    let min_share = r.min_share.unwrap_or(0.1);
    let matches = if r.align.unwrap_or(false) {
        index
            .query_video_aligned(&query, config, min_share, r.align_config())?
            .into_iter()
            .map(|m| VideoAnswer {
                video: m.video.video,
                query_in_target: m.video.query_in_target,
                target_in_query: m.video.target_in_query,
                segments: Some(m.segments),
            })
            .collect()
    } else {
        index
            .query_video(&query, config, min_share)
            .into_iter()
            .map(|m| VideoAnswer {
                video: m.video,
                query_in_target: m.query_in_target,
                target_in_query: m.target_in_query,
                segments: None,
            })
            .collect()
    };
    Ok(IndexAnswer {
        indexed_frames,
        matches,
    })
}

fn merge_op(r: Request) -> anyhow::Result<MergeAnswer> {
    let items = r
        .frames
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("merge_similar braucht frames"))?;
    let d = r
        .merge_distance
        .or(r.max_distance)
        .ok_or_else(|| anyhow::anyhow!("merge_similar braucht merge_distance"))?;
    Ok(MergeAnswer {
        frames: merge_similar(&to_frames(items, r.step()?), d),
    })
}

/// Größte Pixelzahl je Frame für `hash_frames` (1920 × 1080 passen). Je Pixel braucht PDQ im
/// Modul etwa 8 Byte Arbeitsspeicher (zwei Filterpuffer; die Pixel werden ohne RGB-Puffer gelesen).
pub const MAX_FRAME_PIXELS: u64 = 1 << 21;

/// Größte Zahl Frames je `hash_frames`-Aufruf.
pub const MAX_HASH_FRAMES: usize = 1000;

/// Größte Summe der Pixeldaten (RGB24-Bytes) je `hash_frames`-Aufruf; als Base64 4/3 so viel
/// Eingabe. Größere Mengen stückweise hashen (`first_frame`).
pub const MAX_HASH_BYTES: u64 = 16 << 20;

/// Ein Frame für `hash_frames`: Größe, Pixel als Base64 (RGB24, Zeile für Zeile) und optional
/// Frame-Nummer und Zeitstempel.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageInput<'a> {
    width: u32,
    height: u32,
    #[serde(borrow)]
    pixels: Cow<'a, str>,
    frame: Option<u64>,
    seconds: Option<f64>,
}

/// Hasht RGB24-Frames wie `oxiframe hash` (PDQ auf dem Frame in seiner Größe; skaliert wird vorher).
/// Frames einzeln (`width`, `height`, `pixels`, optional `frame`, `seconds`) oder als Liste
/// `images`. Fehlende `frame`/`seconds` ergeben `first_frame + i` und `(first_frame + i) *
/// seconds_per_hash`. Die Frames werden nacheinander gehasht, je Frame nur ein Pixelpuffer.
fn hash_frames(r: Request, spans: &[&[u8]]) -> anyhow::Result<MergeAnswer> {
    use anyhow::{bail, ensure};
    let single = r.width.is_some() || r.height.is_some() || r.pixels.is_some();
    let step = r.step()?;
    let first = r.first_frame.unwrap_or(0);
    let images = match (r.images, single) {
        (Some(_), true) => bail!("entweder width/height/pixels oder images, nicht beides"),
        (Some(images), false) => {
            ensure!(
                r.frame.is_none() && r.seconds.is_none(),
                "frame und seconds gehören in die Elemente von images"
            );
            images
        }
        (None, true) => {
            let (Some(width), Some(height), Some(pixels)) = (r.width, r.height, r.pixels) else {
                bail!("ein einzelner Frame braucht width, height und pixels");
            };
            vec![ImageInput {
                width,
                height,
                pixels,
                frame: r.frame,
                seconds: r.seconds,
            }]
        }
        (None, false) => bail!("hash_frames braucht images oder width, height, pixels"),
    };
    ensure!(
        images.len() <= MAX_HASH_FRAMES,
        "zu viele Frames ({} > {MAX_HASH_FRAMES}); stückweise aufrufen",
        images.len()
    );
    // Größen vorab prüfen, damit nichts Großes dekodiert wird, bevor der Aufruf scheitert.
    let mut total = 0u64;
    for (i, img) in images.iter().enumerate() {
        let pixels = u64::from(img.width) * u64::from(img.height);
        ensure!(
            img.width >= pdq::MIN_DIM && img.height >= pdq::MIN_DIM,
            "Frame {i}: Breite und Höhe müssen mindestens {} sein",
            pdq::MIN_DIM
        );
        ensure!(
            pixels <= MAX_FRAME_PIXELS,
            "Frame {i}: {}x{} hat mehr als {MAX_FRAME_PIXELS} Pixel",
            img.width,
            img.height
        );
        total += pixels * 3;
        ensure!(
            total <= MAX_HASH_BYTES,
            "Pixeldaten größer als {MAX_HASH_BYTES} Bytes je Aufruf; stückweise aufrufen"
        );
        if let Some(s) = img.seconds {
            ensure!(s.is_finite(), "Frame {i}: seconds muss endlich sein");
        }
    }
    let mut frames = Vec::with_capacity(images.len());
    for (i, img) in images.into_iter().enumerate() {
        let span = strip::token_index(&img.pixels).and_then(|k| spans.get(k));
        let text = span.map_or(img.pixels.as_bytes(), |s| s);
        let (hash, quality) = pdq::hash_base64(img.width, img.height, text).map_err(|e| {
            if span.is_some() {
                // Der Text kann Escapes enthalten haben: `NeedsPlain` statt einer Meldung.
                anyhow::Error::new(NeedsPlain)
            } else {
                anyhow::anyhow!("Frame {i}: {e}")
            }
        })?;
        let number = first.saturating_add(i as u64);
        frames.push(FrameHash {
            frame: img.frame.unwrap_or(number),
            seconds: img.seconds.unwrap_or(number as f64 * step),
            quality,
            hash,
            run: 1,
        });
    }
    Ok(MergeAnswer { frames })
}

fn compare_embeddings(mut r: Request) -> anyhow::Result<EmbeddingAnswer> {
    let take = |input: Option<Input>, name: &str| -> anyhow::Result<Vectors> {
        match input {
            Some(Input::Embeddings(e)) => read_vectors(e, name),
            Some(Input::Frames(_)) => {
                anyhow::bail!("`{name}` muss ein Objekt mit vectors oder data sein")
            }
            None => anyhow::bail!("`{name}` fehlt"),
        }
    };
    let query = take(r.query.take(), "query")?;
    let target = take(r.target.take(), "target")?;
    let threshold = r.threshold.unwrap_or(0.90);
    let (query, target) = match (query, target) {
        (Vectors::F32(q), Vectors::F32(t)) => (Vectors::F32(q), Vectors::F32(t)),
        (q, t) => (q.into_i8(), t.into_i8()),
    };
    let dims = |v: &Vectors| match v {
        Vectors::F32(f) => f.first().map(|f| f.vector.len()),
        Vectors::I8 { dim, .. } => Some(*dim),
    };
    if query.len() > 0 && target.len() > 0 {
        anyhow::ensure!(
            dims(&query) == dims(&target),
            "query und target haben verschiedene dim"
        );
    }
    let (result, times) = match (&query, &target) {
        (Vectors::F32(q), Vectors::F32(t)) => (
            embed::compare_embeddings(q, t, threshold),
            q.iter().map(|f| f.seconds).collect::<Vec<_>>(),
        ),
        (
            Vectors::I8 {
                dim,
                seconds,
                bytes,
                scales,
            },
            Vectors::I8 {
                dim: tdim,
                seconds: tsec,
                bytes: tbytes,
                scales: tscales,
            },
        ) => (
            embed::compare_embeddings_i8(
                &I8Embeddings {
                    dim: *dim,
                    seconds,
                    vectors: bytes,
                    scales,
                },
                &I8Embeddings {
                    dim: *tdim,
                    seconds: tsec,
                    vectors: tbytes,
                    scales: tscales,
                },
                threshold,
            ),
            seconds.clone(),
        ),
        _ => anyhow::bail!("interner Fehler: verschiedene Vektortypen"),
    };
    let segments = match (&result, r.align.unwrap_or(false)) {
        (Some(c), true) => Some(align::align_pairs(&c.pairs, &times, r.align_config())?),
        (None, true) => Some(Vec::new()),
        (_, false) => None,
    };
    Ok(match result {
        Some(c) => EmbeddingAnswer {
            query_in_target: Some(c.query_in_target),
            target_in_query: Some(c.target_in_query),
            pairs: c.pairs,
            segments,
        },
        None => EmbeddingAnswer {
            query_in_target: None,
            target_in_query: None,
            pairs: Vec::new(),
            segments,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::align::align_pairs;
    use serde_json::{Value, json};

    /// Kleiner deterministischer Zufallsgenerator (SplitMix64).
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn hash(&mut self) -> PdqHash {
            let mut h = [0u8; 32];
            for chunk in h.chunks_mut(8) {
                chunk.copy_from_slice(&self.next().to_le_bytes());
            }
            PdqHash(h)
        }

        /// Kopie mit `bits` zufällig gekippten Bits (Wiederholungen möglich).
        fn noisy(&mut self, base: &PdqHash, bits: u32) -> PdqHash {
            let mut h = *base;
            for _ in 0..bits {
                let p = (self.next() % 256) as usize;
                h.0[p / 8] ^= 1 << (p % 8);
            }
            h
        }
    }

    /// Ziel mit Standbild-Abschnitt, Anfrage aus zwei verrauschten Stücken des Ziels plus Fremdem.
    fn sample(seed: u64, n: usize) -> (Vec<FrameHash>, Vec<FrameHash>) {
        let mut rng = Rng(seed);
        let mut hashes: Vec<PdqHash> = (0..n).map(|_| rng.hash()).collect();
        let still = hashes[n / 2];
        for h in &mut hashes[n / 2..n / 2 + n / 10] {
            *h = rng.noisy(&still, 4);
        }
        let frame = |i: usize, seconds: f64, hash: PdqHash, quality: u8| FrameHash {
            frame: i as u64,
            seconds,
            quality,
            hash,
            run: 1,
        };
        let target: Vec<_> = hashes
            .iter()
            .enumerate()
            .map(|(i, &h)| frame(i, i as f64, h, if i % 17 == 0 { 30 } else { 90 }))
            .collect();
        let mut query = Vec::new();
        for (k, i) in (n / 4..n / 4 + n / 5)
            .chain(n / 2 - 5..n / 2 + 20)
            .chain(0..10)
            .enumerate()
        {
            let h = if i < 10 {
                rng.hash()
            } else {
                let bits = (rng.next() % 40) as u32;
                rng.noisy(&hashes[i], bits)
            };
            query.push(frame(k, k as f64 * 1.0 + 0.3, h, 80));
        }
        (query, target)
    }

    fn run_json(request: Value) -> Value {
        let text = run(request.to_string().as_bytes()).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn segments_json(segments: &[Segment]) -> Value {
        serde_json::to_value(segments).unwrap()
    }

    #[test]
    fn indexed_compare_and_align_match_brute_force() {
        for seed in 0..6 {
            let (query, target) = sample(seed, 200 + 50 * seed as usize);
            for max_distance in [0, 10, 31, 47, 60] {
                for merge_distance in [None, Some(8)] {
                    let config = MatchConfig {
                        max_distance,
                        min_quality: 50,
                        merge_distance,
                    };
                    assert_eq!(
                        matching::compare(&query, &target, config),
                        matching::compare_indexed(&query, &target, config),
                    );
                    let a = align::align(&query, &target, config, AlignConfig::default()).unwrap();
                    let b = align::align_indexed(&query, &target, config, AlignConfig::default())
                        .unwrap();
                    assert_eq!(segments_json(&a), segments_json(&b));
                }
            }
        }
    }

    #[test]
    fn compare_and_align_json_match_core() {
        let (query, target) = sample(7, 300);
        let config = MatchConfig {
            merge_distance: Some(6),
            ..MatchConfig::default()
        };
        let (mq, mt) = (merge_similar(&query, 6), merge_similar(&target, 6));
        let expected = matching::compare(&mq, &mt, config).unwrap();
        let segments = align::align(&mq, &mt, config, AlignConfig::default()).unwrap();
        for method in ["auto", "brute", "index"] {
            let r = run_json(json!({
                "op": "compare", "query": query, "target": target, "merge_distance": 6,
                "align": true, "method": method,
            }));
            assert_eq!(r["query_in_target"], json!(expected.query_in_target));
            assert_eq!(r["target_in_query"], json!(expected.target_in_query));
            assert_eq!(r["segments"], segments_json(&segments));
            assert!(!segments.is_empty());

            let r = run_json(json!({
                "op": "align", "query": query, "target": target, "merge_distance": 6,
                "method": method,
            }));
            assert_eq!(r["segments"], segments_json(&segments));
        }

        // Paare direkt.
        let pairs = vec![(0.0, 10.0), (1.0, 11.0), (2.0, 12.0), (3.0, 13.0)];
        let times = [0.0, 1.0, 2.0, 3.0, 4.0];
        let config = AlignConfig {
            min_matches: 2,
            ..AlignConfig::default()
        };
        let r = run_json(json!({
            "op": "align", "pairs": pairs, "query_times": times, "min_matches": 2,
        }));
        assert_eq!(
            r["segments"],
            segments_json(&align_pairs(&pairs, &times, config).unwrap())
        );
    }

    #[test]
    fn hex_lists_equal_frame_objects() {
        let (query, target) = sample(8, 120);
        let hex = |frames: &[FrameHash]| -> Vec<String> {
            frames.iter().map(|f| f.hash.to_hex()).collect()
        };
        let as_objects = |frames: &[FrameHash], step: f64| -> Vec<FrameHash> {
            frames
                .iter()
                .enumerate()
                .map(|(i, f)| FrameHash {
                    frame: i as u64,
                    seconds: i as f64 * step,
                    quality: 100,
                    hash: f.hash,
                    run: 1,
                })
                .collect()
        };
        let a = run_json(json!({
            "op": "compare", "query": hex(&query), "target": hex(&target),
            "seconds_per_hash": 0.5, "align": true,
        }));
        let b = run_json(json!({
            "op": "compare", "query": as_objects(&query, 0.5), "target": as_objects(&target, 0.5),
            "align": true,
        }));
        assert_eq!(a, b);
    }

    #[test]
    fn index_query_json_matches_core() {
        let mut rng = Rng(21);
        let videos: Vec<(String, Vec<FrameHash>)> = (0..5)
            .map(|v| {
                let frames = (0..400)
                    .map(|i| FrameHash {
                        frame: i,
                        seconds: i as f64,
                        quality: if i % 13 == 0 { 20 } else { 90 },
                        hash: rng.hash(),
                        run: 1,
                    })
                    .collect();
                (format!("film{v}.mp4"), frames)
            })
            .collect();
        let query: Vec<FrameHash> = videos[3].1[100..160]
            .iter()
            .chain(&videos[1].1[10..30])
            .enumerate()
            .map(|(k, f)| FrameHash {
                seconds: k as f64,
                hash: rng.noisy(&f.hash, 10),
                ..f.clone()
            })
            .collect();
        let mut builder = IndexBuilder::default();
        for (name, frames) in &videos {
            builder.add_video(name.clone(), frames, 50);
        }
        let index = builder.build().unwrap();
        let config = MatchConfig::default();
        let expected = index
            .query_video_aligned(&query, config, 0.01, AlignConfig::default())
            .unwrap();
        assert_eq!(expected.len(), 2);
        let videos_json: Vec<Value> = videos
            .iter()
            .map(|(name, frames)| json!({"name": name, "frames": frames}))
            .collect();
        let r = run_json(json!({
            "op": "index_query", "videos": videos_json, "query": query, "min_share": 0.01,
            "align": true,
        }));
        assert_eq!(r["indexed_frames"], json!(index.len()));
        let matches = r["matches"].as_array().unwrap();
        assert_eq!(matches.len(), expected.len());
        for (m, e) in matches.iter().zip(&expected) {
            assert_eq!(m["video"], json!(e.video.video));
            assert_eq!(m["query_in_target"], json!(e.video.query_in_target));
            assert_eq!(m["target_in_query"], json!(e.video.target_in_query));
            assert_eq!(m["segments"], segments_json(&e.segments));
        }
        let plain = run_json(json!({
            "op": "index_query", "videos": videos_json, "query": query, "min_share": 0.01,
        }));
        assert!(plain["matches"][0].get("segments").is_none());
    }

    #[test]
    fn merge_similar_json_matches_core() {
        let (query, _) = sample(9, 200);
        let r = run_json(json!({"op": "merge_similar", "frames": query, "merge_distance": 20}));
        assert_eq!(
            r["frames"],
            serde_json::to_value(merge_similar(&query, 20)).unwrap()
        );
    }

    #[test]
    fn embeddings_json_matches_core() {
        let mut rng = Rng(5);
        let mut vector = |dim: usize| -> Vec<f32> {
            let v: Vec<f32> = (0..dim)
                .map(|_| (rng.next() % 1000) as f32 - 500.0)
                .collect();
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            v.iter().map(|x| x / norm).collect()
        };
        let dim = 24;
        let target: Vec<FrameEmbedding> = (0..50)
            .map(|i| FrameEmbedding {
                seconds: i as f64 * 0.5,
                vector: vector(dim),
            })
            .collect();
        let query: Vec<FrameEmbedding> = target[10..30]
            .iter()
            .enumerate()
            .map(|(k, f)| FrameEmbedding {
                seconds: k as f64 * 0.5,
                vector: f.vector.iter().map(|x| x * 0.99).collect(),
            })
            .chain((0..5).map(|k| FrameEmbedding {
                seconds: 10.0 + k as f64 * 0.5,
                vector: vector(dim),
            }))
            .collect();
        let expected = embed::compare_embeddings(&query, &target, 0.9).unwrap();
        let times: Vec<f64> = query.iter().map(|f| f.seconds).collect();
        let segments = align_pairs(&expected.pairs, &times, AlignConfig::default()).unwrap();
        assert!(!segments.is_empty());

        let numbers = |frames: &[FrameEmbedding]| -> Value {
            json!({
                "vectors": frames.iter().map(|f| f.vector.clone()).collect::<Vec<_>>(),
                "step": 0.5,
            })
        };
        let b64 = |frames: &[FrameEmbedding]| -> Value {
            let bytes: Vec<u8> = frames
                .iter()
                .flat_map(|f| f.vector.iter().flat_map(|x| x.to_le_bytes()))
                .collect();
            json!({
                "data": base64::encode(&bytes), "dim": dim,
                "seconds": frames.iter().map(|f| f.seconds).collect::<Vec<_>>(),
            })
        };
        for (q, t) in [
            (numbers(&query), numbers(&target)),
            (b64(&query), b64(&target)),
        ] {
            let r = run_json(json!({
                "op": "compare_embeddings", "query": q, "target": t, "align": true,
            }));
            assert_eq!(r["query_in_target"], json!(expected.query_in_target));
            assert_eq!(r["target_in_query"], json!(expected.target_in_query));
            assert_eq!(r["pairs"], json!(expected.pairs));
            assert_eq!(r["segments"], segments_json(&segments));
        }

        // int8 mit Skalen, wie im Embedding-Index.
        let quantized = |frames: &[FrameEmbedding]| -> (Vec<u8>, Vec<f32>, Vec<f64>) {
            let (mut bytes, mut scales) = (Vec::new(), Vec::new());
            for f in frames {
                let (q, s) = embed::quantize(&f.vector);
                bytes.extend(q.iter().map(|&x| x as u8));
                scales.push(s);
            }
            (bytes, scales, frames.iter().map(|f| f.seconds).collect())
        };
        let (qb, qs, qt) = quantized(&query);
        let (tb, ts, tt) = quantized(&target);
        let expected = embed::compare_embeddings_i8(
            &I8Embeddings {
                dim,
                seconds: &qt,
                vectors: &qb,
                scales: &qs,
            },
            &I8Embeddings {
                dim,
                seconds: &tt,
                vectors: &tb,
                scales: &ts,
            },
            0.9,
        )
        .unwrap();
        let r = run_json(json!({
            "op": "compare_embeddings",
            "query": {"dtype": "i8", "dim": dim, "data": base64::encode(&qb), "scales": qs, "step": 0.5},
            "target": {"dtype": "i8", "dim": dim, "data": base64::encode(&tb), "scales": ts, "step": 0.5},
        }));
        assert_eq!(r["pairs"], json!(expected.pairs));
        assert_eq!(r["query_in_target"], json!(expected.query_in_target));
        // Gemischt: die f32-Seite wird quantisiert, also dasselbe Ergebnis.
        let r = run_json(json!({
            "op": "compare_embeddings", "query": numbers(&query),
            "target": {"dtype": "i8", "dim": dim, "data": base64::encode(&tb), "scales": ts, "step": 0.5},
        }));
        assert_eq!(r["pairs"], json!(expected.pairs));
    }

    #[test]
    fn hostile_inputs_give_errors() {
        let big = format!(
            r#"{{"op":"compare","query":[{}],"target":[]}}"#,
            "1,".repeat(5) + "1"
        );
        for bad in [
            &big[..],
            r#"{"op":"compare","query":[{"hash":"00"}],"target":[]}"#,
            r#"{"op":"compare","query":[],"target":[],"seconds_per_hash":-1}"#,
            r#"{"op":"compare","query":{"vectors":[[1]]},"target":[]}"#,
            r#"{"op":"compare_embeddings","query":[],"target":[]}"#,
            r#"{"op":"compare_embeddings","query":{"data":"AAAA","dim":0},"target":{"vectors":[]}}"#,
            r#"{"op":"compare_embeddings","query":{"data":"AAAA","dim":2},"target":{"vectors":[]}}"#,
            r#"{"op":"compare_embeddings","query":{"data":"AAAA","dim":3,"dtype":"i8"},"target":{"vectors":[]}}"#,
            r#"{"op":"compare_embeddings","query":{"vectors":[[1,2],[3]]},"target":{"vectors":[]}}"#,
            r#"{"op":"align","pairs":[[0,1]],"query_times":[0],"min_matches":0}"#,
            r#"{"op":"index_query","query":[]}"#,
            r#"{"args":{"op":"info"},"op":"info"}"#,
        ] {
            assert!(run(bad.as_bytes()).is_err(), "{bad}");
        }
        // Leere Listen sind kein Fehler.
        let r = run_json(json!({"op": "index_query", "videos": [], "query": []}));
        assert_eq!(r["matches"], json!([]));
        let r = run_json(json!({
            "op": "compare_embeddings", "query": {"vectors": []}, "target": {"vectors": [[1.0]]},
        }));
        assert!(r["query_in_target"].is_null());
    }

    /// Deterministisches RGB24-Bild: Verlauf, Kanten und Rauschen (Stufe je nach `seed`).
    fn synthetic(seed: u64, width: u32, height: u32) -> Vec<u8> {
        let mut rng = Rng(seed);
        let mut out = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            for x in 0..width {
                let edge = if (x / 17 + y / 23 + seed as u32).is_multiple_of(3) {
                    60
                } else {
                    0
                };
                let noise = (rng.next() % (1 + seed % 40)) as u32;
                for c in 0..3u32 {
                    let v = (x * 255 / width + y * (c + 1) * 40 / height + edge + noise) % 256;
                    out.push(v as u8);
                }
            }
        }
        out
    }

    /// Referenz: `pdqhash` direkt, wie `oxiframe::hash::hash_image` (Qualität `(q*100) as u8`).
    fn reference(width: u32, height: u32, rgb: &[u8]) -> (String, u8) {
        use pdqhash::image::{DynamicImage, RgbImage};
        let image = RgbImage::from_raw(width, height, rgb.to_vec()).unwrap();
        let (hash, quality) = pdqhash::generate_pdq_full_size(&DynamicImage::ImageRgb8(image));
        (PdqHash(hash).to_hex(), (quality * 100.0) as u8)
    }

    #[test]
    fn hash_frames_matches_pdqhash() {
        let sizes = [
            (5, 5),
            (64, 64),
            (131, 77),
            (640, 360),
            (360, 640),
            (1000, 7),
        ];
        let mut images = Vec::new();
        let mut expected = Vec::new();
        for (i, &(w, h)) in sizes.iter().enumerate() {
            let rgb = synthetic(i as u64 + 1, w, h);
            let (hash, quality) = reference(w, h, &rgb);
            expected.push(json!({
                "frame": 10 + i, "seconds": (10 + i) as f64 * 0.5, "quality": quality,
                "hash": hash, "run": 1,
            }));
            images.push(json!({"width": w, "height": h, "pixels": base64::encode(&rgb)}));
        }
        let r = run_json(json!({
            "op": "hash_frames", "images": images, "first_frame": 10, "seconds_per_hash": 0.5,
        }));
        assert_eq!(r["frames"], Value::Array(expected));
        // Ausgabeformat wie `oxiframe hash`: Schlüsselreihenfolge von FrameHash.
        let text = run(json!({"op": "hash_frames", "images": [images[1].clone()]})
            .to_string()
            .as_bytes())
        .unwrap();
        assert!(
            text.starts_with(r#"{"frames":[{"frame":0,"seconds":0.0,"quality":"#),
            "{text}"
        );
        // Einzelner Frame mit eigenen Zeiten; stückweise gleich ganz.
        let rgb = synthetic(2, 64, 64);
        let one = run_json(json!({
            "op": "hash_frames", "width": 64, "height": 64, "pixels": base64::encode(&rgb),
            "frame": 7, "seconds": 3.25,
        }));
        assert_eq!(one["frames"][0]["frame"], 7);
        assert_eq!(one["frames"][0]["seconds"], 3.25);
        assert_eq!(one["frames"][0]["hash"], reference(64, 64, &rgb).0);
    }

    #[test]
    fn hash_frames_flat_and_extreme_images() {
        for rgb in [vec![0u8; 48 * 48 * 3], vec![255; 48 * 48 * 3]] {
            let r = run_json(json!({
                "op": "hash_frames", "width": 48, "height": 48, "pixels": base64::encode(&rgb),
            }));
            let (hash, quality) = reference(48, 48, &rgb);
            assert_eq!(r["frames"][0]["hash"], hash);
            assert_eq!(r["frames"][0]["quality"], quality);
        }
    }

    #[test]
    fn hash_frames_errors_not_panics() {
        let px = |w: usize, h: usize| base64::encode(&vec![9u8; w * h * 3]);
        let many = json!(
            (0..=MAX_HASH_FRAMES)
                .map(|_| json!({"width": 5, "height": 5, "pixels": px(5, 5)}))
                .collect::<Vec<_>>()
        );
        let cases = [
            json!({"op": "hash_frames"}),
            json!({"op": "hash_frames", "images": []})
                .to_string()
                .replace("[]", "7")
                .into(),
            json!({"op": "hash_frames", "width": 8, "height": 8}),
            json!({"op": "hash_frames", "width": 8, "height": 8, "pixels": px(8, 7)}),
            json!({"op": "hash_frames", "width": 8, "height": 8, "pixels": "!!!!"}),
            json!({"op": "hash_frames", "width": 8, "height": 8, "pixels": "AAAAA"}),
            json!({"op": "hash_frames", "width": 4, "height": 8, "pixels": px(4, 8)}),
            json!({"op": "hash_frames", "width": 0, "height": 0, "pixels": ""}),
            json!({"op": "hash_frames", "width": 4294967295u32, "height": 4294967295u32, "pixels": ""}),
            json!({"op": "hash_frames", "width": 4096, "height": 4096, "pixels": ""}),
            json!({"op": "hash_frames", "images": many}),
            json!({"op": "hash_frames", "width": 5, "height": 5, "pixels": px(5, 5), "images": []}),
            json!({"op": "hash_frames", "images": [], "seconds": 1}),
            json!({"op": "hash_frames", "images": [{"width": 5, "height": 5, "pixels": px(5, 5), "x": 1}]}),
            json!({"op": "hash_frames", "images": [{"width": 5, "height": 5}]}),
            json!({"op": "hash_frames", "images": [{"width": 5, "height": 5, "pixels": px(5, 5), "seconds": "a"}]}),
            json!({"op": "hash_frames", "images": [{"width": -5, "height": 5, "pixels": ""}]}),
            json!({"op": "hash_frames", "seconds_per_hash": -1, "images": []}),
        ];
        for case in cases {
            let text = match &case {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            assert!(run(text.as_bytes()).is_err(), "{text:.200}");
        }
        // Gesamtgröße: 7 Frames zu 1920x1080 sind über 16 MiB (Fehler schon vor dem Dekodieren).
        let big = json!(
            (0..7)
                .map(|_| json!({"width": 1920, "height": 1080, "pixels": ""}))
                .collect::<Vec<_>>()
        );
        let e = run(json!({"op": "hash_frames", "images": big})
            .to_string()
            .as_bytes())
        .unwrap_err();
        assert!(e.contains("stückweise"), "{e}");
        // Leere Liste ist kein Fehler.
        assert_eq!(
            run_json(json!({"op": "hash_frames", "images": []}))["frames"],
            json!([])
        );
    }

    /// Der gewöhnliche Weg ohne Vorverarbeitung der langen Strings.
    fn plain(input: &[u8]) -> Result<String, String> {
        answer(dispatch(parse(input)?, &[]))
    }

    /// Der schnelle Weg (`strip`) liefert dieselbe Antwort oder Fehlermeldung wie der gewöhnliche,
    /// auch bei Anfragen, die ihn täuschen sollen.
    #[test]
    fn stripped_path_equals_plain_path() {
        let mut rng = 5u64;
        let mut px = |w: usize, h: usize| {
            let raw: Vec<u8> = (0..w * h * 3)
                .map(|_| {
                    rng = rng
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    (rng >> 56) as u8
                })
                .collect();
            base64::encode(&raw)
        };
        let (a, b) = (px(20, 20), px(30, 12));
        let long = "A".repeat(400);
        let cases = vec![
            json!({"op": "hash_frames", "width": 20, "height": 20, "pixels": a}),
            json!({"op": "hash_frames", "width": 20, "height": 20, "pixels": a.to_string() + "=="}),
            json!({"op": "hash_frames", "images": [{"width": 20, "height": 20, "pixels": a, "seconds": 1.5}, {"width": 30, "height": 12, "pixels": b}], "first_frame": 3}),
            json!({"args": {"op": "hash_frames", "width": 30, "height": 12, "pixels": b}, "config": {"pixels": long}}),
            json!({"args": {"op": "hash_frames", "width": 30, "height": 12, "pixels": b}, "config": {"x": long}}),
            // Falsche Größe, Länge, Zeichen; Kennzeichen als Originaltext; lange Strings anderswo.
            json!({"op": "hash_frames", "width": 21, "height": 20, "pixels": a}),
            json!({"op": "hash_frames", "width": 20, "height": 20, "pixels": &a[..a.len() - 4]}),
            json!({"op": "hash_frames", "width": 20, "height": 20, "pixels": a.replacen('A', "!", 1)}),
            json!({"op": "hash_frames", "width": 20, "height": 20, "pixels": "!0!"}),
            json!({"op": "hash_frames", "images": [{"width": 20, "height": 20, "pixels": "!1!"}, {"width": 20, "height": 20, "pixels": a}]}),
            json!({"op": "hash_frames", "images": [{"width": 20, "height": 20, "pixels": "!0!"}, {"width": 20, "height": 20, "pixels": a}]}),
            json!({"op": "hash_frames", "images": [{"width": 20, "height": 20, "pixels": a}, {"width": 20, "height": 20, "pixels": a}], "seconds": 1}),
            json!({"op": "hash_frames", "method": long, "width": 20, "height": 20, "pixels": a}),
            json!({"op": "hash_frames", "width": 20, "height": 20, "pixels": a, "pixels2": 1}),
            json!({"op": "compare", "query": [long.clone()], "target": []}),
            json!({"op": "info", "pixels": a}),
            json!({"width": 20, "height": 20, "pixels": a}),
            json!({"op": "hash_frames", "width": 4, "height": 20, "pixels": a}),
            json!({"op": "hash_frames", "width": 20, "height": 20, "pixels": "x\"".to_string() + &a}),
        ];
        for case in cases {
            let text = case.to_string();
            assert_eq!(run(text.as_bytes()), plain(text.as_bytes()), "{text:.300}");
        }
        // Roh geschrieben: Leerraum, Escapes, doppelte Felder, abgeschnitten.
        let raws = [
            format!(r#"{{ "op" : "hash_frames" , "width":20,"height":20, "pixels" : "{a}" }}"#),
            format!(
                r#"{{"op":"hash_frames","width":20,"height":20,"pixels":"{a}","pixels":"{a}"}}"#
            ),
            format!(
                r#"{{"op":"hash_frames","width":20,"height":20,"pixels":"{}\n{}"}}"#,
                &a[..100],
                &a[100..]
            ),
            format!(r#"{{"op":"hash_frames","width":20,"height":20,"pixels":"{a}"#),
            format!(r#"{{"op":"hash_frames","width":20,"height":20,"pixels":"{a}""#),
            format!(
                r#"{{"op":"hash_frames","width":20,"height":20,"pixels":"!0!","pixels2":"{a}"}}"#
            ),
            format!(r#"{{"op":"hash_frames","width":20,"height":20,"pixels":"{a}"}} x"#),
        ];
        for text in raws {
            assert_eq!(run(text.as_bytes()), plain(text.as_bytes()), "{text:.300}");
        }
        // Gültige JSON-Escapes im Pixeltext (`\/`, `\u0041`): der Rückfall liefert dieselbe Antwort.
        assert!(a.contains('/') && a.contains('A'));
        let escaped = a.replace('/', "\\/").replacen('A', "\\u0041", 1);
        let text = format!(r#"{{"op":"hash_frames","width":20,"height":20,"pixels":"{escaped}"}}"#);
        assert!(plain(text.as_bytes()).is_ok());
        assert_eq!(run(text.as_bytes()), plain(text.as_bytes()));
        // Der schnelle Weg ist hier wirklich benutzt worden (nicht nur gleich, weil immer Rückfall).
        let ok = json!({"op": "hash_frames", "width": 20, "height": 20, "pixels": a}).to_string();
        let stripped = strip::strip(ok.as_bytes()).unwrap();
        assert!(run_stripped(&stripped).is_some());
    }
}
