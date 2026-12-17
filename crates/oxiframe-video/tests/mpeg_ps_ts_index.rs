//! Gespeicherter Index für MPEG-PS/TS (`oxiframe_video::index`): Gleichheit mit dem Durchlauf, Schutz vor
//! falschen und beschädigten Indizes, verstümmelte Indizes und Dateien. Erwartet wird immer: dieselbe
//! Hash-Liste wie ohne Index oder ein benannter Fehler, nie ein anderer Hash, keine Panik.
//!
//! Die Clips erzeugt `ffmpeg` zur Laufzeit (ohne `ffmpeg` übersprungen). `VIDEO_FUZZ=<n>` ändert die
//! Zahl der Zufallsfälle.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use oxiframe_video::source::CountingSource;
use oxiframe_video::{ByteSource, FileSource, Mode, Options, SliceSource, VideoError, index};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("oxiframe-idx-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn have_ffmpeg() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// MPEG-2 aus `testsrc2` mit Rauschen in `format`.
fn clip(dir: &TempDir, name: &str, format: &str, size: &str, secs: u32, extra: &[&str]) -> Vec<u8> {
    let out = dir.0.join(name);
    let src = format!("testsrc2=s={size}:r=25:d={secs}");
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y", "-f", "lavfi", "-i", &src])
        .args(["-vf", "noise=alls=30:allf=t+u"])
        .args([
            "-c:v",
            "mpeg2video",
            "-b:v",
            "2M",
            "-g",
            "8",
            "-bf",
            "2",
            "-an",
        ])
        .args(extra)
        .args(["-f", format])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::read(out).unwrap()
}

fn options(mode: Mode, part: Option<(u32, u32)>) -> Options {
    Options {
        seconds_per_hash: 0.2,
        mode,
        part,
    }
}

/// Hash-Liste (JSON) oder Fehlertext, über alle `parts` Teile (voll: ein Aufruf).
fn run(data: &[u8], index: Option<&[u8]>, mode: Mode, parts: u32) -> Result<String, String> {
    let src = SliceSource(data);
    let mut all = Vec::new();
    for k in 0..parts.max(1) {
        let o = options(mode, (parts > 0).then_some((k, parts)));
        let report = match index {
            Some(i) => oxiframe_video::hash_video_indexed(&src, i, &o),
            None => oxiframe_video::hash_video(&src, &o),
        }
        .map_err(|e| e.to_string())?;
        all.extend(report.frames);
    }
    Ok(serde_json::to_string(&all).unwrap())
}

fn reseal(mut b: Vec<u8>) -> Vec<u8> {
    let n = b.len() - 8;
    let c = index::checksum(&b[..n]);
    b[n..].copy_from_slice(&c.to_le_bytes());
    b
}

fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn fuzz_count(default: usize) -> usize {
    std::env::var("VIDEO_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn is_named(e: &str) -> bool {
    ["invalid:", "unsupported:", "decode:", "io:"]
        .iter()
        .any(|p| e.starts_with(p))
}

fn small_clips(dir: &TempDir) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("ps", clip(dir, "a.vob", "vob", "160x96", 3, &[])),
        ("ts", clip(dir, "a.ts", "mpegts", "160x96", 3, &[])),
        (
            "m2ts",
            clip(
                dir,
                "a.m2ts",
                "mpegts",
                "160x96",
                3,
                &["-mpegts_m2ts_mode", "1"],
            ),
        ),
    ]
}

#[test]
fn index_equals_scan_and_is_deterministic() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("eq");
    for (name, data) in small_clips(&dir) {
        let src = SliceSource(&data);
        let idx = index::create(&src).unwrap();
        assert_eq!(
            idx,
            index::create(&src).unwrap(),
            "{name}: nicht deterministisch"
        );
        // Text (Base64) und zurück.
        let text = index::create_text(&src).unwrap();
        assert_eq!(index::decode_text(&format!("{text}\n")).unwrap(), idx);
        for mode in [Mode::Full, Mode::SkipNonRef] {
            let want = run(&data, None, mode, 0).unwrap();
            for parts in [0, 1, 4, 7] {
                assert_eq!(
                    run(&data, Some(&idx), mode, parts).unwrap(),
                    want,
                    "{name} {mode:?} {parts}"
                );
            }
        }
    }
}

#[test]
fn other_containers_need_no_index() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("mkv");
    let mkv = clip(&dir, "a.mkv", "matroska", "160x96", 2, &[]);
    let e = index::create(&SliceSource(&mkv)).unwrap_err().to_string();
    assert!(e.starts_with("unsupported:index_not_needed"), "{e}");
    let e = index::create(&SliceSource(&[0u8; 4096]))
        .unwrap_err()
        .to_string();
    assert!(e.starts_with("unsupported:container"), "{e}");
}

