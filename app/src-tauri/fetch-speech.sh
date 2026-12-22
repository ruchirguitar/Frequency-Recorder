#!/usr/bin/env bash
# Gets sherpa-onnx's program and ONNX Runtime for the Gujarati model into
# speech-bin/. Run from anywhere in Git Bash or MSYS2.
set -euo pipefail
cd "$(dirname "$0")/speech-bin"
name=sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts
sha=156c0bc9d11c2e487988af145b1884e52b407930e4fbe5f0ff16fb65c7a639a8
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl -fL --retry 3 -o "$work/speech.tar.bz2" "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/$name.tar.bz2"
echo "$sha  $work/speech.tar.bz2" | sha256sum -c
tar -xjf "$work/speech.tar.bz2" -C "$work"
cp "$work/$name/bin/sherpa-onnx-offline.exe" "$work/$name/bin/onnxruntime.dll" .
