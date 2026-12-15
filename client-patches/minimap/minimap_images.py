"""The minimap's own images, drawn here (no game art): written by make_minimap_toml.py next to
the description it makes, and shipped as [[new_file]] entries.

- disc.dds: a white disc filling the square with a one-pixel smoothed edge. 512 pixels, so it
  stays crisp at any minimap size (the game's circle_64x64 blurred when stretched). The mask,
  the background, the border and its outline use it.
- glow.dds: a white disc whose alpha falls off smoothly over its outer 8%; the glow around the
  border is a few of these at fixed distances.

They are written as the game's UI images are: one file, DX10 header with the engine's extra
fields, BC3 with sRGB colour, no mip maps.
"""

import math
import struct

# The header of the game's own lyshineui/images/common/circle_64x64.dds (the engine's extra
# fields included), with the width and height set per image.
def header(width, height):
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
    assert len(head) == 148, len(head)
    struct.pack_into("<II", head, 12, height, width)
    return bytes(head)


def alpha_block(alphas):
    """A BC3 alpha block for 16 alphas (0..255)."""
    high, low = max(alphas), min(alphas)
    if high == low:
        return bytes([high, low]) + bytes(6)
    levels = [high, low] + [((6 - i) * high + (i + 1) * low) // 7 for i in range(6)]
    bits = 0
    for at, alpha in enumerate(alphas):
        index = min(range(8), key=lambda i: abs(levels[i] - alpha))
        bits |= index << (3 * at)
    return bytes([high, low]) + bits.to_bytes(6, "little")


WHITE = struct.pack("<HHI", 0xFFFF, 0xFFFF, 0)


def bc3(size, alpha_at):
    """A size x size white BC3 image; alpha_at(x, y) gives the alpha (0..1) of a pixel."""
    out = bytearray(header(size, size))
    for by in range(size // 4):
        for bx in range(size // 4):
            alphas = []
            for at in range(16):
                x, y = bx * 4 + at % 4, by * 4 + at // 4
                alphas.append(max(0, min(255, round(alpha_at(x, y) * 255))))
            out += alpha_block(alphas) + WHITE
    return bytes(out)


def disc(size):
    centre = size / 2

    def alpha(x, y):
        distance = math.hypot(x + 0.5 - centre, y + 0.5 - centre)
        return min(1.0, max(0.0, centre - distance))  # one smoothed pixel at the rim

    return bc3(size, alpha)


def glow(size):
    centre = size / 2

    def alpha(x, y):
        t = math.hypot(x + 0.5 - centre, y + 0.5 - centre) / centre
        if t >= 1:
            return 0.0
        fade = min(1.0, (1 - t) / 0.08)  # the outer 8% fades out
        return fade * fade * (3 - 2 * fade)

    return bc3(size, alpha)


# Entry path -> image bytes.
IMAGES = {
    "lyshineui/projectnp/minimap/disc.dds": lambda: disc(512),
    "lyshineui/projectnp/minimap/glow.dds": lambda: glow(256),
}
