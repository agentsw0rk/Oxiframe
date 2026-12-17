//! MPEG-2-Video (ISO/IEC 13818-2, auch XDCAM HD422 / 4:2:2 Profile) hinter [`PacketDecoder`].
//!
//! Dekoder: `third_party/filmcraft-mpeg2v` (siehe dessen `ORIGIN.md`) mit ffmpegs `simple_idct`
//! (bitgleich zu ffmpeg). Ein Paket ist eine Zugriffseinheit (ein Vollbild: ein Frame-Bild oder
//! zwei Feldbilder, davor Sequenz-/GOP-Kopf); der Dekoder gibt die Bilder in Anzeigereihenfolge aus
//! (ein Anker wird erst beim nächsten Anker frei, B-Bilder sofort), Felder sind zu Vollbildern
//! verwoben, wie ffmpeg sie liefert. Es wird nicht entflochten.
//!
//! Verhalten wie ffmpeg bei führenden B-Bildern (Strom beginnt an einer offenen GOP): sie fehlen in
//! der Ausgabe (der Dekoder verwirft B-Bilder, deren Vorwärtsreferenz fehlt, außer bei
//! `closed_gop`/`broken_link`; gemessen in `tests/mpeg2_es.rs`).
//!
//! **Überspring-Modus:** Ein Paket, dessen Bilder alle B-Bilder sind, ist nie Referenz. Es wird
//! nicht dekodiert, aber seine Kopfdaten (Sequenz, GOP, Erweiterungen wie `quant_matrix_extension`,
//! die über Bilder hinweg gilt) werden verarbeitet. Dafür reichen die ersten Bytes des Pakets bis
//! zum ersten Slice; der Rest wird nicht einmal gelesen. Entschieden anhand des ersten Bildkopfs der
//! Zugriffseinheit (bei Feldpaaren sind beide Felder eines B-Bilds B).

use filmcraft_mpeg2v::{ChromaFormat, Decoder, PictureType, headers, probe, scan_access_unit};

use crate::VideoError;
use crate::decoder::{Decoded, Output, PacketDecoder, check_part};
use crate::demux::{Codec, DISCARD, KEY, PROBED, START, Sample};
use crate::source::{ByteSource, read_exact_at};
use crate::yuv::{ColorMatrix, Subsampling};

/// Größtes akzeptiertes Paket (ein 4:2:2-I-Bild bei 300 Mbit/s hat unter 3 MB); schützt vor
/// riesigen Hilfstabellen (`start_codes` braucht bis zu 4× Paketgröße).
pub const MAX_PACKET: u32 = 16 << 20;
/// So viele Bytes vom Paketanfang reichen fast immer bis zum ersten Slice (Sequenzkopf mit zwei
/// Matrizen 2×64 B, Erweiterungen, GOP, Bildkopf).
const HEAD_PROBE: usize = 1024;

/// Geprüfte Stromparameter aus dem ersten Sequenzkopf.
pub struct Mpeg2Format {
    pub width: u32,
    pub height: u32,
    pub subsampling: Subsampling,
    /// `matrix_coefficients` aus der `sequence_display_extension` (nur mit `colour_description`).
    pub matrix_code: Option<u8>,
}

/// Liest das erste Paket und prüft den Strom.
pub fn probe_format(src: &dyn ByteSource, first: &Sample) -> Result<Mpeg2Format, VideoError> {
    check_size(first)?;
    let mut buf = vec![0u8; first.size as usize];
    read_exact_at(src, first.offset, &mut buf)?;
    let info = probe(&buf)
        .ok_or_else(|| VideoError::invalid("MPEG-2: kein Sequenzkopf im ersten Paket"))?;
    if !info.mpeg2 {
        return Err(VideoError::unsupported("codec", "MPEG-1-Video"));
    }
    let subsampling = match info.chroma {
        ChromaFormat::Yuv420 => Subsampling::Yuv420,
        ChromaFormat::Yuv422 => Subsampling::Yuv422,
        ChromaFormat::Yuv444 => return Err(VideoError::unsupported("pix_fmt", "yuv444p")),
    };
    Ok(Mpeg2Format {
        width: info.width,
        height: info.height,
        subsampling,
        matrix_code: info.colour.map(|c| c.2),
    })
}

