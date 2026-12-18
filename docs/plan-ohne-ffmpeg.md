# Plan: `oxiframe` ohne ffmpeg/ffprobe zur Laufzeit (Weg B)

Stand: Konzept zu `main` @ bd6ee62. Umsetzung in kleinen Schritten (Abschnitt 6).

**Stand 2026-12-18: Schritte 0a, 1 bis 8 sind erledigt (hier beschrieben: Schritt 4; Schritt 5 und 6 siehe Abschnitt 2.4 und 6).** `src/ingest.rs` läuft einkernig über `oxiframe-video` (`FileSource`, `demux::open_with(u64::MAX)`, `hash_track_scaled` bzw. `hash_track_with_frames_scaled` mit Skalierung, `Mode::Full`); die CLI startet kein ffmpeg/ffprobe mehr (`grep Command::new src/` leer). `ingest::{Decode, Ingested, VideoRejected, RejectKind, reject_code}`, Exit-Code 3 bei `unsupported`, `catch_unwind` -> `decode:panic`, Zusammenfassung je Grund bei `index build`/`embed-index build`. `normalize_times` samt Tests lebt nur noch in `oxiframe-video`. Neuer Test `tests/cli_chain.rs` (Golden byte-gleich, Exit 3, ohne `PATH`). Schritte 7 und 8 (Tests und Skripte aufräumen, Doku) sind ebenfalls erledigt; offen bleibt nur der Bestandsscan (0b).

**Stand 2026-12-17: Entscheidung 1 (Abschnitt 8) ist getroffen: Variante B.** Der ffmpeg-Skalierer ist in `crates/oxiframe-video/src/scale.rs` bitgleich
nachgebaut (Schritt 3, umgesetzt; Einzelheiten in `docs/wasm-video.md` 3d). `--downsample N` und die Embedding-Skalierung (224×224)
liefern damit dieselben Bilder und Hashes wie die heutige CLI, wo die Kette das Video annimmt; wo nicht, lehnt sie benannt ab
(`unsupported:scale_<grund>`). Die Abschnitte 0, 1.2, 1.3, 2.1, 4, 5, 6 und 7 sind angepasst; Variante A bleibt als Vergleich stehen.

**Stand 2026-12-17 (nach 298ac96): Schritt 0a und Schritt 1 sind erledigt, ohne Änderung an `src/`. Schritt 2 (Bild-Schnittstelle) ist ebenfalls erledigt, siehe unten.**
- **0a Goldens:** `scripts/make-golden.sh` (nur Shell) erzeugt 28 Clips mit ffmpeg 8.1.2 (zusammen 1,56 MB, größter 125 KB, `-threads 1`,
  `bitexact`, `-map_metadata -1`; zwei Läufe liefern gleiche Bytes) nach `tests/golden/clips` (`.gitattributes`: `binary`).
  Aus der heutigen CLI (Release-Build von 298ac96, ruft ffmpeg) entstehen 69 Erwartungsdateien in `tests/golden/expected`: Originalgröße
  sph 1, 0,2 und 0 sowie `--downsample 64` und `224`. Die Kette (`oxiframe-video`, voll und `--skip`) trifft 66 davon **byteidentisch**,
  3 Clips lehnt sie benannt ab (`reject_hevc.ts`: `unsupported:codec`, `reject_444.mp4`: `unsupported:pix_fmt`, `reject_mpeg4.avi`:
  `unsupported:container`); **Abweichungen: 0**. `tests/golden.rs` prüft das ohne ffmpeg, dazu die Prüfsummen (`SHA256SUMS`); neue Stufe `golden`
  in `scripts/run-tests.sh` (auch in `quick`). Abweichung vom Entwurf in 3.3: `h264_crop.mkv` (Matroska `PixelCrop*`) lässt sich mit ffmpeg allein
  nicht erzeugen; stattdessen `h264_sps_crop.mkv` (SPS-Beschnitt 160×90); der Container-Beschnitt bleibt in `tests/video_geometry.rs`.
  Zeile 22 (`reject_h264.ts`) ist ersetzt durch `h264_b3.ts`, `h264_b3.m2ts`, `h264_mbaff.ts` (laufen, Etappe 6) und `reject_hevc.ts`.
- **1 Dev-Crate:** `crates/oxiframe-ffmpeg-ref` (`publish = false`, Workspace-Mitglied, nur `[dev-dependencies]` des Wurzelcrates) enthält die Kopie
  von `src/ingest.rs` und `hash_video`. Zyklenfrei, weil es nur von `oxiframe-core` und `image` abhängt und `Sampling` selbst definiert
  (`oxiframe_ffmpeg_ref::ingest::Sampling`). `oxiframe-ffmpeg-ref hash [--seconds-per-hash S] [--downsample N] <video>` liefert für alle 69 Fälle
  dieselben Bytes wie die alte CLI (`tests/ffmpeg_ref_golden.rs`; zusätzlich Skriptlauf `make-golden.sh --expected` mit dem Programm: `diff -r` leer;
  Fehlerfall gleiche Meldung und Exit 1). Die zehn Tests `tests/video_*.rs` (die acht aus 3.1 sowie `video_scale.rs` und `video_h264_ts.rs`) rufen
  `oxiframe_ffmpeg_ref::hash_video` auf; `src/ingest.rs` und `src/hash.rs` sind unverändert (die Kopie ist zeitweise doppelt vorhanden).

**Entscheidung (vorgegeben):** Die CLI `oxiframe` startet nie mehr `ffmpeg` oder `ffprobe`, auch nicht als Rückfall.
Frames, Zeiten und Bildrate kommen nur noch aus `crates/oxiframe-video`. Was die Kette mit `unsupported:<grund>` ablehnt,
lässt sich nicht hashen; die CLI endet dann mit einer klaren Meldung (Grund, Datei). ffmpeg bleibt ein reines Test- und
Entwicklungswerkzeug: Testclips erzeugen und Referenzwerte berechnen, nie im Produkt.

Kennzeichnung: **[gelesen]** = aus Code oder Doku belegt, **[Annahme]** = nicht geprüft, **[Empfehlung]** = Vorschlag.

---

## 0. Kurzfassung

1. Die Kette kann fast alles, was die CLI braucht. Sie hat dieselbe Bildauswahl, dieselbe Bildrate, dieselben Zeiten
   (`normalize_times` ist kopiert) und dieselbe Geometrie. Es fehlen fünf Dinge:
   - **Skalierung** (`--downsample`, Embeddings auf 224×224);
   - eine **öffentliche, stabile Bild-Schnittstelle**: `hash_track_with_frames` gibt es, sie ist aber `#[doc(hidden)]`;
   - **Parallelität**;
   - eine **Datei-Quelle außerhalb von Unix**;
   - die Aufhebung der **256-MiB-Grenze für PS/TS**. Nativ reicht `demux::open_with(src, u64::MAX)`.
2. Für `hash` ohne `--downsample` bleiben die Hashes und Zeiten **bitgleich**. Das ist gemessen: die Kette ist
   Zeichen für Zeichen gleich der heutigen CLI. Vorhandene PDQ-Indizes bleiben deshalb gültig.
3. Embeddings und `--downsample` bleiben **bitgleich** (Variante B, umgesetzt): `scale.rs` baut ffmpegs Lanczos-Skalierer auf YUV
   (ein Schritt nach RGB24, in Ganzzahlen, ohne libm) nach. Alte PDQ-Indizes mit `--downsample`, Embedding-Caches und
   Embedding-Indizes bleiben gültig, soweit die Kette das Video annimmt. Eine Versionierung ist deshalb nicht nötig
   (Abschnitt 1.3). Benannt abgelehnt wird nur: der Zweischritt-Pfad von ffmpeg (Faktor ab etwa 42) bei anderer Farbe als BT.601
   mit begrenztem Bereich, Zielgrößen außerhalb 5…16384 und wenige Kleinstfälle (`docs/wasm-video.md` 3d).
4. Parallelität: Die CLI teilt die Datei intern in `--part`-Teile auf mehrere Threads. Die Teilergebnisse werden nach
   `frame` sortiert. Lehnt ein Teil ab, werden alle Teilergebnisse verworfen und es folgt ein **einkerniger Voll-Lauf**
   (Rust, nicht ffmpeg); dessen Ergebnis oder Fehler gilt. Die Teile sind seit Etappe 5c bitgleich gemessen.
   Gemessen sind 3,1- bis 3,5-fach mit 4 Threads (in WASM).
5. Tests: Die Vergleiche „Kette gegen CLI“ würden nach der Umstellung zur Tautologie. Deshalb wandert der heutige
   ffmpeg-Pfad (`src/ingest.rs`) unverändert in ein **reines Dev-Crate `crates/oxiframe-ffmpeg-ref`**. Die Tests
   vergleichen dann gegen diese Referenz, ffmpeg dient dort nur als Werkzeug. Zusätzlich kommen **eingecheckte
   Golden-Dateien** (kleine Clips und die JSON-Ausgabe der alten CLI). Sie entstehen **vor** der Umstellung und brauchen
   kein ffmpeg.
