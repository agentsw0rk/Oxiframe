//! HEVC/H.265 (Main und Main 10, 4:2:0) in der Videokette: `hvcC`, eigener SPS/PPS-Leser, dekoderunabhängiger
//! NAL-Scan über alle Pakete und der [`PacketDecoder`] auf `rust_h265`.
//!
//! Aufbau (Etappe 5 Stufe B, `docs/plan-weitere-formate.md`):
//!
//! 1. [`parse_hvcc`] liest `lengthSizeMinusOne` und die Parametersätze des `hvcC`.
//! 2. [`scan`] geht einmal über **alle** Pakete (nur die NAL-Köpfe und die ersten Bytes jedes Slices, dazu
//!    Parametersätze und SEI): es lehnt ab, was nicht bitgleich zu ffmpeg nachgebaut ist (siehe [`scan`]),
//!    und bestimmt je Paket, ob ffmpeg sein Bild ausgibt (`pic_output_flag`, von ffmpeg verworfene RASL-Bilder),
//!    dazu die Bildordnungszahl (POC) zum Zuordnen der Dekoderausgabe zum Paket.
//! 3. [`HevcDecoder`] speist `rust_h265` (Anzeigereihenfolge, ein Thread) und prüft, dass genau die erwarteten
//!    Bilder herauskommen (sonst `unsupported:hevc_frame_count`): die Bildzahl bestimmt das `n` der Auswahl.
//!
//! Der Dekoder läuft standardmäßig mit einem Thread (WASM hat keine). Nur [`HevcDecoder::with_threads`] schaltet
//! `rust_h265::Decoder::with_threads` ein (nativ, Hash-Pfad, siehe `pipeline::hash_track_scaled_threads`): dann ist der
//! Dekoder **streng**, jeder Fehler (auch ein später gemeldeter aus `next_error`) ist ein Fehler des Laufs, und die
//! Pipeline wiederholt den ganzen Lauf mit dem seriellen Dekoder.

use std::collections::VecDeque;
use std::sync::Arc;

use rust_h265::{DecodeLimits, Decoder, NalUnit, PixelData, parse_nal};

use crate::VideoError;
use crate::decoder::{
    Decoded, Output, PacketDecoder, PicPoc, check_part, check_pts_against_poc, read_virtual,
};
use crate::demux::{Sample, Track};
use crate::source::ByteSource;
use crate::yuv::Subsampling;

/// Größter Parametersatz (VPS/SPS/PPS) und größte Nachricht, die gelesen wird.
const MAX_PARAM_NAL: usize = 64 << 10;
const MAX_SEI_NAL: usize = 1 << 20;
/// Bytes eines Slice-Kopfs, die der Scan liest (bis `slice_pic_order_cnt_lsb`).
const SLICE_PROBE: usize = 160;
/// Größtes Bild (Pixel): 4096x2304; darüber lehnt die Kette ab (Speicher im WASM-Modul).
pub const MAX_PIXELS: u64 = 4096 * 2304;
/// Höchstzahl Einträge je `hvcC` (Schutz vor großen Tabellen).
const MAX_HVCC_NALS: usize = 256;

fn unsupported(reason: &str, detail: &str) -> VideoError {
    VideoError::unsupported(reason, detail)
}

// ---------------------------------------------------------------------------------------------
// Bitleser und RBSP
// ---------------------------------------------------------------------------------------------

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos >> 3)?;
        let b = (byte >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Some(u32::from(b))
    }
    fn flag(&mut self) -> Option<bool> {
        self.bit().map(|b| b != 0)
    }
    fn u(&mut self, n: u32) -> Option<u32> {
        if n > 32 {
            return None;
        }
        let mut v = 0u64;
        for _ in 0..n {
            v = v << 1 | u64::from(self.bit()?);
        }
        Some(v as u32)
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        let end = self.pos.checked_add(n)?;
        if end > self.data.len() * 8 {
            return None;
        }
        self.pos = end;
        Some(())
    }
    /// Exp-Golomb ohne Vorzeichen; Werte bis `2^32 - 2`.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = self.u(zeros)?;
        Some(((1u64 << zeros) - 1 + u64::from(rest)) as u32)
    }
    fn se(&mut self) -> Option<i32> {
        let k = self.ue()?;
        let v = i64::from(k.div_ceil(2));
        Some(if k & 1 == 1 { v as i32 } else { -v as i32 })
    }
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

// ---------------------------------------------------------------------------------------------
// hvcC
// ---------------------------------------------------------------------------------------------

/// Gelesener `hvcC` (HEVCDecoderConfigurationRecord).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hvcc {
    /// Bytes des Längenpräfixes jedes NAL in den Paketen (1 bis 4).
    pub length_size: usize,
    /// Die NALs der Arrays (mit 2-Byte-Kopf), nur VPS, SPS, PPS und SEI.
    pub nals: Vec<Vec<u8>>,
}

/// Liest einen `hvcC`. Andere Array-Typen als VPS/SPS/PPS/SEI und `configurationVersion != 1` werden abgelehnt.
pub fn parse_hvcc(d: &[u8]) -> Result<Hvcc, VideoError> {
    let bad = |m: &str| VideoError::Invalid(format!("hvcC: {m}"));
    if d.len() < 23 {
        return Err(bad("zu kurz"));
    }
    if d[0] != 1 {
        return Err(unsupported(
            "hvcc",
            &format!("configurationVersion {}", d[0]),
        ));
    }
    let length_size = usize::from(d[21] & 3) + 1;
    let arrays = d[22];
    let mut pos = 23usize;
    let mut nals = Vec::new();
    for _ in 0..arrays {
        let head = d
            .get(pos..pos + 3)
            .ok_or_else(|| bad("Array abgeschnitten"))?;
        let ty = head[0] & 0x3f;
        let count = usize::from(u16::from_be_bytes([head[1], head[2]]));
        pos += 3;
        if !matches!(ty, 32..=34 | 39 | 40) {
            return Err(unsupported(
                "hevc_nal_type",
                &format!("hvcC-Array Typ {ty}"),
            ));
        }
        for _ in 0..count {
            let l = d
                .get(pos..pos + 2)
                .ok_or_else(|| bad("NAL abgeschnitten"))?;
            let len = usize::from(u16::from_be_bytes([l[0], l[1]]));
            pos += 2;
            let nal = d
                .get(pos..pos + len)
                .ok_or_else(|| bad("NAL abgeschnitten"))?;
            pos += len;
            if len < 2 {
                return Err(bad("NAL ohne Kopf"));
            }
            // Der Typ im NAL-Kopf muss zum Array passen.
            if (nal[0] >> 1) & 0x3f != ty {
                return Err(bad("NAL-Typ passt nicht zum Array"));
            }
            nals.push(nal.to_vec());
            if nals.len() > MAX_HVCC_NALS {
                return Err(bad("zu viele NALs"));
            }
        }
    }
    Ok(Hvcc { length_size, nals })
}

// ---------------------------------------------------------------------------------------------
// SPS und PPS (nur die Felder, die für Ablehnung, Farbe, Größe und den Slice-Kopf gebraucht werden)
// ---------------------------------------------------------------------------------------------

/// Gelesene Felder einer SPS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sps {
    pub id: u32,
    pub profile_idc: u8,
    pub compat_flags: u32,
    pub chroma_format_idc: u32,
    pub separate_colour_plane: bool,
    /// Größe der codierten Bilder.
    pub pic_width: u32,
    pub pic_height: u32,
    /// `conformance_window` links, rechts, oben, unten in Luma-Proben (Chroma-Einheit mal 2 bei 4:2:0).
    pub conf_win: [u32; 4],
    pub bit_depth_luma: u32,
    pub bit_depth_chroma: u32,
    pub log2_max_poc_lsb: u32,
    pub log2_ctb: u32,
    pub log2_min_cb: u32,
    /// VUI: `video_signal_type_present_flag` und `video_full_range_flag`.
    pub signal_type_present: bool,
    pub full_range: bool,
    /// `matrix_coefficients` aus der VUI, 2 (unbestimmt) ohne `colour_description_present_flag`.
    pub matrix: u8,
    /// Kurzfristige Referenzmengen der SPS.
    pub st_rps: Vec<StRps>,
    pub long_term_present: bool,
    /// `lt_ref_pic_poc_lsb_sps`.
    pub lt_lsb: Vec<u32>,
    pub lt_used: Vec<bool>,
    /// Alle Felder gelesen (nur dann sind VUI und die Felder dahinter gültig); sonst nur der Kopf bis zu den Bittiefen.
    pub complete: bool,
}

