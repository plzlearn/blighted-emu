# Smooth gather bar (client side)

The gather card's progress ring (`lyshineui/hud/unifiedinteractcard/unifiedinteractcard.luac`)
fills in one of two ways:

- **Smooth.** `OnAmountChanged` (`main/29`) takes `timeRemaining / totalTime` from the
  executable's gatherable data and calls `UpdateCircleProgress` (`main/30`), which sets the
  fill. The executable works those times out from the gather's amount and the efficiency the
  sim sends (`m_gatherEfficiency`; tested live 2026-12-16 with `!gathersend 3`, which made the
  ring run three times faster for tool and hand gathers).
- **Per hit.** Two gathering types are listed in `gatheringImpactTypes` (crc 2281620754 → 3,
  crc 635267670 → 2.08), set in the card's init. For them `UpdateCircleProgress` only stores
  the percent, and `OnMomentOfImpact` (`main/28`) moves the ring one step per tool hit, timed
  by the swing animation. A node then breaks part way through a swing, and the ring is off by
  a varying amount (live 2026-12-16: hand gathers matched, tool gathers usually missed).

This mod makes every gather use the smooth way. `UpdateCircleProgress` always sets the fill,
and `OnMomentOfImpact` does nothing. Both edits replace the whole shipped function with our own
body, so `patch.toml` holds no game code and is committed.

The card's end (`main/8`) still plays the tail tween of an impact type on hiding. It tweens
the tail to the last percent, which this mod keeps current, so it is left alone.

`UIFeatures.g_uiEnableNewGatherTimer` is no way to get this: off, it hides the whole ring.

## The gather's speed

The mod also shows the speed of the running gather below the ring, as `2.45x`: the
efficiency the sim times the gather with (tool, tradeskill, perks, effects and the territory
gathering bonus). The card's own data cannot give it: its times are real seconds with the
speed already in them, so the sim tells it.

- The sim sends `[Gather] 2.45` on the hidden channel (`client-patches/shared/hidden-channel.lua`)
  at each gather start (`gather_speed_line` in `bins/sim/src/world/gathering.rs`).
- `gatherspeed.lua` (shipped as `lyshineui/projectnp/gatherspeed.luac`) reads those lines.
  The patched `UpdateCircleProgress` calls `Speed.Update(card, percent)` after it sets the
  fill. A remaining fill that jumps up is a new gather. The speed goes in the card's
  `TimerText` (the old ring's timer, unused under the new one) when the line is of this
  gather: it came at most 2 s before the gather was seen to start, or after. A chest sends no
  line, so it shows none. The shipped `OnGatheringEnd` (`main/26`) hides the text again.
  The text sits in the ring's middle, where it overlapped the ring (live 2026-12-16: a tree at
  6.55x), so the module moves it below the ring once per card: its Y plus half the ring's
  height and half its own, plus 2 (40 and 16 when the layout gives no height).
  It also gets the game's UI font (`UIStyle.FONT_STYLE_NIMBUS_SEMIBOLD`: Nimbus semibold, tan,
  drop shadow) at the size the text had.
- A pak that loads after the mods' `undying-patch.pak` and ships its own
  `assetcatalog_optimized.catalog` (the winter test pak, `zz-projectnp-wintertest.pak`) wins
  with its catalog. Built from an older bundle, it does not list `gatherspeed.luac`, and the
  game then answers `RequireScript` with "has not been registered with the Asset Database".
  Rebuild that catalog on the installed bundle after a bundle changes a new file's size or adds
  one.

| File | What it is |
| --- | --- |
| `mod.toml` | The mod. |
| `patch.toml` | The part: the module and the edits of the two shipped functions. |
| `gatherspeed.lua` | The speed module. |
| `gatherspeed_test.lua` | Its tests with the game's buses stubbed (not shipped). |

Run the tests in WSL from the repository root:

```sh
lua5.1 client-patches/smooth-gather-bar/gatherspeed_test.lua
```

## Build and serve the bundle

```sh
just client-mod-enable smooth-gather-bar
NW_GAME_DIR="/path/to/New World" just client-mods-build
```
