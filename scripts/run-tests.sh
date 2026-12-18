#!/usr/bin/env bash
# Führt alle Prüfungen des Projekts aus (fmt, clippy, Tests, Smoke-Tests mit Videos, Modell, Referenz).
# Aufruf: scripts/run-tests.sh --help
set -u -o pipefail

cd "$(dirname "$0")/.." || exit 2
ROOT=$(pwd)

LOG_DIR=${OXIFRAME_TEST_LOG_DIR:-/tmp/oxiframe-tests}
TESTDATA=${OXIFRAME_TESTDATA_DIR:-testdata}
TAIL_LINES=25

usage() {
    cat <<'EOF'
Verwendung: scripts/run-tests.sh [Optionen] [Stufe ...]

Stufen (kombinierbar, Standard: quick):
  quick       fmt, clippy, cargo test --release und golden
  golden      Golden-Test (tests/golden.rs, tests/cli_chain.rs): reine Rust-Videokette und CLI gegen die
              festgehaltenen Ausgaben der alten ffmpeg-CLI, ohne ffmpeg; mit ffmpeg zusätzlich die Abnahme der
              ffmpeg-Referenz (tests/ffmpeg_ref_golden.rs)
  video       Smoke-Tests der CLI mit echten Videos in testdata/ (die CLI braucht kein ffmpeg; ffmpeg nur, um
              fehlende Testvideos zu erzeugen, sonst wird die Stufe ohne ffmpeg übersprungen)
  model       SigLIP-Tests inkl. Embedding-Index (lädt ein fehlendes Modell; in all nur mit --fetch-model)
  reference   Abgleich mit Metas Referenz-Hashes (nur mit THREATEXCHANGE_DIR)
  long        Langläufer (ignorierte Tests): Alignment-Skalierung (tests/align_long.rs), Index mit
              36 Mio. Hashes (bis zu mehreren GB RAM und Platte; Größe per OXIFRAME_BENCH_FRAMES).
              Bekannte Lücken gibt es derzeit keine (F1 ist geschlossen).
  calib       Kalibrier-Eval mit dem Smoke-Korpus (scripts/make-corpus.sh --size smoke, dann
              scripts/run-eval.sh); braucht die Filme in testdata/blender und ffmpeg
              (erzeugt den Korpus), nur explizit (nicht in all)
  all         quick + video + model + reference (long und calib nur explizit)

Optionen:
  --bench            zusätzlich den ignorierten Index-Benchmark (1 Mio. Hashes) ausführen
  --long             wie die Stufe long (in Verbindung mit all)
  --model-dir DIR    Ordner mit model.safetensors (statt OXIFRAME_SIGLIP_DIR)
  --fetch-model      fehlendes Modell mit scripts/fetch-model.sh laden (ca. 813 MB; die Stufe model tut das ohne Angabe)
  -h, --help         diese Hilfe

Umgebungsvariablen:
  OXIFRAME_TEST_LOG_DIR   Ordner für die Logs je Stufe (Standard: /tmp/oxiframe-tests)
  OXIFRAME_TESTDATA_DIR   Ordner für Testvideos (Standard: testdata)
  OXIFRAME_BENCH_FRAMES   Zahl der Hashes im Index-Skalierungstest der Stufe long (Standard: 36000000)
  OXIFRAME_BENCH_DIR      Ordner für dessen Indexdatei (Standard: <Target-Ordner>/bench, nicht tmpfs)
  OXIFRAME_SIGLIP_DIR     Modellordner für die Stufe model; ohne Angabe wird
                          models/siglip/model.safetensors gesucht
  THREATEXCHANGE_DIR      Checkout von facebook/ThreatExchange für die Stufe reference
  TMPDIR                  Ort für temporäre Dateien (Standard: /tmp)
  NO_COLOR                Farben abschalten

ffmpeg ist nur Entwicklungswerkzeug: Erzeugen von Clips und Referenzvergleiche (Tests überspringen sich
ohne). quick, golden, video und model laufen ohne ffmpeg im PATH, sofern die Testvideos vorhanden sind.

Der Exit-Code ist 0, wenn keine ausgeführte Stufe fehlgeschlagen ist; übersprungene
Stufen zählen nicht als Fehler.

Beispiele:
  scripts/run-tests.sh
  scripts/run-tests.sh quick video
  OXIFRAME_SIGLIP_DIR=models/siglip scripts/run-tests.sh model
  THREATEXCHANGE_DIR=~/ThreatExchange scripts/run-tests.sh all --bench
EOF
}

