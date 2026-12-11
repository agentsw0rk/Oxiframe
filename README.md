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

Optionen: `--seconds-per-hash <s>` (Standard 1, 0 = jeder Frame), `--downsample <N>` (auf N×N skalieren).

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
(jeder N-te native Frame, Skalierung mit `SWS_AREA`).

**Abgleich mit Metas Referenz-Hashes** (alle Beispielvideos, jeder Frame, Originalgröße und 128×128):

- Frame-Anzahl und -Nummern stimmen überein.
- Die Hashes sind **nicht bit-identisch** (je nach Video etwa 15–60 % der Frames exakt gleich).
- Bei Frames mit Referenzqualität ≥ 50 beträgt die Abweichung höchstens 22 Bit, unter der Matching-Schwelle von 31.
- Bei nahezu flachen Frames (Qualität < 50) sind die Abweichungen größer (bis 76 Bit). vPDQ verwirft solche Frames beim Matching.
- Ursache der Abweichungen nicht abschließend geklärt (vermutlich Unterschiede in Skalierung bzw. Farbumrechnung zwischen `ffmpeg`-Filter und `sws_scale` sowie in der Luma-Berechnung). Für direkten Hash-Austausch mit Meta ist das nicht ausreichend, für Matching im eigenen System schon.

Noch offen:

- Bit-Genauigkeit (Ursachenforschung, ggf. eigener Port der PDQ-Luma-Berechnung)
- Zusammenfassen aufeinanderfolgender, nahezu gleicher Frames
- Parallelisierung
