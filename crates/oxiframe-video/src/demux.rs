//! Gemeinsame Typen der Demuxer: ein Videostrom als Tabelle seiner Pakete (Dekodierreihenfolge).

use crate::VideoError;
use crate::source::ByteSource;

/// Paket ist ein Keyframe (MP4 `stss`, Matroska-Keyframe-Flag).
pub const KEY: u8 = 1;
/// Paket wird dekodiert, sein Bild aber nicht ausgegeben (MP4-Edit-List wie ffmpeg).
pub const DISCARD: u8 = 2;
/// MPEG-2-Keyframe ist ein Startpunkt für Teile (Sequenzkopf und I-Bild); gilt nur mit [`PROBED`].
pub const START: u8 = 4;
/// [`START`] ist schon entschieden (aus einem gespeicherten Index), der Dekoder braucht das Paket nicht zu prüfen.
pub const PROBED: u8 = 8;

/// Bruch (Zähler, Nenner).
pub type Rational = (i64, i64);

/// Ein Paket (Sample/Block) des Videostroms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    pub offset: u64,
    pub size: u32,
    /// Darstellungszeit in Einheiten von [`Track::time_base`], so wie ffmpeg sie dem Frame gibt.
    pub pts: i64,
    pub flags: u8,
}

/// Farbangaben des Containers (MP4 `colr`, Matroska `Colour`); gelten, wenn die SPS keine hat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContainerColor {
    /// `matrix_coefficients` nach ISO/IEC 23091-2 (wie in der H.264-VUI).
    pub matrix: Option<u8>,
    pub full_range: Option<bool>,
}

/// Bildcodec eines Stroms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    /// H.264 im Annex-B-Elementarstrom (MPEG-TS/M2TS): Startcodes, Parametersätze im Strom, keine `avcC`.
    H264AnnexB,
    Mpeg2,
    /// HEVC (Main/Main 10, 4:2:0); `Track::avcc` trägt den `hvcC`.
    Hevc,
}

/// Der gewählte Videostrom (erster Videostrom der Datei, wie `-map 0:v:0`).
#[derive(Debug, Clone)]
pub struct Track {
    /// `mov`, `matroska`, `mxf` oder `mpeg2es`.
    pub container: &'static str,
    /// Bildcodec; bestimmt den Dekoder der Pipeline.
    pub codec: Codec,
    /// `avcC` (AVCDecoderConfigurationRecord) bei H.264, `hvcC` bei HEVC; bei MPEG-2 leer.
    pub avcc: Vec<u8>,
    /// Zeitbasis als gekürzter Bruch (Zähler, Nenner), wie ffmpegs `time_base` des Stroms.
    pub time_base: Rational,
    /// Wie ffprobes `avg_frame_rate` (gekürzter Bruch), falls bekannt.
    pub avg_frame_rate: Option<Rational>,
    /// Wie ffprobes `r_frame_rate`, nur wenn der Demuxer ihn selbst setzt.
    pub r_frame_rate: Option<Rational>,
    pub color: ContainerColor,
    /// Bildgröße laut Container (MP4 `stsd`, Matroska `PixelWidth`/`PixelHeight`). libavcodec
    /// beschneidet rechts/unten darauf, wenn sie etwas kleiner als die der SPS ist (siehe
    /// `pipeline::output_size`).
    pub dims: Option<(u32, u32)>,
    /// Container-Beschnitt (Matroska `PixelCrop*`, MP4 `clap`), den die CLI per `crop`-Filter anwendet.
    pub crop: Option<crate::geometry::Crop>,
    /// Drehung/Spiegelung aus dem Container (MP4 Display Matrix); die CLI wendet sie nach dem Beschnitt an.
    pub transform: crate::geometry::Transform,
    /// Bytes, die jedem Paket vorangestellt werden (Matroska-Header-Stripping, `ContentCompAlgo 3`);
    /// sonst leer. `Sample::offset`/`size` beschreiben nur die gespeicherten Bytes.
    pub packet_prefix: Vec<u8>,
    pub samples: Vec<Sample>,
    /// MPEG-PS/TS: `Sample::offset` zählt im Elementarstrom, nicht in der Datei; die Abbildung
    /// dazu (siehe `pes.rs`). `None`: Offsets sind Dateioffsets.
    pub es_map: Option<std::sync::Arc<crate::pes::EsMap>>,
    /// Ticks, die vor der Zeitrechnung zu jeder PTS addiert werden: ffmpeg zieht die Startzeit der Datei ab
    /// (`ts_offset`), und `seconds` entsteht aus `(pts + shift) · Zeitbasis`; das ändert nur die letzte
    /// Gleitkommastelle der Zeiten. 0 = nicht nachgebaut.
    pub time_shift: i64,
    /// Die Flags `DISCARD`/`START` sind endgültig (aus einem gespeicherten Index): die Pipeline liest
    /// keine Paketköpfe, um sie zu bestimmen.
    pub resolved: bool,
}

