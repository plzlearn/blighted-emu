# Design files

This folder holds the team's changes to the game world, one TOML file per record. The game data
itself is never stored here. It comes from your own New World install. `just design` merges these
files over the client data and writes the files the servers read. The Apply button on the Studio
page of the admin site (`/studio`) does the same.

`todo.toml` at the root of this folder is the team's to-do list. It is not a design file, and
the loader skips it.

## A file

```toml
schema = 1
kind = "loot_table"        # what the file changes (table below)
action = "override"        # override | add | disable
id = "LT_EXAMPLE"          # the record id; also the file name: LT_EXAMPLE.toml
max_roll = 50              # the fields to set
```

- `override` sets the named fields of the client record with this id. The other fields keep
  their client values.
- `add` makes a new record. To start from a client record, set `base = "<id>"` and name only
  the fields you change. Without `base`, the file must hold every required field of the row.
- `disable` removes the client record. It takes no fields.

Only `add` takes `base`. Two files of one kind (and one level) cannot use the same id.

Field names are the snake_case names of the row structs in `crates/nw-content/src/generated/`.
Do not set the id field of the row: `id` gives it. Do not copy client values into a file. Name
only what you change.

## Kinds and folders

| `kind` | Folder | Client data | Id |
|---|---|---|---|
| `item` | `items/` | `MasterItemDefinitions` | `ItemID` |
| `weapon` | `items/weapons/` | `WeaponItemDefinitions` | `WeaponID` |
| `armor` | `items/armor/` | `ArmorItemDefinitions` | `WeaponID` |
| `consumable` | `items/consumables/` | `ConsumableItemDefinitions` | `ConsumableID` |
| `perk` | `perks/` | `PerkData` | `PerkID` |
| `loot_table` | `loot/tables/` | `LootTablesData` | `LootTableID` |
| `mob` | `mobs/` | `VitalsBaseData` (also its `loot_table_id`, `loot_drop_chance`, `loot_tags`) | `VitalsID` |
| `npc` | `npcs/types/` | `NPCData` | `NPCId` |
| `objective` | `quests/` | `Objectives` | `ObjectiveID` |
| `objective_task` | `quests/tasks/` | `ObjectiveTasks` | `TaskID` |
| `spawn_point` | `spawns/<map>/` | creature spawn points of a world file | point key |
| `npc_point` | `npcs/<map>/` | NPC points of a world file | point key |
| `ai_profile` | `ai/` | (own) a behaviour and brain numbers | profile id |
| `path` | `paths/<map>/` | (own) a patrol path of one level | path id |
| `spawn_group` | `spawns/<map>/` | (own) new mob spawns of one level | group id |
| `script` | `scripts/<map>/` | (own) a visual block script of one level | script id |
| `event` | `events/<map>/` | (own) waves of mobs a GM starts | event id |
| `npc_look` | `npcs/looks/` | `VariationData`, table `NPC` only (model, name, NPC row) | `VariantID` |
| `conversation_state` | `npcs/conversations/` | `ConversationStateData` | `ConversationStateId` |
| `shop` | `shops/` | `ShopData` | `ShopId` |
| `shop_stock` | `shops/stock/` | (own) what one shop sells, and how its stock changes | shop id |
| `npc_spawn` | `npcs/spawns/<map>/` | (own) an NPC look placed on one level | spawn id |

A kind with `<map>` in its folder names its level with `map`, and the file goes in the folder
of that level. The other kinds take no `map`.

## Spawn and NPC points

A retail point has no id of its own, so it gets a point key: `<type id>_<x>_<y>_<z>`. Each
coordinate is rounded to 0.1 m, and a second or later point with the same key gets `_2`, `_3`,
and so on. To find the key of a mob spawn, turn on "Mob spawns" on the Map page of the admin
site, zoom in, and click the spawn. The status line then shows its design key. NPC points are
not on the map yet.

```toml
schema = 1
kind = "spawn_point"
action = "override"
id = "123456789_100.0_200.0_30.5"
map = "newworld_vitaeeterna"
level = 30
```

A `spawn_point` file takes `vitals_id` and `category_id` (text ids), `level` (1 to 65) and
`position` (`[x, y, z]` in metres). An `npc_point` file takes `npc_id`, `faction_type` (0 to
255) and `position`. You can change or disable a point, but you cannot add one. New spawns come
from spawn groups.

## AI profiles, paths and spawn groups

These three kinds have no client record, so their action is always `add`.

```toml
# ai/gate_guard.toml: every number is optional.
schema = 1
kind = "ai_profile"
action = "add"
id = "gate_guard"
behaviour = "guard"        # wander (default) | guard | patrol | idle
sight_m = 25.0
speed_mps = 4.0
respawn_ms = 60000
```