# ---------------------------------------------------------------- Argumente
WANT_GOLDEN=0 WANT_QUICK=0 WANT_VIDEO=0 WANT_MODEL=0 WANT_REFERENCE=0 WANT_BENCH=0 WANT_LONG=0 WANT_CALIB=0
MODEL_DIR_ARG=""
FETCH_MODEL=0
while [ $# -gt 0 ]; do
    case "$1" in
        -h | --help) usage; exit 0 ;;
        quick) WANT_QUICK=1 ;;
        golden) WANT_GOLDEN=1 ;;
        video) WANT_VIDEO=1 ;;
        model) WANT_MODEL=1 FETCH_MODEL=1 ;;
        reference) WANT_REFERENCE=1 ;;
        all) WANT_QUICK=1 WANT_VIDEO=1 WANT_MODEL=1 WANT_REFERENCE=1 ;;
        long) WANT_LONG=1 ;;
        calib) WANT_CALIB=1 ;;
        --long) WANT_LONG=1 ;;
        --bench) WANT_BENCH=1 ;;
        --fetch-model) FETCH_MODEL=1 ;;
        --model-dir)
            if [ $# -lt 2 ]; then echo "--model-dir braucht ein Argument" >&2; exit 2; fi
            MODEL_DIR_ARG=$2; shift ;;
        --model-dir=*) MODEL_DIR_ARG=${1#*=} ;;
        *) echo "Unbekanntes Argument: $1 (siehe --help)" >&2; exit 2 ;;
    esac
    shift
done
if [ $((WANT_GOLDEN + WANT_QUICK + WANT_VIDEO + WANT_MODEL + WANT_REFERENCE + WANT_BENCH + WANT_LONG + WANT_CALIB)) -eq 0 ]; then
    WANT_QUICK=1
fi
[ $WANT_QUICK = 1 ] && WANT_GOLDEN=1

# ---------------------------------------------------------------- Ausgabe
if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
    C_OK=$'\033[32m' C_ERR=$'\033[31m' C_SKIP=$'\033[33m' C_BOLD=$'\033[1m' C_OFF=$'\033[0m'
else
    C_OK="" C_ERR="" C_SKIP="" C_BOLD="" C_OFF=""
fi

mkdir -p "$LOG_DIR" || { echo "Logordner $LOG_DIR nicht anlegbar" >&2; exit 2; }
WORK=$(mktemp -d "${TMPDIR:-/tmp}/oxiframe-run-tests.XXXXXX") || { echo "Temp-Ordner nicht anlegbar" >&2; exit 2; }
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT
trap 'echo; echo "Abgebrochen."; exit 130' INT TERM

NAMES=() STATUS=() DURS=()
FAILED=0

now_us() { local t=${EPOCHREALTIME/./}; echo "$t"; }
fmt_dur() { # Mikrosekunden -> "12,3 s"
    local us=$1
    printf '%d,%d s' $((us / 1000000)) $(((us % 1000000) / 100000))
}

header() { printf '\n%s== %s ==%s\n' "$C_BOLD" "$1" "$C_OFF"; }

record() { NAMES+=("$1"); STATUS+=("$2"); DURS+=("$3"); }

skip_stage() { # Name, Grund
    header "$1"
    printf '%sÜBERSPRUNGEN%s: %s\n' "$C_SKIP" "$C_OFF" "$2"
    record "$1" "ÜBERSPRUNGEN" "-"
}

