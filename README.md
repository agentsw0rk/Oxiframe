# oxiframe (Arbeitstitel)

Inhaltsbasiertes Video-Fingerprinting in Rust. Konzept und Roadmap: [Work.md](Work.md).

## Voraussetzungen

- Rust (Edition 2024)
- `ffmpeg` und `ffprobe` im `PATH` (zur Laufzeit; zum Bauen und für die Unit-Tests nicht nötig)

## Benutzung

```sh
cargo run --release -- hash video.mp4 > video.json
cargo run --release -- compare clip.mp4 film.mp4
cargo run --release -- compare clip.mp4 film.mp4 --align   # dazu Abschnitte mit Zeitversatz
cargo test

# Binärindex über viele Videos bauen und ein Video dagegen suchen
cargo run --release -- index build db.idx videos/*.mp4
cargo run --release -- index query db.idx clip.mp4 --min-share 0.1 --align
cargo run --release -- index verify db.idx

# optional: Abgleich mit Metas Referenz-Hashes (Checkout von facebook/ThreatExchange mit vpdq und tmk)
THREATEXCHANGE_DIR=/pfad/zu/ThreatExchange cargo test --release --test reference -- --nocapture
```

Optionen:

- `--seconds-per-hash <s>`: Standard 1, 0 = jeder Frame
- `--downsample <N>`: auf N×N skalieren
- `--merge-distance <d>`: aufeinanderfolgende Frames mit höchstens `d` Bit Abstand zusammenfassen (Standard: aus)

### Embeddings (SigLIP)

Das Modell `google/siglip-base-patch16-224` (Apache-2.0) wird einmalig geladen (ca. 813 MB, liegt nicht im Git):

```sh
mkdir -p models/siglip && curl -L -o models/siglip/model.safetensors https://huggingface.co/google/siglip-base-patch16-224/resolve/main/model.safetensors

cargo run --release -- embed-compare <query> <target> --model models/siglip [--threshold 0.90] [--align]

# alternativ den Modellordner per Umgebungsvariable setzen
OXIFRAME_MODEL_DIR=models/siglip cargo run --release -- embed-compare <query> <target>

# Tests mit Modell
OXIFRAME_SIGLIP_DIR=models/siglip cargo test --release --test embed
```

## Tests ausführen

`scripts/run-tests.sh` führt die Prüfungen stufenweise aus, schreibt je Stufe ein Log nach `/tmp/oxiframe-tests`
(änderbar mit `OXIFRAME_TEST_LOG_DIR`) und zeigt am Ende eine Tabelle. Der Exit-Code ist ≠ 0, wenn eine Stufe fehlschlägt.

```sh
scripts/run-tests.sh                 # quick: fmt, clippy, cargo test --release
scripts/run-tests.sh video           # Smoke-Tests mit Videos (fehlende Testvideos in testdata/ werden per ffmpeg erzeugt)
OXIFRAME_SIGLIP_DIR=models/siglip scripts/run-tests.sh model        # SigLIP-Tests
THREATEXCHANGE_DIR=/pfad/zu/ThreatExchange scripts/run-tests.sh reference
scripts/run-tests.sh all --bench     # alles, dazu der Index-Benchmark
scripts/run-tests.sh long             # Langläufer und bekannte Lücken (ignorierte Tests, siehe unten)
scripts/run-tests.sh all --long      # alles inklusive long
scripts/run-tests.sh --help
```

`quick` führt auch die schnellen Tests für lange Videos aus (`tests/align_long.rs`: Schnittliste 2 h, 30-s-Clip in
3-h-Ziel, Standbild-Block; `tests/time_base.rs`: Zeitbasis mit `ffmpeg`, übersprungen ohne `ffmpeg`).
Die Stufe `long` führt die ignorierten Tests aus: Skalierung des Alignments (bis 5·10^7 Paare), Index mit 36 Mio.
Hashes (ca. 6,6 GB RAM, 4,4 GB Datei; `OXIFRAME_BENCH_FRAMES` ändert die Zahl) und die **bekannten Lücken**. Diese
prüfen die gewünschte Eigenschaft und schlagen heute absichtlich fehl; ihr `#[ignore = "..."]`-Text nennt die
gemessene Abweichung. `long` ist deshalb solange FEHLER, bis die Lücken geschlossen sind. Einzeln:
`cargo test --release --test align_long -- --ignored --nocapture --test-threads=1`.

## Aufbau

