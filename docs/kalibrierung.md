# Kalibrierung der Schwellen (Messung auf Blender-Korpus)

Messung der Treffer-Schwellen von PDQ und Embeddings auf einem Korpus aus vier Blender-Filmen. Dieses Dokument
beschreibt Methode, Korpus und Ergebnisse und gibt Empfehlungen. **Im Code wurde nichts geändert** (Defaults:
`MatchConfig` 31/50, `AlignConfig`, CLI 0,90 / `min_share` 0,1); ob sie angepasst werden, entscheidet der Auftraggeber.
Die Stabilitätsbedingungen dafür sind **nicht erfüllt** (Abschnitt 6).

Rohdaten (CSV, Einzelberichte) liegen unter `testdata/corpus/eval/` und gehören nicht ins Git:
`d-aus|4|8|16/` (PDQ, je Merge-Distanz), `emb/` (Embeddings mit PDQ-Qualität, Qualitätsstufe 50),
`emb-q0/` (Embeddings ohne Qualität, für den Abgleich mit `embed-index query`).

## 1. Methode

* **Filme** (CC-BY, lokal, nicht im Git): Tears of Steel (Realfilm/VFX, 734 s), Elephants Dream (658 s, VFR,
  im Mittel 23,39 fps), Big Buck Bunny (635 s), Sintel (888 s). Film-ID = Dateistamm.
* **Korpus** (`scripts/make-corpus.sh`, Seed 1): 1206 Clips, rund 21 350 s Anfragevideo, 11 GB. 1152 Positive
  (je Film 16 Basis-Clips zu 6, 15 oder 30 s, davon fest: Anfang, letzte 60 s, erste und letzte Szene vor dem
  Abspann; je Basis-Clip 18 Varianten: copy, crf23/28/35, scale50, res360, crop10/20, pad43, hflip, eq, logo,
  noise, pal (Tempo 1,04271), fps15, combo_a/b/c; jede Variante direkt aus dem Film kodiert). 54 Negative:
  48 `samefilm` (Clips aus je 4 Hold-out-Fenstern à 20 s je Film, copy/crf28/hflip) und 6 `synthetic`
  (Schwarz, Fade, testsrc2, Fläche, Standbild, `other.mp4`). Negative aus Positiven gegen die drei fremden
  Filme kommen automatisch dazu.
* **Hold-out**: Treffer im Hold-out-Fenster (+-10 s) des Quellfilms sind ausgeblendet; Positive liegen mindestens
  15 s davon entfernt. 16 Fenster.
* **PDQ**: dichter Filmindex (0,2 s, `--min-quality 0`, 3173/3824/5328/4405 Frames: Big Buck Bunny/Elephants Dream/Sintel/Tears of Steel), Clips mit
  1 s Abstand (Standard) gehasht, je Frame einmal gesucht bis d <= 80. Score = 256 - d. Qualitätsstufe pro Frame
  (Anfrage und Ziel), Auswertung auf Stufe 50 (heutiger Standard). Merge-Distanz d in {aus, 4, 8, 16}: je ein
  eigener Index, nur die Anfrage wird mit derselben Distanz zusammengefasst.
* **Embeddings** (SigLIP base-patch16-224, 768 Dim., Abstand 1 s): Teilmenge `emb=1` (294 Clips: 240 Positive
  aus 6 Basis-Clips je Film mit 10 Varianten, 48 `samefilm`, 6 `synthetic`; 5127 Frames), Filmindex i8 und f32 aus
  demselben Cache (2923 Frames, 2,3 MB bzw. 9,0 MB). Je Frame die Ähnlichkeit zu allen Index-Frames, Raster
  0,800 ... 0,995 in 0,005, `min_share` in {0,05; 0,1; 0,2; 0,3; 0,5}.
  Embeddings haben keine eigene Qualität: Auf Stufe 50 gelten Frames, deren **PDQ-Qualität** (gleiche Zeit) >= 50
  ist, auf Anfrage- und Zielseite (Zuordnung zum nächsten PDQ-Frame bis 0,11 s). Ohne diesen Filter erreicht kein
  Schwellenwert FPR <= 1e-3 (Schwarzbilder in Anfang/Abspann aller Filme sind einander "ähnlich": FPR cross 1,1 % selbst bei
  0,995, `emb-q0/`). Das ist eine Erweiterung gegenüber dem ursprünglichen Plan.
