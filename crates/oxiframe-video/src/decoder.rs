//! Codec-neutrale Schnittstelle zwischen Pipeline und Bilddekodern.
//!
//! Die Pipeline (`pipeline.rs`) kennt nur Pakete und [`Decoded`]-Bilder; alles Codec-spezifische
//! (NAL-Zerlegung und Parametersätze bei H.264, Zugriffseinheiten und Bildumordnung bei MPEG-2,
//! Prüfung des Stroms, Nicht-Referenz-Erkennung, Teilgrenzen) steckt hinter [`PacketDecoder`].
//! Implementierungen: [`H264Decoder`] (hier) und `mpeg2::Mpeg2Decoder`.

use rust_h264::decoder::{ChromaFormat, Frame, OrderedDecoder};
use rust_h264::nal::{NalUnit, NalUnitType, parse_avcc, parse_avcc_config};

use crate::VideoError;
use crate::demux::{KEY, Sample};
use crate::source::{ByteSource, read_exact_at};
use crate::yuv::Subsampling;

/// Ein dekodiertes Bild in Anzeigereihenfolge, Ebenen eng gepackt (8 Bit).
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    /// `None`: Unterabtastung, die die Kette nicht umrechnen kann (4:4:4, Grau).
    pub subsampling: Option<Subsampling>,
    pub bit_depth: u8,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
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

    /// Ende des Stroms: zurückgehaltene Bilder ausgeben.
    fn flush(&mut self, out: &mut Output);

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
    buf: Vec<u8>,
}

impl H264Decoder {
    /// `config`: bereits geprüfte `avcC`-Daten; die Parametersätze gehen sofort an den Dekoder.
    pub fn new(avcc: &[u8]) -> Result<Self, VideoError> {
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
            buf: Vec::new(),
        })
    }
}

fn to_decoded(frame: Frame) -> Decoded {
    Decoded {
        width: frame.width,
        height: frame.height,
        subsampling: match frame.chroma_format {
            ChromaFormat::Yuv420 => Some(Subsampling::Yuv420),
            _ => None,
        },
        bit_depth: frame.bit_depth,
        y: frame.y,
        u: frame.u,
        v: frame.v,
    }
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
        self.buf.resize(sample.size as usize, 0);
        read_exact_at(src, sample.offset, &mut self.buf)?;
        let nals = parse_avcc(&self.buf, self.length_size);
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
            if nal.nal_unit_type == NalUnitType::Sei && sei_has_rotation(&nal.rbsp) {
                return Err(VideoError::unsupported(
                    "rotation",
                    "H.264-SEI Display Orientation",
                ));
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

    fn flush(&mut self, out: &mut Output) {
        out.extend(
            self.decoder
                .flush_with_meta()
                .into_iter()
                .map(|(f, m)| (to_decoded(f), m)),
        );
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
        let mut keys = vec![0];
        let mut head = [0u8; 5];
        for (i, s) in samples.iter().enumerate().skip(1) {
            if s.flags & KEY == 0 {
                continue;
            }
            let mut pos = 0u64;
            while pos + (length_size as u64) < s.size as u64 {
                let head = &mut head[..length_size + 1];
                read_exact_at(src, s.offset + pos, head)?;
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

/// Enthält die SEI-NAL (RBSP, Typ 6) eine „Display Orientation“ (payloadType 47), die ffmpeg als
/// Display Matrix anhängt und die CLI per `transpose`/`hflip`/`vflip` umsetzt? Nicht gezählt:
/// aufgehobene (`cancel_flag`) und neutrale Angaben (keine Drehung, keine Spiegelung). Nicht
/// auswertbare Nachrichten dieses Typs zählen als Drehung. Kostet nur einen Lauf über die
/// Nachrichtenköpfe der SEI-NALs.
fn sei_has_rotation(rbsp: &[u8]) -> bool {
    let mut i = 0;
    // Mindestens Typ und Größe plus ein Byte; ein Rest aus dem Abschlussbyte 0x80 ist kein Eintrag.
    while i + 2 < rbsp.len() || (i + 2 == rbsp.len() && rbsp[i] != 0x80) {
        let mut ty = 0usize;
        while i < rbsp.len() && rbsp[i] == 0xFF {
            ty += 255;
            i += 1;
        }
        let Some(&t) = rbsp.get(i) else { return false };
        ty += t as usize;
        i += 1;
        let mut size = 0usize;
        while i < rbsp.len() && rbsp[i] == 0xFF {
            size += 255;
            i += 1;
        }
        let Some(&s) = rbsp.get(i) else { return false };
        size += s as usize;
        i += 1;
        if ty == 47 {
            let p = rbsp.get(i..).unwrap_or(&[]);
            let p = &p[..p.len().min(size)];
            if p.len() < 3 {
                return true;
            }
            let cancel = p[0] & 0x80 != 0;
            let flips = p[0] & 0x60;
            let angle =
                (u32::from(p[0] & 0x1F) << 11) | (u32::from(p[1]) << 3) | u32::from(p[2] >> 5);
            if !cancel && (flips != 0 || angle != 0) {
                return true;
            }
        }
        i = i.saturating_add(size);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::sei_has_rotation;

    #[test]
    fn sei_display_orientation() {
        // payloadType 47, Größe 3: cancel=0, flips=0, Winkel 0x4000 (90 Grad), dann Abschlussbyte.
        assert!(sei_has_rotation(&[47, 3, 0x08, 0x00, 0x20, 0x80]));
        // Spiegelung ohne Drehung.
        assert!(sei_has_rotation(&[47, 3, 0x40, 0, 0, 0x80]));
        // Aufgehoben (cancel_flag) oder neutral.
        assert!(!sei_has_rotation(&[47, 3, 0x80, 0x10, 0x00, 0x80]));
        assert!(!sei_has_rotation(&[47, 3, 0x00, 0x00, 0x00, 0x80]));
        // Vorgänger-Nachricht (Typ 5, Größe 2) und Typ 47 dahinter.
        assert!(sei_has_rotation(&[5, 2, 1, 2, 47, 3, 0x20, 0, 0, 0x80]));
        // Andere Typen, auch mit 0xFF-Verlängerung, und leere Reste.
        assert!(!sei_has_rotation(&[5, 2, 1, 2, 0x80]));
        assert!(!sei_has_rotation(&[0xFF, 47, 1, 0, 0x80]));
        assert!(!sei_has_rotation(&[]));
        assert!(!sei_has_rotation(&[0x80]));
        // Abgeschnittene Nachricht Typ 47: nicht auswertbar, also ablehnen.
        assert!(sei_has_rotation(&[47, 2, 0x00, 0x00]));
        assert!(!sei_has_rotation(&[47]));
    }
}
