# Content framework: plan

Status: 2026-12-18. Steps 1 to 4 of "Order of work" are built; the rest is a plan.

## Goal

Adding a shop, an NPC or a rotating stock should mean writing a config entry (and, for new
looks or names, a little data), not writing new client hooks or sim code. The live shop spike
(`bins/sim/src/world/live_shop.rs`, `client-patches/live-shop`) proved each piece once; this plan
turns those pieces into parts that every later feature reuses.

## Today (proved by the live shop spike)

| Piece | Where | Reusable as is? |
| --- | --- | --- |
| Hidden request and answer between a client mod and the sim (`!word ...` out, `[Word] ...` back on the group alert channel) | `client-patches/shared/hidden-channel.lua`, `answer_hidden` in the sim | Yes |
| The general shop screen showing a stock the sim chooses (wraps of `ShopCommon` and `ShopViewModels`, purchase through the sim, coin icon fix) | `client-patches/live-shop/liveshop.lua` | Mostly: keyed on one shop at a time |
| Per-player purchase limits (repeatable, timed, once), held on every sim | `shop_purchase` table, `claim_shop_purchase`, `live_shop.rs` | Yes |
| Limit display (row label and countdown, detail panel reason and grayed button) | `liveshop.lua` (`ApplyLimit`, `ConfirmButton`) | Yes |
| Weekly rotation picked by seed and week | `stock()` in `live_shop.rs` | Yes, weekly only |
| An NPC spawned at a place of ours from the generic NPC slice and a variant row | `vendor_station()` in `live_shop.rs` | Only retail variants (retail name, look, inventory) |
| Cell overrides of existing data rows from the remote config (`javelin.dynamic-datatable-config`) | `crates/nw-content/src/datatable_overrides.rs` | Server side for five table types; client side unexplored |

## Revision (2026-12-18): build on the design files

The repository already has the team's content format: **design files** (`content/README.md`,
crate `nw-design`, admin studio spec): one TOML file per record under `content/`, with `action =
"override" | "add" | "disable"`, `add` optionally from a `base` record, merged over the retail
content by `just design` (`content-tool design`) into `game-data/`, which the sims load at
`restart-world`. It already has the `npc` kind (`NPCData`). No design file is in use on the live
server yet. Part 1 below is replaced by extending it:

- **New table kinds** for the rows a shop NPC needs: `npc_look` (`VariationData`, the NPC
  variation table) , `shop` (`ShopData`), `conversation_state` (`ConversationStateData`); the
  existing `npc` serves the NPC data row. An added `npc_look` row goes at the end of the NPC
  variation table itself (the others go to the design table, as now), because the sims send a
  look's row number and it must be the client's.
- **New own kinds** (no client record): `shop_stock` (one of our shops' stock: shop id, who sees
  it, fixed or rotating by day or week, count, seed, the items with quantity, price, limit and
  cooldown; replaces `[shop.live]` and `[shop.daily]`) and `npc_spawn` (where a look stands: map,
  position, yaw; replaces `[[shop.live.vendors]]`).
- **The client side** reads the same files: the bundle build turns each `add` of a client-visible
  kind into a `datasheet_row` edit of the shipped sheet (the one sheet of its table, or the sheet
  of its `base` row), in design set order, the order the merge uses.

So one design file is read by the merge (servers) and by the bundle build (client).

## The parts (first draft; part 1 superseded by the revision above)

### 1. Content definitions: one TOML, read by both sides

A content folder (the names and values below are examples only) (`local-data/content/projectnp/` or a tracked `content/` folder) of TOML files,
one per feature. The sims read it at `restart-world`. The client bundle build reads the same files
to make whatever the client needs (data rows, texts, icons). One definition, so the server and
the client never disagree.

