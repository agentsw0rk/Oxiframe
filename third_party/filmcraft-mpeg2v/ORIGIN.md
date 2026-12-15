# Herkunft von `third_party/filmcraft-mpeg2v`

- Original: Crate `filmcraft-mpeg2v` 0.9.0 von crates.io (erstellt 2026-11-04, eine Version, **kein Repository-Link**
  in den Metadaten). Clean-room-Decoder fuer MPEG-2-Video (ITU-T H.262 / ISO/IEC 13818-2) und MPEG-1.
  Heruntergeladene Datei: `filmcraft-mpeg2v-0.9.0.crate`, entpackt unter `/work/study/formats/crates/` (Studie).
- Lizenz des Originals: `MIT OR Apache-2.0` (Angabe in `Cargo.toml` des Crates; **das Crate enthaelt keine
  Lizenz-Dateien**, daher liegen hier auch keine). Aenderungen stehen unter derselben Doppellizenz.
- Mitgenommen: `src/`, `README.md`, `Cargo.toml` (angepasst). Weggelassen: `tests/` (Orakel-/Leistungstests, brauchen
  ffmpeg und das nicht veroeffentlichte Test-Crate `filmcraft_testkit`), `Cargo.lock`, `Cargo.toml.orig`.

## Aenderungen gegenueber 0.9.0

1. **IDCT:** `src/idct.rs` (f32-IDCT, rundet anders als ffmpeg: 12,7 Mio. von 1,04 Mrd. Bytes wichen ab) ist durch
   `src/idct_ff.rs` ersetzt, einen Nachbau von ffmpegs `ff_simple_idct_{put,add}_int16_8bit`
   (`libavcodec/simple_idct_template.c`, BIT_DEPTH 8, C-Pfad; ffmpeg 8.1.2). MPEG-2 schreibt keine exakte IDCT vor;
   bitgleiche Ausgabe verlangt ffmpegs. `ff_idctdsp_init` waehlt sie bei 8 Bit und `idct_algo` auto
   (`FF_IDCT_AUTO`); die SIMD-Varianten von ffmpeg liefern dasselbe (gemessen, `-cpuflags 0` und SIMD byte-gleich auf
   `xd10`). **Lizenzvermerk:** Algorithmus und Konstanten W1..W7 stammen aus ffmpeg (LGPL-2.1 oder neuer), wie
   `crates/oxiframe-video/src/yuv.rs`; die Datei ist ein Nachbau in eigener Schreibweise (Wrapping-Arithmetik), keine Kopie.
   Alle Rechnungen wrappen wie das C-`int`, damit feindliche Koeffizienten auch in Debug-Builds nicht paniken.
2. **`rayon` entfernt:** Feature `threads` und die Abhaengigkeit sind weg, `Decoder::set_threads` entfaellt, die
   Slice-Zeilen laufen immer nacheinander (WASM hat keine Threads; Ergebnis ist ohnehin gleich).
3. **Groessengrenze:** `Seq::new` weist Sequenzen mit mehr als `MAX_PIXELS = 4096 * 2304` Bildpunkten ab
   (`Error::Unsupported`). Vorher waren bis 16383 x 16383 erlaubt (mehrere Hundert MB je Bild bei feindlichen Kopfdaten;
   der Dekoder haelt bis zu fuenf Bilder).
4. **`Decoder::decode_headers`:** neue Methode: verarbeitet Sequenz-, GOP- und Erweiterungskoepfe (inklusive
   `quant_matrix_extension`, die ueber Bilder hinweg gilt) einer Zugriffseinheit, dekodiert aber die Bilder nicht
   und gibt nichts aus. Fuer den Ueberspring-Modus der Pipeline (reine B-Bilder).
5. **`Cargo.toml`:** normalisierten Kopf durch eigenen ersetzt; `[lib] test = false`, `doctest = false` (die
   Tests des Originals brauchen ffmpeg und `filmcraft_testkit`), `[lints.clippy] all = allow`, damit
   `cargo clippy --workspace -- -D warnings` nur eigenen Code beanstandet (Pfad-Abhaengigkeiten sind sonst
   Workspace-Mitglieder). `[lints.rust] unsafe_code = "forbid"` bleibt.
