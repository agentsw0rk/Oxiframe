//! Verstümmelte MPEG-Programm- und Transportströme mit MPEG-2 durch den Demuxer und die Pipeline:
//! erwartet wird ein Ergebnis oder ein Fehler als Wert, nie eine Panik, kein Hänger, keine
//! Speicherexplosion. Der Clip entsteht zur Laufzeit mit `ffmpeg` (ohne `ffmpeg` übersprungen).
//!
//! `VIDEO_FUZZ=<n>` ändert die Zahl der Kopien je Clip (Standard 200).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use oxiframe_video::{Mode, Options, SliceSource};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn clip(dir: &TempDir, name: &str, format: &str, vf: &str, extra: &[&str]) -> Option<Vec<u8>> {
    let out = dir.0.join(name);
    let ok = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=s=160x96:r=50:d=2")
        .args([
            "-vf",
            vf,
            "-c:v",
            "mpeg2video",
            "-b:v",
            "2M",
            "-g",
            "8",
            "-bf",
            "2",
        ])
        .args(extra)
        .args(["-f", format])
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

fn mutate(data: &[u8], seed: u64) -> Vec<u8> {
    let mut s = seed;
    let mut out = data.to_vec();
    let len = out.len() as u64;
    match next(&mut s) % 8 {
        0 => {
            for _ in 0..1 + next(&mut s) % 30 {
                let i = (next(&mut s) % len) as usize;
                out[i] ^= 1 << (next(&mut s) % 8);
            }
        }
        1 => {
            let i = (next(&mut s) % len) as usize;
            for b in out
                .iter_mut()
                .skip(i)
                .take(1 + (next(&mut s) % 512) as usize)
            {
                *b = 0;
            }
        }
        2 => {
            for _ in 0..1 + next(&mut s) % 8 {
                let i = (next(&mut s) % len) as usize;
                for b in out
                    .iter_mut()
                    .skip(i)
                    .take(1 + (next(&mut s) % 64) as usize)
                {
                    *b = next(&mut s) as u8;
                }
            }
        }
        3 => {
            // EBML-Kopf, Info und Tracks (Anfang der Datei) gezielt treffen.
            for _ in 0..1 + next(&mut s) % 6 {
                let i = (next(&mut s) % len.min(400)) as usize;
                out[i] = next(&mut s) as u8;
            }
        }
        4 => {
            // Beliebige Elementkennungen und Größen: 0xFF-Folgen (unbekannte Größe) und Startcodes.
            for _ in 0..1 + next(&mut s) % 10 {
                let i = (next(&mut s) % (len - 8)) as usize;
                if next(&mut s).is_multiple_of(2) {
                    out[i..i + 8]
                        .copy_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
                } else {
                    out[i..i + 4].copy_from_slice(&[0, 0, 1, next(&mut s) as u8]);
                }
            }
        }
        5 => {
            let i = (next(&mut s) % len) as usize;
            let end = (i + 1 + (next(&mut s) % 4000) as usize).min(out.len());
            if next(&mut s).is_multiple_of(2) {
                out.drain(i..end);
            } else {
                let chunk = out[i..end].to_vec();
                out.splice(i..i, chunk);
            }
        }
        6 => {
            // Blockköpfe: Spurnummer/Zeit/Flags eines Pakets nach dem ersten Cluster ändern.
            let i = (next(&mut s) % len) as usize;
            if let Some(p) = out[i..].windows(2).position(|w| w[0] == 0xA3) {
                let at = i + p;
                for k in 1..6 {
                    if at + k < out.len() {
                        out[at + k] = next(&mut s) as u8;
                    }
                }
            }
        }
        _ => out.truncate((next(&mut s) % len) as usize),
    }
    out
}

fn run(data: &[u8], mode: Mode, part: Option<(u32, u32)>) -> Result<usize, String> {
    oxiframe_video::hash_video(
        &SliceSource(data),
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
fn mutated_ps_ts_never_panics_or_hangs() {
    let dir =
        TempDir(std::env::temp_dir().join(format!("oxiframe-pst-fuzz-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let clips: Vec<(&str, Vec<u8>)> = [
        ("prog.vob", "vob", "tinterlace=mergex2,fps=25", &[][..]),
        ("prog.ts", "mpegts", "tinterlace=mergex2,fps=25", &[][..]),
        (
            "ilace.ts",
            "mpegts",
            "tinterlace=interleave_top",
            &["-flags", "+ildct+ilme", "-top", "1"][..],
        ),
    ]
    .into_iter()
    .filter_map(|(name, format, vf, extra)| clip(&dir, name, format, vf, extra).map(|d| (name, d)))
    .collect();
    if clips.is_empty() {
        eprintln!("ffmpeg fehlt: Test übersprungen");
        return;
    }
    let copies: u64 = std::env::var("VIDEO_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let (mut ok, mut err) = (0, 0);
    let mut slowest = 0f64;
    for (name, data) in &clips {
        assert!(run(data, Mode::Full, None).is_ok(), "{name} unverstümmelt");
        // Schnitte an vielen Stellen (abgeschnittene Dateien).
        for cut in (0..data.len()).step_by(data.len() / 48 + 1) {
            let _ = catch_unwind(AssertUnwindSafe(|| run(&data[..cut], Mode::Full, None)))
                .unwrap_or_else(|_| panic!("Panik: {name} abgeschnitten bei {cut}"));
        }
        for seed in 0..copies {
            let bad = mutate(data, seed ^ (name.len() as u64) << 32);
            for (mode, part) in [
                (Mode::Full, None),
                (Mode::SkipNonRef, None),
                (Mode::Full, Some((1, 3))),
            ] {
                let t = Instant::now();
                let result = catch_unwind(AssertUnwindSafe(|| run(&bad, mode, part)));
                slowest = slowest.max(t.elapsed().as_secs_f64());
                match result {
                    Ok(Ok(_)) => ok += 1,
                    Ok(Err(_)) => err += 1,
                    Err(_) => panic!("Panik: {name} seed {seed} {mode:?} {part:?}"),
                }
            }
        }
    }
    eprintln!("PS/TS verstümmelt: {ok} Ergebnisse, {err} Fehler, langsamster Lauf {slowest:.2} s");
    assert!(err > 0, "keine verstümmelte Kopie wurde erkannt");
    assert!(slowest < 20.0, "ein Lauf dauerte {slowest} s");
}
