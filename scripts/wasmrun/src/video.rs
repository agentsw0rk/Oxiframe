//! Messung des Videomoduls (`oxiframe_video_wasm.wasm`) in wasmtime wie ahornblatt-sandbox (Fuel,
//! Epoch, Speicherlimit, frische Instanz), mit den Importen `host.read_at`/`host.len` über eine
//! Datei. Vergleicht die Antwort mit einer Referenz-Hashliste (`oxiframe hash`).
//!
//! Aufruf: `wasmrun <wasm> video <video> [--sph S] [--mode full|skip] [--fuel N|--nofuel]
//! [--mem MiB] [--ref ref.json] [--bytes] [--parts K] [--threads N] [--make-index out.idx] [--index in.idx]`
//! `--parts K`: K Aufrufe (Teil 0..K, je frische Instanz), Listen aneinandergehängt verglichen.
//! `--threads N`: die K Teile auf N Threads verteilen (je Teil eigene Store/Instanz, gemeinsame Datei).
//! `--bytes`: Datei als Base64 in der Anfrage (`hash_video_bytes`) statt über `read_at`.
//! `--make-index out.idx`: statt zu hashen einen Index erzeugen (`{"op":"index"}`, ein Aufruf) und nach `out.idx` schreiben.
//! `--index in.idx`: den Index (Text) in jede Anfrage geben (`"index"`), Durchlauf entfällt.
//! `--raw JSON`: statt der Hash-Anfrage genau diese Anfrage senden und die Antwort ausgeben (Messung anderer Module, z. B. `scripts/h265probe`).
//! `--es`: die Datei ist ein roher MPEG-2-Elementarstrom (`"format":"mpeg2es"`, Zeit = Anzeigeindex/Bildrate).

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::time::Instant;

use wasmtime::{Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

struct Host {
    limits: StoreLimits,
    file: std::sync::Arc<File>,
    len: u64,
    reads: u64,
    bytes: u64,
}

fn read_at(mut caller: Caller<'_, Host>, offset: i64, ptr: i32, len: i32) -> i32 {
    let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return -1;
    };
    let (data, host) = memory.data_and_store_mut(&mut caller);
    if offset < 0 || ptr < 0 || len < 0 {
        return -2;
    }
    let (ptr, len) = (ptr as usize, len as usize);
    let Some(end) = ptr.checked_add(len).filter(|&e| e <= data.len()) else {
        return -3;
    };
    let offset = offset as u64;
    if offset >= host.len {
        return 0;
    }
    let want = len.min((host.len - offset) as usize);
    let buf = &mut data[ptr..end][..want];
    let mut done = 0;
    while done < want {
        match host.file.read_at(&mut buf[done..], offset + done as u64) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(_) => return -4,
        }
    }
    host.reads += 1;
    host.bytes += done as u64;
    done as i32
}

