# Equip load guide

The inventory's equip load tooltip (hover the equip load next to the character) tells the
player which armor makes which load, so they need not work it out piece by piece:

- the description names the limits: under 13.0 is Light, under 23.0 Medium, 23.0 and up Heavy,
  and says that weapons do not count;
- the Light section names the heaviest combinations that stay Light (medium chest with the rest
  light, and so on);
- the Medium section does the same for Medium, with a round or kite shield.

The tooltip already reaches the bottom of a 1440p screen, so the combinations are one short
paragraph per load, without their weights (a list of each ran off the screen, seen live).

Only the English text changes (`localization/en-us/inventory.loc.xml`, keys
`inv_equipLoadTooltip`, `inv_equipLoadFastTooltip`, `inv_equipLoadNormalTooltip`); other
languages keep the shipped text. `patch.toml` notes the weights and limits the combinations come
from. It needs no server feature.

## Piece weights

| | Head, hands, feet | Legs | Chest |
| --- | --- | --- | --- |
| Light | 1.51 | 2.01 | 3.52 |
| Medium | 2.68 | 3.57 | 6.24 |
| Heavy | 4.74 | 6.32 | 11.06 |

Shields: round 2.72, kite 5.45, tower 11.00. A full light set weighs 10.06, a full medium set
17.84. A few artifacts change their own weight (`crates/nw-content/src/equip_load.rs`); the
tooltip ignores them.
