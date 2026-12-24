# VoxChat

Fast local voice-to-chat for this PC (Omarchy 4.6 / Arch, Hyprland + Wayland).
Hold one key, talk, release: your words appear in whatever window has focus
(Freebuff Desktop, FreeCode Desktop, Freebuff CLI in a terminal, browsers, editors).
A second set of keys reads replies and selections aloud in a natural local voice.

Everything runs on this machine. No cloud. No accounts. No wrappers.

## Stack

| Part | Choice | Why |
| --- | --- | --- |
| Core | One small Rust binary (`voxchat`, std only, ~3 MB RAM idle), warm recorder pre-started at daemon launch | Fast start, low idle use |
| Speech-to-text | whisper.cpp server, Vulkan GPU build, `ggml-small.en-q5_1`, GPU clock heartbeat while recording | RTX 3060 Vulkan: ~90 ms warm short clip; see `docs/STT-SPEED.md` |
| Noise gate | Silero VAD (`ggml-silero-v5.1.2.bin`) | Silence/noise gives no text instead of hallucinated words |
| Voice out | Kokoro-82M (`kokoro-onnx` + ONNX Runtime on the RTX 3060, voice `af_heart`) + `paplay`; Piper as fallback | Natural warm voice, about 0.1-0.25 s to first audio on GPU |
| Typing | `wtype` (Wayland virtual keyboard); clipboard paste fallback | Works in every focused window, including Electron |
| Wake word (optional, off by default) | sherpa-onnx keyword spotting, Zipformer 3.3M English model + Silero VAD, CPU only | ~1.7% of one core and ~150 MB idle, phrase in `wake_words` (default buffy), no whisper until the wake word fires |
| Notifications | `notify-send` with a clean `LD_LIBRARY_PATH`, `gdbus` D-Bus fallback | Works even when started from Freebuff Desktop's AppImage |
| Read aloud | `wl-paste` (selection/clipboard), `paplay` | No app support needed |
| Freebuff Desktop auto-read | Node watcher over Freebuff's local IndexedDB log | Reads completed replies straight from disk |
| Vocabulary hint | `~/.config/voxchat/vocab.txt` + learned words, sent as whisper `prompt` | Names come out right at no real speed cost |

## Hotkeys (Hyprland, in `~/.config/hypr/voxchat.lua`)

| Hotkey | Action |
| --- | --- |
| Hold `Caps Lock` | Push-to-talk. Hold while talking, release to stop and type into the focused window. Caps Lock never types capitals (`caps:none`) |
| Hold `SUPER + ALT + V` | Alternative push-to-talk key (same action) |
| Double-tap `Caps Lock` | Toggle game mode. In game mode Caps Lock does nothing for VoxChat and the key goes to the game |
| `SUPER + ALT + W` | Open the VoxChat widget (auto-read ON/OFF, speaking, game mode) |
| `SUPER + ALT + G` | Toggle game mode (same as double-tap Caps Lock) |
| `SUPER + ALT + Z` | Toggle wake-word mode (off by default; phrases in config `wake_words`) |
| `SUPER + ALT + R` | Read the selected text aloud |
| `SUPER + ALT + C` | Read the clipboard aloud |
| `SUPER + ALT + X` | Stop speaking now |
| `SUPER + ALT + SHIFT + X` | Mute / unmute speech |
| `SUPER + ALT + A` | Auto-read new Freebuff Desktop replies (on/off, default off) |

The existing Omarchy/Superwhisper dictation keys (`ALT + SPACE`, right Alt, F9)
are not touched. All old shortcuts keep working.

## Start, stop, check

```sh
voxchat start          # start the background daemon
voxchat status         # daemon state, last dictation and timings
voxchat doctor         # check all tools, models and devices
voxchat wake on|off|status   # wake-word mode and its state
voxchat shutdown       # stop the daemon (also stops whisper-server)
voxchat restart        # after config changes
```

The daemon starts with Hyprland (`o.launch_on_start("voxchat daemon")` in
`~/.config/hypr/autostart.lua`). Hotkey commands also auto-start it if needed.

Logs: `~/.local/state/voxchat/voxchat.log` and `whisper-server.log`.

## VoxChat widget (auto-read + auto-send + game mode + wake mode)

`voxchat widget` toggles a small dark panel (280 x 132). It starts visually
hidden on a closed Hyprland scratchpad workspace (`special:voxchat`) and opens
in the bottom-right corner, clear of the chat input and top-right
notifications, only when called with `SUPER + ALT + W` (or the desktop entry
**VoxChat Widget**). It also starts hidden with Hyprland
(`o.launch_on_start("voxchat widget --hidden")`).

