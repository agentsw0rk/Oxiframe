# Bericht Stufe 3a: `rust_h264` 0.6.1 in WASM (wasmtime 50.0.2, Cranelift)

Stand 2026-12-14. Alles unter `/work/study/decoders/` gebaut und gemessen. Im Repo `/work/oxiframe` wurde nichts angefasst (nur gelesen: Studie, `scripts/wasmrun`). Rohdaten: `/work/study/decoders/logs-wasm/`. Quellen der Messwerkzeuge: `/work/study/decoders/wasm-bench/` (`guest/`, `guest-c/`, `host/`, `conf.sh`, `bench.sh`, `agg.sh`, `extra*.sh`, `chain1.sh`).

## 0. Kurzfassung

- **Funktioniert und ist bitgleich.** Das WASM-Modul (0,91 MB, **0 Importe**) liefert auf 171 von 171 unterstützten 8-Bit-4:2:0-JVT-Vektoren (inkl. CABAC, B-Frames, PAFF, MBAFF, High/FRExt) und auf allen 8 Clips (Tears of Steel, Big Buck Bunny, Sintel, Elephants Dream, orig, crop jeweils 60 s bzw. ganz, plus ein selbst erzeugter 720p-Clip) **Frame für Frame dieselbe Prüfsumme wie ffmpeg**. Die 4 übrigen 8-Bit-Vektoren sind FMO/SP (vom Crate abgelehnt, wie in der Studie). 20 Vektoren (10 Bit, 4:2:2) wurden in WASM nicht verglichen.
- **Schnell genug für ein Pilot-Gerüst, aber nicht unter den Standard-Limits.** Ohne Fuel ist WASM etwa **2,0 bis 2,5× langsamer als nativ `rust_h264`**, 3,1 bis 5,0× langsamer als ffmpeg ohne SIMD und 5 bis 11× langsamer als ffmpeg mit SIMD (je Kern).
- **Fuel-Bedarf ist der Engpass:** 107 Mio. Fuel je Frame bei 640×360, 275 Mio. bei 720p, 440 bis 870 Mio. bei 1080p. Das Standardlimit von **100 M Fuel reicht nicht einmal für ein Frame** (gemessen: Abbruch bei jedem Clip, auch 640×360).
- **Speicher:** 64 MiB reichen bis 1280×720 (42 MiB). 1080p braucht **88 bis 90 MiB** (gemessen), also Limit 96 MiB mindestens, 128 MiB mit Reserve.
- **simd128 bringt nichts** (siehe 1.3): Der Crate hat für WASM nur den skalaren Rückfall. Die Auto-Vektorisierung spart 3 bis 17 % Fuel, aber keine Laufzeit.
- **Empfehlung:** Pilot nur mit angepassten Limits (Fuel je Aufruf einige Mrd., 128 MiB) und nur für kurze Clips oder Teilstücke; für ganze Spielfilme ist Dekodieren in der Sandbox um den Faktor 6 bis 11 teurer als ffmpeg SIMD außerhalb. Siehe Abschnitt 8.

## 1. Bau

### 1.1 Hülle und Build

`wasm-bench/guest/src/lib.rs`: kleine `cdylib` ohne Importe. Exporte: `gw_alloc(len)` (Eingabepuffer, wiederverwendet), `feed(len)` (ein Chunk Annex-B, endet an einer NAL-Grenze, Rückgabe: Zahl der bisherigen Frames), `finish()` (Flush der Ausgabereihenfolge), `recs_ptr()` (je Frame 16 Byte: FNV-artige 64-Bit-Prüfsumme über Y|U|V im Zuschnitt, Breite, Höhe), `errors()`, `set_hash(on)`. Der Treiber ist `OrderedDecoder::decode_nal` wie im nativen Treiber der Studie (Anzeigereihenfolge, Cropping, `Frame.y/u/v` zugeschnitten). Es werden keine Frames im Ausgabepuffer behalten (nur Prüfsumme), der Speicher enthält also Decoder, DPB und Reorder-Puffer, nicht die komplette Ausgabe.

Der Host speist den Strom in Chunks von 1 MiB (an Startcodes geteilt) in einen Wasmtime-Store, so wie es ein Sandbox-Aufruf täte. Die Prüfsumme wird host-seitig aus dem `ffmpeg -f rawvideo`-Strom mit demselben Algorithmus gebildet und je Frame verglichen.

