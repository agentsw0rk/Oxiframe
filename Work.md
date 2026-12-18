# Projekt: Inhaltsbasiertes Video-Fingerprinting & Ähnlichkeitsanalyse

> Arbeitsdokument · Stand: Dezember 2026 · Arbeitstitel, Name noch offen

> Die aktuelle Dokumentation ist nach Bereichen gegliedert (Anwenden, Nutzen, Technik, Offen): [docs/README.md](docs/README.md). Offene Punkte pflegt [docs/offen.md](docs/offen.md); die Roadmap unten ist der ursprüngliche Vorschlag.

> **Umsetzungsstand Dekodierung:** Die ursprüngliche Annahme „ffmpeg als Unterprozess“ gilt nicht mehr. `oxiframe` startet zur Laufzeit kein ffmpeg/ffprobe; Frames kommen aus der eigenen Rust-Kette `crates/oxiframe-video` (siehe [README](README.md) und [docs/plan-ohne-ffmpeg.md](docs/plan-ohne-ffmpeg.md)). ffmpeg bleibt Test- und Entwicklungswerkzeug. Die folgenden Abschnitte 4 bis 6 und 10 beschreiben das Konzept so, wie es ursprünglich gedacht war.

---

## 1. Ziel

Ein System, das Videos **anhand ihres Inhalts** (Bild, Ton, Sprache) wiedererkennt und vergleicht – unabhängig von technischen Eigenschaften wie Codec, Container, Auflösung, Bitrate oder Dateilänge.

Das System soll nicht nur „gleich / nicht gleich“ entscheiden, sondern:

- **wie** zwei Videos zusammenhängen (Kopie, Ausschnitt, bearbeitete Fassung, andere Kamera, gleiches Thema …),
- **wo** sie zusammenhängen (Zeitversatz, Länge des gemeinsamen Abschnitts),
- **wie sicher** die Aussage ist (kalibrierter Score).

Kernkomponente in **Rust**, aufbauend auf Metas vPDQ, erweitert um gelernte Embeddings.

---

## 2. Grundlagen: Verfahren für inhaltsbasiertes Video-Fingerprinting

| Verfahren | Art | Stärken | Hinweise |
|---|---|---|---|
| **TMK+PDQF** (Meta) | Ein Deskriptor pro Video inkl. zeitlichem Verlauf | Schnell, kompakt, gut für Vergleich ganzer Videos | Optimiert auf gleich lange Videos, schwach bei Teiltreffern |
| **vPDQ** (Meta) | PDQ-Hash (256 Bit) pro Frame | Findet Clips in längeren Videos, robust gegen Re-Encoding | Kein Zeitbezug im Matching, erbt PDQ-Schwächen |
| **MPEG-7 Video Signature** (ISO/IEC 15938-3) | Genormter Fingerprint | In FFmpeg als Filter `signature` verfügbar | Gut als Vergleichsbasis |
| **Frame-pHash/dHash** | Einfacher Perceptual Hash pro Frame | Sehr einfach umzusetzen | Weniger robust als PDQ |
| **Chromaprint / AcoustID** | Audio-Fingerprint | Erkennt Ton, auch wenn das Bild verändert wurde | Nur exakt gleicher Ton |
| **Deep-Learning-Embeddings** (CLIP, SigLIP, ViSiL, X-CLIP, InternVideo) | Gelernte Vektoren | Robust gegen Crop, Spiegelung, Abfilmen; inhaltliche Ähnlichkeit | Rechenintensiver, modellabhängig |
| **YouTube Content ID** | – | Bekanntestes System | Proprietär, nicht nutzbar |

---

## 3. Basis: vPDQ / TMK+PDQF

### 3.1 Funktionsweise

- **TMK+PDQF:** fasst das ganze Video in einen Deskriptor fester Größe zusammen (inkl. zeitlichem Verlauf).
- **vPDQ:** zieht Frames in festen Intervallen (z. B. 1 fps), berechnet je einen **PDQ-Hash (256 Bit)** plus Qualitätswert. Vergleich: Anteil übereinstimmender Frames (Hamming-Distanz unter Schwellwert), in beide Richtungen (Query → Target und Target → Query).

