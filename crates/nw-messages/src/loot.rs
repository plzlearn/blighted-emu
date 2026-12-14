// SPDX-License-Identifier: AGPL-3.0-or-later
//! The player states of a mob's loot bag (loot note 2026-09-18, retail kill at ledger
//! `newchar-retail-2026-09-18` 1792696951908): `MB::LootTrackerComponentReplicatedState` (type
//! 982, player component 33) lists the bags whose loot is the player's, and
//! `MB::GlobalStorageComponentReplicatedState` (type 2938, component 77) the items of each
//! storage the client asked for (`GlobalStorageComponentServerFacet_SetReplicateStorage`, 387).
//!
//! Both have one slot. The loot tracker's child 0 is its `m_lootDataMap` in the replicated list
//! form ([`FullList`]; reader `FUN_143728b00`, element `FUN_143728d60`), and its child 5 its
//! `m_lootLimitDataMap` in the same form (reader `FUN_14377a810`: the list's version and count,
//! then per entry a u32 key and the element `FUN_145ce8230`: u64, u64, u16, u8). Its other
//! children (`m_lootCollectibles`, ...) are not encoded here.
//!
//! The global storage has four children (constructor `FUN_142cf4be0`; proof
//! `quest-recheck/wire-2932-2938.md`, section 2), each map keyed by the 16-byte storage id in the
//! keyed map form ([`KeyedList`]): `m_globalItemMap` (`FUN_142d1c0c0`: each storage's item
//! records), `m_overflowItemCount` (a u32), `m_weightMap` and `m_slotCountMap` (a u32 per storage).
//! Retail sends every map whole and as a delta: the item map's delta adds, replaces
//! (`Playthrough_Part_20` 1704.295 s) and removes (1704.429 s) one storage; the weight and slot
//! count maps go whole with the own card and as one changed entry after each deposit, take or
//! transfer (`Playthrough_Part_19` 113.582 s).

use crate::items::{FullList, ItemRecord};
use crate::keyed_list::KeyedList;
use crate::slots::{SLOT_0, children_mask, read_slot_0, write_children};
use crate::wire::{MessageError, RAW_ID_LEN, Reader, Writer};

/// Type index of `MB::LootTrackerComponentReplicatedState`.
pub const LOOT_TRACKER_TYPE_INDEX: u64 = 982;
/// Type index of `MB::GlobalStorageComponentReplicatedState`.
pub const GLOBAL_STORAGE_TYPE_INDEX: u64 = 2938;
/// The player component of the loot tracker.
pub const LOOT_TRACKER_COMPONENT: u64 = 33;
/// The player component of the global storage.
pub const GLOBAL_STORAGE_COMPONENT: u64 = 77;

/// Children of the loot tracker's slot 0 (`m_lootDataMap`, `m_lootCollectibles`,
/// `m_failedRollBonusPercent`, `m_slayerScriptDataMap`, `m_lootDivertMap`,
/// `m_lootLimitDataMap`).
const LOOT_TRACKER_CHILDREN: u8 = 6;
/// Children of the global storage's slot 0 (`m_globalItemMap`, `m_overflowItemCount`,
/// `m_weightMap`, `m_slotCountMap`).
const GLOBAL_STORAGE_CHILDREN: u8 = 4;
/// `m_globalItemMap`.
const ITEM_MAP_CHILD: u8 = 0;
/// `m_overflowItemCount`.
const OVERFLOW_CHILD: u8 = 1;
/// `m_weightMap`.
const WEIGHT_CHILD: u8 = 2;
/// `m_slotCountMap`.
const SLOT_COUNT_CHILD: u8 = 3;
/// The loot tracker's `m_lootDataMap`.
const LOOT_DATA_CHILD: u8 = 0;
/// The loot tracker's `m_lootLimitDataMap`.
const LOOT_LIMIT_CHILD: u8 = 5;
const LOOT_TRACKER_FIELD: &str = "loot tracker";
const GLOBAL_STORAGE_FIELD: &str = "global storage";

