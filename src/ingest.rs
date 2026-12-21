//! Frames, Zeiten und PDQ-Hashes aus einer Videodatei, mit der reinen Rust-Kette `oxiframe-video`
//! (kein `ffmpeg`, kein `ffprobe`, auch nicht als Rückfall).
//!
//! Die Kette demuxt, dekodiert, skaliert (ffmpegs Lanczos bitgleich nachgebaut) und hasht; hier wird nur die
//! Datei geöffnet, der Lauf einkernig (`Mode::Full`) oder in parallelen Teilen (`Decode`, Modul `parts`) gestartet
//! und der Fehler benannt. Was die Kette ablehnt (`unsupported:<grund>`), ist nicht hashbar und endet mit
//! [`VideoRejected`]. Der alte
//! ffmpeg-Pfad lebt unverändert im Dev-Crate `crates/oxiframe-ffmpeg-ref`.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use image::RgbImage;
use oxiframe_core::hash::FrameHash;
use oxiframe_video::{
    FileSource, Mode, Options, Stats, VideoError, demux, hash_track_scaled,
    hash_track_with_frames_scaled,
};

/// Wie Frames aus dem Video gewählt und skaliert werden (Metas vPDQ als Vorbild).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sampling {
    /// Abstand der gehashten Frames in Sekunden; 0 = jeder Frame.
    pub seconds_per_hash: f64,
    /// Vor dem Hashen auf Breite x Höhe skalieren; `None` = Originalgröße.
    pub downsample: Option<(u32, u32)>,
}

impl Default for Sampling {
    fn default() -> Self {
        Self {
            seconds_per_hash: 1.0,
            downsample: None,
        }
    }
}

/// Kürzester Film (Pakete im Videostrom), der in Teilen läuft; kürzere Filme laufen einkernig.
pub const MIN_PACKETS_FOR_PARTS: usize = 600;
/// Obergrenze der Standard-Threadzahl.
pub const MAX_DEFAULT_THREADS: usize = 8;
/// Obergrenze bei Bildern über 1920x1080, solange die Zahl nicht ausdrücklich gesetzt ist (Speicher je Thread).
pub const MAX_THREADS_LARGE_FRAMES: usize = 4;

/// Wie dekodiert wird.
///
/// `threads == 1`: ein einkerniger Lauf über die ganze Datei. Mehr Threads: Der Film läuft in `4 * threads`
/// Teilen (`Options::part`, Modus `SkipNonRef`) auf `threads` Arbeitern, die Teile werden nach Teilnummer
/// zusammengesetzt; das Ergebnis ist byte-gleich zum einkernigen Lauf. Kurze Filme (unter
/// [`MIN_PACKETS_FOR_PARTS`] Paketen) laufen einkernig; ein Film mit nur einem IDR ergibt nur einen nicht
/// leeren Teil und läuft damit im Wesentlichen auf einem Kern. Scheitert ein Teil (Ablehnung, Fehler, Panik),
/// werden alle Teile verworfen und ein einkerniger Voll-Lauf entscheidet; Lesefehler (`io:`) werden nicht
/// wiederholt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decode {
    pub threads: usize,
    /// Bei Bildern über 1920x1080 höchstens [`MAX_THREADS_LARGE_FRAMES`] Threads (Standardwahl, nicht bei
    /// ausdrücklich gesetzter Zahl).
    pub cap_large_frames: bool,
    /// Filme mit weniger Paketen laufen einkernig (Standard [`MIN_PACKETS_FOR_PARTS`]; die CLI liest die
    /// versteckte Umgebungsvariable `OXIFRAME_MIN_PACKETS_FOR_PARTS`, damit Tests kurze Clips in Teilen laufen lassen).
    pub min_packets: usize,
}

impl Default for Decode {
    /// Einkernig (für Bibliotheksaufrufer, Auswertung und Tests).
    fn default() -> Self {
        Self::fixed(1)
    }
}

impl Decode {
    /// Genau `threads` Threads (mindestens 1 nötig), keine Begrenzung nach Bildgröße.
    pub fn fixed(threads: usize) -> Self {
        Self {
            threads,
            cap_large_frames: false,
            min_packets: MIN_PACKETS_FOR_PARTS,
        }
    }