6. Der größte Verlust für typische Bestände ist **H.264 in MPEG-TS/M2TS**: DVB-Mitschnitte in HD, Blu-ray-`.m2ts`
   und AVCHD-`.mts` werden heute als `codec` abgelehnt. Dazu kommen:
   - echte DVB-/DVD-Ströme mit Unregelmäßigkeiten;
   - NTSC-DVDs mit Soft-Telecine;
   - VC-1, AVI/MPEG-4 ASP, AV1/VP9.

   Diese Fälle werden **nicht** jetzt umgesetzt. Empfohlen ist aber, den eigenen Bestand vor der Umstellung mit
   `oxiframe-video` zu scannen (Schritt 0b).

---

## 1. Was die alte Kette kann und die Videokette (noch) nicht

### 1.1 Aufrufer von `src/ingest.rs` [gelesen]

| Aufrufer | nutzt | Skalierung |
|---|---|---|
| `src/hash.rs::hash_video` | `frame_rate`, `for_each_frame` | `Sampling.downsample` aus `--downsample N` (global, N×N; Standard keine) |
| `src/embed.rs::embed_video` | `frame_rate`, `for_each_frame` | immer `Some((224, 224))` („Stauchen“, ffmpeg `scale=224:224:flags=lanczos`) |
| `src/eval.rs::cached_hash` | über `hash_video` | Cache-Schlüssel `seconds_per_hash` + `downsample` (`<corpus>/pdq/<clip>.json`) |
| `src/eval.rs` Embeddings | über `cached_embed_video` | 224×224 |
| `src/main.rs` | `Sampling` für hash/compare/index/eval | `--downsample` |
| `src/embindex.rs` | keine direkte Nutzung | – |

`frame_rate(path)` brauchen nur `hash.rs` und `embed.rs`, um sie an `for_each_frame` weiterzugeben. Außerhalb davon ruft
niemand sie auf. Es gibt **keinen** Grund, sie öffentlich zu behalten.

### 1.2 Vergleich Merkmal für Merkmal

| Merkmal | alte Kette (ffmpeg) | Videokette | Folge, Vorschlag |
|---|---|---|---|
| Bildauswahl `N = trunc(sph·Rate)`, jedes N-te ausgegebene Bild | `select='not(mod(n,N))'`, `-fps_mode passthrough` | gleich (`pipeline.rs`, Rang nach PTS) | keine |
| Bildrate | ffprobe `avg_frame_rate`, bei `avg > 2·r` `r_frame_rate` | `pipeline::frame_rate(&Track)` aus den Demuxer-Werten, dieselbe Regel | `ingest::frame_rate(path)` entfällt. Wer sie braucht, nimmt `Stats::frame_rate`, oder die Funktion `pipeline::frame_rate` wird `pub` (nötig für keinen heutigen Aufrufer). Ausnahme: ffprobe **schätzt** `r_frame_rate` bei MP4 mit mehreren `stts`-Einträgen; nicht nachbaubar, die Kette lehnt den unsicheren Fall mit `frame_rate_unreliable` ab |
| Zeiten | `-stats_enc_pre` (PTS·tb), `normalize_times`, Rückfall auf `Frame/Rate` bei (a) ffmpeg ohne Option, (b) unlesbaren Zeiten (NOPTS), (c) mehr als 10 % Reparaturen | PTS·tb aus der Pakettabelle (`time_shift` wie ffmpegs Startzeitabzug), **dieselbe** `normalize_times`, Rückfall (c) als `Stats::time_warning` | (a) und (b) gibt es nicht mehr: Container haben PTS, PS/TS ohne PTS werden abgelehnt (`pes_timestamps`). Gleiche oder fallende PTS: ffmpeg nahm `best_effort_timestamp` (DTS), die Kette lehnt mit `pts_not_monotonic` ab. **Die CLI muss `time_warning` wie bisher als `Warnung: …` auf stderr ausgeben.** `normalize_times` lebt künftig nur noch in `oxiframe-video` (die Kopie in `ingest.rs` und ihre Tests ziehen um) |
| Startzeit / `seconds` | Frame 0 = 0 s | gleich; Startversatz MKV/MP4/PS/TS nachgebaut (`tests/video_start_time.rs`); MKV-HEVC mit Bildern vor dem ersten IRAP: `start_time` | keine |
| Audio, Untertitel, Anhänge | `-map 0:v:0` | erster Videostrom, Rest ignoriert (Abschnitt 9 in `plan-weitere-formate.md`) | gleich. Offen: MP4 mit Cover-`trak` vor dem Video (nicht getestet) |
| Mehrere Videoströme | erster Videostrom | erster Videostrom; ist er nicht unterstützt, folgt eine Ablehnung (kein Wechsel auf Strom 2) | gleich gewählt, nur strenger |
| Drehung (Display Matrix, SEI) und Beschnitt (`clap`, `PixelCrop`, SPS, Containergröße) | ffmpeg wendet automatisch an, **vor** `scale` | angewendet nach der RGB-Wandlung (Pixelumordnung), bitgleich; abgelehnt: ungerade Größen mit Drehung, 90 Grad bei 4:2:2, Drehung im allgemeinen swscale-Pfad (10 Bit 4:2:0, also **HEVC Main10 hochkant**), nicht rechtwinklige Matrizen | Skalierung (1.3) muss **nach** Beschnitt und Drehung kommen, wie bei ffmpeg |
| Skalierung `Sampling.downsample` | `scale=W:H:flags=lanczos` auf YUV, ein swscale-Schritt nach RGB24 | **umgesetzt (Variante B)**: `scale.rs` (`ScalePlan`, `YuvToRgb::convert_scaled`) rechnet beliebige Zielgrößen bitgleich, Beschnitt und Drehung vorher auf den YUV-Ebenen; Optionen über `hash_video_scaled` u. a. (Abschnitt 2.1), `oxiframe-video --downsample N` | Abschnitt 1.3 |
| RGB-Bild je gewähltem Frame | PPM-Strom | `hash_track_with_frames(src, &track, &options, sink)` mit `FrameSink = dyn FnMut(n, w, h, &[u8])`, aber `#[doc(hidden)]`, nur mit Track | öffentlich machen, Abschnitt 2.1 |
| Dateigröße PS/TS | beliebig | `demux::open` begrenzt auf 256 MiB (`pes::MAX_SCAN`, wegen des WASM-Fuels) | nativ `demux::open_with(src, u64::MAX)`; Index nicht nötig |
| Fehlerhafte Ströme | ffmpeg verdeckt Fehler und liefert weiter Bilder | jeder Decoderfehler bricht ab (`decode:`), TS-CC-Sprung `invalid:` | **Verhaltensänderung**: beschädigte Dateien (häufig bei Mitschnitten) sind nicht mehr hashbar |
| Parallelität | ffmpeg-Decoder mit Threads | einkernig; Teile (`Options::part`) bitgleich zusammensetzbar | Abschnitt 2.4 |
| Plattform | überall, wo ffmpeg läuft | `FileSource` nur `cfg(unix)` (`read_at` über `FileExt`) | Windows: `seek_read` (S); sonst baut die CLI dort nicht |
| Prozessorabhängigkeit | `-cpuflags 0` (C-Pfad), aber Ergebnis von der ffmpeg-Version abhängig | in der Binärdatei festgelegt, deterministisch | Vorteil: Hashes hängen nicht mehr an der installierten ffmpeg-Version |
| Kleinste Bildgröße | `hash_image` lehnt Kanten < 5 ab | `check_dims` lehnt mit `size` ab | gleich (nur der Fehlertext wechselt) |
| PDQ | `oxiframe_core::pdq::hash_rgb24` | dieselbe Funktion | bitgleich |

### 1.3 Skalierung: `--downsample` und Embeddings

**Entscheidung: Variante B, umgesetzt (2026-12-17).** Die Tabelle der Varianten und die Begründung für A darunter sind der Stand vor der
Entscheidung. Ergebnis von B: die Gültigkeitstabelle am Ende dieses Abschnitts (jetzt mit Spalte „nach B“).

**Heute:** Ein einziger swscale-Schritt YUV → RGB24 mit Lanczos skaliert. Das ist bitgleich zu Metas skalierten
Referenzen, bis auf vereinzelte Frames mit 2 Bit Abweichung (`docs/technik.md` 2). Embeddings nehmen denselben Weg
auf 224×224 (`embed.rs`: „Skalieren übernimmt ffmpeg … Stauchen“).

**Varianten:**

| Variante | Inhalt | Aufwand | Folgen |
|---|---|---|---|
| **A. eigener Lanczos auf RGB** [Empfehlung] | neues Modul `oxiframe-video/src/resize.rs`: RGB24 → RGB24, separierbar, Lanczos-3, Koeffizienten aus `swscale::init_filter` (bereits deterministisch, ohne libm), Festkomma (14 Bit), Rundung festgelegt; angewendet auf das fertige Bild nach Beschnitt und Drehung | S–M (2–3 Tage inkl. Tests) | `--downsample`-Hashes weichen um einige Bit von den alten ab (Größe **messen**: Schritt 6); Embeddings minimal anders (Kosinus alt/neu erwartet ≥ 0,99, **messen**) |
| B. ffmpeg-Skalierer bitgleich nachbauen | `swscale.rs` erweitern um Luma-Horizontal-/Vertikalfilter, Chroma in beiden Richtungen, `yuv2rgb24_X_c` mit skaliertem Luma; Beschnitt und Drehung dann **auf YUV vor** dem Skalieren (heute auf RGB danach); 10 Bit, 4:2:2 | M–L (1–2 Wochen), Risiko mittel (ffmpeg 8.x wählt je Größe andere Pfade, z. B. zweistufige Filter `_2_c`, nicht nachgebaut) | alte `--downsample`-Hashes, Meta-128-Referenzen und Embeddings bleiben (fast) gleich |
| C. `--downsample` streichen, Embeddings nach A | Option entfernen | S | Bruch der CLI; Meta-128-Test entfällt |

