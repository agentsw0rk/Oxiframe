#!/usr/bin/env bash
# Erzeugt die Golden-Clips (tests/golden/clips) mit ffmpeg aus lavfi-Quellen und, auf Wunsch, die erwarteten
# Ausgaben (tests/golden/expected) mit einer Referenz-Binärdatei. Siehe tests/golden/README.md und
# docs/plan-ohne-ffmpeg.md, Abschnitt 3.3.
#
# Entwicklungswerkzeug: ffmpeg (und x264/x265) wird nur zum Erzeugen der Clips gebraucht; die Tests selbst laufen ohne.
#
# Aufruf: scripts/make-golden.sh [--force] [--expected REF_BIN] [--chain CHAIN_BIN] [--work DIR]
#
#   (ohne Option)      Clips in einem Arbeitsordner erzeugen, mit tests/golden/SHA256SUMS vergleichen, fehlende
#                      Clips übernehmen und Größenlimits prüfen. Abweichende Clips werden NUR gemeldet: Die
#                      eingecheckten Clips sind maßgeblich, andere ffmpeg- oder x264-Versionen erzeugen andere Bytes.
#   --force            abweichende Clips im Repository überschreiben (und SHA256SUMS neu schreiben)
#   --expected REF_BIN Referenz (die alte `oxiframe` oder `oxiframe-ffmpeg-ref`; Aufruf `REF_BIN hash ...`):
#                      schreibt tests/golden/expected/<clip>.sph<S>[.ds<N>].json aus ihrer Ausgabe. Mit --chain
#                      (Programm `oxiframe-video`) wird für jede Ausgabe geprüft, ob die Kette sie byteidentisch
#                      trifft (voll und mit --skip); sonst entsteht <...>.reject (Grund der Kette) und die
#                      ffmpeg-Hashes liegen als <...>.ffmpeg.json daneben. Jede Abweichung wird gemeldet.
#   --work DIR         Arbeitsordner (Standard: mktemp unter $TMPDIR)
#
# Reproduzierbarkeit: -threads 1, -fflags +bitexact, -flags:v +bitexact, -map_metadata -1, feste x264/x265-Parameter.
# Keine Namen, Titel oder Zeitstempel der Erzeugung in den Clips.
set -u -o pipefail
cd "$(dirname "$0")/.." || exit 2
GOLDEN=tests/golden
FORCE=0 REF_BIN="" CHAIN_BIN="" WORK=""
while [ $# -gt 0 ]; do
    case "$1" in
        --force) FORCE=1 ;;
        --expected) REF_BIN=${2:?--expected braucht ein Programm}; shift ;;
        --chain) CHAIN_BIN=${2:?--chain braucht ein Programm}; shift ;;
        --work) WORK=${2:?--work braucht einen Ordner}; shift ;;
        -h | --help) sed -n '2,22p' "$0"; exit 0 ;;
        *) echo "Unbekanntes Argument: $1" >&2; exit 2 ;;
    esac
    shift
done
command -v ffmpeg >/dev/null || { echo "ffmpeg fehlt" >&2; exit 2; }
[ -n "$WORK" ] || WORK=$(mktemp -d "${TMPDIR:-/tmp}/oxiframe-golden.XXXXXX")
mkdir -p "$WORK/clips" "$GOLDEN/clips" "$GOLDEN/expected" || exit 2

# ------------------------------------------------------------------ Erzeugung
COMMON=(-nostdin -v error -y)
OUTOPTS=(-threads 1 -fflags +bitexact -flags:v +bitexact -map_metadata -1)
X264=(-c:v libx264 -preset medium -crf 30 -x264-params threads=1:lookahead-threads=1:sliced-threads=0)
X265=(-c:v libx265 -preset medium -crf 30 -x265-params log-level=error:pools=none:frame-threads=1:wpp=0)
SRC=(-f lavfi -i "testsrc2=s=176x144:r=25:d=3")
NOISE=(-vf "noise=alls=10:allf=t+u:all_seed=1")
MPEG2=(-c:v mpeg2video -b:v 400k -maxrate 400k -bufsize 300k -g 12 -bf 2 -an)

