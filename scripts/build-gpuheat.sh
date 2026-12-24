#!/usr/bin/env bash
# Build voxchat-gpuheat, the tiny Vulkan compute helper that holds the GPU at
# boost clock while push-to-talk / wake listening records.
# Needs: g++, glslc (shaderc), python3 and the vendored Vulkan headers.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT/target/release"
TMP="$ROOT/target/gpuheat"
mkdir -p "$OUT" "$TMP"
if ! command -v glslc >/dev/null 2>&1; then
  echo "voxchat-gpuheat: glslc not found (install shaderc); using whisper warm-up fallback" >&2
  exit 2
fi
if ! command -v g++ >/dev/null 2>&1; then
  echo "voxchat-gpuheat: g++ not found; using whisper warm-up fallback" >&2
  exit 2
fi
glslc "$ROOT/lib/gpuheat/heat.comp" -o "$TMP/heat.spv"
python3 - "$TMP/heat.spv" "$TMP/gpuheat_spv.h" <<'PY'
import sys
data = open(sys.argv[1], 'rb').read()
with open(sys.argv[2], 'w') as f:
    f.write('// Generated from heat.comp by scripts/build-gpuheat.sh. Do not edit.\n')
    f.write('static const unsigned char kHeatSpv[] = {\n')
    for i in range(0, len(data), 12):
        f.write('  ' + ', '.join(f'0x{b:02x}' for b in data[i:i+12]) + ',\n')
    f.write('};\n')
    f.write(f'static const unsigned int kHeatSpvLen = {len(data)}u;\n')
PY
VULKAN_INC="$ROOT/vendor/Vulkan-Headers/include"
if [ ! -f "$VULKAN_INC/vulkan/vulkan.h" ]; then
  echo "voxchat-gpuheat: $VULKAN_INC/vulkan/vulkan.h missing (run scripts/build-whisper.sh first)" >&2
  exit 2
fi
g++ -O2 -std=c++17 -I "$VULKAN_INC" -I "$TMP" \
  "$ROOT/lib/gpuheat/gpuheat.cpp" -lvulkan -o "$OUT/voxchat-gpuheat"
echo "Built: $OUT/voxchat-gpuheat"