/// Farbmatrix wie ffmpeg: die `colour_description` des Stroms (setzt `avctx->colorspace`) geht vor
/// dem Wert des Containers; fehlen beide, gilt „unbekannt“ und `swscale` rechnet mit BT.601.
/// Der Bereich ist bei MPEG-2 immer begrenzt (`AVCOL_RANGE_MPEG`, setzt der Dekoder selbst).
pub fn matrix_for(format: &Mpeg2Format, container: Option<u8>) -> Result<ColorMatrix, VideoError> {
    let code = format.matrix_code.or(container).unwrap_or(2);
    ColorMatrix::from_code(code)
        .ok_or_else(|| VideoError::unsupported("color_matrix", &code.to_string()))
}

fn check_size(sample: &Sample) -> Result<(), VideoError> {
    if sample.size == 0 || sample.size > MAX_PACKET {
        return Err(VideoError::invalid("MPEG-2: Paketgröße unplausibel"));
    }
    Ok(())
}

pub struct Mpeg2Decoder {
    decoder: Decoder,
    buf: Vec<u8>,
    /// Gespeicherter Index: jedes Paket muss mit einem Startcode eines Zugriffseinheit-Anfangs beginnen.
    check_starts: bool,
}

impl Mpeg2Decoder {
    pub fn new() -> Self {
        Self {
            decoder: Decoder::new(),
            buf: Vec::new(),
            check_starts: false,
        }
    }

    /// Prüft bei jedem Paket, dass es an einem Zugriffseinheit-Anfang (Sequenz-, GOP- oder Bildkopf) beginnt;
    /// sonst passt der gespeicherte Index nicht zur Datei.
    pub fn with_start_checks(mut self, on: bool) -> Self {
        self.check_starts = on;
        self
    }

    fn check_start(&self, data: &[u8]) -> Result<(), VideoError> {
        let ok = data.len() >= 4
            && data[..3] == [0, 0, 1]
            && matches!(
                data[3],
                headers::SEQUENCE_HEADER | headers::GROUP_START | headers::PICTURE_START
            );
        if !ok && self.check_starts {
            return Err(VideoError::Io(format!(
                "{}: Paket beginnt nicht an einem Bildanfang",
                crate::pes::INDEX_MISMATCH
            )));
        }
        Ok(())
    }

    fn collect(&self, pictures: Vec<filmcraft_mpeg2v::Picture>, out: &mut Output) {
        for p in pictures {
            let subsampling = match p.chroma {
                ChromaFormat::Yuv420 => Some(Subsampling::Yuv420),
                ChromaFormat::Yuv422 => Some(Subsampling::Yuv422),
                ChromaFormat::Yuv444 => None,
            };
            // `pts` ist das Etikett (Paketnummer), das `decode` mitbekam.
            let tag = u32::try_from(p.pts).unwrap_or(u32::MAX);
            out.push((
                Decoded {
                    width: p.width,
                    height: p.height,
                    subsampling,
                    bit_depth: 8,
                    y: p.y,
                    u: p.cb,
                    v: p.cr,
                    y_wide: Vec::new(),
                    u_wide: Vec::new(),
                    v_wide: Vec::new(),
                },
                tag,
            ));
        }
    }
}

/// Prüft, dass ein Paket genau ein Vollbild enthält: ein Frame-Bild oder zwei Feldbilder
/// entgegengesetzter Parität. Ein Halbbild je Paket (oder ein Paket ohne Bild) würde die
/// Bildnummern gegen die Zeitstempel verschieben; ob ffmpeg die Hälften wie dieser Dekoder zu
/// einem Bild paart, ist nicht belegt: abgelehnt.
fn check_structure(info: &filmcraft_mpeg2v::AccessUnitInfo, index: u32) -> Result<(), VideoError> {
    let structure = |p: &(
        filmcraft_mpeg2v::PictureHeader,
        Option<filmcraft_mpeg2v::PictureCodingExtension>,
    )| { p.1.map_or(3, |e| e.picture_structure) };
    let ok = match info.pictures.as_slice() {
        [one] => structure(one) == 3,
        [a, b] => matches!((structure(a), structure(b)), (1, 2) | (2, 1)),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(VideoError::unsupported(
            "mpeg2_packet_structure",
            &format!("Paket {index}: kein ganzes Vollbild (Halbbild je Paket oder mehrere Bilder)"),
        ))
    }
}

