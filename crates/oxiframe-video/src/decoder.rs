//! Codec-neutrale Schnittstelle zwischen Pipeline und Bilddekodern.
//!
//! Die Pipeline (`pipeline.rs`) kennt nur Pakete und [`Decoded`]-Bilder; alles Codec-spezifische
//! (NAL-Zerlegung und Parametersätze bei H.264, Zugriffseinheiten und Bildumordnung bei MPEG-2,
//! Prüfung des Stroms, Nicht-Referenz-Erkennung, Teilgrenzen) steckt hinter [`PacketDecoder`].
//! Implementierungen: [`H264Decoder`] (hier) und `mpeg2::Mpeg2Decoder`.

use rust_h264::decoder::{ChromaFormat, Frame, OrderedDecoder};
use std::collections::BTreeMap;

use rust_h264::nal::{NalUnit, NalUnitType, parse_avcc, parse_avcc_config};
use rust_h264::pps::{Pps, parse_pps};
use rust_h264::sps::{Sps, parse_sps};

use crate::VideoError;
use crate::demux::{KEY, Sample};
use crate::geometry::Transform;
use crate::source::{ByteSource, read_exact_at};
use crate::yuv::Subsampling;

/// Ein dekodiertes Bild in Anzeigereihenfolge, Ebenen eng gepackt.
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    /// `None`: Unterabtastung, die die Kette nicht umrechnen kann (4:4:4, Grau).
    pub subsampling: Option<Subsampling>,
    pub bit_depth: u8,
    /// 8 Bit: die Ebenen Y, U, V; sonst leer.
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    /// 10 Bit: die Rohproben (0..=1023) von Y, U, V; sonst leer. Die Pipeline rundet sie je nach Wandlungspfad
    /// ([`round_luma_10bit`], [`round_chroma_10bit`]) oder reicht sie dem allgemeinen Pfad (`swscale.rs`) durch.
    pub y_wide: Vec<u16>,
    pub u_wide: Vec<u16>,
    pub v_wide: Vec<u16>,
}

/// Bilder, die ein Aufruf liefert: (Bild, Etikett). Das Etikett ist die Nummer des Pakets, mit dem
/// das Bild eingespeist wurde (wie `meta` bei `rust_h264`), damit die Pipeline Zeit und Rang findet.
pub type Output = Vec<(Decoded, u32)>;

/// Dekoder für die Pakete eines Videostroms.
pub trait PacketDecoder {
    /// Speist Paket `index` ein (`sample`, Inhalt über `src` lesen). `may_skip`: Die Pipeline
    /// braucht dieses Bild nicht (Überspring-Modus, nicht gewählt); ein Dekoder darf es dann
    /// weglassen, **wenn es kein Referenzbild ist** (sonst muss er dekodieren). Rückgabe: `true`,
    /// wenn das Paket dekodiert wurde, `false`, wenn es übersprungen wurde.
    fn decode(
        &mut self,
        src: &dyn ByteSource,
        index: u32,
        sample: &Sample,
        may_skip: bool,
        out: &mut Output,
    ) -> Result<bool, VideoError>;

    /// Ende des Stroms: zurückgehaltene Bilder ausgeben. `Err`: die Ausgabe passt nicht zu dem, was die Kette
    /// erwartet (HEVC: Bildzahlprüfung).
    fn flush(&mut self, out: &mut Output) -> Result<(), VideoError>;

    /// Vorabprüfung für Läufe, in denen die Kette Bildnummern aus der Pakettabelle ableitet (Überspringen, Teile):
    /// Ein Paket muss ein Bild ergeben. `Err(unsupported)`, wenn der Strom das verletzt. Vorgabe: nichts zu prüfen.
    fn check_rank_based(
        &mut self,
        _src: &dyn ByteSource,
        _samples: &[Sample],
    ) -> Result<(), VideoError> {
        Ok(())
    }