Begründung für A: PDQ wird standardmäßig ohne Skalierung gerechnet, `--downsample` ist eine Nischenoption.
SigLIP braucht keine Bitgleichheit (Schwelle 0,90 auf den Kosinus; der HF-Prozessor rechnet ohnehin bikubisch mit PIL,
die alte Kette war also auch nur eine Näherung). B kann später als eigene Etappe folgen, falls Meta-Kompatibilität mit
Skalierung gebraucht wird.

**Gültigkeit gespeicherter Daten nach der Umstellung:**

| Datenbestand | gültig? | Maßnahme [Empfehlung] |
|---|---|---|
| PDQ-Index (`index build`), ohne `--downsample` | ja, bitgleich für alle Dateien, die die Kette annimmt | keine. Dateien, die die Kette jetzt ablehnt, bleiben als Einträge im alten Index; ein Neuaufbau überspringt sie (`übersprungen: …`) |
| PDQ-Index mit `--downsample` | **nach B gültig**, bitgleich für alle Dateien, die die Kette annimmt (Skalierer gemessen, `docs/wasm-video.md` 3d). Dateien mit abgelehntem Skalierer (`scale_*`) bleiben als Einträge im alten Index; ein Neuaufbau überspringt sie | keine (bei Variante A wäre „neu bauen“ nötig gewesen) |
| Embedding-Cache (`*.emb`, Schlüssel: Pfad, Größe, mtime, Modell, Schritt) | **nach B gültig** (224×224 läuft immer im direkten Pfad, nie im Zweischritt: die Quelle müsste über 9400 Pixel breit sein) | keine; kein `FRONTEND` im Schlüssel nötig |
| Embedding-Index (`OXIEMB01`, Kopf mit Flags u64, Bit 0 = PTS-Zeit) | **nach B gültig**, die Bilder sind bitgleich | kein neues Flag, keine Warnung (bei Variante A wäre Bit 1 „Bilder aus der Rust-Kette“ nötig gewesen) |
| `eval`-Hash-Cache (`pdq/<clip>.json`) | Werte gleich, aber ein Cache aus der ffmpeg-Zeit verdeckt Ablehnungen (auch die der Skalierung) | Feld `frontend: u32` (serde `default` = 0); nur `frontend == 1` gilt als Treffer (unverändert nötig, wegen der Ablehnungen) |
| Embedding-Cache im `eval` | wie oben | wie oben |

---

## 2. API-Entwurf

### 2.1 Öffentliche Schnittstelle in `oxiframe-video` (nur ergänzen, WASM-Verhalten unverändert)

- `pipeline::hash_track_with_frames`: `#[doc(hidden)]` entfernen und als stabile Schnittstelle dokumentieren
  (Name bleibt, Aufrufer in den Tests gibt es schon). `FrameSink` bekommt `(number, width, height, rgb)` **nach**
  Beschnitt und Drehung, vor PDQ. Das ist schon heute so.
- `pipeline::frame_rate(&Track) -> Option<f64>` wird `pub` (für Meldungen und Tests; die CLI braucht sie nicht zwingend).
- `demux::open_with` ist schon `pub`; die CLI ruft es mit `u64::MAX`.
- `source::FileSource` portabel machen: `cfg(unix)` mit `FileExt::read_at`, `cfg(windows)` mit `FileExt::seek_read`. Das
  Programm `oxiframe-video` bleibt `cfg(unix)` oder wird mit portabel.
- **Umgesetzt (Variante B):** Modul `scale` (statt `resize`): `ScalePlan::new(src, vsub, dst, &YuvToRgb)` (Filter einmal je Größenpaar) und
  `YuvToRgb::convert_scaled(&plan, depth, y, u, v, rgb)`. Die Skalierung steckt **nicht** in `Options` (sonst bräche jede Struktur
  `Options { .. }` in Tests und WASM), sondern in ergänzenden Funktionen mit Parameter `scale: Option<(u32, u32)>`:
  `hash_video_scaled`, `hash_track_scaled`, `hash_track_with_frames_scaled` (der `FrameSink` bekommt das skalierte RGB24-Bild),
  `hash_video_indexed_scaled`. `None` oder die Größe des Bildes nach Beschnitt und Drehung: unverändert. Die Programmoption heißt
  `oxiframe-video --downsample N`. Beschnitt und Drehung wirken vorher auf den YUV-Ebenen (`Transform::apply_plane`).
- **Umgesetzt (Schritt 2):** `hash_track_with_frames` und `hash_track_with_frames_scaled` sind ohne `#[doc(hidden)]` öffentlich und mit Vertrag dokumentiert (Aufrufzeitpunkt, aufsteigende Nummern, Fehlerverhalten, Panic-Freiheit, Modus, `part`; plus Doc-Test auf `h264_b3.mp4`). Die Signatur reicht für die CLI: `Report.frames` liefert je Bild `frame`, `seconds`, `hash`, `quality` (`FrameHash`), `Report.stats` liefert `time_warning`, `every`, `frame_rate`, `output_frames`, `packets`, der `FrameSink` die RGB-Bilder. Es war keine Erweiterung nötig. `pipeline::frame_rate(&Track) -> Option<f64>` ist `pub` und dokumentiert (dieselbe Rate wie für `every`). `FileSource` gibt es auch mit `cfg(windows)` (`seek_read` in der Schleife wie `read_at`; **nicht gebaut und nicht getestet**, kein Windows-Target installiert); das Programm `oxiframe-video` ist `cfg(any(unix, windows))`.
- `Track`, `EsMap` und `hevc::Scan` müssen `Send + Sync` sein. Laut Felddefinition sind sie reine Daten
  (`Vec`, `Arc`, `&'static str`). Das wird mit einer Zusicherung zur Übersetzungszeit belegt:
  `const _: fn() = || { fn f<T: Send + Sync>() {} f::<Track>(); };`. **Umgesetzt (Schritt 2):** in `lib.rs` für 19 Typen: `Track`, `Sample`, `Codec`, `pes::EsMap`, `pes::Scan`, `hevc::Scan`, `Options`, `Mode`, `Stats`, `Report`, `FrameHash`, `VideoError`, `ScalePlan`, `YuvToRgb`, `GeneralPlan`, `Crop`, `Transform`, `SliceSource`, `FileSource`. Alle sind `Send + Sync`, es war nichts zu ändern. Nicht `Sync` (und je Lauf lokal, kein Problem): `CountingSource` (`Cell`) und `pes::MappedSource` (`RefCell`, entsteht in `hash_track_inner` je Lauf); `dyn ByteSource` trägt kein `Send`/`Sync`, daher je Thread eine eigene `FileSource`.
- Nicht geändert werden `api.rs` (JSON), `hash_video`, die Teile-Logik und `index.rs`. Das WASM-Modul liefert
  dieselben Bytes.

Kein Abbruch-Mechanismus in `FrameSink`: Ein laufender Teil läuft zu Ende (1/(4·Threads) des Films). Das reicht und
lässt die Pipeline unberührt.

### 2.2 `src/ingest.rs` neu (Dateiname und Grundform bleiben, ffmpeg-Code geht ins Dev-Crate)

```rust
pub struct Sampling { pub seconds_per_hash: f64, pub downsample: Option<(u32, u32)> }   // unverändert
pub struct Decode { pub threads: usize }                    // neu; 1 = einkernig
pub struct Frame { pub number: u64, pub image: RgbImage }   // unverändert

/// Ergebnis eines Laufs: Zeit je gelieferten Frame (Reihenfolge der Aufrufe), Hashes in Originalgröße
/// (aus der Kette, für den schnellen Pfad ohne Skalierung), Zähler.
pub struct Ingested { pub times: Vec<f64>, pub hashes: Vec<FrameHash>, pub stats: oxiframe_video::Stats }

/// Ruft `on_frame` je gewähltem Frame in aufsteigender Nummer auf (bei `downsample` skaliert).
/// `on_frame = None`: nur Hashes (schnell, keine RGB-Kopie).
pub fn for_each_frame(path: &Path, sampling: Sampling, decode: Decode,
                      on_frame: Option<&mut dyn FnMut(Frame)>) -> Result<Ingested>;
```

- **`hash.rs`**: ohne `downsample` direkt `Ingested::hashes` (dieselbe PDQ-Funktion, bitgleich, keine Bildkopie). Mit
  `downsample` geht es über `on_frame`, dort `hash_image` auf das skalierte Bild, die Zeiten aus `times`.
  `hash_video(path, sampling)` bleibt als Kurzform mit `Decode::default()`. Neu kommt `hash_video_with(path, sampling, decode)`.
- **`embed.rs`**: `on_frame` mit `downsample = Some((224,224))`, Stapel zu 16 wie heute.
- **Reihenfolge**: Bei Teilen kommen die Bilder je Teil aufsteigend; die Teile werden in Teilnummer-Reihenfolge
  ausgeliefert (siehe 2.4). `on_frame` sieht also immer aufsteigende Nummern, wie heute.