Build (Profil `opt-level=3`, `lto="fat"`, `codegen-units=1`, `panic="abort"`):

```
cd /work/study/decoders/wasm-bench
export CARGO_HOME=/work/study/decoders/cargo-home RUSTUP_HOME=/root/.rustup CARGO_BUILD_JOBS=2
D=/work/study/decoders
# A: skalar
(cd guest && CARGO_TARGET_DIR=$D/target-wasm-bench-a cargo build --offline --target wasm32-unknown-unknown --release)
# B: simd128
(cd guest && RUSTFLAGS="-C target-feature=+simd128" CARGO_TARGET_DIR=$D/target-wasm-bench-b cargo build --offline --target wasm32-unknown-unknown --release)
# C: Feature portable-simd (nur Versuch)
(cd guest-c && RUSTC_BOOTSTRAP=1 RUSTFLAGS="-C target-feature=+simd128" CARGO_TARGET_DIR=$D/target-wasm-bench-c cargo build --offline --target wasm32-unknown-unknown --release)
# Host (wasmtime =50.0.2, default-features=false, cranelift+runtime+std; Cargo.lock von scripts/wasmrun)
(cd host && cargo fetch && CARGO_TARGET_DIR=$D/target-wasm-bench-host cargo build --offline --release)
```

Modulgrößen: A 912 546 Byte, B 930 843 Byte. Importe: 0 (aus Wasmtime `module.imports().len()`, jede Messung gibt `imports=0` aus). Compile (Cranelift, Engine ohne Cache): 1,0 bis 1,7 s je Lauf (bei Last; für ein Produkt: Modul einmal kompilieren oder vorübersetzt laden).

### 1.2 Wie kompiliert `rust_h264` für WASM

`src/rust_h264/src/simd/mod.rs` wählt das Backend per `cfg`: `x86` nur für `target_arch = "x86_64"`, `neon` nur für `aarch64`, für alle anderen Ziele `scalar` (der Referenzcode). Für `wasm32` gilt also der **skalare Rückfall** ohne jede Intrinsic und ohne `std::arch`. Es gibt keine Laufzeiterkennung, kein Thread-Problem im Pfad (`threading` wird in der Hülle nicht benutzt; der Decoder ist im Einzelthread-Pfad `OrderedDecoder`).

### 1.3 simd128

- **Variante B** (`+simd128`): Der Rückfallcode wird nur vom Compiler (LLVM) auto-vektorisiert. Ergebnis: Modul 2 % größer, **Fuel 3 bis 17 % niedriger, Laufzeit -6 bis +2 %** (Tabelle 3.1). Bitgleich (171/171 Vektoren, 8/8 Clips).
- **Variante C** (`--features portable-simd`): benötigt `#![feature(portable_simd)]`, läuft auf Stable 1.99 nur mit `RUSTC_BOOTSTRAP=1`. Die Datei `simd/portable.rs` ist laut Kommentar ein **Platzhalter** („Phase A ... wired to the scalar reference“) und exportiert nur `scalar::*`. Das Modul ist funktional identisch zu B (gemessen: gleiche Fuel-Zahl 4 644 991 986 auf CABA3_TOSHIBA_E wie B). Variante C wurde daher nicht weiter gemessen.
- Fazit: Eine echte WASM-SIMD-Beschleunigung der Bewegungskompensation existiert in 0.6.1 nicht. Sie müsste im Crate (oder in einem Fork) mit `core::arch::wasm32` bzw. `core::simd` geschrieben werden. Die x86-Kerne (`simd/x86.rs`, 835 Zeilen) zeigen, was das nativ bringt: nach der Studie ist `rust_h264` nativ 1,4 bis 2,1× langsamer als ffmpeg ohne SIMD trotz eigener SIMD-Kerne.

## 2. Laufzeit-Prüfstand

`wasm-bench/host/src/main.rs` (Vorlage `scripts/wasmrun`): `Engine` mit `Config::new()`; mit Fuel: `consume_fuel(true)` **und** `epoch_interruption(true)` (wie in der Vorlage), `Store::limiter` mit `StoreLimitsBuilder::memory_size(...)`, `store.set_fuel(...)`, `set_epoch_deadline(u64::MAX/2)`; ohne Fuel: beides aus (Standard-`Config`). Frische Instanz je Lauf, kein Import. Standard-Wasmtime-Speicher (4 GiB Reservierung plus Guard, virtuell) wurde verwendet, außer wo ausdrücklich `--reserve` genannt ist.

