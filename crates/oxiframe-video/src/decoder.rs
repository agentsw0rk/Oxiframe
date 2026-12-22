//! Codec-neutrale Schnittstelle zwischen Pipeline und Bilddekodern.
//!
//! Die Pipeline (`pipeline.rs`) kennt nur Pakete und [`Decoded`]-Bilder; alles Codec-spezifische
//! (NAL-Zerlegung und Parametersätze bei H.264, Zugriffseinheiten und Bildumordnung bei MPEG-2,
//! Prüfung des Stroms, Nicht-Referenz-Erkennung, Teilgrenzen) steckt hinter [`PacketDecoder`].
//! Implementierungen: [`H264Decoder`] (hier) und `mpeg2::Mpeg2Decoder`.

use rust_h264::decoder::{ChromaFormat, Frame, OrderedDecoder};
use rust_h264::threading::ThreadedDecoder;
use std::collections::BTreeMap;

use rust_h264::nal::{NalUnit, NalUnitType, parse_annex_b, parse_avcc, parse_avcc_config};
use rust_h264::pps::{Pps, parse_pps};
use rust_h264::slice::{SliceHeader, parse_slice_header};
use rust_h264::sps::{Sps, parse_sps};

use crate::VideoError;
use crate::demux::{DISCARD, KEY, Sample};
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
        _range: (usize, usize, usize),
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
    /// Bildweise parallel dekodieren (streng, siehe [`H264Decoder::with_frame_threads`]); ersetzt dann `decoder` beim
    /// Dekodieren. `decoder` bekommt weiter alle Parametersätze.
    threaded: Option<ThreadedDecoder<u32>>,
    length_size: usize,
    /// Annex-B-Pakete (Startcodes; MPEG-TS) statt längenpräfixierter NAL-Einheiten.
    annexb: bool,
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
            threaded: None,
            length_size: config.length_size,
            annexb: false,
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

    /// Dekodiert mehrere Bilder gleichzeitig (`rust_h264::threading::ThreadedDecoder`) mit `threads` Bildern in Arbeit.
    /// Streng: jeder Fehler eines Bildes und jede Feldkodierung ist ein Fehler dieses Dekoders (nie Verdecken); der Aufrufer
    /// wiederholt dann mit dem seriellen Dekoder, der die Fehlermeldung bestimmt. `avcc` sind die Parametersätze von [`H264Decoder::new`].
    pub fn with_frame_threads(mut self, threads: usize, avcc: &[u8]) -> Result<Self, VideoError> {
        if threads < 2 {
            return Ok(self);
        }
        let mut threaded: ThreadedDecoder<u32> = ThreadedDecoder::new(threads);
        threaded.set_strict(true);
        if !avcc.is_empty() {
            let config =
                parse_avcc_config(avcc).map_err(|e| VideoError::Invalid(format!("avcC: {e}")))?;
            for nal in config.sps_nals.iter().chain(&config.pps_nals) {
                threaded
                    .decode_nal_with_meta(nal, u32::MAX)
                    .map_err(|e| VideoError::Decode(format!("Parametersatz: {e}")))?;
            }
        }
        self.threaded = Some(threaded);
        Ok(self)
    }

    /// Dekoder für Annex-B-Pakete (eine Zugriffseinheit je Paket); die Parametersätze stehen im Strom.
    pub fn new_annexb() -> Self {
        Self {
            decoder: OrderedDecoder::new(),
            threaded: None,
            length_size: 4,
            annexb: true,
            first_slice: true,
            expected: Transform::None,
            prefix: Vec::new(),
            buf: Vec::new(),
            config_nals: Vec::new(),
        }
    }

    /// Liest Paket `sample` (mit vorangestelltem Header) in den Puffer.
    fn load(&mut self, src: &dyn ByteSource, sample: &Sample) -> Result<(), VideoError> {
        let head = self.prefix.len();
        self.buf.clear();
        self.buf.extend_from_slice(&self.prefix);
        self.buf.resize(head + sample.size as usize, 0);
        read_exact_at(src, sample.offset, &mut self.buf[head..])?;
        if self.annexb {
            // Eine Zugriffseinheit beginnt mit Nullbytes und einem Startcode (sonst passt ein gespeicherter Index nicht).
            let zeros = self.buf.iter().take_while(|&&b| b == 0).count();
            if zeros < 2 || self.buf.get(zeros) != Some(&1) {
                return Err(VideoError::Io(format!(
                    "{}: Paket beginnt nicht mit einem Startcode",
                    crate::pes::INDEX_MISMATCH
                )));
            }
        }
        Ok(())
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
        let nals = parse_packet(self.annexb, &self.buf, self.length_size);
        self.expected = packet_transform(&nals)?;
        let mut sps = None;
        for nal in &nals {
            if matches!(nal.nal_unit_type, NalUnitType::Sps | NalUnitType::Pps) {
                self.decoder
                    .decode_nal_with_meta(nal, u32::MAX)
                    .map_err(|e| VideoError::Decode(format!("Parametersatz: {e}")))?;
                if let Some(t) = self.threaded.as_mut() {
                    t.decode_nal_with_meta(nal, u32::MAX)
                        .map_err(|e| VideoError::Decode(format!("Parametersatz: {e}")))?;
                }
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

/// `pic_parameter_set_id` aus dem Anfang eines Slice-Kopfes (RBSP ohne NAL-Kopfbyte).
fn peek_pps_id(rbsp: &[u8]) -> Option<u32> {
    let mut pos = 0usize;
    let mut ue = || -> Option<u32> {
        let mut zeros = 0u32;
        loop {
            let b = *rbsp.get(pos / 8)? >> (7 - pos % 8) & 1;
            pos += 1;
            if b == 1 {
                break;
            }
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let mut v = 0u64;
        for _ in 0..zeros {
            v = v << 1 | u64::from(*rbsp.get(pos / 8)? >> (7 - pos % 8) & 1);
            pos += 1;
        }
        Some(((1u64 << zeros) - 1 + v) as u32)
    };
    ue()?; // first_mb_in_slice
    ue()?; // slice_type
    ue()
}

/// Zustand der Bildordnungszählung (H.264 8.2.1) über die Bilder des Stroms.
#[derive(Default)]
struct PocState {
    prev_msb: i64,
    prev_lsb: i64,
    prev_frame_num_offset: i64,
    prev_frame_num: i64,
}

/// Ergebnis für ein Bild: `poc` (Reihenfolge innerhalb der Epoche), `epoch_start` (IDR oder MMCO5).
pub(crate) struct PicPoc {
    pub(crate) poc: i64,
    pub(crate) epoch_start: bool,
}

impl PocState {
    /// Rechnet die POC des Bildes mit Kopf `h` und führt den Zustand nach (8.2.1.1 bis 8.2.1.3).
    fn picture(&mut self, h: &SliceHeader, sps: &Sps, idr: bool, nal_ref_idc: u8) -> PicPoc {
        let max_frame_num = 1i64 << (sps.log2_max_frame_num_minus4 + 4);
        let frame_num = i64::from(h.frame_num);
        let mmco5 = h.mmco_ops.iter().any(|&(op, _)| op == 5);
        let is_ref = nal_ref_idc != 0;
        let (field, bottom) = (h.field_pic_flag, h.bottom_field_flag);
        let (top, bot, msb, lsb);
        if sps.pic_order_cnt_type == 0 {
            let max_lsb = 1i64 << (sps.log2_max_pic_order_cnt_lsb_minus4 + 4);
            if idr {
                self.prev_msb = 0;
                self.prev_lsb = 0;
            }
            lsb = i64::from(h.pic_order_cnt_lsb);
            msb = if lsb < self.prev_lsb && self.prev_lsb - lsb >= max_lsb / 2 {
                self.prev_msb + max_lsb
            } else if lsb > self.prev_lsb && lsb - self.prev_lsb > max_lsb / 2 {
                self.prev_msb - max_lsb
            } else {
                self.prev_msb
            };
            top = msb + lsb;
            bot = if field {
                top
            } else {
                top + i64::from(h.delta_pic_order_cnt_bottom)
            };
        } else {
            msb = 0;
            lsb = 0;
            if idr {
                self.prev_frame_num_offset = 0;
            }
            let offset = if idr {
                0
            } else if self.prev_frame_num > frame_num {
                self.prev_frame_num_offset + max_frame_num
            } else {
                self.prev_frame_num_offset
            };
            let (t, b) = if sps.pic_order_cnt_type == 1 {
                let n = i64::from(sps.num_ref_frames_in_pic_order_cnt_cycle);
                let mut abs = if n != 0 { offset + frame_num } else { 0 };
                if !is_ref && abs > 0 {
                    abs -= 1;
                }
                let mut expected = 0i64;
                if abs > 0 {
                    let per_cycle: i64 =
                        sps.offset_for_ref_frame.iter().map(|&v| i64::from(v)).sum();
                    let in_cycle = ((abs - 1) % n) as usize;
                    expected = (abs - 1) / n * per_cycle
                        + sps.offset_for_ref_frame[..=in_cycle]
                            .iter()
                            .map(|&v| i64::from(v))
                            .sum::<i64>();
                }
                if !is_ref {
                    expected += i64::from(sps.offset_for_non_ref_pic);
                }
                let d = h.delta_pic_order_cnt.map(i64::from);
                let t2b = i64::from(sps.offset_for_top_to_bottom_field);
                if !field {
                    (expected + d[0], expected + d[0] + t2b + d[1])
                } else if bottom {
                    (expected + t2b + d[0], expected + t2b + d[0])
                } else {
                    (expected + d[0], expected + d[0])
                }
            } else {
                let t = if is_ref {
                    2 * (offset + frame_num)
                } else {
                    2 * (offset + frame_num) - 1
                };
                (t, t)
            };
            top = t;
            bot = b;
            self.prev_frame_num_offset = offset;
            self.prev_frame_num = frame_num;
        }
        let own = if !field {
            top.min(bot)
        } else if bottom {
            bot
        } else {
            top
        };
        if mmco5 {
            // Nach MMCO5 zählt das Bild als frame_num 0 und POC relativ zu sich selbst (8.2.1).
            self.prev_frame_num_offset = 0;
            self.prev_frame_num = 0;
            self.prev_msb = 0;
            self.prev_lsb = if field { 0 } else { top - top.min(bot) };
        } else if is_ref && sps.pic_order_cnt_type == 0 {
            self.prev_msb = msb;
            self.prev_lsb = lsb;
        }
        PicPoc {
            poc: if mmco5 { 0 } else { own },
            epoch_start: idr || mmco5,
        }
    }
}

/// Prüft die Anzeigereihenfolge nach POC gegen die Zeitstempel (`entries[i]`: POC und Epochenanfang je
/// Paket, `None`: unbekannt). In jeder Epoche (ab IDR/MMCO5) muss die Reihenfolge nach POC der nach PTS
/// gleichen; die Epochen müssen in PTS aufeinander folgen. Pakete mit `DISCARD` zählen nicht.
pub(crate) fn check_pts_against_poc(
    entries: &[Option<PicPoc>],
    samples: &[Sample],
) -> Result<(), VideoError> {
    let mismatch = |i: usize, what: &str| {
        VideoError::unsupported(
            "pts_poc_mismatch",
            &format!(
                "Paket {i}: {what}; Bildnummern aus der Pakettabelle (Rang nach PTS) wären falsch"
            ),
        )
    };
    let mut epoch: Vec<(i64, i64, usize)> = Vec::new(); // (poc, pts, Paket)
    let mut prev_max_pts: Option<i64> = None;
    let mut flush = |epoch: &mut Vec<(i64, i64, usize)>| -> Result<(), VideoError> {
        epoch.sort_by_key(|&(poc, _, i)| (poc, i));
        for w in epoch.windows(2) {
            if w[0].0 == w[1].0 {
                return Err(mismatch(w[1].2, "gleiche POC innerhalb einer Epoche"));
            }
            if w[0].1 >= w[1].1 {
                return Err(mismatch(
                    w[1].2,
                    "PTS-Reihenfolge weicht von der POC-Reihenfolge ab",
                ));
            }
        }
        if let (Some(first), Some(prev)) = (epoch.first(), prev_max_pts)
            && first.1 <= prev
        {
            return Err(mismatch(
                first.2,
                "PTS einer neuen Epoche (IDR/MMCO5) nicht größer als die der vorigen",
            ));
        }
        if let Some(last) = epoch.last() {
            prev_max_pts = Some(last.1);
        }
        epoch.clear();
        Ok(())
    };
    for (i, (e, s)) in entries.iter().zip(samples).enumerate() {
        let Some(e) = e else { continue };
        if e.epoch_start {
            flush(&mut epoch)?;
        }
        if s.flags & DISCARD == 0 {
            epoch.push((e.poc, s.pts, i));
        }
    }
    flush(&mut epoch)
}

/// Entfernt die Emulation-Prevention-Bytes (`00 00 03`).
pub(crate) fn unescape(data: &[u8]) -> Vec<u8> {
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

/// NAL-Einheiten eines Pakets: Annex-B (Startcodes) oder längenpräfixiert.
fn parse_packet(annexb: bool, buf: &[u8], length_size: usize) -> Vec<NalUnit<'_>> {
    if annexb {
        parse_annex_b(buf)
    } else {
        parse_avcc(buf, length_size)
    }
}

fn is_slice(n: &NalUnit) -> bool {
    matches!(n.nal_unit_type, NalUnitType::Slice | NalUnitType::SliceIdr)
}

/// Bytes, die [`H264Decoder::check_rank_based_annexb`] je Zugriffseinheit zuerst liest (Köpfe der ersten NAL).
const RANK_HEAD: usize = 2048;

impl H264Decoder {
    /// Liest den Anfang von Zugriffseinheit `sample` (höchstens `max` Bytes) und zerlegt ihn; `bool`: abgeschnitten.
    fn annexb_head(
        src: &dyn ByteSource,
        sample: &Sample,
        max: usize,
    ) -> Result<(Vec<u8>, bool), VideoError> {
        let n = (sample.size as usize).min(max);
        let mut buf = vec![0u8; n];
        read_exact_at(src, sample.offset, &mut buf)?;
        Ok((buf, n < sample.size as usize))
    }

    /// `check_rank_based` für Annex-B: gleiche Prüfung wie bei längenpräfixierten Paketen; Parametersätze aus dem
    /// ersten Paket, Köpfe der Slices im Bereich. Halbbilder gibt es hier nicht (der Durchlauf lehnt sie ab), und Teile
    /// beginnen an IDR: der Zustand der POC ist dort frisch.
    fn check_rank_based_annexb(
        src: &dyn ByteSource,
        samples: &[Sample],
        range: (usize, usize, usize),
    ) -> Result<(), VideoError> {
        let mut sps = BTreeMap::new();
        let mut pps = BTreeMap::new();
        if let Some(first) = samples.first() {
            let (buf, cut) = Self::annexb_head(src, first, RANK_HEAD)?;
            let nals = parse_annex_b(&buf);
            // Ein abgeschnittenes letztes NAL nicht auswerten.
            let usable = nals.len().saturating_sub(usize::from(cut));
            for nal in &nals[..usable] {
                feed_params(nal.nal_unit_type, &nal.rbsp, &mut sps, &mut pps);
            }
        }
        let (_, start, end) = range;
        let mut poc_state = PocState::default();
        let mut entries: Vec<Option<PicPoc>> = Vec::with_capacity(samples.len());
        for (i, sample) in samples.iter().enumerate() {
            if !(start..end).contains(&i) {
                entries.push(None);
                continue;
            }
            let mut max = RANK_HEAD;
            let entry = loop {
                let (buf, cut) = Self::annexb_head(src, sample, max)?;
                let nals = parse_annex_b(&buf);
                let mut entry: Option<PicPoc> = None;
                let mut idr_slice = false;
                for nal in &nals {
                    let kind = nal.nal_unit_type;
                    match kind {
                        NalUnitType::Slice | NalUnitType::SliceIdr => {
                            let parsed = peek_pps_id(&nal.rbsp)
                                .and_then(|id| pps.get(&id))
                                .and_then(|p: &Pps| {
                                    sps.get(&p.seq_parameter_set_id).map(|s| (s, p))
                                })
                                .and_then(|(s, p)| {
                                    parse_slice_header(&nal.rbsp, s, p, kind, nal.nal_ref_idc)
                                        .ok()
                                        .map(|(h, _)| (h, s))
                                });
                            if let Some((h, s)) = parsed
                                && h.redundant_pic_cnt == 0
                            {
                                if h.field_pic_flag {
                                    return Err(VideoError::unsupported(
                                        "skip_field_pictures",
                                        &format!("Paket {i} ist ein Feldbild"),
                                    ));
                                }
                                let idr = kind == NalUnitType::SliceIdr;
                                idr_slice = idr;
                                entry = Some(poc_state.picture(&h, s, idr, nal.nal_ref_idc));
                            }
                            break;
                        }
                        NalUnitType::Sps | NalUnitType::Pps => {
                            feed_params(kind, &nal.rbsp, &mut sps, &mut pps);
                        }
                        _ => {}
                    }
                }
                // Kein Slice im gelesenen Anfang: mehr lesen (große SEI), bis das ganze Paket gelesen ist.
                if entry.is_none() && cut {
                    max = max.saturating_mul(4);
                    continue;
                }
                // Ein Teil beginnt an einem IDR; der Index darf hier nichts anderes behaupten.
                if i == start && start > 0 && !idr_slice {
                    return Err(VideoError::Io(format!(
                        "{}: Teilgrenze ist kein IDR",
                        crate::pes::INDEX_MISMATCH
                    )));
                }
                break entry;
            };
            if entry.is_none() {
                return Err(VideoError::unsupported(
                    "pts_poc_mismatch",
                    &format!("Paket {i}: Slice-Kopf nicht auswertbar"),
                ));
            }
            entries.push(entry);
        }
        check_pts_against_poc(&entries, samples)
    }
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
        let nals = parse_packet(self.annexb, &self.buf, self.length_size);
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
            if let Some(t) = self.threaded.as_mut() {
                let frames = t
                    .decode_nal_with_meta(nal, index)
                    .map_err(|e| VideoError::Decode(format!("Paket {index}: {e}")))?;
                for (f, m) in frames {
                    let m = m.ok_or_else(|| VideoError::Decode("Bild ohne Etikett".into()))?;
                    out.push((to_decoded(f), m));
                }
                continue;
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
        range: (usize, usize, usize),
    ) -> Result<(), VideoError> {
        if self.annexb {
            return Self::check_rank_based_annexb(src, samples, range);
        }
        // Die Kette leitet Bildnummern aus der Pakettabelle ab (Paket = Bild, Rang nach PTS = Anzeigeposition).
        // Das stimmt nur, wenn (1) ein Paket ein ganzes Bild trägt (keine Halbbild-Pakete) und (2) die PTS die
        // Anzeigereihenfolge (POC) abbilden. Gelesen werden nur Köpfe (Länge, Typ, Anfang des Slice-Kopfes);
        // Parametersätze ganz. Kein Dekodieren.
        let mut sps = BTreeMap::new();
        let mut pps = BTreeMap::new();
        for (kind, rbsp) in &self.config_nals {
            feed_params(*kind, rbsp, &mut sps, &mut pps);
        }
        // Mit Feldbildern (SPS mit `frame_mbs_only_flag = 0`, oder noch unbekannt) hängt der Rang eines Teils von
        // allen Paketen davor ab: dann wird die ganze Tabelle gelesen. Sonst genügt der Bereich des Laufs
        // (Teile beginnen an IDR, der Zustand der POC ist dort frisch).
        let interlaced =
            self.config_nals.is_empty() || sps.values().any(|s| !s.frame_mbs_only_flag);
        let (_, start, end) = range;
        let (length_size, prefix) = (self.length_size, &self.prefix);
        let mut poc_state = PocState::default();
        let mut entries: Vec<Option<PicPoc>> = Vec::with_capacity(samples.len());
        for (i, sample) in samples.iter().enumerate() {
            if !interlaced && !(start..end).contains(&i) {
                entries.push(None);
                continue;
            }
            let total = (prefix.len() + sample.size as usize) as u64;
            let mut pos = 0u64;
            let mut parities = 0u8;
            let mut entry: Option<PicPoc> = None;
            let mut last_pic = None;
            while pos + (length_size as u64) < total {
                let mut head = [0u8; 5];
                read_virtual(src, prefix, sample, pos, &mut head[..=length_size])?;
                let len = head[..length_size]
                    .iter()
                    .fold(0u64, |acc, &b| acc << 8 | u64::from(b));
                let body = pos + length_size as u64;
                let avail = len.min(total - body);
                let nal_ref_idc = head[length_size] >> 5 & 3;
                let kind = match head[length_size] & 0x1f {
                    7 => Some((NalUnitType::Sps, 4096)),
                    8 => Some((NalUnitType::Pps, 4096)),
                    1 => Some((NalUnitType::Slice, 1024)),
                    5 => Some((NalUnitType::SliceIdr, 1024)),
                    _ => None,
                };
                // Slices: nur der Anfang; Parametersätze ganz (zu große werden ignoriert).
                if let Some((kind, max)) = kind
                    && avail >= 1
                    && (matches!(kind, NalUnitType::Slice | NalUnitType::SliceIdr) || avail <= max)
                {
                    let mut nal = vec![0u8; avail.min(max) as usize];
                    read_virtual(src, prefix, sample, body, &mut nal)?;
                    let rbsp = unescape(&nal[1..]);
                    if matches!(kind, NalUnitType::Slice | NalUnitType::SliceIdr) {
                        let parsed = peek_pps_id(&rbsp)
                            .and_then(|id| pps.get(&id))
                            .and_then(|p: &Pps| sps.get(&p.seq_parameter_set_id).map(|s| (s, p)))
                            .and_then(|(s, p)| {
                                parse_slice_header(&rbsp, s, p, kind, nal_ref_idc)
                                    .ok()
                                    .map(|(h, _)| (h, s))
                            });
                        if let Some((h, s)) = parsed
                            && h.redundant_pic_cnt == 0
                        {
                            if h.field_pic_flag {
                                parities |= 1 << u8::from(h.bottom_field_flag);
                            }
                            // Neues Bild in diesem Paket (zweites Halbbild: eigener Zustandsschritt).
                            let key = (
                                h.frame_num,
                                h.field_pic_flag,
                                h.bottom_field_flag,
                                h.pic_order_cnt_lsb,
                                nal_ref_idc == 0,
                                kind,
                            );
                            if last_pic != Some(key) {
                                last_pic = Some(key);
                                let idr = kind == NalUnitType::SliceIdr;
                                let p = poc_state.picture(&h, s, idr, nal_ref_idc);
                                entry.get_or_insert(p);
                            }
                            // Ein Paket ohne Halbbilder trägt genau ein Bild: Rest des Pakets überspringen.
                            if s.frame_mbs_only_flag {
                                break;
                            }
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
            // Außerhalb des Laufs zählt die POC nicht (nur das Feldbild-Ergebnis oben).
            entries.push(entry.filter(|_| (start..end).contains(&i)));
        }
        check_pts_against_poc(&entries, samples)
    }

    fn flush(&mut self, out: &mut Output) -> Result<(), VideoError> {
        if let Some(t) = self.threaded.as_mut() {
            let frames = t
                .flush_strict()
                .map_err(|e| VideoError::Decode(format!("Ende: {e}")))?;
            for (f, m) in frames {
                let m = m.ok_or_else(|| VideoError::Decode("Bild ohne Etikett".into()))?;
                out.push((to_decoded(f), m));
            }
            return Ok(());
        }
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
        if self.annexb {
            // Der Durchlauf hat die IDR-Einheiten schon als `KEY` gekennzeichnet (nur diese).
            let keys: Vec<usize> = std::iter::once(0)
                .chain((1..samples.len()).filter(|&i| samples[i].flags & KEY != 0))
                .collect();
            let (n, k, parts) = (keys.len() as u64, u64::from(k), u64::from(parts));
            let (a, b) = ((n * k / parts) as usize, (n * (k + 1) / parts) as usize);
            let at = |j: usize| keys.get(j).copied().unwrap_or(samples.len());
            return Ok((at(a), at(a), at(b)));
        }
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

/// Teile: Der Rang eines Bildes im Teil zählt alle Pakete davor. Das stimmt nur, wenn die PTS aller Pakete vor
/// `start` kleiner sind als die ab `start` und die ab `start` kleiner als die ab `end` (Teilgrenzen an IDR/IRAP:
/// alles davor wird vorher angezeigt). Nur die Tabelle, kein Dateizugriff; `DISCARD`-Pakete zählen nicht.
pub(crate) fn check_part_bounds(
    samples: &[Sample],
    start: usize,
    end: usize,
) -> Result<(), VideoError> {
    let live = |r: std::ops::Range<usize>| {
        samples[r.clone()]
            .iter()
            .enumerate()
            .filter(|(_, s)| s.flags & DISCARD == 0)
            .map(move |(k, s)| (r.start + k, s.pts))
    };
    let (start, end) = (start.min(samples.len()), end.min(samples.len()));
    for (lo, hi) in [(0..start, start..end), (start..end, end..samples.len())] {
        let before = live(lo).max_by_key(|&(_, p)| p);
        let after = live(hi).min_by_key(|&(_, p)| p);
        if let (Some((_, max)), Some((i, min))) = (before, after)
            && min <= max
        {
            return Err(VideoError::unsupported(
                "pts_poc_mismatch",
                &format!(
                    "Paket {i}: PTS nicht größer als die früherer Pakete an der Teilgrenze; Bildnummern aus der Pakettabelle wären falsch"
                ),
            ));
        }
    }
    Ok(())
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
