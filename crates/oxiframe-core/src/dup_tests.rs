//! Tests für `dup`: synthetische Hashes (bekannte Wahrheit) und synthetische Spurlisten.
//!
//! Inhalt eines Films = eine Folge zufälliger 256-Bit-Hashes, je Inhaltssekunde einer. Fassungen
//! tasten diese Folge ab (anderes Tempo, anderer Anfang, Rauschen = gekippte Bits). Das Alignment
//! ist das echte aus `align`; die Kanten kommen aus `classify_pair`.

use std::collections::BTreeSet;

use super::*;
use crate::align::{AlignConfig, align};
use crate::hash::PdqHash;
use crate::matching::MatchConfig;

// ---- Erzeugung ----

fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Einfacher Generator mit festem Startwert (kein neues Crate).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = splitmix(self.0);
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len() as u64) as usize]
    }
}

fn hash_at(seed: u64, block: i64) -> PdqHash {
    let mut b = [0u8; 32];
    for (i, chunk) in b.chunks_mut(8).enumerate() {
        let w = splitmix(
            seed.wrapping_mul(0x1_0000_0001).wrapping_add(block as u64) ^ ((i as u64) << 56),
        );
        chunk.copy_from_slice(&w.to_le_bytes());
    }
    PdqHash(b)
}

fn flip(h: PdqHash, bits: &[usize]) -> PdqHash {
    let mut b = h.0;
    for &i in bits {
        b[i / 8] ^= 1 << (i % 8);
    }
    PdqHash(b)
}

#[derive(Clone)]
struct Var {
    /// Inhalt (Seed der Hash-Folge).
    seed: u64,
    /// Inhaltsbereich in Inhaltssekunden.
    from: f64,
    len: f64,
    /// Inhaltssekunden je Dateisekunde (PAL-Speedup 1,0427: Datei kürzer).
    tempo: f64,
    /// Abtastabstand und Phase in Dateisekunden.
    step: f64,
    phase: f64,
    /// Zahl gekippter Bits je Frame (Rauschen, zufällige Stellen) ...
    noise: u32,
    /// ... oder an festen Stellen (Logo: immer dieselben Bits).
    fixed: bool,
    vseed: u64,
    quality: u8,
    /// Gleicher Hash für Blöcke dieser Länge in Inhaltssekunden (Standbild, Diashow).
    hold: f64,
    /// Gemeinsame Abschnitte mit anderem Film: (Inhaltsbereich von, bis, Seed des anderen Inhalts).
    shared: Vec<(f64, f64, u64)>,
}

impl Var {
    fn new(seed: u64, len: f64) -> Self {
        Self {
            seed,
            from: 0.0,
            len,
            tempo: 1.0,
            step: 1.0,
            phase: 0.0,
            noise: 0,
            fixed: false,
            vseed: 0,
            quality: 100,
            hold: 1.0,
            shared: Vec::new(),
        }
    }

    fn duration(&self) -> f64 {
        self.len / self.tempo
    }

    fn render(&self) -> Vec<FrameHash> {
        let dur = self.duration();
        let mut out = Vec::new();
        let mut i = 0u64;
        loop {
            let t = self.phase + i as f64 * self.step;
            if t >= dur {
                break;
            }
            let tau = self.from + t * self.tempo;
            let mut seed = self.seed;
            let mut block = (tau / self.hold).floor() as i64;
            for &(a, b, other) in &self.shared {
                if tau >= a && tau < b {
                    seed = other;
                    block = tau.floor() as i64;
                }
            }
            let mut h = hash_at(seed, block);
            if self.noise > 0 {
                let bits: Vec<usize> = if self.fixed {
                    (0..self.noise as usize).collect()
                } else {
                    let mut set = BTreeSet::new();
                    let mut k = 0u64;
                    while set.len() < self.noise as usize {
                        set.insert((splitmix(self.vseed ^ (i << 8) ^ k) % 256) as usize);
                        k += 1;
                    }
                    set.into_iter().collect()
                };
                h = flip(h, &bits);
            }
            out.push(FrameHash {
                frame: i,
                seconds: t,
                quality: self.quality,
                hash: h,
                run: 1,
            });
            i += 1;
        }
        out
    }
}

fn eng_stereo() -> Tracks {
    Tracks {
        checked: true,
        audio: vec![audio("aac", 2, "eng")],
        subtitles: vec![],
    }
}

fn audio(codec: &str, channels: u32, lang: &str) -> AudioTrack {
    AudioTrack {
        codec: codec.into(),
        channels,
        rate: 48000,
        kbps: None,
        lang: lang.into(),
        commentary: false,
        visual_impaired: false,
    }
}

fn sub(lang: &str, forced: bool, sdh: bool) -> SubTrack {
    SubTrack {
        format: "subrip".into(),
        lang: lang.into(),
        forced,
        sdh,
    }
}

fn cfg() -> DupConfig {
    DupConfig::default()
}

struct Entry {
    info: FileInfo,
    frames: Vec<FrameHash>,
}

