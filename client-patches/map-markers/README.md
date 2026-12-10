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
  builds its menu and popup and draws the markers. When the map closes, both close.
- `MagicMap:MapRightClick` (`main/48`) calls `RightClick` first. When that returns true, the
  game's waypoint code is skipped (the module opened its menu).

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
  1. Right-click the map. A menu opens at the cursor with **Ping** and **Add Custom Marker**.
     Ping does what a right-click did before: it sets the waypoint there.
  2. Add Custom Marker opens the popup. Give a name, pick a colour and an icon, and click
     Save. Under the name box a red line says why a name is refused.
  3. Right-click one of your markers: the menu's second choice is **Edit Marker**, which opens
     the popup to change it, delete it or set the waypoint on it.
  4. A right-click on the waypoint itself still removes it, without the menu, and a
     spectator's right-click is the game's.
  5. A marker's name shows only while the cursor is on it. The **Custom Markers** checkbox,
     at the end of the map's Filters pane under its own header, shows or hides all of them.
     Hidden markers take no right-clicks, and adding or changing one shows them again. The
     choice lasts until the game restarts.
- **The icons.** Each marker is a copy of the markers layer's `IconPrototype`, given its data
  the way the layer's own `UpdateRegionLabels` gives a region's:
  - anchors from `WorldPositionToAnchors`;
  - the icon path, tinted with the colour;
  - the name as its label;
  - icon type `PersonalPin`.

  Each icon's own click area is turned off, so a right-click on it reaches `MapRightClick`.
  The module then finds the marker by the icon's viewport position.

  The label is hidden by clearing the icon's `isLabelValid` and turning off its
  `LabelParent`, because the icon's own zoom handler turns `LabelParent` back on from
  `isLabelValid`. Every 0.1 s while the map is open, the module turns on the label of the
  marker under the cursor.
- **Talking to the sim.** The module sends `!marker list|add|edit|del ...` lines through the
  chat system. The sim answers on the group alert channel, as for the presets. The list comes
  in pages of 10, asked for one after another 0.4 s apart through the game's `TimingUtils`
  timer: the client throttles rapid sends, and a module's own tick never ran.
- **The Filters pane row.** The pane (`mapfilterspanel.luac`) lays out copies of
  `FiltersListItem` in the `FiltersList` column, under headers such as
  `InfluenceHeaderContainer`. The module adds a copy of that header (renamed Custom Markers)
  and of that row, made in the map's own canvas so the checkbox presses. It then sets the
  row's checkbox callback to its own: once at once, and again 0.3 s later in case the copy's
  own script sets its callback when it starts. Each time the map opens, the two are moved to
  the end of the list. If the pane's elements are not found, a Custom Markers button at the
  bottom centre does the same.
- **The name check.** It runs on the name box's change events and also every 0.2 s while the
  popup is open, because the events alone did not update it in game. Save refuses a bad name
  with a notification saying why.
- **The popup and the menu.** They are built from copies of the game's parts, as the presets'
  rename popup is:
  - the popup frame, scrim and X;
  - the chat whisper box;
  - buttons copied from the map canvas, so they press. The colour and icon choices are images
    with invisible buttons over them.
- **Positions.** Positions are world metres of the main map. A marker outside the shown map's
  bounds is not drawn.

## Not done yet

- The compass and the minimap do not show markers.
- Markers are per character, not shared with a group.
- The menu's look, the popup's layout and the icon sizes are first guesses. They need a look
  in game.
