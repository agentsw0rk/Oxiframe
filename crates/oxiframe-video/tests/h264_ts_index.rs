//! Gespeicherter Index für H.264 in MPEG-TS/M2TS (`oxiframe_video::index`, Version 2): Gleichheit mit dem Durchlauf,
//! Schutz vor falschen und beschädigten Indizes, verstümmelte Indizes und Dateien, Lesemenge je Teil. Erwartet wird
//! immer: dieselbe Hash-Liste wie ohne Index oder ein benannter Fehler, nie ein anderer Hash, keine Panik.
//!
//! Die Clips erzeugt `ffmpeg` zur Laufzeit (ohne `ffmpeg`/libx264 übersprungen). `VIDEO_FUZZ=<n>` ändert die Zahl
//! der Zufallsfälle.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;

use oxiframe_video::source::CountingSource;
use oxiframe_video::{ByteSource, FileSource, Mode, Options, SliceSource, index};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("oxiframe-h264idx-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn have() -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libx264"))
}

/// H.264 aus `testsrc2` mit Rauschen im Transportstrom.
fn clip(dir: &TempDir, name: &str, size: &str, secs: u32, extra: &[&str]) -> Vec<u8> {
    let out = dir.0.join(name);
    let src = format!("testsrc2=s={size}:r=25:d={secs}");
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y", "-f", "lavfi", "-i", &src])
        .args(["-vf", "noise=alls=30:allf=t+u"])
        .args([
            "-c:v", "libx264", "-preset", "veryfast", "-g", "8", "-bf", "2", "-an",
        ])
        .args(extra)
        .args(["-f", "mpegts"])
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
        ("ts", clip(dir, "a.ts", "160x96", 3, &[])),
        (
            "m2ts",
            clip(dir, "a.m2ts", "160x96", 3, &["-mpegts_m2ts_mode", "1"]),
        ),
        (
            "cavlc",
            clip(
                dir,
                "c.ts",
                "160x96",
                3,
                &[
                    "-coder",
                    "0",
                    "-profile:v",
                    "main",
                    "-x264-params",
                    "slices=2",
                ],
            ),
        ),
    ]
}

#[test]
fn index_equals_scan_and_is_deterministic() {
    if !have() {
        return;
    }
    let dir = TempDir::new("eq");
    for (name, data) in small_clips(&dir) {
        let src = SliceSource(&data);
        let idx = index::create(&src).unwrap();
        // H.264 hat Version 2; MPEG-2-Indizes bleiben Version 1 (siehe `mpeg_ps_ts_index.rs`).
        assert_eq!(u16::from_le_bytes([idx[4], idx[5]]), index::VERSION_H264);
        assert_eq!(
            idx,
            index::create(&src).unwrap(),
            "{name}: nicht deterministisch"
        );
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
fn mpeg2_indexes_stay_version_1() {
    if !have() {
        return;
    }
    let dir = TempDir::new("v1");
    let out = dir.0.join("m.ts");
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=160x96:r=25:d=2",
        ])
        .args(["-c:v", "mpeg2video", "-f", "mpegts"])
        .arg(&out)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return;
    }
    let data = std::fs::read(&out).unwrap();
    let idx = index::create(&SliceSource(&data)).unwrap();
    assert_eq!(u16::from_le_bytes([idx[4], idx[5]]), index::VERSION);
    assert_eq!(idx[7], 0);
}

