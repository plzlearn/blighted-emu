// SPDX-License-Identifier: GPL-3.0-or-later
//! The owner's tool for client interface bundles.
//!
//! ```text
//! projectnp-client-patch keygen <key-file>
//! projectnp-client-patch public-key <key-file>
//! projectnp-client-patch seal <description.toml> <assets-dir> <key-file> <bundle-out>
//! projectnp-client-patch diff <assets-dir> <pak> <entry>
//! projectnp-client-patch find <assets-dir> <entry-path-text>
//! projectnp-client-patch loc <assets-dir> <pak> <loc-entry> <key-or-text>
//! projectnp-client-patch mods list <mods-dir> <mods-config>
//! projectnp-client-patch mods enable|disable <mods-dir> <mods-config> <mod-id>
//! projectnp-client-patch mods build <mods-dir> <mods-config> <assets-dir> <key-file> <bundle-out>
//! projectnp-client-patch seasonal recipe <event-pak> <source-root> <game-root> <schedule> <pak-name> <app> <depot> <manifest> <key-file> <recipe-out>
//! projectnp-client-patch seasonal build <recipe> <key-file> <source-root> <install-root> <cache-dir> <pak-out>
//! ```
//!
//! `seal` reads the description, checks every edit against the real files in `<assets-dir>` (the
//! game's `assets` folder, only read), signs the result and writes the bundle the server serves
//! from `[launcher] client_patch`. `diff` shows what an applied bundle changed in one entry, by
//! comparing `<pak>` with `undying-patch.pak` in the same folder. `mods build` makes the bundle
//! from every enabled mod (`client-patches/<mod>/`, docs/client-patch.md "Client mods").

use std::path::Path;
use std::process::ExitCode;

use nw_client_patch::builder::{
    build_in, diff_entry, keygen, parse_description, public_key_of, read_entry, read_key,
};
use nw_client_patch::mods;
use nw_client_patch::{Manifest, PATCH_PAK_NAME, open_bundle, seal};

const USAGE: &str = "usage:
  projectnp-client-patch keygen <key-file>
  projectnp-client-patch public-key <key-file>
  projectnp-client-patch seal <description.toml> <assets-dir> <key-file> <bundle-out>
  projectnp-client-patch diff <assets-dir> <pak> <entry>
  projectnp-client-patch find <assets-dir> <entry-path-text>
  projectnp-client-patch loc <assets-dir> <pak> <loc-entry> <key-or-text>
  projectnp-client-patch extract <assets-dir> <pak> <entry> <out-file>
  projectnp-client-patch lua <assets-dir> <pak> <script.luac>
  projectnp-client-patch canvas <assets-dir> <pak> <canvas.dynamicuicanvas>
  projectnp-client-patch catalog <assets-dir> <path> [+<new-path>...]
  projectnp-client-patch mods list <mods-dir> <mods-config>
  projectnp-client-patch mods enable|disable <mods-dir> <mods-config> <mod-id>
  projectnp-client-patch mods build <mods-dir> <mods-config> <assets-dir> <key-file> <bundle-out>
  projectnp-client-patch seasonal recipe <event-pak> <source-root> <game-root> <schedule> <pak-name> <app> <depot> <manifest> <key-file> <recipe-out>
  projectnp-client-patch seasonal build <recipe> <key-file> <source-root> <install-root> <cache-dir> <pak-out>

