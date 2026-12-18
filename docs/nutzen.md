# Nutzen: wofür oxiframe gut ist

Bereich Nutzen, Karte: [docs/README.md](README.md). Dieses Dokument sagt, was oxiframe findet, was nicht, und wie sich die beiden Verfahren (PDQ und SigLIP)
unterscheiden. Alle Zahlen stammen aus den verlinkten Messungen und gelten für den dort beschriebenen Korpus (vier Blender-Filme, drei davon animiert, nur Kinomaterial,
Vorbehalte in [kalibrierung.md](kalibrierung.md), Abschnitt 7 und 9.8). Die Bedienung steht in [anwenden.md](anwenden.md), offene Punkte in [offen.md](offen.md).

## 1. Was es leistet

- **Dasselbe Video wiederfinden**, auch nach Re-Encode (Codec, Bitrate, Auflösung) und Tempoänderung (PDQ-Hashes, kompatibel zu Metas vPDQ).
- **Lokalisieren:** `--align` zeigt, welcher Zeitabschnitt der Anfrage wo im Ziel liegt (Zeitversatz, Tempo, Dichte, Anzahl Frames).
- **Skalieren:** durchsuchbarer Binärindex für viele Videos direkt von der Platte (mmap); Messwerte in [technik.md](technik.md), Abschnitt 5 und 9.
- **Crop und Spiegelung** findet das SigLIP-Verfahren (Embeddings), das PDQ nicht erkennt.
- **Kein ffmpeg nötig:** Die Kette dekodiert selbst und lehnt ab, was sie nicht bitgleich nachbauen kann (siehe Grenzen).

## 2. Typische Anwendungsfälle

Das Konzeptdokument [Work.md](../Work.md) (Abschnitt 8) listet die angestrebten Anwendungen. Davon ist heute umgesetzt:

| Anwendung | Wie | Stand |
|---|---|---|
| Duplikate und Re-Encodes in einem Bestand finden | `index build` über den Bestand, `index query` mit dem Kandidaten | umgesetzt |
| Herkunft eines Ausschnitts: wo liegt der Clip im Film | `compare` oder `index query` mit `--align` | umgesetzt |
| Kopien mit Crop, Spiegelung oder Logo erkennen | `embed-index` / `embed-compare` | umgesetzt, Schwelle unkalibriert |
| Hash-Austausch mit Partnern ohne Videos | PDQ-Hashes sind zu Metas Referenz bitkompatibel | umgesetzt, Abgleich mit Metas Beispielen nicht ausgeführt ([offen.md](offen.md), Abschnitt 4) |
| Beziehungstyp bestimmen (Kopie, Ausschnitt, andere Kamera), Herkunftsgraph, Diff-Ansicht, Audio, Sprache | Konzept in [Work.md](../Work.md) (Abschnitte 6 und 8) | nicht umgesetzt ([offen.md](offen.md), Abschnitt 5) |

## 3. Zwei Werkzeuge im Vergleich

| | PDQ | SigLIP |
|---|---|---|
| Re-Encode | ja | ja (Ähnlichkeit 0,92 bis 0,97) |
| Skalierung | Teil des Kalibrierungs-Korpus (scale50, res360: Frame-Trefferquote 0,998 bei d <= 31, Abschnitt 9.3) | scale50: 0,876 bei Schwelle 0,90 (Abschnitt 3) |
| Crop | nein (crop10: 0,01 bei d <= 31; crop20: 0) | ja (Ähnlichkeit 0,94 bis 0,97; crop10: 0,893, crop20: 0,803 bei 0,90) |
| Spiegelung | nein (hflip: 0) | ja (Ähnlichkeit 0,98 bis 0,99; hflip: 0,737 bei 0,90) |
| Tempo 0,8 bis 1,25 | ja, über das Alignment | über dasselbe Alignment |
| Kosten im Index | ca. 126 Byte je Frame | ca. 0,45 s je Frame auf der CPU; Modell 813 MB; 784 Byte je Frame (int8) |
| Suche | Anfrage Radius 31 etwa 0,4 ms bei 1 Mio. Hashes (Zufallsdaten) | exakter Scan, 100 Frames gegen 1 Mio. Frames 1,3 bis 1,8 s |
| Falschtreffer | Frame-Fehlalarmrate gegen fremde Filme 0 bis d <= 56 | sucht auch ähnliche Szenen desselben Films (Frame-Fehlalarmrate im eigenen Film 20 % bei 0,90) |

Quellen: Ähnlichkeitswerte [technik.md](technik.md) Abschnitt 7; Kosten und Suchzeiten Abschnitt 5, 7, 8; Trefferquoten [kalibrierung.md](kalibrierung.md)
Abschnitt 9.3 (PDQ, Index mit jedem Frame) und Abschnitt 3 (Embeddings, f32, Qualitätsfilter 50). Die Trefferquoten sind Frame-Ebene auf dem Blender-Korpus.