# run_stage Name Logname Funktion/Befehl ...
run_stage() {
    local name=$1 logname=$2; shift 2
    local log="$LOG_DIR/$logname.log"
    header "$name"
    printf 'Log: %s\n' "$log"
    local t0 t1 rc
    t0=$(now_us)
    "$@" >"$log" 2>&1
    rc=$?
    t1=$(now_us)
    # Einzelprüfungen aus dem Log anzeigen
    grep -E '^(PRÜFUNG|INFO) ' "$log" | sed -e "s/^PRÜFUNG OK /  ${C_OK}OK${C_OFF}      /" \
        -e "s/^PRÜFUNG FEHLER /  ${C_ERR}FEHLER${C_OFF}  /" -e "s/^INFO /  info    /"
    if [ $rc -eq 0 ]; then
        printf '%sOK%s (%s)\n' "$C_OK" "$C_OFF" "$(fmt_dur $((t1 - t0)))"
        record "$name" "OK" "$(fmt_dur $((t1 - t0)))"
    else
        printf '%sFEHLER%s (Exit-Code %d, %s)\n' "$C_ERR" "$C_OFF" "$rc" "$(fmt_dur $((t1 - t0)))"
        printf -- '--- letzte %d Zeilen von %s ---\n' "$TAIL_LINES" "$log"
        tail -n "$TAIL_LINES" "$log"
        printf -- '--- Vollständiges Log: %s ---\n' "$log"
        record "$name" "FEHLER" "$(fmt_dur $((t1 - t0)))"
        FAILED=1
    fi
    return $rc
}

# ---------------------------------------------------------------- Hilfsfunktionen für Prüfungen
CHECK_FAILS=0
ok() { echo "PRÜFUNG OK $1"; }
fail() { echo "PRÜFUNG FEHLER $1"; CHECK_FAILS=$((CHECK_FAILS + 1)); }
info() { echo "INFO $1"; }
ge() { awk -v a="$1" -v b="$2" 'BEGIN { exit !(a >= b) }'; }
le() { awk -v a="$1" -v b="$2" 'BEGIN { exit !(a <= b) }'; }
# Wert hinter "Query in Target:" (in Prozent) aus einer CLI-Ausgabe
qit() { awk '/^Query in Target:/ { print $4; exit }' <<<"$1"; }
# Zeitversatz (Zahl mit Vorzeichen) aus allen Segmentzeilen, eine je Zeile
offsets() { grep -o 'Versatz [+-][0-9.]*' <<<"$1" | awk '{ print $2 }'; }

# ---------------------------------------------------------------- Binary
BIN="${CARGO_TARGET_DIR:-$ROOT/target}/release/oxiframe"
BIN_READY=0
build_binary() {
    echo "cargo build --release"
    if cargo build --release; then
        if [ -x "$BIN" ]; then BIN_READY=1; return 0; fi
        echo "Binary nicht gefunden: $BIN"
    fi
    return 1
}