catalog: looks paths up as the game does (path map, then record); +<new-path> first adds that
path to a copy of the catalog (as the launcher does for a bundle's new files) and checks that
every listed asset is still found.

mods build: runs each enabled mod's generator against <assets-dir>, refuses mods that change the
same thing, merges them into <mods-config folder>/bundle.toml and seals one bundle whose serial
is above the one in <bundle-out>.

seasonal recipe: makes the signed recipe that rebuilds <event-pak> on a player's PC from the older
build Steam downloads (<source-root>, app/depot/manifest) and today's game (<game-root>), with a
serial above the one in <recipe-out>. seasonal build: does what the launcher does with it.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match words.as_slice() {
        ["keygen", key] => keygen(Path::new(key))
            .map(|public| println!("{}", hex::encode(public)))
            .map_err(|e| e.to_string()),
        ["public-key", key] => read_key(Path::new(key))
            .map_err(|e| e.to_string())
            .and_then(|pkcs8| public_key_of(&pkcs8))
            .map(|public| println!("{}", hex::encode(public))),
        ["seal", description, assets, key, out] => seal_bundle(
            Path::new(description),
            Path::new(assets),
            Path::new(key),
            Path::new(out),
        ),
        ["diff", assets, pak, entry] => diff(Path::new(assets), pak, entry),
        ["find", assets, text] => find(Path::new(assets), text),
        ["loc", assets, pak, entry, text] => loc_search(Path::new(assets), pak, entry, text),
        ["lua", assets, pak, entry] => read_entry(Path::new(assets), pak, entry)
            .map_err(|e| e.to_string())
            .and_then(|bytes| nw_client_patch::lua::parse(&bytes).map_err(|e| e.to_string()))
            .map(|script| print!("{}", mods::listing(&script))),
        ["canvas", assets, pak, entry] => read_entry(Path::new(assets), pak, entry)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                let canvas =
                    nw_client_patch::canvas::Canvas::parse(&bytes).map_err(|e| e.to_string())?;
                Ok(canvas.elements())
            })
            .map(|elements| {
                for element in elements {
                    println!(
                        "{}@{:#x} enabled={} offsets={:?} children={}",
                        element.name,
                        element.id,
                        element.enabled,
                        element.offsets,
                        element.children.len()
                    );
                }
            }),
        ["extract", assets, pak, entry, out] => read_entry(Path::new(assets), pak, entry)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                std::fs::write(out, &bytes).map_err(|e| format!("{out}: {e}"))?;
                println!("{entry}: {} bytes -> {out}", bytes.len());
                Ok(())
            }),
        ["catalog", assets, paths @ ..] if !paths.is_empty() => catalog(Path::new(assets), paths),
        ["mods", "list", dir, config] => mods_list(Path::new(dir), Path::new(config)),
        ["mods", "enable", dir, config, id] => {
            mods_switch(Path::new(dir), Path::new(config), id, true)
        }
        ["mods", "disable", dir, config, id] => {
            mods_switch(Path::new(dir), Path::new(config), id, false)
        }
        ["mods", "build", dir, config, assets, key, out] => mods_build(
            Path::new(dir),
            Path::new(config),
            Path::new(assets),
            Path::new(key),
            Path::new(out),
        ),
        [
            "seasonal",
            "recipe",
            event,
            source,
            game,
            schedule,
            pak,
            app,
            depot,
            manifest,
            key,
            out,
        ] => seasonal_recipe(
            [event, source, game, out, key].map(Path::new),
            schedule,
            pak,
            [app, depot, manifest],
        ),
        [
            "seasonal",
            "build",
            recipe,
            key,
            source,
            install,
            cache,
            out,
        ] => seasonal_build([recipe, key, source, install, cache, out].map(Path::new)),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn seal_bundle(description: &Path, assets: &Path, key: &Path, out: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(description)
        .map_err(|e| format!("{}: {e}", description.display()))?;
    let base_dir = description.parent().unwrap_or(Path::new("."));
    let description = parse_description(&text).map_err(|e| e.to_string())?;
    let (manifest, notes) = build_in(&description, assets, base_dir).map_err(|e| e.to_string())?;
    for note in notes {
        println!("{note}");
    }
    seal_and_write(&manifest, key, out)
}

