#!/usr/bin/env bash
# Kalibrierungs-Eval: baut dichte Filmindizes und ruft `oxiframe eval` je Merge-Distanz auf.
# Aufruf: scripts/run-eval.sh --help
set -u -o pipefail

cd "$(dirname "$0")/.." || exit 2

usage() {
    cat <<'USAGE'
Verwendung: scripts/run-eval.sh [Optionen] [-- weitere Argumente für `oxiframe eval`]

Voraussetzung: Korpus von scripts/make-corpus.sh (manifest.tsv, holdouts.tsv, films.tsv, clips/).

Optionen:
  --corpus DIR     Korpus-Ordner (Standard: testdata/corpus)
  --films DIR      Ordner mit den Filmen für den Index (Standard: testdata/blender)
  --out DIR        Ausgabeordner (Standard: <corpus>/eval); je Merge-Distanz ein Unterordner
  --merge LISTE    Merge-Distanzen, Leerzeichen-getrennt, "aus" = ohne (Standard: "aus")
                   Beispiel: --merge "aus 4 8 16"
  --align-grid     Alignment-Raster mitrechnen
  --index-seconds S  Abstand der Filmindex-Frames in Sekunden (Standard: 0.2; 0 = jeder Frame,
                   Indexname dann films-all-<d>.idx; Bau etwa 45 min CPU)
  -j N             Threads (Standard: Zahl der Kerne)
  -h, --help       diese Hilfe

Je Merge-Distanz entsteht <corpus>/films-<d>.idx (dicht, Standard 0,2 s, Qualität 0, Anfrage und Index mit
derselben Distanz zusammengefasst) und <out>/d-<d>/report.md samt CSVs. Vorhandene Indizes werden
wiederverwendet (löschen, wenn sich die Filme ändern). Der Hash-Cache der Clips liegt in
<corpus>/pdq/ und gilt für alle Distanzen (Zusammenfassen erfolgt nach dem Cache).

Embedding-Teil: Optionen nach "--" (--emb-index i8.emb --emb-index f32.emb --model DIR --cache-dir DIR
--emb-only-subset) gehen an jeden Aufruf; besser einmal direkt `oxiframe --seconds-per-hash 1.0 eval ...`
mit den Embedding-Indizes aufrufen (Filmindizes: `oxiframe embed-index build`).
USAGE
}

CORPUS=testdata/corpus
FILMS=testdata/blender
OUT=""
MERGE="aus"
GRID=()
JOBS=$(nproc 2>/dev/null || echo 2)
ISEC=0.2
while [ $# -gt 0 ]; do
    case "$1" in
        -h | --help) usage; exit 0 ;;
        --corpus) CORPUS=${2:?--corpus braucht ein Argument}; shift ;;
        --films) FILMS=${2:?--films braucht ein Argument}; shift ;;
        --out) OUT=${2:?--out braucht ein Argument}; shift ;;
        --merge) MERGE=${2:?--merge braucht ein Argument}; shift ;;
        --align-grid) GRID=(--align-grid) ;;
        --index-seconds) ISEC=${2:?--index-seconds braucht ein Argument}; shift ;;
        -j) JOBS=${2:?-j braucht ein Argument}; shift ;;
        --) shift; break ;;
        *) echo "Unbekanntes Argument: $1 (siehe --help)" >&2; exit 2 ;;
    esac
    shift
done
EXTRA=("$@")
[ -n "$OUT" ] || OUT=$CORPUS/eval

[ -s "$CORPUS/manifest.tsv" ] || { echo "Korpus fehlt: $CORPUS/manifest.tsv (erst scripts/make-corpus.sh)" >&2; exit 2; }
command -v cargo >/dev/null 2>&1 || { echo "cargo fehlt" >&2; exit 2; }
cargo build --release || exit 1
BIN=${CARGO_TARGET_DIR:-target}/release/oxiframe
[ -x "$BIN" ] || { echo "Binary nicht gefunden: $BIN" >&2; exit 1; }

# Filme: Spalte "pfad" aus films.tsv, sonst alle Videos im Filmordner.
VIDEOS=()
if [ -s "$CORPUS/films.tsv" ]; then
    while IFS=$'\t' read -r film path _; do
        [ "$film" = film ] && continue
        [ -n "$path" ] && [ -f "$path" ] && VIDEOS+=("$path")
    done <"$CORPUS/films.tsv"
fi
if [ ${#VIDEOS[@]} -eq 0 ]; then
    for f in "$FILMS"/*.mp4 "$FILMS"/*.mkv "$FILMS"/*.mov; do [ -f "$f" ] && VIDEOS+=("$f"); done
fi
[ ${#VIDEOS[@]} -gt 0 ] || { echo "keine Filme gefunden (--films)" >&2; exit 2; }

rc=0
for d in $MERGE; do
    merge=()
    [ "$d" = aus ] || merge=(--merge-distance "$d")
    idx=$CORPUS/films-$d.idx
    [ "$ISEC" = 0 ] && idx=$CORPUS/films-all-$d.idx
    if [ ! -s "$idx" ]; then
        echo "== Index $idx"
        tmp=$idx.tmp
        "$BIN" --seconds-per-hash "$ISEC" "${merge[@]}" index build "$tmp" --min-quality 0 "${VIDEOS[@]}" \
            && mv "$tmp" "$idx" || { rm -f "$tmp"; echo "Indexbau fehlgeschlagen ($d)" >&2; rc=1; continue; }
    fi
    echo "== Eval d=$d -> $OUT/d-$d"
    "$BIN" --seconds-per-hash 1.0 "${merge[@]}" eval --corpus "$CORPUS" --pdq-index "$idx" \
        --out "$OUT/d-$d" -j "$JOBS" "${GRID[@]}" "${EXTRA[@]}" || rc=1
done
exit $rc