fn entry(path: &str, v: &Var) -> Entry {
    let frames = v.render();
    let info = FileInfo {
        path: path.into(),
        size: 1_000_000,
        checksum: None,
        duration: v.duration(),
        width: 1920,
        height: 1080,
        bit_depth: 8,
        video_kbps: Some(5000.0),
        codec: VideoCodec::H264,
        container: Container::Mkv,
        stats: frame_stats(&frames, &cfg()),
        unsupported: None,
        tracks: eng_stereo(),
    };
    Entry { info, frames }
}

impl Entry {
    fn res(mut self, w: u32, h: u32) -> Self {
        self.info.width = w;
        self.info.height = h;
        self
    }

    fn tracks(mut self, t: Tracks) -> Self {
        self.info.tracks = t;
        self
    }
}

fn tr(audio: Vec<AudioTrack>, subtitles: Vec<SubTrack>) -> Tracks {
    Tracks {
        checked: true,
        audio,
        subtitles,
    }
}

/// Alle Paare ausrichten (kürzere Datei fragt) und Kanten bilden, wie es die Kandidatenstufe täte.
fn all_pairs(entries: &[Entry]) -> Vec<PairEdge> {
    let mut out = Vec::new();
    for a in 0..entries.len() {
        for b in a + 1..entries.len() {
            out.extend(pair_edge(entries, a, b));
        }
    }
    out
}

fn pair_edge(entries: &[Entry], a: usize, b: usize) -> Option<PairEdge> {
    let (fa, fb) = (&entries[a].info, &entries[b].info);
    if fa.stats.usable == 0 || fb.stats.usable == 0 {
        return None;
    }
    let a_short = (fa.duration, &fa.path) <= (fb.duration, &fb.path);
    let (q, t) = if a_short { (a, b) } else { (b, a) };
    let segs = align(
        &entries[q].frames,
        &entries[t].frames,
        MatchConfig::default(),
        AlignConfig::default(),
    )
    .unwrap();
    let edge = classify_pair(
        &PairInput {
            query: &entries[q].frames,
            target: &entries[t].frames,
            query_duration: entries[q].info.duration,
            target_duration: entries[t].info.duration,
            segments: &segs,
        },
        &cfg(),
    );
    Some(PairEdge {
        query: q,
        target: t,
        edge,
    })
}

fn run(entries: &[Entry]) -> Report {
    let files: Vec<FileInfo> = entries.iter().map(|e| e.info.clone()).collect();
    let pairs = all_pairs(entries);
    analyze(&files, &pairs, &cfg())
}

fn group_of<'a>(r: &'a Report, path: &str) -> Option<&'a Group> {
    r.groups
        .iter()
        .find(|g| g.members.iter().any(|m| m.path == path))
}

fn member<'a>(g: &'a Group, path: &str) -> &'a Member {
    g.members.iter().find(|m| m.path == path).unwrap()
}

fn paths(g: &Group) -> Vec<&str> {
    g.members.iter().map(|m| m.path.as_str()).collect()
}

// ---- Kanten ----

#[test]
fn bitidentical_files_form_a_group_and_one_is_dispensable() {
    let v = Var::new(1, 600.0);
    let mut a = entry("a/film.mkv", &v);
    let mut b = entry("b/film_copy.mkv", &v);
    a.info.checksum = Some(42);
    b.info.checksum = Some(42);
    a.info.tracks = tr(vec![audio("aac", 2, "und")], vec![]);
    b.info.tracks = a.info.tracks.clone();
    let r = run(&[a, b]);
    assert_eq!(r.groups.len(), 1);
    let g = &r.groups[0];
    // Gleichstand in allem: kürzerer Pfad gewinnt; bitgleich heißt: Spuren ohne Sprache stören nicht.
    assert_eq!(g.suggested_keep, "a/film.mkv");
    assert_eq!(g.decided_by, "path");
    assert_eq!(g.status, Status::Ok);
    assert!(member(g, "b/film_copy.mkv").dispensable);
}

#[test]
fn reencode_with_noise_is_grouped_and_better_picture_kept() {
    let hi = Var::new(2, 600.0);
    let mut lo = hi.clone();
    lo.noise = 9;
    lo.vseed = 77;
    let a = entry("hi.mkv", &hi);
    let b = entry("lo.mp4", &lo).res(1280, 720);
    let r = run(&[b, a]);
    assert_eq!(r.groups.len(), 1);
    let g = &r.groups[0];
    assert_eq!(g.suggested_keep, "hi.mkv");
    assert_eq!(g.decided_by, "resolution");
    assert!(member(g, "lo.mp4").dispensable);
    let e = member(g, "lo.mp4").edge.as_ref().unwrap();
    assert_eq!(e.kind, EdgeKind::Full);
    assert!(e.coverage_query >= 0.99 && e.coverage_target >= 0.99);
}

