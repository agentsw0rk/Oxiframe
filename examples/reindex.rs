//! Hilfsprogramm: fügt vorhandene Indizes zusammen und fasst dabei optional ähnliche Frames zusammen,
//! ohne die Videos neu zu hashen (z. B. Merge-Indizes für die Kalibrierung aus einem dichten Index).
//!
//! Aufruf: `cargo run --release --example reindex -- OUT.idx MERGE|aus IN.idx...`
//! `MERGE` ist die Zusammenfassungsdistanz `d` (siehe `matching::merge_similar`), `aus` lässt die Frames unverändert.
use anyhow::{Context, Result, bail};
use oxiframe::hash::FrameHash;
use oxiframe::index::{Index, IndexBuilder};
use oxiframe::matching::merge_similar;
use std::path::Path;

fn flush(
    current: Option<(String, Vec<FrameHash>)>,
    merge: Option<u32>,
    builder: &mut IndexBuilder,
) {
    if let Some((name, frames)) = current {
        let frames = match merge {
            Some(d) => merge_similar(&frames, d),
            None => frames,
        };
        let kept = builder.add_video(name, &frames, 0);
        eprintln!("{kept} Frames");
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        bail!("Aufruf: reindex OUT.idx MERGE|aus IN.idx...");
    }
    let merge: Option<u32> = if args[2] == "aus" {
        None
    } else {
        Some(
            args[2]
                .parse()
                .context("MERGE muss eine Zahl oder `aus` sein")?,
        )
    };
    let mut builder = IndexBuilder::default();
    for path in &args[3..] {
        let index = Index::load(Path::new(path)).with_context(|| format!("{path} laden"))?;
        let mut current: Option<(String, Vec<FrameHash>)> = None;
        for id in 0..index.len() as u32 {
            let name = index.video_of(id).context("Frame ohne Video")?.to_string();
            if current.as_ref().is_none_or(|c| c.0 != name) {
                flush(current.take(), merge, &mut builder);
                current = Some((name, Vec::new()));
            }
            if let Some(c) = current.as_mut() {
                c.1.push(index.frame(id));
            }
        }
        flush(current.take(), merge, &mut builder);
    }
    builder.build()?.save(Path::new(&args[1]))?;
    Ok(())
}
