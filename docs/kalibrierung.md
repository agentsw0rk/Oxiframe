# Kalibrierung der Schwellen (Messung auf Blender-Korpus)

Bereich Technik, Karte: [docs/README.md](README.md). Anwenden: [anwenden.md](anwenden.md), Nutzen: [nutzen.md](nutzen.md), Offen: [offen.md](offen.md).

Messung der Treffer-Schwellen von PDQ und Embeddings auf einem Korpus aus vier Blender-Filmen. Dieses Dokument
beschreibt Methode, Korpus und Ergebnisse und gibt Empfehlungen. **Im Code wurde nichts geändert** (Defaults:
`MatchConfig` 31/50, `AlignConfig`, CLI 0,90 / `min_share` 0,1); ob sie angepasst werden, entscheidet der Auftraggeber.
Die Stabilitätsbedingungen dafür sind **nicht erfüllt** (Abschnitt 6).

> **Überholt (PDQ):** Die PDQ-Zahlen der Abschnitte 2, 5, 6 und 7 stammen aus einem Filmindex mit 0,2-s-Raster. Dessen
> Phasenfehler hat sie stark verfälscht (TPR, d <= 73-Empfehlung, 52-Prozent-Wert, Stabilitätsprüfung). Maßgeblich ist
> **Abschnitt 9** (Index mit jedem Frame). Die Embedding-Abschnitte (3, 4) sind davon nicht berührt, nutzen aber den
> PDQ-Index für die Qualitätsfilterung (Zuordnung bis 0,11 s).
>
> Die Embedding-Werte sind durch die ffmpeg-freie Videokette unverändert: Die Eingabebilder sind bitgleich zur alten Kette (siehe `docs/plan-ohne-ffmpeg.md`, Schritt 6).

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

## 2. PDQ: Ergebnisse (Stufe 50, 1152 Positive, 19 591 Frames) - ÜBERHOLT, siehe Abschnitt 9

*Nur für den 0,2-s-Rasterindex gültig; die Auffälligkeit (52 % bei Kopien) war ein Rasterartefakt.*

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
  ersten 18 s bei d <= 31 gar nicht, bei d <= 60-90 aber am richtigen Versatz. Die damals offene Ursache ist
  der Raster-Phasenfehler (Abschnitt 9); die Farbraum-Vermutung wurde nicht gebraucht.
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

## 5. Empfehlungen (nur Vorschlag, Defaults unverändert) - PDQ-Zeilen überholt (Abschnitt 9)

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

## 6. Stabilitätsbedingungen (Entscheidung über Defaults) - PDQ-Teil überholt (Abschnitt 9)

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
* Der Eval-Index war hier dicht (0,2 s), das reichte aber nicht (Abschnitt 9: erst jeder Frame trifft Kopien zuverlässig);
  produktive Indizes mit 1 s Abstand haben bis zu 0,5 s Versatz zur Anfrage und damit schlechteren Recall.
* Das Embedding-Cache-Format hängt am Pfad und an der Änderungszeit der Videodatei; bei Neuerzeugung des Korpus
  neu einbetten (ca. 1 Stunde CPU).
* Ursache der niedrigen PDQ-Treffer bei Kopien: Raster des Filmindex, siehe Abschnitt 9.

## 8. Reproduktion

```
scripts/make-corpus.sh --seed 1 --size full
scripts/run-eval.sh --merge "aus 4 8 16" --align-grid           # PDQ mit 0,2-s-Raster (überholt, Abschnitt 9); ~15 min je Index
scripts/run-eval.sh --index-seconds 0 --merge "aus 4 8 16" --align-grid --out testdata/corpus/eval-allframes   # jeder Frame (Abschnitt 9; ~45 min CPU je Index)
M=$OXIFRAME_SIGLIP_DIR; C=testdata/corpus
oxiframe --seconds-per-hash 1.0 embed-index build -o $C/films-emb-i8.emb  --model $M --dtype i8  --cache-dir $C/cache/emb <Filme>
oxiframe --seconds-per-hash 1.0 embed-index build -o $C/films-emb-f32.emb --model $M --dtype f32 --cache-dir $C/cache/emb <Filme>
oxiframe --seconds-per-hash 1.0 eval --corpus $C --pdq-index $C/films-aus.idx \
  --emb-index $C/films-emb-i8.emb --emb-index $C/films-emb-f32.emb --model $M --cache-dir $C/cache/emb \
  --emb-only-subset --align-grid --out $C/eval/emb
```

Ohne `--pdq-index` werden Embeddings ohne Qualitätsfilter ausgewertet (Stufe 0). Der Bericht enthält je Quelle auch die
LOFO-Tabelle (`loo_*.csv`) und Anteile je Clip/Film (`clips_*.csv`).