The window rule in `~/.config/hypr/voxchat.lua` keeps it floating, unfocused
on open (`no_initial_focus`) and **not pinned**, with no titlebar. A click on a
toggle focuses the panel only for that instant; the widget hands focus straight
back to the window that was active (Freebuff stays focused). It hides again
when you close it with the `×` button, press `SUPER + ALT + W`, switch to
another window, or open a fullscreen game. Auto-hide waits while a dictation
is listening, transcribing or showing `done`; `×` never cancels a recording or
a running transcription.

What it shows:

- Header: `VoxChat`, one short state line with a dot (`listening`,
  `transcribing`, `done`, `ready`, `speaking`, `muted`, `waiting`, or
  `daemon off`), and a `×` close button.
- Four toggles with 30 px hit areas: **Auto-read: ON/OFF**, **Auto-send:
  ON/OFF**, **Game: ON/OFF** and **Wake: ON/OFF**. Each command is the same as
  before.
- A small hint under the toggles when game mode is on: `PTT off - click Game
  to leave`.

If the daemon is off, the widget shows `Daemon is not running.` with a
**Start** button. The widget polls the daemon every 30 ms while visible (500 ms
hidden) over its local socket, updates the state line directly and uses
Hyprland IPC without spawning `hyprctl`; `voxchat widget` toggles it through a
local control socket in `~/.local/run/voxchat/widget.sock`.

Measured on this PC (same 30 ms poll, real desktop):

- Pressing PTT to the panel showing `listening`: median **17 ms** (mean 17 ms,
  max 28 ms), down from median 96 ms (mean 103 ms, max 211 ms).
- Release to the text landing (fake `wtype`, 8 short sentences x 2, 2.5 s
  idle before every take): median **114 ms** (range 108-127 ms), down from
  **373 ms** before the GPU clock heartbeat (range 263-443 ms). Whisper
  inference itself is **92 ms** median (85-103 ms), down from 368 ms. In the
  real desktop (1.65 s clip) the earlier fixed path was 230 ms; the new
  heartbeat removes the 100-260 ms post-idle GPU clock ramp.

Speed notes: the daemon pre-warms its recorder at startup, so push-to-talk
only marks the buffer start and release copies it without killing or waiting
for a process. While the key is held, `voxchat-gpuheat` (a 22 KB Vulkan
compute helper installed by `install.sh`) keeps the RTX 3060 at boost clock;
it is killed on release, so whisper-server runs at full clock with no queued
work. If the helper is missing, VoxChat falls back to pinging whisper-server
with a tiny warm-up clip about once a second. See `docs/STT-SPEED.md` for the
full model/runtime comparison, sources and before/after numbers. The whisper
request skips the old pre-flight `/` check, the vocabulary prompt is cached by
file size/mtime, clipboard and selection are read in parallel with
transcription, and Hyprland focus/active-window calls go through the
compositor socket instead of `hyprctl`.

## Caps Lock mic key and game mode

Caps Lock is the main push-to-talk key. Two Hyprland settings make it safe:

- `~/.config/hypr/input.lua` sets `kb_options = "caps:none"`, so Caps Lock is
  no longer a caps modifier and never types capitals.
- `~/.config/hypr/voxchat.lua` binds `Caps_Lock` with a non-consuming hold
  bind: press = `voxchat ptt down`, release = `voxchat ptt up`. `SUPER + ALT +
  V` stays as the alternative key.

**Game mode** (`voxchat game on|off|toggle`, `SUPER + ALT + G`, the widget, or
double-tap Caps Lock):

- Push-to-talk is off. Caps Lock does nothing for push-to-talk: no recording,
  no whisper request, no typed text. Because the bind is non-consuming and caps
  is `caps:none`, the key goes back to the game.
- **Game mode turns off only push-to-talk** (Caps Lock / `SUPER + ALT + V`).
  If wake mode is on, it keeps listening in game mode, so hands-free talking
  works while gaming: say "buffy" (or another phrase in `wake_words`) and
  speak. Game mode does not
  change audio devices, mixer settings or mic gain; without wake mode it starts
  no microphone capture at all.
- **Why `code:66`:** with `caps:none` the Caps key has no `Caps_Lock` keysym
  (XKB maps it to `VoidSymbol`), so a bind named `Caps_Lock` can miss. The
  Hyprland bind uses the hardware key code `code:66` (Caps Lock) instead, which
  matches with or without the keysym.
- **Double-tap timing:** a tap is a press-release of 450 ms or less and never
  dictates. Two taps toggle game mode when the second press starts within
  500 ms after the first release (or the second short tap ends within 700 ms
  of the first release). The toggle fires on the second press, so it does not
  depend on the second release. Every press and release is logged in
  `~/.local/state/voxchat/voxchat.log` (`ptt down:` / `ptt up:` lines).
