//! Schlanker Matroska/WebM-Demuxer: liest `Info`, `Tracks` und die Kopfzeilen aller Blöcke des
//! ersten Videostroms (die Nutzdaten nicht), daraus die Pakettabelle. Zeiten wie ffmpegs
//! `matroskadec`: `pts = Cluster-Zeit + Block-Zeit` in Einheiten von `TimestampScale` ns,
//! Zeitbasis `TimestampScale / 10^9`, `avg_frame_rate` aus `DefaultDuration`
//! (`av_reduce(10^9, DefaultDuration, 30000)`).
//!
//! Nicht unterstützt (Fehler `unsupported:…`): Lacing im Videostrom, `ContentEncoding`
//! (Kompression, Verschlüsselung), `TrackTimestampScale ≠ 1`, fehlende `DefaultDuration`,
//! andere Codecs als `V_MPEG4/ISO/AVC` und `V_MPEG2` (dort ohne Beschnitt und Header-Stripping).
//! `PixelCrop*` ergibt `Track::crop` (ffmpeg beschneidet per `crop`-Filter).

use crate::VideoError;
use crate::demux::{
    Codec, ContainerColor, KEY, MAX_SAMPLE_SIZE, MAX_SAMPLES, Sample, Track, av_reduce,
    start_time_shift,
};
use crate::geometry::Crop;
use crate::source::ByteSource;

const EBML: u32 = 0x1A45_DFA3;
const DOC_TYPE: u32 = 0x4282;
const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const CODEC_ID: u32 = 0x86;
const CODEC_PRIVATE: u32 = 0x63A2;
const DEFAULT_DURATION: u32 = 0x23_E383;
const TRACK_TIMESTAMP_SCALE: u32 = 0x23_314F;
const CONTENT_ENCODINGS: u32 = 0x6D80;
const CONTENT_ENCODING: u32 = 0x6240;
const CONTENT_ENCODING_SCOPE: u32 = 0x5032;
const CONTENT_ENCODING_TYPE: u32 = 0x5033;
const CONTENT_COMPRESSION: u32 = 0x5034;
const CONTENT_COMP_ALGO: u32 = 0x4254;
const CONTENT_COMP_SETTINGS: u32 = 0x4255;
const VIDEO: u32 = 0xE0;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
const PIXEL_CROP_BOTTOM: u32 = 0x54AA;
const PIXEL_CROP_TOP: u32 = 0x54BB;
const PIXEL_CROP_LEFT: u32 = 0x54CC;
const PIXEL_CROP_RIGHT: u32 = 0x54DD;
const COLOUR: u32 = 0x55B0;
const MATRIX_COEFFICIENTS: u32 = 0x55B1;
const RANGE: u32 = 0x55B9;
const PROJECTION: u32 = 0x7670;
const CLUSTER: u32 = 0x1F43_B675;
const CLUSTER_TIMESTAMP: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const REFERENCE_BLOCK: u32 = 0xFB;

/// Elemente der obersten Segment-Ebene: beenden einen Cluster unbekannter Größe.
const TOP_LEVEL: [u32; 9] = [
    CLUSTER,
    0x1C53_BB6B,
    0x1254_C367,
    0x1043_A770,
    0x1941_A469,
    0x114D_9B74,
    INFO,
    TRACKS,
    EBML,
];

/// Puffernder Leser über einer [`ByteSource`] (kleines Fenster, weil fast nur Köpfe gelesen werden).
struct Reader<'a> {
    src: &'a dyn ByteSource,
    len: u64,
    window: Vec<u8>,
    start: u64,
    filled: usize,
}

const WINDOW: usize = 4096;

impl<'a> Reader<'a> {
    fn new(src: &'a dyn ByteSource) -> Self {
        Self {
            src,
            len: src.len(),
            window: vec![0; WINDOW],
            start: 0,
            filled: 0,
        }
    }

