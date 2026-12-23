# oxiframe

Inhaltsbasiertes Video-Fingerprinting in Rust: findet dasselbe Video wieder, auch nach Re-Encode oder Tempoänderung. Es läuft ohne ffmpeg (eigene Rust-Videokette) und lässt sich auch als WASM-Modul nutzen.

Die Dokumentation ist in vier Bereiche gegliedert (Karte: [docs/README.md](docs/README.md)):
[Anwenden](#anwenden) · [Nutzen](#nutzen) · [Technik](#technik) · [Offen](#offen).

## Anwenden

Wie wende ich es an? Vollständige Referenz: [docs/anwenden.md](docs/anwenden.md).

**Installation**

1. Rust installieren (Edition 2024) und bauen: `cargo build --release`. Das Binary liegt in `target/release/oxiframe`.
2. Kein ffmpeg nötig: `oxiframe` dekodiert selbst (reine Rust-Kette `crates/oxiframe-video`). ffmpeg braucht nur, wer Testclips erzeugen oder die Referenztests laufen lassen will.
3. Optional, nur für Embeddings: das Modell SigLIP (`google/siglip-base-patch16-224`, Apache-2.0, ca. 813 MB) laden:

```sh
scripts/fetch-model.sh   # lädt config.json und model.safetensors nach models/siglip und prüft die SHA-256-Summen (Quelle Hugging Face; alternativ das GitHub-Release `models-siglip-base-patch16-224`, siehe Skriptkopf)
```

Das Modell wird mit `--model models/siglip` oder `OXIFRAME_MODEL_DIR=models/siglip` angegeben.

**Beispiel.** Ein 8-s-Ausschnitt (`clip.mp4`) wird im Originalvideo gesucht:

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

**Befehle**

| Befehl | Wofür |
|---|---|
| `hash` | PDQ-Hashes eines Videos als JSON |
| `compare` | zwei Videos vergleichen |
| `index build` / `query` / `verify` | Binärindex über viele Videos bauen, durchsuchen, prüfen |
| `embed-compare` | zwei Videos per SigLIP vergleichen (findet Crop, Spiegelung) |
| `embed-index build` / `merge` / `query` / `verify` | Embedding-Index bauen, zusammenführen, durchsuchen, prüfen |
| `eval` | Schwellen-Kalibrierung auf einem Korpus |

Globale Optionen: `--seconds-per-hash <s>` (Standard 1, 0 = jeder Frame), `--query-seconds-per-hash <s>`, `--downsample <N>`, `--merge-distance <d>`, `--threads <N>` (auch `OXIFRAME_THREADS`). Alle Optionen, Exit-Codes
(0, 1, 2 und 3 für `unsupported:<grund>`) und die unterstützten Formate stehen in [docs/anwenden.md](docs/anwenden.md); `oxiframe --help` und `oxiframe <befehl> --help` zeigen sie ebenfalls.

**Formate.** Container: MP4/MOV, Matroska, MXF OP1a, MPEG-PS und MPEG-TS. Decoder: H.264, MPEG-2, HEVC (Main/Main10, 4:2:0; HEVC nur in MP4 und MKV). Was die Kette nicht bitgleich nachbauen kann, wird mit
`unsupported:<grund>` und Exit-Code 3 abgelehnt statt angenähert ([docs/anwenden.md](docs/anwenden.md), Abschnitt 6).

**Tests:** `scripts/run-tests.sh` (Stufen und Voraussetzungen: [docs/anwenden.md](docs/anwenden.md), Abschnitt 8). **WASM:** `cargo build -p oxiframe-wasm --target wasm32-unknown-unknown --release` (Abschnitt 9 dort).

## Nutzen

Wofür ist es gut? Anwendungsfälle, Vergleich der Verfahren, Zahlen und Grenzen: [docs/nutzen.md](docs/nutzen.md).

- **Wiederfinden:** gleiches Video trotz Re-Encode und Tempoänderung (PDQ-Hashes, kompatibel zu Metas vPDQ).
- **Lokalisieren:** zeigt, welcher Zeitabschnitt wo im anderen Video liegt (Zeitversatz, Tempo, Dichte).
- **Skalieren:** durchsuchbarer Index für viele Videos, direkt von der Platte (mmap).
- **Crop und Spiegelung:** SigLIP-Embeddings finden auch, was PDQ nicht erkennt (PDQ: Spiegelung nein, Zuschnitt kaum).
- **Grenzen:** Alle Schwellen sind unkalibriert (u. a. Embedding-Schwelle 0,90, Alignment-Standardwerte); die Messung stammt von vier Filmen. Nicht jedes Videoformat wird gelesen.

## Technik

Welche technischen Dinge gibt es? Vertiefung: [docs/technik.md](docs/technik.md) (Aufbau, Messwerte), [docs/wasm-video.md](docs/wasm-video.md) (Videokette und ihr WASM-Modul),
[docs/wasm-kern.md](docs/wasm-kern.md) (WASM-Kern), [docs/kalibrierung.md](docs/kalibrierung.md) (Schwellenmessung). Die Karte steht in [docs/README.md](docs/README.md).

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

- **Videokette:** `crates/oxiframe-video` demuxt die Container selbst, dekodiert H.264 (`rust_h264`, Fork mit WASM-SIMD unter `third_party/rust_h264`), MPEG-2 und HEVC und baut ffmpegs Skalierer (Lanczos) für
  `--downsample` und die 224×224-Bilder der Embeddings nach. Die Ausgaben gleichen denen der früheren ffmpeg-Kette Byte für Byte, soweit die Kette die Datei annimmt. Decoderfehler brechen ab, statt sie wie ffmpeg zu verdecken.
- **Parallel:** Filme werden in Teilen dekodiert (`--threads`), das Ergebnis ist für jede Threadzahl gleich. Einkernig ist die Kette etwa 4-mal langsamer als ffmpeg, mit Threads (Standard) etwa gleich schnell
  (`tears60.mov`: 1,9 s mit 6 Threads, ffmpeg-Referenz 2,1 s; bei `bbb30.mp4` rund 100 MiB Speicher je Thread; Messung und Grenzen in [docs/technik.md](docs/technik.md), Abschnitt 1).
- **WASM:** Der reine Kern (Hash-Vergleich, Index im Speicher, Alignment, Zusammenfassen, Embedding-Vergleich auf fertigen Hashes/Vektoren) liegt in `crates/oxiframe-core` und baut als WASM-Modul nach der ahornblatt
  Tool-ABI v1 (`oxiframe-wasm`, JSON rein und raus, keine Importe; Messwerte und Limits: [docs/wasm-kern.md](docs/wasm-kern.md)). Die Operation `hash_frames` hasht RGB24-Frames im Modul zu PDQ-Hash und Qualität,
  bitgleich zu `oxiframe hash`. Die Videokette gibt es ebenfalls als WASM-Modul (`crates/oxiframe-video-wasm`): Es liest die Datei über die Importe `host.read_at`/`host.len`, bietet einen Überspring-Modus und Päckchen
  (`part`/`parts`); Vertrag, Messwerte und Grenzen: [docs/wasm-video.md](docs/wasm-video.md).
- **Stand:** fertig sind PDQ-Hashing (bit-identisch zu Metas Referenz bis auf `test-padded-dimensions`, mit der früheren ffmpeg-Kette gemessen; der Lauf mit der heutigen Kette steht aus, siehe Offen), Binärindex, Alignment mit Tempo, Zeitbasis aus PTS, Embeddings, Embedding-Index und Eval-Werkzeug; geschlossen ist F1 (dieselbe Stelle mehrfach im Ziel ergibt je Kopie ein eigenes Segment).
- **Tests:** `tests/golden/` hält Ausgaben der früheren ffmpeg-CLI für 28 kleine Clips fest (Golden, `scripts/make-golden.sh`); `tests/golden.rs` prüft die Rust-Videokette dagegen, ohne ffmpeg. ffmpeg ist nur noch Test-
  und Entwicklungswerkzeug (Referenzvergleiche über das Dev-Crate `crates/oxiframe-ffmpeg-ref`, das nicht Teil der `oxiframe`-Binärdatei ist).

## Offen

Was ist noch offen? Die gepflegte Liste mit Quelle und Status je Punkt: [docs/offen.md](docs/offen.md). Die wichtigsten Punkte:

- **Formate:** Videos außerhalb der unterstützten Formate sind nicht hashbar (z. B. HEVC im TS, echte Mitschnitte mit Zeitsprüngen, VC-1, AVI/MPEG-4, AV1/VP9). Ob der eigene Filmbestand betroffen ist, ist nicht untersucht (ein Bestandsscan steht aus).
- **Schwellen:** alle unkalibriert; Entscheidung über die Standardwerte offen.
- **Tempo:** HEVC-Decoder 2,3- bis 2,9-mal langsamer als ffmpeg; 4K, lange Filme und PS/TS nicht gemessen. Aufbau eines Embedding-Index etwa 0,45 s je Frame (nur CPU); die Embedding-Suche ist ein exakter Scan (kein ANN).
- **WASM:** Skalierer im Modul nicht angeschlossen, Embeddings nicht in WASM, Einbindung in ahornblatt offen.
- **Belege:** der Abgleich mit Metas Referenz-Hashes (`tests/reference.rs`) wurde nicht ausgeführt.
- **Roadmap:** Audio-Embeddings und Whisper fehlen; Score, Herkunftsgraph und Anwendungen (Phasen 5 bis 7 in [Work.md](Work.md)) sind nicht begonnen.

## Mehr

- Konzept und ursprüngliche Roadmap: [Work.md](Work.md).
- Eine eigenständige Erklärseite mit echten Hashes und Standbildern liegt unter [docs/praesentation/index.html](docs/praesentation/index.html). Lokal im Browser öffnen, sie braucht kein Netz. Online (nach Aktivierung von GitHub Pages): <https://agentsw0rk.github.io/Oxiframe/praesentation/>.

## Lizenz und Credits

Der Code steht wahlweise unter der [MIT-Lizenz](LICENSE-MIT) oder der [Apache-Lizenz 2.0](LICENSE-APACHE). Grundlage ist Metas PDQ/vPDQ (ThreatExchange); die Hashes sind zu dessen Referenz bit-kompatibel. Das SigLIP-Modell `google/siglip-base-patch16-224` steht unter Apache-2.0 (eigene Lizenz, nicht Teil dieses Repositorys).
