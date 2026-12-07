#!/usr/bin/env python3
"""Makes the pixels outside the icon's rounded body transparent.

Rune's --snap fills the whole window, so the corners come out opaque black. This keeps the
824 pt body (radius 185) of a 1024 pt icon, at any scale, with a one-pixel soft edge.

usage: mask-icon.py IN.png OUT.png
"""
import struct
import sys
import zlib


def read_rgba(path):
    data = open(path, "rb").read()
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
    i, idat, w, h = 8, b"", 0, 0
    while i < len(data):
        n = struct.unpack(">I", data[i : i + 4])[0]
        kind, body = data[i + 4 : i + 8], data[i + 8 : i + 8 + n]
        if kind == b"IHDR":
            w, h, depth, color = struct.unpack(">IIBB", body[:10])
            assert (depth, color) == (8, 6), "want 8-bit RGBA"
        elif kind == b"IDAT":
            idat += body
        i += 12 + n
    raw, stride, rows, prev = zlib.decompress(idat), w * 4, [], bytearray(w * 4)
    for y in range(h):
        f, line = raw[y * (stride + 1)], bytearray(raw[y * (stride + 1) + 1 : (y + 1) * (stride + 1)])
        for x in range(stride):
            a = line[x - 4] if x >= 4 else 0
            b, c = prev[x], prev[x - 4] if x >= 4 else 0
            if f == 1:
                line[x] = (line[x] + a) & 255
            elif f == 2:
                line[x] = (line[x] + b) & 255
            elif f == 3:
                line[x] = (line[x] + (a + b) // 2) & 255
            elif f == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[x] = (line[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(line)
        prev = line
    return w, h, rows


def write_rgba(path, w, h, rows):
    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    raw = b"".join(b"\x00" + bytes(r) for r in rows)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    open(path, "wb").write(png)


def coverage(x, y, s):
    """How much of pixel (x, y) lies inside the rounded body, 0 to 1, at scale s."""
    lo, hi, r = 100 * s, 924 * s, 185 * s
    px, py = x + 0.5, y + 0.5
    cx = min(max(px, lo + r), hi - r)
    cy = min(max(py, lo + r), hi - r)
    d = ((px - cx) ** 2 + (py - cy) ** 2) ** 0.5
    return min(max(r + 0.5 - d, 0.0), 1.0)


def main():
    src, out = sys.argv[1], sys.argv[2]
    w, h, rows = read_rgba(src)
    s = w / 1024
    for y in range(h):
        row = rows[y]
        for x in range(w):
            k = coverage(x, y, s)
            if k < 1.0:
                row[x * 4 + 3] = int(row[x * 4 + 3] * k)
    write_rgba(out, w, h, rows)


if __name__ == "__main__":
    main()
