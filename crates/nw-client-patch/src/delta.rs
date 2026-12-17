// SPDX-License-Identifier: GPL-3.0-or-later
//! Binary patches between two versions of one file: what a seasonal recipe
//! ([`crate::seasonal`]) carries for each file we edited, so the recipe holds our edits and never
//! the game's bytes.
//!
//! A patch is deflated. Inflated, it is the magic [`MAGIC`], the base's and the result's
//! lengths, then operations up to the end: `0`, offset, length (copy that range of the base) or
//! `1`, length, bytes (insert these bytes). Numbers are LEB128.

use std::collections::HashMap;
use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;

const MAGIC: &[u8; 4] = b"NPD1";
const COPY: u8 = 0;
const INSERT: u8 = 1;
/// Bytes that must match before a copy is used.
const BLOCK: usize = 16;
/// Largest result a patch may make.
pub const MAX_RESULT: u64 = 1 << 30;

/// A patch that cannot be applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeltaError {
    /// Not a patch, or cut short.
    #[error("not a patch: {0}")]
    Format(&'static str),
    /// Made against another base.
    #[error("the patch is for a base of {expected} bytes, not {found}")]
    Base {
        /// The base length it names.
        expected: u64,
        /// The base length given.
        found: u64,
    },
}

/// The patch that turns `base` into `target`.
pub fn diff(base: &[u8], target: &[u8]) -> Vec<u8> {
    let mut ops = Vec::new();
    ops.extend_from_slice(MAGIC);
    put(&mut ops, base.len() as u64);
    put(&mut ops, target.len() as u64);
    let mut index: HashMap<u64, usize> = HashMap::new();
    if base.len() >= BLOCK {
        for at in (0..=base.len() - BLOCK).rev() {
            index.insert(key(&base[at..at + BLOCK]), at);
        }
    }
    let mut pending = 0;
    let mut at = 0;
    while at + BLOCK <= target.len() {
        let found = index
            .get(&key(&target[at..at + BLOCK]))
            .copied()
            .filter(|from| base[*from..*from + BLOCK] == target[at..at + BLOCK]);
        let Some(mut from) = found else {
            at += 1;
            continue;
        };
        let mut len = BLOCK
            + base[from + BLOCK..]
                .iter()
                .zip(&target[at + BLOCK..])
                .take_while(|(a, b)| a == b)
                .count();
        while at > pending && from > 0 && base[from - 1] == target[at - 1] {
            at -= 1;
            from -= 1;
            len += 1;
        }
        insert(&mut ops, &target[pending..at]);
        ops.push(COPY);
        put(&mut ops, from as u64);
        put(&mut ops, len as u64);
        at += len;
        pending = at;
    }
    insert(&mut ops, &target[pending..]);
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
    // Writing to a Vec cannot fail.
    let _ = encoder.write_all(&ops);
    encoder.finish().unwrap_or_default()
}

/// `base` with `patch` applied.
///
/// # Errors
///
/// Returns [`DeltaError`] when the patch is damaged or was made against another base.
pub fn apply(base: &[u8], patch: &[u8]) -> Result<Vec<u8>, DeltaError> {
    let mut ops = Vec::new();
    DeflateDecoder::new(patch)
        .take(MAX_RESULT * 2)
        .read_to_end(&mut ops)
        .map_err(|_| DeltaError::Format("not deflated"))?;
    let mut ops = ops.as_slice();
    if ops.get(..MAGIC.len()) != Some(MAGIC.as_slice()) {
        return Err(DeltaError::Format("magic"));
    }
    ops = &ops[MAGIC.len()..];
    let base_len = take(&mut ops)?;
    let target_len = take(&mut ops)?;
    if base_len != base.len() as u64 {
        return Err(DeltaError::Base {
            expected: base_len,
            found: base.len() as u64,
        });
    }
    if target_len > MAX_RESULT {
        return Err(DeltaError::Format("result too large"));
    }
    let mut out = Vec::with_capacity(usize::try_from(target_len).unwrap_or(0));
    while let Some((&op, rest)) = ops.split_first() {
        ops = rest;
        match op {
            COPY => {
                let from = usize::try_from(take(&mut ops)?)
                    .map_err(|_| DeltaError::Format("copy out of range"))?;
                let len = usize::try_from(take(&mut ops)?)
                    .map_err(|_| DeltaError::Format("copy out of range"))?;
                let range = from
                    .checked_add(len)
                    .and_then(|end| base.get(from..end))
                    .ok_or(DeltaError::Format("copy out of range"))?;
                out.extend_from_slice(range);
            }
            INSERT => {
                let len = usize::try_from(take(&mut ops)?)
                    .map_err(|_| DeltaError::Format("insert cut short"))?;
                let bytes = ops
                    .get(..len)
                    .ok_or(DeltaError::Format("insert cut short"))?;
                out.extend_from_slice(bytes);
                ops = &ops[len..];
            }
            _ => return Err(DeltaError::Format("unknown operation")),
        }
        if out.len() as u64 > target_len {
            return Err(DeltaError::Format("result longer than named"));
        }
    }
    if out.len() as u64 != target_len {
        return Err(DeltaError::Format("result shorter than named"));
    }
    Ok(out)
}

