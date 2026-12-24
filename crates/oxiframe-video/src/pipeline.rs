//! Die Kette von der Datei zur Hash-Liste, mit Frame-Auswahl und Zeiten wie `oxiframe hash`
//! (`src/ingest.rs`): jeder `N`-te ausgegebene Frame (`select='not(mod(n,N))'`,
//! `-fps_mode passthrough`), `N = trunc(seconds_per_hash · Bildrate)` mit der Bildrate wie
//! ffprobes `avg_frame_rate` (bei `avg > 2·r` gilt `r_frame_rate`), Zeit = PTS des Frames
//! (`pts · time_base`), dann `normalize_times` wie in der CLI.
//!
//! Die Pipeline ist codec-neutral: sie kennt nur Pakete (`Track`/`Sample`) und dekodierte Bilder
//! ([`crate::decoder::Decoded`]). H.264 und MPEG-2 stecken hinter [`PacketDecoder`]; die Wahl trifft
//! [`Track::codec`].

use oxiframe_core::hash::FrameHash;
use rust_h264::nal::parse_avcc_config;

use crate::VideoError;
use crate::decoder::{
    Decoded, H264Decoder, Output, PacketDecoder, round_chroma_10bit, round_luma_10bit,
};
use crate::demux::{self, Codec, DISCARD, Track};
use crate::geometry::{Crop, Transform};
use crate::hevc::{self, HevcDecoder};
use crate::mpeg2::{self, Mpeg2Decoder};
use crate::scale::{ScaleError, ScalePlan};
use crate::source::ByteSource;
use crate::swscale::{self, GeneralPlan, PlanError};
use crate::yuv::{ColorMatrix, Subsampling, YuvToRgb};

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

/// Anteil der Zeitschritte, der höchstens repariert werden darf, bevor auf `Frame/Bildrate` zurückgefallen wird.
const MAX_REPAIR_SHARE: f64 = 0.1;

/// Macht aus rohen Zeitstempeln (Sekunden) streng monotone Zeiten, Frame 0 = 0 s (die einzige Fassung; die CLI nutzt sie
/// über die Kette, die alte ffmpeg-Referenz hat eine eigene Kopie). Gleiche Rechnung,
/// gleiche Reihenfolge der Gleitkomma-Operationen wie in der alten CLI. `nominal_step` ist der erwartete Abstand zweier
/// gewählter Frames (`N / Bildrate`); Schritte mit `0 < Δ ≤ max(60 s, 20·nominal_step)` bleiben erhalten, Stillstand,
/// Rücksprünge und große Sprünge werden durch `nominal_step` ersetzt. Zweiter Wert: Zahl der Reparaturen.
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

/// Bildrate des Stroms, wie `ingest::parse_frame_rate` auf ffprobes `r_frame_rate,avg_frame_rate`: `avg_frame_rate`,
/// außer sie ist mehr als doppelt so groß wie `r_frame_rate` (dann `r_frame_rate`); fehlt `avg_frame_rate` oder ist
/// sie ungültig, gilt `r_frame_rate`. `None`, wenn keine von beiden brauchbar ist (Zähler und Nenner > 0).
///
/// Das ist dieselbe Rate, mit der die Kette den Abstand `Stats::every = max(1, trunc(seconds_per_hash · rate))`
/// rechnet; ohne Rate lehnt sie mit `unsupported:no_frame_rate` ab.
pub fn frame_rate(track: &Track) -> Option<f64> {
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

/// Geprüfte Stromparameter (aus der ersten SPS bzw. dem ersten Sequenzkopf).
struct StreamFormat {
    /// Größe, wie der Dekoder die Bilder liefert (H.264: nach dem Beschnitt der SPS).
    decoded_width: u32,
    decoded_height: u32,
    /// Größe nach dem Beschnitt auf die Containergröße (siehe [`output_size`]); so groß ist das Bild vor
    /// dem Container-Beschnitt (`crop`-Filter) und der Drehung.
    width: u32,
    height: u32,
    subsampling: Subsampling,
    /// Tiefe der Dekoderausgabe (8, oder 10 bei 4:2:2: dann auf 8 Bit gerundet, siehe `decoder.rs`).
    bit_depth: u8,
    matrix: ColorMatrix,
    full_range: bool,
    /// Container-Beschnitt als Rechteck `(x, y, w, h)` im Bild `width`×`height`.
    rect: (u32, u32, u32, u32),
    /// Drehung/Spiegelung nach dem Beschnitt (Container-Matrix oder SEI).
    transform: Transform,
    /// Größe der Ausgabe nach Beschnitt und Drehung: darauf läuft PDQ.
    out_width: u32,
    out_height: u32,
    /// Allgemeiner swscale-Pfad (`swscale.rs`) für die Größe des Beschnitts `rect`; `None`: Tabellenpfad (`yuv.rs`).
    general: Option<GeneralPlan>,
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

fn check_sps(rbsp: &[u8], track: &Track) -> Result<StreamFormat, VideoError> {
    let sps =
        rust_h264::sps::parse_sps(rbsp).map_err(|e| VideoError::Decode(format!("SPS: {e}")))?;
    // Grau (4:0:0) liefert der Dekoder als 4:2:0 mit U/V = 128, wie ffmpeg (`yuvj420p`/`yuv420p`).
    let subsampling = match sps.chroma_format_idc {
        0 | 1 => Subsampling::Yuv420,
        2 => Subsampling::Yuv422,
        _ => return Err(VideoError::unsupported("pix_fmt", "yuv444p")),
    };
    // 8 Bit in allen drei Formaten; 10 Bit bei 4:2:2 (swscale: auf 8 Bit gerundet, dann dieselbe
    // Tabellenwandlung, siehe `decoder::round_luma_10bit`) und bei 4:2:0 (allgemeiner Skalierer mit Lanczos in
    // der Chroma, `swscale.rs`, Etappe 4). Grau mit 10 Bit und alles andere (9, 12, 14 Bit): `bit_depth`.
    let (luma, chroma) = (
        sps.bit_depth_luma_minus8 + 8,
        sps.bit_depth_chroma_minus8 + 8,
    );
    let bit_depth = match (luma, chroma, sps.chroma_format_idc) {
        (8, 8, _) => 8,
        (10, 10, 1 | 2) => 10,
        _ => {
            return Err(VideoError::unsupported(
                "bit_depth",
                &format!("{luma} Bit (Chroma {chroma} Bit)"),
            ));
        }
    };
    if sps.crop_left() != 0 || sps.crop_top() != 0 {
        return Err(VideoError::unsupported(
            "crop_offset",
            "Beschnitt links/oben",
        ));
    }
    let (decoded_width, decoded_height) = (sps.width(), sps.height());
    if !decoded_width.is_multiple_of(2) || !decoded_height.is_multiple_of(2) {
        // Nur bei Grau möglich (Crop-Einheit 1); die Chroma-Ebenen wären halbiert-gerundet.
        return Err(VideoError::unsupported(
            "odd_size",
            &format!("{decoded_width}x{decoded_height} (SPS)"),
        ));
    }
    let (width, height) = output_size((decoded_width, decoded_height), track.dims);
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
        subsampling,
        bit_depth,
        decoded_width,
        decoded_height,
        width,
        height,
        matrix,
        full_range,
        rect: (0, 0, width, height),
        transform: Transform::None,
        out_width: width,
        out_height: height,
        general: None,
    })
}

