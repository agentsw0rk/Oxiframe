//! Schlanker MP4/MOV-Demuxer (ISO BMFF): liest nur `moov` in den Speicher und baut die
//! Pakettabelle des ersten Videostroms. Zeiten und Edit-Lists wie ffmpegs `mov`-Demuxer
//! (libavformat/mov.c, `mov_fix_index`), soweit sie für die unterstützten Fälle gelten:
//!
//! - ohne `elst`: `pts = dts + ctts (+ dts_shift)`;
//! - mit genau einem nicht leeren Eintrag (Rate 1, davor höchstens leere Einträge): Pakete mit
//!   `cts` außerhalb `[media_time, media_time + Dauer)` werden dekodiert, aber verworfen, und die
//!   Zeiten werden so verschoben, dass das früheste behaltene Bild bei 0 liegt;
//! - alles andere (mehrere Abschnitte, Rate ≠ 1, Dauer 0) ist `unsupported:edit_list`.
//!
//! `clap` im Sample-Entry (ffmpeg beschneidet per `crop`-Filter) ergibt `Track::crop`, wenn ffmpeg daraus
//! einen Rand ableitet; unklare Angaben sind `unsupported:container_crop`. Die `tkhd`-Matrix (mal der
//! `mvhd`-Matrix, wie `mov_read_tkhd`) ergibt `Track::transform`; andere Matrizen als Drehung um 90 Grad
//! und Spiegelung sind `unsupported:rotation`.

use crate::VideoError;
use crate::bytes::Bytes;
use crate::demux::{
    Codec, ContainerColor, DISCARD, KEY, MAX_SAMPLE_SIZE, MAX_SAMPLES, Rational, Sample, Track,
    av_reduce, av_rescale, micros_to_shift, ticks_to_micros,
};
use crate::geometry::{Crop, Transform};
use crate::source::{ByteSource, read_exact_at};

/// Größtes `moov`, das gelesen wird (2-h-Film: wenige MB).
const MAX_MOOV: u64 = 256 << 20;

pub fn open(src: &dyn ByteSource) -> Result<Track, VideoError> {
    let moov = find_moov(src)?;
    parse_moov(&moov, src.len())
}

/// Sucht `moov` auf oberster Ebene (liest nur die Boxköpfe) und liefert seinen Inhalt.
fn find_moov(src: &dyn ByteSource) -> Result<Vec<u8>, VideoError> {
    let len = src.len();
    let mut pos = 0u64;
    let mut saw_moof = false;
    while pos + 8 <= len {
        let mut head = [0u8; 16];
        let avail = (len - pos).min(16) as usize;
        read_exact_at(src, pos, &mut head[..avail])?;
        let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64;
        let kind = [head[4], head[5], head[6], head[7]];
        let (size, header) = match size32 {
            0 => (len - pos, 8),
            1 => {
                if avail < 16 {
                    return Err(VideoError::invalid("Boxkopf abgeschnitten"));
                }
                (
                    u64::from_be_bytes(head[8..16].try_into().unwrap_or([0; 8])),
                    16,
                )
            }
            s => (s, 8),
        };
        if size < header {
            return Err(VideoError::invalid("Boxgröße kleiner als Kopf"));
        }
        if &kind == b"moof" {
            saw_moof = true;
        }
        if &kind == b"moov" {
            let body = size - header;
            if body > MAX_MOOV {
                return Err(VideoError::unsupported("moov_too_large", ""));
            }
            if pos + size > len {
                return Err(VideoError::invalid("moov abgeschnitten"));
            }
            let mut data = vec![0u8; body as usize];
            read_exact_at(src, pos + header, &mut data)?;
            return Ok(data);
        }
        pos = pos
            .checked_add(size)
            .ok_or_else(|| VideoError::invalid("Boxgröße"))?;
    }
    if saw_moof {
        return Err(VideoError::unsupported(
            "fragmented_mp4",
            "nur moof ohne moov",
        ));
    }
    Err(VideoError::invalid("kein moov gefunden"))
}

#[derive(Default)]
struct TrakInfo {
    handler: [u8; 4],
    timescale: u32,
    /// Drehung/Spiegelung aus `tkhd` mal `mvhd`-Matrix.
    transform: Option<Result<Transform, &'static str>>,
    codec: Option<[u8; 4]>,
    entries: u32,
    avcc: Option<Vec<u8>>,
    hvcc: Option<Vec<u8>>,
    /// `dvcC`/`dvvC`/`dvwC` (Dolby Vision) oder `lhvC` (Mehrschicht) im Sample-Eintrag.
    dolby_vision: bool,
    layered: bool,
    color: ContainerColor,
    dims: Option<(u32, u32)>,
    clap: Clap,
    stts: Vec<(u32, u32)>,
    ctts: Vec<(u32, i32)>,
    stss: Option<Vec<u32>>,
    stsc: Vec<(u32, u32)>,
    sizes: Vec<u32>,
    chunk_offsets: Vec<u64>,
    /// Edit-List: (Dauer in Film-Zeitskala, media_time, Rate ganz, Rate Bruch).
    elst: Option<Vec<(u64, i64, i16, i16)>>,
}

