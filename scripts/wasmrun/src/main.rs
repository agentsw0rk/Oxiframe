//! Prüfprogramm: lädt oxiframe_wasm.wasm in wasmtime wie ahornblatt-sandbox (Fuel, Epoch,
//! Speicherlimit) und misst Fuel, Zeit und Speicher für realistische Anfragen.
//!
//! Aufruf: wasmrun <oxiframe_wasm.wasm> <testdata/corpus>

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use oxiframe_core::base64;
use oxiframe_core::hash::FrameHash;
use oxiframe_core::index::Index;
use serde_json::{Value, json};
use wasmtime::{Config, Engine, Instance, Module, Store, StoreLimits, StoreLimitsBuilder};

mod video;

const DEFAULT_FUEL: u64 = 100_000_000;
const DEFAULT_MEMORY: usize = 64 * 1024 * 1024;

struct Outcome {
    ok: bool,
    message: String,
    fuel: u64,
    millis: f64,
    memory: usize,
    output: String,
}

/// Ein Aufruf wie `SandboxTool::run`: frische Instanz, gw_alloc, schreiben, gw_call, lesen.
fn call(engine: &Engine, module: &Module, input: &[u8], fuel: u64, memory: usize) -> Outcome {
    let limits = StoreLimitsBuilder::new().memory_size(memory).build();
    let mut store: Store<StoreLimits> = Store::new(engine, limits);
    store.limiter(|l| l);
    store.set_fuel(fuel).unwrap();
    store.set_epoch_deadline(u64::MAX / 2);
    let started = Instant::now();
    let fail = |store: &Store<StoreLimits>, msg: String, started: Instant| Outcome {
        ok: false,
        fuel: fuel - store.get_fuel().unwrap_or(0),
        millis: started.elapsed().as_secs_f64() * 1e3,
        memory: 0,
        message: msg,
        output: String::new(),
    };
    let instance = match Instance::new(&mut store, module, &[]) {
        Ok(i) => i,
        Err(e) => return fail(&store, format!("Instanz: {e}"), started),
    };
    let mem = instance.get_memory(&mut store, "memory").unwrap();
    let alloc = instance
        .get_typed_func::<i32, i32>(&mut store, "gw_alloc")
        .unwrap();
    let gw_call = instance
        .get_typed_func::<(i32, i32), i64>(&mut store, "gw_call")
        .unwrap();
    let ptr = match alloc.call(&mut store, input.len() as i32) {
        Ok(p) => p,
        Err(e) => {
            return fail(
                &store,
                format!(
                    "gw_alloc: {}",
                    e.downcast_ref::<wasmtime::Trap>()
                        .map_or("?".to_owned(), |t| t.to_string())
                ),
                started,
            );
        }
    };
    if let Err(e) = mem.write(&mut store, ptr as usize, input) {
        return fail(&store, format!("Schreiben: {e}"), started);
    }
    let packed = match gw_call.call(&mut store, (ptr, input.len() as i32)) {
        Ok(p) => p as u64,
        Err(e) => {
            let reason = match e.downcast_ref::<wasmtime::Trap>() {
                Some(wasmtime::Trap::OutOfFuel) => "Fuel aufgebraucht".to_owned(),
                Some(t) => format!("Trap {t}"),
                None => short(&format!("{e}")),
            };
            let mut o = fail(&store, format!("gw_call: {reason}"), started);
            o.memory = mem.data_size(&store);
            return o;
        }
    };
    let millis = started.elapsed().as_secs_f64() * 1e3;
    let (p, l) = ((packed >> 32) as usize, (packed & 0xffff_ffff) as usize);
    let mut out = vec![0; l];
    mem.read(&store, p, &mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    let (ok, message) = match (v.get("ok"), v.get("err")) {
        (Some(Value::String(t)), _) => (true, t.clone()),
        (_, Some(Value::String(e))) => (false, format!("err: {e}")),
        _ => (false, "ungültige Antwort".into()),
    };
    Outcome {
        ok,
        fuel: fuel - store.get_fuel().unwrap(),
        millis,
        memory: mem.data_size(&store),
        message: short(&message),
        output: out,
    }
}

fn short(s: &str) -> String {
    let s = s.replace('\n', " ");
    if s.len() > 160 {
        format!(
            "{}…",
            &s[..s.char_indices().nth(160).map_or(s.len(), |c| c.0)]
        )
    } else {
        s
    }
}

/// Frames je Video eines Index, in Indexreihenfolge.
fn videos(index: &Index) -> BTreeMap<String, Vec<FrameHash>> {
    let mut out: BTreeMap<String, Vec<FrameHash>> = BTreeMap::new();
    for id in 0..index.len() as u32 {
        let name = index.video_of(id).unwrap().to_owned();
        out.entry(name).or_default().push(index.frame(id));
    }
    for frames in out.values_mut() {
        frames.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
    }
    out
}

fn film<'a>(videos: &'a BTreeMap<String, Vec<FrameHash>>, stem: &str) -> &'a [FrameHash] {
    videos
        .iter()
        .find(|(k, _)| k.contains(stem))
        .map(|(_, v)| &v[..])
        .unwrap()
}

