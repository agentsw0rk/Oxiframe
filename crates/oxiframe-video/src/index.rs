//! Gespeicherter Index für MPEG-Programm- und Transportströme (`oxiframe-video index`), MPEG-2 und H.264 in TS.
//!
//! Der Zeitindex von PS/TS braucht einen Durchlauf über die ganze Datei ([`crate::pes`]). Der Index
//! hält genau das Ergebnis dieses Durchlaufs fest (Rohdaten, [`Scan`]); mit ihm entsteht die Pakettabelle
//! ohne Dateizugriff (`pes::track_from_scan`, dieselbe Rechnung wie ohne Index), und ein Aufruf liest nur
//! noch die Bytes seiner Teile. Es gibt keine Größengrenze mehr.
//!
//! **Inhalt** (Version 1 für MPEG-2, Version 2 für H.264 in TS mit gleichem Aufbau, Byte 7 = Codec; je Bild Typ 1 = IDR, 2 = sonst, ohne GOP-Zustand; Little Endian, `varint` = LEB128, `zz` = Zickzack):
//!
//! ```text
//! "OXVI" | version u16 | container u8 (1 PS, 2 TS) | 0 u8
//! Dateigröße u64 | Fingerabdruck u64 | Bildrate-Zähler u32 | -Nenner u32
//! nur TS: PID u16 | Paketlänge u16 (188/192) | Vorspann u8 (0/4)
//! Länge des Elementarstroms varint | Zahl der PES varint | Zahl der Bilder varint
//! je PES:  Byte (Bit 0 PTS, Bit 1 DTS, Bits 2..7 Kopf-Bytes `skip`, 63 = dazu varint)
//!          | Δ Elementarstrom varint | zz(Δ Datei − Δ Elementarstrom) varint
//!          | [zz(PTS − vorige PTS)] | [zz(PTS − DTS)]
//! je Bild: Δ Anfang varint | Bildstartcode − Anfang varint | Byte (Bildtyp, GOP-Zustand, Startpunkt)
//! Prüfsumme u64 (FNV-1a 64 über alles davor)
//! ```
//!
//! Aus den Rohdaten rechnet [`open`] die Pakettabelle neu (Anzeigereihenfolge, Zeiten, Raster-Prüfung
//! mit allen Ablehnungen des Durchlaufs); gespeichert sind also keine abgeleiteten Zeiten, die sich
//! unbemerkt widersprechen könnten. Zusätzlich je Bild, ob es ein Startpunkt für Teile ist (Paketkopf
//! mit Sequenzkopf und I-Bild; das entscheidet sonst jeder Aufruf durch Lesen aller Keyframes).
//!
//! **Schutz** (nichts davon ist kryptografisch; Ziel sind falsche oder beschädigte Indizes, kein Angreifer):
//! 1. Prüfsumme über den ganzen Index: `invalid:index_corrupt`; unbekannte Version
//!    `unsupported:index_version`.
//! 2. Dateigröße und Fingerabdruck über feste Stichproben (erste und letzte 64 KiB, 64 Blöcke zu
//!    4 KiB gleichmäßig verteilt): `invalid:index_mismatch`.
//! 3. Beim Lesen jeder PES (nur der eigenen Teile): Startcode, Stream-ID, `PES_packet_length` (PS),
//!    Kopflänge, Zeitstempel-Flags, PTS und DTS müssen zum Index passen; bei Transportströmen muss das
//!    Paket am indizierten Offset ein PES-Anfang der PID sein. Jedes Paket muss an einem Bildanfang
//!    beginnen, gewählte Teilgrenzen müssen Startpunkte sein. Sonst `invalid:index_mismatch`.
//!
//! Nicht erkannt werden kann eine Änderung der Datei an Stellen, die weder Stichprobe noch gelesen noch
//! Struktur sind (etwa Nutzdaten außerhalb der eigenen Teile bei gleicher Größe): die Hashes der eigenen
//! Teile sind dann trotzdem richtig, solange die Struktur stimmt, die sie lesen.

use crate::VideoError;
use crate::demux::{self, Codec, DISCARD};
use crate::mpeg2;
use crate::pes::{Au, EsMap, Extent, MAX_PES, MapKind, MappedSource, NO_TS, Scan, track_from_scan};
use crate::source::{ByteSource, read_exact_at};