/// Offset des ersten Slice-Startcodes (`00 00 01 01..AF`) in `data`.
fn first_slice(data: &[u8]) -> Option<usize> {
    headers::start_codes(data)
        .into_iter()
        .find(|&(_, c)| (headers::SLICE_MIN..=headers::SLICE_MAX).contains(&c))
        .map(|(pos, _)| pos)
}

impl PacketDecoder for Mpeg2Decoder {
    fn decode(
        &mut self,
        src: &dyn ByteSource,
        index: u32,
        sample: &Sample,
        may_skip: bool,
        out: &mut Output,
    ) -> Result<bool, VideoError> {
        check_size(sample)?;
        let size = sample.size as usize;
        let errors_before = self.decoder.errors();
        let mut have = 0;
        if may_skip {
            // Nur den Anfang lesen; reicht er nicht bis zum ersten Slice, den Rest dazunehmen.
            have = size.min(HEAD_PROBE);
            self.buf.resize(have, 0);
            read_exact_at(src, sample.offset, &mut self.buf)?;
            self.check_start(&self.buf)?;
            let mut cut = first_slice(&self.buf);
            if cut.is_none() && have < size {
                self.buf.resize(size, 0);
                read_exact_at(src, sample.offset + have as u64, &mut self.buf[have..])?;
                have = size;
                cut = first_slice(&self.buf);
            }
            let head_len = cut.unwrap_or(have);
            let info = scan_access_unit(&self.buf[..head_len]);
            if info.is_disposable() {
                // Feldbilder: erst das ganze Paket prüfen (zwei Felder), der Anfang zeigt nur das erste.
                let structure = info
                    .pictures
                    .first()
                    .and_then(|p| p.1)
                    .map_or(3, |e| e.picture_structure);
                if structure != 3 {
                    if have < size {
                        self.buf.resize(size, 0);
                        read_exact_at(src, sample.offset + have as u64, &mut self.buf[have..])?;
                    }
                    check_structure(&scan_access_unit(&self.buf), index)?;
                }
                // Referenzfrei: nur die Kopfdaten verarbeiten.
                self.decoder
                    .decode_headers(&self.buf[..head_len])
                    .map_err(|e| VideoError::Decode(format!("Paket {index}: {e}")))?;
                return Ok(false);
            }
        }
        if have < size {
            self.buf.resize(size, 0);
            read_exact_at(src, sample.offset + have as u64, &mut self.buf[have..])?;
        }
        self.check_start(&self.buf)?;
        check_structure(&scan_access_unit(&self.buf), index)?;
        let pictures = self
            .decoder
            .decode(&self.buf, i64::from(index))
            .map_err(|e| VideoError::Decode(format!("Paket {index}: {e}")))?;
        if self.decoder.errors() != errors_before {
            // ffmpeg verdeckt Fehler auf eigene Art; das ist nicht nachgebaut.
            let what = self.decoder.last_error().unwrap_or("Slice-Fehler");
            return Err(VideoError::Decode(format!("Paket {index}: {what}")));
        }
        self.collect(pictures, out);
        Ok(true)
    }

    fn flush(&mut self, out: &mut Output) -> Result<(), VideoError> {
        let pictures = self.decoder.flush();
        self.collect(pictures, out);
        Ok(())
    }