- **`frame_rate(path)`, `parse_frame_rate`, `parse_times`, `StatsFile`, `run_ffmpeg`, `read_ppm`** fallen aus `src/` weg
  und ziehen ins Dev-Crate (Abschnitt 3.2). `normalize_times` kommt aus `oxiframe_video::pipeline`.
- **`eval`** ruft mit `Decode { threads: 1 }` auf, weil es selbst `-j` Clips parallel hasht (keine Überbuchung).
- **CLI-Option** [Empfehlung]: global `--threads N` (Standard siehe 2.4), auch über die Umgebungsvariable `OXIFRAME_THREADS`.

### 2.3 Fehlerabbildung

- `VideoError` → eigener Fehlertyp `ingest::VideoRejected { path, kind, reason, detail }` (implementiert
  `std::error::Error`), eingepackt in `anyhow`. Text:
  - `unsupported`: `Video nicht unterstützt: <datei>: unsupported:<grund> (<detail>)`;
  - `invalid`: `Video defekt oder abgeschnitten: <datei>: invalid:…`;
  - `decode`: `Dekodierfehler: <datei>: decode:…`;
  - `io`: `Lesefehler: <datei>: io:…`.

  Der Grund steht wörtlich im Text, damit man danach suchen und zählen kann.
- Panik in Decoder oder Demuxer: `std::panic::catch_unwind` je Lauf bzw. je Thread (wie im Programm
  `oxiframe-video`) → `decode:panic`. Ein Absturz der ganzen CLI ist damit ausgeschlossen.
- Exit-Codes [Empfehlung]:
  - 0 = Erfolg;
  - 1 = sonstiger Fehler (wie heute);
  - 2 = Aufruf (clap);
  - **3 = Video nicht unterstützt** (`unsupported`, per `downcast_ref` auf `VideoRejected` in `main`).

  Bei mehreren Videos (`index build`, `embed-index build`) bleibt es wie heute: `übersprungen: <meldung>`, am Ende
  Exit 1, wenn eines fehlte. Neu ist eine Zusammenfassung je Grund auf stderr (`3× unsupported:codec`).
- Die Zeit-Warnung (`Stats::time_warning`) erscheint einmal auf stderr: `Warnung: … Zeit = Frame/Bildrate (<datei>)`.
  Das ist derselbe Wortlaut wie heute.

### 2.4 Parallelität

**Ablauf je Video** [Empfehlung]:
1. `FileSource::open`, dann `demux::open_with(&src, u64::MAX)`. Das liest die Pakettabelle **einmal**; bei PS/TS ist
   es der Durchlauf.
2. Ist `threads == 1` oder der Film kurz (z. B. < 600 Pakete): einkerniger Voll-Lauf
   `hash_track_with_frames(src, &track, Options{mode: Full, part: None})`.
3. Sonst gilt `K = 4·threads` Teile (gemessen: mehr Teile als Threads gleichen die ungleiche Teilgröße aus). Es laufen
   `std::thread::scope` mit `threads` Arbeitern, jeder mit **eigener** `FileSource` (`ByteSource` ist nicht `Sync`,
   `pread` teilt sich die Datei), gemeinsamem `&Track` und einem `AtomicU32`-Zähler für den nächsten Teil.
   - Modus je Teil: **`SkipNonRef`** (40 % weniger Arbeit, gemessen; Teile sind ohnehin rangbasiert). Bitgleichheit ist
     über die Prüfungen gesichert; die 726-Dateien-Prüfung lief für Voll und `--skip` (`docs/wasm-video.md` 3).
   - Ergebnis je Teil: `(k, Report, Bilder)`. Hashes sind klein. RGB-Bilder (nur mit `on_frame`) gehen über einen
     **beschränkten Kanal** (`sync_channel(2·threads)`) an den Hauptthread. Der gibt sie in Teil-Reihenfolge weiter
     und puffert spätere Teile nur bis zur Kanalgrenze; Arbeiter blockieren, bis ihr Teil dran ist. Den Speicher
     begrenzt die Kanalgröße.
   - Zusammensetzen: `frames` aller Teile hintereinander nach `k`, dann prüfen (aufsteigend, keine Dopplung, nicht
     leer). Die Zeiten rechnet jeder Teil aus **allen** geplanten PTS (`frame_times` über `planned_pts`), sie sind also
     über die Teile hinweg gleich.
4. **Ablehnung oder Fehler in einem Teil:** Das gemeinsame Flag `failed` wird gesetzt, keine neuen Teile mehr starten,
   alle Teilergebnisse werden verworfen. Danach folgt **ein einkerniger Voll-Lauf**. Sein Ergebnis oder Fehler gilt.
   - Damit sind Ablehnungen abgedeckt, die es nur bei Teilen oder Überspringen gibt: `pts_poc_mismatch`,
     `skip_field_pictures` (PAFF), `decode: x von y gewählten Bildern ausgegeben`, `no_leading_idr`.
   - Die meisten Ablehnungen kommen schon beim Öffnen (Demux, Formatprüfung) und sind dann billig.
   - Nur ein Fehler tief im Strom kostet doppelt; das ist akzeptabel.
   - Ausnahme: `io:` wird nicht wiederholt.
   - In `--stats`/`RUST_LOG`-Ausgabe sichtbar machen, wann zurückgefallen wurde.

**Geprüft in Schritt 2 (`crates/oxiframe-video/tests/parallel_parts.rs`, 6 Tests):** K Teile (4 und 16, auch K = 1) laufen in `std::thread::scope`, je Thread mit eigener `FileSource` und gemeinsamem `&Track`, im Modus `SkipNonRef`. Die nach Teil geordnet zusammengesetzten Hashes und alle RGB-Bilder sind bytegleich zum einkernigen Voll-Lauf (`h264_b3.mp4`, `h264_b3.ts`, `mpeg2.ts`, `hevc_main.mp4`, `h264_b3.mp4` skaliert auf 128×128); auch der Voll-Lauf in `SkipNonRef` ohne Teile ist gleich. Bei K = 4 ergeben `h264_b3.mp4`/`.ts` 3 nicht leere Teile (15 Hashes), `mpeg2.ts` 4 (10 Hashes), `hevc_main.mp4` nur 1 (ein IDR, trotzdem gleich); bei K = 16 bleiben es 3 nicht leere Teile, die leeren Teile sind `Ok` mit leerer Liste. Zähler (`every`, `frame_rate`, `packets`, `time_warning`) sind in allen Teilen gleich dem Voll-Lauf. Offen für Schritt 5: Rückfall, Kanal, Messung von Wanduhr/Speicher.

**Umgesetzt in Schritt 5 (erledigt):** `ingest::Decode { threads, cap_large_frames, min_packets }` ist wirksam (`src/ingest.rs`, Modul `parts`). Ablauf wie oben: einmal öffnen, einkernig bei `threads == 1` oder unter 600 Paketen, sonst `4 × threads` Teile in `SkipNonRef` auf `std::thread::scope`-Arbeitern mit eigener `FileSource`. Abweichungen und Ergänzungen:
- **Kanal je Teil statt eines gemeinsamen Kanals:** Mit Bildern hat jeder Teil einen eigenen `sync_channel(2)`; der Hauptthread liest die Kanäle in Teilnummer-Reihenfolge. Das ist deadlockfrei (der Teil, den der Hauptthread gerade liest, blockiert nie auf etwas anderes), und ein Fenster von `2 × threads` Teilen vor dem gerade gelesenen begrenzt den Speicher (Bilder im Umlauf höchstens etwa `4 × threads`).
- **Rückfall bei `on_frame`:** Hat `on_frame` schon Bilder bekommen, wenn ein Teil scheitert, liefert der einkernige Voll-Lauf nur die noch nicht gelieferten Bilder und prüft die gelieferten gegen eine Prüfsumme je Bild (Nummer, Größe, Bytes); jede Abweichung ergibt `decode:parts_mismatch`, nie doppelte oder andere Bilder. So braucht es weder Pufferung aller Bilder noch einen Fehler bei jedem späten Teilscheitern.
- Lesefehler (`io:`) in einem Teil werden nicht wiederholt. Panik je Arbeiter wird gefangen (`decode:panic` im Teil, dann Rückfall). Der Rückfall zeigt sich mit `OXIFRAME_VERBOSE=1` auf stderr.
- CLI: `--threads N` / `OXIFRAME_THREADS` (clap, Option hat Vorrang, 0 und Ungültiges Exit 2); Standard `min(Kerne, 8)`, über 1920×1080 (Container-Bildgröße) höchstens 4. `eval` und die Bibliotheksfunktionen `hash_video`, `embed_video` bleiben einkernig (`Decode::default()`); `embed_video_with`, `cached_embed_video_with`, `hash_video_with` nehmen `Decode`.
- Test: `tests/cli_threads.rs` (Golden mit 1, 2, 4, 8 Threads byte-gleich, Rückfall bei Ablehnung, `pts_poc_mismatch`-Clip, Bilder 64/128 mit 1 bis 8 Threads gleich, Option/Umgebung), dazu Einheitstests in `src/ingest.rs` (Threadwahl, eingeschleuster Teilfehler mit Bildern). Die Untergrenze senkt die versteckte Umgebungsvariable `OXIFRAME_MIN_PACKETS_FOR_PARTS`.
- Messung: `docs/technik.md` (Abschnitt 1, „Parallele Teile und Messung“): `tears60.mov` 17,7 s → 2,5 s (4 Threads) bzw. 1,9 s (6), ffmpeg-Referenz 2,1 s; `bbb30.mp4` 18,0 s → 4,2 s bzw. 3,5 s, ffmpeg 3,1 s. HEVC: Mehr-CPU je Teil sichtbar, auf dem kurzen Test-Clip nicht störend.

