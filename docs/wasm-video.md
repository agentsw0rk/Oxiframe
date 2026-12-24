# Videokette in Rust und WASM (`oxiframe-video`)

Bereich Technik, Karte: [docs/README.md](README.md). Anwenden: [anwenden.md](anwenden.md), Nutzen: [nutzen.md](nutzen.md), Offen: [offen.md](offen.md).

Stand: auf `main`. Die Crates `crates/oxiframe-video` (Bibliothek und Programm `oxiframe-video`)
und `crates/oxiframe-video-wasm` (WASM-Modul) hashen ein Video ohne ffmpeg. Das Ergebnis ist
**Zeichen für Zeichen dieselbe JSON-Liste** wie die ffmpeg-Referenz `crates/oxiframe-ffmpeg-ref` (die frühere ffmpeg-CLI, `-cpuflags 0`).
Die CLI `oxiframe` nutzt seit Schritt 4 des [Plans ohne ffmpeg](plan-ohne-ffmpeg.md) selbst diese Kette (`src/ingest.rs`, kein ffmpeg/ffprobe
zur Laufzeit) und liefert dieselbe Liste; wo dieses Dokument „gegen `oxiframe hash`“ misst, ist daher die Referenz oder die damalige
ffmpeg-CLI gemeint (Messungen vor Schritt 4).
Was sich nicht bitgleich nachbauen lässt, wird mit einem benannten Fehler `unsupported:<grund>` abgelehnt; für die CLI heißt das
Meldung mit Grund und Exit-Code 3. Ein angenähertes Ergebnis gibt es nie.

## 1. Konzept

```
ByteSource (read_at/len) ─► Demux MP4/MOV | Matroska | MXF ─► Paketliste (Offset, Größe, PTS, Key, Discard)
   ─► Decoder (Trait `PacketDecoder`, `decoder.rs`):
        H.264: rust_h264 0.6.1 + SIMD-Patch (third_party/rust_h264; OrderedDecoder, Meta = Paketnummer) ─► YUV 4:2:0
        MPEG-2: filmcraft-mpeg2v 0.9.0 + ffmpeg-simple_idct (third_party/filmcraft-mpeg2v; `mpeg2.rs`) ─► YUV 4:2:2 / 4:2:0
   ─► RGB24 (Matrix/Range wie swscale; 4:2:2 zeilenweise)
   ─► PDQ (oxiframe-core `hash_rgb24`) ─► Auswahl jedes N-ten Bilds, Zeiten wie `src/ingest.rs` ─► JSON
```

- **Demux, selbst gebaut** (`mp4.rs`, `mkv.rs`, rund 1000 Zeilen, keine Abhängigkeiten). Gelesen wird
  ausschließlich über `read_at`. Die Datei muss deshalb nie ganz im Speicher liegen: von MP4 wird nur `moov`
  gelesen, von Matroska die Elementköpfe in einem 4-KiB-Fenster, dazu je Paket dessen Bytes.
  Fertige Crates (`mp4`, `re_mp4`, `mp4parse`, `matroska-demuxer`) wurden nicht genommen, aus drei Gründen.
  Bitgleichheit braucht ffmpegs genaue Semantik: `mov_fix_index` für Edit-Lists und verworfene Pakete,
  `avg_frame_rate` über `av_reduce`, den Beschnitt auf die Containergröße und die Farbe aus `colr`/`Colour`.
  Außerdem lesen diese Crates über `Read + Seek` oder ganze Puffer. Und jede weitere Abhängigkeit
  bedeutet mehr fremden Code im Modul.
- **Bildauswahl wie die CLI**: `N = trunc(seconds_per_hash · Bildrate)`. Die Bildrate ist ffprobes
  `avg_frame_rate`, bei `avg > 2·r` gilt `r_frame_rate`. Gewählt wird jedes N-te *ausgegebene* Bild.
  Die Zeit ist `pts · time_base`, danach folgt `normalize_times` (`pipeline.rs`). Das ist seit Schritt 4 die einzige Fassung: die CLI
  `src/ingest.rs` ruft sie aus dieser Kette auf; eine Kopie gibt es nur noch in der Referenz `crates/oxiframe-ffmpeg-ref`.
- **Decoder**: `rust_h264` (Fork unter `third_party/rust_h264`, 0.6.1 plus SIMD-Patch, siehe Abschnitt 5a) mit Feature `std`. Ohne `std` gibt 0.6.1 keinen Speicher frei (siehe Grenzen).
- **Überspring-Modus** (`mode: "skip"`): Pakete, deren Slices alle `nal_ref_idc = 0` haben und deren
  Bild nicht gewählt ist, gehen nicht an den Decoder. Die Nummer `n` eines Bilds ist dann sein Rang
  nach Container-PTS. Im Voll-Modus fällt eine falsche PTS-Reihenfolge auf (`pts_not_monotonic`), im Überspring-Modus
  nicht, weil übersprungene B-Bilder nie ausgegeben werden. Deshalb prüft `check_rank_based` vorab (nur Slice-Kopf-Anfänge,
  kein Dekodieren), dass die PTS die Anzeigereihenfolge abbilden: H.264 und HEVC über die POC (je Epoche ab IDR/MMCO5 bzw.
  IDR/BLA gleiche Reihenfolge nach POC und PTS, Epochen in PTS aufeinanderfolgend), MPEG-2 über die Ausgabereihenfolge des
  Dekoders (Anker beim nächsten Anker, B sofort); sonst `unsupported:pts_poc_mismatch`. Nur Überspringen und Teile; der
  Voll-Modus bleibt unverändert.
- **Teile** (`part`/`parts`): Der Strom wird an IDR-Paketen in K etwa gleich große Teile geteilt.
  Jeder Aufruf dekodiert nur seinen Teil. Die Antworten hintereinander ergeben die ganze Liste,
  Zeichen für Zeichen. Damit bleibt der Fuel-Bedarf je Aufruf beschränkt (Päckchen).

## 2. Schnittstelle (JSON, ahornblatt Tool-ABI wie `oxiframe-wasm`)

Exporte: `memory`, `gw_alloc(len) -> ptr`, `gw_call(ptr, len) -> (ptr << 32 | len)`. Die Antwort ist
`{"ok":"<Text>"}` oder `{"err":"<Text>"}`. Anfragen sind flache Objekte; die Hülle `{"args":…,"config":…}`
wird erkannt; unbekannte Felder sind ein Fehler.

| Anfrage | Bedeutung |
|---|---|
| `{"op":"info"}` | Version, Ops, Formate |
| `{"op":"hash_video","seconds_per_hash":1,"mode":"full"}` | Datei über die Host-Importe lesen |
| `… ,"mode":"skip"` | Überspring-Modus (gleiches Ergebnis, weniger Arbeit) |
| `… ,"part":0,"parts":8` | nur Teil 0 von 8 (Päckchen) |
| `… ,"stats":true` | `{"frames":[…],"stats":{…}}` (Pakete, dekodiert, N, Bildrate) |
| `{"op":"hash_video_bytes","data":"<Base64>",…}` | Ersatzweg: ganze Datei in der Anfrage, ohne Importe nutzbar |
| `{"op":"index"}` | nur MPEG-PS/TS: ein Durchlauf über die ganze Datei, Antwort `ok` = gespeicherter Index (Text, Base64; Abschnitt 10.3) |
| `{"op":"hash_video",…,"index":"<Base64>"}` | MPEG-PS/TS mit gespeichertem Index: kein Durchlauf, keine Größengrenze, nur die Bytes der eigenen Teile |

`ok` enthält die Liste wie `oxiframe hash`: `[{"frame":0,"seconds":0.0,"quality":…,"hash":"…","run":1},…]`.
Fehlertexte: `unsupported:<grund> (<detail>)`, `invalid:…` (kaputte oder abgeschnittene Datei),
`io:…`, `decode:…`, `request:…`.

### Vertrag der Leseschnittstelle (Importe, Modul `host`)

- `host.len() -> i64`: Dateigröße in Bytes. Sie ist während des Aufrufs konstant.
- `host.read_at(offset: i64, ptr: i32, len: i32) -> i32`: liest ab `offset` höchstens `len` Bytes nach
  `memory[ptr..ptr+len]`. Rückgabe ist die Zahl gelesener Bytes. `0` heißt `offset >= len()`; weniger als
  `len` gibt es nur am Dateiende. Ein negativer Wert ist ein Fehler (das Modul antwortet dann mit `io:`).
  Der Host prüft, dass `ptr+len` innerhalb von `memory` liegt; das Modul ruft nur mit gültigen Werten auf.
- Zugriffsmuster: wenige kleine Lesezugriffe für die Köpfe, danach ein Zugriff je Paket, aufsteigend.
  Bei tears60 sind es 1455 Aufrufe für 30 MB, bei MP4 mit `moov` am Ende ein Sprung dorthin.
- Ohne Importe (Feature `host-read` aus, oder nicht wasm32) gibt es nur `hash_video_bytes`.

## 3. Was bitgleich nachgebaut ist und was abgelehnt wird

Nachgebaut ist:
- MP4/MOV: stts, ctts (auch negativ; Edit-List-Ende vergleicht `dts_roh + ctts`, wie ffmpeg), stss, stsc, stsz/stz2, stco/co64, Edit-List mit leeren Abschnitten
  plus einem Abschnitt der Rate 1 (Pakete außerhalb werden dekodiert, aber nicht ausgegeben, wie `mov_fix_index`)
- Matroska: SimpleBlock und BlockGroup, Cluster unbekannter Größe, DefaultDuration, TrackTimestampScale
- H.264 High 4:2:0 8 bit, mit B-Pyramide, mehreren Slices und Open GOP; **seit Etappe 2** auch interlaced (MBAFF, PAFF,
  `fake-interlaced`), Grau (4:0:0), 4:2:2 mit 8 und 10 Bit (10 Bit auf 8 Bit gerundet, siehe 3b), ungerade Breite;
  **seit Etappe 4** auch 4:2:0 mit 10 Bit (High10/Hi10P), ungerade Höhe (8 und 10 Bit, gerade und ungerade Breite) und
  ungerade Größen nach Container-Beschnitt, über den allgemeinen swscale-Pfad (`swscale.rs`, siehe 3c)
- Farbe: Matrix 1/5/6/4/7/9 aus VUI oder Container, Full Range; Beschnitt per SPS und auf die Containergröße
- Drehung/Spiegelung (MP4 `tkhd`·`mvhd`-Matrix, H.264-SEI „Display Orientation“) und Container-Beschnitt
  (Matroska `PixelCrop*`, MP4 `clap`) wie die CLI (`crop`, dann `transpose`/`hflip`/`vflip`), Einzelheiten in 3b
- Matroska: Header-Stripping (`ContentCompAlgo 3`); H.264 mit Parametersätzen nur im Strom (`avcC` ohne SPS/PPS)

Abgelehnt wird mit `unsupported:`, jeweils mit Grund:
- Codec: anderer Codec, `encrypted`, `svc_mvc`
- Bildformat (H.264): `pix_fmt` (nur noch 4:4:4), `bit_depth` (alles außer 8 Bit sowie 4:2:0/4:2:2 mit 10 Bit; also Grau mit 10 Bit und
  9/12/14 Bit), `odd_size` (ungerade Breite bei 4:2:2 mit 8 Bit; ungerade Größe mit Drehung oder Spiegelung; Beschnitt auf
  einem ungeraden Bild; ungerade Größe bei Grau und bei einem SPS-Maß mit ungerader Seite), `size` (Seite über 4320 im
  allgemeinen Pfad), `swscale_path` (Filterform, die der Nachbau nicht kennt). MPEG-2 (4:2:2 und 4:2:0, auch interlaced) siehe
  Abschnitt 9; dort bleiben `odd_size`, `color_matrix`, `format_change`, `size` abgelehnt
  (MPEG-2 ungerade; die Elephants-Dream-Form H.264 720×405 läuft seit Etappe 4)
- Bildgeometrie: `crop_offset` (SPS-Beschnitt links/oben), `rotation` (Display Matrix keine Drehung um 90 Grad und keine
  Spiegelung, also andere Winkel, Skalierung, Scherung; 90-Grad-Drehungen bei 4:2:2; SEI im Strom wechselnd, nur in
  einem Teil der Pakete, nach dem ersten Slice, nicht in Vierteldrehungen; Matrix im Container und SEI zugleich),
  `container_crop` (`clap` nicht auswertbar: Nenner 0, zu kurze Box, negative Ränder; Matroska `PixelCrop*` größer als das Bild;
  Beschnitt, bei dem `crop` nichts übrig lässt)
- Farbe: `color_matrix` (z. B. YCgCo, GBR)
- Container: `fragmented_mp4`, `edit_list` (alles außer der Form oben), Lacing, `no_default_duration`, `content_encoding`
  (Matroska: alles außer genau einem Eintrag mit Header-Stripping über die Paketdaten; also zlib, bzlib, lzo,
  Verschlüsselung, mehrere Einträge, Header über 4096 Bytes), `projection`
- Zeitstempel: `pts_not_monotonic` (gleiche oder fallende PTS; ffmpeg wechselt dann auf DTS-Zeiten, das ist
  nicht nachgebaut), `pts_poc_mismatch` (nur Überspringen und Teile: PTS weichen von der Anzeigereihenfolge ab, z. B. B-Bilder
  mit `PTS = DTS` nach `ffmpeg -c copy`; sonst stumm falsche Bildnummern), `no_leading_idr`, `format_change`
- Bildrate: `frame_rate_unreliable` (nur MP4/MOV ohne von der Datei gesetzte `r_frame_rate`, also mehrere `stts`-Einträge,
  und `avg_frame_rate` über dem Vierfachen der Rate der längsten Paketdauer; Voll-Modus, Skip und Teile). Die CLI
  nimmt bei `avg > 2·r` die von ffprobe geschätzte `r_frame_rate` und damit ein anderes `N`; die Schätzung ist nicht
  nachbaubar. Befund 2026-12-17: 12 JVT-Vektoren (per `ffmpeg -c copy` in MP4) wichen schon im Voll-Modus still von der
  CLI ab (`r` 50/1, `avg` 145 bis 849 durch 250 und mehr Pakete mit Dauer von 1 bis 2 Takten; CLI `N = 50`, Kette 145
  bis 849), jetzt 0 stumme Abweichungen; die Grenze 4 liegt zwischen dem Größten der bitgleichen (3,0) und dem
  Kleinsten der Abweichenden (5,8). Test: `crates/oxiframe-video/tests/frame_rate_unreliable.rs`
  (`OXIFRAME_RATE_VECTOR`). **Weitere Container geprüft (2026-12-17), keine stille Abweichung:** 726 Dateien, 4356 Läufe
  (je `--seconds-per-hash` 1, 0,5 und 5, Voll und `--skip`, gegen `oxiframe hash`), 0 stumme Abweichungen, kein Code
  geändert. Matroska (H.264, HEVC, MPEG-2; CFR 24 bis 200, VFR, Rohströme mit fremdem `-framerate`, per `setts`
  um 0,25 bis 40 verzerrte Zeitstempel, JVT- und FRExt-Vektoren, HEVC-Vektoren): ffprobe setzt `r_frame_rate` gleich
  `avg_frame_rate` aus `DefaultDuration`, auch bei HEVC und bei Zeitstempeln, die der `DefaultDuration` widersprechen
  (`r` höchstens größer als `avg`, nie unter `avg/2`); ohne `DefaultDuration` lehnt die Kette mit `no_default_duration`
  ab. HEVC in MP4 hat dieselbe Lücke wie H.264 (mehrere `stts`-Einträge) und läuft über `check_frame_rate_reliable`
  (66 Läufe der HEVC-Vektoren abgelehnt, 0 Abweichungen). MPEG-2 in PS/TS: jede nicht gleichmäßige PTS-Folge
  (VFR, verzerrt, 23,976/29,97/59,94 mit Bilddauer ohne ganze 1/90000 s) wird schon mit `irregular_timestamps`
  abgelehnt; gleichmäßige Folgen sind bitgleich. MXF OP1a: Rate = EditRate, 15 Bilder/s wird als `container`
  abgelehnt; sonst bitgleich. Test: `crates/oxiframe-video/tests/frame_rate_parity.rs` (40 Clips, vergleicht
  `Stats::every` mit dem aus ffprobe nach der CLI-Regel berechneten `N`, auch bei Teilen). Nicht geprüft:
  echte Rips und Sendungsmitschnitte, Soft-Telecine (`repeat_first_field`), Halbbild-MPEG-2 in PS/TS mit
  unregelmäßigen Dauern, Mehrprogramm-TS, PTS-Überlauf, MXF mit unregelmäßigen Zeiten, H.264/HEVC in PS/TS
  (ohnehin als `codec` abgelehnt), `-itsoffset` nur bei CFR.

## 3b. Etappe 2: Geometrie, Pixelformate, Matroska-Sonderfälle (Stand 2026-12-15)

Alles unten ist gegen die CLI (`oxiframe hash`, ffmpeg 8.1.2) bitgleich gemessen (Voll-Modus, `--skip`, 3 bis 4 Teile,
MP4 und Matroska, `tests/video_geometry.rs`; Einzelheiten und Messwerte im Plan, Abschnitt „Etappe 2“) oder wird mit
dem genannten Fehler abgelehnt. Die Clips der Tests haben Rauschen in Luma und Chroma, damit Zufallsdaten
Randfälle der Wandlung und der Ausrichtung treffen.