## 9. Wiederholung mit jedem Frame (PDQ, maßgeblich)

### 9.1 Hypothese: Phasenfehler des 0,2-s-Rasters - bestätigt

Die Clips werden mit 1 s Abstand gehasht, ihre Zeit im Film ist `Start + t`; der alte Filmindex enthielt nur jeden
6. Frame (Big Buck Bunny, 30 fps) bzw. 4. Frame (24 fps). Ein Clip-Frame liegt damit bis zu 0,1 s neben dem nächsten
Indexframe, und PDQ ändert sich bei Bewegung innerhalb von 0,1 s um viele Bit. Messung an 10 `copy`-Clips (crf18; je zwei
Clips Big Buck Bunny, Elephants Dream und Sintel, vier Tears of Steel; 161 Frames, Qualität >= 50), Hamming-Distanz zum
Indexframe:

| Vergleichsframe im Film | Median | p90 | Anteil <= 10 | Anteil <= 31 |
|---|---|---|---|---|
| Frame zur exakten Zeit `Start + t` (jeder Frame im Index) | 2 | 8 | 0,919 | 0,975 |
| nächster Frame des 0,2-s-Rasters (wie im alten Index) | 22 | 84 | 0,292 | 0,621 |
| beste Distanz in +-0,6 s um `Start + t` | 2 | 6 | 1,000 | 1,000 |

(Nur die 4 Tears-of-Steel-Clips, 66 Frames: exakt Median 2 / p90 4 / 100 % <= 10; Raster Median 36 / p90 106 / 12 % <= 10.)
Das Minimum in +-0,6 s liegt bei Kopien auf Distanz 0 bis 6, die Zeit passt dort aber nicht immer genau: pro Clip
ein konstanter Versatz zur nominellen Zeit, z. B. -67 ms (2 Frames) bei zwei Big-Buck-Bunny-Clips; bei Elephants Dream
(VFR) wandert der Versatz innerhalb eines Clips (b05: +108 bis +358 ms). Die Wahrheitstoleranz von +-0,5 s fängt das ab,
eine "exakte Zeit"-Messung nicht; die Zahlen der ersten Zeile sind deshalb eine Untergrenze. Die frühere Aussage, Clips
mit Start auf dem Raster verhielten sich gleich, trifft nicht zu: Der Clip-Start liegt zwar auf 0,1 s, die tatsächlichen
Frames aber nicht auf dem Raster des Index. Ein Farbraum- oder Pixelformatproblem ist nicht nötig, um die Zahlen zu
erklären: bei exakter Zeit liegen Kopien bei Distanz 0 bis 8. Stichprobe gegen `OXIFRAME_LEGACY_DECODE=1` (nur im früheren Stand `rust-decoder`, Commit `a0e1177`, nicht mehr im Code von main): 3 Clips
hashgleich zum Cache.

### 9.2 Aufbau

Index mit jedem Frame (`--seconds-per-hash 0 index build --min-quality 0`): 73 262 Frames (Big Buck Bunny 19 036,
Elephants Dream 15 294, Sintel 21 312, Tears of Steel 17 620), `films-all-aus.idx` 13,6 MB (rund 185 Byte/Frame). Die
Varianten mit Zusammenfassung 4/8/16 entstanden aus demselben Hashlauf (11,5 / 10,5 / 9,1 MB; 56 726 / 49 636 / 38 639
Frames), gleichwertig zu neu hashen mit `--merge-distance`, da Qualität 0 nichts verwirft. Bau je Film parallel
(4 Prozesse): Wandzeit 21:47 min (Big Buck Bunny), 15:56 (Elephants Dream), 5:40 (Sintel), 1:18 (Tears of Steel);
CPU-Zeit zusammen 2636 s (44 min); höchstens 180 MB Speicher je Prozess. Eval (Hash-Cache der Clips
unverändert): 7 bis 17 s je Merge-Distanz einschließlich Align-Raster, 6 Threads. Ergebnisse unter
`testdata/corpus/eval-allframes/d-aus|4|8|16/` (nicht im Git). Die Auswertung ist unverändert (Zeiten kommen aus
dem Index, Wahrheitstoleranz +-0,5 s); eine fehlerhafte Rasterannahme im Eval-Code wurde nicht gefunden, der Code
blieb daher unverändert (`run-eval.sh` hat nur die neue Option `--index-seconds`).

### 9.3 Frame-Ebene (Qualität 50, 19 591 Frames, Merge aus)

