//! Zeitbasis-Tests (F5/F6/F7): Wie verhalten sich Hashing und Alignment, wenn die Zeitachse eines
//! Videos nicht der einfachen Annahme "Frame-Nummer / mittlere Bildrate" entspricht?
//!
//! `hash_video` (reine Rust-Kette) nimmt die Zeit aus den Zeitstempeln (PTS aus dem Demuxer,
//! Frame 0 = 0 s); nur wenn sie unbrauchbar sind, gilt `Frame-Nummer / Bildrate`.
//! Die Tests erzeugen mit `ffmpeg` ein Basisvideo (6 verschiedene Szenen zu je 20 s, 320x240, 25 fps)
//! und Varianten davon, hashen beide (1 Frame/s) und prüfen `align` (Anfrage = Variante, Ziel =
//! Basis): erwartet ein durchgehendes Segment mit Versatz ca. 0 und Grenzen auf 2 s genau.
//!
//! ffmpeg dient hier nur als Werkzeug, um die Clips zu erzeugen (die CLI braucht es nicht). Ohne `ffmpeg`/`ffprobe`
//! im PATH überspringen sich die Tests mit Hinweis; die Ablehnung nicht unterstützter Container prüft zusätzlich
//! `golden_avi_is_rejected_by_name` ohne ffmpeg am eingecheckten Golden-Clip. Die Videos liegen in
//! `$TMPDIR/oxiframe-time-base` und werden wiederverwendet.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use oxiframe::align::{AlignConfig, Segment, align};
use oxiframe::hash::{FrameHash, hash_video};
use oxiframe::ingest::Sampling;
use oxiframe::matching::MatchConfig;

const SCENE_SECONDS: usize = 20;
const BASE_SECONDS: f64 = 120.0;
const SPEEDUP: f64 = 1.0427;

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .output()
        .expect("ffmpeg starten");
    assert!(
        out.status.success(),
        "ffmpeg {args:?} fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Setup {
    dir: PathBuf,
    base: Vec<FrameHash>,
    /// Basisvideo dicht gehasht (alle 0,2 s), als Ziel für Anfragen mit Abtastphase.
    dense: Vec<FrameHash>,
}

/// Erzeugt (einmal je Prozess) die Videos und hasht das Basisvideo. `None` ohne ffmpeg.
fn setup() -> Option<&'static Setup> {
    static SETUP: OnceLock<Option<Setup>> = OnceLock::new();
    SETUP
        .get_or_init(|| {
            if !have("ffmpeg") || !have("ffprobe") {
                eprintln!("ffmpeg/ffprobe nicht gefunden, Zeitbasis-Tests übersprungen");
                return None;
            }
            let dir = std::env::temp_dir().join("oxiframe-time-base");
            std::fs::create_dir_all(&dir).expect("Ordner anlegen");
            make_videos(&dir);
            let base = hash_video(&dir.join("base.mp4"), Sampling::default()).expect("hash base");
            check_scenes_distinguishable(&base);
            let dense = hash_video(
                &dir.join("base.mp4"),
                Sampling {
                    seconds_per_hash: 0.2,
                    downsample: None,
                },
            )
            .expect("hash base dense");
            Some(Setup { dir, base, dense })
        })
        .as_ref()
}

