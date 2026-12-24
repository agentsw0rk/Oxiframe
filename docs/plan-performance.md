# Plan: Laufzeit-Performance von Oxiframe (Prüfung der Aussage „mindestens 20-fach schneller“)

Stand 2026-12-21. Reiner Lese-Plan: kein Code, kein Build, keine eigene Messung. Alle Zahlen stammen aus den
genannten Dokumenten oder aus dem Code; Kennzeichnung: **[gelesen]** (Code oder Doku gelesen), **[gemessen]** (Messwert aus
einem Dokument, mit Quelle), **[geschätzt]** (eigene Rechnung oder Schätzung in diesem Plan), **nicht geprüft**.

Anlass: Ein erfahrener ffmpeg-Entwickler hat beim Durchgehen des Codes gesagt, die Performance lasse sich mindestens
20-fach verbessern. Unbekannt ist, worauf sich die 20 beziehen (Baseline, Workload, Kernzahl, Bitgleichheit).
Harte Randbedingung des Auftraggebers: **Die Ergebnisse bleiben bitgleich** (gleiche Frames, gleiche YUV-Pixel, gleiche
RGB-Umrechnung wie `ffmpeg -cpuflags 0`, gleiche PDQ-Hashes wie Metas Referenz). Gelockerte Optionen sind nur Randnotiz
(Abschnitt 4.9). Der Auftraggeber hält vieles für parallelisierbar; der Schwerpunkt liegt deshalb auf Abschnitt 3.

## Inhalt

0. Kurzfassung
1. Ausgangslage mit belegten Zahlen
2. Interpretationen von „20-fach“
3. Parallelisierungs-Analyse (Schwerpunkt)
4. Hebel ohne zusätzliche Kerne
5. Messplan (ohne Python)
6. Stufen mit Abbruchkriterien
7. Fragen an den ffmpeg-Entwickler
8. Risiken, offene Punkte, Entscheidungsvorlage
9. Ergebnis
10. Stufe 0: Messung (2026-12-21)
11. Stufe 1: billige Hebel (2026-12-21)
12. Stufe 2: SIMD, zuerst H.264-Entblockung (2026-12-21)
13. Stufe 2, Teil 2: weitere SIMD-Kerne nach Messbefund (2026-12-22)
14. Stufe 3: Pipeline und Parallelität (2026-12-22)

15. WASM-Laufzeitprüfung nach Stufe 3 (2026-12-23)

16. Stufe 4: Reste (HEVC-Threads, Embedding-Threads) (2026-12-24)

17. Stufe 5: AVX2 (2026-12-24)
## 0. Kurzfassung

- **Gegen den einkernigen Voll-Lauf der eigenen Kette** (`--threads 1`, `tears60.mov` 17,7 s) ist 20-fach unter
  Bitgleichheit **plausibel**; 9,3-fach ist schon erreicht (6 Threads: 1,9 s) [gemessen, technik.md 1]. Der Rest
  (Faktor gut 2) braucht entweder etwa 20 bis 24 Kerne bei gleichbleibendem Reihenanteil [geschätzt, Abschnitt 3.3] oder auf
  6 Kernen einen deutlich schnelleren Decoder (SIMD-Kerne nativ, weniger Kopien) [geschätzt, Abschnitt 3.5].
- **Gegen die frühere ffmpeg-Referenz auf derselben Maschine** (`tears60.mov` 2,1 s Wand, 9,8 s CPU) ist 20-fach unter
  Bitgleichheit auf 6 Kernen **nicht plausibel**: Selbst ein Decoder auf dem Niveau von ffmpeg mit SIMD bräuchte für den
  Film einkernig 3,9 s CPU für alle Bilder [gemessen, studie-rust-decoder.md 4]; mit Überspringen und 6 Kernen ergibt das
  rechnerisch etwa 0,35 bis 0,5 s, also 4- bis 6-fach [geschätzt].
- **Wahrscheinlichste Lesart des Entwicklers** (nicht geprüft, Frage 7.1): einkerniger Rust-Decoder gegen ffmpeg mit SIMD und
  Frame-Threads. Das Verhältnis ist belegt: `tears_of_steel` 17,0 s gegen 1,10 s Wand (15,5-fach), `big_buck_bunny` 29,9 s
  gegen 2,88 s (10,4-fach) [gemessen, studie-rust-decoder.md 4]. Diese Lücke ist mit den parallelen Teilen zum großen Teil
  schon geschlossen.
- **Die drei größten Hebel** unter Bitgleichheit:
  1. **Parallelität besser nutzen** (mehrere Videos gleichzeitig bei `index build`, Frame-Threads im Decoder für Filme mit
     wenigen IDR, Teile nicht mehr auf 8 Threads begrenzt): auf 6 Kernen bei `tears60.mov` wenig (heute 87 % Effizienz),
     bei `bbb30.mp4` bis etwa 1,5- bis 2-fach (heute 60 % Effizienz), auf 16 bis 64 Kernen 2- bis 3-fach gegen heute
     [geschätzt].
  2. **Native SIMD-Kerne im H.264-Decoder** (die WASM-Kerne für Entblockung, Gewichtung, Luma-Block, IDCT und Residuum gibt
     es nativ nicht): 1,3- bis 2-fach auf die Decoder-CPU [geschätzt; in WASM brachten dieselben Kerne 2,1 bis 2,8-mal weniger
     Fuel, gemessen].
  3. **PDQ nativ mit x86-SIMD** (heute skalare `[f32; 4]`-Lanes, 17,7 ms je 1080p-Frame): nur bei dichter Abtastung
     wichtig (jeder Frame: geschätzt rund ein Viertel der CPU), dort 1,2- bis 1,4-fach auf den Gesamtlauf [geschätzt].
- **Belegt** sind Wand- und CPU-Zeiten je Threadzahl, die Fuel-Anteile des H.264-Decoders in WASM und die PDQ-Zeiten.
  **Nicht belegt** sind die nativen Zeitanteile (Entropie, MC, Entblockung, Kopien), die Zahl der IDR in den Messclips und
  die Ursache des Reihenanteils bei `bbb30.mp4`. Stufe 0 (Messen) ist deshalb Voraussetzung für alles Weitere.

## 1. Ausgangslage mit belegten Zahlen

### 1.1 Clips

| Clip | Größe | Bilder | Quelle |
|---|---|---|---|
| `tears60.mov` | 1280×534, H.264 (CAVLC laut studie-rust-decoder-wasm-simd.md 2 für den 150-Frame-Ausschnitt), 60 s | 1441 | [gelesen] technik.md 2 (Tabelle) |
| `bbb30.mp4` | 1920×1080, H.264, 30 s | 902 | [gelesen] technik.md 2 |
| `hevc720.mp4` | HEVC 720p, 20 s, GOP 48 (x265 aus `bbb30.mp4`, nicht im Repo) | nicht angegeben | [gelesen] technik.md 1 |

Hinweis: technik.md Abschnitt 14 (Hinweis „Historisch“) nennt `tears60.mov` „1080p“; nach Abschnitt 2 und den Studien ist es
1280×534. Dieser Plan rechnet mit 1280×534.

### 1.2 Wanduhr und CPU je Threadzahl (1 Hash je Sekunde, nativ, 6 Kerne)

[gemessen] technik.md 1 („Parallele Teile und Messung“), je ein Lauf, Streuung nicht bestimmt. Ausgaben `cmp`-gleich zur
ffmpeg-Referenz. Spalte „Faktor“ [geschätzt] = Wand bei 1 Thread / Wand.

| Clip | Lauf | Wand (s) | CPU (s) | RSS (MiB) | Faktor |
|---|---|---|---|---|---|
| `tears60.mov` | 1 Thread (Voll-Lauf) | 17,7 | 17,7 | 39 | 1,0 |
| | 2 Threads (Teile, `SkipNonRef`) | 4,7 | 9,1 | 56 | 3,8 |
| | 4 | 2,5 | 9,4 | 91 | 7,1 |
| | 6 (Standard) | 1,9 | 9,9 | 126 | 9,3 |
| | ffmpeg-Referenz (`-cpuflags 0`, Threads) | 2,1 | 9,8 | 86 | |
| `bbb30.mp4` | 1 Thread | 18,0 | 17,9 | 112 | 1,0 |
| | 2 | 5,8 | 11,1 | 226 | 3,1 |
| | 4 | 4,2 | 11,7 | 405 | 4,3 |
| | 6 | 3,5 | 12,6 | 606 | 5,1 |
| | ffmpeg-Referenz | 3,1 | 11,2 | 148 | |
| `hevc720.mp4` | 1 Thread | 3,2 | 3,1 | 33 | 1,0 |
| | 4 | 1,1 | 3,9 | 118 | 2,9 |
| | 6 | 1,1 | 5,1 | 158 | 2,9 |
| | ffmpeg-Referenz | 1,0 | 3,8 | | |

### 1.3 Reiner Decoder gegen ffmpeg (nur Dekodieren, rohes YUV, ohne Hash)

[gemessen] studie-rust-decoder.md 4, Median aus 3, CPU (user) in s, Maschine fremdbelastet.

| Clip (Bilder) | ffmpeg C, 1 Thread | ffmpeg SIMD, 1 Thread | ffmpeg SIMD, alle Kerne (Wand) | `rust_h264`, 1 Thread | `rust_h264` / ffmpeg SIMD |
|---|---|---|---|---|---|
| tears_of_steel 1280×534 (1449) | 8,82 | 3,90 | 1,10 | 17,01 | 4,36 |
| big_buck_bunny 1080p (1902) | 16,69 | 9,28 | 2,88 | 29,89 | 3,22 |
| sintel 1920×818 (1487) | 19,73 | 11,85 | 3,16 | 34,96 | 2,95 |

Dazu [gemessen] studie-ffmpeg-rust.md 5: 12-min-Film `tears_of_steel.mov` (17 620 Bilder, 735 Hashes): ffmpeg-Kette mit
`-cpuflags 0` 114,4 s CPU, mit SIMD-Decoder 47,4 s (Faktor 2,4); der Skalierer (`swscale`, Tabellenpfad) liegt unter 1 %.
SIMD-Dekodierung liefert dort auf 32 914 Bildern bitgleiches YUV; nur die SIMD-Umrechnung nach RGB weicht ab (5.3).
HEVC: `rust_h265` einkernig 2,3- bis 2,9-mal langsamer als ffmpeg C [gemessen, plan-ohne-ffmpeg.md 7]. MPEG-2 (`xd600.mxf`,
1080i 422P): nativ voll 11,9 ms je Bild, skip 5,7 ms je Bild; CLI-Referenz mit ffmpeg 128 s CPU gegen 178 s voll
[gemessen, wasm-video.md 9a].

Hinweis: Der SIMD-Patch (`patches/rust_h264-simd.patch`) betrifft nativ nur einen Teil. In `third_party/rust_h264/src/simd/x86.rs`
sind Halbpel-Zeilen, Chroma-Bilinear und `bi_pred_avg` mit SSE2 bis AVX-512 (Laufzeitwahl) umgesetzt; Entblockung,
Gewichtung, `luma_mc_block`, IDCT und Residuum-Add werden aus `scalar.rs` übernommen bzw. sind in `residual.rs` und
`inter_pred.rs` nur für `wasm32` mit `simd128` auf die SIMD-Kerne geschaltet [gelesen].

### 1.4 WASM (Fuel, ein Kern je Instanz)

[gemessen] wasm-video.md 5a: `tears60.mov` voll 2,23·10¹¹ Fuel (27,9 s CPU), skip 1,14·10¹¹ (13,2 s CPU); `bbb30.mp4` voll
2,36·10¹¹, skip 1,38·10¹¹. Überspringen spart 40 bis 60 % Fuel (wasm-video.md 5, 5b). Mehrinstanz-Betrieb durch den Aufrufer
(`scripts/wasmrun --threads`, 16 Teile): 4 Threads 3,46-fach (tears_of_steel, 87 %) und 3,10-fach (bbb, 78 %) [gemessen,
wasm-video.md 5c].

Fuel-Anteile im skalaren H.264-Decoder (vor dem Patch) [gemessen, studie-rust-decoder-wasm-simd.md 2]:

| Bereich | 640×360 CABAC | 1080p CABAC mit B | 1280×534 CAVLC |
|---|---|---|---|
| MC Luma | 34,4 % | 18,2 % | 38,8 % |
| Gewichtung / Bi-Mittelung | 11,7 % | 21,2 % | 4,0 % |
| MC Chroma | 10,9 % | 6,1 % | 7,2 % |
| Entblockung (Kantenfilter + Bs/Rahmen) | 16,8 % | 18,7 % | 19,5 % |
| IDCT, Dequantisierung, Residuum-Add | 3,5 % | 5,1 % | 9,0 % |
| Entropie (Residual + Syntax/MV) | 9,6 % | 9,3 % | 7,5 % |
| Intra | 0,1 % | 1,5 % | 1,1 % |
| Glue (MB, Chroma, `run_slice`) | 11,7 % | 17,8 % | 12,7 % |

Nach dem Patch bleibt fast nur Kontrollfluss (Restprofil 8 der Studie: `run_slice` 14 %, MB-Glue 11 %, MV-Prädiktion 7 %,
Skip-MB 7,4 % usw.).

PDQ in WASM: 48 Fuel je Pixel, 1080p 100 M Fuel je Frame [gemessen, wasm-kern.md 9]. Bei `bbb30.mp4` voll (2,36·10¹¹ Fuel,
31 Hashes) ist PDQ rund 3,1·10⁹ Fuel, also etwa 1,3 % [geschätzt].

### 1.5 PDQ und dichte Abtastung (nativ)

- PDQ-Port je Frame (i5-8500, skalare Lanes): 640×360 1,25 ms, 1280×720 5,9 ms, 1920×1080 17,7 ms [gemessen, wasm-kern.md 9].
- Jeder Frame hashen (`--seconds-per-hash 0`), noch mit der früheren ffmpeg-Kette: `tears60.mov` 11,6 s Wand / 19,1 s CPU,
  `bbb30.mp4` 31,6 s / 34,7 s [gemessen, technik.md 2]. Mit der heutigen Rust-Kette ist jeder Frame nicht gemessen.
- Kalibrierung: Filmindex mit 1 s Abstand über 4 Filme 133 s Wand / 443 s CPU, mit jedem Frame 44 min CPU [gemessen,
  kalibrierung.md 11.1; Zeitpunkt und Kette dort nicht eindeutig angegeben, nicht geprüft].

### 1.6 Embeddings

SigLIP (`candle` 0.11, `Device::Cpu`, f32, Stapel 16, `src/embed.rs`): etwa 0,45 s je Frame [gemessen, technik.md 7 und 8,
synthetische Videos]. Das ist um ein Vielfaches mehr als das Dekodieren eines gewählten Frames (heute etwa 9,9 s CPU für
61 Hashes bei `tears60.mov`, also 0,16 s CPU je gewähltem Frame einschließlich der übersprungenen Zwischenbilder
[geschätzt]). Das Embedding läuft im Hauptthread im `on_frame`-Rückruf (`embed_video_with`) [gelesen].

### 1.7 Wo geht die Zeit hin

| Anteil | 1 Hash/s (Standard) | jeder Frame | Beleg |
|---|---|---|---|
| Demux, Lesen (`pread` je Paket, Puffer wiederverwendet) | klein | klein | [gelesen] `decoder.rs::load`; nativ nicht gemessen; WASM: Teile erhöhen gelesene Bytes nur um 1,5 bis 2,6 % (wasm-video.md 5c) |
| `hevc::scan` je Teil (nur HEVC) | spürbar: CPU 3,1 → 5,1 s bei 6 Threads | ebenso | [gemessen] technik.md 1, Ursache nicht einzeln gemessen |
| Entropie (CABAC/CAVLC) | etwa 7 bis 10 % des Decoders | ebenso | [gemessen] nur WASM-Fuel; nativ nicht geprüft |
| Bewegungskompensation inkl. Gewichtung | etwa 50 bis 60 % des Decoders (skalar) | ebenso | [gemessen] WASM-Fuel; nativ nicht geprüft |
| Entblockung | etwa 17 bis 20 % | ebenso | [gemessen] WASM-Fuel; nativ nicht geprüft |
| IDCT, Dequantisierung, Residuum | 3,5 bis 9 % | ebenso | [gemessen] WASM-Fuel |
| Glue, Kontrollfluss | 12 bis 18 % | ebenso | [gemessen] WASM-Fuel |
| Speicher: Nullen und Kopieren der Ebenen je Bild | geschätzt 3 bis 8 % | ebenso | [gelesen] Code (4.4), [geschätzt] Anteil |
| YUV → RGB (Tabellenpfad) | unter 1 % | 1 bis 2 % | [gemessen] studie-ffmpeg-rust.md 5.2 für ffmpeg; Rust-Port nicht einzeln gemessen |
| Lanczos-Skalierer (`--downsample`, Embeddings 224×224) | nicht gemessen | nicht gemessen | nicht geprüft |
| PDQ | etwa 1,5 % (61 × geschätzt 4,4 ms bei 1280×534) | etwa 25 % (1441 × 4,4 ms ≈ 6,3 s neben 17,7 s Dekodieren) | [geschätzt] aus wasm-kern.md 9 (5,9 ms bei 720p, nach Pixeln umgerechnet) |
| SigLIP (nur Embedding-Befehle) | dominiert (0,45 s je Frame) | dominiert | [gemessen] technik.md 7 |

Die nativen Anteile des Decoders sind **nicht belegt**; die WASM-Fuel-Anteile sind nur ein Hinweis (andere Kostenrelationen,
vor dem Patch). Messung: Stufe 0 (Abschnitt 5).

## 2. Interpretationen von „20-fach“

Die Tabelle rechnet je Lesart mit den Zahlen aus Abschnitt 1. „Bitgleich erreichbar“ meint: ohne Lockerung der
Randbedingung, mit den Hebeln aus Abschnitt 3 und 4.

| # | Baseline | Workload | Ziel bei 20-fach | Heute | Bitgleich erreichbar? |
|---|---|---|---|---|---|
| A | eigene Kette, `--threads 1` (Voll-Lauf) | `tears60.mov`, 1 Hash/s | 0,89 s | 1,9 s (9,3-fach) | **plausibel**: mit etwa 20 bis 24 Kernen allein durch Teile (3.3), oder auf 6 Kernen mit Decoder-Hebeln, die die CPU um etwa das 2-Fache senken (3.5) |
| A' | wie A | `bbb30.mp4` | 0,9 s | 3,5 s (5,1-fach) | **unplausibel ohne neue Parallelitätsebene**: der Reihenanteil (etwa 2,3 s, 3.3) begrenzt Teile auf rund 7,7-fach; mit Frame-Threads im Decoder oder mehr IDR-Grenzen offen |
| B | ffmpeg-Referenz (`-cpuflags 0`, Threads), gleiche Maschine | 1 Hash/s | 0,1 s (`tears60.mov`) | 2,1 s → 1,9 s | **nicht plausibel**: ein Decoder auf ffmpeg-SIMD-Niveau braucht 3,9 s CPU für alle 1449 Bilder; mit Überspringen und 6 Kernen etwa 0,35 bis 0,5 s, also 4- bis 6-fach [geschätzt] |
| C | ffmpeg C, 1 Thread, nur Dekodieren (8,82 s) | Dekodieren `tears_of_steel` 1449 Bilder | 0,44 s | Kette 1,9 s (mit Hashen) | **grenzwertig**: SIMD-Niveau (2,3-fach) × 6 Kerne (etwa 5-fach) × Überspringen (etwa 1,9-fach) ergibt rechnerisch etwa 22-fach, setzt aber einen Decoder auf ffmpeg-SIMD-Niveau voraus |
| D | `rust_h264` 1 Thread gegen ffmpeg SIMD alle Kerne | nur Dekodieren | | 15,5-fach (tears), 10,4-fach (bbb) | Das ist eine **Messung der Lücke**, kein Ziel; wahrscheinlich die Grundlage der Aussage (Frage 7.1) |
| E | einkernig, ein Video nach dem anderen | Bestand vieler Videos (`index build`) | 20-fach Durchsatz | Videos nacheinander, je Video Teile | **plausibel ab etwa 24 Kernen** durch mehrere Videos gleichzeitig (3.4, Ebene 7); auf 6 Kernen nicht |
| F | eigene Kette einkernig | jeder Frame (`--seconds-per-hash 0`) | | nicht gemessen | Überspringen bringt hier nichts (jedes Bild ist gewählt); PDQ wird groß; auf 6 Kernen etwa 6- bis 9-fach [geschätzt], 20-fach erst mit mehr Kernen |
| G | heutige Kette | Embeddings (SigLIP) | | 0,45 s je Frame | bitgleich nur durch Parallelität über Videos oder Frames, wenn `candle` die Summenreihenfolge nicht von der Threadzahl abhängig macht (nicht geprüft); ein anderes GEMM, int8 oder GPU ändern die Vektoren |
| H | WASM, eine Instanz | 1 Hash/s | | Fork: 2,1 bis 2,8-mal weniger Fuel gemessen | in einer Instanz **nicht plausibel** (Restprofil fast nur Glue, Studie 8); nur Mehrinstanz-Betrieb durch den Aufrufer |

Gelockerte Lesarten (Hardware-Dekodierung, Dekodieren auf kleinerer Auflösung, nur I-Bilder, DC-only, ohne Entblockung) würden
20-fach und mehr leicht ermöglichen, ändern aber Pixel und damit Hashes. Sie sind ausgeschlossen (Randnotiz 4.9).

## 3. Parallelisierungs-Analyse (Schwerpunkt)

### 3.1 Was heute parallel läuft und was einkernig [gelesen]

**Parallel:**

- **Teile je IDR** (`src/ingest.rs`, Modul `parts`): `K = PARTS_PER_THREAD · threads = 4 · threads` Teile, `threads`
  Arbeiter in `std::thread::scope`, Arbeitsverteilung über `AtomicU32` (aufsteigende Teilnummer), je Arbeiter eine eigene
  `FileSource` (`pread`), gemeinsamer `&Track`. Jeder Teil läuft im Modus `Mode::SkipNonRef` (`run_part`). Grenzen setzt
  `decoder.part_range` (H.264 an IDR, HEVC an IRAP mit Vorlauf, MPEG-2 mit Vorlauf).
- **Bilder für `on_frame`** (Embeddings, `--downsample`-Bilder): je Teil ein `sync_channel(IMAGES_PER_PART = 2)`, der
  Hauptthread liest in Teilreihenfolge; Arbeiter dürfen höchstens `window = 2 · threads` Teile vorauslaufen.
- **Standard-Threads**: `min(Kerne, 8)` (`MAX_DEFAULT_THREADS`), über 1920×1080 höchstens 4 (`MAX_THREADS_LARGE_FRAMES`).
- **`eval`**: Clips parallel (`-j`, `src/eval.rs` mit `std::thread::scope`), je Clip einkernig (`Decode::default()`).
- **Embedding-Index-Suche**: Threads über Videos (`src/embindex.rs`, ab 2·10⁷ Arbeitseinheiten).
- **`candle`**: hängt laut `Cargo.lock` an `gemm` und `rayon`; wie viele Threads die Matrixprodukte nutzen, ist nicht geprüft.
- **WASM**: keine Threads im Modul; Mehrinstanz-Betrieb durch den Aufrufer (`scripts/wasmrun --threads`, wasm-video.md 5c).

**Einkernig:**

- `--threads 1`, Filme unter `MIN_PACKETS_FOR_PARTS = 600` Paketen, Filme mit nur einem IDR (ein nicht leerer Teil).
- Bibliotheksaufrufe `hash_video`, `embed_video` (Standard `Decode::default()`, also 1 Thread), damit auch `eval` je Clip.
- Rückfall: scheitert ein Teil, läuft der ganze Film noch einmal einkernig im Voll-Modus (`parts::fallback`).
- Öffnen und Demux (`demux::open_with`) einmal im Hauptthread; bei PS/TS ist das ein Durchlauf über die Datei.
- `hevc::scan` läuft in **jedem** Teil über **alle** Pakete (`hash_track_inner`, Zweig `Codec::Hevc`); bei 24 Teilen also
  24-mal. Ebenso liest `check_rank_based` bei Feldbildern die ganze Pakettabelle je Teil.
- In jedem Decoder ist das Dekodieren eines Teils seriell: `rust_h264` über `OrderedDecoder` (der vorhandene
  `ThreadedDecoder` in `third_party/rust_h264/src/threading.rs` wird nicht benutzt), `rust_h265` ohne `with_threads`
  (absichtlich, `hevc.rs` Kopf), `filmcraft-mpeg2v` ohne `rayon` (entfernt, ORIGIN.md Punkt 2).
- Hashen, YUV→RGB und Skalieren laufen im selben Thread wie das Dekodieren des Teils (`emit` in `pipeline.rs`).
- `index build` und `embed-index build`: Videos nacheinander (`src/main.rs`, Schleifen `for (i, video) in videos.iter()`),
  je Video Teile. `compare`: Anfrage und Ziel nacheinander.
- Embedding im Hauptthread (`on_frame`), Alignment (`oxiframe-core/src/align.rs`) und Index-Anfrage ohne eigene Threads.

### 3.2 Warum 1 → 2 Threads superlinear ist (3,8-fach statt höchstens 2-fach)

`--threads 1` ruft `run_full` mit `Mode::Full` auf (`run_chain` in `src/ingest.rs`); ab 2 Threads laufen die Teile in
`Mode::SkipNonRef`. Damit fallen nicht gewählte Nicht-Referenzbilder weg: `tears60.mov` dekodiert im Überspring-Modus
562 von 1449 Paketen (wasm-video.md 5) [gemessen]. Die CPU-Zeit halbiert sich (17,7 → 9,1 s). Bezogen auf diese CPU ist
2 Threads nahezu ideal: 9,1 / 2 = 4,55 s gegen 4,7 s gemessen (97 %) [geschätzt]. Die Spalte „Faktor“ in 1.2 vermischt also
zwei Hebel: **Überspringen (etwa 1,9-fach) und Teile**. Effizienz der Teile allein (CPU / (N · Wand)):

| Clip | N = 2 | N = 4 | N = 6 |
|---|---|---|---|
| `tears60.mov` | 97 % | 94 % | 87 % |
| `bbb30.mp4` | 96 % | 70 % | 60 % |
| `hevc720.mp4` | | 89 % | 77 % (CPU steigt durch `hevc::scan` je Teil) |

[geschätzt aus 1.2]. Die CPU-Summe steigt mit N (tears 9,1 → 9,9 s; bbb 11,1 → 12,6 s). Mögliche Ursachen: Speicherbandbreite
und Cache (jeder Teil hat eigene DPB, RSS wächst um etwa 100 MiB je Thread bei bbb), Turbo-Takt, Vorlauf je Teil. Nicht
gemessen.

### 3.3 Amdahl-Rechnung mit den belegten Zahlen

