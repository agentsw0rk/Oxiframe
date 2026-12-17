//! Frames, Zeiten und PDQ-Hashes aus einer Videodatei, mit der reinen Rust-Kette `oxiframe-video`
//! (kein `ffmpeg`, kein `ffprobe`, auch nicht als Rückfall).
//!
//! Die Kette demuxt, dekodiert, skaliert (ffmpegs Lanczos bitgleich nachgebaut) und hasht; hier wird nur die
//! Datei geöffnet, der Lauf einkernig (`Mode::Full`, kein `part`) gestartet und der Fehler benannt. Was die
//! Kette ablehnt (`unsupported:<grund>`), ist nicht hashbar und endet mit [`VideoRejected`]. Der alte
//! ffmpeg-Pfad lebt unverändert im Dev-Crate `crates/oxiframe-ffmpeg-ref`.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use image::RgbImage;
use oxiframe_core::hash::FrameHash;
use oxiframe_video::{
    FileSource, Mode, Options, Stats, VideoError, demux, hash_track_scaled,
    hash_track_with_frames_scaled,
};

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

/// Wie dekodiert wird. Genutzt wird bisher nur `threads == 1` (einkernig); mehr Threads kommen später.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decode {
    pub threads: usize,
}

impl Default for Decode {
    fn default() -> Self {
        Self { threads: 1 }
    }
}

/// Ein dekodierter Frame mit seiner Nummer im Originalvideo.
pub struct Frame {
    pub number: u64,
    pub image: RgbImage,
}

/// Ergebnis eines Laufs.
pub struct Ingested {
    /// Zeit in Sekunden je gewähltem Frame (Frame 0 = 0), in der Reihenfolge der Aufrufe von `on_frame`.
    pub times: Vec<f64>,
    /// PDQ-Hash, Qualität, Nummer und Zeit je gewähltem Frame (bei `downsample` auf dem skalierten Bild).
    pub hashes: Vec<FrameHash>,
    pub stats: Stats,
}

/// Art der Ablehnung (Präfix des Grundes in der Meldung).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectKind {
    /// Gültige Datei, die die Kette nicht bitgleich verarbeiten kann (Exit-Code 3).
    Unsupported,
    /// Datei defekt oder abgeschnitten.
    Invalid,
    /// Der Strom ließ sich nicht dekodieren (auch eine Panik in der Kette).
    Decode,
    /// Lesefehler der Datei.
    Io,
}

impl RejectKind {
    fn tag(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Invalid => "invalid",
            Self::Decode => "decode",
            Self::Io => "io",
        }
    }
}

/// Fehler, wenn die Kette ein Video nicht verarbeitet. Der Grund steht wörtlich im Text
/// (`<art>:<grund>`), damit man danach suchen und zählen kann.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoRejected {
    pub path: PathBuf,
    pub kind: RejectKind,
    pub reason: String,
    pub detail: String,
}

impl VideoRejected {
    fn new(path: &Path, error: VideoError) -> Self {
        let (kind, reason, detail) = match error {
            VideoError::Unsupported(reason, detail) => (RejectKind::Unsupported, reason, detail),
            VideoError::Invalid(m) => (RejectKind::Invalid, m, String::new()),
            VideoError::Io(m) => (RejectKind::Io, m, String::new()),
            VideoError::Decode(m) => (RejectKind::Decode, m, String::new()),
        };
        Self {
            path: path.to_owned(),
            kind,
            reason,
            detail,
        }
    }

    /// `<art>:<grund>`, z. B. `unsupported:codec` (für Zusammenfassungen).
    pub fn code(&self) -> String {
        format!("{}:{}", self.kind.tag(), self.reason)
    }
}

impl fmt::Display for VideoRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lead = match self.kind {
            RejectKind::Unsupported => "Video nicht unterstützt",
            RejectKind::Invalid => "Video defekt oder abgeschnitten",
            RejectKind::Decode => "Dekodierfehler",
            RejectKind::Io => "Lesefehler",
        };
        write!(f, "{lead}: {}: {}", self.path.display(), self.code())?;
        if !self.detail.is_empty() {
            write!(f, " ({})", self.detail)?;
        }
        Ok(())
    }
}

impl std::error::Error for VideoRejected {}

/// Der Grund (`<art>:<grund>`), wenn `error` eine [`VideoRejected`] enthält.
pub fn reject_code(error: &anyhow::Error) -> Option<String> {
    error
        .downcast_ref::<VideoRejected>()
        .map(VideoRejected::code)
}

/// Ein einkerniger Lauf der Kette über die ganze Datei.
fn run_chain(
    path: &Path,
    sampling: Sampling,
    on_frame: Option<&mut dyn FnMut(Frame)>,
) -> Result<oxiframe_video::Report, VideoError> {
    let src = FileSource::open(path)?;
    // Keine Größengrenze: nativ ist der Durchlauf über PS/TS bezahlbar (die 256-MiB-Grenze schützt nur WASM).
    let track = demux::open_with(&src, u64::MAX)?;
    let options = Options {
        seconds_per_hash: sampling.seconds_per_hash,
        mode: Mode::Full,
        part: None,
    };
    match on_frame {
        None => hash_track_scaled(&src, &track, &options, sampling.downsample),
        Some(on_frame) => hash_track_with_frames_scaled(
            &src,
            &track,
            &options,
            sampling.downsample,
            &mut |number, w, h, rgb| {
                if let Some(image) = RgbImage::from_raw(w, h, rgb.to_vec()) {
                    on_frame(Frame { number, image });
                }
            },
        ),
    }
}

