//! Gemeinsamer Teil der Demuxer für MPEG-Programmströme (`mpegps.rs`) und Transportströme
//! (`mpegts.rs`): der Videostrom steckt in PES-Paketen, die Bilder (Zugriffseinheiten) liegen quer
//! dazu. Hier stehen
//!
//! - [`EsMap`]/[`MappedSource`]: der Elementarstrom als „virtuelle Datei“. Die Pakettabelle (`Sample`)
//!   verweist auf Offsets im Elementarstrom, [`MappedSource`] liest sie aus den PES-Nutzdaten der echten
//!   Datei (im PS ein zusammenhängendes Stück je PES, im TS über die Transportpakete der PID);
//! - [`StartScanner`]: findet die Startcodes des Elementarstroms byteweise über PES-Grenzen hinweg;
//! - [`build_track`]: Bilder, Zeiten und Bildrate.
//!
//! **Zeitstempel (nachgebaut, soweit belegt).** libavformat gibt jedem Bild den Zeitstempel der PES, die
//! seinen Bildstartcode enthält (`ff_fetch_timestamp` im Parser `mpegvideo_parser`). Nachgebaut ist nur
//! der eindeutige Fall: jedes Bild liegt in einer PES mit PTS, und jede PES mit PTS enthält genau einen
//! Bildstartcode. Alles andere (Bilder ohne PTS, PTS ohne Bild, zwei Bilder in einer PES) rechnet ffmpeg
//! mit Heuristiken (`compute_pkt_fields`) aus und wird mit `unsupported:` abgelehnt. Dazu müssen die
//! Zeitstempel streng gleichmäßig sein (jede Differenz in Anzeigereihenfolge = Bilddauer laut
//! Sequenzkopf, ganzzahlig in 1/90000 s), weil `avg_frame_rate` sonst aus den Zeiten geschätzt wird.

use std::cell::RefCell;
use std::sync::Arc;

use filmcraft_mpeg2v::headers;

use crate::VideoError;
use crate::demux::{
    Codec, ContainerColor, DISCARD, KEY, MAX_SAMPLES, PROBED, START, Sample, Track,
};
use crate::source::{ByteSource, read_exact_at};

/// Größe der Datei, bis zu der die Kette PS/TS ohne gespeicherten Index ([`crate::index`]) annimmt: Der Zeitindex braucht einen
/// Durchlauf über die ganze Datei (jeder Aufruf, auch jeder Teil).
pub const MAX_SCAN: u64 = 256 << 20;

/// Höchstzahl PES je Videostrom (Durchlauf und Index); schützt vor Unsinn.
pub const MAX_PES: usize = 4_000_000;

/// Zeitbasis von PES-Zeitstempeln.
pub const TIME_BASE: i64 = 90_000;

/// Ein zusammenhängendes Stück des Elementarstroms: ab `virt` im Elementarstrom, in der Datei bei `file`
/// (PS: erstes Nutzdatenbyte; TS: Anfang des ersten Transportpakets der PES mit `skip` Bytes PES-Kopf).
#[derive(Debug, Clone, Copy)]
pub struct Extent {
    pub virt: u64,
    pub file: u64,
    /// Bytes PES-Kopf (`9 + Länge der Kopfdaten`) vor den Nutzdaten.
    pub skip: u32,
    /// PTS/DTS aus dem PES-Kopf ([`NO_TS`], wenn nicht vorhanden).
    pub pts: i64,
    pub dts: i64,
}

/// „Kein Zeitstempel“ in [`Extent::pts`]/[`Extent::dts`] (echte Werte haben 33 Bit).
pub const NO_TS: i64 = i64::MIN;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapKind {
    /// Nutzdaten liegen zusammenhängend ab `Extent::file`.
    Contiguous,
    /// Nutzdaten der PID `pid` in Transportpaketen: `stride` Bytes je Paket (188 oder 192), das
    /// Transportpaket beginnt `lead` Bytes hinter dem Paketanfang (0 oder 4).
    Ts { pid: u16, stride: u32, lead: u32 },
}

