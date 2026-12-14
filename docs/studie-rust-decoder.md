# Studie Schritt 2: Reine Rust-Videodecoder gegen ffmpeg

Stand 2026-12-14. Fortsetzung von `docs/studie-ffmpeg-rust.md` (Abschnitte 5 bis 7, Evaluationsgerüst 7.2/2).
Alles unter `/work/study/decoders/` gebaut und gemessen. Rohdaten und Logs: `/work/study/decoders/logs/`.
Im Repo wurde nur dieser Bericht angelegt.

## 0. Kurzfassung

Kein Kandidat erfüllt das Abbruchkriterium der Studie (100 % bitgleich **und** nicht mehr als 2× langsamer als ffmpeg SIMD).

- **Bitgleichheit** ist für H.264 sehr gut erreichbar. `rust_h264` dekodiert 189 von 195 JVT-Vektoren bitgleich zu ffmpeg. Die 6 Ausnahmen sind FMO und SP-Slices (Ablehnung mit Fehlermeldung, ffmpeg kann FMO ebenfalls nicht). Auf allen 6 echten Ausschnitten (Blender, `orig`, `crop`) ist die Ausgabe 100 % bitgleich.
- **Geschwindigkeit** (einzelner Thread, CPU-Zeit, Median aus 3): `rust_h264` braucht 1,4 bis 2,1× so lange wie ffmpeg `-cpuflags 0`, aber **2,5 bis 4,4× so lange wie ffmpeg mit SIMD**. Das SIMD-Kriterium (Studie 7.2) ist klar verfehlt. Das 2×-Kriterium gegen `-cpuflags 0` ist knapp (Elephants Dream 2,09×).
- **Robustheit**: 1 000 verstümmelte Eingaben über alle Kandidaten, kein Panic, Absturz oder Hänger.
- **WASM**: `rust_h264`, `rust_h265` und `oxideav-h264` kompilieren für `wasm32-unknown-unknown` (0,9 bis 1,1 MB). **Nicht ausgeführt** (kein WASM-Laufzeitsystem vorhanden).
- **HEVC**: `rust_h265` 173 von 188 FATE-Vektoren bitgleich; Rest unterstützte Formate (4:2:2) oder Ausgabeverhalten bei Sonderfällen. Geschwindigkeit nur an einem winzigen Clip gemessen (ungenügend).
- **Empfehlung**: Nicht als Ersatz für ffmpeg empfehlenswert. Ein Pilot hinter Feature-Flag ist technisch möglich (nur für WASM sinnvoll). Für den nativen Pfad bringt er keinen Geschwindigkeitsgewinn gegenüber Schritt S1 (ffmpeg SIMD plus Rust-`yuv.rs`). Einzelheiten in Abschnitt 6.

## 1. Kandidaten und Sichtung

Verifiziert am 2026-12-14 über die crates.io-API und die GitHub-API.

| Crate | Version | Lizenz | Repo (Sterne, erstellt, letzter Push) | Downloads | Codec |
|---|---|---|---|---|---|
| `rust_h264` | 0.6.1 (2026-11-03) | MIT/Apache-2.0 | roticv/rust_h264 (10, 2026-02, 2026-12-02) | 113 k | H.264 |
| `rust_h265` | 0.4.1 (2026-11-03) | MIT/Apache-2.0 | roticv/rust_h265 (10, 2026-04, 2026-11-12) | 995 k | HEVC |
| `rusty_h264` (+ `-decoder`, `-common`) | 0.17.4 (2026-11-23) | BSD-2 | remade-with-rust/rusty_h264 (16, 2026-06, 2026-12-05) | 45 k | H.264 |
| `oxideav-h264` (zusätzlich gefunden) | 0.2.1 (2026-12-13) | MIT | OxideAV/oxideav-h264 (4, 2026-04, 2026-12-13) | 21 k | H.264 |
| `rusty_h265` 1.0.0, `oxideav-h265` 0.0.20, `wedeo` 0.2.0 | | | nur Metadaten geprüft, **nicht gebaut** (Zeit) | | |
| `openh264`, `ffmpeg-next` | | | nur Referenz, keine reinen Rust-Decoder | | |

