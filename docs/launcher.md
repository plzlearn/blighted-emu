# The launcher: install, client interface update, test world and releases

The player launcher is `bins/launcher`, the Project NP launcher (`ProjectNPLauncher`). Its window
is a web page (`bins/launcher/ui`) in a Tauri shell. The Rust part logs in, applies the server's
client interface update, starts the game and reads the news. The page only shows what Rust sends
and calls Rust for each button. How the launcher starts the patched game is in
[client-patch.md](client-patch.md).

It is the BlightedEmu launcher with Project NP's changes (see [Credits](#credits)). At its first
start, with no saved server yet, it connects to the community server it ships with,
`jebs.world:8443` (`DEFAULT_SERVER` in `bins/launcher/src/server.rs`). Players can add other
servers (for example `example.org` or `example.org:8443`); each is saved and the selected one is
used at each start. Sign-up and login are the server's: a user name and password, or Discord, as
the server's `[auth] mode` says. Before each start the launcher makes or refreshes the patched
game copy `BlightedNewWorld.exe` next to `NewWorld.exe` (`bins/launcher/src/patch_client.rs`, the
Rust port of `scripts/patch-client.py`; [client-patch.md](client-patch.md)) and starts it.

## Install

| System | File | What to do |
|---|---|---|
| Windows | the setup file (`..._x64-setup.exe`) | Run it once. It installs for the current user only (no admin prompt). Windows 10 and 11 already have the web view it needs. |
| Linux | the AppImage | Make it executable (`chmod +x`) and run it. |

The setup file has no paid code-signing certificate, so on the first install Windows shows
"Windows protected your PC". Click "More info", then "Run anyway".

The launcher keeps its settings in a folder of its own
(`<user config folder>/projectnp-launcher/settings.json`). It never reads or writes the settings
of the upstream BlightedEmu launcher (`blighted-launcher`), so saved servers and logins of that
launcher do not carry over.

## Client interface update

Before each game start the launcher asks the server for its signed interface bundle
(`GET /launcher/client-patch`, `bins/launcher/src/client_patch.rs`). The bundle holds our own
edits (Lua, canvas and text changes, our own scripts, texts and textures), never game files. The
launcher checks its Ed25519 signature, and when the bundle is new, or the game files changed
since it was applied, writes the edited entries into the override pak next to the game's paks
(`<install>/assets/undying-patch.pak`, `nw_client_patch::PATCH_PAK_NAME`). The game's own paks
are never changed; deleting that file (and `projectnp-patch.state.json` next to it) makes the
game stock again. An older bundle than the applied one is ignored.

A failure never stops the start: the status line says "Interface update not applied" and why,
and the game starts as it is. A bundle of a new serial adds "Project NP interface update
`<serial>` is applied." to the status line.

The launcher takes a bundle only when it is signed by the key in
`bins/launcher/src/client_patch.rs`, `CLIENT_PATCH_PUBLIC_KEY_HEX` (the 64 hex digits that
`projectnp-client-patch public-key` prints): the key of the server's
`local-data/client-patch/test.key`. Bundles must be sealed with that key; a new key needs a new
launcher release. With an empty key, a release build fetches and applies nothing.

