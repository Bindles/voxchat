#!/usr/bin/env bash
# VoxChat installer for this PC (Arch/Omarchy + Hyprland/Wayland).
# Re-runnable: builds the binary, copies files, downloads missing models,
# wires Hyprland hotkeys and autostart. It never touches other apps' config.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}/voxchat"
BIN="$HOME/.local/bin"
HYPR="$HOME/.config/hypr"
MODEL="ggml-small.en-q5_1.bin"
VOICE="en_US-lessac-high"
HF_MODEL="https://huggingface.co/ggerganov/whisper.cpp/resolve/main/$MODEL"
HF_VOICE="https://huggingface.co/rhasspy/piper-voices/resolve/main/en/en_US/lessac/high"

say() { printf '\033[1;36m[voxchat]\033[0m %s\n' "$*"; }

say "Building voxchat (release)..."
cd "$ROOT"
cargo build --release

mkdir -p "$DATA/bin" "$DATA/models" "$DATA/voices" "$BIN" "$HYPR"
install -m 755 "$ROOT/target/release/voxchat" "$BIN/voxchat"
install -m 755 "$ROOT/target/release/voxchat-widget" "$BIN/voxchat-widget"

# Tiny Vulkan helper that keeps the GPU at boost clock while recording.
if [ -x "$ROOT/target/release/voxchat-gpuheat" ] || scripts/build-gpuheat.sh; then
  install -m 755 "$ROOT/target/release/voxchat-gpuheat" "$DATA/bin/voxchat-gpuheat"
  say "GPU clock heartbeat helper installed."
else
  say "WARNING: voxchat-gpuheat not built; press-time GPU warm-up uses the slower whisper ping fallback."
fi
install -m 644 "$ROOT/lib/freebuff-replies.cjs" "$DATA/freebuff-replies.cjs"

# Desktop entry for the VoxChat widget (auto-read ON/OFF + game mode).
APPS="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
mkdir -p "$APPS"
cat > "$APPS/voxchat-widget.desktop" <<'DESK'
[Desktop Entry]
Type=Application
Name=VoxChat Widget
Comment=Toggle VoxChat auto-read and game mode
Exec=voxchat widget
Icon=audio-headset
Terminal=false
Categories=Utility;AudioVideo;
StartupNotify=false
DESK

# Personal vocabulary seed (never overwrite your own words).
CONF="${XDG_CONFIG_HOME:-$HOME/.config}/voxchat"
mkdir -p "$CONF"
if [ ! -f "$CONF/vocab.txt" ] && [ -f "$ROOT/vocab.txt" ]; then
  install -m 644 "$ROOT/vocab.txt" "$CONF/vocab.txt"
  say "Installed seed vocabulary at $CONF/vocab.txt"
fi

# whisper.cpp binaries (Vulkan build preferred; already built in vendor/).
if [ -x "$ROOT/vendor/whisper.cpp/build/bin/whisper-server" ]; then
  for f in whisper-server whisper-cli; do
    install -m 755 "$ROOT/vendor/whisper.cpp/build/bin/$f" "$DATA/bin/$f"
  done
  for lib in "$ROOT"/vendor/whisper.cpp/build/bin/lib*.so*; do
    cp -a "$lib" "$DATA/bin/"
  done
  say "whisper.cpp binaries installed (Vulkan GPU build)."
else
  say "WARNING: whisper.cpp build not found in vendor/whisper.cpp/build/bin."
  say "         Build it with: scripts/build-whisper.sh"
fi

# Kokoro-82M TTS (natural voice, ONNX Runtime in its own local tool env).
KOKORO_DIR="$DATA/tools/kokoro"
if [ ! -x "$KOKORO_DIR/bin/python" ]; then
  say "Installing Kokoro-82M runtime with uv (ONNX Runtime, GPU when possible)..."
  if command -v uv >/dev/null 2>&1; then
    uv venv --python 3.12 "$KOKORO_DIR"
    uv pip install --python "$KOKORO_DIR/bin/python" kokoro-onnx
    # GPU build plus the CUDA 13 runtime wheels. On failure Kokoro uses CPU.
    uv pip install --python "$KOKORO_DIR/bin/python" onnxruntime-gpu \
      nvidia-cublas nvidia-cudnn-cu13 nvidia-cuda-nvrtc nvidia-curand nvidia-cufft \
      || say "GPU runtime install failed; Kokoro will run on CPU."
  else
    say "ERROR: uv is needed to install the Kokoro runtime. Install uv or python-pip."
    exit 1
  fi