#[test]
fn damaged_and_foreign_indexes_are_named() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("bad");
    let clips = small_clips(&dir);
    for (name, data) in &clips {
        let idx = index::create(&SliceSource(data)).unwrap();
        let try_it = |idx: &[u8], data: &[u8]| run(data, Some(idx), Mode::Full, 0).unwrap_err();
        // Jedes einzelne Bit des Index kippen (nicht nachgerechnete Prüfsumme): nie ein Ergebnis.
        let step = (idx.len() * 8 / 3000).max(1);
        for bit in (0..idx.len() * 8).step_by(step) {
            let mut b = idx.clone();
            b[bit / 8] ^= 1 << (bit % 8);
            let e = try_it(&b, data);
            let in_version = (32..48).contains(&bit);
            assert!(
                e.starts_with("invalid:index_corrupt")
                    || (in_version && e.starts_with("unsupported:index_version"))
                    || (bit / 8 < 6 && e.starts_with("unsupported:index_version")),
                "{name} Bit {bit}: {e}"
            );
        }
        // Abgeschnitten, verlängert, leer.
        for cut in [0, 1, 7, 31, 39, idx.len() / 2, idx.len() - 9, idx.len() - 1] {
            let e = try_it(&idx[..cut], data);
            assert!(
                e.starts_with("invalid:index_corrupt"),
                "{name} Länge {cut}: {e}"
            );
        }
        let mut longer = idx.clone();
        longer.push(0);
        assert!(try_it(&longer, data).starts_with("invalid:index_corrupt"));
        // Unbekannte Version (mit gültiger Prüfsumme).
        let mut v = idx.clone();
        v[4] = 3; // (Version 2 ist das Format mit H.264, siehe `h264_ts_index.rs`)
        let e = try_it(&reseal(v), data);
        assert!(e.starts_with("unsupported:index_version"), "{name}: {e}");
        // Fremde Datei: anderer Clip, anderer Inhalt gleicher Größe, andere Größe.
        let other = clip(
            &dir,
            "o.bin",
            if *name == "ps" { "vob" } else { "mpegts" },
            "160x96",
            3,
            &["-bf", "0", "-g", "5"],
        );
        let e = try_it(&idx, &other);
        assert!(e.starts_with("invalid:index_mismatch"), "{name}: {e}");
        let mut same_len = data.clone();
        same_len[0] ^= 1; // erste Stichprobe
        assert!(try_it(&idx, &same_len).starts_with("invalid:index_mismatch"));
        let mut same_len = data.clone();
        let last = same_len.len() - 1;
        same_len[last] ^= 0x40; // letzte Stichprobe
        assert!(try_it(&idx, &same_len).starts_with("invalid:index_mismatch"));
        let mut longer = data.clone();
        longer.push(0);
        assert!(try_it(&idx, &longer).starts_with("invalid:index_mismatch"));
        // Ein Index einer PS-Datei für eine TS-Datei und umgekehrt.
        for (n2, d2) in &clips {
            if n2 != name {
                assert!(
                    try_it(&idx, d2).starts_with("invalid:index_mismatch"),
                    "{name} -> {n2}"
                );
            }
        }
    }
}

/// Einzelne Felder des Index ändern und die Prüfsumme neu rechnen: Ergebnis gleich dem ohne Index oder
/// ein benannter Fehler.
#[test]
fn mutated_index_fields_never_change_the_hashes() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("field");
    let n = fuzz_count(0);
    let mut hits = (0usize, 0usize, 0usize);
    for (name, data) in small_clips(&dir) {
        let idx = index::create(&SliceSource(&data)).unwrap();
        for mode in [Mode::Full, Mode::SkipNonRef] {
            let want = run(&data, None, mode, 0).unwrap();
            let body = idx.len() - 8;
            // Alle Bytes nach dem festen Kopf, je vier Änderungen; mit `VIDEO_FUZZ` zusätzlich Zufallsänderungen.
            let mut cases: Vec<(usize, u8)> = Vec::new();
            for at in 0..body {
                for how in [0x01u8, 0x80, 0xff, 0x10] {
                    cases.push((at, how));
                }
            }
            let mut s = 42u64;
            for _ in 0..n {
                cases.push(((next(&mut s) % body as u64) as usize, next(&mut s) as u8));
            }
            for (at, how) in cases {
                let mut b = idx.clone();
                if how == 0xff {
                    b[at] = 0xff;
                } else if how == 0x10 {
                    b[at] = b[at].wrapping_add(1);
                } else {
                    b[at] ^= how;
                }
                if b == idx {
                    continue;
                }
                let b = reseal(b);
                let parts = if at % 2 == 0 { 0 } else { 4 };
                let r = catch_unwind(AssertUnwindSafe(|| run(&data, Some(&b), mode, parts)))
                    .unwrap_or_else(|_| panic!("{name}: Panik bei Byte {at} ({how:#x})"));
                match r {
                    Ok(got) => {
                        assert_eq!(
                            got, want,
                            "{name} {mode:?}: Byte {at} ({how:#x}) ändert die Hashes"
                        );
                        hits.0 += 1;
                    }
                    Err(e) => {
                        assert!(is_named(&e), "{name}: unbenannter Fehler {e}");
                        if e.starts_with("invalid:index_mismatch") {
                            hits.1 += 1;
                        } else {
                            hits.2 += 1;
                        }
                    }
                }
            }
        }
    }
    eprintln!(
        "Indexfelder: {} unverändert, {} index_mismatch, {} andere benannte Fehler",
        hits.0, hits.1, hits.2
    );
}

