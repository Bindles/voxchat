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
  # Quick voices (Nick's picks) and "nerdy but hot" voices speak the English line.
  for v in af_heart bf_emma af_nicole af_sky af_nova am_fenrir; do
    (cd "$ROOT" && "$PY" lib/kokoro-tts.py --once "$LINE" --out "$OUT/kokoro-$v.wav" --voice "$v") || true
  done
  # Asian voices: native line plus English ("Asian-English") samples.
  JA="こんにちはニック。今日もリラックスして、ゆっくり話しましょう。"
  ZH="你好，尼克。今天辛苦了，放松一下，我在这里陪着你。"
  (cd "$ROOT" && "$PY" lib/kokoro-tts.py --once "$JA" --out "$OUT/kokoro-jf_alpha-ja.wav" --voice jf_alpha --lang ja) || true
  (cd "$ROOT" && "$PY" lib/kokoro-tts.py --once "$LINE" --out "$OUT/kokoro-jf_alpha-en.wav" --voice jf_alpha --lang en-us) || true
  (cd "$ROOT" && "$PY" lib/kokoro-tts.py --once "$ZH" --out "$OUT/kokoro-zf_xiaobei-zh.wav" --voice zf_xiaobei --lang cmn) || true
  (cd "$ROOT" && "$PY" lib/kokoro-tts.py --once "$ZH" --out "$OUT/kokoro-zf_xiaoxiao-zh.wav" --voice zf_xiaoxiao --lang cmn) || true
  (cd "$ROOT" && "$PY" lib/kokoro-tts.py --once "$LINE" --out "$OUT/kokoro-zf_xiaoxiao-en.wav" --voice zf_xiaoxiao --lang en-us) || true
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
