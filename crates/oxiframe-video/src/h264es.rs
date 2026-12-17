//! H.264 im Annex-B-Elementarstrom eines MPEG-Transportstroms (`.ts`, `.m2ts`, `.mts`): Zugriffseinheiten,
//! Zeitstempel, Bildrate.
//!
//! **Zugriffseinheiten.** Der Strom wird wie libavcodecs `h264_parser` zerlegt (`h264_find_frame_end`): eine neue
//! Einheit beginnt bei einem AUD-, SEI-, SPS- oder PPS-NAL, wenn die laufende Einheit schon einen Slice hat, und
//! bei einem Slice mit `first_mb_in_slice == 0` hinter einem Slice. Zusätzlich wird nach 7.4.1.2.4 geprüft, dass
//! die Slices einer Einheit zum selben Bild gehören und dass zwei aufeinanderfolgende Einheiten verschiedene
//! Bildmerkmale haben (`frame_num`, POC, `idr_pic_id` …); sonst `unsupported:h264_au_structure`. Der Anfang einer
//! Einheit ist der Anfang der Nullbytes vor ihrem ersten Startcode (so zählt `00 00 00 01` mit seinem Nullbyte).
//!
//! **Zeitstempel.** ffmpeg hängt jeder Einheit den Zeitstempel der PES an, die in ihr beginnt (`ff_fetch_timestamp`);
//! nachgebaut ist nur der eindeutige Fall: in jeder Einheit beginnt genau eine PES, und zwar zwischen dem Anfang
//! der Nullbytes und dem Startcode des ersten NAL, und sie trägt eine PTS. PES ohne Zeitstempel dürfen mitten in
//! einer Einheit beginnen (Fortsetzung), PES mit Zeitstempel nicht. Sonst `unsupported:pes_timestamps`.
//!
//! **Bildrate.** ffprobe schätzt die Bildrate aus den Zeitstempeln und rundet auf eine Normrate (`avg_frame_rate`
//! und `r_frame_rate` gleich); die Kette nimmt nur den Fall, dass die PTS in Anzeigereihenfolge streng auf dem
//! Raster einer der Raten in [`RATES`] liegen (Abweichung unter einem Tick bei nicht ganzzahligem Abstand), und
//! lehnt sonst mit `unsupported:irregular_timestamps` ab.
//!
//! Abgelehnt werden außerdem: Halbbilder (`field_pic_flag`), Slice-Gruppen, redundante Slices, Datenpartitionen,
//! Endmarken (NAL 10, 11), SVC/MVC (`svc_mvc`), geänderte Parametersätze im Strom (`h264_param_change`), ein
//! Strom, der nicht mit Nullbytes und Startcode beginnt (`es_start`), und ein Strom ohne IDR als erste Einheit
//! (`no_leading_idr`).

use std::collections::BTreeMap;
use std::sync::Arc;

use rust_h264::pps::{Pps, parse_pps};
use rust_h264::sps::{Sps, parse_sps};

use crate::VideoError;
use crate::decoder::unescape;
use crate::demux::{Codec, ContainerColor, KEY, MAX_SAMPLES, PROBED, START, Sample, Track};
use crate::pes::{Au, NO_TS, Scan, TIME_BASE};

/// Erfasste Bytes hinter dem Startcode eines Slice-NAL (Kopf und Anfang des Slice-Kopfes).
const SLICE_CAP: usize = 48;
/// Erfasste Bytes eines SPS/PPS-NAL; längere werden abgelehnt.
const PARAM_CAP: usize = 1024;

/// Mindestzahl Bilder: ffprobe schätzt `r_frame_rate` bei 2 Bildern falsch (doppelte Rate), ab 3 gemessen richtig.
pub const MIN_FRAMES: usize = 5;

/// Bildraten, die ffprobe bei gleichmäßigen Zeitstempeln als `avg_frame_rate`/`r_frame_rate` meldet.
pub const RATES: [(i64, i64); 8] = [
    (24, 1),
    (25, 1),
    (30, 1),
    (50, 1),
    (60, 1),
    (24000, 1001),
    (30000, 1001),
    (60000, 1001),
];