#[test]
fn pal_tempo_other_duration_and_phase_is_grouped() {
    let orig = Var::new(3, 700.0);
    let mut pal = orig.clone();
    pal.tempo = 25.0 / 23.976;
    pal.phase = 0.37;
    pal.noise = 4;
    pal.vseed = 5;
    let a = entry("kino.mkv", &orig);
    let b = entry("pal.mkv", &pal).res(720, 576);
    assert!(b.info.duration < a.info.duration * 0.96);
    let r = run(&[a, b]);
    let g = group_of(&r, "pal.mkv").expect("PAL-Fassung gruppiert");
    assert!(paths(g).contains(&"kino.mkv"));
    let e = member(g, "pal.mkv").edge.as_ref().unwrap();
    assert!((e.speed - 1.0427).abs() < 0.01 || (e.speed - 1.0 / 1.0427).abs() < 0.01);
    assert!(g.warnings.iter().any(|w| w.contains("Tempo")));
}

#[test]
fn shifted_start_by_a_few_seconds_is_still_a_full_duplicate() {
    let orig = Var::new(4, 600.0);
    let mut shifted = orig.clone();
    shifted.from = 3.0;
    shifted.len = 597.0;
    shifted.phase = 0.4;
    let r = run(&[entry("o.mkv", &orig), entry("s.mkv", &shifted)]);
    assert_eq!(r.groups.len(), 1);
    assert_eq!(r.groups[0].members.len(), 2);
}

#[test]
fn partial_copy_is_a_relation_only() {
    let film = Var::new(5, 600.0);
    let mut clip = film.clone();
    clip.from = 100.0;
    clip.len = 60.0;
    clip.noise = 3;
    clip.vseed = 9;
    let r = run(&[entry("film.mkv", &film), entry("clip.mp4", &clip)]);
    assert!(r.groups.is_empty());
    let rel = r
        .relations
        .iter()
        .find(|x| x.kind == EdgeKind::Contained)
        .unwrap();
    assert_eq!(
        (rel.query.as_str(), rel.target.as_str()),
        ("clip.mp4", "film.mkv")
    );
    let (a, b) = rel.range_target.unwrap();
    assert!((a - 100.0).abs() < 3.0 && (b - 160.0).abs() < 3.0);
}

#[test]
fn cut_version_is_a_relation_not_a_duplicate() {
    // B = A ohne die Sekunden 200..260 (Szene entfernt): zwei Stücke mit Versatzsprung.
    let a = Var::new(6, 600.0);
    let mut front = a.clone();
    front.len = 200.0;
    let mut cut_frames = front.render();
    let mut back = a.clone();
    back.from = 260.0;
    back.len = 340.0;
    let off = 200.0;
    cut_frames.extend(back.render().into_iter().map(|mut f| {
        f.seconds += off;
        f.frame += 1000;
        f
    }));
    let mut b = entry("cut.mkv", &Var::new(6, 540.0));
    b.frames = cut_frames;
    b.info.stats = frame_stats(&b.frames, &cfg());
    let r = run(&[entry("full.mkv", &a), b]);
    assert!(
        r.groups.is_empty(),
        "Schnittfassung darf nicht gruppiert werden"
    );
    assert!(
        r.relations
            .iter()
            .any(|x| x.kind == EdgeKind::Cut && x.query == "cut.mkv"),
        "{:?}",
        r.relations
    );
}

#[test]
fn chain_a_b_c_without_direct_a_c_edge_is_caught_by_the_star_check() {
    // Je 40 s versetzt: A-B und B-C decken 93 %, A-C nur 87 %.
    let mut va = Var::new(7, 600.0);
    let mut vb = va.clone();
    vb.from = 40.0;
    let mut vc = va.clone();
    vc.from = 80.0;
    va.noise = 0;
    let a = entry("a.mkv", &va); // 1080p, bestes Bild
    let b = entry("b.mkv", &vb).res(1280, 720);
    let c = entry("c.mkv", &vc).res(854, 480);
    let entries = vec![a, b, c];
    let pairs = all_pairs(&entries);
    let kind = |x: usize, y: usize| {
        pairs
            .iter()
            .find(|p| p.query.min(p.target) == x && p.query.max(p.target) == y)
            .map(|p| p.edge.kind)
    };
    assert_eq!(kind(0, 1), Some(EdgeKind::Full));
    assert_eq!(kind(1, 2), Some(EdgeKind::Full));
    assert_ne!(kind(0, 2), Some(EdgeKind::Full));
    let files: Vec<FileInfo> = entries.iter().map(|e| e.info.clone()).collect();
    let r = analyze(&files, &pairs, &cfg());
    assert_eq!(r.groups.len(), 1);
    let g = &r.groups[0];
    assert_eq!(g.suggested_keep, "a.mkv");
    assert!(member(g, "b.mkv").dispensable);
    assert_eq!(g.transitive_only, vec!["c.mkv".to_owned()]);
    assert!(!group_of(&r, "c.mkv").is_some_and(|x| x.id == g.id));
    // Ohne Kante A-C (kein Kandidat) verlangt die Sternprüfung das Nachrechnen.
    let without: Vec<PairEdge> = pairs
        .iter()
        .filter(|p| !(p.query.min(p.target) == 0 && p.query.max(p.target) == 2))
        .cloned()
        .collect();
    assert_eq!(pairs_to_confirm(&files, &without, &cfg()), vec![(0, 2)]);
    let r2 = analyze(&files, &without, &cfg());
    assert_eq!(r2.groups[0].transitive_only, vec!["c.mkv".to_owned()]);
    assert!(!member(&r2.groups[0], "b.mkv").edge.is_none());
}

