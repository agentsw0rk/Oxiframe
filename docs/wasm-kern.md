# oxiframe als WASM-Kern (Stufe 1 und 2)

Ziel: die rechnenden Teile von oxiframe als WebAssembly-Tool für ahornblatt, in reinem Rust, ohne C und ohne
Dekodieren. Stufe 1 arbeitet auf fertigen Hashes und Embeddings (die liefert weiterhin die CLI oder ein anderer Dienst);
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
| `oxiframe` (Wurzel) | CLI, Dekodieren (`ffmpeg`), PDQ (`pdqhash`), SigLIP (`candle`), Embedding-Index, Eval | wie bisher, dazu `oxiframe-core` mit Feature `mmap` |
| `crates/oxiframe-core` | Hash-Typen und Distanz, `matching` (inkl. `merge_similar`), `align`, MIH-Index (`index`, im Speicher), Embedding-Vergleich ohne Modell (`embed`), JSON-Schnittstelle (`api`), Base64 | `serde`, `serde_json`, `anyhow`; optional `memmap2` (Feature `mmap`: `Index::save`/`Index::load`) |
| `crates/oxiframe-wasm` | `cdylib` mit den ABI-Exporten `gw_alloc`/`gw_call`, ruft `oxiframe_core::api::run` | `oxiframe-core` (ohne `mmap`), `serde_json` |

- Die Module `align.rs`, `matching.rs`, `index.rs` und `hash.rs` sind per `git mv` in den Kern gewandert. `oxiframe`
  re-exportiert sie unter den alten Pfaden (`pub use oxiframe_core::{align, index, matching}`, `oxiframe::hash`
  re-exportiert `PdqHash`/`FrameHash` und behält `hash_image`/`hash_video`, `oxiframe::embed` re-exportiert
  `similarity`, `FrameEmbedding`, `compare_embeddings`). CLI, Tests und Beispiele sind unverändert.
- Der Kern hat ohne `mmap` keinen Datei-, Prozess- oder mmap-Zugriff und baut für `wasm32-unknown-unknown`. `pdqhash`
  (Hashen aus Pixeln, `pdq.rs`) kam in Stufe 2 dazu und baut ebenfalls für WASM (Abschnitt 9).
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

Ergebnis: `target/wasm32-unknown-unknown/{release,wasm}/oxiframe_wasm.wasm`. Größe: **425 KB** (`--release`),
**391 KB** (Profil `wasm`); `wasm-opt` war nicht vorhanden. `panic = "abort"` ist bei `wasm32-unknown-unknown`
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
CLI, denn beide rufen dasselbe `pdqhash::generate_pdq_full_size` auf dem Frame in seiner Größe auf (Qualität
`(q · 100) as u8`; Code: `oxiframe_core::pdq`). Skaliert wird vorher (die CLI lässt `ffmpeg` mit `lanczos` skalieren, Option
`--downsample`); der Aufrufer muss Frames in der Größe liefern, mit der er vergleichen will. Dekodieren bleibt
außerhalb des Moduls.

**Wahl `pdqhash` statt Eigenport:** `pdqhash` 0.1.1 hängt nur von `image` 0.23 ab (Codecs, `rayon` für JPEG), nutzt aber
weder Dateien noch Threads, baut für `wasm32-unknown-unknown` (`cargo check`) und landet im fertigen Modul ohne Importe
(0 Importe, 455 KB statt 425 KB). Ein Eigenport wäre nur Mehraufwand gewesen; seine Bitgleichheit müsste erst belegt
werden, hier gilt sie durch dieselbe Bibliothek. Die CLI behält `pdqhash`.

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
`seconds` nicht endlich.

**Limits je Aufruf** (Konstanten `MAX_FRAME_PIXELS`, `MAX_HASH_FRAMES`, `MAX_HASH_BYTES` in `api.rs`): 2^21 Pixel je
Frame, 1000 Frames, 16 MiB RGB24 (= 21 MiB Base64-Eingabe). Das hält den Spitzenspeicher unter 64 MiB (siehe Tabelle);
mehr Frames ruft man stückweise (Päckchen) auf.

**Messung** (wasmtime 50.0.2, Modul `--release`, echte Frames aus `testdata/orig.mp4` mit `ffmpeg` skaliert
(`lanczos`, `rgb24`), i5-8500, ein Kern; `scripts/wasmrun/… hash`; Fuel ist CPU-unabhängig). Jede Antwort ist
byte-gleich zur nativen `api::run`:

| Größe | Frames | Eingabe | Fuel gesamt | Fuel je Frame | Zeit je Frame | Speicher | in 100 M / 64 MiB |
|---|---|---|---|---|---|---|---|
| 512 × 512 | 1 | 1,0 MB | 102 M | 102 M | 13 ms | 6,6 MiB | nein (Fuel) |
| 512 × 512 | 21 | 22 MB | 2,1 G | 101 M | 12 ms | 26,6 MiB | nein |
| 640 × 360 | 1 | 0,9 MB | 90 M | 90 M | 12 ms | 6,1 MiB | **ja** (ein Frame) |
| 640 × 360 | 10 | 9,2 MB | 0,89 G | 89 M | 10 ms | 13,9 MiB | nein (Fuel) |
| 640 × 360 | 24 (Limit) | 22 MB | 2,1 G | 89 M | 10 ms | 26,2 MiB | nein |
| 1280 × 720 | 1 | 3,7 MB | 356 M | 356 M | 48 ms | 20,2 MiB | nein |
| 1280 × 720 | 6 (Limit) | 22 MB | 2,1 G | 351 M | 43 ms | 37,8 MiB | nein |
| 1920 × 1080 | 1 | 8,3 MB | 797 M | 797 M | 114 ms | 42,8 MiB | nein |
| 1920 × 1080 | 2 (Limit) | 16,6 MB | 1,6 G | 792 M | 107 ms | 50,8 MiB | nein |