    /// Wahl wie in der CLI: eine ausdrücklich gesetzte Zahl gilt unverändert, sonst
    /// `min(verfügbare Kerne, 8)`, bei Bildern über 1920x1080 höchstens 4.
    pub fn choose(explicit: Option<usize>, available: usize) -> Self {
        let mut decode = match explicit {
            Some(n) => Self::fixed(n),
            None => Self {
                cap_large_frames: true,
                ..Self::fixed(available.clamp(1, MAX_DEFAULT_THREADS))
            },
        };
        if let Some(n) = std::env::var("OXIFRAME_MIN_PACKETS_FOR_PARTS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
        {
            decode.min_packets = n;
        }
        decode
    }

    /// [`Decode::choose`] mit der Zahl der Kerne dieses Rechners.
    pub fn auto(explicit: Option<usize>) -> Self {
        Self::choose(
            explicit,
            std::thread::available_parallelism().map_or(1, |n| n.get()),
        )
    }

    /// Threads für einen Film mit der Bildgröße `dims` (laut Container; unbekannt = nicht begrenzt).
    pub fn effective_threads(&self, dims: Option<(u32, u32)>) -> usize {
        let large = dims.is_some_and(|(w, h)| u64::from(w) * u64::from(h) > 1920 * 1080);
        if self.cap_large_frames && large {
            self.threads.min(MAX_THREADS_LARGE_FRAMES)
        } else {
            self.threads
        }
    }
}

/// Höchstzahl gleichzeitig bearbeiteter Videos bei `index build` und `embed-index build`.
pub const MAX_VIDEO_WORKERS: usize = 4;

/// Zahl der gleichzeitig bearbeiteten Videos bei `videos` Videos: eine Thread-Zahl von 1 (ausdrücklich oder ein
/// Kern) und ein einzelnes Video bleiben seriell; sonst `threads / 2` (jedes Video behält mindestens 2 Threads:
/// mit einem Thread liefe es im Voll-Modus und rechnete mehr), höchstens [`MAX_VIDEO_WORKERS`]; mit der versteckten
/// Umgebungsvariable `OXIFRAME_VIDEO_WORKERS` (Tests, Messung) überschreibbar. Die Zahl ändert nur die Zeit, nie
/// das Ergebnis (siehe [`for_each_video`]).
pub fn video_workers(decode: Decode, videos: usize) -> usize {
    if decode.threads <= 1 || videos <= 1 {
        return 1;
    }
    let wanted = std::env::var("OXIFRAME_VIDEO_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or((decode.threads / 2).clamp(1, MAX_VIDEO_WORKERS));
    wanted.clamp(1, videos)
}

impl Decode {
    /// Die Threads auf `workers` gleichzeitig laufende Videos verteilen (aufgerundet, mindestens 1), damit die
    /// Gesamtzahl der Arbeiter etwa gleich bleibt.
    pub fn shared_by(self, workers: usize) -> Self {
        Self {
            threads: self.threads.div_ceil(workers.max(1)).max(1),
            ..self
        }
    }
}

/// Weckt bei einer Panik alle wartenden Arbeiter (sie warten sonst für immer auf einen Verbraucher, der nicht mehr kommt).
struct WakeOnPanic<'a>(&'a std::sync::Mutex<usize>, &'a std::sync::Condvar);

impl Drop for WakeOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = usize::MAX / 2;
            self.1.notify_all();
        }
    }
}

/// Rechnet `work` für jedes Element von `items` auf `workers` Threads und gibt die Ergebnisse **in der Reihenfolge
/// von `items`** an `consume` (im Aufruferthread, mit dem Index). `consume` sieht also dieselbe Folge wie in einer
/// einfachen Schleife; nur `work` läuft gleichzeitig. Bei `workers <= 1` ist es genau diese Schleife. Die Arbeiter
/// laufen höchstens `2 * workers` Elemente dem Verbraucher voraus (begrenzt den Speicher).
pub fn for_each_video<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    work: impl Fn(&T) -> R + Sync,
    mut consume: impl FnMut(usize, R),
) {
    if workers <= 1 || items.len() <= 1 {
        for (i, item) in items.iter().enumerate() {
            consume(i, work(item));
        }
        return;
    }
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::channel;
    use std::sync::{Condvar, Mutex};
    let next = AtomicUsize::new(0);
    let consumed = Mutex::new(0usize);
    let wake = Condvar::new();
    let window = 2 * workers;
    std::thread::scope(|scope| {
        let (tx, rx) = channel::<(usize, R)>();
        for _ in 0..workers.min(items.len()) {
            let tx = tx.clone();
            let (next, consumed, wake, work) = (&next, &consumed, &wake, &work);
            scope.spawn(move || {
                let _guard = WakeOnPanic(consumed, wake);
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if i >= items.len() {
                        break;
                    }
                    {
                        let mut done = consumed.lock().unwrap_or_else(|e| e.into_inner());
                        while i >= *done + window {
                            done = wake.wait(done).unwrap_or_else(|e| e.into_inner());
                        }
                    }
                    if tx.send((i, work(&items[i]))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let _guard = WakeOnPanic(&consumed, &wake);
        let mut buffered: Vec<Option<R>> = (0..items.len()).map(|_| None).collect();
        let mut upcoming = 0;
        for (i, result) in rx.iter() {
            buffered[i] = Some(result);
            while upcoming < items.len() {
                let Some(ready) = buffered[upcoming].take() else {
                    break;
                };
                consume(upcoming, ready);
                upcoming += 1;
                {
                    // `max`: ein Abbruchstand (siehe `WakeOnPanic`) bleibt bestehen.
                    let mut done = consumed.lock().unwrap_or_else(|e| e.into_inner());
                    *done = (*done).max(upcoming);
                }
                wake.notify_all();
            }
        }
    });
}

/// Ein dekodierter Frame mit seiner Nummer im Originalvideo.
pub struct Frame {
    pub number: u64,
    pub image: RgbImage,
}

/// Ergebnis eines Laufs.
pub struct Ingested {
    /// Zeit in Sekunden je gewähltem Frame (Frame 0 = 0), in der Reihenfolge der Aufrufe von `on_frame`.
    pub times: Vec<f64>,
    /// PDQ-Hash, Qualität, Nummer und Zeit je gewähltem Frame (bei `downsample` auf dem skalierten Bild).
    pub hashes: Vec<FrameHash>,
    pub stats: Stats,
}

/// Art der Ablehnung (Präfix des Grundes in der Meldung).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectKind {
    /// Gültige Datei, die die Kette nicht bitgleich verarbeiten kann (Exit-Code 3).
    Unsupported,
    /// Datei defekt oder abgeschnitten.
    Invalid,
    /// Der Strom ließ sich nicht dekodieren (auch eine Panik in der Kette).
    Decode,
    /// Lesefehler der Datei.
    Io,
}

impl RejectKind {
    fn tag(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Invalid => "invalid",
            Self::Decode => "decode",
            Self::Io => "io",
        }
    }
}

/// Fehler, wenn die Kette ein Video nicht verarbeitet. Der Grund steht wörtlich im Text
/// (`<art>:<grund>`), damit man danach suchen und zählen kann.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoRejected {
    pub path: PathBuf,
    pub kind: RejectKind,
    pub reason: String,
    pub detail: String,
}

impl VideoRejected {
    fn new(path: &Path, error: VideoError) -> Self {
        let (kind, reason, detail) = match error {
            VideoError::Unsupported(reason, detail) => (RejectKind::Unsupported, reason, detail),
            VideoError::Invalid(m) => (RejectKind::Invalid, m, String::new()),
            VideoError::Io(m) => (RejectKind::Io, m, String::new()),
            VideoError::Decode(m) => (RejectKind::Decode, m, String::new()),
        };
        Self {
            path: path.to_owned(),
            kind,
            reason,
            detail,
        }
    }

    /// `<art>:<grund>`, z. B. `unsupported:codec` (für Zusammenfassungen).
    pub fn code(&self) -> String {
        format!("{}:{}", self.kind.tag(), self.reason)
    }
}

impl fmt::Display for VideoRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lead = match self.kind {
            RejectKind::Unsupported => "Video nicht unterstützt",
            RejectKind::Invalid => "Video defekt oder abgeschnitten",
            RejectKind::Decode => "Dekodierfehler",
            RejectKind::Io => "Lesefehler",
        };
        write!(f, "{lead}: {}: {}", self.path.display(), self.code())?;
        if !self.detail.is_empty() {
            write!(f, " ({})", self.detail)?;
        }
        Ok(())
    }
}

