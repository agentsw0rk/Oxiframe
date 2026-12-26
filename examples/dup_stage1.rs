//! Duplikatplan Stufe 1 (docs/plan-duplikate.md, Abschnitt 7): Auswertung der Kernlogik `oxiframe::dup` auf
//! den Volllängen-Fassungen aus `scripts/make-fullength-variants.sh`.
//!
//! Aufruf: `cargo run --release --example dup_stage1 -- DIR [Optionen]`
//!   DIR              Ordner mit `truth.csv` und den Fassungen (Ausgabe des Skripts)
//!   --jobs N         Threads für Hashen (Dateien parallel, je Datei einkernig) und Anfragen (Standard 3)
//!   --index-step S   Abstand der Index-Frames in s (Standard 1)
//!   --query-step S   Abstand der Anfrage-Frames in s (Standard 0.2; gleich --index-step = ohne dichte Anfrage)
//!   --thr X          Abdeckungsschwelle (Standard 0.9)
//!   --margin M       Randtoleranz der Abdeckung in s (Standard 0.5)
//!   --order O        sorted | reverse | shuffle:N (Reihenfolge der Dateien und Kanten; Ergebnis muss gleich sein)
//!   --matrix         mehrere Betriebsbedingungen nacheinander (Threads, Reihenfolge, Anfrage, Schwellen)
//!   --diag           Kanten zur Basisfassung mit Abdeckung und Median-Distanz ausgeben
//!   --report FILE    JSON-Bericht schreiben
//!
//! Dateimetadaten (Auflösung, Bitrate, Spuren, Dauer) kommen aus `ffprobe` (Entwicklungswerkzeug nur in
//! dieser Auswertung, nicht in der CLI; die CLI kann die Spurlesung erst ab Stufe 2) und die Wahrheit aus
//! `truth.csv`. Hashes, Kandidatensuche und Alignment laufen mit der Rust-Kette der Bibliothek.
//! Zwischenergebnisse (Hashes, ffprobe, Prüfsummen) liegen in `DIR/_cache`.
use anyhow::{Context, Result, bail};
use oxiframe::align::{AlignConfig, align_indexed};
use oxiframe::dup::*;
use oxiframe::eval::parallel_map;
use oxiframe::hash::{FrameHash, hash_video_with};
use oxiframe::index::IndexBuilder;
use oxiframe::ingest::{Decode, Sampling, reject_code};
use oxiframe::matching::MatchConfig;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const MIN_SHARE: f64 = 0.1;

/// Hashes einer Datei oder der Ablehnungsgrund der Kette.
type Hashed = std::result::Result<Vec<FrameHash>, String>;

#[derive(Clone)]
struct Truth {
    file: String,
    group: String,
    relation: String,
    expected: String,
    group_status: String,
}

fn parse_truth(text: &str) -> Result<Vec<Truth>> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate().skip(1) {
        if line.trim().is_empty() {
            continue;
        }
        let c: Vec<&str> = line.splitn(6, ',').collect();
        if c.len() < 5 {
            bail!("truth.csv Zeile {}: zu wenige Spalten", n + 1);
        }
        out.push(Truth {
            file: c[0].into(),
            group: c[1].into(),
            relation: c[2].into(),
            expected: c[3].into(),
            group_status: c[4].into(),
        });
    }
    Ok(out)
}

fn safe(name: &str) -> String {
    name.replace('/', "__")
}

fn fnv128(path: &Path) -> Result<u128> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            h ^= u128::from(b);
            h = h.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
        }
    }
    Ok(h)
}