/// Abtastung eines dichten Films: je `step` Sekunden der Frame, der `start + k*step` am nächsten
/// liegt (ab dem Zeitpunkt), Zeiten ab 0 neu gezählt plus `shift`.
fn sample(dense: &[FrameHash], start: f64, step: f64, shift: f64) -> Vec<FrameHash> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut k = 0;
    loop {
        let t = start + k as f64 * step;
        while i < dense.len() && dense[i].seconds < t {
            i += 1;
        }
        if i >= dense.len() {
            break;
        }
        let mut f = dense[i].clone();
        f.seconds += shift;
        f.frame = out.len() as u64;
        out.push(f);
        k += 1;
    }
    out
}

/// Deterministische Zufallszahlen (SplitMix64).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
    }
}

fn normalized(rng: &mut Rng, dim: usize) -> Vec<f32> {
    let v: Vec<f32> = (0..dim).map(|_| rng.unit()).collect();
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter().map(|x| x / n).collect()
}

fn quantize(v: &[f32]) -> (Vec<u8>, f32) {
    let (q, s) = oxiframe_core::embed::quantize(v);
    (q.iter().map(|&x| x as u8).collect(), s)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let wasm = std::fs::read(&args[1]).unwrap();
    if args[2] == "video" {
        video::run(&wasm, &args[3..]);
        return;
    }
    if args[2] == "-" {
        // Eine Anfrage von stdin ausführen (Standardgrenzen wie ahornblatt) und die Antwort ausgeben.
        let mut config = Config::new();
        config.consume_fuel(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config).unwrap();
        let module = Module::new(&engine, &wasm).unwrap();
        let input = std::io::read_to_string(std::io::stdin()).unwrap();
        let o = call(
            &engine,
            &module,
            input.as_bytes(),
            DEFAULT_FUEL,
            DEFAULT_MEMORY,
        );
        eprintln!(
            "Fuel {} , {:.1} ms, Speicher {:.1} MiB",
            o.fuel,
            o.millis,
            o.memory as f64 / (1 << 20) as f64
        );
        if o.output.is_empty() {
            println!("{}", o.message);
        } else {
            println!("{}", o.output);
        }
        return;
    }
    if args[2] == "hash" {
        hash_matrix(&engine_for_hash(), &wasm, &args[3..]);
        return;
    }
    let corpus = Path::new(&args[2]);
    let filter = args.get(3).cloned().unwrap_or_default();

    let mut config = Config::new();
    config.consume_fuel(true);
    config.epoch_interruption(true);
    let engine = Engine::new(&config).unwrap();
    let t = Instant::now();
    let module = Module::new(&engine, &wasm).unwrap();
    println!(
        "Modul: {} Byte, Importe: {}, Kompilieren {:.0} ms",
        wasm.len(),
        module.imports().len(),
        t.elapsed().as_secs_f64() * 1e3
    );
    for e in module.exports() {
        println!("  Export {}", e.name());
    }

    let sparse = videos(&Index::load(&corpus.join("films-1s-aus.idx")).unwrap());
    let dense = videos(&Index::load(&corpus.join("films-all-aus.idx")).unwrap());
    let dense_total: usize = dense.values().map(Vec::len).sum();
    println!(
        "1-s-Index: {:?}",
        sparse
            .iter()
            .map(|(k, v)| (k.rsplit('/').next().unwrap().to_owned(), v.len()))
            .collect::<Vec<_>>()
    );
    println!("dichter Index: {dense_total} Frames");

    let mut cases: Vec<(String, Value)> = Vec::new();

    // Kleinstfälle: leerer Aufruf, nur Einlesen, nur Indexaufbau.
    cases.push(("0 info".into(), json!({"op": "info"})));
    // Kleinstfälle mit (i)-Daten folgen unten.

    // (i) Tears of Steel, 1 Hash/s gegen 1 Hash/s, Anfrage um 0,5 s versetzt abgetastet.
    let tos_target = film(&sparse, "tears_of_steel").to_vec();
    let tos_query = sample(film(&dense, "tears_of_steel"), 0.5, 1.0, 0.0);
    println!(
        "(i) Anfrage {} Hashes, Ziel {} Hashes",
        tos_query.len(),
        tos_target.len()
    );
    for method in ["auto", "brute", "index"] {
        cases.push((
            format!("i align 735x735 ({method})"),
            json!({"op": "align", "query": tos_query, "target": tos_target, "method": method}),
        ));
    }
    cases.push((
        "0 merge_similar 735 (nur Einlesen+Ausgabe)".into(),
        json!({"op": "merge_similar", "query": null, "frames": tos_target, "merge_distance": 0}),
    ));
    cases.push((
        "0 index_query 1x735, leere Anfrage (Indexaufbau)".into(),
        json!({"op": "index_query", "videos": [{"name": "t", "frames": tos_target}], "query": []}),
    ));
    cases.push((
        "i compare+align 735x735".into(),
        json!({"op": "compare", "query": tos_query, "target": tos_target, "align": true}),
    ));

    // (ii) 7 200 gegen 7 200: alle vier Filme hintereinander, 0,4-s-Raster (Ziel) und um 0,2 s
    // versetzt (Anfrage); ergibt je etwa 7 290 Hashes, gekürzt auf 7 200.
    let mut long = Vec::new();
    let mut offset = 0.0;
    for frames in dense.values() {
        for f in frames {
            let mut f = f.clone();
            f.seconds += offset;
            long.push(f);
        }
        offset += frames.last().unwrap().seconds + 1.0;
    }
    let mut t2 = sample(&long, 0.0, 0.4, 0.0);
    let mut q2 = sample(&long, 0.2, 0.4, 0.0);
    t2.truncate(7200);
    q2.truncate(7200);
    println!("(ii) Anfrage {} Hashes, Ziel {} Hashes", q2.len(), t2.len());
    for method in ["auto", "brute"] {
        cases.push((
            format!("ii align 7200x7200 ({method})"),
            json!({"op": "align", "query": q2, "target": t2, "method": method}),
        ));
    }
    let hex =
        |frames: &[FrameHash]| -> Vec<String> { frames.iter().map(|f| f.hash.to_hex()).collect() };
    for method in ["brute", "index"] {
        cases.push((
            format!("ii compare ohne align 7200x7200 ({method})"),
            json!({"op": "compare", "query": q2, "target": t2, "method": method}),
        ));
    }
    cases.push((
        "ii align 7200x7200 hex 0.4s".into(),
        json!({"op": "align", "query": hex(&q2), "target": hex(&t2), "seconds_per_hash": 0.4}),
    ));

    // (iii) 10 "Filme" zu 7 200 Hashes aus dem dichten Index (jeder Frame, viele ähnliche
    // Nachbarn: ungünstig), Anfrage 100 Hashes im 1-s-Raster aus Film 4.
    let all: Vec<FrameHash> = dense.values().flatten().cloned().collect();
    let chunks: Vec<Vec<FrameHash>> = all.chunks(7200).take(10).map(|c| c.to_vec()).collect();
    assert_eq!(chunks.iter().map(Vec::len).sum::<usize>(), 72_000);
    let q3 = sample(&chunks[4], chunks[4][0].seconds + 30.0, 1.0, 0.0);
    let q3: Vec<FrameHash> = q3.into_iter().take(100).collect();
    println!("(iii) Anfrage {} Hashes", q3.len());
    let vids = |hexonly: bool| -> Vec<Value> {
        chunks
            .iter()
            .enumerate()
            .map(|(i, c)| {
                if hexonly {
                    json!({"name": format!("film{i}"), "frames": hex(c), "seconds_per_hash": 0.04})
                } else {
                    json!({"name": format!("film{i}"), "frames": c})
                }
            })
            .collect()
    };
    cases.push((
        "0 merge_similar 72000 Hex (nur Einlesen+Ausgabe)".into(),
        json!({"op": "merge_similar", "frames": all.iter().take(72000).map(|f| f.hash.to_hex()).collect::<Vec<_>>(), "merge_distance": 256}),
    ));
    cases.push((
        "iii index_query 100 vs 10x7200 (Objekte, dicht)".into(),
        json!({"op": "index_query", "videos": vids(false), "query": q3, "align": true}),
    ));
    cases.push((
        "iii index_query 100 vs 10x7200 (Hex, dicht)".into(),
        json!({"op": "index_query", "videos": vids(true), "query": q3, "align": true}),
    ));
    // Dasselbe mit Zufalls-Hashes (fester Seed), wie bei 1 Hash/s ohne ähnliche Nachbarn.
    let mut rng = Rng(42);
    let rand_videos: Vec<Vec<String>> = (0..10)
        .map(|_| {
            (0..7200)
                .map(|_| {
                    let mut h = [0u8; 32];
                    for c in h.chunks_mut(8) {
                        c.copy_from_slice(&rng.next().to_le_bytes());
                    }
                    oxiframe_core::hash::PdqHash(h).to_hex()
                })
                .collect()
        })
        .collect();
    let rand_query: Vec<String> = rand_videos[4][1000..1100].to_vec();
    cases.push((
        "iii index_query 100 vs 10x7200 (Hex, zufällig)".into(),
        json!({
            "op": "index_query",
            "videos": rand_videos.iter().enumerate().map(|(i, v)| json!({"name": format!("film{i}"), "frames": v})).collect::<Vec<_>>(),
            "query": rand_query, "align": true,
        }),
    ));

    // (iv) Embeddings: 100 gegen 7 200, dim 768, synthetisch (fester Seed), Anfrage = Ziel
    // 1000..1100 leicht verrauscht.
    let dim = 768;
    let mut rng = Rng(7);
    let target: Vec<Vec<f32>> = (0..7200).map(|_| normalized(&mut rng, dim)).collect();
    let query: Vec<Vec<f32>> = target[1000..1100]
        .iter()
        .map(|v| {
            let w: Vec<f32> = v.iter().map(|x| x + 0.01 * rng.unit()).collect();
            let n = w.iter().map(|x| x * x).sum::<f32>().sqrt();
            w.iter().map(|x| x / n).collect()
        })
        .collect();
    let i8_json = |vs: &[Vec<f32>]| -> Value {
        let (mut bytes, mut scales) = (Vec::new(), Vec::new());
        for v in vs {
            let (q, s) = quantize(v);
            bytes.extend(q);
            scales.push(s);
        }
        json!({"dtype": "i8", "dim": dim, "data": base64::encode(&bytes), "scales": scales})
    };
    let f32_json = |vs: &[Vec<f32>]| -> Value {
        let bytes: Vec<u8> = vs.iter().flatten().flat_map(|x| x.to_le_bytes()).collect();
        json!({"dtype": "f32", "dim": dim, "data": base64::encode(&bytes)})
    };
    cases.push((
        "iv compare_embeddings 100x7200 i8 b64".into(),
        json!({"op": "compare_embeddings", "query": i8_json(&query), "target": i8_json(&target), "align": true}),
    ));
    cases.push((
        "iv compare_embeddings 1x7200 i8 b64 (Einlesen)".into(),
        json!({"op": "compare_embeddings", "query": i8_json(&query[..1]), "target": i8_json(&target)}),
    ));
    cases.push((
        "iv compare_embeddings 100x7200 f32 b64".into(),
        json!({"op": "compare_embeddings", "query": f32_json(&query), "target": f32_json(&target), "align": true}),
    ));
    cases.push((
        "iv compare_embeddings 100x7200 f32 Zahlen".into(),
        json!({"op": "compare_embeddings", "query": {"vectors": query}, "target": {"vectors": target}, "align": true}),
    ));

    println!();
    println!(
        "| Fall | Eingabe MB | Standard (100M Fuel, 64 MiB) | Fuel | Zeit ms | Speicher MiB | nativ gleich | Ergebnis |"
    );
    println!("|---|---|---|---|---|---|---|---|");
    for (name, request) in cases {
        if !name.contains(&filter) {
            continue;
        }
        let input = request.to_string().into_bytes();
        drop(request);
        let default = call(&engine, &module, &input, DEFAULT_FUEL, DEFAULT_MEMORY);
        let big = call(&engine, &module, &input, u64::MAX / 4, 4 << 30);
        let native = oxiframe_core::api::run(&input);
        let same = match (&native, big.ok) {
            (Ok(text), true) => {
                let v: Value = serde_json::from_str(&big.output).unwrap();
                v["ok"].as_str() == Some(text.as_str())
            }
            _ => false,
        };
        let status = if default.ok {
            "ok".to_owned()
        } else {
            format!("FEHLER ({})", default.message)
        };
        println!(
            "| {name} | {:.1} | {status} | {:.0} M | {:.0} | {:.1} | {} | {} |",
            input.len() as f64 / 1e6,
            big.fuel as f64 / 1e6,
            big.millis,
            big.memory as f64 / (1 << 20) as f64,
            if same { "ja" } else { "NEIN" },
            if big.ok {
                short(&big.message[..big.message.len().min(140)])
            } else {
                big.message.clone()
            },
        );
    }
}