impl std::error::Error for VideoRejected {}

/// Der Grund (`<art>:<grund>`), wenn `error` eine [`VideoRejected`] enthält.
pub fn reject_code(error: &anyhow::Error) -> Option<String> {
    error
        .downcast_ref::<VideoRejected>()
        .map(VideoRejected::code)
}

/// Ein einkerniger Lauf der Kette über die ganze Datei (`Mode::Full`, kein `part`), auf bereits geöffneter
/// Quelle und Pakettabelle.
fn run_full(
    src: &FileSource,
    track: &demux::Track,
    sampling: Sampling,
    on_frame: Option<&mut dyn FnMut(Frame)>,
) -> Result<oxiframe_video::Report, VideoError> {
    let options = Options {
        seconds_per_hash: sampling.seconds_per_hash,
        mode: Mode::Full,
        part: None,
    };
    match on_frame {
        None => hash_track_scaled(src, track, &options, sampling.downsample),
        Some(on_frame) => hash_track_with_frames_scaled(
            src,
            track,
            &options,
            sampling.downsample,
            &mut |number, w, h, rgb| {
                if let Some(image) = RgbImage::from_raw(w, h, rgb.to_vec()) {
                    on_frame(Frame { number, image });
                }
            },
        ),
    }
}

/// Eine Zeile auf stderr, nur mit gesetzter Umgebungsvariable `OXIFRAME_VERBOSE` (kein Rauschen im Normalbetrieb).
fn verbose(message: impl FnOnce() -> String) {
    if std::env::var_os("OXIFRAME_VERBOSE").is_some() {
        eprintln!("oxiframe: {}", message());
    }
}

/// Ein Lauf der Kette über die ganze Datei: einkernig oder in parallelen Teilen (siehe [`Decode`]).
fn run_chain(
    path: &Path,
    sampling: Sampling,
    decode: Decode,
    on_frame: Option<&mut dyn FnMut(Frame)>,
) -> Result<oxiframe_video::Report, VideoError> {
    let src = FileSource::open(path)?;
    // Keine Größengrenze: nativ ist der Durchlauf über PS/TS bezahlbar (die 256-MiB-Grenze schützt nur WASM).
    let track = demux::open_with(&src, u64::MAX)?;
    let threads = decode.effective_threads(track.dims);
    if threads <= 1 {
        return run_full(&src, &track, sampling, on_frame);
    }
    if track.samples.len() < decode.min_packets {
        verbose(|| {
            format!(
                "{}: einkernig (kurzer Film, {} Pakete)",
                path.display(),
                track.samples.len()
            )
        });
        return run_full(&src, &track, sampling, on_frame);
    }
    parts::run(path, &src, &track, sampling, threads, on_frame, None)
}