fn fnv64(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

/// ffprobe-Ausgabe einer Datei (Entwicklungswerkzeug), mit Cache.
struct Probe {
    json: Value,
    video_bytes: u64,
    /// Dauer des Videostroms aus den Paketzeiten (wie `Track::samples` der Kette), 0 = unbekannt.
    video_duration: f64,
}

fn probe(dir: &Path, rel: &str) -> Result<Probe> {
    let cache = dir.join("_cache").join(format!("{}.probe.json", safe(rel)));
    if let Ok(b) = std::fs::read(&cache)
        && let Ok(v) = serde_json::from_slice::<Value>(&b)
    {
        return Ok(Probe {
            video_bytes: v["video_bytes"].as_u64().unwrap_or(0),
            video_duration: v["video_duration"].as_f64().unwrap_or(0.0),
            json: v["probe"].clone(),
        });
    }
    let path = dir.join(rel);
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
        ])
        .arg(&path)
        .output()
        .context("ffprobe starten")?;
    let json: Value = serde_json::from_slice(&out.stdout).context("ffprobe-JSON")?;
    let pk = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=size,pts_time,duration_time",
            "-of",
            "csv=p=0",
        ])
        .arg(&path)
        .output()
        .context("ffprobe Pakete")?;
    // Zeilen: pts_time,duration_time,size
    let (mut video_bytes, mut first, mut last) = (0u64, f64::INFINITY, 0.0f64);
    for l in String::from_utf8_lossy(&pk.stdout).lines() {
        let f: Vec<&str> = l.trim().trim_end_matches(',').split(',').collect();
        if f.len() < 3 {
            continue;
        }
        video_bytes += f[2].parse::<u64>().unwrap_or(0);
        if let Ok(pts) = f[0].parse::<f64>() {
            first = first.min(pts);
            last = last.max(pts + f[1].parse::<f64>().unwrap_or(0.0));
        }
    }
    let video_duration = if last > first { last - first } else { 0.0 };
    std::fs::write(
        &cache,
        serde_json::to_vec(
            &serde_json::json!({"probe": json, "video_bytes": video_bytes, "video_duration": video_duration}),
        )?,
    )?;
    Ok(Probe {
        json,
        video_bytes,
        video_duration,
    })
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn file_info(
    rel: &str,
    size: u64,
    checksum: Option<u128>,
    p: &Probe,
    stats: FrameStats,
    unsupported: Option<String>,
) -> FileInfo {
    let streams = p.json["streams"].as_array().cloned().unwrap_or_default();
    let of = |t: &str| {
        streams
            .iter()
            .filter(move |s| s["codec_type"] == t)
            .cloned()
            .collect::<Vec<_>>()
    };
    let video = of("video").into_iter().next().unwrap_or(Value::Null);
    let dur = if p.video_duration > 0.0 {
        p.video_duration
    } else {
        num(&video["duration"])
            .or_else(|| num(&p.json["format"]["duration"]))
            .unwrap_or(0.0)
    };
    let tag = |s: &Value, k: &str| s["tags"][k].as_str().unwrap_or("").to_owned();
    let disp = |s: &Value, k: &str| s["disposition"][k].as_i64().unwrap_or(0) == 1;
    let pix = video["pix_fmt"].as_str().unwrap_or("");
    let ext = rel.rsplit('.').next().unwrap_or("");
    FileInfo {
        path: rel.to_owned(),
        size,
        checksum,
        duration: dur,
        width: video["width"].as_u64().unwrap_or(0) as u32,
        height: video["height"].as_u64().unwrap_or(0) as u32,
        bit_depth: if pix.contains("10") { 10 } else { 8 },
        video_kbps: (dur > 0.0).then(|| p.video_bytes as f64 * 8.0 / dur / 1000.0),
        codec: match video["codec_name"].as_str().unwrap_or("") {
            "h264" => VideoCodec::H264,
            "hevc" => VideoCodec::Hevc,
            "mpeg2video" => VideoCodec::Mpeg2,
            _ => VideoCodec::Other,
        },
        container: match ext {
            "mp4" | "mov" => Container::Mp4,
            "mkv" => Container::Mkv,
            "ts" => Container::Ts,
            _ => Container::Other,
        },
        stats,
        unsupported,
        tracks: Tracks {
            checked: true,
            audio: of("audio")
                .iter()
                .map(|s| AudioTrack {
                    codec: s["codec_name"].as_str().unwrap_or("").to_owned(),
                    channels: s["channels"].as_u64().unwrap_or(0) as u32,
                    rate: num(&s["sample_rate"]).unwrap_or(0.0) as u32,
                    kbps: num(&s["bit_rate"]).map(|b| (b / 1000.0) as u32),
                    lang: tag(s, "language"),
                    commentary: disp(s, "comment"),
                    visual_impaired: disp(s, "visual_impaired"),
                })
                .collect(),
            subtitles: of("subtitle")
                .iter()
                .map(|s| SubTrack {
                    format: s["codec_name"].as_str().unwrap_or("").to_owned(),
                    lang: tag(s, "language"),
                    forced: disp(s, "forced"),
                    sdh: disp(s, "hearing_impaired"),
                })
                .collect(),
        },
    }
}