/// Höchstzahl Pakete je Strom (2 h bei 240 Bilder/s); schützt vor riesigen Tabellen.
pub const MAX_SAMPLES: u64 = 2_000_000;
/// Größtes einzelnes Paket.
pub const MAX_SAMPLE_SIZE: u32 = 64 << 20;

/// Erkennt den Container am Dateianfang und liest den Videostrom (MPEG-PS/TS bis [`crate::pes::MAX_SCAN`]).
pub fn open(src: &dyn ByteSource) -> Result<Track, VideoError> {
    open_with(src, crate::pes::MAX_SCAN)
}

/// Wie [`open`]; `scan_limit` ist die größte Datei, über die MPEG-PS/TS ihren Zeitindex per Durchlauf baut.
pub fn open_with(src: &dyn ByteSource, scan_limit: u64) -> Result<Track, VideoError> {
    let mut head = [0u8; 12];
    let n = src.read_at(0, &mut head).map_err(VideoError::Io)?;
    let head = &head[..n];
    if head.len() >= 4 && head[..4] == [0x1a, 0x45, 0xdf, 0xa3] {
        return crate::mkv::open(src);
    }
    if head.len() >= 8 {
        let kind = &head[4..8];
        let known: [&[u8; 4]; 8] = [
            b"ftyp", b"moov", b"mdat", b"free", b"wide", b"skip", b"pnot", b"uuid",
        ];
        if known.iter().any(|k| &k[..] == kind) {
            return crate::mp4::open(src);
        }
    }
    if crate::mpegps::probe(src)? {
        return crate::mpegps::open_with(src, scan_limit);
    }
    if crate::mpegts::probe(src)? {
        return crate::mpegts::open_with(src, scan_limit);
    }
    if crate::mxf::probe(src)? {
        return Ok(crate::mpeg2::track_from_mxf(&crate::mxf::open(src)?));
    }
    Err(VideoError::unsupported(
        "container",
        "weder MP4/MOV, Matroska, MXF noch MPEG-PS",
    ))
}

/// Der Durchlauf über eine MPEG-PS/TS-Datei bis `limit` Bytes (Rohdaten für den gespeicherten Index,
/// [`crate::index`]). Andere Container brauchen keinen Index.
pub fn scan_es(src: &dyn ByteSource, limit: u64) -> Result<crate::pes::Scan, VideoError> {
    if crate::mpegps::probe(src)? {
        return crate::mpegps::scan(src, limit);
    }
    if crate::mpegts::probe(src)? {
        return crate::mpegts::scan(src, limit);
    }
    let mut head = [0u8; 12];
    let n = src.read_at(0, &mut head).map_err(VideoError::Io)?;
    let known = n >= 4 && head[..4] == [0x1a, 0x45, 0xdf, 0xa3]
        || n >= 8
            && matches!(
                &head[4..8],
                b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide" | b"skip" | b"pnot" | b"uuid"
            )
        || crate::mxf::probe(src)?;
    Err(if known {
        VideoError::unsupported(
            "index_not_needed",
            "MP4/MOV, Matroska und MXF lesen nur ihre Tabellen, kein Index nötig",
        )
    } else {
        VideoError::unsupported("container", "weder MPEG-PS noch MPEG-TS")
    })
}

/// Rationale Zahl kürzen und auf `max` begrenzen, Nachbau von ffmpegs `av_reduce`
/// (Kettenbruch, libavutil/rational.c). Rückgabe `None` bei Nenner 0.
pub fn av_reduce(num: i64, den: i64, max: i64) -> Option<(i64, i64)> {
    if den == 0 {
        return None;
    }
    let sign = (num < 0) ^ (den < 0);
    let (mut num, mut den) = (num.unsigned_abs() as i128, den.unsigned_abs() as i128);
    let g = gcd(num, den);
    if g != 0 {
        num /= g;
        den /= g;
    }
    let max = max as i128;
    let (mut a0n, mut a0d, mut a1n, mut a1d) = (0i128, 1i128, 1i128, 0i128);
    if num <= max && den <= max {
        a1n = num;
        a1d = den;
        den = 0;
    }
    while den != 0 {
        let x = num / den;
        let next_den = num - den * x;
        let a2n = x * a1n + a0n;
        let a2d = x * a1d + a0d;
        if a2n > max || a2d > max {
            let mut x = x;
            if a1n != 0 {
                x = (max - a0n) / a1n;
            }
            if a1d != 0 {
                x = x.min((max - a0d) / a1d);
            }
            if den * (2 * x * a1d + a0d) > num * a1d {
                a1n = x * a1n + a0n;
                a1d = x * a1d + a0d;
            }
            break;
        }
        a0n = a1n;
        a0d = a1d;
        a1n = a2n;
        a1d = a2d;
        num = den;
        den = next_den;
    }
    if a1d == 0 {
        return None;
    }
    let n = a1n as i64;
    Some((if sign { -n } else { n }, a1d as i64))
}

