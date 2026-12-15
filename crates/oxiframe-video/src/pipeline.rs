//! Die Kette von der Datei zur Hash-Liste, mit Frame-Auswahl und Zeiten wie `oxiframe hash`
//! (`src/ingest.rs`): jeder `N`-te ausgegebene Frame (`select='not(mod(n,N))'`,
//! `-fps_mode passthrough`), `N = trunc(seconds_per_hash · Bildrate)` mit der Bildrate wie
//! ffprobes `avg_frame_rate` (bei `avg > 2·r` gilt `r_frame_rate`), Zeit = PTS des Frames
//! (`pts · time_base`), dann `normalize_times` wie in der CLI.

use oxiframe_core::hash::FrameHash;
use rust_h264::decoder::{ChromaFormat, Frame, OrderedDecoder};
use rust_h264::nal::{NalUnit, NalUnitType, parse_avcc, parse_avcc_config};

use crate::VideoError;
use crate::demux::{self, DISCARD, Track};
use crate::source::{ByteSource, read_exact_at};
use crate::yuv::{ColorMatrix, YuvToRgb};

/// Wie viel dekodiert wird.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Jedes Paket dekodieren (Referenz, wie ffmpeg).
    #[default]
    Full,
    /// Nicht-Referenzbilder (`nal_ref_idc = 0`), die nicht gewählt sind, gar nicht dekodieren.
    /// `n` kommt dann aus der Reihenfolge der Container-Zeitstempel (siehe `docs/wasm-video.md`).
    SkipNonRef,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// Abstand der gehashten Frames in Sekunden; 0 = jeder Frame (wie `--seconds-per-hash`).
    pub seconds_per_hash: f64,
    pub mode: Mode,
    /// Nur Teil `k` von `K` (`Some((k, K))`): die Keyframes werden in `K` gleich große Gruppen
    /// geteilt, dekodiert werden nur die Pakete der Gruppe `k`. Die Teile hintereinander ergeben
    /// die ganze Liste (Päckchen für Aufrufe mit begrenztem Fuel; Teilgrenzen müssen IDR sein).
    pub part: Option<(u32, u32)>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            seconds_per_hash: 1.0,
            mode: Mode::Full,
            part: None,
        }
    }
}

/// Zähler eines Laufs (Messung, Tests).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub container: &'static str,
    pub width: u32,
    pub height: u32,
    /// Pakete im Videostrom.
    pub packets: usize,
    /// Pakete, deren Bilder an den Decoder gingen.
    pub decoded_packets: usize,
    /// Vom Decoder ausgegebene Bilder (ohne verworfene).
    pub output_frames: usize,
    /// Gewählter Abstand `N` und Bildrate.
    pub every: u64,
    pub frame_rate: f64,
    /// Nur Voll-Modus: Ausgaben, deren Nummer `n` nicht dem Rang des Zeitstempels entspricht
    /// (0 erwartet; sonst ist der Überspring-Modus für die Datei nicht sicher).
    pub order_mismatches: usize,
    /// Warnung, wenn wie in der CLI auf `Frame/Bildrate` zurückgefallen wurde.
    pub time_warning: Option<String>,
}

pub struct Report {
    pub frames: Vec<FrameHash>,
    pub stats: Stats,
}

/// Anteil der Zeitschritte, der höchstens repariert werden darf (wie `ingest::MAX_REPAIR_SHARE`).
const MAX_REPAIR_SHARE: f64 = 0.1;

/// Kopie von `oxiframe::ingest::normalize_times` (die CLI liegt nicht im Kern; gleiche Rechnung,
/// gleiche Reihenfolge der Gleitkomma-Operationen).
pub fn normalize_times(raw: &[f64], nominal_step: f64) -> (Vec<f64>, usize) {
    let Some(&first) = raw.first() else {
        return (Vec::new(), 0);
    };
    let max_step = (20.0 * nominal_step).max(60.0);
    let mut out = Vec::with_capacity(raw.len());
    out.push(0.0);
    let (mut shift, mut repairs) = (0.0, 0);
    for w in raw.windows(2) {
        let delta = w[1] - w[0];
        let previous = out[out.len() - 1];
        if delta > 0.0 && delta <= max_step {
            out.push(w[1] - first + shift);
        } else {
            let t = previous + nominal_step;
            shift = t - (w[1] - first);
            out.push(t);
            repairs += 1;
        }
    }
    (out, repairs)
}

