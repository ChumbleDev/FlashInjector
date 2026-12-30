"""Writes test/script.swf, for checking that a movie and its page can talk.

The movie calls pageHello() on the page, reports the answer to pageGot(), and
offers fromPage() for the page to call. No ActionScript compiler is needed.
"""

import struct
from pathlib import Path


def action(code, body=b""):
    return bytes([code]) + (struct.pack("<H", len(body)) + body if code >= 0x80 else b"")


def text(value):
    return action(0x96, b"\0" + value.encode() + b"\0")


def number(value):
    return action(0x96, b"\x07" + struct.pack("<i", value))


NULL = action(0x96, b"\x02")
GET_VARIABLE, GET_MEMBER, CALL_METHOD = action(0x1C), action(0x4E), action(0x52)
ADD, POP = action(0x47), action(0x17)


def external(method, *args):
    """flash.external.ExternalInterface.method(*args), leaving the result."""
    code = b"".join(reversed(args)) + number(len(args))
    code += text("flash") + GET_VARIABLE + text("external") + GET_MEMBER
    code += text("ExternalInterface") + GET_MEMBER
    return code + text(method) + CALL_METHOD


def variable(name):
    return text(name) + GET_VARIABLE


def function(params, body):
    """An anonymous function value."""
    header = b"\0" + struct.pack("<H", len(params))
    header += b"".join(p.encode() + b"\0" for p in params)
    return action(0x9B, header + struct.pack("<H", len(body))) + body


callback = external("call", text("pageGot"), text("echo: ") + variable("message") + ADD) + POP
program = external("addCallback", text("fromPage"), NULL, function(["message"], callback)) + POP
answer = external("call", text("pageHello"), text("from flash"))
program += external("call", text("pageGot"), text("reply: ") + answer + ADD) + POP
program += b"\0"


def tag(code, body):
    return struct.pack("<HI", code << 6 | 0x3F, len(body)) + body


# 400x300 pixel stage, 12 fps, one frame. The stage is a RECT in twips:
# a 5-bit field width, then four signed fields, padded to a whole byte.
bits = format(16, "05b") + "".join(format(v, "016b") for v in (0, 8000, 0, 6000))
bits += "0" * (-len(bits) % 8)
stage = bytes(int(bits[i:i + 8], 2) for i in range(0, len(bits), 8))
body = stage + struct.pack("<HH", 12 << 8, 1)
body += tag(69, bytes(4)) + tag(9, b"\x20\x60\x20") + tag(12, program) + tag(1, b"") + tag(0, b"")
data = b"FWS\x08" + struct.pack("<I", len(body) + 8) + body
Path(__file__).with_name("script.swf").write_bytes(data)
