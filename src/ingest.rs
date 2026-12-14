//! Frames über einen `ffmpeg`-Unterprozess dekodieren.
//!
//! Es gibt zwei Wege, die byte-gleiche RGB-Frames liefern:
//!
//! * **YUV-Weg** (Standardfall): `ffmpeg` dekodiert mit allen SIMD-Befehlen und liefert rohes
//!   yuv420p in Originalgröße (Y4M-Strom). Die Umrechnung nach RGB24 macht [`crate::yuv`] in Rust,
//!   bit-genau wie `swscale` im C-Pfad. Das ist gut doppelt so schnell.
//! * **Alter Weg** (Rückfall): `ffmpeg -cpuflags 0` mit `scale=lanczos,format=rgb24`, Frames als
//!   PPM-Strom. Jeder Frame trägt seine Größe selbst.
//!
//! Der YUV-Weg wird nur genommen, wenn ein vorheriger `ffprobe`-Aufruf zeigt, dass er sicher
//! bit-genau ist (siehe [`plan_decode`]); sonst, bei Fehlern im YUV-Weg und bei
//! `OXIFRAME_LEGACY_DECODE=1` gilt der alte Weg.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, bail, ensure};
use pdqhash::image::RgbImage;
use serde::Deserialize;

use crate::yuv::{ColorMatrix, YuvToRgb};

/// Obergrenze je Kantenlänge, damit ein defekter Header nicht beliebig viel Speicher anfordert.
const MAX_DIM: u32 = 16_384;

/// Wie Frames aus dem Video gewählt und skaliert werden (Metas vPDQ als Vorbild).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sampling {
    /// Abstand der gehashten Frames in Sekunden; 0 = jeder Frame.
    pub seconds_per_hash: f64,
    /// Vor dem Hashen auf Breite x Höhe skalieren; `None` = Originalgröße.
    pub downsample: Option<(u32, u32)>,
}

impl Default for Sampling {
    fn default() -> Self {
        Self {
            seconds_per_hash: 1.0,
            downsample: None,
        }
    }
}

/// Ein dekodierter Frame mit seiner Nummer im Originalvideo.
pub struct Frame {
    pub number: u64,
    pub image: RgbImage,
}

/// Bildrate aus der ffprobe-Ausgabe `"r_frame_rate,avg_frame_rate"`.
///
/// `ffprobe` gibt die Felder immer in dieser festen Reihenfolge aus, egal in welcher Reihenfolge
/// sie angefordert wurden. Wie Meta wird `avg_frame_rate` bevorzugt und bei Fehlen `r_frame_rate`
/// genommen. Ist `avg` mehr als doppelt so groß wie `r` (z. B. AVI mit B-Frames: avg 600/1), gilt `r`.
fn parse_frame_rate(text: &str) -> Option<f64> {
    let rate = |field: &str| -> Option<f64> {
        let (n, d) = field.trim().split_once('/')?;
        let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
        let rate = n / d;
        (n > 0.0 && d > 0.0 && rate.is_finite()).then_some(rate)
    };
    let mut fields = text.trim().split(',');
    let (r, avg) = (rate(fields.next()?), rate(fields.next().unwrap_or("")));
    match (avg, r) {
        (Some(avg), Some(r)) if avg > 2.0 * r => Some(r),
        (Some(avg), _) => Some(avg),
        (None, r) => r,
    }
}

/// Mittlere Bildrate des ersten Videostreams (wie `avg_frame_rate`, ersatzweise `r_frame_rate`).
pub fn frame_rate(path: &Path) -> Result<f64> {
    let mut input = OsString::from("file:");
    input.push(path);
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=r_frame_rate,avg_frame_rate"])
        .args(["-of", "csv=p=0", "-i"])
        .arg(input)
        .output()
        .context("ffprobe konnte nicht gestartet werden (installiert und im PATH?)")?;
    ensure!(
        out.status.success(),
        "ffprobe ist fehlgeschlagen für {}",
        path.display()
    );
    parse_frame_rate(&String::from_utf8_lossy(&out.stdout))
        .with_context(|| format!("keine Bildrate erkannt für {}", path.display()))
}

/// Umgebungsvariable, die den alten Dekodierweg erzwingt (Wert `1`).
pub const LEGACY_ENV: &str = "OXIFRAME_LEGACY_DECODE";

/// Codecs, für die SIMD-Dekodierung als bit-gleich zum C-Pfad geprüft ist (ganzzahlig normative
/// Decoder). Bei anderen (z. B. MPEG-4 Part 2, MPEG-2: IDCT nicht normativ) gilt der alte Weg.
const YUV_CODECS: [&str; 2] = ["h264", "hevc"];

/// Was `ffprobe` über Strom und ersten dekodierten Frame meldet (nur die genutzten Felder).
#[derive(Debug, Default, Deserialize)]
struct Probe {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    #[serde(default)]
    frames: Vec<ProbeFrame>,
}