### 3.2 Robust gegen

- Re-Encoding, anderer Codec / Container / Bitrate
- Auflösung, Skalierung, andere Framerate
- Leichte Farb-, Helligkeits-, Kontraständerungen, Rauschen
- Kleine Wasserzeichen / Logos
- Nur vPDQ: gekürzte Videos, Clips in Kompilationen, umgestellte Szenen

### 3.3 Schwächen

- **Crop, Letterboxing, Rahmen:** ab ca. 10–20 % Beschnitt deutlich schlechter (PDQ hasht das ganze Bild).
- **Spiegeln / Drehen:** nicht invariant; PDQ kann Varianten für die 8 Dreh-/Spiegelungen berechnen (kostet Zeit und Speicher).
- **Große Overlays, Bild-im-Bild, Split-Screen, Reaction-Videos**
- **Abgefilmte Bildschirme:** Perspektive, Moiré, Reflexionen
- **Geschwindigkeitsänderung, starker Schnitt:** v. a. TMK empfindlich
- **Inhaltsarme Frames** (Schwarzbild, Standbild, Folien, Einfarbflächen): viele Fehlalarme → per PDQ-Qualitätswert filtern
- **Gezielte Umgehung:** Perceptual Hashes lassen sich durch kaum sichtbare Störungen aushebeln; Kollisionen sind erzwingbar
- **Kein inhaltliches Verständnis:** andere Aufnahme derselben Szene = fremdes Video

### 3.4 Parameter

- PDQ-Schwellwert typischerweise um **31 von 256 Bit** Hamming-Distanz → an eigenen Daten kalibrieren.
- Zwei zufällige Hashes liegen im Mittel bei d ≈ 128 (Streuung ca. ±8). Aussagekräftig ist nur der Bereich bis ca. 30–40.

### 3.5 Quelle & Lizenz

- Repo: `facebook/ThreatExchange` (bzw. `meta/ThreatExchange`), Unterordner `vpdq` (dort auch PDQ und TMK).
- Lizenz: **BSD-artig** – kommerzielle Nutzung und Portierung grundsätzlich erlaubt; Copyright-Hinweis und Lizenztext beibehalten. LICENSE-Datei im Repo vor Produkteinsatz prüfen.
- Python-Bindings: `pip install vpdq` (Cython, benötigt FFmpeg, unter Windows nicht unterstützt).
- C++-Tools im Repo: Hashing von Videos, Matching per Brute Force bzw. zeilenweise.
- Beispielvideos und Referenz-Hashes im Repo → für Tests der eigenen Implementierung.

---

## 4. Rust-Port von vPDQ

### 4.1 Bausteine

1. **Video dekodieren**
   - Crate `ffmpeg-next` (Bindings an libav*), **oder**
   - `ffmpeg` als Unterprozess, Rohframes (RGB24 / Graustufen) per Pipe; Frame-Auswahl direkt mit Filter `fps=1`.
   - **Umgesetzt (Stand heute):** weder noch; eigene Rust-Videokette `crates/oxiframe-video` (Demuxer und Decoder in Rust, bitgleich zur früheren ffmpeg-Kette, wo sie das Video annimmt).
2. **PDQ pro Frame**
   - Vorhandene Crates: `pdqhash` (reine Rust-Implementierung, älter, 2022), `yume-pdq` (neuer, performance-orientiert, `no_std`, AVX2).
   - Alternativ eigener Port des C++-Codes.
3. **vPDQ-Logik**
   - Frames nach Sekundenintervall auswählen
   - Qualität, Frame-Nummer, Zeitstempel speichern
   - Aufeinanderfolgende nahezu gleiche Frames zusammenfassen
   - Beim Vergleich Frames mit niedriger Qualität verwerfen
   - Hamming-Distanz zählen (`[u64; 4]` + `count_ones()`)
   - Prozentuale Übereinstimmung in beide Richtungen

### 4.2 Fallstricke

