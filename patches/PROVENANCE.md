# Herkunft und Lizenz

`rust_h264/` ist eine geaenderte Kopie des Crates `rust_h264` 0.6.1 (crates.io,
Lizenz `MIT OR Apache-2.0`; die Dateien LICENSE-MIT und LICENSE-APACHE liegen
unveraendert im Ordner). Die Aenderungen (WASM-simd128-Kerne, siehe
`rust_h264-simd.patch`, Diff gegen das unveraenderte 0.6.1) stehen unter
derselben Doppellizenz `MIT OR Apache-2.0`.

`wasm-bench/` ist das Messgeruest der Studie (Wasmtime-Host mit Fuel, Gast-cdylib).