impl Sps {
    /// Größe der Ausgabe nach dem Beschnitt durch das `conformance_window` (`default_display_window` bleibt unberührt).
    pub fn cropped_size(&self) -> Option<(u32, u32)> {
        let w = self
            .pic_width
            .checked_sub(self.conf_win[0].checked_add(self.conf_win[1])?)?;
        let h = self
            .pic_height
            .checked_sub(self.conf_win[2].checked_add(self.conf_win[3])?)?;
        (w > 0 && h > 0).then_some((w, h))
    }
}

/// `profile_tier_level(1, max_sub_layers_minus1)`: (profile_idc, compat flags).
fn parse_ptl(r: &mut Bits, max_sub_layers_minus1: u32) -> Option<(u8, u32)> {
    r.skip(3)?; // profile_space, tier
    let profile_idc = r.u(5)? as u8;
    let compat = r.u(32)?;
    r.skip(48)?; // Quellflags und 44 Bit Einschränkungen/reserviert
    r.skip(8)?; // general_level_idc
    let mut profile_present = [false; 8];
    let mut level_present = [false; 8];
    for i in 0..max_sub_layers_minus1 as usize {
        profile_present[i] = r.flag()?;
        level_present[i] = r.flag()?;
    }
    if max_sub_layers_minus1 > 0 {
        r.skip(2 * (8 - max_sub_layers_minus1 as usize))?;
    }
    for i in 0..max_sub_layers_minus1 as usize {
        if profile_present[i] {
            r.skip(88)?;
        }
        if level_present[i] {
            r.skip(8)?;
        }
    }
    Some((profile_idc, compat))
}

/// `scaling_list_data()`: nur überlesen.
fn skip_scaling_list(r: &mut Bits) -> Option<()> {
    for size_id in 0..4 {
        let step = if size_id == 3 { 3 } else { 1 };
        let mut matrix_id = 0;
        while matrix_id < 6 {
            if !r.flag()? {
                r.ue()?; // scaling_list_pred_matrix_id_delta
            } else {
                let coefs = 64.min(1 << (4 + (size_id << 1)));
                if size_id > 1 {
                    r.se()?;
                }
                for _ in 0..coefs {
                    r.se()?;
                }
            }
            matrix_id += step;
        }
    }
    Some(())
}

/// Eine kurzfristige Referenzmenge: Abstände zur aktuellen POC, alle Einträge (benutzt oder nicht), vor (`s0`, negativ)
/// und nach (`s1`, positiv) dem Bild.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StRps {
    pub s0: Vec<i32>,
    pub s1: Vec<i32>,
    /// `used_by_curr_pic` zu `s0` und `s1`.
    pub u0: Vec<bool>,
    pub u1: Vec<bool>,
}

impl StRps {
    fn num_delta_pocs(&self) -> usize {
        self.s0.len() + self.s1.len()
    }
}

/// `st_ref_pic_set(idx)` (7.3.7, Ableitung 7-61/7-62). `idx == sets.len()` ist der Kopf eines Slices (mit `delta_idx_minus1`).
fn parse_st_rps(r: &mut Bits, idx: usize, sets: &[StRps], in_slice: bool) -> Option<StRps> {
    let inter = idx != 0 && r.flag()?;
    if inter {
        let delta_idx = if in_slice { r.ue()? as usize + 1 } else { 1 };
        let sign = r.bit()?;
        let abs = i64::from(r.ue()?) + 1;
        let delta_rps = (if sign == 1 { -abs } else { abs }) as i32;
        let reference = sets.get(idx.checked_sub(delta_idx)?)?;
        let n = reference.num_delta_pocs();
        let mut used = Vec::with_capacity(n + 1);
        let mut use_delta = Vec::with_capacity(n + 1);
        for _ in 0..=n {
            let u = r.flag()?;
            used.push(u);
            use_delta.push(u || r.flag()?);
        }
        let neg = reference.s0.len();
        let mut out = StRps::default();
        for j in (0..reference.s1.len()).rev() {
            let d = reference.s1[j].checked_add(delta_rps)?;
            if d < 0 && use_delta[neg + j] {
                out.s0.push(d);
                out.u0.push(used[neg + j]);
            }
        }
        if delta_rps < 0 && use_delta[n] {
            out.s0.push(delta_rps);
            out.u0.push(used[n]);
        }
        for j in 0..neg {
            let d = reference.s0[j].checked_add(delta_rps)?;
            if d < 0 && use_delta[j] {
                out.s0.push(d);
                out.u0.push(used[j]);
            }
        }
        for j in (0..neg).rev() {
            let d = reference.s0[j].checked_add(delta_rps)?;
            if d > 0 && use_delta[j] {
                out.s1.push(d);
                out.u1.push(used[j]);
            }
        }
        if delta_rps > 0 && use_delta[n] {
            out.s1.push(delta_rps);
            out.u1.push(used[n]);
        }
        for j in 0..reference.s1.len() {
            let d = reference.s1[j].checked_add(delta_rps)?;
            if d > 0 && use_delta[neg + j] {
                out.s1.push(d);
                out.u1.push(used[neg + j]);
            }
        }
        if out.num_delta_pocs() > 16 {
            return None;
        }
        Some(out)
    } else {
        let neg = r.ue()?;
        let pos = r.ue()?;
        if neg > 16 || pos > 16 {
            return None;
        }
        let mut out = StRps::default();
        let mut poc = 0i32;
        for _ in 0..neg {
            poc = poc.checked_sub(r.ue()?.checked_add(1)? as i32)?;
            out.u0.push(r.flag()?);
            out.s0.push(poc);
        }
        poc = 0;
        for _ in 0..pos {
            poc = poc.checked_add(r.ue()?.checked_add(1)? as i32)?;
            out.u1.push(r.flag()?);
            out.s1.push(poc);
        }
        Some(out)
    }
}

/// Liest eine SPS (NAL mit 2-Byte-Kopf). `Err`: Beschreibung des Fehlers.
pub fn parse_sps(nal: &[u8]) -> Result<Sps, &'static str> {
    let rbsp = unescape(nal.get(2..).ok_or("SPS zu kurz")?);
    parse_sps_rbsp(&rbsp).ok_or("SPS nicht lesbar")
}

