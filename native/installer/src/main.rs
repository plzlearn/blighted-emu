// SPDX-License-Identifier: AGPL-3.0-or-later
//! Puts the native extension into the launcher's patched game copy for a test, and takes it out.
//!
//! `projectnp-native-installer install|remove|status <Bin64 folder> [projectnp_native.dll]`
//!
//! `install` changes `BlightedNewWorld.exe` in two places and copies the library next to it: one
//! call at the entry point goes to a small stub in padding, which loads the library and then
//! does the call it replaced. The file keeps its length and modified time, so the launcher's
//! marker still matches and it does not build the copy again. `remove` puts back the bytes of the
//! official `NewWorld.exe`, which is only read.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

const OFFICIAL: &str = "NewWorld.exe";
const PATCHED: &str = "BlightedNewWorld.exe";
const LIBRARY: &str = "projectnp_native.dll";
const LOADER: &[u8] = b"LoadLibraryExW\0";
/// `LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`: never the current
/// folder or `PATH`.
const SEARCH_FLAGS: u32 = 0x200 | 0x800;
const INT3: u8 = 0xCC;
/// Length of the stub with its file name.
const STUB_LEN: usize = 34 + 2 * (LIBRARY.len() + 1);
/// The entry point: `sub rsp,28h; call <cookie>; add rsp,28h; jmp <start>`.
const ENTRY_HEAD: [u8; 5] = [0x48, 0x83, 0xEC, 0x28, 0xE8];
const ENTRY_TAIL: [u8; 5] = [0x48, 0x83, 0xC4, 0x28, 0xE9];
const ENTRY_CALL: usize = 4;
const CALL_LEN: usize = 5;

type Result<T> = std::result::Result<T, String>;

fn u32_at(data: &[u8], at: usize) -> Result<usize> {
    let bytes = data.get(at..at + 4).ok_or("the file ends early")?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
}

fn u16_at(data: &[u8], at: usize) -> Result<usize> {
    let bytes = data.get(at..at + 2).ok_or("the file ends early")?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]) as usize)
}

struct Section {
    address: usize,
    memory: usize,
    start: usize,
    size: usize,
    code: bool,
}

struct Image {
    entry: usize,
    imports: usize,
    sections: Vec<Section>,
}