- **Interlaced** (`frame_mbs_only_flag = 0`, Matroska `FlagInterlaced`): kein Sondercode. Die CLI deinterlaced nicht, die
  RGB-Wandlung kennt den Merker nicht. Gemessen: MBAFF (x264 `+ildct+ilme`), `fake-interlaced`; echte PAFF/Feldströme nur über
  die Dekoder-Vektoren (siehe Plan, Punkt 7). Zwei Halbbilder in getrennten Paketen (MPEG-TS) bleiben unbehandelt.
  **Feldbilder (PAFF/Field) in MP4/MKV:** Voll-Modus bitgleich (CVFI1_Sony_D, CVFI1_SVA_C, CVNLFI1, Sharp_MP_Field_1/2), aber `ffmpeg -c copy` legt ein Paket je Halbbild ab; skip und Teile leiten die Bildnummer aus der Pakettabelle ab (Paket = Bild) und lieferten `decode:N von M gewählten Bildern ausgegeben`. Seitdem lehnt `check_rank_based` solche Ströme vorab mit `unsupported:skip_field_pictures` ab (Paketnummer im Detail). Befund und Tabelle: Plan, Etappe 2, Punkt 7.
- **Grau und 4:2:2:** Der Dekoder liefert Grau als 4:2:0 mit U/V = 128 (wie ffmpeg `yuv420p`/`yuvj420p`), 4:2:2 mit
  halber Chroma-Breite und voller Höhe (`yuv422p_rgb24_c`: jede Luma-Zeile nutzt ihre Chroma-Zeile).
- **4:2:2 mit 10 Bit:** ffmpeg nimmt den allgemeinen Skalierer (`hScale16To15`, `yuv2rgb_1_c`/`_X_c`). Im Ergebnis ist das
  „Luma `(x + 2) >> 2` **ohne Klemmen** (kann 256 werden; swscale klemmt Luma nicht, die Tabelle ist darüber verlängert),
  Chroma `(x + 2) >> 2` (256 gleich 255, weil die Chroma-Tabellen am Rand klemmen), dann dieselben 4:2:2-Tabellen“.
  Die Plan-Formel `min(255, ·)` für Luma war falsch: bei Luma 1022/1023 weicht sie um 1 ab. Belegt mit Zufallsdaten
  (30 Bilder 640×360 `yuv422p10le`, 1/8 der Proben Extremwerte, je ein Lauf für BT.601 begrenzt, BT.709 begrenzt, BT.709
  voll, BT.601 voll): 20 736 000 Bytes je Lauf, alle **bitgleich** zu `ffmpeg -cpuflags 0 ... scale=lanczos,format=rgb24`;
  außerdem ein verlustbehaftet kodierter Rauschfilm (320×180, 8 Bilder, `crf 10`). 4:2:0 mit 10 Bit läuft seit Etappe 4 (3c).
- **3c, Etappe 4: allgemeiner swscale-Pfad (`swscale.rs`).** ffmpeg nimmt den Tabellenkonverter nur bei 8 Bit und gerader
  Ausgabehöhe (`swscale_unscaled.c`); sonst läuft `ff_swscale` mit Lanczos (Filtergröße 7). `vf_scale` setzt die
  Chroma-Lage auf "unbekannt", also gilt immer Lage 128/128. Nachgebaut: `initFilter` (Lanczos, Reduktion mit 0,002),
  `hScale8To15`/`hScale16To15`, `yuv2rgb24_X_c` und bei ungerader Breite (`SWS_FULL_CHR_H_INT`) `yuv2rgb24_full_X_c`.
  Bei ungerader Höhe hat jede Zeile ihre eigene Phase; eine feste Tabelle geht nicht. Die Koeffizienten braucht der Nachbau
  als `sin`; ohne libm im WASM rechnet `sin_det` (Doppel-Doppel-Arithmetik, nur + − × ÷) und ergibt dieselben Filter wie
  glibc für alle Größen 3 bis 4320 (ausführlicher Test, ignoriert, 207 s). Der Pfad rechnet auf den zugeschnittenen
  YUV-Ebenen (Container-Beschnitt, `crop`), nur ohne Drehung. 4:2:2 mit 10 Bit und geraden Maßen bleibt im Tabellenpfad
  (Vertikalfilter ist die Identität, siehe oben). Die frühere CLI rief ffmpeg mit `-cpuflags 0` auf, also läuft immer der C-Pfad;
  SIMD und C ergaben bei allen Prüfdateien (i5-8500) dieselben Bytes.
- **Ungerade Breite** (nur 4:2:0/Grau, nur aus der Containergröße, ohne Beschnitt und ohne Drehung): Tabellenpfad, die letzte
  Spalte bleibt 0 (swscale schreibt sie nie), der Rest wie bei der geraden Breite davor. PDQ rechnet auf der ungeraden Breite.
- **Beschnitt** (Matroska `PixelCrop*`, MP4 `clap`; Track-Feld `crop`): wie der `crop`-Filter ohne `exact` auf dem Bild nach SPS-
  und Containergrößen-Beschnitt: `w = (iw − L − R) & ~1`, `h = (ih − T − B) & ~vsub`, `x = L & ~1`, `y = T & ~vsub`
  (`vsub` = 1 bei 4:2:0, 0 bei 4:2:2). Beispiel `PixelCropTop = 5`: y = 4, Höhe 354 statt 355. Ergibt sich dabei eine
  ungerade Höhe (nur 4:2:2) oder ist der Beschnitt ungültig, wird abgelehnt. `clap`: wie `mov_read_clap` (Brüche, Rundung abwärts,
  ungültige Boxen ignoriert); nicht auswertbare Angaben `unsupported:container_crop`.
- **Drehung und Spiegelung** (Track-Feld `transform`): MP4: `tkhd`-Matrix mal `mvhd`-Matrix (wie `mov_read_tkhd`; fehlt die
  `mvhd`-Matrix, ist das Produkt 0 und ffmpeg dreht nicht). SEI: payloadType 47 vor dem ersten Slice des Pakets, die letzte
  Nachricht gilt, `cancel_flag` und Winkel 0 ohne Spiegelung sind neutral, Winkel nur in Vierteldrehungen. Angenommen werden nur die
  acht Matrizen aus Einheitsbeträgen (`Transform::from_matrix`); Abbildung wie `ffmpeg_filter.c` (`transpose=clock`/`cclock`/
  `clock_flip`/`cclock_flip`, `hflip`, `vflip`). Beschnitt wirkt vor der Drehung. Die Drehung läuft nach `yuv→rgb` auf den
  RGB-Pixeln (bei geraden Maßen gleich der YUV-Drehung); PDQ bekommt dann ggf. vertauschte Breite und Höhe. Ausnahme: 90-Grad-Drehungen
  bei 4:2:2 weichen um wenige Stufen ab (ffmpeg macht aus der transponierten Chroma 4:4:0), sie sind `unsupported:rotation`;
  Spiegelung und 180 Grad bei 4:2:2 sind gleich.
  Matroska-Dateien mit Drehung schreiben `ProjectionPoseRoll`; das ist `unsupported:projection` (nicht geändert).
- **SEI-Drehung in Teilen:** Die Matrix gilt für alle Bilder gleich oder die Datei wird abgelehnt: ffmpeg baut bei jedem Wechsel
  der Matrix (auch „Matrix fehlt“) den Filtergraph neu, die Auswahl `select=not(mod(n,N))` zählt dann von vorn und die Hashes
  gehören zu anderen Bildern (gemessen an `h264_metadata=display_orientation=insert`: SEI nur am ersten Paket, die CLI wählt
  danach Bild 1, 1+N, …). Jeder Aufruf liest deshalb das **erste Paket** der Datei (SEI und Parametersätze) und lehnt ab, wenn eines
  seiner eigenen Pakete eine andere Drehung hat. Weicht ein Paket in Teil k ab, lehnt Teil k ab; die anderen Teile liefern
  gültige Listen für ihre Bilder (die Drehung des ersten Pakets gilt dort wirklich). **ahornblatt muss die ganze Datei
  verwerfen, sobald ein Teil ablehnt.** Die Container-Matrix (MP4) und der Beschnitt sind Dateikopf-Daten und gelten in jedem Teil.
- **Matroska Header-Stripping:** Der Spurkopf `ContentEncodings` mit einem Eintrag, Typ 0, `ContentCompAlgo 3`, Scope 1: die
  `ContentCompSettings` (höchstens 4096 Bytes) werden jedem Paket vorangestellt (`Track::packet_prefix`); Teilgrenzen lesen die
  NAL-Köpfe über dieselbe Sicht. Gemessen mit einem eigenen Matroska-Schreiber im Test (kein `mkvmerge`): zwei Nullbytes
  wie mkvmerge sie abtrennt.
- **Parametersätze nur im Strom:** Hat die `avcC` keine SPS, gilt die erste SPS im ersten Paket; SPS/PPS des ersten Pakets gehen
  vor jedem Teil an den Dekoder (der Strom trägt sie evtl. nur einmal am Anfang). Fehlt auch dort die SPS: `invalid:keine SPS`.
  Matroska ganz ohne `CodecPrivate` (Annex-B-Pakete) bleibt `invalid:CodecPrivate (avcC) fehlt`.

Messwerte WASM (wasmtime, `scripts/wasmrun`, Fuel exakt; das Modul importiert nur `host.len` und `host.read_at`): alle unten
**BITGLEICH** zur CLI, je voll, skip und skip mit 3 Teilen.

| Clip (Container) | Fuel voll | Fuel skip |
|---|---|---|
| ilace.mp4 / .mkv (MBAFF, 176×144 / 640×360 `ilace.mp4`) | 1,71·10⁹ / 1,10·10¹⁰ | 1,21·10⁹ / 6,75·10⁹ |
| fakeil.mp4 (640×360) | 8,06·10⁹ | 5,09·10⁹ |
| gray.mp4 / p422.mp4 / p422_10.mp4 (640×360, 8 Bilder je Sekunde gehasht) | 7,91·10⁹ / 9,47·10⁹ / **4,28·10¹⁰** | 4,94·10⁹ / 5,91·10⁹ / 2,27·10¹⁰ |
| odd_639x360.mp4 | 8,06·10⁹ | 5,11·10⁹ |
| rot90 / rot180 / rot270 / hflip / rot90h (.mp4) | 8,06·10⁹ je | 5,11·10⁹ je |
| cropb / cropt / cropt5 (.mkv, `PixelCrop*`) | 7,95·10⁹ je | 4,99·10⁹ je |
| SEI 90 und 270+hflip+vflip in jedem Paket (.mkv, 176×144) | 1,35·10⁹ | 9,59·10⁸ |
| Header-Stripping (.mkv) | 1,35·10⁹ | 9,53·10⁸ |
| Parametersätze nur im Strom (.mkv, an jedem Keyframe / nur im ersten Paket) | 1,39·10⁹ | 1,09·10⁹ |

4:2:2 mit 10 Bit kostet das 4- bis 5-Fache an Fuel (der Dekoder rechnet dort 16-Bit-Proben ohne SIMD-Kerne).

Fuel je gehashtem Bild (Wandlung plus PDQ, Differenz sph 0 gegen 99; Etappe 4):

| Fall | Pfad | Fuel je Bild |
|---|---|---|
| 640×360 8 Bit | Tabelle | 3,07·10⁷ |
| 640×360 4:2:2 10 Bit | Tabelle nach Rundung | 3,2·10⁷ |
| 640×360 4:2:0 10 Bit (`p10.mp4`) | allgemein | 4,73·10⁷ |
| 640×359 8 Bit | allgemein | 6,43·10⁷ |
| 639×359 8 Bit | allgemein, volle Chroma | 1,33·10⁸ |
| 1920×1080 8 Bit | Tabelle | 2,7·10⁸ |
| 1920×1080 4:2:0 10 Bit | allgemein | 4,14·10⁸ |

Die 10-Bit-Dekodierung selbst kostet bei 640×360 etwa 1,56·10⁸ je Bild (nicht in der Tabelle). Gesamt-Fuel (8 Hashes,
voll / skip): p10.mp4 3,03·10¹⁰ / 1,65·10¹⁰; odd_640x359 8,28·10⁹ / 5,33·10⁹; odd_639x359 8,94·10⁹ / 5,99·10⁹;
ed405_10.mkv 3,37·10¹⁰ / 2,27·10¹⁰. Alle **BITGLEICH** (Importe nur `host.len`, `host.read_at`). Nicht optimiert.

Fremde Annahmen, die **nicht** geprüft sind: echte Dateien von Handys (nur ffmpegs `-display_rotation` und selbst eingefügte SEI),
MP4 mit `avc3` und leerer `avcC` (nur Matroska nachgestellt), echte PAFF-Ströme in MP4/MKV (siehe Plan, Punkt 7),
Matroska mit Drehung (dort `unsupported:projection`).


### 3d. Skalierer (`scale.rs`, Plan-Variante B, Stand 2026-12-17)

`oxiframe-video --downsample N` und die Bibliotheksfunktionen `hash_video_scaled`, `hash_track_scaled`, `hash_track_with_frames_scaled`,
`hash_video_indexed_scaled` (Parameter `scale: Option<(u32, u32)>`) liefern dieselben Bilder und Hashes wie
`oxiframe --downsample N hash` (`scale=W:H:flags=lanczos,format=rgb24`, ffmpeg 8.1.2, `-cpuflags 0`). Das Embedding-Bild (224×224) ist
derselbe Fall. Ohne Angabe oder bei einem Ziel gleich der Bildgröße (nach Beschnitt und Drehung) ändert sich nichts: alle bisherigen Ausgaben
bleiben bytegleich, das WASM-Modul (`oxiframe-video-wasm`, `api.rs`) ist **unverändert** (kein neuer Export, kein neuer Import; der Fuel-Bedarf
der Skalierung ist dort nicht gemessen).

**Was ffmpeg tut und was nachgebaut ist** (alles gegen die Ausgabe von ffmpeg gemessen, Rohebenen und echte Clips):

1. Ein einziger swscale-Schritt YUV → RGB24; `flags=lanczos`, keine weiteren Flags (`accurate_rnd`, `full_chroma_int`, `bitexact` aus; `-v verbose`
   zeigt `flags:0x00000200`). Filter je Richtung und Ebene mit `initFilter` (Lanczos, Parameter 3, Filtergröße `1 + 6·src/dst` beim Verkleinern,
   sonst 7; Reduktion mit 0,002; Normierung mit Fehlerverteilung; Koeffizienten 14 Bit horizontal, 12 Bit vertikal): Luma horizontal `src_w → dst_w`,
   Chroma horizontal `ceil(src_w/2) → dst_w/2` (bei **ungerader Zielbreite** `→ dst_w`, `SWS_FULL_CHR_H_INT`, dann `yuv2rgb24_full_X_c`),
   Luma vertikal `src_h → dst_h`, Chroma vertikal `ceil(src_h/2) → dst_h` (4:2:0) bzw. `src_h → dst_h` (4:2:2). Alle Lagen 128 (Mitte).
   Die Chroma-Lage im Strom (VUI `chroma_sample_loc_type`, x264 `chromaloc=0/1`) ändert nichts (gemessen, gleiche Bytes).
2. Horizontal `hScale8To15_c`/`hScale16To15_c` (15 Bit), vertikal und Ausgabe in einem Schritt `yuv2rgb24_X_c` (Tabellen,
   `(1<<18 + Σ)>>19`, kein Dither bei RGB). Haben beide Vertikalfilter eine Stufe, ist `yuv2rgb24_1_c` dasselbe; haben beide genau zwei Stufen,
   nähme ffmpeg `yuv2rgb24_2_c`: nicht nachgebaut, `unsupported:scale_path`.
3. **Zweischritt (ffmpeg `RETCODE_USE_CASCADE`)** ab einer Filtergröße von **256 nach dem Kürzen** in einem der vier Filter (255 geht direkt;
   gemessen an den Breiten 1316 und 1317 → 30; das entspricht etwa einem Faktor von 42,5 bei kleinen Zielen). Dann skaliert ffmpeg erst nach
   `yuv420p` 8 Bit auf `(⌊√(src_w·dst_w)⌋, ⌊√(src_h·dst_h)⌋)` (`yuv2planeX_8_c`; bei Quellen über 8 Bit mit dem Dither `ff_dither_8x8_128`, V mit
   Versatz 3), dann von dort nach RGB24. Betroffen: 1920×1080 → 16 und 32, 1280×720 → 16, 720×576 → 16, 3840×2160 → 16, 32 und 64 usw.
   (`--downsample 16/32` auf HD, `--downsample 64` auf 4K). **Nachgebaut nur für BT.601 (`unknown`, `bt470bg`, `smpte170m`) mit begrenztem
   Bereich:** bei anderer Matrix oder vollem Bereich wandelt ffmpegs erster Schritt über einen RGB-Zwischenschritt
   (`YUV color matrix differs for YUV->YUV, using intermediate RGB to convert`); das ist nicht nachgebaut und wird als
   `unsupported:scale_colorspace` abgelehnt (typisch: HD mit BT.709-Marke und `--downsample 16/32`).
4. Gleiche Größe wie das Ziel: kein Skalierer; ffmpeg nimmt den Sonderkonverter (Tabellenpfad, `yuv.rs`) bzw. den allgemeinen Pfad ohne
   Größenänderung (`swscale.rs`), die Kette ebenso (gemessen: `ScalePlan` bei gleicher Größe wäre für gerade Höhe 8 Bit **nicht** gleich).
