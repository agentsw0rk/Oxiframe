# Plan: weitere Formate für die WASM-Videokette (`oxiframe-video`)

Stand 2026-12-15, Branch `wasm-core`. Das ist ein Konzept mit kleinen Messungen. Im Repo wurde nur diese Datei angelegt.
Messwerkzeuge, Testclips und Logs liegen unter `/work/study/formats/` (siehe Abschnitt 12).

> **Hinweis (Stand nach Schritt 6 des [Plans ohne ffmpeg](plan-ohne-ffmpeg.md)):** Die CLI `oxiframe` nutzt seit Schritt 4 selbst die
> Videokette `oxiframe-video`; die hier genannten Ablehnungen (`unsupported:<grund>`) betreffen deshalb **auch die CLI** (Meldung mit Grund,
> Exit-Code 3, Zusammenfassung je Grund bei `index build`). Ein Format, das hier nicht nachgebaut wird, ist für die CLI nicht mehr hashbar.
> Mit „Referenz `oxiframe hash`“ ist im Folgenden die frühere ffmpeg-CLI gemeint, heute das Dev-Crate `crates/oxiframe-ffmpeg-ref` (und die
> Goldens unter `tests/golden/`). Die Reihenfolge der nächsten Etappen nach Nutzen für die CLI steht in
> [plan-ohne-ffmpeg.md](plan-ohne-ffmpeg.md) Abschnitt 4 (H.264 in TS/M2TS ist inzwischen erledigt, Etappe 6; dann NTSC-Soft-Telecine im PS,
> AVI-Demux mit MPEG-4 ASP, AV1 nach Bestand, VC-1 nur bei nachgewiesenem Bedarf; das ist eine Empfehlung, kein Beschluss).

**Referenz** war bei Erstellung dieses Plans `oxiframe hash` (CLI, `src/ingest.rs`). Die damalige CLI rief ffmpeg mit `-cpuflags 0` auf,
mit `-map 0:v:0 -fps_mode passthrough` und dem Filter `select='not(mod(n,N))',scale=iw:ih:flags=lanczos,format=rgb24`.
Installiert ist **ffmpeg 8.1.2-2ubuntu2** (libswscale 9.5.102). Zum Nachlesen lag der Quelltext von ffmpeg 8.1.2
unter `/work/study/formats/ffmpeg-src/` (nur gelesen). Die Binärdateien `oxiframe` und `oxiframe-video` stammen vom
15.12. 06:55 bzw. 07:18. Danach kamen nur noch Doku-Commits.

Kennzeichnung: **[gemessen]** = hier gemessen; **[gelesen]** = im Quelltext oder Bericht gelesen;
**[vermutet]** = Einschätzung ohne Beleg.

**Wichtig vorab:** Welche Formate in den Filmen des Nutzers wie oft vorkommen, ist **unbekannt**.
Bekannt sind nur zwei Angaben: ein Hausstandard (XDCAM HD422 in MXF) und „MKV kommt oft vor“.
Alle Häufigkeitsangaben unten sind allgemeine Einschätzungen.

## 0. Kurzfassung und Übersicht

1. **Der Hausstandard XDCAM HD422 ist bitgleich machbar.** Das ist MXF OP1a mit MPEG-2 422P@HL, 1080i25,
   4:2:2, 8 Bit und 50 Mbit/s. Gemessen ist Folgendes:
   - Ein fremdes, reines Rust-Crate (`filmcraft-mpeg2v`, MIT/Apache) dekodiert bitgleich zu ffmpeg,
     wenn seine Gleitkomma-IDCT durch einen Nachbau von ffmpegs `simple_idct` (rund 100 Zeilen) ersetzt wird.
     Das gilt für 3250 von 3250 Bildern, nämlich einen 10-s- und einen 120-s-Clip 1920×1080i.
   - Die Wandlung 4:2:2 → RGB24 ist der bekannte Tabellenpfad (`yuv422p_rgb24_c`), jede Luma-Zeile mit ihrer
     eigenen Chroma-Zeile. Ein Rust-Nachbau war bitgleich.
   - Ende-zu-Ende stimmen 10 von 10 PDQ-Hashes mit der CLI überein.
   - Es fehlt ein **MXF-Demuxer mit `read_at`**, also ohne die ganze Datei im Speicher; 2 h sind etwa 54 GB.
     Ein fertiges Crate dafür gibt es nicht. Aufwand: **M bis L**.
2. **Drei Fälle lieferten stumm falsche Hashes; seit Etappe 0 (2026-12-15) werden sie abgelehnt** (`unsupported:container_crop`, `unsupported:rotation`). Nachbau: Etappe 2 (erledigt 2026-12-15, siehe dort).
   - Matroska `PixelCrop*` [gemessen]: Die CLI beschneidet, `oxiframe-video` nicht. PDQ-Abstand im Mittel 29 bis 34 Bit.
   - H.264-SEI „Display Orientation“ [gemessen]: Die CLI dreht, `oxiframe-video` nicht. Abstand im Mittel 126 Bit.
   - MP4-Box `clap` [gemessen 2026-12-15]: ffmpeg 8.1.2 beschneidet H.264 danach (`mov_read_clap` legt `FRAME_CROPPING` an, die CLI setzt den `crop`-Filter); der Demuxer las sie nicht.
3. **Billig und bitgleich (S) sind diese H.264-Fälle** (Decoder und RGB gemessen):
   - 4:0:0 (Grau): ffmpeg liefert `yuvj420p` mit Chroma 128.
   - 4:2:2 mit 8 Bit.
   - 4:2:2 mit 10 Bit: auf 8 Bit runden mit `(x+2)>>2`, dann die 4:2:2-Tabelle.
   - Interlaced (MBAFF/PAFF) und `fake-interlaced`.
   - Drehung um 90/180/270° und Spiegelung, also reine Pixelumordnung.
   - Ungerade Breite: die letzte Spalte wird schwarz.
4. **Mittel (M) sind H.264 4:2:0 mit 10 Bit und ungerade Höhe.** Beide laufen in swscale über den allgemeinen
   Skalierer mit Lanczos-Chroma-Interpolation. Das ist nachbaubar, aber mehr Code und mehr Risiko.
   Die „nahezu gleiche“ Variante weicht im Mittel um 0,1 bis 0,5 Bit ab (höchstens 2 Bit).
5. **HEVC später**, 4:4:4 und Exoten nein. Matroska ist im Kern robust: Spurauswahl, Cover, Untertitel,
   Live-Cluster und Zeitversatz wurden gemessen und sind gleich zur CLI.

| # | Kategorie | Befund (Kurz) | Aufwand | Risiko | Nutzen (Häufigkeit, Einschätzung) | Empfehlung |
|---|---|---|---|---|---|---|
| A | **XDCAM HD422 in MXF** (Hausstandard) | Decoder (gepatchtes Crate) und RGB bitgleich [gemessen]; MXF-Demux fehlt | M–L (10–15 Tage) | mittel: echte Sony-/Avid-MXF weichen von ffmpeg-MXF ab; Crate jung | sehr hoch (Hausstandard) | **Etappe 1** |
| B | Stumm falsche Hashes (MKV PixelCrop, H.264-SEI-Drehung, MP4 `clap`) | 3 gemessen; Ablehnung erledigt 2026-12-15 | S | keines | selten | **Etappe 0 erledigt** |
| C | Matroska-Sonderfälle | 8 Fälle gleich [gemessen]; Lacing, ContentEncoding, ohne DefaultDuration werden abgelehnt | S–M | gering | hoch (MKV häufig) | Etappe 2 |
| D | Drehung/Display Matrix | ffmpeg dreht automatisch, vor `scale`; ist Pixelumordnung [gemessen] | S | gering | mittel (Handyvideos), in Filmen selten | Etappe 2 |
| E | Ungerade Breite / ungerade Höhe | Breite: Tabellenpfad, letzte Spalte 0 [gemessen]; Höhe: allgemeiner swscale-Pfad | S / M | Höhe: mittel | selten (Elephants Dream) | Breite Etappe 2, Höhe Etappe 4 |
| F | H.264 interlaced | rust_h264 bitgleich (MBAFF, fake-interlaced, 70 JVT-Feldvektoren); kein Deinterlacing im Hashpfad | S | gering | mittel (TV-Mitschnitte, Blu-ray 1080i) | Etappe 2 |
| G | H.264 4:2:2 8/10 Bit, Grau | Decoder und RGB bitgleich [gemessen] | S | gering | gering bis mittel (XAVC/AVC-Intra in Sendeanstalten) | Etappe 2 |
| H | H.264 4:2:0 10 Bit (Hi10P) | Decoder bitgleich; RGB braucht den allgemeinen swscale-Pfad | M | mittel | mittel (Anime-Rips in MKV) | Etappe 4 |
| I | 4:4:4 (H.264 High 4:4:4) | rust_h264 kann es nicht | L | hoch | sehr selten | nein |
| J | HEVC | **Stufe B gebaut (2026-12-16):** MP4/MKV, Main/Main10 4:2:0, bitgleich auf 18 Clips, großen Clips und zwei Langläufen (500 s, 8 Bit 1080p und 10 Bit 720p, nativ und WASM); FATE-Vektoren: 139 bitgleich, 49 benannt abgelehnt, 0 stumm falsch. WASM 3,3e9 (8 Bit 1080p) bzw. 2,0e9 (10 Bit 720p) Fuel je Sekunde Film im Überspring-Modus | L | mittel | mittel (neuere MKV-Rips, 10 Bit) | Etappe 5 (Stufe B fertig, Bestandsnachweis offen) |
| K | MPEG-4 ASP, VP9, AV1, VP8, MPEG-2 außerhalb MXF | Crates vorhanden, Reife unterschiedlich | je M–L | verschieden | gering bis mittel | MPEG-2 in MKV/TS nach Etappe 1 billig; Rest später/nein |
| L | Weitere Container (fMP4, TS, AVI, gleiche PTS) | abgelehnt mit Namen | je M | mittel | gering bis mittel | nach Bedarf |

## 1. Hausstandard: XDCAM HD422 in MXF OP1a (Hauptziel)

Vorgabe: MXF OP1a (SMPTE RDD 9 / ST 378), MPEG-2 Video 422P@HL, 50 Mbit/s, 1920×1080, 25i, oberes Feld zuerst,
8 Bit, 4:2:2, BT.709; Audio 8× Mono PCM 48 kHz 24 Bit.

### 1.1 Testmaterial [gemessen]

`/work/study/formats/tools/mkxd.sh` baut aus `big_buck_bunny.mp4` einen Clip mit ffmpeg. Der Weg ist
50p → `tinterlace=interleave_top`, also echte Bewegung zwischen den Halbbildern. Die Kodierung:
`mpeg2video -pix_fmt yuv422p -profile:v 0 -level:v 2 -b:v 50M -minrate 50M -maxrate 50M -bufsize 17825792 -g 12 -bf 2
-flags +ildct+ilme -top 1 -dc 10 -intra_vlc 1 -non_linear_quant 1 -qmax 28`, BT.709 markiert, 8 × `pcm_s24le` mono, `-f mxf`.

- ffprobe meldet: `mpeg2video` Profil 4:2:2, Level 2 (High), `yuv422p`, `field_order=tt`, Zeitbasis 1/25,
  `r_frame_rate = avg_frame_rate = 25/1`, dazu 8 Audiospuren. Erzeugt wurden `xd10.mxf` (10 s, 74 MB) und
  `xd120.mxf` (120 s, 900 MB).
- `non_linear_quant` verlangt in ffmpeg `-qmax 28`. Das ist ein Hinweis für spätere Testskripte.
- **Grenze:** Das ist ffmpeg-MXF, nicht Sony-MXF. Echte XDCAM-Dateien haben andere Eigenschaften:
  - ein System Item je Content Package (SMPTE 385M),
  - AES3-Audioelemente,
  - Body-Partitionen etwa alle 10 s,
  - Index im Footer oder verteilt,
  - eventuell ANC-Daten (ST 436).

  **Eine echte Datei aus dem Bestand des Nutzers ist für die Abnahme unverzichtbar.**

### 1.2 Was die CLI heute auf MXF tut [gemessen]

- `oxiframe hash xd120.mxf` läuft ohne Fehler: 120 Hashes für 120 s, Zeiten 0,0 bis 119,0 s,
  Frame 0 bis 2975 (N = 25). Wanduhr 18,8 s, CPU 25,2 s bei Last 5 bis 7. Es wurden 3000 Bilder dekodiert.
- **Kein Deinterlacing im Hashpfad.** `src/ingest.rs` setzt keinen Deinterlace-Filter. `vf_scale` läuft mit
  `interl:0` (im Debug-Log gesehen). Gehasht wird also das gewebte Vollbild, mit Kammartefakten bei Bewegung.
- **Zeiten:** ffmpegs `mxfdec` setzt die PTS aus der Index Table [gelesen, `mxf_compute_ptses_fake_index`]:
  - Das Bild an Speicherposition *x* bekommt die Anzeigeposition *x* + `TemporalOffset[x]`.
  - `first_dts = -max(TemporalOffset)`.
  - Zeitbasis = Edit Rate (1/25).

  Gemessen beginnen die Paket-PTS mit 0, 3, 1, 2, 6, 4, 5, … und die DTS mit -1, 0, 1, …
  `select=not(mod(n,25))` zählt die ausgegebenen Bilder in Anzeigereihenfolge, also jedes 25. Vollbild.
  Der Timecode der Datei geht nicht in die PTS ein [gelesen]. Ein Startversatz würde ohnehin von `normalize_times` abgezogen.
- **Kalibrierung (nur Anmerkung):** PDQ wird auf Vollbildern mit Halbbild-Kämmung berechnet.
  - Zwei 25i-Dateien vom selben Material vergleichen sich gut.
  - Gegen progressive oder deinterlacte Kopien desselben Inhalts (Web-Fassung) liegt der Hamming-Abstand
    bei Bewegung vermutlich höher [vermutet, nicht gemessen].
  - Die Schwellen in `docs/kalibrierung.md` wurden nicht auf 25i-Material geprüft.

### 1.3 MPEG-2-Decoder in Rust

Crates (crates.io, 15.12.2026; nur heruntergeladen und gelesen, ein Crate danach gebaut):

| Crate | Version, Lizenz | Umfang | Stand | Eignung |
|---|---|---|---|---|
| `filmcraft-mpeg2v` | 0.9.0 (erstellt 2026-11-04, 1 Version, **kein Repo-Link**), MIT OR Apache-2.0 | 4,9 k Zeilen, `unsafe_code = "forbid"`, Abhängigkeiten `thiserror` (+ optional `rayon`) | MPEG-1/2, 4:2:2-Profil (XDCAM HD422, IMX), Feld- und Vollbilder, Field-DCT, 16×8, Dual Prime, Alternate Scan, Non-linear q, 10-Bit-DC; baut für wasm32 | **gut, nach IDCT-Tausch bitgleich (gemessen)** |
| `oxideav-mpeg12video` | 0.0.15, MIT | 95 k Zeilen, Teil des oxideav-Ökosystems (`oxideav-core`) | Clean-room, inklusive Encoder | nicht geprüft; groß, 0.0.x |
| `na_mpeg2_decoder` | 0.1.0, MPL-2.0 | 6 k Zeilen, mehrere Abhängigkeiten | `simple_idct` mit ffmpeg-Konstanten, also offenbar aus ffmpeg abgeleitet; Lizenzlage unklar | nicht empfohlen |

**IDCT** [gelesen, gemessen]:
- MPEG-2 schreibt keine exakte IDCT vor, nur die Genauigkeit nach IEEE 1180. Bitgleichheit verlangt deshalb
  **ffmpegs IDCT**.
- `ff_idctdsp_init` wählt bei 8 Bit und `idct_algo` auto im C-Pfad `ff_simple_idct_{put,add}_int16_8bit`
  (`simple_idct_template.c`, W1..W7, ROW_SHIFT 11, COL_SHIFT 20, DC-Abkürzung je Zeile, Zwischenwerte als `int16`).
- `-cpuflags 0` gilt in der CLI global, also auch für den Decoder. Auf `xd10` waren `-cpuflags 0` und SIMD
  trotzdem byte-gleich [gemessen].

Messung (`/work/study/formats/m2v-exp/`):
- `filmcraft-mpeg2v` wurde in zwei Varianten gebaut: original und mit `src/idct_ff.rs`, einem Nachbau von ffmpegs
  simple_idct, rund 100 Zeilen.
