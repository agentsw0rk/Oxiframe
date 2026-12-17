//! `oxiframe-ffmpeg-ref hash [--seconds-per-hash S] [--downsample N] <video>`: dieselbe Ausgabe wie die alte
//! `oxiframe hash` (eine Zeile JSON), berechnet mit ffmpeg. Referenz für Goldens und echte Filme.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use oxiframe_ffmpeg_ref::{Sampling, hash_video};

#[derive(Parser)]
#[command(
    version,
    about = "ffmpeg-Referenz zu `oxiframe hash` (Entwicklungswerkzeug)"
)]
struct Cli {
    /// Abstand der gehashten Frames in Sekunden (0 = jeder Frame)
    #[arg(long, global = true, default_value_t = 1.0)]
    seconds_per_hash: f64,

    /// Vor dem Hashen auf N x N Pixel skalieren (Standard: Originalgröße)
    #[arg(long, global = true)]
    downsample: Option<u32>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// PDQ-Hashes eines Videos als JSON ausgeben
    Hash { video: PathBuf },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let sampling = Sampling {
        seconds_per_hash: cli.seconds_per_hash,
        downsample: cli.downsample.map(|n| (n, n)),
    };
    match &cli.command {
        Command::Hash { video } => {
            println!("{}", serde_json::to_string(&hash_video(video, sampling)?)?);
        }
    }
    Ok(())
}
