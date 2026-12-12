// SPDX-License-Identifier: GPL-3.0-or-later
//! A plain ZIP writer for the override pak: stored entries (method 0, as hundreds of entries of
//! the game's own paks are), no extra fields, no data descriptors, no ZIP64.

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
    let count = u16::try_from(entries.len()).ok()?;
    let mut out = Vec::new();
    let mut central = Vec::new();
    for entry in entries {
        let name = entry.path.as_bytes();
        let name_len = u16::try_from(name.len()).ok()?;
        let size = u32::try_from(entry.data.len()).ok()?;
        let offset = u32::try_from(out.len()).ok()?;
        let crc = crc32(&entry.data);
        put32(&mut out, LOCAL_HEADER_SIG);
        put16(&mut out, ZIP_VERSION);
        put16(&mut out, 0);
        put16(&mut out, METHOD_STORE);
        put16(&mut out, DOS_TIME);
        put16(&mut out, DOS_DATE);
        put32(&mut out, crc);
        put32(&mut out, size);
        put32(&mut out, size);
        put16(&mut out, name_len);
        put16(&mut out, 0);
        out.extend_from_slice(name);
        out.extend_from_slice(&entry.data);

        put32(&mut central, CENTRAL_HEADER_SIG);
        put16(&mut central, ZIP_VERSION);
        put16(&mut central, ZIP_VERSION);
        put16(&mut central, 0);
        put16(&mut central, METHOD_STORE);
        put16(&mut central, DOS_TIME);
        put16(&mut central, DOS_DATE);
        put32(&mut central, crc);
        put32(&mut central, size);
        put32(&mut central, size);
        put16(&mut central, name_len);
        put16(&mut central, 0);
        put16(&mut central, 0);
        put16(&mut central, 0);
        put16(&mut central, 0);
        put32(&mut central, 0);
        put32(&mut central, offset);
        central.extend_from_slice(name);
    }
    let central_offset = u32::try_from(out.len()).ok()?;
    let central_size = u32::try_from(central.len()).ok()?;
    out.extend_from_slice(&central);
    put32(&mut out, END_SIG);
    put16(&mut out, 0);
    put16(&mut out, 0);
    put16(&mut out, count);
    put16(&mut out, count);
    put32(&mut out, central_size);
    put32(&mut out, central_offset);
    put16(&mut out, 0);
    (out.len() as u64 <= MAX_ARCHIVE).then_some(out)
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
