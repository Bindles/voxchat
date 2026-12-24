#!/usr/bin/env python3
"""Wake-word worker for VoxChat (local, CPU only).

Engine: sherpa-onnx keyword spotting, Zipformer 3.3M English model (BPE).
- Always-on stage: small KWS model on CPU (1 thread) reads 16 kHz mono audio.
- On a wake word hit: Silero VAD (via sherpa-onnx) waits for speech, then ends
  the utterance after ~1 s of silence and sends it to VoxChat. VoxChat then uses
  whisper.cpp on the GPU to transcribe and types the text.

Protocol on stdout (one line each):
  READY <provider>
  WAKE <keyword>
  LISTENING
  UTTERANCE <base64 of s16le mono 16 kHz PCM>
  TIMEOUT

After UTTERANCE the worker waits up to 1 s for a stdin line "CONTINUE".
VoxChat sends it when the utterance was only the wake phrase (for example
"Pineapple.") so the worker keeps listening for the sentence without a second
wake word.

Mic input: parec (PipeWire/Pulse compatibility), raw s16le 16 kHz mono from the
default source or --source name. --wav FILE feeds a 16 kHz mono s16 WAV instead
(tests). Wake phrases: pass --wake-words "pineapple,buffy" (or repeat
--wake-word); default is pineapple and buffy.
"""
import argparse
import base64
import os
import queue
import signal
import subprocess
import sys
import tempfile
import threading
import time
import wave

import numpy as np

SAMPLE_RATE = 16000
CHUNK_SAMPLES = 1600  # 100 ms
VAD_WINDOW = 512

_proc = None
_stdin_q = queue.Queue()


def _stdin_reader():
    try:
        for line in sys.stdin:
            _stdin_q.put(line.strip())
    except Exception:
        pass


def emit(line):
    print(line, flush=True)


def cleanup(*_args):
    global _proc
    if _proc is not None:
        try:
            _proc.terminate()
            _proc.wait(timeout=1)
        except Exception:
            try:
                _proc.kill()
            except Exception:
                pass
        _proc = None
    sys.exit(0)


def default_model_dir():
    home = os.environ.get("HOME", os.path.expanduser("~"))
    return os.path.join(home, ".local", "share", "voxchat", "models", "wake")


def find_kws_dir(model_dir):
    if os.path.isfile(os.path.join(model_dir, "tokens.txt")):
        return model_dir
    for name in sorted(os.listdir(model_dir)):
        d = os.path.join(model_dir, name)
        if name.startswith("sherpa-onnx-kws") and os.path.isfile(os.path.join(d, "tokens.txt")):
            return d
    raise RuntimeError(f"KWS model not found in {model_dir}")


def build_keywords(kws_dir, phrases, out_path):
    import sherpa_onnx

    lines = []
    for raw in phrases:
        phrase = " ".join(str(raw).strip().upper().split())
        if not phrase:
            continue
        toks = sherpa_onnx.text2token(
            [phrase],
            tokens=os.path.join(kws_dir, "tokens.txt"),
            tokens_type="bpe",
            bpe_model=os.path.join(kws_dir, "bpe.model"),
        )
        pieces = toks[0]
        if not pieces:
            raise RuntimeError(f"cannot tokenize wake phrase {phrase!r}")
        lines.append(" ".join(pieces) + " @" + phrase)
    if not lines:
        raise RuntimeError("no wake phrases given")
    with open(out_path, "w") as f:
        f.write("\n".join(lines) + "\n")
    return lines


def load_kws(args, keywords_file):
    import sherpa_onnx

    kws_dir = find_kws_dir(args.model_dir)
    enc = os.path.join(kws_dir, "encoder-epoch-12-avg-2-chunk-16-left-64.onnx")
    dec = os.path.join(kws_dir, "decoder-epoch-12-avg-2-chunk-16-left-64.onnx")
    joi = os.path.join(kws_dir, "joiner-epoch-12-avg-2-chunk-16-left-64.onnx")
    return sherpa_onnx.KeywordSpotter(
        tokens=os.path.join(kws_dir, "tokens.txt"),
        encoder=enc,
        decoder=dec,
        joiner=joi,
        keywords_file=keywords_file,
        num_threads=1,
        sample_rate=SAMPLE_RATE,
        feature_dim=80,
        max_active_paths=4,
        keywords_score=args.keywords_score,
        keywords_threshold=args.keywords_threshold,
        num_trailing_blanks=1,
        provider="cpu",
    )