- `wander`: walks near its spawn and attacks a player in sight.
- `guard`: stands at its spawn, attacks a player in sight, then goes back.
- `patrol`: walks its `path`, attacks a player in sight, then goes back to where it left the path.
- `idle`: stands at its spawn and fights only a player who hits it.

The other numbers are `wander_radius_m`, `leash_radius_m`, `attack_interval_ms`,
`wake_radius_m`, `wander_pause_ms` and `attack_reach_m`. A number that is not set keeps the
value of the mob's own behaviour tree. When `respawn_ms` is not set, the sim uses its `[combat]`
value `mob_respawn_ms`. The check accepts `wake_radius_m`, `wander_pause_ms` and
`attack_reach_m`, but the sim does not use them yet. It logs a warning and leaves them out.

```toml
# paths/newworld_vitaeeterna/gate_walk.toml
schema = 1
kind = "path"
action = "add"
id = "gate_walk"
map = "newworld_vitaeeterna"
points = [[100.0, 200.0, 30.0], [140.0, 200.0, 30.0]]
waits_ms = [3000, 0]       # optional: the wait at each point
mode = "back_and_forth"    # loop (default) | back_and_forth | once

# spawns/newworld_vitaeeterna/gate_wolves.toml
schema = 1
kind = "spawn_group"
action = "add"
id = "gate_wolves"
map = "newworld_vitaeeterna"
vitals = "Wolf_Alpha"      # a VitalsBaseData id
level = 20
points = [[100.0, 205.0, 30.0], [102.0, 207.0, 30.0]]
ai_profile = "gate_guard"  # optional
path = "gate_walk"         # optional: a path of the same level
```

A `spawn_point` file can also set `ai_profile` and `path`. The profile and the path must be
`add` files of this folder, and the path must be of the same level. The spawns of a spawn group
get the keys `<group id>_1`, `<group id>_2`, and so on.

## Scripts and events

Make scripts with the script editor (`/scripts`). It writes the form below. A script has nodes
and links. A node has an `id`, a `block`, the editor place `x` and `y`, and the values of its
block. A link goes from an output of one node to another node. A condition has the outputs
`true` and `false`. Every other block has the output `next`.

```toml
# scripts/newworld_vitaeeterna/gate_greeting.toml
schema = 1
kind = "script"
action = "add"
id = "gate_greeting"
map = "newworld_vitaeeterna"

[[nodes]]
id = "enter"
block = "player_enters_area"
x = 40
y = 60
center = [100.0, 200.0, 30.0]
radius_m = 15.0

[[nodes]]
id = "gift"
block = "give_item"
x = 260
y = 60
item = "FlintT1"

[[links]]
from = "enter"
output = "next"
to = "gift"
```

The blocks are:

- Triggers: `player_enters_area`, `player_leaves_area`, `mob_dies`, `timer`, `quest_done`,
  `event_starts`.
- Conditions: `random_chance`, `has_item`, `quest_state`, `flag_is`, `mobs_alive`.
- Actions: `spawn_mobs`, `despawn_mobs`, `give_item`, `start_quest`, `set_flag`, `start_event`.
- Flow: `wait`.

The check refuses a script with any of these problems:

- It has no trigger.
- Two nodes use the same id, or a node names an unknown block.
- A value is missing, has the wrong type, or is not a value of the block.
- A link names an unknown node or an output that the block does not have.
- A link goes into a trigger, or nothing links into a node that is not a trigger.
- A loop has no `wait`.
- The `event` of an `event_starts` or `start_event` node is not an event file of the same level.

```toml
# events/newworld_vitaeeterna/town_invasion.toml
schema = 1
kind = "event"
action = "add"
id = "town_invasion"
map = "newworld_vitaeeterna"
end_after_ms = 600000      # optional
end_when_cleared = true    # optional: ends when every wave is dead

[[waves]]
vitals = "Wolf_Alpha"
level = 20
count = 5
delay_ms = 0               # optional
offset = [0.0, 0.0, 0.0]   # optional: from the point the GM picks
```

An event needs at least one wave. A wave takes `level` 1 to 65 and `count` 1 to 50.

The scripts and events go into `game-data/design.json` of the build folder
(`local-data/content/<build>/`), beside the merged bundle. The sims read it at start.

## Shops and NPCs

A shop NPC of our own takes five files. Each `add` copies a client record with `base` and names
only what differs. The ids below are examples.

