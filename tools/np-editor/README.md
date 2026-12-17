# np-editor: the ProjectNP map editor

A desktop app that shows the New World levels in 3D, read straight from the game's own paks, and
edits their capitals: the placements of buildings, camps and other slices. It draws the ground,
the water and the capitals of one region, and the meshes of its buildings, props, trees and
stones. Edits are saved as an area folder that packs into a pak for the game client.

## Running it

```
cd tools/np-editor
cargo run -- --game-dir "C:\path\to\New World"
```

The first build takes several minutes, because it compiles the 3D engine (Bevy). The game folder
is remembered, so later runs need no arguments. `NW_GAME_DIR` also works.

The editor is not a member of the repository's workspace. It has its own `Cargo.lock`, and its own
Rust version in `rust-toolchain.toml` (Bevy 0.20 needs Rust 1.97.1 or newer, the workspace stays on
1.95). `rustup` installs that version by itself the first time. The server build never compiles
this folder.

## What it shows

- **Ground**: the region's heightmap, under the game's own picture of the region's ground (the
  macro color map that the region's terrain material names, about one meter a pixel, with the
  material's tint). It shows roads, shores, rock and grass, and is soft up close. A region the
  game has no picture for (most dungeons) is colored by height and steepness.
- **Water**: the squares of the region's water tree, at their own heights.
- **Meshes**: the meshes of the slices the region's capitals place: buildings, ruins, camps.
- **Props**: the region's baked prop chunks (`region.chunks`): rocks and cliffs, fences, clutter.
- **Nature**: the region's scattered trees, bushes, plants and stones (`region.distribution`,
  with the meshes of each variant from `region.slicedata`). A region scatters about a hundred
  thousand of them, so they are drawn in the game's lower-detail copies away from the camera:
  the best within about 90 m, then coarser at 200 m and 420 m.

  All three are drawn with the diffuse texture and the color of their materials. They load
  around the camera, out to the **Mesh range**, and the line under it counts how many of the
  region's meshes are drawn (hover it for the count of each kind).
- **Capitals**: every placement of the region's `*.capitals.json` files, as its footprint on the
  ground and a marker line. They come in three kinds, each with its own box under **Show**:
  - **Slices** (blue): placed by hand, such as buildings, camps and prop groups.
  - **Spawners** (green): generated point spawners (`CoatGen\...`), off at start.
  - **Plots** (orange): claimed ground with no slice of its own, off at start.

Not drawn yet:

- what a slice spawns later in the game (loot containers, ore, plants that grow, creatures);
- the ground's detail textures: a region blends up to 65 terrain materials through splat maps
  (`*_splat.dds` beside the region material), which is what makes the ground sharp up close;
- mesh variants of a capital (`variantName`);
- whatever `region.vegetation` holds (a large file per region, not looked into yet), and the far
  stand-ins of `impostors.json`;
- every texture but the diffuse one, which is read at 512 pixels at most; buildings and props are
  always drawn in their best copy;
- fog and light volumes, collision shapes and shadow-only surfaces, on purpose.

A slice may name a mesh the game no longer has (about 1,100 times in region 4,1 of the main
level). The game shows nothing there, and so does the editor; the log counts them.

Paks are read in the game's order, so an override pak such as `zz-*.pak` replaces a stock file
here as it does in the client. The selection panel names the pak a capital comes from.

## Editing

The capitals of the shown region can be moved, turned, scaled, deleted, copied and added.

- **Select** a capital with a click on its footprint or on its row in the list.
- **Move** it by dragging it in the view: it slides over the ground and keeps its height above
  it. The arrow keys and Page Up and Page Down nudge it.
- **Turn** it with `[` and `]`.
- The **selection panel** has the same values as number fields to drag or type: position, height
  above the ground, turn and scale. **To ground** puts the capital on the ground, **Revert**
  puts a changed capital back as it was read.
- **Delete** removes it, **Copy** (Ctrl+D) puts a copy beside it.
- **Add** (the second tab of the left panel) lists every slice that some capital of the level
  places, each variant on its own. Choose one, then click the ground. The new capital takes its
  footprint and its other values from a capital of the game that places the same slice.
- **Undo** and **Redo** (Ctrl+Z, Ctrl+Y) step through every change since the region was shown.

A capital that was edited is drawn where the edit puts it, with its meshes.

### Areas

Edits are saved into an **area**: a folder of changed and new world files, in the game's own
formats and at the game's own paths. Open one with the **Area** button or `--area <folder>`; the
folder is made if it is not there, and it is remembered. A good place is `local-data/areas/<name>`
in the repository.

- **Save** (Ctrl+S) writes the capital files that have changes. A changed stock file is written
  whole, and differs from the stock file only in the lines that were edited. New capitals go to
  a capital file of the area's own, `capitals/np_<area>/np_<area>.capitals.json` in the region.
- The editor reads the area over the paks, so the next start shows what was saved.
- **Pack** saves, then writes the area as `zz-projectnp-<area>.pak` into the game's `assets`
  folder. The client reads that pak after the stock paks at its next start.
- The editor asks before unsaved changes are dropped: when another region or level is chosen,
  and when the window is closed.

What editing does not do yet:

- Only capitals are edited: not the ground, the scattered trees and stones, or the prop chunks.
- A new capital can only place a slice that some capital of the level already places.
- The `.metadata` and `.chunks` files beside a stock capital file are not rewritten when its
  capitals change.