/// Der Lauf in parallelen Teilen (Abschnitt 2.4 des Plans) mit Rückfall auf den einkernigen Voll-Lauf.
mod parts {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::panic::resume_unwind;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
    use std::sync::{Condvar, Mutex};

    use super::*;

    /// Teile je Thread (mehr Teile als Threads gleichen die ungleiche Teilgröße aus).
    const PARTS_PER_THREAD: u32 = 4;
    /// Bilder, die je laufendem Teil im Kanal liegen dürfen.
    const IMAGES_PER_PART: usize = 2;

    /// Ein RGB-Bild eines Teils: Nummer, Breite, Höhe, Bytes.
    type Image = (u64, u32, u32, Vec<u8>);

    /// Ergebnis eines Teils.
    enum Outcome {
        Done(oxiframe_video::Report),
        Failed(VideoError),
        /// Der Teil wurde nicht (zu Ende) gerechnet, weil ein anderer Teil schon gescheitert war.
        Skipped,
    }

    /// Nutzlast der Panik, mit der ein Teil sich nach einem Fehler anderswo abbricht (ohne Meldung der Panik).
    struct Aborted;

    struct Shared {
        next: AtomicU32,
        failed: AtomicBool,
        /// Zahl der Teile, die der Hauptthread schon vollständig weitergegeben hat (nur mit Bildern).
        consumed: Mutex<u32>,
        wake: Condvar,
    }

    impl Shared {
        fn fail(&self) {
            self.failed.store(true, Ordering::SeqCst);
            // Unter dem Schloss benachrichtigen, damit kein wartender Arbeiter die Nachricht verpasst.
            let _g = self.consumed.lock().unwrap_or_else(|e| e.into_inner());
            self.wake.notify_all();
        }

        fn is_failed(&self) -> bool {
            self.failed.load(Ordering::SeqCst)
        }
    }