mk() { # Name, ffmpeg-Argumente ... (Eingaben, dann Ausgabeoptionen; Ausgabe: $WORK/clips/<Name>)
    local name=$1; shift
    echo "erzeuge $name"
    ffmpeg "${COMMON[@]}" "$@" "${OUTOPTS[@]}" "$WORK/clips/$name" || { echo "FEHLER: ffmpeg für $name" >&2; exit 1; }
}
C=$WORK/clips

mk h264_b3.mp4 "${SRC[@]}" "${NOISE[@]}" "${X264[@]}" -pix_fmt yuv420p -bf 3 -b_strategy 0 -g 25
mk h264_b3.mkv "${SRC[@]}" "${NOISE[@]}" "${X264[@]}" -pix_fmt yuv420p -bf 3 -b_strategy 0 -g 25
mk h264_edit.mp4 -ss 1.3 -i "$C/h264_b3.mp4" -map 0:v:0 -c copy
mk h264_ntsc.mp4 -f lavfi -i "testsrc2=s=176x144:r=30000/1001:d=3" "${NOISE[@]}" "${X264[@]}" -pix_fmt yuv420p
mk h264_vfr.mkv "${SRC[@]}" -vf "noise=alls=10:allf=t+u:all_seed=1,settb=1/12800,setpts='(N+0.3*mod(N,3))/25/TB'" \
    "${X264[@]}" -pix_fmt yuv420p -fps_mode passthrough -enc_time_base 1/12800
mk h264_jump.mkv -f lavfi -i "testsrc2=s=176x144:r=25:d=4" \
    -vf "noise=alls=10:allf=t+u:all_seed=1,setpts='if(gte(N,50),PTS+3600/TB,PTS)'" -fps_mode passthrough \
    "${X264[@]}" -pix_fmt yuv420p -g 25
mk h264_offset.mkv -itsoffset 5.2 -f lavfi -i "testsrc2=s=176x144:r=25:d=3" -f lavfi -i "sine=frequency=440:duration=3" \
    -map 0:v -map 1:a -vf "noise=alls=10:allf=t+u:all_seed=1" "${X264[@]}" -pix_fmt yuv420p -g 12 -bf 2 -c:a aac -b:a 16k
