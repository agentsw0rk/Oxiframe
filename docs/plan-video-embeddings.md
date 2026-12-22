# Plan: Machbarkeitsstudie Video-Embeddings pro Segment

Stand 2026-12-18, Branch `main` (@ 102c2d1). Das ist ein Konzept ohne Messungen. Im Repo wurde nur diese Datei angelegt (dazu je ein Verweis in
[offen.md](offen.md) und [README.md](README.md)). Es wurde kein Modell heruntergeladen und nichts ausgeführt; die Angaben zu den Kandidaten
stammen aus Seitentext und Metadaten (Hugging-Face-API, Modellkarten, GitHub-Seiten) und aus dem Lesen der lokal vorhandenen Crates.

Kennzeichnung: **[gelesen]** = in Quelltext, Metadaten oder Modellkarte gelesen; **[gemessen]** = Zahl aus einem Dokument dieses Repos;
**[geschätzt]** = Rechnung oder Einschätzung ohne Messung; **nicht geprüft** = unbekannt, keine Aussage in beide Richtungen.

Bereich Technik, Karte: [README.md](README.md). Offene Punkte: [offen.md](offen.md) Abschnitt 5 (Zeile „Video-Embeddings“).

## Inhalt

1. [Ziel und Nicht-Ziele](#1-ziel-und-nicht-ziele)
2. [Ausgangslage](#2-ausgangslage)
3. [Kandidaten](#3-kandidaten)
4. [Hypothesen, Messfragen, Metriken, Datenbasis](#4-hypothesen-messfragen-metriken-datenbasis)
5. [Stufen und Abbruchkriterien](#5-stufen-und-abbruchkriterien)
6. [Aufwand und Ressourcen](#6-aufwand-und-ressourcen)
7. [Risiken und offene Fragen](#7-risiken-und-offene-fragen)
8. [Entscheidungsvorlage](#8-entscheidungsvorlage)
9. [Quellen](#9-quellen)
10. [Ergebnis](#10-ergebnis)

## 1. Ziel und Nicht-Ziele

**Ziel.** Klären, ob ein Video-Embedding je Segment von wenigen Sekunden (Modelle wie X-CLIP, InternVideo2, VideoMAE; zum Vergleich
ViSiL) gegenüber SigLIP je Frame einen messbaren Mehrwert für Oxiframe bringt, und ob ein solches Modell ohne Python in Rust läuft
(candle wie heute oder ein ONNX-Weg). WASM-Fähigkeit ist ein Pluspunkt, kein Muss. Grundlage ist das Konzept in
[Work.md](../Work.md) Abschnitt 5.2 (Tabellenzeile „Video: X-CLIP, InternVideo pro Segment, Bewegung / Handlung“), 5.3 (Segment-Vektoren
einzeln indexieren, kein Mittelwert je Video) und 7 (Segment- statt Frame-Vektoren als Gegenmaßnahme gegen Speicherbedarf).

**Ergebnis der Studie** ist eine Entscheidung mit Zahlen: weiterverfolgen (dann eigener Umsetzungsplan), zurückstellen oder verwerfen.

**Nicht-Ziele.**

- Kein Produktionseinbau: keine neue CLI-Option, kein neues Indexformat auf `main`, keine Änderung an Defaults, `OXIEMB01` oder den
  `.emb`-Caches. Versuchscode liegt auf einem eigenen Branch oder als `examples/`-Programm und wird nach der Entscheidung bewertet.
- Kein Ersatz von PDQ oder SigLIP. Ein Segmentvektor käme höchstens als drittes, getrennt gehaltenes Signal hinzu
  ([Work.md](../Work.md) Abschnitt 6.1).
- Kein Training und kein Feintuning. Gewichte werden so genutzt, wie sie veröffentlicht sind.
- Kein Python, auch nicht zur Erzeugung von Referenzwerten (siehe Stufe B).
- Keine Text-zu-Video-Suche. Der Textzweig von X-CLIP wird höchstens für den Referenzvergleich gebraucht (Stufe B).

## 2. Ausgangslage

**Was es heute gibt** [gelesen, `src/embed.rs`, `src/embindex.rs`, [technik.md](technik.md) Abschnitte 7 und 8]:

- `Embedder` (`src/embed.rs`) lädt `model.safetensors` von `google/siglip-base-patch16-224` (Apache-2.0) mit candle 0.11.1
  (`candle_transformers::models::siglip`), nur CPU. Eingabe: Bilder 224×224, die die Videokette `oxiframe-video` liefert (ffmpegs Lanczos
  nachgebaut, Stauchen ohne Seitenverhältnis), Normierung `p / 127,5 - 1`. Ausgabe: L2-normierter Vektor, `DIMENSIONS = 768`.
  `model_id` ist FNV-1a-128 über die Gewichtsdatei.
- `FrameEmbedding { seconds, vector }` (`oxiframe_core::embed`) ist die Einheit für Vergleich, Cache und Index. `embed_video_with`
  erzeugt ein Embedding je `seconds_per_frame` (Standard 1 s).
- `OXIEMB01` (`src/embindex.rs`): Kopf 64 Byte mit `dim`, `dtype` (f32 oder int8) und `model_id`; Metadaten 16 Byte je Vektor
  (Sekunden f64, Video u32, Skala f32); je Video ein Abtastabstand `step`. `EmbIndexWriter::add_video(name, step, &[FrameEmbedding])`,
  `EmbIndex::check_model`, `query_video` und `query_video_aligned` (Alignment über `align_pairs` mit `AlignConfig`).
  `MAX_DIM = 65 536`. Der Index prüft die Modellkennung, nicht die Bedeutung der Zeitstempel.
- Folgerung für die Studie [geschätzt]: Ein Segmentvektor passt formal in dieselbe Struktur (`seconds` = Segmentanfang, `step` =
  Segmentabstand, `dim` = 512 bei X-CLIP). Ob Alignment und `max_gap`/`offset_tolerance` bei einem Raster von 2 bis 4 s sinnvoll
  arbeiten, ist nicht geprüft und gehört zu Stufe C.

**Was SigLIP je Frame kann** [gemessen, [kalibrierung.md](kalibrierung.md) Abschnitte 3, 4 und 7, Blender-Korpus, Qualitätsstufe 50]:

- Frame-Ebene bei Schwelle 0,90: TPR 0,789, FPR gegen fremde Filme 1,8e-3; 0,905 erfüllt das FPR-Ziel 1e-3 (TPR 0,766).
- Je Kategorie bei 0,90: copy 0,933, eq 0,903, pal (Tempo 1,0427) 0,904, crop10 0,893, scale50 0,876, crop20 0,803, crf35 0,740,
  hflip 0,737, logo 0,701, combo_b (hflip+eq+logo) 0,430. Crop und Spiegelung findet SigLIP zu einem großen Teil, PDQ nicht.
- Clip-Ebene bei 0,90 / `min_share` 0,1: Recall 0,975, FPR fremd 0 von 744 Paaren (obere Wilson-Grenze 0,0051).
- Alignment (1-s-Raster) bei 0,90: Recall 0,86 bis 0,87, Startfehler Median 0,24 bis 0,30 s, p95 1,1 bis 1,2 s.
- Synthetische Testclips ([technik.md](technik.md) Abschnitt 7): Re-Encode 0,92 bis 0,97, Crop 0,94 bis 0,97, Spiegelung 0,98 bis
  0,99, fremdes Video 0,65 bis 0,69.

**Was SigLIP je Frame nicht kann oder schlecht kann** [gemessen, dieselben Abschnitte]:

- **Gleicher Film, andere Szene:** FPR innerhalb des Films 0,203 auf Frame-Ebene bei 0,90; 15 % der `samefilm`-Paare melden auf
  Clip-Ebene einen Treffer (0,063 bei `min_share` 0,3); im Alignment 15 falsche Segmente auf 192 `samefilm`-Paaren bei 0,90.
  SigLIP erkennt „gleicher Film, ähnliche Szene“, nicht nur Kopien.
- **Kombinationen und starke Kompression:** combo_b 0,430, crf35 0,740, logo 0,701.
- **Schwarz- und Flächenbilder:** ohne PDQ-Qualitätsfilter erreicht keine Schwelle FPR 1e-3 (FPR fremd 1,1 % selbst bei 0,995).
- **Kosten:** etwa 0,45 s CPU je Frame; der Filmindex der Kalibrierung (2923 Frames) brauchte etwa 45 min.
- **Keine Bewegungsinformation:** Ein Frame-Vektor sieht keine Bewegung. Ob das für den Anwendungsfall eine Lücke ist, ist offen
  (Abschnitt 7).

**Vorbehalte der Datenbasis** ([kalibrierung.md](kalibrierung.md) Abschnitt 7): vier Filme, drei animiert, nur Kinomaterial; Embedding-
Teilmenge mit 24 Clips je Kategorie; LOFO-Stabilität für Embeddings knapp nicht erfüllt (0,015).

## 3. Kandidaten

Alle Angaben [gelesen] aus Hugging-Face-Metadaten (`/api/models/<id>?blobs=true`, `config.json`, `preprocessor_config.json`) und
Modellkarten vom 2026-12-18, sofern nicht anders markiert. „Größe“ ist die Größe der Gewichtsdatei im Repo (enthält bei X-CLIP auch den
Textzweig).

| Modell (Repo) | Lizenz | Größe | Eingabe | Ausgabe | Format | Weg nach Rust | Training (Daten) |
|---|---|---|---|---|---|---|---|
| X-CLIP B/32, 8 Frames (`microsoft/xclip-base-patch32`) | MIT (Modellkarte), nicht gated | 786 MB `model.safetensors` (f32) | 8 Frames 224×224, Patch 32, ImageNet-Mittelwert/Streuung, Resize kurze Seite + Center-Crop | 512 (`projection_dim`) | safetensors und `pytorch_model.bin` | candle: CLIP-ViT liegt vor (`models::clip`), X-CLIP-Teile (Message-Token je Frame, Multi-frame Integration Transformer mit 1 Schicht, Prompt-Generator) fehlen; Nachbau nötig. ONNX: kein offizieller Export gefunden | Kinetics-400, „fully-supervised“ |
| X-CLIP B/16, 8 Frames (`microsoft/xclip-base-patch16`) | MIT, nicht gated | 780 MB safetensors | wie oben, Patch 16 | 512 | safetensors, bin | wie oben | Kinetics-400 (laut Repo-Name/Karte, Karte nicht einzeln geprüft) |
| X-CLIP B/16, 32 Frames (`microsoft/xclip-base-patch16-zero-shot`) | MIT, nicht gated | 780 MB safetensors | 32 Frames, Patch 16 | 512 | safetensors, bin | wie oben | nicht geprüft |
| InternVideo2 Stage2 1B, f4 (`OpenGVLab/InternVideo2-Stage2_1B-224p-f4`) | Apache-2.0 (Metadaten), **gated**: Zustimmung „not use the model to conduct experiments that cause harm to human subjects“ | 2,82 GB `.pt` | laut Name 224p, 4 Frames (Bedeutung des Namens auf der Karte nicht erklärt) | nicht geprüft | PyTorch-Pickle (`.pt`) | candle: kein Modell vorhanden; `candle_core::pickle` liest `.pth` ohne Python; Nachbau eines 1B-ViT mit eigener Architektur nötig | nicht geprüft |
| InternVideo2 S14/B14/L14 destilliert (`OpenGVLab/InternVideo2_distillation_models`) | **keine Lizenzangabe, keine Modellkarte** | B14 etwa 180 bis 205 MB, S14 etwa 47 bis 58 MB, L14 etwa 620 bis 655 MB je Variante | laut Dateinamen 8 Frames (`_f8`) | nicht geprüft | `pytorch_model.bin` (Pickle) | wie oben | nicht geprüft |
| ViCLIP (`OpenGVLab/ViCLIP`, `ViCLIP-B-16-hf`) | MIT (ViCLIP, gated mit derselben Zustimmung); `-hf`-Variante ohne Lizenzangabe | B/16-hf 598 MB safetensors; L 4,1 GB `.pth` | nicht geprüft | nicht geprüft | safetensors (`-hf`) bzw. `.pth`; Repo enthält eigenen Python-Modellcode | Nachbau nötig | InternVid-10M-FLT |
| VideoMAE Base (`MCG-NJU/videomae-base`) | **CC-BY-NC-4.0** (nicht kommerziell) | 377 MB safetensors | 16 Frames 224×224, Patch 16, Tubelet 2 | 768 Token-Merkmale, kein trainierter Ähnlichkeitsvektor (selbstüberwacht) | safetensors | candle: kein `conv3d`; Tubelet 2 lässt sich wie in `qwen3_vl/conv3d_temporal_2.rs` mit zwei `conv2d` nachbilden [gelesen] | nicht geprüft |
| ViSiL (`MKLab-ITI/visil`) | Apache-2.0 (Repo) | nicht geprüft | ResNet- oder I3D-Merkmale je Frame | **kein Vektor**: Ähnlichkeitswert je Videopaar | TensorFlow-1-Checkpoint (`ckpt.zip`), PyTorch-Version separat | Nachbau nötig; als Index-Signal ungeeignet (paarweise) | nicht geprüft (Lizenz der Gewichte nicht geprüft) |

**Laufzeitwege** [gelesen]:

- **candle 0.11.1** (im Projekt): Modelle `siglip`, `clip`, `vit`, `dinov2`, `qwen3_vl` u. a.; **kein** Videomodell (kein X-CLIP, VideoMAE,
  InternVideo). `candle_core` hat `conv1d`/`conv2d`, kein `conv3d`, dazu `npy.rs` (liest `.npy`) und `pickle.rs` (liest PyTorch-`.pth`).
  Laut README „WASM support, run your models in a browser“ (Demos: Whisper, LLaMA2, T5, SAM, BLIP u. a.).
- **tract** (sonos, Apache-2.0/MIT): lädt ONNX und NNEF, läuft laut README „in the browser via WebAssembly“. Abdeckung der für X-CLIP
  nötigen Operatoren: nicht geprüft. Ohne ONNX-Datei nutzlos, und ein Export bräuchte PyTorch (Python), ist also ausgeschlossen, solange
  niemand eine ONNX-Datei veröffentlicht.
- **ort** (Bindings an Microsofts ONNX Runtime, C++): Version 2.0.0-rc.15; WASM-Unterstützung auf der Repo-Seite nicht beschrieben.
  Bringt eine native C++-Bibliothek in die Kette, was dem Ziel „reines Rust“ widerspricht. Nicht empfohlen.

**Empfehlung.**

1. **X-CLIP B/32, 8 Frames** als Hauptkandidat: MIT, nicht gated, safetensors vorhanden, CLIP-ViT-Basis in candle vorhanden, kleinster
   Rechenaufwand je Segment (49 Patches je Frame statt 196 bei SigLIP B/16), und es gibt einen veröffentlichten Referenzwert ohne Python
   (Stufe B). Schwäche: trainiert auf Handlungsklassen (Kinetics-400), also auf Invarianz innerhalb einer Klasse, nicht auf Kopienerkennung.
2. **X-CLIP B/16, 8 Frames** als zweiter Lauf mit demselben Code (nur andere Konfiguration), um zu sehen, ob die feinere Auflösung bei Crop,
   Logo und crf35 hilft.

Nicht empfohlen für diese Studie: InternVideo2 und ViCLIP (gated, Pickle-Formate, eigene Architektur, Lizenz der destillierten Modelle
unklar), VideoMAE (nicht kommerziell, kein Ähnlichkeitsvektor), ViSiL (paarweiser Score, kein Index-Vektor, TF1). Diese können nach einem
positiven Ergebnis neu bewertet werden.

**Pflicht-Vergleichsbasis ohne neues Modell (B0):** Mittelwert der SigLIP-Vektoren über dasselbe Segment (L2-normiert). Erst wenn X-CLIP
diese Basis schlägt, ist ein eigenes Videomodell begründet; sonst genügt ein Segmentvektor aus vorhandenen Embeddings.

## 4. Hypothesen, Messfragen, Metriken, Datenbasis

### 4.1 Hypothesen

| # | Hypothese | Wie geprüft |
|---|---|---|
| H1 | Ein Segmentvektor senkt die Treffer „gleicher Film, andere Szene“ (`samefilm`) gegenüber SigLIP je Frame, bei gleichem Recall auf Kopien. | FPR same und falsche Segmente auf `samefilm` bei gleicher TPR wie SigLIP 0,90 |
| H2 | Er erkennt Kopien mit anderem Bildausschnitt (crop10/20, pad43, scale50) mindestens so gut wie SigLIP. | TPR je Kategorie |
| H3 | Er ist robust gegen Tempoänderung (pal 1,0427; fps15), obwohl das Segment dann andere Bildzeitpunkte enthält. | TPR pal, fps15 |
| H4 | Er hilft bei Kombinationen und Kompression (combo_b, crf35, logo), wo SigLIP am schwächsten ist. | TPR je Kategorie |
| H5 | Spiegelung (hflip) bleibt erkannt. | TPR hflip |
| H6 | Fehlalarme gegen fremde Filme bleiben bei FPR <= 1e-3 mit vertretbarer Schwelle. | FPR cross, Wilson-Grenze |
| H7 | Schwarz-, Fade- und Flächensegmente sind einander nicht ähnlich (oder lassen sich ohne PDQ-Filter erkennen). | FPR auf `synthetic` und Anfang/Abspann, mit und ohne PDQ-Qualitätsfilter |
| H8 | Bei gleichem Speicher (Bytes je Sekunde Video) liefert der Segmentindex mindestens den Clip-Recall von SigLIP mit 1-s-Raster. | Clip-Recall bei gleichem Indexbudget |

H1 ist die Kernfrage; scheitert sie und H4, gibt es keinen Grund für ein Videomodell (Abschnitt 8).

### 4.2 Metriken

Wie in [kalibrierung.md](kalibrierung.md) Abschnitt 1, damit die Zahlen direkt neben SigLIP stehen:

- **Segment-Ebene** (statt Frame-Ebene): TPR = bester Treffer überlappt die Wahrheit um mindestens die halbe Segmentlänge; FPR cross =
  bester Treffer in fremdem Film; FPR same = im eigenen Film außerhalb Wahrheit ±10 s. Schwellenraster 0,800 bis 0,995 in 0,005.
- **Clip-Ebene:** positiv, wenn max(Query-in-Target, Target-in-Query) >= `min_share` (0,05 bis 0,5).
- **Alignment:** Recall, Startfehler (Median, p95), falsche Segmente auf Negativen und auf `samefilm`.
- **Ziel A** (kleinste Schwelle mit FPR cross <= 1e-3, obere Wilson-Grenze <= 3e-3) und **max F1**, je Kategorie; **LOFO** mit
  Verschiebung <= 0,01.
- **Kosten:** CPU-Sekunden je Sekunde Video, Spitzen-RAM, Indexbytes je Sekunde Video; f32 und int8.
- **Determinismus:** größte Abweichung je Vektorkomponente und der Kosinus-Ähnlichkeit zwischen Läufen mit 1 und n Threads.

Vergleich immer dreifach: SigLIP je Frame (vorhandene Zahlen, neu gerechnet auf derselben Teilmenge), B0 (SigLIP-Mittelwert je Segment),
X-CLIP je Segment.

### 4.3 Datenbasis

- **Kalibrierkorpus** (`scripts/make-corpus.sh`, Seed 1, Teilmenge `emb=1`): 240 Positive (6 Basis-Clips je Film zu 6, 15 oder 30 s, 10
  Varianten: copy, eq, pal, crop10, scale50, crop20, crf35, hflip, logo, combo_b), 48 `samefilm`, 6 `synthetic`, Filmindex aus vier
  Blender-Filmen (Tears of Steel, Elephants Dream, Big Buck Bunny, Sintel). Liegt lokal unter `testdata/corpus/`, nicht im Git.
- **Testclips** (`testdata/`, **nicht im Repo**: `.gitignore` schließt `/testdata/*` aus, im Git liegt nur `.gitkeep`): `orig.mp4`, `clip.mp4`, `crop.mp4`,
  `flip.mp4`, `reenc.mkv`, `other.mp4` für schnelle Rauchtests der Kategorien Crop, Reenc, Flip und fremd. `scripts/run-tests.sh` (`ensure_videos`) erzeugt sie bei Bedarf mit ffmpeg [gelesen]: `orig` aus der Quelle `mandelbrot`,
  `other` aus `life` (je 320×240, 20 s), `clip` = 8 s ab 5 s aus `orig`, `flip` = hflip, `crop` = 80 % Zuschnitt, `reenc` = H.264 mit crf 38. Die Clips unter `/work/oxiframe/testdata` (Stufen B und C) stimmen damit nicht überein [gemessen]:
  640×360, `crop.mp4` 384×216, `reenc.mkv` HEVC 320×180; ihr Erzeugungsbefehl ist nicht belegt (nicht geprüft). Die Clips im Arbeitsbaum von `main` (`testdata/`) haben die Maße des Skripts (320×240, `crop` 256×192) [gemessen].
  Alle sind synthetisch (Mandelbrot-Zoomfahrt, Game of Life; bei den Clips unter `/work/oxiframe/testdata` am Standbild gesehen), kein Realmaterial. `scripts/make-golden.sh` gibt es in diesem Zweig nicht.

**Grenzen der Datenbasis.**

- 6-s-Clips enthalten bei 4-s-Segmenten mit 2-s-Abstand nur 2 Segmente; die effektive Stichprobe je Kategorie bleibt 24 Clips.
- Es gibt **keine Variante „Schnitt“** (umgestellte, gekürzte oder eingefügte Szenen), keine Zeitlupe, keine Rückwärtswiedergabe und
  kein Tempo außer 1,0427 und fps15. Für diese Fälle müsste `scripts/make-corpus.sh` erweitert werden (eigene Entscheidung; das Skript
  nutzt ffmpeg zur Korpuserzeugung, nicht zur Laufzeit).
- Drei von vier Filmen sind animiert, kein Handy-, Stream- oder Screenrecording-Material ([kalibrierung.md](kalibrierung.md) Abschnitt 7).
  Bewegungsmerkmale aus Kinetics-400 (Menschen, Handlungen) passen schlecht zu Blender-Animation; ein negatives Ergebnis wäre daher nur
  für diese Datenbasis belastbar.
- Die Zahl der Negative (744 Clip/Film-Paare ohne `samefilm`) reicht für die Clip-Ebene nicht, um FPR 1e-3 mit Wilson-Grenze 3e-3 zu
  belegen.

## 5. Stufen und Abbruchkriterien

Jede Stufe endet mit einem kurzen Eintrag im Abschnitt [Ergebnis](#10-ergebnis). Ein erfülltes Abbruchkriterium beendet die Studie mit
Begründung; die folgenden Stufen entfallen.

### Stufe A: Recherche und Lizenz (S, 0,5 bis 1 Tag)

- Lizenz von Modell **und** Trainingsdaten (Kinetics-400; Herkunft der Videos und Nutzungsbedingungen der Daten für ein abgeleitetes
  Modell: nicht geprüft) gegen den Hauptanwendungsfall abgleichen ([Work.md](../Work.md) Abschnitt 11, noch offen).
- Architektur von X-CLIP aus dem Quelltext von `modeling_x_clip.py` (Transformers, nur lesen) und dem Original
  (`microsoft/VideoX`, `X-CLIP`) auflisten: welche Schichten über CLIP hinausgehen, welche Gewichtsnamen, welche Vorverarbeitung.
- `model.safetensors`-Kopf (nur die JSON-Kopfzeile, wenige KB über HTTP-Range) lesen und Tensor-Namen und Formen festhalten.
- SHA-256 der Gewichte festhalten. Laut Hugging-Face-Metadaten (Revision `a2e27a78a2b5d802e894b8a1ef14f3a8ce490963`) hat
  `microsoft/xclip-base-patch32/model.safetensors` die SHA-256 `abf286e8cdd0612761c3e42d3a55eca998382dfa67a04a0f3fdcdfa4f150cdbb`
  (786 414 772 Byte); nicht gegen die Datei geprüft. Zur Kontrolle der Methode: dieselbe Abfrage liefert für SigLIP genau die Summe
  in `scripts/fetch-model.sh`.

**Abbruch:** Lizenz von Modell oder Daten schließt den Anwendungsfall aus, oder die Architektur braucht Operationen, die candle nicht hat und
die sich nicht aus vorhandenen nachbilden lassen.

### Stufe B: Modell läuft in Rust, numerischer Abgleich (M, 4 bis 7 Tage)

- Nachbau des Videozweigs von X-CLIP in candle (`examples/` oder eigener Branch), aufbauend auf `candle_transformers::models::clip`.
  Modell laden wie `Embedder::load`: Datei lesen, FNV-1a-128 als `model_id`, `VarBuilder::from_buffered_safetensors`.
- **Abgleich ohne Python.** Eine Python-Referenz wird nicht erzeugt (Python ist im Projekt verboten). Wege:
  1. **Veröffentlichter Testvektor** [gelesen]: Der Integrationstest von Transformers (`tests/models/x_clip/test_modeling_x_clip.py`,
     `test_inference`) nutzt `microsoft/xclip-base-patch32`, die Eingabe `eating_spaghetti_8_frames.npy` aus dem Dataset
     `hf-internal-testing/spaghetti-video` und die Texte „playing sports“, „eating spaghetti“, „go shopping“ und erwartet
     `logits_per_video = [[14.0181, 20.2771, 14.4776]]` mit Toleranz 1e-3. Ein zweiter Test (`test_inference_interpolate_pos_encoding`,
     Eingabe 180×180) erwartet für `vision_model_output.last_hidden_state[0, :3, :3]` die Werte
     `[[0.0126, 0.2109, 0.0609], [0.0448, 0.5862, -0.1688], [-0.0881, 0.8525, -0.3044]]` (Toleranz 2e-4). `.npy` liest
     `candle_core::npy`; den Tokenizer liefert das Rust-Crate `tokenizers` (steht schon in `Cargo.lock`). Der Logit-Test deckt
     Videozweig, MIT, Prompt-Generator und Textzweig zusammen ab; dafür müssen Textzweig und Prompt-Generator mitgebaut werden.
     Größe der `.npy`-Datei und genaue Vorverarbeitung im Test (Resize, Crop): nicht geprüft.
  2. **Rust-Selbstkonsistenz:** gleiches Segment einzeln und im Stapel, 1 und n Threads, f32 gegen int8 im Index; Spiegelung,
     Re-Encode und Crop auf den Testclips müssen höhere Ähnlichkeit ergeben als `other.mp4`.
  3. **Plausibilität am Inhalt:** Logits der drei Texte für das Spaghetti-Video in der richtigen Reihenfolge (folgt aus 1.).
- **Offene Lücke:** Für `video_embeds` selbst gibt es keinen veröffentlichten Referenzwert; geprüft wird er nur indirekt über die Logits.
  Für X-CLIP B/16 ist kein Testvektor bekannt (nicht geprüft); dort bleibt nur die Selbstkonsistenz und der gemeinsame Code mit B/32.
- Tempo und Speicher je Segment messen (Release, CPU, gleiche Maschine wie die SigLIP-Zahl 0,45 s je Frame).

**Abbruch:** Logits weichen nach Fehlersuche (begrenzt auf 2 Tage) um mehr als 1e-2 ab, oder ein Segment kostet mehr als das Achtfache
eines SigLIP-Frames (dann kein Kostenvorteil gegenüber 8 SigLIP-Frames), oder die Vektoren sind zwischen 1 und n Threads nicht bis auf
eine Kosinus-Abweichung von 1e-4 gleich.

### Stufe C: Segmentierung und Index-Raster (S bis M, 2 bis 4 Tage)

- **Segmentdefinition:** Länge L in {2, 4, 8} s, Abstand H in {L/2, L}; 8 Frames gleichmäßig im Segment (bei L = 4 s also 2 fps).
  Bildauswahl über die vorhandene Videokette; die Zeitstempel kommen wie bei SigLIP aus der PTS-Zeitbasis.
- **Vorverarbeitung:** X-CLIP erwartet Resize der kurzen Seite und Center-Crop mit ImageNet-Mittelwert/Streuung; Oxiframe staucht heute
  auf 224×224. Beide Varianten messen (Stauchen kann Crop-Robustheit ändern; Center-Crop schneidet bei 16:9 Bildrand ab).
- **Index:** Segmentvektoren als `FrameEmbedding` (Sekunden = Segmentanfang) in einen eigenen `OXIEMB01`-Index mit `dim` 512 und eigener
  `model_id` schreiben, nur auf dem Versuchsbranch; kein neues Format. Prüfen, ob `query_video_aligned` mit `step` = H brauchbare
  Segmente liefert (Toleranz >= Abtastabstand, wie die CLI bereits warnt).
- **Phase:** Anfrage- und Indexsegmente liegen nicht phasengleich (vgl. den Phasenfehler des 0,2-s-Rasters bei PDQ,
  [kalibrierung.md](kalibrierung.md) Abschnitt 9.1). Messen: Ähnlichkeit in Abhängigkeit vom Versatz 0 bis H/2 auf `copy`-Clips.

**Abbruch:** Ähnlichkeit einer exakten Kopie fällt bei einem Versatz von H/2 unter die Schwelle, die für FPR cross <= 1e-3 nötig ist
(dann bräuchte der Index ein so dichtes Raster, dass der Speichervorteil verschwindet), oder B0 ist auf den Testclips nicht schlechter als
X-CLIP.

### Stufe D: Kalibrierung gegen SigLIP (M, 3 bis 5 Tage, davon viel Rechenzeit)

- Eval-Lauf auf der Teilmenge `emb=1` wie [kalibrierung.md](kalibrierung.md) Abschnitt 3, für SigLIP je Frame, B0 und X-CLIP (B/32, dann
  B/16), mit und ohne PDQ-Qualitätsfilter. Ein Eval-Lieferant für Segmente passt zur Trennung in `src/eval.rs` (Lieferant gegen Auswertung,
  [technik.md](technik.md) Abschnitt 12); Umsetzung nur auf dem Versuchsbranch.
- Ausgabe: Tabellen wie in [kalibrierung.md](kalibrierung.md) Abschnitt 3 (je Kategorie, Ziel A, max F1, LOFO, Alignment) plus Kosten
  und Indexbytes je Sekunde.

**Abbruch:** keine (Stufe D liefert die Zahlen für Stufe E). Nur bei Rechenzeit über dem Budget in Abschnitt 6 wird auf B/32 beschränkt.

### Stufe E: Entscheidung (S, 0,5 Tage)

Bewertung nach Abschnitt 8, Eintrag im Abschnitt Ergebnis und in [offen.md](offen.md). Bei „weiterverfolgen“ folgt ein eigener
Umsetzungsplan (Format, CLI, Cache, Versionierung); er ist nicht Teil dieser Studie.

## 6. Aufwand und Ressourcen

| Größe | Wert | Art |
|---|---|---|
| Aufwand gesamt | etwa 10 bis 17 Arbeitstage (A 1, B 4 bis 7, C 2 bis 4, D 3 bis 5, E 0,5) | geschätzt |
| Gewichte X-CLIP B/32 | 786 MB f32 (Video- und Textzweig) | gelesen |
| Gewichte X-CLIP B/16 | 780 MB f32 | gelesen |
| RAM beim Laden | heute liest `Embedder::load` die ganze Datei und baut daraus die Tensoren (Datei plus Tensoren im Speicher); für X-CLIP also rund 0,8 GB zusätzlich zu SigLIP | geschätzt |
| CPU je Segment, B/32 | 8 Frames mit je 49 Patches statt 196 bei SigLIP B/16; grob 8 × 1/4 = 2 SigLIP-Frames, also etwa 0,9 s je Segment plus Message-Token und MIT | geschätzt, in Stufe B messen |
| CPU je Segment, B/16 | etwa 8 SigLIP-Frames, also etwa 3,6 s je Segment | geschätzt |
| CPU je Sekunde Video (B/32, L = 4 s, H = 2 s) | etwa 0,45 s, also ähnlich SigLIP mit 1-s-Raster | geschätzt |
| Filmindex der Kalibrierung (rund 2900 s Film) | SigLIP heute etwa 45 min; X-CLIP B/32 bei H = 2 s etwa gleich, B/16 etwa das Vierfache | geschätzt |

**Indexgröße** (int8, Rechnung aus dem Format `OXIEMB01`: `dim` Byte Vektor + 16 Byte Metadaten):

| Signal | Byte je Vektor | Vektoren je Sekunde | Byte je Sekunde Video | 1 Mio. Stunden |
|---|---|---|---|---|
| SigLIP je Frame, 1 s | 784 | 1 | 784 | etwa 2,8 TB |
| X-CLIP je Segment, H = 2 s | 528 | 0,5 | 264 | etwa 0,95 TB |
| X-CLIP je Segment, H = 4 s | 528 | 0,25 | 132 | etwa 0,48 TB |

Die Rechnung ist exakt für das Format, sagt aber nichts über die Trefferqualität; H8 prüft, ob der kleinere Index denselben Recall liefert.

**Modell laden und ablegen.** Wie SigLIP (`scripts/fetch-model.sh`): ein eigenes Skript lädt `config.json` und `model.safetensors` von
Hugging Face in einen lokalen Ordner (z. B. `models/xclip-b32`), prüft die SHA-256 gegen fest eingetragene Summen, verwirft die Datei bei
Abweichung und legt nichts ins Repo. Nur safetensors, keine Pickle-Dateien (`.bin`, `.pt`, `.pth`). Das Skript entsteht erst in Stufe B auf
dem Versuchsbranch. Die `model_id` im Index trennt X-CLIP- von SigLIP-Indizes; `check_model` verweigert vermischte Anfragen schon heute.

**WASM.** candle läuft laut README in WASM; X-CLIP in WASM ist nicht geprüft. Der WASM-Kern (`oxiframe-core`) enthält heute keinen
Embedder ([wasm-kern.md](wasm-kern.md)); ein Modell von 0,8 GB im WASM-Speicher und die Rechenzeit sind eigene Fragen und nicht Teil
dieser Studie.

## 7. Risiken und offene Fragen

- **Zweck des Modells:** X-CLIP ist auf Handlungsklassen trainiert. Es soll zwei verschiedene Videos derselben Handlung ähnlich machen.
  Das ist das Gegenteil von Kopienerkennung und kann H1 (`samefilm`) verschlechtern statt verbessern. Größtes fachliches Risiko.
- **Lizenz und Trainingsdaten:** Modelllizenz MIT ist belegt; die Bedingungen der Trainingsdaten (Kinetics-400, Herkunft nicht geprüft) für die
  Nutzung eines abgeleiteten Modells sind nicht geprüft. InternVideo2 und ViCLIP sind gated mit Nutzungsbedingung; die destillierten
  InternVideo2-Modelle haben keine Lizenzangabe. VideoMAE ist nicht kommerziell.
- **Determinismus über CPUs:** candle rechnet f32 mit `gemm`; Ergebnisse können je nach SIMD-Pfad und Threadzahl in den letzten Bits
  abweichen. Für SigLIP ist nur „alt gegen neu bitgleich“ auf einer Maschine belegt ([technik.md](technik.md) Abschnitt 7); über
  verschiedene CPUs ist es für SigLIP und X-CLIP nicht geprüft. Für den Index zählt die Kosinus-Abweichung, nicht Bitgleichheit;
  Stufe B misst sie auf einer Maschine.
- **Phasenfehler:** Segmente ohne gemeinsame Phase können wie das 0,2-s-PDQ-Raster Recall kosten (Stufe C).
- **Datenschutz:** Videos mit Personen; ein Bewegungsvektor kann Gang oder Gestik stärker abbilden als ein Einzelbild. Ob das
  personenbezogene Daten im Sinne der DSGVO erzeugt, ist nicht geprüft; das Datenschutzkonzept fehlt insgesamt
  ([Work.md](../Work.md) Abschnitt 11, [offen.md](offen.md) Abschnitt 5).
- **Anwendungsfall:** Der Hauptanwendungsfall ist nicht festgelegt ([Work.md](../Work.md) Abschnitt 11). Für Duplikat- und Kopiensuche
  reichen PDQ und SigLIP vielleicht aus; Bewegung und Handlung sind eher für Inhaltssuche ([Work.md](../Work.md) Abschnitt 8.6) wichtig.
  Ohne festgelegten Anwendungsfall lässt sich ein Mehrwert nur an Kopien messen.
- **Datenbasis:** vier Filme, drei animiert; Kinetics-Merkmale passen schlecht zu Animation (Abschnitt 4.3).
- **Pflege:** eigener Nachbau außerhalb von candle-transformers muss bei candle-Updates mitgezogen werden.
- **Nicht geprüft:** Ausgabedimension und Eingabeformat von InternVideo2 und ViCLIP; ob jemand eine ONNX-Datei von X-CLIP
  veröffentlicht hat (Suche ohne Treffer); Operatorabdeckung von tract für X-CLIP; WASM-Fähigkeit von `ort`; Lizenz der ViSiL-Gewichte.

## 8. Entscheidungsvorlage

**Start der Studie (Stufe A), wenn alle gelten:**

1. Der Auftraggeber bestätigt, dass Bewegung oder „gleicher Film, andere Szene“ für den Anwendungsfall eine Rolle spielt, oder er will
   die Frage unabhängig davon geklärt haben.
2. Rechenzeit von etwa 2 bis 4 CPU-Stunden für den Eval (Stufe D) und 1 bis 2 GB lokaler Platz für Gewichte sind verfügbar.
3. Ein Versuchsbranch ist erlaubt; `main` bleibt unverändert bis zur Entscheidung in Stufe E.

**Verwerfen oder zurückstellen ohne Start, wenn eines gilt:**

- Der Anwendungsfall ist reine Kopien- und Duplikatsuche, und die offenen Punkte zu PDQ/SigLIP (Kalibrierung auf Realmaterial,
  [offen.md](offen.md) Abschnitt 5) haben Vorrang.
- Modell oder Trainingsdaten sind für den Anwendungsfall lizenzrechtlich ausgeschlossen.

**Nach Stufe D weiterverfolgen, wenn X-CLIP gegenüber SigLIP je Frame und gegenüber B0 auf derselben Teilmenge:**

- bei gleicher Kopien-TPR (Clip-Recall bei `min_share` 0,1 nicht unter 0,96) die `samefilm`-Treffer auf Clip-Ebene mindestens halbiert
  (heute 0,146 bei 0,90 / 0,1), **oder**
- bei combo_b, crf35 oder logo mindestens 0,10 TPR gewinnt, ohne in einer anderen Kategorie mehr als 0,05 zu verlieren, **und**
- FPR cross <= 1e-3 bei einer Schwelle mit LOFO-Verschiebung <= 0,01 erreicht, **und**
- CPU je Sekunde Video höchstens das Doppelte von SigLIP kostet.

**Verwerfen nach Stufe D**, wenn B0 gleich gut ist (dann reicht ein Segmentmittel aus SigLIP) oder keine der Bedingungen erfüllt ist.

## 9. Quellen

Abgerufen am 2026-12-18, nur Seitentext und Metadaten, nichts heruntergeladen außer JSON-Metadaten und Konfigurationsdateien (wenige KB):

- Hugging Face Modellkarten und API: `microsoft/xclip-base-patch32`, `microsoft/xclip-base-patch16`, `microsoft/xclip-base-patch16-zero-shot`,
  `OpenGVLab/InternVideo2-Stage2_1B-224p-f4`, `OpenGVLab/InternVideo2_distillation_models`, `OpenGVLab/ViCLIP`, `OpenGVLab/ViCLIP-B-16-hf`,
  `MCG-NJU/videomae-base`, `google/siglip-base-patch16-224` (je `https://huggingface.co/api/models/<id>?blobs=true` und `config.json`,
  `preprocessor_config.json`).
- Transformers-Dokumentation X-CLIP: https://huggingface.co/docs/transformers/main/model_doc/xclip (Architektur, Paper
  „Expanding Language-Image Pretrained Models for General Video Recognition“, arXiv 2208.02816).
- Transformers-Integrationstest: https://github.com/huggingface/transformers/blob/main/tests/models/x_clip/test_modeling_x_clip.py
- InternVideo: https://github.com/OpenGVLab/InternVideo
- ViSiL: https://github.com/MKLab-ITI/visil
- candle: https://github.com/huggingface/candle, lokal `candle-core`/`candle-nn`/`candle-transformers` 0.11.1 im Cargo-Register.
- tract: https://github.com/sonos/tract; ort: https://github.com/pykeio/ort

## 10. Ergebnis

### Stufe A: Recherche und Lizenz (Stand 2026-12-21)

Methode: nur Seitentext, JSON-Metadaten, Quelltext als Text und ein Range-Request auf die Kopfzeile der Gewichtsdatei (70 840 Byte von 786 MB).
Nichts ausgeführt, nichts installiert, kein Modell geladen. Zusätzlich wurde die Annotationsdatei `train.csv` von Kinetics-400 (10,5 MB, Text)
für eine Zählung gelesen. Rohdaten (nicht im Repo): `/tmp/claude-0/s/334558198878/scratchpad/xclip-header/` (`header.json`,
`tensors.tsv` mit allen 593 Namen, Formen und Datentypen von B/32, `tensors16.tsv` für B/16, `grouped.tsv` mit Schichtindex zusammengefasst).
Das Verzeichnis ist flüchtig und gehört nicht zum Ergebnis; die Zahlen unten stehen vollständig hier.

**Abbruchkriterium Stufe A: nicht erfüllt.**

- Lizenz: Für Modell und Trainingsdaten wurde keine belegte Einschränkung gefunden, die einen der denkbaren Anwendungsfälle ausschließt
  (Modelllizenz MIT, Kinetics-Annotationen CC BY 4.0, für die Videos selbst keine Lizenzaussage). Das ist ein Befund aus Fundstellen, kein
  Rechtsgutachten; offen sind vor allem die Nutzungsbedingungen von YouTube und die unverbindlichen, aber deutlichen Hinweise der Modellkarte von
  OpenAI CLIP, aus dem X-CLIP initialisiert wird (siehe 1.). Der Hauptanwendungsfall ist weiterhin nicht festgelegt ([Work.md](../Work.md) Abschnitt 11);
  die Aussage gilt deshalb nur unter dem Vorbehalt, dass die offenen Punkte bei der Festlegung nachgeprüft werden.
- Architektur: Alle nötigen Operationen hat candle 0.11.1 (siehe 4.). Es wird kein `conv3d` und keine nicht vorhandene Operation gebraucht; der Nachbau
  ist Komposition aus Vorhandenem, aber nicht durch Wiederverwendung der öffentlichen Typen möglich (Teile von `models::clip` sind privat).

#### 1. Lizenz von Modell und Trainingsdaten

| Gegenstand | Befund | Quelle |
|---|---|---|
| Modell X-CLIP B/32 (`microsoft/xclip-base-patch32`) | Lizenz MIT (Metadaten und Kopf der Modellkarte), nicht gated. Hinweis der Karte: „The team releasing X-CLIP did not write a model card for this model so this model card has been written by the Hugging Face team.“ Trainingsangabe: „trained fully-supervised on Kinetics-400“, 8 Frames, 224×224. [gelesen] | `huggingface.co/api/models/microsoft/xclip-base-patch32`, `…/resolve/main/README.md` |
| Modell X-CLIP B/16, 8 Frames (`microsoft/xclip-base-patch16`) | Lizenz MIT, nicht gated; Karte wortgleich zu B/32 mit „patch resolution of 16“, „trained fully-supervised on Kinetics-400“. [gelesen] | API und `README.md` des Repos |
| Modell X-CLIP B/16, 32 Frames (`…-zero-shot`) | Lizenz MIT; Karte: „trained on Kinetics-400“, 32 Frames. Die Zero-Shot-Ergebnisse (HMDB-51, UCF-101, Kinetics-600) betreffen die Auswertung, nicht das Training. [gelesen] | API und `README.md` |
| Code und Gewichte, Original | `microsoft/VideoX`, Datei `LICENSE`: MIT-Lizenz, „Copyright (c) Microsoft Corporation“; sie gilt für das ganze VideoX-Repo. Der erste Satz der Datei nennt „2D-TAN: Learning 2D Temporal Localization Networks for Moment Localization with Natural Language“ (Kopfzeile des Gesamtrepos, für X-CLIP ohne Bedeutung). [gelesen] Die Gewichte liegen als Release-Dateien im Repo `nbl97/X-CLIP_Model_Zoo` (Verweis im README von X-CLIP); eine eigene Lizenzdatei dieses Repos wurde nicht gelesen. | `raw.githubusercontent.com/microsoft/VideoX/master/LICENSE`, `…/X-CLIP/README.md` |
| Paper | arXiv 2208.02816 (Ni et al., ECCV 2022 Oral), Paper unter CC BY 4.0; „Code and models are available at https://aka.ms/X-CLIP“. Die Lizenz des Papers sagt nichts über die Gewichte. [gelesen] | `arxiv.org/abs/2208.02816` |
| **Vorgeschaltetes Modell: OpenAI CLIP** | X-CLIP wird aus vortrainierten CLIP-Gewichten initialisiert (`xclip.py` lädt über `clip._download(clip._MODELS[name])`; README von X-CLIP: „The pretrained CLIP will be automatically downloaded“). Welches CLIP genau (vermutlich ViT-B/32 bzw. B/16 von OpenAI) wurde nicht geprüft. Lizenz von OpenAI CLIP: MIT, „Copyright (c) 2021 OpenAI“. Die **Modellkarte** von CLIP (nicht Teil der Lizenz) sagt: „**Any** deployed use case of the model - whether commercial or not - is currently out of scope“; „Certain use cases which would fall under the domain of surveillance and facial recognition are always out-of-scope“; zu den Trainingsdaten: „We do not intend for this dataset to be used as the basis for any commercial or deployed model and will not be releasing the dataset.“ Die Trainingsdaten (Bild-Text-Paare aus dem Netz, u. a. YFCC100M) sind nicht veröffentlicht. [gelesen, `openai/CLIP`, `model-card.md` und `LICENSE`] Ob diese Hinweise für Ableitungen verbindlich sind: nicht geprüft. | `github.com/openai/CLIP` (`model-card.md`, `LICENSE`), `microsoft/VideoX` `X-CLIP/models/xclip.py`, `X-CLIP/README.md` |
| Trainingsdaten Kinetics-400 | Sammlung von **Links** auf YouTube-Videos, je etwa 10 s lange Ausschnitte; laut Paper „Each clip lasts around 10s and is taken from a different YouTube video“ (arXiv 1705.06950). [gelesen] Die Annotationen stehen laut der archivierten DeepMind-Seite (Stand 2023-09-21, nur über Zweitquelle gelesen) unter „Creative Commons Attribution 4.0 International License“ (Google Inc.); die Seite sage nicht, wie das für die Videos gilt (Dritte, YouTube-Uploads). Die Originalseite `deepmind.com/research/open-source/kinetics` leitet am 2026-12-21 auf `deepmind.google/` weiter (HTTP 302, [gelesen]); die eigene Prüfung der DeepMind-Seite war daher nicht möglich. Das GitHub-Repo `cvdfoundation/kinetics-dataset` (hostet die Videos) enthält keine Lizenzdatei und im README keine Lizenzaussage [gelesen]. Eine Aussage von VideoMAE-Nutzern, ein Paper nenne CC BY-NC 4.0 für Kinetics-400, ist ein ungeklärter Widerspruch (Issue `MCG-NJU/VideoMAE#107`, ohne Antwort) und für X-CLIP nicht belegt. | `arxiv.org/abs/1705.06950`; `computervisiononline.com/explains/kinetics/` (Zweitquelle); `github.com/cvdfoundation/kinetics-dataset`; `github.com/MCG-NJU/VideoMAE/issues/107` |
| Anteil Creative-Commons-Videos | Die Annotationsdatei `https://s3.amazonaws.com/kinetics/400/annotations/train.csv` hat die Spalte `is_cc`. Von 246 534 Trainingszeilen haben 7 595 (3,1 %) `is_cc = 1`, 238 939 `is_cc = 0`. [gemessen, Zählung der Datei; die Bedeutung der Spalte (YouTube-CC-Kennzeichnung) ist hier nicht belegt, nur abgeleitet aus dem Namen] Das Modell wurde nach den vorliegenden Angaben auf den Trainingsdaten insgesamt trainiert, nicht nur auf diesem Teil. | `s3.amazonaws.com/kinetics/400/annotations/train.csv`, `…/readme.md` |
| Weitergabe der Gewichte | Die MIT-Lizenz erlaubt Nutzung, Kopie, Änderung und Weitergabe, auch kommerziell. Oxiframe verteilt die Gewichte nicht: nur ein Skript mit SHA-256 lädt sie von Hugging Face (Vorbild `scripts/fetch-model.sh`). Zu Weitergabe oder Nutzung eines auf Videos Dritter trainierten Modells gibt keine der gelesenen Quellen eine Einschränkung an. Ob eine Rechtslage (Urheberrecht, Datenbankrecht, YouTube-Nutzungsbedingungen, Text und Data Mining) trotzdem Pflichten erzeugt: **nicht geprüft**. | eigene Bewertung der oben gelesenen Quellen |

**Bewertung je denkbarem Hauptanwendungsfall.** Befund, keine Rechtsberatung. „Einschränkung“ heißt nur: in den gelesenen Quellen belegt.

| Fall | Einschränkung (z. B. nicht kommerziell) belegt? | Offen |
|---|---|---|
| Duplikate finden | Nein. MIT für X-CLIP, kein „NC“ bei Modell oder Annotationen. Zum Vergleich: VideoMAE ist CC-BY-NC-4.0 (Abschnitt 3). | Hinweis der CLIP-Karte „deployed use out of scope“ (unverbindlich); YouTube-Bedingungen nicht geprüft. |
| Rechte / Lizenz (Rechteinhaber, Content-Abgleich) | Nein. Kommerzieller Einsatz wird von MIT nicht ausgeschlossen. | Das Modell wurde auf Videos Dritter ohne Lizenz der Videos trainiert; ob das den Einsatz in einem rechtlich relevanten Abgleich beeinflusst, nicht geprüft. Hinweis der CLIP-Karte wie oben, hier wegen kommerziellem Einsatz am ehesten einschlägig. |
| Forensik | Nein für die Lizenz. Die CLIP-Karte nennt „surveillance and facial recognition“ als „always out-of-scope“. | Ob Kopienabgleich von Videos darunter fällt, nicht geprüft; die Aussage ist ein Hinweis der Karte, keine Lizenzbedingung. Beweiskraft, Reproduzierbarkeit (Determinismus über CPUs, Abschnitt 7) und Datenschutz sind eigene Fragen. |
| Suche (inhaltlich, auch Text zu Video) | Nein. Der Textzweig von X-CLIP gehört zu denselben MIT-Gewichten. | Hinweis der CLIP-Karte zu ungetesteten, unbeschränkten Einsätzen; für Suche in einer festen Sammlung wäre eine eigene Prüfung nach der Karte „in-domain testing“. Text zu Video ist nicht Teil der Studie (Abschnitt 1). |

Gesamtbild: Es gibt keinen belegten „nicht kommerziell“-Ausschluss für X-CLIP. Der größte offene Punkt ist rechtlich, nicht lizenztechnisch (Daten Dritter ohne Lizenz der
Videos, Hinweise der CLIP-Karte). SigLIP (Apache-2.0) hat dieselbe Art von Frage zu seinen Trainingsdaten (WebLI); sie wurde hier nicht geprüft und
gehört vor einem Einsatz in Produktion für beide Modelle geklärt.

#### 2. Architektur aus dem Quelltext

Gelesen: `modeling_x_clip.py` (huggingface/transformers, `main`, 1231 Zeilen) und `X-CLIP/models/{xclip,cct,mit,prompt}.py` (microsoft/VideoX, `master`);
beides nur als Text. Die Gewichtsnamen im Header stimmen mit den Klassen der Transformers-Datei überein. [gelesen]

Konfiguration B/32 (`config.json`, [gelesen]): Vision `hidden_size` 768, 12 Schichten, 12 Köpfe, MLP 3072, `patch_size` 32, `image_size` 224, `num_frames` 8, Aktivierung
`quick_gelu`, `layer_norm_eps` 1e-5; MIT `mit_hidden_size` 512, `mit_intermediate_size` 2048, `mit_num_hidden_layers` 1, `mit_num_attention_heads` 8;
`projection_dim` 512; Prompt-Generator `prompt_layers` 2, `prompt_num_attention_heads` 8, `prompt_alpha` 0,1.

**Was über CLIP hinausgeht** (CLIP-ViT mit denselben Namen: `embeddings`, `pre_layernorm`, `encoder.layers.N.{self_attn,layer_norm1,mlp,layer_norm2}`, `post_layernorm`, `visual_projection`):

1. **Cross-Frame Communication** in jeder der 12 Bildschicht-Blöcke (`XCLIPVisionEncoderLayer`, im Original `CrossFramelAttentionBlock`): Aus dem CLS-Token jedes
   Frames entsteht per `message_fc` (768×768) ein „Message-Token“. Die 8 Message-Token eines Videos gehen durch `message_ln` und `message_attn` (volle
   Selbstaufmerksamkeit über die 8 Frames, 12 Köpfe, ohne Maske) mit Residual. Das Ergebnis wird als 51. Token an die 50 Token des Frames angehängt, die
   normale Selbstaufmerksamkeit (`layer_norm1`, `self_attn`) läuft über 51 Token, danach wird das Message-Token wieder abgeschnitten, es folgen `layer_norm2` und MLP.
   `drop_path_rate` ist 0.
2. **Multi-frame Integration Transformer (MIT)** (`XCLIPMultiframeIntegrationTransformer`): Eingabe sind die 8 projizierten CLS-Vektoren (8×512). Gerechnet wird
   `x + position_embedding` (Parameter 1×8×512), dann **eine** normale Encoder-Schicht (Vor-LayerNorm, 8 Köpfe, MLP 2048, QuickGELU, keine Maske), dann
   `+ x` (Residual auf die Eingabe vor der Positionseinbettung), dann **Mittelwert über die 8 Frames**. [gelesen] Der Header zeigt genau eine MIT-Schicht
   (`mit.encoder.layers.0.*`); das Original-`build_model` hat `mit_layers=4` als Vorgabe, die Konfiguration setzt 1 (VideoX `cct.py`/`xclip.py`).
3. **Prompt-Generator** (`XCLIPPromptGenerator`, Original `VideoSpecificPrompt`): `prompts_visual_layernorm` (768) und `prompts_visual_projection` (768×512) auf die
   Patch-Token der letzten Bildschicht (ohne CLS, vor `post_layernorm`), Mittelwert über die Frames; zwei Querattention-Blöcke (512, 8 Köpfe, Schlüssel und Werte
   ohne Bias, `proj` mit Bias, MLP 512 zu 2048 zu 512) lassen die **Texteinbettungen** auf diese Bildmerkmale schauen; Ausgabe `alpha * text` (Parameter 512).
   **Er wirkt nur auf die Text-Seite.**

**Wie `video_embeds` entsteht** (`get_video_features` und `forward`): `pixel_values` [B, 8, 3, 224, 224] werden zu [B·8, 3, 224, 224] gemischt; Patch-Einbettung (Conv2d 3→768,
Kern 32, Schritt 32, ohne Bias), CLS-Token davor, + Positionseinbettung (50×768), `pre_layernorm`, 12 Blöcke mit Cross-Frame-Kommunikation, CLS-Token, `post_layernorm`,
`visual_projection` (768→512, ohne Bias), Umformen zu [B, 8, 512], MIT (Mittelwert über Frames) → **512-dimensionaler Videovektor**. `get_video_features` gibt ihn
unnormiert zurück, `forward` normiert ihn auf Länge 1. Der Videovektor hängt **nicht** vom Text ab; für ihn werden Textzweig und Prompt-Generator nicht gebraucht.
Beides wird nur für die Logits des Referenztests (Stufe B) gebraucht. [gelesen]

**Eingabe und Vorverarbeitung** [gelesen: `preprocessor_config.json`, Modellkarte]: 8 Frames, Verkleinerung der kurzen Seite auf 224 (`resample` 2, in PIL bilinear; nur
die Zahl ist gelesen, die Zuordnung ist [geschätzt]), Center-Crop 224×224, ImageNet-Mittelwert (0,485; 0,456; 0,406) und Streuung (0,229; 0,224; 0,225), also
`(p/255 - mittel)/streuung` (das Skalieren auf 0 bis 1 ist in der Konfiguration nicht aufgeführt und hier nicht im Quelltext des Prozessors geprüft; nicht geprüft). Die Trainingsvorverarbeitung
(`datasets/build.py`) und die Frameauswahl der Validierung wurden nicht gelesen. Gegenüber Oxiframe (Stauchen auf 224×224, `p/127,5 - 1`) sind Seitenverhältnis,
Zuschnitt und Normierung verschieden (Stufe C).

**Dimensionen B/32:** 224/32 = 7, also 49 Patch-Token + CLS = 50 Token je Frame (51 mit Message-Token); Bildraum 768, Videovektor 512. B/16: 196 + 1 = 197 Token.
B/16 und B/32 unterscheiden sich im Header **nur** in `patch_embedding.weight` (768×3×16×16 statt 768×3×32×32), `position_embedding.weight` (197×768 statt 50×768) und
`position_ids`; sonst sind alle 593 Namen und Formen gleich (Vergleich `tensors.tsv` gegen `tensors16.tsv`). [gemessen] Ein Code deckt beide ab.

#### 3. Kopf von `model.safetensors` (B/32)

Länge der JSON-Kopfzeile: 70 832 Byte (erste 8 Byte, little-endian) [gemessen]; Datei 786 414 772 Byte = 8 + 70 832 + 786 343 932 Byte Tensordaten (Summe der
Offsets) [gemessen, stimmt]. `__metadata__`: `format = pt`. **593 Tensoren: 591 F32, 2 I64** (`text_model.embeddings.position_ids` 1×77, `vision_model.embeddings.position_ids` 1×50;
beides Puffer, für den Nachbau nicht nötig). Keine F16- oder Quantisierungsdatentypen.

Gruppiert (Schichtindex N; Bytes sind Tensordaten):

| Präfix | Tensoren | Bytes | Inhalt |
|---|---|---|---|
| `vision_model.embeddings` | 4 | | `class_embedding` 768; `patch_embedding.weight` 768×3×32×32; `position_embedding.weight` 50×768; `position_ids` I64 1×50 |
| `vision_model.pre_layernorm`, `post_layernorm` | 4 | | je `weight`, `bias` 768 |
| `vision_model.encoder.layers.N` (N = 0 bis 11) | 12 × 28 = 336 | | je Schicht: `layer_norm1/2` (768); `self_attn.{q,k,v,out}_proj` weight 768×768, bias 768; `mlp.fc1` 3072×768 und Bias 3072, `mlp.fc2` 768×3072 und Bias 768; **`message_fc`** weight 768×768, bias 768; **`message_ln`** (768); **`message_attn.{q,k,v,out}_proj`** weight 768×768, bias 768 |
| `vision_model` gesamt | 344 | 491 640 208 | |
| `visual_projection.weight` | 1 | 1 572 864 | 512×768 (Linear ohne Bias, PyTorch-Form [aus, ein]) |
| `mit.position_embedding` | 1 | | 1×8×512 |
| `mit.encoder.layers.0` | 16 | | `layer_norm1/2` 512; `self_attn.{q,k,v,out}_proj` 512×512 und Bias 512; `mlp.fc1` 2048×512, `mlp.fc2` 512×2048 mit Bias |
| `mit` gesamt | 17 | 12 625 920 | |
| `prompts_visual_layernorm`, `prompts_visual_projection` | 3 | 1 579 008 | LayerNorm 768; Parameter 768×512 |
| `prompts_generator` | 29 | 25 212 928 | `alpha` 512; `layernorm` 512; `decoder.{0,1}`: `cross_attn.{q,k,v}_proj.weight` 512×512 (ohne Bias), `cross_attn.proj` 512×512 mit Bias, `norm1`, `norm3`, `mlp.0` (2048×512) und `mlp.2` (512×2048) mit Bias |
| `text_model` | 197 | 252 664 424 | 12 Schichten à 16 Tensoren; `token_embedding.weight` 49408×512; `position_embedding.weight` 77×512; `final_layer_norm` 512; `position_ids` I64 1×77 |
| `text_projection.weight`, `logit_scale` | 2 | 1 048 580 | 512×512; Skalar (F32, Form leer) |

Der **Videozweig allein** (`vision_model`, `visual_projection`, `mit`) belegt 505 838 992 Byte (rund 506 MB, 64 % der Datei) [gemessen, Summe der Offsets]. Der Rest
(Text, Prompt-Generator, `logit_scale`) wird für den Videovektor nicht gebraucht, aber für den Logit-Test in Stufe B.

**SHA-256** [gelesen, Hugging-Face-Metadaten]: `curl -sIL …/resolve/main/model.safetensors` liefert `x-linked-etag` =
`abf286e8cdd0612761c3e42d3a55eca998382dfa67a04a0f3fdcdfa4f150cdbb`, `x-linked-size` 786 414 772, `x-repo-commit` `a2e27a78a2b5d802e894b8a1ef14f3a8ce490963`;
die API (`?blobs=true`) nennt dieselbe Summe in `lfs.sha256`. Das stimmt mit dem Wert in Stufe A (oben im Plan) **überein**. Die Datei selbst wurde nicht geladen, die Summe ist also
weiter nicht gegen die Bytes geprüft. Methodenkontrolle: dieselbe Abfrage liefert für `google/siglip-base-patch16-224` `2c63cb7d1f2e95ba501893cbb8faeb4ea9a3af295498d35097126228659c2af8`, genau
`SUM_MODEL` in `scripts/fetch-model.sh`. Für B/16 (8 Frames): `b5db836d57b7e22001cb2bab581719e910b4c571d926fe839b5d07bc0ba2d03e`, 779 789 644 Byte, Repo-Stand `d6184e3fd8780d04c85d0f1eabe5f94bf44d98f6`
(API und `x-linked-etag` stimmen überein).

Die vollständige Namensliste: `tensors.tsv` (B/32) und `tensors16.tsv` (B/16) im oben genannten Scratch-Verzeichnis. Nicht ins Repo.

#### 4. Operationen in candle 0.11.1

Gelesen im Cargo-Register (`candle-core`, `candle-nn`, `candle-transformers` 0.11.1):

| Bedarf | candle | Befund |
|---|---|---|
| Patch-Einbettung | `candle_nn::conv2d_no_bias` mit `Conv2dConfig { stride: patch_size }` | vorhanden; genutzt von `models::clip::vision_model`. Kein `conv3d` nötig, X-CLIP rechnet je Frame mit Conv2d. |
| LayerNorm (eps 1e-5) | `candle_nn::layer_norm` | vorhanden. |
| QuickGELU | `clip::text_model::Activation::QuickGelu` (`x * sigmoid(1,702 x)`) | öffentlich und gleich zu Transformers `quick_gelu`. |
| Attention (Mehrkopf, q/k/v/out mit Bias, Softmax, Skalierung `head_dim^-0.5`) | `matmul`, `candle_nn::ops::softmax` | vorhanden; `ClipAttention` rechnet so, ist aber **privat**. |
| Linear mit/ohne Bias | `candle_nn::linear`, `linear_no_bias` | vorhanden (`q/k/v_proj` im Prompt-Generator ohne Bias). |
| Parameter-Broadcasting (`mit.position_embedding` 1×8×512, `alpha`, `class_embedding`) | `Tensor::broadcast_add`, `broadcast_mul`, `broadcast_as`, `expand`; rohe Parameter über `VarBuilder::get` | vorhanden; das CLIP-Modell nutzt es für Klassen- und Positionseinbettung. |
| Reshape, Narrow, Cat, Mittelwert | `reshape`, `narrow`, `Tensor::cat`, `mean` / `mean_keepdim` | vorhanden. |
| Reiner Parameter `prompts_visual_projection` (768×512, Matrixmultiplikation) | `broadcast_matmul` | vorhanden. |
| Laden | `VarBuilder::from_buffered_safetensors` (wie `Embedder::load`) | vorhanden; die I64-`position_ids` müssen nicht gelesen werden. |
| `.npy` für den Referenztest | `candle_core::npy` (`Tensor::read_npy`) | vorhanden. |

**Taugt `candle_transformers::models::clip` als Grundlage?** Teilweise, als Vorlage und für Teile, nicht als Ganzes:

- Brauchbar: `ClipEncoder::new(vs, &EncoderConfig::Vision(ClipVisionConfig { … }))` ist öffentlich und passt für den **MIT-Block** (eine Schicht mit 512/8/2048,
  Namen `layers.0.{self_attn,layer_norm1,mlp,layer_norm2}`); mit `vs.pp("mit").pp("encoder")`. `ClipVisionConfig` hat öffentliche Felder. `Activation::QuickGelu` ist öffentlich.
  Ob die Gewichtsform der Linear-Schichten (PyTorch [aus, ein]) stimmt: gleiche Konvention wie bei CLIP, in Stufe B zu prüfen.
- Nicht brauchbar ohne Änderung: `ClipVisionTransformer` hat private Felder und erwartet `pre_layrnorm` (so heißt der Tensor in OpenAI-CLIP-Dateien; X-CLIP nutzt `pre_layernorm`);
  `ClipVisionEmbeddings`, `ClipAttention`, `ClipEncoderLayer` sind privat. Die Cross-Frame-Schicht (Message-Token anhängen, über 51 Token attendieren, abschneiden) lässt sich
  nicht in `ClipEncoderLayer` einhängen.

**Neu zu bauen** (grobe Menge [geschätzt]: einige hundert Zeilen): (1) Vision-Einbettung mit X-CLIP-Namen; (2) Vision-Block mit Message-Token (`message_fc`, `message_ln`,
`message_attn` über die Frames, Anhängen, Attention über 51 Token, Abschneiden), 12-mal; (3) CLS, `post_layernorm`, `visual_projection`; (4) MIT-Hülle (Position,
Encoder-Schicht, Residual, Mittelwert über Frames); (5) für den Referenztest zusätzlich Textzweig (CLIP-Text-Transformer; `clip::text_model::ClipTextTransformer` ist in der Form
verwandt, aber Namensräume und Kopf prüfen), Prompt-Generator (Querattention ohne Bias, LayerNorm, MLP, `alpha`) und Logit-Rechnung; (6) Vorverarbeitung (kurze Seite
verkleinern, Center-Crop, ImageNet-Normierung) in der Videokette. Keine neue Rechenoperation, kein `conv3d`, keine Operation außerhalb von candle.

#### 5. Folgerungen für die Pläne und Korrekturen am Plan

- **Videovektor ohne Text:** Für die Studie genügt der Videozweig (506 MB); Text und Prompt-Generator (rund 280 MB) gehören nur zum Logit-Referenztest in Stufe B. Das war im Plan
  angelegt, ist jetzt belegt.
- **Dateigröße** (Abschnitt 6 des Plans): 786 MB Datei, davon 64 % Videozweig; beim Laden könnte man die nicht gebrauchten Tensoren überspringen. [geschätzt, Stufe B]
- **Herkunft der Trainingsdaten** (Plan Abschnitt 7, Zeile „Lizenz und Trainingsdaten“): „Kinetics-400, Herkunft nicht geprüft“ ist jetzt geprüft: YouTube-Videos Dritter,
  Annotationen CC BY 4.0 (Zweitquelle), Videolizenz nicht ausgesprochen; dazu die Vorbelastung durch OpenAI CLIP (unverbindliche Hinweise der CLIP-Karte). Im Plan sonst keine falsche Aussage gefunden und
  deshalb **keine Korrektur** am Plantext außerhalb dieses Abschnitts vorgenommen.
- **Offen, nicht geprüft:** Bedeutung von `is_cc`; YouTube-Nutzungsbedingungen; Rechtslage für auf Videos Dritter trainierte Modelle (EU, DE: Urheberrecht, Text und Data Mining); Verbindlichkeit der CLIP-Karte
  für Ableitungen; Lizenz der Gewichte in `nbl97/X-CLIP_Model_Zoo`; genaue Vorverarbeitung im Prozessor (`VideoMAEFeatureExtractor`, Skalierung 1/255); Trainingsvorverarbeitung und Frameauswahl der Validierung;
  ob die X-CLIP-Gewichte aus CLIP B/32 und B/16 von OpenAI stammen; Zahlenvergleich der HF-Gewichte gegen die Original-`.pth`; Lizenzfragen zu SigLIP-Daten; B/16-Header im Detail (nur Namen und Formen verglichen).

### Stufe B: Modell läuft in Rust, numerischer Abgleich (Stand 2026-12-21)

Ort: Versuchscrate `crates/oxiframe-xclip` (Workspace-Mitglied, **nicht** in `default-members`; weder die CLI noch ein anderes Crate hängt davon ab, `cargo build --release`
baut es nicht, am Verhalten von `oxiframe` ändert sich nichts) und `scripts/fetch-xclip.sh`. Dateien: `src/model.rs` (Videozweig, Textzweig, Prompt-Generator, Logits), `src/preprocess.rs`
(Vorverarbeitung wie der Transformers-Prozessor), `src/reference.rs` (Testvektor, `.npy`, Tokenizer), `src/quant.rs` (Kosinus, int8 wie im Embedding-Index), `src/segment.rs` (Frameauswahl),
`examples/check.rs` (Abgleich), `examples/lab.rs` (Selbstkonsistenz, Tempo, Speicher), `tests/reference.rs`. Der Nachbau folgt `modeling_x_clip.py` (nur als Text gelesen); `candle_transformers::models::clip`
wurde nicht benutzt, weil die nötigen Typen privat sind (Stufe A), sondern nur die Operationen von `candle_core` und `candle_nn` (f32, CPU). Die
`.npy`-Datei wurde nur mit `candle_core::npy` gelesen, vorher der Kopf angesehen (`|u1`, Form `(8, 360, 640, 3)`, `fortran_order` False, kein Objekt-Array).

**Abbruchkriterien Stufe B: keines erfüllt** (Einzelheiten unten): Logits weichen um höchstens 4,3e-5 ab (Grenze 1e-2); ein Segment kostet 3,3 SigLIP-Frames mit 6 Threads und 1,6 mit einem Thread (Grenze 8);
1 gegen n Threads sind bitgleich (Grenze 1e-4 im Kosinus). Eine Fehlersuche war nicht nötig: die Logits stimmten beim ersten Lauf; der 180×180-Test lief erst nach dem Entfernen einer zu strengen Teilbarkeitsprüfung im eigenen Code (die Faltung schneidet den Rest ab, 180 durch 32 ergibt 5 Patches je Seite).

#### 1. Neue Abhängigkeiten und Dateien

- `tokenizers` 0.23.2 (Apache-2.0): **keine neue fremde Abhängigkeit**; der Crate steht schon in `Cargo.lock` (candle-core 0.11.1 bindet ihn mit `fancy-regex` und ohne Standardmerkmale ein) und wird mit
  genau diesen Merkmalen eingebunden. Er liest `tokenizer.json` (CLIP-BPE). Ein eigener Tokenizer war nicht nötig.
- `image` 0.23.14 und der Pfad `oxiframe` nur als `dev-dependencies` für die Beispielprogramme (Frames aus der vorhandenen Videokette). `anyhow`, `candle-core`, `candle-nn`, `serde_json` in den
  Versionen des Hauptcrates. Die Änderung an `Cargo.lock` ist der Paketeintrag `oxiframe-xclip`, sonst nichts.
- Heruntergeladene Dateien liegen unter `models/xclip-b32` (`/models` steht in `.gitignore`). SHA-256 [gemessen]; bei den kleinen Dateien stimmt der Git-Blob-SHA-1 (`git hash-object`) mit dem `blobId` der
  Hugging-Face-API überein, bei `model.safetensors` und der `.npy` die SHA-256 mit `lfs.sha256` der API:

| Datei | SHA-256 |
|---|---|
| `model.safetensors` (786 414 772 Byte) | `abf286e8cdd0612761c3e42d3a55eca998382dfa67a04a0f3fdcdfa4f150cdbb` (stimmt mit dem Wert aus Stufe A überein) |
| `testdata/eating_spaghetti_8_frames.npy` (5 529 728 Byte, Dataset `hf-internal-testing/spaghetti-video`) | `6dd3ea2c631e11f7e0802730e90007d6b35ae3711acedc0794641c13d0520bb2` |
| `config.json` | `13bb919d1ef16f3b80b03cdf5c575d688dfafd21d12566849cc557b00e058ce3` |
| `preprocessor_config.json` | `c14b2b5c8f26a754df62235ba79d1ca63cfdd9b3de76ee688e4a30ea1e5c6986` |
| `tokenizer.json` | `a75dc79c6ec004a7e2d346c20e0af8d29aa2b251ea356964718aef8b8f052e80` |
| `tokenizer_config.json` | `7e28810d55aafb02f6b216f05fa1208a4aac62abf794796288a70314eed5ddf3` |
| `special_tokens_map.json` | `c4864a9376a8401918425bed71fc14fc0e81f9b59ec45c1cf96cccb2df508eac` |
| `vocab.json` | `5047b556ce86ccaf6aa22b3ffccfc52d391ea4accdab9c2f2407da5b742d4363` |
| `merges.txt` | `f526393189112391ce6f9795d4695f704121ce452c3aad1f5335cc41337eba85` |

`vocab.json`, `merges.txt` und `tokenizer_config.json` werden vom Code nicht gelesen (nur `tokenizer.json`), das Skript lädt sie zur Vollständigkeit mit Summe.

#### 2. Abgleich mit dem veröffentlichten Testvektor (ohne Python)

Die `.npy` ist **nicht** vorverarbeitet, sondern 8 rohe Frames `uint8` 360×640 (Wertebereich 0 bis 255); der Transformers-Test übergibt sie dem Prozessor. Die Vorverarbeitung ist nachgebaut: kurze Seite auf 224
(lange Seite `int(224·640/360)` = 398), PIL-Bilinear (erst waagerecht, dann senkrecht, Festkomma mit 22 Bit, je Durchgang auf 8 Bit gerundet; aus der Kenntnis des PIL-Algorithmus geschrieben, der PIL-Quelltext
wurde hier nicht gelesen), Zuschnitt in der Mitte (`(Rest) // 2`), `(p/255 − Mittel)/Streuung` mit den Werten aus `preprocessor_config.json`. Dass das Ergebnis stimmt, belegt der Abgleich unten; damit ist auch der
offene Punkt aus Stufe A (Skalierung mit 1/255) erledigt.

| Test der Transformers | erwartet | Rust (f32, CPU) | größte Abweichung | Toleranz |
|---|---|---|---|---|
| `test_inference`: `logits_per_video` für „playing sports“, „eating spaghetti“, „go shopping“ | 14,0181; 20,2771; 14,4776 | 14,018104; 20,277096; 14,477557 | 4,3e-5 | 1e-3 |
| `test_inference_interpolate_pos_encoding`: `vision_model_output.last_hidden_state[0, :3, :3]` (Eingabe 180×180, Form 8×26×768) | `[[0,0126; 0,2109; 0,0609], [0,0448; 0,5862; −0,1688], [−0,0881; 0,8525; −0,3044]]` | `[[0,012574; 0,210880; 0,060862], [0,044825; 0,586166; −0,168757], [−0,088085; 0,852486; −0,304410]]` | 4,3e-5 (die Erwartung hat 4 Nachkommastellen) | 2e-4 |

Die Reihenfolge der Logits stimmt („eating spaghetti“ vorn). Der Test mit 180×180 braucht die bikubische Anpassung der Positionseinbettung (`interpolate_pos_encoding`), ebenfalls nachgebaut (Koeffizient −0,75,
Ränder geklemmt, wie `torch.nn.functional.interpolate(mode="bicubic", align_corners=False)`); ohne `interpolate` lehnt der Code die abweichende Größe ab (der Test der Transformers erwartet dort einen `ValueError`). Der Test
deckt Videozweig mit Message-Token, MIT, Prompt-Generator, Textzweig, `logit_scale` und Tokenizer gemeinsam ab. Token: „eating spaghetti“ ergibt `[49406, 4371, 18440, 49407]`.
**Weiter offen (wie im Plan):** `video_embeds` selbst hat keinen veröffentlichten Referenzwert; er ist nur indirekt über die Logits belegt (der Videovektor geht unnormiert, nur auf Länge 1 normiert, in sie ein).
Das Laden ohne Textzweig (`Parts::VideoOnly`) liefert denselben Videovektor (Kosinus über 1 − 1e-7, im Test geprüft).

Korrektur zu Stufe A: Im Prompt-Generator heißen die MLP-Gewichte `mlp.0` und `mlp.3` (`nn.Sequential` mit Dropout dazwischen), nicht `mlp.0` und `mlp.2`.

#### 3. Selbstkonsistenz und Messung

Daten: `orig.mp4`, `flip.mp4`, `crop.mp4`, `reenc.mkv`, `other.mp4` (je 20 s, 25 Bilder/s) aus `/work/oxiframe/testdata` (die Clips des Hauptzweigs, nicht im Git); `clip.mp4` für den Versatztest.
Je Video 5 Segmente zu 4 s (0 bis 4 s, 4 bis 8 s usw.), je Segment 8 Frames gleichmäßig (Zielzeit `Anfang + i·0,5 s`, nächster Frame), 224×224-Stauchung der Videokette, ImageNet-Normierung; die
Center-Crop-Variante ist Stufe C. Rechner: 6 Kerne, Release-Build. Das Messprogramm ist `examples/lab.rs`. [gemessen] Hinweis: Im Arbeitsverzeichnis lagen unter `testdata/` andere, kleinere Clips
(Stand 18.12.); erste Probeläufe damit gaben ähnliche Werte (Kopien 0,83 bis 0,99, `other` 0,69 bis 0,74), die Zahlen unten stammen aus den Clips von `/work/oxiframe/testdata`.

| Prüfung | Ergebnis |
|---|---|
| Segment einzeln gegen Stapel (1 gegen 5 Segmente je Video, 25 Segmente; im Test zusätzlich 1 gegen 2) | bitgleich (Kosinus 1, größte Abweichung 0) |
| 1, 2, 6 Threads (`RAYON_NUM_THREADS`) und Standard, alle 25 Vektoren | bitgleich; Abbruchkriterium (1 − Kosinus > 1e-4) weit unterschritten (1 − Kosinus = 2e-16, das ist die Rundung des Maßes) |
| int8 (`Skala = max|x| / 127`) gegen f32, Kosinus je Vektor | 0,99954 bis 0,99968 (25 Vektoren); größte Änderung einer Paar-Ähnlichkeit (Original gegen Kopie oder `other`, 20 Paare) 2,2e-3 |
| Kosinus Original gegen Spiegelung (`flip.mp4`), Segment gleichen Index | 0,993; 0,992; 0,992; 0,984; 0,976 |
| gegen Crop (`crop.mp4`) | 0,938; 0,955; 0,926; 0,935; 0,950 |
| gegen Re-Encode (`reenc.mkv`) | 0,975; 0,965; 0,964; 0,940; 0,881 |
| gegen fremdes Video (`other.mp4`) | 0,677; 0,650; 0,619; 0,629; 0,624 |
| Phase: `clip.mp4` Segment 0 (ab 5 s aus `orig.mp4` geschnitten) gegen `orig.mp4` mit Anfang 5 s plus Versatz 0; 0,25; 0,5; 1; 2; 4; 8 s | 0,999; 0,996; 0,998; 0,993; 0,983; 0,963; 0,841 |

Die Bedingung des Plans (Kopien höher als `other`) ist erfüllt: die kleinste Kopien-Ähnlichkeit (0,881, Re-Encode, Segment 4) liegt über der größten zu `other` (0,681, größter Wert über alle 25 Paare);
die größten Werte über alle 25 Paare sind bei Spiegelung 0,993, Crop 0,995 und Re-Encode 0,975. Warum die letzten Segmente von `reenc.mkv` schlechter passen, wurde nicht untersucht. Zum Vergleich nennt
[technik.md](technik.md) Abschnitt 7 für SigLIP je Frame: Re-Encode 0,92 bis 0,97, Crop 0,94 bis 0,97, Spiegelung 0,98 bis 0,99, fremd 0,65 bis 0,69; die Größenordnung ist dieselbe (andere Maße, ein Frame statt
eines Segments, andere Clips, nicht dasselbe Verfahren). Eine Aussage über die Trennschärfe folgt erst aus Stufe D; 5 Videos sind keine Stichprobe. Der Versatz-Test zeigt für diese Clips nur einen langsamen
Abfall bis 2 s Versatz (0,983); er ersetzt die Phasenmessung der Stufe C nicht.

**Tempo und Speicher** (Median über 5 Läufe nach einem Aufwärmlauf; alle Einzelwerte in Klammern; Frames schon dekodiert, nur Modell). SigLIP B/16 mit `Embedder::embed` je 16 Bilder, auf derselben Maschine im selben Prozess:

| Messgröße | 6 Threads (Standard) | 1 Thread |
|---|---|---|
| X-CLIP B/32, 1 Segment (8 Frames) | 0,708 s (0,691 0,759 0,708 0,684 0,719) | 1,155 s (1,157 1,167 1,154 1,155 1,147) |
| X-CLIP B/32, je Segment im Stapel von 5 | 0,497 s (Stapel 2,487 s; 2,487 2,477 2,429 2,493 2,564) | 1,159 s (Stapel 5,797 s) |
| SigLIP B/16, je Frame (Stapel 16) | 0,214 s (Stapel 3,426 s; 3,734 3,392 3,426 3,276 3,526) | 0,745 s (Stapel 11,920 s; 10,216 11,278 11,920 12,404 12,006) |
| 1 Segment in SigLIP-Frames | 3,3 (Grenze 8) | 1,6 (Grenze 8) |

Last (`uptime`, Lastmittel 1 Minute): 3,94 vor dem Lauf mit 6 Threads, 5,19 danach, 5,45 am Ende des Laufs mit 1 Thread. Auf der Maschine laufen weitere Dienste (k3s, Prometheus); die Zahlen sind nicht unter
Laborbedingungen gemessen, besonders die SigLIP-Läufe mit 1 Thread streuen (10,2 bis 12,4 s). Zwei frühere Läufe auf den Clips des Arbeitsverzeichnisses (Last 4,6 bzw. 1,5) gaben 0,741 s und 0,699 s je Segment gegen
0,198 s und 0,202 s je SigLIP-Frame (Verhältnis 3,7 und 3,5) und mit 1 Thread 1,137 s gegen 0,621 s (1,8). Den Planwert 0,45 s je SigLIP-Frame hat diese Messung nicht bestätigt (0,20 bis 0,21 s mit 6 und 0,62 bis 0,75 s mit
1 Thread; Randbedingungen des Planwerts unbekannt); gegen den Planwert wären es 1,6 Frames je Segment. Der Gewinn durch mehr Threads ist bei X-CLIP kleiner (1,6 für ein Segment, 2,3 für 5) als bei SigLIP (3,5); die Ursache
(kleine Matrizen, Schicht-Normen) wurde nicht untersucht. Das Dekodieren von 500 Frames (20 s, 224×224-Stauchung) dauerte 1,5 bis 2,6 s und gehört nicht zu den Zahlen oben.

Speicher [gemessen, `/proc/self/status`]: Laden nur des Videozweigs dauert 1,6 s (Datei lesen, FNV, Tensoren). Spitze (`VmHWM`) 1237 MB (Datei 786 MB plus 487 MB Tensoren, die Datei wird nach dem Laden freigegeben),
danach `VmRSS` 487 MB, nach den Segmenten 640 MB (alle Läufe gleich bis auf 15 MB). Mit Textzweig wurde der Speicher nicht gemessen. SigLIP nach X-CLIP im selben Prozess: `VmRSS` 1394 MB; eine eigene SigLIP-Spitze wurde nicht gemessen.

#### 4. Was nicht geprüft ist

- `video_embeds` ohne Textzweig gegen eine Referenz (gibt es nicht); B/16 (nur Selbstkonsistenz wäre möglich; nicht gebaut oder gemessen, die Konfiguration liest `patch_size` und `image_size` aus `config.json`, getestet nur mit B/32).
- Determinismus über verschiedene CPUs (nur diese Maschine); die Bitgleichheit über Threads gilt für diese Maschine und diese candle-Version.
- Vorverarbeitung Stauchen gegen Center-Crop (Stufe C), Segmentierung, Index, Kalibrierung (Stufen C bis E).
- WASM-Lauf, Rechenzeit unter Last, Speicher mit Textzweig, Auswirkung von `mmap` statt Lesen der ganzen Datei.
- Die PIL-Nachbildung ist nur über das Gesamtergebnis (Logits, Hidden-State) belegt, nicht gegen PIL selbst; ein anderer Resampler (z. B. torchvision) wäre aus diesen Tests nicht unterscheidbar.

Tests des Crates: 12 Rechentests ohne Modell (Resampler, Zuschnitt, Normierung, Bikubik, int8, Frameauswahl, Konfiguration), 4 Modelltests in `tests/reference.rs` (Tokenizer, Logits, Hidden-State, Stapel/einzeln,
Laden ohne Text), die nur bei gesetztem `OXIFRAME_XCLIP_DIR` laufen und sich sonst überspringen.

Gesamtlauf `cargo test --release --workspace --no-fail-fast` mit `testdata` aus `/work/oxiframe/testdata`: 373 bestanden, 0 fehlgeschlagen, 8 ignoriert (davor 357; 16 neue Tests des Crates, die Modelltests ohne `OXIFRAME_XCLIP_DIR` überspringen sich). Mit den kleineren Clips des Arbeitsverzeichnisses schlug `query_sampling` fehl (Versatz +5,1 statt +5,0 s), unabhängig von diesem Crate.

### Stufe C: Segmentierung und Index-Raster (Stand 2026-12-21)

Ort: Versuchscrate `crates/oxiframe-xclip`. Neu: `examples/segments.rs` (Messprogramm, alle Pfade als Argumente), in `src/segment.rs` die Rechenfunktionen `segment_starts`, `index_bytes_per_vector`, `index_bytes_per_second`, `index_file_size`
(3 Rechentests), `tests/segment_index.rs` (2 Tests ohne Modell: Index mit 512 Dimensionen, Größenrechnung, `query_video_aligned` bei Abstand H). Weder CLI noch andere Crates noch das Indexformat wurden geändert,
keine neue Abhängigkeit. Aufruf: `OXIFRAME_XCLIP_DIR=... OXIFRAME_SIGLIP_DIR=... segments <phase|copies|foreign|align|bench|all> <testdata> <blender-ordner|-> <ausgabeordner>`; berechnete Vektoren stehen in
`<ausgabeordner>/vectors.txt` (hier `/tmp/claude-0/s/334558198878/scratchpad/c/`, nicht im Repo).

**Datenbasis [gemessen].** Testclips aus `/work/oxiframe/testdata` (nicht im Git): `orig.mp4` (H.264, 640×360, 25 Bilder/s, 20 s), `clip.mp4` (8 s, ab 5 s aus `orig.mp4`), `flip.mp4` (20 s), `crop.mp4` (384×216, 20 s), `reenc.mkv`
(HEVC, 320×180), `other.mp4` (20 s). Der Bildinhalt ist synthetisch (Standbild angesehen): `orig` ist eine Mandelbrot-Zoomfahrt, `other` ein schwarzweißes Game-of-Life-Muster. Blender-Filme aus `/work/oxiframe/testdata/blender` als
fremde Videos: Big Buck Bunny (1080p), Sintel (1920×818), Tears of Steel (1280×534), je 20 Segmente ab 30 s im Abstand 25 s, dazu jeder 8. Frame der Datei (ein Teil der Big-Buck-Bunny-Segmente der gestauchten Variante stammt aus einem früheren
Lauf mit jedem 4. Frame; die Frame-Wahl ist der nächste vorhandene Frame, also bis etwa 0,1 s neben dem Zielzeitpunkt). **Elephants Dream wurde von der Videokette abgelehnt** (`unsupported:frame_rate_unreliable`), es bleiben 3 Filme,
davon 2 animiert (Big Buck Bunny, Sintel). Segmentzeitstempel = Segmentanfang aus den PTS, 8 Frames gleichmäßig `Anfang + i·L/8`. Grenzen: die Testclips sind eine einzige glatte Zoomfahrt (benachbarte Segmente ähneln sich stark), `other` ist
fast schwarz; die Blender-Segmente sind wenige und zeitlich dünn gestreut; keine Handy-, Stream- oder Screenrecordings.

**Vorverarbeitung.** (a) Stauchen auf 224×224 in der Videokette (wie bisher); (b) PIL-Bilinear auf die kurze Seite 224 und Zuschnitt in der Mitte aus den Originalframes (der Code aus Stufe B; bei den Filmen auf dem Originalframe gerechnet).
B0 nutzt wie `src/embed.rs` immer die gestauchten Frames (SigLIP ist auf Stauchung trainiert); B0 hat deshalb keine Crop-Variante.

#### 1. Kopien gegen fremdes Video, phasengleich (Segmente bei Vielfachen von L, je Video 10, 5, 2 Segmente)

| L (s) | Merkmal | flip min bis max | crop min bis max | reenc min bis max | `other` größter Wert (alle Paare) | Trennabstand |
|---|---|---|---|---|---|---|
| 2 | X-CLIP gestaucht | 0,973 bis 0,991 | 0,856 bis 0,956 | 0,860 bis 0,978 | 0,720 | +0,137 |
| 2 | X-CLIP Crop | 0,958 bis 0,993 | 0,897 bis 0,959 | 0,854 bis 0,943 | 0,724 | +0,130 |
| 2 | B0 | 0,989 bis 0,998 | 0,965 bis 0,981 | 0,921 bis 0,964 | 0,711 | +0,209 |
| 4 | X-CLIP gestaucht | 0,976 bis 0,993 | 0,926 bis 0,955 | 0,881 bis 0,975 | 0,681 | +0,200 |
| 4 | X-CLIP Crop | 0,968 bis 0,993 | 0,928 bis 0,962 | 0,874 bis 0,938 | 0,712 | +0,162 |
| 4 | B0 | 0,993 bis 0,997 | 0,972 bis 0,981 | 0,928 bis 0,963 | 0,712 | +0,216 |
| 8 | X-CLIP gestaucht | 0,991 bis 0,995 | 0,959 bis 0,960 | 0,960 bis 0,977 | 0,688 | +0,271 |
| 8 | X-CLIP Crop | 0,988 bis 0,994 | 0,956 bis 0,957 | 0,920 bis 0,927 | 0,709 | +0,211 |
| 8 | B0 | 0,994 bis 0,998 | 0,979 bis 0,983 | 0,945 bis 0,958 | 0,703 | +0,242 |

Trennabstand = kleinster Kopienwert (flip, crop, reenc) minus größter `other`-Wert. Der Center-Crop ist auf diesen Clips nicht besser als das Stauchen: kleinerer Trennabstand bei allen L, bei Re-Encode niedriger, nur bei `crop.mp4` und L = 2
höher (Minimum 0,897 gegen 0,856). Kosten der Crop-Vorverarbeitung: 0,022 s je Segment bei 640×360 [gemessen]. Die Werte für `crop.mp4` sind außerdem durch die Zoomfahrt verzerrt (ein Ausschnitt einer Zoomfahrt ähnelt einem späteren Zeitpunkt, siehe 4).

#### 2. Phase: `clip.mp4` gegen den passenden Ausschnitt in `orig.mp4`, Versatz d in 0,25-s-Schritten

Anfrage: Segmente von `clip.mp4` bei c = 0, 1, … (7, 5 und 1 Segment für L = 2, 4, 8), Ziel: `orig.mp4` bei 5 + c + d, beide Vorzeichen von d. Zelle: Mittel (Minimum) über c und beide Vorzeichen. Alle Zeilen d = 0 bis L/2 stehen in den Rohdaten; hier eine Auswahl:

| L | d (s) | X-CLIP gestaucht | X-CLIP Crop | B0 |
|---|---|---|---|---|
| 2 | 0 | 0,999 (0,998) | 0,999 (0,998) | 0,999 (0,999) |
| 2 | 0,5 | 0,995 (0,988) | 0,996 (0,994) | 0,998 (0,997) |
| 2 | 1,0 | 0,985 (0,975) | 0,988 (0,980) | 0,996 (0,994) |
| 4 | 0 | 0,999 (0,999) | 0,999 (0,999) | 0,999 (0,999) |
| 4 | 1,0 | 0,994 (0,991) | 0,994 (0,991) | 0,998 (0,997) |
| 4 | 2,0 | 0,981 (0,959) | 0,983 (0,972) | 0,994 (0,991) |
| 8 | 0 | 0,999 (0,999) | 0,999 (0,999) | 0,999 (0,999) |
| 8 | 2,0 | 0,988 (0,987) | 0,989 (0,989) | 0,997 (0,996) |
| 8 | 4,0 | 0,957 (0,953) | 0,964 (0,960) | 0,989 (0,988) |

Kleinster Wert bei allen |d| bis H/2 (das ist der Phasenfehler des Index): X-CLIP gestaucht 0,988 (L 2, H 1), 0,975 (2, 2), 0,991 (4, 2), 0,959 (4, 4), 0,987 (8, 4), 0,953 (8, 8); X-CLIP Crop 0,994, 0,980, 0,991, 0,972, 0,989, 0,960;
B0 0,997, 0,994, 0,996, 0,991, 0,996, 0,988. Der Kosinus fällt mit dem Versatz langsam; der Verlust wächst mit L und H und ist bei B0 am kleinsten. Vorbehalt: diese Kopie stammt aus einer glatten Zoomfahrt (siehe Datenbasis); in einer Szene
mit Schnitten oder schneller Bewegung wäre der Verlust größer (nicht geprüft). Das 0,25-s-Raster ist durch die 25 Bilder/s genau auf Frames abgebildet; Zwischenwerte (Versatz zwischen zwei Frames) wurden nicht gemessen.

#### 3. Fremde Videos (Näherung der Schwelle für FPR cross)

Alle Paare aus verschiedenen Videos: `orig` gegen `other` (Segmente im Abstand L/2), alle gegen die 3 Filme, Film gegen Film. L = 2: 3841, L = 4: 2361, L = 8: 1696 Paare.

| L | Merkmal | `orig` gegen `other` max | Film gegen `orig`/`other` max | Film gegen Film max | alle fremd max | alle fremd 99,9 % | gleiches Video (`orig`, Abstand ab L) max |
|---|---|---|---|---|---|---|---|
| 2 | X-CLIP gestaucht | 0,720 | 0,536 | 0,604 | 0,720 | 0,711 | 0,978 |
| 2 | X-CLIP Crop | 0,724 | 0,579 | 0,631 | 0,724 | 0,723 | 0,982 |
| 2 | B0 | 0,712 | 0,701 | 0,850 | 0,850 | 0,821 | 0,994 |
| 4 | X-CLIP gestaucht | 0,682 | 0,517 | 0,549 | 0,682 | 0,679 | 0,964 |
| 4 | X-CLIP Crop | 0,713 | 0,574 | 0,566 | 0,713 | 0,707 | 0,968 |
| 4 | B0 | 0,712 | 0,704 | 0,831 | 0,831 | 0,824 | 0,989 |
| 8 | X-CLIP gestaucht | 0,688 | 0,548 | 0,593 | 0,688 | 0,685 | 0,908 |
| 8 | X-CLIP Crop | 0,709 | 0,577 | 0,624 | 0,709 | 0,708 | 0,927 |
| 8 | B0 | 0,703 | 0,748 | 0,835 | 0,835 | 0,834 | 0,973 |

Die letzte Spalte ist keine Fremdmessung: sie zeigt, wie ähnlich verschiedene Stellen derselben Zoomfahrt sind (`samefilm`-Verwechslung, H1). Sie liegt für alle Merkmale über dem größten Fremdwert; mit einer Schwelle über dem Fremdmaximum
wären diese Verwechslungen auf diesem Clip nicht trennbar (die Zoomfahrt ist kein `samefilm`-Material, H1 bleibt für Stufe D offen). B0 ist bei den Blender-Filmen auffällig ähnlich (0,83 bis 0,85 zwischen verschiedenen Filmen); die Ursache wurde nicht untersucht.

#### 4. Index (`OXIEMB01`, int8) und `query_video_aligned`

**Befund Dimension.** `EmbIndexWriter` und `EmbIndex` nehmen **keine** feste Länge 768 an: `create` erlaubt 1 bis 65 536, `add_video` prüft gegen die angegebene `dim`; `DIMENSIONS = 768` gilt nur für `Embedder` und die CLI. Ein Index mit `dim` 512 und eigener
`model_id` lässt sich also ohne Änderung am Hauptcrate schreiben, laden, per `verify` prüfen und durchsuchen; `check_model` lehnt eine fremde `model_id` ab (im Test geprüft). B0 hat dagegen 768 Dimensionen (Mittel von SigLIP-Vektoren) und damit 784 Byte je Vektor.
Index je (L, H, Merkmal): `orig.mp4` mit Segmenten bei Vielfachen von H (Ablenker: die 3 Filme mit je 20 Segmenten im Abstand 25 s, `other.mp4` nicht im Index); Anfragen: `clip.mp4` (8 s), `flip.mp4`, `crop.mp4`, `reenc.mkv`, `orig.mp4`
je als 12-s-Ausschnitt ab 5 s und ab 6,5 s (Anfragezeit ab 0, erwarteter Versatz 5 s bzw. 6,5 s; `clip.mp4`: 5 s), dazu `other.mp4` ab 5 s und 6,5 s als Negative: 9 positive, 2 negative Anfragen. Schwelle = größter Fremdwert aus 3 plus 0,005
(zweite Schwelle: 99,9-%-Wert, sie liefert dieselben Treffer bis auf 1 Fehlalarm bei X-CLIP Crop, L = 8, wo der 99,9-%-Wert 0,708 knapp unter dem Fremdmaximum 0,709 liegt). `AlignConfig`: `offset_tolerance` = H (Abtastabstand), `max_gap` = max(5, 2H),
`min_matches` 2 bei H <= 2, sonst 1 (der Standardwert 3 ist mit 8-s-Anfragen und H >= 2 nicht erreichbar: eine 8-s-Anfrage hat bei H = 4 nur 1 bis 2 Segmente; mit `min_matches` 1 statt 2 änderte sich bei H <= 2 die Zahl richtiger Treffer nicht).

| L | H | Merkmal | richtig (davon Versatzfehler <= H/2) | Versatzfehler Median / max (s) | Segmente je Treffer | Dichte | Fehlalarm `other` |
|---|---|---|---|---|---|---|---|
| 2 | 1 | X-CLIP gestaucht | 7/9 (7) | 0,0 / 0,5 | 1,6 | 0,86 | 0/2 |
| 2 | 1 | X-CLIP Crop | 7/9 (7) | 0,0 / 0,5 | 1,6 | 0,87 | 0/2 |
| 2 | 1 | B0 | 7/9 (6) | 0,5 / 1,0 | 1,7 | 0,76 | 0/2 |
| 2 | 2 | X-CLIP gestaucht | 7/9 (7) | 1,0 / 1,0 | 1,3 | 0,86 | 0/2 |
| 2 | 2 | X-CLIP Crop | 7/9 (7) | 1,0 / 1,0 | 1,4 | 0,85 | 0/2 |
| 2 | 2 | B0 | 7/9 (7) | 1,0 / 1,0 | 1,9 | 0,91 | 0/2 |
| 4 | 2 | X-CLIP gestaucht | 7/9 (7) | 1,0 / 1,0 | 1,1 | 0,88 | 0/2 |
| 4 | 2 | X-CLIP Crop | 7/9 (7) | 1,0 / 1,0 | 1,1 | 0,92 | 0/2 |
| 4 | 2 | B0 | 7/9 (7) | 1,0 / 1,0 | 1,3 | 0,88 | 0/2 |
| 4 | 4 | X-CLIP gestaucht | 9/9 (8) | 1,5 / 3,0 | 1,1 | 0,96 | 0/2 |
| 4 | 4 | X-CLIP Crop | 9/9 (7) | 1,5 / 3,0 | 1,4 | 0,93 | 0/2 |
| 4 | 4 | B0 | 9/9 (7) | 1,5 / 3,0 | 1,1 | 1,00 | 0/2 |
| 8 | 4 | X-CLIP gestaucht | 9/9 (8) | 1,5 / 3,0 | 1,2 | 1,00 | 0/2 |
| 8 | 4 | X-CLIP Crop | 9/9 (6) | 1,5 / 3,0 | 1,1 | 1,00 | 0/2 |
| 8 | 4 | B0 | 9/9 (7) | 1,5 / 3,0 | 1,0 | 1,00 | 0/2 |
| 8 | 8 | X-CLIP gestaucht | 9/9 (9) | 3,0 / 3,0 | 1,0 | 1,00 | 0/2 |
| 8 | 8 | X-CLIP Crop | 9/9 (9) | 3,0 / 3,0 | 1,0 | 1,00 | 0/2 |
| 8 | 8 | B0 | 9/9 (9) | 3,0 / 3,0 | 1,0 | 1,00 | 0/2 |

„richtig“ = bestes Video ist `orig.mp4` und das Segment mit den meisten Treffern hat einen Versatzfehler <= H. Befunde [gemessen]:
- Die Stelle in `orig.mp4` wird in allen Konfigurationen gefunden, der Versatz stimmt aber nur auf etwa H/2 genau (bei H = 1 bis 0,5 s, bei H = 8 bis 3 s): Anfrage- und Indexsegmente liegen nicht phasengleich, das Alignment kann nur Indexabstände wiedergeben.
  Segmente je Treffer 1,0 bis 1,9 und Dichte 0,76 bis 1,0: die Treffer bilden bei grobem Raster kurze Abschnitte, keine lange Diagonale.
- `crop.mp4` fehlt bei H <= 2 mit allen Merkmalen (Versatzfehler +3,0 bis +4,0 s, also falsche Stelle): die Zuschnitt-Kopie einer Zoomfahrt ähnelt einem späteren Zeitpunkt der Fahrt. Bei H >= 4 zählt dieser Fall nur wegen der Toleranz H als richtig (Fehler 3,0 s gegen H/2 = 2 s bei H = 4). Das ist ein Artefakt des Testclips, kein Merkmal der Modelle; es zeigt aber, dass Crop-Kopien einer Zoomfahrt im Segmentindex die Stelle nicht eindeutig ergeben.
- `other.mp4` ergibt bei beiden Schwellen kein Treffer-Video (0/2 bei Schwelle Fremdmaximum plus 0,005); es steht nicht im Index, also ist das die Prüfung gegen die Ablenker (3 Filme) und `orig.mp4`.
- X-CLIP und B0 liefern dieselbe Zahl richtiger Treffer; B0 hat bei L = 2, H = 1 einen größeren Versatzfehler (Median 0,5 gegen 0,0 s), bei L = 4, 8 gleich.

**Indexgröße** (int8, nur `orig.mp4`, 19,96 s, Datei einschließlich Kopf 64 Byte und Videoliste 24 Byte):

| L | H | Segmente | X-CLIP Datei (Byte) | X-CLIP Byte je s Film | Vektoren Byte je s (528/H) | B0 Datei (Byte) | B0 Byte je s |
|---|---|---|---|---|---|---|---|
| 2 | 1 | 19 | 10 120 | 507,0 | 528 | 14 984 | 750,7 |
| 2 | 2 | 10 | 5368 | 268,9 | 264 | 7928 | 397,2 |
| 4 | 2 | 9 | 4840 | 242,5 | 264 | 7144 | 357,9 |
| 4 | 4 | 5 | 2728 | 136,7 | 132 | 4008 | 200,8 |
| 8 | 4 | 4 | 2200 | 110,2 | 132 | 3224 | 161,5 |
| 8 | 8 | 2 | 1144 | 57,3 | 66 | 1656 | 83,0 |

Die Rechnung des Plans stimmt: 528 Byte je Vektor (512 + 16), bei H = 2 s 264 Byte je Sekunde Film, am Index nachgeprüft (10 Vektoren mal 528 plus 88 Byte Kopf und Liste gleich 5368). Dateigröße je Sekunde weicht ab, weil nur Segmente zählen, die ganz in den Film passen
(L = 4 bei 20 s: 9 statt 10). Bei SigLIP je Frame mit 1 Bild/s sind es 784 Byte je Sekunde, für B0 mit H = 2 s 392.

#### 5. Rechenzeit je Sekunde Film

Median über 5 Läufe nach einem Aufwärmlauf, 6 Kerne (Standard), nur Modell (Dekodieren gleich für alle Verfahren und nicht eingerechnet); Last (`uptime`, Lastmittel 1 Minute) 2,17 vor und 3,29 nach dem Lauf (die Maschine ist nicht leer).
X-CLIP B/32: 0,492 s je Segment im Stapel von 5 (Läufe 2,462 2,464 2,449 2,381 2,484 s für 5), 0,671 s für ein einzelnes Segment; SigLIP B/16 mit 8 Frames (ein B0-Segment): 1,598 s, also 0,200 s je Frame; Crop-Vorverarbeitung 0,022 s je Segment (640×360).

| H (s) | X-CLIP gestaucht | X-CLIP Crop | B0 (8 SigLIP-Frames je Segment) | SigLIP je Frame, 1 Bild/s |
|---|---|---|---|---|
| 1 | 0,492 s | 0,514 s | 1,598 s | 0,200 s |
| 2 | 0,246 s | 0,257 s | 0,799 s | |
| 4 | 0,123 s | 0,128 s | 0,399 s | |
| 8 | 0,062 s | 0,064 s | 0,200 s | |

Der Planwert „etwa 0,45 s je Sekunde Video bei H = 2 s“ (Abschnitt 6, geschätzt) ist damit auf der Maschine 0,25 s [gemessen]. B0 kostet bei gleichem H das 3,2-Fache von X-CLIP, weil es 8 SigLIP-Frames je Segment rechnet; Frames, die benachbarte Segmente teilen,
wurden nicht wiederverwendet (bei L > H wäre das möglich und würde B0 verbilligen; nicht gemessen). Das Dekodieren der langen Filme (einkernig, mehrere Minuten je Film) ist nicht Teil dieser Zahlen.

#### 6. Abbruchkriterien der Stufe C

**(i) Ähnlichkeit einer exakten Kopie bei Versatz H/2 unter der Schwelle für FPR cross <= 1e-3: nicht erfüllt, auf dieser Datenbasis.** Der kleinste Kosinus bei |Versatz| <= H/2 liegt bei X-CLIP gestaucht zwischen 0,953 und 0,991, bei X-CLIP Crop zwischen 0,960 und 0,994, bei B0 zwischen 0,988 und 0,997, in
allen 18 Kombinationen (L, H, Merkmal) über dem größten Fremdwert (Abstand 0,145 bis 0,309; B0 knapper als X-CLIP, 0,145 bis 0,165 gegen 0,251 bis 0,309) und über dem 99,9-%-Wert. **Die Näherung ist schwach:** (1) das Fremdmaximum aus 1696 bis 3841 Paaren ist kein
FPR 1e-3 mit Wilson-Grenze; die Paare sind zudem stark abhängig (wenige Videos, je Film 20 Segmente), die effektive Stichprobe ist klein; (2) die Fremdseite besteht aus 2 synthetischen Clips und 3 Filmen (2 animiert); (3) die Kopienseite (Phase) stammt von einer einzigen glatten
Zoomfahrt; (4) die Schwelle des Kalibrierkorpus (240 Positive, `samefilm`, mehr Filme) kommt erst in Stufe D. Das Ergebnis heißt: das Kriterium löst auf diesen Daten nicht aus, es ist aber keine Entlastung für Szenen mit Schnitten oder schneller Bewegung. Auffällig
bleibt, dass das gleiche Video an anderer Stelle (Spalte „gleiches Video“, 0,908 bis 0,994) über dem Fremdmaximum liegt; ob das bei echtem `samefilm`-Material trennbar ist, entscheidet Stufe D (H1).

**(ii) B0 auf den Testclips nicht schlechter als X-CLIP: nicht entscheidbar auf den Testclips, Stufe D nötig.** Trennabstand (Abschnitt 1): B0 +0,209 / +0,216 / +0,242 gegen X-CLIP gestaucht +0,137 / +0,200 / +0,271 für L = 2 / 4 / 8, also B0 besser bei L = 2 und 4 (+0,072; +0,016), schlechter bei L = 8 (−0,029).
Gegen die Blender-Filme dreht sich das Bild: B0 hat dort Fremdwerte bis 0,85 (X-CLIP bis 0,72), der Abstand der Kopien zum Fremdmaximum ist bei B0 kleiner (Abschnitt 6 (i)). Das Alignment ergibt gleiche Trefferzahlen (7/9 und 9/9); B0 hat bei L = 2, H = 1 einen größeren
Versatzfehler. Die Unterschiede sind klein und gemischt und beruhen auf 5 synthetischen Videos (bei L = 8 nur 2 Segmente je Video); formal wäre „B0 nicht schlechter“ nach dem Trennabstand bei zwei von drei Längen erfüllt, ich werte das nicht als erfülltes
Abbruchkriterium, weil die Gegenrichtung (Blender-Fremdwerte) und die kleine Stichprobe dagegen sprechen. Die Entscheidung, ob die Studie hier endet, liegt beim Auftraggeber; der Plan sieht dafür Stufe D vor, die B0 und X-CLIP auf dem Kalibrierkorpus gegeneinander misst.

**Zu den Hypothesen.** H1 (`samefilm`): auf den Testclips nicht prüfbar. H8 (gleicher Speicher): der Index braucht bei H = 2 s 264 Byte je Sekunde gegen 784 bei SigLIP mit 1 Bild/s; ein Clip-Recall bei gleichem Budget wurde nicht gemessen (nur 9 positive Anfragen, Stufe D).
Eine Aussage über H2 bis H7 folgt erst aus Stufe D.

**Was nicht geprüft ist.** Phase auf bewegten Realszenen und mit Schnitten; Versatz zwischen zwei Frames; Recall und FPR auf dem Kalibrierkorpus; Rechenzeit unter 1 Thread; Wiederverwendung gemeinsamer Frames bei B0; B/16; WASM; die Ursache der hohen B0-Werte zwischen
verschiedenen Filmen; Elephants Dream (von der Videokette abgelehnt); der Versatz wurde mit beiden Vorzeichen, aber nur an einer Kopie (`clip.mp4`) gemessen.


### Stufe D: Kalibrierung gegen SigLIP und B0 (Stand 2026-12-22)

Ort: Versuchscrate `crates/oxiframe-xclip`, neu `examples/stufe_d.rs` (Befehle `compute`, `eval`, `bench`). In `src/eval.rs` kam nur eine Methode hinzu: `EvalCtx::with_genuine_window(sekunden)` (Standard unverändert
`GENUINE_WINDOW` = 0,5 s; ein Rust-Test `genuine_window_is_configurable`). Die Auswertung (`evaluate_clip`, `sweep_frames`, `sweep_pairs`, `recommend`, `analyze`, `eval_align_categories`) ist unverändert; `stufe_d eval` liefert ihr
Segmente als `QueryFrame`/`TargetMeta` (Zeit = Segmentanfang). Hauptprogramm, Indexformat `OXIEMB01` und `Cargo.lock` sind unverändert. Die Rohdaten liegen **nicht im Repo** unter `/work/xclip-stufe-d/`
(`vec/` Vektoren je Video, `eval/` mit `kurz.md`, `vergleich.md`, `summary.md`, `analyse/` mit den CSV und Abschnitten von `analyze`, `log/`). Alle Zahlen: **[gemessen]**, 2026-12-22, Rechner mit fremder Last
(Lastmittel zeitweise über 40, Swap voll).

**Aufruf.** `OXIFRAME_XCLIP_DIR=models/xclip-b32 OXIFRAME_SIGLIP_DIR=<siglip> RAYON_NUM_THREADS=1 STUFE_D_PART=sig|xcl stufe_d compute <korpus> <blender> <vec>` (mehrere Prozesse teilen sich die Videos über Claim-Dateien),
danach `stufe_d eval <korpus> <vec> <korpus>/films-all-aus.idx <eval>`; Tempo: `stufe_d bench <korpus> <clip>` mit `RAYON_NUM_THREADS=1` und `4`. Modelle: X-CLIP `models/xclip-b32` (SHA-256 `abf286e8…` geprüft), SigLIP aus dem
Arbeitsordner der Stufen B/C (SHA-256 `2c63cb7d…` entspricht `scripts/fetch-model.sh`); nichts wurde heruntergeladen.

#### 1. Aufbau und Abweichungen vom Plan

- **Teilmenge.** `emb = 1` (294 Clips) **ohne Elephants Dream** (Film und seine 72 Clips; die Kette lehnt den Film ab) und ohne **20 Positive aus den Sintel-Basisclips b06 und b11** (Kette lehnt sie mit
  `unsupported:start_time` ab). Es bleiben 202 Clips: 160 Positive (16 Basisclips mal 10 Varianten), 36 `samefilm` (12 Hold-out-Fenster, je 3 Varianten), 6 `synthetic`; Filmindex aus 3 Filmen (Big Buck Bunny, Sintel,
  Tears of Steel). Alle Reihen (SigLIP je Frame, B0, X-CLIP) laufen auf genau diesen Clips und Filmen; die Zahlen sind daher **nicht** mit den 4-Filme-Zahlen aus [kalibrierung.md](kalibrierung.md) Abschnitt 3 gleichzusetzen.
- **Prüfung der Referenz.** Aus dem alten Eval-Lauf (`testdata/corpus/eval/emb/clips_emb_f32.csv`, 4 Filme, 1 s Raster) ergeben die `samefilm`-Paare ohne Elephants Dream bei 0,90 / `min_share` 0,1 genau 25 von 108 = 0,231; die neu gerechnete
  SigLIP-Reihe liefert bei 0,90 / 0,1 ebenfalls 0,231 (Stufe 50), Clip-Recall 0,975 wie im alten Lauf. Das „heute 0,146“ aus Abschnitt 8 gilt für 192 Paare mit Elephants Dream (dort fast nur Nullen); **auf dieser Teilmenge ist die
  Vergleichszahl 0,231** (nicht 0,146). Das Neurechnen reproduziert also den bestehenden Eval.
- **Merkmale.** SigLIP je Frame im 1-s-Raster (nächster Frame zu k s); B0 = L2-normiertes Mittel der 8 SigLIP-Vektoren eines Segments (gestauchte 224er-Frames wie `src/embed.rs`); X-CLIP B/32 gestaucht (8 Frames, `embed_segments`,
  L2-normiert). Segmente bei `k·H` ab Zeit 0, 8 Frames bei `Anfang + i·L/8` (Code aus Stufe C). **Rastern (L, H) = (4, 2) und (8, 4)** aus Stufe C (je ein Raster mit H = L/2; (2, 1), (2, 2), (4, 4), (8, 8) nicht gerechnet:
  Rechenzeit, und H = L/2 hat in Stufe C den kleinsten Phasenfehler). Frames der Filme: nur die dem 0,5-s-Raster nächsten (Speicher; Zeiten aus den PTS, Abweichung vom Raster <= 0,06 s geprüft), Clips vollständig.
- **Nicht gerechnet: X-CLIP mit Center-Crop.** Begründung: Stufe C fand ihn auf den Testclips nicht besser (nur Crop-Clip, L = 2), die Rechenzeit lag schon über dem Budget (Unterabschnitt 3), und B0 hat keine Crop-Variante. Das
  schwache `crop20`-Ergebnis des gestauchten X-CLIP (unten) ist damit in Stufe D **nicht** gegen die Crop-Variante geprüft (nachgemessen: siehe „Stufe D, Nachmessung“ unten). **B/16: nicht begonnen** (B/32 ist nicht weiterverfolgenswert, Unterabschnitt 4; außerdem Budget).
- **Auswertung.** Raster 0,500 bis 0,995 in 0,005 (statt 0,800 ab; X-CLIP-Kosinus liegt tiefer), Boden 0,5. Echter Treffer bei Segmenten: Start des Index-Segments <= L/2 neben dem Start der Wahrheit (Überlappung mindestens halbe
  Segmentlänge, Tempo 1), bei SigLIP je Frame wie bisher 0,5 s. Hold-out-Maske und „Wahrheit ± 10 s“ wie im Eval. **Qualitätsfilter** (PDQ-Qualität >= 50, Filme aus `films-all-aus.idx`, Clips mit 0,5-s-Abstand neu gehasht):
  Segment gilt, wenn mindestens 5 von 8 Frames Qualität >= 50 haben (Regel „Median“, Reihen `_q50`); Gegenprobe „alle 8 Frames“ (`_q50min`) und ohne Filter (`_q0`). `min_share` 0,05 bis 0,5 wie im Eval.
- **Clips ohne Segment.** Bei L = 8 haben die 6-s-Clips (4 der 16 Basisclips) kein Segment und können nie gefunden werden. In den Tabellen steht deshalb der Clip-Recall zweimal: **alle** Positive und **nur Clips mit mindestens einem
  Segment**. Bei (4, 2) gibt es keinen Unterschied.

#### 2. Ergebnisse (Stufe 50, Regel Median; Frame bzw. Segment als Einheit)

| Reihe | Ziel A (FPR cross <= 1e-3) | TPR bei Ziel A | FPR cross [Wilson oben] | max F1 | Clip-Recall bei Ziel A, `min_share` 0,1 (alle / nur mit Segment) | `samefilm`-Treffer bei Ziel A | LOFO-Verschiebung Ziel A / max F1 | Alignment-Recall (Standard 3/5/3) |
|---|---|---|---|---|---|---|---|---|
| SigLIP je Frame | 0,870 | 0,886 | 7,4e-4 [2,7e-3] | 0,850 | 0,994 / 0,994 | 0,250 | 0,025 / 0,005 | 0,869 |
| B0 (4, 2) | 0,890 | 0,949 | 8,7e-4 [4,9e-3] | 0,870 | 0,994 / 0,994 | 0,287 | 0,005 / 0,020 | 0,637 |
| X-CLIP (4, 2) | 0,875 | 0,858 | 0 [3,3e-3] | 0,750 | 0,938 / 0,938 | 0,093 | 0,005 / 0,125 | 0,500 |
| B0 (8, 4) | 0,910 | 0,924 | 0 [9,0e-3] | 0,875 | 0,688 / 0,965 | 0,259 | 0,040 / 0,010 | 0,206 |
| X-CLIP (8, 4) | 0,875 | 0,812 | 0 [9,0e-3] | 0,730 | 0,694 / 0,974 | 0,083 | 0,010 / 0,130 | 0,125 |

Einheiten: SigLIP 2706 Frames, (4, 2) 1153 Segmente, (8, 4) 421 Segmente; `samefilm` je 108 Clip/Film-Paare aus 36 Clips (nur 12 verschiedene Hold-out-Fenster). Der Ziel-A-Wert von X-CLIP liegt bei 0,875, weit über dem
Fremdmaximum 0,72 aus Stufe C (dort 3 Filme, 20 Segmente je Film); woher die Fremdwerte bis 0,87 stammen, wurde nicht untersucht. Das Raster-Optimum für max F1 (0,730 bis 0,750) liegt bei X-CLIP mit FPR cross 0,13 weit entfernt
von Ziel A und ist zwischen den Filmen instabil (LOFO 0,12 bis 0,13).

**TPR je Kategorie bei Ziel A der jeweiligen Reihe (Frame bzw. Segment):**

| Reihe | gesamt | copy | eq | pal | crop10 | scale50 | crop20 | crf35 | hflip | logo | combo_b |
|---|---|---|---|---|---|---|---|---|---|---|---|
| SigLIP je Frame (0,870) | 0,886 | 0,964 | 0,947 | 0,933 | 0,954 | 0,961 | 0,902 | 0,904 | 0,796 | 0,884 | 0,647 |
| B0 (4, 2) (0,890) | 0,949 | 1,000 | 0,992 | 1,000 | 0,992 | 1,000 | 0,976 | 0,984 | 0,902 | 0,951 | 0,730 |
| X-CLIP (4, 2) (0,875) | 0,858 | 0,967 | 0,927 | 0,956 | 0,886 | 0,959 | 0,568 | 0,869 | 0,910 | 0,893 | 0,713 |
| X-CLIP minus SigLIP | -0,028 | +0,003 | -0,020 | +0,022 | -0,068 | -0,002 | -0,334 | -0,035 | +0,113 | +0,009 | +0,066 |
| X-CLIP minus B0 | -0,091 | -0,033 | -0,065 | -0,044 | -0,106 | -0,041 | -0,408 | -0,115 | +0,008 | -0,057 | -0,016 |
| B0 (8, 4) (0,910) | 0,924 | 1,000 | 1,000 | 1,000 | 1,000 | 1,000 | 0,958 | 0,977 | 0,864 | 0,896 | 0,625 |
| X-CLIP (8, 4) (0,875) | 0,812 | 0,909 | 0,864 | 1,000 | 0,841 | 0,932 | 0,583 | 0,841 | 0,886 | 0,792 | 0,646 |
| X-CLIP (8, 4) minus SigLIP | -0,074 | -0,055 | -0,083 | +0,067 | -0,113 | -0,029 | -0,319 | -0,063 | +0,090 | -0,092 | -0,001 |
| X-CLIP (8, 4) minus B0 (8, 4) | -0,112 | -0,091 | -0,136 | +0,000 | -0,159 | -0,068 | -0,375 | -0,136 | +0,023 | -0,104 | +0,021 |

Je Kategorie 16 Basisclips (Clip-Ebene: Schritte von 0,0625; X-CLIP (4, 2) hat in **allen** Kategorien 0,938, vermutlich verfehlt er überall denselben einen Basisclip (nicht geprüft)). Die Tabelle mit dem Clip-Recall je Kategorie, alle Unterlagen
(`min_share` 0,05 bis 0,5, Alignment-Raster, LOFO je Film) stehen in `eval/summary.md` und `eval/vergleich.md`.

**Betriebspunkte bei gleichem Clip-Recall** (`min_share` 0,1; nur Clips mit Segment; je Ziel die strengste Schwelle; `samefilm`-Treffer / FPR cross auf Clip-Ebene):

| Recall-Ziel | SigLIP je Frame | B0 (4, 2) | X-CLIP (4, 2) | B0 (8, 4) | X-CLIP (8, 4) |
|---|---|---|---|---|---|
| >= 0,90 | 0,102 / 0 (Schwelle 0,935) | 0,167 / 0 (0,945) | 0,056 / 0 (0,910) | 0,194 / 0 (0,940) | 0,028 / 0 (0,915) |
| >= 0,93 | 0,111 / 0 (0,930) | 0,204 / 0 (0,935) | 0,083 / 0 (0,885) | 0,213 / 0 (0,925) | 0,046 / 0 (0,895) |
| >= 0,95 | 0,148 / 0 (0,920) | 0,222 / 0 (0,930) | 0,157 / **0,041** (0,850) | 0,231 / 0 (0,920) | 0,056 / 0 (0,885) |
| >= 0,96 | 0,176 / 0 (0,910) | 0,222 / 0 (0,925) | 0,194 / **0,086** (0,830) | 0,231 / 0 (0,920) | 0,056 / 0 (0,880) |

Fester Punkt 0,90 / 0,1 (heutiger SigLIP-Standard): SigLIP Clip-Recall 0,975, `samefilm` 0,231; X-CLIP (4, 2) 0,925 und 0,056; X-CLIP (8, 4) 0,930 (nur mit Segment; alle 0,662) und 0,037.

**Ohne PDQ-Qualitätsfilter (`_q0`):** SigLIP je Frame erreicht FPR cross <= 1e-3 bei keiner Schwelle (bei max F1 0,850: 0,044); B0 (4, 2) erst bei 0,995 und X-CLIP (4, 2) bei 0,990, dort mit TPR 0,10 und 0,09 (praktisch unbrauchbar, wie
in [kalibrierung.md](kalibrierung.md) Abschnitt 1 für SigLIP); bei (8, 4) geht es ohne Filter (B0 0,920 TPR 0,915; X-CLIP 0,875 TPR 0,823, Wilson-Obergrenze 7,8e-3),, aber nur mit wenigen hundert Einheiten. Die Regel „alle 8 Frames“ (`_q50min`)
ändert wenig (X-CLIP (4, 2): TPR 0,853, Clip-Recall 0,919).

**Alignment** (Standardkonfiguration, Ziel A, `eval_align_categories`): Recall SigLIP 0,869, B0 (4, 2) 0,637, X-CLIP (4, 2) 0,500, B0 (8, 4) 0,206, X-CLIP (8, 4) 0,125; falsche Segmente auf den 338 Negativen: 0 bei allen; auf `samefilm`
(108 Paare): SigLIP 24, B0 (4, 2) 15, X-CLIP (4, 2) 0, B0 (8, 4) 15, X-CLIP (8, 4) 0. Mit auf das Raster angepasster Konfiguration (Toleranz H, Lücke max(5, 2H), `min_matches` 1 oder 2) ändert sich der Recall kaum (X-CLIP (4, 2) 0,500,
(8, 4) 0,156); Startfehler (Median) 0,4 s bei (4, 2), 0,9 s bei X-CLIP (8, 4), p95 bis 16 s. Die Ortung ist mit Segmenten deutlich schlechter als mit Frames (Rasterauflösung H, 6-s-Clips bei L = 8 ohne Segment).

#### 3. Kosten

CPU-Sekunden aus `stufe_d bench` auf dem Clip `big_buck_bunny-b00_copy.mp4` (Median von 5, nur Modell, Frames vorher dekodiert; Lastmittel 1,4 bis 2,7 vor dem Lauf, nicht leer): 1 Thread **SigLIP 0,632 s je Frame,
X-CLIP 1,160 s je Segment**; 4 Threads 0,778 und 1,512 s (Wand 0,231 und 0,514 s). Je Sekunde Film (1 Thread; Dekodieren gleich für alle Verfahren und nicht eingerechnet):

| Verfahren | CPU-s je s Film | Faktor gegen SigLIP 1 Bild/s | Indexbytes je s Film (int8, Vektor plus 16 Byte) |
|---|---|---|---|
| SigLIP je Frame, 1 Bild/s | 0,632 | 1,0 | 784 (f32: 3088) |
| X-CLIP (4, 2) | 0,580 | **0,92** | 264 (f32: 1032) |
| X-CLIP (8, 4) | 0,290 | 0,46 | 132 (f32: 516) |
| B0 (4, 2), ohne Wiederverwendung der Frames | 2,53 | 4,0 | 392 |
| B0 (4, 2), mit gemeinsamen Frames (2 Frames/s) | 1,26 | 2,0 | 392 |
| B0 (8, 4), ohne Wiederverwendung | 1,26 | 2,0 | 196 |
| B0 (8, 4), mit gemeinsamen Frames (1 Frame/s) | 0,632 | 1,0 | 196 |

Indexbytes aus den Formeln von Stufe C (`index_bytes_per_second`), nicht an neuen Indexdateien nachgemessen. Das Dekodieren der Filme ist kein Randposten: aus dem Lauf für Tears of Steel (4 Threads) folgen grob 0,35 CPU-s je Filmsekunde
(1280×534; nicht isoliert gemessen), bei 1080p mehr. **Rechenzeit der Stufe:** die Prozesse haben zusammen rund 18 500 CPU-s gebraucht (5,1 CPU-Stunden, gemessen am Prozessende) plus etwa 3900 CPU-s zweier abgebrochener Prozesse zu Beginn
(grob 1,1 CPU-Stunden, aus `ps` abgelesen); die Modellarbeit allein ergibt aus den Zählungen (11 862 SigLIP-Frames, 3927 X-CLIP-Segmente) und den Messwerten 3,35 CPU-Stunden. Das Budget des Plans (2 bis 4 CPU-Stunden, Abschnitt 8) ist mit
der Gesamtzahl (rund 6 CPU-Stunden, davon viel Dekodieren, weil `sig` und `xcl` getrennt dekodierten) **überschritten**, die reine Modellarbeit liegt darin. Ursachen: ein Fehler beim Dateinamen der ersten Prozesse (zwei Prozesse mussten neu starten,
Ergebnisse für Big Buck Bunny blieben erhalten), ein vergessener Claim (Tears of Steel SigLIP erst nachgeholt) und die fremde Last. Wegen der Überschreitung wurde auf B/32 beschränkt und Center-Crop weggelassen (Unterabschnitt 1).

#### 4. Bedingungen aus Abschnitt 8, Punkt für Punkt

Vergleichsbasis überall dieselbe Teilmenge (Unterabschnitt 1), Stufe 50, Regel Median. „X-CLIP“ steht für (4, 2) und (8, 4); die Zahlen stammen aus den Tabellen oben.

| # | Bedingung | (4, 2) | (8, 4) |
|---|---|---|---|
| a | Bei gleicher Kopien-TPR (Clip-Recall `min_share` 0,1 nicht unter 0,96) `samefilm` auf Clip-Ebene mindestens halbiert (SigLIP auf dieser Teilmenge: 0,176 bei Recall 0,969; bei 0,90 / 0,1: 0,231) | **nicht erfüllt.** Recall >= 0,96 erst bei Schwelle 0,830 mit `samefilm` 0,194 (höher als bei SigLIP: 0,176) und FPR cross auf Clip-Ebene 0,086. Bei Ziel A (0,875) ist `samefilm` 0,093 (gegen SigLIP 0,250 bei dessen Ziel A), aber der Recall nur 0,938 (SigLIP 0,994; in jeder Kategorie fehlt ein Basisclip von 16) | **nur bedingt erfüllt.** Auf den Clips mit mindestens einem Segment: Recall 0,965 bei 0,880, `samefilm` 0,056 (SigLIP 0,176, B0 0,231), FPR cross Clip 0. **Über alle Clips nicht erfüllt:** Recall 0,694 bei Ziel A, weil die 4 Basisclips mit 6 s kein 8-s-Segment haben (strukturell, nicht durch die Schwelle behebbar). Stichprobe: 108 abhängige Paare, 6 gegen 19 Treffer |
| b | Bei combo_b, crf35 oder logo mindestens +0,10 TPR gegenüber SigLIP **und** B0, ohne in einer anderen Kategorie mehr als 0,05 zu verlieren | **nicht erfüllt.** combo_b +0,066 / -0,016 (gegen B0), crf35 -0,035 / -0,115, logo +0,009 / -0,057; Verluste größer 0,05: crop20 -0,334, crop10 -0,068 (gegen SigLIP), gegen B0 in 9 von 10 Kategorien | **nicht erfüllt.** combo_b -0,001 / +0,021, crf35 -0,063 / -0,136, logo -0,092 / -0,104; crop20 -0,319, crop10 -0,113 |
| c | FPR cross <= 1e-3 bei einer Schwelle mit LOFO-Verschiebung <= 0,01 | **Punktschätzung erfüllt, nicht belegt:** 0 von 1153 bei 0,875, aber obere Wilson-Grenze 3,3e-3 (Plan verlangt <= 3e-3 für Ziel A; `recommend` warnt „zu wenig Negative“); LOFO 0,005 (erfüllt). Bei der Schwelle für Recall >= 0,96 (0,830) ist FPR cross Clip 0,086 (**nicht erfüllt**) | **Punktschätzung erfüllt, nicht belegt:** 0 von 421, Wilson-Grenze 9,0e-3; LOFO 0,010 (knapp erfüllt, Grenze 0,0101) |
| d | CPU je Sekunde Video höchstens das Doppelte von SigLIP | **erfüllt:** 0,92-fach (0,580 gegen 0,632 CPU-s je s), Indexbytes 264 gegen 784 | **erfüllt:** 0,46-fach, 132 Byte je s |
| B0 | Verwerfen, wenn B0 gleich gut ist | **nicht gleich gut:** B0 ist besser bei TPR (0,949 gegen 0,858), Recall (0,994 gegen 0,938) und allen Kategorien außer hflip, aber schlechter bei `samefilm` (B0 0,167 bis 0,222 gegen X-CLIP 0,056 bis 0,194 bei Recall-Zielen 0,90 bis 0,96; bei 0,95 bis 0,96 nur mit FPR cross Clip 0,04 bis 0,09 bei X-CLIP) und bei (4, 2) 2,0- bis 4,0-fach so teuer | **nicht gleich gut:** B0 TPR 0,924 gegen 0,812, bei `samefilm` 0,231 gegen 0,056 |
| Gesamt | (a oder b) und c und d, sonst Verwerfen | **Verwerfen nach der Regel:** a und b nicht erfüllt, c nicht belegt | **nicht entscheidbar / knapp:** a nur auf Clips mit Segment, b nicht erfüllt, c nicht belegt; die Regel führt hier nicht eindeutig zu „weiterverfolgen“ oder „verwerfen“ |

**Hypothesen (soweit geprüft).** H1 (`samefilm` sinkt bei gleichem Recall): bei Recall <= 0,93 sinkt `samefilm` gegenüber SigLIP (0,083 gegen 0,111 bei (4, 2); 0,046 gegen 0,111 bei (8, 4)), bei Recall 0,95 bis 0,96 nicht ((4, 2): 0,157 und 0,194 gegen
0,148 und 0,176); gegenüber B0 ist X-CLIP klar besser. H2 (Ausschnitte): nicht erfüllt, crop10 -0,068 und crop20 -0,334 (gestauchte Variante; Crop nicht gerechnet; pad43 und fps15 gehören nicht zur Teilmenge `emb = 1`). H3 (Tempo): pal +0,022,
erfüllt. H4 (combo_b, crf35, logo): gemischt, +0,066 / -0,035 / +0,009, B0 ist hier besser als X-CLIP. H5 (hflip): erfüllt, +0,113 gegen SigLIP. H6 (FPR cross <= 1e-3): Punktschätzung ja, Wilson-Grenze 3,3e-3 bis 9,0e-3, nicht belegt. H7 (flache Segmente):
ohne PDQ-Filter nur bei Schwellen von 0,99 (TPR 0,09), also nicht ohne Filter lösbar; `synthetic` (6 Clips) wurde nicht gesondert ausgewiesen. H8 (gleicher Speicher): nicht entscheidbar; SigLIP mit 3-s-Raster (gleiches Budget wie X-CLIP bei H = 2) wurde nicht gemessen.

#### 5. Grenzen und Nichtgemessenes

- **Kleine, abhängige Stichprobe.** 16 Basisclips je Kategorie, 12 Hold-out-Fenster für `samefilm` (36 Clips sind Varianten davon), drei Filme (zwei animiert). Die Wilson-Intervalle nehmen unabhängige Einheiten an, die Segmente eines Clips und
  die Varianten eines Basisclips sind es nicht; die Grenzen sind eher zu eng. Unterschiede von wenigen Paaren (6 gegen 19 `samefilm`-Treffer) tragen keine Aussage zur Streuung.
- **Gleichstand nicht prüfbar:** keine Konfidenzintervalle für Differenzen, keine Wiederholung mit anderem Seed, keine Bildmenge außer den drei Filmen. Elephants Dream und zwei Sintel-Basisclips fehlen (Kette lehnt sie ab; unverändert gelassen).
- **Nicht gemessen:** X-CLIP mit Center-Crop, B/16, (2, 1), (2, 2), (4, 4), (8, 8), int8-Indexdateien mit Suche (nur f32 gerechnet; Stufe C und [kalibrierung.md](kalibrierung.md) zeigen kleine Unterschiede), `query_video_aligned` auf dem
  Korpus (stattdessen `eval_align_categories`), Phase zwischen Anfrage- und Indexraster auf dem Korpus (steckt implizit in der Auswertung: Anfangszeiten der Basisclips liegen beliebig zum Raster), WASM, Speicherbedarf des Eval, Wiederverwendung gemeinsamer
  Frames bei B0, Ursache der hohen Fremdwerte (0,87) von X-CLIP.
- **Qualitätsregel** (5 von 8 Frames) ist eine eigene Festlegung; die Gegenprobe (alle 8) ändert die Aussagen nicht, andere Regeln wurden nicht geprüft.
- **Querverweise zu Stufe C:** B0 hat bei Fremdvideos Werte bis 0,85; im Eval liegt sein Ziel A bei 0,890 (4, 2) und 0,910 (8, 4) und damit über dem von SigLIP (0,870); das ist mit „B0 ist knapper“ aus Stufe C vereinbar.

#### 6. Empfehlung für Stufe E (die Entscheidung trifft der Auftraggeber)

1. **Als Ersatz oder Ergänzung zu SigLIP je Frame nicht weiterverfolgen mit (4, 2):** weniger Kopien-Recall bei FPR <= 1e-3 (0,938 gegen 0,994), schlechtere TPR in 5 von 10 Kategorien gegen SigLIP (crop20 -0,33) und in 9 von 10 gegen B0, deutlich schlechtere Ortung, und der Vorteil bei `samefilm`
   verschwindet bei Recall >= 0,95. Der Speicher- und CPU-Vorteil (264 gegen 784 Byte je Sekunde, 0,92-fache CPU) ist real, trägt allein aber nicht.
2. **B0 ist keine Alternative für den `samefilm`-Fall** (Werte wie SigLIP oder schlechter) und kostet bei (4, 2) das 2,0- bis 4,0-Fache von SigLIP je Frame; für reine Kopiensuche liefert B0 (4, 2) höhere TPR (0,949) bei gleichem Clip-Recall, ist aber nicht Ziel der Studie.
3. **Einziger Hinweis auf einen Vorteil:** X-CLIP (8, 4) mit `samefilm` 0,056 gegen 0,176 bei Recall >= 0,96 (nur Clips mit Segment). Er beruht auf 421 Segmenten, 12 Hold-out-Fenstern, Verlust der 6-s-Clips und deutlich schlechterer
   Kategorie-TPR (crop20 -0,32) und Ortung (Recall 0,125). Wer den Fall „gleicher Film, andere Szene“ unbedingt braucht, sollte erst mehr Material (mehr Filme, Realaufnahmen, mehr `samefilm`-Fenster) und die Crop-Variante messen; ob das lohnt,
   ist eine Entscheidung des Auftraggebers. **Nach der Regel des Plans ergibt sich für (4, 2) „verwerfen“, für (8, 4) kein eindeutiges Ergebnis.** Wer die Studie hier beendet, verliert nichts am Hauptprogramm (nichts wurde geändert).

### Stufe D, Nachmessung: X-CLIP (8, 4) mit Center-Crop und `samefilm` (Stand 2026-12-22)

Frage: Hält der `samefilm`-Hinweis von X-CLIP bei (L, H) = (8, 4), und wird `crop20` mit Resize + Center-Crop (Kurzseite 224, Mitte 224 × 224, wie Stufe C) statt Stauchen besser? Alle Zahlen **[gemessen]**, 2026-12-22. Ort der Daten (nicht im Repo):
`/work/xclip-stufe-d/nachmessung/` (`vec/` neue Crop-Vektoren plus Kopien der vorhandenen `sig`/`xcl`-Vektoren der Teilmenge, `subset.txt`, `eval/` mit `kurz.md`, `vergleich.md`, `summary.md`, `log/`). Code: `examples/stufe_d.rs`
bekam nur die Umgebungsvariable `STUFE_D_SUBSET` (Datei mit Clipnamen; filtert die Anfrage-Clips, Filme unberührt) und im Vergleich eine vierte Reihe `xclipcrop`; der Crop-Pfad (`STUFE_D_PART=crop`) und die Auswertung waren schon da und sind unverändert.
Aufruf: `STUFE_D_PART=crop STUFE_D_LH=8:4 STUFE_D_SUBSET=<subset.txt> RAYON_NUM_THREADS=2 stufe_n compute <korpus> <blender> <vec>`, danach `STUFE_D_LH=8:4 STUFE_D_SUBSET=<subset.txt> stufe_n eval <korpus> <vec> <korpus>/films-all-aus.idx <eval>`.

**Teilmenge (fest, für alle vier Reihen gleich).** Die 202 gültigen Clips der Stufe D, davon 138: alle 16 Basisclips von `crop10` und `crop20` (32), alle 36 `samefilm`-Clips (12 Fenster), die 6 `synthetic`-Clips und für die übrigen acht Kategorien (copy, eq, pal, scale50,
crf35, hflip, logo, combo_b) je dieselben 8 Basisclips (jeder zweite der nach Namen sortierten 16: big_buck_bunny-b01, -b10, -b13, sintel-b02, -b04, tears_of_steel-b00, -b02, -b09; 64 Clips). 24 der 138 Clips sind 6 s lang und haben bei L = 8 kein Segment. **Fremdseite:
die drei Filme vollständig** (157 + 220 + 182 = 559 Index-Segmente je Reihe, mit Crop neu gerechnet); eine Teilmenge der Fremdseite war nicht nötig, und Fremd- und Anfragevektoren der Crop-Reihe haben dieselbe Vorverarbeitung. Die Reihen SigLIP je Frame, B0 (8, 4) und
X-CLIP gestaucht (8, 4) sind die vorhandenen Vektoren aus `/work/xclip-stufe-d/vec` (auf Vollständigkeit geprüft: 205 Videos je `sig` und `xcl`, 40 Ablehnungsmarker für die 20 ausgeschlossenen Clips), nur auf dieselben 138 Clips eingeschränkt und neu ausgewertet (Stufe 50, Regel
Median, wie Stufe D; PDQ-Qualitäten aus dem Cache der Stufe D). Die Zahlen sind wegen der Teilmenge **nicht** mit denen aus Stufe D gleichzusetzen (z. B. SigLIP Ziel A 0,895 statt 0,870).

**Ergebnis (Stufe 50, Einheit Frame bzw. Segment; 287 Segmente, SigLIP 1739 Frames).**

| Reihe | Ziel A (FPR cross <= 1e-3) | TPR bei Ziel A | FPR cross [Wilson oben] | Clip-Recall bei Ziel A (alle / nur mit Segment) | `samefilm` bei Ziel A | `samefilm` bei Recall >= 0,96 (Schwelle; FPR cross Clip) | LOFO Ziel A / max F1 |
|---|---|---|---|---|---|---|---|
| SigLIP je Frame | 0,895 | 0,824 | 0 [2,2e-3] | 0,979 / 0,979 | 0,241 | 0,176 (0,910; 0) | 0,025 / 0,005 |
| B0 (8, 4) | 0,910 | 0,920 | 0 [1,3e-2] | 0,708 / 0,971 | 0,259 | 0,231 (0,920; 0) | 0,040 / 0,015 |
| X-CLIP gestaucht (8, 4) | 0,875 | 0,804 | 0 [1,3e-2] | 0,719 / 0,986 | 0,083 | 0,056 (0,885; 0) | 0,020 / 0,140 |
| X-CLIP Crop (8, 4) | 0,930 | 0,535 | 0 [1,3e-2] | 0,604 / 0,829 | 0,000 | 0,056 (0,890; **0,090**) | 0,020 / 0,155 |

Der Recall-Punkt „>= 0,96“ gilt für Clips mit Segment (erreicht 0,969 / 0,971 / 0,971 / 0,971). `samefilm` über 108 Paare (36 Clips, 12 Fenster): 0,056 sind 6, 0,176 sind 19 Treffer.

**TPR je Kategorie bei Ziel A der jeweiligen Reihe (Segment/Frame) und Clip-Recall nur Clips mit Segment:**

| Reihe | crop10 | crop20 | copy | eq | scale50 | crf35 | hflip | logo | combo_b | gesamt |
|---|---|---|---|---|---|---|---|---|---|---|
| TPR SigLIP je Frame | 0,922 | 0,846 | 0,947 | 0,910 | 0,941 | 0,868 | 0,697 | 0,733 | 0,460 | 0,824 |
| TPR B0 (8, 4) | 1,000 | 0,958 | 1,000 | 1,000 | 1,000 | 1,000 | 0,769 | 0,893 | 0,571 | 0,920 |
| TPR X-CLIP gestaucht | 0,841 | 0,583 | 0,923 | 0,808 | 0,923 | 0,808 | 0,923 | 0,857 | 0,679 | 0,804 |
| TPR X-CLIP Crop | 0,568 | **0,083** | 0,885 | 0,615 | 0,654 | 0,538 | 0,538 | 0,750 | 0,429 | 0,535 |
| Clip-Recall X-CLIP gestaucht | 1,000 | 0,917 | 1,000 | 1,000 | 1,000 | 1,000 | 1,000 | 1,000 | 1,000 | 0,986 |
| Clip-Recall X-CLIP Crop | 0,833 | **0,167** | 1,000 | 1,000 | 1,000 | 1,000 | 1,000 | 1,000 | 1,000 | 0,829 |

(pal: gestaucht 1,000, Crop 0,875; Gesamttabellen mit allen Reihen und Differenzen in `eval/vergleich.md`.) Je Kategorie nur 8 bis 16 Basisclips, Schritte 0,06 bis 0,125.

**Kosten.** Modell je Segment unverändert (1 Thread rund 1,25 CPU-s laut `compute`-Log; gleiche Form 8 × 224 × 224), Indexbytes unverändert (132 B/s int8). Mehrkosten durch Crop beim Dekodieren (volle Auflösung, Resize je Frame statt Verkleinern in der Videokette): gemessen abwechselnd (nie
parallel zu eigenen Läufen) auf dem 30-s-Clip `big_buck_bunny-b01_copy` (900 Frames, 6 Segmente, 1 Thread), je dreimal: gestaucht 37, 33, 31 CPU-s gesamt, Crop 62, 57, 58 CPU-s gesamt, also rund 1,8-fach, absolut etwa +0,9 CPU-s je Sekunde Video bei 30 Bildern/s. **Last:** Lastmittel vor der
Kostenmessung 7,7 bis 8,6, danach 2,5 bis 3,8, durch **fremde Prozesse** (rustc/cc1 eines fremden Builds); die Werte sind daher Näherungen (Streuung innerhalb der Reihen 31 bis 37 und 57 bis 62). Beim Hauptlauf lag die Last anfangs bei 1,2 bis 1,8, gegen Ende durch den fremden Build höher.
**Rechenzeit der Nachmessung:** Crop-Lauf 5359 CPU-s einschließlich Dekodieren (1,49 CPU-Stunden; Wand 3994 s; 2 Threads), davon Modell 2064 CPU-s (1032 Segmente: 559 Film- und 473 Clip-Segmente; mit 2 Threads mehr CPU je Segment als mit 1 Thread), Dekodieren der Filme nach den Logs rund 1770 s Wand, Rest Clips;
dazu die Auswertung (wenige Minuten, 4 Threads) und die Kostenmessung (rund 5 CPU-Minuten). Das Ziel „höchstens ca. 1,5 CPU-Stunden Modellarbeit“ ist eingehalten (Modell 0,57 CPU-Stunden); die Gesamtzeit mit Dekodieren liegt etwa bei dieser Marke.

**Aussage.**
1. **`samefilm` bei (8, 4): der Hinweis hält auf der Teilmenge mit gestauchtem X-CLIP** (Ziel A 0,083 gegen SigLIP 0,241 und B0 0,259; bei Recall >= 0,96 0,056 gegen 0,176 und 0,231), unverändert zur Stufe D, weil alle 36 `samefilm`-Clips in der Teilmenge liegen und die Fremdseite dieselbe ist. **Mit Crop ist er nicht besser:** bei Ziel A 0,000, aber nur
   bei TPR 0,535 und Clip-Recall 0,83; bei Recall >= 0,96 ebenfalls 0,056, jedoch mit FPR cross auf Clip-Ebene 0,090 (gestaucht 0). Der Crop-Wert ist kein Vorteil, sondern durch Verluste an Treffern und höhere Fremdrate erkauft.
2. **`crop20` wird mit Center-Crop nicht besser, sondern deutlich schlechter:** TPR 0,083 gegen 0,583 (gestaucht) und 0,846 (SigLIP), Clip-Recall nur Clips mit Segment 0,167 gegen 0,917. Auch `crop10` (0,568 gegen 0,841) und die meisten übrigen Kategorien verlieren, nur `copy` und `pal` annähernd nicht. Die Crop-Variante ist hier keine Abhilfe.
   **Ursache nicht untersucht.** Vermutung (nicht geprüft): Center-Crop verwirft bei 16:9 seitliche Bildteile, die im zugeschnittenen und neu skalierten Anfrageclip und im Index nicht dieselben sind, während Stauchen immer das ganze Bild abbildet. Ein Fehler im Crop-Pfad ist nicht ausgeschlossen, aber `copy`
   hat TPR 0,885 und alle Frames laufen durch dieselben Funktionen (`short_side_size`, `pil_resize_bilinear`, `center_crop`) wie Stufe C; nicht gegen eine Python-Referenz geprüft (kein Python im Projekt).
3. Gestaucht gegen SigLIP und B0 bleibt wie in Stufe D: der `samefilm`-Vorteil geht mit weniger TPR in `crop20` (-0,26 gegen SigLIP, -0,38 gegen B0), `eq` (-0,10, -0,19), `crop10` (-0,08, -0,16) und weniger Kopien-Recall über alle Clips (0,72 gegen 0,98) einher.

**Grenzen.** Kleine, **abhängige** Stichprobe: 8 bis 16 Basisclips je Kategorie (Varianten desselben Basisclips sind nicht unabhängig), `samefilm` aus 12 Fenstern und 3 Filmen (zwei animiert), 287 Segmente (Wilson oben 1,3e-2, FPR cross <= 1e-3 nicht belegt); die Wilson-Intervalle nehmen unabhängige Einheiten an und sind eher zu eng; keine
Konfidenzintervalle für Differenzen, keine Wiederholung. Teilmenge statt Gesamtmenge (jeder zweite Basisclip, nicht zufällig gezogen; die Auswahl kann die Zahlen verschieben). Nur (8, 4), nur B/32; ausgewertet nur Stufe 50 mit Regel Median (die Reihen `_q0` und `_q50min` stehen in `eval/summary.md`, nicht
besprochen). Alignment nicht ausgewertet. Last durch fremde Prozesse bei den Kosten (oben). Die Aussage ist eine Empfehlung; die Entscheidung trifft der Auftraggeber.

### Stufe E: noch nicht begonnen