#[derive(Debug, Default, Deserialize)]
struct SideData {
    side_data_type: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ProbeStream {
    codec_name: Option<String>,
    pix_fmt: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    field_order: Option<String>,
    #[serde(default)]
    side_data_list: Vec<SideData>,
}

#[derive(Debug, Default, Deserialize)]
struct ProbeFrame {
    pix_fmt: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    color_range: Option<String>,
    color_space: Option<String>,
    interlaced_frame: Option<i64>,
    crop_top: Option<i64>,
    crop_bottom: Option<i64>,
    crop_left: Option<i64>,
    crop_right: Option<i64>,
    #[serde(default)]
    side_data_list: Vec<SideData>,
}

/// Wie der YUV-Weg umrechnet: Größe des Quellvideos, Farbmatrix und Wertebereich.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YuvInfo {
    pub width: u32,
    pub height: u32,
    pub matrix: ColorMatrix,
    pub full_range: bool,
}

/// Entscheidung über den Dekodierweg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodePlan {
    /// SIMD-Dekodierung, Umrechnung in Rust.
    Yuv(YuvInfo),
    /// Alte Kette (`-cpuflags 0`); der Text nennt den Grund.
    Legacy(String),
}

/// Entscheidet aus den ffprobe-Angaben, ob der YUV-Weg sicher bit-genau ist.
///
/// Der YUV-Weg gilt nur für 8-Bit-yuv420p (auch als yuvj420p mit `pc`) mit gerader Breite und Höhe aus einem der Codecs in
/// [`YUV_CODECS`], progressiv, ohne Drehung (Display Matrix), ohne Beschnitt und ohne weitere
/// Strom-Side-Data, ohne Skalierung (`downsample` fehlt oder entspricht der Quellgröße) und mit
/// bekannter Farbmatrix und bekanntem Wertebereich. Das Format wird am ersten *dekodierten* Frame
/// gelesen, nicht nur an den Strom-Metadaten.
fn classify(probe: &Probe, downsample: Option<(u32, u32)>) -> DecodePlan {
    let legacy = |why: String| DecodePlan::Legacy(why);
    let (Some(stream), Some(frame)) = (probe.streams.first(), probe.frames.first()) else {
        return legacy("ffprobe liefert keinen Strom oder Frame".into());
    };
    let codec = stream.codec_name.as_deref().unwrap_or("?");
    if !YUV_CODECS.contains(&codec) {
        return legacy(format!("Codec {codec} nicht geprüft"));
    }
    // `yuvj420p` ist der alte Name für yuv420p mit vollem Wertebereich (libx264 meldet so
    // `-color_range pc`); dann muss der Frame auch `pc` melden.
    let pix_fmt = frame.pix_fmt.as_deref().unwrap_or("?");
    if stream.pix_fmt.as_deref() != Some(pix_fmt)
        || !(pix_fmt == "yuv420p"
            || (pix_fmt == "yuvj420p" && frame.color_range.as_deref() == Some("pc")))
    {
        return legacy(format!("Pixelformat {pix_fmt} ist nicht yuv420p"));
    }
    let (Some(w), Some(h)) = (frame.width, frame.height) else {
        return legacy("Frame-Größe fehlt".into());
    };
    if (stream.width, stream.height) != (Some(w), Some(h)) {
        return legacy("Größe von Strom und Frame weichen ab".into());
    }
    if w == 0
        || h == 0
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
        || w > MAX_DIM
        || h > MAX_DIM
    {
        return legacy(format!("Größe {w}x{h} nicht gerade oder zu groß"));
    }
    if downsample.is_some_and(|size| size != (w, h)) {
        return legacy("Zielgröße weicht von der Quellgröße ab".into());
    }
    if !matches!(
        stream.field_order.as_deref(),
        None | Some("progressive" | "unknown")
    ) || frame.interlaced_frame.unwrap_or(0) != 0
    {
        return legacy("nicht progressiv".into());
    }
    let cropped = [
        frame.crop_top,
        frame.crop_bottom,
        frame.crop_left,
        frame.crop_right,
    ]
    .iter()
    .any(|c| c.unwrap_or(0) != 0);
    if cropped {
        return legacy("Frame hat Beschnitt".into());
    }
    let rotated = |list: &[SideData]| {
        list.iter()
            .any(|d| d.side_data_type.as_deref() == Some("Display Matrix"))
    };
    if rotated(&stream.side_data_list) || rotated(&frame.side_data_list) {
        return legacy("Drehung (Display Matrix)".into());
    }
    if !stream.side_data_list.is_empty() {
        return legacy("Strom-Side-Data vorhanden".into());
    }
    let space = frame.color_space.as_deref().unwrap_or("unknown");
    let Some(matrix) = ColorMatrix::from_ffprobe(space) else {
        return legacy(format!("Farbmatrix {space} nicht geprüft"));
    };
    let full_range = match frame.color_range.as_deref().unwrap_or("unknown") {
        "tv" | "unknown" => false,
        "pc" => true,
        other => return legacy(format!("Wertebereich {other} unbekannt")),
    };
    DecodePlan::Yuv(YuvInfo {
        width: w,
        height: h,
        matrix,
        full_range,
    })
}

