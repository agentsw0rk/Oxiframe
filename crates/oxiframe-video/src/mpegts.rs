//! MPEG-Transportstrom (`.ts`, `.m2ts`) mit MPEG-2-Video (Stream-Typ 0x02) oder H.264 (0x1b, Annex-B, [`crate::h264es`]): ein Durchlauf über die Datei (nur über
//! `read_at`) liest PAT, PMT und die Transportpakete der Video-PID; daraus entstehen PES-Zeiten und die
//! Startcodes des Elementarstroms ([`crate::pes`]). Videostrom ist der erste Videostrom der PMT des
//! einzigen Programms (`-map 0:v:0`). Pakete 188 Bytes, bei M2TS 192 (4 Bytes Zeitstempel davor).
//!
//! Abgelehnt (`unsupported:`): Dateien über [`crate::pes::MAX_SCAN`] ohne gespeicherten Index ([`crate::index`]), mehr als ein Programm, PMT-Wechsel
//! im Strom, erster Videostrom weder MPEG-2 noch H.264 (`codec`, auch HEVC), mehr als ein Videostrom (`ts_video_streams`), verschlüsselte Pakete, Adaptation-Field mit
//! Discontinuity-Indicator, PES mit Längenangabe, die nicht zur Nutzlast passt; dazu alles aus `pes.rs`
//! (Bilder ohne gerasterte Zeit, Halbbilder). Ein Fehler im Continuity Counter, ein Fehlerbit im Paket
//! oder verlorene Synchronisation ist `invalid:` (ffmpeg würde Pakete verwerfen; nicht nachgebaut).
//! PTS-Überlauf (2^33) mitten im Strom bricht das Zeitraster und wird als `irregular_timestamps` abgelehnt.

use crate::VideoError;
use crate::demux::{Codec, Track};
use crate::h264es::H264Scanner;
use crate::mpegps::pes_times;
use crate::pes::{
    EsMap, Extent, MAX_PES, MAX_SCAN, MapKind, NO_TS, Scan, StartScanner, scan as pes_scan,
    track_from_scan,
};
use crate::source::ByteSource;

/// Pakete je Lesezugriff.
const BATCH: usize = 4096;

/// (Paketlänge, Abstand des Transportpakets vom Paketanfang) oder `None`.
fn detect(src: &dyn ByteSource) -> Result<Option<(usize, usize)>, VideoError> {
    let mut buf = vec![0u8; 192 * 5 + 8];
    let n = src.read_at(0, &mut buf).map_err(VideoError::Io)?;
    let ok = |stride: usize, lead: usize| {
        (0..5).all(|k| buf.get(lead + k * stride) == Some(&0x47)) && n > lead + 4 * stride
    };
    Ok(if ok(188, 0) {
        Some((188, 0))
    } else if ok(192, 4) {
        Some((192, 4))
    } else {
        None
    })
}

pub fn probe(src: &dyn ByteSource) -> Result<bool, VideoError> {
    Ok(detect(src)?.is_some())
}

/// Nutzlast eines Transportpakets (`p` ab dem Sync-Byte), `None` ohne Nutzlast.
fn payload(p: &[u8]) -> Result<Option<&[u8]>, VideoError> {
    let afc = (p[3] >> 4) & 3;
    if afc & 1 == 0 {
        return Ok(None);
    }
    let mut at = 4;
    if afc & 2 != 0 {
        at += 1 + usize::from(p[4]);
        if at > p.len() {
            return Err(VideoError::invalid("MPEG-TS: Adaptation Field zu lang"));
        }
    }
    Ok(Some(&p[at..]))
}

/// PMT: erster Videostrom (PID, `stream_type`), und die Rohdaten des Abschnitts zum Vergleich.
/// (PID, `stream_type`) des ersten Videostroms.
type FirstVideo = Option<(u16, u8, usize)>;

fn parse_pmt(sec: &[u8]) -> Result<(FirstVideo, Vec<u8>), VideoError> {
    // `sec` beginnt nach dem Pointer-Field.
    if sec.len() < 12 || sec[0] != 2 {
        return Err(VideoError::invalid("MPEG-TS: PMT ungültig"));
    }
    let section_len = usize::from(sec[1] & 0x0f) << 8 | usize::from(sec[2]);
    if section_len < 13 || 3 + section_len > sec.len() {
        return Err(VideoError::unsupported("ts_pmt", "PMT über mehrere Pakete"));
    }
    let body = &sec[..3 + section_len - 4];
    let info_len = usize::from(sec[10] & 0x0f) << 8 | usize::from(sec[11]);
    let mut at = 12 + info_len;
    let mut first = None;
    let mut videos = 0usize;
    while at + 5 <= body.len() {
        let stream_type = body[at];
        let pid = u16::from(body[at + 1] & 0x1f) << 8 | u16::from(body[at + 2]);
        let es_info = usize::from(body[at + 3] & 0x0f) << 8 | usize::from(body[at + 4]);
        let is_video = matches!(
            stream_type,
            0x01 | 0x02 | 0x10 | 0x1b | 0x20 | 0x24 | 0x27 | 0x32 | 0x33 | 0x42 | 0xd1 | 0xea
        );
        if is_video {
            videos += 1;
        }
        if is_video && first.is_none() {
            first = Some((pid, stream_type));
        }
        at += 5 + es_info;
    }
    Ok((first.map(|(pid, ty)| (pid, ty, videos)), body.to_vec()))
}

