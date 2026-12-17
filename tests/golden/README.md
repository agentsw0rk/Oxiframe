# Golden-Werte der ffmpeg-CLI

Festgehaltene Ausgaben der **alten** `oxiframe hash` (ffmpeg-Pfad, Stand `298ac96`) für kleine Clips. Sie sind das
Maß, das die reine Rust-Videokette (`crates/oxiframe-video`) und die spätere ffmpeg-freie CLI treffen müssen
(Plan: `docs/plan-ohne-ffmpeg.md`, Abschnitt 3.3).

## Inhalt

- `clips/`: 28 Clips (64 bis 352 px, 2 bis 4 s, je höchstens 150 KB, zusammen rund 1,6 MB). H.264 in MP4, MKV, TS und
  M2TS (B-Pyramide, Edit-Liste, NTSC, variable Bildrate, Zeitsprung, Startversatz mit Audio, Drehung, SPS-Beschnitt,
  ungerade Größe, 10 Bit, 4:2:2, Grau, MBAFF, Full Range/BT.709), HEVC (Main, Main10), MPEG-2 (MXF 4:2:2, VOB, TS,
  M2TS, MKV) und drei Ablehnungsfälle (`reject_*`).
- `SHA256SUMS`: Prüfsummen der Clips (`sha256sum -c SHA256SUMS` im Ordner `tests/golden`).
- `expected/<clip>.sph<S>.json`: Ausgabe von `oxiframe hash --seconds-per-hash S <clip>` (eine Zeile JSON, mit
  Zeilenumbruch). `S` ist 1 und 0.2, bei sehr kurzen oder Zeitfällen auch 0. `.ds<N>` steht für `--downsample N`.
- `expected/<clip>.sph<S>.reject`: erwarteter Ablehnungsgrund der Kette (`unsupported:<grund>`), wo die alte CLI
  Hashes lieferte, die Kette aber ablehnt; die ffmpeg-Hashes liegen informativ als `.ffmpeg.json` daneben.

Nicht abgedeckt: Container-Beschnitt (MP4 `clap`, Matroska `PixelCrop*`); er lässt sich ohne Byte-Eingriff mit ffmpeg
nicht erzeugen und wird von `tests/video_geometry.rs` geprüft.

## Herkunft und Erzeugung

- Clips: `scripts/make-golden.sh`, ffmpeg 8.1.2 (`8.1.2-2ubuntu2`) mit libx264 (core 165), libx265, aus `lavfi`-Quellen
  (`testsrc2`, leichtes festes Rauschen) mit `-threads 1`, `-fflags +bitexact`, `-flags:v +bitexact`,
  `-map_metadata -1` und festen x264/x265-Parametern. Zwei Läufe liefern gleiche Bytes. Andere ffmpeg- oder
  x264-Versionen erzeugen andere Bytes; **maßgeblich sind die eingecheckten Clips**. Das Skript überschreibt bei
  abweichender SHA-256 nichts ohne `--force`.
- Erwartete Ausgaben: Release-Build der alten CLI (`cargo build --release`, Quelle `298ac96`, ruft ffmpeg 8.1.2 auf),
  dann `scripts/make-golden.sh --expected <oxiframe> --chain <oxiframe-video>`. Dasselbe Skript mit
  `oxiframe-ffmpeg-ref` statt `oxiframe` liefert dieselben Bytes (Abnahme des Dev-Crates).

## Prüfung

- `tests/golden.rs` (ohne ffmpeg): Kette gegen `expected/` (voll und `--skip`) und Prüfsummen.
- `tests/ffmpeg_ref_golden.rs` (mit ffmpeg, sonst übersprungen): `oxiframe-ffmpeg-ref` gegen `expected/`.
- Stufe `golden` in `scripts/run-tests.sh` (läuft auch in `quick`).