Modell [geschätzt]: Wand(N) = a + b / N für N ≥ 2 (Teile im Überspring-Modus); a ist der nicht parallele Anteil (Öffnen,
größter Teil, Ungleichheit, Zusammensetzen), b die parallele Arbeit. Aus N = 2 und N = 6 bestimmt, mit N = 4 geprüft:

| Clip | a | b | Vorhersage N = 4 (gemessen) | Grenze Wand N → ∞ | Faktor gegen `--threads 1` bei N = 16 / 64 / ∞ |
|---|---|---|---|---|---|
| `tears60.mov` | 0,5 s | 8,4 s | 2,6 s (2,5 s) | 0,5 s | 17 / 28 / 35 |
| `bbb30.mp4` | 2,35 s | 6,9 s | 4,1 s (4,2 s) | 2,35 s | 6,6 / 7,4 / 7,7 |

Folgerungen [geschätzt, Annahmen: Modell gilt über N = 6 hinaus, `--threads N` ausdrücklich gesetzt (sonst höchstens 8),
genug IDR für 4·N Teile, keine Bandbreitengrenze, je ein Lauf als Grundlage]:

- `tears60.mov` erreicht 20-fach gegen `--threads 1` bei etwa N = 22 bis 24 (0,5 + 8,4 / 24 = 0,85 s).
- `bbb30.mp4` erreicht mit Teilen allein höchstens etwa 7,7-fach. Der Reihenanteil a = 2,35 s spricht für wenige, ungleich
  lange Teile; 902 Pakete auf 24 Teile und vermutlich wenige IDR (Fachwissen, nicht am Clip geprüft: x264 setzt IDR
  standardmäßig höchstens alle 250 Bilder und an Szenenwechseln; die IDR-Zahl von `bbb30.mp4` ist **nicht geprüft**). Der größte Teil bestimmt die Wanduhr.
- Für 2-Stunden-Filme ist a relativ kleiner (viele IDR), die Effizienz liegt dann eher bei den WASM-Messungen (78 bis 87 %
  bei N = 4) [gemessen, wasm-video.md 5c].

### 3.4 Weitere Parallelitätsebenen

Je Ebene: Gewinn (geschätzt), Mindest-Kernzahl, Speicher, Bitgleichheits-Argument, Aufwand, WASM.

| # | Ebene | Gewinn (geschätzt) | Kerne | Speicher | Bitgleichheit | Aufwand | WASM |
|---|---|---|---|---|---|---|---|
| 1 | **Pipeline Dekodieren → YUV→RGB/Skalieren → PDQ in getrennten Threads** je Teil | 1 Hash/s: unter 3 % (Umrechnen und PDQ sind dort klein); jeder Frame: bis etwa 1,3-fach im einkernigen Fall; mit Teilen auf voll belegten Kernen fast 0 (die Arbeit verschiebt sich nur) | ≥ 2, lohnt nur bei freien Kernen | ein bis zwei YUV-Bilder je Stufe (1080p etwa 3 MiB je Bild) | **sicher**: jede Stufe ist eine reine Funktion eines Bildes; Reihenfolge über Bildnummer `n` (wie heute `hashed.sort_by_key`) | S bis M | nein (keine Threads) |
| 2 | **PDQ- und Skalierer-Pässe in Streifen** (Zeilen beim Filter entlang x, Spalten entlang y) | wie 1; sinnvoll nur für einkernige Läufe mit dichter Abtastung | ≥ 2 | gering | **sicher, wenn jede Zeile/Spalte vollständig in einem Thread gerechnet wird**: `pdq_fast.rs` rechnet je Zeile/Spalte eine eigene sequentielle f32-Summe; Zeilen sind voneinander unabhängig. Nicht erlaubt: eine Summe über Threads aufteilen. Der Median und die 16×16-DCT bleiben seriell | M | nein |
| 3 | **Frame-Threads im H.264-Decoder** (`rust_h264::threading::ThreadedDecoder`, vorhanden) | für Filme mit wenigen IDR (bbb30, Ein-IDR-Filme, kurze Filme unter 600 Paketen): laut Studie 2,0 bis 2,5-fach mit 4 Threads [gemessen, studie-rust-decoder.md 4, `rust_h264 t4`]; zusammen mit Teilen auf 6 Kernen bei bbb30 etwa 1,3- bis 1,7-fach [geschätzt] | ≥ 2 | eigene DPB geteilt, weniger als ein Teil je Thread (etwa 100 MiB je Thread bei 1080p) | laut Modulkommentar bitgleich zum seriellen Decoder (gleiche DPB-Reihenfolge, Zeilen-Synchronisation); **Ausnahme**: bei MB-Fehlern verdeckt er statt abzubrechen; die Kette bricht heute bei jedem Decoderfehler ab, das muss erhalten bleiben (Fehler aus dem Thread an die Kette geben). Zusammenspiel mit `SkipNonRef`, `decode_nal_with_meta` und den Etiketten nicht geprüft | M bis L | nein (braucht `std::thread`) |
| 4 | **Slice-Threads H.264** | nur bei Strömen mit mehreren Slices je Bild (x264 Standard: ein Slice, nicht geprüft für den Bestand); bis N-fach auf Entropie und Rekonstruktion je Bild | ≥ 2 | gering | Rekonstruktion je Slice unabhängig (Intra-Prädiktion endet an Slice-Grenzen); **Entblockung läuft über Slice-Grenzen** (außer `disable_deblocking_filter_idc = 2`), muss also nach allen Slices oder zeilenweise synchronisiert folgen | L (nicht in `rust_h264` vorhanden) | nein |
| 5 | **HEVC: Frame-Threads und WPP** (`rust_h265::Decoder::with_threads`, `wavefront.rs`) | WPP nur bei Strömen mit `entropy_coding_sync_enabled_flag` (ob x265 WPP standardmäßig setzt und wie oft es im Bestand vorkommt: Fachwissen, nicht geprüft); Frame-Threads allgemein; Gewinn nicht gemessen | ≥ 2 | DPB geteilt | Crate gibt Bitgleichheit an (Studie: 173 von 188 FATE-Vektoren bitgleich, seriell geprüft); Thread-Pfad gegen seriellen Pfad nicht geprüft | M (Kette anschließen, `hevc_frame_count`-Prüfung beibehalten) | nein |
| 6 | **`hevc::scan` einmal statt je Teil** (`Arc<Scan>` teilen) | **Stufe 1: verworfen, `hevc::scan` kostet 0,01 % der CPU (11.3).** Ursprüngliche Schätzung: `hevc720.mp4`: CPU 5,1 → etwa 3,1 s bei 6 Threads; Wand gering, da 1,1 s schon nahe der Grenze; bei langen HEVC-Filmen größer | entfällt | ein Scan (je Paket ein kleiner Eintrag) | **sicher**: der Scan ist eine reine Funktion der Datei; heute wird er je Teil identisch berechnet | S bis M (Pipeline-Schnittstelle) | ja (Aufrufer übergibt den Scan oder rechnet ihn je Instanz) |
| 7 | **Mehrere Videos gleichzeitig** bei `index build`, `embed-index build`, `compare` (Anfrage und Ziel) | Durchsatz nahe linear in den Kernen, wenn viele Videos anstehen; auf 6 Kernen gegen heute etwa 1,2- bis 1,7-fach (füllt die Lücke der Effizienz 60 bis 87 %) [geschätzt] | ≥ 2 | Summe der Teile: bei 1080p etwa 100 MiB je Thread (bbb30: 606 MiB bei 6 Threads); Gesamtzahl der Arbeiter begrenzen statt Videos × Threads | **sicher**: `IndexBuilder::add_video` in der Reihenfolge der Kommandozeile aufrufen (Ergebnisse puffern und nach Videonummer einfügen), dann ist der Index byte-gleich | M | ja, durch den Aufrufer (Instanzen) |
| 8 | **Teile feiner und mehr Threads**: `MAX_DEFAULT_THREADS = 8` aufheben, `K` an die Filmlänge koppeln | auf 16 bis 64 Kernen nach 3.3 (tears60: 17- bis 28-fach gegen `--threads 1`); begrenzt durch IDR-Abstand | ≥ 8 | etwa 100 MiB je Thread bei 1080p, bei 4K-HEVC Annahme etwa 4-fach | sicher (Teile sind heute schon bitgleich belegt, `tests/cli_threads.rs`) | S | ja (mehr Instanzen) |
| 9 | **Parallele Lesezugriffe** | heute schon: je Arbeiter eine `FileSource`, `pread` | entfällt | entfällt | sicher | entfällt | Aufrufer |
| 10 | **MPEG-2 Slice-Zeilen parallel** (`rayon` war im Original vorhanden) | bis etwa N-fach je Bild, MPEG-2 hat je Makroblockzeile ein Slice [Fachwissen, nicht geprüft am Code] | ≥ 2 | gering | laut ORIGIN.md „Ergebnis ist ohnehin gleich“; nicht geprüft | M (Threads ohne neue Abhängigkeit oder `rayon` wieder aufnehmen, Entscheidung) | nein |
| 11 | **Embedding parallel zum Dekodieren** | heute schon teilweise: Arbeiter laufen bis zu `2 · threads` Teile voraus, während der Hauptthread einbettet; SigLIP dominiert (0,45 s je Frame) | entfällt | Fenster wie heute | Vektoren gleich, solange `candle` gleich rechnet | entfällt | entfällt |

### 3.5 Wie weit kommt man mit Parallelität allein, und was ist zusätzlich nötig

**6 Kerne** [geschätzt]: `tears60.mov` ist mit 87 % Effizienz schon nahe am Ende; mehr Parallelität bringt dort höchstens
etwa 1,15-fach (1,9 → 1,65 s), zusammen 10,7-fach gegen `--threads 1`. `bbb30.mp4` könnte mit Frame-Threads (Ebene 3) von
3,5 s auf etwa 2,1 bis 2,7 s kommen (6,7- bis 8,6-fach). **20-fach ist auf 6 Kernen allein durch Parallelität nicht
erreichbar.**

**16 und 64 Kerne** (nur `tears60.mov`-Modell aus 3.3, Annahmen dort): 17-fach bei 16, 28-fach bei 64 Kernen gegen
`--threads 1`. Bei `bbb30.mp4` ohne neue Ebene 6,6- bzw. 7,4-fach; mit Frame-Threads unbekannt (nicht gemessen).

**Was zusätzlich nötig wäre** für 20-fach auf 6 Kernen (gegen `--threads 1`, `tears60.mov`): Wand 0,89 s statt 1,9 s, also
die CPU-Summe von 9,9 s auf etwa 4,6 s senken (Faktor 2,1) [geschätzt]. Möglich als Produkt aus

| Hebel (Abschnitt 4) | Faktor auf die CPU (geschätzt) |
|---|---|
| native SIMD-Kerne im H.264-Decoder (4.1) | 0,5 bis 0,77 |
| Kopien und Nullen je Bild vermeiden (4.4) | 0,92 bis 0,97 |
| Build: LTO, `codegen-units = 1` (4.7) | 0,9 bis 1,0 |
| Referenzbilder hinter dem letzten gewählten Bild vor einem IDR überspringen (4.3) | 0,8 bis 1,0 (hängt am IDR-Abstand) |
| zusammen | 0,33 bis 0,75 |

Mit der günstigen Seite der Spanne ist 20-fach auf 6 Kernen erreichbar, mit der ungünstigen nicht (etwa 12-fach). Das ist
eine Spanne aus Schätzungen; die Decoder-Gewinne müssen erst gemessen werden (Stufe 2). Gegen die ffmpeg-Referenz (Lesart B)
bliebe es in jedem Fall bei etwa 1,5- bis 3-fach auf 6 Kernen [geschätzt].

## 4. Hebel ohne zusätzliche Kerne

### 4.1 SIMD im H.264-Decoder (nativ)

- **Wo**: `third_party/rust_h264/src/simd/x86.rs` (vorhanden: Halbpel-Zeilen, `chroma_bilinear_block`, `bi_pred_avg`, SSE2 bis
  AVX-512 mit `is_x86_feature_detected!`); fehlend nativ: `deblock_luma_lines`, `deblock_chroma_lines`, `weighted_*`,
  `luma_mc_block`, `inverse_dct_4x4/8x8`, `add_residual_row`, `put_pred_residual_row` (die WASM-Fassungen stehen in
  `simd/wasm.rs`) [gelesen].
- **Gewinn**: 1,3- bis 2-fach auf die Decoder-CPU [geschätzt]. Begründung: In WASM brachten diese Kerne zusammen mit den
  Zeilenkernen 2,1 bis 2,8-mal weniger Fuel und 1,7 bis 2,25-mal weniger Zeit (studie-rust-decoder-wasm-simd.md 6); nativ
  sind die Zeilenkerne schon SIMD, also bleibt weniger übrig. Obergrenze: `rust_h264` ist 2,95 bis 4,36-mal langsamer als
  ffmpeg SIMD (1.3).
- **Bitgleichheit**: Ganzzahl-Arithmetik; die Kerne müssen gegen `scalar.rs` bitgleich sein. Das Prüfgerüst gibt es
  (`kernels_match_scalar` in `simd/mod.rs`, WASM-Selbsttest `simd/selftest.rs`). Risiko gering bis mittel (Randfälle der
  Clip-Funktionen).
- **Aufwand**: M (eine bis zwei Wochen, Vorlage ist der WASM-Kern). **WASM**: dort schon vorhanden.
- Alternative: portable `std::simd` (Feature `portable-simd`, nur nightly) für beide Ziele; nicht empfohlen (Nightly).

### 4.2 Entropie-Decoder (CABAC/CAVLC)

Etwa 7 bis 10 % des Fuels [gemessen, WASM]. Sequentiell, nicht SIMD-tauglich (Studie 8). Möglich ist nur engere Bit-Lesung
(Puffer mit 64 Bit, weniger Grenzprüfungen): 1,0- bis 1,05-fach auf den Gesamtlauf [geschätzt]. Bitgleich (Syntax ist
normativ). Aufwand M. Niedrige Priorität.

### 4.3 Überspringen (bitgleich)

- **Heute**: `SkipNonRef` überspringt nicht gewählte Bilder, deren Slices alle `nal_ref_idc == 0` haben (`decoder.rs`,
  `H264Decoder::decode`); HEVC nur `*_N`-Bilder der höchsten zeitlichen Schicht (`scan.skippable`); MPEG-2 reine B-Bilder
  [gelesen].
- **Neu, bitgleich möglich**: Referenzbilder, die kein gewähltes Bild mehr braucht, also alle Bilder zwischen dem letzten
  gewählten Bild und dem nächsten IDR (beziehungsweise dem Ende des Teils). Ein IDR leert die DPB, danach greift kein Bild
  mehr auf sie zu. Bei MPEG-2 analog bis zur nächsten geschlossenen GOP. Gewinn hängt an IDR-Abstand G und Abtastabstand N:
  etwa N / (2·G) der Bilder, also bei G = 48 und N = 24 bis 25 %, bei G = 250 etwa 5 % [geschätzt].
- **Risiko**: Das Weglassen von Referenzbildern erzeugt Lücken in `frame_num`; der Decoder füllt sie (`dpb.rs`, Erzeugen
  nicht benutzter Bilder) oder meldet Fehler. Das Ausgabeverhalten (Umordnungspuffer) vor dem IDR muss gleich bleiben. Die
  vorhandene Prüfung „alle gewählten Bilder ausgegeben“ (`pipeline.rs`) führt bei Fehlern zu `decode:` statt zu falschen
  Hashes. Aufwand M. WASM: ja.
- **Nicht bitgleich** und daher ausgeschlossen: nur I-Bilder, Entblockung abschalten (auch bei Nicht-Referenzbildern, die
  gewählt sind, ändert das die Pixel).

### 4.4 Speicher, Allokationen und Kopien je Bild [gelesen]

- `rust_h264`, `decode_slice`/`run_slice`: je Bild neue, mit Nullen gefüllte Ebenen (`vec![0u8; …]` für Y, U, V) und rund
  20 Felder je Makroblock (`nc_luma`, `mv_store_l0`, `mb_info` usw.).
- `make_decoded_picture`: kopiert die Ebenen für die DPB (`ps.frame.y.clone()` usw.), auch wenn das Bild danach nur
  ausgegeben wird.
- Ausgabe: das `Frame` wird zu `Decoded`; bei 10 Bit H.264 wandelt `to_decoded` jede Ebene (`samples_10bit`) für **jedes**
  ausgegebene Bild, auch wenn es nicht gewählt ist.
- Pipeline: bei Beschnitt, allgemeinem Pfad und Skalierung kopiert `region` die Ebenen je gewähltem Bild; mit `on_frame`
  kopiert der Teil jedes Bild (`rgb.to_vec()`) in den Kanal.
- **Gewinn**: 3 bis 8 % CPU [geschätzt: bei 1080p etwa 6 MB Schreiben und Kopieren je Bild neben etwa 15,7 ms Dekodieren je
  Bild (29,89 s / 1902 Bilder, 1.3)]; mit vielen Threads eher mehr, weil Speicherbandbreite geteilt wird (CPU-Summe steigt mit
  N, 3.2). Puffer-Pool für Ebenen und MB-Felder, Ausgabe als Verweis statt Kopie, 10-Bit-Wandlung nur für gewählte Bilder.
- **Bitgleichheit**: sicher, solange jeder Puffer vor dem Lesen vollständig beschrieben wird (das Nullen kann Lesefehler
  verdecken: Test mit vorbelegtem Muster wie bei PDQ, wasm-kern.md 9 Punkt 5). Aufwand S bis M. WASM: ja (dort kostet
  `memory.fill` 1 Fuel je Byte, wasm-kern.md 9).

### 4.5 YUV→RGB und Lanczos-Skalierer

- Tabellenpfad (`yuv.rs`) und allgemeiner Pfad (`swscale.rs`) sowie `scale.rs` (horizontal `h_scale`, vertikal `v_sum`) sind
  Ganzzahl-Arithmetik; die Filterkoeffizienten entstehen einmal je Film (`init_filter`, eigenes `sin_det`) [gelesen].
- Gewinn bei 1 Hash/s unter 1 % (1.7); bei jedem Frame und bei `--downsample`/224×224 nicht gemessen.
- Ganzzahl-SIMD mit gleicher Rundung ist bitgleich möglich (die Abweichung von ffmpegs SIMD-Pfad liegt an anderen
  Filtertabellen und Rundungen, studie-ffmpeg-rust.md 4.3, nicht an SIMD an sich). Aufwand M. WASM: ja (simd128).
  Priorität erst nach Messung.

### 4.6 PDQ

- `crates/oxiframe-core/src/pdq_fast.rs`: Lanes als `v128` nur bei `wasm32` + `simd128`, sonst `[f32; 4]` [gelesen]. Ob LLVM die
  Lanes nativ in SSE-Befehle übersetzt, ist nicht geprüft.
- Explizite x86-Kerne (`_mm_add_ps`, `_mm_mul_ps`, `_mm_div_ps`; je Lane genau eine IEEE-Operation, kein FMA) sind bitgleich zum
  Port; mit AVX 8 Lanes. Gewinn auf PDQ 1,5- bis 3-fach [geschätzt]; auf den Gesamtlauf bei jedem Frame 1,1- bis 1,3-fach,
  bei 1 Hash/s unter 1 % [geschätzt].
- **Risiko**: FMA-Kontraktion darf nicht entstehen (Rust kontrahiert nicht von selbst; `target-cpu=native` erlaubt FMA-Befehle,
  aber nur bei ausdrücklicher Verwendung). Prüfung wie in wasm-kern.md 9 („Prüfung der Bitgleichheit“, 5 000 Zufallsbilder,
  echte Frames, Byte-Stellen). Aufwand S bis M.

### 4.7 Compiler und Build

- `Cargo.toml`: für native Release-Builds kein `lto`, kein `codegen-units` gesetzt (nur das Profil `wasm` hat `lto = true`,
  `codegen-units = 1`, `opt-level = 3`) [gelesen]. Gewinn 0 bis 10 % [geschätzt]. Bitgleich (ganzzahlige Rechnung unverändert,
  f32-Reihenfolge bleibt; Rust ordnet Gleitkomma nicht um). Aufwand S, Bauzeit steigt.
- `target-cpu=native`: nicht für verteilte Binaries; `rust_h264` wählt SIMD-Stufen schon zur Laufzeit. PGO: nur mit eigener
  Entscheidung (zusätzliche Werkzeuge `llvm-profdata`, nicht installiert prüfen), Gewinn 5 bis 15 % [geschätzt].

### 4.8 Container und IO

- Lesen je Paket über `pread` in einen wiederverwendeten Puffer (`H264Decoder::load`), je Arbeiter eine `FileSource` [gelesen].
  mmap brächte nativ wenig (Seitencache), Gewinn unter 2 % [geschätzt]. WASM: nicht anwendbar (Import `read_at`).
- `hevc::scan` je Teil: siehe 3.4 Ebene 6. Demux einmal je Film (MP4/MKV/MXF Tabelle; PS/TS Durchlauf, ab 256 MiB mit
  gespeichertem Index für WASM).

### 4.9 Randnotiz: gelockerte Optionen (ausgeschlossen)

Hardware-Dekodierung (VAAPI, NVDEC), Dekodieren mit verkleinerter IDCT oder nur DC-Koeffizienten, Skalieren vor dem
Dekodieren, Weglassen der Entblockung, nur I-Bilder, SIMD-Umrechnung nach RGB wie ffmpeg ohne `-cpuflags 0`, anderes GEMM für
SigLIP: alle ändern Pixel, Hashes oder Vektoren. Sie würden 20-fach und mehr leicht ermöglichen, stehen aber gegen die
Randbedingung und werden hier nicht weiter verfolgt.

## 5. Messplan (ohne Python)

**Metriken:** Wanduhr (s), CPU = user + sys (s), Bilder je Sekunde (dekodierte Pakete / CPU-s und gewählte Bilder / Wand-s),
Spitzen-RSS (MiB), in WASM Fuel (exakt) und Fuel je Bild. Hauptgröße für Hebel ohne Threads: CPU; für Parallelität: Wand.

**Bedingungen:** leere Maschine (`/proc/loadavg` unter 0,5 vor jedem Lauf, sonst warten); die Messung eines anderen Agenten
nicht stören; je Variante 5 Läufe, Median und Spannweite; warmer Seitencache (ein Vorlauf verworfen); gleiche Binärdatei und
`CARGO_TARGET_DIR` je Vergleich.

**Clips:** `tears60.mov` (1280×534, H.264), `bbb30.mp4` (1080p, H.264), `hevc720.mp4` (neu erzeugen, nicht im Repo), dazu ein
MPEG-2-Clip und für Stufe 3 ein langer Film (`tears_of_steel.mov` 12:14, in den Studien unter `testdata/blender/`, in diesem Arbeitsbaum nicht vorhanden). Je Clip: `--threads 1, 2, 4, 6`,
`--seconds-per-hash 1` und `0`, mit und ohne `--downsample 224`.

**Werkzeuge:**

1. `/usr/bin/time -f "%e %U %S %M"` für Wand, user, sys, RSS.
2. `perf` ist vorhanden (`/usr/bin/perf`): `perf stat -e task-clock,cycles,instructions,cache-misses` und
   `perf record -g --call-graph dwarf` auf einem Release-Build mit Debug-Symbolen (`CARGO_PROFILE_RELEASE_DEBUG=true`, eigenes
   Zielverzeichnis); Auswertung mit `perf report --stdio --no-children --sort symbol` und `awk`/`sort` nach Bereichen
   (MC, Entblockung, Entropie, IDCT, Kopien `memcpy`/`memset`, PDQ, YUV→RGB, Scan).
3. IDR-Zahl und Teilegrößen: `OXIFRAME_VERBOSE=1` meldet heute Threads, Teile und Rückfall; ergänzen (Stufe 0, kleine
   Codeänderung) um Paketbereich und Laufzeit je Teil. Ohne Codeänderung: `oxiframe-video --stats`.
4. Optional ein Cargo-Feature `profile` in `oxiframe-video` mit `Instant`-Zählern je Phase (Demux, Dekodieren, Umrechnen,
   Skalieren, PDQ), standardmäßig aus. `rust_h264` hat ein Feature `profile` (Phasenzähler, `src/profile.rs`), das aber
   `pprof` als Abhängigkeit zieht; für die Kette nur die Zeitzähler nutzen oder `perf` vorziehen (Entscheidung).
5. WASM: `scripts/wasmrun` mit Fuel (exakt, lastunabhängig).

**Auswertung:** Textdateien je Lauf, Median mit `sort -n | awk`; Tabelle wie 1.2 und 1.7 mit nativen Anteilen.

## 6. Stufen mit Abbruchkriterien

Prüfung der Bitgleichheit in jeder Stufe: `cargo test --release --workspace` (Golden `tests/golden.rs`, `tests/cli_chain.rs`,
`tests/cli_threads.rs`, `tests/video_*.rs`, `tests/hash_frames.rs`), `scripts/compare-films.sh` auf den Blender-Filmen
(CLI einkernig und parallel gegen `oxiframe-ffmpeg-ref`), WASM über `scripts/wasmrun --ref`, dazu `tests/reference.rs` mit
`THREATEXCHANGE_DIR` vor jeder Freigabe.

| Stufe | Inhalt | Erwartung | Abbruch | Aufwand |
|---|---|---|---|---|
| 0 Messen | Messplan 5; native Anteile; IDR-Zahl und Teilegrößen; jeder Frame mit der Rust-Kette; `hevc::scan` je Teil einzeln | Tabelle 1.7 mit nativen Werten; Ursache von a = 2,35 s bei `bbb30.mp4` | keiner (Voraussetzung); falls MC + Entblockung nativ unter 30 % liegen, Stufe 2 neu bewerten | 2 bis 4 Tage |
| 1 Billige Hebel | LTO/`codegen-units` (4.7), Puffer-Pool und Kopien (4.4), `hevc::scan` teilen (3.4/6), `MAX_DEFAULT_THREADS` prüfen (3.4/8), mehrere Videos bei `index build` (3.4/7) | CPU 5 bis 15 % weniger; HEVC-CPU bei 6 Threads etwa wie einkernig; Index-Durchsatz 1,2- bis 1,7-fach | weniger als 3 % CPU-Gewinn je Hebel: Hebel verwerfen; jede Abweichung in den Tests: zurück | 1 bis 2 Wochen |
| 2 SIMD | native x86-Kerne für H.264 (4.1), PDQ x86 (4.6), danach Skalierer (4.5) nur bei Messbefund | Decoder-CPU 1,3- bis 2-fach; jeder Frame 1,1- bis 1,3-fach durch PDQ | Kern bringt unter 3 % Gesamt-CPU: weglassen; Kern nicht bitgleich zu `scalar` auf Zufalls- und Konformitätsdaten: weglassen | 2 bis 4 Wochen |
| 3 Pipeline und Parallelität | Frame-Threads H.264 (3.4/3), HEVC `with_threads` (3.4/5), Referenzbilder vor IDR überspringen (4.3), MPEG-2 Zeilen (3.4/10), Pipeline-Stufen nur für einkernige Läufe (3.4/1) | `bbb30.mp4` bei 6 Threads 3,5 → 2,1 bis 2,7 s; Ein-IDR-Filme 2- bis 2,5-fach | Fehlerverhalten nicht wie seriell (Verdecken statt Abbruch): Ebene nicht freigeben; Speicher über 150 MiB je Thread bei 1080p: begrenzen | 3 bis 6 Wochen |
| 4 Gelockerte Optionen | nur auf ausdrückliche Entscheidung, eigener Plan, eigene Kennzeichnung im Index | entfällt | entfällt | entfällt |

