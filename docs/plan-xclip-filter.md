# Plan: X-CLIP als zweiter Filter hinter der SigLIP-Suche (Kaskade gegen `samefilm`)

Stand 2026-12-23. Der Plan (2026-12-22) enthielt keinen Code und keine Messung; **Stufe 0 ist ausgeführt, Ergebnis und Entscheidung in Abschnitt 13: Plan beenden.** Nichts am Hauptprogramm geändert. Grundlage sind die Studie
[plan-video-embeddings.md](plan-video-embeddings.md) (Abschnitt 8 und Abschnitt 10, Stufen A bis D und „Stufe D, Nachmessung“),
[kalibrierung.md](kalibrierung.md) (Abschnitte 3 und 12), [technik.md](technik.md) (Abschnitte 6, 8 und 12) und
[anwenden.md](anwenden.md) sowie die Rohdaten der Stufe D außerhalb des Repos unter `/work/xclip-stufe-d/`.

**Kennzeichnung.** **[gemessen]**: Zahl aus einer früheren Messung, mit Fundstelle. **[gelesen]**: aus Quelltext oder Doku
abgelesen. **[geschätzt]**: eigene Schätzung oder Folgerung ohne Messung. **[Festlegung]**: Entscheidung dieses Plans, die vor
der Messung feststeht (damit die Auswertung nicht nachträglich an die Daten angepasst wird). Jede Zahl ohne Kennzeichnung ist ein Fehler
des Plans.

## Inhalt