/// `m_lootState` of a bag whose loot was rolled and is not taken (retail 1 at the kill).
pub const LOOT_ROLLED: u32 = 1;
/// `m_lootState` of a bag the player looted (retail 2 at the take).
pub const LOOT_TAKEN: u32 = 2;
/// `m_lootType` of a point of interest's loot: a chest the player opened (craft2 report: retail
/// 0 at each chest's open; the client's enum names it `POILoot`).
pub const LOOT_POI: u32 = 0;
/// `m_lootType` of a creature's loot (retail 1 for every mob bag).
pub const LOOT_CREATURE: u32 = 1;
/// `m_lootType` of a bag of items its owner dropped (retail 5 at each drop, open-world
/// `item_actions`).
pub const LOOT_DROPPED: u32 = 5;
/// `m_lootType` of a broken quest object (Observed: Grace's nodules, retail newchar 2026-09-18).
pub const LOOT_QUEST_OBJECT: u32 = 4;

/// One bag of the loot tracker: `InstancedLootData` (`FUN_14376b520`) keyed by the bag id.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackedLoot {
    /// The bag's entity id (its `GdeRef`).
    pub bag: [u8; RAW_ID_LEN],
    /// `m_lootState`: [`LOOT_ROLLED`], [`LOOT_TAKEN`].
    pub state: u32,
    /// `m_lootType`: [`LOOT_CREATURE`].
    pub kind: u32,
    /// `m_resetTime`, unix ns.
    pub reset_ns: u64,
    /// `m_lootedTime`, unix ns.
    pub looted_ns: u64,
    /// `m_requiresPrivilegedLooters`.
    pub privileged: bool,
    /// `m_position`.
    pub position: [f32; 3],
    /// `m_interactTag`.
    pub interact_tag: u32,
    /// The byte after `m_interactTag` (its name is not reflected; retail 0 to 4, the best rarity
    /// of the bag's items for gear: Observed, loot note).
    pub rarity: u8,
}

impl TrackedLoot {
    fn read(reader: &mut Reader<'_>) -> Result<Self, MessageError> {
        Ok(Self {
            bag: reader.raw_id()?,
            state: reader.u32()?,
            kind: reader.u32()?,
            reset_ns: reader.u64()?,
            looted_ns: reader.u64()?,
            privileged: reader.boolean()?,
            position: [reader.f32()?, reader.f32()?, reader.f32()?],
            interact_tag: reader.u32()?,
            rarity: reader.u8()?,
        })
    }

    fn write(&self, writer: &mut Writer) {
        writer
            .bytes(&self.bag)
            .u32(self.state)
            .u32(self.kind)
            .u64(self.reset_ns)
            .u64(self.looted_ns)
            .boolean(self.privileged);
        for axis in self.position {
            writer.f32(axis);
        }
        writer.u32(self.interact_tag).u8(self.rarity);
    }
}

/// One count of the player's loot limits: an entry of `m_lootLimitDataMap`
/// (`nw_content::loot_limits` has what the values mean).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LootLimitEntry {
    /// The key: the CRC-32 of the lowercase `LootLimitID`.
    pub key: u32,
    /// The first time, unix ns: the last count, or the end of a count at its limit.
    pub first_ns: u64,
    /// The end of the count, unix ns.
    pub ends_ns: u64,
    /// The count.
    pub count: u16,
    /// The last byte (its name is not reflected; retail 0 in all 1,406 entries).
    pub last: u8,
}

impl LootLimitEntry {
    fn read(reader: &mut Reader<'_>) -> Result<Self, MessageError> {
        Ok(Self {
            key: reader.u32()?,
            first_ns: reader.u64()?,
            ends_ns: reader.u64()?,
            count: reader.u16()?,
            last: reader.u8()?,
        })
    }

