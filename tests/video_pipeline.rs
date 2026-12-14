//! Die reine Rust-Videokette (`oxiframe-video`: Demux, `rust_h264`, YUV→RGB24, PDQ) muss
//! dieselbe Hash-Liste liefern wie `oxiframe hash` (ffmpeg `-cpuflags 0`): gleiche Frames,
//! Zeiten, Hashes und Qualitäten, als JSON-Text Zeichen für Zeichen gleich. Geprüft im Voll- und
//! im Überspring-Modus und über die JSON-Schnittstelle des WASM-Moduls (nativ).
//!
//! Die Clips erzeugt `ffmpeg` zur Laufzeit (MP4 und Matroska; B-Frames, B-Pyramide, Edit-Lists,
//! Mehrfach-Slices, offene GOPs, Farbangaben, 29,97 Bilder/s, variable Bildrate, Container-
//! Beschnitt); ohne `ffmpeg`/`ffprobe` überspringt sich der Test.

use std::path::{Path, PathBuf};
use std::process::Command;

use oxiframe::hash::hash_video;
use oxiframe::ingest::Sampling;
use oxiframe_video::{FileSource, Mode, Options};

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ffmpeg(args: &[&str]) {
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg {args:?}");
}

/// Clip aus `testsrc2` (bewegtes Testbild) mit den Optionen `args`.
fn make(dir: &Path, name: &str, source: &str, args: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let mut all = vec!["-f", "lavfi", "-i", source];
    all.extend_from_slice(args);
    all.push(out.to_str().unwrap());
    ffmpeg(&all);
    out
}

/// Stream-Kopie ab `start` Sekunden (ffmpeg schreibt bei MP4 eine Edit-List mit verworfenen
/// Vorlauf-Bildern).
fn cut(dir: &Path, input: &Path, name: &str, start: &str) -> PathBuf {
    let out = dir.join(name);
    ffmpeg(&[
        "-ss",
        start,
        "-i",
        input.to_str().unwrap(),
        "-map",
        "0:v:0",
        "-c",
        "copy",
        out.to_str().unwrap(),
    ]);
    out
}

/// Setzt die Höhe im `avc1`-Eintrag (`stsd`) einer MP4-Datei.
fn patch_stsd_height(input: &Path, name: &str, height: u16) -> PathBuf {
    let mut data = std::fs::read(input).unwrap();
    // Erst `stsd` suchen: „avc1“ steht auch als Marke in `ftyp`.
    let stsd = data.windows(4).position(|w| w == b"stsd").unwrap();
    let pos = stsd + data[stsd..].windows(4).position(|w| w == b"avc1").unwrap();
    data[pos + 30..pos + 32].copy_from_slice(&height.to_be_bytes());
    let out = input.with_file_name(name);
    std::fs::write(&out, data).unwrap();
    out
}

fn cli(path: &Path, seconds_per_hash: f64) -> String {
    let frames = hash_video(
        path,
        Sampling {
            seconds_per_hash,
            downsample: None,
        },
    )
    .unwrap();
    serde_json::to_string(&frames).unwrap()
}

fn rust(path: &Path, seconds_per_hash: f64, mode: Mode) -> String {
    let src = FileSource::open(path).unwrap();
    let result = oxiframe_video::hash_video(
        &src,
        &Options {
            seconds_per_hash,
            mode,
            part: None,
        },
    )
    .map(|r| r.frames);
    oxiframe_video::to_json(&result)
}