Sichtung vor dem Bauen (Quellen in `/work/study/decoders/src/`, Download per crates.io-API):

| Crate | Quellzeilen | `unsafe` (Schlüsselwort, ohne Kommentare) | build.rs | Abhängigkeiten | verdächtige Aufrufe | Befund |
|---|---|---|---|---|---|---|
| `rust_h264` | 28 937 | 60 (SIMD-Kerne `simd/x86.rs` 30, `neon.rs` 20, `once.rs`, `picture_sync.rs`, `dpb.rs`) | keine | keine (Default) | `std::fs`/`include_bytes` nur in `#[cfg(test)]` | unbedenklich |
| `rust_h265` | 27 113 | 40 (`cu_tree.rs`, `shared.rs` für Threads) | keine | keine | `include_bytes` nur in Tests | unbedenklich |
| `rusty_h264-decoder`/`-common` | 18 870 / 15 517 | 0 / 10 | `-common/build.rs` setzt nur cfg-Flags | `bytemuck`, `once_cell`, `wide`, `safe_arch`, `rusty_h264-accel` (9 000 Z., 273 `unsafe`, liest Env-Variablen `RFF_*` für Ablationen) | keine Prozess-/Netzaufrufe | Standard-Features ziehen zusätzlich `rusty_alloc` (globaler Allocator, 795 `unsafe`, `process::abort`). **Deshalb deaktiviert** (`default-features=false`, Features `std`,`asm`). Gebaut ohne `rusty_alloc` |
| `oxideav-h264` | 150 579 | 0 | keine | `oxideav-core` 0.1.44 (26 k Z., 11 `unsafe`), `thiserror`, `serde_json`, `bytemuck`, Proc-Macros (`syn`, `quote`) | keine | unbedenklich |

Rest der Sicherheitsvorgaben: `cargo fetch` mit eigenem `CARGO_HOME=/work/study/decoders/cargo-home`, danach `cargo build --offline`, `CARGO_BUILD_JOBS=2`, je Crate eigenes `CARGO_TARGET_DIR`. Ausführung nur mit `env -i`, `ulimit -v 4000000 -t 600`, `unshare -rn` (kein Netz).
Dabei fiel auf: `rust_h264` hat intern `x86`-SIMD (SSE2/SSSE3/AVX2 per `std::arch`, zur Laufzeit erkannt). Es ist rein Rust, aber nicht SIMD-frei.

## 2. Testmaterial

- **H.264-Konformanz**: FATE-Suite `h264-conformance` (137 Dateien) plus `FRext/` (58 Dateien) = **195 Vektoren** (Baseline/Main/High, CAVLC/CABAC, PAFF/MBAFF/Field, Multi-Ref, B, 8×8, Gewichtung, High 10, 4:2:2, PCM, FMO/SP). Referenz je Vektor: `ffmpeg -f h264 -i V -an -noautoscale -fps_mode passthrough -threads 1 [-pix_fmt natives] -f rawvideo`.
- **HEVC-Konformanz**: FATE `hevc-conformance`, 188 Dateien `.bit`/`.bin`.
- **Echte Ausschnitte** (je 60 s ab 120 s, `-c copy`, Annex-B): `tears_of_steel`, `big_buck_bunny`, `sintel` (alle H.264), `elephants_dream`, dazu ganz `orig.mp4` und `crop.mp4` (H.264) und `reenc.mkv` (HEVC, als `reenc.h265`).
- Vergleich je Frame (Frames A/B, abweichende Frames, erste Abweichung, maximale Pixelabweichung): `tools/src/yuvcmp.rs`. Ausgabe der Decoder: Display-Order, mit Cropping, natives Pixelformat (10 Bit als 16 Bit little-endian).

## 3. Bitgleichheit

### 3.1 H.264, JVT-Vektoren (195)