# ---------------------------------------------------------------- Testvideos
VIDEO_FILES=(orig.mp4 other.mp4 reenc.mkv clip.mp4 flip.mp4 crop.mp4)
# Alle Testvideos da? Dann braucht die Stufe kein ffmpeg.
videos_present() {
    local f
    for f in "${VIDEO_FILES[@]}"; do [ -s "$TESTDATA/$f" ] || return 1; done
}
# Erzeugt NUR fehlende Testvideos; dafür (und nur dafür) wird ffmpeg gebraucht.
ensure_videos() {
    videos_present && { echo "alle Testvideos in $TESTDATA vorhanden (ffmpeg nicht nötig)"; return 0; }
    command -v ffmpeg >/dev/null 2>&1 || { echo "Testvideos fehlen und ffmpeg ist nicht im PATH (nur zum Erzeugen nötig)"; return 1; }
    local d=$TESTDATA
    mkdir -p "$d" || return 1
    local rc=0
    gen() { # Datei, ffmpeg-Argumente ...
        local f=$1; shift
        if [ -s "$d/$f" ]; then
            echo "vorhanden: $d/$f"
            return 0
        fi
        echo "erzeuge $d/$f"
        local tmp="$d/.tmp-$$-$f"
        if ffmpeg -nostdin -v error -y "$@" "$tmp" && mv "$tmp" "$d/$f"; then
            return 0
        fi
        rm -f "$tmp"
        echo "ffmpeg-Fehler beim Erzeugen von $f"
        return 1
    }
    local x264=(-c:v libx264 -preset veryfast -pix_fmt yuv420p)
    gen orig.mp4 -f lavfi -i "mandelbrot=size=320x240:rate=25" -t 20 "${x264[@]}" || rc=1
    gen other.mp4 -f lavfi -i "life=size=320x240:rate=25:ratio=0.1:random_seed=7:mold=10:life_color=#00ff00:death_color=#aa0000" \
        -t 20 "${x264[@]}" || rc=1
    # Die abhängigen Videos brauchen orig.mp4 (Format über die Endung, daher -f beim Temp-Namen nötig)
    if [ -s "$d/orig.mp4" ]; then
        gen reenc.mkv -i "$d/orig.mp4" -c:v libx264 -preset veryfast -crf 38 -pix_fmt yuv420p -f matroska || rc=1
        gen clip.mp4 -ss 5 -t 8 -i "$d/orig.mp4" "${x264[@]}" -f mp4 || rc=1
        gen flip.mp4 -i "$d/orig.mp4" -vf hflip "${x264[@]}" -f mp4 || rc=1
        gen crop.mp4 -i "$d/orig.mp4" -vf "crop=trunc(iw*0.8/2)*2:trunc(ih*0.8/2)*2" "${x264[@]}" -f mp4 || rc=1
    else
        echo "orig.mp4 fehlt, abhängige Videos nicht erzeugt"
        rc=1
    fi
    return $rc
}

# ---------------------------------------------------------------- Stufen
stage_prereq() {
    local rc=0 tool
    if command -v cargo >/dev/null 2>&1; then echo "gefunden: cargo -> $(command -v cargo)"
    else
        echo "FEHLT: cargo ist nicht im PATH."
        echo "  Rust installieren: https://rustup.rs"
        rc=1
    fi
    # ffmpeg ist nur Entwicklungswerkzeug (Clips erzeugen, Referenzvergleiche), keine Voraussetzung einer Stufe.
    for tool in ffmpeg ffprobe; do
        if command -v "$tool" >/dev/null 2>&1; then echo "gefunden: $tool -> $(command -v "$tool")"
        else echo "Hinweis: $tool nicht gefunden (nur zum Erzeugen fehlender Testvideos und für Referenztests nötig; diese überspringen sich)."; fi
    done
    return $rc
}

stage_fmt() { cargo fmt --check; }
stage_clippy() { cargo clippy --all-targets -- -D warnings; }
stage_unit() { cargo test --release; }
stage_golden() { cargo test --release --test golden --test cli_chain --test ffmpeg_ref_golden -- --nocapture; }