    /// Setzt bei einer Panik des Hauptthreads (z. B. in `on_frame`) das Fehler-Flag, damit die Arbeiter enden.
    struct PanicGuard<'a>(&'a Shared, bool);

    impl Drop for PanicGuard<'_> {
        fn drop(&mut self) {
            if self.1 {
                self.0.fail();
            }
        }
    }

    fn checksum(n: u64, w: u32, h: u32, rgb: &[u8]) -> u64 {
        let mut hasher = DefaultHasher::new();
        (n, w, h).hash(&mut hasher);
        rgb.hash(&mut hasher);
        hasher.finish()
    }

    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `inject_failure`: nur für Tests, lässt den Teil mit dieser Nummer nach seinem Lauf scheitern.
    pub(super) fn run(
        path: &Path,
        src: &FileSource,
        track: &demux::Track,
        sampling: Sampling,
        threads: usize,
        mut on_frame: Option<&mut dyn FnMut(Frame)>,
        inject_failure: Option<u32>,
    ) -> Result<oxiframe_video::Report, VideoError> {
        let parts = PARTS_PER_THREAD * threads as u32;
        let with_images = on_frame.is_some();
        verbose(|| format!("{}: {threads} Threads, {parts} Teile", path.display()));
        let shared = Shared {
            next: AtomicU32::new(0),
            failed: AtomicBool::new(false),
            consumed: Mutex::new(0),
            wake: Condvar::new(),
        };
        let results: Vec<Mutex<Option<Outcome>>> = (0..parts).map(|_| Mutex::new(None)).collect();
        let mut senders: Vec<Mutex<Option<SyncSender<Image>>>> = Vec::new();
        let mut receivers: Vec<Receiver<Image>> = Vec::new();
        if with_images {
            for _ in 0..parts {
                let (tx, rx) = sync_channel(IMAGES_PER_PART);
                senders.push(Mutex::new(Some(tx)));
                receivers.push(rx);
            }
        }
        // Prüfsummen der schon an `on_frame` gegebenen Bilder (für den Rückfall).
        let mut delivered: Vec<(u64, u64)> = Vec::new();
        // So weit darf ein Teil dem Hauptthread voraus sein (nur mit Bildern, begrenzt den Speicher).
        let window = 2 * threads as u32;

        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    // Jeder Arbeiter liest über eine eigene Quelle (`ByteSource` ist nicht `Sync`).
                    let own = FileSource::open(path);
                    loop {
                        let k = shared.next.fetch_add(1, Ordering::SeqCst);
                        if k >= parts {
                            break;
                        }
                        let sender = if with_images {
                            lock(&senders[k as usize]).take()
                        } else {
                            None
                        };
                        if with_images {
                            let mut g = lock(&shared.consumed);
                            while !shared.is_failed() && k >= *g + window {
                                g = shared.wake.wait(g).unwrap_or_else(|e| e.into_inner());
                            }
                        }
                        let outcome = match &own {
                            _ if shared.is_failed() => Outcome::Skipped,
                            Err(e) => Outcome::Failed(e.clone()),
                            Ok(own) => {
                                match run_part(own, track, sampling, k, parts, &shared, &sender) {
                                    Outcome::Done(_) if inject_failure == Some(k) => {
                                        Outcome::Failed(VideoError::Decode("injected".to_owned()))
                                    }
                                    other => other,
                                }
                            }
                        };
                        if !matches!(outcome, Outcome::Done(_)) {
                            shared.fail();
                        }
                        // Erst das Ergebnis, dann das Ende des Kanals: der Hauptthread liest nach dem Ende.
                        *lock(&results[k as usize]) = Some(outcome);
                        drop(sender);
                    }
                });
            }
            if let Some(on_frame) = on_frame.as_mut() {
                let mut guard = PanicGuard(&shared, true);
                for (k, rx) in receivers.drain(..).enumerate() {
                    for (number, w, h, rgb) in rx.iter() {
                        if shared.is_failed() {
                            break;
                        }
                        delivered.push((number, checksum(number, w, h, &rgb)));
                        if let Some(image) = RgbImage::from_raw(w, h, rgb) {
                            on_frame(Frame { number, image });
                        }
                    }
                    drop(rx);
                    let good = matches!(*lock(&results[k]), Some(Outcome::Done(_)));
                    if !good || shared.is_failed() {
                        shared.fail();
                        break;
                    }
                    *lock(&shared.consumed) = k as u32 + 1;
                    shared.wake.notify_all();
                }
                guard.1 = false;
                // Beim Abbruch bleiben ungelesene Empfänger übrig: freigeben, damit blockierte Sender enden.
                receivers.clear();
            }
        });

        let outcomes: Vec<Option<Outcome>> = results
            .into_iter()
            .map(|m| m.into_inner().ok().flatten())
            .collect();
        // Lesefehler werden nicht wiederholt.
        for outcome in &outcomes {
            if let Some(Outcome::Failed(e @ VideoError::Io(_))) = outcome {
                return Err(e.clone());
            }
        }
        let reason = match assemble(outcomes, &delivered, with_images) {
            Ok(report) => return Ok(report),
            Err(reason) => reason,
        };
        verbose(|| {
            format!(
                "{}: parallele Teile verworfen ({reason}), einkerniger Voll-Lauf",
                path.display()
            )
        });
        fallback(src, track, sampling, delivered, on_frame)
    }

    /// Rechnet einen Teil; ein Abbruch wegen eines Fehlers anderswo ist `Skipped`.
    fn run_part(
        src: &FileSource,
        track: &demux::Track,
        sampling: Sampling,
        k: u32,
        parts: u32,
        shared: &Shared,
        sender: &Option<SyncSender<Image>>,
    ) -> Outcome {
        let options = Options {
            seconds_per_hash: sampling.seconds_per_hash,
            mode: Mode::SkipNonRef,
            part: Some((k, parts)),
        };
        let run = catch_unwind(AssertUnwindSafe(|| match sender {
            None => hash_track_scaled(src, track, &options, sampling.downsample),
            Some(tx) => hash_track_with_frames_scaled(
                src,
                track,
                &options,
                sampling.downsample,
                &mut |n, w, h, rgb| {
                    // Der Empfänger hat aufgegeben oder ein Teil ist gescheitert: den Teil abbrechen.
                    if shared.is_failed() || tx.send((n, w, h, rgb.to_vec())).is_err() {
                        resume_unwind(Box::new(Aborted));
                    }
                },
            ),
        }));
        match run {
            Ok(Ok(report)) => Outcome::Done(report),
            Ok(Err(e)) => Outcome::Failed(e),
            Err(payload) if payload.is::<Aborted>() => Outcome::Skipped,
            Err(_) => Outcome::Failed(VideoError::Decode("panic".to_owned())),
        }
    }

    /// Setzt die Teile nach Teilnummer zusammen und prüft sie. `Err(Grund)`: verwerfen und zurückfallen.
    fn assemble(
        outcomes: Vec<Option<Outcome>>,
        delivered: &[(u64, u64)],
        with_images: bool,
    ) -> Result<oxiframe_video::Report, String> {
        let mut reports = Vec::with_capacity(outcomes.len());
        for (k, outcome) in outcomes.into_iter().enumerate() {
            match outcome {
                Some(Outcome::Done(report)) => reports.push(report),
                Some(Outcome::Failed(e)) => return Err(format!("Teil {k}: {e}")),
                Some(Outcome::Skipped) | None => return Err(format!("Teil {k} nicht gerechnet")),
            }
        }
        let first = reports.first().ok_or("keine Teile")?;
        // Bildrate, Abstand, Paketzahl und Zeitwarnung sind in allen Teilen gleich.
        let same = |a: &Stats, b: &Stats| {
            a.every == b.every
                && a.frame_rate.to_bits() == b.frame_rate.to_bits()
                && a.packets == b.packets
                && a.time_warning == b.time_warning
        };
        if reports.iter().any(|r| !same(&first.stats, &r.stats)) {
            return Err("Zähler der Teile verschieden".to_owned());
        }
        let mut stats = first.stats.clone();
        for r in &reports[1..] {
            stats.decoded_packets += r.stats.decoded_packets;
            stats.output_frames += r.stats.output_frames;
            stats.order_mismatches += r.stats.order_mismatches;
        }
        let frames: Vec<FrameHash> = reports.into_iter().flat_map(|r| r.frames).collect();
        if frames.is_empty() {
            return Err("keine Bilder".to_owned());
        }
        if frames.windows(2).any(|w| w[0].frame >= w[1].frame) {
            return Err("Bildnummern nicht aufsteigend".to_owned());
        }
        if with_images
            && (delivered.len() != frames.len()
                || delivered.iter().zip(&frames).any(|(d, f)| d.0 != f.frame))
        {
            return Err("gelieferte Bilder passen nicht zu den Hashes".to_owned());
        }
        Ok(oxiframe_video::Report { frames, stats })
    }

    /// Einkerniger Voll-Lauf nach verworfenen Teilen. Hat `on_frame` schon Bilder bekommen, werden sie hier nicht
    /// noch einmal geliefert, sondern gegen die Prüfsummen des Voll-Laufs geprüft (aufsteigende Nummern, gleiche
    /// Bytes); weicht etwas ab, endet der Lauf mit `decode:parts_mismatch`, nie mit doppelten oder anderen Bildern.
    pub(super) fn fallback(
        src: &FileSource,
        track: &demux::Track,
        sampling: Sampling,
        delivered: Vec<(u64, u64)>,
        on_frame: Option<&mut dyn FnMut(Frame)>,
    ) -> Result<oxiframe_video::Report, VideoError> {
        let Some(on_frame) = on_frame else {
            return run_full(src, track, sampling, None);
        };
        let mut position = 0;
        let mut mismatch = false;
        let report = run_full(
            src,
            track,
            sampling,
            Some(&mut |frame: Frame| {
                let n = frame.number;
                if position < delivered.len() {
                    let (dn, dsum) = delivered[position];
                    let (w, h) = frame.image.dimensions();
                    if dn != n || dsum != checksum(n, w, h, frame.image.as_raw()) {
                        mismatch = true;
                    }
                    position += 1;
                } else if !mismatch {
                    on_frame(frame);
                }
            }),
        )?;
        if mismatch || position < delivered.len() {
            return Err(VideoError::Decode("parts_mismatch".to_owned()));
        }
        Ok(report)
    }
}

