//! Zeitbasis-Tests (F5/F6/F7): Wie verhalten sich Hashing und Alignment, wenn die Zeitachse eines
//! Videos nicht der einfachen Annahme "Frame-Nummer / mittlere Bildrate" entspricht?
//!
//! `hash_video` rechnet `seconds = Frame-Nummer / avg_frame_rate` und ignoriert die Zeitstempel (PTS).
//! Die Tests erzeugen mit `ffmpeg` ein Basisvideo (6 verschiedene Szenen zu je 20 s, 320x240, 25 fps)
//! und Varianten davon, hashen beide (1 Frame/s) und prüfen `align` (Anfrage = Variante, Ziel =
//! Basis): erwartet ein durchgehendes Segment mit Versatz ca. 0 und Grenzen auf 2 s genau.
//!
//! Ohne `ffmpeg`/`ffprobe` im PATH überspringen sich die Tests. Die Videos liegen in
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
            Some(Setup { dir, base })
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
    let s = setup()?;
    let variant = hash_video(&s.dir.join(name), Sampling::default()).expect("hash variant");
    let segments = align(
        &variant,
        &s.base,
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
            "  Anfrage {:.1}..{:.1}, Ziel {:.1}..{:.1}, Versatz {:+.2}, {} Frames, Dichte {:.2}",
            g.query_start,
            g.query_end,
            g.target_start,
            g.target_end,
            g.offset,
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

/// F5: 1 % der Frames fehlen (Zeitstempel mit Lücken, `-fps_mode vfr`).
/// Ursache (gemessen): `ffprobe` meldet für die mp4-Datei `avg_frame_rate` = 25/1, obwohl nur 24,75
/// Frames/s vorliegen (2970 Frames in 119,96 s). `hash_video` teilt durch 25 und ignoriert die PTS;
/// die Hash-Zeit läuft dem echten Zeitstempel 1 % hinterher (1,2 s nach 2 min, 72 s nach 2 h).
#[test]
#[ignore = "bekannte Lücke: Zeit = Frame-Nummer / avg_frame_rate statt PTS (Drift 1 %, 1,2 s in 2 min), gemessen: 2 statt 1 Segment (Anfrage 0..37 s Versatz 0, 41..118 s Versatz +1)"]
fn f5_one_percent_frames_dropped() {
    let Some(o) = run("drop1.mp4") else { return };
    assert_one_segment(&o, o.last_variant_seconds, BASE_SECONDS - 1.0, 1.0);
}

/// F6: 25p-Teil und 50p-Teil hintereinander (gemischte Bildrate). `ffprobe` meldet `avg_frame_rate`
/// = 25/1 (r_frame_rate 75/2); der 50p-Teil läuft in der Hash-Zeit doppelt so lang
/// (letzter Hash bei 179 s statt 119 s).
#[test]
#[ignore = "bekannte Lücke: Zeit = Frame-Nummer / avg_frame_rate statt PTS, gemessen: 17 statt 1 Segment (nur 0..65 s stimmen, danach Versatz -5 bis -56 s, Hash-Zeit des letzten Frames 179 s statt 119 s)"]
fn f6_mixed_frame_rate_25p_50p() {
    let Some(o) = run("mixed.mp4") else { return };
    assert_one_segment(&o, BASE_SECONDS - 1.0, BASE_SECONDS - 1.0, 1.0);
}

/// F7: PAL-Speedup +4,27 % (Zeitachse um den Faktor 1,0427 gestaucht). Die Hash-Zeit stimmt hier
/// (2878 Frames bei 25 fps = 115,1 s), aber die Steigung ist 1,0427 und der Versatz wächst auf 5 s.
#[test]
#[ignore = "bekannte Lücke: Steigung != 1 wird nicht erkannt, gemessen: 4 statt 1 Segment (Versatz 0, +1, +3, +5 s über 115 s)"]
fn f7_pal_speedup() {
    let Some(o) = run("speed.mp4") else { return };
    let q_end = (BASE_SECONDS / SPEEDUP).floor() - 1.0;
    assert_one_segment(&o, q_end, SPEEDUP * q_end, 6.0);
}

/// Zeitstempel mit großem Anfangsversatz (`-output_ts_offset 95400`, 26,5 h): `hash_video` ignoriert
/// die PTS, deshalb darf das nichts ändern.
#[test]
fn large_timestamp_offset_is_harmless() {
    let Some(o) = run("offset.mkv") else { return };
    assert_eq!(o.variant_frames as f64, BASE_SECONDS);
    assert_one_segment(&o, BASE_SECONDS - 1.0, BASE_SECONDS - 1.0, 0.01);
}