5. Beschnitt (`clap`, `PixelCrop*`, SPS/Container) und Drehung/Spiegelung wirken **vor** der Skalierung auf den YUV-Ebenen
   (`Transform::apply_plane`; Chroma-Ebenen werden je für sich gedreht). Die RGB-Variante (wie ohne Skalierung)
   ist hier nicht verwendbar und nicht gemessen. Mit Skalierung geht deshalb auch die Drehung bei 4:2:0 mit 10 Bit (ohne Skalierung `unsupported:rotation`);
   weiter abgelehnt: ungerade Maße mit Drehung, 90 Grad bei 4:2:2, Beschnitt bei ungeradem Bild im allgemeinen Pfad (wie bisher).
6. Der Plan (Filter) hängt nur von Quell- und Zielgröße ab und wird je Lauf einmal berechnet; die Umrechnung hat keinen Zustand zwischen
   Bildern. `sin_det` ersetzt `sin` (kein libm, auf jedem Ziel gleich); der Test `filters_equal_glibc_sin` belegt dieselben Filter wie mit
   `f64::sin` (glibc) für alle Paare aus den Größenlisten und Zufallspaare mit Quellen bis 8192.

**Ergebnis der Messung** (alles gegen ffmpeg, 0 stumme Abweichungen). `crates/oxiframe-video/tests/scale_bitexact.rs` (Zufallsebenen und
Verläufe, Rohdaten, BT.709 begrenzt; bei Zweischritt BT.601) und `tests/video_scale.rs` (H.264-Clips gegen die CLI: jedes Bild, Hash-Listen
voll/skip/in Teilen, MP4 und MKV):

| Quellformat | Quellgrößen | Zielgrößen | Ergebnis |
|---|---|---|---|
| yuv420p 8 Bit | 1920×1080, 1280×720, 1280×534, 720×576, 720×480, 640×360, 320×240, 176×144, 853×480, 1279×719, 175×143 | 224², 64², 128², 256², 512² (auch Vergrößern), 100×300, 640×360, 51×37, 101×55 | bitgleich |
| yuv420p 8 Bit | dieselben | 16², 32² bei Faktor unter 42,5 (z. B. 640×360 → 16²) | bitgleich |
| yuv420p 8 Bit, BT.601 begrenzt (auch ungetaggt) | HD, SD, 4K | 16², 32² (HD), 64² (4K), 24×40, 17×15: Zweischritt | bitgleich |
| yuv420p 8 Bit, BT.709/2020, voller Bereich | 1920×1080, 3840×2160 | Ziele mit Zweischritt (16², 32²; 4K: 16², 32², 64²) | **abgelehnt** `unsupported:scale_colorspace` |
| dieselben mit BT.709/2020/voller Bereich | | Ziele ohne Zweischritt | bitgleich (alle fünf Matrizen, beide Bereiche geprüft) |
| yuv422p 8 Bit | 9 Größen wie oben (Rohebenen), 320×240, 175×143 (Clip) | wie 4:2:0 | bitgleich; Zweischritt nur BT.601 |
| yuv420p10le, yuv422p10le | 1280×720 bis 176×144 (Rohebenen), 320×240 (Clip), 175×143 | 224², 64², 100×300, 33×17, 512² | bitgleich (Dither im Zweischritt belegt) |
| alle | 3840×2160 | 224², 128², 64² | bitgleich |
| alle | 1×1, 2×2, 3×3, 5×3, 7×2, 9×9, 4×4 | 1², 2², 5², 16², 33×17, 224² | bitgleich bis auf **4×4 bei 4:2:2** (`scale_path`, abgelehnt) |
| mit Drehung (90/180/270, `hflip`, `vflip`, Kombinationen), 4:2:0 8 und 10 Bit, 4:2:2 (Spiegelung, 180°) | 640×360, 320×240 | 16², 64², 224², 100×300 | bitgleich |
| mit Beschnitt (`clap`, auch mit Drehung), SPS-1088 auf 1080 | 640×360, 1920×1088 | 32², 64², 224², 100×300 | bitgleich |
| gleiche Größe wie das Ziel | 176×144 | 176×144 | bitgleich zur CLI (ohne Skalierer) |
| Ziel 0, über 16384, unter 5 (PDQ) | | | abgelehnt `unsupported:scale_size` |
| Quelle über 8192 Kanten, Zweischritt mit weiterem Zweischritt, Faktor ohne Verkleinerung bei `area ≤ 4·Ziel` im Zweischritt | | | abgelehnt `unsupported:scale_path` / `scale_size` |

**Laufzeit** (nativ, ein Kern, Skalierer allein je Bild; `cargo test --release -p oxiframe-video --test scale_bitexact -- --ignored --nocapture bench`):
3840×2160 → 224²: 17 ms (ffmpeg C-Pfad einschließlich Programmstart: 71 ms); → 64²: 22 ms; 1920×1080 → 224²: 5,4 ms (ffmpeg 21 ms);
1920×1080 → 16² (Zweischritt): 4,5 ms; 1280×720 → 224²: 3,0 ms (ffmpeg 12 ms). Das ist unter dem Zielwert (höchstens das Doppelte von ffmpeg).

**Nicht geprüft:** `tests/reference.rs` (128×128 gegen Metas Referenzen; `THREATEXCHANGE_DIR` nicht gesetzt); SEI-Drehung zusammen mit Skalierung (dieselbe
`Transform` wie bei der Container-Matrix, aber kein eigener Bildvergleich); HEVC und MPEG-2 mit Skalierung (nur H.264-Clips; die Skalierung selbst
ist codec-unabhängig, der Rohebenen-Test deckt Format und Größe ab); Gray (die Kette hat es nicht); Skalierung im WASM-Modul (nicht angebunden);
andere ffmpeg-Versionen als 8.1.2; Quellen über 8192 Pixel; andere Zweischritt-Fälle als die gemessenen (Schwelle 256 nach dem Kürzen ist an drei
Zielbreiten und zwei Quellformaten gemessen).

## 3a. Unterstützte Container: MXF OP1a (`mxf.rs`)

Stand: Demuxer fertig und gegen `ffprobe` geprüft. Die MPEG-2-Dekodierung (Abschnitt 9) ist
über `demux::open` angebunden (`mpeg2::track_from_mxf`); alle Container laufen über denselben Pfad.

**Schnittstelle** (`oxiframe_video::mxf`):
- `probe(src) -> Result<bool>`: `true`, wenn die Quelle (nach einem Run-in von höchstens 65535 Bytes) mit dem Header
  Partition Pack `06 0e 2b 34 02 05 01 01 0d 01 02 01 01 02` beginnt.
- `open(src) -> Result<MxfTrack>`: Videoparameter und Pakettabelle. Gelesen wird nur über `read_at`/`len`.
- `MxfTrack`: `edit_rate` (25/1), `time_base` (1/25), `frame_rate`, `width`, `height` (bei getrennten Halbbildern verdoppelt wie
  ffmpeg), `stored_height`, `frame_layout`, `field_dominance`, `aspect_ratio`, `picture_coding` (Label), `coding_equations`
  und `matrix` (BT.601 = 6, BT.709 = 1, SMPTE 240M = 7, falls angegeben), `run_in`, `first_dts`, `low_delay`, `packets`.
- `MxfPacket`: `klv_offset` (ffprobe `pos`), `offset` und `size` der Nutzdaten (eine MPEG-2-Bildfolge je Paket), `pts` und `dts`
  in Einheiten von `time_base`, `index_flags`, `flags` (`demux::KEY` bei intra-kodierten Bildern: Index-Flags ohne Bits `0x30`).
  `MxfTrack::samples()` gibt dieselben Pakete als `demux::Sample` (Offset, Größe, PTS, Keyframe) zurück.
- Fehler wie in den anderen Demuxern: `unsupported:<grund>` und `invalid:mxf: ...` (kaputte Struktur).

**Was gelesen wird:** Header Partition Pack, alle Partitionen (RIP am Dateiende, sonst `FooterPartition` plus
`PreviousPartition`-Kette, sonst vorwärts durch alle KLVs), je Partition nur die KLV-Köpfe bis zum ersten Essence-Element
(Header-Metadaten, Index-Segmente, Füll-/Dark-KLVs), die Header-Metadaten der vollständigsten Partition, die Index-Segmente der
IndexSID des Videotracks aus allen Partitionen (auch nur im Footer), danach je Edit Unit den KLV-Kopf des Bildelements.
Audio (PCM, AES3), System Items, Daten und Fill werden nie gelesen. `xd120.mxf` (900 MB, 3000 Bilder): 3338 `read_at`, 204 KB.
Zeiten: PTS und DTS wie ffmpegs `mxfdec` aus den Temporal Offsets (`mxf_compute_ptses_fake_index`), dazu die DTS-Umrechnung
von libavformat bei Strömen ohne Umordnung (siehe `docs/plan-weitere-formate.md`, Etappe 1a).

**Abgelehnt** (`unsupported:`): `mxf_op_atom`, `mxf_op` (alles außer OP1a), `mxf_clip_wrapped`, `mxf_wrapping`, `mxf_codec`
(D-10/IMX, andere Container-Labels, andere Bildcodecs als MPEG-2), `mxf_encrypted`, `mxf_no_index` (keine Index Table für
den Videotrack), `mxf_no_temporal_offsets` (CBR-Index ohne Entry-Array), `mxf_no_video`, `mxf_index_start`, `mxf_index_rate`,
`mxf_too_long` (mehr als 2 Mio. Edit Units). Mehrere Videotracks: der erste (`-map 0:v:0`), die anderen werden ignoriert.

**Grenzen:** Getestet nur mit ffmpeg-MXF und selbstgebauten Dateien; echte Sony-/Avid-Dateien fehlen (siehe Plan, Abschnitt 1.1).
Fuzz (`tests/mxf_fuzz.rs`): 0 Paniken, kein Lesepuffer über 64 MiB, jede vom Dateiinhalt bestimmte Länge wird vor dem
Anfordern von Speicher gegen die Dateilänge und feste Obergrenzen geprüft.

## 4. Bitgleichheit je Film (gegen `oxiframe hash`, `cmp` auf die JSON-Ausgabe)

| Film | Container, Größe | nativ voll | nativ skip | WASM voll | WASM skip |
|---|---|---|---|---|---|
| testdata/orig.mp4 | MP4 640×360 | gleich | gleich | gleich | gleich |
| testdata/crop.mp4 | MP4 | gleich | gleich | gleich (auch `--bytes`) | gleich |
| tears_of_steel.mov (12:14) | MOV 1280×534 | gleich | gleich | gleich | gleich |
| tears60.mov (60 s, Edit-List, 8 verworfen) | MOV | gleich | gleich | gleich | gleich |
| tears60.mkv | MKV | gleich | gleich | gleich (Fork) | gleich (Fork) |
| big_buck_bunny.mp4 | MP4 1080p | gleich | gleich | gleich (Fork, 5b) | gleich (Fork, 5b) |
| bbb30.mp4 (100 verworfen) | MP4 | gleich | gleich | – | – |
| sintel.mkv | MKV 1920×818 | gleich | gleich | gleich (Fork, 5b) | gleich (Fork, 5b) |
| elephants_dream.mov | MOV 720×405 | gleich (seit Etappe 4 und Edit-List-Korrektur; sph 1, 665 Hashes, voll, skip, 4 Teile, nativ gegen CLI) | gleich | – | –

Teile: tears60.mov nativ mit 5 Teilen (voll und skip) zusammengesetzt gleich, ebenso in WASM mit 4 Teilen (skip), 3 Teilen (voll) und 2 Teilen über `--bytes`; außerdem tears60.mkv mit 3 Teilen und orig.mp4 mit 2 Teilen. Der Aufschlag für Teile liegt unter 0,1 % Fuel, weil jeder Aufruf `moov` und die NAL-Köpfe der Keyframes liest.
Dazu kommen 76 Vergleiche in `tests/video_pipeline.rs` mit synthetischen Clips (siehe Abschnitt 7).

## 5. Messwerte

Gemessen mit wasmtime (`scripts/wasmrun`) mit Fuel, Speicherlimit 4 GiB (offen), Modul 1,14 MB.
Es liefen andere Prozesse parallel (Last 2–4); die Wanduhr ist deshalb etwa ±15 % unsicher, Fuel ist exakt.

| Lauf | Wanduhr | CPU | Fuel | Spitzenspeicher |
|---|---|---|---|---|
| CLI (ffmpeg, mehrere Threads) tears_of_steel 12:14 | 35 s | 121 s | – | – |
| nativ voll, tears60 | 18,8 s | 18,4 s | – | 37 MB RSS |
| nativ skip, tears60 | 9,1 s | 8,9 s | – | 29 MB RSS |
| WASM voll, tears60 | 56,7 s | 56,6 s | 6,08·10¹¹ | 35,8 MiB |
| WASM skip, tears60 | 24,0 s | 23,9 s | 2,43·10¹¹ | 29,1 MiB |
| nativ voll, tears_of_steel 12:14 | 208 s | – | – | 39 MB RSS |
| nativ skip, tears_of_steel 12:14 | 135 s | 132 s | – | 38 MB RSS |
| WASM voll, tears_of_steel 12:14 | 635 s | 634 s | 7,02·10¹² | 35,6 MiB |
| WASM skip, tears_of_steel 12:14 | 337 s | 336 s | 3,53·10¹² | 35,4 MiB |
| nativ voll / skip, sintel 14:48 1920×818 | 569 s / 343 s | | – | 98 MB RSS |
| nativ voll / skip, big_buck_bunny 1920×1080 | 356 s / 234 s | | – | 115 MB RSS |

Der Überspring-Modus dekodiert bei tears60 562 von 1449 Paketen und spart in WASM 60 % Fuel.
Beim 12-min-Film (8788 von 17620 Paketen dekodiert) spart er 50 % Fuel.

**Hochrechnung auf einen 2-h-Film** (linear aus tears_of_steel mit 734 s, also Faktor 9,8, bei 1280×534; der Speicher bleibt konstant bei etwa 36 MiB): Im Voll-Modus sind es 6,9·10¹³ Fuel und etwa 1 h 44 min in WASM. Im Überspring-Modus sind es 3,5·10¹³ Fuel und etwa 55 min (nativ 22 min). Bei 1080p kommt grob ein Faktor 1,5 bis 2,5 hinzu (Pixelzahl; nativ Sintel 1920×818: 0,64 s je Filmsekunde im Voll-Modus). In 32 Teilen trägt ein Aufruf etwa 1,1·10¹² Fuel (Überspring-Modus, 720p).


## 5a. Mit SIMD-Fork

`oxiframe-video` nutzt nicht mehr das Crate aus crates.io, sondern die Kopie unter `third_party/rust_h264`:
`rust_h264` 0.6.1 plus SIMD-Patch (`patches/rust_h264-simd.patch`, WASM-simd128-Kerne für Bewegungskompensation,
Gewichtung und Deblocking, Studie: [studie-rust-decoder-wasm-simd.md](studie-rust-decoder-wasm-simd.md)). Herkunft und
Lizenz (`MIT OR Apache-2.0`): `third_party/rust_h264/ORIGIN.md` und `patches/PROVENANCE.md`. Die Features sind dieselben
(`std`, `dev-internals`). Der Ordner ist Workspace-Mitglied (Pfad-Abhängigkeit), seine Tests und Clippy-Lints sind in seiner `Cargo.toml` abgeschaltet (siehe ORIGIN.md), `cargo clippy --workspace` prüft ihn also nicht.
simd128 ist im WASM-Build über `.cargo/config.toml` an (wie beim Kern); ohne simd128 bleibt der Scalar-Pfad.

**Bitgleichheit (geprüft, Fork-Build, WASM in wasmtime gegen die Referenzlisten von `oxiframe hash`, `--ref`):**
orig.mp4, crop.mp4, tears60.mov, tears60.mkv, bbb30.mp4 (je voll und skip), tears60.mov mit 4 Teilen (skip) und über
`--bytes` (voll), tears_of_steel.mov 12:14 (voll und skip): alles BITGLEICH. Dazu grün: `tests/video_pipeline.rs`,
`cargo test -p oxiframe-video -p oxiframe-video-wasm`. Nativ (x86, der Patch ändert auch `simd/x86.rs`): `oxiframe-video` voll und skip auf big_buck_bunny.mp4, sintel.mkv und tears_of_steel.mov (6 Läufe) Byte für Byte gleich den Referenzlisten (`cmp`; Wanduhr wegen Fremdlast nicht verwertbar). WASM für sintel.mkv und big_buck_bunny.mp4 in voller Länge: siehe 5b.

**Messwerte** (wasmtime 50.0.2, Fuel exakt; Wanduhr und CPU mit Fremdlast 3–8 auf der Maschine, also unsicher;
CPU-Zeit ist die bessere Größe). Vorher = Zahlen aus Abschnitt 5 (Crate 0.6.1 ohne Patch):

| Lauf | Fuel vorher | Fuel Fork | Faktor Fuel | Zeit vorher (Wand) | Zeit Fork (Wand / CPU) | Speicher Fork |
|---|---|---|---|---|---|---|
| tears60.mov voll | 6,08·10¹¹ | 2,23·10¹¹ | 0,37 | 56,7 s | 28,0 s / 27,9 s | 35,8 MiB |
| tears60.mov skip | 2,43·10¹¹ | 1,14·10¹¹ | 0,47 | 24,0 s | 16,5 s / 13,2 s | 28,4 MiB |
| tears_of_steel 12:14 voll | 7,02·10¹² | 2,56·10¹² | 0,36 | 635 s | 366 s / 301 s | 35,7 MiB |
| tears_of_steel 12:14 skip | 3,53·10¹² | 1,56·10¹² | 0,44 | 337 s | 291 s / 193 s | 35,5 MiB |