1. [Ausgangslage](#1-ausgangslage)
2. [Fragestellung und Hypothesen](#2-fragestellung-und-hypothesen)
3. [Entwurf der Kaskade](#3-entwurf-der-kaskade)
4. [Stufe 0: Offline-Auswertung auf vorhandenen Vektoren](#4-stufe-0-offline-auswertung-auf-vorhandenen-vektoren)
5. [Stufe 1: Prototyp mit zweitem Index](#5-stufe-1-prototyp-mit-zweitem-index)
6. [Stufe 2: mehr Material und Entscheidung](#6-stufe-2-mehr-material-und-entscheidung)
7. [Risiken](#7-risiken)
8. [Aufwand und Abbruchkriterien im Überblick](#8-aufwand-und-abbruchkriterien-im-überblick)
9. [Testplan](#9-testplan)
10. [Datenschutz und Privates](#10-datenschutz-und-privates)
11. [Offene Fragen an den Nutzer](#11-offene-fragen-an-den-nutzer)
12. [Was gelesen und was nur angenommen ist](#12-was-gelesen-und-was-nur-angenommen-ist)
13. [Stufe 0: Ergebnis](#13-stufe-0-ergebnis)

## 1. Ausgangslage

SigLIP je Frame findet Kopien gut, meldet aber oft „gleicher Film, andere Szene“ (`samefilm`): andere Szenen desselben Films sind
semantisch ähnlich ([kalibrierung.md](kalibrierung.md) Abschnitt 3: FPR same 0,203 bei 0,90 auf Frame-Ebene, 15 % der
`samefilm`-Paare auf Clip-Ebene bei 0,90 / `min_share` 0,1, 4 Filme) **[gemessen]**. X-CLIP B/32 mit Segmenten (L, H) = (8, 4)
und gestauchten 224er-Frames meldet `samefilm` deutlich seltener, ist aber allein als Ersatz zu schwach (Ortung, `crop20`, kurze
Clips). Die Idee dieses Plans: X-CLIP **nicht** als eigene Suche, sondern nur als Gegenprüfung der Treffer, die SigLIP schon gefunden hat.

**Befunde, auf denen der Plan aufbaut** (alle [gemessen], Stufe D bzw. Nachmessung, [plan-video-embeddings.md](plan-video-embeddings.md)
Abschnitt 10; Stufe 50, Regel Median; Clip-Ebene mit `min_share` 0,1):

| Größe | SigLIP je Frame | X-CLIP gestaucht (8, 4) | Menge |
|---|---|---|---|
| Ziel A (FPR cross <= 1e-3, Frame/Segment) | 0,870 | 0,875 | 202 Clips |
| `samefilm` bei Ziel A | 0,250 | 0,083 | 202 |
| `samefilm` bei Clip-Recall >= 0,96 (Schwelle) | 0,176 (0,910) | 0,056 (0,880; nur Clips mit Segment) | 202 |
| Ziel A / TPR bei Ziel A | 0,895 / 0,824 | 0,875 / 0,804 | 138 (Nachmessung) |
| `samefilm` bei Ziel A | 0,241 | 0,083 | 138 |
| `samefilm` bei Recall >= 0,96 (Schwelle) | 0,176 (0,910) | 0,056 (0,885) | 138 |
| Clip-Recall bei Ziel A (alle / nur mit Segment) | 0,979 / 0,979 | 0,719 / 0,986 | 138 |
| TPR `crop20` bei Ziel A | 0,846 | 0,583 | 138 |
| Alignment-Recall (Standard 3/5/3, Ziel A) | 0,869 | 0,125 | 202 |
| falsche Alignment-Segmente auf `samefilm` (108 Paare) | 24 | 0 | 202 |
| CPU-s je s Film, 1 Thread, nur Modell | 0,632 | 0,290 | Stufe D, `bench` |
| Indexbytes je s Film (int8) | 784 | 132 | Formel, Stufe C/D |

Weitere Befunde, die den Entwurf bestimmen:

- **Stichprobe** [gelesen]: 202 Clips = 160 Positive (16 Basisclips mal 10 Varianten), 36 `samefilm`-Clips (12 Hold-out-Fenster
  à 20 s, je Variante `copy`, `crf28`, `hflip`), 6 `synthetic`; 3 Filme (Big Buck Bunny, Sintel, Tears of Steel; zwei animiert).
  `samefilm` zählt 108 Clip/Film-Paare (36 Clips mal 3 Filme), Negative für FPR cross auf Clip-Ebene sind 338 Paare
  ([plan-video-embeddings.md](plan-video-embeddings.md) Stufe D, Unterabschnitte 1 und 2). 0,176 sind 19 Paare, 0,056 sind 6 Paare.
- **Kurze Clips** [gemessen]: 4 der 16 Basisclips sind 6 s lang und haben bei L = 8 kein Segment (in der 138er-Teilmenge 24 der 138
  Clips). Alle 36 `samefilm`-Clips sind 20 s lang [gelesen, `manifest.tsv`] und haben Segmente. Folge: Auf diesem Korpus kann man
  **nicht** messen, wie die Kaskade bei kurzen `samefilm`-Clips wirkt (Abschnitt 3.6).
- **SigLIP-Bestwert ohne X-CLIP** [gemessen, `eval/summary.md`, Reihe `siglip_frame_q50`, 202 Clips]: bei Schwelle 0,870 und
  `min_share` 0,5 Clip-Recall 0,975 und `samefilm` 0,111; bei `min_share` 0,3 Recall 0,988 und `samefilm` 0,194. **SigLIP
  allein kommt also mit einem größeren `min_share` schon unter 0,176.** Die Kaskade muss sich am besten SigLIP-Betriebspunkt messen,
  nicht nur am Standardpunkt `min_share` 0,1 (Abschnitt 4.4).
- **Ortung** [gemessen]: SigLIP-Alignment Startfehler Median 0,24 bis 0,30 s, p95 1,1 bis 1,2 s ([kalibrierung.md](kalibrierung.md)
  Abschnitt 3, 4 Filme); auf der 202er-Menge Median 0,4 s, p95 11,1 s bei Ziel A und Standardkonfiguration (`eval/summary.md`).
- **Phase** [gemessen, Stufe C]: der kleinste Kosinus einer exakten X-CLIP-Kopie bei Versatz bis H/2 lag für gestaucht zwischen
  0,953 und 0,991 (alle L, H, nur synthetische Testclips).
- **Bildgleichheit der Frames** [gelesen, `examples/stufe_d.rs`]: X-CLIP gestaucht und SigLIP nutzen dieselben 224×224-Bilder aus
  der Videokette (`Sampling::downsample`); bei (8, 4) liegen die 8 Frames eines Segments bei Anfang + i·1 s, also auf dem
  1-s-Raster von SigLIP (beide wählen den nächsten Frame). Dass in Stufe D genau dieselben Frames gewählt wurden, ist **nicht geprüft**.
- **Index** [gelesen, `src/embindex.rs`, Stufe C]: `OXIEMB01` nimmt jede Dimension 1 bis 65 536 und eine eigene `model_id`; ein
  X-CLIP-Index mit 512 Dimensionen geht ohne Formatänderung. `check_model` lehnt eine fremde `model_id` ab.

## 2. Fragestellung und Hypothesen

**Frage:** Senkt eine Gegenprüfung der SigLIP-Treffer durch X-CLIP (8, 4) gestaucht die `samefilm`-Fehltreffer so stark, dass sich
ein zweites Modell (786 414 772 Byte Gewichte [gemessen, Stufe A]) und ein zweiter Index lohnen, ohne Kopien-Recall zu verlieren?

| # | Hypothese | Prüfgröße | gilt als bestätigt, wenn [Festlegung] |
|---|---|---|---|
| H-A | Kaskade (SigLIP-Treffer, dann X-CLIP-Gegenprüfung) senkt `samefilm` bei gleichem Recall | `samefilm` auf Clip-Ebene bei Clip-Recall >= 0,96 (alle Positiven), außerhalb der Anpassungsfalte (LOFO) | höchstens die Hälfte des besten SigLIP-Betriebspunkts ohne X-CLIP (Abschnitt 4.4) **und** Recall-Verlust gegen SigLIP bei gleicher SigLIP-Schwelle höchstens 0,02 |
| H-A' | Ortung hilft: X-CLIP am von SigLIP gelieferten Versatz trennt besser als X-CLIP „irgendwo im Film“ | wie H-A, Variante G1 gegen G0 (Abschnitt 3.4) | G1 bei gleichem Recall mindestens 3 `samefilm`-Paare weniger als G0, in mindestens 2 von 3 Falten |
| H-B | Eine Kombination der Scores (Minimum, Produkt, logistische Regel) ist besser als der reine Filter | wie H-A | mindestens 3 `samefilm`-Paare weniger als der Filter bei gleichem Recall, in mindestens 2 von 3 Falten, und FPR cross Clip nicht höher; sonst gilt der einfachere Filter |
| H-C | Die `crop`-Schwäche von X-CLIP kostet Recall der Kaskade | Clip-Recall `crop20` und `crop10` der Kaskade gegen SigLIP allein | bestätigt (also schädlich), wenn `crop20` mehr als 2 der 16 Basisclips verliert |
| H-D | Clips ohne X-CLIP-Segment schaden nicht, wenn die Kaskade sie durchlässt | Recall der 6-s-Clips; `samefilm` kurzer Clips | Recall der 6-s-Clips gleich SigLIP allein (folgt aus der Regel); der `samefilm`-Teil ist auf diesem Korpus **nicht prüfbar** (Abschnitt 3.6) |

Warum die Kaskade besser abschneiden könnte als X-CLIP allein [geschätzt, Begründung, nicht gemessen]: (1) X-CLIP muss in der Kaskade
keine fremden Filme ausschließen; das leistet SigLIP. Seine Schwelle kann deshalb unter dem eigenen Ziel A (0,875) liegen, was Recall
zurückbringt. (2) Die Kaskade lässt nur weg, nie hinzu: Wenn eine Regel (Abschnitt 3.4) nur Treffer streicht, ist ihre FPR cross
höchstens die von SigLIP allein und ihre `samefilm`-Rate höchstens die von SigLIP. (3) Die Ortung kommt von SigLIP (Recall 0,869), nicht
von X-CLIP (0,125).

Warum es scheitern kann [geschätzt]: Wie stark sich die 19 `samefilm`-Paare von SigLIP und die 6 von X-CLIP überdecken, ist **unbekannt**.
Eine UND-Verknüpfung der beiden Einzelpunkte bei Recall >= 0,96 hätte höchstens 6 Paare (0,056), verlöre aber jeden Positiven, den X-CLIP
verfehlt; X-CLIP erreicht dort nur 0,965 der Clips mit Segment, und `crop20` ist schwach. Ob eine niedrigere X-CLIP-Schwelle den Recall
zurückholt, ohne die `samefilm`-Paare zurückzuholen, ist genau die Frage der Stufe 0.

## 3. Entwurf der Kaskade

### 3.1 Eingaben und Ausgaben

- **Eingaben:** Anfragevideo; SigLIP-Index (`OXIEMB01`, dim 768, wie heute); X-CLIP-Segmentindex (`OXIEMB01`, dim 512, `model_id` von
  X-CLIP, Segmentanfang als Sekunden, Abtastabstand H je Video) über **dieselben Videos mit denselben Namen**; beide Modelle; Parameter
  `threshold` und `min_share` (SigLIP), `x_threshold`, Toleranz `tau`, Verhalten bei Enthaltung (Abschnitt 3.6).
- **Ausgaben:** wie `embed-index query` heute (Video, Anteile, mit `--align` Abschnitte mit Versatz), dazu je Video ein Prüfvermerk:
  `bestätigt` (X-CLIP-Score, Zahl der geprüften Segmente), `abgelehnt` (Score) oder `enthalten` (Grund: Anfrage zu kurz, kein
  Segment mit Qualität, kein Indexsegment am Versatz, X-CLIP-Index ohne dieses Video). Im Versuch wird nichts entfernt, ohne es im
  Bericht zu zeigen.

### 3.2 Ablauf

1. SigLIP-Suche unverändert (`EmbIndex::query_video` bzw. `query_video_aligned`, [technik.md](technik.md) Abschnitt 8): Kandidaten
   = Videos mit Anteil >= `min_share` bei `threshold`.
2. Nur für die Kandidaten: X-CLIP-Segmente der Anfrage (L = 8, H = 4, ab Zeit 0; Qualitätsregel wie Stufe D: mindestens 5 von 8 Frames
   mit PDQ-Qualität >= 50). Die Anfrage-Segmente entstehen aus denselben dekodierten 224er-Frames wie die SigLIP-Frames (ein Dekodiervorgang).
3. Je Kandidat ein X-CLIP-Score X (Abschnitt 3.4), dann Entscheidung bestätigt / abgelehnt / enthalten.
4. Ausgabe der Kandidaten mit Vermerk; im Filtermodus nur `bestätigt` und `enthalten` (bei Regel A1).

X-CLIP stimmt also nur über Treffer ab, die SigLIP schon gefunden hat; ohne SigLIP-Treffer wird X-CLIP gar nicht gerechnet
(für die Anfrage) bzw. nicht befragt (im Index).

### 3.3 Übergabe des Versatzes von SigLIP an die X-CLIP-Segmente

Je Kandidat liegen die SigLIP-Trefferpaare (Anfragezeit q, Zielzeit t) vor ([gelesen]: `run_query` sammelt sie bei `collect_pairs`,
`query_video_aligned` gibt Abschnitte mit `offset`, `speed`, Anfrage- und Zielbereich zurück). Versatzquelle in fester Reihenfolge
[Festlegung]:

1. **Alignment-Abschnitte** (Standardkonfiguration 3/5/3): je Abschnitt j die Abbildung `Ziel(q) = query_start + offset + speed·(q − query_start)`
   ([technik.md](technik.md) Abschnitt 6).
2. **Sonst Mehrheitsversatz** der Trefferpaare: d = t − q, Klassen der Breite H/2 = 2 s, Klasse mit den meisten Paaren, d = Median der
   Paare dieser Klasse; Gleichstand: kleinere |d|, dann kleineres d (deterministisch).
3. **Sonst** (keine Paare, z. B. nur `target_in_query`-Anteil): keine Ortung, Variante G0 (Abschnitt 3.4).

Für jedes Anfrage-Segment k mit Anfang s_k, das (bei Quelle 1) im Anfragebereich eines Abschnitts liegt oder ihn um mindestens L/2
überlappt, ist der erwartete Zielanfang e_k = Ziel(s_k). Kandidaten im Index sind die Segmente des Videos mit |Anfang − e_k| <= tau.
**tau = H/2 = 2 s** ist der Hauptwert [Festlegung]: Anfrage- und Indexraster liegen nicht phasengleich, der Fehler ist höchstens H/2;
der SigLIP-Versatzfehler (Median 0,24 bis 0,4 s [gemessen]) kommt hinzu, deshalb tau = H = 4 s als Gegenprobe. Ein Abschnitt mit
`speed` ungleich 1 (PAL) wird wie oben abgebildet; die 8 Frames eines Indexsegments laufen dann leicht schneller als die der Anfrage
(Tempo 1,0427 auf 8 s rund 0,34 s [geschätzt, Rechnung]), Stufe C/D zeigen für `pal` keinen Verlust (TPR 1,000 bei (8, 4) [gemessen]).

Nicht Teil von Stufe 0, aber in Stufe 1 möglich: **phasengleiche Anfrage-Segmente**, also Anfangszeiten s_k = k·H − d, sodass e_k genau
auf einem Indexanfang liegt. Das braucht X-CLIP-Rechnung der Anfrage nach der SigLIP-Suche (keine vorhandenen Vektoren) und ist in Stufe 0
nicht messbar.

### 3.4 Entscheidungsregel und Varianten

Je Kandidat (Clip c, Video f):

- **x_k** = größter Kosinus des Anfrage-Segments k zu den Indexsegmenten von f innerhalb tau um e_k (keine: kein Wert).
- **G1 (Hauptvariante, geortet):** X = max_k x_k. Begründung [Festlegung]: Die Einzelmessung von X-CLIP zählte bei `min_share` 0,1 und
  höchstens 2 bis 6 Segmenten je Clip schon ein getroffenes Segment; das Maximum entspricht dieser gemessenen Regel. Median über k nur
  als Gegenprobe.
- **G0 (ohne Ortung):** X = größter Kosinus irgendeines Anfrage-Segments zu irgendeinem Indexsegment von f, also der Paarscore, den die
  Einzelauswertung von X-CLIP schon verwendet. G0 braucht keinen Versatz und ist die Vergleichsbasis für H-A'.
- **Regel F (Filter):** bestätigt, wenn X >= `x_threshold`; abgelehnt, wenn X < `x_threshold`; enthalten, wenn X fehlt.
- **Kombinationen (H-B), nur in Stufe 0, alle mit LOFO angepasst:** (a) Minimum der beiden rangnormierten Scores (Normierung: Anteil der
  Fremdpaare der Trainingsfalten unter dem Score); (b) Produkt S·X; (c) logistische Regel `sigmoid(w0 + w1·S + w2·X)` mit fester
  L2-Strafe, gelöst mit IRLS in Rust mit fester Iterationszahl (deterministisch). S ist der SigLIP-Paarscore: der größere der beiden
  Anteile bei der SigLIP-Schwelle; Gegenprobe: das 90-%-Quantil der besten Frame-Scores der Anfrage. (a) und (b) sind monoton und
  werden nur auf SigLIP-Kandidaten angewendet (streichen nur); (c) wird ebenfalls nur auf Kandidaten angewendet, damit FPR cross nicht
  steigen kann; Kombinationen, die zusätzliche Treffer erzeugen würden, sind ausgeschlossen [Festlegung].

### 3.5 Schwellen kalibrieren (Ziel A, LOFO)

- **SigLIP-Stufe:** unverändert wie im Eval: Ziel A (FPR cross <= 1e-3 auf Frame-Ebene) und der Betriebspunkt „strengste Schwelle mit
  Clip-Recall >= 0,96“. Weil die Kaskade nur streicht, gilt Ziel A für die Kaskade, sobald es für SigLIP gilt [geschätzt, folgt aus der Regel;
  in Stufe 0 trotzdem nachgerechnet].
- **X-CLIP-Stufe:** `x_threshold` im Raster 0,500 bis 0,995 in 0,005 (wie Stufe D). Wahl in den Trainingsfalten [Festlegung]: die
  **größte** Schwelle, bei der der Clip-Recall der Kaskade in den Trainingsfalten um höchstens **0,01** unter SigLIP allein (gleiche
  SigLIP-Schwelle) liegt; die halbe Toleranz des Abbruchkriteriums ist Sicherheitsabstand für die Testfalte.
- **LOFO:** drei Falten nach Film. Zu einer Falte gehören alle Clips aus diesem Film (Positive und `samefilm`, also 4 Fenster); die 6
  `synthetic`-Clips sind in jeder Falte nur Negative für FPR cross und gehen nicht in die Anpassung ein. Varianten desselben Basisclips
  bzw. Fensters werden nie getrennt. Berichtet wird das Ergebnis außerhalb der Falte (je Falte und zusammengezählt), daneben das
  Ergebnis mit Anpassung auf allen Daten; der Abstand der beiden zeigt die Überanpassung.
- **Zweite Prüfung, gröber:** Leave-one-window-out für `samefilm` (12 Falten, je ein Fenster mit 3 Varianten) nur für die Frage, ob
  das Ergebnis an einzelnen Fenstern hängt (Abschnitt 4.5).

### 3.6 Fehlendes Segment, fehlendes Modell

**Enthaltung** (X fehlt) tritt auf bei: Anfrage kürzer als L + Toleranz (bei L = 8 alle 6-s-Clips); alle Anfrage-Segmente unter der
Qualitätsregel; kein Indexsegment innerhalb tau (Ränder des Zielvideos, Segment ragt über das Ende); Video fehlt im X-CLIP-Index.

| Regel | Verhalten | Folge |
|---|---|---|
| **A1 (Hauptregel)** | durchlassen, nur SigLIP entscheidet | Recall der kurzen Clips wie heute; `samefilm` kurzer Clips wie heute (keine Verbesserung, aber keine Verschlechterung) |
| A2 | verwerfen | jeder kurze Positive geht verloren: bei L = 8 4 von 16 Basisclips, Recall höchstens 0,75 [gemessen: 0,694 bis 0,719 über alle Clips bei X-CLIP allein]; nur als Gegenprobe |
| A3 | SigLIP strenger: durchlassen nur, wenn der Anteil >= 0,3 ist (statt 0,1) | billiger Ersatzfilter; Wirkung auf `samefilm` auf diesem Korpus nicht messbar, weil alle `samefilm`-Clips Segmente haben |
| A4 (nur erkundend) | Rückfall auf (4, 2)-Segmente für Anfragen von 4 bis 8 s | braucht einen zweiten X-CLIP-Index (264 statt 132 Byte/s, [gemessen, Formel]); die Vektoren (4, 2) liegen in `vec/` vor; (4, 2) allein war nach dem Plan zu verwerfen |

**Grenze der Messung** [gelesen]: Weil alle 36 `samefilm`-Clips 20 s lang sind, misst Stufe 0 den Nutzen der Kaskade nur für Anfragen
ab 8 s. Für kürzere Anfragen sagt sie nichts über `samefilm`; das muss Stufe 2 mit kurzen `samefilm`-Clips nachholen.

**Fehlendes Modell oder fehlender X-CLIP-Index:** Ohne ausdrückliche Kaskaden-Option ändert sich nichts (Standardverhalten unverändert).
Ist die Option gesetzt und fehlt Modell oder Index, ist das ein **Fehler** (Exit-Code wie bei anderen Ladefehlern), kein stilles Zurückfallen
auf SigLIP allein [Festlegung]; sonst sähe der Nutzer ungefilterte Treffer, ohne es zu wissen.

### 3.7 Fehlerverhalten

- Falsche `model_id` des X-CLIP-Index: Fehler (`check_model`, vorhanden [gelesen]).
- Videoliste der beiden Indizes passt nicht (Name fehlt, andere Dauer, anderer Abtastabstand als H): Fehler beim Laden, mit Liste der
  Abweichungen; einzelne fehlende Videos nur mit ausdrücklicher Erlaubnis als `enthalten` [Festlegung].
- Dimension ungleich 512 oder Segmentlänge im Index nicht L: Fehler. Die Segmentlänge steht nicht im Format `OXIEMB01`; sie muss in Stufe 1
  in einer Begleitdatei oder im Videonamen-Schema festgehalten werden (offen, Abschnitt 5.2), **ohne** das Format zu ändern.
- Nicht endliche Scores (NaN): Fehler, kein Durchlassen.
- Die Kaskade darf keine Treffer hinzufügen; ein Test prüft, dass die Menge der Ausgaben immer eine Teilmenge der SigLIP-Ausgaben ist.

## 4. Stufe 0: Offline-Auswertung auf vorhandenen Vektoren

**Ausgeführt am 2026-12-23, Ergebnis in [Abschnitt 13](#13-stufe-0-ergebnis).**

Ziel: Für wenige Stunden Arbeit klären, ob H-A auf den vorhandenen Daten trägt. **Keine neue Modellrechnung.**

### 4.1 Daten

- **Vektoren** [gelesen, gezählt]: `/work/xclip-stufe-d/vec/` mit 205 `*.sig.bin` (202 Clips plus 3 Filme; SigLIP je Frame im 1-s-Raster
  und B0) und 205 `*.xcl.bin` (X-CLIP gestaucht, (4, 2) und (8, 4)), dazu 40 Ablehnungsmarker `*.fail` der 20 ausgeschlossenen
  Sintel-Clips. Format: Folge von Datensätzen `kind, L, H, start, times[], vec[]` in f32 (`encode`/`decode_recs` in `examples/stufe_d.rs`).
  Die Vektoren liegen als f32 vor; int8 wird mit `quant::quantise_i8` nachgebildet (Gegenprobe, Abschnitt 4.3).
- **PDQ-Qualitäten:** `/work/xclip-stufe-d/eval/pdq/` (202 Clips) und der Filmindex `testdata/corpus/films-all-aus.idx` des Korpus
  (liegt im Arbeitsordner `/work/oxiframe`, nicht in diesem Checkout) [gelesen].
- **Mengen:** 202er-Menge ist die **Hauptmenge** (16 Basisclips je Kategorie); die 138er-Teilmenge (`nachmessung/subset.txt`) dient nur
  dem Abgleich mit den veröffentlichten Zahlen der Nachmessung [Festlegung].

### 4.2 Umsetzung

Ein neuer Unterbefehl im Versuchsprogramm, z. B. `stufe_d kaskade <korpus> <vec> <pdq-filmindex.idx> <ausgabe>` in
`crates/oxiframe-xclip/examples/stufe_d.rs` (oder ein eigenes Beispiel, das die Lese- und Qualitätsfunktionen teilt). Hauptprogramm,
`src/eval.rs`, `OXIEMB01` und `Cargo.lock` bleiben unverändert. Die Auswertung rechnet je Clip und Film die vollen Scorelisten (SigLIP-
Frames, X-CLIP-Segmente) einmal aus und zählt alle Schwellen daraus nach, wie Stufe D.

**Vor jeder Kaskadenzahl: Reproduktionsprüfung** [Festlegung]. Die Einzelreihen müssen die veröffentlichten Werte genau treffen:
SigLIP 202 Ziel A 0,870, `samefilm` 0,250, Recall-0,96-Punkt 0,910 / 0,176; X-CLIP (8, 4) Ziel A 0,875, `samefilm` 0,083, 0,880 / 0,056;
auf 138: SigLIP 0,895 / 0,241, X-CLIP 0,875 / 0,083, beide 0,910 / 0,176 bzw. 0,885 / 0,056. Weicht ein Wert ab, wird zuerst die Ursache
geklärt; vorher wird nichts ausgewertet.

Zusätzlich wird geprüft, ob die 8 Framezeiten jedes (8, 4)-Segments mit Zeiten von SigLIP-Frames übereinstimmen (beide Zeitlisten stehen
in den `.bin`-Dateien). Das belegt oder widerlegt die Annahme „ein Dekodiervorgang reicht“ (Abschnitt 1).

### 4.3 Messgrößen

Alle auf Clip-Ebene mit Stufe 50, Regel Median; `min_share` der SigLIP-Stufe aus {0,05; 0,1; 0,2; 0,3; 0,5}:

1. **Clip-Recall** über alle 160 Positiven und über die Clips mit Segment, je Kategorie (besonders `crop20`, `crop10`, `hflip`, `combo_b`).
2. **`samefilm`-Rate** über 108 Paare, dazu die **Zahl der Fenster** (von 12) mit mindestens einem Treffer im eigenen Film.
3. **FPR cross** auf Clip-Ebene (338 Negative) mit Wilson-Grenze; auf Frame-Ebene nur für die SigLIP-Stufe.
4. **Enthaltungen** je Grund (Abschnitt 3.6) und je Kategorie.
5. **Ortung:** Anteil der Kandidaten mit Versatz aus Quelle 1, 2, 3 (Abschnitt 3.3); für Positive der Fehler des übergebenen Versatzes
   gegen die Wahrheit.
6. **Verteilung von X** für Positive, `samefilm` und Fremdpaare (Quantile 5/25/50/75/95 %), getrennt G0 und G1.
7. **int8-Gegenprobe:** dieselben Kennzahlen mit int8-quantisierten Vektoren beider Modelle; Abweichung berichten.
8. **Unsicherheit:** Cluster-Bootstrap über Basisclips und Fenster (2000 Ziehungen, fester Startwert, eigener Zufallsgenerator in Rust)
   für die Differenz `samefilm` Kaskade minus SigLIP; mit 12 Fenstern wird das Intervall breit sein und ist nur ein Hinweis.

### 4.4 Tabellen

Tabelle 1, Reproduktion (Einzelreihen gegen die veröffentlichten Werte, 202 und 138).

Tabelle 2, Hauptergebnis außerhalb der Falte, 202 Clips:

| Verfahren | SigLIP-Schwelle / `min_share` | `x_threshold` | Recall alle | Recall mit Segment | `crop20` | `samefilm` (Paare) | Fenster mit Treffer | FPR cross Clip [Wilson] | Enthaltungen |
|---|---|---|---|---|---|---|---|---|---|
| SigLIP allein, `min_share` 0,1 | | – | | | | | | | – |
| **SigLIP allein, bester Punkt über alle `min_share`** (Referenz R) | | – | | | | | | | – |
| X-CLIP (8, 4) allein | – | | | | | | | | |
| Kaskade G0, A1 | | | | | | | | | |
| Kaskade G1, A1, tau = H/2 (Hauptvariante) | | | | | | | | | |
| Kaskade G1, A1, tau = H | | | | | | | | | |
| Kaskade G1, A2 / A3 | | | | | | | | | |
| Kombination min / Produkt / logistisch | | | | | | | | | |

Die **Referenz R** ist der Punkt mit Clip-Recall >= 0,96 (alle Positiven) und kleinster `samefilm`-Rate über das ganze Raster aus SigLIP-
Schwelle und `min_share`, ebenfalls mit LOFO gewählt. Bekannt ist schon ein Punkt mit Anpassung auf allen Daten: 0,870 / 0,5 mit Recall 0,975 und
`samefilm` 0,111 [gemessen]. R ist damit höchstens in dieser Gegend; der Wert außerhalb der Falte steht noch aus.

Tabelle 3: je Falte (Film) dieselben Spalten für SigLIP allein, R und die Hauptvariante. Tabelle 4: Leave-one-window-out (Abschnitt 4.5).
Tabelle 5: Kategorien. Tabelle 6: Verteilung von X. Tabelle 7: 138er-Teilmenge, nur Hauptvariante und Referenzen (Abgleich).

### 4.5 Gegen Überanpassung (12 Fenster, 3 Filme)

- **Festgelegt vor der Messung** sind: Hauptvariante (G1, A1, tau = H/2, X = Maximum), Wahlregel der Schwelle (Abschnitt 3.5), Raster,
  Qualitätsregel, Abbruchkriterien. Nur die Hauptvariante entscheidet über den Abbruch; alle anderen Zeilen sind erkundend und können
  allein keine Fortsetzung begründen.
- Schwellen werden nie auf der Testfalte gewählt; berichtet wird zusammengezählt außerhalb der Falte.
- **Ein-Fenster-weg-Probe:** Das Ergebnis der Hauptvariante darf nicht kippen, wenn ein einzelnes Fenster (mit seinen 3 Varianten) entfernt
  wird. Hängt der Halbierungsbefund an einem oder zwei Fenstern, gilt H-A als nicht belegt.
- Der Unterschied muss in mindestens 2 der 3 Filmfalten in dieselbe Richtung gehen.
- Die 138er-Teilmenge ist **kein** unabhängiger Test (Teilmenge derselben Clips); sie prüft nur die Rechnung.

### 4.6 Abbruchkriterien Stufe 0

Plan beenden (Ergebnis dokumentieren, nichts weiter bauen), wenn eines gilt [Festlegung]:

1. Die Reproduktionsprüfung gelingt nicht und die Ursache lässt sich nicht in 1 Tag klären.
2. Hauptvariante außerhalb der Falte: `samefilm` bei Recall >= 0,96 **nicht mindestens halbiert gegenüber R** (bester SigLIP-Punkt ohne
   X-CLIP). Gegen den Standardpunkt `min_share` 0,1 (0,176) wird nur zusätzlich berichtet; er allein reicht nicht.
3. Recall-Verlust gegenüber SigLIP allein bei gleicher SigLIP-Schwelle **größer als 0,02** (mehr als 3 von 160 Positiven).
4. `crop20` verliert mehr als 2 der 16 Basisclips (H-C bestätigt im schädlichen Sinn).
5. Die Ein-Fenster-weg-Probe kippt das Ergebnis, oder weniger als 2 von 3 Filmfalten zeigen die Verbesserung.

Hinweis zur Auflösung [gemessen, gezählt]: 108 Paare; „halbiert“ gegen 0,176 heißt höchstens 9 Paare, gegen 0,111 (12 Paare) höchstens 6 Paare. Bei
so kleinen Zahlen ist auch ein bestandener Test nur ein Hinweis, kein Beleg (deshalb Stufe 2).

**Wenn Stufe 0 an Punkt 2 scheitert, weil R schon gut ist:** Dann ist das Ergebnis „SigLIP mit größerem `min_share` reicht“; die Empfehlung
geht an die Kalibrierung ([kalibrierung.md](kalibrierung.md) Abschnitt 5), nicht an X-CLIP.

## 5. Stufe 1: Prototyp mit zweitem Index

Nur wenn Stufe 0 trägt. Ziel: die Kaskade mit echten Indexdateien und echter Anfrage durchlaufen, Kosten messen, Gleichheit mit Stufe 0 zeigen.

### 5.1 Umfang

- Versuchscode nur in `crates/oxiframe-xclip` (Bibliotheksmodul für die reinen Funktionen: Versatzübergabe, Kandidatensegmente, Score,
  Entscheidung; Beispielprogramm für Aufbau und Anfrage). `oxiframe` bleibt dort Entwicklungsabhängigkeit, solange der Prototyp ein Beispiel
  ist; wird er Bibliothek, wird es eine normale Abhängigkeit (Pfad, schon im Lockfile [geschätzt]; Prüfung: `git diff --exit-code Cargo.lock`).
- **Hauptprogramm, `OXIEMB01`, CLI und Standardverhalten unverändert.**
- **WASM-Randbedingung (eigener Satz):** Der Prototyp darf den WASM-Pfad nicht verändern: Die Kaskade ist ausschließlich eine optionale, native Zusatzfunktion, `oxiframe-core`, `oxiframe-wasm` und `oxiframe-video-wasm` bekommen weder Code noch Abhängigkeiten, und alles bleibt im Crate `oxiframe-xclip` (nicht in `default-members`, X-CLIP und SigLIP laufen nicht in WASM). Prüfung: Clippy für `wasm32-unknown-unknown` (`oxiframe-wasm`, `oxiframe-video-wasm`) ohne Warnungen, WASM-Tests unverändert grün, `git diff` ohne Änderung unter `crates/oxiframe-core`, `crates/oxiframe-wasm`, `crates/oxiframe-video-wasm`.
- **Zweiter Index:** X-CLIP-Segmentindex neben dem SigLIP-Index, gleiche Videonamen und Reihenfolge, je Video Abtastabstand H = 4 s, Sekunden =
  Segmentanfang, int8. Segmentlänge L in einer Begleitdatei (z. B. `<index>.xclip.json` mit L, H, Modell-Summe) [Festlegung, offen ob
  Begleitdatei oder Namenskonvention].
- Aufbau aus einem Dekodiervorgang je Video: SigLIP-Frames im 1-s-Raster und daraus die (8, 4)-Segmente (sofern Stufe 0 die Framegleichheit
  bestätigt; sonst zwei Läufe).
- Optional (erkundend): phasengleiche Anfrage-Segmente (Abschnitt 3.3).

### 5.2 Kosten (zu messen)

| Größe | Ausgangswert | Kennzeichnung |
|---|---|---|
| Indexbytes je s Film zusätzlich | 132 (int8) zu 784 von SigLIP, also +17 % | [gemessen, Formel `index_bytes_per_second`; an echter Datei in Stufe C 110,2 bei 20 s Film, weil nur ganze Segmente zählen] |
| CPU je s Film beim Aufbau zusätzlich (nur Modell, 1 Thread) | 0,290 zu 0,632, also +46 % | [gemessen, Stufe D `bench`] |
| Dekodieren | 0 zusätzlich, wenn die Frames geteilt werden; sonst grob 0,35 CPU-s je s Film bei 1280×534 | [geschätzt, Stufe D „nicht isoliert gemessen“] |
| Anfrage: X-CLIP der Anfrage | rund 1,16 CPU-s je Segment (1 Thread), bei 20 s Anfrage 3 bis 4 Segmente | [gemessen je Segment; Segmentzahl geschätzt] |
| Anfrage: Vergleich | je Kandidat und Anfrage-Segment wenige Indexsegmente innerhalb tau, vernachlässigbar gegen den SigLIP-Scan | [geschätzt] |
| Modell laden | 786 MB zusätzlich zu SigLIP (813 MB) | [gemessen Dateigröße; Ladezeit nicht gemessen] |
| Speicher (RAM) der Anfrage mit beiden Modellen | nicht gemessen | offen |

Gemessen wird in Stufe 1: Wand- und CPU-Zeit für Aufbau und Anfrage (1 und 4 Threads), Indexgröße an echter Datei, Spitzen-RAM; alle auf den
3 Filmen und den 202 Clips; Last der Maschine wird mitgeschrieben (Stufe D hatte fremde Last).

### 5.3 Abbruchkriterien Stufe 1

- Die Ergebnisse des Prototyps auf den 202 Clips weichen von Stufe 0 ab (gleiche Vektoren f32: genau gleich; int8: Abweichung über der in Stufe 0
  berichteten int8-Gegenprobe) und die Ursache ist nicht behebbar.
- Zusätzliche Aufbau-CPU (Modell plus Dekodieren) mehr als das 1,0-Fache von SigLIP allein (also Verdopplung), oder Anfragezeit mehr als das
  Doppelte von SigLIP allein [Festlegung, angelehnt an Bedingung d in [plan-video-embeddings.md](plan-video-embeddings.md) Abschnitt 8].
- Bitgleichheit oder Determinismus (Abschnitt 9) nicht herstellbar.

## 6. Stufe 2: mehr Material und Entscheidung

### 6.1 Absicherung

Die Stichprobe der Stufen D und 0 (12 Fenster, 3 Filme, zwei animiert) trägt keine Entscheidung. Vorschlag [geschätzt, Umfang offen]:

- Mehr Filme, darunter mehr Realaufnahmen; Elephants Dream bleibt ausgeschlossen, solange die Videokette ihn ablehnt.
- Mehr `samefilm`-Fenster je Film (heute fest 4 à 20 s in `scripts/make-corpus.sh` [gelesen]) und **kurze** `samefilm`-Clips (6 s, 15 s), damit
  Regel A1 gegen A3 messbar wird; das braucht eine Änderung des Korpus-Skripts (Entwicklungswerkzeug mit ffmpeg nur für Testdaten).
- Ein neuer Korpus ist ein **unabhängiger Test**: Schwellen aus Stufe 0 werden unverändert übernommen und dort nur geprüft, nicht neu gewählt.
- Rechenzeit [geschätzt aus gemessenen Teilen]: je Filmsekunde 0,632 + 0,290 CPU-s Modell plus Dekodieren (grob 0,35 bei 1280×534),
  also rund 1,3 CPU-s; 10 Filme zu je 10 Minuten etwa 2 CPU-Stunden plus die Clips. Stufe D lag mit rund 6 CPU-Stunden deutlich über ihrem Budget
  [gemessen]; das Budget ist deshalb vorher mit dem Nutzer festzulegen.

### 6.2 Entscheidung

- **Integrieren**, wenn die Hauptvariante auf dem neuen Material die Bedingungen von Abschnitt 4.6 ohne neue Anpassung erfüllt und Stufe 1 die
  Kosten einhält: dann CLI-Option (z. B. `embed-index query --xclip-index X --xclip-model M`, Standard aus), Doku in
  [anwenden.md](anwenden.md) und [technik.md](technik.md), Tests (Abschnitt 9), Abruf des Modells per Skript mit SHA-256 (Vorbild
  `scripts/fetch-xclip.sh`, keine Weitergabe der Gewichte).
- **Verwerfen**, wenn nicht; Ergebnis in diesem Plan und in [offen.md](offen.md) festhalten. Am Hauptprogramm geht dabei nichts verloren.
- Die Entscheidung trifft der Nutzer; dieser Plan liefert nur die Vorlage.

## 7. Risiken

- **Kleine, abhängige Stichprobe** (12 Fenster, 3 Filme): Hauptgrund für Stufe 2. Wilson-Grenzen nehmen unabhängige Einheiten an und sind eher zu eng [gelesen, Stufe D].
- **Zweites Modell:** 786 MB Gewichte zusätzlich zu 813 MB SigLIP; mehr Plattenplatz, Ladezeit, RAM (nicht gemessen).
- **Lizenz** [gelesen, Stufe A]: X-CLIP MIT, kein belegter Ausschluss kommerzieller Nutzung; offen sind die Hinweise der Modellkarte von OpenAI CLIP
  („Any deployed use case … out of scope“, Überwachung und Gesichtserkennung „always out-of-scope“, unverbindlich) und die Rechtslage der
  Trainingsdaten (Kinetics-400, Links auf Videos Dritter). Kein Rechtsgutachten; vor einem Einsatz zu klären.
- **WASM:** Modellrechnung von X-CLIP in WASM ist wie bei SigLIP nicht vorgesehen (Gewichte weit über 64 MiB je Instanz,
  [offen.md](offen.md) Abschnitt 3, Einschätzung). Die Entscheidungsregel selbst ist reine Arithmetik über fertige Vektoren; ob sie in den
  WASM-Kern soll, ist nicht Teil dieses Plans.
- **WASM-Randbedingung (eigener Satz):** Das Gesamtprojekt soll als WASM-Programm lauffähig bleiben; die Kaskade ist deshalb ausschließlich eine optionale, native Zusatzfunktion mit Feature- und Crate-Trennung im Crate `oxiframe-xclip` (nicht Standard-Mitglied des Workspace), und weder Auswertungs- noch Prototypcode noch neue Abhängigkeiten dürfen den WASM-Kern (`oxiframe-core`, `oxiframe-wasm`, `oxiframe-video-wasm`) berühren.
- **Rechenzeit:** Aufbau +46 % Modellzeit [gemessen], dazu ggf. Dekodieren; Anfrage +1,16 CPU-s je Segment [gemessen].
- **Determinismus über CPUs:** für SigLIP und X-CLIP nicht geprüft ([plan-video-embeddings.md](plan-video-embeddings.md) Abschnitt 7); eine
  Kaskade mit harter Schwelle kann an der Schwelle kippen, wenn die letzten Bits abweichen.
- **Übertragbarkeit:** Kinetics-Merkmale und Animation passen schlecht zusammen (Studie, Abschnitt 4.3); der `samefilm`-Vorteil kann bei
  Realmaterial anders ausfallen.
- **Ortung:** Bei langen Anfragen mit mehreren Abschnitten kann ein falscher SigLIP-Abschnitt (falsches Segment auf `samefilm`, 24 von 108 Paaren
  [gemessen]) X-CLIP an eine falsche Stelle schicken; das ist gewollt (dort soll X-CLIP ablehnen), muss aber in Stufe 0 an den Zahlen sichtbar sein.
- **Phase:** Anfrage- und Indexraster liegen um bis zu H/2 auseinander; auf Realszenen mit Schnitten ist der Verlust nicht gemessen (Stufe C nur synthetisch).

## 8. Aufwand und Abbruchkriterien im Überblick

| Stufe | Inhalt | Aufwand [geschätzt] | Rechenzeit [geschätzt] | Abbruch |
|---|---|---|---|---|
| 0 | Offline-Auswertung auf `vec/` (ausgeführt 2026-12-23, Abschnitt 13) | 1,5 bis 3 Tage (Lesen, Reproduktion, Kaskade, LOFO, Bootstrap, Bericht) | Minuten (nur Skalarprodukte) | Abschnitt 4.6 |
| 1 | Prototyp mit zweitem Index, Kosten | 3 bis 5 Tage | Aufbau der 3 Filme: Modell rund 0,29 CPU-s je s bei 2256 s Film, also rund 11 CPU-Minuten, dazu Dekodieren (in Stufe D mehrere Minuten je Film) | Abschnitt 5.3 |
| 2 | Neues Material, Entscheidung, ggf. Integration | 3 bis 6 Tage plus Korpus; Integration weitere 2 bis 4 Tage | abhängig vom Material, grob 1,3 CPU-s je s Film (Abschnitt 6.1) | Abschnitt 6.2 |

Filmdauern für die Rechnung [gelesen, `vec/*.txt`]: letzter Frame bei 634,5 s, 887,5 s und 734,0 s.

## 9. Testplan

- **Bitgleiche Vektoren:** Prototyp (Stufe 1) gegen die Vektoren aus `vec/` für mindestens 3 Clips und einen Film: f32 Byte für Byte gleich
  (gleicher Rechner, gleiche Threadzahl); Abweichung wird nicht durch Toleranz verdeckt.
- **Determinismus:** 1 gegen 4 Threads bitgleich (für X-CLIP in Stufe B belegt, [offen.md](offen.md) Zeile Video-Embeddings [gelesen]); zweimal
  derselbe Lauf ergibt dieselbe Ausgabe Byte für Byte (Bericht, CSV).
- **Reine Rechentests ohne Modell** (wie `tests/segment_index.rs`): synthetische Vektoren; Versatzübergabe (Quelle 1, 2, 3), tau-Grenzen
  (genau tau gehört dazu), Tempo ungleich 1, Enthaltungsgründe, Gleichstandsregeln, Teilmengen-Eigenschaft (Kaskade fügt nie Treffer hinzu),
  Fehler bei falscher `model_id`, abweichender Videoliste, NaN.
- **Gleichheit Stufe 0 gegen Stufe 1** auf den 202 Clips (Abschnitt 5.3).
- **Regressionsschutz:** `scripts/run-tests.sh` und alle bestehenden Tests unverändert grün; `git diff --exit-code Cargo.lock` und keine Änderung
  unter `testdata/`.
- **Kein Python:** Referenzen nur aus vorhandenen Testvektoren (Stufe B) und Rust.

## 10. Datenschutz und Privates

- Verarbeitet werden nur die vorhandenen Blender-Filme und der daraus erzeugte Korpus; keine Aufnahmen von Personen aus dem privaten Umfeld,
  keine Nutzerdaten.
- Berichte, CSV und Doku enthalten keine Namen, E-Mail-Adressen oder Pfade außerhalb der Arbeitsordner; vor jedem Commit eine Suche nach
  persönlichen Angaben über die geänderten Dateien.
- Offen bleibt die allgemeine Frage aus der Studie, ob Bewegungsvektoren (Gang, Gestik) bei Videos mit Personen personenbezogene Daten
  ergeben ([plan-video-embeddings.md](plan-video-embeddings.md) Abschnitt 7); sie betrifft einen Einsatz, nicht diese Messung.

## 11. Offene Fragen an den Nutzer

1. Ist „gleicher Film, andere Szene“ für den Anwendungsfall ein Fehler (dann lohnt der Filter) oder erwünscht (dann ist `samefilm` kein Fehltreffer)?
2. Reicht als Ergebnis auch „SigLIP mit größerem `min_share`“ (Abschnitt 4.6, letzter Absatz), falls das schon die Hälfte bringt?
3. Wie viel Recall-Verlust ist annehmbar (Plan: höchstens 0,02), und ist Regel A1 (kurze Clips ungeprüft durchlassen) annehmbar?
4. Darf ein zweites Modell (786 MB) und ein zweiter Index Teil der Auslieferung werden, und wie stehen Sie zu den Hinweisen der CLIP-Modellkarte?
5. Welche weiteren Filme (Lizenz, Realmaterial) stehen für Stufe 2 zur Verfügung, und welches Rechenbudget gilt?
6. Soll die Entscheidungsregel später auch im WASM-Kern laufen (Vektoren von außen)?

## 12. Was gelesen und was nur angenommen ist

- **Gelesen:** [plan-video-embeddings.md](plan-video-embeddings.md) Abschnitte 7, 8 und 10 (Stufen A bis D, Nachmessung); [kalibrierung.md](kalibrierung.md)
  Abschnitte 3 und 12; [technik.md](technik.md) Abschnitte 6, 7, 8 und 12; [anwenden.md](anwenden.md) Abschnitte 2 und 7; [offen.md](offen.md);
  `src/embindex.rs` (`run_query`, `query_video`, `query_video_aligned`), `src/main.rs` (`embed-index query`), `src/eval.rs` (`evaluate_clip`,
  `PairRec`, `sweep_pairs`, `recommend_pairs`), `crates/oxiframe-xclip/src/segment.rs`, `src/model.rs` (`embed_segments`),
  `examples/stufe_d.rs` (Datensatzformat, Dekodieren, `build_source`), `tests/segment_index.rs`; `/work/xclip-stufe-d/eval/summary.md`,
  `eval/kurz.md`, `nachmessung/eval/kurz.md`, `nachmessung/eval/vergleich.md`; `manifest.tsv` und `holdouts.tsv` des Korpus;
  `scripts/make-corpus.sh` (Hilfetext, Hold-out-Teil).
- **Gezählt:** Dateien in `vec/` (205 `sig`, 205 `xcl`, 40 `fail`), 138 Zeilen in `nachmessung/subset.txt`, Länge der `samefilm`-Clips (20 s).
- **Nur angenommen** (Stand vor Stufe 0; in Stufe 0 geprüft: gleiche Zeiten für SigLIP und X-CLIP bei (8, 4) belegt, Abschnitt 13.1; Recall bei der nach Regel 3.5 gewählten X-CLIP-Schwelle: in den Falten `big_buck_bunny` und `sintel` ohne Verlust, in `tears_of_steel` 7 Positive verloren, 13.4; die Überdeckung der `samefilm`-Paare beider Modelle wurde nicht einzeln ausgezählt): Kosten der Anfrage; Unveränderlichkeit von `Cargo.lock` bei einer
  Pfadabhängigkeit; alle Aufwände.
- `eval/vergleich.md` der Stufe D wurde nicht gelesen und `nachmessung/eval/vergleich.md` nur bis zu den Betriebspunkten; die Zahlen daraus stammen aus der Studie und aus `summary.md`.

## 13. Stufe 0: Ergebnis

**Entscheidung nach Abschnitt 4.6 [gemessen, 2026-12-23]: Plan beenden (nichts weiter bauen).** Die Hauptvariante (G1, A1, tau = H/2, X = Maximum) erfüllt
die Abbruchkriterien 2, 3 und 5; Kriterium 4 ist erfüllt (nicht ausgelöst), Kriterium 1 entfällt (Reproduktion bestanden). Die Aussage lautet: **auf diesen
Daten schlägt die Kaskade den besten SigLIP-Betriebspunkt ohne X-CLIP nicht; für den `samefilm`-Befund ist die Stellschraube die Kalibrierung von SigLIP
(größeres `min_share`, [kalibrierung.md](kalibrierung.md) Abschnitt 5), nicht ein zweites Modell.** Das heißt ausdrücklich nicht, dass SigLIP mit größerem `min_share`
ein guter Betriebspunkt wäre: R verliert außerhalb der Falte Recall (0,925, Tabelle 2), und die Stichprobe ist klein (Grenzen unten). Stufe 1 und 2 werden nicht begonnen.

**Randbedingung WASM** (gilt für alle Stufen): Die Kaskade ist ausschließlich eine optionale, native Zusatzfunktion; X-CLIP (candle) und SigLIP laufen nicht in WASM, und
das Gesamtprojekt bleibt als WASM-Programm lauffähig. Die Auswertung der Stufe 0 liegt deshalb allein im Versuchscrate `oxiframe-xclip` (nicht in `default-members`) als
Beispiel `crates/oxiframe-xclip/examples/kaskade.rs`, Rust only, und berührt `oxiframe-core`, `oxiframe-wasm`, `oxiframe-video-wasm`, `src/eval.rs`, `OXIEMB01`, `Cargo.lock`
und `testdata` nicht; neue Abhängigkeiten gibt es nicht.

### 13.1 Ausführung und Reproduktion

- **Befehl [gemessen, 2026-12-23]:** `CARGO_TARGET_DIR=/work/ahornblatt-target cargo build --release -p oxiframe-xclip --example kaskade`, dann
  `kaskade /work/oxiframe/testdata/corpus /work/xclip-stufe-d/vec /work/oxiframe/testdata/corpus/films-all-aus.idx /work/xclip-stufe-d/kaskade /work/xclip-stufe-d/nachmessung/subset.txt`.
  Laufzeit rund 13 s (2 Threads, Maschine unter fremder Last, Lastmittel 4 bis 6); der Rohbericht liegt in `/work/xclip-stufe-d/kaskade/bericht.md`. Je zwei Läufe
  mit demselben Stand (vor und nach dem Aufräumen des Codes für Clippy) geben bis auf die Zeile „Datum“ bitgleichen Text; das Aufräumen änderte keine Zahl.
- **Reproduktionsprüfung (Tabelle 1): bestanden.** Alle 31 Einzelwerte (SigLIP und X-CLIP (8, 4), 202 und 138 Clips: Ziel A, `samefilm` bei Ziel A, Schwelle und `samefilm`
  beim Recall-0,96-Punkt, Clip-Recall bei Ziel A, TPR `crop20`, TPR und FPR cross auf Frame-/Segmentebene) stimmen auf drei Stellen mit den veröffentlichten Werten überein
  (u. a. SigLIP 0,870 / 0,250 / 0,910 / 0,176; X-CLIP 0,875 / 0,083 / 0,880 / 0,056; 138er-Menge SigLIP 0,895 / 0,241, X-CLIP 0,885 / 0,056).
- **Framezeiten (Abschnitt 4.2) [gemessen]:** Bei allen 1192 X-CLIP-Segmenten (8, 4) liegen alle 8 Framezeiten genau (Abstand 0 s) auf Zeiten der SigLIP-Frames
  desselben Videos. Die Annahme „ein Dekodiervorgang reicht“ ist für das 1-s-Raster damit belegt (nur Zeitgleichheit; dass die Bilder byteweise gleich sind, folgt aus
  `Sampling::downsample`, wurde aber nicht verglichen).
- **Festlegungen bei der Ausführung.** Der Plan ließ Folgendes offen; es wurde im Code festgelegt, bevor eine Kaskadenzahl gesehen wurde (nur die Einzelreihen der
  Reproduktion waren bekannt). Hauptstufe der Kaskade: SigLIP bei Ziel A (Frame-Ebene, in jeder Trainingsmenge neu gewählt) und `min_share` 0,1; `x_threshold` nach der
  Regel aus 3.5. Das Raster der SigLIP-Schwelle für R, die Punkte `sig_op96` und die Kaskade beginnt bei 0,800 (wie `EMB_MIN_THR`); Ziel A selbst nutzt das volle Raster.
  R: unter den Punkten mit Trainingsrecall >= 0,96 die kleinste Zahl `samefilm`-Paare, bei Gleichstand höherer Recall, dann größere Schwelle, dann größeres `min_share`.
  Fremdpaare der Rangnormierung: alle Negativpaare der Trainingsfalten, die SigLIP als Treffer vorschlägt und für die X vorliegt. Logistische Regel: Merkmale S und X
  standardisiert, L2-Strafe 1,0, 25 IRLS-Schritte; Grenze der Kombinationen im Raster 0,005 nach derselben Regel wie `x_threshold`. „Mehr Falten in dieselbe Richtung“ heißt:
  strikt weniger `samefilm`-Paare als R. Synthetische Clips (6) gehen nicht in die Anpassung ein, zählen aber in jeder Falte als Negative (18 Paare je Falte; die Nenner der
  FPR cross außerhalb der Falte sind deshalb 374 statt 338). Der Ein-Fenster-weg-Test rechnet nur die Zählungen neu (feste Schwellen), er passt nicht neu an. Die
  int8-Gegenprobe quantisiert den Index (Filmvektoren) beider Modelle, die Anfragevektoren bleiben f32.
- **Nach dem ersten Lauf ergänzt, erkundend (ohne Einfluss auf die Entscheidung):** die Variante G1fb (Rückfall auf den Mehrheitsversatz, wenn kein Segment im Abschnitt liegt) und
  die Prüfung der Bedingungen 2 bis 5 für G0 und G1fb; dazu Aufräumen des Codes (Clippy) und ein Tabellenformatfehler. Hauptvariante, Regeln und Schwellen blieben unverändert
  (Zahlen der drei Läufe gleich).

### 13.2 Tabelle 2: Hauptergebnis außerhalb der Falte (LOFO, 202 Clips, [gemessen])

Je Falte (Testfilm in der Reihenfolge `big_buck_bunny`, `sintel`, `tears_of_steel`) wurden Schwellen nur auf den Clips der beiden anderen Filme gewählt; die Spalten zeigen
die zusammengezählten Testergebnisse. „Mit Segment“ sind die 114 Positiven mit mindestens einem verwertbaren X-CLIP-Segment (46 Positive haben keins: 40 zu kurz, 6 ohne Qualität). `crop20` und alle Zählungen sind Treffer von 16 Clips; `samefilm` zählt Paare von 108; Fenster von 12.

| Verfahren | SigLIP-Schwelle / `min_share` je Falte | `x_threshold` je Falte | Recall alle (160) | Recall mit Segment (114) | `crop20` | `samefilm` | Fenster | FPR cross Clip [Wilson] | Enthaltungen |
|---|---|---|---|---|---|---|---|---|---|
| SigLIP allein, Ziel A, 0,1 | 0,895; 0,875; 0,875 / 0,1 | | 0,988 (158) | 0,982 | 16 | 0,250 (27) | 9 | 0 von 374 [0; 0,010] | |
| SigLIP allein, Recall >= 0,96, 0,1 (`sig_op96`) | 0,910; 0,910; 0,935 / 0,1 | | 0,931 (149) | 0,930 | 16 | 0,176 (19) | 7 | 0 von 374 | |
| **SigLIP allein, bester Punkt (Referenz R)** | 0,890; 0,890; 0,920 / 0,3 | | 0,925 (148) | 0,921 | 16 | 0,111 (12) | 4 | 0 von 374 | |
| X-CLIP (8, 4) allein, Ziel A, 0,1 | | 0,865; 0,875; 0,875 | 0,694 (111) | 0,974 | 11 | 0,083 (9) | 3 | 3 von 374 [0,003; 0,023] | |
| Kaskade G0 (ohne Ortung), A1 | wie Ziel A | 0,855; 0,855; 0,900 | 0,944 (151) | 0,921 | 14 | 0,083 (9) | 3 | 0 von 374 | 46 |
| **Kaskade G1, A1, tau = H/2 (Hauptvariante)** | wie Ziel A | 0,850; 0,855; 0,900 | **0,944 (151)** | 0,921 | 14 | **0,176 (19)** | 8 | 0 von 374 | 59 |
| Kaskade G1, tau = H | wie Ziel A | 0,850; 0,855; 0,900 | 0,944 | 0,921 | 14 | 0,185 (20) | 8 | 0 von 374 | 59 |
| Kaskade G1, Median statt Maximum | wie Ziel A | 0,835; 0,835; 0,835 | 0,975 (156) | 0,965 | 16 | 0,176 (19) | 8 | 0 von 374 | 59 |
| Kaskade G1, A2 (Enthaltung verwerfen) | wie Ziel A | wie G1 | 0,650 | 0,912 | 10 | 0,065 (7) | 3 | 0 von 374 | 59 |
| Kaskade G1, A3 (Enthaltung nur bei Anteil >= 0,3) | wie Ziel A | wie G1 | 0,944 | 0,921 | 14 | 0,130 (14) | 6 | 0 von 374 | 59 |
| Kombination Minimum der Rangwerte | wie Ziel A | Grenzen 0,885; 0,140; 0,355 | 0,981 (157) | 0,974 | 16 | 0,213 (23) | 8 | 0 von 374 | 59 |
| Kombination Produkt S mal X | wie Ziel A | Grenzen 0,335; 0,490; 0,485 | 0,969 (155) | 0,956 | 16 | 0,194 (21) | 8 | 0 von 374 | 59 |
| Kombination logistisch | wie Ziel A | Grenzen 0,750; 0,550; 0,650 | 0,950 (152) | 0,930 | 14 | 0,194 (21) | 8 | 0 von 374 | 59 |
| erkundend: G1 mit Rückfall auf Mehrheitsversatz (G1fb) | wie Ziel A | wie G1 | 0,944 | 0,921 | 14 | 0,074 (8) | 4 | 0 von 374 | 47 |
| erkundend: G1 auf dem Punkt `sig_op96` | 0,910; 0,910; 0,935 / 0,1 | 0,850; 0,850; 0,900 | 0,906 (145) | 0,895 | 15 | 0,111 (12) | 4 | 0 von 374 | 56 |
| erkundend: G1 auf dem Punkt R | wie R | 0,850; 0,850; 0,815 | 0,925 (148) | 0,921 | 16 | 0,111 (12) | 4 | 0 von 374 | 49 |
| erkundend: G1, `min_share` 0,05 / 0,2 / 0,3 / 0,5 | Ziel A | wie G1 | 0,944 / 0,944 / 0,938 / 0,938 | | 14 | 0,176 (19) / 0,139 (15) / 0,130 (14) / 0,083 (9) | 8 / 7 / 6 / 4 | je 0 von 374 | |

Dieselben Verfahren mit Anpassung auf allen Daten (Überanpassung, nicht als Ergebnis zu lesen): SigLIP Ziel A 0,870 / 0,1: Recall 0,994, `samefilm` 0,250 (27); `sig_op96`
0,910: 0,969, 0,176 (19); R 0,905 / 0,3: 0,963, 0,102 (11); G0: 0,988, 0,083 (9); **G1: 0,988, 0,204 (22)**; G1fb: 0,988, 0,083 (9); Kombination logistisch 0,988, 0,194 (21). Der Recall der Kaskade fällt von 158 auf 151 Positive; die 7 Verluste gegen SigLIP entstehen ganz in der Falte `tears_of_steel`.

### 13.3 Bedingungen aus 4.6 und den Hypothesen (Hauptvariante, außerhalb der Falte, [gemessen])

| Punkt | Prüfgröße | Wert | Ergebnis |
|---|---|---|---|
| 1 | Reproduktionsprüfung | bestanden (Tabelle 1) | nicht ausgelöst |
| 2 | `samefilm` bei Recall >= 0,96 höchstens die Hälfte von R | G1 19 Paare (Recall 0,944), R 12 Paare (Recall 0,925), Hälfte von R = 6; gegen `sig_op96` 19, gegen SigLIP bei Ziel A 27 | **ausgelöst** (nicht halbiert, und der Recall 0,96 wird außerhalb der Falte weder von G1 noch von R erreicht) |
| 3 | Recall-Verlust gegen SigLIP bei gleicher Schwelle höchstens 0,02 | 7 von 160 = 0,044 (je Falte 0, 0, 7) | **ausgelöst** |
| 4 | `crop20` verliert höchstens 2 von 16 | 2 (`crop10`: 1; `logo`: 2; `combo_b`: 2) | nicht ausgelöst (genau an der Grenze); H-C nicht im schädlichen Sinn bestätigt, aber knapp |
| 5 | mindestens 2 von 3 Falten besser als R; Ein-Fenster-weg | Falten mit weniger Paaren als R: 0 von 3 (`big_buck_bunny` 10 gegen 9, `sintel` 4 gegen 3, `tears_of_steel` 5 gegen 0); Halbierung ohne ein Fenster in 0 von 12, ohne zwei Fenster in 0 von 66 Fällen erfüllt | **ausgelöst** |

Hypothesen: **H-A nicht bestätigt** (Punkt 2 und 3). **H-A' nicht bestätigt, eher widerlegt:** G1 hat nicht mindestens 3 Paare weniger als G0 in 2 Falten, sondern in keiner
(G0 6, 3, 0 gegen G1 10, 4, 5 Paare je Falte; gesamt 9 gegen 19) bei gleichem Recall 0,944. **H-B nicht bestätigt:** keine der drei Kombinationen hat in 2 von 3 Falten
mindestens 3 Paare weniger als der Filter (gesamt 23, 21, 21 gegen 19 Paare). **H-C:** `crop20` verliert 2 von 16, nicht mehr als 2. **H-D:** der Recall der 40 Positiven ohne
Segment ist 40 von 40, gleich SigLIP allein (folgt aus Regel A1); der `samefilm`-Teil ist auf diesem Korpus nicht prüfbar. Die Prüfung der Bedingungen 2 bis 5 für G0 und G1fb
(erkundend) löst für beide ebenfalls aus: G0 9 Paare (nicht <= 6), 1 von 3 Falten besser als R, 7 verlorene Positive; G1fb 8 Paare, ebenso 1 von 3 Falten, 7 verlorene Positive.
Auch eine andere Wahl der Variante rettet Stufe 0 also nicht.

### 13.4 Weitere Tabellen [gemessen]

**Tabelle 3, je Falte** (`samefilm` Paare von 36; Recall von 60, 40, 60 Positiven):

| Testfilm | Verfahren | Recall alle | `crop20` | `samefilm` | Fenster (von 4) | verloren gegen SigLIP bei gleicher Schwelle |
|---|---|---|---|---|---|---|
| `big_buck_bunny` | SigLIP Ziel A / `sig_op96` / R | 58 / 58 / 58 | 6 / 6 / 6 | 12 / 10 / 9 | 4 / 4 / 3 | |
| | G0 / **G1** | 58 / 58 | 6 / 6 | 6 / **10** | 2 / 4 | 0 / 0 |
| `sintel` | SigLIP Ziel A / `sig_op96` / R | 40 / 39 / 39 | 4 / 4 / 4 | 9 / 6 / 3 | 3 / 2 / 1 | |
| | G0 / **G1** | 40 / 40 | 4 / 4 | 3 / **4** | 1 / 2 | 0 / 0 |
| `tears_of_steel` | SigLIP Ziel A / `sig_op96` / R | 60 / 52 / 51 | 6 / 6 / 6 | 6 / 3 / 0 | 2 / 1 / 0 | |
| | G0 / **G1** | 53 / 53 | 4 / 4 | 0 / **5** | 0 / 2 | 7 / 7 |

Die Falte `tears_of_steel` zeigt die Übertragbarkeit der Schwelle: `x_threshold` 0,900 (gewählt auf den beiden animierten Filmen `big_buck_bunny` und `sintel`) verwirft dort 7 von
60 Positiven, die SigLIP behält; in den beiden anderen Falten geht kein Positiver verloren.

**Tabelle 4, Fenster** (je 9 Paare, Treffer außerhalb der Falte): `samefilm`-Paare nach Fenster für SigLIP Ziel A / `sig_op96` / R / G0 / G1: `big_buck_bunny` h0 3/1/0/0/3, h1 3/3/3/3/1,
h2 3/3/3/3/3, h3 3/3/3/0/3; `sintel` h0 0/0/0/0/0, h1 3/0/0/0/0, h2 3/3/0/0/1, h3 3/3/3/3/3; `tears_of_steel` h0 3/0/0/0/2, h1 0/0/0/0/0, h2 0/0/0/0/0, h3 3/3/0/0/3. Die Treffer
sind in Dreiergruppen gebündelt (3 Varianten desselben Fensters), also weit weniger unabhängig als 108 Paare.

**Tabelle 5, Clip-Recall je Kategorie** (außerhalb der Falte, Treffer von 16): SigLIP Ziel A / R / X-CLIP allein / G0 / G1: `copy` 16/16/12/16/16; `eq` 16/16/12/16/16; `pal` 16/16/6/16/16;
`crop10` 16/16/12/15/15; `scale50` 16/16/12/16/16; `crop20` 16/16/11/14/14; `crf35` 16/16/12/16/16; `hflip` 15/14/12/15/15; `logo` 16/14/11/14/14; `combo_b` 15/8/11/13/13. R verliert vor allem `combo_b` (8 von 16), die Kaskade verliert `crop10`, `crop20`, `logo` und `combo_b`.

**Tabelle 6, Verteilung von X** (Quantile 5 / 25 / 50 / 75 / 95 %, Kandidaten bei SigLIP 0,870 und `min_share` 0,1, Anpassung auf allen Daten; Zahl der Paare in Klammern):

| Menge | G0, alle Paare | G0, Kandidaten | G1 tau = H/2, Kandidaten |
|---|---|---|---|
| Positive | 0,885 / 0,932 / 0,962 / 0,980 / 0,991 (114) | 0,885 / 0,932 / 0,963 / 0,980 / 0,991 (113) | 0,885 / 0,931 / 0,957 / 0,976 / 0,990 (109) |
| `samefilm`, eigener Film | 0,656 / 0,698 / 0,824 / 0,854 / 0,924 (36) | 0,656 / 0,698 / 0,834 / 0,879 / 0,924 (27) | 0,602 / 0,658 / 0,859 / 0,873 / 0,884 (14) |
| `samefilm`, fremder Film | -inf / -inf / 0,537 / 0,596 / 0,632 (72) | 0 Kandidaten | 0 |
| Fremdpaare (Positive und synthetisch gegen andere Filme) | -inf / 0,508 / 0,570 / 0,641 / 0,852 (231) | 0 Kandidaten | 0 |

Die Verteilungen von Positiven und `samefilm` im eigenen Film überlappen sich zwischen etwa 0,85 und 0,92; eine Schwelle, die alle Positiven hält (0,85 bis 0,90), lässt einen Teil der
`samefilm`-Kandidaten durch. Von den 27 `samefilm`-Kandidaten im eigenen Film hat G1 nur für 14 einen Wert; die anderen 13 haben kein Anfrage-Segment, das einen SigLIP-Abschnitt um mindestens 4 s überlappt, und werden nach Regel A1 durchgelassen.

**Ortung** (Kandidaten bei 0,870, `min_share` 0,1): Quelle 1 (Alignment-Abschnitte) für 158 von 159 Positiven und 24 von 27 `samefilm`-Kandidaten, Quelle 2 (Mehrheitsversatz) für 1 und 3,
Quelle 3 nie. Fehler des übergebenen Versatzes gegen die Wahrheit (391 abgebildete Segmente positiver Kandidaten): Median 0,40 s, 95 % 2,79 s, 86,4 % höchstens 2 s (tau = H/2).
**Enthaltungen** der Hauptvariante: 59 Paare (40 Anfrage kürzer als ein Segment, 13 kein Segment im SigLIP-Abschnitt, 6 kein Segment mit Qualität), darunter 12 `samefilm`-Paare.
Dass die Regel „durchlassen“ diese Kandidaten ungeprüft lässt, ist die Ursache für den Abstand von G1 zu G0 (dass es schwach getroffene Kandidaten mit kurzen Abschnitten sind, ist [geschätzt], nicht einzeln geprüft); G1fb (Rückfall auf den
Mehrheitsversatz) holt ihn auf (8 gegen 19 Paare), löst aber die Kriterien 2, 3 und 5 trotzdem aus.

**Unsicherheit, Cluster-Bootstrap** (2000 Ziehungen, Startwert 20261223; 12 Fenster, 16 Basisclips; Differenz G1 minus Vergleich, außerhalb der Falte):

| Vergleich | `samefilm` Differenz | 95 %-Intervall | Recall Differenz | 95 %-Intervall |
|---|---|---|---|---|
| G1 minus R | +0,065 | [-0,019; 0,157] | +0,019 | [-0,037; 0,069] |
| G1 minus SigLIP Ziel A | -0,074 | [-0,139; -0,019] | -0,044 | [-0,106; 0,000] |
| G1 minus `sig_op96` | 0,000 | [-0,074; 0,074] | +0,012 | [-0,044; 0,056] |
| G1 minus G0 | +0,093 | [0,000; 0,185] | 0,000 | [0,000; 0,000] |

Die Intervalle sind breit (12 Fenster) und nur ein Hinweis; die Kaskade G1 senkt `samefilm` gegenüber SigLIP am selben Punkt (27 auf 19 Paare), aber nicht gegenüber den anderen
SigLIP-Punkten, und sie kostet dabei Recall.

**int8-Gegenprobe** (Index beider Modelle int8): Ziel A SigLIP 0,870 und X-CLIP 0,875, `samefilm` 0,250 und 0,083, also wie f32. Außerhalb der Falte: Recall und `samefilm` (f32 / int8):
SigLIP Ziel A 158 / 158 und 27 / 27; `sig_op96` 149 / 149 und 19 / 18; R 148 / 148 und 12 / 12; X-CLIP allein 111 / 111 und 9 / 9; G0 151 / 151 und 9 / 9; G1 151 / 151 und 19 / 20. Abweichung höchstens ein
Paar; dieselben Kriterien (2, 3, 5) lösen aus.

**138er-Teilmenge** (nur Abgleich der Rechnung, kein unabhängiger Test): G1 Recall 0,958 (92 von 96), `samefilm` 0,185 (20); G0 0,958 und 0,083 (9); R 0,927 und 0,111 (12); `sig_op96` 0,938 und
0,194 (21). Dieselben Kriterien (2, 3, 5) lösen aus.

### 13.5 Grenzen (ausdrücklich)

- **12 `samefilm`-Fenster aus 3 Filmen**, zwei davon animiert; die 108 Paare sind in Dreiergruppen (3 Varianten je Fenster) und mit den 160 Positiven über denselben Film und dieselben
  Clips abhängig. Eine Differenz von einigen Paaren ist kein Beleg; Wilson-Grenzen und Bootstrap nehmen mehr Unabhängigkeit an, als es gibt.
- **Keine kurzen `samefilm`-Clips** (alle 20 s): Wie die Kaskade bei Anfragen unter 8 s auf `samefilm` wirkt (Regel A1 gegen A3), ist auf diesem Korpus nicht messbar; die 40 kurzen
  Positiven (6 s) gehen in A1 unverändert durch (Recall 40 von 40), in A2 gehen sie verloren (Recall 0,650).
- **Schwellenübertragung zwischen Filmen:** die Falte `tears_of_steel` kostet 7 Positive; das ist eine Aussage über drei Filme, nicht über Realmaterial im Allgemeinen.
- **R ist eine Auswahl auf dem Trainingsrecall:** Außerhalb der Falte erreicht R den Recall 0,96 nicht (0,925), und die Wahl über 40 Schwellen mal 5 `min_share` mit der kleinsten
  `samefilm`-Zahl ist selbst überangepasst; R ist daher eher optimistisch bei `samefilm`, pessimistisch beim Recall. Das ändert die Entscheidung nicht, weil G1 auch gegen `sig_op96`
  (19 gegen 19 Paare bei Recall 0,944 gegen 0,931) nichts gewinnt.
- **Phase, Tempo, Versatzfehler:** nur die vorhandenen Segmentraster (Anfragesegmente ab 0 s, Abstand 4 s) wurden gemessen; phasengleiche Anfragesegmente (3.3) und neue Anfragen
  sind nicht Teil von Stufe 0. Kosten, Speicher, Determinismus über CPUs und Lizenz wurden nicht untersucht.
- **Nicht geprüft:** Median als Gegenprobe der Anfrage-Qualität bei anderer Qualitätsregel (nur Regel Median, Stufe 50), PDQ-Qualität der Anfrage-Segmente außerhalb der Cache-Dateien
  der Stufe D, Wirkung bei mehr als 3 Filmen.

