# Anpassungen in ahornblatt für ein Oxiframe-WASM-Tool

Bereich Technik, Karte: [README.md](README.md). Diese Liste ist für die Eigentümer von ahornblatt gedacht. In diesem
Repository liegt nur die Seite von oxiframe; an ahornblatt wurde nichts geändert. Die Angaben stammen aus
[wasm-kern.md](wasm-kern.md) (Abschnitte 2, 6 und 7), [wasm-video.md](wasm-video.md) (Abschnitte 8, 10 und 11) und
[offen.md](offen.md) (Abschnitt 3). Wo etwas geschätzt oder nicht gemessen ist, steht es dabei.

## 1. Was oxiframe liefert

| Modul | Inhalt | Importe |
|---|---|---|
| `oxiframe-wasm` (Kern) | Hashen aus Pixeln (`hash_frames`), Vergleich, Alignment, MIH-Index, Vergleich fertiger Embedding-Vektoren | keine |
| `oxiframe-video-wasm` (Videokette) | Demuxer, Decoder (H.264, MPEG-2, HEVC), Hashen aus einer Videodatei (`hash_video`), Index für PS/TS (`index`) | `host.read_at`, `host.len` |

Beide Module folgen der ahornblatt Tool-ABI v1: Core-Modul für `wasm32-unknown-unknown`, Exporte `gw_alloc` und
`gw_call`, JSON rein und raus, jeder Aufruf in einer frischen Instanz. Das ist mit wasmtime 50.0.2 wie in
`ahornblatt-sandbox` geprüft (`scripts/wasmrun`), nicht in ahornblatt selbst.

## 2. Nötige Änderungen

| Nr. | Änderung | Warum | Quelle |
|---|---|---|---|
| 1 | **Vorgebaute Module ausliefern.** Pakete werden heute nur aus Quelltext gebaut (`ahornblatt-tools.json` plus `src/<tool>.rs`, Gast-Crate nur mit `serde_json`); fertige `.wasm`-Dateien werden ignoriert. Nötig: ein Weg für vorgebaute Module (oder ein OCI-Paket mit unserem Modul) und das Argument-Schema des Tools | Unsere Module haben mehrere Crates, Vendor-Code (`third_party/`) und `opt-level` 3 mit `simd128` | wasm-kern.md 7 |
| 2 | **Höhere Grenzen je Tool oder Host.** Standard sind 100 Mio. Fuel und 64 MiB. Ein Paket kann Grenzen nur senken (`Limits::stricter`, ADR-0124), `ahornblatt-host` erzeugt die Sandbox immer mit `Limits::default()` | Der Kern braucht für große Fälle 2 bis 3·10^9 Fuel bei 64 MiB (Embeddings als int8; f32: 15·10^9 und 128 MiB). Die Videokette braucht mindestens 64 MiB (1280×534: 36 MiB gemessen, 1080p etwa 100 MiB geschätzt) | wasm-kern.md 6, wasm-video.md 8 |
| 3 | **`host.read_at` und `host.len` an eine vom Nutzer gewählte Datei binden.** Nur lesen, Grenzen prüfen | Die Videokette liest die Datei über diese zwei Importe | wasm-video.md 8; Vorbild `scripts/wasmrun/src/video.rs` |
| 4 | **Fuel je Aufruf auf Päckchen abstimmen.** `parts` so wählen, dass ein Teil unter dem Limit bleibt; die Teile nacheinander aufrufen | Bei 1280×534 etwa 4·10^9 Fuel je Sekunde Film im Überspring-Modus | wasm-video.md 8 |
| 5 | **Index für große MPEG-PS/TS-Dateien ablegen.** Bei Dateien über 256 MiB einmal `{"op":"index"}` aufrufen, den Index neben der Datei speichern und jedem `hash_video` als `"index"` mitgeben | Der Zeitindex braucht einen Durchlauf über die ganze Datei: mindestens 25 Fuel je Byte, Speicher bei PS/2 h etwa 400 MiB, bei TS 64 MiB, das Instanzlimit entsprechend | wasm-video.md 8, 10.3 und 10.4 |
| 6 | **Aufrufer-Logik für Teile** (Sache des Aufrufers, keine Host-Änderung): Teillisten nach `frame` sortiert zusammenführen (nötig bei HEVC mit offenen GOPs); alle Teile verwerfen, wenn einer abgelehnt wird; parallele Teile über mehrere Instanzen | Die CLI macht das schon, `scripts/wasmrun` ebenfalls | wasm-video.md 11, plan-ohne-ffmpeg.md 2.4 |

## 3. Optional

- **Gehaltener Index.** Heute baut jeder Aufruf den Index neu (fest etwa 40 Mio. Fuel und 4,2 MB). Ein über Aufrufe
  gehaltener Index bräuchte eine Host-Erweiterung. Das Format `OXIIDX02` ist dafür vorgesehen (wasm-kern.md 7).

## 4. Was nicht in WASM läuft

- **SigLIP-Embeddings.** Der Kern vergleicht nur fertige Vektoren; der Aufrufer berechnet sie außerhalb (CLI oder eigener
  Dienst, int8 empfohlen). Die Gründe (Gewichte 813 MB gegen 64 MiB, Rechenaufwand, Bitgleichheit, ungeprüfte
  `candle`-Tauglichkeit) sind eine Einschätzung, nicht gemessen ([offen.md](offen.md), Abschnitt 3).
- **Skalierer** (`--downsample`, 224×224 für Embeddings): im WASM-Modul nicht angeschlossen, sein Fuel-Bedarf dort nicht gemessen.

## 5. Nicht gemessen oder nicht geprüft

- Kaltstart in ahornblatt selbst und andere CPUs (Fuel ist CPU-unabhängig, die Zeit nicht).
- Fuel-Mehraufwand der neuen Prüfungen (`check_rank_based`, HEVC-Bildzahlprüfung, H.264-TS-Regeln).
- Speicher voll endet mit einem Trap, nicht mit einer JSON-Fehlermeldung (Allokation in Rust lässt sich nicht abfangen).
- Echte Sony- oder Avid-MXF, Dolby Vision und DVD/DVB-Mitschnitte sind nicht geprüft; andere Codecs und viele Sonderfälle lehnt die Kette mit benanntem Fehler ab ([anwenden.md](anwenden.md), Abschnitt 6).
- Windows: der `FileSource`-Zweig ist nicht gebaut und nicht getestet (betrifft die CLI, nicht die WASM-Module).

## 6. Reihenfolge-Vorschlag

1. Nr. 2 (Grenzen), damit der Kern mit den gemessenen Werten laufen kann.
2. Nr. 1 (Auslieferung), damit das Modul überhaupt ankommt.
3. Nr. 3 bis 6 für die Videokette.
