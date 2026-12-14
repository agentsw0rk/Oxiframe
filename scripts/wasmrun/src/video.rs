//! Messung des Videomoduls (`oxiframe_video_wasm.wasm`) in wasmtime wie ahornblatt-sandbox (Fuel,
//! Epoch, Speicherlimit, frische Instanz), mit den Importen `host.read_at`/`host.len` über eine
//! Datei. Vergleicht die Antwort mit einer Referenz-Hashliste (`oxiframe hash`).
//!
//! Aufruf: `wasmrun <wasm> video <video> [--sph S] [--mode full|skip] [--fuel N|--nofuel]
//! [--mem MiB] [--ref ref.json] [--bytes] [--parts K]`
//! `--parts K`: K Aufrufe (Teil 0..K, je frische Instanz), Listen aneinandergehängt verglichen.
//! `--bytes`: Datei als Base64 in der Anfrage (`hash_video_bytes`) statt über `read_at`.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::time::Instant;

use wasmtime::{Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

struct Host {
    limits: StoreLimits,
    file: File,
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
    let (mut sph, mut mode, mut fuel, mut mem_mib, mut reference, mut bytes, mut parts) = (
        1.0f64,
        "full".to_owned(),
        Some(1u64 << 62),
        4096usize,
        None,
        false,
        0u32,
    );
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

    // Ohne `--parts` ein Aufruf; sonst `parts` Aufrufe (je frische Instanz), Listen aneinander.
    let calls: Vec<String> = (0..parts.max(1))
        .map(|k| {
            let part = if parts > 0 {
                format!(r#","part":{k},"parts":{parts}"#)
            } else {
                String::new()
            };
            if bytes {
                let data = std::fs::read(path).unwrap();
                format!(
                    r#"{{"op":"hash_video_bytes","data":"{}","seconds_per_hash":{sph},"mode":"{mode}"{part}}}"#,
                    oxiframe_core::base64::encode(&data)
                )
            } else {
                format!(r#"{{"op":"hash_video","seconds_per_hash":{sph},"mode":"{mode}"{part}}}"#)
            }
        })
        .collect();

    let started = Instant::now();
    let cpu0 = cpu_seconds();
    let (mut fuel_sum, mut fuel_max, mut peak, mut reads, mut read_bytes) = (0u64, 0u64, 0, 0, 0);
    let mut lists: Vec<String> = Vec::new();
    let mut error = None;
    for request in &calls {
        let file = File::open(path).unwrap();
        let len = file.metadata().unwrap().len();
        let host = Host {
            limits: StoreLimitsBuilder::new().memory_size(mem_mib << 20).build(),
            file,
            len,
            reads: 0,
            bytes: 0,
        };
        let mut store = Store::new(&engine, host);
        store.limiter(|h| &mut h.limits);
        if let Some(f) = fuel {
            store.set_fuel(f).unwrap();
            store.set_epoch_deadline(u64::MAX / 2);
        }
        let instance = linker.instantiate(&mut store, &module).unwrap();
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
        if let Some(f) = fuel {
            let used = f - store.get_fuel().unwrap_or(0);
            fuel_sum += used;
            fuel_max = fuel_max.max(used);
        }
        peak = peak.max(memory.data_size(&store));
        reads += store.data().reads;
        read_bytes += store.data().bytes;
        match outcome {
            Err(e) => {
                error = Some(e);
                break;
            }
            Ok(out) => {
                let v: serde_json::Value = serde_json::from_str(&out).unwrap();
                match v.get("ok").and_then(|t| t.as_str()) {
                    Some(text) => lists.push(text.to_owned()),
                    None => {
                        error = Some(format!("err {}", v["err"]));
                        break;
                    }
                }
            }
        }
    }
    let wall = started.elapsed().as_secs_f64();
    let cpu = cpu_seconds() - cpu0;
    // Listen `[a,b]`, `[c]`, `[]` zu einer Liste zusammensetzen (Text, Feldreihenfolge bleibt).
    let joined = format!(
        "[{}]",
        lists
            .iter()
            .map(|l| l.trim_start_matches('[').trim_end_matches(']'))
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(",")
    );
    let frames = joined.matches("\"frame\"").count();
    let verdict = match (&error, &reference) {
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
    println!(
        "{} mode={mode} sph={sph} parts={} imports={imports:?} compile={compile_s:.2}s wall={wall:.2}s cpu={cpu:.2}s fuel={} fuel_max_call={} mem={:.1}MiB reads={reads} read_bytes={read_bytes} {verdict}",
        std::path::Path::new(path)
            .file_name()
            .unwrap()
            .to_string_lossy(),
        calls.len(),
        fmt(fuel_sum),
        fmt(fuel_max),
        peak as f64 / (1 << 20) as f64,
    );
}

/// CPU-Zeit des Prozesses (user + sys) aus /proc/self/stat.
fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let rest = stat.rsplit(')').next().unwrap_or("");
    let f: Vec<&str> = rest.split_whitespace().collect();
    let ticks = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    (ticks(11) + ticks(12)) / 100.0
}
