# Territory standing choices (client side)

At each territory standing level the game offers a reward card for some of the territory
bonuses, and the player picks one. The shipped client offers only the bonuses that the
standing rank lists: 3 paid ones and "buy a house". The ranks take turns between two
fixed groups, so a player cannot, say, put every point into storage. This mod offers every
territory bonus each time. A bonus that is at its most points is left out.

The sim side is `spend_territory_point` in `bins/sim/src/world/progression.rs`. It takes any
territory bonus at any rank and caps each one at its `MaxLevel`.

This folder is a client mod (`docs/client-patch.md`, "Client mods").

| File | What it is |
| --- | --- |
| `mod.toml` | The mod: id, title, version, the server feature it needs, and its part. |
| `patch.toml` | The part: the new module and the edit of the shipped function. |
| `territorychoices.lua` | The UI module, shipped to the client as `lyshineui/projectnp/territorychoices.luac`. |
| `territorychoices_test.lua` | Tests of the module with the game's buses stubbed (not shipped). |

The patch replaces one shipped function, `TerritoryBonusPopup:UpdateAvailableRewards` (function
`main/8` of `lyshineui/territory/territorystanding/territorybonuspopup.luac`), with a call to
the module. It passes the function's upvalue 0, the popup's `TerritoryDataHandler`. The patch
tool cannot write back the shipped body, because it holds a `CLOSURE`. So the part holds no
game code and is committed. When the module's own path fails, the module shows the rank's own
rewards, as the shipped function did.

Run the tests in WSL from the repository root:

```sh
lua5.1 client-patches/territory-standing-choices/territorychoices_test.lua
```

## Build and serve the bundle

The mod needs the sim of the same change: an older sim caps each bonus at 14 points and does
not know `!territorypoint`, so off-rank picks spend nothing.

```sh
just client-mod-enable territory-standing-choices
NW_GAME_DIR="/path/to/New World" just client-mods-build
```

## How the client picks the offers

- The rank table (`javelindata_territory_standing.datasheet`, `CategoricalProgressionRankData`)
  lists four bonuses per rank in `AvailableProgressionPoint1` to `4`. The executable reads that
  row in `ProgressionPointRequestBus.GetAvailableProgressionPointsData(player,
  crc(territory), true)`. It returns `{ id, upgradeValue, canUpgrade }` per bonus.
  `TerritoryDataHandler:ProgressionPointsToRewards` turns those into cards. The popup cloned 4
  cards in one row.
- The value on a card (`upgradeValue`) comes from the executable. It is in no datasheet.

## How the module works

- **Every bonus.** The module goes through the 10 `PoolCategory` `Territory` rows of
  `ProgressionPointData` in a fixed order (storage first), so a bonus keeps its place.
- **Values.** A bonus that the rank lists gets the shipped entry, value included. For the
  others the module asks `ProgressionPointRequestBus.GetUiProgressionPointData`, which
  answers for one bonus. Its arguments are not documented, so the module first tries each
  argument order on a bonus the rank lists. It uses an order only when the answer equals the
  shipped entry. When no order matches, those cards show the bonus without the
  "(now → next)" value.
- **Matching.** Entries are matched by their `territoryBonusCategory`, from
  `GetStaticProgressionPointData`, not by comparing `Crc32` objects.
- **Caps.** A bonus whose entry says it cannot take a point, while the standing rank is high
  enough, is at its most points and is left out (a bought house, for example). A bonus that
  needs a higher rank stays greyed, with the shipped "Standing Level N is needed" tooltip.
  When the client gives no entry for a bonus, the module cannot see its cap, and the sim
  refuses a bonus at its `MaxLevel`. The table's caps (97 to 102) are above the points a
  player gets from the ranks, so in practice only the house reaches its cap.
- **The first house.** The shipped conversion shows only the house card while the player
  owns no house and may buy one (it uses no point). The module keeps that.
- **Layout.** Up to 5 cards sit in one row, as shipped. More go in two rows (10 give 5 and 5).
  The module scales the rewards area, not the cards, so everything fits: the cards' own hover
  and pick animations tween the cards' scale. Two rows start at the top of the area and may
  reach 120 pixels below it (reaching above ran into the popup's header).
- **Picks.** `TerritoryDataHandler:RedeemTerritoryReward` sends
  `RequestSpendTerritoryStandingPoint`, and the executable drops that request without a word
  for a bonus the rank does not list (live 2026-12-13: such picks never reached the sim). The
  module wraps that method: a bonus the rank lists goes the shipped way. Any other goes as the
  hidden line `!territorypoint <territory> <bonus>` (`client-patches/shared/hidden-channel.lua`),
  which the sim spends like a 4040 (`bins/sim/src/world/territory_choices.rs`). The popup is
  told the pick went, as the shipped method tells it, and refreshes from the state update.
- **More cards.** The popup clones 4 cards when it opens. The module clones the rest the first
  time it needs them, and the popup's shutdown destroys them with the others. A copied card's
  script starts after the copy is made, so the first layout waits a moment.