* **Kennzahlen**: Frame-Ebene (TPR: bester Treffer innerhalb 0,5 s der Wahrheit; FPR cross: bester Treffer in
  fremdem Film; FPR same: im eigenen Film außerhalb Wahrheit +-10 s) und Clip-Ebene (positiv, wenn
  max(Query-in-Target, Target-in-Query) >= `min_share`). Wilson-Intervalle 95 %. **Die Frames eines Clips sind nicht
  unabhängig; die Intervalle sind eher zu eng**, effektiv zählt die Zahl der Clips (je Kategorie 64, bei Embeddings
  24; 64/64 Treffer -> untere Wilson-Grenze 0,94, 24/24 -> 0,86).
* **Empfehlung**: kleinste Schwelle mit FPR cross <= 1e-3 und oberer Wilson-Grenze <= 3e-3 (Ziel A) und Punkt mit
  maximalem F1 (Ziel B); `samefilm`-Negative gehen nicht in die FPR ein, sondern stehen getrennt.
* **Leave-one-film-out** (LOFO): Empfehlung neu berechnet ohne alle Clips eines Films; Bedingung: Verschiebung
  <= 2 Bit (PDQ) bzw. <= 0,01 (Embedding).
* **Abgleich**: Für je 5 Stichproben-Clips stimmen Query-in-Target/Target-in-Query der Eval (`clips_*.csv`) mit
  `oxiframe index query --min-share 0` (31/50) bzw. `embed-index query` (0,90, i8 und f32, `emb-q0`) überein
  (z. B. big_buck_bunny-b01_copy 26,7 % / 0,3 %; sintel-b02_pal 100 % / 3,9 %). Laufzeit der PDQ-Eval ohne
  Hashen 4,6 s (alle vier Merge-Distanzen zusammen 11 s), Embedding-Eval beim zweiten Lauf nur aus dem Cache 6,4 s
  (Erstlauf: 2923 Film-Frames etwa 45 min, 294 Clips 38 min, jeweils parallel zu anderen Läufen).

## 2. PDQ: Ergebnisse (Stufe 50, 1152 Positive, 19 591 Frames)

Frame-Ebene, gesamt (ohne samefilm):

| Schwelle | TPR | FPR cross [95 % Wilson] | FPR same |
|---|---|---|---|
| d <= 31 (heute) | 0,518 | 0 [0, 2,0e-4] | 0,0044 |
| d <= 47 | 0,594 | 0 [0, 2,0e-4] | 0,0047 |
| d <= 64 | 0,636 | 1,0e-4 [2,8e-5, 3,7e-4] | 0,0053 |
| **d <= 73 (Ziel A)** | 0,660 | 8,7e-4 [5,4e-4, 0,0014] | 0,0078 |
| d <= 80 (max F1, Rand des Rasters) | 0,690 | 0,0054 [0,0044, 0,0065] | 0,0172 |

TPR je Kategorie (Anteil Frames mit Treffer, Stufe 50):

| Kategorie | d <= 31 | d <= 47 | d <= 64 | d <= 73 |
|---|---|---|---|---|
| copy, crf23, crf28, fps15, res360 | 0,81-0,83 | 0,91-0,92 | 0,95 | 0,96 |
| crf35 | 0,814 | 0,911 | 0,946 | 0,957 |
| scale50 | 0,820 | 0,917 | 0,947 | 0,956 |
| eq, noise, pal, combo_c | 0,80-0,83 | 0,90-0,92 | 0,93-0,95 | 0,94-0,96 |
| logo (Overlay 20 %) | 0,334 | 0,601 | 0,771 | 0,834 |
| crop10 | 0,006 | 0,042 | 0,149 | 0,270 |
| combo_a (crop10+res360+crf28) | 0,007 | 0,040 | 0,141 | 0,268 |
| crop20 | 0 | 0,003 | 0,008 | 0,017 |
| pad43 | 0 | 0 | 0,006 | 0,016 |
| **hflip, combo_b (hflip+eq+logo)** | **0** | **0** | **0** | **0** |

