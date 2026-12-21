use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use oxiframe::align::{AlignConfig, Segment, align};
use oxiframe::embed::{
    DIMENSIONS, Embedder, FrameEmbedding, cached_embed_video_with, default_cache_dir,
    embed_video_with,
};
use oxiframe::embindex::{self, Dtype, EmbIndex, EmbIndexWriter};
use oxiframe::hash::hash_video_with;
use oxiframe::index::{AlignedMatch, Index, IndexBuilder};
use oxiframe::ingest::{
    Decode, RejectKind, Sampling, VideoRejected, for_each_video, reject_code, video_workers,
};
use oxiframe::matching::{MatchConfig, compare, merge_similar};

#[derive(Parser)]
#[command(version, about = "Inhaltsbasiertes Video-Fingerprinting")]
struct Cli {
    /// Abstand der gehashten Frames in Sekunden (0 = jeder Frame)
    #[arg(long, global = true, default_value_t = 1.0)]
    seconds_per_hash: f64,

    /// Abstand der gehashten Frames nur für das Anfragevideo (`compare` und `embed-compare`: erstes Video, `index query`, `embed-index query`).
    /// Standard: wie `--seconds-per-hash`. Eine dichtere Anfrage als der Index (z. B. 0,2 bei einem 1-s-Index)
    /// erhöht die Trefferquote, weil jeder Indexframe einen zeitnahen Anfrageframe findet (docs/kalibrierung.md, Abschnitt 11).
    #[arg(long, global = true)]
    query_seconds_per_hash: Option<f64>,

    /// Vor dem Hashen auf N x N Pixel skalieren (Standard: Originalgröße)
    #[arg(long, global = true)]
    downsample: Option<u32>,

    /// Aufeinanderfolgende Frames mit höchstens dieser Hamming-Distanz zusammenfassen
    #[arg(long, global = true)]
    merge_distance: Option<u32>,

    /// Zahl der Threads beim Dekodieren (Standard: Zahl der Kerne, höchstens 8, bei Bildern über 1920x1080
    /// höchstens 4). Filme laufen in parallelen Teilen; das Ergebnis ist für jede Zahl dasselbe (eval rechnet
    /// immer einkernig je Clip und hasht die Clips selbst parallel)
    #[arg(long, global = true, env = "OXIFRAME_THREADS", value_parser = parse_threads)]
    threads: Option<usize>,

    #[command(subcommand)]
    command: Command,
}

/// Prüft `--threads` / `OXIFRAME_THREADS`: eine ganze Zahl von mindestens 1.
fn parse_threads(text: &str) -> Result<usize, String> {
    match text.trim().parse::<usize>() {
        Ok(0) => Err("mindestens 1 Thread nötig".to_owned()),
        Ok(n) => Ok(n),
        Err(_) => Err(format!(
            "`{text}` ist keine ganze Zahl (erwartet: 1 oder mehr)"
        )),
    }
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
    /// Index über SigLIP-Embeddings (exakte Suche, findet auch Crop und Spiegelung)
    #[command(subcommand)]
    EmbedIndex(EmbedIndexCommand),
    /// Schwellen-Kalibrierung: Korpus gegen Filmindex auswerten (CSV und report.md)
    Eval(EvalArgs),
}

#[derive(clap::Args)]
struct EvalArgs {
    /// Korpus-Ordner mit manifest.tsv, holdouts.tsv, films.tsv und clips/
    #[arg(long, default_value = "testdata/corpus")]
    corpus: PathBuf,
    /// Dichter PDQ-Filmindex (mit --min-quality 0 gebaut)
    #[arg(long)]
    pdq_index: Option<PathBuf>,
    /// Embedding-Index (mehrfach, je Elementtyp einer: i8, f32), Abtastabstand = --seconds-per-hash
    #[arg(long)]
    emb_index: Vec<PathBuf>,
    /// Modellordner für die Embeddings (nur mit --emb-index)
    #[arg(long, env = "OXIFRAME_MODEL_DIR")]
    model: Option<PathBuf>,
    /// Embedding-Cache (Standard: $XDG_CACHE_HOME/oxiframe/emb)
    #[arg(long)]
    cache_dir: Option<PathBuf>,
    /// Ausgabeordner für CSVs und report.md
    #[arg(long)]
    out: PathBuf,
    /// Ziel-FPR für die Empfehlung
    #[arg(long, default_value_t = 1e-3)]
    max_fpr: f64,
    /// Auch den PDQ-Teil nur auf die Embedding-Teilmenge (emb=1) beschränken (Embeddings nutzen immer nur diese)
    #[arg(long)]
    emb_only_subset: bool,
    /// Alignment-Raster offset_tolerance x max_gap x min_matches auswerten
    #[arg(long)]
    align_grid: bool,
    /// Zahl der Threads
    #[arg(short = 'j', long, default_value_t = default_jobs())]
    jobs: usize,
    /// Mindestqualität für Empfehlung, Clip-Ebene und Alignment (0, 10, ..., 80)
    #[arg(long, default_value_t = MatchConfig::default().min_quality)]
    min_quality: u8,
}

