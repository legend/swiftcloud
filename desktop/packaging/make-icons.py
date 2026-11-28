#!/usr/bin/env python3
"""Renders the app icon (linux/swiftcloud.svg, the flat rendition of Config/AppIcon.icon)
into the two icon containers the other platforms need, so no Mac or Windows tool is required:

  macos/SwiftCloud.icns   Info.plist's CFBundleIconFile (PNG entries, 16 pt to 512 pt @2x)
  windows/swiftcloud.ico  the installer's shortcuts and uninstall entry (PNG entries, 16-256 px)

    python3 desktop/packaging/make-icons.py        # needs rsvg-convert (librsvg2-bin)

The outputs are committed; rerun this only when the SVG changes. `--check` reads the committed
files back and fails if a container is malformed or an entry isn't the size it claims.
"""
import struct
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SVG = HERE / "linux" / "swiftcloud.svg"
ICNS = HERE / "macos" / "SwiftCloud.icns"
ICO = HERE / "windows" / "swiftcloud.ico"

# (icns type, pixel size): the PNG-carrying types of the format.
ICNS_TYPES = [
    (b"icp4", 16), (b"icp5", 32), (b"icp6", 64), (b"ic07", 128), (b"ic08", 256), (b"ic09", 512),
    (b"ic10", 1024), (b"ic11", 32), (b"ic12", 64), (b"ic13", 256), (b"ic14", 512),
]
ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]


def render(px):
    return subprocess.run(
        ["rsvg-convert", "-w", str(px), "-h", str(px), str(SVG)], check=True, capture_output=True
    ).stdout


def build_icns(png):
    body = b""
    for kind, px in ICNS_TYPES:
        data = png[px]
        body += kind + struct.pack(">I", 8 + len(data)) + data
    return b"icns" + struct.pack(">I", 8 + len(body)) + body


def build_ico(png):
    head = struct.pack("<HHH", 0, 1, len(ICO_SIZES))
    entries, blobs, offset = b"", b"", 6 + 16 * len(ICO_SIZES)
    for px in ICO_SIZES:
        data = png[px]
        entries += struct.pack("<BBBBHHII", px % 256, px % 256, 0, 0, 1, 32, len(data), offset)
        blobs += data
        offset += len(data)
    return head + entries + blobs


def png_size(data):
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
    return struct.unpack(">II", data[16:24])


def check():
    raw = ICNS.read_bytes()
    assert raw[:4] == b"icns" and struct.unpack(">I", raw[4:8])[0] == len(raw), "icns header"
    seen, pos = [], 8
    while pos < len(raw):
        kind, size = raw[pos : pos + 4], struct.unpack(">I", raw[pos + 4 : pos + 8])[0]
        assert size > 8 and pos + size <= len(raw), "icns entry"
        w, h = png_size(raw[pos + 8 : pos + size])
        seen.append((kind, w))
        assert w == h, kind
        pos += size
    assert seen == ICNS_TYPES, seen
    raw = ICO.read_bytes()
    reserved, kind, count = struct.unpack("<HHH", raw[:6])
    assert (reserved, kind, count) == (0, 1, len(ICO_SIZES)), "ico header"
    for i, px in enumerate(ICO_SIZES):
        w, h, _, _, planes, bits, size, offset = struct.unpack("<BBBBHHII", raw[6 + 16 * i : 22 + 16 * i])
        assert (w or 256, h or 256) == (px, px) and planes == 1 and bits == 32, "ico entry"
        assert png_size(raw[offset : offset + size]) == (px, px), "ico png"
    print("icons ok:", ICNS.name, f"({len(ICNS_TYPES)} entries),", ICO.name, f"({len(ICO_SIZES)} sizes)")


def main():
    if "--check" in sys.argv:
        check()
        return
    png = {px: render(px) for px in sorted({p for _, p in ICNS_TYPES} | set(ICO_SIZES))}
    ICNS.write_bytes(build_icns(png))
    ICO.write_bytes(build_ico(png))
    check()


if __name__ == "__main__":
    main()