    fn write(&self, writer: &mut Writer) {
        writer
            .u32(self.key)
            .u64(self.first_ns)
            .u64(self.ends_ns)
            .u16(self.count)
            .u8(self.last);
    }
}

/// The loot tracker: `m_lootDataMap` and `m_lootLimitDataMap`, each when sent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LootTrackerState {
    /// The player's bags.
    pub loot: Option<FullList<TrackedLoot>>,
    /// The counts of the player's loot limits.
    pub limits: Option<FullList<LootLimitEntry>>,
}

impl LootTrackerState {
    /// Reads the state from the bundle path.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] when the body ends early, sets a child other than 0 and 5, or
    /// a map is a delta.
    pub fn read(reader: &mut Reader<'_>) -> Result<Self, MessageError> {
        let mut state = Self::default();
        read_slot_0(
            reader,
            LOOT_TRACKER_FIELD,
            LOOT_TRACKER_CHILDREN,
            |reader, child| {
                match child {
                    LOOT_DATA_CHILD => {
                        state.loot = Some(FullList::read(reader, TrackedLoot::read)?);
                    }
                    LOOT_LIMIT_CHILD => {
                        state.limits = Some(FullList::read(reader, LootLimitEntry::read)?);
                    }
                    _ => {
                        return Err(MessageError::Unsized {
                            field: LOOT_TRACKER_FIELD,
                            byte: child,
                        });
                    }
                }
                Ok(())
            },
        )?;
        Ok(state)
    }

    /// Writes the state for the bundle path; without a map the slot is not sent.
    ///
    /// # Errors
    ///
    /// Never fails today; the list writer's form keeps the signature of the other states.
    pub fn write(&self, writer: &mut Writer) -> Result<(), MessageError> {
        let mut present = [false; LOOT_TRACKER_CHILDREN as usize];
        present[usize::from(LOOT_DATA_CHILD)] = self.loot.is_some();
        present[usize::from(LOOT_LIMIT_CHILD)] = self.limits.is_some();
        let children = children_mask(&present);
        if children == 0 {
            writer.u8(0);
            return Ok(());
        }
        writer.u8(SLOT_0);
        write_children(
            writer,
            children,
            LOOT_TRACKER_CHILDREN,
            |writer, child| match (child, &self.loot, &self.limits) {
                (LOOT_DATA_CHILD, Some(loot), _) => loot.write(writer, |writer, loot| {
                    loot.write(writer);
                    Ok(())
                }),
                (LOOT_LIMIT_CHILD, _, Some(limits)) => limits.write(writer, |writer, limit| {
                    limit.write(writer);
                    Ok(())
                }),
                _ => Ok(()),
            },
        )
    }
}

/// The global storage's item map: each storage's item records, whole or as changes (a change
/// with no value removes the storage).
pub type StorageMap = KeyedList<[u8; RAW_ID_LEN], Vec<ItemRecord>>;
/// A weight or slot count map of the global storage: a u32 per storage, whole or as changes.
pub type StorageCounts = KeyedList<[u8; RAW_ID_LEN], u32>;

/// The global storage, each child when sent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GlobalStorageState {
    /// `m_globalItemMap`: the items of the storages the client asked for.
    pub storages: Option<StorageMap>,
    /// `m_overflowItemCount` (Inferred: the items over a storage's slot cap; one retail ledger,
    /// `Hive_Container`).
    pub overflow: Option<u32>,
    /// `m_weightMap`: each storage's weight, in the item table's unit (a tenth of the shown kg).
    pub weights: Option<StorageCounts>,
    /// `m_slotCountMap`: each storage's stacks.
    pub slot_counts: Option<StorageCounts>,
}

impl GlobalStorageState {
    /// Takes the children `later` sends in place of this state's, and keeps the others.
    pub fn merge(&mut self, later: Self) {
        self.storages = later.storages.or(self.storages.take());
        self.overflow = later.overflow.or(self.overflow);
        self.weights = later.weights.or(self.weights.take());
        self.slot_counts = later.slot_counts.or(self.slot_counts.take());
    }