fn default_jobs() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get())
}

/// Elementtyp der Vektoren im Embedding-Index.
#[derive(Clone, Copy, clap::ValueEnum)]
enum DtypeArg {
    I8,
    F32,
}

#[derive(Subcommand)]
enum EmbedIndexCommand {
    /// Videos einbetten und einen Embedding-Index schreiben
    Build {
        /// Zieldatei des Index
        #[arg(short, long)]
        output: PathBuf,
        /// Ordner mit model.safetensors (siglip-base-patch16-224)
        #[arg(long, env = "OXIFRAME_MODEL_DIR")]
        model: PathBuf,
        /// Elementtyp der gespeicherten Vektoren
        #[arg(long, value_enum, default_value_t = DtypeArg::I8)]
        dtype: DtypeArg,
        /// Ordner für den Embedding-Cache (Standard: $XDG_CACHE_HOME/oxiframe/emb)
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// Cache nicht benutzen
        #[arg(long)]
        no_cache: bool,
        #[arg(required = true)]
        videos: Vec<PathBuf>,
    },
    /// Mehrere Embedding-Indizes zu einem zusammenfügen
    Merge {
        /// Zieldatei
        #[arg(short, long)]
        output: PathBuf,
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
    },
    /// Ein Video gegen den Embedding-Index suchen
    Query {
        index: PathBuf,
        video: PathBuf,
        /// Ordner mit model.safetensors (siglip-base-patch16-224)
        #[arg(long, env = "OXIFRAME_MODEL_DIR")]
        model: PathBuf,
        /// Mindest-Kosinus-Ähnlichkeit für einen Treffer (unkalibriert)
        #[arg(long, default_value_t = 0.90)]
        threshold: f32,
        /// Nur Videos ausgeben, bei denen mindestens ein Anteil diesen Wert erreicht (0..=1)
        #[arg(long, default_value_t = 0.1)]
        min_share: f64,
        /// Ordner für den Embedding-Cache (Standard: $XDG_CACHE_HOME/oxiframe/emb)
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// Cache nicht benutzen
        #[arg(long)]
        no_cache: bool,
        #[command(flatten)]
        align: AlignArgs,
    },
    /// Den gesamten Inhalt einer Embedding-Indexdatei prüfen (liest die ganze Datei)
    Verify { index: PathBuf },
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

/// Exit-Codes: 0 Erfolg, 1 sonstiger Fehler, 2 Aufruf (clap), 3 Video von der Kette nicht unterstützt (`unsupported:<grund>`).
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:?}");
            match error.downcast_ref::<VideoRejected>() {
                Some(r) if r.kind == RejectKind::Unsupported => ExitCode::from(3),
                _ => ExitCode::FAILURE,
            }
        }
    }
}

/// Zählt übersprungene Videos je Grund (`unsupported:codec` usw.) für die Zusammenfassung am Ende.
#[derive(Default)]
struct Skipped {
    total: usize,
    reasons: BTreeMap<String, usize>,
}

impl Skipped {
    fn add(&mut self, error: &anyhow::Error) {
        self.total += 1;
        eprintln!("  übersprungen: {error:#}");
        let reason = reject_code(error).unwrap_or_else(|| "sonstiger Fehler".to_owned());
        *self.reasons.entry(reason).or_default() += 1;
    }

