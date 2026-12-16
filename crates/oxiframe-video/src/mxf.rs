//! MXF-Demuxer (OP1a, frame-wrapped MPEG-2) nur über [`ByteSource::read_at`].
//!
//! Ergebnis von [`open`] ist ein [`MxfTrack`]: Videoparameter und die Tabelle aller Video-Pakete
//! (Dateioffset, Größe, PTS/DTS, Keyframe) in Dekodierreihenfolge. Die Zeiten sind die von ffmpegs
//! `mxfdec` (`mxf_compute_ptses_fake_index`): Zeitbasis = 1/Edit-Rate, `dts = n + first_dts`,
//! `pts = ptses[n]` aus den Temporal Offsets der Index Table. Gewählt wird der erste Videotrack des
//! Material Package (`-map 0:v:0`); Audio, Daten und alle anderen Essence-Elemente werden nie
//! gelesen.
//!
//! Aufbau der Datei (SMPTE ST 377-1), wie hier gelesen:
//!
//! 1. Run-in (bis 65535 Bytes) und Header Partition Pack. Operational Pattern prüfen.
//! 2. Alle Partitionen: über das Random Index Pack am Dateiende, sonst über `FooterPartition` und die
//!    `PreviousPartition`-Kette rückwärts, sonst vorwärts durch alle KLVs. Je Partition werden nur
//!    KLV-Köpfe gelesen: Header-Metadaten, Index-Table-Segmente und Füll-/Dark-KLVs bis zum ersten
//!    Essence-Element; der Rest der Partition wird übersprungen.
//! 3. Header-Metadaten der vollständigsten Partition (closed complete vor open complete ...): Material
//!    Package, Source Package, Tracks, Descriptor, Essence Container Data (BodySID/IndexSID).
//! 4. Index-Segmente mit der IndexSID des Videotracks, aus allen Partitionen (auch nur im Footer),
//!    nach Startposition sortiert, Doppelte entfernt. CBR (`EditUnitByteCount`) und VBR
//!    (Entry-Array) werden gelesen; Temporal Offsets gibt nur das VBR-Entry-Array.
//! 5. Je Edit Unit: Stream-Offset aus dem Index, über BodySID und Body-Offset der Partitionen in
//!    einen Dateioffset umgerechnet, dann im Content Package (System Item, Bild, Ton, ...) das
//!    Bildelement des Tracks gesucht. Es werden nur dessen 16 bis 25 KLV-Kopfbytes (und bei
//!    Abweichung die der Nachbar-KLVs im selben Content Package) gelesen, nie die Nutzdaten.
//!
//! Ohne Index Table (oder ohne Temporal Offsets) liefert ffmpeg für Long-GOP-MPEG-2 keine
//! Reorder-PTS; die Reihenfolge ließe sich nur raten. Deshalb: `unsupported:mxf_no_index`. Das
//! sequentielle Durchlaufen der KLVs würde zwar die Offsets liefern, nicht aber die PTS.
//!
//! Fehler: `unsupported:mxf_<grund>` für gültige, aber nicht nachgebaute Dateien, `invalid:mxf: ...`
//! für kaputte Strukturen. Jede vom Dateiinhalt bestimmte Länge wird gegen die Dateilänge und
//! feste Obergrenzen geprüft, bevor Speicher angefordert wird.

use std::collections::HashMap;

use crate::VideoError;
use crate::demux::{self, KEY, MAX_SAMPLE_SIZE, MAX_SAMPLES, Rational, Sample};
use crate::source::{ByteSource, read_exact_at};

/// Längster Run-in vor dem Header Partition Pack (ST 377-1, 6.5).
pub const RUN_IN_MAX: u64 = 65535;
/// Obergrenze für den Wert eines Partition Packs.
const MAX_PACK_VALUE: u64 = 1 << 20;
/// Obergrenze für die Summe der Header-Metadaten-Sets, die gelesen werden.
const MAX_META_TOTAL: u64 = 64 << 20;
/// Obergrenze für ein Index-Table-Segment (Wert-Bytes).
const MAX_SEGMENT_VALUE: u64 = 64 << 20;
/// Höchstzahl Metadaten-Sets je Partition.
const MAX_META_SETS: usize = 200_000;
/// Höchstzahl Partitionen.
const MAX_PARTITIONS: usize = 1_000_000;
/// Höchstzahl KLVs, die je Partition im Kopfbereich (Metadaten, Index, Füllung) durchlaufen werden.
const MAX_HEAD_KLVS: u64 = 4_000_000;
/// Höchstzahl KLVs beim Vorwärts-Durchlauf der ganzen Datei (Rückfall ohne RIP und Footer).
const MAX_FORWARD_KLVS: u64 = 100_000_000;
/// Höchstzahl KLVs je Content Package, die auf der Suche nach dem Bildelement gelesen werden.
const MAX_PACKAGE_KLVS: u32 = 256;
/// Wert für „kein PTS“ (ffmpegs `AV_NOPTS_VALUE`).
const NOPTS: i64 = i64::MIN;

const KLV_PREFIX: [u8; 4] = [0x06, 0x0e, 0x2b, 0x34];
const PARTITION_PREFIX: [u8; 13] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01,
];
const RIP_KEY: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, 0x11, 0x01, 0x00,
];
const INDEX_SEGMENT_KEY: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, 0x10, 0x01, 0x00,
];
const ESSENCE_PREFIX: [u8; 12] = [
    0x06, 0x0e, 0x2b, 0x34, 0x01, 0x02, 0x01, 0x01, 0x0d, 0x01, 0x03, 0x01,
];
const SYSTEM_ITEM_CP: [u8; 13] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x03, 0x01, 0x04,
];
const SYSTEM_ITEM_GC: [u8; 13] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0d, 0x01, 0x03, 0x01, 0x14,
];
const ENCRYPTED_TRIPLET: [u8; 14] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x04, 0x01, 0x07, 0x0d, 0x01, 0x03, 0x01, 0x02, 0x7e,
];
/// Präfix der Metadaten-Sets (lokale Tags), Byte 14 ist die Klasse.
const SET_PREFIX: [u8; 14] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0d, 0x01, 0x01, 0x01, 0x01, 0x01,
];
/// Essence Container MPEG-ES (SMPTE 381M): `..0d 01 03 01 02 04 xx yy`, `yy` = Wrapping.
const EC_MPEG_ES: [u8; 14] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x02, 0x0d, 0x01, 0x03, 0x01, 0x02, 0x04,
];
/// Essence Container D-10 (SMPTE 386M).
const EC_D10: [u8; 14] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x01, 0x0d, 0x01, 0x03, 0x01, 0x02, 0x01,
];
/// Verschlüsselter Essence Container (ST 429-6).
const EC_ENCRYPTED: [u8; 14] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x07, 0x0d, 0x01, 0x03, 0x01, 0x02, 0x0b,
];
/// Picture Essence Coding: MPEG-2 Video (`04 01 02 02 01 xx`, xx < 0x20; AVC ist `01 32`).
const CODING_MPEG2: [u8; 13] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x03, 0x04, 0x01, 0x02, 0x02, 0x01,
];
/// Data Definition Picture / Sound (`01 03 02 02 01|02`).
const DATADEF_PICTURE: [u8; 13] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x01, 0x01, 0x03, 0x02, 0x02, 0x01,
];

/// Vergleich zweier Universal Labels über `b.len()` Bytes; Byte 7 (Registry-Version) zählt nicht.
fn eq_ul(a: &[u8], b: &[u8]) -> bool {
    a.len() >= b.len()
        && b.iter()
            .enumerate()
            .all(|(i, &x)| i == 7 || a.get(i) == Some(&x))
}