/// Abbildung Elementarstrom → Datei.
#[derive(Debug, Clone)]
pub struct EsMap {
    pub kind: MapKind,
    pub extents: Vec<Extent>,
    /// Länge des Elementarstroms.
    pub total: u64,
    /// Aus einem gespeicherten Index ([`crate::index`]): jede PES wird beim Lesen gegen die Datei geprüft
    /// (Startcode, Länge, Zeitstempel), Abweichung ist `index_mismatch`.
    pub verify: bool,
}

/// Transportpakete, die je Lesezugriff höchstens geholt werden.
const TS_BATCH: usize = 64;

/// Kennung für Fehler, wenn ein gespeicherter Index nicht zur Datei passt (die Pipeline macht daraus
/// `invalid:index_mismatch`).
pub const INDEX_MISMATCH: &str = "index_mismatch";

fn mismatch(what: &str) -> String {
    format!("{INDEX_MISMATCH}: {what}")
}

impl EsMap {
    fn extent_len(&self, i: usize) -> u64 {
        self.extents
            .get(i + 1)
            .map_or(self.total, |next| next.virt)
            .saturating_sub(self.extents[i].virt)
    }

    /// Kopiert Elementarstrom `[offset, offset + out.len())` (nur innerhalb eines Extents).
    fn read_extent(
        &self,
        src: &dyn ByteSource,
        i: usize,
        offset: u64,
        out: &mut [u8],
        seen: &RefCell<Vec<u64>>,
    ) -> Result<(), String> {
        let e = self.extents[i];
        let inside = offset - e.virt;
        match self.kind {
            MapKind::Contiguous => {
                if self.verify {
                    self.verify_ps(src, i, seen)?;
                }
                let mut done = 0;
                while done < out.len() {
                    let n = src.read_at(e.file + inside + done as u64, &mut out[done..])?;
                    if n == 0 {
                        return Err("Datei abgeschnitten".into());
                    }
                    done += n;
                }
                Ok(())
            }
            MapKind::Ts { pid, stride, lead } => read_ts(
                src,
                e,
                inside,
                out,
                pid,
                stride as usize,
                lead as usize,
                self.verify,
            ),
        }
    }

    /// Programmstrom, gespeicherter Index: der PES-Kopf vor den Nutzdaten von Extent `i` (einmal je
    /// Aufruf) muss zum Index passen.
    fn verify_ps(
        &self,
        src: &dyn ByteSource,
        i: usize,
        seen: &RefCell<Vec<u64>>,
    ) -> Result<(), String> {
        let (word, bit) = (i / 64, 1u64 << (i % 64));
        if seen.borrow().get(word).is_some_and(|w| w & bit != 0) {
            return Ok(());
        }
        let e = self.extents[i];
        let skip = e.skip as usize;
        let start = e
            .file
            .checked_sub(skip as u64)
            .filter(|_| skip >= 9)
            .ok_or_else(|| mismatch("PES-Kopf"))?;
        let mut head = vec![0u8; skip];
        let mut done = 0;
        while done < skip {
            let n = src.read_at(start + done as u64, &mut head[done..])?;
            if n == 0 {
                return Err(mismatch("PES-Kopf hinter dem Dateiende"));
            }
            done += n;
        }
        // PES_packet_length zählt ab Byte 6: Kopf ohne die ersten 6 Bytes plus Nutzdaten.
        let plen = (skip as u64 - 6).saturating_add(self.extent_len(i));
        check_pes_header(&head, &e, Some(plen))?;
        let mut seen = seen.borrow_mut();
        if seen.len() <= word {
            seen.resize(self.extents.len() / 64 + 1, 0);
        }
        seen[word] |= bit;
        Ok(())
    }
}