**Standard-Threadzahl** [Empfehlung]: `min(available_parallelism, 8)`. Der Speicher wurde je Instanz in WASM
gemessen: 37 MiB bei 720p, 118 MiB bei 1080p, also bei 8 Threads und 1080p etwa 1 GiB. Bei 4K-HEVC kommt etwa das
Vierfache je Thread hinzu [Annahme, nicht gemessen]. Bei Bildern über 1920×1080 wird deshalb auf 4 Threads begrenzt,
außer `--threads` ist gesetzt.

**Aufwand und Risiko:** Aufwand M (3–4 Tage mit Tests). Das Risiko ist gering bis mittel:
- Die Teile-Logik und ihre Bitgleichheit sind gemessen (tears, bbb, alle 8 Läufe in 5c, dazu die Teiltests in allen
  `tests/video_*.rs`).
- Neu sind nur Thread-Verwaltung, Reihenfolge und Rückfall.
- Bei HEVC liest jeder Teil `hevc::scan` erneut, also alle Slice-Köpfe des Stroms. Das ist ein Mehraufwand je Teil
  und muss gemessen werden; falls nötig, wird der `Scan` geteilt (`Arc`, Pipeline-Änderung, eigener Schritt).
- Filme mit nur einem IDR ergeben einen einzigen Teil, laufen also einkernig. Das ist korrekt, nur langsam.

**Erwartung Wanduhr:** Einkernig ist die Kette laut Nutzermessung auf `tears60.mov` etwa 4-mal langsamer als
ffmpeg mit Threads. Mit Überspringen (Faktor 0,6) und 4 Threads (Effizienz 78–87 %) ist sie etwa gleich schnell
[Rechnung]. Nativ gemessen werden muss das in Schritt 5.

**Speicher bei einem 2-Stunden-Film:**
- Pakettabelle: 24 Byte je Paket, bei 180 000 Paketen etwa 4 MB.
- PS/TS: 40 Byte je PES.
- Hashes: unter 1 MB.
- Embedding-Vektoren: 3 KB je Frame, bei 1 fps also etwa 22 MB.
- RGB-Bilder fließen nur durch, keiner hält den ganzen Film.

---

## 3. Test- und Referenzstrategie ohne ffmpeg als Laufzeit-Referenz

### 3.1 Bestand: Wer ruft heute ffmpeg auf oder vergleicht gegen die ffmpeg-CLI [gelesen]

| Test | heute | nach der Umstellung |
|---|---|---|
| `tests/video_pipeline.rs`, `video_geometry.rs`, `video_swscale.rs`, `video_hevc.rs`, `video_mkv_mpeg2.rs`, `video_mpeg2.rs`, `video_mpeg_ps_ts.rs`, `video_start_time.rs` | erzeugen Clips per ffmpeg, vergleichen `oxiframe::hash::hash_video` (= ffmpeg-Pfad) mit der Kette | **Tautologie**. Die Funktion `cli()` in jedem Test ersetzen durch `oxiframe_ffmpeg_ref::hash_video(path, sph)` (alter Code, Dev-Crate). Dazu kommt eine Prüfung: CLI-Pfad mit `threads` 1 und 4 gleich Kette einkernig. Überspringen ohne ffmpeg bleibt |
| `tests/time_base.rs` | ffmpeg-Clips, `hash_video` und Alignment; Fälle `wrap.ts`/`fwd.ts`/`back.ts` (H.264 in TS), `raw.h264` (ohne Container), `bf.avi` (AVI) | diese fünf Fälle werden **abgelehnt** (`codec`, `container`). Der Test wird geteilt: unterstützte Fälle (`base`, `drop1`, `mixed`, `speed`, `jump.mkv`, `offset.mkv`) unverändert; die anderen erwarten den benannten Grund. Prüfen, ob `mixed.mp4` (25p+50p) jetzt `frame_rate_unreliable` ergibt [nicht geprüft] |
| `tests/reference.rs` (Meta, nur mit `THREATEXCHANGE_DIR`) | `hash_video` auf Metas Beispielvideos, Originalgröße und 128×128 | Originalgröße: Erwartung unverändert. Neu: Ablehnungen auflisten und für angenommene Videos weiter auf Bitgleichheit prüfen. Welche Beispielvideos die Kette annimmt, ist **nicht geprüft** (z. B. `test-padded-dimensions`). 128×128: Toleranz nach Messung neu setzen (Variante A) |
| `tests/hash_frames.rs::cli_hash_image_equals_pdqhash_on_real_frames` | ffmpeg liefert RGB-Frames für den PDQ-Port-Vergleich | darf bleiben (Werkzeug). Besser: Frames über `hash_track_with_frames`, dann ohne ffmpeg |
| `tests/embed.rs`, `tests/embed_index.rs` | Doku sagt „braucht ffmpeg“ | ffmpeg-Hinweis streichen; Schwellen gleich |
| `tests/eval_smoke.rs` | verlangt `ffmpeg`/`ffprobe` | Bedingung streichen (nur `testdata/`-Clips nötig) |
| `tests/query_sampling.rs` | verlangt `ffmpeg` | Bedingung streichen |
| `tests/align_long.rs` | kein ffmpeg | – |
| `crates/oxiframe-video/tests/*.rs` (17 Dateien) | ffmpeg/ffprobe als **Werkzeug**: Clips erzeugen, Rohbilder oder ffprobe-Werte als Referenz | unverändert erlaubt (kein CLI-Bezug) |
| `scripts/run-tests.sh` | Stufen `video`/`model`/`calib` verlangen ffmpeg; `video` ruft die CLI | ffmpeg nur noch verlangen, wenn `testdata/`-Clips fehlen (`ensure_videos`). Neue Stufe `golden` (läuft auch in `quick`). `prereq`-Meldung anpassen |
| `scripts/make-corpus.sh`, `run-eval.sh`, `hevc-clips.sh` | ffmpeg erzeugt Korpus und Clips | bleibt (Werkzeug). `make-corpus.sh` erzeugt x264-yuv420p-MP4, von der Kette unterstützt; Varianten mit Tempo oder VFR auf `frame_rate_unreliable` prüfen [nicht geprüft] |

### 3.2 Dev-Crate `crates/oxiframe-ffmpeg-ref` (ffmpeg nur als Werkzeug)

- Workspace-Mitglied mit `publish = false`, **nur** als `[dev-dependencies]` im Wurzelcrate eingebunden. Die
  Release-Binärdatei `oxiframe` hängt nicht daran.
- Inhalt: der heutige `src/ingest.rs` unverändert (`frame_rate`, `for_each_frame`, `normalize_times`, PPM-Leser,
  Einheitentests), dazu `hash_video(path, Sampling) -> Vec<FrameHash>` (heutiges `src/hash.rs::hash_video`).
- Binärprogramm `oxiframe-ffmpeg-ref hash [--seconds-per-hash S] [--downsample N] <video>`: gibt Byte für Byte
  dieselbe Ausgabe wie das heutige `oxiframe hash`. Damit lassen sich Goldens neu erzeugen und echte Filme gegen
  die neue CLI vergleichen, auch nach der Umstellung.
- Abnahme: Für alle Golden-Clips liefert `oxiframe-ffmpeg-ref` dieselben Bytes wie die alte CLI (beweist, dass der
  Umzug nichts ändert).

### 3.3 Golden-Dateien (JETZT erzeugen, vor jeder Änderung an `src/`)

**Ort:** `tests/golden/`. Nicht `testdata/`, denn das ist per `.gitignore` ausgeschlossen. `.gitattributes`:
`tests/golden/clips/* binary`.

**Inhalt:**
- `tests/golden/clips/<name>`: die Clips;
- `tests/golden/SHA256SUMS`;
- `tests/golden/expected/<name>.sph<S>.json`: Ausgabe der **alten** CLI `oxiframe hash --seconds-per-hash S`,
  erzeugt mit dem Build von bd6ee62 und ffmpeg 8.1.2;
- `tests/golden/expected/<name>.reject`: erwarteter Ablehnungsgrund, wo die Kette ablehnt (die alte CLI lieferte
  dort Hashes; diese werden informativ als `.ffmpeg.json` mit abgelegt);
- `tests/golden/README.md`: Herkunft, ffmpeg-Version, Erzeugung.

**Skript:** `scripts/make-golden.sh`, nur Shell. Es erzeugt die Clips aus `lavfi`-Quellen (`testsrc2`, `mandelbrot`)
und hält sie möglichst reproduzierbar:
- Einstellungen: `-threads 1`, `-fflags +bitexact`, `-flags:v +bitexact`, `-map_metadata -1`, feste `-x264-params`
  bzw. `-x265-params`;