fn parse_moov(moov: &[u8], file_len: u64) -> Result<Track, VideoError> {
    let mut b = Bytes::new(moov);
    let mut movie_timescale = 0u32;
    let mut video: Option<TrakInfo> = None;
    let mut others: Vec<LightTrak> = Vec::new();
    let mut has_mvex = false;
    // Film-Matrix (`mvhd`); bis dahin 0 wie in ffmpeg (`movie_display_matrix` ist genullt).
    let mut movie_matrix = [0i32; 9];
    while let Some((kind, body)) = b.next_box()? {
        match &kind {
            b"mvhd" => {
                let mut m = Bytes::new(body);
                let version = m.u8()?;
                m.skip(3)?;
                m.skip(if version == 1 { 16 } else { 8 })?;
                movie_timescale = m.u32()?;
                // Dauer, Rate (4), Lautstärke (2), reserviert (10), dann die Matrix.
                if m.skip(if version == 1 { 8 } else { 4 } + 16).is_ok() {
                    for v in &mut movie_matrix {
                        *v = m.i32().unwrap_or(0);
                    }
                }
            }
            b"mvex" => has_mvex = true,
            b"trak" => {
                let light = light_trak(body)?;
                if &light.handler == b"vide" && video.is_none() {
                    video = Some(parse_trak(body, &movie_matrix)?);
                } else {
                    others.push(light);
                }
            }
            _ => {}
        }
    }
    let t = video.ok_or_else(|| VideoError::unsupported("no_video", "kein Videostrom"))?;
    let codec = t
        .codec
        .ok_or_else(|| VideoError::invalid("stsd ohne Eintrag"))?;
    let hevc = matches!(&codec, b"hvc1" | b"hev1");
    match &codec {
        b"avc1" | b"avc3" | b"hvc1" | b"hev1" => {}
        b"encv" => return Err(VideoError::unsupported("encrypted", "")),
        b"dvh1" | b"dvhe" | b"dvav" | b"dva1" | b"dav1" => {
            return Err(VideoError::unsupported(
                "dolby_vision",
                &String::from_utf8_lossy(&codec),
            ));
        }
        other => {
            return Err(VideoError::unsupported(
                "codec",
                &String::from_utf8_lossy(other),
            ));
        }
    }
    if t.entries != 1 {
        return Err(VideoError::unsupported(
            "stsd_entries",
            &t.entries.to_string(),
        ));
    }
    let crop = match t.clap {
        Clap::None => None,
        Clap::Crop(c) => Some(c),
        Clap::Unclear => {
            return Err(VideoError::unsupported(
                "container_crop",
                "MP4 clap (Clean Aperture) nicht auswertbar",
            ));
        }
    };
    let transform = t
        .transform
        .unwrap_or(Ok(Transform::None))
        .map_err(|e| VideoError::unsupported("rotation", e))?;
    if hevc && t.dolby_vision {
        return Err(VideoError::unsupported(
            "dolby_vision",
            "dvcC/dvvC im HEVC-Sample-Eintrag",
        ));
    }
    if hevc && t.layered {
        return Err(VideoError::unsupported("hevc_layers", "lhvC"));
    }
    let avcc = if hevc {
        t.hvcc
            .clone()
            .ok_or_else(|| VideoError::invalid("hvcC fehlt"))?
    } else {
        t.avcc
            .clone()
            .ok_or_else(|| VideoError::invalid("avcC fehlt"))?
    };
    if t.timescale == 0 {
        return Err(VideoError::invalid("Zeitskala 0"));
    }
    if t.sizes.is_empty() {
        if has_mvex {
            return Err(VideoError::unsupported("fragmented_mp4", ""));
        }
        return Err(VideoError::invalid("Videostrom ohne Pakete"));
    }
    let samples = build_samples(&t, movie_timescale, file_len)?;
    let time_base = av_reduce(1, t.timescale as i64, i32::MAX as i64)
        .ok_or_else(|| VideoError::invalid("Zeitbasis"))?;
    let time_shift = file_time_shift(&t, &samples, &others, movie_timescale, time_base)?;
    let (avg, r) = frame_rates(&t);
    check_frame_rate_reliable(&t, avg, r)?;
    Ok(Track {
        container: "mov",
        codec: if hevc { Codec::Hevc } else { Codec::H264 },
        avcc,
        time_base,
        avg_frame_rate: avg,
        r_frame_rate: r,
        color: t.color,
        dims: t.dims,
        crop,
        transform,
        packet_prefix: Vec::new(),
        samples,
        es_map: None,
        time_shift,
        resolved: false,
    })
}

fn full_box<'a>(body: &'a [u8]) -> Result<(u8, Bytes<'a>), VideoError> {
    let mut b = Bytes::new(body);
    let version = b.u8()?;
    b.skip(3)?;
    Ok((version, b))
}

