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
2. Kein ffmpeg nötig: `oxiframe` dekodiert selbst (reine Rust-Kette `crates/oxiframe-video`). Formate, die sie nicht annimmt, lehnt die CLI mit `unsupported:<grund>` und Exit-Code 3 ab.
3. Optional, nur für Embeddings: das Modell SigLIP (`google/siglip-base-patch16-224`, Apache-2.0, ca. 813 MB) laden:

```sh
mkdir -p models/siglip && curl -L -o models/siglip/model.safetensors https://huggingface.co/google/siglip-base-patch16-224/resolve/main/model.safetensors
```

Das Modell wird mit `--model models/siglip` oder `OXIFRAME_MODEL_DIR=models/siglip` angegeben.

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

**Video ohne ffmpeg (WASM):** `crates/oxiframe-video` demuxt MP4/MOV und Matroska selbst, dekodiert H.264 mit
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
- Offen: Das Dekodieren läuft einkernig (Parallelität folgt); Videos außerhalb der unterstützten Formate sind nicht hashbar.
- Offen: Der Aufbau eines Embedding-Index braucht etwa 0,45 s je Frame (nur CPU).
- Offen: Embedding-Suche ist ein exakter Scan (kein ANN); Audio-Embeddings und Whisper fehlen.
- Tests: `tests/golden/` hält Ausgaben der heutigen ffmpeg-CLI für 28 kleine Clips fest (Golden, `scripts/make-golden.sh`);
  `tests/golden.rs` prüft die reine Rust-Videokette dagegen, ohne ffmpeg. Das Dev-Crate `crates/oxiframe-ffmpeg-ref` (nicht Teil
  der `oxiframe`-Binärdatei) bewahrt die ffmpeg-Kette als Testreferenz.

Alle Messwerte und Grenzen: [docs/technik.md](docs/technik.md). Konzept und Roadmap: [Work.md](Work.md).

## Präsentation

Eine eigenständige Erklärseite mit echten Hashes und Standbildern liegt unter [docs/praesentation/index.html](docs/praesentation/index.html). Lokal im Browser öffnen, sie braucht kein Netz. Online (nach Aktivierung von GitHub Pages): <https://agentsw0rk.github.io/Oxiframe/praesentation/>.

## Lizenz und Credits

Der Code steht wahlweise unter der [MIT-Lizenz](LICENSE-MIT) oder der [Apache-Lizenz 2.0](LICENSE-APACHE). Grundlage ist Metas PDQ/vPDQ (ThreatExchange); die Hashes sind zu dessen Referenz bit-kompatibel. Das SigLIP-Modell `google/siglip-base-patch16-224` steht unter Apache-2.0 (eigene Lizenz, nicht Teil dieses Repositorys).