```toml
# npcs/looks/NP_Vendor.toml: the model and the name over its head.
schema = 1
kind = "npc_look"
action = "add"
id = "NP_Vendor"
base = "28010_CatacombStore"       # the Catacombs vendor
npc_id = "NPC_NP_Vendor"
name = "Vendor Name"
character_definition = "Objects/Characters/npc/supernatural/Merchant/Merchant.cdf"

# npcs/types/NPC_NP_Vendor.toml: the NPC row, with its talk and its shop.
schema = 1
kind = "npc"
action = "add"
id = "NPC_NP_Vendor"
base = "NPC_28010"
generic_name = "Vendor Name"
title = "Vendor Title"
shop_id = "NP_Shop"

# shops/NP_Shop.toml: the shop screen's name, icon and wallet.
schema = 1
kind = "shop"
action = "add"
id = "NP_Shop"
base = "CatacombsShop"
shop_name = "Shop Name"
shop_icon_small = 'lyshineui/projectnp/liveshop/vendoricon.dds'   # the live-shop mod ships it

# shops/stock/NP_Shop.toml: what it sells. The id is the shop's id.
schema = 1
kind = "shop_stock"
action = "add"
id = "NP_Shop"
visible_to = "game_masters"        # everyone (default) | game_masters
rotation = "weekly"                # fixed | daily | weekly
count = 2                          # items on sale per day or week; left out: every item
seed = 1                           # optional: another seed gives other picks and rolls
# For tests only: a short week and day (minutes, up to 10080) in place of the game's resets.
# test_clock = { week_minutes = 20, day_minutes = 5 }

[[items]]
item = "MinorMastery_LoggingXP"    # an ItemID
price = 10                         # coins per purchase
quantity = 1                       # optional, default 1
limit = "timed"                    # repeatable (default) | timed | daily | weekly | once
cooldown_minutes = 1440            # only, and always, with timed

[[items]]
item = "HoldingRuneT2"
price = 15
limit = "once"

[[items]]
roll = "NP_Sword"                  # in place of `item`: rolled gear; the name marks its purchases
bases = ["1hLongswordDropT5"]      # 1 to 100 ItemIDs; each week or day picks one
gear_score = 700                   # 1 to 1000, kept over the item's own maximum
perks = 5                          # 0 to 5: the base's fixed perks, then its perk buckets
bind_on_pickup = true              # default false
price = 35000
limit = "weekly"

[[items]]
pick = "NP_Rare"                   # in place of `item`: one of several; the name marks its purchases
# 1 to 500 ItemIDs (furniture too); each week or day picks one, by weight (1 to 1000, default 1)
one_of = ["Item_A", { item = "Item_B", weight = 3 }]
chance_percent = 10                # 1 to 100, on any item: the chance a week or day sells it
price = 50000
limit = "weekly"

# npcs/spawns/newworld_vitaeeterna/np_vendor.toml: where it stands.
schema = 1
kind = "npc_spawn"
action = "add"
id = "np_vendor"
map = "newworld_vitaeeterna"
look = "NP_Vendor"
position = [9234.5, 2754.1, 76.2]
yaw = 180                          # degrees, optional
```

- An `npc_look` can only name rows of the NPC variation table. An added look goes at the end of
  that table, because the sims name a look by its row number. Added looks take their rows in
  id order, so renaming one can move the others.
- Talking to an NPC runs the conversation states of its NPC row. `17_CatacombStore_00`, the
  Catacombs vendor's, opens its shop, but speaks the Catacombs vendor's line in its voice. For
  a line of your own, add a `conversation_state` with that base and a plain-text
  `default_dialogue` (no voice plays), and name it in the NPC's
  `conversation_state_id = { "1" = "..." }`.
- The general shop screen lists a live stock under one rank, "Wares" (the live-shop mod), in
  place of the base shop's ranks.
- A `limit` counts each player's purchases on their own: `timed` once per `cooldown_minutes`,
  `daily` and `weekly` once until the game's next reset (or the stock's `test_clock`), `once`
  once ever.
- A rolled item (`roll`) is made once per period, the same for every player: its base, and its
  perks from the base's perk buckets, follow from the stock's `seed`, the period and the roll's
  name. A fixed stock keeps one roll for good. The check names any base the game data lacks.
- An item with `chance_percent` is missing from the shop in the other periods. The chance and the
  pick are the same for every player. Put such an item last, so the others keep their places.
- The check names any shop, item or look that neither the client data nor a design file has.
- The stocks and spawns go into `game-data/design.json` too.
- The client needs the looks, NPCs, conversation states and shops too. A client mod with
  `[design]` turns their `add` files into rows of the client's tables (`docs/client-patch.md`,
  "Rows from the design files"). The base of such a row must be a client record.

The sims read the stocks and the NPCs of their level at start (`restart-world`). A stock is
sold through the live shop client mod (`client-patches/live-shop`, 0.5.0 or later), which shows
it on the screen of the shop with the stocks id. `[shop.live]` of `edge.toml` still works beside
them, for its shops that no `shop_stock` names.

## Checks

- `just check` runs on any PC and needs no game. Its tests check the files of this folder: the
  file format, the folders, the field names and the values.
- `just check-design` needs `just bundle` and `just world` first. It also checks every id
  against the client data. Apply on the Studio page runs this check first and writes nothing
  when it finds an error.