    /// Reads the state from the bundle path.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] when the body ends early or a map does not read.
    pub fn read(reader: &mut Reader<'_>) -> Result<Self, MessageError> {
        let mut state = Self::default();
        read_slot_0(
            reader,
            GLOBAL_STORAGE_FIELD,
            GLOBAL_STORAGE_CHILDREN,
            |reader, child| {
                match child {
                    ITEM_MAP_CHILD => state.storages = Some(KeyedList::read(reader, read_items)?),
                    OVERFLOW_CHILD => state.overflow = Some(reader.u32()?),
                    WEIGHT_CHILD => state.weights = Some(KeyedList::read(reader, read_count)?),
                    SLOT_COUNT_CHILD => {
                        state.slot_counts = Some(KeyedList::read(reader, read_count)?);
                    }
                    _ => {
                        return Err(MessageError::Unsized {
                            field: GLOBAL_STORAGE_FIELD,
                            byte: child,
                        });
                    }
                }
                Ok(())
            },
        )?;
        Ok(state)
    }

    /// Writes the state for the bundle path; without a child the slot is not sent.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] when an item does not fit its packed form.
    pub fn write(&self, writer: &mut Writer) -> Result<(), MessageError> {
        let mut present = [false; GLOBAL_STORAGE_CHILDREN as usize];
        present[usize::from(ITEM_MAP_CHILD)] = self.storages.is_some();
        present[usize::from(OVERFLOW_CHILD)] = self.overflow.is_some();
        present[usize::from(WEIGHT_CHILD)] = self.weights.is_some();
        present[usize::from(SLOT_COUNT_CHILD)] = self.slot_counts.is_some();
        let children = children_mask(&present);
        if children == 0 {
            writer.u8(0);
            return Ok(());
        }
        writer.u8(SLOT_0);
        let write_count = |writer: &mut Writer, count: &u32| {
            writer.u32(*count);
            Ok(())
        };
        write_children(
            writer,
            children,
            GLOBAL_STORAGE_CHILDREN,
            |writer, child| match child {
                ITEM_MAP_CHILD => self.storages.as_ref().map_or(Ok(()), |map| {
                    map.write(writer, |writer, items| write_items(writer, items))
                }),
                OVERFLOW_CHILD => {
                    if let Some(overflow) = self.overflow {
                        writer.u32(overflow);
                    }
                    Ok(())
                }
                WEIGHT_CHILD => self
                    .weights
                    .as_ref()
                    .map_or(Ok(()), |map| map.write(writer, write_count)),
                SLOT_COUNT_CHILD => self
                    .slot_counts
                    .as_ref()
                    .map_or(Ok(()), |map| map.write(writer, write_count)),
                _ => Ok(()),
            },
        )
    }
}

/// Reads one storage's weight or stack count.
fn read_count(reader: &mut Reader<'_>) -> Result<u32, MessageError> {
    reader.u32()
}

/// Reads one storage's item records: their count, then each record.
fn read_items(reader: &mut Reader<'_>) -> Result<Vec<ItemRecord>, MessageError> {
    let count = reader.wide_prefixed()?;
    (0..count).map(|_| ItemRecord::read(reader)).collect()
}

