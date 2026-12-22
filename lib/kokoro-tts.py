#!/usr/bin/env python3
"""Kokoro-82M TTS worker for VoxChat (local, offline).

Two modes:
  kokoro-tts.py --serve
      Persistent worker. Reads one JSON job per stdin line:
        {"text": "...", "voice": "af_heart", "speed": 1.0, "out": "/tmp/x.wav"}
      Writes one JSON result per stdout line:
        {"ok": true, "ms": 180, "secs": 1.6}  or  {"ok": false, "error": "..."}
      Prints {"ready": true, "provider": "CUDAExecutionProvider"} once at start.

  kokoro-tts.py --once TEXT --out FILE.wav [--voice af_heart] [--speed 1.0]
      One-shot render (used by the sample script and tests).

The model files live in ~/.local/share/voxchat/models/kokoro:
  kokoro-v1.0.onnx, voices-v1.0.bin

GPU: uses ONNX Runtime CUDA when onnxruntime-gpu and the NVIDIA wheel libs are
in LD_LIBRARY_PATH (install.sh sets the layout; src/tts.rs sets the env).
Otherwise it falls back to CPU. Both paths stay fully local.
"""
import argparse
import json
import os
import sys
import time
import wave

import numpy as np


def _resolve_providers():
    import onnxruntime as rt

    available = rt.get_available_providers()
    if os.environ.get("VOXCHAT_KOKORO_CPU") == "1":
        return ["CPUExecutionProvider"]
    if "CUDAExecutionProvider" in available:
        return ["CUDAExecutionProvider", "CPUExecutionProvider"]
    return ["CPUExecutionProvider"]


def load_kokoro(model_path, voices_path):
    # kokoro-onnx picks providers in its own session module; point it at ours
    # so we get CUDA without the missing TensorRT plugin warning.
    import kokoro_onnx.session as ks

    ks.resolve_providers = _resolve_providers
    from kokoro_onnx import Kokoro

    try:
        kokoro = Kokoro(model_path, voices_path)
        used = kokoro.sess.get_providers()
    except Exception:
        if os.environ.get("VOXCHAT_KOKORO_CPU") == "1":
            raise
        # CUDA provider present but libs broken/missing: retry on CPU.
        os.environ["VOXCHAT_KOKORO_CPU"] = "1"
        kokoro = Kokoro(model_path, voices_path)
        used = kokoro.sess.get_providers()
    if used:
        provider = used[0]
    return kokoro, provider


def default_model_dir():
    home = os.environ.get("HOME", os.path.expanduser("~"))
    return os.path.join(home, ".local", "share", "voxchat", "models", "kokoro")


def write_wav(path, samples, sr):
    pcm = (np.clip(samples, -1.0, 1.0) * 32767.0).astype(np.int16)
    tmp = f"{path}.tmp"
    with wave.open(tmp, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(sr)
        w.writeframes(pcm.tobytes())
    os.replace(tmp, path)


def synthesize(kokoro, text, voice, speed, lang, out):
    t0 = time.time()
    samples, sr = kokoro.create(text, voice=voice, speed=float(speed), lang=lang)
    write_wav(out, samples, sr)
    ms = int((time.time() - t0) * 1000)
    return {"ok": True, "ms": ms, "secs": round(len(samples) / float(sr), 2), "sr": sr}


def serve(model, voices, lang):
    try:
        kokoro, provider = load_kokoro(model, voices)
    except Exception as e:  # report to VoxChat instead of dying silently
        print(json.dumps({"ok": False, "error": f"load failed: {e}"}), flush=True)
        return 1
    print(json.dumps({"ready": True, "provider": provider}), flush=True)
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
            if req.get("cmd") == "quit":
                break
            res = synthesize(
                kokoro,
                req.get("text", ""),
                req.get("voice", "af_heart"),
                req.get("speed", 1.0),
                req.get("lang", lang),
                req["out"],
            )
        except Exception as e:
            res = {"ok": False, "error": str(e)}
        print(json.dumps(res), flush=True)
    return 0


def main():
    ap = argparse.ArgumentParser(description="Kokoro-82M TTS worker for VoxChat")
    ap.add_argument("--model", default=os.path.join(default_model_dir(), "kokoro-v1.0.onnx"))
    ap.add_argument("--voices", default=os.path.join(default_model_dir(), "voices-v1.0.bin"))
    ap.add_argument("--lang", default="en-us")
    ap.add_argument("--serve", action="store_true")
    ap.add_argument("--once", metavar="TEXT")
    ap.add_argument("--out", metavar="FILE.wav")
    ap.add_argument("--voice", default="af_heart")
    ap.add_argument("--speed", type=float, default=1.0)
    ap.add_argument("--list-voices", action="store_true")
    args = ap.parse_args()

    if args.list_voices:
        v = np.load(args.voices)
        for name in sorted(v.files):
            print(name)
        return 0
    if args.serve:
        sys.exit(serve(args.model, args.voices, args.lang))
    if args.once:
        if not args.out:
            ap.error("--once needs --out FILE.wav")
        try:
            kokoro, _ = load_kokoro(args.model, args.voices)
            res = synthesize(kokoro, args.once, args.voice, args.speed, args.lang, args.out)
        except Exception as e:
            print(json.dumps({"ok": False, "error": str(e)}))
            return 1
        print(json.dumps(res))
        return 0
    ap.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())
