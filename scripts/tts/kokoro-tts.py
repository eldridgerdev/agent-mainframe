#!/usr/bin/env python3
"""Kokoro text-to-speech for AMF Remote's read-aloud.

Service (what AMF uses; keeps the model loaded, so a sentence takes about as
long to make as to say):

    kokoro-tts.py --serve [--port 8880]       # then, in config.json:
                                              # "remote_tts_url": "http://127.0.0.1:8880"

  GET  /voices  ->  ["af_heart", ...]
  POST /speak   {"text": "...", "voice": "af_heart", "speed": 1.0}  ->  audio/wav

One-shot, for trying a voice: text on stdin, a 16-bit mono WAV on stdout.

    echo "Hello from AMF" | kokoro-tts.py --voice af_bella > hello.wav

The service listens on localhost only. Setup: scripts/tts/setup-kokoro.sh.
Model files are read from $AMF_KOKORO_DIR (default ~/.local/share/amf/kokoro).
"""
import argparse
import io
import json
import os
import sys
import threading
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

DEFAULT_VOICE = "af_heart"
MAX_TEXT = 2000


def model_dir() -> Path:
    return Path(os.environ.get("AMF_KOKORO_DIR") or Path.home() / ".local/share/amf/kokoro")


def load():
    root = model_dir()
    # The full-precision model is the faster one on CPUs without int8
    # acceleration (most laptops and desktops), so prefer it when present.
    model = next((p for p in (root / "kokoro-v1.0.onnx", root / "kokoro-v1.0.int8.onnx") if p.exists()), None)
    voices = root / "voices-v1.0.bin"
    if model is None or not voices.exists():
        sys.exit(f"Kokoro model files not found in {root}; run scripts/tts/setup-kokoro.sh")
    from kokoro_onnx import Kokoro

    return Kokoro(str(model), str(voices))


def synthesize(kokoro, text: str, voice: str, speed: float) -> bytes:
    import numpy as np

    if voice not in kokoro.get_voices():
        raise ValueError(f"unknown voice {voice!r}")
    speed = max(0.5, min(2.0, speed))
    lang = "en-gb" if voice[:2] in ("bf", "bm") else "en-us"
    samples, rate = kokoro.create(text, voice=voice, speed=speed, lang=lang)
    pcm = (np.clip(samples, -1.0, 1.0) * 32767).astype("<i2")
    out = io.BytesIO()
    with wave.open(out, "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(rate)
        wav.writeframes(pcm.tobytes())
    return out.getvalue()


def exit_when_stdin_closes() -> None:
    """Exit when whoever started us goes away (AMF holds our stdin open), so
    a crashed parent can't leave the service running."""

    def watch() -> None:
        try:
            while sys.stdin.buffer.read(4096):
                pass
        finally:
            os._exit(0)

    threading.Thread(target=watch, daemon=True).start()


def serve(host: str, port: int, watch_stdin: bool = False) -> None:
    if watch_stdin:
        exit_when_stdin_closes()
    kokoro = load()
    voices = sorted(kokoro.get_voices())
    lock = threading.Lock()  # one synthesis at a time; the CPU is the limit
    with lock:
        synthesize(kokoro, "Ready.", DEFAULT_VOICE, 1.0)  # warm up the first real clip

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):
            print(f"{self.address_string()} {fmt % args}", file=sys.stderr)

        def reply(self, status: int, body: bytes, content_type: str) -> None:
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def fail(self, status: int, message: str) -> None:
            self.reply(status, json.dumps({"error": message}).encode(), "application/json")

        def do_GET(self):
            if self.path == "/voices":
                self.reply(200, json.dumps(voices).encode(), "application/json")
            else:
                self.fail(404, "not found")

        def do_POST(self):
            if self.path != "/speak":
                return self.fail(404, "not found")
            try:
                length = int(self.headers.get("Content-Length") or 0)
                request = json.loads(self.rfile.read(min(length, 64 * 1024)))
                text = str(request.get("text") or "").strip()
                voice = str(request.get("voice") or DEFAULT_VOICE)
                speed = float(request.get("speed") or 1.0)
            except (ValueError, TypeError, AttributeError):
                return self.fail(400, "expected JSON {text, voice?, speed?}")
            if not text or len(text) > MAX_TEXT:
                return self.fail(400, "text is empty or too long")
            try:
                with lock:
                    audio = synthesize(kokoro, text, voice, speed)
            except ValueError as error:
                return self.fail(400, str(error))
            except Exception as error:  # a model failure shouldn't kill the service
                return self.fail(500, f"synthesis failed: {error}")
            self.reply(200, audio, "audio/wav")

    server = ThreadingHTTPServer((host, port), Handler)
    print(f"Kokoro speaking on http://{host}:{port} ({len(voices)} voices)", file=sys.stderr)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--serve", action="store_true", help="run the HTTP service")
    parser.add_argument("--host", default="127.0.0.1", help="service address (default: localhost only)")
    parser.add_argument("--port", type=int, default=8880)
    parser.add_argument("--watch-stdin", action="store_true", help="exit when stdin closes (AMF sets this)")
    parser.add_argument("--voice", default=os.environ.get("AMF_TTS_VOICE") or DEFAULT_VOICE)
    parser.add_argument("--speed", type=float, default=float(os.environ.get("AMF_TTS_SPEED") or 1.0))
    parser.add_argument("--list-voices", action="store_true")
    args = parser.parse_args()
    if args.serve:
        serve(args.host, args.port, args.watch_stdin)
        return 0
    kokoro = load()
    if args.list_voices:
        print("\n".join(sorted(kokoro.get_voices())))
        return 0
    text = sys.stdin.read().strip()
    if not text:
        print("no text on stdin", file=sys.stderr)
        return 2
    try:
        sys.stdout.buffer.write(synthesize(kokoro, text, args.voice, args.speed))
    except ValueError as error:
        print(error, file=sys.stderr)
        return 4
    return 0


if __name__ == "__main__":
    sys.exit(main())