- A single quick tap in game mode does nothing and stays in game mode.
- To leave game mode: double-tap Caps Lock again, click **Game mode** in the
  widget, press `SUPER + ALT + G`, or run `voxchat game off`. If the Caps Lock
  gesture ever feels unreliable, the widget button and `SUPER + ALT + G` are
  the direct one-event toggles. A desktop notification says how to leave when
  game mode turns on.
- The state is saved in `~/.config/voxchat/config` (`game_mode=true|false`) and
  shown in `voxchat status` and the widget.
- Game mode and wake mode run together. Turning game mode on or off does not
  stop or restart the wake worker, and turning wake mode on while game mode is
  on starts it at once.

## Wake-word mode (optional, off by default)

Push-to-talk (Caps Lock) stays the default and works whenever wake mode is off.
Wake mode adds a hands-free trigger:

1. The daemon runs a small CPU keyword spotter (`lib/wake-worker.py`,
   sherpa-onnx `KeywordSpotter` with the 3.3M-parameter English BPE Zipformer
   model `sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01` and its own
   `parec` mic capture at 16 kHz mono). It reads 100 ms chunks and calls no
   whisper model. The default wake phrase is **"buffy"** (`wake_words=buffy`;
   add more with a comma list, for example `buffy,pineapple`).
2. When the phrase fires, the widget state changes to **listening** and the
   worker feeds audio to Silero VAD (`silero_vad.onnx`, 512-sample windows,
   `min_silence_duration` from `wake_silence_ms`). It keeps about 1.5 s of
   pre-roll from before the hit so the start of the sentence is not clipped.
3. After about 1 s of silence (default 1000 ms), the worker sends the utterance
   to VoxChat. The daemon runs the usual whisper.cpp Vulkan transcription and
   keeps only the text after the wake phrase. Speech before the wake phrase is
   dropped (for example "I am talking to Sam, Buffy move this window" becomes
   "move this window"), and a one-letter mishearing of the wake word ("Wuffy"
   for "buffy") is also stripped. If a sentence follows, the daemon types the
   rest into the target window, logs `wake dictated ...`, and the worker goes
   back to waiting. Only then is the GPU whisper model used.
4. If you pause after just the wake phrase ("Buffy."), VoxChat does not
   drop the turn: it logs `wake: only wake phrase heard (...), still listening
   for the sentence`, keeps the widget state on **listening**, and tells the
   worker to stay in listening mode for up to 1 s so you can say the sentence
   next. The same applies to a silence-only utterance. Then say the sentence
   normally and it is transcribed and typed as in step 3.

Controls:

```sh
voxchat wake on       # start listening for the wake word
voxchat wake off      # stop the worker (off)
voxchat wake status   # wake: on (waiting|listening) or wake: off
voxchat wake toggle   # same as SUPER + ALT + Z and the widget button
voxchat autosend on   # press Enter after the next dictation (any mode)
voxchat autosend off  # type text only (default)
```

In wake mode: `voxchat status` shows `wake: on (waiting|listening)`, the
configured phrases, `wake_worker` (`running` or `not running`), `wake_source`
(`default mic` or the configured `source=`) and `inject_target` (`focused` or
`freebuff`), so you can see at a glance whether the worker and its `parec`
capture are up and where the text goes. The daemon log shows `wake worker
started ... source=...`, `wake worker ready: READY cpu` and `wake worker
stdout closed` lines. The widget shows the state line even in game mode. Wake
mode stays `waiting` or `listening` in game mode too.

Config keys (in `~/.config/voxchat/config`, or `voxchat config set KEY VALUE`):

| Key | Default | Meaning |
| --- | --- | --- |
| `wake` | `false` | Wake-word listener on/off. Off until you turn it on with `voxchat wake on`, `SUPER + ALT + Z`, or the widget. |
| `wake_words` | `buffy` | Comma-separated wake phrases. `wake_word=` is kept as the old one-phrase alias. |
| `source` | empty | Microphone for push-to-talk and wake mode. Empty = system default; otherwise a name from `pactl list sources short`. |
| `auto_send` | `false` | Press Enter after typing the text, in the same target window. |
| `inject_target` | `focused` | `focused` types into the active window (Freebuff Desktop, freecode Desktop, terminal, browser, editor). `freebuff` focuses the Freebuff Desktop window, types (and presses Enter if `auto_send` is on), then gives focus back. |
| `wake_silence_ms` | `1000` | Silence after speech that ends a wake utterance. |

