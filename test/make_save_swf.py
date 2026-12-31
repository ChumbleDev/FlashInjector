"""Writes test/save.swf, for checking that a movie can keep data between runs.

The movie tells the page what it had saved before, saves a count one higher,
and says whether saving worked. No ActionScript compiler is needed.
"""

import struct
from pathlib import Path


def action(code, body=b""):
    return bytes([code]) + (struct.pack("<H", len(body)) + body if code >= 0x80 else b"")


def text(value):
    return action(0x96, b"\0" + value.encode() + b"\0")


def number(value):
    return action(0x96, b"\x07" + struct.pack("<i", value))


GET_VARIABLE, SET_VARIABLE = action(0x1C), action(0x1D)
GET_MEMBER, SET_MEMBER, CALL_METHOD = action(0x4E), action(0x4F), action(0x52)
ADD, INCREMENT, GREATER, POP = action(0x47), action(0x50), action(0x67), action(0x17)


def variable(name):
    return text(name) + GET_VARIABLE


def call(target, method, *args):
    """target.method(*args), leaving the result."""
    return b"".join(reversed(args)) + number(len(args)) + target + text(method) + CALL_METHOD


def tell(message):
    """ExternalInterface.call("pageGot", message)."""
    interface = variable("flash") + text("external") + GET_MEMBER + text("ExternalInterface") + GET_MEMBER
    return call(interface, "call", text("pageGot"), message) + POP


data = variable("store") + text("data") + GET_MEMBER
count = data + text("count") + GET_MEMBER

def build():
    # count = count > 0 ? count + 1 : 1
    set_to = lambda value: data + text("count") + value + SET_MEMBER
    first = set_to(number(1))
    later = set_to(count + INCREMENT)
    jump = lambda code, offset: action(code, struct.pack("<h", offset))
    body = text("store") + call(variable("SharedObject"), "getLocal", text("flashinjector-test")) + SET_VARIABLE
    body += tell(text("saved before: ") + count + ADD)
    skip_first = first + jump(0x99, len(later))
    # ActionIf jumps when the value on the stack is true.
    body += count + number(0) + GREATER + jump(0x9D, len(skip_first)) + skip_first + later
    body += text("result") + call(variable("store"), "flush") + SET_VARIABLE
    body += tell(text("save: ") + variable("result") + ADD)
    return body + b"\0"


def tag(code, body):
    return struct.pack("<HI", code << 6 | 0x3F, len(body)) + body


# 400x300 pixel stage, 12 fps, one frame. The stage is a RECT in twips.
bits = format(16, "05b") + "".join(format(v, "016b") for v in (0, 8000, 0, 6000))
bits += "0" * (-len(bits) % 8)
stage = bytes(int(bits[i:i + 8], 2) for i in range(0, len(bits), 8))
body = stage + struct.pack("<HH", 12 << 8, 1)
body += tag(69, bytes(4)) + tag(9, b"\x20\x60\x20") + tag(12, build()) + tag(1, b"") + tag(0, b"")
out = b"FWS\x08" + struct.pack("<I", len(body) + 8) + body
Path(__file__).with_name("save.swf").write_bytes(out)
