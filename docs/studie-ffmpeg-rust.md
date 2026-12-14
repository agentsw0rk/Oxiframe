# Machbarkeitsstudie: Video-Dekodierung in reinem Rust für Oxiframe

Stand: 2026-12-14. Grundlage: ffmpeg-Quellcode Tag `n8.1.2` (Commit `38b88335f99e`), System-ffmpeg 8.1.2 (libswscale 9.5.102), Rechner mit 6 Kernen und 15 GB RAM.
Während der Messungen lief ein fremder Kalibrierungslauf. Die Last (load1) lag bei 8,5 bis 18,7.
Alle Arbeitsdateien liegen unter `/work/study/` (Skripte: `/work/study/scripts/`, Rohdaten: `/work/study/logs/`).

Kennzeichnung: **[gemessen]** heißt hier ausgeführt und gezählt. **[gelesen]** heißt aus dem Quellcode abgeleitet. **[Schätzung]** ist eine grobe Einschätzung ohne Messung. **[Fremdangabe]** stammt von Projektseiten und wurde nicht nachgeprüft.

---

## 0. Kurzfassung

1. **Was `-cpuflags 0` kostet, liegt fast vollständig im Decoder, nicht in swscale. [gemessen]**
   - Testfilm: `tears_of_steel.mov` (12 min, 1280×534, H.264, 17 620 Frames).
   - Oxiframe-Kette mit `-cpuflags 0`: 114,4 s CPU.
   - Dieselbe Kette mit SIMD: 47,4 s CPU.
   - Davon entfallen < 0,4 s auf swscale plus PPM-Ausgabe.
   - Der Faktor 2,4 auf die CPU-Zeit kommt aus der H.264-Dekodierung im C-Pfad.
2. **Im Standardfall nutzt Oxiframe gar keinen Lanczos-Filter. [gelesen + gemessen]**
   - Der Standardfall ist: kein `--downsample`, Bildhöhe gerade, `yuv420p`.
   - swscale nimmt dann den „unscaled“-Sonderweg `yuv2rgb.c`. Das ist ein reiner Ganzzahl-Tabellenkonverter mit Chroma-Verdopplung (nearest).
   - Ein Rust-Port davon hat ca. 90 Zeilen. Er ist auf allen geprüften Dateien **bit-genau** zu `ffmpeg -cpuflags 0`: BT.601 limited, BT.709 limited, BT.709 full.
   - Lanczos und Gleitkomma kommen nur bei `--downsample`, bei ungerader Höhe oder bei anderen Pixelformaten ins Spiel.
3. **SIMD-Dekodierung liefert bitgleiche YUV-Frames wie `-cpuflags 0`. [gemessen]**
   - Geprüft auf allen 17 620 bzw. 15 294 Frames von `tears_of_steel` und `elephants_dream`.
   - Die Abweichungen entstehen nur in swscale (SIMD-`yuv2rgb`): Bei `tears_of_steel` unterscheiden sich 735 von 735 RGB-Frames.
   - Die Pipe aus SIMD-Decoder und C-swscale ist md5-gleich zur heutigen Kette.

   Daraus folgt der größte und billigste Gewinn: SIMD-Decoder plus C-Pfad- bzw. Rust-Farbkonvertierung. Die Pipe-Variante (Abschnitt 5) braucht 48,4 s CPU statt 114,4 s.
4. **c2rust ließ sich hier nicht installieren. [gemessen]**
   - Es fehlen `llvm-config`, die LLVM/Clang-Entwicklungsheader und `cmake` (Pakete `llvm-22-dev`, `libclang-22-dev`, `clang-22`, `cmake`).
   - Keine Systempakete installiert, wie vorgegeben. Eine Transpilation wurde daher nicht ausgeführt.
5. **Umfang von Teil A. [gemessen]** Gezählt wurde mit minimalen offiziellen ffmpeg-Builds ohne Assembler.
   - H.264 + MOV zusätzlich zur Grundinfrastruktur: ca. 49 000 Zeilen C inkl. Header und Templates.
   - H.264 + MOV insgesamt mit transitiven Abhängigkeiten (avutil/avcodec/avformat-Kern): ca. 175 000 Zeilen, davon realistisch ca. 60 000 bis 80 000 wirklich nötig [Schätzung].
   - Mit HEVC, VP8/VP9, MPEG-1/2/4, MJPEG, Matroska, AVI, MPEG-TS: ca. 129 000 Zeilen zusätzlich.
   - **Keine einzige benötigte Datei ist GPL-only**, alles LGPL-2.1+ (7 Dateien mit freizügiger Lizenz).
6. **Native Rust-Decoder (Teil B). [Fremdangabe]**
   - Seit 2026 gibt es junge pure-Rust-Decoder für H.264 und HEVC (`rust_h264`, `rust_h265`, `rusty_h264` u. a.). Sie behaupten JVT-Konformität und Byte-Identität zu ffmpeg.
   - Alle sind < 1 Jahr alt, haben ≤ 16 Sterne und sind teils KI-generiert. Belastbar ist das noch nicht, aber prüfbar.
   - Reif sind: Demuxer (`mp4parse`, `matroska-demuxer`, `mpeg2ts-reader`), `rav1d` (AV1) und `zune-jpeg`.
   - Für VP9, MPEG-4 Part 2 und ProRes gibt es keinen pure-Rust-Decoder.

**Empfehlung (Reihenfolge):**
- **(1)** Sofort: SIMD-Dekodierung plus eigener bit-genauer Rust-`yuv2rgb` für den Standardfall. Für alles andere bleibt `-cpuflags 0` als Rückfall. Gewinn ca. Faktor 2,4 bei der CPU, Aufwand Tage.
- **(2)** Rust-Port des skalierenden swscale-Pfads (Lanczos), nur falls `--downsample` oder ungerade Größen wichtig sind.
- **(3)** Evaluationsgerüst, das Kandidaten-Decoder Frame für Frame gegen ffmpeg prüft. Danach Pilot mit `rust_h264` und einem Rust-MP4-Demuxer hinter einem Feature-Flag.
- **(4)** c2rust- oder Handport von ffmpeg-Teilen nur, wenn (3) scheitert. Aufwand Personenjahre.

---

## 1. Ausgangslage: Was Oxiframe heute tatsächlich aufruft

Aus `src/ingest.rs` (Zeilen 181–268) [gelesen]:

```
ffmpeg -v error -nostdin -cpuflags 0 -i file:<F> -map 0:v:0 -fps_mode passthrough \
  -enc_time_base -1 -stats_enc_pre file:<tmp> -stats_enc_pre_fmt "{n} {pts} {tb}" \
  -vf "select='not(mod(n,N))',scale=W:H:flags=lanczos,format=rgb24" \
  -f image2pipe -c:v ppm -
```

Erläuterungen:
- `N = trunc(seconds_per_hash × Bildrate)`, Standard 1 s. Bei `tears_of_steel` ist N = 24.
- `W:H` ist **standardmäßig `iw:ih`**. `--downsample n` setzt `n:n`. Die Meta-Referenztests prüfen ohne Skalierung und mit `128x128`.
- Ausgabe: PPM-Strom, keine Roh-RGB-Pipe. Für die Pixeldaten ist das gleichwertig.
- Zusätzlich gibt es einen `ffprobe`-Aufruf für die Bildrate.

Was swscale daraus macht (ffmpeg 8.1, `vf_scale` → `sws_scale_frame` → `libswscale/graph.c`) [gelesen, per `-v debug` bestätigt]:
- Der neue „ops“-Pfad ist nur mit `SWS_UNSTABLE` aktiv (`graph.c:563`). Es läuft also der **Legacy-Pfad** (`add_legacy_sws_pass`).
- Die Farbmatrix kommt aus `frame->colorspace` über `sws_getCoefficients(src->csp)`. Bei *unspecified* gilt BT.601. Der Bereich ist full nur bei `AVCOL_RANGE_JPEG`, sonst limited (`graph.c:498, 534`).
- **Gleiche Größe, Höhe gerade, Quelle `yuv420p`/`yuv422p`:** `ff_get_unscaled_swscale` wählt `ff_yuv2rgb_get_func_ptr` (`swscale_unscaled.c:2415`).
  - Mit `-cpuflags 0` liefert der x86-Init nichts. Die Debug-Meldung lautet „No accelerated colorspace conversion found from yuv420p to rgb24“.
  - Danach läuft die **C-Funktion `yuv2rgb_c_24_rgb`**. Sie arbeitet mit Tabellen und Ganzzahlen, ohne Filter, ohne Dithering.
  - Je 2×2-Block wird **ein** Chroma-Wert verwendet. Die Chroma-Position spielt keine Rolle.
  - **Der Parameter `flags=lanczos` hat hier keine Wirkung.**