Alle Läufe: `env -i PATH=$PATH HOME=/work/study/decoders/home`, `ulimit -v 8000000 -t 1800`, `unshare -rn` (kein Netz).

Fuel-Verbrauch ist der Wasmtime-Zähler (grob eine Einheit je ausgeführte Wasm-Operation). `fuel=` in den Logs ist verbrauchtes Fuel (Start minus Rest).

## 3. Bitgleichheit

Referenz: `ffmpeg -f h264 -i V -an -noautoscale -fps_mode passthrough -threads 1 -pix_fmt yuv420p -f rawvideo -` wie in der Studie; je Frame Prüfsumme (64 Bit) über die Rohbytes gegen die Prüfsumme der WASM-Frames. Zusätzlich muss die Zahl der Frames und die Gesamtbyteszahl stimmen.

| Satz | Variante | Umfang | Ergebnis | Log |
|---|---|---|---|---|
| JVT/FRExt (195 Dateien) | A, ohne Fuel (Hash v1) | 171 8-Bit-4:2:0-Vektoren | **171 bitgleich**, 4 FMO/SP abgelehnt wie nativ, 20 übersprungen | `conf-a-fuel0-hashv1.tsv` |
| JVT/FRExt | B (simd128), ohne Fuel (Hash v2) | gleich | **171 bitgleich**, 4 FMO/SP, 20 übersprungen | `conf-b-nofuel-vectors.tsv` |
| Clips (8 Dateien) | A **mit Fuel** | 8/8 | **8/8 bitgleich** | `clips-a-fuel.tsv` |
| Clips | B ohne Fuel | 8/8 | **8/8 bitgleich** | `clips-b-nofuel.tsv` |

Die 171 bitgleichen Vektoren enthalten zusammen 18 274 Frames. Eingeschlossen sind u. a. BA1_Sony_D (Baseline), CABA1_Sony_D/CABA3_TOSHIBA_E/CABAST3_Sony_E (CABAC, B), CVSE3_Sony_H, CAMA3_Sand_E (MBAFF), CAPAMA3_Sand_F (PAFF+MBAFF), HCAFF1_HHI, HCAMFF1_HHI, camp_mot_fld/frm/mbaff, Freh1_B/Freh2_B/Freh7_B/Freh12_B (High), FRExt1_Panasonic usw. (vollständig in den TSV).

Clips (alle `BITGLEICH`, Frames je Datei = Frames der ffmpeg-Referenz): tears_of_steel-60s 1449, big_buck_bunny-60s 1902, sintel-60s 1487, elephants_dream-60s 1421, orig 500, crop 500, plus der selbst erzeugte 720p-Clip `bbb-720p-600f` (600).

Nicht bitgleich (erwartet, wie in der Studie): `FM1_BT_B`, `FM1_FT_E` (FMO), `sp1_bt_a`, `sp2_bt_b` (SP). `FM2_SVA_B/C` hat ffprobe nicht als yuv420p erkannt und wurde übersprungen. Übersprungen (Referenz nicht 8-Bit-4:2:0, die Hülle hasht zwar jedes Format, der Host-Vergleich nimmt aber 4:2:0/8 Bit an): 7× yuv420p10le, 9× yuv422p10le, 2× yuv422p, 2× unbekannt. Nativ waren diese in der Studie bitgleich; in WASM ist es derselbe skalare Code, aber **nicht geprüft**.

Reproduktion:

```
cd /work/study/decoders/wasm-bench
./conf.sh a 0                         # JVT, A ohne Fuel -> logs-wasm/conf-a-fuel0.tsv
./conf.sh b 0                         # JVT, B
VFILES="$(ls /work/study/decoders/clips/*.h264 | tr '\n' ' ')" ./conf.sh a 100000000000000   # Clips mit Fuel (Limit praktisch unbegrenzt)
# Einzelner Lauf mit Referenz:
ffmpeg -v error -nostdin -f h264 -i V -an -noautoscale -fps_mode passthrough -threads 1 -f rawvideo - | \
  $D/target-wasm-bench-host/release/wasmbench $D/target-wasm-bench-a/wasm32-unknown-unknown/release/h264guest.wasm V --ref - [--fuel N]
```

## 4. Geschwindigkeit