/// Fragt `ffprobe` nach Strom und erstem dekodierten Frame.
fn probe(path: &Path) -> Result<Probe> {
    let mut input = OsString::from("file:");
    input.push(path);
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-read_intervals", "%+#1", "-show_streams", "-show_frames"])
        .args(["-of", "json", "-i"])
        .arg(input)
        .output()
        .context("ffprobe konnte nicht gestartet werden")?;
    ensure!(out.status.success(), "ffprobe ist fehlgeschlagen");
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Ob der Wert von [`LEGACY_ENV`] den alten Weg verlangt (genau `1`).
fn legacy_requested(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| v == "1")
}

/// Wählt den Dekodierweg für `path`. Jeder Fehler bei `ffprobe` ergibt den alten Weg.
/// `OXIFRAME_LEGACY_DECODE=1` erzwingt ihn ebenfalls.
pub fn plan_decode(path: &Path, sampling: Sampling) -> DecodePlan {
    if legacy_requested(std::env::var_os(LEGACY_ENV).as_deref()) {
        return DecodePlan::Legacy(format!("{LEGACY_ENV}=1"));
    }
    match probe(path) {
        Ok(probe) => classify(&probe, sampling.downsample),
        Err(e) => DecodePlan::Legacy(format!("ffprobe: {e:#}")),
    }
}

/// Anteil der Zeitschritte, der höchstens repariert werden darf, bevor auf `Frame/Rate` zurückgefallen wird.
const MAX_REPAIR_SHARE: f64 = 0.1;

/// Macht aus rohen Zeitstempeln (Sekunden) streng monotone Zeiten, Frame 0 = 0 s.
///
/// `nominal_step` ist der erwartete Abstand zweier gewählter Frames (`N / Bildrate`). Schritte mit
/// `0 < Δ ≤ max(60 s, 20·nominal_step)` bleiben erhalten; Stillstand, Rücksprünge und große Sprünge
/// werden durch `nominal_step` ersetzt. Zweiter Wert: Zahl der Reparaturen.
pub fn normalize_times(raw: &[f64], nominal_step: f64) -> (Vec<f64>, usize) {
    let Some(&first) = raw.first() else {
        return (Vec::new(), 0);
    };
    let max_step = (20.0 * nominal_step).max(60.0);
    let mut out = Vec::with_capacity(raw.len());
    out.push(0.0);
    let (mut shift, mut repairs) = (0.0, 0);
    for w in raw.windows(2) {
        let delta = w[1] - w[0];
        let previous = out[out.len() - 1];
        if delta > 0.0 && delta <= max_step {
            out.push(w[1] - first + shift);
        } else {
            let t = previous + nominal_step;
            shift = t - (w[1] - first);
            out.push(t);
            repairs += 1;
        }
    }
    (out, repairs)
}

/// Liest die Zeilen `"{n} {pts} {tb}"` von `-stats_enc_pre` und liefert Zeiten in Sekunden.
/// `None`, wenn die Zahl der Zeilen nicht `count` ist, `n` nicht 0, 1, 2, … zählt oder ein Wert
/// fehlt oder unbrauchbar ist (NOPTS, NaN, unendlich, Zeitbasis <= 0).
fn parse_times(text: &str, count: usize) -> Option<Vec<f64>> {
    let mut times = Vec::with_capacity(count);
    for (i, line) in text.lines().enumerate() {
        let mut f = line.split_whitespace();
        let n: usize = f.next()?.parse().ok()?;
        let pts: i64 = f.next()?.parse().ok()?;
        let (num, den) = f.next()?.split_once('/')?;
        let (num, den): (f64, f64) = (num.parse().ok()?, den.parse().ok()?);
        let t = pts as f64 * num / den;
        if n != i || num <= 0.0 || den <= 0.0 || !t.is_finite() {
            return None;
        }
        times.push(t);
    }
    (times.len() == count).then_some(times)
}

/// Temporäre Datei für die Zeitstempel; wird beim Verwerfen gelöscht.
struct StatsFile(std::path::PathBuf);

impl StatsFile {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "oxiframe-pts-{}-{}.txt",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        Self(std::env::temp_dir().join(name))
    }
}

impl Drop for StatsFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Ergebnis eines ffmpeg-Laufs.
enum Run {
    Frames(usize),
    /// ffmpeg kennt die Zeitoptionen nicht (alte Version); es wurde kein Frame geliefert.
    UnsupportedOptions,
}

/// Welche Kette `ffmpeg` fährt und wie der Strom gelesen wird.
#[derive(Clone, Copy)]
enum Chain {
    /// Alte Kette: C-Pfad, `scale` + RGB24, PPM-Strom.
    Legacy,
    /// SIMD-Dekodierung, nur `select`, rohes yuv420p als Y4M-Strom.
    Yuv(YuvInfo),
}