- **Ungerade Höhe, ungerade Breite, Skalierung oder andere Formate:** Hier läuft der volle Scaler.
  - Er besteht aus `initFilter` (Lanczos mit `double`/`sin`), horizontalem Filter (`hScale8To15_c`), vertikalem Filter (`vscale.c`), `output.c` (`yuv2rgb_X/2/1`) und denselben Farbtabellen.
  - Beispiel: `elephants_dream.mov` hat 720×405. Die ungerade Höhe erzwingt den vollen Scaler, die Chroma-Zeilen werden mit Lanczos von 203 auf 405 Zeilen hochgerechnet. Das wurde gemessen, siehe 4.4.

---

## 2. Teil A: Umfang eines Ports aus ffmpeg

### 2.1 Methode [gemessen]

Statt Abhängigkeiten von Hand zu verfolgen, wurde ffmpeg 8.1.2 mit dem **offiziellen Build** dreimal minimal konfiguriert (out-of-tree, `/work/study/build-{base,a,b}`). Gezählt wurde, was der Compiler tatsächlich übersetzt und einbindet:
- kompilierte `.c`-Dateien, plus
- alle über die gcc-Abhängigkeitsdateien (`*.d`) eingebundenen Header und Template-`.c`-Dateien des Quellbaums,
- ohne `x86/`, `arm/`, `aarch64/`.

Gemeinsame Optionen:
```
--disable-everything --disable-asm --disable-inline-asm --disable-x86asm --disable-autodetect
--disable-doc --disable-network --disable-debug --disable-ffplay --disable-ffprobe
--disable-avdevice --disable-swresample --enable-protocol=file
--enable-filter=scale,select,format,null,buffer,buffersink
--enable-encoder=ppm,rawvideo,wrapped_avframe --enable-muxer=image2pipe,null,framemd5,rawvideo
```
Die drei Konfigurationen:
- **base:** nur das Gemeinsame, ohne Decoder und Demuxer.
- **a:** zusätzlich `--enable-decoder=h264 --enable-parser=h264 --enable-demuxer=mov`.
- **b:** zusätzlich `--enable-decoder=h264,hevc,vp9,vp8,av1,mpeg4,mjpeg,mpeg2video,mpeg1video`, die passenden Parser, `--enable-demuxer=mov,matroska,avi,mpegts,ivf` und einige BSFs.

Prüfung des Builds:
- Build a dauerte 2 min 20 s bei `-j3`. configure meldet „License: LGPL version 2.1 or later“.
- Das eigene ffmpeg aus Build a liefert für die Oxiframe-Kette dieselbe Ausgabe wie System-ffmpeg mit `-cpuflags 0` (siehe 5.3).
- Skripte: `/work/study/scripts/scope.sh`, `deps.sh`. Ergebnisse: `/work/study/logs/deps-*.txt`, `delta-*.txt`, `files-b-extra.txt`.

Zeilen = `wc -l` inkl. Kommentaren und Lizenzkopf (pro Datei ca. 20 Zeilen). Nicht-leere Zeilen machen ca. 89 % aus. `tokei` war nicht installiert.

### 2.2 Ergebnis: Zeilen je Bibliothek (Quell-, Header- und Template-Dateien, transitiv)

| Bibliothek | base: Dateien / Zeilen | a (H.264+MOV): Dateien / Zeilen | b (alle Formate): Dateien / Zeilen |
|---|---|---|---|
| libavutil | 212 / 57 194 | 213 / 57 344 | 214 / 57 401 |
| libavcodec | 133 / 39 145 | 232 / 71 532 | 367 / 138 110 |
| libavformat | 63 / 29 501 | 83 / 46 202 | 100 / 59 297 |
| libswscale | 46 / 28 757 | 46 / 28 757 | 46 / 28 757 |
| libavfilter | 54 / 19 828 | 54 / 19 828 | 54 / 19 828 |
| **Summe Bibliotheken** | **509 / 174 459** | **629 / 223 697** | **782 / 303 427** |
| fftools (`ffmpeg`-Programm, nur .c) | 27 / 27 315 | 27 / 27 315 | 27 / 27 315 |

**Zuwachs a − base (H.264 + MOV): 120 Dateien, 49 238 Zeilen.**
- libavcodec: 99 Dateien, 32 387 Zeilen.
- libavformat: 20 Dateien, 16 701 Zeilen.

**Zuwachs b − base: 273 Dateien, 128 968 Zeilen.**

Größte H.264-Dateien (nur `.c`):

| Datei | Zeilen |
|---|---|
| `h264_slice.c` | 2 851 |
| `h264_cabac.c` | 2 499 |
| `error_resilience.c` | 1 368 |
| `h264dec.c` | 1 157 |
| `h264_cavlc.c` | 1 150 |
| `h2645_sei.c` | 956 |
| `h264_refs.c` | 892 |
| `h264_loopfilter.c` | 847 |
| `h264_ps.c` | 845 |
| `h264_mb.c` | 818 |
| `h264_direct.c` | 731 |
| `h264_parser.c` | 699 |
| `h2645_parse.c` | 681 |
| `h264pred.c` + Template | 602 + ca. 1 300 |

Dazu kommen die Templates `h264_mb_template.c`, `h264idct_template.c`, `h264qpel_template.c`, `h264dsp_template.c`, `h264chroma_template.c` und `bit_depth_template.c`. Sie werden je Bittiefe mehrfach eingebunden, insgesamt 46 `#include "*template*"`.

Zum MOV-Demuxer: `mov.c` allein hat 11 853 Zeilen mit 123 `mov_read_*`-Atom-Parsern. Davon ist ein großer Teil für Oxiframe unnötig (Verschlüsselung, IAMF, Kapitel, Fragment-Index …) [Schätzung].

### 2.3 Zuwachs b − base nach Format (nur kompilierte `.c`, Zuordnung per Dateiname)

| Format/Teil | Dateien | Zeilen |
|---|---|---|
| H.264 | 24 | 17 093 |
| MPEG-1/2/4 Part 2/H.263 (mpegvideo-Familie) | 23 | 14 980 |
| MOV/MP4 | 5 | 13 273 |
| gemeinsam genutzt (error_resilience, cbs, me_cmp, h274-Filmkorn, qpeldsp, dovi, iamf, riff …) | 33 | 12 486 |
| HEVC | 13 | 12 138 |
| VP9 | 14 | 8 222 |
| Matroska | 2 | 5 037 |
| VP8 | 5 | 4 087 |
| AV1 (nur Parser/CBS, **siehe Hinweis**) | 6 | 3 805 |
| MPEG-TS | 1 | 3 696 |
| MJPEG | 4 | 3 320 |
| AVI | 1 | 2 048 |

