# Map routes (client side)

Routes on the world map and the minimap, for node runs, chest runs and the like. A route is:

- a name (1 to 24 letters, digits, spaces and `-_'.!?#&()+:`, as a marker's);
- one of the map markers' 8 colours;
- whether its last waypoint joins its first (Loop);
- whether it is drawn;
- up to 100 waypoints, in order, each a plain dot or one of the map markers' 10 icons (chest,
  ore, herb and so on).

A player keeps up to 20 routes. Routes can be shared with other players. The sim side is
`bins/sim/src/world/map_routes.rs`. Routes are saved with the progression in
`character_map_route` (migrations 0059 and 0060).

This folder is a client mod (`docs/client-patch.md`, "Client mods").

| File | What it is |
| --- | --- |
| `mod.toml` | The mod: id, title, version, the server feature it needs, and its part. |
| `patch.toml` | The part: only our module. It holds no game code, so it is committed. |
| `maproutes.lua` | The module, shipped to the client as `lyshineui/projectnp/maproutes.luac`. |

## It needs the map markers and the minimap mods

Two mods cannot hook the same shipped function. The map markers mod already hooks the three
that routes need: the map's `SetIsVisible`, its `MapRightClick`, and the compass's
`CacheAnimations`. So routes hooks nothing itself. The map markers module hands each call on
to `RequireScript("LyShineUI.ProjectNP.MapRoutes")` when it is in the bundle:

- On the map's open and close: `Routes.SetVisible`.
- On a right-click: `Routes.RightClick`, first. When that returns true (a route is being
  edited), the markers' menu and the game's waypoint stay away.
- When the compass starts: `Routes.CompassReady`.

The minimap draws `Routes.MinimapLines()` in its rotor, as it draws the custom markers. Without
the minimap mod, routes show on the world map only.

## Build and serve

```sh
just client-mod-enable map-markers
just client-mod-enable minimap
just client-mod-enable map-routes
NW_GAME_DIR="/path/to/New World" just client-mods-build
```

The sim must have migrations 0059 and 0060 and the `!route` command, or the panel stays at "Loading
your routes..." and nothing saves.

## Using it

1. **The panel.** Open the map and press the **Routes** tab in the side bar on the left,
   between the Wars and Filters tabs (a line through four dots). The panel slides out where the
   game's panels do. As with theirs, its < diamond or another tab closes it; pressing its tab
   again does not. It lists your routes, 7 a page: a route's name, then its buttons:
   - **Show/Hide**;
   - **Edit**;
   - **Share**;
   - **Delete**, which turns into **Sure?** for 4 s; a second press deletes the route.

   Routes other players shared with you come first, with **Accept** and **Decline**.
2. **A new route.** Press **New Route**. The panel gives way to the edit bar at the top. The
   new route is named Route 1, Route 2 and so on. Edit mode works the same for a new route and
   an old one:
   - A right-click on the map adds a waypoint at the end.
   - A right-click on a waypoint opens a menu:
     - **Move**: your next right-click puts it there.
     - **Insert After**: your next right-clicks add waypoints after it. Insert After on the
       last waypoint adds at the end again.
     - **Use Picked Icon**: gives it the icon picked in the bar.
     - **Remove**.
   - **The bar** has the colours, **Rename** (a popup with a name box), **Loop**, **Undo**,
     **Save** and **Cancel**, and a row of icons: new waypoints get the one picked (a dot at
     first).
   - **Saving:** nothing reaches the sim before Save. Cancel, or closing the map, drops the
     changes.
3. **Sharing.** Press **Share** on a row. The popup lists your group's members as buttons,
   and has a box for any other player's name. The other player must be on the same sim.
   - They get a notification, as long as the map markers mod is installed (see "Two copies").
   - The route shows at the top of their panel. Accepting adds a copy to their own routes.
   - An offer they have not answered is lost when they log out or change sims.
4. **Drawing.**
   - **The world map:** each shown route is drawn as lines through its waypoints, with a dot
     on each and a bigger dot on the first. A waypoint with an icon shows the icon over its dot.
   - **Edit mode:** the route being edited has bigger dots. The waypoint picked with the menu,
     Move or Insert After is white.
   - **The minimap:** the same lines, 3 pixels wide. They turn with the map and are cut by its
     circle or square, as the tiles are. Waypoint icons show there too, upright, under the
     minimap's other icons.

## How it works

