# Herkunft und Lizenz

`third_party/rust_h264/` ist eine geaenderte Kopie des Crates `rust_h264` 0.6.1 (crates.io, Repository
https://github.com/roticv/rust_h264, Lizenz `MIT OR Apache-2.0`; die Dateien LICENSE-MIT und LICENSE-APACHE liegen
unveraendert im Ordner). Die Aenderungen (WASM-simd128-Kerne, siehe `rust_h264-simd.patch`, Diff gegen das
unveraenderte 0.6.1) stehen unter derselben Doppellizenz `MIT OR Apache-2.0`. Ausfuehrliche Herkunftsangaben:
`third_party/rust_h264/ORIGIN.md`.

Pruefung: das unveraenderte 0.6.1 aus der Registry plus `rust_h264-simd.patch` (`patch -p2`) ergibt exakt den Ordner
`third_party/rust_h264/`, bis auf die Auslassungen `Cargo.lock`, `.github/` und `tools/` (Python-Skripte) und die Zusaetze am Ende von `Cargo.toml` (ORIGIN.md).

`oxiframe-video` bindet den Ordner als Pfad-Abhaengigkeit ein (Features `std`, `dev-internals`). Er wird dadurch Workspace-Mitglied;
Crate-Tests, Doctests und Clippy-Lints sind in seiner `Cargo.toml` abgeschaltet (siehe ORIGIN.md), damit die Workspace-Laeufe nur eigenen Code pruefen.

`wasm-bench/` (Messgeruest der Studie, Wasmtime-Host mit Fuel, Gast-cdylib) liegt nicht im Repo.