    /// Der Dekoder gibt Anker (I/P) erst beim nächsten Anker aus, B-Bilder sofort (`Order::push_segment`),
    /// ganz unabhängig von `temporal_reference` und den Zeitstempeln. Die Kette ordnet die Bilder im
    /// Überspring-Modus und bei Teilen aber nach PTS (Rang aus der Pakettabelle). Das stimmt nur, wenn
    /// beide Reihenfolgen gleich sind; hier wird die Ausgabereihenfolge allein aus den Bildköpfen
    /// nachgerechnet (nur Paketanfänge gelesen) und gegen die PTS geprüft.
    fn check_rank_based(
        &mut self,
        src: &dyn ByteSource,
        samples: &[Sample],
        range: (usize, usize, usize),
    ) -> Result<(), VideoError> {
        let (warmup, start, end) = range;
        let (mut have_fwd, mut have_bwd, mut closed) = (false, false, false);
        let mut display: Vec<usize> = Vec::with_capacity(samples.len());
        let mut held: Option<usize> = None;
        let mut buf = Vec::new();
        for (i, s) in samples.iter().enumerate().take(end).skip(warmup) {
            check_size(s)?;
            let want = (s.size as usize).min(DROP_PROBE);
            buf.resize(want, 0);
            read_exact_at(src, s.offset, &mut buf)?;
            let head = &buf[..first_slice(&buf).unwrap_or(want)];
            let au = scan_access_unit(head);
            if let Some(g) = au.gop {
                closed = g.closed_gop || g.broken_link;
            }
            match au.pictures.first().map(|p| p.0.coding_type) {
                Some(PictureType::B) => {
                    if have_bwd && (have_fwd || closed) {
                        display.push(i);
                    }
                }
                Some(_) => {
                    if let Some(prev) = held.take() {
                        display.push(prev);
                        have_fwd = true;
                    }
                    held = Some(i);
                    have_bwd = true;
                }
                None => {}
            }
        }
        display.extend(held);
        let mut last: Option<i64> = None;
        for &i in &display {
            if i < start || samples[i].flags & DISCARD != 0 {
                continue;
            }
            let pts = samples[i].pts;
            if last.is_some_and(|l| pts <= l) {
                return Err(VideoError::unsupported(
                    "pts_poc_mismatch",
                    &format!(
                        "Paket {i}: PTS-Reihenfolge weicht von der Ausgabereihenfolge des Dekoders ab; Bildnummern aus der Pakettabelle (Rang nach PTS) wären falsch"
                    ),
                ));
            }
            last = Some(pts);
        }
        Ok(())
    }

    /// Teilgrenzen sind Keyframes (I-Bilder mit Sequenz-/GOP-Kopf, vom Demuxer mit `KEY`
    /// markiert). Eine offene GOP braucht den Vorgänger-GOP als Referenz der führenden B-Bilder:
    /// Teil `k` beginnt deshalb mit dem Vorlauf ab dem vorigen Keyframe, dessen Bilder verworfen
    /// werden. Das kostet höchstens einen GOP je Teil und geht auch bei geschlossenem GOP.
    fn part_range(
        &self,
        src: &dyn ByteSource,
        samples: &[Sample],
        k: u32,
        parts: u32,
    ) -> Result<(usize, usize, usize), VideoError> {
        check_part(k, parts)?;
        // Der Container sagt „Keyframe“, aber nur ein Paket mit Sequenzkopf und I-Bild ist ein Startpunkt,
        // an dem ein frischer Dekoder richtig anfängt (Muxer markieren auch P-Bilder oder lassen den
        // Sequenzkopf weg); alle anderen werden nicht als Teilgrenze benutzt.
        // Mit gespeichertem Index (`PROBED`) ist das je Paket schon entschieden; dann werden nur die
        // gewählten Grenzen unten gegen die Datei geprüft.
        let mut keys = vec![0usize];
        let mut from_index = false;
        for (i, s) in samples.iter().enumerate().skip(1) {
            if s.flags & KEY == 0 {
                continue;
            }
            let is_start = if s.flags & PROBED != 0 {
                from_index = true;
                s.flags & START != 0
            } else {
                is_start_point(src, s)?
            };
            if is_start {
                keys.push(i);
            }
        }
        let (n, k, parts) = (keys.len() as u64, k as u64, parts as u64);
        let (a, b) = ((n * k / parts) as usize, (n * (k + 1) / parts) as usize);
        let at = |j: usize| keys.get(j).copied().unwrap_or(samples.len());
        let start = at(a);
        let warmup = if a == 0 { 0 } else { at(a - 1) };
        if from_index {
            for i in [start, warmup] {
                if i > 0 && i < samples.len() && !is_start_point(src, &samples[i])? {
                    return Err(VideoError::Io(format!(
                        "{}: Teilgrenze ist kein Startpunkt",
                        crate::pes::INDEX_MISMATCH
                    )));
                }
            }
        }
        Ok((warmup, start, at(b)))
    }
}