* Der Gesamt-TPR (0,52) ist ein Mittel über Kategorien, von denen vier für PDQ grundsätzlich unerkennbar sind
  (Spiegelung, Letterbox, Beschnitt >= 20 %); er sagt wenig. Für Codec-, Skalierungs-, Helligkeits-, Rausch-,
  FPS- und Tempoänderungen liegt die Frame-Trefferquote bei d <= 31 bei rund 0,81-0,83.
* **Auffälligkeit**: Selbst die (fast) unveränderte Kopie (copy/crf23/crf28, gleiche Auflösung) erreicht nur zu 51,6 % d <= 10 (copy allein:
  34 % d <= 5); 3,6 % dieser Frames finden bis d <= 80 nichts. Das liegt nicht am Zeitversatz zwischen Anfrageframe und 0,2-s-Raster
  (Clips mit Start auf dem Raster verhalten sich gleich) und nicht an einem Film (BBB 0,456, ToS 0,503,
  Sintel 0,539, Elephants Dream 0,561 bei d <= 31). Ein Stichproben-Clip (tears_of_steel-b11_copy) trifft in den
  ersten 18 s bei d <= 31 gar nicht, bei d <= 60-90 aber am richtigen Versatz. Ursache nicht geklärt
  (Verdacht: Farbraum-/Pixelformat-Umrechnung zwischen Quelle und Neukodierung, nicht geprüft).
* **Elephants Dream (VFR)**: kein Problem sichtbar; der Film hat in PDQ die höchste TPR (0,561 bei d <= 31). Startfehler
  je Film wurden nicht getrennt ausgewertet (`align_*.csv` ist nach Kategorie gegliedert).
* FPR cross ist bis d <= 56 null (0 von 19 591 Frames) und steigt erst jenseits d <= 64; 105 Fremdtreffer bei
  d <= 80 (0,54 %). Wegen des Rasterrands bei 80 ist die Wahl des Ziels A (d <= 73) nur grob; die Obergrenze 1,4e-3 liegt
  noch unter 3e-3. **Vorsicht**: Die vier Filme sind einander inhaltlich fern. Ein FPR-Ziel von 1e-3
  rechtfertigt d <= 73 hier, aber nicht auf Material mit Wiederholungen (Serien, Intros, Werbung); dort sind
  `samefilm`-Werte (siehe unten) ein besserer Hinweis. Dass d <= 31 hier null Fehltreffer hat, bedeutet
  eher "kein Gegenbeispiel in 19 591 Frames" (obere Grenze 2e-4).
* `samefilm`-Negative (andere Szenen desselben Films): Clip-Ebene FPR 0 bei d <= 31, 0,010 bei d <= 64, 0,026 bei
  d <= 73 (min_share 0,1); Frame-Ebene 0,0021 bei d <= 47, 0,021 bei d <= 64 (Stufe 50).

Clip-Ebene (gesamt, Stufe 50):

| Schwelle | min_share | Recall | FPR [95 %] |
|---|---|---|---|
| d <= 31 | 0,1 | 0,648 | 0 [0, 0,0011] |
| d <= 73 | 0,1 | 0,760 | 8,6e-4 [2,9e-4, 0,0025] |
| d <= 73 | 0,2 | 0,740 | 0 [0, 0,0011] |
| d <= 73 | 0,5 | 0,693 | 0 [0, 0,0011] |

