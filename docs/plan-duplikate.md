# Plan: Duplikate erkennen und beste Fassung behalten

Stand 2026-12-26 (`main` @ a1ef65c, Arbeitsbaum ungepusht). Konzept; Ausnahmen: Stufe 1 ist umgesetzt (Abschnitt 7b, `oxiframe-core::dup`, Kriterium Volllängen **nicht** erfüllt: 20 von 23 gruppiert, 0 falsch-entbehrlich), Stufe 0 ist ausgeführt (Abschnitt 7a, `examples/dup_stage0.rs`, Messung vom selben Tag), Ergebnis: Kriterium für 1 s / 1 s nicht erfüllt. Anlass: Der Hauptanwendungsfall ist
entschieden (2026-12-26, [offen.md](offen.md) Abschnitt 6): **Duplikate zuerst**; Rechte und Forensik bauen später darauf auf
([Work.md](../Work.md) Abschnitte 8.9 und 11). Grundlage sind [Work.md](../Work.md) (Abschnitte 7, 8.9, 10, 11), [technik.md](technik.md),
[kalibrierung.md](kalibrierung.md), [offen.md](offen.md), [nutzen.md](nutzen.md) und der Code von `src/` und `crates/oxiframe-core`.

**Nutzerentscheidungen (2026-12-26)** zu den fünf Fragen aus Abschnitt 8.2 sind eingearbeitet; die wichtigste Abweichung vom Default:
„beste Fassung“ zählt **Bild, Ton und Untertitel** (Abschnitte 2.2, 2.5).

**Kennzeichnung.** **[gemessen]**: Zahl aus einer früheren Messung, mit Fundstelle. **[gelesen]**: aus Code oder Doku abgelesen.
**[Rechnung]**: eigene Rechnung aus gemessenen Größen und genannten Annahmen, keine Messung. **[geschätzt]**: Schätzung ohne
Rechengrundlage. **[Festlegung]**: Vorschlag dieses Plans, der vor der Messung feststehen soll (damit die Auswertung nicht nachträglich
an die Daten angepasst wird). **nicht geprüft**: unbekannt, keine Aussage in beide Richtungen.

## Inhalt