def make_vad(args):
    import sherpa_onnx

    silero = sherpa_onnx.SileroVadModelConfig(
        model=args.vad_model,
        threshold=0.5,
        min_silence_duration=args.silence_ms / 1000.0,
        min_speech_duration=0.25,
        window_size=VAD_WINDOW,
        max_speech_duration=20.0,
    )
    cfg = sherpa_onnx.VadModelConfig(
        silero_vad=silero, sample_rate=SAMPLE_RATE, num_threads=1, provider="cpu"
    )
    return sherpa_onnx.VoiceActivityDetector(cfg, buffer_size_in_seconds=30)


# parec (Pulse/PipeWire compatibility) is used instead of pw-record: pw-record
# can capture garbled audio from PipeWire monitor sources (virtual mics).
def start_recorder(source):
    cmd = [
        "parec",
        "--raw",
        "--rate=" + str(SAMPLE_RATE),
        "--channels=1",
        "--format=s16le",
    ]
    if source:
        cmd += ["--device", source]
    return subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0)


def pcm_chunks_from_proc(proc):
    buf = b""
    need = CHUNK_SAMPLES * 2
    while True:
        data = proc.stdout.read(4096)
        if not data:
            break
        buf += data
        while len(buf) >= need:
            raw = buf[:need]
            buf = buf[need:]
            yield np.frombuffer(raw, dtype=np.int16).astype(np.float32) / 32768.0


def pcm_chunks_from_wav(path):
    with wave.open(path, "rb") as w:
        if (
            w.getnchannels() != 1
            or w.getsampwidth() != 2
            or w.getframerate() != SAMPLE_RATE
        ):
            raise RuntimeError(
                f"--wav needs 16 kHz mono s16 WAV, got {w.getframerate()} Hz, "
                f"{w.getnchannels()} ch, {w.getsampwidth()*8} bit"
            )
        data = w.readframes(w.getnframes())
    samples = np.frombuffer(data, dtype=np.int16).astype(np.float32) / 32768.0
    # Simulate a live mic after the file: 2.5 s of silence so VAD can finish.
    samples = np.concatenate([samples, np.zeros(int(2.5 * SAMPLE_RATE), dtype=np.float32)])
    for i in range(0, len(samples), CHUNK_SAMPLES):
        yield samples[i : i + CHUNK_SAMPLES]


