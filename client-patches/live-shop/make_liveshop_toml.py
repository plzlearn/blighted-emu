#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Writes the live shop mod's part of the patch description from your own client.

The patch puts a hook at the start of two shipped functions and keeps the rest as shipped:
  lyshineui/oldworldguilds/owguildshop.luac  main/2  OwGuildShop:UpdatePrices(), which the
      faction shop's OpenGuildShop calls once it has chosen the list:
      LiveShop.UpdatingPrices(self) first (watch the answers, take over the purchase, put a
      known stock in the list, ask the sim for the stock; with the live stock shown, price only
      the game's own listings and skip the shipped update).
  lyshineui/shop/shop.luac  main/8  Shop:OpenShop(shopId), the general shop screen (NPC shops
      such as the Catacombs vendor's): LiveShop.OpeningShop(self, shopId) first (watch, take
      over the purchase, wrap ShopCommon.GetShopItemConversions so the screen lists the live
      stock, ask the sim for it).
When the module does not load, each hook saves the error to ProjectNPLiveShopHook_<account>.json
(savedata).
The shipped body comes from a disassembly listing of your own install, so this repository never
holds the game's code; the part written here does, so keep it out of git (local-data/).

`projectnp-client-patch mods build` runs this script (mod.toml, [generator]) as
  make_liveshop_toml.py <out.toml> <owguildshop.txt> <shop.txt>
It also writes the vendor icon texture (art/vendor-icon.png, through ../projectnp-logo/logo_image.py)
as lyshineui/projectnp/liveshop/vendoricon.dds.
"""
import hashlib
import os
import re
import sys

CLIENT_BUILD = "25810808"
ENTRY = "lyshineui/oldworldguilds/owguildshop.luac"
MODULE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "liveshop.lua")
REQUIRE = "LyShineUI.ProjectNP.LiveShop"
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "projectnp-logo"))
from logo_image import convert  # noqa: E402

# The shop icon of our vendors (shop_icon_small of their shop rows names this path), made from
# art/vendor-icon.png (art/vendor-icon-source.webp made transparent, with a glow), at the size of
# the game's own vendor icons (lyshineui/images/icons/objectives, 160 pixels).
ICON_PNG = os.path.join(HERE, "art", "vendor-icon.png")
ICON_SIZE = 160
ICON = "lyshineui/projectnp/liveshop/vendoricon.dds"

# OpenGuildShop (main/10) makes closures, which the assembler cannot write; UpdatePrices
# (main/2), which it calls once it has chosen the guild's list, makes none.
FUNCTION = "main/2"
EXPECT = ["GETTABLE 1 0 'dataLayer'", "SELF 1 1 'GetDataFromNode'"]
# Register 0 (self) is the argument; the shipped code writes 1 first.
HOOK = f"""-- (hook) local ok, m = pcall(RequireScript, '{REQUIRE}')
GETGLOBAL 1 'pcall'
GETGLOBAL 2 'RequireScript'
LOADK 3 '{REQUIRE}'
CALL 1 3 3
TEST 1 0
JMP 9
-- if ok then local done, handled = pcall(m.UpdatingPrices, self); if done and handled then return end
GETGLOBAL 3 'pcall'
GETTABLE 4 2 'UpdatingPrices'
MOVE 5 0
CALL 3 3 3
TEST 3 0
JMP 20
TEST 4 0
JMP 18
RETURN 0 1
-- else pcall(OptionsDataBus.Broadcast.SaveJson, '{{"e":"' .. string.gsub(tostring(m), pattern, ' ')
--   .. '"}}', 'ProjectNPLiveShopHook') end: the load's error, next to the settings (savedata)
GETGLOBAL 3 'pcall'
GETGLOBAL 4 'OptionsDataBus'
GETTABLE 4 4 'Broadcast'
GETTABLE 4 4 'SaveJson'
LOADK 5 '{{"e":"'
GETGLOBAL 6 'string'
GETTABLE 6 6 'gsub'
GETGLOBAL 7 'tostring'
MOVE 8 2
CALL 7 2 2
LOADK 8 '[^%w %.:/_%-]'
LOADK 9 ' '
CALL 6 4 2
LOADK 7 '"}}'
CONCAT 5 5 7
LOADK 6 'ProjectNPLiveShopHook'
CALL 3 4 1
-- the shipped UpdatePrices
"""
# The hook's highest register.
HOOK_TOP = 9

SHOP_ENTRY = "lyshineui/shop/shop.luac"
# Shop:OpenShop(shopId) (main/8) makes no closures.
SHOP_FUNCTION = "main/8"
SHOP_EXPECT = ["GETTABLE 2 0 'playerEntityId'", "TEST 2 1"]
# Registers 0 (self) and 1 (shopId) are the arguments; the shipped code writes 2 first.
SHOP_HOOK = f"""-- (hook) local ok, m = pcall(RequireScript, '{REQUIRE}')
GETGLOBAL 2 'pcall'
GETGLOBAL 3 'RequireScript'
LOADK 4 '{REQUIRE}'
CALL 2 3 3
TEST 2 0
JMP 6
-- if ok then pcall(m.OpeningShop, self, shopId)
GETGLOBAL 4 'pcall'
GETTABLE 5 3 'OpeningShop'
MOVE 6 0
MOVE 7 1
CALL 4 4 1
JMP 17
-- else pcall(OptionsDataBus.Broadcast.SaveJson, ...): the load's error, as in UpdatePrices
GETGLOBAL 4 'pcall'
GETGLOBAL 5 'OptionsDataBus'
GETTABLE 5 5 'Broadcast'
GETTABLE 5 5 'SaveJson'
LOADK 6 '{{"e":"'
GETGLOBAL 7 'string'
GETTABLE 7 7 'gsub'
GETGLOBAL 8 'tostring'
MOVE 9 3
CALL 8 2 2
LOADK 9 '[^%w %.:/_%-]'
LOADK 10 ' '
CALL 7 4 2
LOADK 8 '"}}'
CONCAT 6 6 8
LOADK 7 'ProjectNPLiveShopHook'
CALL 4 4 1
-- the shipped OpenShop
"""
SHOP_HOOK_TOP = 10


def shipped_body(lines, function):
    start = lines.index(f"== function {function}") + 1
    end = start
    while end < len(lines) and not lines[end].startswith("== function"):
        end += 1
    return [line.strip() for line in lines[start:end] if line.strip()]


def hooked(listing, function, expect, hook, hook_top, name):
    """The hook and the shipped body of `function`, and the stack size they need."""
    lines = open(listing, encoding="utf-8").read().splitlines()
    body = shipped_body(lines, function)
    if body[: len(expect)] != expect:
        sys.exit(f"{name} does not start as expected (another client build?): {body[:len(expect)]}")
    registers = [int(n) for line in body for n in re.findall(r"^\w+ (\d+)", line)]
    max_stack = max(max(registers) + 3, hook_top + 3, 8)
    print(f"{name}: {len(body)} shipped lines")
    return hook + "\n".join(body), max_stack


def icon(folder):
    """Writes the vendor icon texture next to the part, converting the PNG only when it changed;
    returns its file name."""
    png = open(ICON_PNG, "rb").read()
    key = hashlib.sha256(png + f"{ICON_SIZE} whole".encode()).hexdigest()
    name = "liveshop-vendoricon.dds"
    path, stamp = os.path.join(folder, name), os.path.join(folder, name + ".sha256")
    if not (os.path.exists(path) and os.path.exists(stamp) and open(stamp).read() == key):
        with open(path, "wb") as file:
            file.write(convert(ICON_PNG, ICON_SIZE, crop=False))
        with open(stamp, "w") as file:
            file.write(key)
    return name


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    out, listing, shop_listing = sys.argv[1], sys.argv[2], sys.argv[3]
    code, max_stack = hooked(listing, FUNCTION, EXPECT, HOOK, HOOK_TOP, "UpdatePrices")
    shop_code, shop_max_stack = hooked(shop_listing, SHOP_FUNCTION, SHOP_EXPECT, SHOP_HOOK, SHOP_HOOK_TOP, "OpenShop")
    source = os.path.relpath(MODULE, os.path.dirname(os.path.abspath(out))).replace(os.sep, "/")
    icon_file = icon(os.path.dirname(os.path.abspath(out)))
    toml = f'''# Live shop: client-patches/live-shop (README.md there).
# Made by make_liveshop_toml.py from your own client; holds shipped code, so never commit it.
client_build = "{CLIENT_BUILD}"

[[new_file]]
path = "lyshineui/projectnp/liveshop.luac"
source = "{source}"

[[new_file]]
path = "{ICON}"
file = "{icon_file}"

[[file]]
pak = "DataStrm-part3.pak"
entry = "{ENTRY}"
[[file.edit]]
kind = "lua_function"
function = "{FUNCTION}"
max_stack = {max_stack}
code = """
{code}
"""

[[file]]
pak = "DataStrm-part3.pak"
entry = "{SHOP_ENTRY}"
[[file.edit]]
kind = "lua_function"
function = "{SHOP_FUNCTION}"
max_stack = {shop_max_stack}
code = """
{shop_code}
"""
'''
    with open(out, "w", encoding="utf-8", newline="\n") as file:
        file.write(toml)


if __name__ == "__main__":
    main()