- Vor dem Bauen wurde der Quelltext geprüft: keine Prozess-, Netz- oder Dateisystemaufrufe in `src/`,
  `unsafe` verboten. Ausgeführt wurde mit `env -i`, `unshare -rn` und `ulimit`.
- Verglichen wurde mit `ffmpeg -cpuflags 0 -threads 1 … -f rawvideo -pix_fmt yuv422p`:

| Variante | xd10 (250 Bilder) | xd120 (3000 Bilder) |
|---|---|---|
| Crate original (f32-IDCT) | 12,7 Mio. von 1,04 Mrd. Bytes anders (Rundung) | – |
| Crate mit ffmpeg-`simple_idct` | **BITGLEICH** | **BITGLEICH** (md5 gleich) |

Noch zu prüfen (Etappe 1; Ergebnisse siehe Etappe 1b unten: Generator-Ströme 0 Abweichungen, führende B-Bilder verworfen wie bei ffmpeg, kein Sony-Strom):
- **Feldbilder und Dual Prime:** Der ffmpeg-Encoder schreibt keine Feldbilder, kein 16×8 und kein Dual Prime.
  Das Crate enthält einen Generator für solche Ströme (`synth_tests.rs`), bisher nur mit Toleranz gegen ffmpeg verglichen.
- **Offene GOPs am Stromanfang:** Wie verfährt ffmpeg mit führenden B-Bildern?
- **Ein Sony-Strom.**

### 1.4 RGB-Wandlung 4:2:2 [gemessen, gelesen]

- Pfad in swscale: `yuv422p` → `rgb24` bei gerader Höhe ist der Sonderkonverter `yuv422p_rgb24_c`
  (`swscale_unscaled.c`: Bedingung `!(dstH & 1)`; `yuv2rgb.c`: `YUV422FUNC`).
- Luma-Zeile *y* nutzt Chroma-Zeile *y*; horizontal deckt ein Chroma-Paar 2 Pixel ab. Es gibt kein Dithering
  und keine Interpolation, dieselben Tabellen wie für 4:2:0. Der Interlaced-Merker hat keinen Einfluss.
- Gemessen mit `tools/yuvconv`: Rust, Tabellen aus `crates/oxiframe-video/src/yuv.rs`, 4:2:2 zeilenweise.
  Bitgleich zu ffmpeg auf 30 Bildern `xd10` (BT.709, begrenzter Bereich) und 20 Bildern `p422.mp4` (BT.601).
- Ende-zu-Ende: Ausgabe des Rust-Decoders → `yuvconv` → PDQ (über `oxiframe hash` auf RGB-Rohvideo).
  Alle 10 Hashes und Qualitäten waren gleich der CLI-Liste von `xd10.mxf`.
- **Farbmatrix:** Die Kette braucht dieselbe Rangfolge wie bei H.264. Werte aus dem Bitstrom
  (`sequence_display_extension.matrix_coefficients`) gehen vor den Werten aus dem MXF-Descriptor
  (`mxfdec` liest `ColorSpace`/`CodingEquations`, `ColorRange` aus Black/White Ref Level) [gelesen].
- **Fehlen beide Farbangaben, rechnet swscale mit BT.601**, auch bei HD. Das ist nachzubauen, nicht zu
  „korrigieren“. Ob Sony-XDCAM die Extension schreibt, ist ungeprüft.

### 1.5 MXF-Demuxer

**Crates** [gelesen]:
- `filmcraft-mxf` 0.9.0 (MIT/Apache, 3,2 k Zeilen, ohne Abhängigkeiten, WASM): OP1a/OP-Atom, Index Tables,
  Temporal Offsets, Frame- und Clip-Wrapping. **API über die ganze Datei als `&[u8]`**, also für 2-h-Dateien
  (etwa 54 GB) in WASM unbrauchbar. Taugt als Lesevorlage oder als zweites Orakel in Tests.
- `st377-1` 0.10.0 (rust-broadcast, MIT/Apache, `no_std`+`alloc`): KLV, Partitionen, Header-Metadaten.
  Index Tables und Descriptors sind ausdrücklich **nicht** dekodiert.
- `mxf` 0.1.2 (2017) ist veraltet. `veloster-mxf`/`veloce-mxf` (unter 100 Downloads) wurden nicht geprüft.

**Empfehlung:** eigener Demuxer `mxf.rs` im Stil von `mp4.rs`/`mkv.rs`. Gelesen wird nur über `read_at`, die
Ausgabe ist dieselbe Pakettabelle `Track`/`Sample`. Geschätzt 1000 bis 1500 Zeilen. Inhalt:

1. **Run-in** (bis 64 KiB) und Header Partition Pack. Partitionen über die `FooterPartition`-Angabe oder
   die **RIP** (Random Index Pack, optional) finden; ersatzweise Partitionen der Reihe nach ablaufen.
2. **Header-Metadaten** der vollständigsten Partition (closed complete vor open complete und so weiter):
   - Primer Pack für dynamische Tags,
   - Preface → ContentStorage → Material Package → Source Clip → File Package Track mit Track Number,
     Edit Rate und Origin,
   - Descriptor: CDCI/MPEG Video Descriptor mit Frame Layout, Stored/Sampled/Display Size, Farbe, Field Dominance.
3. **Index Table Segments:**
   - Felder: IndexEditRate, IndexStartPosition, IndexDuration, EditUnitByteCount (0 = VBR), IndexSID/BodySID,
     DeltaEntryArray, IndexEntryArray (TemporalOffset, KeyFrameOffset, Flags, StreamOffset).
   - Segmente können in Header, Body oder Footer liegen und doppelt vorkommen.
4. **Essence:**
   - Frame-wrapped GC-Bildelemente (Schlüssel `06.0e.2b.34.01.02.01.01.0d.01.03.01.15.xx.xx.xx`).
   - Ihren Dateioffset aus StreamOffset plus Body-Offset der Partition berechnen, oder die KLVs der
     Body-Partitionen der Reihe nach lesen wie ffmpeg.
   - Am sichersten ist beides mit Gegenprüfung.
   - System Items, Audio (8 × PCM), ANC-Daten und KLV-Fill überspringen.
5. **PTS** genau wie `mxf_compute_ptses_fake_index`; `avg_frame_rate` = Edit Rate. Bei MXF ohne Index Table
   setzt ffmpeg nach dem Code keine Reorder-PTS. Das Verhalten ist nicht gemessen → zunächst
   `unsupported:mxf_no_index`.
6. **Ablehnen mit Namen:**
   - Clip-Wrapping, OP-Atom, OP1b und höher, Verschlüsselung (ST 429-6),
   - mehrere Essence Container für Video,
   - unvollständige oder wachsende Dateien (offene Footer ohne Index),
   - andere Bildcodecs (AVC-Intra/XAVC, DNxHD, ProRes, JPEG 2000, D-10/IMX).

Fallstricke:
- BER-Längen mit 4, 8 oder 9 Bytes.
- KLV-Fill mit wechselnder Versionsbyte im Schlüssel.
- Index-Segmente, die sich überlappen.
- `IndexDuration` < Zahl der Elemente.
- Byte-Offsets über 4 GB; 180 000 Bilder je 2 h, die Pakettabelle ist mit etwa 24 B je Paket unkritisch.
- Body-Partitionen ohne Essence.
- Footer ohne Header-Metadaten.

**Teile/Päckchen:** XDCAM nutzt Long GOP (N = 12, M = 3). Der ffmpeg-Clip hat **offene GOPs** [gemessen:
Keyframe-Paket mit PTS 12 bei DTS 9, danach B mit PTS 10, 11]. Teilgrenzen nur an GOPs mit `closed_gop = 1`,
oder den Vorgänger-GOP mitdekodieren und dessen Bilder verwerfen. Der Überspring-Modus geht wie bei H.264:
MPEG-2-B-Bilder sind nie Referenz. Im Testclip sind 66 % der Bilder B-Bilder mit 62 % der Bytes [gemessen].

### 1.6 Geschwindigkeit (Schätzung, nicht in WASM gemessen)

- Nativ, ein Thread, CPU-Zeit bei Last 5 bis 7, `xd10` (250 Bilder 1080i):
  - ffmpeg `-cpuflags 0`: 1,36 s,
  - ffmpeg SIMD: 0,89 s,
  - Rust-Crate mit ffmpeg-IDCT: **2,97 s (11,9 ms je Bild, 2,2 × ffmpeg C)**, Spitzenspeicher 83 MB.
- WASM, **Schätzung**: Bei H.264 war WASM (Fork mit simd128) etwa 1,5-mal so langsam wie nativ. Das Crate ist
  skalar, also 1,5 bis 2,5 × → etwa 18 bis 30 ms je Bild.
- Hochrechnung 2 h = 180 000 Bilder:

| Modus | CPU-Zeit (Schätzung) | Fuel (bei 8,5–9·10⁹ Fuel/s wie bei H.264) |
|---|---|---|
| Voll | 54 bis 90 min | 3·10¹³ bis 5·10¹³ |
| Skip | 25 bis 45 min | 1,3·10¹³ bis 2,4·10¹³ |

- Dazu kommen 7200 RGB-Wandlungen plus PDQ bei 1080p (klein). Der Speicher liegt bei 100 bis 150 MiB, weil
  4:2:2-Bilder bei 1080 Zeilen größer sind.
- **E/A:** 2 h XDCAM sind etwa 54 GB. Im Überspring-Modus müssen B-Pakete nicht gelesen werden.
  Bei kalter Platte (200 MB/s) dauert ein Volllauf allein für das Lesen etwa 4,5 min.
- Optimierung später, falls nötig: simd128 in IDCT und MC wie beim H.264-Fork.

### 1.7 Aufwand, Risiko

- Aufwand gesamt **10 bis 15 Arbeitstage**: Demuxer 5 bis 7, Decoder-Einbindung und Vendoring 2 bis 3,
  Tests und Doku 3 bis 5.
- Risiken:
  - (1) Echte MXF-Varianten (Sony, Avid, Harmonic) brechen den Demuxer. Gegenmittel: echte Dateien früh,
    sonst Ablehnung mit Namen.
  - (2) Das Crate ist sehr jung (eine Version, kein Repo-Link, Herkunft unklar). Gegenmittel: unter
    `third_party/` vendoren wie `rust_h264`, mit ORIGIN.md, eigenem Review und eigenen Tests.
  - (3) Der IDCT-Nachbau stammt aus ffmpeg (LGPL-2.1+), wie schon `yuv.rs`. Lizenzvermerk nötig.
  - (4) Wie ffmpeg defekte Ströme verdeckt, ist nicht nachgebaut; die Kette meldet `decode:`.

## 2. Stumm falsche Hashes (sofort)

| Fall | Befund | Beleg |
|---|---|---|
| Matroska `PixelCropTop/Bottom/Left/Right` | ffmpeg 8 exportiert sie als `AV_PKT_DATA_FRAME_CROPPING`. Die CLI fügt per Default (`apply_cropping=all`) einen `crop`-Filter vor `scale` ein. `mkv.rs` ignoriert die Elemente | [gemessen] `cropb.mkv` (unten 8): CLI 640×352, `oxiframe-video` 640×360, Abstand im Mittel 29,1 Bit, alle 192 Bilder anders; `cropt.mkv` (oben 10): Mittel 33,8. CLI = physisch beschnittener Clip (0 Bit) |
| H.264-SEI Display Orientation (Typ 47) | Der Decoder hängt eine Display Matrix an das Bild; die CLI dreht danach (`ffmpeg_filter.c`: Matrix aus den Frame-Side-Data, bei Wechsel neuer Filtergraph). Die Kette ignoriert die SEI | [gemessen] `sei90.mp4` (`h264_metadata=display_orientation=insert:rotate=90`): CLI = `transpose=cclock` (0 Bit), `oxiframe-video` liefert ungedreht (Mittel 125,5 Bit, kein Fehler) |
| MP4/MOV `clap` (Clean Aperture) | `mov_read_clap` legt ebenfalls `FRAME_CROPPING` an [gelesen]; `mp4.rs` liest `clap` nicht | [gemessen 2026-12-15] Clip mit eingefügter `clap`-Box (Apertur 600×340 in 640×360, Rand 20/20/10/10): CLI liefert 600×340, `oxiframe-video` lieferte den unbeschnittenen Hash (gleich `plain.mp4`). Neutrale, übergroße oder nur versetzte Apertur: ffmpeg ignoriert, CLI = `plain.mp4` |

- **Rundung beim Container-Beschnitt** [gemessen, gelesen]: Der `crop`-Filter rundet ohne `exact` x, y, w und h
  auf das Chroma-Raster ab (4:2:0: gerade). Beispiel: `PixelCropTop=5` ergibt 354 statt 355 Zeilen.
- **Sofortmaßnahme (Etappe 0):** Alle drei Fälle mit `unsupported:container_crop` bzw. `unsupported:rotation`
  ablehnen, also SEI 47 im ersten Zugriff jedes Pakets prüfen. Erst in Etappe 2 nachbauen.

## 3. Ungerade Bildgrößen

Ursache heute: `check_sps` lehnt ungerade Ausgabegrößen ab, und `YuvToRgb::convert` verlangt gerade Maße.
In H.264 4:2:0 entsteht eine ungerade Größe nur über den Container-Beschnitt, denn die SPS-Crop-Einheit ist 2.
Beispiel Elephants Dream: SPS 720×406, MOV 720×405.

Verhalten von swscale (ffmpeg 8.1.2) [gelesen, gemessen mit `odd_*.mp4`, `stsd` gepatcht]:

| Fall | Pfad | Ergebnis | Nachbau |
|---|---|---|---|
| Breite ungerade, Höhe gerade (639×360) | Tabellenpfad `yuv2rgb_c_24_rgb` (Bedingung prüft nur `dstH & 1`) | die letzte Spalte bleibt **schwarz (0,0,0)**, sonst wie gehabt. Mit `yuvconv` bitgleich [gemessen, 20 Bilder]. Die Spalte wird von swscale nie geschrieben; dass sie 0 ist, kommt vom frischen Puffer. Deterministisch in 2 Läufen × 30 Bildern | **S** |
| Höhe ungerade (640×359, 639×359) | allgemeiner Skalierer: Luma 1:1 (Filtergröße 1), Chroma vertikal von 180 auf 359 Zeilen mit **Lanczos** interpoliert; bei ungerader Breite zusätzlich `SWS_FULL_CHR_H_INT` („Forcing full internal H chroma due to odd output size“, `utils.c`) | „Tabellenpfad auf 360 Zeilen, dann beschneiden“ ist **nicht** bitgleich: 77 770 von 689 280 Bytes anders, 311 Zeilen betroffen | **M** |

Abweichung der Näherung „Tabellenpfad + beschneiden“ in PDQ, 192 Bilder [gemessen]:
640×359 im Mittel 0,10 Bit (höchstens 2); 639×360 0,27 (höchstens 2); 639×359 0,49 (höchstens 2).

Für die ungerade Höhe ist ein Nachbau des allgemeinen Pfads nötig:
- `initFilter` (Lanczos, Phasen, Randbehandlung),
- vertikaler Skalierer (`vscale.c`),
- `yuv2rgb24_X_c` bzw. `_full_X_c`.

Die Koeffizienten berechnet ffmpeg in `double` (sin/cos). Bei 2:1-Upsampling gibt es nur zwei Phasen, die Tabelle
lässt sich also je Fall festlegen und aus ffmpeg-Läufen prüfen. Damit entfällt das Risiko, dass libm in WASM anders
rundet. Aufwand **M (4 bis 6 Tage)**, Nutzen gering. Empfehlung: Breite in Etappe 2, Höhe in Etappe 4.