| Schwelle | TPR | FPR cross [95 % Wilson] | FPR same | alt (Raster 0,2 s): TPR / FPR cross |
|---|---|---|---|---|
| d <= 31 (heute) | 0,633 | 0 [0, 2,0e-4] | 0,0056 | 0,518 / 0 |
| d <= 47 | 0,652 | 0 [0, 2,0e-4] | 0,0056 | 0,594 / 0 |
| d <= 64 | 0,679 | 2,6e-4 | 0,0066 | 0,636 / 1,0e-4 |
| **d <= 69 (kleinste Schwelle mit FPR <= 1e-3)** | 0,689 | 7,7e-4 [4,6e-4, 0,0013] | 0,0081 | d <= 73: 0,660 / 8,7e-4 |
| d <= 80 (max F1 0,838, Rand des Rasters) | 0,728 | 0,0096 [0,0084, 0,0111] | 0,0275 | 0,690 / 0,0054 |

F1 bei d <= 69: 0,816 (Wilson-Obergrenze 1,3e-3, unter 3e-3). Der Gesamt-TPR mischt erkennbare und grundsätzlich
nicht erkennbare Kategorien; je Kategorie (TPR):

| Kategorie | d <= 10 | d <= 25 | d <= 31 | d <= 47 | d <= 64 | d <= 80 |
|---|---|---|---|---|---|---|
| copy, crf23 | 0,98 | 1,000 | 1,000 | 1,000 | 1,000 | 1,000 |
| crf28 | 0,962 | 1,000 | 1,000 | 1,000 | 1,000 | 1,000 |
| crf35 | 0,830 | 0,993 | 0,999 | 1,000 | 1,000 | 1,000 |
| scale50, res360 | 0,82 | 0,995-0,997 | 0,998 | 1,000 | 1,000 | 1,000 |
| fps15, pal, combo_c | 0,74-0,97 | 0,995-1,000 | 0,997-1,000 | 1,000 | 1,000 | 1,000 |
| eq | 0,826 | 0,988 | 0,994 | 0,995 | 0,995 | 0,995 |
| noise | 0,917 | 0,975 | 0,977 | 0,979 | 0,980 | 0,981 |
| logo (Overlay 20 %) | 0,005 | 0,310 | 0,459 | 0,706 | 0,866 | 0,949 |
| crop10, combo_a | 0 | 0,006 | 0,011-0,012 | 0,05 | 0,19-0,20 | 0,55-0,56 |
| crop20 | 0 | 0 | 0 | 0,003 | 0,012 | 0,040 |
| pad43 | 0 | 0 | 0 | 0 | 0,010 | 0,047 |
| hflip, combo_b | 0 | 0 | 0 | 0 | 0 | 0 (hflip 9e-4) |

* **Kopien** (copy/crf23/crf28): 96-98 % bei d <= 10 (vorher 52 %), 100 % bei d <= 25, kein Frame ohne Treffer bis
  d <= 80 (vorher 3,6 %). Je Film bei d <= 10: Big Buck Bunny 0,996, Sintel 0,997, Tears of Steel 0,995, Elephants Dream
  0,911 (VFR; bei d <= 31 überall 1,000).
* Für die erkennbaren Veränderungen (Codec, Skalierung, Helligkeit, Rauschen, FPS, Tempo) liegt die Frame-TPR bei d <= 31
  nun bei 0,98-1,00 statt 0,81-0,83. Der Gesamt-TPR 0,633 entsteht durch sechs nicht oder kaum erkennbare Kategorien
  (hflip, combo_b, pad43, crop20, crop10, combo_a) und logo.
* **FPR cross** ist bis d <= 56 null und steigt erst darüber (2,6e-4 bei 64, 0,96 % bei 80). Bei d <= 80 ist die Rate höher
  als im alten Index (0,96 % statt 0,54 %); plausible Ursache: das Ziel hat 4,4-mal so viele Frames (73 262 statt 16 730).
  Das ist nicht weiter untersucht; es spricht dafür, dass dichte Indizes eine strengere Schwelle brauchen.
* **Die FPR-1e-3-Empfehlung (d <= 69) ist als Betriebspunkt für Kopien nicht sinnvoll**: Bei allen gut erkennbaren Kategorien
  ist die TPR schon bei d <= 25-31 gesättigt; der Gewinn bis 69 kommt aus logo (0,46 -> 0,87) und crop10 (0,01 -> 0,19) und
  wird mit höherer FPR same erkauft (0,0056 -> 0,0081; `samefilm`-Frames: FPR same 0 bis d <= 40, 0,0063 bei 47, 0,023 bei 64).
  Das FPR-Kriterium hängt am Kategorienmix und liefert hier deshalb keinen belastbaren Punkt.