Ziel A je `min_share` (Clip-Ebene): d <= 71 (0,05), 73 (0,1), 80 (0,2, 0,3, 0,5). Der Recall pro Kategorie ist bei den
erkennbaren Kategorien 1,0 (64 von 64) bei d <= 31 und `min_share` 0,1; bei `min_share` 0,5 sinkt er auf 0,875.
**crf35 und scale50** haben bei d <= 31 / 0,1 den Recall 1,0 (Frame-TPR 0,814 / 0,820 gegenüber 0,827 für copy), also
keine Einbuße gegenüber heute; bei d <= 73 ist er nicht schlechter, da die Schwelle lockerer ist.

### Merge-Distanz (nur gemessen, Standard bleibt aus)

| d (Anfrage + Index) | Frames Stufe 50 | TPR d <= 31 | Clip-Recall (31, 0,1) | Align-Recall | Startfehler med/p95 [s] | falsche Segmente |
|---|---|---|---|---|---|---|
| aus | 19 591 | 0,518 | 0,648 | 0,493 | 0,03 / 0,20 | 0 |
| 4 | 19 432 | 0,516 | 0,648 | 0,480 | 0,03 / 0,30 | 0 |
| 8 | 19 323 | 0,512 | 0,647 | 0,471 | 0,04 / 0,50 | 0 |
| 16 | 19 041 | 0,505 | 0,647 | 0,475 | 0,03 / 0,50 | 0 |

Zusammenfassen spart nur 0,8 % (d=4) bis 2,8 % (d=16) der Anfrage-Frames und kostet etwas Recall und
Zeitgenauigkeit (Startfehler p95 steigt von 0,20 auf 0,50 s); FPR auf `synthetic` und falsche Segmente sind
ohnehin 0, es gibt also nichts zu verbessern. Fehltreffer auf `synthetic`: 0 bei d <= 31 bis d <= 64, 1 Frame bei d <= 80.
Empfehlung: aus lassen.

### Alignment (PDQ, 1 s Abstand, Qualität 50)

Standard (Toleranz 2 / Lücke 3 / min 3): Recall 0,493 bei d <= 31, Startfehler med 0,03 s, p95 0,20 s, Tempofehler p95 0,04,
0 falsche Segmente auf 3480 Negativen. Raster: **max_gap 5** hebt den Recall bei sonst gleichen Werten auf
0,560 (Toleranz 2, min 3, d <= 31), weiter 0 falsche Segmente; `min_matches` 5 senkt Recall (0,531) ohne Gewinn. Bei
d <= 73: Standard 0,616 (p95 1,12 s), max_gap 5 -> 0,670 (0 falsche Segmente), bei d <= 80 erscheinen die ersten
falschen Segmente (2 bei der Standardkonfiguration, 3 bei max_gap 5).

## 3. Embeddings: Ergebnisse (Stufe 50, 240 Positive, 3961 Frames)

Frame-Ebene (f32; i8 weicht höchstens um 0,004 TPR und 0,003 FPR ab):

| Schwelle | TPR (f32) | FPR cross [95 % Wilson] | FPR same (i8) |
|---|---|---|---|
| 0,850 (max F1: 0,935) | 0,902 | 0,026 [0,022, 0,032] | 0,571 |
| 0,880 | 0,856 | 0,0040 | 0,343 |
| 0,895 | 0,809 | 0,0018 [8,6e-4, 0,0036] | 0,241 |
| 0,900 (heute) | 0,789 | 0,0018 [8,6e-4, 0,0036] | 0,203 |
| **0,905 (Ziel A)** | 0,766 | 5,0e-4 [1,4e-4, 0,0018] | 0,170 |
| 0,920 | 0,685 | 2,5e-4 | 0,089 |
| 0,940 | 0,533 | 0 [0, 9,7e-4] | 0,029 |

* Heutiger Standard 0,90 hat FPR cross 1,8e-3 (obere Grenze 3,6e-3) und verfehlt das Ziel 1e-3 knapp; 0,905 erfüllt es.
  F1-Optimum ist 0,85 mit FPR 2,6 %: für eine Suche mit Qualitätsfilter zu locker.