**Korrektur und Stand 2026-12-16 (Etappe 4 erledigt):** Die Annahme "bei 2:1-Upsampling nur zwei Phasen" gilt nur für ein
Bild, dessen Chroma-Höhe genau halb so groß ist wie die Ausgabe. Bei ungerader Höhe (359 Zeilen, Chroma 180) hat jede
Zeile ihre eigene Phase; eine feste Tabelle ist nicht möglich. Gebaut ist deshalb `crates/oxiframe-video/src/swscale.rs`
mit einer eigenen, deterministischen `sin_det` (nur + − × ÷, Doppel-Doppel-Arithmetik, kein libm, kein `std`-`sin`).
Begründung: die Filter (Position, Größe, Koeffizienten) sind für **alle** Größen 3 bis 4320 gleich zu ffmpegs Filtern
mit glibc-`sin` (ausführlicher, ignorierter Test, 207 s); `sin_det` selbst weicht bei 56 von 40 000 Argumenten um 1 ULP ab,
ohne Folge für die fertigen 14-Bit-Koeffizienten. Rechnet der Host die Koeffizienten selbst mit seinem `sin`, bleibt das
Risiko eines anderen libm; deshalb nicht verwendet. Der Pfad ist bitgleich auch für ungerade Breite (volle Chroma),
10 Bit und nach Container-Beschnitt (YUV-Ebenen werden zuerst zugeschnitten). Noch abgelehnt: ungerade Größe mit Drehung
(`odd_size`/`rotation`), Beschnitt auf ungeradem Bild (`odd_size`), Seiten über 4320 (`size`).

## 4. Drehung und Display Matrix

[gelesen: `fftools/ffmpeg_filter.c`, `get_rotation`; gemessen: `rot90/180/270`, `hflip`, `rot90h`]

- Die CLI hat `autorotate` an (Default). `ingest.rs` setzt nichts dagegen.
- Vor den Nutzerfilter (`select,scale`) setzt ffmpeg in dieser Reihenfolge:
  `crop` (Container-Beschnitt), dann `transpose`, `hflip` oder `vflip`.
  Die Matrix kommt aus den Frame-Side-Data: MP4 `tkhd` über die Stream-Side-Data, H.264-SEI je Bild.
- Abbildung nach `theta = -round(av_display_rotation_get)`:
  - 90 → `transpose=cclock_flip` bei m[3] > 0, sonst `clock`;
  - 180 → `hflip` bei m[0] < 0, `vflip` bei m[4] < 0;
  - 270 → `transpose=clock_flip` bei m[3] < 0, sonst `cclock`;
  - 0 mit m[4] < 0 → `vflip`;
  - andere Winkel → `rotate` mit Interpolation → **ablehnen**.
- Gemessen ist jeder Fall **gleich einem physisch per YUV gedrehten Clip** (0 Bit über 192 Bilder), auch Drehung
  plus Spiegelung (`clock_flip`).
- Bei geraden Maßen ist die YUV-Umordnung gleich der Umordnung der RGB-Pixel. 2×2-Chromablöcke bleiben dabei
  2×2-Blöcke, und die Tabellenwandlung ist pixelweise [gelesen, logisch]. Die Kette kann also nach `yuv→rgb`
  drehen; dann ist die Breite für PDQ die alte Höhe.
- Wechselt die Matrix mitten im Strom (SEI), baut ffmpeg den Filtergraph neu. Der Nachbau muss je Bild drehen
  oder bei Wechsel ablehnen.
- Aufwand **S (1 bis 2 Tage)**, mit Tests für alle 8 Matrizen und die SEI. Nutzen in Spielfilmen gering, bei
  Handyvideos hoch.

## 5. Interlaced H.264 (PAFF, MBAFF, Feldcodierung)

- **Decoder:** Laut `logs/conf-rust_h264.tsv` sind alle Feld-, PAFF- und MBAFF-Vektoren der JVT-Suite bitgleich
  (unter anderem CVPA1, CAMA*, CVFI*, camp_mot_fld/mbaff/picaff, Sharp_MP_Field/PAFF, CAPAMA3, 70 Vektoren) [gelesen].
- Neu gemessen ist `rust_h264` 0.6.1 bitgleich zu ffmpeg `-cpuflags 0` auf zwei Clips:
  - `ilace.mp4`: x264 `+ildct+ilme`, TFF, also MBAFF;
  - `fakeil.mp4`: x264 `fake-interlaced`, also `frame_mbs_only=0`, aber progressive Bilder. So ist Blu-ray
    1080p25 oft kodiert.
- **Hashpfad:** Es gibt kein Deinterlacing (`ingest.rs`, `vf_scale interl:0`). Die RGB-Wandlung hängt nicht am
  Interlaced-Merker: direkt gewandelt ist gleich über Rohvideo ohne Merker gewandelt [gemessen, 20 Bilder].
- Zu ändern:
  - die Prüfung `frame_mbs_only_flag` in `check_sps`;
  - Matroska `FlagInterlaced` nicht mehr ablehnen;
  - die SPS-Crop-Einheit in Y ist bei Feldcodierung 4. Das prüft `rust_h264` bereits.
- **Offen:** Zwei Felder in getrennten Paketen (MPEG-TS) — in MP4/MKV liegt je Paket ein Vollbild.
  Ungepaarte Felder am Stromende. Der Überspring-Modus mit nicht-referenzierten Feldern.
- Aufwand **S (1 bis 2 Tage)**, Risiko gering. Nutzen: TV-Mitschnitte und Blu-ray-Remuxe (1080i) in MKV.

## 6. H.264 mit 10 Bit, 4:2:2, 4:4:4, Grau

| Format | rust_h264 | ffmpeg-Pfad nach rgb24 | bitgleich nachbaubar? | Aufwand |
|---|---|---|---|---|
| 4:0:0 (Grau) | ja: Ausgabe 4:2:0, U/V = 128 | ffmpeg liefert ebenfalls `yuvj420p` mit U/V = 128 [gemessen]; Bereich aus der VUI (x264 setzt full) | **ja**, Tabellenpfad, bitgleich gemessen (`gray.mp4`) | S |
| 4:2:2 8 Bit | ja (Hi422-Vektoren und `p422.mp4` bitgleich) | `yuv422p_rgb24_c` | **ja**, gemessen | S |
| 4:2:2 10 Bit | ja (PPH422I*, Hi422FR*, `p422_10.mp4` bitgleich) | allgemeiner Pfad, im Ergebnis gleich „auf 8 Bit runden mit `min(255,(x+2)>>2)`, dann 4:2:2-Tabelle“ | **ja**, gemessen mit `yuvconv round` (0 von 13,8 Mio. Bytes anders; Abschneiden `>>2`: 9,2 Mio. anders) | S |
| 4:2:0 10 Bit (High10, Hi10P) | ja (PPH10I*, `p10.mp4` bitgleich) | allgemeiner Pfad mit vertikaler Lanczos-Chroma-Interpolation | **ja, erledigt in Etappe 4 (bitgleich)** | M |
| 4:4:4 (High 4:4:4 Predictive) | **nein** (`Unsupported("4:4:4 chroma")`) | volle Chroma, `SWS_FULL_CHR_H_INT` erzwungen | Decoder fehlt | L |
| 9/12/14 Bit | nein | – | – | – |

- **Quelltext-Beleg (ffmpeg 8.1.2, Stand 2026-12-16):** Der Tabellenkonverter wird in `swscale_unscaled.c` nur bei `yuv420p`/`yuv422p` mit **8 Bit** und
  gerader Ausgabehöhe gewählt. Für 10 Bit läuft `ff_swscale`: horizontal `hScale16To15_c` (Probe mal Filter, Identität
  ergibt `Probe << 5`), vertikal `yuv2rgb24_X_c`. Bei 4:2:2 hat die Chroma dieselbe Höhe wie die Ausgabe, der
  Vertikalfilter hat Größe 1 mit Koeffizient 4096, ist also die Identität, und die Chroma wird nur horizontal verdoppelt.
  Das ist rechnerisch "(x+2)>>2, dann Tabelle" (Luma ohne Klemmen, Chroma höchstens 255). Bei 4:2:0 hat die Chroma halbe
  Höhe; der Vertikalfilter ist ein Lanczos mit Filtergröße 7 (bei gerader Höhe zwei Phasen, bei ungerader pro Zeile
  eine), also keine Rundung vor der Tabelle. Dieser Pfad ist in Etappe 4 nachgebaut. Die CLI ruft ffmpeg mit `-cpuflags 0` auf,
  gemessen wird also der C-Pfad.
- Die 4:2:2-10-Bit-Gleichheit gilt für 20 Bilder und 192 PDQ-Hashes eines Clips. Vor dem Einbau ist der
  swscale-Pfad im Quelltext zu belegen.
- „Nahezu gleich“ als Rückfall [gemessen, PDQ-Abstand gegen die CLI über 192 Bilder]:
  - 4:2:0 10 Bit mit „10→8 ohne Dither, dann Tabellenpfad“: im Mittel 0,20 Bit, höchstens 2, 173 von 192 gleich.
  - 4:4:4 mit „nach 4:2:0, dann Tabellenpfad“: im Mittel 0,46, höchstens 2.

  Für die Suche wäre das brauchbar, verletzt aber das Prinzip „bitgleich oder Fehler“. **Nur als ausdrücklich
  gekennzeichnete Option** (eigener Modus mit eigenem Feld in der Antwort), nicht als Default.
- Nutzen:
  - Hi10P: häufig bei Anime-Rips in MKV (2011 bis etwa 2020).
  - 4:2:2 10 Bit: XAVC/AVC-Intra in Sendeanstalten, dort meist in MXF, also mit Etappe 1 kombinierbar.
  - 4:4:4: sehr selten.

## 7. HEVC

- Stand [gelesen, `docs/studie-rust-decoder.md`]: `rust_h265` 0.4.1 ist auf 173 von 188 FATE-Vektoren bitgleich.
  Abweichungen:
  - 4:2:2/RExt abgelehnt;
  - 4 Sonderfälle ungeklärt;
  - 4 Fälle mit anderer Bildzahl (Ausgabe nicht auszugebender Bilder);
  - `TSKIP_A_MS_2` falsch (14 von 17 Bildern).
- Ein echter Clip (`reenc.mkv`, 320×180) war bitgleich. WASM kompiliert (0,9 MB), wurde **aber nie ausgeführt**.
  Tempo nur auf einem Mini-Clip gemessen; die README nennt 1,5 bis 1,6 × ffmpeg.
  **Stand 2026-12-16 (Etappe 5 Stufe A, Abschnitt 13): `rust_h265` vendort (`third_party/rust_h265`), in WASM ausgeführt und bitgleich zu ffmpeg
  auf 29 erzeugten Clips (CTB 16 ausgenommen) (720p/1080p, 8/10 Bit); Tempo 2,3- bis 2,9-mal langsamer als ffmpeg C, 1,0- bis 1,8-mal der Fuel von H.264.**
- Nötig wären:
  - Demux: MP4 `hvc1`/`hev1` mit `hvcC`, Matroska `V_MPEGH/ISO/HEVC`. Ausgabe als NAL-Länge plus Parametersätze
    aus `hvcC`-Arrays.
  - Für 10 Bit (Main10, der Regelfall bei HEVC-Rips) der allgemeine swscale-Pfad aus Abschnitt 6 (4:2:0 10 Bit).
  - Eigene Prüfungen für Bildzahl und Ausgabelogik.
- Aufwand **L (3 bis 4 Wochen)**. Risiko mittel bis hoch, wegen der Bildzahl-Abweichungen (falsche Zahl heißt
  falsches *n*) und des ungemessenen WASM-Tempos.
- Empfehlung: Stufe B ist gebaut (Abschnitt 13, Stufe B); ob HEVC im Bestand vorkommt, ist weiter nicht belegt.

## 8. Weitere Codecs und Container (nur gelesen und recherchiert)

| Codec/Container | Vorkommen in Filmdateien (Einschätzung) | Rust-Decoder (crates.io 12/2026) | Bitgleichheit | Empfehlung |
|---|---|---|---|---|
| MPEG-2 in MKV/MPEG-PS/TS (DVD-Rips, DVB) | mittel bei älteren Beständen | nach Etappe 1 vorhanden | ja (gleiche IDCT) | nach Etappe 1 billig: nur Demux (MKV `V_MPEG2` S, TS/PS M) |
| MPEG-4 ASP (XviD/DivX) in AVI | alte Rips (2000 bis 2010) | `oxideav-mpeg4video` 0.1.12 (MIT, ungeprüft) | **kein exakter Standard-IDCT**; ffmpeg wählt bei XviD-Strömen die XviD-IDCT, sonst simple_idct [gelesen: `idct_algo`-Auswahl]; dazu Quarterpel, GMC und packed B-Frames im AVI | später, L |
| VP9 (WebM) | Web-Downloads | `filmcraft-vp9`, `fabric_vp9`, `vp9-mt` (ungeprüft) | Dekodieren ist normativ exakt; Decoder-Reife offen | später |
| AV1 | neue Web-Rips | `rav1d` (Port von dav1d; ffmpeg nutzt hier libdav1d, `--enable-libdav1d`) | normativ exakt; `rav1d` ohne Assembler für WASM nicht geprüft | später |
| VP8 | selten | `oxideav-vp8` ist laut Beschreibung ein „Gerüst“ | – | nein |
| 4:4:4, ProRes, DNxHD | Schnittzwischenformate | – | – | nein |

Container:
- **MPEG-TS/M2TS** (Blu-ray, DVB): Crates wie `mpeg2ts-reader` und `filmcraft-mpegts` gibt es. Schwer sind die
  PTS-Semantik von ffmpeg (Wrap um 2³³, Startzeit, Felder in getrennten PES) und die avg/r-Bildrate.
  Aufwand **M bis L**.
- **AVI:** Aufwand M; Bildrate und B-Frame-Sonderfälle (`avg = 600/1`, siehe `ingest.rs`).
- **Fragmentiertes MP4:** M; braucht `moof`/`traf`/`trun`/`tfdt`. Reine Live-Fragmente kommen in Filmen selten vor.

## 9. Audio und andere Ströme [gemessen]

Die Kette wählt wie die CLI (`-map 0:v:0`) den **ersten Videostrom**, nicht den „besten“. Audio, Untertitel und
Anhänge sind egal. `unsupported:no_video` meint nur Dateien ganz ohne Videostrom (z. B. reines AAC, so in `tests/robust.rs`).

Gemessen, CLI gegen `oxiframe-video` (sph 1):

| Datei | Ströme | Ergebnis |
|---|---|---|
| `audio_first.mkv` | AAC, H.264 | gleich |
| `sub_first.mkv` | SRT, H.264 | gleich |
| `two_video.mkv` | H.264, H.264, AAC | gleich (erste Videospur) |
| `two_video_422first.mkv` | H.264 4:2:2, H.264 4:2:0 | Kette: `unsupported:pix_fmt` (richtig: Spur 0 wäre 4:2:2); kein falscher Hash |
| `cover_att.mkv` | H.264 + PNG-Anhang (ffmpeg: Videostrom mit `attached_pic`, Index 1) | gleich |
| `cover_first.mp4` | H.264 + PNG-Cover (`covr`) | gleich (der Muxer schreibt das Cover als Strom 1) |
| `xd10.mxf` | MPEG-2 + 8 × PCM | CLI gleich zum Rust-Nachbau (Abschnitt 1) |

**Offen** [vermutet]: Ein MP4, in dem `udta/covr` vor dem Video-`trak` steht, könnte bei ffmpeg das Cover zu
`v:0` machen, während `mp4.rs` den ersten `vide`-trak nimmt. Ein Testfall fehlt; ffmpeg selbst schreibt
diese Reihenfolge nicht.

## 10. Matroska-Sonderfälle (eigener Demuxer `mkv.rs`)

| Fall | Stand | Beleg | Maßnahme |
|---|---|---|---|
| Cluster/Segment unbekannter Größe (Live) | unterstützt | `live.mkv` (`-live 1`) gleich [gemessen] | – |
| SimpleBlock und BlockGroup | unterstützt | Code, Tests im Repo [gelesen] | – |
| Lacing im Videostrom | `unsupported:lacing` | Code | bleibt (bei Video praktisch nie) |
| ContentEncoding (Header-Stripping, zlib) | `unsupported:content_encoding` | Code; mkvmerge nicht installiert, Fall nicht erzeugt | Header-Stripping (ContentCompAlgo 3) nachbauen: S; ältere mkvmerge-Dateien [vermutet: Default zeitweise bei manchen Spurtypen, unsicher] |
| Mehrere Video-, Audio-, Untertitelspuren, Anhänge | erste Videospur wie `-map 0:v:0` | Abschnitt 9 [gemessen] | – |
| `PixelCrop*` | **ignoriert → falscher Hash** | Abschnitt 2 [gemessen] | Etappe 0 ablehnen, Etappe 2 nachbauen |
| `FlagInterlaced` | abgelehnt | Code | mit Abschnitt 5 freigeben |
| Projection | abgelehnt | Code | bleibt |
| Ordered Chapters, Segment-Links, Editions | wird ignoriert; ffmpeg spielt nach Code auch nur die Datei selbst [vermutet] | nicht gemessen | Testclip mit mkvmerge nötig |
| CodecPrivate fehlt (In-Band-SPS) | `invalid:CodecPrivate (avcC) fehlt` | Code | Parametersätze im Strom zulassen: S bis M |
| Ohne DefaultDuration | `unsupported:no_default_duration` | Code | ffprobes `r_frame_rate`-Schätzung nachbauen: M, eher ablehnen lassen |
| Zeitversatz (Start 5 s) | gleich | `offset5.mkv` [gemessen] | – |
| Negative oder ungeordnete Zeitstempel, gleiche PTS | ungeordnete erlaubt (Sortierung nach PTS), gleiche abgelehnt | Code, Test `jitter.mp4` | siehe Abschnitt 11 |
| Codecs in MKV | nur `V_MPEG4/ISO/AVC` | Code | MPEG-2 nach Etappe 1, HEVC seit Etappe 5 Stufe B |

