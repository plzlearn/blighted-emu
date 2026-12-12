#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Writes the map markers mod's part of the patch description from your own client.

The patch puts a hook at the start of three shipped functions and keeps the rest of each as
shipped. Two are in lyshineui/worldmap/magicmap.luac:
  main/8   MagicMap:SetIsVisible(isVisible): MapMarkers.SetVisible(self, isVisible) first, so
           the module builds its markers and button when the map opens and closes its popup
           when the map closes;
  main/48  MagicMap:MapRightClick(): MapMarkers.RightClick(self) first; when it returns true
           (its menu opened) the shipped waypoint code is skipped.
One is in lyshineui/compass/compass.luac:
  main/2   CompassScreen:CacheAnimations(), which the compass's OnInit calls once:
           MapMarkers.CompassReady(self) first, so the module puts the markers on the compass
           (CacheAnimations makes no closures, which the assembler cannot write; OnInit and
           OnUiMarkersSpawned do).
The shipped bodies come from a disassembly listing of your own install, so this repository
never holds the game's code; the part written here does, so keep it out of git (local-data/).

`projectnp-client-patch mods build` runs this script (mod.toml, [generator]) as
  make_markers_toml.py <out.toml> <magicmap.txt> <compass.txt>
  out.toml      where to write the part (local-data/client-patch/mods/map-markers/patch.toml)
  magicmap.txt  the disassembly of lyshineui/worldmap/magicmap.luac, and
  compass.txt   of lyshineui/compass/compass.luac, as
                `projectnp-client-patch lua <assets> DataStrm-part3.pak <entry>` prints them
"""
import os
import re
import sys

CLIENT_BUILD = "25810808"
ENTRY = "lyshineui/worldmap/magicmap.luac"
COMPASS_ENTRY = "lyshineui/compass/compass.luac"
MODULE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "mapmarkers.lua")
REQUIRE = "LyShineUI.ProjectNP.MapMarkers"

# function -> (what it must start with, the hook). The hooks use only registers the shipped
# code writes before it reads them (SetIsVisible's first free register is 2, MapRightClick's
# shipped code starts at 3).
SET_VISIBLE = "main/8"
RIGHT_CLICK = "main/48"
COMPASS_READY = "compass:main/2"
EXPECT = {
    SET_VISIBLE: ["SETTABLE 0 'isVisible' 1", "SELF 2 0 'SetZoomEnabled'"],
    RIGHT_CLICK: ["GETGLOBAL 3 'SpectatorUIRequestBus'", "GETTABLE 3 3 'Broadcast'"],
    COMPASS_READY: ["GETTABLE 1 0 'anim'", "TEST 1 1"],
}
HOOKS = {
    SET_VISIBLE: f"""-- (hook) local ok, m = pcall(RequireScript, '{REQUIRE}')
GETGLOBAL 2 'pcall'
GETGLOBAL 3 'RequireScript'
LOADK 4 '{REQUIRE}'
CALL 2 3 3
-- if ok then pcall(m.SetVisible, self, isVisible) end
TEST 2 0
JMP 5
GETGLOBAL 4 'pcall'
GETTABLE 5 3 'SetVisible'
MOVE 6 0
MOVE 7 1
CALL 4 4 1
-- the shipped SetIsVisible
""",
    RIGHT_CLICK: f"""-- (hook) local ok, m = pcall(RequireScript, '{REQUIRE}')
GETGLOBAL 3 'pcall'
GETGLOBAL 4 'RequireScript'
LOADK 5 '{REQUIRE}'
CALL 3 3 3
TEST 3 0
JMP 9
-- local done, handled = pcall(m.RightClick, self); if done and handled then return end
GETGLOBAL 5 'pcall'
GETTABLE 6 4 'RightClick'
MOVE 7 0
CALL 5 3 3
TEST 5 0
JMP 3
TEST 6 0
JMP 1
RETURN 0 1
-- the shipped MapRightClick
""",
    COMPASS_READY: f"""-- (hook) local ok, m = pcall(RequireScript, '{REQUIRE}')
GETGLOBAL 1 'pcall'
GETGLOBAL 2 'RequireScript'
LOADK 3 '{REQUIRE}'
CALL 1 3 3
-- if ok then pcall(m.CompassReady, self) end
TEST 1 0
JMP 4
GETGLOBAL 3 'pcall'
GETTABLE 4 2 'CompassReady'
MOVE 5 0
CALL 3 3 1
-- the shipped CacheAnimations
""",
}
# The hooks' highest register.
HOOK_TOP = 7


def shipped_body(lines, function):
    start = lines.index(f"== function {function}") + 1
    end = start
    while end < len(lines) and not lines[end].startswith("== function"):
        end += 1
    return [line.strip() for line in lines[start:end] if line.strip()]


def edit(lines, function):
    shipped = function.split(":")[-1]
    body = shipped_body(lines, shipped)
    expected = EXPECT[function]
    if body[: len(expected)] != expected:
        sys.exit(f"{function} does not start as expected (another client build?): {body[:len(expected)]}")
    registers = [int(n) for line in body for n in re.findall(r"^\w+ (\d+)", line)]
    max_stack = max(max(registers) + 3, HOOK_TOP + 3, 8)
    code = HOOKS[function] + "\n".join(body)
    return f'''[[file.edit]]
kind = "lua_function"
function = "{shipped}"
max_stack = {max_stack}
code = """
{code}
"""
''', len(body)


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    out, listing, compass_listing = sys.argv[1], sys.argv[2], sys.argv[3]
    lines = open(listing, encoding="utf-8").read().splitlines()
    compass_lines = open(compass_listing, encoding="utf-8").read().splitlines()
    # The builder reads `source` relative to the part.
    source = os.path.relpath(MODULE, os.path.dirname(os.path.abspath(out))).replace(os.sep, "/")
    visible, visible_lines = edit(lines, SET_VISIBLE)
    click, click_lines = edit(lines, RIGHT_CLICK)
    ready, ready_lines = edit(compass_lines, COMPASS_READY)
    toml = f'''# Map markers: client-patches/map-markers (README.md there).
# Made by make_markers_toml.py from your own client; holds shipped code, so never commit it.
client_build = "{CLIENT_BUILD}"

[[new_file]]
path = "lyshineui/projectnp/mapmarkers.luac"
source = "{source}"

[[file]]
pak = "DataStrm-part3.pak"
entry = "{ENTRY}"
{visible}
{click}
[[file]]
pak = "DataStrm-part3.pak"
entry = "{COMPASS_ENTRY}"
{ready}'''
    with open(out, "w", encoding="utf-8", newline="\n") as file:
        file.write(toml)
    print(f"{out}: SetIsVisible {visible_lines}, MapRightClick {click_lines} and compass "
          f"CacheAnimations {ready_lines} shipped lines")


if __name__ == "__main__":
    main()