fn make_videos(dir: &Path) {
    let p = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let ready = |name: &str| std::fs::metadata(dir.join(name)).is_ok_and(|m| m.len() > 0);
    let size = "size=320x240:rate=25";
    // Nur langsam veränderliche Szenen (Mandelbrot-Zoom an verschiedenen Stellen): Bei Szenen wie
    // `life` oder `cellauto` ändert sich der Inhalt von Frame zu Frame völlig, dann findet schon eine
    // Abtastphase von 0,5 s keinen Treffer mehr, und die Tests würden das statt der Zeitbasis messen.
    let scene = |x: &str, y: &str, start: &str, end: &str| {
        format!(
            "mandelbrot={size}:start_x={x}:start_y={y}:start_scale={start}:end_scale={end}:end_pts=3000:maxiter=200"
        )
    };
    let scenes = [
        scene("-0.7436", "0.1318", "3", "0.001"),
        scene("-1.25", "0.02", "1", "0.0001"),
        scene("0.28", "0.008", "2", "0.0005"),
        scene("-0.16", "1.0405", "0.5", "0.0002"),
        scene("-1.7685", "0.0011", "0.3", "0.00005"),
        scene("0.3602", "-0.6413", "0.4", "0.0001"),
    ];
    let x264 = [
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "18",
        "-pix_fmt",
        "yuv420p",
    ];
    if !ready("base.mp4") {
        let mut args: Vec<String> = Vec::new();
        for s in &scenes {
            args.extend([
                "-t".into(),
                SCENE_SECONDS.to_string(),
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                s.clone(),
            ]);
        }
        let n = scenes.len();
        let inputs: String = (0..n).map(|i| format!("[{i}:v]")).collect();
        args.extend([
            "-filter_complex".into(),
            format!("{inputs}concat=n={n}:v=1:a=0"),
        ]);
        args.extend(x264.iter().map(|s| s.to_string()));
        args.push(p("base.mp4"));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        ffmpeg(&refs);
    }
    let base = p("base.mp4");
    if !ready("drop1.mp4") {
        let mut a = vec![
            "-i",
            &base,
            "-vf",
            "select='mod(n,100)'",
            "-fps_mode",
            "vfr",
        ];
        a.extend(x264);
        let out = p("drop1.mp4");
        a.push(&out);
        ffmpeg(&a);
    }
    if !ready("mixed.mp4") {
        let mut a = vec![
            "-i",
            &base,
            "-filter_complex",
            "[0:v]split[a][b];[a]trim=0:60,setpts=PTS-STARTPTS[a1];\
             [b]trim=60:120,setpts=PTS-STARTPTS,fps=50[b1];[a1][b1]concat=n=2:v=1:a=0",
            "-fps_mode",
            "vfr",
        ];
        a.extend(x264);
        let out = p("mixed.mp4");
        a.push(&out);
        ffmpeg(&a);
    }
    if !ready("speed.mp4") {
        let filter = format!("setpts=PTS/{SPEEDUP}");
        let mut a = vec!["-i", &base, "-vf", &filter, "-fps_mode", "vfr"];
        a.extend(x264);
        let out = p("speed.mp4");
        a.push(&out);
        ffmpeg(&a);
    }
    // Zwei Hälften (neu kodiert, gleicher Inhalt wie base.mp4), in mpegts mit verschiedenen
    // Zeitstempel-Versätzen aneinandergehängt. ffmpeg glättet Sprünge in mpegts beim Lesen selbst.
    let (half_a, half_b) = (p("half_a.mp4"), p("half_b.mp4"));
    if !ready("half_a.mp4") || !ready("half_b.mp4") {
        let mut a = vec!["-i", &base, "-t", "60"];
        a.extend(x264);
        a.push(&half_a);
        ffmpeg(&a);
        let mut a = vec!["-i", &base, "-ss", "60", "-t", "60"];
        a.extend(x264);
        a.push(&half_b);
        ffmpeg(&a);
    }
    for (name, offset_a, offset_b) in [
        ("wrap.ts", "95420", "95420"),
        ("fwd.ts", "10", "5000"),
        ("back.ts", "5000", "10"),
    ] {
        if ready(name) {
            continue;
        }
        let (pa, pb) = (p(&format!("a_{name}")), p(&format!("b_{name}")));
        ffmpeg(&[
            "-i",
            &half_a,
            "-c",
            "copy",
            "-output_ts_offset",
            offset_a,
            &pa,
        ]);
        ffmpeg(&[
            "-i",
            &half_b,
            "-c",
            "copy",
            "-output_ts_offset",
            offset_b,
            &pb,
        ]);
        ffmpeg(&["-i", &format!("concat:{pa}|{pb}"), "-c", "copy", &p(name)]);
    }
    // Sprung der Zeitstempel um +3600 s mitten im Video (mkv, ffmpeg glättet das nicht).
    if !ready("jump.mkv") {
        let mut a = vec![
            "-i",
            &base,
            "-vf",
            "setpts='if(gte(N,1500),PTS+3600/TB,PTS)'",
            "-fps_mode",
            "passthrough",
        ];
        a.extend(x264);
        let out = p("jump.mkv");
        a.push(&out);
        ffmpeg(&a);
    }
    if !ready("offset.mkv") {
        let out = p("offset.mkv");
        ffmpeg(&[
            "-i",
            &base,
            "-c",
            "copy",
            "-output_ts_offset",
            "95400",
            &out,
        ]);
    }
}