Häufigkeit der Codecs in MKV allgemein (Einschätzung, **für den Bestand des Nutzers unbekannt**):
- H.264 8 Bit 4:2:0 dominiert, darunter auch interlaced und fake-interlaced bei TV- und Blu-ray-Quellen;
- dann HEVC 8/10 Bit (neuere Rips);
- H.264 10 Bit (Anime);
- VP9/AV1 (Web);
- MPEG-4 ASP (alte Rips);
- MPEG-2 (DVD/DVB-Remuxe).

Eine Zählung im Bestand mit `ffprobe -show_entries stream=codec_name,profile,pix_fmt,field_order` wäre die
billigste Entscheidungshilfe.

## 11. Weitere Container-Fälle

- **Gleiche PTS** (`pts_not_monotonic`): ffmpeg nimmt `best_effort_timestamp` (`guess_correct_pts`) und wechselt
  bei fehlerhaften PTS auf DTS.
  - Offen, nicht gemessen: Hängt das bei Frame-Threading (die CLI setzt `-threads` nicht) an der Kernzahl?
  - Vor einem Nachbau messen: `ffmpeg -threads 1` gegen Default auf `jitter.mp4`, Vergleich der
    `-stats_enc_pre`-Zeiten. Aufwand M, Nutzen gering.
- **Fragmentiertes MP4, MPEG-TS, AVI:** siehe Abschnitt 8; heute mit Namen abgelehnt (`fragmented_mp4`, `container`).
- **WebM:** derselbe Demuxer wie Matroska; Inhalt fast immer VP8/VP9/AV1 → `unsupported:codec`.

## 12. Messwerkzeuge und Material (`/work/study/formats/`)

- `clips/`: Testclips aus `tears_of_steel` (Ausschnitt 640×360, 8 s) und `big_buck_bunny` (XDCAM-artig).
  Dazu `tools/mkxd.sh` (XDCAM HD422 MXF) und `tools/patchdims.sh` (`stsd`-Maße patchen).
- `tools/hash.sh` (CLI) und `tools/pdqdist.sh` (Hamming-Abstand je Bild zweier JSON-Listen, Shell und jq).
- `tools/yuvconv/`: Rust, YUV → RGB24 mit den Tabellen aus `yuv.rs`. Modi: 4:2:0 oder 4:2:2, ungerade Breite,
  10 Bit gerundet oder abgeschnitten.
- `m2v-exp/`: `filmcraft-mpeg2v` original und mit ffmpeg-IDCT (`ffidct/src/idct_ff.rs`), Treiber `drv-*`.
- `crates/`: heruntergeladene Crates (nur gelesen; gebaut wurde nur `filmcraft-mpeg2v`).
  `ffmpeg-src/`: ffmpeg 8.1.2 (nur gelesen).

## 13. Empfohlene Reihenfolge (Etappen)

Jede Etappe ist ein abgeschlossenes Paket für einen Entwicklungs-Agenten. Gemeinsame Regeln für jede Etappe:
- Referenz ist `oxiframe hash`.
- Vergleich als Textvergleich der ganzen JSON-Liste, nativ und WASM (wasmtime, `scripts/wasmrun`),
  jeweils voll, skip und in Teilen.
- Neues Unbekanntes wird mit `unsupported:<name>` abgelehnt.
- Tests erzeugen Clips zur Laufzeit mit ffmpeg wie in `tests/video_pipeline.rs`.
- `cargo test`, `clippy` und die robust-/Fuzz-Tests bleiben grün; Doku in `docs/wasm-video.md`.

### Etappe 0 — Stumme Fehlhashes schließen (S, 0,5 bis 1 Tag) — ERLEDIGT 2026-12-15

- Lieferumfang:
  - `mkv.rs`: `PixelCrop*` lesen; ungleich 0 → `unsupported:container_crop`.
  - `mp4.rs`: `clap` lesen; nicht neutral → `unsupported:container_crop`.
  - `pipeline.rs`: SEI-NAL (Typ 6) nach payloadType 47 durchsuchen; vorhanden und nicht aufgehoben →
    `unsupported:rotation`. Im Überspring-Modus auch bei übersprungenen Paketen prüfen.
- Abnahme:
  - Die Clips `cropb.mkv`, `cropt.mkv` (Element per Patch) und `sei90.mp4` liefern den benannten Fehler.
  - Ein `clap`-Clip, wenn erzeugbar (ffmpeg-Muxer prüfen), sonst ein Byte-Patch-Test.
  - Alle bisherigen 76 Vergleiche sind weiter gleich.
- Ergebnis (2026-12-15):
  - Reproduziert vor der Änderung (CLI gegen `oxiframe-video`, `--seconds-per-hash 0`): `cropb.mkv`, `cropt.mkv`,
    `sei90.mp4` und ein `clap`-Clip (aus `plain.mp4`, Box hinter `avcC` eingefügt, 600×340 in 640×360) lieferten
    verschiedene Hashes; die Rust-Kette lieferte jeweils den Hash des unbeschnittenen/ungedrehten `plain.mp4`.
  - ffmpeg 8.1.2 beschneidet `clap` bei H.264 wirklich (`ffmpeg -i` zeigt 600×340, `Frame Cropping: 20/20/10/10`).
    `clap` mit voller Apertur, größerer Apertur oder nur Versatz ignoriert ffmpeg (CLI = `plain.mp4`); `clap_crops`
    in `mp4.rs` bildet die Rechnung von `mov_read_clap` nach und lehnt nur bei echtem Rand ab (unklare Fälle: ablehnen).
  - Jetzt: `unsupported:container_crop` (MKV `PixelCrop*` ≠ 0, MP4 `clap`) und `unsupported:rotation` (SEI 47 nicht
    aufgehoben, mit Drehung oder Spiegelung; neutrale SEI mit Drehung 0 bleibt gültig, CLI = ohne SEI).
  - Tests: `crates/oxiframe-video/tests/reject.rs` (MP4 `clap`, MKV `PixelCrop`, SEI in MP4 und MKV), Einheiten in
    `mp4.rs` und `pipeline.rs`. Bit-gleiche Fälle (`orig`, `crop`, `tears60.mov/.mkv`, `bbb30`) weiter gleich.
  - Grenze: Bei `--part k/K` prüft jeder Teil nur die SEI seiner eigenen Pakete.

### Etappe 1 — Hausstandard XDCAM HD422 / MXF OP1a (M bis L, 10 bis 15 Tage)

- Lieferumfang:
  1. `crates/oxiframe-video/src/mxf.rs`: Demuxer nach Abschnitt 1.5, nur `read_at`.
     Erkennung in `demux::open` am Partition-Pack-Schlüssel `06 0e 2b 34 02 05 01 01 0d 01 02 01 01`,
     auch nach einem Run-in.
  2. `third_party/filmcraft-mpeg2v/`: vendoriert, mit ORIGIN.md und Patch
     (`idct_ff.rs` = ffmpeg `simple_idct` 8 Bit, Lizenzvermerk LGPL-Herkunft wie `yuv.rs`).
     Eigenes Review; `rayon` aus; Speicherverhalten bei 3000+ Bildern prüfen.
  3. `pipeline.rs` codec-neutral machen (Trait „Decoder“: Pakete rein, Bilder mit Meta raus;
     Nicht-Referenz-Erkennung je Codec).
  4. `yuv.rs` um 4:2:2 erweitern (zeilenweise Chroma, Abschnitt 1.4).
  5. Farbquelle: Bitstrom vor MXF-Descriptor, sonst BT.601 wie swscale.
  6. Teile an `closed_gop` oder mit Vorlauf-GOP.
  7. Überspring-Modus: B-Bilder ohne Lesen ihres Inhalts überspringen.
- Abnahme:
  - **Bitgleiche JSON-Liste** (nativ und WASM; voll, skip und 4 Teile) für:
    - `mkxd.sh`-Clips von 10 s und 120 s;
    - Varianten mit `-g 1` (nur I-Bilder), `-bf 0`, geschlossenem GOP (`-flags +cgop`), BFF (`-top 0`);
    - ohne Farbangabe;
    - mit 2 s langen Body-Partitionen, falls der ffmpeg-Muxer das kann.
  - Dazu **mindestens eine echte XDCAM-HD422-Datei** aus dem Bestand: kurzer Ausschnitt und ganze Länge.
  - Feld- und Dual-Prime-Ströme aus dem Generator des Crates: bitgleich zu ffmpeg (YUV).
  - Messwerte Fuel, CPU und Speicher für 10 min 1080i in WASM und eine Hochrechnung auf 2 h.
  - Benannte Fehler für: Clip-Wrapping, OP-Atom, MXF ohne Index, andere Bildcodecs in MXF.
  - Fuzz: 200 verstümmelte MXF ohne Panik.

#### Etappe 1a (MXF-Demuxer `mxf.rs`) — ERLEDIGT 2026-12-15

- Geliefert: `crates/oxiframe-video/src/mxf.rs` (nur `read_at`/`len`, kein `unsafe`, keine neuen Abhängigkeiten,
  wasm32-Modul weiter nur mit den Importen `host.read_at`/`host.len`), Erkennung in `demux::open` (nach Run-in).
  `demux::open` bindet MXF vollständig an (`mpeg2::track_from_mxf(&mxf::open(src)?)`); alle benannten MXF-Fehler
  kommen aus `mxf::open`. Schnittstelle:
  `mxf::probe(src)`, `mxf::open(src) -> MxfTrack` (Pakete mit `klv_offset`, `offset`, `size`, `pts`, `dts`,
  Index-Flags, Keyframe), `MxfTrack::samples()` für die Pipeline. Beschreibung in `docs/wasm-video.md`, Abschnitt 3a.
- Vergleich mit `ffprobe -show_packets -select_streams v:0` (Anzahl, `pts`, `dts`, `size`, `pos`, Keyframe-Flag):
  **identisch auf allen 10 Clips, 4725 Pakete**: `xd10` (250), `xd120` (3000), `xd1s` (25, 1 s), `xd_bf0` (`-bf 0`),
  `xd_g1` (`-g 1`), `xd_cgop` (`+cgop`), `xd_bff` (`-top 0`), `xd_nocol` (ohne Farbangabe), `xd_noaudio` (ohne Audio,
  100), `xd_pal420` (720×576 4:2:0, 100). Dazu 7 kleine Clips zur Laufzeit in `tests/mxf_ffmpeg.rs`.
- Gelesen wird fast nichts: `xd120` (900 MB, 3000 Bilder, mehrere Body-Partitionen mit verteiltem Index) braucht
  3338 `read_at` und 204 KB (0,023 %), `xd10` 511 Aufrufe und 89 KB. Das sind rund 1,1 Aufrufe und 68 Byte je Bild; für
  2 h (180 000 Bilder) sind das etwa 200 000 Aufrufe und 12 MB. Die Pakettabelle ist 40 Byte je Paket.
- **Offsets aus dem Index, nicht aus sequentiellem Durchlauf**: Stream-Offset der Index Table → über BodySID und Body-Offset
  der Partitionen in den Dateioffset → im Content Package (System Item, Bild, Ton ...) das Bildelement des Tracks per
  KLV-Kopf suchen (nach dem ersten Paket genügt ein Kopf-Lesezugriff, sonst Suche). Ein sequentieller Durchlauf wäre bei
  2 h mit 9 KLVs je Bild 1,6 Mio. Zugriffe. Nur als Rückfall, wenn weder RIP noch Footer-Kette passen, läuft die
  Partitionssuche vorwärts durch alle KLVs.
- **Ohne Index** (`unsupported:mxf_no_index`): Das sequentielle Durchlaufen würde zwar die Offsets liefern, nicht aber die
  PTS (ffmpeg setzt ohne Temporal Offsets keine Reorder-PTS; bei Long-GOP wären sie nur zu raten). Auch ein CBR-Index
  (`EditUnitByteCount`, ohne Entry-Array) hat keine Temporal Offsets und keine Frame-Flags: Offsets werden gelesen, die Datei
  wird aber mit `unsupported:mxf_no_temporal_offsets` abgelehnt (die ffmpeg-PTS für diesen Fall hängen am Parser).
- **DTS wie ffprobe**: `mxfdec` setzt `dts = n + first_dts`. ffprobe zeigt bei Strömen ohne Umordnung (alle Temporal Offsets 0,
  `-bf 0`, `-g 1`) trotzdem `dts = pts - 1`, weil libavformat wegen `has_b_frames = 1` (Sequence Extension `low_delay = 0`)
  neu rechnet. Das ist nachgebildet (`low_delay` aus der ersten Sequence Extension; mit `+low_delay` bleibt `dts = pts`).
- Fehlerfälle (benannt): `unsupported:mxf_op_atom`, `mxf_op` (OP1b/c, OP2/3 ...), `mxf_clip_wrapped`, `mxf_wrapping`,
  `mxf_codec` (D-10/IMX, anderer Container oder Bildcodec als MPEG-2), `mxf_encrypted`, `mxf_no_index`,
  `mxf_no_temporal_offsets`, `mxf_no_video`, `mxf_index_start` (Index beginnt nicht bei 0), `mxf_index_rate`,
  `mxf_too_long` (mehr als 2 Mio. Edit Units); kaputte Strukturen `invalid:mxf: ...`.
- Mehrere Videotracks: es gilt der erste des Material Package (`-map 0:v:0`); die anderen werden ignoriert.
- Tests: `tests/mxf_synth.rs` (selbstgebaute Dateien: Index in Header/Body/Footer, doppelte Segmente, mit und ohne RIP,
  Footer-Kette, Vorwärts-Rückfall, Run-in bis 65535, lange BER-Längen, Füll- und Dark-KLVs, CBR, benannte Fehler),
  `tests/mxf_ffmpeg.rs` (Vergleich mit ffprobe, Ablehnung per Byte-Patch von Clips, `mxf_opatom`),
  `tests/mxf_fuzz.rs` (Bitflips, Abschneiden, Längenfelder, vertauschte Blöcke: 3000 Kopien je 4 synthetische Vorlagen
  und einen ffmpeg-Clip, dazu 1000 Kopien von `xd1s.mxf`: 0 Paniken, kein Puffer über 64 MiB, langsamste Kopie unter 1 ms).
- **Nicht geprüft**: echte Sony-/Avid-/Harmonic-Dateien (nur ffmpeg-MXF), System Items nach SMPTE 385M, AES3-Audio, ANC,
  Index nur in Body-Partitionen mit mehreren IndexSIDs, offene/wachsende Dateien (nur der Vorwärts-Rückfall ist getestet),
  `mxf_d10` (der ffmpeg-Muxer lieferte hier keine Datei; D-10 wird am Container-Label erkannt und per Byte-Patch getestet).
  Body-Partitionen schreibt der ffmpeg-Muxer selbst (je etwa 75 MB mit Index), kurze 2-s-Partitionen nicht.


#### Etappe 1b (Decoder, RGB 4:2:2, Pipeline) — ERLEDIGT 2026-12-15

- Geliefert (Punkte 2 bis 5 und 7 der Etappe): `third_party/filmcraft-mpeg2v/` (mit `ORIGIN.md`, Review, `idct_ff.rs`),
  `yuv.rs` mit 4:2:2, `decoder.rs` (Trait `PacketDecoder`, H.264-Decoder), `mpeg2.rs` (MPEG-2-Decoder, Pakettabellen für
  Elementarströme und aus `MxfTrack`), `pipeline.rs` codec-neutral. `Track` hat ein Feld `codec` (`demux::Codec`); `demux::open` bindet MXF an, alle Container laufen über denselben Pfad. Beschreibung: `docs/wasm-video.md`, Abschnitt 9.