#[test]
fn shared_intro_and_outro_of_two_different_films_make_no_group() {
    let mut x = Var::new(10, 600.0);
    let mut y = Var::new(11, 620.0);
    // 60 s Vorspann und 40 s Abspann aus demselben Inhalt (Seed 99).
    x.shared = vec![(0.0, 60.0, 99), (560.0, 600.0, 99)];
    y.shared = vec![(0.0, 60.0, 99), (580.0, 620.0, 99)];
    let r = run(&[entry("x.mkv", &x), entry("y.mkv", &y)]);
    assert!(r.groups.is_empty());
    assert!(r.relations.iter().all(|q| q.kind == EdgeKind::Overlap));
}

#[test]
fn still_title_card_shared_by_many_films_makes_no_group() {
    // Je 20 % derselbe Titelkarten-Hash (verwertbar, kein Standbild-Video), Rest verschieden.
    let mut es = Vec::new();
    for i in 0..6u64 {
        let mut v = Var::new(100 + i, 300.0);
        v.shared = vec![(0.0, 30.0, 4242)];
        v.hold = 1.0;
        es.push(entry(&format!("film{i}.mkv"), &v));
    }
    let r = run(&es);
    assert!(r.groups.is_empty(), "{:?}", r.groups);
}

#[test]
fn static_picture_black_and_slideshow_are_never_grouped_and_warned() {
    let mut s1 = Var::new(20, 300.0);
    s1.hold = 1e9; // ein Bild
    let s2 = s1.clone();
    let mut slides = Var::new(21, 300.0);
    slides.hold = 10.0; // Diashow: alle 10 s ein neues Bild
    let mut black = Var::new(22, 300.0);
    black.quality = 0;
    let e = vec![
        entry("still1.mp4", &s1),
        entry("still2.mp4", &s2),
        entry("slides.mp4", &slides),
        entry("slides2.mp4", &slides),
        entry("black.mp4", &black),
    ];
    let r = run(&e);
    assert!(r.groups.is_empty());
    let why = |p: &str| {
        r.unchecked
            .iter()
            .find(|u| u.path == p)
            .map(|u| u.reason.clone())
    };
    assert_eq!(why("still1.mp4").as_deref(), Some("static_image"));
    assert_eq!(why("slides.mp4").as_deref(), Some("static_image"));
    assert_eq!(why("black.mp4").as_deref(), Some("no_usable_frames"));
    assert!(
        r.warnings
            .iter()
            .any(|w| w.contains("still1.mp4") && w.contains("Standbild"))
    );
}

#[test]
fn very_short_and_empty_videos() {
    let film = Var::new(30, 600.0);
    let mut tiny = film.clone();
    tiny.len = 2.0; // 2 Frames: zu kurz zum Prüfen
    let mut short = film.clone();
    short.from = 100.0;
    short.len = 8.0; // 8 Frames: prüfbar, Teilkopie
    let empty = Var::new(31, 0.0);
    let r = run(&[
        entry("film.mkv", &film),
        entry("tiny.mp4", &tiny),
        entry("short.mp4", &short),
        entry("empty.mp4", &empty),
    ]);
    assert!(r.groups.is_empty());
    let why = |p: &str| {
        r.unchecked
            .iter()
            .find(|u| u.path == p)
            .map(|u| u.reason.as_str())
    };
    assert_eq!(why("tiny.mp4"), Some("too_few_frames"));
    assert_eq!(why("empty.mp4"), Some("no_usable_frames"));
    assert!(
        r.relations
            .iter()
            .any(|x| x.kind == EdgeKind::Contained && x.query == "short.mp4")
    );
}

#[test]
fn unsupported_files_are_listed_as_unchecked_and_never_members() {
    let v = Var::new(32, 300.0);
    let a = entry("a.mkv", &v);
    let b = entry("b.mkv", &v);
    let mut u = entry("u.avi", &v);
    u.info.unsupported = Some("container".into());
    let r = run(&[a, u, b]);
    assert_eq!(r.groups.len(), 1);
    assert_eq!(paths(&r.groups[0]), vec!["a.mkv", "b.mkv"]);
    assert_eq!(r.unchecked[0].path, "u.avi");
    assert_eq!(r.unchecked[0].reason, "unsupported:container");
}

