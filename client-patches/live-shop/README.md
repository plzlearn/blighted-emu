# Live shop (client side)

A spike: a faction shop's screen shows a stock the server chooses, and changes it at each weekly
reset with no game update. The sim side is `bins/sim/src/world/live_shop.rs`, configured by the
`shop_stock` design files (`content/README.md`, "Shops and NPCs") and
`[shop.live]` in `edge.toml`. `<week>` is the stock's period: its daily or weekly reset, 0 for a
fixed stock.

This folder is a client mod (`docs/client-patch.md`, "Client mods").

| File | What it is |
| --- | --- |
| `mod.toml` | The mod: id, title, version, the server feature it needs, and its generator. |
| `liveshop.lua` | The module, shipped as `lyshineui/projectnp/liveshop.luac`. |
| `make_liveshop_toml.py` | The generator: writes the mod's part of the patch from your own client, and the vendor icon texture. |
| `art/vendor-icon.png` | Our vendors' shop icon (over their heads): `art/vendor-icon-source.webp` made transparent, with a glow like the game's vendor icons, 160 pixels. Shipped as `lyshineui/projectnp/liveshop/vendoricon.dds`. |
| `art/vendor-icon-first.webp` | The first icon, no longer used. |

## How it works

The faction vendors open the old world guild shop (`lyshineui/oldworldguilds/owguildshop.luac`),
not the general shop screen (`lyshineui/shop/shop.luac`, used by the seasonal and other shops).
`PopulateGuildShops` builds one list per faction from the rows of the price table
(`javelindata_itemcurrencyconversion`), keyed by the CRC-32 of the faction's progression id
(`Covenant`, `Marauder`, `Syndicate`), and grouped by rank (the tiers on screen). Everything
after that is plain Lua tables.

The mod hooks `OwGuildShop:UpdatePrices()` (`main/2`), which `OpenGuildShop` calls once it has
chosen the faction's list (`OpenGuildShop` itself makes closures, which the patch assembler
cannot write). The hook calls `LiveShop.UpdatingPrices` first. It:

- starts reading the sim's answers;
- takes over the screen's `OnPurchaseConfirmed` (its buy button reads it at click time);
- puts a stock it already knows into `guildShops[guildCRC]`, all in rank 0;
- sends `!liveshop list <guildCRC>`;
- with the live stock shown, prices only the game's own listings (the update asks the game for
  each listing's price by its conversion id) and makes the hook skip the shipped update.

If the module does not load, the hook saves the error to `ProjectNPLiveShopHook_<account>.json`
next to the game's settings (`%APPDATA%/AGS/New World/savedata`). The module keeps its own trace
there too (`ProjectNPLiveShopLog_<account>.json`), since the game's log drops `Debug.Log`.

The module sends its lines with `Channel.SendDirect` (from 0.8.0): with ProjectNP's native
extension in the game and its link up, they go on the extension's channel for mod lines and the
sim answers there (`bins/sim/src/world/extension.rs`); without it, they go as hidden chat, as
before. The lines are the same either way. With hidden chat, the sim answers on the hidden
channel (`client-patches/shared/hidden-channel.lua`):

- `[LiveShop] <serial> list <live> <shop> <week>|<slot>,<item>,<quantity>,<coins>,<limit>,<wait>,<cooldown>|...`.
  `limit` is `r` (repeatable), `t` (timed), `d` (daily), `w` (weekly) or `o` (once); `wait` is
  the seconds until this player may buy it, -1 for never; `cooldown` is a timed item's seconds
  between purchases, or a daily or weekly item's seconds until its reset. A rolled item (from
  0.6.0) adds `,<gear score>,<bound>,<perk>;<perk>...`: the listing's item card shows that gear
  score and those perks (`SetPerks` in `liveshop.lua`, from 0.7.0; the trace says how many the
  client took), and the purchase screen's description lists them with what they do.
  When the stock differs from the one shown, the module puts it in and opens the shop again. A
  shop of our own (its small icon is under `lyshineui/projectnp/`) shows an empty list until the
  first answer, not its base shop's (from 0.7.1).
- A purchase of one of our listings sends `!liveshop buy <shop> <week> <slot> <count>` (from 0.5.0;
  the shop as the list line named it, so each shop of the design files sells its own stock; the
  sim still takes the older line without `<shop>` as a `[shop.live]` purchase). The sim prices
  it as a shop purchase (coins out, items into the bag) and answers
  `[LiveShop] <serial> buy <ok> <week> <slot> <count>|<text>`. The purchase screen
  stays open with its button off ("Purchasing...") until that answer, or 8 seconds (from 0.7.0).
  The module then closes it and shows the game's purchase banner, or shows the refusal as a
  notification and keeps the screen. Every other listing goes through the game's
  own purchase.

**Restocks** (from 0.9.0): with the native extension, the sim pushes the live state topic
`liveshop` (`bins/sim/src/world/extension.rs`) when a stock turns over at a reset. An open shop
then asks for its stock again and shows the new one; a closed shop does so when it next opens,
as always. A game master's `!liveshop push` sends the topic again, to test it.

An item name becomes the client's item id as the CRC-32 of the name, exact or lower case,
whichever the static item data knows.

## Build and serve

```sh
just client-mod-enable live-shop
NW_GAME_DIR="/path/to/New World" just client-mods-build
```

The sim needs `[shop.live]` on, with `shops` naming the factions whose shop it takes over by
progression id (`Covenant`, `Marauder`, `Syndicate`): the sim matches the CRC the client sends.
With `game_masters_only` on, only game masters see the live stock. The sim logs every list
request ("live shop list asked", with the shop the client sent).

## Not known yet

- Whether the listings' coin price is in hundredths, as the sim's wallet keeps it.
- Whether the game's purchase confirmation needs anything a made-up listing lacks.