| Kandidat | bestanden | fehlgeschlagen | Bemerkung |
|---|---|---|---|
| `rust_h264` | **189** | 6 | FM1_BT_B, FM1_FT_E, FM2_SVA_B, FM2_SVA_C (FMO) und sp1_bt_a, sp2_bt_b (SP): Fehlermeldung `Unsupported`, kein falsches Bild. ffmpeg selbst kann FMO nicht (Referenz leer/unbrauchbar) |
| `oxideav-h264` | 181 | 14 | Streit mit ffmpeg: CAMACI3_Sony_C, CAPCM1_Sand_E, CAPM3_Sony_D, slice2_field_aurora4, HCAFR2/3_HHI, HPCAMOLQ_BRCM_B, HPCVMOLQ_BRCM_B (diese zwei: 67 statt 66 Frames, vermutlich Ausgabelogik), dazu FMO (4) und SP (2). Ursache nicht untersucht |
| `rusty_h264` | 84 | 111 | Lehnt Interlace (PAFF/MBAFF, 70 Vektoren), 4:2:2, 10 Bit, FMO, SP ab. Liefert außerdem **stillschweigend falsche Bilder** (CAPCM1, CAPM3, HCMP1_HHI_A, HCAFR2/3, FRExt_MMCO4_Sony_B, HPCAQ2LQ) und kein Cropping (CVFC1_Sony_C) |

Auffällig: CAPCM1_Sand_E und CAPM3_Sony_D weichen bei `oxideav-h264` und `rusty_h264` gleich ab (gleiche Zahl abweichender Frames), bei `rust_h264` nicht. Ob ffmpeg und `rust_h264` oder die beiden anderen falsch liegen, wurde nicht geprüft (kein JVT-Referen-YUV).

Alle Details: `logs/conf-<kandidat>.tsv`.

### 3.2 H.264, echte Ausschnitte

| Clip | Frames | rust_h264 | oxideav-h264 |
|---|---|---|---|
| tears_of_steel-60s | 1449 | bitgleich | bitgleich |
| big_buck_bunny-60s | 1902 | bitgleich | nicht geprüft |
| sintel-60s | 1487 | bitgleich | nicht geprüft |
| elephants_dream-60s (720×406 gecroppt) | 1421 | bitgleich | bitgleich |
| orig.h264 | 500 | bitgleich | bitgleich |
| crop.h264 | 500 | bitgleich | bitgleich |

### 3.3 HEVC (`rust_h265`)

173 von 188 bitgleich zu ffmpeg. Die 15 Abweichungen:

- 4:2:2 und Range-Extensions (`Main_422_10_A/B`, `IPCM_A_RExt`, `ADJUST_IPRED_ANGLE_A_RExt`, `PERSIST_RPARAM_A_RExt_Sony_1`): vom Crate als `Unsupported` abgewiesen (dokumentiert).
- `ENTP_A/B_LG`, `EXT_A_ericsson_3`, `PS_A_VIDYO_3`: Sonderfälle (Entropy-Slices, Erweiterungs-Bits, Parametersätze). Ursache nicht untersucht.
- `NUT_A_ericsson_4/5`, `RPS_D_ericsson_5/6`: Frame-Anzahl weicht ab (34 statt 32, 68 statt 33): Handhabung nicht auszugebender Bilder anders als ffmpeg.
- `TSKIP_A_MS_2`: 14 von 17 Frames falsch (`_3` ist in Ordnung). `TSUNEQBD_A_MAIN10`: ffmpeg liefert nichts (ungleiche Bittiefe), rust_h265 dekodiert.
- `reenc.mkv` (HEVC, 320×180, 500 Frames): bitgleich.

## 4. Geschwindigkeit

