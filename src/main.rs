use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use oxiframe::hash::hash_video;
use oxiframe::index::{Index, IndexBuilder};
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
        #[command(flatten)]
        matching: MatchArgs,
    },
    /// Binärindex über viele Videos
    #[command(subcommand)]
    Index(IndexCommand),
}

#[derive(clap::Args)]
struct MatchArgs {
    /// Maximale Hamming-Distanz für einen Treffer
    #[arg(long, default_value_t = MatchConfig::default().max_distance)]
    max_distance: u32,
    /// Minimale PDQ-Qualität (0..=100)
    #[arg(long, default_value_t = MatchConfig::default().min_quality)]
    min_quality: u8,
}

#[derive(Subcommand)]
enum IndexCommand {
    /// Videos hashen und einen Index in eine Datei schreiben
    Build {
        /// Zieldatei des Index
        output: PathBuf,
        #[arg(required = true)]
        videos: Vec<PathBuf>,
        /// Frames mit geringerer Qualität werden nicht indexiert (0..=100)
        #[arg(long, default_value_t = MatchConfig::default().min_quality)]
        min_quality: u8,
    },
    /// Den gesamten Inhalt einer Indexdatei prüfen (liest die ganze Datei)
    Verify { index: PathBuf },
    /// Ein Video gegen den Index suchen
    Query {
        index: PathBuf,
        video: PathBuf,
        #[command(flatten)]
        matching: MatchArgs,
        /// Nur Videos ausgeben, bei denen mindestens ein Anteil diesen Wert erreicht (0..=1)
        #[arg(long, default_value_t = 0.1)]
        min_share: f64,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let sampling = Sampling {
        seconds_per_hash: cli.seconds_per_hash,
        downsample: cli.downsample.map(|n| (n, n)),
    };
    let hash = |video: &PathBuf| -> Result<_> {
        let mut frames = hash_video(video, sampling)?;
        if let Some(d) = cli.merge_distance {
            frames = merge_similar(&frames, d);
        }
        Ok(frames)
    };
    let config = |m: &MatchArgs| MatchConfig {
        max_distance: m.max_distance,
        min_quality: m.min_quality,
        merge_distance: cli.merge_distance,
    };

    match &cli.command {
        Command::Hash { video } => {
            println!("{}", serde_json::to_string(&hash(video)?)?);
        }
        Command::Compare {
            query,
            target,
            matching,
        } => {
            let result = compare(&hash(query)?, &hash(target)?, config(matching))
                .context("keine Frames mit ausreichender Qualität")?;
            println!("Query in Target: {:.1} %", result.query_in_target * 100.0);
            println!("Target in Query: {:.1} %", result.target_in_query * 100.0);
        }
        Command::Index(IndexCommand::Build {
            output,
            videos,
            min_quality,
        }) => {
            let mut builder = IndexBuilder::default();
            let mut failed = 0;
            for (i, video) in videos.iter().enumerate() {
                eprintln!("[{}/{}] {}", i + 1, videos.len(), video.display());
                match hash(video) {
                    Ok(frames) => {
                        let n = builder.add_video(video.to_string_lossy(), &frames, *min_quality);
                        eprintln!("  {n} von {} Frames indexiert", frames.len());
                    }
                    Err(e) => {
                        failed += 1;
                        eprintln!("  übersprungen: {e:#}");
                    }
                }
            }
            if failed == videos.len() {
                bail!("kein Video konnte verarbeitet werden");
            }
            let index = builder.build()?;
            index.save(output)?;
            println!(
                "{} Videos, {} Frames -> {}",
                index.video_count(),
                index.len(),
                output.display()
            );
            if failed > 0 {
                bail!("{failed} Video(s) übersprungen");
            }
        }
        Command::Index(IndexCommand::Verify { index }) => {
            let loaded = Index::load(index)?;
            loaded.verify()?;
            println!(
                "in Ordnung: {} Videos, {} Frames",
                loaded.video_count(),
                loaded.len()
            );
        }
        Command::Index(IndexCommand::Query {
            index,
            video,
            matching,
            min_share,
        }) => {
            let index = Index::load(index)?;
            let matches = index.query_video(&hash(video)?, config(matching), *min_share);
            if matches.is_empty() {
                println!("keine Treffer");
                return Ok(());
            }
            println!("Query in Target | Target in Query | Video");
            for m in matches {
                println!(
                    "{:>14.1} % | {:>13.1} % | {}",
                    m.query_in_target * 100.0,
                    m.target_in_query * 100.0,
                    m.video
                );
            }
        }
    }
    Ok(())
}
