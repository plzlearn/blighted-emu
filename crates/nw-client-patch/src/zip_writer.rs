// SPDX-License-Identifier: GPL-3.0-or-later
//! A plain ZIP writer for the override pak: stored entries (method 0, as hundreds of entries of
//! the game's own paks are), no extra fields, no data descriptors, no ZIP64.

use std::io::Write;

const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_HEADER_SIG: u32 = 0x0201_4b50;
const END_SIG: u32 = 0x0605_4b50;
/// Version 2.0 (the version that stored and deflated entries need).
const ZIP_VERSION: u16 = 20;
const METHOD_STORE: u16 = 0;
/// 1980-01-01 00:00, the DOS epoch: the same bytes for the same content.
const DOS_TIME: u16 = 0;
const DOS_DATE: u16 = (1 << 5) | 1;
/// Largest archive this writer makes (no ZIP64).
const MAX_ARCHIVE: u64 = u32::MAX as u64;

/// One entry to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEntry {
    /// Path inside the archive.
    pub path: String,
    /// Contents.
    pub data: Vec<u8>,
}

/// Writes `entries` as a ZIP archive of stored entries. `None` when it would need ZIP64.
pub fn write_stored_zip(entries: &[StoredEntry]) -> Option<Vec<u8>> {
    let mut writer = StoredZipWriter::new(Vec::new());
    for entry in entries {
        writer.add(&entry.path, &entry.data).ok()?;
    }
    writer.finish().ok()
}

/// Writes a ZIP archive of stored entries one entry at a time, for archives too large to hold
/// in memory: the same bytes as [`write_stored_zip`] for the same entries.
#[derive(Debug)]
pub struct StoredZipWriter<W: Write> {
    out: W,
    written: u64,
    central: Vec<u8>,
    count: u16,
}

fn too_large(what: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("{what}: the archive would need ZIP64"),
    )
}

impl<W: Write> StoredZipWriter<W> {
    /// A writer into `out`.
    pub fn new(out: W) -> Self {
        Self {
            out,
            written: 0,
            central: Vec::new(),
            count: 0,
        }
    }

    /// Adds an entry `path` holding `data`.
    ///
    /// # Errors
    ///
    /// Fails when `out` fails or the archive would need ZIP64.
    pub fn add(&mut self, path: &str, data: &[u8]) -> std::io::Result<()> {
        let name = path.as_bytes();
        let name_len = u16::try_from(name.len()).map_err(|_| too_large(path))?;
        let size = u32::try_from(data.len()).map_err(|_| too_large(path))?;
        let offset = u32::try_from(self.written)
            .ok()
            .filter(|offset| u64::from(*offset) <= MAX_ARCHIVE)
            .ok_or_else(|| too_large(path))?;
        let count = self.count.checked_add(1).ok_or_else(|| too_large(path))?;
        let crc = crc32(data);
        let mut header = Vec::with_capacity(30 + name.len());
        put32(&mut header, LOCAL_HEADER_SIG);
        put16(&mut header, ZIP_VERSION);
        put16(&mut header, 0);
        put16(&mut header, METHOD_STORE);
        put16(&mut header, DOS_TIME);
        put16(&mut header, DOS_DATE);
        put32(&mut header, crc);
        put32(&mut header, size);
        put32(&mut header, size);
        put16(&mut header, name_len);
        put16(&mut header, 0);
        header.extend_from_slice(name);
        self.out.write_all(&header)?;
        self.out.write_all(data)?;
        self.written += header.len() as u64 + data.len() as u64;
        self.count = count;

        let central = &mut self.central;
        put32(central, CENTRAL_HEADER_SIG);
        put16(central, ZIP_VERSION);
        put16(central, ZIP_VERSION);
        put16(central, 0);
        put16(central, METHOD_STORE);
        put16(central, DOS_TIME);
        put16(central, DOS_DATE);
        put32(central, crc);
        put32(central, size);
        put32(central, size);
        put16(central, name_len);
        put16(central, 0);
        put16(central, 0);
        put16(central, 0);
        put16(central, 0);
        put32(central, 0);
        put32(central, offset);
        central.extend_from_slice(name);
        Ok(())
    }

    /// Writes the central directory and gives `out` back.
    ///
    /// # Errors
    ///
    /// Fails when `out` fails or the archive would need ZIP64.
    pub fn finish(mut self) -> std::io::Result<W> {
        let central_offset = u32::try_from(self.written).map_err(|_| too_large("directory"))?;
        let central_size = u32::try_from(self.central.len()).map_err(|_| too_large("directory"))?;
        let mut end = Vec::with_capacity(22);
        put32(&mut end, END_SIG);
        put16(&mut end, 0);
        put16(&mut end, 0);
        put16(&mut end, self.count);
        put16(&mut end, self.count);
        put32(&mut end, central_size);
        put32(&mut end, central_offset);
        put16(&mut end, 0);
        let total = self.written + self.central.len() as u64 + end.len() as u64;
        if total > MAX_ARCHIVE {
            return Err(too_large("archive"));
        }
        self.out.write_all(&self.central)?;
        self.out.write_all(&end)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

fn put16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use nw_formats::pak::{EntryMethod, PakArchive};
    use nw_oodle::KrakenDecompressor;
    use std::io::Cursor;
    use std::path::Path;

    #[test]
    fn the_pak_reader_reads_back_every_entry() {
        let entries = vec![
            StoredEntry {
                path: "lyshineui/escapemenu/escapemenu.luac".into(),
                data: b"\x04\x00\x1bLuaQ".to_vec(),
            },
            StoredEntry {
                path: "localization/en-us/globalcommontext.loc.xml".into(),
                data: "<resources>Ünïcode</resources>".as_bytes().to_vec(),
            },
            StoredEntry {
                path: "empty.txt".into(),
                data: Vec::new(),
            },
        ];
        let bytes = write_stored_zip(&entries).expect("written");
        let mut pak =
            PakArchive::from_reader(Cursor::new(bytes.clone()), Path::new("t.pak")).expect("opens");
        let listed = pak.entries().expect("entries");
        assert_eq!(listed.len(), 3);
        for (entry, wanted) in listed.iter().zip(&entries) {
            assert_eq!(entry.path, wanted.path);
            assert_eq!(entry.method, EntryMethod::Store);
            let data = pak.read(entry, &KrakenDecompressor).expect("read");
            assert_eq!(data, wanted.data, "CRC and size checked by the reader");
        }
        assert_eq!(
            write_stored_zip(&entries).expect("again"),
            bytes,
            "same bytes"
        );
    }

    #[test]
    fn the_crc_is_the_ieee_crc() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }
}