    /// Paketbereich `[start, ende)` von Teil `k` von `parts` (Päckchen): Gruppen aufeinanderfolgender
    /// Keyframes. Pakete vor `start`, die der Dekoder als Vorlauf braucht, liegen in `[warmup, start)`
    /// (ihre Bilder werden verworfen). Rückgabe `(warmup, start, ende)`.
    fn part_range(
        &self,
        src: &dyn ByteSource,
        samples: &[Sample],
        k: u32,
        parts: u32,
    ) -> Result<(usize, usize, usize), VideoError>;
}

/// Prüft `k < parts` für alle Dekoder gleich.
pub(crate) fn check_part(k: u32, parts: u32) -> Result<(), VideoError> {
    if parts == 0 || k >= parts {
        return Err(VideoError::invalid(
            "Teil k muss kleiner als die Zahl der Teile sein",
        ));
    }
    Ok(())
}

/// H.264 aus MP4/Matroska-Paketen (`avcC`, längenpräfixierte NAL-Einheiten).
pub struct H264Decoder {
    decoder: OrderedDecoder<u32>,
    length_size: usize,
    first_slice: bool,
    /// Erwartete SEI-Drehung jedes Pakets (aus dem ersten Paket, siehe [`H264Decoder::probe_first`]).
    expected: Transform,
    /// Bytes vor jedem Paket (Matroska-Header-Stripping), siehe `Track::packet_prefix`.
    prefix: Vec<u8>,
    buf: Vec<u8>,
    /// Parametersätze der `avcC` (Typ, RBSP) für die Vorabprüfung.
    config_nals: Vec<(NalUnitType, Vec<u8>)>,
}

/// Was der Dekoder vor dem ersten Bild aus dem ersten Paket braucht.
pub struct FirstPacket {
    /// SEI-Drehung des Stroms (gilt für jedes Paket, sonst `unsupported:rotation`).
    pub transform: Transform,
    /// Erste SPS im Strom, falls das Paket eine enthält (`avc3`/Matroska ohne SPS in der `avcC`).
    pub sps_rbsp: Option<Vec<u8>>,
}

impl H264Decoder {
    /// `config`: bereits geprüfte `avcC`-Daten; die Parametersätze gehen sofort an den Dekoder.
    pub fn new(avcc: &[u8], prefix: &[u8]) -> Result<Self, VideoError> {
        let config =
            parse_avcc_config(avcc).map_err(|e| VideoError::Invalid(format!("avcC: {e}")))?;
        let mut decoder: OrderedDecoder<u32> = OrderedDecoder::new();
        for nal in config.sps_nals.iter().chain(&config.pps_nals) {
            decoder
                .decode_nal_with_meta(nal, u32::MAX)
                .map_err(|e| VideoError::Decode(format!("Parametersatz: {e}")))?;
        }
        Ok(Self {
            decoder,
            length_size: config.length_size,
            first_slice: true,
            expected: Transform::None,
            prefix: prefix.to_vec(),
            buf: Vec::new(),
            config_nals: config
                .sps_nals
                .iter()
                .chain(&config.pps_nals)
                .map(|n| (n.nal_unit_type, n.rbsp.to_vec()))
                .collect(),
        })
    }

    /// Liest Paket `sample` (mit vorangestelltem Header) in den Puffer.
    fn load(&mut self, src: &dyn ByteSource, sample: &Sample) -> Result<(), VideoError> {
        let head = self.prefix.len();
        self.buf.clear();
        self.buf.extend_from_slice(&self.prefix);
        self.buf.resize(head + sample.size as usize, 0);
        read_exact_at(src, sample.offset, &mut self.buf[head..])
    }

