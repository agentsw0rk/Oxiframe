//! Parallele Teile in der CLI (Schritt 5 in `docs/plan-ohne-ffmpeg.md`): Die Ausgabe von `oxiframe hash` ist für
//! `--threads` 1, 2, 4 und 8 byte-gleich zu den Golden-Dateien. Die Golden-Clips sind kurz; die versteckte
//! Umgebungsvariable `OXIFRAME_MIN_PACKETS_FOR_PARTS=1` senkt die Untergrenze (600 Pakete), damit der parallele Pfad
//! wirklich läuft (`OXIFRAME_VERBOSE=1` meldet ihn auf stderr). Dazu Rückfall bei Ablehnung, Bilder an `on_frame`
//! (Skalierung 64 und 128), Rangfolge von Option und Umgebungsvariable. Die CLI läuft mit leerem `PATH`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use oxiframe::ingest::{Decode, Frame, Sampling, for_each_frame};

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// Startet die CLI mit leerem `PATH`; `env` kommt dazu.
fn cli(args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oxiframe"))
        .env_clear()
        .env("PATH", "/nonexistent-oxiframe-test")
        .envs(env.iter().copied())
        .args(args)
        .output()
        .expect("oxiframe starten")
}

/// Wie `cli`, mit gesenkter Untergrenze und Meldungen auf stderr.
fn cli_parts(args: &[&str], threads: &str) -> Output {
    let mut all = vec!["--threads", threads];
    all.extend_from_slice(args);
    cli(
        &all,
        &[
            ("OXIFRAME_MIN_PACKETS_FOR_PARTS", "1"),
            ("OXIFRAME_VERBOSE", "1"),
        ],
    )
}

/// Zerlegt `<clip>.sph<S>[.ds<N>].json` in Clip, Sekunden und Skalierung.
fn parse_name(name: &str) -> Option<(&str, &str, Option<&str>)> {
    let stem = name.strip_suffix(".json")?;
    let (clip, rest) = stem.split_once(".sph")?;
    match rest.split_once(".ds") {
        Some((s, n)) => Some((clip, s, Some(n))),
        None => Some((clip, rest, None)),
    }
}

#[test]
fn golden_is_byte_identical_for_1_2_4_8_threads() {
    let mut checked = 0;
    let mut parallel_runs = 0;
    for entry in fs::read_dir(golden().join("expected")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if name.ends_with(".ffmpeg.json") {
            continue;
        }
        let Some((clip, sph, ds)) = parse_name(&name) else {
            continue;
        };
        let clip_path = golden().join("clips").join(clip);
        let expected = fs::read(&path).unwrap();
        for threads in ["1", "2", "4", "8"] {
            let mut args = vec!["--seconds-per-hash", sph];
            if let Some(n) = ds {
                args.extend(["--downsample", n]);
            }
            args.extend(["hash", clip_path.to_str().unwrap()]);
            let out = cli_parts(&args, threads);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{name} -j{threads}: {stderr}");
            assert_eq!(
                out.stdout, expected,
                "{name} mit {threads} Threads weicht von der Golden-Datei ab ({stderr})"
            );
            parallel_runs += usize::from(stderr.contains(&format!("{threads} Threads, ")));
            checked += 1;
        }
    }
    assert!(checked >= 240, "nur {checked} Läufe geprüft");
    // 3 von 4 Threadzahlen laufen parallel (1 einkernig); alle Golden-Fälle haben Teile erreicht.
    assert_eq!(parallel_runs * 4, checked * 3, "nicht alle Läufe parallel");
}