/// Dekodiert `path` und ruft `on_frame` für jeden gewählten Frame in aufsteigender Nummer auf (bei `downsample`
/// skaliert). `None`: nur Hashes, ohne RGB-Kopie (schneller Pfad).
///
/// Wie in Metas vPDQ wird jeder `N`-te Frame genommen, `N = trunc(seconds_per_hash * Bildrate)`, mindestens 1.
/// Die Zeit stammt aus den Zeitstempeln (PTS) des Containers (Frame 0 = 0). Bei unplausiblen Zeiten
/// (mehr als 10 % Reparaturen) gilt `Frame-Nummer / Bildrate`, mit einer Warnung auf stderr.
///
/// Fehler: [`VideoRejected`] (in `anyhow`), auch bei einer Panik in der Kette (`decode:panic`). Bei einem Fehler
/// kann `on_frame` schon für frühere Frames aufgerufen worden sein. `on_frame` sieht die Nummern immer aufsteigend
/// und nie doppelt, auch wenn parallele Teile verworfen werden (Rückfall: siehe [`Decode`] und `parts::fallback`).
pub fn for_each_frame(
    path: &Path,
    sampling: Sampling,
    decode: Decode,
    on_frame: Option<&mut dyn FnMut(Frame)>,
) -> Result<Ingested> {
    ensure!(
        sampling.seconds_per_hash.is_finite() && sampling.seconds_per_hash >= 0.0,
        "Sekunden pro Hash müssen >= 0 sein"
    );
    ensure!(decode.threads >= 1, "mindestens ein Thread nötig");
    let result = catch_unwind(AssertUnwindSafe(|| {
        run_chain(path, sampling, decode, on_frame)
    }))
    .unwrap_or_else(|_| Err(VideoError::Decode("panic".to_owned())));
    let report = result.map_err(|e| VideoRejected::new(path, e))?;
    if let Some(warning) = &report.stats.time_warning {
        eprintln!("Warnung: {warning} ({})", path.display());
    }
    Ok(Ingested {
        times: report.frames.iter().map(|f| f.seconds).collect(),
        hashes: report.frames,
        stats: report.stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/clips")
            .join(name)
    }

    #[test]
    fn rejection_text_names_the_reason() {
        let e = VideoRejected::new(Path::new("a.ts"), VideoError::unsupported("codec", "hevc"));
        assert_eq!(
            e.to_string(),
            "Video nicht unterstützt: a.ts: unsupported:codec (hevc)"
        );
        let e = VideoRejected::new(Path::new("a.mp4"), VideoError::unsupported("size", ""));
        assert_eq!(
            e.to_string(),
            "Video nicht unterstützt: a.mp4: unsupported:size"
        );
        let e = VideoRejected::new(Path::new("b"), VideoError::invalid("truncated"));
        assert_eq!(
            e.to_string(),
            "Video defekt oder abgeschnitten: b: invalid:truncated"
        );
        let e = VideoRejected::new(Path::new("c"), VideoError::Decode("x".into()));
        assert_eq!(e.to_string(), "Dekodierfehler: c: decode:x");
        let e = VideoRejected::new(Path::new("d"), VideoError::Io("kaputt".into()));
        assert_eq!(e.to_string(), "Lesefehler: d: io:kaputt");
    }

    #[test]
    fn reject_code_finds_the_error_through_context() {
        use anyhow::Context;
        let e = VideoRejected::new(Path::new("a"), VideoError::unsupported("codec", ""));
        let e = Err::<(), _>(e).context("außen").unwrap_err();
        assert_eq!(reject_code(&e).as_deref(), Some("unsupported:codec"));
        assert_eq!(reject_code(&anyhow::anyhow!("anders")), None);
    }

    #[test]
    fn hashes_equal_the_frames_and_times_of_the_sink_run() {
        let sampling = Sampling {
            seconds_per_hash: 1.0,
            downsample: Some((64, 64)),
        };
        let path = clip("h264_b3.mp4");
        let fast = for_each_frame(&path, sampling, Decode::default(), None).unwrap();
        let mut numbers = Vec::new();
        let full = for_each_frame(
            &path,
            sampling,
            Decode::default(),
            Some(&mut |f: Frame| {
                assert_eq!(f.image.dimensions(), (64, 64));
                numbers.push(f.number);
            }),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&fast.hashes).unwrap(),
            serde_json::to_string(&full.hashes).unwrap()
        );
        assert_eq!(fast.times, full.times);
        assert_eq!(
            numbers,
            fast.hashes.iter().map(|h| h.frame).collect::<Vec<_>>()
        );
    }

    #[test]
    fn unsupported_clip_is_rejected_by_name() {
        let e = for_each_frame(
            &clip("reject_hevc.ts"),
            Sampling::default(),
            Decode::default(),
            None,
        )
        .err()
        .expect("abgelehnt");
        let r = e.downcast_ref::<VideoRejected>().unwrap();
        assert_eq!(r.kind, RejectKind::Unsupported);
        assert_eq!(r.reason, "codec");
    }

    #[test]
    fn missing_file_is_an_io_error() {
        let e = for_each_frame(
            Path::new("/nicht/da.mp4"),
            Sampling::default(),
            Decode::default(),
            None,
        )
        .err()
        .expect("Fehler");
        assert_eq!(
            e.downcast_ref::<VideoRejected>().unwrap().kind,
            RejectKind::Io
        );
    }
}