| Datei | Inhalt |
|---|---|
| `src/ingest.rs` | Frames über `ffmpeg`-Unterprozess |
| `src/hash.rs` | PDQ pro Frame (Crate `pdqhash`) |
| `src/matching.rs` | vPDQ-Matching in beide Richtungen, Zusammenfassen gleicher Frames |
| `src/align.rs` | Alignment: gemeinsame Abschnitte, Zeitversatz, Länge |
| `src/embed.rs` | SigLIP-Bild-Embeddings (candle, rein Rust), Vergleich per Kosinus-Ähnlichkeit |
| `src/index.rs` | Binärindex (Multi-Index-Hashing), Videosuche, Speichern/Laden |
| `src/main.rs` | CLI |
| `testdata/` | lokale Testvideos (nicht versioniert) |

## Stand

Grundgerüst (Phase 0) und großer Teil von Phase 1. Die Frame-Auswahl folgt Metas vPDQ
(jeder N-te native Frame, ein einziger `swscale`-Schritt nach RGB24).

**Bit-Kompatibilität mit Metas Referenz-Hashes** (alle Beispielvideos aus ThreatExchange, jeder Frame,
Originalgröße und 128×128, geprüft mit `tests/reference.rs`):

- Originalgröße: **bit-identisch** bei allen Videos außer `test-padded-dimensions` (höchstens 4 Bit Abweichung).
- 128×128: bit-identisch bis auf vereinzelte Frames mit 2 Bit Abweichung.
- Die PDQ-Berechnung selbst (`pdqhash`) liefert auf denselben RGB-Frames exakt dieselben Hashes wie Metas C++-Code.
  Abweichungen können also nur aus Dekodierung und Skalierung stammen.

Was dafür nötig war (alles in `src/ingest.rs`):

- `ffmpeg -cpuflags 0`: `swscale` im reinen C-Pfad. Die SIMD-Pfade runden anders (nur ca. 40 % der Frames identisch).
  Nebeneffekt: Hashes hängen nicht vom Prozessor ab, dafür dekodiert `ffmpeg` langsamer.
- `scale=…:flags=lanczos` statt `area`: Die 128×128-Referenzen wurden offenbar mit Lanczos erzeugt
  (`area` wich bis zu 28 Bit ab). Ohne Skalierung ist das Ergebnis dasselbe.
- Die Referenz von `test-padded-dimensions` stimmt dagegen nur mit den SIMD-Pfaden bit-genau überein, vermutlich
  wurde sie auf anderer Hardware oder mit anderer `ffmpeg`-Version erzeugt. Mit dem C-Pfad bleibt sie 4 Bit entfernt.
- Getestet mit `ffmpeg` 8.1.2 (`libswscale` 9.5). Andere Versionen können anders runden.

Zusammenfassen gleicher Frames (`matching::merge_similar`): aufeinanderfolgende Frames, die höchstens `d` Bit vom
**ersten** Frame der Gruppe abweichen, werden zu einem Frame mit Zähler `run`. Beim Vergleich zählt eine Gruppe einmal,
Standbilder und Folien dominieren das Ergebnis dann nicht mehr (Beispiel: Standbild-Clip in 35 s Video: „Target in Query“
45,7 % → 5,0 %). Standardmäßig aus, weil Metas vPDQ alle Frames zählt; der Wert `d` ist noch nicht an echten Daten kalibriert.

**Binärindex (Phase 2, `src/index.rs`):** Multi-Index-Hashing in reinem Rust. Der 256-Bit-Hash wird in 16 Blöcke zu
16 Bit geteilt, je Block eine Tabelle. Nach dem Schubfachprinzip liefert die Suche **alle** Treffer bis Radius 47
exakt (kein Recall-Verlust), darüber scannt sie linear. `Index::query_video` zählt Stimmen pro Video und liefert dieselben
Anteile wie `compare`.

- **Auf der Platte durchsuchbar:** Die Indexdatei (Format `OXIIDX02`, Aufbau im Kopf von `src/index.rs`) enthält Hashes,
  Metadaten und die Suchtabellen. `index query` blendet sie per `mmap` ein und liest nur, was die Suche braucht. Der Index
  muss nicht in den Arbeitsspeicher passen, und das Öffnen dauert Millisekunden. Beim Öffnen wird nur der Kopf geprüft
  (Größen, Offset-Tabellen, Videoliste), `index verify` prüft den gesamten Inhalt.