fn gcd(mut a: i128, mut b: i128) -> i128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// `a * b / c` mit Rundung zur nächsten Zahl (Hälfte von null weg), wie `av_rescale`.
pub fn av_rescale(a: i64, b: i64, c: i64) -> Option<i64> {
    if c <= 0 || b < 0 {
        return None;
    }
    let (a, b, c) = (a as i128, b as i128, c as i128);
    let r = if a < 0 {
        -((-a * b + c / 2) / c)
    } else {
        (a * b + c / 2) / c
    };
    i64::try_from(r).ok()
}

/// Verschiebung (in Ticks der Zeitbasis `num/den`), die ffmpeg-CLI auf jede PTS addiert, wenn die
/// Startzeit der Datei `start` (Ticks) ist: `ts_offset = -start_time` liegt in Mikrosekunden
/// (`av_rescale_q(start, tb, 1/10^6)`) und wird je Paket mit `av_rescale_q(ts_offset, 1/10^6, tb)`
/// zurückgerechnet (Rundung zur nächsten Zahl). Bei Zeitbasen, die Mikrosekunden nicht ganz
/// auflösen, kann das von `-start` um einen Tick abweichen.
pub fn start_time_shift(start: i64, time_base: Rational) -> Option<i64> {
    micros_to_shift(ticks_to_micros(start, time_base)?, time_base)
}

/// `av_rescale_q(ticks, time_base, 1/10^6)`.
pub fn ticks_to_micros(ticks: i64, time_base: Rational) -> Option<i64> {
    av_rescale(ticks, time_base.0.checked_mul(1_000_000)?, time_base.1)
}

/// Negierte Rückrechnung `-av_rescale_q(micros, 1/10^6, time_base)` (siehe [`start_time_shift`]).
pub fn micros_to_shift(micros: i64, time_base: Rational) -> Option<i64> {
    av_rescale(micros, time_base.1, time_base.0.checked_mul(1_000_000)?)?.checked_neg()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_shift_is_whole_ticks() {
        // Matroska (1/1000): Startzeit 3000 ms bleibt 3000 Ticks.
        assert_eq!(start_time_shift(3000, (1, 1000)), Some(-3000));
        // 1/12800: 38400 Ticks = 3 s = 3 000 000 µs, zurück genau 38400.
        assert_eq!(start_time_shift(38400, (1, 12800)), Some(-38400));
        // Gerundet über Mikrosekunden: 1 Tick bei 1/90000 = 11,1 µs -> 11 µs -> 0,99 Ticks -> 1.
        assert_eq!(start_time_shift(1, (1, 90000)), Some(-1));
        assert_eq!(start_time_shift(0, (1, 90000)), Some(0));
    }
    #[test]
    fn reduce_like_ffmpeg() {
        // Matroska DefaultDuration 41666667 ns: ffprobe meldet 24/1.
        assert_eq!(av_reduce(1_000_000_000, 41_666_667, 30000), Some((24, 1)));
        assert_eq!(
            av_reduce(1_000_000_000, 41_708_333, 30000),
            Some((24000, 1001))
        );
        assert_eq!(
            av_reduce(1_000_000_000, 33_366_667, 30000),
            Some((30000, 1001))
        );
        assert_eq!(
            av_reduce(30000 * 19036, 19036 * 1000, i32::MAX as i64),
            Some((30, 1))
        );
        assert_eq!(av_reduce(6, 4, 100), Some((3, 2)));
        assert_eq!(av_reduce(1, 0, 100), None);
    }

    #[test]
    fn rescale_rounds_to_nearest() {
        assert_eq!(av_rescale(10, 1, 4), Some(3));
        assert_eq!(av_rescale(3, 1, 2), Some(2));
        assert_eq!(av_rescale(-3, 1, 2), Some(-2));
    }
}