Der Fuel sinkt auf 0,36 bis 0,47 (2,1- bis 2,8-mal weniger). Die Zeit sinkt weniger als der Fuel (voll CPU 634 s -> 301 s,
also 2,1-mal; skip 336 s -> 193 s, 1,7-mal), weil SIMD-Befehle je Fuel-Einheit mehr Zeit brauchen. Weitere Fork-Läufe:
bbb30.mp4 (1080p, 30 s) voll 2,36·10¹¹ Fuel, 25,5 s, 108 MiB; skip 1,38·10¹¹, 15,4 s, 110 MiB. Mit 4 Teilen
(tears60.mov, skip) ist der größte Aufruf 3,0·10¹⁰ Fuel (Summe 1,14·10¹¹).

**Hochrechnung 2 h bei 720p (Rechnung, nicht gemessen).** Annahmen: linear in der Filmlänge (7200 s gegenüber 734 s
gemessen, Faktor 9,8), Fuel und Speicher wachsen mit der Pixelzahl (1280×720 gegenüber 1280×534: Faktor 1,35); als Streubereich
Faktor 1,0 bis 1,5, weil bbb30 (1080p, 3,0-mal so viele Pixel wie tears) je Filmsekunde nur 2,2-mal so viel Fuel braucht
wie tears, der Inhalt (Bewegung, Bitrate) aber nicht aus 12 Minuten Animationsfilm auf einen Spielfilm übertragbar ist.

| Größe | Voll | Skip |
|---|---|---|
| Fuel (Mitte, Faktor 1,35) | 3,4·10¹³ | 2,1·10¹³ |
| Fuel (Streubereich) | 2,5·10¹³ bis 3,8·10¹³ | 1,5·10¹³ bis 2,3·10¹³ |
| CPU-Zeit in wasmtime (8,5·10⁹ bzw. 8,1·10⁹ Fuel/s, gemessen bei Last) | etwa 67 min (49 bis 75 min) | etwa 43 min (31 bis 47 min) |
| Fuel je Aufruf bei 32 Teilen (Mitte) | 1,1·10¹² | 6,5·10¹¹ |
| Speicher | etwa 48 MiB (40 bis 55 MiB), unabhängig von der Länge | wie Voll |

Gegenüber der alten Hochrechnung (Voll 6,9·10¹³ Fuel, 1 h 44 min bei 534 Zeilen) ist das rund die Hälfte an Fuel und
etwa 2/5 weniger Zeit, trotz 720p statt 534 Zeilen. Unsicher bleiben die Last (Wanduhr), andere CPUs und der Inhalt.
## 5b. Volle Läufe 1080p

Gemessen mit wasmtime 50.0.2 (`scripts/wasmrun`), Fork-Modul (Abschnitt 5a), Speichergrenze des Moduls **256 MiB** (`--mem 256`, die Grenze wurde nie erreicht), Fuel exakt gezählt, je ein Aufruf über die ganze Datei (`read_at`). Die Referenz ist die JSON-Liste der CLI (`oxiframe hash`, `vref`); der Vergleich ist ein Textvergleich der ganzen Liste (Frame, Sekunde, Qualität, Hash, Lauf). Die Maschine hatte Fremdlast (Load Average 2,6 bis 8,3 zu Beginn und Ende der Läufe), die Wanduhr ist deshalb unsicher; CPU-Zeit und Fuel sind die brauchbaren Größen. Die CPU-Zeit zählt nur den Lauf, nicht das Übersetzen des Moduls (2 bis 40 s je nach Last).

| Film | Modus | Frames | Fuel | Wand | CPU | Fuel je CPU-s | Modul-Speicher (Spitze) | Prozess-RSS (Spitze) | Ergebnis |
|---|---|---|---|---|---|---|---|---|---|
| sintel.mkv 1920×818, 14:48 | voll | 888 | 6,99·10¹² | 1023 s | 789 s | 8,9·10⁹ | 93,9 MiB | 141 MiB | BITGLEICH |
| sintel.mkv | skip | 888 | 4,18·10¹² | 645 s | 470 s | 8,9·10⁹ | 93,9 MiB | 142 MiB | BITGLEICH |
| big_buck_bunny.mp4 1920×1080, 10:35 | voll | 635 | 4,65·10¹² | 541 s | 494 s | 9,4·10⁹ | 116,2 MiB | 158 MiB | BITGLEICH |
| big_buck_bunny.mp4 | skip | 635 | 2,79·10¹² | 299 s | 298 s | 9,4·10⁹ | 114,1 MiB | 163 MiB | BITGLEICH |

Der Prozess-RSS (`VmHWM`) enthält Wasmtime, das übersetzte Modul und die Instanz; er liegt etwa 45 MiB über dem Modul-Speicher. Der Überspring-Modus spart bei sintel 40 % und bei bbb 40 % Fuel (bei 720p, tears_of_steel, 39 %).

**Fuel je Filmsekunde und Megapixel (aus den Messungen):** tears_of_steel (0,68 Mpx) voll 5,1·10⁹, skip 3,1·10⁹; sintel (1,57 Mpx) voll 5,0·10⁹, skip 3,0·10⁹; bbb (2,07 Mpx) voll 3,5·10⁹, skip 2,1·10⁹. Fuel wächst also bei tears und sintel genau mit der Pixelzahl, bei bbb schwächer (die Ursache ist nicht untersucht, vermutlich der Inhalt).

**Hochrechnung 2 h bei 1080p / 2,35:1 (Rechnung, nicht gemessen).** 1920×818 wie sintel; 7200 s Film. Mitte: sintel je Filmsekunde (voll 7,87·10⁹, skip 4,71·10⁹ Fuel) mal 7200. Untere Grenze: Fuel je Megapixel von bbb auf 1,57 Mpx. Obere Grenze: Mitte plus 20 % für anderen Inhalt (Annahme, nicht belegt). CPU-Zeit mit 8,9·10⁹ (Mitte, obere) bzw. 9,4·10⁹ Fuel/s (untere), gemessen unter Last.

| Größe | Voll | Skip |
|---|---|---|
| Fuel Mitte | 5,7·10¹³ | 3,4·10¹³ |
| Fuel Streubereich | 4,0·10¹³ bis 6,8·10¹³ | 2,4·10¹³ bis 4,1·10¹³ |
| CPU-Zeit Mitte | etwa 107 min | etwa 64 min |
| CPU-Zeit Streubereich | 71 bis 127 min | 42 bis 76 min |
| Speicher (Modul) | 94 bis 116 MiB, unabhängig von der Länge | wie Voll |

Vergleich mit den älteren Rechnungen: Abschnitt 5 (vor dem Fork, 1280×534) kam bei Voll auf 6,9·10¹³ Fuel und 1 h 44 min, mit „Faktor 1,5 bis 2,5“ für 1080p also etwa 1,0 bis 1,7·10¹⁴ Fuel; die neue Rechnung ist daran gemessen etwa 2- bis 3-mal kleiner. Die Rechnung in 5a (720p, Voll 3,4·10¹³, Skip 2,1·10¹³) lässt sich mit dem Pixelverhältnis 1,70 (1,57 Mpx gegen 0,92 Mpx) auf 5,8·10¹³ bzw. 3,6·10¹³ umrechnen; das passt zu den gemessenen sintel-Werten (5,7·10¹³ bzw. 3,4·10¹³). Der Speicher von 100 MiB in Abschnitt 8 ist bestätigt (94 bis 116 MiB).

## 5c. Parallele Teile

`scripts/wasmrun` hat die Option `--threads N`: die K Teile (`--parts K`, Grenzen an IDR-Paketen im Modul) werden von N Threads aus einer Warteschlange gezogen (aufsteigende Teilnummer). Jeder Teil hat eigene Store und Instanz, die Datei wird gemeinsam und nur lesend über `read_at` (`pread`, ein `Arc<File>`) genutzt, das übersetzte Modul ist gemeinsam. Die Teillisten werden nach Teilnummer zusammengesetzt und als ganzer Text mit der CLI-Referenz verglichen (Frame-Zeiten und Hashes). Gemessen im Überspring-Modus mit K = 16, Speichergrenze 256 MiB je Instanz. **Alle 8 Läufe waren BITGLEICH** (tears_of_steel 735 Frames, bbb 635 Frames), ebenso der einteilige Lauf. Zusätzlich tears60.mov mit 4 Teilen auf 2 Threads (Vorversuch, 61 Frames).

Die Last auf der Maschine schwankte stark (Load 2,6 bis 8,6). Deshalb sind die Wandzeiten bei N = 1 verzerrt (tears: 494 s im ersten, 298 s im zweiten Lauf bei 186 CPU-s). Der Speedup ist darum gegen die **CPU-Zeit-Summe** gerechnet (das ist die Wandzeit, die ein einzelner Thread ohne Fremdlast bräuchte, Obergrenze der Aussage); in Klammern gegen die tatsächlich gemessene Wandzeit bei N = 1 (zweiter Lauf), die durch Last zu hoch ist.

tears_of_steel.mov 12:14 (1280×534), skip, 16 Teile:

| N | Wand | Summe CPU | Speedup (CPU-Basis 187 s) | Effizienz | RSS Prozess | Fuel gesamt |
|---|---|---|---|---|---|---|
| 1 | 298 s (erster Lauf 494 s, Last) | 186 s | 1,0 (Wand-Basis 1,0) | – | 85 MiB | 1,562·10¹² |
| 2 | 94,7 s | 185 s | 1,97 (3,1) | 99 % | 118 MiB | 1,562·10¹² |
| 4 | 54,0 s | 189 s | 3,46 (5,5) | 87 % | 178 MiB | 1,562·10¹² |

big_buck_bunny.mp4 (1920×1080), skip, 16 Teile:

| N | Wand | Summe CPU | Speedup (CPU-Basis 297 s) | Effizienz | RSS Prozess | Fuel gesamt |
|---|---|---|---|---|---|---|
| 1 | 378 s (erster Lauf 499 s, Last) | 297 s (erster Lauf 309 s) | 1,0 (Wand-Basis 1,0) | – | 162 MiB | 2,793·10¹² |
| 2 | 162,7 s | 307 s | 1,83 (2,3) | 91 % | 271 MiB | 2,793·10¹² |
| 4 | 95,8 s | 307 s | 3,10 (3,9) | 78 % | 490 MiB | 2,793·10¹² |

N = 6 wurde nicht gemessen (Fremdlast, Kerne gehören zum Teil anderen Projekten; höchstens 4 Threads).

Fuel je Teil (größter Einzelaufruf = Grenze für das Fuel-Budget): tears 1,34·10¹¹ (Teil 10; Mittel 9,8·10¹⁰, kleinster 8,1·10¹⁰), bbb 3,60·10¹¹ (Teil 15; Mittel 1,75·10¹¹, kleinster 9,3·10¹⁰). Zum Vergleich der einteilige Aufruf: 1,56·10¹² bzw. 2,79·10¹². Speicher je Instanz (Modul): 36,9 MiB (tears), 117,9 MiB (bbb). Der Aufschlag durch Teile ist beim Fuel unter 0,1 % (tears 1,5629 gegen 1,5621·10¹²; bbb 2,7920 gegen 2,7926·10¹²), die Zahl der `read_at`-Aufrufe steigt aber auf das 1,9- bzw. 1,1-Fache und die gelesenen Bytes um 2,6 % bzw. 1,5 %.

**Hochrechnung 2 h bei 720p auf 1, 4, 8, 16 Kerne (Rechnung).** Basis: tears_of_steel skip hat 0,25 CPU-Sekunden je Filmsekunde (187 s auf 735 s); mal Faktor 1,35 (Pixel 1280×720 zu 1280×534) mal 7200 s ergibt 41 min CPU-Summe (Streubereich 31 bis 46 min mit Faktor 1,0 bis 1,5, wie in 5a). Wandzeit = Summe / (N · Effizienz). Effizienz: N = 4 aus der tears-Messung (87 %); bei N = 8 und 16 **angenommen** (80 % und 70 %, nicht gemessen). Mit 32 Teilen ist der größte Teil etwa 6,6·10¹¹ Fuel mal 1,4 (Ungleichheit tears) bis 2,1 (bbb), also 1,0 bis 1,4·10¹² Fuel, etwa 2 bis 3 min: das ist die untere Schranke der Wandzeit.

| Kerne | Effizienz | Wandzeit Mitte | Streubereich |
|---|---|---|---|
| 1 | 100 % | 41 min | 31 bis 46 min |
| 4 | 87 % (gemessen bei tears 12 min) | 11,8 min | 9 bis 13 min |
| 8 | 80 % (Annahme) | 6,4 min | 5 bis 7 min |
| 16 | 70 % (Annahme) | 3,7 min | 3 bis 4,1 min, nicht unter etwa 2 bis 3 min wegen des größten Teils |

**Grenzen.**
- **Ungleiche Teile:** Die Teile haben ungleich viel Arbeit (größter Teil bei bbb 2,1-mal, bei tears 1,4-mal so groß wie der Durchschnitt). Mit K = 16 und N = 4 kostet das schon etwa 13 bis 22 % Effizienz (bbb 78 %, tears 87 %). Mehr Teile als Kerne (K ≥ 4·N) und eine Warteschlange helfen; die Teilgröße ist durch IDR-Abstände nach unten begrenzt, und ein Film mit wenigen IDR lässt sich nicht aufteilen.
- **Dateilesen:** Jeder Aufruf liest `moov` und die Köpfe der Keyframes neu. Die Datei wird dabei mit `pread` geteilt; bei 4 Threads war das kein Engpass (Seitencache, 238 bis 365 MB je Lauf). Kalter Plattencache und langsame Platte wurden nicht geprüft.
- **Speicher je Instanz:** 37 MiB (720p, tears), 118 MiB (1080p, bbb); der Prozess-RSS wuchs bei bbb mit etwa 110 MiB je zusätzlichem Thread (490 MiB bei 4), bei tears mit etwa 31 MiB. Bei 16 Kernen und 1080p sind das rechnerisch etwa 1,9 GiB (Rechnung, nicht gemessen); die Speicherlimits je Instanz und für den Prozess müssen dazu passen.
- **Fremdlast und Takt:** Alle Wandzeiten sind unter Fremdlast gemessen; bei mehr Threads als freien Kernen sinkt die Effizienz, ebenso bei SMT-Kernen.
- **Nicht gemessen:** N > 4, kalte Platte, andere CPUs, Filme mit anderem Inhalt, K ≠ 16.

## 6. Grenzen und Risiken

- **Tempo** (Zahlen dieses Absatzes: Stand vor dem Fork, Abschnitt 5; mit SIMD-Fork siehe 5a): `rust_h264` ohne Patch ist skalar. Nativ ist es etwa 6-mal langsamer als ffmpeg mit Threads, in WASM
  noch einmal etwa 3-mal langsamer. Für ganze Filme in einem Aufruf ist das zu langsam; der Ausweg sind
  Teile (Päckchen) und der Überspring-Modus.
- **Speicherleck ohne `std`**: Ohne Feature `std` hat `rust_h264` 0.6.1 kein `Drop` für das no_std-`OnceLock`
  (once.rs). Die Bewegungsdaten jedes Bilds bleiben dann liegen; in WASM wuchs der Speicher auf 138 MiB
  statt 13,7 MiB (orig.mp4). Deshalb ist `std` immer an. Das sollte upstream gemeldet werden.
- **Strenge**: Jeder Decoderfehler bricht ab (`decode:`), ffmpeg würde dagegen verdecken. Bei kaputten Dateien gibt es
  also einen Fehler statt Hashes. Die frühere ffmpeg-CLI lieferte dann trotzdem eine Liste (die heutige CLI bricht wie die Kette mit einem Fehler ab).
- **Heuristiken aus ffprobe** (`r_frame_rate`, `avg > 2·r`) sind für die häufigen Fälle nachgebaut. Ausgefallene
  stts-Muster (mehrere Einträge) nutzen nur `avg_frame_rate`.
- **Farbe**: Matrix 2 (unbekannt) ohne Container-Angabe gilt als BT.601, wie swscale. Andere Werte sind `unsupported`.
- **Überspring-Modus**: setzt streng steigende Container-PTS voraus (wird geprüft); bei Strömen, in denen ein
  nicht gewähltes Nicht-Referenzbild doch gebraucht würde, liefe die Prüfung „gewählte Bilder ausgegeben“ in einen
  `decode:`-Fehler statt in falsche Hashes.
- **Teile**: Grenzen nur an IDR. Ein Film mit nur einem IDR (Open GOP überall) ergibt einen Teil, der alles trägt.

## 7. Tests und Reproduktion