0. [Kurzfassung](#0-kurzfassung)
1. [Was ist ein Duplikat (Klassen, Umfang von Version 1)](#1-was-ist-ein-duplikat-klassen-umfang-von-version-1)
2. [Nutzerablauf, Befehle und Ausgabe](#2-nutzerablauf-befehle-und-ausgabe)
3. [Algorithmus](#3-algorithmus)
4. [Skalierung](#4-skalierung)
5. [Qualitätsmaß und Testdaten](#5-qualitätsmaß-und-testdaten)
6. [Abgrenzung (Performance, WASM, Rechte, Forensik)](#6-abgrenzung-performance-wasm-rechte-forensik)
7. [Stufenplan](#7-stufenplan)
   - [7a. Stufe 0: Ergebnis](#7a-stufe-0-ergebnis)
   - [7b. Stufe 1: Ergebnis](#7b-stufe-1-ergebnis)
8. [Risiken und offene Fragen an den Nutzer](#8-risiken-und-offene-fragen-an-den-nutzer)
9. [Was gelesen, was gezählt und was nur angenommen ist](#9-was-gelesen-was-gezählt-und-was-nur-angenommen-ist)

## 0. Kurzfassung

- **Version 1 erkennt drei Klassen und gruppiert sie:** bitgleiche Dateien, Re-Encodes/andere Container, andere Auflösung, Bitrate,
  Bildrate oder PAL-Tempo (die **Gleichheit** wird am Bild festgestellt; Ton und Untertitel entscheiden nur über die Wahl der Fassung). Teilkopien (Ausschnitt, Schnittfassung) werden **erkannt und als Beziehung gemeldet, aber nie in eine
  Gruppe gezogen**. Crop, Spiegelung, Letterbox und Logo gehören nicht in Version 1 (PDQ erkennt sie nicht oder kaum; Embeddings
  sind teuer und melden ähnliche Szenen).
- **Ablauf:** `oxiframe dup scan <ordner>` legt einen Zustandsordner an (Katalog plus Teilindizes im vorhandenen Format `OXIIDX02`),
  `oxiframe dup report` gruppiert neu ohne Dekodieren. Ausgabe JSON und Markdown. **Es wird nie etwas gelöscht oder verschoben**;
  der Bericht schlägt je Gruppe eine Fassung zum Behalten vor und begründet die Wahl. **Entschieden: Ton und Untertitel zählen mit.**
  Dafür liest der Katalog je Datei die Spurliste aus den Containerangaben (Codec, Kanäle, Sprache, Untertitelformat; **ohne Ton zu
  dekodieren**). Hat eine Fassung das bessere Bild, eine andere eine Spur, die nur sie hat, wird **nicht still entschieden**: die Gruppe
  gilt als Konflikt, der Bericht nennt je Fassung, was nur dort vorhanden ist, und eine Fassung mit exklusiver Spur ist nie „entbehrlich“.
- **Algorithmus:** Kandidaten aus dem PDQ-Index per Selbstabgleich (die Hashes liegen schon im Index, kein zweites Dekodieren),
  Bestätigung per Alignment mit **Abdeckung beider Seiten**, Kanten nach Klasse, Union-Find nur über Vollduplikat-Kanten, danach
  **Sternprüfung**: jedes Mitglied braucht eine direkte Vollduplikat-Kante zur behaltenen Fassung. Schwellen d <= 31, Qualität 50,
  Alignment 2 / 5 / 3 (heutige Defaults) als Startwerte.
- **Belege sind dünn:** Fehlalarmzahlen gibt es nur für 4 Filme und nur für Clip-gegen-Film; ein Duplikatbestand vergleicht
  N(N-1)/2 Paare. Deshalb **Stufe 0**: die vorhandenen Bausteine offline auf den vorhandenen Hash-Caches des Korpus als
  Duplikatsuche auswerten, bevor etwas gebaut wird (ohne Dekodieren, Minuten Rechenzeit).
- **Bestand (entschieden, Default):** Filmbestand bis 10 000 Dateien, 1 h im Mittel; der Ordner ist noch unbekannt. Bis 1 000 Videos reicht der heutige Index ohne Umbau [Rechnung]; ab etwa 10 000 Videos braucht
  es Teilindizes, Zusammenführen und Stichproben in der Kandidatenstufe; 100 000 Videos sind mit dem heutigen Index-Layout nicht
  tragbar [Rechnung]. Stufe 4 (echter Bestand) und der Umfang von Stufe 3 hängen am Bestandsscan.

## 1. Was ist ein Duplikat (Klassen, Umfang von Version 1)

**Definition für Version 1 [Festlegung]:** Zwei Dateien sind Duplikate, wenn sie **denselben Bildinhalt von Anfang bis Ende** zeigen;
eine von beiden kann als Ersatz der anderen gelten, ohne dass Bildinhalt fehlt. **Die Duplikat-Eigenschaft ist reine Bildgleichheit**; ob
auch Ton und Untertitel ersetzbar sind, ist eine zweite Frage, die der Bericht je Gruppe beantwortet (Abschnitte 2.2 und 2.5). Die Kette
liest bisher nur den ersten Videostrom (`Track` „erster Videostrom der Datei, wie `-map 0:v:0`“ [gelesen, `crates/oxiframe-video/src/demux.rs`]);
Spurinformation kommt in Stufe 1/2 neu hinzu (2.5). Tonspuren **inhaltlich** zu vergleichen (Fingerprint) ist nicht Version 1 (2.5).

| Klasse | Beispiel | Erkennung | Beleg | Version 1 |
|---|---|---|---|---|
| K1 bitgleich | Kopie auf zweiter Platte, umbenannt | Dateigröße, dann Inhaltsprüfsumme bzw. Byte-Vergleich | sicher (kein Verfahren mit Fehlalarm) | **ja, gruppiert** |
| K2 Re-Encode, anderer Container | MKV-Remux eines MP4, x264 crf 23/28/35 | PDQ + Alignment | copy, crf23, crf28: Frame-TPR 1,000; crf35: 0,999 bei d <= 31 [gemessen, kalibrierung.md 9.3] | **ja, gruppiert** |
| K3 andere Auflösung, Bitrate, Bildrate, PAL-Tempo, leichte Farb-/Rauschänderung | 720p-Fassung, 25-fps-PAL-Fassung (Tempo 1,0427) | PDQ + Alignment (Tempo 0,8 bis 1,25) | scale50/res360 0,998; fps15, pal, combo_c 0,997 bis 1,000; eq 0,994; noise 0,977 bei d <= 31 [gemessen, kalibrierung.md 9.3]; Alignment findet Tempo 1,0432 statt 1,0427 [gemessen, technik.md 6] | **ja, gruppiert** |
| K4 Teilkopie, Ausschnitt, Schnittfassung | Trailer, Szene, Kinofassung gegen Extended Cut, abgeschnittener Abspann | PDQ + Alignment, Dauerverhältnis und Abdeckung | Clips (6 bis 30 s) im Film: Clip-Recall 1,0 bei den erkennbaren Kategorien (d <= 31, `min_share` 0,1, Index jeder Frame) [gemessen, kalibrierung.md 9.4]; bei 1-s-Index nur 0,49 gesamt [gemessen, 11.2 (A)] | **erkannt und gemeldet, nie gruppiert** |
| K5 Crop, Spiegelung, Letterbox, Logo | gespiegelter Upload, 4:3 mit Balken, Senderlogo | nur Embeddings, teilweise | PDQ: crop10 0,011, crop20 0, pad43 0, hflip 0, logo 0,459 bei d <= 31 [gemessen, 9.3]; SigLIP bei 0,90: hflip 0,737, crop20 0,803, logo 0,701 [gemessen, 3]; pad43 nicht in der Embedding-Teilmenge (`EMB_VARIANTS` in `scripts/make-corpus.sh` [gelesen]) | **nein** (Stufe 5, optional) |

Begründung des Zuschnitts:

- K1 bis K3 sind der Kern von „beste Fassung behalten“ ([Work.md](../Work.md) 8.9: „Duplikate entfernen, beste Fassung behalten (Auflösung,
  Bitrate)“). Für sie ist PDQ gesättigt: Die Trefferquote liegt schon bei d <= 25 bis 31 bei 0,98 bis 1,00 [gemessen, 9.3]; eine
  lockerere Schwelle bringt hier nichts.
- K4 wird **nicht** gruppiert, weil die kürzere Fassung kein Ersatz der längeren ist; „entbehrlich“ wäre dort ein Datenverlust. Die
  Beziehung („A ist zu 97 % in B enthalten, B 0:12:00 bis 0:14:30“) ist trotzdem wertvoll und Grundlage für Rechte (Abschnitt 6).
- K5 ist teuer (SigLIP etwa 0,45 s je Frame auf der CPU [gemessen, technik.md 7]) und meldet „gleicher Film, ähnliche Szene“
  (`samefilm` 15 % auf Clip-Ebene bei 0,90 / `min_share` 0,1 [gemessen, kalibrierung.md 3]). Ein Fehlalarm in einer Gruppe führt im
  schlimmsten Fall dazu, dass der Nutzer ein anderes Video löscht; dieses Risiko gehört nicht in Version 1.
- Grenzfälle: Logo teilweise (0,459 bei d <= 31) kann vom Alignment als Vollduplikat gelesen werden. **Entschieden (Frage 8, 2026-12-26): die Logo-Variante gilt
  nicht als Vollduplikat, sondern als Beziehung („verändert“) und ist nie entbehrlich** (3.3). Fassungen mit **eingefügter oder entfernter Szene** (Zensur, Werbepause) sind K4, solange die Abdeckungsschwelle
  (Abschnitt 3.3) verfehlt wird.

## 2. Nutzerablauf, Befehle und Ausgabe

### 2.1 Ablauf

1. **Scannen:** `oxiframe dup scan <ordner>... --state <zustandsordner>` durchsucht die Ordner rekursiv (Dateiendungen der Kette:
   mp4, mov, mkv, mxf, ts, m2ts, mpg, vob u. a. [Festlegung]), liest je Datei Größe und Änderungszeit, Containerangaben (`Track`: Container,
   Codec, `dims`, Pakete mit Größen und Zeiten [gelesen, `demux.rs`]; neu: Ton- und Untertitelspuren, 2.5), hasht PDQ mit 1 Hash/s und schreibt Katalog und Teilindex.
   Bekannte, unveränderte Dateien (Pfad, Größe, Änderungszeit gleich) werden nicht neu gehasht. Abgelehnte Dateien
   (`unsupported:<grund>`) stehen im Bericht als „nicht geprüft“ mit Grund, sie brechen den Lauf nicht ab [Festlegung; heute schreibt
   `index build` den Index zwar, endet aber mit Exit-Code 1, wenn eine Datei übersprungen wurde, `src/main.rs` [gelesen]].
2. **Gruppieren:** im selben Lauf oder später mit `oxiframe dup report --state <zustandsordner>` (nur Index und Katalog, kein Dekodieren;
   andere Schwellen ausprobieren kostet Sekunden bis Minuten [Rechnung, Abschnitt 4]).
3. **Bericht:** `dup-report.json` (vollständig, maschinenlesbar) und `dup-report.md` (lesbar). Je Gruppe: Mitglieder, Klasse jeder Kante,
   Belege (Abdeckung, Versatz, Tempo, Segmente), vorgeschlagene Fassung mit Begründung, die übrigen als „entbehrlich (Vorschlag)“.
   Daneben die Liste der Beziehungen (K4) und der nicht geprüften Dateien.
4. **Entscheidung:** trifft der Nutzer. Oxiframe **löscht, verschiebt und verlinkt nie** [Festlegung]. Es gibt auch kein erzeugtes
   Löschskript in Version 1; wer automatisieren will, liest das JSON (Feld `suggested_keep`, `dispensable`).

### 2.2 Beste Fassung [Festlegung]

**Entschieden (2026-12-26): Ton und Untertitel zählen mit.** Die Regel hat deshalb zwei Teile: einen **Bildrang** (lexikographisch, Stufen 1 bis 4
unten) und einen **Spurvergleich** (2.5), die über eine Dominanzregel zusammenkommen.

**Dominanz [Festlegung].** Fassung X *dominiert* Y, wenn (a) X im Bildrang nicht schlechter als Y ist **und** (b) die Spurmenge von X die von Y
enthält (jede Ton- und Untertitelspur von Y hat in X eine Entsprechung nach 2.5, mit nicht schlechterer Tonqualität).

1. Dominiert eine Fassung alle anderen: Vorschlag „behalten“, die übrigen „entbehrlich (Vorschlag)“.
2. Sonst (**Konflikt**, z. B. A hat das bessere Bild, B die zusätzliche Tonspur oder Untertitel): **keine stille Entscheidung.** Der Bericht setzt
   `status: "conflict"`, nennt je Fassung `only_here` (Spuren, die in keiner anderen Fassung der Gruppe vorkommen) und die **Vereinigungsmenge**
   aller Spuren der Gruppe als Information. Der Vorschlag `suggested_keep` ist die Fassung mit dem besten Bildrang (sie ist die Voreinstellung,
   weil Bild nicht ersetzbar ist, Ton oft schon); **jede Fassung mit exklusiver Spur bleibt außerhalb von `dispensable`** und steht unter
   `needs_decision`. Sinngemäß: „A (1080p) behalten; B (720p) hat zusätzlich Audio `fra` und Untertitel `deu` (SDH): bitte entscheiden, ob
   diese Spuren gebraucht werden“. Mögliches Zusammenführen der Spuren (Remux der fehlenden Spur in A) ist Handarbeit des Nutzers und nicht
   Teil von Version 1; der Bericht nennt nur, dass es möglich wäre.
3. Oxiframe löscht in keinem Fall. Auch bei Dominanz bleibt „entbehrlich“ ein Vorschlag.

**Bildrang** (lexikographisch, jede Stufe nur bei Gleichstand der vorigen; der Bericht nennt die Stufe, die entschieden hat):

1. **Vollständigkeit:** größte abgedeckte Dauer (Zeitspanne mit verwertbaren Frames, Qualität >= 50); innerhalb einer Gruppe sind die
   Dauern nach 3.3 ohnehin nahezu gleich, diese Stufe fängt abgeschnittene Enden ab.
2. **Auflösung:** Pixelzahl nach Container-Beschnitt (`dims`, `crop` [gelesen, `Track`]).
3. **Bittiefe:** 10 Bit vor 8 Bit (HEVC Main10; Quelle der Bittiefe: Decoder `bit_depth` [gelesen, `decoder.rs`]; ob sie ohne Dekodieren
   aus dem Kopf zu lesen ist: nicht geprüft).
4. **Videobitrate:** Summe der Paketgrößen durch Dauer (aus `Track::samples` [gelesen]), gewichtet nach Codecklasse HEVC 1,5 / H.264 1,0 /
   MPEG-2 0,5 [geschätzt; Faustwerte, nicht gemessen, im Bericht als solche benannt].
5. **Container:** MKV/MP4 vor TS/PS/MXF (Schnitt- und Abspielbarkeit) [Festlegung].

**Wahl unter gleichrangigen Fassungen mit gleicher Spurmenge** (kein Konflikt, aber Bildrang bis Stufe 5 gleich) und Rangfolge der
Spurkriterien, wenn die Dominanz nur teilweise gilt [Festlegung, Startwerte]:

6. **Tonsprachen:** größere Menge verschiedener Tonsprachen (Schlüssel `Sprache` nach 2.5; „unbekannt“ zählt als eine eigene Sorte, nie als Treffer
   einer bekannten Sprache).
7. **Untertitelsprachen:** größere Menge verschiedener Untertitelsprachen; `forced` und `SDH` gelten als eigene Sorten derselben Sprache.
8. **Tonqualität je Sprache:** Codecklasse (verlustfrei > Dolby Digital Plus/DTS-HD > AC-3/DTS > AAC > MP3/MP2 > Sonstige [geschätzt, Faustreihenfolge]),
   dann Kanalzahl, dann Bitrate, soweit lesbar. Unlesbare Angaben zählen als „nicht bekannt“ und entscheiden nie.
9. **Gleichstand:** kürzester Pfad, dann lexikographisch (stabil, wiederholbar).

Die Stufen 6 und 7 sind absichtlich **nach** dem Bild eingeordnet, werden aber durch die Dominanz überstimmt: Eine Fassung mit besserem Bild,
der Tonspuren fehlen, wird nie als „behalten, Rest entbehrlich“ gemeldet, sondern als Konflikt (oben).

Warnhinweise im Bericht statt stiller Wahl: höhere Auflösung bei sehr niedriger Bitrate je Pixel („Hochskalierung möglich“),
Tempo ungleich 1 (PAL-Fassung gegen Kinofassung: inhaltsgleich, aber nicht austauschbar für jeden Zweck; dort ist auch ein Ton mit anderer
Tempo/Tonhöhe plausibel, was der Spurvergleich nicht sieht), Spurinfo einer Fassung „nicht geprüft“ (2.5). Die Reihenfolge der Bildstufen ist per Option
änderbar (`--prefer resolution,bitrate,...`) [Festlegung]; die Dominanzregel ist nicht abschaltbar, damit „entbehrlich“ nie eine
exklusive Spur verschweigt.

### 2.3 Befehle und Verhältnis zu `index build/query`

| Befehl | Zweck | Verhältnis zum Bestand |
|---|---|---|
| `dup scan <ordner>... --state S [--json F] [--report F]` | Katalog und Teilindizes anlegen oder ergänzen, dann gruppieren | schreibt Teilindizes in `OXIIDX02` (unverändertes Format); `index query S/part-0003.idx clip.mp4` funktioniert damit direkt |
| `dup report --state S [Schwellen]` | neu gruppieren ohne Dekodieren | liest nur Katalog und Teilindizes |
| `index merge -o alle.idx a.idx b.idx` | Teilindizes zusammenführen ohne neu zu hashen | neu als CLI, Logik existiert als `examples/reindex.rs` (Ergebnis byte-identisch zu `films-all-16.idx` geprüft [gelesen, technik.md 12]); Gegenstück zu `embed-index merge` |

`index build` und `index query` bleiben unverändert. Der Katalog ist eine eigene Datei im Zustandsordner (Vorschlag: JSON Lines je Datei,
mit Formatversion), weil `OXIIDX02` je Video nur Namen und Frame-Zahl trägt (Kopf und Videoliste [gelesen, `index.rs`]) und kein Platz für
Größe, Codec oder Dauer ist. Das Indexformat bleibt so stabil.

### 2.4 Ausgabeformat (Skizze)

```json
{
  "format": "oxiframe-dup/1",
  "config": {"max_distance": 31, "min_quality": 50, "seconds_per_hash": 1.0, "align": [2.0, 5.0, 3], "min_coverage": 0.9},
  "groups": [{
    "id": 1,
    "suggested_keep": "filme/a_1080p.mkv",
    "decided_by": "resolution",
    "members": [
      {"path": "filme/a_1080p.mkv", "size": 4400000000, "codec": "hevc", "width": 1920, "height": 1080, "duration": 6012.4, "video_kbps": 5800,
       "audio": [{"codec": "eac3", "channels": 6, "rate": 48000, "lang": "eng", "kbps": 640}], "subtitles": [], "tracks_checked": true},
      {"path": "alt/a_720p.mp4", "edge": {"class": "K3", "coverage_a": 0.98, "coverage_b": 0.97, "offset": 0.0, "speed": 1.0, "segments": 3}, "dispensable": false,
       "audio": [{"codec": "aac", "channels": 2, "rate": 48000, "lang": "eng"}, {"codec": "aac", "channels": 2, "rate": 48000, "lang": "fra"}],
       "subtitles": [{"format": "mov_text", "lang": "deu", "sdh": true}], "tracks_checked": true}
    ],
    "status": "conflict",
    "union_tracks": {"audio": ["eng", "fra"], "subtitle": ["deu"]},
    "needs_decision": [{"path": "alt/a_720p.mp4", "only_here": {"audio": ["fra"], "subtitle": ["deu:sdh"]}}],
    "warnings": []
  }],
  "relations": [{"class": "K4", "contained": "clips/trailer.mp4", "in": "filme/a_1080p.mkv", "coverage_contained": 0.96, "range_in": [512.0, 650.0]}],
  "unchecked": [{"path": "alt/b.avi", "reason": "unsupported:container"}]
}
```

Der Markdown-Bericht zeigt dieselben Daten als Tabelle je Gruppe, sortiert nach eingespartem Platz (Summe der Größen der entbehrlichen Dateien); Konfliktgruppen stehen in einem eigenen Abschnitt „Entscheidung nötig“
und zählen nicht zum eingesparten Platz.

### 2.5 Ton- und Untertitelspuren (neu, aus Entscheidung 2)

**Was die Kette heute von Spuren weiß [gelesen, `crates/oxiframe-video/src/`].** Der Demuxer liefert nur den ersten Videostrom (`Track`, `demux.rs`);
eine Spurliste gibt es nirgends. Je Container:

| Container | schon gelesen (für die Startzeit der Datei) | nicht gelesen |
|---|---|---|
| MP4/MOV (`mp4.rs`) | je `trak`: Handler (`hdlr`, z. B. `soun`), Zeitskala (`mdhd`), Edit-List (`light_trak`); Zahl und Art der Spuren sind damit ableitbar | Sprache (`mdhd`-Feld, `elng`), Sample-Eintrag `stsd` von Tonspuren (Codec-FourCC, Kanäle, Samplerate; `stsd` wird nur für `vide` ausgewertet), Bitrate, Untertitelformat, `tkhd`-Flags (enabled/default) |
| Matroska (`mkv.rs`) | je `TrackEntry`: Spurnummer und `TrackType` (Konstanten `TRACK_NUMBER`, `TRACK_TYPE`); Codec-ID nur für die erste Videospur | Sprache, `Channels`/`SamplingFrequency`, `CodecID` der Ton-/Textspuren, `FlagDefault`/`FlagForced`, `Name` (keine Konstanten dafür in `mkv.rs`) |
| MPEG-TS (`mpegts.rs`) | PMT: `stream_type`, PID und `es_info`-Länge **jedes** Eintrags (die Schleife läuft über alle Ströme), davon wird nur der erste Videostrom behalten | Ton-/Untertitel-Ströme (Typen), Deskriptoren in `es_info` (z. B. Sprache), Kanäle/Samplerate (stehen im Ton-ES selbst) |
| MPEG-PS/VOB (`mpegps.rs`, `pes.rs`) | nur Stream-ID `0xE0..=0xEF` (Video) wird ausgewertet | Private Stream 1 (`0xBD`: AC-3/DTS/LPCM und Untertitelbilder der DVD, Unter-ID im PES-Nutzdatenanfang), MPEG-Audio `0xC0..=0xDF`; Sprachzuordnung steht in der DVD-IFO, nicht im Programmstrom |
| MXF (`mxf.rs`) | Kopf: „Audio, Daten und alle anderen Essence-Elemente werden nie gelesen“; Data Definition `Picture` wird geprüft (`DATADEF_PICTURE`), `Sound` hat keine Konstante | alle Tonspuren (Zahl, Kanäle, Samplerate stehen in den Sound-Descriptoren der Header-Metadaten); Untertitel in MXF sind selten |

Fazit [gelesen]: Die Spurart ist in MP4 und MKV schon im Lauf sichtbar, alles andere (Codec, Kanäle, Sprache, Flags) muss **zusätzlich gelesen werden**; in TS,
PS und MXF ist der Aufwand höher, in PS/VOB ist die Sprache ohne die IFO-Datei nicht zu erhalten. Ob eine bestimmte reale Datei die Angaben vollständig enthält, ist
nicht geprüft.

**Katalogfelder je Datei [Festlegung]** (nur Containermetadaten, **kein Audio wird dekodiert**):

- `audio[]`: `codec` (z. B. aac, ac3, eac3, dts, truehd, flac, opus, mp3, pcm), `channels`, `rate`, `lang` (ISO 639-2/B, auf drei Buchstaben normalisiert,
  fehlend oder `und` = „unbekannt“), `kbps` (nur wenn der Container sie nennt oder sich aus Paketgrößen durch Dauer bilden lässt, sonst leer), `default`,
  Art `commentary`/`visual_impaired`, soweit der Container es kennzeichnet.
- `subtitles[]`: `format` (Text: srt/subrip, ass/ssa, webvtt, mov_text; Bild: pgs, vobsub/dvd_subpicture, dvb), `lang`, `forced`, `sdh`
  (hearing impaired), `default`.
- `tracks_checked`: `true` (Spurliste vollständig gelesen) oder `false` mit Grund (`unsupported:<grund>` der Datei, oder Container ohne Spurlesen in Version 1).
  Ohne diese Angabe darf der Bericht nie „entbehrlich“ schreiben.
- Katalogversion erhöhen; ältere Kataloge ohne Spurfelder gelten als `tracks_checked: false` (Nachlesen billig, kein Neu-Hashen: nur der
  Containerkopf wird noch einmal gelesen).

**Vergleichsschlüssel.** Zwei Spuren „entsprechen“ sich, wenn Art, normalisierte Sprache und Kennzeichen (`forced`, `sdh`, `commentary`) gleich sind. Das ist
ein Schlüssel, **kein Inhaltsvergleich**: Zwei Spuren `eng` können verschiedene Synchronisationen sein (Kinomix, Director’s Cut-Ton), zwei `und`-Spuren gar nichts miteinander zu tun
haben. Der Bericht sagt das ausdrücklich; Spuren ohne Sprache werden nie als Entsprechung gezählt, sondern einzeln als „nicht zuordenbar“ aufgeführt. Untertitel in Bildformat (PGS)
und Textformat derselben Sprache gelten als Entsprechung mit Hinweis auf den Formatunterschied.

**Nicht in Version 1: Ton-Fingerprint.** Ob die **Tonspur inhaltlich** gleich ist (gleiche Synchronisation, gleicher Mix, keine Verschiebung), erfordert
Dekodieren von Audio und einen Fingerprint ([Work.md](../Work.md): Chromaprint für exakt gleichen Ton, CLAP für ähnlichen Ton; beides dort nur als Plan, hier nicht
geprüft, und die Kette hat keinen Audiodekoder). Wenn der Nutzer Tonspuren inhaltlich vergleichen will, wäre das eine **spätere Stufe 6**
(neuer Dekoderpfad, Aufwand L, [geschätzt]); sie braucht erst eine eigene Messung auf Testmaterial.

**WASM.** Der Spur-Teil des Demuxers (Köpfe lesen, nur Bytes über `ByteSource`) bleibt in `oxiframe-video` und hängt nicht an Dateizugriff, bleibt also WASM-fähig; wie bei
Video wird nur gelesen, was der Container-Kopf hergibt. Die Regeln (Schlüssel, Dominanz, Konflikt, Vereinigungsmenge) sind reine Logik und kommen nach
`oxiframe-core::dup` zusammen mit der Fassungswahl. Ob die Spurlesung die Fuel-Kosten einer `index`-Operation merklich ändert: nicht geprüft.

## 3. Algorithmus

### 3.1 Bitgleiche Dateien zuerst

Gruppierung nach Dateigröße; nur bei gleicher Größe eine Prüfsumme über den ganzen Inhalt (FNV-1a-128 gibt es schon für die `model_id`
des Embedding-Index [gelesen, technik.md 8]; eine Prüfsummen-Crate ist heute keine Abhängigkeit [gelesen, `Cargo.toml`]), bei gleicher Prüfsumme
Byte-Vergleich. Von jeder K1-Gruppe wird **nur eine Datei dekodiert**; das spart den teuersten Schritt (Abschnitt 4). Die K1-Mitglieder erben
die Kanten ihres Vertreters.

### 3.2 Kandidaten aus dem PDQ-Index (Selbstabgleich)

- Jede Datei wird einmal mit 1 Hash/s gehasht und mit Qualität >= 50 indexiert (Defaults `MatchConfig` 31/50 [gelesen, `matching.rs`]).
- Die Frames jedes Videos liegen im Index (`Index::frame(id)`, IDs eines Videos werden beim Aufbau hintereinander angehängt [gelesen,
  `IndexBuilder::add_video`]; dass `from_parts` die Reihenfolge hält: nicht geprüft). Der Selbstabgleich fragt diese Frames gegen alle
  Teilindizes ab, **ohne erneut zu dekodieren**. Treffer auf das eigene Video werden verworfen.
- Kandidat ist ein Paar, wenn einer der beiden Anteile (`query_in_target`, `target_in_query`) >= 0,1 ist (Default `--min-share` [gelesen]).
  Großzügig, damit K4 nicht verloren geht; die Strenge liegt in 3.3.
- **Phase:** Index und Anfrage haben beide 1 s Abstand. Für Clip gegen Film kostet das viel (Clip-Recall 0,49 statt 0,66, Align-Recall `copy`
  0,469 statt 0,984 [gemessen, kalibrierung.md 11.2 (A) gegen (C)]). Für **Vollduplikate mit gleichem Anfang** ist der Phasenfehler
  vermutlich klein, weil beide Fassungen bei 0, 1, 2 s abgetastet werden (vPDQ nimmt jeden N-ten Frame [gelesen, technik.md 2]); bei 29,97 gegen
  25 fps oder abgeschnittenem Vorspann wandert die Phase. Das ist **nicht gemessen** und die wichtigste Frage für Stufe 0 und 1. Rückfall, falls
  der Verlust groß ist: K4-Verdachtsfälle (ein Anteil zwischen 0,1 und 0,9) mit dichterer Anfrage (0,2 s) neu hashen; das hob Align-Recall `copy`
  von 0,469 auf 0,891 [gemessen, 11.2 (B)] und kostet 5-fache Hash-Zeit nur für diese Dateien.
- **Entschieden nach Stufe 0 (Planänderung, Nutzer 2026-12-26): die dichte 0,2-s-Anfrage ist die Regel für die Bestätigung**, nicht nur ein Rückfall.
  Kandidaten kommen aus dem 1-s-Index, die Bestätigung rechnet die **kürzere** Datei jedes Kandidatenpaars mit 0,2 s Abstand (Stufe 0: PAL-Tempo
  19,4 % auf 77,5 % Recall [gemessen, 7a]). Der Index bleibt bei 1 s. Umgesetzt und gemessen in Stufe 1 (7b).

### 3.3 Bestätigung per Alignment und Kantenklassen

Für jedes Kandidatenpaar (kürzere Datei als Anfrage) Alignment mit den Defaults Toleranz 2 s / `max_gap` 5 s / `min_matches` 3 [gelesen,
`AlignConfig`; `max_gap` 5 aus kalibrierung.md 10]. Daraus [Festlegung, Startwerte, in Stufe 0/1 zu prüfen]:

- **Abdeckung** je Seite = Anteil der verwertbaren Frames (Qualität >= 50) dieser Datei, die in einem Segment liegen. Mehrere Segmente zählen
  zusammen, wenn ihr Versatz innerhalb der Toleranz übereinstimmt (bzw. eine gemeinsame Tempogerade bilden); an Szenenwechseln fehlen bei
  echtem Material 4 bis 5 s Treffer [gelesen, technik.md 6], ein Vollduplikat kann also in mehrere Segmente zerfallen.
- **Vollduplikat (K2/K3):** Abdeckung beider Seiten >= 0,9, ein durchgehender Versatz (oder Tempo aus der Liste 25/23,976, 25/24, 30/25,
  1001/1000 und Kehrwerte), Dauerverhältnis nach Tempokorrektur 0,97 bis 1,03.
- **Enthalten (K4):** Abdeckung der kürzeren Seite >= 0,9, der längeren < 0,9.
- **Schnittfassung (K4, neu in Stufe 1):** die Hauptgerade deckt die kürzere Seite < 0,9, alle Segmente gleicher Steigung (auch mit anderem Versatz,
  also vor und nach einem herausgeschnittenen Stück) decken sie >= 0,9. Nur Beziehung, nie gruppiert.
- **Überlappung (K4, schwach):** beide < 0,9, gemeinsames Segment >= 30 s; nur im Bericht, Abschnitt „Beziehungen“.
- **Verändert (neu, aus Entscheidung zu Frage 8):** Abdeckung wie Vollduplikat, aber der Median der Hamming-Distanz der ausgerichteten Frame-Paare
  liegt über 16 [Festlegung, vorab, halbe Trefferschwelle, nicht an Daten angepasst]: Beziehung „verändert (z. B. Logo)“, **nie entbehrlich, nie in
  einer Gruppe**. Das Maß läuft über die gröbere der beiden Frame-Listen (sonst wäre jede dichte Anfrage gegen den 1-s-Index nur wegen des Zeitabstands
  „verändert“; siehe 7b, dort als Korrektur des Maßes nach dem ersten Lauf gekennzeichnet).
- **Standbild/Diashow/leer/zu kurz:** Dateien, bei denen >= 90 % der aufeinanderfolgenden verwertbaren Frames höchstens 4 Bit auseinanderliegen,
  haben keine verwertbaren Frames (Schwarzbild) oder weniger als 3 verwertbare Frames, werden **nie gruppiert**; sie stehen als „nicht geprüft“ mit
  Grund (`static_image`, `no_usable_frames`, `too_few_frames`) im Bericht, Standbilder zusätzlich als Warnung [Festlegung].
- **Randtoleranz der Abdeckung 0,5 s [Festlegung]:** Frames höchstens 0,5 s außerhalb des ersten oder letzten Treffers eines Segments zählen als
  abgedeckt. **Ehrlicher Vermerk:** Der Wert stammt aus der Stufe-0-Diagnose (7a, Randtoleranz-Tabelle: 0,5 s und 1 s ergaben dort fast dasselbe),
  nicht aus einer vorab blind gewählten Annahme; er gilt in Stufe 1 als fest und wird dort nicht nachjustiert.
- Alles darunter: verworfen (z. B. gleicher Studio-Vorspann, Schwarzbilder, Serienintro).

Warum Abdeckung statt Anteil: Der Anteil `min_share` zählt Frames mit irgendeinem Treffer, auch über verstreute Szenen; die Abdeckung verlangt
einen zeitlich zusammenhängenden, gleichgerichteten Abschnitt. Auf Clip-Ebene gab das Alignment bei d <= 31 **0 falsche Segmente auf 3 480
Negativen** [gemessen, kalibrierung.md 9.6 und 10]; bei d <= 80 treten die ersten falschen Segmente auf [gemessen, 9.6]. Deshalb bleibt d <= 31.
d <= 47 ist für K1 bis K3 unnötig (Trefferquote gesättigt) und erst als Option für den K4-Rückfall mit dichter Anfrage sinnvoll (Clip-Recall +4
bis +7 Punkte bei 1-s-Index, FPR weiter 0 [gemessen, 11.4]).

### 3.4 Gruppenbildung, Transitivität und ihr Risiko

- **Union-Find** über K1- und Vollduplikat-Kanten, nicht über K4. Ergebnis sind Zusammenhangskomponenten.
- **Risiko:** Transitivität verkettet: A gleicht B, B gleicht C, aber A nicht C. Bei Vollduplikaten mit Abdeckung >= 0,9 auf beiden Seiten ist
  eine echte Kette selten (wenn A und C je 90 % von B decken, überschneiden sie sich in mindestens 80 % von B) [Rechnung]; gefährlich sind
  fehlerhafte Kanten (Standbilder, lange Schwarz- oder Titelsequenzen, Diashows, Serien mit gleichem Material).
- **Gegenmittel [Festlegung]:** (1) **Sternprüfung:** Nach Wahl der Fassung zum Behalten muss jedes Mitglied eine **direkte**
  Vollduplikat-Kante zu ihr haben (Alignment wird für fehlende Paare nachgerechnet). Mitglieder ohne direkte Kante fallen aus der Gruppe
  und erscheinen als „nur transitiv verbunden, bitte prüfen“, nie als entbehrlich (Entscheidung nach Stufe 0: **die Sternprüfung bleibt; ausgeschlossene
  Mitglieder werden im Ergebnis ausgewiesen**, Feld `transitive_only` der Gruppe, nicht stumm entfernt; sie kostet bei lückenhaften Kanten Recall, 7a). (2) Gruppen mit mehr als 20 Mitgliedern bekommen eine
  Warnung (Verdacht auf Standbild- oder Vorspannmaterial) [Festlegung]. (3) Frames mit Qualität < 50 zählen nicht (schützt vor
  Schwarzbildern; ohne Filter FPR cross 0,0098 bei PDQ-Qualität 0 [gemessen, kalibrierung.md 5]).
- Die Sternprüfung macht das Ergebnis von der Fassungswahl abhängig; das ist gewollt: „entbehrlich“ heißt genau „direkt als gleich mit der
  behaltenen Fassung belegt“.

### 3.5 Optional: Embedding-Weg für K5 (nicht Version 1)

Für Dateien ohne PDQ-Gruppe, auf Wunsch: SigLIP mit wenigen Frames je Datei (z. B. 1 je 10 s) als Kandidatenstufe, Bestätigung mit Alignment
(Toleranz 3, `max_gap` 5, `min_matches` 3 [gemessen als beste Embedding-Konfiguration, kalibrierung.md 5]), Schwelle 0,905 und `min_share` >= 0,3
gegen `samefilm` [gemessen, 3 und 5]. Ergebnis nur als eigene Klasse „ähnlich, verändert (K5)“, nie automatisch entbehrlich. Die X-CLIP-Kaskade
ist beendet und kommt dafür nicht in Frage ([plan-xclip-filter.md](plan-xclip-filter.md) Abschnitt 13).

### 3.6 Fehlalarmrate: was belegt ist und was nicht

- **Belegt** (4 Filme, 3 animiert, nur Kinomaterial; [kalibrierung.md](kalibrierung.md) 7 und 9.8): Clip gegen Film bei d <= 31 / `min_share` 0,1
  Clip-FPR 0 mit 95-%-Obergrenze 0,0011 [gemessen, 9.4]; Frame-FPR cross 0 bis d <= 56 [gemessen, 9.3]; Alignment 0 falsche Segmente auf
  3 480 Negativen [gemessen, 9.6]. LOFO-Stabilität nicht erfüllt (4 Bit) [gemessen, 9.4].
- **Nicht belegt:** Paare **Datei gegen Datei** in einem Bestand. Mit N Dateien gibt es N(N-1)/2 Paare: rund 5·10^5 bei 1 000, 5·10^7 bei
  10 000 Dateien [Rechnung]. Eine Paar-FPR in der Größe der gemessenen Obergrenze (1,1e-3) wären 550 bzw. 55 000 falsche Kandidaten [Rechnung]; die
  Messung schließt das nicht aus, sie zeigt nur kein Gegenbeispiel. Die Abdeckungsregel (3.3) senkt das vermutlich stark, ist aber ungemessen.
- **Material mit Wiederholungen** (Serien, Intros, Werbung) ist im Korpus nicht vertreten; dort sagt [kalibrierung.md](kalibrierung.md) 2 selbst,
  dass das FPR-Ziel nicht übertragbar ist.
- Folge: Stufe 0 misst Paare Datei gegen Datei auf dem Korpus, Stufe 1 auf Volllängen-Fassungen, Stufe 4 mit Stichprobe auf echtem Bestand.
  Bis dahin steht im Bericht „Schwellen auf 4 Filmen gemessen“.

## 4. Skalierung

### 4.1 Annahmen und Rechnung

**Annahme [Festlegung; vom Nutzer als Default bestätigt, Ordner noch unbekannt, Frage 1]:** Filmbestand, im Mittel 1 h je Video, 1 Hash/s, alle Frames über Qualität 50
(Obergrenze). Alle Zahlen dieser Tabelle sind **[Rechnung]** aus den genannten Messwerten, keine Messung.

| Größe | 1 000 Videos | 10 000 Videos | 100 000 Videos | Grundlage |
|---|---|---|---|---|
| Frames im Index | 3,6·10^6 | 3,6·10^7 | 3,6·10^8 | 3 600 je Video |
| Indexdatei | rund 0,46 GB | rund 4,5 GB | rund 45 GB | 126 Byte je Frame + 4,2 MB fest [gemessen, technik.md 5]; 36 Mio. Hashes: 4,4 GB [gemessen, technik.md 9] |
| RAM beim Aufbau in einem Stück | rund 0,7 GB | rund 6,6 GB | rund 66 GB | 6,6 GB Spitze bei 36 Mio. Hashes [gemessen, technik.md 9] |
| Hashen (CPU) | rund 150 CPU-h | rund 1 500 CPU-h | rund 15 000 CPU-h | 443 s Nutzer-CPU für 2 923 s Film (4 Filme, 1 s, seriell) = 0,15 CPU-s je Videosekunde [gemessen, kalibrierung.md 11.1] |
| Hashen (Wand, 6 Kerne) | rund 1 Tag | rund 10 Tage | rund 100 Tage | CPU / 6, ideale Verteilung |
| Selbstabgleich, alle Frames | rund 1,4 CPU-h | 6 bis 17 CPU-Tage | nicht tragbar | Anfrage Radius 31: 0,4 ms bei 1 Mio., 14 bis 41 ms bei 36 Mio. Hashes [gemessen, technik.md 5 und 9, Zufallsdaten]; je Anfrage etwa linear in der Indexgröße |
| Selbstabgleich, 64 Stichprobenframes je Video | rund 1,5 CPU-min | 2,5 bis 7,3 CPU-h | 250 bis 730 CPU-h | wie oben, 64 Anfragen je Video |

Folgerungen:

- **Das Hashen dominiert** in jeder Staffel. Daher: K1 nur einmal dekodieren (3.1), Katalog mit Pfad/Größe/Änderungszeit für inkrementelle
  Läufe, mehrere Videos gleichzeitig (bei `index build` schon umgesetzt: Wand 1,78-fach [gemessen, offen.md Abschnitt 2, Performance Stufe 1]).
- **Bis 1 000 Videos** reicht der heutige Index ohne Umbau, auch mit vollem Selbstabgleich.
- **Ab 10 000** braucht die Kandidatenstufe Stichproben (64 Frames je Video, über die Dauer verteilt, höchste Qualität) [Festlegung]. Teilkopien
  bleiben auffindbar, weil die kürzere Datei die Anfrage stellt: Ein Clip unter 64 s fragt alle seine Frames ab.
- **100 000** Videos: Hash-Zeit und Index (45 GB, Anfragezeit linear in der Größe) sprengen einen Rechner mit 6 Kernen; Umbau des Index-Layouts
  (z. B. längere Blöcke für kleinere Eimer) wäre nötig und ist hier nicht geplant.
- Echte Daten liefern mehr Kandidaten als Zufallshashes ([technik.md](technik.md) 5: „bei echten Daten mit vielen ähnlichen Frames gibt es mehr
  Kandidaten“); die Anfragezeiten sind daher Untergrenzen.
- **Bestätigung:** `align` bildet alle Paare per Brute Force (O(n·m) [gelesen, technik.md 6]); 3 600 × 3 600 Frames = 1,3·10^7 Abstände, grob 0,1 s je
  Kandidatenpaar [geschätzt]. Bei einigen tausend Kandidatenpaaren sind das Minuten. Die 50-Mio.-Paar-Grenze des Alignments [gelesen, technik.md 6]
  kann bei Standbild-Material greifen; dann wird das Paar als „nicht prüfbar“ gemeldet statt verworfen.

### 4.2 Aufbau in Teilen, Zusammenführen, inkrementell

- **Teilindizes:** `dup scan` schreibt je Lauf (oder je 10 Mio. Frames, rund 1,8 GB RAM beim Aufbau [Rechnung aus 6,6 GB / 36 Mio.]) einen neuen
  Teilindex `part-NNNN.idx`; vorhandene Teile bleiben unverändert (der Index ist unveränderlich [gelesen, technik.md 5]).
- **Inkrementell:** Neue Dateien werden gehasht und in einen neuen Teil geschrieben; der Selbstabgleich fragt die **neuen** Videos gegen alle
  Teile ab und zusätzlich die Stichprobenframes der alten Videos nur gegen den neuen, kleinen Teil. Das Zweite ist nötig, weil bei Stichproben
  ein langes neues Video einen alten kurzen Clip verfehlen kann, den nur der Clip selbst als Anfrage sicher findet (4.1); es kostet wenig, weil der
  neue Teil klein ist [Rechnung: Anfragezeit etwa linear in der Indexgröße]. Gelöschte oder geänderte Dateien werden im Katalog als
  ungültig markiert und bei Abfragen ausgefiltert; beim nächsten Zusammenführen fallen sie heraus.
- **Zusammenführen:** `index merge` (aus `examples/reindex.rs`), wenn mehr als z. B. 8 Teile vorliegen [Festlegung]; der Aufbau braucht dann RAM für
  den ganzen Index. Für Bestände über den RAM hinaus wäre ein Zusammenführen im Strom nötig (Tabellen je Block nacheinander); das ist
  [offen.md](offen.md) Abschnitt 5, Zeile „Skalierung PDQ-Aufbau in Teilen“, und gehört in Stufe 3 nur, wenn der Bestand es verlangt.
- **Gruppen inkrementell:** Union-Find wird bei `dup report` aus allen gespeicherten Kanten neu gebildet (Kanten sind klein, Neubildung in Sekunden
  [geschätzt]); Kanten werden im Zustandsordner abgelegt, damit nur neue Paare aligned werden.

## 5. Qualitätsmaß und Testdaten

### 5.1 Messgrößen [Festlegung]

- **Kantenebene:** Precision und Recall der Vollduplikat-Kanten gegen die Wahrheit (Paare derselben Gruppe), getrennt nach Klasse K1 bis K4;
  K5-Paare zählen weder als Treffer noch als Fehler, werden aber berichtet (Bonus).
- **Gruppenebene:** B-Cubed-Precision und -Recall (je Datei: Anteil der Gruppenmitglieder, die richtig sind bzw. gefunden wurden) und Anteil exakt
  richtiger Gruppen. B-Cubed bestraft eine falsch zusammengelegte große Gruppe stärker als Paarzählung.
- **Sicherheitsmaß (wichtigstes):** Zahl der Dateien, die als **entbehrlich** markiert sind, aber kein Duplikat der behaltenen Fassung sind.
  Abnahme: 0 auf allen Testdaten. **Erweitert:** auch Dateien mit einer **Spur, die in der behaltenen Fassung fehlt** (nach Schlüssel 2.5), zählen als falsch-entbehrlich;
  ebenso jede Datei mit `tracks_checked: false`, die als entbehrlich markiert wird. Dazu: richtige Fassung behalten (Anteil Gruppen, deren Vorschlag der Wahrheit „beste Variante“ entspricht).
- **Intervalle:** Wilson wie in `src/eval.rs` (`wilson` [gelesen]), mit dem Hinweis, dass Paare derselben Gruppe nicht unabhängig sind; effektive
  Stichprobe ist die Zahl der Gruppen.

### 5.2 Vorhandene Testdaten (ohne Python, ohne ffmpeg in der CLI)

Im Arbeitsordner `/work/oxiframe/testdata/` [gezählt]:

- `corpus/manifest.tsv`: 1 206 Clips; 64 Basis-Clips (je Film 16, Längen 6, 15 und 30 s) zu je 18 Varianten, Spalte `group` = Basis-Clip.
  **Das ist schon ein Duplikatkorpus:** Die 18 Varianten einer Gruppe sind gleich lang und stammen vom selben Startpunkt, also K2/K3
  (copy, crf23/28/35, scale50, res360, fps15, pal, eq, noise, combo_c) und K5 (crop10/20, pad43, hflip, logo, combo_a/b). Dazu 48 `samefilm`-
  und 6 `synthetic`-Negative.
- **Überlappende Basis-Clips:** Innerhalb eines Films überschneiden sich Basis-Clips zeitlich (grob ausgezählt per `awk` über `manifest.tsv`:
  rund 27 Nachbarpaare, Überschneidung 0,6 bis 29 s) [gezählt, grob]. Das sind echte K4-Überlappungen mit bekannter Wahrheit und genau
  der Fall, an dem Transitivität scheitern würde.
- `corpus/pdq/` (1 206 Hash-Caches, 1 s) und `corpus-q02/pdq/`, `corpus-q05/pdq/` (je 1 206, 0,2 s bzw. 0,5 s) [gezählt]: **Stufe 0 braucht kein
  Dekodieren**; das Format liest `src/eval.rs` (`Corpus::load`, `parse_manifest` öffentlich; das Laden des Caches `cached_hash` ist privat und
  müsste freigegeben oder nachgebaut werden [gelesen]).
- `corpus/films-1s-aus.idx`, `films-all-aus.idx` u. a. (Filmindizes), `corpus/cache/emb/` (301 Embedding-Caches, 294 Clips in der Teilmenge
  `emb=1`) [gezählt]; die Embedding-Caches hängen an Pfad und Änderungszeit [gelesen, kalibrierung.md 7].
- `testdata/blender/` (4 Filme, CC-BY, 2,0 GB) als Ausgang für Volllängen-Fassungen.
- Wiederverwendbare Auswertung: `src/eval.rs` trennt Datenlieferant und Auswertung (`sweep_pairs`, `eval_align`, `wilson`, `write_csv`,
  `write_markdown` [gelesen, technik.md 12]); `parallel_map` für Threads.

**Lücke:** Der Korpus hat nur Clips von 6 bis 30 s; Vollduplikate in Spielfilmlänge, Fassungen mit verschobenem Anfang und abgeschnittenem
Abspann fehlen. **Erzeugung ohne Python:** ein Bash-Skript nach dem Muster von `scripts/make-corpus.sh` (Bash, ffmpeg/ffprobe, Coreutils/awk
[gelesen, technik.md 11]) erzeugt aus den 4 Filmen Volllängen-Fassungen: Remux in anderen Container, crf 23/35, 720p, 25 fps/PAL-Tempo, HEVC
(ob x265 im lokalen ffmpeg vorhanden ist: nicht geprüft), Anfang um 0,5 s und 3 s gekürzt, Abspann entfernt, Szene herausgeschnitten, eine bitgleiche
Kopie. ffmpeg ist dort Entwicklungswerkzeug wie beim Korpus, nicht Laufzeit der CLI. Wahrheit als TSV (`datei gruppe klasse beste`). **Entschieden (Frage 5):** ja, rund 30 Dateien unter `testdata/` (nicht im Git).

**Zusätzlich für Spuren (Entscheidung 2) [Festlegung]:** dasselbe Skript erzeugt Varianten mit **gleichem Bild und verschiedener Spurausstattung**
(ffmpeg mit `-c:v copy`, nur `-map` und Metadaten ändern, daher schnell und bildgleich): (1) ohne Ton; (2) Ton `eng` Stereo; (3) Ton `eng` plus zweite Tonspur `fra`
(aus derselben Quelle mit `-metadata:s:a:1 language=fra` neu beschriftet, Inhalt egal, weil nur Containerangaben geprüft werden); (4) Ton in anderem Codec/Kanalzahl
(AAC 2.0 gegen AC-3 5.1); (5) ein bis zwei Textuntertitel (selbst geschriebene SRT-Dateien, Sprachen `eng`, `deu`, eine mit `forced`/`sdh`-Kennzeichnung);
(6) Ton ohne Sprachangabe (`und`); (7) alles in MP4 **und** MKV (andere Container tragen Sprache anders), je eine Datei als MPEG-TS, soweit die Kette sie liest.
Dazu **Konfliktfälle** mit bekannter Wahrheit: 1080p-Fassung ohne Fremdsprache gegen 720p-Fassung mit `fra` und Untertitel; gleiche Spurmenge bei verschiedenem Bild;
Fassung mit mehr Spuren **und** besserem Bild (Dominanz). Wahrheits-TSV um die Spalte `tracks` (Mengen je Datei) und die erwartete `status` (`ok`/`conflict`)
erweitert. Grenze: Der Test belegt das Lesen der Containerangaben und die Regeln, **nicht** ob Dateien aus dem echten Bestand dieselben Angaben sauber tragen
(Stufe 4, Stichprobe).

## 6. Abgrenzung (Performance, WASM, Rechte, Forensik)

- **Performance** ist abgeschlossen ([plan-performance.md](plan-performance.md), Stufen 0 bis 5). Dieser Plan ändert keine Dekoderkette und
  keine Hashes; er nutzt die vorhandene Parallelität (mehrere Videos gleichzeitig, Teile je Film) und spart Arbeit nur durch Weglassen
  (K1 einmal dekodieren, inkrementell, Stichproben im Selbstabgleich).
- **WASM bleibt lauffähig:** Die neue reine Logik kommt nach `crates/oxiframe-core` (Vorschlag `dup.rs`): Kantenklassifikation aus Segmenten
  und Frame-Zahlen, Abdeckung, Union-Find, Sternprüfung, Wahl der Fassung aus übergebenen Metadaten. Ohne Datei- und mmap-Zugriff, damit sie für
  `wasm32-unknown-unknown` baut (Kern-Regel in `crates/oxiframe-core/src/lib.rs` [gelesen]). Optional eine neue JSON-Operation `dup_groups`
  im Stil von `index_query` (baut den Index je Aufruf im Speicher [gelesen, `api.rs`]); sie lohnt nur für kleine Bestände (Index im Speicher fest
  etwa 40 Mio. Fuel je Aufruf [gemessen, wasm-kern.md 7, zitiert in offen.md 3]). Ordnerscan, Katalog, Prüfsummen, Teilindizes und Bericht
  bleiben in `src/` (CLI). Die bestehenden sieben Operationen (`OPS` [gelesen]) bleiben unverändert.
- **Rechte** (später) braucht genau die K4-Beziehungen: „Datei A enthält Abschnitt X bis Y aus B, Dauer Z s“ ([Work.md](../Work.md) 8.5).
  Wiederverwendbar: Katalog, Teilindizes und inkrementeller Scan, Abdeckungsmaß, Kanten mit Zeitbereichen, Bericht im JSON-Format. Neu wäre
  dort ein Referenzbestand (eigenes Material) gegen einen Fremdbestand statt Selbstabgleich.
- **Forensik/Herkunft** (später, [Work.md](../Work.md) 8.2, 8.3 und Phase 6): wiederverwendbar sind die gerichteten Kanten („enthalten in“,
  Tempo, Versatz), die Dichte der Segmente (Lücken = eingefügt/entfernt) und der Graph aus Union-Find-Komponenten. Nicht übertragbar ist die
  Regel „beste Fassung“: Forensik sucht das **früheste** bzw. ursprüngliche Stück, nicht das hochwertigste; das bleibt dort eine eigene Regel.
- **Score (Phase 5, logistische Regression)** wird hier nicht vorweggenommen; die Kantenmerkmale (Abdeckung beider Seiten, Segmentzahl, Dichte,
  Tempo) werden aber im JSON gespeichert, damit sie später als Merkmale dienen können.

## 7. Stufenplan

Aufwand: **S** bis 2 Tage, **M** 3 bis 7 Tage, **L** mehr als eine Woche [geschätzt, alle Zeilen].

| Stufe | Ziel | Umfang | Abnahmekriterium | Aufwand | Abhängig von |
|---|---|---|---|---|---|
| **0** (ausgeführt 2026-12-26, Ergebnis in 7a: Kriterium bei 1 s / 1 s nicht erfüllt) | Taugen die vorhandenen Bausteine als Duplikatsuche? | Rust-Hilfsprogramm `examples/dup_stage0.rs` auf den Hash-Caches des Korpus (1 s und 0,2 s): Index über alle 1 206 Clips, Selbstabgleich, Alignment, Kanten nach 3.3, Union-Find, Sternprüfung; Wahrheit aus `group`, `transform` und den Zeitbereichen (`start`, `len`) für Überlappungen. Kein CLI-Umbau, kein Dekodieren | Bericht mit Kanten- und B-Cubed-Werten je Klasse, Zahl falsch-entbehrlicher Clips, Wirkung der Phase (1 s gegen 0,2 s Anfrage), Wirkung der Sternprüfung auf die überlappenden Basis-Clips. Festlegung vorab: weiter zu Stufe 1, wenn K2/K3-Kantenrecall >= 0,95 bei 0 falsch-entbehrlichen; sonst Ursachen klären (Phase, Abdeckungsschwelle) vor dem Bau | S | nichts (Daten liegen vor) |
| **1** (umgesetzt 2026-12-26, Ergebnis in 7b: Kern fertig, 0 falsch-entbehrlich, Volllängen-Kriterium nicht erfüllt) | Kernlogik und Volllängen-Beleg | `oxiframe-core::dup` (Kanten, Abdeckung, Union-Find, Sternprüfung, Fassungswahl **mit Spurschlüssel, Dominanz und Konflikt**) mit Einheitentests aus synthetischen Hashes und synthetischen Spurlisten; Skript für Volllängen-Fassungen **inkl. Spurvarianten** (5.2); Auswertung darauf | Kern baut für `wasm32-unknown-unknown`; Tests grün; auf den Volllängen-Fassungen alle K1 bis K3 gruppiert, K4 als Beziehung, 0 falsch-entbehrlich (inkl. Spurregel), richtige Fassung in allen Gruppen ohne Konflikt, **Konfliktfälle als `conflict` mit richtigem `only_here`**; Phasenverlust bei gleichem und verschobenem Anfang gemessen | M (+ S für Spurlogik und Skript) | Stufe 0 bestanden; Plattenplatz und CPU-Stunden für die Fassungen (Entscheidung 5: ja) |
| **2** | Benutzbare CLI | `dup scan`, `dup report`, `index merge`; Katalog, K1-Prüfung, Metadaten aus `Track`, **Spurlesung je Container in `oxiframe-video` (neue Funktion neben `open`, ändert `Track` und die Dekodierkette nicht; Reihenfolge: MP4 und MKV zuerst, dann TS und PS, MXF zuletzt oder „nicht geprüft“)**, JSON und Markdown, Ablehnungen als „nicht geprüft“ | Golden-Test des JSON auf einem kleinen Testordner (vorhandene `testdata/*.mp4`, `reenc.mkv`, Kopie einer Datei **und die Spurvarianten**); zweiter Lauf hasht nichts neu; Bericht byte-gleich bei 1 und n Threads; bestehende Tests unverändert grün; Spurlesung gegen `ffprobe` der Testdateien verglichen (Entwicklungswerkzeug, nicht Laufzeit) | M (+ M für Spurlesung, MXF/PS-Anteil nur auf Wunsch) | Stufe 1 |
| **3** | Große Bestände | Teilindizes nach Größe, Stichproben im Selbstabgleich, inkrementelle Kanten, Messung mit synthetischen 10 bis 40 Mio. Frames (wie `bench`-Tests) | Messwerte für Selbstabgleich und RAM gegen die Rechnung in 4.1; inkrementeller Lauf mit 1 % neuen Dateien unter 5 % der Vollzeit [Festlegung] | M bis L | Stufe 2; **Umfang hängt an der Bestandsgröße** (bei unter 2 000 Videos entfallen große Teile) |
| **4** | Echter Bestand | Bestandsscan (Formate, [offen.md](offen.md) Abschnitt 1) und Duplikatlauf auf dem Filmordner des Nutzers, nur Bericht; Stichprobe von 50 Gruppen und 50 Beziehungen von Hand geprüft | gemessene Precision auf der Stichprobe mit Intervall; 0 falsch-entbehrlich in der Stichprobe; Liste der Ablehnungsgründe mit Zahl; ggf. neue Schwellen als Vorschlag (Defaults erst nach Nutzerentscheid) | M | **Filmordner und Bestandsscan des Nutzers**; Stufe 2 |
| **5** | K5 (optional) | Embedding-Weg nach 3.5 für Dateien ohne Gruppe, mit Stichprobenframes | auf dem Korpus K5-Recall und `samefilm`-Fehler gemessen; Entscheidung des Nutzers | L | Befund aus Stufe 4 (gibt es K5 im Bestand?) |

Vom Bestand des Nutzers hängen ab: **Stufe 4 ganz**, **Stufe 3 im Umfang**, **Stufe 5 im Nutzen**. Stufen 0 bis 2 laufen ohne ihn.
Der Ordner ist noch unbekannt; Stufe 4 und der Bestandsscan dürfen auf dem Filmordner laufen, sobald der Nutzer ihn nennt (Entscheidung 1). Nach Stufe 5, nur auf
Wunsch: **Stufe 6, Ton-Fingerprint** (2.5), Aufwand L [geschätzt].

**`unsupported:`-Dateien und Spuren.** Wird eine Datei abgelehnt (Bild nicht lesbar), sind auch ihre Spuren nicht bekannt: `tracks_checked: false`, im Bericht „nicht geprüft: Bild
und Spuren“. Sie kann nie als Mitglied einer Gruppe oder als entbehrlich auftreten, weil auch ihr Bild fehlt; die Warnung an Gruppen in der Nähe (gleicher Titel im
Dateinamen) ist nicht Teil von Version 1. Ein Sonderfall: Die Spurlesung kann scheitern, obwohl das Bild lesbar ist (z. B. MXF-Descriptor nicht lesbar). Dann steht die
Datei in der Gruppe, aber mit `tracks_checked: false`; sie ist **nie entbehrlich** und eine Gruppe mit einer solchen Datei ist höchstens `conflict`/„Spuren nicht geprüft“.

## 7a. Stufe 0: Ergebnis

Stand 2026-12-26. Alle Zahlen **[gemessen]** am Korpus (Clip gegen Clip), außer wo **[gerechnet]** steht (Summen, Quotienten, Wilson-Intervalle aus den gemessenen Zählern). Programm: `examples/dup_stage0.rs`; kein Dekodieren, kein CLI-Umbau.

**Reproduktion** (Lauf je Zeile unter 4 s; `uptime` zu Beginn der Läufe: Last 1,8 bis 2,1 bei 6 Kernen, 3 Threads, 14:25 Uhr):

```sh
CARGO_TARGET_DIR=/work/ahornblatt-target cargo build --release --example dup_stage0
T=/work/oxiframe/testdata; B=/work/ahornblatt-target/release/examples/dup_stage0
# CORPUS INDEX_PDQ QUERY_PDQ [JOBS]; DUP_MARGIN = Randtoleranz der Abdeckung in s (Vorab-Wert 0)
$B $T/corpus     $T/corpus/pdq     $T/corpus/pdq     3   # (A) Index 1 s, Anfrage 1 s
$B $T/corpus     $T/corpus/pdq     $T/corpus-q02/pdq 3   # (B) Index 1 s, Anfrage 0,2 s
$B $T/corpus-q02 $T/corpus-q02/pdq $T/corpus-q02/pdq 3   # (C) Index 0,2 s, Anfrage 0,2 s
DUP_MARGIN=0.5 $B ...                                      # nachträgliche Diagnose, siehe unten
```

### Was gerechnet wurde

Index über alle 1 206 Clips (Qualität >= 50), je Clip eine Anfrage gegen den Index (nur die kürzere Datei fragt; `min_share` 0,1, d <= 31, Alignment 2 / 5 / 3), Abdeckung beider Seiten, Kanten nach 3.3, Union-Find über Vollduplikat-Kanten, Sternprüfung. Schwelle 0,9 stand vorab fest. **Wahrheit:** gleicher Quellbereich (Film, `start`, `len`; Bereiche mit gegenseitiger Überdeckung >= 90 % gelten als derselbe Inhalt: 1 Zusammenlegung, `sintel-b07` und `sintel-b11`, beide 131,3 s + 6 s). Auswertungsmenge E: die 742 Clips der Varianten K2 (copy, crf23/28/35) und K3 (scale50, res360, fps15, pal, eq, noise, combo_c), dazu je 2 Fassungen der 16 `samefilm`-Fenster und die 6 synthetischen Clips (Einzelgruppen); 85 Inhalte. Die 464 K5-Clips (crop10/20, pad43, hflip, logo, combo_a/b) zählen auf Kantenebene weder als Treffer noch als Fehler (Bonus). K1 (bitgleich) kommt im Korpus nicht vor und ist nicht gemessen.

Drei Phasen-Konfigurationen: **(A)** Index 1 s, Anfrage 1 s (Plan-Default); **(B)** Index 1 s, Anfrage 0,2 s (Rückfall aus 3.2 für alle Paare statt nur für Verdachtsfälle); **(C)** Index 0,2 s, Anfrage 0,2 s (Obergrenze, 5-fache Hash-Zeit und Indexgröße).

### Hauptergebnis (Abdeckungsschwelle 0,9, Randtoleranz 0: so wie im Plan vorab festgelegt)

| Messgröße | (A) 1 s / 1 s | (B) 1 s / 0,2 s | (C) 0,2 s / 0,2 s |
|---|---|---|---|
| Kandidatenpaare | 7 151 | 8 927 | 9 392 |
| Kantenrecall K2 (copy, crf*) | 410/416 = 98,6 % | 342/416 = 82,2 % | 416/416 = 100 % |
| Kantenrecall K3 | 2 185/3 241 = 67,4 % | 2 574/3 241 = 79,4 % | 3 173/3 241 = 97,9 % |
| **Kantenrecall K2+K3** [Wilson 95 %, Paare abhängig] | **2 595/3 657 = 71,0 %** [69,5; 72,4] | **2 916/3 657 = 79,7 %** [78,4; 81,0] | **3 589/3 657 = 98,1 %** [97,6; 98,5] |
| Kantenprecision (Vollduplikat-Kanten) | 2 595/2 595 = 100 % | 2 916/2 916 = 100 % | 3 589/3 589 = 100 % |
| falsche Vollduplikat-Kanten (inkl. K5-beteiligt) | 0 | 0 | 0 |
| K4 „enthalten“ als Beziehung gemeldet (Recall; Precision der Meldungen) | 470/1 694 = 27,7 %; 470/533 | 818/1 694 = 48,3 %; 818/903 | 1 521/1 694 = 89,8 %; 1 521/1 600 |
| B-Cubed-Precision / -Recall (E, Union-Find) | 100 % / 74,0 % | 100 % / 89,4 % | 100 % / 98,4 % |
| B-Cubed nach Sternprüfung | 100 % / 74,0 % | 100 % / 85,0 % | 100 % / 98,4 % |
| Inhalte exakt richtig gruppiert (von 85) | 31 (nach Stern 31) | 75 (nach Stern 64) | 81 (nach Stern 81) |
| **falsch-entbehrlich** (anderer Inhalt), Vorschlag der behaltenen Fassung | **0** von 615 (ohne Stern) / 609 (mit) | **0** von 608 / 579 | **0** von 686 / 683 |
| falsch-entbehrlich, jede Fassung einmal als behaltene (Summe aller Wahlen) | 0 / 0 | 0 / 0 | 0 / 0 |
| K5-Variante als entbehrlich (ohne / mit Stern), Vorschlag | 26 / 20 | 19 / 11 | 33 / 30 |
| Komponenten mit gemischten Inhalten | 0 von 222 | 0 von 148 | 0 von 183 |
| Wand (3 Threads, gesamt) / Spitzen-RAM | 0,3 s / 16 MB | 1,0 s / 25 MB | 3,4 s / 48 MB |

Die behaltene Fassung ist hier ohne Qualitätsdaten gewählt (längste Dauer, dann Frames, dann Name, nur K2/K3-Clips), weil die Hash-Caches keine Auflösung und Bitrate tragen; Sicherheitsmaß „jede Fassung einmal“ deckt deshalb jede mögliche Wahl ab. „K5-Variante als entbehrlich“: ausschließlich die Variante **logo** (gleicher Inhalt, Logo eingeblendet); sie wird vom Alignment als Vollduplikat gelesen, nach Plan 1 aber nur „teilweise erwünscht“. Nach der strengen Lesart von 5.1 („Datei ist kein Duplikat der behaltenen Fassung“) wären das 20, 11 bzw. 30 falsch-entbehrliche Dateien; nach der Lesart „Logo darf durchrutschen“ (Plan 1, Grenzfälle) sind es 0. **Das ist eine Entscheidung für den Nutzer.**

### Abnahmekriterium von Stufe 0

Vorab festgelegt (Abschnitt 7): weiter zu Stufe 1, wenn K2/K3-Kantenrecall >= 0,95 bei 0 falsch-entbehrlichen.

- **0 falsch-entbehrlich: erfüllt** in allen Konfigurationen, allen Schwellen (0,8 / 0,9 / 0,95) und allen Randtoleranzen (0 falsche Vollduplikat-Kanten auf 7 151 bis 9 392 Kandidatenpaaren; Union-Find bildete keine Komponente aus verschiedenen Inhalten).
- **K2/K3-Kantenrecall >= 0,95 bei der Plan-Konfiguration (A) 1 s gegen 1 s: nicht erfüllt (71,0 %).** Auch (B) mit dichter Anfrage verfehlt es im vorab festgelegten Maß (79,7 %). Erfüllt ist es nur mit (C), also beide Seiten 0,2 s dicht (98,1 %), was die 5-fache Hash-Zeit und Indexgröße kostet.

**Das Kriterium ist damit für den Plan-Default nicht erfüllt. Stufe 1 sollte nicht unverändert nach Plan beginnen; zuerst die Ursachen unten klären und den Plan anpassen (Vorschläge am Ende).** Der Befund ist positiv für die Sicherheit (Precision, falsch-entbehrlich), negativ für die Vollständigkeit.

### Ursachen der verpassten Kanten [gemessen, Zerlegung der Zähler]

| Zerlegung (Recall K2+K3) | (A) | (B) | (C) |
|---|---|---|---|
| Paare mit gleichem Tempo (2 469) | 2 364 = 95,7 % | 1 995 = 80,8 % | 2 433 = 98,5 % |
| Paare mit Tempo-Unterschied (PAL gegen den Rest, 1 188) | 231 = 19,4 % | 921 = 77,5 % | 1 156 = 97,3 % |
| Clips 6 s / 15 s / 30 s (Paare 1 166 / 1 210 / 1 265) | 79,8 % / 69,0 % / 64,3 % | 48,1 % / 93,6 % / 95,3 % | 98,3 % / 97,6 % / 98,5 % |
| verpasst: Abdeckung der Anfrage < 0,9 | 753 | 698 | 22 |
| verpasst: als K4 „enthalten“ (Abdeckung Ziel < 0,9) | 42 | 36 | 46 |
| verpasst: kein Segment (A) / kein Kandidat (A) | 194 / 73 | 7 / 0 | 0 / 0 |

1. **(A): PAL-Tempo bei 1 s Abtastung.** Mit Tempo 1,0427 driften die Abtastzeiten um 0,04 s je Sekunde auseinander; ab einigen Sekunden gleicht kein Frame mehr dem Gegenstück (Anteil 0,13 bei 15 s, `DUP_TRACE`-Ausgabe), das Alignment findet kein Tempo-Segment. Paare mit Tempo-Unterschied: 19,4 %; ohne: 95,7 %. Das bestätigt die im Plan (3.2) vermutete Phasenempfindlichkeit, aber für Tempo statt für den Anfang; **bei gleichem Anfang und gleichem Tempo ist der Phasenverlust klein** (K2: 98,6 %).
2. **(B), Randeffekt der Abdeckung.** Die kürzere Datei hat 0,2-s-Frames, der Index 1-s-Frames; das erste verwertbare Index-Frame liegt bei 1,0 s (Frame 0 hat Qualität 0) und das letzte bei 5,0 s eines 6-s-Clips. Ein Segment reicht nur vom ersten bis zum letzten Treffer; die Anfrageframes außerhalb (bei 6-s-Clips einige der rund 29) zählen als nicht abgedeckt. Daher fällt sogar K2 auf 82,2 % und 6-s-Clips auf 48,1 %. Das ist kein Inhalts-, sondern ein Definitionsproblem: Abdeckung mit exakten Segmentgrenzen ist bei verschieden dichten Seiten zu streng.
3. **(C)** verfehlt 68 Paare: 46 als „enthalten“ (Abdeckung des Ziels knapp unter 0,9), 22 mit Abdeckung der Anfrage < 0,9; verteilt auf alle Längen (6 s: 20, 15 s: 29, 30 s: 19 verpasste Paare). Streng gerechnet bestehen in (C) 1 022 der 3 589 Kanten das Dauerverhältnis 0,97 bis 1,03 nicht (Abtastgrenze, siehe Grenzen).

### Streuung der Abdeckungsschwelle und Randtoleranz

Die Schwelle 0,9 wurde **nicht** nach den Testdaten nachjustiert; die Streuung zeigt nur die Empfindlichkeit. Gleichwohl ist jede Auswahl aus 0,8 / 0,9 / 0,95 nach Ansicht dieser Zahlen eine **Überanpassung an den Korpus**, denn der Korpus hat nur Clips von 6 bis 30 s (Randeffekte wiegen dort 3 bis 17 % der Dauer, bei Spielfilmen unter 0,1 %), keine Serien und keine Intros. Empfehlung: nicht ändern, sondern in Stufe 1 auf Volllängen-Fassungen neu messen.

| Recall K2+K3 / B-Cubed-Recall nach Stern (falsche Kanten immer 0) | Schwelle 0,8 | 0,9 (vorab) | 0,95 |
|---|---|---|---|
| (A) 1 s / 1 s | 2 712/3 657 = 74,2 % / 75,4 % | 71,0 % / 74,0 % | 2 552/3 657 = 69,8 % / 72,9 % |
| (B) 1 s / 0,2 s | 3 524/3 657 = 96,4 % / 90,9 % | 79,7 % / 85,0 % | 1 967/3 657 = 53,8 % / 69,2 % |
| (C) 0,2 s / 0,2 s | 3 636/3 657 = 99,4 % / 99,1 % | 98,1 % / 98,4 % | 3 483/3 657 = 95,2 % / 96,2 % |

(Recall K2+K3 je Schwelle gerechnet als Summe der Recall-Zähler K2 und K3 aus dem Lauf mit Randtoleranz 0.)

**Randtoleranz (nachträglich, nach Ansicht der Ergebnisse eingeführt, daher nur Diagnose):** Frames bis zu `DUP_MARGIN` Sekunden außerhalb des ersten/letzten Treffers zählen als abgedeckt. Schwelle 0,9:

| Recall K2+K3 | Toleranz 0 (vorab) | 0,5 s | 1,0 s (ein Indexschritt) |
|---|---|---|---|
| (A) | 71,0 % | 71,0 % | 2 689/3 657 = 73,5 % |
| (B) | 79,7 % | 3 473/3 657 = 95,0 % | 3 518/3 657 = 96,2 % |
| (C) | 98,1 % | 3 620/3 657 = 99,0 % | 99,0 % |

Mit Toleranz 0,5 s und mehr erreicht (B) ca. 95 bis 96 %; die Kante (B) mit dichter Anfrage genügt dann (bei weiter 0 falschen Kanten und 0 falsch-entbehrlichen; K5-Variante logo 11 bis 13 als entbehrlich). (A) bleibt weit darunter, weil es dort an PAL-Tempo liegt, nicht am Rand. Die Wahl 0,5 s oder 1 s ist aus denselben Daten abgeleitet, auf denen sie bewertet wird; als Ergebnis zählt sie nicht, nur als Hinweis.

### Wirkung der Phase [gemessen]

| | K2/K3-Recall (Schwelle 0,9 vorab) | B-Cubed-Recall | Zeit/RAM |
|---|---|---|---|
| 1 s / 1 s | 71,0 % | 74,0 % | 0,3 s / 16 MB |
| 1 s / 0,2 s | 79,7 % (mit Randtoleranz 0,5 s: 95,0 %) | 89,4 % (98,7 %) | 1,0 s / 25 MB |
| 0,2 s / 0,2 s | 98,1 % | 98,4 % | 3,4 s / 48 MB |

Der Hauptgewinn der dichten Anfrage ist das PAL-Tempo (19,4 % auf 77,5 % bzw. 87,5 % mit Randtoleranz 0,5 s); ein dichter Index (C) bringt gegenüber (B) mit Randtoleranz nur wenige Punkte mehr (98,1 bzw. 99,0 % mit Randtoleranz gegen 95,0 bzw. 96,2 %). Der Rückfall aus 3.2 (dichte Anfrage nur für Verdachtsfälle) reicht damit nach den Daten für Tempo-Paare aus, **setzt aber voraus, dass das Tempo-Paar überhaupt als Verdachtsfall auffällt**: in (A) waren 73 der verpassten Paare gar nicht Kandidat (`min_share` < 0,1) und 194 ohne Segment. Der Plan-Rückfall greift nur bei einem Anteil von 0,1 bis 0,9; ob diese Paare dort liegen, ist **nicht geprüft**.

### Wirkung der Sternprüfung [gemessen]

| | (A) | (B) | (C) |
|---|---|---|---|
| Komponenten mit >= 2 Clips | 222 | 148 | 183 |
| Komponenten mit gemischten Inhalten (ohne Stern) | 0 | 0 | 0 |
| Sternprüfung ändert Gruppen | 6 | 19 | 3 |
| herausfallende richtige Duplikate beim Vorschlag | 6 | 29 | 3 |
| herausfallende falsche | 0 | 0 | 0 |
| falsch-entbehrlich mit / ohne Stern (Vorschlag, jede Wahl) | 0 / 0 | 0 / 0 | 0 / 0 |

Auf diesem Korpus **verhindert die Sternprüfung nichts, weil keine falschen Kanten und keine falschen Komponenten entstehen**; sie kostet nur Recall: bei (B) fällt der B-Cubed-Recall von 89,4 % auf 85,0 % (mit Randtoleranz 0,5 s von 98,7 % auf 88,5 %), weil Kantenlücken eine Komponente aus lauter richtigen Clips aufspalten (Mitglieder „nur transitiv verbunden“). Ihr Nutzen (Schutz vor Ketten) ist hier nicht belegt, aber auch nicht widerlegt, weil der Korpus kein Material mit Wiederholungen hat.

### Kettenrisiko an überlappenden Basis-Clips [gemessen]

35 Inhaltspaare (ohne K5-Varianten) überlappen zeitlich (Plan: grob 27 Nachbarpaare von Basis-Clips; der Unterschied ist nicht aufgeklärt, die Messung zählt alle Inhalte inklusive `samefilm`-Fenstern mit Überlappung > 0 s; 14 davon sind zu >= 90 % enthalten, 1 zu 75 bis 90 %, 8 zu 50 bis 75 %, 5 zu 25 bis 50 %, 7 unter 25 %). Je Inhaltspaar zählen alle Clip-Paare der K2/K3-Varianten. **Keines dieser 35 Paare hat auch nur eine Vollduplikat-Kante, bei 0,8, 0,9 und 0,95** und bei jeder Randtoleranz. Die Clip-Paare verteilen sich in (A) auf 533 „enthalten (K4)“, 1 834 „kein Kandidat“, 1 868 „verworfen“. Die Abdeckungsregel hält die gefährlichsten Fälle, etwa den 6-s-Clip `tears_of_steel-b09`, der zu 77 % im Clip b11 liegt, aus Vollduplikat-Gruppen heraus. **Kettenbildung ist auf diesem Korpus nicht aufgetreten.** Das beweist sie nicht für Material mit gleichen Abschnitten (Serien, Intros, Standbilder).

### Grenzen [alle Aussagen oben gelten nur unter diesen Bedingungen]

- **Clip gegen Clip statt Datei gegen Datei:** Clips von 6 bis 30 s, 1 206 Dateien, 85 Inhalte. Eine Datei hat bei 1 s nur 5 bis 29 verwertbare Frames; Randeffekte und Mindestzahl (3 Treffer) wiegen dort weit stärker als bei Spielfilmen. Dauerverhältnis: die Prüfung 0,97 bis 1,03 ist bei 6 s und 1 s Abtastung auf einen Schritt genau; Stufe 0 erlaubt zusätzlich eine Abtasttoleranz (0,03 + 1/Dauer der kürzeren Datei). Streng bestehen in (A) 40 der 2 595 gefundenen Kanten sie nicht (in (B) 454 von 2 916).
- **K1 nicht im Korpus**, K1 nicht gemessen. **Keine Serien, Intros, Werbung, Standbilder** außer den 6 synthetischen Clips: die Fehlalarmfreiheit (0 falsche Kanten) gilt für Kinomaterial aus 4 Filmen und 6 synthetischen Clips.
- **Wilson-Intervalle** sind für Paare angegeben, die nicht unabhängig sind (18 Varianten je Basis-Clip, und die Paare einer Gruppe teilen Clips); sie sind zu eng. Die wirksame Stichprobe sind die 85 Inhalte; auf Gruppenebene steht die Zahl exakt richtiger Inhalte (31, 75, 81 von 85). Auf Inhaltsebene ist 0 falsche Kante bei 85 Inhalten schwach belegt (nur die Regel der Drei: Obergrenze grob 3/85 = 3,5 % je Inhalt [gerechnet]).
- **Keine echte Fassungswahl:** Auflösung, Bitrate und Spuren fehlen in den Hash-Caches; die behaltene Fassung ist ein Platzhalter (siehe oben). Das Maß „richtige Fassung behalten“ und alle Spurregeln sind in Stufe 0 nicht gemessen.
- **K4-Kanten:** Die Schwelle „Überlappung >= 30 s“ ist bei Clips bis 30 s nie erreichbar; „Überlappung“ als eigene Beziehung ist nicht gemessen. K4 „enthalten“ wurde nur für K2/K3-Clips gewertet.
- **Randtoleranz, Dauertoleranz und Tempo-Toleranz 0,5 %** sind Festlegungen in `dup_stage0.rs`, nicht im Plan; nur die Randtoleranz wurde nach Ansicht von Ergebnissen variiert.
- **Hash-Caches** wurden nur gelesen; Alter und Frontend-Version der Caches sowie die Passung der 0,2-s- gegen die 1-s-Frame-Zeiten wurden nicht einzeln geprüft.
- **Nicht geprüft:** Volllängen-Fassungen, verschobener Anfang, abgeschnittener Abspann, `from_parts`-Reihenfolge, WASM-Bau (der Kern wurde nicht verändert), Laufzeit bei großen Beständen.

### Folgerungen und Änderungsvorschlag am Plan

1. **Stufe 1 nicht unverändert starten.** Das Kriterium ist für 1 s / 1 s nicht erfüllt (71 %); die Messung ändert aber nichts an der Vorhersage der Sicherheit (0 falsche Kanten, 0 falsch-entbehrlich).
2. **Dichte Anfrage für die Bestätigung (3.2, Rückfall) zur Regel machen**, nicht nur für Verdachtsfälle: Kandidaten mit dem 1-s-Index, Bestätigung durch erneutes Hashen der **kürzeren** Datei mit 0,2 s. Kosten: 5-fache Hash-Zeit nur für die jeweils kürzere Datei jedes Kandidatenpaars; für Dateien mit vielen Kandidaten, die mehrfach Anfrage sind, nur einmal. Das ist der einzige Teil, der PAL-Tempo rettet (19 % auf 78 bis 91 %). Alternativ: Index und Anfrage 0,5 s (liegt als `corpus-q05` vor, hier nicht ausgewertet).
3. **Abdeckung mit Randtoleranz definieren** (Vorschlag: ein Indexschritt, in Stufe 1 auf Volllängen vorab festlegen und nicht am Korpus nachjustieren), sonst scheitert jede Konfiguration mit verschieden dichten Seiten schon bei K2. Auf Volllängen-Fassungen wirkt der Rand kaum; Stufe 1 muss das messen.
4. **Sternprüfung beibehalten**, aber im Bericht die herausfallenden Mitglieder als „nur transitiv verbunden“ mit Zahl ausweisen; ihr Recall-Preis (bis 10 Punkte B-Cubed bei lückenhaften Kanten) ist gemessen, ihr Nutzen noch nicht.
5. **Entschieden (Frage 8):** Die Logo-Variante ist kein Vollduplikat, sondern eine Beziehung und nie entbehrlich (Abschnitt 1 und 8.2). Stufe 1 bestätigt das auf Volllängen: beide Logo-Fassungen nicht gruppiert, als Beziehung gemeldet (7b).
6. **Stufe 1 braucht die Volllängen-Fassungen (5.2) für die Fragen, die der Korpus nicht beantwortet:** Tempo bei langen Dateien, Rand, Dauerverhältnis, Serienmaterial.

## 7b. Stufe 1: Ergebnis

Stand 2026-12-26. **Gebaut:** `crates/oxiframe-core/src/dup.rs` (reine Logik, ohne Dateizugriff, baut für `wasm32-unknown-unknown`), 28 Einheitentests in `dup_tests.rs`, `scripts/make-fullength-variants.sh`, `examples/dup_stage1.rs`. Kennzeichnung wie oben: **[gemessen]** = Lauf dieser Stufe, **[gerechnet]** = Summen oder Quotienten aus gemessenen Zahlen, **[Festlegung]** = vor dem Lauf festgelegt, **[nachträglich]** = nach Ansicht von Ergebnissen geändert (ausdrücklich benannt).

### Aufteilung Kern / Haupt-Crate (Dokumentation)

Das Alignment (`align`, `align_indexed`, `Index::query_video_aligned`) und der Index liegen schon im Kern; sie wurden unverändert wiederverwendet. Neu im Kern (`dup.rs`): `classify_pair` (Segmente zu Kante: Abdeckung beider Seiten mit Randtoleranz, Tempo, Dauerverhältnis, Klassen Vollduplikat / Teilkopie / Schnittfassung / Überlappung / verändert), `frame_stats` (leer, Schwarzbild, Standbild), Union-Find, Fassungswahl mit Bildrang, Spurschlüssel, Dominanz und Konflikt, Sternprüfung, `pairs_to_confirm` (welche Paare die Sternprüfung noch ausrichten muss) und `analyze` (Bericht, serde-serialisierbar, Format `oxiframe-dup/1`). **Außerhalb des Kerns** (Beispielprogramm, später `src/`): Hashen, Dekodieren, Prüfsummen, Spurlesung aus dem Container (hier `ffprobe`, nur in der Auswertung), Kandidatensuche je Datei, das Nachrechnen fehlender Paare. Es gab keinen Umbau des Alignments.

### Festlegungen vor dem Lauf und Abweichungen

| Wert | Stand | Herkunft |
|---|---|---|
| Abdeckung beider Seiten >= 0,9 | vorab, unverändert | 3.3 |
| Randtoleranz 0,5 s | vorab, unverändert | **aus der Stufe-0-Diagnose (7a), nicht blind gewählt** |
| dichte 0,2-s-Anfrage gegen 1-s-Index | Regel | Folgerung 2 aus 7a |
| Median-Distanz > 16 = „verändert“ (nie gruppiert) | vorab, unverändert | Hälfte der Trefferschwelle 31, geraten, nicht gemessen |
| Standbild: >= 90 % der Folgeframes <= 4 Bit auseinander | vorab, unverändert | geraten, nicht gemessen |
| Dauerverhältnis 0,97 bis 1,03 (+ ein Abtastschritt je kürzerer Dauer), Tempoliste 1 und `STANDARD_SPEEDS` (5 Promille) | vorab | 3.3 |
| Eimer für Bildrang: Dauer 3 %, Bitrate 5 %; Ton-Bitrate 10 % Toleranz | beim Bau festgelegt, unverändert | damit die Ordnung total und von Rauschen unabhängig bleibt |
| bitgleiche Dateien (Größe + Prüfsumme): Spuren zählen als gleich | beim Bau festgelegt | K1 ist Bitgleichheit, auch bei Spuren ohne Sprache |
| Spuren ohne Sprache sind nie zuordenbar: die Fassung mit ihnen ist nie entbehrlich (außer bitgleich) | Plan 2.5, streng umgesetzt | erzeugt viele Konflikte, siehe unten |

**[nachträglich], drei Korrekturen nach dem Erstlauf (der Erstlauf ist in `_aux/stage1-run1.md` des Datenordners erhalten):**

1. **Maß der Median-Distanz korrigiert** (Fehler im Maß, nicht in der Schwelle): Es lief zuerst über die Anfrage-Frames und suchte im Ziel ±1 s; bei einer 0,2-s-Anfrage gegen den 1-s-Index lag der nächste Zielframe bis 0,5 s daneben, auch bitgleiche Dateien hatten Median 40. Jetzt läuft es über die gröbere Liste und sucht in der feineren (±1,5 Abstände). Die Schwelle 16 blieb. Ein Test (`dense_query_against_sparse_index_is_not_altered_by_the_time_gap`) hält das fest.
2. **Dauer in der Auswertung** aus den Videopaketen statt aus der Container-Dauer: Meine SRT-Dateien reichten bis 888 s (längster Film) und machten die Container-Dauer der `a_orig`-Dateien falsch; der Erstlauf lehnte deshalb 18 Paare wegen `duration_ratio` ab (Erstlauf: 0 von 4 Filmen vollständig gruppiert, 21 von 23 in einer Gruppe, aber auf 7 Gruppen zersplittert, 0 falsch-entbehrlich). Die Kette selbst liest die Dauer aus `Track::samples`; die Auswertung rechnet jetzt ebenso. Die Testdaten selbst wurden nicht geändert.
3. **Erwartung (Wahrheitsdatei) um die Tonklassenregel ergänzt:** BBB und TOS haben MP3-Ton, meine Neukodierungen AAC. Nach Plan 2.2 steht AAC über MP3, die Original-Fassung hat dann „schlechteren Ton“ als `c_lowres` und `d_pal`, die beiden sind Konflikt (`needs_decision`), nicht entbehrlich. Meine erste Erwartung (entbehrlich) hatte die Regel übersehen; das Skript schreibt die Erwartung jetzt aus dem Ton der Quelle. Betrifft 4 Dateien, Code unverändert. Das Ergebnis ist ein echter Befund über die Regel (96-kbit-AAC „schlägt“ MP3 in voller Bitrate), siehe Folgerungen.

### Testdaten [gemessen]

`scripts/make-fullength-variants.sh --size full`: 4 Blender-Filme in voller Länge, **30 Fassungen** (ED 7, BBB 8, Sintel 8, TOS 7), 5,76 GB [gerechnet aus `ls`; `du` 5,4 GiB], unter `/work/oxiframe-fullvar` (nicht im Git). Arten: Original-Bild mit Ton eng und Untertiteln eng, deu (`a_orig`, MKV), bitgleiche Kopie (K1, 3 Stück), 360p crf 35 MP4 (`c_lowres`), PAL-Tempo 25/24 bei 75 % Höhe (`d_pal`), Konflikt mit Zusatzspuren (`e_conflict`: Ton fra, bei Sintel dazu eng-Kommentar, Untertitel deu SDH und deu forced), HEVC Main crf 28 (`f_hevc`), Teilkopie 90 s (`g_partial`), Schnittfassung ohne 200 bis 260 s (`h_cut`), Logo 20 % Breite Alpha 0,8 (`i_logo`), ohne Ton (`j_noaudio`, MP4, Bild bitgleich), MPEG-TS (`k_ts`), Ton ohne Sprache (`l_und`). **Zeit:** zweiter (vollständiger) Lauf 1 263 s [gemessen], dazu rund 4 min eines abgebrochenen ersten Laufs (BBB; ich habe ihn selbst beendet, um `-fps_mode cfr` für die Neukodierungen nachzurüsten, weil ED variable Bildrate hat) [geschätzt]; rund 26 min insgesamt, 2 parallele ffmpeg à 3 Threads, Last 1,6 bis 12 durch Fremdprozesse. **`--size smoke`** (ED, 60 s, alle 12 Arten): 20 s [gemessen]; vorher geprüft.

Metadaten für die Auswertung (Auflösung, Bitrate aus den Paketgrößen, Dauer aus den Paketzeiten, Spuren, Flags) kommen aus **`ffprobe`**, weil die CLI die Spurlesung erst in Stufe 2 bekommt. Das ist ein Entwicklungswerkzeug nur in `dup_stage1`, nicht in der CLI; die Spurlesung der Kette ist damit **nicht** geprüft.

### Reproduktion

```sh
cd /work/oxiframe-main   # main
export CARGO_TARGET_DIR=/work/ahornblatt-target CARGO_BUILD_JOBS=2
scripts/make-fullength-variants.sh --size smoke --films /work/oxiframe/testdata/blender --out /work/oxiframe-fullvar-smoke
scripts/make-fullength-variants.sh --films /work/oxiframe/testdata/blender --out /work/oxiframe-fullvar -j 2
cargo build --release --example dup_stage1
target=/work/ahornblatt-target/release/examples/dup_stage1
$target /work/oxiframe-fullvar --jobs 4 --diag --matrix --report /work/oxiframe-fullvar/_aux/report.json
cargo test --release -p oxiframe-core dup::
```

`uptime` zu Beginn des Auswertungslaufs: Last 1,65 bei 6 Kernen (16:34 Uhr), während der Hash-Läufe 5 bis 7 (Fremdprozesse); Endlauf (zwischengespeicherte Hashes) 17:12 Uhr, Last 1,6.

### Hauptergebnis (Schwelle 0,9, Randtoleranz 0,5 s, Anfrage 0,2 s gegen Index 1 s, 3 Threads) [gemessen]

| Messgröße | Wert |
|---|---|
| Dateien / davon gehasht (Rest bitgleiche Kopien, Plan 3.1) | 30 / 27 |
| Video-Sekunden gehasht (je Schritt) | 18 245 s [gerechnet aus Paketzeiten] |
| Kandidatenpaare (kürzere Datei fragt, Index 1 s, `min_share` 0,1) | 92 |
| nachgerechnete Paare für die Sternprüfung | 0 |
| **falsch-entbehrlich** (Datei entbehrlich gemeldet, laut Wahrheit nicht; inkl. Spurregel, `tracks_checked`) | **0 von 30** (in allen 10 Betriebsbedingungen unten) |
| falsche Gruppen (Mitglied eines anderen Films oder einer „nur Beziehung“-Datei) | 0 |
| K1 bis K3 (inkl. Basis, 23 Dateien) in einer Gruppe | **20 von 23** |
| Filme vollständig und einheitlich gruppiert | **2 von 4** (BBB, TOS) |
| Rolle wie erwartet (keep / dispensable / needs_decision, 23 Dateien) | 19 von 23 |
| richtige Fassung behalten (je Film) | 2 von 4 (die zwei vollständigen) |
| K4 als Beziehung (4 Teilkopien/Schnittfassungen; 1 + 4) | **5 von 5** (Teilkopie als `contained`, Schnitt als `cut`) |
| Logo nicht gruppiert und als Beziehung gemeldet (`Overlap`; Abdeckung 0,38 bis 0,52, Median 24 bis 28) | 2 von 2; als `altered` erkannt: 0 von 2 |
| Konfliktfälle (`only_here` und Grund richtig, soweit in einer Gruppe) | 2 von 2 (Sintel-Konflikt nicht in Gruppe, siehe unten) |
| Spitzen-RAM | 32 MB (Endlauf) |

Gruppen im Bericht [gemessen]: BBB 1 Gruppe (7 Mitglieder, behalten `a_orig`, `b_copy`, `f_hevc`, `k_ts` entbehrlich, `c_lowres`, `e_conflict`, `l_und` Entscheidung nötig: Tonklasse, Ton fra, Ton ohne Sprache), TOS 1 Gruppe (6 Mitglieder, `c_lowres`, `d_pal` Entscheidung nötig wegen AAC gegen MP3), Sintel 1 Gruppe aus `a_orig`, `d_pal`, `j_noaudio` mit **`c_lowres` und `e_conflict` als `transitive_only`** (Sternprüfung), ED **zwei** Gruppen (`a_orig` mit `b_copy`; `c_lowres` mit `d_pal`) und `j_noaudio` als nicht geprüft.

### Die drei Dinge, die nicht gruppiert wurden [gemessen]

| Datei | Befund | Ursache |
|---|---|---|
| ED `c_lowres` gegen `a_orig` | Abdeckung 0,842 / 0,843 (Endlauf; im Erstlauf 0,899 / 0,895), 8 Segmente | knapp unter der **vorab festgelegten** Schwelle 0,9; ED hat variable Bildrate (23,39 fps) |
| ED `d_pal` gegen `a_orig` | Abdeckung 0,940, Tempo 1,0419 gefunden, aber **Median 18 > 16** = „verändert“; `d_pal` hängt nur über `c_lowres` an | die geratene Median-Schwelle 16 trennt hier Neukodierung 75 % + PAL (Median 18) nicht von Nicht-Logo; Logo-Kanten erreichen die Abdeckung gar nicht |
| ED `j_noaudio` | `unsupported:frame_rate_unreliable` | strenge Ablehnung der Kette (MP4-Remux der variablen Bildrate), im Bericht als „nicht geprüft“ |
| Sintel `c_lowres` und `e_conflict` gegen `a_orig` | Abdeckung 0,889 / 0,888 (Endlauf `c_lowres`) bzw. 0,889 / 0,889 (`e_conflict`; die Paare `j_noaudio` gegen `a_orig` haben 0,924, gegen `e_conflict` 0,910, gegen `c_lowres` 0,889), 4 bis 5 Segmente | dunkle/flache Szenen ohne Treffer; die Abdeckung hängt davon ab, **welche Datei die dichte Anfrage ist** (0,889 gegen 0,923 für dasselbe Paar), die Wahl bei Dauer 887,999 gegen 888,000 ist beliebig |

Das sind genau die Randfälle, an denen die Schwelle 0,9 und die Rollenwahl entscheiden. Die Schwellen wurden **nicht** nachjustiert (siehe Streuung unten). Alle drei Fälle gehen **auf die sichere Seite**: die Dateien erscheinen als Beziehung oder `transitive_only` bzw. „nicht geprüft“, nie als entbehrlich.

### Betriebsbedingungen [gemessen], gleiche gehashte Frames

| Bedingung | Bericht-Prüfsumme (FNV-64 des JSON) | Filme ok | K1-K3 gruppiert | Rolle ok | K4 / Logo | falsch-entbehrlich | Lauf (Wand) |
|---|---|---|---|---|---|---|---|
| 1 Thread | `2f4d5b4e7e4660e5` | 2/4 | 20/23 | 19/23 | 5/5 / 2/2 | 0 | 1,7 s |
| 6 Threads | `2f4d5b4e7e4660e5` | 2/4 | 20/23 | 19/23 | 5/5 / 2/2 | 0 | 0,4 s |
| Reihenfolge umgekehrt | `2f4d5b4e7e4660e5` | 2/4 | 20/23 | 19/23 | 5/5 / 2/2 | 0 | 0,6 s |
| Reihenfolge gemischt (2 Mischungen, einmal 6 Threads) | `2f4d5b4e7e4660e5` | 2/4 | 20/23 | 19/23 | 5/5 / 2/2 | 0 | 0,3 bis 0,6 s |
| ohne dichte Anfrage (0,2 s gleich Index 1 s) | `e7d10980d18b4964` | 1/4 | 18/23 | 18/23 | 5/5 / 2/2 | 0 | 0,1 s |
| Diagnose Schwelle 0,8 | `ef886438398cb770` | 3/4 | 21/23 | 21/23 | 5/5 / 2/2 | 0 | 0,6 s |
| Diagnose Schwelle 0,95 | `2101c0b73de314ff` | 2/4 | 19/23 | 18/23 | 5/5 / 2/2 | 0 | 0,6 s |
| Diagnose Randtoleranz 0 s | `62ee621f99f5991c` | 2/4 | 20/23 | 19/23 | 5/5 / 2/2 | 0 | 0,6 s |

**Gleichheit bei Threads und Reihenfolge:** Der Bericht ist bei 1 und 6 Threads sowie bei umgekehrter und zweimal gemischter Reihenfolge (Dateien und Kanten) **byte-gleich** (gleiche Prüfsumme). Das **Hashen** selbst wurde mit 4 Threads gerechnet und nicht je Thread-Zahl wiederholt (zu teuer); stichprobenartig `oxiframe hash` an `sintel/g_partial.mp4` (90 s) bei 1 und 6 Threads, je 1 s und 0,2 s: byte-gleich, und gleich der Auswertungs-Zwischendatei bis auf den Zeilenumbruch am Ende. Das Gesamtergebnis der Hash-Thread-Gleichheit liefert sonst `tests/cli_threads.rs`.
**Phasenverlust [gemessen]:** Ohne dichte Anfrage fallen 2 weitere Dateien aus den Gruppen (20 auf 18 von 23, Filme ok 2 auf 1 von 4); mit dichter Anfrage kostet das Hashen 1 094,6 s statt 934,6 s Wand bei 4 Threads (+17 %, nicht die gerechneten +400 %, weil das Dekodieren dominiert) [gemessen, Last durch Fremdprozesse]. Verschobener Anfang um 3 s: im Test mit synthetischen Hashes (Einheitentest) Vollduplikat; auf den echten Fassungen gibt es **keine** Datei mit verschobenem Anfang (`g_partial`/`h_cut` sind K4).
**Streuung der Schwelle (nur Diagnose, nicht nachjustiert):** Bei 0,8 gruppieren 3 von 4 Filmen und 21 von 23 Dateien; 0,95 verliert 1 Datei gegen 0,9. Jede Auswahl aus 0,8 / 0,9 / 0,95 nach diesen Zahlen wäre eine **Überanpassung an 4 Filme und 30 Fassungen**, deren Schwierigkeit zwei Filme (ED, Sintel) tragen. Die Schwelle bleibt bei 0,9.

### Median-Distanz der Vollduplikat-Kandidaten [gemessen, Endlauf]

| Kanten (nach Wahrheit der Anfrage) | Urteil | Median-Distanz je Kante |
|---|---|---|
| bitgleiche Kopie, Original-Bild, HEVC, TS (`base`, K1, K2) | alle Full (26 Kanten) | 0 bis 10 (ED 10 wegen variabler Bildrate, sonst 0 bis 8) |
| K3 (360p, PAL 75 %) | 19 Full, 2 Altered | Full: 0 bis 16; Altered: 18 (ED `d_pal`, 2 Kanten) |
| Logo | 0 Full (immer `Overlap`, Abdeckung 0,06 bis 0,64) | 24 bis 35 |

Schwelle 16 trennt Logo (>= 24) nicht von der stärksten Neukodierung (bis 18) ohne Lücke, trennt sie aber **in diesen Daten** richtig, weil die Logo-Kanten schon an der Abdeckung scheitern. Ob 16 für schwächere Logos (kleineres, halbtransparentes) trennt, ist **nicht geprüft**; der Zweig `altered` wurde nur mit synthetischen Hashes getestet.

### Einheitentests (28, `cargo test --release -p oxiframe-core dup::`, 0,18 s) [gemessen]

bitgleich (inkl. Spuren ohne Sprache); Re-Encode mit Rauschen; PAL-Tempo mit anderer Dauer und Phase; verschobener Anfang (3 s); Teilkopie; Schnittfassung; Kette A, B, C ohne Kante A-C (Sternprüfung greift, `pairs_to_confirm` meldet das Paar); gemeinsamer Vorspann und Abspann zweier Filme (keine Gruppe); gemeinsame Titelkarte in 6 Filmen (keine Gruppe); Standbild, Schwarzbild, Diashow (nie gruppiert, Warnung); sehr kurzes und leeres Video; `unsupported`; Logo (Beziehung, nie entbehrlich) und Median genau an der Grenze (16 sauber, 17 verändert); Gruppen mit 2, 3 und 25 Mitgliedern (Warnung ab 21); Konflikt, Dominanz, gleiche Sprache bei anderer Tonqualität (beide Richtungen), `tracks_checked: false` (andere Fassung und behaltene Fassung), forced/SDH als eigene Sorten (inkl. `de` gleich `deu`), Kommentarspur, Spuren ohne Sprache, Gleichstand (mehr Sprachen, dann kürzerer Pfad); Reihenfolge und 4 Threads je 25 Mischungen (Bericht-JSON byte-gleich); Zufallstests mit festem Startwert (40 Szenarien mit Rauschen bis 14 Bit und 25 mit bis 40 Bit, je 2 bis 4 Inhalte, Teilkopien, gemeinsame Vorspänne, Tempo, zufällige Spuren und Auflösungen): Ergebnis unabhängig von der Eingabereihenfolge (3 Mischungen je Szenario), falsch-entbehrlich und falsche Gruppen 0 (die Prüfung rechnet die Spurregel unabhängig nach). **Mutationsprobe [gemessen]:** Sternprüfung abgeschaltet, `altered` abgeschaltet, Spuren ohne Sprache als passend, `tracks_checked` ignoriert: je mindestens ein Test schlägt fehl. **Grenze:** synthetische Hashes sind unabhängig und gleichverteilt (keine realen Szenen, keine Bewegung); sie belegen die Logik, nicht die Fehlalarmfreiheit auf echtem Material.

### Abnahmekriterium von Stufe 1 gegen die Messung

| Teil des Kriteriums | Ergebnis |
|---|---|
| Kern baut für `wasm32-unknown-unknown`, Tests grün | **erfüllt** (28 Tests, Clippy für `oxiframe-wasm` und `oxiframe-video-wasm` mit Ziel wasm32 sauber, `oxiframe-core` baut für wasm32) |
| auf Volllängen alle K1 bis K3 gruppiert | **nicht erfüllt**: 20 von 23 (fehlend: ED `j_noaudio`, Sintel `c_lowres` und `e_conflict`; ED `c_lowres` ist in einer zweiten Gruppe statt in der von `a_orig`); 2 von 4 Filme vollständig |
| K4 als Beziehung | **erfüllt**: 5 von 5 |
| 0 falsch-entbehrlich (inkl. Spurregel) | **erfüllt**: 0 von 30 in allen 10 Bedingungen; dünn belegt (4 Filme, 3 animiert, 1 Realfilm-Mischung; synthetische Zufallstests ohne Gegenbeispiel) |
| richtige Fassung in allen Gruppen ohne Konflikt | **teilweise**: in jeder gebildeten Gruppe ist die behaltene Fassung die beste ihrer Gruppe, aber ED besteht aus zwei Gruppen, in der kleineren (`c_lowres`, `d_pal`) bleibt `c_lowres` |
| Konfliktfälle als `conflict` mit richtigem `only_here` | **erfüllt** für BBB (2 Fälle); Sintel `e_conflict` kommt wegen `transitive_only` nicht in die Gruppe und ist deshalb nicht als Konflikt ausgewiesen (der Bericht nennt die Datei dennoch); TOS: die beiden AAC-Fälle sind echte Konflikte nach Regel |
| Phasenverlust bei gleichem und verschobenem Anfang gemessen | **teilweise**: gleicher Anfang gemessen (Verlust 2 Dateien ohne dichte Anfrage); verschobener Anfang nur synthetisch, nicht auf echten Fassungen |

**Gesamturteil: Stufe 1 ist als Kernlogik fertig und sicher, das Volllängen-Kriterium „alle K1 bis K3 gruppiert“ ist nicht erfüllt.** Die Abweichung betrifft zwei Filme und hat drei Ursachen (Schwelle am Rand bei variabler Bildrate, Abdeckung dicht an der Schwelle, strenge Ablehnung), keine von ihnen führt zu einer falschen Gruppe.

### Folgerungen und Planänderung

1. **Sintel liegt mit 0,889 bis 0,924 dicht an der Schwelle 0,9**; Abdeckungen zwischen 0,8 und 0,9 sind echte Grenzfälle. Vorschlag (nicht umgesetzt): in diesem Band die Abdeckung mit dem Gegenanfragelauf (längere Datei dicht) bestätigen, statt die Schwelle nach Ansicht der Daten zu senken.
2. **Variable Bildrate (ED) kostet Recall und führt zu strengen Ablehnungen** (`frame_rate_unreliable`). Im echten Bestand dürfte das häufiger vorkommen; Stufe 4 muss zählen, wie viele Dateien abgelehnt werden. Für Stufe 2 bleibt die Ablehnung im Bericht (`unchecked`) so wie sie ist.
3. **Median-Schwelle 16 ist ungeprüft** (nur der Mechanismus ist belegt). Vor Stufe 4 sollte ein Logo-Satz mit schwächeren Logos gemessen werden; bis dahin bleibt der Wert **vorab** (nicht an den 18/24 dieser Daten angepasst).
4. **Tonklassenregel (AAC vor MP3) erzeugt Konflikte bei verlustbehafteten Neukodierungen mit niedriger Bitrate** (BBB, TOS: 3 Konflikte von 13 Dateien aus Spurgründen). Das ist die konservative Seite; ob der Nutzer das so will, ist **Frage an den Nutzer** (Vorschlag: Bitrate je Codec in die Klasse einrechnen, erst messen).
5. **Spuren ohne Sprache** (`und` oder fehlend) machen jede Gruppe zum Konflikt (BBB `l_und`): wie in 8.1 erwartet; die Sprachwunschliste (Frage 6) wird dadurch dringlicher.
6. Stufe 2 kann auf dem Kern aufsetzen. Offen vor Stufe 4: Rollenwahl (1.), Logo-Messung (3.), Frage 6.

**Nicht geprüft:** Spurlesung der Kette (nur `ffprobe`), TS/PS/MXF-Spuren, `forced`/SDH aus MP4 (mov_text trägt sie nicht), HEVC 10 Bit, mehr als 30 Fassungen, Realfilme, Serien und Intros auf echtem Material, Laufzeit der Kandidatensuche bei großen Beständen (Selbstabgleich der 30 Dateien 0,5 s), Hash-Thread-Gleichheit auf allen 27 Dateien, Index-Reihenfolge bei `from_parts`.

---

## 8. Risiken und offene Fragen an den Nutzer

### 8.1 Risiken

| Risiko | Wirkung | Gegenmittel |
|---|---|---|
| Falsche Gruppe, Nutzer löscht ein anderes Video | Datenverlust | nie automatisch löschen; Sternprüfung; Belege je Kante im Bericht; Stichprobe in Stufe 4 |
| Fehlalarme bei Serien, Intros, Diashows, Standbildern | große Scheingruppen | Abdeckung statt Anteil, Qualität 50, Warnung ab 20 Mitgliedern; ungemessen (Korpus hat dieses Material nicht) |
| Phasenverlust bei 1 s gegen 1 s | verpasste K4, evtl. K2/K3 mit verschobenem Anfang | Stufe 0/1 messen; Rückfall dichte Anfrage für Verdachtsfälle |
| Abgelehnte Formate (`unsupported:`) | Gruppen unvollständig, Fassung falsch gewählt, weil die bessere nicht lesbar war | „nicht geprüft“-Liste mit Grund im Bericht; Bestandsscan |
| Spurinfo im Container fehlerhaft oder unvollständig (fehlende/falsche Sprache, `und`, Spur ohne Titel, Werte bei MXF/PS/TS nicht lesbar) | Dominanzregel wird falsch angewandt: eine Fassung gilt als „hat alles“, obwohl eine Sprache fehlt oder falsch beschriftet ist; oder umgekehrt zu viele Konflikte | `tracks_checked` und „nicht geprüft“ je Datei; Spuren ohne Sprache nie als Entsprechung; Schlüssel ist ein Schlüssel, kein Inhaltsvergleich (2.5); „entbehrlich“ nur bei vollständig gelesener Spurliste; Stichprobe in Stufe 4 mit Abgleich gegen `ffprobe`/Abspielen |
| Gleiche Sprache, anderer Ton (andere Synchronisation, anderer Mix, Tonverschiebung) | Fassung gilt als ersetzbar, obwohl der Ton ein anderer ist | im Bericht benannt; Ton-Fingerprint nur als spätere Stufe 6 |
| Zu viele Konflikte (viele Dateien mit seltenen Zusatzspuren) | Bericht wird unbrauchbar; Einsparung klein | Sortierung nach Platz, Zusammenfassung „nur Zusatzspuren in Sprache X“; optionale Sprachwunschliste (Frage 6) |
| Hochskalierte Fassung gewinnt wegen Auflösung | schlechtere Fassung behalten | Warnung bei niedriger Bitrate je Pixel; Reihenfolge änderbar |
| Kosten bei großen Beständen | Tage bis Wochen Hash-Zeit | inkrementell, K1 einmal dekodieren; Staffel in 4.1 |

### 8.2 Fragen an den Nutzer: entschieden am 2026-12-26

Die fünf Fragen sind beantwortet (Wortlaut kurz); eingearbeitet in die Abschnitte in der letzten Spalte.

| Nr. | Frage | Entscheidung (2026-12-26) | Wirkung |
|---|---|---|---|
| 1 | Bestand, Ordner | **Default gilt:** Filmbestand bis 10 000 Dateien, 1 h im Mittel; Stufe 4 und Bestandsscan dürfen auf dem Filmordner laufen, sobald der Nutzer den Ordner nennt; Ordner noch unbekannt | 4.1, 7 |
| 2 | „Beste Fassung“ | **Abweichung vom Default:** nicht nur Bild; **Audio und Untertitel zählen mit** | 2.2, 2.5, 5, 7, 8.1 |
| 3 | Teilkopien | **Default gilt:** nur als Beziehung melden, nie entbehrlich | 1, 3.3 |
| 4 | Crop, Spiegelung, Letterbox, Logo (K5) | **Default gilt:** nicht in Version 1 | 1, 3.5 |
| 5 | Testmaterial | **Default gilt:** ja, ffmpeg als Entwicklungswerkzeug erzeugt aus den 4 Blender-Filmen rund 30 Volllängen-Fassungen unter `testdata/` (nicht im Git) | 5.2 |
| 8 | Logo-Variante (neu aus Stufe 0) | **Entschieden (Empfehlung des Plans):** gilt **nicht** als Vollduplikat, sondern als Beziehung (Abdeckung wie Vollduplikat, aber Frames deutlich verändert), nie entbehrlich; die Abnahme „0 falsch-entbehrlich“ bleibt strikt | 1, 3.3, 7b |

**Noch offen (Details aus Entscheidung 2, mit Default):**

6. **Sprachwunschliste:** Sollen nur bestimmte Sprachen (z. B. `deu`, `eng`) als „nötig“ zählen, damit seltene Zusatzspuren nicht jede Gruppe zum Konflikt
   machen? *Default:* keine Liste, alle Sprachen zählen gleich (sicherste Einstellung, möglicherweise viele Konflikte); Option `--langs deu,eng` als spätere Erweiterung.
7. **Ton-Fingerprint (Stufe 6):** Soll später auch geprüft werden, ob gleichsprachige Tonspuren **inhaltlich** gleich sind? *Default:* nein, nur Container-Angaben; Frage erst
   nach Stufe 4, wenn der Bestand zeigt, ob gleiche Sprache bei verschiedenem Ton vorkommt.
   CPU-Stunden, vorher mit `--size smoke` geprüft.

## 9. Was gelesen, was gezählt und was nur angenommen ist

- **Gelesen:** [Work.md](../Work.md) Abschnitte 6 bis 11; [technik.md](technik.md) Abschnitte 1 bis 14; [kalibrierung.md](kalibrierung.md) ganz;
  [offen.md](offen.md) ganz; [nutzen.md](nutzen.md) Abschnitte 1 bis 4; [plan-xclip-filter.md](plan-xclip-filter.md) Gliederung und
  Abschnitte 8 bis 12; Kopf von [plan-performance.md](plan-performance.md) und dort die Dauer von `tears60.mov` und `bbb30.mp4`. Code:
  `src/main.rs` (Befehle, `index build`, `index query`, Abbruch bei übersprungenen Dateien), `crates/oxiframe-core/src/index.rs` (Format
  `OXIIDX02`, `IndexBuilder::add_video`, `query_video`, `query_video_aligned`, `run_query`, `frame`), `align.rs` (`Segment`, `AlignConfig`),
  `matching.rs` (`MatchConfig::default`), `api.rs` (`index_query`, `OPS`), `lib.rs` des Kerns, `crates/oxiframe-video/src/demux.rs` (`Track`,
  `Codec`, `Sample`), `pipeline.rs` (`Stats`), `src/eval.rs` (öffentliche Funktionen), `scripts/make-corpus.sh` (Varianten), `Cargo.toml`.
- **Gezählt** (in `/work/oxiframe/testdata/`): 1 206 Zeilen in `manifest.tsv` (je Kategorie 64, `samefilm` 48, `synthetic` 6), 1 206 Caches in
  `corpus/pdq/`, `corpus-q02/pdq/` und `corpus-q05/pdq/`, 301 Dateien in `corpus/cache/emb/`, 294 Clips mit `emb=1`, Längen der Basis-Clips
  (19 × 6 s, 22 × 15 s, 23 × 30 s), rund 27 überlappende Nachbarpaare von Basis-Clips (grobe `awk`-Auszählung).
- **Nicht geprüft / nur angenommen:** Phasenverlust bei Vollduplikaten mit gleichem Anfang; Paar-FPR Datei gegen Datei; Anfragezeiten auf echten
  Daten (nur Zufallshashes gemessen) und die lineare Hochrechnung auf 3,6 Mio. und 360 Mio. Frames; Laufzeit der Brute-Force-Bestätigung
  (0,1 s je Paar); Codecgewichte der Bitrate; ob `from_parts` die Frame-Reihenfolge je Video hält; ob die Bittiefe ohne Dekodieren lesbar ist;
  ob x265 im lokalen ffmpeg vorhanden ist; die Annahme 1 h je Video und 100 % Frames über Qualität 50; alle Aufwände.
- **Zusatz zu Entscheidung 2 (Spurinformation), im Code gelesen** (`crates/oxiframe-video/src/`: `demux.rs`, `mp4.rs`, `mkv.rs`, `mpegts.rs`, `mpegps.rs`, `pes.rs`, `mxf.rs`;
  Einzelheiten und Tabelle in 2.5): `Track` trägt nur den ersten Videostrom; MP4 liest je `trak` nur Handler, Zeitskala und Edit-List der anderen Spuren
  (`light_trak`), `stsd` nur für `vide`; MKV liest Spurnummer und `TrackType` aller Spuren, Codec-ID nur der ersten Videospur, keine Konstanten für Sprache, Kanäle, Samplerate,
  Flags; TS-PMT-Schleife sieht alle Ströme, behält nur den ersten Videostrom, Deskriptoren (`es_info`) werden übersprungen; PS wertet nur Stream-IDs `0xE0..=0xEF` aus; MXF liest laut
  Kopfkommentar nie Audio. **Nicht geprüft:** ob und wie vollständig reale Dateien Sprache, Kanäle und Flags enthalten; das Verhalten bei mehreren Tonspuren in MP4 mit
  `elng`/`mdhd`-Sprache; die Sound-Descriptoren in MXF; Untertitelformate in TS/PS; ob `ffprobe` und die Container-Lesung dieselben Spurzahlen ergeben; der Aufwand der Spurlesung (S/M-Angaben
  in Abschnitt 7 sind [geschätzt]); die Fuel-Kosten der Spurlesung im WASM-Kern; ob für Chromaprint oder CLAP eine brauchbare Rust-Umsetzung ohne C existiert (Work.md nennt beide nur als Plan).