/// Dekodiert `path` und ruft `on_frame` für jeden ausgewählten Frame auf.
///
/// Wie in Metas vPDQ wird jeder `N`-te native Frame genommen,
/// `N = trunc(seconds_per_hash * Bildrate)`, mindestens 1. Es gibt keine Bildratenumrechnung.
/// Welcher Weg dekodiert, entscheidet [`plan_decode`]; beide liefern byte-gleiche RGB-Frames.
///
/// Rückgabe: die Zeit in Sekunden je gelieferten Frame (Frame 0 = 0). Sie stammt aus den
/// Zeitstempeln (PTS) des Videos, siehe [`normalize_times`]. Lassen sie sich nicht auswerten,
/// gilt `Frame-Nummer / frame_rate` (mit einer Warnung auf stderr).
pub fn for_each_frame(
    path: &Path,
    frame_rate: f64,
    sampling: Sampling,
    on_frame: impl FnMut(Frame),
) -> Result<Vec<f64>> {
    let plan = plan_decode(path, sampling);
    for_each_frame_with(path, frame_rate, sampling, &plan, on_frame)
}

/// Wie [`for_each_frame`], aber mit vorgegebenem Weg (für Tests und Vergleiche).
///
/// Scheitert der YUV-Weg (ffmpeg-Fehler, wechselnde Größe oder Format mitten im Strom), läuft der
/// alte Weg von vorn; schon gelieferte Frames werden dabei nicht noch einmal geliefert (beide Wege
/// liefern dieselben Frames).
pub fn for_each_frame_with(
    path: &Path,
    frame_rate: f64,
    sampling: Sampling,
    plan: &DecodePlan,
    mut on_frame: impl FnMut(Frame),
) -> Result<Vec<f64>> {
    ensure!(
        sampling.seconds_per_hash.is_finite() && sampling.seconds_per_hash >= 0.0,
        "Sekunden pro Hash müssen >= 0 sein"
    );
    let every = ((sampling.seconds_per_hash * frame_rate) as u64).max(1);
    let (w, h) = match sampling.downsample {
        Some((w, h)) => (w.to_string(), h.to_string()),
        None => ("iw".to_owned(), "ih".to_owned()),
    };
    // Alte Kette: ein einziger `scale`-Schritt wandelt (und skaliert ggf.) nach RGB24, wie Metas
    // `sws_scale`. Gegen Metas Referenz-Hashes gemessen: `lanczos` trifft die skalierten Referenzen
    // bit-genau (`area` weicht dort bis zu 28 Bit ab); ohne Skalierung ist das Ergebnis dasselbe
    // wie mit `area`.
    let legacy_filter =
        format!("select='not(mod(n,{every}))',scale={w}:{h}:flags=lanczos,format=rgb24");
    let legacy = Chain::Legacy;

    let stats = StatsFile::new();
    let mut delivered = 0usize;
    let mut result = None;
    if let DecodePlan::Yuv(info) = plan {
        let select = format!("select='not(mod(n,{every}))'");
        let attempt = run_ffmpeg(
            path,
            Chain::Yuv(*info),
            &select,
            every,
            Some(&stats),
            &mut |frame| {
                delivered += 1;
                on_frame(frame);
            },
        );
        if let Ok(Run::Frames(count)) = attempt {
            result = Some((count, true));
        }
    }
    let result = match result {
        Some(done) => done,
        None => {
            // Alter Weg; die ersten `delivered` Frames hat der YUV-Weg schon geliefert.
            let mut skip = delivered;
            let mut deliver = |frame: Frame| {
                if skip > 0 {
                    skip -= 1;
                } else {
                    on_frame(frame);
                }
            };
            let first = run_ffmpeg(
                path,
                legacy,
                &legacy_filter,
                every,
                Some(&stats),
                &mut deliver,
            )?;
            match first {
                Run::Frames(count) => (count, true),
                Run::UnsupportedOptions => {
                    match run_ffmpeg(path, legacy, &legacy_filter, every, None, &mut deliver)? {
                        Run::Frames(count) => (count, false),
                        Run::UnsupportedOptions => bail!("ffmpeg lehnt die Optionen ab"),
                    }
                }
            }
        }
    };
    let (count, from_stats) = result;

    let by_rate = || -> Vec<f64> {
        (0..count as u64)
            .map(|i| (i * every) as f64 / frame_rate)
            .collect()
    };
    if !from_stats {
        eprintln!(
            "Warnung: ffmpeg liefert keine Zeitstempel, Zeit = Frame/Bildrate ({})",
            path.display()
        );
        return Ok(by_rate());
    }
    let step = every as f64 / frame_rate;
    let raw = std::fs::read_to_string(&stats.0)
        .ok()
        .and_then(|text| parse_times(&text, count));
    let Some(raw) = raw else {
        eprintln!(
            "Warnung: Zeitstempel unbrauchbar, Zeit = Frame/Bildrate ({})",
            path.display()
        );
        return Ok(by_rate());
    };
    let (times, repairs) = normalize_times(&raw, step);
    if repairs as f64 > MAX_REPAIR_SHARE * count.saturating_sub(1) as f64 {
        eprintln!(
            "Warnung: {repairs} von {} Zeitschritten unplausibel, Zeit = Frame/Bildrate ({})",
            count - 1,
            path.display()
        );
        return Ok(by_rate());
    }
    Ok(times)
}