    /// Bytes ab `pos` (mindestens `need`, sonst Fehler „abgeschnitten“).
    fn at(&mut self, pos: u64, need: usize) -> Result<&[u8], VideoError> {
        if pos < self.start || pos + need as u64 > self.start + self.filled as u64 {
            if need > self.window.len() {
                self.window.resize(need, 0);
            }
            let want = (self.window.len() as u64).min(self.len.saturating_sub(pos)) as usize;
            let mut done = 0;
            while done < want {
                let n = self
                    .src
                    .read_at(pos + done as u64, &mut self.window[done..want])
                    .map_err(VideoError::Io)?;
                if n == 0 {
                    break;
                }
                done += n.min(want - done);
            }
            self.start = pos;
            self.filled = done;
        }
        let off = (pos - self.start) as usize;
        if off + need > self.filled {
            return Err(VideoError::Invalid(format!(
                "Matroska abgeschnitten (Byte {pos}, Länge {})",
                self.len
            )));
        }
        Ok(&self.window[off..self.filled])
    }

    /// Bis zu 16 Bytes ab `pos` (genug für jede EBML-Zahl), weniger nur am Dateiende.
    fn head(&mut self, pos: u64) -> Result<&[u8], VideoError> {
        let need = self.len.saturating_sub(pos).clamp(1, 16) as usize;
        self.at(pos, need)
    }

    /// Element-Kopf ab `pos`: (ID, Größe oder `None` = unbekannt, Kopflänge).
    fn header(&mut self, pos: u64) -> Result<(u32, Option<u64>, u64), VideoError> {
        let buf = self.head(pos)?;
        let (id, id_len) = read_id(buf)?;
        let buf = self.head(pos + id_len as u64)?;
        let (size, size_len) = read_size(buf)?;
        Ok((id, size, (id_len + size_len) as u64))
    }

    fn bytes(&mut self, pos: u64, len: u64) -> Result<Vec<u8>, VideoError> {
        if len > 16 << 20 {
            return Err(VideoError::invalid("Matroska-Element zu groß"));
        }
        Ok(self.at(pos, len as usize)?[..len as usize].to_vec())
    }
}

fn vint_len(first: u8) -> Result<usize, VideoError> {
    if first == 0 {
        return Err(VideoError::invalid("EBML-Zahl ungültig"));
    }
    Ok(first.leading_zeros() as usize + 1)
}

/// Element-ID (Markierungsbit bleibt erhalten), höchstens 4 Bytes.
fn read_id(buf: &[u8]) -> Result<(u32, usize), VideoError> {
    let len = vint_len(buf[0])?;
    if len > 4 || buf.len() < len {
        return Err(VideoError::invalid("EBML-ID ungültig"));
    }
    Ok((buf[..len].iter().fold(0u32, |a, &b| a << 8 | b as u32), len))
}

/// Größe (ohne Markierungsbit); alle Wertbits 1 = unbekannt.
fn read_size(buf: &[u8]) -> Result<(Option<u64>, usize), VideoError> {
    let len = vint_len(buf[0])?;
    if buf.len() < len {
        return Err(VideoError::invalid("Matroska abgeschnitten"));
    }
    let mut v = (buf[0] as u64) & ((1u64 << (8 - len)) - 1);
    for &b in &buf[1..len] {
        v = v << 8 | b as u64;
    }
    let all_ones = (1u64 << (7 * len)) - 1;
    Ok((if v == all_ones { None } else { Some(v) }, len))
}

fn uint(data: &[u8]) -> Result<u64, VideoError> {
    if data.len() > 8 {
        return Err(VideoError::invalid("Ganzzahl zu lang"));
    }
    Ok(data.iter().fold(0u64, |a, &b| a << 8 | b as u64))
}

fn float(data: &[u8]) -> Result<f64, VideoError> {
    Ok(match data.len() {
        0 => 0.0,
        4 => f32::from_be_bytes(data.try_into().unwrap_or([0; 4])) as f64,
        8 => f64::from_be_bytes(data.try_into().unwrap_or([0; 8])),
        _ => return Err(VideoError::invalid("Gleitkommazahl")),
    })
}

