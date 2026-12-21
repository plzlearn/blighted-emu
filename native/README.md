# Native client extension

A library (`projectnp_native.dll`) that the patched game copy loads at its start, so that client
mods can call native code. It is a separate Cargo workspace: it builds only for Windows x64 and
needs `unsafe`, which the main workspace forbids. Players get it from the launcher when the
server offers a signed release (`docs/launcher.md`, "Native extension"); the installer below is
for a test on one PC.

What this first proof does, for game build 25810808:

- checks the bytes of every game function it uses. If one differs, it changes nothing;
- hooks the main loop function and logs how often it runs;
- adds the global Lua table `ProjectNP` to each script context: `Version()`, `Frames()` and
  `Log(text)`. Lua numbers are doubles in this build. The game makes one context for each UI
  canvas (60 in the first five minutes) and frees it with the canvas, so a `lua_State` must never
  be kept and used later: version 0.1.0 did that in a self-check and crashed the game;
- logs why the client counts a rollback of its own character (`src/rollback.rs`): the prediction
  and the server state of each one, action mismatches the game did not count, every change of the
  game's rollback switch with its caller, both sides' movement around a position gap over 0.25 m,
  and a summary every ten seconds. It only reads;
- talks with the sim on the game's own connection (`src/net.rs`, packets in
  `crates/nw-extension`). Lua: `Connected()` (1 or 0), `Send(channel, text)` (1 when it goes out)
  and `Receive(channel, after)`, which gives the number and text of the next message after message
  `after` (0 at first). It says hello every ten seconds, so the server side must be live **before**
  this is installed: a gateway without it closes the connection at a hello. An empty file
  `net-test` beside the log starts a test of 10,000 echoes at the first answer;
- writes `%LOCALAPPDATA%\ProjectNP\native.log`, new at each start of the game.

## Build and test

```powershell
cd native
cargo build --release --workspace
$env:PROJECTNP_GAME_EXE = "<game>\Bin64\NewWorld.exe"
cargo test --release --test game_lua -- --ignored --exact the_table_works_in_the_games_own_lua
cargo test --release --test game_net -- --ignored
```

That test maps the game program without starting it, hooks it, and runs the table in the game's
own Lua. `game_net` sends and receives through the game's own
buffer pool, buffers, send queue and checksum code. `the_stub_loads_the_library` runs the loader stub of a patched copy
(`PROJECTNP_PATCHED_EXE`, a copy the installer changed).

## Try it in the game

With the game closed, from `native`:

```powershell
.\target\x86_64-pc-windows-msvc\release\projectnp-native-installer.exe install "<game>\Bin64" .\target\x86_64-pc-windows-msvc\release\projectnp_native.dll
```

Then start the game from the launcher as usual. `remove "<game>\Bin64"` undoes it exactly. The
installer changes only the launcher's `BlightedNewWorld.exe` (one call at the entry point, and a
76-byte stub in padding) and keeps its modified time, so the launcher does not build it again. A
launcher update with new exe patches does, which also takes the extension out.
