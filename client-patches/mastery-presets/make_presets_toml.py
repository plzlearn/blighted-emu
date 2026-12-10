#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Writes the mastery presets patch description (presets.toml) from your own client.

The patch puts a hook at the start of MasteryTreeWindow:UpdateRespecButton (function main/29 of
lyshineui/skills/masterytreewindow.luac) and keeps the rest of the function as shipped. The
shipped body comes from a disassembly listing of your own install, so this repository never
holds the game's code; the presets.toml written here does, so keep it out of git (local-data/).

Usage: make_presets_toml.py <listing.txt> <out.toml> [serial]
  listing.txt  undying-client-patch lua <assets> DataStrm-part3.pak \\
                 lyshineui/skills/masterytreewindow.luac > listing.txt
  out.toml     where to write the description, e.g. local-data/client-patch/presets.toml
  serial       the bundle serial (default 1); raise it for each bundle you serve
"""
import os
import re
import sys

FUNCTION = "main/29"
# The shipped early return (no tree shown, or no player yet) comes first: the character screen
# loads the window with neither, and requiring the module then broke that screen. The shipped
# `JMP 1` before that RETURN lands on the hook's first instruction.
EARLY = 7
CLIENT_BUILD = "25810808"
MODULE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "masterypresets.lua")

HOOK = """-- (hook) only while the window shows a tree: if not self:GetVisible() then skip the hook
SELF 1 0 'GetVisible'
CALL 1 2 2
TEST 1 0
JMP 10
-- local ok, m = pcall(RequireScript, 'LyShineUI.Undying.MasteryPresets')
GETGLOBAL 1 'pcall'
GETGLOBAL 2 'RequireScript'
LOADK 3 'LyShineUI.Undying.MasteryPresets'
CALL 1 3 3
-- if ok then pcall(m.Update, self) end
TEST 1 0
JMP 4
GETGLOBAL 3 'pcall'
GETTABLE 4 2 'Update'
MOVE 5 0
CALL 3 3 1
-- the rest of the shipped UpdateRespecButton
"""


def shipped_body(listing_path):
    lines = open(listing_path, encoding="utf-8").read().splitlines()
    start = lines.index(f"== function {FUNCTION}") + 1
    end = start
    while end < len(lines) and not lines[end].startswith("== function"):
        end += 1
    return [line.strip() for line in lines[start:end] if line.strip()]


def main():
    if len(sys.argv) not in (3, 4):
        sys.exit(__doc__)
    listing, out = sys.argv[1], sys.argv[2]
    serial = int(sys.argv[3]) if len(sys.argv) == 4 else 1
    body = shipped_body(listing)
    if body[EARLY - 1] != "RETURN 0 1" or body[EARLY - 2] != "JMP 1":
        sys.exit(f"{FUNCTION} does not start as expected (another client build?): {body[:EARLY]}")
    registers = [int(n) for line in body for n in re.findall(r"^\w+ (\d+)", line)]
    max_stack = max(max(registers) + 3, 8)
    # The builder reads `source` relative to the description.
    source = os.path.relpath(MODULE, os.path.dirname(os.path.abspath(out))).replace(os.sep, "/")
    early = "\n".join(body[:EARLY])
    rest = "\n".join(body[EARLY:])
    toml = f'''# Weapon mastery presets: client-patches/mastery-presets (README.md there).
# Made by make_presets_toml.py from your own client; holds shipped code, so never commit it.
serial = {serial}
title = "Mastery tree presets"
client_build = "{CLIENT_BUILD}"

[[new_file]]
path = "lyshineui/undying/masterypresets.luac"
source = "{source}"

[[file]]
pak = "DataStrm-part3.pak"
entry = "lyshineui/skills/masterytreewindow.luac"
[[file.edit]]
kind = "lua_function"
function = "{FUNCTION}"
max_stack = {max_stack}
code = """
-- the shipped early return
{early}
{HOOK}{rest}
"""
'''
    with open(out, "w", encoding="utf-8", newline="\n") as file:
        file.write(toml)
    print(f"{out}: {len(body)} shipped lines, max_stack {max_stack}, serial {serial}")


if __name__ == "__main__":
    main()