Methode: `bench.sh` (3 Läufe, Median der CPU-Zeit; Host misst CPU über `/proc/self/stat` rund um die Dekodierung ohne Cranelift-Compile, native Läufe über `/usr/bin/time` user+sys). Rohdaten `logs-wasm/bench.tsv`, Median `bench-median.txt`. Alle Quellen H.264 Annex-B, Ausgabe nach `/dev/null` (nativ, ffmpeg) bzw. 64-Bit-Prüfsumme (WASM; der Prüfsummenanteil ist klein: `--nohash` ändert die Zeit innerhalb der Streuung, Log `extra.log`).

**Last:** Auf der Maschine lief ein fremdes Projekt. load1 bei den WASM-Läufen meist 1,2 bis 2,0 (Ausnahme Variante B/Fuel auf bbb, bis 4,6); bei den nativen/ffmpeg-Läufen von big_buck_bunny 5 bis 7, bei der einzelnen Sintel-Messung 7 bis 10. Dort sind die CPU-Zeiten von nativ/ffmpeg um geschätzt 10 bis 20 % überhöht (Vergleich mit den Studienzahlen: nativ bbb 29,89 s damals, 33,69 s jetzt). Zum Vergleich daher unten auch die Studienzahlen.

### 4.1 CPU-Zeit in Sekunden (Median aus 3, Sintel: 1 Lauf unter hoher Last)

| Clip (Frames) | ffmpeg C t1 | ffmpeg SIMD t1 | nativ rust_h264 | WASM A ohne Fuel | WASM A Fuel | WASM B ohne Fuel | WASM B Fuel |
|---|---|---|---|---|---|---|---|
| orig 640×360 (500) | 1,16 | 0,69 | 1,72 | **3,55** | 4,56 | 3,62 | 4,39 |
| bbb-720p 1280×720 (600) | 2,95 | 1,64 | 5,02 | **10,59** | 13,84 | 10,19 | 12,56 |
| tears_of_steel 1280×534 (1449) | 8,62 | 3,83 | 17,42 | **42,70** | 53,52 | 43,69 | 53,36 |
| big_buck_bunny 1920×1080 (1902) | 17,76 | 10,15 | 33,69 | **60,72** | 81,71 | 57,33 | 77,20 |
| sintel 1920×818 (1487), 1 Lauf | 21,97 | 13,57 | 38,97 | 90,58 | 110,27 (Lauf aus 3.4) | 92,41 | n. g. |

Wanduhr entspricht der CPU-Zeit (Einzelthread; Wanduhr-Median siehe `bench-median.txt`). Fuel-Läufe sind **25 bis 35 % langsamer** als ohne Fuel (A).

### 4.2 Verhältnisse (CPU-Zeit, WASM A ohne Fuel)

| Clip | zu nativ (diese Messung) | zu nativ (Studie, wenig Last) | zu ffmpeg C | zu ffmpeg SIMD (diese Messung / Studie) |
|---|---|---|---|---|
| orig | 2,06 | 2,10 (1,69 s) | 3,06 | 5,1 / 5,3 |
| bbb-720p | 2,11 | n. g. | 3,59 | 6,5 / n. g. |
| tears_of_steel | 2,45 | 2,51 | 4,95 | 11,1 / 10,9 |
| big_buck_bunny | 1,80 (nativ unter Last) | 2,03 | 3,42 | 6,0 / 6,5 |
| sintel | 2,32 (nativ unter Last) | 2,59 | 4,12 | 6,7 / 7,6 |

Zusammenfassung: **WASM (Cranelift, skalar) ist 2,0 bis 2,6× langsamer als der native `rust_h264`-Build mit x86-SIMD** und 3,1 bis 5,0× langsamer als ffmpeg ohne SIMD. Vorsicht: Der native Vergleich ist ein Vergleich gegen SIMD-Kerne (nativ nutzt AVX2); der Anteil, den Cranelift gegenüber LLVM verliert, ist daraus nicht trennbar. Die Studie hatte nativ 1,4 bis 2,1× von ffmpeg C; WASM landet bei 3 bis 5× von ffmpeg C.

Zusatzbefund: Eine **kleinere Speicherreservierung** (`Config::memory_reservation(256 MiB)`, dadurch explizite Bounds-Checks statt Guard-Pages) kostet **+40 %** CPU-Zeit (orig: 5,5 s statt 3,95 s, Log `extra3.log`). Das ist für die Sandbox relevant: Der Standard (4 GiB virtuell je Instanz) gilt auch für das `ulimit -v 8000000` der Messung, es passt dann genau eine Instanz in den Adressraum (Parallelversuch ohne `--reserve` schlug mit `mmap failed to reserve 0x104000000 bytes` fehl, `extra2.log`).