Methode: `bench.sh`. 3 Läufe je Variante, Median, Ausgabe als rohes YUV nach `/dev/null` für alle Varianten, `/usr/bin/time`. Die Maschine war fremdbelastet (load1 1,5 bis 3,7 zu Beginn der Läufe, 6 Kerne), die CPU-Zeit (user) ist daher belastbarer als die Wanduhr. Alle Zahlen in Sekunden; `t1` einzelner Thread, `t4` 4 Threads, `mt` ffmpeg-Standard (alle Kerne).

| Clip (Frames) | ffmpeg C t1 | ffmpeg SIMD t1 | ffmpeg SIMD mt | rust_h264 t1 | rust_h264 t4 | oxideav t1 | oxideav t4 |
|---|---|---|---|---|---|---|---|
| tears_of_steel 1280×534 (1449), user | 8,82 | 3,90 | 4,29 | 17,01 | 19,19 | 26,93 | 32,86 |
| wall | 8,32 | 3,43 | 1,10 | 17,36 | 7,03 | 27,07 | 7,83 |
| big_buck_bunny 1080p (1902), user | 16,69 | 9,28 | 11,73 | 29,89 | 33,69 | 49,56 | 64,85 |
| wall | 14,78 | 7,19 | 2,88 | 30,16 | 13,69 | 50,55 | 15,36 |
| sintel 1920×818 (1487), user | 19,73 | 11,85 | 13,21 | 34,96 | 38,70 | 56,33 | 67,89 |
| wall | 18,61 | 10,66 | 3,16 | 35,13 | 16,58 | 56,84 | 15,48 |
| elephants_dream 720×406 (1421), user | 3,39 | 1,64 | 1,86 | 7,07 | 8,48 | 12,01 | 14,90 |
| wall | 3,23 | 1,47 | 0,57 | 8,34 | 3,44 | 12,05 | 3,62 |
| orig 640×360 (500), user | 1,13 | 0,67 | 0,75 | 1,69 | 1,91 | 2,83 | 3,47 |
| crop 384×216 (500), user | 0,51 | 0,32 | 0,36 | 0,74 | 0,87 | 1,18 | 1,45 |

Verhältnis der CPU-Zeit, einzelner Thread:

| Clip | rust_h264 / ffmpeg C | rust_h264 / ffmpeg SIMD | oxideav / ffmpeg C | oxideav / ffmpeg SIMD |
|---|---|---|---|---|
| tears_of_steel | 1,93 | 4,36 | 3,05 | 6,9 |
| big_buck_bunny | 1,79 | 3,22 | 2,97 | 5,3 |
| sintel | 1,77 | 2,95 | 2,85 | 4,8 |
| elephants_dream | 2,09 | 4,31 | 3,54 | 7,3 |
| orig | 1,50 | 2,52 | 2,50 | 4,2 |
| crop | 1,45 | 2,31 | 2,31 | 3,7 |

Mit Threads: `rust_h264 t4` erreicht 7,0 s Wanduhr gegen 1,10 s für ffmpeg (alle 6 Kerne) bei tears_of_steel, also 2,6× bis 6,4× langsamer als ffmpeg mit Threads. Reale Beschleunigung durch Threads bei `rust_h264`: 2,0 bis 2,5×.

Speicher (maxrss): `rust_h264` 59 bis 142 MB (t1), 79 bis 205 MB (t4); ffmpeg 65 bis 101 MB. Kein Auffälliges.

HEVC (nur `reenc.h265`, 320×180, 500 Frames, user): ffmpeg C 0,40 s, ffmpeg SIMD 0,16 s, `rust_h265` 0,29 s. Also 0,7× von C, 1,8× von SIMD. Zu klein, um das Verhältnis auf großem Material zu belegen. Die README nennt 1,5 bis 1,6× langsamer als ffmpeg (8 Bit, einzelner Thread) auf 1080p. Nicht nachgemessen.

## 5. Robustheit und WASM

**Fuzzing** (kein `cargo-fuzz`, offline nicht verfügbar): `tools/src/mutate.rs` verstümmelt deterministisch per Seed (Bit-Flips, Abschneiden, Nullbereich, Zufallsbytes). Je Lauf `ulimit -v 4000000 -t 30`, `timeout 40`, ohne Netz. Release-Build, keine Überlaufprüfung. Kategorien: ok (Exit 0), panic (101), hang, abort, segv.

