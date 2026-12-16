# WASM-SIMD (simd128) fuer den reinen Rust-H.264-Decoder `rust_h264` 0.6.1

Strang 2 des Plans "ganze Filme in WASM ohne C". Stand: 2026-12-14.
Ergebnis in einem Satz: Mit simd128-Kernen und einigen Glue-Aenderungen sinkt der Fuel-Verbrauch je Frame auf
**0,35 bis 0,47 des Originals (2,1x bis 2,8x weniger Fuel)**, die Rechenzeit auf 0,44 bis 0,60 (1,7x bis 2,3x schneller),
**bitgleich** zu ffmpeg (171 Vektoren + 11 Clips, 0 abweichende Frames), Modul weiter ohne Importe (980 KB statt 913 KB).

## 1. Setup und Regeln

| Punkt | Wert |
|---|---|
| Original | `src/rust_h264/` (0.6.1, unveraendert, Basis des Diffs) |
| Fork | `fork/rust_h264/` (Patch: `fork/rust_h264-simd.patch`, 2424 Zeilen; Herkunft/Lizenz: `fork/PROVENANCE.md`, MIT OR Apache-2.0) |
| Messgeruest | `fork/wasm-bench/` (wasmtime 50.0.2, Fuel, Gast-cdylib `h264guest`, Host `wasmbench`) |
| Build Gast | `RUSTFLAGS="-C target-feature=+simd128"`, `cargo --offline --release --target wasm32-unknown-unknown`, `CARGO_BUILD_JOBS=2` |
| Ausfuehrung | `env -i`, `ulimit -v 8000000 -t 1800`, `unshare -rn` (kein Netz) |
| Nicht angefasst | `/work/oxiframe` (nichts geaendert, nichts committet) |
| Last | Fremdlast auf der Maschine, Load 1,5 bis 5 (Spalte `load_start` in `logs-wasm-simd/meas.tsv`) |

Ohne `simd128` (oder mit Feature `portable-simd`) bleibt der Scalar-Pfad unveraendert (cfg-Weichen, siehe Patch);
die native x86/NEON-Kompilierung des Forks wurde per `cargo check` geprueft.

## 2. Profil des Originals (exakt, Fuel je Bereich)

Methode: Importe `env.prof_enter/prof_exit` in einer Kopie des Crates (nicht im Patch), der Host liest bei jedem Aufruf
`get_fuel` -> exklusiver Fuel je Bereich, Hook-Overhead ca. 0,3 %. Rohdaten `logs-wasm-simd/fp-base-*.txt`, Tabellen
`fp-table-base-v5.txt`. Zusaetzlich Zeit-Sampling (Epoch-Ticks, Namen) und DWARF-Zeilenprofil (`prof-*`, `dwarf-*`).

Anteile am Gesamt-Fuel des Originals (Scalar):

| Bereich | orig-150f 640x360 (CABAC) | big_buck_bunny-120f 1080p (CABAC, B) | tears-150f 1280x534 (CAVLC) |
|---|---:|---:|---:|
| MC Luma (Interpolation/Rand) | 34,4 % | 18,2 % | 38,8 % |
| Gewichtung/Bi-Mittelung | 11,7 % | 21,2 % | 4,0 % |
| MC Chroma | 10,9 % | 6,1 % | 7,2 % |
| Deblock Kantenfilter | 13,1 % | 13,4 % | 15,9 % |
| Deblock Bs + Rahmen | 3,7 % | 5,3 % | 3,6 % |
| IDCT/Hadamard | 0,8 % | 1,5 % | 1,4 % |
| Dequantisierung | 0,6 % | 1,4 % | 2,3 % |
| Residuum-Add/Blockkopie | 2,1 % | 2,2 % | 5,3 % |
| Intra | 0,1 % | 1,5 % | 1,1 % |
| CABAC/CAVLC Residual | 5,5 % | 1,4 % | 5,5 % |
| CABAC Syntax, MV-Praediktion, Skip | 4,1 % | 7,9 % | 2,0 % |
| MB-Glue, Chroma-Glue, run_slice | 11,7 % | 17,8 % | 12,7 % |
| Rest (Annex-B, Hash, DPB) | 1,1 % | 1,7 % | 0,9 % |