On the server, edge-http serves the file named by `[launcher] client_patch` in `edge.toml`
(commented example in `config/edge.toml`). It reads the file at each request, so a new bundle
needs no restart. With no `client_patch`, or a missing file or one over 8 MiB
(`MAX_CLIENT_PATCH_BYTES`), the answer is `404` and the launcher applies nothing. How mods are
made, merged and sealed is in [client-patch.md](client-patch.md#client-mods).

## A local test world (debug builds)

A debug build of the launcher takes two developer settings that a release build ignores, so
nothing on a player's PC can send a release launcher to another server at start or make it
accept another signing key:

- The environment variable `PROJECTNP_SERVER` names a server the launcher connects to at start,
  instead of the selected saved server. Any valid server address is taken, for example
  `projectnp.test:8443`. Once it connects it is saved and selected like a typed server.
- `dev-client-patch-key.txt` in the settings folder (next to `settings.json`): its first
  non-empty line is the public key of a test signing key (64 hex digits, from
  `projectnp-client-patch public-key`). Bundles signed with that key are applied; without the
  file, the built-in key is used.

```powershell
cargo build -p launcher
$env:PROJECTNP_SERVER = "projectnp.test:8443"; .\target\debug\ProjectNPLauncher.exe
```

The launcher checks the server's certificate against the trust store of the system. A test world
with a certificate of its own certificate authority needs that authority in the Windows store
(Current User, Trusted Root Certification Authorities), and `login.<domain>` and `game.<domain>`
must resolve to the server, for example with lines in the Windows hosts file.

## Updates

A release build checks for a newer launcher at each start. It reads
`https://login.jebs.world:8443/launcher/update/latest.json` (the `plugins.updater` endpoint in
`tauri.conf.json`), which edge-http serves from the folder named by `[launcher] update_dir` in
`edge.toml` (commented example in `config/edge.toml`). A newer version shows a pop-up whose
"Update now" downloads the installer, checks its signature against the minisign `pubkey` in
`tauri.conf.json`, installs it without questions (`installMode` `passive`) and opens the new
launcher. While the game runs, "Update now" is off, because on Windows the game's network calls
pass through the launcher. A failed check stays quiet. Debug builds do not check
(`UPDATES_ENABLED` in `bins/launcher/src/updates.rs`). The launcher never asks the upstream
GitHub releases and trusts no upstream key.

edge-http serves only plain file names in that folder itself (letters, digits, `.`, `-`, `_`,
no leading dot), each at most 256 MiB, and reads them at each request, so a new release needs no
restart. With no `update_dir`, every update address answers `404` and launchers find nothing.

The update signing key is `local-data/launcher-signing/updater.key` on the Windows checkout
(made with `cargo tauri signer generate`, no password; never in git). Keep a copy somewhere
safe: launchers that are already out there take only updates signed with it. If it is lost,
every player has to install a new launcher by hand.

## Releases

On Windows, raise `version` in `bins/launcher/Cargo.toml`, then:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\launcher-release.ps1 -Notes "- What changed"
```

`scripts/launcher-release.ps1` builds the installer with `cargo tauri build --bundles nsis`,
signed with the update key, and writes `local-data/launcher-release/<version>/`:
`ProjectNP_<version>_x64-setup.exe`, its `.sig` and `latest.json`. It prints the `scp` commands
that copy them to the server's `update_dir` (`local-data/launcher-update`); copy the installer
first and `latest.json` last. The same installer is the file to give new players.

The upstream release workflow (`.github/workflows/launcher-release.yml`) and
`scripts/launcher-release-manifest.py` publish the upstream launcher to GitHub with the upstream
key; Project NP does not use them.

## Building

On Windows:

```powershell
cargo build -p launcher --release
```

That makes `target\release\ProjectNPLauncher.exe` with the page built in. A debug build
(`cargo build -p launcher`) takes the test world settings above.

The Linux build needs WebKitGTK 4.1 (`libwebkit2gtk-4.1-dev`). The installer and AppImage need
the Tauri command (`cargo install tauri-cli --version 2.12.4 --locked`):

```bash
cd bins/launcher && cargo tauri build --no-bundle
```

The icons in `bins/launcher/icons` and the page logo `ui/img/logo.png` are cut from
`bins/launcher/resources/projectnp-logo.png` by `resources/make-icons.ps1`
(`powershell -NoProfile -ExecutionPolicy Bypass -File make-icons.ps1 -Launcher <bins\launcher>`).

## Credits

Based on the BlightedEmu launcher (GPL-3.0-or-later):
https://github.com/BlightedEmu/blighted-emu

`bins/launcher` is a modified version of `bins/launcher` of that repository and stays under the
same licence, GPL-3.0-or-later. The licence header of each file is kept. What Project NP changed:

- Name, colours, logo and icons ("Project NP"; program `ProjectNPLauncher`; identifier
  `org.projectnp.launcher`; settings folder `projectnp-launcher`). The window has a full-size
  backdrop (the featured news post's picture, or the bundled Nighthaven picture), the news page
  shows that post large, the others as picture cards, and a reader pop-up with the whole post.
  News pictures are kept at 1600 px wide.
- The signed client interface update is applied before each game start (above).
- Debug builds take a test world server and a test signing key (above).
- Updates come from our own server, signed with our own key (above); a first start connects to
  the server the launcher ships with.
