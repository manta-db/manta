#!/usr/bin/env python3
"""Build a multi-resolution Windows .ico file directly from PNG icons (stdlib only)."""

import struct
import sys
from pathlib import Path


def png_dimensions(data: bytes) -> tuple[int, int]:
    if data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        raise ValueError("input is not a valid PNG file")
    return struct.unpack(">II", data[16:24])


def main() -> None:
    if len(sys.argv) < 3:
        raise SystemExit("usage: make_ico.py <output.ico> <png1> [png2 ...]")

    out_path = Path(sys.argv[1])
    images: list[tuple[int, int, bytes]] = []
    for arg in sys.argv[2:]:
        data = Path(arg).read_bytes()
        w, h = png_dimensions(data)
        if w > 256 or h > 256:
            raise ValueError(f"{arg}: ICO entries must be <= 256x256 (got {w}x{h})")
        images.append((w, h, data))

    out_path.parent.mkdir(parents=True, exist_ok=True)
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries = bytearray()
    payload = bytearray()
    for w, h, data in images:
        entries.extend(
            struct.pack(
                "<BBBBHHII",
                0 if w == 256 else w,
                0 if h == 256 else h,
                0,
                0,
                1,
                32,
                len(data),
                offset,
            )
        )
        payload.extend(data)
        offset += len(data)

    out_path.write_bytes(header + entries + payload)


if __name__ == "__main__":
    main()