fi
install -m 644 "$ROOT/lib/kokoro-tts.py" "$DATA/kokoro-tts.py"
mkdir -p "$DATA/models/kokoro"
for f in kokoro-v1.0.onnx voices-v1.0.bin; do
  if [ ! -f "$DATA/models/kokoro/$f" ]; then
    say "Downloading Kokoro model file $f..."
    curl -fL --progress-bar -o "$DATA/models/kokoro/$f.part" \
      "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/$f"
    mv "$DATA/models/kokoro/$f.part" "$DATA/models/kokoro/$f"
  fi
done

# Wake-word engine (sherpa-onnx KWS 3.3M + Silero VAD, CPU only).
WAKE_DIR="$DATA/tools/wake"
if [ ! -x "$WAKE_DIR/bin/python" ]; then
  say "Installing wake-word runtime with uv (sherpa-onnx, CPU)..."
  if command -v uv >/dev/null 2>&1; then
    uv venv --python 3.12 "$WAKE_DIR"
    uv pip install --python "$WAKE_DIR/bin/python" sherpa-onnx numpy click sentencepiece pypinyin
  else
    say "ERROR: uv is needed to install the wake-word runtime."
    exit 1
  fi
fi
install -m 644 "$ROOT/lib/wake-worker.py" "$DATA/wake-worker.py"
mkdir -p "$DATA/models/wake"
KWS_DIR="sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01"
if [ ! -f "$DATA/models/wake/$KWS_DIR/tokens.txt" ]; then
  say "Downloading wake-word KWS model (17 MB)..."
  curl -fL --progress-bar -o "$DATA/models/wake/kws.tar.bz2" \
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/$KWS_DIR.tar.bz2"
  tar xjf "$DATA/models/wake/kws.tar.bz2" -C "$DATA/models/wake"
  rm -f "$DATA/models/wake/kws.tar.bz2"
fi
if [ ! -f "$DATA/models/wake/silero_vad.onnx" ]; then
  say "Downloading Silero VAD model..."
  curl -fL -sS -o "$DATA/models/wake/silero_vad.onnx" \
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx"
fi

# Piper TTS (Python package in its own local tool env; fallback engine).
if [ ! -x "$DATA/bin/piper" ] || [ ! -e "$DATA/bin/piper" ]; then
  say "Installing Piper TTS with uv..."
  if command -v uv >/dev/null 2>&1; then
    UV_TOOL_DIR="$DATA/tools" UV_TOOL_BIN_DIR="$DATA/bin" uv tool install piper-tts
  else
    say "ERROR: uv is needed to install piper-tts. Install uv or python-pip."
    exit 1
  fi
fi

# Models.
if [ ! -f "$DATA/models/$MODEL" ]; then
  say "Downloading whisper model $MODEL..."
  curl -fL --progress-bar -o "$DATA/models/$MODEL.part" "$HF_MODEL"
  mv "$DATA/models/$MODEL.part" "$DATA/models/$MODEL"
fi
VAD="ggml-silero-v5.1.2.bin"
if [ ! -f "$DATA/models/$VAD" ]; then
  say "Downloading Silero VAD model..."
  curl -fL -sS -o "$DATA/models/$VAD" "https://huggingface.co/ggml-org/whisper-vad/resolve/main/$VAD"
fi
if [ ! -f "$DATA/voices/$VOICE.onnx" ]; then
  say "Downloading Piper voice $VOICE..."
  curl -fL --progress-bar -o "$DATA/voices/$VOICE.onnx.part" "$HF_VOICE/$VOICE.onnx"
  mv "$DATA/voices/$VOICE.onnx.part" "$DATA/voices/$VOICE.onnx"
  curl -fL -sS -o "$DATA/voices/$VOICE.onnx.json" "$HF_VOICE/$VOICE.onnx.json"
fi

# Config file.
"$BIN/voxchat" config >/dev/null

# Hyprland hotkeys.
cat > "$HYPR/voxchat.lua" <<'LUA'
-- VoxChat voice-to-chat hotkeys.
-- The daemon runs in the background; each bind sends one tiny socket command.
local vox = (os.getenv("HOME") or "") .. "/.local/bin/voxchat"