Wake mode is off by default. `voxchat wake on` (or the widget / hotkey) turns
it on; `voxchat wake off` stops it. The state is saved as `wake=true|false` in
`~/.config/voxchat/config`.

## Auto-send after dictation (`auto_send`)

`auto_send` is a boolean setting, default **false**: VoxChat only types the
dictated text, like before. With `auto_send=true` it presses Enter right after
the text is typed, so a chat message is sent in one go. It works in every
dictation path: hold **Caps Lock**, hold **SUPER + ALT + V**, and wake-word
mode.

```sh
voxchat config set auto_send on     # or off; reloads the daemon automatically
voxchat autosend on|off|toggle      # same setting from the CLI
```

In the widget, click **Auto-send: ON / OFF**. The setting is saved as
`auto_send=true|false` in `~/.config/voxchat/config`; `voxchat status` shows
`auto_send: on|off`, and the log shows `auto_send: pressed Enter (dictation)`
or `(wake)` and `auto_send Enter` at the end of the `dictated ...` line. If
Enter could not be pressed, the log shows `auto_send failed: ...` and a
desktop notification appears.

### Idle cost (measured on this PC)

While waiting for the wake phrase with the default mic source, the wake
worker (Python + sherpa-onnx KWS + Silero VAD) used about **1.7% of one CPU
core** (17 CPU ticks in 10 s, 1 KWS thread) and about **150 MB RSS**; its
`parec` child used about **0.0-0.1% of one core** and **6 MB RSS**.
Whisper-server stays dormant in VRAM as usual. After a wake word, the whole
round trip in the tests was about **190-290 ms** (about 110-130 ms whisper STT,
70-160 ms injection). The wake worker is stopped when wake mode is off; it
keeps running in game mode.

Added delay for the hands-free path: `wake_silence_ms` (1000 ms by default)
plus one 100 ms KWS chunk to detect the wake word plus whisper STT + typing.
On the loopback test the STT + injection part was **70-340 ms** (whisper on
the RTX 3060; real `wtype` typing can add about 50-250 ms). So expect about
**1.3-1.5 s** from the end of the command to the text in the box.

### Change or pick phrases

```sh
voxchat config set wake_words "buffy"                # default, comma list
voxchat config set wake_words "buffy,pineapple"      # optional extra phrase
voxchat config set inject_target freebuff            # or focused (default)
voxchat wake off && voxchat wake on                  # or voxchat restart
# or in ~/.config/voxchat/config:
# wake_words=buffy
# wake_word=buffy                # old one-phrase key still accepted
# wake_silence_ms=1000
# inject_target=focused
```

