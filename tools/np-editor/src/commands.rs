// SPDX-License-Identifier: AGPL-3.0-or-later
//! The command line's one-shot commands: they print or write something and quit, with no window.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use crate::catalog::{AssetPaths, CATALOG_PATH};
use crate::game_data::{GameData, game_path};
use crate::mesh::{heap_path, read_mesh, winding_agreement};
use crate::slice::{SliceLibrary, slice_path};

/// The most paths `--find` prints.
const MAX_FOUND: usize = 400;

/// A one-shot command.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Print the levels and their regions.
    ListLevels,
    /// Print the game files whose path holds this text.
    Find(String),
    /// Write one game file to a file on disk.
    Extract(String, PathBuf),
    /// Print the meshes a slice shows.
    SliceInfo(String),
    /// Print what a mesh file holds.
    MeshInfo(String),
    /// Read every mesh file whose path holds this text and print what went wrong.
    MeshSurvey(String),
    /// Print the element tree of an ObjectStream file.
    StreamDump(String),
    /// Print the meshes placed near a world point of a region: level, region, x, y, radius.
    MeshesNear(String, (i32, i32), [f32; 3]),
    /// Print what a region's distribution and chunk lists place: level, region.
    RegionInfo(String, (i32, i32)),
}

/// Runs `command` on the game at `game_dir`.
pub fn run(game_dir: Option<PathBuf>, command: &Command) -> ExitCode {
    let Some(game_dir) = game_dir else {
        eprintln!("no game folder: give --game-dir or set NW_GAME_DIR");
        return ExitCode::FAILURE;
    };
    let started = Instant::now();
    let game = match GameData::open(&game_dir) {
        Ok(game) => std::sync::Arc::new(game),
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "{} files in {} paks, indexed in {:.1} s",
        game.indexed_files(),
        game.pak_count(),
        started.elapsed().as_secs_f32()
    );
    let done = match command {
        Command::ListLevels => {
            list_levels(&game);
            Ok(())
        }
        Command::Find(text) => {
            find(&game, text);
            Ok(())
        }
        Command::Extract(path, to) => extract(&game, path, to),
        Command::SliceInfo(slice) => slice_info(&game, slice),
        Command::MeshInfo(mesh) => mesh_info(&game, mesh),
        Command::MeshesNear(level, region, at) => meshes_near(game.clone(), level, *region, *at),
        Command::StreamDump(path) => stream_dump(&game, path),
        Command::RegionInfo(level, region) => region_info(&game, level, *region),
        Command::MeshSurvey(text) => {
            mesh_survey(&game, text);
            Ok(())
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// Prints every level that has ground, with its grid and its counts.
fn list_levels(game: &GameData) {
    println!("{:<44} {:>7} {:>9}  grid", "level", "regions", "capitals");
    for (name, level) in &game.levels {
        let with_ground = level
            .regions
            .values()
            .filter(|files| files.heightmap.is_some())
            .count();
        if with_ground == 0 {
            continue;
        }
        let capital_files: usize = level
            .regions
            .values()
            .map(|files| files.capitals.len())
            .sum();
        let grid = level
            .bounds()
            .map_or_else(String::new, |(west, south, east, north)| {
                format!("{west},{south} to {east},{north}")
            });
        println!("{name:<44} {with_ground:>7} {capital_files:>9}  {grid}");
    }
}

/// Prints the paths that hold every word of `text`, with their sizes and paks.
fn find(game: &GameData, text: &str) {
    let words: Vec<String> = text.split_whitespace().map(game_path).collect();
    let found = game.paths(|path| words.iter().all(|word| path.contains(word.as_str())));
    for path in found.iter().take(MAX_FOUND) {
        println!(
            "{:>10}  {path}  [{}]",
            game.size_of(path).unwrap_or(0),
            game.pak_of(path).unwrap_or_default()
        );
    }
    if found.len() > MAX_FOUND {
        println!("... and {} more", found.len() - MAX_FOUND);
    }
    eprintln!("{} files", found.len());
}

/// Writes the game file `path` to `to`.
fn extract(game: &GameData, path: &str, to: &PathBuf) -> Result<(), String> {
    let bytes = game.read(path).map_err(|error| error.to_string())?;
    std::fs::write(to, &bytes).map_err(|error| format!("{}: {error}", to.display()))?;
    eprintln!("{} bytes written to {}", bytes.len(), to.display());
    Ok(())
}

/// Reads the asset catalog of `game`.
pub fn asset_paths(game: &GameData) -> Result<AssetPaths, String> {
    let bytes = game.read(CATALOG_PATH).map_err(|error| error.to_string())?;
    AssetPaths::parse(&bytes)
}

/// Prints the meshes the slice `slice` shows, with the slices it spawns followed.
fn slice_info(game: &GameData, slice: &str) -> Result<(), String> {
    let started = Instant::now();
    let assets = asset_paths(game)?;
    eprintln!(
        "{} asset ids read in {:.1} s",
        assets.len(),
        started.elapsed().as_secs_f32()
    );
    // A slice outside the slices folder is named by its whole path.
    let whole = format!(
        "{}.dynamicslice",
        game_path(slice).trim_end_matches(".dynamicslice")
    );
    let path = if game.has(&whole) {
        whole
    } else {
        slice_path(slice)
    };
    let library = SliceLibrary::default();
    let own = library.content(game, &path)?;
    println!(
        "{path}: {} entities ({} inactive), {} meshes of its own ({} hidden), {} spawned slices ({} later)",
        own.entities,
        own.inactive,
        own.meshes.len(),
        own.hidden_meshes,
        own.spawns.len(),
        own.later_spawns
    );
    let flat = library.flat(game, &assets, &path);
    let mut by_mesh: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for placed in &flat.meshes {
        *by_mesh.entry(&placed.mesh).or_default() += 1;
    }
    println!(
        "{} meshes placed, {} different, {} with their own material",
        flat.meshes.len(),
        by_mesh.len(),
        flat.meshes
            .iter()
            .filter(|placed| placed.material.is_some())
            .count()
    );
    for (mesh, count) in &by_mesh {
        println!(
            "{count:>6}  {mesh}{}",
            if game.has(mesh) {
                ""
            } else {
                "  (no such file)"
            }
        );
    }
    for placed in flat.meshes.iter().take(12) {
        let at = placed.place.translation;
        println!(
            "at {:>9.2} {:>9.2} {:>9.2}  {}{}",
            at.x,
            at.y,
            at.z,
            placed.mesh,
            placed
                .material
                .as_ref()
                .map_or_else(String::new, |material| format!("  material {material}"))
        );
    }
    if flat.dangling > 0 {
        println!(
            "{} references to meshes or slices the game does not have",
            flat.dangling
        );
    }
    for problem in &flat.problems {
        println!("problem: {problem}");
    }
    Ok(())
}

/// Prints the chunks and the drawn parts of the mesh file `path`.
fn mesh_info(game: &GameData, path: &str) -> Result<(), String> {
    let path = game_path(path);
    let cgf = game.read(&path).map_err(|error| error.to_string())?;
    let heap = game.read(&heap_path(&path)).ok();
    println!(
        "{path}: {} bytes, heap {}",
        cgf.len(),
        heap.as_ref()
            .map_or_else(|| "none".to_owned(), |heap| format!("{} bytes", heap.len()))
    );
    for chunk in nw_formats::chunk_file::chunks(&cgf).map_err(|error| error.to_string())? {
        println!(
            "  chunk {:#06x} version {:#05x} id {:>3} {:>8} bytes",
            chunk.kind,
            chunk.version,
            chunk.id,
            chunk.data.len()
        );
    }
    let mesh = read_mesh(&cgf, heap.as_deref()).map_err(|error| error.to_string())?;
    println!("material {:?}", mesh.material);
    for (index, sub) in mesh.sub_materials.iter().enumerate() {
        println!(
            "  sub-material {index}: {}{}",
            sub.name,
            if sub.physics_only {
                " (physics only)"
            } else {
                ""
            }
        );
    }
    for part in &mesh.parts {
        println!(
            "  part of sub-material {}: {} vertices, {} triangles, winding agrees {:.2}",
            part.material,
            part.positions.len(),
            part.indices.len() / 3,
            winding_agreement(part)
        );
    }
    println!("bounds {:?}", mesh.bounds());
    // The material the mesh names, and what each drawn sub-material is made of.
    let assets = asset_paths(game)?;
    let material = mesh
        .material
        .as_deref()
        .and_then(|name| crate::models::material_file(game, &assets, &path, name));
    let Some(material) = material else {
        println!("no material file found");
        return Ok(());
    };
    println!("material file {material}");
    let text = game.read(&material).map_err(|error| error.to_string())?;
    for (index, sub) in crate::material::parse_material(&String::from_utf8_lossy(&text))?
        .iter()
        .enumerate()
    {
        println!(
            "  {index}: {} shader {} diffuse {:?} opacity {} alpha test {:?} drawn {} two-sided {} decal {} tiling {:?}",
            sub.name,
            sub.shader,
            sub.diffuse,
            sub.opacity,
            sub.alpha_test,
            sub.drawn(),
            sub.two_sided(),
            sub.decal,
            sub.tiling
        );
        if let Some(texture) = &sub.diffuse_texture {
            let header = game
                .read(texture)
                .map_err(|error| error.to_string())
                .and_then(|bytes| crate::texture::dds_header(&bytes));
            println!("     texture {texture}: {header:?}");
        }
    }
    Ok(())
}

/// Reads every mesh file whose path holds every word of `text`, on all cores, and prints the
/// counts and what could not be read.
fn mesh_survey(game: &GameData, text: &str) {
    let words: Vec<String> = text.split_whitespace().map(game_path).collect();
    let paths = game.paths(|path| {
        path.ends_with(".cgf") && words.iter().all(|word| path.contains(word.as_str()))
    });
    let started = Instant::now();
    let workers = std::thread::available_parallelism().map_or(4, |count| count.get());
    let per_worker = paths.len().div_ceil(workers).max(1);
    #[derive(Default)]
    struct Tally {
        read: usize,
        empty: usize,
        triangles: usize,
        back_wound: usize,
        errors: std::collections::BTreeMap<String, (usize, String)>,
    }
    let tallies: Vec<Tally> = std::thread::scope(|scope| {
        let handles: Vec<_> = paths
            .chunks(per_worker)
            .map(|some| {
                scope.spawn(move || {
                    let mut tally = Tally::default();
                    for path in some {
                        let read =
                            game.read(path)
                                .map_err(|error| error.to_string())
                                .and_then(|cgf| {
                                    let heap = game.read(&heap_path(path)).ok();
                                    read_mesh(&cgf, heap.as_deref())
                                        .map_err(|error| error.to_string())
                                });
                        match read {
                            Ok(mesh) => {
                                tally.read += 1;
                                tally.empty += usize::from(mesh.parts.is_empty());
                                tally.triangles += mesh.triangles();
                                tally.back_wound += mesh
                                    .parts
                                    .iter()
                                    .filter(|part| winding_agreement(part) < 0.5)
                                    .count();
                            }
                            Err(error) => {
                                let entry = tally
                                    .errors
                                    .entry(error)
                                    .or_insert_with(|| (0, (*path).to_owned()));
                                entry.0 += 1;
                            }
                        }
                    }
                    tally
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("a survey worker panicked"))
            .collect()
    });
    let mut all = Tally::default();
    for tally in tallies {
        all.read += tally.read;
        all.empty += tally.empty;
        all.triangles += tally.triangles;
        all.back_wound += tally.back_wound;
        for (error, (count, example)) in tally.errors {
            let entry = all.errors.entry(error).or_insert((0, example));
            entry.0 += count;
        }
    }
    println!(
        "{} mesh files in {:.1} s: {} read ({} with nothing drawn, {} triangles, {} parts wound against their normals)",
        paths.len(),
        started.elapsed().as_secs_f32(),
        all.read,
        all.empty,
        all.triangles,
        all.back_wound
    );
    for (error, (count, example)) in &all.errors {
        println!("{count:>7}  {error}  (e.g. {example})");
    }
}

/// Prints the different meshes placed within `at[2]` meters of the world point (`at[0]`,
/// `at[1]`) of a region, with the materials they are drawn with.
fn meshes_near(
    game: std::sync::Arc<GameData>,
    level: &str,
    region: (i32, i32),
    at: [f32; 3],
) -> Result<(), String> {
    use crate::models::{ModelSource, plan_region};
    use std::collections::BTreeMap;

    let data = std::sync::Arc::new(crate::region::load_region(&game, level, region)?);
    let source = ModelSource {
        assets: asset_paths(&game)?,
        game,
        slices: SliceLibrary::default(),
    };
    let plan = plan_region(&source, data.clone());
    let [x, y, radius] = at;
    // Under the region's root: x east, z south.
    let middle = bevy::math::Vec2::new(x - data.origin[0], -(y - data.origin[1]));
    let mut near: BTreeMap<(&str, Option<&str>), (usize, &str)> = BTreeMap::new();
    for instance in &plan.instances {
        let place = bevy::math::Vec2::new(
            instance.transform.translation.x,
            instance.transform.translation.z,
        );
        if place.distance(middle) <= radius {
            let from = match instance.capital {
                Some(capital) => data.capitals[capital as usize].slice_name.as_str(),
                None if instance.kind == crate::models::Kind::Chunk => "a prop chunk",
                None => "the distribution",
            };
            let entry = near
                .entry((&instance.mesh, instance.material.as_deref()))
                .or_insert((0, from));
            entry.0 += 1;
        }
    }
    println!(
        "{} meshes in the region, {} different within {radius} m of {x} {y}",
        plan.instances.len(),
        near.len()
    );
    for ((mesh, replaced), (count, slice)) in &near {
        println!("{count:>4}  {mesh}  (of {slice})");
        let own = source.game.read(mesh).ok().and_then(|cgf| {
            let heap = source.game.read(&heap_path(mesh)).ok();
            read_mesh(&cgf, heap.as_deref()).ok()
        });
        let Some(own) = own else {
            println!("        not read");
            continue;
        };
        let used: std::collections::BTreeSet<usize> =
            own.parts.iter().map(|part| part.material).collect();
        let material = replaced.map(str::to_owned).or_else(|| {
            own.material.as_deref().and_then(|name| {
                crate::models::material_file(&source.game, &source.assets, mesh, name)
            })
        });
        let subs = material
            .as_deref()
            .and_then(|file| source.game.read(file).ok())
            .and_then(|text| crate::material::parse_material(&String::from_utf8_lossy(&text)).ok())
            .unwrap_or_default();
        println!(
            "        material {}{}",
            material.as_deref().unwrap_or("none"),
            if replaced.is_some() {
                " (replaces the mesh's own)"
            } else {
                ""
            }
        );
        for index in used {
            match subs.get(index) {
                Some(sub) => println!(
                    "        {index}: {} shader {} opacity {} alpha test {:?} flags {:#x} drawn {} texture {}",
                    sub.name,
                    sub.shader,
                    sub.opacity,
                    sub.alpha_test,
                    sub.flags,
                    sub.drawn(),
                    sub.diffuse_texture.as_deref().unwrap_or("none")
                ),
                None => println!("        {index}: not in the material file"),
            }
        }
    }
    Ok(())
}

/// Prints what a region's distribution and chunk lists place.
fn region_info(game: &GameData, level: &str, region: (i32, i32)) -> Result<(), String> {
    use crate::distribution::{DISTRIBUTION_FILE, parse_distribution};
    use crate::game_data::region_folder;
    use crate::slice_data::{chunk_lists, parse_chunk_list, parse_slice_data, slice_key};
    use std::collections::BTreeMap;

    let assets = asset_paths(game)?;
    let folder = region_folder(level, region);
    let files = game.paths(|path| path.starts_with(&folder));
    println!("{folder}: {} files", files.len());

    // What a save would do to a capital file it does not change: write it back as it is.
    let capital_files = game.capital_files(level, region);
    let mut same = 0;
    for path in &capital_files {
        let bytes = game.read(path).map_err(|error| error.to_string())?;
        match crate::area::parse_document(&bytes) {
            Ok(document) if crate::area::write_document(&document) == bytes => same += 1,
            Ok(document) => {
                let written = crate::area::write_document(&document);
                let at = written
                    .iter()
                    .zip(&bytes)
                    .position(|(a, b)| a != b)
                    .unwrap_or(written.len().min(bytes.len()));
                let show = |all: &[u8]| {
                    String::from_utf8_lossy(&all[at.saturating_sub(30)..(at + 30).min(all.len())])
                        .replace('\n', "\\n")
                };
                println!(
                    "  writes back differently: {path}\n    file: {}\n    ours: {}",
                    show(&bytes),
                    show(&written)
                );
            }
            Err(error) => println!("  does not read: {path}: {error}"),
        }
    }
    println!(
        "capital files: {same} of {} write back byte for byte",
        capital_files.len()
    );

    let data = match game.read(&format!("{folder}{}", crate::slice_data::SLICE_DATA_FILE)) {
        Ok(bytes) => parse_slice_data(&bytes)?,
        Err(error) => {
            println!("no slice data: {error}");
            Default::default()
        }
    };
    println!("slice data: {} slice variants", data.len());
    let triangles = |mesh: &str| -> Option<usize> {
        let cgf = game.read(mesh).ok()?;
        let heap = game.read(&heap_path(mesh)).ok();
        read_mesh(&cgf, heap.as_deref())
            .ok()
            .map(|mesh| mesh.triangles())
    };
    match game.read(&format!("{folder}{DISTRIBUTION_FILE}")) {
        Ok(bytes) => {
            let file = parse_distribution(&bytes).map_err(|error| error.to_string())?;
            let mut rows_of: BTreeMap<u16, usize> = BTreeMap::new();
            for row in &file.rows {
                *rows_of.entry(row.slice).or_default() += 1;
            }
            let mut by_count: Vec<(u16, usize)> = rows_of.into_iter().collect();
            by_count.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
            let mut with_data = 0;
            let mut mesh_instances = 0;
            for (slice, count) in &by_count {
                let key = (
                    slice_key(&file.slices[usize::from(*slice)]),
                    file.variants[usize::from(*slice)].to_lowercase(),
                );
                if let Some(meshes) = data.get(&key) {
                    with_data += count;
                    mesh_instances += count * meshes.len();
                }
            }
            println!(
                "distribution: {} rows of {} slice variants; {} rows have slice data, {} meshes in all",
                file.rows.len(),
                file.slices.len(),
                with_data,
                mesh_instances
            );
            for (slice, count) in by_count.iter().take(25) {
                let (name, variant) = (
                    &file.slices[usize::from(*slice)],
                    &file.variants[usize::from(*slice)],
                );
                println!("{count:>7}  {name}  [{variant}]");
                match data.get(&(slice_key(name), variant.to_lowercase())) {
                    None => println!("           no slice data"),
                    Some(meshes) => {
                        for mesh in meshes {
                            let Some(path) = assets.path(&mesh.mesh) else {
                                println!("           a mesh the game does not have");
                                continue;
                            };
                            let mut sizes = vec![triangles(path)];
                            let stem = path.strip_suffix(".cgf").unwrap_or(path);
                            for lod in 1..6 {
                                let lod_path = format!("{stem}_lod{lod}.cgf");
                                if !game.has(&lod_path) {
                                    break;
                                }
                                sizes.push(triangles(&lod_path));
                            }
                            println!(
                                "           {path}  triangles {:?}{}",
                                sizes
                                    .iter()
                                    .map(|size| size.unwrap_or(0))
                                    .collect::<Vec<_>>(),
                                if mesh.material.is_some() {
                                    "  own material"
                                } else {
                                    ""
                                }
                            );
                        }
                    }
                }
            }
        }
        Err(error) => println!("no distribution: {error}"),
    }

    let lists = chunk_lists(&files);
    let mut chunks = Vec::new();
    for list in &lists {
        let bytes = game.read(list).map_err(|error| error.to_string())?;
        chunks.extend(parse_chunk_list(&bytes)?);
    }
    let library = SliceLibrary::default();
    let mut meshes = 0;
    let mut missing = 0;
    let mut different = std::collections::BTreeSet::new();
    for (slice, _) in &chunks {
        match assets.path(slice) {
            Some(path) => {
                different.insert(path);
                meshes += library.flat(game, &assets, path).meshes.len();
            }
            None => missing += 1,
        }
    }
    println!(
        "chunks: {} in {} lists, {} different slices, {} not in the catalog, {} meshes",
        chunks.len(),
        lists.len(),
        different.len(),
        missing,
        meshes
    );
    for ((slice, at), _) in chunks.iter().zip(0..6) {
        let Some(path) = assets.path(slice) else {
            continue;
        };
        let flat = library.flat(game, &assets, path);
        println!("  at {:9.2} {:9.2} {:8.2}  {path}", at[0], at[1], at[2]);
        for mesh in flat.meshes.iter().take(3) {
            let place = mesh.place.translation;
            println!(
                "      {:8.2} {:8.2} {:8.2}  {}  triangles {:?}",
                place.x,
                place.y,
                place.z,
                mesh.mesh,
                triangles(&mesh.mesh)
            );
        }
    }
    Ok(())
}

/// Prints the element tree of an ObjectStream file: per element its name CRC, its type and its
/// value (as text when it is text).
fn stream_dump(game: &GameData, path: &str) -> Result<(), String> {
    use nw_formats::azcs::{decode_azcs, is_azcs};
    use nw_formats::objectstream::{Element, parse_object_stream};

    fn print(element: &Element, depth: usize) {
        let hex = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let text = element.value.iter().all(|byte| (0x20..0x7f).contains(byte));
        let value = if element.value.is_empty() {
            String::new()
        } else if text && element.value.len() > 3 {
            format!(" \"{}\"", String::from_utf8_lossy(&element.value))
        } else if element.value.len() > 48 {
            format!(
                " {}.. ({} bytes)",
                hex(&element.value[..48]),
                element.value.len()
            )
        } else {
            format!(" {}", hex(&element.value))
        };
        println!(
            "{:indent$}{:08x} type {}{value}",
            "",
            element.name_crc.unwrap_or(0),
            hex(&element.type_id),
            indent = depth * 2
        );
        for child in &element.children {
            print(child, depth + 1);
        }
    }

    let bytes = game.read(path).map_err(|error| error.to_string())?;
    let plain = if is_azcs(&bytes) {
        decode_azcs(&bytes).map_err(|error| error.to_string())?
    } else {
        bytes
    };
    let root = parse_object_stream(&plain).map_err(|error| error.to_string())?;
    print(&root, 0);
    Ok(())
}
