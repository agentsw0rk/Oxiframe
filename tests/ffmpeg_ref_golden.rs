//! Abnahme des Dev-Crates `oxiframe-ffmpeg-ref`: Für jeden Golden-Clip liefert die ffmpeg-Referenz (Bibliothek,
//! dieselbe Funktion wie das Programm `oxiframe-ffmpeg-ref hash`) Byte für Byte die Ausgabe der alten
//! `oxiframe hash` aus `tests/golden/expected/` (auch `--downsample`; bei abgelehnten Clips die
//! `.ffmpeg.json`-Dateien). Beweist, dass der Umzug des ffmpeg-Codes ins Dev-Crate nichts ändert.
//! Ohne `ffmpeg`/`ffprobe` überspringt sich der Test.

use std::fs;
use std::path::Path;
use std::process::Command;

use oxiframe_ffmpeg_ref::{Sampling, hash_video};

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn ffmpeg_ref_equals_golden() {
    if !have("ffmpeg") || !have("ffprobe") {
        eprintln!("ffmpeg/ffprobe fehlen: Test übersprungen");
        return;
    }
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let mut checked = 0;
    for entry in fs::read_dir(golden.join("expected")).unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        let Some(stem) = file.strip_suffix(".json") else {
            continue;
        };
        let stem = stem.strip_suffix(".ffmpeg").unwrap_or(stem);
        let (clip, tag) = stem.rsplit_once(".sph").unwrap();
        let (sph, downsample) = match tag.split_once(".ds") {
            Some((s, d)) => (s, Some(d.parse::<u32>().unwrap())),
            None => (tag, None),
        };
        let frames = hash_video(
            &golden.join("clips").join(clip),
            Sampling {
                seconds_per_hash: sph.parse().unwrap(),
                downsample: downsample.map(|n| (n, n)),
            },
        )
        .unwrap_or_else(|e| panic!("{file}: {e:#}"));
        let got = format!("{}\n", serde_json::to_string(&frames).unwrap());
        assert!(
            got == fs::read_to_string(&path).unwrap(),
            "{file}: weicht ab"
        );
        checked += 1;
    }
    println!("ffmpeg-ref gleich Golden: {checked} Fälle");
    assert!(checked >= 60, "zu wenige Fälle: {checked}");
}