/// Beginnt das Paket mit Sequenzkopf und I-Bild (Kopfdaten bis zum ersten Slice, höchstens `DROP_PROBE` Bytes)?
pub(crate) fn is_start_point(src: &dyn ByteSource, s: &Sample) -> Result<bool, VideoError> {
    check_size(s)?;
    let want = (s.size as usize).min(DROP_PROBE);
    let mut buf = vec![0u8; want];
    read_exact_at(src, s.offset, &mut buf)?;
    let info = scan_access_unit(&buf[..first_slice(&buf).unwrap_or(want)]);
    Ok(info.sequence_header && info.is_intra())
}

impl Default for Mpeg2Decoder {
    fn default() -> Self {
        Self::new()
    }
}

/// Reihenfolge-Rechner für Pakettabellen von Elementarströmen: wiederholt die Umordnung von
/// `filmcraft_mpeg2v::Decoder` (Anker beim nächsten Anker, B-Bilder sofort; B-Bilder ohne
/// Referenzen am Stromanfang werden verworfen) allein aus den Bildköpfen.
#[derive(Default)]
struct Order {
    samples: Vec<Sample>,
    have_fwd: bool,
    have_bwd: bool,
    closed: bool,
    held: Option<usize>,
    next_display: i64,
    dropped: i64,
}

impl Order {
    /// Nimmt eine Folge ganzer Zugriffseinheiten auf (`es`, Dateioffset des Anfangs `base`).
    fn push_segment(&mut self, es: &[u8], base: u64) -> Result<(), VideoError> {
        for range in filmcraft_mpeg2v::access_units(es) {
            let au = scan_access_unit(&es[range.clone()]);
            if let Some(g) = au.gop {
                self.closed = g.closed_gop || g.broken_link;
            }
            let i = self.samples.len();
            let mut pts = 0;
            let mut key = false;
            match au.pictures.first().map(|p| p.0.coding_type) {
                Some(PictureType::B) => {
                    if !self.have_bwd || (!self.have_fwd && !self.closed) {
                        self.dropped += 1;
                        pts = -self.dropped;
                    } else {
                        pts = self.next_display;
                        self.next_display += 1;
                    }
                }
                Some(t) => {
                    key = matches!(t, PictureType::I | PictureType::D);
                    if let Some(prev) = self.held.take() {
                        self.samples[prev].pts = self.next_display;
                        self.next_display += 1;
                        self.have_fwd = true;
                    }
                    self.held = Some(i);
                    self.have_bwd = true;
                }
                None => {}
            }
            if i as u64 >= crate::demux::MAX_SAMPLES {
                return Err(VideoError::unsupported("too_many_packets", ""));
            }
            self.samples.push(Sample {
                offset: base + range.start as u64,
                size: u32::try_from(range.len())
                    .map_err(|_| VideoError::invalid("MPEG-2: Zugriffseinheit zu groß"))?,
                pts,
                flags: if key { KEY } else { 0 },
            });
        }
        Ok(())
    }

    fn finish(mut self, rate: (i64, i64)) -> Result<crate::demux::Track, VideoError> {
        use crate::demux::{ContainerColor, Track};
        if self.samples.is_empty() {
            return Err(VideoError::invalid("MPEG-2: keine Bilder"));
        }
        if let Some(prev) = self.held {
            self.samples[prev].pts = self.next_display;
        }
        // Verworfene führende B-Bilder liegen in der Anzeigereihenfolge vor dem ersten
        // ausgegebenen Bild (Zeiten 0..D in Dekodierreihenfolge); dessen Zeit wird dadurch D.
        let dropped = self.dropped;
        for s in &mut self.samples {
            s.pts = if s.pts < 0 {
                -s.pts - 1
            } else {
                s.pts + dropped
            };
        }
        let (num, den) = rate;
        Ok(Track {
            container: "mpeg2es",
            codec: Codec::Mpeg2,
            avcc: Vec::new(),
            time_base: (den, num),
            avg_frame_rate: Some((num, den)),
            r_frame_rate: Some((num, den)),
            color: ContainerColor::default(),
            dims: None,
            crop: None,
            transform: Default::default(),
            packet_prefix: Vec::new(),
            samples: self.samples,
            es_map: None,
            time_shift: 0,
            resolved: false,
        })
    }
}

