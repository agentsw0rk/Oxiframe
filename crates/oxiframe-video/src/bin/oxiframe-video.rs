//! `oxiframe-video [--seconds-per-hash S] [--skip] [--downsample N] [--part k/K] [--index datei.idx] [--stats] <video>`: hasht ein Video mit der
//! reinen Rust-Kette und gibt die Frame-Liste wie `oxiframe hash` aus (eine Zeile JSON). Fehler:
//! `{"err":"<art>:<grund>"}` auf stdout und Exit-Code 2. `--stats` schreibt Zähler und Zeit nach
//! stderr.
//!
//! `oxiframe-video index [--stats] <video>` schreibt den gespeicherten Index (Text, Base64, eine Zeile) nach
//! stdout (MPEG-PS/TS; `... > film.idx`); `--index film.idx` hasht damit ohne Durchlauf über die Datei und ohne
//! Größengrenze (`docs/wasm-video.md`).

#[cfg(any(unix, windows))]
fn main() {
    use oxiframe_video::{
        FileSource, Mode, Options, hash_video_indexed_scaled, hash_video_scaled, to_json,
    };
    let mut options = Options::default();
    let mut stats = false;
    let mut downsample: Option<u32> = None;
    let mut path = None;
    let mut index_path: Option<String> = None;
    let mut make_index = false;
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some("index") {
        make_index = true;
        args.next();
    }
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--seconds-per-hash" => {
                options.seconds_per_hash =
                    args.next().and_then(|v| v.parse().ok()).unwrap_or(f64::NAN)
            }
            "--skip" => options.mode = Mode::SkipNonRef,
            "--part" => {
                // k/K
                let v = args.next().unwrap_or_default();
                let (k, n) = v.split_once('/').unwrap_or(("x", "x"));
                options.part = k.parse().ok().zip(n.parse().ok());
                if options.part.is_none() {
                    eprintln!("--part erwartet k/K, z. B. 0/8");
                    std::process::exit(64);
                }
            }
            "--stats" => stats = true,
            "--downsample" => {
                downsample = args.next().and_then(|v| v.parse().ok());
                if downsample.is_none() {
                    eprintln!("--downsample erwartet eine Zahl N (Skalierung auf N x N)");
                    std::process::exit(64);
                }
            }
            "--index" => index_path = args.next(),
            _ => path = Some(arg),
        }
    }
    let Some(path) = path else {
        eprintln!(
            "Aufruf: oxiframe-video [--seconds-per-hash S] [--skip] [--downsample N] [--part k/K] [--index datei.idx] [--stats] <video> | index <video>"
        );
        std::process::exit(64);
    };
    let start = std::time::Instant::now();
    if make_index {
        let result = std::panic::catch_unwind(|| {
            let src = FileSource::open(std::path::Path::new(&path))?;
            oxiframe_video::index::create_text(&src)
        })
        .unwrap_or_else(|_| Err(oxiframe_video::VideoError::Decode("panic".into())));
        match result {
            Ok(text) => {
                if stats {
                    eprintln!(
                        "Index {} Zeichen zeit={:.3}s",
                        text.len(),
                        start.elapsed().as_secs_f64()
                    );
                }
                println!("{text}");
            }
            Err(e) => {
                println!("{}", serde_json::json!({ "err": e.to_string() }));
                std::process::exit(2);
            }
        }
        return;
    }
    let index =
        match index_path.map(|p| std::fs::read_to_string(&p).map_err(|e| format!("{p}: {e}"))) {
            None => None,
            Some(Ok(text)) => match oxiframe_video::index::decode_text(&text) {
                Ok(bytes) => Some(bytes),
                Err(e) => {
                    println!("{}", serde_json::json!({ "err": e.to_string() }));
                    std::process::exit(2);
                }
            },
            Some(Err(e)) => {
                println!("{}", serde_json::json!({ "err": format!("io:{e}") }));
                std::process::exit(2);
            }
        };
    let scale = downsample.map(|n| (n, n));
    let result = std::panic::catch_unwind(|| {
        let src = FileSource::open(std::path::Path::new(&path))?;
        match &index {
            Some(index) => hash_video_indexed_scaled(&src, index, &options, scale),
            None => match std::env::var("OXIFRAME_VIDEO_FRAME_THREADS")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
            {
                // Messung: Bild-Threads in H.264 (siehe `hash_track_scaled_threads`).
                Some(n) => {
                    let track = oxiframe_video::demux::open(&src)?;
                    oxiframe_video::hash_track_scaled_threads(&src, &track, &options, scale, n)
                }
                None => hash_video_scaled(&src, &options, scale),
            },
        }
    })
    .unwrap_or_else(|_| Err(oxiframe_video::VideoError::Decode("panic".into())));
    if stats {
        match &result {
            Ok(r) => eprintln!("{:?} zeit={:.3}s", r.stats, start.elapsed().as_secs_f64()),
            Err(e) => eprintln!("Fehler {e} zeit={:.3}s", start.elapsed().as_secs_f64()),
        }
    }
    let frames = result.map(|r| r.frames);
    println!("{}", to_json(&frames));
    if frames.is_err() {
        std::process::exit(2);
    }
}

#[cfg(not(any(unix, windows)))]
fn main() {}