50 Frames (und 10 bei 1080p) überschreiten das Größenlimit und werden mit `{"err": …}` abgelehnt (der Speicher läge bei 50 Frames
bereits bei 45 MiB für 640 × 360 und weit darüber ab 720p). Das Fuel steigt linear mit den Pixeln, etwa
385 Fuel je Pixel (geschätzt: ein Drittel davon für Einlesen und Base64-Dekodieren, der Rest für PDQ: Graustufen, zwei
Jarosz-Filter in beide Richtungen, DCT). Speicher: Eingabetext (4/3 Byte je Byte Pixel) + etwa 11 Byte je Pixel des
gerade gehashten Frames.

**Folgerungen für ahornblatt-Limits:**

- Mit den Standardgrenzen (100 M Fuel, 64 MiB) geht nur ein Frame bis 640 × 360 je Aufruf; 512 × 512 und alles
  Größere scheitert am Fuel. Der Speicher ist nicht der Engpass.
- Für 7 200 Frames (2 h bei 1 Hash/s): 640 × 360 etwa 650 G Fuel (rund 75 s Rechenzeit), 1280 × 720 etwa 2,6 T (5 min),
  1920 × 1080 etwa 5,7 T (13 min), 512 × 512 etwa 730 G. Das ist nur stückweise sinnvoll: empfohlen **2,5 G Fuel und
  64 MiB je Aufruf** mit Päckchen von 20 Frames (≤ 640 × 360), 6 Frames (720p) oder 2 Frames (1080p), also 360 bis
  3 600 Aufrufe. Mit 1 G Fuel gehen 10 Frames bei 640 × 360 bzw. 2 bei 720p, 1 bei 1080p.
- Billiger ist es, vor dem Hashen herunterzuskalieren (z. B. 512 × 512 wie bei Meta; dann dieselbe Größe bei Referenz
  und Anfrage verwenden, ein Hash ist nicht größenunabhängig).

**WASM-SIMD:** hilft nicht. Das Modul mit und ohne `simd128` gebaut (`-C target-feature=-simd128`) braucht für die
Hash-Frames exakt dasselbe Fuel (die Schleifen sind abhängige, sequentielle Summen, die der Compiler nicht
vektorisieren darf, ohne das Rundungsergebnis zu ändern) und liefert dieselben Bytes. Das Ergebnis hängt also nicht
von SIMD ab; die Gleitkommafolge bleibt wie in `pdqhash` (f32, feste Reihenfolge, kein FMA in WASM). Eine
Beschleunigung ginge nur mit einem eigenen Port, der z. B. den Spaltenfilter über mehrere Spalten gleichzeitig
rechnet (je Spalte dieselbe Reihenfolge, daher bitgleich); das lohnt, falls das Fuel zum Engpass wird.

**Prüfung der Bitgleichheit** (nicht im Repo, Testdaten außerhalb):

1. Repo-Test `tests/hash_frames.rs`: 60 deterministische synthetische Frames (sieben Größen, drei Bildarten) als JSON
   durch `api::run`; die Antwort ist Zeichen für Zeichen `{"frames":` + `serde_json::to_string(&Vec<FrameHash>)` aus
   `oxiframe::hash::hash_image` (CLI-Pfad); dazu Tests in `api.rs` (Referenz: `pdqhash` direkt) und `oxiframe-wasm`.
2. Manueller Lauf `HASH_FRAMES_RAW=<Datei> HASH_FRAMES_SIZE=BxH HASH_FRAMES_RANDOM=<n> cargo test --release --test
   hash_frames manual -- --nocapture`: 5 000 Zufallsbilder (5..705 × 5..405) und 200 echte Frames (640 × 360, 512 × 512,
   853 × 480, 1280 × 720, 1920 × 1080 aus `orig.mp4`, `big_buck_bunny.mp4`, `elephants_dream.mov`): 0 Abweichungen
   gegen `hash_image`.
3. Im Modul: `wasmrun <wasm> hash random=<n>` und die Messreihe oben: 3 000 Zufallsbilder (mit SIMD) bzw. 1 000 (ohne)
   in Päckchen zu 20 sowie alle echten Frames der Tabelle: Antwort des Moduls byte-gleich zur nativen Antwort, 0
   Abweichungen.
4. `tests/reference.rs` (Metas vPDQ-Referenz) bleibt grün.

Reproduktion: `ffmpeg -i testdata/orig.mp4 -vf fps=1,scale=640:360:flags=lanczos,format=rgb24 -f rawvideo 640x360.rgb`,
dann `wasmrun <wasm> hash 640x360=640x360.rgb`.