fn es_rate(first: &[u8], rate: Option<(i64, i64)>) -> Result<(i64, i64), VideoError> {
    let info = probe(first).ok_or_else(|| VideoError::invalid("MPEG-2: kein Sequenzkopf"))?;
    rate.or(info.frame_rate.map(|(n, d)| (i64::from(n), i64::from(d))))
        .filter(|&(n, d)| n > 0 && d > 0)
        .ok_or_else(|| VideoError::unsupported("no_frame_rate", "keine Bildrate"))
}

/// Pakettabelle für einen MPEG-2-Elementarstrom im Speicher, ohne Container (Tests, Fuzz):
/// Zugriffseinheiten wie `filmcraft_mpeg2v::access_units`, `KEY` für Pakete, die mit einem I-Bild
/// beginnen, und Anzeigezeiten, die die Pipeline wie die einer Container-Indextabelle behandelt.
///
/// Die Zeit (`pts`, Einheit = Bildabstand, Zeitbasis `1/Bildrate`) ist der Rang in der
/// Anzeigereihenfolge, die der Dekoder ausgibt (Anker beim nächsten Anker, B-Bilder sofort);
/// berechnet nur aus den Bildköpfen, ohne Dekodieren. B-Bilder, die der Dekoder am Stromanfang
/// verwirft (Vorwärtsreferenz fehlt, GOP offen), bekommen die Zeiten `0..D` (Dekodierreihenfolge)
/// vor dem ersten ausgegebenen Bild (dessen Zeit damit `D` ist), wie in einer Container-Tabelle, und
/// werden nie ausgegeben.
/// Die Zeitbasis kommt aus `rate` oder dem Sequenzkopf. Es ist **nicht** die Zeit, die ffmpeg einem
/// Rohstrom gibt; für MXF liefert der Demuxer die Zeiten aus dem Index.
pub fn track_from_es(
    es: &[u8],
    rate: Option<(i64, i64)>,
) -> Result<crate::demux::Track, VideoError> {
    let rate = es_rate(es, rate)?;
    let mut order = Order::default();
    order.push_segment(es, 0)?;
    order.finish(rate)
}

/// Größtes Stück zwischen zwei Kopfgruppen (GOP), das [`track_from_source`] im Speicher hält.
const MAX_SEGMENT: u64 = 64 << 20;
const SCAN_CHUNK: usize = 1 << 20;

/// Wie [`track_from_es`], liest den Strom aber stückweise über `read_at` (WASM, große Dateien).
/// Zerlegt wird an den Kopfgruppen (Sequenz-/GOP-Kopf vor einem Bild); jede Gruppe wird für sich
/// gelesen und in Zugriffseinheiten geteilt, im Speicher liegt immer nur eine. Ein Strom ohne
/// GOP-/Sequenzköpfe über 64 MiB wird abgelehnt.
pub fn track_from_source(
    src: &dyn ByteSource,
    rate: Option<(i64, i64)>,
) -> Result<crate::demux::Track, VideoError> {
    let len = src.len();
    // 1. Anfänge der Kopfgruppen suchen: ein Sequenz-/GOP-Kopf, nachdem zuletzt ein Bild kam.
    let mut starts: Vec<u64> = Vec::new();
    let mut last_was_header = false;
    let mut buf = vec![0u8; SCAN_CHUNK];
    let mut off = 0u64;
    while off < len {
        let n = src.read_at(off, &mut buf).map_err(VideoError::Io)?;
        if n == 0 {
            break;
        }
        let at_end = off + n as u64 >= len;
        for (pos, code) in headers::start_codes(&buf[..n]) {
            match code {
                headers::PICTURE_START => last_was_header = false,
                headers::SEQUENCE_HEADER | headers::GROUP_START => {
                    if !last_was_header {
                        starts.push(off + pos as u64);
                    }
                    last_was_header = true;
                }
                _ => {}
            }
        }
        if at_end {
            break;
        }
        // Die letzten 3 Bytes noch einmal lesen: `start_codes` meldet nur Startcodes mit allen 4 Bytes
        // im Stück; ein Startcode, der erst in den letzten 3 Bytes beginnt, kommt so im nächsten
        // Stück genau einmal.
        if n <= 3 {
            break;
        }
        off += n as u64 - 3;
    }
    if starts.is_empty() {
        return Err(VideoError::invalid("MPEG-2: kein Sequenzkopf"));
    }
    // 2. Jede Gruppe lesen und in Zugriffseinheiten teilen.
    let mut order = Order::default();
    let mut rate = rate;
    let mut segment = Vec::new();
    for (k, &start) in starts.iter().enumerate() {
        let end = starts.get(k + 1).copied().unwrap_or(len);
        if end - start > MAX_SEGMENT {
            return Err(VideoError::unsupported(
                "mpeg2_segment",
                "über 64 MiB ohne GOP-Kopf",
            ));
        }
        segment.resize((end - start) as usize, 0);
        read_exact_at(src, start, &mut segment)?;
        if k == 0 {
            rate = Some(es_rate(&segment, rate)?);
        }
        order.push_segment(&segment, start)?;
    }
    let rate = rate.ok_or_else(|| VideoError::unsupported("no_frame_rate", "keine Bildrate"))?;
    order.finish(rate)
}