#[test]
fn logo_variant_is_a_relation_and_never_dispensable() {
    let base = Var::new(40, 600.0);
    let mut logo = base.clone();
    logo.noise = 24; // gleiche 24 Bits in jedem Frame: Einblendung
    logo.fixed = true;
    let mut clean = base.clone();
    clean.noise = 12; // Re-Encode-Rauschen
    clean.vseed = 3;
    let r = run(&[
        entry("o.mkv", &base),
        entry("logo.mkv", &logo),
        entry("clean.mkv", &clean),
    ]);
    assert_eq!(r.groups.len(), 1);
    assert_eq!(paths(&r.groups[0]), vec!["o.mkv", "clean.mkv"]);
    assert!(
        r.relations
            .iter()
            .any(|x| x.kind == EdgeKind::Altered && x.query.contains("logo")
                || x.kind == EdgeKind::Altered && x.target.contains("logo"))
    );
    assert!(group_of(&r, "logo.mkv").is_none());
}

#[test]
fn noise_exactly_at_the_median_limit_counts_as_clean() {
    let base = Var::new(41, 400.0);
    let mut n16 = base.clone();
    n16.noise = 16;
    n16.vseed = 8;
    let mut n17 = base.clone();
    n17.noise = 17;
    n17.vseed = 8;
    let r16 = run(&[entry("o.mkv", &base), entry("n.mkv", &n16)]);
    assert_eq!(r16.groups.len(), 1);
    let r17 = run(&[entry("o.mkv", &base), entry("n.mkv", &n17)]);
    assert!(r17.groups.is_empty());
}

// ---- Gruppengrößen ----

fn copies(n: usize, seed: u64) -> Vec<Entry> {
    (0..n)
        .map(|i| {
            let mut v = Var::new(seed, 240.0);
            v.noise = (i % 7) as u32;
            v.vseed = i as u64 + 1;
            entry(&format!("dir{}/film_{i:02}.mkv", i % 3), &v).res(1920 - 8 * i as u32, 1080)
        })
        .collect()
}

#[test]
fn groups_of_two_three_and_twenty_five() {
    for (n, warn) in [(2usize, false), (3, false), (25, true)] {
        let r = run(&copies(n, 50));
        assert_eq!(r.groups.len(), 1, "n={n}");
        let g = &r.groups[0];
        assert_eq!(g.members.len(), n, "n={n}");
        assert_eq!(g.members.iter().filter(|m| m.role == "keep").count(), 1);
        assert_eq!(g.members.iter().filter(|m| m.dispensable).count(), n - 1);
        assert_eq!(
            g.warnings.iter().any(|w| w.contains("Mitgliedern")),
            warn,
            "n={n}"
        );
        // höchste Auflösung bleibt
        assert!(g.suggested_keep.contains("film_00"));
    }
}

// ---- Spuren ----

fn pair_with_tracks(hi: Tracks, lo: Tracks) -> Report {
    let v = Var::new(60, 300.0);
    let mut lov = v.clone();
    lov.noise = 5;
    lov.vseed = 2;
    run(&[
        entry("hi_1080p.mkv", &v).tracks(hi),
        entry("lo_720p.mp4", &lov).res(1280, 720).tracks(lo),
    ])
}

#[test]
fn conflict_better_picture_but_fewer_tracks() {
    let r = pair_with_tracks(
        tr(vec![audio("aac", 2, "eng")], vec![]),
        tr(
            vec![audio("aac", 2, "eng"), audio("aac", 2, "fra")],
            vec![sub("deu", false, true)],
        ),
    );
    let g = &r.groups[0];
    assert_eq!(g.status, Status::Conflict);
    assert_eq!(g.suggested_keep, "hi_1080p.mkv");
    assert!(!member(g, "lo_720p.mp4").dispensable);
    assert_eq!(member(g, "lo_720p.mp4").role, "needs_decision");
    let n = &g.needs_decision[0];
    assert_eq!(n.path, "lo_720p.mp4");
    assert_eq!(n.only_here.audio, vec!["fra"]);
    assert_eq!(n.only_here.subtitle, vec!["deu:sdh"]);
    assert_eq!(n.reasons, vec!["tracks_missing_in_keep"]);
    assert_eq!(g.union_tracks.audio, vec!["eng", "fra"]);
    assert_eq!(g.union_tracks.subtitle, vec!["deu:sdh"]);
}

#[test]
fn dominance_version_with_all_tracks_and_better_picture() {
    let r = pair_with_tracks(
        tr(
            vec![audio("eac3", 6, "eng"), audio("aac", 2, "fra")],
            vec![sub("deu", false, false), sub("eng", false, false)],
        ),
        tr(vec![audio("aac", 2, "eng")], vec![sub("deu", false, false)]),
    );
    let g = &r.groups[0];
    assert_eq!(g.status, Status::Ok);
    assert!(member(g, "lo_720p.mp4").dispensable);
    assert!(g.needs_decision.is_empty());
}