/// Signs `manifest`, proves the bundle opens with the key's public half and writes it.
fn seal_and_write(manifest: &Manifest, key: &Path, out: &Path) -> Result<(), String> {
    let pkcs8 = read_key(key).map_err(|e| e.to_string())?;
    let bundle = seal(manifest, &pkcs8).map_err(|e| e.to_string())?;
    // Prove the bundle opens with the key's public half before it is written.
    let public = public_key_of(&pkcs8)?;
    open_bundle(&bundle, &public).map_err(|e| format!("the sealed bundle does not open: {e}"))?;
    std::fs::write(out, &bundle).map_err(|e| format!("{}: {e}", out.display()))?;
    println!(
        "bundle {} (serial {}, {} file(s), {} bytes) -> {}",
        manifest.title,
        manifest.serial,
        manifest.files.len(),
        bundle.len(),
        out.display()
    );
    Ok(())
}

fn mods_list(dir: &Path, config: &Path) -> Result<(), String> {
    let found = mods::discover(dir)?;
    let config = mods::read_config(config)?;
    for id in &config.enabled {
        if !found.iter().any(|m| &m.info.id == id) {
            println!(
                "[on]  {id}: not in {} (the build refuses it)",
                dir.display()
            );
            println!("      run `mods disable` to drop it");
        }
    }
    for module in &found {
        let info = &module.info;
        let on = config.enabled.contains(&info.id);
        println!(
            "{} {} {} - {}",
            if on { "[on] " } else { "[off]" },
            info.id,
            info.version,
            info.title
        );
        println!("      {}", info.description);
        if let Some(feature) = &info.server_feature {
            println!("      needs on the server: {feature}");
        }
    }
    if found.is_empty() {
        println!("no mods in {}", dir.display());
    }
    Ok(())
}

fn mods_switch(dir: &Path, config_path: &Path, id: &str, on: bool) -> Result<(), String> {
    let found = mods::discover(dir)?;
    let mut config = mods::read_config(config_path)?;
    if on {
        if !found.iter().any(|m| m.info.id == id) {
            return Err(format!("no mod `{id}` in {}", dir.display()));
        }
        if !config.enabled.iter().any(|e| e == id) {
            config.enabled.push(id.to_owned());
        }
    } else {
        config.enabled.retain(|e| e != id);
    }
    mods::write_config(config_path, &config)?;
    println!(
        "{id} {} ({}); run `mods build` to make the bundle",
        if on { "enabled" } else { "disabled" },
        config_path.display()
    );
    Ok(())
}

/// The next serial: above the one already in `out` and above the current Unix time in seconds,
/// so a deleted bundle never makes the serial go back.
fn next_serial(out: &Path, key: &Path) -> Result<u64, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let previous = match std::fs::read(out) {
        Ok(bytes) => {
            let public = public_key_of(&read_key(key).map_err(|e| e.to_string())?)?;
            open_bundle(&bytes, &public).map_or(0, |manifest| manifest.serial)
        }
        Err(_) => 0,
    };
    Ok(previous.saturating_add(1).max(now))
}

fn mods_build(
    dir: &Path,
    config_path: &Path,
    assets: &Path,
    key: &Path,
    out: &Path,
) -> Result<(), String> {
    let found = mods::discover(dir)?;
    let config = mods::read_config(config_path)?;
    let enabled = mods::enabled(&found, &config)?;
    if enabled.is_empty() {
        return Err(format!(
            "no mod is enabled in {} (mods enable <mods-dir> <mods-config> <id>)",
            config_path.display()
        ));
    }
    let work = config_path.parent().unwrap_or(Path::new("."));
    let mut parts = Vec::new();
    for module in &enabled {
        println!("mod {} {}", module.info.id, module.info.version);
        if let Some(feature) = &module.info.server_feature {
            println!("  needs on the server: {feature}");
        }
        parts.push(mods::prepare(module, assets, &work.join("mods"))?);
    }
    let serial = next_serial(out, key)?;
    let title = mods::bundle_title(&enabled);
    let (description, manifest, notes) =
        mods::build_mods(&parts, assets, serial, &title).map_err(|e| e.to_string())?;
    // The merged description holds the game's code, like the parts: it stays in local-data/.
    let merged = work.join("bundle.toml");
    let text = format!(
        "# Made by `projectnp-client-patch mods build` from the enabled mods; holds shipped code,\n# so never commit it. `seal` builds the same bundle from it.\n{}",
        toml::to_string(&description).map_err(|e| e.to_string())?
    );
    std::fs::write(&merged, text).map_err(|e| format!("{}: {e}", merged.display()))?;
    for note in notes {
        println!("{note}");
    }
    println!("merged description -> {}", merged.display());
    seal_and_write(&manifest, key, out)
}

