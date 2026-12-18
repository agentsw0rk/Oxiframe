# oxiframe: Technik und Messwerte

Bereich Technik, Karte: [docs/README.md](README.md). Anwenden: [anwenden.md](anwenden.md), Nutzen: [nutzen.md](nutzen.md), Offen: [offen.md](offen.md).

Alle Details zu Aufbau, Formaten, Messwerten und Grenzen. Den Überblick und die Installation gibt die [README](../README.md),
Konzept und Roadmap stehen in [Work.md](../Work.md).

## Inhalt

1. [Aufruf und Optionen](#1-aufruf-und-optionen)
2. [Bit-Kompatibilität mit Meta (vPDQ)](#2-bit-kompatibilität-mit-meta-vpdq)
3. [Frame-Auswahl und Zeitbasis (PTS)](#3-frame-auswahl-und-zeitbasis-pts)
4. [Zusammenfassen gleicher Frames](#4-zusammenfassen-gleicher-frames)
5. [Binärindex (Multi-Index-Hashing)](#5-binärindex-multi-index-hashing)
6. [Alignment](#6-alignment)
7. [Embeddings (SigLIP)](#7-embeddings-siglip)
8. [Embedding-Index](#8-embedding-index)
9. [Skalierung](#9-skalierung)
10. [Tests ausführen](#10-tests-ausführen)
11. [Korpus erzeugen](#11-korpus-erzeugen)
12. [Kalibrierung / eval](#12-kalibrierung--eval)
13. [Aufbau der Quelldateien](#13-aufbau-der-quelldateien)
14. [Stand und offene Punkte](#14-stand-und-offene-punkte)

## 1. Aufruf und Optionen

Voraussetzungen: Rust (Edition 2024). `ffmpeg` und `ffprobe` werden nicht gebraucht: `oxiframe` startet sie nie (kein Rückfall); Frames,
Zeiten und Bildrate kommen aus der Rust-Kette `crates/oxiframe-video` (Formate und Ablehnungsgründe: [wasm-video.md](wasm-video.md)).
ffmpeg ist nur Test- und Entwicklungswerkzeug (Clips erzeugen, Referenzvergleiche über `crates/oxiframe-ffmpeg-ref`, Abschnitt 10).

**Exit-Codes:** 0 Erfolg; 1 Fehler (auch Lesefehler und Decoderfehler `decode:`/`invalid:`); 2 Aufruffehler (clap, auch `--threads 0`);
3 die Datei lehnt die Kette ab (`unsupported:<grund>`, Meldung mit Grund und Datei). `index build` und `embed-index build`
überspringen abgelehnte Dateien, melden jede mit Grund und fassen am Ende je Grund zusammen; `eval` überspringt abgelehnte Clips
und nennt den Grund im Bericht.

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

Globale Optionen:

- `--seconds-per-hash <s>`: Standard 1, 0 = jeder Frame
- `--downsample <N>`: auf N×N skalieren (ffmpegs Lanczos-Skalierer bitgleich nachgebaut, `crates/oxiframe-video/src/scale.rs`; in wenigen Fällen `unsupported:scale_<grund>`, Abschnitt 2)
- `--threads <N>` (oder `OXIFRAME_THREADS=N`): Threads beim Dekodieren, Standard `min(Kerne, 8)`, bei Bildern über 1920×1080 höchstens 4; die Option hat Vorrang vor der Umgebungsvariable; das Ergebnis ist für jede Zahl dasselbe (siehe unten)
- `--merge-distance <d>`: aufeinanderfolgende Frames mit höchstens `d` Bit Abstand zusammenfassen (Standard: aus)

Das Modell für die Embeddings (`google/siglip-base-patch16-224`, Apache-2.0) wird einmalig geladen (ca. 813 MB, liegt nicht im Git):

```sh
mkdir -p models/siglip && curl -L -o models/siglip/model.safetensors https://huggingface.co/google/siglip-base-patch16-224/resolve/main/model.safetensors

cargo run --release -- embed-compare <query> <target> --model models/siglip [--threshold 0.90] [--align]

# alternativ den Modellordner per Umgebungsvariable setzen
OXIFRAME_MODEL_DIR=models/siglip cargo run --release -- embed-compare <query> <target>

# Tests mit Modell
OXIFRAME_SIGLIP_DIR=models/siglip cargo test --release --test embed
```

### Parallele Teile (`--threads`) und Messung

`hash`, `compare`, `index build`, `index query` und die Embedding-Befehle dekodieren einen Film in `4 × Threads` Teilen
(je Teil ab einem IDR) auf `Threads` Arbeitern und setzen sie nach Teilnummer zusammen. Das Ergebnis ist für jede Zahl
byte-gleich zum einkernigen Lauf (Golden-Dateien mit 1, 2, 4 und 8 Threads in `tests/cli_threads.rs`). Filme unter 600
Paketen laufen einkernig, ebenso ein Film mit nur einem IDR (nur ein nicht leerer Teil). Standard: `min(Kerne, 8)`,
bei Bildern über 1920×1080 höchstens 4 (laut Container-Bildgröße, bei unbekannter Größe nicht begrenzt); `--threads N`
oder `OXIFRAME_THREADS=N` setzen die Zahl ausdrücklich (die Option hat Vorrang, 0 oder Ungültiges ist ein Aufruffehler,
Exit-Code 2). `eval` rechnet je Clip einkernig und hasht die Clips selbst parallel (`-j`).
Scheitert ein Teil (Ablehnung wie `pts_poc_mismatch`, Fehler, Panik), werden alle Teile verworfen und ein einkerniger
Voll-Lauf entscheidet; Lesefehler (`io:`) werden nicht wiederholt. Mit `OXIFRAME_VERBOSE=1` meldet die CLI auf stderr
Threads und Teile bzw. den Rückfall. Bei Bildern für die Einbettung gibt der Hauptthread sie in Teil-Reihenfolge weiter;
nach einem Rückfall liefert der Voll-Lauf nur die noch nicht gelieferten Bilder und prüft die schon gelieferten gegen
Prüfsummen (Abweichung: `decode:parts_mismatch`).

Messung (`--seconds-per-hash 1 hash`, ein Lauf je Zeile, Rechner mit 6 Kernen, Release-Build, `/usr/bin/time`; Wanduhr in s,
CPU = user+sys in s, RSS in MiB). Alle Ausgaben sind per `cmp` gleich der von `oxiframe-ffmpeg-ref` (ffmpeg-CLI).

| Clip | Lauf | Wanduhr | CPU | RSS |
|---|---|---|---|---|
| `tears60.mov` | `--threads 1` | 17,7 | 17,7 | 39 |
| | `--threads 2` | 4,7 | 9,1 | 56 |
| | `--threads 4` | 2,5 | 9,4 | 91 |
| | `--threads 6` (Standard hier) | 1,9 | 9,9 | 126 |
| | ffmpeg-Referenz | 2,1 | 9,8 | 86 |
| `bbb30.mp4` | `--threads 1` | 18,0 | 17,9 | 112 |
| | `--threads 2` | 5,8 | 11,1 | 226 |
| | `--threads 4` | 4,2 | 11,7 | 405 |
| | `--threads 6` (Standard hier) | 3,5 | 12,6 | 606 |
| | ffmpeg-Referenz | 3,1 | 11,2 | 148 |
| `hevc720.mp4` (HEVC 720p, 20 s, GOP 48) | `--threads 1` | 3,2 | 3,1 | 33 |
| | `--threads 4` | 1,1 | 3,9 | 118 |
| | `--threads 6` | 1,1 | 5,1 | 158 |
| | ffmpeg-Referenz | 1,0 | 3,8 | |

Die CPU-Zeit sinkt gegenüber einkernig, weil die Teile im Modus `SkipNonRef` laufen (nicht gewählte Nicht-Referenzbilder
werden nicht dekodiert). Bei HEVC steigt die CPU-Zeit mit der Teilezahl (3,1 s bei einem Thread, 3,9 s bei 4, 5,1 s bei 6),
vermutlich weil jeder Teil den Strom mit `hevc::scan` neu liest (Ursache nicht einzeln gemessen); auf diesem kurzen Clip bleibt es unter dem Gewinn der Wanduhr,
bei langen 4K-HEVC-Filmen ist es nicht gemessen. Der Speicher wächst etwa mit der Threadzahl (bei `bbb30.mp4` rund
100 MiB je Thread). Gemessen wurde jeweils ein Lauf auf einem Rechner (Streuung nicht bestimmt); `hevc720.mp4` wurde mit
x265 aus `bbb30.mp4` erzeugt und liegt nicht im Repository; 4K-Filme, PS/TS-Dateien und lange Filme sind nicht gemessen.

## 2. Bit-Kompatibilität mit Meta (vPDQ)

Die Frame-Auswahl folgt Metas vPDQ (jeder N-te native Frame, ein einziger `swscale`-Schritt nach RGB24).

**Bit-Kompatibilität mit Metas Referenz-Hashes** (alle Beispielvideos aus ThreatExchange, jeder Frame,
Originalgröße und 128×128, geprüft mit `tests/reference.rs`):

- Originalgröße: **bit-identisch** bei allen Videos außer `test-padded-dimensions` (höchstens 4 Bit Abweichung).
- 128×128: bit-identisch bis auf vereinzelte Frames mit 2 Bit Abweichung.
- Die PDQ-Berechnung selbst (`pdqhash`, und der bitgleiche schnellere Port `oxiframe-core::pdq`, den die CLI seit der
  Umstellung benutzt, siehe unten) liefert auf denselben RGB-Frames exakt dieselben Hashes wie Metas C++-Code.
  Abweichungen können also nur aus Dekodierung und Skalierung stammen.

**Wie das heute erreicht wird:** Die CLI (`src/ingest.rs`) ruft kein ffmpeg mehr auf. Die Kette `crates/oxiframe-video` baut die
Semantik nach, die diese Hashes bestimmt: Frame-Auswahl, Zeiten, Bildrate, Beschnitt/Drehung, YUV→RGB-Wandlung und den Skalierer
bitgleich zu ffmpegs C-Pfad (`-cpuflags 0`). Belegt ist das gegen die Ausgaben der früheren CLI (`tests/golden/`, `tests/golden.rs`) und
gegen die Referenz `crates/oxiframe-ffmpeg-ref` (`tests/video_*.rs`, Abschnitt 10). Die Hashes hängen nicht vom Prozessor ab (die
Kette nutzt keine SIMD-Pfade, die anders rundeten). Die folgenden Punkte beschreiben, was dafür **bei ffmpeg** nötig war und was die
Kette nachbildet (Historie der früheren ffmpeg-Aufrufe; die Messungen unten stammen teils noch aus dieser Zeit):

- `ffmpeg -cpuflags 0`: `swscale` im reinen C-Pfad. Die SIMD-Pfade runden anders (nur ca. 40 % der Frames identisch).
  Nebeneffekt: Hashes hängen nicht vom Prozessor ab, dafür dekodierte `ffmpeg` langsamer.
- `scale=…:flags=lanczos` statt `area`: Die 128×128-Referenzen wurden offenbar mit Lanczos erzeugt
  (`area` wich bis zu 28 Bit ab). Ohne Skalierung ist das Ergebnis dasselbe.
- Die Referenz von `test-padded-dimensions` stimmt dagegen nur mit den SIMD-Pfaden bit-genau überein, vermutlich
  wurde sie auf anderer Hardware oder mit anderer `ffmpeg`-Version erzeugt. Mit dem C-Pfad bleibt sie 4 Bit entfernt.
- Getestet mit `ffmpeg` 8.1.2 (`libswscale` 9.5) als Referenz. Andere ffmpeg-Versionen können anders runden; die Kette ist nur gegen 8.1.2 belegt.
- Die reine Rust-Kette (`crates/oxiframe-video`) baut den Skalierer bitgleich nach (`scale.rs`, `docs/wasm-video.md` 3d), und die CLI nutzt ihn: `oxiframe
  --downsample N hash` liefert dieselben Bilder und Hashes wie die frühere ffmpeg-CLI, auch bei Beschnitt und Drehung (die ffmpeg vor der
  Skalierung auf den YUV-Ebenen anwendet), 4:2:2 und 10 Bit. Abgelehnt wird benannt (`unsupported:scale_*`) bei Zweischritt-Skalierung
  (Faktor ab etwa 42) mit anderer Farbe als BT.601 begrenzt, bei Zielgrößen außerhalb 5 bis 16384 und in wenigen Kleinstfällen. Die
  128×128-Referenzprüfung (`tests/reference.rs`) gilt damit auch für die Kette, soweit die CLI sie besteht; `THREATEXCHANGE_DIR` war bei der
  Umsetzung nicht gesetzt.

**PDQ-Port in der CLI.** `oxiframe hash` (und alle Befehle, die Frames hashen) rechnet seit der Umstellung mit dem
schnelleren, bitgleichen Port aus `crates/oxiframe-core` (`pdq_fast.rs`, `pdq_dct.rs`, `strip.rs`; `hash_image` in
`src/hash.rs` ruft `oxiframe_core::pdq::hash_rgb24`). Das Crate `pdqhash` ist nur noch Dev-Abhängigkeit (Referenz in den
Tests); für `RgbImage` hängt die CLI direkt vom Crate `image` 0.23 ab (dieselbe Version wie vorher über `pdqhash`).
Frames mit einer Kante unter 5 Pixeln lehnt `hash_image` jetzt mit einem Fehler ab (vorher lag das Verhalten bei `pdqhash`;
ffmpeg liefert solche Frames nicht). Belege, dass die CLI-Hashes unverändert sind:

- `tests/hash_frames.rs`: 300 Zufallsbilder (Größen ab 5×5, drei Bildarten) und alle 10. Frames von `testdata/orig.mp4`,
  `crop.mp4`, `clip.mp4` (120 Frames): `hash_image` gleich `pdqhash::generate_pdq_full_size`, Hash und
  Qualität (`(q·100) as u8`); dazu CLI-gegen-Modul als JSON-Text. Manuell: `HASH_FRAMES_RANDOM=2000` (0 Abweichungen).
- Ausgabe von `oxiframe hash --seconds-per-hash 0` vor (Binary mit `pdqhash`) und nach der Umstellung Byte für Byte
  gleich (`cmp`): orig.mp4 (500 Frames), crop.mp4 (500), tears60.mov (1441), bbb30.mp4 (902), und mit Standardrate
  big_buck_bunny.mp4 (635). Das schließt Qualität und Zeiten ein.
- `tests/reference.rs` (Metas vPDQ-Referenz, `THREATEXCHANGE_DIR=… cargo test --release --test reference`) ist grün
  (66 s).

Zeit (mit der früheren ffmpeg-Kette, `oxiframe hash --seconds-per-hash 0`, je Frame hashen; Wand / CPU inkl. ffmpeg, Median von 3 Läufen, die
Maschine hatte Fremdlast, also etwa ±10 %):

| Clip | vorher (`pdqhash`) | nachher (Port) |
|---|---|---|
| orig.mp4 640×360, 500 Frames | 2,46 s / 3,35 s | 1,45 s / 2,39 s |
| crop.mp4 384×216, 500 Frames | 1,00 s / 1,33 s | 0,57 s / 1,02 s |
| tears60.mov 1280×534, 1441 Frames | 21,3 s / 27,9 s | 11,6 s / 19,1 s |
| bbb30.mp4 1920×1080, 902 Frames | 60,0 s / 63,4 s | 31,6 s / 34,7 s |

Bei der Standardrate (1 Hash je Sekunde) dominierte das Dekodieren in ffmpeg: big_buck_bunny.mp4 (635 Hashes) brauchte
CPU 255 s vorher und 225 s nachher; die Wanduhr dieses Vergleichs ist wegen gleichzeitig laufender Messungen nicht
verwertbar.

## 3. Frame-Auswahl und Zeitbasis (PTS)

Die Frame-Auswahl (jeder N-te Frame) folgt wie bei Meta dem nativen Bildstrom (siehe Abschnitt 2).

**Zeitbasis (PTS, `src/ingest.rs`):** `seconds` eines Hashes ist der Zeitstempel des Frames (Frame 0 = 0 s, wie bei
Meta), nicht mehr `Frame-Nummer / Bildrate`. Die Zeiten kommen aus dem Demuxer der Kette: PTS des Containers mal Zeitbasis
(`pts · time_base`, mit ffmpegs Startzeit-Abzug, Edit-Listen und PES-Zeiten nachgebaut, Einzelheiten in `docs/wasm-video.md`), dann
`normalize_times` (`crates/oxiframe-video/src/pipeline.rs`). Früher lieferte ffmpeg sie im selben Lauf (`-enc_time_base -1
-stats_enc_pre`); beides ergibt dieselben Zeiten (Golden-Tests und `tests/video_*.rs`, f64 bitgleich). Die Frame-Auswahl
(jeder N-te Frame) bleibt wie bei Meta. Defekte Zeitstempel werden
repariert (Stillstand, Rücksprung oder Sprung > max(60 s, 20 Schritte) wird durch den Sollabstand ersetzt). Müssen
mehr als 10 % der Schritte repariert werden, gilt `Frame/Bildrate` mit einer Warnung auf stderr. Entfallen sind die
früheren Rückfälle auf eine fehlende oder unpassende Zeitstempeldatei von ffmpeg; wo die Kette die Zeiten nicht sicher
bestimmen kann, lehnt sie ab (z. B. `irregular_timestamps`, `pts_not_monotonic`, `frame_rate_unreliable`) statt zu raten.
Die Bildrate (und damit N) ist wie bei Meta `avg_frame_rate`, ersatzweise `r_frame_rate` (bei `avg > 2·r`, z. B. AVI mit
B-Frames, gilt `r`); die Kette bildet diese Wahl von ffprobe nach. Bei VFR-Dateien ändert das N gegenüber der Zeit vor der
PTS-Umstellung (`ffprobe` gibt immer erst `r_frame_rate`, dann `avg_frame_rate` aus, der alte Code las sie vertauscht).

Gemessen (1 Hash/s, Ziel dicht gehasht): 1 % gelöschte Frames 1 Segment, Versatz +0,0 (früher +1,0 s Drift nach
2 min); 25p+50p gemischt 1 Segment, Versatz 0,00, letzter Hash bei 119,5 s (früher 17 Segmente, 179 s); mpegts mit
33-Bit-Überlauf, Vor- und Rücksprung, mkv mit +3600-s-Sprung, rohes `.h264` und AVI mit B-Frames je 1 Segment.

Die Indexdatei trägt im Kopf (Byte 24, Bit 0) die Kennzeichnung „Zeit aus PTS“; ältere Indizes bleiben ladbar, `index
query` warnt dann, dass bei VFR-Material neu gebaut werden sollte. Der Rest-Zerfall bei dünner Abtastung (Abtastphase bis zu N/2 Frames, F5/F6 mit 1 Hash/s gegen 1 Hash/s)
ist kein Zeitbasisfehler; die Tests hashen das Ziel deshalb dicht (0,2 s).

## 4. Zusammenfassen gleicher Frames

`matching::merge_similar`: aufeinanderfolgende Frames, die höchstens `d` Bit vom
**ersten** Frame der Gruppe abweichen, werden zu einem Frame mit Zähler `run`. Beim Vergleich zählt eine Gruppe einmal,
Standbilder und Folien dominieren das Ergebnis dann nicht mehr (Beispiel: Standbild-Clip in 35 s Video: „Target in Query“
45,7 % → 5,0 %). Standardmäßig aus, weil Metas vPDQ alle Frames zählt; der Wert `d` ist noch nicht an echten Daten kalibriert.

## 5. Binärindex (Multi-Index-Hashing)

**Binärindex (Phase 2, `crates/oxiframe-core/src/index.rs`):** Multi-Index-Hashing in reinem Rust. Der 256-Bit-Hash wird in 16 Blöcke zu
16 Bit geteilt, je Block eine Tabelle. Nach dem Schubfachprinzip liefert die Suche **alle** Treffer bis Radius 47
exakt (kein Recall-Verlust), darüber scannt sie linear. `Index::query_video` zählt Stimmen pro Video und liefert dieselben
Anteile wie `compare`.

- **Auf der Platte durchsuchbar:** Die Indexdatei (Format `OXIIDX02`, Aufbau im Kopf von `crates/oxiframe-core/src/index.rs`) enthält Hashes,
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

## 6. Alignment

**Alignment (Phase 3, `crates/oxiframe-core/src/align.rs`):** Wo und mit welchem Zeitversatz hängen zwei Videos zusammen? Ein echter
gemeinsamer Abschnitt ist in der Ähnlichkeitsmatrix eine Diagonale (Steigung 1, bei geänderter Geschwindigkeit eine
andere Steigung). Statt die Matrix aufzubauen, werden nur die Treffer-Paare `(Anfrage-Zeit, Ziel-Zeit)` betrachtet, und
jedes stimmt für einen Zeitversatz. Das Versatzfenster mit der größten Gewichtssumme ist eine Hypothese, deren Paare an
Lücken getrennt werden. Ergebnis je Abschnitt: Anfrage- und Zielbereich, Versatz, Tempo, Zahl der Frames und Dichte
(Anteil der Anfrage-Frames im Bereich mit Treffer). Eine Dichte unter 100 % zeigt Stellen, die eingefügt, entfernt oder
verändert wurden.

- Gerechnet wird in echten Sekunden, nicht in Frame-Indizes. Unterschiedliche Bildraten und Abtastphasen stören nicht
  (geprüft: 25 fps gegen 30 fps gibt Versatz 0).
- Parameter: `--offset-tolerance` (Standard 2 s, sollte mindestens der Abstand gehashter Frames sein), `--max-gap`
  (Standard 5 s) und `--min-matches` (Standard 3). Die Standardwerte sind für 1 Frame pro Sekunde gedacht und nicht
  an echten Daten kalibriert. Es gibt keine Option für das Tempo; erkannt wird 0,8 bis 1,25.
- **Gewichtete Stimmen:** Jedes Paar zählt `1/sqrt(deg_q·deg_t)` (`deg` = Zahl der Paare des Anfrage- bzw. Ziel-Frames).
  Eine Diagonale aus eindeutigen Frames bringt etwa 1 je Frame, ein Standbild-Block (k×k gleiche Frames, k² Paare)
  nur etwa 2 bis 3 je Fenster, egal wie groß er ist. Große Standbild-Blöcke verdrängen so echte Abschnitte nicht mehr.
  Die Hypothesensuche läuft ab Gewichtssumme `0,5·min_matches`; ein Segment braucht weiterhin `min_matches`
  verschiedene Anfrage-Frames. Ein reines Standbild-Video liefert wie bisher genau ein Segment (Zielbereich nicht
  gedehnt); gibt die gewichtete Suche gar nichts her, wird aus den ungewichteten Paaren höchstens ein Segment gebildet.
- **Keine Obergrenze für Hypothesen** (früher 100): Die Versätze werden einmal sortiert, in Klassen der Breite
  `offset_tolerance/4` mit Gewichtssummen zusammengefasst, und ein Max-Heap mit verzögerten Aktualisierungen liefert
  die Fenster (vier Klassen, Breite höchstens `offset_tolerance`) nach Gewicht, Aufwand etwa O(P log P). Erst ab
  10 000 Segmenten bricht das Alignment mit einem Fehler ab (nie stilles Kürzen).
- **Tempo (Steigung ≠ 1), Phase 2 des Alignments:** `Segment::speed` (Zielsekunden je Anfragesekunde, genau 1,0 bei gewöhnlichen Segmenten).
  `offset` ist der Versatz `Ziel − Anfrage` bei `query_start`; die Zuordnung ist
  `Ziel(q) = query_start + offset + speed·(q − query_start)`. Zwei Wege: (1) Abstimmung in gescherten Koordinaten
  `Ziel − s·Anfrage` für die Standardsteigungen 25/23,976 (PAL-Speedup), 25/24, 30/25, 1001/1000 und deren Kehrwerte;
  dort gilt eine feste Lückentoleranz von 6 s (`SLOPE_GAP`, unabhängig von `max_gap`; bei echtem Material fehlen an Szenenwechseln 4–5 s Treffer),
  und ein Segment mit Tempo ≠ 1 wird nur angenommen, wenn es mindestens 6 Frames hat und die Gerade mindestens
  1,5-mal so viele Paare erklärt wie das beste Fenster mit Steigung 1. (2) Verkettung aufeinanderfolgender Segmente
  (Lücke höchstens `SLOPE_GAP` = 6 s), wenn eine Ausgleichsgerade (Steigung 0,8 bis 1,25, 95 % der Paare innerhalb
  `offset_tolerance/2`) die Streuung auf höchstens das 0,6-Fache der Stücke mit Steigung 1 senkt; ein Schnitt (Stufe im
  Versatz) bleibt so getrennt. Steigungen 0,5 oder 2 werden nicht erzwungen. Das Tempo ist die Ausgleichsgerade
  (z. B. 1,0432 statt 1,0427 bei 1 Hash/s); `index query --align` und `compare --align` zeigen es als „Tempo ×1,043“.
- Ein Anfrage-Frame gehört normalerweise höchstens zu einem Abschnitt (der mit dem höheren Gewicht gewinnt; Teile, die
  nur im Fenster eines viel gewichtigeren Abschnitts mitgekommen sind, kommen erst zuletzt dran).
- **Mehrere Kopien (F1):** Kommt dieselbe Anfrage-Stelle mehrfach im Ziel vor, erhält jede Kopie ein eigenes Segment
  (gleiche Anfragezeiten, verschiedene Versätze). Ein weiteres Segment darf vergebene Anfrage-Frames nur mitbenutzen,
  wenn (a) sein Zielbereich von dem jedes Segments, dessen Frames es mitbenutzt, um mehr als `offset_tolerance`
  getrennt ist (andere Stelle im Ziel, kein Rand oder Schatten desselben Abschnitts) und (b) es eigenständige Belege hat:
  eigene Gewichtssumme ≥ `min_matches` (doppelte Suchschwelle) und ≥ `2·min_matches` Frames, die frei oder nur von
  anderen Kopien belegt sind. Standbild-Blöcke liefern so keine Kopien (k×k: Zielbereiche überlappen; k×K mit k < K:
  Gewicht je Fenster höchstens etwa `2·sqrt(k/K)`), Rauschen auf den Frames einer Kopie ebenfalls nicht. Ohne
  mitbenutzte Frames gilt die alte Regel unverändert; die Verkettung (Tempo) überspringt Stücke einer anderen Kopie,
  statt die Kette abzubrechen. Kürzere Wiederholungen (3 bis 5 Frames bei `min_matches` 3) bleiben unberücksichtigt
  (Beispiel im Korpus: vermutlich eine wiederholte 3-s-Einstellung in Sintel bei 40 s und 432 s, nicht visuell
  geprüft; mit nur `min_matches` Frames als Grenze kamen solche Segmente auch auf `samefilm`-Negativen bei d ≤ 80
  hinzu). Keine neuen Parameter, API und CLI unverändert.
- Bei vielen gleichen Frames (Standbilder) entstehen quadratisch viele Paare. Über 50 Mio. Paare bricht das Alignment
  mit einem Hinweis auf `--merge-distance` ab.
- `compare --align` bildet alle Paare per Brute Force (O(n·m)). `index query --align` nutzt die Treffer der Indexsuche
  und braucht diese Matrix nicht. Eine Begrenzung auf die 64 nächsten Partner je Anfrage-Frame wurde geprüft und
  verworfen (Überlegung, nicht gemessen): Die 50-Mio.-Grenze bremst den Speicher schon, und die Begrenzung würde bei
  Standbildern den Zielbereich auf die ersten Partner beschränken.

## 7. Embeddings (SigLIP)

**Embeddings (SigLIP, `src/embed.rs`):** Gemessen auf CPU, etwa 0,45 s pro Frame, mit synthetischen Testvideos.
Ähnlichkeit zum Original: Re-Encode 0,92–0,97, Crop 0,94–0,97, Spiegelung 0,98–0,99, fremdes Video 0,65–0,69.
Crop und Spiegelung werden damit gefunden, die PDQ erkennt sie nicht.
Je Anfrage-Frame zählt nur der beste Zielframe (höchstens ein Paar je Frame); `target_in_query` gilt analog je Zielframe.

Modell laden und `embed-compare` aufrufen: siehe Abschnitt 1.

**Skalierer und Versionierung:** Die 224×224-Eingabebilder kommen aus der Rust-Kette mit dem nachgebauten ffmpeg-Skalierer
(Abschnitt 2). Gemessen (`tests/embed_input_equal.rs`): Für 28 Clips (1835 Frames, davon 25 Golden-Clips mit jedem Frame) sind
Bilder, Frame-Nummern und Zeiten Byte für Byte gleich der ffmpeg-Referenz; drei Clips lehnt die Kette ab (`unsupported:pix_fmt`,
`codec`, `container`). Mit dem Modell sind die Vektoren alt gegen neu bitgleich (`testdata/orig.mp4`, 4 Frames). Deshalb bleiben
bestehende Embedding-Indizes (`OXIEMB01`) und `.emb`-Caches gültig; es gibt kein Versionsflag. Nur der `eval`-Hash-Cache
(`<corpus>/pdq/<clip>.json`) trägt das Feld `frontend`; Einträge ohne dieses Feld oder mit anderem Wert werden neu berechnet.

## 8. Embedding-Index

Datei `src/embindex.rs`. Exakter Index über SigLIP-Embeddings vieler Videos (Format `OXIEMB01`, little-endian, per mmap durchsuchbar):
Kopf 64 Byte (Kennung, Frames, Videos, Flags, `dim`, `dtype` 0 = f32 / 1 = int8, `model_id`), danach die Vektormatrix
(Frames je Video zusammenhängend, ab Offset 64), Metadaten 16 Byte je Frame (Sekunden f64, Video u32, Skala f32),
Videoliste (Name, Frames, Abtastabstand). int8: Skala je Vektor `max|x|/127`; je Frame 784 Byte statt 3088 (f32).
Die `model_id` (FNV-1a-128 über `model.safetensors`) verhindert Anfragen mit einem anderen Modell.

```sh
M=models/siglip   # oder OXIFRAME_MODEL_DIR
cargo run --release -- embed-index build -o x.emb --model $M [--dtype i8|f32] [--cache-dir D] [--no-cache] <videos...>
cargo run --release -- embed-index merge -o alle.emb a.emb b.emb       # byte-identisch zum Aufbau aus der Vereinigung
cargo run --release -- embed-index query x.emb <video> --model $M [--threshold 0.90] [--min-share 0.1] [--align]
cargo run --release -- embed-index verify x.emb
```

**Abtastabstand und Cache:** Der Abtastabstand ist das globale `--seconds-per-hash` (Standard 1 s, im Index je Video gespeichert); bei `--align`
warnt die CLI, wenn `--offset-tolerance` kleiner als der Abtastabstand ist. Embeddings werden je Video zwischengespeichert
(`$XDG_CACHE_HOME/oxiframe/emb` bzw. `$HOME/.cache/oxiframe/emb`, Schlüssel: Pfad, Größe, Änderungszeit, Modell, Abstand;
`--no-cache` schaltet ab). Semantik der Suche wie `embed-compare`, aber je Video: je Anfrage-Frame zählt der beste
Frame des Videos ab der Schwelle.

**Messwerte:** Gemessen (Release, 6 Kerne, 1 Mio. synthetische Frames int8, 1000 Videos zu 1000
Frames, `cargo test --release --lib -- --ignored --nocapture --test-threads=1 bench_embindex`): Datei 747 MB (784 Byte je Frame),
Schreiben im Streaming (Vektoren direkt in `.tmp`, Spitze 24 MB RAM) 9,1 s inklusive Erzeugen der Daten, Laden 0,14 ms, Anfrage
mit 100 Frames 1,8 s (kalt) und 1,3 s (warm), `verify` 1,0 s. Der Quantisierungsfehler der Ähnlichkeit liegt bei höchstens 0,0016
(über 10^5 Paare).

**Grenzen:** Der Aufbau wird vom Embedden dominiert (etwa 0,45 s je Frame auf CPU, der Index selbst ist dagegen vernachlässigbar).
Die Schwelle 0,90 ist unkalibriert. Die Suche ist ein exakter Scan (Aufwand linear in Frames mal Anfrage-Frames; ein einzelnes
sehr langes Video läuft in einem Thread). Falls der Scan bei sehr großen Beständen zu langsam wird, wäre Phase 2 ein
Binär-Vorfilter (Vorzeichenbits, Hamming-Distanz) vor dem exakten Nachrechnen; das ist noch nicht gebaut und nur bei
Bedarf vorgesehen.

## 9. Skalierung

Release, 6 Kerne, Messung mit `long`; 300 Versätze + Rauschen/Standbild-Block, alle 300 Segmente gefunden:
Alignment 10^6 Paare 0,7 s (65 MB), 10^7 4,3 s (0,45 GB), 5·10^7 18,8 s (2,0 GB); vor der Phase 2 (100 Segmente
Obergrenze, nur 100 von 300 gefunden) 1,2 s, 10,9 s und 47 s (2,5 GB). Index mit 36 Mio. Hashes: Aufbau 17 s (Spitze 6,6 GB RAM), Speichern 11–64 s (Platte),
Datei 4,4 GB (128 Byte je Frame), Laden per mmap 19 ms, Anfrage Radius 31 im Mittel 14–41 ms (warm) bis 118–149 ms (kalt).

Weitere Messungen: Binärindex mit 1 Mio. Hashes (Abschnitt 5), Embedding-Index mit 1 Mio. Frames (Abschnitt 8).

## 10. Tests ausführen

`scripts/run-tests.sh` führt die Prüfungen stufenweise aus, schreibt je Stufe ein Log nach `/tmp/oxiframe-tests`
(änderbar mit `OXIFRAME_TEST_LOG_DIR`) und zeigt am Ende eine Tabelle. Der Exit-Code ist ≠ 0, wenn eine Stufe fehlschlägt.

```sh
scripts/run-tests.sh                 # quick: fmt, clippy, cargo test --release, golden
scripts/run-tests.sh golden          # nur der Golden-Test (ohne ffmpeg, siehe unten)
scripts/run-tests.sh video           # Smoke-Tests mit Videos (fehlende Testvideos in testdata/ werden per ffmpeg erzeugt)
OXIFRAME_SIGLIP_DIR=models/siglip scripts/run-tests.sh model        # SigLIP-Tests
THREATEXCHANGE_DIR=/pfad/zu/ThreatExchange scripts/run-tests.sh reference
scripts/run-tests.sh all --bench     # alles, dazu der Index-Benchmark
scripts/run-tests.sh long             # Langläufer und bekannte Lücken (ignorierte Tests, siehe unten)
scripts/run-tests.sh all --long      # alles inklusive long
scripts/run-tests.sh --help
```

`quick` führt auch die schnellen Tests für lange Videos aus (`tests/align_long.rs`: Schnittliste 2 h, 30-s-Clip in
3-h-Ziel, Standbild-Block; `tests/time_base.rs`: Zeitbasis; die Clips erzeugt `ffmpeg`, die Tests überspringen sich ohne `ffmpeg`).
Die Stufe `golden` (auch in `quick`) braucht kein ffmpeg: `tests/golden.rs` hasht die 28 Clips unter `tests/golden/clips` mit der
reinen Rust-Kette (`oxiframe-video`, voll und `--skip`) und vergleicht Byte für Byte mit `tests/golden/expected/`, den
festgehaltenen Ausgaben der alten ffmpeg-CLI (66 bitgleich, 3 erwartete Ablehnungen; `--downsample 64` und `224` sind
hartes Golden). `tests/ffmpeg_ref_golden.rs` belegt (mit ffmpeg), dass das Dev-Crate `oxiframe-ffmpeg-ref` dieselben Bytes
wie die alte CLI liefert. Die Tests `tests/video_*.rs` messen die Kette gegen `oxiframe_ffmpeg_ref::hash_video` statt gegen
`oxiframe::hash::hash_video`. Herkunft der Clips: `tests/golden/README.md`, `scripts/make-golden.sh`.

Ohne ffmpeg im `PATH` laufen `quick`, `golden` und `video` grün (`video` braucht gefüllte `testdata/`). ffmpeg ist nur nötig für fehlende Testvideos, die Stufe `calib`, die Referenztests (`ffmpeg_ref_golden`, `video_*`, `embed_input_equal`, Clip-Erzeugung in `time_base`) und `scripts/make-*.sh`; ohne ffmpeg überspringen sich diese Tests im Rumpf. `scripts/compare-films.sh <ordner|datei>` vergleicht `oxiframe hash` (einkernig und parallel) Byte für Byte mit `oxiframe-ffmpeg-ref hash` (nur für die Referenz braucht es ffmpeg).

Die Stufe `long` führt die ignorierten Tests aus: Skalierung des Alignments (bis 5·10^7 Paare) und Index mit 36 Mio.
Hashes (ca. 6,6 GB RAM, 4,4 GB Datei; `OXIFRAME_BENCH_FRAMES` ändert die Zahl). Bekannte Lücken (Tests, die die
gewünschte Eigenschaft prüfen und mit `#[ignore = "bekannte Lücke: ..."]` markiert sind) gibt es derzeit keine; die
letzte, F1 (dieselbe Stelle mehrfach im Ziel), ist geschlossen und läuft mit `quick` (Tests `f1_*`). Einzeln:
`cargo test --release --test align_long -- --ignored --nocapture --test-threads=1`.

## 11. Korpus erzeugen

`scripts/make-corpus.sh` baut aus lokalen Filmen (Standard: `testdata/blender/`, Film-ID = Dateistamm) einen Korpus für die
Schwellen-Kalibrierung: je Film 16 Basis-Clips (Positive) in 18 Veränderungen (Rekodierung, Skalierung, Zuschnitt,
Letterbox, Spiegelung, Farbe, Logo, Rauschen, PAL-Tempo 1,04271, 15 fps, Kombinationen), je 4 Hold-out-Fenster à 20 s
(Gleichfilm-Negative; kein Positiv liegt näher als 15 s daran, das Skript prüft das und bricht sonst ab) und synthetische
Negative. Nur Bash, `ffmpeg`/`ffprobe` und Coreutils/awk.

```sh
scripts/make-corpus.sh --size smoke            # 1 Film, 2 Basis-Clips, 3 Varianten (ca. 1 Minute)
scripts/make-corpus.sh --size full -j 3        # voller Korpus (Standard)
scripts/make-corpus.sh --seed 2 --out testdata/corpus2 --films /pfad/zu/filmen
```

Ausgaben unter `testdata/corpus/` (gitignored): `clips/*.mp4`, `manifest.tsv` (`clip kind film start len tempo transform
group emb`, Tab-getrennt, Zeiten in Sekunden mit Punkt), `films.tsv` (`film pfad dauer fps`), `holdouts.tsv`
(`film start ende`). Die Zufallsauswahl hängt nur von `--seed` ab (gleicher Seed = identische TSV-Dateien); vorhandene
Clips werden nicht neu kodiert, defekte Filme übersprungen. `full` erzeugt rund 1200 Clips (ca. 20 000 s Video, rund 11
GB) und braucht mit `-j 3` knapp eine Stunde, `smoke` etwa eine Minute.

## 12. Kalibrierung / eval

`oxiframe eval` misst, wie gut Schwellenwerte (PDQ-Distanz, später Embedding-Kosinus) Positive von Negativen trennen,
auf einem Korpus aus Clips mit bekannter Wahrheit (`scripts/make-corpus.sh`, Manifest-Format siehe Abschnitt 11:
`clip kind film start len tempo transform group emb`) gegen einen **dichten Filmindex** (0,2 s, `--min-quality 0`).
Je Anfrage-Frame wird einmal mit Radius 47 gesucht; alle Schwellen d = 0..47 und die Qualitätsstufen 0, 10, ..., 80
(gilt für Anfrage- und Ziel-Frame) werden daraus nachträglich gerechnet. Score = 256 - d, Treffer = Score >= Schwelle.
Treffer in den Hold-out-Fenstern (+-10 s) des eigenen Films werden ausgeblendet.

```sh
scripts/run-eval.sh --corpus testdata/corpus --merge "aus 4 8 16" --align-grid   # Index bauen und Eval je Merge-Distanz
oxiframe --seconds-per-hash 1.0 eval --corpus testdata/corpus --pdq-index films.idx --out out [--max-fpr 1e-3] \
    [--min-quality 50] [--align-grid] [-j 6]
```

Ausgabe in `--out`: `frames_pdq.csv` (je Frame und Stufe), `roc_pdq.csv` (TPR, FPR gegen fremde Filme / eigenen Film mit
Wilson-Intervall je Kategorie), `pairs_pdq.csv` (Clip-Ebene je Schwelle und `min_share`), `align_pdq.csv`, `report.md`
(Empfehlung bei FPR <= Ziel und bei maximalem F1, Qualitätsraster, Tabellen je Kategorie, Alignment, Raster). Der
Clip-Hash-Cache liegt in `<corpus>/pdq/<clip>.json`. `--emb-index`, `--model`, `--cache-dir` gehören zum
Embedding-Teil (`--emb-index` je Elementtyp i8/f32, `--model` nur mit `--emb-index`, `--cache-dir` für den Embedding-Cache; `--emb-only-subset` beschränkt auch den PDQ-Teil). `scripts/run-tests.sh calib` führt einen
Eval-Lauf mit dem Smoke-Korpus aus (nur explizit; braucht die Filme in `testdata/blender`).

Die Logik (`src/eval.rs`) trennt Datenlieferanten und Auswertung: ein Lieferant erzeugt `FrameObs`/`PairRec`
(`EvalCtx::evaluate_clip`), `sweep_frames`, `sweep_pairs`, `eval_align`, `recommend` und `analyze` sind unabhängig von
der Scorequelle.

**Hilfsprogramme** (`examples/`, mit `cargo run --release --example <name> -- …`):

- `reindex OUT.idx MERGE|aus IN.idx…`: fügt Indizes zusammen und fasst optional Frames zusammen (Distanz `d`), ohne neu zu hashen.
  Aus einem Index mit jedem Frame entstehen so die Merge-Indizes; das Ergebnis ist byte-identisch zu `films-all-16.idx` (geprüft).
- `phase_check CORPUS FILMINDEX.idx CLIP…`: Diagnose zum Rasterfehler (Abschnitt 9 in `docs/kalibrierung.md`): PDQ-Distanz des
  Clip-Frames zum zeitgleichen Film-Frame, zum nächsten 0,2-s-Rasterframe und zum Minimum in ±0,6 s. Die Rasterschritte gelten
  für die vier Blender-Filme.

## 13. Aufbau der Quelldateien

| Datei | Inhalt |
|---|---|
| `src/ingest.rs` | Frames, Zeiten und Hashes aus der Rust-Kette `oxiframe-video` (kein Unterprozess), parallele Teile (`Decode`), `VideoRejected` und Exit-Code 3 |
| `crates/oxiframe-video/` | Videokette: Demuxer (MP4/MOV, MKV, MXF, PS, TS), Decoder (H.264, MPEG-2, HEVC), YUV→RGB, Skalierer (`scale.rs`), Zeiten; Details in [wasm-video.md](wasm-video.md) |
| `crates/oxiframe-ffmpeg-ref/` | Dev-Crate (`publish = false`, nur `[dev-dependencies]`): Kopie der früheren ffmpeg-Kette (`ingest.rs`, `hash_video`) und Programm `oxiframe-ffmpeg-ref hash` als Referenz für Tests (nicht in `cargo tree -p oxiframe -e normal`) |
| `tests/golden/`, `tests/golden.rs`, `scripts/make-golden.sh` | Golden-Clips und festgehaltene Ausgaben der alten CLI, siehe `tests/golden/README.md` |
| `src/hash.rs` | PDQ pro Frame (Port `oxiframe_core::pdq`; Crate `pdqhash` nur als Referenz in den Tests); Typen `PdqHash`/`FrameHash` in `crates/oxiframe-core/src/hash.rs` |
| `crates/oxiframe-core/src/matching.rs` | vPDQ-Matching in beide Richtungen, Zusammenfassen gleicher Frames |
| `crates/oxiframe-core/src/align.rs` | Alignment: gemeinsame Abschnitte, Zeitversatz, Länge |
| `src/embed.rs` | SigLIP-Bild-Embeddings (candle, rein Rust); Vergleich per Kosinus-Ähnlichkeit in `crates/oxiframe-core/src/embed.rs` |
| `src/embindex.rs` | Embedding-Index (OXIEMB01, int8/f32, mmap), exakte Videosuche, Merge |
| `crates/oxiframe-core/src/index.rs` | Binärindex (Multi-Index-Hashing), Videosuche; Speichern/Laden mit Feature `mmap` |
| `src/eval.rs` | Eval für die Schwellen-Kalibrierung (`oxiframe eval`) |
| `src/main.rs` | CLI |
| `crates/oxiframe-core/src/api.rs`, `base64.rs` | JSON-Schnittstelle des Kerns (für WASM), siehe [wasm-kern.md](wasm-kern.md) |
| `crates/oxiframe-wasm/src/lib.rs` | WASM-Tool nach ahornblatt Tool-ABI v1 |
| `testdata/` | lokale Testvideos (nicht versioniert) |

## 14. Stand und offene Punkte

Grundgerüst (Phase 0) und großer Teil von Phase 1.

Noch offen:

- Lücken des Alignments (gemessen mit `tests/align_long.rs`):
  - Geschlossen: **Mehrere Kopien (F1):** dieselbe Stelle 3x im Ziel gibt 3 statt 1 Segment (Abschnitt 6); dazu Tests
    für 2 und 3 Kopien mit Rauschen, teilweise überlappende Kopien, Kopie mit Tempo neben Kopie mit Tempo 1, Rauschen,
    Standbilder, Schatten und Einzelkopie. Korpus (Index mit jedem Frame, Standard-Align): alle Zeilen mit
    Standardparametern unverändert (Recall 0,6285, 0 falsche Segmente auf 3480 Negativen); im Align-Raster bleiben
    Recall und falsche Segmente (auch `samefilm`) in allen 1701 Zeilen gleich, nur Segmente je Positiv steigen bei
    `min_matches` 2 oder d ≤ 69/80 leicht (z. B. 0,67 → 0,68).
  - Kurze Wiederholungen unter `2·min_matches` Frames werden nicht als eigene Kopie gemeldet (bewusst, siehe Abschnitt 6).
  - Geschlossen (Phase 2 des Alignments): Steigung ≠ 1 (PAL-Speedup per `ffmpeg`: 1 statt 4 Segmenten, Tempo 1,0432;
    synthetisch, 30 min: 1 statt 39), mehr als 100 Versätze (150 von 150 statt 100), große Standbild-Blöcke (100 von 100
    echten Segmenten neben einem Block 1500×1500 statt 0).
  - Grenzen: Gewichtung und Steigung können in seltenen Fällen echte Segmente verschlucken. Bei extremem Rauschen
    (hunderte Partner je Frame) sinkt das Gewicht echter Paare, bis es der Schwelle nahekommt; Geraden mit Tempo ≠ 1
    unter 6 Frames oder mit zu wenig Vorsprung vor Steigung 1 bleiben bei Steigung 1; eine Stufe im Versatz, die zufällig
    wie eine Gerade aussieht (z. B. regelmäßig entfernte Frames), kann als Tempo gelten.
- Skalierungsmesswerte: siehe Abschnitt 9.
- Die CLI braucht kein ffmpeg mehr und dekodiert parallel (Abschnitt 1, Messung dort); einkernig ist die Kette etwa 4-mal langsamer als ffmpeg.
  Offen: Formate, die die Kette ablehnt (`unsupported:<grund>`, Liste in [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 4), und
  der Bestandsscan, der zeigt, wie viele Dateien eines echten Bestands betroffen wären.
- Die Schwelle 0,90 ist nicht kalibriert (Kalibrierung auf echten Daten steht aus). Der beste Treffer je Anfrage-Frame
  entschärft die Mehrdeutigkeit bei selbstähnlichem Material (Zoom-Testvideo), ersetzt die Kalibrierung aber nicht.
- Embedding-Index: exakter Scan, kein ANN. Nur CPU, Audio-Embeddings und Whisper fehlen noch.

Die interaktive Erklärseite in `docs/praesentation/` zeigt den Stand vor Alignment Phase 2 (sie enthält eine JS-Nachbildung von
`align_pairs`).

> **Hinweis (Dekodierweg, Stand Schritt 6 des Plans [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md)):** Auf `main` dekodiert Oxiframe
> ausschließlich über die Rust-Kette `crates/oxiframe-video`; ffmpeg und ffprobe werden zur Laufzeit nie gestartet. Der frühere Weg
> (`ffmpeg -cpuflags 0`) ist nur noch als Dev-Crate `crates/oxiframe-ffmpeg-ref` für Referenzvergleiche erhalten. Ein anderer
> früherer Weg (ffmpeg mit SIMD, YUV→RGB in Rust, `src/yuv.rs`, 2,05× weniger CPU-Zeit, Rückfall auf die alte Kette) lag auf dem früheren Branch
> `rust-decoder` (Commit `a0e1177`, nur noch in der Git-Historie von `main`; der Branch ist gelöscht); die Studien zum Rust-Decoder stehen in `docs/`. Verweise auf `OXIFRAME_LEGACY_DECODE`, `src/yuv.rs` und
> `tests/decode_paths.rs` in `docs/kalibrierung.md` und `docs/studie-ffmpeg-rust.md` beziehen sich auf diesen früheren Stand.
>
> **Historisch (2026-12-16, vor dem Ausstieg aus ffmpeg): Branch `rust-decoder` nicht übernehmen.** Sein Umbau wurde
> auf `main` bewusst zurückgenommen (Revert `a935d1e`); der Branch ist inzwischen gelöscht, die Commits bleiben in der Historie. Damals gemessen auf `tears60.mov` (1080p, 1 Hash je Sekunde, unbelastete Maschine): CLI mit ffmpeg
> `-cpuflags 0` 9,3 s CPU und 2,1 s Wand (ffmpeg dekodiert parallel); `oxiframe-video` voll 17,6 s CPU, 17,8 s Wand; mit `--skip`
> 8,7 s CPU, 8,9 s Wand: CPU-gleich zu ffmpeg, einteilig in der Wandzeit etwa 4-mal langsamer. Die Bedingung der damaligen Entscheidung
> („neu prüfen, wenn die CLI parallele Teile nutzen soll oder ffmpeg als Abhängigkeit entfallen soll“) ist mit den Schritten 4 und 5
> des Plans eingetreten und umgesetzt: parallele Teile in der CLI, Messung in Abschnitt 1 (`tears60.mov` 1,9 s mit 6 Threads gegen 2,1 s
> ffmpeg-Referenz).