stage_video() {
    CHECK_FAILS=0
    ensure_videos || { fail "Testvideos bereitstellen"; return 1; }
    ok "Testvideos in $TESTDATA bereit"
    build_binary || { fail "Release-Binary bauen"; return 1; }
    ok "Release-Binary gebaut"

    local d=$TESTDATA out rc v n

    # compare orig reenc
    out=$("$BIN" compare "$d/orig.mp4" "$d/reenc.mkv"); rc=$?
    echo "$out"
    v=$(qit "$out")
    if [ $rc -eq 0 ] && [ -n "$v" ] && ge "$v" 90; then ok "compare orig reenc: Query in Target $v % (>= 90 %)"
    else fail "compare orig reenc: Query in Target '${v:-?}' % (erwartet >= 90 %, Exit $rc)"; fi

    # compare orig other
    out=$("$BIN" compare "$d/orig.mp4" "$d/other.mp4"); rc=$?
    echo "$out"
    v=$(qit "$out")
    if [ $rc -eq 0 ] && [ -n "$v" ] && le "$v" 10; then ok "compare orig other: Query in Target $v % (<= 10 %)"
    else fail "compare orig other: Query in Target '${v:-?}' % (erwartet <= 10 %, Exit $rc)"; fi

    # compare --align clip orig
    out=$("$BIN" compare --align "$d/clip.mp4" "$d/orig.mp4"); rc=$?
    echo "$out"
    n=$(offsets "$out" | wc -l)
    v=$(offsets "$out" | head -n 1)
    if [ $rc -eq 0 ] && [ "$n" -eq 1 ] && ge "$v" 4 && le "$v" 6; then ok "compare --align clip orig: ein Segment, Versatz $v s (5 +- 1)"
    else fail "compare --align clip orig: $n Segment(e), Versatz '${v:-?}' (erwartet genau 1 Segment, 5 +- 1 s, Exit $rc)"; fi

    # Index
    local idx="$WORK/test.idx"
    out=$("$BIN" index build "$idx" "$d/orig.mp4" "$d/other.mp4"); rc=$?
    echo "$out"
    if [ $rc -eq 0 ] && [ -s "$idx" ]; then ok "index build orig, other"
    else fail "index build (Exit $rc)"; fi

    out=$("$BIN" index verify "$idx"); rc=$?
    echo "$out"
    if [ $rc -eq 0 ] && grep -q '^in Ordnung' <<<"$out"; then ok "index verify: in Ordnung"
    else fail "index verify (Exit $rc, 'in Ordnung' fehlt)"; fi

    out=$("$BIN" index query "$idx" "$d/clip.mp4"); rc=$?
    echo "$out"
    local first
    first=$(sed -n '2p' <<<"$out")
    if [ $rc -eq 0 ] && grep -q 'orig\.mp4' <<<"$first"; then ok "index query clip: orig.mp4 an erster Stelle"
    else fail "index query clip: erste Trefferzeile '${first:-<leer>}' (erwartet orig.mp4, Exit $rc)"; fi

    out=$("$BIN" index query --align "$idx" "$d/clip.mp4"); rc=$?
    echo "$out"
    first=$(sed -n '2p' <<<"$out")
    v=$(offsets "$out" | head -n 1)
    if [ $rc -eq 0 ] && grep -q 'orig\.mp4' <<<"$first" && [ -n "$v" ] && ge "$v" 4 && le "$v" 6; then
        ok "index query --align clip: orig.mp4, Versatz $v s (5 +- 1)"
    else fail "index query --align clip: Versatz '${v:-?}' (erwartet 5 +- 1 s bei orig.mp4, Exit $rc)"; fi

    # Fehlerfall: kaputte Indexdatei
    local bad="$WORK/bad.idx"
    head -c 100 /dev/urandom >"$bad"
    out=$("$BIN" index verify "$bad" 2>&1); rc=$?
    echo "$out"
    if [ $rc -ne 0 ] && [ $rc -lt 128 ] && ! grep -q 'panicked' <<<"$out"; then ok "index verify auf Müll: Fehler (Exit $rc), kein Absturz"
    else fail "index verify auf Müll: Exit $rc, panicked=$(grep -c panicked <<<"$out") (erwartet Exit 1..127 ohne panic)"; fi

    # Nur informativ: PDQ findet Spiegelung und Zuschnitt nicht
    local f
    for f in flip crop; do
        out=$("$BIN" compare "$d/orig.mp4" "$d/$f.mp4" 2>&1)
        info "compare orig $f: Query in Target $(qit "$out") % (PDQ findet das nicht, erwartet niedrig, nicht geprüft)"
    done

    [ "$CHECK_FAILS" -eq 0 ]
}