### 4.3 Verbrauchtes Fuel (A, ohne Fuel-Limit gemessen; B in Klammern)

| Clip | Auflösung | Fuel gesamt | Fuel je Frame | Fuel je Videosekunde (24 Bilder/s) | CPU-ms je Frame (A ohne Fuel) |
|---|---|---|---|---|---|
| orig | 640×360 | 53,60 G (50,68 G) | **107 M** (101 M) | 2,57 G | 7,1 |
| bbb-720p | 1280×720 | 165,05 G (143,58 G) | **275 M** (239 M) | 6,60 G | 17,6 |
| tears_of_steel | 1280×534 | 635,33 G (614,33 G) | **439 M** (424 M) | 10,5 G | 29,5 |
| big_buck_bunny | 1920×1080 | 969,01 G (803,90 G) | **510 M** (423 M) | 12,2 G | 31,9 |
| sintel | 1920×818 | 1290,32 G | **868 M** | 20,8 G | 60,9 |

Annahme „Videosekunde“ = 24 Bilder (die Raw-Ströme tragen keine echte Rate; ffprobe zeigt für Annex-B nur 25 fps als Standard). Fuel pro Frame hängt von der Bitrate ab: Sintel (8,6 Mbit/s, CABAC-lastig) braucht 1,7× so viel wie Big Buck Bunny (2,4 Mbit/s) bei gleicher Auflösung.

**Standardlimit 100 M Fuel** (`logs-wasm/extra.log`): Abbruch (`OutOfFuel`) bei orig, bbb-720p und bbb-1080p mit 0 gelieferten Frames. Selbst 10 G Fuel reichen für den 500-Frame-Clip orig nicht (53,6 G nötig). 100 M entsprechen etwa 0,9 Frames bei 640×360 (nur wenn die Eingabe früh endet) oder 0,2 Frames bei 1080p.

### 4.4 Hochrechnung 2-Stunden-Film (172 800 Frames bei 24 Bilder/s)

Einfache lineare Skalierung der gemessenen Größen je Frame. **Unsicherheit:** Inhaltsabhängigkeit (Bitrate: Faktor 1,7 zwischen BBB und Sintel), die Clips sind animiert (Blender), ein Live-Action-Film mit Filmkorn und 10 bis 20 Mbit/s kann nach oben abweichen; zusätzlich Last der Maschine (+/- 10 %). Als Spannweite gilt grob 0,7× bis 1,5× der Mitte. Nur ein einzelner Kern, kein Chunk-Overhead.

| Fall | Fuel (A) | CPU/Wanduhr WASM A ohne Fuel | WASM A mit Fuel | nativ rust_h264 | ffmpeg SIMD t1 |
|---|---|---|---|---|---|
| **720p** (275 M/Frame, 17,6 ms) | **4,8e13** (4,1e13 mit B) | 3 050 s = **51 min** | 3 990 s = 66 min | 1 450 s = 24 min | 470 s = 8 min |
| **1080p niedrige Bitrate** (BBB: 510 M, 31,9 ms) | **8,8e13** (7,3e13 mit B) | 5 520 s = **1,5 h** | 7 420 s = 2,1 h | 2 700 bis 3 050 s = 45 bis 51 min | 920 s = 15 min |
| **1080p hohe Bitrate** (Sintel: 868 M, 60,9 ms) | **1,5e14** | 10 500 s = **2,9 h** | 12 800 s = 3,6 h | 4 060 s = 68 min | 1 380 s = 23 min |

(720p-Spalte nativ/ffmpeg: 5,02/600 und 1,64/600 s je Frame hochgerechnet.) Bei Standard-Limit 100 M entspräche 8,8e13 Fuel **880 000 Aufrufen** zu 100 M. Je Videosekunde (24 Bilder) sind es 6,6 G (720p) bis 20,8 G Fuel (1080p, hohe Bitrate).

## 5. Speicher

Gemessen wird die Größe des Linearspeichers am Ende (`memory.size`, wächst nur, ist die Spitze) sowie mit `--mem N` (wasmtime `StoreLimits::memory_size`) die kleinste Grenze, bei der der Lauf gelingt (Bisektion, `extra2.log`). Eingabe wird in 1-MiB-Chunks gespeist (der Chunk-Puffer ist im Speicher enthalten; 64-KiB-Chunks sparen 0,9 bis 2,6 MiB, `extra.log`).

