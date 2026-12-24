//! Reine Rust-Videokette für oxiframe (ohne C, ohne ffmpeg): Container-Demux (MP4/MOV, MPEG-PS/TS (`mpegps`,
//! `mpegts`, gemeinsam `pes`),
//! Matroska, MXF) → H.264- (`rust_h264`), HEVC- (`rust_h265`, Modul `hevc`: Main/Main10 4:2:0, CTB 32 und 64) oder
//! MPEG-2-Dekodieren (`filmcraft-mpeg2v`) → YUV 4:2:0/4:2:2 (8 Bit, bei H.264 und HEVC auch 10 Bit) → RGB24 (Tabellenpfad `yuv`, allgemeiner swscale-Pfad `swscale`) → PDQ, mit derselben
//! Frame-Auswahl und denselben Zeiten wie `oxiframe hash` (siehe `docs/wasm-video.md`).
//!
//! Ergebnis: die Liste der [`FrameHash`]-Objekte, Byte für Byte wie die Ausgabe der CLI, oder ein
//! Fehler `unsupported:<Grund>` für alles, was nicht bitgleich nachgebaut ist (4:4:4, Grau und 9/12/14 Bit,
//! ungerade Größe mit Drehung oder Beschnitt, Edit-Lists mit mehreren Abschnitten, HEVC mit CTB 16, Mehrschicht oder fehlenden Referenzen …).
//!
//! Gelesen wird nur über [`ByteSource::read_at`]; die Datei liegt nie ganz im Speicher.

pub mod api;
pub mod decoder;
pub mod demux;
pub mod geometry;
pub mod h264es;
pub mod hevc;
pub mod index;
pub mod mkv;
pub mod mp4;
pub mod mpeg2;
pub mod mpegps;
pub mod mpegts;
pub mod mxf;

pub mod pes;
pub mod pipeline;
pub mod scale;
pub mod source;
pub mod swscale;
pub mod yuv;
#[cfg(target_arch = "x86_64")]
mod yuv_x86;

mod bytes;

pub use oxiframe_core::hash::FrameHash;
pub use pipeline::{
    BufferedImage, FrameSink, Mode, Options, Report, Stats, hash_track,
    hash_track_buffered_threads, hash_track_scaled, hash_track_scaled_threads,
    hash_track_with_frames, hash_track_with_frames_scaled, hash_video, hash_video_indexed,
    hash_video_indexed_scaled, hash_video_scaled,
};
pub use source::{ByteSource, SliceSource};

#[cfg(all(feature = "std-fs", any(unix, windows)))]
pub use source::FileSource;

/// Fehler der Kette. Als Text immer `<art>:<grund>`; `unsupported:` heißt „gültige Datei, aber
/// (noch) nicht bitgleich zur CLI nachgebaut“.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoError {
    /// Datei ist gültig, der Fall wird aber nicht unterstützt (Grund, Einzelheiten).
    Unsupported(String, String),
    /// Datei kaputt oder abgeschnitten.
    Invalid(String),
    /// Lesefehler der Quelle.
    Io(String),
    /// Der H.264-Strom ließ sich nicht dekodieren.
    Decode(String),
}

impl VideoError {
    pub fn unsupported(reason: &str, detail: &str) -> Self {
        Self::Unsupported(reason.to_owned(), detail.to_owned())
    }

    pub fn invalid(message: &str) -> Self {
        Self::Invalid(message.to_owned())
    }
}

impl std::fmt::Display for VideoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(reason, detail) if detail.is_empty() => {
                write!(f, "unsupported:{reason}")
            }
            Self::Unsupported(reason, detail) => write!(f, "unsupported:{reason} ({detail})"),
            Self::Invalid(m) => write!(f, "invalid:{m}"),
            Self::Io(m) => write!(f, "io:{m}"),
            Self::Decode(m) => write!(f, "decode:{m}"),
        }
    }
}

impl std::error::Error for VideoError {}

/// Antwort als JSON-Text: bei Erfolg die Frame-Liste wie `oxiframe hash` (`[{"frame":…}, …]`),
/// sonst `{"err":"<art>:<grund>"}`.
pub fn to_json(result: &Result<Vec<FrameHash>, VideoError>) -> String {
    match result {
        Ok(frames) => serde_json::to_string(frames)
            .unwrap_or_else(|e| serde_json::json!({ "err": format!("json:{e}") }).to_string()),
        Err(e) => serde_json::json!({ "err": e.to_string() }).to_string(),
    }
}

// Zusicherung zur Übersetzungszeit: Diese Typen sind reine Daten und dürfen zwischen Threads geteilt werden
// (`&Track` für alle Teile eines Laufs, jeder Teil mit eigener `ByteSource`; siehe `pipeline::hash_track_with_frames`
// und `tests/parallel_parts.rs`). Nicht `Sync` und absichtlich je Lauf/Thread lokal sind `CountingSource` (`Cell`)
// und `pes::MappedSource` (`RefCell`); `dyn ByteSource` trägt weder `Send` noch `Sync`.
const _: fn() = || {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<demux::Track>();
    send_sync::<demux::Sample>();
    send_sync::<demux::Codec>();
    send_sync::<pes::EsMap>();
    send_sync::<pes::Scan>();
    send_sync::<hevc::Scan>();
    send_sync::<pipeline::Options>();
    send_sync::<pipeline::Mode>();
    send_sync::<pipeline::Stats>();
    send_sync::<pipeline::Report>();
    send_sync::<FrameHash>();
    send_sync::<VideoError>();
    send_sync::<scale::ScalePlan>();
    send_sync::<yuv::YuvToRgb>();
    send_sync::<swscale::GeneralPlan>();
    send_sync::<geometry::Crop>();
    send_sync::<geometry::Transform>();
    send_sync::<SliceSource<'static>>();
    #[cfg(all(feature = "std-fs", any(unix, windows)))]
    send_sync::<FileSource>();
};
