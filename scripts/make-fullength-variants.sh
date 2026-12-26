#!/usr/bin/env bash
# Erzeugt Volllängen-Fassungen der vier Blender-Filme für die Duplikat-Auswertung (docs/plan-duplikate.md,
# Abschnitt 5.2 und 7, Stufe 1) samt Wahrheitsdatei.
# Entwicklungswerkzeug: ffmpeg/ffprobe erzeugen hier nur Testdaten (die CLI `oxiframe` braucht kein ffmpeg).
# Kein Python. Aufruf: scripts/make-fullength-variants.sh --help
set -u -o pipefail
export LC_ALL=C

cd "$(dirname "$0")/.." || exit 2

usage() {
    cat <<'EOF'
Verwendung: scripts/make-fullength-variants.sh --out DIR [Optionen]

Erzeugt je Film mehrere Fassungen mit bekannter Beziehung (Vollduplikat, Teilkopie, Schnittfassung,
Logo) und bekannter Spurausstattung (Ton, Sprachen, Untertitel inkl. forced/SDH, Kommentarspur, `und`).

Optionen:
  --out DIR       Ausgabeordner (Pflicht; neu, unter /work, nicht im Git)
  --size S        smoke (nur elephants_dream, erste 60 s, alle Varianten: Prüfung des Skripts) oder
                  full (Standard: 4 Filme in voller Länge, 30 Fassungen)
  --films DIR     Ordner mit den Quellfilmen (Standard: testdata/blender; Film-ID = Dateistamm)
  -j N            parallele ffmpeg-Prozesse (Standard: 2, höchstens 4); je Prozess 3 Threads
  --no-verify     ffprobe-Prüfung am Ende auslassen
  -h, --help      diese Hilfe

Ausgaben unter <out>/:
  <film>/<variante>.<endung>   die Fassungen
  truth.csv                    file,group,relation,expected,group_status,notes
  _aux/                        selbst geschriebene SRT-Dateien, make.log

Spalte `relation`: base, K1 (bitgleiche Kopie), K2 (Re-Encode/anderer Container/Remux), K3 (andere
Auflösung, Tempo), K4_contained (Teilkopie), K4_cut (Schnittfassung), K5_logo (Logo eingeblendet).
Spalte `expected`: keep, dispensable, needs_decision (Spur fehlt in der behaltenen Fassung),
related_only (nur Beziehung, nie entbehrlich). `group_status`: ok oder conflict.

Idempotent: vorhandene Dateien werden nicht neu erzeugt.
EOF
}

OUT="" SIZE=full FILMS_DIR=testdata/blender JOBS=2 VERIFY=1
while [ $# -gt 0 ]; do
    case "$1" in
        -h | --help) usage; exit 0 ;;
        --out | --size | --films | -j)
            if [ $# -lt 2 ]; then echo "$1 braucht ein Argument" >&2; exit 2; fi
            case $1 in --out) OUT=$2 ;; --size) SIZE=$2 ;; --films) FILMS_DIR=$2 ;; -j) JOBS=$2 ;; esac
            shift ;;
        --out=*) OUT=${1#*=} ;; --size=*) SIZE=${1#*=} ;; --films=*) FILMS_DIR=${1#*=} ;; -j*) JOBS=${1#-j} ;;
        --no-verify) VERIFY=0 ;;
        *) echo "Unbekanntes Argument: $1 (siehe --help)" >&2; exit 2 ;;
    esac
    shift
done
[ -n "$OUT" ] || { echo "--out ist Pflicht" >&2; exit 2; }
case $SIZE in smoke | full) ;; *) echo "--size muss smoke oder full sein" >&2; exit 2 ;; esac
case $JOBS in '' | *[!0-9]*) echo "-j braucht eine Zahl" >&2; exit 2 ;; esac
if [ "$JOBS" -lt 1 ] || [ "$JOBS" -gt 4 ]; then echo "-j muss zwischen 1 und 4 liegen" >&2; exit 2; fi
for tool in ffmpeg ffprobe awk cp mv; do
    command -v "$tool" >/dev/null 2>&1 || { echo "FEHLT: $tool ist nicht im PATH" >&2; exit 2; }
