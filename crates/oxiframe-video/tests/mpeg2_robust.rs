//! Verstümmelte MPEG-2-Ströme durch den Dekoder und die Pipeline: erwartet wird ein Ergebnis oder
//! ein Fehler als Wert, nie eine Panik, kein Hänger und keine Speicherexplosion (Größenbegrenzung
//! im Dekoder). Die Ströme erzeugt `ffmpeg` zur Laufzeit; ohne `ffmpeg` übersprungen.
//!
//! `VIDEO_FUZZ=<n>` ändert die Zahl der verstümmelten Kopien je Strom (Standard 200).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use oxiframe_video::mpeg2::track_from_es;
use oxiframe_video::pipeline::hash_track;
use oxiframe_video::{Mode, Options, SliceSource};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn es(dir: &TempDir, name: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = dir.0.join(name);
    let ok = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=s=160x96:r=25:d=2")
        .args(["-c:v", "mpeg2video", "-b:v", "3M", "-flags", "+ildct+ilme"])
        .args(args)
        .args(["-f", "mpeg2video"])
        .arg(&out)
        .status()
        .is_ok_and(|s| s.success());
    ok.then(|| std::fs::read(out).unwrap())
}

/// SplitMix64.
fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Verstümmelt eine Kopie: Bits kippen, Bereiche nullen/füllen/duplizieren/löschen, Startcodes
/// einstreuen, Kopfbytes treffen, abschneiden.
fn mutate(data: &[u8], seed: u64) -> Vec<u8> {
    let mut s = seed;
    let mut out = data.to_vec();
    let len = out.len() as u64;
    match next(&mut s) % 7 {
        0 => {
            for _ in 0..1 + next(&mut s) % 30 {
                let i = (next(&mut s) % len) as usize;
                out[i] ^= 1 << (next(&mut s) % 8);
            }
        }
        1 => {
            let i = (next(&mut s) % len) as usize;
            let n = (1 + next(&mut s) % 512) as usize;
            for b in out.iter_mut().skip(i).take(n) {
                *b = 0;
            }
        }
        2 => {
            for _ in 0..1 + next(&mut s) % 8 {
                let i = (next(&mut s) % len) as usize;
                let n = (1 + next(&mut s) % 64) as usize;
                for b in out.iter_mut().skip(i).take(n) {
                    *b = next(&mut s) as u8;
                }
            }
        }
        3 => {
            // Kopfbereich (Sequenzkopf mit Erweiterungen, erster Bildkopf) gezielt treffen.
            for _ in 0..1 + next(&mut s) % 6 {
                let i = (next(&mut s) % len.min(300)) as usize;
                out[i] = next(&mut s) as u8;
            }
        }
        4 => {
            // Startcodes mit zufälligem Typ einstreuen.
            for _ in 0..1 + next(&mut s) % 10 {
                let i = (next(&mut s) % (len - 4)) as usize;
                out[i..i + 4].copy_from_slice(&[0, 0, 1, next(&mut s) as u8]);
            }
        }
        5 => {
            // Bereich löschen oder verdoppeln.
            let i = (next(&mut s) % len) as usize;
            let n = (1 + next(&mut s) % 4000) as usize;
            let end = (i + n).min(out.len());
            if next(&mut s).is_multiple_of(2) {
                out.drain(i..end);
            } else {
                let chunk = out[i..end].to_vec();
                out.splice(i..i, chunk);
            }
        }
        _ => out.truncate((next(&mut s) % len) as usize),
    }
    out
}

fn run(data: &[u8], mode: Mode, part: Option<(u32, u32)>) -> Result<usize, String> {
    let track = track_from_es(data, Some((25, 1))).map_err(|e| e.to_string())?;
    hash_track(
        &SliceSource(data),
        &track,
        &Options {
            seconds_per_hash: 0.2,
            mode,
            part,
        },
    )
    .map(|r| r.frames.len())
    .map_err(|e| e.to_string())
}