/// Bildrate wie `ingest::parse_frame_rate` auf ffprobes `r_frame_rate,avg_frame_rate`.
fn frame_rate(track: &Track) -> Option<f64> {
    let as_f64 = |r: Option<(i64, i64)>| {
        r.and_then(|(n, d)| {
            let (n, d) = (n as f64, d as f64);
            let rate = n / d;
            (n > 0.0 && d > 0.0 && rate.is_finite()).then_some(rate)
        })
    };
    let (avg, r) = (as_f64(track.avg_frame_rate), as_f64(track.r_frame_rate));
    match (avg, r) {
        (Some(avg), Some(r)) if avg > 2.0 * r => Some(r),
        (Some(avg), _) => Some(avg),
        (None, r) => r,
    }
}

/// Geprüfte Stromparameter aus der ersten SPS.
struct StreamFormat {
    /// Größe nach dem Beschnitt der SPS (so liefert `rust_h264` die Bilder).
    decoded_width: u32,
    decoded_height: u32,
    /// Größe der Ausgabe (nach dem Container-Beschnitt, siehe [`output_size`]).
    width: u32,
    height: u32,
    matrix: ColorMatrix,
    full_range: bool,
}

/// Ausgabegröße wie libavcodec (`h264_slice.c`, `init_dimensions`, „handle container cropping“):
/// Ist die Größe laut Container nicht größer als die der SPS und auf 16 aufgerundet gleich, gilt
/// die des Containers (Beschnitt rechts/unten). Beispiel Elephants Dream: SPS 720×406, MOV 720×405.
/// Voraussetzung (vom Aufrufer geprüft): die SPS beschneidet nicht links/oben.
pub fn output_size(sps: (u32, u32), container: Option<(u32, u32)>) -> (u32, u32) {
    let align = |v: u32| v.div_ceil(16) * 16;
    match container {
        Some((w, h))
            if w > 0
                && h > 0
                && align(w) == align(sps.0)
                && align(h) == align(sps.1)
                && w <= sps.0
                && h <= sps.1 =>
        {
            (w, h)
        }
        _ => sps,
    }
}

fn check_sps(nal: &NalUnit, track: &Track) -> Result<StreamFormat, VideoError> {
    let sps = rust_h264::sps::parse_sps(&nal.rbsp)
        .map_err(|e| VideoError::Decode(format!("SPS: {e}")))?;
    match sps.chroma_format_idc {
        1 => {}
        0 => return Err(VideoError::unsupported("pix_fmt", "gray (4:0:0)")),
        2 => return Err(VideoError::unsupported("pix_fmt", "yuv422p")),
        _ => return Err(VideoError::unsupported("pix_fmt", "yuv444p")),
    }
    if sps.bit_depth_luma_minus8 != 0 || sps.bit_depth_chroma_minus8 != 0 {
        return Err(VideoError::unsupported(
            "bit_depth",
            &format!("{} Bit", sps.bit_depth_luma_minus8 + 8),
        ));
    }
    if !sps.frame_mbs_only_flag {
        return Err(VideoError::unsupported(
            "interlaced",
            "frame_mbs_only_flag = 0",
        ));
    }
    if sps.crop_left() != 0 || sps.crop_top() != 0 {
        return Err(VideoError::unsupported(
            "crop_offset",
            "Beschnitt links/oben",
        ));
    }
    let (decoded_width, decoded_height) = (sps.width(), sps.height());
    let (width, height) = output_size((decoded_width, decoded_height), track.dims);
    if width < oxiframe_core::pdq::MIN_DIM
        || height < oxiframe_core::pdq::MIN_DIM
        || width > 16384
        || height > 16384
    {
        return Err(VideoError::unsupported(
            "size",
            &format!("{width}x{height}"),
        ));
    }
    if width % 2 != 0 || height % 2 != 0 {
        return Err(VideoError::unsupported(
            "odd_size",
            &format!("{width}x{height}"),
        ));
    }
    // Farbangaben: SPS (VUI) vor Container, wie libavcodec (die VUI überschreibt die Werte des
    // Containers nur, wenn sie welche enthält; „unbekannt“ = 2 gilt hier als „keine Angabe“).
    let matrix_code = if sps.matrix_coefficients != 2 {
        sps.matrix_coefficients
    } else {
        track.color.matrix.unwrap_or(2)
    };
    let matrix = ColorMatrix::from_code(matrix_code)
        .ok_or_else(|| VideoError::unsupported("color_matrix", &matrix_code.to_string()))?;
    let full_range = sps.video_full_range_flag || track.color.full_range == Some(true);
    Ok(StreamFormat {
        decoded_width,
        decoded_height,
        width,
        height,
        matrix,
        full_range,
    })
}