/// Randwert aus der Datei; Unsinnswerte werden gesättigt (und später als ungültig abgelehnt).
fn crop_value(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

#[derive(Default)]
struct VideoTrackInfo {
    number: u64,
    codec: String,
    private: Option<Vec<u8>>,
    default_duration: Option<u64>,
    timestamp_scale_ok: bool,
    /// `ContentEncodings`: (Zahl der Einträge, erster Eintrag).
    encodings: Option<(u32, Encoding)>,
    projection: bool,
    crop: Crop,
    color: ContainerColor,
    width: u64,
    height: u64,
}

/// Kinder eines Elements mit bekannter Größe durchlaufen.
fn children(
    r: &mut Reader,
    start: u64,
    end: u64,
    mut f: impl FnMut(&mut Reader, u32, u64, u64) -> Result<(), VideoError>,
) -> Result<(), VideoError> {
    let mut pos = start;
    while pos < end {
        let (id, size, head) = r.header(pos)?;
        let size = size.ok_or_else(|| VideoError::invalid("unbekannte Größe im Kopf"))?;
        let data = pos + head;
        let next = data
            .checked_add(size)
            .filter(|&n| n <= end)
            .ok_or_else(|| VideoError::invalid("Element größer als Elternelement"))?;
        f(r, id, data, size)?;
        pos = next;
    }
    Ok(())
}

pub fn open(src: &dyn ByteSource) -> Result<Track, VideoError> {
    let mut r = Reader::new(src);
    let len = src.len();
    // EBML-Kopf.
    let (id, size, head) = r.header(0)?;
    if id != EBML {
        return Err(VideoError::invalid("kein EBML-Kopf"));
    }
    let size = size.ok_or_else(|| VideoError::invalid("EBML-Kopf ohne Größe"))?;
    let mut doc_type = String::new();
    children(&mut r, head, head + size, |r, id, data, size| {
        if id == DOC_TYPE {
            doc_type = String::from_utf8_lossy(&r.bytes(data, size)?).into_owned();
        }
        Ok(())
    })?;
    if doc_type != "matroska" && doc_type != "webm" {
        return Err(VideoError::unsupported("container", &doc_type));
    }
    // Segment.
    let mut pos = head + size;
    let (segment_start, segment_end) = loop {
        if pos >= len {
            return Err(VideoError::invalid("kein Segment"));
        }
        let (id, size, head) = r.header(pos)?;
        if id == SEGMENT {
            let start = pos + head;
            let end = size.map_or(len, |s| start.saturating_add(s));
            if end > len {
                return Err(VideoError::invalid(
                    "Matroska abgeschnitten (Segment länger als Datei)",
                ));
            }
            break (start, end);
        }
        pos += head + size.ok_or_else(|| VideoError::invalid("Elementgröße"))?;
    };

    let mut timestamp_scale = 1_000_000u64;
    let mut video: Option<VideoTrackInfo> = None;
    let mut samples: Vec<Sample> = Vec::new();
    let mut kinds: Vec<(u64, u64)> = Vec::new();
    // Zeit des ersten Blocks jeder anderen Spur (Dateireihenfolge).
    let mut firsts: Vec<(u64, i64)> = Vec::new();
    let mut pos = segment_start;
    while pos < segment_end {
        let (id, size, head) = r.header(pos)?;
        let data = pos + head;
        match id {
            INFO => {
                let size = size.ok_or_else(|| VideoError::invalid("Info ohne Größe"))?;
                children(&mut r, data, data + size, |r, id, d, s| {
                    if id == TIMESTAMP_SCALE {
                        timestamp_scale = uint(&r.bytes(d, s)?)?;
                    }
                    Ok(())
                })?;
            }
            TRACKS => {
                let size = size.ok_or_else(|| VideoError::invalid("Tracks ohne Größe"))?;
                if video.is_none() {
                    video = parse_tracks(&mut r, data, data + size, &mut kinds)?;
                }
            }
            CLUSTER => {
                let Some(track) = &video else {
                    return Err(VideoError::invalid("Cluster vor Tracks"));
                };
                let end = size.map_or(segment_end, |s| data.saturating_add(s));
                if end > segment_end {
                    return Err(VideoError::invalid("Cluster länger als Segment"));
                }
                pos = scan_cluster(
                    &mut r,
                    data,
                    end,
                    size.is_none(),
                    track.number,
                    &mut samples,
                    &mut firsts,
                )?;
                continue;
            }
            _ => {}
        }
        match size {
            Some(s) => pos = data.saturating_add(s),
            None => {
                return Err(VideoError::unsupported(
                    "matroska_unknown_size",
                    &format!("Element {id:#x}"),
                ));
            }
        }
    }

    let t = video.ok_or_else(|| VideoError::unsupported("no_video", "kein Videostrom"))?;
    let codec = match t.codec.as_str() {
        "V_MPEG4/ISO/AVC" => Codec::H264,
        "V_MPEGH/ISO/HEVC" => Codec::Hevc,
        "V_MPEG2" => Codec::Mpeg2,
        other => return Err(VideoError::unsupported("codec", other)),
    };
    let strip = match &t.encodings {
        None => Vec::new(),
        Some((count, enc)) => enc.header_strip(*count)?,
    };
    if codec == Codec::Mpeg2 {
        // Der MPEG-2-Pfad hat weder Beschnitt noch Header-Stripping (die CLI würde beides anwenden).
        if !strip.is_empty() {
            return Err(VideoError::unsupported(
                "content_encoding",
                "Header-Stripping bei MPEG-2",
            ));
        }
        if !t.crop.is_zero() {
            return Err(VideoError::unsupported(
                "container_crop",
                "Matroska PixelCrop* bei MPEG-2",
            ));
        }
    }
    if !t.timestamp_scale_ok {
        return Err(VideoError::unsupported("track_timestamp_scale", ""));
    }
    if t.projection {
        return Err(VideoError::unsupported("projection", ""));
    }
    let crop = (!t.crop.is_zero()).then_some(t.crop);
    if crop.is_some()
        && (u64::from(t.crop.left) + u64::from(t.crop.right) >= t.width
            || u64::from(t.crop.top) + u64::from(t.crop.bottom) >= t.height)
    {
        // ffmpeg lehnt "Invalid coded dimensions" beim Öffnen ab.
        return Err(VideoError::unsupported(
            "container_crop",
            "Matroska PixelCrop* größer als das Bild",
        ));
    }
    // H.264: `avcC`. MPEG-2: `CodecPrivate` (Sequenzkopf) ist optional und wird nicht gebraucht, der
    // Sequenzkopf muss im ersten Paket stehen (geprüft in `mpeg2::probe_format`).
    let avcc = match codec {
        Codec::H264 => t
            .private
            .ok_or_else(|| VideoError::invalid("CodecPrivate (avcC) fehlt"))?,
        Codec::Hevc => t
            .private
            .ok_or_else(|| VideoError::invalid("CodecPrivate (hvcC) fehlt"))?,
        Codec::Mpeg2 | Codec::H264AnnexB => Vec::new(),
    };
    let default_duration = t
        .default_duration
        .filter(|&d| d > 0)
        .ok_or_else(|| VideoError::unsupported("no_default_duration", "Bildrate unbekannt"))?;
    if samples.is_empty() {
        return Err(VideoError::invalid("Videostrom ohne Pakete"));
    }
    if timestamp_scale == 0 || timestamp_scale > i64::MAX as u64 {
        return Err(VideoError::invalid("TimestampScale"));
    }
    // matroskadec: Teiler 2, wenn DefaultDuration nicht in int64 passt.
    let div = if default_duration <= i64::MAX as u64 {
        1
    } else {
        2
    };
    let avg = av_reduce(
        1_000_000_000 / div,
        (default_duration / div as u64) as i64,
        30000,
    );
    let time_base = av_reduce(timestamp_scale as i64, 1_000_000_000, i32::MAX as i64)
        .ok_or_else(|| VideoError::invalid("Zeitbasis"))?;
    let start = file_start(&samples, &kinds, &firsts)?;
    let time_shift =
        start_time_shift(start, time_base).ok_or_else(|| VideoError::invalid("Startzeit"))?;
    Ok(Track {
        container: "matroska",
        codec,
        avcc,
        time_base,
        avg_frame_rate: avg,
        // matroskadec setzt r_frame_rate = avg_frame_rate (außer HEVC: dort schätzt ffprobe ihn selbst, also unbekannt).
        r_frame_rate: if codec == Codec::Hevc { None } else { avg },
        color: t.color,
        dims: Some((
            u32::try_from(t.width).unwrap_or(0),
            u32::try_from(t.height).unwrap_or(0),
        )),
        crop,
        transform: Default::default(),
        packet_prefix: strip,
        samples,
        es_map: None,
        time_shift,
        resolved: false,
    })
}

/// Erster `ContentEncoding`-Eintrag einer Spur (Vorgaben der Spezifikation: Scope 1, Typ 0, Algorithmus 0).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Encoding {
    scope: u64,
    kind: u64,
    algo: u64,
    settings: Vec<u8>,
}