/// Verstümmelte Dateien mit dem Index der unverstümmelten: gleiche Hashes wie ohne Index (dieselbe
/// Datei) oder wie die Originaldatei, sonst benannter Fehler.
#[test]
fn mutated_files_with_a_stored_index() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("file");
    let n = fuzz_count(150);
    let started = Instant::now();
    let mut slowest = 0f64;
    let mut stats = (0usize, 0usize, 0usize);
    for (name, data) in small_clips(&dir) {
        let idx = index::create(&SliceSource(&data)).unwrap();
        for mode in [Mode::Full, Mode::SkipNonRef] {
            let original = run(&data, None, mode, 0).unwrap();
            let mut s = 7u64;
            for case in 0..n {
                let mut m = data.clone();
                let len = m.len() as u64;
                match next(&mut s) % 6 {
                    0 => {
                        for _ in 0..1 + next(&mut s) % 8 {
                            let i = (next(&mut s) % len) as usize;
                            m[i] ^= 1 << (next(&mut s) % 8);
                        }
                    }
                    1 => {
                        let i = (next(&mut s) % len) as usize;
                        let k = 1 + (next(&mut s) % 400) as usize;
                        for b in m.iter_mut().skip(i).take(k) {
                            *b = 0;
                        }
                    }
                    2 => {
                        let i = (next(&mut s) % len) as usize;
                        let k = (1 + next(&mut s) % 600) as usize;
                        m.drain(i..(i + k).min(m.len()));
                    }
                    3 => {
                        let i = (next(&mut s) % len) as usize;
                        let k = (1 + next(&mut s) % 300) as usize;
                        m.splice(i..i, std::iter::repeat_n(0xA5u8, k));
                    }
                    4 => {
                        let i = (next(&mut s) % len) as usize;
                        m.truncate(i);
                    }
                    _ => {
                        // Zeitstempel/Startcodes gezielt: ein Byte hinter einem PES-/Startcode ändern.
                        let hits: Vec<usize> = (0..m.len().saturating_sub(8))
                            .filter(|&i| m[i..i + 3] == [0, 0, 1])
                            .collect();
                        if !hits.is_empty() {
                            let i = hits[(next(&mut s) % hits.len() as u64) as usize];
                            let at = i + 3 + (next(&mut s) % 12) as usize;
                            if at < m.len() {
                                m[at] = next(&mut s) as u8;
                            }
                        }
                    }
                }
                let parts = [0, 4, 3][case % 3];
                let t = Instant::now();
                let indexed = catch_unwind(AssertUnwindSafe(|| run(&m, Some(&idx), mode, parts)))
                    .unwrap_or_else(|_| panic!("{name}: Panik (Fall {case})"));
                slowest = slowest.max(t.elapsed().as_secs_f64());
                // Vergleich mit dem Durchlauf über dieselbe verstümmelte Datei, gleiche Teilung.
                let scan = run(&m, None, mode, parts);
                match &indexed {
                    Ok(got) => {
                        let ok = scan.as_ref().is_ok_and(|w| w == got) || *got == original;
                        assert!(
                            ok,
                            "{name} {mode:?} Fall {case}: Index liefert andere Hashes"
                        );
                        stats.0 += 1;
                    }
                    Err(e) => {
                        assert!(is_named(e), "{name}: unbenannter Fehler {e}");
                        if e.starts_with("invalid:index_mismatch") {
                            stats.1 += 1;
                        } else {
                            stats.2 += 1;
                        }
                    }
                }
            }
        }
    }
    eprintln!(
        "verstümmelte Dateien mit Index: {} gleich, {} index_mismatch, {} andere Fehler; langsamster Lauf {slowest:.3}s, gesamt {:.1}s",
        stats.0,
        stats.1,
        stats.2,
        started.elapsed().as_secs_f64()
    );
}

