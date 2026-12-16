//! MPEG-2-Programmstrom (MPEG-PS, `.mpg`, `.vob`) mit MPEG-2-Video: ein Durchlauf über die Datei
//! (nur über `read_at`, 1-MiB-Fenster) liest Pack-/PES-Köpfe und die Startcodes des Videostroms; daraus
//! entsteht die Pakettabelle (Zugriffseinheiten im Elementarstrom, [`crate::pes`]). Videostrom ist der
//! erste (`-map 0:v:0`), also die erste PES mit Stream-ID `0xE0..=0xEF`.
//!
//! Abgelehnt (`unsupported:`): Dateien über [`crate::pes::MAX_SCAN`] ohne gespeicherten Index ([`crate::index`]; der Zeitindex braucht einen Durchlauf
//! über die ganze Datei), MPEG-1-Systemströme, verschlüsselte PES, PES ohne Länge, Bilder ohne eigenen
//! Zeitstempel, ungleichmäßige Zeiten, Halbbilder (siehe `pes.rs`). Defekte Struktur: `invalid:`.

use crate::VideoError;
use crate::demux::Track;
use crate::pes::{
    EsMap, Extent, MAX_PES, MAX_SCAN, MapKind, NO_TS, Scan, StartScanner, scan as pes_scan,
    track_from_scan,
};
use crate::source::ByteSource;

const WINDOW: usize = 1 << 20;

/// Beginnt die Quelle mit einem Pack-Header (`00 00 01 BA`)?
pub fn probe(src: &dyn ByteSource) -> Result<bool, VideoError> {
    let mut head = [0u8; 4];
    let n = src.read_at(0, &mut head).map_err(VideoError::Io)?;
    Ok(n == 4 && head == [0, 0, 1, 0xBA])
}

/// Lesefenster über der Quelle.
struct Window<'a> {
    src: &'a dyn ByteSource,
    len: u64,
    buf: Vec<u8>,
    start: u64,
    filled: usize,
}

impl<'a> Window<'a> {
    fn new(src: &'a dyn ByteSource) -> Self {
        Self {
            src,
            len: src.len(),
            buf: vec![0; WINDOW],
            start: 0,
            filled: 0,
        }
    }

    /// Mindestens `need` Bytes ab `pos` (höchstens bis zum Dateiende), `need` höchstens `WINDOW`.
    fn get(&mut self, pos: u64, need: usize) -> Result<&[u8], VideoError> {
        let need = need.min(WINDOW);
        let end = self.start + self.filled as u64;
        if pos < self.start || pos + need as u64 > end {
            let want = (WINDOW as u64).min(self.len.saturating_sub(pos)) as usize;
            let mut done = 0;
            while done < want {
                let n = self
                    .src
                    .read_at(pos + done as u64, &mut self.buf[done..want])
                    .map_err(VideoError::Io)?;
                if n == 0 {
                    break;
                }
                done += n.min(want - done);
            }
            self.start = pos;
            self.filled = done;
        }
        let off = (pos - self.start) as usize;
        let avail = self.filled.saturating_sub(off);
        Ok(&self.buf[off..off + avail.min(WINDOW)])
    }
}

fn be16(b: &[u8]) -> usize {
    usize::from(b[0]) << 8 | usize::from(b[1])
}

/// 33-Bit-Zeitstempel aus 5 Bytes.
pub fn read_ts(b: &[u8]) -> i64 {
    (i64::from(b[0] >> 1) & 7) << 30
        | i64::from(b[1]) << 22
        | (i64::from(b[2]) >> 1) << 15
        | i64::from(b[3]) << 7
        | i64::from(b[4]) >> 1
}