| Auflösung (Clip) | Seiten à 64 KiB (Spitze, ganzer Clip) | MiB | kleinstes funktionierendes Limit (Teilclip) | passt in 64 MiB? |
|---|---|---|---|---|
| 640×360 (orig, 500 Frames) | 190 | 11,9 | 12 MiB | ja |
| 1280×534 (tears, 1449 Frames) | 467 | 29,2 | 28 MiB (150 Frames) | ja |
| 1280×720 (bbb-720p, 600 Frames) | 669 | 41,8 | 42 MiB | ja |
| 1920×818 (sintel, 1487 Frames) | 1 206 | 75,4 | 74 MiB (120 Frames) | **nein** (Abbruch bei 63,9 MiB: Trap) |
| 1920×1080 (bbb, 1902 Frames) | 1 438 | 89,9 | 88 MiB (120 Frames) | **nein** (Abbruch bei 63,6 MiB: Trap) |

Die Spitze wächst nach den ersten GOPs kaum noch (120 Frames: 1 406 Seiten; ganzer Clip: 1 438). Gemessen wurde immer ein `OrderedDecoder` mit Standard-DPB-Verhalten des Crates (Level 4.1, 2 Referenzbilder in den Testströmen); bei Strömen mit 4 bis 16 Referenzbildern (High-Profile-Encoder mit vielen Refs) und größerem Reorder-Puffer ist mit deutlich mehr zu rechnen (nicht geprüft, 16 Refs bei 1080p wären mit rund 5 MiB je Bild (Pixel plus Bewegungsdaten) ca. +50 MiB).

**Ergebnis:** 64 MiB reichen für bis zu 720p; für 1080p braucht man **mindestens 96 MiB (gemessen 90 MiB), besser 128 MiB**. Ohne Rücksicht auf viele Referenzbilder und Reserve für Gast-Heap-Fragmentierung (dlmalloc gibt nie zurück).

## 6. Mehrkern (nur Hinweis)

Zwei bis vier Wasmtime-Instanzen parallel (je Instanz eigener Store, gemeinsames `Module`), Eingabe an IDR-Frames geteilt, Stromkopf (SPS/PPS) vorangestellt (`--par N`). Wegen des 8-GB-`ulimit -v` mit `--reserve 256` (kleine Reservierung, +40 % je Instanz, daher gilt der Vergleich innerhalb der Spalte). Die Frame-Summe der Teile stimmte jeweils (1449 und 1902 Frames); die Prüfsummen der Teile wurden nicht gegen ffmpeg verglichen (nicht geprüft).

| Clip | 1 Instanz | 2 Instanzen | 4 Instanzen | Last |
|---|---|---|---|---|
| tears_of_steel (1449 Frames) | 61,0 s | 31,3 s (**1,95×**) | 16,3 s (**3,7×**) | load1 7,9 / 4,4 / 3,6 |
| big_buck_bunny (1902 Frames) | 83,3 s | 50,2 s (1,66×) | 26,8 s (3,1×) | load1 3,4 / 1,9 / 3,0 |

Die Skalierung ist fast linear; der Rest sind ungleich lange Teile (IDR-Abstand) und die Last des fremden Projekts. Mit Teilung an Keyframes wäre also bei vier Kernen eine 2-Stunden-1080p-Datei (A ohne Fuel, normale Reservierung) grob in 25 bis 45 min zu dekodieren. Jede Instanz braucht ihr eigenes Speicherlimit (bei 1080p 90 MiB), 4 Instanzen also 360 MiB, und bei 4-GiB-Reservierung entsprechend Adressraum.

## 7. Grenzen der Messung

