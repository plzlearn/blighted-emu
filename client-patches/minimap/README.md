# Minimap

A minimap on the HUD, drawn from the world map's own tiles:

- **Shape:** circle or square.
- **Rotation:** north up (the player arrow turns), or rotating with the camera (the map turns,
  the arrow points up). An **N** on the edge shows where north is.
- **Size:** 120 to 400 pixels.
- **Range:** 50 to 600 metres from the player to the edge.
- **Show:** on or off.
- **Position:** moved in the game's HUD editor like any other HUD module.

Hidden in dungeons, arenas and other game modes: only the open world's tiles are known.

## Using it

1. `just client-mod-enable minimap`, then `just client-mods-build`, then restart the launcher.
2. The settings are on the **Gameplay** page of the game's settings, in a **Minimap** section
   under the map's own setting. Changes apply at once.
3. To move it: enter HUD edit mode on a custom layout, drag the **Minimap** frame, save.

No server side: the settings are saved on the player's PC.

## How it works

Two hooks, written by `make_minimap_toml.py` from your own client:

- **The compass's `UpdateShowIcons`** (`lyshineui/compass/compass.luac` `main/3`). It runs
  when the compass starts and on game mode changes, and calls `Minimap.CompassReady(compass)`
  first. The minimap is built in the compass's canvas, the HUD canvas that already takes part
  in the HUD editor. The map markers mod hooks the compass's `main/2`; the build merges the two.
- **The options screen's `SpawnList`** (`lyshineui/options/options.luac` `main/14`). It runs
  once a settings page, before the page's rows spawn, and calls `Minimap.OptionsSpawnList`
  first. For the Gameplay page the module adds its rows to the page's row table, so the game
  spawns them as its own rows (same look, focus and controller handling).

The details:

- **Tiles.** The world map's tiles are
  `LyShineUI/WorldTiles/NewWorld_VitaeEterna/map_L<l>_Y<row>_X<col>.png`
  (`lyshineui/worldmap/maptile.luac`). Level `l` (1 to 7) shows `0.25 * 2^(l-1)` metres a
  pixel. Its tiles are 1024 px and `256 * 2^(l-1)` metres, named by their south-west corner in
  256 m steps; row 0 is the south edge. The minimap picks the level nearest its own scale and
  places up to 16 tile images around the player, loaded with `SetSpritePathnameIfExists`.
- **Building.** Everything is a copy of a compass element: `PoiBg` for images, `PoiName` for
  the N, `Mask` for the shape. The mask's sprite is the game's
  `lyshineui/images/common/circle_64x64.dds` for a circle and none (a plain rectangle) for a
  square. The arrow is the world map's `lyshineui/images/map/icon/player.dds`.
- **Following the player.** Data observers on `Hud.LocalPlayer.Position` and
  `Hud.LocalPlayer.PlayerHeading` (radians), as the compass uses. `HEADING_SIGN` in the module
  flips the turn should it go the wrong way.
- **The HUD editor.** A game HUD module is editable because its canvas holds a
  `HudLayoutElementDraggable`; nothing lists the modules. The minimap carries a copy of the
  compass's one, named `ProjectNPMinimap` with `SetElementName`. In edit mode the copy shows its
  frame and drags the minimap; on drag end the game writes `{x, y}` to
  `Hud.ActiveLayout.ProjectNPMinimap`, and saving the layout saves the whole table in the custom
  layout file. The module watches that node and applies it with `ScriptedEntityTweener:Set`,
  as `hudlayoutelement.luac` does. Only custom layouts are editable; on the presets the minimap
  sits at its default place, the top right.
- **Settings.** The options page and the compass are separate canvases, each running its own
  copy of the module.
  - The options page keeps the settings in `OptionsDataBus.SaveJson(json, "ProjectNPMinimap")`,
    the store the HUD editor uses for custom layouts.
  - It tells the compass's copy through the shared hidden channel:
    `[Minimap] <n> set <key> <value>`.
  - The compass's copy reads the file with `LoadJson` when it starts.
- **Option rows.** The game's toggle and slider rows read their value from a data node under
  `Hud.LocalPlayer.Options`. The module makes its own nodes (`ProjectNP.Minimap.*`) before the
  rows spawn. Should the data layer refuse a node the game never declared, the section falls
  back to **Change** buttons that step through the values and say the new settings in a
  notification.

## Not done yet

- **Untested in game:** the heading sign, the mask taking the circle sprite, the draggable copy
  and the option rows' data nodes are all unverified.
- **Other worlds:** dungeons, arenas, expeditions and Outpost Rush have their own tile folders
  (listed in `magicmap.luac`), but the module does not know which one the player is in.
- **Icons on the map:** custom markers, group members, waypoints and points of interest.
- **HUD editor extras:** a scale slider in the editor's element window, and Reset HUD putting
  the minimap back. The editor shows its name as typed rather than localized.
- **Zoom keys:** changing the range without opening the settings.
