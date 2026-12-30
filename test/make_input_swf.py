"""Writes test/input.swf: a button and a text box, for checking input by eye.

The button is grey, blue under the pointer and red while pressed. Typing in
the white box shows the text. No ActionScript compiler is needed.
"""

import struct
from pathlib import Path

TWIPS = 20


class Bits:
    def __init__(self):
        self.bits = ""

    def add(self, value, count):
        self.bits += format(value & ((1 << count) - 1), "0%db" % count) if count else ""

    def data(self):
        padded = self.bits + "0" * (-len(self.bits) % 8)
        return bytes(int(padded[i:i + 8], 2) for i in range(0, len(padded), 8))


def rect(x1, x2, y1, y2):
    bits = Bits()
    bits.add(16, 5)
    for value in (x1, x2, y1, y2):
        bits.add(value * TWIPS, 16)
    return bits.data()


def tag(code, body):
    return struct.pack("<HI", code << 6 | 0x3F, len(body)) + body


def box(shape_id, width, height, colour):
    """DefineShape: a filled rectangle."""
    bits = Bits()
    bits.add(1, 4)  # fill index bits
    bits.add(0, 4)  # line index bits
    # Move to the origin and select fill 1.
    bits.add(0b000101, 6)
    bits.add(1, 5)
    bits.add(0, 1)
    bits.add(0, 1)
    bits.add(1, 1)
    for vertical, delta in ((0, width), (1, height), (0, -width), (1, -height)):
        bits.add(0b11, 2)  # straight edge
        bits.add(14, 4)    # 16-bit deltas
        bits.add(0, 1)     # not a general line
        bits.add(vertical, 1)
        bits.add(delta * TWIPS, 16)
    bits.add(0, 6)  # end of shape
    fills = bytes([1, 0x00, *colour, 0])
    return tag(2, struct.pack("<H", shape_id) + rect(0, width, 0, height) + fills + bits.data())


def place(character, depth, x, y):
    """PlaceObject2 with a translation."""
    matrix = Bits()
    matrix.add(0, 2)  # no scale, no rotation
    matrix.add(16, 5)
    matrix.add(x * TWIPS, 16)
    matrix.add(y * TWIPS, 16)
    return tag(26, struct.pack("<BHH", 0x06, depth, character) + matrix.data())


def button(button_id, up, over, down):
    """DefineButton2. State flags: hit 8, down 4, over 2, up 1."""
    records = b""
    for flags, shape in ((0x01, up), (0x02, over), (0x0C, down)):
        records += struct.pack("<BHHBB", flags, shape, 1, 0, 0)
    return tag(34, struct.pack("<HBH", button_id, 0, 0) + records + b"\0")


def text_box(text_id, width, height):
    """DefineEditText using the system's default font, with a border."""
    flags = struct.pack(">H", 0b1000_0000_0000_1000)
    body = struct.pack("<H", text_id) + rect(0, width, 0, height) + flags
    return tag(37, body + b"\0" + b"Type here: \0")


tags = b"".join([
    tag(9, bytes([0xF0, 0xF0, 0xF0])),
    box(1, 200, 100, (0x80, 0x80, 0x80)),
    box(2, 200, 100, (0x20, 0x60, 0xE0)),
    box(3, 200, 100, (0xD0, 0x30, 0x30)),
    button(4, 1, 2, 3),
    text_box(5, 360, 30),
    place(4, 1, 20, 20),
    place(5, 2, 20, 140),
    tag(1, b""),
    tag(0, b""),
])
body = rect(0, 400, 0, 200) + struct.pack("<HH", 12 << 8, 1) + tags
swf = b"FWS\x06" + struct.pack("<I", 8 + len(body)) + body
Path(__file__).with_name("input.swf").write_bytes(swf)
