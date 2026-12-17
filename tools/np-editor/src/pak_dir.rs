// SPDX-License-Identifier: AGPL-3.0-or-later
//! A quick reader of pak files (ZIP archives): the whole directory of a pak in one read, and one
//! entry at a time by its place in the file.
//!
//! `nw_formats::pak` lists a pak through the `zip` crate, which looks at every entry's own header
//! in turn; over the 81 paks of an install that took more than two minutes. Here the central
//! directory is read as one block, so listing an install takes about a second.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use nw_formats::pak::Decompressor;

/// Signature of the end of central directory record.
const END_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
/// Signature of the ZIP64 end of central directory locator.
const END64_LOCATOR_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x06, 0x07];
/// Signature of the ZIP64 end of central directory record.
const END64_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x06, 0x06];
/// Signature of a central directory entry.
const ENTRY_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];
/// Signature of an entry's own header.
const LOCAL_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];
/// Size of the end record without its comment.
const END_SIZE: usize = 22;
/// Size of the ZIP64 locator.
const END64_LOCATOR_SIZE: usize = 20;
/// Size of the fixed part of the ZIP64 end record that is read.
const END64_SIZE: usize = 56;
/// Size of the fixed part of a central directory entry.
const ENTRY_SIZE: usize = 46;
/// Size of the fixed part of an entry's own header.
const LOCAL_SIZE: usize = 30;
/// The longest comment an end record can carry.
const MAX_COMMENT: usize = u16::MAX as usize;
/// A 32-bit field with this value has its real value in the ZIP64 extra field.
const IN_EXTRA_32: u32 = u32::MAX;
/// A 16-bit count with this value has its real value in the ZIP64 end record.
const IN_EXTRA_16: u16 = u16::MAX;
/// Id of the ZIP64 extra field.
const ZIP64_EXTRA_ID: u16 = 1;
/// The largest central directory and the largest entry read, as a guard against broken files.
const MAX_READ: u64 = 1 << 30;

/// ZIP storage methods the paks use.
const METHOD_STORE: u16 = 0;
const METHOD_DEFLATE: u16 = 8;
const METHOD_OODLE: u16 = 15;

/// One entry of a pak's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// Path inside the pak, as the pak spells it.
    pub path: String,
    /// ZIP storage method.
    pub method: u16,
    /// Size of the stored bytes.
    pub compressed_size: u64,
    /// Size after decoding.
    pub uncompressed_size: u64,
    /// CRC32 of the decoded bytes.
    pub crc32: u32,
    /// Where the entry's own header starts in the file.
    pub header_offset: u64,
}

/// Error from reading a pak.
#[derive(Debug)]
pub enum PakDirError {
    /// The file could not be read.
    Io(std::io::Error),
    /// The file is not a ZIP archive this reader understands.
    Format(&'static str),
    /// An entry's bytes could not be decoded.
    Decode(String),
}

impl std::fmt::Display for PakDirError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Format(what) => write!(f, "not a readable pak: {what}"),
            Self::Decode(what) => write!(f, "{what}"),
        }
    }
}

impl From<std::io::Error> for PakDirError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from(u32_at(bytes, at)) | u64::from(u32_at(bytes, at + 4)) << 32
}

/// How many entries an end record says its directory has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryCount {
    /// The count of a ZIP64 end record.
    Exact(u64),
    /// The 16-bit count of a plain end record. Some paks of the client have this count at its
    /// highest value and no ZIP64 record (`SharedDataStrm-part10.pak`); the directory's own size
    /// then says where it ends.
    Low16(u16),
}

impl EntryCount {
    /// Whether a directory of `found` entries fits the count.
    fn fits(self, found: usize) -> bool {
        match self {
            Self::Exact(count) => found as u64 == count,
            Self::Low16(IN_EXTRA_16) => found >= usize::from(IN_EXTRA_16),
            Self::Low16(low) => found as u16 == low,
        }
    }
}