fn parse_sps_rbsp(rbsp: &[u8]) -> Option<Sps> {
    let mut r = Bits::new(rbsp);
    r.skip(4)?; // vps id
    let max_sub_layers_minus1 = r.u(3)?;
    if max_sub_layers_minus1 > 6 {
        return None;
    }
    r.skip(1)?;
    let (profile_idc, compat_flags) = parse_ptl(&mut r, max_sub_layers_minus1)?;
    let id = r.ue()?;
    if id > 15 {
        return None;
    }
    let chroma_format_idc = r.ue()?;
    if chroma_format_idc > 3 {
        return None;
    }
    let separate_colour_plane = chroma_format_idc == 3 && r.flag()?;
    let pic_width = r.ue()?;
    let pic_height = r.ue()?;
    if pic_width == 0 || pic_height == 0 || pic_width > 1 << 16 || pic_height > 1 << 16 {
        return None;
    }
    let mut conf_win = [0u32; 4];
    if r.flag()? {
        // Einheit: SubWidthC/SubHeightC (4:2:0: 2, 2; 4:2:2: 2, 1; sonst 1, 1).
        let (sw, sh) = match chroma_format_idc {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let (l, rr, t, b) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
        conf_win = [
            l.checked_mul(sw)?,
            rr.checked_mul(sw)?,
            t.checked_mul(sh)?,
            b.checked_mul(sh)?,
        ];
    }
    let bit_depth_luma = r.ue()?.checked_add(8)?;
    let bit_depth_chroma = r.ue()?.checked_add(8)?;
    let log2_max_poc_lsb = r.ue()?.checked_add(4)?;
    if log2_max_poc_lsb > 16 || bit_depth_luma > 16 || bit_depth_chroma > 16 {
        return None;
    }
    let mut sps = Sps {
        id,
        profile_idc,
        compat_flags,
        chroma_format_idc,
        separate_colour_plane,
        pic_width,
        pic_height,
        conf_win,
        bit_depth_luma,
        bit_depth_chroma,
        log2_max_poc_lsb,
        log2_ctb: 0,
        log2_min_cb: 0,
        signal_type_present: false,
        full_range: false,
        matrix: 2,
        st_rps: Vec::new(),
        long_term_present: false,
        lt_lsb: Vec::new(),
        lt_used: Vec::new(),
        complete: false,
    };
    // Weiter nur für die Formate, die die Kette annehmen kann (sonst genügt der Kopf zur Ablehnung).
    if chroma_format_idc != 1
        || bit_depth_luma != bit_depth_chroma
        || !matches!(bit_depth_luma, 8 | 10)
    {
        return Some(sps);
    }
    let ordering_present = r.flag()?;
    let first = if ordering_present {
        0
    } else {
        max_sub_layers_minus1
    };
    for _ in first..=max_sub_layers_minus1 {
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    let log2_min_cb = r.ue()?.checked_add(3)?;
    let log2_diff_cb = r.ue()?;
    if log2_min_cb > 6 || log2_diff_cb > 3 {
        return None;
    }
    sps.log2_min_cb = log2_min_cb;
    sps.log2_ctb = log2_min_cb + log2_diff_cb;
    if sps.log2_ctb > 6 {
        return None;
    }
    r.ue()?; // log2_min_luma_transform_block_size_minus2
    r.ue()?; // log2_diff_max_min_luma_transform_block_size
    r.ue()?; // max_transform_hierarchy_depth_inter
    r.ue()?; // max_transform_hierarchy_depth_intra
    if r.flag()? && r.flag()? {
        skip_scaling_list(&mut r)?;
    }
    r.skip(2)?; // amp, sao
    if r.flag()? {
        r.skip(8)?; // pcm bit depths
        r.ue()?;
        r.ue()?;
        r.skip(1)?;
    }
    let num_sets = r.ue()?;
    if num_sets > 64 {
        return None;
    }
    for i in 0..num_sets as usize {
        let set = parse_st_rps(&mut r, i, &sps.st_rps, false)?;
        sps.st_rps.push(set);
    }
    sps.long_term_present = r.flag()?;
    if sps.long_term_present {
        let n = r.ue()?;
        if n > 32 {
            return None;
        }
        for _ in 0..n {
            sps.lt_lsb.push(r.u(log2_max_poc_lsb)?);
            sps.lt_used.push(r.flag()?);
        }
    }
    r.skip(2)?; // sps_temporal_mvp, strong_intra_smoothing
    if r.flag()? {
        // vui_parameters(), bis zur Farbbeschreibung
        if r.flag()? && r.u(8)? == 255 {
            r.skip(32)?;
        }
        if r.flag()? {
            r.skip(1)?;
        }
        if r.flag()? {
            sps.signal_type_present = true;
            r.skip(3)?; // video_format
            sps.full_range = r.flag()?;
            if r.flag()? {
                r.skip(16)?;
                sps.matrix = r.u(8)? as u8;
            }
        }
    }
    sps.complete = true;
    Some(sps)
}

/// Felder einer PPS, die der Scan braucht.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pps {
    pub id: u32,
    pub sps_id: u32,
    pub dependent_slice_segments_enabled: bool,
    pub output_flag_present: bool,
    pub num_extra_slice_header_bits: u32,
    pub slice_header_extension_present: bool,
}

/// Liest eine PPS (NAL mit 2-Byte-Kopf).
pub fn parse_pps(nal: &[u8]) -> Result<Pps, &'static str> {
    let rbsp = unescape(nal.get(2..).ok_or("PPS zu kurz")?);
    parse_pps_rbsp(&rbsp).ok_or("PPS nicht lesbar")
}

fn parse_pps_rbsp(rbsp: &[u8]) -> Option<Pps> {
    let mut r = Bits::new(rbsp);
    let id = r.ue()?;
    let sps_id = r.ue()?;
    if id > 63 || sps_id > 15 {
        return None;
    }
    let dependent_slice_segments_enabled = r.flag()?;
    let output_flag_present = r.flag()?;
    let num_extra_slice_header_bits = r.u(3)?;
    r.skip(2)?; // sign_data_hiding, cabac_init_present
    r.ue()?;
    r.ue()?;
    r.se()?; // init_qp_minus26
    r.skip(2)?; // constrained_intra_pred, transform_skip_enabled
    if r.flag()? {
        r.ue()?; // diff_cu_qp_delta_depth
    }
    r.se()?;
    r.se()?;
    r.skip(4)?; // slice_chroma_qp_offsets_present, weighted_pred, weighted_bipred, transquant_bypass
    let tiles = r.flag()?;
    r.skip(1)?; // entropy_coding_sync
    if tiles {
        let cols = r.ue()?;
        let rows = r.ue()?;
        if cols > 1024 || rows > 1024 {
            return None;
        }
        if !r.flag()? {
            for _ in 0..cols + rows {
                r.ue()?;
            }
        }
        r.skip(1)?; // loop_filter_across_tiles
    }
    r.skip(1)?; // pps_loop_filter_across_slices
    if r.flag()? {
        r.skip(1)?; // override_enabled
        if !r.flag()? {
            r.se()?;
            r.se()?;
        }
    }
    if r.flag()? {
        skip_scaling_list(&mut r)?;
    }
    r.skip(1)?; // lists_modification_present_flag
    r.ue()?; // log2_parallel_merge_level_minus2
    let slice_header_extension_present = r.flag()?;
    Some(Pps {
        id,
        sps_id,
        dependent_slice_segments_enabled,
        output_flag_present,
        num_extra_slice_header_bits,
        slice_header_extension_present,
    })
}

// ---------------------------------------------------------------------------------------------
// Zulassung
// ---------------------------------------------------------------------------------------------

/// Feste Eigenschaften des Stroms; ändern sie sich, ist der Strom abgelehnt (`format_change`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Format {
    /// Größe nach dem `conformance_window`.
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub full_range: bool,
    pub signal_type_present: bool,
    /// `matrix_coefficients` der VUI (2 = nicht angegeben).
    pub matrix: u8,
}

/// Prüft eine SPS auf die Zulassung (strenge Regeln, siehe Moduldoc) und liefert das Format.
pub fn check_sps(sps: &Sps) -> Result<Format, VideoError> {
    if sps.chroma_format_idc != 1 {
        return Err(unsupported(
            "pix_fmt",
            match sps.chroma_format_idc {
                0 => "gray",
                2 => "yuv422p",
                _ => "yuv444p",
            },
        ));
    }
    let (l, c) = (sps.bit_depth_luma, sps.bit_depth_chroma);
    if l != c || !matches!(l, 8 | 10) {
        return Err(unsupported(
            "bit_depth",
            &format!("{l} Bit (Chroma {c} Bit)"),
        ));
    }
    // Main (1), Main 10 (2), Main Still Picture (3); 0 trägt die Konformanzströme aus der Entwurfszeit.
    if sps.profile_idc > 3 {
        return Err(unsupported(
            "hevc_profile",
            &format!("general_profile_idc {}", sps.profile_idc),
        ));
    }
    if !sps.complete {
        return Err(VideoError::invalid("SPS nicht lesbar"));
    }
    if sps.log2_ctb == 4 {
        return Err(unsupported(
            "hevc_ctb16",
            "CTB 16: der Dekoder rechnet mit SAO und Deblocking nicht bitgleich",
        ));
    }
    let (width, height) = sps
        .cropped_size()
        .ok_or_else(|| VideoError::invalid("SPS: conformance_window größer als das Bild"))?;
    if u64::from(sps.pic_width) * u64::from(sps.pic_height) > MAX_PIXELS {
        return Err(unsupported(
            "size",
            &format!(
                "{}x{} (HEVC bis {MAX_PIXELS} Pixel)",
                sps.pic_width, sps.pic_height
            ),
        ));
    }
    Ok(Format {
        width,
        height,
        bit_depth: l as u8,
        full_range: sps.full_range,
        signal_type_present: sps.signal_type_present,
        matrix: sps.matrix,
    })
}

// ---------------------------------------------------------------------------------------------
// Scan
// ---------------------------------------------------------------------------------------------

/// Was der Scan zu jedem Paket weiß (jedes Paket enthält genau ein Bild).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PicInfo {
    /// `nal_unit_type` des ersten Slices.
    pub nal_type: u8,
    pub temporal_id: u8,
    /// ffmpeg gibt das Bild aus (`pic_output_flag = 1` und nicht als RASL verworfen).
    pub output: bool,
    /// Bildordnungszahl nach 8.3.1 (vollständig, mit Anteil `msb`).
    pub poc: i32,
    pub msb: i32,
    /// IDR oder BLA: eine neue codierte Videosequenz beginnt (`NoRaslOutputFlag = 1`; der Strom beginnt immer so).
    pub new_cvs: bool,
}

impl PicInfo {
    pub fn is_irap(&self) -> bool {
        (16..=21).contains(&self.nal_type)
    }
}

