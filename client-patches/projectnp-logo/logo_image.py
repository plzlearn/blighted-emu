#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Turns our logo PNG into the texture the game shows (plain Python, no packages).

The game's UI images are DDS files: a DX10 header with the engine's extra fields, BC3 with sRGB
colour, no mip maps. The logo is cropped to what it draws, centred on a square, scaled down with
premultiplied alpha in linear light, and compressed to BC3.

  logo_image.py <logo.png> <out.dds> [size]   (size: the square's side, a multiple of 4)
"""

import math
import struct
import sys
import zlib

PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
COLOUR_RGBA = 6
COLOUR_RGB = 2
DXGI_BC3_UNORM_SRGB = 78


def read_png(path):
    """(width, height, rows) of an 8-bit RGB or RGBA PNG; rows hold RGBA bytes."""
    data = open(path, "rb").read()
    if not data.startswith(PNG_SIGNATURE):
        sys.exit(f"{path}: not a PNG")
    at, idat, header = len(PNG_SIGNATURE), bytearray(), None
    while at < len(data):
        length, kind = struct.unpack(">I4s", data[at:at + 8])
        chunk = data[at + 8:at + 8 + length]
        at += 12 + length
        if kind == b"IHDR":
            header = struct.unpack(">IIBBBBB", chunk)
        elif kind == b"IDAT":
            idat += chunk
        elif kind == b"IEND":
            break
    width, height, depth, colour, _, _, interlace = header
    if depth != 8 or colour not in (COLOUR_RGB, COLOUR_RGBA) or interlace:
        sys.exit(f"{path}: needs an 8-bit RGB or RGBA PNG without interlacing")
    channels = 4 if colour == COLOUR_RGBA else 3
    stride = width * channels
    raw = zlib.decompress(bytes(idat))
    rows, previous = [], bytearray(stride)
    for y in range(height):
        start = y * (stride + 1)
        kind, line = raw[start], bytearray(raw[start + 1:start + 1 + stride])
        if kind == 1:
            for i in range(channels, stride):
                line[i] = (line[i] + line[i - channels]) & 255
        elif kind == 2:
            for i in range(stride):
                line[i] = (line[i] + previous[i]) & 255
        elif kind == 3:
            for i in range(stride):
                left = line[i - channels] if i >= channels else 0
                line[i] = (line[i] + ((left + previous[i]) >> 1)) & 255
        elif kind == 4:
            for i in range(stride):
                a = line[i - channels] if i >= channels else 0
                b = previous[i]
                c = previous[i - channels] if i >= channels else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pred = a if pa <= pb and pa <= pc else (b if pb <= pc else c)
                line[i] = (line[i] + pred) & 255
        rows.append(line if channels == 4 else _with_alpha(line))
        previous = line
    return width, height, rows


def _with_alpha(line):
    out = bytearray()
    for i in range(0, len(line), 3):
        out += line[i:i + 3] + b"\xff"
    return out


TO_LINEAR = [((c / 255) / 12.92 if c / 255 <= 0.04045 else ((c / 255 + 0.055) / 1.055) ** 2.4)
             for c in range(256)]


def to_srgb(value):
    value = min(max(value, 0.0), 1.0)
    value = value * 12.92 if value <= 0.0031308 else 1.055 * value ** (1 / 2.4) - 0.055
    return int(round(value * 255))


def square_crop(width, height, rows):
    """The smallest square around every visible pixel, centred: (left, top, side)."""
    xs, ys = [], []
    for y, row in enumerate(rows):
        alphas = row[3::4]
        visible = [x for x, a in enumerate(alphas) if a > 0]
        if visible:
            xs += (visible[0], visible[-1])
            ys.append(y)
    if not ys:
        sys.exit("the logo is fully transparent")
    left, right, top, bottom = min(xs), max(xs) + 1, ys[0], ys[-1] + 1
    side = max(right - left, bottom - top)
    return (left + right - side) // 2, (top + bottom - side) // 2, side


def _weights(source, target, offset):
    """Area weights: for each target pixel, [(source index, weight)] (indices may fall outside)."""
    scale = source / target
    out = []
    for t in range(target):
        start, end = t * scale, (t + 1) * scale
        taps = []
        for s in range(int(math.floor(start)), int(math.ceil(end))):
            cover = min(end, s + 1) - max(start, s)
            if cover > 0:
                taps.append((s + offset, cover / scale))
        out.append(taps)
    return out


def scaled(width, height, rows, size, crop=True):
    """The square crop (or with crop=False the whole image) scaled to size x size: rows of
    (r, g, b, a) floats, color premultiplied and linear."""
    if crop:
        left, top, side = square_crop(width, height, rows)
    else:
        side = max(width, height)
        left, top = (width - side) // 2, (height - side) // 2
    columns = _weights(side, size, left)
    lines = _weights(side, size, top)
    empty = [(0.0, 0.0, 0.0, 0.0)] * size
    cache = {}

    def row_pass(y):
        if y < 0 or y >= height:
            return empty
        if y not in cache:
            row = rows[y]
            out = []
            for taps in columns:
                r = g = b = a = 0.0
                for x, w in taps:
                    if 0 <= x < width:
                        alpha = row[4 * x + 3] / 255 * w
                        r += TO_LINEAR[row[4 * x]] * alpha
                        g += TO_LINEAR[row[4 * x + 1]] * alpha
                        b += TO_LINEAR[row[4 * x + 2]] * alpha
                        a += alpha
                out.append((r, g, b, a))
            cache[y] = out
        return cache[y]

    image = []
    for taps in lines:
        line = [[0.0, 0.0, 0.0, 0.0] for _ in range(size)]
        for y, w in taps:
            for x, pixel in enumerate(row_pass(y)):
                for c in range(4):
                    line[x][c] += pixel[c] * w
        for y in [y for y in cache if y < taps[-1][0]]:
            del cache[y]
        image.append(line)
    return image


def to_rgba8(image):
    """Straight-alpha sRGB bytes per pixel: rows of (r, g, b, a) ints."""
    out = []
    for line in image:
        row = []
        for r, g, b, a in line:
            if a <= 0:
                row.append((0, 0, 0, 0))
            else:
                row.append((to_srgb(r / a), to_srgb(g / a), to_srgb(b / a),
                            int(round(min(a, 1.0) * 255))))
        out.append(row)
    return out


# The header of the game's own UI images (the engine's extra fields included), with the width,
# height and format set per image.
def dds_header(width, height):
    head = bytearray.fromhex(
        "444453207c0000000710000040000000"
        "40000000000000000000000000000000"
        "00000000000800000000000000000000"
        "0000000000000000000000000000803f"
        "0000803f0000803f0000803f20000000"
        "04000000445831300000000000000000"
        "00000000000000000000000000100000"
        "00000000010000000c00000046595243"
        "4e000000030000000000000001000000"
        "00000000"
    )
    struct.pack_into("<II", head, 12, height, width)
    struct.pack_into("<I", head, 128, DXGI_BC3_UNORM_SRGB)
    return bytes(head)


def alpha_block(alphas):
    """A BC3 alpha block: the better of the 8-level and the 6-level (with 0 and 255) modes."""
    high, low = max(alphas), min(alphas)
    if high == low:
        return bytes([high, low]) + bytes(6)
    best = None
    inner = [a for a in alphas if 0 < a < 255] or [low, high]
    for a0, a1, levels in (
        (high, low, [high, low] + [((6 - i) * high + (i + 1) * low) // 7 for i in range(6)]),
        (min(inner), max(inner), None),
    ):
        if levels is None:
            levels = [a0, a1] + [((4 - i) * a0 + (i + 1) * a1) // 5 for i in range(4)] + [0, 255]
        bits, error = 0, 0
        for at, alpha in enumerate(alphas):
            index = min(range(8), key=lambda i: abs(levels[i] - alpha))
            error += (levels[index] - alpha) ** 2
            bits |= index << (3 * at)
        if best is None or error < best[0]:
            best = (error, bytes([a0, a1]) + bits.to_bytes(6, "little"))
    return best[1]


def _565(r, g, b):
    return (int(round(r * 31 / 255)) << 11) | (int(round(g * 63 / 255)) << 5) | int(round(b * 31 / 255))


def _rgb(c):
    r, g, b = (c >> 11) & 31, (c >> 5) & 63, c & 31
    return ((r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2))


def colour_block(pixels):
    """A BC3 colour block (always four colours) for 16 (r, g, b, a) pixels; colour error is
    weighted by alpha, so the hidden colour of clear pixels does not matter."""
    weights = [a / 255 for _, _, _, a in pixels]
    total = sum(weights)
    if total == 0:
        return bytes(8)
    mean = [sum(p[c] * w for p, w in zip(pixels, weights)) / total for c in range(3)]
    cov = [[0.0] * 3 for _ in range(3)]
    for p, w in zip(pixels, weights):
        d = [p[c] - mean[c] for c in range(3)]
        for i in range(3):
            for j in range(3):
                cov[i][j] += d[i] * d[j] * w
    axis = [1.0, 1.0, 1.0]
    for _ in range(8):
        axis = [sum(cov[i][j] * axis[j] for j in range(3)) for i in range(3)]
        length = math.sqrt(sum(v * v for v in axis))
        if length == 0:
            axis = [0.577, 0.577, 0.577]
            break
        axis = [v / length for v in axis]
    projections = [sum((p[c] - mean[c]) * axis[c] for c in range(3))
                   for p, w in zip(pixels, weights) if w > 0]
    lo, hi = min(projections), max(projections)
    candidates = []
    for inset in (0.0, 1 / 16, 1 / 8):
        span = hi - lo
        a, b = lo + span * inset, hi - span * inset
        c0 = _565(*[min(max(mean[c] + axis[c] * b, 0), 255) for c in range(3)])
        c1 = _565(*[min(max(mean[c] + axis[c] * a, 0), 255) for c in range(3)])
        candidates.append((c0, c1))
    best = None
    for c0, c1 in candidates:
        for _ in range(2):
            block = _fit(pixels, weights, c0, c1)
            if best is None or block[0] < best[0]:
                best = block
            c0, c1 = _refit(pixels, weights, block[2], c0, c1)
    return best[1]


def _palette(c0, c1):
    e0, e1 = _rgb(c0), _rgb(c1)
    return [e0, e1,
            tuple((2 * e0[i] + e1[i]) // 3 for i in range(3)),
            tuple((e0[i] + 2 * e1[i]) // 3 for i in range(3))]


def _fit(pixels, weights, c0, c1):
    if c0 < c1:
        c0, c1 = c1, c0
    if c0 == c1:
        colour = _rgb(c0)
        error = sum(w * sum((p[i] - colour[i]) ** 2 for i in range(3))
                    for p, w in zip(pixels, weights))
        return error, struct.pack("<HHI", c0, c1, 0), [0] * 16
    palette = _palette(c0, c1)
    bits, error, indices = 0, 0.0, []
    for at, (p, w) in enumerate(zip(pixels, weights)):
        errors = [sum((p[i] - colour[i]) ** 2 for i in range(3)) for colour in palette]
        index = min(range(4), key=errors.__getitem__)
        indices.append(index)
        error += errors[index] * w
        bits |= index << (2 * at)
    return error, struct.pack("<HHI", c0, c1, bits), indices


def _refit(pixels, weights, indices, c0, c1):
    """Least-squares endpoints for the chosen indices."""
    blend = {0: 1.0, 1: 0.0, 2: 2 / 3, 3: 1 / 3}
    aa = bb = ab = 0.0
    ax, bx = [0.0] * 3, [0.0] * 3
    for p, w, index in zip(pixels, weights, indices):
        t = blend[index]
        aa += w * t * t
        bb += w * (1 - t) * (1 - t)
        ab += w * t * (1 - t)
        for i in range(3):
            ax[i] += w * t * p[i]
            bx[i] += w * (1 - t) * p[i]
    det = aa * bb - ab * ab
    if abs(det) < 1e-9:
        return c0, c1
    e0 = [min(max((ax[i] * bb - bx[i] * ab) / det, 0), 255) for i in range(3)]
    e1 = [min(max((bx[i] * aa - ax[i] * ab) / det, 0), 255) for i in range(3)]
    return _565(*e0), _565(*e1)


def bc3_dds(pixels):
    """A DDS (the game's UI image layout) of size x size straight-alpha sRGB pixels."""
    size = len(pixels)
    out = bytearray(dds_header(size, size))
    for by in range(0, size, 4):
        for bx in range(0, size, 4):
            block = [pixels[by + i // 4][bx + i % 4] for i in range(16)]
            out += alpha_block([p[3] for p in block])
            out += colour_block(block)
    return bytes(out)


def convert(png, size, crop=True):
    """A DDS of the PNG at size x size: cropped to its visible pixels, or with crop=False whole
    (keeping its transparent margin)."""
    if size % 4 or size <= 0:
        sys.exit(f"size {size} is not a positive multiple of 4")
    width, height, rows = read_png(png)
    return bc3_dds(to_rgba8(scaled(width, height, rows, size, crop)))


def main():
    if len(sys.argv) not in (3, 4):
        sys.exit(__doc__)
    size = int(sys.argv[3]) if len(sys.argv) == 4 else 512
    data = convert(sys.argv[1], size)
    with open(sys.argv[2], "wb") as file:
        file.write(data)
    print(f"{sys.argv[2]}: {size}x{size} BC3, {len(data)} bytes")


if __name__ == "__main__":
    main()
