//! JSON-Schnittstelle der Videokette (für das WASM-Modul `oxiframe-video-wasm`, nativ testbar).
//!
//! Anfragen (flaches Objekt, unbekannte Felder sind ein Fehler; Hülle `{"args":…,"config":…}` wird
//! erkannt):
//!
//! - `{"op":"info"}`
//! - `{"op":"hash_video","seconds_per_hash":1,"mode":"full"}`: liest die Datei über die
//!   Leseschnittstelle des Hosts (`read_at`/`len`).
//! - `{"op":"index"}`: einmal über die ganze Datei (nur MPEG-PS/TS) und liefert den gespeicherten Index
//!   als Text (Base64); `hash_video`/`hash_video_bytes` nehmen ihn als `"index":"<Base64>"` und
//!   brauchen dann keinen Durchlauf mehr (keine Größengrenze, siehe `docs/wasm-video.md`).
//! - `{"op":"hash_video_bytes","data":"<Base64 der Datei>",…}`: ganze Datei in der Anfrage (Tests,
//!   kleine Clips).
//!
//! Roher MPEG-2-Elementarstrom (ohne Container): `"format":"mpeg2es"` (optional `"fps":25`) bei `hash_video`/
//! `hash_video_bytes`; Pakettabelle aus den Startcodes (`mpeg2::track_from_source`).
//!
//! `mode`: `full` (Standard) oder `skip`; `part`/`parts` (z. B. `0`/`8`): nur Teil `part` der an
//! Keyframes geteilten Datei (Päckchen; die Antworten der Teile hintereinander ergeben die ganze
//! Liste); `stats: true` liefert `{"frames":[…],"stats":{…}}` statt nur der Liste. Antwort sonst:
//! die Frame-Liste wie `oxiframe hash`.

use serde_json::{Map, Value, json};

use crate::pipeline::{Mode, Options, hash_video};
use crate::source::{ByteSource, SliceSource};

const OPS: [&str; 4] = ["hash_video", "hash_video_bytes", "index", "info"];

/// Führt eine Anfrage aus. `host` ist die Leseschnittstelle des Hosts (fehlt sie, gibt es nur
/// `hash_video_bytes`). Fehlertext wie [`crate::VideoError`] (`unsupported:…`, `invalid:…`) oder
/// `request:…` für eine ungültige Anfrage.
pub fn run(input: &[u8], host: Option<&dyn ByteSource>) -> Result<String, String> {
    let value: Value =
        serde_json::from_slice(input).map_err(|e| format!("request:ungültiges JSON: {e}"))?;
    let mut object = match value {
        Value::Object(o) => o,
        _ => return Err("request:Anfrage muss ein Objekt sein".into()),
    };
    if object.contains_key("args") && object.keys().all(|k| k == "args" || k == "config") {
        object = match object.remove("args") {
            Some(Value::Object(o)) => o,
            _ => return Err("request:args muss ein Objekt sein".into()),
        };
    }
    let op = match object.remove("op") {
        Some(Value::String(s)) => s,
        _ => return Err("request:op fehlt".into()),
    };
    match op.as_str() {
        "info" => {
            no_more(&object)?;
            Ok(json!({
                "name": "oxiframe-video",
                "version": env!("CARGO_PKG_VERSION"),
                "ops": OPS,
                "host_read": host.is_some(),
            })
            .to_string())
        }
        "index" => {
            no_more(&object)?;
            let src = host.ok_or("request:keine Leseschnittstelle (host.read_at) vorhanden")?;
            crate::index::create_text(src).map_err(|e| e.to_string())
        }
        "hash_video" => {
            let (options, stats, es) = options(&mut object)?;
            let index = index_field(&mut object, es.is_some())?;
            no_more(&object)?;
            let src = host.ok_or("request:keine Leseschnittstelle (host.read_at) vorhanden")?;
            answer(src, &options, stats, es, index.as_deref())
        }
        "hash_video_bytes" => {
            let data = match object.remove("data") {
                Some(Value::String(s)) => s,
                _ => return Err("request:data (Base64) fehlt".into()),
            };
            let (options, stats, es) = options(&mut object)?;
            let index = index_field(&mut object, es.is_some())?;
            no_more(&object)?;
            let bytes =
                oxiframe_core::base64::decode(&data).map_err(|e| format!("request:data: {e}"))?;
            drop(data);
            answer(&SliceSource(&bytes), &options, stats, es, index.as_deref())
        }
        other => Err(format!("request:unbekannte op {other}")),
    }
}