/// Writes one storage's item records ([`read_items`]).
fn write_items(writer: &mut Writer, items: &[ItemRecord]) -> Result<(), MessageError> {
    // A `usize` count fits 64 bits.
    writer.wide_prefixed(items.len() as u64);
    items.iter().try_for_each(|item| item.write(writer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gear::tests::hex as bytes;
    use crate::items::{ITEM_BOUND, SYNC_OWNED};
    use crate::keyed_list::MapChange;

    /// The retail bodies of the kill (loot note): the bag at the kill (982 at +57 ms, without
    /// its `m_lootLimitDataMap`), the bag looted (+4323 ms), the storage of the bag (2938 at
    /// +1322 ms) and the storage emptied (+4323 ms).
    const BAG: &str = "b88319b3219d456295f52fb304838f5c";
    const TRACKED: &str = "01010001d32e0401b88319b3219d456295f52fb304838f5c0000000100000001\
        18e0f0a7090e9e1818e0f0612fa9e55001461a0925450e80f8422bb0870000000001";
    const LOOTED: &str = "01010001d3320401b88319b3219d456295f52fb304838f5c0000000200000001\
        18e0f062e1797b6418e0f0612fa9e55001461a0925450e80f8422bb0870000000001";
    const STORED: &str = "01010001d92f0401b88319b3219d456295f52fb304838f5c0100013a1693c3d974\
        b82e006eb312b51600000000000000f4fe8f529320415e936ee41c7483ea90010000000000000000";
    const EMPTIED: &str = "01010001d3320400";

    fn bag() -> [u8; RAW_ID_LEN] {
        bytes(BAG).try_into().expect("bag id")
    }

    fn tracked(state: u32, version: u64, reset_ns: u64) -> LootTrackerState {
        LootTrackerState {
            loot: Some(FullList {
                version: Some(version),
                elements: vec![TrackedLoot {
                    bag: bag(),
                    state,
                    kind: LOOT_CREATURE,
                    reset_ns,
                    looted_ns: 0x18e0_f061_2fa9_e550,
                    privileged: true,
                    position: [9858.286, 2280.0605, 42.92239],
                    interact_tag: 0,
                    rarity: 1,
                }],
            }),
            limits: None,
        }
    }

    fn written(state: &LootTrackerState) -> Vec<u8> {
        let mut writer = Writer::new();
        state.write(&mut writer).expect("write");
        writer.finish()
    }

    #[test]
    fn the_loot_tracker_writes_the_retail_bodies() {
        const KILL_VERSION: u64 = 34_259;
        const TAKE_VERSION: u64 = 34_387;
        let at_kill = tracked(LOOT_ROLLED, KILL_VERSION, 0x18e0_f0a7_090e_9e18);
        assert_eq!(written(&at_kill), bytes(TRACKED));
        let looted = tracked(LOOT_TAKEN, TAKE_VERSION, 0x18e0_f062_e179_7b64);
        assert_eq!(written(&looted), bytes(LOOTED));
        let body = bytes(LOOTED);
        let mut reader = Reader::new(&body);
        assert_eq!(LootTrackerState::read(&mut reader), Ok(looted));
        assert!(reader.is_empty());
        assert_eq!(written(&LootTrackerState::default()), [0]);
    }

    #[test]
    fn the_global_storage_writes_the_retail_bodies() {
        const STORE_VERSION: u64 = 34_297;
        const EMPTY_VERSION: u64 = 34_387;
        let item = ItemRecord {
            quantity: 1,
            sync_reason: SYNC_OWNED,
            container_slot: None,
            item_index: 23_228,
            durability: 3_000,
            max_durability: 3_000,
            counter: 0,
            gear_score: 110,
            perks: [1_203, 1_461, 0, 0, 0],
            instance: bytes("f4fe8f529320415e936ee41c7483ea90")
                .try_into()
                .expect("id"),
            flags: ITEM_BOUND,
            ..ItemRecord::EMPTY_SLOT
        };
        let stored = GlobalStorageState {
            storages: Some(KeyedList::full(STORE_VERSION, vec![(bag(), vec![item])])),
            ..GlobalStorageState::default()
        };
        let write = |state: &GlobalStorageState| {
            let mut writer = Writer::new();
            state.write(&mut writer).expect("write");
            writer.finish()
        };
        assert_eq!(write(&stored), bytes(STORED));
        let emptied = GlobalStorageState {
            storages: Some(KeyedList::full(EMPTY_VERSION, Vec::new())),
            ..GlobalStorageState::default()
        };
        assert_eq!(write(&emptied), bytes(EMPTIED));
        let body = bytes(STORED);
        let mut reader = Reader::new(&body);
        assert_eq!(GlobalStorageState::read(&mut reader), Ok(stored));
        assert!(reader.is_empty());
    }

    #[test]
    fn the_storage_amounts_go_as_children_2_and_3_and_read_back() {
        const VERSION: u64 = 5;
        let amounts = |amount| {
            Some(FullList {
                version: Some(VERSION),
                elements: vec![StorageAmount {
                    storage: bag(),
                    amount,
                }],
            })
        };
        let state = GlobalStorageState {
            weights: amounts(739),
            slot_counts: amounts(3),
            ..GlobalStorageState::default()
        };
        let mut writer = Writer::new();
        state.write(&mut writer).expect("write");
        let body = writer.finish();
        // The slot, then children 2 and 3 of 4 (mask 0b1100).
        assert_eq!(body[..2], [SLOT_0, 0b1100]);
        let mut reader = Reader::new(&body);
        assert_eq!(GlobalStorageState::read(&mut reader), Ok(state));
        assert!(reader.is_empty());
    }

    #[test]
    fn another_child_is_unsized() {
        // Child 1 (`m_lootCollectibles`) after the map.
        let mut body = bytes(TRACKED);
        body[1] = 0x03;
        assert!(matches!(
            LootTrackerState::read(&mut Reader::new(&body)),
            Err(MessageError::Unsized { .. })
        ));
    }

    /// The retail state at the kill (ledger `newchar-retail-2026-09-18` 1792696951965): the bag
    /// (child 0) and the count of `2hWarhammer_FTUE_CorruptedSailer_V2` (child 5), both maps at
    /// the same version.
    const TRACKED_WITH_LIMIT: &str = "01210001d32e0401b88319b3219d456295f52fb304838f5c00000001\
        0000000118e0f0a7090e9e1818e0f0612fa9e55001461a0925450e80f8422bb08700000000010001d32e04\
        0132c77cf418e2574f910f754818e2574f910f7548000100";
    /// The retail `m_lootLimitDataMap` of the login state of ledger `nightaven`
    /// (1789758345255): six counts, ended ones too.
    const LOGIN_LIMITS: &str = "0001d9e90506863500b017a7a4fc23bd6fb817a7a616cbca0944000100\
        f5c2c85717a7a48847eb484817a7a616b8cc8d08000300cd60623017a753820698349817a7578235737f80\
        000300e64428531791f0ce2514b04417922630d687db340001001c894dc218d4fd58fbc49d1818d55f4a8c\
        a93ad4033900ddbd0ff6186d01f99d8eb5c0186d01f99d8eb5c0000300";
    /// A slot byte and a child byte that sets child 5 only.
    const LIMITS_ONLY: &str = "0120";

    #[test]
    fn the_loot_limit_map_writes_the_retail_bodies() {
        const KILL_VERSION: u64 = 34_259;
        const LOGIN_VERSION: u64 = 48_441;
        // Tuesday 2026-10-27 09:00 UTC with the kill's sub-second part.
        const WEEKLY_END_NS: u64 = 1_793_091_600_894_621_000;
        let mut at_kill = tracked(LOOT_ROLLED, KILL_VERSION, 0x18e0_f0a7_090e_9e18);
        at_kill.limits = Some(FullList {
            version: Some(KILL_VERSION),
            elements: vec![LootLimitEntry {
                key: 0x32c7_7cf4,
                first_ns: WEEKLY_END_NS,
                ends_ns: WEEKLY_END_NS,
                count: 1,
                last: 0,
            }],
        });
        assert_eq!(written(&at_kill), bytes(TRACKED_WITH_LIMIT));
        let body = bytes(TRACKED_WITH_LIMIT);
        let mut reader = Reader::new(&body);
        assert_eq!(LootTrackerState::read(&mut reader), Ok(at_kill));
        assert!(reader.is_empty());

        let body = bytes(&format!("{LIMITS_ONLY}{LOGIN_LIMITS}"));
        let mut reader = Reader::new(&body);
        let login = LootTrackerState::read(&mut reader).expect("read");
        assert!(reader.is_empty());
        assert_eq!(login.loot, None);
        let limits = login.limits.as_ref().expect("limits");
        assert_eq!(limits.version, Some(LOGIN_VERSION));
        assert_eq!(limits.elements.len(), 6);
        assert_eq!(
            limits.elements[4],
            LootLimitEntry {
                key: 0x1c89_4dc2,
                first_ns: 1_789_333_510_595_845_400,
                ends_ns: 1_789_441_200_741_759_700,
                count: 825,
                last: 0,
            },
            "the `UmbralCurrency` count"
        );
        assert_eq!(written(&login), body);
    }

    fn storage_round_trip(body: &str) -> GlobalStorageState {
        let body = bytes(body);
        let mut reader = Reader::new(&body);
        let state = GlobalStorageState::read(&mut reader).expect("read");
        assert!(reader.is_empty());
        let mut writer = Writer::new();
        state.write(&mut writer).expect("write");
        assert_eq!(writer.finish(), body);
        state
    }

    /// The retail storage chest of the weight and slot count bodies (its low 8 bytes are 0).
    const STORAGE_CHEST: &str = "b325909b3cc6434f0000000000000000";

    fn storage_chest() -> [u8; RAW_ID_LEN] {
        bytes(STORAGE_CHEST).try_into().expect("storage id")
    }

    /// One changed count of [`storage_chest`] at `version`.
    fn chest_change(version: u64, count: u32) -> StorageCounts {
        KeyedList::Changes(vec![MapChange {
            key: storage_chest(),
            version: Some(version),
            value: Some(count),
        }])
    }

    /// Retail `SQ-Everfall-1 ... Salting-the-Earth` 51.404 s, the login body: the item map whole
    /// and empty, the weight and slot count maps whole with the one storage chest.
    const RETAIL_LOGIN: &str = "010d0001c420080000\
        01c4200801b325909b3cc6434f0000000000000000000008d8\
        0001c4200801b325909b3cc6434f000000000000000000000051";

    #[test]
    fn the_retail_login_weight_maps_round_trip() {
        const VERSION: u64 = 66_564;
        const WEIGHT: u32 = 2_264;
        const STACKS: u32 = 81;
        assert_eq!(
            storage_round_trip(RETAIL_LOGIN),
            GlobalStorageState {
                storages: Some(KeyedList::full(VERSION, Vec::new())),
                overflow: None,
                weights: Some(KeyedList::full(VERSION, vec![(storage_chest(), WEIGHT)])),
                slot_counts: Some(KeyedList::full(VERSION, vec![(storage_chest(), STACKS)])),
            }
        );
    }

    /// Retail `Playthrough_Part_19` 113.582 s: after a deposit of 100 `PotionHealthT5` (weight 5
    /// each), one changed entry of the weight and slot count maps at the container change's
    /// version.
    const RETAIL_DEPOSIT: &str = "010c0101b325909b3cc6434f0000000000000000019937\
        00001c280101b325909b3cc6434f000000000000000001993700000043";

    #[test]
    fn the_retail_deposit_weight_change_round_trips() {
        const VERSION: u64 = 3_545;
        const WEIGHT: u32 = 7_208;
        const STACKS: u32 = 67;
        assert_eq!(
            storage_round_trip(RETAIL_DEPOSIT),
            GlobalStorageState {
                weights: Some(chest_change(VERSION, WEIGHT)),
                slot_counts: Some(chest_change(VERSION, STACKS)),
                ..GlobalStorageState::default()
            }
        );
    }

    /// Retail `Playthrough_Part_20` 1704.295 s: a bag added to the item map in the delta form
    /// (after the client's 387); 134 ms later the same bag removed (mask bit 0, no value).
    const BAG_ADDED: &str = "01010101e4dc0a029d063f28faacc9a3bf504a4701d5d51301\
        00013a1692bbddb8ae0b009d0ba70d950e9e0d8911930e0000000028db013c8a21461ba93dbe734959f5a9\
        010000000000000000";
    const BAG_REMOVED: &str = "01010100e4dc0a029d063f28faacc9a3bf504a4701d9d513";
    const ADDED_BAG: &str = "e4dc0a029d063f28faacc9a3bf504a47";

    #[test]
    fn the_retail_bag_add_and_removal_round_trip() {
        const ADD_VERSION: u64 = 162_485;
        const REMOVE_VERSION: u64 = 162_489;
        let added_bag: [u8; RAW_ID_LEN] = bytes(ADDED_BAG).try_into().expect("bag id");
        let added = storage_round_trip(BAG_ADDED);
        let Some(KeyedList::Changes(changes)) = &added.storages else {
            panic!("a delta of the item map: {added:?}");
        };
        let [change] = changes.as_slice() else {
            panic!("one change: {changes:?}");
        };
        assert_eq!((change.key, change.version), (added_bag, Some(ADD_VERSION)));
        let items = change.value.as_ref().expect("the bag's items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].quantity, 1);
        assert_eq!(
            storage_round_trip(BAG_REMOVED),
            GlobalStorageState {
                storages: Some(KeyedList::Changes(vec![MapChange {
                    key: added_bag,
                    version: Some(REMOVE_VERSION),
                    value: None,
                }])),
                ..GlobalStorageState::default()
            }
        );
    }

    #[test]
    fn a_later_state_merges_its_children_into_the_earlier() {
        const ANSWER_VERSION: u64 = 7;
        const CHANGE_VERSION: u64 = 9;
        let mut earlier = GlobalStorageState {
            storages: Some(KeyedList::full(ANSWER_VERSION, Vec::new())),
            ..GlobalStorageState::default()
        };
        earlier.merge(GlobalStorageState {
            weights: Some(chest_change(CHANGE_VERSION, 1)),
            slot_counts: Some(chest_change(CHANGE_VERSION, 1)),
            ..GlobalStorageState::default()
        });
        assert_eq!(
            earlier,
            GlobalStorageState {
                storages: Some(KeyedList::full(ANSWER_VERSION, Vec::new())),
                overflow: None,
                weights: Some(chest_change(CHANGE_VERSION, 1)),
                slot_counts: Some(chest_change(CHANGE_VERSION, 1)),
            }
        );
    }

    /// Retail `Hive_Container` 41.500 s: the overflow count alone; 85.795 s: the overflow back
    /// to 0 with a weight and slot count change.
    const RETAIL_OVERFLOW: &str = "010200000003";
    const RETAIL_OVERFLOW_CLEARED: &str = "010e00000000\
        0101b325909b3cc6434f000000000000000001901a00005ca7\
        0101b325909b3cc6434f000000000000000001901a000001f5";

    #[test]
    fn the_retail_overflow_count_round_trips() {
        const OVERFLOW: u32 = 3;
        const VERSION: u64 = 1_680;
        const WEIGHT: u32 = 23_719;
        const STACKS: u32 = 501;
        assert_eq!(
            storage_round_trip(RETAIL_OVERFLOW),
            GlobalStorageState {
                overflow: Some(OVERFLOW),
                ..GlobalStorageState::default()
            }
        );
        assert_eq!(
            storage_round_trip(RETAIL_OVERFLOW_CLEARED),
            GlobalStorageState {
                overflow: Some(0),
                weights: Some(chest_change(VERSION, WEIGHT)),
                slot_counts: Some(chest_change(VERSION, STACKS)),
                ..GlobalStorageState::default()
            }
        );
    }
}