- **Talking to the sim.** The module sends `!route ...` lines through the chat system, and
  reads the `[Route]` answers on the group alert channel through the shared
  `client-patches/shared/hidden-channel.lua`. `map_routes.rs` documents the lines.
  - **Throttling:** the client throttles rapid sends, so lines go out from a queue, one every
    0.9 s, which leaves room for the map markers' lines. On the first map open the routes ask
    2.5 s after the markers. A request with no answer is sent again.
  - **Chunks:** a chat line is at most 256 characters, so Save sends a route's waypoints in
    parts of 12 (`!route pts <id> <start> x,y[,icon] ...`), each after the last is answered.
    A part with no answer is sent again (up to 3 times); sending it twice is harmless, since
    the sim cuts the route back to the part's start. A part the sim refuses because one
    before it was lost starts the save over once. A new route gets its id first
    (`!route new`).
  - **Loading:** the list comes 10 routes a page, without waypoints. Each route's waypoints
    are then asked for, 50 an answer (`!route get`).
- **Two copies.** The map's script and the compass's each load the module in their own Lua
  environment (see the map markers README). Both load the routes and read every answer:
  - The map's copy draws on the map and does the editing.
  - The compass's copy is the one the minimap reads, since the minimap runs in the compass's
    canvas.

  Only the copy that sent a line says the answer's text. Only the compass's copy says that a
  route was shared, because it runs from login. When a copy sees a route change that it did
  not make, it asks for that route's waypoints again 1.5 s later.
- **The side bar tab.** A copy of the Wars tab (the game's own map menu button, so it looks
  and presses like the others), put between Wars and Filters. Its icon is drawn (four dots and
  three lines in the button's icon colours), as the game has no route icon and a stretched map
  icon looks blurred. The button takes `SetSelected()` and `SetUnselected()`; it skips its hover
  end while selected, so closing also fades its hover glow. The game lays the side bar out
  in `MapMenu:UpdateButtons()`, 96 pixels a tab; while the map is open the module checks every
  0.15 s that Filters sits one step below our tab, and moves them back when not.
  - **Opening:** the tab sends the map's own `DynamicBus.Map.Broadcast.OnShowPanel` with a type
    of ours, so the game's panels close and their tabs let go. The panel listens on the same bus
    (as the game's panels do) and closes when another type is shown.
  - **Closing:** the panel also closes when one of the game's panels turns on (checked with the
    tab's position), in case the bus does not reach it.
  - **The look:** the panel takes the Territories panel's place, size and pivot, and copies of
    its background (`FrameMultiBg`, set to the side panel style as the game's panels set
    theirs), title, text, divider, overlay and < diamond. It sits before the side bar among
    their parent's children, so the tabs and their badges show over it.
  - **The slide:** in from x -600 over 0.3 s and out again, as `TerritoryStandingsPane`
    does. The game's panel fades out in 0.2 s; ours has no fader, so it slides out in 0.2 s.
- **Lines on the world map.** They sit in an invisible container that is the markers layer's
  first child, so the map's icons show over them.
  - **Placement:** each line is a plain image anchored at its middle (the layer's
    `WorldPositionToAnchors`), as long as the distance between its ends, and turned along it.
    Each dot is a copy of the game's `circle_64x64.dds`.
  - **Zoom:** the container's size and zoom are measured with two invisible points at its top
    corners. While the map is open they are checked every 0.15 s, and everything is placed
    again when they change, so lines and dots keep their pixel width at any zoom.
  - **Clicks:** a right-click within 22 pixels of a waypoint picks it.
- **Lines on the minimap.** Each segment is cut to a square around the player (Liang-Barsky),
  then drawn the same way in the minimap's rotor: under the icons, turned with the map, cut by
  the mask.
- **Typing.** Only the Rename and Share popups have text boxes. They turn on
  `SetActionmapsForTextInput` while open, so hotkeys do not fire while you type. The edit bar
  has none, so the map's keys still work while you edit.

## Not done yet

- **Untested in game:**
  - the layout (the side bar tab, the panel, the edit bar and the menu);
  - the line rotation sign;
  - the zoom measurement;
  - the minimap lines.

  Check them at 1920x1080 as well as ultrawide.
- **Dragging:** waypoints are moved with Move, not by dragging, because dragging on the map
  pans it.
- **Sharing across sims:** sharing reaches players on the same sim only.
- **Other worlds:** the minimap's lines are for the open world only, like its tiles.