/// Gespeicherter Index (`"index":"<Base64>"`, siehe [`crate::index`]); nur für Container, nicht für
/// rohe Elementarströme.
fn index_field(object: &mut Map<String, Value>, es: bool) -> Result<Option<Vec<u8>>, String> {
    match object.remove("index") {
        None => Ok(None),
        Some(_) if es => Err("request:index nicht mit format mpeg2es".into()),
        Some(Value::String(text)) => crate::index::decode_text(&text)
            .map(Some)
            .map_err(|e| e.to_string()),
        Some(_) => Err("request:index muss ein Text (Base64) sein".into()),
    }
}

fn no_more(object: &Map<String, Value>) -> Result<(), String> {
    match object.keys().next() {
        Some(k) => Err(format!("request:unbekanntes Feld {k}")),
        None => Ok(()),
    }
}

/// Roh-Elementarstrom statt Container (`"format":"mpeg2es"`, optional `"fps":25`; ohne `fps` gilt die Rate des
/// Sequenzkopfs). Pakettabelle aus [`crate::mpeg2::track_from_source`], Zeit = Anzeigeindex/Bildrate.
#[derive(Clone, Copy)]
struct EsRequest {
    fps: Option<i64>,
}

fn options(object: &mut Map<String, Value>) -> Result<(Options, bool, Option<EsRequest>), String> {
    let mut options = Options::default();
    if let Some(v) = object.remove("seconds_per_hash") {
        options.seconds_per_hash = v
            .as_f64()
            .ok_or("request:seconds_per_hash muss eine Zahl sein")?;
    }
    if let Some(v) = object.remove("mode") {
        options.mode = match v.as_str() {
            Some("full") => Mode::Full,
            Some("skip") => Mode::SkipNonRef,
            _ => return Err("request:mode muss full oder skip sein".into()),
        };
    }
    let int = |v: Option<Value>, name: &str| -> Result<Option<u32>, String> {
        v.map(|v| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| format!("request:{name} muss eine ganze Zahl >= 0 sein"))
        })
        .transpose()
    };
    match (
        int(object.remove("part"), "part")?,
        int(object.remove("parts"), "parts")?,
    ) {
        (None, None) => {}
        (Some(k), Some(n)) if k < n => options.part = Some((k, n)),
        _ => return Err("request:part und parts nur zusammen, part < parts".into()),
    }
    let stats = match object.remove("stats") {
        None => false,
        Some(Value::Bool(b)) => b,
        Some(_) => return Err("request:stats muss true/false sein".into()),
    };
    let fps = object.remove("fps");
    let has_fps = fps.is_some();
    let es = match object.remove("format") {
        None => None,
        Some(Value::String(s)) if s == "mpeg2es" => Some(EsRequest {
            fps: match fps {
                None => None,
                Some(v) => Some(
                    v.as_i64()
                        .filter(|&n| n > 0 && n <= 1000)
                        .ok_or("request:fps muss eine ganze Zahl 1..1000 sein")?,
                ),
            },
        }),
        Some(_) => return Err("request:format muss mpeg2es sein".into()),
    };
    if has_fps && es.is_none() {
        return Err("request:fps nur mit format mpeg2es".into());
    }
    Ok((options, stats, es))
}

fn answer(
    src: &dyn ByteSource,
    options: &Options,
    stats: bool,
    es: Option<EsRequest>,
    index: Option<&[u8]>,
) -> Result<String, String> {
    let report = match es {
        None => match index {
            Some(index) => crate::pipeline::hash_video_indexed(src, index, options),
            None => hash_video(src, options),
        },
        Some(es) => crate::mpeg2::track_from_source(src, es.fps.map(|n| (n, 1)))
            .and_then(|track| crate::pipeline::hash_track(src, &track, options)),
    }
    .map_err(|e| e.to_string())?;
    // Direkt serialisieren (nicht über `Value`, das die Schlüssel sortieren würde): Byte für Byte
    // wie `oxiframe hash`.
    let frames = serde_json::to_string(&report.frames).map_err(|e| e.to_string())?;
    if !stats {
        return Ok(frames);
    }
    let s = &report.stats;
    let stats = json!({
            "container": s.container,
            "width": s.width,
            "height": s.height,
            "packets": s.packets,
            "decoded_packets": s.decoded_packets,
            "output_frames": s.output_frames,
            "every": s.every,
            "frame_rate": s.frame_rate,
            "order_mismatches": s.order_mismatches,
            "time_warning": s.time_warning,
    });
    Ok(format!(r#"{{"frames":{frames},"stats":{stats}}}"#))
}