- The server does not read areas: it knows nothing of a moved or added capital until
  `content-tool` learns to read an area over the paks.
- The launcher cannot send an area pak to players yet.

## Controls

| Input | Action |
|---|---|
| Hold right mouse button | Look around |
| W A S D | Move |
| Q, E | Down, up |
| Shift, Alt | Fast, slow |
| Mouse wheel, `+`, `-` | Change the speed (a key press is a factor of 1.5) |
| Left click on a footprint | Select the capital |
| Drag the selected capital | Move it over the ground |
| `[`, `]` | Turn the selected capital (5 degrees; Shift 45, Alt 1) |
| Arrow keys, Page Up, Page Down | Nudge it east, west, north, south, up, down (0.25 m; Shift 2 m, Alt 0.05 m) |
| Delete | Delete the selected capital |
| Ctrl+D | Copy the selected capital |
| Ctrl+Z, Ctrl+Y | Undo, redo |
| Ctrl+S | Save into the area folder |
| Esc | Stop a drag or a placement, or clear the selection |

The camera's speed is on the status line and is remembered between runs.

The status line shows the ground point under the pointer in world meters, the same numbers the
game master command `!tp` takes. **Copy !tp** in the selection panel copies that command for the
selected capital.

## Options

```
--game-dir <folder>     The New World folder
--level <name>          The level to show
--region <x>,<y>        The region to show, by its place in the level's grid
--camera <x>,<y>,<z>    Where the camera starts, in world meters (needs --look-at)
--look-at <x>,<y>,<z>   The point the camera starts looking at
--screenshot <file>     Save a picture of the first region shown, then quit
--click <x>,<y>         Act as a pointer that clicks at this window point
--area <folder>         The area folder to edit (default: the one used last)
--do <steps>            Run edit steps once the region is shown, separated by semicolons
--mesh-range <meters>   How far from the camera meshes are drawn (100 to 2000)
--hide <layers>         Start with these layers off, by comma: ground, water, meshes, props,
                        nature, slices, names
```

`--screenshot`, `--click` and `--do` are the editor's self-check: they draw a known place, edit
it and save what is on screen, with no one at the mouse. `--do` is also a way to repeat an edit.
Its steps:

```
select <text>            Select the first capital whose slice name, file or id holds the text
move <e>,<n>,<up>        Move the selected capital by meters
moveto <x>,<y>           Move it over the ground to a world point
turn <degrees>           Turn it, counterclockwise seen from above
scale <factor>           Set its scale
duplicate, delete        Copy it, delete it
add <slice> <x>,<y>      Place a slice of the Add list at a world point
undo, redo, save         As the buttons
pak <file>               Save, and pack the area into this file
click <x>,<y>            Click at a window point with a stand-in pointer
drag <x>,<y> <x>,<y>     Drag with it from one window point to another
dragto <x>,<y>           Drag the selected capital with it to a world point
region <x>,<y>           Show another region
answer save|discard|cancel   Answer the question about unsaved changes
show add|capitals|area   Show the Add list, the capital list or the area window
quit                     Close the editor, dropping unsaved changes
```

These print what the game holds and quit, without opening a window:

```
--list-levels              The levels and their regions
--find <text>              The game files whose path holds this text
--extract <path> --to <file>  Write one game file to disk
--slice-info <slice>       The meshes a slice shows, with their places
--mesh-info <mesh>         What a mesh file holds, and its material
--mesh-survey <text>       Read every mesh whose path holds this text and count the failures
--meshes-near <x>,<y>,<r>  With --level and --region: the meshes within r meters of a point
--region-info             With --level and --region: what the distribution and chunks place,
                          and whether its capital files write back byte for byte
--stream-dump <path>      The element tree of a slice or another ObjectStream file
```

## Code map

| File | What it holds |
|---|---|
| `src/pak_dir.rs` | A quick reader of pak directories and entries |
| `src/game_data.rs` | The index of every game file, and the levels and regions found |
| `src/catalog.rs` | The asset catalog: which file an asset id names |
| `src/slice.rs` | Slices: the meshes they place, through the slices they spawn |
| `src/slice_data.rs` | A region's slice data and chunk lists |
| `src/distribution.rs` | A region's distribution: its scattered trees and stones |
| `src/mesh.rs` | Mesh files (`.cgf` with `.cgfheap`) |
| `src/material.rs` | Material files (`.mtl`) |
| `src/texture.rs` | Textures (`.dds` with their split larger sizes) |
| `src/models.rs` | Finding a region's meshes and drawing those near the camera |
| `src/commands.rs` | The commands that print and quit |
| `src/region.rs` | One loaded region: ground, water, capitals |
| `src/terrain.rs` | Heights, the ray test, and the ground mesh data |
| `src/ground.rs` | The game's picture of a region's ground, and its tint |
| `src/water.rs` | The water tree reader |
| `src/capitals.rs` | Capitals with their footprints |
| `src/scene.rs` | The capitals while they are edited: undo, redo, the files a save writes, the Add list |
| `src/area.rs` | The area folder, capital files as text, and the pak writer |
| `src/edit.rs` | What the pointer, the keys and the buttons do; saving and packing |
| `src/script.rs` | The steps of `--do` |
| `src/view.rs` | Game and engine axes, screen points and world rays |
| `src/app.rs` | Editor state, loading, drawing |
| `src/camera.rs` | The fly camera |
| `src/ui.rs` | The panels |

Tests: `cargo test`. They need no game install.