#[test]
fn rejected_clips_give_the_same_error_with_parts() {
    for (clip, reason) in [
        ("reject_444.mp4", "unsupported:pix_fmt"),
        ("reject_hevc.ts", "unsupported:codec"),
        ("reject_mpeg4.avi", "unsupported:container"),
    ] {
        let path = golden().join("clips").join(clip);
        let args = ["--seconds-per-hash", "1", "hash", path.to_str().unwrap()];
        let single = cli_parts(&args, "1");
        assert_eq!(single.status.code(), Some(3), "{clip}");
        for threads in ["2", "4", "8"] {
            let out = cli_parts(&args, threads);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(3), "{clip} {threads}: {stderr}");
            assert!(out.stdout.is_empty());
            assert!(stderr.contains(reason), "{clip} {threads}: {stderr}");
            // Dieselbe Meldung wie einkernig (die Zeile `Error: ...`).
            let last = |o: &Output| {
                String::from_utf8_lossy(&o.stderr)
                    .lines()
                    .rfind(|l| l.starts_with("Error:"))
                    .map(str::to_owned)
            };
            assert_eq!(last(&out), last(&single), "{clip} {threads}");
        }
    }
    // Der Fall `reject_444.mp4` scheitert schon im ersten Teil: Der Rückfall ist sichtbar.
    let path = golden().join("clips/reject_444.mp4");
    let out = cli_parts(&["hash", path.to_str().unwrap()], "4");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("parallele Teile verworfen"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn have_ffmpeg() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn pts_poc_mismatch_clip_equals_the_single_core_result() {
    // B-Bilder mit PTS == DTS: Teile und Überspringen lehnen mit `pts_poc_mismatch` ab, der Voll-Lauf mit
    // `pts_not_monotonic`. Mit Rückfall muss das Ergebnis das des einkernigen Laufs sein.
    if !have_ffmpeg() {
        eprintln!("ffmpeg fehlt: Test übersprungen (er erzeugt den Clip nur als Werkzeug)");
        return;
    }
    let dir = std::env::temp_dir().join(format!("oxiframe-cli-threads-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let bad = dir.join("b3dts.mkv");
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y", "-i"])
        .arg(golden().join("clips/h264_b3.mkv"))
        .args(["-c", "copy", "-bsf:v", "setts=pts=DTS"])
        .arg(&bad)
        .status()
        .unwrap();
    assert!(status.success());
    let args = ["--seconds-per-hash", "0.2", "hash", bad.to_str().unwrap()];
    let single = cli_parts(&args, "1");
    let single_err = String::from_utf8_lossy(&single.stderr).into_owned();
    assert!(!single.status.success(), "{single_err}");
    assert!(single_err.contains("pts_not_monotonic"), "{single_err}");
    for threads in ["2", "4", "8"] {
        let out = cli_parts(&args, threads);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), single.status.code(), "{threads}: {err}");
        assert_eq!(out.stdout, single.stdout);
        assert!(err.contains("pts_not_monotonic"), "{threads}: {err}");
        assert!(
            err.contains("parallele Teile verworfen"),
            "{threads}: {err}"
        );
        assert!(err.contains("pts_poc_mismatch"), "{threads}: {err}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// Hashes (JSON), Zeiten und Bilder (Nummer, Bytes).
type Run = (String, Vec<f64>, Vec<(u64, Vec<u8>)>);

/// Bilder und Hashes über `for_each_frame` mit `on_frame`.
fn with_images(clip: &str, size: u32, sph: f64, decode: Decode) -> Run {
    let sampling = Sampling {
        seconds_per_hash: sph,
        downsample: Some((size, size)),
    };
    let mut images = Vec::new();
    let result = for_each_frame(
        &golden().join("clips").join(clip),
        sampling,
        decode,
        Some(&mut |f: Frame| {
            assert_eq!(f.image.dimensions(), (size, size));
            images.push((f.number, f.image.into_raw()));
        }),
    )
    .unwrap();
    (
        serde_json::to_string(&result.hashes).unwrap(),
        result.times,
        images,
    )
}

#[test]
fn on_frame_images_are_identical_for_1_and_4_threads() {
    let parts = |threads| Decode {
        min_packets: 1,
        ..Decode::fixed(threads)
    };
    for clip in ["h264_b3.mp4", "h264_b3.ts", "mpeg2.ts", "hevc_main.mp4"] {
        for size in [64, 128] {
            for sph in [0.2, 1.0] {
                let one = with_images(clip, size, sph, Decode::default());
                assert!(!one.2.is_empty());
                assert!(one.2.windows(2).all(|w| w[0].0 < w[1].0));
                for threads in [2, 4, 8] {
                    let many = with_images(clip, size, sph, parts(threads));
                    assert_eq!(many, one, "{clip} {size} sph {sph} mit {threads} Threads");
                }
            }
        }
    }
}

#[test]
fn threads_option_beats_the_environment_variable() {
    let clip = golden().join("clips/h264_b3.mp4");
    let clip = clip.to_str().unwrap();
    let mut env = vec![
        ("OXIFRAME_MIN_PACKETS_FOR_PARTS", "1"),
        ("OXIFRAME_VERBOSE", "1"),
    ];
    let stderr = |args: &[&str], env: &[(&str, &str)]| {
        let out = cli(args, env);
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    // Nur die Umgebungsvariable.
    env.push(("OXIFRAME_THREADS", "2"));
    assert!(stderr(&["hash", clip], &env).contains("2 Threads, 8 Teile"));
    // Die Option hat Vorrang.
    assert!(stderr(&["--threads", "3", "hash", clip], &env).contains("3 Threads, 12 Teile"));
    // Ohne beides: min(Kerne, 8); bei nur einem Kern einkernig ohne Meldung.
    env.pop();
    let available = std::thread::available_parallelism().map_or(1, |n| n.get());
    let expected = available.min(8);
    let err = stderr(&["hash", clip], &env);
    if expected > 1 {
        assert!(
            err.contains(&format!("{expected} Threads, {} Teile", 4 * expected)),
            "{err}"
        );
    } else {
        assert!(!err.contains("Threads, "), "{err}");
    }
    // `--threads 1`: einkernig, keine Teile.
    assert!(!stderr(&["--threads", "1", "hash", clip], &env).contains("Threads, "));
    // Ohne `OXIFRAME_VERBOSE` bleibt stderr im Normalbetrieb leer.
    let quiet = cli(&["--threads", "4", "hash", clip], &[]);
    assert!(quiet.status.success());
    assert!(quiet.stderr.is_empty(), "{:?}", quiet.stderr);
}

#[test]
fn invalid_thread_counts_are_usage_errors() {
    let clip = golden().join("clips/h264_b3.mp4");
    let clip = clip.to_str().unwrap();
    for bad in ["0", "-1", "x", "", "1.5"] {
        let arg = format!("--threads={bad}");
        let out = cli(&[arg.as_str(), "hash", clip], &[]);
        assert_eq!(out.status.code(), Some(2), "--threads {bad:?}");
        assert!(out.stdout.is_empty());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("--threads"), "{err}");
    }
    let out = cli(&["hash", clip], &[("OXIFRAME_THREADS", "0")]);
    assert_eq!(out.status.code(), Some(2));
    let out = cli(&["hash", clip], &[("OXIFRAME_THREADS", "viele")]);
    assert_eq!(out.status.code(), Some(2));
    // Die Option gilt auch hinter dem Unterbefehl (`global`).
    let out = cli(&["hash", clip, "--threads", "2"], &[]);
    assert!(out.status.success());
}
