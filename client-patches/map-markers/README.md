# Map markers (client side)

Named markers on the world map. Each marker has a name (1 to 24 letters, digits, spaces and
`-_'.!?#&()+:`), one of 8 colours and one of 10 icons. A player keeps up to 50. The sim side is
`bins/sim/src/world/map_markers.rs`. Markers are saved with the progression in
`character_map_marker` (migration 0058).

This folder is a client mod (`docs/client-patch.md`, "Client mods").

| File | What it is |
| --- | --- |
| `mod.toml` | The mod: id, title, version, the server feature it needs, and its generator. |
| `mapmarkers.lua` | The module, shipped to the client as `lyshineui/undying/mapmarkers.luac`. |
| `make_markers_toml.py` | The generator: writes the mod's part of the patch description from your own client. |

The patch hooks two shipped functions of `lyshineui/worldmap/magicmap.luac`:

- `MagicMap:SetIsVisible` (`main/8`) calls `SetVisible` first. When the map opens, the module
  builds its button and popup and draws the markers. When the map closes, the popup closes.
- `MagicMap:MapRightClick` (`main/48`) calls `RightClick` first. When that returns true, the
  game's waypoint code is skipped.

Those functions are the game's code, so they are not in this repository. At build time
`make_markers_toml.py` reads them from a disassembly of your install. It refuses to write the
part if they do not start as expected (another client build). The part stays in
`local-data/client-patch/mods/map-markers/`.

## Build and serve

```sh
just client-mod-enable map-markers
NW_GAME_DIR="/path/to/New World" just client-mods-build
```

The sim must have migration 0058 and the `!marker` command, or the map shows no markers and
nothing saves.

## How it works

- **Using it.**
  1. Click **Add Marker** (bottom centre of the map), then right-click the map. The marker
     popup opens there instead of the waypoint being set.
  2. In the popup, give a name, pick a colour and an icon, and click Save.
  3. Right-click one of your markers to change it, delete it or set the waypoint on it. A
     right-click anywhere else sets the waypoint as always.
- **The icons.** Each marker is a copy of the markers layer's `IconPrototype`, given its data
  the way the layer's own `UpdateRegionLabels` gives a region's:
  - anchors from `WorldPositionToAnchors`;
  - the icon path, tinted with the colour;
  - the name as its label;
  - icon type `PersonalPin`.

  Each icon's own click area is turned off, so a right-click on it reaches `MapRightClick`.
  The module then finds the marker by the icon's viewport position.
- **Talking to the sim.** The module sends `!marker list|add|edit|del ...` lines through the
  chat system. The sim answers on the group alert channel, as for the presets. The list comes
  in pages of 10, asked for one after another 0.4 s apart through the game's `TimingUtils`
  timer: the client throttles rapid sends, and a module's own tick never ran.
- **The popup.** It is built from copies of the game's parts, as the presets' rename popup is:
  - the popup frame, scrim and X;
  - the chat whisper box;
  - buttons copied from the map canvas, so they press. The colour and icon choices are images
    with invisible buttons over them.
- **Positions.** Positions are world metres of the main map. A marker outside the shown map's
  bounds is not drawn.

## Not done yet

- The compass and the minimap do not show markers.
- Markers are per character, not shared with a group.
- The button's place, the popup's layout and the icon sizes are first guesses. They need a
  look in game.