impl Image {
    fn read(data: &[u8]) -> Result<Self> {
        const EXECUTE: usize = 0x2000_0000;
        let pe = u32_at(data, 0x3C)?;
        if data.get(pe..pe + 4) != Some(b"PE\0\0") {
            return Err("not a Windows program".to_owned());
        }
        let count = u16_at(data, pe + 6)?;
        let table = pe + 24 + u16_at(data, pe + 20)?;
        let sections = (0..count)
            .map(|index| {
                let at = table + 40 * index;
                Ok(Section {
                    memory: u32_at(data, at + 8)?,
                    address: u32_at(data, at + 12)?,
                    size: u32_at(data, at + 16)?,
                    start: u32_at(data, at + 20)?,
                    code: u32_at(data, at + 36)? & EXECUTE != 0,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            entry: u32_at(data, pe + 24 + 16)?,
            imports: u32_at(data, pe + 24 + 112 + 8)?,
            sections,
        })
    }

    fn offset(&self, address: usize) -> Result<usize> {
        self.sections
            .iter()
            .find(|s| (s.address..s.address + s.size).contains(&address))
            .map(|s| address - s.address + s.start)
            .ok_or_else(|| format!("address {address:#x} is not in the file"))
    }

    /// Where the program keeps the address of the imported `name`.
    fn import(&self, data: &[u8], name: &[u8]) -> Result<usize> {
        let mut descriptor = self.offset(self.imports)?;
        loop {
            let (names, library) = (u32_at(data, descriptor)?, u32_at(data, descriptor + 12)?);
            if library == 0 {
                return Err("the program does not import the library loader".to_owned());
            }
            let first = u32_at(data, descriptor + 16)?;
            let names = self.offset(names)?;
            for index in 0.. {
                let (low, high) = (
                    u32_at(data, names + 8 * index)?,
                    u32_at(data, names + 8 * index + 4)?,
                );
                if low == 0 && high == 0 {
                    break;
                }
                if high == 0 {
                    let at = self.offset(low)? + 2;
                    if data.get(at..at + name.len()) == Some(name) {
                        return Ok(first + 8 * index);
                    }
                }
            }
            descriptor += 20;
        }
    }

    /// The address of padding for the stub: the last long run of `INT3` in code. The launcher's
    /// own patch uses the first one.
    fn padding(&self, data: &[u8]) -> Result<usize> {
        let mut found = None;
        for section in self.sections.iter().filter(|s| s.code) {
            let code = &data[section.start..section.start + section.size.min(section.memory)];
            let mut at = 0;
            while at < code.len() {
                if code[at] != INT3 {
                    at += 1;
                    continue;
                }
                let length = code[at..].iter().take_while(|b| **b == INT3).count();
                let start = (section.address + at).next_multiple_of(16);
                if section.address + at + length >= start + STUB_LEN {
                    found = Some(start);
                }
                at += length;
            }
        }
        found.ok_or_else(|| "no padding for the stub".to_owned())
    }
}

fn relative(next: usize, to: usize) -> [u8; 4] {
    ((to as i64 - next as i64) as i32).to_le_bytes()
}

/// The stub at address `at`: loads the library, then goes on to `then`.
fn stub(at: usize, loader: usize, then: usize) -> Vec<u8> {
    let name_at = at + 34;
    let mut code = vec![0x48, 0x83, 0xEC, 0x28]; // sub rsp, 28h
    code.extend([0x48, 0x8D, 0x0D]); // lea rcx, [name]
    code.extend(relative(at + 11, name_at));
    code.extend([0x31, 0xD2]); // xor edx, edx
    code.extend([0x41, 0xB8]); // mov r8d, flags
    code.extend(SEARCH_FLAGS.to_le_bytes());
    code.extend([0xFF, 0x15]); // call [loader]
    code.extend(relative(at + 25, loader));
    code.extend([0x48, 0x83, 0xC4, 0x28]); // add rsp, 28h
    code.push(0xE9); // jmp then
    code.extend(relative(at + 34, then));
    for unit in LIBRARY.encode_utf16().chain([0]) {
        code.extend(unit.to_le_bytes());
    }
    code
}

/// The two edits, as file offset and bytes, for the official program.
fn edits(official: &[u8]) -> Result<Vec<(usize, Vec<u8>)>> {
    let image = Image::read(official)?;
    let entry = image.offset(image.entry)?;
    let code = official
        .get(entry..entry + 14)
        .ok_or("the file ends early")?;
    if code[..5] != ENTRY_HEAD || code[9..] != ENTRY_TAIL {
        return Err("the entry point is not the expected one: another game build?".to_owned());
    }
    let next = image.entry + ENTRY_CALL + CALL_LEN;
    let cookie = (next as i64 + i64::from(u32_at(official, entry + 5)? as u32 as i32)) as usize;
    let at = image.padding(official)?;
    let loader = image.import(official, LOADER)?;
    Ok(vec![
        (image.offset(at)?, stub(at, loader, cookie)),
        (entry + 5, relative(next, at).to_vec()),
    ])
}

/// Whether the patched copy has every edit (`true`) or the official bytes (`false`).
fn installed(official: &[u8], patched: &[u8], edits: &[(usize, Vec<u8>)]) -> Result<bool> {
    if official.len() != patched.len() {
        return Err(format!("{PATCHED} is not a copy of this {OFFICIAL}"));
    }
    let same = |with: &dyn Fn(usize, &[u8]) -> bool| edits.iter().all(|(at, b)| with(*at, b));
    if same(&|at, bytes| patched[at..at + bytes.len()] == *bytes) {
        Ok(true)
    } else if same(&|at, bytes| patched[at..at + bytes.len()] == official[at..at + bytes.len()]) {
        Ok(false)
    } else {
        Err(format!(
            "{PATCHED} has other bytes where the edits go; start it once from the launcher"
        ))
    }
}

/// Writes `data` to `path` through a temporary file and gives it the modified time it had.
fn replace(path: &Path, data: &[u8]) -> Result<()> {
    let modified = fs::metadata(path)
        .and_then(|m| m.modified())
        .map_err(|e| e.to_string())?;
    let temporary = path.with_extension("native.tmp");
    let write = || -> std::io::Result<()> {
        let mut file = File::create(&temporary)?;
        file.write_all(data)?;
        file.set_modified(modified)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    };
    write().map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!(
            "cannot write {} (is the game running?): {error}",
            path.display()
        )
    })
}

fn run(arguments: &[String]) -> Result<String> {
    let (command, folder) = match arguments {
        [command, folder, ..] => (command.as_str(), Path::new(folder)),
        _ => return Err("usage: install|remove|status <Bin64 folder> [library]".to_owned()),
    };
    let read = |name: &str| fs::read(folder.join(name)).map_err(|e| format!("{name}: {e}"));
    let (official, mut patched) = (read(OFFICIAL)?, read(PATCHED)?);
    let edits = edits(&official)?;
    let has_it = installed(&official, &patched, &edits)?;
    let (exe, library) = (folder.join(PATCHED), folder.join(LIBRARY));
    match command {
        "status" => Ok(format!("stub: {has_it}, library: {}", library.is_file())),
        "install" => {
            let from = arguments.get(2).ok_or("which library?")?;
            fs::copy(from, &library).map_err(|e| format!("{LIBRARY}: {e}"))?;
            if !has_it {
                for (at, bytes) in &edits {
                    patched[*at..*at + bytes.len()].copy_from_slice(bytes);
                }
                replace(&exe, &patched)?;
            }
            Ok("installed".to_owned())
        }
        "remove" => {
            if has_it {
                for (at, bytes) in &edits {
                    let range = *at..*at + bytes.len();
                    patched[range.clone()].copy_from_slice(&official[range]);
                }
                replace(&exe, &patched)?;
            }
            if library.is_file() {
                fs::remove_file(&library).map_err(|e| format!("{LIBRARY}: {e}"))?;
            }
            Ok("removed".to_owned())
        }
        other => Err(format!("unknown command {other}")),
    }
}

fn main() -> ExitCode {
    match run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