- **Review des Fremdcodes** (Einzelheiten in `ORIGIN.md`): `unsafe` 0, kein `build.rs`, keine Datei-/Netz-/Prozess-Aufrufe,
  einzige Abhängigkeit `thiserror`. `rayon` entfernt (Feature und Methode `set_threads`). Gefunden und behoben: Bildgrößen bis
  16383×16383 aus dem Sequenzkopf (mehrere Hundert MB je Bild) → Grenze 4096×2304; die f32-IDCT rundet anders als ffmpeg → `idct_ff.rs`
  (mit Wrapping-Arithmetik, damit feindliche Koeffizienten auch in Debug nicht überlaufen). Hinweis: `access_units` ist quadratisch in der
  Bildzahl je Aufruf (nur für `track_from_es` im Speicher, die Pipeline ruft es nur je GOP auf). Fuzz: 13 500 Pipeline-Läufe und
  4 500 Decoder-Läufe mit verstümmelten Strömen: 0 Panics, 0 Hänger, langsamster Lauf 0,02 s.
- **IDCT**: `ff_idctdsp_init` (libavcodec/idctdsp.c) wählt bei 8 Bit und `idct_algo` auto `ff_simple_idct_*_int16_8bit`. Der Nachbau ist
  bitgleich zum Vorarbeiter-Ergebnis (3250 von 3250 Bildern), hier mit dem vendorten Stand reproduziert und ausgeweitet:
  **4500 von 4500 Bildern** gegen `ffmpeg -f rawvideo -pix_fmt yuv422p` (`xd10` 250, `xd120` 3000, `-g 1`, `-bf 0`, `+cgop`, `-top 0`,
  ohne Farbangabe je 250). Dazu die Generator-Ströme des Crates (Feldbilder, 16×8, Dual Prime in Feld- und Frame-Bildern, 4:2:2 und
  4:2:0, TFF und BFF, I/P/B): bild für bild **0 Abweichungen** gegen ffmpeg (mit der f32-IDCT bis 4).
- **RGB 4:2:2** (`tests/yuv422.rs`): `convert_422` ist Byte für Byte gleich `ffmpeg -cpuflags 0 ... scale=lanczos,format=rgb24` für 6 Matrizen
  (BT.709, BT.601 als `smpte170m` und `bt470bg`, FCC, SMPTE 240M, BT.2020nc) × begrenzt/voll, auf Zufallsbildern mit Extremwerten; ebenso 4:2:0.
- **Pipeline**: H.264 unverändert (`tests/video_pipeline.rs`, `crates/oxiframe-video/tests/` weiter grün). Farbe: Strom
  (`colour_description`) vor MXF-Descriptor, sonst BT.601, Bereich immer begrenzt. Überspring-Modus bei MPEG-2: reine B-Zugriffseinheiten
  werden nicht dekodiert, ihre Köpfe aber verarbeitet (eine `quant_matrix_extension` gilt über Bilder hinweg); die ersten 1024 Bytes des
  Pakets genügen, der Rest wird nicht gelesen (bei `xd10` 25,9 von 62,6 MB). Entscheidung: **Bitgleichheit vor Lesevolumen**, also im Zweifel dekodieren.
  Teile: Grenzen an Keyframes mit Vorlauf ab dem vorigen Keyframe (offene GOP).
- **Führende B-Bilder** [gemessen]: ffmpeg gibt B-Bilder ohne Vorwärtsreferenz am Stromanfang nicht aus (Strom ab dem 2. Sequenzkopf:
  138 von 140 Bildern); der Decoder verwirft sie ebenso, Voll-Modus bitgleich. Der Überspring-Modus meldet dort einen `decode:`-Fehler
  statt falscher Hashes (der Rang nach PTS zählt die verworfenen Pakete mit).
- **Ende-zu-Ende ohne MXF-Demuxer** (Elementarstrom aus `ffmpeg -c copy -f mpeg2video`, Pakete aus den Startcodes, Zeit = Anzeigeindex/25) gegen
  `oxiframe hash` auf der MXF-Datei, JSON Zeichen für Zeichen: `xd10`, `xd120` (3000 Hashes) und 5 Varianten bei `sph 0`; bei `sph 1` voll,
  skip, 4 Teile voll, 4 Teile skip: gleich. Dasselbe mit dem MXF-Demuxer der Etappe 1a (Pakete und PTS aus dem Index, `oxiframe-video` auf der `.mxf`):
  6 Clips gleich, `xd120` voll, skip und 8 Teile skip gleich. Repo-Tests: `tests/video_mpeg2.rs` (aus `testsrc2`, 8 Fälle, voll/skip/3 Teile),
  `crates/oxiframe-video/tests/mpeg2_robust.rs`, `tests/yuv422.rs`.
- **Tempo** (nativ, ein Thread, Rechner unter Last 5 bis 10, CPU-Zeit): 10,4 ms je Bild bei `xd10` (Vorarbeiter 11,9 ms), `xd120` mit MXF
  und PDQ: voll 34,0 s für 3000 Bilder (11,3 ms), skip 17,0 s (5,7 ms je Bild), Spitzenspeicher 48 MB (kein Wachstum mit der Bildzahl).
  WASM (wasmtime, Importe nur `host.len`/`host.read_at`, `xd10.mxf` `sph 1`): voll 4,72·10¹⁰ Fuel (1,9·10⁸ je Bild), skip 2,28·10¹⁰,
  4 Teile voll: größter Aufruf 1,5·10¹⁰; Speicher 47,8 MiB. Hochrechnung 2 h: 3,4·10¹³ Fuel voll, rund 1,6·10¹³ skip (Schätzung). `xd120.mxf` (120 s, 3000 Bilder) in WASM, skip, 8 Teile: BITGLEICH (120 Hashes), 3,15·10¹¹ Fuel (1,05·10⁸ je Bild), größter Aufruf 4,3·10¹⁰; voll, 8 Teile: ebenfalls BITGLEICH, 6,36·10¹¹ Fuel (2,1·10⁸ je Bild), größter Aufruf 8,9·10¹⁰, Speicher 52,9 MiB.
- **Nicht geprüft**: Ströme echter Encoder mit Feldbildern, 16×8 oder Dual Prime (nur der Generator des Crates); echte Sony-/Avid-Dateien;
  Wechsel von Größe oder Chroma-Format mitten im Strom (abgelehnt); MPEG-1.
- **Anbindung erledigt** (Aufräumen nach Etappe 1b): `Track::codec` ersetzt die Unterscheidung am leeren `avcc`, `demux::open` ruft `track_from_mxf` auf, `hash_video` kennt keinen Sonderweg mehr; der Hinweis `mpeg2_not_yet_wired` ist entfernt. Hashes bitgleich wie zuvor.
- **Langer WASM-Lauf (10 min, `xd600.mxf`, 14 995 Bilder, 4,5 GB)**: CLI-Referenz, nativ (voll/skip) und WASM (voll/skip, einteilig und 16 Teile auf 1/2/4 Threads, 256 MiB) alle BITGLEICH; Einzelheiten und Messtabelle in `docs/wasm-video.md`, Abschnitt 9a. Fuel je Bild voll 2,41·10⁸, skip 1,14·10⁸; Hochrechnung 2 h neu: 4,35·10¹³ voll (früher 3,4·10¹³), 2,05·10¹³ skip (früher 1,6·10¹³), CPU-Summe 81 bzw. 35 min. Auffälligkeit: eine Datei mit Temporal Offset hinter dem Ende (letzter Indexeintrag, ffmpeg warnt nur) wird als `invalid:mxf: Temporal Offset ergibt keine PTS` abgelehnt. Datei und Rohdaten danach gelöscht.
### Etappe 2 — Matroska-/Container-Robustheit und billige H.264-Fälle (S je Punkt, zusammen 5 bis 7 Tage)

- Lieferumfang:
  - Container-Beschnitt nachbauen (MKV `PixelCrop*`, MP4 `clap`) mit der Rundung des `crop`-Filters.
  - Drehung und Spiegelung (Abschnitt 4; tkhd und SEI, Wechsel im Strom ablehnen).
  - H.264 interlaced und `fake-interlaced` freigeben (Abschnitt 5), MKV `FlagInterlaced` freigeben.
  - H.264 Grau, 4:2:2 8 Bit, 4:2:2 10 Bit (gerundet).
  - Ungerade Breite (letzte Spalte 0).
  - MKV Header-Stripping (ContentCompAlgo 3).
  - In-Band-Parametersätze ohne avcC.
- Abnahme:
  - Bitgleich auf den Clips aus Abschnitt 2 bis 6 (`ilace`, `fakeil`, `gray`, `p422`, `p422_10`, `rot*`,
    `hflip`, `sei90`, `cropb`/`cropt`/`cropt5`, `odd_639x360`), je MP4 und MKV.
  - JVT-Feldvektoren über einen Annex-B-Testpfad.
  - Bei mkvmerge: Header-Stripping-Clip und Ordered Chapters (dort benannte Ablehnung oder Gleichheit belegen).

**Stand 2026-12-15: umgesetzt, bis auf Punkt 7 (JVT-Feldvektoren) und Ordered Chapters.** Beschreibung, Fehlernamen und WASM-Messwerte:
`docs/wasm-video.md`, Abschnitt 3b. Tests: `tests/video_geometry.rs` (12 Tests, Vergleich gegen die CLI voll, skip, 3 Teile, MP4 und
MKV-Remux), `crates/oxiframe-video/tests/reject.rs`, Einheiten in `geometry.rs`, `decoder.rs`, `mp4.rs`, `yuv.rs`.

| Punkt | Ergebnis |
|---|---|
| 1 interlaced / fake-interlaced | bitgleich: `ilace`, `fakeil` (MP4 und MKV, sph 1 und 0), voll, skip, 4 Teile; WASM bitgleich. Echte PAFF-Ströme: nicht gemessen (siehe 7). MKV `FlagInterlaced` nicht mehr abgelehnt |
| 2 Grau, 4:2:2 8/10 Bit | bitgleich: `gray`, `p422`, `p422_10`, Rauschfilme (8 Bilder) und 4 Läufe mit je 30 Zufallsbildern 640×360 `yuv422p10le` (20 736 000 Bytes je Lauf). **Korrektur der Formel:** Luma `(x+2)>>2` wird nicht auf 255 geklemmt (kann 256 werden), nur Chroma ist begrenzt. 4:2:0 10 Bit, Grau 10 Bit: `bit_depth`; 4:4:4: `pix_fmt` |
| 3 ungerade Breite | bitgleich: `odd_639x360`, 175 und 171 breit (MP4, MKV). Ungerade Höhe, ungerade Breite mit Drehung/4:2:2: `odd_size` |
| 4 Drehung/Spiegelung | bitgleich: `rot90/180/270`, `hflip`, `rot90h`, 10 Varianten, `mvhd`·`tkhd`, SEI 47 in jedem Paket (8 Varianten, MKV). Abgelehnt: andere Winkel/Skalierung/Scherung, 4:2:2 mit 90 Grad (weicht um wenige Stufen ab), SEI nur an einzelnen Paketen (`sei90.mp4` mit SEI nur am IDR: die CLI baut den Filtergraph neu und wählt andere Bilder, Bild 0 und 24), Container-Matrix und SEI zugleich: `unsupported:rotation` |
| 5 Container-Beschnitt | bitgleich: `cropb`, `cropt`, `cropt5` (MKV), 7 `clap`-Varianten (MP4 und MKV), mit Drehung kombiniert, ungerade Ergebnisse sind nach der `crop`-Regel gerade. Abgelehnt: unklares `clap`, Beschnitt größer als das Bild, ungerade Höhe bei 4:2:2: `container_crop`/`odd_size` |
| 6 MKV Header-Stripping, In-Band-Parametersätze | bitgleich (Test mit eigenem Matroska-Schreiber, `mkvmerge` fehlt): 2 Bytes, leerer Header, SPS an jedem Keyframe und nur im ersten Paket. Andere `ContentEncodings`: `content_encoding`. Ohne `CodecPrivate`: `invalid:CodecPrivate (avcC) fehlt` |
| 7 JVT-Feldvektoren | **nicht erledigt.** Nur versucht: Rohströme per `ffmpeg -c copy` in MP4 verpackt (`CVPA1_TOSHIBA_B`, `camp_mot_picaff0_full`, `CAPAMA3_Sand_F`, `CVFI1_Sony_D`); drei davon lieferten `unsupported:pts_not_monotonic` (Remux gibt den Feldpaaren keine brauchbaren PTS, die Ablehnung ist richtig), `CVFI1_Sony_D` ist im Voll-Modus bitgleich, im skip-Modus kommt `decode:1 von 2 gewählten Bildern ausgegeben` (Fehler statt falscher Hash). **Ursache (2026-12-17):** `ffmpeg -c copy` legt je Halbbild ein Paket ab (CVFI1: 34 Pakete, 17 Bilder). Die Kette leitet die Bildnummer im skip-Modus und bei Teilen aus der Pakettabelle ab (Paket = Bild), also sind Rang und Zahl der Bilder falsch; der Voll-Modus zählt die tatsächlich ausgegebenen Bilder und ist deshalb bitgleich. Bei `CVFI1_SVA_C` stimmte skip bei sph 1 nur zufällig. **Behandlung:** Vorabprüfung `check_rank_based` (`decoder.rs`) vor dem Dekodieren: skip und Teile lehnen Pakete mit nur einem Halbbild (`field_pic_flag`) mit `unsupported:skip_field_pictures` ab; Voll-Modus unverändert; MBAFF und `fake-interlaced` (ein Paket je Bild) unberührt. Ein Nachbau (Feldpaare zu Bildern koppeln, zweites Halbbild beim Überspringen mitnehmen) wurde nicht gemacht: die Paarungsregeln von ffmpeg (unpaarige Felder, Referenz-Halbbild plus Nicht-Referenz-Halbbild) wären nachzubauen. Test: `crates/oxiframe-video/tests/field_skip.rs` (Feldvektor über `OXIFRAME_PAFF_VECTOR`). **Stille skip-Abweichung bei PTS gleich DTS: erledigt (2026-12-17).** Bei Remuxen roher Ströme mit B-Bildern ohne Umordnungszeiten (`CVSE3_Sony_H`, `CVSEFDFT3_Sony_E`, `CAPAMA3_Sand_F`: PTS gleich DTS) lehnte der Voll-Modus mit `pts_not_monotonic` ab, der skip-Modus lieferte aber Hashes, die von der CLI abwichen (Rang aus den Paket-PTS statt aus der Ausgabereihenfolge; übersprungene B-Bilder erscheinen nie in der Ausgabe, I/P kommen in Dekodierreihenfolge, also fiel nichts auf). **Behandlung:** `check_rank_based` prüft vorab (nur Slice-Kopf-Anfänge, kein Dekodieren, auch in WASM, keine neuen Importe) die PTS gegen die Anzeigereihenfolge. H.264: POC je Bild nach 8.2.1 (`pic_order_cnt_type` 0, 1, 2, MSB-Überlauf, MMCO5 über `parse_slice_header` aus `rust_h264`, unverändert); Epochen ab IDR/MMCO5; je Epoche muss die Reihenfolge nach POC gleich der nach PTS sein (streng), die Epochen müssen in PTS aufeinander folgen (Open GOP ohne IDR bleibt eine Epoche). HEVC: der Scan kennt POC und neue CVS je Paket, gleiche Prüfung (die Lücke ist dort nicht stumm nachgestellt worden, weil `rust_h265` fast nie Pakete überspringt; die Prüfung kostet nichts). MPEG-2: der Dekoder ordnet nach Bildtyp (Anker beim nächsten Anker, B sofort), nicht nach `temporal_reference`; geprüft wird die PTS-Folge in dieser Ausgabereihenfolge. Verletzung: `unsupported:pts_poc_mismatch` (Paketnummer), nur bei skip und Teilen; Voll-Modus unverändert. **Messung** (alle 124 H.264-Vektoren `.jsv/.264/.avc/.26l` aus `study/decoders/vectors`, je per `ffmpeg -c copy` in MP4, sph 1, gegen `oxiframe hash`; 2 Remuxe scheiterten (FM2_SVA_B/C), 122 geprüft): vorher 8 stumme skip-Abweichungen (`CABAST3_Sony_E`, `CAMACI3_Sony_C`, `CAMASL3_Sony_B`, `CVBS3_Sony_C`, `CVMAQP3_Sony_D`, `CVSE3_Sony_H`, `CVSEFDFT3_Sony_E`, `src19td.IBP`), jetzt 0 (alle 8 `pts_poc_mismatch`); 45 Vektoren waren und sind bitgleich in voll, skip und 2 Teilen (**0 neu abgelehnte bitgleiche Fälle**); skip-Ergebnis insgesamt: 45 bitgleich, 41 `pts_poc_mismatch` (8 vorher stumm falsch, 32 vorher `pts_not_monotonic`, 1 vorher `decode`), 23 `skip_field_pictures` (unverändert), 12 und 1 siehe unten; 12 wichen schon im Voll-Modus von der CLI ab (Ursache geklärt 2026-12-17: die CLI nimmt bei `avg_frame_rate > 2 · r_frame_rate` das `r` (50/1), das ffprobe bei mehreren `stts`-Einträgen schätzt; die Kette kennt es dort nicht und nahm `avg` (145 bis 849, weil 250 und mehr Pakete 1 bis 2 Takte dauern); jetzt benannt abgelehnt mit `unsupported:frame_rate_unreliable` in allen Modi, 0 neu abgelehnte bitgleiche Fälle, 57 von 57 bitgleichen Läufen / Clips unverändert, Test `tests/frame_rate_unreliable.rs`); 1 `crop_offset`. Zusätzlich 12 selbst erzeugte Clips (x264 B-Pyramide, Open GOP, `-bf 0`, zerolatency, MKV, MPEG-2 in MKV/TS) und `tears60.mov/.mkv`, `bbb30.mp4`: skip und Teile bitgleich wie zuvor, die `setts=pts=DTS`-Varianten (H.264, HEVC, MPEG-2) `pts_poc_mismatch`. Test: `crates/oxiframe-video/tests/pts_poc.rs` (JVT-Vektor über `OXIFRAME_POC_VECTOR`) |
| Ordered Chapters | nicht geprüft (kein `mkvmerge`) |