/// Nimmt swscale für ein Bild dieser Größe den allgemeinen Skalierer statt des Tabellenkonverters?
/// Der Sonderkonverter (`swscale_unscaled.c`) gilt nur für 8 Bit (`yuv420p`/`yuv422p`) und gerade Höhe. 4:2:2 mit
/// 10 Bit läuft immer über den allgemeinen Pfad; bei geraden Maßen ist der Vertikalfilter dort die Identität,
/// das Ergebnis gleich „auf 8 Bit runden, dann Tabelle“ (`decoder::round_luma_10bit`), das spart Rechenzeit.
fn needs_general(subsampling: Subsampling, bit_depth: u8, width: u32, height: u32) -> bool {
    match (subsampling, bit_depth) {
        (_, 8) => !height.is_multiple_of(2),
        (Subsampling::Yuv420, _) => true,
        (Subsampling::Yuv422, _) => !width.is_multiple_of(2) || !height.is_multiple_of(2),
    }
}

/// Legt Beschnitt und Drehung fest und prüft die Maße der Ausgabe. Reihenfolge wie in der CLI:
/// erst `crop` (Container), dann `transpose`/`hflip`/`vflip`.
///
/// Welchen Pfad swscale für das Bild nach dem Beschnitt (`rect`) nimmt, entscheidet [`needs_general`]:
/// Tabellenpfad (`yuv.rs`: gerade Höhe, 8 Bit, bzw. 4:2:2 mit 10 Bit und geraden Maßen) oder allgemeiner
/// Skalierer (`swscale.rs`: ungerade Höhe, 4:2:0 mit 10 Bit, 4:2:2 mit 10 Bit und ungerader Breite). Der
/// allgemeine Pfad rechnet auf den beschnittenen YUV-Ebenen (der Vertikalfilter sieht den Rand) und nur
/// ohne Drehung; bei einem Beschnitt muss das ganze Bild gerade Maße haben (nicht belegt, sonst).
/// Der Tabellenpfad rechnet das ganze Bild und beschneidet/dreht danach die RGB-Pixel: gerade Höhe vor und
/// nach dem Beschnitt; ungerade Breite nur ohne Beschnitt, ohne Drehung und bei 4:2:0 (letzte Spalte
/// schwarz, siehe `yuv.rs`). Ein Beschnitt macht die Breite immer gerade (`crop` rundet auf das Chroma-Raster).
fn plan_geometry(
    f: &mut StreamFormat,
    crop: Option<Crop>,
    transform: Transform,
    scaled: bool,
) -> Result<(), VideoError> {
    let odd =
        |w: u32, h: u32, what: &str| VideoError::unsupported("odd_size", &format!("{w}x{h}{what}"));
    let vsub = match f.subsampling {
        Subsampling::Yuv420 => 1,
        Subsampling::Yuv422 => 0,
    };
    f.rect = match crop {
        None => (0, 0, f.width, f.height),
        Some(c) => c.rect(f.width, f.height, 1, vsub).ok_or_else(|| {
            VideoError::unsupported(
                "container_crop",
                &format!("Beschnitt {c:?} ungültig für {}x{}", f.width, f.height),
            )
        })?,
    };
    let (cw, ch) = (f.rect.2, f.rect.3);
    if needs_general(f.subsampling, f.bit_depth, cw, ch) {
        let frame_odd = !f.width.is_multiple_of(2) || !f.height.is_multiple_of(2);
        if crop.is_some() && frame_odd {
            return Err(odd(
                f.width,
                f.height,
                " mit Beschnitt (allgemeiner swscale-Pfad)",
            ));
        }
        // Mit Skalierung dreht die Kette die YUV-Ebenen vor dem Skalierer (`scale.rs`), auch bei 10 Bit; nur ungerade
        // Maße bleiben abgelehnt. Bei gleicher Größe wie das Ziel gilt wieder der allgemeine Pfad ohne Drehung
        // ([`make_scale_plan`] lehnt das dann ab).
        let rotate_in_scaler = scaled && !frame_odd && ch.is_multiple_of(2) && cw.is_multiple_of(2);
        if transform != Transform::None && !rotate_in_scaler {
            let what = " mit Drehung (allgemeiner swscale-Pfad)";
            return Err(
                if frame_odd || !ch.is_multiple_of(2) || !cw.is_multiple_of(2) {
                    odd(cw, ch, what)
                } else {
                    VideoError::unsupported(
                        "rotation",
                        &format!("{cw}x{ch}, {} Bit: {what}", f.bit_depth),
                    )
                },
            );
        }
        f.general = Some(GeneralPlan::new(cw as usize, ch as usize, vsub).map_err(
            |e| match e {
                PlanError::Size => VideoError::unsupported(
                    "size",
                    &format!(
                        "{cw}x{ch} (allgemeiner swscale-Pfad bis {})",
                        swscale::MAX_DIM
                    ),
                ),
                PlanError::Path => VideoError::unsupported(
                    "swscale_path",
                    &format!("{cw}x{ch}: Filter nicht nachgebaut"),
                ),
            },
        )?);
    } else {
        f.general = None;
        if !f.height.is_multiple_of(2) {
            return Err(odd(f.width, f.height, ""));
        }
        if !ch.is_multiple_of(2) {
            return Err(odd(cw, ch, " nach Beschnitt"));
        }
        if !cw.is_multiple_of(2)
            && (f.subsampling != Subsampling::Yuv420 || transform != Transform::None)
        {
            return Err(odd(cw, ch, ""));
        }
    }
    // `transpose` auf 4:2:2 ergibt 4:4:0 (Chroma 1×2), das ffmpeg erst umwandelt; die Pixel weichen dann
    // um wenige Stufen von der RGB-Drehung ab (gemessen). Spiegelungen und 180 Grad sind unkritisch.
    if transform.swaps_dims() && f.subsampling == Subsampling::Yuv422 {
        return Err(VideoError::unsupported(
            "rotation",
            "Drehung um 90 Grad bei 4:2:2 (ffmpeg wandelt das Pixelformat)",
        ));
    }
    f.transform = transform;
    (f.out_width, f.out_height) = if transform.swaps_dims() {
        (ch, cw)
    } else {
        (cw, ch)
    };
    check_dims(f.out_width, f.out_height)
}

/// Größenprüfung der Ausgabe (gilt für alle Codecs).
fn check_dims(width: u32, height: u32) -> Result<(), VideoError> {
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
    Ok(())
}