/// Version 1: MPEG-2 (Byte 7 = 0); wird unverändert gelesen und genau so geschrieben.
pub const VERSION: u16 = 1;
/// Version 2: dasselbe Format mit H.264 im Transportstrom (Byte 7 = 1; je Bild Typ 1 = IDR, 2 = sonst).
pub const VERSION_H264: u16 = 2;
const MAGIC: &[u8; 4] = b"OXVI";
/// Größter akzeptierter Index (binär); ein 2-h-Film hat wenige MB.
pub const MAX_INDEX_BYTES: usize = 64 << 20;
const HEADER: usize = 32;

/// Stichproben des Fingerabdrucks.
const EDGE: u64 = 64 << 10;
const BLOCK: u64 = 4096;
const BLOCKS: u64 = 64;

const CONTAINER_PS: u8 = 1;
const CONTAINER_TS: u8 = 2;

fn corrupt(what: &str) -> VideoError {
    VideoError::Invalid(format!("index_corrupt ({what})"))
}

fn mismatch(what: &str) -> VideoError {
    VideoError::Invalid(format!("index_mismatch ({what})"))
}

/// FNV-1a, 64 Bit (nicht kryptografisch; jede Änderung eines einzelnen Bytes ändert das Ergebnis).
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn feed(&mut self, data: &[u8]) {
        let mut h = self.0;
        for &b in data {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }

    /// Letzte Durchmischung (SplitMix64-Endstufe), damit auch kleine Unterschiede alle Bits erreichen.
    fn finish(&self) -> u64 {
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// Prüfsumme des Index (über alle Bytes vor den letzten 8; für Tests und Werkzeuge, die einen Index verändern).
pub fn checksum(data: &[u8]) -> u64 {
    let mut h = Fnv::new();
    h.feed(data);
    h.finish()
}

/// Fingerabdruck der Quelle: Länge und die festen Stichproben (siehe Moduldoku).
pub fn fingerprint(src: &dyn ByteSource) -> Result<u64, VideoError> {
    let len = src.len();
    let mut h = Fnv::new();
    h.feed(&len.to_le_bytes());
    let edge = EDGE.min(len);
    let mut regions = vec![(0u64, edge), (len - edge, edge)];
    let block = BLOCK.min(len);
    for i in 0..BLOCKS {
        regions.push(((len - block) * i / (BLOCKS - 1), block));
    }
    let mut buf = vec![0u8; EDGE as usize];
    for (offset, size) in regions {
        let chunk = &mut buf[..size as usize];
        read_exact_at(src, offset, chunk)?;
        h.feed(&offset.to_le_bytes());
        h.feed(chunk);
    }
    Ok(h.finish())
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    (v >> 1) as i64 ^ -((v & 1) as i64)
}

/// Lesezeiger über untrusted Bytes: jeder Zugriff ist geprüft.
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Result<u8, VideoError> {
        let b = *self
            .data
            .get(self.at)
            .ok_or_else(|| corrupt("abgeschnitten"))?;
        self.at += 1;
        Ok(b)
    }

    fn take(&mut self, n: usize) -> Result<&[u8], VideoError> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.data.len());
        let end = end.ok_or_else(|| corrupt("abgeschnitten"))?;
        let s = &self.data[self.at..end];
        self.at = end;
        Ok(s)
    }

    fn u16(&mut self) -> Result<u16, VideoError> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().unwrap_or([0; 2]),
        ))
    }

    fn u32(&mut self) -> Result<u32, VideoError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().unwrap_or([0; 4]),
        ))
    }

    fn u64(&mut self) -> Result<u64, VideoError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().unwrap_or([0; 8]),
        ))
    }

    fn varint(&mut self) -> Result<u64, VideoError> {
        let mut v = 0u64;
        for shift in (0..70).step_by(7) {
            let b = self.byte()?;
            // Die zehnte Stelle darf nur das oberste Bit beitragen.
            if shift == 63 && b > 1 {
                return Err(corrupt("varint zu lang"));
            }
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(corrupt("varint zu lang"))
    }

    fn signed(&mut self) -> Result<i64, VideoError> {
        Ok(unzigzag(self.varint()?))
    }
}