- **Bit-Kompatibilität mit Metas Hashes** (wichtig für Austausch, z. B. ThreatExchange): Luminanz-Umrechnung, PDQ-Downsampling (Jarosz-Filter), DCT, Frame-Auswahl und FFmpeg-Skalierung müssen exakt übereinstimmen.
- **Referenztests:** gegen Beispielvideos und Referenz-Hashes aus dem Repo, Frame für Frame.
- **Performance:** Engpass ist das Dekodieren, nicht das Hashing → Parallelisierung (`rayon`), nur benötigte Frames dekodieren.

---

## 5. Erweiterung: Vektoren & Embeddings

### 5.1 PDQ-Hashes als Vektoren

- Bits als ±1-Floats: Kosinus-Ähnlichkeit = `1 − 2·d/256` → **mathematisch identisch** zur Hamming-Distanz, keine neue Information.
- Nutzen nur für die **Suchinfrastruktur**. Binär speichern, nicht als Floats:
  - **FAISS** binäre Indizes: `IndexBinaryFlat`, `IndexBinaryIVF`, `IndexBinaryHNSW`
  - **Milvus** (binäre Vektoren, Hamming-Metrik), **pgvector** (Typ `bit`)
  - **Multi-Index-Hashing:** Hash in Blöcke teilen, je Block eine Hash-Tabelle → nach Schubfachprinzip alle Treffer unter Schwellwert exakt; bei festem Schwellwert oft besser als ANN.
- Hash-Score ist im Kern eine Ja/Nein-Entscheidung „gleiches Material“, kein gleitender Ähnlichkeitswert.

### 5.2 Gelernte Embeddings (inhaltliche Ähnlichkeit)

| Modalität | Modell / Verfahren | Zweck |
|---|---|---|
| Bild | CLIP, SigLIP pro Keyframe | Robust gegen Crop, Spiegelung, Abfilmen, Overlays |
| Video | X-CLIP, InternVideo pro Segment (wenige Sekunden) | Bewegung / Handlung |
| Ton | Chromaprint (exakt), CLAP (ähnlich) | Gleicher bzw. ähnlicher Ton |
| Sprache | Whisper-Transkript → Text-Embeddings | Gleicher gesprochener Inhalt bei anderem Bild |

- Kosinus-Ähnlichkeit = echter gleitender Score, aber **nicht kalibriert** → Schwellwerte an gelabelten Paaren festlegen.

### 5.3 Ein Video = Menge von Vektoren

- Ein Vektor pro Video (Mittelwert) verliert Zeitverlauf und Teiltreffer → vermeiden.
- Stattdessen:
  1. Frame-/Segment-Vektoren einzeln indexieren
  2. Jeder Query-Frame liefert Treffer → Stimmen pro Video-ID zählen
  3. **Re-Ranking** der Top-Kandidaten über Ähnlichkeitsmatrix (Query-Frames × Target-Frames); diagonale Struktur suchen (DTW oder Diagonal-Suche, ähnlich ViSiL) → liefert Zeitversatz und Trefferlänge

---

## 6. Zielarchitektur

```
            ┌──────────────┐
 Video ───► │  Ingest      │  Rust-Kette (früher FFmpeg): Frames (fps=1), Audio, Szenenwechsel
            └──────┬───────┘
                   ▼
            ┌──────────────┐
            │  Extraktion  │  PDQ/vPDQ · CLIP/SigLIP · Chromaprint/CLAP · Whisper+Text-Embedding
            └──────┬───────┘
                   ▼
            ┌──────────────┐
            │  Speicher    │  Binärindex (PDQ) · Vektorindex (Embeddings, quantisiert) · Metadaten
            └──────┬───────┘
                   ▼
 Query ───► ┌──────────────┐
            │ 1. Kandidaten│  ANN/MIH parallel über alle Signale, großzügig (Recall < 100 %)
            └──────┬───────┘
                   ▼
            ┌──────────────┐
            │ 2. Prüfung   │  Exaktes vPDQ-Matching · zeitliches Alignment (Ähnlichkeitsmatrix)
            └──────┬───────┘
                   ▼
            ┌──────────────┐
            │ 3. Score     │  Signale getrennt → logistische Regression → kalibrierte Wahrscheinlichkeit
            └──────┬───────┘
                   ▼
            Ergebnis: Beziehungstyp · Zeitabschnitte · Wahrscheinlichkeit
```