/// Ergebnis von [`scan`].
#[derive(Debug, Clone)]
pub struct Scan {
    pub format: Format,
    /// Je Paket.
    pub pics: Vec<PicInfo>,
    /// Größte `TemporalId` im Strom.
    pub max_tid: u8,
    /// Die erste SPS (für die Ausgabegröße, Profil usw.).
    pub sps: Sps,
    /// Zahl der Bilder, die ffmpeg ausgibt.
    pub expected_frames: usize,
    /// Parametersätze im Strom (Paketnummer, NAL mit Kopf), nur die, die den bisherigen Stand ändern. Ein Teil, der
    /// mitten im Strom beginnt, speist die früheren ein (der Strom trägt sie oft nur am Anfang).
    pub param_sets: Vec<(usize, Vec<u8>)>,
}

impl Scan {
    /// Ein Paket, dessen Bild niemand als Referenz braucht: Unterschicht-Nichtreferenz (`*_N`) in der höchsten
    /// zeitlichen Schicht. Der Dekoder darf es im Überspring-Modus weglassen.
    pub fn skippable(&self, index: usize) -> bool {
        self.pics.get(index).is_some_and(|p| {
            p.nal_type < 16 && p.nal_type % 2 == 0 && p.temporal_id == self.max_tid
        })
    }

    /// Pakete mit IRAP-Bild (Dekodierstart möglich).
    pub fn irap_packets(&self) -> Vec<usize> {
        (0..self.pics.len())
            .filter(|&i| self.pics[i].is_irap())
            .collect()
    }
}

/// Eine Prüfung der Parametersatz-/SEI-/Typ-Regeln für ein NAL (gemeinsam für `hvcC` und Pakete).
struct Scanner {
    sps: [Option<Sps>; 16],
    pps: Vec<Option<Pps>>,
    format: Option<(Format, Sps)>,
    pics: Vec<PicInfo>,
    prev_tid0: i32,
    max_ra: i32,
    /// Bilder, die nach dem letzten dekodierten Bild noch Referenz sind (seine RPS samt Bild selbst).
    refs: Vec<i32>,
    started: bool,
    max_tid: u8,
    expected: usize,
    /// Ein EOS/EOB war schon da: nur noch Füll-NALs und das Ende sind erlaubt.
    ended: Option<&'static str>,
    /// Aktueller Stand je (Typ, Id) und die Liste der Änderungen ([`Scan::param_sets`]).
    current: std::collections::HashMap<(u8, u32), Vec<u8>>,
    param_sets: Vec<(usize, Vec<u8>)>,
    /// Nummer des Pakets, das gerade gelesen wird.
    packet: usize,
}

/// Ein NAL-Kopf.
struct Header {
    ty: u8,
    tid: u8,
}

fn parse_header(b: &[u8]) -> Result<Header, VideoError> {
    if b.len() < 2 {
        return Err(VideoError::invalid("HEVC: NAL ohne Kopf"));
    }
    if b[0] & 0x80 != 0 {
        return Err(VideoError::invalid("HEVC: forbidden_zero_bit"));
    }
    let layer = ((b[0] & 1) << 5) | (b[1] >> 3);
    let tid_plus1 = b[1] & 7;
    if tid_plus1 == 0 {
        return Err(VideoError::invalid("HEVC: nuh_temporal_id_plus1 = 0"));
    }
    if layer != 0 {
        return Err(unsupported(
            "hevc_layers",
            &format!("nuh_layer_id {layer} (Mehrschicht)"),
        ));
    }
    Ok(Header {
        ty: (b[0] >> 1) & 0x3f,
        tid: tid_plus1 - 1,
    })
}

/// SEI-Nachrichten durchsehen: `payloadType 47` (Display Orientation) lehnt ab (ffmpeg dreht damit selbst).
fn check_sei(nal: &[u8]) -> Result<(), VideoError> {
    let rbsp = unescape(nal.get(2..).unwrap_or(&[]));
    let mut i = 0;
    while i + 2 <= rbsp.len() {
        let mut ty = 0usize;
        while rbsp.get(i) == Some(&0xFF) {
            ty += 255;
            i += 1;
        }
        let Some(&t) = rbsp.get(i) else { break };
        ty += usize::from(t);
        i += 1;
        let mut size = 0usize;
        while rbsp.get(i) == Some(&0xFF) {
            size += 255;
            i += 1;
        }
        let Some(&s) = rbsp.get(i) else { break };
        size += usize::from(s);
        i += 1;
        if ty == 47 {
            return Err(unsupported(
                "hevc_sei47",
                "SEI Display Orientation (ffmpeg dreht damit)",
            ));
        }
        i = i.saturating_add(size);
    }
    Ok(())
}

impl Scanner {
    fn new() -> Self {
        Self {
            sps: Default::default(),
            pps: vec![None; 64],
            format: None,
            pics: Vec::new(),
            prev_tid0: 0,
            max_ra: i32::MAX,
            refs: Vec::new(),
            started: false,
            max_tid: 0,
            expected: 0,
            ended: None,
            current: Default::default(),
            param_sets: Vec::new(),
            packet: 0,
        }
    }

    fn remember(&mut self, ty: u8, id: u32, nal: &[u8]) {
        if self.current.get(&(ty, id)).is_none_or(|old| old != nal) {
            self.current.insert((ty, id), nal.to_vec());
            self.param_sets.push((self.packet, nal.to_vec()));
        }
    }

    /// Ein Nicht-VCL-NAL (ganz gelesen).
    fn non_vcl(&mut self, h: &Header, nal: &[u8]) -> Result<(), VideoError> {
        match h.ty {
            35 | 38 | 40 => {}
            32 => {
                let id = nal.get(2).map_or(0, |b| u32::from(b >> 4));
                self.remember(32, id, nal);
            }
            33 => match parse_sps(nal) {
                Ok(s) => {
                    let id = s.id as usize;
                    self.remember(33, s.id, nal);
                    self.sps[id] = Some(s);
                }
                Err(_) => {
                    // Wie ffmpeg: ein kaputter Parametersatz ist erst ein Fehler, wenn er gebraucht wird; hier
                    // lehnen wir sicherheitshalber ab, weil wir ihn dann nicht prüfen können.
                    return Err(VideoError::invalid("HEVC: SPS nicht lesbar"));
                }
            },
            34 => match parse_pps(nal) {
                Ok(p) => {
                    if p.slice_header_extension_present {
                        return Err(unsupported(
                            "hevc_slice_header_extension",
                            "PPS mit slice_segment_header_extension_present_flag (Vorsichtsregel, siehe docs)",
                        ));
                    }
                    let id = p.id as usize;
                    self.remember(34, p.id, nal);
                    self.pps[id] = Some(p);
                }
                Err(_) => return Err(VideoError::invalid("HEVC: PPS nicht lesbar")),
            },
            36 | 37 => {
                self.ended = Some(if h.ty == 36 { "EOS" } else { "EOB" });
            }
            39 => check_sei(nal)?,
            t => {
                return Err(unsupported(
                    "hevc_nal_type",
                    &format!("nal_unit_type {t} (reserviert/nicht festgelegt)"),
                ));
            }
        }
        Ok(())
    }

    /// Führt die Referenzmenge mit (ffmpeg verwirft Bilder mit fehlender Referenz, rust_h265 erzeugt Ersatz).
    fn track_refs(
        &mut self,
        poc: i32,
        idr: bool,
        irap: bool,
        max_lsb: i32,
        st: &[(i32, bool)],
        lt: &[(u32, Option<i64>, bool)],
    ) -> Result<(), VideoError> {
        let missing = || {
            unsupported(
                "hevc_missing_reference",
                "Referenzbild fehlt im Strom (ffmpeg verwirft das Bild)",
            )
        };
        if idr {
            self.refs.clear();
        }
        let mut next = Vec::new();
        for &(d, _used) in st {
            let p = poc.checked_add(d).ok_or_else(missing)?;
            if self.refs.contains(&p) {
                next.push(p);
            } else if !irap {
                return Err(missing());
            }
        }
        for &(l, msb, _used) in lt {
            let found = match msb {
                Some(c) => {
                    let p = i64::from(poc)
                        - c * i64::from(max_lsb)
                        - i64::from(poc.rem_euclid(max_lsb))
                        + i64::from(l);
                    i32::try_from(p).ok().filter(|p| self.refs.contains(p))
                }
                None => self
                    .refs
                    .iter()
                    .copied()
                    .find(|p| p.rem_euclid(max_lsb) as u32 == l),
            };
            match found {
                Some(p) => next.push(p),
                None if !irap => return Err(missing()),
                None => {}
            }
        }
        next.push(poc);
        next.dedup();
        self.refs = next;
        Ok(())
    }

