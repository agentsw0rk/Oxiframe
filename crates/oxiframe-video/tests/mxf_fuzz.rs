//! Fuzz-Test des MXF-Demuxers: verstümmelte Kopien (Bitflips, Abschneiden, Längenfelder der KLVs,
//! Blöcke vertauschen) dürfen nie Panik, Hänger oder riesige Lesepuffer auslösen; erwartet wird
//! `Ok` oder ein Fehlerwert. `MXF_FUZZ=<n>` ändert die Zahl der Kopien je Vorlage (Standard 200).
//! Vorlagen: selbstgebaute Dateien (Builder aus `mxf_synth.rs`) und ein kleiner ffmpeg-Clip.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::Command;
use std::time::{Duration, Instant};

use oxiframe_video::mxf;
use oxiframe_video::{ByteSource, SliceSource};

mod mxf_common;
use mxf_common as synth;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

/// Zeichnet auf, wie viel in einem Zug verlangt und insgesamt gelesen wird.
struct Probe<'a> {
    data: &'a [u8],
    max_buf: Cell<usize>,
    total: Cell<u64>,
    calls: Cell<u64>,
}

impl ByteSource for Probe<'_> {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, String> {
        self.max_buf.set(self.max_buf.get().max(buf.len()));
        self.calls.set(self.calls.get() + 1);
        let r = SliceSource(self.data).read_at(offset, buf)?;
        self.total.set(self.total.get() + r as u64);
        Ok(r)
    }
}

fn mutate(seed: &[u8], rng: &mut Rng, keys: &[usize]) -> Vec<u8> {
    let mut d = seed.to_vec();
    match rng.below(6) {
        0 => {
            // Bitflips, bevorzugt im Strukturbereich am Anfang und Ende.
            for _ in 0..1 + rng.below(8) {
                let region = rng.below(3);
                let p = match region {
                    0 => rng.below(d.len().min(40_000)),
                    1 => d.len().saturating_sub(1 + rng.below(d.len().min(40_000))),
                    _ => rng.below(d.len()),
                };
                if let Some(b) = d.get_mut(p) {
                    *b ^= 1 << rng.below(8);
                }
            }
        }
        1 => {
            let n = rng.below(d.len());
            d.truncate(n);
        }
        2 | 3 => {
            // Längenfeld eines KLV (BER) überschreiben.
            for _ in 0..1 + rng.below(3) {
                if keys.is_empty() {
                    break;
                }
                let k = keys[rng.below(keys.len())] + 16;
                let vals: [&[u8]; 6] = [
                    &[0xff],
                    &[0x84, 0xff, 0xff, 0xff, 0xff],
                    &[0x88, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
                    &[0x89, 1, 2, 3, 4, 5, 6, 7, 8],
                    &[0x80],
                    &[0x00],
                ];
                let v = vals[rng.below(vals.len())];
                for (i, b) in v.iter().enumerate() {
                    if let Some(x) = d.get_mut(k + i) {
                        *x = *b;
                    }
                }
            }
        }
        4 => {
            // Zufälliges Feld in der Nähe eines Schlüssels (Partition-/Index-Felder) umschreiben.
            for _ in 0..1 + rng.below(4) {
                if keys.is_empty() {
                    break;
                }
                let k = keys[rng.below(keys.len())] + 17 + rng.below(120);
                let v = rng.next().to_be_bytes();
                for (i, b) in v.iter().take(1 + rng.below(8)).enumerate() {
                    if let Some(x) = d.get_mut(k + i) {
                        *x = *b;
                    }
                }
            }
        }
        _ => {
            // Zwei Blöcke vertauschen.
            let n = d.len();
            if n > 200 {
                let a = rng.below(n - 100);
                let b = rng.below(n - 100);
                let len = 1 + rng.below(100);
                for i in 0..len {
                    d.swap(a + i, b + i);
                }
            }
        }
    }
    d
}

fn key_positions(d: &[u8]) -> Vec<usize> {
    let mut v = Vec::new();
    let mut i = 0;
    while i + 16 <= d.len() && v.len() < 5000 {
        if d[i..i + 4] == [0x06, 0x0e, 0x2b, 0x34] {
            v.push(i);
            i += 16;
        } else {
            i += 1;
        }
    }
    v
}

fn fuzz(name: &str, seed: &[u8], count: usize, salt: u64) -> (usize, usize) {
    let keys = key_positions(seed);
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ salt);
    let (mut ok, mut err) = (0, 0);
    let worst = Cell::new(Duration::ZERO);
    for i in 0..count {
        let d = mutate(seed, &mut rng, &keys);
        let probe = Probe {
            data: &d,
            max_buf: Cell::new(0),
            total: Cell::new(0),
            calls: Cell::new(0),
        };
        let t0 = Instant::now();
        let r = catch_unwind(AssertUnwindSafe(|| mxf::open(&probe)));
        let el = t0.elapsed();
        worst.set(worst.get().max(el));
        let r = r.unwrap_or_else(|_| panic!("{name}: Panik bei Kopie {i}"));
        assert!(
            el < Duration::from_secs(20),
            "{name}: Kopie {i} brauchte {el:?}"
        );
        assert!(
            probe.max_buf.get() <= 64 << 20,
            "{name}: Kopie {i} verlangte einen Puffer von {} Bytes",
            probe.max_buf.get()
        );
        assert!(
            probe.total.get() <= 32 * d.len() as u64 + (4 << 20),
            "{name}: Kopie {i} las {} Bytes aus {}",
            probe.total.get(),
            d.len()
        );
        match r {
            Ok(t) => {
                ok += 1;
                // Pakete müssen innerhalb der Datei liegen.
                for p in &t.packets {
                    assert!(p.offset + u64::from(p.size) <= d.len() as u64);
                }
            }
            Err(_) => err += 1,
        }
    }
    eprintln!(
        "{name}: {count} Kopien, {ok} ok, {err} Fehler, langsamste {:?}",
        worst.get()
    );
    (ok, err)
}