/// Where the central directory is: (offset, size, entries).
fn find_directory<R: Read + Seek>(reader: &mut R) -> Result<(u64, u64, EntryCount), PakDirError> {
    let length = reader.seek(SeekFrom::End(0))?;
    let tail_size = (END_SIZE + MAX_COMMENT + END64_LOCATOR_SIZE).min(length as usize);
    let tail_start = length - tail_size as u64;
    reader.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0; tail_size];
    reader.read_exact(&mut tail)?;
    let end = (0..=tail_size.saturating_sub(END_SIZE))
        .rev()
        .find(|&at| tail[at..at + 4] == END_SIGNATURE)
        .ok_or(PakDirError::Format("no end record"))?;
    let entries = u16_at(&tail, end + 10);
    let size = u32_at(&tail, end + 12);
    let offset = u32_at(&tail, end + 16);
    let locator = end
        .checked_sub(END64_LOCATOR_SIZE)
        .filter(|&at| tail[at..at + 4] == END64_LOCATOR_SIGNATURE);
    let Some(locator) = locator else {
        if size == IN_EXTRA_32 || offset == IN_EXTRA_32 {
            return Err(PakDirError::Format("no ZIP64 locator"));
        }
        return Ok((
            u64::from(offset),
            u64::from(size),
            EntryCount::Low16(entries),
        ));
    };
    reader.seek(SeekFrom::Start(u64_at(&tail, locator + 8)))?;
    let mut record = [0; END64_SIZE];
    reader.read_exact(&mut record)?;
    if record[..4] != END64_SIGNATURE {
        return Err(PakDirError::Format("no ZIP64 end record"));
    }
    Ok((
        u64_at(&record, 48),
        u64_at(&record, 40),
        EntryCount::Exact(u64_at(&record, 32)),
    ))
}

/// Reads the whole directory of a pak.
pub fn read_directory<R: Read + Seek>(reader: &mut R) -> Result<Vec<DirEntry>, PakDirError> {
    let (offset, size, count) = find_directory(reader)?;
    if size > MAX_READ {
        return Err(PakDirError::Format("directory too large"));
    }
    reader.seek(SeekFrom::Start(offset))?;
    let mut directory = vec![0; size as usize];
    reader.read_exact(&mut directory)?;
    let mut entries = Vec::new();
    let mut at = 0;
    while at + ENTRY_SIZE <= directory.len() && directory[at..at + 4] == ENTRY_SIGNATURE {
        let fixed = &directory[at..at + ENTRY_SIZE];
        let (name_size, extra_size, comment_size) = (
            usize::from(u16_at(fixed, 28)),
            usize::from(u16_at(fixed, 30)),
            usize::from(u16_at(fixed, 32)),
        );
        let name_at = at + ENTRY_SIZE;
        let extra_at = name_at + name_size;
        let next = extra_at + extra_size + comment_size;
        if next > directory.len() {
            return Err(PakDirError::Format("directory entry runs past the end"));
        }
        let mut entry = DirEntry {
            path: String::from_utf8_lossy(&directory[name_at..extra_at]).into_owned(),
            method: u16_at(fixed, 10),
            crc32: u32_at(fixed, 16),
            compressed_size: u64::from(u32_at(fixed, 20)),
            uncompressed_size: u64::from(u32_at(fixed, 24)),
            header_offset: u64::from(u32_at(fixed, 42)),
        };
        let needs = [
            u32_at(fixed, 24) == IN_EXTRA_32,
            u32_at(fixed, 20) == IN_EXTRA_32,
            u32_at(fixed, 42) == IN_EXTRA_32,
        ];
        if needs.contains(&true) {
            read_zip64_extra(
                &directory[extra_at..extra_at + extra_size],
                needs,
                &mut entry,
            )?;
        }
        entries.push(entry);
        at = next;
    }
    if at != directory.len() {
        return Err(PakDirError::Format("directory has bytes that are no entry"));
    }
    if !count.fits(entries.len()) {
        return Err(PakDirError::Format("directory entry count does not match"));
    }
    Ok(entries)
}

/// Takes the 64-bit values of an entry from its ZIP64 extra field. `needs` says which of the
/// uncompressed size, the compressed size and the header offset are there, in that order.
fn read_zip64_extra(
    extra: &[u8],
    needs: [bool; 3],
    entry: &mut DirEntry,
) -> Result<(), PakDirError> {
    const FIELD_HEADER: usize = 4;
    let mut at = 0;
    while at + FIELD_HEADER <= extra.len() {
        let (id, size) = (u16_at(extra, at), usize::from(u16_at(extra, at + 2)));
        let body = extra
            .get(at + FIELD_HEADER..at + FIELD_HEADER + size)
            .ok_or(PakDirError::Format("extra field runs past the end"))?;
        if id == ZIP64_EXTRA_ID {
            let mut values = body
                .as_chunks::<8>()
                .0
                .iter()
                .map(|value| u64::from_le_bytes(*value));
            let mut take = |wanted: bool, slot: &mut u64| -> Result<(), PakDirError> {
                if wanted {
                    *slot = values
                        .next()
                        .ok_or(PakDirError::Format("ZIP64 extra field too short"))?;
                }
                Ok(())
            };
            take(needs[0], &mut entry.uncompressed_size)?;
            take(needs[1], &mut entry.compressed_size)?;
            take(needs[2], &mut entry.header_offset)?;
            return Ok(());
        }
        at += FIELD_HEADER + size;
    }
    Err(PakDirError::Format("no ZIP64 extra field"))
}