* **FPR same** (eigener Film, außerhalb Wahrheit +-10 s): bei Kopien 0,0083 schon bei d <= 10; alle 9 Frames stammen aus drei
  Sintel-Clips (b06, b10, b15, jeweils copy), vermutlich Wiederholungen im Film (nicht geprüft), kein Rasterartefakt.

### 9.4 Clip-Ebene, Leave-one-film-out

| Schwelle | min_share | Precision | Recall | FPR [95 % Wilson] |
|---|---|---|---|---|
| d <= 31 | 0,1 | 1,000 | 0,660 | 0 [0, 0,0011] |
| d <= 69 | 0,05 | 0,991 | 0,780 | 0,0023 [0,0012, 0,0045] |
| d <= 69 | 0,1 | 0,997 | 0,765 | 8,6e-4 [2,9e-4, 0,0025] |
| d <= 69 | 0,2 | 1,000 | 0,732 | 0 [0, 0,0011] |

Kleinste Schwelle mit Clip-FPR <= 1e-3: d <= 65 (min_share 0,05), 69 (0,1), 75 (0,2), 80 (0,3 und 0,5). Der Clip-Recall der
erkennbaren Kategorien ist bei d <= 31 und `min_share` 0,05 bis 0,5 wie vorher 1,0 (je 64 von 64). Der Gesamtwert 0,66 kommt von
den nicht erkennbaren Kategorien und logo (0,77 bei 0,1).

Leave-one-film-out (Qualität 50, Toleranz 2 Bit):

| ohne Film | FPR-Punkt (alle: d <= 69) | max F1 (alle: 80) | Clip min_share 0,1 (alle: 69) | max Verschiebung (alle `min_share`) |
|---|---|---|---|---|
| Big Buck Bunny | 69 | 80 | 67 | 2 Bit |
| Elephants Dream | 67 | 80 | 67 | 2 Bit |
| Sintel | 71 | 80 | 67 | 2 Bit |
| Tears of Steel | 71 | 80 | 73 | **4 Bit** |

Größte Verschiebung weiter 4 Bit (Tears of Steel, Clip-Ebene `min_share` 0,1; vorher ebenfalls 4 Bit bei 0,05): Die
Stabilitätsbedingung ist **nicht erfüllt**. Auf Frame-Ebene (FPR-Punkt) liegt die Verschiebung bei 2 Bit (vorher 2 Bit).
Der Realfilm bleibt der Ausreißer. "Max F1" liegt immer am Rasterrand (80) und trägt keine Information.

### 9.5 Merge-Distanz (Index und Anfrage zusammengefasst)

| d | Frames Stufe 50 | TPR d <= 31 | Clip-Recall (31, 0,1) | Align-Recall (Standard) | Startfehler med/p95 [s] | falsche Segmente | FPR-Punkt (FPR <= 1e-3) |
|---|---|---|---|---|---|---|---|
| aus | 19 591 | 0,633 | 0,660 | 0,595 | 0,03 / 0,18 | 0 | d <= 69 |
| 4 | 19 432 | 0,631 | 0,660 | 0,583 | 0,03 / 0,23 | 0 | 69 |
| 8 | 19 323 | 0,630 | 0,660 | 0,580 | 0,03 / 0,20 | 0 | 71 |
| 16 | 19 041 | 0,625 | 0,657 | 0,570 | 0,03 / 0,27 | 0 | 71 |

Die Aussage bleibt: Zusammenfassen spart bei Anfragen mit 1 s Abstand nur 0,8-2,8 % der Frames und kostet Align-Recall und
Zeitgenauigkeit; Standard bleibt aus. Beim Index mit jedem Frame schrumpft dagegen die Indexgröße deutlich (73 262 ->
56 726 / 49 636 / 38 639 Frames, Datei 13,6 -> 11,5 / 10,5 / 9,1 MB) bei Frame-TPR (d <= 31) 0,633 -> 0,625 im ungünstigsten
Fall. Das ist gemessen, aber kein Vorschlag.

### 9.6 Alignment (Qualität 50, Merge aus)

Standard (Toleranz 2 / Lücke 3 / min 3), d <= 31: Recall **0,595** (vorher 0,493), Startfehler med 0,03 s / p95 0,18 s,
Tempofehler p95 0,04, **0 falsche Segmente** auf 3480 Negativen. Bei den erkennbaren Kategorien 0,9375 (60/64) statt 1,0:
Eine Nachprüfung der 64 `copy`-Clips mit `index query --align` zeigt für alle ein Segment, bei vier ist die Überlappung
(IoU) mit der Wahrheit < 0,5: drei Elephants-Dream-Clips (b04, b05, b11; das Segment zerfällt in 2-3 Teile, vermutlich VFR mit
wanderndem Zeitversatz, siehe 9.1) und ein Tears-of-Steel-Clip (b10: Segment nur 0-6 s von 15 s). Raster: **max_gap 5**
(Toleranz 2, min 3) hebt den Recall auf 0,629 (d <= 31) bzw. 0,678 (d <= 69), weiter 0 falsche Segmente (Toleranz 3: gleich
hoch); `min_matches` 5 senkt den Recall leicht ohne Nutzen. Bei d <= 80 treten falsche Segmente auf (Standard 3, max_gap 5 mit
min 3: 3, mit min 5: 0); bei d <= 69 mit min_matches >= 3 gibt es keine (mit min_matches 2: 2-3).