    /// Liest das erste Paket: die Drehung, die die SEI für den ganzen Strom angibt, und die erste SPS im
    /// Strom. Parametersätze des Pakets gehen schon jetzt an den Dekoder: Ein Teil (`--part k/K`) beginnt
    /// an einem späteren IDR und sähe sie sonst nicht, wenn der Strom sie nur einmal am Anfang trägt.
    pub fn probe_first(
        &mut self,
        src: &dyn ByteSource,
        first: &Sample,
    ) -> Result<FirstPacket, VideoError> {
        self.load(src, first)?;
        let nals = parse_avcc(&self.buf, self.length_size);
        self.expected = packet_transform(&nals)?;
        let mut sps = None;
        for nal in &nals {
            if matches!(nal.nal_unit_type, NalUnitType::Sps | NalUnitType::Pps) {
                self.decoder
                    .decode_nal_with_meta(nal, u32::MAX)
                    .map_err(|e| VideoError::Decode(format!("Parametersatz: {e}")))?;
                if sps.is_none() && nal.nal_unit_type == NalUnitType::Sps {
                    sps = Some(nal.rbsp.to_vec());
                }
            }
        }
        Ok(FirstPacket {
            transform: self.expected,
            sps_rbsp: sps,
        })
    }
}

/// 10-Bit-Ebene (2 Bytes je Probe, little endian) als Proben.
fn samples_10bit(plane: &[u8]) -> Vec<u16> {
    plane
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u16::from_le_bytes(*p))
        .collect()
}

/// Luma von 10 Bit wie swscale auf die 8-Bit-Skala bringen, wenn es den Tabellenpfad nimmt
/// (`yuv2rgb_1_c`/`_X_c`, Zwischenwert `Probe << 5`): `(x + 2) >> 2`, höchstens 256.
pub fn round_luma_10bit(plane: &[u16]) -> Vec<u16> {
    plane.iter().map(|&p| (p + 2) >> 2).collect()
}

/// Chroma: swscale indiziert Tabellen mit `U + 512`, die Einträge ab 255 sind gleich dem von 255; also ist
/// `min(255, ·)` gleichwertig.
pub fn round_chroma_10bit(plane: &[u16]) -> Vec<u8> {
    plane
        .iter()
        .map(|&p| ((p + 2) >> 2).min(255) as u8)
        .collect()
}

fn to_decoded(frame: Frame) -> Decoded {
    let depth = frame.bit_depth;
    let wide = depth != 8;
    Decoded {
        width: frame.width,
        height: frame.height,
        subsampling: Some(match frame.chroma_format {
            ChromaFormat::Yuv420 => Subsampling::Yuv420,
            ChromaFormat::Yuv422 => Subsampling::Yuv422,
        }),
        bit_depth: depth,
        y_wide: if wide {
            samples_10bit(&frame.y)
        } else {
            Vec::new()
        },
        u_wide: if wide {
            samples_10bit(&frame.u)
        } else {
            Vec::new()
        },
        v_wide: if wide {
            samples_10bit(&frame.v)
        } else {
            Vec::new()
        },
        y: if wide { Vec::new() } else { frame.y },
        u: if wide { Vec::new() } else { frame.u },
        v: if wide { Vec::new() } else { frame.v },
    }
}

/// Nimmt SPS/PPS in die Tabellen auf (Lesefehler: Satz ignorieren, der Dekoder meldet sie später).
fn feed_params(
    kind: NalUnitType,
    rbsp: &[u8],
    sps: &mut BTreeMap<u32, Sps>,
    pps: &mut BTreeMap<u32, Pps>,
) {
    if kind == NalUnitType::Sps {
        if let Ok(s) = parse_sps(rbsp) {
            sps.insert(s.seq_parameter_set_id, s);
        }
    } else if kind == NalUnitType::Pps {
        // Der PPS-Kopf trägt die SPS-Nummer; zur Auswertung muss die SPS vorliegen.
        for s in sps.values() {
            if let Ok(p) = parse_pps(rbsp, Some(s))
                && p.seq_parameter_set_id == s.seq_parameter_set_id
            {
                pps.insert(p.pic_parameter_set_id, p);
                break;
            }
        }
    }
}

/// Bitleser für den Kopf eines Slices (nur `ue(v)` und wenige Bits; Lesefehler: `None`).
struct HeadBits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl HeadBits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let b = *self.data.get(self.pos / 8)? >> (7 - self.pos % 8) & 1;
        self.pos += 1;
        Some(u32::from(b))
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0u32, |v, _| Some(v << 1 | self.bit()?))
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u64 << zeros) - 1 + u64::from(self.bits(zeros)?)) as u32)
    }
}