#[test]
fn damaged_and_foreign_indexes_are_named() {
    if !have() {
        return;
    }
    let dir = TempDir::new("bad");
    let clips = small_clips(&dir);
    for (name, data) in &clips {
        let idx = index::create(&SliceSource(data)).unwrap();
        let try_it = |idx: &[u8], data: &[u8]| run(data, Some(idx), Mode::Full, 0).unwrap_err();
        let step = (idx.len() * 8 / 3000).max(1);
        for bit in (0..idx.len() * 8).step_by(step) {
            let mut b = idx.clone();
            b[bit / 8] ^= 1 << (bit % 8);
            let e = try_it(&b, data);
            assert!(
                e.starts_with("invalid:index_corrupt")
                    || (bit / 8 < 6 && e.starts_with("unsupported:index_version")),
                "{name} Bit {bit}: {e}"
            );
        }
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
        // Unbekannte Version (mit gültiger Prüfsumme); Version 1 mit H.264-Inhalt ist ein kaputter Kopf.
        let mut v = idx.clone();
        v[4] = 3;
        let e = try_it(&reseal(v), data);
        assert!(e.starts_with("unsupported:index_version"), "{name}: {e}");
        let mut v = idx.clone();
        v[4] = 1;
        let e = try_it(&reseal(v), data);
        assert!(e.starts_with("invalid:index_corrupt"), "{name}: {e}");
        // Fremde Datei: anderer Clip, anderer Inhalt gleicher Größe, andere Größe.
        let other = clip(&dir, "o.bin", "160x96", 3, &["-bf", "0", "-g", "5"]);
        assert!(
            try_it(&idx, &other).starts_with("invalid:index_mismatch"),
            "{name}"
        );
        let mut same_len = data.clone();
        same_len[0] ^= 1;
        assert!(try_it(&idx, &same_len).starts_with("invalid:index_mismatch"));
        let mut same_len = data.clone();
        let last = same_len.len() - 1;
        same_len[last] ^= 0x40;
        assert!(try_it(&idx, &same_len).starts_with("invalid:index_mismatch"));
        let mut longer = data.clone();
        longer.push(0);
        assert!(try_it(&idx, &longer).starts_with("invalid:index_mismatch"));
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

/// Einzelne Felder des Index ändern und die Prüfsumme neu rechnen: Ergebnis gleich dem ohne Index oder ein
/// benannter Fehler.
#[test]
fn mutated_index_fields_never_change_the_hashes() {
    if !have() {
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

/// Verstümmelte Dateien mit dem Index der unverstümmelten: gleiche Hashes wie ohne Index (dieselbe Datei) oder wie
/// die Originaldatei, sonst benannter Fehler.
#[test]
fn mutated_files_with_a_stored_index() {
    if !have() {
        return;
    }
    let dir = TempDir::new("file");
    let n = fuzz_count(150);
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
                let indexed = catch_unwind(AssertUnwindSafe(|| run(&m, Some(&idx), mode, parts)))
                    .unwrap_or_else(|_| panic!("{name}: Panik (Fall {case})"));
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
        "verstümmelte Dateien mit Index: {} gleich, {} index_mismatch, {} andere Fehler",
        stats.0, stats.1, stats.2
    );
}

#[test]
fn index_parser_survives_garbage() {
    if !have() {
        return;
    }
    let dir = TempDir::new("garbage");
    let data = clip(&dir, "a.ts", "160x96", 2, &[]);
    let idx = index::create(&SliceSource(&data)).unwrap();
    let mut s = 99u64;
    for _ in 0..fuzz_count(400) {
        let mut b = idx.clone();
        match next(&mut s) % 4 {
            0 => b.truncate((next(&mut s) % b.len() as u64) as usize),
            1 => {
                for _ in 0..4 {
                    let i = (next(&mut s) % b.len() as u64) as usize;
                    b[i] = next(&mut s) as u8;
                }
            }
            2 => b = (0..b.len()).map(|_| next(&mut s) as u8).collect(),
            _ => {
                // Zählerextreme (varint 0xFF…) hinter dem Kopf, Prüfsumme neu.
                let i = 40 + (next(&mut s) % 8) as usize;
                for k in 0..9 {
                    if let Some(x) = b.get_mut(i + k) {
                        *x = 0xFF;
                    }
                }
            }
        }
        let b = if b.len() > 16 { reseal(b) } else { b };
        let r = catch_unwind(AssertUnwindSafe(|| run(&data, Some(&b), Mode::Full, 0)))
            .unwrap_or_else(|_| panic!("Panik im Index-Parser"));
        if let Err(e) = r {
            assert!(is_named(&e), "{e}");
        }
    }
}

#[test]
fn a_part_reads_only_its_own_bytes() {
    if !have() {
        return;
    }
    let dir = TempDir::new("volume");
    let out = dir.0.join("a.ts");
    let data = clip(&dir, "a.ts", "320x240", 40, &["-b:v", "4M"]);
    assert!(data.len() > 6_000_000, "{} Bytes", data.len());
    let file = FileSource::open(&out).unwrap();
    let idx = index::create(&file).unwrap();
    for mode in [Mode::Full, Mode::SkipNonRef] {
        for k in [0u32, 3, 7] {
            let counting = CountingSource::new(&file);
            let r =
                oxiframe_video::hash_video_indexed(&counting, &idx, &options(mode, Some((k, 8))))
                    .unwrap();
            assert!(!r.frames.is_empty());
            let share = counting.bytes.get() as f64 / data.len() as f64;
            eprintln!(
                "H.264-TS {mode:?} Teil {k}/8: {:.1} % der Datei gelesen, {} Zugriffe",
                share * 100.0,
                counting.calls.get()
            );
            assert!(share < 0.30, "{mode:?} Teil {k}: {share:.2}");
        }
    }
    // Ohne Index liest jeder Aufruf alles.
    let counting = CountingSource::new(&file);
    oxiframe_video::hash_video(&counting, &options(Mode::SkipNonRef, Some((3, 8)))).unwrap();
    assert!(counting.bytes.get() as usize > data.len());
    let _ = file.len();
}
