use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use oxiframe::align::{AlignConfig, Segment, align};
use oxiframe::hash::hash_video;
use oxiframe::index::{AlignedMatch, Index, IndexBuilder};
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
        #[command(flatten)]
        align: AlignArgs,
    },
    /// Zwei Videos über SigLIP-Embeddings vergleichen (findet auch Crop und Spiegelung)
    EmbedCompare {
        query: PathBuf,
        target: PathBuf,
        /// Ordner mit model.safetensors (siglip-base-patch16-224)
        #[arg(long, env = "OXIFRAME_MODEL_DIR")]
        model: PathBuf,
        /// Mindest-Kosinus-Ähnlichkeit für einen Treffer
        #[arg(long, default_value_t = 0.90)]
        threshold: f32,
        #[command(flatten)]
        align: AlignArgs,
    },
    /// Binärindex über viele Videos
    #[command(subcommand)]
    Index(IndexCommand),
}

#[derive(clap::Args)]
struct AlignArgs {
    /// Gemeinsame Abschnitte mit Zeitversatz ausgeben
    #[arg(long)]
    align: bool,
    /// Streuung des Zeitversatzes innerhalb eines Abschnitts in Sekunden
    #[arg(long, default_value_t = AlignConfig::default().offset_tolerance)]
    offset_tolerance: f64,
    /// Größte Lücke in Sekunden, die ein Abschnitt überbrückt
    #[arg(long, default_value_t = AlignConfig::default().max_gap)]
    max_gap: f64,
    /// Mindestzahl verschiedener Frames je Abschnitt
    #[arg(long, default_value_t = AlignConfig::default().min_matches)]
    min_matches: usize,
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
        #[command(flatten)]
        align: AlignArgs,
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

    let align_config = |a: &AlignArgs| AlignConfig {
        offset_tolerance: a.offset_tolerance,
        max_gap: a.max_gap,
        min_matches: a.min_matches,
    };

    match &cli.command {
        Command::Hash { video } => {
            println!("{}", serde_json::to_string(&hash(video)?)?);
        }
        Command::Compare {
            query,
            target,
            matching,
            align: align_args,
        } => {
            let (query_frames, target_frames) = (hash(query)?, hash(target)?);
            let result = compare(&query_frames, &target_frames, config(matching))
                .context("keine Frames mit ausreichender Qualität")?;
            println!("Query in Target: {:.1} %", result.query_in_target * 100.0);
            println!("Target in Query: {:.1} %", result.target_in_query * 100.0);
            if align_args.align {
                let segments = align(
                    &query_frames,
                    &target_frames,
                    config(matching),
                    align_config(align_args),
                )?;
                print_segments("", &segments);
            }
        }
        Command::EmbedCompare {
            query,
            target,
            model,
            threshold,
            align: align_args,
        } => {
            use oxiframe::align::align_pairs;
            use oxiframe::embed::{Embedder, compare_embeddings, embed_video};
            let embedder = Embedder::load(model)?;
            let step = cli.seconds_per_hash;
            let (q, t) = (
                embed_video(&embedder, query, step)?,
                embed_video(&embedder, target, step)?,
            );
            let result = compare_embeddings(&q, &t, *threshold).context("keine Frames gefunden")?;
            println!("Query in Target: {:.1} %", result.query_in_target * 100.0);
            println!("Target in Query: {:.1} %", result.target_in_query * 100.0);
            if align_args.align {
                let times: Vec<f64> = q.iter().map(|f| f.seconds).collect();
                let segments = align_pairs(&result.pairs, &times, align_config(align_args))?;
                print_segments("", &segments);
            }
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
            align: align_args,
        }) => {
            let index = Index::load(index)?;
            if !index.has_pts_time_base() {
                eprintln!("Warnung: Index mit Zeitbasis Frame/Rate; bei VFR-Material neu bauen");
            }
            let frames = hash(video)?;
            let matches = if align_args.align {
                index.query_video_aligned(
                    &frames,
                    config(matching),
                    *min_share,
                    align_config(align_args),
                )?
            } else {
                index
                    .query_video(&frames, config(matching), *min_share)
                    .into_iter()
                    .map(|video| AlignedMatch {
                        video,
                        segments: Vec::new(),
                    })
                    .collect()
            };
            if matches.is_empty() {
                println!("keine Treffer");
                return Ok(());
            }
            println!("Query in Target | Target in Query | Video");
            for m in matches {
                println!(
                    "{:>14.1} % | {:>13.1} % | {}",
                    m.video.query_in_target * 100.0,
                    m.video.target_in_query * 100.0,
                    m.video.video
                );
                print_segments("    ", &m.segments);
            }
        }
    }
    Ok(())
}

fn print_segments(indent: &str, segments: &[Segment]) {
    for s in segments {
        // Tempo nur bei geänderter Geschwindigkeit; dann ist der Versatz der bei query_start.
        let speed = if s.speed == 1.0 {
            String::new()
        } else {
            format!(", Tempo ×{:.3}", s.speed).replace('.', ",")
        };
        println!(
            "{indent}Query {:.1}–{:.1} s ↔ Target {:.1}–{:.1} s (Versatz {:+.1} s{speed}, {} Frames, Dichte {:.0} %)",
            s.query_start,
            s.query_end,
            s.target_start,
            s.target_end,
            s.offset,
            s.matches,
            s.density * 100.0
        );
    }
}
