// SPDX-License-Identifier: AGPL-3.0-or-later
//! The transmog state of the player (`MB::TransmogComponentReplicatedState`, class 5691,
//! player component 74): which appearances the player captured and owns, and whether its
//! inventory services are ready.
//!
//! **Observed (retail `2026-12-14-convergence-lost-presents`, the class's layout in
//! [`crate::member_layouts`]).** Slot 0 holds five children: `capturedArmorAppearances`,
//! `capturedWeaponAppearances`, `ownedArmorAppearances`, `ownedWeaponAppearances` (each a list
//! of 8-byte words sent in its full form: a bitset, one bit per appearance of the client's
//! armor or weapon appearance table) and `inventoryServicesReady` (one byte). Retail's own card
//! held the owned lists (60 and 52 words, 3,789 and 3,313 bits: the account owns every
//! appearance, `javelin.transmog-own-all-appearances`) with the flag 0; 0.9 s later, after the
//! login 5792, the captured lists and the flag 1.
//!
//! **Observed (live 2026-12-18).** The client's transmog screen asks the transmog component
//! (`TransmogRequestBus.IsTransmogSkinOwned`), which reads these lists, not the 5792
//! `SkinCollection`: with this state left empty every skin showed as not collected although all
//! 7,155 skins of the collection had arrived, and the screen's inventory services were never
//! ready. Which bit is which appearance is Unknown, so the state here is retail's own-all
//! bitsets ([`OWNED_ARMOR_APPEARANCES`], [`OWNED_WEAPON_APPEARANCES`]) for both pairs of lists.

use crate::payload::{BundleMember, MemberState};
use crate::slots::SLOT_0;
use crate::wire::{MessageError, Writer};

/// Type index of `MB::TransmogComponentReplicatedState`.
pub const TRANSMOG_STATE_TYPE_INDEX: u64 = 5691;
/// The player component that holds the transmog state.
pub const TRANSMOG_STATE_COMPONENT: u64 = 74;
/// The child byte of a whole state: the four lists and the ready flag.
const ALL_CHILDREN: u8 = 0b1_1111;
/// A list's header count of its full form.
const FULL_LIST: u64 = 0;
/// A list version that is present.
const VERSION_PRESENT: u8 = 1;
/// `inventoryServicesReady` set.
const READY: u8 = 1;

/// Retail's owned bitset (the own card of the capture above, every appearance owned).
pub const OWNED_ARMOR_APPEARANCES: [u64; 60] = [
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xff1f000000000000,
];
/// Retail's owned bitset (the own card of the capture above, every appearance owned).
pub const OWNED_WEAPON_APPEARANCES: [u64; 52] = [
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0xffffffffffff0100,
];

/// The own card's transmog state of a player who owns every appearance: retail's owned bitsets
/// as both the captured and the owned lists, at list `version`, with the inventory services
/// ready.
///
/// # Errors
///
/// Returns [`MessageError`] when a count does not fit its prefix code.
pub fn owns_every_appearance(version: u64) -> Result<BundleMember, MessageError> {
    let mut body = Writer::new();
    body.u8(SLOT_0).u8(ALL_CHILDREN);
    for words in [
        &OWNED_ARMOR_APPEARANCES[..],
        &OWNED_WEAPON_APPEARANCES[..],
        &OWNED_ARMOR_APPEARANCES[..],
        &OWNED_WEAPON_APPEARANCES[..],
    ] {
        body.prefixed(FULL_LIST)?
            .u8(VERSION_PRESENT)
            .wide_prefixed(version)
            .prefixed(words.len() as u64)?;
        for word in words {
            body.bytes(&word.to_le_bytes());
        }
    }
    body.u8(READY);
    Ok(BundleMember {
        component: TRANSMOG_STATE_COMPONENT,
        state: MemberState::Recorded {
            class: TRANSMOG_STATE_TYPE_INDEX,
            body: body.finish(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::member_layouts::{layout, skip_body};
    use crate::wire::Reader;

    #[test]
    fn the_state_reads_to_its_end_with_the_class_layout() {
        let member = owns_every_appearance(6).expect("member");
        assert_eq!(member.component, TRANSMOG_STATE_COMPONENT);
        let MemberState::Recorded { class, body } = &member.state else {
            panic!("recorded");
        };
        assert_eq!(*class, TRANSMOG_STATE_TYPE_INDEX);
        let mut reader = Reader::new(body);
        skip_body(layout(*class).expect("layout"), &mut reader).expect("body");
        assert!(reader.is_empty());
        // Slot 0, all five children, the first list's full form at version 6 with 60 words,
        // as retail's own card; the flag last.
        assert_eq!(body[..6], [SLOT_0, ALL_CHILDREN, 0, 1, 6, 60]);
        assert_eq!(body.last(), Some(&READY));
    }

    #[test]
    fn the_owned_bitsets_hold_retails_counts() {
        let bits = |words: &[u64]| words.iter().map(|word| word.count_ones()).sum::<u32>();
        assert_eq!(bits(&OWNED_ARMOR_APPEARANCES), 3_789);
        assert_eq!(bits(&OWNED_WEAPON_APPEARANCES), 3_313);
    }
}