def main():
    ap = argparse.ArgumentParser(description="VoxChat wake-word worker (sherpa-onnx KWS + Silero VAD)")
    ap.add_argument("--model-dir", default=default_model_dir())
    ap.add_argument("--vad-model", default=None)
    ap.add_argument(
        "--wake-word",
        action="append",
        default=[],
        help="wake phrase (repeatable; commas also split phrases)",
    )
    ap.add_argument(
        "--wake-words",
        default="",
        help="comma-separated wake phrases (default: pineapple,buffy)",
    )
    ap.add_argument("--source", default="")
    ap.add_argument("--silence-ms", type=int, default=1000)
    ap.add_argument("--keywords-score", type=float, default=1.0)
    ap.add_argument("--keywords-threshold", type=float, default=0.25)
    ap.add_argument("--no-speech-timeout", type=float, default=5.0)
    ap.add_argument("--wav", default=None, help="test mode: feed a 16 kHz WAV file")
    ap.add_argument("--keep-keywords", action="store_true")
    args = ap.parse_args()

    if not args.vad_model:
        args.vad_model = os.path.join(args.model_dir, "silero_vad.onnx")

    signal.signal(signal.SIGTERM, cleanup)
    signal.signal(signal.SIGINT, cleanup)
    threading.Thread(target=_stdin_reader, daemon=True).start()

    phrases = []
    for raw in [args.wake_words, *args.wake_word]:
        for p in str(raw).split(","):
            p = p.strip()
            if p and p not in phrases:
                phrases.append(p)
    if not phrases:
        phrases = ["pineapple", "buffy"]
    args.phrases = phrases

    kws_dir = find_kws_dir(args.model_dir)
    kw_file = tempfile.NamedTemporaryFile(
        prefix="voxchat-kws-", suffix=".txt", delete=False
    ).name
    try:
        build_keywords(kws_dir, phrases, kw_file)
        kws = load_kws(args, kw_file)
        vad = make_vad(args)
    except Exception as e:
        emit(f"ERROR {e}")
        return 1

    stream = kws.create_stream()
    state = "waiting"
    speech_started = False
    listen_t0 = 0.0
    listen_last_speech = 0.0
    listen_buf = np.zeros(0, dtype=np.float32)
    # Rolling audio from while waiting: when the keyword fires, keep ~1.5 s
    # before it so the command right after the wake word is not clipped. The
    # daemon strips everything before the wake phrase from the transcript.
    preroll_max = int(1.5 * SAMPLE_RATE)
    preroll = []
    preroll_len = 0

    emit("READY cpu")

    global _proc
    try:
        if args.wav:
            chunks = pcm_chunks_from_wav(args.wav)
        else:
            _proc = start_recorder(args.source)
            chunks = pcm_chunks_from_proc(_proc)

        just_woke = False
        for chunk in chunks:
            if len(chunk) == 0:
                continue

            if state == "waiting":
                stream.accept_waveform(SAMPLE_RATE, chunk)
                hit = ""
                while kws.is_ready(stream):
                    kws.decode_stream(stream)
                    r = kws.get_result(stream)
                    if r:
                        hit = r
                        break
                if hit:
                    kws.reset_stream(stream)
                    state = "listening"
                    speech_started = False
                    listen_t0 = time.time()
                    listen_last_speech = listen_t0
                    preroll.append(chunk)
                    listen_buf = np.concatenate(preroll)
                    if len(listen_buf) > preroll_max:
                        listen_buf = listen_buf[-preroll_max:]
                    preroll = []
                    preroll_len = 0
                    vad.reset()
                    just_woke = True
                    emit(f"WAKE {hit}")
                    emit("LISTENING")
                else:
                    preroll.append(chunk)
                    preroll_len += len(chunk)
                    while preroll_len > preroll_max and preroll:
                        preroll_len -= len(preroll[0])
                        preroll.pop(0)
                    continue

            # Listening: feed every sample to Silero VAD in 512-sample windows.
            # On the wake chunk, listen_buf already holds the pre-roll + chunk.
            if just_woke:
                just_woke = False
            else:
                listen_buf = np.concatenate([listen_buf, chunk])
            while state == "listening":
                if len(listen_buf) < VAD_WINDOW:
                    break
                win = listen_buf[:VAD_WINDOW]
                listen_buf = listen_buf[VAD_WINDOW:]
                vad.accept_waveform(win)
                now = time.time()
                if vad.is_speech_detected():
                    speech_started = True
                    listen_last_speech = now
                if not vad.empty():
                    seg = vad.front
                    samples = np.asarray(seg.samples, dtype=np.float32)
                    vad.pop()
                    pcm = (np.clip(samples, -1.0, 1.0) * 32767.0).astype(np.int16)
                    emit("UTTERANCE " + base64.b64encode(pcm.tobytes()).decode("ascii"))
                    vad.reset()
                    # Wait briefly for VoxChat: if the text was only the wake
                    # phrase, it sends CONTINUE and we keep listening for the
                    # sentence without needing the wake word again.
                    cont = False
                    while not _stdin_q.empty():
                        try:
                            _stdin_q.get_nowait()
                        except queue.Empty:
                            break
                    deadline = time.time() + 1.0
                    while True:
                        left = deadline - time.time()
                        if left <= 0:
                            break
                        try:
                            cmd = _stdin_q.get(timeout=left)
                        except queue.Empty:
                            break
                        if cmd.upper() == "CONTINUE":
                            cont = True
                            break
                    if cont:
                        speech_started = False
                        listen_t0 = time.time()
                        listen_last_speech = listen_t0
                        state = "listening"
                        break
                    kws.reset_stream(stream)
                    state = "waiting"
                    speech_started = False
                    preroll = []
                    preroll_len = 0
                    break

            if state == "listening":
                now = time.time()
                if not speech_started and now - listen_t0 > args.no_speech_timeout:
                    emit("TIMEOUT")
                    vad.reset()
                    kws.reset_stream(stream)
                    state = "waiting"
    finally:
        cleanup()


if __name__ == "__main__":
    sys.exit(main())