| Kandidat | Eingabe | Läufe | ok | Panic/Abort/Segv/Hänger |
|---|---|---|---|---|
| rust_h264 (t1) | CABA3_TOSHIBA_E | 200 | 200 | 0 |
| rust_h264 (t1) | CAMA3_Sand_E (MBAFF) | 200 | 200 | 0 |
| rust_h264 (4 Threads) | CAMA3_Sand_E | 100 | 100 | 0 |
| oxideav-h264 (t1) | CABA3_TOSHIBA_E | 200 | 200 | 0 |
| oxideav-h264 (t1) | CAMA3_Sand_E | 200 | 200 | 0 |
| oxideav-h264 (4 Threads) | CAMA3_Sand_E | 100 | 100 | 0 |
| rust_h265 (t1) | WPP_A_ericsson_MAIN_2 | 200 | 200 | 0 |
| rust_h265 (4 Threads) | WPP_A_ericsson_MAIN_2 | 100 | 100 | 0 |

Einschränkung: Ein Lauf zählt als ok, auch wenn der Decoder intern Fehler meldet. Der erste geplante h265-Lauf (AMP_A_Samsung_6, großes Bild) wurde wegen Laufzeit abgebrochen. `rusty_h264` nicht gefuzzt (ausgeschieden). Die Crates bringen selbst Fuzz-Regressionstests mit (`rust_h264`: `test_fuzz_regression_*`, `oxideav-h264`: `fuzz_oracle_regressions`).
Nicht geprüft: Verhalten der Verschleierung. Bei kaputten Strömen weicht die Ausgabe wahrscheinlich von ffmpeg ab (Studie 6.3).

**WASM** (`cargo build --offline --target wasm32-unknown-unknown --release`, `cdylib`-Wrapper mit `lto=true`; Wrapper `wasm-h264/`, `wasm-h265/`, `wasm-oxideav/`):

| Crate | kompiliert | Größe | ausgeführt |
|---|---|---|---|
| rust_h264 | ja | 945 028 B | nein |
| rust_h265 | ja | 906 586 B | nein |
| oxideav-h264 (mit `oxideav-core`) | ja | 1 146 933 B | nein |
| rusty_h264 | nicht versucht | | |

In WASM entfällt bei `rust_h264` die x86-SIMD (Rückfall auf Skalar), Threads sind dort nicht nutzbar. Die WASM-Geschwindigkeit ist deshalb ungeprüft und nach der nativen Messung eher schlechter als nativ ohne SIMD.

## 6. Bewertung gegen das Abbruchkriterium

Kriterium (Studie 7.2/2): Kein Kandidat darf unter 100 % bitgleiche Frames auf gültigen Filmen liegen, oder >2× langsamer als ffmpeg SIMD sein.

| Frage | rust_h264 | rust_h265 | oxideav-h264 | rusty_h264 |
|---|---|---|---|---|
| (a) bitgleich auf den echten Filmen | ja (6 von 6) | ja (1 Clip, klein) | ja (4 von 4 geprüft) | nicht geprüft |
| (a) JVT/FATE-Vektoren | 189/195 (Rest FMO/SP, von ffmpeg nicht unterstützt bzw. abgelehnt) | 173/188 | 181/195 | 84/195, teils stillschweigend falsch |
| (b) ≤2× gegen ffmpeg `-cpuflags 0` | knapp: 1,45 bis 2,09 | n. g. | nein (2,3 bis 3,5) | n. g. |
| (b) ≤2× gegen ffmpeg SIMD | **nein: 2,3 bis 4,4** | wahrscheinlich nein (1,8× auf Mini-Clip, README 1,5 bis 1,6×) | **nein: 3,7 bis 7,3** | n. g. |
| (c) Fuzzing | 300 Läufe, sauber | 300 Läufe, sauber | 500 Läufe, sauber | nicht geprüft |
| (d) WASM | kompiliert | kompiliert | kompiliert | nicht versucht |

