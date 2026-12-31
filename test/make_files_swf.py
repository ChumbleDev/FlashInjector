"""Writes test/files.swf, for checking that a movie can load a file next to it.

Open it from disk: it loads input.swf from its own folder, so a grey box with a
text field appears. A blank stage means the file could not be loaded.
"""

import struct
from pathlib import Path


def action(code, body):
    return bytes([code]) + struct.pack("<H", len(body)) + body


def tag(code, body):
    return struct.pack("<HI", code << 6 | 0x3F, len(body)) + body


# loadMovieNum("input.swf", 1)
load = action(0x83, b"input.swf\0_level1\0") + b"\0"

# 400x300 pixel stage, 12 fps, one frame. The stage is a RECT in twips.
bits = format(16, "05b") + "".join(format(v, "016b") for v in (0, 8000, 0, 6000))
bits += "0" * (-len(bits) % 8)
stage = bytes(int(bits[i:i + 8], 2) for i in range(0, len(bits), 8))
body = stage + struct.pack("<HH", 12 << 8, 1)
body += tag(69, bytes(4)) + tag(9, b"\xff\xff\xff") + tag(12, load) + tag(1, b"") + tag(0, b"")
out = b"FWS\x08" + struct.pack("<I", len(body) + 8) + body
Path(__file__).with_name("files.swf").write_bytes(out)