/// Ein ffmpeg-Lauf. Mit `stats` schreibt ffmpeg zusätzlich Zeitstempel je ausgegebenem Frame.
fn run_ffmpeg(
    path: &Path,
    chain: Chain,
    filter: &str,
    every: u64,
    stats: Option<&StatsFile>,
    on_frame: &mut impl FnMut(Frame),
) -> Result<Run> {
    // `file:` verhindert, dass ffmpeg den Pfad als Protokoll oder URL deutet.
    let mut input = OsString::from("file:");
    input.push(path);

    let mut command = Command::new("ffmpeg");
    command.args(["-v", "error", "-nostdin"]);
    if matches!(chain, Chain::Legacy) {
        // `-cpuflags 0`: reiner C-Pfad in swscale. Die SIMD-Pfade runden anders, die Hashes wären
        // dann vom Prozessor abhängig und stimmen nicht mit Metas Referenz überein.
        command.args(["-cpuflags", "0"]);
    }
    command
        .arg("-i")
        .arg(input)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"]);
    if matches!(chain, Chain::Yuv(_)) {
        // Kein automatisch eingefügter `scale` (SIMD!) bei wechselnder Größe mitten im Strom:
        // die Frames behalten dann ihre Größe und der Y4M-Leser merkt den Wechsel.
        command.arg("-noautoscale");
    }
    if let Some(stats) = stats {
        // Zeit je ausgegebenem Frame als Bruch pts * tb; `-enc_time_base -1` nimmt die Zeitbasis
        // des Filterausgangs statt 1/Bildrate (sonst würde auf 1/fps gerundet). Der Bildstrom ist
        // dadurch unverändert.
        let mut file = OsString::from("file:");
        file.push(&stats.0);
        command
            .args(["-enc_time_base", "-1", "-stats_enc_pre"])
            .arg(file)
            .args(["-stats_enc_pre_fmt", "{n} {pts} {tb}"]);
    }
    command.args(["-vf"]).arg(filter);
    match chain {
        Chain::Legacy => command.args(["-f", "image2pipe", "-c:v", "ppm", "-"]),
        Chain::Yuv(_) => command.args(["-f", "yuv4mpegpipe", "-"]),
    };
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("ffmpeg konnte nicht gestartet werden (installiert und im PATH?)")?;

    // stderr nebenher lesen (kein Stau); die Meldungen werden am Ende weitergereicht.
    let mut stderr = child.stderr.take().context("kein stderr von ffmpeg")?;
    let stderr_reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stderr.by_ref().take(1 << 20).read_to_end(&mut text);
        // Rest verwerfen, damit ffmpeg nie an einer vollen Leitung hängt.
        let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        String::from_utf8_lossy(&text).into_owned()
    });

    let mut stdout = BufReader::with_capacity(
        1 << 20,
        child.stdout.take().context("kein stdout von ffmpeg")?,
    );
    let mut index = 0u64;
    let read = (|| -> Result<()> {
        let mut next: Box<dyn FnMut() -> Result<Option<RgbImage>> + '_> = match chain {
            Chain::Legacy => Box::new(|| read_ppm(&mut stdout)),
            Chain::Yuv(info) => {
                let mut reader = Y4mReader::new(&mut stdout, info)?;
                Box::new(move || reader.next_frame())
            }
        };
        while let Some(image) = next()? {
            on_frame(Frame {
                number: index * every,
                image,
            });
            index += 1;
        }
        Ok(())
    })();

    if read.is_err() {
        // Prozess kann schon beendet sein; der Lesefehler ist die wichtigere Meldung.
        let _ = child.kill();
    }
    let status = child.wait()?;
    let messages = stderr_reader.join().unwrap_or_default();
    let unsupported = stats.is_some()
        && index == 0
        && !status.success()
        && (messages.contains("Unrecognized option") || messages.contains("Option not found"));
    if unsupported {
        return Ok(Run::UnsupportedOptions);
    }
    // Der YUV-Weg ist nur ein Versuch; der alte Weg meldet dieselben Probleme noch einmal.
    if matches!(chain, Chain::Legacy) {
        eprint!("{messages}");
    }
    read?;
    if !status.success() {
        bail!(
            "ffmpeg ist fehlgeschlagen ({status}) für {}",
            path.display()
        );
    }
    Ok(Run::Frames(index as usize))
}

/// Liest rohes yuv420p aus einem Y4M-Strom und rechnet jeden Frame nach RGB24 um.
struct Y4mReader<'a, R: BufRead> {
    reader: &'a mut R,
    width: usize,
    height: usize,
    convert: YuvToRgb,
    yuv: Vec<u8>,
}

impl<'a, R: BufRead> Y4mReader<'a, R> {
    /// Liest und prüft den Kopf (`YUV4MPEG2 W.. H.. .. C420..`): Größe und 4:2:0 8 Bit müssen
    /// zur ffprobe-Auskunft passen.
    fn new(reader: &'a mut R, info: YuvInfo) -> Result<Self> {
        let header = read_line(reader)?.context("leerer Y4M-Strom")?;
        let mut tokens = header.split(' ');
        ensure!(tokens.next() == Some("YUV4MPEG2"), "kein Y4M-Strom");
        let (mut w, mut h, mut chroma) = (None, None, "420jpeg");
        for token in tokens {
            match token.split_at_checked(1) {
                Some(("W", v)) => w = v.parse::<u32>().ok(),
                Some(("H", v)) => h = v.parse::<u32>().ok(),
                Some(("C", v)) => chroma = v,
                _ => {}
            }
        }
        ensure!(
            (w, h) == (Some(info.width), Some(info.height)),
            "Y4M-Größe weicht von ffprobe ab"
        );
        ensure!(
            matches!(chroma, "420" | "420jpeg" | "420mpeg2" | "420paldv"),
            "Y4M-Format {chroma} ist nicht yuv420p"
        );
        let (width, height) = (info.width as usize, info.height as usize);
        Ok(Self {
            reader,
            width,
            height,
            convert: YuvToRgb::new(info.matrix, info.full_range),
            yuv: vec![0; width * height * 3 / 2],
        })
    }