struct Pending {
    /// Anfang der Nullbytes vor dem Startcode.
    zrun: u64,
    /// Offset des ersten Bytes des Startcodes `00 00 01`.
    sc: u64,
    /// Mehr Bytes folgten als erfasst wurden.
    truncated: bool,
    cap: usize,
    /// NAL-Kopfbyte und die ersten Bytes danach.
    data: Vec<u8>,
}

/// Bildmerkmale eines Slice nach 7.4.1.2.4 (gleich innerhalb eines Bildes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SliceKey {
    frame_num: u32,
    pps_id: u32,
    unreferenced: bool,
    idr: bool,
    idr_pic_id: u32,
    poc_lsb: u32,
    delta_bottom: i32,
    delta0: i32,
    delta1: i32,
}

struct Cur {
    start: u64,
    sc: u64,
    have_slice: bool,
    idr: bool,
    key: Option<SliceKey>,
}

fn structure(what: &str) -> VideoError {
    VideoError::unsupported("h264_au_structure", what)
}

fn params(what: &str) -> VideoError {
    VideoError::unsupported("h264_params", what)
}

/// Bitleser für die ersten Felder eines Slice-Kopfes (RBSP).
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let b = *self.data.get(self.pos / 8)? >> (7 - self.pos % 8) & 1;
        self.pos += 1;
        Some(u32::from(b))
    }

    fn u(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = v << 1 | self.bit()?;
        }
        Some(v)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = self.u(zeros)?;
        Some(((1u64 << zeros) - 1 + u64::from(rest)).min(u64::from(u32::MAX)) as u32)
    }

    fn se(&mut self) -> Option<i32> {
        let k = i64::from(self.ue()?);
        let v = if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) };
        Some(v as i32)
    }
}

/// Ergebnis des Durchlaufs über den Elementarstrom.
pub struct H264Es {
    /// Zugriffseinheiten in Dekodierreihenfolge (`Au::start` = Anfang der Nullbytes, `picture` = Startcode).
    pub aus: Vec<Au>,
    /// Länge des Elementarstroms.
    pub total: u64,
}

/// Zerlegt den Elementarstrom stückweise (beliebig geschnitten) in Zugriffseinheiten.
#[derive(Default)]
pub struct H264Scanner {
    zeros: u64,
    pos: u64,
    pending: Option<Pending>,
    sps: BTreeMap<u32, (Sps, Vec<u8>)>,
    pps: BTreeMap<u32, (Pps, Vec<u8>)>,
    cur: Option<Cur>,
    last_key: Option<SliceKey>,
    aus: Vec<Au>,
    seen_any: bool,
}

