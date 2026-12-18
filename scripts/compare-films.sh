#!/usr/bin/env bash
# Regression an echten Filmen (außerhalb des Repositories): Vergleicht die Ausgabe von `oxiframe hash` (reine
# Rust-Kette, ohne ffmpeg) Byte für Byte mit der ffmpeg-Referenz `oxiframe-ffmpeg-ref hash` (Dev-Crate).
# ffmpeg wird nur für die Referenz gebraucht (Werkzeug) und nur, wenn sie noch nicht im Referenzordner liegt.
# Siehe docs/plan-ohne-ffmpeg.md, Abschnitt 3.3.
#
# Aufruf: scripts/compare-films.sh [--seconds-per-hash S] [--downsample N] [--threads N] [--ref-dir DIR] ORDNER|DATEI ...
#   --ref-dir DIR   Ordner für die Referenz-JSON (Standard: neben den Filmen, Endung .ref.sph<S>[.ds<N>].json)
#   --threads N     zusätzlich zum Lauf mit --threads 1 ein Lauf mit N Threads (Standard: 4)
# Ausgabe: je Film OK, ABWEICHUNG oder ABGELEHNT (die Kette lehnt ab: Grund aus stderr, kein Fehler);
# Exit-Code 1 bei mindestens einer Abweichung.
set -u -o pipefail
cd "$(dirname "$0")/.." || exit 2

SPH=1 DS="" THREADS=4 REF_DIR=""
PATHS=()
while [ $# -gt 0 ]; do
    case "$1" in
        -h | --help) sed -n '2,12p' "$0"; exit 0 ;;
        --seconds-per-hash) SPH=$2; shift ;;
        --downsample) DS=$2; shift ;;
        --threads) THREADS=$2; shift ;;
        --ref-dir) REF_DIR=$2; shift ;;
        *) PATHS+=("$1") ;;
    esac
    shift
done
[ ${#PATHS[@]} -gt 0 ] || { echo "Ordner oder Dateien angeben (siehe --help)" >&2; exit 2; }

TARGET=${CARGO_TARGET_DIR:-target}
cargo build --release -p oxiframe -p oxiframe-ffmpeg-ref >&2 || exit 2
BIN=$TARGET/release/oxiframe
REF=$TARGET/release/oxiframe-ffmpeg-ref
[ -x "$BIN" ] && [ -x "$REF" ] || { echo "Programme nicht gefunden: $BIN, $REF" >&2; exit 2; }

opts=(--seconds-per-hash "$SPH")
suffix=".ref.sph$SPH"
if [ -n "$DS" ]; then opts+=(--downsample "$DS"); suffix+=".ds$DS"; fi
suffix+=".json"

FILES=()
for p in "${PATHS[@]}"; do
    if [ -d "$p" ]; then
        while IFS= read -r f; do FILES+=("$f"); done < <(find "$p" -maxdepth 1 -type f \
            \( -iname '*.mp4' -o -iname '*.mov' -o -iname '*.mkv' -o -iname '*.m4v' -o -iname '*.ts' \
            -o -iname '*.m2ts' -o -iname '*.mts' -o -iname '*.vob' -o -iname '*.mpg' -o -iname '*.mxf' -o -iname '*.avi' \) | sort)
    else FILES+=("$p"); fi
done

TMP=$(mktemp -d "${TMPDIR:-/tmp}/oxiframe-compare.XXXXXX") || exit 2
trap 'rm -rf "$TMP"' EXIT
bad=0 ok=0 rej=0
for f in "${FILES[@]}"; do
    dir=${REF_DIR:-$(dirname "$f")}
    mkdir -p "$dir"
    ref="$dir/$(basename "$f")$suffix"
    if [ ! -s "$ref" ]; then
        command -v ffmpeg >/dev/null || { echo "ffmpeg fehlt, Referenz für $f nicht erzeugbar" >&2; exit 2; }
        "$REF" "${opts[@]}" hash "$f" >"$ref.tmp" 2>/dev/null && mv "$ref.tmp" "$ref" || { rm -f "$ref.tmp"; echo "REFERENZFEHLER $f"; continue; }
    fi
    verdict=OK
    for t in 1 "$THREADS"; do
        "$BIN" "${opts[@]}" --threads "$t" hash "$f" >"$TMP/out" 2>"$TMP/err"
        rc=$?
        if [ $rc -eq 3 ]; then verdict="ABGELEHNT ($(grep -o 'unsupported:[a-z_0-9]*\|decode:[a-z_0-9]*\|[a-z_]*unreliable' "$TMP/err" | head -n 1))"; break; fi
        if [ $rc -ne 0 ] || ! cmp -s "$TMP/out" "$ref"; then verdict="ABWEICHUNG (--threads $t, Exit $rc)"; break; fi
    done
    echo "$verdict  $f"
    case $verdict in OK) ok=$((ok + 1)) ;; ABGELEHNT*) rej=$((rej + 1)) ;; *) bad=$((bad + 1)) ;; esac
done
echo "gleich: $ok, abgelehnt: $rej, Abweichungen: $bad"
[ $bad -eq 0 ]