/// Dekodiert `path` und ruft `on_frame` für jeden gewählten Frame in aufsteigender Nummer auf (bei `downsample`
/// skaliert). `None`: nur Hashes, ohne RGB-Kopie (schneller Pfad).
///
/// Wie in Metas vPDQ wird jeder `N`-te Frame genommen, `N = trunc(seconds_per_hash * Bildrate)`, mindestens 1.
/// Die Zeit stammt aus den Zeitstempeln (PTS) des Containers (Frame 0 = 0). Bei unplausiblen Zeiten
/// (mehr als 10 % Reparaturen) gilt `Frame-Nummer / Bildrate`, mit einer Warnung auf stderr.
///
/// Fehler: [`VideoRejected`] (in `anyhow`), auch bei einer Panik in der Kette (`decode:panic`). Bei einem Fehler
/// kann `on_frame` schon für frühere Frames aufgerufen worden sein.
pub fn for_each_frame(
    path: &Path,
    sampling: Sampling,
    decode: Decode,
    on_frame: Option<&mut dyn FnMut(Frame)>,
) -> Result<Ingested> {
    ensure!(
        sampling.seconds_per_hash.is_finite() && sampling.seconds_per_hash >= 0.0,
        "Sekunden pro Hash müssen >= 0 sein"
    );
    ensure!(decode.threads >= 1, "mindestens ein Thread nötig");
    // Einkernig; `decode.threads > 1` ist für die parallelen Teile vorgesehen und wirkt noch nicht.
    let result = catch_unwind(AssertUnwindSafe(|| run_chain(path, sampling, on_frame)))
        .unwrap_or_else(|_| Err(VideoError::Decode("panic".to_owned())));
    let report = result.map_err(|e| VideoRejected::new(path, e))?;
    if let Some(warning) = &report.stats.time_warning {
        eprintln!("Warnung: {warning} ({})", path.display());
    }
    Ok(Ingested {
        times: report.frames.iter().map(|f| f.seconds).collect(),
        hashes: report.frames,
        stats: report.stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/clips")
            .join(name)
    }

    #[test]
    fn rejection_text_names_the_reason() {
        let e = VideoRejected::new(Path::new("a.ts"), VideoError::unsupported("codec", "hevc"));
        assert_eq!(
            e.to_string(),
            "Video nicht unterstützt: a.ts: unsupported:codec (hevc)"
        );
        let e = VideoRejected::new(Path::new("a.mp4"), VideoError::unsupported("size", ""));
        assert_eq!(
            e.to_string(),
            "Video nicht unterstützt: a.mp4: unsupported:size"
        );
        let e = VideoRejected::new(Path::new("b"), VideoError::invalid("truncated"));
        assert_eq!(
            e.to_string(),
            "Video defekt oder abgeschnitten: b: invalid:truncated"
        );
        let e = VideoRejected::new(Path::new("c"), VideoError::Decode("x".into()));
        assert_eq!(e.to_string(), "Dekodierfehler: c: decode:x");
        let e = VideoRejected::new(Path::new("d"), VideoError::Io("kaputt".into()));
        assert_eq!(e.to_string(), "Lesefehler: d: io:kaputt");
    }

    #[test]
    fn reject_code_finds_the_error_through_context() {
        use anyhow::Context;
        let e = VideoRejected::new(Path::new("a"), VideoError::unsupported("codec", ""));
        let e = Err::<(), _>(e).context("außen").unwrap_err();
        assert_eq!(reject_code(&e).as_deref(), Some("unsupported:codec"));
        assert_eq!(reject_code(&anyhow::anyhow!("anders")), None);
    }

    #[test]
    fn hashes_equal_the_frames_and_times_of_the_sink_run() {
        let sampling = Sampling {
            seconds_per_hash: 1.0,
            downsample: Some((64, 64)),
        };
        let path = clip("h264_b3.mp4");
        let fast = for_each_frame(&path, sampling, Decode::default(), None).unwrap();
        let mut numbers = Vec::new();
        let full = for_each_frame(
            &path,
            sampling,
            Decode::default(),
            Some(&mut |f: Frame| {
                assert_eq!(f.image.dimensions(), (64, 64));
                numbers.push(f.number);
            }),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&fast.hashes).unwrap(),
            serde_json::to_string(&full.hashes).unwrap()
        );
        assert_eq!(fast.times, full.times);
        assert_eq!(
            numbers,
            fast.hashes.iter().map(|h| h.frame).collect::<Vec<_>>()
        );
    }

    #[test]
    fn unsupported_clip_is_rejected_by_name() {
        let e = for_each_frame(
            &clip("reject_hevc.ts"),
            Sampling::default(),
            Decode::default(),
            None,
        )
        .err()
        .expect("abgelehnt");
        let r = e.downcast_ref::<VideoRejected>().unwrap();
        assert_eq!(r.kind, RejectKind::Unsupported);
        assert_eq!(r.reason, "codec");
    }

    #[test]
    fn missing_file_is_an_io_error() {
        let e = for_each_frame(
            Path::new("/nicht/da.mp4"),
            Sampling::default(),
            Decode::default(),
            None,
        )
        .err()
        .expect("Fehler");
        assert_eq!(
            e.downcast_ref::<VideoRejected>().unwrap().kind,
            RejectKind::Io
        );
    }
}
