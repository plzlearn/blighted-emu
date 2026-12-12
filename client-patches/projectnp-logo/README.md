# Project NP logo (client side)

Shows the Project NP logo in place of the game's logo on the attract screen, the first screen
of the main menu ("Press any button to continue"). No server side.

This folder is a client mod (`docs/client-patch.md`, "Client mods").

| File | What it is |
| --- | --- |
| `mod.toml` | The mod: id, title, version and its generator. |
| `projectnp-logo.png` | The logo, our own artwork (1254 x 1254, with transparency). |
| `logo_image.py` | Turns the PNG into the game's texture format (plain Python, no packages). |
| `make_logo_toml.py` | The generator: writes the mod's part of the patch description from your own client. |

## How it works

The attract screen is the canvas `lyshineui/main menu/legalscreen.dynamicuicanvas`. Its logo is
the image element `AttractScreenV2Logo` (1216 x 652, the texture
`lyshineui/images/frontend/newworldlogo.dds`). The mod leaves that texture alone and:

- ships our logo as the new file `lyshineui/projectnp/projectnp/logo.dds`. The launcher adds the
  new path to `assetcatalog_optimized.catalog`, so the game finds it;
- makes `AttractScreenV2Logo` a 480 x 480 square around the same point (`canvas_offsets`),
  since our logo is square;
- hooks the start of `LegalScreen:SetScreenCoverVisible` (`main/31` of `legalscreen.luac`).
  `SetAttractScreenVisible` calls it just before it shows the screen, and the hook sets the
  element's sprite to our logo (`UiImageBus.Event.SetSpritePathname`).
  `SetAttractScreenVisible` itself makes closures, which the assembler cannot write.

The hooked function is the game's code, so it is not in this repository. At build time
`make_logo_toml.py` reads it from a disassembly of your install and writes the mod's part, with
the texture, to `local-data/client-patch/mods/projectnp-logo/`. Never commit those files.

## The texture

`logo_image.py` crops the PNG to what it draws, centres that on a square, scales it down with
premultiplied alpha in linear light (no dark fringe on the edges), and compresses it to BC3
with sRGB colour in the DDS layout of the game's UI images (no mip maps). The generator
converts again only when the PNG or the size changes.

The texture is 512 x 512 (256 KiB); the element is 480 pixels tall at 1080p. A bundle holds
each file base64'd twice (about 1.8 times its size) and is capped at 8 MiB. To try another
size: `python3 logo_image.py projectnp-logo.png /tmp/logo.dds 512`, and `TEXTURE_SIZE` in
`make_logo_toml.py`.

## Build and serve

```sh
just client-mod-enable projectnp-logo
NW_GAME_DIR="/path/to/New World" just client-mods-build
```