```sh
export CARGO_TARGET_DIR=/work/ahornblatt-target
cargo test --release -p oxiframe --test video_pipeline   # 76 Vergleiche gegen die ffmpeg-Referenz `oxiframe-ffmpeg-ref` (braucht ffmpeg als Referenzwerkzeug)
cargo test --release -p oxiframe-video -p oxiframe-video-wasm   # Einheiten, abgeschnittene/verstümmelte Dateien, Ablehnung von Beschnitt/SEI-Drehung (tests/reject.rs)
VIDEO_FUZZ=2000 cargo test --release -p oxiframe-video --test robust mutated   # mehr verstümmelte Kopien
cargo test --release -p oxiframe-video --test mxf_synth --test mxf_ffmpeg --test mxf_fuzz   # MXF-Demuxer; MXF_FUZZ=3000 für mehr Kopien
OXIFRAME_MXF_CLIPS=/work/study/formats/clips cargo test --release -p oxiframe-video --test mxf_ffmpeg big_clips -- --nocapture   # alle *.mxf gegen ffprobe
cargo build --release -p oxiframe-video-wasm --target wasm32-unknown-unknown
oxiframe-video [--seconds-per-hash S] [--skip] [--part k/K] [--index film.idx] [--stats] film.mp4    # nativ, eine Zeile JSON
oxiframe-video index film.vob > film.idx    # gespeicherter Index für PS/TS (Abschnitt 10.3)
cargo test --release -p oxiframe-video --test mpeg_ps_ts_index    # Index: Gleichheit, Manipulationen, Fuzz (VIDEO_FUZZ=n)
# WASM in wasmtime mit Fuel, Vergleich mit einer Referenz (die CLI `oxiframe hash` liefert dieselbe Liste; `oxiframe-ffmpeg-ref hash` ebenso):
oxiframe hash film.mov > ref.json
(cd scripts/wasmrun && cargo build --release)
wasmrun oxiframe_video_wasm.wasm video film.mov --mode skip [--parts 8] --ref ref.json
```

Die Clips für die Tests erzeugt ffmpeg zur Laufzeit; ohne ffmpeg werden die Tests übersprungen.
Synthetisch geprüft werden: B-Frames und B-Pyramide, mehrere Slices, Open GOP, Edit-Lists (MP4/MKV),
NTSC 30000/1001, VFR mit Zeitbasis 1/12800, Full Range, BT.709/BT.2020/SMPTE 240M, Container-Beschnitt
(160×90, 176×142), Teile (3 je Clip), die JSON-Schnittstelle, ungerade Größe und gleiche PTS.
`tests/robust.rs` prüft 64 Schnitte je Datei, 200 verstümmelte Kopien je Container und Modus
(0 Paniken) und benannte Fehler für 4:2:2, 4:4:4, Grau, 10 bit, Interlaced, MPEG-4, YCgCo, Drehung und Audio.
`tests/mpeg2_robust.rs`: 200 verstümmelte Kopien je Strom (3 Ströme 4:2:2/4:2:0/nur I) durch Pipeline (voll, skip, Teil) und Decoder allein,
plus riesige Bildgröße im Sequenzkopf; `VIDEO_FUZZ=1500` lief mit 13 500 Pipeline-Läufen und 208 562 Decoder-Bildern ohne Panik, langsamster Lauf 0,02 s.
`tests/yuv422.rs` (RGB-Wandlung gegen ffmpeg) und `tests/video_mpeg2.rs` im Wurzelcrate (Ende-zu-Ende gegen die ffmpeg-Referenz).

## 8. Für ahornblatt nötig

- Die beiden Importe `host.read_at`/`host.len` an eine vom Nutzer gewählte Datei binden: nur lesen, Grenzen prüfen
  wie in `scripts/wasmrun/src/video.rs`.
- Fuel-Budget je Aufruf auf das Päckchen abstimmen, also `parts` so wählen, dass ein Teil unter dem Limit bleibt
  (bei 1280×534 etwa 4·10⁹ Fuel je Sekunde Film im Überspring-Modus), und die Teile nacheinander aufrufen.
- MPEG-PS/TS über 256 MiB: einmal `{"op":"index"}`, den Index speichern und jedem `hash_video` als `"index"` mitgeben (Abschnitt 10.3).
- Speicherlimit mindestens 64 MiB (1280×534: 36 MiB; 1080p schätzungsweise 100 MiB).

## 9. MPEG-2 und XDCAM HD422 (Etappe 1b)

Stand: MPEG-2-Video (4:2:2 Profile bis High Level, also XDCAM HD422 mit 1920×1080 25i bei 50 Mbit/s, und Main Profile
4:2:0) wird dekodiert und gehasht, bitgleich zu `oxiframe hash`. Container: MXF OP1a (Abschnitt 3a). `demux::open` erkennt MXF (`mxf::probe`) wie MP4 und Matroska. Roher
Elementarstrom (nur Tests und Messungen, keine Container-Erkennung): `{"format":"mpeg2es"}` im Aufruf von `hash_video`
(`mpeg2::track_from_source`).

**Aufbau**
- `third_party/filmcraft-mpeg2v`: vendort (0.9.0, MIT/Apache), eigenes Review und Änderungen in dessen `ORIGIN.md`. Wichtigste
  Änderung: `idct_ff.rs`, ein Nachbau von ffmpegs `ff_simple_idct_*_int16_8bit`. `ff_idctdsp_init` wählt sie bei 8 Bit und
  `idct_algo` auto; MPEG-2 schreibt keine exakte IDCT vor. Mit der f32-IDCT des Crates waren 12,7 Mio. von 1,04 Mrd. Bytes anders.
- `decoder.rs`: Trait `PacketDecoder` (Paket rein, Bilder mit Etikett raus, `may_skip`, `part_range`) und der H.264-Decoder
  (Verhalten unverändert: alle Vergleiche von Abschnitt 4 und `tests/video_pipeline.rs` weiter gleich). `mpeg2.rs`: der
  MPEG-2-Decoder und die Pakettabellen für Elementarströme. `pipeline.rs` kennt nur noch Pakete und `Decoded`-Bilder;
  `Track::codec` (`demux::Codec`) wählt den Codec.
- `yuv.rs`: `convert_422`/`convert_planar`. `swscale` nimmt bei `yuv422p → rgb24` und gerader Höhe den Sonderkonverter
  `yuv422p_rgb24_c`: dieselben Tabellen, jede Luma-Zeile nutzt ihre eigene Chroma-Zeile. Gemessen gegen `ffmpeg -cpuflags 0`
  (`tests/yuv422.rs`): 6 Matrizen × begrenzt/voll, 4:2:2 und 4:2:0, Byte für Byte gleich.
- **Farbe**: `colour_description` der `sequence_display_extension` im Strom vor dem MXF-Descriptor (`CodingEquations`), fehlen
  beide, rechnet swscale mit BT.601 (auch bei HD, nachgebaut). Der Bereich ist bei MPEG-2 immer begrenzt (der Decoder von
  ffmpeg setzt `AVCOL_RANGE_MPEG` selbst). Matrixwerte außerhalb der geprüften (z. B. 0, 8, 10) sind `unsupported:color_matrix`.
- **Interlace**: Felder werden wie bei ffmpeg zu Vollbildern verwoben (Feldbilder, Frame-Bilder mit Field-DCT/-MC, Dual Prime,
  16×8); es gibt kein Deinterlacing. `interlaced` ist bei MPEG-2 kein Ablehnungsgrund. PDQ wird auf den Vollbildern mit
  Halbbild-Kämmung gerechnet, wie in der CLI.
- **Anzeigereihenfolge**: Der Decoder gibt Anker erst beim nächsten Anker aus, B-Bilder sofort (wie ffmpeg, nicht nach
  `temporal_reference`). Die Pipeline nummeriert im Voll-Modus die ausgegebenen Bilder; im Überspring-Modus gilt der Rang der
  Container-PTS (aus dem MXF-Index).
- **Führende B-Bilder (offene GOP am Stromanfang)** [gemessen, `tests/video_mpeg2.rs`, Fall `open`]: ffmpeg gibt B-Bilder, deren
  Vorwärtsreferenz fehlt, nicht aus (Strom ab dem zweiten Sequenzkopf: 138 von 140 Bildern); der Decoder verwirft sie genauso,
  außer bei `closed_gop`/`broken_link`. Der Voll-Modus ist bitgleich (Hashes und Zeiten). Der Überspring-Modus meldet dann
  `decode: 138 von 140 gewählten Bildern ausgegeben` -- **behoben in Etappe 3** (Abschnitt 10.1): die verworfenen Pakete sind jetzt `DISCARD`, Überspring-Modus und Teile sind bitgleich;
  für XDCAM-Dateien, die mit einer geschlossenen GOP beginnen, trat das ohnehin nicht auf.
- **Überspring-Modus**: Ein Paket aus nur B-Bildern ist nie Referenz. Es wird nicht dekodiert, aber seine Kopfdaten werden
  verarbeitet (`Decoder::decode_headers`: eine `quant_matrix_extension` gilt über Bilder hinweg). Dafür reichen die ersten
  1024 Bytes des Pakets (bis zum ersten Slice), der Rest wird nicht gelesen: bei `xd10` 25,9 MB von 62,6 MB gelesen.
  Entschieden wird am ersten Bildkopf der Zugriffseinheit (bei Feldpaaren sind beide Felder eines B-Bilds B). Bitgleichheit
  hat Vorrang: im Zweifel (kein Bildkopf im Anfang) wird dekodiert.
- **Teile** (`part`/`parts`): Grenzen an Keyframe-Paketen (I-Bilder, laut MXF-Index). Offene GOPs brauchen den Vorgänger: der Teil
  beginnt mit einem Vorlauf ab dem vorigen Keyframe, dessen Bilder verworfen werden (höchstens ein GOP Mehrarbeit je Teil, auch
  bei geschlossenen GOPs). Die Antworten der Teile hintereinander sind gleich der ganzen Liste.
- **Strenge**: Ein Slice-Fehler bricht ab (`decode:`), ffmpeg verdeckt ihn anders. Pakete über 16 MiB und Bilder über
  4096×2304 Punkte werden abgelehnt (Schutz vor feindlichen Kopfdaten).

**Bitgleichheit** (gegen ffmpeg 8.1.2 `-cpuflags 0` bzw. `oxiframe hash`; Clips aus `/work/study/formats/clips/`, erzeugt mit
`tools/mkxd.sh` und `tools/mkxd_var.sh`, 1920×1080 25i 4:2:2 50 Mbit/s):

| Prüfung | Ergebnis |
|---|---|
| YUV-Bilder gegen `ffmpeg -pix_fmt yuv422p` | **4500 von 4500 Bildern bitgleich**: `xd10` (250), `xd120` (3000, md5 gleich), `-g 1`, `-bf 0`, `+cgop`, `-top 0`, ohne Farbangabe (je 250) |
| Hash-Liste (JSON, Zeichen für Zeichen) gegen `oxiframe hash` auf der MXF-Datei, Pakete aus dem Elementarstrom, `sph 0` | `xd10`, `xd120` (3000 Hashes), 5 Varianten: gleich |
| dasselbe, `sph 1`: voll, Überspring-Modus, 4 Teile voll, 4 Teile skip | 6 Clips à 250 Bilder: gleich |
| `xd120`, `sph 1`, voll (aus Datei gelesen) | gleich |
| MXF-Datei Ende-zu-Ende (`oxiframe-video` auf `.mxf` mit Demuxer `mxf.rs`), `sph 1`: voll, skip, 4 Teile voll, 4 Teile skip | 6 Clips: gleich; `xd120` siehe unten |
| WASM (wasmtime, nur `host.read_at`/`host.len`) auf `xd10.mxf`: voll, skip, 4 Teile voll, 4 Teile skip, und Elementarstrom skip | BITGLEICH |
| Generator-Ströme des Crates (Feldbilder, 16×8, Dual Prime in Feld- und Frame-Bildern, 4:2:2/4:2:0, TFF/BFF, I/P/B), bild für bild gegen ffmpeg | **0 Abweichungen** (mit der f32-IDCT: bis 4) |
| Tests im Repo (`tests/video_mpeg2.rs`, aus `testsrc2` zur Laufzeit): 4:2:2 TFF/BFF, mit/ohne Farbe, nur I, ohne B, geschlossene GOP, 4:2:0, offene GOP am Anfang; voll, skip, 3 Teile | gleich |

**Tempo und Speicher** (Last auf dem Rechner 6–10, daher grobe Werte; CPU-Zeit des Prozesses):
- Nativ, ein Thread, `xd10` (250 Bilder 1080i): **10,4 ms je Bild** (2,61 s CPU, ohne PDQ); Überspring-Modus (nur Hash der Bilder 0, 25, …):
  1,24 s, 84 von 250 Paketen dekodiert. Spitzenspeicher 42 MB (Datei über `read_at`).
- `xd120` (3000 Bilder, 900 MB MXF, 750 MB Elementarstrom) über `FileSource`: **Spitzenspeicher 48 MB**, also kein Wachstum mit der Bildzahl.
- WASM `xd120.mxf` (3000 Bilder, 8 Teile, `sph 1`): voll 6,36·10¹¹ Fuel (2,1·10⁸ je Bild, größter Aufruf 8,9·10¹⁰), skip 3,15·10¹¹ (1,05·10⁸ je Bild, größter Aufruf 4,3·10¹⁰), beides BITGLEICH, linearer Speicher 52,9 MiB.
- WASM `xd10.mxf`, `sph 1`: voll **4,72·10¹⁰ Fuel (1,9·10⁸ je Bild)**, Überspring-Modus 2,28·10¹⁰ (48 %), lineares Speicher 47,8 MiB
  (RSS des Prozesses 101 MiB mit dem übersetzten Modul), Importe unverändert nur `host.len` und `host.read_at`.
  Mit 4 Teilen: größter Aufruf 1,5·10¹⁰ (voll) bzw. 7,9·10⁹ (skip), Summe 4,95·10¹⁰ bzw. 2,52·10¹⁰ (Vorlauf kostet 5 %).
- Hochrechnung 2 h (früher, durch 9a überholt: 4,35·10¹³ voll, 2,05·10¹³ skip) = 180 000 Bilder (1,9·10⁸ Fuel je Bild): **3,4·10¹³ Fuel voll**, im Überspring-Modus rund 1,6·10¹³; bei 8,5–9·10⁹
  Fuel/s sind das 63 min bzw. 30 min CPU (Schätzung, nicht in WASM über 2 h gemessen).

**Nicht geprüft**
- Echte Sony-/Avid-/Harmonic-MXF-Dateien und Ströme echter Encoder mit Feldbildern oder Dual Prime (nur die Generator-Ströme des
  Crates und `ffmpeg`-Ströme; der ffmpeg-Encoder schreibt keine Feldbilder, kein 16×8 und kein Dual Prime).
- Ströme mit Wechsel der Bildgröße, des Chroma-Formats oder der Quantisierungsmatrizen mitten im Strom (Größen-/Formatwechsel
  werden als `unsupported:format_change` abgelehnt); MPEG-1; 4:4:4; ungerade Höhe/Breite (`unsupported:odd_size`).
- WASM-Läufe über 2 Stunden (gemessen: 10 min, 9a; 2 h ist Hochrechnung).

### 9a. Langer Lauf: XDCAM-HD422-artiger MXF, 10 Minuten (`xd600.mxf`)

Quelle: `big_buck_bunny.mp4` (634,6 s), mit `tools/mkxd.sh 0 599.8` zu MXF OP1a (MPEG-2 422P@HL 1920×1080 25i TFF, 50 Mbit/s CBR, GOP 12 mit 2 B, 8× PCM): **14 995 Bilder, 4,50 GB**, Referenz `oxiframe --seconds-per-hash 1 hash` (600 Hashes). Alle Läufe **BITGLEICH** (JSON als Ganzes, Teile hintereinander). Die Datei wurde nach den Messungen gelöscht (Referenz-JSON behalten).
Rechner: 6 Kerne, 15 GiB RAM (Swap voll, 4,5 GB Datei passen nicht zusätzlich zu den Fremdprozessen in den Seitencache); fremde Last (Load 1,2 bis 8,6, auch `k3s`, `podman build`). **Wandzeiten sind daher unsicher; CPU-Zeit und Fuel sind die brauchbaren Größen.** Wasmtime, Fuel exakt, Speichergrenze 256 MiB je Instanz, Importe nur `host.len`/`host.read_at`.

| Lauf | Fuel gesamt | größter Aufruf | CPU | Wand | Spitzen-RSS | Modulspeicher | `read_at`-Aufrufe | gelesen |
|---|---|---|---|---|---|---|---|---|
| CLI-Referenz (ffmpeg, mehrere Threads, Load 2,3) | – | – | 128 s (user 118 + sys 9,5) | 34,5 s | 104 MiB | – | – | – |
| nativ `oxiframe-video`, voll | – | – | 178 s (11,9 ms je Bild) | 197 s | 48 MiB | – | – | – |
| nativ, skip (5399 von 14 995 Paketen dekodiert) | – | – | 86 s (5,7 ms je Bild) | 99 s | 48 MiB | – | – | – |
| WASM voll, einteilig (Load 1,5) | 3,620·10¹² | 3,620·10¹² | 405 s | 422 s | 100 MiB | 47,8 MiB | 30 660 | 3,75 GB |
| WASM voll, 16 Teile, 1 Thread (Load 3,5 bis 8, Platte/Cache) | 3,638·10¹² | 2,916·10¹¹ | 431 s | 1110 s | 100 MiB | 52,8 MiB | 265 875 | 3,78 GB |
| WASM voll, 16 Teile, 2 Threads (Load 4,3) | 3,638·10¹² | 2,916·10¹¹ | 412 s | 244 s | 145 MiB | 52,8 MiB | 265 875 | 3,78 GB |
| WASM voll, 16 Teile, 4 Threads (Load 3,4) | 3,638·10¹² | 2,916·10¹¹ | 418 s | 118 s | 234 MiB | 52,8 MiB | 265 875 | 3,78 GB |
| WASM skip, einteilig (Load 5,8) | 1,709·10¹² | 1,709·10¹² | 174 s | 214 s | 100 MiB | 47,8 MiB | 35 459 | 1,77 GB |
| WASM skip, 16 Teile, 1 Thread (Load 4,4) | 1,727·10¹² | 1,307·10¹¹ | 175 s | 204 s | 101 MiB | 52,8 MiB | 270 674 | 1,81 GB |
| WASM skip, 16 Teile, 2 Threads (Wiederholung, Load 7) | 1,727·10¹² | 1,307·10¹¹ | 176 s | 102 s | 145 MiB | 52,8 MiB | 270 674 | 1,81 GB |
| WASM skip, 16 Teile, 4 Threads (Wiederholung, Load 7) | 1,727·10¹² | 1,307·10¹¹ | 178 s | 57,7 s | 234 MiB | 52,8 MiB | 270 674 | 1,81 GB |