/// Prüft den PES-Kopf `h` (ab `00 00 01 <id>`, mindestens `e.skip` Bytes) gegen den Index; `plen` ist
/// die erwartete `PES_packet_length` (Programmstrom; im Transportstrom darf sie 0 sein).
fn check_pes_header(h: &[u8], e: &Extent, plen: Option<u64>) -> Result<(), String> {
    let skip = e.skip as usize;
    if skip < 9 || h.len() < skip || h[..3] != [0, 0, 1] || !(0xE0..=0xEF).contains(&h[3]) {
        return Err(mismatch("kein PES-Startcode am indizierten Offset"));
    }
    if let Some(plen) = plen
        && u64::from(h[4]) << 8 | u64::from(h[5]) != plen
    {
        return Err(mismatch("PES-Länge weicht vom Index ab"));
    }
    if h[6] >> 6 != 2 || usize::from(h[8]) != skip - 9 {
        return Err(mismatch("PES-Kopf weicht vom Index ab"));
    }
    let flags = h[7] >> 6;
    let want = match (e.pts != NO_TS, e.dts != NO_TS) {
        (false, false) => 0,
        (true, false) => 2,
        (true, true) => 3,
        (false, true) => return Err(mismatch("DTS ohne PTS im Index")),
    };
    if flags != want {
        return Err(mismatch("PES-Zeitstempel-Flags weichen vom Index ab"));
    }
    let hdr = &h[9..skip];
    if (want >= 2 && (hdr.len() < 5 || crate::mpegps::read_ts(hdr) != e.pts))
        || (want == 3 && (hdr.len() < 10 || crate::mpegps::read_ts(&hdr[5..]) != e.dts))
    {
        return Err(mismatch("PES-Zeitstempel weichen vom Index ab"));
    }
    Ok(())
}

/// Liest `out.len()` Bytes ab `inside` Bytes hinter dem PES-Kopf eines TS-Extents. Mit `verify` muss das
/// erste Paket der PID ein PES-Anfang sein, dessen Kopf zum Index passt.
#[allow(clippy::too_many_arguments)]
fn read_ts(
    src: &dyn ByteSource,
    e: Extent,
    inside: u64,
    out: &mut [u8],
    pid: u16,
    stride: usize,
    lead: usize,
    verify: bool,
) -> Result<(), String> {
    let mut to_skip = u64::from(e.skip) + inside;
    let mut filled = 0;
    let mut pos = e.file;
    let mut first = true;
    let mut buf = vec![0u8; stride * TS_BATCH];
    while filled < out.len() {
        // Nur so viele Pakete holen, wie für den Rest gebraucht werden (Nutzlast höchstens 184 Bytes, mit PCR 176; ein
        // zu knapper Wert kostet nur einen weiteren Lesezugriff).
        let need = (to_skip as usize).saturating_add(out.len() - filled) / 170 + 2;
        let batch = need.clamp(2, TS_BATCH);
        let n = src.read_at(pos, &mut buf[..stride * batch])?;
        let whole = n / stride;
        if whole == 0 {
            return Err("Transportstrom abgeschnitten".into());
        }
        for k in 0..whole {
            let p = &buf[k * stride + lead..(k + 1) * stride];
            if p[0] != 0x47 {
                return Err("Transportstrom: Sync verloren".into());
            }
            let this_pid = u16::from(p[1] & 0x1f) << 8 | u16::from(p[2]);
            if this_pid != pid {
                continue;
            }
            let start = p[1] & 0x40 != 0;
            if start && !first {
                return Err("Transportstrom: PES zu kurz".into());
            }
            let was_first = std::mem::replace(&mut first, false);
            if verify && was_first && !start {
                return Err(mismatch("kein PES-Beginn am indizierten Offset"));
            }
            let afc = (p[3] >> 4) & 3;
            if afc & 1 == 0 {
                if verify && was_first {
                    return Err(mismatch("PES-Beginn ohne Nutzlast"));
                }
                continue;
            }
            let mut at = 4;
            if afc & 2 != 0 {
                at += 1 + usize::from(p[4]);
            }
            let Some(payload) = p.get(at..) else {
                return Err("Transportstrom: Adaptationfeld".into());
            };
            if verify && was_first {
                check_pes_header(payload, &e, None)?;
            }
            let mut payload = payload;
            if to_skip > 0 {
                let s = (payload.len() as u64).min(to_skip) as usize;
                payload = &payload[s..];
                to_skip -= s as u64;
            }
            let take = payload.len().min(out.len() - filled);
            out[filled..filled + take].copy_from_slice(&payload[..take]);
            filled += take;
            if filled == out.len() {
                return Ok(());
            }
        }
        pos += (whole * stride) as u64;
    }
    Ok(())
}

/// Der Elementarstrom als Quelle für die Pakettabelle.
pub struct MappedSource<'a> {
    pub inner: &'a dyn ByteSource,
    pub map: &'a EsMap,
    /// Programmstrom mit Index: Bitmenge der Extents, deren PES-Kopf schon geprüft ist.
    seen: RefCell<Vec<u64>>,
}

