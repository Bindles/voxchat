# Speech-to-text speed on this PC (RTX 3060, December 2026)

What VoxChat used before this round:

- whisper.cpp `whisper-server` v1.9.6, Vulkan GPU backend on the RTX 3060
- model `ggml-small.en-q5_1.bin` (small.en, 190 MB, 5-bit quantized)
- Silero VAD (`ggml-silero-v5.1.2.bin`) before whisper
- vocabulary prompt from `~/.config/voxchat/vocab.txt` + learned words
- `whisper_threads=6`, warm server kept loaded (~1.3 GB VRAM)

Measured on this PC, a warm short dictation took about 85-110 ms inside
whisper-server. After 2-3 s of desktop idle the first request took 190-370 ms:
`nvidia-smi` showed the GPU at 210 MHz / P8 before the request and 1980 MHz
during it. That DVFS clock ramp was the largest remaining latency cost, not
the model or the runtime.

## Options compared

Numbers below are from the projects' own benchmarks, independent tests
collected during this review, and local measurements on the RTX 3060.

| Option | Speed on short English clips | Accuracy on short commands | VRAM / RAM / install | Offline | Verdict |
| --- | --- | --- | --- | --- | --- |
| **small.en q5_1 + vocab prompt + VAD** (current, warm at boost clock) | ~85-110 ms server time; 114 ms release-to-text end to end in the loopback test | 2/70 word errors (2.9%) on 10 command clips, including names | ~1.3 GB VRAM, 190 MB model, already installed | Yes | **Picked**, with GPU clock heartbeat |
| base.en + prompt | ~44 ms warm GPU, ~70-120 ms release-to-text | 4/70 word errors (5.7%) on the same clips; worse on names and domain words | ~0.7 GB VRAM, 148 MB model | Yes | Rejected: speed gain is small next to the clock-ramp cost, and accuracy drops |
| distil-small.en / distil-medium.en | Similar to small.en warm; distil-small.en about 1.3-2x faster on CPU, less on GPU | Distil-small.en WER between base.en and small.en in independent comparisons; smaller English-only set | 150-330 MB | Yes | Rejected: no clear GPU win over small.en warm at equal accuracy |
| medium.en / large-v3-turbo | 1.5-4x slower on GPU | Higher WER accuracy, not needed for short commands | 540-550 MB, more VRAM | Yes | Rejected: slower, no accuracy gain needed here |
| faster-whisper / CTranslate2 (GPU) | Nearly equal to whisper.cpp for single-stream GPU; faster on CPU with int8 | Same Whisper models, same accuracy | 200 MB-1.5 GB models; Python/CTranslate2 runtime | Yes | Rejected: no single-stream GPU win, adds a runtime and model conversion |
| Whisper with no VAD | 9-40 ms less | Bad on short clips: base.en/small.en hallucinated `[static]`, `[sub by sk cn2]`, `You`, `(water rushing)` on noise/silence | Same | Yes | Rejected: VAD is cheap and prevents junk |
| Streaming / early commit | Lower perceived latency, no lower total | Partial hypotheses and revisions; poor fit for push-to-talk | Same | Yes | Rejected: complexity for no total-time gain on 1-3 s clips |
| Parakeet TDT 0.6B v3 q8 (GGUF, `parakeet-cli` / faster-whisper / NeMo) | ~21 ms GPU warm, ~78-126 ms CPU/L4 class; on this PC 82 ms after 2 s idle, 176 ms after 3 s | 13/70 word errors (18.6%) on the same command clips with no prompt support (Vox chat, Amarky, Hypaland, Buff Deck, Proj map); independent 2026 short-English test put Parakeet v3 near small.en (3.8% vs 4.3%) on clean read speech | 669 MB q8_0; libparakeet in whisper.cpp v1.9.6 has no server mode; Python/NeMo adds a heavy runtime | Yes | Rejected: fastest warm, but names/commands were clearly worse and there is no prompt fix |
| GPU clock heartbeat while recording (chosen speedup) | Removes the post-idle spike: 85-92 ms server time after 0.25-2 s holds | No change to model or prompt, so accuracy is identical | 22 KB helper, no model, no VRAM, ~45 W GPU only while the key is held | Yes | **Chosen** alongside current model |

Sources: whisper.cpp v1.9.6 release notes and GGML Vulkan benchmarks
(https://github.com/ggml-org/whisper.cpp); faster-whisper and CTranslate2
benchmarks (https://github.com/SYSTRAN/faster-whisper,
https://github.com/OpenNMT/CTranslate2); Parakeet GGUF weights and sizes
(https://huggingface.co/ggml-org/parakeet-GGUF); independent Whisper/Parakeet
WER comparisons from sxf.si, quillforall (2026 short-English WER), and OINF
Parakeet latency numbers (124 ms L4 / 78 ms RTX 3090); NVIDIA DVFS
first-request studies on GPU clock ramp; local measurements below.

## Decision

Keep `ggml-small.en-q5_1.bin`, the vocabulary prompt and Silero VAD on
whisper.cpp Vulkan. None of the smaller or alternative models beat small.en
on accuracy for short commands with names, and none gave a GPU speed gain
large enough to justify losing accuracy. The real remaining cost was the GPU
dropping to P8 (210 MHz) after idle, so the first dictation paid a 100-260 ms
clock-ramp penalty.

Change: while push-to-talk is held (and while wake listening is active),
VoxChat spawns `voxchat-gpuheat`, a 22 KB Vulkan compute helper built by
`scripts/build-gpuheat.sh` from `lib/gpuheat/`. It runs a tiny compute shader
that holds the RTX 3060 at boost clock (about 45 W, 1965-1970 MHz, P0). On
release the helper is killed, then the real whisper request runs at full
clock with no delay from a queued warm-up request. When the helper is not
installed, the daemon falls back to the earlier whisper ping loop.

## Measured before and after on this PC

Loopback end-to-end test (8 short sentences, 2 trials each, 2.5 s desktop idle
before every take, CLI `voxchat ptt down/up`, fake `wtype`, same vocabulary and
VAD; the real desktop widget poll adds the 17 ms press-to-listening path
already documented in the README):

| Metric | Before (bf591b4) | After (GPU heartbeat) |
| --- | --- | --- |
| Release to text, median | 372.6 ms | **113.7 ms** |
| Release to text, mean | 355.2 ms | 115.8 ms |
| Release to text, range | 262.9-442.8 ms | 107.8-126.7 ms |
| Whisper STT, median | 368 ms | **92 ms** |
| Whisper STT, range | 258-438 ms | 85-103 ms |
| Press to listening (harness) | 1.2 ms | 1.4 ms |
| Word errors (70 words) | 2 (2.9%) | **2 (2.9%)** |

The two errors are the same low-level formatting ones as before
(`PipeWire` -> "pipe wire", `Cargo Check` -> "CargoCheck"); all names (VoxChat,
Omarchy, Freebuff, Hyprland, BuffDeck, ProjMap) came out right.

Hardware / behaviour notes:

- Startup still sends one warm-up clip to compile the Vulkan pipeline.
- `voxchat-gpuheat` runs only while recording; idle power stays at the
  previous level. A 2-3 s hold adds roughly 50-100 J.
- Voice output (Kokoro `af_heart`), clipboard, push-to-talk and wake paths
  were not changed.
- If `voxchat-gpuheat` is missing, the fallback ping loop still improves
  median latency (~171 ms release-to-text in the same test) without hurting
  accuracy.