impl Default for Encoding {
    fn default() -> Self {
        Self {
            scope: 1,
            kind: 0,
            algo: 0,
            settings: Vec::new(),
        }
    }
}

impl Encoding {
    /// Die Bytes, die ffmpeg (`matroska_decode_buffer`) jedem Paket voranstellt: nur Header-Stripping
    /// (`ContentCompAlgo 3`) von genau einem Eintrag, der nur auf die Paketdaten wirkt (Scope 1).
    /// Alles andere (zlib, bzlib, lzo, Verschlüsselung, mehrere Einträge, Codec-Private-Scope) ist
    /// `unsupported:content_encoding`.
    fn header_strip(&self, count: u32) -> Result<Vec<u8>, VideoError> {
        let bad = |what: &str| Err(VideoError::unsupported("content_encoding", what));
        if count != 1 {
            return bad(&format!("{count} Einträge"));
        }
        if self.kind != 0 {
            return bad("Verschlüsselung");
        }
        if self.algo != 3 {
            return bad(&format!("ContentCompAlgo {}", self.algo));
        }
        if self.scope != 1 {
            return bad(&format!("ContentEncodingScope {}", self.scope));
        }
        if self.settings.len() > 4096 {
            return bad("Header über 4096 Bytes");
        }
        Ok(self.settings.clone())
    }
}