/// Pakettabelle der Pipeline aus dem MXF-Track (`mxf.rs`): Pakete, PTS und Keyframes aus dem Index,
/// Farbmatrix aus dem Descriptor (gilt nur, wenn der Strom keine eigene hat). `avcc` bleibt leer (nur H.264 hat eins).
pub fn track_from_mxf(m: &crate::mxf::MxfTrack) -> crate::demux::Track {
    crate::demux::Track {
        container: "mxf",
        codec: Codec::Mpeg2,
        avcc: Vec::new(),
        time_base: m.time_base,
        avg_frame_rate: Some(m.frame_rate),
        r_frame_rate: Some(m.frame_rate),
        color: crate::demux::ContainerColor {
            matrix: m.matrix,
            full_range: None,
        },
        dims: None,
        crop: None,
        transform: Default::default(),
        packet_prefix: Vec::new(),
        samples: m.samples(),
        es_map: None,
        time_shift: 0,
        resolved: false,
    }
}

/// Höchstzahl Pakete, die [`leading_drops`] prüft (ein Strom ohne zweiten Anker bleibt unberührt).
const MAX_LEADING_SCAN: usize = 4096;
/// Größe des Kopfstücks je Paket bei [`leading_drops`] (reicht bis zum ersten Slice, sonst alles bis dahin).
const DROP_PROBE: usize = 4096;

/// Pakete am Stromanfang, deren B-Bilder der Dekoder verwirft (Vorwärtsreferenz fehlt, GOP offen):
/// dieselbe Regel wie in `Order::push_segment`, allein aus den Kopfdaten der ersten Pakete (nur
/// deren Anfang wird gelesen). Die Pipeline markiert sie als `DISCARD`: sie zählen nicht zu den
/// ausgegebenen Bildern, ihre Zeiten nicht zum Rang (wie ffmpeg, das sie nie ausgibt).
pub fn leading_drops(src: &dyn ByteSource, samples: &[Sample]) -> Result<Vec<usize>, VideoError> {
    let (mut have_fwd, mut have_bwd, mut closed) = (false, false, false);
    let mut dropped = Vec::new();
    let mut buf = Vec::new();
    for (i, s) in samples.iter().enumerate().take(MAX_LEADING_SCAN) {
        if have_fwd {
            break;
        }
        check_size(s)?;
        let want = (s.size as usize).min(DROP_PROBE);
        buf.resize(want, 0);
        read_exact_at(src, s.offset, &mut buf)?;
        let head = &buf[..first_slice(&buf).unwrap_or(want)];
        let au = scan_access_unit(head);
        if let Some(g) = au.gop {
            closed = g.closed_gop || g.broken_link;
        }
        match au.pictures.first().map(|p| p.0.coding_type) {
            Some(PictureType::B) => {
                if !have_bwd || (!have_fwd && !closed) {
                    dropped.push(i);
                }
            }
            Some(_) => {
                if have_bwd {
                    have_fwd = true;
                }
                have_bwd = true;
            }
            None => {}
        }
    }
    Ok(dropped)
}
