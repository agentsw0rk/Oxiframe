# Herkunft von `third_party/rust_h265`

- Original: Crate `rust_h265` 0.4.1 von crates.io (veröffentlicht 2026-11-02/03), Repository
  `https://github.com/roticv/rust_h265` (Autor `roticv`, derselbe wie `rust_h264`, siehe `../rust_h264/ORIGIN.md`).
  Reiner Rust-Dekoder für H.265/HEVC (Main, Main 10, 4:2:0 und 4:4:4 bis 12 Bit; 4:2:2, Monochrom, Screen Content
  lehnt er mit `DecodeError::Unsupported` ab). Geladen am 2026-12-16 mit `cargo vendor` in ein leeres
  Prüfverzeichnis, vor dem Einbinden gelesen und gezählt; Inhalt identisch mit der Kopie der Studie
  (`docs/studie-rust-decoder.md`), nur `.gitignore` fehlt.
- Lizenz des Originals: `MIT OR Apache-2.0` (beide Lizenzdateien liegen bei). Änderungen unter derselben Doppellizenz.
- Mitgenommen: `src/`, `README.md`, `CHANGELOG.md`, `LICENSE-*`, `Cargo.toml` (angepasst). Weggelassen:
  `examples/` (brauchen `minifb`), `testdata/`, `tools/`, `BENCHMARK.md`, `CLAUDE.md`, `.github/`, `Cargo.lock`.

## Änderungen gegenüber 0.4.1

`rust_h265` ist seit Etappe 5 Stufe B eine **Laufzeit-Abhängigkeit** von `oxiframe-video` (`src/hevc.rs`, Original-Hinweis bleibt). `Cargo.toml` und zwei kleine Stellen in `src/decoder.rs`; sonst ist `src/` Byte für Byte der von crates.io:

1. `[dev-dependencies]` (`minifb`, `sha2`) und die `[[example]]`-Einträge entfernt (Beispiele fehlen).
2. `[lib] test = false`, `doctest = false`: die Tests im Crate lesen `testdata/` (nicht mitgenommen).
3. `[lints.clippy] all = allow`, damit `cargo clippy --workspace -- -D warnings` nur eigenen Code beanstandet.
4. `src/decoder.rs` Zeile 2642: `#[cfg(test)]` vor `mod tests` (3 900 Zeilen Tests, brauchen `sha2` und `testdata/`) ist `#[cfg(any())]`,
   damit `cargo clippy --workspace --all-targets` den Test-Code nicht übersetzen muss (`test = false` verhindert das bei `--all-targets` nicht; die
   Tests laufen im Workspace nie). Betrifft nur Test-Code.
5. `src/decoder.rs`, Stufe B: ein Zähler `generated_refs` und `pub fn generated_reference_count()`; `generate_missing_refs` gibt die Zahl der erzeugten Ersatzbilder zurück (Rückgabewert `usize` statt `()`). Grund: ffmpeg verwirft ein Bild mit fehlender Referenz, `rust_h265` rechnet mit einem grauen Ersatzbild weiter (stumm andere Pixel, z. B. `ENTP_A/B_LG_2`, `TSKIP_A_MS_2`). Die Videokette lehnt solche Ströme mit `unsupported:hevc_missing_reference` ab. Das Verhalten des Dekoders ändert sich nicht.

## Review (eigenes, 2026-12-16; Quellen 27 113 Zeilen)

- Abhängigkeiten: **keine** (auch keine transitiven). Kein `build.rs`, keine Proc-Macros (nur `macro_rules!` für
  Transformationen und Bewegungskompensation), kein `extern`/FFI, kein `asm!`, keine Netz-, Prozess-, Datei- oder
  Umgebungszugriffe in `src/` (`std::fs` kommt nur in `#[cfg(test)]` vor, `include_bytes` nur in Tests).
- `unsafe`: 41 Vorkommen, fast alle in `src/shared.rs` (geteilte Tabellen für Bild-/Wellenfront-Threads: Zeiger,
  `from_raw_parts`) und die Aufrufer in `cu_tree.rs`, `decoder.rs`, `wavefront.rs`. Kein `get_unchecked`, kein
  `transmute`, kein `MaybeUninit`, kein `static mut`. Der Pfad ist auch mit einem Thread aktiv (`lend_shared` je Bild),
  also nicht nur bei `with_threads(n)`; die Soundness dieser Tabellen ist **nicht** unabhängig bewiesen (siehe unten).