pub fn run(wasm: &[u8], args: &[String]) {
    let path = &args[0];
    let (
        mut sph,
        mut mode,
        mut fuel,
        mut mem_mib,
        mut reference,
        mut bytes,
        mut parts,
        mut threads,
        mut es,
        mut make_index,
        mut index_text,
    ) = (
        1.0f64,
        "full".to_owned(),
        Some(1u64 << 62),
        4096usize,
        None,
        false,
        0u32,
        1usize,
        false,
        None::<String>,
        None::<String>,
    );
    let mut raw = None::<String>;
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--sph" => sph = it.next().unwrap().parse().unwrap(),
            "--mode" => mode = it.next().unwrap().clone(),
            "--fuel" => fuel = Some(it.next().unwrap().parse::<f64>().unwrap() as u64),
            "--nofuel" => fuel = None,
            "--mem" => mem_mib = it.next().unwrap().parse().unwrap(),
            "--ref" => reference = Some(std::fs::read_to_string(it.next().unwrap()).unwrap()),
            "--bytes" => bytes = true,
            "--parts" => parts = it.next().unwrap().parse().unwrap(),
            "--threads" => threads = it.next().unwrap().parse().unwrap(),
            "--es" => es = true,
            "--raw" => raw = Some(it.next().unwrap().clone()),
            "--make-index" => make_index = Some(it.next().unwrap().clone()),
            "--index" => {
                index_text = Some(
                    std::fs::read_to_string(it.next().unwrap())
                        .unwrap()
                        .trim()
                        .to_owned(),
                )
            }
            other => panic!("unbekannte Option {other}"),
        }
    }
    let mut config = Config::new();
    if fuel.is_some() {
        config.consume_fuel(true);
        config.epoch_interruption(true);
    }
    let engine = Engine::new(&config).unwrap();
    let compile = Instant::now();
    let module = Module::new(&engine, wasm).unwrap();
    let compile_s = compile.elapsed().as_secs_f64();
    let imports: Vec<String> = module
        .imports()
        .map(|i| format!("{}.{}", i.module(), i.name()))
        .collect();
    let mut linker = Linker::new(&engine);
    linker.func_wrap("host", "read_at", read_at).unwrap();
    linker
        .func_wrap("host", "len", |caller: Caller<'_, Host>| {
            caller.data().len as i64
        })
        .unwrap();

    let esf = if es { r#","format":"mpeg2es""# } else { "" };
    let idxf = index_text
        .as_ref()
        .map(|t| format!(r#","index":"{t}""#))
        .unwrap_or_default();
    // Ohne `--parts` ein Aufruf; sonst `parts` Aufrufe (je frische Instanz), Listen aneinander.
    let calls: Vec<String> = if let Some(r) = &raw {
        vec![r.clone()]
    } else {
        (0..if make_index.is_some() { 1 } else { parts.max(1) })
        .map(|k| {
            if make_index.is_some() {
                return r#"{"op":"index"}"#.to_owned();
            }
            let part = if parts > 0 {
                format!(r#","part":{k},"parts":{parts}"#)
            } else {
                String::new()
            };
            if bytes {
                let data = std::fs::read(path).unwrap();
                format!(
                    r#"{{"op":"hash_video_bytes","data":"{}","seconds_per_hash":{sph},"mode":"{mode}"{part}{esf}{idxf}}}"#,
                    oxiframe_core::base64::encode(&data)
                )
            } else {
                format!(r#"{{"op":"hash_video","seconds_per_hash":{sph},"mode":"{mode}"{part}{esf}{idxf}}}"#)
            }
        })
        .collect()
    };

    let shared = std::sync::Arc::new(File::open(path).unwrap());
    let file_len = shared.metadata().unwrap().len();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<PartResult>>> =
        calls.iter().map(|_| std::sync::Mutex::new(None)).collect();
    let started = Instant::now();
    let cpu0 = cpu_seconds();
    // `threads` Arbeiter ziehen die Teile der Reihe nach (Nummer aufsteigend) aus einer Warteschlange;
    // jeder Aufruf hat eigene Store und Instanz, die Datei ist gemeinsam und nur lesend (read_at).
    std::thread::scope(|s| {
        for _ in 0..threads.max(1) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if i >= calls.len() {
                        break;
                    }
                    let r = run_part(
                        &module, &linker, &shared, file_len, &calls[i], fuel, mem_mib,
                    );
                    *results[i].lock().unwrap() = Some(r);
                }
            });
        }
    });
    let (mut fuel_sum, mut fuel_max, mut peak, mut reads, mut read_bytes) = (0u64, 0u64, 0, 0, 0);
    let mut lists: Vec<String> = Vec::new();
    let mut error = None;
    let mut per_part = Vec::new();
    for (i, slot) in results.iter().enumerate() {
        let r = slot.lock().unwrap().take().unwrap();
        fuel_sum += r.fuel;
        fuel_max = fuel_max.max(r.fuel);
        peak = peak.max(r.memory);
        reads += r.reads;
        read_bytes += r.bytes;
        per_part.push(format!(
            "{i}:{:.3e}/{:.1}s/{:.1}MiB-gelesen",
            r.fuel as f64,
            r.secs,
            r.bytes as f64 / (1 << 20) as f64
        ));
        match r.outcome {
            Err(e) => {
                error.get_or_insert(e);
            }
            Ok(out) => {
                let v: serde_json::Value = serde_json::from_str(&out).unwrap();
                match v.get("ok").and_then(|t| t.as_str()) {
                    Some(text) => lists.push(text.to_owned()),
                    None => {
                        error.get_or_insert(format!("err {}", v["err"]));
                    }
                }
            }
        }
    }
    let wall = started.elapsed().as_secs_f64();
    let cpu = cpu_seconds() - cpu0;
    // Listen `[a,b]`, `[c]`, `[]` zu einer Liste zusammensetzen (Text, Feldreihenfolge bleibt).
    // Bei offenen GOPs (HEVC) liegen Bilder eines Teils zwischen denen des Nachbarteils: nach Bildnummer ordnen.
    let mut entries: Vec<&str> = lists
        .iter()
        .flat_map(|l| {
            l.trim_start_matches('[')
                .trim_end_matches(']')
                .split_inclusive("},")
        })
        .map(|e| e.trim_end_matches(','))
        .filter(|e| !e.is_empty())
        .collect();
    let number = |e: &&str| {
        e.split("\"frame\":")
            .nth(1)
            .and_then(|r| r.split(',').next())
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
    };
    entries.sort_by_key(number);
    let joined = format!("[{}]", entries.join(","));
    let frames = joined.matches("\"frame\"").count();
    let mut indexed = None;
    if let (Some(out), None) = (&make_index, &error) {
        std::fs::write(out, lists[0].as_bytes()).unwrap();
        indexed = Some(lists[0].len());
    }
    let verdict = match (&error, &reference) {
        (None, _) if indexed.is_some() => {
            format!("Index geschrieben ({} Zeichen)", indexed.unwrap_or(0))
        }
        (Some(e), _) => format!("FEHLER {e}"),
        (None, Some(r)) if joined == r.trim_end() => format!("BITGLEICH ({frames} Frames)"),
        (None, Some(_)) => format!("ABWEICHUNG {}", &joined[..joined.len().min(200)]),
        (None, None) => format!("ok ({frames} Frames)"),
    };
    let fmt = |f: u64| {
        if fuel.is_some() {
            format!("{:.4e}", f as f64)
        } else {
            "aus".to_owned()
        }
    };
    let (rss, pp) = (peak_rss_mib(), per_part.join(" "));
    println!(
        "{} mode={mode} sph={sph} parts={} threads={threads} rss_peak={rss:.1}MiB per_part=[{pp}] imports={imports:?} compile={compile_s:.2}s wall={wall:.2}s cpu={cpu:.2}s fuel={} fuel_max_call={} mem={:.1}MiB reads={reads} read_bytes={read_bytes} {verdict}",
        std::path::Path::new(path)
            .file_name()
            .unwrap()
            .to_string_lossy(),
        calls.len(),
        fmt(fuel_sum),
        fmt(fuel_max),
        peak as f64 / (1 << 20) as f64,
    );
    if raw.is_some() {
        println!("{}", lists.join("\n"));
    }
}

