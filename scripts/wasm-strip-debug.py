"""Drops debug-info and name sections from a WebAssembly module, in place.

Rust's prebuilt standard library carries DWARF for wasm32, which makes a small extension
weigh almost 2 MB. The component-type sections wit-bindgen writes are kept.
Usage: python3 -I scripts/wasm-strip-debug.py file.wasm
"""
import sys

def leb(b, i):
    r = s = 0
    while True:
        x = b[i]
        i += 1
        r |= (x & 0x7F) << s
        s += 7
        if x < 0x80:
            return r, i

path = sys.argv[1]
b = open(path, "rb").read()
out = bytearray(b[:8])
i = 8
while i < len(b):
    start = i
    sid = b[i]
    i += 1
    n, i = leb(b, i)
    end = i + n
    if sid == 0:
        l, j = leb(b, i)
        name = b[j:j + l].decode("utf-8", "replace")
        if name.startswith(".debug") or name == "name":
            i = end
            continue
    out += b[start:end]
    i = end
open(path, "wb").write(bytes(out))
