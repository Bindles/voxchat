# How VoxChat was built, and why it is fast

*December 2026*

VoxChat is a local voice-to-chat tool for this PC (Omarchy, Hyprland, Wayland).
Hold `SUPER + ALT + V`, talk, release: the words appear in the window that has
focus. Other keys read the selection, the clipboard or new Freebuff Desktop
replies aloud in a natural voice. It runs fully on the machine. No cloud, no
accounts.

This post explains the design choices and where the speed comes from.

## The goal

I type a lot of prompts to coding agents. Talking is faster than typing, but
only when it is fast enough to feel like typing. A dictation tool that waits a
second or two after you let go of the key breaks the flow. So the target was:

- the text lands in under about a quarter of a second after release;
- it works in every focused window, including Electron apps and terminals;
- names (VoxChat, Omarchy, Hyprland, Freebuff) come out right;
- silence and room noise never become text;
- the idle cost is close to zero.

## The stack

VoxChat is one small Rust binary (standard library only) and a few helper
scripts.

```
Hyprland hotkey -> voxchat CLI -> Unix socket -> daemon
  ptt down  -> pw-record (s16le, 16 kHz mono) into memory
  ptt up    -> gain normalize -> WAV
            -> vocabulary hint (vocab.txt + learned words)
            -> POST http://127.0.0.1:8178/inference
            -> whisper-server (Vulkan GPU + Silero VAD) -> text
            -> wtype (or wl-copy + Ctrl+V) types into the focused window
  speak     -> markdown cleaner -> sentence chunks -> piper -> paplay
  stop      -> kills the current piper/paplay child
```

- **Core:** `src/main.rs` (CLI, doctor), `src/daemon.rs` (socket daemon,
  workers), `src/audio.rs` (record, normalize, WAV), `src/stt.rs` (whisper HTTP
  client), `src/tts.rs` (markdown cleanup, Piper), `src/inject.rs` (wtype and
  clipboard), `src/vocab.rs` (vocabulary hint and learning), `src/config.rs`
  (key=value settings), `src/util.rs` (paths, log, notify).
- **Speech-to-text:** whisper.cpp built with `-DGGML_VULKAN=ON`, running as
  `whisper-server` with the `ggml-small.en-q5_1` model and Silero VAD.
- **Voice out:** Piper TTS (`en_US-lessac-high`) and `paplay`.
- **Typing:** `wtype`, a Wayland virtual keyboard. It works in native Wayland
  windows, including Electron. A clipboard paste fallback exists
  (`inject_mode=paste`).
- **Freebuff Desktop auto-read:** a 300-line Node script reads the app's local
  IndexedDB write-ahead log, decodes completed assistant replies and prints one
  line per reply. The daemon cleans the markdown and reads it aloud.

## Why it is fast

**1. The model stays loaded.** Whisper is slow to load and fast to run. The
daemon starts `whisper-server` at login and keeps it warm. The model sits in
about 1.3 GB of VRAM at 0 % CPU idle. A dictation is then one local HTTP POST
instead of a process start. A one-shot `whisper-cli` run takes about 1.5 s more
per clip.

**2. The GPU does the work, at boost clock.** whisper.cpp runs on the RTX 3060
through Vulkan. A warm short clip transcribes in about 92 ms. The catch was
idle clock drop: after a few seconds the card fell to 210 MHz, so the first
dictation took 260-440 ms end to end. A 22 KB Vulkan helper (`voxchat-gpuheat`)
now keeps the GPU at boost clock while the key is held and is killed on
release. Release-to-text dropped from 373 ms to **114 ms** in the loopback
test, with the same words and accuracy. Details: `docs/STT-SPEED.md`.

**3. Audio never touches the disk.** `pw-record` writes raw PCM (16 kHz, mono,
16-bit) to a pipe that ends in memory. On release the daemon normalizes the
gain, wraps the samples in a WAV header in memory and posts them. There is no
temp file to write and read back.

**4. A noise gate that saves time and avoids junk.** Silero VAD runs before
whisper. If there is no speech, there is no transcript: nothing is typed and no
hallucinated words appear. It also means holding the key without talking is
cheap.