#[cfg(test)]
mod parts_tests {
    use super::*;

    fn clip(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/clips")
            .join(name)
    }

    const SAMPLING: Sampling = Sampling {
        seconds_per_hash: 0.2,
        downsample: Some((64, 64)),
    };

    type Images = Vec<(u64, Vec<u8>)>;

    /// Einkerniger Bezug: Hashes und Bilder.
    fn reference(name: &str) -> (Vec<FrameHash>, Images) {
        let mut images = Images::new();
        let report = for_each_frame(
            &clip(name),
            SAMPLING,
            Decode::default(),
            Some(&mut |f: Frame| images.push((f.number, f.image.into_raw()))),
        )
        .unwrap();
        (report.hashes, images)
    }

    /// Lauf in Teilen mit eingeschleustem Fehler in Teil `inject`.
    fn parts_run(
        name: &str,
        threads: usize,
        inject: Option<u32>,
    ) -> Result<(Vec<FrameHash>, Images), VideoError> {
        let path = clip(name);
        let src = FileSource::open(&path)?;
        let track = demux::open_with(&src, u64::MAX)?;
        let mut images = Images::new();
        let report = parts::run(
            &path,
            &src,
            &track,
            SAMPLING,
            threads,
            Some(&mut |f: Frame| images.push((f.number, f.image.into_raw()))),
            inject,
        )?;
        Ok((report.frames, images))
    }

    fn json(frames: &[FrameHash]) -> String {
        serde_json::to_string(frames).unwrap()
    }

    #[test]
    fn thread_choice_default_cap_and_explicit() {
        let big = Some((3840, 2160));
        let hd = Some((1920, 1080));
        // Standard: min(Kerne, 8); über 1920x1080 höchstens 4.
        let d = Decode::choose(None, 16);
        assert_eq!(d.effective_threads(hd), 8);
        assert_eq!(d.effective_threads(None), 8);
        assert_eq!(d.effective_threads(big), 4);
        assert_eq!(d.effective_threads(Some((1920, 1088))), 4);
        assert_eq!(Decode::choose(None, 3).effective_threads(big), 3);
        assert_eq!(Decode::choose(None, 2).effective_threads(hd), 2);
        assert_eq!(Decode::choose(None, 0).effective_threads(hd), 1);
        // Ausdrücklich gesetzt: gilt unverändert, auch über 1080p und über 8.
        assert_eq!(Decode::choose(Some(6), 2).effective_threads(big), 6);
        assert_eq!(Decode::choose(Some(12), 2).effective_threads(hd), 12);
        assert_eq!(Decode::choose(Some(1), 16).effective_threads(big), 1);
        assert_eq!(Decode::default().threads, 1);
    }

    #[test]
    fn parts_equal_the_single_core_run_with_images() {
        let (hashes, images) = reference("h264_b3.mp4");
        assert!(hashes.len() > 5);
        for threads in [2, 4, 8] {
            let (h, i) = parts_run("h264_b3.mp4", threads, None).unwrap();
            assert_eq!(json(&h), json(&hashes), "{threads} Threads: Hashes");
            assert_eq!(i, images, "{threads} Threads: Bilder");
        }
    }