How it works: the worker tokenizes each phrase into BPE pieces with the model's
`bpe.model` and `tokens.txt` (`sherpa_onnx.text2token`) and writes one keyword
line per phrase, such as `▁PI NE A PP LE @PINEAPPLE` and `▁BU FF Y @BUFFY`.
**No training is needed** for any English word or phrase that the model's BPE
vocabulary can spell. Prefer normal English words that appear in its training
text; very short phrases or invented names may need a threshold tweak
(`keywords-threshold` in the worker) or a model with the word. If you really
need an unsupported custom word, the only heavier route would be training a new
KWS model (sherpa-onnx KWS training recipes); this is not needed for
"pineapple", "buffy" or ordinary English phrases. Old configs that only set
`wake_word=` keep that phrase and also get `buffy`. The worker rejects random
speech: the test phrase without a wake word ("I like fruit salad and
bananas.") produced no wake event and no typed text.

### Tested

- Wake model with `--wav`: fires on "Pineapple. What is the weather in Berlin
  today?" (`WAKE PINEAPPLE`) and on "Buffy, what time is it?" (`WAKE BUFFY`),
  and not on random speech, a normal Kokoro voice sample or silence.
- Live virtual mic end-to-end: random speech typed nothing; the wake phrase +
  question typed **"what is the weather in Berlin today?"** (pineapple) and
  **"what time is it?"** (buffy) into a focused scratch text window, with the
  wake phrase stripped and the state returning to waiting.
- Synthetic loopback (PipeWire null-sink monitor + fake `wtype`, game mode on):
  "Buffy, move this window." typed **"move this window."**;
  "I am talking to Sam." produced no wake event and no text;
  "I am talking to Sam, Buffy, move this window." typed only **"move this
  window."** (speech before the wake word filtered out).
- Freebuff target + auto_send: with `inject_target=freebuff` and
  `auto_send=true`, the fake `hyprctl` log showed `activewindow -j`, `dispatch
  focuswindow class:freebuff`, text + Return, then `dispatch focuswindow
  address:0xabc123` (focus restored). With `inject_target=focused` no hyprctl
  call is made.
- With game mode on and wake mode on, the buffy phrase still typed
  "move this window." while push-to-talk stayed off and the wake worker stayed
  the same process. With wake mode off, game mode started no mic capture.
- Wake-only pause follow-up: saying only "Buffy." fired the wake word, the
  state stayed **listening**, the log said `only wake phrase heard ("Buffy."),
  still listening for the sentence`, and the next sentence ("What time is
  it?") was then typed into the focused scratch window.
- Auto-send: with `auto_send=on`, the wake-mode sentence typed the text and
  pressed Enter (the scratch window received the activate event and the log
  showed `auto_send Enter`). With `auto_send=off`, only the text was typed.

## Test the pieces

```sh
voxchat speak "Hello Nick. **VoxChat** is ready."   # read text aloud (markdown cleaned)
voxchat stop                                          # stop speaking
voxchat speak-clipboard                               # read clipboard
voxchat config set inject_mode paste                  # switch to clipboard paste
voxchat voices                                         # list Kokoro and Piper voices
voxchat config set engine kokoro                      # natural voice (default)
voxchat config set engine piper                       # fast CPU fallback
voxchat config set voice af_bella                     # Kokoro voice
voxchat config set voice en_US-amy-medium             # Piper voice
  voxchat transcribe-file /path/clip.wav                # test STT on a 16 kHz mono WAV
voxchat vocab                                          # show the current hint
voxchat vocab add Kubernetes Zed                        # add words by hand
voxchat vocab learn                                    # learn from Freebuff text now
```

## Tuning speed and quality

Config file: `~/.config/voxchat/config` (key=value). Use
`voxchat config set KEY VALUE` or edit it, then `voxchat restart`.

- **Model** (`model=`): default `ggml-small.en-q5_1.bin` (190 MB, fastest good English).
  More accurate, still fast on the RTX 3060:
  - `ggml-medium.en-q5_0.bin` (about 540 MB)
  - `ggml-large-v3-turbo-q5_0.bin` (multilingual, about 550 MB)
  Download into `~/.local/share/voxchat/models/` from
  `https://huggingface.co/ggerganov/whisper.cpp/resolve/main/<file>`, then
  `voxchat config set model <file>` and `voxchat restart`.
- **Engine** (`engine=`): default `kokoro` (Kokoro-82M, warm and natural).
  `piper` is the fast CPU fallback.
  - **Kokoro voices** (`voice=` with `engine=kokoro`): default `af_heart`.
    Quick voices: `af_heart` and `bf_emma` (the only ones shown by
    `voxchat voices`). All other Kokoro voices still work with
    `voxchat config set voice ID`; list every id with `python
    ~/.local/share/voxchat/tools/kokoro/bin/python
    ~/.local/share/voxchat/kokoro-tts.py --list-voices`. Sample picks: nerdy
    `af_nicole`, `af_sky`, `af_nova`, `am_fenrir`; Asian `jf_alpha` (Japanese,
    `--lang ja`), `zf_xiaobei` and `zf_xiaoxiao` (Chinese, `--lang cmn`).
  - **Piper voices** (`voice=` with `engine=piper`): `en_US-lessac-high` (old
    default), `en_US-ryan-high`, `en_US-amy-medium`, `en_US-hfc_female-medium`,
    `en_US-kristin-medium` are installed. Any Piper `.onnx` voice works: put
    `<name>.onnx` and `<name>.onnx.json` in `~/.local/share/voxchat/voices/`
    and set `voice=<name>`.
  - **Speed** (`length_scale=`): works for both engines. For Kokoro it is
    converted to speed (`speed = 1 / length_scale`).
- **Voice samples:** `samples/` has the same warm English line rendered with
  Kokoro quick voices (`af_heart`, `bf_emma`), nerdy picks (`af_nicole`,
  `af_sky`, `af_nova`, `am_fenrir`), older Kokoro picks (`af_bella`,
  `af_aoede`), Asian voices (`kokoro-jf_alpha-ja.wav` Japanese,
  `kokoro-jf_alpha-en.wav` English, `kokoro-zf_xiaobei-zh.wav` Chinese,
  `kokoro-zf_xiaoxiao-zh.wav` Chinese, `kokoro-zf_xiaoxiao-en.wav` English) and
  Piper (`lessac-high`, `ryan-high`, `amy-medium`, `hfc_female-medium`,
  `kristin-medium`). Hear them all:

  ```sh
  for f in ~/Projects/voxchat/samples/*.wav; do echo "$f"; paplay "$f"; done
  ```

  Re-render with `scripts/render-samples.sh`.
- **Voice speed** (`length_scale=`): `1.0` normal, `0.9` faster, `1.15` slower.
- **GPU/CPU** (`whisper_threads=6`): the Vulkan backend uses the RTX 3060; the CPU
  thread count matters only if the GPU is unavailable or `use_server=false`.
- **GPU clock heartbeat** (`voxchat-gpuheat`): `install.sh` builds and installs
  the helper (`scripts/build-gpuheat.sh`, needs `g++`, `glslc` and the vendored
  Vulkan headers). It runs only while push-to-talk or wake listening records
  and holds the GPU at boost clock. Without it, VoxChat falls back to the
  slower whisper warm-up ping loop. No config key is needed.
- **VRAM vs latency** (`use_server=true`): whisper-server stays loaded (about 1.3 GB
  VRAM, 0 % CPU idle) so the first word comes back in about 0.1 s. Set
  `use_server=false` to run one-shot `whisper-cli` per dictation (frees VRAM but
  adds about 1.5 s).
- **Wake mode** (`wake=false`, `wake_words=buffy`, `wake_silence_ms=1000`):
  see the wake-word section above. Off by default; `wake_words` is a
  comma-separated phrase list; `wake_silence_ms` is the silence after speech
  that ends a wake utterance.
- **Target** (`inject_target=focused`): `focused` types into the active window;
  `freebuff` focuses the Freebuff Desktop window, types and sends Enter there,
  then gives focus back. Set it with `voxchat config set inject_target freebuff`.
- **Auto-send** (`auto_send=false`): press Enter right after dictation in all
  modes (Caps Lock, `SUPER + ALT + V`, wake mode). False types only. Also
  `voxchat config set auto_send on|off`, `voxchat autosend`, or the widget's
  **Auto-send** button.
- **Noise gate** (`vad=true`): keeps silence and background noise from turning into
  text. Keep it on.
- **Mic level** (`normalize=true`): normalizes each clip before STT.
- **Mic choice** (`source=`): empty means the system default source. Put a PipeWire
  node name from `pactl list sources short` to use a specific microphone.
- **Injection** (`inject_mode=type|paste`): `type` (default) types the words
  directly with wtype. `paste` copies to the clipboard, sends Ctrl+V and restores
  your clipboard. Use `paste` if an app ever ignores typed keys. Terminal apps
  paste with Ctrl+Shift+V, so `type` is the right choice for Freebuff CLI.
- **Max length** (`max_record_secs=120`): safety stop for a stuck key.
- **Vocabulary hint** (`vocab=true`, `vocab_max_words=120`): sends your names and
  terms to whisper as an initial prompt on each dictation. Keep the cap at 120
  words or less so whisper stays fast. `vocab=false` turns the hint off.
- **Learning** (`learn=true`, `learn_interval=300`): background learning of new
  words from Freebuff Desktop text (every 5 min) and from your post-dictation
  fixes. `learn=false` stops all learning; your words stay.

## Personal vocabulary that learns your words

Whisper mishears names: on this PC it wrote "Fox chat" for VoxChat, "Allmarkey"
for Omarchy and "Hypeland" for Hyprland. VoxChat fixes this with a short hint
(whisper's initial prompt) built from two files:

- **`~/.config/voxchat/vocab.txt`** - your words, one per line (`#` for
  comments). Installed with a seed list: Bindles, Nick, VoxChat, Omarchy, Arch,
  Hyprland, Wayland, Freebuff, FreeCode, Buffy, BuffDeck, ProjMap, Alienware,
  Legion, Asus, piper, whisper, Rust, Tauri, Quickshell, Electron, Vulkan,
  PipeWire, Silero, wtype, wl-copy, paplay, ggml, GitHub and more. Edit it or
  run `voxchat vocab add WORD`.
- **`~/.local/state/voxchat/vocab-learned.tsv`** - words VoxChat learns by
  itself, with a count and last-seen time.

On every dictation the daemon rebuilds the hint: seed words first, then learned
words sorted by how often and how recently they appeared. It removes duplicates,
skips one-letter typos of known words, and stops at `vocab_max_words` words
(default 120, max 200). The hint is sent as the `prompt` field to whisper-server
(or `--prompt` for whisper-cli). Example:

```
Hi there. Names: Bindles, Nick, VoxChat, Omarchy, Arch, Hyprland, ... , Node.js.
```

### How it learns (two cheap, local ways)

1. **Words you type in Freebuff Desktop.** Every `learn_interval` seconds (default
   300) the daemon runs `freebuff-replies.cjs --texts`. It reads the same local
   IndexedDB logs as auto-read and returns the prompt previews of your recent
   Freebuff runs. VoxChat keeps names that look like products, tools or people
   (CamelCase, dotted or numbered names such as `Node.js`; or a capitalized word
   that repeats). Common English words, plain lowercase words and near-typos of
   known words are ignored. Each run is tracked in
   `~/.local/state/voxchat/vocab-seen.txt` so words are not counted twice.
2. **Your fixes after dictation.** After each dictation, VoxChat watches the
   clipboard and primary selection for about 8 seconds. If you select a word
   (double-click) or copy a fixed sentence that contains a word which was not in
   the dictated text, that word is learned. The daemon logs
   `learned from correction: WORD`.

No model download, no cloud, and the job is idle between passes. The hint is
re-read for each dictation, so new words work at once without a restart.

### Inspect and clear

```sh
voxchat vocab            # current hint, learned words, counts, age
voxchat vocab learn      # run a Freebuff learning pass now
voxchat vocab add WORD   # add your own word to vocab.txt
voxchat vocab clear      # forget all learned words
voxchat vocab clear all  # forget learned words and reset vocab.txt to the seed
```

`voxchat status` shows `vocab: N hint words (M learned), learning: on|off`.

### Measured result on this PC

Prompt: "Hi Bindles, open VoxChat on Omarchy and check Freebuff, Hyprland, Rust,
Quickshell and whisper." (Piper TTS sample, whisper `small.en-q5_1`, RTX 3060 Vulkan):

| Hint | Transcript | Warm time |
| --- | --- | --- |
| off | Hi Bindles! Open Fox chat on Allmarkey and check Freebuff, Hypeland, Rust, Quickshell and Whisper. | 0.134 s |
| on (55 words) | Hi Bindles, open VoxChat on Omarchy and check Freebuff, Hyprland, Rust, Quickshell and Whisper. | 0.152 s |

VoxChat, Omarchy and Hyprland are correct with the hint. Cost: about 15 ms
(about 10 %) per dictation. The hint cap keeps that cost flat as the list grows.

## Freebuff Desktop auto-read (optional)

`SUPER + ALT + A` turns it on. While on, a small Node watcher
(`~/.local/share/voxchat/freebuff-replies.cjs`) watches the local IndexedDB
write-ahead logs that the Freebuff Desktop web app keeps under
`~/.config/Freebuff/Partitions/freebuff-hosted-*/IndexedDB/`. It finds newly
completed assistant replies, prints them to the daemon, and the daemon cleans the
markdown and reads them with Piper. Replies that existed before you turned it on
are skipped. It only reads local files and needs `node`.

`voxchat autoread on|off|toggle` does the same, and the state is saved in the config.

`voxchat game on|off|toggle` controls game mode and `voxchat widget` opens the
widget (or reports its PID if it is already running).

## How it works

```
Hyprland hotkey -> voxchat CLI -> Unix socket -> daemon
  ptt down  -> pw-record (s16le, 16 kHz mono) into memory
  ptt up    -> gain normalize -> WAV -> POST http://127.0.0.1:8178/inference
            -> vocabulary hint (vocab.txt + learned words) -> whisper-server
               (Vulkan GPU + Silero VAD) -> text
            -> wtype (or wl-copy + Ctrl+V) types into the focused window,
               or into the Freebuff Desktop window when inject_target=freebuff
            -> auto_send=true: wtype -k Return right after typing
  speak     -> markdown cleaner -> sentence chunks -> kokoro worker (GPU)
               or piper -> paplay
  stop      -> kills current paplay child and drops pending chunks
```

Files:

- `src/main.rs` CLI + doctor; `src/daemon.rs` socket daemon, workers;
  `src/audio.rs` recording/normalize/WAV; `src/stt.rs` whisper-server HTTP +
  whisper-cli fallback;   `src/tts.rs` markdown cleanup + Kokoro worker/Piper;
  `src/wake.rs` wake worker paths/checks; `src/bin/voxchat-widget.rs`
  egui/eframe widget (auto-read, speaking, game, wake); `lib/wake-worker.py`
  wake-word KWS + Silero VAD worker; `lib/kokoro-tts.py` Kokoro-82M ONNX worker;
  `src/inject.rs`
  wtype/clipboard; `src/vocab.rs` vocabulary hint + learning; `src/config.rs`
  settings; `src/util.rs` paths/log/notify.
- `lib/freebuff-replies.cjs` Freebuff Desktop reply watcher (`--watch` auto-read,
  `--texts` typed text for vocabulary learning).
- `vocab.txt` seed vocabulary (installed to `~/.config/voxchat/vocab.txt`).
- `site/index.html` landing page; `docs/blog-post.md` how it was built and why it is fast.
- `install.sh` build + install + models (whisper, Kokoro, Piper) + hotkeys +
  autostart.
- `scripts/render-samples.sh` renders `samples/*.wav` with every installed voice.
- `scripts/build-whisper.sh` builds whisper.cpp with Vulkan into `vendor/`.

Installed files: `~/.local/bin/voxchat`, `~/.local/bin/voxchat-widget`,
`~/.local/share/applications/voxchat-widget.desktop`,
`~/.local/share/voxchat/{bin,models,models/kokoro,models/wake,voices,wake-worker.py,kokoro-tts.py,freebuff-replies.cjs}`,
`~/.local/share/voxchat/tools/{kokoro,piper-tts,wake}` (uv-managed Python envs),
`~/.config/voxchat/{config,vocab.txt}`, `~/.config/hypr/voxchat.lua`.
State files: `~/.local/state/voxchat/{voxchat.log,whisper-server.log,
vocab-learned.tsv,vocab-seen.txt}`.

## Upgrade check before building from source

`scripts/build-whisper.sh` fetches whisper.cpp, Vulkan-Headers and SPIRV-Headers
into `vendor/` and builds with `-DGGML_VULKAN=ON` using the installed `glslc`
(shaderc). No root packages were installed: Vulkan headers come from the fetched
copy, and Piper runs from a `uv tool` environment inside
`~/.local/share/voxchat/tools/`.

## Voice engines (tested on this PC, RTX 3060)

Same warm line ("Hey Nick. Everything is running smoothly. Take a breath, I have
got this handled, and I am right here with you.", 6 s of audio) on each engine:

| Engine / voice | Time to audio (warm) | Notes |
| --- | --- | --- |
| **Kokoro-82M `af_heart` on CUDA** | **0.17-0.23 s** (short chunk 0.04-0.13 s) | Default pick. Warm, natural female. Worker stays loaded in the daemon. |
| Kokoro-82M on CPU (12 cores) | 1.0-1.9 s | Same voice, too slow for first-audio target; GPU used when present. |
| Piper `en_US-lessac-high` | 1.14 s (old default) | Clear but flat. |
| Piper `en_US-ryan-high` | 1.02 s | Male. |
| Piper `en_US-amy-medium` | 0.64 s | Warmer, fast CPU. |
| Piper `en_US-hfc_female-medium` | 0.60 s | Warm female, fast CPU. |
| Piper `en_US-kristin-medium` | 0.61 s | Warm female, fast CPU. |
| Coqui XTTS-v2 | not installed | Weights are CPML (non-commercial use only, including outputs); about 2.1 GB plus PyTorch; short sentence about 1-2 s on an RTX 3060. Slower than Kokoro and more restrictive. |

The Kokoro runtime is a uv venv at `~/.local/share/voxchat/tools/kokoro`
(`kokoro-onnx`, `onnxruntime-gpu` and the CUDA 13 wheel libs). VoxChat starts one
persistent worker (`lib/kokoro-tts.py --serve`) in the daemon and sends JSON
jobs over stdin, so the model loads once. If the GPU libs are missing it falls
back to CPU by itself.

## Windows later

The core is split by capability, not by OS: recording, transcription, speech,
injection and the config/cleanup logic sit behind small command adapters. For a
Windows build, add a transport module (localhost TCP or named pipe instead of the
Unix socket), a WASAPI recorder, `SendInput`/clipboard injection and a DirectShow
or WAV player; whisper.cpp (Vulkan/CUDA) and Piper both have Windows builds. The
whisper-server HTTP protocol and the `freebuff-replies.cjs` watcher are portable.

## Notes

- The default microphone on this PC (`USB Camera` mono) currently delivers a loud
  constant hiss (clipped at full scale), so the VAD gate is important. If live
  dictation misses your voice, pick another source in `source=` or lower the
  camera mic gain, then check `voxchat status` / the log.
- Freebuff CLI in a terminal is plain typing, so it works like any terminal.
  Freebuff Desktop and FreeCode Desktop are Wayland Electron windows and accept
  the same wtype input. If one ever ignores typed keys, switch to
  `inject_mode=paste`.
- Auto-read targets Freebuff Desktop (the hosted web app logs). FreeCode Desktop
  and Freebuff CLI replies are read with `SUPER + ALT + R` (select text) or
  `SUPER + ALT + C` (copy text) for now.
- Notifications: Freebuff Desktop starts the daemon with its AppImage lib dir in
  `LD_LIBRARY_PATH`, which broke `notify-send` (missing symbol). The daemon now
  strips `.mount_freebu*` entries from `LD_LIBRARY_PATH` at startup, and
  `util::notify` clears `LD_LIBRARY_PATH`/`LD_PRELOAD` for `notify-send` with a
  direct `gdbus` call to `org.freedesktop.Notifications.Notify` as fallback.