## 7. Fragen an den ffmpeg-Entwickler

1. **Baseline**: Gegen was gilt „20-fach“? Gegen die Kette mit `--threads 1`, gegen den reinen `rust_h264`-Decoder
   einkernig, gegen die frühere ffmpeg-Kette mit `-cpuflags 0`, oder gegen ffmpeg mit SIMD?
2. **Workload**: 1 Hash je Sekunde (Standard) oder jeder Frame? Ein Film oder ein Bestand vieler Videos? Mit Embeddings?
3. **Kerne**: ein Kern, 6 Kerne, oder eine größere Maschine? Wanduhr oder CPU-Zeit?
4. **Bitgleichheit**: War vorausgesetzt, dass YUV, RGB (C-Pfad von swscale) und PDQ-Hashes bitgleich bleiben? Welche seiner
   Ideen ändern Pixel (z. B. Skalieren beim Dekodieren, ohne Entblockung, Hardware)?
5. **Stellen im Code**: Welche Dateien und Funktionen hat er gemeint (z. B. `run_slice`, `luma_mc_stride`, `deblock_picture`,
   `make_decoded_picture`, `hash_track_inner`, `parts::run`)? Hat er gesehen, dass nativ nur die MC-Zeilenkerne SIMD sind?
6. **Parallelität**: Meint er Frame-Threads wie in libavcodec (`thread_type=frame`) oder Slice-Threads, oder mehr Teile? Wie
   sieht er die Begrenzung durch IDR-Abstände (`bbb30.mp4`: Effizienz 60 % bei 6 Threads)?
7. **Überspringen**: Hält er weiteres bitgleiches Überspringen für möglich (Referenzbilder nach dem letzten gewählten Bild vor
   einem IDR), und gibt es Fallstricke mit `frame_num`-Lücken und dem Ausgabepuffer, die libavcodec kennt?
8. **Messung**: Hat er gemessen oder geschätzt? Auf welchem Material (Auflösung, CABAC/CAVLC, B-Bilder, Slices je Bild)?
9. **Speicher**: Wie viel Speicher je Thread hält er bei 1080p und 4K für vertretbar?
10. **WASM**: Gilt die Aussage auch für das WASM-Modul (ohne Threads, mit Fuel)?

## 8. Risiken, offene Punkte, Entscheidungsvorlage

**Risiken**

- Bitgleichheit bei SIMD-Kernen: Randfälle (Clipping, Ränder, 10 Bit) können selten abweichen; Gegenmittel ist der Vergleich
  mit `scalar` auf Zufallsdaten und allen Konformitätsvektoren, dazu `compare-films.sh`.
- Frame-Threads verdecken Fehler (Modulkommentar `threading.rs`); die strenge Fehlerhaltung der Kette muss bleiben.
- Gleitkomma: Nur PDQ (f32) und SigLIP rechnen in Gleitkomma. PDQ-Summen dürfen weder aufgeteilt noch umgeordnet werden;
  die `candle`-Threadzahl kann die Summenreihenfolge beeinflussen (nicht geprüft).
- Speicher wächst mit Threads und parallelen Videos (606 MiB bei 6 Threads auf `bbb30.mp4`).
- Messungen bisher je ein Lauf unter teils fremder Last; die Amdahl-Werte a und b in 3.3 ruhen auf drei Einzelwerten.
- Ein Speedup, der gegen `--threads 1` gerechnet wird, enthält den Gewinn durch Überspringen (3.2) und ist nicht mit
  Verhältnissen gegen ffmpeg vergleichbar.

**Offene Punkte (nicht geprüft)**

- Native Zeitanteile des Decoders; ob LLVM die PDQ-Lanes nativ vektorisiert; IDR-Zahl von `bbb30.mp4` und `tears60.mov`;
  Zahl der Slices je Bild im Bestand; WPP in HEVC-Material; Verhalten von `ThreadedDecoder` mit `SkipNonRef`;
  Threadnutzung von `candle`; Kosten des Skalierers bei 224×224; jeder Frame mit der Rust-Kette gemessen.

**Entscheidungsvorlage**

| Entscheidung | Empfehlung |
|---|---|
| Stufe 0 (Messen) beauftragen | ja, vor allem anderen |
| Fragen 7.1 bis 7.5 an den Entwickler stellen, bevor Stufe 2 und 3 beginnen | ja |
| Stufe 1 (Build, Kopien, `hevc::scan`, mehrere Videos) | ja, nach Stufe 0; geringes Risiko |
| Stufe 2 (native SIMD) | ja, wenn Stufe 0 MC + Entblockung nativ über etwa 30 % zeigt |
| Stufe 3 (Frame-Threads, weiteres Überspringen) | erst nach Stufe 1 und 2; nur mit Erhalt der Fehlerstrenge |
| Gelockerte Optionen | nein (Randbedingung) |
| Zielgröße festlegen | Speedup getrennt nach Lesart A (gegen `--threads 1`) und B (gegen ffmpeg-Referenz) berichten |

## 9. Ergebnis

Stand: **Stufe 0 gemessen** (2026-12-21, Abschnitt 10) und **Stufe 1 durchgeführt** (2026-12-21, Abschnitt 11). Von den fünf Hebeln ist nur e (mehrere Videos gleichzeitig bei `index build` und `embed-index build`) übernommen: Wand 1,78-fach (`index build`, 12 Clips) und 1,65-fach (`embed-index build`, 8 Clips), Dateien byte-gleich zum seriellen Lauf. a (LTO/`codegen-units`, höchstens 2,3 % CPU) und c (`hevc::scan` teilen, höchstens 1,1 %, `scan` hat nur 0,01 % der CPU) sind verworfen, b (Puffer-Pool, Obergrenze 3,3 %) nicht umgesetzt, d (`MAX_DEFAULT_THREADS`) auf 6 Kernen nicht belegbar und unverändert. Die CPU-Zeit einzelner Videos ist durch Stufe 1 **nicht** gesunken (Ziel 5 bis 15 % verfehlt); 20-fach bleibt ungeprüft. Die Kette `hash` ist unverändert (Hashes und Fehlercodes gleich: `scripts/compare-films.sh` 3 von 3 gleich). `cargo test --release --workspace --no-fail-fast`: 382 bestanden, 1 Fehler (`query_sampling`, bekannt: Versatz +5,1 statt +5,0, abhängig vom Inhalt von `testdata`, nicht angefasst). Stufe 2 teilweise durchgeführt (Abschnitt 12): native SSE2-Kerne für die H.264-Entblockung und die Kantentransponierung, bitgleich zu `scalar`, CPU einkernig -17,2 % (`tears60.mov`) und -10,6 % (`bbb30.mp4`), HEVC unverändert; AVX2, weitere Kerne und PDQ x86 nicht umgesetzt. **Stufe 2, Teil 2 (2026-12-22, Abschnitt 13):** vier weitere native Kerne nach Messbefund, alle bitgleich (Differenztests, `compare-films` 3 gleich): PDQ mit SSE (-8,1 % bei jedem Frame, `bbb30.mp4`), YUV→RGB als Ganzzahlkern mit SSSE3/SSE4.1 (-13,8 %), HEVC-Bewegungskompensation (-9,2 %, `hevc720.mp4`), H.264 gewichtete Bi-Prädiktion (-6,3 %, `bbb30.mp4`). Gesamt gegen `8eb3fef`, einkernig: bei 1 Hash/s -1,0 % (`tears60.mov`), -8,3 % (`bbb30.mp4`), -11,8 % (`hevc720.mp4`), bei jedem Frame -17,0 % / -22,1 % / -25,7 %; mit 6 Threads -3 bis -7 % (1 Hash/s) und -10 bis -13 % (jeder Frame). Verworfen: Cache-Blockung der PDQ-Transponierung (+2 %, Rauschen); nicht umgesetzt wegen unter 3 %: H.264-IDCT/Residuum/Intra, Skalierer; AVX2 nicht belegt. Das Ziel 1,3- bis 2-fach auf die Decoder-CPU bleibt bei 1 Hash/s verfehlt (höchstens 1,13-fach), 20-fach ungeprüft. **Stufe 3 (2026-12-22, Abschnitt 14, teilweise):** (3a) HEVC-CPU bei 6 Threads: Ursache war der Vorlauf leerer Teile (nicht `hevc::scan`), behoben bitgleich, CPU 5,17 -> 3,76 s, Wand 1,07 -> 0,83 s (`hevc720.mp4`); (3b) Teile nach geschätzter Arbeit absteigend verteilt (Hash-Pfad), Referenzbilder vor der Teilgrenze überspringen (4.3) **nicht gebaut** (würde Fehler in unbenutzten Referenzpaketen verbergen, Gewinn höchstens wenige %); (3c) `ThreadedDecoder` angeschlossen, **streng** (jeder Fehler wiederholt den Lauf seriell, gleiche Meldungen und Exit-Codes): `bbb30.mp4` 6 Threads 3,10 -> 2,76 s (-11 %, Ziel 2,1 bis 2,7 s knapp verfehlt), 4 Threads 3,69 -> 2,92 s, Ein-IDR-Film 6 Threads 2,3-fach, kurzer 1080p-Film 2,1-fach; 608 Läufe und 384 Vergleiche auf beschädigten Dateien ohne Abweichung, `compare-films` 3 gleich, Tests 388 bestanden (1 bekannter Fehler `query_sampling`); (3d) MPEG-2 ohne Messbefund nicht begonnen; Bild-Threads nur im Hash-Pfad ohne Bilder, nicht für WASM. Stufe 4 nicht begonnen.

**Stufe 4, Reste (2026-12-24, Abschnitt 16):** (A) HEVC-Bild-Threads (`rust_h265::Decoder::with_threads`) streng im Hash-Pfad angeschlossen (jeder Fehler, jede Panik, jede Abweichung wiederholt den Lauf seriell): 1080p-x265 mit einem IRAP oder kurz 2,1- bis 2,5-fach schneller (-53 bis -60 % Wand), mit 7 IRAP -9 bis -13 %, `hevc720.mp4` nur bei 6 Threads -5 % (sonst unverändert); 608 Läufe, 384 Vergleiche auf beschädigten Dateien und 224 Golden-Vergleiche ohne Abweichung, kein stiller Rückfall. (B) Bild-Threads bei Läufen mit Bildern (Embeddings): Teile puffern ihre Bilder und liefern sie erst nach dem erfolgreichen parallelen Lauf (sonst seriell wie bisher, nie ein Bild doppelt), `embed-index build` auf `bbb30.mp4` mit 6 Threads -10 bis -11 % (12,6 -> 11,4 s), `hevc1080one.mp4` -14 bis -16 %, bei 2 und 4 Threads auf `bbb30.mp4` keine Wirkung (-1,6/-1,8 %, unter 3 %); Indexdateien in 180 Läufen byte-gleich, Speicher unverändert. WASM unverändert (Fuel identisch, 8 Läufe bitgleich); `compare-films` 3 gleich, Tests 392 bestanden (1 bekannter Fehler `query_sampling`).

**Stufe 5, AVX2 (2026-12-24, Abschnitt 17):** neu profiliert (17.1), vier Kerne mit AVX2 gebaut und je gegen den SSE-Kern bitgleich geprüft (Millionen Differenzrunden), aber **alle zurückgenommen, kein AVX2-Code im Baum**: YUV→RGB 32 Pixel je Durchlauf (-4,4 % / -1,8 % / -2,3 % CPU auf `hevc720.mp4` / `bbb30.mp4` / `tears60.mov`, jeder Frame, einkernig; Mittel -2,8 %, unter 3 %), PDQ-Graustufen 8 x 8 (einkernig, jeder Frame, -5,6 % / -2,6 % / -6,9 %, aber mit 6 Threads nur -1,6 % / -0,4 % / -0,1 % CPU und bei 1 Hash/s 0; Patch außerhalb des Repositories gesichert), PDQ-Transponierung 8 x 8 (Mittel -1,8 %), HEVC-MC-Filter 32 Bytes (+1,8 % / +0,6 % / -0,3 %, kein Gewinn). Das ganze Programm mit `-C target-feature=+avx2` übersetzt (Obergrenze der automatischen Vektorisierung) spart nur 2 bis 6 %. Nicht gebaut, mit Profilbeleg: PDQ-Filterdurchläufe (Division je Ausgabe), H.264-MC (`div` und Cache-Ladebefehle), Entblockung (2,6 %). Ergebnis: AVX2 bringt auf dieser Maschine (i5-8500, ohne AVX-512) bei 1 Hash/s nichts und bei jedem Frame mit 6 Threads unter 2 %; 20-fach weiter ungeprüft.

## 10. Stufe 0: Messung (2026-12-21)

Alle Zahlen dieses Abschnitts sind **[gemessen]**, am 2026-12-21 (17:10 bis 17:45 Uhr) auf demselben Rechner (6 Kerne), mit
dem Release-Build von `main` (`73aba96`, unverändert; `cargo build --release -p oxiframe`, `CARGO_TARGET_DIR=/work/ahornblatt-target`).
Es wurde nichts an der Kette geändert. **Last:** `uptime` vor der Hauptreihe `load average: 2.37, 3.68, 3.40`, danach
`2.65, 2.80, 3.04`; die Last stammt von fremden Dauerprozessen (k3s, containerd, prometheus; ein bis zwei Kerne), die nicht
beendet werden durften. Die Maschine war also **nicht** leer (Plan 5 verlangt unter 0,5); die Läufe streuen trotzdem gering
(Spannweiten unten), die Wandzeiten bei 4 bis 6 Threads können dadurch leicht zu hoch liegen. Ein erster Versuch lief
versehentlich doppelt parallel und wurde verworfen und vollständig wiederholt.

Methode: `scripts/perf-stage0.sh` (neu, Shell): je Clip und Threadzahl 1 Vorlauf (`run=0`, Seitencache, verworfen) und 5 Läufe,
Median und Spannweite; `/usr/bin/time -f "%e\t%U\t%S\t%M"`; CPU = user + sys; RSS = Spitze (`%M`). Befehl:
`scripts/perf-stage0.sh $B AUSGABE.tsv 5 CLIP...` (Umgebung `SPH`, `THREADS_LIST`, `EXTRA`), Auswertung `--median`. Aufteilung
der Zeit: `perf record -F 999` und `perf report --no-children --sort symbol` (Release-Build mit Symbolen, einkernig), die
Symbole per Namensmuster in Bereiche eingeteilt (grob; Inlining verschiebt Anteile zwischen Nachbarn).

**Abweichungen vom Auftrag:** `tears60.mov` und `bbb30.mp4` liegen nicht in `/work/oxiframe/testdata`, sondern unverändert in
`/work/ahornblatt-target/clips/` (gleiche Dateien wie in Abschnitt 1.1: 1280x534 H.264, 1449 Pakete laut ffprobe; 1920x1080
H.264, 1002 Pakete). `hevc720.mp4` (HEVC 1280x720, 600 Bilder) stammt aus `/work/oxiframe-measure/`. Einen MPEG-2-Clip gab es
nicht; er wurde mit dem lokalen ffmpeg aus den ersten 20 s von `tears60.mov` erzeugt (`ffmpeg -t 20 -i tears60.mov -an -c:v mpeg2video -q:v 4 -g 12 -f mpegts
/work/oxiframe-measure/mpeg2.ts`; Main Profile, 1280x534, 480 Bilder, GOP 12), ist also ein synthetischer Clip, kein Broadcast-Material.

### 10.1 Wand und CPU je Threadzahl (1 Hash je Sekunde, Median aus 5, [Min..Max])

| Clip | Threads | Wand (s) | CPU (s) | RSS (MiB) | Faktor Wand gegen 1 |
|---|---|---|---|---|---|
| `tears60.mov` | 1 | 17,95 [17,90..18,02] | 17,94 | 39 | 1,0 |
| | 2 | 4,72 [4,70..4,89] | 9,20 | 56 | 3,8 |
| | 4 | 2,54 [2,52..2,56] | 9,51 | 92 | 7,1 |
| | 6 | 1,89 [1,85..2,05] | 9,99 | 132 | 9,5 |
| | Standard (6) | 1,87 [1,81..1,95] | 9,97 | 129 | 9,6 |
| `bbb30.mp4` | 1 | 17,92 [17,80..18,07] | 17,91 | 112 | 1,0 |
| | 2 | 5,89 [5,87..5,97] | 11,29 | 226 | 3,0 |
| | 4 | 4,27 [4,25..4,29] | 11,79 | 409 | 4,2 |
| | 6 | 3,43 [3,39..3,50] | 12,48 | 602 | 5,2 |
| | Standard (6) | 3,41 [3,39..3,65] | 12,47 | 607 | 5,3 |
| `hevc720.mp4` | 1 | 3,08 [3,07..3,14] | 3,08 | 33 | 1,0 |
| | 2 | 1,50 [1,49..1,51] | 2,78 | 66 | 2,1 |
| | 4 | 1,10 [1,10..1,15] | 3,99 | 118 | 2,8 |
| | 6 | 1,04 [0,99..1,08] | 5,35 | 163 | 3,0 |
| | Standard (6) | 1,01 [0,99..1,04] | 5,37 | 159 | 3,0 |
| `mpeg2.ts` (synthetisch, 480 Bilder) | 1 | 1,11 [1,09..1,12] | 1,10 | 17 | 1,0 |
| | 2, 4, 6, Standard | 1,10 | 1,09 bis 1,10 | 17 | 1,0 (kein Teilelauf, siehe 10.6) |

Erste Läufe (Seitencache, verworfen), Wand/CPU: `tears60.mov` 1 Thread 18,15/18,14, 6 Threads 1,91/10,07; `bbb30.mp4` 1 Thread
17,93/17,92, 6 Threads 3,39/12,47; `hevc720.mp4` 1 Thread 3,09/3,08; kein erkennbarer Cache-Effekt (unter 1,5 %, die Dateien liegen im Seitencache).
Gegenüber 1.2 (je ein Lauf, technik.md): im Rahmen der damaligen Messung gleich (tears60 6 Threads 1,9 s / 9,9 s CPU; bbb30 3,5 s; hevc720 CPU 5,1 s).

Mit `--seconds-per-hash 0` (jeder Frame, 5 Läufe, Wand/CPU/RSS): `tears60.mov` 1 Thread 29,45 s / 29,44 s / 39 MiB, 6 Threads 6,67 s /
34,53 s / 209 MiB; `hevc720.mp4` 1 Thread 10,54 s / 10,54 s, 6 Threads 3,15 s / 16,26 s / 186 MiB; `mpeg2.ts` 1 Thread 5,41 s,
6 Threads 5,39 s. Mit `--downsample 224` (1 Hash/s): `tears60.mov` 1 Thread 17,82 s, 6 Threads 1,89 s / 10,05 s CPU; `bbb30.mp4` 1 Thread 17,21 s,
6 Threads 3,41 s / 12,20 s CPU (Skalierer auf 224x224 nur bei 61 bzw. 31 Bildern, kein messbarer Aufwand). `bbb30.mp4` und `--seconds-per-hash 0` wurden nicht gemessen.

### 10.2 Zeitaufteilung einkernig (`--threads 1`, 1 Hash je Sekunde), Anteil an der CPU-Zeit

`perf record -F 999`, Befehl `perf record -q -F 999 -o X.data $B --threads 1 hash CLIP` (je ein Lauf, Release mit Symbolen) und
`perf report -i X.data --no-children --sort symbol --stdio`. Summen sind auf 100 % normiert; Bereichszuordnung nach Symbolnamen.

| Bereich | `tears60.mov` | `bbb30.mp4` | `hevc720.mp4` | `mpeg2.ts` |
|---|---|---|---|---|
| Entblockung (H.264 `deblock`, skalar; HEVC `deblock`) | 35,8 % | 26,3 % | 9,9 % | n/a |
| Entropie (CAVLC/CABAC, Makroblock-Parser) | 21,7 % (CAVLC) | 15,8 % (CABAC) | 0,2 % (siehe Hinweis) | 23,5 % (`decode_slice`, `Target::put`) |
| Bewegungskompensation inkl. Gewichtung | 17,0 % | 28,3 % | 53,6 % | 28,4 % |
| IDCT, Dequantisierung, Residuum | 5,1 % | 3,1 % | 10,8 % (inkl. `decode_residual_coding`) | 11,8 % |
| Intra-Vorhersage | 4,4 % | 4,9 % | 5,8 % | (in MC-Zeile) |
| Speicher (`memset`, `memcpy`, `malloc`, `memcmp`) | 5,5 % | 4,8 % | 5,2 % | 18,3 % |
| Übriger Decoder (Glue, Kontrollfluss, Zuordnung nicht eindeutig) | 8,2 % | 12,5 % | 8,1 % | 4,4 % |
| **Decoder gesamt** | **97,7 %** | **95,4 %** | **93,8 %** | **86,7 %** |
| YUV → RGB | 0,9 % | 1,4 % | 2,4 % | 5,1 % |
| PDQ | 1,5 % | 3,0 % | 3,8 % | 7,5 % |
| Skalierer (nur mit `--downsample`) | 0,1 % (224) | 0,1 % (224) | nicht gemessen | nicht gemessen |
| Demux, Lesen | unter 0,1 % | 0,1 % | unter 0,1 % | 0,7 % |

Hinweis: Beim HEVC-Decoder liegt der Entropieteil (`decode_residual_coding` rund 4,5 %, `cu_tree`) in den Zeilen „Residuum“ und „Übriger Decoder“;
die Zeile „Entropie 0,2 %“ ist ein Artefakt der Namenszuordnung. Beim MPEG-2-Decoder (`filmcraft_mpeg2v`) ist `mc::predict` 25,4 %,
`slice::decode_slice` 18,2 %, `memmove` 17,4 %, `idct` 11,8 %. Beim H.264-Decoder zeigt die Symbolliste, dass **teilweise x86-SIMD
schon im Code ist** (`simd::x86::ssse3_chroma_bilinear_block`, `row_avg_*`, zusammen unter 10 % von `tears60.mov`), die Entblockungskerne aber skalar sind
(`simd::scalar::deblock_luma_lines` 8,2 %, `deblock_chroma_lines` 4,3 %, `deblock::filter_frame_inner` 18,1 % bei `tears60.mov`).
Zählerstand `perf stat` `tears60.mov` einkernig: 67,5 Mrd. Zyklen, 154,8 Mrd. Befehle (IPC 2,29), 240,6 Mio. Cache-Fehlzugriffe (1,6 je 1000 Befehle).

Jeder Frame (`--seconds-per-hash 0`, `tears60.mov`, einkernig, gleiche Methode): YUV → RGB 13,4 %, PDQ 20,0 %, zusammen **33,4 %**;
Entblockung 22,1 %, Entropie 12,9 %, MC 10,2 %, Speicher 3,9 %. Die Differenz der Wandzeiten (29,45 s gegen 17,94 s bei 1380 zusätzlichen Hashes)
ergibt **8,3 ms je Hash** (RGB-Umrechnung plus PDQ) bei 1280x534; `hevc720.mp4` (580 zusätzliche Hashes bei 1280x720) 12,9 ms,
`mpeg2.ts` (460 zusätzliche) 9,4 ms.

Bei 6 Threads (`perf` über alle Threads, `tears60.mov` / `bbb30.mp4`): Entblockung 33,3 % / 26,8 %, Entropie 26,6 % / 16,5 %, MC 10,3 % / 20,5 %, PDQ 3,0 % / 5,2 %,
YUV → RGB 1,8 % / 2,2 %, Speicher 5,7 % / 6,1 %: dieselbe Rangfolge wie einkernig; PDQ und RGB wachsen relativ, weil der Decoder durch das Überspringen weniger Arbeit hat.

### 10.3 Anteil des Decoders bei 1 Thread

Bei `--threads 1` (Voll-Lauf, jedes Paket wird dekodiert) steckt im Decoder (H.264 / HEVC / MPEG-2): **97,7 %** (`tears60.mov`),
**95,4 %** (`bbb30.mp4`), **93,8 %** (`hevc720.mp4`, HEVC), **86,7 %** (`mpeg2.ts`, MPEG-2). Der Rest ist PDQ plus RGB (2,4 bis 12,6 %), Demux unter 1 %.
Grund für den hohen Anteil: bei 1 Hash je Sekunde werden 61 von 1441 Bildern gehasht, alle 1441 aber dekodiert. Bei jedem Frame sinkt der Decoder-Anteil
bei `tears60.mov` auf etwa 66 %.

Der große CPU-Unterschied zwischen 1 Thread (17,9 s) und 2 Threads (9,2 s) bei `tears60.mov` und `bbb30.mp4` (17,9 → 11,3 s) kommt vom Überspringen
(`SkipNonRef`): der Voll-Lauf dekodiert alle Pakete, die Teile nur die für die gewählten Bilder nötigen. Summe der 24 Teile einzeln (`oxiframe-video --skip --part k/24 --stats`, je ein Lauf):
`tears60.mov` 9,05 s, `bbb30.mp4` 11,10 s, `hevc720.mp4` 4,74 s (siehe 10.4).

### 10.4 Serieller Anteil a (Amdahl neu bestätigt)

Modell wie 3.3, aus N = 2 und N = 6 bestimmt (Medianwerte aus 10.1): `tears60.mov` a = **0,48 s**, b = 8,49 s (Vorhersage N = 4: 2,60 s, gemessen 2,54 s);
`bbb30.mp4` a = **2,20 s**, b = 7,38 s (Vorhersage N = 4: 4,05 s, gemessen 4,27 s). Die Zahlen 0,5 / 2,35 s aus 3.3 sind bestätigt (Modell im Rahmen von 5 % bei N = 4).
Das Modell gilt für `hevc720.mp4` nicht (CPU wächst mit den Threads durch `hevc::scan`, siehe unten).