**Bekannte Lücke (Teile):** Bei `--part k/K` sieht jeder Teil die SEI nur seiner eigenen Pakete. Gelöst nur für die Ablehnung: jeder Teil
liest zusätzlich das erste Paket und lehnt ab, wenn eines seiner Pakete eine andere Drehung hat. Ein abweichendes Paket in Teil k lässt also
nur Teil k ablehnen; **ahornblatt muss alles verwerfen, sobald ein Teil ablehnt.**

### Etappe 3 — MPEG-2 außerhalb von MXF — ERLEDIGT (Stand 2026-12-15)

- **MKV `V_MPEG2`: vollständig, bitgleich** zur CLI (voll, skip, 4 Teile; 720×576 25p/25i TFF/BFF, 1920×1080 25i, 4:2:2, 29,97,
  Seitenverhältnisse, mit/ohne CodecPrivate, Open GOP am Anfang, Audio/Untertitel vor dem Video), in WASM bitgleich
  (`tff576.mkv` voll 9,6·10⁹ Fuel, skip 5,2·10⁹). PixelCrop, Drehung, Header-Stripping, Größenabweichung: benannte Ablehnung.
- **MPEG-PS (`.vob`/`.mpg`) und MPEG-TS/M2TS: im eindeutigen Fall freigegeben** (Zeitraster aus dem Sequenzkopf, jede ausdrückliche PTS auf dem
  Raster, Index per Durchlauf, Grenze 256 MiB `unsupported:scan_size`, darüber mit gespeichertem Index, siehe unten); bitgleich auf rund 40 ffmpeg-Clips, in WASM auf
  `.ts`, `.vob`, `.m2ts`. Alles Unklare wird benannt abgelehnt (Halbbild-Bilder, MPEG-1-System, unregelmäßige Zeiten, PTS-Überlauf, mehrere Programme …).
- Einzelheiten, Messtabelle, Fehlernamen und offene Punkte: `docs/wasm-video.md`, Abschnitt 10.
- Weitere Änderung: führende B-Bilder bei offenem GOP-Anfang sind jetzt auch für Überspring-Modus und Teile bitgleich (auch MXF).
- MKV/MP4 mit Startzeit ≠ 0 (früher: `seconds` in der letzten Gleitkommastelle anders): behoben, Ursache war `pts·tb − erste` statt ffmpegs `(pts − Start)·tb` mit ganzzahliger Startzeit (Minimum aller Spuren, auch Audio); `tests/video_start_time.rs`, Einzelheiten in `docs/wasm-video.md`, Abschnitt 10.
- **Dateien über 256 MiB: geschlossen durch den gespeicherten Index (Stand 2026-12-16).** `oxiframe-video index film.vob > film.idx` (WASM: Operation `index`) scannt die Datei einmal; jeder Hash-Aufruf (voll, skip, `part k/K`) bekommt ihn mit (`--index`, Feld `"index"`) und braucht weder den Durchlauf noch die Größengrenze, liest nur die Bytes seiner Teile. Ein nicht passender oder beschädigter Index ist `invalid:index_mismatch`/`invalid:index_corrupt`, nie ein anderer Hash. Format, Schutz, Messungen (1,2-GB-Dateien, Hochrechnung 2 h) in `docs/wasm-video.md`, Abschnitt 10.3. MKV/MP4/MXF brauchen das nicht (lesen nur Tabellen bzw. Blockköpfe).
- Offen: echte DVD-/DVB-Dateien.

### Etappe 4 — allgemeiner swscale-Pfad: 4:2:0 10 Bit und ungerade Höhe (M, 5 bis 8 Tage)

**ERLEDIGT 2026-12-16.** Ergebnis: `swscale.rs` (Filter, `sin_det`, `convert_general`), `yuv.rs` (Festkomma-Koeffizienten `full`),
`decoder.rs` (rohe 10-Bit-Proben), `pipeline.rs` (Pfadwahl `needs_general`, Beschnitt vor Wandlung).

- RGB-Rahmen byte-gleich zu `ffmpeg -cpuflags 0` (Rohvergleich, 13 + 6 Fälle, Zufalls-, Rausch- und Kantenbilder, volle
  Wertebereiche, 5 Matrizen mal begrenzt/voll): 0 Byte Differenz. Ganze Rahmen aller 21 Prüfdateien (p10, odd_640x359,
  odd_639x359, je MP4 und MKV, BT.601/709/2020 begrenzt/voll, Hi10P-MKV, Elephants-Dream-Form 720×406 mit Container 405,
  auch 10 Bit): je 192 Bilder bitgleich.
- JSON (`--seconds-per-hash 1` und 0, voll, `--skip`, 3 bis 4 Teile) byte-gleich zur CLI (cmp) bei allen 21 Dateien.
- WASM (`scripts/wasmrun`, `--mem 256`): p10, odd_640x359, odd_639x359, Tabellen-Vergleich und `ed405_10.mkv`, voll und skip,
  BITGLEICH; Importe nur `host.len`, `host.read_at`. Fuel je Bild: 3,07·10⁷ (Tabelle 640×360), 4,73·10⁷ (4:2:0 10 Bit),
  6,43·10⁷ (640×359), 1,33·10⁸ (639×359), 1080p: 2,7·10⁸ (Tabelle) und 4,14·10⁸ (10 Bit allgemein).
- SIMD gegen C: Ganzstrom-MD5 mit `-cpuflags 0`, mit Standard-Flags und mit `-threads 1 -filter_threads 1` bei p10, odd_640x359,
  odd_639x359, ed405_10, hd10 gleich (i5-8500); Zufallsbilder (6 Größen) gleich. Kein Unterschied gefunden.
- Echte Datei: Elephants Dream (MOV, 720×405): siehe `docs/wasm-video.md`, Abschnitt 4. Dabei fand sich ein Fehler in der
  MP4-Edit-List (`dts_shift` bei negativen `ctts` verglich falsch mit dem Abschnittsende, 24 Bilder am Ende fehlten);
  behoben (`mp4.rs`), Test `edit_list_end_with_negative_cts_offsets`.
- Abgelehnt bleibt: Grau 10 Bit und 9/12/14 Bit (`bit_depth`), 4:4:4 (`pix_fmt`), 4:2:2 8 Bit mit ungerader Breite
  (`odd_size`), ungerade Größe mit Drehung, Beschnitt auf ungeradem Bild, Seiten über 4320, MPEG-2 ungerade.
- Nicht geprüft: nur ein CPU-Typ für SIMD; `sin_det`-Gleichheit nur auf glibc-Linux; Hi10P 4:2:2 ungerade nur über
  `stsd`-Patch.

(Ursprünglicher Plan:)

- Nachbau von `initFilter`, Lanczos-Phasen (festgelegt und gegen ffmpeg geprüft), `vscale` und
  `yuv2rgb24_X`/`_full_X` für genau die nötigen Fälle.
- Abnahme:
  - RGB byte-gleich zu ffmpeg auf `p10`, `odd_640x359` und `odd_639x359`, je 50 Bilder.
  - Elephants Dream (720×405) und ein Hi10P-MKV als JSON bitgleich.
- Optional der gekennzeichnete „Nah“-Modus (Abschnitt 6), nur auf ausdrücklichen Wunsch.

### Etappe 5 — HEVC (L, 3 bis 4 Wochen, später)

- Voraussetzung: Etappe 4 (wegen Main10) und ein Nachweis, dass HEVC im Bestand vorkommt.
- Vorher: WASM-Tempo von `rust_h265` auf 1080p messen; die 15 FATE-Abweichungen klären, besonders die Bildzahl.
- Abnahme: bitgleich auf einem HEVC-8-Bit- und einem HEVC-10-Bit-MKV (je 10 min), FATE-Liste ohne neue Abweichung.
- Stand Stufe B (2026-12-16): erfüllt mit Läufen von 507 s (8 Bit 1080p) und 500 s (10 Bit 720p) statt 10 min; FATE ohne stumme Abweichung.

#### Etappe 5, Stufe A: Machbarkeit und Fundament (2026-12-16)

Stufe A baut **keine** Pipeline-Anbindung. Geliefert: geprüfter, vendorter Dekoder, Bitgleichheits- und Konformanztests,
erste WASM-Messung, diese Entscheidungsvorlage.

**1. Kandidaten (Supply-Chain, nur gelesen, nichts ausgeführt, bevor es geprüft war).**