- Nur H.264 8 Bit 4:2:0 bitverglichen; 10 Bit und 4:2:2 in WASM nicht verglichen.
- Fuel-Zählung entspricht Wasmtime 50.0.2 und Cranelift; ahornblatt-Konfiguration nicht gelesen (nicht im Repo gefunden), die Vorlage `scripts/wasmrun` nutzt `consume_fuel(true)`, `epoch_interruption(true)` und `StoreLimitsBuilder::memory_size`, das wurde übernommen. Die ahornblatt-Standards (100 M Fuel, 64 MiB) stammen aus der Aufgabenstellung.
- Wanduhr der Messungen mit fremdem Projekt auf der Maschine (load 1,2 bis 10).
- Sintel nur 1 Lauf je Variante. Native/ffmpeg-Werte bei bbb/Sintel unter hoher Last.
- Hochrechnung linear aus Animationsclips; echter Spielfilm kann abweichen.
- Chunk-Größe, Aufruf-Overhead und Fuel-Nachfüllen zwischen Aufrufen sind im Prüfstand nicht eingeschränkt (ein Store, Fuel am Anfang gesetzt).
- Mehrkern ohne Bitvergleich der Teile.
- Fehlerverhalten bei kaputten Strömen in WASM nicht gefuzzt (Studie: nativ 300 saubere Läufe).

## 8. Bewertung und Empfehlung

**Praktikabel unter den ahornblatt-Standardgrenzen (100 M Fuel, 64 MiB)? Nein.**

- Fuel: Ein 640×360-Frame kostet 107 M Fuel (bereits mehr als das Limit), ein 1080p-Frame 0,4 bis 0,9 G. Eine Videosekunde 1080p kostet 10 bis 21 G Fuel, ein 2-Stunden-Film 7e13 bis 1,5e14.
- Speicher: bis 720p ja (42 MiB), 1080p nein (88 bis 90 MiB).

**Nötige Limits für einen Pilot:**

| Ziel | Fuel je Aufruf | Speicher |
|---|---|---|
| 1 Frame (kleinster Aufruf), bis 1080p, Spitzenframes (IDR 2 bis 4× Durchschnitt) | 2 bis 3 G | 128 MiB |
| 1 GOP (z. B. 24 Frames) | 15 bis 25 G | 128 MiB |
| 10 s Video, 1080p | 100 bis 210 G | 128 MiB |
| 60 s Clip (1080p, alle Bitraten) | 0,7 bis 1,3 T | 128 MiB |

Zusätzlich: Epoche/Wanduhr-Limit für mehrere Minuten je Aufruf, Modul einmal kompilieren (1 bis 1,7 s Cranelift), Speicherreservierung beachten (kleine Reservierung = +40 % Zeit), pro Instanz eigener Speicher.

**Empfehlung:**

1. **Pilot ja, aber begrenzt:** für Clips/Vorschauen bis etwa 1 bis 2 min bei 720p bis 1080p (≈ 1 bis 2 min Wanduhr je Minute Video auf einem Kern, ×1,3 mit Fuel). Dafür Limits wie oben (Fuel 2 bis 3 G je Frame-Aufruf, 128 MiB).
2. **Nicht für ganze Spielfilme:** 1,5 bis 3,6 h je 2 h-Film auf einem Kern; mit 4 parallelen Instanzen an Keyframes etwa 0,4 bis 1 h. Das ist 6 bis 11× mehr CPU als ffmpeg SIMD (außerhalb 8 bis 23 min je Kern, mit Threads 2 bis 5 min).
3. **Alternative: Dekodieren außerhalb der Sandbox** (ffmpeg SIMD oder nativer `rust_h264` mit x86-SIMD, je 2× schneller als WASM) mit Übergabe von YUV/Hashes an die Sandbox; die Studie S1 (ffmpeg SIMD + Rust-`yuv.rs`) bleibt der schnellere Weg. WASM lohnt nur, wenn das Dekodieren selbst in die Sandbox muss (Isolation, kein C im Prozess, Browser).
4. **Wenn WASM Ziel bleibt:** (a) WASM-SIMD-Kerne für Bewegungskompensation/Deblocking in `rust_h264` ergänzen (heute nur skalar, `portable.rs` ist Platzhalter); die Einsparung der Auto-Vektorisierung (3 bis 17 % Fuel) zeigt, dass ohne gezielte Kerne wenig zu holen ist; (b) Fuel je Aufruf nachfüllen statt eines großen Pakets, damit eine Videosekunde nicht an einem einzelnen Fuel-Limit hängt; (c) Reservierung nicht verkleinern.

## 9. Reproduktion (alle Schritte)

