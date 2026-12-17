//! Golden-Test: Die reine Rust-Videokette (`oxiframe_video`, ohne ffmpeg) muss für jeden Clip in
//! `tests/golden/clips` dieselbe Ausgabe liefern wie die alte `oxiframe hash` (ffmpeg), die in
//! `tests/golden/expected/` Byte für Byte festgehalten ist; oder, wo die Kette ablehnt, mit dem erwarteten
//! Grund (`<clip>.sph<S>[.ds<N>].reject`). Dazu die Prüfsummen der Clips gegen `tests/golden/SHA256SUMS`.
//! Herkunft und Erzeugung: `tests/golden/README.md`, `scripts/make-golden.sh`.
//!
//! Die Ausgabe ist `to_json` der Kette (gleiche Serialisierung wie `oxiframe hash`) plus Zeilenumbruch. Geprüft
//! werden Voll- und Überspring-Modus. Die Datei braucht weder ffmpeg noch ffprobe.

use std::fs;
use std::path::{Path, PathBuf};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// SHA-256 (FIPS 180-4), nur für die Prüfsummen der Clips; keine zusätzliche Abhängigkeit.
fn sha256(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut s = h;
        for i in 0..64 {
            let s1 = s[4].rotate_right(6) ^ s[4].rotate_right(11) ^ s[4].rotate_right(25);
            let ch = (s[4] & s[5]) ^ (!s[4] & s[6]);
            let t1 = s[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = s[0].rotate_right(2) ^ s[0].rotate_right(13) ^ s[0].rotate_right(22);
            let maj = (s[0] & s[1]) ^ (s[0] & s[2]) ^ (s[1] & s[2]);
            let t2 = s0.wrapping_add(maj);
            s = [
                t1.wrapping_add(t2),
                s[0],
                s[1],
                s[2],
                s[3].wrapping_add(t1),
                s[4],
                s[5],
                s[6],
            ];
        }
        for (x, y) in h.iter_mut().zip(s) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

#[test]
fn sha256_known_values() {
    assert_eq!(
        sha256(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256(&[b'a'; 1000]),
        "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
    );
}

#[test]
fn clips_match_sha256sums() {
    let dir = golden_dir();
    let sums = fs::read_to_string(dir.join("SHA256SUMS")).expect("tests/golden/SHA256SUMS");
    let mut listed = Vec::new();
    for line in sums.lines().filter(|l| !l.trim().is_empty()) {
        let (sum, name) = line.split_once("  ").expect("Zeile `<sha256>  <Pfad>`");
        let data = fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(sha256(&data), sum, "Prüfsumme von {name}");
        listed.push(name.to_owned());
    }
    // Jeder Clip im Ordner ist aufgeführt, und es gibt keine verwaisten Einträge.
    let mut present: Vec<String> = fs::read_dir(dir.join("clips"))
        .unwrap()
        .map(|e| format!("clips/{}", e.unwrap().file_name().to_string_lossy()))
        .collect();
    present.sort();
    listed.sort();
    assert_eq!(present, listed, "Clips im Ordner und in SHA256SUMS");
}

/// Ein erwarteter Fall: Clip, `--seconds-per-hash`, `--downsample` und die Erwartung.
struct Case {
    clip: String,
    seconds_per_hash: f64,
    downsample: Option<u32>,
    expect: Expect,
}

enum Expect {
    /// Ausgabe der alten CLI, mit Zeilenumbruch.
    Output(String),
    /// Fehlertext der Kette beginnt mit diesem Grund (`unsupported:<grund>`).
    Reject(String),
}

fn load_cases() -> Vec<Case> {
    let dir = golden_dir().join("expected");
    let mut cases = Vec::new();
    for entry in fs::read_dir(&dir).expect("tests/golden/expected") {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        // `.ffmpeg.json` ist nur Information zu abgelehnten Clips.
        let (stem, reject) = if let Some(s) = file.strip_suffix(".reject") {
            (s, true)
        } else if file.ends_with(".ffmpeg.json") {
            continue;
        } else if let Some(s) = file.strip_suffix(".json") {
            (s, false)
        } else {
            panic!("unerwartete Datei in expected/: {file}");
        };
        let (clip, tag) = stem.rsplit_once(".sph").expect("Name `<clip>.sph<S>`");
        let (sph, downsample) = match tag.split_once(".ds") {
            Some((s, d)) => (s, Some(d.parse().expect("--downsample"))),
            None => (tag, None),
        };
        let text = fs::read_to_string(&path).unwrap();
        cases.push(Case {
            clip: clip.to_owned(),
            seconds_per_hash: sph.parse().expect("--seconds-per-hash"),
            downsample,
            expect: if reject {
                Expect::Reject(text.trim().to_owned())
            } else {
                Expect::Output(text)
            },
        });
    }
    cases.sort_by(|a, b| {
        (&a.clip, a.downsample, a.seconds_per_hash.to_bits()).cmp(&(
            &b.clip,
            b.downsample,
            b.seconds_per_hash.to_bits(),
        ))
    });
    cases
}

#[cfg(unix)]
#[test]
fn chain_matches_golden() {
    use oxiframe_video::{FileSource, Mode, Options};

    let cases = load_cases();
    assert!(cases.len() >= 60, "zu wenige Golden-Fälle: {}", cases.len());
    let (mut equal, mut rejected) = (0, 0);
    for case in &cases {
        let path = golden_dir().join("clips").join(&case.clip);
        let name = format!(
            "{} sph={} ds={:?}",
            case.clip, case.seconds_per_hash, case.downsample
        );
        for mode in [Mode::Full, Mode::SkipNonRef] {
            let src = FileSource::open(&path).unwrap();
            let options = Options {
                seconds_per_hash: case.seconds_per_hash,
                mode,
                part: None,
            };
            let result =
                oxiframe_video::hash_video_scaled(&src, &options, case.downsample.map(|n| (n, n)))
                    .map(|r| r.frames);
            match &case.expect {
                Expect::Output(expected) => {
                    let got = format!("{}\n", oxiframe_video::to_json(&result));
                    assert!(
                        got == *expected,
                        "{name} {mode:?}: Ausgabe weicht vom Golden ab"
                    );
                }
                Expect::Reject(reason) => {
                    let error = result.expect_err(&format!("{name} {mode:?}: Ablehnung erwartet"));
                    assert!(
                        error.to_string().starts_with(reason.as_str()),
                        "{name} {mode:?}: erwartet {reason}, erhalten {error}"
                    );
                }
            }
        }
        match case.expect {
            Expect::Output(_) => equal += 1,
            Expect::Reject(_) => rejected += 1,
        }
    }
    println!("Golden: {equal} bitgleich, {rejected} erwartete Ablehnungen");
}

/// Jeder Clip hat mindestens einen Golden-Fall.
#[test]
fn every_clip_has_a_golden() {
    let cases = load_cases();
    for entry in fs::read_dir(golden_dir().join("clips")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            cases.iter().any(|c| c.clip == name),
            "{name}: kein Golden in expected/"
        );
    }
}
