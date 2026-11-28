#!/bin/sh
# clearaudio launcher: premium-audio relay used by the app for enhanced-delivery tracks.
# First run creates a Python 3.12 venv in .venv (via uv) and installs deps.
set -e
cd "$(dirname "$0")"

PY=".venv/bin/python"
if [ ! -x "$PY" ]; then
  echo "clearaudio: preparing environment…"
  uv venv .venv --python 3.12
  .venv/bin/python -m ensurepip 2>/dev/null || true
  .venv/bin/python -m pip install --quiet pywidevine requests pycryptodome
fi

if [ ! -f pywv/profile.bin ]; then
  echo "clearaudio: missing pywv/profile.bin (see README)" >&2
  exit 1
fi

command -v ffmpeg >/dev/null || { echo "clearaudio: ffmpeg not found on PATH" >&2; exit 1; }

exec "$PY" clearaudio.py
