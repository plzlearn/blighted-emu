# Item search (client side)

The search box of the inventory and of storage (the `DynamicItemList` of both) hands its text
to `InventoryFilter` (`lyshineui/inventory/inventoryfilter.luac`): `ParseFilterText` on each
change, then `IsInFilter` for each item. The shipped search matched plain, lower-case text in
the item's name and perk names, with every word required.

This mod keeps all of that and adds OR, regular expressions, quoted phrases and comparisons.
It replaces three functions of the filter with calls to `itemsearch.lua` (shipped as
`lyshineui/projectnp/itemsearch.luac`):

| Function | Now |
| --- | --- |
| `ParseFilterText` (`main/0`) | `Search.Parse(self, text)` compiles the text into `self.npQuery`, then the version goes up as before (that makes the lists filter again). |
| `IsInFilter` (`main/9`) | `self.npQuery:Match(itemDef, ItemCommon)` (upvalue 0 is `ItemCommon`, for the perk names). True when there is no query or the match fails. |
| `IsClear` (`main/11`) | `self.npQuery == nil`. |

Nothing else reads the filter's shipped fields (`requiredTerms` and the others), and `Parse`
still calls the shipped `Reset`, so they stay empty. If the module cannot load, every item
shows. The trading post has its own search (`contracts/localizeditemsearch.luac`) and is not
changed.

## The syntax

Case never matters. Terms are separated by spaces; every term of a group must match.

| Typed | Matches items |
| --- | --- |
| `iron ingot` | whose name contains `iron` and `ingot` |
| `"iron ing"` | whose name contains that text, spaces included |
| `-ore` | whose name does not contain `ore` (`-` works before any term) |
| `ore \| ingot` | that match either side (`\|` separates groups of terms) |
| `/^(iron\|steel) ingot$/` | whose name matches the regular expression |
| `[keen]` | with a perk whose name contains `keen` |
| `[/keen\|vicious/]` | with a perk name that matches the regular expression |
| `600` | of gear score 600 or more |
| `t4` | of tier 4 or more |
| `gs<600`, `gs>=500`, `gs=600` | by gear score (`gearscore` works too) |
| `tier<=2`, `t:3` | by tier (`:` and `=` mean equal; `≤` and `≥` work as `<=` and `>=`) |
| `r>=epic`, `rarity=4` | by rarity: `common` 0, `uncommon` 1, `rare` 2, `epic` 3, `legendary` 4, `artifact` 5 |

The game drops a whole paste that holds any character outside `[a-zA-Z0-9_ .+=()[\]~-]`, so
`/`, `|`, `<`, `>` and `"` could only be typed. The launcher's seventh executable change lets
every printable ASCII character through (docs/client-patch.md, "Seventh change: paste
filter"); with an older launcher these searches still have to be typed.

`+word`, `[perk]`, `-[perk]`, `t5` and a bare number mean what they meant in the shipped
search. A term that cannot be read yet (a half-typed `/(iron`, `gs>`, `r=shiny`) is left out
until it can, so the list does not go empty while typing. An unclosed `"`, `[` or `/` runs to
the end of the text.

The regular expressions are our own small engine (the client's Lua 5.1 has only Lua patterns,
without `|` or groups): literals, `.`, `[a-z]`, `[^...]`, `\d \w \s \D \W \S`, `^ $`,
`(...)`, `(?:...)`, `|`, and `* + ? {n} {n,} {n,m}` with lazy `?`. Other escapes are the
character itself (`\.`, `\/`). Matching works on bytes, so a non-ASCII letter is several `.`.
A pattern that backtracks too much (20000 steps on one name) counts as no match. A perk
expression ends at the first `]`, so it cannot hold a `[...]` class.

Before, `-200` and `-T1` (the shipped tooltip's "advanced" examples) only left out names
containing that text. Now they mean gear score below 200 and tier below 1.

## The help tooltip

The `?` in the search box shows `ui_filterDescription` of
`localization/en-us/inventory.loc.xml`. The part replaces it with the syntax above (a
`loc_text` edit, English only; other languages keep the shipped text). It is markup: the font
tags of the headings, `{subHeaderColor}` filled in by `DynamicItemList`, and `\n` for each line
break, kept literally as the file has it. It cannot show `<` or `>`: a bare one breaks the
markup (LyShine wraps text runs as `<ch value="…">` up to the next `<`), and an escaped one
shows as `&lt;` (seen live in 1.1.0). So its examples use `≤` and `≥`, which the game font has
and the search reads as `<=` and `>=`.

Rarity comes from the item descriptor (`UsesRarity`, `GetRarityLevel`); items without rarity
count as 0. The level names are New World's order and are not yet checked live.

| File | What it is |
| --- | --- |
| `mod.toml` | The mod. |
| `patch.toml` | The part: the module, the three function edits and the tooltip text. |
| `itemsearch.lua` | The module: query parser, regular expressions, matching. |
| `itemsearch_test.lua` | Its tests with the game's buses stubbed (not shipped). |

Run the tests from the repository root:

```sh
lua5.1 client-patches/item-search/itemsearch_test.lua
```

## Build and serve the bundle

```sh
just client-mod-enable item-search
NW_GAME_DIR="/path/to/New World" just client-mods-build
```
