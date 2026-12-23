#!/usr/bin/env python3
"""Packs MuPDF's character maps into assets/cmaps, which src/cmaps.rs reads.

Usage: pack-cmaps.py MUPDF/source/pdf/cmaps/*.h > assets/cmaps

The maps are lists of ranges that mostly continue each other, so only the
differences are kept, one column after the other. Only needed again when
MuPDF changes its maps.
"""
import re
import sys
import zlib


def number(n):
    """7 bits per byte, the lowest first; the sign is in the first bit."""
    n = -2 * n - 1 if n < 0 else 2 * n
    out = bytearray()
    while n > 127:
        out.append(n & 127 | 128)
        n >>= 7
    out.append(n)
    return bytes(out)


def rows(text, kind):
    found = re.search(r"%s \w+\[\] = \{(.*?)\n\};" % kind, text, re.S)
    lines = found[1].replace("{", "").replace("}", "").split() if found else []
    return [[int(n, 0) for n in line.split(",") if n] for line in lines]


for path in sys.argv[1:]:
    text = open(path).read()
    name, parent = re.search(r'"(.*?)",\s*/\* usecmap \*/ "(.*?)"', text).groups()
    wmode = int(re.search(r"/\* wmode \*/ (\d)", text)[1])
    spaces = re.findall(r"\{ (\d), (0x\w+), (0x\w+) \}", text)

    out = [wmode, len(spaces)] + [int(n, 0) for space in spaces for n in space]
    for kind in "pdf_range", "pdf_xrange":
        lows, sizes, outs = [], [], []
        after = to = 0
        for low, high, start in rows(text, kind):
            lows.append(low - after)
            sizes.append(high - low)
            outs.append(start - to)
            after, to = high + 1, start + high - low + 1
        out += [len(lows)] + lows + sizes + outs
    singles = rows(text, "pdf_mrange")
    table = [n for row in rows(text, "int") for n in row]
    for column in zip(*singles) if singles else ([], []):
        out += [len(column)] + [n - before for n, before in zip(column, (0, *column))]
    out += [len(table)] + table

    data = b"".join(map(number, out))
    squeeze = zlib.compressobj(9, zlib.DEFLATED, -15, 9)
    packed = squeeze.compress(data) + squeeze.flush()
    names = f"{name}\0{parent}\0".encode()
    sys.stdout.buffer.write(names + len(data).to_bytes(4, "little"))
    sys.stdout.buffer.write(len(packed).to_bytes(4, "little") + packed)