```toml
[[shop]]
id = "ProjectNP_Curios"             # our own shop id; its CRC is what the client sends
name = "Curiosities"
visible_to = "everyone"             # or "game_masters"
currency = "coin"                   # later: other currencies

[shop.stock]
kind = "rotating"                   # "fixed" | "rotating"
period = "week"                     # "day" | "week" (the reset clock's)
count = 6
seed = 1

[[shop.item]]
item = "MinorMastery_LoggingXP"
quantity = 1
price = 100
limit = "timed"                     # "repeatable" | "timed" | "once"
cooldown_minutes = 1440

[[npc]]
id = "ProjectNP_Curator"
name = "Ilsa the Curator"            # shown over the head and in the interaction prompt
title = "Curio Merchant"
look = "28010_CatacombStore"         # base look: an existing NPC variant row
icon = "art/vendor-icon.webp"        # the map and overhead marker
opens = { shop = "ProjectNP_Curios" }
position = [ ... ]
yaw = 90
```

`[shop.live]` and `[shop.daily]` in `edge.toml` move into this format. The Catacombs shop stops
being touched, because our shops get their own ids.

### 2. Server: generic shops and NPCs

- **Shops**: `live_shop.rs` becomes the general "ProjectNP shop": any number of shops by id, each
  with its own stock kind, period and items. The list and buy lines carry the shop id, and the
  limits and records stay as they are (`shop_purchase` is keyed by record id already).
- **NPCs**: `vendor_station()` becomes a general NPC spawner for `[[npc]]` entries, with the
  NPC's own variant row (part 4) instead of a retail one. `!content npc here` replaces
  `!liveshop vendor here` for placing them.

### 3. Client: one shop mod for every shop of ours

- `liveshop.lua` keys everything on the open shop's id (it already sends it), so any number of
  our shops work with no new hooks. The faction screen path (the first spike) is dropped.
- The mod asks the sim for the shop's definition (name, currency) with its stock, so a new shop
  needs no client change at all, as long as the NPC opens the general shop screen with our id.

### 4. Client data: new rows for our NPCs and shops

A new NPC needs rows the client reads from its own data tables: an NPC variant (look and name),
the NPC's data (its interaction opens shop `X`), the shop's data (name, price table id) and texts.
Two ways to get them to players:

- **A. New bundle edit kind `datasheet_rows`**: adds or replaces whole rows of a shipped
  `.datasheet`, checked against the entry's SHA-256 as the other edits are, and written into the
  override pak (we know the client loads changed data files from it). The bundle build makes the
  rows from part 1's TOML. This needs one launcher release, signed on Windows, and then
  every later NPC or shop is data only.
- **B. Repurpose unused retail rows through the remote config**: the datatable override lines
  change cells of rows that exist (a retired NPC variant's name and model, an unused shop's name),
  with no launcher release. Limited to rows retail left unused, and only if the client applies
  overrides to those table types (not yet checked: its parser may accept only some types).

The recommendation is **A**. B is a stopgap at most: it cannot add rows, and every new NPC would
spend a retail row.

### 5. Texts and icons