### 9.7 Vorschlag (nur Vorschlag, Defaults unverändert)

| Größe | Heute | Vorschlag nach neuer Messung |
|---|---|---|
| PDQ-Schwelle | d <= 31 | 31 beibehalten oder 47 (TPR +1,9 Punkte, FPR cross 0 auf 19 591 Frames); die frühere Empfehlung d <= 73 ist hinfällig; bei dichten Indizes nicht über 56 |
| Merge-Distanz | aus | aus |
| Align (PDQ) | 2 / 3 / 3 | max_gap 5 (Recall +3,4 Punkte bei d <= 31, 0 falsche Segmente), sonst gleich |

### 9.8 Vorbehalte und Offenes

* Die Frame-TPR in 9.3 hängt am Kategorienmix; die Tabelle je Kategorie ist aussagekräftiger. Wilson-Intervalle sind zu eng
  (Frames desselben Clips; effektiv 64 Clips je Kategorie).
* Nur 4 Filme, 3 animiert; FPR-Ziele hängen vom Negativenmix ab; "max F1" und Ziel A kleben am Rasterrand 80.
* Die Hashgleichheit SIMD/Legacy wurde nur an 3 Clips geprüft; die Filmindizes wurden nur mit dem neuen Weg gehasht.
* Der Hypothesentest in 9.1 beruht auf 10 Clips (161 Frames); die Eval-Ergebnisse (9.3 ff.) bestätigen ihn über den ganzen Korpus.
* Offen: (a) warum Elephants-Dream-Clips bei d <= 10 nur 0,911 erreichen und im Align zerfallen (VFR-Vermutung, nicht per
  Frame-PTS-Abgleich belegt); (b) ob die Nicht-Treffer bei eq (0,6 %) und noise (2 %) dunkle Frames mit niedriger Qualität
  sind; (c) die Clips sind um bis zu 2 Frames gegen die nominelle Zeit versetzt (ungeklärt: `-ss` oder Neukodierung);
  (d) das Verhalten mit einem Index von 1 s Abstand statt jedem Frame (siehe Abschnitt 11).
* Die Dateien unter `testdata/corpus/eval/` (alter Lauf) bleiben zum Vergleich liegen; neue Ergebnisse in `eval-allframes/`.

## 10. Standardwert `max_gap` = 5 s

Folge aus Abschnitt 9: `AlignConfig::default().max_gap` steht jetzt auf 5 s (vorher 3 s). Die Lückentoleranz für Tempo-Geraden
und die Verkettung bleibt bewusst fest bei 6 s (`SLOPE_GAP`): Mit `2·max_gap` = 10 s las die Suche eine Stufe im Versatz
(Schnitt) als Tempo-Rampe (Test `step_in_offset_is_not_a_ramp` schlug fehl, Segment mit Tempo 1,17).
Messung (Index mit jedem Frame, Schwelle d≤31, Merge aus, `testdata/corpus/eval-gap5`): Alignment-Recall 0,6285 (vorher 0,5946),
Segmente je erkennbarem Positiv 1,00 (vorher 1,09), 0 falsche Segmente auf 3 480 Negativen, Startfehler med 0,03 s / p95 0,20 s.
Der Test `large_gap_splits_segments` nutzt jetzt eine Lücke von 6 s.

Nachtrag F1 (mehrere Kopien je Anfrage-Stelle, `docs/technik.md` Abschnitt 6): gleicher Lauf mit `--align-grid` vorher/nachher.
Alle Zeilen mit Standardparametern (Toleranz 2 / `max_gap` 5 / `min_matches` 3, jede Schwelle) sind identisch (Recall 0,6285,
0 falsche Segmente auf 3 480 Negativen, Segmente je Positiv 0,66). In allen 1701 Rasterzeilen bleiben Recall, falsche Segmente
und Negative mit Segment gleich, auch bei `samefilm`; nur Segmente je Positiv steigen in 300 Zeilen leicht (`min_matches` 2 oder
d <= 69/80, z. B. 0,67 -> 0,68), also zusätzliche Kopien im eigenen Film. Eine Variante mit `min_matches` statt `2·min_matches`
Frames als Grenze brachte bei d <= 80 auf `samefilm` 1 bis 3 zusätzliche Segmente; deshalb die strengere Grenze.