fn count() -> usize {
    std::env::var("MXF_FUZZ")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(200)
}

#[test]
fn fuzz_synthetic() {
    let n = count();
    let variants = [
        synth::Opts::default(),
        synth::Opts {
            index_at: 1,
            two_body: true,
            long_ber: true,
            fill: true,
            dark: true,
            run_in: 300,
            ..synth::Opts::default()
        },
        synth::Opts {
            index_at: 2,
            rip: false,
            footer_ptr: false,
            two_body: true,
            ..synth::Opts::default()
        },
        synth::Opts {
            cbr: true,
            cbr_with_entries: true,
            ..synth::Opts::default()
        },
    ];
    for (i, o) in variants.iter().enumerate() {
        let (d, _) = synth::build(o);
        fuzz(&format!("synth{i}"), &d, n, i as u64 + 1);
    }
}

#[test]
fn fuzz_ffmpeg_clip() {
    let ok = ["ffmpeg"].iter().all(|t| {
        Command::new(t)
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    });
    if !ok {
        eprintln!("ffmpeg fehlt: Test übersprungen");
        return;
    }
    let dir = std::env::temp_dir().join(format!("oxiframe-mxf-fuzz-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("seed.mxf");
    let st = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=s=320x180:r=25:d=2")
        .args(["-f", "lavfi", "-i", "sine=f=440:r=48000:d=2", "-map", "0:v"])
        .args(["-map", "1:a", "-map", "1:a"])
        .args([
            "-c:v",
            "mpeg2video",
            "-pix_fmt",
            "yuv422p",
            "-b:v",
            "2M",
            "-g",
            "12",
            "-bf",
            "2",
        ])
        .args(["-c:a", "pcm_s24le", "-ac", "1", "-f", "mxf"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(st.success());
    let seed = std::fs::read(&out).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(mxf::open(&SliceSource(&seed)).is_ok());
    fuzz("ffmpeg-clip", &seed, count(), 77);
}

/// Optional: `MXF_FUZZ_FILE=<Datei>` fuzzt eine größere echte Datei (Kopien im Speicher).
#[test]
fn fuzz_file_from_env() {
    let Some(p) = std::env::var_os("MXF_FUZZ_FILE") else {
        return;
    };
    let seed = std::fs::read(p).unwrap();
    fuzz("env-file", &seed, count(), 4242);
}
