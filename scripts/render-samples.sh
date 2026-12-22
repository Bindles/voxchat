#!/usr/bin/env bash
# Render the same warm sample line with every installed voice into samples/.
# Usage: scripts/render-samples.sh [LINE]
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}/voxchat"
OUT="$ROOT/samples"
LINE="${1:-Hey Nick. Everything is running smoothly. Take a breath, I have got this handled, and I am right here with you.}"
mkdir -p "$OUT"

PY="$DATA/tools/kokoro/bin/python"
if [ -x "$PY" ] && [ -f "$DATA/models/kokoro/voices-v1.0.bin" ]; then
  for v in af_heart af_bella af_nicole af_aoede bf_emma; do
    (cd "$ROOT" && "$PY" lib/kokoro-tts.py --once "$LINE" --out "$OUT/kokoro-$v.wav" --voice "$v") || true
  done
fi
PIPER="$DATA/bin/piper"
if [ -x "$PIPER" ]; then
  for f in "$DATA"/voices/*.onnx; do
    [ -e "$f" ] || continue
    name="$(basename "$f" .onnx)"
    printf '%s\n' "$LINE" | "$PIPER" -m "$f" -f "$OUT/piper-$name.wav" --length-scale 1.0 >/dev/null 2>&1 || true
  done
fi
ls -1 "$OUT"/*.wav