impl<'a> MappedSource<'a> {
    pub fn new(inner: &'a dyn ByteSource, map: &'a EsMap) -> Self {
        Self {
            inner,
            map,
            seen: RefCell::new(Vec::new()),
        }
    }
}

impl ByteSource for MappedSource<'_> {
    fn len(&self) -> u64 {
        self.map.total
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, String> {
        let total = self.map.total;
        if offset >= total {
            return Ok(0);
        }
        let want = buf
            .len()
            .min((total - offset).min(usize::MAX as u64) as usize);
        let extents = &self.map.extents;
        let mut i = extents
            .partition_point(|e| e.virt <= offset)
            .saturating_sub(1);
        let mut pos = offset;
        let mut done = 0;
        while done < want && i < extents.len() {
            let end = extents[i].virt + self.map.extent_len(i);
            let n = (want - done).min((end.saturating_sub(pos)) as usize);
            if n > 0 {
                self.map
                    .read_extent(self.inner, i, pos, &mut buf[done..done + n], &self.seen)?;
                done += n;
                pos += n as u64;
            }
            i += 1;
        }
        Ok(done)
    }
}

/// Ein Startcode des Elementarstroms mit den folgenden Bytes (nur Bild-, Sequenz-, GOP- und
/// Erweiterungsköpfe werden gemerkt).
#[derive(Debug, Clone, Copy)]
pub struct StartEvent {
    /// Elementarstrom-Offset des ersten Bytes (`00 00 01 xx`).
    pub pos: u64,
    pub code: u8,
    pub data: [u8; 4],
}

/// Findet Startcodes byteweise über beliebig geschnittene Stücke hinweg.
#[derive(Default)]
pub struct StartScanner {
    /// Anzahl aufeinanderfolgender Nullen vor dem aktuellen Byte (höchstens 2).
    zeros: u8,
    /// Der nächste Byte ist der Startcode-Typ.
    expect_code: bool,
    /// Elementarstrom-Offset des nächsten Bytes.
    pos: u64,
    /// Erfasst gerade die Bytes hinter einem gemerkten Startcode: (Index, Zahl).
    capture: Option<(usize, u8)>,
    pub events: Vec<StartEvent>,
}

/// Höchstzahl gemerkter Startcodes (2 Mio. Bilder × 4).
const MAX_EVENTS: usize = 8_000_000;

impl StartScanner {
    pub fn position(&self) -> u64 {
        self.pos
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<(), VideoError> {
        let mut idx = 0;
        while idx < data.len() {
            if self.zeros == 0 && !self.expect_code && self.capture.is_none() {
                // Schnellpfad: Bytes über 1 können weder Startcode noch Nullfolge sein.
                let skip = data[idx..]
                    .iter()
                    .position(|&b| b <= 1)
                    .unwrap_or(data.len() - idx);
                idx += skip;
                self.pos += skip as u64;
                if idx >= data.len() {
                    break;
                }
            }
            let b = data[idx];
            idx += 1;
            if let Some((i, n)) = self.capture {
                self.events[i].data[n as usize] = b;
                self.capture = (n < 3).then_some((i, n + 1));
            }
            if self.expect_code {
                self.expect_code = false;
                if matches!(
                    b,
                    headers::PICTURE_START
                        | headers::SEQUENCE_HEADER
                        | headers::GROUP_START
                        | headers::EXTENSION
                ) {
                    if self.events.len() >= MAX_EVENTS {
                        return Err(VideoError::unsupported("too_many_packets", ""));
                    }
                    self.events.push(StartEvent {
                        pos: self.pos - 3,
                        code: b,
                        data: [0; 4],
                    });
                    self.capture = Some((self.events.len() - 1, 0));
                }
                self.zeros = 0;
            } else if b == 0 {
                self.zeros = (self.zeros + 1).min(2);
            } else {
                if b == 1 && self.zeros >= 2 {
                    self.expect_code = true;
                }
                self.zeros = 0;
            }
            self.pos += 1;
        }
        Ok(())
    }
}

/// Ein Bild des Elementarstroms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Au {
    /// Anfang der Zugriffseinheit (erster Sequenz-/GOP-/Bildkopf davor).
    pub start: u64,
    /// Offset des Bildstartcodes (`00 00 01 00`).
    pub picture: u64,
    pub intra: bool,
    /// Bildtyp (1 I, 2 P, 3 B, 4 D).
    pub coding_type: u8,
    /// GOP-Kopf vor dem Bild: `closed_gop` oder `broken_link`.
    pub gop_closed: Option<bool>,
}