resolve_model_dir() {
    local c
    for c in "$MODEL_DIR_ARG" "${OXIFRAME_SIGLIP_DIR:-}" "$ROOT/models/siglip"; do
        if [ -n "$c" ] && [ -f "$c/model.safetensors" ]; then
            (cd "$c" && pwd)
            return 0
        fi
    done
    return 1
}

stage_model() {
    CHECK_FAILS=0
    export OXIFRAME_SIGLIP_DIR=$MODEL_DIR
    echo "Modell: $MODEL_DIR"
    echo "cargo test --release --test embed -- --nocapture"
    if cargo test --release --test embed -- --nocapture; then ok "cargo test --test embed"
    else fail "cargo test --test embed"; fi

    ensure_videos || { fail "Testvideos bereitstellen"; return 1; }
    [ "$BIN_READY" = 1 ] || build_binary || { fail "Release-Binary bauen"; return 1; }

    local d=$TESTDATA out rc v
    for f in flip crop; do
        out=$("$BIN" --seconds-per-hash 1 embed-compare "$d/orig.mp4" "$d/$f.mp4" --model "$MODEL_DIR" --threshold 0.90); rc=$?
        echo "$out"
        v=$(qit "$out")
        if [ $rc -eq 0 ] && [ -n "$v" ] && ge "$v" 90; then ok "embed-compare orig $f: Query in Target $v % (>= 90 %)"
        else fail "embed-compare orig $f: Query in Target '${v:-?}' % (erwartet >= 90 %, Exit $rc)"; fi
    done
    out=$("$BIN" --seconds-per-hash 1 embed-compare "$d/orig.mp4" "$d/other.mp4" --model "$MODEL_DIR" --threshold 0.90); rc=$?
    echo "$out"
    v=$(qit "$out")
    if [ $rc -eq 0 ] && [ -n "$v" ] && le "$v" 10; then ok "embed-compare orig other: Query in Target $v % (<= 10 %)"
    else fail "embed-compare orig other: Query in Target '${v:-?}' % (erwartet <= 10 %, Exit $rc)"; fi

    # Embedding-Index: Tests mit Modell, dann die CLI (build, verify, query --align)
    echo "cargo test --release --test embed_index -- --nocapture"
    if cargo test --release --test embed_index -- --nocapture; then ok "cargo test --test embed_index"
    else fail "cargo test --test embed_index"; fi

    local eidx="$WORK/test.emb" ecache="$WORK/embcache" first
    out=$("$BIN" --seconds-per-hash 1 embed-index build -o "$eidx" --model "$MODEL_DIR" --cache-dir "$ecache" "$d/orig.mp4" "$d/other.mp4"); rc=$?
    echo "$out"
    if [ $rc -eq 0 ] && [ -s "$eidx" ]; then ok "embed-index build orig, other"
    else fail "embed-index build (Exit $rc)"; fi

    out=$("$BIN" embed-index verify "$eidx"); rc=$?
    echo "$out"
    if [ $rc -eq 0 ] && grep -q '^in Ordnung' <<<"$out"; then ok "embed-index verify: in Ordnung"
    else fail "embed-index verify (Exit $rc, 'in Ordnung' fehlt)"; fi

    out=$("$BIN" --seconds-per-hash 1 embed-index query --align "$eidx" "$d/clip.mp4" --model "$MODEL_DIR" --cache-dir "$ecache" --offset-tolerance 2); rc=$?
    echo "$out"
    first=$(sed -n '2p' <<<"$out")
    v=$(offsets "$out" | head -n 1)
    if [ $rc -eq 0 ] && grep -q 'orig\.mp4' <<<"$first" && [ -n "$v" ] && ge "$v" 4 && le "$v" 6; then
        ok "embed-index query --align clip: orig.mp4, Versatz $v s (5 +- 1)"
    else fail "embed-index query --align clip: Versatz '${v:-?}' (erwartet 5 +- 1 s bei orig.mp4, Exit $rc)"; fi
    [ "$CHECK_FAILS" -eq 0 ]
}

