# Videokette in Rust und WASM (`oxiframe-video`)

Stand: Branch `wasm-core`. Die Crates `crates/oxiframe-video` (Bibliothek und Programm `oxiframe-video`)
und `crates/oxiframe-video-wasm` (WASM-Modul) hashen ein Video ohne ffmpeg. Das Ergebnis ist
**Zeichen für Zeichen dieselbe JSON-Liste** wie `oxiframe hash` (CLI mit ffmpeg, `-cpuflags 0`).
Was sich nicht bitgleich nachbauen lässt, wird mit einem benannten Fehler `unsupported:<grund>` abgelehnt.
Ein angenähertes Ergebnis gibt es nie.

## 1. Konzept

```
ByteSource (read_at/len) ─► Demux MP4/MOV | Matroska ─► Paketliste (Offset, Größe, PTS, Key, Discard)
   ─► rust_h264 0.6.1 + SIMD-Patch (third_party/rust_h264; OrderedDecoder, Meta = Paketnummer) ─► YUV 4:2:0 ─► RGB24 (Matrix/Range wie swscale)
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
  Die Zeit ist `pts · time_base`, danach folgt `normalize_times` (eine Kopie aus `src/ingest.rs`).
- **Decoder**: `rust_h264` (Fork unter `third_party/rust_h264`, 0.6.1 plus SIMD-Patch, siehe Abschnitt 5a) mit Feature `std`. Ohne `std` gibt 0.6.1 keinen Speicher frei (siehe Grenzen).
- **Überspring-Modus** (`mode: "skip"`): Pakete, deren Slices alle `nal_ref_idc = 0` haben und deren
  Bild nicht gewählt ist, gehen nicht an den Decoder. Die Nummer `n` eines Bilds ist dann sein Rang
  nach Container-PTS. Das ist dasselbe wie im Voll-Modus, weil streng steigende PTS geprüft werden.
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
- MP4/MOV: stts, ctts (auch negativ), stss, stsc, stsz/stz2, stco/co64, Edit-List mit leeren Abschnitten
  plus einem Abschnitt der Rate 1 (Pakete außerhalb werden dekodiert, aber nicht ausgegeben, wie `mov_fix_index`)
- Matroska: SimpleBlock und BlockGroup, Cluster unbekannter Größe, DefaultDuration, TrackTimestampScale
- H.264 High 4:2:0 8 bit, progressiv, mit B-Pyramide, mehreren Slices und Open GOP
- Farbe: Matrix 1/5/6/4/7/9 aus VUI oder Container, Full Range; Beschnitt per SPS und auf die Containergröße

Abgelehnt wird mit `unsupported:`, jeweils mit Grund:
- Codec: anderer Codec, `encrypted`, `svc_mvc`
- Bildformat: `pix_fmt` (Grau, 4:2:2, 4:4:4), `bit_depth`, `interlaced`, `odd_size`
  (z. B. Elephants Dream mit 720×405)
- Bildgeometrie: `crop_offset`, `rotation`
- Farbe: `color_matrix` (z. B. YCgCo, GBR)
- Container: `fragmented_mp4`, `edit_list` (alles außer der Form oben), Lacing, `no_default_duration`
- Zeitstempel: `pts_not_monotonic` (gleiche oder fallende PTS; ffmpeg wechselt dann auf DTS-Zeiten, das ist
  nicht nachgebaut), `no_leading_idr`, `format_change`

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
| elephants_dream.mov | MOV 720×405 | `unsupported:odd_size (720x405)` | ebenso | ebenso | ebenso |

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
## 5b. Volle Läufe in 1080p (mit SIMD-Fork)

Gemessen mit `scripts/wasmrun` (wasmtime 50.0.2), eine Instanz, 256 MiB Speichergrenze, 1 Hash je Sekunde, jeweils gegen die Referenz der CLI. Alle Läufe sind **bitgleich**. Fuel ist exakt. Die Wandzeiten stammen von einer Maschine mit Fremdlast 2,4 bis 7,6 (Last je Lauf im Log `p56.log`); die CPU-Zeit ist belastbarer als die Wandzeit.

| Film | Auflösung | Länge/Frames | Modus | Fuel | CPU-Zeit | Wand | Speicher Modul | Prozess-RSS |
|---|---|---|---|---|---|---|---|---|
| `big_buck_bunny.mp4` | 1920×1080 | 635 | skip | 2,79e12 | 298 s | 299 s | 114 MiB | 163 MiB |
| `big_buck_bunny.mp4` | 1920×1080 | 635 | voll | 4,65e12 | 494 s | 541 s | 116 MiB | 158 MiB |
| `sintel.mkv` | 1920×818 | 888 | skip | 4,18e12 | 470 s | 645 s | 94 MiB | 142 MiB |
| `sintel.mkv` | 1920×818 | 888 | voll | 6,99e12 | 789 s | 1023 s | 94 MiB | 141 MiB |

Die 64 MiB, die ahornblatt standardmäßig vergibt, reichen für 1080p nicht. Ein Modul braucht dort etwa 94 bis 118 MiB, Prozess-RSS bis 163 MiB.

**Hochrechnung 2 h bei 1080p (Rechnung, nicht gemessen):** linear in der Länge aus den CPU-Zeiten je Filmsekunde.
- `big_buck_bunny`-Basis (1920×1080): skip etwa 56 min, voll etwa 93 min CPU.
- `sintel`-Basis (1920×818), auf 1080p umgerechnet mit dem Pixelfaktor 1,32: skip etwa 84 min, voll etwa 141 min CPU.
- Die beiden Filme liegen deutlich auseinander (sintel kostet je Pixel mehr). Beide sind Animationsfilme. Ein Spielfilm mit Filmkorn kann teurer sein. Ich nehme für 1080p deshalb einen Bereich von etwa 55 bis 140 min je Kern an, die Streuung des Inhalts ist größer als die der Messung.

## 5c. Parallele Teile

`scripts/wasmrun video ... --parts K --threads N` verteilt die K Teile (Schnitt an IDR-Paketen) über eine Warteschlange auf N Threads. Jeder Teil hat eigene Store und Instanz, die Datei ist gemeinsam und nur lesend (`read_at`). Die Teile werden nach Nummer zusammengeführt. Alle Läufe sind **bitgleich** zum einteiligen Lauf und zur CLI. Modus skip, 16 Teile.

| Film | Threads | Wand | CPU-Summe | Speedup (CPU-Summe ÷ Wand) | Effizienz | Prozess-RSS | größter Aufruf |
|---|---|---|---|---|---|---|---|
| `tears_of_steel` (720p) | 2 | 94,7 s | 185 s | 1,96 | 98 % | 118 MiB | 1,34e11 Fuel |
| `tears_of_steel` (720p) | 4 | 54,0 s | 189 s | 3,50 | 87 % | 178 MiB | 1,34e11 Fuel |
| `big_buck_bunny` (1080p) | 2 | 162,7 s | 307 s | 1,89 | 94 % | 271 MiB | 3,60e11 Fuel |
| `big_buck_bunny` (1080p) | 4 | 95,8 s | 307 s | 3,21 | 80 % | 490 MiB | 3,60e11 Fuel |

- **Zusatzkosten der Teilung:** Der Gesamt-Fuel steigt kaum (tears 1,5629e12 auf 1,5621e12 bei einem Teil gegenüber 16 Teilen, bbb 2,792e12 auf 2,793e12) und ist auch unabhängig von der Threadzahl. Die CPU-Zeit ändert sich um höchstens 4 %.
- **Speedup nur als Verhältnis CPU-Summe zu Wand angegeben.** Der 16-Teile-Lauf mit einem Thread hatte eine verfälschte Wandzeit (494 s bei tears, 499 s bei bbb), weil gleichzeitig Fremdlast lief. Er taugt nicht als Vergleichswert.
- **Ungleiche Teile:** Der größte Teil macht bei tears 8,6 % und bei bbb 12,9 % des Gesamt-Fuels aus. Das begrenzt den Speedup bei 16 Teilen auf etwa 11,6 (tears) bzw. 7,7 (bbb). Mehr Teile (z. B. 32) verbessern das.
- **Speicher:** Der Prozess-RSS wächst mit jeder Instanz. Bei 1080p kommen je Thread etwa 110 MiB dazu (4 Threads: 490 MiB), bei 720p etwa 30 MiB.
- **Nicht gemessen:** mehr als 4 Threads (die Kerne gehören zum Teil anderen Prozessen) und Lesedurchsatz auf langsamen Datenträgern. Die Dateien lagen im Seitencache.

**Hochrechnung 2 h bei 720p, skip, ca. 43 min CPU (Rechnung, nicht gemessen):** mit der gemessenen Effizienz von 80 bis 98 % bis 4 Threads
- 4 Kerne: etwa 11 bis 13 min,
- 8 Kerne: etwa 5 bis 7 min (ideal bis 80 % Effizienz), **über 4 Threads nicht gemessen**,
- 16 Kerne: untere Grenze durch den größten Teil. Bei 32 Teilen liegt ein Aufruf bei etwa 6,5e11 Fuel (rund 80 s), die Wandzeit also im Bereich einiger Minuten, wenn ahornblatt so viele Instanzen parallel laufen lässt.

Voraussetzung für ahornblatt: mehrere Instanzen gleichzeitig, `host.read_at`/`host.len` auf eine gemeinsame, schreibgeschützte Datei und genug Speicher je Instanz (bei 1080p mehr als die Standardgrenze von 64 MiB).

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

**Hochrechnung 2 h bei 720p auf 1, 4, 8, 16 Kerne (Rechnung).** Basis: tears_of_steel skip hat 0,25 CPU-Sekunden je Filmsekunde (187 s auf 735 s); mal Faktor 1,35 (Pixel 1280×720 zu 1280×534) mal 7200 s ergibt 41 min CPU-Summe (Streubereich 31 bis 46 min mit Faktor 1,0 bis 1,35 auf die Basis; 5a nennt bei Faktor bis 1,5 bis zu 47 min). Wandzeit = Summe / (N · Effizienz). Effizienz: N = 4 aus der tears-Messung (87 %); bei N = 8 und 16 **angenommen** (80 % und 70 %, nicht gemessen). Mit 32 Teilen ist der größte Teil etwa 6,6·10¹¹ Fuel mal 1,4 (Ungleichheit tears) bis 2,1 (bbb), also 1,0 bis 1,4·10¹² Fuel, etwa 2 bis 3 min: das ist die untere Schranke der Wandzeit.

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
  also einen Fehler statt Hashes. Die CLI liefert dann trotzdem eine Liste.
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
cargo test --release -p oxiframe --test video_pipeline   # 76 Vergleiche gegen `oxiframe hash` (braucht ffmpeg)
cargo test --release -p oxiframe-video -p oxiframe-video-wasm   # Einheiten, abgeschnittene/verstümmelte Dateien
VIDEO_FUZZ=2000 cargo test --release -p oxiframe-video --test robust mutated   # mehr verstümmelte Kopien
cargo build --release -p oxiframe-video-wasm --target wasm32-unknown-unknown
oxiframe-video [--seconds-per-hash S] [--skip] [--part k/K] [--stats] film.mp4    # nativ, eine Zeile JSON
# WASM in wasmtime mit Fuel, Vergleich mit einer Referenz von `oxiframe hash`:
oxiframe hash film.mov > ref.json
(cd scripts/wasmrun && cargo build --release)
wasmrun oxiframe_video_wasm.wasm video film.mov --mode skip [--parts 8] --ref ref.json
```