**Ergebnis: Abbruchkriterium greift (Geschwindigkeit gegen ffmpeg SIMD).** Auch gegen ffmpeg ohne SIMD ist `rust_h264` mit 1,5 bis 2,1× am Limit, und das mit eigener x86-SIMD für die Bewegungskompensation. Gegen die aktuelle Oxiframe-Kette mit SIMD-Dekoder (`docs/technik.md` Abschnitt 3, ca. 47 s CPU für 12 min Film) wäre der Pilot 3 bis 4× teurer.

### Was einen Pilot trotzdem rechtfertigen könnte

- WASM/Browser: Ein SIMD-freier, nahezu bitgleicher H.264-Decoder in reinem Rust existiert und kompiliert. Er wäre in WASM der einzige Weg ohne ffmpeg. Geschwindigkeit dort ungemessen.
- Kein C im Prozess: die Crates haben nur wenig `unsafe` (`rust_h264` 60, davon 50 in SIMD-Kernen; `oxideav-h264` 0).

### Was fehlt für eine Integration

- **Container**: alle Kandidaten nehmen Annex-B bzw. AVCC-NAL-Einheiten. MP4/MOV/MKV-Demux (`re_mp4`, `mp4parse`, `matroska-demuxer`) ist separat zu prüfen: Edit-Lists, CTTS, PTS-Reparatur (`src/ingest.rs`: `normalize_times`, jeder N-te Frame nach Display-Order).
- **Zeitstempel**: `rust_h264::OrderedDecoder` kann Metadaten (PTS) durch die Umordnung mitführen (`decode_nal_with_meta`). `oxideav` gibt `pts` des Pakets durch. Nicht getestet.
- **Format**: `rust_h264` kann 8 und 10 Bit, 4:2:0/4:2:2, kein 4:4:4, kein FMO/SP. Das deckt das heutige YUV-Schnellverfahren ab (yuv420p), nicht jedoch Dateien mit Rotation, Interlace-Handling nach Oxiframe-Regeln etc. (diese hängen nicht am Decoder).
- **Fehlerverschleierung** bei defekten Dateien: unterschiedlich zu ffmpeg zu erwarten, nicht gemessen.
- **HEVC**: `rust_h265` fehlen 4:2:2 und Screen-Content; ein Teil der FATE-Sonderfälle weicht ab. Geschwindigkeit auf echten Filmen ungemessen. Es lag in dieser Studie kein HEVC-Film in Spielfilmlänge vor.
- **Aufwand** (Schätzung): Feature `native-decode` mit Demux-Anbindung für H.264 ca. 3 bis 6 Wochen. Zeit/Risiko hoch gegenüber dem fehlenden Gewinn.
- **Lizenz**: alles MIT/Apache/BSD, mit der LGPL-Akzeptanz des Auftraggebers kein Problem. Projekte sind jung (Bus-Faktor 1, KI-assistiert gemäß CLAUDE.md in `rust_h264`).

### Offene Entscheidungen

1. Ist WASM ein hartes Ziel? Nur dann lohnt ein Pilot mit `rust_h264`. Vorher WASM-Laufzeit (Browser, Node, wasmtime) installieren und messen.
2. Soll nur H.264 betrachtet werden? Dann ist der nächste Schritt 1 bis 2 Tage: `rust_h264` mit `-C target-cpu=native`, `lto="fat"`, `codegen-units=1` messen, um zu sehen, ob die 2,3 bis 4,4× deutlich schrumpfen. **Nicht gemessen.**
3. Erneute Prüfung in 6 bis 12 Monaten (Projekte entwickeln sich schnell, z. B. wurden `rust_h264` 0.6.1 und `oxideav-h264` 0.2.1 innerhalb der letzten Wochen veröffentlicht).

## 7. Nicht geprüft

