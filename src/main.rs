use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use oxiframe::hash::hash_video;
use oxiframe::ingest::Sampling;
use oxiframe::matching::{MatchConfig, compare, merge_similar};

#[derive(Parser)]
#[command(version, about = "Inhaltsbasiertes Video-Fingerprinting")]
struct Cli {
    /// Abstand der gehashten Frames in Sekunden (0 = jeder Frame)
    #[arg(long, global = true, default_value_t = 1.0)]
    seconds_per_hash: f64,

    /// Vor dem Hashen auf N x N Pixel skalieren (Standard: Originalgröße)
    #[arg(long, global = true)]
    downsample: Option<u32>,

    /// Aufeinanderfolgende Frames mit höchstens dieser Hamming-Distanz zusammenfassen
    #[arg(long, global = true)]
    merge_distance: Option<u32>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// PDQ-Hashes eines Videos als JSON ausgeben
    Hash { video: PathBuf },
    /// Zwei Videos vergleichen
    Compare {
        query: PathBuf,
        target: PathBuf,
        /// Maximale Hamming-Distanz für einen Treffer
        #[arg(long, default_value_t = MatchConfig::default().max_distance)]
        max_distance: u32,
        /// Minimale PDQ-Qualität (0..=100)
        #[arg(long, default_value_t = MatchConfig::default().min_quality)]
        min_quality: u8,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let sampling = Sampling {
        seconds_per_hash: cli.seconds_per_hash,
        downsample: cli.downsample.map(|n| (n, n)),
    };
    match cli.command {
        Command::Hash { video } => {
            let mut frames = hash_video(&video, sampling)?;
            if let Some(d) = cli.merge_distance {
                frames = merge_similar(&frames, d);
            }
            println!("{}", serde_json::to_string(&frames)?);
        }
        Command::Compare {
            query,
            target,
            max_distance,
            min_quality,
        } => {
            let config = MatchConfig {
                max_distance,
                min_quality,
                merge_distance: cli.merge_distance,
            };
            let result = compare(
                &hash_video(&query, sampling)?,
                &hash_video(&target, sampling)?,
                config,
            )
            .context("keine Frames mit ausreichender Qualität")?;
            println!("Query in Target: {:.1} %", result.query_in_target * 100.0);
            println!("Target in Query: {:.1} %", result.target_in_query * 100.0);
        }
    }
    Ok(())
}