fn parse_trak(body: &[u8], movie_matrix: &[i32; 9]) -> Result<TrakInfo, VideoError> {
    let mut t = TrakInfo::default();
    let mut b = Bytes::new(body);
    while let Some((kind, body)) = b.next_box()? {
        match &kind {
            b"tkhd" => {
                let (version, mut m) = full_box(body)?;
                m.skip(if version == 1 { 32 } else { 20 })?;
                m.skip(16)?; // reserved, layer, alternate_group, volume, reserved
                let mut matrix = [0i32; 9];
                for v in &mut matrix {
                    *v = m.i32()?;
                }
                t.transform = Some(display_transform(&matrix, movie_matrix));
            }
            b"edts" => {
                let mut e = Bytes::new(body);
                while let Some((kind, body)) = e.next_box()? {
                    if &kind == b"elst" {
                        t.elst = Some(parse_elst(body)?);
                    }
                }
            }
            b"mdia" => parse_mdia(body, &mut t)?,
            _ => {}
        }
    }
    Ok(t)
}

fn parse_elst(body: &[u8]) -> Result<Vec<(u64, i64, i16, i16)>, VideoError> {
    let (version, mut m) = full_box(body)?;
    let count = m.u32()?;
    let mut out = Vec::new();
    for _ in 0..count.min(1024) {
        let (duration, media_time) = if version == 1 {
            (m.u64()?, m.i64()?)
        } else {
            (m.u32()? as u64, m.i32()? as i64)
        };
        let rate_int = m.u16()? as i16;
        let rate_frac = m.u16()? as i16;
        out.push((duration, media_time, rate_int, rate_frac));
    }
    if count > 1024 {
        return Err(VideoError::unsupported("edit_list", "zu viele Einträge"));
    }
    Ok(out)
}