    /// Erster Slice-Abschnitt eines Bilds: `head` sind die Bytes ab dem NAL-Kopf (mindestens bis
    /// `slice_pic_order_cnt_lsb`, soweit vorhanden).
    fn first_slice(&mut self, h: &Header, head: &[u8]) -> Result<PicInfo, VideoError> {
        let t = h.ty;
        let rbsp = unescape(&head[2..]);
        let bad = || VideoError::invalid("HEVC: Slice-Kopf nicht lesbar");
        let mut r = Bits::new(&rbsp);
        let first = r.flag().ok_or_else(bad)?;
        if !first {
            return Err(unsupported(
                "hevc_packet_layout",
                "Paket beginnt nicht mit dem ersten Slice eines Bilds",
            ));
        }
        let irap = (16..=21).contains(&t);
        let idr = matches!(t, 19 | 20);
        let bla = (16..=18).contains(&t);
        let cra = t == 21;
        let no_output_prior = irap && r.flag().ok_or_else(bad)?;
        let pps_id = r.ue().ok_or_else(bad)?;
        let pps = self
            .pps
            .get(pps_id as usize)
            .and_then(|p| p.as_ref())
            .ok_or_else(|| VideoError::invalid("HEVC: Slice ohne PPS"))?;
        let sps = self.sps[pps.sps_id as usize]
            .as_ref()
            .ok_or_else(|| VideoError::invalid("HEVC: Slice ohne SPS"))?;
        // Zulassung und gleichbleibendes Format
        let fmt = check_sps(sps)?;
        match &self.format {
            None => self.format = Some((fmt, sps.clone())),
            Some((f, first_sps)) => {
                if *f != fmt {
                    return Err(unsupported(
                        "format_change",
                        "SPS ändert Größe, Tiefe oder Farbe",
                    ));
                }
                let _ = first_sps;
            }
        }
        // `first_slice_segment_in_pic_flag` = 1: keine Segmentadresse, nicht abhängig.
        r.skip(pps.num_extra_slice_header_bits as usize)
            .ok_or_else(bad)?;
        r.ue().ok_or_else(bad)?; // slice_type
        let pic_output_flag = if pps.output_flag_present {
            r.flag().ok_or_else(bad)?
        } else {
            true
        };
        if sps.separate_colour_plane {
            r.skip(2).ok_or_else(bad)?;
        }
        let lsb = if idr {
            0
        } else {
            r.u(sps.log2_max_poc_lsb).ok_or_else(bad)? as i32
        };
        // Referenzmenge des Kopfs: (Abstand, benutzt) und Langzeit (lsb, msb-Zyklen, benutzt)
        let mut st: Vec<(i32, bool)> = Vec::new();
        let mut lt: Vec<(u32, Option<i64>, bool)> = Vec::new();
        if !idr {
            let from_sps = r.flag().ok_or_else(bad)?;
            let set = if from_sps {
                let n = sps.st_rps.len();
                let bits = usize::BITS - n.saturating_sub(1).leading_zeros();
                let i = if n > 1 {
                    r.u(bits).ok_or_else(bad)? as usize
                } else {
                    0
                };
                sps.st_rps.get(i).cloned().ok_or_else(bad)?
            } else {
                parse_st_rps(&mut r, sps.st_rps.len(), &sps.st_rps, true).ok_or_else(bad)?
            };
            for (d, u) in set.s0.iter().zip(&set.u0).chain(set.s1.iter().zip(&set.u1)) {
                st.push((*d, *u));
            }
            if sps.long_term_present {
                let nsps = sps.lt_lsb.len();
                let num_sps = if nsps > 0 {
                    r.ue().ok_or_else(bad)? as usize
                } else {
                    0
                };
                let num_pics = r.ue().ok_or_else(bad)? as usize;
                if num_sps > nsps || num_sps + num_pics > 32 {
                    return Err(bad());
                }
                let mut cycle = 0i64;
                for i in 0..num_sps + num_pics {
                    let (lsb_lt, used) = if i < num_sps {
                        let bits = usize::BITS - nsps.saturating_sub(1).leading_zeros();
                        let k = if nsps > 1 {
                            r.u(bits).ok_or_else(bad)? as usize
                        } else {
                            0
                        };
                        (sps.lt_lsb[k], sps.lt_used.get(k).copied().unwrap_or(false))
                    } else {
                        let l = r.u(sps.log2_max_poc_lsb).ok_or_else(bad)?;
                        (l, r.flag().ok_or_else(bad)?)
                    };
                    let msb_present = r.flag().ok_or_else(bad)?;
                    let msb = if msb_present {
                        let c = i64::from(r.ue().ok_or_else(bad)?);
                        cycle = if i == 0 || i == num_sps { c } else { cycle + c };
                        Some(cycle)
                    } else {
                        if i == 0 || i == num_sps {
                            cycle = 0;
                        }
                        None
                    };
                    lt.push((lsb_lt, msb, used));
                }
            }
        }
        let max_lsb = 1i32 << sps.log2_max_poc_lsb;
        // Ablauf des Stroms
        if !self.started && !irap {
            return Err(unsupported(
                "no_leading_irap",
                "Strom beginnt nicht mit einem IRAP-Bild",
            ));
        }
        if self.started && (idr || bla) && no_output_prior {
            return Err(unsupported(
                "hevc_no_output_of_prior_pics",
                "no_output_of_prior_pics_flag = 1 bei IDR/BLA im Strom",
            ));
        }
        let new_cvs = idr || bla || !self.started;
        // POC nach 8.3.1: IRAP mit NoRaslOutputFlag setzt den MSB-Anteil auf 0.
        let msb = if new_cvs && irap {
            0
        } else {
            let prev_lsb = self.prev_tid0.rem_euclid(max_lsb);
            let prev_msb = self.prev_tid0 - prev_lsb;
            if lsb < prev_lsb && prev_lsb - lsb >= max_lsb / 2 {
                prev_msb + max_lsb
            } else if lsb > prev_lsb && lsb - prev_lsb > max_lsb / 2 {
                prev_msb - max_lsb
            } else {
                prev_msb
            }
        };
        let poc = msb + lsb;
        // ffmpegs RASL-Regel (`max_ra`, hevcdec.c): am Anfang und nach IDR/BLA.
        if idr || bla {
            self.max_ra = i32::MAX;
        }
        if self.max_ra == i32::MAX {
            if cra || bla {
                self.max_ra = poc;
            } else if idr {
                self.max_ra = i32::MIN;
            }
        }
        let rasl = matches!(t, 8 | 9);
        let skipped = rasl && poc <= self.max_ra;
        if !skipped && t == 9 && poc > self.max_ra {
            self.max_ra = i32::MIN;
        }
        if !skipped {
            self.track_refs(poc, idr, irap, max_lsb, &st, &lt)?;
        }
        if h.tid == 0 && (irap || matches!(t, 1 | 3 | 5)) {
            self.prev_tid0 = poc;
        }
        self.started = true;
        self.max_tid = self.max_tid.max(h.tid);
        let output = !skipped && pic_output_flag;
        if output {
            self.expected += 1;
        }
        Ok(PicInfo {
            nal_type: t,
            temporal_id: h.tid,
            output,
            poc,
            msb,
            new_cvs,
        })
    }
}