* **FPR same** ist hoch (20 % bei 0,90): andere Szenen desselben Films sind semantisch ähnlich. Auf Clip-Ebene
  melden 15 % der `samefilm`-Clip/Film-Paare bei 0,90 / `min_share` 0,1 einen Treffer (0,078 bei 0,2; 0,063 bei 0,3;
  0,047 bei 0,5). **Embeddings erkennen "gleicher Film, ähnliche Szene", nicht nur Kopien.** `min_share` >= 0,3
  dämpft das; die Kopienerkennung bleibt bei 0,3 bei 0,96 Recall.
* TPR je Kategorie (f32, Stufe 50) bei 0,88 / 0,90 / 0,905 / 0,92:

| Kategorie | 0,88 | 0,90 | 0,905 | 0,92 |
|---|---|---|---|---|
| copy | 0,949 | 0,933 | 0,928 | 0,905 |
| eq | 0,928 | 0,903 | 0,888 | 0,849 |
| pal (Tempo 1,0427) | 0,926 | 0,904 | 0,896 | 0,864 |
| crop10 | 0,936 | 0,893 | 0,877 | 0,803 |
| scale50 | 0,936 | 0,876 | 0,856 | 0,789 |
| crop20 | 0,893 | 0,803 | 0,767 | 0,596 |
| crf35 | 0,827 | 0,740 | 0,696 | 0,626 |
| hflip | 0,771 | 0,737 | 0,727 | 0,670 |
| logo | 0,825 | 0,701 | 0,662 | 0,496 |
| combo_b (hflip+eq+logo) | 0,589 | 0,430 | 0,394 | 0,291 |

  Anders als PDQ erkennen Embeddings gespiegelte, beschnittene und mit Logo versehene Frames zu einem großen Teil; die
  schwächsten Fälle sind combo_b und starke Kompression (crf35), also Kombinationen.
* Clip-Ebene bei 0,90: Recall 0,975 (`min_share` 0,1), 0,971 (0,2), 0,963 (0,3), 0,917 (0,5); FPR cross 0 [0, 0,0051]
  (n = 744 Negative ohne samefilm). Ziel A je `min_share`: 0,905 (0,05), **0,895 (0,1)**, 0,870 (0,2), 0,865 (0,3 und 0,5), jeweils FPR 0,
  aber obere Wilson-Grenze 0,0051 > 3e-3: zu wenig Negative für die geforderte Sicherheit (Warnung im Bericht).
  crf35 und scale50 haben bei 0,895-0,90 / 0,1 Recall 1,0, wie heute.
* Alignment (Embeddings, 1 s): bei 0,90 Recall 0,86-0,87, Startfehler med 0,24-0,30 s, p95 1,1-1,2 s (1 s Raster!),
  0 falsche Segmente auf 744 Negativen; **bei 0,85** Recall 0,925, aber 9 falsche Segmente. Raster: max_gap 5 mit
  Toleranz 3 und min_matches 3 -> Recall 0,904, 0 falsche Segmente bei 0,90 (Standardkonfiguration 0,867).
  Auf den 192 `samefilm`-Paaren entstehen falsche Segmente schon bei 0,90 (15) und mehr bei 0,85 (33); `synthetic`: 0.
* **i8 gegen f32**: praktisch gleich. Größte Abweichung über das ganze Raster: TPR 0,0038, FPR cross 0,0027; gleiche
  Empfehlungen (0,905 / 0,850), gleiche LOFO-Verschiebungen. i8 braucht ein Viertel des Platzes (2,3 gegen 9,0 MB)
  und sucht schneller (0,2 gegen 2,7 s für alle Clips). Empfehlung: i8 bleibt Standard.

## 4. Tears of Steel (Realfilm) getrennt

Frame-Ebene, Stufe 50, jeweils TPR / FPR cross der Clips des Films (Clips mit Quelle aus diesem Film gegen die
übrigen drei):

