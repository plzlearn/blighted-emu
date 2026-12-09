// SPDX-License-Identifier: GPL-3.0-or-later
//! The owner's tool for client interface bundles.
//!
//! ```text
//! undying-client-patch keygen <key-file>
//! undying-client-patch public-key <key-file>
//! undying-client-patch seal <description.toml> <assets-dir> <key-file> <bundle-out>
//! undying-client-patch diff <assets-dir> <pak> <entry>
//! undying-client-patch find <assets-dir> <entry-path-text>
//! undying-client-patch loc <assets-dir> <pak> <loc-entry> <key-or-text>
//! ```
//!
//! `seal` reads the description, checks every edit against the real files in `<assets-dir>` (the
//! game's `assets` folder, only read), signs the result and writes the bundle the server serves
//! from `[launcher] client_patch`. `diff` shows what an applied bundle changed in one entry, by
//! comparing `<pak>` with `undying-patch.pak` in the same folder.

use std::path::Path;
use std::process::ExitCode;

use nw_client_patch::builder::{
    build_in, diff_entry, keygen, parse_description, public_key_of, read_entry, read_key,
};
use nw_client_patch::{PATCH_PAK_NAME, open_bundle, seal};

const USAGE: &str = "usage:
  undying-client-patch keygen <key-file>
  undying-client-patch public-key <key-file>
  undying-client-patch seal <description.toml> <assets-dir> <key-file> <bundle-out>
  undying-client-patch diff <assets-dir> <pak> <entry>
  undying-client-patch find <assets-dir> <entry-path-text>
  undying-client-patch loc <assets-dir> <pak> <loc-entry> <key-or-text>
  undying-client-patch extract <assets-dir> <pak> <entry> <out-file>
  undying-client-patch lua <assets-dir> <pak> <script.luac>
  undying-client-patch canvas <assets-dir> <pak> <canvas.dynamicuicanvas>
  undying-client-patch catalog <assets-dir> <path> [+<new-path>...]

catalog: looks paths up as the game does (path map, then record); +<new-path> first adds that
path to a copy of the catalog (as the launcher does for a bundle's new files) and checks that
every listed asset is still found.";

/// Prints every function of a script with its path (`main/3/1`), for `lua_function` edits.
fn print_protos(path: &str, proto: &nw_client_patch::lua::Proto) {
    println!("== function {path}");
    for line in nw_client_patch::lua::disassemble(proto) {
        println!("    {line}");
    }
    for (at, child) in proto.protos.iter().enumerate() {
        print_protos(&format!("{path}/{at}"), child);
    }
}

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
            .map(|script| print_protos("main", &script.main)),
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
    let pkcs8 = read_key(key).map_err(|e| e.to_string())?;
    let bundle = seal(&manifest, &pkcs8).map_err(|e| e.to_string())?;
    // Prove the bundle opens with the key's public half before it is written.
    let public = public_key_of(&pkcs8)?;
    open_bundle(&bundle, &public).map_err(|e| format!("the sealed bundle does not open: {e}"))?;
    std::fs::write(out, &bundle).map_err(|e| format!("{}: {e}", out.display()))?;
    for note in notes {
        println!("{note}");
    }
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