## 11. Filmindex mit 1 s Abstand (Betriebsfall) und dichtere Anfrage

Frage: Der Standard `--seconds-per-hash 1` baut Filmindizes mit einem Frame je Sekunde. Wie viel Trefferquote geht gegenüber
dem Index mit jedem Frame (Abschnitt 9) verloren, und hilft eine dichter abgetastete Anfrage? Alle Läufe: Merge aus,
Qualität 50, Wahrheit +-0,5 s, 1206 Clips (1152 positiv), Alignment mit Standard (Toleranz 2 / max_gap 5 / min 3). Keine
Standardwerte im Code geändert; neu ist nur das Hilfsprogramm `examples/phase_window.rs`.

### 11.1 Aufbau

* Filmindex 1 s: `films-1s-aus.idx`, Frames bei Film-Zeit 0, 1, 2, ... (635 / 665 / 888 / 735 Frames, zusammen **2 923 Frames,
  4,57 MB**, rund 1 560 Byte/Frame inkl. Kopf; Index mit jedem Frame: 73 262 Frames, 13,57 MB). Bau seriell:
  133 s Wandzeit, 443 s Nutzer-CPU, 184 MB Spitzenspeicher (Index mit jedem Frame: 44 min CPU).
* Anfrage 1 s (A): vorhandener Cache `testdata/corpus/pdq/` (Clip-Start auf 0,1-s-Raster, danach 1 s Abstand).
* Anfrage 0,2 s (B) und 0,5 s (D): Clips neu gehasht in getrennten Korpus-Ordnern `testdata/corpus-q02/` und
  `testdata/corpus-q05/` (Symlinks auf manifest/holdouts/films/clips, eigener `pdq/`-Cache), damit der 1-s-Cache bleibt.
  Frames (Qualität 50): A 20 542 (alle Qualitäten), B 114 753, D 41 566. Hash-Zeit der Clips: B 1 239 s Wandzeit (6 Threads,
  einschließlich Eval), D 643 s; A 2 s (Cache).
* (C) Referenz: Index mit jedem Frame, Anfrage 1 s: `testdata/corpus/eval-gap5` (Abschnitt 10), nur zitiert.
* Ergebnisse: `testdata/corpus/eval-1s-A|B|D/` (nicht im Git).

### 11.2 Ergebnisse (Schwelle d <= 31 / d <= 47)

| Größe | (C) Index jeder Frame, Anfrage 1 s | (A) Index 1 s, Anfrage 1 s | (B) Index 1 s, Anfrage 0,2 s | (D) Index 1 s, Anfrage 0,5 s |
|---|---|---|---|---|
| Indexgröße | 73 262 Frames, 13,6 MB | 2 923 Frames, 4,6 MB | wie A | wie A |
| Frame-TPR 31 / 47 | 0,633 / 0,652 | 0,269 / 0,338 | 0,226 / 0,307 | 0,245 / 0,325 |
| FPR cross 31 / 47 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Clip-Recall, min_share 0,1 (31 / 47) | 0,660 / 0,674 | 0,490 / 0,531 | 0,589 / 0,660 | 0,530 / 0,606 |
| Clip-Recall, min_share 0,3 (31 / 47) | 0,648 / 0,662 | 0,392 / 0,456 | 0,338 / 0,469 | 0,379 / 0,520 |
| Clip-FPR (beide min_share) | 0 | 0 | 0 | 0 |
| Align-Recall gesamt (31) | 0,6285 | 0,280 | 0,566 | 0,359 |
| Align-Recall `copy` (31) | 0,984 | 0,469 | 0,891 | 0,594 |
| Startfehler med / p95 [s] (31, gesamt) | 0,03 / 0,20 | 0,14 / 0,70 | 0,07 / 0,60 | 0,10 / 0,60 |
| Segmente je Positiv (gesamt / `copy`) | 0,66 / 1,00 | 0,48 / 0,73 | 0,69 / 1,11 | 0,61 / 0,92 |
| falsche Segmente (3 480 Negative) | 0 | 0 | 0 | 0 |
| Hash-Zeit der Anfrage | 1x | 1x | 5x | 2x |

