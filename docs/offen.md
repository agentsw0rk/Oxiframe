# Offen: was noch fehlt

Bereich Offen, Karte: [docs/README.md](README.md). Dies ist die gepflegte Liste aller bekannten offenen Punkte, mit Quelle und Status. Wer einen Punkt erledigt,
streicht ihn hier oder setzt den Status. Die historischen Pläne ([plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md), [plan-weitere-formate.md](plan-weitere-formate.md)) bleiben unverändert und
nennen den Stand zum jeweiligen Zeitpunkt.

**Status:** `offen` = nicht getan; `gemessen` = Zahl liegt vor, Folgerung offen; `entschieden` = Entscheidung getroffen (Umsetzung ggf. offen); `nicht geprüft` = nie
untersucht, also unbekannt (keine Aussage in beide Richtungen). Einträge mit Quelle „Arbeitsstand“ stehen nicht in einem der verlinkten Dokumente und sind vom Autor dieser
Liste aus dem laufenden Projektstand übernommen; sie sind nicht gegen den Code geprüft.

Stand der Liste: 2026-12-18 (`main` @ 7a0d74f).

## Inhalt

1. [Formate](#1-formate)
2. [Tempo und Speicher](#2-tempo-und-speicher)
3. [WASM](#3-wasm)
4. [Tests und Belege](#4-tests-und-belege)
5. [Roadmap](#5-roadmap)
6. [Entscheidungen](#6-entscheidungen)

## 1. Formate

**Bestandsscan:** Welche Formate der eigene Filmbestand braucht, ist unbekannt, weil der Filmordner unbekannt ist. Der Scan (Schritt 0b: `scripts/scan-formats.sh <ordner>`, zählt je
Ablehnungsgrund) ist nicht gemacht und das Skript existiert nicht. Quelle: [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 6 (Zeile 0b) und 9. Status: offen. Erst der Scan zeigt, welche der folgenden Lücken zählen.

Was früher mit ffmpeg ging und jetzt mit `unsupported:<grund>` und Exit-Code 3 abgelehnt wird (Quelle: [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 4; die Relevanz dort ist
eingeschätzt, nicht gemessen; die Gründe stehen als `unsupported("…")` im Code von `crates/oxiframe-video`, die in der Tabelle genannten Namen wurden stichprobenartig im Code wiedergefunden, die Zuordnung Fall zu Grund nicht Zeile für Zeile):

| Fall | Grund (`unsupported:`) | Status |
|---|---|---|
| HEVC in MPEG-TS/M2TS (H.264 im TS ist seit Etappe 6 erledigt, [wasm-video.md](wasm-video.md) 10.5) | `codec` | offen |
| Echte Mitschnitte (DVB) mit PTS-Sprüngen, PMT-Wechsel, Paketfehlern, verschlüsselten Teilen | `irregular_timestamps`, `ts_pmt_change`, `ts_discontinuity`, `invalid:`, `ts_scrambled`, `ts_programs` | offen; ffmpegs Verhalten bei Diskontinuitäten nachzubauen ist laut Plan schwer belegbar |
| Beschädigte Ströme (Übertragungsfehler) | `decode:` | entschieden: abbrechen statt verdecken (nicht bitgleich zu ffmpeg machbar) |
| NTSC-DVD mit Soft-Telecine (`repeat_first_field`, 24000/1001) | `irregular_timestamps` | offen |
| MPEG-2-Halbbild-Bilder in PS/TS | `mpeg2_field_pictures` | offen |
| VC-1 | `codec` | offen; kein reifes Rust-Crate bekannt |
| AVI und MPEG-4 ASP (XviD/DivX), auch in MKV/MP4 | `container`, `codec` | offen |
| AV1, VP9, VP8 | `codec` | offen; Decoder-Reife und WASM-Tauglichkeit nicht geprüft ([plan-weitere-formate.md](plan-weitere-formate.md) Abschnitt 8) |
| 4:4:4, 9/12/14 Bit, Grau 10 Bit (H.264 und HEVC 4:2:2/4:4:4) | `pix_fmt`, `bit_depth` | offen |
| ProRes, DNxHD, MJPEG | `codec` | offen |
| Rohe Elementarströme (`.h264`, `.hevc`) | `container` | offen |
| Fragmentiertes MP4; MP4-Edit-Listen mit mehreren Abschnitten (Rate ungleich 1, Dauer 0) | `fragmented_mp4`, `edit_list` | offen |
| Matroska: Lacing, Kompression der Pakete (zlib/bzlib/lzo), ohne `DefaultDuration`, Ordered Chapters | `lacing`, `content_encoding`, `no_default_duration` | offen; Ordered Chapters nicht geprüft (kein `mkvmerge`) |
| MPEG-1 (VCD) und MPEG-1-Systemstrom | `codec`, `ps_mpeg1_system` | offen; ob der Decoder MPEG-1 kann: nicht geprüft |
| MP4 mit unsicherer Bildrate (ffprobe schätzt `r_frame_rate`) | `frame_rate_unreliable` | offen; Nachbau der Schätzung nicht belegbar |
| Drehung mit ungeraden Größen, 90 Grad bei 4:2:2, Drehung bei 10 Bit | `rotation`, `odd_size` | offen |
| HEVC: Mehrschicht, Dolby Vision, CTB 16, über 4096x2304, Slice-Header-Erweiterung u. a. | `hevc_layers`, `dolby_vision`, `hevc_ctb16`, `size`, `hevc_slice_header_extension` | offen; vollständige Liste in [wasm-video.md](wasm-video.md) 11 |
| H.264 im TS: PAFF/Feldbilder in getrennten PES, SPS-Wechsel, mehrere Videoströme, SEI vor dem AUD in der vorigen PES | `h264_field_pictures`, `h264_param_change`, `ts_video_streams`, `pes_timestamps` | offen |
| Farbmatrizen YCgCo und GBR | `color_matrix` | offen |

Kein Verlust: PAFF/Feldbilder und `pts_poc_mismatch` im Überspring- und Teile-Modus; die CLI fällt auf den einkernigen Voll-Lauf zurück
([plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 4 und 2.4).

Ungeklärt bei vorhandenen Formaten ([plan-weitere-formate.md](plan-weitere-formate.md) Abschnitt 14, [wasm-video.md](wasm-video.md)): wie sich echte Sony-/Avid-XDCAM-MXF-Dateien verhalten (laut Arbeitsstand
liegt eine echte MXF-Datei nur lokal vor und ist nicht im Repo; die Dokumente führen echte Dateien als nicht geprüft); MPEG-2 mit Feldbildern, 16x8 und Dual Prime aus echten Encodern; wie ffmpeg führende B-Bilder
offener GOPs am Dateianfang und MXF ohne Index Table behandelt; `guess_correct_pts` bei gleichen PTS; echte HEVC-Rips in Spielfilmlänge, Dolby Vision und HDR10+ (alle: nicht geprüft).

## 2. Tempo und Speicher

| Punkt | Stand | Quelle | Status |
|---|---|---|---|
| Performance: Aussage eines ffmpeg-Entwicklers, 20-fach möglich | Plan mit Lesarten, Parallelisierungs-Analyse, Hebeln, Messplan und Fragen; **Stufe 0 gemessen** (2026-12-21: Zeitaufteilung, Threads 1 bis 6, serieller Anteil, Speicher; Entblockung vor MC, a bei `bbb30.mp4` = längster Teil durch wenige IDR); **Stufe 1 durchgeführt** (2026-12-21): übernommen nur mehrere Videos gleichzeitig bei `index build`/`embed-index build` (Wand 1,78-fach/1,65-fach, Dateien byte-gleich), verworfen LTO/`codegen-units` (höchstens 2,3 % CPU) und geteilter `hevc::scan` (`scan` nur 0,01 % der CPU, Annahme aus Stufe 0 widerlegt), Puffer-Pool nicht umgesetzt (Obergrenze 3,3 %), `MAX_DEFAULT_THREADS` auf 6 Kernen nicht belegbar; **Stufe 2 teilweise** (2026-12-21): native SSE2-Kerne für H.264-Entblockung und Kantentransponierung, bitgleich zu `scalar` (3 Mio. Differenzrunden, `compare-films` 3 gleich), CPU einkernig -17,2 % (`tears60.mov`) und -10,6 % (`bbb30.mp4`), HEVC unverändert; AVX2 nicht umgesetzt; **Stufe 2, Teil 2** (2026-12-22, Abschnitt 13): native Kerne nach Messbefund, bitgleich (Differenztests, `compare-films` 3 gleich): PDQ SSE (-8,1 % jeder Frame), YUV→RGB SSSE3/SSE4.1 (-13,8 %), HEVC-Bewegungskompensation (-9,2 %), H.264 gewichtete Bi-Prädiktion (-6,3 %); gegen `8eb3fef` einkernig bei 1 Hash/s -1,0 % (`tears60.mov`) / -8,3 % (`bbb30.mp4`) / -11,8 % (`hevc720.mp4`), bei jedem Frame -17 bis -26 %; verworfen: Cache-Blockung PDQ (Rauschen), nicht umgesetzt (unter 3 %): H.264-IDCT/Residuum/Intra, Skalierer; **Stufe 3 teilweise** (2026-12-22, Abschnitt 14): HEVC-CPU-Anstieg bei Mehrfach-Threads geklärt (Vorlauf leerer Teile) und bitgleich behoben (6 Threads: CPU 5,17 -> 3,76 s, Wand -22 %, `hevc720.mp4`); H.264-`ThreadedDecoder` streng angeschlossen (bei jedem Fehler serieller Lauf, gleiche Meldungen/Exit-Codes) mit größten Teilen zuerst: `bbb30.mp4` 6 Threads 3,10 -> 2,76 s (-11 %, Ziel 2,1 bis 2,7 s knapp verfehlt), 4 Threads -21 %, Ein-IDR-Film 2,3-fach, kurzer 1080p-Film 2,1-fach; 608 Läufe, 384 Vergleiche auf beschädigten Dateien, `compare-films` 3 gleich; Überspringen von Referenzbildern vor der Teilgrenze (4.3) nicht gebaut (verbirgt Fehler), MPEG-2-Zeilen ohne Messbefund nicht begonnen; **Stufe 4, Reste** (2026-12-24, Abschnitt 16): HEVC-Bild-Threads (`rust_h265::with_threads`) streng im Hash-Pfad (jeder Fehler/jede Panik wiederholt den Lauf seriell): 1080p-x265 mit 1 IRAP oder kurz -53 bis -60 % Wand (2,1- bis 2,5-fach), mit 7 IRAP -9 bis -13 %, `hevc720.mp4` nur bei 6 Threads -5 %; Bild-Threads bei Embedding-Läufen (Teile puffern die Bilder, Lieferung erst nach dem erfolgreichen parallelen Lauf, nie doppelt): `embed-index build` `bbb30.mp4` 6 Threads -10 bis -11 %, `hevc1080one.mp4` -14 bis -16 %, bei 2 und 4 Threads ohne Wirkung (unter 3 %), Indexdateien in 180 Läufen byte-gleich, Speicher gleich; 608 + 384 + 224 Vergleiche ohne Abweichung; 20-fach weiter nicht geprüft | [plan-performance.md](plan-performance.md) Abschnitt 12 bis 16 | Stufe 0 bis 2 durchgeführt, Stufe 3 und 4 (Reste) teilweise, Stufe 5 (AVX2) geprüft und nichts übernommen (Patch für PDQ-Graustufen unter `/work/perf-reste/stage5/`), Rest offen (MPEG-2-Zeilen, Slice-Threads, Pipeline-Stufen, andere Encoder/4K/mehr Kerne nicht gemessen); WASM nach Stufe 3 geprüft (2026-12-23, [Abschnitt 15](plan-performance.md)): 16 Läufe je Modul bitgleich, Fuel +0,2 bis +0,9 %, Speicher unverändert; `tests/reference.rs` und Korpus-Lauf des Kern-Moduls nicht ausgeführt |
| Einkernig ist die Kette etwa 4-mal langsamer als ffmpeg; mit Threads (Standard) etwa gleich schnell (`tears60.mov` 1,9 s mit 6 Threads gegen 2,1 s ffmpeg-Referenz; `bbb30.mp4` 3,5 s gegen 3,1 s) | gemessen auf einem Rechner mit 6 Kernen, je ein Lauf, Streuung nicht bestimmt | [technik.md](technik.md) Abschnitt 1 | gemessen |
| HEVC-Decoder 2,3- bis 2,9-mal langsamer als ffmpeg (C), einkernig | gemessen | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 7 | gemessen |
| Speicher wächst mit den Threads: bei `bbb30.mp4` rund 100 MiB je Thread; WASM-Instanz 37 MiB (720p), 118 MiB (1080p) | gemessen; 4K nicht | [technik.md](technik.md) Abschnitt 1, [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) 2.4 | gemessen |
| HEVC: jeder Teil liest den Strom mit `hevc::scan` neu; CPU-Zeit steigt mit der Teilezahl (3,1 / 3,9 / 5,1 s bei 1 / 4 / 6 Threads auf `hevc720.mp4`); Ursache nicht einzeln gemessen | Scan je Teil bei langen Filmen ungemessen; Teilen des Scans (`Arc`) wäre ein eigener Schritt | [technik.md](technik.md) Abschnitt 1, [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 7 (8) und 9 | offen |
| Filme mit nur einem IDR ergeben einen Teil und laufen einkernig (korrekt, nur langsam) | beschrieben, nicht gemessen | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) 2.4, [wasm-video.md](wasm-video.md) 6 | offen |
| 4K, lange Filme und PS/TS-Dateien nativ mit Threads | nicht gemessen; der Speicher je Thread bei 4K-HEVC ist eine Annahme (etwa das Vierfache) | [technik.md](technik.md) Abschnitt 1, [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) 2.4 | nicht geprüft |
| Native Wanduhr, CPU und RSS der Kette mit Teilen (außer den Messungen in technik.md Abschnitt 1) | bisher nur WASM breit gemessen | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 9 | teilweise gemessen |
| Aufbau eines Embedding-Index: etwa 0,45 s je Frame auf der CPU (nur CPU) | gemessen auf synthetischen Videos | [technik.md](technik.md) Abschnitt 7 und 8 | gemessen, offen |
| Embedding-Suche ist ein exakter Scan, kein ANN; ein Binär-Vorfilter wäre Phase 2, nicht gebaut | nur bei Bedarf vorgesehen | [technik.md](technik.md) Abschnitt 8 | offen |
| `index build` baut den Index im Arbeitsspeicher; Milliarden Frames gehen so nicht (Aufbau in Teilen mit Zusammenführen fehlt); Neue Videos bedeuten Neuaufbau | beschrieben | [technik.md](technik.md) Abschnitt 5 | offen |
| WASM-Tempo von MPEG-2 und 2-Stunden-Läufe in WASM | nur hochgerechnet | [plan-weitere-formate.md](plan-weitere-formate.md) Abschnitt 14, [wasm-video.md](wasm-video.md) 9a | nicht geprüft |

## 3. WASM

| Punkt | Stand | Quelle | Status |
|---|---|---|---|
| Der Skalierer (`scale.rs`, `--downsample`, 224x224 für Embeddings) ist im WASM-Modul nicht angeschlossen; sein Fuel-Bedarf ist dort nicht gemessen | Modul unverändert | [wasm-video.md](wasm-video.md) 3d | offen |
| Fuel-Mehraufwand der neuen Prüfungen (`check_rank_based`, HEVC-Bildzahlprüfung, H.264-TS-Regeln) | nicht gemessen | Arbeitsstand; die Prüfungen selbst: [wasm-video.md](wasm-video.md) 2 und 11 | nicht geprüft |
| Embeddings (SigLIP) laufen nicht in WASM (nur Vergleich fertiger Vektoren). Gründe sind eine Einschätzung, nicht gemessen und nicht ausprobiert: Gewichte 813 MB gegen 64 MiB je Instanz (frische Instanz je Aufruf, Gewichte müssten jedes Mal neu geladen werden); Rechenaufwand je Bild grob zig Milliarden Multiplikationen, also Fuel weit über 2 bis 3·10^9; f32-Summen ohne SIMD, um bitgleich zu bleiben; ob `candle` für `wasm32-unknown-unknown` ohne Importe baut, ist ungeprüft. Denkbar wären Gewichte über `host.read_at`, höhere Grenzen oder ein kleineres, quantisiertes Modell | Konzept: Vektoren kommen von außen (Aufrufer rechnet sie mit der CLI oder einem eigenen Dienst, int8 empfohlen); WASM-Einbau nicht untersucht | [wasm-kern.md](wasm-kern.md) Abschnitt 1 | offen, nicht geprüft |
| Standardgrenzen von ahornblatt (100 Mio. Fuel, 64 MiB) reichen nur für kleine Fälle; nötig 2 bis 3·10^9 Fuel; ein Paket kann Grenzen nur senken (`Limits::stricter`) | gemessen | [wasm-kern.md](wasm-kern.md) Abschnitt 6 | gemessen |
| Einbindung in ahornblatt: vorgebaute Module (nur Quelltext-Pakete), Argument-Schema | offen | [wasm-kern.md](wasm-kern.md) Abschnitt 7 | offen |
| Für die Videokette in ahornblatt nötig: `host.read_at`/`host.len` an eine Nutzerdatei binden, Fuel je Aufruf auf Päckchen abstimmen, Speicherlimit mindestens 64 MiB (1080p geschätzt 100 MiB), Index für PS/TS über 256 MiB ablegen | Liste | [wasm-video.md](wasm-video.md) Abschnitt 8 | offen |
| Teillisten müssen nach `frame` sortiert zusammengeführt werden (HEVC mit offenen GOPs); das muss der Aufrufer tun | beschrieben; `scripts/wasmrun` tut es | [wasm-video.md](wasm-video.md) Abschnitt 11 | offen (Aufrufer) |
| Alles verwerfen, wenn ein Teil abgelehnt wird, und Mehrinstanz-Betrieb (Teile parallel) | in der CLI umgesetzt, in ahornblatt Sache des Aufrufers | Arbeitsstand; CLI-Verhalten: [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) 2.4 | offen |
| Speicherleck von `rust_h264` ohne `std` (kein `Drop` für das no_std-`OnceLock`); deshalb ist `std` immer an; Meldung an den Upstream nicht gemacht | Workaround aktiv | [wasm-video.md](wasm-video.md) Abschnitt 6 („sollte upstream gemeldet werden“); „nicht gemacht“: Arbeitsstand | offen |
| Jeder Aufruf des Kerns baut den Index neu (kein Zustand über Aufrufe); ein gehaltener Index bräuchte eine Host-Erweiterung; Index im Speicher kostet fest etwa 40 Mio. Fuel | beschrieben | [wasm-kern.md](wasm-kern.md) Abschnitt 7 | offen |
| f32-Embeddings sind in WASM teuer (8,6 G Fuel für 100 x 7 200, über 64 MiB); int8 ist der vorgesehene Weg | gemessen | [wasm-kern.md](wasm-kern.md) Abschnitte 6 und 7 | gemessen |
| Speicher voll ist ein Trap statt einer JSON-Fehlermeldung | beschrieben | [wasm-kern.md](wasm-kern.md) Abschnitt 7 | offen |
| Kaltstart in ahornblatt selbst, andere CPUs | nicht gemessen | [wasm-kern.md](wasm-kern.md) Abschnitt 7 | nicht geprüft |

**Änderungen am Fremdprojekt ahornblatt** (`read_at`/`host.len` anbinden, Speicherlimit über 64 MiB, Mehrinstanz, Index-Ablage, Teilliste sortieren, alle Teile verwerfen, wenn einer abgelehnt wird)
werden nur mit ausdrücklicher Zustimmung der Eigentümer vorgenommen (Arbeitsstand); bis dahin bleiben sie offen. In diesem Repository liegt nur die Seite von oxiframe.

## 4. Tests und Belege

| Punkt | Stand | Quelle | Status |
|---|---|---|---|
| Abgleich der PDQ-Hashes mit Metas Referenz (`tests/reference.rs`, 128x128-Toleranz) wurde nie ausgeführt: `THREATEXCHANGE_DIR` war nicht gesetzt. Ob Metas Beispielvideos von der Kette angenommen werden, ist nicht geprüft; die frühere Aussage „bit-identisch zu Metas Referenz, bis auf `test-padded-dimensions`“ gilt für die frühere ffmpeg-Kette | Lauf offen | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 7 (5) und 9, [technik.md](technik.md) Abschnitt 2 | offen |
| Referenztests, die ffmpeg brauchen (`ffmpeg_ref_golden`, `video_*`, `embed_input_equal`, Clip-Erzeugung in `time_base`), überspringen sich ohne ffmpeg im Rumpf und zählen als bestanden; ein grüner Lauf ohne ffmpeg belegt sie nicht | beschrieben | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) (Ergebnis Schritt 7), [technik.md](technik.md) Abschnitt 10 | offen |
| Windows: `FileSource` hat einen `seek_read`-Zweig (`crates/oxiframe-video/src/source.rs`), er wurde aber nicht gebaut und nicht getestet | nicht geprüft | Arbeitsstand; Quelle des Zweigs: [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) 1.2 | nicht geprüft |
| Einheitentests für die POC-Berechnung (`pic_order_cnt_type` 1 und MMCO5) in `check_rank_based` fehlen laut Arbeitsstand; die Prüfung ist an 122 H.264-Vektoren gemessen (0 stumme Abweichungen), aber nicht je Fall einzeln getestet | offen | [plan-weitere-formate.md](plan-weitere-formate.md) Zeile 7 der Etappe-2-Tabelle (Messung); fehlende Tests: Arbeitsstand | offen |
| Die HEVC-Vorsichtsregel zur Slice-Header-Erweiterung (`hevc_slice_header_extension`) lehnt auch gültige Ströme ab (`WPP_*_ericsson`, `EXT_A_ericsson_4`); es gibt keinen Befund, dass sie nötig ist | gemessen | [plan-weitere-formate.md](plan-weitere-formate.md) Etappe 5 Stufe B | offen |
| `unsafe`-Soundness von `third_party/rust_h265` (nur gelesen, kein Miri) | nicht geprüft | [plan-weitere-formate.md](plan-weitere-formate.md) Etappe 5, [wasm-video.md](wasm-video.md) 11 | nicht geprüft |
| Fehlalarm- und Trefferzahlen nur auf vier Filmen (drei animiert) und nur Kinomaterial; LOFO-Stabilitätsbedingungen nicht erfüllt (PDQ 4 Bit, Embeddings 0,015) | gemessen | [kalibrierung.md](kalibrierung.md) Abschnitte 6, 7 und 9.4 | gemessen, offen |
| Offene Fragen der Kalibrierung: Elephants-Dream-Clips zerfallen im Alignment (VFR-Vermutung), dunkle Frames bei eq/noise, Clips bis 2 Frames gegen die Nennzeit versetzt | nicht geklärt | [kalibrierung.md](kalibrierung.md) Abschnitt 9.8 | offen |
| Hashgleichheit SIMD/Legacy nur an 3 Clips geprüft; `sin_det`-Gleichheit nur auf glibc-Linux; SIMD nur auf einem CPU-Typ | beschrieben | [kalibrierung.md](kalibrierung.md) 9.8, [plan-weitere-formate.md](plan-weitere-formate.md) Etappe 4 | nicht geprüft |
| Golden-Clips: Reproduzierbarkeit der Bytes mit anderer ffmpeg-Version: Neuerzeugen verlangt neue Goldens | beschrieben | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 7 (7) | offen |
| `Send + Sync` von `Track` und `hevc::Scan` nur aus den Felddefinitionen geschlossen | nicht geprüft | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 9 | nicht geprüft |

## 5. Roadmap

Aus [Work.md](../Work.md) (Abschnitt 10, Roadmap-Vorschlag) und den Stand-Abschnitten der README/technik:

| Punkt | Stand | Quelle | Status |
|---|---|---|---|
| Alle Schwellen sind unkalibriert (Embedding-Schwelle 0,90, Alignment-Standardwerte); Vorschläge liegen vor (PDQ d <= 31 oder 47, `max_gap` 5, Embedding 0,905), Defaults unverändert | Entscheidung offen | [kalibrierung.md](kalibrierung.md) Abschnitte 5, 9.7, 11.4 | offen |
| Abfrage der Fehlalarmrate nach Dichte (FPR bei dichter Anfrage und großen Indizes): die Kombination „Index 1 s, Anfrage 0,2 s“ ist für die FPR bei großen Indizes nicht gemessen | nicht gemessen | [kalibrierung.md](kalibrierung.md) 11.4 | offen |
| Audio: Chromaprint, CLAP; Sprache: Whisper und Text-Embeddings | fehlen | [Work.md](../Work.md) Abschnitt 5.2 und 10 (Phase 4), [technik.md](technik.md) Abschnitt 14 | offen |
| Video-Embeddings (X-CLIP, InternVideo), Szenenwechsel-Auswahl, Quantisierung außer int8 (Product Quantization, binär) | in der CLI nicht vorhanden (nur Versuchscrate der Studie); Stufe A bis D erledigt: X-CLIP MIT, keine belegte Nutzungsbeschränkung; Videozweig, Textzweig und Prompt-Generator als Versuchscrate `crates/oxiframe-xclip` in candle nachgebaut, Logits und Hidden-State stimmen mit dem Testvektor der Transformers überein (Abweichung höchstens 4,3e-5), Segment 0,71 s (6 Threads) gegen 0,21 s je SigLIP-Frame, 1 gegen n Threads bitgleich (kein Abbruchkriterium erfüllt); Stufe C (Segmentierung, Index mit 512 Dimensionen im vorhandenen Format `OXIEMB01`, Phase, Vergleichsbasis B0 aus gemitteltem SigLIP): Abbruchkriterium Phase nicht erfüllt, Vergleich B0 gegen X-CLIP auf den Testclips nicht entscheidbar; Stufe D (Kalibrierung auf dem Kalibrierkorpus ohne Elephants Dream und 20 Sintel-Clips, 3 Filme, 160 Positive, 36 `samefilm`-Clips, Raster (4, 2) und (8, 4), nur B/32 und ohne Center-Crop, Rechenzeit rund 6 CPU-Stunden über Budget): X-CLIP (4, 2) hat bei FPR cross <= 1e-3 weniger Kopien-Recall als SigLIP je Frame (0,938 gegen 0,994 bei `min_share` 0,1) und `samefilm` sinkt bei Recall >= 0,95 nicht (0,157 gegen 0,148), nach den Bedingungen in Abschnitt 8 des Plans verwerfen; (8, 4) hat `samefilm` 0,056 gegen 0,176, aber nur für Clips mit Segment (Recall über alle Clips 0,69), schlechtere Kategorie-TPR (crop20 -0,32), FPR cross nicht belegt (Wilson 9e-3), also nicht eindeutig; CPU 0,92-fach (4, 2) und 0,46-fach (8, 4) gegen SigLIP; B0 nicht gleich gut (schlechter bei `samefilm`, 2- bis 4-fach teurer bei (4, 2)); B/16 nicht begonnen; Stufe D Nachmessung (2026-12-22, X-CLIP (8, 4) mit Center-Crop auf Teilmenge von 138 Clips, Fremdseite die 3 Filme vollständig): der `samefilm`-Hinweis hält bei (8, 4) gestaucht auf der Teilmenge (0,056 gegen 0,176 bei Recall >= 0,96; Ziel A 0,083 gegen 0,241), mit Crop nur noch gleich 0,056, dort aber FPR cross Clip 0,09; crop20 wird mit Crop deutlich schlechter (TPR 0,083 statt 0,583, Clip-Recall nur Clips mit Segment 0,167 statt 0,917), nicht besser; Crop kostet beim Dekodieren rund das 1,8-fache; Stufe E (Entscheidung durch den Auftraggeber) offen | [Work.md](../Work.md) Abschnitte 5.2 und 7; Machbarkeitsstudie geplant: [plan-video-embeddings.md](plan-video-embeddings.md) | offen |
| Video-Embeddings: X-CLIP (8, 4) gestaucht als zweiter Filter hinter der SigLIP-Suche gegen `samefilm`-Treffer (Kaskade, X-CLIP prüft nur SigLIP-Treffer am von SigLIP gelieferten Versatz; kurze Clips ohne Segment werden durchgelassen) | Stufe 0 ausgeführt (2026-12-23, Offline-Auswertung auf den vorhandenen Vektoren der Stufe D, Reproduktion der Einzelwerte bestanden, 3 Filmfalten, 12 `samefilm`-Fenster): Hauptvariante (G1, A1, tau = H/2) außerhalb der Falte `samefilm` 19 von 108 Paaren bei Recall 0,944 gegen den besten SigLIP-Punkt ohne X-CLIP (Referenz R) 12 Paare bei Recall 0,925, SigLIP bei Ziel A 27 Paare; Abbruchkriterien 2, 3 und 5 ausgelöst (nicht halbiert, Recall-Verlust 7 von 160 = 0,044 > 0,02, 0 von 3 Falten besser); Entscheidung: Plan beenden, Stufe 1 und 2 nicht begonnen; Empfehlung geht an die Kalibrierung von SigLIP (größeres `min_share`), nicht an ein zweites Modell; Grenzen: 12 Fenster, 3 Filme, abhängige Paare, keine kurzen `samefilm`-Clips; die Kaskade bleibt eine optionale, native Zusatzfunktion außerhalb des WASM-Kerns | [plan-xclip-filter.md](plan-xclip-filter.md) Abschnitt 13 | gemessen |
| Duplikate erkennen und beste Fassung behalten (Hauptanwendungsfall, [Work.md](../Work.md) 8.9): Version 1 = bitgleich, Re-Encode, andere Auflösung/Bitrate/Bildrate; Teilkopien nur als Beziehung; Crop/Spiegelung später; "beste Fassung" zählt Bild, Ton und Untertitel (Nutzerentscheidung 2026-12-26, Spurlesung aus Containerangaben, kein Audio-Fingerprint) | Konzept mit Stufen 0 bis 5 geschrieben und um die Nutzerentscheidungen ergänzt (2026-12-26); Stufe 0 (Offline-Auswertung auf den Hash-Caches des Korpus, `examples/dup_stage0.rs`) ausgeführt, ohne Commit: 0 falsche Kanten und 0 falsch-entbehrlich in allen Läufen, aber K2/K3-Kantenrecall nur 71 % bei 1 s / 1 s (Abnahme >= 95 % nicht erfüllt; Ursachen PAL-Tempo bei 1 s Abtastung und Randdefinition der Abdeckung), 98 % bei 0,2 s / 0,2 s; Planänderung vorgeschlagen und entschieden (dichte Bestätigung, Randtoleranz, Logo = Beziehung); Stufe 1 umgesetzt, ungepusht (`oxiframe-core::dup`, 28 Tests, `examples/dup_stage1.rs`, `scripts/make-fullength-variants.sh`): auf 30 Volllängen-Fassungen von 4 Filmen 0 falsch-entbehrlich, K4 5/5 und Logo 2/2 als Beziehung, Bericht unabhängig von Threads und Reihenfolge, aber nur 20 von 23 Fassungen gruppiert (Kriterium nicht erfüllt: Abdeckung dicht an 0,9, variable Bildrate); Spurlesung nur mit ffprobe geprüft; Stufe 4 hängt am Bestandsscan | [plan-duplikate.md](plan-duplikate.md) | teilweise gemessen |
| Phase 5: Score (logistische Regression auf gelabelten Paaren), Beziehungstyp | nicht begonnen | [Work.md](../Work.md) Abschnitt 10 | offen |
| Phase 6: Herkunftsgraph | nicht begonnen | [Work.md](../Work.md) Abschnitt 10 | offen |
| Phase 7: Anwendungen (Suche, Diff-Ansicht, Monitoring, Rechte) | nicht begonnen | [Work.md](../Work.md) Abschnitt 10 | offen |
| Alignment-Grenzen: Gewichtung und Steigung können in seltenen Fällen echte Segmente verschlucken; bei extremem Rauschen sinkt das Gewicht echter Paare | gemessen | [technik.md](technik.md) Abschnitt 14 | offen |
| Mehr gelabelte Paare und Realmaterial für die Kalibrierung (Handy, Streams, Screenrecordings, mehrfach kodiert) | Quelle der Paare ungeklärt | [Work.md](../Work.md) Abschnitt 11, [kalibrierung.md](kalibrierung.md) Abschnitt 7 | offen |
| Datenschutzkonzept bei Videos mit Personen (DSGVO, Löschkonzept) | fehlt | [Work.md](../Work.md) Abschnitt 9 und 11 | offen |
| Skalierung PDQ-Aufbau in Teilen, Bestände über den Arbeitsspeicher hinaus | fehlt | [technik.md](technik.md) Abschnitt 5 | offen |

## 6. Entscheidungen

| Frage | Stand | Quelle |
|---|---|---|
| Dekodierweg: ffmpeg als Bibliothek oder Unterprozess? | entschieden: keines von beiden, eigene Rust-Kette; umgesetzt (Schritte 1 bis 8) | [Work.md](../Work.md) Abschnitt 11, [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) |
| `--downsample` und Embedding-Skalierung: A (eigener Lanczos, Hashes ändern sich), B (ffmpeg-Skalierer bitgleich), C (streichen) | entschieden: B (2026-12-17), umgesetzt | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 8 (1) |
| Standard-Threads: `min(Kerne, 8)`, bei über 1080p höchstens 4 | entschieden und umgesetzt (Empfehlung „parallel als Standard“ befolgt) | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 8 (3), [technik.md](technik.md) Abschnitt 1 |
| Alte Embedding-Indizes: warnen oder verweigern | gegenstandslos: Vektoren alt gegen neu bitgleich, Indizes und Caches bleiben gültig | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 8 (2) und „Ergebnis Schritt 6“ |
| Zeitpunkt der Umstellung (vor oder nach dem Bestandsscan) | umgestellt, der Scan fehlt weiter (Abschnitt 1) | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 8 (4) |
| Nächste Formatetappe nach dem Bestand (Empfehlung: H.264 in TS/M2TS) | H.264 in TS gebaut (Etappe 6); weitere Reihenfolge offen und hängt am Bestandsscan | [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 4 (Reihenfolge), [plan-weitere-formate.md](plan-weitere-formate.md) Etappe 6 |
| Merge-Distanz (Zusammenfassen gleicher Frames) | Standard bleibt aus (gemessen) | [kalibrierung.md](kalibrierung.md) Abschnitt 9.5 |
| Hauptanwendungsfall festlegen (Duplikate, Rechte, Forensik, Suche) | entschieden (2026-12-26): Duplikate zuerst; Rechte und Forensik bauen später darauf auf; Konzept: [plan-duplikate.md](plan-duplikate.md) | [Work.md](../Work.md) Abschnitt 11 |
| Bit-Kompatibilität mit Metas vPDQ (Hash-Austausch) oder eigene Variante | Bitkompatibilität ist umgesetzt; ob sie nötig ist, ist in [Work.md](../Work.md) Abschnitt 11 noch als Frage offen | [Work.md](../Work.md) Abschnitt 11, [technik.md](technik.md) Abschnitt 2 |
| Erwartete Datenmenge und Wahl von Index und Quantisierung | offen | [Work.md](../Work.md) Abschnitt 11 |
| Welche Embedding-Modelle (Lizenz, Hardware, Inferenz in Rust) | SigLIP base-patch16-224 mit candle in Rust ist im Einsatz; Modellwahl nicht abschließend entschieden | [Work.md](../Work.md) Abschnitt 11, [technik.md](technik.md) Abschnitt 7 |
| Früherer Branch `rust-decoder` (Commit `a0e1177`) | entschieden (2026-12-16): nicht übernehmen, auf main zurückgenommen (Revert `a935d1e`); Branch gelöscht, Commits in der Historie | [technik.md](technik.md) Abschnitt 14 (Hinweis) |
