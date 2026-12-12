# oxiframe (Arbeitstitel)

Inhaltsbasiertes Video-Fingerprinting in Rust. Konzept und Roadmap: [Work.md](Work.md).

## Voraussetzungen

- Rust (Edition 2024)
- `ffmpeg` und `ffprobe` im `PATH` (zur Laufzeit; zum Bauen und für die Unit-Tests nicht nötig)

## Benutzung

```sh
cargo run --release -- hash video.mp4 > video.json
cargo run --release -- compare clip.mp4 film.mp4
cargo test

# optional: Abgleich mit Metas Referenz-Hashes (Checkout von facebook/ThreatExchange mit vpdq und tmk)
THREATEXCHANGE_DIR=/pfad/zu/ThreatExchange cargo test --release --test reference -- --nocapture
```

Optionen:

- `--seconds-per-hash <s>`: Standard 1, 0 = jeder Frame
- `--downsample <N>`: auf N×N skalieren
- `--merge-distance <d>`: aufeinanderfolgende Frames mit höchstens `d` Bit Abstand zusammenfassen (Standard: aus)

## Aufbau

| Datei | Inhalt |
|---|---|
| `src/ingest.rs` | Frames über `ffmpeg`-Unterprozess |
| `src/hash.rs` | PDQ pro Frame (Crate `pdqhash`) |
| `src/matching.rs` | vPDQ-Matching in beide Richtungen |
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

Noch offen:

- Parallelisierung (Dekodieren im C-Pfad ist der Engpass)