**Ursache von a bei `bbb30.mp4` (Stufe-0-Frage):** Einzelmessung der 24 Teile (`oxiframe-video --skip --part k/24 --stats`, je ein Lauf, einkernig):
nur **8 von 24 Teilen enthalten Pakete** (die anderen: 0 Pakete, 0,000 s), also nur wenige IDR-Grenzen. Die Teile dauern 3,00 s (Teil 20, 141 Pakete), 2,69 s (Teil 17, 128 Pakete),
1,70, 1,05, 1,02, 0,83, 0,82, 0,82 s; Summe 11,10 s. Der größte Teil (3,00 s) ist die untere Grenze der Wandzeit bei beliebig vielen Threads (gemessen 3,41 s bei 6 Threads). a ist also kein
Öffnen oder Zusammensetzen (Öffnen und Pakettabelle: unter 10 ms, `/usr/bin/time` 0,00 s für einen leeren Teil), sondern der **längste Teil**. `tears60.mov` hat dagegen 24 gleich große Teile
(0,30 bis 0,53 s, Summe 9,05 s); sein a = 0,48 s entspricht etwa dem größten Teil (0,53 s). Konsequenz: bei `bbb30.mp4` ist die Teilung durch die IDR-Dichte begrenzt, nicht durch die Zahl der Threads.

**HEVC (`hevc720.mp4`):** 13 von 24 Teilen haben Pakete (je 0,10 bis 0,35 s); die leeren Teile kosten 0,10 bis 0,17 s (`hevc::scan` über die ganze Datei je Teil, Ursache
des CPU-Anstiegs 3,08 s → 5,35 s bei 6 Threads), die Summe aller 24 Teile ist 4,74 s. Pro Teil also etwa 0,12 bis 0,17 s Scan, rund 3 s CPU bei 24 Teilen auf einer 3-Sekunden-Datei.

### 10.5 Speicher-Spitze

`/usr/bin/time %M` (Spitzen-RSS), siehe 10.1: `tears60.mov` 39 MiB (1 Thread) bis 132 MiB (6); `bbb30.mp4` 112 MiB (1) bis 602 MiB (6, Standard 607 MiB), also rund 100 MiB je Thread;
`hevc720.mp4` 33 → 163 MiB; `mpeg2.ts` 17 MiB. Mit `--seconds-per-hash 0` bei 6 Threads: `tears60.mov` 209 MiB, `hevc720.mp4` 186 MiB (mehr Bilder im Kanal). Entspricht 1.2 (126 / 606 / 158 MiB).

### 10.6 Hinweise, Referenz, nicht Gemessenes

- **MPEG-2 bleibt bei jeder Threadzahl einkernig** (1,10 s): der Clip hat 480 Pakete und liegt unter der Grenze für Teile (`einkernig (kurzer Film, 480 Pakete)`, `OXIFRAME_VERBOSE`). Ob MPEG-2 mit langen Filmen parallel skaliert, wurde **nicht gemessen** (kein langer MPEG-2-Clip vorhanden). MPEG-2 hat bei jedem Frame 5,41 s (Dekodieren ohne Überspringen).
- **ffmpeg (Referenz, nicht installiert, lokal `8.1.2-2ubuntu2`)**: `ffmpeg -v error [-cpuflags 0] -threads T -i CLIP -an -pix_fmt rgb24 -f null -` (dekodiert und konvertiert **jedes** Bild, kein Hash; Median aus 5 Läufen nach 1 Vorlauf, Wand / CPU):
  `tears60.mov` `-cpuflags 0`: 1 Thread 8,19 s / 9,63 s, 6 Threads 2,13 s / 10,31 s; mit SIMD: 1 Thread 3,39 s / 4,32 s, 6 Threads 1,27 s / 4,63 s.
  `bbb30.mp4` `-cpuflags 0`: 1 Thread 8,85 s / 11,42 s, 6 Threads 3,34 s / 12,28 s; mit SIMD: 1 Thread 4,27 s / 6,37 s, 6 Threads 1,94 s / 7,11 s.
  Einkernig ist die Kette (17,9 s) damit 2,2- (tears60) bzw. 2,0-fach (bbb30) langsamer als `ffmpeg -cpuflags 0` und 5,3- bzw. 4,2-fach langsamer als ffmpeg mit SIMD (ffmpeg-1-Thread-CPU liegt wegen Filter-Threads über der Wand). Die frühere Referenz (1.2) hatte 2,1 s / 9,8 s bei `tears60.mov`; jetzt 2,13 s / 10,31 s mit `-cpuflags 0`: gleich. Die ffmpeg-Läufe konvertieren jedes Bild nach RGB, die Kette bei 1 Hash/s nur 61 Bilder (kleiner Vorteil für die Kette). ffmpeg mit SIMD ist **keine** bitgleiche Referenz (Randbedingung ist `-cpuflags 0`).
- **Stufe-2-Prüfkriterium** („MC + Entblockung unter 30 % → neu bewerten“): nicht ausgelöst, MC + Entblockung liegen bei 52,8 % (`tears60.mov`), 54,6 % (`bbb30.mp4`), 63,5 % (`hevc720.mp4`).
- **Nicht gemessen:** `bbb30.mp4` mit `--seconds-per-hash 0`; langer Film (`tears_of_steel.mov`) und `index build`; MPEG-2 mit Teilen; PS/TS-Dateien über der Teilegrenze; WASM; Embeddings (SigLIP); jeder Frame ohne `--downsample` mit 2 und 4 Threads; IDR-Zahl über `ffprobe` (nur über die Teile belegt); Ursache der leichten Überhöhung der Wandzeit bei 4 und 6 Threads durch Fremdlast; Energie; Skalierer-Kosten mit hoher Bildzahl (nur 61 bzw. 31 skalierte Bilder).

### 10.7 Folgerungen für die Rangfolge der Hebel [geschätzt]

1. **Entblockung statt Bewegungskompensation ist bei `tears60.mov` der größte Einzelposten** (35,8 % gegen 17,0 %); 1.7 und 4.1 nannten MC mit 50 bis 60 % (WASM-Fuel). Nur bei HEVC (53,6 %) und bei `bbb30.mp4` (MC 28,3 %, Entblockung 26,3 %) ist MC vorn. Die Entblockungskerne sind noch skalar (`simd::scalar::deblock_*`), die MC hat teils schon SSSE3: SIMD für die **Entblockung** (4.1, bitgleich zu `scalar` prüfbar) rückt an die erste Stelle.
2. **CAVLC** (`tears60.mov`: 21,7 %) ist größer als in 4.2 angenommen (7 bis 10 %); CABAC (`bbb30.mp4`: 15,8 %) liegt dazwischen.
3. **YUV → RGB ist bei jedem Frame 13,4 %** (1.7: 1 bis 2 %), PDQ 20,0 %; zusammen ein Drittel der Zeit: für die Betriebsart „jeder Frame“ liegen PDQ-SIMD (4.6) und der RGB-Pfad deutlich höher als im Plan. Bei 1 Hash/s sind beide unter 5 %, also bedeutungslos.
4. **Speicher** (`memset`/`memcpy`/`malloc`) 4,8 bis 5,5 % bei H.264 (im geschätzten Bereich 3 bis 8 %), 18,3 % beim MPEG-2-Clip.
5. **Ursache von a bei `bbb30.mp4` ist die IDR-Dichte** (8 von 24 Teilen belegt): ein Hebel „Teile an die tatsächlichen IDR-Grenzen anpassen / Referenzbilder vor IDR überspringen (4.3, Stufe 3)“ ist belegt; mehr Threads helfen dort nicht.
6. **HEVC `hevc::scan` je Teil** kostet rund 0,12 bis 0,17 s CPU je Teil (rund 3 s bei 24 Teilen): Stufe-1-Hebel „Scan teilen“ bestätigt; bei 6 Threads ist HEVC CPU-seitig 1,7-fach teurer als einkernig. **Widerlegt in Stufe 1 (Abschnitt 11.3): `hevc::scan` hat 0,01 % der CPU, der geteilte Scan brachte höchstens 1,1 %; die Ursache bleibt offen.**

## 11. Stufe 1: billige Hebel (2026-12-21)

Alle Zahlen sind **[gemessen]**, am 2026-12-21 auf demselben Rechner (6 Kerne), je Wert Median aus 5 Läufen nach einem verworfenen
Vorlauf (`scripts/perf-stage0.sh`, `/usr/bin/time`; CPU = user + sys). Die Maschine war **nicht** leer (fremde Dauerprozesse,
`uptime` je Reihe unten); Vergleiche liefen deshalb unmittelbar hintereinander mit derselben Methode, die Spannweiten der Läufe
liegen meist unter 2 %, die Last kann aber die Wandzeit bei 6 Threads leicht anheben. Ausgangspunkt ist `main` (`c3c2a8e`),
Release-Build, `CARGO_TARGET_DIR=/work/ahornblatt-target`. Abbruchregel je Hebel (Abschnitt 6): unter 3 % CPU-Gewinn wird verworfen
und zurückgenommen. **Bitgleichheit** blieb Randbedingung; verworfen heißt hier: Code nicht übernommen.

Ergebnis in einem Satz: **übernommen ist nur der Hebel e (mehrere Videos gleichzeitig bei `index build` und `embed-index build`)**;
a, b und c sind verworfen bzw. nicht umgesetzt, d ist auf diesem Rechner nicht belegbar. Die CPU-Zeit der Kette einzelner Videos
ändert sich durch Stufe 1 nicht (Ziel „CPU 5 bis 15 % weniger“ **nicht** erreicht).

### 11.1 Hebel a: Release-Profil (LTO, `codegen-units = 1`) [verworfen]

Vier Binärdateien aus demselben Quellstand, nur das Release-Profil über Umgebungsvariablen verändert, je eigenes Zielverzeichnis
(`CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1`, nur `CODEGEN_UNITS=1`, nur `LTO=thin`;
`cargo build --release -p oxiframe`, `CARGO_BUILD_JOBS=2`). `uptime` zu Beginn der Reihen (Basis, fat+cgu1, cgu1, thin):
`20:30:35 load 1.59 2.75 2.78`, `20:33:21 3.51 2.80 2.77`, `20:36:02 3.83 2.87 2.77`, `20:38:44 3.71 2.83 2.75`.
Befehl je Variante: `THREADS_LIST="1 6" scripts/perf-stage0.sh BIN raw.tsv 5 tears60.mov hevc720.mp4` und
`THREADS_LIST=6 scripts/perf-stage0.sh BIN raw.tsv 5 bbb30.mp4`, Auswertung `--median`.

CPU-Zeit in s (Wand in s in Klammern), Änderung gegen die Basis:

| Messung | Basis | fat LTO + cgu 1 | nur cgu 1 | nur thin LTO |
|---|---|---|---|---|
| `tears60.mov`, 1 Thread | 18,06 (18,07) | 17,36 (17,37) **−3,9 %** | 17,67 (17,68) −2,2 % | 17,90 (17,90) −0,9 % |
| `tears60.mov`, 6 Threads | 9,95 (1,86) | 9,69 (1,82) −2,6 % | 9,79 (1,83) −1,6 % | 9,97 (1,89) +0,2 % |
| `bbb30.mp4`, 6 Threads | 12,50 (3,42) | 12,27 (3,38) −1,8 % | 12,44 (3,41) −0,5 % | 12,35 (3,41) −1,2 % |
| `hevc720.mp4`, 1 Thread | 3,08 (3,08) | 3,13 (3,14) +1,6 % | 3,06 (3,07) −0,6 % | 3,11 (3,12) +1,0 % |
| `hevc720.mp4`, 6 Threads | 5,36 (1,01) | 5,39 (1,01) +0,6 % | 5,30 (0,99) −1,1 % | 5,36 (1,03) 0,0 % |
| Summe der fünf CPU-Werte | 48,95 | 47,84 **−2,3 %** | 48,26 −1,4 % | 48,69 −0,5 % |

Nur ein einzelner Wert (`tears60.mov`, 1 Thread, fat + cgu 1) liegt über 3 %; die Summe liegt bei −2,3 %, HEVC wird mit fat LTO
nicht schneller. Die Basis-Läufe schwanken zwischen den Reihen um bis zu 0,7 % (`tears60.mov` 1 Thread: Stufe 0 17,94 s, jetzt 18,06 s).
**Verworfen** (unter 3 % CPU im Mittel, `Cargo.toml` unverändert). Nebenbefunde, nicht Teil des Kriteriums: die Binärdatei wird mit fat LTO kleiner
(10,9 → 7,8 MiB; cgu 1: 9,3; thin: 9,6); die Bauzeit eines kalten Builds (`-j 2`, je ein Lauf unter Fremdlast) war 245 s (Basis),
221 s (fat + cgu 1), 238 s (cgu 1), 171 s (thin), also keine messbare Verteuerung; Testzeiten und die WASM-Builds wurden mit diesen Profilen **nicht** gemessen
(die WASM-Builds nutzen schon das Profil `wasm` mit `lto = true`, `codegen-units = 1`). Die Schätzung 0 bis 10 % aus 4.7 ist damit am unteren Ende bestätigt (2 bis 4 %).

### 11.2 Hebel b: Puffer-Pool und Kopien je Bild [nicht umgesetzt]

Eine Obergrenze wurde gemessen, kein Code geändert. `perf record -F 300 --call-graph dwarf` auf `tears60.mov`, `--threads 1`
(Basisbinärdatei): `memset` 1,76 %, `calloc` 0,70 %, `memmove` 0,64 %, `malloc` 0,15 % + `_int_malloc` 0,05 %, zusammen **3,3 %**
der CPU (die 5,5 % aus 10.2 fassen zusätzlich `memcmp` und Namensähnliches zusammen). Selbst vollständiges Beseitigen der Kopien und
Nullungen läge damit an der 3-%-Grenze des Abbruchkriteriums, ein Pool nur einen Teil davon. Zusätzlich gelesen: Das DPB-Bild
(`make_decoded_picture`, `Arc<DecodedPicture>`) und das Ausgabebild (`finish_output`, beschnitten und kopiert) brauchen je eigene
Ebenen; Nicht-Referenzbilder werden ebenfalls in die DPB eingetragen (`apply_reference_marking`, Status `Unused`), die Kopie lässt
sich also nicht einfach weglassen, und ein Pool bräuchte einen Rückgabeweg aus `SharedPlane`/`Arc`. Das wäre ein Eingriff in
`third_party/rust_h264` (Herkunftsvertrag in `ORIGIN.md`) mit dem Risiko verdeckter Lesefehler (Nullen). Aufwand und Risiko stehen
nicht im Verhältnis zu höchstens etwa 3 % CPU; **nicht umgesetzt**. Der Aufruf-Graph von `perf` ließ sich nicht nach Aufrufer
aufschlüsseln (die Filter von `perf report` lieferten nur die Einträge der Aufrufer insgesamt); wie viel der 3,3 % aus den Ebenen je Bild
und wie viel aus den MB-Feldern stammt, ist **nicht gemessen**. Bei 6 Threads (10.2: Speicher 5,7 %/6,1 %) ist die Obergrenze höher; auch das ist nicht umgesetzt und nicht gemessen.

### 11.3 Hebel c: `hevc::scan` einmal statt je Teil [verworfen, Annahme widerlegt]

Umgesetzt (`hevc_prescan` und `hash_track_prescanned` in `pipeline.rs`, `parts::run` rechnet den Scan einmal im Hauptthread und übergibt
den `Arc<Scan>`; bei Fehlern des Scans und bei PS/TS wie bisher je Teil, damit Fehlerbilder und Exit-Codes gleich bleiben) und gemessen:
`hevc720.mp4`, zwei abwechselnde Durchgänge Basis/neu, CPU in s (Wand in s):

| Threads | Basis | mit geteiltem Scan | Änderung |
|---|---|---|---|
| 2 | 2,78 (1,50) / 2,78 (1,49) | 2,78 (1,49) / 2,77 (1,49) | 0,0 % / −0,4 % |
| 4 | 3,98 (1,10) / 3,99 (1,12) | 3,95 (1,09) / 3,96 (1,09) | −0,8 % / −0,8 % |
| 6 | 5,38 (1,11) / 5,35 (1,03) | 5,32 (1,03) / 5,33 (1,00) | −1,1 % / −0,4 % |

`uptime` 20:42:36 `load 2.07 2.42 2.59`. Der erwartete Gewinn (5,1 → 3,1 s bei 6 Threads) bleibt aus: 0,4 bis 1,1 % **verworfen und zurückgenommen**.
Ursache: `perf record` mit 6 Threads auf der Basisbinärdatei zeigt `oxiframe_video::hevc::scan` mit **0,01 %** der Samples (5 000). Der Scan ist
billig; die Zuordnung in 10.4 und 10.7 Punkt 6 („rund 0,12 bis 0,17 s Scan je leerem Teil“) ist damit **widerlegt**. Woher der Anstieg der HEVC-CPU von
3,1 s (1 Thread) auf 5,4 s (6 Threads) und die 0,10 bis 0,17 s der leeren Teile stammen, ist **nicht geklärt**; Vermutung (nicht geprüft): Vorlauf
je Teil (HEVC beginnt an einem IRAP „mit Vorlauf“, `part_range`), also dekodierte Pakete, deren Bilder verworfen werden. Zu prüfen in Stufe 3
(`Stats::decoded_packets` je Teil). **Geklärt in 14.1:** die Vermutung traf zu, der Vorlauf (ab dem vorigen IRAP) wurde auch für leere Teile dekodiert.

### 11.4 Hebel d: `MAX_DEFAULT_THREADS` [keine Änderung, nicht belegbar]

`Decode::choose` nimmt `available.clamp(1, 8)`; auf diesem Rechner mit 6 Kernen ist die Grenze nie wirksam (Standard = 6 Threads,
Messwerte „Standard“ in 10.1 gleich „6“). Ohne Rechner mit mehr als 6 Kernen lässt sich nicht messen, ob 8 zu niedrig ist; die Effizienz sinkt auf 6 Kernen
schon auf 60 bis 87 % (3.2, 10.1), bei `bbb30.mp4` begrenzt die IDR-Dichte (10.4), nicht die Threadzahl. **Nichts geändert**, **nicht gemessen** (Threads > Kerne wurde nicht
versucht: das misst Zeitscheiben, nicht die Grenze).

### 11.5 Hebel e: mehrere Videos gleichzeitig bei `index build` und `embed-index build` [übernommen]

Umsetzung (`src/ingest.rs`, `src/main.rs`): `for_each_video` rechnet die Videos auf `workers` Threads (`std::thread::scope`, Arbeitsverteilung über einen
`AtomicUsize`, höchstens `2 * workers` Videos Vorsprung) und gibt die Ergebnisse **in der Reihenfolge der Kommandozeile** an den Verbraucher: `add_video`,
die Zeilen auf stderr (`[i/n] …`, `… indexiert`, `übersprungen: …`), Zähler und Exit-Code sind dieselben wie in der seriellen Schleife (bei `workers = 1` ist es genau
diese Schleife). Die Threads werden geteilt (`Decode::shared_by`: `ceil(threads / workers)`), damit die Gesamtzahl der Arbeiter etwa gleich bleibt.
Standard `workers = clamp(threads / 2, 1, 4)` (auf 6 Kernen 3 Videos zu je 2 Threads); `--threads 1` und ein einzelnes Video bleiben seriell; verstecktes
`OXIFRAME_VIDEO_WORKERS` überschreibt (Tests, Messung). **Mindestens 2 Threads je Video**: mit 1 Thread läuft ein Video im Voll-Modus (ohne Überspringen) und braucht
deutlich mehr CPU (siehe die Zeile W = 6). `embed-index build` gleichzeitig nur bei lauter verschiedenen Pfaden (gleiche Pfade teilten sich eine Cache-Datei).

**`index build`**, 12 Videos (`tears60.mov`, `bbb30.mp4`, `hevc720.mp4`, `tears60.mkv`, `comp.mp4`, `orig30.mp4`, `flip.mp4`, `other.mp4`, `orig.mp4`, `clip.mp4`, `reenc.mkv`, `still.mp4`),
Befehl `OXIFRAME_VIDEO_WORKERS=W oxiframe index build IDX VIDEOS…` (`/usr/bin/time`, Median aus 5, Läufe abwechselnd je W):

| Gleichzeitige Videos W (Threads je Video) | Wand (s) | CPU (s) | Spitzen-RSS (MiB) | Faktor Wand |
|---|---|---|---|---|
| 1 (6), wie bisher | 17,35 | 47,26 | 626 | 1,00 |
| 2 (3) | 11,60 | 45,44 | 409 | 1,50 |
| 3 (2) | 9,78 | 45,42 | 371 | 1,77 |
| 4 (2) | 8,93 | 46,17 | 405 | 1,94 |
| 6 (1) | 19,63 | 73,14 | 228 | 0,88 (Voll-Modus, verworfen) |

`uptime` vor der Reihe `20:45:48 load 3.33 2.86 2.73`, danach `20:51:26 5.33 4.69 3.61` (die Last danach enthält die eigenen Läufe und fremde Prozesse; die Reihe für W = 4 lief
spät unter höherer Fremdlast). Endgültige Wahl (`threads / 2`, hier 3), Wiederholung mit der gebauten Standardeinstellung gegen W = 1 (je 5 Läufe abwechselnd, `uptime` vor `21:09:20 load 0.97 1.03 1.77`):
**Wand 17,24 → 9,70 s (1,78-fach), CPU 46,77 → 44,92 s (−4,0 %), RSS 632 → 342 MiB.** Der Gewinn kommt aus dem Füllen der Lücken (Videos mit wenigen IDR, kurze Videos unter 600 Paketen laufen einkernig, 3.2/10.4),
nicht aus weniger Arbeit. Die erwartete Spanne 1,2- bis 1,7-fach (3.4 Ebene 7) ist leicht übertroffen; sie gilt für diese Mischung aus Clips, nicht für Bestände aus lauter langen Filmen mit vielen IDR
(dort ist der Gewinn kleiner, **nicht gemessen**).

**`embed-index build`** (SigLIP, `--seconds-per-hash 6 --no-cache`, 8 Videos: `tears60.mov`, `bbb30.mp4`, `comp.mp4`, `orig30.mp4`, `flip.mp4`, `other.mp4`, `orig.mp4`, `clip.mp4`; Median aus 5, abwechselnd, `uptime`
`21:11:44 load 3.66 2.20 2.10`): **Wand 24,58 → 14,92 s (1,65-fach), CPU 66,92 → 67,20 s (+0,4 %)**, RSS 1 557 MiB in beiden Fällen (Modell, Spitze durch das Modell bestimmt).
Der Gewinn kommt nur aus dem Überlappen von Dekodieren und Einbetten; die CPU-Summe bleibt gleich.

**Bitgleichheit** [gemessen]: Die Indexdateien aller Läufe (`index build` für W = 1, 2, 3, 4, 6 und Standard; `embed-index build` für 5 Wiederholungen mit Standard gegen W = 1) sind per `cmp` **byte-gleich** zum seriellen Lauf;
auch die stderr-Ausgabe (`diff`) ist gleich. Tests: `tests/cli_index_parallel.rs` (Indexdatei, stdout, stderr und Exit-Code für 1, 2, 3 und 6 Videos gleichzeitig, `--threads 1` und 4, mit parallelen Teilen
(`OXIFRAME_MIN_PACKETS_FOR_PARTS=1`), mit einer unlesbaren und einer fehlenden Datei in der Mitte: Exit-Code 1, gleiche Meldungsreihenfolge) und vier Modultests in `src/ingest.rs`
(`video_workers_tests`: Reihenfolge bei vertauschter Fertigstellung, leere und einzelne Liste, Panik eines Arbeiters ohne Hängen, Threadaufteilung).
Beim Schreiben des Panik-Tests fiel ein Fehler auf: der Verbraucher setzte den Vorsprungszähler nach einer Panik eines Arbeiters wieder zurück, die übrigen Arbeiter blieben dann für immer
am Fenster hängen (Test hing in rund 5 % der Läufe); behoben (der Zähler wird mit `max` fortgeschrieben, ein Abbruchstand bleibt), danach 0 von 250 hängenden Läufen.

**Nicht geprüft:** (1) Ob `candle` die Matrixprodukte bei gleichzeitigen Aufrufen auf anderen Rechnern oder mit anderer Threadzahl in anderer Summenreihenfolge rechnet; auf diesem Rechner waren die Vektoren in
5 von 5 Läufen byte-gleich, das ist ein Beleg für diese Maschine, kein Beweis. (2) `compare` (Anfrage und Ziel nacheinander) wurde **nicht** parallelisiert. (3) WASM (Aufrufer führt Instanzen selbst).
(4) Gleichzeitige Videos mit gleichem Pfad bei `embed-index build` laufen seriell (siehe oben); verschiedene Schreibweisen derselben Datei werden nicht erkannt (Folge: nur eine Warnung beim Cache-Schreiben möglich, die Vektoren bleiben gleich).
(5) Speicher bei vielen langen 1080p-Filmen: bis zu `workers` Videos mit je 2 Threads (etwa 100 MiB je Thread), also etwa gleich viel wie bisher 1 Video mit 6 Threads (RSS sank im Test).

### 11.6 Prüfungen

`cargo fmt --check` ohne Befund; `cargo clippy --release --workspace --all-targets` ohne Warnungen; Clippy für `wasm32-unknown-unknown` (`oxiframe-wasm`, `oxiframe-video-wasm`) sauber;
`scripts/compare-films.sh --threads 6` auf `tears60.mov`, `bbb30.mp4`, `hevc720.mp4` (Referenzordner `/work/perf-stage1/ref`): 3 gleich, 0 abgelehnt, 0 Abweichungen
(die `hash`-Kette ist durch Stufe 1 unverändert, der Lauf bestätigt das). `cargo test --release --workspace`: 382 bestanden, 1 bekannter Fehler (`query_sampling`), siehe Abschnitt 9. Nicht ausgeführt: `tests/reference.rs` mit `THREATEXCHANGE_DIR`, WASM mit `scripts/wasmrun --ref`.

## 12. Stufe 2: SIMD, zuerst H.264-Entblockung (2026-12-21)

Alle Zahlen **[gemessen]**, 2026-12-21 (23:12 bis 23:27 Uhr), derselbe Rechner (i5-8500, 6 Kerne, AVX2 vorhanden), Release-Build,
`CARGO_TARGET_DIR=/work/ahornblatt-target`. Drei Binärdateien aus aufeinanderfolgenden Ständen: `base` (`main` vor Stufe 2),
`simd1` (nur `deblock_luma_lines`/`deblock_chroma_lines`), `simd2` (zusätzlich die Kantentransponierung `load/store_edge_lines_v`
und `..._v8`). Befehl: `THREADS_LIST="1 default" scripts/perf-stage0.sh BINARY OUT.tsv 5 tears60.mov bbb30.mp4 hevc720.mp4`
(`--seconds-per-hash 1`, Median aus 5 nach einem verworfenen Vorlauf, CPU = user + sys). `uptime` zu Beginn: `base` 23:12:43
`load average: 2.61, 1.62, 1.16`; `simd1` 23:17:13 `3,33, 2,07, 1,43`; `simd2` 23:23:12 `4,00, 3,18, 2,14`, am Ende 23:27:07 `2,93, 2,69, 2,14`.
Die Maschine war **nicht** leer (fremde Dauerprozesse); die Spannweiten der Läufe liegen bei 0,3 bis 1,5 %, aber die Reihen liefen nacheinander, nicht abwechselnd.