/// CPU-Zeit des Prozesses (user + sys) aus /proc/self/stat.
fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let rest = stat.rsplit(')').next().unwrap_or("");
    let f: Vec<&str> = rest.split_whitespace().collect();
    let ticks = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    (ticks(11) + ticks(12)) / 100.0
}

struct PartResult {
    outcome: Result<String, String>,
    fuel: u64,
    memory: usize,
    reads: u64,
    bytes: u64,
    secs: f64,
}

/// Ein Aufruf mit eigener Store und Instanz über die gemeinsame, nur lesend genutzte Datei.
fn run_part(
    module: &Module,
    linker: &Linker<Host>,
    file: &std::sync::Arc<File>,
    len: u64,
    request: &str,
    fuel: Option<u64>,
    mem_mib: usize,
) -> PartResult {
    let t = Instant::now();
    let host = Host {
        limits: StoreLimitsBuilder::new().memory_size(mem_mib << 20).build(),
        file: file.clone(),
        len,
        reads: 0,
        bytes: 0,
    };
    let mut store = Store::new(module.engine(), host);
    store.limiter(|h| &mut h.limits);
    if let Some(f) = fuel {
        store.set_fuel(f).unwrap();
        store.set_epoch_deadline(u64::MAX / 2);
    }
    let instance = linker.instantiate(&mut store, module).unwrap();
    let memory = instance.get_memory(&mut store, "memory").unwrap();
    let alloc = instance
        .get_typed_func::<i32, i32>(&mut store, "gw_alloc")
        .unwrap();
    let gw_call = instance
        .get_typed_func::<(i32, i32), i64>(&mut store, "gw_call")
        .unwrap();
    let outcome = (|| -> Result<String, String> {
        let ptr = alloc
            .call(&mut store, request.len() as i32)
            .map_err(|e| format!("gw_alloc: {e:?}"))?;
        memory
            .write(&mut store, ptr as usize, request.as_bytes())
            .map_err(|e| e.to_string())?;
        let packed = gw_call
            .call(&mut store, (ptr, request.len() as i32))
            .map_err(|e| match e.downcast_ref::<wasmtime::Trap>() {
                Some(t) => format!("Trap {t}"),
                None => format!("{e}"),
            })? as u64;
        let (p, l) = ((packed >> 32) as usize, (packed & 0xffff_ffff) as usize);
        let mut out = vec![0u8; l];
        memory
            .read(&store, p, &mut out)
            .map_err(|e| e.to_string())?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    })();
    PartResult {
        outcome,
        fuel: fuel.map_or(0, |f| f - store.get_fuel().unwrap_or(0)),
        memory: memory.data_size(&store),
        reads: store.data().reads,
        bytes: store.data().bytes,
        secs: t.elapsed().as_secs_f64(),
    }
}

/// Spitzen-RSS des Prozesses (VmHWM) in MiB.
fn peak_rss_mib() -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0)
        / 1024.0
}