/// Liest die NALs von Paket `sample` und führt Zulassung und Zählung (siehe [`scan`]).
fn scan_packet(
    sc: &mut Scanner,
    src: &dyn ByteSource,
    prefix: &[u8],
    ls: usize,
    sample: &Sample,
    last: bool,
) -> Result<(), VideoError> {
    let vsize = (prefix.len() as u64) + u64::from(sample.size);
    let mut pos = 0u64;
    let mut pic: Option<PicInfo> = None;
    let mut buf = vec![0u8; ls + 2 + SLICE_PROBE];
    while pos < vsize {
        let want = (vsize - pos).min(buf.len() as u64) as usize;
        if want < ls + 2 {
            return Err(VideoError::invalid("HEVC: Paket abgeschnitten"));
        }
        read_virtual(src, prefix, sample, pos, &mut buf[..want])?;
        let len = buf[..ls].iter().fold(0u64, |a, &b| a << 8 | u64::from(b));
        if len < 2 || pos + ls as u64 + len > vsize {
            return Err(VideoError::invalid("HEVC: NAL-Länge passt nicht zum Paket"));
        }
        let h = parse_header(&buf[ls..ls + 2])?;
        let end = pos + ls as u64 + len;
        if sc.ended.is_some() && !matches!(h.ty, 36 | 37) {
            // Hinter EOS/EOB darf nichts mehr kommen (ffmpeg verwirft dann Zustand wie `max_ra`).
            return Err(unsupported(
                "hevc_eos",
                &format!("{} mitten im Strom", sc.ended.unwrap_or("EOS")),
            ));
        }
        if h.ty <= 31 {
            // VCL
            if !matches!(h.ty, 0..=9 | 16..=21) {
                return Err(unsupported(
                    "hevc_nal_type",
                    &format!("nal_unit_type {} (reserviert)", h.ty),
                ));
            }
            let avail = (len as usize).min(2 + SLICE_PROBE).min(want - ls);
            let head = &buf[ls..ls + avail];
            if pic.is_none() {
                pic = Some(sc.first_slice(&h, head)?);
            } else {
                // Weitere Slices: nur `first_slice_segment_in_pic_flag` muss 0 sein.
                if head.get(2).is_none_or(|b| b & 0x80 != 0) {
                    return Err(unsupported(
                        "hevc_packet_layout",
                        "zwei Bilder in einem Paket",
                    ));
                }
                sc.max_tid = sc.max_tid.max(h.tid);
            }
        } else {
            let limit = match h.ty {
                39 => MAX_SEI_NAL,
                _ => MAX_PARAM_NAL,
            };
            let needs_body = matches!(h.ty, 33 | 34 | 39);
            if needs_body {
                if len as usize > limit {
                    return Err(unsupported(
                        "hevc_nal_size",
                        &format!("NAL Typ {} mit {len} Bytes", h.ty),
                    ));
                }
                let mut body = vec![0u8; len as usize];
                read_virtual(src, prefix, sample, pos + ls as u64, &mut body)?;
                sc.non_vcl(&h, &body)?;
            } else {
                sc.non_vcl(&h, &buf[ls..ls + 2])?;
            }
        }
        pos = end;
    }
    if sc.ended.is_some() && !last {
        return Err(unsupported("hevc_eos", "EOS/EOB mitten im Strom"));
    }
    let pic =
        pic.ok_or_else(|| unsupported("hevc_packet_layout", "Paket ohne Bild (kein Slice)"))?;
    sc.pics.push(pic);
    Ok(())
}

/// Geht einmal über alle Pakete und prüft:
///
/// - Parametersätze (`hvcC` und im Strom): Main/Main10 (`general_profile_idc` 1 bis 3), 4:2:0, Luma- gleich
///   Chroma-Tiefe, 8 oder 10 Bit (`pix_fmt`, `bit_depth`, `hevc_profile`); CTB 16 (`hevc_ctb16`); `PPS` mit
///   `slice_segment_header_extension_present_flag` (`hevc_slice_header_extension`); Größe über 4096x2304 (`size`);
///   gleichbleibendes Format (`format_change`).
/// - NAL-Typen: reservierte und nicht festgelegte (`hevc_nal_type`), `nuh_layer_id > 0` (`hevc_layers`), EOS/EOB
///   außer am Stromende (`hevc_eos`), SEI Display Orientation (`hevc_sei47`).
/// - Ablauf: Strom beginnt mit IRAP (`no_leading_irap`), `no_output_of_prior_pics_flag = 1` bei IDR/BLA im Strom
///   (`hevc_no_output_of_prior_pics`), genau ein Bild je Paket (`hevc_packet_layout`).
///
/// Dazu je Paket: wird sein Bild ausgegeben (ffmpegs RASL-Regel `max_ra` und `pic_output_flag`), POC. Die Summe
/// ist die erwartete Bildzahl, gegen die der Dekoder geprüft wird.
pub fn scan(src: &dyn ByteSource, track: &Track) -> Result<Scan, VideoError> {
    let hvcc = parse_hvcc(&track.avcc)?;
    let mut sc = Scanner::new();
    for nal in &hvcc.nals {
        let h = parse_header(nal)?;
        sc.non_vcl(&h, nal)?;
    }
    sc.ended = None;
    let n = track.samples.len();
    for (i, sample) in track.samples.iter().enumerate() {
        sc.packet = i;
        scan_packet(
            &mut sc,
            src,
            &track.packet_prefix,
            hvcc.length_size,
            sample,
            i + 1 == n,
        )?;
    }
    let (format, sps) = sc
        .format
        .ok_or_else(|| VideoError::invalid("HEVC: keine Bilder"))?;
    Ok(Scan {
        format,
        sps,
        pics: sc.pics,
        max_tid: sc.max_tid,
        expected_frames: sc.expected,
        param_sets: sc.param_sets,
    })
}

// ---------------------------------------------------------------------------------------------
// Dekoder
// ---------------------------------------------------------------------------------------------

/// HEVC aus MP4/Matroska-Paketen (`hvcC`, längenpräfixierte NALs) auf `rust_h265`.
pub struct HevcDecoder {
    dec: Decoder,
    length_size: usize,
    prefix: Vec<u8>,
    buf: Vec<u8>,
    scan: Arc<Scan>,
    /// Erwartete Ausgaben (POC aus Sicht des Dekoders, Paketnummer), in Dekodierreihenfolge.
    pending: VecDeque<(i32, u32)>,
    /// Abzug von der POC des Scans: nach einem Start mitten im Strom beginnt `rust_h265` bei MSB 0.
    poc_offset: i32,
    started: bool,
    started_irap_seen: bool,
    drop_rasl: bool,
    /// Die Parametersätze des `hvcC` sind eingespeist.
    configured: bool,
    hvcc_nals: Vec<Vec<u8>>,
    /// Bild-Threads von `rust_h265` (1 = seriell, der Standard und der einzige Wert in WASM).
    threads: usize,
}

impl HevcDecoder {
    pub fn new(track: &Track, scan: Arc<Scan>) -> Result<Self, VideoError> {
        let hvcc = parse_hvcc(&track.avcc)?;
        let limits = DecodeLimits {
            max_picture_pixels: MAX_PIXELS,
            max_picture_memory_bytes: 512 << 20,
        };
        Ok(Self {
            // Ein Thread, auch im WASM-Modul; mehr nur über [`HevcDecoder::with_threads`].
            dec: Decoder::with_limits(limits).with_display_order(),
            length_size: hvcc.length_size,
            prefix: track.packet_prefix.clone(),
            buf: Vec::new(),
            scan,
            pending: VecDeque::new(),
            poc_offset: 0,
            started: false,
            started_irap_seen: false,
            drop_rasl: false,
            configured: false,
            hvcc_nals: hvcc.nals,
            threads: 1,
        })
    }

    /// Dekodiert mit `threads` Bild-Threads (`rust_h265::Decoder::with_threads`; ab 2). Die Bilder und ihre Reihenfolge sind
    /// gleich; Fehler in den Schichtdaten eines Bildes melden sich später, aber nie verdeckt: jeder Fehler wird als Fehler
    /// des Laufs weitergegeben (der Aufrufer wiederholt dann seriell). Nicht für WASM.
    pub fn with_threads(mut self, threads: usize) -> Self {
        self.threads = threads.max(1);
        self.dec = self.dec.with_threads(self.threads);
        self
    }

    /// Mit Threads: ein später gemeldeter Fehler eines Bildes (`next_error`) ist ein Fehler des Laufs.
    fn deferred(&mut self, index: u32) -> Result<(), VideoError> {
        if self.threads > 1
            && let Some(e) = self.dec.next_error()
        {
            return Err(VideoError::Decode(format!("Paket {index}: {e}")));
        }
        Ok(())
    }

    fn load(&mut self, src: &dyn ByteSource, sample: &Sample) -> Result<(), VideoError> {
        let head = self.prefix.len();
        self.buf.clear();
        self.buf.extend_from_slice(&self.prefix);
        self.buf.resize(head + sample.size as usize, 0);
        crate::source::read_exact_at(src, sample.offset, &mut self.buf[head..])
    }

    /// Speist ein NAL ein; Fehler bei Parametersätzen werden erst beim Gebrauch gemeldet (`rust_h265` merkt sie sich).
    fn feed(&mut self, nal: &NalUnit<'_>, index: u32, out: &mut Output) -> Result<(), VideoError> {
        match self.dec.decode_nal(nal) {
            Ok(_) => {}
            Err(_)
                if matches!(
                    nal.nal_unit_type,
                    rust_h265::NalUnitType::Vps
                        | rust_h265::NalUnitType::Sps
                        | rust_h265::NalUnitType::Pps
                ) => {}
            Err(rust_h265::DecodeError::Unsupported(m)) => {
                return Err(unsupported("hevc_decoder", m));
            }
            Err(rust_h265::DecodeError::ResourceLimit(m)) => {
                return Err(unsupported("size", m));
            }
            Err(e) => return Err(VideoError::Decode(format!("Paket {index}: {e}"))),
        }
        if self.dec.generated_reference_count() > 0 {
            return Err(unsupported(
                "hevc_missing_reference",
                "Referenzbild fehlt im Strom (ffmpeg verwirft solche Bilder, rust_h265 erzeugt Ersatz)",
            ));
        }
        self.deferred(index)?;
        self.drain(out)
    }