    /// Nächster Frame; `None` am Ende des Stroms. Ein ungültiger Rahmen (z. B. nach einem
    /// Größenwechsel im Video) ist ein Fehler.
    fn next_frame(&mut self) -> Result<Option<RgbImage>> {
        let Some(marker) = read_line(self.reader)? else {
            return Ok(None);
        };
        ensure!(
            marker == "FRAME" || marker.starts_with("FRAME "),
            "Y4M-Frame fehlt (Größen- oder Formatwechsel im Video?)"
        );
        self.reader
            .read_exact(&mut self.yuv)
            .context("Frame abgeschnitten")?;
        let mut rgb = vec![0; self.width * self.height * 3];
        self.convert
            .convert(self.width, self.height, &self.yuv, &mut rgb)?;
        Ok(RgbImage::from_raw(
            self.width as u32,
            self.height as u32,
            rgb,
        ))
    }
}

/// Liest eine Textzeile (höchstens 1 KiB, ohne `\n`); `None` am Ende des Stroms.
fn read_line(reader: &mut impl BufRead) -> Result<Option<String>> {
    if reader.fill_buf()?.is_empty() {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    reader.by_ref().take(1024).read_until(b'\n', &mut bytes)?;
    ensure!(bytes.pop() == Some(b'\n'), "unvollständige Y4M-Zeile");
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Liest ein PPM-Bild (P6, 8 Bit). `None` am Ende des Stroms.
fn read_ppm(reader: &mut impl BufRead) -> Result<Option<RgbImage>> {
    if reader.fill_buf()?.is_empty() {
        return Ok(None);
    }
    let mut line = || -> Result<String> {
        let mut s = String::new();
        reader.by_ref().take(64).read_line(&mut s)?;
        ensure!(s.ends_with('\n'), "unvollständiger PPM-Header");
        Ok(s.trim().to_owned())
    };

    ensure!(line()? == "P6", "unerwartetes Frame-Format");
    let size = line()?;
    let (w, h) = size.split_once(' ').context("PPM-Größe fehlt")?;
    let (w, h): (u32, u32) = (w.parse()?, h.parse()?);
    ensure!(w <= MAX_DIM && h <= MAX_DIM, "Frame zu groß: {w}x{h}");
    ensure!(line()? == "255", "nur 8-Bit-PPM wird unterstützt");

    let mut data = vec![0; w as usize * h as usize * 3];
    reader
        .read_exact(&mut data)
        .context("Frame abgeschnitten")?;
    Ok(RgbImage::from_raw(w, h, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_consecutive_frames() {
        let mut stream = Vec::new();
        for value in [10u8, 20] {
            stream.extend_from_slice(b"P6\n2 1\n255\n");
            stream.extend_from_slice(&[value; 6]);
        }
        let mut reader = &stream[..];
        assert_eq!(
            read_ppm(&mut reader).unwrap().unwrap().get_pixel(1, 0).0,
            [10; 3]
        );
        assert_eq!(
            read_ppm(&mut reader).unwrap().unwrap().get_pixel(0, 0).0,
            [20; 3]
        );
        assert!(read_ppm(&mut reader).unwrap().is_none());
    }

    #[test]
    fn frame_rate_parsing() {
        // Feste Reihenfolge der ffprobe-Ausgabe: r_frame_rate, avg_frame_rate.
        assert!((parse_frame_rate("25/1,74250/2999\n").unwrap() - 24.7583).abs() < 1e-3);
        assert_eq!(parse_frame_rate("25/1,25/1"), Some(25.0));
        assert_eq!(parse_frame_rate("25/1,75/2"), Some(37.5));
        // avg unbekannt: r.
        assert_eq!(parse_frame_rate("25/1,0/0"), Some(25.0));
        assert_eq!(parse_frame_rate("25/1,"), Some(25.0));
        // AVI mit B-Frames: avg unplausibel hoch.
        assert_eq!(parse_frame_rate("25/1,600/1"), Some(25.0));
        // nur avg gültig
        assert_eq!(parse_frame_rate("0/0,30/1"), Some(30.0));
        assert_eq!(parse_frame_rate("0/0,0/0"), None);
        assert_eq!(parse_frame_rate(""), None);
    }

    #[test]
    fn normal_times_start_at_zero() {
        let (t, repairs) = normalize_times(&[0.0, 1.0, 2.0, 3.0], 1.0);
        assert_eq!((t, repairs), (vec![0.0, 1.0, 2.0, 3.0], 0));
        // Startoffset (und unregelmäßige Abstände) bleiben erhalten, nur Frame 0 wird 0.
        let (t, repairs) = normalize_times(&[100.5, 101.5, 103.0], 1.0);
        assert_eq!((t, repairs), (vec![0.0, 1.0, 2.5], 0));
        assert_eq!(normalize_times(&[], 1.0), (Vec::new(), 0));
        assert_eq!(normalize_times(&[7.0], 1.0), (vec![0.0], 0));
    }

    #[test]
    fn stall_backjump_and_jump_are_repaired() {
        // Stillstand: gleiche Zeit zweimal.
        let (t, r) = normalize_times(&[0.0, 1.0, 1.0, 2.0], 1.0);
        assert_eq!((t, r), (vec![0.0, 1.0, 2.0, 3.0], 1));
        // Rücksprung um 100 s: danach geht es mit den echten Abständen weiter.
        let (t, r) = normalize_times(&[0.0, 1.0, 2.0, -98.0, -96.5], 1.0);
        assert_eq!((t, r), (vec![0.0, 1.0, 2.0, 3.0, 4.5], 1));
        // Sprung vorwärts um 3600 s.
        let (t, r) = normalize_times(&[0.0, 1.0, 3601.0, 3602.0], 1.0);
        assert_eq!((t, r), (vec![0.0, 1.0, 2.0, 3.0], 1));
        // Wiederholung der Zeit nach einem Rücksprung auf vorher Gesehenes.
        let (t, r) = normalize_times(&[0.0, 1.0, 2.0, 1.0, 2.0], 1.0);
        assert_eq!(r, 1);
        assert!(t.windows(2).all(|w| w[1] > w[0]));
    }

    #[test]
    fn jump_limit_scales_with_step() {
        // Schritt 10 s: Grenze 200 s, 150 s sind erlaubt, 250 s nicht.
        assert_eq!(normalize_times(&[0.0, 150.0], 10.0), (vec![0.0, 150.0], 0));
        assert_eq!(normalize_times(&[0.0, 250.0], 10.0), (vec![0.0, 10.0], 1));
    }

    #[test]
    fn parses_stats_lines() {
        let text = "0 0 1/12800\n1 12800 1/12800\n2 25600 1/12800\n";
        assert_eq!(parse_times(text, 3), Some(vec![0.0, 1.0, 2.0]));
        // falsche Zeilenzahl
        assert_eq!(parse_times(text, 4), None);
        assert_eq!(parse_times(text, 2), None);
        // Nummer zählt nicht 0, 1, 2
        assert_eq!(parse_times("0 0 1/25\n2 25 1/25\n", 2), None);
        // NOPTS, NaN, unbrauchbare Zeitbasis, fehlende Felder
        assert_eq!(parse_times("0 NOPTS 1/25\n", 1), None);
        assert_eq!(parse_times("0 nan 1/25\n", 1), None);
        assert_eq!(parse_times("0 5 0/0\n", 1), None);
        assert_eq!(parse_times("0 5\n", 1), None);
        assert_eq!(parse_times("", 0), Some(Vec::new()));
        assert_eq!(parse_times("", 1), None);
    }

    fn probe_of(json: &str) -> Probe {
        serde_json::from_str(json).unwrap()
    }

    /// ffprobe-Ausgabe für ein gewöhnliches H.264-Video, darin `from` durch `to` ersetzt.
    fn good(from: &str, to: &str) -> Probe {
        good_with(&[(from, to)])
    }

    fn good_with(replacements: &[(&str, &str)]) -> Probe {
        let text = r#"{"streams":[{"codec_name":"h264","pix_fmt":"yuv420p","width":640,"height":360,
            "field_order":"progressive","STREAM_EXTRA":0}],
            "frames":[{"pix_fmt":"yuv420p","width":640,"height":360,"color_range":"tv",
            "color_space":"bt709","interlaced_frame":0,"crop_top":0,"crop_bottom":0,
            "crop_left":0,"crop_right":0,"side_data_list":[{"side_data_type":"H.26[45] User Data Unregistered SEI message"}]}]}"#;
        let text = replacements
            .iter()
            .fold(text.to_owned(), |t, (from, to)| t.replace(from, to));
        probe_of(&text)
    }

    fn is_yuv(plan: &DecodePlan) -> bool {
        matches!(plan, DecodePlan::Yuv(_))
    }

    #[test]
    fn legacy_env_value() {
        use std::ffi::OsStr;
        assert!(legacy_requested(Some(OsStr::new("1"))));
        assert!(!legacy_requested(Some(OsStr::new("0"))));
        assert!(!legacy_requested(Some(OsStr::new(""))));
        assert!(!legacy_requested(None));
    }

    #[test]
    fn plan_standard_case() {
        let plan = classify(&good("x", "x"), None);
        assert_eq!(
            plan,
            DecodePlan::Yuv(YuvInfo {
                width: 640,
                height: 360,
                matrix: ColorMatrix::Bt709,
                full_range: false,
            })
        );
        // Zielgröße gleich Quellgröße ist kein Skalieren.
        assert!(is_yuv(&classify(&good("x", "x"), Some((640, 360)))));
        assert!(!is_yuv(&classify(&good("x", "x"), Some((128, 128)))));
    }

    #[test]
    fn plan_falls_back() {
        let no = |from: &str, to: &str| assert!(!is_yuv(&classify(&good(from, to), None)), "{to}");
        let yes = |from: &str, to: &str| assert!(is_yuv(&classify(&good(from, to), None)), "{to}");
        yes("x", "x");
        // Pixelformat, Codec, Größe, Farbraum, Bereich, Interlacing.
        no(r#""pix_fmt":"yuv420p""#, r#""pix_fmt":"yuv444p""#);
        no("yuv420p", "yuv420p10le");
        no("yuv420p", "yuvj420p"); // yuvj420p, aber Bereich tv
        no("h264", "mpeg4");
        no("640", "641");
        no("360", "361");
        no("bt709", "ycgco");
        no("bt709", "gbr");
        no("bt709", "bt2020c");
        no(r#""tv""#, r#""full""#);
        no("progressive", "tt");
        no(r#""interlaced_frame":0"#, r#""interlaced_frame":1"#);
        yes("progressive", "unknown");
        yes("bt709", "smpte170m");
        // yuvj420p mit Bereich pc ist yuv420p mit vollem Bereich.
        let full = good_with(&[("yuv420p", "yuvj420p"), (r#""tv""#, r#""pc""#)]);
        assert!(matches!(
            classify(&full, None),
            DecodePlan::Yuv(YuvInfo {
                full_range: true,
                ..
            })
        ));
        // Drehung, Strom-Side-Data, Beschnitt.
        no(
            r#""STREAM_EXTRA":0"#,
            r#""side_data_list":[{"side_data_type":"Display Matrix"}]"#,
        );
        no(
            r#""STREAM_EXTRA":0"#,
            r#""side_data_list":[{"side_data_type":"Mastering display metadata"}]"#,
        );
        no(r#""crop_left":0"#, r#""crop_left":2"#);
        // ohne Frame
        assert!(!is_yuv(&classify(
            &probe_of(r#"{"streams":[],"frames":[]}"#),
            None
        )));
    }

    #[test]
    fn plan_color_defaults() {
        let probe = probe_of(
            r#"{"streams":[{"codec_name":"hevc","pix_fmt":"yuv420p","width":320,"height":180}],
            "frames":[{"pix_fmt":"yuv420p","width":320,"height":180,"color_range":"pc"}]}"#,
        );
        // Fehlende Farbmatrix: BT.601 wie swscale; Bereich pc: voll.
        assert_eq!(
            classify(&probe, None),
            DecodePlan::Yuv(YuvInfo {
                width: 320,
                height: 180,
                matrix: ColorMatrix::Bt601,
                full_range: true,
            })
        );
    }

    #[test]
    fn y4m_stream_is_converted_and_checked() {
        let info = YuvInfo {
            width: 2,
            height: 2,
            matrix: ColorMatrix::Bt601,
            full_range: false,
        };
        let mut stream = b"YUV4MPEG2 W2 H2 F25:1 Ip A1:1 C420mpeg2 XYSCSS=420MPEG2\n".to_vec();
        for _ in 0..2 {
            stream.extend_from_slice(b"FRAME\n");
            stream.extend_from_slice(&[16, 16, 235, 235, 128, 128]);
        }
        let mut reader = &stream[..];
        let mut y4m = Y4mReader::new(&mut reader, info).unwrap();
        let first = y4m.next_frame().unwrap().unwrap();
        assert_eq!(first.get_pixel(0, 0).0, [0, 0, 0]);
        assert_eq!(first.get_pixel(1, 1).0, [253, 253, 253]);
        assert!(y4m.next_frame().unwrap().is_some());
        assert!(y4m.next_frame().unwrap().is_none());

        // Größe weicht ab, 10 Bit, Rahmen fehlt (Größenwechsel), abgeschnitten.
        let header = |s: &str| format!("YUV4MPEG2 {s}\n").into_bytes();
        assert!(Y4mReader::new(&mut &header("W4 H2 C420jpeg")[..], info).is_err());
        assert!(Y4mReader::new(&mut &header("W2 H2 C420p10")[..], info).is_err());
        assert!(Y4mReader::new(&mut &header("W2 H2 C444")[..], info).is_err());
        let mut bad = header("W2 H2 C420jpeg");
        bad.extend_from_slice(b"FRAME\n\x10\x10\xeb\xeb\x80\x80XRAME\n");
        let mut reader = &bad[..];
        let mut y4m = Y4mReader::new(&mut reader, info).unwrap();
        assert!(y4m.next_frame().unwrap().is_some());
        assert!(y4m.next_frame().is_err());
        let mut cut = header("W2 H2 C420jpeg");
        cut.extend_from_slice(b"FRAME\nabc");
        let mut reader = &cut[..];
        let mut y4m = Y4mReader::new(&mut reader, info).unwrap();
        assert!(y4m.next_frame().is_err());
    }

    #[test]
    fn truncated_frame_is_an_error() {
        let mut reader: &[u8] = b"P6\n2 2\n255\nabc";
        assert!(read_ppm(&mut reader).is_err());
    }
}