/// Zerlegt die Startcodes in Zugriffseinheiten. Nur Vollbilder (`picture_structure` 3, mit
/// `picture_coding_extension`): bei Halbbildern ist nicht belegt, wie der Parser von ffmpeg Zeiten
/// verteilt.
pub fn access_units(events: &[StartEvent]) -> Result<Vec<Au>, VideoError> {
    let mut out: Vec<Au> = Vec::new();
    let mut header: Option<u64> = None;
    let mut gop: Option<bool> = None;
    for (k, ev) in events.iter().enumerate() {
        match ev.code {
            headers::SEQUENCE_HEADER => {
                header.get_or_insert(ev.pos);
            }
            headers::GROUP_START => {
                header.get_or_insert(ev.pos);
                // time_code (25 Bit), closed_gop, broken_link
                gop = Some(ev.data[3] & 0x60 != 0);
            }
            headers::PICTURE_START => {
                let coding_type = (ev.data[1] >> 3) & 7;
                if !(1..=4).contains(&coding_type) {
                    return Err(VideoError::invalid("MPEG-2: ungültiger Bildtyp"));
                }
                // Die Erweiterung gehört zu diesem Bild, solange kein neues Bild kommt.
                let structure = events[k + 1..]
                    .iter()
                    .take_while(|e| e.code != headers::PICTURE_START)
                    .find(|e| e.code == headers::EXTENSION && e.data[0] >> 4 == 8)
                    .map(|e| e.data[2] & 3);
                match structure {
                    Some(3) => {}
                    Some(_) => return Err(VideoError::unsupported("mpeg2_field_pictures", "")),
                    None => {
                        return Err(VideoError::unsupported("codec", "MPEG-1-Video"));
                    }
                }
                out.push(Au {
                    start: header.take().unwrap_or(ev.pos),
                    picture: ev.pos,
                    intra: matches!(coding_type, 1 | 4),
                    coding_type,
                    gop_closed: gop.take(),
                });
                if out.len() as u64 > MAX_SAMPLES {
                    return Err(VideoError::unsupported("too_many_packets", ""));
                }
            }
            _ => {}
        }
    }
    if out.is_empty() {
        return Err(VideoError::invalid("MPEG-2: keine Bilder"));
    }
    if out[0].start != 0 {
        return Err(VideoError::unsupported(
            "es_start",
            "der Strom beginnt nicht mit einem Sequenz-/GOP-/Bildkopf",
        ));
    }
    Ok(out)
}

/// Ergebnis des Durchlaufs über die Datei: alles, was der Zeitindex aus der Datei braucht. Daraus
/// entsteht die Pakettabelle ([`track_from_scan`], reine Rechnung ohne Dateizugriff); dasselbe
/// speichert der Index ([`crate::index`]).
#[derive(Debug, Clone)]
pub struct Scan {
    pub container: &'static str,
    /// Abbildung Elementarstrom → Datei; `extents` tragen PTS/DTS jeder PES.
    pub map: EsMap,
    /// Bilder (Zugriffseinheiten) in Dekodierreihenfolge.
    pub aus: Vec<Au>,
    /// Bildrate aus dem ersten Sequenzkopf (H.264: ohne Bedeutung, die Rate folgt aus den Zeitstempeln).
    pub rate: (i64, i64),
    pub codec: Codec,
}

/// Aus den Rohdaten des Durchlaufs (Extents mit Zeiten, Startcodes) die Bilder und die Bildrate.
pub fn scan(
    src: &dyn ByteSource,
    container: &'static str,
    map: EsMap,
    events: &[StartEvent],
) -> Result<Scan, VideoError> {
    let aus = access_units(events)?;
    let total = map.total;
    // Bildrate aus dem ersten Sequenzkopf.
    let mapped = MappedSource::new(src, &map);
    let head_len = aus.get(1).map_or(total, |n| n.start).min(4096) as usize;
    let mut head = vec![0u8; head_len];
    read_exact_at(&mapped, 0, &mut head)?;
    let info = filmcraft_mpeg2v::probe(&head)
        .ok_or_else(|| VideoError::invalid("MPEG-2: kein Sequenzkopf im ersten Paket"))?;
    let (num, den) = info
        .frame_rate
        .map(|(n, d)| (i64::from(n), i64::from(d)))
        .filter(|&(n, d)| n > 0 && d > 0)
        .ok_or_else(|| VideoError::unsupported("no_frame_rate", "keine Bildrate"))?;
    drop(mapped);
    Ok(Scan {
        container,
        map,
        aus,
        rate: (num, den),
        codec: Codec::Mpeg2,
    })
}

