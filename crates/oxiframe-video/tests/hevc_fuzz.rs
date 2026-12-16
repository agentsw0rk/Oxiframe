//! Fuzz-Test der HEVC-Parser (`hvcC`, SPS/PPS-Leser, NAL-Scan über die Pakete) und der ganzen Kette: verstümmelte
//! Kopien (Bitflips, Abschneiden, Längenfelder, Blöcke vertauschen) dürfen nie Panik, Hänger oder riesige Lesepuffer
//! auslösen; erwartet wird `Ok` oder ein Fehlerwert. `HEVC_FUZZ=<n>` ändert die Zahl der Kopien je Vorlage
//! (Standard 300). Vorlagen: zwei kleine `libx265`-Clips (Main und Main 10, MP4 und Matroska); ohne `ffmpeg`/`libx265`
//! bleiben nur die reinen Parser-Läufe auf Zufallsdaten.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::Command;
use std::time::{Duration, Instant};

use oxiframe_video::demux::{self, Track};
use oxiframe_video::hevc;
use oxiframe_video::{ByteSource, Mode, Options, SliceSource};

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
}

impl ByteSource for Probe<'_> {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, String> {
        self.max_buf.set(self.max_buf.get().max(buf.len()));
        let r = SliceSource(self.data).read_at(offset, buf)?;
        self.total.set(self.total.get() + r as u64);
        Ok(r)
    }
}