| Film | PDQ d <= 31 | PDQ d <= 64 | PDQ d <= 73 | Emb 0,90 (f32) | Emb 0,905 |
|---|---|---|---|---|---|
| big_buck_bunny | 0,456 / 0 | 0,630 / 0 | 0,648 / 0 | 0,853 / 0,0048 | 0,840 / 0,0016 |
| elephants_dream | 0,561 / 0 | 0,645 / 0 | 0,671 / 0 | 0,725 / 0 | 0,696 / 0 |
| sintel | 0,539 / 0 | 0,668 / 4e-4 | 0,693 / 0,0019 | 0,742 / 0 | 0,709 / 0 |
| **tears_of_steel** | 0,503 / 0 | 0,597 / 0 | 0,620 / 0,0015 | 0,807 / 0,0010 | 0,784 / 0 |

Der Realfilm liegt in beiden Verfahren im Bereich der animierten Filme, bei PDQ in der Mitte, bei Embeddings an
zweiter Stelle; er löst die LOFO-Instabilität von PDQ aus (siehe unten). Mit n = 1 Realfilm sind das keine
belastbaren Aussagen über Realfilm im Allgemeinen.

## 5. Empfehlungen (nur Vorschlag, Defaults unverändert)

| Größe | Heute | Messwert-Vorschlag | Anmerkung |
|---|---|---|---|
| PDQ-Schwelle | d <= 31 | d <= 47 konservativ (Frame-TPR +8 Punkte, FPR 0 auf 19 591 Frames); d <= 73 laut FPR-Ziel 1e-3 | Ziel A ist hier vom Raster (80) und von der Inhaltsferne der Filme abhängig |
| PDQ-Qualität | 50 | 50 beibehalten | Stufe 0 hat FPR cross 0,0098 (Schwarzbilder), ab Stufe 10 null; kaum TPR-Gewinn unterhalb 50 (0,518 bei Stufe 0, 0,521 bei Stufe 10) |
| Merge-Distanz | aus | aus | Recall und Zeitgenauigkeit sinken |
| PDQ `min_share` | 0,1 | 0,1 | je Anteil 0,05 bis 0,5 sinkt der Recall von 0,77 auf 0,69 (d <= 73) |
| Align (PDQ) | 2 / 3 / 3 | max_gap 5, sonst gleich | Recall +6,7 Punkte, 0 falsche Segmente |
| Embedding-Schwelle | 0,90 | 0,905 (FPR-Ziel) bzw. 0,895 bei `min_share` 0,1 | Unterschied zu heute klein; PDQ-Qualitätsfilter voraussetzen |
| Embedding `min_share` | 0,1 | 0,3 bei 0,90 (samefilm-FPR 0,063 statt 0,146) | Recall 0,963 |
| Embedding i8/f32 | i8 | i8 | kein messbarer Unterschied |
| Align (Embedding) | 2 / 3 / 3 | Toleranz 3, max_gap 5, min 3 | Recall 0,904, 0 falsche Segmente; Toleranz >= Abtastabstand |

## 6. Stabilitätsbedingungen (Entscheidung über Defaults)

Bedingung nach Spezifikation: LOFO-Verschiebung <= 2 Bit bzw. <= 0,01, Wilson-Obergrenze hält, Recall crf35/scale50
nicht schlechter als heute.

* **PDQ, LOFO** (Ziel A Frame-Ebene: d <= 73; ohne BBB 71, ohne ED 71, ohne Sintel 73, ohne ToS 73; max F1 immer 80;
  Clip-Ebene `min_share` 0,05: 71 -> 69 / 69 / 69 / **75**): größte Verschiebung 4 Bit (Tears of Steel, `min_share` 0,05)
  -> **nicht erfüllt**; ohne `min_share` 0,05 wären es 2 Bit.
* **Embeddings, LOFO** (Ziel A Frame-Ebene 0,905; ohne BBB **0,890**, sonst 0,905; max F1 0,850, ohne ED und Sintel 0,865; Clip-Ebene
  stabil auf 0,005): größte Verschiebung 0,015 -> **nicht erfüllt** (knapp).
