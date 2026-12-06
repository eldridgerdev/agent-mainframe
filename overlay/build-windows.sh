#!/usr/bin/env bash
# Builds AMF Overlay for Windows from Linux or WSL and collects what it needs
# to run into one folder:
#
#   overlay/build-windows.sh [output-dir]      (default: overlay/dist)
#
# Needs the Rust target and MinGW:
#   rustup target add x86_64-pc-windows-gnu
#   sudo apt install mingw-w64
#
# With the GNU toolchain WebView2's loader can't be linked in statically, so
# Microsoft's redistributable WebView2Loader.dll (shipped inside the
# webview2-com-sys crate) is copied next to the exe. Keep the two together.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
target=x86_64-pc-windows-gnu
out="${1:-$here/dist}"

cargo build --release --locked --manifest-path "$here/Cargo.toml" --target "$target"

read -r target_dir sys_dir < <(
  cargo metadata --manifest-path "$here/Cargo.toml" --format-version 1 --filter-platform "$target" |
    python3 -c '
import json, os, sys
m = json.load(sys.stdin)
sys_pkg = next(p for p in m["packages"] if p["name"] == "webview2-com-sys")
print(m["target_directory"], os.path.dirname(sys_pkg["manifest_path"]))'
)

mkdir -p "$out"
cp "$target_dir/$target/release/amf-overlay.exe" "$out/"
cp "$sys_dir/x64/WebView2Loader.dll" "$out/"
echo "AMF Overlay is in $out (amf-overlay.exe + WebView2Loader.dll)"