Die Clips für die Tests erzeugt ffmpeg zur Laufzeit; ohne ffmpeg werden die Tests übersprungen.
Synthetisch geprüft werden: B-Frames und B-Pyramide, mehrere Slices, Open GOP, Edit-Lists (MP4/MKV),
NTSC 30000/1001, VFR mit Zeitbasis 1/12800, Full Range, BT.709/BT.2020/SMPTE 240M, Container-Beschnitt
(160×90, 176×142), Teile (3 je Clip), die JSON-Schnittstelle, ungerade Größe und gleiche PTS.
`tests/robust.rs` prüft 64 Schnitte je Datei, 200 verstümmelte Kopien je Container und Modus
(0 Paniken) und benannte Fehler für 4:2:2, 4:4:4, Grau, 10 bit, Interlaced, HEVC, MPEG-4, YCgCo, Drehung und Audio.

## 8. Für ahornblatt nötig

- Die beiden Importe `host.read_at`/`host.len` an eine vom Nutzer gewählte Datei binden: nur lesen, Grenzen prüfen
  wie in `scripts/wasmrun/src/video.rs`.
- Fuel-Budget je Aufruf auf das Päckchen abstimmen, also `parts` so wählen, dass ein Teil unter dem Limit bleibt
  (bei 1280×534 etwa 4·10⁹ Fuel je Sekunde Film im Überspring-Modus), und die Teile nacheinander aufrufen.
- Speicherlimit mindestens 64 MiB (1280×534: 36 MiB; 1080p schätzungsweise 100 MiB).