/// Spur der Datei; Dateien über [`MAX_SCAN`] werden abgelehnt (siehe [`open_with`]).
pub fn open(src: &dyn ByteSource) -> Result<Track, VideoError> {
    open_with(src, MAX_SCAN)
}

/// Wie [`open`] mit eigener Größengrenze für den Durchlauf.
pub fn open_with(src: &dyn ByteSource, limit: u64) -> Result<Track, VideoError> {
    Ok(track_from_scan(scan(src, limit)?, None)?.0)
}

/// Der Durchlauf über die Datei (Rohdaten des Zeitindex, ohne Pakettabelle).
pub fn scan(src: &dyn ByteSource, limit: u64) -> Result<Scan, VideoError> {
    let len = src.len();
    if len > limit {
        return Err(VideoError::unsupported(
            "scan_size",
            &format!(
                "{len} Bytes: der Zeitindex braucht einen Durchlauf über die ganze Datei (Grenze {limit}); mit gespeichertem Index (`oxiframe-video index`) entfällt die Grenze"
            ),
        ));
    }
    let (stride, lead) =
        detect(src)?.ok_or_else(|| VideoError::unsupported("container", "kein Transportstrom"))?;
    let mut mpeg2 = StartScanner::default();
    let mut h264_scanner = H264Scanner::default();
    let mut h264 = false;
    let mut extents: Vec<Extent> = Vec::new();
    let mut pmt_pid: Option<u16> = None;
    let mut pmt_raw: Option<Vec<u8>> = None;
    let mut video_pid: Option<u16> = None;
    let mut last_cc: Option<u8> = None;
    // Aktuelle PES: noch erwartete Nutzbytes (bei Längenangabe) und Länge der Nutzlast bisher.
    let mut open_pes = false;
    let mut pes_expect: Option<u64> = None;
    let mut pes_got = 0u64;
    let mut buf = vec![0u8; stride * BATCH];
    let mut pos = 0u64;
    let mut pat_seen = false;
    while pos < len {
        let n = src.read_at(pos, &mut buf).map_err(VideoError::Io)?;
        let whole = n / stride;
        if whole == 0 {
            if len - pos < stride as u64 {
                break;
            }
            return Err(VideoError::invalid("MPEG-TS: abgeschnitten"));
        }
        for k in 0..whole {
            let pkt_start = pos + (k * stride) as u64;
            let p = &buf[k * stride + lead..(k + 1) * stride];
            if p[0] != 0x47 {
                return Err(VideoError::invalid(&format!(
                    "MPEG-TS: Sync verloren bei Byte {pkt_start}"
                )));
            }
            let pid = u16::from(p[1] & 0x1f) << 8 | u16::from(p[2]);
            let start = p[1] & 0x40 != 0;
            if pid == 0x1fff {
                continue;
            }
            if pid == 0 && start {
                let Some(pl) = payload(p)? else { continue };
                let sec = pl.get(1 + usize::from(pl[0])..).unwrap_or(&[]);
                if sec.len() < 12 || sec[0] != 0 {
                    return Err(VideoError::invalid("MPEG-TS: PAT ungültig"));
                }
                let slen = usize::from(sec[1] & 0x0f) << 8 | usize::from(sec[2]);
                if 3 + slen > sec.len() || slen < 9 {
                    return Err(VideoError::unsupported("ts_pat", "PAT über mehrere Pakete"));
                }
                let mut programs = Vec::new();
                let mut at = 8;
                while at + 4 <= 3 + slen - 4 {
                    let number = u16::from(sec[at]) << 8 | u16::from(sec[at + 1]);
                    let pid = u16::from(sec[at + 2] & 0x1f) << 8 | u16::from(sec[at + 3]);
                    if number != 0 {
                        programs.push(pid);
                    }
                    at += 4;
                }
                if programs.len() != 1 {
                    return Err(VideoError::unsupported(
                        "ts_programs",
                        &format!("{} Programme", programs.len()),
                    ));
                }
                if pat_seen && pmt_pid != Some(programs[0]) {
                    return Err(VideoError::unsupported("ts_pmt_change", "PAT geändert"));
                }
                pat_seen = true;
                pmt_pid = Some(programs[0]);
                continue;
            }
            if Some(pid) == pmt_pid && start {
                let Some(pl) = payload(p)? else { continue };
                let sec = pl.get(1 + usize::from(pl[0])..).unwrap_or(&[]);
                let (first, raw) = parse_pmt(sec)?;
                match &pmt_raw {
                    None => {
                        let Some((vpid, stream_type, videos)) = first else {
                            return Err(VideoError::unsupported("no_video", "kein Videostrom"));
                        };
                        if stream_type == 0x1b {
                            if videos > 1 {
                                return Err(VideoError::unsupported(
                                    "ts_video_streams",
                                    &format!("{videos} Videostreams in der PMT"),
                                ));
                            }
                            h264 = true;
                        } else if stream_type != 0x02 {
                            return Err(VideoError::unsupported(
                                "codec",
                                &format!("Transportstrom stream_type {stream_type:#x}"),
                            ));
                        }
                        video_pid = Some(vpid);
                        pmt_raw = Some(raw);
                    }
                    Some(old) if *old != raw => {
                        return Err(VideoError::unsupported("ts_pmt_change", "PMT geändert"));
                    }
                    Some(_) => {}
                }
                continue;
            }
            if Some(pid) != video_pid {
                continue;
            }
            // Videopaket.
            if p[1] & 0x80 != 0 {
                return Err(VideoError::invalid("MPEG-TS: Transportfehler-Bit"));
            }
            if p[3] >> 6 != 0 {
                return Err(VideoError::unsupported("ts_scrambled", "verschlüsselt"));
            }
            let afc = (p[3] >> 4) & 3;
            if afc & 2 != 0 && p[4] > 0 && p[5] & 0x80 != 0 {
                return Err(VideoError::unsupported(
                    "ts_discontinuity",
                    "Discontinuity-Indicator",
                ));
            }
            if afc & 1 != 0 {
                let cc = p[3] & 0x0f;
                if let Some(last) = last_cc
                    && cc != (last + 1) & 0x0f
                {
                    return Err(VideoError::invalid("MPEG-TS: Continuity-Counter-Sprung"));
                }
                last_cc = Some(cc);
            }
            let Some(mut pl) = payload(p)? else { continue };
            if start {
                if open_pes && pes_expect.is_some_and(|e| e != pes_got) {
                    return Err(VideoError::unsupported(
                        "ts_pes_length",
                        "PES-Länge passt nicht zur Nutzlast",
                    ));
                }
                if pl.len() < 9 || pl[..3] != [0, 0, 1] || !(0xE0..=0xEF).contains(&pl[3]) {
                    return Err(VideoError::invalid("MPEG-TS: PES-Kopf ungültig"));
                }
                if pl[6] >> 6 != 2 || pl[6] & 0x30 != 0 {
                    return Err(VideoError::unsupported("ts_scrambled", "PES-Kopf"));
                }
                let plen = usize::from(pl[4]) << 8 | usize::from(pl[5]);
                let hdr_len = usize::from(pl[8]);
                if 9 + hdr_len > pl.len() {
                    return Err(VideoError::unsupported(
                        "ts_pes_header",
                        "PES-Kopf über Pakete",
                    ));
                }
                let (pts, dts) = pes_times(pl[7], &pl[9..9 + hdr_len])?;
                if extents.len() >= MAX_PES {
                    return Err(VideoError::unsupported("too_many_packets", ""));
                }
                let virt = if h264 {
                    h264_scanner.position()
                } else {
                    mpeg2.position()
                };
                extents.push(Extent {
                    virt,
                    file: pkt_start,
                    skip: (9 + hdr_len) as u32,
                    pts: pts.unwrap_or(NO_TS),
                    dts: dts.unwrap_or(NO_TS),
                });
                pes_expect = (plen != 0).then(|| (plen - 3 - hdr_len.min(plen - 3)) as u64);
                if plen != 0 && plen < 3 + hdr_len {
                    return Err(VideoError::invalid(
                        "MPEG-TS: PES-Kopf länger als das Paket",
                    ));
                }
                pes_got = 0;
                open_pes = true;
                pl = &pl[9 + hdr_len..];
            } else if !open_pes {
                // Rest einer PES, deren Anfang vor dem Dateianfang liegt.
                continue;
            }
            pes_got += pl.len() as u64;
            if h264 {
                h264_scanner.feed(pl)?;
            } else {
                mpeg2.feed(pl)?;
            }
        }
        pos += (whole * stride) as u64;
    }
    if open_pes && pes_expect.is_some_and(|e| e != pes_got) {
        return Err(VideoError::unsupported(
            "ts_pes_length",
            "PES-Länge passt nicht zur Nutzlast",
        ));
    }
    let Some(video_pid) = video_pid else {
        return Err(VideoError::unsupported("no_video", "kein Videostrom"));
    };
    let kind = MapKind::Ts {
        pid: video_pid,
        stride: stride as u32,
        lead: lead as u32,
    };
    if h264 {
        let es = h264_scanner.finish()?;
        let map = EsMap {
            kind,
            extents,
            total: es.total,
            verify: false,
        };
        return Ok(Scan {
            container: "mpegts",
            map,
            aus: es.aus,
            rate: (0, 0),
            codec: Codec::H264AnnexB,
        });
    }
    let map = EsMap {
        kind,
        extents,
        total: mpeg2.position(),
        verify: false,
    };
    pes_scan(src, "mpegts", map, &mpeg2.events)
}