/// Hasht den ersten Videostrom der Quelle wie `oxiframe hash`.
pub fn hash_video(src: &dyn ByteSource, options: &Options) -> Result<Report, VideoError> {
    let sph = options.seconds_per_hash;
    if !sph.is_finite() || sph < 0.0 {
        return Err(VideoError::invalid("Sekunden pro Hash müssen >= 0 sein"));
    }
    let track = demux::open(src)?;
    let rate = frame_rate(&track)
        .ok_or_else(|| VideoError::unsupported("no_frame_rate", "keine Bildrate"))?;
    let every = ((sph * rate) as u64).max(1);

    let config =
        parse_avcc_config(&track.avcc).map_err(|e| VideoError::Invalid(format!("avcC: {e}")))?;
    let first_sps = config
        .sps_nals
        .first()
        .ok_or_else(|| VideoError::invalid("avcC ohne SPS"))?;
    let format = check_sps(first_sps, &track)?;
    let converter = YuvToRgb::new(format.matrix, format.full_range);

    let samples = &track.samples;
    // Rang jedes behaltenen Pakets nach Zeitstempel = Nummer n seines Bildes in der Ausgabe
    // (Anzeigereihenfolge). Im Voll-Modus nur zur Kontrolle, im Überspring-Modus maßgeblich.
    let mut rank = vec![u32::MAX; samples.len()];
    {
        let mut order: Vec<u32> = (0..samples.len() as u32)
            .filter(|&i| samples[i as usize].flags & DISCARD == 0)
            .collect();
        order.sort_by_key(|&i| (samples[i as usize].pts, i));
        if order
            .windows(2)
            .any(|w| samples[w[0] as usize].pts == samples[w[1] as usize].pts)
        {
            return Err(VideoError::unsupported("pts_not_monotonic", "gleiche PTS"));
        }
        for (r, &i) in order.iter().enumerate() {
            rank[i as usize] = r as u32;
        }
    }
    // Gewählte Bilder (Rang 0, N, 2N, …) und ihre Zeiten allein aus der Pakettabelle. Im Voll-Modus
    // ohne Teile rechnet die Kette wie die CLI mit den tatsächlich ausgegebenen Bildern; sonst gelten
    // diese Werte (gleich, solange jedes gewählte Bild ausgegeben wird, was geprüft wird).
    let by_rank = rank_order(&rank);
    let planned: Vec<u32> = by_rank.iter().step_by(every as usize).copied().collect();
    let planned_pts: Vec<i64> = planned.iter().map(|&i| samples[i as usize].pts).collect();
    let (start, end) = match options.part {
        None => (0, samples.len()),
        Some((k, parts)) => part_range(src, samples, config.length_size, k, parts)?,
    };
    let rank_based = options.mode == Mode::SkipNonRef || options.part.is_some();

    let mut stats = Stats {
        container: track.container,
        width: format.width,
        height: format.height,
        packets: samples.len(),
        every,
        frame_rate: rate,
        ..Default::default()
    };
    let mut decoder: OrderedDecoder<u32> = OrderedDecoder::new();
    for nal in config.sps_nals.iter().chain(&config.pps_nals) {
        decoder
            .decode_nal_with_meta(nal, u32::MAX)
            .map_err(|e| VideoError::Decode(format!("Parametersatz: {e}")))?;
    }

    let mut hashed: Vec<(u64, i64, oxiframe_core::hash::PdqHash, u8)> = Vec::new();
    let mut rgb = vec![0u8; format.width as usize * format.height as usize * 3];
    let mut out_count: u64 = 0;
    let mut last_pts: Option<i64> = None;
    let mut emit = |frame: Frame, idx: u32, stats: &mut Stats| -> Result<(), VideoError> {
        let sample = samples
            .get(idx as usize)
            .ok_or_else(|| VideoError::Decode("Bild ohne Paket".into()))?;
        if sample.flags & DISCARD != 0 {
            return Ok(());
        }
        let n = if rank_based {
            rank[idx as usize] as u64
        } else {
            if rank[idx as usize] as u64 != out_count {
                stats.order_mismatches += 1;
            }
            out_count
        };
        out_count += 1;
        // ffmpeg nimmt `best_effort_timestamp`: bei einer nicht steigenden PTS-Folge wechselt es auf
        // den DTS des gerade dekodierten Pakets (`guess_correct_pts`); das ist nicht nachgebaut.
        if last_pts.is_some_and(|last| sample.pts <= last) {
            return Err(VideoError::unsupported(
                "pts_not_monotonic",
                &format!("Bild {n}"),
            ));
        }
        last_pts = Some(sample.pts);
        stats.output_frames += 1;
        if frame.width != format.decoded_width
            || frame.height != format.decoded_height
            || frame.chroma_format != ChromaFormat::Yuv420
            || frame.bit_depth != 8
        {
            return Err(VideoError::unsupported(
                "format_change",
                &format!("{}x{} im Strom", frame.width, frame.height),
            ));
        }
        if !n.is_multiple_of(every) {
            return Ok(());
        }
        let (w, h) = (format.width as usize, format.height as usize);
        if (w, h) == (frame.width as usize, frame.height as usize) {
            converter.convert(w, h, &frame.y, &frame.u, &frame.v, &mut rgb)
        } else {
            // Container-Beschnitt rechts/unten: Ausschnitt oben links kopieren.
            let crop = |plane: &[u8], stride: usize, cw: usize, ch: usize| -> Vec<u8> {
                plane
                    .chunks_exact(stride)
                    .take(ch)
                    .flat_map(|row| &row[..cw])
                    .copied()
                    .collect()
            };
            let fw = frame.width as usize;
            let y = crop(&frame.y, fw, w, h);
            let u = crop(&frame.u, fw / 2, w / 2, h / 2);
            let v = crop(&frame.v, fw / 2, w / 2, h / 2);
            converter.convert(w, h, &y, &u, &v, &mut rgb)
        }
        .map_err(|e| VideoError::Decode(e.into()))?;
        let (hash, quality) = oxiframe_core::pdq::hash_rgb24(format.width, format.height, &rgb)
            .ok_or_else(|| VideoError::Decode("PDQ: Größe".into()))?;
        hashed.push((n, sample.pts, hash, quality));
        Ok(())
    };

    let selected = |i: usize| rank[i] != u32::MAX && (rank[i] as u64).is_multiple_of(every);
    let mut buf = Vec::new();
    let mut first_slice = true;
    for (i, sample) in samples.iter().enumerate().take(end).skip(start) {
        buf.resize(sample.size as usize, 0);
        read_exact_at(src, sample.offset, &mut buf)?;
        let nals = parse_avcc(&buf, config.length_size);
        let is_slice =
            |n: &NalUnit| matches!(n.nal_unit_type, NalUnitType::Slice | NalUnitType::SliceIdr);
        let skip = options.mode == Mode::SkipNonRef
            && !selected(i)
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
                if first_slice {
                    if nal.nal_unit_type != NalUnitType::SliceIdr {
                        return Err(VideoError::unsupported(
                            "no_leading_idr",
                            "Strom beginnt nicht mit IDR",
                        ));
                    }
                    first_slice = false;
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
            let frames = decoder
                .decode_nal_with_meta(nal, i as u32)
                .map_err(|e| VideoError::Decode(format!("Paket {i}: {e}")))?;
            for (frame, idx) in frames {
                emit(frame, idx, &mut stats)?;
            }
        }
        if fed_slice {
            stats.decoded_packets += 1;
        }
    }
    for (frame, idx) in decoder.flush_with_meta() {
        emit(frame, idx, &mut stats)?;
    }
    drop(emit);

    if hashed.is_empty() && options.part.is_none() {
        return Err(VideoError::invalid("keine Frames"));
    }
    hashed.sort_by_key(|h| h.0);
    if hashed.windows(2).any(|w| w[0].0 == w[1].0) {
        return Err(VideoError::Decode("Bildnummer doppelt".into()));
    }

    let step = every as f64 / rate;
    let times = if rank_based {
        // Jedes gewählte Bild des Bereichs muss ausgegeben worden sein.
        let expected = planned
            .iter()
            .filter(|&&i| (start..end).contains(&(i as usize)))
            .count();
        if expected != hashed.len() {
            return Err(VideoError::Decode(format!(
                "{} von {expected} gewählten Bildern ausgegeben",
                hashed.len()
            )));
        }
        let all = frame_times(&planned_pts, track.time_base, step, every, rate, &mut stats);
        hashed.iter().map(|h| all[(h.0 / every) as usize]).collect()
    } else {
        let pts: Vec<i64> = hashed.iter().map(|h| h.1).collect();
        frame_times(&pts, track.time_base, step, every, rate, &mut stats)
    };
    let frames = hashed
        .iter()
        .zip(times)
        .map(|(&(n, _, hash, quality), seconds)| FrameHash {
            frame: n,
            seconds,
            quality,
            hash,
            run: 1,
        })
        .collect();
    Ok(Report { frames, stats })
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

/// Paketnummern nach Rang (Anzeigereihenfolge der behaltenen Pakete).
fn rank_order(rank: &[u32]) -> Vec<u32> {
    let mut by_rank: Vec<u32> = (0..rank.len() as u32)
        .filter(|&i| rank[i as usize] != u32::MAX)
        .collect();
    by_rank.sort_by_key(|&i| rank[i as usize]);
    by_rank
}

/// Paketbereich von Teil `k` aus `parts`: Gruppen aufeinanderfolgender IDR-Pakete (Paket 0 zählt
/// immer als Anfang).
fn part_range(
    src: &dyn ByteSource,
    samples: &[crate::demux::Sample],
    length_size: usize,
    k: u32,
    parts: u32,
) -> Result<(usize, usize), VideoError> {
    if parts == 0 || k >= parts {
        return Err(VideoError::invalid(
            "Teil k muss kleiner als die Zahl der Teile sein",
        ));
    }
    // Nur IDR-Pakete taugen als Grenze (bei Open GOP sind Keyframes auch I-Bilder ohne IDR, deren
    // führende B-Bilder die vorige Gruppe brauchen). Gelesen werden nur die NAL-Köpfe der
    // Keyframe-Pakete (Länge + Typbyte), bis zum ersten Slice.
    let mut keys = vec![0];
    let mut head = [0u8; 5];
    for (i, s) in samples.iter().enumerate().skip(1) {
        if s.flags & crate::demux::KEY == 0 {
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
    Ok((at(a), at(b)))
}

/// Zeiten wie `ingest::for_each_frame`: `pts · Zeitbasis`, dann `normalize_times`; bei mehr als
/// 10 % Reparaturen `Frame/Bildrate` (mit Warnung).
fn frame_times(
    pts: &[i64],
    time_base: crate::demux::Rational,
    step: f64,
    every: u64,
    rate: f64,
    stats: &mut Stats,
) -> Vec<f64> {
    let (num, den) = (time_base.0 as f64, time_base.1 as f64);
    let raw: Vec<f64> = pts.iter().map(|&p| p as f64 * num / den).collect();
    let count = raw.len();
    let (times, repairs) = normalize_times(&raw, step);
    if repairs as f64 > MAX_REPAIR_SHARE * count.saturating_sub(1) as f64 {
        stats.time_warning = Some(format!(
            "{repairs} von {} Zeitschritten unplausibel, Zeit = Frame/Bildrate",
            count - 1
        ));
        return (0..count as u64)
            .map(|i| (i * every) as f64 / rate)
            .collect();
    }
    times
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