/// Every `<pak>: <entry>` of the paks in `assets` whose entry path contains `text`.
fn find(assets: &Path, text: &str) -> Result<(), String> {
    let text = text.to_ascii_lowercase();
    let mut paks: Vec<_> = std::fs::read_dir(assets)
        .map_err(|e| format!("{}: {e}", assets.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pak"))
        })
        .collect();
    paks.sort();
    for pak in paks {
        let Ok(mut archive) = nw_formats::pak::PakArchive::open(&pak) else {
            continue;
        };
        let name = pak
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        for entry in archive.entries().unwrap_or_default() {
            if entry.path.to_ascii_lowercase().contains(&text) {
                println!("{name}: {}", entry.path);
            }
        }
    }
    Ok(())
}

/// Every `key = text` of one localization entry whose key or text contains `text`.
fn loc_search(assets: &Path, pak: &str, entry: &str, text: &str) -> Result<(), String> {
    let bytes = read_entry(assets, pak, entry).map_err(|e| e.to_string())?;
    let file = nw_formats::loc::parse_loc_xml(&bytes).map_err(|e| e.to_string())?;
    let text = text.to_ascii_lowercase();
    for (key, value) in file.entries {
        if key.to_ascii_lowercase().contains(&text) || value.to_ascii_lowercase().contains(&text) {
            println!("{key} = {value}");
        }
    }
    Ok(())
}

/// Looks `paths` up in the game's optimized catalog (the one it resolves paths through);
/// `+path` adds that path first (size 0, kind by extension).
fn catalog(assets: &Path, paths: &[&str]) -> Result<(), String> {
    use nw_formats::asset_catalog::{ASSET_CATALOG_PAK, NewAsset};
    use nw_formats::optimized_catalog::{
        OPTIMIZED_CATALOG_ENTRY, add_optimized_assets as add_assets,
        find_optimized_asset as find_asset,
    };
    let mut bytes = read_entry(assets, ASSET_CATALOG_PAK, OPTIMIZED_CATALOG_ENTRY)
        .map_err(|e| e.to_string())?;
    let new: Vec<NewAsset> = paths
        .iter()
        .filter_map(|path| path.strip_prefix('+'))
        .map(|path| NewAsset {
            path: path.to_owned(),
            size: 0,
            like: None,
        })
        .collect();
    let before_len = bytes.len();
    if !new.is_empty() {
        let extended = add_assets(&bytes, &new).map_err(|e| e.to_string())?;
        println!(
            "added {:?}: {} -> {} bytes",
            extended.added,
            before_len,
            extended.bytes.len()
        );
        bytes = extended.bytes;
    }
    for path in paths {
        let path = path.trim_start_matches('+');
        match find_asset(&bytes, path).map_err(|e| e.to_string())? {
            Some(asset) => println!(
                "{path}: guid {} sub {} type {} size {} record path {}",
                hex::encode(asset.key.0),
                asset.key.1,
                asset.type_index,
                asset.size,
                asset.path
            ),
            None => println!("{path}: not registered"),
        }
    }
    Ok(())
}

