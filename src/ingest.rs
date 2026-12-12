//! Frames über einen `ffmpeg`-Unterprozess dekodieren.
//!
//! Die Frames kommen als PPM-Strom über stdout; jeder Frame trägt seine Größe
//! selbst, ein vorheriger `ffprobe`-Aufruf ist daher nicht nötig.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use pdqhash::image::RgbImage;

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

/// Mittlere Bildrate des ersten Videostreams (wie `avg_frame_rate`, ersatzweise `r_frame_rate`).
pub fn frame_rate(path: &Path) -> Result<f64> {
    let mut input = OsString::from("file:");
    input.push(path);
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=avg_frame_rate,r_frame_rate"])
        .args(["-of", "csv=p=0", "-i"])
        .arg(input)
        .output()
        .context("ffprobe konnte nicht gestartet werden (installiert und im PATH?)")?;
    ensure!(
        out.status.success(),
        "ffprobe ist fehlgeschlagen für {}",
        path.display()
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let rate = |field: &str| -> Option<f64> {
        let (n, d) = field.trim().split_once('/')?;
        let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
        (n > 0.0 && d > 0.0).then(|| n / d)
    };
    // Ausgabe: "avg,r" in einer Zeile.
    let mut fields = text.trim().split(',');
    let (avg, r) = (fields.next().unwrap_or(""), fields.next().unwrap_or(""));
    rate(avg)
        .or_else(|| rate(r))
        .with_context(|| format!("keine Bildrate erkannt für {}", path.display()))
}

/// Dekodiert `path` und ruft `on_frame` für jeden ausgewählten Frame auf.
///
/// Wie in Metas vPDQ wird jeder `N`-te native Frame genommen,
/// `N = trunc(seconds_per_hash * Bildrate)`, mindestens 1. Es gibt keine Bildratenumrechnung.
/// Die Hashes sind plattformunabhängig (swscale im C-Pfad), dafür ist das Dekodieren langsamer.
pub fn for_each_frame(
    path: &Path,
    frame_rate: f64,
    sampling: Sampling,
    mut on_frame: impl FnMut(Frame),
) -> Result<()> {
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

    // `file:` verhindert, dass ffmpeg den Pfad als Protokoll oder URL deutet.
    let mut input = OsString::from("file:");
    input.push(path);

    let mut child = Command::new("ffmpeg")
        // `-cpuflags 0`: reiner C-Pfad in swscale. Die SIMD-Pfade runden anders, die Hashes wären
        // dann vom Prozessor abhängig und stimmen nicht mit Metas Referenz überein.
        .args(["-v", "error", "-nostdin", "-cpuflags", "0", "-i"])
        .arg(input)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough", "-vf"])
        .arg(filter)
        .args(["-f", "image2pipe", "-c:v", "ppm", "-"])
        .stdout(Stdio::piped())
        .spawn()
        .context("ffmpeg konnte nicht gestartet werden (installiert und im PATH?)")?;

    let mut stdout = BufReader::new(child.stdout.take().context("kein stdout von ffmpeg")?);
    let read = (|| -> Result<()> {
        let mut index = 0;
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
    read?;
    if !status.success() {
        bail!(
            "ffmpeg ist fehlgeschlagen ({status}) für {}",
            path.display()
        );
    }
    Ok(())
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
    fn truncated_frame_is_an_error() {
        let mut reader: &[u8] = b"P6\n2 2\n255\nabc";
        assert!(read_ppm(&mut reader).is_err());
    }
}