stage_reference() { cargo test --release --test reference -- --nocapture; }
stage_long() {
    # Einzelner Test-Thread: Max-RSS (VmHWM) der Messungen soll nicht von parallelen Tests stammen.
    CHECK_FAILS=0
    # Die 4,4 GB große Indexdatei nicht nach /tmp legen (oft tmpfs, belegt dann RAM).
    export OXIFRAME_BENCH_DIR=${OXIFRAME_BENCH_DIR:-${CARGO_TARGET_DIR:-$ROOT/target}/bench}
    mkdir -p "$OXIFRAME_BENCH_DIR" || return 1
    echo "cargo test --release --no-fail-fast --test align_long --test time_base -- --ignored --nocapture --test-threads=1"
    cargo test --release --no-fail-fast --test align_long --test time_base -- --ignored --nocapture --test-threads=1 \
        || CHECK_FAILS=$((CHECK_FAILS + 1))
    echo "cargo test --release --lib -- --ignored --nocapture --test-threads=1 bench_large_index"
    cargo test --release --lib -- --ignored --nocapture --test-threads=1 bench_large_index \
        || CHECK_FAILS=$((CHECK_FAILS + 1))
    [ "$CHECK_FAILS" -eq 0 ]
}
stage_calib() {
    local films=${OXIFRAME_FILMS_DIR:-testdata/blender} corpus=$WORK/corpus
    [ -d "$films" ] || { echo "Filmordner $films fehlt (OXIFRAME_FILMS_DIR)"; return 1; }
    [ -x scripts/make-corpus.sh ] || { echo "scripts/make-corpus.sh fehlt"; return 1; }
    scripts/make-corpus.sh --size smoke --films "$films" --out "$corpus" || return 1
    scripts/run-eval.sh --corpus "$corpus" --films "$films" --out "$corpus/eval" || return 1
    [ -s "$corpus/eval/d-aus/report.md" ] || { echo "report.md fehlt"; return 1; }
    echo "INFO Eval-Bericht: $corpus/eval/d-aus/report.md (wird mit dem Lauf gelöscht)"
}
stage_bench() { cargo test --release -- --ignored bench_one_million --nocapture; }

# ---------------------------------------------------------------- Ablauf
printf '%soxiframe: Prüfungen%s (Logs: %s)\n' "$C_BOLD" "$C_OFF" "$LOG_DIR"

run_stage "Voraussetzungen" prereq stage_prereq
CARGO_OK=1
command -v cargo >/dev/null 2>&1 || CARGO_OK=0
# ffmpeg wird nur gebraucht, um fehlende Testvideos (video, model) oder den Korpus (calib) zu erzeugen.
FFMPEG_OK=1
if ! command -v ffmpeg >/dev/null 2>&1 || ! command -v ffprobe >/dev/null 2>&1; then FFMPEG_OK=0; fi
VIDEOS_OK=1
if ! videos_present && [ $FFMPEG_OK = 0 ]; then VIDEOS_OK=0; fi

NO_CARGO="cargo fehlt (siehe Voraussetzungen)"
NO_VIDEOS="Testvideos in $TESTDATA fehlen und ffmpeg/ffprobe fehlen zum Erzeugen (OXIFRAME_TESTDATA_DIR oder ffmpeg bereitstellen)"

if [ $WANT_QUICK = 1 ]; then
    if [ $CARGO_OK = 1 ]; then
        run_stage "fmt" fmt stage_fmt
        run_stage "clippy" clippy stage_clippy
        run_stage "unit (cargo test)" unit stage_unit
    else
        skip_stage "fmt" "$NO_CARGO"; skip_stage "clippy" "$NO_CARGO"; skip_stage "unit (cargo test)" "$NO_CARGO"
    fi
fi

if [ $WANT_GOLDEN = 1 ]; then
    if [ $CARGO_OK = 1 ]; then run_stage "golden (Videokette)" golden stage_golden
    else skip_stage "golden (Videokette)" "$NO_CARGO"; fi
fi

