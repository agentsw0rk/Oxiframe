#!/bin/sh
# Erzeugt grosse HEVC-Testclips (libx265) aus vorhandenen H.264-Annex-B-Quellen fuer
# `OXIFRAME_HEVC_CLIPS=<ziel> cargo test --release -p oxiframe-video --test hevc_bitexact -- --nocapture`.
# Entwicklungswerkzeug: ffmpeg erzeugt hier nur Testclips (die CLI `oxiframe` braucht kein ffmpeg).
# Aufruf: scripts/hevc-clips.sh <Quelle.h264> <Ziel-Verzeichnis> <Name> <Bilder>
set -eu
src=$1; dst=$2; name=$3; n=$4
mkdir -p "$dst"
for fmt in yuv420p yuv420p10le; do
  case $fmt in yuv420p) t=m8 ;; *) t=m10 ;; esac
  ffmpeg -v error -nostdin -y -f h264 -i "$src" -frames:v "$n" -pix_fmt $fmt -c:v libx265 -preset fast -crf 24 \
    -tag:v hvc1 -x265-params log-level=error "$dst/${name}_$t.mp4"
done
