//! KOPIE des alten `src/ingest.rs` (Stand 298ac96): Frames über einen `ffmpeg`-Unterprozess dekodieren.
//!
//! Dies ist die Referenz, gegen die die Tests die reine Rust-Videokette messen. Die Frames kommen als
//! PPM-Strom über stdout; jeder Frame trägt seine Größe selbst.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, bail, ensure};
use image::RgbImage;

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

/// Dekodiert `path` und ruft `on_frame` für jeden ausgewählten Frame auf.
///
/// Wie in Metas vPDQ wird jeder `N`-te native Frame genommen,
/// `N = trunc(seconds_per_hash * Bildrate)`, mindestens 1. Es gibt keine Bildratenumrechnung.
/// Die Hashes sind plattformunabhängig (swscale im C-Pfad), dafür ist das Dekodieren langsamer.
///
/// Rückgabe: die Zeit in Sekunden je gelieferten Frame (Frame 0 = 0). Sie stammt aus den
/// Zeitstempeln (PTS) des Videos, siehe [`normalize_times`]. Lassen sie sich nicht auswerten,
/// gilt `Frame-Nummer / frame_rate` (mit einer Warnung auf stderr).
pub fn for_each_frame(
    path: &Path,
    frame_rate: f64,
    sampling: Sampling,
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
    // Ein einziger `scale`-Schritt wandelt (und skaliert ggf.) nach RGB24, wie Metas `sws_scale`.
    // Gegen Metas Referenz-Hashes gemessen: `lanczos` trifft die skalierten Referenzen bit-genau
    // (`area` weicht dort bis zu 28 Bit ab); ohne Skalierung ist das Ergebnis dasselbe wie mit `area`.
    let filter = format!("select='not(mod(n,{every}))',scale={w}:{h}:flags=lanczos,format=rgb24");

    let stats = StatsFile::new();
    let (count, from_stats) = match run_ffmpeg(path, &filter, every, Some(&stats), &mut on_frame)? {
        Run::Frames(count) => (count, true),
        Run::UnsupportedOptions => match run_ffmpeg(path, &filter, every, None, &mut on_frame)? {
            Run::Frames(count) => (count, false),
            Run::UnsupportedOptions => bail!("ffmpeg lehnt die Optionen ab"),
        },
    };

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
    filter: &str,
    every: u64,
    stats: Option<&StatsFile>,
    on_frame: &mut impl FnMut(Frame),
) -> Result<Run> {
    // `file:` verhindert, dass ffmpeg den Pfad als Protokoll oder URL deutet.
    let mut input = OsString::from("file:");
    input.push(path);

    let mut command = Command::new("ffmpeg");
    // `-cpuflags 0`: reiner C-Pfad in swscale. Die SIMD-Pfade runden anders, die Hashes wären
    // dann vom Prozessor abhängig und stimmen nicht mit Metas Referenz überein.
    command
        .args(["-v", "error", "-nostdin", "-cpuflags", "0", "-i"])
        .arg(input)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"]);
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
    let mut child = command
        .args(["-vf"])
        .arg(filter)
        .args(["-f", "image2pipe", "-c:v", "ppm", "-"])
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

    let mut stdout = BufReader::new(child.stdout.take().context("kein stdout von ffmpeg")?);
    let mut index = 0u64;
    let read = (|| -> Result<()> {
        while let Some(image) = read_ppm(&mut stdout)? {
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
    eprint!("{messages}");
    read?;
    if !status.success() {
        bail!(
            "ffmpeg ist fehlgeschlagen ({status}) für {}",
            path.display()
        );
    }
    Ok(Run::Frames(index as usize))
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

    #[test]
    fn truncated_frame_is_an_error() {
        let mut reader: &[u8] = b"P6\n2 2\n255\nabc";
        assert!(read_ppm(&mut reader).is_err());
    }
}
