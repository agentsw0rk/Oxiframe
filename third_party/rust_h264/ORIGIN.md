# Herkunft von `third_party/rust_h264`

- Original: Crate `rust_h264` 0.6.1 von crates.io (Repository https://github.com/roticv/rust_h264).
- Lizenz des Originals: `MIT OR Apache-2.0` (Dateien `LICENSE-MIT` und `LICENSE-APACHE` liegen unveraendert hier;
  Urheberangabe in LICENSE-MIT: "Copyright (c) 2025 roticv").
- Aenderungen: der SIMD-Patch `patches/rust_h264-simd.patch` (Diff gegen das unveraenderte 0.6.1):
  WASM-simd128-Kerne (`src/simd/wasm.rs`, `src/simd/selftest.rs`), Anpassungen in `inter_pred.rs`, `deblock.rs`,
  `pixel.rs` u. a. sowie Feature `simd-selftest` in `Cargo.toml`. Ohne `simd128` bleibt der Scalar-Pfad unveraendert.
  Die Aenderungen stehen unter derselben Doppellizenz `MIT OR Apache-2.0`.
- Geprueft: das unveraenderte 0.6.1 aus der Registry plus `patches/rust_h264-simd.patch` ergibt diesen Ordner
  (bis auf die unten genannten Auslassungen).
- Weggelassen gegenueber dem Fork der Studie: `Cargo.lock`, `.github/`, `target/` und der Ordner `tools/`
  (enthielt nur Python-Skripte fuer Konformitaetstests, im Projekt unerwuenscht).
- Weitere Aenderungen an `Cargo.toml` ausser dem Patch (fuer den Workspace-Lauf; Pfad-Abhaengigkeiten werden
  automatisch Workspace-Mitglied, `exclude` und ein eigenes `[workspace]` gehen nicht): `[lib] test = false`,
  `doctest = false` (die Tests brauchen `testdata/`, das im Crate fehlt) und `[lints.clippy] all = allow`, damit
  `cargo clippy --workspace -- -D warnings` nur eigenen Code beanstandet (auch fuer wasm32).
- Performance Stufe 2 (oxiframe, nach dem Patch): native x86-64-Kerne nur in `src/simd/x86.rs` (SSE2: Entblockung,
  Kantentransponierung, gewichtete Bi-Prädiktion `weighted_bi`/`weighted_bi_implicit`), bitgleich zu `src/simd/scalar.rs`
  (Differenztests in `x86.rs`). WASM- und NEON-Dateien unverändert. Siehe `docs/plan-performance.md`, Abschnitte 12 und 13.
- Performance Stufe 3 (oxiframe): `src/threading.rs`: `ThreadedDecoder<M = ()>` mit Etikett je Bild (`decode_nal_with_meta`, `flush_with_meta`), strenger Modus
  (`set_strict`, `flush_strict`: jeder fehlgeschlagene Slice und jede Feldkodierung wird ein Fehler statt verdeckt) und `decode_nal`/`flush` für `M = ()` wie zuvor.
  Genutzt von `oxiframe-video` (`H264Decoder::with_frame_threads`), nie in WASM. Siehe `docs/plan-performance.md`, Abschnitt 14.