/// HEVC: Format aus der Prüfung des Stroms ([`hevc::scan`]). Größe nach dem `conformance_window` (ffmpeg wendet es immer an,
/// die Containergröße zählt nicht); Farbe: nur aus der VUI (anders als bei H.264 zählt der Container nicht).
fn check_hevc(scan: &hevc::Scan) -> Result<StreamFormat, VideoError> {
    let f = &scan.format;
    // Gemessen (ffmpeg 8.1.2, `colr`/Matroska `Colour` auf einem Strom ohne VUI-Farbangaben): libavcodec setzt Bereich und
    // Matrix bei jeder SPS aus der VUI (ohne Angabe: begrenzt und unbestimmt), die Angaben des Containers gelten nicht.
    let matrix = ColorMatrix::from_code(f.matrix)
        .ok_or_else(|| VideoError::unsupported("color_matrix", &f.matrix.to_string()))?;
    let full_range = f.full_range;
    Ok(StreamFormat {
        subsampling: Subsampling::Yuv420,
        bit_depth: f.bit_depth,
        decoded_width: f.width,
        decoded_height: f.height,
        width: f.width,
        height: f.height,
        matrix,
        full_range,
        rect: (0, 0, f.width, f.height),
        transform: Transform::None,
        out_width: f.width,
        out_height: f.height,
        general: None,
    })
}

/// MPEG-2: nur gerade Maße (ungerade sind nicht gemessen).
fn check_even(width: u32, height: u32) -> Result<(), VideoError> {
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(VideoError::unsupported(
            "odd_size",
            &format!("{width}x{height}"),
        ));
    }
    Ok(())
}

/// MPEG-2: Format aus dem ersten Sequenzkopf, Farbe nach dem Stromwert vor dem Containerwert,
/// sonst BT.601 wie swscale (siehe [`mpeg2::matrix_for`]); Bereich immer begrenzt.
fn check_mpeg2(src: &dyn ByteSource, track: &Track) -> Result<StreamFormat, VideoError> {
    let first = track
        .samples
        .first()
        .ok_or_else(|| VideoError::invalid("keine Pakete"))?;
    // Beschnitt und Drehung gibt es für MPEG-2 nicht (die CLI würde sie anwenden): benannt ablehnen.
    if track.crop.is_some() {
        return Err(VideoError::unsupported(
            "container_crop",
            "Beschnitt bei MPEG-2",
        ));
    }
    if track.transform != Transform::None {
        return Err(VideoError::unsupported("rotation", "Drehung bei MPEG-2"));
    }
    let f = mpeg2::probe_format(src, first)?;
    // Weicht die Größe des Containers von der des Sequenzkopfs ab, ist nicht belegt, was ffmpeg tut.
    if let Some((w, h)) = track.dims.filter(|&(w, h)| w != 0 && h != 0)
        && (w, h) != (f.width, f.height)
    {
        return Err(VideoError::unsupported(
            "container_size",
            &format!("Container {w}x{h}, Sequenzkopf {}x{}", f.width, f.height),
        ));
    }
    check_dims(f.width, f.height)?;
    check_even(f.width, f.height)?;
    let matrix = mpeg2::matrix_for(&f, track.color.matrix)?;
    Ok(StreamFormat {
        decoded_width: f.width,
        decoded_height: f.height,
        width: f.width,
        height: f.height,
        subsampling: f.subsampling,
        bit_depth: 8,
        matrix,
        full_range: false,
        rect: (0, 0, f.width, f.height),
        transform: Transform::None,
        out_width: f.width,
        out_height: f.height,
        general: None,
    })
}

/// Ausschnitt `(x, y, w, h)` einer Ebene mit Zeilenlänge `stride`; ohne Kopie, wenn es die ganze Ebene ist.
fn region<T: Copy>(
    plane: &[T],
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
) -> std::borrow::Cow<'_, [T]> {
    if x == 0 && y == 0 && w == stride && plane.len() == w * h {
        return std::borrow::Cow::Borrowed(plane);
    }
    std::borrow::Cow::Owned(
        plane
            .chunks_exact(stride)
            .skip(y)
            .take(h)
            .flat_map(|row| &row[x..x + w])
            .copied()
            .collect(),
    )
}

/// Tabellenpfad für das ganze Bild `(w, h)`. Ist das Bild kleiner als der Dekoder-Rahmen `(fw, fh)`
/// (Container-Beschnitt rechts/unten), wird der Ausschnitt oben links genommen.
fn convert_table<L: Copy + Into<usize> + 'static>(
    converter: &YuvToRgb,
    format: &StreamFormat,
    ((w, h), (fw, fh)): ((usize, usize), (usize, usize)),
    y: &[L],
    u: &[u8],
    v: &[u8],
    rgb: &mut [u8],
) -> Result<(), &'static str> {
    if (w, h) == (fw, fh) {
        return converter.convert_planar(format.subsampling, w, h, y, u, v, rgb);
    }
    let ch = match format.subsampling {
        Subsampling::Yuv420 => h / 2,
        Subsampling::Yuv422 => h,
    };
    let y = region(y, fw, 0, 0, w, h);
    let u = region(u, fw / 2, 0, 0, w.div_ceil(2), ch);
    let v = region(v, fw / 2, 0, 0, w.div_ceil(2), ch);
    converter.convert_planar(format.subsampling, w, h, &y, &u, &v, rgb)
}

/// Hasht den ersten Videostrom der Quelle wie `oxiframe hash`.
pub fn hash_video(src: &dyn ByteSource, options: &Options) -> Result<Report, VideoError> {
    let sph = options.seconds_per_hash;
    if !sph.is_finite() || sph < 0.0 {
        return Err(VideoError::invalid("Sekunden pro Hash müssen >= 0 sein"));
    }
    let track = demux::open(src)?;
    hash_track(src, &track, options)
}

/// Wie [`hash_video`] für eine schon gelesene Pakettabelle (Demuxer, Tests ohne Demuxer).
pub fn hash_track(
    src: &dyn ByteSource,
    track: &Track,
    options: &Options,
) -> Result<Report, VideoError> {
    hash_track_inner(src, track, options, None, None).map_err(index_error)
}

/// Empfänger der RGB-Bilder: `(Nummer, Breite, Höhe, rgb)`; `rgb` ist `Breite · Höhe · 3` Bytes RGB24, zeilenweise.
///
/// Siehe [`hash_track_with_frames`] für den Vertrag. Der Empfänger ist ein `FnMut` ohne Rückgabewert: Er kann den
/// Lauf nicht abbrechen (ein laufender Teil läuft zu Ende; Abbruch geht über `Options::part`).
pub type FrameSink<'a> = dyn FnMut(u64, u32, u32, &[u8]) + 'a;