    fn drain(&mut self, out: &mut Output) -> Result<(), VideoError> {
        while let Some(frame) = self.dec.next_output() {
            let key = frame.pic_order_cnt;
            let Some(at) = self.pending.iter().position(|&(p, _)| p == key) else {
                return Err(unsupported(
                    "hevc_frame_count",
                    &format!("Dekoder gibt ein Bild aus, das ffmpeg nicht ausgibt (POC {key})"),
                ));
            };
            let (_, idx) = self.pending.remove(at).unwrap_or((0, 0));
            out.push((to_decoded(frame)?, idx));
        }
        Ok(())
    }
}

fn to_decoded(f: rust_h265::Frame) -> Result<Decoded, VideoError> {
    if f.chroma_format_idc != 1 {
        return Err(unsupported("pix_fmt", "kein 4:2:0"));
    }
    let mut d = Decoded {
        width: f.width,
        height: f.height,
        subsampling: Some(Subsampling::Yuv420),
        bit_depth: f.bit_depth,
        y: Vec::new(),
        u: Vec::new(),
        v: Vec::new(),
        y_wide: Vec::new(),
        u_wide: Vec::new(),
        v_wide: Vec::new(),
    };
    match (f.y, f.u, f.v) {
        (PixelData::U8(y), PixelData::U8(u), PixelData::U8(v)) if f.bit_depth == 8 => {
            (d.y, d.u, d.v) = (y, u, v);
        }
        (PixelData::U16(y), PixelData::U16(u), PixelData::U16(v)) if f.bit_depth == 10 => {
            (d.y_wide, d.u_wide, d.v_wide) = (y, u, v);
        }
        _ => return Err(unsupported("bit_depth", &format!("{} Bit", f.bit_depth))),
    }
    Ok(d)
}

/// Zerlegt ein Paket in NALs (Längenpräfix `ls`); der Scan hat das Paket schon geprüft.
fn split_nals(buf: &[u8], ls: usize) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + ls <= buf.len() {
        let len = buf[pos..pos + ls]
            .iter()
            .fold(0usize, |a, &b| a << 8 | usize::from(b));
        pos += ls;
        if len == 0 || pos + len > buf.len() {
            break;
        }
        out.push(&buf[pos..pos + len]);
        pos += len;
    }
    out
}

/// Nur für Tests: Paketnummer, bei der ein Lauf mit Bild-Threads mitten im Strom panikt (-1: nie).
#[cfg(test)]
static TEST_PANIC_AT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(-1);

impl PacketDecoder for HevcDecoder {
    /// Der Dekoder gibt die Bilder nach POC aus; die Kette ordnet im Überspring-Modus und bei Teilen nach PTS.
    /// Der Scan kennt die POC je Paket (ohne Dekodieren): gleiche Prüfung wie bei H.264
    /// (`check_pts_against_poc`, Epoche = neue CVS bei IDR/BLA). Verworfene Bilder (`DISCARD`) zählen nicht.
    fn check_rank_based(
        &mut self,
        _src: &dyn ByteSource,
        samples: &[Sample],
        range: (usize, usize, usize),
    ) -> Result<(), VideoError> {
        let (_, start, end) = range;
        let entries: Vec<Option<PicPoc>> = self
            .scan
            .pics
            .iter()
            .enumerate()
            .map(|(i, p)| {
                (start..end).contains(&i).then_some(PicPoc {
                    poc: i64::from(p.poc),
                    epoch_start: p.new_cvs,
                })
            })
            .collect();
        check_pts_against_poc(&entries, samples)
    }

    fn decode(
        &mut self,
        src: &dyn ByteSource,
        index: u32,
        sample: &Sample,
        may_skip: bool,
        out: &mut Output,
    ) -> Result<bool, VideoError> {
        #[cfg(test)]
        if self.threads > 1
            && TEST_PANIC_AT.load(std::sync::atomic::Ordering::SeqCst) == i64::from(index)
        {
            panic!("eingeschleuste Panik im HEVC-Lauf mit Bild-Threads");
        }
        if !self.configured {
            self.configured = true;
            let nals = std::mem::take(&mut self.hvcc_nals);
            for raw in &nals {
                if let Some(nal) = parse_nal(raw) {
                    self.feed(&nal, index, out)?;
                }
            }
            // Parametersätze im Strom vor dem Start (ein Teil beginnt mitten im Strom).
            let scan = self.scan.clone();
            for (at, raw) in &scan.param_sets {
                if *at < index as usize
                    && let Some(nal) = parse_nal(raw)
                {
                    self.feed(&nal, index, out)?;
                }
            }
        }
        let info = *self
            .scan
            .pics
            .get(index as usize)
            .ok_or_else(|| VideoError::invalid("HEVC: Paket ohne Scan-Eintrag"))?;
        if !self.started {
            if !info.is_irap() {
                return Err(unsupported(
                    "no_leading_irap",
                    "Dekodierstart nicht an einem IRAP-Bild",
                ));
            }
            // Ein Start mitten im Strom (CRA): `rust_h265` zählt ab MSB 0.
            self.poc_offset = info.msb;
            self.started = true;
            // Beginnt der Lauf an einem CRA, verwirft der Dekoder dessen RASL-Bilder (wie am Stromanfang),
            // auch wenn ffmpeg sie im vollen Lauf ausgibt (Vorlauf eines Teils).
            self.drop_rasl = info.nal_type == 21;
        } else if info.new_cvs {
            self.poc_offset = 0;
        }
        if info.is_irap() && self.started_irap_seen {
            self.drop_rasl = false;
        }
        self.started_irap_seen = true;
        let rasl_dropped = self.drop_rasl && matches!(info.nal_type, 8 | 9);
        let skip = may_skip && self.scan.skippable(index as usize);
        self.load(src, sample)?;
        if info.output && !skip && !rasl_dropped {
            self.pending.push_back((info.poc - self.poc_offset, index));
        }
        let buf = std::mem::take(&mut self.buf);
        let mut result = Ok(());
        for raw in split_nals(&buf, self.length_size) {
            let Some(nal) = parse_nal(raw) else { continue };
            if skip && nal.nal_unit_type.is_vcl() {
                continue;
            }
            if let Err(e) = self.feed(&nal, index, out) {
                result = Err(e);
                break;
            }
        }
        self.buf = buf;
        result?;
        Ok(!skip)
    }

    fn flush(&mut self, out: &mut Output) -> Result<(), VideoError> {
        while let Some(frame) = self.dec.flush() {
            let key = frame.pic_order_cnt;
            let Some(at) = self.pending.iter().position(|&(p, _)| p == key) else {
                return Err(unsupported(
                    "hevc_frame_count",
                    &format!("Dekoder gibt ein Bild aus, das ffmpeg nicht ausgibt (POC {key})"),
                ));
            };
            let (_, idx) = self.pending.remove(at).unwrap_or((0, 0));
            out.push((to_decoded(frame)?, idx));
        }
        self.deferred(u32::MAX)?;
        if !self.pending.is_empty() {
            return Err(unsupported(
                "hevc_frame_count",
                &format!(
                    "{} Bilder, die ffmpeg ausgibt, fehlen in der Dekoderausgabe",
                    self.pending.len()
                ),
            ));
        }
        Ok(())
    }

