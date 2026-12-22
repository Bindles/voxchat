#!/usr/bin/env bash
# Build whisper.cpp with the Vulkan (GPU) backend without root rights.
# Needs: cmake, g++, glslc (shaderc), git. Vulkan headers and SPIR-V headers
# are fetched into vendor/.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
V="$ROOT/vendor"
mkdir -p "$V"
cd "$V"
[ -d whisper.cpp ] || git clone --depth 1 https://github.com/ggml-org/whisper.cpp.git
[ -d Vulkan-Headers ] || git clone --depth 1 https://github.com/KhronosGroup/Vulkan-Headers.git
[ -d SPIRV-Headers ] || git clone --depth 1 https://github.com/KhronosGroup/SPIRV-Headers.git
mkdir -p "$V/spirv-cmake"
cat > "$V/spirv-cmake/SPIRV-HeadersConfig.cmake" <<CFG
add_library(SPIRV-Headers::SPIRV-Headers INTERFACE IMPORTED)
set_target_properties(SPIRV-Headers::SPIRV-Headers PROPERTIES INTERFACE_INCLUDE_DIRECTORIES "$V/SPIRV-Headers/include")
set(SPIRV-Headers_FOUND TRUE)
CFG
cd "$V/whisper.cpp"
cmake -B build -DCMAKE_BUILD_TYPE=Release -DGGML_VULKAN=ON \
  -DVulkan_INCLUDE_DIR="$V/Vulkan-Headers/include" \
  -DSPIRV-Headers_DIR="$V/spirv-cmake" \
  -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_EXAMPLES=ON
cmake --build build -j "$(nproc)" --target whisper-cli whisper-server
echo "Built: $V/whisper.cpp/build/bin/whisper-server"