/// Wie [`hash_track`], reicht aber zusätzlich jedes gewählte Bild als RGB24 an `sink` weiter. Das ist die stabile
/// Bild-Schnittstelle der Kette (für die CLI, Einbettungen und Tests); die Hashes bleiben dieselben wie bei
/// [`hash_track`].
///
/// # Vertrag
///
/// - **Wann:** `sink` wird je gewähltem Bild genau einmal aufgerufen, in **aufsteigender** Bildnummer, mit
///   `(number, width, height, rgb)` und zwar **nach** Beschnitt (Container- und SPS-Beschnitt) und Drehung/Spiegelung
///   und **vor** PDQ. `number` ist dieselbe Nummer wie `FrameHash::frame` des zugehörigen Eintrags in
///   [`Report::frames`] (`every`-Raster der Bilder: `0, N, 2N, …`; bei `part` nur die Nummern des Teils).
///   `width`/`height` sind die Größe des übergebenen Bildes; sie gleichen `Stats::width`/`Stats::height`.
///   `rgb` gilt nur für die Dauer des Aufrufs; wer das Bild behalten will, kopiert es.
/// - **Skalierung:** diese Funktion skaliert nicht; für `--downsample` und Einbettungen gibt es
///   [`hash_track_with_frames_scaled`].
/// - **Fehler:** Bricht der Lauf mit einem [`VideoError`] ab (Ablehnung `unsupported:…`, kaputter Strom, Lesefehler,
///   `decode:`-Fehler), kann `sink` schon für **früher gewählte** Bilder aufgerufen worden sein. Ein Aufrufer, der
///   nur ganze Läufe annimmt (wie der Rückfall auf den einkernigen Lauf), muss diese Bilder bei `Err` verwerfen.
///   Nach einem `Err` wird `sink` nicht mehr aufgerufen.
/// - **Panic-Freiheit:** Die Kette paniert auf keiner Eingabe (die Fuzz-Tests in `tests/*fuzz*.rs` und `robust.rs`
///   sichern das); Fehler kommen als `Err`. Eine Panik in `sink` selbst läuft durch den Lauf nach außen.
/// - **Modus und Teile:** Mit `Options::mode == Mode::SkipNonRef` werden nicht gewählte Nicht-Referenzbilder gar
///   nicht dekodiert; `sink` sieht trotzdem dieselben Bilder mit denselben Bytes wie im Modus `Full`. Mit
///   `part: Some((k, K))` sieht `sink` nur die Bilder des Teils `k`; die Teile hintereinander (nach `k` geordnet)
///   ergeben genau die Aufrufe des Laufs ohne `part`. Mehrere Teile können nebenläufig laufen, jeder mit **eigener**
///   [`ByteSource`] (z. B. je Thread eine `FileSource`) und gemeinsamem `&Track` (`Track` ist `Send + Sync`; siehe
///   `tests/parallel_parts.rs`). Der Aufrufer muss `sink` je Thread getrennt halten.
/// - **Zeit und Zähler:** Zeit in Sekunden, PDQ-Hash und Qualität stehen je Bild in [`Report::frames`]
///   (`FrameHash::seconds`, `hash`, `quality`); `every`, `frame_rate`, `packets`, `output_frames` und
///   `time_warning` in [`Report::stats`]. Mehr braucht der Aufrufer nicht.
///
/// # Beispiel
///
/// ```
/// use oxiframe_video::{FileSource, Mode, Options, demux, hash_track_with_frames};
///
/// let clip = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
///     .join("../../tests/golden/clips/h264_b3.mp4");
/// let src = FileSource::open(&clip).unwrap();
/// let track = demux::open(&src).unwrap();
/// let options = Options { seconds_per_hash: 1.0, mode: Mode::SkipNonRef, part: None };
/// let mut images = 0;
/// let mut last = None;
/// let report = hash_track_with_frames(&src, &track, &options, &mut |n, w, h, rgb| {
///     assert_eq!(rgb.len(), (w * h * 3) as usize);
///     assert!(last.is_none_or(|l| n > l), "aufsteigend");
///     last = Some(n);
///     images += 1;
/// })
/// .unwrap();
/// assert_eq!(images, report.frames.len());
/// assert!(report.frames.iter().all(|f| f.quality <= 100));
/// ```
pub fn hash_track_with_frames(
    src: &dyn ByteSource,
    track: &Track,
    options: &Options,
    sink: &mut FrameSink<'_>,
) -> Result<Report, VideoError> {
    hash_track_inner(src, track, options, None, Some(sink)).map_err(index_error)
}

/// Wie [`hash_video`], aber mit Skalierung auf `scale = (Breite, Höhe)` wie `scale=W:H:flags=lanczos,format=rgb24`
/// der CLI (`--downsample N`: `(N, N)`; Embeddings: `(224, 224)`). `None` oder die Größe des Bildes: unverändert.
/// Beschnitt und Drehung wirken vor der Skalierung auf den YUV-Ebenen; PDQ rechnet auf dem skalierten Bild.
/// Was ffmpegs Skalierer nicht bitgleich nachgebaut ist, lehnt `unsupported:scale_<grund>` ab (siehe `scale.rs`).
pub fn hash_video_scaled(
    src: &dyn ByteSource,
    options: &Options,
    scale: Option<(u32, u32)>,
) -> Result<Report, VideoError> {
    let sph = options.seconds_per_hash;
    if !sph.is_finite() || sph < 0.0 {
        return Err(VideoError::invalid("Sekunden pro Hash müssen >= 0 sein"));
    }
    let track = demux::open(src)?;
    hash_track_scaled(src, &track, options, scale)
}

/// Wie [`hash_track`] mit Skalierung (siehe [`hash_video_scaled`]).
pub fn hash_track_scaled(
    src: &dyn ByteSource,
    track: &Track,
    options: &Options,
    scale: Option<(u32, u32)>,
) -> Result<Report, VideoError> {
    hash_track_inner(src, track, options, scale, None).map_err(index_error)
}

/// Wie [`hash_track_with_frames`] mit Skalierung: `sink` bekommt je gewähltem Bild das auf `scale` skalierte
/// RGB24-Bild (Nummer, Breite, Höhe, Bytes) und liefert so die Bilder, die die CLI an PDQ und an die
/// Einbettung gibt. Vertrag (Aufrufzeitpunkt, Reihenfolge, Fehler, Modus, Teile) wie bei
/// [`hash_track_with_frames`]; `width`/`height` sind die Zielgröße `scale` (bei `None` die Bildgröße), der Beschnitt
/// und die Drehung wirken vorher.
pub fn hash_track_with_frames_scaled(
    src: &dyn ByteSource,
    track: &Track,
    options: &Options,
    scale: Option<(u32, u32)>,
    sink: &mut FrameSink<'_>,
) -> Result<Report, VideoError> {
    hash_track_inner(src, track, options, scale, Some(sink)).map_err(index_error)
}

/// Hasht mit gespeichertem Index ([`crate::index`]) statt des Durchlaufs über die Datei: keine
/// Größengrenze, nur die Bytes der eigenen Teile werden gelesen. Ein Index, der nicht zur Datei passt,
/// ist `invalid:index_mismatch` (nie ein anderer Hash).
pub fn hash_video_indexed(
    src: &dyn ByteSource,
    index: &[u8],
    options: &Options,
) -> Result<Report, VideoError> {
    hash_video_indexed_scaled(src, index, options, None)
}