fn engine_for_hash() -> Engine {
    let mut config = Config::new();
    config.consume_fuel(true);
    config.epoch_interruption(true);
    Engine::new(&config).unwrap()
}

/// Messung von `hash_frames`: Größen 640x360, 1280x720, 1920x1080 mit 1/10/50 Frames.
///
/// Aufruf: `wasmrun <wasm> hash [<w>x<h>=<rohe RGB24-Datei> …]`. Ohne Dateien synthetische Frames
/// (SplitMix64-Rauschen über einem Verlauf); mit `WxH=datei` (z. B. aus `ffmpeg -f rawvideo -pix_fmt
/// rgb24`) echte Frames dieser Größe (reihum wiederholt, wenn weniger als verlangt).
fn hash_matrix(engine: &Engine, wasm: &[u8], files: &[String]) {
    let module = Module::new(engine, wasm).unwrap();
    println!("Importe: {}", module.imports().len());
    if let Some(n) = files.iter().find_map(|f| f.strip_prefix("random=")) {
        random_check(engine, &module, n.parse().unwrap());
        return;
    }
    if files.first().is_some_and(|f| f == "bytes") {
        byte_check(engine, &module);
        return;
    }
    if files.first().is_some_and(|f| f == "real") {
        real_check(engine, &module, &files[1..]);
        return;
    }
    let sizes = [(512u32, 512u32), (640, 360), (1280, 720), (1920, 1080)];
    println!(
        "| Größe | Frames | Eingabe MB | Standard (100M/64 MiB) | Fuel | Fuel/Frame | Zeit ms | Speicher MiB | nativ byte-gleich | pdqhash-Abweichungen |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|");
    for (w, h) in sizes {
        let len = (w * h * 3) as usize;
        let real: Option<Vec<u8>> = files.iter().find_map(|f| {
            let (size, path) = f.split_once('=')?;
            (size == format!("{w}x{h}")).then(|| std::fs::read(path).unwrap())
        });
        let frames: Vec<Vec<u8>> = match &real {
            Some(raw) => raw.chunks_exact(len).map(<[u8]>::to_vec).collect(),
            None => (0..50u64)
                .map(|n| {
                    let mut rng = Rng(n + 1);
                    (0..len)
                        .map(|i| {
                            let x = (i / 3) as u32 % w;
                            ((x * 255 / w) as u64 + rng.next() % 40) as u8
                        })
                        .collect()
                })
                .collect(),
        };
        assert!(!frames.is_empty());
        let mut cache: Vec<Option<(String, u8)>> = vec![None; frames.len()];
        let fit = (oxiframe_core::api::MAX_HASH_BYTES as usize / len).min(50);
        let mut counts = vec![1usize, 10, 50, fit];
        counts.sort_unstable();
        counts.dedup();
        for count in counts {
            let images: Vec<Value> = (0..count)
                .map(|i| {
                    json!({"width": w, "height": h, "pixels": base64::encode(&frames[i % frames.len()]),
                           "seconds": i as f64})
                })
                .collect();
            let input = json!({"op": "hash_frames", "images": images})
                .to_string()
                .into_bytes();
            drop(images);
            let default = call(engine, &module, &input, DEFAULT_FUEL, DEFAULT_MEMORY);
            let big = call(engine, &module, &input, u64::MAX / 4, 4 << 30);
            let native = oxiframe_core::api::run(&input);
            // Antwort des Moduls (ok oder err) byte-gleich zur nativen Antwort?
            let v: Value = serde_json::from_str(&big.output).unwrap();
            let same = match &native {
                Ok(text) => v["ok"].as_str() == Some(text.as_str()),
                Err(e) => v["err"].as_str() == Some(e.as_str()),
            };
            // Dazu jeder Hash und jede Qualität gegen `pdqhash` direkt (nur wenn die Anfrage gelingt).
            let ref_bad = if native.is_ok() {
                let answer: Value = serde_json::from_str(v["ok"].as_str().unwrap()).unwrap();
                answer["frames"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .filter(|(i, g)| {
                        let k = i % frames.len();
                        let (hash, quality) =
                            cache[k].get_or_insert_with(|| reference(w, h, &frames[k]));
                        g["hash"].as_str() != Some(hash.as_str())
                            || g["quality"].as_u64() != Some((*quality).into())
                    })
                    .count()
            } else {
                0
            };
            println!(
                "| {w}x{h}{} | {count} | {:.1} | {} | {:.0} M | {:.0} M | {:.0} | {:.1} | {} | {} |",
                if real.is_some() { " (echt)" } else { "" },
                input.len() as f64 / 1e6,
                if default.ok {
                    "ok".to_owned()
                } else {
                    format!("FEHLER ({})", default.message)
                },
                big.fuel as f64 / 1e6,
                big.fuel as f64 / 1e6 / count as f64,
                big.millis,
                big.memory as f64 / (1 << 20) as f64,
                if same { "ja" } else { "NEIN" },
                ref_bad,
            );
        }
    }
}

/// Referenz: `pdqhash` direkt (wie die CLI): Hash als Hex und Qualität `(q * 100) as u8`.
fn reference(w: u32, h: u32, raw: &[u8]) -> (String, u8) {
    use pdqhash::image::{DynamicImage, RgbImage};
    let image = RgbImage::from_raw(w, h, raw.to_vec()).unwrap();
    let (hash, quality) = pdqhash::generate_pdq_full_size(&DynamicImage::ImageRgb8(image));
    (
        oxiframe_core::hash::PdqHash(hash).to_hex(),
        (quality * 100.0) as u8,
    )
}

/// Vergleicht die Frames einer Modulantwort mit `pdqhash` (Hash und Qualität); Zahl der Abweichungen.
fn count_reference_mismatches(output: &str, frames: &[(u32, u32, &[u8])]) -> usize {
    let v: Value = serde_json::from_str(output).unwrap();
    let Some(text) = v["ok"].as_str() else {
        return frames.len();
    };
    let answer: Value = serde_json::from_str(text).unwrap();
    let got = answer["frames"].as_array().unwrap();
    if got.len() != frames.len() {
        return frames.len();
    }
    got.iter()
        .zip(frames)
        .filter(|(g, (w, h, raw))| {
            let (hash, quality) = reference(*w, *h, raw);
            g["hash"].as_str() != Some(hash.as_str())
                || g["quality"].as_u64() != Some(quality.into())
        })
        .count()
}

/// `n` Zufallsbilder (Größen 5..=700 x 5..=400, neun Bildarten: Rauschen, Verläufe, Blöcke, Kanten,
/// einfarbig, sehr dunkel/hell, Rampe, drei Stufen) in Päckchen zu 20 durch das Modul, nativ und
/// gegen `pdqhash`; jede Antwort muss byte-gleich zur nativen sein und jeder Hash samt Qualität
/// gleich dem von `pdqhash`.
fn random_check(engine: &Engine, module: &Module, n: u64) {
    let (mut bad, mut bad_reference, mut done) = (0, 0, 0u64);
    let mut rng = Rng(12345);
    while done < n {
        let count = 20.min(n - done);
        let frames: Vec<(u32, u32, Vec<u8>)> = (0..count)
            .map(|_| {
                let (w, h) = (5 + (rng.next() % 696) as u32, 5 + (rng.next() % 396) as u32);
                let kind = rng.next() % 9;
                let (fx, fy) = (1 + rng.next() % 9, 1 + rng.next() % 9);
                let mut raw = Vec::with_capacity((w * h * 3) as usize);
                for y in 0..h {
                    for x in 0..w {
                        for c in 0..3u64 {
                            let (x, y) = (x as u64, y as u64);
                            raw.push(match kind {
                                0 => rng.next() as u8,
                                1 => ((x * fx + y * fy * (c + 1)) % 256) as u8,
                                2 => ((((x / 16) * fx) ^ ((y / 16) * fy)) * 29 + c * 70) as u8,
                                3 => {
                                    if (x / 7 + y / 5) % 2 == 0 {
                                        255
                                    } else {
                                        0
                                    }
                                }
                                4 => 77,
                                5 => (rng.next() % 6) as u8,
                                6 => 250 + (rng.next() % 6) as u8,
                                7 => (x * 255 / w as u64) as u8,
                                _ => ((rng.next() % 3) * 127) as u8,
                            });
                        }
                    }
                }
                (w, h, raw)
            })
            .collect();
        let images: Vec<Value> = frames
            .iter()
            .map(|(w, h, raw)| json!({"width": w, "height": h, "pixels": base64::encode(raw)}))
            .collect();
        let input = json!({"op": "hash_frames", "images": images})
            .to_string()
            .into_bytes();
        let o = call(engine, module, &input, u64::MAX / 4, 4 << 30);
        let native = oxiframe_core::api::run(&input).unwrap();
        let v: Value = serde_json::from_str(&o.output).unwrap();
        if v["ok"].as_str() != Some(native.as_str()) {
            bad += 1;
        }
        let refs: Vec<(u32, u32, &[u8])> = frames
            .iter()
            .map(|(w, h, r)| (*w, *h, r.as_slice()))
            .collect();
        bad_reference += count_reference_mismatches(&o.output, &refs);
        done += count;
    }
    println!(
        "Zufallsbilder im Modul: {done} geprüft, {bad} Päckchen weichen von nativ ab, {bad_reference} Frames von pdqhash"
    );
}

/// Alle Frames aus `<B>x<H>=<Datei>` (rohe RGB24-Frames) in Päckchen durch das Modul: Antwort
/// byte-gleich zur nativen und jeder Hash samt Qualität gleich `pdqhash`.
fn real_check(engine: &Engine, module: &Module, files: &[String]) {
    for f in files {
        let (size, path) = f.split_once('=').unwrap();
        let (w, h) = size.split_once('x').unwrap();
        let (w, h): (u32, u32) = (w.parse().unwrap(), h.parse().unwrap());
        let len = (w * h * 3) as usize;
        let data = std::fs::read(path).unwrap();
        let frames: Vec<&[u8]> = data.chunks_exact(len).collect();
        let per = (oxiframe_core::api::MAX_HASH_BYTES as usize / len).clamp(1, 20);
        let (mut bad, mut bad_reference) = (0, 0);
        for packet in frames.chunks(per) {
            let images: Vec<Value> = packet
                .iter()
                .map(|raw| json!({"width": w, "height": h, "pixels": base64::encode(raw)}))
                .collect();
            let input = json!({"op": "hash_frames", "images": images})
                .to_string()
                .into_bytes();
            let o = call(engine, module, &input, u64::MAX / 4, 4 << 30);
            let native = oxiframe_core::api::run(&input).unwrap();
            let v: Value = serde_json::from_str(&o.output).unwrap();
            if v["ok"].as_str() != Some(native.as_str()) {
                bad += 1;
            }
            let refs: Vec<(u32, u32, &[u8])> = packet.iter().map(|r| (w, h, *r)).collect();
            bad_reference += count_reference_mismatches(&o.output, &refs);
        }
        println!(
            "echte Frames {size}: {} im Modul geprüft, {bad} Päckchen weichen von nativ ab, {bad_reference} Frames von pdqhash",
            frames.len()
        );
    }
}

/// Jedes Bytewert an ausgewählten Stellen eines gültigen Base64-Textes (SIMD-Gruppen und Reste):
/// Antwort des Moduls byte-gleich zur nativen (die für `decode_exact` ungültige Zeichen ablehnt).
fn byte_check(engine: &Engine, module: &Module) {
    let mut rng = Rng(99);
    let mut checked = 0u64;
    let mut bad = 0u64;
    for (w, h, positions) in [
        (8u32, 8u32, vec![0usize, 1, 2, 3, 15, 16, 17, 100, 255]),
        (20, 20, vec![0, 5, 63, 64, 1590, 1595, 1599]),
        (6, 11, vec![0, 8, 23, 24, 263]),
    ] {
        let raw: Vec<u8> = (0..w * h * 3).map(|_| rng.next() as u8).collect();
        let text = base64::encode(&raw).into_bytes();
        for &pos in &positions {
            for byte in 0..=255u8 {
                let mut t = text.clone();
                t[pos] = byte;
                let mut input =
                    format!(r#"{{"op":"hash_frames","width":{w},"height":{h},"pixels":""#)
                        .into_bytes();
                input.extend_from_slice(&t);
                input.extend_from_slice(br#""}"#);
                let o = call(engine, module, &input, u64::MAX / 4, 4 << 30);
                let native = oxiframe_core::api::run(&input);
                let v: Value = serde_json::from_str(&o.output).unwrap();
                let same = match &native {
                    Ok(text) => v["ok"].as_str() == Some(text.as_str()),
                    Err(e) => v["err"].as_str() == Some(e.as_str()),
                };
                if !same {
                    bad += 1;
                }
                checked += 1;
            }
        }
    }
    println!("Bytewerte an Stellen des Base64-Textes: {checked} geprüft, {bad} Abweichungen");
}
