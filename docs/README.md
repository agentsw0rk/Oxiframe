# Dokumentation: Karte

Die Dokumentation ist nach vier Fragen gegliedert. Den Einstieg gibt die [README](../README.md).

| Bereich | Frage | Datei |
|---|---|---|
| **Anwenden** | Wie wende ich es an? | [anwenden.md](anwenden.md): Installation, Befehle, Optionen, Beispiele, Exit-Codes, Formate und Ablehnungen, Indizes, Tests, WASM-Einbindung |
| **Nutzen** | Wofür ist es gut? | [nutzen.md](nutzen.md): Anwendungsfälle, PDQ gegen SigLIP, Zahlen aus der Kalibrierung, Grenzen |
| **Technik** | Welche technischen Dinge gibt es? | siehe unten |
| **Offen** | Was ist noch offen? | [offen.md](offen.md): Formate, Tempo und Speicher, WASM, Tests und Belege, Roadmap, Entscheidungen |

## Technik

| Datei | Inhalt |
|---|---|
| [technik.md](technik.md) | Aufbau und Messwerte: Optionen und parallele Teile, Bitkompatibilität mit Meta, Frame-Auswahl und Zeitbasis, Binärindex, Alignment, Embeddings, Embedding-Index, Skalierung, Tests, Korpus, eval, Quelldateien |
| [wasm-video.md](wasm-video.md) | Videokette `oxiframe-video` (Demuxer, Decoder, Skalierer, Zeiten) und ihr WASM-Modul: Vertrag, Bitgleichheit, Ablehnungsgründe, Messwerte, MXF, MPEG-2, PS/TS-Index, H.264-TS, HEVC |
| [wasm-kern.md](wasm-kern.md) | Der WASM-Kern `oxiframe-core`/`oxiframe-wasm` nach ahornblatt Tool-ABI v1: JSON-Format, Messwerte, nötige Limits, `hash_frames` |
| [kalibrierung.md](kalibrierung.md) | Messung der Schwellen auf einem Korpus aus vier Blender-Filmen (PDQ und Embeddings) |
| [ahornblatt-anpassungen.md](ahornblatt-anpassungen.md) | Liste der nötigen Änderungen in ahornblatt für ein Oxiframe-WASM-Tool (Grenzen, Dateizugriff, Auslieferung, Index) |
| [plan-video-embeddings.md](plan-video-embeddings.md) | Plan einer Machbarkeitsstudie: Video-Embeddings je Segment (X-CLIP u. a.) gegen SigLIP je Frame; Stufe A bis D erledigt (Lizenz bedingt; X-CLIP B/32 läuft als Versuchscrate in candle und stimmt mit dem Testvektor der Transformers überein; Stufe C: Segmentindex und Phase gemessen, Abbruchkriterium Phase nicht erfüllt, B0 gegen X-CLIP auf den Testclips nicht entscheidbar), Stufe D (Kalibrierung auf dem Kalibrierkorpus, 3 Filme, Raster (4, 2) und (8, 4)): X-CLIP (4, 2) nach den Bedingungen des Plans zu verwerfen, (8, 4) nicht eindeutig; Stufe E (Entscheidung) offen |
| [plan-xclip-filter.md](plan-xclip-filter.md) | Plan: X-CLIP B/32 (8, 4) gestaucht als zweiter Filter hinter der SigLIP-Suche gegen `samefilm`-Treffer (Kaskade mit Versatzübergabe, Enthaltung bei kurzen Clips, Kalibrierung mit LOFO); Stufe 0 (Offline-Auswertung auf den Vektoren der Stufe D), Stufe 1 (Prototyp mit zweitem Index), Stufe 2 (mehr Material, Entscheidung); Stufe 0 noch nicht begonnen |
| [plan-performance.md](plan-performance.md) | Plan zur Laufzeit-Performance (Aussage „20-fach“ eines ffmpeg-Entwicklers): belegte Zahlen, Lesarten der Aussage, Parallelisierungs-Analyse mit Amdahl-Rechnung, Hebel unter Bitgleichheit, Messplan, Stufen, Fragen; nicht begonnen |
| [plan-duplikate.md](plan-duplikate.md) | Konzept für den Hauptanwendungsfall Duplikate (entschieden 2026-12-26): Klassen und Umfang von Version 1, Ablauf `dup scan`/`dup report` mit JSON- und Markdown-Bericht (nie löschen), Kandidaten per Selbstabgleich des PDQ-Index, Bestätigung per Alignment mit Abdeckung, Union-Find mit Sternprüfung, beste Fassung, Skalierung 1k/10k/100k als Rechnung, Messgrößen, Stufen 0 bis 5, Fragen; nicht begonnen |

## Hintergrund (historisch, bleibt unverändert)

Diese Dokumente halten Studien und Pläne zum Zeitpunkt ihrer Entstehung fest. Der aktuelle Stand steht in den Bereichsdateien oben, besonders in [offen.md](offen.md).

| Datei | Inhalt |
|---|---|
| [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) | Plan und Umsetzung der CLI ohne ffmpeg zur Laufzeit; Abschnitt 4 listet, was früher ging und jetzt abgelehnt wird |
| [plan-weitere-formate.md](plan-weitere-formate.md) | Plan der Formatetappen 0 bis 6 für die Videokette |
| [studie-ffmpeg-rust.md](studie-ffmpeg-rust.md) | Studie: ffmpeg und Rust |
| [studie-rust-decoder.md](studie-rust-decoder.md) | Studie: Rust-Decoder |
| [studie-rust-decoder-wasm.md](studie-rust-decoder-wasm.md) | Studie: Rust-Decoder in WASM |
| [studie-rust-decoder-wasm-simd.md](studie-rust-decoder-wasm-simd.md) | Studie: Rust-Decoder in WASM mit SIMD |

Das Konzept und die ursprüngliche Roadmap stehen in [Work.md](../Work.md). Die interaktive Erklärseite liegt unter [praesentation/index.html](praesentation/index.html) (lokal im Browser öffnen).