- prüft die Größenlimits;
- schreibt die Goldens mit `oxiframe-ffmpeg-ref` (oder vor Schritt 1 mit der alten `oxiframe`).

Andere ffmpeg- oder x264-Versionen erzeugen andere Bytes. Deshalb sind die **eingecheckten** Clips maßgeblich. Das
Skript dokumentiert nur ihre Herkunft; bei abweichender SHA-256 meldet es das und überschreibt nichts ohne `--force`.

**Größenlimit** [Empfehlung]: je Clip höchstens 150 KB, alle zusammen höchstens 2,5 MB. Die Auflösung liegt zwischen
64 und 352 px. Die Dauer ist 2–4 s, außer bei Zeitfällen. Große Filme kommen nicht ins Repository.

**Clipliste** (Vorschlag, je etwa 20–150 KB; sph 1 und 0,2, bei sehr kurzen Clips auch 0):

| # | Clip | Inhalt | deckt ab |
|---|---|---|---|
| 1 | `h264_b3.mp4` | 176×144 25p, x264, B-Pyramide, `-g 25` | Grundfall, B-Frames |
| 2 | `h264_b3.mkv` | wie 1 in Matroska | MKV |
| 3 | `h264_edit.mp4` | 1 per `-ss 1.3 -c copy` geschnitten | Edit-List mit verworfenen Paketen |
| 4 | `h264_ntsc.mp4` | 30000/1001 | NTSC-Rate, Zeiten |
| 5 | `h264_vfr.mkv` | VFR (Zeitbasis 1/1000, `setts`) | Zeiten aus PTS |
| 6 | `h264_jump.mkv` | Zeitsprung +3600 s in der Mitte | `normalize_times`-Reparatur |
| 7 | `h264_offset.mkv` | Startversatz 5,2 s, Audio vorher | Startzeit, Audio |
| 8 | `h264_rot90.mp4` | Display Matrix 90 Grad | Drehung |
| 9 | `h264_crop.mkv` | `PixelCrop*` | Container-Beschnitt |
| 10 | `h264_odd.mp4` | 175×143 | allgemeiner swscale-Pfad (ungerade Höhe/Breite) |
| 11 | `h264_hi10.mkv` | 10 Bit 4:2:0 | allgemeiner Pfad 10 Bit |
| 12 | `h264_422.mkv` | 4:2:2 8 Bit | 4:2:2 |
| 13 | `h264_gray.mp4` | Grau | 4:0:0 |
| 14 | `h264_mbaff.mp4` | `+ildct+ilme` | Interlaced |
| 15 | `h264_full709.mp4` | Full Range, BT.709 | Farbe |
| 16 | `hevc_main.mp4` | x265 8 Bit | HEVC |
| 17 | `hevc_main10.mkv` | x265 10 Bit | HEVC 10 Bit |
| 18 | `mpeg2_422.mxf` | 352×288 MPEG-2 4:2:2 (kleines XDCAM-Abbild) | MXF |
| 19 | `mpeg2.vob` | 352×288 25p, mehrere Bilder je PES | PS |
| 20 | `mpeg2.ts` / `mpeg2.m2ts` | wie 19 | TS, M2TS |
| 21 | `mpeg2.mkv` | wie 19 | MKV MPEG-2 |
| 22 | `reject_h264.ts` | H.264 in TS | läuft jetzt (Etappe 6); der Fall wird HEVC in TS, Ablehnung `codec` |
| 23 | `reject_444.mp4` | x264 4:4:4 | Ablehnung `pix_fmt` |
| 24 | `reject_mpeg4.avi` | MPEG-4 ASP in AVI | Ablehnung `container` |

Zusätzlich ein `--downsample 64`-Golden aus der alten CLI. Nach Variante B gilt es als **hartes** Golden (bitgleich, nicht nur
Information); ein eigener Selbst-Golden für den Skalierer ist nicht nötig, weil `crates/oxiframe-video/tests/scale_bitexact.rs` und
`tests/video_scale.rs` gegen ffmpeg messen.

**Test `tests/golden.rs`** (läuft in `cargo test`, ohne ffmpeg): je Clip und `sph` gilt
`serde_json::to_string(hash_video_with(clip, sph, threads ∈ {1, 4}))` == Golden (Text, Byte für Byte). Für
Ablehnungsclips ist der Fehler `VideoRejected` mit genau dem Grund erwartet.

**Regression an echten Filmen (außerhalb des Repos):** `scripts/compare-films.sh <ordner>` schreibt mit
`oxiframe-ffmpeg-ref hash` einmal Referenz-JSON neben die Filme (oder in einen Ordner nach Wahl). Danach vergleicht
es per `cmp` mit der neuen `oxiframe hash --threads 1` und `--threads N`. Kandidaten:
- `tears60.mov`;
- Big Buck Bunny, Sintel, Tears of Steel;
- XDCAM-Clips aus dem Messordner.

### 3.4 Meta-Referenz (`tests/reference.rs`)

- Daten liegen nicht im Repository (ThreatExchange-Checkout über `THREATEXCHANGE_DIR`). Hier ist es **nicht**
  vorhanden, also nicht geprüft.
- Vor der Umstellung einmal laufen lassen und die Ausgabe (je Video identische Frames, größte Distanz) in
  `tests/golden/README.md` festhalten.
- Danach: Originalgröße weiter bitgleich, außer `test-padded-dimensions` mit höchstens 4 Bit. Abgelehnte Videos
  werden mit Grund ausgegeben; der Test schlägt nicht fehl, wenn die Liste der Ablehnungen der dokumentierten
  entspricht. 128×128 mit Variante B: derselbe Abstand wie die alte CLI (bis auf vereinzelte Frames mit 2 Bit), Toleranz unverändert.

---

## 4. Was vorher mit ffmpeg ging und danach abgelehnt wird

Quelle: Ablehnungsgründe im Code (`unsupported("…")`), `docs/wasm-video.md` 3/3b/10.2/11, `docs/plan-weitere-formate.md` 5–11.
Relevanz für typische Spielfilm-Bestände (MKV/MP4/MXF/TS/VOB mit H.264/HEVC/MPEG-2) ist eingeschätzt, nicht gemessen.

| Fall | Grund (`unsupported:`) | Relevanz Filme | Was nötig wäre | Aufwand |
|---|---|---|---|---|
| **H.264 (und HEVC) in MPEG-TS/M2TS**: DVB-HD-Mitschnitte, Blu-ray `.m2ts`, AVCHD `.mts` | **H.264: erledigt (Etappe 6, 2026-12-17)**, HEVC: `codec` | mittel (nur HEVC offen) | H.264: Annex-B-Einheiten, PES-Zeiten, Bildrate aus den Zeiten (`h264es.rs`, `docs/wasm-video.md` 10.5); offen: HEVC im TS, PAFF in getrennten PES | HEVC: M |
| Echte DVB-Mitschnitte (MPEG-2 und später H.264) mit PTS-Sprüngen, PMT-Wechsel, CC-Fehlern, verschlüsselten Teilen | `irregular_timestamps`, `ts_pmt_change`, `ts_discontinuity`, `invalid:` (CC), `ts_scrambled`, `ts_programs` | **hoch** bei Mitschnitten | ffmpegs Verhalten bei Diskontinuitäten (`wrap_correction`, Verwerfen) nachbauen; schwer belegbar | M–L |
| Beschädigte Ströme (Übertragungsfehler) | `decode:` | mittel | „verdecken wie ffmpeg“ ist nicht bitgleich machbar; höchstens eine gekennzeichnete Näherung | – |
| NTSC-DVD mit Soft-Telecine (RFF, 24000/1001) | `irregular_timestamps` | mittel (US-DVDs) | Zeitlogik für `repeat_first_field` und 24000/1001-Raster | M |
| MPEG-2-Halbbild-Bilder in PS/TS | `mpeg2_field_pictures` | gering–mittel | Zeitverteilung auf Halbbild-Paare belegen | M |
| VC-1 (ältere Blu-rays, WMV) | `codec` | gering–mittel | Decoder (kein reifes Rust-Crate bekannt) | XL |
| MPEG-4 ASP (XviD/DivX) in AVI, auch in MKV/MP4 | `container` bzw. `codec` | mittel bei alten Sammlungen | AVI-Demux (S–M) + MPEG-4-Part-2-Decoder mit ffmpeg-IDCT-Wahl, Quarterpel, GMC, packed B-Frames | L |
| AV1 (neue Web-Rips, MKV/MP4/WebM) | `codec` | mittel, steigend | `rav1d` (Port von dav1d; ffmpeg nutzt libdav1d), ohne Assembler prüfen | L |
| VP9 / VP8 (WebM) | `codec` | gering–mittel | VP9-Crate-Reife offen | M–L |
| H.264 4:4:4, 9/12/14 Bit, Grau 10 Bit | `pix_fmt`, `bit_depth` | gering (Bildschirmaufnahmen, x264 verlustfrei) | Decoder fehlt in `rust_h264` | L |
| ProRes, DNxHD, MJPEG | `codec` | gering (Schnittformate) | Decoder | je L |
| MP4 mit VFR, bei dem ffprobe `r_frame_rate` schätzt | `frame_rate_unreliable` | gering (Handy, Bildschirm) | Nachbau der ffprobe-Schätzung (nicht belegbar) | M, unsicher |
| HEVC Main10 mit Drehung (iPhone HDR hochkant), ungerade Größen mit Drehung, 90 Grad bei 4:2:2 | `rotation`, `odd_size` | gering bei Filmen | Drehung im allgemeinen swscale-Pfad (YUV vor dem Filter) | M |
| HEVC Mehrschicht (MV-HEVC, Dolby Vision mit Enhancement-Layer im selben Strom), CTB 16, über 4096×2304 (8K) | `hevc_layers`, `hevc_decoder`, `size` | gering–mittel (UHD-Remuxe mit DV) [Annahme] | Basisschicht wählen wie ffmpeg; Decoder-Erweiterung | M–L |
| PAFF/Feldbilder im Überspring- oder Teile-Modus | `skip_field_pictures`, `pts_poc_mismatch` | mittel | **kein Verlust**: die CLI fällt auf den einkernigen Voll-Lauf zurück (2.4) | – |
| Edit-Lists mit mehreren Abschnitten, fragmentiertes MP4 | `edit_list`, `fragmented_mp4` | gering–mittel | `moof`/`trun`/`tfdt`; Edit-List-Semantik von `mov_fix_index` | je M |
| Matroska: Lacing, zlib/bzlib/lzo, ohne `DefaultDuration`, Ordered Chapters | `lacing`, `content_encoding`, `no_default_duration` | gering | Demux-Erweiterungen | je S–M |
| Rohe Elementarströme (`.h264`, `.hevc`) | `container` | gering | Annex-B-Demux + Zeitlogik | S–M |
| MPEG-1 (VCD), MPEG-1-Systemstrom | `codec`, `ps_mpeg1_system` | gering | Decoder kann MPEG-1? (nicht geprüft) | M |
| Farbmatrizen YCgCo/GBR | `color_matrix` | sehr gering | Tabelle | S |