impl H264Scanner {
    pub fn position(&self) -> u64 {
        self.pos
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<(), VideoError> {
        let mut i = 0;
        while i < data.len() {
            if self.zeros == 0
                && let Some(p) = &mut self.pending
                && p.data.len() >= p.cap
                && p.cap > 0
            {
                // Schnellpfad: nichts mehr zu erfassen; Bytes über 1 sind weder Startcode noch Nullfolge.
                let n = data[i..]
                    .iter()
                    .position(|&b| b <= 1)
                    .unwrap_or(data.len() - i);
                if n > 0 {
                    p.truncated = true;
                    i += n;
                    self.pos += n as u64;
                    continue;
                }
            }
            let b = data[i];
            i += 1;
            let pos = self.pos;
            self.pos += 1;
            if b == 1 && self.zeros >= 2 {
                self.finish_pending()?;
                if !self.seen_any && pos - self.zeros != 0 {
                    return Err(VideoError::unsupported(
                        "es_start",
                        "der Strom beginnt nicht mit einem Startcode",
                    ));
                }
                self.seen_any = true;
                self.pending = Some(Pending {
                    zrun: pos - self.zeros,
                    sc: pos - 2,
                    truncated: false,
                    cap: 0,
                    data: Vec::new(),
                });
                self.zeros = 0;
                continue;
            }
            if b == 0 {
                self.zeros += 1;
            } else {
                self.zeros = 0;
            }
            if !self.seen_any && b != 0 {
                return Err(VideoError::unsupported(
                    "es_start",
                    "der Strom beginnt nicht mit einem Startcode",
                ));
            }
            if let Some(p) = &mut self.pending {
                if p.data.is_empty() {
                    p.cap = match b & 0x1f {
                        1 | 5 => SLICE_CAP,
                        7 | 8 => PARAM_CAP,
                        _ => 1,
                    };
                    p.data.push(b);
                } else if p.data.len() < p.cap {
                    p.data.push(b);
                } else {
                    p.truncated = true;
                }
            }
        }
        Ok(())
    }

    fn finish_pending(&mut self) -> Result<(), VideoError> {
        let Some(mut p) = self.pending.take() else {
            return Ok(());
        };
        while p.data.len() > 1 && p.data.last() == Some(&0) {
            p.data.pop();
        }
        if p.data.is_empty() {
            return Ok(());
        }
        self.nal(&p)
    }

    /// Ende des Stroms.
    pub fn finish(mut self) -> Result<H264Es, VideoError> {
        self.finish_pending()?;
        if self.cur.as_ref().is_some_and(|c| c.have_slice) {
            self.close()?;
        }
        if self.aus.is_empty() {
            return Err(VideoError::invalid("H.264: keine Bilder"));
        }
        if !self.aus[0].intra {
            return Err(VideoError::unsupported(
                "no_leading_idr",
                "Strom beginnt nicht mit IDR",
            ));
        }
        Ok(H264Es {
            aus: self.aus,
            total: self.pos,
        })
    }

    fn begin(&mut self, p: &Pending) {
        self.cur = Some(Cur {
            start: p.zrun,
            sc: p.sc,
            have_slice: false,
            idr: false,
            key: None,
        });
    }

    fn close(&mut self) -> Result<(), VideoError> {
        let Some(c) = self.cur.take() else {
            return Ok(());
        };
        if self.last_key.is_some() && self.last_key == c.key {
            return Err(structure(
                "zwei aufeinanderfolgende Zugriffseinheiten mit gleichen Bildmerkmalen",
            ));
        }
        self.last_key = c.key;
        if self.aus.len() as u64 >= MAX_SAMPLES {
            return Err(VideoError::unsupported("too_many_packets", ""));
        }
        self.aus.push(Au {
            start: c.start,
            picture: c.sc,
            intra: c.idr,
            coding_type: if c.idr { 1 } else { 2 },
            gop_closed: None,
        });
        Ok(())
    }

    fn nal(&mut self, p: &Pending) -> Result<(), VideoError> {
        let header = p.data[0];
        if header & 0x80 != 0 {
            return Err(VideoError::invalid("H.264: forbidden_zero_bit gesetzt"));
        }
        let (ty, ref_idc) = (header & 0x1f, header >> 5 & 3);
        match ty {
            1 | 5 => {
                let (first_mb, key) = self.slice_head(ty, ref_idc, &p.data)?;
                match &self.cur {
                    None => self.begin(p),
                    Some(c) if c.have_slice && first_mb == 0 => {
                        self.close()?;
                        self.begin(p);
                    }
                    Some(_) => {}
                }
                let c = self
                    .cur
                    .as_mut()
                    .ok_or_else(|| structure("keine Einheit"))?;
                if c.have_slice {
                    if c.idr != (ty == 5) || c.key != Some(key) {
                        return Err(structure("Slices verschiedener Bilder in einer Einheit"));
                    }
                } else {
                    if first_mb != 0 {
                        return Err(structure(
                            "erster Slice einer Einheit ohne first_mb_in_slice 0",
                        ));
                    }
                    c.have_slice = true;
                    c.idr = ty == 5;
                    c.key = Some(key);
                }
            }
            6..=9 => {
                if self.cur.as_ref().is_some_and(|c| c.have_slice) {
                    self.close()?;
                }
                if self.cur.is_none() {
                    self.begin(p);
                }
                match ty {
                    7 => self.sps_nal(p)?,
                    8 => self.pps_nal(p)?,
                    _ => {}
                }
            }
            12 => {
                if self.cur.is_none() {
                    self.begin(p);
                }
            }
            14 | 15 | 20 => {
                return Err(VideoError::unsupported("svc_mvc", &format!("NAL {ty}")));
            }
            _ => {
                return Err(VideoError::unsupported(
                    "h264_nal_type",
                    &format!("NAL-Typ {ty}"),
                ));
            }
        }
        Ok(())
    }

    fn sps_nal(&mut self, p: &Pending) -> Result<(), VideoError> {
        if p.truncated {
            return Err(params("SPS zu lang"));
        }
        let rbsp = unescape(&p.data[1..]);
        let sps = parse_sps(&rbsp).map_err(|e| params(&format!("SPS: {e}")))?;
        let id = sps.seq_parameter_set_id;
        match self.sps.get(&id) {
            Some((_, raw)) if *raw != p.data => {
                return Err(VideoError::unsupported(
                    "h264_param_change",
                    "SPS im Strom geändert",
                ));
            }
            Some(_) => {}
            None => {
                self.sps.insert(id, (sps, p.data.clone()));
            }
        }
        Ok(())
    }

    fn pps_nal(&mut self, p: &Pending) -> Result<(), VideoError> {
        if p.truncated {
            return Err(params("PPS zu lang"));
        }
        let rbsp = unescape(&p.data[1..]);
        let mut r = Bits {
            data: &rbsp,
            pos: 0,
        };
        let (Some(pps_id), Some(sps_id)) = (r.ue(), r.ue()) else {
            return Err(params("PPS abgeschnitten"));
        };
        let (sps, _) = self
            .sps
            .get(&sps_id)
            .ok_or_else(|| params("PPS vor der zugehörigen SPS"))?;
        let pps = parse_pps(&rbsp, Some(sps)).map_err(|e| params(&format!("PPS: {e}")))?;
        match self.pps.get(&pps_id) {
            Some((_, raw)) if *raw != p.data => {
                return Err(VideoError::unsupported(
                    "h264_param_change",
                    "PPS im Strom geändert",
                ));
            }
            Some(_) => {}
            None => {
                self.pps.insert(pps_id, (pps, p.data.clone()));
            }
        }
        Ok(())
    }

    /// `first_mb_in_slice` und Bildmerkmale aus dem Anfang des Slice-Kopfes.
    fn slice_head(&self, ty: u8, ref_idc: u8, data: &[u8]) -> Result<(u32, SliceKey), VideoError> {
        let rbsp = unescape(&data[1..]);
        let short = || VideoError::invalid("H.264: Slice-Kopf abgeschnitten");
        let mut r = Bits {
            data: &rbsp,
            pos: 0,
        };
        let first_mb = r.ue().ok_or_else(short)?;
        r.ue().ok_or_else(short)?; // slice_type
        let pps_id = r.ue().ok_or_else(short)?;
        let (pps, _) = self
            .pps
            .get(&pps_id)
            .ok_or_else(|| params("Slice vor der zugehörigen PPS"))?;
        let (sps, _) = self
            .sps
            .get(&pps.seq_parameter_set_id)
            .ok_or_else(|| params("Slice vor der zugehörigen SPS"))?;
        if pps.num_slice_groups_minus1 != 0 {
            return Err(VideoError::unsupported("h264_fmo", "Slice-Gruppen"));
        }
        if pps.redundant_pic_cnt_present_flag {
            return Err(VideoError::unsupported(
                "h264_redundant",
                "redundante Slices",
            ));
        }
        if sps.separate_colour_plane_flag {
            r.u(2).ok_or_else(short)?;
        }
        let frame_num = r.u(sps.log2_max_frame_num_minus4 + 4).ok_or_else(short)?;
        let mut field = false;
        if !sps.frame_mbs_only_flag {
            field = r.bit().ok_or_else(short)? != 0;
            if field {
                return Err(VideoError::unsupported(
                    "h264_field_pictures",
                    "Halbbilder (field_pic_flag)",
                ));
            }
        }
        let idr_pic_id = if ty == 5 {
            r.ue().ok_or_else(short)?
        } else {
            0
        };
        let (mut poc_lsb, mut delta_bottom, mut delta0, mut delta1) = (0, 0, 0, 0);
        let bottom_present = pps.bottom_field_pic_order_in_frame_present_flag && !field;
        if sps.pic_order_cnt_type == 0 {
            poc_lsb = r
                .u(sps.log2_max_pic_order_cnt_lsb_minus4 + 4)
                .ok_or_else(short)?;
            if bottom_present {
                delta_bottom = r.se().ok_or_else(short)?;
            }
        } else if sps.pic_order_cnt_type == 1 && !sps.delta_pic_order_always_zero_flag {
            delta0 = r.se().ok_or_else(short)?;
            if bottom_present {
                delta1 = r.se().ok_or_else(short)?;
            }
        }
        Ok((
            first_mb,
            SliceKey {
                frame_num,
                pps_id,
                unreferenced: ref_idc == 0,
                idr: ty == 5,
                idr_pic_id,
                poc_lsb,
                delta_bottom,
                delta0,
                delta1,
            },
        ))
    }
}

/// Liegen alle Werte von `times` (streng steigend) auf dem Raster der Rate `num/den`: ganzzahliger Abstand genau,
/// sonst mit einer Abweichung unter einem Tick?
pub fn on_raster(times: &[i64], (num, den): (i64, i64)) -> bool {
    let Some(&first) = times.first() else {
        return false;
    };
    let step_num = TIME_BASE * den;
    let exact = step_num % num == 0;
    times.iter().enumerate().all(|(k, &p)| {
        let diff = (i128::from(p) - i128::from(first)) * i128::from(num)
            - i128::from(step_num) * k as i128;
        if exact {
            diff == 0
        } else {
            diff.abs() < i128::from(num)
        }
    })
}

/// Hat jeder Abstand benachbarter Werte von `times` die Länge eines Bildes der Rate `num/den` (ganzzahliger
/// Abstand genau, sonst die abgerundete oder aufgerundete Länge)? Schwächer als [`on_raster`]: ein
/// Rundungsfehler darf sich über das Band summieren (ffmpegs Muxer schreibt die DTS bei 24000/1001 im Abstand 3754).
pub fn steps_ok(times: &[i64], (num, den): (i64, i64)) -> bool {
    let step_num = TIME_BASE * den;
    let (lo, hi) = (step_num / num, (step_num + num - 1) / num);
    times.windows(2).all(|w| (lo..=hi).contains(&(w[1] - w[0])))
}

/// Rate aus den PTS in Anzeigereihenfolge (`sorted`, streng steigend): die Rate aus [`RATES`], deren Raster
/// alle Zeitstempel treffen.
pub fn raster_rate(sorted: &[i64]) -> Option<(i64, i64)> {
    RATES.into_iter().find(|&rate| on_raster(sorted, rate))
}

/// Pakettabelle aus dem Durchlauf (kein Dateizugriff); `starts` kommt aus einem Index und wird nur geprüft
/// (`starts[k]` = IDR); ohne Index zählt `Au::intra`.
pub fn track_from_scan(
    scan: Scan,
    starts: Option<&[bool]>,
) -> Result<(Track, Vec<Au>), VideoError> {
    let Scan {
        container,
        map,
        aus,
        rate: _,
        codec: _,
    } = scan;
    let total = map.total;
    let pes = &map.extents;
    if aus.len() < MIN_FRAMES {
        return Err(VideoError::unsupported(
            "no_frame_rate",
            "zu wenige Bilder für eine sichere Bildrate",
        ));
    }
    if let Some(s) = starts
        && (s.len() != aus.len() || s.iter().zip(&aus).any(|(&s, a)| s != a.intra))
    {
        return Err(VideoError::Invalid(
            "index_corrupt (Startpunkte)".to_owned(),
        ));
    }
    if !aus[0].intra {
        return Err(VideoError::unsupported(
            "no_leading_idr",
            "Strom beginnt nicht mit IDR",
        ));
    }
    // PES je Einheit.
    let mut used = vec![false; pes.len()];
    let mut times: Vec<(i64, i64)> = Vec::with_capacity(aus.len());
    for (k, au) in aus.iter().enumerate() {
        let first = pes.partition_point(|e| e.virt < au.start);
        let n = pes[first..]
            .iter()
            .take_while(|e| e.virt <= au.picture)
            .count();
        if n != 1 {
            return Err(VideoError::unsupported(
                "pes_timestamps",
                &format!(
                    "Zugriffseinheit {k} (Elementarstrom-Offset {}): {}",
                    au.start,
                    if n == 0 {
                        "beginnt nicht an einer PES (mehrere Bilder in einer PES)"
                    } else {
                        "mehrere PES beginnen vor ihrem ersten Slice"
                    }
                ),
            ));
        }
        let e = pes[first];
        if e.pts == NO_TS {
            return Err(VideoError::unsupported(
                "pes_timestamps",
                "PES der Zugriffseinheit ohne PTS",
            ));
        }
        let dts = if e.dts == NO_TS { e.pts } else { e.dts };
        if dts > e.pts {
            return Err(VideoError::unsupported("pes_timestamps", "DTS nach PTS"));
        }
        used[first] = true;
        times.push((e.pts, dts));
    }
    if pes
        .iter()
        .zip(&used)
        .any(|(e, &u)| !u && (e.pts != NO_TS || e.dts != NO_TS))
    {
        return Err(VideoError::unsupported(
            "pes_timestamps",
            "PES mit Zeitstempel beginnt mitten in einer Zugriffseinheit",
        ));
    }
    if times.windows(2).any(|w| w[1].1 <= w[0].1) {
        return Err(VideoError::unsupported(
            "pes_timestamps",
            "DTS nicht streng steigend",
        ));
    }
    let mut sorted: Vec<i64> = times.iter().map(|t| t.0).collect();
    sorted.sort_unstable();
    if sorted.windows(2).any(|w| w[0] == w[1]) {
        return Err(VideoError::unsupported("pts_not_monotonic", "gleiche PTS"));
    }
    let (num, den) = raster_rate(&sorted).ok_or_else(|| {
        VideoError::unsupported(
            "irregular_timestamps",
            "Zeitstempel nicht auf dem Raster einer Normrate",
        )
    })?;
    // Auch die DTS in Dekodierreihenfolge haben diesen Abstand (ffmpegs `r_frame_rate` rechnet mit den
    // Abständen der DTS).
    let dts_list: Vec<i64> = times.iter().map(|t| t.1).collect();
    if !steps_ok(&dts_list, (num, den)) {
        return Err(VideoError::unsupported(
            "irregular_timestamps",
            "DTS-Abstand nicht der Bilddauer",
        ));
    }
    // Die Startzeit des Stroms ist die kleinste PTS; sie gehört zur ersten Einheit (sonst hängt ffmpegs
    // Startzeit von der Sondierung ab).
    if times[0].0 != sorted[0] {
        return Err(VideoError::unsupported(
            "start_time",
            "erste Einheit hat nicht die kleinste PTS",
        ));
    }
    let mut samples = Vec::with_capacity(aus.len());
    for (k, au) in aus.iter().enumerate() {
        let end = aus.get(k + 1).map_or(total, |n| n.start);
        let flags = if au.intra { KEY | START | PROBED } else { 0 };
        samples.push(Sample {
            offset: au.start,
            size: u32::try_from(end - au.start)
                .map_err(|_| VideoError::invalid("H.264: Zugriffseinheit zu groß"))?,
            pts: times[k].0,
            flags,
        });
    }
    let shift = crate::pes::start_shift(sorted[0])?;
    let track = Track {
        container,
        codec: Codec::H264AnnexB,
        avcc: Vec::new(),
        time_base: (1, TIME_BASE),
        avg_frame_rate: Some((num, den)),
        r_frame_rate: Some((num, den)),
        color: ContainerColor::default(),
        dims: None,
        crop: None,
        transform: Default::default(),
        packet_prefix: Vec::new(),
        samples,
        es_map: Some(Arc::new(map)),
        time_shift: shift,
        resolved: true,
    };
    Ok((track, aus))
}