**Umsetzung** (`third_party/rust_h264/src/simd/x86.rs`, sonst nichts): reines SSE2 (x86-64-Grundausstattung, keine Laufzeiterkennung nötig; der
Test-Schalter `force-scalar` wird beachtet). Ein 128-Bit-Register hält eine Probe `k` aller 16 Linien; Entscheidungen je Linie sind Lane-Masken
(Vorlage: WASM-Kern). Eingaben außerhalb des Modells (alpha oder beta über 255, negatives tC0) gehen unverändert an `scalar`. `unsafe` nur in diesen
Kernen mit `// SAFETY:`-Kommentar. WASM- und NEON-Pfade sind nicht berührt (die Datei ist nur für `x86_64` übersetzt).

### 12.1 Vorher/nachher (CPU in s, Wand in s, Median [Min..Max])

| Clip, Threads | base CPU | simd1 CPU | simd2 CPU | simd2 gegen base | base Wand | simd2 Wand |
|---|---|---|---|---|---|---|
| `tears60.mov`, 1 | 17,70 [17,66..17,81] | 16,10 | 14,65 [14,62..14,66] | **-17,2 %** | 17,71 | 14,66 |
| `tears60.mov`, Standard (6) | 9,82 | 9,04 | 8,27 | -15,8 % | 1,85 | 1,53 |
| `bbb30.mp4`, 1 | 17,70 [17,69..17,78] | 16,53 | 15,82 [15,80..15,84] | **-10,6 %** | 17,72 | 15,83 |
| `bbb30.mp4`, Standard (6) | 12,38 | 11,58 | 11,12 | -10,2 % | 3,42 | 3,01 |
| `hevc720.mp4`, 1 (HEVC, nicht betroffen) | 3,11 | 3,13 | 3,09 | 0 (Rauschen) | 3,11 | 3,10 |
| `hevc720.mp4`, Standard (6) | 5,38 | 5,38 | 5,39 | 0 | 1,05 | 1,02 |

Je Schritt: Entblockungskerne allein 9,0 % (`tears60.mov`) und 6,6 % (`bbb30.mp4`) CPU einkernig; die Transponierung zusätzlich 9,0 % und 4,3 % (jeweils gegen
`simd1`). Beide Schritte liegen über der Abbruchgrenze von 3 % und sind übernommen. Die Wand bei 6 Threads sinkt bei `bbb30.mp4` um 12 %, bei
`tears60.mov` um 17 %.

### 12.2 Bitgleichheit [gemessen]

- Neue Differenztests in `x86.rs`: `differential_deblock_lines` (Standard 200 000 Runden; mit `DEBLOCK_ITERS=3000000` **3 Mio. Runden bestanden**, Luma und Chroma, je Runde 16 Linien;
  Daten: Rauschen, glatte Daten, Stufen, Rampen, Randwerte 0/255; bS 0 bis 4 und auch ungültige Werte, tC0 0 bis 25 und bis 127, negatives tC0 (Rückfall), alpha 0 bis 299 und 255,
  beta 0 bis 299 und 255) und `differential_edge_transposes` (20 000 Runden, wechselnde Strides und Versätze, `base` ohne Reserve am Ende der Ebene).
  Beide vergleichen gegen `simd::scalar` direkt. Dazu `simd::tests::kernels_match_scalar` (alt) bestanden.
- `hash` (`--seconds-per-hash 0`) von `base` und `simd2` auf den drei Clips: gleiche Ausgabe (SHA-256 der Ausgabe je Clip gleich).
- `scripts/compare-films.sh --threads 6` (läuft zusätzlich einkernig; Referenz `/work/perf-stage2/ref`, kopiert aus Stufe 1): 3 gleich, 0 abgelehnt, 0 Abweichungen.
- `cargo fmt --check`, `cargo clippy --release --workspace --all-targets`, Clippy `wasm32-unknown-unknown` (`oxiframe-wasm`, `oxiframe-video-wasm`): ohne Befund.
  `cargo test --release --workspace --no-fail-fast`: alles bestanden außer dem bekannten `query_sampling` (+5,1 statt +5,0, testdata-abhängig).

### 12.3 Verworfen, nicht umgesetzt, nicht geprüft

- **AVX2/AVX-512 für die Entblockung: nicht gebaut.** (Stufe 5, Abschnitt 17: Entblockung auch dort nicht gebaut, Profilbeleg 17.3.) Die Kerne arbeiten auf 16 Linien je Aufruf, das ist genau ein 128-Bit-Register je Probe; 256 Bit hätten nichts zu füllen, solange die Aufrufer
  (`filter_h_lines`/`filter_v_lines`) je Kante aufrufen. Zwei Kanten zusammenzufassen wäre ein Umbau von `deblock.rs` und wurde nicht gemessen.
- **Nicht gemessen:** neue Zeitaufteilung (`perf record`) nach Stufe 2; die Restkosten von `deblock::filter_frame_inner` (Bestimmung von bS, Schleifen, 10-Bit-Pfad, `u16` bleibt skalar) sind unbekannt.
- **Nicht umgesetzt (kein Messbefund in dieser Runde, Zeit):** `weighted_*`, `luma_mc_block`, `inverse_dct_4x4/8x8`, `add_residual_row`, `put_pred_residual_row` (nativ weiter skalar), PDQ x86
  (`crates/oxiframe-core` hat laut Plan 4.6 dafür kein SSE-Muster, nicht untersucht), Skalierer. CAVLC/CABAC sind nicht SIMD-tauglich und blieben unberührt.
- **Nicht geprüft:** die rust_h264-eigenen Dekodertests (`decoder::tests::*`, `golden_corpus_digests`) lassen sich hier nicht ausführen, weil `third_party/rust_h264/testdata` im Repository fehlt
  (179 von 259 Bibliothekstests schlagen mit „No such file“ fehl, vor wie nach der Änderung); stattdessen gelten die Differenztests gegen `scalar` und die Filmvergleiche oben.
  `tests/reference.rs` mit `THREATEXCHANGE_DIR` und WASM mit `scripts/wasmrun --ref` nicht ausgeführt; 10-Bit-H.264 (Pfad `u16`) nicht verändert. Auf Rechnern ohne SSE2 entfällt der Pfad nicht, x86-64 setzt SSE2 voraus.
- **Gesamtbild:** Stufe 2 liefert bei H.264 10 bis 17 % weniger CPU (Ziel der Stufe „Decoder-CPU 1,3- bis 2-fach“ nicht erreicht, wegen des nur einen Postens); HEVC unverändert; 20-fach weiter ungeprüft.

## 13. Stufe 2, Teil 2: weitere SIMD-Kerne nach Messbefund (2026-12-22)

Alle Zahlen **[gemessen]** am 2026-12-22 (05:44 bis 07:38 Uhr), derselbe Rechner (i5-8500, 6 Kerne, AVX2), Release-Build, `CARGO_TARGET_DIR=/work/ahornblatt-target`.
Ausgangsstand: Commit `8eb3fef` (nach der Entblockung), als Binärkopie `/work/perf-stage2b/oxiframe-base`. Zwischenstände (`-pdq`, `-yuv`, `-mc`, `-wb`) und
Endstand (`-final`) liegen daneben. **Die Maschine war nie leer** (k3s, containerd, prometheus; `uptime` unten); die Einzelmessungen laufen deshalb
**abwechselnd** (Binärdatei A, B, A, B, ... , Median aus 5 nach einem verworfenen Vorlauf, CPU = user + sys), nicht hintereinander. Messskript:
`scripts/perf-stage0.sh` für die Zeitaufteilung und eine kleine Wechselschleife in Shell um dieselbe Zeitmessung (`/usr/bin/time -f "%e %U %S"`, `--seconds-per-hash S`, `--threads N`;
im Scratchpad, nicht im Repository). Ein erster Lauf mit `scripts/perf-stage0.sh` hintereinander (`SPH=0`, 1 Thread) war durch fremde Last unbrauchbar
(Spannweite bis 40 %, `hevc720.mp4` 12,97 s gegen 9,57 s) und wurde verworfen.

### 13.1 Profil nach der Entblockung (`perf record -F 999`, 1 Thread, Anteil an der CPU; Stand `8eb3fef`)

| Clip, Modus | größte Symbole |
|---|---|
| `tears60.mov`, 1 Hash/s | `parse_residual_block_cavlc` 13,4 %, `deblock::filter_frame_inner` 9,3 %, `decode_cavlc_mb` 7,5 %, `chroma_mc` 3,8 %, `luma_mc_stride` 3,3 %, `ssse3_chroma_bilinear_block` 3,0 %, `predict_chroma_part` 2,8 %, `inverse_dct_4x4` 2,5 %, `simd::x86::deblock_luma_lines` 2,4 %, `put_pred_residual` 2,3 %, `dequant_4x4_full` 2,05 %, `luma_mc_inner` 2,0 %, `half_pel_hv` 1,8 % |
| `bbb30.mp4`, 1 Hash/s | `WeightContext::apply_bi` 9,3 % (laut Befehlsliste die gewichtete Bi-Prädiktion mit `pmuludq`-Nachbau von `pmulld`, nativ skalar), `chroma_mc` 7,6 %, `luma_mc_stride` 7,5 %, `filter_frame_inner` 7,5 %, `decode_cabac_mb` 6,4 %, `predict_chroma_part` 4,5 %, `memset` 3,6 %, `decode_residual_cabac_field` 3,4 %, `finalize_mb_info_range` 3,1 % |
| `hevc720.mp4`, 1 Hash/s | `mc_luma_i16` 23,5 %, `motion_compensation_pu` 12,2 % (+ Closure 6,3 %), `mc_luma` 5,5 %, HEVC `filter_luma_edge` 5,2 %, `decode_residual_coding` 3,7 %, `mc_chroma` 3,7 %, `memmove` 3,1 %, `idct_32x32_skip` 3,0 % |
| `tears60.mov`, jeder Frame | `YuvToRgb::convert_planar` 15,3 %, PDQ (`try_from_fn` der Graustufen 8,2 %, `transpose` 5,9 %, `hash_rgb24` 3,4 %, `pass_x` 2,1 %, `pass_y` 1,5 %) zusammen 21 %, `parse_residual_block_cavlc` 7,6 % |
| `bbb30.mp4`, jeder Frame | `convert_planar` 17,2 %, PDQ (`transpose` 9,5 %, `try_from_fn` 9,1 %, `hash_rgb24` 6,0 %, `pass_x` 4,8 %, `pass_y` 3,9 %) zusammen 34 % |
| `hevc720.mp4`, jeder Frame | `convert_planar` 21,4 %, PDQ (`try_from_fn` 11,7 %, `transpose` 8,1 %, `hash_rgb24` 5,2 %, `pass_x` 4,3 %) zusammen 33 %, `mc_luma_i16` 7,1 % |

Folgerung: Bei 1 Hash/s bestimmen Entropie (CAVLC/CABAC, nicht SIMD-tauglich), die Restentblockung und die Bewegungskompensation; bei jedem Frame
dominieren YUV→RGB und PDQ (ein Drittel der CPU). Der Posten „gewichtete Bi-Prädiktion“ war die größte nativ-skalare Einzelfunktion in `bbb30.mp4`.

### 13.2 Umgesetzt (jeder Kern bitgleich zu `scalar` bzw. zur Referenz, jeder über 3 % Gesamt-CPU auf dem passenden Clip)

| Kern | Datei | Modus, Clip | vorher | nachher | Änderung | `uptime` (vor / nach) |
|---|---|---|---|---|---|---|
| PDQ: `F4` als `__m128` (add/sub/mul/div je Lane eine IEEE-Operation, Transponierung, Graustufen aus RGB24 vierfach) | `crates/oxiframe-core/src/pdq_fast.rs` | jeder Frame, `bbb30.mp4`, 1 Thread | 44,29 s [44,14..44,36] | 40,70 s [40,65..40,95] | **-8,1 %** | 06:07 `0,80, 1,80, 2,03` / 06:16 `2,52, 1,95, 1,94` |
| YUV→RGB: Ganzzahlkern statt Tabellen (SSSE3 + SSE4.1, Laufzeiterkennung, 16 Pixel je Durchlauf) | `crates/oxiframe-video/src/yuv_x86.rs`, `yuv.rs` | jeder Frame, `bbb30.mp4`, 1 Thread | 41,16 s [40,94..41,93] | 35,48 s [35,19..37,56] | **-13,8 %** | 06:17 `2,82, 2,13, 2,01` / 06:25 `1,64, 2,11, 2,11` |
| HEVC-MC: Filterkerne 8 Bit (`pmaddubsw`, SSSE3) und 2. Stufe (`pmaddwd`, SSE2) | `third_party/rust_h265/src/mc_x86.rs`, `inter_pred.rs` | 1 Hash/s, `hevc720.mp4`, 1 Thread | 3,04 s [3,02..3,10] | 2,76 s [2,75..2,78] | **-9,2 %** | nach dem Lauf 06:32 `1,89, 2,26, 2,16` |
| H.264: `weighted_bi`, `weighted_bi_implicit` (SSE2, `pmaddwd`) | `third_party/rust_h264/src/simd/x86.rs` | 1 Hash/s, `bbb30.mp4`, 1 Thread | 15,65 s [15,64..15,73] | 14,66 s [14,58..14,70] | **-6,3 %** | 06:42 `1,65, 4,24, 3,38` / 06:45 `1,42, 2,92, 3,01` |

(Ein erster Lauf des letzten Kerns bei Last 8,9 gab 18,57 s gegen 17,10 s, -7,9 %; wegen der fremden Last verworfen und bei ruhigerer Maschine wiederholt.)

**Wie die Kerne bitgleich bleiben**

- **PDQ** (`pdq_fast.rs`): nur x86-64; keine neue Rechenreihenfolge, keine Kontraktion (SSE-Intrinsics erzeugen nie FMA); Graustufen
  `(r*R + g*G) + b*B` mit denselben einzeln gerundeten Operationen wie `luma()`. WASM-Pfad (`v128`) und der Array-Rückfall für andere Ziele sind unverändert
  (Prüfung: wasm32 mit und ohne `+simd128` übersetzt). Belege: die vorhandenen Tests (`random_images_5000_bit_equal`, `large_frames_bit_equal`,
  `all_patterns_all_small_sizes`) vergleichen gegen `pdqhash`.
- **YUV→RGB**: Die Tabelle `clip[i] = clamp((K + i*cy) >> 16)` ist linear; `(K + (c + l)*cy) = (K + c*cy) + l*cy` ist in `i32` exakt, die Chroma-Anteile `c0 + ((x*inc) >> 16)` ebenso. Gesättigtes Packen
  (`packssdw`, `packuswb`) entspricht `clamp(0, 255)`. `Params::new` prüft, dass alle Größen sicher in `i32` passen (sonst Skalarpfad). Nur 8-Bit-Luma (`u16` bleibt Tabellenpfad),
  nur ganze Blöcke zu 8 Paaren, der Rest (und ungerade Breite) skalar. Differenztests (`yuv::simd_tests`): `simd_matches_table_path` gegen den Tabellenpfad
  (läuft über `u16`-Luma), alle fünf Matrizen, beide Bereiche, 4:2:0 und 4:2:2, 15 Breiten um die Blockgrenzen, Rauschen/Randwerte/glatt; **300 000 Runden bestanden**
  (`YUV_ITERS=300000`); `simd_matches_table_path_exhaustive`: alle 256 U-Werte, alle V-Werte, vier Luma-Muster. Dazu `matches_old_chain` (Referenz der alten ffmpeg-Kette) bestanden.
  `convert_planar` verlangt jetzt `L: 'static` (für den Typ-Vergleich auf `u8`).
- **HEVC-MC**: Summen in `i16` wie skalar (der Betrag ist durch `MAX_FILTER_ABS_SUM` unter 32 767 begrenzt, `pmaddubsw` sättigt also nie); Koeffizienten außerhalb `i8` gehen an
  den Skalarpfad. 2. Stufe `pmaddwd` in `i32`, Abschneiden wie `as i16`. Differenztest `mc_x86::selftest` (Breiten 1..=70, N = 8 und 4, echte Filter und Zufallskoeffizienten, Zwischenwerte
  bis `i16::MIN/MAX`), aufgerufen aus `crates/oxiframe-video/tests/hevc_mc_simd.rs`: **200 000 Runden bestanden** (`HEVC_MC_ROUNDS`). Der Test lebt im Verbraucher, weil `rust_h265` `test = false` hat.
  `hash`-Ausgabe von `hevc720.mp4` (1 Hash/s und jeder Frame, 1 und 6 Threads) unverändert.
- **H.264 gewichtete Bi-Prädiktion**: Gewichte müssen in `i16` und `log2_denom <= 7` liegen, sonst `scalar`; `pmaddwd` liefert `a*w0 + b*w1` exakt, danach Rundung, Schieben, Offset (wrapping) und gesättigtes Packen.
  `differential_weighted_bi` (neu, `x86.rs`): Längen um 16, Gewichte auch außerhalb von `i16`, Nenner 0..=9, Offsets, Extremwerte; **3 Mio. Runden bestanden** (`WEIGHTED_ITERS=3000000`).
  `weighted_uni` bleibt skalar (nicht im Profil).

### 13.3 Gesamtbild: Basis (`8eb3fef`) gegen Endstand, abwechselnd gemessen (CPU in s, Median aus 5 [Min..Max]; Wand in s)

Befehl je Zeile: Wechselschleife `ab.sh SPH THREADS 5 CLIP oxiframe-base oxiframe-final` (`--seconds-per-hash SPH`, `--threads THREADS`, „Standard“ = ohne `--threads`, 6 Threads). `uptime` zu Beginn der Reihe `07:10:46 load average: 1,46, 2,16, 2,95`, am Ende
`07:38:16 load average: 6,92, 5,09, 3,57` (die letzten Reihen mit 6 Threads belasten den Rechner selbst; fremde Dauerlast kam hinzu).

| Clip | Modus | Threads | base CPU | final CPU | Änderung | base Wand | final Wand |
|---|---|---|---|---|---|---|---|
| `tears60.mov` | 1 Hash/s | 1 | 14,70 [14,66..14,77] | 14,55 [14,51..14,59] | -1,0 % | 14,71 | 14,56 |
| `bbb30.mp4` | 1 Hash/s | 1 | 15,93 [15,86..16,05] | 14,61 [14,53..14,66] | **-8,3 %** | 15,94 | 14,62 |
| `hevc720.mp4` | 1 Hash/s | 1 | 3,14 [3,12..3,18] | 2,77 [2,76..2,78] | **-11,8 %** | 3,15 | 2,77 |
| `tears60.mov` | 1 Hash/s | Standard | 8,29 [8,26..8,32] | 8,06 [8,06..8,12] | -2,8 % | 1,61 | 1,51 |
| `bbb30.mp4` | 1 Hash/s | Standard | 11,16 [11,08..11,24] | 10,52 [10,47..10,55] | -5,7 % | 3,03 | 2,85 |
| `hevc720.mp4` | 1 Hash/s | Standard | 5,43 [5,39..5,52] | 5,06 [5,02..5,11] | -6,8 % | 1,15 | 1,05 |
| `tears60.mov` | jeder Frame | 1 | 26,40 [26,18..26,66] | 21,92 [21,71..22,26] | **-17,0 %** | 26,40 | 21,93 |
| `bbb30.mp4` | jeder Frame | 1 | 46,56 [44,73..46,66] | 36,25 [35,07..36,73] | **-22,1 %** | 46,59 | 36,27 |
| `hevc720.mp4` | jeder Frame | 1 | 11,05 [11,04..11,26] | 8,21 [8,10..8,61] | **-25,7 %** | 11,06 | 8,22 |
| `tears60.mov` | jeder Frame | Standard | 31,69 [31,40..32,47] | 27,92 [27,66..28,51] | -11,9 % | 6,63 | 6,10 |
| `bbb30.mp4` | jeder Frame | Standard | 54,10 [53,76..55,60] | 47,12 [46,14..47,34] | -12,9 % | 14,82 | 12,51 |
| `hevc720.mp4` | jeder Frame | Standard | 16,21 [15,92..16,36] | 14,63 [14,43..14,90] | -9,7 % | 3,26 | 2,89 |

Einordnung: Bei 1 Hash/s (der Normalfall) ist der Gewinn bei den Clips mit den betroffenen Kernen 6 bis 12 %; `tears60.mov` (CAVLC, kaum gewichtete Bi-Prädiktion, H.264) profitiert dort nicht (die
Entblockung stammt aus Teil 1). Bei jedem Frame (dichte Abtastung, `--seconds-per-hash 0`) sinkt die CPU um 17 bis 26 % (1 Thread). Die 3-%-Grenze wurde **je Kern auf dem Clip und im Modus**
angewandt, in dem der Kern im Profil vorkommt: YUV→RGB und PDQ machen bei 1 Hash/s nur 1,7 bis 3,8 % aus (Profil 10.2), sind also dort für sich unter der Grenze (die Zeile „1 Hash/s“ oben zeigt
für sie keinen messbaren Anteil); sie wurden wegen der 15 bis 35 % im Modus „jeder Frame“ behalten. **Das ist eine Auslegung der Abbruchgrenze, keine Messung bei 1 Hash/s** und hier
offen genannt. Das Ziel „Decoder-CPU 1,3- bis 2-fach“ bleibt bei 1 Hash/s verfehlt (höchstens 1,13-fach), 20-fach weiter ungeprüft.

### 13.4 Verworfen, nicht umgesetzt, nicht geprüft

- **Cache-Blockung von `fill_t` und `transpose` (PDQ)** gebaut und gemessen: `hevc720.mp4`, jeder Frame, 1 Thread, 8,13 s gegen 8,29 s (+2 %, im Rauschen, 5 Läufe) → **zurückgenommen**. Die Funktion `hash_rgb24` (Graustufen, Transponierung inlined) bleibt mit 21 % des Laufs bei `bbb30.mp4`, jeder Frame, der größte Rest; er besteht laut `perf annotate` aus Speicherzugriffen (`movups` Laden/Speichern), nicht aus Rechnung.
- **H.264 `inverse_dct_4x4`, `put_pred_residual`, `dequant_4x4_full`, Intra-Vorhersage:** je 2,0 bis 2,5 % der CPU (`tears60.mov`), bei `bbb30.mp4` ist der ganze Bereich IDCT, Dequantisierung und Residuum 3,1 % (Profil 10.2); selbst bei einer Verdopplung der Geschwindigkeit
  wäre der Gewinn je Kern unter der 3-%-Grenze → **nicht umgesetzt** (aus dem Profil geschätzt, nicht gebaut).
- **H.264 `luma_mc_stride`, `chroma_mc`:** laut `perf annotate` dominieren Ladebefehle des Voll-Pel-Kopierens (`copy_row`) und eine Ganzzahl-Division in der Randbehandlung, nicht Rechnung; die Halbpel- und Bilinearkerne sind schon SIMD (Teil 1/Vorbestand) → nicht umgesetzt.
- **HEVC:** `mc_luma_i16`/`motion_compensation_pu` (zusammen noch rund 25 %) sind bereits in 8-Lanes-i16-Schleifen für LLVM geschrieben (SSE2-Vektorisierung sichtbar); `filter_luma_edge` (5 %), `idct_32x32_skip` (3 %) nicht angefasst.
- **AVX2/AVX-512:** nicht gebaut. (In Abschnitt 17 nachgeholt und gemessen: nichts davon bleibt übernommen.) Die neuen Kerne arbeiten auf 16 (YUV, Gewichtung, HEVC 8 Bit) bzw. 8 Ausgaben je Durchlauf; ein Gewinn durch 256 Bit ist nicht belegt (nicht gemessen), und der PDQ-Kern braucht mit dem 4-Lane-Entwurf (`F4`) einen Umbau für 8 Lanes.
- **Lanczos-Skalierer** (nur mit `--downsample`): 0,1 % der CPU (Profil 10.2) → nicht angefasst. **YUV→RGB für 10-Bit-Luma (`u16`)** und ungerade Breite bleiben im Tabellenpfad (nicht gemessen, kein Clip).
- **CAVLC/CABAC:** nicht angefasst. **NEON/WASM:** keine Datei verändert (`wasm.rs`, `neon.rs`, `selftest.rs` unberührt); WASM-Builds: Clippy `wasm32-unknown-unknown` (`oxiframe-wasm`, `oxiframe-video-wasm`) sauber, `oxiframe-core` zusätzlich mit `+simd128` geprüft (`cargo check`).
- **Nicht gemessen:** WASM-Laufzeit (`scripts/wasmrun`), 10-Bit-H.264/HEVC-Main10-Hashes gegen Referenz (`filter_u8` läuft nur für 8-Bit-Pixel; `filter_i16` läuft auch für 10 Bit und ist dort nur über den Differenztest geprüft, ein 10-Bit-HEVC-Clip stand nicht zur Verfügung), Rechner ohne SSSE3/SSE4.1 (Rückfall vorhanden, im Differenztest nicht erzwungen), `tests/reference.rs` mit `THREATEXCHANGE_DIR`.
  Die rust_h264-eigenen Dekodertests (`golden_corpus_digests` u. a.) bleiben wegen fehlender `testdata` nicht ausführbar (wie in 12.3).

### 13.5 Prüfungen

`cargo fmt --check` sauber. `cargo clippy --release --workspace --all-targets`: ohne Warnungen. Clippy `wasm32-unknown-unknown` (`oxiframe-wasm`, `oxiframe-video-wasm`): ohne Befund.
`cargo test --release --workspace --no-fail-fast`: alles bestanden außer dem bekannten `query_sampling` (`dense_query_against_sparse_index`, nicht angefasst).
`scripts/compare-films.sh --threads 6 --ref-dir /work/perf-stage2/ref tears60.mov bbb30.mp4 hevc720.mp4`: gleich 3, abgelehnt 0, Abweichungen 0 (läuft zusätzlich einkernig).
Zusätzlich `hash --seconds-per-hash 0` von `base` und `final` auf allen drei Clips mit 1 und 6 Threads: SHA-256 der Ausgabe je Paar gleich. Fehler- und Exit-Codes unverändert (kein Aufrufer geändert, nur Rechenkerne).

## 14. Stufe 3: Pipeline und Parallelität (2026-12-22)