6. **Tests:** `src/lib.rs` bekommt ein kleines `#[cfg(test)] mod filmcraft_testkit` (Ersatz fuer das nicht
   veroeffentlichte Test-Crate gleichen Namens, `ffmpeg_or_skip`/`fixtures_dir`), damit `cargo clippy --all-targets`
   die Test-Module uebersetzt; die Vergleiche der Generator-Stroeme mit ffmpeg in `synth_tests.rs` verlangen jetzt
   `max diff == 0` statt `<= 4` (und PSNR >= 58 dB).

## Review (eigenes, 2026-12-15)

- `unsafe`: keiner (`unsafe_code = "forbid"`, per `grep` bestaetigt). Kein `build.rs`, keine Makros mit Seiteneffekten,
  keine `std::fs`/`net`/`process`/`env`/Threads-Aufrufe in `src/` (ausser rayon, entfernt, und `Mutex` fuer den
  Fehlerzaehler). Einzige Abhaengigkeit: `thiserror` 2 (Proc-Macro, nur Derive). `OnceLock` fuer die VLC-Tabellen
  (`vlc.rs`), unkritisch (`std`).
- Panics: das Crate setzt `deny(clippy::unwrap_used, expect_used, panic, unimplemented, todo, unreachable)` fuer
  Nicht-Test-Code. Der Bit-Leser liefert hinter dem Ende Nullbits (`bits.rs`), Slice-Fehler sind `Result`.
  Gemessen (`VIDEO_FUZZ=1500`, 3 Stroeme 160x96 4:2:2/4:2:0/nur I): 13 500 Laeufe der Pipeline (je Kopie voll, skip, Teil)
  und 4 500 Laeufe des Dekoders allein (208 562 ausgegebene Bilder, 19 296 gezaehlte Slice-Fehler): 0 Panics, 0 Haenger
  (laengster Lauf 0,02 s). Standard (200 Kopien je Strom): 1 800 Laeufe der Pipeline. Zusaetzlich der Test `truncation_and_mutation_never_panic` des Crates.
- Speicher: Allokationen haengen nur von der Bildgroesse (Sequenzkopf, jetzt begrenzt, siehe 3.) und der
  Paketgroesse ab (`start_codes` legt 16 Byte je Startcode an, also bis zu 4 x Paketgroesse; die Pipeline lehnt
  Pakete ueber 16 MiB ab). Je Bild entstehen zwei Allokationen (`Frame::new`, Ausgabekopie `to_picture`);
  Referenzen sind `Arc<Frame>`, ein Bild wird mit dem naechsten Anker freigegeben. Gemessener Spitzenspeicher
  bei 1080i 4:2:2 ueber 3000 Bilder (Datei ueber `read_at`): 48 MB, 42 MB bei 250 Bildern, also kein Wachstum mit der Bildzahl.
- Bekannte Eigenheiten (kein Fehler, aber zu wissen): `access_units` ist quadratisch in der Zahl der Bilder je
  Aufruf (nur fuer ganze Stroeme in Tests relevant, die Pipeline ruft es nicht auf; `track_from_es` schon);
  die Anzeigereihenfolge folgt wie bei ffmpeg der Ankerordnung, nicht `temporal_reference`; fehlende
  Referenzen (Start an P-Bild) werden mit mittlerem Grau ersetzt; Slice-Fehler werden gezaehlt und das Bild
  trotzdem ausgegeben (die Pipeline bricht ab, weil ffmpegs Fehlerverdeckung anders aussieht).
- wasm32: baut, `std` noetig (`OnceLock`, `Mutex`, `Arc`), keine Threads, kein `no_std`.

## Tests

- Die in-crate-Tests (`src/tests.rs`, `src/synth_tests.rs`, 17 Tests) laufen im Workspace nicht (`test = false`).
  Einmalig ausserhalb gelaufen (Kopie ohne `test = false`; `cargo test --release`): **alle 17 gruen, die Generator-Stroeme (Feldbilder, 16x8, Dual Prime in Feld-
  und Frame-Bildern, 4:2:2 und 4:2:0, TFF und BFF, I/P/B) sind mit der ffmpeg-IDCT bitgleich zu ffmpeg** (Bild fuer Bild,
  `-pix_fmt yuv422p/yuv420p`, 0 Abweichungen). Die f32-IDCT erreichte dort nur max. Differenz 4.
- Ende-zu-Ende gegen ffmpeg und `oxiframe hash`: `tests/video_mpeg2.rs` (Wurzel) und `crates/oxiframe-video/tests/`
  (`mpeg2_robust.rs`, `yuv422.rs`).