- **Dateigröße:** etwa 126 Byte je Frame (Hash 32, Metadaten 32, 16 Tabelleneinträge je 4 Byte) plus feste 4,2 MB
  (16 Tabellen mit je 65 537 Offsets). Für sehr kleine Bestände ist das unverhältnismäßig.
- **Messung mit 1 Mio. zufälligen Hashes** (`cargo test --release -- --ignored --nocapture bench`): Aufbau 0,41 s,
  Speichern 43 ms (126 MB), Laden 3,4 ms, Anfrage Radius 31 etwa 0,4 ms (linearer Scan: etwa 11 ms). Gemessen mit
  Datei im Seitencache des Betriebssystems; von kalter Platte dauern die ersten Anfragen länger. Zufallsdaten sind
  günstig, bei echten Daten mit vielen ähnlichen Frames gibt es mehr Kandidaten.
- **Aufbau braucht RAM:** `index build` baut den Index im Arbeitsspeicher und schreibt ihn danach. Das Bauen sehr großer
  Bestände (Milliarden Frames) geht so nicht; dafür wäre ein Aufbau in Teilen mit anschließendem Zusammenführen nötig.
- **Unveränderlich:** Neue Videos bedeuten Neuaufbau. `save` schreibt unter `<name>.tmp` und benennt um, damit ein
  laufender Prozess, der die alte Datei eingeblendet hat, nicht abstürzt. Die Datei darf nicht von außen gekürzt
  werden, solange sie eingeblendet ist (das ist bei jedem `mmap` so).
- Das Format wurde gegenüber der ersten Fassung (`OXIIDX01`) geändert, alte Dateien müssen neu gebaut werden.
- Frames mit Qualität unter `--min-quality` werden nicht indexiert. Wer beim Aufbau `--merge-distance` nutzt,
  sollte es auch bei der Suche setzen.
- Er liefert Kandidaten und Anteile; Zeitversatz und Trefferlänge liefert das Alignment (Phase 3, `--align`).

**Zeitbasis (PTS, `src/ingest.rs`):** `seconds` eines Hashes ist der Zeitstempel des Frames (Frame 0 = 0 s, wie bei
Meta), nicht mehr `Frame-Nummer / Bildrate`. `ffmpeg` liefert die Zeiten im selben Lauf (`-enc_time_base -1
-stats_enc_pre`, Datei erst nach dem Lauf gelesen); der Bildstrom und damit die Hashes sind unverändert (md5 des
PPM-Stroms identisch). Die Frame-Auswahl (jeder N-te Frame) bleibt wie bei Meta. Defekte Zeitstempel werden
repariert (Stillstand, Rücksprung oder Sprung > max(60 s, 20 Schritte) wird durch den Sollabstand ersetzt). Müssen
mehr als 10 % der Schritte repariert werden, fehlt die Zeitstempeldatei oder passt sie nicht, gilt
`Frame/Bildrate` mit einer Warnung auf stderr. Die Bildrate (und damit N) ist wie bei Meta `avg_frame_rate`,
ersatzweise `r_frame_rate` (bei `avg > 2·r`, z. B. AVI mit B-Frames, gilt `r`); bei VFR-Dateien ändert das N
gegenüber früher (`ffprobe` gibt immer erst `r_frame_rate`, dann `avg_frame_rate` aus, der alte Code las sie vertauscht).
Gemessen (1 Hash/s, Ziel dicht gehasht): 1 % gelöschte Frames 1 Segment, Versatz +0,0 (früher +1,0 s Drift nach
2 min); 25p+50p gemischt 1 Segment, Versatz 0,00, letzter Hash bei 119,5 s (früher 17 Segmente, 179 s); mpegts mit
33-Bit-Überlauf, Vor- und Rücksprung, mkv mit +3600-s-Sprung, rohes `.h264` und AVI mit B-Frames je 1 Segment.
Die Indexdatei trägt im Kopf (Byte 24, Bit 0) die Kennzeichnung „Zeit aus PTS“; ältere Indizes bleiben ladbar, `index
query` warnt dann, dass bei VFR-Material neu gebaut werden sollte. Der Rest-Zerfall bei dünner Abtastung (Abtastphase bis zu N/2 Frames, F5/F6 mit 1 Hash/s gegen 1 Hash/s)
ist kein Zeitbasisfehler; die Tests hashen das Ziel deshalb dicht (0,2 s).