    fn part_range(
        &self,
        _src: &dyn ByteSource,
        samples: &[Sample],
        k: u32,
        parts: u32,
    ) -> Result<(usize, usize, usize), VideoError> {
        check_part(k, parts)?;
        let keys = self.scan.irap_packets();
        let (n, k, parts) = (keys.len() as u64, u64::from(k), u64::from(parts));
        let (a, b) = ((n * k / parts) as usize, (n * (k + 1) / parts) as usize);
        let at = |j: usize| keys.get(j).copied().unwrap_or(samples.len());
        let start = at(a);
        // Ein CRA mitten im Strom hat führende RASL-Bilder, die Bilder vor dem CRA brauchen: Vorlauf ab dem
        // vorigen IRAP-Bild. IDR und BLA brauchen keinen (RASL entfallen, RADL hängen nur an ihnen).
        let warmup = match self.scan.pics.get(start) {
            Some(p) if a > 0 && p.nal_type == 21 => keys[a - 1],
            _ => start,
        };
        Ok((warmup, start, at(b)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct W {
        bytes: Vec<u8>,
        n: usize,
    }
    impl W {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                n: 0,
            }
        }
        fn bit(&mut self, b: bool) {
            if self.n.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if b {
                *self.bytes.last_mut().unwrap() |= 0x80 >> (self.n % 8);
            }
            self.n += 1;
        }
        fn bits(&mut self, v: u64, n: u32) {
            for i in (0..n).rev() {
                self.bit(v >> i & 1 == 1);
            }
        }
        fn ue(&mut self, v: u32) {
            let x = u64::from(v) + 1;
            let len = 64 - x.leading_zeros();
            self.bits(0, len - 1);
            self.bits(x, len);
        }
        fn finish(mut self) -> Vec<u8> {
            self.bit(true);
            while !self.n.is_multiple_of(8) {
                self.bit(false);
            }
            self.bytes
        }
    }

    /// Minimale SPS 4:2:0: `depth` Bit, `w`x`h`, CTB `1 << log2_ctb`, VUI mit Vollbereich und Matrix.
    fn sps(chroma: u32, depth: u32, log2_ctb: u32, vui: bool) -> Vec<u8> {
        let mut w = W::new();
        w.bits(0, 4); // vps id
        w.bits(0, 3); // max_sub_layers_minus1
        w.bits(1, 1); // temporal id nesting
        w.bits(0, 3); // profile space, tier
        w.bits(1, 5); // Main
        w.bits(0x6000_0000, 32);
        w.bits(0, 48);
        w.bits(93, 8);
        w.ue(0); // sps id
        w.ue(chroma);
        if chroma == 3 {
            w.bits(0, 1);
        }
        w.ue(64);
        w.ue(48);
        w.bits(1, 1); // conformance window
        w.ue(0);
        w.ue(1);
        w.ue(0);
        w.ue(2);
        w.ue(depth - 8);
        w.ue(depth - 8);
        w.ue(4); // log2_max_poc_lsb_minus4
        w.bits(1, 1);
        w.ue(1);
        w.ue(0);
        w.ue(0); // ordering info
        w.ue(log2_ctb - 3 - 1); // min cb = 16 (log2 4) -> minus3 = 1 ... siehe unten
        w.ue(1);
        w.ue(0);
        w.ue(2);
        w.ue(1);
        w.ue(1);
        w.bits(0, 1); // scaling list
        w.bits(0, 2); // amp, sao
        w.bits(0, 1); // pcm
        w.ue(0); // num_short_term_ref_pic_sets
        w.bits(0, 1); // long term
        w.bits(0, 2);
        w.bits(u64::from(vui), 1);
        if vui {
            w.bits(0, 1); // aspect
            w.bits(0, 1); // overscan
            w.bits(1, 1); // video signal
            w.bits(5, 3);
            w.bits(1, 1); // full range
            w.bits(1, 1); // colour description
            w.bits(1, 8);
            w.bits(1, 8);
            w.bits(9, 8); // matrix 9
        }
        let mut nal = vec![0x42, 0x01];
        nal.extend(w.finish());
        nal
    }

    #[test]
    fn exp_golomb() {
        let mut w = W::new();
        for v in [0, 1, 2, 3, 7, 255, 65535, 1 << 20] {
            w.ue(v);
        }
        let data = w.finish();
        let mut r = Bits::new(&data);
        for v in [0, 1, 2, 3, 7, 255, 65535, 1 << 20] {
            assert_eq!(r.ue(), Some(v));
        }
        // Lauter Nullen: kein Hänger, `None`.
        assert_eq!(Bits::new(&[0; 16]).ue(), None);
        assert_eq!(Bits::new(&[]).ue(), None);
        assert_eq!(Bits::new(&[0x40]).se(), Some(1));
        assert_eq!(Bits::new(&[0x60]).se(), Some(-1));
    }

    #[test]
    fn unescape_removes_prevention_bytes() {
        assert_eq!(unescape(&[0, 0, 3, 1, 0, 0, 3]), [0, 0, 1, 0, 0]);
        assert_eq!(unescape(&[0, 3, 0, 0, 3, 3]), [0, 3, 0, 0, 3]);
    }

    #[test]
    fn sps_fields() {
        // log2_min_cb = 3 + 1 = 4, Differenz 1: CTB 32 (`log2_ctb` = 5)
        let s = parse_sps(&sps(1, 10, 5, true)).unwrap();
        assert_eq!((s.pic_width, s.pic_height), (64, 48));
        assert_eq!(s.conf_win, [0, 2, 0, 4]);
        assert_eq!(s.cropped_size(), Some((62, 44)));
        assert_eq!((s.bit_depth_luma, s.bit_depth_chroma), (10, 10));
        assert_eq!(s.log2_ctb, 5);
        assert!(s.complete && s.signal_type_present && s.full_range);
        assert_eq!(s.matrix, 9);
        let f = check_sps(&s).unwrap();
        assert_eq!((f.width, f.height, f.bit_depth, f.matrix), (62, 44, 10, 9));
        // Ohne VUI: begrenzt, Matrix unbestimmt.
        let s = parse_sps(&sps(1, 8, 5, false)).unwrap();
        assert!(!s.full_range && s.matrix == 2);
    }

    #[test]
    fn sps_rejections() {
        for (chroma, depth, want) in [
            (0, 8, "unsupported:pix_fmt"),
            (2, 8, "unsupported:pix_fmt"),
            (3, 8, "unsupported:pix_fmt"),
            (1, 12, "unsupported:bit_depth"),
            (1, 9, "unsupported:bit_depth"),
        ] {
            let s = parse_sps(&sps(chroma, depth, 5, false)).unwrap();
            let e = check_sps(&s).unwrap_err().to_string();
            assert!(e.starts_with(want), "{chroma} {depth}: {e}");
        }
        // CTB 16
        let s = parse_sps(&sps(1, 8, 4, false)).unwrap();
        assert!(s.log2_ctb == 4);
        let e = check_sps(&s).unwrap_err().to_string();
        assert!(e.starts_with("unsupported:hevc_ctb16"), "{e}");
        // Luma ungleich Chroma
        let mut s = parse_sps(&sps(1, 8, 5, false)).unwrap();
        s.bit_depth_chroma = 9;
        let e = check_sps(&s).unwrap_err().to_string();
        assert!(e.starts_with("unsupported:bit_depth"), "{e}");
        // Profil
        let mut s = parse_sps(&sps(1, 8, 5, false)).unwrap();
        s.profile_idc = 4;
        assert!(
            check_sps(&s)
                .unwrap_err()
                .to_string()
                .starts_with("unsupported:hevc_profile")
        );
        // zu groß
        let mut s = parse_sps(&sps(1, 8, 5, false)).unwrap();
        s.pic_width = 8192;
        s.pic_height = 4320;
        s.conf_win = [0; 4];
        assert!(
            check_sps(&s)
                .unwrap_err()
                .to_string()
                .starts_with("unsupported:size")
        );
    }

    #[test]
    fn hvcc_limits() {
        let mut d = vec![0u8; 23];
        d[0] = 1;
        d[21] = 3;
        let h = parse_hvcc(&d).unwrap();
        assert_eq!((h.length_size, h.nals.len()), (4, 0));
        d[0] = 0;
        assert!(parse_hvcc(&d).is_err());
        assert!(parse_hvcc(&d[..10]).is_err());
        // Array mit mehr NALs, als Daten da sind
        let mut d = vec![0u8; 23];
        d[0] = 1;
        d[22] = 1;
        d.extend([33, 0xff, 0xff, 0, 2, 0x42, 1]);
        assert!(parse_hvcc(&d).is_err());
    }

    /// Eine Panik mitten in einem Lauf mit Bild-Threads (der Dekoder hat laufende Bild-Threads): kein Hänger, und das
    /// Ergebnis ist das des seriellen Laufs (Rückfall in `hash_track_scaled_threads`).
    #[test]
    fn panic_during_a_threaded_run_falls_back_to_the_serial_result() {
        use crate::{
            FileSource, Mode, Options, demux, hash_track_scaled, hash_track_scaled_threads, to_json,
        };
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/golden/clips/hevc_main.mp4");
        let options = Options {
            seconds_per_hash: 0.2,
            mode: Mode::Full,
            part: None,
        };
        let src = FileSource::open(&path).unwrap();
        let track = demux::open_with(&src, u64::MAX).unwrap();
        let serial = to_json(&hash_track_scaled(&src, &track, &options, None).map(|r| r.frames));
        for at in [0i64, 1, 9, 20, 40] {
            TEST_PANIC_AT.store(at, std::sync::atomic::Ordering::SeqCst);
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let r = hash_track_scaled_threads(&src, &track, &options, None, 4);
                    let _ = tx.send(to_json(&r.map(|r| r.frames)));
                });
                let got = rx
                    .recv_timeout(std::time::Duration::from_secs(120))
                    .expect("kein Hänger");
                assert_eq!(got, serial, "Panik bei Paket {at}");
            });
        }
        TEST_PANIC_AT.store(-1, std::sync::atomic::Ordering::SeqCst);
    }
}
