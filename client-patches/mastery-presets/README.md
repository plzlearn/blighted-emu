# Weapon mastery presets (client side)

Three saved builds per weapon, switched and renamed in the mastery tree window. The sim side is
`bins/sim/src/world/presets.rs` and `bins/sim/src/world/progression.rs`; the names are stored in
`character_mastery_preset_name` (migration 5002).

This folder is a client mod (`docs/client-patch.md`, "Client mods").

| File | What it is |
| --- | --- |
| `mod.toml` | The mod: id, title, version, the server feature it needs, and its generator. |
| `masterypresets.lua` | The UI module, shipped to the client as `lyshineui/projectnp/masterypresets.luac`. |
| `make_presets_toml.py` | The generator: writes the mod's part of the patch description from your own client. |

The patch also changes one shipped function: `MasteryTreeWindow:UpdateRespecButton` calls the
module first. That function is the game's code, so it is not in this repository. At build time
`make_presets_toml.py` reads it from a disassembly of your install and writes the mod's part to
`local-data/client-patch/mods/mastery-presets/patch.toml`. That file holds the game's code, so
it stays in `local-data/` (git ignores that folder) and is never committed.

## Build and serve the bundle

The launcher applies the bundle that the server serves. The bundle is built from every enabled
mod. Sealing compiles the module, so it needs `luac5.1`; on Windows, run these steps in WSL.

```sh
just client-mod-enable mastery-presets
NW_GAME_DIR="/path/to/New World" just client-mods-build
```

Each build gives the bundle a higher serial, so the launcher applies the new one.

## How the module works

- **The hook.** The hook runs only after the function's shipped early return, and only while
  the window is visible. Loading the module earlier, while the character screen was still
  setting up, broke that screen.
- **Edited file sizes.** An edited script larger than the shipped one loads only because the
  launcher writes each edited file's new size into `assetcatalog_optimized.catalog`. Without
  that, the game reads the edited file cut off at its old length.
- **Talking to the sim.** The module sends `!preset ...` lines through the chat system. The
  sim answers on the group alert channel, which the chat window never shows. The module reads
  the answer from `Chat.GroupAlertMessage` in the data layer, then puts back what was there.
  This is the shared `client-patches/shared/hidden-channel.lua` (docs/client-patch.md,
  "Shared Lua").
- **Building from the game's parts.** The module builds everything by copying elements from
  canvases that are already loaded:
  - the respec button, for Apply and the pencil
  - the popup screen's frame, close X and scrim
  - the chat whisper box, for the name field
  - the skills screen's horizontal tab
- **Covering buttons.** Some copied parts lose the parent script that makes them respond (the
  close X, the tabs). The module covers each one with an invisible button of its own and
  passes the hover on to it.
- **Late styling.** A copied tab's script starts after the copy is made and resets the tab, so
  the module sets the tab's style again every time it redraws the tabs.
- **No tick.** The module's own tick never ran. Typing in the name box is checked through the
  box's own change and end-of-edit notifications instead.
