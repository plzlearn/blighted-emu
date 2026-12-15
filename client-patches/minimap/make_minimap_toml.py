#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Writes the minimap mod's part of the patch description from your own client.

The patch puts a hook at the start of two shipped functions and keeps the rest of each as
shipped:
  lyshineui/compass/compass.luac main/3, CompassScreen:UpdateShowIcons(): the compass runs it
           when it starts and on game mode changes; Minimap.CompassReady(self) first, so the
           module builds the minimap in the compass's (HUD) canvas;
  lyshineui/options/options.luac main/14, Options:SpawnList(list, content): run once a
           settings page, before its rows spawn; Minimap.OptionsSpawnList(self, list, content)
           first, so the module adds its rows to the Gameplay page.
Neither makes a closure, which the assembler cannot write. The map markers mod hooks the
compass's main/2; the build merges both mods' edits of compass.luac.
The shipped bodies come from a disassembly listing of your own install, so this repository
never holds the game's code; the part written here does, so keep it out of git (local-data/).

`projectnp-client-patch mods build` runs this script (mod.toml, [generator]) as
  make_minimap_toml.py <out.toml> <compass.txt> <options.txt>
"""
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from minimap_images import IMAGES  # noqa: E402

CLIENT_BUILD = "25810808"
COMPASS_ENTRY = "lyshineui/compass/compass.luac"
OPTIONS_ENTRY = "lyshineui/options/options.luac"
MODULE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "minimap.lua")
REQUIRE = "LyShineUI.ProjectNP.Minimap"

COMPASS_READY = "main/3"
SPAWN_LIST = "main/14"
# What each must start with; the hooks use only registers the shipped code writes before it
# reads them (UpdateShowIcons's first free register is 1, SpawnList's 3).
EXPECT = {
    COMPASS_READY: ["GETTABLE 1 0 'compassHiddenByGameMode'", "TEST 1 1"],
    SPAWN_LIST: ["SELF 3 0 'BusConnect'", "GETGLOBAL 5 'UiSpawnerNotificationBus'"],
}
HOOKS = {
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
-- the shipped UpdateShowIcons
""",
    SPAWN_LIST: f"""-- (hook) local ok, m = pcall(RequireScript, '{REQUIRE}')
GETGLOBAL 3 'pcall'
GETGLOBAL 4 'RequireScript'
LOADK 5 '{REQUIRE}'
CALL 3 3 3
-- if ok then pcall(m.OptionsSpawnList, self, list, content) end
TEST 3 0
JMP 6
GETGLOBAL 5 'pcall'
GETTABLE 6 4 'OptionsSpawnList'
MOVE 7 0
MOVE 8 1
MOVE 9 2
CALL 5 5 1
-- the shipped SpawnList
""",
}
HOOK_TOP = 9


def shipped_body(lines, function):
    start = lines.index(f"== function {function}") + 1
    end = start
    while end < len(lines) and not lines[end].startswith("== function"):
        end += 1
    return [line.strip() for line in lines[start:end] if line.strip()]


def edit(lines, function, name):
    body = shipped_body(lines, function)
    expected = EXPECT[function]
    if body[: len(expected)] != expected:
        sys.exit(f"{name} {function} does not start as expected (another client build?): "
                 f"{body[:len(expected)]}")
    if any(line.startswith("CLOSURE") for line in body):
        sys.exit(f"{name} {function} makes a closure now (another client build?)")
    registers = [int(n) for line in body for n in re.findall(r"^\w+ (\d+)", line)]
    max_stack = max(max(registers) + 3, HOOK_TOP + 3, 8)
    code = HOOKS[function] + "\n".join(body)
    return f'''[[file.edit]]
kind = "lua_function"
function = "{function}"
max_stack = {max_stack}
code = """
{code}
"""
''', len(body)


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    out, compass_listing, options_listing = sys.argv[1], sys.argv[2], sys.argv[3]
    compass_lines = open(compass_listing, encoding="utf-8").read().splitlines()
    options_lines = open(options_listing, encoding="utf-8").read().splitlines()
    source = os.path.relpath(MODULE, os.path.dirname(os.path.abspath(out))).replace(os.sep, "/")
    ready, ready_lines = edit(compass_lines, COMPASS_READY, "compass")
    spawn, spawn_lines = edit(options_lines, SPAWN_LIST, "options")
    toml = f'''# Minimap: client-patches/minimap (README.md there).
# Made by make_minimap_toml.py from your own client; holds shipped code, so never commit it.
client_build = "{CLIENT_BUILD}"

[[new_file]]
path = "lyshineui/projectnp/minimap.luac"
source = "{source}"

[[file]]
pak = "DataStrm-part3.pak"
entry = "{COMPASS_ENTRY}"
{ready}
[[file]]
pak = "DataStrm-part3.pak"
entry = "{OPTIONS_ENTRY}"
{spawn}'''
    # Our own images (minimap_images.py), written next to the description at build time.
    folder = os.path.dirname(os.path.abspath(out))
    for path, draw in IMAGES.items():
        name = "minimap-" + os.path.basename(path)
        with open(os.path.join(folder, name), "wb") as file:
            file.write(draw())
        toml += f'\n[[new_file]]\npath = "{path}"\nfile = "{name}"\n'
    with open(out, "w", encoding="utf-8", newline="\n") as file:
        file.write(toml)
    print(f"{out}: compass UpdateShowIcons {ready_lines} and options SpawnList {spawn_lines} "
          f"shipped lines")


if __name__ == "__main__":
    main()