fn bad(msg: &str) -> VideoError {
    VideoError::Invalid(format!("mxf: {msg}"))
}

fn unsupported(reason: &str, detail: &str) -> VideoError {
    VideoError::unsupported(reason, detail)
}

/// Ein Videopaket (ein Content Package liefert genau eines).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MxfPacket {
    /// Dateioffset des KLV-Schlüssels (ffprobe `pos`), mit Run-in.
    pub klv_offset: u64,
    /// Dateioffset der Nutzdaten (MPEG-2-Bildfolge).
    pub offset: u64,
    /// Größe der Nutzdaten.
    pub size: u32,
    /// Wie ffprobe `pts` (Einheiten von [`MxfTrack::time_base`]).
    pub pts: i64,
    /// Wie ffprobe `dts`: `k + first_dts` (`mxfdec`); ohne Umordnung (alle Temporal Offsets 0) und
    /// ohne `low_delay` rechnet libavformat sie um (`pts(k - 1)`), das ist hier nachgebildet.
    pub dts: i64,
    /// Index-Table-Flags (`0x80` Random Access, `0x30` Vorwärts-/Rückwärtsreferenz).
    pub index_flags: u8,
    /// [`KEY`], wenn das Bild intra-kodiert ist (Index-Flags ohne `0x30`).
    pub flags: u8,
}

/// Der gewählte Videotrack einer MXF-Datei.
#[derive(Debug, Clone)]
pub struct MxfTrack {
    /// Immer `mxf`.
    pub container: &'static str,
    /// Edit Rate des Material-Tracks (z. B. 25/1).
    pub edit_rate: Rational,
    /// Zeitbasis des Stroms, wie ffmpegs `time_base` (Kehrwert der Edit Rate, gekürzt).
    pub time_base: Rational,
    /// Bildrate = Edit Rate (ffprobe `avg_frame_rate`).
    pub frame_rate: Rational,
    /// `StoredWidth` des Descriptors.
    pub width: u32,
    /// Bildhöhe wie ffmpeg: `StoredHeight`, verdoppelt bei `SeparateFields`.
    pub height: u32,
    /// `StoredHeight` unverändert.
    pub stored_height: u32,
    /// `FrameLayout` (0 Vollbild, 1 getrennte Halbbilder, 2 ein Halbbild, 3 Mixed Fields, 4 Segmented).
    pub frame_layout: Option<u8>,
    /// `FieldDominance` (1 oder 2), falls angegeben.
    pub field_dominance: Option<u8>,
    /// `AspectRatio` (Zähler, Nenner), z. B. 16/9.
    pub aspect_ratio: Option<Rational>,
    /// Universal Label `PictureEssenceCoding`.
    pub picture_coding: [u8; 16],
    /// Universal Label `CodingEquations` (Farbmatrix), falls angegeben.
    pub coding_equations: Option<[u8; 16]>,
    /// Matrix nach ISO/IEC 23091-2 (1 = BT.709, 6 = BT.601), falls aus `CodingEquations` bekannt.
    pub matrix: Option<u8>,
    /// Offset des Run-in (Dateianfang bis Header Partition Pack).
    pub run_in: u64,
    /// `-max(TemporalOffset)`: DTS des ersten Pakets laut `mxfdec` (vor der Umrechnung von
    /// libavformat, siehe [`MxfPacket::dts`]).
    pub first_dts: i64,
    /// `low_delay`-Bit der MPEG-2-Sequence-Extension, falls vorhanden.
    pub low_delay: Option<bool>,
    /// Pakete in Dekodierreihenfolge.
    pub packets: Vec<MxfPacket>,
}

