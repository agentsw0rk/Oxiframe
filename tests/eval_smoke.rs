//! Smoke-Test für `oxiframe eval` (PDQ-Teil) mit einem Mini-Korpus aus den Testvideos in `testdata/`.
//!
//! Film `orig` (und `other`, dessen Hold-out das ganze Video ist) im Index; Anfragen: `clip.mp4`
//! (Ausschnitt 5..13 s), `reenc.mkv` (stark komprimiert), `crop.mp4`, `flip.mp4`, dazu `other.mp4` als Negativ. Manifest und TSVs entstehen in `$TMPDIR/oxiframe-eval-smoke-*`.
//!
//! Ohne `ffmpeg`/`ffprobe` im PATH oder ohne die Testvideos überspringt sich der Test (die Videos
//! erzeugt `scripts/run-tests.sh video`).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use oxiframe::align::AlignConfig;
use oxiframe::embed::{Embedder, cached_embed_video};
use oxiframe::embindex::{Dtype, EmbIndexWriter};
use oxiframe::eval::{
    AnalysisOptions, Corpus, EvalRun, PdqEvalOptions, SAMEFILM, analyze, eval_align, eval_pdq,
    run_eval,
};
use oxiframe::hash::hash_video;
use oxiframe::index::IndexBuilder;
use oxiframe::ingest::Sampling;

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

const MANIFEST: &str = "clip\tkind\tfilm\tstart\tlen\ttempo\ttransform\tgroup\temb\n\
    clip.mp4\tpos\torig\t5\t8\t1\tcopy\tg1\t0\n\
    reenc.mkv\tpos\torig\t0\t20\t1\tcrf38\tg2\t0\n\
    crop.mp4\tpos\torig\t0\t20\t1\tcrop20\tg3\t0\n\
    flip.mp4\tpos\torig\t0\t20\t1\thflip\tg4\t0\n\
    other.mp4\tneg\t-\t-\t20\t-\tsynthetic\ts1\t0\n\
";

const CLIPS: [&str; 5] = ["clip.mp4", "reenc.mkv", "crop.mp4", "flip.mp4", "other.mp4"];