mk h264_rot90.mp4 -display_rotation 90 -i "$C/h264_b3.mp4" -map 0:v:0 -c copy
mk h264_sps_crop.mkv -f lavfi -i "testsrc2=s=160x90:r=25:d=3" "${X264[@]}" -pix_fmt yuv420p -bf 2
mk h264_odd.mp4 -f lavfi -i "testsrc2=s=175x143:r=25:d=3" "${X264[@]}" -pix_fmt yuv420p -bf 2
mk h264_hi10.mkv "${SRC[@]}" "${NOISE[@]}" "${X264[@]}" -pix_fmt yuv420p10le -bf 2
mk h264_422.mkv "${SRC[@]}" "${NOISE[@]}" "${X264[@]}" -pix_fmt yuv422p -bf 2
mk h264_gray.mp4 "${SRC[@]}" "${X264[@]}" -pix_fmt gray -bf 2
mk h264_mbaff.mp4 "${SRC[@]}" "${NOISE[@]}" "${X264[@]}" -pix_fmt yuv420p -bf 2 -flags +ildct+ilme -top 1
mk h264_full709.mp4 "${SRC[@]}" "${NOISE[@]}" "${X264[@]}" -pix_fmt yuvj420p -bf 2 -colorspace bt709 -color_primaries bt709 -color_trc bt709
mk hevc_main.mp4 "${SRC[@]}" "${X265[@]}" -pix_fmt yuv420p -tag:v hvc1
mk hevc_main10.mkv "${SRC[@]}" "${X265[@]}" -pix_fmt yuv420p10le
mk mpeg2_422.mxf -f lavfi -i "testsrc2=s=176x144:r=25:d=2" "${MPEG2[@]}" -b:v 250k -maxrate 250k -pix_fmt yuv422p -f mxf
mk mpeg2.vob -f lavfi -i "testsrc2=s=176x144:r=25:d=2" "${NOISE[@]}" "${MPEG2[@]}" -pix_fmt yuv420p -f vob
mk mpeg2.ts -f lavfi -i "testsrc2=s=176x144:r=25:d=2" "${NOISE[@]}" "${MPEG2[@]}" -pix_fmt yuv420p -f mpegts
mk mpeg2.m2ts -f lavfi -i "testsrc2=s=176x144:r=25:d=2" "${NOISE[@]}" "${MPEG2[@]}" -pix_fmt yuv420p -f mpegts -mpegts_m2ts_mode 1
mk mpeg2.mkv -f lavfi -i "testsrc2=s=176x144:r=25:d=2" "${NOISE[@]}" "${MPEG2[@]}" -pix_fmt yuv420p
mk h264_b3.ts "${SRC[@]}" "${NOISE[@]}" "${X264[@]}" -pix_fmt yuv420p -bf 3 -b_strategy 0 -g 25 -an -f mpegts
mk h264_b3.m2ts "${SRC[@]}" "${NOISE[@]}" "${X264[@]}" -pix_fmt yuv420p -bf 3 -b_strategy 0 -g 25 -an -f mpegts -mpegts_m2ts_mode 1
mk h264_mbaff.ts "${SRC[@]}" "${NOISE[@]}" "${X264[@]}" -pix_fmt yuv420p -bf 2 -flags +ildct+ilme -top 1 -an -f mpegts
mk reject_hevc.ts "${SRC[@]}" "${X265[@]}" -pix_fmt yuv420p -an -f mpegts
mk reject_444.mp4 "${SRC[@]}" "${X264[@]}" -pix_fmt yuv444p -bf 2
mk reject_mpeg4.avi "${SRC[@]}" -c:v mpeg4 -q:v 12 -pix_fmt yuv420p -an

