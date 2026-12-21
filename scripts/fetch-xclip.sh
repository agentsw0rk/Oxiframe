#!/usr/bin/env bash
# Lädt X-CLIP B/32 (microsoft/xclip-base-patch32, MIT) und die Testeingabe der Transformers-Tests nach
# models/xclip-b32 und prüft die SHA-256-Summen. Nur für das Versuchscrate crates/oxiframe-xclip
# (Machbarkeitsstudie, docs/plan-video-embeddings.md). Es wird nichts ausgeführt; nur safetensors, JSON,
# Text und eine .npy-Datei (wird nur von candle_core::npy gelesen), keine Pickle-Dateien.
# Aufruf: scripts/fetch-xclip.sh [Zielordner]   (Standard: models/xclip-b32)
set -euo pipefail

BASE="https://huggingface.co/microsoft/xclip-base-patch32/resolve/main"
DATA="https://huggingface.co/datasets/hf-internal-testing/spaghetti-video/resolve/main"

# Dateiname:SHA-256. Die Summe von model.safetensors und der .npy-Datei steht bei Hugging Face (lfs.sha256),
# die kleinen Dateien wurden nach dem ersten Laden selbst berechnet; ihr Git-Blob-SHA-1 (git hash-object)
# stimmt mit dem `blobId` der Hugging-Face-API überein (Stand 2026-12-21).
SUM_MODEL="abf286e8cdd0612761c3e42d3a55eca998382dfa67a04a0f3fdcdfa4f150cdbb"
SUM_NPY="6dd3ea2c631e11f7e0802730e90007d6b35ae3711acedc0794641c13d0520bb2"
SMALL=(
    "config.json:13bb919d1ef16f3b80b03cdf5c575d688dfafd21d12566849cc557b00e058ce3"
    "preprocessor_config.json:c14b2b5c8f26a754df62235ba79d1ca63cfdd9b3de76ee688e4a30ea1e5c6986"
    "tokenizer.json:a75dc79c6ec004a7e2d346c20e0af8d29aa2b251ea356964718aef8b8f052e80"
    "tokenizer_config.json:7e28810d55aafb02f6b216f05fa1208a4aac62abf794796288a70314eed5ddf3"
    "special_tokens_map.json:c4864a9376a8401918425bed71fc14fc0e81f9b59ec45c1cf96cccb2df508eac"
    "vocab.json:5047b556ce86ccaf6aa22b3ffccfc52d391ea4accdab9c2f2407da5b742d4363"
    "merges.txt:f526393189112391ce6f9795d4695f704121ce452c3aad1f5335cc41337eba85"
)

root="$(cd "$(dirname "$0")/.." && pwd)"
dest="${1:-$root/models/xclip-b32}"
mkdir -p "$dest/testdata"

check() { # Datei, Summe
    [ -f "$1" ] && [ "$(sha256sum "$1" | cut -d' ' -f1)" = "$2" ]
}

fetch() { # URL, Zieldatei (relativ zu $dest), Summe
    local f="$dest/$2"
    if check "$f" "$3"; then
        echo "$2: vorhanden, Summe stimmt"
        return
    fi
    echo "$2: lade von Hugging Face ..."
    curl -fL --retry 3 -o "$f.part" "$1"
    if ! check "$f.part" "$3"; then
        rm -f "$f.part"
        echo "FEHLER: SHA-256 von $2 stimmt nicht; Datei verworfen" >&2
        exit 1
    fi
    mv "$f.part" "$f"
    echo "$2: ok"
}

for entry in "${SMALL[@]}"; do
    fetch "$BASE/${entry%%:*}" "${entry%%:*}" "${entry##*:}"
done
fetch "$DATA/eating_spaghetti_8_frames.npy" testdata/eating_spaghetti_8_frames.npy "$SUM_NPY"
fetch "$BASE/model.safetensors" model.safetensors "$SUM_MODEL"
echo "Fertig. Verwendung: OXIFRAME_XCLIP_DIR=$dest"