### 6.1 Score-Signale (getrennt halten)

- Hash-Match-Anteil (vPDQ, beide Richtungen)
- Embedding-Ähnlichkeit (Bild / Video)
- Audio-Match
- Transkript-Ähnlichkeit
- Länge und Lage des ausgerichteten Segments

Kombination per kleiner **logistischer Regression** auf gelabelten Paaren – kein handgebastelter Mix.

---

## 7. Skalierung

Rechenbeispiel: 1 Mio. Stunden Video, 1 fps ≈ **3,6 Mrd. Frames**

| Signal | Größe pro Frame | Gesamt |
|---|---|---|
| PDQ | 32 Byte | ≈ 115 GB – gut machbar |
| CLIP 512-dim float32 | 2 KB | ≈ 7 TB – nur mit Gegenmaßnahmen |

Gegenmaßnahmen für Embeddings:

- Nur bei Szenenwechsel speichern (spart oft Faktor 5–20)
- Segment- statt Frame-Vektoren
- Quantisierung: int8, Product Quantization, binäre Quantisierung

Für Bestände bis einige Millionen Frames reicht ein einzelner Rechner mit FAISS.

---

## 8. Möglichkeiten / Anwendungsfälle

### 8.1 Beziehungstyp bestimmen (Kernfunktion)

| PDQ | Embedding | Ton | Bedeutung |
|---|---|---|---|
| hoch | hoch | gleich | Kopie / Re-Encode |
| niedrig | hoch | gleich | Crop, Spiegelung, Overlay, abgefilmt |
| niedrig | mittel | synchron | Gleiches Ereignis, andere Kamera |
| niedrig | niedrig | gleiches Transkript | Gleiche Rede, anderes Bild |
| niedrig | hoch | anders | Ähnliches Motiv / Thema |

### 8.2 Herkunft & Stammbaum

Graph aus Treffern mit Zeitversatz: welches Video aus welchem geschnitten, welche Kompilation welche Quellen enthält, welche Version die erste war → Original und Verbreitungskette.

### 8.3 Manipulation & Unterschiede

Ähnlichkeitsmatrix bricht an einer Stelle ein → dort wurde eingefügt, entfernt oder verändert (Szene, Gesicht, Ton). „Diff-Ansicht“ für Videos mit Zeitstempeln.

### 8.4 Wiederverwendetes altes Material

Altes Material als aktuell ausgegeben → Treffer gegen frühestes bekanntes Vorkommen. Über Transkript-Embeddings dieselbe Behauptung in anderen Videos finden.

### 8.5 Rechte & Lizenzen

Wo wird eigenes Material verwendet, wie viele Sekunden, in welcher Form → Basis für Lizenzabrechnung pro Abschnitt oder Zitat-Abwägung.

### 8.6 Inhaltssuche

Suche per Text („rotes Auto nachts im Regen“), Bild oder Gesprochenem; Treffer als Momente mit Zeitstempel.

### 8.7 Mehrere Kameras / Ereignisse

Videos desselben Ereignisses gruppieren und über den Ton synchronisieren → Mehrwinkel-Ansichten (Konzerte, Demonstrationen, Unfälle, Sport).

### 8.8 Archiv & Produktion

- Fertigen Schnitt dem Rohmaterial zuordnen (welcher Take wo)
- Ungenutztes Material und B-Roll finden
- Nachverfolgen, wo ein Clip überall verbaut wurde

### 8.9 Aufräumen & Datenqualität

- Duplikate entfernen, beste Fassung behalten (Auflösung, Bitrate)
- KI-Trainingsdaten deduplizieren, Test-Leakage verhindern
- Mehrfach-Inhalte in Feeds vermeiden

### 8.10 Monitoring

- Werbe- und Sendungsüberwachung
- Bekannte problematische Inhalte wiedererkennen, auch abgewandelt
- PDQ-Hashes mit Partnern austauschen, ohne Videos zu teilen

---

## 9. Risiken & Rahmenbedingungen