```
cd /work/study/decoders/wasm-bench
export CARGO_HOME=/work/study/decoders/cargo-home RUSTUP_HOME=/root/.rustup CARGO_BUILD_JOBS=2
D=/work/study/decoders
# Bau: siehe 1.1
# Zusatzclips (Teilclips und 720p):
cd $D
ffmpeg -nostdin -f h264 -i clips/big_buck_bunny-60s.h264 -an -frames:v 600 -vf scale=1280:720:flags=bicubic -c:v libx264 -preset medium -crf 20 -threads 2 -bsf:v h264_mp4toannexb -f h264 clips/bbb-720p-600f.h264
for c in big_buck_bunny sintel; do ffmpeg -nostdin -f h264 -i clips/$c-60s.h264 -an -c copy -frames:v 120 -bsf:v h264_mp4toannexb -f h264 clips/$c-120f.h264; done
ffmpeg -nostdin -f h264 -i clips/tears_of_steel-60s.h264 -an -c copy -frames:v 150 -bsf:v h264_mp4toannexb -f h264 clips/tears-150f.h264
ffmpeg -nostdin -f h264 -i clips/orig.h264 -an -c copy -frames:v 150 -f h264 clips/orig-150f.h264
cd wasm-bench
# Bitgleichheit: ./conf.sh a 0 ; ./conf.sh b 0 ; ./chain1.sh   (Abschnitt 3)
# Geschwindigkeit: CLIPS="orig bbb-720p-600f tears_of_steel-60s big_buck_bunny-60s" RUNS=3 ./bench.sh ; ./agg.sh   (Median)
# Sintel, nohash, Fuel-Limit, Speicher-Spitze: ./extra.sh  (extra.log)
# Speicher-Bisektion, Parallelversuch (ohne --reserve scheitert er am ulimit): ./extra2.sh (extra2.log) ; ./extra3.sh (extra3.log)
# Einzelaufruf: wasmbench <wasm> <h264> [--fuel N] [--mem MiB] [--chunk BYTES] [--ref file|-] [--par N] [--nohash] [--reserve MiB]
```

Logs: `logs-wasm/conf-a-fuel0-hashv1.tsv`, `conf-b-nofuel-vectors.tsv`, `clips-a-fuel.tsv`, `clips-b-nofuel.tsv`, `bench.tsv`, `bench-median.txt`, `extra.log`, `extra2.log`, `extra3.log`. (Das Modul der ersten A-Vektorläufe nutzte einen byteweisen FNV-Hash; danach wurde auf einen 8-Byte-weisen Hash umgestellt, daher „hashv1“. Die Clip-Läufe und B-Läufe nutzen den neuen Hash. Die Codegenerierung des Decoders ist davon unabhängig.)

## 10. Kurzbericht

| Frage | Ergebnis |
|---|---|
| Modul | 0,91 MB, 0 Importe, skalarer Rückfall (kein x86-SIMD in WASM) |
| Bitgleich | 171/171 JVT-8-Bit-Vektoren (inkl. CABAC, B, PAFF, MBAFF, High); 8/8 Clips; 4 FMO/SP abgelehnt wie nativ; 10 Bit/4:2:2 nicht geprüft |
| simd128 | kein Gewinn (Fuel -3 bis -17 %, Zeit -6 bis +2 %); `portable-simd` ist Platzhalter |
| Tempo (1 Kern, ohne Fuel) | 7 ms/Frame (360p) bis 61 ms (1080p, hohe Bitrate); 2,0 bis 2,6× langsamer als nativ, 5 bis 11× als ffmpeg SIMD; mit Fuel +25 bis 35 % |
| Fuel je Frame | 107 M (360p), 275 M (720p), 440 bis 870 M (1080p); 100 M Standard reicht für kein Frame |
| Speicher | 12 MiB (360p), 29 MiB (1280×534), 42 MiB (720p), 75 bis 90 MiB (1080p); 64 MiB nur bis 720p |
| 2-h-Film | 720p: 4,8e13 Fuel, 51 min; 1080p: 8,8e13 bis 1,5e14 Fuel, 1,5 bis 2,9 h (+30 % mit Fuel); Streuung 0,7 bis 1,5× |
| Mehrkern | 2 Instanzen 1,7 bis 1,95×, 4 Instanzen 3,1 bis 3,7× (nur Hinweis, Last) |
| Empfehlung | Pilot nur für kurze Clips/Teilstücke mit 2 bis 3 G Fuel je Frame-Aufruf und 128 MiB; für Spielfilme außerhalb dekodieren |
| Nicht geprüft | 10 Bit/4:2:2 in WASM, Parallelteile bitweise, Fuzzing in WASM, DPB mit vielen Referenzbildern, Browser/V8-Laufzeit, Winkel mit ahornblatt-Config |