fn parse_encoding(r: &mut Reader, start: u64, size: u64) -> Result<Encoding, VideoError> {
    let mut e = Encoding::default();
    children(r, start, start + size, |r, id, d, s| {
        match id {
            CONTENT_ENCODING_SCOPE => e.scope = uint(&r.bytes(d, s)?)?,
            CONTENT_ENCODING_TYPE => e.kind = uint(&r.bytes(d, s)?)?,
            CONTENT_COMPRESSION => children(r, d, d + s, |r, id, d, s| {
                match id {
                    CONTENT_COMP_ALGO => e.algo = uint(&r.bytes(d, s)?)?,
                    CONTENT_COMP_SETTINGS => e.settings = r.bytes(d, s)?,
                    _ => {}
                }
                Ok(())
            })?,
            _ => {}
        }
        Ok(())
    })?;
    Ok(e)
}

fn parse_tracks(
    r: &mut Reader,
    start: u64,
    end: u64,
    kinds: &mut Vec<(u64, u64)>,
) -> Result<Option<VideoTrackInfo>, VideoError> {
    let mut found: Option<VideoTrackInfo> = None;
    children(r, start, end, |r, id, data, size| {
        if id != TRACK_ENTRY {
            return Ok(());
        }
        // Nummer und Typ jeder Spur (für die Startzeit der Datei), die Einzelheiten nur der ersten
        // Videospur.
        let (mut number, mut kind) = (0, 0);
        children(r, data, data + size, |r, id, d, s| {
            match id {
                TRACK_NUMBER => number = uint(&r.bytes(d, s)?)?,
                TRACK_TYPE => kind = uint(&r.bytes(d, s)?)?,
                _ => {}
            }
            Ok(())
        })?;
        kinds.push((number, kind));
        if found.is_some() {
            return Ok(());
        }
        let mut t = VideoTrackInfo {
            timestamp_scale_ok: true,
            ..Default::default()
        };
        children(r, data, data + size, |r, id, d, s| {
            match id {
                TRACK_NUMBER => t.number = uint(&r.bytes(d, s)?)?,
                TRACK_TYPE => kind = uint(&r.bytes(d, s)?)?,
                CODEC_ID => t.codec = String::from_utf8_lossy(&r.bytes(d, s)?).into_owned(),
                CODEC_PRIVATE => t.private = Some(r.bytes(d, s)?),
                DEFAULT_DURATION => t.default_duration = Some(uint(&r.bytes(d, s)?)?),
                TRACK_TIMESTAMP_SCALE => t.timestamp_scale_ok = float(&r.bytes(d, s)?)? == 1.0,
                CONTENT_ENCODINGS => {
                    let mut count = 0u32;
                    let mut first = Encoding::default();
                    children(r, d, d + s, |r, id, d, s| {
                        if id == CONTENT_ENCODING {
                            count += 1;
                            if count == 1 {
                                first = parse_encoding(r, d, s)?;
                            }
                        }
                        Ok(())
                    })?;
                    t.encodings = Some((count, first));
                }
                VIDEO => children(r, d, d + s, |r, id, d, s| {
                    match id {
                        PIXEL_WIDTH => t.width = uint(&r.bytes(d, s)?)?,
                        PIXEL_HEIGHT => t.height = uint(&r.bytes(d, s)?)?,
                        PROJECTION => t.projection = true,
                        PIXEL_CROP_BOTTOM => t.crop.bottom = crop_value(uint(&r.bytes(d, s)?)?),
                        PIXEL_CROP_TOP => t.crop.top = crop_value(uint(&r.bytes(d, s)?)?),
                        PIXEL_CROP_LEFT => t.crop.left = crop_value(uint(&r.bytes(d, s)?)?),
                        PIXEL_CROP_RIGHT => t.crop.right = crop_value(uint(&r.bytes(d, s)?)?),
                        COLOUR => children(r, d, d + s, |r, id, d, s| {
                            match id {
                                MATRIX_COEFFICIENTS => {
                                    t.color.matrix = u8::try_from(uint(&r.bytes(d, s)?)?).ok()
                                }
                                RANGE => {
                                    t.color.full_range = match uint(&r.bytes(d, s)?)? {
                                        1 => Some(false),
                                        2 => Some(true),
                                        _ => None,
                                    }
                                }
                                _ => {}
                            }
                            Ok(())
                        })?,
                        _ => {}
                    }
                    Ok(())
                })?,
                _ => {}
            }
            Ok(())
        })?;
        if kind == 1 {
            found = Some(t);
        }
        Ok(())
    })?;
    Ok(found)
}