done
[ -d "$FILMS_DIR" ] || { echo "Quellordner $FILMS_DIR nicht gefunden" >&2; exit 2; }
FILMS_DIR=$(cd "$FILMS_DIR" && pwd)
REPO=$(pwd)
mkdir -p "$OUT/_aux" || { echo "Ausgabeordner nicht anlegbar" >&2; exit 2; }
OUT=$(cd "$OUT" && pwd)
case $OUT in "$REPO"/*) echo "Ausgabe darf nicht im Repository liegen: $OUT" >&2; exit 2 ;; esac

ENC_THREADS=3
LIMIT="" # Sekunden (smoke: 60), leer = ganze Länge
FILMS=(big_buck_bunny elephants_dream sintel tears_of_steel)
if [ "$SIZE" = smoke ]; then FILMS=(elephants_dream); LIMIT=60; fi

# Varianten je Film (full: 30 Fassungen; smoke: alle Arten in einem Film, damit das Skript vollständig geprüft wird)
variants_of() {
    if [ "$SIZE" = smoke ]; then echo "a_orig b_copy c_lowres d_pal e_conflict f_hevc g_partial h_cut i_logo j_noaudio k_ts l_und"; return; fi
    case $1 in
        elephants_dream) echo "a_orig b_copy c_lowres d_pal g_partial i_logo j_noaudio" ;;
        big_buck_bunny) echo "a_orig b_copy c_lowres e_conflict f_hevc h_cut k_ts l_und" ;;
        sintel) echo "a_orig c_lowres d_pal e_conflict g_partial h_cut i_logo j_noaudio" ;;
        tears_of_steel) echo "a_orig b_copy c_lowres d_pal f_hevc h_cut k_ts" ;;
    esac
}
ext_for() { # film variante
    case $2 in
        a_orig | b_copy | d_pal | f_hevc | h_cut | i_logo | l_und) echo mkv ;;
        e_conflict) if [ "$1" = sintel ]; then echo mkv; else echo mp4; fi ;;
        k_ts) echo ts ;;
        *) echo mp4 ;;
    esac
}

find_source() {
    local f
    for f in "$FILMS_DIR/$1".{mov,mp4,mkv,avi,webm,m4v}; do [ -f "$f" ] && { echo "$f"; return 0; }; done
    return 1
}

# SRT-Datei: je 20 s ein Cue (3 s lang), bis zur Dauer
write_srt() { # Datei Text Dauer
    awk -v text="$2" -v dur="$3" '
        function ts(s,   h, m, x, r) { h = int(s / 3600); m = int((s - h * 3600) / 60); x = s - h * 3600 - m * 60
            r = sprintf("%02d:%02d:%06.3f", h, m, x); gsub(/\./, ",", r); return r }
        BEGIN { n = 0; for (t = 5; t < dur; t += 20) { n++; printf "%d\n%s --> %s\n%s %d\n\n", n, ts(t), ts(t + 3), text, n } }' >"$1.tmp" && mv "$1.tmp" "$1"
}

LOG=$OUT/_aux/make.log
: >"$LOG"
log() { echo "$*" | tee -a "$LOG" >&2; }
T0=$(date +%s)

declare -A SRC DUR
for f in "${FILMS[@]}"; do
    s=$(find_source "$f") || { log "FEHLT: Quellfilm $f in $FILMS_DIR"; exit 2; }
    d=$(ffprobe -v error -show_entries format=duration -of default=nw=1:nk=1 "$s")
    SRC[$f]=$s
    if [ -n "$LIMIT" ]; then DUR[$f]=$LIMIT; else DUR[$f]=${d%.*}; fi
    mkdir -p "$OUT/$f"
    log "Quelle $f: $s, Dauer ${DUR[$f]} s"
done
# Dieselben SRT-Dateien für alle Filme (Dauer = längste Dauer)
maxd=0
for f in "${FILMS[@]}"; do [ "${DUR[$f]}" -gt "$maxd" ] && maxd=${DUR[$f]}; done
write_srt "$OUT/_aux/eng.srt" "English line" "$maxd"
write_srt "$OUT/_aux/deu.srt" "Deutsche Zeile" "$maxd"
write_srt "$OUT/_aux/deu_forced.srt" "Erzwungen" "$maxd"

TLIM=()
[ -n "$LIMIT" ] && TLIM=(-t "$LIMIT")

PAL=1.041667 # 25/24
V264=(-c:v libx264 -preset veryfast -pix_fmt yuv420p -fps_mode cfr -threads "$ENC_THREADS")

# encode FILM VARIANTE; Rückgabe 0 = erfolgreich
encode() {
    local film=$1 v=$2 src=${SRC[$1]} d=${DUR[$1]} ext out tmp
    ext=$(ext_for "$film" "$v")
    out=$OUT/$film/$v.$ext
    tmp=$OUT/$film/.tmp-$v.$ext
    [ -s "$out" ] && return 0
    rm -f "$tmp"
    local A="$OUT/_aux" fmt=matroska
    local -a SRCIN=("${TLIM[@]}" -i "$src")
    case $ext in mp4) fmt=mp4 ;; ts) fmt=mpegts ;; esac
    local -a cmd=(ffmpeg -nostdin -v error -y)
    case $v in
        a_orig) # Original-Bild (Copy), Ton eng, Untertitel eng und deu
            cmd+=("${SRCIN[@]}" -i "$A/eng.srt" -i "$A/deu.srt" -map 0:v:0 -map 0:a:0 -map 1 -map 2
                -c:v copy -c:a copy -c:s srt -metadata:s:a:0 language=eng -metadata:s:s:0 language=eng -metadata:s:s:1 language=deu) ;;
        c_lowres) # 360p, crf 35, MP4, Ton eng (AAC)
            cmd+=("${SRCIN[@]}" -map 0:v:0 -map 0:a:0 -vf scale=-2:360 "${V264[@]}" -crf 35
                -c:a aac -b:a 96k -ac 2 -metadata:s:a:0 language=eng -movflags +faststart) ;;
        d_pal) # PAL-Tempo 25/24, 75 % Höhe, crf 28, Ton mit atempo
            cmd+=("${SRCIN[@]}" -map 0:v:0 -map 0:a:0 -vf "setpts=PTS/$PAL,fps=25,scale=-2:trunc(ih*0.75/2)*2" "${V264[@]}" -crf 28
                -af "atempo=$PAL" -c:a aac -b:a 128k -ac 2 -metadata:s:a:0 language=eng) ;;
        e_conflict)
            if [ "$film" = sintel ]; then # Ton eng, fra, eng-Kommentar; Untertitel deu SDH und deu forced
                cmd+=("${SRCIN[@]}" -i "$A/deu.srt" -i "$A/deu_forced.srt" -map 0:v:0 -map 0:a:0 -map 0:a:0 -map 0:a:0 -map 1 -map 2
                    -vf scale=-2:360 "${V264[@]}" -crf 30 -c:a aac -b:a 96k -ac 2 -c:s srt
                    -metadata:s:a:0 language=eng -metadata:s:a:1 language=fra -metadata:s:a:2 language=eng
                    -disposition:a:2 comment -metadata:s:s:0 language=deu -disposition:s:0 hearing_impaired
                    -metadata:s:s:1 language=deu -disposition:s:1 forced)
            else # MP4: Ton eng und fra, Untertitel deu (mov_text)
                cmd+=("${SRCIN[@]}" -i "$A/deu.srt" -map 0:v:0 -map 0:a:0 -map 0:a:0 -map 1
                    -vf scale=-2:360 "${V264[@]}" -crf 30 -c:a aac -b:a 96k -ac 2 -c:s mov_text
                    -metadata:s:a:0 language=eng -metadata:s:a:1 language=fra -metadata:s:s:0 language=deu -movflags +faststart)
            fi ;;
        f_hevc) # HEVC Main 8 Bit, crf 28, Ton eng (Copy)
            cmd+=("${SRCIN[@]}" -map 0:v:0 -map 0:a:0 -vf "crop=trunc(iw/2)*2:trunc(ih/2)*2" -c:v libx265 -preset veryfast -crf 28 -pix_fmt yuv420p
                -x265-params "log-level=error:pools=$ENC_THREADS" -c:a copy -metadata:s:a:0 language=eng) ;;
        g_partial) # Teilkopie: 90 s ab 120 s (smoke: 15 s ab 10 s), 360p
            local ss=120 ln=90
            [ -n "$LIMIT" ] && { ss=10; ln=15; }
            cmd+=(-ss "$ss" -t "$ln" -i "$src" -map 0:v:0 -map 0:a:0 -vf scale=-2:360 "${V264[@]}" -crf 30
                -c:a aac -b:a 96k -ac 2 -metadata:s:a:0 language=eng -movflags +faststart) ;;
        h_cut) # Schnittfassung: Sekunden 200..260 entfernt (smoke: 25..35), 360p
            local c0=200 c1=260
            [ -n "$LIMIT" ] && { c0=25; c1=35; }
            cmd+=("${SRCIN[@]}" -filter_complex
                "[0:v:0]scale=-2:360,split[va][vb];[va]trim=0:$c0,setpts=PTS-STARTPTS[v1];[vb]trim=$c1,setpts=PTS-STARTPTS[v2];[v1][v2]concat=n=2:v=1:a=0[v];[0:a:0]asplit[aa][ab];[aa]atrim=0:$c0,asetpts=PTS-STARTPTS[a1];[ab]atrim=$c1,asetpts=PTS-STARTPTS[a2];[a1][a2]concat=n=2:v=0:a=1[a]"
                -map "[v]" -map "[a]" "${V264[@]}" -crf 28 -c:a aac -b:a 96k -ac 2 -metadata:s:a:0 language=eng) ;;
        i_logo) # Logo (testsrc2, 20 % Breite, Alpha 0,8, oben rechts) in voller Auflösung, crf 23
            local w lw
            w=$(ffprobe -v error -select_streams v:0 -show_entries stream=width -of default=nw=1:nk=1 "$src")
            lw=$(awk -v w="$w" 'BEGIN { printf "%d", int(w / 10) * 2 }')
            cmd+=("${SRCIN[@]}" -f lavfi -t "$d" -i "testsrc2=size=640x360:rate=25"
                -filter_complex "[0:v:0]crop=trunc(iw/2)*2:trunc(ih/2)*2[m];[1:v]scale=$lw:-2,format=rgba,colorchannelmixer=aa=0.8[lg];[m][lg]overlay=main_w-overlay_w-10:10[v]"
                -map "[v]" -map 0:a:0 "${V264[@]}" -crf 23 -c:a copy -metadata:s:a:0 language=eng) ;;
        j_noaudio) # Bild bitgleich zum Original, kein Ton, keine Untertitel, MP4
            cmd+=("${SRCIN[@]}" -map 0:v:0 -c:v copy -an -sn -movflags +faststart) ;;
        k_ts) # Bild Copy, Ton eng, MPEG-TS
            cmd+=("${SRCIN[@]}" -map 0:v:0 -map 0:a:0 -c copy -metadata:s:a:0 language=eng) ;;
        l_und) # Ton ohne Sprache (und), 360p crf 35
            cmd+=("${SRCIN[@]}" -map 0:v:0 -map 0:a:0 -vf scale=-2:360 "${V264[@]}" -crf 35
                -c:a aac -b:a 96k -ac 2 -metadata:s:a:0 language=und) ;;
        *) return 1 ;;
    esac
    cmd+=(-f "$fmt" "$tmp")
    if "${cmd[@]}" 2>>"$LOG"; then
        mv "$tmp" "$out"; log "fertig: $film/$v.$ext ($(($(date +%s) - T0)) s seit Start)"
    else
        rm -f "$tmp"; log "FEHLER: $film/$v.$ext"; return 1
    fi
}

# Phase 1: alle Fassungen außer der Kopie, höchstens JOBS gleichzeitig
FAIL=0
for film in "${FILMS[@]}"; do
    for v in $(variants_of "$film"); do
        [ "$v" = b_copy ] && continue
        while [ "$(jobs -rp | wc -l)" -ge "$JOBS" ]; do wait -n || FAIL=1; done
        encode "$film" "$v" &
    done
done
while [ "$(jobs -rp | wc -l)" -gt 0 ]; do wait -n || FAIL=1; done

# Phase 2: bitgleiche Kopie (K1)
for film in "${FILMS[@]}"; do
    case " $(variants_of "$film") " in *" b_copy "*)
        [ -s "$OUT/$film/b_copy.mkv" ] || cp "$OUT/$film/a_orig.mkv" "$OUT/$film/b_copy.mkv" || FAIL=1 ;;
    esac
done

# Wahrheitsdatei
TRUTH=$OUT/truth.csv
echo "file,group,relation,expected,group_status,notes" >"$TRUTH"
for film in "${FILMS[@]}"; do
    gs=ok
    case " $(variants_of "$film") " in *" e_conflict "* | *" l_und "*) gs=conflict ;; esac
    # Tonklassenregel (Plan 2.2: AAC vor MP3): hat die Quelle MP3-Ton, ist der AAC-Ton der Neukodierungen "besser" als der Ton der Original-Fassung;
    # die Neukodierung mit AAC ist dann nicht entbehrlich, sondern Konflikt (Spur "besserer Ton" fehlt in der behaltenen Fassung).
    acodec=$(ffprobe -v error -select_streams a:0 -show_entries stream=codec_name -of default=nw=1:nk=1 "${SRC[$film]}")
    aac_better=0
    [ "$acodec" = mp3 ] && aac_better=1
    case " $(variants_of "$film") " in *" c_lowres "*) [ $aac_better = 1 ] && gs=conflict ;; esac
    for v in $(variants_of "$film"); do
        ext=$(ext_for "$film" "$v")
        case $v in
            a_orig) rel=base exp=keep note="Original-Bild (Copy), Ton eng, Untertitel eng+deu" ;;
            b_copy) rel=K1 exp=dispensable note="bitgleiche Kopie von a_orig" ;;
            c_lowres) rel=K3 exp=dispensable note="360p crf 35 MP4, Ton eng (AAC)" ;;
            d_pal) rel=K3 exp=dispensable note="PAL-Tempo 25/24, 75 % Hoehe, Ton eng" ;;
            e_conflict) rel=K3 exp=needs_decision note="360p, hat Ton fra (sintel: auch eng-Kommentar, deu SDH und forced), die a_orig fehlen" ;;
            f_hevc) rel=K2 exp=dispensable note="HEVC Main crf 28, gleiche Aufloesung, Ton eng" ;;
            g_partial) rel=K4_contained exp=related_only note="Teilkopie 90 s ab 120 s (smoke 15 s ab 10 s), 360p" ;;
            h_cut) rel=K4_cut exp=related_only note="Schnittfassung ohne 200..260 s (smoke 25..35 s), 360p" ;;
            i_logo) rel=K5_logo exp=related_only note="Logo eingeblendet, volle Aufloesung, crf 23" ;;
            j_noaudio) rel=K2 exp=dispensable note="Bild bitgleich zu a_orig (Copy), MP4, kein Ton, keine Untertitel" ;;
            k_ts) rel=K2 exp=dispensable note="Bild Copy, Ton eng, MPEG-TS" ;;
            l_und) rel=K3 exp=needs_decision note="360p, Ton ohne Sprache (und)" ;;
        esac
        if [ $aac_better = 1 ] && { [ "$v" = c_lowres ] || [ "$v" = d_pal ]; }; then
            exp=needs_decision note="$note; Quelle hat MP3-Ton, AAC hat hoehere Codecklasse (Plan 2.2): Konflikt"
        fi
        echo "$film/$v.$ext,$film,$rel,$exp,$gs,\"$note\"" >>"$TRUTH"
    done
done

# Prüfung: jede Datei vorhanden, Dauer lesbar
BAD=0 n=0
for film in "${FILMS[@]}"; do
    for v in $(variants_of "$film"); do
        f=$OUT/$film/$v.$(ext_for "$film" "$v")
        n=$((n + 1))
        if [ ! -s "$f" ]; then log "FEHLT: $f"; BAD=$((BAD + 1)); continue; fi
        if [ "$VERIFY" = 1 ]; then
            dur=$(ffprobe -v error -show_entries format=duration -of default=nw=1:nk=1 "$f" 2>>"$LOG") || dur=""
            if [ -z "$dur" ] || [ "$dur" = N/A ]; then log "NICHT LESBAR: $f"; BAD=$((BAD + 1)); fi
        fi
    done
done
log "Dateien: $n, fehlend/defekt: $BAD, Fehler beim Erzeugen: $FAIL, Dauer $(($(date +%s) - T0)) s"
du -sh "$OUT" | tee -a "$LOG" >&2
[ "$BAD" -eq 0 ] && [ "$FAIL" -eq 0 ]