Names and texts go in as `loc_text` edits or our own `.loc.xml` (both exist). Icons go in as
`.dds` new files, made at build time from our images (as `projectnp-logo` does). The overhead
marker of an NPC is a column of its data row (to be found in part 4's research).

## Spike results (2026-12-18)

**Spike 1: the tables of a shop NPC.** The Catacombs vendor is four rows, all read by the client:

| Table | Row | Gives |
| --- | --- | --- |
| `javelindata_variations_npcs` (1360 rows) | `28010_CatacombStore` | model `.cdf`, name, four stand timelines, `NPCId` |
| an NPC data sheet (`quests/console/c80_holidays/javelindata_c80_npcs`) | `NPC_28010` | `GenericName`, `Title`, `ShopId`, `ConversationStateId1` |
| a conversation state sheet (`..._c80_conversationstates`) | `17_CatacombStore_00` | service `Open_Shop`, default dialogue |
| `javelindata_shopdata` (11 rows) | `CatacombsShop` | `ShopName`, `ShopIconSmall` (map, compass, marker), `Display*`, wallet, `ProgressionId` |

The sims read none of the NPC, conversation or shop rows: the client opens the shop itself. The
server needs only the variant's row number, which the NPC's variation state carries; a row we
append is row 1360 on both sides only if the server appends the same rows in the same order.

**Spike 2: extra rows from a pak.** A hand-placed `zz-projectnp-npcspike.pak` held the three
sheets, each with one row appended (a new variant with the Merchant model, a new NPC opening a new
shop, a new shop with another icon). The client loaded them: the NPC (spawned as `#1360`) showed
the new look, name and icon and opened the new shop with the live stock. **Observed.**

The datasheet layout needed for writing: a text cell's 4 value bytes repeat its string offset, a
number's are its `f32`, a boolean's `0`/`1`; header word 1 is the CRC-32 of the lower-case table
id, word 6 the string area's size, word 14 the body size; meta word 3 the row count. Appending a
row adds one row of cells and its strings at the end and updates those three counts; every other
row stays byte for byte (spike script `~/np-scratch/sheets/append.py` on the server).

**Left over:** the shop screen's rank list still read "Catacombs Delver": the spike shop reused
`ProgressionId = CatacombsShop`, and the list shows that progression's ranks. A shop of ours gets
its own progression id with one rank row (`CategoricalProgressionRankData`) whose name we choose,
or the client mod hides the rank list for a live stock.

## Unknowns to settle first (research spikes)

Settled: 1 and 2 (above). Open: 3.

1. Which client tables an NPC and its interaction read: variant, NPC data, conversation state,
   the shop id it opens, the overhead marker icon. Start from the Catacombs vendor's rows.
2. Whether the client takes a `.datasheet` with extra rows from the override pak, and whether
   the row order or a hash index must be kept.
3. Why the spawned vendor faces the player (most likely the NPC's own look-at behavior).

## Order of work

1. Spikes 1 and 2 (read-only research plus one test pak).
2. Edit kind `datasheet_row` in `nw-client-patch` (built 2026-12-18: `nw_formats::datasheet::
   append_row`, `nw_client_patch::datasheet_rows`, docs/client-patch.md "Data table rows"); a
   launcher release with it, before any served bundle uses it.
3. Content TOML: the design file kinds `npc_look`, `conversation_state`, `shop`, `shop_stock`
   and `npc_spawn` (built 2026-12-18, `crates/nw-design/src/own.rs`, `content/README.md` "Shops
   and NPCs"; the stocks and spawns go into `design.json`, `nw_world::own_content`). Checked
   against the real build: the spike's chain as design files passes `design --check`, and the
   added look merges at row 1360 of the NPC table, where the spike pak put it in the client.
   The bundle build reads them too (built 2026-12-18): a mod with `[design]`
   (`nw_client_patch::design_part`, docs/client-patch.md "Rows from the design files") turns
   each `add` of a client kind into a `datasheet_row` edit, in design set order. Checked with
   the same files: the bundle builds against the real sheets, and applied to them puts the look
   at row 1360, the NPC at row 13 of the c80 NPC sheet and the shop at row 11, every cell set.
   No such mod is enabled or served yet. Left: the sims read the stocks and spawns (step 4).
4. Generic shops in the sim and the client mod keyed by shop id (built 2026-12-18): the sims
   build one stock per `shop_stock` (fixed, daily or weekly) beside `[shop.live]` and place the
   `npc_spawn` NPCs of their level (`bins/sim/src/world/live_shop.rs`); the live shop mod 0.5.0
   names the shop in its purchase lines. Limited items of a design shop are kept per shop.
   Not yet tried in game.
5. Generic NPCs, then our first NPC: own name, look, icon, opening our own shop.
6. Take the live shop out of `CatacombsShop`, and `[shop.daily]` out of the config.
