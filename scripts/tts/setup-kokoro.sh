#!/usr/bin/env bash
# Install Kokoro (a free, local neural text-to-speech model) for AMF Remote's
# read-aloud. Needs python3 with venv. Downloads ~350 MB once into
# $AMF_KOKORO_DIR (default ~/.local/share/amf/kokoro); nothing else on the
# machine changes.
#
#   scripts/tts/setup-kokoro.sh            # full-precision model (fastest on most CPUs)
#   scripts/tts/setup-kokoro.sh --int8     # 4x smaller; faster only on CPUs with int8 acceleration
set -euo pipefail

dir="${AMF_KOKORO_DIR:-$HOME/.local/share/amf/kokoro}"
base="https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0"
model="kokoro-v1.0.onnx"
[ "${1:-}" = "--int8" ] && model="kokoro-v1.0.int8.onnx"

mkdir -p "$dir"
if [ ! -x "$dir/venv/bin/python" ]; then
  python3 -m venv "$dir/venv"
fi
"$dir/venv/bin/pip" install --quiet --upgrade kokoro-onnx
for file in "$model" voices-v1.0.bin; do
  if [ ! -s "$dir/$file" ]; then
    echo "Downloading $file…"
    # A progress bar only when someone is watching; it floods a log otherwise.
    if [ -t 2 ]; then bar=--progress-bar; else bar=--silent; fi
    curl --fail --location --show-error "$bar" --output "$dir/$file.part" "$base/$file"
    mv "$dir/$file.part" "$dir/$file"
  fi
done

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cat <<MSG

Kokoro is installed in $dir.

Start the speech service (leave it running, e.g. in an AMF custom session):
  AMF_KOKORO_DIR="$dir" "$dir/venv/bin/python" "$here/kokoro-tts.py" --serve

Then add to config.json and restart AMF's Remote server:
  "remote_tts_url": "http://127.0.0.1:8880"
MSG