/// Der Index-Parser mit Zufallsbytes, Kürzungen und vollständig umgebauten Feldern: nie eine Panik, nie
/// eine große Allokation (der Speicher je Lauf ist durch die Eingabegröße begrenzt), immer schnell.
#[test]
fn index_parser_survives_garbage() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("garbage");
    let data = clip(&dir, "a.ts", "mpegts", "160x96", 2, &[]);
    let src = SliceSource(&data);
    let idx = index::create(&src).unwrap();
    let n = fuzz_count(300) * 20;
    let mut s = 99u64;
    let started = Instant::now();
    let mut slowest = 0f64;
    for case in 0..n {
        let b: Vec<u8> = match case % 4 {
            0 => (0..next(&mut s) % 300)
                .map(|_| next(&mut s) as u8)
                .collect(),
            1 => {
                // Gültiger Kopf, danach Zufall, richtige Prüfsumme.
                let mut b = idx[..40.min(idx.len())].to_vec();
                b.extend((0..next(&mut s) % 200).map(|_| next(&mut s) as u8));
                b.extend_from_slice(&[0; 8]);
                reseal(b)
            }
            2 => {
                // Zählerfelder auf Extremwerte (große varint) mit richtiger Prüfsumme.
                let mut b = idx.clone();
                let at = 33 + (next(&mut s) % 12) as usize;
                for k in 0..(1 + next(&mut s) % 9) as usize {
                    if at + k < b.len() - 8 {
                        b[at + k] = 0xff;
                    }
                }
                reseal(b)
            }
            _ => {
                let mut b = idx.clone();
                let cut = (next(&mut s) % b.len() as u64) as usize;
                b.truncate(cut.max(1));
                if b.len() >= 8 && next(&mut s).is_multiple_of(2) {
                    reseal(b)
                } else {
                    b
                }
            }
        };
        let t = Instant::now();
        let r = catch_unwind(AssertUnwindSafe(|| index::open(&src, &b)))
            .unwrap_or_else(|_| panic!("Panik bei Fall {case}"));
        slowest = slowest.max(t.elapsed().as_secs_f64());
        if let Err(e) = r {
            assert!(
                matches!(e, VideoError::Invalid(_) | VideoError::Unsupported(..)),
                "{e}"
            );
        }
    }
    eprintln!(
        "{n} Indexfälle, langsamster {slowest:.4}s, gesamt {:.2}s",
        started.elapsed().as_secs_f64()
    );
    assert!(slowest < 2.0);
}

/// Mit Index liest ein Teil nur seine eigenen Bytes (plus Stichproben des Fingerabdrucks).
#[test]
fn a_part_reads_only_its_own_bytes() {
    if !have_ffmpeg() {
        return;
    }
    let dir = TempDir::new("volume");
    for (name, format) in [("a.vob", "vob"), ("a.ts", "mpegts")] {
        let out = dir.0.join(name);
        let data = clip(&dir, name, format, "320x240", 40, &["-b:v", "4M"]);
        assert!(data.len() > 6_000_000, "{} Bytes", data.len());
        let file = FileSource::open(&out).unwrap();
        let idx = index::create(&file).unwrap();
        for mode in [Mode::Full, Mode::SkipNonRef] {
            for k in [0u32, 3, 7] {
                let counting = CountingSource::new(&file);
                let r = oxiframe_video::hash_video_indexed(
                    &counting,
                    &idx,
                    &options(mode, Some((k, 8))),
                )
                .unwrap();
                assert!(!r.frames.is_empty());
                let share = counting.bytes.get() as f64 / data.len() as f64;
                eprintln!(
                    "{name} {mode:?} Teil {k}/8: {:.1} % der Datei gelesen, {} Zugriffe",
                    share * 100.0,
                    counting.calls.get()
                );
                assert!(share < 0.30, "{name} {mode:?} Teil {k}: {share:.2}");
            }
        }
        // Zum Vergleich: ohne Index liest jeder Aufruf alles.
        let counting = CountingSource::new(&file);
        oxiframe_video::hash_video(&counting, &options(Mode::SkipNonRef, Some((3, 8)))).unwrap();
        assert!(counting.bytes.get() as usize > data.len());
        let _ = file.len();
    }
}