/// Wie [`hash_video_indexed`] mit Skalierung (siehe [`hash_video_scaled`]).
pub fn hash_video_indexed_scaled(
    src: &dyn ByteSource,
    index: &[u8],
    options: &Options,
    scale: Option<(u32, u32)>,
) -> Result<Report, VideoError> {
    let sph = options.seconds_per_hash;
    if !sph.is_finite() || sph < 0.0 {
        return Err(VideoError::invalid("Sekunden pro Hash müssen >= 0 sein"));
    }
    let track = crate::index::open(src, index)?;
    hash_track_scaled(src, &track, options, scale)
}

/// Fehler der Quelle, die von einem nicht passenden Index kommen, werden `invalid:index_mismatch`.
fn index_error(e: VideoError) -> VideoError {
    match e {
        VideoError::Io(m) if m.contains(crate::pes::INDEX_MISMATCH) => {
            let detail = m.split_once(": ").map_or("", |(_, d)| d);
            VideoError::Invalid(format!("index_mismatch ({detail})"))
        }
        e => e,
    }
}

/// Plan der Skalierung auf `scale`; `None`, wenn nicht skaliert wird (keine Angabe oder Bild schon so groß).
fn make_scale_plan(
    format: &StreamFormat,
    scale: Option<(u32, u32)>,
    converter: &YuvToRgb,
) -> Result<Option<ScalePlan>, VideoError> {
    let Some((dw, dh)) = scale else {
        return Ok(None);
    };
    let size = |what: &str| VideoError::unsupported("scale_size", &format!("{dw}x{dh} {what}"));
    if dw == 0 || dh == 0 || dw > 16384 || dh > 16384 {
        return Err(size("(Ziel 1 bis 16384)"));
    }
    if dw < oxiframe_core::pdq::MIN_DIM || dh < oxiframe_core::pdq::MIN_DIM {
        return Err(size("(Ziel für PDQ zu klein)"));
    }
    if (dw, dh) == (format.out_width, format.out_height) {
        if format.general.is_some() && format.transform != Transform::None {
            return Err(VideoError::unsupported(
                "rotation",
                &format!(
                    "{dw}x{dh}, {} Bit: Drehung im allgemeinen swscale-Pfad",
                    format.bit_depth
                ),
            ));
        }
        return Ok(None);
    }
    let vsub = match format.subsampling {
        Subsampling::Yuv420 => 1,
        Subsampling::Yuv422 => 0,
    };
    let src = (format.out_width as usize, format.out_height as usize);
    ScalePlan::new(src, vsub, (dw as usize, dh as usize), converter)
        .map(Some)
        .map_err(|e| {
            let (reason, what) = match e {
                ScaleError::Size => ("scale_size", "Quellgröße außerhalb der Grenzen"),
                ScaleError::Path => ("scale_path", "Filter von ffmpeg nicht nachgebaut"),
                ScaleError::Colorspace => (
                    "scale_colorspace",
                    "Zweischritt-Skalierung nur mit BT.601 und begrenztem Bereich",
                ),
            };
            VideoError::unsupported(reason, &format!("{}x{} -> {dw}x{dh}: {what}", src.0, src.1))
        })
}

/// Dreht die Ebenen (`transform`) und skaliert sie: `dims = (Breite, Höhe, Chroma-Breite, Chroma-Höhe)` vor der Drehung.
#[allow(clippy::too_many_arguments)]
fn scale_planes<T: Copy + Default + Into<i32>>(
    converter: &YuvToRgb,
    plan: &ScalePlan,
    depth: u8,
    transform: Transform,
    (w, h, cw, ch): (usize, usize, usize, usize),
    y: &[T],
    u: &[T],
    v: &[T],
    rgb: &mut [u8],
) -> Result<(), &'static str> {
    if transform == Transform::None {
        return converter.convert_scaled(plan, depth, y, u, v, rgb);
    }
    let turn = |p: &[T], pw: usize, ph: usize| {
        let mut out = vec![T::default(); p.len()];
        transform.apply_plane(p, pw, ph, &mut out);
        out
    };
    let (y, u, v) = (turn(y, w, h), turn(u, cw, ch), turn(v, cw, ch));
    converter.convert_scaled(plan, depth, &y, &u, &v, rgb)
}

fn hash_track_inner(
    src: &dyn ByteSource,
    track: &Track,
    options: &Options,
    scale: Option<(u32, u32)>,
    sink: Option<&mut FrameSink<'_>>,
) -> Result<Report, VideoError> {
    hash_track_run(src, track, options, scale, sink, 1)
}

/// Ein Bild für den Empfänger: Nummer, Breite, Höhe, RGB24-Bytes.
pub type BufferedImage = (u64, u32, u32, Vec<u8>);

/// Wie [`hash_track_with_frames_scaled`], aber **mit Bild-Threads und ohne Lieferung vor dem Ende**: der Lauf dekodiert
/// H.264 oder HEVC mit `frame_threads` Bildern gleichzeitig (streng, siehe [`hash_track_scaled_threads`]) und sammelt die
/// Bilder; erst wenn der parallele Lauf **ohne Fehler und ohne Panik** zu Ende ist, kommen Bericht und Bilder zurück
/// (Nummer aufsteigend wie beim seriellen Lauf, byte-gleich). Bei jedem Fehler, jeder Panik, jeder Feldkodierung, bei
/// einem anderen Codec oder wenn die gesammelten Bilder mehr als `max_bytes` belegen, gibt die Funktion `None` zurück,
/// ohne dass ein Bild geliefert worden wäre; der Aufrufer rechnet dann seriell und streamt wie bisher
/// ([`hash_track_with_frames_scaled`]), dessen Ergebnis oder Fehler gilt. So kann nie ein Bild doppelt geliefert werden.
/// Nicht für WASM gedacht (braucht `std::thread`).
pub fn hash_track_buffered_threads(
    src: &dyn ByteSource,
    track: &Track,
    options: &Options,
    scale: Option<(u32, u32)>,
    frame_threads: usize,
    max_bytes: usize,
) -> Option<(Report, Vec<BufferedImage>)> {
    let threaded = matches!(track.codec, Codec::H264 | Codec::H264AnnexB | Codec::Hevc);
    if frame_threads < 2 || !threaded {
        return None;
    }
    /// Nutzlast der Panik, mit der der Lauf abbricht, wenn der Puffer zu groß wird (ohne Meldung der Panik).
    struct TooBig;
    let mut images: Vec<BufferedImage> = Vec::new();
    let mut bytes = 0usize;
    let tried = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hash_track_run(
            src,
            track,
            options,
            scale,
            Some(&mut |n, w, h, rgb: &[u8]| {
                bytes += rgb.len();
                if bytes > max_bytes {
                    std::panic::resume_unwind(Box::new(TooBig));
                }
                images.push((n, w, h, rgb.to_vec()));
            }),
            frame_threads,
        )
    }));
    note_serial_retry(&tried);
    match tried {
        Ok(Ok(report)) => Some((report, images)),
        _ => None,
    }
}