* **Wilson-Obergrenze**: Frame-Ebene hält (PDQ d <= 73: 1,4e-3; Embedding 0,905: 1,8e-3, jeweils <= 3e-3). Clip-Ebene
  Embeddings: 5,1e-3 > 3e-3 (zu wenig Negative). PDQ Clip-Ebene 2,5e-3 hält.
* **Recall crf35/scale50**: nicht schlechter als heute bei PDQ (Schwelle lockerer) und bei Embeddings auf Clip-Ebene mit
  0,895/0,1 (1,0); auf Frame-Ebene sinkt crf35 bei 0,905 von 0,740 auf 0,696.

Ergebnis: zwei von drei Bedingungen sind nicht erfüllt. Nach der Spezifikation bleiben die Defaults, und die Werte
dieser Tabelle gehören in die README als "gemessen auf Blender-Korpus" mit den Vorbehalten unten. Die
Verschiebungen sind klein (2-4 Bit, 0,015) und liegen im Rahmen der Streuung bei vier Filmen.

## 7. Vorbehalte

* Nur **vier Filme**, drei davon animiert (Blender-Stil: flache Flächen, wenig Filmkorn); ein Realfilm. LOFO mit
  vier Filmen ist eine grobe Stabilitätsprüfung.
* **Nur Kinomaterial**: kein Kamera-Handy-Material, keine Streams, keine Screenrecordings, keine Social-Media-Re-Encodes mit
  mehreren Generationen, Werbeeinblendungen oder Untertitel.
* **Frames sind nicht unabhängig** (derselbe Clip, benachbarte Sekunden); Wilson-Intervalle sind zu eng. Effektive
  Stichprobe: 64 (PDQ) bzw. 24 (Embeddings) Clips je Kategorie.
* Die FPR-Ziele hängen vom **Negativenmix** ab: Fremdtreffer zwischen den vier Filmen sind selten; Material mit
  Wiederholungen wäre schlechter. Die Embedding-Teilmenge hat nur 744 Clip/Film-Paare als Negative (ohne samefilm).
* Embedding-Qualität stammt aus **PDQ** (Verfahren fremd); bei Schwarzbildern ohne Filter ist FPR 1 %.
* PDQ-Raster endet bei d <= 80; "max F1" und Ziel A liegen am Rand und sind Untergrenzen für die Schwelle, an
  der FPR steigt.
* Der Eval-Index ist dicht (0,2 s); produktive Indizes mit 1 s Abstand haben bis zu 0,5 s Versatz zur Anfrage und damit
  schlechteren Recall.
* Das Embedding-Cache-Format hängt am Pfad und an der Änderungszeit der Videodatei; bei Neuerzeugung des Korpus
  neu einbetten (ca. 1 Stunde CPU).
* Ursache der niedrigen PDQ-Treffer bei Kopien (siehe Abschnitt 2) ist offen.

## 8. Reproduktion

```
scripts/make-corpus.sh --seed 1 --size full
scripts/run-eval.sh --merge "aus 4 8 16" --align-grid           # PDQ; Filmindizes werden gebaut (~15 min je Index)
M=$OXIFRAME_SIGLIP_DIR; C=testdata/corpus
oxiframe --seconds-per-hash 1.0 embed-index build -o $C/films-emb-i8.emb  --model $M --dtype i8  --cache-dir $C/cache/emb <Filme>
oxiframe --seconds-per-hash 1.0 embed-index build -o $C/films-emb-f32.emb --model $M --dtype f32 --cache-dir $C/cache/emb <Filme>
oxiframe --seconds-per-hash 1.0 eval --corpus $C --pdq-index $C/films-aus.idx \
  --emb-index $C/films-emb-i8.emb --emb-index $C/films-emb-f32.emb --model $M --cache-dir $C/cache/emb \
  --emb-only-subset --align-grid --out $C/eval/emb
```

Ohne `--pdq-index` werden Embeddings ohne Qualitätsfilter ausgewertet (Stufe 0). Der Bericht enthält je Quelle auch die
LOFO-Tabelle (`loo_*.csv`) und Anteile je Clip/Film (`clips_*.csv`).