#[test]
fn rust_chain_equals_cli() {
    if !have("ffmpeg") || !have("ffprobe") {
        eprintln!("ffmpeg/ffprobe fehlen: Test übersprungen");
        return;
    }
    let dir =
        TempDir(std::env::temp_dir().join(format!("oxiframe-video-cli-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let d = &dir.0;
    let src = "testsrc2=s=176x144:r=25:d=6";
    let x264 = |extra: &[&'static str]| -> Vec<&'static str> {
        let mut v = vec!["-c:v", "libx264", "-pix_fmt", "yuv420p"];
        v.extend_from_slice(extra);
        v
    };
    let b3 = x264(&["-bf", "3", "-b_strategy", "0", "-g", "25"]);
    let b3_mp4 = make(d, "b3.mp4", src, &b3);
    let mut cases: Vec<(PathBuf, Vec<f64>)> = vec![
        (b3_mp4.clone(), vec![1.0, 0.2]),
        (make(d, "b3.mkv", src, &b3), vec![1.0, 0.2]),
        (cut(d, &b3_mp4, "edit.mp4", "1.3"), vec![1.0, 0.0]),
        (cut(d, &b3_mp4, "edit.mkv", "1.3"), vec![1.0]),
        (
            make(d, "baseline.mp4", src, &x264(&["-profile:v", "baseline"])),
            vec![0.5],
        ),
        (
            make(
                d,
                "slices.mp4",
                src,
                &x264(&["-x264-params", "slices=4:ref=6:bframes=5:b-pyramid=strict"]),
            ),
            vec![1.0, 0.3],
        ),
        (
            make(
                d,
                "opengop.mkv",
                src,
                &x264(&["-x264-params", "keyint=12:open-gop=1:bframes=3"]),
            ),
            vec![0.2],
        ),
        (
            make(
                d,
                "fullrange.mp4",
                src,
                &["-c:v", "libx264", "-pix_fmt", "yuvj420p"],
            ),
            vec![1.0],
        ),
        (
            make(
                d,
                "bt709.mp4",
                src,
                &x264(&[
                    "-colorspace",
                    "bt709",
                    "-color_primaries",
                    "bt709",
                    "-color_trc",
                    "bt709",
                ]),
            ),
            vec![1.0],
        ),
        (
            make(d, "bt2020.mkv", src, &x264(&["-colorspace", "bt2020nc"])),
            vec![1.0],
        ),
        (
            make(
                d,
                "smpte240m.mp4",
                src,
                &x264(&["-colorspace", "smpte240m"]),
            ),
            vec![1.0],
        ),
        (
            make(
                d,
                "ntsc.mkv",
                "testsrc2=s=176x144:r=30000/1001:d=6",
                &x264(&[]),
            ),
            vec![1.0, 0.5],
        ),
        (
            make(
                d,
                "ntsc.mp4",
                "testsrc2=s=176x144:r=30000/1001:d=6",
                &x264(&[]),
            ),
            vec![1.0],
        ),
        (
            make(
                d,
                "vfr.mp4",
                src,
                &x264(&[
                    "-vf",
                    "settb=1/12800,setpts='(N+0.3*mod(N,3))/25/TB'",
                    "-fps_mode",
                    "passthrough",
                    "-enc_time_base",
                    "1/12800",
                ]),
            ),
            vec![1.0, 0.2],
        ),
        // SPS-Beschnitt unten (90 statt 96 Zeilen kodiert).
        (
            make(d, "crop90.mp4", "testsrc2=s=160x90:r=25:d=4", &x264(&[])),
            vec![1.0],
        ),
    ];
    // Container-Beschnitt: stsd sagt 142 statt 144 Zeilen, libavcodec schneidet unten ab.
    let plain = make(d, "plain.mp4", src, &x264(&["-bf", "2"]));
    cases.push((patch_stsd_height(&plain, "clap142.mp4", 142), vec![1.0]));

    let mut checked = 0;
    for (path, steps) in &cases {
        for &sph in steps {
            let expected = cli(path, sph);
            let name = path.file_name().unwrap().to_string_lossy();
            for mode in [Mode::Full, Mode::SkipNonRef] {
                let got = rust(path, sph, mode);
                assert_eq!(got, expected, "{name} sph={sph} {mode:?}");
                checked += 1;
            }
        }
    }
    // Teile (Päckchen an Keyframes): hintereinander gleich der ganzen Liste.
    for (path, steps) in &cases {
        let sph = steps[0];
        let src = FileSource::open(path).unwrap();
        for mode in [Mode::Full, Mode::SkipNonRef] {
            let mut all = Vec::new();
            for k in 0..3 {
                let options = Options {
                    seconds_per_hash: sph,
                    mode,
                    part: Some((k, 3)),
                };
                all.extend(oxiframe_video::hash_video(&src, &options).unwrap().frames);
            }
            let name = path.file_name().unwrap().to_string_lossy();
            assert_eq!(
                serde_json::to_string(&all).unwrap(),
                cli(path, sph),
                "{name} Teile {mode:?}"
            );
            checked += 1;
        }
    }
    // JSON-Schnittstelle (wie im WASM-Modul, Datei in der Anfrage).
    let data = std::fs::read(&b3_mp4).unwrap();
    let request = format!(
        r#"{{"op":"hash_video_bytes","data":"{}","mode":"skip","seconds_per_hash":0.2}}"#,
        oxiframe_core::base64::encode(&data)
    );
    assert_eq!(
        oxiframe_video::api::run(request.as_bytes(), None).unwrap(),
        cli(&b3_mp4, 0.2)
    );
    // Ungerade Containergröße (wie Elephants Dream 720×405): klarer Fehler statt falscher Hashes.
    let odd = patch_stsd_height(&plain, "odd143.mp4", 143);
    assert_eq!(
        rust(&odd, 1.0, Mode::Full),
        r#"{"err":"unsupported:odd_size (176x143)"}"#
    );
    // Gleiche PTS zweier Bilder (Zeitbasis-Rundung): ffmpeg wechselt dann auf DTS-Zeiten
    // (`guess_correct_pts`), das ist nicht nachgebaut.
    let jitter = make(
        d,
        "jitter.mp4",
        src,
        &x264(&[
            "-vf",
            "setpts='N/25/TB+0.012*sin(N)/TB'",
            "-fps_mode",
            "passthrough",
        ]),
    );
    for mode in [Mode::Full, Mode::SkipNonRef] {
        let got = rust(&jitter, 1.0, mode);
        assert!(got.contains("unsupported:pts_not_monotonic"), "{got}");
    }
    eprintln!("{checked} Vergleiche bitgleich");
}