Alle Zahlen **[gemessen]** am 2026-12-22 (07:44 bis 09:06 Uhr), derselbe Rechner (6 Kerne), Release-Build, `CARGO_TARGET_DIR=/work/ahornblatt-target`. Basis
ist der Stand `742f14f` als Binärkopie (`oxiframe.base`), der Endstand der Stufe als `oxiframe.new`; beide stammen aus demselben Quellbaum, die Basis ohne die
Änderungen dieser Stufe. **Die Maschine war nie leer** (fremde Dauerlast, `uptime` je Reihe unten, im Mittel Last 3 bis 6 während der Reihen, auch aus Übersetzungsläufen
fremder Projekte); deshalb **abwechselnd** gemessen (Basis, neu, Basis, neu, ...), Median aus 5 nach je einem verworfenen Vorlauf. Befehl je Zeile:
`/usr/bin/time -f "%e %U %S" oxiframe.<basis|new> --threads T hash CLIP` (1 Hash je Sekunde, CPU = user + sys). Schleife in Shell im Scratchpad (`ab2.sh`, nicht im Repository).
Python wurde nicht benutzt.

### 14.1 Etappe 3a: Ursache des HEVC-CPU-Anstiegs [behoben, bitgleich]

**Ursache (geklärt):** Nicht `hevc::scan` (11.3), sondern der **Vorlauf leerer Teile**. `hevc720.mp4` hat 13 IRAP (alle 46 Bilder, CRA mit führenden RASL-Bildern, 600 Bilder);
bei 24 Teilen sind 11 Teile leer (`start == end`). `HevcDecoder::part_range` gibt für einen Teil, der an einem CRA beginnt, den Vorlauf ab dem vorigen IRAP zurück
(`warmup < start`). `hash_track_inner` dekodierte diesen Vorlauf auch, wenn der Teil leer war (`start >= end`): ein ganzes GOP, dessen Bilder gleich verworfen wurden.
Beleg: `oxiframe-video --skip --part k/24 --stats hevc720.mp4` (einkernig, Basis): leere Teile (`decoded_packets: 0`) kosteten 0,13 s (Teil 2), 0,00 s nur dort, wo kein CRA
davor liegt (Teil 0); die Summe der 13 nicht leeren Teile ist 3,45 s, mit den 11 leeren Vorläufen (je 0,13 s) rund 5 s. Das erklärt das Wachsen der CPU mit der Teilezahl
(2 Threads = 8 Teile: 2,78 s; 4 Threads = 16 Teile: 3,99 s; 6 Threads = 24 Teile: 5,35 s).

**Änderung:** `pipeline.rs` (`hash_track_inner`): bei `part == Some(_)` und `start >= end` läuft die Paketschleife ab `start` statt ab `warmup` (die Prüfungen
`check_rank_based` und `check_part_bounds` laufen unverändert mit dem vollen Bereich). Die Pakete des Vorlaufs gehören zum Bereich eines anderen Teils und werden dort
dekodiert; Fehler dieser Pakete treten also weiter auf (dort statt im leeren Teil), das Ergebnis eines leeren Teils ist ohnehin leer. Gleiches gilt für MPEG-2-Teile.
Nicht leere Teile mit Vorlauf bleiben unverändert (das Vorlauf-GOP ist für die RASL-Bilder nötig; ein engerer Vorlauf wurde **nicht** versucht).

| `hevc720.mp4`, 1 Hash/s | Threads | Basis Wand / CPU | neu Wand / CPU | Änderung CPU |
|---|---|---|---|---|
| | 2 | 1,52 [1,48..1,53] / 2,82 | 1,41 [1,39..1,42] / 2,80 | -0,7 % |
| | 4 | 1,09 [1,07..1,11] / 3,91 | 0,99 [0,97..1,07] / 3,62 | -7,4 % |
| | 6 | 1,07 [1,06..1,20] / 5,17 | **0,83** [0,80..0,92] / **3,76** | **-27,3 %** (Wand -22 %) |

Einkernig (Voll-Lauf, `--threads 1`) 3,08 s CPU [10.1]: die CPU bei 6 Threads liegt jetzt bei 3,76 s (vorher 5,17 s); der Rest über 3,08 s sind die Vorläufe der 13 nicht
leeren Teile (je ein GOP). `uptime` 08:59 `1,71 2,54 3,44` bis 09:05 `2,93 3,68 3,74`.

### 14.2 Etappe 3b: Teilgrenzen bei wenigen IDR [teilweise umgesetzt]

**Befund:** `bbb30.mp4` hat 7 Schlüsselbilder (Pakete 0, 172, 259, 337, 439, 689, 939; `ffprobe`), die zwei größten GOP haben 250 Pakete. Mit 24 Teilen sind 8 nicht leer; die
größten Teile (Teil 17: 128 dekodierte Pakete, Teil 20: 141) brauchen einkernig 2,4 und 2,7 s (3,0 s vor Stufe 2) und setzen die Wand. Dazu kam ein Planungsfehler: die Teile wurden
nach Nummer verteilt, die zwei längsten (Nummern 17 und 20) starteten erst, wenn ein Arbeiter frei war (Wand 3,4 s statt der Untergrenze 2,7 s).

**Umgesetzt (beides bitgleich, nur die Reihenfolge und die Thread-Zahl ändern sich, die Ergebnisse werden wie bisher nach Teilnummer zusammengesetzt):**

1. **Größte Teile zuerst** (`ingest.rs`, `parts::plan`): im Hash-Pfad (ohne Bilder an `on_frame`) nehmen die Arbeiter die Teile nach geschätzter Arbeit absteigend (Pakete zwischen den
   Schlüsselbildern der Teilgrenzen, Heuristik). Mit Bildern (Embeddings, `--downsample`-Ausgabe) bleibt die aufsteigende Nummer (Fenstersteuerung `window = 2 · threads`).
2. **Bild-Threads für große Teile** (siehe 14.3): ein Teil, dessen Arbeit die mittlere Last je Thread übersteigt, dekodiert mit bis zu 4 Bildern gleichzeitig.

**Nicht umgesetzt: Referenzbilder vor einer Teilgrenze überspringen (4.3).** Gemessen aus `ffprobe` (Pakete nach dem letzten gewählten Bild je GOP, Rang nach PTS, jedes 30. Bild):
Tail 24, 16, 11, 17, 26, 6, 11, **zusammen 111 von 1002 Paketen**; als Obergrenze der überspringbaren Referenzpakete (ein Teil davon ist Nicht-Referenz und wird schon übersprungen)
etwa 5 bis 7 % der dekodierten Pakete, beim größten Teil (26 von 250) etwa 8 %. Die Ausgabe bliebe bitgleich (kein gewähltes Bild hängt von einem späteren Paket ab), **aber** ein beschädigtes
Referenzpaket hinter dem letzten gewählten Bild würde im Teil nicht mehr gefunden, während der serielle Voll-Lauf (`--threads 1`) daran mit `decode:` scheitert: das ist eine neue Klasse
verborgener Fehler und widerspricht der Kernregel „Fehlerverhalten wie seriell“. Der Gewinn (höchstens wenige Prozent Wand bei `bbb30.mp4`, bei anderen Clips kleiner) rechtfertigt das nicht.
**Nicht gebaut, nicht gemessen** (nur die Obergrenze oben).

### 14.3 Etappe 3c: Bild-Threads im H.264-Dekoder (`rust_h264::threading::ThreadedDecoder`) [umgesetzt, streng]

**Was:** Der vorhandene, bisher ungenutzte `ThreadedDecoder` (ein Thread je Bild in Arbeit, Zeilen-Synchronisation der Referenzen, Ausgabereihenfolge wie `OrderedDecoder`) wird angeschlossen.
`third_party/rust_h264/src/threading.rs` (Änderungen in `ORIGIN.md`): `ThreadedDecoder<M = ()>` trägt je Bild ein Etikett (wie `OrderedDecoder::decode_nal_with_meta`: das Etikett des ersten
Slices; die Pipeline braucht die Paketnummer), und ein **strenger Modus** (`set_strict`, `flush_strict`): jeder fehlgeschlagene Slice macht das Bild zum Fehler (der Original-Dekoder
verdeckt: Grau-Ersatz oder behaltene Zeilen), Fehler im letzten Bild kommen aus `flush_strict` statt verloren zu gehen, Feldbilder werden abgelehnt (die Paarung von Etiketten
bei Halbbildern ist nicht nachgebaut).

**Fehlerverhalten (die Kernregel):** `oxiframe_video::hash_track_scaled_threads` (neu) führt den Lauf mit dem strengen Dekoder aus; **bei jedem Fehler, jeder Feldkodierung und jeder Panik
wird der ganze Lauf mit dem seriellen Dekoder wiederholt und dessen Ergebnis oder Fehler gilt** (gleiche `unsupported:`/`decode:`-Meldungen und Exit-Codes, da sie vom seriellen Lauf stammen). Das Ergebnis eines
erfolgreichen parallelen Laufs ist bitgleich zum seriellen (Tests unten). Nur im Hash-Pfad (kein `on_frame`, keine Bilder: ein Wiederholen würde Bilder doppelt liefern); Embeddings und `--downsample`-Bilder
laufen wie bisher. Nur H.264; HEVC und MPEG-2 laufen seriell (HEVC `with_threads` und MPEG-2-Zeilen: nicht begonnen, siehe 14.5). Nicht für WASM: dort nie aufgerufen
(`frame_threads = 1`, `threaded: None`; `oxiframe-wasm`/`oxiframe-video-wasm` übersetzen mit Clippy sauber).

**Wer bekommt Bild-Threads** (`parts::plan`, Gesamtzahl der Threads bleibt `threads`):

- Ein Teil bekommt so viele Bild-Threads (1 bis 4, `MAX_FRAME_THREADS`), dass seine geschätzte Dauer die mittlere Last je Thread (mit 10 % Spiel) nicht übersteigt; angenommene Beschleunigung mit 1/2/3/4 Bild-Threads
  1,0/1,5/1,8/2,0 (aus der Messung unten).
- Ein Teil startet erst, wenn so viele Thread-Marken frei sind, wie er Bild-Threads hat (Marken-Sperre, Teile werden einzeln und in Reihenfolge vergeben; Rückgabe der Marken auch bei Panik); beim letzten nicht leeren
  Teil gehen frei gewordene Marken als zusätzliche Bild-Threads an ihn.
- **Kurze Filme (unter 600 Pakete) und Ein-IDR-Filme** liefen bisher einkernig (Voll-Lauf bzw. ein nicht leerer Teil): kurze Filme dekodieren jetzt mit `min(threads, 4)` Bild-Threads im Voll-Lauf, der Ein-IDR-Teil bekommt 4.
  `--threads 1` bleibt einkernig, der Rückfall bei Teilfehlern bleibt der einkernige Voll-Lauf.

**Messung einer einzelnen Bildfolge** (`oxiframe-video --skip --part 20/24` auf `bbb30.mp4`, Teil mit 141 dekodierten Paketen, Hashes bei 1/2/3/4/6 Bild-Threads gleich):
Wand 2,77 / 1,85 / 1,88 / 1,69 / 1,80 s, CPU 2,74 / 2,81 / 2,86 / 2,99 / 2,97 s, RSS 111 / 138 / 155 / 171 / 195 MiB (also etwa 25 bis 30 MiB je zusätzlichem Bild-Thread); Last 4,8.
Die Skalierung ist nach 2 Threads flach (1,5-fach bei 2, rund 1,65-fach bei 4); die Studie nannte 2,0 bis 2,5-fach bei 4 Threads auf anderem Material.

**Wand und CPU (Median aus 5 [Min..Max], abwechselnd; Last siehe unten):**

| Clip, 1 Hash/s | Threads | Basis Wand / CPU | neu Wand / CPU | Änderung Wand |
|---|---|---|---|---|
| `bbb30.mp4` | 2 | 5,09 [4,99..5,15] / 9,70 | 5,11 [4,94..5,16] / 9,75 | 0 % (keine Bild-Threads: nicht nötig) |
| `bbb30.mp4` | 4 | 3,69 [3,67..3,78] / 10,33 | **2,92** [2,86..2,99] / 10,68 | **-21 %** |
| `bbb30.mp4` | 6 | 3,10 [2,97..3,25] / 10,88 | **2,76** [2,74..2,81] / 11,20 | **-11 %** |
| `tears60.mov` | 6 | 1,76 [1,72..1,93] / 8,35 | 1,73 [1,67..1,76] / 8,38 | -2 % (keine Bild-Threads nötig: 24 gleiche Teile) |
| `oneidr.mp4` (1280x534, 960 Pakete, 1 IDR, 40 s aus `tears60.mov` mit `libx264 -g 9999 -bf 3`) | 6 | 3,63 [3,61..3,67] / 3,64 | **1,58** [1,55..1,62] / 4,21 | **-56 % (2,3-fach)** |
| `oneidr.mp4` | 2 | 3,69 [3,60..3,82] / 3,68 | **2,36** [2,34..2,41] / 4,01 | -36 % |
| `short14.mp4` (1080p, 522 Pakete, 14 s aus `bbb30.mp4`, kurzer Film) | 6 | 8,03 [7,95..9,83] / 8,02 | **3,76** [3,68..5,92] / 9,28 | **-53 % (2,1-fach)** |
| `mpeg2.ts` (unverändert, MPEG-2) | 6 | 1,06 / 1,05 | 1,05 / 1,05 | 0 % |

Bei `bbb30.mp4` und 6 Threads erhalten die Teile 17 und 20 (je 250 Pakete GOP) je 2 Bild-Threads; die Teile laufen nun 1,6 bis 2,3 s statt 2,4 bis 3,0 s. **Ziel
„`bbb30.mp4` bei 6 Threads 3,0 → 2,1 bis 2,7 s“ knapp verfehlt: 2,76 s** (Basis dieser Reihe 3,10 s; die obere Grenze der Spanne 2,7 s wird um 0,06 s verfehlt, bei Last 3 bis 6 durch Fremdprozesse). Die Summe der Teile
liegt bei 11 s CPU; die Wand sähe bei idealer Verteilung auf 6 freie Kerne bei etwa 1,9 s, wird aber von der Reihenfolge der verbleibenden Teile (Teil 3 mit 172 Paketen: 1,75 s; Teil 6, 10, 23: 0,7 bis 1,0 s)
und von der fremden Last bestimmt (nicht weiter untersucht). Ein-IDR-Filme erreichen das Ziel 2- bis 2,5-fach (2,3-fach bei 6 Threads); bei 2 Threads sind es 1,56-fach (zwei Bild-Threads: 1,5-fach Teilskalierung).
`uptime` Reihe: Beginn 08:59 `1,71 2,54 3,44`, nach `bbb30` 6 Threads `5,70 3,56 3,67`, zwischen den Clips `4,3 bis 6,7`, Ende 09:05 `2,93 3,68 3,74`.

**Speicher** (Spitzen-RSS, `/usr/bin/time %M`): `bbb30.mp4` 6 Threads 556 bis 595 MiB neu gegen 587 bis 599 MiB Basis (7 Läufe neu, 7 Basis) (je Thread rund 100 MiB, unter der Grenze 150 MiB; die Marken halten die Gesamtzahl der Bild-Threads bei `threads`);
`short14.mp4` (1080p, 4 Bild-Threads) 202 MiB gegen 111 MiB (+91 MiB für 3 zusätzliche Threads); `oneidr.mp4` 6 Threads 71 MiB gegen 43 MiB.

**Fehlerverhalten und Bitgleichheit [gemessen]:**

- `scripts/compare-films.sh --threads 6` (und `--threads 4` für `bbb30.mp4`; jeweils auch einkernig) mit `--ref-dir /work/perf-stage2/ref` auf `tears60.mov`, `bbb30.mp4`, `hevc720.mp4` gegen `oxiframe-ffmpeg-ref`: **gleich 3, abgelehnt 0, Abweichungen 0**.
- **608 Läufe** (je Clip 50 Läufe bei 2, 4 und 6 Threads, 2 bei 1 Thread) mit `OXIFRAME_VERBOSE`: `bbb30.mp4`, `tears60.mov`, `hevc720.mp4`, `short14.mp4`: SHA-256 der Ausgabe gleich dem einkernigen Lauf der Basis,
  **0 Abweichungen, 0 Rückfälle** (keine Zeile „parallele Teile verworfen“).
- 224 Vergleiche Basis gegen neu (Ausgabe, Exit-Code, Fehlertext) auf allen 28 Clips von `tests/golden/clips` bei 1, 2, 4, 6 Threads, mit und ohne erzwungene Teile (`OXIFRAME_MIN_PACKETS_FOR_PARTS=0`): 0 Abweichungen.
- **384 Vergleiche auf 48 beschädigten Kopien** (1 bis 6 zufällige Bytes in `h264_b3.mp4`/`.mkv`/`.ts` und `clip.mp4` überschrieben, 12 je Datei, gleiche Folge bei Basis und neu, 1/2/4/6 Threads, mit und ohne erzwungene Teile):
  Ausgabe, Exit-Code und Fehlertext (`decode:Paket 61: invalid syntax: CABAC read past the end of the slice data` u. a.) gleich, 0 Abweichungen.
- Neue Tests: `crates/oxiframe-video/tests/frame_threads.rs` (14 Golden-Clips, drei Modi, 2/3/4 Bild-Threads, je 5-mal; 30 beschädigte Kopien mit fester Zufallsfolge, je 2-mal: Ergebnis **und** Fehlertext gleich seriell) und
  `ingest::parts_tests::hash_only_parts_with_frame_threads_equal_the_single_core_run` (Teile, 2 bis 6 Threads, Fehler eingeschleust in Teil 0, 1, 3 und den letzten; 120-s-Wächter gegen Hänger der Marken-Sperre).
  Ein Panik-Test eines Arbeiters für die Marken-Sperre: die Arbeiter fangen Panik in `run_part` (`catch_unwind`), `Tokens` gibt die Marken beim Verlassen zurück, ein Fehler weckt wartende Arbeiter (`Shared::fail`); geprüft durch die eingeschleusten Fehler,
  **nicht** durch eine absichtliche Panik im Dekoder (dafür gibt es keinen Haken im Code).
- Beim Bau fiel ein Fehler der ersten Fassung der Marken-Sperre auf (zwei Arbeiter nahmen denselben Platz der Reihenfolge, andere Teile wurden nicht gerechnet): die Kette erkannte es („Teil k nicht gerechnet“, Rückfall) und lieferte
  trotzdem richtige Hashes; behoben durch eine Sperre `claim`, die die Vergabe serialisiert.

### 14.4 Gesamtbild und Prüfungen

`cargo fmt --check` sauber. `cargo clippy --release --workspace --all-targets`: ohne Warnungen. Clippy `wasm32-unknown-unknown` (`oxiframe-wasm`, `oxiframe-video-wasm`): ohne Befund.
`cargo test --release --workspace --no-fail-fast`: 388 bestanden, 1 Fehler (`query_sampling`, `dense_query_against_sparse_index`, bekannt, nicht angefasst).

### 14.5 Nicht umgesetzt, verworfen, nicht geprüft

- **3d MPEG-2 Zeilen/Slices (3.4/10):** nicht begonnen, **kein Messbefund**: `mpeg2.ts` (480 Pakete, 1,05 s) liegt unter der Grenze für Teile, ein langer MPEG-2-Clip fehlt (10.6).
- **HEVC `with_threads` / Frame-Threads (3.4/5):** in Stufe 4 umgesetzt (Abschnitt 16.1); hier nicht begonnen.
- **Referenzbilder vor einer Teilgrenze überspringen (4.3):** nicht gebaut, Begründung in 14.2.
- **Pipeline-Stufen (Dekodieren | Skalieren/PDQ, 3.4/1):** nicht gebaut und nicht gemessen: bei 1 Hash/s sind YUV→RGB und PDQ 2 bis 5 % der CPU (10.2), unter der Grenze; bei jedem Frame (ein Drittel der CPU)
  wurden weder Pipeline-Stufen noch Bild-Threads gemessen (`--seconds-per-hash 0` fehlt für `bbb30.mp4` und `oneidr.mp4`).
- **Slice-Threads H.264 (3.4/4), WPP:** nicht begonnen.
- **Bild-Threads für Läufe mit Bildern an `on_frame`** (Embeddings, `--downsample`-Bilder): in Stufe 4 umgesetzt (Abschnitt 16.2, gepuffert); hier nicht freigegeben, weil das Wiederholen nach einem Fehler Bilder doppelt liefern würde; dort laufen die Teile wie bisher aufsteigend.
- **Feldkodierung (MBAFF/PAFF)** läuft über den seriellen Rückfall (`h264_mbaff.mp4`/`.ts` in den Tests geprüft; der parallele Dekoder lehnt Feldbilder im strengen Modus ab, MBAFF-Bilder (Vollbilder) nicht);
  4:2:2- und 10-Bit-H.264 durch den Test mit den Golden-Clips bitgleich, aber **nicht** auf Zeit gemessen.
- **Nicht gemessen:** Bild-Threads bei `--seconds-per-hash 0`; `tears60.mov` bei 2 und 4 Threads; Speicher bei 4K; Auswirkung auf `index build`/`embed-index build` (Bild-Threads dort nur im Hash-Pfad; Embeddings laufen ohne); WASM-Läufe (`scripts/wasmrun --ref`);
  `tests/reference.rs` mit `THREATEXCHANGE_DIR`; Rechner mit mehr als 6 Kernen; eine eigene Panik des Dekoder-Arbeiters (siehe oben).
- **Risiken:** (1) Der strenge Modus ersetzt das Verdecken des Originals nur durch Fehler und Wiederholen; liefe ein paralleler Dekoder ohne Fehler an einem Strom, den der serielle ablehnt, wäre das Ergebnis anders. Für alle geprüften Ströme (auch beschädigte)
  war es nicht der Fall, bewiesen ist es nicht. (2) Die Zuordnung Bild zu Paketnummer (Etikett) nutzt das erste Slice des Bildes wie der serielle Dekoder; Bilder mit Slices, die nicht bei `first_mb_in_slice == 0` beginnen, sind
  nicht eigens geprüft. (3) Die Schätzung der Arbeit je Teil zählt Pakete zwischen Schlüsselbildern; bei offenem GOP oder sehr ungleichen B-Anteilen ist die Reihenfolge nur eine Heuristik (ändert nie das Ergebnis).

## 15. WASM-Laufzeitprüfung nach Stufe 3 (2026-12-23)

**Frage:** Laufen `oxiframe-video-wasm` und `oxiframe-wasm` nach den Stufen 1 bis 3 (`0fa431c`, `8eb3fef`, `742f14f`, `bbf39e7`, geteilter Code: `pipeline.rs`, `decoder.rs`, `pdq_fast.rs`, `yuv*.rs`, `third_party/rust_h264`, `rust_h265`) weiter bitgleich, und hat sich Fuel oder Speicher geändert?

**Ergebnis: WASM weiterhin bitgleich.** 32 Läufe (4 Clips, je neues und altes Modul, 4 Betriebsarten) lieferten alle `BITGLEICH`. Der Fuel liegt bei 0,2 bis 0,9 % über dem Modul vom 2026-12-17, der Modul-Speicher ist unverändert. Keine Abweichung, nichts einzugrenzen.

**Messung** [gemessen, 2026-12-23, `uptime` zu Beginn: `load average: 2.68, 3.11, 3.11`, 12 Tage Laufzeit, Fremdlast; Wanduhr unsicher, Fuel exakt]:

```
CARGO_TARGET_DIR=/work/ahornblatt-target CARGO_BUILD_JOBS=2 cargo build --release -p oxiframe-video-wasm -p oxiframe-wasm --target wasm32-unknown-unknown
(cd scripts/wasmrun && CARGO_TARGET_DIR=/work/ahornblatt-target/wasmrun cargo build --release)   # Cargo.lock unverändert
wasmrun <modul>.wasm video <clip> --mode full|skip [--parts 8 --threads 4] --mem 256 --ref <clip>.ref.sph1.json
```

Referenz: für `tears60.mov`, `bbb30.mp4`, `hevc720.mp4` die ffmpeg-Referenz-JSON (`*.ref.sph1.json`, gleich dem Inhalt in `/work/perf-stage2/ref`; die native CLI `oxiframe hash` ist dazu zusätzlich byte-gleich); für `mpeg2.ts` (MPEG-2, Transportstrom, `/work/oxiframe-measure`) die native CLI `oxiframe hash` (keine ffmpeg-Referenz im Ordner). „Alt“ = das vorhandene Modul vom 2026-12-17 21:15 (nach Etappe 6, vor den Stufen), „Neu“ = Bau von `647df44` (2,48 MB gegen 2,41 MB). Alle Zeilen BITGLEICH (Frame-Zeiten und Hashes als Textvergleich).

| Clip (Bilder) | Modus | Teile / Threads | Fuel alt | Fuel neu | Änderung | Modul-Speicher alt / neu | Prozess-RSS neu |
|---|---|---|---|---|---|---|---|
| `tears60.mov` (61) | voll | 1 / 1 | 2,2345·10¹¹ | 2,2388·10¹¹ | +0,19 % | 37,9 / 37,9 MiB | 120 MiB |
| `tears60.mov` | skip | 1 / 1 | 1,1417·10¹¹ | 1,1461·10¹¹ | +0,39 % | 28,4 / 28,6 MiB | 113 MiB |
| `tears60.mov` | skip | 8 / 4 | 1,1420·10¹¹ | 1,1464·10¹¹ | +0,39 % | 28,6 / 28,6 MiB | 188 MiB |
| `tears60.mov` | voll | 8 / 4 | 2,2357·10¹¹ | 2,2402·10¹¹ | +0,20 % | 38,1 / 38,4 MiB | 224 MiB |
| `bbb30.mp4` (31) | voll | 1 / 1 | 2,3637·10¹¹ | 2,3701·10¹¹ | +0,27 % | 114,4 / 115,2 MiB | 197 MiB |
| `bbb30.mp4` | skip | 1 / 1 | 1,3792·10¹¹ | 1,3855·10¹¹ | +0,46 % | 114,9 / 115,2 MiB | 198 MiB |
| `bbb30.mp4` | skip | 8 / 4 | 1,3804·10¹¹ | 1,3866·10¹¹ | +0,45 % | 121,1 / 115,6 MiB | 528 MiB |
| `bbb30.mp4` | voll | 8 / 4 | 2,3654·10¹¹ | 2,3717·10¹¹ | +0,27 % | 119,2 / 119,2 MiB | 523 MiB |
| `hevc720.mp4` (20) | voll | 1 / 1 | 5,8931·10¹⁰ | 5,9116·10¹⁰ | +0,31 % | 33,8 / 33,8 MiB | 115 MiB |
| `hevc720.mp4` | skip | 1 / 1 | 3,2766·10¹⁰ | 3,2950·10¹⁰ | +0,56 % | 33,8 / 33,8 MiB | 115 MiB |
| `hevc720.mp4` | skip | 8 / 4 | 5,0099·10¹⁰ | 5,0283·10¹⁰ | +0,37 % | 33,8 / 33,8 MiB | 205 MiB |
| `hevc720.mp4` | voll | 8 / 4 | 7,6264·10¹⁰ | 7,6449·10¹⁰ | +0,24 % | 33,8 / 33,8 MiB | 199 MiB |
| `mpeg2.ts` (20) | voll | 1 / 1 | 2,2469·10¹⁰ | 2,2605·10¹⁰ | +0,61 % | 17,3 / 17,3 MiB | 102 MiB |
| `mpeg2.ts` | skip | 1 / 1 | 2,2515·10¹⁰ | 2,2651·10¹⁰ | +0,60 % | 17,3 / 17,3 MiB | 102 MiB |
| `mpeg2.ts` | skip | 8 / 4 | 2,6930·10¹⁰ | 2,7062·10¹⁰ | +0,49 % | 17,3 / 17,3 MiB | 143 MiB |
| `mpeg2.ts` | voll | 8 / 4 | 2,6914·10¹⁰ | 2,7045·10¹⁰ | +0,49 % | 17,3 / 17,3 MiB | 144 MiB |