impl MxfTrack {
    /// Pakete als [`Sample`] (Offset der Nutzdaten, PTS, Keyframe-Flag) für die Pipeline.
    pub fn samples(&self) -> Vec<Sample> {
        self.packets
            .iter()
            .map(|p| Sample {
                offset: p.offset,
                size: p.size,
                pts: p.pts,
                flags: p.flags,
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Lesen
// ---------------------------------------------------------------------------------------------

struct Rd<'a> {
    src: &'a dyn ByteSource,
    len: u64,
}

/// Kopf eines KLV-Pakets.
#[derive(Debug, Clone, Copy)]
struct Klv {
    off: u64,
    key: [u8; 16],
    hdr: u64,
    len: u64,
}

impl Klv {
    fn value_off(&self) -> u64 {
        self.off + self.hdr
    }

    /// Ende des KLV; `off + hdr + len` ist beim Lesen schon auf Überlauf geprüft.
    fn end(&self) -> u64 {
        self.off + self.hdr + self.len
    }
}

impl Rd<'_> {
    /// Liest den KLV-Kopf bei `off`. Fehler bei fehlendem `06 0e 2b 34`, ungültiger BER-Länge
    /// (mehr als 8 Bytes, unbestimmt) oder wenn der Wert über das Dateiende hinausreicht.
    fn klv(&self, off: u64) -> Result<Klv, VideoError> {
        let mut buf = [0u8; 25];
        let n = self.src.read_at(off, &mut buf).map_err(VideoError::Io)?;
        if n > buf.len() {
            return Err(VideoError::Io(
                "read_at lieferte mehr Bytes als verlangt".into(),
            ));
        }
        if n < 17 {
            return Err(bad("KLV abgeschnitten"));
        }
        if buf[..4] != KLV_PREFIX {
            return Err(bad("kein KLV-Schlüssel"));
        }
        let mut key = [0u8; 16];
        key.copy_from_slice(&buf[..16]);
        let first = buf[16];
        let (hdr, len) = if first < 0x80 {
            (17u64, u64::from(first))
        } else {
            let nb = usize::from(first & 0x7f);
            if nb == 0 || nb > 8 {
                return Err(bad("ungültige BER-Länge"));
            }
            if n < 17 + nb {
                return Err(bad("KLV abgeschnitten"));
            }
            let mut v = 0u64;
            for &b in &buf[17..17 + nb] {
                v = (v << 8) | u64::from(b);
            }
            (17 + nb as u64, v)
        };
        let end = off
            .checked_add(hdr)
            .and_then(|x| x.checked_add(len))
            .ok_or_else(|| bad("KLV-Länge zu groß"))?;
        if end > self.len {
            return Err(bad("KLV reicht über das Dateiende"));
        }
        Ok(Klv { off, key, hdr, len })
    }

    /// Liest `n` Bytes ab `off`, `n` wird vorher gegen `cap` und die Dateilänge geprüft.
    fn vec(&self, off: u64, n: u64, cap: u64) -> Result<Vec<u8>, VideoError> {
        if n > cap {
            return Err(bad("Struktur zu groß"));
        }
        if off.checked_add(n).is_none_or(|e| e > self.len) {
            return Err(bad("Struktur abgeschnitten"));
        }
        let n = usize::try_from(n).map_err(|_| bad("Struktur zu groß"))?;
        let mut v = vec![0u8; n];
        read_exact_at(self.src, off, &mut v)?;
        Ok(v)
    }
}

/// Big-Endian-Leser über einen Puffer; jeder Zugriff prüft die Grenzen.
struct Cur<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn new(d: &'a [u8]) -> Self {
        Self { d, p: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], VideoError> {
        let end = self.p.checked_add(n).ok_or_else(|| bad("Feld zu groß"))?;
        let s = self
            .d
            .get(self.p..end)
            .ok_or_else(|| bad("Feld abgeschnitten"))?;
        self.p = end;
        Ok(s)
    }

    fn arr<const N: usize>(&mut self) -> Result<[u8; N], VideoError> {
        let mut a = [0u8; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }

    fn u8(&mut self) -> Result<u8, VideoError> {
        Ok(self.arr::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16, VideoError> {
        Ok(u16::from_be_bytes(self.arr()?))
    }

    fn u32(&mut self) -> Result<u32, VideoError> {
        Ok(u32::from_be_bytes(self.arr()?))
    }

    fn u64(&mut self) -> Result<u64, VideoError> {
        Ok(u64::from_be_bytes(self.arr()?))
    }

    fn i32(&mut self) -> Result<i32, VideoError> {
        Ok(self.u32()? as i32)
    }

    fn i64(&mut self) -> Result<i64, VideoError> {
        Ok(self.u64()? as i64)
    }
}

fn be32(d: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(..4)?.try_into().ok()?))
}

fn be64(d: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(d.get(..8)?.try_into().ok()?))
}

/// Wert des lokalen Tags `tag` in einem Local Set (2-Byte-Tag, 2-Byte-Länge). Erster Treffer.
fn local_tag(items: &[u8], tag: u16) -> Option<&[u8]> {
    let mut p = 0usize;
    while p.checked_add(4)? <= items.len() {
        let t = u16::from_be_bytes([items[p], items[p + 1]]);
        let l = usize::from(u16::from_be_bytes([items[p + 2], items[p + 3]]));
        let start = p + 4;
        let end = start.checked_add(l)?;
        let v = items.get(start..end)?;
        if t == tag {
            return Some(v);
        }
        p = end;
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Partitionen und Index
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Entry {
    temporal: i8,
    flags: u8,
    stream_offset: u64,
}

#[derive(Debug, Clone)]
struct Segment {
    index_sid: u32,
    body_sid: u32,
    edit_rate: (i64, i64),
    start: i64,
    duration: i64,
    /// `EditUnitByteCount` (0 = VBR).
    ebc: u32,
    entries: Vec<Entry>,
}

#[derive(Debug)]
struct Partition {
    /// Absoluter Dateioffset des Pack-Schlüssels.
    pack: u64,
    kind: u8,
    status: u8,
    prev: u64,
    footer: u64,
    header_byte_count: u64,
    body_offset: u64,
    body_sid: u32,
    op: [u8; 16],
    /// Absoluter Offset des ersten Essence-/System-Item-KLV.
    essence: Option<u64>,
    /// Stelle, an der der Kopfbereich endete (Essence, nächste Partition, RIP, Dateiende).
    head_end: u64,
    /// Metadaten-Sets (Wert-Offset, Länge, Klasse) im Kopfbereich.
    meta: Vec<(u64, u64, u8)>,
    segments: Vec<Segment>,
}

/// Zähler für Index-Einträge über alle Partitionen (Schutz vor riesigen Tabellen).
struct Budget {
    entries: u64,
}

fn is_partition_key(k: &[u8; 16]) -> bool {
    eq_ul(k, &PARTITION_PREFIX) && (2..=4).contains(&k[13])
}

fn is_essence_start(k: &[u8; 16]) -> bool {
    eq_ul(k, &ESSENCE_PREFIX)
        || eq_ul(k, &SYSTEM_ITEM_CP)
        || eq_ul(k, &SYSTEM_ITEM_GC)
        || eq_ul(k, &ENCRYPTED_TRIPLET)
}

fn parse_index_segment(v: &[u8], budget: &mut Budget) -> Result<Option<Segment>, VideoError> {
    let mut seg = Segment {
        index_sid: 0,
        body_sid: 0,
        edit_rate: (0, 0),
        start: 0,
        duration: 0,
        ebc: 0,
        entries: Vec::new(),
    };
    let mut p = 0usize;
    let mut have_entries = false;
    while p + 4 <= v.len() {
        let tag = u16::from_be_bytes([v[p], v[p + 1]]);
        let l = usize::from(u16::from_be_bytes([v[p + 2], v[p + 3]]));
        let Some(val) = v.get(p + 4..p + 4 + l) else {
            return Err(bad("Index-Segment: Tag über das Ende"));
        };
        p += 4 + l;
        let mut c = Cur::new(val);
        match tag {
            0x3f05 => seg.ebc = c.u32()?,
            0x3f06 => seg.index_sid = c.u32()?,
            0x3f07 => seg.body_sid = c.u32()?,
            0x3f0b => {
                let (n, d) = (i64::from(c.i32()?), i64::from(c.i32()?));
                if n <= 0 || d <= 0 {
                    return Err(bad("Index-Segment: IndexEditRate ungültig"));
                }
                seg.edit_rate = (n, d);
            }
            0x3f0c => seg.start = c.i64()?,
            0x3f0d => seg.duration = c.i64()?,
            0x3f0a => {
                if have_entries {
                    return Err(bad("Index-Segment: zwei Entry-Arrays"));
                }
                have_entries = true;
                let count = u64::from(c.u32()?);
                let size = usize::try_from(c.u32()?).map_err(|_| bad("Entry-Länge"))?;
                if count > 0 && size < 11 {
                    return Err(bad("Index-Segment: Entry zu kurz"));
                }
                let need = count
                    .checked_mul(size as u64)
                    .ok_or_else(|| bad("Index-Segment: Entry-Array zu groß"))?;
                if need > (val.len() - c.p) as u64 {
                    return Err(bad("Index-Segment: Entry-Array abgeschnitten"));
                }
                budget.entries += count;
                if budget.entries > 4 * MAX_SAMPLES {
                    return Err(unsupported("mxf_too_long", "zu viele Index-Einträge"));
                }
                let count = usize::try_from(count).map_err(|_| bad("Entry-Zahl"))?;
                let mut entries = Vec::with_capacity(count);
                for _ in 0..count {
                    let e = c.take(size)?;
                    let mut ec = Cur::new(e);
                    let temporal = ec.u8()? as i8;
                    let _key_frame_offset = ec.u8()?;
                    let flags = ec.u8()?;
                    let stream_offset = ec.u64()?;
                    entries.push(Entry {
                        temporal,
                        flags,
                        stream_offset,
                    });
                }
                seg.entries = entries;
            }
            _ => {}
        }
    }
    // Wie ffmpeg: Segmente ohne EditUnitByteCount und ohne Entry-Array zählen nicht.
    if seg.ebc == 0 && seg.entries.is_empty() {
        return Ok(None);
    }
    if seg.edit_rate.0 == 0 {
        // ffmpeg setzt in diesem Fall die Edit Rate des Tracks ein; hier später (0 = unbekannt).
        seg.edit_rate = (0, 0);
    }
    Ok(Some(seg))
}

/// Liest das Partition Pack bei `pack` und durchläuft den Kopfbereich bis zum ersten
/// Essence-Element, zur nächsten Partition, zum RIP oder zum Dateiende.
fn scan_partition(
    rd: &Rd,
    run_in: u64,
    pack: u64,
    budget: &mut Budget,
) -> Result<Partition, VideoError> {
    let k = rd.klv(pack)?;
    if !is_partition_key(&k.key) {
        return Err(bad("kein Partition Pack an erwarteter Stelle"));
    }
    let v = rd.vec(k.value_off(), k.len, MAX_PACK_VALUE)?;
    let mut c = Cur::new(&v);
    let _major = c.u16()?;
    let _minor = c.u16()?;
    let _kag = c.u32()?;
    let this = c.u64()?;
    let prev = c.u64()?;
    let footer = c.u64()?;
    let header_byte_count = c.u64()?;
    let _index_byte_count = c.u64()?;
    let _index_sid = c.u32()?;
    let body_offset = c.u64()?;
    let body_sid = c.u32()?;
    let op = c.arr::<16>()?;
    if this != pack - run_in {
        return Err(bad(
            "ThisPartition passt nicht zur Lage des Partition Packs",
        ));
    }
    let mut part = Partition {
        pack,
        kind: k.key[13],
        status: k.key[14],
        prev,
        footer,
        header_byte_count,
        body_offset,
        body_sid,
        op,
        essence: None,
        head_end: k.end(),
        meta: Vec::new(),
        segments: Vec::new(),
    };
    let mut pos = k.end();
    let mut steps = 0u64;
    while pos < rd.len {
        // Ein paar Füllbytes am Ende (nach dem letzten KLV) sind kein Fehler.
        if rd.len - pos < 17 {
            pos = rd.len;
            break;
        }
        let n = rd.klv(pos)?;
        if is_partition_key(&n.key) || n.key == RIP_KEY {
            break;
        }
        if is_essence_start(&n.key) {
            part.essence = Some(pos);
            break;
        }
        steps += 1;
        if steps > MAX_HEAD_KLVS {
            return Err(bad("zu viele KLVs im Kopfbereich einer Partition"));
        }
        if eq_ul(&n.key, &INDEX_SEGMENT_KEY[..14]) {
            let val = rd.vec(n.value_off(), n.len, MAX_SEGMENT_VALUE)?;
            if let Some(s) = parse_index_segment(&val, budget)? {
                part.segments.push(s);
            }
        } else if eq_ul(&n.key, &SET_PREFIX) {
            if part.meta.len() >= MAX_META_SETS {
                return Err(bad("zu viele Metadaten-Sets"));
            }
            part.meta.push((n.value_off(), n.len, n.key[14]));
        }
        pos = n.end();
    }
    part.head_end = pos;
    Ok(part)
}

/// Sucht `06 0e 2b 34 02 05 01 01 0d 01 02 01 01 02` in den ersten Bytes (Run-in).
fn find_run_in(src: &dyn ByteSource) -> Result<Option<u64>, VideoError> {
    let want = (RUN_IN_MAX + 1 + 14) as usize;
    let mut buf = vec![0u8; want];
    let mut got = 0usize;
    while got < want {
        let n = src
            .read_at(got as u64, &mut buf[got..])
            .map_err(VideoError::Io)?;
        if n == 0 {
            break;
        }
        if n > want - got {
            return Err(VideoError::Io(
                "read_at lieferte mehr Bytes als verlangt".into(),
            ));
        }
        got += n;
    }
    let buf = &buf[..got];
    // Die Schlüsselbytes beginnen mit 06 0e 2b 34; erste Fundstelle des Header-Partition-Schlüssels.
    let mut i = 0usize;
    while i + 14 <= buf.len() {
        if buf[i..i + 4] == KLV_PREFIX && eq_ul(&buf[i..], &PARTITION_PREFIX) && buf[i + 13] == 2 {
            return Ok(Some(i as u64));
        }
        i += 1;
    }
    Ok(None)
}

/// `true`, wenn die Quelle (nach einem Run-in von höchstens 65535 Bytes) mit einem MXF-Header-
/// Partition-Pack beginnt.
pub fn probe(src: &dyn ByteSource) -> Result<bool, VideoError> {
    Ok(find_run_in(src)?.is_some_and(|p| p <= RUN_IN_MAX))
}

fn check_op(op: &[u8; 16]) -> Result<(), VideoError> {
    if op[12] == 0x10 {
        return Err(unsupported("mxf_op_atom", "Operational Pattern Atom"));
    }
    if op[12] == 1 && op[13] == 1 {
        return Ok(());
    }
    let name = match (op[12], op[13]) {
        (1, 2) => "OP1b".to_owned(),
        (1, 3) => "OP1c".to_owned(),
        (2, b) => format!("OP2{}", (b'a' + b.saturating_sub(1).min(25)) as char),
        (3, b) => format!("OP3{}", (b'a' + b.saturating_sub(1).min(25)) as char),
        (a, b) => format!("OP-Kennung {a:#04x}/{b:#04x}"),
    };
    Err(unsupported("mxf_op", &name))
}

/// Alle Partitionen in Dateireihenfolge, mit Rückfall: RIP, Footer-Kette, Vorwärts-Durchlauf.
fn scan_all(
    rd: &Rd,
    run_in: u64,
    header: Partition,
    budget: &mut Budget,
) -> Result<(Vec<Partition>, u64), VideoError> {
    // 1. Random Index Pack am Dateiende.
    let rip = read_rip(rd, run_in).ok().flatten();
    let rip_start = rip.as_ref().map_or(rd.len, |r| r.1);
    if let Some(offsets) = rip {
        let mut b = Budget { entries: 0 };
        if let Ok(parts) = scan_listed(rd, run_in, &offsets.0, &mut b) {
            budget.entries += b.entries;
            return Ok((parts, rip_start));
        }
    }
    // 2. Footer-Kette rückwärts.
    if header.footer != 0 {
        let mut b = Budget { entries: 0 };
        if let Ok(parts) = scan_footer_chain(rd, run_in, &header, &mut b) {
            budget.entries += b.entries;
            return Ok((parts, rip_start));
        }
    }
    // 3. Alle KLVs vorwärts.
    let mut b = Budget { entries: 0 };
    let parts = scan_forward(rd, run_in, header, &mut b)?;
    budget.entries += b.entries;
    Ok((parts, rip_start))
}

/// Offsets (ohne Run-in) der Partition Packs aus dem RIP und die Lage des RIP.
fn read_rip(rd: &Rd, run_in: u64) -> Result<Option<(Vec<u64>, u64)>, VideoError> {
    if rd.len < run_in + 20 {
        return Ok(None);
    }
    let mut tail = [0u8; 4];
    read_exact_at(rd.src, rd.len - 4, &mut tail)?;
    let total = u64::from(u32::from_be_bytes(tail));
    if total < 16 + 1 + 4 || total > rd.len - run_in {
        return Ok(None);
    }
    let start = rd.len - total;
    let Ok(k) = rd.klv(start) else {
        return Ok(None);
    };
    if k.key != RIP_KEY || k.end() != rd.len || k.len < 4 || (k.len - 4) % 12 != 0 {
        return Ok(None);
    }
    let v = rd.vec(k.value_off(), k.len - 4, MAX_PARTITIONS as u64 * 12)?;
    let mut offs = Vec::with_capacity(v.len() / 12);
    for i in 0..v.len() / 12 {
        let e = v.get(i * 12 + 4..).ok_or_else(|| bad("RIP"))?;
        offs.push(be64(e).ok_or_else(|| bad("RIP"))?);
    }
    Ok(Some((offs, start)))
}

fn scan_listed(
    rd: &Rd,
    run_in: u64,
    offsets: &[u64],
    budget: &mut Budget,
) -> Result<Vec<Partition>, VideoError> {
    let mut offs: Vec<u64> = offsets
        .iter()
        .filter(|&&o| o != 0)
        .map(|&o| run_in.checked_add(o).ok_or_else(|| bad("RIP-Offset")))
        .collect::<Result<_, _>>()?;
    offs.sort_unstable();
    offs.dedup();
    if offs.len() + 1 > MAX_PARTITIONS {
        return Err(bad("zu viele Partitionen"));
    }
    let mut out = Vec::with_capacity(offs.len() + 1);
    out.push(scan_partition(rd, run_in, run_in, budget)?);
    for o in offs {
        out.push(scan_partition(rd, run_in, o, budget)?);
    }
    Ok(out)
}

fn scan_footer_chain(
    rd: &Rd,
    run_in: u64,
    header: &Partition,
    budget: &mut Budget,
) -> Result<Vec<Partition>, VideoError> {
    let mut rev: Vec<Partition> = Vec::new();
    let mut this = header.footer;
    loop {
        if this == 0 {
            break;
        }
        if rev.len() >= MAX_PARTITIONS {
            return Err(bad("zu viele Partitionen"));
        }
        let abs = run_in
            .checked_add(this)
            .ok_or_else(|| bad("Partition-Offset"))?;
        let p = scan_partition(rd, run_in, abs, budget)?;
        let prev = p.prev;
        if prev >= this {
            return Err(bad("PreviousPartition zeigt nicht zurück"));
        }
        rev.push(p);
        this = prev;
    }
    let mut out = Vec::with_capacity(rev.len() + 1);
    out.push(scan_partition(rd, run_in, run_in, budget)?);
    out.extend(rev.into_iter().rev());
    Ok(out)
}

fn scan_forward(
    rd: &Rd,
    run_in: u64,
    header: Partition,
    budget: &mut Budget,
) -> Result<Vec<Partition>, VideoError> {
    let mut out = vec![header];
    let mut steps = 0u64;
    loop {
        let Some(last) = out.last() else {
            return Err(bad("keine Partition"));
        };
        let mut pos = last.head_end;
        // Essence und alles bis zur nächsten Partition KLV für KLV überspringen.
        loop {
            if rd.len.saturating_sub(pos) < 17 {
                return Ok(out);
            }
            let n = rd.klv(pos)?;
            if n.key == RIP_KEY {
                return Ok(out);
            }
            if is_partition_key(&n.key) {
                break;
            }
            steps += 1;
            if steps > MAX_FORWARD_KLVS {
                return Err(unsupported("mxf_too_long", "zu viele KLVs"));
            }
            pos = n.end();
        }
        if out.len() >= MAX_PARTITIONS {
            return Err(bad("zu viele Partitionen"));
        }
        out.push(scan_partition(rd, run_in, pos, budget)?);
    }
}

// ---------------------------------------------------------------------------------------------
// Header-Metadaten
// ---------------------------------------------------------------------------------------------

struct SetRec {
    class: u8,
    off: usize,
    len: usize,
}

struct Meta {
    data: Vec<u8>,
    sets: Vec<SetRec>,
    by_uid: HashMap<[u8; 16], usize>,
}

impl Meta {
    fn load(rd: &Rd, ranges: &[(u64, u64, u8)]) -> Result<Self, VideoError> {
        let mut total = 0u64;
        for &(_, l, _) in ranges {
            total = total.saturating_add(l);
        }
        if total > MAX_META_TOTAL {
            return Err(bad("Header-Metadaten zu groß"));
        }
        let mut data = Vec::new();
        let mut sets = Vec::with_capacity(ranges.len().min(1 << 16));
        let mut by_uid = HashMap::new();
        for &(off, len, class) in ranges {
            let v = rd.vec(off, len, MAX_META_TOTAL)?;
            let start = data.len();
            data.extend_from_slice(&v);
            let mut uid = [0u8; 16];
            if let Some(u) = local_tag(&v, 0x3c0a).filter(|u| u.len() == 16) {
                uid.copy_from_slice(u);
            }
            let idx = sets.len();
            sets.push(SetRec {
                class,
                off: start,
                len: v.len(),
            });
            by_uid.entry(uid).or_insert(idx);
        }
        Ok(Self { data, sets, by_uid })
    }

    fn items(&self, s: &SetRec) -> &[u8] {
        self.data.get(s.off..s.off + s.len).unwrap_or(&[])
    }

    fn resolve(&self, uid: &[u8]) -> Option<&SetRec> {
        let u: [u8; 16] = uid.try_into().ok()?;
        self.sets.get(*self.by_uid.get(&u)?)
    }

    fn first_of_class(&self, class: u8) -> Option<&SetRec> {
        self.sets.iter().find(|s| s.class == class)
    }

    /// Strong-Reference-Batch (Anzahl, Größe 16, UIDs) im Tag `tag`.
    fn refs<'a>(&'a self, s: &SetRec, tag: u16) -> Vec<&'a [u8]> {
        let Some(v) = local_tag(self.items(s), tag) else {
            return Vec::new();
        };
        let (Some(count), Some(size)) = (be32(v), v.get(4..).and_then(be32)) else {
            return Vec::new();
        };
        if size != 16 {
            return Vec::new();
        }
        let body = v.get(8..).unwrap_or(&[]);
        let n = (count as usize).min(body.len() / 16);
        (0..n)
            .filter_map(|i| body.get(i * 16..i * 16 + 16))
            .collect()
    }
}

const CLASS_CONTENT_STORAGE: u8 = 0x18;
const CLASS_MATERIAL_PACKAGE: u8 = 0x36;
const CLASS_SOURCE_PACKAGE: u8 = 0x37;
const CLASS_TRACK: u8 = 0x3b;
const CLASS_SEQUENCE: u8 = 0x0f;
const CLASS_SOURCE_CLIP: u8 = 0x11;
const CLASS_ECD: u8 = 0x23;
const CLASS_MULTIPLE_DESCRIPTOR: u8 = 0x44;

/// Auswahl aus den Metadaten: der erste Videotrack des Material Package.
struct Selected {
    edit_rate: (i64, i64),
    track_number: [u8; 4],
    body_sid: u32,
    index_sid: u32,
    duration: i64,
    descriptor_items: Vec<u8>,
}

fn select_video(m: &Meta) -> Result<Selected, VideoError> {
    let cs = m
        .first_of_class(CLASS_CONTENT_STORAGE)
        .ok_or_else(|| bad("kein Content Storage"))?;
    let packages = m.refs(cs, 0x1901);
    let material = packages
        .iter()
        .filter_map(|u| m.resolve(u))
        .find(|s| s.class == CLASS_MATERIAL_PACKAGE)
        .ok_or_else(|| bad("kein Material Package"))?;
    for tref in m.refs(material, 0x4403) {
        let Some(mt) = m.resolve(tref).filter(|s| s.class == CLASS_TRACK) else {
            continue;
        };
        let mti = m.items(mt);
        let Some(seq) = local_tag(mti, 0x4803)
            .and_then(|u| m.resolve(u))
            .filter(|s| s.class == CLASS_SEQUENCE)
        else {
            continue;
        };
        let seq_items = m.items(seq);
        let Some(data_def) = local_tag(seq_items, 0x0201) else {
            continue;
        };
        // Nur Bild-Tracks interessieren: `-map 0:v:0` zählt nur Videoströme.
        if !eq_ul(data_def, &DATADEF_PICTURE) {
            continue;
        }
        let mut edit_rate = (0i64, 0i64);
        if let Some(r) = local_tag(mti, 0x4b01) {
            let mut c = Cur::new(r);
            edit_rate = (i64::from(c.i32()?), i64::from(c.i32()?));
        }
        if edit_rate.0 <= 0 || edit_rate.1 <= 0 {
            // ffmpeg: „defaulting to 25/1“.
            edit_rate = (25, 1);
        }
        // Erster auflösbarer Source Clip -> Source Package -> Source Track.
        for cref in m.refs(seq, 0x1001) {
            let Some(clip) = m.resolve(cref).filter(|s| s.class == CLASS_SOURCE_CLIP) else {
                continue;
            };
            let ci = m.items(clip);
            let (Some(umid), Some(src_track_id)) =
                (local_tag(ci, 0x1101), local_tag(ci, 0x1102).and_then(be32))
            else {
                continue;
            };
            let clip_duration = local_tag(ci, 0x0202)
                .and_then(be64)
                .map_or(-1, |d| d as i64);
            let Some(pkg) = packages
                .iter()
                .filter_map(|u| m.resolve(u))
                .filter(|s| s.class == CLASS_SOURCE_PACKAGE)
                .find(|s| local_tag(m.items(s), 0x4401) == Some(umid))
            else {
                continue;
            };
            let pi = m.items(pkg);
            let mut src_track = None;
            for sref in m.refs(pkg, 0x4403) {
                let st = m
                    .resolve(sref)
                    .filter(|s| s.class == CLASS_TRACK)
                    .ok_or_else(|| bad("Source-Track nicht auflösbar"))?;
                if local_tag(m.items(st), 0x4801).and_then(be32) == Some(src_track_id) {
                    src_track = Some(st);
                    break;
                }
            }
            let Some(st) = src_track else {
                break;
            };
            let sti = m.items(st);
            // DataDefinition der Quelle muss mit der des Material-Tracks übereinstimmen.
            let src_ok = local_tag(sti, 0x4803)
                .and_then(|u| m.resolve(u))
                .filter(|s| s.class == CLASS_SEQUENCE)
                .and_then(|s| local_tag(m.items(s), 0x0201))
                .is_some_and(|d| d.get(..16) == data_def.get(..16));
            if !src_ok {
                break;
            }
            let track_number = local_tag(sti, 0x4804)
                .and_then(|v| <[u8; 4]>::try_from(v).ok())
                .unwrap_or([0; 4]);
            // Essence Container Data: BodySID und IndexSID.
            let (mut body_sid, mut index_sid) = (0, 0);
            for eref in m.refs(cs, 0x1902) {
                let Some(e) = m.resolve(eref).filter(|s| s.class == CLASS_ECD) else {
                    continue;
                };
                let ei = m.items(e);
                if local_tag(ei, 0x2701) == Some(umid) {
                    body_sid = local_tag(ei, 0x3f07).and_then(be32).unwrap_or(0);
                    index_sid = local_tag(ei, 0x3f06).and_then(be32).unwrap_or(0);
                    break;
                }
            }
            // Descriptor: direkt oder aus Multiple Descriptor (LinkedTrackID).
            let desc = local_tag(pi, 0x4701).and_then(|u| m.resolve(u));
            let desc_items = match desc {
                Some(d) if d.class == CLASS_MULTIPLE_DESCRIPTOR => m
                    .refs(d, 0x3f01)
                    .into_iter()
                    .filter_map(|u| m.resolve(u))
                    .find(|s| local_tag(m.items(s), 0x3006).and_then(be32) == Some(src_track_id))
                    .map(|s| m.items(s).to_vec()),
                Some(d) => Some(m.items(d).to_vec()),
                None => None,
            };
            let desc_items = desc_items.ok_or_else(|| bad("kein Descriptor für den Videotrack"))?;
            let container_duration = local_tag(&desc_items, 0x3002)
                .and_then(be64)
                .map(|d| d as i64);
            let duration = match container_duration {
                Some(d) => d.min(clip_duration),
                None => clip_duration,
            };
            return Ok(Selected {
                edit_rate,
                track_number,
                body_sid,
                index_sid,
                duration,
                descriptor_items: desc_items,
            });
        }
    }
    Err(unsupported(
        "mxf_no_video",
        "kein Videotrack im Material Package",
    ))
}

// ---------------------------------------------------------------------------------------------
// Öffnen
// ---------------------------------------------------------------------------------------------

fn ul_hex(ul: &[u8]) -> String {
    let mut s = String::new();
    for (i, b) in ul.iter().enumerate() {
        if i > 0 && i % 4 == 0 {
            s.push('.');
        }
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Liest den ersten Videotrack einer MXF-Datei und die Tabelle seiner Pakete.
pub fn open(src: &dyn ByteSource) -> Result<MxfTrack, VideoError> {
    let rd = Rd {
        src,
        len: src.len(),
    };
    let run_in = match find_run_in(src)? {
        Some(p) if p <= RUN_IN_MAX => p,
        _ => return Err(bad("kein Header Partition Pack")),
    };
    let mut budget = Budget { entries: 0 };
    let header = scan_partition(&rd, run_in, run_in, &mut budget)?;
    if header.kind != 2 {
        return Err(bad("erste Partition ist kein Header"));
    }
    check_op(&header.op)?;
    let (parts, file_end) = scan_all(&rd, run_in, header, &mut budget)?;
    for w in parts.windows(2) {
        if w[1].pack <= w[0].pack {
            return Err(bad("Partitionen nicht aufsteigend"));
        }
    }
    if parts.iter().skip(1).any(|p| p.kind == 2) {
        return Err(bad("zweites Header Partition Pack"));
    }
    // Header-Metadaten der vollständigsten Partition (closed complete > open complete > ...).
    let rank = |p: &Partition| match p.status {
        4 => 4,
        3 => 3,
        2 => 2,
        _ => 1,
    };
    let meta_part = parts
        .iter()
        .filter(|p| !p.meta.is_empty() && p.header_byte_count > 0)
        .max_by_key(|p| (rank(p), p.pack))
        .or_else(|| parts.iter().find(|p| !p.meta.is_empty()))
        .ok_or_else(|| bad("keine Header-Metadaten"))?;
    let meta = Meta::load(&rd, &meta_part.meta)?;
    let sel = select_video(&meta)?;

    // Descriptor auswerten.
    let d = &sel.descriptor_items[..];
    let container_ul = local_tag(d, 0x3004)
        .filter(|v| v.len() == 16)
        .ok_or_else(|| bad("Descriptor ohne EssenceContainer"))?;
    if eq_ul(container_ul, &EC_ENCRYPTED) {
        return Err(unsupported(
            "mxf_encrypted",
            "verschlüsselte Essence (ST 429-6)",
        ));
    }
    if eq_ul(container_ul, &EC_D10) {
        return Err(unsupported("mxf_codec", "D-10/IMX (SMPTE 386M)"));
    }
    if !eq_ul(container_ul, &EC_MPEG_ES) {
        return Err(unsupported(
            "mxf_codec",
            &format!("Essence Container {}", ul_hex(container_ul)),
        ));
    }
    match container_ul.get(15) {
        Some(1) => {}
        Some(2) => {
            return Err(unsupported(
                "mxf_clip_wrapped",
                "Clip-Wrapping (ein KLV für die ganze Essence)",
            ));
        }
        _ => return Err(unsupported("mxf_wrapping", "unbekanntes Wrapping")),
    }
    let coding: [u8; 16] = local_tag(d, 0x3201)
        .and_then(|v| <[u8; 16]>::try_from(v).ok())
        .ok_or_else(|| bad("Descriptor ohne PictureEssenceCoding"))?;
    if !(eq_ul(&coding, &CODING_MPEG2) && coding[13] < 0x20) {
        return Err(unsupported(
            "mxf_codec",
            &format!("PictureEssenceCoding {}", ul_hex(&coding)),
        ));
    }
    let u32_tag = |t: u16| local_tag(d, t).and_then(be32);
    let width = u32_tag(0x3203).unwrap_or(0);
    let stored_height = u32_tag(0x3202).unwrap_or(0);
    let frame_layout = local_tag(d, 0x320c).and_then(|v| v.first().copied());
    let height = if frame_layout == Some(1) {
        stored_height.saturating_mul(2)
    } else {
        stored_height
    };
    let aspect_ratio = local_tag(d, 0x320e).and_then(|v| {
        let (n, dd) = (
            i64::from(be32(v)? as i32),
            i64::from(be32(v.get(4..)?)? as i32),
        );
        (n > 0 && dd > 0).then_some((n, dd))
    });
    let field_dominance = local_tag(d, 0x3212).and_then(|v| v.first().copied());
    let coding_equations = local_tag(d, 0x321a).and_then(|v| <[u8; 16]>::try_from(v).ok());
    // CodingEquations: `..04 01 01 01 02 01` BT.601, `02 02` BT.709, `02 03` SMPTE 240M.
    let matrix = coding_equations.and_then(|u| {
        if u[8..12] == [0x04, 0x01, 0x01, 0x01] && u[12] == 0x02 {
            match u[13] {
                1 => Some(6),
                2 => Some(1),
                3 => Some(7),
                _ => None,
            }
        } else {
            None
        }
    });

    let edit_rate = sel.edit_rate;
    let time_base = demux::av_reduce(edit_rate.1, edit_rate.0, i64::from(i32::MAX))
        .ok_or_else(|| bad("Edit Rate"))?;
    let frame_rate = demux::av_reduce(edit_rate.0, edit_rate.1, i64::from(i32::MAX))
        .ok_or_else(|| bad("Edit Rate"))?;

    // Index-Segmente der IndexSID des Tracks, aus allen Partitionen.
    let mut segs: Vec<&Segment> = parts
        .iter()
        .flat_map(|p| p.segments.iter())
        .filter(|s| s.index_sid == sel.index_sid && sel.index_sid != 0)
        .collect();
    if segs.is_empty() {
        return Err(unsupported(
            "mxf_no_index",
            "keine Index Table für den Videotrack (PTS nicht bestimmbar)",
        ));
    }
    segs.sort_by_key(|s| (s.start, std::cmp::Reverse(s.duration)));
    segs.dedup_by_key(|s| s.start);
    let index = build_index(&segs, sel.edit_rate, sel.duration)?;
    let count = index.count;

    // Partitionen mit Essence der BodySID, mit Body-Offset und Ende der Essence.
    struct EssencePart {
        body_offset: u64,
        essence: u64,
        end: u64,
    }
    let mut eparts: Vec<EssencePart> = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if p.body_sid != sel.body_sid || sel.body_sid == 0 {
            continue;
        }
        let Some(e) = p.essence else {
            continue;
        };
        let end = parts.get(i + 1).map_or(file_end, |n| n.pack);
        if end <= e {
            continue;
        }
        eparts.push(EssencePart {
            body_offset: p.body_offset,
            essence: e,
            end,
        });
    }
    if eparts.is_empty() {
        return Err(bad(
            "keine Essence-Partition für die BodySID des Videotracks",
        ));
    }
    let to_abs = |stream: u64| -> Result<(u64, u64), VideoError> {
        let i = eparts.partition_point(|e| e.body_offset <= stream);
        let e = i
            .checked_sub(1)
            .and_then(|i| eparts.get(i))
            .ok_or_else(|| bad("Stream-Offset vor der ersten Essence-Partition"))?;
        let abs = e
            .essence
            .checked_add(stream - e.body_offset)
            .filter(|&a| a < e.end)
            .ok_or_else(|| {
                bad("Stream-Offset hinter der Essence-Partition (Datei abgeschnitten?)")
            })?;
        Ok((abs, e.end))
    };

    let mut packets = Vec::new();
    let mut rel_hint: Option<u64> = None;
    let mut seg_i = 0usize;
    let tn = sel.track_number;
    for n in 0..count {
        while index
            .segs
            .get(seg_i)
            .is_some_and(|s| n >= s.first + s.duration)
        {
            seg_i += 1;
        }
        let cur = index
            .segs
            .get(seg_i)
            .ok_or_else(|| bad("Edit Unit ohne Index"))?;
        let so = cur.stream_offset(n)?;
        let (abs, part_end) = to_abs(so)?;
        let next = if n + 1 < count {
            let mut j = seg_i;
            while index
                .segs
                .get(j)
                .is_some_and(|s| n + 1 >= s.first + s.duration)
            {
                j += 1;
            }
            let nxt = index
                .segs
                .get(j)
                .ok_or_else(|| bad("Edit Unit ohne Index"))?;
            to_abs(nxt.stream_offset(n + 1)?)?.0.min(part_end)
        } else {
            part_end
        };
        if next <= abs {
            return Err(bad("Index-Offsets nicht aufsteigend"));
        }
        let klv = find_picture(&rd, abs, next, tn, &mut rel_hint)?;
        if klv.len > u64::from(MAX_SAMPLE_SIZE) {
            return Err(bad("Bildpaket zu groß"));
        }
        let idx = usize::try_from(n).map_err(|_| bad("zu viele Pakete"))?;
        let flags = index.flags.get(idx).copied().unwrap_or(0);
        let pts = index.ptses.get(idx).copied().unwrap_or(NOPTS);
        if pts == NOPTS {
            return Err(bad("Temporal Offset ergibt keine PTS"));
        }
        packets.push(MxfPacket {
            klv_offset: klv.off,
            offset: klv.value_off(),
            size: klv.len as u32,
            pts,
            dts: n as i64 + index.first_dts,
            index_flags: flags,
            flags: if flags & 0x30 == 0 { KEY } else { 0 },
        });
    }
    // Nutzdaten des ersten Pakets müssen nach einer MPEG-Startcode-Folge aussehen; das
    // `low_delay`-Bit der Sequence Extension bestimmt, ob libavformat die DTS noch umrechnet.
    let mut low_delay = None;
    if let Some(p) = packets.first() {
        let n = u64::from(p.size.min(1024));
        let head = rd.vec(p.offset, n, 1024)?;
        if head.get(..3) != Some(&[0, 0, 1][..]) {
            return Err(unsupported("mxf_codec", "Bilddaten ohne MPEG-Startcode"));
        }
        low_delay = sequence_low_delay(&head);
    }
    if low_delay != Some(true) && index.first_dts == 0 {
        // Ohne Umordnung (alle Temporal Offsets 0) hält libavformat mit `has_b_frames = 1` die
        // Bilder für verzögert und setzt die DTS neu: dts(k) = pts(k - 1), das erste dts = pts - 1.
        let mut prev = packets.first().map_or(0, |p| p.pts - 1);
        for p in &mut packets {
            let cur = p.pts;
            p.dts = prev;
            prev = cur;
        }
    }
    Ok(MxfTrack {
        container: "mxf",
        edit_rate,
        time_base,
        frame_rate,
        width,
        height,
        stored_height,
        frame_layout,
        field_dominance,
        aspect_ratio,
        picture_coding: coding,
        coding_equations,
        matrix,
        run_in,
        first_dts: index.first_dts,
        low_delay,
        packets,
    })
}

/// Sucht im Content Package ab `start` (höchstens bis `limit`) das Bildelement des Tracks.
/// `hint` merkt den Abstand vom Paketanfang zum Bildelement; passt er beim nächsten Paket wieder,
/// genügt ein einziger Kopf-Lesezugriff.
fn find_picture(
    rd: &Rd,
    start: u64,
    limit: u64,
    track_number: [u8; 4],
    hint: &mut Option<u64>,
) -> Result<Klv, VideoError> {
    let is_pic = |k: &Klv| {
        eq_ul(&k.key, &ESSENCE_PREFIX)
            && if track_number == [0; 4] {
                k.key[12] == 0x05 || k.key[12] == 0x15
            } else {
                k.key[12..16] == track_number
            }
    };
    if let Some(pos) = hint
        .and_then(|rel| start.checked_add(rel))
        .filter(|&p| p < limit)
        && let Ok(k) = rd.klv(pos)
        && is_pic(&k)
        && k.end() <= limit
    {
        return Ok(k);
    }
    let mut pos = start;
    for _ in 0..MAX_PACKAGE_KLVS {
        if pos >= limit {
            break;
        }
        let k = rd.klv(pos)?;
        if is_pic(&k) {
            if k.end() > limit {
                return Err(bad("Bildelement reicht über das Content Package"));
            }
            *hint = Some(pos - start);
            return Ok(k);
        }
        pos = k.end();
    }
    Err(bad("Content Package ohne Bildelement des Videotracks"))
}

// ---------------------------------------------------------------------------------------------
// Index Table
// ---------------------------------------------------------------------------------------------

struct SegView<'a> {
    seg: &'a Segment,
    /// Edit Unit des ersten Eintrags (fortlaufend ab 0, wie ffmpegs PTS-Zählung).
    first: u64,
    /// Bei CBR: Stream-Offset des Segmentanfangs.
    cbr_base: u64,
    /// Anzahl Edit Units dieses Segments.
    duration: u64,
    /// 2 bei Avid-Index (doppelte Einträge), sonst 1.
    delta: usize,
}

impl SegView<'_> {
    fn stream_offset(&self, n: u64) -> Result<u64, VideoError> {
        let k = n - self.first;
        if self.seg.ebc != 0 {
            return k
                .checked_mul(u64::from(self.seg.ebc))
                .and_then(|x| x.checked_add(self.cbr_base))
                .ok_or_else(|| bad("CBR-Offset zu groß"));
        }
        let i = usize::try_from(k)
            .ok()
            .and_then(|k| k.checked_mul(self.delta))
            .ok_or_else(|| bad("Index-Eintrag"))?;
        self.seg
            .entries
            .get(i)
            .map(|e| e.stream_offset)
            .ok_or_else(|| bad("Index-Eintrag fehlt"))
    }
}

struct Index<'a> {
    segs: Vec<SegView<'a>>,
    count: u64,
    ptses: Vec<i64>,
    flags: Vec<u8>,
    first_dts: i64,
}