/// Wie [`hash_track_scaled`], dekodiert H.264 und HEVC aber mit `frame_threads` Bildern gleichzeitig (`rust_h264::threading`,
/// `rust_h265::Decoder::with_threads`, ab 2; sonst wie [`hash_track_scaled`]). Das Ergebnis ist byte-gleich zum seriellen Lauf und auch die Fehler sind es: der
/// parallele Dekoder arbeitet streng (er verdeckt nichts) und jeder Fehler, jede Feldkodierung und jede Panik der
/// parallelen Dekodierung wiederholt den ganzen Lauf mit dem seriellen Dekoder, dessen Ergebnis oder Fehler gilt. Andere
/// Codecs laufen seriell. Nicht für WASM gedacht (braucht `std::thread`).
pub fn hash_track_scaled_threads(
    src: &dyn ByteSource,
    track: &Track,
    options: &Options,
    scale: Option<(u32, u32)>,
    frame_threads: usize,
) -> Result<Report, VideoError> {
    let threaded = matches!(track.codec, Codec::H264 | Codec::H264AnnexB | Codec::Hevc);
    if frame_threads >= 2 && threaded {
        let tried = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            hash_track_run(src, track, options, scale, None, frame_threads)
        }));
        note_serial_retry(&tried);
        if let Ok(Ok(report)) = tried {
            return Ok(report);
        }
    }
    hash_track_run(src, track, options, scale, None, 1).map_err(index_error)
}

/// Mit `OXIFRAME_VERBOSE`: eine Zeile auf stderr, wenn ein Lauf mit Bild-Threads verworfen wird (Fehler oder Panik) und
/// der serielle Lauf entscheidet. Ohne die Variable still (der Rückfall ändert nie das Ergebnis, nur die Zeit).
fn note_serial_retry<T>(tried: &std::thread::Result<Result<T, VideoError>>) {
    if std::env::var_os("OXIFRAME_VERBOSE").is_none() {
        return;
    }
    match tried {
        Ok(Err(e)) => eprintln!("oxiframe: Lauf mit Bild-Threads verworfen ({e}), serieller Lauf"),
        Err(_) => eprintln!("oxiframe: Lauf mit Bild-Threads verworfen (Panik), serieller Lauf"),
        Ok(Ok(_)) => {}
    }
}

