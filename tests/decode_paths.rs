//! Vergleich der beiden Dekodierwege in `ingest`: YUV-Weg (SIMD-Dekodierung, Umrechnung in Rust) und
//! alter Weg (`-cpuflags 0`, `scale=lanczos,format=rgb24`).
//!
//! Beide müssen byte-gleiche RGB-Frames, gleiche Hashes und gleiche Zeiten liefern. Außerdem wird
//! geprüft, dass die Wahl des Wegs ([`plan_decode`]) stimmt: Rückfall auf den alten Weg bei
//! ungeraden Größen, anderen Pixelformaten, Skalierung, Drehung, Interlacing, unbekannter Farbmatrix.
//!
//! Ohne `ffmpeg`/`ffprobe` im PATH überspringen sich die Tests. Erzeugte Videos liegen in
//! `$TMPDIR/oxiframe-decode-paths` und werden wiederverwendet.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe::hash::hash_image;
use oxiframe::ingest::{
    DecodePlan, LEGACY_ENV, Sampling, for_each_frame_with, frame_rate, plan_decode,
};

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn tools() -> bool {
    let ok = have("ffmpeg") && have("ffprobe");
    if !ok {
        eprintln!("ffmpeg/ffprobe nicht gefunden, übersprungen");
    }
    ok
}

fn testdata(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join(name)
}