    fn summary(&self) {
        for (reason, n) in &self.reasons {
            eprintln!("{n}x {reason}");
        }
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let sampling = Sampling {
        seconds_per_hash: cli.seconds_per_hash,
        downsample: cli.downsample.map(|n| (n, n)),
    };
    let decode = Decode::auto(cli.threads);
    let query_sampling = Sampling {
        seconds_per_hash: cli.query_seconds_per_hash.unwrap_or(cli.seconds_per_hash),
        ..sampling
    };
    let hash_with = |video: &PathBuf, sampling: Sampling| -> Result<_> {
        let mut frames = hash_video_with(video, sampling, decode)?;
        if let Some(d) = cli.merge_distance {
            frames = merge_similar(&frames, d);
        }
        Ok(frames)
    };
    let hash = |video: &PathBuf| hash_with(video, sampling);
    let hash_query = |video: &PathBuf| hash_with(video, query_sampling);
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
            let (query_frames, target_frames) = (hash_query(query)?, hash(target)?);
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
            use oxiframe::embed::{Embedder, compare_embeddings};
            let embedder = Embedder::load(model)?;
            let (q_step, t_step) = (query_sampling.seconds_per_hash, cli.seconds_per_hash);
            let (q, t) = (
                embed_video_with(&embedder, query, q_step, decode)?,
                embed_video_with(&embedder, target, t_step, decode)?,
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
            let mut skipped = Skipped::default();
            // Mehrere Videos gleichzeitig; die Ergebnisse kommen in der Reihenfolge der Kommandozeile an,
            // der Index ist byte-gleich zum seriellen Lauf.
            let workers = video_workers(decode, videos.len());
            let per_video = decode.shared_by(workers);
            let hash_one = |video: &PathBuf| -> Result<_> {
                let mut frames = hash_video_with(video, sampling, per_video)?;
                if let Some(d) = cli.merge_distance {
                    frames = merge_similar(&frames, d);
                }
                Ok(frames)
            };
            for_each_video(videos, workers, hash_one, |i, result| {
                let video = &videos[i];
                eprintln!("[{}/{}] {}", i + 1, videos.len(), video.display());
                match result {
                    Ok(frames) => {
                        let n = builder.add_video(video.to_string_lossy(), &frames, *min_quality);
                        eprintln!("  {n} von {} Frames indexiert", frames.len());
                    }
                    Err(e) => {
                        skipped.add(&e);
                    }
                }
            });
            if skipped.total == videos.len() {
                skipped.summary();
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
            if skipped.total > 0 {
                skipped.summary();
                bail!("{} Video(s) übersprungen", skipped.total);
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
            let frames = hash_query(video)?;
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
            print_matches(&matches);
        }
        Command::Eval(a) => {
            oxiframe::eval::run_eval(&oxiframe::eval::EvalRun {
                corpus: a.corpus.clone(),
                pdq_index: a.pdq_index.clone(),
                emb_index: a.emb_index.clone(),
                model: a.model.clone(),
                cache_dir: a.cache_dir.clone(),
                out: a.out.clone(),
                max_fpr: a.max_fpr,
                emb_only_subset: a.emb_only_subset,
                align_grid: a.align_grid,
                jobs: a.jobs,
                min_quality: a.min_quality,
                sampling,
                merge_distance: cli.merge_distance,
            })?;
        }
        Command::EmbedIndex(cmd) => {
            run_embed_index(
                cmd,
                cli.seconds_per_hash,
                query_sampling.seconds_per_hash,
                decode,
                align_config,
            )?;
        }
    }
    Ok(())
}

/// Ausgabe der Videotreffer (Index und Embedding-Index).
fn print_matches(matches: &[AlignedMatch]) {
    if matches.is_empty() {
        println!("keine Treffer");
        return;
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

/// Embeddings eines Videos, mit Cache, falls ein Ordner gegeben ist.
fn embed_with_cache(
    embedder: &Embedder,
    video: &Path,
    step: f64,
    cache: Option<&Path>,
    decode: Decode,
) -> Result<Vec<FrameEmbedding>> {
    match cache {
        Some(dir) => cached_embed_video_with(embedder, video, step, dir, decode),
        None => embed_video_with(embedder, video, step, decode),
    }
}

/// Cache-Ordner: `--no-cache` schaltet ihn ab, sonst `--cache-dir` oder der Standardordner.
fn cache_dir(given: &Option<PathBuf>, no_cache: bool) -> Option<PathBuf> {
    if no_cache {
        None
    } else {
        given.clone().or_else(default_cache_dir)
    }
}

fn run_embed_index(
    cmd: &EmbedIndexCommand,
    step: f64,
    query_step: f64,
    decode: Decode,
    align_config: impl Fn(&AlignArgs) -> AlignConfig,
) -> Result<()> {
    match cmd {
        EmbedIndexCommand::Build {
            output,
            model,
            dtype,
            cache_dir: cache_arg,
            no_cache,
            videos,
        } => {
            let embedder = Embedder::load(model)?;
            let cache = cache_dir(cache_arg, *no_cache);
            let dtype = match dtype {
                DtypeArg::I8 => Dtype::I8,
                DtypeArg::F32 => Dtype::F32,
            };
            let mut writer =
                EmbIndexWriter::create(output, DIMENSIONS, dtype, embedder.model_id())?;
            let (mut skipped, mut frames_total, mut added) = (Skipped::default(), 0, 0);
            // Mehrere Videos gleichzeitig (nur mit lauter verschiedenen Pfaden: gleiche Pfade teilten sich eine
            // Cache-Datei); `add_video` folgt der Reihenfolge der Kommandozeile, die Indexdatei ist byte-gleich.
            let distinct = videos
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == videos.len();
            let workers = if distinct {
                video_workers(decode, videos.len())
            } else {
                1
            };
            let per_video = decode.shared_by(workers);
            let embed_one = |video: &PathBuf| {
                embed_with_cache(&embedder, video, step, cache.as_deref(), per_video)
            };
            for_each_video(videos, workers, embed_one, |i, embedded| {
                let video = &videos[i];
                eprintln!("[{}/{}] {}", i + 1, videos.len(), video.display());
                let result = embedded
                    .and_then(|frames| writer.add_video(&video.to_string_lossy(), step, &frames));
                match result {
                    Ok(n) => {
                        added += 1;
                        frames_total += n;
                        eprintln!("  {n} Frames indexiert");
                    }
                    Err(e) => {
                        skipped.add(&e);
                    }
                }
            });
            if skipped.total == videos.len() {
                skipped.summary();
                bail!("kein Video konnte verarbeitet werden");
            }
            writer.finish()?;
            println!(
                "{added} Videos, {frames_total} Frames -> {}",
                output.display()
            );
            if skipped.total > 0 {
                skipped.summary();
                bail!("{} Video(s) übersprungen", skipped.total);
            }
        }
        EmbedIndexCommand::Merge { output, inputs } => {
            let paths: Vec<&Path> = inputs.iter().map(PathBuf::as_path).collect();
            embindex::merge(&paths, output)?;
            let merged = EmbIndex::load(output)?;
            println!(
                "{} Videos, {} Frames -> {}",
                merged.video_count(),
                merged.len(),
                output.display()
            );
        }
        EmbedIndexCommand::Verify { index } => {
            let loaded = EmbIndex::load(index)?;
            loaded.verify()?;
            println!(
                "in Ordnung: {} Videos, {} Frames",
                loaded.video_count(),
                loaded.len()
            );
        }
        EmbedIndexCommand::Query {
            index,
            video,
            model,
            threshold,
            min_share,
            cache_dir: cache_arg,
            no_cache,
            align: align_args,
        } => {
            let index = EmbIndex::load(index)?;
            let embedder = Embedder::load(model)?;
            index.check_model(embedder.model_id())?;
            let cache = cache_dir(cache_arg, *no_cache);
            let query = embed_with_cache(&embedder, video, query_step, cache.as_deref(), decode)?;
            let matches = if align_args.align {
                let needed = query_step.max(index.max_step());
                if align_args.offset_tolerance < needed {
                    eprintln!(
                        "Warnung: --offset-tolerance {} s ist kleiner als der Abtastabstand ({needed} s); \
                         Abschnitte können zerfallen",
                        align_args.offset_tolerance
                    );
                }
                index.query_video_aligned(
                    &query,
                    *threshold,
                    *min_share,
                    align_config(align_args),
                )?
            } else {
                index
                    .query_video(&query, *threshold, *min_share)?
                    .into_iter()
                    .map(|video| AlignedMatch {
                        video,
                        segments: Vec::new(),
                    })
                    .collect()
            };
            print_matches(&matches);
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