fn setup(name: &str) -> Result<Option<PathBuf>> {
    if !have("ffmpeg") || !have("ffprobe") {
        eprintln!("ffmpeg/ffprobe nicht gefunden, eval-Smoke-Test übersprungen");
        return Ok(None);
    }
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
    let needed = ["orig.mp4", "other.mp4"];
    if !needed.iter().chain(&CLIPS).all(|f| data.join(f).exists()) {
        eprintln!("Testvideos fehlen (scripts/run-tests.sh video), eval-Smoke-Test übersprungen");
        return Ok(None);
    }
    let dir = std::env::temp_dir().join(format!("oxiframe-eval-smoke-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("clips"))?;
    for c in CLIPS {
        std::fs::copy(data.join(c), dir.join("clips").join(c))?;
    }
    std::fs::write(dir.join("manifest.tsv"), MANIFEST)?;
    std::fs::write(
        dir.join("holdouts.tsv"),
        "film\tstart\tende\nother\t0\t20\n",
    )?;
    std::fs::write(
        dir.join("films.tsv"),
        "film\tpfad\tdauer\tfps\norig\torig.mp4\t20\t25\nother\tother.mp4\t20\t25\n",
    )?;

    // Dichter Filmindex (0,2 s, Qualität 0).
    let dense = Sampling {
        seconds_per_hash: 0.2,
        downsample: None,
    };
    let mut builder = IndexBuilder::default();
    for f in needed {
        let path = data.join(f);
        let frames = hash_video(&path, dense)?;
        builder.add_video(path.to_string_lossy(), &frames, 0);
    }
    builder.build()?.save(&dir.join("films.idx"))?;
    Ok(Some(dir))
}

#[test]
fn eval_pdq_on_mini_corpus() -> Result<()> {
    let Some(dir) = setup("lib")? else {
        return Ok(());
    };
    let corpus = Corpus::load(&dir)?;
    let src = eval_pdq(&PdqEvalOptions {
        corpus: &corpus,
        index: &dir.join("films.idx"),
        sampling: Sampling::default(),
        merge_distance: None,
        jobs: 2,
        align_quality: 0,
    })?;
    assert!(src.notes.is_empty(), "{:?}", src.notes);

    // Treffer bei d <= 31 (Score >= 225) für Ausschnitt und Neukodierung.
    for clip in ["clip.mp4", "reenc.mkv"] {
        let frames: Vec<_> = src
            .frames
            .iter()
            .filter(|o| o.clip == clip && o.quality == 0)
            .collect();
        assert!(!frames.is_empty(), "{clip}: keine Frames");
        let found = frames
            .iter()
            .filter(|o| o.genuine.is_some_and(|g| g >= 225.0))
            .count();
        assert_eq!(
            found,
            frames.len(),
            "{clip}: nicht alle Frames bei d=31 erkannt"
        );
        let recs = src
            .pairs
            .iter()
            .filter(|r| r.clip == clip && r.quality == 0 && r.label);
        let row = eval_align(recs, 225.0, AlignConfig::default())?;
        assert_eq!((row.n_pos, row.hits), (1, 1), "{clip}: kein Segment");
        assert!(
            row.start_median.unwrap() < 1.0,
            "{clip}: Startfehler {row:?}"
        );
    }

    // Negative: kein Frame erreicht d <= 31 gegen einen fremden Film (other ist ausgeblendet).
    {
        let clip = "other.mp4";
        let worst = src
            .frames
            .iter()
            .filter(|o| o.clip == clip)
            .map(|o| o.imp_cross.max(o.imp_same))
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(worst < 225.0, "{clip}: Fehltreffer mit Score {worst}");
    }
    assert!(src.frames.iter().all(|o| o.category != SAMEFILM));

    // Ausgabe: CSVs und Bericht.
    let out = dir.join("out");
    let opts = AnalysisOptions {
        max_fpr: 1e-3,
        min_quality: 0,
        shares: vec![0.05, 0.1, 0.2, 0.3, 0.5],
        align_grid: true,
        jobs: 2,
        clip_film: Default::default(),
    };
    let section = analyze(&src, &opts, &out)?;
    assert!(section.contains("Empfehlung"));
    Ok(())
}

#[test]
fn run_eval_writes_outputs() -> Result<()> {
    let Some(dir) = setup("cli")? else {
        return Ok(());
    };
    let out = dir.join("out-cli");
    run_eval(&EvalRun {
        corpus: dir.clone(),
        pdq_index: Some(dir.join("films.idx")),
        emb_index: Vec::new(),
        model: None,
        cache_dir: None,
        out: out.clone(),
        max_fpr: 1e-3,
        emb_only_subset: false,
        align_grid: false,
        jobs: 2,
        min_quality: 0,
        sampling: Sampling::default(),
        merge_distance: None,
    })?;
    for f in [
        "frames_pdq.csv",
        "roc_pdq.csv",
        "pairs_pdq.csv",
        "align_pdq.csv",
        "report.md",
    ] {
        let p = out.join(f);
        assert!(p.metadata()?.len() > 0, "{f} fehlt oder ist leer");
    }
    assert!(
        dir.join("pdq").join("clip.mp4.json").exists(),
        "Hash-Cache fehlt"
    );
    let report = std::fs::read_to_string(out.join("report.md"))?;
    assert!(report.contains("Empfehlung") && report.contains("Alignment"));

    // Der Embedding-Teil ohne Modell meldet das klar.
    let err = run_eval(&EvalRun {
        corpus: dir.clone(),
        pdq_index: None,
        emb_index: vec![dir.join("a.emb")],
        model: None,
        cache_dir: None,
        out,
        max_fpr: 1e-3,
        emb_only_subset: false,
        align_grid: false,
        jobs: 1,
        min_quality: 0,
        sampling: Sampling::default(),
        merge_distance: None,
    })
    .unwrap_err();
    assert!(format!("{err:#}").contains("--model"), "{err:#}");
    Ok(())
}

/// Embedding-Teil: nur mit `OXIFRAME_SIGLIP_DIR`. Zweiter Lauf nutzt nur den Cache.
#[test]
fn run_eval_embeddings() -> Result<()> {
    let Ok(model) = std::env::var("OXIFRAME_SIGLIP_DIR") else {
        eprintln!("OXIFRAME_SIGLIP_DIR nicht gesetzt, Embedding-Smoke-Test übersprungen");
        return Ok(());
    };
    let Some(dir) = setup("emb")? else {
        return Ok(());
    };
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
    let model = PathBuf::from(model);
    let embedder = Embedder::load(&model)?;
    let cache = dir.join("cache");
    let sampling = Sampling {
        seconds_per_hash: 1.0,
        downsample: None,
    };
    let mut paths = Vec::new();
    for dtype in [Dtype::I8, Dtype::F32] {
        let path = dir.join(format!("films-{dtype:?}.emb"));
        let mut writer = EmbIndexWriter::create(&path, 768, dtype, embedder.model_id())?;
        for f in ["orig.mp4", "other.mp4"] {
            let frames = cached_embed_video(&embedder, &data.join(f), 1.0, &cache)?;
            writer.add_video(f, 1.0, &frames)?;
        }
        writer.finish()?;
        paths.push(path);
    }
    drop(embedder);
    // Teilmenge: clip.mp4, reenc.mkv und other.mp4 (die übrigen Zeilen haben emb=0).
    let manifest = std::fs::read_to_string(dir.join("manifest.tsv"))?
        .lines()
        .enumerate()
        .map(|(i, l)| match l.split('\t').next() {
            Some("clip.mp4" | "reenc.mkv" | "other.mp4") if i > 0 => {
                format!("{}1", &l[..l.len() - 1])
            }
            _ => l.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(dir.join("manifest.tsv"), manifest + "\n")?;

    let run = |out: &Path| {
        run_eval(&EvalRun {
            corpus: dir.clone(),
            pdq_index: None,
            emb_index: paths.clone(),
            model: Some(model.clone()),
            cache_dir: Some(cache.clone()),
            out: out.to_owned(),
            max_fpr: 1e-3,
            emb_only_subset: true,
            align_grid: false,
            jobs: 2,
            min_quality: 0,
            sampling,
            merge_distance: None,
        })
    };
    let out = dir.join("out-emb");
    run(&out)?;
    for f in [
        "frames_emb_i8.csv",
        "frames_emb_f32.csv",
        "roc_emb_f32.csv",
        "pairs_emb_i8.csv",
        "align_emb_f32.csv",
        "report.md",
    ] {
        assert!(out.join(f).metadata()?.len() > 0, "{f} fehlt oder ist leer");
    }
    let report = std::fs::read_to_string(out.join("report.md"))?;
    assert!(report.contains("emb_i8") && report.contains("emb_f32"));
    // Die Teilmenge hat 3 Clips.
    let frames = std::fs::read_to_string(out.join("frames_emb_f32.csv"))?;
    let clips: std::collections::BTreeSet<&str> = frames
        .lines()
        .skip(1)
        .filter_map(|l| l.split(',').next())
        .collect();
    assert_eq!(
        clips.into_iter().collect::<Vec<_>>(),
        ["clip.mp4", "other.mp4", "reenc.mkv"]
    );
    // Echte Treffer: Ausschnitt und Neukodierung sind sehr ähnlich zum Original.
    for l in frames
        .lines()
        .skip(1)
        .filter(|l| l.starts_with("clip.mp4,"))
    {
        let genuine: f32 = l.split(',').nth(4).unwrap().parse()?;
        assert!(genuine > 0.9, "clip.mp4: echter Treffer nur {genuine}");
    }
    // Zweiter Lauf: Cache vorhanden (Datei zählen), Ergebnis gleich.
    let n_cache = std::fs::read_dir(&cache)?.count();
    run(&dir.join("out-emb2"))?;
    assert_eq!(std::fs::read_dir(&cache)?.count(), n_cache);
    assert_eq!(
        std::fs::read_to_string(dir.join("out-emb2").join("frames_emb_i8.csv"))?,
        std::fs::read_to_string(out.join("frames_emb_i8.csv"))?
    );
    Ok(())
}

/// Ein Clip, den die Kette ablehnt, wird mit seinem Grund vermerkt und übersprungen; der Lauf geht weiter.
#[test]
fn eval_pdq_skips_rejected_clip() -> Result<()> {
    let Some(dir) = setup("rejected")? else {
        return Ok(());
    };
    let reject = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/clips/reject_444.mp4");
    std::fs::copy(&reject, dir.join("clips/reject_444.mp4"))?;
    let manifest = format!("{MANIFEST}reject_444.mp4\tneg\t-\t-\t20\t-\tsynthetic\ts2\t0\n");
    std::fs::write(dir.join("manifest.tsv"), manifest)?;
    let corpus = Corpus::load(&dir)?;
    let src = eval_pdq(&PdqEvalOptions {
        corpus: &corpus,
        index: &dir.join("films.idx"),
        sampling: Sampling::default(),
        merge_distance: None,
        jobs: 2,
        align_quality: 0,
    })?;
    assert_eq!(src.notes.len(), 1, "{:?}", src.notes);
    assert!(
        src.notes[0].contains("reject_444.mp4") && src.notes[0].contains("unsupported:pix_fmt"),
        "{:?}",
        src.notes
    );
    assert!(src.frames.iter().all(|o| o.clip != "reject_444.mp4"));
    assert!(src.frames.iter().any(|o| o.clip == "clip.mp4"));
    Ok(())
}