Der erste Lauf skip mit 2 und 4 Threads (Wand 209 s und 322 s, Übersetzen des Moduls 43 s) fiel in eine Phase mit Speicherdruck und viel I/O-Wartezeit und wurde wiederholt (Zeilen oben); er war ebenfalls BITGLEICH. Die 16-Teile-Läufe kosten 0,5 % (voll) bzw. 1,1 % (skip) Fuel mehr als der einteilige; die `read_at`-Aufrufe steigen auf das 8,7- bzw. 7,6-Fache (Köpfe und Index je Teil), die gelesenen Bytes um 0,9 bzw. 1,8 %.
Wert je Bild: voll 2,41·10⁸ Fuel (27,0 ms CPU), skip 1,14·10⁸ Fuel (11,6 ms CPU) (Fuel-Rate 8,9·10⁹ bzw. 9,8·10⁹ je CPU-Sekunde). Gegen die Messung an `xd120` (2,1·10⁸ bzw. 1,05·10⁸ je Bild) liegt der Film-Mittelwert um 15 % bzw. 9 % höher (anderer Inhalt: ganzer Film statt der ersten 120 s). Speedup auf CPU-Basis: voll N = 2: 1,66 (83 %), N = 4: 3,43 (86 %); skip N = 2: 1,70 (85 %), N = 4: 3,01 (75 %), unter Fremdlast.

**Hochrechnung 2 h** (180 000 Bilder, Rechnung aus den Werten je Bild; Vorgänger: 3,4·10¹³ voll, 1,6·10¹³ skip):

| | Fuel | CPU-Summe (1 Kern) | vorherige Schätzung |
|---|---|---|---|
| voll | **4,35·10¹³** (16 Teile 4,37·10¹³) | 81 min | 3,4·10¹³ (63 min) |
| skip | **2,05·10¹³** (16 Teile 2,07·10¹³) | 35 min | 1,6·10¹³ (30 min) |

Die frühere Schätzung war 22 % (voll) bzw. 28 % (skip) zu niedrig, weil sie aus einem 10-s-Clip mit 1,9·10⁸ Fuel je Bild stammt; der Film-Mittelwert ist höher. Wandzeit = CPU-Summe / (N · Effizienz), Effizienz wie 5c (N = 4: 87 %, hier gemessen 75 bis 86 %; N = 8 80 % und N = 16 70 % **angenommen**, nicht gemessen):

| Kerne | Effizienz | Wand voll | Wand skip |
|---|---|---|---|
| 1 | 100 % | 81 min | 35 min |
| 4 | 87 % | 23 min | 10,0 min |
| 8 | 80 % (Annahme) | 12,7 min | 5,4 min |
| 16 | 70 % (Annahme) | 7,2 min | 3,1 min |

Bei festem K = 16 wüchse der größte Aufruf auf das 12-Fache (voll 3,5·10¹², skip 1,6·10¹²): für 2 h sollte K mit der Länge wachsen (etwa ein Teil je 30 bis 60 s Film, also 120 bis 240 Teile; größter Aufruf wie hier 1 bis 3·10¹¹ Fuel), sonst ist der größte Teil die untere Schranke der Wandzeit (voll rund 6,5 min bei 9·10⁹ Fuel/s).

**Auffälligkeit (Datei-Ende):** Der erste Versuch mit `-t 600` (genau 15 000 Bilder) lieferte eine MXF-Datei, deren letzter Indexeintrag (14 999) einen Temporal Offset +1 hat, der hinter das Ende zeigt; `ffprobe` warnt (`index entry 14999 + TemporalOffset 1 = 15000, which is out of bounds`) und gibt dem Paket 14 997 keine PTS. Unser Demuxer lehnt die Datei mit `invalid:mxf: Temporal Offset ergibt keine PTS` ab (alle Modi, WASM und nativ), statt falsch zu hashen; ffmpeg macht weiter. Das ist kein Fehler im Hash, aber eine strengere Haltung als ffmpeg (nicht untersucht, ob die CLI für das fehlende Bild eine Zeit rät). Der Ablauf für die Messung nahm daher 599,8 s (14 995 Bilder).

## 10. Etappe 3: MPEG-2 in Matroska, Programmstrom und Transportstrom (Stand 2026-12-15)

Alle Zahlen: ffmpeg 8.1.2, Clips aus `big_buck_bunny` (4:2:0, 6 bis 12 s) und `testsrc2`, Vergleich der JSON-Ausgabe von
`oxiframe-video` (voll, `--skip`, `--part k/4` hintereinander, voll und skip) mit `oxiframe --seconds-per-hash N hash` per `cmp`.

### 10.1 Matroska `V_MPEG2` (vollständig, bitgleich)

`mkv.rs` nimmt `V_MPEG2` an (`V_MPEG1`: `unsupported:codec`). Zeiten wie bei H.264 (Block-PTS, `DefaultDuration`). `CodecPrivate`
wird nicht gebraucht (ffmpeg schreibt einen, mkvmerge meist auch; der Sequenzkopf muss im ersten Paket stehen, sonst
`invalid:MPEG-2: kein Sequenzkopf im ersten Paket`). Gemessen bitgleich (je `sph` 0 und 1, teils 0.3; voll, skip, 4 Teile voll, 4 Teile skip):

| Fall | Clips |
|---|---|
| 720×576 25p, GOP 12 mit 2 und 4 B, ohne B, nur I, geschlossene GOP | `p576`, `p576_b4`, `p576_bf0`, `p576_g1`, `p576_cgop` |
| 720×576 25i TFF und BFF (300 Bilder), 1920×1080 25i, 4:2:2 720p25i | `tff576`, `bff576`, `tff1080`, `m422` |
| 29,97 progressiv und interlaced (720×480) | `p480_2997`, `tff480_2997` |
| Seitenverhältnis 64:45 / DAR 16:9, 352×288 | `p576_dar`, `p576_odd` |
| offene GOP am Anfang (Schnitt mit `-ss … -c copy`, 2 führende B-Bilder) | `p576_open`, `tff576_open` |
| Audio vor dem Video, Untertitel, Live-Matroska, kleine Cluster, Cues, `-colorspace bt709`, `-color_range pc` | `av`, `sub_first`, `live`, `clus`, `misc`, `cs709`, `crpc` |

**Interlaced 4:2:0**: die Tabellenwandlung von swscale ist unabhängig von der Halbbildordnung (gemessen: TFF und BFF, je 300 Bilder,
alle Hashes gleich). **Container-Farbe**: Stromwert (`sequence_display_extension`) vor Containerwert vor BT.601; ein Containerbereich
`pc` ändert nichts (der MPEG-2-Decoder setzt immer begrenzt; gemessen gleich).

Abgelehnt: `container_crop` (PixelCrop), `content_encoding` (Header-Stripping mit Bytes), `container_size` (Containergröße ≠ Sequenzkopf),
`rotation` (Container-Drehung), `projection`, `no_default_duration`, `mpeg2_packet_structure` (ein Halbbild oder mehrere Bilder in einem Paket).

Änderungen im Kern (gelten auch für MXF):
- **Führende B-Bilder offener GOPs** werden vor der Rangrechnung als `DISCARD` markiert (`mpeg2::leading_drops`: dieselbe Regel wie der
  Decoder, nur aus den Kopfdaten der ersten Pakete). Damit sind Überspring-Modus und Teile bei offenem Anfang jetzt bitgleich
  (früher `decode: 138 von 140 gewählten Bildern ausgegeben`); `tests/video_mpeg2.rs` prüft das.
- **Teilgrenzen** (`part_range`) sind nur Keyframes, deren Paket mit Sequenzkopf und I-Bild beginnt (Muxer markieren auch andere).
- Pakete werden auf „genau ein Vollbild“ geprüft (`mpeg2_packet_structure`).

**Startzeit ungleich 0 (MKV, MP4; früher „bekannte Lücke“, behoben):** ffmpeg zieht die Startzeit der Datei als *ganze Ticks* von jeder PTS ab
(`ts_offset = −start_time`, über Mikrosekunden gerundet; `ffmpeg_demux.c`/`ts_fixup`), danach entsteht `seconds = (pts − Start) · tb`. Der Nachbau
rechnete `pts · tb − erste`; beides ist in Gleitkomma nicht gleich (`4.935 − 3.0 = 1.9349999999999996`, aber `1935 / 1000 = 1.935`). Die Hashes
waren nie betroffen. Gemessen mit der CLI (ffmpeg 8.1.2): 36 von 96 MKV-Clips (H.264 und MPEG-2; 24, 25, 30000/1001 Bilder/s; Startzeit 3 s, 5 s,
0,04 s, 1/3 s; `-itsoffset` und `-output_ts_offset`; B-Bilder an/aus) wichen ab, betroffen waren 30000/1001 (Startzeiten 3 s, 5 s, 1/3 s, 0,04 s) sowie `-itsoffset` 0,04 s bei 24 und 1/3 s bei 25 Bildern; Abweichung nur in der letzten Stelle (z. B. `1.9349999999999996` statt `1.935`). Bei 24 Bildern/s und ganzen Sekunden
fällt es nicht auf (die Werte sind exakt darstellbar), deshalb war die Nachstellung mit `-output_ts_offset 5`, 24 fps bitgleich. Bei MP4 (nur H.264 wird
gelesen) trat es nur mit einer Audiospur auf, die früher beginnt (die Startzeit der Datei ist das Minimum aller Spuren); 65 von 360 MP4-Clips (je Variante Voll und Überspringen). Nach dem Fix: 288 von 288 Läufen der Matrix aus MKV und H.264-MP4 ohne Audio bitgleich (MPEG-2 in MP4 bleibt `unsupported:codec`) und 680 von 720 MP4-Läufen mit und ohne Audio bitgleich, der Rest benannte Ablehnung (`pts_not_monotonic` bei 29,97 fps mit `-video_track_timescale 25`, schon vorher), dazu 96 MKV-Läufe mit früherer/späterer Audiospur (AAC, Opus) bitgleich.
Fix: `Track::time_shift` wird jetzt auch für MKV und MP4 gesetzt (`demux::start_time_shift`/`ticks_to_micros`/`micros_to_shift`):
- MKV (`mkv.rs::file_start`): Start = Minimum aus der kleinsten Video-PTS und dem ersten Block jeder Audio-/weiteren Videospur. Untertitel- und
  Datenspuren, die vor dem Rest beginnen, werden als `unsupported:start_time` abgelehnt (ffmpegs Ergebnis hängt dort von der Probe-Tiefe ab).
- MP4 (`mp4.rs::file_time_shift`): Startzeit einer Spur mit Edit-List = Summe der führenden leeren Edits (`mov_fix_index`:
  `st->start_time = empty_edits_sum_duration`, je Eintrag Film- nach Spurzeitskala gerundet), ohne Edit-List die kleinste PTS (Video) bzw. 0 (Audio);
  die Video-PTS der Pakettabelle beginnen bei 0, daher `+ leere Edits` zurück auf ffmpegs Rohzeit. Untertitel-/Zeitcode-/Datenspuren, die weniger als
  1 s vor Video/Audio beginnen, sind `unsupported:start_time`.
Nachher: alle Matrizen bitgleich (siehe `tests/video_start_time.rs`).

### 10.2 MPEG-Programmstrom (`mpegps.rs`) und Transportstrom (`mpegts.rs`, gemeinsam `pes.rs`): freigegeben im eindeutigen Fall

`demux::open` erkennt den Programmstrom am Pack-Header `00 00 01 BA` am Dateianfang und den Transportstrom an `0x47` im Abstand 188
(M2TS: 192 mit 4 Bytes Vorspann). Gelesen wird nur über `read_at`. **Der Zeitindex braucht einen Durchlauf über die ganze Datei**
(ein Bild liegt nicht zusammenhängend in der Datei, und der Rang jedes Bilds hängt von allen vorigen ab); er läuft in jedem Aufruf, auch in
jedem Teil. Deshalb werden **Dateien über 256 MiB (`pes::MAX_SCAN`) ohne Index mit `unsupported:scan_size` abgelehnt; die Meldung weist auf
den Index hin.** Gemessen in WASM (Wasmtime-Fuel): rund 22 Fuel je Byte, also 5,7·10⁹ je Aufruf bei 256 MiB (zum Vergleich: größter
Decoder-Aufruf 1,5·10¹⁰ bei 4 Teilen). Für größere Dateien (2-h-Film 4 GB, DVD-VOBs bis 1 GiB) erzeugt ahornblatt **einmal einen
gespeicherten Index** (`{"op":"index"}`, Abschnitt 10.3) und gibt ihn jedem Hash-Aufruf mit: dann gibt es weder Durchlauf noch Größengrenze.
Speicher ohne Index: eine `Extent` (40 Bytes) je PES, bei 256 MiB unter 5 MB.

Die Pakettabelle zeigt auf den **Elementarstrom** (`pes::EsMap`, `MappedSource`: PS zusammenhängende Nutzdaten je PES; TS Einsammeln der
Nutzdaten der PID ab dem ersten Paket der PES). `Track::es_map` ist `None` für alle anderen Container.

**Zeiten (Nachbau der libavformat-Logik).** ffmpeg gibt dem Bild am Bildstartcode den Zeitstempel der noch nicht vergebenen PES, die vor oder
bei ihm beginnt (`ff_fetch_timestamp`, `mpegvideo_parser`, jede PES einmal). Nachgebaut ist der eindeutige Fall (`pes::build_track`): höchstens
eine offene PES mit Zeitstempel je Bild, höchstens eine PES davor, DTS ≤ PTS, das erste Bild hat einen Zeitstempel. Bilder ohne Zeitstempel
(mehrere Bilder in einer PES, typisch DVD) bekommen die Rasterzeit `Anfang + Anzeigenummer·Bilddauer`; das ist nur zulässig, wenn **alle**
ausdrücklichen Zeitstempel auf diesem Raster liegen und die Bilddauer (Sequenzkopf) ein Vielfaches von 1/90000 s ist (25, 30000/1001, 24, 30, 50
Bilder/s; 24000/1001 und 60000/1001 nicht). Sonst `unsupported:irregular_timestamps`. Die Bildrate (`avg`/`r_frame_rate`) ist die des
Sequenzkopfs; ffmpeg schätzt sie sonst aus den Zeiten, darum das strenge Raster. Die ffmpeg-CLI zieht für PS/TS (`AVFMT_TS_DISCONT`) die
Startzeit **des gewählten Videostroms** ab (`correct_input_start_times`), nicht die der Datei: nachgebaut als `Track::time_shift` (erste PTS in
Dekodierreihenfolge, über µs gerundet). Ohne diesen Abzug stimmten die Hashes, nicht aber die Gleitkommazeiten.

Abgelehnt (`unsupported:`): `scan_size` (nur ohne Index), `pes_timestamps` (mehrere offene Zeitstempel, Zeitstempel hinter dem letzten Bild, zu weit vor dem
Bildstartcode, DTS > PTS, erstes Bild ohne Zeitstempel), `irregular_timestamps` (Raster, auch PTS-Überlauf 2^33 mitten im Strom),
`mpeg2_field_pictures` (Halbbild-Bilder: wie ffmpegs Parser Zeiten auf Halbbild-Paare verteilt, ist nicht belegt), `es_start` (Elementarstrom
beginnt nicht an einem Sequenz-/GOP-/Bildkopf), `ps_mpeg1_system`, `ps_pes_length` (PES ohne Länge im PS), `ps_scrambled`/`ts_scrambled`,
`ts_programs` (mehr als ein Programm), `ts_pmt_change` (PAT/PMT wechselt), `ts_pmt`/`ts_pat` (Tabelle über mehrere Pakete), `ts_discontinuity`
(Discontinuity-Indicator), `ts_pes_length` (PES-Länge passt nicht zur Nutzlast), `ts_pes_header`, `codec` (erster Videostrom der PMT nicht
MPEG-2, auch MPEG-1), `no_video`. `invalid:` bei verlorenem Sync, Fehlerbit im Paket, Continuity-Counter-Sprung (ffmpeg würde Pakete verwerfen)
und Müll zwischen PS-Paketen.

Gemessen bitgleich (`sph` 0, voll, skip, 4 Teile voll und skip), PS (`-f vob`/`dvd`) und TS (`-f mpegts`, M2TS): 720×576 25p mit B (2, 4, 0), nur I,
geschlossene GOP, 25i TFF/BFF, 1080p und 1080i, 4:2:2, 29,97 p und i (direkt kodiert), offener GOP-Anfang, mit Audio-/Untertitelspur, mehrere Bilder
je PES und Bilder ohne PTS (DVD-Muxer), PTS-Versatz, 4096-Byte-Pakete, CBR-Muxrate, wiederholte PAT/PMT. Richtig abgelehnt: 29,97 aus
ms-gerundeten Matroska-Zeiten (`irregular_timestamps`), MPEG-1-Systemstrom. WASM (wasmtime, nur `host.len`/`host.read_at`) auf `tff576.ts`,
`tff576.vob`, `p576_m2ts.m2ts`, voll und skip, 4 Teile: BITGLEICH (Fuel 1,0·10¹⁰ voll, 5,7·10⁹ skip bei 5 MB).

