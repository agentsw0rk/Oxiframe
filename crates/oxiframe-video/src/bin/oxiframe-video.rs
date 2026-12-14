//! `oxiframe-video [--seconds-per-hash S] [--skip] [--part k/K] [--stats] <video>`: hasht ein Video mit der
//! reinen Rust-Kette und gibt die Frame-Liste wie `oxiframe hash` aus (eine Zeile JSON). Fehler:
//! `{"err":"<art>:<grund>"}` auf stdout und Exit-Code 2. `--stats` schreibt Zähler und Zeit nach
//! stderr.

#[cfg(unix)]
fn main() {
    use oxiframe_video::{FileSource, Mode, Options, hash_video, to_json};
    let mut options = Options::default();
    let mut stats = false;
    let mut path = None;
    let mut args = std::env::args().skip(1);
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
            _ => path = Some(arg),
        }
    }
    let Some(path) = path else {
        eprintln!(
            "Aufruf: oxiframe-video [--seconds-per-hash S] [--skip] [--part k/K] [--stats] <video>"
        );
        std::process::exit(64);
    };
    let start = std::time::Instant::now();
    let result = std::panic::catch_unwind(|| {
        let src = FileSource::open(std::path::Path::new(&path))?;
        hash_video(&src, &options)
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

#[cfg(not(unix))]
fn main() {}
