//! Abgleich mit dem veröffentlichten Testvektor der Transformers (ohne Python).
//! Aufruf: `OXIFRAME_XCLIP_DIR=models/xclip-b32 cargo run --release -p oxiframe-xclip --example check`

use anyhow::Result;
use oxiframe_xclip::preprocess::Normalise;
use oxiframe_xclip::reference::*;
use oxiframe_xclip::{Parts, XClip};

fn main() -> Result<()> {
    let dir = std::path::PathBuf::from(std::env::var("OXIFRAME_XCLIP_DIR")?);
    let t0 = std::time::Instant::now();
    let model = XClip::load(&dir, Parts::VideoAndText)?;
    println!("geladen in {:.2} s", t0.elapsed().as_secs_f64());
    let norm = Normalise::from_json(&std::fs::read_to_string(
        dir.join("preprocessor_config.json"),
    )?)?;
    let (raw, dims) = read_video_npy(&dir.join("testdata/eating_spaghetti_8_frames.npy"))?;
    println!(
        "Eingabe {dims:?}, Wertebereich {}..{}",
        raw.iter().min().unwrap(),
        raw.iter().max().unwrap()
    );

    let ids = tokenise(&dir, &TEXTS)?;
    println!("Token: {ids:?}");
    let pixels = video_tensor(&raw, dims, &norm, 224, model.device())?;
    let logits = model.logits(&pixels, &ids, false)?;
    println!("logits   {:?}", logits[0]);
    println!("erwartet {EXPECTED_LOGITS:?}");
    let diff = logits[0]
        .iter()
        .zip(EXPECTED_LOGITS)
        .map(|(a, b)| (a - b).abs())
        .fold(0f32, f32::max);
    println!("max |Abweichung| = {diff:.5}");

    let pixels = video_tensor(&raw, dims, &norm, 180, model.device())?;
    let out = model.video(&pixels, true)?;
    println!("hidden shape {:?}", out.last_hidden_state.dims());
    let h = out
        .last_hidden_state
        .narrow(0, 0, 1)?
        .narrow(1, 0, 3)?
        .narrow(2, 0, 3)?
        .squeeze(0)?
        .to_vec2::<f32>()?;
    println!("hidden {h:?}\nerwartet {EXPECTED_HIDDEN:?}");
    let diff = h
        .iter()
        .flatten()
        .zip(EXPECTED_HIDDEN.iter().flatten())
        .map(|(a, b)| (a - b).abs())
        .fold(0f32, f32::max);
    println!("max |Abweichung| = {diff:.5}");
    Ok(())
}