    #[test]
    fn failing_part_falls_back_without_duplicate_or_missing_images() {
        let (hashes, images) = reference("h264_b3.mp4");
        // K = 16 bei 4 Threads: Teil 0 (nichts geliefert), mitten drin, letzter Teil. Die nicht leeren Teile
        // liegen im vorderen Bereich, also liefern auch spätere Teile schon Bilder vor dem Rückfall.
        for inject in [0, 1, 2, 5, 15] {
            let (h, i) = parts_run("h264_b3.mp4", 4, Some(inject)).unwrap();
            assert_eq!(json(&h), json(&hashes), "Teil {inject}: Hashes");
            assert_eq!(i, images, "Teil {inject}: Bilder (aufsteigend, einmal)");
        }
    }

    #[test]
    fn fallback_detects_images_that_differ_from_the_delivered_ones() {
        let path = clip("h264_b3.mp4");
        let src = FileSource::open(&path).unwrap();
        let track = demux::open_with(&src, u64::MAX).unwrap();
        let mut got = 0;
        // Ein "geliefertes" Bild mit falscher Prüfsumme: der Voll-Lauf meldet `decode:parts_mismatch`.
        let wrong = vec![(0, 1234)];
        let e = parts::fallback(
            &src,
            &track,
            SAMPLING,
            wrong,
            Some(&mut |_f: Frame| got += 1),
        )
        .err()
        .expect("Abweichung");
        assert_eq!(e, VideoError::Decode("parts_mismatch".to_owned()));
        assert_eq!(got, 0);
        // Ein geliefertes Bild, das der Voll-Lauf gar nicht hat.
        let extra = vec![(0, 0), (1, 0)];
        assert!(parts::fallback(&src, &track, SAMPLING, extra, Some(&mut |_f: Frame| {})).is_err());
    }

    #[test]
    fn rejection_in_parts_gives_the_single_core_error() {
        // `reject_444.mp4`: Teil 0 lehnt ab, der Voll-Lauf entscheidet; derselbe Fehler wie einkernig.
        let single = for_each_frame(&clip("reject_444.mp4"), SAMPLING, Decode::default(), None)
            .err()
            .unwrap();
        let decode = Decode {
            min_packets: 1,
            ..Decode::fixed(4)
        };
        let parted = for_each_frame(&clip("reject_444.mp4"), SAMPLING, decode, None)
            .err()
            .unwrap();
        assert_eq!(single.to_string(), parted.to_string());
        assert_eq!(reject_code(&parted).as_deref(), Some("unsupported:pix_fmt"));
    }

    #[test]
    fn short_films_stay_single_core_below_the_packet_limit() {
        // Ohne Senkung der Untergrenze (600 Pakete) läuft der kurze Clip einkernig; gleiches Ergebnis.
        let one = for_each_frame(&clip("h264_b3.mp4"), SAMPLING, Decode::default(), None).unwrap();
        let many = for_each_frame(&clip("h264_b3.mp4"), SAMPLING, Decode::fixed(4), None).unwrap();
        assert_eq!(json(&one.hashes), json(&many.hashes));
    }
}

#[cfg(test)]
mod video_workers_tests {
    use super::*;

    #[test]
    fn results_arrive_in_item_order_for_any_worker_count() {
        let items: Vec<u64> = (0..37).collect();
        for workers in [1, 2, 3, 8, 64] {
            let mut seen = Vec::new();
            for_each_video(
                &items,
                workers,
                |&n| {
                    // Spätere Elemente fertig vor früheren: gleiche Reihenfolge muss trotzdem gelten.
                    std::thread::sleep(std::time::Duration::from_micros((37 - n) * 50));
                    n * n
                },
                |i, r| seen.push((i, r)),
            );
            let want: Vec<(usize, u64)> = items.iter().map(|&n| (n as usize, n * n)).collect();
            assert_eq!(seen, want, "workers {workers}");
        }
    }

    #[test]
    fn empty_and_single_item() {
        let mut calls = 0;
        for_each_video(&[] as &[u8], 4, |_| 0u8, |_, _| calls += 1);
        assert_eq!(calls, 0);
        for_each_video(
            &[7u8],
            4,
            |&n| n,
            |i, r| {
                assert_eq!((i, r), (0, 7));
                calls += 1;
            },
        );
        assert_eq!(calls, 1);
    }

    #[test]
    #[should_panic]
    fn panic_in_a_worker_does_not_hang() {
        let items: Vec<u32> = (0..20).collect();
        for_each_video(
            &items,
            3,
            |&n| {
                if n == 2 {
                    panic!("Absicht");
                }
                n
            },
            |_, _| {},
        );
    }

    #[test]
    fn workers_and_thread_split() {
        let d = |t| Decode::fixed(t);
        assert_eq!(video_workers(d(1), 10), 1);
        assert_eq!(video_workers(d(6), 1), 1);
        assert_eq!(d(6).shared_by(3).threads, 2);
        assert_eq!(d(5).shared_by(2).threads, 3);
        assert_eq!(d(1).shared_by(4).threads, 1);
    }
}