Die groessten Einzelposten sind MC Luma, Gewichtung/Bi-Mittelung und der Deblock-Kantenfilter (zusammen 60 bis 70 %).
Entropiedekodierung (CABAC/CAVLC) liegt nur bei 5 bis 7 %: sie ist nicht der Engpass. Hauptfunktionen im Zeit-Sampling:
`luma_mc_stride` (Per-Zeile-Glue), `row_half_pel_*`, `weighted_*`, `deblock_luma_lines`/`filter_h_lines`,
`chroma_mc(_strided)`, `predict_chroma_part` (Nullinitialisierung von `[P;128]`), `check_mv_diff`, `fill_ref_poc_table`,
`finalize_mb_info_range`, `dequant_8x8`.

## 3. Abbildung SSE/AVX auf v128

Der native Crate nutzt x86-Intrinsics nur fuer die Bewegungskompensation (SSE2/SSSE3/AVX2, Zeilenkerne
`row_half_pel_h/v/hv`, `row_avg_*`, `chroma_bilinear_block`, `bi_pred_avg`); Gewichtung und Deblocking sind auf x86
skalar, auf aarch64/NEON vektorisiert (Deblock 16 Zeilen je Vektor). IDCT, Dequant, Intra, Entropie sind ueberall skalar.

| x86 | WASM simd128 |
|---|---|
| `_mm_madd_epi16` | `i32x4_dot_i16x8` |
| `_mm_packus_epi16` | `u8x16_narrow_i16x8` |
| `_mm_avg_epu8` | `u8x16_avgr` |
| `_mm_maddubs_epi16` (SSSE3) | kein Gegenstueck: i16-Multiplikation nach Verbreiterung |
| `_mm_shuffle_epi8`, `unpack*` | `i8x16_shuffle`/`i16x8_shuffle`/`i32x4_shuffle`, `i8x16_swizzle` |
| AVX2 (256 Bit) | in zwei v128 zerlegt, 1:1 nicht abbildbar, aber die SSE-Struktur (128 Bit) uebertraegt sich direkt |

Die SSE-Struktur ist also nahezu 1:1 auf v128 abbildbar; das FIR-Filter (1,-5,20,20,-5,1) laeuft in i16 mit Rundung/Clip
exakt wie scalar. Fuer Deblocking und Gewichtung dient die NEON-Struktur als Vorlage. Neu in `fork/rust_h264/src/simd/wasm.rs`.

## 4. Implementierte Kerne (alle bitgleich zu scalar)

| Kern | Datei/Funktion | Wirkung (Fuel des Bereichs, Basis -> Fork) |
|---|---|---|
| Luma-Zeilenkerne (9 Stueck) `row_half_pel_h/v/hv`, `row_avg_*` | `simd/wasm.rs` | MC Luma 2,5 bis 4x |
| Luma-Blockkern `luma_mc_block` (4/8/16 breit, Fenster fuer HV, ein Bounds-Check) | `simd/wasm.rs`, Aufruf in `inter_pred.rs` | MC Luma weitere ca. 2x |
| Randfall-Luma `luma_mc_boundary_window` (geklemmtes (w+5)x(h+5)-Fenster, dann Blockkern) | `inter_pred.rs` | tears MC Luma 5184 -> 1266 M |
| `chroma_bilinear_block` | `simd/wasm.rs` | MC Chroma 1,5 bis 3x (Rest ist Glue) |
| `bi_pred_avg`, `weighted_uni/bi/bi_implicit` | `simd/wasm.rs` | Gewichtung 6,6 bis 6,8x |
| `deblock_luma_lines`, `deblock_chroma_lines` (16 Zeilen je Vektor), Transposition `load/store_edge_lines_v`, `_v8` fuer Chroma-Kanten | `simd/wasm.rs`, `deblock.rs`, `pixel.rs` | Kantenfilter 3,9 bis 5,5x |
| `inverse_dct_4x4`, `inverse_dct_8x8` (i32x4, wrapping wie scalar), `add_residual_row`, `put_pred_residual_row` | `simd/wasm.rs`, `residual.rs`, `pixel.rs` | IDCT 2,4 bis 3,2x, Residuum-Add 2,3 bis 2,9x |
| Glue ohne SIMD: `finalize_mb_info_range` (Array-Kopien), `fill_ref_poc_table` (Ref-Cache), tC0-Cache in `LineParams`, schnellere Alpha/Beta-Pruefung | `slice_context.rs`, `deblock.rs`, `simd/wasm.rs` | MB-Schleife `run_slice` ca. 1,25x |

