#!/usr/bin/env bash
# Erzeugt den Kalibrierungs-Korpus (Anfragevideos mit Wahrheit) aus lokalen Spielfilmen.
# Entwicklungswerkzeug: ffmpeg/ffprobe erzeugen hier nur Testdaten (die CLI `oxiframe` braucht kein ffmpeg).
# Aufruf: scripts/make-corpus.sh --help
set -u -o pipefail
export LC_ALL=C

cd "$(dirname "$0")/.." || exit 2
ROOT=$(pwd)

usage() {
    cat <<'EOF'
Verwendung: scripts/make-corpus.sh [Optionen]

Erzeugt aus lokalen Filmen veränderte Ausschnitte (Positive), Hold-out-Fenster und
Negative samt Wahrheitstabelle (manifest.tsv) für die Schwellen-Kalibrierung.

Optionen:
  --seed N        Startwert für alle Zufallsentscheidungen (Standard: 1)
  --size S        smoke (1 Film, 2 Basis-Clips, 3 Varianten) oder full (Standard: full;
                  je Film 16 Basis-Clips x 18 Varianten)
  --films DIR     Ordner mit den Filmen (Standard: testdata/blender; Endungen mov mp4 mkv
                  avi webm m4v; Film-ID = Dateistamm)
  --out DIR       Ausgabeordner (Standard: testdata/corpus)
  -j N            parallele ffmpeg-Prozesse (Standard: 3, höchstens 8)
  --no-verify     ffprobe-Prüfung aller Clips am Ende auslassen
  -h, --help      diese Hilfe

Ausgaben unter <out>/:
  clips/*.mp4     die Anfragevideos
  manifest.tsv    clip kind film start len tempo transform group emb   (Tab, mit Kopfzeile)
  films.tsv       film pfad dauer fps
  holdouts.tsv    film start ende            (je Film 4 Fenster à 20 s)
  scenes/, aux/   Zwischenergebnisse (Szenenschnitte, Standbild)

Das Skript ist idempotent: vorhandene Clips werden nicht neu kodiert. Gleicher Startwert
ergibt identische TSV-Dateien. Dauer full mit -j 3: knapp eine Stunde (rund 11 GB).
EOF
}

SEED=1 SIZE=full FILMS_DIR=testdata/blender OUT=testdata/corpus JOBS=3 VERIFY=1
while [ $# -gt 0 ]; do
    case "$1" in
        -h | --help) usage; exit 0 ;;
        --seed | --size | --films | --out | -j)
            if [ $# -lt 2 ]; then echo "$1 braucht ein Argument" >&2; exit 2; fi
            case $1 in
                --seed) SEED=$2 ;; --size) SIZE=$2 ;; --films) FILMS_DIR=$2 ;;
                --out) OUT=$2 ;; -j) JOBS=$2 ;;
            esac
            shift ;;
        --seed=*) SEED=${1#*=} ;; --size=*) SIZE=${1#*=} ;; --films=*) FILMS_DIR=${1#*=} ;;
        --out=*) OUT=${1#*=} ;; -j*) JOBS=${1#-j} ;;
        --no-verify) VERIFY=0 ;;
        *) echo "Unbekanntes Argument: $1 (siehe --help)" >&2; exit 2 ;;
    esac
    shift
done
case $SIZE in smoke | full) ;; *) echo "--size muss smoke oder full sein" >&2; exit 2 ;; esac
case $SEED in '' | *[!0-9A-Za-z_.-]*) echo "--seed: nur Buchstaben, Ziffern, _ . -" >&2; exit 2 ;; esac
case $JOBS in '' | *[!0-9]*) echo "-j braucht eine Zahl" >&2; exit 2 ;; esac
if [ "$JOBS" -lt 1 ] || [ "$JOBS" -gt 8 ]; then echo "-j muss zwischen 1 und 8 liegen" >&2; exit 2; fi
for tool in ffmpeg ffprobe sha256sum awk; do
    command -v "$tool" >/dev/null 2>&1 || { echo "FEHLT: $tool ist nicht im PATH" >&2; exit 2; }
done
[ -d "$FILMS_DIR" ] || { echo "Filmordner $FILMS_DIR nicht gefunden" >&2; exit 2; }
FILMS_DIR=$(cd "$FILMS_DIR" && pwd)
mkdir -p "$OUT/clips" "$OUT/scenes" "$OUT/aux" || { echo "Ausgabeordner nicht anlegbar" >&2; exit 2; }
OUT=$(cd "$OUT" && pwd)
CLIPS=$OUT/clips
WORK=$(mktemp -d "$OUT/.work.XXXXXX") || { echo "Arbeitsordner nicht anlegbar" >&2; exit 2; }
rm -f "$CLIPS"/.tmp-* "$OUT"/aux/.tmp-* "$OUT"/scenes/.tmp-* 2>/dev/null

cleanup() {
    local p
    for p in $(jobs -p); do kill "$p" 2>/dev/null; done
    wait 2>/dev/null
    rm -rf "$WORK"
    rm -f "$CLIPS"/.tmp-* "$OUT"/aux/.tmp-* "$OUT"/scenes/.tmp-* 2>/dev/null
}
trap cleanup EXIT
trap 'echo; echo "Abgebrochen."; exit 130' INT TERM

WARNINGS=0
warn() { echo "WARNUNG: $*" >&2; WARNINGS=$((WARNINGS + 1)); }
die() { echo "FEHLER: $*" >&2; exit 1; }

# ---------------------------------------------------------------- Zufall und Zahlen
# rnd KEY -> $R (48 Bit aus sha256("SEED/KEY"))
rnd() {
    local h
    h=$(printf '%s' "$SEED/$1" | sha256sum)
    R=$((16#${h:0:12}))
}
# Zehntelsekunden (ganze Zahl) -> "12.3"
ds() { printf '%d.%d' $(($1 / 10)) $(($1 % 10)); }
# far A0 A1 B0 B1 GAP: Intervalle haben mindestens GAP Abstand
far() { [ $(($2 + $5)) -le "$3" ] || [ "$1" -ge $(($4 + $5)) ]; }

# ---------------------------------------------------------------- Varianten
ALL_VARIANTS=(copy crf23 crf28 crf35 scale50 res360 crop10 crop20 pad43 hflip eq logo noise pal fps15 combo_a combo_b combo_c)
SMOKE_VARIANTS=(copy hflip pal)
EMB_VARIANTS=" copy crf35 scale50 crop10 crop20 hflip eq logo pal combo_b "
PAL_TEMPO=1.04271
EQ_F='eq=brightness=0.08:contrast=1.25:saturation=1.2'
CROP10='crop=trunc(iw*0.9/2)*2:trunc(ih*0.9/2)*2'
CROP20='crop=trunc(iw*0.8/2)*2:trunc(ih*0.8/2)*2'
SCALE50='scale=trunc(iw/4)*2:-2'
RES360='scale=-2:360'
PAL_F="setpts=PTS/$PAL_TEMPO,fps=25"
# variant_spec NAME -> CRF VF LOGO TEMPO (Standard-CRF 23; copy = 18)
variant_spec() {
    CRF=23 VF="" LOGO=0 TEMPO=1
    case $1 in
        copy) CRF=18 ;;
        crf23) ;;
        crf28) CRF=28 ;;
        crf35) CRF=35 ;;
        scale50) VF=$SCALE50 ;;
        res360) VF=$RES360 CRF=28 ;;
        crop10) VF=$CROP10 ;;
        crop20) VF=$CROP20 ;;
        pad43) VF='pad=iw:max(ih\,trunc(iw*3/4/2)*2):0:(oh-ih)/2' ;;
        hflip) VF=hflip ;;
        eq) VF=$EQ_F ;;
        logo) LOGO=1 ;;
        noise) VF='noise=alls=20:allf=t' ;;
        pal) VF=$PAL_F TEMPO=$PAL_TEMPO ;;
        fps15) VF=fps=15 ;;
        combo_a) VF="$CROP10,$RES360" CRF=28 ;;
        combo_b) VF="hflip,$EQ_F" LOGO=1 ;;
        combo_c) VF="$PAL_F,$SCALE50" CRF=28 TEMPO=$PAL_TEMPO ;;
        *) return 1 ;;
    esac
}

# ---------------------------------------------------------------- Filme prüfen
FILM_IDS=() FILM_PATHS=() FILM_DURD=() FILM_DUR=() FILM_FPS=() FILM_W=()

probe_film() { # Pfad -> setzt P_DUR P_FPS P_W; Rückgabe 0 = brauchbar
    local f=$1 out
    out=$(ffprobe -v error -select_streams v:0 \
        -show_entries stream=width,avg_frame_rate:format=duration -of default=nw=1 "$f" 2>/dev/null) || return 1
    P_DUR=$(awk -F= '$1 == "duration" { print $2; exit }' <<<"$out")
    P_W=$(awk -F= '$1 == "width" { print $2; exit }' <<<"$out")
    P_FPS=$(awk -F= '$1 == "avg_frame_rate" { split($2, a, "/"); if (a[2] + 0 > 0) printf "%.3f", a[1] / a[2]; else print "0"; exit }' <<<"$out")
    [ -n "$P_DUR" ] && [ -n "$P_W" ] || return 1
    awk -v d="$P_DUR" 'BEGIN { exit !(d + 0 >= 120) }' || return 1
    # dekodierbar: kurze Stücke aus Mitte und Ende
    local t
    for t in $(awk -v d="$P_DUR" 'BEGIN { printf "%.1f %.1f", d / 2, d - 5 }'); do
        out=$(ffmpeg -nostdin -v error -ss "$t" -t 2 -i "$f" -an -f null - 2>&1)
        [ -z "$out" ] || return 1
    done
    return 0
}

echo "Suche Filme in $FILMS_DIR"
shopt -s nullglob nocaseglob
for f in "$FILMS_DIR"/*.{mov,mp4,mkv,avi,webm,m4v}; do
    id=$(basename "$f"); id=${id%.*}
    if probe_film "$f"; then
        FILM_IDS+=("$id") FILM_PATHS+=("$f") FILM_DUR+=("$P_DUR") FILM_FPS+=("$P_FPS") FILM_W+=("$P_W")
        FILM_DURD+=("$(awk -v d="$P_DUR" 'BEGIN { printf "%d", d * 10 }')")
        echo "  Film $id: $P_DUR s, $P_FPS fps, Breite $P_W"
    else
        warn "Film $f ist defekt, zu kurz oder nicht dekodierbar und wird übersprungen"
    fi
done
shopt -u nullglob nocaseglob
[ "${#FILM_IDS[@]}" -gt 0 ] || die "kein brauchbarer Film in $FILMS_DIR"

# Reihenfolge stabil nach Film-ID sortieren
mapfile -t ORDER < <(for i in "${!FILM_IDS[@]}"; do printf '%s\t%s\n' "${FILM_IDS[$i]}" "$i"; done | sort | cut -f2)
if [ "$SIZE" = smoke ]; then ORDER=("${ORDER[0]}"); fi

{
    printf 'film\tpfad\tdauer\tfps\n'
    for i in "${ORDER[@]}"; do printf '%s\t%s\t%.3f\t%s\n' "${FILM_IDS[$i]}" "${FILM_PATHS[$i]}" "${FILM_DUR[$i]}" "${FILM_FPS[$i]}"; done
} >"$WORK/films.tsv"

# ---------------------------------------------------------------- Szenenschnitte
# scene_cuts IDX -> CUTS (Zehntelsekunden, aufsteigend); Cache in <out>/scenes
scene_cuts() {
    local i=$1 id=${FILM_IDS[$1]} cache
    cache=$OUT/scenes/$id.txt
    if [ ! -s "$cache" ]; then
        echo "  Szenenschnitte für $id ..." >&2
        local tmp="$OUT/scenes/.tmp-$$-$id.txt"
        ffmpeg -nostdin -v info -skip_frame nokey -i "${FILM_PATHS[$i]}" -an \
            -vf "scale=160:-2,select='gt(scene,0.3)',showinfo" -f null - 2>&1 |
            grep -o 'pts_time:[0-9.]*' | cut -d: -f2 |
            awk '{ printf "%d\n", $1 * 10 + 0.5 }' | sort -n -u >"$tmp"
        # leere Datei ist erlaubt (keine Schnitte), aber eine Markierung verhindert Neuberechnung
        echo "# fertig" >>"$tmp"
        mv "$tmp" "$cache"
    fi
    mapfile -t CUTS < <(grep -v '^#' "$cache")
}

# ---------------------------------------------------------------- Plan
MAN=() PLAN=() HOLD=()
HOLDOUT_START=() HOLDOUT_FILM=()
declare -A EMB_SET
POS_ROWS=()  # film start_d end_d group (Positive für die Überlappungsprüfung)

add_row() { # clip kind film start_d len_d tempo transform group emb
    MAN+=("$(printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s' "$1" "$2" "$3" "$(ds "$4")" "$(ds "$5")" "$6" "$7" "$8" "$9")")
}
add_job() { PLAN+=("$(printf '%s\t' "$@")"); }

VARIANTS=("${ALL_VARIANTS[@]}")
NBASE=16
if [ "$SIZE" = smoke ]; then VARIANTS=("${SMOKE_VARIANTS[@]}"); fi
HOLD_LEN=200

plan_film() {
    local i=$1 id=${FILM_IDS[$1]} durd=${FILM_DURD[$1]}
    local -a bs=() bl=() bn=()  # Start, Länge (ds) und Name der Basis-Clips
    local k a s L c

    pick_len() { rnd "$id/$1/len"; case $((R % 3)) in 0) PL=60 ;; 1) PL=150 ;; *) PL=300 ;; esac; }

    scene_cuts "$i"
    # feste Basis-Clips
    pick_len b00; bs[0]=0; bl[0]=$PL
    pick_len b01; bs[1]=$((durd - 600)); bl[1]=$PL
    pick_len b02; bs[2]=-1; bl[2]=$PL
    for c in "${CUTS[@]}"; do if [ "$c" -ge 50 ]; then bs[2]=$c; break; fi; done
    [ "${bs[2]}" -ge 0 ] || bs[2]=200
    pick_len b03; bs[3]=-1; bl[3]=$PL
    for c in "${CUTS[@]}"; do if [ $((c + PL)) -le $((durd - 600)) ]; then bs[3]=$c; fi; done
    [ "${bs[3]}" -ge 0 ] || bs[3]=$((durd - 1200))
    for k in 0 1 2 3; do
        if [ $((bs[k] + bl[k] + 5)) -gt "$durd" ]; then bs[k]=$((durd - bl[k] - 5)); fi
        if [ "${bs[k]}" -lt 0 ]; then bs[k]=0; fi
    done

    # Hold-out-Fenster: 4 à 20 s, mindestens 20 s Abstand zu festen Clips und zueinander
    local -a hs=()
    local j ok h
    for j in 0 1 2 3; do
        ok=0
        for ((a = 0; a < 2000; a++)); do
            rnd "$id/holdout/$j/$a"
            s=$((100 + R % (durd - HOLD_LEN - 200 + 1)))
            ok=1
            for k in 0 1 2 3; do far "$s" $((s + HOLD_LEN)) "${bs[k]}" $((bs[k] + bl[k])) 200 || far "${bs[k]}" $((bs[k] + bl[k])) "$s" $((s + HOLD_LEN)) 200 || { ok=0; break; }; done
            [ $ok = 1 ] || continue
            for h in "${hs[@]}"; do far "$s" $((s + HOLD_LEN)) "$h" $((h + HOLD_LEN)) 200 || far "$h" $((h + HOLD_LEN)) "$s" $((s + HOLD_LEN)) 200 || { ok=0; break; }; done
            [ $ok = 1 ] && break
        done
        if [ $ok = 0 ]; then warn "Film $id: Hold-out-Fenster $j nicht platzierbar"; return 1; fi
        hs+=("$s")
    done
    mapfile -t hs < <(printf '%s\n' "${hs[@]}" | sort -n)
    for j in 0 1 2 3; do HOLD+=("$id	${hs[$j]}"); done

    # zufällige Basis-Clips mit >= 15 s Abstand zu jedem Hold-out
    local n
    for ((n = 4; n < NBASE; n++)); do
        local name; name=$(printf 'b%02d' "$n")
        pick_len "$name"; L=$PL
        s=-1
        for ((a = 0; a < 2000; a++)); do
            rnd "$id/$name/s/$a"
            s=$((R % (durd - L - 5 + 1)))
            ok=1
            for h in "${hs[@]}"; do far "$s" $((s + L)) "$h" $((h + HOLD_LEN)) 150 || far "$h" $((h + HOLD_LEN)) "$s" $((s + L)) 150 || { ok=0; break; }; done
            [ $ok = 1 ] && break
            s=-1
        done
        if [ "$s" -lt 0 ]; then warn "Film $id: Basis-Clip $name nicht platzierbar"; continue; fi
        bs[n]=$s; bl[n]=$L
    done

    # Embedding-Teilmenge: 6 Basis-Clips je Film (kleinster Hash)
    local -a keys=()
    for ((n = 0; n < NBASE; n++)); do
        [ -n "${bs[n]:-}" ] || continue
        rnd "$id/emb/b$n"; keys+=("$(printf '%015d b%02d' "$R" "$n")")
    done
    local e
    for e in $(printf '%s\n' "${keys[@]}" | sort | head -n 6 | cut -d' ' -f2); do EMB_SET["$id-$e"]=1; done

    # Auswahl für smoke: b00 und b04
    local -a use=()
    for ((n = 0; n < NBASE; n++)); do [ -n "${bs[n]:-}" ] && use+=("$n"); done
    if [ "$SIZE" = smoke ]; then use=(0 4); EMB_SET=(); EMB_SET["$id-b00"]=1; EMB_SET["$id-b04"]=1; fi

    local v emb g clip
    for n in "${use[@]}"; do
        g=$(printf '%s-b%02d' "$id" "$n")
        POS_ROWS+=("$id	${bs[n]}	$((bs[n] + bl[n]))	$g")
        for v in "${VARIANTS[@]}"; do
            variant_spec "$v"
            emb=0
            if [ "${EMB_SET[$g]:-0}" = 1 ] && [[ $EMB_VARIANTS == *" $v "* ]]; then emb=1; fi
            clip=${g}_$v.mp4
            add_row "$clip" pos "$id" "${bs[n]}" "${bl[n]}" "$TEMPO" "$v" "$g" "$emb"
            add_job "$clip" var "${FILM_PATHS[$i]}" "${bs[n]}" "${bl[n]}" "$v" "${FILM_W[$i]}"
        done
    done

    # Gleichfilm-Negative: je Hold-out-Fenster copy, crf28, hflip
    local nh=4
    if [ "$SIZE" = smoke ]; then nh=1; fi
    for ((j = 0; j < nh; j++)); do
        g=$(printf '%s-h%d' "$id" "$j")
        for v in copy crf28 hflip; do
            clip=${g}_samefilm_$v.mp4
            add_row "$clip" neg "$id" "${hs[$j]}" "$HOLD_LEN" 1 samefilm "$g" 1
            add_job "$clip" var "${FILM_PATHS[$i]}" "${hs[$j]}" "$HOLD_LEN" "$v" "${FILM_W[$i]}"
        done
    done
    return 0
}

for i in "${ORDER[@]}"; do
    echo "Plane Film ${FILM_IDS[$i]}"
    plan_film "$i" || warn "Film ${FILM_IDS[$i]} wird ausgelassen"
done
[ "${#MAN[@]}" -gt 0 ] || die "kein Film konnte geplant werden"

# Filme, die nicht geplant werden konnten, auch aus films.tsv entfernen
{
    head -n 1 "$WORK/films.tsv"
    tail -n +2 "$WORK/films.tsv" | while IFS=$'\t' read -r id rest; do
        if printf '%s\n' "${HOLD[@]}" | grep -q "^$id	"; then printf '%s\t%s\n' "$id" "$rest"; fi
    done
} >"$WORK/films2.tsv"
mv "$WORK/films2.tsv" "$WORK/films.tsv"

{
    printf 'film\tstart\tende\n'
    for h in "${HOLD[@]}"; do
        id=${h%%	*}; s=${h#*	}
        printf '%s\t%s\t%s\n' "$id" "$(ds "$s")" "$(ds $((s + HOLD_LEN)))"
    done
} >"$WORK/holdouts.tsv"

# Prüfung: kein Positiv überlappt ein Hold-out +- 15 s (sonst Abbruch)
for p in "${POS_ROWS[@]}"; do
    IFS=$'\t' read -r pf ps pe pg <<<"$p"
    for h in "${HOLD[@]}"; do
        hf=${h%%	*}; hs0=${h#*	}
        [ "$pf" = "$hf" ] || continue
        if ! far "$ps" "$pe" "$hs0" $((hs0 + HOLD_LEN)) 150 && ! far "$hs0" $((hs0 + HOLD_LEN)) "$ps" "$pe" 150; then
            die "Positiv $pg ($(ds "$ps")-$(ds "$pe") s) liegt näher als 15 s an Hold-out $(ds "$hs0")-$(ds $((hs0 + HOLD_LEN))) s von $pf"
        fi
    done
done
echo "Prüfung OK: kein Positiv überlappt ein Hold-out +- 15 s (${#POS_ROWS[@]} Basis-Clips)"

# ---------------------------------------------------------------- Synthetische Clips
# Standbild aus einem fremden Hold-out-Fenster (nur ein Film: eigenes Fenster)
still_png=""
if [ "${#HOLD[@]}" -gt 0 ]; then
    h0=${HOLD[0]}; sf=${h0%%	*}; ss=${h0#*	}
    for h in "${HOLD[@]}"; do
        if [ "${h%%	*}" != "$sf" ]; then h0=$h; break; fi
    done
    sf=${h0%%	*}; ss=${h0#*	}
    for i in "${!FILM_IDS[@]}"; do [ "${FILM_IDS[$i]}" = "$sf" ] && sp=${FILM_PATHS[$i]}; done
    still_png=$OUT/aux/still_${sf}_$((ss + 100)).png
    if [ ! -s "$still_png" ]; then
        tmp=$OUT/aux/.tmp-$$-still.png
        if ffmpeg -nostdin -v error -y -ss "$(ds $((ss + 100)))" -i "$sp" -frames:v 1 -f image2 "$tmp" && mv "$tmp" "$still_png"; then :
        else rm -f "$tmp"; warn "Standbild nicht erzeugbar"; still_png=""; fi
    fi
fi

SYN=(syn_black syn_blackfade syn_testsrc2 syn_solid)
[ -n "$still_png" ] && SYN+=(syn_still)
for n in "${SYN[@]}"; do
    add_row "$n.mp4" neg - 0 100 1 synthetic "$n" 1
    add_job "$n.mp4" syn "$n" "$still_png"
done
if [ -s testdata/other.mp4 ]; then
    od=$(ffprobe -v error -show_entries format=duration -of csv=p=0 testdata/other.mp4 | awk '{ printf "%d", $1 * 10 + 0.5 }')
    add_row syn_other.mp4 neg - 0 "$od" 1 synthetic syn_other 1
    add_job syn_other.mp4 copyfile "$ROOT/testdata/other.mp4"
fi

# ---------------------------------------------------------------- Kodieren
ENC_THREADS=2
# encode_var CLIP FILM START_DS LEN_DS VARIANT WIDTH
encode_var() {
    local clip=$1 film=$2 sd=$3 ld=$4 v=$5 w=$6
    variant_spec "$v" || return 1
    local pre="crop=trunc(iw/2)*2:trunc(ih/2)*2"
    [ -n "$VF" ] && pre="$VF,$pre"
    local tmp="$CLIPS/.tmp-$$-$clip"
    local -a cmd=(ffmpeg -nostdin -v error -y -ss "$(ds "$sd")" -t "$(ds "$ld")" -i "$film")
    if [ "$LOGO" = 1 ]; then
        local lw=$((w / 10 * 2))
        cmd+=(-f lavfi -t "$(ds "$ld")" -i "testsrc2=size=640x360:rate=25"
            -filter_complex "[0:v]$pre[m];[1:v]scale=$lw:-2,format=rgba,colorchannelmixer=aa=0.8[lg];[m][lg]overlay=main_w-overlay_w-10:10[v]"
            -map "[v]")
    else
        cmd+=(-vf "$pre")
    fi
    cmd+=(-c:v libx264 -preset veryfast -crf "$CRF" -pix_fmt yuv420p -threads "$ENC_THREADS" -an -f mp4 "$tmp")
    "${cmd[@]}" && mv "$tmp" "$CLIPS/$clip"
}
encode_syn() { # CLIP NAME STILL
    local clip=$1 name=$2 still=$3 tmp="$CLIPS/.tmp-$$-$1"
    local -a src
    local common=(-c:v libx264 -preset veryfast -crf 23 -pix_fmt yuv420p -threads "$ENC_THREADS" -an -t 10 -f mp4 "$tmp")
    case $name in
        syn_black) src=(-f lavfi -i "color=c=black:s=640x360:r=25") ;;
        syn_blackfade) src=(-f lavfi -i "color=c=white:s=640x360:r=25,fade=t=in:st=0:d=10") ;;
        syn_testsrc2) src=(-f lavfi -i "testsrc2=size=640x360:rate=25") ;;
        syn_solid) src=(-f lavfi -i "color=c=0x3a7bd5:s=640x360:r=25") ;;
        syn_still) src=(-loop 1 -framerate 25 -i "$still" -vf "scale=trunc(iw/2)*2:trunc(ih/2)*2") ;;
        *) return 1 ;;
    esac
    ffmpeg -nostdin -v error -y "${src[@]}" "${common[@]}" && mv "$tmp" "$CLIPS/$clip"
}

run_job() { # Zeile aus PLAN
    local clip kind a b c d e
    IFS=$'\t' read -r clip kind a b c d e <<<"$1"
    local rc=0 tmp
    case $kind in
        var) encode_var "$clip" "$a" "$b" "$c" "$d" "$e" || rc=1 ;;
        syn) encode_syn "$clip" "$a" "$b" || rc=1 ;;
        copyfile) tmp="$CLIPS/.tmp-$$-$clip"; { cp "$a" "$tmp" && mv "$tmp" "$CLIPS/$clip"; } || rc=1 ;;
    esac
    if [ $rc -eq 0 ]; then echo "ok      $clip"
    else rm -f "$CLIPS/.tmp-$$-$clip"; echo "FEHLER  $clip"; echo "$clip" >>"$WORK/failed.txt"; fi
}

TOTAL=${#PLAN[@]} TODO=0
for line in "${PLAN[@]}"; do
    clip=${line%%	*}
    [ -s "$CLIPS/$clip" ] || TODO=$((TODO + 1))
done
echo "Clips geplant: $TOTAL, zu kodieren: $TODO, vorhanden: $((TOTAL - TODO)) (-j $JOBS)"
T0=$SECONDS
for line in "${PLAN[@]}"; do
    clip=${line%%	*}
    [ -s "$CLIPS/$clip" ] && continue
    while [ "$(jobs -rp | wc -l)" -ge "$JOBS" ]; do wait -n; done
    run_job "$line" &
done
wait
[ "$TODO" -eq 0 ] || echo "Kodieren fertig in $((SECONDS - T0)) s"

# Manifest nur mit tatsächlich vorhandenen Clips
{
    printf 'clip\tkind\tfilm\tstart\tlen\ttempo\ttransform\tgroup\temb\n'
    for row in "${MAN[@]}"; do
        clip=${row%%	*}
        if [ -s "$CLIPS/$clip" ]; then printf '%s\n' "$row"; else warn "Clip $clip fehlt, nicht im Manifest"; fi
    done
} >"$WORK/manifest.tsv"

# ---------------------------------------------------------------- Prüfung aller Clips
BAD=0
if [ "$VERIFY" = 1 ]; then
    echo "Prüfe Clips mit ffprobe ..."
    while IFS=$'\t' read -r clip kind film start len tempo rest; do
        [ "$clip" = clip ] && continue
        out=$(ffprobe -v error -select_streams v:0 -show_entries stream=codec_name:format=duration -of default=nw=1 "$CLIPS/$clip" 2>&1)
        dur=$(awk -F= '$1 == "duration" { print $2; exit }' <<<"$out")
        if [ -z "$dur" ] || ! grep -q '^codec_name=' <<<"$out"; then
            echo "FEHLER  $clip: ffprobe unbrauchbar"; BAD=$((BAD + 1)); continue
        fi
        if ! awk -v d="$dur" -v l="$len" -v t="$tempo" 'BEGIN { e = l / t - d; if (e < 0) e = -e; exit !(e <= 0.1) }'; then
            echo "FEHLER  $clip: Dauer $dur s, erwartet $(awk -v l="$len" -v t="$tempo" 'BEGIN { printf "%.2f", l / t }') s"
            BAD=$((BAD + 1))
        fi
    done <"$WORK/manifest.tsv"
    echo "Prüfung: $BAD fehlerhafte Clips"
fi

# Ergebnis erst jetzt atomar veröffentlichen
for f in films.tsv holdouts.tsv manifest.tsv; do mv "$WORK/$f" "$OUT/$f"; done
n=$(($(wc -l <"$OUT/manifest.tsv") - 1))
echo "Fertig: $n Clips im Manifest, $OUT/{manifest,films,holdouts}.tsv, $WARNINGS Warnungen, $BAD fehlerhafte Clips"
if [ -s "$WORK/failed.txt" ] || [ "$BAD" -gt 0 ]; then exit 1; fi
exit 0
