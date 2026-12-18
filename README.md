# oxiframe

Inhaltsbasiertes Video-Fingerprinting in Rust: findet dasselbe Video wieder, auch nach Re-Encode oder Tempoänderung.

Was es kann:

- **Wiederfinden:** gleiches Video trotz Re-Encode und Tempoänderung (PDQ-Hashes, kompatibel zu Metas vPDQ; Skalierung wird noch kalibriert).
- **Lokalisieren:** zeigt, welcher Zeitabschnitt wo im anderen Video liegt (Zeitversatz, Tempo, Dichte).
- **Skalieren:** durchsuchbarer Index für viele Videos, direkt von der Platte (mmap).
- **Crop und Spiegelung:** SigLIP-Embeddings finden auch, was PDQ nicht erkennt.

## Beispiel

Ein 8-s-Ausschnitt (`clip.mp4`) wird im Originalvideo gesucht:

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

## Installation

1. Rust installieren (Edition 2024) und bauen: `cargo build --release`. Das Binary liegt in `target/release/oxiframe`.
2. Kein ffmpeg nötig: `oxiframe` dekodiert selbst (reine Rust-Kette `crates/oxiframe-video`). Formate, die sie nicht annimmt, lehnt die CLI mit `unsupported:<grund>` und Exit-Code 3 ab (siehe [Unterstützte Formate](#unterstützte-formate-und-ablehnung)). ffmpeg braucht nur, wer Testclips erzeugen oder die Referenztests laufen lassen will.
3. Optional, nur für Embeddings: das Modell SigLIP (`google/siglip-base-patch16-224`, Apache-2.0, ca. 813 MB) laden:

```sh
mkdir -p models/siglip && curl -L -o models/siglip/model.safetensors https://huggingface.co/google/siglip-base-patch16-224/resolve/main/model.safetensors
```

Das Modell wird mit `--model models/siglip` oder `OXIFRAME_MODEL_DIR=models/siglip` angegeben.

## Unterstützte Formate und Ablehnung

`oxiframe` ruft zur Laufzeit weder `ffmpeg` noch `ffprobe` auf, auch nicht als Rückfall. Frames, Zeiten und Bildrate kommen aus der
Rust-Kette `crates/oxiframe-video`:

- **Container:** MP4/MOV, Matroska (MKV), MXF OP1a, MPEG-Programmstrom (PS/VOB) und MPEG-Transportstrom (TS/M2TS).
- **Decoder:** H.264, MPEG-2 und HEVC (Main/Main10, 4:2:0; HEVC nur in MP4 und MKV). Nachgebaut ist auch ffmpegs Skalierer
  (Lanczos) für `--downsample` und die 224×224-Bilder der Embeddings. Die Ausgaben gleichen denen der früheren ffmpeg-Kette
  Byte für Byte, soweit die Kette die Datei annimmt (Belege: [docs/technik.md](docs/technik.md), Abschnitt 2 und 7).

Was die Kette nicht bitgleich nachbauen kann, wird abgelehnt statt angenähert: `oxiframe` endet mit einer Meldung
`unsupported:<grund>` (Grund und Datei) und **Exit-Code 3**. Sonstige Fehler enden mit Exit-Code 1, Aufruffehler (clap) mit 2.
`index build` und `embed-index build` überspringen eine solche Datei und fassen am Ende je Grund zusammen. Auch
Decoderfehler brechen ab, statt sie wie ffmpeg zu verdecken. Die Gründe und was je Container und Codec gilt, stehen in
[docs/wasm-video.md](docs/wasm-video.md) (Abschnitt 3 und folgende); was früher mit ffmpeg ging und jetzt abgelehnt wird, listet
[docs/plan-ohne-ffmpeg.md](docs/plan-ohne-ffmpeg.md) (Abschnitt 4). Dazu gehören unter anderem HEVC in TS, echte Mitschnitte mit
Zeitsprüngen oder Paketfehlern, NTSC-Soft-Telecine, VC-1, AVI/MPEG-4 ASP, AV1/VP9, 4:4:4 und 12 Bit, rohe Elementarströme
und MP4 mit unsicherer Bildrate (`frame_rate_unreliable`). Ob der eigene Filmbestand betroffen ist, ist nicht untersucht
(ein Bestandsscan steht aus).

**Tempo:** Einkernig ist die Kette etwa 4-mal langsamer als ffmpeg; mit Threads (Standard) ist sie etwa gleich schnell
(`tears60.mov`: 1,9 s mit 6 Threads, ffmpeg-Referenz 2,1 s; `bbb30.mp4`: 3,5 s gegen 3,1 s; bei `bbb30.mp4` rund 100 MiB Speicher je Thread,
Messung und Grenzen in [docs/technik.md](docs/technik.md), Abschnitt 1).

## Befehle

| Befehl | Wofür | Beispiel |
|---|---|---|
| `hash` | PDQ-Hashes eines Videos als JSON | `oxiframe hash video.mp4 > video.json` |
| `compare` | zwei Videos vergleichen | `oxiframe compare clip.mp4 film.mp4 --align` |
| `index build` | Binärindex über viele Videos bauen | `oxiframe index build db.idx videos/*.mp4` |
| `index query` | Video gegen den Index suchen | `oxiframe index query db.idx clip.mp4 --min-share 0.1 --align` |
| `index verify` | Indexdatei vollständig prüfen | `oxiframe index verify db.idx` |
| `embed-compare` | zwei Videos per SigLIP vergleichen (findet Crop, Spiegelung) | `oxiframe embed-compare a.mp4 b.mp4 --model models/siglip --align` |
| `embed-index build` / `merge` / `query` / `verify` | Embedding-Index bauen, zusammenführen, durchsuchen, prüfen | `oxiframe embed-index query x.emb clip.mp4 --model models/siglip` |
| `eval` | Schwellen-Kalibrierung auf einem Korpus | `oxiframe eval --corpus testdata/corpus --pdq-index films.idx --out out` |

Globale Optionen: `--seconds-per-hash <s>` (Standard 1, 0 = jeder Frame), `--query-seconds-per-hash <s>` (Abstand nur für die Anfrage, z. B. 0,2 bei einem 1-s-Index), `--downsample <N>`, `--merge-distance <d>`, `--threads <N>` (Threads beim Dekodieren, auch `OXIFRAME_THREADS`; Standard `min(Kerne, 8)`, bei Bildern über 1920×1080 höchstens 4; das Ergebnis ist für jede Zahl gleich).
Alle Optionen zeigt `oxiframe --help` und `oxiframe <befehl> --help`.

**Als WASM-Tool:** Der reine Kern (Hash-Vergleich, Index im Speicher, Alignment, Zusammenfassen, Embedding-Vergleich auf
fertigen Hashes/Vektoren) liegt im Crate `crates/oxiframe-core` und baut als WASM-Modul nach der ahornblatt Tool-ABI v1
(`cargo build -p oxiframe-wasm --target wasm32-unknown-unknown --release`, JSON rein und raus, keine Importe). Formate,
Messwerte und nötige Limits: [docs/wasm-kern.md](docs/wasm-kern.md). Die Operation `hash_frames` hasht RGB24-Frames
(Base64) im Modul zu PDQ-Hash und Qualität, bitgleich zu `oxiframe hash` (Abschnitt 9 dort); ein Frame kostet
etwa 50 Fuel je Pixel (640×360: 12 Mio., 1920×1080: 100 Mio.; WASM-SIMD, eigener bitgleicher PDQ-Port), größere Mengen
werden stückweise gehasht.

**Videokette (auch als WASM-Modul):** `crates/oxiframe-video` demuxt die oben genannten Container selbst, dekodiert H.264 mit
`rust_h264` (Fork mit WASM-SIMD unter `third_party/rust_h264`, Herkunft und Lizenz dort) und liefert dieselbe Hash-Liste wie `oxiframe hash`, Zeichen für Zeichen. Was sich nicht exakt
nachbauen lässt, lehnt es als `unsupported:<grund>` ab. Das Modul `crates/oxiframe-video-wasm` liest die Datei
über die Importe `host.read_at`/`host.len` und bietet einen Überspring-Modus sowie Päckchen (`part`/`parts`).
Der SIMD-Fork senkt den Fuel je Film auf 0,36 bis 0,47 des Originals (gemessen, Abschnitt 5a dort). Vertrag, Messwerte und Grenzen: [docs/wasm-video.md](docs/wasm-video.md).

## So funktioniert es

```mermaid
flowchart LR
    V["Video"] --> F["Rust-Kette: Frames"]
    F --> P["PDQ-Hash (256 Bit)"]
    F --> S["SigLIP-Embedding"]
    P --> I1["Index: Multi-Index-Hashing"]
    S --> I2["Index: exakter Scan"]
    I1 --> A["Alignment"]
    I2 --> A
    A --> T["Treffer mit Zeitversatz und Tempo"]
```

| | PDQ | SigLIP |
|---|---|---|
| Re-Encode | ja | ja (Ähnlichkeit 0,92–0,97) |
| Skalierung | Teil des Kalibrierungs-Korpus, Ergebnis steht aus | nicht gemessen |
| Crop | nein | ja (0,94–0,97) |
| Spiegelung | nein | ja (0,98–0,99) |
| Tempo (0,8 bis 1,25) | ja, über das Alignment | über dasselbe Alignment |
| Kosten | ca. 126 Byte je Frame im Index | ca. 0,45 s je Frame auf CPU; Modell 813 MB; 784 Byte je Frame (int8) |
| Suche | Anfrage Radius 31 etwa 0,4 ms bei 1 Mio. Hashes | exakter Scan, 100 Frames gegen 1 Mio. Frames 1,3–1,8 s |

Details, Formate und Messwerte: [docs/technik.md](docs/technik.md).

## Stand

- Fertig: PDQ-Hashing (bit-identisch zu Metas Referenz, bis auf `test-padded-dimensions`), Binärindex, Alignment mit Tempo, Zeitbasis aus PTS, Embeddings, Embedding-Index, Eval-Werkzeug.
- Geschlossen: F1 (dieselbe Stelle mehrfach im Ziel ergibt je Kopie ein eigenes Segment; Wiederholungen unter
  `2·min_matches` Frames werden nicht gemeldet).
- Offen: Alle Schwellen sind unkalibriert (u. a. Embedding-Schwelle 0,90, Alignment-Standardwerte).
- Fertig: `oxiframe` läuft ohne ffmpeg/ffprobe (eigene Rust-Videokette, parallel dekodierend, siehe oben).
- Offen: Videos außerhalb der unterstützten Formate sind nicht hashbar (Liste der Ablehnungen oben); nächste Formate nach
  [docs/plan-weitere-formate.md](docs/plan-weitere-formate.md). Der Bestandsscan (welche Formate der eigene Filmbestand braucht) steht aus.
- Offen: Der Aufbau eines Embedding-Index braucht etwa 0,45 s je Frame (nur CPU).
- Offen: Embedding-Suche ist ein exakter Scan (kein ANN); Audio-Embeddings und Whisper fehlen.
- Tests: `tests/golden/` hält Ausgaben der früheren ffmpeg-CLI für 28 kleine Clips fest (Golden, `scripts/make-golden.sh`);
  `tests/golden.rs` prüft die Rust-Videokette dagegen, ohne ffmpeg. ffmpeg ist nur noch Test- und Entwicklungswerkzeug (Clips
  erzeugen mit `scripts/make-golden.sh`, `make-corpus.sh`, `hevc-clips.sh`; Referenzvergleiche über das Dev-Crate
  `crates/oxiframe-ffmpeg-ref`, das nicht Teil der `oxiframe`-Binärdatei ist).

Alle Messwerte und Grenzen: [docs/technik.md](docs/technik.md). Konzept und Roadmap: [Work.md](Work.md).

## Präsentation

Eine eigenständige Erklärseite mit echten Hashes und Standbildern liegt unter [docs/praesentation/index.html](docs/praesentation/index.html). Lokal im Browser öffnen, sie braucht kein Netz. Online (nach Aktivierung von GitHub Pages): <https://agentsw0rk.github.io/Oxiframe/praesentation/>.

## Lizenz und Credits

Der Code steht wahlweise unter der [MIT-Lizenz](LICENSE-MIT) oder der [Apache-Lizenz 2.0](LICENSE-APACHE). Grundlage ist Metas PDQ/vPDQ (ThreatExchange); die Hashes sind zu dessen Referenz bit-kompatibel. Das SigLIP-Modell `google/siglip-base-patch16-224` steht unter Apache-2.0 (eigene Lizenz, nicht Teil dieses Repositorys).