/// Schreibt den Index (Binärform) für den Durchlauf `scan`; `starts[k]`: Bild `k` ist ein Startpunkt.
fn encode(scan: &Scan, file_len: u64, fingerprint: u64, starts: &[bool]) -> Vec<u8> {
    let map = &scan.map;
    let mut out = Vec::with_capacity(HEADER + map.extents.len() * 6 + scan.aus.len() * 6 + 64);
    out.extend_from_slice(MAGIC);
    let h264 = scan.codec == Codec::H264AnnexB;
    out.extend_from_slice(&(if h264 { VERSION_H264 } else { VERSION }).to_le_bytes());
    out.push(match map.kind {
        MapKind::Contiguous => CONTAINER_PS,
        MapKind::Ts { .. } => CONTAINER_TS,
    });
    out.push(u8::from(h264));
    out.extend_from_slice(&file_len.to_le_bytes());
    out.extend_from_slice(&fingerprint.to_le_bytes());
    out.extend_from_slice(&(scan.rate.0 as u32).to_le_bytes());
    out.extend_from_slice(&(scan.rate.1 as u32).to_le_bytes());
    if let MapKind::Ts { pid, stride, lead } = map.kind {
        out.extend_from_slice(&pid.to_le_bytes());
        out.extend_from_slice(&(stride as u16).to_le_bytes());
        out.push(lead as u8);
    }
    put_varint(&mut out, map.total);
    put_varint(&mut out, map.extents.len() as u64);
    put_varint(&mut out, scan.aus.len() as u64);
    let (mut prev_virt, mut prev_file, mut prev_pts) = (0u64, 0u64, 0i64);
    for e in &map.extents {
        let skip = u64::from(e.skip);
        let mut b = u8::from(e.pts != NO_TS) | u8::from(e.dts != NO_TS) << 1;
        b |= (skip.min(63) as u8) << 2;
        out.push(b);
        if skip >= 63 {
            put_varint(&mut out, skip - 63);
        }
        let d_virt = e.virt - prev_virt;
        put_varint(&mut out, d_virt);
        let d_file = e.file as i64 - prev_file as i64;
        put_varint(&mut out, zigzag(d_file - d_virt as i64));
        if e.pts != NO_TS {
            put_varint(&mut out, zigzag(e.pts - prev_pts));
            prev_pts = e.pts;
            if e.dts != NO_TS {
                put_varint(&mut out, zigzag(e.pts - e.dts));
            }
        }
        (prev_virt, prev_file) = (e.virt, e.file);
    }
    let mut prev_start = 0u64;
    for (k, au) in scan.aus.iter().enumerate() {
        put_varint(&mut out, au.start - prev_start);
        put_varint(&mut out, au.picture - au.start);
        let gop = match au.gop_closed {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        out.push(au.coding_type | gop << 3 | u8::from(starts[k]) << 5);
        prev_start = au.start;
    }
    let mut h = Fnv::new();
    h.feed(&out);
    out.extend_from_slice(&h.finish().to_le_bytes());
    out
}

/// Erzeugt den Index für `src` (ein Durchlauf über die ganze Datei; keine Größengrenze). Dieselben
/// Ablehnungen wie beim Hashen ohne Index (`unsupported:…`); MP4/MOV, Matroska und MXF brauchen keinen
/// Index (`unsupported:index_not_needed`). Das Ergebnis ist deterministisch (gleiche Datei, gleiche
/// Bytes) und wird vor der Rückgabe gegen den Durchlauf geprüft.
pub fn create(src: &dyn ByteSource) -> Result<Vec<u8>, VideoError> {
    let len = src.len();
    let print = fingerprint(src)?;
    let scan = demux::scan_es(src, u64::MAX)?;
    let (track, aus) = track_from_scan(scan, None)?;
    let map = track
        .es_map
        .clone()
        .ok_or_else(|| VideoError::Decode("Index: keine Elementarstrom-Abbildung".into()))?;
    // Je Bild: Startpunkt für Teile, wie `Mpeg2Decoder::part_range` es sonst aus dem Paketkopf liest.
    // H.264: Startpunkt = IDR, schon im Durchlauf bestimmt; keine verworfenen Bilder.
    let mut starts = Vec::with_capacity(aus.len());
    let drops = if track.codec == Codec::H264AnnexB {
        starts.extend(aus.iter().map(|au| au.intra));
        Vec::new()
    } else {
        let mapped = MappedSource::new(src, &map);
        for (au, sample) in aus.iter().zip(&track.samples) {
            starts.push(au.intra && mpeg2::is_start_point(&mapped, sample)?);
        }
        // Die am Anfang verworfenen B-Bilder liest ein Aufruf ohne Index aus den Paketköpfen
        // (`leading_drops`); aus dem Index rechnet sie `track_from_scan`. Beides muss dasselbe sein.
        mpeg2::leading_drops(&mapped, &track.samples)?
    };
    let scan = Scan {
        container: track.container,
        map: (*map).clone(),
        aus,
        rate: track
            .avg_frame_rate
            .ok_or_else(|| VideoError::Decode("Index: keine Bildrate".into()))?,
        codec: track.codec,
    };
    let bytes = encode(&scan, len, print, &starts);
    // Selbstprüfung: der Index muss dieselbe Pakettabelle ergeben wie der Durchlauf.
    let again = open(src, &bytes)?;
    let same = again.samples.len() == track.samples.len()
        && again.samples.iter().zip(&track.samples).all(|(a, b)| {
            (a.offset, a.size, a.pts, a.flags & 1) == (b.offset, b.size, b.pts, b.flags & 1)
        })
        && again.time_shift == track.time_shift
        && again
            .samples
            .iter()
            .enumerate()
            .filter(|(_, s)| s.flags & DISCARD != 0)
            .map(|(i, _)| i)
            .eq(drops.iter().copied());
    if !same {
        return Err(VideoError::unsupported(
            "index_drops",
            "Zeitindex und Paketköpfe widersprechen sich (führende B-Bilder)",
        ));
    }
    Ok(bytes)
}

/// Der Index als Text (Base64, eine Zeile): so gespeichert und in der JSON-Schnittstelle übergeben.
pub fn create_text(src: &dyn ByteSource) -> Result<String, VideoError> {
    Ok(oxiframe_core::base64::encode(&create(src)?))
}

/// Text (Base64, Leerraum an den Rändern erlaubt) → Binärform des Index.
pub fn decode_text(text: &str) -> Result<Vec<u8>, VideoError> {
    let text = text.trim();
    if text.len() > MAX_INDEX_BYTES / 3 * 4 + 8 {
        return Err(corrupt("zu groß"));
    }
    oxiframe_core::base64::decode(text).map_err(|e| corrupt(&format!("Base64: {e}")))
}

/// Liest und prüft den Index gegen `src` und baut die Pakettabelle, ohne die Datei zu durchlaufen
/// (gelesen werden nur die Stichproben des Fingerabdrucks). Fehler: `invalid:index_corrupt`,
/// `unsupported:index_version`, `invalid:index_mismatch`, sonst die Ablehnungen von `pes::track_from_scan`.
pub fn open(src: &dyn ByteSource, bytes: &[u8]) -> Result<demux::Track, VideoError> {
    if bytes.len() > MAX_INDEX_BYTES {
        return Err(corrupt("zu groß"));
    }
    if bytes.len() < HEADER + 8 || bytes[..4] != MAGIC[..] {
        return Err(corrupt("kein Index"));
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != VERSION && version != VERSION_H264 {
        return Err(VideoError::unsupported(
            "index_version",
            &format!("Version {version}, bekannt sind {VERSION} und {VERSION_H264}"),
        ));
    }
    let h264 = version == VERSION_H264;
    let (body, tail) = bytes.split_at(bytes.len() - 8);
    let mut h = Fnv::new();
    h.feed(body);
    if h.finish().to_le_bytes() != tail {
        return Err(corrupt("Prüfsumme"));
    }
    let mut r = Reader { data: body, at: 6 };
    let container = r.byte()?;
    let codec_byte = r.byte()?;
    if codec_byte != u8::from(h264)
        || !matches!(container, CONTAINER_PS | CONTAINER_TS)
        || (h264 && container != CONTAINER_TS)
    {
        return Err(corrupt("Kopf"));
    }
    let file_len = r.u64()?;
    let print = r.u64()?;
    let (num, den) = (i64::from(r.u32()?), i64::from(r.u32()?));
    if file_len != src.len() {
        return Err(mismatch(&format!(
            "Dateigröße {} statt {file_len}",
            src.len()
        )));
    }
    if fingerprint(src)? != print {
        return Err(mismatch("Fingerabdruck der Datei"));
    }
    if num <= 0 || den <= 0 || num > 1 << 20 || den > 1 << 20 {
        return Err(corrupt("Bildrate"));
    }
    let kind = if container == CONTAINER_TS {
        let pid = r.u16()?;
        let stride = u32::from(r.u16()?);
        let lead = u32::from(r.byte()?);
        if pid >= 0x2000 || !matches!((stride, lead), (188, 0) | (192, 4)) {
            return Err(corrupt("Transportstrom-Parameter"));
        }
        MapKind::Ts { pid, stride, lead }
    } else {
        MapKind::Contiguous
    };
    let total = r.varint()?;
    let n_ext = r.varint()?;
    let n_au = r.varint()?;
    let rest = (r.data.len() - r.at) as u64;
    // Jeder Eintrag braucht mindestens 3 Bytes: so ist die Allokation durch die Eingabe begrenzt.
    if n_ext == 0
        || n_au == 0
        || n_ext > MAX_PES as u64
        || n_au > demux::MAX_SAMPLES
        || n_ext.saturating_add(n_au).saturating_mul(3) > rest
        || total == 0
        || total > file_len
    {
        return Err(corrupt("Zahlen"));
    }
    let mut extents = Vec::with_capacity(n_ext as usize);
    let (mut prev_virt, mut prev_file, mut prev_pts) = (0u64, 0u64, 0i64);
    for i in 0..n_ext {
        let b = r.byte()?;
        let (has_pts, has_dts) = (b & 1 != 0, b & 2 != 0);
        let mut skip = u64::from(b >> 2);
        if skip == 63 {
            skip = r.varint()?.saturating_add(63);
        }
        if (has_dts && !has_pts) || !(9..=9 + 255).contains(&skip) {
            return Err(corrupt("PES-Kopf"));
        }
        let d_virt = r.varint()?;
        let virt = prev_virt
            .checked_add(d_virt)
            .filter(|&v| v <= total && (i > 0 || v == 0))
            .ok_or_else(|| corrupt("Elementarstrom-Offset"))?;
        let over = r.signed()?;
        let file = i64::try_from(d_virt)
            .ok()
            .and_then(|d| d.checked_add(over))
            .and_then(|d| i64::try_from(prev_file).ok()?.checked_add(d))
            .and_then(|f| u64::try_from(f).ok())
            .filter(|&f| {
                f < file_len
                    && (matches!(kind, MapKind::Ts { .. }) || f >= skip)
                    && (i == 0 || f > prev_file)
            })
            .ok_or_else(|| corrupt("Dateioffset"))?;
        if let MapKind::Ts { stride, .. } = kind
            && file % u64::from(stride) != 0
        {
            return Err(corrupt("Paketraster"));
        }
        let (mut pts, mut dts) = (NO_TS, NO_TS);
        if has_pts {
            pts = prev_pts
                .checked_add(r.signed()?)
                .filter(|p| (0..1 << 33).contains(p))
                .ok_or_else(|| corrupt("PTS"))?;
            prev_pts = pts;
            if has_dts {
                dts = pts
                    .checked_sub(r.signed()?)
                    .filter(|d| (0..1 << 33).contains(d))
                    .ok_or_else(|| corrupt("DTS"))?;
            }
        }
        extents.push(Extent {
            virt,
            file,
            skip: skip as u32,
            pts,
            dts,
        });
        (prev_virt, prev_file) = (virt, file);
    }
    let mut aus: Vec<Au> = Vec::with_capacity(n_au as usize);
    let mut starts = Vec::with_capacity(n_au as usize);
    let mut prev_start = 0u64;
    for k in 0..n_au {
        let start = prev_start
            .checked_add(r.varint()?)
            .filter(|&s| s < total && (k > 0 || s == 0))
            .ok_or_else(|| corrupt("Bildanfang"))?;
        let picture = start
            .checked_add(r.varint()?)
            .filter(|&p| p < total)
            .ok_or_else(|| corrupt("Bildstartcode"))?;
        let b = r.byte()?;
        let coding_type = b & 7;
        let gop_closed = match b >> 3 & 3 {
            0 => None,
            1 => Some(false),
            2 => Some(true),
            _ => return Err(corrupt("GOP")),
        };
        let valid = if h264 {
            matches!(coding_type, 1 | 2) && gop_closed.is_none()
        } else {
            (1..=4).contains(&coding_type)
        };
        if !valid || b >> 6 != 0 {
            return Err(corrupt("Bildtyp"));
        }
        if let Some(prev) = aus.last()
            && (start <= prev.start || start <= prev.picture)
        {
            return Err(corrupt("Bildreihenfolge"));
        }
        starts.push(b >> 5 & 1 != 0);
        aus.push(Au {
            start,
            picture,
            intra: if h264 {
                coding_type == 1
            } else {
                matches!(coding_type, 1 | 4)
            },
            coding_type,
            gop_closed,
        });
        prev_start = start;
    }
    if r.at != r.data.len() {
        return Err(corrupt("Rest nach den Bildern"));
    }
    let map = EsMap {
        kind,
        extents,
        total,
        verify: true,
    };
    let container = if container == CONTAINER_TS {
        "mpegts"
    } else {
        "mpegps"
    };
    let scan = Scan {
        container,
        map,
        aus,
        rate: (num, den),
        codec: if h264 {
            Codec::H264AnnexB
        } else {
            Codec::Mpeg2
        },
    };
    Ok(track_from_scan(scan, Some(&starts))?.0)
}