fn parse_mdia(body: &[u8], t: &mut TrakInfo) -> Result<(), VideoError> {
    let mut b = Bytes::new(body);
    while let Some((kind, body)) = b.next_box()? {
        match &kind {
            b"mdhd" => {
                let (version, mut m) = full_box(body)?;
                m.skip(if version == 1 { 16 } else { 8 })?;
                t.timescale = m.u32()?;
            }
            b"hdlr" => {
                let (_, mut m) = full_box(body)?;
                m.skip(4)?;
                t.handler = m.fourcc()?;
            }
            b"minf" => {
                let mut mi = Bytes::new(body);
                while let Some((kind, body)) = mi.next_box()? {
                    if &kind == b"stbl" {
                        parse_stbl(body, t)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Liest `count` Einträge, prüft aber vorher, dass der Puffer sie enthalten kann.
fn checked_count(m: &Bytes, count: u32, entry_size: usize) -> Result<usize, VideoError> {
    let count = count as usize;
    if count as u64 > MAX_SAMPLES * 2 || count.saturating_mul(entry_size) > m.remaining() {
        return Err(VideoError::invalid("Tabelle größer als Box"));
    }
    Ok(count)
}

fn parse_stbl(body: &[u8], t: &mut TrakInfo) -> Result<(), VideoError> {
    let mut b = Bytes::new(body);
    while let Some((kind, body)) = b.next_box()? {
        match &kind {
            b"stsd" => {
                let (_, mut m) = full_box(body)?;
                t.entries = m.u32()?;
                if let Some((codec, entry)) = m.next_box()? {
                    t.codec = Some(codec);
                    // Nur Videoeinträge auswerten (`hdlr` steht in `mdia` vor `minf`).
                    if &t.handler == b"vide" {
                        parse_visual_entry(entry, t)?;
                    }
                }
            }
            b"stts" => {
                let (_, mut m) = full_box(body)?;
                let n = m.u32()?;
                let n = checked_count(&m, n, 8)?;
                t.stts = (0..n)
                    .map(|_| Ok((m.u32()?, m.u32()?)))
                    .collect::<Result<_, VideoError>>()?;
            }
            b"ctts" => {
                let (_, mut m) = full_box(body)?;
                let n = m.u32()?;
                let n = checked_count(&m, n, 8)?;
                // ffmpeg liest den Versatz immer als vorzeichenbehaftete Zahl.
                t.ctts = (0..n)
                    .map(|_| Ok((m.u32()?, m.i32()?)))
                    .collect::<Result<_, VideoError>>()?;
            }
            b"stss" => {
                let (_, mut m) = full_box(body)?;
                let n = m.u32()?;
                let n = checked_count(&m, n, 4)?;
                t.stss = Some((0..n).map(|_| m.u32()).collect::<Result<_, _>>()?);
            }
            b"stsc" => {
                let (_, mut m) = full_box(body)?;
                let n = m.u32()?;
                let n = checked_count(&m, n, 12)?;
                t.stsc = (0..n)
                    .map(|_| {
                        let first = m.u32()?;
                        let per = m.u32()?;
                        m.skip(4)?;
                        Ok((first, per))
                    })
                    .collect::<Result<_, VideoError>>()?;
            }
            b"stsz" => {
                let (_, mut m) = full_box(body)?;
                let fixed = m.u32()?;
                let n = m.u32()?;
                if n as u64 > MAX_SAMPLES {
                    return Err(VideoError::unsupported("too_many_samples", &n.to_string()));
                }
                t.sizes = if fixed != 0 {
                    vec![fixed; n as usize]
                } else {
                    let n = checked_count(&m, n, 4)?;
                    (0..n).map(|_| m.u32()).collect::<Result<_, _>>()?
                };
            }
            b"stz2" => {
                let (_, mut m) = full_box(body)?;
                m.skip(3)?;
                let field = m.u8()?;
                let n = m.u32()?;
                if n as u64 > MAX_SAMPLES {
                    return Err(VideoError::unsupported("too_many_samples", &n.to_string()));
                }
                let n = n as usize;
                t.sizes = match field {
                    4 => {
                        let raw = m.take(n.div_ceil(2))?;
                        (0..n)
                            .map(|i| {
                                let byte = raw[i / 2];
                                (if i % 2 == 0 { byte >> 4 } else { byte & 15 }) as u32
                            })
                            .collect()
                    }
                    8 => m.take(n)?.iter().map(|&v| v as u32).collect(),
                    16 => {
                        let n = checked_count(&m, n as u32, 2)?;
                        (0..n)
                            .map(|_| Ok(m.u16()? as u32))
                            .collect::<Result<_, VideoError>>()?
                    }
                    _ => return Err(VideoError::invalid("stz2-Feldgröße")),
                };
            }
            b"stco" => {
                let (_, mut m) = full_box(body)?;
                let n = m.u32()?;
                let n = checked_count(&m, n, 4)?;
                t.chunk_offsets = (0..n)
                    .map(|_| Ok(m.u32()? as u64))
                    .collect::<Result<_, VideoError>>()?;
            }
            b"co64" => {
                let (_, mut m) = full_box(body)?;
                let n = m.u32()?;
                let n = checked_count(&m, n, 8)?;
                t.chunk_offsets = (0..n).map(|_| m.u64()).collect::<Result<_, _>>()?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Ergebnis der `clap`-Auswertung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Clap {
    /// Kein Rand (keine Box, neutral oder von ffmpeg als ungültig verworfen).
    #[default]
    None,
    /// ffmpeg legt `AV_PKT_DATA_FRAME_CROPPING` mit diesem Rand an.
    Crop(Crop),
    /// Nicht sicher auswertbar (Nenner 0, zu kurze Box, plattformabhängiges ffmpeg-Verhalten).
    Unclear,
}

/// Display Matrix des Streams wie `mov_read_tkhd`: `tkhd`-Matrix mal `mvhd`-Matrix (16.16, 16.16, 2.30),
/// dann die Auswahl der CLI (`Transform::from_matrix`).
fn display_transform(tkhd: &[i32; 9], movie: &[i32; 9]) -> Result<Transform, &'static str> {
    const SHIFT: [u32; 3] = [16, 16, 30];
    let mut res = [0i32; 9];
    for i in 0..3 {
        for j in 0..3 {
            for e in 0..3 {
                let term = (i64::from(tkhd[i * 3 + e]) * i64::from(movie[e * 3 + j])) >> SHIFT[e];
                res[i * 3 + j] = (i64::from(res[i * 3 + j]) + term) as i32;
            }
        }
    }
    let identity = res[0] == 1 << 16
        && res[4] == 1 << 16
        && res[8] == 1 << 30
        && [1, 2, 3, 5, 6, 7].iter().all(|&k| res[k] == 0);
    if identity {
        return Ok(Transform::None);
    }
    Transform::from_matrix(&res)
}

/// `clap` (Clean Aperture) wie `mov_read_clap` in ffmpeg: der Rand, den ffmpeg daraus ableitet (die CLI
/// beschneidet dann per `crop`-Filter), `None` bei neutraler oder von ffmpeg als ungültig verworfener
/// Angabe. Unklare Fälle (Nenner 0, zu kurze Box) sind `Unclear`, damit die Kette ablehnt statt einen
/// anderen Hash zu liefern.
fn clap_crop(body: &[u8], width: u32, height: u32) -> Clap {
    let mut b = Bytes::new(body);
    let mut v = [0i32; 8];
    for x in &mut v {
        match b.i32() {
            Ok(n) => *x = n,
            Err(_) => return Clap::Unclear,
        }
    }
    if width == 0 || height == 0 {
        return Clap::None;
    }
    let [awn, awd, ahn, ahd, hon, hod, von, vod] = v;
    if awd == 0 || ahd == 0 || hod == 0 || vod == 0 {
        return Clap::Unclear;
    }
    if awn < 0 || awd < 0 || ahn < 0 || ahd < 0 || hod < 0 || vod < 0 {
        return Clap::None;
    }
    let q = |n: i32, d: i32| f64::from(n) / f64::from(d);
    let (w, h) = (f64::from(width), f64::from(height));
    let (aw, ah) = (q(awn, awd), q(ahn, ahd));
    if w < aw || h < ah {
        return Clap::None;
    }
    let pc_x = (w - 1.0) / 2.0 + q(hon, hod);
    let pc_y = (h - 1.0) / 2.0 + q(von, vod);
    let (hw, hh) = ((aw - 1.0) / 2.0, (ah - 1.0) / 2.0);
    const EPS: f64 = 1e-9;
    let (left, right) = (pc_x - hw, pc_x + hw);
    let (top, bottom) = (pc_y - hh, pc_y + hh);
    if left < -EPS || top < -EPS {
        // ffmpeg wandelt negative Werte nach uint64: Ergebnis hängt von der Plattform ab.
        return Clap::Unclear;
    }
    let (left, right) = ((left + EPS).floor(), (right + EPS).floor());
    let (top, bottom) = ((top + EPS).floor(), (bottom + EPS).floor());
    if bottom > h - 1.0 || right > w - 1.0 {
        return Clap::None;
    }
    let (bottom, right) = (h - 1.0 - bottom, w - 1.0 - right);
    if left == 0.0 && right == 0.0 && top == 0.0 && bottom == 0.0 {
        return Clap::None;
    }
    if left + right < w && top + bottom < h {
        Clap::Crop(Crop {
            top: top as u32,
            bottom: bottom as u32,
            left: left as u32,
            right: right as u32,
        })
    } else {
        Clap::None
    }
}

/// VisualSampleEntry: 78 Bytes fest, danach Kind-Boxen (`avcC`, `colr`, …).
fn parse_visual_entry(entry: &[u8], t: &mut TrakInfo) -> Result<(), VideoError> {
    let mut m = Bytes::new(entry);
    m.skip(24)?;
    let (w, h) = (m.u16()? as u32, m.u16()? as u32);
    t.dims = Some((w, h));
    m.skip(50)?;
    while let Some((kind, body)) = m.next_box()? {
        match &kind {
            b"avcC" => t.avcc = Some(body.to_vec()),
            b"hvcC" => t.hvcc = Some(body.to_vec()),
            b"dvcC" | b"dvvC" | b"dvwC" => t.dolby_vision = true,
            b"lhvC" => t.layered = true,
            b"clap" => t.clap = clap_crop(body, w, h),
            b"colr" => {
                let mut c = Bytes::new(body);
                let colour_type = c.fourcc()?;
                if &colour_type == b"nclx" || &colour_type == b"nclc" {
                    c.skip(4)?; // primaries, transfer
                    let matrix = c.u16()?;
                    t.color.matrix = u8::try_from(matrix).ok();
                    if &colour_type == b"nclx" {
                        t.color.full_range = Some(c.u8()? & 0x80 != 0);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// ffmpeg: `avg_frame_rate = time_scale · Σcount / Σ(count · duration)` aus `stts`
/// (große Deltas, die ffmpeg als Korrekturen deutet, zählen nicht mit); `r_frame_rate` nur bei
/// einem `stts`-Eintrag (oder zweien, der zweite für ein einzelnes Bild).
fn frame_rates(t: &TrakInfo) -> (Option<Rational>, Option<Rational>) {
    let (mut frames, mut duration) = (0i64, 0i64);
    for &(count, delta) in &t.stts {
        frames += count as i64;
        // mov.c: Deltas über max_stts_delta (Standard u32::MAX - 1, also praktisch nie) gelten
        // als negative Korrektur; als Zahl mit Vorzeichen gelesen ist delta dann negativ.
        duration += count as i64 * delta as i64;
    }
    let avg = (frames > 0 && duration > 0)
        .then(|| av_reduce(t.timescale as i64 * frames, duration, i32::MAX as i64))
        .flatten();
    let r = match t.stts.as_slice() {
        [(_, d)] | [(_, d), (1, _)] if *d > 0 => {
            av_reduce(t.timescale as i64, *d as i64, i32::MAX as i64)
        }
        _ => None,
    };
    (avg, r)
}

/// Obergrenze für `avg_frame_rate · größte stts-Dauer (s)`, solange `r_frame_rate` unbekannt ist.
/// Gemessen über 138 H.264-Vektoren als MP4 plus Clips: bitgleiche Fälle höchstens 3,0, Abweichungen
/// ab 5,8 (siehe `docs/wasm-video.md`); 4 liegt dazwischen.
const MAX_AVG_OVER_SLOWEST: i128 = 4;

/// Die CLI wählt bei `avg > 2·r` die Rate `r_frame_rate`. Setzt der Demuxer `r_frame_rate` nicht
/// (mehrere `stts`-Einträge), schätzt ffprobe ihn aus den Zeitstempeln; das ist nicht nachbaubar. Bleibt
/// die mittlere Rate weit über der Rate der langsamsten Pakete (Pakete mit sehr kurzen Dauern
/// verfälschen `avg`), kann `avg > 2·r` gelten und die Kette würde ein anderes `N` wählen als die CLI. Das
/// wird benannt abgelehnt (`unsupported:frame_rate_unreliable`), im Voll-Modus wie bei Skip und Teilen.
fn check_frame_rate_reliable(
    t: &TrakInfo,
    avg: Option<Rational>,
    r: Option<Rational>,
) -> Result<(), VideoError> {
    let (Some((n, d)), None) = (avg, r) else {
        return Ok(());
    };
    let slowest = t
        .stts
        .iter()
        .filter(|&&(count, _)| count > 0)
        .map(|&(_, delta)| delta as i128)
        .max()
        .unwrap_or(0);
    // avg · slowest / timescale > MAX  <=>  n · slowest > MAX · d · timescale
    if n as i128 * slowest > MAX_AVG_OVER_SLOWEST * d as i128 * t.timescale as i128 {
        return Err(VideoError::unsupported(
            "frame_rate_unreliable",
            "r_frame_rate nicht bestimmbar, mittlere Bildrate weit über der der langsamsten Pakete",
        ));
    }
    Ok(())
}

fn build_samples(
    t: &TrakInfo,
    movie_timescale: u32,
    file_len: u64,
) -> Result<Vec<Sample>, VideoError> {
    let n = t.sizes.len();
    // Offsets aus stsc/stco.
    if t.stsc.is_empty() || t.chunk_offsets.is_empty() {
        return Err(VideoError::invalid("stsc/stco fehlt"));
    }
    let mut offsets = Vec::with_capacity(n);
    let chunks = t.chunk_offsets.len();
    let mut s = 0usize;
    for (i, &(first, per)) in t.stsc.iter().enumerate() {
        let first = first.max(1) as usize;
        let end = t
            .stsc
            .get(i + 1)
            .map_or(chunks, |&(next, _)| (next.max(1) as usize - 1).min(chunks));
        for chunk in (first - 1)..end {
            let mut pos = t.chunk_offsets[chunk];
            for _ in 0..per {
                if s >= n {
                    break;
                }
                offsets.push(pos);
                pos = pos.saturating_add(t.sizes[s] as u64);
                s += 1;
            }
        }
    }
    if offsets.len() != n {
        return Err(VideoError::invalid("stsc/stco passen nicht zu stsz"));
    }
    // DTS aus stts.
    let mut dts = Vec::with_capacity(n);
    let mut d = 0i64;
    'outer: for &(count, delta) in &t.stts {
        for _ in 0..count {
            if dts.len() == n {
                break 'outer;
            }
            dts.push(d);
            d += delta as i64;
        }
    }
    if dts.len() != n {
        return Err(VideoError::invalid("stts kürzer als die Pakete"));
    }
    // ctts, dts_shift wie mov_read_ctts (negative Versätze, außer in den letzten zwei Einträgen).
    let mut ctts = vec![0i64; n];
    let mut dts_shift = 0i64;
    if !t.ctts.is_empty() {
        let entries = t.ctts.len();
        let mut i = 0usize;
        for (e, &(count, offset)) in t.ctts.iter().enumerate() {
            if offset < 0 && e + 2 < entries {
                dts_shift = dts_shift.max(-(offset as i64));
            }
            for _ in 0..count {
                if i == n {
                    break;
                }
                ctts[i] = offset as i64;
                i += 1;
            }
        }
    }
    let key: Vec<bool> = match &t.stss {
        None => vec![true; n],
        Some(list) => {
            let mut k = vec![false; n];
            for &idx in list {
                if idx >= 1 && (idx as usize) <= n {
                    k[idx as usize - 1] = true;
                }
            }
            k
        }
    };
    let mut samples = Vec::with_capacity(n);
    for i in 0..n {
        if t.sizes[i] > MAX_SAMPLE_SIZE {
            return Err(VideoError::invalid("Paket zu groß"));
        }
        if offsets[i].saturating_add(t.sizes[i] as u64) > file_len {
            return Err(VideoError::invalid(
                "Paket hinter dem Dateiende (abgeschnitten?)",
            ));
        }
        samples.push(Sample {
            offset: offsets[i],
            size: t.sizes[i],
            pts: dts[i] + dts_shift + ctts[i],
            flags: if key[i] { KEY } else { 0 },
        });
    }
    if let Some(elst) = &t.elst {
        apply_edit_list(
            &mut samples,
            &dts,
            &ctts,
            dts_shift,
            elst,
            t.timescale,
            movie_timescale,
        )?;
    }
    Ok(samples)
}

/// Edit-List wie `mov_fix_index` für den Fall „ein Abschnitt, Rate 1“.
fn apply_edit_list(
    samples: &mut [Sample],
    dts: &[i64],
    ctts: &[i64],
    dts_shift: i64,
    elst: &[(u64, i64, i16, i16)],
    timescale: u32,
    movie_timescale: u32,
) -> Result<(), VideoError> {
    if movie_timescale == 0 {
        return Err(VideoError::invalid("mvhd-Zeitskala 0"));
    }
    let rescale = |d: u64| {
        av_rescale(
            i64::try_from(d).unwrap_or(i64::MAX),
            timescale as i64,
            movie_timescale as i64,
        )
        .ok_or_else(|| VideoError::invalid("Edit-Dauer"))
    };
    let mut empty = 0i64;
    let mut edits = elst.iter().peekable();
    while let Some(&&(duration, -1, _, _)) = edits.peek() {
        empty += rescale(duration)?;
        edits.next();
    }
    let rest: Vec<_> = edits.collect();
    let &[&(duration, media_time, rate_int, rate_frac)] = rest.as_slice() else {
        return Err(VideoError::unsupported(
            "edit_list",
            &format!("{} Abschnitte", rest.len()),
        ));
    };
    if rate_int != 1 || rate_frac != 0 || media_time < 0 {
        return Err(VideoError::unsupported("edit_list", "Rate oder Startzeit"));
    }
    let duration = rescale(duration)?;
    if duration <= 0 {
        return Err(VideoError::unsupported("edit_list", "Dauer 0"));
    }
    let end = media_time.saturating_add(duration);
    // Erstes Paket (Dekodierreihenfolge) im Abschnitt: ab dort zählt der neue DTS.
    let mut first_dts = None;
    let mut min_corrected: Option<i64> = None;
    for (i, s) in samples.iter_mut().enumerate() {
        // ffmpeg: `curr_cts = current->timestamp + dts_shift + ctts` mit `timestamp = dts_roh − dts_shift` (`mov_build_index`:
        // `current_dts -= sc->dts_shift`), also `dts_roh + ctts`; `dts` hier ist der rohe stts-Wert.
        let cts = dts[i] + ctts[i];
        if cts < media_time || cts >= end {
            s.flags |= DISCARD;
            continue;
        }
        let first = *first_dts.get_or_insert(dts[i]);
        let corrected = dts[i] - first + empty + ctts[i] + dts_shift;
        min_corrected = Some(min_corrected.map_or(corrected, |m: i64| m.min(corrected)));
    }
    let Some(first) = first_dts else {
        return Err(VideoError::invalid("Edit-List enthält kein Bild"));
    };
    let shift = min_corrected.filter(|&m| m > 0).unwrap_or(0);
    for (i, s) in samples.iter_mut().enumerate() {
        // Verworfene Pakete vor dem Abschnitt behalten in ffmpeg den Start-DTS; ihre Zeit wird
        // nie ausgegeben.
        let new_dts = (dts[i] - first).max(0) + empty;
        s.pts = new_dts + dts_shift + ctts[i] - shift;
    }
    Ok(())
}

/// Was für die Startzeit der Datei von einer anderen Spur gebraucht wird.
struct LightTrak {
    handler: [u8; 4],
    timescale: u32,
    elst: Option<Vec<(u64, i64, i16, i16)>>,
}

fn light_trak(body: &[u8]) -> Result<LightTrak, VideoError> {
    let mut t = LightTrak {
        handler: [0; 4],
        timescale: 0,
        elst: None,
    };
    let mut b = Bytes::new(body);
    while let Some((kind, body)) = b.next_box()? {
        match &kind {
            b"edts" => {
                let mut e = Bytes::new(body);
                while let Some((kind, body)) = e.next_box()? {
                    if &kind == b"elst" {
                        t.elst = Some(parse_elst(body)?);
                    }
                }
            }
            b"mdia" => {
                let mut m = Bytes::new(body);
                while let Some((kind, body)) = m.next_box()? {
                    match &kind {
                        b"mdhd" => {
                            let (version, mut x) = full_box(body)?;
                            x.skip(if version == 1 { 16 } else { 8 })?;
                            t.timescale = x.u32()?;
                        }
                        b"hdlr" => {
                            let (_, mut x) = full_box(body)?;
                            x.skip(4)?;
                            t.handler = x.fourcc()?;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Ok(t)
}

/// Dauer der leeren Edits am Anfang der Edit-List in Ticks der Spur (`mov_fix_index`:
/// `empty_edits_sum_duration`, jede Dauer einzeln von der Film- in die Spur-Zeitskala gerundet).
fn leading_empty(
    elst: &[(u64, i64, i16, i16)],
    timescale: u32,
    movie_timescale: u32,
) -> Result<i64, VideoError> {
    if movie_timescale == 0 {
        return Err(VideoError::invalid("mvhd-Zeitskala 0"));
    }
    let mut empty = 0i64;
    for &(duration, media_time, _, _) in elst {
        if media_time != -1 {
            break;
        }
        empty += av_rescale(
            i64::try_from(duration).unwrap_or(i64::MAX),
            timescale as i64,
            movie_timescale as i64,
        )
        .ok_or_else(|| VideoError::invalid("Edit-Dauer"))?;
    }
    Ok(empty)
}

/// `Track::time_shift` wie ffmpeg-CLI: `ts_offset = -Startzeit der Datei`, die Startzeit der Datei ist
/// das Minimum der Startzeiten aller Video- und Audiospuren (`update_stream_timings`), jeweils
/// in Mikrosekunden. Startzeit einer Spur mit Edit-List: Summe der führenden leeren Edits
/// (`mov_fix_index`), sonst die erste PTS (Video) bzw. 0 (Audio). Die PTS des Videos liegen hier ohne
/// diese Startzeit (Bild 0 bei 0), also `+ leere Edits` zurück auf ffmpegs Rohzeit. Andere Spuren
/// (Untertitel, Timecode, Daten) zählen nur, wenn sie weniger als 1 s vor dem Rest beginnen; dann
/// hängt das Ergebnis von ffmpegs Probe ab und wird abgelehnt.
fn file_time_shift(
    t: &TrakInfo,
    samples: &[Sample],
    others: &[LightTrak],
    movie_timescale: u32,
    time_base: Rational,
) -> Result<i64, VideoError> {
    let bad = || VideoError::invalid("Startzeit");
    let (base, video_start) = match &t.elst {
        Some(elst) => {
            let empty = leading_empty(elst, t.timescale, movie_timescale)?;
            (empty, empty)
        }
        None => {
            let kept = samples.iter().filter(|s| s.flags & DISCARD == 0);
            (0, kept.map(|s| s.pts).min().unwrap_or(0))
        }
    };
    let mut start = ticks_to_micros(video_start, time_base).ok_or_else(bad)?;
    let mut text: Option<i64> = None;
    for o in others {
        if o.timescale == 0 {
            continue;
        }
        let ticks = match &o.elst {
            Some(elst) => leading_empty(elst, o.timescale, movie_timescale)?,
            None => 0,
        };
        let micros = ticks_to_micros(ticks, (1, o.timescale as i64)).ok_or_else(bad)?;
        if &o.handler == b"soun" || &o.handler == b"vide" {
            start = start.min(micros);
        } else {
            text = Some(text.map_or(micros, |m: i64| m.min(micros)));
        }
    }
    if let Some(text) = text
        && text < start
        && start - text < 1_000_000
    {
        return Err(VideoError::unsupported(
            "start_time",
            "Untertitel-/Datenspur beginnt knapp vor Video und Audio",
        ));
    }
    Ok(base + micros_to_shift(start, time_base).ok_or_else(bad)?)
}

#[cfg(test)]
mod tests {
    use super::{Clap, clap_crop, display_transform};
    use crate::geometry::{Crop, Transform};

    fn clap(v: [i32; 8]) -> Vec<u8> {
        v.iter().flat_map(|n| n.to_be_bytes()).collect()
    }

    fn crop(t: u32, b: u32, l: u32, r: u32) -> Clap {
        Clap::Crop(Crop {
            top: t,
            bottom: b,
            left: l,
            right: r,
        })
    }

    #[test]
    fn clap_semantics_like_ffmpeg() {
        // Volle Größe, mittig: neutral.
        assert_eq!(
            clap_crop(&clap([640, 1, 360, 1, 0, 1, 0, 1]), 640, 360),
            Clap::None
        );
        // Rand 20/20/10/10.
        assert_eq!(
            clap_crop(&clap([600, 1, 340, 1, 0, 1, 0, 1]), 640, 360),
            crop(10, 10, 20, 20)
        );
        // Versatz allein (Apertur voll, Offset 1): ffmpeg lehnt als ungültig ab (bottom > h-1).
        assert_eq!(
            clap_crop(&clap([640, 1, 360, 1, 1, 1, 0, 1]), 640, 360),
            Clap::None
        );
        // Gebrochene Werte: Apertur 639 breit, Offset 0 -> links 0, rechts 1.
        assert_eq!(
            clap_crop(&clap([639, 1, 360, 1, 0, 1, 0, 1]), 640, 360),
            crop(0, 0, 0, 1)
        );
        // Größer als das Bild, negativ: ungültig, ignoriert.
        assert_eq!(
            clap_crop(&clap([700, 1, 360, 1, 0, 1, 0, 1]), 640, 360),
            Clap::None
        );
        assert_eq!(
            clap_crop(&clap([-1, 1, 360, 1, 0, 1, 0, 1]), 640, 360),
            Clap::None
        );
        // Nenner 0 und zu kurze Box: unklar, ablehnen.
        assert_eq!(
            clap_crop(&clap([600, 0, 340, 1, 0, 1, 0, 1]), 640, 360),
            Clap::Unclear
        );
        assert_eq!(clap_crop(&[0; 12], 640, 360), Clap::Unclear);
        // Unbekannte Bildgröße: ffmpeg bricht ab, kein Rand.
        assert_eq!(
            clap_crop(&clap([600, 1, 340, 1, 0, 1, 0, 1]), 0, 0),
            Clap::None
        );
    }

    #[test]
    fn display_matrix_times_movie_matrix() {
        const U: i32 = 1 << 16;
        let ident = [U, 0, 0, 0, U, 0, 0, 0, 1 << 30];
        let rot90 = [0, U, 0, -U, 0, 0, 0, 0, 1 << 30];
        assert_eq!(display_transform(&ident, &ident), Ok(Transform::None));
        assert_eq!(display_transform(&rot90, &ident), Ok(Transform::Clock));
        // Drehung im Film, `tkhd` neutral: ffmpeg multipliziert beide.
        assert_eq!(display_transform(&ident, &rot90), Ok(Transform::Clock));
        // Zweimal 90 Grad = 180 Grad.
        assert_eq!(display_transform(&rot90, &rot90), Ok(Transform::Rot180));
        // Keine `mvhd`-Matrix (0): Produkt 0, ffmpeg dreht nicht.
        assert_eq!(display_transform(&rot90, &[0; 9]), Ok(Transform::None));
        let skew = [U, U, 0, 0, U, 0, 0, 0, 1 << 30];
        assert!(display_transform(&skew, &ident).is_err());
    }
}
