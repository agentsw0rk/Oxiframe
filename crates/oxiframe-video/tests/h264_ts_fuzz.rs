//! Verstümmelte Transportströme mit H.264 (Annex-B) durch den Demuxer, die Pipeline (voll, skip, Teil) und den
//! gespeicherten Index: erwartet wird ein Ergebnis oder ein Fehler als Wert, nie eine Panik, kein Hänger, keine
//! Speicherexplosion. Die Clips entstehen zur Laufzeit mit `ffmpeg`/libx264 (ohne beides übersprungen).
//!
//! `VIDEO_FUZZ=<n>` ändert die Zahl der Kopien je Clip (Standard 150).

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

fn clip(dir: &TempDir, name: &str, vf: &str, extra: &[&str], m2ts: bool) -> Option<Vec<u8>> {
    let out = dir.0.join(name);
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=s=160x96:r=50:d=2")
        .args([
            "-vf", vf, "-c:v", "libx264", "-preset", "veryfast", "-g", "8",
        ])
        .args(["-bf", "2"])
        .args(extra)
        .args(["-f", "mpegts"]);
    if m2ts {
        cmd.args(["-mpegts_m2ts_mode", "1"]);
    }
    let ok = cmd.arg(&out).status().is_ok_and(|s| s.success());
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

fn mutate(data: &[u8], stride: usize, seed: u64) -> Vec<u8> {
    let mut s = seed;
    let mut out = data.to_vec();
    let len = out.len() as u64;
    let packets = (out.len() / stride) as u64;
    match next(&mut s) % 10 {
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
            // Nutzdaten zufälliger Pakete (Elementarstrom) durch Zufallsbytes ersetzen, Köpfe heil lassen.
            for _ in 0..1 + next(&mut s) % 8 {
                let p = (next(&mut s) % packets) as usize;
                let from = p * stride + stride - 188 + 12;
                for b in out.iter_mut().skip(from).take(160) {
                    *b = next(&mut s) as u8;
                }
            }
        }
        3 => {
            // Startcodes und NAL-Köpfe einstreuen.
            for _ in 0..1 + next(&mut s) % 10 {
                let p = (next(&mut s) % packets) as usize;
                let at = p * stride + stride - 188 + 12 + (next(&mut s) % 150) as usize;
                if at + 5 < out.len() {
                    let t = next(&mut s) as u8;
                    out[at..at + 5].copy_from_slice(&[0, 0, 1, t, next(&mut s) as u8]);
                }
            }
        }
        4 => {
            // Pakete löschen oder verdoppeln.
            let p = (next(&mut s) % packets) as usize;
            let n = 1 + (next(&mut s) % 6) as usize;
            let (a, b) = (p * stride, ((p + n) * stride).min(out.len()));
            if next(&mut s).is_multiple_of(2) {
                out.drain(a..b);
            } else {
                let chunk = out[a..b].to_vec();
                out.splice(a..a, chunk);
            }
        }
        5 => {
            // Transportkopf: PID, Zähler, Adaptation.
            for _ in 0..1 + next(&mut s) % 6 {
                let p = (next(&mut s) % packets) as usize;
                let at = p * stride + stride - 188 + 1 + (next(&mut s) % 3) as usize;
                out[at] = next(&mut s) as u8;
            }
        }
        6 => {
            // PES-Kopf: Länge, Flags, Zeitstempel (PES-Anfänge suchen).
            for _ in 0..1 + next(&mut s) % 6 {
                let from = (next(&mut s) % len) as usize;
                if let Some(q) = out[from..].windows(4).position(|w| w == [0, 0, 1, 0xE0]) {
                    let at = from + q + 4 + (next(&mut s) % 14) as usize;
                    if at < out.len() {
                        out[at] = next(&mut s) as u8;
                    }
                }
            }
        }
        7 => {
            // SPS/PPS/Slice-Köpfe treffen: Bytes hinter NAL-Startcodes verändern.
            for _ in 0..1 + next(&mut s) % 8 {
                let from = (next(&mut s) % len) as usize;
                if let Some(q) = out[from..].windows(4).position(|w| w[..3] == [0, 0, 1]) {
                    let at = from + q + 3 + (next(&mut s) % 12) as usize;
                    if at < out.len() {
                        out[at] ^= 1 << (next(&mut s) % 8);
                    }
                }
            }
        }
        8 => {
            let i = (next(&mut s) % len) as usize;
            let end = (i + 1 + (next(&mut s) % 4000) as usize).min(out.len());
            let chunk = out[i..end].to_vec();
            out.splice(i..i, chunk);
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

/// Index des unverstümmelten Clips auf die verstümmelte Datei anwenden.
fn run_indexed(
    index: &[u8],
    data: &[u8],
    mode: Mode,
    part: Option<(u32, u32)>,
) -> Result<usize, String> {
    oxiframe_video::hash_video_indexed(
        &SliceSource(data),
        index,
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
fn mutated_h264_ts_never_panics_or_hangs() {
    let dir =
        TempDir(std::env::temp_dir().join(format!("oxiframe-h264ts-fuzz-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let clips: Vec<(&str, usize, Vec<u8>)> = [
        ("prog.ts", "fps=25", &[][..], false, 188),
        ("prog.m2ts", "fps=25", &[][..], true, 192),
        (
            "cavlc.ts",
            "fps=25",
            &[
                "-coder",
                "0",
                "-profile:v",
                "main",
                "-x264-params",
                "slices=3",
            ][..],
            false,
            188,
        ),
        (
            "ilace.ts",
            "interlace=scan=tff,fps=25",
            &["-flags", "+ildct+ilme", "-x264-params", "tff=1"][..],
            false,
            188,
        ),
    ]
    .into_iter()
    .filter_map(|(name, vf, extra, m2ts, stride)| {
        clip(&dir, name, vf, extra, m2ts).map(|d| (name, stride, d))
    })
    .collect();
    if clips.is_empty() {
        eprintln!("ffmpeg/libx264 fehlt: Test übersprungen");
        return;
    }
    let copies: u64 = std::env::var("VIDEO_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);
    let (mut ok, mut err) = (0, 0);
    let mut slowest = 0f64;
    for (name, stride, data) in &clips {
        assert!(run(data, Mode::Full, None).is_ok(), "{name} unverstümmelt");
        let index = oxiframe_video::index::create(&SliceSource(data))
            .unwrap_or_else(|e| panic!("{name}: Index: {e}"));
        // Schnitte an vielen Stellen (abgeschnittene Dateien).
        for cut in (0..data.len()).step_by(data.len() / 48 + 1) {
            let _ = catch_unwind(AssertUnwindSafe(|| run(&data[..cut], Mode::Full, None)))
                .unwrap_or_else(|_| panic!("Panik: {name} abgeschnitten bei {cut}"));
        }
        for seed in 0..copies {
            let bad = mutate(data, *stride, seed ^ (name.len() as u64) << 32);
            for (mode, part) in [
                (Mode::Full, None),
                (Mode::SkipNonRef, None),
                (Mode::Full, Some((1, 3))),
                (Mode::SkipNonRef, Some((2, 4))),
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
            // Gleiche Datei mit dem Index des Originals.
            let t = Instant::now();
            let result = catch_unwind(AssertUnwindSafe(|| {
                run_indexed(&index, &bad, Mode::SkipNonRef, Some((1, 3)))
            }));
            slowest = slowest.max(t.elapsed().as_secs_f64());
            match result {
                Ok(Ok(_)) => ok += 1,
                Ok(Err(_)) => err += 1,
                Err(_) => panic!("Panik (Index): {name} seed {seed}"),
            }
            // Index selbst aus der verstümmelten Datei erzeugen.
            let created = catch_unwind(AssertUnwindSafe(|| {
                oxiframe_video::index::create(&SliceSource(&bad))
            }));
            assert!(
                created.is_ok(),
                "Panik (Index erzeugen): {name} seed {seed}"
            );
        }
    }
    eprintln!(
        "H.264-TS verstümmelt: {ok} Ergebnisse, {err} Fehler, langsamster Lauf {slowest:.2} s"
    );
    assert!(err > 0, "keine verstümmelte Kopie wurde erkannt");
    assert!(slowest < 20.0, "ein Lauf dauerte {slowest} s");
}