fn mutate(seed: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut d = seed.to_vec();
    match rng.below(5) {
        0 => {
            for _ in 0..1 + rng.below(8) {
                let p = match rng.below(3) {
                    0 => rng.below(d.len().min(4000)),
                    1 => d.len().saturating_sub(1 + rng.below(d.len().min(4000))),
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
        2 => {
            // Zufallsbytes in einem kurzen Bereich.
            let at = rng.below(d.len());
            for i in 0..1 + rng.below(8) {
                if let Some(b) = d.get_mut(at + i) {
                    *b = rng.next() as u8;
                }
            }
        }
        3 => {
            // Vier Bytes auf typische Längenwerte setzen (NAL-Längen, Größen).
            let vals: [[u8; 4]; 5] = [
                [0xff, 0xff, 0xff, 0xff],
                [0, 0, 0, 0],
                [0, 0, 0, 1],
                [0x7f, 0xff, 0xff, 0xff],
                [0, 0xff, 0xff, 0xff],
            ];
            let at = rng.below(d.len());
            let v = vals[rng.below(vals.len())];
            for (i, b) in v.iter().enumerate() {
                if let Some(x) = d.get_mut(at + i) {
                    *x = *b;
                }
            }
        }
        _ => {
            let n = d.len();
            if n > 200 {
                let a = rng.below(n - 100);
                let b = rng.below(n - 100);
                for i in 0..1 + rng.below(100) {
                    d.swap(a + i, b + i);
                }
            }
        }
    }
    d
}

fn count() -> usize {
    std::env::var("HEVC_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300)
}

fn have_x265() -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libx265"))
}

fn clip(name: &str, pix: &str, ext: &str) -> Option<Vec<u8>> {
    if !have_x265() {
        eprintln!("ffmpeg oder libx265 fehlt: Datei-Läufe übersprungen");
        return None;
    }
    let dir = std::env::temp_dir().join(format!(
        "oxiframe-hevc-fuzz-{}-{name}-{ext}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.{ext}"));
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x96:rate=25",
            "-vf",
            "noise=alls=6:allf=t",
            "-frames:v",
            "20",
            "-pix_fmt",
            pix,
            "-c:v",
            "libx265",
            "-preset",
            "fast",
            "-crf",
            "28",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "log-level=error:keyint=10:min-keyint=10:open-gop=1:bframes=3:slices=2",
        ])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    let data = ok.then(|| std::fs::read(&path).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
    data
}

/// Reine Parser auf Zufallsdaten und auf verstümmelten echten Parametersätzen.
#[test]
fn parsers_survive_garbage() {
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    if let Some(data) = clip("seed", "yuv420p", "mp4") {
        let src = SliceSource(&data);
        let track = demux::open(&src).unwrap();
        seeds.push(track.avcc.clone());
        for nal in hevc::parse_hvcc(&track.avcc).unwrap().nals {
            seeds.push(nal);
        }
    }
    // Handgeschriebene Köpfe, falls kein ffmpeg da ist.
    seeds.push(vec![1; 40]);
    seeds.push(vec![
        0x42, 0x01, 0x01, 0x01, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 93, 0xa0, 0x03,
    ]);
    let n = count() * 100;
    let t0 = Instant::now();
    let mut counts = [0usize; 3];
    for i in 0..n {
        let seed = &seeds[i % seeds.len()];
        let mut d = mutate(seed, &mut rng);
        if i % 7 == 0 {
            d = (0..rng.below(300)).map(|_| rng.next() as u8).collect();
        }
        let r = catch_unwind(AssertUnwindSafe(|| {
            let a = hevc::parse_hvcc(&d).is_ok();
            let b = hevc::parse_sps(&d).is_ok();
            let c = hevc::parse_pps(&d).is_ok();
            (a, b, c)
        }));
        let (a, b, c) = r.unwrap_or_else(|_| panic!("Panik bei Kopie {i}"));
        counts[0] += usize::from(a);
        counts[1] += usize::from(b);
        counts[2] += usize::from(c);
    }
    assert!(t0.elapsed() < Duration::from_secs(60));
    eprintln!(
        "{n} Läufe: hvcC ok {}, SPS ok {}, PPS ok {}",
        counts[0], counts[1], counts[2]
    );
}

/// Scan und ganze Kette auf verstümmelten Dateien.
fn fuzz_file(name: &str, seed: &[u8], salt: u64) {
    let count = count();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ salt);
    let (mut ok, mut err, mut scan_ok, mut scan_err) = (0, 0, 0, 0);
    let mut worst = Duration::ZERO;
    for i in 0..count {
        let d = mutate(seed, &mut rng);
        let probe = Probe {
            data: &d,
            max_buf: Cell::new(0),
            total: Cell::new(0),
        };
        let t0 = Instant::now();
        let r = catch_unwind(AssertUnwindSafe(|| -> (bool, bool) {
            // 1. Demux und Scan allein
            let track: Option<Track> = demux::open(&probe).ok();
            let scanned = track
                .as_ref()
                .is_some_and(|t| t.codec == demux::Codec::Hevc && hevc::scan(&probe, t).is_ok());
            // 2. ganze Kette, voll und im Überspring-Modus mit Teil
            let full = oxiframe_video::hash_video(
                &probe,
                &Options {
                    seconds_per_hash: 0.2,
                    mode: Mode::Full,
                    part: None,
                },
            )
            .is_ok();
            let _ = oxiframe_video::hash_video(
                &probe,
                &Options {
                    seconds_per_hash: 0.2,
                    mode: Mode::SkipNonRef,
                    part: Some((1, 3)),
                },
            );
            (scanned, full)
        }));
        let el = t0.elapsed();
        worst = worst.max(el);
        let (scanned, full) = r.unwrap_or_else(|_| panic!("{name}: Panik bei Kopie {i}"));
        assert!(
            el < Duration::from_secs(30),
            "{name}: Kopie {i} brauchte {el:?}"
        );
        assert!(
            probe.max_buf.get() <= 130 << 20,
            "{name}: Kopie {i} verlangte einen Puffer von {} Bytes",
            probe.max_buf.get()
        );
        assert!(
            probe.total.get() <= 64 * d.len() as u64 + (8 << 20),
            "{name}: Kopie {i} las {} Bytes aus {}",
            probe.total.get(),
            d.len()
        );
        if scanned {
            scan_ok += 1;
        } else {
            scan_err += 1;
        }
        if full {
            ok += 1;
        } else {
            err += 1;
        }
    }
    eprintln!(
        "{name}: {count} Kopien, Scan ok {scan_ok} / Fehler {scan_err}, Kette ok {ok} / Fehler {err}, langsamste {worst:?}"
    );
}

#[test]
fn files_survive_mutation() {
    let mut any = false;
    for (salt, (name, pix, ext)) in [
        ("main_mp4", "yuv420p", "mp4"),
        ("main10_mkv", "yuv420p10le", "mkv"),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(seed) = clip(name, pix, ext) {
            fuzz_file(name, &seed, salt as u64);
            any = true;
        }
    }
    if !any {
        eprintln!("keine Vorlagen (ffmpeg/libx265 fehlen)");
    }
}