/// Hashes einer Datei (Cache oder Kette). `Err` mit Ablehnungsgrund bei `unsupported`.
fn frames_of(dir: &Path, rel: &str, step: f64) -> Result<Hashed> {
    let cache = dir.join("_cache").join(format!(
        "{}.s{}.json",
        safe(rel),
        (step * 1000.0).round() as u64
    ));
    if let Ok(b) = std::fs::read(&cache) {
        if let Ok(f) = serde_json::from_slice::<Vec<FrameHash>>(&b) {
            return Ok(Ok(f));
        }
        if let Ok(s) = String::from_utf8(b.clone())
            && let Some(r) = s.strip_prefix("unsupported:")
        {
            return Ok(Err(r.to_owned()));
        }
    }
    let sampling = Sampling {
        seconds_per_hash: step,
        downsample: None,
    };
    match hash_video_with(&dir.join(rel), sampling, Decode::fixed(1)) {
        Ok(f) => {
            std::fs::write(&cache, serde_json::to_vec(&f)?)?;
            Ok(Ok(f))
        }
        Err(e) => match reject_code(&e) {
            Some(code) => {
                std::fs::write(&cache, format!("unsupported:{code}"))?;
                Ok(Err(code))
            }
            None => Err(e),
        },
    }
}

struct Data {
    truth: Vec<Truth>,
    infos: Vec<FileInfo>,
    idx: Vec<Vec<FrameHash>>,
    /// Anfrage-Frames je Schritt.
    query: BTreeMap<u64, Vec<Vec<FrameHash>>>,
}

fn step_key(s: f64) -> u64 {
    (s * 1000.0).round() as u64
}

fn load(dir: &Path, jobs: usize, steps: &[f64]) -> Result<(Data, f64)> {
    let t0 = Instant::now();
    std::fs::create_dir_all(dir.join("_cache"))?;
    let truth = parse_truth(&std::fs::read_to_string(dir.join("truth.csv"))?)?;
    // Größen und Prüfsummen (nur bei gleicher Größe; Plan 3.1)
    let sizes: Vec<u64> = truth
        .iter()
        .map(|t| std::fs::metadata(dir.join(&t.file)).map(|m| m.len()))
        .collect::<std::io::Result<_>>()?;
    let shared: Vec<bool> = sizes
        .iter()
        .map(|s| sizes.iter().filter(|x| *x == s).count() > 1)
        .collect();
    let sums: Vec<Option<u128>> = parallel_map(&truth, jobs, |i, t| {
        if !shared[i] {
            return None;
        }
        let cache = dir.join("_cache").join(format!("{}.sum", safe(&t.file)));
        if let Ok(s) = std::fs::read_to_string(&cache)
            && let Ok(v) = u128::from_str_radix(s.trim(), 16)
        {
            return Some(v);
        }
        let v = fnv128(&dir.join(&t.file)).ok()?;
        std::fs::write(&cache, format!("{v:032x}")).ok()?;
        Some(v)
    });
    // Vertreter je (Größe, Prüfsumme): nur dieser wird gehasht (K1 einmal dekodieren)
    let mut rep: HashMap<(u64, u128), usize> = HashMap::new();
    let rep_of: Vec<usize> = (0..truth.len())
        .map(|i| match sums[i] {
            Some(s) => *rep.entry((sizes[i], s)).or_insert(i),
            None => i,
        })
        .collect();
    let probes: Vec<Result<Probe>> = parallel_map(&truth, jobs, |_, t| probe(dir, &t.file));
    let probes: Vec<Probe> = probes.into_iter().collect::<Result<_>>()?;
    let mut all_steps: Vec<f64> = steps.to_vec();
    all_steps.sort_by(f64::total_cmp);
    all_steps.dedup();
    let todo: Vec<usize> = (0..truth.len()).filter(|&i| rep_of[i] == i).collect();
    let mut by_step: BTreeMap<u64, Vec<Option<Hashed>>> = BTreeMap::new();
    for &st in &all_steps {
        let t1 = Instant::now();
        let res = parallel_map(&todo, jobs, |_, &i| frames_of(dir, &truth[i].file, st));
        let mut v: Vec<Option<Hashed>> = vec![None; truth.len()];
        for (k, r) in todo.iter().zip(res) {
            v[*k] = Some(r?);
        }
        eprintln!(
            "Hashes Schritt {st} s: {} Dateien, {:.1} s",
            todo.len(),
            t1.elapsed().as_secs_f64()
        );
        by_step.insert(step_key(st), v);
    }
    let first = step_key(all_steps[0]);
    let _ = first;
    let mut infos = Vec::new();
    let mut idx = Vec::new();
    let idx_key = step_key(steps[0]);
    for i in 0..truth.len() {
        let r = by_step[&idx_key][rep_of[i]].clone().expect("Vertreter");
        let (frames, unsup) = match r {
            Ok(f) => (f, None),
            Err(code) => (Vec::new(), Some(code)),
        };
        let stats = frame_stats(&frames, &DupConfig::default());
        infos.push(file_info(
            &truth[i].file,
            sizes[i],
            sums[i],
            &probes[i],
            stats,
            unsup,
        ));
        idx.push(frames);
    }
    let mut query = BTreeMap::new();
    for &st in &all_steps {
        let k = step_key(st);
        let v: Vec<Vec<FrameHash>> = (0..truth.len())
            .map(|i| {
                by_step[&k][rep_of[i]]
                    .clone()
                    .and_then(|r| r.ok())
                    .unwrap_or_default()
            })
            .collect();
        query.insert(k, v);
    }
    Ok((
        Data {
            truth,
            infos,
            idx,
            query,
        },
        t0.elapsed().as_secs_f64(),
    ))
}