/// Zeitstempel aus dem PES-Kopf (MPEG-2): `flags` = zweites Flag-Byte, `hdr` die Kopfdaten.
pub fn pes_times(flags: u8, hdr: &[u8]) -> Result<(Option<i64>, Option<i64>), VideoError> {
    match flags >> 6 {
        0 => Ok((None, None)),
        2 if hdr.len() >= 5 => Ok((Some(read_ts(hdr)), None)),
        3 if hdr.len() >= 10 => Ok((Some(read_ts(hdr)), Some(read_ts(&hdr[5..])))),
        _ => Err(VideoError::invalid("PES: Zeitstempel-Flags ungültig")),
    }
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
    let mut w = Window::new(src);
    let mut scanner = StartScanner::default();
    let mut extents: Vec<Extent> = Vec::new();
    let mut video_id: Option<u8> = None;
    let mut pos = 0u64;
    while pos < len {
        let head = w.get(pos, 6)?;
        let (head_len, id, plen) = (
            head.len(),
            head.get(3).copied().unwrap_or(0),
            if head.len() >= 6 {
                be16(&head[4..6])
            } else {
                0
            },
        );
        if head_len < 4 || head[..3] != [0, 0, 1] {
            // Nullbytes am Dateiende (Auffüllung) sind harmlos, alles andere ist Müll im Strom.
            let rest = w.get(pos, 4096)?;
            if rest.iter().all(|&b| b == 0) && pos + rest.len() as u64 >= len {
                break;
            }
            return Err(VideoError::invalid(&format!(
                "MPEG-PS: kein Startcode bei Byte {pos}"
            )));
        }
        match id {
            0xBA => {
                let b = w.get(pos + 4, 10)?;
                if b.len() < 10 {
                    return Err(VideoError::invalid("MPEG-PS: Pack-Header abgeschnitten"));
                }
                if b[0] >> 6 != 1 {
                    return Err(VideoError::unsupported(
                        "ps_mpeg1_system",
                        "MPEG-1-Systemstrom",
                    ));
                }
                pos += 14 + u64::from(b[9] & 7);
            }
            0xB9 => pos += 4,
            0xBB..=0xFF => {
                if head_len < 6 {
                    return Err(VideoError::invalid("MPEG-PS: Paketkopf abgeschnitten"));
                }
                let is_video = (0xE0..=0xEF).contains(&id);
                if is_video && video_id.is_none_or(|v| v == id) {
                    video_id = Some(id);
                    if plen == 0 {
                        return Err(VideoError::unsupported("ps_pes_length", "PES ohne Länge"));
                    }
                    let h = w.get(pos + 6, 3 + 255)?;
                    if h.len() < 3 {
                        return Err(VideoError::invalid("MPEG-PS: PES-Kopf abgeschnitten"));
                    }
                    if h[0] >> 6 != 2 {
                        return Err(VideoError::unsupported(
                            "ps_mpeg1_system",
                            "PES im MPEG-1-Format",
                        ));
                    }
                    if h[0] & 0x30 != 0 {
                        return Err(VideoError::unsupported(
                            "ps_scrambled",
                            "verschlüsselte PES",
                        ));
                    }
                    let hdr_len = usize::from(h[2]);
                    if 3 + hdr_len > plen || h.len() < 3 + hdr_len {
                        return Err(VideoError::invalid(
                            "MPEG-PS: PES-Kopf länger als das Paket",
                        ));
                    }
                    let (pts, dts) = pes_times(h[1], &h[3..3 + hdr_len])?;
                    let payload = plen - 3 - hdr_len;
                    let file = pos + 9 + hdr_len as u64;
                    if file + payload as u64 > len {
                        return Err(VideoError::invalid("MPEG-PS: abgeschnitten"));
                    }
                    if extents.len() >= MAX_PES {
                        return Err(VideoError::unsupported("too_many_packets", ""));
                    }
                    let virt = scanner.position();
                    extents.push(Extent {
                        virt,
                        file,
                        skip: (9 + hdr_len) as u32,
                        pts: pts.unwrap_or(NO_TS),
                        dts: dts.unwrap_or(NO_TS),
                    });
                    let mut at = file;
                    let end = file + payload as u64;
                    while at < end {
                        let chunk = w.get(at, (end - at).min(WINDOW as u64) as usize)?;
                        let n = chunk.len().min((end - at) as usize);
                        if n == 0 {
                            return Err(VideoError::invalid("MPEG-PS: abgeschnitten"));
                        }
                        scanner.feed(&chunk[..n])?;
                        at += n as u64;
                    }
                }
                pos += 6 + plen as u64;
            }
            _ => {
                return Err(VideoError::invalid(&format!(
                    "MPEG-PS: unerwartete Stream-ID {id:#x} bei Byte {pos}"
                )));
            }
        }
    }
    if video_id.is_none() {
        return Err(VideoError::unsupported("no_video", "kein Videostrom"));
    }
    let map = EsMap {
        kind: MapKind::Contiguous,
        extents,
        total: scanner.position(),
        verify: false,
    };
    pes_scan(src, "mpegps", map, &scanner.events)
}