- WASM-Ausführung und -Geschwindigkeit.
- HEVC auf Filmen in Normallänge, `rusty_h265`, `oxideav-h265`, `wedeo` (nicht gebaut).
- `cargo-fuzz`, `cargo geiger`, Miri; Fuzzing mit Überlaufprüfung.
- Fehlerverschleierung bei defekten Strömen im Vergleich zu ffmpeg.
- Ursachen der Abweichungen bei `oxideav-h264` und `rust_h265` (siehe 3.1, 3.3).
- `oxideav-h264` auf big_buck_bunny und sintel.
- Demuxer, PTS und Edit-Lists.
- Optimierte Build-Flags (`target-cpu=native`).

## 8. Reproduktion

```
cd /work/study/decoders
export CARGO_HOME=$PWD/cargo-home RUSTUP_HOME=/root/.rustup CARGO_BUILD_JOBS=2
# Quellen: crates.io-API (https://crates.io/api/v1/crates/<name>/<version>/download) -> src/<name>/
# Vektoren: https://fate-suite.ffmpeg.org/h264-conformance/ (und FRext/), .../hevc-conformance/ -> vectors/
# Treiber (je eigenes CARGO_TARGET_DIR=$PWD/target-<name>):
(cd rust_h264-driver && CARGO_TARGET_DIR=$PWD/../target-rust_h264 cargo build --release --offline)
(cd rust_h265-driver && CARGO_TARGET_DIR=$PWD/../target-rust_h265 cargo build --release --offline)
(cd rusty_h264-driver && cargo fetch && CARGO_TARGET_DIR=$PWD/../target-rusty_h264 cargo build --release --offline)
(cd oxideav-h264-driver && cargo fetch && CARGO_TARGET_DIR=$PWD/../target-oxideav-h264 cargo build --release --offline)
(cd tools && CARGO_TARGET_DIR=$PWD/../target-tools cargo build --release --offline)
# Bitgleichheit (je Vektor: ffmpeg-Referenz, Treiber unter env -i/ulimit/unshare -rn, yuvcmp):
./run_conf.sh target-rust_h264/release/rust_h264-driver rust_h264
FMT=hevc VFILES="$(ls $PWD/vectors/hevc/*.bi[tn] | tr '\n' ' ')" ./run_conf.sh target-rust_h265/release/rust_h265-driver rust_h265
VFILES="$(ls $PWD/clips/*.h264 | tr '\n' ' ')" ./run_conf.sh target-rust_h264/release/rust_h264-driver clips_rust_h264
# Ausschnitte:
ffmpeg -ss 120 -i testdata/blender/tears_of_steel.mov -t 60 -map 0:v:0 -c copy -bsf:v h264_mp4toannexb -f h264 clips/tears_of_steel-60s.h264
# Zeit: ./bench.sh ; ./agg.sh   (Rohdaten logs/bench.tsv, logs/bench-final.tsv)
# Fuzz: ./fuzz.sh <treiber> <name> <vektor> <anzahl> [treiberargs]   (logs/fuzz-summary.txt)
# WASM: (cd wasm-h264 && CARGO_TARGET_DIR=$PWD/../target-wasm-h264 cargo build --offline --target wasm32-unknown-unknown --release)
```

Ergebnisdateien: `logs/conf-*.tsv` (je Vektor), `logs/bench.tsv`, `logs/fuzz-*.tsv`, `logs/wasm-build.log`.
Hinweis: `ffmpeg -autoscale 0` wird in ffmpeg 8.1 nicht als Wertoption akzeptiert, es gilt `-noautoscale`.

## 9. Quellen

- https://crates.io/crates/rust_h264, https://github.com/roticv/rust_h264
- https://crates.io/crates/rust_h265, https://github.com/roticv/rust_h265
- https://crates.io/crates/rusty_h264, https://github.com/remade-with-rust/rusty_h264
- https://crates.io/crates/oxideav-h264, https://github.com/OxideAV/oxideav-h264
- https://fate-suite.ffmpeg.org/ (h264-conformance, hevc-conformance)