/// Liest die Blockköpfe eines Clusters; Rückgabe: Position nach dem Cluster.
fn scan_cluster(
    r: &mut Reader,
    start: u64,
    end: u64,
    unknown_size: bool,
    track: u64,
    samples: &mut Vec<Sample>,
    firsts: &mut Vec<(u64, i64)>,
) -> Result<u64, VideoError> {
    let mut cluster_ts: Option<u64> = None;
    let mut pos = start;
    while pos < end {
        let (id, size, head) = r.header(pos)?;
        if unknown_size && TOP_LEVEL.contains(&id) {
            return Ok(pos);
        }
        let size = size.ok_or_else(|| VideoError::invalid("Clusterelement ohne Größe"))?;
        let data = pos + head;
        let next = data.saturating_add(size);
        if next > end {
            return Err(VideoError::invalid("Block abgeschnitten"));
        }
        match id {
            CLUSTER_TIMESTAMP => cluster_ts = Some(uint(&r.bytes(data, size)?)?),
            SIMPLE_BLOCK => {
                let ts = cluster_ts.ok_or_else(|| VideoError::invalid("Block vor Cluster-Zeit"))?;
                block(r, data, size, ts, track, None, samples, firsts)?;
            }
            BLOCK_GROUP => {
                let ts = cluster_ts.ok_or_else(|| VideoError::invalid("Block vor Cluster-Zeit"))?;
                let mut block_pos = None;
                let mut has_reference = false;
                children(r, data, next, |_, id, d, s| {
                    match id {
                        BLOCK => block_pos = Some((d, s)),
                        REFERENCE_BLOCK => has_reference = true,
                        _ => {}
                    }
                    Ok(())
                })?;
                if let Some((d, s)) = block_pos {
                    block(r, d, s, ts, track, Some(!has_reference), samples, firsts)?;
                }
            }
            _ => {}
        }
        pos = next;
    }
    Ok(end)
}

