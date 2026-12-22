# Plan: X-CLIP als zweiter Filter hinter der SigLIP-Suche (Kaskade gegen `samefilm`)

Stand 2026-12-22. **Nur ein Plan:** kein Code, keine Messung, nichts am Hauptprogramm geändert. Grundlage sind die Studie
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
| 0 | Offline-Auswertung auf `vec/` | 1,5 bis 3 Tage (Lesen, Reproduktion, Kaskade, LOFO, Bootstrap, Bericht) | Minuten (nur Skalarprodukte) | Abschnitt 4.6 |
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
- **Nur angenommen** (in Stufe 0 bzw. 1 zu prüfen): gleiche Frames für SigLIP und X-CLIP bei (8, 4); dass die Kaskade mit niedrigerer X-CLIP-Schwelle
  Recall zurückholt; die Überdeckung der `samefilm`-Paare beider Modelle; Kosten der Anfrage; Unveränderlichkeit von `Cargo.lock` bei einer
  Pfadabhängigkeit; alle Aufwände.
- `eval/vergleich.md` der Stufe D wurde nicht gelesen und `nachmessung/eval/vergleich.md` nur bis zu den Betriebspunkten; die Zahlen daraus stammen aus der Studie und aus `summary.md`.

**Stufe 0 noch nicht begonnen.**
