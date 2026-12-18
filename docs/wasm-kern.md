# oxiframe als WASM-Kern (Stufe 1, 2 und 2b)

Bereich Technik, Karte: [docs/README.md](README.md). Anwenden: [anwenden.md](anwenden.md), Nutzen: [nutzen.md](nutzen.md), Offen: [offen.md](offen.md).

Ziel: die rechnenden Teile von oxiframe als WebAssembly-Tool für ahornblatt, in reinem Rust, ohne C und ohne
Dekodieren. Stufe 1 arbeitet auf fertigen Hashes und Embeddings (die liefert die CLI, die Videokette `oxiframe-video` oder ein anderer Dienst);
Eingabe und Ausgabe sind JSON.

## Inhalt

1. [Konzept](#1-konzept)
2. [ABI (ahornblatt Tool-ABI v1)](#2-abi-ahornblatt-tool-abi-v1)
3. [JSON-Format](#3-json-format)
4. [Bauen](#4-bauen)
5. [Messwerte in wasmtime](#5-messwerte-in-wasmtime)
6. [Nötige Limits für ahornblatt](#6-nötige-limits-für-ahornblatt)
7. [Grenzen und offene Punkte](#7-grenzen-und-offene-punkte)
8. [Reproduktion](#8-reproduktion)
9. [hash_frames: Hashen aus Pixeln (Stufe 2)](#9-hash_frames-hashen-aus-pixeln-stufe-2)

## 1. Konzept

Cargo-Workspace mit drei Crates:

| Crate | Inhalt | Abhängigkeiten |
|---|---|---|
| `oxiframe` (Wurzel) | CLI, Dekodieren (Rust-Kette `oxiframe-video`, kein ffmpeg), PDQ (Port aus `oxiframe-core`), SigLIP (`candle`), Embedding-Index, Eval | wie bisher, dazu `oxiframe-core` mit Feature `mmap` |
| `crates/oxiframe-core` | Hash-Typen und Distanz, `matching` (inkl. `merge_similar`), `align`, MIH-Index (`index`, im Speicher), Embedding-Vergleich ohne Modell (`embed`), JSON-Schnittstelle (`api`), Base64 | `serde`, `serde_json`, `anyhow`; optional `memmap2` (Feature `mmap`: `Index::save`/`Index::load`) |
| `crates/oxiframe-wasm` | `cdylib` mit den ABI-Exporten `gw_alloc`/`gw_call`, ruft `oxiframe_core::api::run` | `oxiframe-core` (ohne `mmap`), `serde_json` |

- Die Module `align.rs`, `matching.rs`, `index.rs` und `hash.rs` sind per `git mv` in den Kern gewandert. `oxiframe`
  re-exportiert sie unter den alten Pfaden (`pub use oxiframe_core::{align, index, matching}`, `oxiframe::hash`
  re-exportiert `PdqHash`/`FrameHash` und behält `hash_image`/`hash_video`, `oxiframe::embed` re-exportiert
  `similarity`, `FrameEmbedding`, `compare_embeddings`). CLI, Tests und Beispiele sind unverändert.
- Der Kern hat ohne `mmap` keinen Datei-, Prozess- oder mmap-Zugriff und baut für `wasm32-unknown-unknown`. Das
  Hashen aus Pixeln (`pdq.rs`, eigener PDQ-Port `pdq_fast.rs`) kam in Stufe 2 dazu, ohne Abhängigkeit (Abschnitt 9);
  `pdqhash` ist im Kern nur noch Dev-Abhängigkeit (Referenz in den Tests).
- Ergebnisse bleiben bitgleich: Hashes, Indexformat (`OXIIDX02`) und alle Ergebnisse unverändert. Geändert, aber mit
  gleichem Ergebnis: `PdqHash::distance` rechnet in 64-Bit-Wörtern statt byteweise, `compare_embeddings` rechnet jede
  Ähnlichkeit einmal für beide Richtungen (früher zwei Durchläufe; f32-Skalarprodukt ist symmetrisch), `Index::from_parts`
  reserviert den Puffer samt Videoliste und prüft die selbst gebauten Offset-Tabellen nicht noch einmal. Tests vergleichen
  jeweils mit der alten Fassung.
- Neu im Kern: `matching::compare_indexed`, `align::align_indexed` und `index::for_each_similar` suchen die Treffer-Paare
  über einen MIH-Index des Ziels statt alle Paare zu vergleichen (exakt dieselben Paare in derselben Reihenfolge, daher
  dasselbe Ergebnis; Tests gegen Brute Force). `embed::compare_embeddings_i8` vergleicht int8-Vektoren mit Skala wie der
  Embedding-Index (`dot_i8 · Skala_q · Skala_t`); `dot_i8` nutzt im WASM-Modul WASM-SIMD (ganzzahlig, gleiches Ergebnis).

## 2. ABI (ahornblatt Tool-ABI v1)

Nach `ahornblatt-sandbox` (`crates/adapters/ahornblatt-sandbox/src/lib.rs`) und ADR-0029, Klebeschicht wie die von
`ahornblatt-toolbuild` erzeugte (`ABI_GLUE`):

- Core-Modul `wasm32-unknown-unknown`, **keine Importe** (geprüft: wasmtime meldet 0 Importe).
- Exporte: `memory`, `gw_alloc(len: i32) -> i32`, `gw_call(ptr: i32, len: i32) -> i64`.
- Der Host reserviert mit `gw_alloc` Platz, schreibt die Argumente als UTF-8-JSON hinein und ruft `gw_call`. Das Ergebnis
  ist `(ptr << 32) | len` eines JSON `{"ok": "<Text>"}` oder `{"err": "<Fehler>"}`. Bei `ok` ist der Text die Antwort
  als JSON-Text (Abschnitt 3); ahornblatt gibt ihn so an das LLM weiter.
- Die Hülle `{"args": {...}, "config": ...}` (Pakete mit `config`, ADR-0141) wird erkannt, `config` ignoriert.
- Jeder Aufruf läuft in einer frischen Instanz mit Fuel- und Speicherlimit (Standard: 100 Mio. Fuel, 64 MiB). Speicher
  wird deshalb nicht freigegeben.
- Fehler (ungültiges JSON, unbekannte Felder, falsche Hashes, Grenzen des Alignments …) kommen als `{"err": …}`, nie als
  Panik. Nur wenn der Speicher nicht reicht, bricht das Modul ab (Trap); ahornblatt meldet dann einen Ausführungsfehler.

## 3. JSON-Format

Eine Anfrage ist ein Objekt mit `op` und flachen Parametern. Unbekannte Felder sind ein Fehler.

**Hash-Listen** (`query`, `target`, `frames`, `videos[].frames`) sind Arrays. Jedes Element ist entweder

- ein Frame-Objekt wie in der Ausgabe von `oxiframe hash`: `{"frame": 12, "seconds": 0.48, "quality": 92, "hash": "<64 Hex>", "run": 1}`
  (`run` optional), oder
- nur der Hash als 64 Hex-Zeichen; dann gilt Frame `i`, Sekunden `i · seconds_per_hash` (Standard 1), Qualität 100.

**Gemeinsame Parameter** (Standardwerte wie in der CLI): `max_distance` (31), `min_quality` (50), `merge_distance` (aus),
`align` (false), `offset_tolerance` (2), `max_gap` (5), `min_matches` (3), `seconds_per_hash` (1), `method`
(`auto`, `brute`, `index`; `auto` nimmt ab 2^22 Vergleichen den Index, Ergebnis gleich).

| `op` | Parameter | Antwort |
|---|---|---|
| `compare` | `query`, `target`, gemeinsame | `query_in_target`, `target_in_query` (je `null`, wenn eine Seite keine Frames mit ausreichender Qualität hat), mit `align: true` dazu `segments` |
| `align` | `query`, `target` oder `pairs` (`[[Anfrage-s, Ziel-s], …]`) mit `query_times` | `segments` |
| `index_query` | `videos: [{name, frames, seconds_per_hash?}]`, `query`, `min_share` (0,1), gemeinsame | `indexed_frames`, `matches: [{video, query_in_target, target_in_query, segments?}]` |
| `merge_similar` | `frames`, `merge_distance` | `frames` (Frame-Objekte mit `run`) |
| `compare_embeddings` | `query`, `target` als Vektoren (unten), `threshold` (0,90), `align` | `query_in_target`, `target_in_query`, `pairs`, mit `align` `segments` |
| `hash_frames` | `images` oder `width`, `height`, `pixels` (RGB24, Base64), `frame`, `seconds`, `first_frame` | `frames` (Frame-Objekte wie `oxiframe hash`, Abschnitt 9) |
| `info` | – | `name`, `version`, `ops` |

`merge_distance` wird wie in der CLI vor dem Vergleich auf beide Listen angewandt (bei `index_query` auf jedes Video und
die Anfrage). `segments` hat die Felder von `align::Segment`: `query_start`, `query_end`, `target_start`, `target_end`,
`offset`, `speed`, `matches`, `density`.

**Vektoren** für `compare_embeddings` (Objekt):

- `{"vectors": [[0.1, …], …]}`: Zahlenlisten (f32); nur für kleine Mengen (7 200 × 768 Zahlen sind über 50 MB JSON).
- `{"dtype": "f32", "dim": 768, "data": "<Base64>"}`: Werte little-endian f32 hintereinander.
- `{"dtype": "i8", "dim": 768, "data": "<Base64>", "scales": [s0, s1, …]}`: int8 je Wert, Skala je Vektor, wie im
  Embedding-Index (`max|x| / 127`). **Empfohlen** (ein Viertel der Größe, ein Sechstel des Fuels von f32).
- Zeiten: `"seconds": [...]` oder `"step": 0.5` (Standard 1, Vektor `i` bei `i · step`).
- Sind beide Seiten f32, gilt `compare_embeddings` (bitgleich zur CLI); ist eine Seite int8, wird die andere wie im
  Embedding-Index quantisiert.

Beispiele (Antworten von `gw_call` aus dem Modul, gekürzte Hashes `A` = `0f…0f`, `B` = `f0…f0`, `C` = `3c…3c`, je 64 Zeichen):

```json
{"op":"compare","query":["A","C"],"target":["B","A","C"],"align":true,"min_matches":1}
{"ok":"{\"query_in_target\":1.0,\"target_in_query\":0.6666666666666666,\"segments\":[{\"query_start\":0.0,\"query_end\":1.0,\"target_start\":1.0,\"target_end\":2.0,\"offset\":1.0,\"speed\":1.0,\"matches\":2,\"density\":1.0}]}"}

{"op":"align","pairs":[[0,10],[1,11],[2,12],[3,13]],"query_times":[0,1,2,3,4]}
{"ok":"{\"segments\":[{\"query_start\":0.0,\"query_end\":3.0,\"target_start\":10.0,\"target_end\":13.0,\"offset\":10.0,\"speed\":1.0,\"matches\":4,\"density\":1.0}]}"}

{"op":"merge_similar","frames":["A","A",{"frame":7,"seconds":2.5,"quality":90,"hash":"B"}],"merge_distance":4}
{"ok":"{\"frames\":[{\"frame\":0,\"seconds\":0.0,\"quality\":100,\"hash\":\"0f0f…\",\"run\":2},{\"frame\":7,\"seconds\":2.5,\"quality\":90,\"hash\":\"f0f0…\",\"run\":1}]}"}

{"op":"index_query","videos":[{"name":"a.mp4","frames":["A","B"]},{"name":"b.mp4","frames":["C"]}],"query":["C"],"min_quality":0}
{"ok":"{\"indexed_frames\":3,\"matches\":[{\"video\":\"b.mp4\",\"query_in_target\":1.0,\"target_in_query\":1.0}]}"}

{"op":"compare_embeddings","query":{"vectors":[[1,0],[0,1]],"step":0.5},"target":{"vectors":[[1,0],[0.6,0.8],[-1,0]],"seconds":[10,11,12]},"threshold":0.9}
{"ok":"{\"query_in_target\":0.5,\"target_in_query\":0.3333333333333333,\"pairs\":[[0.0,10.0]]}"}

{"op":"compare_embeddings","query":{"dtype":"i8","dim":2,"data":"fwA=","scales":[0.007874]},"target":{"dtype":"i8","dim":2,"data":"fwAAfw==","scales":[0.007874,0.007874]}}
{"ok":"{\"query_in_target\":1.0,\"target_in_query\":0.5,\"pairs\":[[0.0,0.0]]}"}

{"op":"compare","query":["xyz"],"target":[]}
{"err":"ungültige Anfrage: PDQ-Hash muss aus 64 Hex-Zeichen bestehen at line 1 column 30"}
```

Nativ ist dieselbe Schnittstelle `oxiframe_core::api::run(&[u8]) -> Result<String, String>`; `oxiframe_wasm::call`
liefert zusätzlich die `{"ok"|"err"}`-Hülle.

## 4. Bauen

```sh
rustup target add wasm32-unknown-unknown            # einmalig
cargo build -p oxiframe-wasm --target wasm32-unknown-unknown --release
# kleiner, mit LTO: Profil `wasm` (opt-level 3, lto, codegen-units 1, panic=abort, strip)
cargo build -p oxiframe-wasm --target wasm32-unknown-unknown --profile wasm
```

Ergebnis: `target/wasm32-unknown-unknown/{release,wasm}/oxiframe_wasm.wasm`. Größe: **468 KB** (`--release`),
**432 KB** (Profil `wasm`; mit `hash_frames` seit Stufe 2b); `wasm-opt` war nicht vorhanden. `panic = "abort"` ist bei `wasm32-unknown-unknown`
Standard. `.cargo/config.toml` schaltet für dieses Target WASM-SIMD (`simd128`) ein; wasmtime (auch ahornblatt) kann
es standardmäßig. Ohne SIMD braucht der int8-Embedding-Vergleich etwa 4-mal so viel Fuel, alles andere ist gleich.
`opt-level` 3 statt `"s"`: rund 40 % weniger Fuel bei etwa 10 % mehr Größe.

Tests (nativ): `cargo test --release` prüft alle drei Crates; `crates/oxiframe-core/src/api.rs` vergleicht jede
Operation mit der Kern-API (gleiche Eingabe, gleiches JSON), dazu Index gegen Brute Force und Fehlerfälle.

## 5. Messwerte in wasmtime

Prüfprogramm `scripts/wasmrun` (wasmtime 50.0.2 wie ahornblatt-sandbox, `consume_fuel`, `epoch_interruption`,
`StoreLimits` mit 64 MiB, frische Instanz je Aufruf, genau der Ablauf von `SandboxTool::run`). Jede Anfrage läuft einmal
mit den ahornblatt-Standardgrenzen (100 Mio. Fuel, 64 MiB) und einmal unbegrenzt (Messung). Fuel und Zeit gelten für
`gw_alloc` + `gw_call` (ohne Kompilieren des Moduls: einmalig etwa 0,8 s). Speicher = Größe des linearen Speichers am
Ende (er schrumpft nie, also der Spitzenwert). Bei allen Fällen ist die Antwort des Moduls byte-gleich zur nativen
`oxiframe_core::api::run`. Modul `--release`, Intel Core i5-8500 (3 GHz), ein Kern.

Daten: echte PDQ-Hashes aus `testdata/corpus/films-1s-aus.idx` (vier Blender-Filme, 1 Hash/s) und
`films-all-aus.idx` (jeder Frame, 73 262 Hashes). (i) *Tears of Steel* 1 Hash/s als Ziel (735), Anfrage aus dem dichten
Index um 0,5 s versetzt (734). (ii) Die vier Filme hintereinander im 0,4-s-Raster (Ziel) und um 0,2 s versetzt (Anfrage),
je auf 7 200 gekürzt: echte Hashes, Zahl wie ein 2-h-Film mit 1 Hash/s, aber dichter (mehr ähnliche Nachbarn).
(iii) 72 000 aufeinanderfolgende Hashes des dichten Index als 10 „Filme“ zu 7 200, Anfrage 100 Hashes im 1-s-Raster aus
Film 4 (dicht, also ungünstig); dazu synthetische Zufalls-Hashes (Seed 42). (iv) synthetische, normierte Vektoren
(Seed 7), Anfrage = Ziel 1000..1100 leicht verrauscht.

| Fall | Eingabe | 100 M Fuel / 64 MiB | Fuel | Zeit | Speicher |
|---|---|---|---|---|---|
| leerer Aufruf (`info`) | – | ok | 0,01 M | <1 ms | 1,1 MiB |
| (i) `align` 734 × 735 (auto = Brute Force) | 0,2 MB | **ok** | 39 M | 5 ms | 1,6 MiB |
| (i) `compare` + `align` 734 × 735 | 0,2 MB | **ok** | 74 M | 7 ms | 1,6 MiB |
| (i) `align` 734 × 735 mit Index | 0,2 MB | Fuel | 107 M | 17 ms | 6,2 MiB |
| (ii) `align` 7 200 × 7 200 (auto = Index) | 1,9 MB | Fuel | 989 M | 154 ms | 10,8 MiB |
| (ii) `align` 7 200 × 7 200, Brute Force | 1,9 MB | Fuel | 2 744 M | 258 ms | 6,4 MiB |
| (ii) `compare` 7 200 × 7 200 ohne Alignment, Index | 1,9 MB | Fuel | 659 M | 107 ms | 11,4 MiB |
| (iii) `index_query` 100 gegen 10 × 7 200, Hex-Listen, dicht | 4,8 MB | Fuel | 347 M | 59 ms | 38,2 MiB |
| (iii) dasselbe, Zufalls-Hashes | 4,8 MB | Fuel | 333 M | 60 ms | 38,2 MiB |
| (iii) dasselbe, Frame-Objekte, dicht | 9,7 MB | Fuel | 704 M | 122 ms | 42,6 MiB |
| nur Einlesen: 72 000 Hex-Hashes (`merge_similar`) | 4,8 MB | Fuel | 124 M | 26 ms | 22,1 MiB |
| nur Indexaufbau: 714 Frames, leere Anfrage | 0,1 MB | ok | 61 M | 8 ms | 6,1 MiB |
| (iv) `compare_embeddings` 100 × 7 200, dim 768, int8 Base64 | 7,6 MB | Fuel | 1 343 M | 128 ms | 21,0 MiB |
| (iv) nur Einlesen: 1 × 7 200 int8 | 7,5 MB | Fuel | 250 M | 28 ms | 20,7 MiB |
| (iv) dasselbe, f32 Base64 | 29,9 MB | Fuel und Speicher | 8 619 M | 947 ms | 79,6 MiB |
| (iv) dasselbe, f32 als Zahlenlisten | 118 MB | Speicher (schon `gw_alloc`) | 13 891 M | 1 831 ms | 142,6 MiB |

Profil `wasm` (LTO) liegt innerhalb von ±3 % dieser Werte. Vor den Optimierungen (opt-level `"s"`, byteweise Distanz,
Index-Puffer mit Verdopplung, skalares `dot_i8`, verzweigtes Hex/Base64) waren es z. B. (i) Brute Force 76 M,
(iii) 64 MiB Speicher und 674 M Fuel, (iv) int8 11,7 G Fuel.

Woher die Kosten kommen (Fuel ≈ ausgeführte WASM-Befehle):

- **Einlesen**: etwa 25 Fuel je Byte JSON bei Hex-Listen, rund doppelt so viel je Frame mit Frame-Objekten.
- **Brute Force**: etwa 50 Fuel je Hash-Vergleich (inkl. Alignment), 7 200² = 5·10^7 Vergleiche.
- **Index**: fest etwa 40 M (16 Tabellen mit je 65 537 Offsets), dazu je Anfrage-Frame 272 Nachschläge und die
  Kandidaten; bei dichtem, selbstähnlichem Material bis etwa 8·10^4 Fuel je Anfrage-Frame.
- **Embeddings**: int8 mit SIMD etwa 2 Fuel je Multiplikation (100 · 7 200 · 768 = 5,5·10^8), f32 ohne SIMD etwa 14
  (die Summenreihenfolge muss für bitgleiche Ergebnisse bleiben, daher keine Vektorisierung).
- **Speicher**: Eingabe (liegt während des Aufrufs im Speicher) + gelesene Listen (~64 Byte je Frame) + Index
  (126 Byte je Frame + 4,2 MB fest) + Treffer-Paare (16 Byte je Paar) + Antwort (zweimal: Text und `{"ok": …}`).

## 6. Nötige Limits für ahornblatt

**Ergebnis:** Mit den Standardgrenzen (100 Mio. Fuel, 64 MiB) reicht es nur für kleine Fälle: Alignment und Vergleich
bis etwa 1 000 × 1 000 Hashes (Fall i) und `index_query` mit wenigen Tausend Frames. Der Speicher reicht für alle Fälle
außer f32-Embeddings; der Engpass ist das Fuel.

| Fall | nötig (gemessen) | empfohlen (Reserve ×1,5–2) | Speicher |
|---|---|---|---|
| (i) 735 × 735 | 74 M | Standard reicht | 64 MiB |
| (ii) 7 200 × 7 200 Alignment | 1,0 G | 2 G | 64 MiB (gebraucht 11) |
| (iii) 100 gegen 72 000 | 0,35 G (Hex) bis 0,7 G (Objekte) | 1–1,5 G | 64 MiB (gebraucht 38–43) |
| (iv) 100 × 7 200 Embeddings int8 | 1,35 G | 2–3 G | 64 MiB (gebraucht 21) |
| (iv) 100 × 7 200 Embeddings f32 | 8,6 G | 15 G | 128 MiB |

Empfehlung: für dieses Tool **2–3·10^9 Fuel und 64 MiB** (Zeit dabei 0,15–0,3 s), Embeddings als int8. 1 G Fuel
entspricht hier etwa 0,1–0,15 s Rechenzeit. Wichtig: In ahornblatt kann ein Paket die Grenzen nur **senken**
(`Limits::stricter`, ADR-0124); `ahornblatt-host` erzeugt die Sandbox immer mit `SandboxRuntime::new()`, also
`Limits::default()`. Für größere Fälle braucht ahornblatt eine Einstellung für höhere Grenzen je Tool oder Host.

## 7. Grenzen und offene Punkte

- **Fuel statt Speicher ist der Engpass** (Abschnitt 6). Ohne höhere Grenzen passen nur kleine Anfragen; ein Aufrufer
  kann große Aufgaben teilen (z. B. `index_query` je Teilbestand, `compare_embeddings` je Ausschnitt des Ziels; die
  Anteile lassen sich aber nicht einfach addieren).
- **Index im Speicher kostet fest ~40 M Fuel und 4,2 MB**, auch für wenige Frames. `method: auto` nimmt darum erst ab
  2^22 Vergleichen den Index; `index_query` nutzt ihn immer.
- **Jeder Aufruf baut den Index neu** (frische Instanz, kein Zustand). Ein über Aufrufe gehaltener Index ginge nur mit
  einer Host-Erweiterung; die Indexdatei (`OXIIDX02`) wäre dafür das passende Format (`Index::from_bytes` liegt im Kern).
- **f32-Embeddings** sind teuer (keine SIMD-Vektorisierung, um bitgleich zu bleiben) und brauchen über 64 MiB bei
  7 200 × 768; int8 ist der vorgesehene Weg (wie im Embedding-Index; Ergebnis dann wie `embed-index` mit `--dtype i8`,
  nicht bitgleich zu f32).
- **Speicher voll = Trap**: Ein zu großer Aufruf endet mit einem Abbruch statt einer JSON-Fehlermeldung (Allokation in
  Rust lässt sich nicht abfangen). Die Eingabe selbst muss in den Speicher passen (bei 118 MB scheitert schon `gw_alloc`).
- **Einbindung in ahornblatt offen**: Pakete werden dort aus Quelltext gebaut (`ahornblatt-tools.json` + `src/<tool>.rs`,
  Gast-Crate nur mit `serde_json`), fertige `.wasm`-Dateien werden ignoriert. Das Modul hier ist ABI-konform, für die
  Auslieferung fehlt ein Weg für vorgebaute Module (oder ein OCI-Paket mit diesem Modul) und das Argument-Schema.
- Nicht gemessen: Kaltstart in ahornblatt selbst, andere CPUs (Fuel ist CPU-unabhängig, die Zeit nicht).
- Stufe 2 (Hashen aus Pixeln im Modul) steht in Abschnitt 9.

## 8. Reproduktion

```sh
# Modul bauen
cargo build -p oxiframe-wasm --target wasm32-unknown-unknown --release

# Prüfprogramm (eigenes Cargo-Projekt außerhalb des Workspace, eigenes Zielverzeichnis; lädt wasmtime 50.0.2)
cd scripts/wasmrun
CARGO_TARGET_DIR=/tmp/wasmrun-target cargo build --release
# alle Fälle (braucht testdata/corpus/films-1s-aus.idx und films-all-aus.idx, siehe technik.md Abschnitt 11/12)
/tmp/wasmrun-target/release/wasmrun ../../target/wasm32-unknown-unknown/release/oxiframe_wasm.wasm ../../testdata/corpus [Filter]
# eine Anfrage von stdin mit den ahornblatt-Standardgrenzen
echo '{"op":"info"}' | /tmp/wasmrun-target/release/wasmrun ../../target/wasm32-unknown-unknown/release/oxiframe_wasm.wasm -
```

Das Prüfprogramm meldet Importe (0) und Exporte des Moduls, je Fall Fuel, Zeit, Speicher, ob die Standardgrenzen reichen
und ob die Antwort byte-gleich zur nativen Kern-API ist.

## 9. hash_frames: Hashen aus Pixeln (Stufe 2)

`hash_frames` hasht fertige RGB24-Frames im Modul: PDQ-Hash (64 Hex-Zeichen) und Qualität je Frame, im Format der
Frame-Objekte von `oxiframe hash` (`frame`, `seconds`, `quality`, `hash`, `run`). Das Ergebnis ist **bitgleich** zur
CLI (`pdqhash::generate_pdq_full_size` auf dem Frame in seiner Größe, Qualität `(q · 100) as u8`). Skaliert wird vorher
(die CLI skaliert mit dem bitgleichen Nachbau von ffmpegs Lanczos-Skalierer in `oxiframe-video`, Option `--downsample`; die Frames der Tests entstanden mit ffmpeg); der Aufrufer muss Frames in der Größe
liefern, mit der er vergleichen will. Dekodieren bleibt außerhalb des Moduls.

**Eigener Port statt `pdqhash` (Stufe 2b):** Stufe 2 rief `pdqhash` 0.1.1 auf und brauchte etwa 385 Fuel je Pixel
(1080p: 797 M Fuel, 110 ms), `simd128` half dort nicht (die f32-Summen sind sequentiell, der Compiler darf ihre
Reihenfolge nicht ändern). Jetzt rechnet `crates/oxiframe-core/src/pdq_fast.rs` (Hilfsdateien `pdq_dct.rs`, `strip.rs`)
dieselben f32-Operationen in derselben Reihenfolge, aber bis zu 16 unabhängige Zeilen bzw. Spalten gleichzeitig
(je Lane genau eine IEEE-Operation, kein FMA, keine Umordnung, keine f64-Zwischenwerte). Mit `simd128` laufen die Lanes
als `v128` (`core::arch::wasm32`), sonst als `[f32; 4]` (alle anderen Ziele und Module ohne SIMD; bitgleich, nur
langsamer). **1080p: 100 M Fuel statt 797 M (48 statt 384 Fuel je Pixel), 27 ms statt 111 ms**, Speicherspitze 25 MiB
statt 43 MiB. `pdqhash` bleibt nur als Referenz in den Tests (Dev-Abhängigkeit). Der Port ist nativ rund 3,5-mal schneller
(Tabelle unten) und wird **seit der Umstellung auch von der CLI benutzt** (`oxiframe hash`, `src/hash.rs::hash_image`
ruft `oxiframe_core::pdq::hash_rgb24`; `pdqhash` ist dort nur noch Dev-Abhängigkeit, für `RgbImage` hängt die CLI direkt
vom Crate `image` 0.23 ab, derselben Version wie vorher über `pdqhash`). Dass die CLI-Hashes unverändert sind, belegt
`tests/hash_frames.rs`: `cli_hash_image_equals_pdqhash_on_random_images` (300 Zufallsbilder, Größen ab 5×5, Hash und
Qualität gegen `pdqhash`), `cli_hash_image_equals_pdqhash_on_real_frames` (echte Frames aus `testdata/*.mp4`) sowie die älteren Vergleiche CLI gegen Modul; zusätzlich wurde die Ausgabe von `oxiframe hash` vor und nach der
Umstellung Byte für Byte verglichen (siehe `docs/technik.md`, Abschnitt 2).

**Eingabe** (flache Parameter wie bei den übrigen Operationen, unbekannte Felder sind ein Fehler):

```json
{"op":"hash_frames","width":640,"height":360,"pixels":"<Base64 RGB24>","frame":12,"seconds":0.48}
{"op":"hash_frames","images":[{"width":640,"height":360,"pixels":"…","seconds":0.0},{"width":640,"height":360,"pixels":"…"}],
 "first_frame":100,"seconds_per_hash":1}
```

- Einzelner Frame: `width`, `height`, `pixels`; Liste: `images` mit denselben Feldern je Element (nicht beides).
- `pixels`: Base64 (mit oder ohne `=`) von `width · height · 3` Bytes, Zeile für Zeile, R-G-B, ohne Kopf.
- `frame` und `seconds` je Frame sind optional. Fehlen sie: `frame = first_frame + i`, `seconds = (first_frame + i) ·
  seconds_per_hash` (Standard 0 und 1). So lassen sich Päckchen aneinanderhängen: Päckchen `k` mit `first_frame` und
  `seconds` setzen, die Antworten der Päckchen hintereinander ergeben die Liste der CLI.

**Antwort:** `{"frames":[{"frame":0,"seconds":0.0,"quality":87,"hash":"<64 Hex>","run":1}, …]}`; jedes Element ist
Byte für Byte die Ausgabe von `oxiframe hash` für diesen Frame (die Liste dort ist ein JSON-Array dieser Objekte).
Das Ergebnis lässt sich direkt an `compare`, `align`, `index_query` und `merge_similar` weitergeben.

**Fehler** (JSON `{"err": …}`, nie Panik; Prüfung vor dem Dekodieren): ungültiges JSON, fehlende oder doppelte
Angaben, Breite oder Höhe unter 5, mehr als 2^21 Pixel je Frame (1920 × 1080 passt), mehr als 1000 Frames,
Pixeldaten insgesamt über 16 MiB je Aufruf, Base64-Fehler, Länge der Pixeldaten passt nicht zu Breite × Höhe,
`seconds` nicht endlich. Meldungen und Reihenfolge der Prüfungen sind dieselben wie vor dem Port.

**Limits je Aufruf** (Konstanten `MAX_FRAME_PIXELS`, `MAX_HASH_FRAMES`, `MAX_HASH_BYTES` in `api.rs`): 2^21 Pixel je
Frame, 1000 Frames, 16 MiB RGB24 (= 21 MiB Base64-Eingabe). Das hält den Spitzenspeicher unter 64 MiB (siehe Tabelle);
mehr Frames ruft man stückweise (Päckchen) auf.

### Profil und Optimierungen

Aufteilung der **alten** 91,0 M Fuel für einen 640 × 360-Frame (230 400 Pixel, 395 Fuel je Pixel; Differenzen aus
Läufen mit Fehlern an der jeweils passenden Stelle):

| Phase (alt) | Fuel | je Pixel |
|---|---|---|
| JSON lesen (`serde_json`: Escape-Suche und UTF-8-Prüfung des Pixel-Strings, 8 Fuel je Zeichen) | 7,6 M | 33 |
| Base64 dekodieren (Tabelle, 4 Zeichen → 3 Bytes, in einen `Vec`) | 21,9 M | 95 |
| `pdqhash` (Graustufen, 2 × Jarosz-Filter in beide Richtungen, DCT, Median, Qualität) | 61,5 M | 267 |

Aufteilung der **neuen** 12,05 M Fuel (52 je Pixel; 1080p: 48 je Pixel, der feste Teil verteilt sich dort auf mehr
Pixel). Gemessen durch Abbruch nach der jeweiligen Phase:

| Phase (neu) | Fuel | je Pixel |
|---|---|---|
| Anfrage absuchen und lesen (`strip`) | 0,62 M | 2,7 |
| Base64 → Graustufen, 4 Zeilen gleichzeitig transponiert abgelegt (SIMD, ohne RGB-Puffer) | 4,69 M | 20,3 |
| Filter entlang x (alle Zeilen) | 1,41 M | 6,1 |
| Transponieren | 0,94 M | 4,1 |
| Filter entlang y | 1,39 M | 6,0 |
| Transponieren | 0,94 M | 4,1 |
| letzter Filter entlang x, nur an den 64 gelesenen Spalten | 1,35 M | 5,9 |
| letzter Filter entlang y (64 Spalten), DCT 64 → 16, Median, Bits, Qualität (fest, größenunabhängig) | 0,67 M | 2,9 |

Was geändert wurde, nach Gewinn:

1. **Filter und Graustufen über Lanes** (267 → rund 30 Fuel je Pixel für den PDQ-Teil). Der Filter entlang x läuft auf
   dem transponiert abgelegten Bild (Lane = Zeile), der entlang y auf dem zeilenweisen (Lane = Spalte); dazwischen
   4 × 4-Transponierungen im Register. Jede Lane macht die Phasen 1–4 von `box_one_d_float` mit denselben `+=`, `-=`,
   `/` und derselben als f32 hochgezählten Fensterbreite. Der Graustufenwert `r·0,299 + g·0,587 + b·0,114` wird mit
   drei Konvertierungen, drei Multiplikationen und zwei Additionen in f32 gerechnet (Reihenfolge wie in `pdqhash`).
2. **Nur lesen, was gebraucht wird, ohne die Rundung zu ändern:** Die gleitende Summe läuft immer über die ganze Zeile
   oder Spalte (ihre Rundung hängt am ganzen Verlauf), geteilt und gespeichert wird im letzten Zeilenfilter aber nur
   an den 64 Spalten, die das Dezimieren liest, und der letzte Spaltenfilter rechnet nur diese 64 Spalten und nur 64
   Ausgabezeilen. Das spart rund ein Drittel der Filterarbeit.
3. **Base64 und Graustufen in einem Schritt** (95 + 20 → 20 Fuel je Pixel): 16 Zeichen → 4 Pixel mit `i8x16.swizzle`
   (Wertetabelle nach Hi-/Lo-Nibble, gleichzeitige Gültigkeitsprüfung wie die Tabelle `VALUE` in `base64.rs`), ohne
   Zwischenpuffer für die Rohpixel.
4. **Langen Pixel-String an `serde_json` vorbeiführen** (`strip.rs`, 33 → 2,7 Fuel je Pixel): Die Anfrage wird einmal
   mit SIMD nach Anführungszeichen abgesucht; ein Stück von mindestens 256 Bytes nach einem `:` wird in einer kleinen
   Kopie durch `!k!` ersetzt, der Text selbst bleibt unverändert in der Eingabe. Das Ergebnis gilt nur, wenn die Kopie
   fehlerfrei gelesen wird, die Operation `hash_frames` ist, jedes Kennzeichen genau einmal im Text und genau einmal
   als `pixels`-Wert steht und der Pixeltext fehlerfrei dekodiert (JSON-Escapes wie `\/`, ungültige Zeichen, falsche
   Längen: **Rückfall auf den gewöhnlichen Weg mit der Originalanfrage**, der auch alle Fehlermeldungen liefert). Test
   `stripped_path_equals_plain_path` (Antwort bzw. Fehlermeldung gleich, auch bei absichtlich täuschenden Anfragen).
5. **Keine Nullen schreiben:** In wasmtime kostet `memory.fill` (also jedes `vec![0.0; n]`) 1 Fuel je Byte, 4 je Pixel
   und Puffer. Die Puffer sind nicht vorbelegt (`Buf` aus `MaybeUninit`); gesetzt wird nur die Auffüllung bis zu den
   Vielfachen von 4 bzw. 16, die ein Durchgang liest und der vorige nicht schreibt. In den Tests sind die Puffer mit NaN
   vorbelegt: ein Lesen von Unbeschriebenem würde Hash oder Qualität verändern.

Versucht und verworfen: Verschiebungen als Offset der Lade-/Speicherbefehle (LLVM schreibt sie weiter als eigene
Additionen), Gather/Scatter statt Transponieren (3-mal teurer: je Element eine Lane-Last mit eigener Adresse).

### Messung

wasmtime 50.0.2, Modul `--release` (mit `simd128`), echte Frames aus `orig.mp4` und `testdata/blender/*` mit `ffmpeg` (Entwicklungswerkzeug)
skaliert (`lanczos`, `rgb24`), i5-8500, ein Kern; `scripts/wasmrun … hash`; Fuel ist CPU-unabhängig. Jede Antwort ist
byte-gleich zur nativen `api::run` und jeder Hash samt Qualität gleich `pdqhash`. „vorher“ = Stand Stufe 2 (`pdqhash`).

| Größe | Frames | Fuel gesamt (vorher → nachher) | Fuel je Frame (nachher) | Fuel je Pixel | Zeit je Frame (vorher → nachher) | Speicher (vorher → nachher) | in 100 M / 64 MiB |
|---|---|---|---|---|---|---|---|
| 512 × 512 | 1 | 102 M → 14 M | 14 M | 53 (vorher 389) | 14 → 3 ms | 6,6 → 4,2 MiB | **ja** (vorher nein) |
| 512 × 512 | 21 | 2,12 G → 0,28 G | 13,5 M | 52 | 12 → 2,8 ms | 26,6 → 24,2 MiB | nein (Fuel) |
| 640 × 360 | 1 | 90 M → 12 M | 12 M | 52 (vorher 391) | 12 → 2 ms | 6,1 → 3,9 MiB | **ja** |
| 640 × 360 | 10 | 0,89 G → 0,12 G | 12 M | 52 | 10 → 1,8 ms | 13,9 → 11,8 MiB | nein (Fuel) |
| 640 × 360 | 24 (Limit) | 2,14 G → 0,29 G | 12 M | 52 | 10 → 1,8 ms | 26,2 → 24,1 MiB | nein (Fuel) |
| 1280 × 720 | 1 | 356 M → 45 M | 45 M | 49 (vorher 385) | 48 → 11 ms | 20,2 → 11,8 MiB | **ja** (vorher nein) |
| 1280 × 720 | 6 (Limit) | 2,11 G → 0,27 G | 45 M | 49 | 43 → 9 ms | 37,8 → 29,3 MiB | nein (Fuel) |
| 1920 × 1080 | 1 | 797 M → 100 M | 100 M | 48 (vorher 384) | 111 → 27 ms | 42,8 → 25,0 MiB | **ja** (knapp: 99,7 M) |
| 1920 × 1080 | 2 (Limit) | 1,58 G → 0,20 G | 100 M | 48 | 110 → 25 ms | 50,8 → 32,9 MiB | nein (Fuel) |

Ohne `simd128` gebaut (`-C target-feature=-simd128`): 640 × 360 77 M, 1280 × 720 301 M, 1080p 675 M Fuel je Frame
(rund 330 Fuel je Pixel), also 6,4-mal so viel wie mit SIMD und immer noch etwas weniger als mit `pdqhash` (Base64-Lesen
und Nullen entfallen auch dort); die Ergebnisse sind byte-gleich. Das Modul hat weiter 0 Importe, 468 KB (vorher 455 KB).

Native Zeit je Frame (`HASH_FRAMES_BENCH=20 cargo test --release --test hash_frames bench -- --nocapture`, i5-8500,
Rauschbild; beide gleiches Ergebnis):

| Größe | `pdqhash` (CLI) | Port (skalare Lanes) |
|---|---|---|
| 640 × 360 | 4,40 ms | 1,25 ms |
| 1280 × 720 | 19,2 ms | 5,9 ms |
| 1920 × 1080 | 62,3 ms | 17,7 ms |

Speicher: Eingabetext (4/3 Byte je Byte Pixel, bleibt während des Aufrufs im Speicher) + 2 Puffer zu 4 Byte je Pixel
(+ 256 Byte je Zeile); der RGB-Puffer (3 Byte je Pixel) entfällt.

**Folgerungen für ahornblatt-Limits:**

- Mit den Standardgrenzen (100 M Fuel, 64 MiB) hasht ein Aufruf **einen Frame bis 1920 × 1080** (davor nur bis
  640 × 360); mehrere Frames je Aufruf brauchen mehr Fuel (je Frame 12 M bei 640 × 360, 45 M bei 720p, 100 M bei 1080p).
- Für 7 200 Frames (2 h bei 1 Hash/s): 640 × 360 etwa 86 G Fuel (14 s), 1280 × 720 etwa 324 G (80 s), 1920 × 1080
  etwa 720 G (3 min). Empfohlen **0,5 G Fuel und 64 MiB je Aufruf** mit Päckchen bis zum Größenlimit (24 / 6 / 2
  Frames; Fuel dann 0,29 / 0,27 / 0,2 G), also 300 / 1 200 / 3 600 Aufrufe. Das Größenlimit (16 MiB Pixel je Aufruf)
  bindet jetzt vor dem Fuel.
- Billiger ist es weiterhin, vor dem Hashen herunterzuskalieren (z. B. 512 × 512 wie bei Meta; dann dieselbe Größe bei
  Referenz und Anfrage verwenden, ein Hash ist nicht größenunabhängig).

### Prüfung der Bitgleichheit

Der Port wurde schrittweise umgebaut (Lanes mit Gather, transponierte Ablage, Base64-Weg, Puffer ohne Nullen, schneller
Lesepfad) und nach jedem Umbau gegen `pdqhash` geprüft. Verglichen wird der Hash (32 Bytes) und die Qualität als rohes f32 (Bits), nicht
nur das Byte; kein Teil musste bei der Referenz bleiben.

1. **Kern-Tests** (`crates/oxiframe-core`, `cargo test --release`; Port gegen `pdqhash::generate_pdq_full_size`, je Bild
   drei Wege: RGB-Puffer, Base64-Text, rohe Bits): 5 000 Zufallsbilder (Größen 5..705 × 5..405, dazu 5 × 120..720 und
   120..720 × 5, neun Bildarten: Rauschen, Verläufe, Blöcke, Kanten, einfarbig, sehr dunkel, sehr hell, Rampe, drei
   Stufen), 2 916 Bilder aus allen Breiten 5..40 × Höhen {5, 6, 7, 8, 9, 31, 64, 65, 130} × allen Arten, vier große Frames
   (640 × 360, 1280 × 720, 1920 × 1080, 257 × 1031): **0 Abweichungen**. Dazu: Fehlerfälle von `hash_base64` (jede Stelle
   × 11 Bytewerte) gleich `decode_exact`, `strip`, `stripped_path_equals_plain_path`.
2. **`tests/hash_frames.rs`**: 60 synthetische Frames als JSON Zeichen für Zeichen gleich der Ausgabe der CLI
   (`hash_image`); manueller Lauf (`HASH_FRAMES_RAW`/`SIZE`/`RANDOM`): 5 000 Zufallsbilder und 203 echte Frames (640 × 360,
   512 × 512, 853 × 480, 1280 × 720, 1920 × 1080 aus `orig.mp4`, `big_buck_bunny.mp4`, `elephants_dream.mov`,
   `sintel.mkv`, `tears_of_steel.mov`): **0 Abweichungen** gegen `hash_image`.
3. **Im Modul** (`wasmrun <wasm> hash random=5000`, `hash real <B>x<H>=<Datei> …`, `hash bytes`): sowohl mit als auch
   ohne `simd128` gebaut je 5 000 Zufallsbilder (neun Arten), dieselben 203 echten Frames und 5 376 Fälle, in denen ein
   Byte an Stellen der SIMD-Gruppen und der Reste auf alle 256 Werte gesetzt wird: Antwort byte-gleich zur nativen und
   jeder Hash samt Qualität gleich `pdqhash`, **0 Abweichungen**.
4. `tests/reference.rs` (Metas vPDQ-Referenz, `THREATEXCHANGE_DIR=…`) ist grün (96 s). Er nutzt die CLI und damit seit der Umstellung
   den Port (vorher `pdqhash`); der Port ist zusätzlich durch 1–3 an `pdqhash` gebunden. `cargo test --release --workspace`, `cargo fmt --check`
   und `cargo clippy --workspace --all-targets -- -D warnings` (auch für `wasm32-unknown-unknown`, mit und ohne
   `simd128`) laufen sauber.

Reproduktion: `ffmpeg -i testdata/orig.mp4 -vf fps=1,scale=640:360:flags=lanczos,format=rgb24 -f rawvideo 640x360.rgb`,
dann `wasmrun <wasm> hash 640x360=640x360.rgb` (Messung) bzw. `wasmrun <wasm> hash real 640x360=640x360.rgb`
(alle Frames der Datei prüfen). Ohne SIMD bauen: `RUSTFLAGS="-C target-feature=-simd128" cargo build -p oxiframe-wasm
--target wasm32-unknown-unknown --release` (eigenes `CARGO_TARGET_DIR`).