fn hash_track_run(
    src: &dyn ByteSource,
    track: &Track,
    options: &Options,
    scale: Option<(u32, u32)>,
    mut sink: Option<&mut FrameSink<'_>>,
    frame_threads: usize,
) -> Result<Report, VideoError> {
    // MPEG-PS/TS: die Pakete liegen im Elementarstrom, nicht in der Datei.
    let mapped;
    let src: &dyn ByteSource = match &track.es_map {
        Some(map) => {
            mapped = crate::pes::MappedSource::new(src, map);
            &mapped
        }
        None => src,
    };
    let sph = options.seconds_per_hash;
    if !sph.is_finite() || sph < 0.0 {
        return Err(VideoError::invalid("Sekunden pro Hash müssen >= 0 sein"));
    }
    let rate = frame_rate(track)
        .ok_or_else(|| VideoError::unsupported("no_frame_rate", "keine Bildrate"))?;
    let every = ((sph * rate) as u64).max(1);

    let mut hevc_scan: Option<std::sync::Arc<hevc::Scan>> = None;
    let (format, mut decoder): (StreamFormat, Box<dyn PacketDecoder>) = match track.codec {
        Codec::H264 | Codec::H264AnnexB => {
            // Annex-B (MPEG-TS): keine `avcC`, die Parametersätze stehen im Strom.
            let (config, mut decoder) = if track.codec == Codec::H264AnnexB {
                (
                    None,
                    H264Decoder::new_annexb().with_frame_threads(frame_threads, &[])?,
                )
            } else {
                (
                    Some(
                        parse_avcc_config(&track.avcc)
                            .map_err(|e| VideoError::Invalid(format!("avcC: {e}")))?,
                    ),
                    H264Decoder::new(&track.avcc, &track.packet_prefix)?
                        .with_frame_threads(frame_threads, &track.avcc)?,
                )
            };
            let first = track
                .samples
                .first()
                .ok_or_else(|| VideoError::invalid("keine Pakete"))?;
            let probe = decoder.probe_first(src, first)?;
            // Die SPS der `avcC` gilt; fehlt sie (`avc3`, Parametersätze im Strom), die erste im Strom.
            let sps_rbsp = match config.as_ref().and_then(|c| c.sps_nals.first()) {
                Some(nal) => nal.rbsp.to_vec(),
                None => probe.sps_rbsp.ok_or_else(|| {
                    VideoError::invalid("keine SPS (weder avcC noch erstes Paket)")
                })?,
            };
            let mut format = check_sps(&sps_rbsp, track)?;
            let sei = probe.transform;
            if track.transform != Transform::None && sei != Transform::None {
                return Err(VideoError::unsupported(
                    "rotation",
                    "Display Matrix im Container und SEI Display Orientation",
                ));
            }
            let transform = if sei != Transform::None {
                sei
            } else {
                track.transform
            };
            plan_geometry(&mut format, track.crop, transform, scale.is_some())?;
            (format, Box::new(decoder))
        }
        Codec::Mpeg2 => (
            check_mpeg2(src, track)?,
            Box::new(Mpeg2Decoder::new().with_start_checks(track.resolved)),
        ),
        Codec::Hevc => {
            let scan_result = std::sync::Arc::new(hevc::scan(src, track)?);
            // Matroska: ffmpeg nimmt als Startzeit die PTS des ersten Pakets (gemessen an einem bei einem CRA
            // geschnittenen Strom: Bilder vor dem IRAP in Anzeigereihenfolge zählen nicht); die Kette rechnet
            // mit der kleinsten PTS. Beides ist nur bei gleichem Ergebnis bitgleich.
            if track.container == "matroska"
                && track.samples.iter().map(|s| s.pts).min() != track.samples.first().map(|s| s.pts)
            {
                return Err(VideoError::unsupported(
                    "start_time",
                    "Matroska-HEVC: Bilder vor dem ersten IRAP in Anzeigereihenfolge (geschnittener Strom)",
                ));
            }
            let mut format = check_hevc(&scan_result)?;
            plan_geometry(&mut format, track.crop, track.transform, scale.is_some())?;
            hevc_scan = Some(scan_result.clone());
            let mut hevc = HevcDecoder::new(track, scan_result)?;
            if frame_threads > 1 {
                hevc = hevc.with_threads(frame_threads);
            }
            (format, Box::new(hevc))
        }
    };
    let converter = YuvToRgb::new(format.matrix, format.full_range);
    let scale_plan = make_scale_plan(&format, scale, &converter)?;
    let (hash_w, hash_h) = scale_plan
        .as_ref()
        .map_or((format.out_width, format.out_height), |p| {
            let (w, h) = p.dst();
            (w as u32, h as u32)
        });

    // MPEG-2: Bilder, die der Dekoder am Stromanfang verwirft (führende B-Bilder einer offenen GOP),
    // zählen nicht zur Ausgabe; wie bei MP4-Edit-Lists kennzeichnet `DISCARD` sie.
    let patched: Vec<demux::Sample>;
    let samples: &[demux::Sample] = match track.codec {
        Codec::Mpeg2 if track.resolved => &track.samples,
        Codec::Mpeg2 => {
            let drops = mpeg2::leading_drops(src, &track.samples)?;
            if drops.is_empty() {
                &track.samples
            } else {
                let mut all = track.samples.clone();
                for i in drops {
                    all[i].flags |= DISCARD;
                }
                patched = all;
                &patched
            }
        }
        Codec::H264 | Codec::H264AnnexB => &track.samples,
        Codec::Hevc => {
            // Bilder, die ffmpeg nicht ausgibt (RASL nach CRA/BLA am Anfang, `pic_output_flag` 0), zählen nicht.
            let mut all = track.samples.clone();
            if let Some(scan) = &hevc_scan {
                for (s, p) in all.iter_mut().zip(&scan.pics) {
                    if !p.output {
                        s.flags |= DISCARD;
                    }
                }
            }
            patched = all;
            &patched
        }
    };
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
    // `warmup..start` sind Vorlaufpakete (Bilder verworfen), `start..end` der Bereich des Teils.
    let (warmup, start, end) = match options.part {
        None => (0, 0, samples.len()),
        Some((k, parts)) => decoder.part_range(src, samples, k, parts)?,
    };
    // Ein leerer Teil (`start >= end`) gibt kein Bild aus; sein Vorlauf wäre reine Verschwendung (bei HEVC ein
    // ganzes GOP ab dem vorigen IRAP). Die Pakete des Vorlaufs gehören zu den Bereichen anderer Teile und werden
    // dort dekodiert, Fehler treten also weiterhin auf.
    let run_from = if options.part.is_some() && start >= end {
        start
    } else {
        warmup
    };
    let rank_based = options.mode == Mode::SkipNonRef || options.part.is_some();
    if rank_based {
        decoder.check_rank_based(src, samples, (warmup, start, end))?;
        if options.part.is_some() {
            crate::decoder::check_part_bounds(samples, start, end)?;
        }
    }

    let mut stats = Stats {
        container: track.container,
        width: hash_w,
        height: hash_h,
        packets: samples.len(),
        every,
        frame_rate: rate,
        ..Default::default()
    };

    let mut hashed: Vec<(u64, i64, oxiframe_core::hash::PdqHash, u8)> = Vec::new();
    let mut rgb = vec![0u8; format.width as usize * format.height as usize * 3];
    // Zwischenpuffer für Beschnitt und Drehung (nur angelegt, wenn nötig).
    let (rect_w, rect_h) = (format.rect.2 as usize, format.rect.3 as usize);
    let has_crop = format.rect != (0, 0, format.width, format.height);
    let mut cropped = vec![0u8; if has_crop { rect_w * rect_h * 3 } else { 0 }];
    // Ergebnis des allgemeinen Pfads (Größe des Beschnitts).
    let mut general_rgb = vec![
        0u8;
        if format.general.is_some() {
            rect_w * rect_h * 3
        } else {
            0
        }
    ];
    let mut turned = vec![
        0u8;
        if format.transform != Transform::None {
            rect_w * rect_h * 3
        } else {
            0
        }
    ];
    // Skaliertes Ergebnis (nur mit Skalierung).
    let mut scaled_rgb = vec![0u8; hash_w as usize * hash_h as usize * 3];
    let mut out_count: u64 = 0;
    let mut last_pts: Option<i64> = None;
    let mut emit = |frame: Decoded, idx: u32, stats: &mut Stats| -> Result<(), VideoError> {
        if (idx as usize) < start {
            // Vorlauf (nur MPEG-2): gehört zum vorigen Teil.
            return Ok(());
        }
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
            || frame.subsampling != Some(format.subsampling)
            || frame.bit_depth != format.bit_depth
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
        let (fw, fh) = (frame.width as usize, frame.height as usize);
        let (rx, ry, rw, rh) = format.rect;
        let mut image: &[u8];
        if let Some(plan) = &scale_plan {
            // Skalierung: Beschnitt und Drehung auf den YUV-Ebenen, dann ein Schritt YUV -> RGB24 wie ffmpegs `scale`.
            let (rx, ry, rw, rh) = (rx as usize, ry as usize, rw as usize, rh as usize);
            let vsub = match format.subsampling {
                Subsampling::Yuv420 => 1,
                Subsampling::Yuv422 => 0,
            };
            let dims = (rw, rh, rw.div_ceil(2), rh.div_ceil(1 << vsub));
            let origin = (rx, ry, rx / 2, ry >> vsub);
            let result = if frame.bit_depth == 8 {
                let y = region(&frame.y, fw, origin.0, origin.1, dims.0, dims.1);
                let u = region(&frame.u, fw / 2, origin.2, origin.3, dims.2, dims.3);
                let v = region(&frame.v, fw / 2, origin.2, origin.3, dims.2, dims.3);
                scale_planes(
                    &converter,
                    plan,
                    8,
                    format.transform,
                    dims,
                    &y,
                    &u,
                    &v,
                    &mut scaled_rgb,
                )
            } else {
                let y = region(&frame.y_wide, fw, origin.0, origin.1, dims.0, dims.1);
                let u = region(&frame.u_wide, fw / 2, origin.2, origin.3, dims.2, dims.3);
                let v = region(&frame.v_wide, fw / 2, origin.2, origin.3, dims.2, dims.3);
                scale_planes(
                    &converter,
                    plan,
                    10,
                    format.transform,
                    dims,
                    &y,
                    &u,
                    &v,
                    &mut scaled_rgb,
                )
            };
            result.map_err(|e| VideoError::Decode(e.into()))?;
            image = &scaled_rgb;
        } else if let Some(plan) = &format.general {
            // Allgemeiner swscale-Pfad: erst die YUV-Ebenen beschneiden (Container-Beschnitt rechts/unten der
            // SPS-Größe und `crop`-Filter), dann der Skalierer; Drehung gibt es hier nicht (`plan_geometry`).
            let (rx, ry, rw, rh) = (rx as usize, ry as usize, rw as usize, rh as usize);
            let vsub = match format.subsampling {
                Subsampling::Yuv420 => 1,
                Subsampling::Yuv422 => 0,
            };
            let (cx, cy, cw, ch) = (rx / 2, ry >> vsub, rw.div_ceil(2), rh.div_ceil(1 << vsub));
            let result = if frame.bit_depth == 8 {
                let y = region(&frame.y, fw, rx, ry, rw, rh);
                let u = region(&frame.u, fw / 2, cx, cy, cw, ch);
                let v = region(&frame.v, fw / 2, cx, cy, cw, ch);
                converter.convert_general(plan, 8, &y, &u, &v, &mut general_rgb)
            } else {
                let y = region(&frame.y_wide, fw, rx, ry, rw, rh);
                let u = region(&frame.u_wide, fw / 2, cx, cy, cw, ch);
                let v = region(&frame.v_wide, fw / 2, cx, cy, cw, ch);
                converter.convert_general(plan, 10, &y, &u, &v, &mut general_rgb)
            };
            result.map_err(|e| VideoError::Decode(e.into()))?;
            image = &general_rgb;
        } else {
            // Tabellenpfad. 4:2:2 mit 10 Bit: erst auf die 8-Bit-Skala runden (`decoder.rs`).
            let sizes = ((w, h), (fw, fh));
            let result = if frame.bit_depth == 8 {
                convert_table(
                    &converter, &format, sizes, &frame.y, &frame.u, &frame.v, &mut rgb,
                )
            } else {
                let y = round_luma_10bit(&frame.y_wide);
                let u = round_chroma_10bit(&frame.u_wide);
                let v = round_chroma_10bit(&frame.v_wide);
                convert_table(&converter, &format, sizes, &y, &u, &v, &mut rgb)
            };
            result.map_err(|e| VideoError::Decode(e.into()))?;
            image = &rgb;
            // Container-Beschnitt (`crop`-Filter) und Drehung wirken nach der Wandlung auf die RGB-Pixel
            // (siehe `geometry.rs`).
            if (rx, ry, rw, rh) != (0, 0, format.width, format.height) {
                let (rx, ry, rw) = (rx as usize, ry as usize, rw as usize);
                let stride = w * 3;
                for (row, dst) in cropped.chunks_exact_mut(rw * 3).enumerate() {
                    let start = (ry + row) * stride + rx * 3;
                    dst.copy_from_slice(&rgb[start..start + rw * 3]);
                }
                image = &cropped;
            }
            if format.transform != Transform::None {
                format
                    .transform
                    .apply(image, rw as usize, rh as usize, &mut turned);
                image = &turned;
            }
        }
        if let Some(sink) = sink.as_mut() {
            sink(n, hash_w, hash_h, image);
        }
        let (hash, quality) = oxiframe_core::pdq::hash_rgb24(hash_w, hash_h, image)
            .ok_or_else(|| VideoError::Decode("PDQ: Größe".into()))?;
        hashed.push((n, sample.pts, hash, quality));
        Ok(())
    };

    let selected = |i: usize| rank[i] != u32::MAX && (rank[i] as u64).is_multiple_of(every);
    let mut produced: Output = Vec::new();
    for (i, sample) in samples.iter().enumerate().take(end).skip(run_from) {
        // Überspringen darf der Dekoder nur, was nicht gewählt ist (und Vorlaufbilder), und nur
        // Nicht-Referenzbilder (das entscheidet er selbst).
        let may_skip = i < start || (options.mode == Mode::SkipNonRef && !selected(i));
        if decoder.decode(src, i as u32, sample, may_skip, &mut produced)? && i >= start {
            stats.decoded_packets += 1;
        }
        for (frame, idx) in produced.drain(..) {
            emit(frame, idx, &mut stats)?;
        }
    }
    decoder.flush(&mut produced)?;
    for (frame, idx) in produced.drain(..) {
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
        let all = frame_times(
            &planned_pts,
            track.time_base,
            track.time_shift,
            step,
            every,
            rate,
            &mut stats,
        );
        hashed.iter().map(|h| all[(h.0 / every) as usize]).collect()
    } else {
        let pts: Vec<i64> = hashed.iter().map(|h| h.1).collect();
        frame_times(
            &pts,
            track.time_base,
            track.time_shift,
            step,
            every,
            rate,
            &mut stats,
        )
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

/// Paketnummern nach Rang (Anzeigereihenfolge der behaltenen Pakete).
fn rank_order(rank: &[u32]) -> Vec<u32> {
    let mut by_rank: Vec<u32> = (0..rank.len() as u32)
        .filter(|&i| rank[i as usize] != u32::MAX)
        .collect();
    by_rank.sort_by_key(|&i| rank[i as usize]);
    by_rank
}

/// Paketbereich von Teil `k` aus `parts`: Gruppen aufeinanderfolgender IDR-Pakete (Paket 0 zählt
/// Zeiten wie `ingest::for_each_frame`: `pts · Zeitbasis`, dann `normalize_times`; bei mehr als
/// 10 % Reparaturen `Frame/Bildrate` (mit Warnung).
fn frame_times(
    pts: &[i64],
    time_base: crate::demux::Rational,
    shift: i64,
    step: f64,
    every: u64,
    rate: f64,
    stats: &mut Stats,
) -> Vec<f64> {
    let (num, den) = (time_base.0 as f64, time_base.1 as f64);
    let raw: Vec<f64> = pts
        .iter()
        .map(|&p| (p + shift) as f64 * num / den)
        .collect();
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
    use super::normalize_times;

    #[test]
    fn normal_times_start_at_zero() {
        let (t, repairs) = normalize_times(&[0.0, 1.0, 2.0, 3.0], 1.0);
        assert_eq!((t, repairs), (vec![0.0, 1.0, 2.0, 3.0], 0));
        // Startoffset (und unregelmäßige Abstände) bleiben erhalten, nur Frame 0 wird 0.
        let (t, repairs) = normalize_times(&[100.5, 101.5, 103.0], 1.0);
        assert_eq!((t, repairs), (vec![0.0, 1.0, 2.5], 0));
        assert_eq!(normalize_times(&[], 1.0), (Vec::new(), 0));
        assert_eq!(normalize_times(&[7.0], 1.0), (vec![0.0], 0));
    }

    #[test]
    fn stall_backjump_and_jump_are_repaired() {
        // Stillstand: gleiche Zeit zweimal.
        let (t, r) = normalize_times(&[0.0, 1.0, 1.0, 2.0], 1.0);
        assert_eq!((t, r), (vec![0.0, 1.0, 2.0, 3.0], 1));
        // Rücksprung um 100 s: danach geht es mit den echten Abständen weiter.
        let (t, r) = normalize_times(&[0.0, 1.0, 2.0, -98.0, -96.5], 1.0);
        assert_eq!((t, r), (vec![0.0, 1.0, 2.0, 3.0, 4.5], 1));
        // Sprung vorwärts um 3600 s.
        let (t, r) = normalize_times(&[0.0, 1.0, 3601.0, 3602.0], 1.0);
        assert_eq!((t, r), (vec![0.0, 1.0, 2.0, 3.0], 1));
        // Wiederholung der Zeit nach einem Rücksprung auf vorher Gesehenes.
        let (t, r) = normalize_times(&[0.0, 1.0, 2.0, 1.0, 2.0], 1.0);
        assert_eq!(r, 1);
        assert!(t.windows(2).all(|w| w[1] > w[0]));
    }

    #[test]
    fn jump_limit_scales_with_step() {
        // Schritt 10 s: Grenze 200 s, 150 s sind erlaubt, 250 s nicht.
        assert_eq!(normalize_times(&[0.0, 150.0], 10.0), (vec![0.0, 150.0], 0));
        assert_eq!(normalize_times(&[0.0, 250.0], 10.0), (vec![0.0, 10.0], 1));
    }
}
