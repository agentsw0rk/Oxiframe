//! Tests gegen den veröffentlichten Testvektor der Transformers und Selbstkonsistenz.
//!
//! Sie brauchen die Gewichte (`scripts/fetch-xclip.sh`) und laufen nur, wenn `OXIFRAME_XCLIP_DIR` auf den
//! Ordner zeigt; sonst überspringen sie sich (ohne Fehler). Ohne Modell laufen nur die reinen Rechentests im Crate.

use std::path::PathBuf;
use std::sync::OnceLock;

use oxiframe_xclip::preprocess::Normalise;
use oxiframe_xclip::quant::cosine;
use oxiframe_xclip::reference::*;
use oxiframe_xclip::{Parts, XClip};

fn dir() -> Option<PathBuf> {
    let d = PathBuf::from(std::env::var_os("OXIFRAME_XCLIP_DIR").filter(|v| !v.is_empty())?);
    if d.join("model.safetensors").exists()
        && d.join("testdata/eating_spaghetti_8_frames.npy").exists()
    {
        Some(d)
    } else {
        eprintln!("OXIFRAME_XCLIP_DIR ohne Modell oder Testdaten: Test übersprungen");
        None
    }
}

fn model() -> Option<&'static (XClip, PathBuf)> {
    static MODEL: OnceLock<Option<(XClip, PathBuf)>> = OnceLock::new();
    MODEL
        .get_or_init(|| {
            let d = dir()?;
            Some((
                XClip::load(&d, Parts::VideoAndText).expect("Modell laden"),
                d,
            ))
        })
        .as_ref()
}

fn input(dir: &std::path::Path, size: usize, model: &XClip) -> candle_core::Tensor {
    let norm = Normalise::from_json(
        &std::fs::read_to_string(dir.join("preprocessor_config.json")).unwrap(),
    )
    .unwrap();
    let (raw, dims) = read_video_npy(&dir.join("testdata/eating_spaghetti_8_frames.npy")).unwrap();
    assert_eq!(dims, [8, 360, 640, 3]);
    video_tensor(&raw, dims, &norm, size, model.device()).unwrap()
}

#[test]
fn tokenizer_matches_clip_vocabulary() {
    let Some((_, d)) = model() else { return };
    let ids = tokenise(d, &TEXTS).unwrap();
    assert_eq!(
        ids,
        vec![
            vec![49406, 1629, 2054, 49407],
            vec![49406, 4371, 18440, 49407],
            vec![49406, 861, 4266, 49407]
        ]
    );
}

#[test]
fn logits_match_transformers_test_vector() {
    let Some((m, d)) = model() else { return };
    let logits = m
        .logits(&input(d, 224, m), &tokenise(d, &TEXTS).unwrap(), false)
        .unwrap();
    assert_eq!(logits.len(), 1);
    for (got, want) in logits[0].iter().zip(EXPECTED_LOGITS) {
        assert!((got - want).abs() < 1e-3, "{got} gegen {want}");
    }
    // Reihenfolge: „eating spaghetti“ vorn.
    assert!(logits[0][1] > logits[0][0] && logits[0][1] > logits[0][2]);
}

#[test]
fn hidden_state_matches_transformers_interpolation_test() {
    let Some((m, d)) = model() else { return };
    let out = m.video(&input(d, 180, m), true).unwrap();
    assert_eq!(out.last_hidden_state.dims(), &[8, 26, 768]);
    let h = out
        .last_hidden_state
        .narrow(0, 0, 1)
        .unwrap()
        .narrow(1, 0, 3)
        .unwrap()
        .narrow(2, 0, 3)
        .unwrap()
        .squeeze(0)
        .unwrap()
        .to_vec2::<f32>()
        .unwrap();
    for (row, want) in h.iter().zip(EXPECTED_HIDDEN) {
        for (got, w) in row.iter().zip(want) {
            assert!((got - w).abs() < 2e-4, "{got} gegen {w}");
        }
    }
    // Ohne `interpolate` muss die abweichende Größe abgelehnt werden (Test der Transformers: ValueError).
    assert!(m.video(&input(d, 180, m), false).is_err());
}

#[test]
fn single_and_batched_embeddings_agree_and_video_only_load_matches() {
    let Some((m, d)) = model() else { return };
    let pixels = input(d, 224, m);
    let one: Vec<f32> = m
        .video(&pixels, false)
        .unwrap()
        .video_embeds
        .flatten_all()
        .unwrap()
        .to_vec1()
        .unwrap();
    assert_eq!(one.len(), 512);
    // Zwei Videos im Stapel (das zweite ist das erste, Frames umgekehrt) und das erste einzeln.
    let frames: Vec<Vec<f32>> = (0..8)
        .map(|i| {
            pixels
                .narrow(1, i, 1)
                .unwrap()
                .flatten_all()
                .unwrap()
                .to_vec1()
                .unwrap()
        })
        .collect();
    let rev: Vec<Vec<f32>> = frames.iter().rev().cloned().collect();
    let both = m.embed_segments(&[frames.clone(), rev], 224).unwrap();
    let alone = m.embed_segments(&[frames], 224).unwrap();
    assert!(cosine(&one, &both[0]) > 1.0 - 1e-6);
    assert!(cosine(&both[0], &alone[0]) > 1.0 - 1e-6);
    // Der Videovektor hängt nicht vom Textzweig ab: Laden ohne Text ergibt dasselbe.
    let video_only = XClip::load(d, Parts::VideoOnly).unwrap();
    let v: Vec<f32> = video_only
        .video(&pixels, false)
        .unwrap()
        .video_embeds
        .flatten_all()
        .unwrap()
        .to_vec1()
        .unwrap();
    assert!(cosine(&one, &v) > 1.0 - 1e-7);
    assert_eq!(video_only.model_id(), m.model_id());
    // Ohne Textzweig sind Logits ein Fehler, kein Absturz.
    assert!(
        video_only
            .logits(&pixels, &[vec![49406, 49407]], false)
            .is_err()
    );
}