Größter Einzelaufruf (Fuel-Budget, 8 Teile): `tears60.mov` skip 1,57·10¹⁰ (alt 1,56·10¹⁰), voll 3,02·10¹⁰; `bbb30.mp4` skip 3,79·10¹⁰, voll 6,03·10¹⁰; `hevc720.mp4` skip 8,84·10⁹, voll 1,42·10¹⁰; `mpeg2.ts` 3,97·10⁹.

**Vergleich mit Abschnitt 1.4 (wasm-video.md 5a):** `tears60.mov` voll 2,23·10¹¹ → 2,239·10¹¹ (+0,4 %), skip 1,14·10¹¹ → 1,146·10¹¹ (+0,5 %); `bbb30.mp4` voll 2,36·10¹¹ → 2,370·10¹¹ (+0,4 %), skip 1,38·10¹¹ → 1,386·10¹¹ (+0,4 %). Keine Änderung über 5 %. Speicher je Instanz (36,9 MiB tears, 117,9 MiB bbb in wasm-video.md 5c) bestätigt (37,9 bzw. 115 bis 119 MiB, Modul-Speicher); `bbb30.mp4` mit 4 Threads Prozess-RSS 523 bis 528 MiB (490 MiB bei 16 Teilen in 5c, andere Teilezahl).

**Einordnung des Aufschlags von 0,2 bis 0,9 %:** Er ist bei Voll und Skip, mit und ohne Teile gleich groß und tritt auch bei `mpeg2.ts` auf (dort kein H.264/HEVC-Code beteiligt). Eine Ursache wurde nicht bis zum Commit eingegrenzt: es wurde nur Alt (Modul vom 17.12.) gegen Neu gemessen, nicht jede Stufe einzeln. Die Stufen 2 und 3 änderten den WASM-Pfad nach Lage der Dateien kaum (`pdq_fast.rs`: nur SSE-Pfad nativ, v128 unverändert; `simd/x86.rs`, `mc_x86.rs`, `threading.rs` sind x86 bzw. Thread-Code); der Aufschlag stammt vermutlich aus Codeverschiebungen in den geteilten Teilen (`pipeline.rs`, `decoder.rs`) oder anderen Änderungen seit dem 17.12. [Vermutung, nicht belegt]. Mit 8 Teilen steigt der Gesamt-Fuel gegenüber dem Einzelaufruf bei H.264 um 0,0 bis 0,04 %, bei `hevc720.mp4` skip um etwa 53 % (Vorlauf der Teile, Voll +30 %) und bei `mpeg2.ts` skip um etwa 19 %; das ist im alten Modul gleich (+0,4 bis +0,5 % Abstand alt/neu), also keine Folge der Stufen.

**Tests:** `cargo test --release -p oxiframe-video -p oxiframe-video-wasm` alle grün (u. a. 31 Einheiten, `frame_threads`, `hevc_bitexact`, `hevc_mc_simd`, `mpeg_ps_ts_index`, `parallel_parts`, `reject`, `robust`, `scale_bitexact`, `swscale`; 1 bzw. 2 ignorierte Tests unverändert); `cargo test --release -p oxiframe-core -p oxiframe-wasm` grün (61 + 4 Tests). Die Tests laufen nativ; ein eigener WASM-Testlauf (z. B. `wasm32` mit Laufzeit) ist im Repo nicht vorgesehen, die Prüfung der Module ist `scripts/wasmrun --ref`.

**Nicht geprüft:**
- `tests/reference.rs` **nicht ausgeführt** (`THREATEXCHANGE_DIR` nicht gesetzt).
- `oxiframe-wasm` (Kern-Modul): nur gebaut, Unit-Tests nativ und ein `info`-Aufruf in wasmtime (17 430 Fuel, 1,1 MiB). Der Korpus-Lauf von `wasmrun` (`testdata/corpus`) ist nicht vorhanden, `hash_frames`/`compare` im Modul daher nicht gegen die native Ausgabe verglichen. Das Modul ist gegenüber dem alten Bau (2026-12-14) nicht byte-gleich; wegen der Änderung an `pdq_fast.rs` (v128-Pfad unverändert) ist die PDQ-Prüfung indirekt durch die Video-Läufe belegt (dort läuft derselbe v128-PDQ).
- Kein ffmpeg-Referenzlauf für `mpeg2.ts` (nur native CLI); kein PS-Clip (nur ein Transportstrom vorhanden); nur `--seconds-per-hash 1`, keine `--downsample`-/Embedding-Läufe, keine Läufe bei 4K, nur 4 Threads (nicht 6).
- Keine Aufschlüsselung des Fuel-Aufschlags nach Commits (siehe oben); Wanduhr nicht ausgewertet (Fremdlast).

## 16. Stufe 4: Reste (HEVC-Threads, Embedding-Threads) (2026-12-24)

Zwei Reste aus 14.5: (A) HEVC `with_threads` im Hash-Pfad, (B) Bild-Threads auch bei Läufen mit Bildern an `on_frame` (Embeddings). Alle Zahlen **[gemessen]** am 2026-12-24 (17:00 bis 19:20 Uhr), derselbe Rechner
(6 Kerne), Release-Build, `CARGO_TARGET_DIR=/work/ahornblatt-target`. Basis ist `HEAD` (`6a95a72`) als Binärkopie (`oxiframe.base`), neu der Stand dieser Stufe (`oxiframe.new`), beide aus demselben Quellbaum;
**die Maschine war nicht leer** (fremde Dauerlast, `uptime` je Reihe unten, Last 1 bis 9). Deshalb **abwechselnd** gemessen (Basis, neu, Basis, neu, ...), Median aus 5 [Min..Max] nach einem verworfenen Vorlauf je Binärdatei.
Befehl je Zeile: `/usr/bin/time -f "%e %U %S %M" oxiframe.<base|new> --threads T hash CLIP` (CPU = user + sys, Speicher = Spitzen-RSS); Schleife in Shell im Scratchpad (nicht im Repository). Python wurde nicht benutzt.
Testmaterial (nicht im Repository, `/work/perf-reste/`, mit lokalem `ffmpeg`/`libx265` aus `bbb30.mp4` erzeugt, `-preset veryfast -crf 24`, nur als Werkzeug): `hevc1080.mp4` (1920x1080, 902 Pakete, 7 IRAP),
`hevc1080one.mp4` (902 Pakete, **1 IRAP**, `keyint=9999`), `hevc1080s.mp4` (die ersten 14 s, 420 Pakete, 5 IRAP, kurzer Film); dazu `hevc720.mp4` (`/work/oxiframe-measure`, 600 Pakete, 13 IRAP). Die Hashes aller vier
Clips sind bei 1, 2, 4, 6 Threads gleich dem einkernigen Lauf der Basis; `scripts/compare-films.sh --threads 6` mit ffmpeg-Referenz auf den drei 1080p-Clips: gleich 3, Abweichungen 0.

### 16.1 Etappe A: HEVC-Bild-Threads (`rust_h265::Decoder::with_threads`) [umgesetzt, streng]

**Was:** `HevcDecoder::with_threads(n)` (`crates/oxiframe-video/src/hevc.rs`) schaltet `with_threads` des Dekoders ein (Bild-Threads, bei `entropy_coding_sync_enabled_flag` auch Wellenfront). `hash_track_scaled_threads` (`pipeline.rs`) ruft ihn
jetzt auch für HEVC auf, mit derselben Regel wie bei H.264 (3c): **streng**, jeder Fehler (auch ein später gemeldeter aus `Decoder::next_error`, geprüft nach jedem NAL und nach `flush`), jede Panik und jede Abweichung der Bildzahl
wiederholt den **ganzen Lauf mit dem seriellen Dekoder**, dessen Ergebnis oder Fehler gilt (gleiche `unsupported:<grund>`-Meldungen und Exit-Codes). Zuteilung je Teil in `parts::plan` (`src/ingest.rs`) wie bei H.264: Bild-Threads nach
geschätzter Arbeit, Gesamtzahl der Marken bleibt `threads`, 1 bis 4 je Teil, Beschleunigungstabelle HEVC `1,0 / 2,2 / 2,4 / 2,6` (gemessen an einem Teil, siehe unten). Dazu eine Korrektur der Schätzung: ein nicht leerer HEVC-Teil dekodiert
zusätzlich das GOP vor seinem CRA (Vorlauf, 3a); die Schätzung zählt dieses GOP jetzt für jeden Teil ab dem zweiten mit (ohne Scan ist der NAL-Typ unbekannt, also eine Obergrenze). `third_party/rust_h265` ist **nicht** geändert
(nur `ORIGIN.md`). Nicht für WASM: `HevcDecoder::new` bleibt einkernig, `frame_threads` ist dort immer 1 (Abschnitt 16.4).

**Skalierung eines einzelnen Teils** (`oxiframe-video --skip hevc1080one.mp4`, `OXIFRAME_VIDEO_FRAME_THREADS=n`, gleiche Hashes bei allen n): Wand 6,18 / 2,74 / 2,59 / 2,31 / 2,13 s bei 1 / 2 / 3 / 4 / 6 Bild-Threads (2,25 / 2,4 / 2,7 / 2,9-fach),
CPU 6,2 / 6,7 / 6,9 / 6,9 / 7,0 s, RSS 68 / 94 / 106 / 123 / 147 MiB (rund 16 MiB je zusätzlichem Thread, unter der Grenze 150 MiB je Thread bei 1080p). x265 setzt Wellenfront standardmäßig; ob andere Encoder (ohne WPP) ähnlich skalieren, ist **nicht gemessen**.

**Wand / CPU, Median aus 5 [Min..Max], abwechselnd:**

| Clip, 1 Hash/s | Threads | Basis Wand / CPU | neu Wand / CPU | Änderung Wand | RSS Basis / neu |
|---|---|---|---|---|---|
| `hevc1080.mp4` (7 IRAP) | 2 | 6,50 [6,40..6,61] / 11,41 | **5,91** [5,80..6,11] / 11,36 | **-9 %** | 145 / 145 MiB |
| | 4 | 3,95 [3,90..4,08] / 12,10 | **3,45** [3,42..3,51] / 12,37 | **-13 %** | 252 / 270 MiB |
| | 6 | 3,53 [3,42..3,67] / 12,68 | **3,16** [2,84..3,27] / 13,10 | **-10 %** | 350 / 337 MiB |
| `hevc1080one.mp4` (1 IRAP) | 2 | 6,05 [6,01..6,22] / 6,07 | **2,83** [2,60..2,87] / 6,78 | **-53 %** | 69 / 92 MiB |
| | 4 | 6,02 [5,95..6,09] / 6,06 | **2,42** [2,38..2,60] / 7,12 | **-60 %** | 69 / 122 MiB |
| | 6 | 6,00 [5,86..6,27] / 6,07 | **2,53** [2,35..4,68] / 7,21 | **-58 %** | 70 / 132 MiB |
| `hevc1080s.mp4` (14 s, 420 Pakete) | 2 | 5,10 [5,08..6,04] / 5,08 | **2,37** [2,35..2,59] / 5,59 | **-54 %** | 70 / 91 MiB |
| | 4 | 5,07 [5,05..5,14] / 5,07 | **2,03** [2,01..2,06] / 6,04 | **-60 %** | 70 / 122 MiB |
| | 6 | 5,07 [5,05..5,12] / 5,07 | **2,01** [2,00..2,08] / 6,01 | **-60 %** | 70 / 122 MiB |
| `hevc720.mp4` (13 IRAP) | 2 | 1,31 [1,30..1,37] / 2,61 | 1,34 [1,33..1,38] / 2,57 | +2 % (Rauschen) | 65 / 66 MiB |
| | 4 | 0,94 [0,93..0,97] / 3,45 | 0,95 [0,93..0,98] / 3,43 | +1 % (Rauschen) | 117 / 119 MiB |
| | 6 | 0,76 [0,72..0,87] / 3,65 | **0,72** [0,69..0,81] / 3,67 | -5 % | 165 / 167 MiB |

`uptime` der Reihe: Beginn 17:12 `2,09 2,17 1,66`, Ende 17:26 `3,38 3,40 2,70`. Die zwei Zielklassen: **Filme mit wenigen IRAP und kurze Filme** (1080p) werden 2,1- bis 2,5-fach schneller (CPU +10 bis +19 %); die Teile-Läufe mit gleichmäßigen Teilen
(`hevc720.mp4`) bekommen **keine** Bild-Threads (jeder Teil liegt unter der mittleren Last), dort ändert sich nur bei 6 Threads etwas (-5 %, durch die genauere Schätzung und die Zusatz-Marken am Ende; bei 2 und 4 Threads +1 bis +2 %
innerhalb des Rauschens). Das Abbruchkriterium (unter 3 % auf den Zielclips) greift für die 1080p-Clips nicht; für `hevc720.mp4` ist der Gewinn bei 2 und 4 Threads **null** (nicht freigegeben als Gewinn, nur als „nicht schlechter“).
Speicher je Thread liegt bei 1080p unter 25 MiB (Spitze `hevc1080one.mp4` 6 Threads: 132 MiB gegen 70 MiB mit 4 Bild-Threads).

**Fehlerverhalten und Bitgleichheit [gemessen]:**

- **608 Läufe** (`hevc720.mp4`, `hevc1080.mp4`, `hevc1080one.mp4`, `hevc1080s.mp4`; je Clip 50 Läufe bei 2, 4 und 6 Threads und 2 bei 1 Thread) mit `OXIFRAME_VERBOSE`: SHA-256 der Ausgabe gleich dem einkernigen Lauf der Basis, **0 Abweichungen, 0 Rückfälle**
  (neu: `OXIFRAME_VERBOSE` meldet auch den stillen Rückfall eines Teils auf den seriellen Dekoder, „Lauf mit Bild-Threads verworfen“; ohne diese Zeile wäre ein dauernd scheiternder paralleler Pfad nur an der Zeit zu erkennen).
- 224 Vergleiche Basis gegen neu (Ausgabe, Exit-Code, Fehlertext) auf allen 28 Clips von `tests/golden/clips` (darunter `hevc_main.mp4`, `hevc_main10.mkv`, `reject_hevc.ts`) bei 1, 2, 4, 6 Threads, mit und ohne erzwungene Teile (`OXIFRAME_MIN_PACKETS_FOR_PARTS=0`): 0 Abweichungen.
- **384 Vergleiche auf 48 beschädigten Kopien** (1 bis 6 zufällige Bytes überschrieben, 12 Kopien je von `hevc_main.mp4`, `hevc_main10.mkv`, `open_gop.mkv`, `pyramid.mp4`; 1/2/4/6 Threads, mit und ohne erzwungene Teile): Ausgabe, Exit-Code und Fehlertext gleich, 0 Abweichungen;
  36 dieser Läufe fielen auf den seriellen Dekoder zurück (der parallele Lauf war gescheitert).
- Tests: `crates/oxiframe-video/tests/frame_threads.rs` jetzt mit `hevc_main.mp4`, `hevc_main10.mkv`, `reject_hevc.ts` (drei Modi, 2/3/4 Bild-Threads, je 5-mal), beschädigten Kopien beider HEVC-Clips (je 10 Startwerte) und einem optionalen Lauf über einen
  Ordner (`OXIFRAME_THREAD_CLIPS`): mit den 18 von `hevc_bitexact.rs` beschriebenen `libx265`-Fällen (u. a. `slices`, `wpp`, `nowpp_nosao`, `open_gop`, `interlaced`, `lossless`, `weighted`, `main10`, `bt2020_10`) und je 4 beschädigten Kopien: alle gleich seriell.
- **Panik-Test:** `hevc::tests::panic_during_a_threaded_run_falls_back_to_the_serial_result` löst in einem Lauf mit 4 Bild-Threads eine Panik des aufrufenden Threads mitten im Strom aus (Paket 0, 1, 9, 20, 40; Haken nur in `#[cfg(test)]`): kein Hänger (120-s-Wächter,
  der Dekoder mit laufenden Bild-Threads wird beim Abwickeln freigegeben), Ergebnis gleich seriell. `ingest::parts_tests::worker_panic_does_not_hang_and_gives_the_single_core_result`: Panik des Arbeiters in Teil 0, 1, 3 und dem letzten (2/4/6 Threads, H.264 und HEVC, mit und ohne
  Bilder; Marken kommen zurück, wartende Arbeiter wachen auf, Rückfall liefert das Ergebnis des einkernigen Laufs). Eine Panik **in einem Arbeiter-Thread von `rust_h265`** selbst wurde nicht ausgelöst (kein Haken im Fremdcode); laut Code (`parallel.rs`) fängt der Pool die Panik
  ab und gibt sie über `join` zurück (`picture_thread`: abgebrochenes Bild wird zum Fehler `picture abandoned before its end`).

### 16.2 Etappe B: Bild-Threads bei Läufen mit Bildern (Embeddings) [umgesetzt, gepuffert]

**Entwurf (kein Bild doppelt, byte-gleiche Bilder):** `oxiframe_video::hash_track_buffered_threads` (`pipeline.rs`) rechnet einen Teil (oder einen kurzen Film) mit Bild-Threads im strengen Modus und **sammelt** die Bilder; nur wenn der Lauf ohne
Fehler und Panik zu Ende ist, kommen Bericht und Bilder zurück (aufsteigende Nummer, byte-gleich zum seriellen Lauf). Bei jedem Fehler, jeder Panik, Feldkodierung, einem anderen Codec oder wenn der Puffer `MAX_BUFFERED_BYTES` (32 MiB je Lauf) überschreitet,
liefert die Funktion `None`, **ohne dass je ein Bild geliefert wurde**; `parts::run_part` rechnet dann seriell und streamt wie bisher (dessen Ergebnis oder Fehler gilt, die Prüfung der gelieferten Bilder im Rückfall von `parts::run` bleibt unverändert).
Nach dem erfolgreichen parallelen Lauf gibt der Teil seine Marken zurück, bevor er die Bilder in den Kanal schreibt (der Hauptthread bettet langsam ein); vor dem seriellen Weiterlaufen behält er nur eine Marke. Mit Bildern bleibt die Teilreihenfolge
aufsteigend (Fenster `2 · threads` Teile), aber `parts::plan` vergibt auch hier Bild-Threads nach der Schätzung. Kurze Filme (unter 600 Pakete) mit Bildern nutzen `min(threads, 4)` Bild-Threads im Voll-Lauf (`run_full_threads`), ebenfalls gepuffert.
Vorab-Prüfung (`buffering_fits`): passen die erwarteten Bildbytes (Größe nach Skalierung, Zahl der gewählten Bilder des Teils) nicht in den Puffer (z. B. 1080p ohne `--downsample`, jedes Bild), läuft der Teil seriell wie bisher; ein Abbruch des
Puffers wäre sonst verlorene Arbeit. Embeddings skalieren auf 224x224 (150 KiB je Bild): ein Puffer fasst rund 200 Bilder.

**Wand, `oxiframe embed-index build --no-cache --model /work/siglip-model -o X bbb30.mp4`** (SigLIP base-patch16-224 aus `scripts/fetch-model.sh`, Prüfsumme geprüft; 1 Bild/s, 31 Bilder; Median aus 5, abwechselnd; Basis gegen neu):

| Clip | Threads | Basis Wand / CPU | neu Wand / CPU | Änderung Wand | RSS |
|---|---|---|---|---|---|
| `bbb30.mp4` | 1 | 23,63 [22,63..24,38] / 43,7 | 23,67 [22,41..24,16] / 43,8 | 0 % (kein Bild-Thread bei 1 Thread) | 1555 / 1556 MiB |
| | 2 | 13,49 [13,05..13,72] / 37,8 | 13,27 [13,11..13,37] / 38,1 | -1,6 % (**unter 3 %**, keine Bild-Threads zugeteilt) | 1556 / 1556 MiB |
| | 4 | 12,80 [12,48..13,23] / 38,6 | 12,57 [12,54..12,95] / 38,5 | -1,8 % (**unter 3 %**, keine Bild-Threads zugeteilt) | 1556 / 1556 MiB |
| | 6 | 12,60 [12,52..12,70] / 38,9 | **11,36** [11,17..12,21] / 39,6 | **-9,8 %** | 1556 / 1556 MiB |
| `bbb30.mp4`, zweite Reihe | 6 | 13,94 [13,23..15,21] / 39,6 | **12,35** [11,65..13,03] / 40,0 | **-11,4 %** (Last 7) | 1556 / 1556 MiB |
| `hevc1080one.mp4` (1 IRAP, 1080p) | 2 | 16,67 [15,02..17,05] / 35,5 | **14,29** [12,91..14,72] / 35,8 | **-14 %** | 1556 / 1556 MiB |
| | 6 | 17,05 [16,98..17,14] / 36,1 | **14,24** [14,04..14,44] / 36,7 | **-16 %** | 1556 / 1556 MiB |

`uptime`: Beginn der ersten Reihe 17:34 `2,08 2,10 2,26`, Ende 17:45 `6,05 5,19 3,61`; zweite Reihe 18:47 bis 18:55 `6,80..9,46` (hohe Fremdlast, daher nur zur Bestätigung). Der Gewinn kommt von den **großen Teilen** (bei `bbb30.mp4` die Teile 17 und 20 mit je 2 Bild-Threads);
bei 2 und 4 Threads bekommt kein Teil Bild-Threads (jeder Teil unter der mittleren Last), der Code läuft dann wie vorher, die -1,6/-1,8 % sind Rauschen. Das **Abbruchkriterium (unter 3 %) greift also bei `bbb30.mp4` mit 2 und 4 Threads** (dort nichts zu gewinnen, nichts zurückgenommen:
die Änderung hat dort keine Wirkung), bei 6 Threads (der Standard auf diesem Rechner: `min(Kerne, 8)`) nicht. Der Lauf bleibt vom SigLIP-Vorwärtslauf bestimmt (0,4 bis 0,5 s je Bild im Hauptthread; `candle` nutzt dabei selbst mehrere Kerne, CPU 38 s bei 12 s Wand);
gespart wird nur der Anteil, den der Hauptthread auf Bilder wartet. **Speicher:** Spitzen-RSS gleich der Basis (1556 MiB); der Puffer liegt bei höchstens 32 MiB je Arbeiter (hier rund 5 MiB bei 31 Bildern), die Obergrenze Basis + 300 MiB wird eingehalten.

**Gleichheit der Ergebnisse [gemessen]:** `embed-index build` mit `--seconds-per-hash 5` (7 Bilder; schneller): **180 Läufe** (`bbb30.mp4`, `hevc1080one.mp4`, `hevc1080s.mp4`, je 60 Läufe zu gleichen Teilen 2/4/6 Threads), die Indexdatei ist in **allen 180 Läufen Byte für Byte gleich** der Datei des einkernigen Laufs der Basis,
**0 Rückfälle** (keine Zeile „verworfen“); in den Wandzeit-Reihen (`--seconds-per-hash 1`): 20 + 5 + 10 Läufe, alle Dateien gleich. `embed-compare` (Min-Treffer 2) und `embed-index query` bei 2, 4, 6 Threads: Ausgabe und Exit-Code gleich dem einkernigen Lauf der Basis.
Tests: `ingest::parts_tests::parts_equal_the_single_core_run_with_images` (H.264 `.mp4`/`.ts`, HEVC `.mp4`/`.mkv`, 2/3/4/6/8 Threads: Hashes **und** Bildbytes gleich einkernig), `failing_part_falls_back_without_duplicate_or_missing_images` (H.264 und HEVC, Fehler in Teil 0, 1, 2, 5, 15) und
`worker_panic_does_not_hang_and_gives_the_single_core_result` (siehe 16.1).

### 16.3 Prüfungen

`cargo fmt --check` sauber. `cargo clippy --release --workspace --all-targets`: keine Warnungen. `cargo clippy --release -p oxiframe-wasm -p oxiframe-video-wasm --target wasm32-unknown-unknown`: sauber. `cargo test --release --workspace --no-fail-fast`: 392 bestanden, 8 ignoriert,
1 Fehler (`query_sampling`, `dense_query_against_sparse_index`, bekannt, nicht angefasst). `scripts/compare-films.sh --threads 6` und `--threads 1` (mit `--ref-dir /work/perf-stage2/ref`) auf `tears60.mov`, `bbb30.mp4`, `hevc720.mp4`: je gleich 3, abgelehnt 0, Abweichungen 0.
Die `Cargo.lock`-Dateien (Wurzel, `testdata`, `scripts/wasmrun`) sind unverändert (`git status`), keine neuen Abhängigkeiten (nur `std::thread`).

### 16.4 WASM

`oxiframe-wasm` und `oxiframe-video-wasm` sind im Verhalten unverändert und einkernig: `HevcDecoder::with_threads`, `hash_track_scaled_threads` und `hash_track_buffered_threads` werden dort nie aufgerufen (`frame_threads = 1`). Modul neu gebaut, `scripts/wasmrun ... video <clip> --mode full|skip
[--parts 8 --threads 4] --mem 256 --ref <clip>.ref.sph1.json` auf `hevc720.mp4` und `tears60.mov`: alle 8 Läufe **BITGLEICH**; der Fuel ist **identisch** zu Abschnitt 15 (z. B. `hevc720.mp4` voll 5,9116·10¹⁰, skip 3,2950·10¹⁰; `tears60.mov` voll 2,2388·10¹¹, skip 1,1461·10¹¹), der Modul-Speicher unverändert (33,8 / 37,9 MiB).

### 16.5 Nicht umgesetzt, verworfen, nicht geprüft

- **Verworfen (Zahl):** nichts zurückgenommen. Unter der 3-%-Grenze liegen `bbb30.mp4`-Embeddings bei 2 und 4 Threads (-1,6 % / -1,8 %, dort ohne Wirkung der Änderung) und `hevc720.mp4` bei 2 und 4 Threads (+2 % / +1 %, Rauschen); sie sind **kein** Gewinn dieser Stufe.
- **Nicht gemessen:** x265-fremde Encoder (kein WPP, andere GOP-Struktur) und HEVC aus Hardware-Encodern; 4K-HEVC (Speicher je Thread, `MAX_PIXELS`); Rechner mit mehr als 6 Kernen; Embedding-Läufe mit `--seconds-per-hash 0` und ohne `--downsample` (dort
  greift die Vorab-Prüfung `buffering_fits` und der Lauf bleibt seriell, Verhalten wie vorher); `embed-compare` und `embed-index query` auf Zeit (nur Gleichheit der Ausgabe); `--query-seconds-per-hash`; `tests/reference.rs` (`THREATEXCHANGE_DIR` nicht gesetzt); Korpus-Lauf von `oxiframe-wasm`.