#[allow(clippy::too_many_arguments)]
fn block(
    r: &mut Reader,
    data: u64,
    size: u64,
    cluster_ts: u64,
    track: u64,
    group_key: Option<bool>,
    samples: &mut Vec<Sample>,
    firsts: &mut Vec<(u64, i64)>,
) -> Result<(), VideoError> {
    let buf = r.head(data)?;
    let (number, len) = read_size(buf)?;
    if number != Some(track) {
        if let Some(number) = number
            && !firsts.iter().any(|&(n, _)| n == number)
        {
            let buf = r.at(data + len as u64, 3)?;
            let rel = i16::from_be_bytes([buf[0], buf[1]]) as i64;
            let pts = i64::try_from(cluster_ts)
                .ok()
                .and_then(|c| c.checked_add(rel))
                .ok_or_else(|| VideoError::invalid("Zeitstempel"))?;
            firsts.push((number, pts));
        }
        return Ok(());
    }
    let buf = r.at(data + len as u64, 3)?;
    let rel = i16::from_be_bytes([buf[0], buf[1]]) as i64;
    let flags = buf[2];
    if flags & 0x06 != 0 {
        return Err(VideoError::unsupported("lacing", "Lacing im Videostrom"));
    }
    let head = len as u64 + 3;
    let payload = size
        .checked_sub(head)
        .ok_or_else(|| VideoError::invalid("Block zu kurz"))?;
    if payload > MAX_SAMPLE_SIZE as u64 {
        return Err(VideoError::invalid("Paket zu groß"));
    }
    if samples.len() as u64 >= MAX_SAMPLES {
        return Err(VideoError::unsupported("too_many_samples", ""));
    }
    let key = group_key.unwrap_or(flags & 0x80 != 0);
    let pts = i64::try_from(cluster_ts)
        .ok()
        .and_then(|c| c.checked_add(rel))
        .ok_or_else(|| VideoError::invalid("Zeitstempel"))?;
    samples.push(Sample {
        offset: data + head,
        size: payload as u32,
        pts,
        flags: if key { KEY } else { 0 },
    });
    Ok(())
}

/// Startzeit der Datei in Ticks wie ffmpegs `ic->start_time`: das Minimum der Startzeiten aller
/// Video- und Audiospuren (Startzeit einer Spur = Zeit ihres ersten Pakets; beim Video die kleinste
/// PTS). Untertitel- und Datenspuren zählen nur, wenn sie früher beginnen; dann hängt die Startzeit
/// von der Probe-Tiefe von ffmpeg ab und wird abgelehnt.
fn file_start(
    samples: &[Sample],
    kinds: &[(u64, u64)],
    firsts: &[(u64, i64)],
) -> Result<i64, VideoError> {
    let mut start = samples.iter().map(|s| s.pts).min().unwrap_or(0);
    for &(number, first) in firsts {
        let kind = kinds.iter().find(|k| k.0 == number).map(|k| k.1);
        if matches!(kind, Some(1 | 2)) {
            start = start.min(first);
        }
    }
    for &(number, first) in firsts {
        let kind = kinds.iter().find(|k| k.0 == number).map(|k| k.1);
        if !matches!(kind, Some(1 | 2)) && first < start {
            return Err(VideoError::unsupported(
                "start_time",
                "Untertitel-/Datenspur beginnt vor Video und Audio",
            ));
        }
    }
    Ok(start)
}
