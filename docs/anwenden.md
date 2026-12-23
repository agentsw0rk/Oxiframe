# Anwenden: Bedienung von oxiframe

Bereich Anwenden, Karte: [docs/README.md](README.md). Dieses Dokument ist die Referenz der Bedienung. Wofür das Werkzeug taugt, steht in
[nutzen.md](nutzen.md), wie es gebaut ist in [technik.md](technik.md), was fehlt in [offen.md](offen.md). Die Optionen sind gegen
`oxiframe --help` und `oxiframe <befehl> --help` (Stand des Release-Builds von `main`) geprüft.

## Inhalt

1. [Installation](#1-installation)
2. [Befehle im Überblick](#2-befehle-im-überblick)
3. [Beispiele](#3-beispiele)
4. [Optionen](#4-optionen)
5. [Exit-Codes](#5-exit-codes)
6. [Formate und Ablehnungen](#6-formate-und-ablehnungen)
7. [Indizes und Embeddings](#7-indizes-und-embeddings)
8. [Tests ausführen](#8-tests-ausführen)
9. [WASM einbinden](#9-wasm-einbinden)

## 1. Installation

1. Rust installieren (Edition 2024) und bauen: `cargo build --release`. Das Binary liegt in `target/release/oxiframe`.
2. ffmpeg und ffprobe sind nicht nötig: `oxiframe` startet sie nie, auch nicht als Rückfall. Frames, Zeiten und Bildrate kommen aus der
   Rust-Kette `crates/oxiframe-video`. ffmpeg braucht nur, wer Testclips erzeugen oder die Referenztests laufen lassen will (Abschnitt 8).
3. Nur für Embeddings: das Modell SigLIP (`google/siglip-base-patch16-224`, Apache-2.0, ca. 813 MB, liegt nicht im Git, `models/` ist in `.gitignore`) laden:

```sh
scripts/fetch-model.sh   # lädt config.json und model.safetensors nach models/siglip und prüft die SHA-256-Summen (Quelle Hugging Face; alternativ das GitHub-Release `models-siglip-base-patch16-224`, siehe Skriptkopf)
```

Das Modell wird mit `--model models/siglip` oder `OXIFRAME_MODEL_DIR=models/siglip` angegeben.

## 2. Befehle im Überblick

| Befehl | Wofür | Beispiel |
|---|---|---|
| `hash` | PDQ-Hashes eines Videos als JSON | `oxiframe hash video.mp4 > video.json` |
| `compare` | zwei Videos vergleichen | `oxiframe compare clip.mp4 film.mp4 --align` |
| `index build` | Binärindex über viele Videos bauen | `oxiframe index build db.idx videos/*.mp4` |
| `index query` | Video gegen den Index suchen | `oxiframe index query db.idx clip.mp4 --min-share 0.1 --align` |
| `index verify` | Indexdatei vollständig prüfen (liest die ganze Datei) | `oxiframe index verify db.idx` |
| `embed-compare` | zwei Videos per SigLIP vergleichen (findet auch Crop und Spiegelung) | `oxiframe embed-compare a.mp4 b.mp4 --model models/siglip --align` |
| `embed-index build` | Embedding-Index bauen | `oxiframe embed-index build -o x.emb --model models/siglip videos/*.mp4` |
| `embed-index merge` | mehrere Embedding-Indizes zusammenfügen | `oxiframe embed-index merge -o all.emb a.emb b.emb` |
| `embed-index query` | Video gegen den Embedding-Index suchen | `oxiframe embed-index query x.emb clip.mp4 --model models/siglip` |
| `embed-index verify` | Embedding-Indexdatei vollständig prüfen | `oxiframe embed-index verify x.emb` |
| `eval` | Schwellen-Kalibrierung auf einem Korpus (CSV und `report.md`) | `oxiframe eval --corpus testdata/corpus --pdq-index films.idx --out out` |

Die globalen Optionen stehen vor oder nach dem Unterbefehl (clap-Globals); `oxiframe --help` und `oxiframe <befehl> --help` zeigen sie. Die folgenden
Beispiele schreiben sie hinter den Befehl.

## 3. Beispiele

Ein 8-s-Ausschnitt (`clip.mp4`) wird im Originalvideo gesucht (Testclips aus `testdata/`):

```console
$ oxiframe compare testdata/clip.mp4 testdata/orig.mp4 --align
Query in Target: 100.0 %
Target in Query: 40.0 %
Query 0.0–7.0 s ↔ Target 5.0–12.0 s (Versatz +5.0 s, 8 Frames, Dichte 100 %)
```

Der Ausschnitt liegt vollständig im Original, beginnend bei Sekunde 5. Dasselbe über einen Index (hier eine Neukodierung `reenc.mkv`):

```console
$ oxiframe index build db.idx testdata/orig.mp4 testdata/other.mp4 testdata/flip.mp4
3 Videos, 60 Frames -> db.idx
$ oxiframe index query db.idx testdata/reenc.mkv --align
Query in Target | Target in Query | Video
         100.0 % |         100.0 % | testdata/orig.mp4
    Query 0.0–19.0 s ↔ Target 0.0–19.0 s (Versatz +0.0 s, 20 Frames, Dichte 100 %)
```

Weitere Aufrufe:

```sh
# Anfrage dichter hashen als der Index (1-s-Index, Anfrage alle 0,2 s): höhere Trefferquote, Hash-Zeit der Anfrage 5-fach
oxiframe --query-seconds-per-hash 0.2 index query db.idx clip.mp4 --align

# Embeddings: Crop und Spiegelung finden
oxiframe embed-compare a.mp4 b.mp4 --model models/siglip --threshold 0.90 --align
OXIFRAME_MODEL_DIR=models/siglip oxiframe embed-index build -o x.emb videos/*.mp4
oxiframe embed-index query x.emb clip.mp4 --align

# Threads festlegen (Ergebnis ist für jede Zahl gleich)
oxiframe --threads 2 hash film.mkv > film.json
OXIFRAME_THREADS=2 oxiframe hash film.mkv > film.json
```

## 4. Optionen

Globale Optionen (gelten für alle Befehle; Standardwerte aus `--help`):

| Option | Bedeutung |
|---|---|
| `--seconds-per-hash <s>` | Abstand der gehashten Frames in Sekunden, Standard 1, 0 = jeder Frame. Bei `index build` ist das der Abstand des Index. |
| `--query-seconds-per-hash <s>` | Abstand nur für das Anfragevideo (`compare` und `embed-compare`: erstes Video, `index query`, `embed-index query`); Standard wie `--seconds-per-hash`. Eine dichtere Anfrage als der Index (z. B. 0,2 bei einem 1-s-Index) erhöht die Trefferquote ([kalibrierung.md](kalibrierung.md), Abschnitt 11 und 12). |
| `--downsample <N>` | vor dem Hashen auf N×N Pixel skalieren (Standard: Originalgröße). Der Skalierer ist ffmpegs Lanczos, bitgleich nachgebaut; in wenigen Fällen `unsupported:scale_<grund>` ([wasm-video.md](wasm-video.md), Abschnitt 3d). |
| `--merge-distance <d>` | aufeinanderfolgende Frames mit höchstens `d` Bit Hamming-Distanz zusammenfassen (Standard: aus). |
| `--threads <N>` / `OXIFRAME_THREADS=N` | Threads beim Dekodieren. Standard: Zahl der Kerne, höchstens 8, bei Bildern über 1920x1080 höchstens 4. Die Option hat Vorrang vor der Umgebungsvariable, 0 oder Ungültiges ist ein Aufruffehler (Exit 2). Das Ergebnis ist für jede Zahl dasselbe; `eval` rechnet je Clip immer einkernig und hasht die Clips selbst parallel (`-j`). Hintergrund: [technik.md](technik.md), Abschnitt 1. |
| `OXIFRAME_VERBOSE=1` | meldet auf stderr Threads und Teile bzw. einen Rückfall auf den einkernigen Lauf. |

Optionen einzelner Befehle (Standardwerte aus `--help`):

| Befehl | Option | Standard | Bedeutung |
|---|---|---|---|
| `compare`, `index query` | `--max-distance` | 31 | maximale Hamming-Distanz für einen Treffer (von 256 Bit) |
| `compare`, `index query`, `index build` | `--min-quality` | 50 | minimale PDQ-Qualität (0 bis 100); bei `index build` werden Frames darunter nicht indexiert |
| `compare`, `embed-compare`, `index query`, `embed-index query` | `--align` | aus | gemeinsame Abschnitte mit Zeitversatz ausgeben |
| dieselben | `--offset-tolerance` | 2 | Streuung des Zeitversatzes innerhalb eines Abschnitts in Sekunden |
| dieselben | `--max-gap` | 5 | größte Lücke in Sekunden, die ein Abschnitt überbrückt |
| dieselben | `--min-matches` | 3 | Mindestzahl verschiedener Frames je Abschnitt |
| `index query`, `embed-index query` | `--min-share` | 0,1 | nur Videos ausgeben, bei denen mindestens dieser Anteil (0 bis 1) erreicht wird |
| `embed-compare`, `embed-index query` | `--threshold` | 0,9 | Mindest-Kosinus-Ähnlichkeit für einen Treffer (unkalibriert) |
| alle Embedding-Befehle | `--model` | - | Ordner mit `model.safetensors` (auch `OXIFRAME_MODEL_DIR`); Pflicht bei `embed-compare`, `embed-index build` und `query` |
| `embed-index build` | `-o`/`--output` | - | Zieldatei (Pflicht) |
| `embed-index build` | `--dtype` | i8 | Elementtyp der gespeicherten Vektoren: `i8` oder `f32` |
| `embed-index build`, `embed-index query`, `eval` | `--cache-dir`, `--no-cache` (nicht bei `eval`) | `$XDG_CACHE_HOME/oxiframe/emb` | Embedding-Cache |
| `eval` | `--corpus`, `--pdq-index`, `--emb-index`, `--out`, `--max-fpr` (0,001), `--min-quality` (50), `--align-grid`, `--emb-only-subset`, `-j/--jobs` (6) | siehe `--help` | Kalibrierung: [technik.md](technik.md) Abschnitt 12, Ergebnisse in [kalibrierung.md](kalibrierung.md) |

## 5. Exit-Codes

| Code | Bedeutung |
|---|---|
| 0 | Erfolg |
| 1 | sonstiger Fehler (auch Lesefehler und Decoderfehler `decode:`/`invalid:`) |
| 2 | Aufruffehler (clap, auch `--threads 0`) |
| 3 | die Datei lehnt die Kette ab: Meldung `unsupported:<grund>` mit Grund und Datei |

`index build` und `embed-index build` überspringen abgelehnte Dateien, melden jede mit Grund und fassen am Ende je Grund zusammen. `eval` überspringt
abgelehnte Clips und nennt den Grund im Bericht. Decoderfehler brechen ab, statt sie wie ffmpeg zu verdecken.

## 6. Formate und Ablehnungen

- **Container:** MP4/MOV, Matroska (MKV), MXF OP1a, MPEG-Programmstrom (PS/VOB), MPEG-Transportstrom (TS/M2TS).
- **Decoder:** H.264, MPEG-2, HEVC (Main/Main10, 4:2:0; HEVC nur in MP4 und MKV). H.264 läuft auch im TS.
- **Gleichheit:** Die Ausgaben gleichen denen der früheren ffmpeg-Kette Byte für Byte, soweit die Kette die Datei annimmt
  ([technik.md](technik.md), Abschnitt 2 und 10; [wasm-video.md](wasm-video.md), Abschnitt 4).
- **Ablehnung statt Näherung:** Was die Kette nicht bitgleich nachbauen kann, endet mit `unsupported:<grund>` und Exit-Code 3. Die Gründe und was je
  Container und Codec gilt, stehen in [wasm-video.md](wasm-video.md) (Abschnitt 3 und folgende). Was früher mit ffmpeg ging und jetzt abgelehnt wird,
  listet [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) (Abschnitt 4); die gepflegte Übersicht ist [offen.md](offen.md), Abschnitt 1.
- **Große PS/TS-Dateien:** Für lange MPEG-PS/TS-Dateien gibt es einen gespeicherten Index (`oxiframe-video index film.vob > film.idx`,
  Option `--index` des Programms `oxiframe-video`); die CLI `oxiframe` braucht ihn nicht ([wasm-video.md](wasm-video.md), Abschnitt 10.3 und 10.4).

## 7. Indizes und Embeddings

- **PDQ-Index** (`index build`): Binärdatei mit Multi-Index-Hashing, per mmap durchsuchbar; ca. 126 bis 128 Byte je Frame
  ([technik.md](technik.md), Abschnitt 5 und 9). `index verify` liest die ganze Datei und prüft sie.
- **Embedding-Index** (`embed-index build`, Format `OXIEMB01`): int8 (Standard) oder f32, exakte Suche über alle Vektoren, `merge` fügt Indizes zusammen
  ([technik.md](technik.md), Abschnitt 8). Der Aufbau kostet etwa 0,45 s je Frame auf der CPU
  ([technik.md](technik.md), Abschnitt 7 und 8); bei 1 s Abstand also etwa 27 Minuten Rechenzeit je Stunde Film (eigene Umrechnung).
- **Embedding-Cache:** berechnete Vektoren werden unter `$XDG_CACHE_HOME/oxiframe/emb` abgelegt (`--cache-dir`, `--no-cache`).
- **Index und Abtastabstand:** Ein Index trägt sein Raster; die Anfrage kann dichter sein (`--query-seconds-per-hash`).

## 8. Tests ausführen

`scripts/run-tests.sh` führt die Prüfungen stufenweise aus (Logs unter `/tmp/oxiframe-tests`, änderbar mit `OXIFRAME_TEST_LOG_DIR`):

```sh
scripts/run-tests.sh                 # quick: fmt, clippy, cargo test --release, golden
scripts/run-tests.sh golden          # nur der Golden-Test (ohne ffmpeg)
scripts/run-tests.sh video           # Smoke-Tests mit Videos (fehlende Testvideos in testdata/ erzeugt ffmpeg)
OXIFRAME_SIGLIP_DIR=models/siglip scripts/run-tests.sh model         # SigLIP-Tests
THREATEXCHANGE_DIR=/pfad/zu/ThreatExchange scripts/run-tests.sh reference   # Abgleich mit Metas Referenz
scripts/run-tests.sh --help
```

Alle Stufen, ffmpeg-Bedarf und Langläufer: [technik.md](technik.md), Abschnitt 10. Welche Prüfungen noch nicht gelaufen sind: [offen.md](offen.md), Abschnitt 4.

## 9. WASM einbinden

Der reine Kern (Hash-Vergleich, Index im Speicher, Alignment, Embedding-Vergleich auf fertigen Hashes oder Vektoren) baut als WASM-Modul nach der
ahornblatt Tool-ABI v1 (JSON rein und raus, keine Importe):

```sh
cargo build -p oxiframe-wasm --target wasm32-unknown-unknown --release
cargo build --release -p oxiframe-video-wasm --target wasm32-unknown-unknown   # Videokette, liest die Datei über host.read_at/host.len
```

Formate, Messwerte und nötige Limits: [wasm-kern.md](wasm-kern.md) (Kern, auch `hash_frames`) und [wasm-video.md](wasm-video.md) (Videokette, Vertrag, Päckchen
`part`/`parts`, Überspring-Modus). Was für ahornblatt noch zu tun ist: [offen.md](offen.md), Abschnitt 3.