# ------------------------------------------------------------------ Vergleich mit den eingecheckten Clips
STATUS=0
sha() { sha256sum "$1" | cut -d' ' -f1; }
changed=0
for f in "$C"/*; do
    n=$(basename "$f")
    dest=$GOLDEN/clips/$n
    if [ ! -e "$dest" ]; then
        cp "$f" "$dest"; echo "neu übernommen: $n"; changed=1
    elif [ "$(sha "$f")" = "$(sha "$dest")" ]; then
        echo "gleich: $n"
    elif [ $FORCE = 1 ]; then
        cp "$f" "$dest"; echo "ÜBERSCHRIEBEN (--force): $n"; changed=1
    else
        echo "ABWEICHUNG (eingecheckter Clip bleibt maßgeblich, ohne --force nichts überschrieben): $n"
        STATUS=1
    fi
done
if [ $changed = 1 ] || [ ! -e "$GOLDEN/SHA256SUMS" ]; then
    (cd "$GOLDEN" && sha256sum clips/* > SHA256SUMS)
    echo "SHA256SUMS geschrieben"
fi

# Größenlimits: je Clip <= 150 KB, alle zusammen <= 2,5 MB
total=0
for f in "$GOLDEN"/clips/*; do
    s=$(stat -c %s "$f"); total=$((total + s))
    if [ "$s" -gt 153600 ]; then echo "ZU GROSS (> 150 KB): $f ($s Bytes)"; STATUS=1; fi
done
echo "Clips gesamt: $total Bytes"
if [ "$total" -gt 2621440 ]; then echo "ZU GROSS (> 2,5 MB gesamt)"; STATUS=1; fi

# ------------------------------------------------------------------ Erwartete Ausgaben
# Tabelle: Clip, sph-Liste, --downsample-Liste (leer = Originalgröße zusätzlich immer)
PLAN=(
    "h264_b3.mp4|1 0.2 0|64 224"
    "h264_b3.mkv|1 0.2|"
    "h264_edit.mp4|1 0|"
    "h264_ntsc.mp4|1 0.2|"
    "h264_vfr.mkv|1 0.2|"
    "h264_jump.mkv|1 0.2|"
    "h264_offset.mkv|1 0.2|"
    "h264_rot90.mp4|1 0.2|"
    "h264_sps_crop.mkv|1 0.2|"
    "h264_odd.mp4|1 0.2|64"
    "h264_hi10.mkv|1 0.2|64"
    "h264_422.mkv|1 0.2|"
    "h264_gray.mp4|1 0.2|"
    "h264_mbaff.mp4|1 0.2|"
    "h264_full709.mp4|1 0.2|64"
    "hevc_main.mp4|1 0.2|"
    "hevc_main10.mkv|1 0.2|"
    "mpeg2_422.mxf|1 0.2 0|"
    "mpeg2.vob|1 0.2|224"
    "mpeg2.ts|1 0.2|"
    "mpeg2.m2ts|1 0.2|"
    "mpeg2.mkv|1 0.2|"
    "h264_b3.ts|1 0.2|"
    "h264_b3.m2ts|1 0.2|"
    "h264_mbaff.ts|1 0.2|"
    "reject_hevc.ts|1|"
    "reject_444.mp4|1|"
    "reject_mpeg4.avi|1|"
)
if [ -n "$REF_BIN" ]; then
    E=$GOLDEN/expected
    for entry in "${PLAN[@]}"; do
        IFS='|' read -r clip sphs dss <<<"$entry"
        for ds in "" $dss; do
            for s in $sphs; do
                tag="sph$s"; dsarg=(); dsopt=()
                if [ -n "$ds" ]; then tag="$tag.ds$ds"; dsarg=(--downsample "$ds"); dsopt=(--downsample "$ds"); fi
                base="$E/$clip.$tag"
                rm -f "$base.json" "$base.reject" "$base.ffmpeg.json"
                if ! "$REF_BIN" "${dsarg[@]}" --seconds-per-hash "$s" hash "$GOLDEN/clips/$clip" >"$base.json.tmp" 2>/dev/null; then
                    echo "REFERENZ LIEFERT FEHLER: $clip $tag"; rm -f "$base.json.tmp"; STATUS=1; continue
                fi
                mv "$base.json.tmp" "$base.json"
                if [ -n "$CHAIN_BIN" ]; then
                    full=$("$CHAIN_BIN" "${dsopt[@]}" --seconds-per-hash "$s" "$GOLDEN/clips/$clip" 2>/dev/null)
                    skip=$("$CHAIN_BIN" "${dsopt[@]}" --seconds-per-hash "$s" --skip "$GOLDEN/clips/$clip" 2>/dev/null)
                    want=$(cat "$base.json")
                    if [ "$full" = "$want" ] && [ "$skip" = "$want" ]; then
                        echo "bitgleich: $clip $tag"
                    elif [[ "$full" == '{"err":"unsupported:'* ]]; then
                        reason=$(sed -e 's/^{"err":"//' -e 's/[ ("].*$//' <<<"$full")
                        mv "$base.json" "$base.ffmpeg.json"
                        echo "$reason" >"$base.reject"
                        echo "abgelehnt ($reason): $clip $tag"
                    else
                        echo "ABWEICHUNG: $clip $tag (voll: ${full:0:80} ...)"; STATUS=1
                    fi
                fi
            done
        done
    done
fi
echo "Arbeitsordner: $WORK (kann gelöscht werden)"
exit $STATUS