**Einschätzung:** MKV und MP4 mit H.264/HEVC (8/10 Bit, 4:2:0), MXF-XDCAM sowie PAL-DVD und DVB-SD mit sauberem
MPEG-2 sind abgedeckt. Die häufigsten Lücken in einem Filmbestand dürften H.264-TS/M2TS, reale Mitschnitte mit Fehlern,
NTSC-DVDs, VC-1-Remuxe und alte AVI/XviD-Rips sein. Wie häufig sie wirklich sind, zeigt nur ein Scan des Bestands
(Schritt 0b).

**Reihenfolge für spätere Etappen** [Empfehlung, nicht jetzt]:
1. H.264 in TS/M2TS (größter Nutzen; PES-Gerüst vorhanden);
2. NTSC-Soft-Telecine im PS;
3. AVI-Demux + MPEG-4 ASP;
4. AV1 nach Bestand;
5. VC-1 nur bei nachgewiesenem Bedarf.

---

## 5. Folgen für die CLI-Bedienung

- `--downsample N` bleibt (Variante B): gleiche Hashes wie bisher, wo die Kette das Video annimmt. Abgelehnt wird
  mit `unsupported:scale_<grund>` (Zweischritt bei Farbe ungleich BT.601 begrenzt, Größen außerhalb 5…16384, Kleinstfälle).
- Neue Option `--threads N`.
- README: ffmpeg/ffprobe sind nicht mehr Voraussetzung. Eine unterstützte Formatliste und der Verweis auf die
  Ablehnungsgründe kommen dazu.
- `oxiframe-video` (Programm) bleibt als Diagnosewerkzeug (`--stats`, `index`).

---

## 6. Umsetzungsplan (je Schritt ein Sonnet-Agent, klein, einzeln prüfbar)

Jeder Schritt endet mit grünen Prüfungen:
- `cargo fmt --check`;
- `cargo clippy --all-targets -- -D warnings`;
- `cargo test --release`.

Für die Tests gilt `CARGO_TARGET_DIR=/work/ahornblatt-target`, `CARGO_BUILD_JOBS=2`. Die WASM-Crates bleiben
unverändert, und `cargo build --release -p oxiframe-video-wasm --target wasm32-unknown-unknown` baut. Kein Python.

| Schritt | Inhalt | hängt ab von | Abnahme |
|---|---|---|---|
| **0a Goldens erfassen** (erledigt) | `scripts/make-golden.sh`, `tests/golden/` (Clips, `SHA256SUMS`, `expected/*.json` aus der **alten** CLI), `tests/golden.rs` zunächst gegen die alte `hash_video` | – | Test grün mit der alten CLI; Clips ≤ 150 KB, gesamt ≤ 2,5 MB; Skript nur Shell; ffmpeg-Version im README des Ordners; keine Änderung an `src/` |
| **0b Bestandsscan** (optional, empfohlen) | `scripts/scan-formats.sh <ordner>`: ruft `oxiframe-video --stats` je Datei und zählt Gründe (Histogramm, Shell/awk) | – | Liste „Grund → Anzahl, Beispiel“; keine Dateinamen ins Repo |
| **1 Dev-Crate ffmpeg-Referenz** (erledigt) | `crates/oxiframe-ffmpeg-ref` (lib + bin, `publish = false`) mit dem heutigen `ingest.rs` + `hash_video`; Wurzel-`[dev-dependencies]`; `cli()` in den 8 `tests/video_*.rs` darauf umstellen | 0a | `oxiframe-ffmpeg-ref hash` == Goldens (Bytes); alle Tests grün mit derselben Zahl Vergleiche; `src/` unverändert |
| **2 Bild-Schnittstelle der Kette** (erledigt) | `hash_track_with_frames` öffentlich und dokumentiert; `pipeline::frame_rate` `pub`; `FileSource` portabel; `Send + Sync`-Zusicherung für `Track` | – | oxiframe-video-Tests grün; WASM baut; Ausgabe des WASM-Moduls auf einem Clip unverändert (`scripts/wasmrun --ref`) |
| **3 Skalierer** (umgesetzt, Variante B) | `oxiframe-video/src/scale.rs` (ffmpegs Lanczos auf YUV bitgleich, Zweischritt, 8/10 Bit, 4:2:0/4:2:2) + `hash_*_scaled` + `oxiframe-video --downsample N`; Einheitentests (gleiche Größe = allgemeiner Pfad, konstantes Bild bleibt konstant, 1×1 ohne Panik, zu große Ziele abgelehnt, Filter gleich glibc-`sin`); `crates/oxiframe-video/tests/scale_bitexact.rs` (Rohebenen gegen ffmpeg), `tests/video_scale.rs` (Clips gegen die CLI) | – | Tests grün; keine neue externe Abhängigkeit; Ergebnis: `docs/wasm-video.md` 3d |
| **4 Umstellung `ingest.rs` (einkernig)** (erledigt) | `ingest.rs` auf die Kette (`open_with(u64::MAX)`, `hash_track_with_frames`, Skalierung, `VideoRejected`, Zeit-Warnung, `catch_unwind`); `hash.rs`/`embed.rs` anpassen; `oxiframe-video` wird normale Abhängigkeit; `normalize_times`-Tests ziehen in die Kette | 1, 2, 3 | Golden-Test byte-gleich (threads 1); `tests/video_*` grün gegen die ffmpeg-Referenz; `grep -rn 'Command::new' src/` ohne ffmpeg/ffprobe; `Cargo.toml` ohne neue externe Crates; Exit-Code 3 für einen Ablehnungsclip (Integrationstest über `CARGO_BIN_EXE_oxiframe`) |
| **5 Parallele Teile** (erledigt) | `Decode{threads}`, `--threads`, Arbeiter mit eigener `FileSource`, Kanal, Rückfall auf den Voll-Lauf; `eval` mit `threads: 1` | 4 | Goldens byte-gleich mit threads 1, 2, 4, 8; Test mit einem `pts_poc_mismatch`-Clip (B-Frames, `PTS = DTS` nach `-c copy`, vgl. `crates/oxiframe-video/tests/pts_poc.rs`): Ergebnis gleich dem einkernigen; Messung Wanduhr/CPU/RSS auf tears60.mov und bbb (threads 1/4) in `docs/technik.md` |
| **6 Embeddings und Versionierung** (erledigt, Kurzergebnis unten) | `embed.rs` auf den neuen Skalierer; Cache-Schlüssel mit `FRONTEND`; `embindex` Flag Bit 1 und Warnung, `merge`-Regel; `eval`-`HashCache.frontend` | 4 | Einheitentests für Flag, Cache-Schlüssel und eval-Cache; mit Modell: `tests/embed*.rs` und Stufe `model` grün mit unveränderten Schwellen; Messung Kosinus alt (ffmpeg-ref + gleiches Modell) gegen neu auf `orig.mp4` dokumentiert; `--downsample 128`-Abstand alt/neu auf den Goldens dokumentiert |
| **7 Tests und Skripte aufräumen** (erledigt, Kurzergebnis unten) | `time_base.rs` teilen (Ablehnungen erwarten); `eval_smoke`, `query_sampling`, `embed*` ohne ffmpeg-Bedingung; `reference.rs` (Ablehnungen melden, Toleranz 128×128); `run-tests.sh` (ffmpeg nur für fehlende Clips, Stufe `golden`); `scripts/compare-films.sh` | 4–6 | `scripts/run-tests.sh quick video` grün **ohne** ffmpeg im `PATH`, wenn `testdata/` gefüllt ist; mit ffmpeg zusätzlich alle Referenztests grün |
| **8 Doku** (erledigt) | siehe Liste unten | 4–7 | Keine Aussage „braucht ffmpeg zur Laufzeit“ mehr; Ablehnungsliste verlinkt |