#[test]
fn same_language_other_audio_quality_is_a_conflict_only_if_keep_is_worse() {
    // 1080p hat nur AAC 2.0, 720p AC-3 5.1 in derselben Sprache: Konflikt.
    let r = pair_with_tracks(
        tr(vec![audio("aac", 2, "eng")], vec![]),
        tr(vec![audio("ac3", 6, "eng")], vec![]),
    );
    let g = &r.groups[0];
    assert_eq!(g.status, Status::Conflict);
    assert_eq!(
        g.needs_decision[0].reasons,
        vec!["audio_quality_lower_in_keep"]
    );
    assert!(
        g.needs_decision[0].only_here.audio.is_empty(),
        "gleiche Sprache: nichts exklusiv"
    );
    // Umgekehrt: 1080p mit dem besseren Ton dominiert.
    let r = pair_with_tracks(
        tr(vec![audio("ac3", 6, "eng")], vec![]),
        tr(vec![audio("aac", 2, "eng")], vec![]),
    );
    assert_eq!(r.groups[0].status, Status::Ok);
    assert!(member(&r.groups[0], "lo_720p.mp4").dispensable);
}

#[test]
fn tracks_not_checked_is_never_dispensable() {
    // andere Fassung nicht gelesen
    let r = pair_with_tracks(eng_stereo(), Tracks::default());
    let g = &r.groups[0];
    assert_eq!(g.status, Status::TracksUnchecked);
    assert!(!member(g, "lo_720p.mp4").dispensable);
    assert!(!member(g, "lo_720p.mp4").tracks_checked);
    assert_eq!(g.needs_decision[0].reasons, vec!["tracks_unchecked"]);
    // behaltene Fassung nicht gelesen: nichts ist entbehrlich
    let r = pair_with_tracks(Tracks::default(), eng_stereo());
    let g = &r.groups[0];
    assert_eq!(g.suggested_keep, "hi_1080p.mkv");
    assert!(g.members.iter().all(|m| !m.dispensable));
    assert_eq!(g.status, Status::TracksUnchecked);
}

#[test]
fn forced_and_sdh_subtitles_are_separate_kinds() {
    let normal = tr(vec![audio("aac", 2, "eng")], vec![sub("deu", false, false)]);
    let forced = tr(vec![audio("aac", 2, "eng")], vec![sub("deu", true, false)]);
    let r = pair_with_tracks(normal.clone(), forced);
    assert_eq!(r.groups[0].status, Status::Conflict);
    assert_eq!(
        r.groups[0].needs_decision[0].only_here.subtitle,
        vec!["deu:forced"]
    );
    // normal + sdh deckt sdh, aber nicht forced
    let both = tr(
        vec![audio("aac", 2, "eng")],
        vec![
            sub("deu", false, false),
            sub("deu", false, true),
            sub("deu", true, false),
        ],
    );
    let sdh_only = tr(vec![audio("aac", 2, "eng")], vec![sub("deu", false, true)]);
    let r = pair_with_tracks(both, sdh_only);
    assert_eq!(r.groups[0].status, Status::Ok);
    let forced_only = tr(vec![audio("aac", 2, "eng")], vec![sub("de", true, false)]);
    let r = pair_with_tracks(normal, forced_only);
    assert_eq!(
        r.groups[0].status,
        Status::Conflict,
        "de und deu sind dieselbe Sprache"
    );
}

#[test]
fn commentary_track_is_its_own_kind() {
    let mut c = audio("aac", 2, "eng");
    c.commentary = true;
    let r = pair_with_tracks(
        tr(vec![audio("aac", 2, "eng")], vec![]),
        tr(vec![audio("aac", 2, "eng"), c], vec![]),
    );
    let g = &r.groups[0];
    assert_eq!(g.status, Status::Conflict);
    assert_eq!(g.needs_decision[0].only_here.audio, vec!["eng:commentary"]);
}

#[test]
fn unknown_language_tracks_are_never_matched() {
    let und = tr(vec![audio("aac", 2, "und")], vec![]);
    let r = pair_with_tracks(und.clone(), und);
    let g = &r.groups[0];
    assert_eq!(g.status, Status::Conflict);
    assert_eq!(
        g.needs_decision[0].reasons,
        vec!["unmatched_unknown_language"]
    );
    assert!(g.warnings.iter().any(|w| w.contains("ohne Sprache")));
    assert!(g.union_tracks.audio.iter().any(|a| a.starts_with("und")));
}

#[test]
fn equal_rank_prefers_more_languages_then_shorter_path() {
    let v = Var::new(61, 300.0);
    let a = entry("zz/long_name_a.mkv", &v).tracks(tr(vec![audio("aac", 2, "eng")], vec![]));
    let b = entry("b.mkv", &v).tracks(tr(
        vec![audio("aac", 2, "eng"), audio("aac", 2, "deu")],
        vec![],
    ));
    let r = run(&[a, b]);
    assert_eq!(r.groups[0].suggested_keep, "b.mkv");
    assert_eq!(r.groups[0].decided_by, "audio_languages");
    assert_eq!(r.groups[0].status, Status::Ok);
}

// ---- Reihenfolge und Threads ----

fn shuffled<T: Clone>(v: &[T], rng: &mut Rng) -> Vec<T> {
    let mut out = v.to_vec();
    for i in (1..out.len()).rev() {
        out.swap(i, rng.below(i as u64 + 1) as usize);
    }
    out
}