fn key(block: &[u8]) -> u64 {
    let word = |at: usize| {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&block[at..at + 8]);
        u64::from_le_bytes(bytes)
    };
    (word(0) ^ word(8).rotate_left(29)).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

fn insert(ops: &mut Vec<u8>, bytes: &[u8]) {
    if !bytes.is_empty() {
        ops.push(INSERT);
        put(ops, bytes.len() as u64);
        ops.extend_from_slice(bytes);
    }
}

fn put(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn take(ops: &mut &[u8]) -> Result<u64, DeltaError> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = ops
            .split_first()
            .ok_or(DeltaError::Format("number cut short"))?;
        *ops = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(DeltaError::Format("number too long"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes that do not repeat: a simple generator, so the test needs no game file.
    fn noise(len: usize, seed: u64) -> Vec<u8> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (state >> 33) as u8
            })
            .collect()
    }

    #[test]
    fn a_patch_rebuilds_the_target_and_stays_small() {
        let base = noise(200_000, 1);
        let mut target = base.clone();
        target[5_000..5_010].copy_from_slice(b"winter!!!!");
        target.splice(90_000..90_000, b"a new tree".iter().copied());
        target.drain(150_000..150_400);
        target.extend_from_slice(b"tail");
        let patch = diff(&base, &target);
        assert!(patch.len() < 200, "patch of {} bytes", patch.len());
        assert_eq!(apply(&base, &patch), Ok(target));
    }

    #[test]
    fn edge_cases_round_trip() {
        let base = noise(5_000, 2);
        for (base, target) in [
            (Vec::new(), b"all new".to_vec()),
            (base.clone(), Vec::new()),
            (base.clone(), base.clone()),
            (b"short".to_vec(), b"shorter".to_vec()),
            (base.clone(), noise(3_000, 3)),
        ] {
            let patch = diff(&base, &target);
            assert_eq!(apply(&base, &patch), Ok(target));
        }
    }

    #[test]
    fn a_wrong_base_or_a_damaged_patch_is_refused() {
        let base = noise(10_000, 4);
        let mut target = base.clone();
        target[100] ^= 1;
        let patch = diff(&base, &target);
        assert_eq!(
            apply(&base[1..], &patch),
            Err(DeltaError::Base {
                expected: 10_000,
                found: 9_999
            })
        );
        assert!(apply(&base, &patch[..patch.len() / 2]).is_err());
        assert!(apply(&base, b"not a patch").is_err());
        // A copy past the base's end.
        let mut ops = MAGIC.to_vec();
        put(&mut ops, 4);
        put(&mut ops, 8);
        ops.push(COPY);
        put(&mut ops, 2);
        put(&mut ops, 8);
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&ops).expect("write");
        let bad = encoder.finish().expect("deflate");
        assert_eq!(
            apply(b"abcd", &bad),
            Err(DeltaError::Format("copy out of range"))
        );
    }
}