**Faustregel aus diesen Messungen:** PDQ für Kopien und Re-Encodes (billig, exakte Suche, kaum Fehlalarme gegen fremde Filme); SigLIP zusätzlich, wenn Crop,
Spiegelung oder Logo-Overlays vorkommen (teuer, und es meldet auch ähnliche Szenen, also `--min-share` höher ansetzen; Abschnitt 3 empfiehlt 0,3).

## 4. Zahlen aus der Kalibrierung (Blender-Korpus)

PDQ, Index mit jedem Frame, Qualität 50, Schwelle d <= 31 ([kalibrierung.md](kalibrierung.md), Abschnitt 9):

- Kopien und Re-Encodes (copy, crf23, crf28, crf35, scale50, res360, fps15, pal, combo_c): Frame-Trefferquote 0,997 bis 1,000 (crf35: 0,999). Auf Clip-Ebene Recall 1,0 (64 von 64) bei den erkennbaren Kategorien.
- Gesamt über alle 18 Veränderungen: Frame-Trefferquote 0,633, Clip-Recall 0,660 bei 0 Fehlalarmen gegen fremde Filme. Der Rest sind Kategorien, die PDQ grundsätzlich nicht erkennt (Spiegelung, Zuschnitt, Rand) und Logo-Overlay (0,459).
- Alignment (Standard): Recall 0,595 (mit `max_gap` 5: 0,629), Startfehler Median 0,03 s, 0 falsche Segmente auf 3480 Negativen.

Embeddings (SigLIP, Schwelle 0,90, [kalibrierung.md](kalibrierung.md), Abschnitt 3):

- Clip-Recall 0,975 bei `min_share` 0,1; Fehlalarme gegen fremde Filme 0 (nur 744 Negative, obere Grenze 0,0051).
- Frame-Trefferquote 0,789 gesamt; copy 0,933, hflip 0,737, crop20 0,803, combo_b (Spiegelung, Farbe, Logo) 0,430.
- Alignment: Recall 0,867, Startfehler Median 0,24 bis 0,30 s (1-s-Raster).

Betriebsfall 1-s-Index ([kalibrierung.md](kalibrierung.md), Abschnitt 11): Ein Index mit 1 s Abstand ist 16-mal kleiner als einer mit jedem Frame, verliert aber
Treffer (Alignment-Recall der erkennbaren Kopien 0,47 statt 0,98, ohne Fehlalarme). Eine dichtere Anfrage (`--query-seconds-per-hash 0.2`) hebt ihn auf 0,89, bei 5-facher Hash-Zeit der Anfrage.

## 5. Grenzen, ehrlich

- **Schwellen sind nicht festgelegt.** Die Standardwerte (31 Bit, 0,90, Alignment) sind unverändert; die Stabilitätsbedingungen für eine Änderung sind laut
  [kalibrierung.md](kalibrierung.md) (Abschnitt 6 und 9.4) nicht erfüllt. Die Messung stammt von vier Filmen und nur aus Kinomaterial: kein Handy-Material,
  keine Streams, keine Screenrecordings, keine mehrfach kodierten Social-Media-Fassungen.
- **PDQ erkennt keine Spiegelung, kaum Zuschnitt oder Rand** (Tabelle in Abschnitt 3). Gleiches gilt für große Overlays und Bild-im-Bild
  ([Work.md](../Work.md), Abschnitt 3.3; nicht an eigenen Clips gemessen, außer Logo und Crop).
- **Kurze Clips:** Mit 1 s Abstand und `min_matches` 3 sind Clips unter 3 s kaum auffindbar ([kalibrierung.md](kalibrierung.md), Abschnitt 11.5).
- **Inhaltsarme Frames** (Schwarzbild, Standbild) erzeugen Fehlalarme; dagegen filtert die PDQ-Qualität (Standard 50). Ohne Filter erreichen auch die Embeddings das Fehlalarmziel nicht.
- **SigLIP meldet auch „gleicher Film, ähnliche Szene“**, nicht nur Kopien ([kalibrierung.md](kalibrierung.md), Abschnitt 3).
- **Andere Aufnahme derselben Szene ist ein fremdes Video** für beide Verfahren ([Work.md](../Work.md), Abschnitt 3.3).
- **Gezielte Umgehung:** Perceptual Hashes lassen sich durch kaum sichtbare Störungen aushebeln ([Work.md](../Work.md), Abschnitt 3.3, Literaturangabe, nicht hier gemessen).
- **Nicht jedes Videoformat wird gelesen.** Die Kette lehnt Formate ab, die sie nicht bitgleich dekodieren kann (z. B. HEVC im TS, AV1, VC-1, AVI/MPEG-4, echte Mitschnitte
  mit Zeitsprüngen); Liste und Status in [offen.md](offen.md), Abschnitt 1. Ob der eigene Bestand betroffen ist, ist nicht untersucht.
- **Tempo beim Dekodieren:** einkernig etwa 4-mal langsamer als ffmpeg, mit Threads (Standard) etwa gleich schnell; 4K, lange Filme und PS/TS sind nicht gemessen ([offen.md](offen.md), Abschnitt 2).
- **Datenschutz:** Embeddings von Videos mit Personen können personenbezogen sein ([Work.md](../Work.md), Abschnitt 9); ein Konzept dafür gibt es nicht.