Hinweise: (1) Die Frame-TPR ist bei dichterer Anfrage nicht vergleichbar, weil die Zahl der Anfrage-Frames 5x wächst, aber nur
etwa jeder 5. Frame einen nahen Indexframe findet; maßgeblich sind Clip-Recall und Alignment. (2) Der Alignment-Recall bei
d <= 47 wurde nicht ausgewertet (der Eval wertet das Alignment nur bei 31 und den empfohlenen Schwellen aus). (3) Bei
`min_share` 0,3 ist B bei d <= 31 schlechter als A (0,338 gegen 0,392), weil der Anteil bezogen auf 5x mehr Anfrage-Frames
sinkt (nur ein Teil der Frames hat einen nahen Indexframe); bei 0,1 gewinnt B klar. (4) Clip-FPR und FPR cross sind
überall null, ein dünnerer Index erzeugt keine falschen Treffer. FPR same ist klein (A 4,1e-4, B 0,0011, D 0,0014 bei 31).

### 11.3 Phasenverlust direkt: Distanz zum besten Frame im Fenster +-0,6 s (64 `copy`-Clips, Qualität >= 50)

| Sicht | Median | p90 | Anteil <= 10 | Anteil <= 31 | n |
|---|---|---|---|---|---|
| (A) Anfrage-Frame -> bester Indexframe | 38 | 124 | 0,238 | 0,457 | 1 082 |
| (B) Anfrage-Frame -> bester Indexframe | 48 | 122 | 0,157 | 0,374 | 6 173 |
| (D) Anfrage-Frame -> bester Indexframe | 44 | 124 | 0,176 | 0,401 | 2 177 |
| (A) Indexframe -> bester Anfrage-Frame | 36 | 124 | 0,248 | 0,462 | 1 027 |
| (B) Indexframe -> bester Anfrage-Frame | **10** | 42 | 0,511 | **0,828** | 1 091 |
| (D) Indexframe -> bester Anfrage-Frame | 24 | 78 | 0,313 | 0,586 | 1 062 |

Zum Vergleich Abschnitt 9.1 (Index jeder Frame): Median 2, p90 6, alle <= 10. Die Hypothese ist bestätigt: Bei 1 s
Abstand liegt ein Frame bis 0,5 s neben dem nächsten Indexframe, der Median der besten Distanz ist 36-38 (also oberhalb der
Schwelle 31), nur 46 % der Frames liegen bei <= 31. Die erste Sicht (je Anfrage-Frame) ist für dichte Anfragen nicht
aussagekräftig, weil 4 von 5 Anfrage-Frames zwischen den Indexframes liegen; die Suche arbeitet aber aus Sicht der
Indexframes, die gemeinsam mit einem zeitnahen Anfrage-Frame getroffen werden müssen. Dort bringt 0,2 s den Median von
36 auf 10 (p90 124 -> 42), 0,5 s auf 24. Dass auch bei 0,2 s nicht alle <= 31 sind (83 %), liegt am Restversatz bis 0,1 s
sowie an Bewegung im Bild.

### 11.4 Fazit und Empfehlung (nur Vorschlag, Defaults unverändert)

* **Index 1 s mit Anfrage 1 s verliert viel**: Align-Recall der erkennbaren Kopien 0,47 statt 0,98 (Index jeder Frame),
  Clip-Recall (0,1) 0,49 statt 0,66, Startfehler p95 0,70 s statt 0,20 s. Dafür ist der Index 16x kleiner. Falsche Treffer
  gibt es nicht (FPR 0), der Verlust ist reiner Recall-Verlust; der Betrieb bleibt "sicher, aber blind für jeden zweiten Clip".
* **Anfrage dichter als Index hilft deutlich**: Anfrage 0,2 s hebt Align-Recall `copy` auf 0,89 (gesamt 0,566 gegen 0,628 beim
  Index jeder Frame), Clip-Recall (0,1; d <= 47) auf 0,660 (Index jeder Frame: 0,674). Anfrage 0,5 s bringt nur 0,59 / 0,606,
  also etwa die Hälfte des Gewinns bei 2x Hash-Zeit. Kosten: Hash-Zeit der Anfrage 5x (hier 20 min CPU-Wandzeit für den Korpus
  mit 6 Threads) und etwas mehr Segmentzerfall (Segmente je `copy`-Positiv 1,11).
* **Schwelle**: Bei 1 s Index ist d <= 47 besser als 31 (Clip-Recall +4 bis +7 Punkte bei B, FPR weiter null); Abschnitt 9.7
  hatte 31 oder 47 offen gelassen, die neue Messung spricht für 47, sofern der Index mit jedem Frame nicht größer wird
  (dort steigt die FPR cross erst ab 56). Auch für B bleibt FPR cross bei 47 null (109 000 Frames gegen 2 923).