/// Reads and decodes one entry, then checks its size and CRC32.
pub fn read_entry(
    file: &mut File,
    entry: &DirEntry,
    oodle: &dyn Decompressor,
) -> Result<Vec<u8>, PakDirError> {
    if entry.compressed_size > MAX_READ || entry.uncompressed_size > MAX_READ {
        return Err(PakDirError::Format("entry too large"));
    }
    file.seek(SeekFrom::Start(entry.header_offset))?;
    let mut local = [0; LOCAL_SIZE];
    file.read_exact(&mut local)?;
    if local[..4] != LOCAL_SIGNATURE {
        return Err(PakDirError::Format("no entry header at the entry's place"));
    }
    let skip = i64::from(u16_at(&local, 26)) + i64::from(u16_at(&local, 28));
    file.seek(SeekFrom::Current(skip))?;
    let mut stored = vec![0; entry.compressed_size as usize];
    file.read_exact(&mut stored)?;
    let expected = entry.uncompressed_size as usize;
    let data = match entry.method {
        METHOD_STORE => stored,
        METHOD_DEFLATE => {
            let mut out = Vec::with_capacity(expected);
            flate2::read::DeflateDecoder::new(stored.as_slice())
                .take(entry.uncompressed_size + 1)
                .read_to_end(&mut out)
                .map_err(|error| PakDirError::Decode(format!("{}: {error}", entry.path)))?;
            out
        }
        METHOD_OODLE => oodle
            .decompress(&stored, expected)
            .map_err(|error| PakDirError::Decode(format!("{}: {error}", entry.path)))?,
        other => {
            return Err(PakDirError::Decode(format!(
                "{}: storage method {other} is not supported",
                entry.path
            )));
        }
    };
    if data.len() != expected {
        return Err(PakDirError::Decode(format!(
            "{}: {} bytes after decoding, {expected} expected",
            entry.path,
            data.len()
        )));
    }
    if crc32fast::hash(&data) != entry.crc32 {
        return Err(PakDirError::Decode(format!(
            "{}: checksum mismatch",
            entry.path
        )));
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// A ZIP archive of stored entries, written by hand. With `zip64`, the sizes, the offsets and
    /// the end record use the 64-bit forms.
    fn archive(files: &[(&str, &[u8])], zip64: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for (name, data) in files {
            let offset = out.len() as u64;
            let crc = crc32fast::hash(data);
            out.extend(LOCAL_SIGNATURE);
            out.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend(crc.to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(name.as_bytes());
            out.extend(*data);

            let extra: Vec<u8> = if zip64 {
                let mut extra = ZIP64_EXTRA_ID.to_le_bytes().to_vec();
                extra.extend(24u16.to_le_bytes());
                extra.extend((data.len() as u64).to_le_bytes());
                extra.extend((data.len() as u64).to_le_bytes());
                extra.extend(offset.to_le_bytes());
                extra
            } else {
                Vec::new()
            };
            let narrow = |value: u64| if zip64 { IN_EXTRA_32 } else { value as u32 };
            directory.extend(ENTRY_SIGNATURE);
            directory.extend([20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            directory.extend(crc.to_le_bytes());
            directory.extend(narrow(data.len() as u64).to_le_bytes());
            directory.extend(narrow(data.len() as u64).to_le_bytes());
            directory.extend((name.len() as u16).to_le_bytes());
            directory.extend((extra.len() as u16).to_le_bytes());
            directory.extend([0; 10]);
            directory.extend(narrow(offset).to_le_bytes());
            directory.extend(name.as_bytes());
            directory.extend(extra);
        }
        let directory_offset = out.len() as u64;
        out.extend(&directory);
        if zip64 {
            let record_offset = out.len() as u64;
            out.extend(END64_SIGNATURE);
            out.extend(44u64.to_le_bytes());
            out.extend([45, 0, 45, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend((files.len() as u64).to_le_bytes());
            out.extend((files.len() as u64).to_le_bytes());
            out.extend((directory.len() as u64).to_le_bytes());
            out.extend(directory_offset.to_le_bytes());
            out.extend(END64_LOCATOR_SIGNATURE);
            out.extend(0u32.to_le_bytes());
            out.extend(record_offset.to_le_bytes());
            out.extend(1u32.to_le_bytes());
        }
        out.extend(END_SIGNATURE);
        out.extend([0; 4]);
        let narrow16 = if zip64 {
            IN_EXTRA_16
        } else {
            files.len() as u16
        };
        out.extend(narrow16.to_le_bytes());
        out.extend(narrow16.to_le_bytes());
        let narrow = |value: u64| if zip64 { IN_EXTRA_32 } else { value as u32 };
        out.extend(narrow(directory.len() as u64).to_le_bytes());
        out.extend(narrow(directory_offset).to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    const FILES: [(&str, &[u8]); 2] = [
        ("levels/a/region.heightmap", b"first file"),
        ("levels/a/b.capitals.json", b"{\"Capitals\": []}"),
    ];

    #[test]
    fn a_directory_lists_its_entries_in_both_forms() {
        for zip64 in [false, true] {
            let bytes = archive(&FILES, zip64);
            let entries = read_directory(&mut Cursor::new(&bytes)).expect("directory");
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].path, FILES[0].0);
            assert_eq!(entries[0].header_offset, 0);
            assert_eq!(entries[1].path, FILES[1].0);
            assert_eq!(entries[1].uncompressed_size, FILES[1].1.len() as u64);
            assert_eq!(entries[1].method, METHOD_STORE);
            let second = entries[1].header_offset as usize;
            assert_eq!(bytes[second..second + 4], LOCAL_SIGNATURE);
        }
    }

    #[test]
    fn a_plain_count_at_its_highest_value_fits_any_larger_directory() {
        assert!(EntryCount::Low16(2).fits(2));
        assert!(!EntryCount::Low16(2).fits(3));
        assert!(EntryCount::Low16(IN_EXTRA_16).fits(65_535));
        assert!(EntryCount::Low16(IN_EXTRA_16).fits(200_000));
        assert!(!EntryCount::Low16(IN_EXTRA_16).fits(100));
        assert!(EntryCount::Exact(70_000).fits(70_000));
        assert!(!EntryCount::Exact(70_000).fits(4_464));
    }

    #[test]
    fn a_file_that_is_no_archive_is_refused() {
        assert!(read_directory(&mut Cursor::new(b"not a zip".to_vec())).is_err());
        let mut cut = archive(&FILES, false);
        cut.truncate(cut.len() - 30);
        assert!(read_directory(&mut Cursor::new(cut)).is_err());
    }

    #[test]
    fn an_entry_reads_back_and_a_changed_one_fails_its_checksum() {
        struct NoOodle;
        impl Decompressor for NoOodle {
            fn decompress(
                &self,
                _input: &[u8],
                _size: usize,
            ) -> Result<Vec<u8>, nw_formats::pak::DecompressError> {
                Err(nw_formats::pak::DecompressError(
                    "not in this test".to_owned(),
                ))
            }
        }
        let mut bytes = archive(&FILES, false);
        let entries = read_directory(&mut Cursor::new(&bytes)).expect("directory");
        let path =
            std::env::temp_dir().join(format!("np-editor-pak-test-{}.pak", std::process::id()));
        std::fs::write(&path, &bytes).expect("write");
        let read = read_entry(&mut File::open(&path).expect("open"), &entries[1], &NoOodle);
        assert_eq!(read.expect("entry"), FILES[1].1);
        // Change one byte of the second file's data.
        let data_at = entries[1].header_offset as usize + LOCAL_SIZE + FILES[1].0.len();
        bytes[data_at] ^= 0xff;
        std::fs::write(&path, &bytes).expect("write");
        let read = read_entry(&mut File::open(&path).expect("open"), &entries[1], &NoOodle);
        std::fs::remove_file(&path).ok();
        assert!(matches!(read, Err(PakDirError::Decode(_))));
    }
}