#[test]
fn mutated_streams_never_panic_or_hang() {
    let dir =
        TempDir(std::env::temp_dir().join(format!("oxiframe-mpeg2-fuzz-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let streams: Vec<(&str, Vec<u8>)> = [
        (
            "422_tff",
            &[
                "-pix_fmt",
                "yuv422p",
                "-profile:v",
                "0",
                "-level:v",
                "2",
                "-g",
                "12",
                "-bf",
                "2",
            ][..],
        ),
        (
            "420_bf",
            &["-pix_fmt", "yuv420p", "-g", "8", "-bf", "2"][..],
        ),
        (
            "intra",
            &[
                "-pix_fmt",
                "yuv422p",
                "-profile:v",
                "0",
                "-g",
                "1",
                "-bf",
                "0",
            ][..],
        ),
    ]
    .into_iter()
    .filter_map(|(name, args)| es(&dir, &format!("{name}.m2v"), args).map(|d| (name, d)))
    .collect();
    if streams.is_empty() {
        eprintln!("ffmpeg fehlt: Test übersprungen");
        return;
    }
    let copies: u64 = std::env::var("VIDEO_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let (mut ok, mut err) = (0, 0);
    let slowest = std::cell::Cell::new(0f64);
    for (name, data) in &streams {
        assert!(run(data, Mode::Full, None).is_ok(), "{name} unverstümmelt");
        for seed in 0..copies {
            let bad = mutate(data, seed ^ (name.len() as u64) << 32);
            for (mode, part) in [
                (Mode::Full, None),
                (Mode::SkipNonRef, None),
                (Mode::Full, Some((1, 3))),
            ] {
                let t = Instant::now();
                let result = catch_unwind(AssertUnwindSafe(|| run(&bad, mode, part)));
                slowest.set(slowest.get().max(t.elapsed().as_secs_f64()));
                match result {
                    Ok(Ok(_)) => ok += 1,
                    Ok(Err(_)) => err += 1,
                    Err(_) => panic!("Panik: {name} seed {seed} {mode:?} {part:?}"),
                }
            }
        }
    }
    // Dekoder allein: Fehler in Slices werden gezählt, der Lauf geht weiter (stärkere Belastung als
    // die Pipeline, die beim ersten Slice-Fehler abbricht).
    let (mut pictures, mut slice_errors) = (0usize, 0usize);
    for (name, data) in &streams {
        for seed in 0..copies {
            let bad = mutate(data, 0x5eed ^ seed ^ (name.len() as u64) << 32);
            let t = Instant::now();
            let result = catch_unwind(AssertUnwindSafe(|| {
                let mut dec = filmcraft_mpeg2v::Decoder::new();
                let mut n = 0;
                for (i, r) in filmcraft_mpeg2v::access_units(&bad).into_iter().enumerate() {
                    n += dec.decode(&bad[r], i as i64).map_or(0, |p| p.len());
                }
                n += dec.flush().len();
                (n, dec.errors())
            }));
            slowest.set(slowest.get().max(t.elapsed().as_secs_f64()));
            match result {
                Ok((n, e)) => {
                    pictures += n;
                    slice_errors += e;
                }
                Err(_) => panic!("Panik im Dekoder: {name} seed {seed}"),
            }
        }
    }
    eprintln!("mpeg2-fuzz Dekoder allein: {pictures} Bilder, {slice_errors} Slice-Fehler");
    eprintln!(
        "mpeg2-fuzz: {} Läufe, {ok} Ergebnisse, {err} Fehler, langsamster Lauf {:.2} s",
        ok + err,
        slowest.get()
    );
    assert!(slowest.get() < 30.0, "ein Lauf dauerte {} s", slowest.get());
}

/// Ein Sequenzkopf mit riesiger Bildgröße darf keine riesigen Puffer anlegen.
#[test]
fn huge_picture_size_is_rejected_not_allocated() {
    let dir =
        TempDir(std::env::temp_dir().join(format!("oxiframe-mpeg2-huge-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let Some(data) = es(
        &dir,
        "a.m2v",
        &[
            "-pix_fmt",
            "yuv422p",
            "-profile:v",
            "0",
            "-level:v",
            "2",
            "-g",
            "12",
        ],
    ) else {
        eprintln!("ffmpeg fehlt: Test übersprungen");
        return;
    };
    let seq = data.windows(4).position(|w| w == [0, 0, 1, 0xB3]).unwrap();
    // horizontal_size_value (12 Bit) und vertical_size_value (12 Bit) auf 4095; die Erweiterungs-
    // Bits (je 2 Bit) werden mit der Sequenzerweiterung 3 = 16383 (siehe unten) ergänzt.
    let mut bad = data.clone();
    bad[seq + 4] = 0xFF;
    bad[seq + 5] = 0xFF;
    bad[seq + 6] = 0xFF;
    let t = Instant::now();
    let result = run(&bad, Mode::Full, None);
    assert!(
        result.is_err(),
        "riesige Größe muss abgelehnt werden: {result:?}"
    );
    assert!(t.elapsed().as_secs_f64() < 10.0);
}