/// Aus dem Anfang eines Slice-Kopfes (RBSP ohne NAL-Kopfbyte): `(field_pic_flag, bottom_field_flag)`.
/// `None`: Kopf nicht lesbar oder Parametersatz unbekannt (dann entscheidet der Dekoder).
fn slice_field(
    rbsp: &[u8],
    sps: &BTreeMap<u32, Sps>,
    pps: &BTreeMap<u32, Pps>,
) -> Option<(bool, bool)> {
    let mut r = HeadBits { data: rbsp, pos: 0 };
    r.ue()?; // first_mb_in_slice
    r.ue()?; // slice_type
    let pps = pps.get(&r.ue()?)?;
    let sps = sps.get(&pps.seq_parameter_set_id)?;
    if sps.frame_mbs_only_flag {
        return Some((false, false));
    }
    r.bits(sps.log2_max_frame_num_minus4 + 4)?; // frame_num
    let field = r.bit()? == 1;
    Some((field, field && r.bit()? == 1))
}

/// Entfernt die Emulation-Prevention-Bytes (`00 00 03`).
fn unescape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for &b in data {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

fn is_slice(n: &NalUnit) -> bool {
    matches!(n.nal_unit_type, NalUnitType::Slice | NalUnitType::SliceIdr)
}

impl PacketDecoder for H264Decoder {
    fn decode(
        &mut self,
        src: &dyn ByteSource,
        index: u32,
        sample: &Sample,
        may_skip: bool,
        out: &mut Output,
    ) -> Result<bool, VideoError> {
        self.load(src, sample)?;
        let nals = parse_avcc(&self.buf, self.length_size);
        if packet_transform(&nals)? != self.expected {
            return Err(VideoError::unsupported(
                "rotation",
                "H.264-SEI Display Orientation wechselt im Strom",
            ));
        }
        let skip = may_skip
            && nals.iter().any(is_slice)
            && nals
                .iter()
                .filter(|n| is_slice(n))
                .all(|n| n.nal_ref_idc == 0);
        let mut fed_slice = false;
        for nal in &nals {
            if is_slice(nal) {
                if skip {
                    continue;
                }
                if self.first_slice {
                    if nal.nal_unit_type != NalUnitType::SliceIdr {
                        return Err(VideoError::unsupported(
                            "no_leading_idr",
                            "Strom beginnt nicht mit IDR",
                        ));
                    }
                    self.first_slice = false;
                }
                fed_slice = true;
            }
            if let NalUnitType::Other(t) = nal.nal_unit_type
                && matches!(t, 14 | 15 | 20)
            {
                return Err(VideoError::unsupported("svc_mvc", &format!("NAL {t}")));
            }
            let frames = self
                .decoder
                .decode_nal_with_meta(nal, index)
                .map_err(|e| VideoError::Decode(format!("Paket {index}: {e}")))?;
            out.extend(frames.into_iter().map(|(f, m)| (to_decoded(f), m)));
        }
        Ok(fed_slice)
    }

    fn check_rank_based(
        &mut self,
        src: &dyn ByteSource,
        samples: &[Sample],
    ) -> Result<(), VideoError> {
        // Feldbilder (`field_pic_flag`) kommen in MP4/Matroska meist als ein Paket je Halbbild; zwei Pakete
        // ergeben dann ein Ausgabebild, und der Rang aus der Pakettabelle (Paket = Bild) stimmt nicht mehr.
        let mut sps = BTreeMap::new();
        let mut pps = BTreeMap::new();
        let mut interlaced = self.config_nals.is_empty();
        for (kind, rbsp) in &self.config_nals {
            feed_params(*kind, rbsp, &mut sps, &mut pps);
        }
        interlaced |= sps.values().any(|s| !s.frame_mbs_only_flag);
        if !interlaced {
            return Ok(());
        }
        // Nur Köpfe lesen (Länge, Typ, Anfang des Slice-Kopfes), wie `part_range`; Parametersätze ganz.
        let (length_size, prefix) = (self.length_size, &self.prefix);
        for (i, sample) in samples.iter().enumerate() {
            let total = (prefix.len() + sample.size as usize) as u64;
            let mut pos = 0u64;
            let mut parities = 0u8;
            while pos + (length_size as u64) < total {
                let mut head = [0u8; 5];
                read_virtual(src, prefix, sample, pos, &mut head[..=length_size])?;
                let len = head[..length_size]
                    .iter()
                    .fold(0u64, |acc, &b| acc << 8 | u64::from(b));
                let body = pos + length_size as u64;
                let avail = len.min(total - body);
                let kind = match head[length_size] & 0x1f {
                    7 => Some((NalUnitType::Sps, 4096)),
                    8 => Some((NalUnitType::Pps, 4096)),
                    1 | 5 => Some((NalUnitType::Slice, 32)),
                    _ => None,
                };
                // Slices: nur der Anfang; Parametersätze ganz (zu große werden ignoriert).
                if let Some((kind, max)) = kind
                    && avail >= 1
                    && (kind == NalUnitType::Slice || avail <= max)
                {
                    let mut nal = vec![0u8; avail.min(max) as usize];
                    read_virtual(src, prefix, sample, body, &mut nal)?;
                    let rbsp = unescape(&nal[1..]);
                    if kind == NalUnitType::Slice {
                        if let Some((true, bottom)) = slice_field(&rbsp, &sps, &pps) {
                            parities |= 1 << u8::from(bottom);
                        }
                    } else {
                        feed_params(kind, &rbsp, &mut sps, &mut pps);
                    }
                }
                pos = body.saturating_add(len);
            }
            if parities == 1 || parities == 2 {
                return Err(VideoError::unsupported(
                    "skip_field_pictures",
                    &format!(
                        "Paket {i} enthält nur ein Halbbild (Feldbild); Bildnummern aus der Pakettabelle sind unzuverlässig"
                    ),
                ));
            }
        }
        Ok(())
    }

    fn flush(&mut self, out: &mut Output) -> Result<(), VideoError> {
        out.extend(
            self.decoder
                .flush_with_meta()
                .into_iter()
                .map(|(f, m)| (to_decoded(f), m)),
        );
        Ok(())
    }

    fn part_range(
        &self,
        src: &dyn ByteSource,
        samples: &[Sample],
        k: u32,
        parts: u32,
    ) -> Result<(usize, usize, usize), VideoError> {
        check_part(k, parts)?;
        // Nur IDR-Pakete taugen als Grenze (bei Open GOP sind Keyframes auch I-Bilder ohne IDR, deren
        // führende B-Bilder die vorige Gruppe brauchen). Gelesen werden nur die NAL-Köpfe der
        // Keyframe-Pakete (Länge + Typbyte), bis zum ersten Slice.
        let length_size = self.length_size;
        let prefix = &self.prefix;
        let mut keys = vec![0];
        let mut head = [0u8; 5];
        for (i, s) in samples.iter().enumerate().skip(1) {
            if s.flags & KEY == 0 {
                continue;
            }
            let mut pos = 0u64;
            // Paketbytes wie der Dekoder sie sieht: Vorspann (Header-Stripping) und gespeicherte Bytes.
            let virtual_size = (prefix.len() + s.size as usize) as u64;
            while pos + (length_size as u64) < virtual_size {
                let head = &mut head[..length_size + 1];
                read_virtual(src, prefix, s, pos, head)?;
                let len = head[..length_size]
                    .iter()
                    .fold(0u64, |acc, &b| acc << 8 | b as u64);
                match head[length_size] & 0x1f {
                    5 => {
                        keys.push(i);
                        break;
                    }
                    1..=4 => break,
                    _ => pos += length_size as u64 + len,
                }
            }
        }
        let (n, k, parts) = (keys.len() as u64, k as u64, parts as u64);
        let (a, b) = ((n * k / parts) as usize, (n * (k + 1) / parts) as usize);
        let at = |j: usize| keys.get(j).copied().unwrap_or(samples.len());
        let start = at(a);
        // H.264: die Teilgrenzen sind IDR, kein Vorlauf nötig.
        Ok((start, start, at(b)))
    }
}

/// Liest `out.len()` Bytes ab Stelle `pos` des Pakets, wie der Dekoder es sieht: `prefix` (Matroska-
/// Header-Stripping), danach die gespeicherten Bytes ab `sample.offset`. Der Aufrufer bleibt innerhalb
/// von `prefix.len() + sample.size`.
pub(crate) fn read_virtual(
    src: &dyn ByteSource,
    prefix: &[u8],
    sample: &Sample,
    pos: u64,
    out: &mut [u8],
) -> Result<(), VideoError> {
    let head = (prefix.len() as u64)
        .saturating_sub(pos)
        .min(out.len() as u64) as usize;
    if head > 0 {
        let from = pos as usize;
        out[..head].copy_from_slice(&prefix[from..from + head]);
    }
    if head < out.len() {
        let stored = pos + head as u64 - prefix.len() as u64;
        read_exact_at(src, sample.offset + stored, &mut out[head..])?;
    }
    Ok(())
}

/// Drehung/Spiegelung, die eine SEI-NAL (RBSP, Typ 6) per „Display Orientation“ (payloadType 47)
/// angibt und die ffmpeg als Display Matrix ans Bild hängt (die CLI dreht dann per
/// `transpose`/`hflip`/`vflip`). `Ok(None)`: keine Nachricht dieses Typs. `Ok(Some(t))`: die letzte
/// Nachricht gilt (wie `decode_display_orientation`, die Felder werden überschrieben); aufgehoben
/// (`cancel_flag`) oder neutral ist `Some(Transform::None)`. `Err`: nicht auswertbar oder keine
/// Drehung in Vierteldrehungen. Kostet nur einen Lauf über die Nachrichtenköpfe.
fn sei_orientation(rbsp: &[u8]) -> Result<Option<Transform>, &'static str> {
    let mut i = 0;
    let mut result = None;
    // Mindestens Typ und Größe plus ein Byte; ein Rest aus dem Abschlussbyte 0x80 ist kein Eintrag.
    while i + 2 < rbsp.len() || (i + 2 == rbsp.len() && rbsp[i] != 0x80) {
        let mut ty = 0usize;
        while i < rbsp.len() && rbsp[i] == 0xFF {
            ty += 255;
            i += 1;
        }
        let Some(&t) = rbsp.get(i) else {
            return Ok(result);
        };
        ty += t as usize;
        i += 1;
        let mut size = 0usize;
        while i < rbsp.len() && rbsp[i] == 0xFF {
            size += 255;
            i += 1;
        }
        let Some(&s) = rbsp.get(i) else {
            return Ok(result);
        };
        size += s as usize;
        i += 1;
        if ty == 47 {
            let p = rbsp.get(i..).unwrap_or(&[]);
            let p = &p[..p.len().min(size)];
            if p.len() < 3 {
                return Err("SEI Display Orientation nicht auswertbar");
            }
            result = Some(if p[0] & 0x80 != 0 {
                Transform::None // display_orientation_cancel_flag
            } else {
                let (hflip, vflip) = (p[0] & 0x40 != 0, p[0] & 0x20 != 0);
                let angle =
                    (u32::from(p[0] & 0x1F) << 11) | (u32::from(p[1]) << 3) | u32::from(p[2] >> 5);
                Transform::from_sei(hflip, vflip, angle)?
            });
        }
        i = i.saturating_add(size);
    }
    Ok(result)
}

