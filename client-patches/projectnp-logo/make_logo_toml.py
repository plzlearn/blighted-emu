#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Writes the Project NP logo mod's part of the patch description from your own client.

The attract screen ("Press any button to continue", lyshineui/main menu/legalscreen) shows the
game's logo in the element AttractScreenV2Logo. The part:
  - ships our logo (projectnp-logo.png, turned into the game's texture format by
    logo_image.py) as lyshineui/projectnp/projectnp/logo.dds;
  - makes AttractScreenV2Logo square (canvas_offsets), keeping its centre;
  - puts a hook at the start of LegalScreen:SetScreenCoverVisible (main/31 of legalscreen.luac),
    which SetAttractScreenVisible runs just before it shows the screen: the hook finds
    AttractScreenV2Logo under AttractScreenV2 and sets its sprite to our logo. The rest of the
    function stays as shipped. SetAttractScreenVisible itself makes closures, which the
    assembler cannot write.
The shipped body comes from a disassembly listing of your own install, so this repository never
holds the game's code; the part written here does, so keep it out of git (local-data/).

`projectnp-client-patch mods build` runs this script (mod.toml, [generator]) as
  make_logo_toml.py <out.toml> <legalscreen.txt>
"""

import hashlib
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from logo_image import convert  # noqa: E402

CLIENT_BUILD = "25810808"
HERE = os.path.dirname(os.path.abspath(__file__))
PNG = os.path.join(HERE, "projectnp-logo.png")
# The texture's side: the element is 480 pixels at 1080p and 640 at 1440p.
TEXTURE_SIZE = 512
SPRITE = "lyshineui/projectnp/projectnp/logo.dds"
CANVAS = "lyshineui/main menu/legalscreen.dynamicuicanvas"
SCRIPT = "lyshineui/main menu/legalscreen.luac"
ELEMENT = "AttractScreenV2Logo"
# The shipped element is 1216 x 652 around its anchor; ours is a square around the same point.
HALF_SIDE = 240.0

SCREEN_COVER = "main/31"
# SetScreenCoverVisible(self, visible, delay): it starts `delay = delay or 0`, then reads only
# registers it wrote first, so 4 to 7 are free for the hook.
EXPECT = ["TESTSET 3 2 1", "JMP 1", "LOADK 3 #0", "TEST 1 0"]
HOOK = f"""-- (hook) UiImageBus.Event.SetSpritePathname(
--   UiElementBus.Event.FindDescendantByName(self.Properties.AttractScreenV2, '{ELEMENT}'),
--   '{SPRITE}')
GETGLOBAL 4 'UiElementBus'
GETTABLE 4 4 'Event'
GETTABLE 4 4 'FindDescendantByName'
GETTABLE 5 0 'Properties'
GETTABLE 5 5 'AttractScreenV2'
LOADK 6 '{ELEMENT}'
CALL 4 3 2
GETGLOBAL 5 'UiImageBus'
GETTABLE 5 5 'Event'
GETTABLE 5 5 'SetSpritePathname'
MOVE 6 4
LOADK 7 '{SPRITE}'
CALL 5 3 1
-- the shipped SetScreenCoverVisible
"""
HOOK_TOP = 7


def shipped_body(lines, function):
    start = lines.index(f"== function {function}") + 1
    end = start
    while end < len(lines) and not lines[end].startswith("== function"):
        end += 1
    return [line.strip() for line in lines[start:end] if line.strip()]


def hook_edit(lines):
    body = shipped_body(lines, SCREEN_COVER)
    if body[: len(EXPECT)] != EXPECT or not any("'ScreenCoverBg'" in line for line in body):
        sys.exit(f"legalscreen {SCREEN_COVER} is not SetScreenCoverVisible as expected "
                 f"(another client build?): {body[:len(EXPECT)]}")
    if any(line.startswith("CLOSURE") for line in body):
        sys.exit(f"legalscreen {SCREEN_COVER} makes a closure now (another client build?)")
    registers = [int(n) for line in body for n in re.findall(r"^\w+ (\d+)", line)]
    max_stack = max(max(registers) + 3, HOOK_TOP + 3, 8)
    return f'''[[file.edit]]
kind = "lua_function"
function = "{SCREEN_COVER}"
max_stack = {max_stack}
code = """
{HOOK}{chr(10).join(body)}
"""
''', len(body)


def texture(folder):
    """Writes the texture next to the part, converting the PNG only when it or the size
    changed; returns its file name."""
    png = open(PNG, "rb").read()
    key = hashlib.sha256(png + str(TEXTURE_SIZE).encode()).hexdigest()
    name = "projectnp-logo.dds"
    path, stamp = os.path.join(folder, name), os.path.join(folder, name + ".sha256")
    if not (os.path.exists(path) and os.path.exists(stamp) and open(stamp).read() == key):
        with open(path, "wb") as file:
            file.write(convert(PNG, TEXTURE_SIZE))
        with open(stamp, "w") as file:
            file.write(key)
    return name


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    out, listing = sys.argv[1], sys.argv[2]
    lines = open(listing, encoding="utf-8").read().splitlines()
    hook, hook_lines = hook_edit(lines)
    name = texture(os.path.dirname(os.path.abspath(out)))
    side = HALF_SIDE
    toml = f'''# Project NP logo: client-patches/projectnp-logo (README.md there).
# Made by make_logo_toml.py from your own client; holds shipped code, so never commit it.
client_build = "{CLIENT_BUILD}"

[[new_file]]
path = "{SPRITE}"
file = "{name}"

[[file]]
pak = "DataStrm-part3.pak"
entry = "{CANVAS}"

[[file.edit]]
kind = "canvas_offsets"
element = "{ELEMENT}"
offsets = [{-side}, {-side}, {side}, {side}]

[[file]]
pak = "DataStrm-part3.pak"
entry = "{SCRIPT}"
{hook}'''
    with open(out, "w", encoding="utf-8", newline="\n") as file:
        file.write(toml)
    print(f"{out}: legalscreen SetScreenCoverVisible {hook_lines} shipped lines, "
          f"logo {TEXTURE_SIZE}x{TEXTURE_SIZE}")


if __name__ == "__main__":
    main()