struct RunCfg {
    jobs: usize,
    query_step: f64,
    thr: f64,
    margin: f64,
    order: String,
}

struct RunOut {
    report: Report,
    edges: Vec<(String, String, Edge)>,
    candidates: usize,
    confirmed_extra: usize,
    secs: f64,
}

fn permutation(n: usize, order: &str) -> Vec<usize> {
    let mut p: Vec<usize> = (0..n).collect();
    match order {
        "reverse" => p.reverse(),
        o if o.starts_with("shuffle:") => {
            let mut s: u64 = o[8..].parse().unwrap_or(1);
            for i in (1..n).rev() {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                p.swap(i, ((s >> 33) as usize) % (i + 1));
            }
        }
        _ => {}
    }
    p
}

fn run(data: &Data, rc: &RunCfg) -> Result<RunOut> {
    let t0 = Instant::now();
    let n = data.infos.len();
    let perm = permutation(n, &rc.order);
    let infos: Vec<FileInfo> = perm.iter().map(|&i| data.infos[i].clone()).collect();
    let idx: Vec<&Vec<FrameHash>> = perm.iter().map(|&i| &data.idx[i]).collect();
    let q: Vec<&Vec<FrameHash>> = perm
        .iter()
        .map(|&i| &data.query[&step_key(rc.query_step)][i])
        .collect();
    let cfg = DupConfig {
        min_coverage: rc.thr,
        margin: rc.margin,
        ..DupConfig::default()
    };
    let mut builder = IndexBuilder::default();
    for (i, f) in infos.iter().enumerate() {
        builder.add_video(f.path.clone(), idx[i], cfg.min_quality);
    }
    let index = builder.build()?;
    let by_name: HashMap<&str, usize> = infos
        .iter()
        .enumerate()
        .map(|(i, f)| (f.path.as_str(), i))
        .collect();
    let shorter = |a: usize, b: usize| {
        (infos[a].duration, &infos[a].path) < (infos[b].duration, &infos[b].path)
    };
    let ids: Vec<usize> = (0..n).collect();
    let usable =
        |i: usize| infos[i].unsupported.is_none() && infos[i].stats.usable >= cfg.min_frames;
    let mc = MatchConfig::default();
    let ac = AlignConfig::default();
    let results = parallel_map(&ids, rc.jobs, |_, &qi| -> Result<Vec<PairEdge>> {
        if !usable(qi) {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for m in index.query_video_aligned(q[qi], mc, MIN_SHARE, ac)? {
            let t = by_name[m.video.video.as_str()];
            if t == qi || !shorter(qi, t) {
                continue;
            }
            let edge = classify_pair(
                &PairInput {
                    query: q[qi],
                    target: idx[t],
                    query_duration: infos[qi].duration,
                    target_duration: infos[t].duration,
                    segments: &m.segments,
                },
                &cfg,
            );
            out.push(PairEdge {
                query: qi,
                target: t,
                edge,
            });
        }
        Ok(out)
    });
    let mut pairs: Vec<PairEdge> = Vec::new();
    for r in results {
        pairs.extend(r?);
    }
    let candidates = pairs.len();
    // Sternprüfung: fehlende Paare nachrechnen (Alignment der kürzeren Datei gegen die längere)
    let mut extra = 0;
    for _ in 0..3 {
        let missing = pairs_to_confirm(&infos, &pairs, &cfg);
        if missing.is_empty() {
            break;
        }
        let new = parallel_map(&missing, rc.jobs, |_, &(a, b)| -> Result<PairEdge> {
            let (qi, ti) = if shorter(a, b) { (a, b) } else { (b, a) };
            let segs = align_indexed(q[qi], idx[ti], mc, ac)?;
            let edge = classify_pair(
                &PairInput {
                    query: q[qi],
                    target: idx[ti],
                    query_duration: infos[qi].duration,
                    target_duration: infos[ti].duration,
                    segments: &segs,
                },
                &cfg,
            );
            Ok(PairEdge {
                query: qi,
                target: ti,
                edge,
            })
        });
        for e in new {
            pairs.push(e?);
            extra += 1;
        }
    }
    let report = analyze(&infos, &pairs, &cfg);
    let edges = pairs
        .iter()
        .map(|p| {
            (
                infos[p.query].path.clone(),
                infos[p.target].path.clone(),
                p.edge.clone(),
            )
        })
        .collect();
    Ok(RunOut {
        report,
        edges,
        candidates,
        confirmed_extra: extra,
        secs: t0.elapsed().as_secs_f64(),
    })
}

// ---- Auswertung gegen die Wahrheit ----

#[derive(Default)]
struct Score {
    in_group_expected: usize,
    grouped_ok: usize,
    role_ok: usize,
    false_dispensable: Vec<String>,
    missed_dispensable: Vec<String>,
    wrong_group: Vec<String>,
    groups: usize,
    groups_ok: usize,
    keep_ok: usize,
    keep_total: usize,
    status_ok: usize,
    k1_k3_total: usize,
    k1_k3_grouped: usize,
    k4_total: usize,
    k4_ok: usize,
    k4_notes: Vec<String>,
    logo_total: usize,
    logo_ok: usize,
    only_here_ok: usize,
    only_here_total: usize,
    notes: Vec<String>,
}

fn score(truth: &[Truth], r: &Report) -> Score {
    let mut s = Score::default();
    let t_of: HashMap<&str, &Truth> = truth.iter().map(|t| (t.file.as_str(), t)).collect();
    let mut group_of: HashMap<&str, (&Group, &Member)> = HashMap::new();
    for g in &r.groups {
        for m in &g.members {
            group_of.insert(m.path.as_str(), (g, m));
        }
    }
    let films: BTreeSet<&str> = truth.iter().map(|t| t.group.as_str()).collect();
    for g in &r.groups {
        s.groups += 1;
        let films_in: BTreeSet<&str> = g
            .members
            .iter()
            .map(|m| t_of[m.path.as_str()].group.as_str())
            .collect();
        if films_in.len() > 1 {
            s.wrong_group
                .push(format!("Gruppe {} mischt Filme {:?}", g.id, films_in));
        }
    }
    for film in &films {
        let mine: Vec<&Truth> = truth.iter().filter(|t| t.group == *film).collect();
        let want: Vec<&&Truth> = mine
            .iter()
            .filter(|t| t.expected != "related_only")
            .collect();
        let keep = mine
            .iter()
            .find(|t| t.expected == "keep")
            .map(|t| t.file.as_str());
        s.keep_total += 1;
        let groups_of_film: BTreeSet<usize> = want
            .iter()
            .filter_map(|t| group_of.get(t.file.as_str()).map(|(g, _)| g.id))
            .collect();
        if groups_of_film.len() == 1 && want.iter().all(|t| group_of.contains_key(t.file.as_str()))
        {
            s.groups_ok += 1;
            let (g, _) = group_of[want[0].file.as_str()];
            if Some(g.suggested_keep.as_str()) == keep {
                s.keep_ok += 1;
            } else {
                s.notes.push(format!(
                    "{film}: behalten {} statt {:?} (decided_by {})",
                    g.suggested_keep, keep, g.decided_by
                ));
            }
            let st = match g.status {
                Status::Ok => "ok",
                Status::Conflict => "conflict",
                Status::TracksUnchecked => "tracks_unchecked",
            };
            if st == mine[0].group_status {
                s.status_ok += 1;
            } else {
                s.notes.push(format!(
                    "{film}: Status {st} statt {}",
                    mine[0].group_status
                ));
            }
        } else {
            s.notes.push(format!("{film}: Gruppe nicht vollständig/einheitlich (Gruppen {groups_of_film:?}, fehlend {:?})",
                want.iter().filter(|t| !group_of.contains_key(t.file.as_str())).map(|t| &t.file).collect::<Vec<_>>()));
        }
    }
    for t in truth {
        let got = group_of.get(t.file.as_str());
        let role = got.map(|(_, m)| m.role);
        if matches!(t.relation.as_str(), "base" | "K1" | "K2" | "K3") {
            s.k1_k3_total += 1;
            s.k1_k3_grouped += usize::from(got.is_some());
        }
        if role == Some("keep") && t.expected != "keep" {
            s.notes.push(format!(
                "{}: als keep gewählt, erwartet {}",
                t.file, t.expected
            ));
        }
        if role == Some("dispensable") && t.expected != "dispensable" {
            s.false_dispensable
                .push(format!("{} (erwartet {})", t.file, t.expected));
        }
        if t.expected == "dispensable" && role != Some("dispensable") {
            s.missed_dispensable.push(format!(
                "{} (ist {})",
                t.file,
                role.unwrap_or("nicht gruppiert")
            ));
        }
        if t.expected != "related_only" {
            s.in_group_expected += 1;
            s.grouped_ok += usize::from(got.is_some());
            s.role_ok += usize::from(role == Some(t.expected.as_str()));
        } else if got.is_some() {
            s.wrong_group.push(format!(
                "{} sollte nur Beziehung sein, ist in Gruppe",
                t.file
            ));
        }
        match t.relation.as_str() {
            "K4_contained" => {
                s.k4_total += 1;
                let ok = got.is_none()
                    && r.relations
                        .iter()
                        .any(|x| x.kind == EdgeKind::Contained && x.query == t.file);
                s.k4_ok += usize::from(ok);
                if !ok {
                    s.k4_notes.push(format!(
                        "{}: keine Beziehung Teilkopie ({})",
                        t.file,
                        kinds_for(r, &t.file)
                    ));
                }
            }
            "K4_cut" => {
                s.k4_total += 1;
                let ok = got.is_none()
                    && r.relations
                        .iter()
                        .any(|x| x.kind == EdgeKind::Cut && x.query == t.file);
                s.k4_ok += usize::from(ok);
                if !ok {
                    s.k4_notes.push(format!(
                        "{}: keine Beziehung Schnittfassung ({})",
                        t.file,
                        kinds_for(r, &t.file)
                    ));
                }
            }
            "K5_logo" => {
                s.logo_total += 1;
                let ok = got.is_none() && !kinds_for(r, &t.file).starts_with("keine");
                s.logo_ok += usize::from(ok);
                if !ok {
                    s.k4_notes.push(format!(
                        "{}: Logo ohne Beziehung oder in Gruppe ({}; Gruppe: {})",
                        t.file,
                        kinds_for(r, &t.file),
                        got.is_some()
                    ));
                }
            }
            _ => {}
        }
    }
    // only_here der Konfliktfälle
    for g in &r.groups {
        for nd in &g.needs_decision {
            let v = nd.path.rsplit('/').next().unwrap_or("");
            let film = nd.path.split('/').next().unwrap_or("");
            let (want_a, want_s, want_reason): (Vec<&str>, Vec<&str>, Option<&str>) =
                if v.starts_with("e_conflict") {
                    if film == "sintel" {
                        (
                            vec!["eng:commentary", "fra"],
                            vec!["deu:forced", "deu:sdh"],
                            Some("tracks_missing_in_keep"),
                        )
                    } else {
                        (vec!["fra"], vec![], Some("tracks_missing_in_keep"))
                    }
                } else if v.starts_with("l_und") {
                    (vec![], vec![], Some("unmatched_unknown_language"))
                } else {
                    continue;
                };
            s.only_here_total += 1;
            let mut a = nd.only_here.audio.clone();
            a.sort();
            let mut su = nd.only_here.subtitle.clone();
            su.sort();
            // Sintel: "deu" ohne Flags steckt auch in a_orig, daher nur forced/sdh exklusiv
            let ok =
                a == want_a && su == want_s && want_reason.is_none_or(|w| nd.reasons.contains(&w));
            s.only_here_ok += usize::from(ok);
            if !ok {
                s.notes.push(format!("{}: only_here audio {a:?} sub {su:?} reasons {:?}, erwartet {want_a:?} {want_s:?} {want_reason:?}", nd.path, nd.reasons));
            }
        }
    }
    s
}

fn kinds_for(r: &Report, file: &str) -> String {
    let k: Vec<String> = r
        .relations
        .iter()
        .filter(|x| x.query == file || x.target == file)
        .map(|x| format!("{:?} {}->{}", x.kind, x.query, x.target))
        .collect();
    if k.is_empty() {
        "keine Beziehung".into()
    } else {
        k.join("; ")
    }
}

fn print_score(s: &Score, name: &str, out: &RunOut) {
    let rj = serde_json::to_string(&out.report).unwrap_or_default();
    println!("### {name}\n");
    println!(
        "- Bericht-Prüfsumme (FNV-64 des JSON): `{:016x}`; Kandidatenpaare {}, nachgerechnete Paare (Sternprüfung) {}; Lauf {:.1} s",
        fnv64(&rj),
        out.candidates,
        out.confirmed_extra,
        out.secs
    );
    println!(
        "- Gruppen {} (erwartet {}), davon je Film vollständig und einheitlich: {}/{}",
        s.groups, s.keep_total, s.groups_ok, s.keep_total
    );
    println!(
        "- K1 bis K3 (inkl. Basis) in Gruppe: {}/{}",
        s.k1_k3_grouped, s.k1_k3_total
    );
    println!(
        "- Rolle wie erwartet (keep/dispensable/needs_decision) bei {}: {}/{}",
        s.in_group_expected, s.role_ok, s.in_group_expected
    );
    println!(
        "- richtige Fassung behalten: {}/{}; Gruppenstatus richtig: {}/{}",
        s.keep_ok, s.keep_total, s.status_ok, s.keep_total
    );
    println!(
        "- K4 als Beziehung (Teilkopie/Schnittfassung): {}/{}; Logo nicht gruppiert und als Beziehung gemeldet: {}/{}",
        s.k4_ok, s.k4_total, s.logo_ok, s.logo_total
    );
    println!(
        "- only_here/Grund der Konfliktfälle: {}/{}",
        s.only_here_ok, s.only_here_total
    );
    println!(
        "- **falsch-entbehrlich: {}**{}",
        s.false_dispensable.len(),
        if s.false_dispensable.is_empty() {
            String::new()
        } else {
            format!(" ({})", s.false_dispensable.join("; "))
        }
    );
    println!(
        "- verpasst entbehrlich (erwartet entbehrlich, nicht so gemeldet): {}{}",
        s.missed_dispensable.len(),
        if s.missed_dispensable.is_empty() {
            String::new()
        } else {
            format!(" ({})", s.missed_dispensable.join("; "))
        }
    );
    for w in &s.wrong_group {
        println!("- FALSCHE GRUPPE: {w}");
    }
    for n in s.notes.iter().chain(&s.k4_notes) {
        println!("- Hinweis: {n}");
    }
    println!();
}

fn print_diag(data: &Data, out: &RunOut) {
    let rel_of: HashMap<&str, &str> = data
        .truth
        .iter()
        .map(|t| (t.file.as_str(), t.relation.as_str()))
        .collect();
    println!(
        "| Anfrage (kürzere) | Ziel | Relation (Wahrheit) | Urteil | Abdeckung Anfrage / Ziel | Tempo | Median-Distanz | Segmente |"
    );
    println!("|---|---|---|---|---|---|---|---|");
    let mut rows: Vec<&(String, String, Edge)> = out
        .edges
        .iter()
        .filter(|(_, _, e)| !matches!(e.kind, EdgeKind::Reject) || e.coverage_query > 0.3)
        .collect();
    rows.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    for (q, t, e) in rows {
        let same_film = q.split('/').next() == t.split('/').next();
        if !same_film {
            continue;
        }
        println!(
            "| {q} | {t} | {} | {:?}{} | {:.3} / {:.3} | {:.4} | {} | {} |",
            rel_of[q.as_str()],
            e.kind,
            if e.reason.is_empty() {
                String::new()
            } else {
                format!(" ({})", e.reason)
            },
            e.coverage_query,
            e.coverage_target,
            e.speed,
            e.median_distance.map_or("-".into(), |m| format!("{m:.1}")),
            e.segments
        );
    }
    println!();
}

fn peak_rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| {
                l.split_whitespace()
                    .nth(1)
                    .and_then(|v| v.parse::<f64>().ok())
            })
        })
        .map_or(0.0, |kb| kb / 1024.0)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        bail!(
            "Aufruf: dup_stage1 DIR [--jobs N] [--index-step S] [--query-step S] [--thr X] [--margin M] [--order O] [--matrix] [--diag] [--report FILE]"
        );
    }
    let dir = PathBuf::from(&args[1]);
    let (mut jobs, mut index_step, mut query_step, mut thr, mut margin) =
        (3usize, 1.0f64, 0.2f64, 0.9f64, 0.5f64);
    let (mut order, mut matrix, mut diag, mut report) =
        ("sorted".to_owned(), false, false, None::<PathBuf>);
    let mut i = 2;
    while i < args.len() {
        let next = |i: &mut usize| -> Result<String> {
            *i += 1;
            args.get(*i).cloned().context("Wert fehlt")
        };
        match args[i].as_str() {
            "--jobs" => jobs = next(&mut i)?.parse()?,
            "--index-step" => index_step = next(&mut i)?.parse()?,
            "--query-step" => query_step = next(&mut i)?.parse()?,
            "--thr" => thr = next(&mut i)?.parse()?,
            "--margin" => margin = next(&mut i)?.parse()?,
            "--order" => order = next(&mut i)?,
            "--matrix" => matrix = true,
            "--diag" => diag = true,
            "--report" => report = Some(PathBuf::from(next(&mut i)?)),
            o => bail!("unbekannte Option {o}"),
        }
        i += 1;
    }
    let steps = vec![index_step, query_step];
    let (data, t_load) = load(&dir, jobs, &steps)?;
    println!("## Stufe 1: Auswertung auf Volllängen-Fassungen\n");
    println!(
        "{} Dateien; Laden/Hashen/ffprobe {:.1} s (mit Cache); Index {} s, Anfrage {} s\n",
        data.infos.len(),
        t_load,
        index_step,
        query_step
    );
    let base = RunCfg {
        jobs,
        query_step,
        thr,
        margin,
        order,
    };
    let out = run(&data, &base)?;
    let sc = score(&data.truth, &out.report);
    print_score(
        &sc,
        &format!(
            "Lauf: Schwelle {thr}, Rand {margin} s, Anfrage {query_step} s, {jobs} Threads, Reihenfolge {}",
            base.order
        ),
        &out,
    );
    if diag {
        print_diag(&data, &out);
        println!("Beziehungen im Bericht:\n");
        for r in &out.report.relations {
            println!(
                "- {:?}: {} in {} (Abdeckung Anfrage {:.3}, Median {:?}, Bereich {:?})",
                r.kind, r.query, r.target, r.coverage_query, r.median_distance, r.range_target
            );
        }
        println!();
        for g in &out.report.groups {
            println!(
                "- Gruppe {} behalten {} (entschieden bei {}), Status {:?}, nur transitiv {:?}, Warnungen {:?}",
                g.id, g.suggested_keep, g.decided_by, g.status, g.transitive_only, g.warnings
            );
        }
        for u in &out.report.unchecked {
            println!("- nicht geprüft: {} ({})", u.path, u.reason);
        }
        println!();
    }
    if let Some(p) = &report {
        std::fs::write(p, serde_json::to_vec_pretty(&out.report)?)?;
    }
    if matrix {
        println!("### Betriebsbedingungen (gleiche Hashes, gleicher Cache)\n");
        println!(
            "| Bedingung | Prüfsumme | Gruppen ok | K1-K3 gruppiert | Rolle ok | Fassung ok | K4 / Logo | falsch-entbehrlich | verpasst | Lauf s |"
        );
        println!("|---|---|---|---|---|---|---|---|---|---|");
        let mut conds: Vec<(String, RunCfg)> = Vec::new();
        for (name, j, o) in [
            ("1 Thread", 1, "sorted"),
            ("6 Threads", 6, "sorted"),
            ("Reihenfolge umgekehrt", 3, "reverse"),
            ("Reihenfolge gemischt (1)", 3, "shuffle:1"),
            ("Reihenfolge gemischt (2), 6 Threads", 6, "shuffle:2"),
        ] {
            conds.push((
                name.to_owned(),
                RunCfg {
                    jobs: j,
                    query_step,
                    thr,
                    margin,
                    order: o.to_owned(),
                },
            ));
        }
        conds.push((
            "ohne dichte Anfrage (Anfrage = Index-Schritt)".to_owned(),
            RunCfg {
                jobs,
                query_step: index_step,
                thr,
                margin,
                order: "sorted".into(),
            },
        ));
        for t in [0.8, 0.9, 0.95] {
            conds.push((
                format!("Schwelle {t} (Diagnose)"),
                RunCfg {
                    jobs,
                    query_step,
                    thr: t,
                    margin,
                    order: "sorted".into(),
                },
            ));
        }
        conds.push((
            "Randtoleranz 0 s (Diagnose)".to_owned(),
            RunCfg {
                jobs,
                query_step,
                thr,
                margin: 0.0,
                order: "sorted".into(),
            },
        ));
        for (name, rc) in conds {
            let o = run(&data, &rc)?;
            let s = score(&data.truth, &o.report);
            let h = fnv64(&serde_json::to_string(&o.report)?);
            println!(
                "| {name} | `{h:016x}` | {}/{} | {}/{} | {}/{} | {}/{} | {}/{} / {}/{} | {} | {} | {:.1} |",
                s.groups_ok,
                s.keep_total,
                s.k1_k3_grouped,
                s.k1_k3_total,
                s.role_ok,
                s.in_group_expected,
                s.keep_ok,
                s.keep_total,
                s.k4_ok,
                s.k4_total,
                s.logo_ok,
                s.logo_total,
                s.false_dispensable.len(),
                s.missed_dispensable.len(),
                o.secs
            );
            for w in s.false_dispensable.iter().chain(&s.wrong_group) {
                println!("|  | | FALSCH: {w} | | | | | | | |");
            }
        }
        println!();
    }
    println!("Spitzen-RAM {:.0} MB.", peak_rss_mb());
    Ok(())
}