- **Modellabhängigkeit:** Modellwechsel = Neuindexierung. Embeddings verschiedener Modelle sind nicht vergleichbar. PDQ ist standardisiert. → **Modellversion zu jedem Vektor speichern.**
- **Datenschutz (DSGVO):** Embeddings von Videos mit Personen können personenbezogen sein (Gesichter implizit wiedererkennbar) → Rechtsgrundlage und Löschkonzept nötig.
- **Gezielte Täuschung:** Mehrere Signale erhöhen die Robustheit, machen das System aber nicht unknackbar.
- **Lizenzen:** BSD-Lizenz von ThreatExchange beachten; Lizenzen der verwendeten Modelle und Crates prüfen.

---

## 10. Roadmap (Vorschlag)

| Phase | Inhalt | Ergebnis |
|---|---|---|
| **0 – Setup** | Rust-Projekt, Dekodier-Anbindung (zuerst ffmpeg, inzwischen die Rust-Kette `oxiframe-video`), Testdaten (Repo-Samples + eigene gelabelte Paare) | Lauffähiges Grundgerüst |
| **1 – vPDQ in Rust** | Dekodierung, PDQ pro Frame, vPDQ-Matching, Referenztests gegen Meta-Hashes | Kompatibler vPDQ-Port |
| **2 – Index** | Binärindex für PDQ (FAISS-Binary oder Multi-Index-Hashing), Kandidatensuche | Skalierbare Duplikatsuche |
| **3 – Alignment** | Ähnlichkeitsmatrix, Diagonal-Suche / DTW, Zeitversatz und Trefferlänge | Teiltreffer mit Zeitstempeln |
| **4 – Embeddings** | CLIP/SigLIP pro Keyframe, Audio (Chromaprint/CLAP), Whisper + Text-Embeddings, quantisierter Vektorindex | Robuste und inhaltliche Ähnlichkeit |
| **5 – Score** | Gelabelte Paare, logistische Regression, Kalibrierung | Wahrscheinlichkeit + Beziehungstyp (8.1) |
| **6 – Herkunftsgraph** | Graph aus Treffern, Ermittlung des Originals | Stammbaum (8.2) |
| **7 – Anwendungen** | Je nach Ziel: Suche, Diff-Ansicht, Monitoring, Rechte … | Produktfunktionen |

**Empfehlung:** Mit Beziehungstyp (8.1) und Herkunftsgraph (8.2) beginnen – fast alle weiteren Anwendungen bauen darauf auf.

---

## 11. Offene Fragen

- [ ] Hauptanwendungsfall festlegen (Duplikate, Rechte, Forensik, Suche …)?
- [ ] Bit-Kompatibilität mit Metas vPDQ nötig (Hash-Austausch) oder eigene Variante ok?
- [ ] Erwartete Datenmenge (Stunden / Frames) → Wahl von Index und Quantisierung
- [ ] Eigene PDQ-Implementierung oder `pdqhash` / `yume-pdq`?
- [x] FFmpeg als Bibliothek oder Unterprozess? Entschieden: keines von beiden, eigene Rust-Kette (Schritte 1 bis 6 in `docs/plan-ohne-ffmpeg.md`); offen bleiben die Formate, die sie ablehnt.
- [ ] Welche Embedding-Modelle (Lizenz, Hardware, Inferenz in Rust z. B. via ONNX Runtime)?
- [ ] Woher kommen gelabelte Paare für Kalibrierung und Evaluation?
- [ ] Datenschutzkonzept bei Videos mit Personen

---

## 12. Referenzen

- Meta ThreatExchange (PDQ, vPDQ, TMK+PDQF): https://github.com/facebook/ThreatExchange
- vPDQ Python-Bindings: https://pypi.org/project/vpdq/
- Rust-Crate `pdqhash`: https://docs.rs/crate/pdqhash/latest
- Rust-Crate `yume-pdq`: https://lib.rs/crates/yume-pdq
- FFmpeg-Filter `signature` (MPEG-7 Video Signature): https://ffmpeg.org/ffmpeg-filters.html#signature
- Chromaprint / AcoustID: https://acoustid.org/chromaprint
- FAISS: https://github.com/facebookresearch/faiss