fn diff(assets: &Path, pak: &str, entry: &str) -> Result<(), String> {
    let before = read_entry(assets, pak, entry).map_err(|e| e.to_string())?;
    let after = read_entry(assets, PATCH_PAK_NAME, entry).map_err(|e| e.to_string())?;
    for line in diff_entry(entry, &before, &after) {
        println!("{line}");
    }
    Ok(())
}

/// `seasonal recipe`: paths are the event pak, older build, game, recipe out and key.
fn seasonal_recipe(
    [event, source, game, out, key]: [&Path; 5],
    schedule: &str,
    pak: &str,
    [app, depot, manifest]: [&str; 3],
) -> Result<(), String> {
    use nw_client_patch::seasonal::{open_recipe, seal_recipe};
    use nw_client_patch::seasonal_make::{MakeInput, make_recipe};
    let pkcs8 = read_key(key).map_err(|e| e.to_string())?;
    let public = public_key_of(&pkcs8)?;
    let previous = std::fs::read(out)
        .ok()
        .and_then(|bytes| open_recipe(&bytes, &public).ok())
        .map_or(0, |recipe| recipe.serial);
    let number = |text: &str| {
        text.parse::<u32>()
            .map_err(|_| format!("`{text}` is not a number"))
    };
    let input = MakeInput {
        event_pak: event.to_path_buf(),
        source_root: source.to_path_buf(),
        game_root: game.to_path_buf(),
        schedule: schedule.to_owned(),
        serial: previous + 1,
        title: format!("{schedule} content"),
        pak: pak.to_owned(),
        steam: (number(app)?, number(depot)?, manifest.to_owned()),
    };
    let (recipe, report) = make_recipe(&input).map_err(|e| e.to_string())?;
    let sealed = seal_recipe(&recipe, &pkcs8).map_err(|e| e.to_string())?;
    std::fs::write(out, &sealed).map_err(|e| format!("{}: {e}", out.display()))?;
    println!(
        "recipe serial {} for {}: {} files ({} from the older build as is, {} patched; {} from the game as is, {} patched; {} our own), patches {} bytes, {} catalog rows; {} bytes written to {}",
        recipe.serial,
        recipe.pak,
        recipe.files.len(),
        report.source_as_is,
        report.source_patched,
        report.game_as_is,
        report.game_patched,
        report.ours,
        report.patch_bytes,
        report.catalog_rows,
        sealed.len(),
        out.display()
    );
    println!(
        "older build: {} paks read, download {} bytes",
        recipe.source.paks.len(),
        recipe.source.bytes
    );
    if !report.catalog_unknown.is_empty() {
        println!(
            "catalog paths in neither build (the interface update lists them): {:?}",
            report.catalog_unknown
        );
    }
    Ok(())
}

/// `seasonal build`: paths are the recipe, key, older build, install root, cache and pak out.
fn seasonal_build([recipe, key, source, install, cache, out]: [&Path; 6]) -> Result<(), String> {
    use nw_client_patch::seasonal::{build, cache_ready, fill_cache, open_recipe};
    let pkcs8 = read_key(key).map_err(|e| e.to_string())?;
    let bytes = std::fs::read(recipe).map_err(|e| format!("{}: {e}", recipe.display()))?;
    let recipe = open_recipe(&bytes, &public_key_of(&pkcs8)?).map_err(|e| e.to_string())?;
    let started = std::time::Instant::now();
    if !cache_ready(&recipe, cache) {
        let copied =
            fill_cache(&recipe, source, cache, &mut |_, _| ()).map_err(|e| e.to_string())?;
        println!("cache: {copied} files copied in {:.1?}", started.elapsed());
    }
    let started = std::time::Instant::now();
    let built = build(&recipe, install, cache, out, &mut |_, _| ()).map_err(|e| e.to_string())?;
    println!(
        "built {}: {} files, {} catalog rows added, {} bytes, base catalog {}, in {:.1?}",
        out.display(),
        built.files,
        built.catalog_rows,
        built.bytes,
        built.base_catalog_sha256,
        started.elapsed()
    );
    Ok(())
}