| Kandidat | Befund | Entscheidung |
|---|---|---|
| `rust_h265` 0.4.1 (roticv, MIT OR Apache-2.0, derselbe Autor wie `rust_h264`) | 27 113 Zeilen, **0 Abhängigkeiten**, kein `build.rs`, keine Proc-Macros, kein FFI/`asm!`, kein Datei-/Netz-/Prozess-/Umgebungszugriff in `src/`; 41 `unsafe` (fast alle `shared.rs`, geteilte Tabellen für die optionalen Threads); `std` nötig (`Arc`, `Mutex`, `OnceLock`), `wasm32-unknown-unknown` baut und **läuft**; Standard ein Thread (kein `thread::spawn`); Speichergrenze `DecodeLimits` (Standard 35,65 Mio. Pixel / 512 MB je Bild); 0 Panics in 1 500 Mutationsläufen | **vendort** nach `third_party/rust_h265/` (Quelltext bis auf eine abgeschaltete Test-Zeile unverändert, `ORIGIN.md`) |
| `rusty_h265` 1.0.0 (Mata Network / „Remade With Rust", nur Apache-2.0) | 12 101 Zeilen, `forbid(unsafe_code)` im Kern, aber Abhängigkeit `rusty_h265-accel` (8 922 Zeilen, **748 `unsafe`**, SIMD mit Laufzeitwahl, x86-lastig); liest Umgebungsvariablen zur Laufzeit (`RH265_*`, Debug-Schalter); liefert nur `u16`-Ebenen; wirbt mit 4:2:2/12 Bit und eigener SEI-Prüfung | **nicht eingebunden**: mehr unsafe, Umgebungszugriff, größere Angriffsfläche; nur Schreibtisch-Prüfung, nicht gebaut. Bleibt Rückfall, falls 4:2:2 gebraucht wird |
| `oxideav-h265` 0.0.20, `wedeo`, `kodecs-h265`, `scuffle-h265` u. a. | laut Studie bzw. Metadaten Gerüst/nur Header-Parser | nicht geprüft |

Ergebnis: **kein Stopp-Befund** für `rust_h265`. Offen bleibt die Soundness der `unsafe`-Tabellen (nur gelesen, kein Miri).

**2. Konformanz (die 188 FATE-Vektoren liegen unter `/work/study/decoders/vectors/hevc/`, nichts geladen).**
Reproduziert mit `OXIFRAME_HEVC_VECTORS=... cargo test --release -p oxiframe-video --test hevc_bitexact
rust_h265_conformance -- --nocapture` (ffmpeg 8.1.2 `-cpuflags 0`, native Pixelformat): **173 von 188 bitgleich**, genau
die 15 Abweichungen der Studie. Ob ffmpeg oder Rust recht hat, zeigt `ffmpeg -err_detect crccheck` (Bildhash-SEI der Ströme):
bei den neun geprüften (ENTP_A/B, NUT_A_4/5, RPS_D_5/6, TSKIP_A, PS_A, EXT_A_3) meldet ffmpeg **0 Hash-Fehler** (bei ENTP, NUT_A_5, RPS_D_5, TSKIP und PS_A waren Hash-SEI vorhanden und geprüft): die Abweichung liegt dort bei Rust.

| Klasse | Vektoren | Befund | Entscheidung für Stufe B |
|---|---|---|---|
| (c) abgelehnt, benannt | `Main_422_10_A/B`, `IPCM_A_RExt`, `ADJUST_IPRED_ANGLE_A_RExt` (4:2:2); `PERSIST_RPARAM_A_RExt` (`log2_max_transform_skip_block_size_minus2 > 3`); `PS_A_VIDYO_3` (Rust liest Erweiterungsbits als SCC); `EXT_A_ericsson_3` (beide lehnen ab) | Rust gibt `Err`, kein falsches Bild | bleibt Ablehnung: nur Main/Main10 4:2:0 (`chroma_format_idc 1`, Luma = Chroma 8 oder 10 Bit), alles andere `unsupported:...` |
| (c') Rust dekodiert, ffmpeg verweigert | `TSUNEQBD_A_MAIN10` (Luma 10, Chroma 9 Bit) | ffmpeg: „unsupported", keine Bilder | Ablehnung bei Luma-Tiefe != Chroma-Tiefe (SPS-Prüfung) |
| (a) falsche Pixel | `ENTP_A/B_LG_2` (7 von 50 Bildern), `TSKIP_A_MS_2` (14 von 17) | Ursache nicht untersucht (vermutet: ENTP Einstiegspunkte/Slice-Header-Erweiterung, TSKIP Transform-Skip-Sonderfall) | nicht nachbaubar ohne Fehlersuche im Dekoder. Regel: Ablehnung bei `slice_segment_header_extension_length > 0` (ENTP); bei TSKIP vor Stufe B die Ursache suchen, denn `transform_skip_enabled_flag` ablehnen wäre zu streng (x265 setzt es oft; die Clips mit `tskip=1` sind bitgleich) |
| (b) andere Bildzahl | `NUT_A_ericsson_4/5` (34 statt 32), `RPS_D_ericsson_5/6` (68 statt 33) | Ursache vermutet, nicht geprüft. NUT_A: Folge BLA_W_LP, RASL_R, RASL_N: Rust gibt vermutlich genau diese 2 RASL-Bilder aus, ffmpeg verwirft sie. RPS_D: Rust gibt vermutlich erzeugte Ersatzbilder für fehlende Referenzen aus (Spec: PicOutputFlag 0; POC-Sprünge 505, 591, 676 ...) | Ablehnung über **Bildzahl-Prüfung** (siehe unten) |
| (b') selbst gebaut | EOS-NAL vor CRA mit RASL (`eos_cra.h265`): ffmpeg 120, Rust 116 Bilder | ffmpeg gibt die RASL-Bilder nach EOS trotzdem aus | Ablehnung: Strom mit EOS/EOB-NAL (Typ 36/37) außer am Ende |
| (a') CTB 16 | `ctu=16:min-cu-size=8` (x265, 320x180 und 320x176, auch ohne Beschnitt): 5 bis 9 von 10 Bildern, 42 von 48, falsch; nur mit SAO **und** Deblocking (je einzeln ausgeschaltet bitgleich), ab Bild 1 (P/B); ffmpeg erfüllt die Bildhashes | Ablehnung bei `log2_ctb_size = 4` (CTB 16); CTB 32 und 64 bitgleich |

Die Bildzahl ist der kritische Punkt (falsche Zahl = falsches *n* in `select`). Vorschlag für Stufe B, **unabhängig vom
Dekoder** (eigener NAL-Scan im Demuxer): erwartete Ausgabezahl = Zahl der Zugriffseinheiten mit `first_slice_segment_in_pic_flag`
minus Bilder mit `pic_output_flag = 0` minus verworfene RASL-Bilder (CRA am Anfang und BLA/IDR-Folgen, wie ffmpeg
`no_rasl_output_flag`). Weicht die tatsächliche Ausgabezahl des Dekoders ab, bricht die Kette mit `unsupported:hevc_frame_count`
ab. Zusätzlich sofort ablehnen: `no_output_of_prior_pics_flag = 1` bei einem IRAP, der nicht der erste ist, EOS/EOB mitten im
Strom, reservierte NAL-Typen mit `nuh_layer_id = 0`, `nuh_layer_id > 0` (Mehrschicht: ffmpeg und Rust ignorieren sie gleich,
aber nur prüfen), SEI-Typ 47 (Display Orientation, ffmpeg dreht damit selbst).

**3. Testmaterial.** `ffmpeg` 8.1.2 hat `libx265`. Der Test `crates/oxiframe-video/tests/hevc_bitexact.rs` erzeugt 18 Clips
(320x180, 48 Bilder): Main, Main10, B-Pyramide (8 B, 5 Referenzen), 4 Slices, WPP an/aus, SAO aus, Deblocking aus, geschlossene und
offene GOP (CRA/RASL), Szenenwechsel, interlaced-Flag, Full Range, BT.601/BT.2020 (10 Bit, PQ), gewichtete Vorhersage, Transform-Skip/
AMP/RECT, verlustfrei, CTU 64, `hvc1` und `hev1`, MP4 und MKV. Große Clips: `scripts/hevc-clips.sh` (aus den H.264-Quellen der
Studie, 720p/1080p, 8 und 10 Bit, mehrere Bitraten). **Nicht erzeugbar:** Tiles (x265 hat keine); dafür gelten die FATE-Vektoren
(`TILES_A/B`, `WPP_*`: alle bitgleich).

**4. Bitgleichheit (Rust-Dekoder gegen ffmpeg `-cpuflags 0 -f rawvideo`, Anzeigereihenfolge, ganze Bilder mit Beschnitt).**

| Clip | Format | Bilder ffmpeg | Bilder Rust | Bytes gleich |
|---|---|---|---|---|
| 18 Testclips (siehe 3.) | 320x180, 8 und 10 Bit | je 48 | je 48 | ja (alle 18) |
| `cra_start.h265`, `cra_start3.h265` (Start an CRA, RASL verworfen) | 320x180 | gleich | gleich | ja |
| `eos_cra.h265` (EOS vor CRA) | 320x180 | 120 | 116 | **nein** (siehe 2.) |
| `orig360_m8` / `_m10` | 640x360 | 120 | 120 | ja / ja |
| `bbb720_m8` / `_m10` | 1280x720 | 100 | 100 | ja / ja |
| `bbb1080_m8` / `_m10` | 1920x1080 (Beschnitt 1088 auf 1080) | 60 | 60 | ja / ja |
| `hq720_m8` / `_m10`, `hq1080_m8` / `_m10`, `vhq1080_m8` (crf 14 bzw. 4) | 720p / 1080p | 100 / 60 | 100 / 60 | ja (alle 5) |
| FATE-Vektoren | 188 | | | 173 ja, 15 nein (siehe 2.) |

Dieselben Clips liefen in **WASM** (wasmtime, `scripts/h265probe` + `scripts/wasmrun ... --raw`) und ergaben dieselbe
`cksum`-Prüfsumme über alle Bildbytes wie ffmpeg. Mutations-Test (`rust_h265_mutations_do_not_panic`, 1 500 Läufe): 0 Panics.

**5. Tempo in WASM** (wasmtime 50.0.2, Fuel exakt, Modul 0,85 MB, ein Thread, `simd128` über `.cargo/config.toml`
vom Compiler automatisch genutzt, keine eigenen SIMD-Kerne; Last der Maschine 1 bis 2, die CPU-Zeit ist ±15 % unsicher):

| Clip (Bilder, Eingabe je Bild) | Fuel je Bild | 2 h = 180 000 Bilder | CPU je Bild (WASM) | ffmpeg C `-threads 1` | ffmpeg SIMD `-threads 1` |
|---|---|---|---|---|---|
| 720p 8 Bit (`hq720_m8`, 11 KB) | 1,36e8 | 2,4e13 | 15,9 ms | 6,5 ms | 3,7 ms |
| 720p 10 Bit (`hq720_m10`, 11 KB) | 1,69e8 | 3,0e13 | 20,1 ms | | |
| 1080p 8 Bit (`bbb1080_m8`, 10 KB) | 2,43e8 | 4,4e13 | 27,7 ms | | |
| 1080p 8 Bit (`hq1080_m8`, 27 KB) | 3,30e8 | 5,9e13 | 37,7 ms | 14,8 ms | 8,8 ms |
| 1080p 8 Bit (`vhq1080_m8`, 70 KB, etwa 14 Mbit/s bei 24 fps) | 4,28e8 | 7,7e13 | 50,2 ms | 21,8 ms | 14,3 ms |
| 1080p 10 Bit (`hq1080_m10`, 26 KB) | 4,03e8 | 7,3e13 | 47,2 ms | 16,3 ms | 9,8 ms |

(`bbb720` 8/10 Bit, 1,04e8 / 1,37e8 Fuel je Bild bei nur 4 KB je Bild.) Die ffmpeg-Zeiten sind „user" für den ganzen Lauf einschließlich Start (etwa 0,05 s), also leicht zu hoch.
Mit `-C target-feature=-simd128` gebaut sind es 1,6- bis 1,8-mal so viel Fuel (`hq1080_m8` 5,8e8), das automatische Vektorisieren
bringt also schon viel. Einordnung:

- Gegen H.264 (Fork, 1080p voll, 2,4e8 Fuel je Bild): HEVC 1080p 8 Bit kostet das **1,0- bis 1,8-Fache** (je nach Bitrate), 10 Bit das 1,7-Fache.
- Hochgerechnet auf 2 h bei 1080p voll: **etwa 6 · 10^13 (8 Bit) bis 7,7 · 10^13 Fuel (10 Bit, hohe Bitrate), 1 h 55 min bis 2 h 30 min CPU** in WASM mit einem Thread
  (8,5 bis 8,8 · 10^9 Fuel/s); zum Vergleich H.264 1080p voll etwa 4,3 · 10^13. Ohne Teile (Parallelität) und ohne Überspringen zu langsam; mit Teilen
  (32 Teile) liegt ein Aufruf bei 2 · 10^12 Fuel, das passt zur Tool-Grenze wie bei H.264.
- Gegen nativ: WASM ist **2,3- bis 2,6-mal (8 Bit) und 2,9-mal (10 Bit) langsamer als ffmpeg C** und 3,5- bis 4,8-mal langsamer als ffmpeg SIMD
  (ein Thread, gleiche Clips).
- Überspringen: nur Bilder der Klassen `*_N` (Unterschicht ohne Referenz) und nur in der höchsten zeitlichen Schicht sind
  frei wählbar. x265 (Standard, B-Pyramide) erzeugt davon etwa die Hälfte der Bilder; Ersparnis grob 30 bis 40 % Fuel (nicht gemessen).
- Ausblick SIMD: eigene WASM-SIMD-Kerne (wie beim H.264-Fork: Faktor 2 bis 3 weniger Fuel) für Interpolation, Deblocking und
  inverse Transformation wären möglich (Quelle: reiner Skalarcode). Nicht gebaut.

**6. Risiken.** (1) Bildzahl-Abweichungen (b) und Pixelfehler (a) sind im Dekoder nicht geklärt; Stufe B ersetzt das durch strenge
Ablehnung und die dekoderunabhängige Bildzahlprüfung, behebt aber nichts. (2) Nur 15 Vektoren sind bekannt abweichend; die FATE-Menge
deckt nicht, was echte Encoder (x265, NVENC, Apple, Kamera) erzeugen: **keine echten Rips beim Nutzer geprüft**, nur x265-Clips und die
`reenc.mkv` der Studie. (3) 41 `unsafe` ohne Soundness-Beweis; ein Fehler könnte in WASM nur den Aufruf treffen (Sandbox), nativ aber Speicherfehler. (4) Tempo:
7 · 10^13 Fuel für 2 h 10 Bit ist nur mit Teilen und Parallelität verträglich. (5) Ein Fehler im Dekoder ist nicht an `rust_h265`
gebunden: der gleiche Ablehnungsweg ruft ffmpeg (CLI) wieder auf, wie bei den anderen Formaten.

**7. Empfehlung: weiter mit Stufe B**, aber nur mit den strengen Regeln (Main/Main10 4:2:0, Luma-Tiefe gleich Chroma-Tiefe,
Bildzahlprüfung, EOS/NoOutput/Layer/SEI-47/CTB 16 abgelehnt), weil: 173/188 und alle 29 erzeugten Clips (18 kleine, 11 große; CTB 16 ausgenommen) bitgleich, WASM läuft bitgleich,
Tempo etwa 1,0- bis 1,8-mal H.264. Voraussetzung unverändert: Nachweis, dass HEVC im Bestand vorkommt (Studie: „erst wenn MKV-HEVC
belegt"). Davor, ohne Aufwand für die Pipeline, lohnt ein Tag Fehlersuche an `TSKIP_A_MS_2` und `ENTP_A/B`: bleibt das aus, ist Ablehnung
bei `transform_skip_enabled_flag`/Slice-Header-Erweiterung nötig (x265 `tskip` ist aber nur bei 4x4 und bitgleich getestet).

**8. Plan Stufe B (gebaut, Ergebnis im Abschnitt „Stufe B“ unten), je 1 bis 3 Tage.**

1. *Demux.* MP4: `stsd` `hvc1`/`hev1` (und `hvc1`-Varianten wie `dvh1` ablehnen), `hvcC`: `lengthSizeMinusOne`, Arrays VPS/SPS/PPS
   (`parse_hvcc` des Crates liest Längenpräfix-NALs; Parametersätze aus `hvcC` vor dem ersten Paket einspeisen; bei `hev1` auch in-band).
   Matroska: `V_MPEGH/ISO/HEVC` mit `CodecPrivate` = `hvcC`; Header-Stripping wie bei H.264 geprüft. `Track.codec = "hevc"`.
2. *Parametersätze.* Eigener kleiner SPS-Leser im Demuxer (nur `chroma_format_idc`, Bittiefen, Größe, Beschnitt, Profil, `general_progressive/interlaced`,
   VUI-Farbangaben `video_full_range_flag`, `matrix_coefficients`) für Ablehnung und Farbmatrix; die vom Crate gelesenen Felder sind nicht öffentlich.
3. *`PacketDecoder`.* HEVC-Variante in `decoder.rs`: ein Paket = eine Zugriffseinheit; `decode_nal` je NAL, Anzeigereihenfolge (`with_display_order`),
   `with_limits` (z. B. 4096x2304) und nie `with_threads`. Ausgabe als `Picture` (u8 oder u16, 4:2:0).
4. *Ausgabelogik.* Bildzahl-Prüfung wie in 2.; die Zeit je Bild kommt wie bei H.264 aus der sortierten PTS-Folge der Pakete (B-Bild-Reihenfolge,
   `ctts`/MKV-Zeitstempel), nicht aus dem Dekoder; POC ist nur die Ordnung innerhalb einer Sequenz.
5. *Main10.* über den allgemeinen swscale-Pfad (`swscale.rs`, 4:2:0 10 Bit, Etappe 4); `yuv420p10le` entspricht dem Rust-Ausgabeformat (`u16`, 10 Bit).
6. *Teile und Überspringen.* Keyframe = IRAP (IDR, CRA, BLA; im MP4 `stss`, im MKV `SimpleBlock`-Keyframe/Cues). Beginn eines Teils an einem IRAP: **CRA mit RASL**
   verwirft ffmpeg die führenden RASL-Bilder (gemessen, bitgleich mit Rust: `cra_start*.h265`), IDR/RADL bleiben. Überspringen: Pakete mit `*_N`-Typ in
   der höchsten zeitlichen Schicht werden nicht dekodiert (NAL-Kopf lesen), aber als Bild gezählt (Index *n* bleibt); nur wenn alle Pakete des Teils so aufgebaut sind,
   sonst dekodieren (Rust hat kein „Kopf ohne Dekodieren", also Aufwand ähnlich `decode_headers` bei MPEG-2: SPS/PPS/Slice-Kopf lesen, Referenzmenge pflegen).
7. *Crop, SEI, Drehung.* ffmpeg wendet das **`conformance_window`** immer an (gemessen: 1088 auf 1080 bitgleich; im Crate ebenso beschnittene Ebenen), das
   VUI-**`default_display_window`** nur mit `-apply_defdispwin 1` (Standard aus; Crate ignoriert es ebenfalls, also gleich). Drehung: ffmpeg liest die SEI „Display Orientation"
   (Typ 47) und dreht mit der CLI; die Kette kennt nur die Container-Matrix, daher SEI 47 ablehnen (oder die Matrix dort auswerten). Farben:
   `matrix_coefficients` aus VUI, sonst Container-`colr`; BT.2020/PQ-HDR wird wie bei H.264 nicht tone-gemappt (swscale-Matrix).
8. *Tests.* `tests/video_hevc.rs`: die 18 Clips aus 3. als MP4 und MKV gegen `oxiframe hash` und gegen die WASM-Kette (`wasmrun video`), die FATE-Liste
   als Ablehnungs-Tabelle (jede der 15 Abweichungen muss entweder bitgleich sein oder benannt abgelehnt werden), Mutations-Test der Pipeline, ein 10-min-8-Bit- und ein 10-min-10-Bit-MKV
   (Abnahme des Plans), `cargo test --workspace` unverändert grün.

**Nicht geprüft (Stufe A):** echte HEVC-Filme in Spielfilmlänge; Dolby-Vision-Profile und HDR10+ (Aufbau über SEI/RPU); `hvcC`
mit mehreren Parametersatz-Arrays oder fehlenden Arrays; MP4-Edit-Listen mit HEVC; Tiles außer den FATE-Vektoren; Soundness der `unsafe`-Tabellen.

#### Etappe 5, Stufe B: HEVC in der WASM-Videokette (2026-12-16)

Gebaut: `crates/oxiframe-video/src/hevc.rs` (hvcC, SPS/PPS-Leser, Stromprüfung, Dekoder-Adapter), Demux (MP4 `hvc1`/`hev1`, Matroska `V_MPEGH/ISO/HEVC`),
`rust_h265` als reguläre Abhängigkeit (in WASM nie `with_threads` (nativ seit Performance-Stufe 4 optional und streng, `plan-performance.md` Abschnitt 16), `with_limits` 4096x2304 und 512 MB, `with_display_order`). Ziel unverändert: bitgleich zu
`oxiframe hash` (ffmpeg 8.1.2, `-cpuflags 0`) oder benannte Ablehnung, nie stumm andere Hashes.

**Zugelassen:** Main/Main10 (Profil 1 bis 3), 4:2:0, Luma- gleich Chroma-Tiefe 8 oder 10, CTB 32 und 64, Größe bis 4096x2304 (nach `conformance_window`), Tiles (nur FATE-Vektoren), WPP, mehrere Slices, B-Pyramide, offene GOPs, CRA/BLA/IDR, RASL/RADL, TSA/STSA, VFR, Startzeit ungleich 0, Container-Beschnitt (`clap`), Drehung (`tkhd`, nur 8 Bit wie bei H.264).

**Abgelehnt (feste Namen):** `unsupported:pix_fmt` (4:2:2, 4:4:4, Grau), `bit_depth` (nicht 8/10, ungleiche Tiefen), `hevc_profile` (RExt, SCC, Mehrschicht-Profile),
`hevc_ctb16` (der Dekoder rechnet SAO und Deblocking bei CTB 16 nicht bitgleich), `hevc_layers` (`nuh_layer_id > 0`, `lhvC`, MV-HEVC), `hevc_eos` (EOS/EOB mitten im Strom),
`hevc_no_output_of_prior_pics` (Flag bei IDR/BLA nach dem ersten IRAP), `hevc_nal_type` (reservierte Typen), `hevc_sei47` (SEI „Display Orientation“),
`hevc_slice_header_extension` (PPS mit `slice_segment_header_extension_present_flag`), `hevc_missing_reference` (siehe unten), `hevc_frame_count`, `hevc_decoder`
(Dekoder meldet „nicht unterstützt“), `dolby_vision` (`dvcC`/`dvvC`/`dvwC`, Sampleentries `dvh1`, `dvhe` usw.), `start_time` (Matroska-HEVC, wenn die Startzeit
von ffmpeg, die PTS des ersten Pakets, nicht dem kleinsten PTS entspricht, z. B. an einem CRA geschnittene Datei), `no_leading_irap`, `color_matrix`.
Beschädigte `hvcC`/Parametersätze: `invalid:...`.

**Entscheidungen.**

- *Farbe:* ffmpeg nimmt bei HEVC Bereich und Matrix **nur aus der VUI** (gemessen: `colr`/Matroska-Colour werden ignoriert; ohne VUI: begrenzt, Matrix unbestimmt = BT.601).
  Anders als bei H.264. Der erste Entwurf nach H.264-Vorbild lieferte falsche Hashes, der Test `colour_comes_from_vui_not_container` hält das fest.
- *Zeit:* je Bild aus der sortierten PTS-Folge der Pakete wie bei H.264. Die Zuordnung Dekoder-Bild zu Paket läuft über die POC (der Dekoder gibt keine Metadaten je Bild).
- *Bildzahl-Prüfung:* ein NAL-Scan (`hevc::scan`) liest alle Slice-Köpfe (erste Slices) und rechnet POC (8.3.1), ffmpegs RASL-Regel (`max_ra`) und `pic_output_flag` nach
  und kennt so die erwartete Ausgabe je Paket. Der Dekoder-Lauf registriert je Paket die erwartete POC; eine Ausgabe ohne erwartetes Bild oder ein am Ende fehlendes Bild
  ergibt `unsupported:hevc_frame_count`. Das fängt: Ausgabe verworfener RASL, nicht ausgegebene Bilder, falsche `pic_output_flag`-Behandlung, Verlust von Bildern im Dekoder.
- *Fehlende Referenzen (neu in Stufe B):* ffmpeg verwirft ein Bild, dessen Referenzmenge ein fehlendes Bild nennt (auch bei „foll“-Einträgen, außer IRAP); `rust_h265`
  erzeugt ein graues Ersatzbild und gibt ein Bild mit anderen Pixeln aus. Das war die Ursache von `ENTP_A/B_LG_2` und `TSKIP_A_MS_2` (Stufe A hatte Slice-Header-Erweiterung
  und Transform-Skip vermutet; beides war falsch: die ENTP-Spur hat kein `slice_segment_header_extension`, TSKIP ist ein Referenzfehler) sowie von `NUT_A_ericsson_*`
  und `RPS_D_ericsson_*`. Der Scan führt dazu die Referenzmenge mit (kurz- und langzeit, 7.3.6.1, Ableitung 7-61/7-62) und lehnt ab; zusätzlich zählt der Dekoder erzeugte
  Ersatzbilder (`generated_reference_count`, kleine Änderung in `third_party/rust_h265`, siehe `ORIGIN.md`). Die Regel zur Header-Erweiterung bleibt als Vorsichtsregel
  (lehnt auch gültige Ströme wie `WPP_*_ericsson` und `EXT_A_ericsson_4` ab; ohne Befund, dass sie nötig ist). **TSKIP braucht keine eigene Regel.**
- *Überspringen:* Pakete vom Typ `*_N` (gerade Typen unter 16) in der höchsten zeitlichen Schicht werden nicht dekodiert (nur die Parametersätze weiter gespeist),
  aber als Bild gezählt. Das ist bitgleich gemessen (alle Fälle unten); andere Pakete werden voll dekodiert. Stehen keine solchen Pakete im Strom, ist „Überspringen“ eine Volldekodierung (erlaubt, offen dokumentiert).
- *Teile:* Grenzen an IRAP-Paketen laut Scan. Bei einem CRA mitten im Strom beginnt der Vorlauf am vorigen IRAP (die RASL-Bilder des CRA brauchen Bilder davor; die Bilder des
  Vorlaufs werden verworfen). IDR und BLA brauchen keinen Vorlauf. Der POC-Offset der Sequenz wird aus dem Scan gesetzt; Parametersätze, die im Strom vor dem Teilstart standen,
  werden vor dem Start eingespeist. **Wegen offener GOPs liegen Bilder eines Teils zwischen denen des Nachbarteils** (Rang nach PTS, Grenze nach Dekodierreihenfolge): die Teillisten
  müssen nach Bildnummer (`frame`) zusammengeführt werden, nicht nur aneinandergehängt. `scripts/wasmrun` und die Tests tun das.
- *Crop/Drehung:* `conformance_window` immer (1088 auf 1080 bitgleich), VUI-`default_display_window` nie (wie ffmpeg). Container-Beschnitt und Drehung wie bei H.264;
  SEI 47 abgelehnt, 10 Bit mit Drehung abgelehnt (`unsupported:rotation`).

**Messwerte (bitgleich zu `oxiframe hash`, je Fall voll, `--skip`, Teile).**

| Fall | Ergebnis |
|---|---|
| 18 Clips aus `hevc_bitexact.rs` (8/10 Bit, B-Pyramide, Slices, Tiles, WPP, TSKIP, CRA, offene GOP, …), MP4 und MKV, 1 und 0,04 Sekunden je Hash | bitgleich (voll, skip, 3 und 5 Teile) |
| 1080p/720p, 8/10 Bit, mehrere Slices und B-Pyramide (`bbb1080_m8/m10`, `bbb720_m8/m10`, `bbb1080_slices_pyr`), 10 Bit offene GOP | bitgleich (voll, skip, 4 Teile) |
| CRA-Start (RASL verworfen), CRA-Schnitt MP4, Szenenwechsel, Full Range, BT.709, BT.2020 (nur VUI), VFR, Startzeit ungleich 0, Beschnitt 1088 auf 1080 und `clap`, Drehung 90/180/270 | bitgleich |
| Matroska-Header-Stripping, Parametersätze nur im Strom (`hev1`) | bitgleich |
| FATE-Vektoren (189 Dateien als Matroska mit POC-PTS, voll, skip, 4 Teile) | 139 bitgleich, 49 benannt abgelehnt, **0 stumme Abweichungen** (Stufe A: 15) |
| Langlauf 8 Bit: 1080p, 507 s, 508 Hashes (sph 1), x265 `veryfast`, Keyframe alle 96 Bilder | nativ voll, skip und 16 Teile bitgleich |
| Langlauf 10 Bit: 720p, 500 s, 500 Hashes | nativ voll, skip und 16 Teile bitgleich |

Die Langläufe sind knapp unter 10 Minuten (507 und 500 s); ein 10-Bit-1080p-Langlauf wurde nicht erzeugt (nur 10-Bit-1080p als Kurzclip, bitgleich).

Nativ (`oxiframe-video`, eine Zeile JSON): 8 Bit 1080p voll 179 s, skip 103 s (Maximum RSS 73/76 MB); 10 Bit 720p voll 120 s, skip 65 s (RSS 52/51 MB). CLI (`oxiframe hash`): 60 s und 33 s.

WASM (wasmtime, `scripts/wasmrun`, Fuel exakt, Speichergrenze 256 MiB, alle Läufe **BITGLEICH**):

| Lauf | Fuel gesamt | größter Aufruf | CPU | Wand | RSS-Spitze | Modulspeicher |
|---|---|---|---|---|---|---|
| 8 Bit 1080p skip, 1 Teil | 1,69e12 | 1,69e12 | 170 s | 170 s | 150 MiB | 71,7 MiB |
| 8 Bit 1080p skip, 16 Teile, 1 Thread | 1,75e12 | 1,33e11 | 178 s | 178 s | 148 MiB | 74,6 MiB |
| 8 Bit 1080p skip, 16 Teile, 2 Threads | 1,75e12 | 1,33e11 | 184 s | 92 s | 214 MiB | 74,6 MiB |
| 8 Bit 1080p skip, 16 Teile, 4 Threads | 1,75e12 | 1,33e11 | 191 s | 52 s | 344 MiB | 74,6 MiB |
| 8 Bit 1080p voll, 16 Teile, 4 Threads | 3,14e12 | 2,37e11 | 343 s | 93 s | 347 MiB | 74,8 MiB |
| 10 Bit 720p skip, 1 Teil | 9,77e11 | 9,77e11 | 99 s | 99 s | 131 MiB | 52,1 MiB |
| 10 Bit 720p skip, 16 Teile, 1/2/4 Threads | 1,05e12 | 7,24e10 | 107/110/117 s | 107/57/31 s | 131/179/274 MiB | 52,2 MiB |
| 10 Bit 720p voll, 16 Teile, 4 Threads | 1,85e12 | 1,30e11 | 207 s | 55 s | 274 MiB | 52,6 MiB |

Der Aufschlag für 16 Teile liegt bei 3,8 % (8 Bit) und 7 % (10 Bit) Fuel (Vorlauf am vorigen IRAP, `moov`/Scan je Aufruf). Die Maschine hatte Fremdlast; Fuel ist die verlässliche Größe.

**Hochrechnung 2 Stunden (7200 s, gleiche Bitrate, lineare Skalierung):** skip 1080p 8 Bit etwa 2,4e13 Fuel, etwa 41 min CPU (4 Threads: etwa 12 min Wand);
skip 720p 10 Bit etwa 1,4e13 Fuel, etwa 24 min CPU. Volldekodierung etwa 4,5e13 (1080p 8 Bit) und 2,7e13 (720p 10 Bit). Ein Teil ist je nach Zahl der IRAP-Pakete
etwa 1/16 der Datei; bei einem Fuel-Limit von 2e11 je Aufruf braucht eine 2-h-Datei 1080p im Überspring-Modus rund 120 Teile.
Die Teile folgen den IRAP-Paketen; bei x265-Standard (Keyframe-Abstand 250) sind es weniger Teile als bei 96 und die Grenzen lassen sich nicht frei wählen.

**Fuzz/Robustheit:** `crates/oxiframe-video/tests/hevc_fuzz.rs` (Parser auf Zufall und Mutationen von `hvcC`/SPS/PPS, zwei Clips mit Bitflips, Abschneiden, Doppeln durch Scan,
voll, skip und Teil; `HEVC_FUZZ=<n>`): keine Panik, Zeit- und Pufferschranken eingehalten. Ablehnungstests mit festen Namen: `rejections_have_fixed_names`, `format_rejections`, `broken_hvcc_is_named`.

**Nicht geprüft:** echte Rips in Spielfilmlänge (nur x265-Clips und die FATE-Vektoren); Dolby Vision nur über Boxen/Sampleentries abgelehnt (Matroska `BlockAdditionMapping` nicht
geprüft; ein DV-Strom mit gewöhnlichem `hvc1`-Eintrag, aber RPU-NALs vom Typ 62, wird als `hevc_nal_type` abgelehnt, nicht an der Basisschicht gehasht); HDR10+;
Soundness der `unsafe`-Tabellen in `rust_h265`; 10-Bit-1080p als Langlauf; MP4-Edit-Listen mit HEVC außer dem CRA-Schnitt; Matroska-Spuren mit mehreren Parametersatz-Arrays.

**Bildrate und `N` außerhalb von MP4 (Stand 2026-12-17).** Untersucht wurde, ob die Kette bei Matroska (H.264, HEVC,
MPEG-2), HEVC in MP4/MKV, MPEG-2 in PS/TS und MXF ein anderes `N` wählt als die CLI (wie bei MP4 mit mehreren
`stts`-Einträgen, `frame_rate_unreliable`). Ergebnis: 726 Dateien, 4356 Läufe, 0 stumme Abweichungen, kein Code geändert.
Matroska: ffprobe setzt `r_frame_rate` gleich `avg_frame_rate` aus `DefaultDuration` (auch HEVC, auch bei widersprechenden
Zeitstempeln), die Kette tut dasselbe; fehlt die `DefaultDuration`, lehnt sie benannt ab. PS/TS: die strenge
Gleichmäßigkeitsprüfung (`irregular_timestamps`) fängt jede VFR- oder verzerrte Folge ab. MXF: Rate = EditRate. Regressionstest:
`tests/frame_rate_parity.rs`. Nicht geprüft: Soft-Telecine (`repeat_first_field`), Mehrprogramm-TS, PTS-Überlauf, echte
Rips und Mitschnitte. Einzelheiten und Zahlen: `docs/wasm-video.md` (Ablehnungsliste, Punkt Bildrate).

Nicht empfohlen (derzeit): 4:4:4, ProRes/DNxHD, VP8, MPEG-4 ASP/AVI, VP9/AV1. Neu prüfen, wenn eine
Bestandszählung sie zeigt.

### Etappe 6 — H.264 in TS/M2TS — ERLEDIGT (Stand 2026-12-17)

- Ziel: H.264 in MPEG-TS/M2TS bitgleich zur CLI oder benannt abgelehnt; null stumme Abweichungen. HEVC im TS bleibt `codec`.
- Umsetzung: `crates/oxiframe-video/src/h264es.rs` (Annex-B-Zugriffseinheiten wie ffmpegs `h264_parser`, PES-Zeit je Einheit, Bildrate), `Codec::H264AnnexB` im Dekoder, Index Version 2, Teile an IDR-Einheiten. Regeln und Ablehnungsliste: `docs/wasm-video.md`, Abschnitt 10.5.
- Fund: ffprobe druckt bei TS den Strom zweimal; die CLI kann `avg_frame_rate` dann nicht lesen und nimmt nur `r_frame_rate` (aus den Zeiten, nicht aus der VUI). Die Kette rastert die PTS auf acht Raten und lehnt sonst ab; unter 5 Bildern ist `r_frame_rate` bei ffprobe falsch (`no_frame_rate`).
- Zahlen: 90 Clips (TS und M2TS) in 2 160 Läufen: 2 136 bitgleich, 24 `pix_fmt` (4:4:4), 0 abweichend. 6 Clips mit `frame_mbs_only = 0` in 144 Läufen: alle bitgleich. 137 Vektoren (zu TS umgepackt): 25 voll bitgleich, 112 benannt abgelehnt (Halbbilder, SPS-Wechsel, unregelmäßige Zeiten u. a.), 0 abweichend. Vorher: alles `codec`.
- Tests: `tests/video_h264_ts.rs`, `crates/oxiframe-video/tests/h264_ts_fuzz.rs`, `h264_ts_index.rs`. Der bisherige Test, der H.264 im TS als `codec` erwartete, prüft jetzt HEVC im TS.
- Offen: echte Mitschnitte, PAFF/1080i in getrennten PES, Zeitsprünge, SEI vor dem AUD in der vorigen PES (heute `pes_timestamps`).

## 14. Nicht geklärt

- Wie sich echte Sony-/Avid-XDCAM-MXF verhält. Gemessen wurde nur ffmpeg-MXF. Zu prüfen: System Item,
  AES3-Audio, Partitionierung, Index-Lage, Farbangaben, offene oder geschlossene GOPs.
- Feldbilder, 16×8 und Dual Prime: bitgleich mit ffmpeg-IDCT? Die ffmpeg-Encoder erzeugen sie nicht;
  der Generator des Crates ist nur gelesen.
- Wie ffmpeg führende B-Bilder offener GOPs am Dateianfang und MXF ohne Index Table behandelt.
- WASM-Tempo von MPEG-2 (nur hochgerechnet). HEVC: gemessen in Etappe 5 Stufe A (Abschnitt 13).
- `guess_correct_pts` bei gleichen PTS und seine mögliche Abhängigkeit von Frame-Threads.
- Matroska Ordered Chapters, Segment-Links und Header-Stripping (kein mkvmerge vorhanden).
- MP4-Cover vor dem Video-`trak`; `clap` in der Praxis.
- Die Codec-Häufigkeiten im Bestand des Nutzers.