/// Eigene Testvideos. Die Quelle ist ein Testbild mit Rauschen (deckt Werte außerhalb von 16..235
/// ab), 320x240, 10 Bilder.
fn make(name: &str, input: &[&str], output: &[&str]) -> PathBuf {
    let dir = std::env::temp_dir().join("oxiframe-decode-paths");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    if !path.exists() {
        // Erst unter anderem Namen schreiben, damit parallele Tests nie halbe Dateien sehen.
        let tmp = dir.join(format!("{}-{name}", std::process::id()));
        let out = Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-y"])
            .args(input)
            .args(output)
            .arg(&tmp)
            .output()
            .expect("ffmpeg starten");
        assert!(
            out.status.success(),
            "ffmpeg {output:?} fehlgeschlagen: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::rename(&tmp, &path).unwrap();
    }
    path
}

const NOISE: [&str; 4] = [
    "-f",
    "lavfi",
    "-i",
    "testsrc2=s=320x240:d=1:r=10,noise=alls=80:allf=t",
];

fn noise_video(name: &str, codec: &[&str]) -> PathBuf {
    make(name, &NOISE, codec)
}

struct Decoded {
    frames: Vec<(u64, Vec<u8>)>,
    times: Vec<f64>,
}

fn decode(path: &Path, sampling: Sampling, plan: &DecodePlan) -> Result<Decoded, String> {
    let rate = frame_rate(path).map_err(|e| format!("{e:#}"))?;
    let mut frames = Vec::new();
    let times = for_each_frame_with(path, rate, sampling, plan, |f| {
        frames.push((f.number, f.image.into_raw()));
    })
    .map_err(|e| format!("{e:#}"))?;
    Ok(Decoded { frames, times })
}

/// Ob die Umgebung den alten Weg erzwingt (dann sind Erwartungen an den Weg sinnlos).
fn legacy_forced() -> bool {
    std::env::var_os(LEGACY_ENV).is_some_and(|v| v == "1")
}

/// Vergleicht beide Wege und prüft die Wahl des Wegs. `yuv`: erwartet, dass der YUV-Weg gewählt wird.
fn check(path: &Path, sampling: Sampling, yuv: bool) {
    let plan = plan_decode(path, sampling);
    if !legacy_forced() {
        assert_eq!(
            matches!(plan, DecodePlan::Yuv(_)),
            yuv,
            "falscher Weg für {}: {plan:?}",
            path.display()
        );
    }
    let old = decode(path, sampling, &DecodePlan::Legacy("Test".into()))
        .unwrap_or_else(|e| panic!("alter Weg für {}: {e}", path.display()));
    let new = decode(path, sampling, &plan)
        .unwrap_or_else(|e| panic!("neuer Weg für {}: {e}", path.display()));
    assert!(!old.frames.is_empty(), "keine Frames in {}", path.display());
    assert_eq!(old.frames.len(), new.frames.len(), "{}", path.display());
    assert_eq!(old.times, new.times, "Zeiten für {}", path.display());
    for ((n_old, rgb_old), (n_new, rgb_new)) in old.frames.iter().zip(&new.frames) {
        assert_eq!(n_old, n_new);
        assert!(
            rgb_old == rgb_new,
            "RGB-Bytes von Frame {n_old} in {} verschieden",
            path.display()
        );
    }
    eprintln!(
        "{}: {} Frames identisch, Weg {}",
        path.display(),
        old.frames.len(),
        if matches!(plan, DecodePlan::Yuv(_)) {
            "YUV"
        } else {
            "alt"
        }
    );
}

fn every_frame() -> Sampling {
    Sampling {
        seconds_per_hash: 0.0,
        downsample: None,
    }
}

#[test]
fn testdata_videos_identical() {
    if !tools() {
        return;
    }
    let mut seen = 0;
    for name in [
        "orig.mp4",
        "orig30.mp4",
        "clip.mp4",
        "crop.mp4",
        "flip.mp4",
        "comp.mp4",
        "other.mp4",
        "still.mp4",
        "still_plus.mp4",
        "reenc.mkv",
    ] {
        let path = testdata(name);
        if !path.exists() {
            continue;
        }
        seen += 1;
        check(&path, every_frame(), true);
        // Auch dünn abgetastet (jeder N-te Frame) und mit gleich großer Zielgröße.
        check(
            &path,
            Sampling {
                seconds_per_hash: 0.2,
                downsample: None,
            },
            true,
        );
    }
    assert!(seen > 0, "keine Testvideos in testdata/");
}

#[test]
fn hashes_identical() {
    if !tools() {
        return;
    }
    let path = testdata("orig.mp4");
    if !path.exists() {
        return;
    }
    let s = every_frame();
    let old = decode(&path, s, &DecodePlan::Legacy("Test".into())).unwrap();
    let new = decode(&path, s, &plan_decode(&path, s)).unwrap();
    let image = |rgb: &Vec<u8>| {
        let img = pdqhash::image::RgbImage::from_raw(640, 360, rgb.clone()).unwrap();
        hash_image(img)
    };
    for (a, b) in old.frames.iter().zip(&new.frames) {
        assert_eq!(image(&a.1), image(&b.1));
    }
}

/// Jede Kombination aus Farbmatrix und Wertebereich, auch mit abweichenden Primärfarben/Transfer.
#[test]
fn color_matrix_and_range_combinations() {
    if !tools() {
        return;
    }
    for space in [
        "unknown",
        "bt709",
        "bt470bg",
        "smpte170m",
        "fcc",
        "smpte240m",
        "bt2020nc",
    ] {
        for range in ["unknown", "tv", "pc"] {
            let mut args = vec!["-c:v", "libx264", "-crf", "0", "-pix_fmt", "yuv420p"];
            if space != "unknown" {
                args.extend(["-colorspace", space]);
            }
            if range != "unknown" {
                args.extend(["-color_range", range]);
            }
            let path = noise_video(&format!("cs-{space}-{range}.mkv"), &args);
            check(&path, every_frame(), true);
        }
    }
    // Primärfarben und Transferfunktion (HDR) ändern bei der Umrechnung nach RGB24 nichts.
    for (space, primaries, trc) in [
        ("bt709", "bt2020", "smpte2084"),
        ("unknown", "bt2020", "arib-std-b67"),
        ("bt470bg", "bt709", "bt709"),
    ] {
        let args = [
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            space,
            "-color_primaries",
            primaries,
            "-color_trc",
            trc,
        ];
        let path = noise_video(&format!("prim-{space}-{primaries}-{trc}.mkv"), &args);
        check(&path, every_frame(), true);
    }
}

#[test]
fn hevc_identical() {
    if !tools() {
        return;
    }
    let path = noise_video(
        "hevc.mkv",
        &[
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p",
            "-x265-params",
            "log-level=error",
        ],
    );
    check(&path, every_frame(), true);
}

/// Fälle, in denen der alte Weg gewählt werden muss (und beide Wege trivial gleich sind).
#[test]
fn fallback_cases() {
    if !tools() {
        return;
    }
    // Ungerade Höhe (720x405): ffmpegs libx264 kann keine ungeraden Größen erzeugen, deshalb ein
    // 1-s-Ausschnitt (Stream-Copy) aus Elephants Dream, falls vorhanden.
    let elephants = testdata("blender/elephants_dream.mov");
    if elephants.exists() {
        let odd = make(
            "odd-405.mkv",
            &["-t", "1", "-i", elephants.to_str().unwrap()],
            &["-c", "copy"],
        );
        check(&odd, every_frame(), false);
    }

    // Die übrigen ungeraden Fälle (nur Breite ungerade usw.) deckt der Unit-Test von `classify` ab.
    let p444 = noise_video("444.mkv", &["-c:v", "libx264", "-pix_fmt", "yuv444p"]);
    check(&p444, every_frame(), false);
    let p10 = noise_video("10bit.mkv", &["-c:v", "libx264", "-pix_fmt", "yuv420p10le"]);
    check(&p10, every_frame(), false);
    let p422 = noise_video("422.mkv", &["-c:v", "libx264", "-pix_fmt", "yuv422p"]);
    check(&p422, every_frame(), false);
    // Codec ohne bestätigte SIMD-Gleichheit.
    let mpeg4 = noise_video("mpeg4.mkv", &["-c:v", "mpeg4", "-pix_fmt", "yuv420p"]);
    check(&mpeg4, every_frame(), false);
    // Interlaced.
    let interlaced = make(
        "interlaced.mkv",
        &NOISE,
        &[
            "-vf",
            "setfield=tff",
            "-c:v",
            "libx264",
            "-flags",
            "+ilme+ildct",
            "-pix_fmt",
            "yuv420p",
        ],
    );
    check(&interlaced, every_frame(), false);
    // Drehung per Display Matrix.
    let rotated = make(
        "rotated.mp4",
        &[
            "-display_rotation",
            "90",
            "-i",
            testdata("orig.mp4").to_str().unwrap(),
        ],
        &["-c", "copy"],
    );
    check(&rotated, every_frame(), false);
}

#[test]
fn downsample_uses_legacy_unless_same_size() {
    if !tools() {
        return;
    }
    let path = testdata("orig.mp4");
    if !path.exists() {
        return;
    }
    for (size, yuv) in [((128, 128), false), ((64, 48), false), ((640, 360), true)] {
        let sampling = Sampling {
            seconds_per_hash: 0.2,
            downsample: Some(size),
        };
        check(&path, sampling, yuv);
    }
}

/// Ändert sich die Größe mitten im Strom, bricht der YUV-Weg ab und der alte Weg liefert den Rest.
#[test]
fn mid_stream_size_change() {
    if !tools() {
        return;
    }
    let dir = std::env::temp_dir().join("oxiframe-decode-paths");
    std::fs::create_dir_all(&dir).unwrap();
    let joined = dir.join("sizechange.ts");
    if !joined.exists() {
        let mut data = Vec::new();
        for (name, tag) in [("orig.mp4", "a"), ("crop.mp4", "b")] {
            let part = make(
                &format!("part-{tag}.ts"),
                &["-i", testdata(name).to_str().unwrap(), "-t", "2"],
                &["-c:v", "libx264", "-f", "mpegts"],
            );
            data.extend(std::fs::read(part).unwrap());
        }
        std::fs::write(&joined, data).unwrap();
    }
    // Der erste Frame ist 640x360 yuv420p, der YUV-Weg wird also versucht.
    check(&joined, every_frame(), true);
}

/// Die Blender-Filme (falls vorhanden): Wahl des Wegs. Elephants Dream hat 405 Zeilen (ungerade).
#[test]
fn blender_films_plan() {
    if !tools() {
        return;
    }
    for (name, yuv) in [
        ("tears_of_steel.mov", true),
        ("big_buck_bunny.mp4", true),
        ("sintel.mkv", true),
        ("elephants_dream.mov", false),
    ] {
        let path = testdata("blender").join(name);
        if !path.exists() {
            continue;
        }
        let plan = plan_decode(&path, Sampling::default());
        eprintln!("{name}: {plan:?}");
        if !legacy_forced() {
            assert_eq!(matches!(plan, DecodePlan::Yuv(_)), yuv, "{name}: {plan:?}");
        }
    }
}

#[test]
fn unknown_color_spaces_and_missing_file_fall_back() {
    if !tools() {
        return;
    }
    if legacy_forced() {
        return;
    }
    for (name, tag) in [
        ("ycgco.mkv", "YCgCo"),
        ("bt2020c.mkv", "bt2020c"),
        ("gbr.mkv", "GBR"),
    ] {
        let path = make(
            name,
            &NOISE,
            &[
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-x264-params",
                &format!("colormatrix={tag}"),
            ],
        );
        // Die alte Kette kann diese Matrizen selbst nicht umrechnen (ffmpeg bricht ab); hier zählt
        // nur, dass der YUV-Weg nicht gewählt wird.
        let plan = plan_decode(&path, every_frame());
        assert!(matches!(plan, DecodePlan::Legacy(_)), "{name}: {plan:?}");
    }
    let plan = plan_decode(Path::new("/nonexistent/video.mp4"), every_frame());
    assert!(matches!(plan, DecodePlan::Legacy(_)));
}