**Nicht belegt, deshalb abgelehnt oder ungeprüft:** echte DVD-VOBs und DVB-Mitschnitte (nur ffmpeg-Muxer getestet), Programmwechsel im Strom (abgelehnt),
PTS-Überlauf (ffmpegs `wrap_correction` nicht nachgebaut; mit umgeschriebenen PTS: Ablehnung; mit dem ffmpeg-Muxer ließ sich kein Überlauf erzeugen),
Halbbild-Pakete, 24000/1001 und 60000/1001, RFF/Pulldown (die Zeiten haben dann kein Raster: abgelehnt). Dateien über 256 MiB gehen nur mit Index (10.3).

Tests: `tests/video_mkv_mpeg2.rs`, `tests/video_mpeg_ps_ts.rs`; Robustheit `crates/oxiframe-video/tests/mpeg2_mkv_fuzz.rs` und `mpeg_ps_ts_fuzz.rs`
(`VIDEO_FUZZ=400`: je Datei und Modus verstümmelte Kopien, 0 Paniken, langsamster Lauf 0,03 s).

### 10.3 Gespeicherter Index für PS/TS: Dateien über 256 MiB (Stand 2026-12-16)

**Idee.** Der Zeitindex von PS/TS (Paketgrenzen, PTS/DTS, Bildtypen, Startzeit) braucht einen Durchlauf über die ganze Datei. ahornblatt lässt ihn
**einmal** erzeugen, speichert das Ergebnis und gibt es jedem Hash-Aufruf mit (voll, skip, `part k/K`, auch auf mehreren Instanzen oder Threads).
Mit Index gibt es keinen Durchlauf und keine Größengrenze (`pes::MAX_SCAN` gilt nur noch ohne Index); ein Aufruf liest nur die Bytes seiner Teile.

**Aufruf.**
- WASM: `{"op":"index"}` (Datei über `host.read_at`) → `{"ok":"<Index als Text, Base64, eine Zeile>"}`; Hash-Aufrufe mit dem Zusatzfeld
  `"index":"<derselbe Text>"` (`hash_video`, `hash_video_bytes`; nicht mit `"format":"mpeg2es"`). ABI v1 unverändert, nur eine Operation und ein Feld mehr.
- CLI: `oxiframe-video index film.vob > film.idx`, dann `oxiframe-video --seconds-per-hash 1 [--skip] [--part k/K] --index film.idx film.vob`.
- Die CLI `oxiframe` braucht keinen gespeicherten Index: sie öffnet die Datei nativ mit `demux::open_with(src, u64::MAX)` (`src/ingest.rs`),
  also ohne die 256-MiB-Grenze von `pes::MAX_SCAN`; der Index ist für das WASM-Modul gedacht (Instanz- und Fuel-Grenzen).
- `scripts/wasmrun`: `video film.vob --make-index film.idx` und `video film.vob --index film.idx [--mode skip] [--parts 16] [--threads 4] --ref ref.json`.
- MP4/MOV, Matroska und MXF: `{"op":"index"}` ist `unsupported:index_not_needed` (Abschnitt 10.4).

**Format (Version 1, binär, `index.rs`).** Little Endian, `varint` = LEB128, `zz` = Zickzack für Vorzeichen. Als Text Base64 (so gespeichert und übergeben; die Binärform ist
3/4 so groß).

```text
"OXVI" | version u16 | container u8 (1 PS, 2 TS) | 0 | Dateigröße u64 | Fingerabdruck u64 | Bildrate Zähler u32, Nenner u32
nur TS: PID u16 | Paketlänge u16 (188/192) | Vorspann u8 (0/4)
Länge des Elementarstroms | Zahl der PES | Zahl der Bilder              (varint)
je PES : Byte (Bit 0 PTS, Bit 1 DTS, Bits 2..7 Kopf-Bytes, 63 = + varint) | Δ Elementarstrom | zz(Δ Datei − Δ Elementarstrom) | [zz(Δ PTS)] | [zz(PTS − DTS)]
je Bild: Δ Anfang | Bildstartcode − Anfang | Byte (Bildtyp, GOP-Zustand, Startpunkt für Teile)
Prüfsumme u64 (FNV-1a 64 mit SplitMix-Endstufe über alles davor)
```

Der Index enthält die **Rohdaten des Durchlaufs**, keine abgeleiteten Zeiten: Offset und Kopflänge jeder Video-PES im Elementarstrom und in der Datei mit ihren
Zeitstempeln, die Bilder (Anfang der Zugriffseinheit, Bildstartcode, Typ, GOP-Zustand) und die Bildrate des Sequenzkopfs. Aus ihnen rechnet `index::open`
die Pakettabelle mit **derselben Funktion wie der Durchlauf** (`pes::track_from_scan`: Anzeigereihenfolge, Raster, Startzeit, alle Ablehnungen); die am Anfang verworfenen
B-Bilder ergeben sich daraus (`DISCARD`). Das einzige, was ein Durchlauf sonst aus den Bytes liest und der Index extra speichert, ist je Keyframe, ob das Paket
mit Sequenzkopf und I-Bild beginnt (Teilgrenze; sonst liest jeder Aufruf alle Keyframes). Bei der Erzeugung prüft `index::create` den Index gegen den
Durchlauf (gleiche Pakettabelle, gleiche `leading_drops`), sonst `unsupported:index_drops`. **Deterministisch:** gleiche Datei, gleiche Bytes (Test).

**Abweichung vom Entwurf: keine Erzeugung in Abschnitten.** Ein Aufruf reicht: gemessen 21 Fuel je Byte (2,6·10¹⁰ bei 1,2 GB, hochgerechnet 9·10¹⁰ bei 4 GB,
2·10¹¹ bei 9 GB), also weniger als ein Teil bei 16 Teilen im Voll-Modus (1,05·10¹¹ bei 16 min, 7,9·10¹¹ bei 2 h) und weniger als der größte Decoder-Aufruf früherer Messungen
(3,6·10¹¹). Speicher der Erzeugung: 8 MiB (TS) bzw. 105 MiB (PS, 593 000 PES) Modulspeicher bei 1,2 GB, etwa 186 Bytes je PES (Durchlauf, Kopie für den Index, Selbstprüfung); beim Hashen mit Index 12 MiB (TS) bzw. 39 MiB (PS), etwa 69 Bytes je PES. Würde ein Host das Fuel-Limit
darunter setzen, wäre eine Erzeugung in Abschnitten nötig (nicht gebaut). **Binär in Base64 statt JSON:** JSON mit je Bild ein Objekt wäre bei 2 h mehrfach größer; Base64
ist in JSON-Anfragen ohne Maskierung nutzbar.

**Größe.** TS: 14 Bytes je Bild (eine PES je Bild); PS: 4,3 Bytes je PES, bei 2-KiB-PES des ffmpeg-Muxers 2,2 Bytes je KiB Datei. Gemessen: 24 000 Bilder,
1,23 GB TS = **344 KB** (Text 459 KB); 1,21 GB PS (593 000 PES) = **2,57 MB** (Text 3,43 MB). Hochrechnung 2 h = 180 000 Bilder: TS **2,6 MB** (Text 3,4 MB); PS bei 4 GB
und 2-KiB-PES etwa **8,6 MB** (Text 11,5 MB); DVD-PES haben 2 KiB, andere Muxer größere PES und damit kleinere Indizes. Grenzen des Parsers: höchstens 4 000 000 PES
(`pes::MAX_PES`: etwa 8 GB bei 2-KiB-PES, darüber `unsupported:too_many_packets` bei der Erzeugung), 2 000 000 Bilder, Index höchstens 64 MiB binär.

**Fehler.**

| Fehler | Bedeutung |
|---|---|
| `invalid:index_corrupt (…)` | kein Index, Prüfsumme falsch, abgeschnitten/verlängert, Base64 ungültig, Felder unplausibel (Zähler, Offsets, Reihenfolge, Bildtyp, PTS außerhalb 33 Bit …) |
| `unsupported:index_version` | Version ≠ 1 (wird vor der Prüfsumme geprüft) |
| `invalid:index_mismatch (…)` | Index passt nicht zur Datei: Größe, Fingerabdruck, oder beim Lesen: PES-Startcode/-Länge/-Kopf/Zeitstempel, Paket nicht an einem Bildanfang, Teilgrenze kein Startpunkt |
| `unsupported:index_not_needed` | `index` für MP4/MOV, Matroska, MXF |
| `unsupported:scan_size (… mit gespeichertem Index …)` | Datei > 256 MiB ohne Index |
| sonst | alle Ablehnungen des Durchlaufs (`irregular_timestamps`, `pes_timestamps`, `mpeg2_field_pictures`, …) schon bei der Erzeugung: für abgelehnte Dateien entsteht kein Index |

**Schutz vor falschen Indizes (nicht kryptografisch; Ziel: falscher, veralteter oder beschädigter Index, kein Angreifer).**
1. Prüfsumme über den ganzen Index (FNV-1a 64: jede Änderung eines einzelnen Bytes ändert sie).
2. Dateigröße und Fingerabdruck: FNV über Größe, die ersten und letzten 64 KiB und 64 gleichmäßig verteilte 4-KiB-Blöcke (rund 384 KiB, 70 `read_at`; Kosten ≈ 10⁷ Fuel).
3. Beim Lesen jeder PES (einmal je Aufruf, nur die eigenen): PS: `00 00 01 E0..EF` an `Datei − Kopf`, `PES_packet_length` = Nutzdaten + Kopf, Kopflänge, Zeitstempel-Flags, PTS und DTS
   gleich dem Index; TS: das Paket am indizierten Offset ist ein PES-Anfang der PID mit gleichem Kopf. Jedes Paket beginnt an einem Sequenz-, GOP- oder Bildstartcode;
   die gewählten Teilgrenzen (und der Vorlauf) werden gegen die Datei als Startpunkte geprüft. Jede Abweichung ist `invalid:index_mismatch`.
4. Die Pakettabelle wird aus den Rohdaten neu gerechnet; ein geänderter PTS, Bildtyp oder GOP-Zustand verletzt das Raster (`unsupported:irregular_timestamps`/`pes_timestamps`) oder die Struktur.
5. Parser für untrusted Eingaben: Größenlimit, jede Zahl gegen die Resteingabe geprüft (Allokation höchstens `Eingabe/3` Einträge, die Zahl der Einträge zusätzlich begrenzt), keine Schleife ohne
   Fortschritt, `checked_*`-Arithmetik, kein `unwrap` auf Eingabedaten.

**Grenzen des Schutzes (ehrlich).** Eine Änderung der Datei außerhalb der Stichproben und außerhalb der gerade gelesenen Teile (gleiche Größe) erkennt der Aufruf nicht; die Hashes seiner Teile
sind dann trotzdem die der gelesenen Bytes. Was ein Teil nicht liest (Zeiten und Rang der anderen Teile), wirkt über die Pakettabelle auf seine Zeiten; dort schützen Prüfsumme und Raster, nicht
ein erneutes Lesen. Ein absichtlich gefälschter Index samt Datei (FNV ist nicht kollisionsfest) wird nicht abgewehrt.

**Prüfung.** `tests/video_mpeg_ps_ts.rs` (jeder PS/TS/M2TS-Clip, `sph` 0/1: Index erzeugen zweimal gleich, Index-Weg voll, skip und 4 Teile Zeichen für Zeichen gleich `oxiframe hash`),
`crates/oxiframe-video/tests/mpeg_ps_ts_index.rs` (Referenz = Durchlauf ohne Index, voll/skip, 0/1/4/7 Teile; Manipulationen):

| Manipulation | Ergebnis |
|---|---|
| jedes Bit des Index (ca. 3000 je Clip, Prüfsumme nicht angepasst) | `invalid:index_corrupt`, in Magic/Version `unsupported:index_version` |
| Index abgeschnitten (8 Längen), um 1 Byte verlängert, Version 2 mit gültiger Prüfsumme | `invalid:index_corrupt` bzw. `unsupported:index_version` |
| anderer Clip gleicher Art, erstes/letztes Byte der Datei, 1 Byte angehängt, PS-Index für TS und umgekehrt | `invalid:index_mismatch` |
| einzelnes Indexfeld (jedes Byte × 4 Änderungen, Prüfsumme neu gerechnet; 3 Clips × voll/skip = 32 614 Läufe) | 1 144 gleiche Hashes wie ohne Index, 7 825 `index_mismatch`, 23 645 andere benannte Fehler, **0 abweichende Hashes, 0 Paniken** |
| verstümmelte Datei mit dem Index der unverstümmelten (6 Arten: Bitflips, Nullen, Löschen, Einfügen, Kürzen, Startcode-Bytes; 900 Läufe) | 42 gleich (wie Durchlauf oder Original), 760 `index_mismatch`, 98 andere benannte Fehler, 0 abweichend; langsamster 0,03 s |
| Parser: 6000 Zufalls-/Kopf-/Zählerextrem-/Kürzungsfälle | nur `invalid:`/`unsupported:`, langsamster 2,3 ms |
| Teil 0, 3, 7 von 8 an 40-s-Clips (8 MB) | 14 bis 17 % (voll) bzw. 9 bis 10 % (skip) der Datei gelesen (eigener Teil 12,5 % + Fingerabdruck 4,6 %) |

**Messung: 1,2-GB-Dateien, 16 Minuten 720×576 25i MPEG-2, 10 Mbit/s, GOP 12 mit 2 B-Bildern (24 000 Bilder, `testsrc2` mit Rauschen, ffmpeg 8.1.2).**
`long.ts` (1 232 158 392 Bytes) und `long.vob` (1 214 613 504 Bytes, `-c copy` aus der TS), `--seconds-per-hash 1` (960 Hashes). Referenz: `oxiframe --seconds-per-hash 1 hash` (beide gleich).
Nativ (`oxiframe-video --index`, voll und skip) und WASM (wasmtime mit Fuel, 4-GiB-Speichergrenze, nur `host.len`/`host.read_at`): **alle Läufe BITGLEICH** (je Datei 12 WASM-Läufe).
Ohne Index lehnt das Modul beide Dateien sofort mit `unsupported:scan_size` ab.
Rechner: 6 Kerne, **Fremdlast** (Load 3 bis 6): Wandzeiten sind unsicher, Fuel und CPU belastbar.

Index erzeugen (ein Aufruf):

| | TS | PS |
|---|---|---|
| Fuel (je Byte) | 2,632·10¹⁰ (21,4) | 2,547·10¹⁰ (21,0) |
| CPU WASM / nativ | 4,7 s / 2,3 s | 4,7 s / 2,4 s |
| Wand WASM (Fremdlast) | 5,3 s | 5,6 s |
| Speicher Modul / Prozess-RSS WASM / RSS nativ | 8,3 MiB / 78 MiB / 9 MB | 105 MiB / 155 MiB / 78 MB |
| `read_at`-Aufrufe / gelesene Bytes | 3 740 / 1 249 147 100 (101,4 %) | 7 356 / 1 223 608 324 (100,7 %) |
| Index binär / Text | 343 977 B / 458 636 Zeichen | 2 572 011 B / 3 429 348 Zeichen |

Der WASM-Index ist Byte für Byte der des nativen Programms.

Hash mit Index in WASM, Fuel gesamt (Summe der Aufrufe), größter Aufruf, CPU (Summe), Wand, `read_at`-Aufrufe, gelesene Bytes (Summe), Modulspeicher:

| Datei | Modus | Teile × Threads | Fuel gesamt | größter Aufruf | CPU | Wand | `read_at` | gelesen | Modul |
|---|---|---|---|---|---|---|---|---|---|
| TS | skip | 1 × 1 | 5,808·10¹¹ | 5,808·10¹¹ | 54,5 s | 59,1 s | 70 773 | 591 MB | 12,4 MiB |
| TS | skip | 16 × 1 | 5,860·10¹¹ | 3,671·10¹⁰ | 54,7 s | 55,6 s | 72 408 | 602 MB | 12,4 MiB |
| TS | skip | 16 × 2 | 5,860·10¹¹ | 3,671·10¹⁰ | 55,4 s | 28,6 s | 72 408 | 602 MB | 12,4 MiB |
| TS | skip | 16 × 4 | 5,860·10¹¹ | 3,671·10¹⁰ | 57,1 s | 15,5 s | 72 408 | 602 MB | 12,4 MiB |
| TS | voll | 16 × 4 | 1,680·10¹² | 1,052·10¹¹ | 173,2 s | 46,8 s | 118 930 | 1 301 MB | 12,4 MiB |
| TS | voll | 1 × 1 | 1,675·10¹² | 1,675·10¹² | 173,1 s | 387,6 s (Last) | 117 295 | 1 290 MB | 12,4 MiB |
| PS | skip | 1 × 1 | 5,800·10¹¹ | 5,800·10¹¹ | 55,6 s | 60,2 s | 564 511 | 527 MB | 39,2 MiB |
| PS | skip | 16 × 1 | 5,903·10¹¹ | 3,697·10¹⁰ | 56,9 s | 69,6 s | 570 781 | 538 MB | 39,2 MiB |
| PS | skip | 16 × 2 | 5,903·10¹¹ | 3,697·10¹⁰ | 57,4 s | 41,4 s | 570 781 | 538 MB | 39,2 MiB |
| PS | skip | 16 × 4 | 5,903·10¹¹ | 3,697·10¹⁰ | 57,2 s | 15,7 s | 570 781 | 538 MB | 39,2 MiB |
| PS | voll | 16 × 4 | 1,684·10¹² | 1,054·10¹¹ | 170,7 s | 43,6 s | 1 216 523 | 1 217 MB | 39,7 MiB |
| PS | voll | 1 × 1 | 1,673·10¹² | 1,673·10¹² | 164,4 s | 167,1 s | 1 210 238 | 1 207 MB | 39,2 MiB |