* **Empfehlung**: Wer einen 1-s-Index betreibt (Standard), sollte die Anfrage dichter hashen (0,2 s, wenn die Hash-Zeit es
  zulässt, sonst 0,5 s) und d <= 47 nutzen; als Standard für die Anfrage ist das wegen der 5x Hash-Zeit eine Entscheidung nach
  Kosten, nicht zwingend. Alternativ ein dichterer Index (0,2 s: Restversatz bis 0,1 s, siehe 9.1, TPR 0,52-0,59; nicht neu gemessen) oder jeder Frame: größte Trefferquote, 16x Index, aber die Hash-Zeit fällt einmal beim Bau an, nicht je Anfrage.
  Eine Kombination "Index 1 s, Anfrage 0,2 s" liegt in Trefferquote nahe am Index jeder Frame und ist die
  speicherärmste Variante; sie ist nicht gemessen für die FPR bei großen Indizes.
* Ein `--query-seconds`-Schalter (getrennt von `--seconds-per-hash` des Index) würde das bequem machen; hier nicht
  umgesetzt (der Eval nutzt `--seconds-per-hash` für die Anfrage-Clips, der Index trägt sein eigenes Raster).

### 11.5 Vorbehalte

* Nur 4 Filme, 3 animiert, nur Kinomaterial; nur Qualität 50 und Merge aus. Die Clip-Starts liegen auf einem 0,1-s-Raster,
  für 1-s-Indexframes bei Film-Zeit 0, 1, 2 ist damit die Phase der Clips gleichmäßig verteilt; andere Rasteranordnung (z. B.
  Szenenwechsel als Index-Frames) wurde nicht untersucht.
* Die Frame-Ebene (11.2) ist bei dichter Anfrage nicht mit A vergleichbar; Wilson-Intervalle sind zu eng (Frames desselben Clips).
* Bei B und D unterscheidet sich der Anteil `min_share` (Bruchteil der Anfrage-Frames mit Treffer); die Werte bei 0,3 sind
  daher kein Qualitätsmaß für die Dichte. Alignment d <= 47 ungemessen.
* Der Verlust im 1-s-Fall ist teilweise Phase (Bewegung innerhalb 0,5 s), teilweise Sinn der Sache: Clips unter 3 s sind
  mit 1 s Abstand ohnehin kaum auffindbar (min_matches 3).
* Zeiten: Wandzeit mit 6 Threads, kein sauberer Benchmark (zeitgleich lief ein fremder Cargo-Build).

### 11.6 Reproduktion

```
B=$CARGO_TARGET_DIR/release/oxiframe; C=testdata/corpus
$B --seconds-per-hash 1.0 index build $C/films-1s-aus.idx --min-quality 0 testdata/blender/*.{mp4,mov,mkv}   # Filme wie in films.tsv
$B --seconds-per-hash 1.0 eval --corpus $C --pdq-index $C/films-1s-aus.idx --out $C/eval-1s-A --align-grid        # (A)
for n in q02:0.2 q05:0.5; do d=testdata/corpus-${n%%:*}; mkdir -p $d/pdq
  for f in manifest.tsv holdouts.tsv films.tsv; do ln -sf ../corpus/$f $d/$f; done; ln -sfn ../corpus/clips $d/clips; done
$B --seconds-per-hash 0.2 eval --corpus testdata/corpus-q02 --pdq-index $C/films-1s-aus.idx --out $C/eval-1s-B --align-grid   # (B)
$B --seconds-per-hash 0.5 eval --corpus testdata/corpus-q05 --pdq-index $C/films-1s-aus.idx --out $C/eval-1s-D --align-grid   # (D)
cargo run --release --example phase_window -- testdata/corpus-q02 $C/films-1s-aus.idx <64 copy-Clips aus manifest.tsv>
```

`scripts/run-eval.sh --index-seconds 1.0` baut den Index unter `films-aus.idx` (Namenskollision mit dem 0,2-s-Index, deshalb hier
der direkte Aufruf). Die Filmpfade (`testdata/blender/...`) stehen in `films.tsv`.

## 12. Schalter `--query-seconds-per-hash`

Folge aus Abschnitt 11: Der globale Schalter `--query-seconds-per-hash <s>` tastet nur das Anfragevideo ab (`compare` und `embed-compare`: erstes Video,
`index query` und `embed-index query`); Standard ist der Wert von `--seconds-per-hash`. Beispiel für einen 1-s-Index: `oxiframe --query-seconds-per-hash 0.2
index query db.idx clip.mp4 --align`. Nicht betroffen sind `index build` und `embed-index build` (der Index trägt sein Raster). Test: `tests/query_sampling.rs`.
`max_gap`: Das Alignment-Raster der dichten Anfrage (`eval-1s-B`, Abschnitt 11) zeigt weiterhin die Standardkonfiguration
(Toleranz 2, `max_gap` 5, `min_matches` 3: Recall 0,566) als beste oder gleichwertige Wahl; `min_matches` 2 bringt +0,001, 5 bringt −0,010.