/// Bericht aus Dateien und Kanten in beliebiger Reihenfolge (Kanten werden umnummeriert).
fn run_permuted(entries: &[Entry], pairs: &[PairEdge], rng: &mut Rng) -> String {
    let perm = shuffled(&(0..entries.len()).collect::<Vec<_>>(), rng);
    let files: Vec<FileInfo> = perm.iter().map(|&i| entries[i].info.clone()).collect();
    let inv = |old: usize| perm.iter().position(|&p| p == old).unwrap();
    let pairs: Vec<PairEdge> = shuffled(pairs, rng)
        .into_iter()
        .map(|p| PairEdge {
            query: inv(p.query),
            target: inv(p.target),
            edge: p.edge,
        })
        .collect();
    serde_json::to_string(&analyze(&files, &pairs, &cfg())).unwrap()
}

#[test]
fn ties_and_input_order_do_not_change_the_result_also_across_threads() {
    // Fünf gleich gute Fassungen (Gleichstand in allem außer dem Pfad) plus eine fremde Datei.
    let v = Var::new(70, 240.0);
    let mut es: Vec<Entry> = ["x/b.mkv", "x/a.mkv", "y/c.mkv", "z.mkv", "x/aa.mkv"]
        .iter()
        .map(|p| entry(p, &v))
        .collect();
    es.push(entry("other.mkv", &Var::new(71, 240.0)));
    let pairs = all_pairs(&es);
    let reference = run_permuted(&es, &pairs, &mut Rng(1));
    assert!(
        reference.contains("\"suggested_keep\":\"z.mkv\""),
        "kürzester Pfad: {reference}"
    );
    let es = std::sync::Arc::new(es);
    let pairs = std::sync::Arc::new(pairs);
    let handles: Vec<_> = (0..4u64)
        .map(|t| {
            let (es, pairs) = (es.clone(), pairs.clone());
            std::thread::spawn(move || {
                let mut rng = Rng(100 + t);
                (0..25)
                    .map(|_| run_permuted(&es, &pairs, &mut rng))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    for h in handles {
        for out in h.join().unwrap() {
            assert_eq!(out, reference);
        }
    }
}

// ---- Zufallstests (Property-Stil, fester Startwert) ----

struct Truth {
    content: usize,
}

struct Scenario {
    entries: Vec<Entry>,
    truth: Vec<Truth>,
}

fn random_scenario(rng: &mut Rng, max_noise: u32) -> Scenario {
    let langs = ["eng", "deu", "fra", "und", "spa"];
    let n_content = 2 + rng.below(3) as usize;
    let mut entries = Vec::new();
    let mut truth = Vec::new();
    for c in 0..n_content {
        let len = 120.0 + rng.below(80) as f64;
        let seed = 1000 + rng.below(1_000_000);
        let variants = 1 + rng.below(4) as usize;
        for k in 0..variants {
            let mut v = Var::new(seed, len);
            v.noise = rng.below(u64::from(max_noise) + 1) as u32;
            v.vseed = rng.next();
            v.tempo = *rng.pick(&[1.0, 1.0, 25.0 / 23.976, 24.0 / 25.0]);
            v.phase = rng.below(100) as f64 / 100.0;
            if rng.below(3) == 0 {
                v.from = rng.below(4) as f64;
                v.len -= v.from;
            }
            if rng.below(8) == 0 {
                // Teilkopie
                v.from = 20.0;
                v.len = 50.0;
            }
            if c == 0 && rng.below(3) == 0 {
                // gemeinsamer Vorspann mit dem nächsten Inhalt
                v.shared = vec![(0.0, 25.0, 777)];
            }
            let mut e = entry(&format!("c{c}/v{k}_{}.mkv", rng.below(1000)), &v);
            let res = *rng.pick(&[(1920, 1080), (1280, 720), (854, 480)]);
            e = e.res(res.0, res.1);
            let na = rng.below(3) as usize;
            let audios = (0..na)
                .map(|_| {
                    audio(
                        rng.pick(&["aac", "ac3", "mp3"]),
                        *rng.pick(&[2u32, 6]),
                        rng.pick(&langs),
                    )
                })
                .collect();
            let ns = rng.below(3) as usize;
            let subs = (0..ns)
                .map(|_| sub(rng.pick(&langs), rng.below(4) == 0, rng.below(4) == 0))
                .collect();
            e.info.tracks = Tracks {
                checked: rng.below(10) != 0,
                audio: audios,
                subtitles: subs,
            };
            entries.push(e);
            truth.push(Truth { content: c });
        }
    }
    if rng.below(2) == 0 {
        // Eine zweite Datei mit dem Vorspann als Anfang eines anderen Films.
        let mut v = Var::new(5000 + rng.below(1000), 150.0);
        v.shared = vec![(0.0, 25.0, 777)];
        entries.push(entry("other/intro_film.mkv", &v));
        truth.push(Truth { content: 99 });
    }
    Scenario { entries, truth }
}

/// Wahrheit für `dispensable`: gleicher Inhalt wie die behaltene Fassung, Spuren geprüft und
/// enthalten (unabhängig vom Kern nachgerechnet, nur über Sprachen und Kennzeichen).
fn check_safety(s: &Scenario, r: &Report) -> usize {
    let idx = |p: &str| s.entries.iter().position(|e| e.info.path == p).unwrap();
    let keys = |e: &Entry| {
        let mut k = BTreeSet::new();
        for a in &e.info.tracks.audio {
            k.insert(format!(
                "a:{}:{}:{}",
                a.lang, a.commentary, a.visual_impaired
            ));
        }
        for t in &e.info.tracks.subtitles {
            k.insert(format!("s:{}:{}:{}", t.lang, t.forced, t.sdh));
        }
        k
    };
    let mut bad = 0;
    for g in &r.groups {
        let keep = idx(&g.suggested_keep);
        for m in &g.members {
            let i = idx(&m.path);
            if s.truth[i].content != s.truth[keep].content {
                bad += 1; // falsche Gruppe
                continue;
            }
            if !m.dispensable {
                continue;
            }
            let (e, k) = (&s.entries[i], &s.entries[keep]);
            let unknown = e
                .info
                .tracks
                .audio
                .iter()
                .any(|a| normalize_lang(&a.lang).is_none())
                || e.info
                    .tracks
                    .subtitles
                    .iter()
                    .any(|t| normalize_lang(&t.lang).is_none());
            let covered = keys(e).is_subset(&keys(k));
            if !e.info.tracks.checked || !k.info.tracks.checked || unknown || !covered {
                bad += 1; // entbehrlich trotz Spurregel
            }
        }
    }
    bad
}

#[test]
fn random_scenarios_are_order_independent_and_never_falsely_dispensable() {
    let mut rng = Rng(20261226);
    let (mut groups, mut dispensable) = (0, 0);
    for round in 0..40 {
        // Rauschen bis 14 Bit: unter der Median-Grenze (16) und weit unter der Trefferschwelle (31)
        let s = random_scenario(&mut rng, 14);
        let pairs = all_pairs(&s.entries);
        let files: Vec<FileInfo> = s.entries.iter().map(|e| e.info.clone()).collect();
        let r = analyze(&files, &pairs, &cfg());
        assert_eq!(check_safety(&s, &r), 0, "Runde {round}: {r:#?}");
        let reference = serde_json::to_string(&r).unwrap();
        for _ in 0..3 {
            assert_eq!(
                run_permuted(&s.entries, &pairs, &mut rng),
                reference,
                "Runde {round}"
            );
        }
        groups += r.groups.len();
        dispensable += r
            .groups
            .iter()
            .flat_map(|g| &g.members)
            .filter(|m| m.dispensable)
            .count();
    }
    // Das Netz fängt tatsächlich etwas (kein leerer Test).
    assert!(
        groups >= 20 && dispensable >= 10,
        "groups {groups}, dispensable {dispensable}"
    );
}

#[test]
fn random_scenarios_with_noise_up_to_forty_bits_stay_safe() {
    let mut rng = Rng(7);
    for round in 0..25 {
        let s = random_scenario(&mut rng, 40);
        let pairs = all_pairs(&s.entries);
        let files: Vec<FileInfo> = s.entries.iter().map(|e| e.info.clone()).collect();
        let r = analyze(&files, &pairs, &cfg());
        assert_eq!(check_safety(&s, &r), 0, "Runde {round}: {r:#?}");
    }
}

#[test]
fn language_normalization() {
    assert_eq!(normalize_lang("de").as_deref(), Some("deu"));
    assert_eq!(normalize_lang("GER").as_deref(), Some("deu"));
    assert_eq!(normalize_lang("eng").as_deref(), Some("eng"));
    assert_eq!(normalize_lang("pt-BR").as_deref(), Some("por"));
    for u in ["", "und", " UND ", "zxx"] {
        assert_eq!(normalize_lang(u), None);
    }
}

#[test]
fn dense_query_against_sparse_index_is_not_altered_by_the_time_gap() {
    // Jede 0,2 s ein neues Bild: der 1-s-Index trifft nur jeden fünften Anfrage-Frame genau.
    let mut v = Var::new(80, 400.0);
    v.hold = 0.2;
    let sparse = v.render();
    let mut dense_v = v.clone();
    dense_v.step = 0.2;
    let dense = dense_v.render();
    let segs = align(
        &dense,
        &sparse,
        MatchConfig::default(),
        AlignConfig::default(),
    )
    .unwrap();
    let edge = classify_pair(
        &PairInput {
            query: &dense,
            target: &sparse,
            query_duration: 400.0,
            target_duration: 400.0,
            segments: &segs,
        },
        &cfg(),
    );
    assert_eq!(edge.kind, EdgeKind::Full, "{edge:?}");
    assert_eq!(edge.median_distance, Some(0.0), "{edge:?}");
}