fn build_index<'a>(
    segs: &[&'a Segment],
    track_rate: (i64, i64),
    track_duration: i64,
) -> Result<Index<'a>, VideoError> {
    // Überlappende Segmente: ganz enthaltene fallen weg, teilweise Überlappung ist ein Fehler.
    let mut kept: Vec<&Segment> = Vec::new();
    let mut end = 0i64;
    for &s in segs {
        if s.edit_rate != (0, 0) && s.edit_rate != track_rate {
            let r = demux::av_reduce(s.edit_rate.0, s.edit_rate.1, i64::from(i32::MAX));
            let t = demux::av_reduce(track_rate.0, track_rate.1, i64::from(i32::MAX));
            if r != t {
                return Err(unsupported(
                    "mxf_index_rate",
                    "IndexEditRate ungleich Edit Rate",
                ));
            }
        }
        if s.start < 0 {
            return Err(bad("negative IndexStartPosition"));
        }
        let dur = effective_duration(s, track_duration)?;
        let e = s
            .start
            .checked_add(dur)
            .ok_or_else(|| bad("IndexDuration"))?;
        if kept.is_empty() {
            if s.start != 0 {
                return Err(unsupported(
                    "mxf_index_start",
                    "Index beginnt nicht bei Edit Unit 0",
                ));
            }
        } else if s.start < end {
            if e <= end {
                continue;
            }
            return Err(bad("Index-Segmente überlappen"));
        } else if s.start > end {
            return Err(bad("Lücke zwischen Index-Segmenten"));
        }
        end = e;
        kept.push(s);
    }
    let mut views = Vec::with_capacity(kept.len());
    let mut first = 0u64;
    let mut cbr = 0u64;
    let mut have_entries = true;
    for s in kept {
        let dur = effective_duration(s, track_duration)? as u64;
        let ne = s.entries.len() as u64;
        let delta = if ne == 2 * dur + 1 { 2usize } else { 1 };
        if !s.entries.is_empty() && ne != dur && ne != dur + 1 && ne != 2 * dur + 1 {
            return Err(bad("Zahl der Index-Einträge passt nicht zur IndexDuration"));
        }
        if s.entries.is_empty() {
            have_entries = false;
        }
        views.push(SegView {
            seg: s,
            first,
            cbr_base: cbr,
            duration: dur,
            delta,
        });
        first = first.checked_add(dur).ok_or_else(|| bad("IndexDuration"))?;
        cbr = cbr
            .checked_add(
                u64::from(s.ebc)
                    .checked_mul(dur)
                    .ok_or_else(|| bad("CBR-Länge"))?,
            )
            .ok_or_else(|| bad("CBR-Länge"))?;
    }
    if first > MAX_SAMPLES {
        return Err(unsupported("mxf_too_long", "mehr als 2 Mio. Edit Units"));
    }
    if !have_entries {
        return Err(unsupported(
            "mxf_no_temporal_offsets",
            "Index ohne Entry-Array: Reorder-PTS nicht bestimmbar",
        ));
    }
    let count = first;
    let n = count as usize;
    // Wie ffmpegs mxf_compute_ptses_fake_index.
    let mut ptses = vec![NOPTS; n];
    let mut flags = vec![0u8; n];
    let mut max_off = -128i64;
    let mut x = 0usize;
    for v in &views {
        let delta = v.delta;
        let mut ne = v.seg.entries.len();
        if ne == delta * v.duration as usize + 1 {
            ne -= 1; // Avid: letzter Eintrag ist die Länge der Essence
        }
        let mut j = 0usize;
        while j < ne {
            let e = v.seg.entries[j];
            let off = i64::from(e.temporal) / delta as i64;
            if let Some(f) = flags.get_mut(x) {
                *f = e.flags;
            }
            let idx = x as i64 + off;
            if idx >= 0 && (idx as usize) < n {
                ptses[idx as usize] = x as i64;
                max_off = max_off.max(off);
            }
            j += delta;
            x += 1;
        }
    }
    Ok(Index {
        segs: views,
        count,
        ptses,
        flags,
        first_dts: -max_off,
    })
}

fn effective_duration(s: &Segment, track_duration: i64) -> Result<i64, VideoError> {
    if s.duration > 0 {
        return Ok(s.duration);
    }
    if s.ebc == 0 && !s.entries.is_empty() {
        return Ok(s.entries.len() as i64);
    }
    if track_duration > 0 {
        return Ok(track_duration);
    }
    Err(bad("IndexDuration 0 und keine Dauer des Tracks"))
}

/// `low_delay` aus der ersten MPEG-2-Sequence-Extension (`00 00 01 b5`, Kennung 1) in `head`.
fn sequence_low_delay(head: &[u8]) -> Option<bool> {
    let mut i = 0usize;
    while i + 10 <= head.len() {
        if head[i..i + 4] == [0, 0, 1, 0xb5] && head[i + 4] >> 4 == 1 {
            return Some(head[i + 9] & 0x80 != 0);
        }
        i += 1;
    }
    None
}