-- Caps Lock is the main mic key (caps:none is set in hypr/input.lua, so it
-- never types capitals). non_consuming passes the key to games/apps too.
o.bind_hold("code:66", "VoxChat: hold Caps Lock to talk", vox .. " ptt down", "VoxChat: stop and type", vox .. " ptt up", { ignore_mods = true, non_consuming = true })
-- SUPER + ALT + V is the alternative push-to-talk key.
o.bind_hold("SUPER + ALT + V", "VoxChat: push-to-talk", vox .. " ptt down", "VoxChat: stop and type", vox .. " ptt up")
-- Read the selected text aloud.
o.bind("SUPER + ALT + R", "VoxChat: read selection aloud", vox .. " speak-selection")
-- Read the clipboard aloud.
o.bind("SUPER + ALT + C", "VoxChat: read clipboard aloud", vox .. " speak-clipboard")
-- Stop speaking now.
o.bind("SUPER + ALT + X", "VoxChat: stop speaking", vox .. " stop")
-- Mute / unmute speech.
o.bind("SUPER + ALT + SHIFT + X", "VoxChat: mute speech", vox .. " mute toggle")
-- Read new Freebuff Desktop replies aloud (on/off).
o.bind("SUPER + ALT + A", "VoxChat: auto-read Freebuff replies", vox .. " autoread toggle")
-- Open the small VoxChat widget (auto-read ON/OFF, speaking, game mode).
o.bind("SUPER + ALT + W", "VoxChat: open widget", vox .. " widget")
-- Toggle game mode (Caps Lock push-to-talk fully off). Double-tap Caps Lock does the same.
o.bind("SUPER + ALT + G", "VoxChat: toggle game mode", vox .. " game toggle")
-- Toggle wake-word mode (off by default; phrases in config wake_words).
o.bind("SUPER + ALT + Z", "VoxChat: toggle wake mode", vox .. " wake toggle")

-- Keep the widget small, floating, bottom-right and unfocused on open. It is
-- not pinned, so games and Freebuff stay on top until you call it
-- (SUPER + ALT + W). Clicks are handed back to the previous window by the
-- widget itself, so toggles still work without keeping focus.
o.window({ class = "^(voxchat-widget)$" }, { float = true, no_initial_focus = true, no_anim = true, move = "monitor_w-window_w-12 monitor_h-window_h-40" })
-- No Omarchy/hyprbars titlebar: the panel is only 132 px tall.
hl.window_rule({ name = "voxchat-widget-no-bar", match = { class = "^(voxchat-widget)$" }, ["hyprbars:no_bar"] = true })
LUA
# Caps Lock must not act as a caps modifier. Set xkb option caps:none once.
if [ -f "$HYPR/input.lua" ] && ! grep -q 'caps:none' "$HYPR/input.lua"; then
  cat >> "$HYPR/input.lua" <<'LUA'

-- VoxChat: Caps Lock is the push-to-talk key, not a caps modifier.
-- It never types capital letters; see hypr/voxchat.lua for the hold binding.
hl.config({
  input = {
    kb_options = "caps:none",
  },
})
LUA
fi
if ! grep -q 'require("hypr.voxchat")' "$HYPR/hyprland.lua" 2>/dev/null; then
  printf '\n-- VoxChat voice-to-chat hotkeys.\nrequire("hypr.voxchat")\n' >> "$HYPR/hyprland.lua"
fi

# Autostart the daemon with Hyprland.
if [ -f "$HYPR/autostart.lua" ] && ! grep -q 'voxchat daemon' "$HYPR/autostart.lua"; then
  printf '\n-- VoxChat dictation/read-aloud daemon.\no.launch_on_start("voxchat daemon")\n' >> "$HYPR/autostart.lua"
fi
if [ -f "$HYPR/autostart.lua" ] && ! grep -q 'voxchat widget' "$HYPR/autostart.lua"; then
  printf 'o.launch_on_start("voxchat widget --hidden")\n' >> "$HYPR/autostart.lua"
fi

# Start (or restart) now and reload Hyprland so hotkeys work at once.
"$BIN/voxchat" restart
if command -v hyprctl >/dev/null 2>&1 && [ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]; then
  hyprctl reload >/dev/null 2>&1 || true
fi

say "Done."
"$BIN/voxchat" doctor || true