Hinweis zu AV1 [gelesen]: ffmpegs eigener `av1`-Decoder dekodiert **nur über Hardware-Beschleunigung** (`av1dec.c:674`: „Your platform doesn't support hardware accelerated AV1 decoding“). Software-AV1 läuft in ffmpeg über `libdav1d`, im System-ffmpeg über `--enable-libdav1d`. Für AV1 gibt es also nichts aus ffmpeg zu portieren. Der Weg ist `rav1d` (Rust) oder dav1d.

### 2.4 Grundinfrastruktur, die immer mitkommt

Aus „base“, die größten Dateien: `codec_desc.c` (3 917, Tabellen), `demux.c` (3 214), `decode.c` (2 475), `aviobuf.c` (1 484), `pthread_frame.c` (1 111, Frame-Threading), `utils.c`, `avcodec.c`, `packet.c`, `seek.c`, `avformat.c`, `vlc.c`, `bsf.c` sowie libavutil (frame, buffer, mem, opt, dict, rational, mathematics, pixdesc, imgutils, log …).

Viel davon fällt in einem Oxiframe-spezifischen Port weg: Muxer, Encoder, Optionssystem, `dump.c`, `sdp.c`, `id3v2.c` usw. Ein realistischer Kern für „H.264 + MOV → YUV-Frames mit PTS“ liegt bei **ca. 60 000–80 000 Zeilen C** [Schätzung, abgeleitet aus den Tabellen oben].

### 2.5 Lizenzen [gemessen]

- Geprüft wurden die Kopfzeilen (erste 40 Zeilen) aller 782 Dateien von Build b.
- 774 Dateien sind LGPL-2.1-or-later.
- 7 Dateien haben eine freizügige Lizenz (IJG/BSD-artig): `jfdctfst.c`, `jfdctint_template.c`, `jrevdct.c`, `faandct.c`, `adler32.c`, `avsscanf.c`, `oggparsevorbis.c`.
- 1 Header hat keinen Lizenzkopf.
- **Keine Datei ist GPL-only.** configure meldet für alle Builds „LGPL version 2.1 or later“.
- GPL-only wären in ffmpeg u. a. Filter wie `hqdn3d`, `delogo` und `colormatrix`, einige `lgpl_gpl`-Decoder und externe Bibliotheken (x264, x265). Nichts davon wird gebraucht.

Folge: Ein Port (c2rust oder von Hand) ist ein **abgeleitetes Werk unter LGPL-2.1+**.
- Für Oxiframe heißt das: Die portierten Module müssen LGPL bleiben, inkl. Quellcode-Angebot und Ersetzbarkeit.
- Möglich ist das z. B. als separates Crate `oxiframe-decode` unter LGPL-2.1+. Oxiframe selbst kann dann eine andere Lizenz behalten.
- Bei statischem Linken in Rust ist die „Relink“-Pflicht der LGPL zu beachten. Praktisch wird sie meist durch Offenlegung des gesamten Quellcodes erfüllt [Einschätzung, keine Rechtsberatung].

### 2.6 Was am Programm `ffmpeg` (fftools) hängt und nachgebaut werden müsste [gelesen]

Die fftools umfassen 19 133 Zeilen. Davon `ffmpeg_demux.c` 2 206, `ffmpeg_dec.c` 1 778, `ffmpeg_filter.c` 3 458, `ffmpeg_enc.c` 947 und `ffmpeg_sched.c` 2 776. Für bitgleiche Frame-Auswahl und Zeiten relevant:

| Verhalten | Ort | Bedeutung für Oxiframe |
|---|---|---|
| Startzeit-Offset (`ts_offset = -start_time`, ohne `-copyts`) | `ffmpeg_demux.c:377–417` | Zeiten relativ zum Dateistart. Oxiframe normalisiert ohnehin auf Frame 0 = 0. |
| Timestamp-Wrap-Korrektur und Diskontinuitäten (`ts_offset_discont`, `dts_delta_threshold`) | `ffmpeg_demux.c:240–300, 396` | Wichtig für MPEG-TS (33-Bit-Wrap, Sprünge). Für MP4/MKV kaum. |
| **Autorotate** (Standard an: Display-Matrix → `transpose`/`hflip`/`vflip`/`rotate`) | `ffmpeg_demux.c:1136, 1322` | **Ändert die Pixel.** Hochkant-Handyvideos werden gedreht ausgegeben, also hängen die Hashes davon ab. Muss nachgebaut werden, aber einfach (90°-Schritte). |
| **Cropping aus Container/Codec** (`apply_cropping`, Standard `all`) | `ffmpeg_demux.c:1079, 1325` | Ändert die Bildgröße, z. B. H.264-SPS-Cropping 1088 → 1080. Das Codec-Cropping macht libavcodec selbst, das Container-Cropping fftools. |
| `-fps_mode passthrough` | `ffmpeg_enc.c`/`ffmpeg_filter.c` | Keine Duplikate oder Drops. Ein eigener Decoder tut das automatisch. |
| `select='not(mod(n,N))'` | libavfilter `f_select.c` | `n` zählt die **vom Decoder ausgegebenen** Frames. Trivial nachzubauen. |
| `-stats_enc_pre {pts}` mit `-enc_time_base -1` | `ffmpeg_enc.c` | PTS des Filterausgangs. Basis ist `best_effort_timestamp` (in libavcodec `decode.c`, `guess_correct_pts`). |
| Edit-Lists (MOV) | libavformat `mov.c` | Legen fest, **welche Frames** ausgegeben werden. Damit hängen Frame-Nummer und Auswahl davon ab. Das ist ein klassischer Unterschied zwischen Demuxern. |

---

## 3. c2rust-Machbarkeit

### 3.1 Installationsversuch [gemessen]

```
CARGO_TARGET_DIR=/work/study/c2rust-target CARGO_BUILD_JOBS=2 \
  cargo install --root /work/study/c2rust-bin c2rust      # c2rust v0.22.1
```

Ergebnis: Abbruch im Build-Skript von `c2rust-ast-exporter`:
```
Couldn't find LLVM lib dir. Try setting the `LLVM_LIB_DIR` environment variable
or make sure `llvm-config` is on $PATH then re-build.
```

Auf dem System vorhanden sind nur Laufzeitbibliotheken: `libllvm22`, `libclang1-22`, `libclang-cpp22` (22.1.8). Es fehlen:
- `llvm-config` und die LLVM-Header/CMake-Konfiguration (Paket `llvm-22-dev`),
- die Clang-Header (`clang/AST/...`) und `ClangConfig.cmake` (Paket `libclang-22-dev`),
- ein `clang`-Binary für den bindgen-Versionsabgleich (Paket `clang-22`),
- `cmake`, das `c2rust-ast-exporter` zum Bauen seines C++-Teils braucht.

Auch mit gesetztem `LLVM_LIB_DIR` würde der C++-Teil (`AstExporter.cpp`) ohne Header und cmake nicht bauen.
- **Ungeprüft:** ob c2rust 0.22.1 LLVM 22 schon unterstützt. Gegebenenfalls ist eine ältere LLVM-Version nötig.
- Systempakete wurden nicht installiert. Dafür ist die Zustimmung des Nutzers nötig: `apt install llvm-22-dev libclang-22-dev clang-22 cmake`, alternativ ein Container.

### 3.2 Was trotzdem feststeht [gemessen/gelesen]

**Voraussetzung `compile_commands.json`.** Der offizielle Build lieferte alles Nötige:
- `make -B -n V=1 <obj>` gibt die exakten gcc-Befehle aus. Daraus ließe sich die Datei erzeugen (ffmpeg erzeugt sie nicht selbst, `bear` ist nicht installiert).
- Wichtige Compilerflags: `-std=c17 -O3 -fno-math-errno -fno-signed-zeros`, `-DHAVE_AV_CONFIG_H`, `config.h` aus dem Build-Verzeichnis.

**Präprozessor-Expansion.** c2rust übersetzt *nach* dem Präprozessor. Ausgabe von `gcc -E -P`, inkl. System- und ffmpeg-Header:

| Datei | Quellzeilen | nach Präprozessor |
|---|---|---|
| `h264_cavlc.c` | 1 150 | 7 409 |
| `h264_cabac.c` | 2 499 | 8 361 |
| `h264pred.c` | 602 | 8 416 |
| `h264idct.c` | 48 | 5 258 |
| `swscale/yuv2rgb.c` | 963 | 3 885 |
| `swscale/utils.c` | 2 467 | 6 715 |

Jede Übersetzungseinheit trägt mehrere tausend Zeilen Header-Deklarationen mit. Templates werden je Bittiefe ausgerollt: `h264idct.c` hat 48 Zeilen und erzeugt fünf Kopien des IDCT-Templates.

**Konstrukte in den 99 zusätzlichen libavcodec-Dateien für H.264.** Zählung mit grep, grob:

| Konstrukt | Anzahl | Folge bei c2rust |
|---|---|---|
| `#define` | 462 | Makros werden expandiert, die Abstraktion geht verloren (z. B. `OPEN_READER`/`GET_CACHE` aus `get_bits.h` landet als Inline-Code in jeder Funktion). |
| Template-Includes | 46 | Code wird dupliziert (8/9/10/12/14 Bit). Im Rust-Code müssten daraus Generics oder Makros werden. |
| Funktionszeiger-Aufrufe (DSP-Kontexte `h264dsp`, `h264pred`, `h264qpel`, `videodsp`) | ca. 590 Treffer (grobe Regex) | c2rust erzeugt `Option<unsafe extern "C" fn>`. Das ist korrekt, aber unidiomatisch und vollständig unsafe. |
| `goto` | 96 | c2rust löst das per „relooper“ auf. Funktioniert, ergibt aber schwer lesbare Schleifen. |
| `AV_RN*/AV_WN*` (unalignierte Speicherzugriffe, Type-Punning) | 198 | Wird zu Zeiger-Casts mit unsafe. |
| `DECLARE_ALIGNED` | 26 | Alignment-Attribute; c2rust unterstützt sie über `#[repr(align)]`-Hilfstypen. |
| `ff_thread_*` (Frame-Threading) | 37 | pthread-Aufrufe über `libc`. Globale Zustände und Synchronisation bleiben unsafe. |
| Inline-asm | 0 (mit `--disable-inline-asm` herauskonfiguriert) | Ohne diese Option enthielten `x86/mathops.h` und `x86/cabac.h` Inline-asm. c2rust kann das nur teilweise. Mit `--disable-asm` vermeidbar. |
| Varargs | 2 | `av_log` u. Ä. Variadische *Definitionen* brauchen in Rust nightly `c_variadic`, Aufrufe sind unproblematisch. |

### 3.3 Einordnung [Schätzung, gestützt auf rav1d]

Das einzige belegte Großprojekt dieser Art ist **rav1d** (dav1d → Rust via c2rust, Immunant für ISRG/Prossimo):
- Ausgangsbasis waren ca. 50 000 Zeilen C plus ca. 250 000 Zeilen Assembler, der Assembler blieb unverändert.
- Geplant waren ca. 7 Personenmonate, gebraucht wurden **mehr als 20**.
- Ergebnis: ca. 5 % langsamer als dav1d.
- Quellen: memorysafety.org-Blogposts (Abschnitt 9).

Einordnung für ffmpeg:
- Ein c2rust-Rohtranspilat von ffmpeg-H.264+MOV ließe sich mit installiertem c2rust wahrscheinlich in **Tagen** erzeugen und kompilieren. Es wäre zu nahezu 100 % `unsafe`, hinge an libc und wäre kaum wartbar.
- Der Weg zu sicherem, idiomatischem Rust entspricht einem rav1d-artigen Projekt auf ca. 60 000–80 000 Zeilen Kern.
- Ohne Assembler wäre es zudem so langsam wie heute `-cpuflags 0`: 2,4× CPU, siehe 5.
- Grobe Schätzung: **2–4 Personenjahre** für H.264+MOV in sicherem Rust mit SIMD-Parität, weitere Codecs jeweils zusätzlich.

---

## 4. swscale separat

### 4.1 Welcher Pfad läuft wann [gelesen + gemessen]

| Fall | swscale-Pfad | Gleitkomma? | Chroma-Position relevant? | Zeilen C (relevant) |
|---|---|---|---|---|
| Kein Downsample, Höhe gerade, `yuv420p`/`yuv422p` (**Standardfall Oxiframe**) | `yuv2rgb.c` unscaled (`yuv2rgb_c_24_rgb`) + `ff_yuv2rgb_c_init_tables` | nein (nur `int64`) | nein | ca. 250 von 963 (`yuv2rgb.c`) |
| Höhe oder Breite ungerade (z. B. 720×405) | voller Scaler, horizontal Identität, vertikales Chroma-Upsampling mit Lanczos | ja (`initFilter`) | ja (vertikal) | wie Zeile darunter |
| `--downsample n` (z. B. 128×128) | voller Scaler mit Lanczos horizontal und vertikal für Luma und Chroma | ja | ja | ca. 3 000–4 000 [Schätzung]: `utils.c` `initFilter` + Kontext-Init (ca. 900), `swscale.c` (ca. 600), `hscale.c` 292, `vscale.c` 321, `slice.c` 402, `output.c` yuv2rgb-Templates (ca. 400), `yuv2rgb.c` Tabellen (ca. 250) |
| 10-Bit, 4:4:4, yuvj, Paletten usw. | jeweils eigene Pfade | teils | teils | nicht untersucht |

Zum Vergleich der gesamte libswscale-Code: 28 777 Zeilen (.c/.h, ohne Architekturverzeichnisse), davon `output.c` 3 885, `input.c` 2 770, `swscale_unscaled.c` 2 720, `utils.c` 2 467.

### 4.2 Bit-genauer Rust-Prototyp des Standardpfads [gemessen]

`/work/study/yuv2rgb-proto/src/main.rs` umfasst ca. 90 Zeilen, ohne Abhängigkeiten und ohne `unsafe`.
- Es ist eine Portierung von `ff_yuv2rgb_c_init_tables` (24-bpp-Fall) und `yuv2rgb_c_24_rgb`.
- Vergleich: `ffmpeg -cpuflags 0` liefert YUV roh → Prototyp. Dagegen steht die Oxiframe-Kette mit `-f rawvideo`. Gemessen wurde die md5 über den ganzen Strom.

| Datei | Matrix/Bereich | Frames | Ergebnis |
|---|---|---|---|
| `testdata/orig.mp4` (640×360) | unspecified → BT.601, limited | 20 | **identisch** (`dc019468…`) |
| `blender/sintel.mkv` (1920×818) | BT.709, limited | 60 | **identisch** (`8467ff91…`) |
| `full709.mp4` (eigens erzeugt, `yuvj420p`) | BT.709, full | 100 | **identisch** (`a25430b0…`) |
| `blender/elephants_dream.mov` (720×405) | SMPTE 170M | 60 | **verschieden**, erwartet: ungerade Höhe → voller Scaler |

Details des Standardpfads:
- **Rundung:** Tabellen mit `(yb + 0x8000) >> 16`, Clipping auf 0–255, Koeffizienten `((c << 16) + 0x8000) / cy`. Alles ganzzahlig, auf jeder Plattform deterministisch.
- **Dithering:** keines für RGB24 (nur < 24 bpp).
- **Chroma:** ein U/V-Paar je 2×2-Block, ohne Interpolation.
- **Farbmatrix:** Tabelle `ff_yuv2rgb_coeffs[11][4]`. YCgCo und Werte außerhalb des Bereichs fallen auf BT.601 zurück. BT.2020 hat eigene Werte.
- **Bereich:** limited skaliert mit 255/219 und Offset 16, full skaliert die Chroma mit 224/255.
- Brightness 0, Contrast und Saturation 1.0 (Standard von `sws_setColorspaceDetails`).

### 4.3 Der skalierende Pfad (Lanczos) [gelesen]

- **`initFilter`** (`utils.c:198–606`): Der Lanczos-Koeffizient wird als `double` berechnet:
  `sin(πd)·sin(πd/3)/(π²d²/3)·fone`
  mit `fone = 2^(54 − min(log2(srcW/dstW), 8))`. Danach folgt ein Cast auf `int64`, Abschneiden kleiner Randwerte (`SWS_MAX_REDUCE_CUTOFF 0.002`), Randkorrektur und Normierung auf `one` = 2^14 (horizontal) bzw. 2^12 (vertikal). Die Normierung nutzt `ROUNDED_DIV` und Fehlerdiffusion.
- **Abhängigkeit von `cpu_flags` schon in den Koeffizienten:** `filterAlign` ist mit MMX 4 (horizontal) bzw. 2 (vertikal), ohne 1. Das ändert Filterlänge und Polsterung, und ohne `SWS_BITEXACT` bleiben die Polsterwerte ungleich null. **Schon die Filtertabellen unterscheiden sich also zwischen SIMD und C-Pfad**, nicht nur die Rundung der SIMD-Kerne.
- **Pipeline:** `hScale8To15_c` (Akkumulation `>> 7`, Clip auf 15 Bit) → vertikal `yuv2rgb_X_c_template` (Akkumulator `1 << 18`, `>> 19`) → dieselben Farbtabellen wie oben.
- **Chroma-Position:** kommt aus `frame->chroma_location` (`graph.c:get_chroma_pos`), *unspecified* wird als *center* behandelt. Bei Interlaced-Frames wird vertikal korrigiert. Damit hängt das Ergebnis von Container- und Codec-Metadaten ab.
- **Compilerflags:** `-std=c17` (ISO-Modus, gcc setzt dann `-ffp-contract=off`, also keine FMA-Kontraktion) und `-fno-math-errno -fno-signed-zeros`. Bei anderen Compilern oder Flags, z. B. clang auf arm64, kann FMA-Kontraktion die `double`-Werte verändern [gelesen, nicht gemessen].

### 4.4 Gleitkomma-Risiko gemessen: glibc-`sin` gegen `libm`-Crate (musl-Port, wie auf wasm32)

Programm `/work/study/fpcheck` (ca. 70 Zeilen): Es berechnet die rohen `int64`-Lanczos-Koeffizienten exakt wie `initFilter`, einmal mit `f64::sin` (glibc) und einmal mit `libm::sin`. Abgedeckt sind:
- alle Quellbreiten 16–4096 gegen Ziele 32, 64, 128, 256, 512, mit vier Kombinationen von Luma- und Chroma-Position,
- Chroma-Upsampling für alle ungeraden Höhen 17–2161.

Ergebnis:
```
Koeffizienten: 1 050 574 638   abweichend: 4 598 161 (0,44 %)   max |Diff|: 8 Einheiten (bei fone ≈ 2^46…2^54)   betroffene Filter: 80 007
```

Bewertung:
- Die Rohwerte unterscheiden sich also **tatsächlich** zwischen libm-Implementierungen, um bis zu 8 Einheiten bei einer Größenordnung von ca. 2^50, also relativ ca. 1e-14.
- Nach der Normierung auf 14 bzw. 12 Bit kippt ein int16-Koeffizient nur, wenn der Rohwert sehr nah an einer Rundungsgrenze liegt. Die Wahrscheinlichkeit pro Koeffizient liegt grob bei 8/2^40 [Schätzung]. **Praktisch vernachlässigbar, aber nicht beweisbar null.**
- Gegenmaßnahmen, eine davon genügt:
  - **(a)** die *normierten* int16-Tabellen in Rust für alle benötigten Größenpaare gegen den C-Code testen. Das geht deterministisch und vollständig, weil die Tabellen nur von Größe, Position und Flags abhängen.
  - **(b)** eine korrekt gerundete `sin`-Implementierung verwenden (z. B. CORE-MATH-Port). Dann ist das Ergebnis auf allen Plattformen gleich. Ob glibc für alle hier vorkommenden Argumente korrekt rundet, ist ungeprüft.
  - **(c)** für die festen Oxiframe-Größen (z. B. nur 128×128) die Tabellen vorab erzeugen und einbetten.

### 4.5 Bewertung und Verifikation

- **Standardpfad:** bit-genauer Port **machbar und bereits gezeigt** (Prototyp). Aufwand für eine produktionsreife Fassung mit 4:2:2, ungeraden Breiten und Tests: 1–3 Tage [Schätzung].
- **Lanczos-Pfad:** bit-genau machbar, weil alles außer der Koeffizienten-Erzeugung Ganzzahlarithmetik ist. Aufwand ca. 2–4 Wochen für yuv420p/yuv422p 8 Bit → RGB24 [Schätzung].
  - Die Hauptarbeit steckt in `initFilter` samt Randfällen, im Slice- und Ringpuffer-Modell (das man in Rust vereinfachen kann) und in den Tests.
  - Risiko mittel: Viele kleine Rundungsdetails, Chroma-Positionen, `SWS_FULL_CHR_H_INT` bei ungerader Breite.
- **Verifikation:**
  1. Frame für Frame gegen `ffmpeg -cpuflags 0 ... -f framemd5`, bei gleichem YUV-Eingang (Rohframes aus ffmpeg). Korpus: Meta-Beispielvideos, Blender-Filme, eigene Testfälle mit ungeraden Größen, Full Range, BT.709, BT.2020, 4:2:2, `chroma_location`-Varianten und Interlaced.
  2. `tests/reference.rs` mit `THREATEXCHANGE_DIR` laufen lassen: ohne Downsample und mit 128×128.
  3. Die normierten Filtertabellen direkt gegen eine kleine C-Testhilfe vergleichen. Sie kann aus der LGPL-Quelle im Testverzeichnis kompiliert werden, alternativ sind die Tabellen per `-v debug` nicht zugänglich.

---

## 5. Zeitmessung

Testfilm `testdata/blender/tears_of_steel.mov`: 734 s, 1280×534, H.264 Main, 24 fps, 17 620 Frames, N = 24, also 735 Ausgabeframes.
- Jede Variante lief 3×, berichtet wird der **Median**. Last laut `/proc/loadavg` zu Beginn jedes Laufs: 8,5–18,7.
- Wegen der Fremdlast ist die **CPU-Zeit (user)** die belastbarere Größe. Sie schwankte über die drei Läufe um < 1 %.
- Skript: `/work/study/scripts/timing.sh`, Rohdaten: `/work/study/logs/timing.tsv`.

### 5.1 Ergebnisse [gemessen]

| # | Variante | Wanduhr Median (s) | user-CPU Median (s) | Load |
|---|---|---|---|---|
| i | `ffmpeg -cpuflags 0 -i F -map 0:v:0 -f null -` (Decode C) | 54,1 | 114,0 | 11–16 |
| ii | `ffmpeg -i F -map 0:v:0 -f null -` (Decode SIMD) | 30,4 | 46,7 | 16–17 |
| iii-C | Oxiframe-Kette (wie `ingest.rs`, PPM nach /dev/null) mit `-cpuflags 0` | 57,3 | 114,4 | 16–18 |
| iii-S | Oxiframe-Kette **ohne** `-cpuflags 0` | 29,9 | 47,4 | 16–17 |
| iv-C | nur Decode + `select` → rawvideo YUV, `-cpuflags 0` | 47,1 | 114,3 | 16–17 |
| iv-S | nur Decode + `select` → rawvideo YUV, SIMD | 26,7 | 47,1 | 17–19 |
| v | **SIMD-Decode + select → Pipe → zweites ffmpeg `-cpuflags 0` nur für scale/rgb24** | 27,8 | 48,4 | 17–18 |
| vi-C | Decode C, `-threads 1` | 123,7 | 113,5 | 12–17 |
| vi-S | Decode SIMD, `-threads 1` | 45,2 | 45,1 | 9–10 |

Die Varianten i und ii mappen nur den Videostrom (`-map 0:v:0`), damit die Audiodekodierung nicht mitgemessen wird.

Exakte Befehle von iii (Kette) und v (Pipe):
```
ffmpeg -v error -nostdin [-cpuflags 0] -i file:F -map 0:v:0 -fps_mode passthrough -enc_time_base -1 \
  -stats_enc_pre pts.txt -stats_enc_pre_fmt '{n} {pts} {tb}' \
  -vf "select='not(mod(n,24))',scale=iw:ih:flags=lanczos,format=rgb24" -f image2pipe -c:v ppm - > /dev/null

ffmpeg -v error -nostdin -i file:F -map 0:v:0 -fps_mode passthrough -vf "select='not(mod(n,24))'" \
  -f rawvideo -pix_fmt yuv420p - | ffmpeg -v error -nostdin -cpuflags 0 -f rawvideo -pix_fmt yuv420p \
  -s 1280x534 -i - -vf 'scale=iw:ih:flags=lanczos,format=rgb24' -f image2pipe -c:v ppm - > /dev/null
```

### 5.2 Auswertung

- **Kosten von `-cpuflags 0` insgesamt:** 114,4 − 47,4 = **67 s CPU je 12-min-Film**, Faktor **2,4**. Wanduhr 57 → 30 s, single-threaded 124 → 45 s, also Faktor 2,7.
- **Davon swscale:** Kette minus Decode+select = 114,4 − 114,3 ≈ 0,1 s (C) bzw. 47,4 − 47,1 ≈ 0,3 s (SIMD). Das liegt im Rauschen, **< 1 % der Laufzeit**.
  - Grund: Konvertiert werden nur 735 Frames, und der Standardpfad ist eine Tabellen-Nachschlage-Schleife.
  - Mit Downsample auf 128×128 wäre der Scaler etwas teurer, das wurde nicht gemessen. Bei ca. 1 Frame/s bleibt er aber nach aller Erfahrung klein [Schätzung].
- **Hypothese „Decoder schnell (SIMD) + eigener swscale-Port“:** **bestätigt.** Variante v (SIMD-Decoder, C-swscale in getrenntem Prozess) braucht 48,4 s CPU statt 114,4 s. Der gesamte Gewinn kommt vom Decoder.
- Ein Rust-swscale ist dafür nicht einmal nötig, die Pipe reicht. Der Rust-Port spart aber den zweiten Prozess und macht die Farbkonvertierung unabhängig von der ffmpeg-Version.
- **Ein reiner Rust-Decoder ohne SIMD** wäre bestenfalls so schnell wie heute der C-Pfad (Variante i), also **kein Geschwindigkeitsgewinn**. Sein Nutzen läge woanders: WASM, Sicherheit, keine Prozessabhängigkeit.

### 5.3 Bitgleichheit: SIMD-Dekodierung gegen `-cpuflags 0` [gemessen]

Skript `/work/study/scripts/md5cmp.sh`, Ausgabe `/work/study/logs/md5cmp.log`. Verglichen wird `-f framemd5`, eine md5 je dekodiertem Frame.

| Vergleich | Frames | abweichende Frames |
|---|---|---|
| `tears_of_steel.mov`, YUV aller Frames: SIMD gegen `-cpuflags 0` | 17 620 | **0** |
| `elephants_dream.mov`, YUV aller Frames: SIMD gegen `-cpuflags 0` | 15 294 | **0** |
| `tears_of_steel.mov`, RGB der Oxiframe-Kette (nativ 1280×534): SIMD gegen C | 735 | **735 (alle)** |
| `tears_of_steel.mov`, RGB der Kette mit `scale=128:128`: SIMD gegen C | 735 | 719 |
| Pipe-Variante v (SIMD-Decode → C-swscale) gegen Kette iii-C, md5 des ganzen RGB-Stroms | 735 | **0** (beide `1dc08e71…`) |
| eigener Minimal-Build a (ohne jeglichen Assembler, gcc 15 `-O3`) gegen System-ffmpeg `-cpuflags 0`, RGB-Kette | 735 | **0** |

Was daraus folgt:
- Der H.264-Decoder ist mit und ohne SIMD bitgleich. Das ist für einen normativ bit-exakten Codec zu erwarten, hier aber auf 32 914 Frames bestätigt.
- Die Abweichungen, die `-cpuflags 0` nötig machen, entstehen **ausschließlich in swscale**. Im nativen Fall passiert das im x86-`yuv2rgb`, beim Skalieren in den SIMD-Filtern und den anders ausgerichteten Filtertabellen (4.3).
- In diesem Film ist bei nativer Größe *kein einziger* Frame gleich. `docs/technik.md` nennt „ca. 40 %“; das hängt offenbar vom Material ab.
- Damit ist Variante v bzw. S1 (Abschnitt 7) **bitgleich zur heutigen Ausgabe und 2,4× günstiger**.

Einschränkung: Geprüft sind nur zwei H.264-Filme (Main Profile, progressiv). Für HEVC, VP9, Interlaced-Material und defekte Ströme ist das zu wiederholen. Fehlerverschleierung könnte theoretisch SIMD-abhängige DSP-Funktionen anders treffen [ungeprüft].

---

## 6. Teil B: vorhandene Rust-Crates

Quellen: crates.io-API, GitHub-API und README-Seiten, Recherche am 2026-12-14.
- Die Angaben zu Konformität und Bit-Exaktheit sind **[Fremdangabe]**.
- Selbst nachgeprüft habe ich nur Version, Datum, Downloads und Repository über die crates.io-API für `rust_h264`, `rusty_h264`, `rust_h265`, `oxideav-h264`, `openh264`, `rav1d`, `mp4parse` und `matroska-demuxer`.
- **Keiner der Decoder-Kandidaten wurde gebaut oder ausgeführt**, weil Fremdcode nicht ohne Freigabe ausgeführt werden sollte. Das ist der erste Schritt in Abschnitt 7.

### 6.1 Decoder

| Crate | Codec | Art | Lizenz | Letzte Version | Reife / Konformität | WASM |
|---|---|---|---|---|---|---|
| `rust_h264` (roticv) | H.264 Baseline–High 4:2:2, 8/10 Bit, CAVLC+CABAC, PAFF/MBAFF | pure Rust (SIMD-MC) | MIT/Apache-2.0 | 0.6.1 (2026-11-03), 112 k Downloads | laut README 199/204 JVT-Vektoren, „byte-identical to FFmpeg“; Repo seit 2026-02, 10 Sterne, KI-assistiert (CLAUDE.md) | `no_std`+`alloc` → plausibel, nicht erwähnt |
| `rusty_h264` | H.264 (Constrained Baseline, Main CABAC, High teilweise) | pure Rust, Kern `forbid(unsafe_code)` | BSD-2 | 0.17.4 (2026-11-23) | gegen openh264-Korpus, „pixel-exact vs ffmpeg“ für CABAC; pre-1.0 | nicht erwähnt |
| `oxideav-h264` | H.264 (Anspruch: alle Profile) | pure Rust, „no unsafe“ | MIT | 0.2.1 (2026-12-13) | 36 Fixtures, dünn belegt, 4 Sterne | nicht erwähnt |
| `wedeo` | H.264, VP9 | Rust-Neuschreibung *nach ffmpeg* | **LGPL-2.1+** | nicht auf crates.io | experimentell, „AI-written“, eigene `DIVERGENCES.md` | ja (laut README im Browser) |
| `rust_h265` (roticv) | HEVC Main/Main10/RExt | pure Rust | MIT/Apache-2.0 | 0.4.1 (2026-11-03) | laut README 147/147 HEVC_v1, byte-exakt zu ffmpeg; 1,5× langsamer als ffmpeg (8 Bit, ohne SIMD) | nicht erwähnt |
| `rusty_h265` | HEVC | pure Rust | Apache-2.0 | 1.0.0 (2026-12-05) | JCT-VC-Suites „gated“, ohne Zahlen | – |
| `openh264` | H.264 (laut Fremdangabe nur Constrained Baseline, nicht geprüft) | C++-Bindings (Cisco) | BSD-2 | 0.9.10 (2026-11-10), 3,1 M Downloads | etabliert | `wasm32-unknown-unknown` nicht unterstützt |
| `rav1d` | AV1 | c2rust-Port von dav1d (Rust + asm) | BSD-2 | 1.1.0 (2025-05-07), aktiv | produktionsreif, ca. 5 % langsamer als dav1d | nicht dokumentiert |
| `dav1d` | AV1 | C-Bindings | MIT | 0.12.1 | reif | nein |
| `image-webp` | VP8 (nur WebP-Keyframes) | pure Rust | MIT/Apache | 0.2.5 | reif für WebP, **kein Video-VP8** | ja |
| `zune-jpeg` | JPEG/MJPEG | pure Rust | MIT/Apache/Zlib | 0.5.15 | reif; bit-exakt zu ffmpegs MJPEG-Decoder? **nein, unwahrscheinlich** (andere IDCT) | ja |
| `cros-codecs` | H.264/HEVC/VP8/VP9/AV1 | nur Hardware (VA-API) | BSD-3 | 0.0.6 | keine Software-Dekodierung | nein |
| `ffmpeg-next`, `rsmpeg`, `video-rs` | alles | FFI zu libav* | Wrapper WTFPL/MIT, ffmpeg LGPL | aktiv | reif | nein |
| `nihav` | H.264, VP8 u. a. | pure Rust | unklar (AGPL/BSD widersprüchlich) | nicht auf crates.io | Hobbyprojekt | – |
| VP9, MPEG-4 Part 2, ProRes | – | **kein pure-Rust-Decoder gefunden** | | | | |

### 6.2 Demuxer

| Crate | Format | Lizenz | Letzte Version | Anmerkung |
|---|---|---|---|---|
| `mp4parse` (Mozilla) | MP4/MOV | MPL-2.0 | 0.17.0 (2023), Repo aktiv | in Firefox, nur Parser (Sample-Tabellen selbst auswerten) |
| `re_mp4` (Rerun) | MP4 | MIT | 0.6.0 (2026-11) | aktiver Fork von `mp4` |
| `mp4` (alfg) | MP4 | MIT | 0.14.0 (2023) | ungepflegt |
| `matroska-demuxer` | MKV/WebM | Zlib/MIT/Apache | 0.8.2 (2026-12-13) | aktiv |
| `mpeg2ts-reader` | MPEG-TS | MIT/Apache | 0.18.2 (2025) | Push-Parser |
| AVI | – | – | – | kein aktiver Rust-Demuxer gefunden (selbst schreiben: ca. 2 000 Zeilen in ffmpeg) |
| `symphonia` | MP4/MKV (Audio) | MPL-2.0 | 0.6.1 | Video-Tracks: unklar, experimentelle Flags |

Kritisch für Hash-Gleichheit sind **MOV-Edit-Lists**, CTTS/B-Frame-Reihenfolge und Zeitstempel. Hier weichen Demuxer erfahrungsgemäß von ffmpeg ab. Jeder Rust-Demuxer muss deshalb gegen `ffmpeg -f framemd5` (Frame-Zahl, PTS) geprüft werden.

### 6.3 Grundsätzliches zur Bit-Exaktheit von Decodern [gelesen/Fachwissen]

H.264, HEVC, VP8, VP9 und AV1 sind **normativ bit-exakt**: Jeder konforme Decoder muss für einen gültigen Strom dieselben YUV-Frames liefern. Gleichheit mit ffmpeg ist für korrekte Ströme also erreichbar und prüfbar.

Abweichungen sind zu erwarten bei:
- defekten Strömen (Fehlerverschleierung),
- fehlenden Referenzen am Anfang (offene GOPs, ffmpeg gibt teils graue oder verschleierte Frames aus),
- Ausgabereihenfolge und Verzögerung,
- Cropping und Rotation.

MPEG-4 Part 2 und MJPEG haben dagegen **keine** bit-exakte IDCT-Vorgabe. Bitgleichheit mit ffmpeg erfordert dort dieselbe IDCT-Implementierung.

---

## 7. Bewertung und Empfehlung

### 7.1 Optionen

Aufwände sind **grobe Schätzungen** für eine Person mit Rust- und Codec-Kenntnis bzw. Entwickler-Agents mit Review.

| Option | Aufwand | Risiko | Geschwindigkeit | WASM | Hash-Stabilität | Sicherheit | Lizenzfolge |
|---|---|---|---|---|---|---|---|
| **S1: Status quo + SIMD-Decoder + Rust-`yuv2rgb` (Standardpfad), Rückfall `-cpuflags 0`** | 2–5 Tage | niedrig (Prototyp bit-genau) | **CPU −58 %** (114 → ca. 48 s/Film) | nein | gleich (Abschnitt 5.3), Farbkonvertierung ffmpeg-unabhängig | wie heute (ffmpeg-Prozess) | Port aus LGPL-Code → Modul LGPL-2.1+ (oder Clean-Room aus Formeln) |
| S2: dazu Rust-Port des Lanczos-Scalers | +2–4 Wochen | mittel (FP, Randfälle) | kaum zusätzlich | Voraussetzung für WASM | bessere Kontrolle über `--downsample` | – | LGPL-2.1+ |
| B1: vorhandene Rust-Crates (`rust_h264` o. ä. + `mp4parse`/`re_mp4` + `matroska-demuxer`) | Evaluation 1–2 Wochen, Integration H.264+MP4/MKV 3–6 Wochen | **hoch** (junge Projekte, Bus-Faktor 1, KI-generiert, Edit-Lists) | unbekannt, laut Eigenangabe nahe ffmpeg mit SIMD | **ja** (pure Rust) | nur nach Verifikation; Abweichungen bei defekten Strömen wahrscheinlich | besser (wenig/kein unsafe, aber kaum gefuzzt) | MIT/Apache/BSD → frei |
| ffmpeg-next in-process | 1–2 Wochen | niedrig–mittel (Build, Versionen) | wie S1, spart Prozess und PPM-Kopie | nein | wie heute | schlechter (C im eigenen Prozess) | dynamisch gegen LGPL-ffmpeg: unkritisch, statisch: LGPL-Pflichten |
| A1: c2rust-Transpilat H.264+MOV | Tage bis Wochen (nach Installation von LLVM-Dev-Paketen) | mittel | wie `-cpuflags 0` (ohne asm) = **langsamer** als S1 | eingeschränkt (libc/pthread) | gleich (gleicher Code) | kaum besser (≈100 % unsafe) | LGPL-2.1+ |
| A2: c2rust + Refactoring zu sicherem Rust (rav1d-Modell) | **2–4 Personenjahre** für H.264+MOV, je weiterem Codec +0,5–1 PJ | hoch (Erfahrung rav1d: 3× über Plan) | ohne SIMD-Port wie C-Pfad | ja | gleich | gut | LGPL-2.1+ |
| A3: Handport aus ffmpeg | wie A2 oder mehr | hoch | – | ja | gleich, wenn korrekt | gut | LGPL-2.1+ |

### 7.2 Empfohlene Reihenfolge mit Abbruchkriterien

**Schritt 1: Schnellgewinn S1** (sofort, unabhängig von allem Weiteren)
1. Neues Modul `src/yuv2rgb.rs`: Port von `ff_yuv2rgb_c_init_tables` (24 bpp) + `yuv2rgb_c_24_rgb` / `yuv422p_rgb24_c`. Vorlage ist `/work/study/yuv2rgb-proto/src/main.rs`.
2. `ingest.rs`: Läuft ffmpeg **ohne** `-cpuflags 0` und mit `-vf select=...` sowie `-f rawvideo`, darf es Frames **nur im nativen Format** liefern.
   - Pixelformat, `color_space`, `color_range`, Breite und Höhe vorher per `ffprobe` holen. Das muss aus dem *dekodierten* Frame kommen, Stream-Metadaten genügen nicht. Alternativ `-f nut`/`-f yuv4mpegpipe`; Y4M trägt Farbraumangaben nur eingeschränkt.
   - Nur bei `yuv420p`/`yuvj420p`/`yuv422p`, gerader Höhe, gerader Breite und ohne Downsample den Rust-Pfad nutzen, sonst die bisherige `-cpuflags 0`-Kette.
   - **Achtung:** Ohne `scale` im Filtergraphen fügt ffmpeg bei Formatwechsel mitten im Strom automatisch einen Scaler ein (SIMD!). Mit `-autoscale 0` verhindern oder abfangen.
3. Abnahme: `tests/reference.rs` (Meta-Referenz) und framemd5-Vergleich der RGB-Ausgabe gegen die alte Kette auf allen Blender-Filmen und `testdata/*`. Hinzu kommt ein Test für Full Range/BT.709 (z. B. `full709.mp4`, Erzeugung siehe Anhang).
4. **Abbruchkriterium:** Bisher sind SIMD-YUV und C-YUV auf 2 Filmen gleich. Taucht im Korpus auch nur ein Film mit SIMD-YUV ≠ C-YUV auf, gilt die SIMD-Dekodierung nur für die Codecs, die auf dem Korpus bestätigt sind (zuerst H.264); sonst wird sie verworfen. Siehe 5.3.
   - Zwischenstufe ohne Rust-Code: Variante v (zwei ffmpeg-Prozesse) ist bereits gemessen bitgleich.

**Schritt 2: Evaluationsgerüst für native Decoder** (B1, 1–2 Wochen, vor jeder Portierungsentscheidung)
1. Kleines separates Crate `oxiframe-decode-eval` (eigenes Repo/Workspace-Member, eigenes Target-Dir). Es nimmt eine Videodatei, dekodiert mit Kandidat X und schreibt eine framemd5-kompatible Liste (Frame-Nr., PTS, md5 von YUV).
2. Kandidaten: `rust_h264`, `rusty_h264`, `oxideav-h264`; Demuxer `re_mp4`/`mp4parse`, `matroska-demuxer`.
3. Korpus:
   - JVT-Konformitätsvektoren (über `fluster` herunterladbar; ITU-T-Lizenz prüfen),
   - Blender-Filme, `testdata/corpus`, Meta-Beispielvideos,
   - absichtlich beschädigte Dateien (abgeschnitten, Bitfehler).
4. Messen: Anteil bitgleicher Frames, Frame-Zahl und PTS-Gleichheit, Geschwindigkeit (CPU-s je Film gegen ffmpeg SIMD), Panics und Hänger beim Fuzzing (`cargo fuzz`, 1 h je Kandidat), Zahl der `unsafe`-Blöcke (`cargo geiger`), Build für `wasm32-unknown-unknown`.
5. **Abbruchkriterium:** Kein Kandidat erreicht 100 % bitgleiche Frames auf den gültigen Blender- und Corpus-Filmen, oder er ist > 2× langsamer als ffmpeg SIMD. Dann B1 zurückstellen und in 6–12 Monaten neu prüfen.

**Schritt 3: Pilot** (nur wenn Schritt 2 positiv)
- H.264 + MP4/MOV + MKV über den besten Kandidaten hinter einem Cargo-Feature `native-decode`.
- ffmpeg bleibt als Rückfall für alle anderen Codecs und für Dateien, bei denen der native Decoder Fehler meldet.
- Autorotate, Container-Cropping, Edit-Lists und PTS (`best_effort_timestamp`) gezielt nachbauen und testen (Abschnitt 2.6).

**Schritt 4: optional S2 (Lanczos-Port)**, wenn `--downsample` oder WASM gebraucht wird.
- Zuerst die Filtertabellen (int16) gegen C testen (4.4 a), dann die Pipeline.
- Abbruch, wenn nach 4 Wochen Bit-Gleichheit auf dem Korpus nicht erreicht ist.

**Schritt 5: Teil A (c2rust/Handport)** nur, wenn
- (a) Schritt 2 negativ ist **und**
- (b) WASM oder „kein C im Prozess“ eine harte Anforderung ist **und**
- (c) Budget im Personenjahr-Bereich vorhanden ist.

Vorher: LLVM-Dev-Pakete in einem Container installieren, `compile_commands.json` aus `make -n V=1` erzeugen, `h264_cavlc.c`/`h264pred.c`/`yuv2rgb.c` transpilieren und unsafe-Anteil sowie Lesbarkeit beurteilen. Das ist ein Experiment von 1–2 Tagen.

### 7.3 Konkrete erste Aufträge für Entwickler-Agents

1. **Agent „yuv2rgb“ (Sonnet):** `src/yuv2rgb.rs` aus dem Prototyp mit Unit-Tests: Tabellenwerte für BT.601/709/2020 × limited/full gegen fest eingetragene Referenz-md5. Integrationstest gegen `ffmpeg -cpuflags 0` auf `testdata/orig.mp4` und einer Full-Range-Datei. Kein Eingriff in `ingest.rs`.
2. **Agent „ingest-simd“ (Sonnet):** Umbau von `ingest.rs` gemäß 7.2/1.2 mit Rückfallpfad und Formatprüfung je Frame. Abnahme mit `tests/reference.rs` und framemd5 gegen die alte Kette. Danach Zeitmessung wie in Abschnitt 5.
3. **Agent „decode-eval“ (Opus für Konzept, Sonnet für Umsetzung):** Evaluationsgerüst aus 7.2/2 in einem separaten Verzeichnis. Fremd-Crates erst nach Freigabe durch den Nutzer bauen und ausführen.

### 7.4 Offene Entscheidungen für den Nutzer

1. **Lizenz von Oxiframe:** Soll Oxiframe frei von LGPL-Code bleiben?
   - Wenn ja: den yuv2rgb-Port als „Clean-Room“ aus den dokumentierten Formeln schreiben (die Tabellenkonstruktion ist kurz, aber eng an ffmpeg angelehnt; Abgrenzung juristisch prüfen) oder als separates LGPL-Crate auslagern.
   - Jeder Port aus ffmpeg-Code ist LGPL-2.1+.
2. **Priorität der Formate:** Welche Codecs und Container kommen im Zielkorpus tatsächlich vor? Empfehlung: zuerst `ffprobe` über den Korpus und die Verteilung zählen. Wahrscheinlich H.264 > HEVC > VP9/AV1 > Rest [Schätzung].
3. **Ist WASM ein Ziel?** Nur dann lohnen S2 und B1/A2 über den Geschwindigkeitsgewinn hinaus.
4. **Freigabe zum Bauen und Ausführen fremder Rust-Decoder-Crates** (Schritt 2) und ggf. zur Installation von LLVM-Dev-Paketen bzw. eines Containers für c2rust.
5. **Toleranz:** Müssen Hashes bitgleich zu Metas Referenz bleiben, oder genügt Gleichheit innerhalb von Oxiframe?
   - Im zweiten Fall könnte man die Farbkonvertierung frei wählen, z. B. eine eigene, dokumentierte Fixpunkt-Formel.
   - Dann würden alte Indizes ungültig.

---

## 8. Was nicht möglich war bzw. ungeprüft blieb

- **c2rust:** nicht installierbar ohne Systempakete (3.1). Keine Transpilation, kein gemessener unsafe-Anteil, keine Aussage „kompiliert“.
- **Rust-Decoder-Crates:** nicht gebaut oder ausgeführt (Fremdcode). Konformitätsangaben ungeprüft.
- **Lanczos-Pfad:** Nur die Koeffizienten-Rohwerte wurden verglichen, keine vollständige Portierung. Die Wirkung der Rohwert-Abweichungen auf die int16-Tabellen ist geschätzt, nicht gemessen.
- **Zeit für `--downsample 128`** wurde nicht gemessen. Ebenso nicht Filme mit anderen Codecs (HEVC, VP9, AV1).
- **Bitgleichheit SIMD/C** wurde nur für die in 5.3 genannten Filme geprüft, alle H.264. Für andere Decoder (HEVC, VP9) ist das zu wiederholen. Deren SIMD-Pfade sind ebenfalls normativ bit-exakt, aber Fehlerverschleierung u. Ä. können abweichen.
- `tokei` war nicht vorhanden. Gezählt wurde mit `wc -l` inkl. Kommentaren.

---

## 9. Quellen

**ffmpeg**
- Quellcode `https://github.com/FFmpeg/FFmpeg`, Tag `n8.1.2` (`38b88335f99e76ed89ff3c93f877fdefce736c13`)
- Dateien: `libswscale/{graph.c,utils.c,yuv2rgb.c,swscale_unscaled.c,swscale.c,output.c}`, `libavcodec/av1dec.c`, `fftools/ffmpeg_{demux,filter,enc,opt}.c`

**c2rust und rav1d**
- c2rust 0.22.1 (crates.io), Build-Skript `c2rust-ast-exporter/build.rs`
- rav1d: https://github.com/memorysafety/rav1d
- https://memorysafety.org/blog/porting-c-to-rust-for-av1
- https://memorysafety.org/blog/rav1d-performance-optimization
- https://www.memorysafety.org/blog/rav1d-perf-bounty/
- https://www.infoq.com/news/2024/10/porting-av1-decoder-rust

**Decoder-Crates**
- https://github.com/roticv/rust_h264
- https://github.com/roticv/rust_h265
- https://docs.rs/rusty_h264
- https://docs.rs/rusty_h265
- https://github.com/OxideAV/oxideav-h264
- https://github.com/sharifhsn/wedeo
- https://github.com/ralfbiedert/openh264-rs
- https://github.com/chromeos/cros-codecs
- https://github.com/image-rs/image-webp
- https://codecs.multimedia.cx/2023/11/nihav-nothing-left-to-do/
- https://openhub.net/p/nihav

**Demuxer und Farb/Skalierungs-Crates**
- https://github.com/mozilla/mp4parse-rust
- https://github.com/pdeljanov/Symphonia
- https://github.com/awxkee/pic-scale
- https://github.com/awxkee/yuvutils-rs

**crates.io-API**
- `https://crates.io/api/v1/crates/<name>` für alle genannten Crates (Versionen, Daten, Downloads)

---

## Anhang: Befehle

```
# Quellcode
git clone --depth 1 --branch n8.1.2 https://github.com/FFmpeg/FFmpeg.git /work/study/ffmpeg-src
# Minimal-Builds (out-of-tree)
cd /work/study/build-a && /work/study/ffmpeg-src/configure <Optionen aus 2.1> && nice make -j3
/work/study/scripts/build-bc.sh          # base und b
/work/study/scripts/deps.sh <build>      # Liste aller eingebundenen Quell-/Headerdateien
# Prototyp-Vergleich (Beispiel sintel)
ffmpeg -v error -nostdin -cpuflags 0 -i file:sintel.mkv -map 0:v:0 -fps_mode passthrough -frames:v 60 \
  -vf "select='not(mod(n,24))'" -f rawvideo -pix_fmt yuv420p - | yuv2rgb-proto 1920 818 1 0 | md5sum
ffmpeg -v error -nostdin -cpuflags 0 -i file:sintel.mkv -map 0:v:0 -fps_mode passthrough -frames:v 60 \
  -vf "select='not(mod(n,24))',scale=iw:ih:flags=lanczos,format=rgb24" -f rawvideo - | md5sum
# Full-Range-Testdatei
ffmpeg -i orig.mp4 -t 4 -an -vf "scale=out_range=full,format=yuvj420p" -colorspace bt709 -color_range pc \
  -c:v libx264 -crf 20 full709.mp4
# Gleitkomma-Vergleich
/work/study/proto-target/release/fpcheck
# Zeitmessung / Bitgleichheit
/work/study/scripts/timing.sh ; /work/study/scripts/md5cmp.sh
# Minimal-Build gegen System-ffmpeg: Build a kennt das pipe-Protokoll nicht, daher framemd5 in eine Datei
/work/study/build-a/ffmpeg -v error -nostdin -i file:tears_of_steel.mov -map 0:v:0 -fps_mode passthrough \
  -vf "select='not(mod(n,24))',scale=iw:ih:flags=lanczos,format=rgb24" -f framemd5 file:mini.framemd5
```