Absicherung gegen Sonderfaelle: Kerne fallen auf die Scalar-Funktion zurueck, wenn Gewichte/Offsets nicht in i16
passen, `denom > 7`, Alpha/Beta ausserhalb 0..255, negatives tC0, Chroma-Gewichtssumme > 64, oder Blockmasse
ausserhalb 4/8/16 x <=16 (`luma_mc_block` liefert dann `false`).

Nicht umgesetzt bzw. nicht lohnend (siehe Abschnitt 8): Entropiedekodierung, Intra-Praediktion (0,1 bis 2 %),
Dequantisierung (nur skalare Vorteile durch Inlining sichtbar), Bs-Ableitung.

## 5. Bitgleichheit (Beweis)

| Pruefung | Ergebnis | Rohdaten |
|---|---|---|
| Unit-Tests je Kern gegen scalar, 100 000 Zufallsfaelle je Kern (Schwerpunkt 0/255, Ueberlaeufe, Extremwerte der Koeffizienten, Rand/Schwanzbreiten 1..16, ungueltige Gewichte), `_v8`/`_v` je 200 000 | 23 Kerne, 0 Abweichungen, 3,3 s | `logs-wasm-simd/selftest-100k.txt` |
| Mutationstest: Rundung 16 -> 15 absichtlich eingebaut | Selbsttest meldete viele Fehler, danach zurueckgesetzt | Sitzungslog |
| 171 JVT-Vektoren 8 Bit 4:2:0 (`vectors/*`, `frext/*`) gegen ffmpeg Frame fuer Frame | 171 von 171 `BITGLEICH` | `logs-wasm-simd/conf-v5.tsv` |
| 11 Clips (orig, orig-150f, crop, bbb-720p-600f, big_buck_bunny-60s/-120f, elephants_dream-60s, sintel-60s/-120f, tears_of_steel-60s, tears-150f), z. B. 1902 Frames 1080p | 11 von 11 `BITGLEICH`, 0 abweichende Frames | dto. |
| Nicht unterstuetzte Vektoren (wie im Original): FM1_BT_B, FM1_FT_E (FMO), sp1_bt_a, sp2_bt_b (SP) | weiter abweichend/Fehler wie vorher, 20 Vektoren uebersprungen (10 Bit / 4:2:2) | dto. |

Hinweis: Der Grenz-Fenster-Pfad `luma_mc_boundary_window` hat keinen eigenen Unit-Test (er nutzt den getesteten
`luma_mc_block` auf einem Fenster); seine Korrektheit ist durch die 171 Vektoren (viele mit Raenderzugriffen, auch
MBAFF/Feld) und die Clips belegt.

Reproduktion:
```
cd /work/study/decoders/fork/wasm-bench
./build-guest.sh v5                 # Gastmodul -> target-fork-guest-v5
./conf2.sh v5                       # alle Vektoren + Clips gegen ffmpeg -> logs-wasm-simd/conf-v5.tsv
# Selbsttest (Host-Binary selftest, Modul aus selftest/):
RUSTFLAGS="-C target-feature=+simd128" CARGO_TARGET_DIR=../../target-fork-selftest \
  cargo build --offline --release --target wasm32-unknown-unknown --manifest-path selftest/Cargo.toml
../../target-fork-host/release/selftest ../../target-fork-selftest/wasm32-unknown-unknown/release/h264selftest.wasm 100000
```

## 6. Messung vorher/nachher

Fuel je Frame (deterministisch) und CPU-Zeit je Frame (Median von 3 Laeufen ohne Fuel-Zaehlung, wasmtime Cranelift,
ein Thread). Rohdaten `logs-wasm-simd/meas.tsv` (alle Staende). "Vorher" = unveraendertes 0.6.1 als Scalar-WASM.

| Clip (Aufloesung) | Fuel/Frame vorher | nachher | Faktor | ms/Frame vorher | nachher | Faktor |
|---|---:|---:|---:|---:|---:|---:|
| orig-150f (640x360) | 105,1 M | 39,6 M | 2,66 | 7,33 | 3,53 | 2,08 |
| bbb-720p-600f (1280x720) | 275,1 M | 111,9 M | 2,46 | 18,12 | 9,17 | 1,98 |
| tears-150f (1280x534) | 417,4 M | 147,0 M | 2,84 | 28,93 | 12,87 | 2,25 |
| sintel-120f (1920x818) | 883,2 M | 326,1 M | 2,71 | 61,50 | 29,67 | 2,07 |
| big_buck_bunny-120f (1920x1080) | 485,3 M | 230,0 M | 2,11 | 30,83 | 18,50 | 1,67 |