**Ergebnis Schritt 6 (erledigt):** Mit Variante B gemessen statt angenommen (`tests/embed_input_equal.rs`): Die 224x224-RGB-Eingabebilder der Embeddings (`ingest::for_each_frame`, `downsample Some((224, 224))`) sind für 28 Clips (25 Golden-Clips mit jedem Frame, dazu `bbb30.mp4`, `tears60.mkv`, `tears60.mov` mit 2 s Abstand; zusammen 1835 Frames) Byte für Byte, in Frame-Nummern und in den Zeiten (f64 bitgleich) gleich der ffmpeg-Referenz. Drei Clips lehnt die Kette ab (`unsupported:pix_fmt`, `unsupported:codec`, `unsupported:container`) und der Test zählt sie als Ablehnung; ein `unsupported:scale_*` trat bei 224x224 nicht auf. Mit dem Modell sind die Vektoren alt gegen neu bitgleich (`testdata/orig.mp4`, 4 Frames; Kosinus 0,9999988 wie der Vektor gegen sich selbst, f32-Rundung der Normierung). Daher kein Flag im `OXIEMB01`-Index und kein `FRONTEND` im `.emb`-Cache-Schlüssel. Nur der `eval`-Hash-Cache (`HashCache.frontend`, `FRONTEND = 1`) gilt nur bei gleichem Stand; ältere Einträge werden neu berechnet. `eval` überspringt abgelehnte Clips mit Grund im Bericht (auch bei der Qualitätsberechnung für die Embeddings).

**Dokumentation, die angepasst werden muss** (nur Liste):
- `README.md`: Installation (ffmpeg-Satz entfernen), „So funktioniert es“ (Mermaid `ffmpeg: Frames`), „Stand“ (Engpass ffmpeg), Formatliste, `--threads`.
- `docs/technik.md`: 1 (Optionen `--threads`, `--downsample`), 2 (Meta-Kompatibilität: wie erreicht, `-cpuflags 0` historisch), 3 (Zeitbasis: Quelle PTS aus Demux statt `-stats_enc_pre`, entfallene Rückfälle), 7/8 (Skalierer, Versionsflag), 10 (Tests ohne ffmpeg, Goldens), 13 (Aufbau der Quelldateien), 14 (Stand).
- `docs/wasm-video.md`: Kopf („Zeichen für Zeichen wie `oxiframe hash` (CLI mit ffmpeg)“ → wie die ffmpeg-Referenz `oxiframe-ffmpeg-ref`), 1 (Kopie von `normalize_times` ist jetzt die einzige), 7 (Testbefehle), 10.3 (CLI braucht keinen Index).
- `docs/wasm-kern.md`: ffmpeg-Erwähnungen (5 Stellen) prüfen.
- `docs/plan-weitere-formate.md`: Hinweis, dass Ablehnungen jetzt auch die CLI betreffen; Reihenfolge aus Abschnitt 4.
- `docs/kalibrierung.md`: Hinweis auf neue Embedding-Werte (Schwellen ggf. neu kalibrieren).
- `Work.md`: Roadmap.
- Seite `docs/praesentation/index.html` (31 Stellen mit „ffmpeg“, u. a. Ablaufbild und WASM-Abschnitt).
- Präsentations-Deck (falls getrennt gepflegt): Ablaufbild „ffmpeg → Frames“, Folie Formate und Tempo.

---

## 7. Risiken

1. **Formatverlust im echten Bestand** (Abschnitt 4), vor allem H.264-TS/M2TS und Mitschnitte. Gegenmittel: Bestandsscan (0b) vor der Umstellung, Ablehnungen nach Grund zählen.
2. **Tempo**: Einkernig etwa 4-mal langsamer. Mit Teilen und Überspringen ist etwa Gleichstand erwartet (Rechnung). Bei HEVC und 4K bleibt die Kette langsamer (HEVC-Decoder 2,3- bis 2,9-mal langsamer als ffmpeg C, gemessen einkernig). Der Speicher wächst je Thread (etwa 120 MiB bei 1080p).
3. **Strenge**: Decoderfehler brechen ab, wo ffmpeg weiterlief. Für Mitschnitte mit Übertragungsfehlern ist das ein spürbarer Unterschied.
4. **Embeddings**: bleiben mit Variante B bitgleich, keine Verschiebung der Schwellen, keine Indexflags (Schritt 6 entfällt bis auf die Umstellung `embed.rs` auf die Kette).
5. **Meta-Kompatibilität mit Skalierung** bleibt wie heute („bis auf 2 Bit“); `tests/reference.rs` braucht `THREATEXCHANGE_DIR` und wurde hier nicht ausgeführt (Variable nicht gesetzt).
6. **Tautologische Tests**, wenn Schritt 1 vergessen wird. Deshalb muss die Reihenfolge 0a → 1 → 4 eingehalten werden.
7. **Goldens und ffmpeg-Version**: Die eingecheckten Clips sind maßgeblich. Ein Neuerzeugen mit anderer ffmpeg-Version erzeugt andere Clips und verlangt neue Goldens; das geht nur über `oxiframe-ffmpeg-ref`, also mit ffmpeg.
8. **HEVC-Teile** lesen den Strom je Teil neu (`hevc::scan`). Das ist eventuell spürbar; Messung in Schritt 5.

## 8. Offene Entscheidungen für den Nutzer (mit Empfehlung)

1. **`--downsample` und Embedding-Skalierung:**
   - A: eigener Lanczos, Hashes mit Skalierung ändern sich um wenige Bit;
   - B: ffmpeg-Skalierer bitgleich nachbauen, 1–2 Wochen;
   - C: `--downsample` streichen.

   **Entschieden: B** (2026-12-17), umgesetzt in Schritt 3.
2. **Alte Embedding-Indizes:** nur warnen (Flag fehlt) oder Abfragen verweigern, bis neu gebaut ist. **Empfehlung: warnen.** Caches werden automatisch ungültig.
3. **Standard-Threads:** `min(Kerne, 8)`, bei über 1080p höchstens 4, mit Überspringen und Rückfall. Oder vorsichtiger einkernig als Standard. **Empfehlung: parallel als Standard.**
4. **Zeitpunkt der Umstellung:** sofort (H.264-TS/M2TS ist dann nicht hashbar) oder erst nach dem Bestandsscan (0b) und gegebenenfalls nach der Etappe „H.264 in TS“. **Empfehlung:** 0a, 0b und 1 sofort; die Umstellung (4) erst, wenn der Scan keine große Lücke zeigt oder die Lücke ausdrücklich akzeptiert ist.
5. **Nächste Formatetappe** nach der Umstellung, abhängig vom Bestand. **Empfehlung:** H.264 in TS/M2TS.

## 9. Nicht geprüft

- Ob Metas Beispielvideos (`THREATEXCHANGE_DIR`) von der Kette angenommen werden; ob die Korpus-Varianten aus `make-corpus.sh` mit `frame_rate_unreliable` abgelehnt werden (`mixed.mp4` in `tests/time_base.rs` wird nicht abgelehnt, geprüft in Schritt 7).
- Native Wanduhr, CPU und RSS der Kette mit Teilen (nur WASM gemessen); HEVC-`scan` je Teil.
- `Send + Sync` von `Track` und `hevc::Scan` (nur aus den Felddefinitionen geschlossen).
- Größe der Golden-Clips (geschätzt); Reproduzierbarkeit der Clip-Bytes mit `+bitexact`.
- `tests/reference.rs` (128×128 gegen Metas Referenzen) mit der Kette: `THREATEXCHANGE_DIR` war nicht gesetzt. Kette gegen CLI ist mit `--downsample` bitgleich gemessen, also gilt dort dasselbe wie bei der CLI.
- Codec-Häufigkeiten im echten Bestand.

**Ergebnis Schritt 7 (erledigt):** `tests/query_sampling.rs`, `eval_smoke.rs`, `embed.rs`, `embed_index.rs` verlangen kein ffmpeg mehr. `tests/hash_frames.rs` holt die Frames über `for_each_frame` aus eingecheckten Clips (136 Frames geprüft). `tests/time_base.rs` erzeugt Clips weiter per ffmpeg (Test überspringt sich ohne); `wrap.ts`/`fwd.ts`/`back.ts` und `mixed.mp4` laufen grün, nur `raw.h264` und `bf.avi` werden mit `unsupported:container` abgelehnt (neu: `golden_avi_is_rejected_by_name` ohne ffmpeg). `tests/reference.rs` meldet Ablehnungen und listet sie auf (nicht ausgeführt, `THREATEXCHANGE_DIR` fehlt). `scripts/run-tests.sh`: ffmpeg nur noch für fehlende Testvideos und `calib`; Stufe `golden` führt auch `cli_chain` aus. Neu: `scripts/compare-films.sh` (CLI gegen `oxiframe-ffmpeg-ref`). Lauf `cargo test --release --workspace`: mit und ohne ffmpeg im `PATH` je 357 bestanden, 0 fehlgeschlagen, 8 ignoriert; ohne ffmpeg überspringen sich die Referenztests im Rumpf und zählen als bestanden.
