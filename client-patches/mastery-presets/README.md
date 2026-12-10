# Weapon mastery presets (client side)

Three saved builds per weapon, switched and renamed in the mastery tree window. The sim side is
`bins/sim/src/world/presets.rs` and `bins/sim/src/world/progression.rs`; the names are stored in
`character_mastery_preset_name` (migration 0057).

| File | What it is |
| --- | --- |
| `masterypresets.lua` | The UI module, shipped to the client as `lyshineui/undying/masterypresets.luac`. |
| `make_presets_toml.py` | Writes the patch description (`presets.toml`) from your own client. |

The patch also changes one shipped function: `MasteryTreeWindow:UpdateRespecButton` calls the
module first. That function is the game's code, so it is not in this repository.
`make_presets_toml.py` reads it from your install and writes `presets.toml`. That file holds
the game's code, so keep it in `local-data/` (git ignores that folder) and never commit it.

## Build and serve the bundle

The launcher applies the bundle that the server serves (`docs/client-patch.md`). Sealing
compiles the module, so it needs `luac5.1`; on Windows, run these steps in WSL.

```sh
cargo build --release -p nw-client-patch
assets="/path/to/New World/assets"
target/release/undying-client-patch lua "$assets" DataStrm-part3.pak \
  lyshineui/skills/masterytreewindow.luac > local-data/client-patch/masterytreewindow.txt
python3 client-patches/mastery-presets/make_presets_toml.py \
  local-data/client-patch/masterytreewindow.txt local-data/client-patch/presets.toml 1
target/release/undying-client-patch seal local-data/client-patch/presets.toml "$assets" \
  local-data/client-patch/test.key local-data/client-patch/bundle.json
```

Raise the serial (the last argument of `make_presets_toml.py`) for each bundle you serve, so
the launcher applies the new one.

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