Ziel (mindestens 1,5x weniger Fuel und Zeit) in allen fuenf Faellen erreicht.

Stufenweise Messung (Fuel/Frame in Mio.; jede Stufe enthaelt die vorherige):

| Stufe | orig-150f | bbb-720p | tears | sintel | bbb-1080p |
|---|---:|---:|---:|---:|---:|
| 0 Original scalar | 105,1 | 275,1 | 417,4 | 883,2 | 485,3 |
| 1 Zeilenkerne MC, Chroma-Bilinear, Bi-Avg, Gewichtung, Deblock-Linien | 53,9 | 140,2 | 201,8 | 418,0 | 262,1 |
| 2 + Luma-Blockkern | 50,7 | 131,4 | 187,3 | 381,8 | 249,2 |
| 3 + IDCT 4x4/8x8, Residuum-Add | 50,4 | 130,5 | 181,3 | 376,5 | 246,7 |
| 4 + Chroma-Deblock `_v8`, Glue (finalize/ref_poc/tC0) | 48,3 | 123,8 | 173,1 | 357,8 | 233,7 |
| 5 + Randfall-Luma-Fenster | 39,6 | 111,9 | 147,0 | 326,1 | 230,0 |

CPU-ms je Stufe (Median) finden sich in `meas.tsv`; sie folgen dem Fuel mit etwas flacherem Verlauf (die
SIMD-Befehle kosten pro Fuel-Einheit mehr Zeit als skalare Befehle, deshalb ist der Zeitfaktor kleiner als der Fuel-Faktor).
Die Messungen der Stufen 2 bis 4 liefen teils bei Load 3 bis 5, daher sind die ms dort verrauscht; Fuel ist davon unabhaengig.

Ergebnis je Kern (Stufe 1 bis 5, Bereichs-Fuel in Mio., big_buck_bunny-120f, Basis -> Fork, `fp-table-base-v5.txt`):
MC Luma 10607 -> 1216, Gewichtung 12346 -> 1824, Kantenfilter 7850 -> 1418, IDCT 880 -> 273, Residuum-Add 1295 -> 498,
MC Chroma 3536 -> 2321, Intra 903 -> 593 (Nebeneffekt des Inlinings).

Kein Kern ohne Wirkung: Der IDCT-Kern bringt nur 0,5 bis 3 % am Gesamt-Fuel (IDCT ist 1 bis 1,5 % des Originals), ist aber
messbar positiv (Bereich 2,4 bis 3,2x) und wurde behalten. Die Zeitaenderung der Stufe 3 liegt im Rauschen (Load 3 bis 4).

## 7. Hochrechnung: 2-Stunden-Film (24 fps = 172 800 Frames, ein Thread, wasmtime)

Zeit = ms/Frame x 172 800, linear skaliert. Die Clips sind Ausschnitte (Animationsfilme, ein CAVLC-Film), Spielfilm-Material
mit mehr Rauschen/Korn kann teurer sein. Unsicherheit daher grob 0,7x bis 1,5x.

| Auflosung | Zeit/Frame (nachher) | 2-h-Film nachher | zum Vergleich vorher | Spanne (0,7 bis 1,5x) |
|---|---|---|---|---|
| 720p | 9,2 ms (bbb-720p) bis 17,4 ms (tears, auf 720p-Flaeche hochgerechnet) | 26 bis 50 min | 52 min bis 1,9 h | 18 min bis 75 min |
| 1080p | 18,5 ms (bbb) bis 39 ms (sintel, auf 1080p hochgerechnet) | 53 min bis 1,9 h | 1,5 h bis 3,9 h | 37 min bis 2,8 h |

Echtzeit (Film so lang wie die Laufzeit, 2 h) wird mit einem Thread fuer 720p sicher, fuer 1080p wahrscheinlich
erreicht (unterer Teil der Spanne klar, oberer Teil knapp). Fuel-Basis: 172 800 x 0,111 G = 19,3 T (720p) bzw. 172 800 x 0,23 G = 39,7 T (1080p).

## 8. Restprofil und nicht umgesetzt