/// Die Szenen müssen untereinander unterscheidbar sein, sonst sagen die Tests nichts aus.
fn check_scenes_distinguishable(base: &[FrameHash]) {
    let scene = |f: &FrameHash| (f.seconds / SCENE_SECONDS as f64) as usize;
    let mut min = u32::MAX;
    for a in base {
        for b in base {
            if scene(a) != scene(b) {
                min = min.min(a.hash.distance(&b.hash));
            }
        }
    }
    println!(
        "Basisvideo: {} Frames, kleinste Distanz zwischen verschiedenen Szenen: {min}",
        base.len()
    );
    assert!(
        min > MatchConfig::default().max_distance,
        "Szenen nicht unterscheidbar (kleinste Distanz {min})"
    );
}

fn probe_duration(path: &Path) -> String {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

struct Outcome {
    segments: Vec<Segment>,
    variant_frames: usize,
    last_variant_seconds: f64,
}

fn run(name: &str) -> Option<Outcome> {
    run_against(name, |s| &s.base)
}

fn run_against(name: &str, target: impl Fn(&Setup) -> &[FrameHash]) -> Option<Outcome> {
    let s = setup()?;
    let variant = hash_video(&s.dir.join(name), Sampling::default()).expect("hash variant");
    let segments = align(
        &variant,
        target(s),
        MatchConfig::default(),
        AlignConfig::default(),
    )
    .unwrap();
    let last = variant.last().unwrap().seconds;
    println!(
        "{name}: {} Frames, letzte Hash-Zeit {last:.2} s, Dauer laut ffprobe {}, {} Segment(e)",
        variant.len(),
        probe_duration(&s.dir.join(name)),
        segments.len()
    );
    for g in &segments {
        println!(
            "  Anfrage {:.1}..{:.1}, Ziel {:.1}..{:.1}, Versatz {:+.2}, Tempo {:.4}, {} Frames, Dichte {:.2}",
            g.query_start,
            g.query_end,
            g.target_start,
            g.target_end,
            g.offset,
            g.speed,
            g.matches,
            g.density
        );
    }
    Some(Outcome {
        segments,
        variant_frames: variant.len(),
        last_variant_seconds: last,
    })
}

/// Erwartet: ein Segment, Versatz innerhalb `max_offset`, Grenzen auf 2 s genau gegen
/// (Anfrage 0..`q_end`, Ziel 0..`t_end`).
fn assert_one_segment(o: &Outcome, q_end: f64, t_end: f64, max_offset: f64) {
    assert_eq!(o.segments.len(), 1, "Segmente: {:?}", o.segments);
    let s = &o.segments[0];
    assert!(s.offset.abs() <= max_offset, "Versatz {:+.2}", s.offset);
    for (got, want, what) in [
        (s.query_start, 0.0, "Anfrage-Anfang"),
        (s.query_end, q_end, "Anfrage-Ende"),
        (s.target_start, 0.0, "Ziel-Anfang"),
        (s.target_end, t_end, "Ziel-Ende"),
    ] {
        assert!(
            (got - want).abs() <= 2.0,
            "{what}: {got:.1} statt {want:.1}"
        );
    }
}

/// Kontrolle: Basis gegen Basis, und die Szenen sind unterscheidbar.
#[test]
fn control_base_against_itself() {
    let Some(s) = setup() else { return };
    let seg = align(
        &s.base,
        &s.base,
        MatchConfig::default(),
        AlignConfig::default(),
    )
    .unwrap();
    assert_eq!(seg.len(), 1, "{seg:?}");
    assert!(seg[0].offset.abs() < 1e-9);
    assert_eq!(seg[0].matches, s.base.len());
}

/// Kontrolle: konstante Bildrate. Frame-Nummern und Zeiten sind exakt k·N/Rate (N = 25), Frame 0 = 0 s.
#[test]
fn constant_rate_times_are_exact() {
    let Some(s) = setup() else { return };
    assert_eq!(s.base.len(), BASE_SECONDS as usize);
    for (k, f) in s.base.iter().enumerate() {
        assert_eq!(f.frame, 25 * k as u64);
        assert!(
            (f.seconds - k as f64).abs() < 1e-9,
            "Frame {k}: {} s",
            f.seconds
        );
    }
    // Dichte Abtastung: N = 5, Zeit k·0,2 s.
    for (k, f) in s.dense.iter().enumerate() {
        assert_eq!(f.frame, 5 * k as u64);
        assert!((f.seconds - 0.2 * k as f64).abs() < 1e-9);
    }
}

/// F5: 1 % der Frames fehlen (Zeitstempel mit Lücken, `-fps_mode vfr`). `ffprobe` meldet
/// `r_frame_rate` = 25/1, aber `avg_frame_rate` = 74250/2999 (24,76); mit der Zeit aus den PTS
/// gibt es keine Drift mehr. Das Ziel wird dicht gehasht (0,2 s): Die Anfrage nimmt jeden 24. Frame
/// der Variante, die Ziel-Frames liegen anders, sodass bei 1 Hash/s die Abtastphase (bis 0,5 s)
/// einzelne Treffer kostet; das ist kein Zeitbasis-Problem.
#[test]
fn f5_one_percent_frames_dropped() {
    let Some(o) = run_against("drop1.mp4", |s| &s.dense) else {
        return;
    };
    assert_one_segment(&o, o.last_variant_seconds, BASE_SECONDS - 1.0, 0.3);
}

/// F6: 25p-Teil und 50p-Teil hintereinander (gemischte Bildrate). `ffprobe`: `r_frame_rate` = 25/1,
/// `avg_frame_rate` = 75/2 (37,5, nur die Mittelung). Mit der Zeit aus den PTS liegt der letzte
/// Hash bei ca. 119,5 s (früher 179 s). N = 37 (avg 37,5): 1,48 s Abstand im 25p-Teil; wie bei F5
/// ist das Ziel dicht gehasht, sonst kostet die Abtastphase Treffer (Lücke 37..41 s, 2 Segmente).
#[test]
fn f6_mixed_frame_rate_25p_50p() {
    let Some(o) = run_against("mixed.mp4", |s| &s.dense) else {
        return;
    };
    assert!(
        (o.last_variant_seconds - 119.5).abs() < 1.0,
        "letzte Hash-Zeit {}",
        o.last_variant_seconds
    );
    assert_one_segment(&o, BASE_SECONDS - 1.0, BASE_SECONDS - 1.0, 0.1);
}

/// F7: PAL-Speedup +4,27 % (Zeitachse um den Faktor 1,0427 gestaucht). Die Hash-Zeit stimmt hier
/// (2878 Frames bei 25 fps = 115,1 s), aber die Steigung ist 1,0427 und der Versatz wächst auf 5 s.
/// Erwartet: ein Segment mit Tempo 1,0427 (früher 4 Segmente mit Versatz 0, +1, +3, +5 s).
#[test]
fn f7_pal_speedup() {
    let Some(o) = run("speed.mp4") else { return };
    let q_end = (BASE_SECONDS / SPEEDUP).floor() - 1.0;
    assert_one_segment(&o, q_end, SPEEDUP * q_end, 6.0);
    let speed = o.segments[0].speed;
    assert!((speed - SPEEDUP).abs() < 0.01, "Tempo {speed:.4}");
}

/// Zeitstempel mit großem Anfangsversatz (`-output_ts_offset 95400`, 26,5 h): Frame 0 zählt als 0 s,
/// der Versatz darf nichts ändern.
#[test]
fn large_timestamp_offset_is_harmless() {
    let Some(o) = run("offset.mkv") else { return };
    assert_eq!(o.variant_frames as f64, BASE_SECONDS);
    assert_one_segment(&o, BASE_SECONDS - 1.0, BASE_SECONDS - 1.0, 0.01);
}

/// Zeitstempel-Probleme, die genau ein Segment mit Versatz < 0,1 s ergeben müssen.
#[test]
fn timestamp_oddities_give_one_segment() {
    for name in [
        "wrap.ts",  // 33-Bit-Überlauf der mpegts-Zeitstempel (Offset 95420 s)
        "fwd.ts",   // Sprung vorwärts zwischen den Hälften
        "back.ts",  // Sprung rückwärts zwischen den Hälften
        "jump.mkv", // Sprung +3600 s im mkv (von ffmpeg nicht geglättet, wird repariert)
    ] {
        let Some(o) = run(name) else { return };
        assert_eq!(o.variant_frames as f64, BASE_SECONDS, "{name}");
        assert!(
            o.last_variant_seconds > 118.0 && o.last_variant_seconds < 121.0,
            "{name}: letzte Hash-Zeit {}",
            o.last_variant_seconds
        );
        assert_one_segment(&o, BASE_SECONDS - 1.0, BASE_SECONDS - 1.0, 0.1);
    }
}

/// Die CLI hasht nur mit der reinen Rust-Kette (`docs/plan-ohne-ffmpeg.md`). Ein roher Elementarstrom (ohne
/// Container-Zeitstempel) und AVI (B-Frames) werden benannt abgelehnt (`unsupported:container`), statt zu raten.
/// ffmpeg erzeugt hier nur zwei kleine Clips (3 s) als Werkzeug; ohne ffmpeg überspringt sich der Test.
#[test]
fn raw_h264_and_avi_are_rejected_by_name() {
    if !have("ffmpeg") {
        eprintln!("ffmpeg nicht gefunden (nur zum Erzeugen der Clips), übersprungen");
        return;
    }
    let dir = std::env::temp_dir().join("oxiframe-time-base-reject");
    std::fs::create_dir_all(&dir).expect("Ordner anlegen");
    let src = "mandelbrot=size=320x240:rate=25";
    let x264 = [
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
    ];
    let raw = dir.join("raw.h264");
    let avi = dir.join("bf.avi");
    let (raw_s, avi_s) = (raw.to_string_lossy(), avi.to_string_lossy());
    let mut a = vec!["-t", "3", "-f", "lavfi", "-i", src];
    a.extend(x264);
    a.extend(["-f", "h264", &raw_s]);
    ffmpeg(&a);
    let mut a = vec!["-t", "3", "-f", "lavfi", "-i", src];
    a.extend(x264);
    a.extend(["-bf", "2", &avi_s]);
    ffmpeg(&a);
    for path in [raw, avi] {
        let error = hash_video(&path, Sampling::default()).expect_err("abgelehnt");
        let text = format!("{error:#}");
        assert!(text.contains("unsupported:container"), "{path:?}: {text}");
    }
}

/// Wie oben, aber ohne ffmpeg: der eingecheckte Golden-Clip `reject_mpeg4.avi` (MPEG-4 ASP in AVI).
#[test]
fn golden_avi_is_rejected_by_name() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/clips/reject_mpeg4.avi");
    let error = hash_video(&path, Sampling::default()).expect_err("abgelehnt");
    let text = format!("{error:#}");
    assert!(text.contains("unsupported:container"), "{text}");
}