/// Baut die Spur aus Extents, PES-Zeiten und den Startcodes des Elementarstroms.
pub fn build_track(
    src: &dyn ByteSource,
    container: &'static str,
    map: EsMap,
    events: &[StartEvent],
) -> Result<Track, VideoError> {
    Ok(track_from_scan(scan(src, container, map, events)?, None)?.0)
}

/// Pakettabelle aus dem Ergebnis des Durchlaufs (kein Dateizugriff). `starts`: aus einem Index, je Bild,
/// ob es ein Startpunkt für Teile ist (Sequenzkopf und I-Bild, siehe `mpeg2::is_start_point`); dann sind
/// auch die am Anfang verworfenen B-Bilder (`DISCARD`) in den Flags und die Spur ist `resolved`.
pub fn track_from_scan(
    scan: Scan,
    starts: Option<&[bool]>,
) -> Result<(Track, Vec<Au>), VideoError> {
    if scan.codec == Codec::H264AnnexB {
        return crate::h264es::track_from_scan(scan, starts);
    }
    let Scan {
        container,
        map,
        aus,
        rate: (num, den),
        codec: _,
    } = scan;
    let total = map.total;
    let pes = &map.extents;
    // Nur ein Raster aus ganzen Ticks (siehe Moduldoku).
    let step = TIME_BASE * den;
    if step % num != 0 {
        return Err(VideoError::unsupported(
            "irregular_timestamps",
            &format!("Bilddauer {num}/{den} s ist kein Vielfaches von 1/90000 s"),
        ));
    }
    let step = step / num;

    // Anzeigenummer `d` je Bild (Reihenfolge, die der Dekoder ausgibt) und die am Anfang verworfenen
    // B-Bilder: dieselbe Regel wie `Order` in `mpeg2.rs`.
    let (mut have_fwd, mut have_bwd, mut closed) = (false, false, false);
    let mut held: Option<usize> = None;
    let mut next_display = 0i64;
    let mut display: Vec<Option<i64>> = vec![None; aus.len()];
    for (k, au) in aus.iter().enumerate() {
        if let Some(c) = au.gop_closed {
            closed = c;
        }
        if au.coding_type == 3 {
            if have_bwd && (have_fwd || closed) {
                display[k] = Some(next_display);
                next_display += 1;
            }
        } else {
            if let Some(prev) = held.take() {
                display[prev] = Some(next_display);
                next_display += 1;
                have_fwd = true;
            }
            held = Some(k);
            have_bwd = true;
        }
    }
    if let Some(prev) = held {
        display[prev] = Some(next_display);
    }

    // Zeit je Bild: libavformat gibt dem Bild am Bildstartcode `q` den Zeitstempel der PES, die vor oder bei
    // `q` beginnt und noch nicht vergeben ist (`ff_fetch_timestamp`, jede PES nur einmal). Nachgebaut
    // ist der eindeutige Fall: höchstens eine solche PES, und sie liegt höchstens eine PES vor der, die
    // `q` enthält (der Parser merkt sich nur die letzten 4 PES). Mehrere offene PES, eine PES mit
    // Zeitstempel hinter dem letzten Bild und DTS nach PTS werden abgelehnt.
    let timestamped: Vec<usize> = (0..pes.len()).filter(|&i| pes[i].pts != NO_TS).collect();
    let mut next_ts = 0usize;
    let mut explicit: Vec<Option<i64>> = Vec::with_capacity(aus.len());
    for au in &aus {
        let owner = pes
            .partition_point(|p| p.virt <= au.picture)
            .checked_sub(1)
            .ok_or_else(|| VideoError::invalid("Bild vor der ersten PES"))?;
        let open = timestamped[next_ts..]
            .iter()
            .take_while(|&&i| i <= owner)
            .count();
        match open {
            0 => explicit.push(None),
            1 => {
                let i = timestamped[next_ts];
                next_ts += 1;
                if owner - i > 1 {
                    return Err(VideoError::unsupported(
                        "pes_timestamps",
                        "Zeitstempel weit vor dem Bildstartcode",
                    ));
                }
                let p = pes[i];
                if p.dts != NO_TS && p.dts > p.pts {
                    return Err(VideoError::unsupported("pes_timestamps", "DTS nach PTS"));
                }
                explicit.push(Some(p.pts));
            }
            _ => {
                return Err(VideoError::unsupported(
                    "pes_timestamps",
                    "mehrere Zeitstempel vor einem Bild",
                ));
            }
        }
    }
    if next_ts != timestamped.len() {
        return Err(VideoError::unsupported(
            "pes_timestamps",
            "Zeitstempel hinter dem letzten Bild",
        ));
    }
    // Alle ausdrücklichen Zeitstempel müssen auf einem Raster aus der Bilddauer liegen (Anzeigenummer ·
    // Dauer); die übrigen Bilder bekommen die Rasterzeit, die ffmpeg für sie berechnet (gemessen,
    // siehe `docs/wasm-video.md`). Das erste Bild braucht einen eigenen Zeitstempel.
    if explicit[0].is_none() {
        return Err(VideoError::unsupported(
            "pes_timestamps",
            "erstes Bild ohne Zeitstempel",
        ));
    }
    let mut origin: Option<i64> = None;
    for (k, e) in explicit.iter().enumerate() {
        let (Some(pts), Some(d)) = (e, display[k]) else {
            continue;
        };
        let o = pts - d * step;
        if *origin.get_or_insert(o) != o {
            return Err(VideoError::unsupported(
                "irregular_timestamps",
                "Zeitstempel nicht gleichmäßig im Bildabstand",
            ));
        }
    }
    let origin =
        origin.ok_or_else(|| VideoError::unsupported("pes_timestamps", "kein Zeitstempel"))?;
    let dropped = display.iter().filter(|d| d.is_none()).count() as i64;
    let mut dropped_seen = 0i64;
    let mut samples = Vec::with_capacity(aus.len());
    for (k, au) in aus.iter().enumerate() {
        let pts = match display[k] {
            Some(d) => origin + d * step,
            None => {
                dropped_seen += 1;
                origin - (dropped - dropped_seen + 1) * step
            }
        };
        let end = aus.get(k + 1).map_or(total, |n| n.start);
        let mut flags = if au.intra { KEY } else { 0 };
        if starts.is_some() {
            if display[k].is_none() {
                flags |= DISCARD;
            }
            if au.intra {
                flags |= PROBED;
                if starts.is_some_and(|s| s.get(k) == Some(&true)) {
                    flags |= START;
                }
            }
        }
        samples.push(Sample {
            offset: au.start,
            size: u32::try_from(end - au.start)
                .map_err(|_| VideoError::invalid("MPEG-2: Zugriffseinheit zu groß"))?,
            pts,
            flags,
        });
    }
    // ffmpeg-CLI: `ts_offset` = -Startzeit des gewählten Stroms (MPEG-PS/TS gelten als unstetig, die Startzeit
    // der Datei zählt nur die gewählten Streams), über Mikrosekunden gerundet.
    let shift = start_shift(samples[0].pts)?;
    let track = Track {
        container,
        codec: Codec::Mpeg2,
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
        resolved: starts.is_some(),
    };
    Ok((track, aus))
}

/// ffmpeg-CLI: `ts_offset` = -Startzeit des gewählten Stroms (MPEG-PS/TS gelten als unstetig, die Startzeit
/// der Datei zählt nur die gewählten Streams), über Mikrosekunden gerundet; `start` in Ticks von 1/90000 s.
pub fn start_shift(start: i64) -> Result<i64, VideoError> {
    let micros = crate::demux::av_rescale(start, 1_000_000, TIME_BASE)
        .ok_or_else(|| VideoError::invalid("Startzeit"))?;
    Ok(-crate::demux::av_rescale(micros, TIME_BASE, 1_000_000)
        .ok_or_else(|| VideoError::invalid("Startzeit"))?)
}