- Threads: `std::thread::scope`/`spawn`, `mpsc`, `Condvar` nur bei `with_threads(n > 1)`. Standard ist 1 Thread: dann
  läuft alles auf dem aufrufenden Thread (`parallel.rs`: „with one band, or one thread, the work runs directly").
  Die Pipeline ruft `with_threads` nur nativ im Hash-Pfad und in Läufen mit Bildern auf (`HevcDecoder::with_threads`, streng: jeder Fehler wiederholt den Lauf seriell, siehe `docs/plan-performance.md` Abschnitt 16); im WASM-Modul nie (keine Threads).
- `std` nötig (`Arc`, `Mutex`, `Condvar`, `OnceLock`), kein `no_std`; `wasm32-unknown-unknown` baut (Modul 0,85 MB)
  und läuft in wasmtime (gemessen, siehe `docs/plan-weitere-formate.md`, Etappe 5 Stufe A).
- Panics: kein `deny` wie bei filmcraft; 479 `unwrap/expect/panic/assert` im Code, die meisten in `#[cfg(test)]`.
  Nicht-Test-`panic!` nur bei inneren Typfehlern (`pixel.rs`, `dpb.rs`: 8-/16-Bit-Ebene verwechselt) und `unreachable!` in
  `output.rs`. Gemessen: Mutations-Test `rust_h265_mutations_do_not_panic` (1 500 Läufe, Bitflips, Bytewechsel,
  Abschneiden, Doppeln, 160x96 8 und 10 Bit): 0 Panics (604 Läufe mit `Err`). Die Studie hatte mit der gleichen Version 0 Panics
  in ihrem Fuzz (`docs/studie-rust-decoder.md`). In WASM wäre eine Panik ein Trap (Abbruch des Aufrufs), also ein
  benannter Fehler, nie ein falscher Hash.
- Speicher: `DecodeLimits` (Standard: Level-6.2-Bild mit 35,65 Mio. Pixeln oder geschätzt 512 MB je Bild);
  `Decoder::with_limits` setzt engere Grenzen. Je ausgegebenem Bild eine Kopie der Ebenen (`Frame`). Die DPB-Größe ist
  durch den SPS begrenzt (unter 16); fehlende Referenzen erzeugt der Dekoder als Ersatzbilder (siehe Abweichungen).
- Bekannte Abweichungen von ffmpeg: `docs/plan-weitere-formate.md`, Etappe 5 Stufe A, und
  `crates/oxiframe-video/tests/hevc_bitexact.rs` (`KNOWN_DEVIATIONS`).

## Nicht geprüft

- Soundness der `unsafe`-Tabellen in `shared.rs` (nur gelesen, kein Miri-Lauf).
- Verhalten bei Streams außerhalb der 188 FATE-Vektoren und der erzeugten Clips (Mehrschicht-, SHVC-, SCC-Ströme werden
  laut Code abgelehnt oder ignoriert; `nuh_layer_id > 0` wird nicht dekodiert).

## Tests

- Dev-Test `crates/oxiframe-video/tests/hevc_bitexact.rs` (Dekoder allein): 18 mit
  `libx265` erzeugte Clips, optional große Clips und die FATE-Vektoren über Umgebungsvariablen.
- Videokette (Stufe B): `tests/video_hevc.rs` im Wurzelcrate (Ende-zu-Ende gegen `oxiframe hash`, FATE-Vektoren über
  `OXIFRAME_HEVC_VECTORS`) und `crates/oxiframe-video/tests/hevc_fuzz.rs` (Verstümmelung, `HEVC_FUZZ=<n>`).
- Aufruf in der Kette: nie `with_threads`, immer `with_limits` und `with_display_order`.

## Performance Stufe 2 (oxiframe)

6. Neue Datei `src/mc_x86.rs` (nur `x86_64`): SSSE3-/SSE2-Kerne für die Interpolationsfilter der Bewegungskompensation, bitgleich zu den
   skalaren Schleifen in `inter_pred.rs` (Differenztest `mc_x86::selftest`, aufgerufen aus `crates/oxiframe-video/tests/hevc_mc_simd.rs`).
   `src/inter_pred.rs`: `filter_px` (8 Bit) und `filter_v_i16` rufen die Kerne für ganze Gruppen zu 8 Ausgaben, der Rest bleibt skalar;
   `src/lib.rs`: `mod mc_x86` und `mc_x86_selftest`. Ergebnis und Fehlerverhalten des Dekoders ändern sich nicht. Siehe `docs/plan-performance.md`, Abschnitt 13.