/// Drehung des Bilds eines Pakets nach der SEI: ffmpeg wertet die SEI-NALs vor dem ersten Slice des
/// Pakets aus (danach hat es die Bildeigenschaften schon gesetzt); eine Drehung dahinter ist nicht
/// nachgebaut (`unsupported:rotation`).
fn packet_transform(nals: &[NalUnit]) -> Result<Transform, VideoError> {
    let mut current = Transform::None;
    let mut seen_slice = false;
    for nal in nals {
        if is_slice(nal) {
            seen_slice = true;
        } else if nal.nal_unit_type == NalUnitType::Sei {
            match sei_orientation(&nal.rbsp) {
                Ok(None) => {}
                Ok(Some(t)) if !seen_slice => current = t,
                Ok(Some(Transform::None)) => {}
                Ok(Some(_)) => {
                    return Err(VideoError::unsupported(
                        "rotation",
                        "H.264-SEI Display Orientation nach dem Slice",
                    ));
                }
                Err(e) => return Err(VideoError::unsupported("rotation", e)),
            }
        }
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::{round_chroma_10bit, round_luma_10bit, sei_orientation};
    use crate::geometry::Transform;

    #[test]
    fn sei_display_orientation() {
        // payloadType 47, Größe 3: cancel=0, flips=0, Winkel 0x4000 (90 Grad), dann Abschlussbyte.
        assert_eq!(
            sei_orientation(&[47, 3, 0x08, 0x00, 0x00, 0x80]),
            Ok(Some(Transform::CClock))
        );
        // Spiegelung ohne Drehung (hflip), und vflip.
        assert_eq!(
            sei_orientation(&[47, 3, 0x40, 0, 0, 0x80]),
            Ok(Some(Transform::HFlip))
        );
        assert_eq!(
            sei_orientation(&[47, 3, 0x20, 0, 0, 0x80]),
            Ok(Some(Transform::VFlip))
        );
        // Aufgehoben (cancel_flag) oder neutral.
        assert_eq!(
            sei_orientation(&[47, 3, 0x80, 0x10, 0x00, 0x80]),
            Ok(Some(Transform::None))
        );
        assert_eq!(
            sei_orientation(&[47, 3, 0x00, 0x00, 0x00, 0x80]),
            Ok(Some(Transform::None))
        );
        // Vorgänger-Nachricht (Typ 5, Größe 2) und Typ 47 dahinter.
        assert_eq!(
            sei_orientation(&[5, 2, 1, 2, 47, 3, 0x20, 0, 0, 0x80]),
            Ok(Some(Transform::VFlip))
        );
        // Die letzte Nachricht gilt.
        assert_eq!(
            sei_orientation(&[47, 3, 0x40, 0, 0, 47, 3, 0x80, 0, 0, 0x80]),
            Ok(Some(Transform::None))
        );
        // Andere Typen, auch mit 0xFF-Verlängerung, und leere Reste.
        assert_eq!(sei_orientation(&[5, 2, 1, 2, 0x80]), Ok(None));
        assert_eq!(sei_orientation(&[0xFF, 47, 1, 0, 0x80]), Ok(None));
        assert_eq!(sei_orientation(&[]), Ok(None));
        assert_eq!(sei_orientation(&[0x80]), Ok(None));
        // Abgeschnittene Nachricht Typ 47: nicht auswertbar, also ablehnen.
        assert!(sei_orientation(&[47, 2, 0x00, 0x00]).is_err());
        assert_eq!(sei_orientation(&[47]), Ok(None));
        // Winkel kein Vielfaches von 90 Grad: ablehnen.
        assert!(sei_orientation(&[47, 3, 0x00, 0x01, 0x00, 0x80]).is_err());
    }

    #[test]
    fn ten_bit_rounding() {
        let plane = [0u16, 1, 2, 5, 6, 1021, 1022, 1023];
        // Luma: (x + 2) >> 2, bis 256 (kein Klemmen); Chroma: höchstens 255.
        assert_eq!(round_luma_10bit(&plane), [0, 0, 1, 1, 2, 255, 256, 256]);
        assert_eq!(round_chroma_10bit(&plane), [0, 0, 1, 1, 2, 255, 255, 255]);
    }
}