- **Risiken:** (1) Der strenge HEVC-Modus verlässt sich darauf, dass `rust_h265` mit Threads jeden Fehler meldet (`decode_nal` oder `next_error`) und dass ein paralleler Lauf ohne Fehler dieselben Bilder liefert wie der serielle; belegt durch die oben genannten Läufe (auch beschädigte Dateien, 18 x265-Fälle), nicht
  bewiesen. `generated_reference_count` (fehlende Referenzen, `unsupported:hevc_missing_reference`) wird im Hauptthread gezählt; mit Threads nicht eigens mit fehlenden Referenzen gegen die Reihenfolge der Fehlermeldungen geprüft (jeder Fehler führt ohnehin zum seriellen Lauf). (2) `rust_h265` benutzt `unsafe`-Tabellen (`shared.rs`),
  deren Soundness nicht unabhängig bewiesen ist (`ORIGIN.md`); Bild-Threads nutzen diesen Pfad stärker. (3) Die Schätzung der Arbeit je HEVC-Teil nimmt für jeden Teil ab dem zweiten ein Vorlauf-GOP an; bei IDR-Strömen ist sie dann zu hoch (nur Reihenfolge und Thread-Zahl, nie das Ergebnis). (4) Mit Bildern hält ein Arbeiter bis zu 32 MiB Bilder bis der Hauptthread sie abnimmt;
  bei vielen gleichzeitig fertigen Teilen und kleinem Fenster ist das höchstens `threads · 32 MiB`.

## 17. Stufe 5: AVX2 (2026-12-24)

Auftrag: AVX2 für die nativen x86-Kerne prüfen und nur umsetzen, wo es sich belegt lohnt (Reste aus 4.1, 12.3 und 13.4). Abbruchkriterium: unter 3 % Gesamt-CPU gewonnen → zurücknehmen.
**Ergebnis: Es bleibt kein AVX2-Code im Baum.** Vier Kerne wurden gebaut und gemessen, alle bitgleich; keiner erreicht die 3 % in allen Messreihen (Zahlen unten, Verworfenes mit Zahl). Der Quelltext
steht auf dem Stand von `a3fb55d` (nur diese Doku ist geändert). Der beste Kandidat (PDQ-Graustufen mit AVX2) liegt als Patch außerhalb des Repositories (`/work/perf-reste/stage5/avx2-pdq-gray.patch`, gegen `a3fb55d`).

Alle Zahlen **[gemessen]** am 2026-12-24 (19:40 bis 22:07 Uhr) auf demselben Rechner: i5-8500 (6 Kerne ohne SMT; `/proc/cpuinfo`: AVX2 ja, **AVX-512 nein**), Release-Build, `CARGO_TARGET_DIR=/work/ahornblatt-target`, `CARGO_BUILD_JOBS=2`.
**Die Maschine war nicht leer** (fremde Prozesse: `chrome`, `rustc`, k3s; `uptime`-Last 1 bis 13); deshalb **abwechselnd** gemessen (Binärdatei A, B, A, B, ...; erster Durchgang verworfen), Median aus 3 bis 7 Läufen mit [Min..Max], CPU = user + sys
(`/usr/bin/time -f "%e %U %S"`), zusätzlich `perf stat -e cycles:u,instructions:u` (Zyklen sind von der Taktfrequenz unabhängig). Die Messschleifen (Shell, im Scratchpad) und ihre Rohausgaben liegen unter `/work/perf-reste/stage5/series1.out` bis `series4.out`.
Python wurde nicht benutzt. Messungen der Kerne einzeln: `oxiframe-video --seconds-per-hash S CLIP` (einkernig, gleiche Bibliotheken wie `oxiframe hash --threads 1`); Endstand: `oxiframe --threads T --seconds-per-hash S hash CLIP`.

### 17.1 Neues Profil (`perf record -F 999`, 1 Thread, Stand `a3fb55d`, Anteil an der CPU)

| Clip, Modus | größte Symbole |
|---|---|
| `tears60.mov`, 1 Hash/s | `parse_residual_block_cavlc` 13,5 %, `deblock::filter_frame_inner` 9,1 %, `decode_cavlc_mb` 7,6 %, `chroma_mc` 4,2 %, `luma_mc_stride` 3,7 %, `predict_chroma_part` 3,1 %, `ssse3_chroma_bilinear_block` 2,9 %, `deblock_luma_lines` 2,6 % |
| `bbb30.mp4`, 1 Hash/s | `chroma_mc` 8,2 %, `filter_frame_inner` 7,9 %, `luma_mc_stride` 7,8 %, `decode_cabac_mb` 6,9 %, `predict_chroma_part` 5,2 %, `memset` 3,8 %, `decode_residual_cabac_field` 3,5 %, `finalize_mb_info_range` 3,1 %, `decode_b_skip_mb` 3,1 %, `weighted_bi_implicit` 2,4 % |
| `hevc720.mp4`, 1 Hash/s | `mc_luma_i16` 10,4 %, `motion_compensation_pu` 9,1 % (+ Closure 7,2 %), `filter_luma_edge` 5,6 %, `filter_u8_ssse3::<8>` 5,5 %, `mc_luma` 4,1 %, `decode_residual_coding` 4,1 %, `memmove` 3,9 %, `filter_u8_ssse3::<4>` 3,7 %, `idct_32x32_skip` 3,2 % |
| `hevc1080s.mp4`, 1 Hash/s | `motion_compensation_pu` 9,8 % (+ Closure 4,1 %), `mc_luma_i16` 9,2 %, `filter_luma_edge` 6,6 %, `decode_residual_coding` 6,1 %, `idct_32x32_skip` 6,0 %, `filter_u8_ssse3::<8>` 5,9 %, `memmove` 5,0 %, `sao_edge_filter` 3,3 %, `filter_u8_ssse3::<4>` 2,8 %, `filter_i16::<8>` 2,4 % |
| `tears60.mov`, jeder Frame | `pdq_fast::hash_rgb24` 13,4 %, `parse_residual_block_cavlc` 8,7 %, `filter_frame_inner` 6,3 %, `decode_cavlc_mb` 5,1 %, `yuv_x86::convert_row` 5,0 %, `pass_x` 2,8 %, `pass_y` 2,0 % |
| `bbb30.mp4`, jeder Frame | `hash_rgb24` 21,6 %, `pass_x` 6,1 %, `convert_row` 5,9 %, `pass_y` 4,9 %, `filter_frame_inner` 3,6 %, `chroma_mc` 3,5 %, `luma_mc_stride` 3,3 %, `pass_x_decimated` 2,5 % |
| `hevc720.mp4`, jeder Frame | `hash_rgb24` 21,3 %, `convert_row` 7,9 %, `pass_x` 5,3 %, `pass_y` 3,9 %, `mc_luma_i16` 3,5 %, `motion_compensation_pu` 3,4 % |
| `hevc1080s.mp4`, jeder Frame | `hash_rgb24` 24,0 %, `pass_x` 7,0 %, `convert_row` 6,6 %, `pass_y` 5,6 %, `motion_compensation_pu` 3,4 %, `mc_luma_i16` 3,0 % |

(`hash_rgb24` enthält die inlined Graustufen-Umwandlung, `fill_t` und die beiden Transponierungen; laut `perf annotate` rund 35 bis 40 % davon Graustufen (`pinsrw`, `mulps`, `addps`), rund 20 bis 25 % strided Laden/Speichern der Transponierung.)

### 17.2 Obergrenze: ganzes Programm mit AVX2 übersetzt

Bevor Kerne von Hand verbreitert wurden, ein Probelauf als Obergrenze der automatischen Vektorisierung: `RUSTFLAGS="-C target-feature=+avx2"`, eigenes Zielverzeichnis, `oxiframe-video` einkernig, 3 Läufe abwechselnd gegen den normalen Build
(gleiche Ausgabe: SHA-256 auf `hevc720.mp4`, jeder Frame, gleich). Das verbreitert nur, was LLVM selbst vektorisiert (und kodiert alle SSE-Intrinsics als VEX), nicht die handgeschriebenen 128-Bit-Kerne:

| Clip | 1 Hash/s normal / AVX2 | Änderung | jeder Frame normal / AVX2 | Änderung |
|---|---|---|---|---|
| `hevc720.mp4` | 2,78 / 2,61 s | -6,1 % | 7,72 / 7,47 s | -3,2 % |
| `bbb30.mp4` | 14,75 / 14,08 s | -4,5 % | 34,90 / 34,21 s | -2,0 % |
| `tears60.mov` | 14,81 / 14,40 s | -2,8 % | 22,56 / 22,15 s | -1,8 % |

Mehr als 2 bis 6 % liegen für automatische AVX2-Vektorisierung nicht drin; sie ist keine Quelle für 3 % je Kern. `uptime` zu Beginn 19:45 `1,57 2,37 3,64`.

### 17.3 Auswahl der Kandidaten (Begründung aus dem Profil)

- **YUV→RGB** (`convert_row`, 5,0 bis 7,9 % bei jedem Frame, 0 bei 1 Hash/s): reine Ganzzahlrechnung auf 16 Pixeln je Durchlauf; 256 Bit füllt sich (32 Pixel). **Gebaut.**
- **PDQ-Graustufen** (Teil von `hash_rgb24`, 13 bis 24 % bei jedem Frame): `pinsrw`-Einzelladungen und 4 x 4-Transponierung; 8 Pixel je Durchlauf und 8 x 8-Block sind natürlich. **Gebaut.**
- **PDQ-Transponierung** (der strided Rest von `hash_rgb24`): 8 x 8 statt 4 x 4. **Gebaut** (nach 13.4 war Cache-Blockung wirkungslos, deshalb nur als Test).
- **HEVC-MC-Filter** (`filter_u8_ssse3` beide Breiten zusammen 8,7 bis 9,1 %, `filter_i16` 2,4 % bei 1 Hash/s): `vpmaddubsw`/`vpmaddwd` auf 32 Bytes bzw. 16 `i16`. **Gebaut.** Die in 13.4 als LLVM-vektorisiert genannten `mc_luma_i16`/`motion_compensation_pu` (zusammen rund 25 %) sind mit der Obergrenze aus 17.2 (hevc720, 1 Hash/s -6,1 % für *alles*) abgedeckt.
- **PDQ `pass_x`/`pass_y`/`pass_x_decimated`** (zusammen 6 bis 15 % bei jedem Frame): **nicht gebaut.** Die Durchläufe sind durch die Division je Ausgabe begrenzt (`divps`; die Fensterbreite ist keine Zweierpotenz, ein Kehrwert wäre nicht bitgleich). Nach den Durchsatzwerten für Skylake (aus
  dem Gedächtnis, **nicht gemessen**: `divps` xmm 4 Lanes je 3 Takte, ymm 8 Lanes je 5 Takte, also 0,75 gegen 0,625 Takte je Lane) wären höchstens rund 17 % dieser 6 bis 15 % zu holen (unter 2,5 % gesamt) und der Umbau auf einen 8-Lane-Typ `F8` mit gemeinsamem `box_seq` ist groß. [geschätzt]
- **H.264 `chroma_mc`, `luma_mc_stride`** (zusammen 8 bis 16 % bei 1 Hash/s): **nicht gebaut.** `perf annotate` (`bbb30.mp4`, 1 Hash/s): in `chroma_mc` entfallen 26,7 % der Funktion auf drei `div`-Befehle (14,6 + 10,1 + 2,0 %), in `luma_mc_stride` 33,7 % auf *einen* `movups`-Ladebefehl des Voll-Pel-Kopierens (Cache), 5,2 % auf `div`. Weder Division noch Laden werden mit 256 Bit schneller; die
  Halbpel-/Bilinearkerne sind schon SSE (`ssse3_chroma_bilinear_block` 2,9 %, ebenfalls unter 3 %).
- **H.264-Entblockung:** `deblock_luma_lines` 2,6 % (`tears60.mov`), auch eine kostenlose Verdopplung läge unter 3 %; die 8 bis 9 % in `filter_frame_inner` sind die skalare Bestimmung von bS und die Schleifen, kein Breitenproblem. Zwei Kanten gleichzeitig wäre ein Umbau von `deblock.rs` (12.3) und würde nur die 2,6 % verdoppeln. **Nicht gebaut.**
- **`weighted_bi_implicit`** 2,4 %, **IDCT/Residuum/Intra** je 2 bis 2,5 % (13.4), **`idct_32x32_skip`** 3,2 bis 6,0 % (HEVC, zeilenweise, nicht untersucht), **CAVLC/CABAC**: nicht gebaut (unter 3 % bzw. nicht SIMD-tauglich).

### 17.4 Gebaute Kerne und Messung (alle bitgleich, alle zurückgenommen)

Jeder Kern: Laufzeiterkennung `is_x86_feature_detected!("avx2")`, Rückfall auf den SSE-Kern, `unsafe` nur im Kern mit `// SAFETY:`, `#[target_feature(enable = "avx2")]`; kein FMA (AVX2 schließt es nicht ein, Intrinsics verschmelzen nie), `vzeroupper` setzt LLVM beim Verlassen
der `target_feature`-Funktionen selbst (`objdump` der Binärdatei: 29 `vzeroupper` in `convert_row_avx2` und `fill_rows8`).

| Kern | Datei | Modus, 1 Thread | vorher / nachher (CPU s, Median [Min..Max]) | Änderung | Entscheidung |
|---|---|---|---|---|---|
| YUV→RGB, 32 Pixel je Durchlauf (`convert_row_avx2`, 16 Paare; Rest SSE) | `yuv_x86.rs`, `yuv.rs` | jeder Frame, `hevc720.mp4` (7 Läufe) | 7,75 [7,68..7,95] / 7,41 [7,39..7,54] | **-4,4 %** (Zyklen -5,3 %) | |
| | | jeder Frame, `bbb30.mp4` (3) | 34,78 [34,67..34,96] / 34,16 [34,02..34,57] | -1,8 % (Zyklen -2,5 %) | |
| | | jeder Frame, `tears60.mov` (3) | 22,40 [22,37..22,53] / 21,88 [21,82..21,94] | -2,3 % (Zyklen -2,5 %) | **Mittel -2,8 % (unter 3 %) → zurückgenommen** |
| PDQ-Graustufen AVX2 (8 Pixel, 8 x 8-Block; `fill_rows8`) | `pdq_fast.rs` | jeder Frame, `hevc720.mp4` (7) | 7,41 / 7,08 [6,98..7,21] (auf dem YUV-Stand) | -4,4 % (Zyklen -7,0 %) | |
| | | jeder Frame, `bbb30.mp4` (3) | 34,16 / 33,22 [32,89..33,37] | -2,8 % | |
| | | jeder Frame, `tears60.mov` (3) | 21,88 / 21,13 [20,99..21,24] | -3,4 % | |
| PDQ-Transponierung 8 x 8 (`avx2_gray::transpose`) | `pdq_fast.rs` | jeder Frame, `hevc720.mp4` (7) | 7,08 / 7,02 [6,92..7,33] | -0,8 % | |
| | | jeder Frame, `bbb30.mp4` (3) | 33,22 / 32,04 [31,96..32,24] | -3,6 % | |
| | | jeder Frame, `tears60.mov` (3) | 21,13 / 20,93 [20,55..20,93] | -0,9 % | **Mittel -1,8 % → zurückgenommen** |
| HEVC-MC AVX2 (`filter_u8_avx2` 32 Ausgaben, `filter_i16_avx2` 16 Ausgaben) | `mc_x86.rs` | 1 Hash/s, `hevc720.mp4` (5) | 2,76 [2,74..2,77] / 2,81 [2,78..2,86] | **+1,8 %** (schlechter) | |
| | | 1 Hash/s, `hevc1080s.mp4` (5) | 5,01 [4,98..5,03] / 5,04 [5,02..5,11] | +0,6 % | |
| | | jeder Frame, `hevc720.mp4` (5) | 7,13 [6,92..7,14] / 7,11 [6,94..7,22] | -0,3 % | **kein Gewinn → zurückgenommen** |

`uptime` (Last 1, 5, 15 Minuten): YUV und Graustufen/Transponierung (Reihe 3, `series3.out`) von 21:04 bis 21:23: Beginn `2,11 2,74 3,17`, Ende `1,46 1,50 1,93` (ruhig, enge Spannweiten); MC-Reihe 20:38 bis 20:41 `1,85 1,92 3,20` bis `1,53 1,69 2,88`.
Frühere, stärker gestörte Reihen (Last 3 bis 12; `series1.out`, `series2.out`) streuen für YUV von +1,5 % bis -8,4 % (`hevc720.mp4`), -1,6 % bis -2,3 % (`bbb30.mp4`), -1,5 % bis -2,8 % (`tears60.mov`) und bestätigen nur, dass der Gewinn um die 3 % herum liegt. Die MC-Reihe unter Last 9 bis 12 gab +0,6 % / +5,1 % (verworfen, Last).
Der YUV-Kern ist damit knapp unter der Grenze (Mittel -2,8 % CPU-Zeit, -3,4 % Zyklen); er wurde nach der Vorgabe zurückgenommen. Der Quelltext ist nicht aufgehoben (nur Beschreibung oben: 16 Paare je Durchlauf, `vpmulld`, `vpackssdw`/`vpackuswb`, `vpshufb` je 128-Bit-Lane, `vpermq` für die Chroma-Bytes).

**Endstand-Messung des besten Kandidaten (PDQ-Graustufen allein gegen `a3fb55d`, `oxiframe --threads T --seconds-per-hash S hash CLIP`, Median aus 5 [Min..Max], `series4.out`):**

| Clip | Modus | Threads | Basis CPU (Wand) | AVX2-Graustufen CPU (Wand) | Änderung CPU |
|---|---|---|---|---|---|
| `tears60.mov` | jeder Frame | 1 | 22,71 [22,21..22,94] | 21,44 [21,18..22,08] | **-5,6 %** |
| `bbb30.mp4` | jeder Frame | 1 | 38,76 [35,22..40,69] (Last) | 37,76 [33,72..40,23] | -2,6 % (unsicher) |
| `hevc720.mp4` | jeder Frame | 1 | 7,81 [7,74..7,91] | 7,27 [7,23..7,37] | **-6,9 %** |
| `tears60.mov` | jeder Frame | Standard (6) | 28,88 (5,46) | 28,43 (5,39) | -1,6 % (Wand -1,3 %) |
| `bbb30.mp4` | jeder Frame | Standard (6) | 46,58 (10,14) | 46,39 (10,04) | -0,4 % (Wand -1,0 %) |
| `hevc720.mp4` | jeder Frame | Standard (6) | 13,62 (2,81) | 13,61 (2,77) | -0,1 % (Wand -1,4 %) |
| `tears60.mov` | 1 Hash/s | 1 | 14,65 (14,66) | 14,78 (14,79) | +0,9 % |
| `bbb30.mp4` | 1 Hash/s | 1 | 14,77 (14,78) | 14,69 (14,70) | -0,5 % |
| `hevc720.mp4` | 1 Hash/s | 1 | 2,82 (2,82) | 2,78 (2,79) | -1,4 % |
| `tears60.mov` | 1 Hash/s | Standard (6) | 8,17 (1,58) | 8,15 (1,55) | -0,2 % |
| `bbb30.mp4` | 1 Hash/s | Standard (6) | 10,98 (2,50) | 10,93 (2,48) | -0,5 % |
| `hevc720.mp4` | 1 Hash/s | Standard (6) | 3,71 (0,76) | 3,69 (0,77) | -0,5 % |

`uptime` zu Beginn 21:42 `2,02 2,17 2,17`, am Ende 22:06 `5,54 3,24 2,96` (die 6-Thread-Reihen belasten den Rechner selbst). Einkernig bei jedem Frame spart der Kern 3 bis 7 % (die `bbb30.mp4`-Reihe war durch Fremdlast gestört, Spannweite 35 bis 41 s), im Standardlauf mit 6 Threads nur 0 bis 1,6 % CPU
(1,0 bis 1,4 % Wand) und bei 1 Hash/s nichts (der Kern kommt dort mit 2 % im Profil kaum vor). Die Vermutung: bei 6 Threads begrenzen die strided Zugriffe der Transponierung Last/Cache/Speicher, nicht die Rechnung. **Das ist eine Vermutung, nicht gemessen.** Weil der Standardlauf und der 1-Hash/s-Lauf unter 3 % bleiben,
wurde der Kern zurückgenommen (der Patch bleibt unter `/work/perf-reste/stage5/avx2-pdq-gray.patch` für den Fall, dass die einkernige Dichtabtastung wichtig wird: `git apply`, Tests `pdq_fast::tests`, dazu `PDQ_AVX2_ITERS`).

### 17.5 Bitgleichheit [gemessen]

- PDQ-Graustufen: neuer Test `avx2_gray_matches_scalar_luma` (Bits gleich der skalaren Formel `luma`, Formen 8..47 x 1..40, `r4` größer als die Höhe, Rauschen/Randwerte/glatt, unfertige Zeilen unberührt): **200 000 Runden** (`PDQ_AVX2_ITERS`); die vorhandenen Tests gegen `pdqhash` (`all_patterns_all_small_sizes`, `random_images_5000_bit_equal`,
  `large_frames_bit_equal`, `base64_errors_match_decode_exact`) bestanden mit AVX2-Pfad und mit der Transponierung 8 x 8; die Base64-Wege prüfen daneben den SSE-Rückfall (B64Rows läuft nie über AVX2).
- YUV→RGB: neuer Test `avx2_matches_sse_kernel` (AVX2-Kern gegen den SSE-Kern direkt auf derselben Zeile; alle 5 Matrizen, beide Bereiche, Paarzahlen 0..100 um die Blockgrenzen 8 und 16, Zufall und Randwerte; der AVX2-Kern allein deckt genau die 16er-Blöcke und lässt den Rest unberührt): **2 Mio. Runden**; dazu `simd_matches_table_path` und `_exhaustive` bestanden.
- HEVC-MC: `mc_x86::selftest` (alle Breiten 1..=70, N = 8 und 4, echte und Zufallskoeffizienten, Zwischenwerte bis `i16::MIN/MAX`) mit AVX2-Pfaden: **2 Mio. Runden** bestanden.
- `hash` (Ausgabe plus Exit-Code, SHA-256) der Binärdatei mit AVX2-Graustufen gegen die Basis: **136 Vergleiche gleich, 0 Abweichungen** (34 Dateien: `tears60.mov`, `bbb30.mp4`, `hevc720.mp4`, `hevc1080.mp4`, `hevc1080one.mp4`, `hevc1080s.mp4` und alle 28 Clips von `tests/golden/clips`
  einschließlich der abgelehnten und defekten; je 1 und 6 Threads, `--seconds-per-hash` 0 und 1). Für die zurückgenommenen Kerne YUV/MC/Transponierung: `hash --seconds-per-hash 0` von `hevc720.mp4` im Probe-Build und in den Zwischenbinärdateien gleich (SHA-256 `2122ef78...fe564`).

### 17.6 Prüfungen am Endstand (Quelltext unverändert gegen `a3fb55d`)

`cargo fmt --check` sauber. `cargo clippy --release --workspace --all-targets`: keine Warnungen. `cargo clippy --release -p oxiframe-wasm -p oxiframe-video-wasm --target wasm32-unknown-unknown`: sauber. `cargo test --release --workspace --no-fail-fast`: 392 bestanden, 8 ignoriert, 1 Fehler (`query_sampling`,
`dense_query_against_sparse_index`, bekannt, nicht angefasst; gleiche Zahlen wie in 16.3). `scripts/compare-films.sh --threads 6 --ref-dir /work/perf-stage2/ref` auf `tears60.mov`, `bbb30.mp4`, `hevc720.mp4` (läuft zusätzlich einkernig): gleich 3, abgelehnt 0, Abweichungen 0. Die `Cargo.lock`-Dateien und `testdata` sind unverändert,
keine neuen Abhängigkeiten, keine Symlinks. WASM/NEON-Code wurde nicht berührt; die Kerne liegen (lagen) in `x86_64`-Dateien oder hinter `cfg(target_arch = "x86_64")`.

### 17.7 Nicht gemessen, nicht geprüft

- **AVX-512:** die CPU hat es nicht (`/proc/cpuinfo`); nicht gebaut, nicht gemessen. **Andere CPUs** (AMD Zen mit AVX2 ohne Frequenzabsenkung, neuere Intel-Kerne mit schnellerer 256-Bit-Division/Verschiebung): die Ergebnisse gelten für den i5-8500; auf anderen Kernen kann ein AVX2-Kern mehr bringen. Eine AVX2-Frequenzabsenkung wurde nicht eigens
  gemessen (Zyklen und Zeit weichen nur im Rahmen der Last-Streuung ab: z. B. `hevc720.mp4`, jeder Frame, Basis 21,7 G Zyklen in 7,75 s gegen AVX2-Graustufen 19,1 G in 7,08 s; Verhältnis Zyklen/Zeit 2,80 bzw. 2,70 GHz auf dem Stand mit YUV-Kern).
- **Rechner ohne AVX2:** der Rückfall (SSE-Kern) wurde nur über die Base64-Wege und die Reste jenseits der AVX2-Blöcke ausgeführt, nicht auf einer CPU ohne AVX2 und nicht durch Abschalten der Erkennung (kein Schalter dafür gebaut). Da nichts übernommen wurde, ist der Befund hier gegenstandslos.
- **PDQ-Filterdurchläufe mit 8 Lanes** und **H.264-Entblockung mit zwei Kanten je Aufruf**: nicht gebaut (Begründung in 17.3), nicht gemessen; die Schätzung für `divps` beruht auf Erinnerung an die Durchsatzwerte, nicht auf einer Messung hier.
- **Zusammenspiel mit Bild-Threads/Pipeline** (Stufe 3/4) nur über die Standard-Läufe mit 6 Threads in 17.4 erfasst; 2- und 4-Thread-Läufe nicht gemessen. 10-Bit-Pfade (`u16`) und ungerade Breiten laufen in YUV/PDQ-Graustufen weiter über die alten Pfade.
- **Messstreuung:** die Maschine war während der Reihen nie leer; die bbb30-Reihe bei jedem Frame (einkernig, Endstand) streut 35 bis 41 s und ist nur als Richtung zu lesen. Die Grenze von 3 % liegt für YUV (-2,8 %) und die Graustufen (Standardlauf -0,1 bis -1,6 %) nahe genug an der Streuung, dass ein Wiederholen auf leerer Maschine
  das Ergebnis für YUV kippen könnte (Zyklen: -3,4 % Mittel).
