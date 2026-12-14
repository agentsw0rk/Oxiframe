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

    // Der Embedding-Teil meldet klar "nicht implementiert".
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
    assert!(format!("{err:#}").contains("nicht implementiert"));
    Ok(())
}
