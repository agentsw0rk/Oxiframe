#!/usr/bin/env bash
# Lädt das SigLIP-Modell (google/siglip-base-patch16-224, Apache-2.0) nach models/siglip
# und prüft die SHA-256-Summen. Nur nötig für die Embedding-Befehle.
# Aufruf: scripts/fetch-model.sh [Zielordner]   (Standard: models/siglip)
set -euo pipefail

BASE="${OXIFRAME_MODEL_URL:-https://huggingface.co/google/siglip-base-patch16-224/resolve/main}"
# Alternative Quelle (gleiche Dateien, gleiche Summen): OXIFRAME_MODEL_URL=https://github.com/agentsw0rk/Oxiframe/releases/download/models-siglip-base-patch16-224
SUM_MODEL="2c63cb7d1f2e95ba501893cbb8faeb4ea9a3af295498d35097126228659c2af8"
SUM_CONFIG="cd85b3d28829722820bcb89a2cfbb4160e55fd359249a3044da724166a8d9688"

root="$(cd "$(dirname "$0")/.." && pwd)"
dest="${1:-$root/models/siglip}"
mkdir -p "$dest"

check() { # Datei, Summe
    [ -f "$1" ] && [ "$(sha256sum "$1" | cut -d' ' -f1)" = "$2" ]
}

fetch() { # Dateiname, Summe
    local f="$dest/$1"
    if check "$f" "$2"; then
        echo "$1: vorhanden, Summe stimmt"
        return
    fi
    echo "$1: lade von $BASE ..."
    curl -fL --retry 3 -o "$f.part" "$BASE/$1"
    if ! check "$f.part" "$2"; then
        rm -f "$f.part"
        echo "FEHLER: SHA-256 von $1 stimmt nicht; Datei verworfen" >&2
        exit 1
    fi
    mv "$f.part" "$f"
    echo "$1: ok"
}

fetch config.json "$SUM_CONFIG"
fetch model.safetensors "$SUM_MODEL"
echo "Fertig. Verwendung: --model $dest oder OXIFRAME_MODEL_DIR=$dest"