if [ $WANT_VIDEO = 1 ]; then
    if [ $CARGO_OK = 0 ]; then skip_stage "video (Smoke-Tests)" "$NO_CARGO"
    elif [ $VIDEOS_OK = 0 ]; then skip_stage "video (Smoke-Tests)" "$NO_VIDEOS"
    else run_stage "video (Smoke-Tests)" video stage_video; fi
fi

if [ $WANT_MODEL = 1 ]; then
    if ! resolve_model_dir >/dev/null && [ $FETCH_MODEL = 1 ]; then
        target=${MODEL_DIR_ARG:-${OXIFRAME_SIGLIP_DIR:-$ROOT/models/siglip}}
        echo "Modell fehlt, lade nach $target ..."
        "$ROOT/scripts/fetch-model.sh" "$target" || echo "Laden fehlgeschlagen" >&2
    fi
    if MODEL_DIR=$(resolve_model_dir); then
        if [ $CARGO_OK = 0 ]; then skip_stage "model (SigLIP)" "$NO_CARGO"
        elif [ $VIDEOS_OK = 0 ]; then skip_stage "model (SigLIP)" "$NO_VIDEOS"
        else run_stage "model (SigLIP)" model stage_model; fi
    else
        skip_stage "model (SigLIP)" "kein Modell gefunden. OXIFRAME_SIGLIP_DIR oder --model-dir setzen, oder laden: scripts/fetch-model.sh (oder run-tests.sh all --fetch-model)"
    fi
fi

if [ $WANT_REFERENCE = 1 ]; then
    if [ -z "${THREATEXCHANGE_DIR:-}" ]; then
        skip_stage "reference (Meta)" "THREATEXCHANGE_DIR nicht gesetzt (Checkout von facebook/ThreatExchange mit vpdq und tmk angeben)"
    elif [ $CARGO_OK = 0 ]; then skip_stage "reference (Meta)" "$NO_CARGO"
    else run_stage "reference (Meta)" reference stage_reference; fi
fi

if [ $WANT_BENCH = 1 ]; then
    if [ $CARGO_OK = 1 ]; then run_stage "bench (Index, 1 Mio.)" bench stage_bench
    else skip_stage "bench (Index, 1 Mio.)" "$NO_CARGO"; fi
fi

if [ $WANT_LONG = 1 ]; then
    if [ $CARGO_OK = 1 ]; then run_stage "long (Langläufer, Lücken)" long stage_long
    else skip_stage "long (Langläufer, Lücken)" "$NO_CARGO"; fi
fi

if [ $WANT_CALIB = 1 ]; then
    if [ $CARGO_OK = 1 ] && [ $FFMPEG_OK = 1 ]; then run_stage "calib (Kalibrier-Eval)" calib stage_calib
    else skip_stage "calib (Kalibrier-Eval)" "cargo oder ffmpeg/ffprobe fehlt (der Korpus wird mit ffmpeg erzeugt)"; fi
fi

# ---------------------------------------------------------------- Zusammenfassung
printf '\n%sZusammenfassung%s\n' "$C_BOLD" "$C_OFF"
printf '%-26s %-10s %s\n' "Stufe" "Dauer" "Ergebnis"
printf '%-26s %-10s %s\n' "--------------------------" "----------" "------------"
for i in "${!NAMES[@]}"; do
    case ${STATUS[$i]} in
        OK) col=$C_OK ;;
        FEHLER) col=$C_ERR ;;
        *) col=$C_SKIP ;;
    esac
    printf '%-26s %-10s %s%s%s\n' "${NAMES[$i]}" "${DURS[$i]}" "$col" "${STATUS[$i]}" "$C_OFF"
done
echo
if [ $FAILED -ne 0 ]; then
    printf '%sMindestens eine Stufe ist fehlgeschlagen.%s Logs: %s\n' "$C_ERR" "$C_OFF" "$LOG_DIR"
    exit 1
fi
printf '%sAlle ausgeführten Stufen in Ordnung.%s\n' "$C_OK" "$C_OFF"
exit 0