Je Aufruf bei 16 Teilen: voll 72 bis 78 MiB gelesen (der eigene Anteil an der Datei ist 73,4 MiB), skip 32 bis 36 MiB (nur die Köpfe nicht gewählter B-Bilder, ganze Pakete der gewählten und der
Referenzbilder); die Summe über alle Teile ist 1,00 bis 1,07 × die einteilige Lesemenge (je Aufruf 384 KiB Fingerabdruck, ein Vorlauf-GOP, erstes Paket, Indexprüfung der PES-Köpfe). Ohne Index liest dagegen
**jeder** Aufruf die ganze Datei (1,2 GB × 16). Fuel-Aufschlag je zusätzlichem Aufruf (Index lesen, Prüfsumme, Pakettabelle rechnen, Fingerabdruck, Vorlauf): TS 3,5·10⁸, PS 6,8·10⁸ (< 1,2 % der skip-Arbeit je Teil).
PS-Zugriffe sind kleiner (eine PES, 2 KiB, je `read_at`); 570 000 Aufrufe je 1,2 GB.

**Hochrechnung 2 h (180 000 Bilder, Faktor 7,5 gegen 24 000; Rechnung, keine Messung).** Index erzeugen: 21 Fuel je Byte, bei 4 GB 9·10¹⁰ (9 GB bei 10 Mbit/s: 2·10¹¹), einmal, CPU etwa 15 s je 4 GB,
Modulspeicher der Erzeugung bei PS etwa 370 MiB (2 Mio. PES à 186 Bytes), bei TS unter 30 MiB. Hash mit Index (Modulspeicher PS etwa 135 MiB, 69 Bytes je PES; TS unter 30 MiB; SD, 10 Mbit/s): skip 4,4·10¹² Fuel, 7 min CPU; voll 1,26·10¹³ Fuel, 22 min CPU. Mit 64 Teilen: größter Aufruf skip etwa 7·10¹⁰, voll 2·10¹¹;
mit 16 Teilen skip 2,8·10¹¹, voll 7,9·10¹¹. Wand auf 4 Kernen: skip etwa 2 min, voll etwa 6 min (CPU-Summe / 4 · 0,9; die Effizienz 4 Threads war hier 90 bis 95 %). Index je Aufruf lesen/prüfen bei 2 h PS:
etwa 2,4·10⁹ Fuel (3,5-fache Indexgröße), Request-JSON 11,5 MB (TS 3,4 MB). Ohne Index wäre die Datei abgelehnt (`scan_size`) oder jeder Aufruf müsste 9·10¹⁰ Fuel für den Durchlauf zahlen.

**Für ahornblatt.** (1) Einmal `{"op":"index"}` je Datei (Fuel mindestens 25 Fuel je Byte der Datei, Speicher bei PS/2 h etwa 400 MiB, bei TS 64 MiB, das Instanzlimit entsprechend), Ergebnis neben der Datei speichern
(Schlüssel: Pfad + Größe + Änderungszeit; der Index prüft Größe und Fingerabdruck selbst). (2) Jedem `hash_video` das Feld `"index"` mitgeben; Anfragegröße bis 12 MB (PS, 2 h) einplanen. (3) `invalid:index_mismatch` und
`invalid:index_corrupt` heißen: Index verwerfen und neu erzeugen. (4) Bei Dateien bis 256 MiB geht es weiter ohne Index (gleiche Hashes); mit Index ist der Aufruf billiger, wenn die Datei in mehrere Teile geht.

### 10.4 MKV, MP4, MXF: kein Index nötig

Diese Container lesen keine ganze Datei: **MP4/MOV** die Sample-Tabellen (`moov`), **MXF** Header-Metadaten, Index-Tabellen und je Edit Unit höchstens 25 Bytes KLV-Kopf, **Matroska** `Info`/`Tracks` und die
Blockköpfe (die Nutzdaten werden nie gelesen; die Zeiten stehen in den Blockköpfen, nicht im Elementarstrom). Der Aufwand je Aufruf ist
proportional zur Zahl der Pakete, nicht zur Dateigröße, und gemessen klein (MXF 10 min 4,5 GB: Abschnitt 9a, MP4/MKV 12 min: 5b/5c).
Bei PS/TS dagegen liegen Bilder quer zu den Paketen (Startcodes im Elementarstrom, Zeiten in PES-Köpfen), deshalb hier der Index. `{"op":"index"}` ist für diese Container `unsupported:index_not_needed`.
Nicht gemessen: ein Matroska-Film über 2 h am Stück in WASM (Zahl der Blockkopf-Zugriffe und ihr Fuel je Aufruf); falls dort ein Aufruf zu teuer wird, wäre derselbe Index auch für Matroska denkbar (nicht gebaut).

### 10.5 Etappe 6: H.264 im Transportstrom (TS, M2TS; Stand 2026-12-17)

Modul `crates/oxiframe-video/src/h264es.rs` (Annex-B-Zugriffseinheiten, Zeiten, Bildrate), Anbindung in `mpegts.rs`, `pes.rs`, `decoder.rs` (`Codec::H264AnnexB`, Dekoder ohne `avcC`),
`index.rs` (Version 2). HEVC im TS bleibt `unsupported:codec`. Das WASM-Modul importiert weiter nur `host.len` und `host.read_at`.

**Regeln (bitgleich zu `oxiframe --seconds-per-hash N hash`):**
- Zugriffseinheiten werden wie ffmpegs `h264_parser` geschnitten (AUD, SEI, SPS, PPS beginnen eine Einheit, sonst Slice mit `first_mb_in_slice == 0`; zusätzlich Prüfung nach H.264 7.4.1.2.4). SPS und PPS stehen im Strom; ein geänderter Parametersatz mit gleicher Id ist `h264_param_change`.
- Zeiten: ffmpeg gibt die PES-Zeit der Einheit, in der die PES beginnt. Erlaubt ist nur: in jeder Einheit beginnt genau eine PES, und sie hat eine PTS (PES ohne Zeit, die nur fortsetzen, sind erlaubt). Sonst `pes_timestamps`. DTS <= PTS und streng steigend, PTS eindeutig (`pts_not_monotonic`).
- Bildrate: Die CLI nutzt bei TS nur `r_frame_rate` (ffprobe druckt den Strom zweimal, das Feld `avg_frame_rate` ist dann nicht lesbar), und die kommt aus den Zeiten, nicht aus der VUI (Clip mit VUI 30 und tatsächlich 25 Bildern: 25). Die Kette nimmt die eine Rate aus {24, 25, 30, 50, 60, 24000/1001, 30000/1001, 60000/1001}, auf deren Raster alle PTS liegen (DTS im Abstand der Bilddauer). Sonst `irregular_timestamps`. Unter 5 Bildern `no_frame_rate` (ffprobe liefert bei 2 Bildern das Doppelte).
- Startzeit wie bei MPEG-2 (`pes::start_shift`); die erste Einheit muss die kleinste PTS haben (`start_time`), sie muss ein IDR sein (`no_leading_idr`).
- Überspringen und Teile: Teilgrenzen an IDR-Einheiten (kein Dateizugriff für die Grenzen), Rangprüfung PTS gegen POC wie bei MP4 (`pts_poc_mismatch`), Teil liest nur seine Bytes (Test `a_part_reads_only_its_own_bytes`: etwa 17 % der Datei je Achtel).
- Halbbilder (PAFF, `field_pic_flag`): `h264_field_pictures`. MBAFF und `frame_mbs_only_flag = 0` mit Vollbildern laufen (bitgleich gemessen, 6 Clips, 144 Läufe).
- Index Version 2 (gleiches Layout, Byte 7 = 1, je Bild Typ 1 = IDR, 2 = sonst). Alte Version-1-Indizes (MPEG-2) bleiben gültig und werden unverändert geschrieben. Ohne Index gilt weiter die Grenze 256 MiB (`scan_size`).

**Abgelehnt, mit festem Namen (neu):** `h264_field_pictures`, `h264_param_change`, `h264_params` (SPS/PPS fehlerhaft, Slice vor dem Parametersatz), `h264_nal_type` (alles außer 1, 5, 6, 7, 8, 9, 12), `svc_mvc` (NAL 14, 15, 20), `h264_fmo`, `h264_redundant`, `h264_au_structure`, `es_start`,
`ts_video_streams` (mehr als ein Videostrom). Weiter wie bisher: `pes_timestamps`, `pts_not_monotonic`, `irregular_timestamps`, `no_frame_rate`, `start_time`, `no_leading_idr`, `pts_poc_mismatch`, `skip_field_pictures`, `pix_fmt` (4:4:4), `invalid:` bei Fehlern im Continuity Counter.
Gemessene Folge: Dateien, deren SEI vor dem AUD in der vorigen PES steht (z. B. mit `h264_metadata=display_orientation=insert` erzeugt), werden als `pes_timestamps` abgelehnt, ebenso Ströme mit mehreren Bildern in einer PES.

**Messung (ffmpeg 8.1.2 `-cpuflags 0`, je Clip S = 1, 0,5, 5, 0 und je sechs Läufe voll, skip, 4 Teile, 4 Teile skip, Index, Index mit 3 Teilen skip):**

| Menge | Läufe | bitgleich | abgelehnt | stumm abweichend |
|---|---|---|---|---|
| 90 Clips (TS und M2TS; 24, 25, 29,97, 30, 50, 60; 1080p/720p/576p/480p; B-Pyramide, offene GOP, bf0, mehrere Slices, CABAC/CAVLC, zerolatency, Audio, mehrere Tonspuren, andere PIDs, Startversatz, SPS/PPS-Wiederholung, AUD an/aus, 4:2:2, Hi10, Grau, ungerade Maße, Beschnitt) | 2 160 | 2 136 | 24 (`pix_fmt`, 4:4:4, wie bei MP4) | 0 |
| 6 Clips mit `frame_mbs_only = 0` (MBAFF, TFF/BFF, 480/576/720/1080) | 144 | 144 | 0 | 0 |
| 137 H.264-Vektoren aus `/work/study/decoders/vectors` (je zu TS umgepackt, direkt oder über MP4; 4 nicht umpackbar) | je Vektor 8 Läufe (S = 1 und 0; voll, skip, Teile skip, Index) | 25 Vektoren voll bitgleich (200 Läufe) | 112 Vektoren: 32 `h264_field_pictures`, 29 `h264_param_change`, 28 `irregular_timestamps`, 13 `pts_not_monotonic`, 4 `h264_params`, 4 `h264_nal_type`, 2 `no_frame_rate` | 0 |

Vorher lehnte die Kette alle 96 Clips und alle Vektoren mit `unsupported:codec` ab. Die Vektoren sind Konformanzströme mit SPS-Wechseln, Halbbildern und unregelmäßigen Zeiten; die hohe Ablehnungsquote ist gewollt.
WASM (`scripts/wasmrun`, wasmtime): 720p-Clip voll 9,1e9 Fuel, 0,9 s; skip mit 4 Teilen und Index bitgleich zur CLI; Index erzeugt und benutzt (2,9 KB für 2,2 MB Datei).
**Tests:** `tests/video_h264_ts.rs` (Matrix gegen die CLI, eigener TS-Muxer für Strukturvarianten, Ablehnungen, Halbbilder, SEI), `crates/oxiframe-video/tests/h264_ts_fuzz.rs` (`VIDEO_FUZZ=<n>`), `crates/oxiframe-video/tests/h264_ts_index.rs`.
**Nicht geprüft:** echte Mitschnitte (DVB, Blu-ray, AVCHD), Zeitsprünge und PTS-Überlauf mitten im Strom, PAFF und 1080i in getrennten PES (abgelehnt), Programme mit mehreren Videoströmen (abgelehnt), HEVC im TS, Ströme ohne gültiges Zeitraster.

## 11. Etappe 5 Stufe B: HEVC (Stand 2026-12-16)

Modul `crates/oxiframe-video/src/hevc.rs`, Dekoder `third_party/rust_h265` (reine Rust-Abhängigkeit, in WASM nie `with_threads` (nativ seit Performance-Stufe 4 optional und streng, `plan-performance.md` Abschnitt 16), `with_limits` 4096x2304 / 512 MB). Das WASM-Modul
importiert weiter nur `host.len` und `host.read_at` (ABI v1 unverändert, Modulgröße 2,3 MB). Der Plan, die Entscheidungen und alle Messwerte stehen in
`docs/plan-weitere-formate.md` (Abschnitt 13, Stufe B); hier die Kurzfassung.

**Unterstützt (bitgleich zu `oxiframe hash`):** MP4/MOV `hvc1`/`hev1` mit `hvcC`, Matroska `V_MPEGH/ISO/HEVC` (CodecPrivate = `hvcC`, Header-Stripping, Parametersätze auch nur im Strom),
Main/Main10, 4:2:0, 8 oder 10 Bit (10 Bit über den allgemeinen swscale-Pfad), CTB 32 und 64, mehrere Slices, Tiles, WPP, B-Pyramide, offene GOPs mit CRA/RASL,
IDR, BLA, VFR, Startzeit ungleich 0, `conformance_window` (1088 auf 1080), Container-Beschnitt (`clap`), Drehung in 8 Bit. Farbe nur aus der VUI (der Container zählt bei HEVC nicht).

**Abgelehnt, mit festem Namen:** `pix_fmt` (4:2:2, 4:4:4, Grau), `bit_depth`, `hevc_profile`, `hevc_ctb16`, `hevc_layers`, `hevc_eos`, `hevc_no_output_of_prior_pics`, `hevc_nal_type`,
`hevc_sei47`, `hevc_slice_header_extension`, `hevc_missing_reference`, `hevc_frame_count`, `hevc_decoder`, `dolby_vision`, `start_time` (Matroska, an einem CRA geschnitten),
`no_leading_irap`, `color_matrix`, `size`, `format_change`, `pts_not_monotonic`, `frame_rate_unreliable`, `rotation` (10 Bit), `invalid:...` bei kaputter `hvcC`.

**Teile:** Grenzen an IRAP-Paketen, bei einem CRA mitten im Strom mit Vorlauf ab dem vorigen IRAP. **Die Teillisten müssen nach `frame` zusammengeführt werden** (bei offenen GOPs liegen Bilder
eines Teils zwischen denen des Nachbarteils); aneinanderhängen nach Teilnummer reicht nur bei geschlossenen GOPs. `scripts/wasmrun` sortiert nach `frame`.
**Überspringen:** `*_N`-Pakete der höchsten zeitlichen Schicht werden nicht dekodiert; ohne solche Pakete ist es eine Volldekodierung.

**Messwerte WASM** (wasmtime, 256 MiB, alle BITGLEICH; Langlauf 8 Bit: 1080p, 507 s, Langlauf 10 Bit: 720p, 500 s; beide x265 `veryfast`, Keyframe alle 96 Bilder):

| Lauf | Fuel gesamt | größter Aufruf | CPU | Wand | RSS | Modul |
|---|---|---|---|---|---|---|
| 8 Bit skip, 1 Teil | 1,69e12 | 1,69e12 | 170 s | 170 s | 150 MiB | 71,7 MiB |
| 8 Bit skip, 16 Teile, `--threads 1/2/4` | 1,75e12 | 1,33e11 | 178/184/191 s | 178/92/52 s | 148/214/344 MiB | 74,6 MiB |
| 8 Bit voll, 16 Teile, 4 Threads | 3,14e12 | 2,37e11 | 343 s | 93 s | 347 MiB | 74,8 MiB |
| 10 Bit skip, 1 Teil | 9,77e11 | 9,77e11 | 99 s | 99 s | 131 MiB | 52,1 MiB |
| 10 Bit skip, 16 Teile, `--threads 1/2/4` | 1,05e12 | 7,24e10 | 107/110/117 s | 107/57/31 s | 131/179/274 MiB | 52,2 MiB |
| 10 Bit voll, 16 Teile, 4 Threads | 1,85e12 | 1,30e11 | 207 s | 55 s | 274 MiB | 52,6 MiB |

Hochrechnung 2 Stunden (linear): skip 1080p 8 Bit 2,4e13 Fuel (41 min CPU, bei 4 Threads etwa 12 min Wand), skip 720p 10 Bit 1,4e13 (24 min CPU), voll 4,5e13 und 2,7e13. Bei einem Limit von 2e11 Fuel je Aufruf
braucht 1080p im Überspring-Modus rund 120 Teile; das geht nur, wenn die Datei genug IRAP-Pakete hat (Teile enden an IRAP).

**Tests:** `tests/video_hevc.rs` (18 Clips als MP4 und MKV in voll/skip/Teilen gegen die CLI; Farbe, Drehung, Zeiten, `clap`, Header-Stripping, Ablehnungen; mit `OXIFRAME_HEVC_VECTORS=<Ordner>` die 189 FATE-Vektoren,
mit `OXIFRAME_HEVC_CLIPS=<Ordner>` große Clips), `crates/oxiframe-video/tests/hevc_fuzz.rs` (`HEVC_FUZZ=<n>`).
FATE: 139 bitgleich, 49 benannt abgelehnt, 0 stumme Abweichungen.

**Nicht geprüft:** echte Rips in Spielfilmlänge, Dolby Vision (nur Boxen und NAL-Typ 62 werden abgelehnt) und HDR10+, 10-Bit-1080p als Langlauf, `unsafe`-Soundness von `rust_h265`.