**Alignment (Phase 3, `src/align.rs`):** Wo und mit welchem Zeitversatz hängen zwei Videos zusammen? Ein echter
gemeinsamer Abschnitt ist in der Ähnlichkeitsmatrix eine Diagonale mit Steigung 1. Statt die Matrix aufzubauen, werden
nur die Treffer-Paare `(Anfrage-Zeit, Ziel-Zeit)` betrachtet, und jedes stimmt für einen Zeitversatz. Das Fenster mit den
meisten Paaren ist eine Hypothese, deren Paare an Lücken getrennt werden. Ergebnis je Abschnitt: Anfrage- und Zielbereich,
Versatz, Zahl der Frames und Dichte (Anteil der Anfrage-Frames im Bereich mit Treffer). Eine Dichte unter 100 % zeigt
Stellen, die eingefügt, entfernt oder verändert wurden.

- Gerechnet wird in echten Sekunden, nicht in Frame-Indizes. Unterschiedliche Bildraten und Abtastphasen stören nicht
  (geprüft: 25 fps gegen 30 fps gibt Versatz 0).
- Parameter: `--offset-tolerance` (Standard 2 s, sollte mindestens der Abstand gehashter Frames sein), `--max-gap`
  (Standard 3 s) und `--min-matches` (Standard 3). Die Standardwerte sind für 1 Frame pro Sekunde gedacht und nicht
  an echten Daten kalibriert.
- Ein Anfrage-Frame gehört höchstens zu einem Abschnitt (der mit den meisten Treffern gewinnt). Mehrfach vorkommende
  Kopien derselben Stelle im Ziel werden deshalb nicht einzeln aufgeführt.
- Nicht erkannt werden Geschwindigkeitsänderungen (Steigung ungleich 1). Bei vielen gleichen Frames (Standbilder)
  entstehen quadratisch viele Paare. Über 50 Mio. Paare bricht das Alignment mit einem Hinweis auf `--merge-distance` ab.
- `compare --align` bildet alle Paare per Brute Force (O(n·m)). `index query --align` nutzt die Treffer der Indexsuche
  und braucht diese Matrix nicht.

**Embeddings (SigLIP, `src/embed.rs`):** Gemessen auf CPU, etwa 0,45 s pro Frame, mit synthetischen Testvideos.
Ähnlichkeit zum Original: Re-Encode 0,92–0,97, Crop 0,94–0,97, Spiegelung 0,98–0,99, fremdes Video 0,65–0,69.
Crop und Spiegelung werden damit gefunden, die PDQ erkennt sie nicht.

Noch offen:

- Bestätigte Lücken des Alignments (gemessen mit `tests/align_long.rs` und `tests/time_base.rs`):
  - **Steigung ungleich 1:** PAL-Speedup +4,27 % gibt 4 statt 1 Segment (Versatz 0, +1, +3, +5 s über 115 s);
    synthetisch (Gerade, 30 min) 39 statt 1 Segment.
  - **Höchstens 100 Hypothesen:** 150 Clips mit 150 Versätzen liefern 100 statt 150 Segmente.
  - **Ein Segment je Anfrage-Frame:** dieselbe Stelle 3x im Ziel gibt 1 statt 3 Segmente.
  - **Große Standbild-Blöcke verdrängen echte Segmente:** ein Block 1500×1500 (2,25 Mio. Paare) belegt alle
    100 Hypothesen, 0 von 100 echten Segmenten bleiben (nur der Block). Bei 600×600 bleibt alles erhalten.
- Skalierung (Release, 6 Kerne, Messung mit `long`): Alignment 10^6 Paare 0,6–1,2 s (64 MB), 10^7 10–12 s (0,5 GB),
  5·10^7 52–57 s (2,5 GB), etwa 1 µs je Paar. Index mit 36 Mio. Hashes: Aufbau 17 s (Spitze 6,6 GB RAM), Speichern 11–64 s (Platte),
  Datei 4,4 GB (128 Byte je Frame), Laden per mmap 19 ms, Anfrage Radius 31 im Mittel 14–41 ms (warm) bis 118–149 ms (kalt).
- Parallelisierung (Dekodieren im C-Pfad ist der Engpass)
- Die Schwelle 0,90 ist nicht kalibriert. Bei sehr selbstähnlichem Material (Zoom-Testvideo) entstehen bei niedriger
  Schwelle mehrdeutige Paare, und das Alignment liefert falsche Versätze (bei 0,97 stimmt es: Clip +5 s). Geplant: nur
  der beste Treffer je Anfrage-Frame.
- Noch kein Embedding-Index, nur Brute-Force-Vergleich zweier Videos. Nur CPU, Audio-Embeddings und Whisper fehlen noch.