Nach Stufe 5 (big_buck_bunny-120f): run_slice 14 %, MB-Glue 11 %, MC Chroma 8,4 % (Rest Glue: `chroma_mc_strided`,
`predict_chroma_part` mit Nullinitialisierung, Division/`rem_euclid`), MV-Praediktion 7 %, Skip-MB 7,4 %, Chroma-Glue 8,2 %,
Deblock Rahmen 7,1 %, Bs 4,1 %. Das ist fast nur Kontrollfluss/Glue, nicht SIMD-geeignet; Weiteres waere:
(a) Chroma-MC-Glue entschlacken (Grenzfenster analog zu Luma, Schaetzung 3 bis 5 % Fuel), (b) `predict_chroma_part`
ohne Nullinitialisierung, (c) `derive_bs`/`check_mv_diff` auf Blockbasis, (d) `dequant_8x8` (1 bis 2,7 %). Keine
weitere SIMD-Flaeche bleibt, die mehr als ca. 3 % bringt. Entropiedekodierung (CABAC/CAVLC 3 bis 15 %) ist
sequentiell und nicht per SIMD zu beschleunigen.

## 9. Fuzz, Modul

| Pruefung | Ergebnis |
|---|---|
| 200 verstuemmelte Kopien von `CABA3_TOSHIBA_E.264` (`target-tools/release/mutate`, Seeds 1..200), je Lauf Timeout 60 s, `ulimit -v 8 GB` | 200 von 200 ok, 0 Panics/Traps, 0 Haenger |
| 200 verstuemmelte Kopien von `CAMA3_Sand_E.264` (MBAFF/Feld) | 200 von 200 ok, 0 Panics/Traps, 0 Haenger |
| WASM-Imports | 0 (`imports=0`, im Selbsttest- und Gastmodul) |
| Modulgroesse Gast (Bench-Gast mit FNV-Hash) | Original 912 546 B, Fork 979 791 B (+67 245 B, +7,4 %) |
| Speicher | wasmtime-Default (4 GiB virtuell je Instanz) unveraendert, kein Limit gesetzt |

Zaehlweise: Panic im Gast wird zur Trap (`trap` nicht leer), Haenger ueber `timeout`. Fuzz-Skript `fork/wasm-bench/fuzz2.sh`,
Rohdaten `logs-wasm-simd/fuzz-v5-*.tsv`, `fuzz-summary.txt`.

## 10. Risiken und nicht verifiziert

- Zeitwerte sind bei fremder Last (Load 1,5 bis 5) gemessen; Faktoren schwanken ca. +-10 %. Fuel ist exakt.
- Hochrechnung nutzt Ausschnitte von 120 bis 600 Frames; Szenen mit mehr Detail/Rauschen kosten mehr (Entropie und Residuum).
- Nur ein Host (wasmtime Cranelift, x86-64) gemessen; auf Browser-Engines (V8/SpiderMonkey) und ARM ist das SIMD/Scalar-Verhaeltnis anders.
- Nicht geprueft: 10-Bit, 4:2:2, FMO/SP (im Original ebenfalls nicht unterstuetzt), Multithreading (WASM-Threads nicht genutzt).
- `luma_mc_boundary_window` ohne eigenen Unit-Test (nur ueber Vektoren/Clips abgesichert).
- Kern-Fallbacks (Gewichte >i16, `denom > 7`, ungewoehnliche Blockmasse) sind per Unit-Test geprueft, treten in den Vektoren aber selten auf.
- `unsafe`-Code in `wasm.rs` (Raw-Pointer in den Blockkernen, Bounds ueber je einen `assert!` vorab); Fuzzing ohne Panic/Haenger belegt, aber kein formaler Beweis.
- Patch gegen 0.6.1; Rebase auf neuere Versionen noetig. Das Feature `simd-selftest` (nur Test) ist nicht fuer Produktion.

## 11. Dateien

- `fork/rust_h264/`, `fork/rust_h264-simd.patch`, `fork/PROVENANCE.md`
- `fork/wasm-bench/` (Skripte `build-guest.sh`, `conf2.sh`, `meas.sh`, `fuzz2.sh`, `quick.sh`, Profil-Skripte `fp.sh`, `fp-table.sh`, `build-fuelprof.sh`, `prof.sh`)
- Rohdaten: `logs-wasm-simd/` (`meas.tsv`, `conf-v5.tsv`, `selftest-100k.txt`, `fp-*`, `prof-*`, `dwarf-*`, `fuzz-*`)