**5. Typing is not simulated key by key.** `wtype` uses the Wayland virtual
keyboard protocol. The text goes to the compositor in one call, and the focused
client receives it as normal input. That is why it also works when an
accessibility API would not.

**6. Read-aloud starts early.** Text is cleaned for speech (markdown, code
blocks, links, lists) and split into sentence chunks. Piper synthesizes the
first sentence while you start hearing it, and the next chunk is made while the
previous one plays. `SUPER + ALT + X` kills the current player at once, so
barge-in is instant.

**7. A short vocabulary hint, not a bigger model.** The default model is the
small English one (190 MB), the fastest good English model. Bigger models add
accuracy but cost time. Instead, VoxChat gives whisper a short initial prompt
with the names you use.

## Learning your words

Out of the box whisper wrote "Fox chat" for VoxChat, "Allmarkey" for Omarchy and
"Hypeland" for Hyprland. The fix is whisper's initial prompt: a hint with the
terms it should expect. VoxChat builds that hint on every dictation from two
files:

- `~/.config/voxchat/vocab.txt`: seeded words for this machine (Bindles, Nick,
  VoxChat, Omarchy, Arch, Hyprland, Freebuff, FreeCode, Buffy, ProjMap,
  Alienware, piper, whisper, Rust, Tauri, Quickshell and more). Hand-editable.
- `~/.local/state/voxchat/vocab-learned.tsv`: words learned automatically, with
  a count and a last-seen time.

Two cheap paths add words:

1. **Text you type in Freebuff Desktop.** Every five minutes the daemon runs
   `freebuff-replies.cjs --texts`. It reads the same local logs as auto-read and
   returns the prompt previews of recent runs. VoxChat keeps clear names
   (CamelCase, dotted or numbered names, or a capitalized word that repeats) and
   drops common words, lowercase words and near-typos of known words.
2. **Your fixes.** After a dictation, the daemon watches the clipboard and
   primary selection for about 8 seconds. If you double-click or copy a fixed
   word that was not in the dictated text, it is learned at once.

The hint is capped at 120 words (configurable, max 200): seed words first, then
learned words by frequency and recency. Measured on the sample sentence "Hi
Bindles, open VoxChat on Omarchy and check Freebuff, Hyprland, Rust, Quickshell
and whisper":

| Hint | Transcript | Warm time |
| --- | --- | --- |
| off | Hi Bindles! Open Fox chat on Allmarkey and check Freebuff, Hypeland, Rust, Quickshell and Whisper. | 0.134 s |
| on (55 words) | Hi Bindles, open VoxChat on Omarchy and check Freebuff, Hyprland, Rust, Quickshell and Whisper. | 0.152 s |

Three names fixed, about 15 ms added. Because the hint is capped, the cost stays
flat when the list grows. The prompt reads like a short sentence ("Hi there.
Names: Bindles, Nick, VoxChat, ...") because whisper handles that better than a
bare comma list: with a natural lead-in even the first word stays correct.

## A bug worth remembering

For a while push-to-talk worked in tests but not in the browser. The capture
produced clipped noise. The cause was `pw-record`: when it writes to stdout it
needs `--raw`. Without it the PCM stream was mangled (RMS near full scale,
peaks at 32768). With `--raw` the same microphone gives a clean signal (RMS
around 500). One flag. The lesson: when speech looks like noise, check the
recorder output before blaming the model.

## What it does not do

- No Windows build yet. The pieces are split so a Windows port mainly needs a
  local TCP transport instead of the Unix socket, a WASAPI recorder, SendInput
  typing and a WAV player. whisper.cpp and Piper both have Windows builds.
- Auto-read covers Freebuff Desktop, which keeps its replies in readable local
  logs. FreeCode Desktop and the Freebuff CLI are read with select + `SUPER +
  ALT + R` or copy + `SUPER + ALT + C`.
- Learning runs on text and selections. It does not read other windows.

## Try it

```sh
voxchat status         # daemon state, hint words, last timings
voxchat doctor         # check tools, models, devices
voxchat vocab          # current hint and learned words
voxchat transcribe-file clip.wav
```

Source, install steps and tuning notes: <https://github.com/Bindles/voxchat>.
