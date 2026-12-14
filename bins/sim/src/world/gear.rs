// SPDX-License-Identifier: AGPL-3.0-or-later
//! A player's items: what it wears and what is in its bag, sent as the gear states of its own
//! player. A login wears the kit of its archetype pick (starter-kit note); the tutorial then
//! takes the sword, fills the bag and equips from it (live-tutorial note, section 5). Outside the
//! tutorial the items are saved (admin studio S5), and a login starts from the saved items.

use std::collections::{BTreeMap, HashMap};

use nw_bus::{CarriedItem, ItemPlace};
use nw_content::artifacts::ArtifactKind;
use nw_content::carry_bonus::CarryBonuses;
use nw_content::starter::{EquipSlot, KitItem, StarterKits};
use nw_formats::mannequin::AmmoLoad;

use crate::config::StartTool;
use nw_messages::items::{SYNC_CONVERTED, SYNC_CRAFT_USED, SYNC_MOVED, SYNC_UNEQUIPPED};
use nw_messages::paperdoll::slot;
use nw_messages::wire::RAW_ID_LEN;
use nw_messages::{
    EquippedItem, GearItem, Hands, ItemLook, LoadedAmmo, NS_PER_MS, PlayerGear, STARTER_BAG_SLOTS,
    is_visible_slot,
};
use uuid::Uuid;

mod charms;
mod durability;
mod holdings;
mod ledger;
mod look;
mod rolls;

pub(super) use charms::{CharmRefusal, CharmTarget};
pub(super) use durability::RepairPick;
use holdings::Holdings;
pub(super) use holdings::{
    ItemRefusal, MAX_CONTAINER_SLOTS, MovedStack, StorageAccess, StorageSummary,
};
pub(super) use ledger::{ItemChange, ItemReason};
pub(super) use rolls::BagEntry;

/// The version of the first gear states (retail value).
const FIRST_GEAR_VERSION: u64 = 3;
/// How long a drawn weapon takes to reach the hand (retail 331 to 418 ms after the key).
const ATTACH_MS: u64 = 331;
/// The main-hand options whose ammo the paperdoll carries (owner children 8 and 9).
const AMMO_OPTIONS: usize = 2;
/// The largest stack quantity: the world database stores it as an `INTEGER`.
pub(crate) const MAX_STACK_QUANTITY: u32 = i32::MAX as u32;
/// The main-hand option selected at login (retail first paperdoll: active map slots 24 and 27).
const FIRST_ACTIVE_OPTION: u32 = slot::MAIN_HAND_OPTION_1;
/// How long after a log out a log in still gets the option selected then, ns. Observed (retail
/// relogs): a log in within about a minute came back on the weapon option of the log out,
/// sheathed; one 61 s or more after it came back on the first option. Inferred: the limit is a
/// whole minute.
const RELOG_KEEPS_OPTION_NS: u64 = 60 * NS_PER_S;
/// Nanoseconds per second.
const NS_PER_S: u64 = 1_000 * NS_PER_MS;

/// The main-hand option slot a log in `away_ns` after the save of `saved` selects: the saved one
/// within [`RELOG_KEEPS_OPTION_NS`], else none (the first, [`FIRST_ACTIVE_OPTION`]). A log in
/// draws nothing: the option comes back sheathed.
pub(super) fn relog_option(saved: Option<u32>, away_ns: u64) -> Option<u32> {
    saved
        .filter(|option| (slot::MAIN_HAND_OPTION_1..=slot::MAIN_HAND_OPTION_3).contains(option))
        .filter(|_| away_ns < RELOG_KEEPS_OPTION_NS)
}

/// The ns since 1970-01-01 at server time `server_ms` (ms since
/// [`crate::server::SERVER_EPOCH_UNIX_MS`]): retail sends Unix time in ns for a loaded-ammo state
/// (client-gates note), a loot right and a status effect's end.
pub(super) const fn unix_ns(server_ms: u64) -> u64 {
    server_ms
        .saturating_add(crate::server::SERVER_EPOCH_UNIX_MS)
        .saturating_mul(NS_PER_MS)
}

/// The server time of the ns since 1970-01-01 `unix_ns` ([`unix_ns`] back); 0 before the server
/// epoch.
pub(super) const fn server_ms_of(unix_ns: u64) -> u64 {
    (unix_ns / NS_PER_MS).saturating_sub(crate::server::SERVER_EPOCH_UNIX_MS)
}

/// The ammo of a main-hand option slot.
fn ammo_index(slot_id: u32) -> Option<usize> {
    let index = usize::try_from(slot_id.checked_sub(slot::MAIN_HAND_OPTION_1)?).ok()?;
    (index < AMMO_OPTIONS).then_some(index)
}

/// The other one of main-hand options 1 and 2, the options with ammo.
fn paired_option(slot_id: u32) -> Option<u32> {
    match ammo_index(slot_id)? {
        0 => Some(slot::MAIN_HAND_OPTION_1 + 1),
        _ => Some(slot::MAIN_HAND_OPTION_1),
    }
}

/// The shots of one main-hand option.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Ammo {
    /// The shots its weapon holds (0 for a melee weapon).
    max: u8,
    loaded: u8,
    /// How long its weapon takes to load again.
    reload_ms: u64,
    /// When the empty weapon is loaded again.
    reload_at_ms: Option<u64>,
    /// When the option was last put away (ns since 1970-01-01).
    time_ns: u64,
}

/// A bag slot for [`Gear::unequip`] that asks for the first free one.
pub(super) const ANY_BAG_SLOT: u32 = u32::MAX;

/// The paperdoll slots an item of `kind` may go into; an item that is not worn goes into a
/// slot that does not show (amulet, ring, quick slots).
fn fits(kind: Option<EquipSlot>, slot_id: u32) -> bool {
    match kind {
        Some(EquipSlot::Head) => slot_id == slot::HEAD,
        Some(EquipSlot::Chest) => slot_id == slot::CHEST,
        Some(EquipSlot::Hands) => slot_id == slot::HANDS,
        Some(EquipSlot::Legs) => slot_id == slot::LEGS,
        Some(EquipSlot::Feet) => slot_id == slot::FEET,
        Some(EquipSlot::MainHand) => {
            (slot::MAIN_HAND_OPTION_1..=slot::MAIN_HAND_OPTION_3).contains(&slot_id)
        }
        Some(EquipSlot::OffHand) => {
            (slot::OFF_HAND_OPTION_1..=slot::OFF_HAND_OPTION_3).contains(&slot_id)
        }
        None => !is_visible_slot(slot_id),
    }
}

/// The first worn slot of `kind`.
const fn first_slot(kind: EquipSlot) -> u32 {
    match kind {
        EquipSlot::Head => slot::HEAD,
        EquipSlot::Chest => slot::CHEST,
        EquipSlot::Hands => slot::HANDS,
        EquipSlot::Legs => slot::LEGS,
        EquipSlot::Feet => slot::FEET,
        EquipSlot::MainHand => slot::MAIN_HAND_OPTION_1,
        EquipSlot::OffHand => slot::OFF_HAND_OPTION_1,
    }
}

/// The tool classes (an `ItemClass` part) and the tradeskill whose tool slot each goes into
/// (retail beach captures `12-1` and `12-2`: the knife, the pick and the hatchet went to 35, 36
/// and 33; `EquippableTool+Axe+SkinningKnife`, `+Sickle`, `+PickAxe`, `+LoggingAxe`).
const TOOL_CLASSES: [(&str, &str); 4] = [
    ("LoggingAxe", "Logging"),
    ("Sickle", "Harvesting"),
    ("SkinningKnife", super::gathering::SKINNING_TRADESKILL),
    ("PickAxe", "Mining"),
];

/// The tool slot of an item whose `ItemClass` parts are `classes`: a fishing pole's, an
/// instrument's ([`nw_content::music::instrument_class_slot`]), or the slot of the tradeskill of
/// its tool class; `None` for an item that is no tool.
fn tool_slot_of(classes: &[String]) -> Option<u32> {
    classes.iter().find_map(|class| {
        if class.eq_ignore_ascii_case(nw_content::fishing::FISHING_POLE_CLASS) {
            return Some(super::fishing::FISHING_SLOT);
        }
        if let Some(slot) = nw_content::music::instrument_class_slot(class) {
            return Some(slot);
        }
        TOOL_CLASSES
            .iter()
            .find(|(tool, _)| class.eq_ignore_ascii_case(tool))
            .and_then(|(_, tradeskill)| super::gathering::tradeskill_tool_slot(tradeskill))
    })
}

/// The hidden paperdoll slot of an amulet: the client enum `PaperdollSlotTypes`
/// (`FUN_145cac380`, build 25810808) gives `AMULET_SLOT` 5; Observed: retail
/// `equipping_gear-items` equipped item index 400 into slot 5 (`Artifact_Set1_Amulet2` in the
/// build 25810808 item order).
const AMULET_SLOT: u32 = 5;
/// The hidden paperdoll slot of an earring (`EquippableToken`): the same enum gives `TOKEN_SLOT`
/// 6; the slot opens at level 40 ([`SLOT_UNLOCK_LEVELS`]), as `RewardMilestoneData`
/// `EarringSlot`.
const EARRING_SLOT: u32 = 6;
/// The hidden paperdoll slot of a ring: the same enum gives `RING_SLOT` 7; the slot opens at
/// level 20, as `RewardMilestoneData` `RingSlot`.
const RING_SLOT: u32 = 7;

/// The jewelry classes (an `ItemClass` part) and the slot each goes into. Build 25810808:
/// `Artifact_Set1_Amulet1` is `Artifact+EquippableAmulet+Jewelry`, `Artifact_Set1_Ring1`
/// `Artifact+EquippableRing+Jewelry`, `Artifact_Set1_Earring1` `Artifact+EquippableToken+Jewelry`.
const JEWELRY_CLASSES: [(&str, u32); 3] = [
    ("EquippableAmulet", AMULET_SLOT),
    ("EquippableToken", EARRING_SLOT),
    ("EquippableRing", RING_SLOT),
];

/// The jewelry slot of an item whose `ItemClass` parts are `classes`; `None` for an item that is
/// no jewelry.
fn jewelry_slot_of(classes: &[String]) -> Option<u32> {
    classes.iter().find_map(|class| {
        JEWELRY_CLASSES
            .iter()
            .find(|(jewelry, _)| class.eq_ignore_ascii_case(jewelry))
            .map(|(_, slot_id)| *slot_id)
    })
}

/// One item stack of a player.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stack {
    item_id: String,
    kind: Option<EquipSlot>,
    item: GearItem,
    /// Its owned-items key while it is worn or a saved loadout names it ([`EquippedItem::key`]).
    key: Option<u16>,
    /// The most one stack of its item holds; `None` for no limit of the item's own.
    max_stack: Option<u32>,
    /// Its perk ids in slot order, as it keeps them over saves and handoffs (`item.perks` holds
    /// their wire indexes).
    perks: Vec<String>,
    /// The sync reason of its bag record: the reason of its last change in the bag (retail
    /// marks a craft's stacks, [`nw_messages::items::SYNC_CRAFTED`]).
    reason: u8,
    /// A main-hand weapon that draws the off-hand shield with it
    /// ([`nw_content::starter::draws_shield`]).
    draws_shield: bool,
    /// The kind of an artifact ([`ArtifactKind::of_item_class`]).
    artifact: Option<ArtifactKind>,
    /// Equipping this item binds it to its wearer (`MasterItemDefinitions.BindOnEquip`).
    bind_on_equip: bool,
}

/// Why an equip request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EquipRefusal {
    /// The bag slot is empty or holds another item.
    NoSuchItem,
    /// The item does not go into that paperdoll slot.
    WrongSlot,
    /// The worn item has no free bag slot to go to.
    BagFull,
    /// A slot's item is not the one the request names.
    NotWorn,
    /// The item's class is disabled (`javelin.disabled-item-classes`).
    Disabled,
    /// The item is an artifact and another slot wears an artifact of its kind
    /// ([`nw_content::artifacts`]: one weapon, one armour and one jewellery artifact).
    ArtifactLimit,
    /// The paperdoll slot opens at a higher level ([`slot_unlocked`]).
    Locked,
}

/// "Paperdoll Slot Unlocks By Level" of `sharedassets/genericassets/playerbaseattributes.pbadb`
/// (Observed, field CRC `24b40762`, a field of the client list `FUN_145cae240`): each paperdoll
/// slot that opens at a level, and that level. The second weapon (25) opens at 1, the third (26)
/// at 999 (never), quick slots 2 to 4 (15 to 17) at 0, 15 and 25, the bag slots (30 to 32) at
/// 10, 30 and 45, slots 7 and 6 at 20 and 40. A slot it does not name is open from the start.
///
/// The level is the one the client shows. Inferred: `RewardMilestoneData` lists the same unlocks
/// ("Located in PBA") at the same levels (`QuickSlot3` 15, `QuickSlot4` 25, `BagSlot1` to `3`
/// 10, 30 and 45, `RingSlot` 20, `EarringSlot` 40, `WeaponSlot2` 1), and its `LoadoutSlots` 25
/// is the pbadb's "Player Display Level Unlock Free Gear Sets" 25; Observed: a retail new
/// character (shown level 1, `newchar-retail-2026-09-18` 1792695868408 ms) equipped its second
/// weapon into slot 25.
const SLOT_UNLOCK_LEVELS: [(u32, u32); 10] = [
    (RING_SLOT, 20),
    (EARRING_SLOT, 40),
    (slot::MAIN_HAND_OPTION_2, 1),
    (slot::MAIN_HAND_OPTION_3, 999),
    (slot::QUICK_SLOTS[1], 0),
    (slot::QUICK_SLOTS[2], 15),
    (slot::QUICK_SLOTS[3], 25),
    (30, 10),
    (31, 30),
    (32, 45),
];

/// Whether paperdoll slot `slot_id` takes an item at shown level `shown_level`
/// ([`SLOT_UNLOCK_LEVELS`]): [`EquipRefusal::Locked`] while the slot is locked.
pub(super) fn slot_unlocked(slot_id: u32, shown_level: u32) -> Result<(), EquipRefusal> {
    let opens_at = SLOT_UNLOCK_LEVELS
        .iter()
        .find_map(|(unlocked, level)| (*unlocked == slot_id).then_some(*level));
    match opens_at {
        Some(level) if shown_level < level => Err(EquipRefusal::Locked),
        _ => Ok(()),
    }
}

/// What the main hand that the player's actions left did to the gear ([`Gear::take_hands`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HandMove {
    /// The gear holds that hand already, or the option is empty.
    Kept,
    /// A weapon was drawn with every weapon sheathed.
    Drawn,
    /// The hand went from one drawn weapon to another: the player's `OnWeaponSwap` passives fire.
    Swapped,
    /// The drawn weapon was put away, or another option was selected with every weapon sheathed.
    Sheathed,
}

/// What a player wears and carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Gear {
    character: Uuid,
    /// Worn stacks in the order they were put on; `None`: a visible slot whose item was removed,
    /// kept in its place until an item fills it ([`EquippedItem::item`]).
    worn: Vec<(u32, Option<Stack>)>,
    /// One entry per bag slot.
    bag: Vec<Option<Stack>>,
    /// The sync reason of the empty record of each bag slot that a change of its own reason
    /// emptied ([`Gear::take_as`], [`Gear::take_from_slot_as`]); a slot forgets it when a
    /// stack fills it. Retail: a craft's emptied slot 2 (`Refining` 98.832 s,
    /// `Craft-Gypsum-Orbs` 16.524 s), a dye's 2 (`Hive_Dye` 232.245 s), a salvage's 24
    /// (`MSQ6-lv28` 888.480 s); other empty slots carry [`SYNC_LOGIN`].
    emptied: BTreeMap<usize, u8>,
    /// The version of the last states sent.
    version: u64,
    /// Whether the items changed since the states were sent.
    changed: bool,
    /// Whether the items changed since they were last taken for a save.
    unsaved: bool,
    /// The changes of the holdings since the anti-cheat watch looked, each with its reason
    /// ([`Gear::take_item_changes`]).
    item_changes: Vec<ItemChange>,
    /// The main-hand option slot drawn; `None`: every weapon is sheathed.
    drawn: Option<u32>,
    /// The main-hand option slot selected (the active map): the last one drawn, kept while every
    /// weapon is sheathed (retail, 721 ledgers: every attack-press draw from all sheathed, 334,
    /// drew it).
    active: u32,
    /// The drawn weapon reaches the hand at this time.
    attach_at_ms: Option<u64>,
    /// The drawn weapon is in the hand.
    attached: bool,
    /// The ammo of main-hand options 1 and 2.
    ammo: [Ammo; AMMO_OPTIONS],
    /// The items whose ammo [`Gear::arm`] last set, per option.
    armed: [Option<String>; AMMO_OPTIONS],
    /// The hands the own client was last told of: a change of the hands alone goes out as the
    /// children that differ from them ([`Gear::take_change`]).
    told: Hands,
    /// The sheathe action puts the drawn weapon away at this time ([`Gear::sheathe`]).
    sheathe_at_ms: Option<u64>,
    /// The tool slot whose tool is in the gather hand ([`Gear::hold_tool`]).
    tool_in_hand: Option<u32>,
    /// The storage chests, the second container, the loadouts and the item counter.
    holdings: Holdings,
    /// The states last sent whole or changed: the next change goes out as the children that
    /// differ from them ([`PlayerGear::changes`]).
    sent: Option<PlayerGear>,
    /// The weight carried above the base encumbrance limit, as last set
    /// ([`Gear::set_carry_bonus`]).
    carry_bonus: u32,
}

impl Gear {
    /// The gear of `character` with the backstory `backstory`: its login kit worn and an empty
    /// bag; `None` without a backstory or a kit of it.
    pub(super) fn starter(
        kits: &StarterKits,
        character: Uuid,
        backstory: Option<&str>,
    ) -> Option<Self> {
        let kit = kits.kit(backstory?)?;
        let mut gear = Self {
            character,
            worn: Vec::new(),
            bag: vec![None; STARTER_BAG_SLOTS],
            emptied: BTreeMap::new(),
            version: FIRST_GEAR_VERSION,
            changed: false,
            unsaved: false,
            item_changes: Vec::new(),
            drawn: None,
            active: FIRST_ACTIVE_OPTION,
            attach_at_ms: None,
            attached: false,
            ammo: [Ammo::default(); AMMO_OPTIONS],
            armed: [None, None],
            told: Hands::default(),
            sheathe_at_ms: None,
            tool_in_hand: None,
            holdings: Holdings::default(),
            sent: None,
            carry_bonus: 0,
        };
        for item in kit {
            if let Some(kind) = item.slot {
                let worn = gear.new_stack(item, 1);
                gear.put_on(first_slot(kind), worn);
            }
        }
        Some(gear.told_now())
    }

    /// The gear with each of `tools` worn in its slot; an item `kits` does not know is left out.
    pub(super) fn with_tools(mut self, kits: &StarterKits, tools: &[StartTool]) -> Self {
        for tool in tools {
            if let Some(item) = kits.item(&tool.item) {
                let worn = self.new_stack(item, 1);
                self.put_on(tool.slot, worn);
            }
        }
        self
    }

    /// The gear whose own client knows its hands as they are.
    fn told_now(mut self) -> Self {
        self.told = self.hands();
        self
    }

    /// The gear of `character` from the `items` another sim sent, with main-hand option slot
    /// `drawn` in the hand and option slot `active` selected (`None`: the drawn one, else the
    /// first); an item `kits` does not know is left out, a bag slot past the bag grows it, and an
    /// item whose bag slot is taken goes to a free one.
    pub(super) fn carried_in(
        kits: &StarterKits,
        character: Uuid,
        items: &[CarriedItem],
        drawn: Option<u32>,
        active: Option<u32>,
    ) -> Self {
        let mut gear = Self {
            character,
            worn: Vec::new(),
            bag: vec![None; STARTER_BAG_SLOTS],
            emptied: BTreeMap::new(),
            version: FIRST_GEAR_VERSION,
            changed: false,
            unsaved: false,
            item_changes: Vec::new(),
            drawn,
            active: drawn.or(active).unwrap_or(FIRST_ACTIVE_OPTION),
            attach_at_ms: None,
            attached: drawn.is_some(),
            ammo: [Ammo::default(); AMMO_OPTIONS],
            armed: [None, None],
            told: Hands::default(),
            sheathe_at_ms: None,
            tool_in_hand: None,
            holdings: Holdings::default(),
            sent: None,
            carry_bonus: 0,
        };
        for carried in items {
            let Some(item) = kits.item(&carried.item_id) else {
                continue;
            };
            let stack = gear.restored_stack(kits, item, carried.quantity, &carried.state);
            match carried.place {
                ItemPlace::Worn(slot_id) => gear.put_on(slot_id, stack),
                ItemPlace::Bag(bag_slot) => {
                    let wanted = usize::from(bag_slot);
                    if wanted < MAX_CONTAINER_SLOTS && gear.bag.len() <= wanted {
                        gear.bag.resize(wanted + 1, None);
                    }
                    match gear.bag.get_mut(wanted).filter(|entry| entry.is_none()) {
                        Some(entry) => *entry = Some(stack),
                        None => {
                            gear.put_in_bag(stack);
                        }
                    }
                }
            }
        }
        gear.told_now()
    }

    /// The items to carry to another sim.
    pub(super) fn carried(&self) -> Vec<CarriedItem> {
        let carried = |stack: &Stack, place| CarriedItem {
            item_id: stack.item_id.clone(),
            quantity: stack.item.quantity,
            place,
            state: stack.state(),
        };
        let worn = self
            .worn_stacks()
            .map(|(slot_id, stack)| carried(stack, ItemPlace::Worn(slot_id)));
        let bag = (0_u16..).zip(&self.bag).filter_map(|(bag_slot, entry)| {
            Some(carried(entry.as_ref()?, ItemPlace::Bag(bag_slot)))
        });
        worn.chain(bag).collect()
    }

    /// Marks the items unsaved, so the next save round writes them: the items of a handoff,
    /// which the sender did not save.
    pub(super) const fn mark_unsaved(&mut self) {
        self.unsaved = true;
    }

    /// The items to save when they changed since the last call; `None` when they did not.
    pub(super) fn take_unsaved(&mut self) -> Option<Vec<CarriedItem>> {
        if !self.unsaved {
            return None;
        }
        self.unsaved = false;
        Some(self.carried())
    }

    /// The whole gear states.
    pub(super) fn states(&self) -> PlayerGear {
        let equipped = self.shown_worn();
        let bag: Vec<Option<GearItem>> = self
            .bag
            .iter()
            .map(|stack| stack.as_ref().map(|stack| stack.item))
            .collect();
        PlayerGear::with_extras(&equipped, &bag, self.version, self.hands(), &self.extras())
    }

    /// Every stack of `item` becomes one new stack of `quantity` worn in paperdoll slot
    /// `slot_id`, at time `time_ns`, for `why` ([`Gear::remove`]).
    pub(super) fn renew(
        &mut self,
        item: &KitItem,
        (quantity, slot_id): (u32, u32),
        time_ns: u64,
        why: ItemReason,
    ) {
        self.remove(&item.item_id, time_ns, why);
        self.worn
            .retain(|(worn, stack)| *worn != slot_id || stack.is_none());
        let renewed = self.new_stack(item, quantity);
        self.put_on(slot_id, renewed);
        self.changed = true;
        self.unsaved = true;
        self.note_items(why, &item.item_id, i64::from(quantity));
    }

    /// The worn items by paperdoll slot, without the emptied slots.
    pub(super) fn worn_items(&self) -> Vec<(u32, String)> {
        self.worn_stacks()
            .map(|(slot_id, stack)| (slot_id, stack.item_id.clone()))
            .collect()
    }

    /// The mean gear score of the worn items, 0 with none (Inferred for the war sign-up's gear
    /// score: the client's own weighting of the slots is Unknown).
    pub(super) fn mean_worn_gear_score(&self) -> u16 {
        let (sum, count) = self
            .worn_stacks()
            .fold((0_u64, 0_u64), |(sum, count), (_, stack)| {
                (sum + u64::from(stack.item.gear_score), count + 1)
            });
        sum.checked_div(count)
            .map_or(0, |mean| u16::try_from(mean).unwrap_or(u16::MAX))
    }

    /// Wears a new stack of one `item` in paperdoll slot `slot_id`; the item worn there goes
    /// into the bag (refused when the bag is full, or when the item does not go into that slot).
    pub(super) fn wear_new(&mut self, item: &KitItem, slot_id: u32) -> Result<(), EquipRefusal> {
        if !fits(item.slot, slot_id) {
            return Err(EquipRefusal::WrongSlot);
        }
        if self.worn_item(slot_id).is_some() && !self.bag_has_room() {
            return Err(EquipRefusal::BagFull);
        }
        let new = self.new_stack(item, 1);
        if let Some(taken_off) = self.take_off(slot_id) {
            self.bag_taken_off(taken_off, None);
        }
        self.put_on(slot_id, new);
        self.changed = true;
        self.unsaved = true;
        Ok(())
    }

    /// The worn stacks, without the emptied slots.
    fn worn_stacks(&self) -> impl Iterator<Item = (u32, &Stack)> {
        self.worn
            .iter()
            .filter_map(|(slot_id, stack)| Some((*slot_id, stack.as_ref()?)))
    }

    /// Wears `stack` in paperdoll slot `slot_id`: in the place of its emptied slot when it has
    /// one (retail 2026-09-18: the greatsword went into the sword's place, key 4), else last.
    /// A stack without an owned-items key takes the lowest free one.
    fn put_on(&mut self, slot_id: u32, mut stack: Stack) {
        if stack.key.is_none() {
            stack.key = Some(self.lowest_free_key());
        }
        match self
            .worn
            .iter_mut()
            .find(|(worn, kept)| *worn == slot_id && kept.is_none())
        {
            Some((_, kept)) => *kept = Some(stack),
            None => self.worn.push((slot_id, Some(stack))),
        }
    }

    /// Takes the worn entry at `index` off the list: a visible slot stays, emptied, in its place
    /// (retail 2026-09-18); a hidden one leaves the list. Its weapon leaves the hand: the option
    /// slot that was drawn, when it was.
    fn empty_worn(&mut self, index: usize) -> Option<u32> {
        let slot_id = self.worn[index].0;
        if is_visible_slot(slot_id) {
            self.worn[index].1 = None;
        } else {
            self.worn.remove(index);
        }
        let was_drawn = self.drawn == Some(slot_id);
        if was_drawn {
            self.drawn = None;
            self.attached = false;
            self.attach_at_ms = None;
            self.sheathe_at_ms = None;
        }
        self.unload(slot_id);
        was_drawn.then_some(slot_id)
    }

    /// Clears the ammo of main-hand option slot `slot_id` (options 1 and 2): no shots, time 0;
    /// [`Gear::arm`] loads the weapon there again.
    fn unload(&mut self, slot_id: u32) {
        if let Some(option) = ammo_index(slot_id) {
            self.ammo[option] = Ammo::default();
            self.armed[option] = None;
        }
    }

    /// The ammo of main-hand option slot `slot_id` (options 1 and 2) takes the time it is loaded
    /// when put away at `time_ns`: that time plus its reload (retail, 721 ledgers: a melee or
    /// empty option took the server time, a blunderbuss option 1.46 s later, its
    /// `AutoReloadAmmoSeconds`; the count kept its shots).
    fn stamp(&mut self, slot_id: u32, time_ns: u64) {
        if let Some(index) = ammo_index(slot_id) {
            let ammo = &mut self.ammo[index];
            ammo.time_ns = time_ns.saturating_add(ammo.reload_ms.saturating_mul(NS_PER_MS));
        }
    }

    /// Uses one of the stack worn in paperdoll slot `slot_id` for `reason`: its item id; `None`
    /// when the slot is empty. The last one empties the slot.
    pub(super) fn use_one(&mut self, slot_id: u32, reason: ItemReason) -> Option<String> {
        let at = self
            .worn
            .iter()
            .position(|(worn, stack)| *worn == slot_id && stack.is_some())?;
        let stack = self.worn[at].1.as_mut()?;
        let item_id = stack.item_id.clone();
        stack.item.quantity = stack.item.quantity.saturating_sub(1);
        if stack.item.quantity == 0 {
            // A used-up stack is a consumable of a slot that is never drawn.
            let _ = self.empty_worn(at);
        }
        self.changed = true;
        self.unsaved = true;
        self.note_items(reason, &item_id, -1);
        Some(item_id)
    }

    /// The item id worn in paperdoll slot `slot_id`.
    pub(super) fn worn_item(&self, slot_id: u32) -> Option<&str> {
        self.worn_stacks()
            .find(|(worn, _)| *worn == slot_id)
            .map(|(_, stack)| stack.item_id.as_str())
    }

    /// The item ids and the perks of the items worn in the paperdoll slots `slots`.
    pub(super) fn worn_in<'a>(
        &'a self,
        slots: &'a [u32],
    ) -> impl Iterator<Item = (&'a str, &'a [String])> {
        self.worn_stacks()
            .filter(move |(slot_id, _)| slots.contains(slot_id))
            .map(|(_, stack)| (stack.item_id.as_str(), stack.perks.as_slice()))
    }

    /// The perks of the worn items that apply, each with its item's gear score: those of every
    /// worn item but the weapons of the main-hand and off-hand options not in the hand (an
    /// off-hand option goes with its main-hand option: [`off_hand_of`]).
    pub(super) fn worn_perks(&self) -> Vec<(&str, u32)> {
        let held = self.held_option();
        let in_hand = |slot_id: u32| match slot_id {
            slot::MAIN_HAND_OPTION_1..=slot::MAIN_HAND_OPTION_3 => held == Some(slot_id),
            slot::OFF_HAND_OPTION_1 | slot::OFF_HAND_OPTION_3 => {
                held.and_then(off_hand_of) == Some(slot_id)
            }
            _ => true,
        };
        self.worn_stacks()
            .filter(|(slot_id, _)| in_hand(*slot_id))
            .flat_map(|(_, stack)| {
                stack
                    .perks
                    .iter()
                    .map(|perk| (perk.as_str(), stack.item.gear_score))
            })
            .collect()
    }

    /// The off-hand item worn with the weapon in the hand (a shield).
    pub(super) fn off_hand_weapon(&self) -> Option<&str> {
        self.worn_item(off_hand_of(self.held_option()?)?)
    }

    /// The weapon in the hand, with its gear score: the item of the drawn option slot, else the
    /// worn main-hand item of the lowest option slot (Inferred: retail's first island hits are
    /// the slot 24 weapon's).
    pub(super) fn main_weapon(&self) -> Option<(&str, u32)> {
        let held = self.held_option()?;
        self.main_hand()
            .find(|(slot_id, _)| *slot_id == held)
            .map(|(_, stack)| (stack.item_id.as_str(), stack.item.gear_score))
    }

    /// The main-hand option slot in the hand: the drawn one when it holds a weapon, else the
    /// selected one ([`Gear::draw_to_attack`] draws it), else the lowest one that does.
    pub(super) fn held_option(&self) -> Option<u32> {
        self.main_hand()
            .find(|(slot_id, _)| Some(*slot_id) == self.drawn)
            .or_else(|| {
                self.main_hand()
                    .find(|(slot_id, _)| *slot_id == self.active)
            })
            .or_else(|| self.main_hand().min_by_key(|(slot_id, _)| *slot_id))
            .map(|(slot_id, _)| slot_id)
    }

    /// The worn items of the main-hand option slots.
    fn main_hand(&self) -> impl Iterator<Item = (u32, &Stack)> {
        self.worn_stacks().filter(|(slot_id, _)| {
            (slot::MAIN_HAND_OPTION_1..=slot::MAIN_HAND_OPTION_3).contains(slot_id)
        })
    }

    /// The main-hand option slot drawn, when one is.
    pub(super) const fn drawn(&self) -> Option<u32> {
        self.drawn
    }

    /// Whether the weapon of main-hand option slot `slot_id` comes with the shield of its off
    /// hand: the option's item draws one and the off hand holds one ([`Gear::hands`]).
    fn shield_with(&self, slot_id: u32) -> bool {
        self.main_hand()
            .any(|(own, stack)| own == slot_id && stack.draws_shield)
            && off_hand_of(slot_id).is_some_and(|off_hand| self.worn_item(off_hand).is_some())
    }

    /// Whether the weapon in the hand comes with a shield ([`Gear::shield_with`]).
    pub(super) fn held_shield(&self) -> bool {
        self.held_option()
            .is_some_and(|slot_id| self.shield_with(slot_id))
    }

    /// The sheathe action plays: the drawn weapon goes away at its marker ([`Gear::sheathe`]).
    pub(super) const fn sheathes(&self) -> bool {
        self.sheathe_at_ms.is_some()
    }

    /// The main-hand option slot selected, kept while every weapon is sheathed.
    pub(super) const fn active(&self) -> u32 {
        self.active
    }

    /// The player draws main-hand option `option` (0 for the first key) at `now_ms`: it is the
    /// selected option, its weapon reaches the hand [`ATTACH_MS`] later, and the option
    /// selected before and the other option of the picked one are stamped at `time_ns`
    /// ([`Gear::stamp`]). Retail, 721 ledgers: every one of 1,243 weapon-key swaps stamped the
    /// option put away; a key draw from all sheathed stamped the option selected before when it
    /// picked the other one (106 of 106) and both options when it picked the selected one (47 of
    /// 49). Whether it was a new draw.
    pub(super) fn draw(&mut self, option: u32, now_ms: u64, time_ns: u64) -> bool {
        let picked = slot::MAIN_HAND_OPTION_1.saturating_add(option);
        if picked > slot::MAIN_HAND_OPTION_3 || self.drawn == Some(picked) {
            return false;
        }
        self.stamp(self.active, time_ns);
        if let Some(paired) = paired_option(picked) {
            self.stamp(paired, time_ns);
        }
        self.drawn = Some(picked);
        self.active = picked;
        self.sheathe_at_ms = None;
        self.attached = false;
        self.attach_at_ms = Some(now_ms.saturating_add(ATTACH_MS));
        true
    }

    /// The gear takes the main hand that the player's actions left at `now_ms` (server time
    /// `time_ns`): main-hand option `option` (0 for the first) selected, and drawn or not
    /// (`nw_sim_core::cage_runner::RunnerState::take_hand_change`). A draw is as by its weapon
    /// key ([`Gear::draw`]), a sheathe puts the drawn weapon away until the player draws again
    /// ([`Gear::put_away`]). An empty option draws nothing (Inferred: the weapon keys drew
    /// nothing from one before the actions led the hand).
    pub(super) fn take_hands(
        &mut self,
        (option, drawn): (u32, bool),
        now_ms: u64,
        time_ns: u64,
    ) -> HandMove {
        let picked = slot::MAIN_HAND_OPTION_1.saturating_add(option);
        if picked > slot::MAIN_HAND_OPTION_3 {
            return HandMove::Kept;
        }
        if drawn {
            let before = self.drawn;
            if self.worn_item(picked).is_none() || !self.draw(option, now_ms, time_ns) {
                return HandMove::Kept;
            }
            return if before.is_some() {
                HandMove::Swapped
            } else {
                HandMove::Drawn
            };
        }
        let put_away = self.put_away(time_ns);
        if !put_away && self.active == picked {
            return HandMove::Kept;
        }
        self.active = picked;
        HandMove::Sheathed
    }

    /// The player attacks with every weapon sheathed: the weapon of the selected option is drawn
    /// straight into the hand, the other option is stamped at `time_ns` ([`Gear::stamp`]), and
    /// the client is told. Retail, 721 ledgers: 344 attack presses drew from all sheathed, each
    /// the selected option (334 with the selection known, 96 of them option 2) and in the same
    /// state attached it (newchar 2026-09-12 and 2026-09-18: 32 and 35 ms after the first press
    /// of the ship fight, no weapon key); 341 stamped only the other option. Without it the
    /// client showed no weapon in the hand (live run 14). An empty selected option draws nothing
    /// (no retail case: in no ledger was option 1 empty while option 2 held a weapon). A press
    /// of the block key draws the same way (`SimWorld::attack_input`). Whether it drew one.
    pub(super) fn draw_to_attack(&mut self, time_ns: u64) -> bool {
        if self.drawn.is_some() {
            return false;
        }
        self.draw_at_once(self.active, time_ns)
    }

    /// Draws main-hand option slot `picked` straight into the hand and stamps the other option
    /// at `time_ns`; whether it holds an item to draw.
    fn draw_at_once(&mut self, picked: u32, time_ns: u64) -> bool {
        if self.worn_item(picked).is_none() {
            return false;
        }
        if let Some(paired) = paired_option(picked) {
            self.stamp(paired, time_ns);
        }
        self.drawn = Some(picked);
        self.sheathe_at_ms = None;
        self.attach_at_ms = None;
        self.attached = true;
        true
    }

    /// The server puts the drawn weapon away at `time_ns`, the option stamped as a sheathe; it
    /// stays away until the player draws. Retail, 721 ledgers, the own paperdoll 18 to 68 ms (medians) after the client's
    /// call, only the put-away option stamped (2,494 of 2,496): the inventory opening (3970 on:
    /// 639 of 641 with a weapon drawn), a gather by hand (1,351 of 1,449; with a tool 0 of 827),
    /// a talk (246 of 247), a lore note (115 of 116), a crafting station (6 of 6), a revive (90 of
    /// 92), a trigger (20 of 24), a cutscene request (6703: 43 of 44), the load of a new level
    /// (5181 after a change: 37 of 37) and a death (161 put-aways at the 4299). The gather by
    /// hand, the talk and the lore note put it away through the player's own actions
    /// ([`Gear::take_hands`]). Whether a weapon was put away.
    pub(super) fn put_away(&mut self, time_ns: u64) -> bool {
        let Some(sheathed) = self.drawn.take() else {
            return false;
        };
        self.sheathe_at_ms = None;
        self.attached = false;
        self.attach_at_ms = None;
        self.stamp(sheathed, time_ns);
        true
    }

    /// The sheathe action starts at `now_ms` (the sheathe key, deep water): it puts the drawn
    /// weapon away `after_ms` later, at the marker of its fragment ([`Stance::sheathe_ms`]), the
    /// option stamped as by [`Gear::put_away`]. Retail, 707 ledgers: 220 of 250 presses of the
    /// sheathe key with a weapon drawn put it away; the life staff (marker 733 ms) at 704 to
    /// 784 ms for 53 of 141 presses, never before 674 ms but one; the spear (marker 900 ms) at
    /// 1,031 ms and later (16 of 17). A new draw ends it (Inferred). Whether it started: `false`
    /// with every weapon sheathed or a put-away already coming.
    ///
    /// [`Stance::sheathe_ms`]: nw_content::player_attacks::Stance::sheathe_ms
    pub(super) fn sheathe(&mut self, now_ms: u64, after_ms: u64) -> bool {
        if self.drawn.is_none() || self.sheathe_at_ms.is_some() {
            return false;
        }
        self.sheathe_at_ms = Some(now_ms.saturating_add(after_ms));
        true
    }

    /// Gives main-hand options 1 and 2 the shots and reload time of their weapons by
    /// `weapon_of(item)`, at time `time_ns`: a new weapon in an option comes loaded.
    pub(super) fn arm(&mut self, weapon_of: impl Fn(&str) -> Option<(u8, u64)>, time_ns: u64) {
        for (index, slot_id) in (slot::MAIN_HAND_OPTION_1..).take(AMMO_OPTIONS).enumerate() {
            let item = self.worn_item(slot_id);
            if item == self.armed[index].as_deref() {
                continue;
            }
            let (max, reload_ms) = item.and_then(&weapon_of).unwrap_or_default();
            self.armed[index] = item.map(str::to_owned);
            let ammo = &mut self.ammo[index];
            if (ammo.max, ammo.reload_ms) != (max, reload_ms) {
                *ammo = Ammo {
                    max,
                    loaded: max,
                    reload_ms,
                    reload_at_ms: None,
                    time_ns,
                };
            }
        }
    }

    /// The shots loaded in the weapon in the hand; `None` when the hand holds no main-hand
    /// option.
    pub(super) fn held_loaded(&self) -> Option<u8> {
        self.held_option()
            .and_then(ammo_index)
            .map(|index| self.ammo[index].loaded)
    }

    /// Fires one shot of the drawn option at `now_ms`; whether one was loaded. The last shot
    /// starts the reload (retail: loaded again 1.0 to 5 s after the second shot).
    pub(super) fn fire(&mut self, now_ms: u64) -> bool {
        let Some(index) = self.held_option().and_then(ammo_index) else {
            return false;
        };
        let ammo = &mut self.ammo[index];
        if ammo.loaded == 0 {
            return false;
        }
        ammo.loaded -= 1;
        if ammo.loaded == 0 {
            ammo.reload_at_ms = Some(now_ms.saturating_add(ammo.reload_ms));
        }
        true
    }

    /// Loads the weapon in the hand with `load` at `now_ms`, as an action's `SetLoadedAmmo`
    /// says ([`AmmoLoad`]): a full load, or a count, which may pass what the weapon holds (the
    /// Mortar Shot loads 3 shots into a blunderbuss of 2). A loaded weapon waits for no reload;
    /// an emptied one is loaded again as after its last shot ([`Gear::fire`]). Whether the hand
    /// holds a weapon with loaded shots.
    pub(super) fn load_held(&mut self, load: AmmoLoad, now_ms: u64) -> bool {
        let Some(index) = self.held_option().and_then(ammo_index) else {
            return false;
        };
        let ammo = &mut self.ammo[index];
        if ammo.max == 0 {
            return false;
        }
        ammo.loaded = match load {
            AmmoLoad::Full => ammo.max,
            AmmoLoad::Count(count) => count,
        };
        ammo.reload_at_ms = (ammo.loaded == 0).then(|| now_ms.saturating_add(ammo.reload_ms));
        true
    }

    /// Moves the hands on to `now_ms`, server time `time_ns` ([`unix_ns`]): the drawn weapon
    /// reaches the hand, the sheathe action puts it away at its marker, an empty weapon is loaded
    /// again.
    pub(super) fn tick_hands(&mut self, now_ms: u64, time_ns: u64) {
        if self.sheathe_at_ms.is_some_and(|at| now_ms >= at) {
            self.put_away(time_ns);
        }
        if self.attach_at_ms.is_some_and(|at| now_ms >= at) {
            self.attach_at_ms = None;
            self.attached = true;
        }
        for ammo in &mut self.ammo {
            if ammo.reload_at_ms.is_some_and(|at| now_ms >= at) {
                ammo.reload_at_ms = None;
                ammo.loaded = ammo.max;
            }
        }
    }

    /// How the player holds its weapons, for the paperdoll.
    /// The items that show on the player (armor, the tool in the gather hand and the weapon
    /// options): what other players see.
    pub(super) fn visible_items(&self) -> Vec<EquippedItem> {
        self.shown_worn()
            .into_iter()
            .filter(|worn| is_visible_slot(worn.slot))
            .collect()
    }

    /// The worn entries as the paperdoll shows them, in their order: the tool in the gather hand
    /// ([`Gear::hold_tool`]) in [`slot::GATHERABLE_HAND`], its own slot empty in its place.
    fn shown_worn(&self) -> Vec<EquippedItem> {
        let tool = self.tool_in_hand.and_then(|tool_slot| {
            self.worn_stacks()
                .find(|(slot_id, _)| *slot_id == tool_slot)
                .map(|(_, stack)| stack)
        });
        self.worn
            .iter()
            .map(|(slot_id, stack)| {
                let stack = match *slot_id {
                    tool_slot if Some(tool_slot) == self.tool_in_hand => None,
                    slot::GATHERABLE_HAND => tool,
                    _ => stack.as_ref(),
                };
                EquippedItem {
                    slot: *slot_id,
                    key: stack.and_then(|stack| stack.key).unwrap_or_default(),
                    item: stack.map(|stack| stack.item),
                }
            })
            .collect()
    }

    /// The worn tool of tool slot `tool_slot` goes into the gather hand (`None`: the tool in it
    /// goes back to its slot); whether the paperdoll changed. A slot with nothing worn holds
    /// nothing in the hand. Observed: retail `Fishing` at 1782652225355 (`FishingEquipped`
    /// 1782652225405) showed the pole of hidden slot 37 in visible slot 9, its hidden record
    /// empty in its place, slot 9 no longer sheathed and in the hand, every weapon option
    /// sheathed; at `FishingUnequipped` (1782652274088) slot 9 showed empty again in its place
    /// and the pole was back in slot 37. `12-1_getoffbeach-Soul-Survivor`, 1790514489260 to
    /// 1790514576591: a player's public paperdoll showed `1hSkinningKnifeT2` in slot 9, in the
    /// hand, in each gather and the drawn sword back in the hand after it. Inferred: the
    /// pickaxe, the logging axe and the sickle do the same (no retail ledger holds their gather
    /// with a paperdoll change).
    pub(super) fn hold_tool(&mut self, tool_slot: Option<u32>) -> bool {
        let tool_slot = tool_slot.filter(|slot_id| self.worn_item(*slot_id).is_some());
        if tool_slot == self.tool_in_hand {
            return false;
        }
        if tool_slot.is_some()
            && !self
                .worn
                .iter()
                .any(|(slot_id, _)| *slot_id == slot::GATHERABLE_HAND)
        {
            self.worn.push((slot::GATHERABLE_HAND, None));
        }
        self.tool_in_hand = tool_slot;
        self.changed = true;
        true
    }

    /// The version of the newest item states its own client has.
    pub(super) const fn version(&self) -> u64 {
        self.version
    }

    /// The gear of a player whose client has item states of version `client_version` (a
    /// handoff's; 0 for a join): its states go on above them.
    pub(super) fn above(mut self, client_version: u64) -> Self {
        self.version = self.version.max(client_version.saturating_add(1));
        self
    }

    /// The version of the items other players see: the version of the states with the changes
    /// not yet taken. A new one is a change of the items other players must see; they see a
    /// change of the hands by the hands ([`Gear::hands`]).
    pub(super) const fn shown_version(&self) -> u64 {
        self.version + self.changed as u64
    }

    /// The weapon in the hand and the ammo; while a tool is in the gather hand, that hand
    /// ([`Gear::hold_tool`]: retail shows every weapon option sheathed then).
    pub(super) fn hands(&self) -> Hands {
        let off_hand = self
            .drawn
            .filter(|drawn| {
                self.main_hand()
                    .any(|(slot_id, stack)| slot_id == *drawn && stack.draws_shield)
            })
            .and_then(off_hand_of)
            .filter(|off_hand| self.worn_item(*off_hand).is_some());
        let (drawn, attached, off_hand) = match self.tool_in_hand {
            Some(_) => (Some(slot::GATHERABLE_HAND), true, None),
            None => (self.drawn, self.attached, off_hand),
        };
        Hands {
            drawn,
            active: Some(self.active),
            attached,
            off_hand,
            ammo: self.ammo.map(|ammo| {
                Some(LoadedAmmo {
                    count: ammo.loaded,
                    time_ns: ammo.time_ns,
                })
            }),
        }
    }

    /// Swaps the worn items of paperdoll slots `slot_a` and `slot_b`, which hold the items of
    /// instance `instance_a` and `instance_b` (all zero: the slot is empty); each must fit the
    /// other slot.
    pub(super) fn swap(
        &mut self,
        slot_a: u32,
        slot_b: u32,
        instance_a: [u8; RAW_ID_LEN],
        instance_b: [u8; RAW_ID_LEN],
    ) -> Result<(), EquipRefusal> {
        let holds = |gear: &Self, slot_id: u32, instance: [u8; RAW_ID_LEN]| match gear
            .worn_stacks()
            .find(|(worn, _)| *worn == slot_id)
        {
            Some((_, stack)) => stack.item.instance == instance,
            None => instance == [0; RAW_ID_LEN],
        };
        if !holds(self, slot_a, instance_a) || !holds(self, slot_b, instance_b) {
            return Err(EquipRefusal::NotWorn);
        }
        let fits_other = self.worn_stacks().all(|(slot_id, stack)| match slot_id {
            id if id == slot_a => fits(stack.kind, slot_b),
            id if id == slot_b => fits(stack.kind, slot_a),
            _ => true,
        });
        if !fits_other {
            return Err(EquipRefusal::WrongSlot);
        }
        for (slot_id, _) in &mut self.worn {
            if *slot_id == slot_a {
                *slot_id = slot_b;
            } else if *slot_id == slot_b {
                *slot_id = slot_a;
            }
        }
        // retail clears the ammo of both swapped weapon options (8 swaps in 5 ledgers)
        self.unload(slot_a);
        self.unload(slot_b);
        self.changed = true;
        self.unsaved = true;
        Ok(())
    }

    /// Takes off the worn item of paperdoll slot `slot_id` into bag slot `bag_slot`, or the first
    /// free one when that is taken or out of range ([`ANY_BAG_SLOT`]: any), marked as by
    /// [`Gear::bag_taken_off`]. The bag slot it went into.
    pub(super) fn unequip(&mut self, slot_id: u32, bag_slot: u32) -> Result<u32, EquipRefusal> {
        if self.worn_item(slot_id).is_none() {
            return Err(EquipRefusal::NotWorn);
        }
        let wanted = usize::try_from(bag_slot)
            .ok()
            .filter(|index| self.bag.get(*index).is_some_and(Option::is_none));
        if wanted.is_none() && !self.bag_has_room() {
            return Err(EquipRefusal::BagFull);
        }
        let stack = self.take_off(slot_id).ok_or(EquipRefusal::NotWorn)?;
        let index = self
            .bag_taken_off(stack, wanted)
            .ok_or(EquipRefusal::BagFull)?;
        self.changed = true;
        self.unsaved = true;
        u32::try_from(index).map_err(|_| EquipRefusal::BagFull)
    }

    /// Puts `stack`, taken off the paperdoll, into bag slot `wanted` (else the first free one)
    /// with the client's "Item Unequipped" reason ([`SYNC_UNEQUIPPED`]), as retail marks a worn
    /// item an equip puts back in the bag. The bag slot it went into; `None` when the bag had no
    /// room (the callers check [`Gear::bag_has_room`] first).
    fn bag_taken_off(&mut self, mut stack: Stack, wanted: Option<usize>) -> Option<usize> {
        match wanted {
            Some(index) => {
                stack.reason = SYNC_UNEQUIPPED;
                self.fill_bag_slot(index, stack);
                Some(index)
            }
            None => self.put_in_bag_at(stack, SYNC_UNEQUIPPED),
        }
    }

    /// The states after a change, once; `None` without a change. A change of the items sends the
    /// children that changed, a list as its changed elements, at a new version
    /// ([`PlayerGear::changes`]; retail newchar 2026-09-18: each equip and take); a change of
    /// the hands alone (a draw, a put-away, an attach, a shot, a reload) sends the hand children
    /// that changed and keeps the version ([`PlayerGear::hands_change`]). Live run 15 sent the
    /// whole states at the draw of an attack press and the client showed no weapon in the hand.
    pub(super) fn take_change(&mut self) -> Option<PlayerGear> {
        let hands = self.hands();
        let told = std::mem::replace(&mut self.told, hands);
        if self.changed {
            self.changed = false;
            self.version += 1;
            self.settle_keys();
            let now = self.states();
            let change = PlayerGear::changes(self.sent.as_ref(), &now, self.version);
            self.sent = Some(now);
            return Some(change);
        }
        let change = PlayerGear::hands_change(told, hands);
        if change.paperdoll.is_empty() {
            return None;
        }
        self.sent = Some(self.states());
        Some(change)
    }

    /// The carry weight the worn items add ([`CarryBonuses::of_item`]).
    pub(super) fn carry_weight(&self, bonuses: &CarryBonuses) -> u32 {
        self.worn_stacks()
            .map(|(_, stack)| {
                bonuses.of_item(
                    &stack.item_id,
                    stack.item.gear_score,
                    stack.perks.iter().map(String::as_str),
                )
            })
            .fold(0, u32::saturating_add)
    }

    /// Sets the weight carried above the base encumbrance limit; a new value goes out with the
    /// next change of the states.
    pub(super) fn set_carry_bonus(&mut self, bonus: u32) {
        if self.carry_bonus != bonus {
            self.carry_bonus = bonus;
            self.changed = true;
        }
    }

    /// The whole states for the first own state: the client knows the hands and the items from
    /// then on.
    pub(super) fn first_states(&mut self) -> PlayerGear {
        self.told = self.hands();
        self.settle_keys();
        let states = self.states();
        self.sent = Some(states.clone());
        states
    }

    /// How many of `item_id` (any case) the bag holds.
    pub(super) fn bag_count(&self, item_id: &str) -> u32 {
        self.bag
            .iter()
            .flatten()
            .filter(|stack| stack.item_id.eq_ignore_ascii_case(item_id))
            .map(|stack| stack.item.quantity)
            .sum()
    }

    /// Takes `quantity` of `item_id` (any case) out of the bag, emptying the slots of stacks it
    /// uses up; whether the bag held that many (it changes nothing when not).
    pub(super) fn take(&mut self, item_id: &str, quantity: u32, reason: ItemReason) -> bool {
        self.take_as(item_id, (quantity, SYNC_MOVED), reason)
    }

    /// [`Gear::take`] for a change of sync reason `sync` (a craft's
    /// [`nw_messages::items::SYNC_CRAFT_USED`]): each stack it takes from shows it.
    pub(in crate::world) fn take_as(
        &mut self,
        item_id: &str,
        (quantity, sync): (u32, u8),
        why: ItemReason,
    ) -> bool {
        let reason = sync;
        if self.bag_count(item_id) < quantity {
            return false;
        }
        let mut left = quantity;
        for (index, entry) in self.bag.iter_mut().enumerate() {
            if left == 0 {
                break;
            }
            let Some(stack) = entry
                .as_mut()
                .filter(|stack| stack.item_id.eq_ignore_ascii_case(item_id))
            else {
                continue;
            };
            let taken = left.min(stack.item.quantity);
            stack.item.quantity -= taken;
            stack.reason = reason;
            left -= taken;
            if stack.item.quantity == 0 {
                *entry = None;
                self.emptied.insert(index, reason);
            }
        }
        self.changed = true;
        self.unsaved = true;
        self.note_items(why, item_id, -i64::from(quantity));
        true
    }

    /// The bag slot of the first stack of item `item_id` (any case); `None` when the bag holds
    /// none.
    pub(super) fn bag_slot_of(&self, item_id: &str) -> Option<u32> {
        let index = self.bag.iter().position(|stack| {
            stack
                .as_ref()
                .is_some_and(|stack| stack.item_id.eq_ignore_ascii_case(item_id))
        })?;
        u32::try_from(index).ok()
    }

    /// The item in bag slot `bag_slot`: its item id and record; `None` for an empty slot.
    pub(super) fn bag_item(&self, bag_slot: u32) -> Option<(&str, &GearItem)> {
        let stack = self.bag.get(usize::try_from(bag_slot).ok()?)?.as_ref()?;
        Some((stack.item_id.as_str(), &stack.item))
    }

    /// Takes `quantity` of the stack in bag slot `bag_slot`, emptying the slot when the stack is
    /// used up; whether the slot held that many (it changes nothing when not).
    pub(super) fn take_from_slot(&mut self, bag_slot: u32, quantity: u32, why: ItemReason) -> bool {
        self.take_from_slot_marked(bag_slot, quantity, (None, why))
    }

    /// [`Gear::take_from_slot`] for a change of sync reason `reason` (a dye's
    /// [`nw_messages::items::SYNC_CRAFT_USED`], a salvage's): the stack's record, or the
    /// emptied slot's, shows it.
    pub(super) fn take_from_slot_as(
        &mut self,
        bag_slot: u32,
        (quantity, sync): (u32, u8),
        why: ItemReason,
    ) -> bool {
        self.take_from_slot_marked(bag_slot, quantity, (Some(sync), why))
    }

    /// [`Gear::take_from_slot`] for `why`, marking the stack with `reason` when there is one.
    fn take_from_slot_marked(
        &mut self,
        bag_slot: u32,
        quantity: u32,
        (reason, why): (Option<u8>, ItemReason),
    ) -> bool {
        let Some(index) = usize::try_from(bag_slot).ok() else {
            return false;
        };
        let Some(entry) = self.bag.get_mut(index) else {
            return false;
        };
        let Some(stack) = entry
            .as_mut()
            .filter(|stack| quantity > 0 && stack.item.quantity >= quantity)
        else {
            return false;
        };
        stack.item.quantity -= quantity;
        let item_id = stack.item_id.clone();
        if let Some(reason) = reason {
            stack.reason = reason;
        }
        if stack.item.quantity == 0 {
            *entry = None;
            if let Some(reason) = reason {
                self.emptied.insert(index, reason);
            }
        }
        self.changed = true;
        self.unsaved = true;
        self.note_items(why, &item_id, -i64::from(quantity));
        true
    }

    /// Removes every stack of `item_id`, worn or in the bag, at time `time_ns`; whether there
    /// was one. A worn one leaves its visible slot emptied in its place, and its weapon leaves
    /// the hand.
    pub(super) fn remove(&mut self, item_id: &str, time_ns: u64, why: ItemReason) -> bool {
        let held = self.held_count(item_id);
        let mut removed = false;
        while let Some(index) = self
            .worn
            .iter()
            .position(|(_, stack)| stack.as_ref().is_some_and(|stack| stack.item_id == item_id))
        {
            // The drawn weapon is put away: its option is stamped (retail newchar 2026-09-12 and
            // 2026-09-18: the tutorial sword's removal sent option 1's ammo 0 at the server time).
            if let Some(sheathed) = self.empty_worn(index) {
                self.stamp(sheathed, time_ns);
            }
            removed = true;
        }
        for entry in &mut self.bag {
            if entry.as_ref().is_some_and(|stack| stack.item_id == item_id) {
                *entry = None;
                removed = true;
            }
        }
        self.changed |= removed;
        self.unsaved |= removed;
        self.note_items(why, item_id, -i64::from(held));
        removed
    }

    /// How many of `item_id` the bag and the worn slots hold.
    fn held_count(&self, item_id: &str) -> u32 {
        self.worn
            .iter()
            .filter_map(|(_, stack)| stack.as_ref())
            .chain(self.bag.iter().flatten())
            .filter(|stack| stack.item_id == item_id)
            .map(|stack| stack.item.quantity)
            .sum()
    }

    /// Puts `quantity` of `item` into the bag: onto its stacks up to its `MaxStackSize`, those
    /// worn in the quick slots first, the rest as new stacks in the first free slots, new slots
    /// when none is free (retail bags grew to 406 slots); whether all of it fit.
    ///
    /// Observed (retail `20261008-115632-215` 274.195 to 278.095 s, salvage): the quick slot
    /// stack of the item went 50, 60, ... 100, then a new bag stack took 10, 20, 30;
    /// `1624_0303_accursedalchemy` 499.723 s (loot): 87 to 100 in the quick slot and 2 in bag
    /// slot 52; `20261008-145727-200` 2921.006 s: 99 to 100 in the quick slot, the bag stack 10
    /// to 19. Two quick slots of one item: in the order the gear wears them (Unknown).
    pub(super) fn add(&mut self, item: &KitItem, quantity: u32, why: ItemReason) -> bool {
        self.add_as(item, (quantity, SYNC_MOVED), why)
    }

    /// [`Gear::add`] for a change of sync reason `sync` (a craft's
    /// [`nw_messages::items::SYNC_CRAFTED`]): each stack it adds to or makes shows it.
    pub(in crate::world) fn add_as(
        &mut self,
        item: &KitItem,
        (quantity, sync): (u32, u8),
        why: ItemReason,
    ) -> bool {
        let reason = sync;
        if quantity == 0 {
            return false;
        }
        let asked = quantity.min(MAX_STACK_QUANTITY);
        let limit = item
            .max_stack
            .unwrap_or(MAX_STACK_QUANTITY)
            .clamp(1, MAX_STACK_QUANTITY);
        let mut left = quantity.min(MAX_STACK_QUANTITY);
        let quick = self
            .worn
            .iter_mut()
            .filter(|(slot_id, _)| slot::QUICK_SLOTS.contains(slot_id))
            .filter_map(|(_, stack)| stack.as_mut());
        for stack in quick
            .chain(self.bag.iter_mut().flatten())
            .filter(|stack| stack.item_id == item.item_id)
        {
            let added = limit.saturating_sub(stack.item.quantity).min(left);
            if added > 0 {
                stack.item.quantity += added;
                stack.reason = reason;
            }
            left -= added;
        }
        while left > 0 {
            let part = left.min(limit);
            let new = self.new_stack(item, part);
            if !self.put_in_bag_as(new, reason) {
                break;
            }
            left -= part;
        }
        self.changed = true;
        self.unsaved = true;
        self.note_items(why, &item.item_id, i64::from(asked - left));
        left == 0
    }

    /// Takes the share `share(quantity)` out of every bag stack of an item that `conversions`
    /// maps (the free-for-all zone's cursed items), in the bag's slot order: the stacks taken,
    /// one per bag stack, with their own values. Each stack it takes from, or the slot it
    /// empties, shows [`SYNC_CRAFT_USED`] (Inferred: as the conversion that follows it in the
    /// same bundle, [`Gear::convert`]; the dead player's own record of the take is Unknown).
    pub(super) fn take_share(
        &mut self,
        conversions: &HashMap<String, String>,
        share: impl Fn(u32) -> u32,
    ) -> Vec<MovedStack> {
        let shares: Vec<(u32, MovedStack)> = (0_u32..)
            .zip(&self.bag)
            .filter_map(|(bag_slot, stack)| {
                let stack = stack
                    .as_ref()
                    .filter(|stack| conversions.contains_key(&stack.item_id))?;
                let quantity = share(stack.item.quantity).min(stack.item.quantity);
                (quantity > 0).then(|| {
                    (
                        bag_slot,
                        MovedStack {
                            item_id: stack.item_id.clone(),
                            quantity,
                            values: stack.own_values(),
                        },
                    )
                })
            })
            .collect();
        shares
            .into_iter()
            .filter(|(bag_slot, taken)| {
                self.take_from_slot_as(
                    *bag_slot,
                    (taken.quantity, SYNC_CRAFT_USED),
                    ItemReason::Pvp,
                )
            })
            .map(|(_, taken)| taken)
            .collect()
    }

    /// Turns every bag stack of an item that `conversions` maps (item id to the id it becomes,
    /// `MasterItemDefinitions.FFAConvertedItemId`) into the item it becomes, the same quantity;
    /// an item `kits` does not know stays as it is. Whether a stack changed.
    ///
    /// Observed (retail `FFA_ExitFFAAndCleanse` 246.447 s and `FFA_KillPlayerAndLoot`
    /// 237.905 s, the bundle that took the free-for-all flag off): every such stack leaves the
    /// bag first, then each converted item goes in, in the bag's slot order, onto a stack of its
    /// kind (27 cursed doubloons onto a stack of 1,218: 1,245) or into the first free slot (the
    /// slot a merged stack freed). Each stack it adds to or makes shows [`SYNC_CONVERTED`]; a
    /// slot left empty shows [`SYNC_CRAFT_USED`], as retail's did.
    pub(super) fn convert(
        &mut self,
        kits: &StarterKits,
        conversions: &HashMap<String, String>,
    ) -> bool {
        let mut converted: Vec<(&KitItem, u32)> = Vec::new();
        let mut taken: Vec<(String, u32)> = Vec::new();
        for stack in self.bag.iter().flatten() {
            let Some(into) = conversions
                .get(&stack.item_id)
                .and_then(|into| kits.item(into))
            else {
                continue;
            };
            converted.push((into, stack.item.quantity));
            match taken
                .iter_mut()
                .find(|(item_id, _)| *item_id == stack.item_id)
            {
                Some((_, quantity)) => *quantity = quantity.saturating_add(stack.item.quantity),
                None => taken.push((stack.item_id.clone(), stack.item.quantity)),
            }
        }
        // The free-for-all zone's cursed items become their plain ones.
        for (item_id, quantity) in &taken {
            self.take_as(item_id, (*quantity, SYNC_CRAFT_USED), ItemReason::Pvp);
        }
        for (into, quantity) in &converted {
            self.add_as(into, (*quantity, SYNC_CONVERTED), ItemReason::Pvp);
        }
        !converted.is_empty()
    }

    /// Where a client equips item `item_id` (any case; its `ItemClass` parts `classes`) from the
    /// bag: the bag slot and instance of its first stack and the paperdoll slot it goes into
    /// (the first slot of its worn kind, else its tool slot, else its jewelry slot); `None` when
    /// the bag holds none or the item has no slot.
    pub(super) fn equip_place(
        &self,
        item_id: &str,
        classes: &[String],
    ) -> Option<(u32, [u8; RAW_ID_LEN], u32)> {
        let (index, stack) = self.bag.iter().enumerate().find_map(|(index, stack)| {
            stack
                .as_ref()
                .filter(|stack| stack.item_id.eq_ignore_ascii_case(item_id))
                .map(|stack| (index, stack))
        })?;
        let slot_id = stack
            .kind
            .map(first_slot)
            .or_else(|| tool_slot_of(classes))
            .or_else(|| jewelry_slot_of(classes))?;
        Some((u32::try_from(index).ok()?, stack.item.instance, slot_id))
    }

    /// Equips each bag item of a worn kind into the first paperdoll slot of its kind, and each
    /// gathering tool (its `ItemClass` parts by `classes_of`) into its tool slot, while that slot
    /// is empty, as a client's equip ([`Self::equip`]) with the items `disabled` names left in
    /// the bag: a new character's class head and weapons start in the bag (bot soak 2026-11-21:
    /// a Soldier wore its chest, hands, legs and feet; its head, sword, shield and hatchet were
    /// in the bag). The ids worn, in bag order.
    pub(super) fn wear_bag_gear(
        &mut self,
        disabled: impl Fn(&str) -> bool,
        classes_of: impl Fn(&str) -> Vec<String>,
    ) -> Vec<String> {
        let candidates: Vec<(usize, u32, [u8; RAW_ID_LEN])> = self
            .bag
            .iter()
            .enumerate()
            .filter_map(|(index, stack)| {
                let stack = stack.as_ref()?;
                let slot_id = stack
                    .kind
                    .map(first_slot)
                    .or_else(|| tool_slot_of(&classes_of(&stack.item_id)))?;
                Some((index, slot_id, stack.item.instance))
            })
            .collect();
        candidates
            .into_iter()
            .filter_map(|(index, slot_id, instance)| {
                if self.worn_item(slot_id).is_some() {
                    return None;
                }
                let bag_slot = u32::try_from(index).ok()?;
                self.equip(bag_slot, slot_id, 1, instance, &disabled).ok()
            })
            .collect()
    }

    /// Equips `quantity` of the item of instance `instance` in bag slot `bag_slot` into paperdoll
    /// slot `slot_id`; an item worn there goes back to the bag. An item that `disabled` names
    /// (by item id) stays in the bag. The id of the equipped item.
    pub(super) fn equip(
        &mut self,
        bag_slot: u32,
        slot_id: u32,
        quantity: u32,
        instance: [u8; RAW_ID_LEN],
        disabled: impl Fn(&str) -> bool,
    ) -> Result<String, EquipRefusal> {
        let bag_index = usize::try_from(bag_slot).map_err(|_| EquipRefusal::NoSuchItem)?;
        let stack = self
            .bag
            .get(bag_index)
            .and_then(Option::as_ref)
            .filter(|stack| stack.item.instance == instance)
            .ok_or(EquipRefusal::NoSuchItem)?;
        if disabled(&stack.item_id) {
            return Err(EquipRefusal::Disabled);
        }
        if !fits(stack.kind, slot_id) {
            return Err(EquipRefusal::WrongSlot);
        }
        // The item it replaces in `slot_id` does not count (Inferred: the client's count takes a
        // slot type, `GetArtifactCount`).
        if let Some(kind) = stack.artifact
            && self.worn.iter().any(|(worn, other)| {
                *worn != slot_id
                    && other
                        .as_ref()
                        .is_some_and(|other| other.artifact == Some(kind))
            })
        {
            return Err(EquipRefusal::ArtifactLimit);
        }
        let moved = quantity.clamp(1, stack.item.quantity);
        let whole = moved == stack.item.quantity;
        let replaced = self
            .worn
            .iter()
            .position(|(worn, stack)| *worn == slot_id && stack.is_some());
        if replaced.is_some() && !whole && !self.bag_has_room() {
            return Err(EquipRefusal::BagFull);
        }
        let mut put_on = if whole {
            self.bag[bag_index].take().ok_or(EquipRefusal::NoSuchItem)?
        } else {
            let left = self.bag[bag_index]
                .as_mut()
                .ok_or(EquipRefusal::NoSuchItem)?;
            left.item.quantity -= moved;
            left.clone()
        };
        put_on.item.quantity = moved;
        let mut put_on = self.own_instance(put_on);
        if put_on.bind_on_equip {
            put_on.item.bound = true;
        }
        let item_id = put_on.item_id.clone();
        // The item worn there leaves its place emptied for the new one (retail newchar
        // 2026-09-18: the class kit's chest replaced the wanderer's at its visible index).
        if replaced.is_some()
            && let Some(taken_off) = self.take_off(slot_id)
        {
            self.bag_taken_off(taken_off, whole.then_some(bag_index));
        }
        self.put_on(slot_id, put_on);
        self.changed = true;
        self.unsaved = true;
        Ok(item_id)
    }
}

/// The off-hand option slot that goes with main-hand option slot `option`: 27 with 24 and 25
/// (retail paperdoll maps, 2026-11-07: the shield of slot 27 drawn with the flail of option 25
/// in `general-other-01`, and with the longsword of option 24), 29 with 26 (Unknown: no capture
/// draws option 26).
const fn off_hand_of(option: u32) -> Option<u32> {
    match option {
        slot::MAIN_HAND_OPTION_1 | slot::MAIN_HAND_OPTION_2 => Some(slot::OFF_HAND_OPTION_1),
        slot::MAIN_HAND_OPTION_3 => Some(slot::OFF_HAND_OPTION_3),
        _ => None,
    }
}

/// A stack of `quantity` of `item` for `character`.
fn stack(character: Uuid, item: &KitItem, quantity: u32) -> Stack {
    Stack {
        item_id: item.item_id.clone(),
        kind: item.slot,
        item: GearItem {
            item_index: item.item_index,
            quantity,
            gear_score: item.gear_score,
            durability: item.durability,
            max_durability: item.durability,
            perks: item.perks,
            look: ItemLook::default(),
            counter: 0,
            bound: item.bound,
            locked: false,
            instance: instance_id(character, &item.item_id),
        },
        key: None,
        max_stack: item.max_stack,
        perks: item.perk_ids.clone(),
        reason: SYNC_MOVED,
        draws_shield: item.draws_shield,
        artifact: item.artifact,
        bind_on_equip: item.bind_on_equip,
    }
}

/// The instance id of `item_id` for `character`: derived from both, so it stays the same over
/// logins, handoffs, and container moves (the beach bag's records carry these ids).
pub(super) fn instance_id(character: Uuid, item_id: &str) -> [u8; RAW_ID_LEN] {
    *Uuid::new_v5(&character, item_id.as_bytes()).as_bytes()
}

#[cfg(test)]
pub(crate) mod tests {
    use nw_content::starter::{ItemRow, StarterSource};

    use super::*;
    use nw_messages::paperdoll::{ItemVisual, SlotBits};
    use nw_messages::{ContainerState, OwnedItems, ReplicatedList};

    pub(crate) const BACKSTORY: &str = "Archetype_Mystic";
    pub(crate) const CHARACTER: Uuid = Uuid::from_u128(0x2b87_684d_c82c_46a4_90e4_c764_0247_7507);
    pub(crate) const SWORD: &str = "1hSwordT2_FTUE";
    pub(crate) const STAFF: &str = "MysticArchetype_2hStaffLife";
    pub(crate) const POTION: &str = "PotionHealthT1";
    /// A resource the kit does not give: the bag takes it from a gather.
    pub(crate) const FLINT: &str = "FlintT1";
    const POTION_SLOT: u32 = 14;
    const POTIONS: u32 = 2;
    /// The first bag slot.
    const FIRST_BAG_SLOT: u32 = 0;

    /// No item is disabled.
    pub(crate) fn none_disabled(_item_id: &str) -> bool {
        false
    }

    /// A kit of [`BACKSTORY`]: a chest and the sword at login, the staff in the bag.
    pub(crate) fn kits() -> StarterKits {
        kits_with(&[])
    }

    /// The gear of [`CHARACTER`] at login with the kit of [`BACKSTORY`] ([`kits`]): what a test
    /// player wears.
    pub(crate) fn starter_gear() -> Option<Gear> {
        Gear::starter(&kits(), CHARACTER, Some(BACKSTORY))
    }

    /// Retail `20261008-115632-215` 274.195 to 278.095 s (stacks of 100): new potions fill the
    /// quick slot's stack to 100 first; the rest, and every potion after it, goes to the bag.
    #[test]
    fn new_consumables_top_up_the_quick_slot_stack_first() {
        const LIMIT: u32 = 100;
        const WORN: u32 = 30;
        const GAINED: u32 = 80;
        const MORE: u32 = 5;
        let kits = kits();
        let mut potion = kits.item(POTION).expect("potion").clone();
        potion.max_stack = Some(LIMIT);
        let mut gear = starter_gear().expect("gear");
        assert!(gear.add(&potion, WORN, ItemReason::GmGive));
        let bag_slot = gear
            .bag
            .iter()
            .position(|stack| stack.as_ref().is_some_and(|stack| stack.item_id == POTION))
            .and_then(|index| u32::try_from(index).ok())
            .expect("the potions in the bag");
        assert_eq!(
            gear.equip(bag_slot, POTION_SLOT, WORN, instance(POTION), none_disabled),
            Ok(POTION.to_owned())
        );
        let worn = |gear: &Gear| {
            gear.worn_stacks()
                .find(|(slot_id, _)| *slot_id == POTION_SLOT)
                .map(|(_, stack)| stack.item.quantity)
        };
        assert_eq!(gear.bag_count(POTION), 0);
        assert!(gear.add(&potion, GAINED, ItemReason::GmGive));
        assert_eq!(worn(&gear), Some(LIMIT), "the quick slot fills first");
        assert_eq!(gear.bag_count(POTION), WORN + GAINED - LIMIT);
        assert!(gear.add(&potion, MORE, ItemReason::GmGive));
        assert_eq!(worn(&gear), Some(LIMIT));
        assert_eq!(gear.bag_count(POTION), WORN + GAINED + MORE - LIMIT);
    }

    /// The retail pbadb levels: quick slots 3 and 4 open at 15 and 25, the bag slots at 10, 30
    /// and 45, the second weapon at 1 and the third never; the first quick slot is always open.
    #[test]
    fn a_paperdoll_slot_opens_at_its_retail_level() {
        const FIRST_BAG_SLOT: u32 = 30;
        const THIRD_BAG_SLOT: u32 = 32;
        const NEW_CHARACTER: u32 = 1;
        const TOP_LEVEL: u32 = 65;
        let quick = slot::QUICK_SLOTS;
        let opens = [
            (quick[2], 15),
            (quick[3], 25),
            (FIRST_BAG_SLOT, 10),
            (THIRD_BAG_SLOT, 45),
        ];
        for (slot_id, level) in opens {
            assert_eq!(
                slot_unlocked(slot_id, level - 1),
                Err(EquipRefusal::Locked),
                "{slot_id} before {level}"
            );
            assert_eq!(
                slot_unlocked(slot_id, level),
                Ok(()),
                "{slot_id} at {level}"
            );
        }
        assert_eq!(slot_unlocked(quick[0], NEW_CHARACTER), Ok(()));
        assert_eq!(slot_unlocked(quick[1], NEW_CHARACTER), Ok(()));
        assert_eq!(
            slot_unlocked(slot::MAIN_HAND_OPTION_2, NEW_CHARACTER),
            Ok(())
        );
        assert_eq!(
            slot_unlocked(slot::MAIN_HAND_OPTION_3, TOP_LEVEL),
            Err(EquipRefusal::Locked)
        );
        assert_eq!(slot_unlocked(slot::CHEST, NEW_CHARACTER), Ok(()));
    }

    #[test]
    fn the_bag_s_gathering_tools_are_worn_in_their_tool_slots() {
        // `!gearup` of a bot with the pick and the knife in its bag (bot 2026-11-22: a quest
        // gather of `99E_MSQ_02_MyrddinCrystalsA` was refused `NoTool` with them in the bag).
        const PICK: &str = "2hPickT5";
        const KNIFE: &str = "1hSkinningKnifeT5";
        /// The mining and skinning tool slots (retail beach captures `12-1` and `12-2`).
        const MINING_SLOT: u32 = 36;
        const SKINNING_SLOT: u32 = 35;
        let kits = kits_with(&[
            (PICK, "EquippableTool+Axe+PickAxe"),
            (KNIFE, "EquippableTool+Axe+SkinningKnife"),
        ]);
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("kit");
        for item in [PICK, KNIFE] {
            assert!(
                gear.add(kits.item(item).expect("tool"), 1, ItemReason::GmGive),
                "{item}"
            );
        }
        let classes_of = |item_id: &str| -> Vec<String> {
            let tool = if item_id == PICK {
                "PickAxe"
            } else {
                "SkinningKnife"
            };
            ["EquippableTool", "Axe", tool].map(str::to_owned).into()
        };
        let worn = gear.wear_bag_gear(none_disabled, classes_of);
        assert!(worn.contains(&PICK.to_owned()) && worn.contains(&KNIFE.to_owned()));
        assert_eq!(gear.worn_item(MINING_SLOT), Some(PICK));
        assert_eq!(gear.worn_item(SKINNING_SLOT), Some(KNIFE));
    }

    /// Build 25810808 artifact jewelry: an amulet goes into 5, an earring (`EquippableToken`)
    /// into 6, a ring into 7 (the client enum `PaperdollSlotTypes`).
    #[test]
    fn a_jewelry_item_in_the_bag_is_equipped_into_its_jewelry_slot() {
        let jewelry = [
            (
                "Artifact_Set1_Amulet1",
                "Artifact+EquippableAmulet+Jewelry",
                AMULET_SLOT,
            ),
            (
                "Artifact_Set1_Earring1",
                "Artifact+EquippableToken+Jewelry",
                EARRING_SLOT,
            ),
            (
                "Artifact_Set1_Ring1",
                "Artifact+EquippableRing+Jewelry",
                RING_SLOT,
            ),
        ];
        let kits = kits_with(&jewelry.map(|(item, class, _)| (item, class)));
        for (item, class, wanted) in jewelry {
            // One gear each: a player wears one artifact at a time.
            let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("kit");
            let classes: Vec<String> = class.split('+').map(str::to_owned).collect();
            assert!(gear.add(kits.item(item).expect("item"), 1, ItemReason::GmGive));
            let (bag_slot, instance, slot_id) =
                gear.equip_place(item, &classes).expect("in the bag");
            assert_eq!(slot_id, wanted, "{item}");
            assert_eq!(
                gear.equip(bag_slot, slot_id, 1, instance, none_disabled),
                Ok(item.to_owned()),
                "the server takes the place the plan names"
            );
        }
        assert_eq!(jewelry_slot_of(&["Resource".to_owned()]), None);
    }

    #[test]
    fn a_tool_in_the_bag_is_equipped_into_its_tool_slot() {
        const KNIFE: &str = "1hSkinningKnifeT1";
        /// The skinning tool slot (retail beach capture `12-2`).
        const SKINNING_SLOT: u32 = 35;
        let kits = kits_with(&[(KNIFE, "EquippableTool+Axe+SkinningKnife")]);
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("kit");
        let classes: Vec<String> = ["EquippableTool", "Axe", "SkinningKnife"]
            .map(str::to_owned)
            .into();
        assert_eq!(gear.equip_place(KNIFE, &classes), None, "not in the bag");
        assert!(gear.add(kits.item(KNIFE).expect("knife"), 1, ItemReason::GmGive));
        let (bag_slot, instance, slot_id) = gear
            .equip_place("1hskinningknifet1", &classes)
            .expect("in the bag");
        assert_eq!(slot_id, SKINNING_SLOT);
        assert_eq!(
            gear.equip(bag_slot, slot_id, 1, instance, none_disabled),
            Ok(KNIFE.to_owned()),
            "the server takes the place the plan names"
        );
        assert_eq!(gear.worn_item(SKINNING_SLOT), Some(KNIFE));
        let fishing: Vec<String> = ["EquippableTool", "FishingPole"].map(str::to_owned).into();
        assert_eq!(
            tool_slot_of(&fishing),
            Some(super::super::fishing::FISHING_SLOT)
        );
        let flute: Vec<String> = ["EquippableTool", "InstrumentFlute"]
            .map(str::to_owned)
            .into();
        assert_eq!(
            tool_slot_of(&flute),
            Some(39),
            "retail: the flute went to 39"
        );
        assert_eq!(tool_slot_of(&["Resource".to_owned()]), None);
    }

    #[test]
    fn the_bag_gear_of_an_empty_worn_slot_is_worn_and_the_rest_stays_in_the_bag() {
        const HELM: &str = "HeavyHead_T1";
        const SECOND_HELM: &str = "HeavyHead_T2";
        const DISABLED_HELM: &str = "HeavyHead_Disabled";
        let head = "EquippableHead+Armor+Heavy";
        let kits = kits_with(&[(DISABLED_HELM, head), (HELM, head), (SECOND_HELM, head)]);
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("kit");
        for item in [DISABLED_HELM, HELM, SECOND_HELM, STAFF] {
            assert!(
                gear.add(kits.item(item).expect("item"), 1, ItemReason::GmGive),
                "{item}"
            );
        }
        let worn = gear.wear_bag_gear(|item_id| item_id == DISABLED_HELM, |_| Vec::new());
        assert_eq!(
            worn,
            vec![HELM.to_owned()],
            "the first helm the rules allow"
        );
        assert_eq!(gear.worn_item(slot::HEAD), Some(HELM));
        assert_eq!(gear.bag_count(SECOND_HELM), 1, "its slot was taken by then");
        assert_eq!(gear.bag_count(DISABLED_HELM), 1, "a disabled item stays");
        assert_eq!(
            gear.bag_count(STAFF),
            1,
            "the kit sword holds the first main-hand option"
        );
        assert!(
            gear.wear_bag_gear(none_disabled, |_| Vec::new()).is_empty(),
            "nothing more"
        );
    }

    /// The kit of [`BACKSTORY`] with its bag's staff worn in the second main-hand option: two
    /// weapons of two masteries (kill rewards).
    pub(crate) fn gear_with_staff() -> Gear {
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("kit");
        for item in kits.bag(BACKSTORY) {
            assert!(gear.add(item, 1, ItemReason::GmGive));
        }
        gear.equip(
            0,
            slot::MAIN_HAND_OPTION_1 + 1,
            1,
            instance(STAFF),
            none_disabled,
        )
        .expect("staff");
        gear
    }

    #[test]
    fn a_second_artifact_of_a_kind_is_refused_and_one_in_its_own_slot_is_not() {
        // Retail `ItemClass` cells of artifacts (build 25810808), made-up item ids.
        const BOW: &str = "Artifact_Test_2hBow";
        const SPEAR: &str = "Artifact_Test_2hSpear";
        const MUSKET: &str = "Artifact_Test_2hMusket";
        const HEAD: &str = "Artifact_Test_HeavyHead";
        let kits = kits_with(&[
            (BOW, "Artifact+Weapon+EquippableTwoHand+Bow+Ranged+NoGem"),
            (SPEAR, "Artifact+Weapon+EquippableTwoHand+Spear+Melee"),
            (MUSKET, "Artifact+Weapon+EquippableTwoHand+Musket+Ranged"),
            (HEAD, "Artifact+EquippableHead+Armor+Heavy"),
        ]);
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("kit");
        for item_id in [BOW, SPEAR, MUSKET, HEAD] {
            assert!(gear.add(kits.item(item_id).expect("artifact"), 1, ItemReason::GmGive));
        }
        let bag_slot = |gear: &Gear, item_id: &str| {
            gear.bag
                .iter()
                .position(|stack| stack.as_ref().is_some_and(|stack| stack.item_id == item_id))
                .and_then(|slot_id| u32::try_from(slot_id).ok())
                .expect("in the bag")
        };
        let equip = |gear: &mut Gear, item_id: &str, slot_id: u32| {
            gear.equip(
                bag_slot(gear, item_id),
                slot_id,
                1,
                instance(item_id),
                none_disabled,
            )
        };
        assert_eq!(
            equip(&mut gear, BOW, slot::MAIN_HAND_OPTION_1),
            Ok(BOW.to_owned())
        );
        assert_eq!(
            equip(&mut gear, SPEAR, slot::MAIN_HAND_OPTION_2),
            Err(EquipRefusal::ArtifactLimit)
        );
        // An armour artifact is of another kind.
        assert_eq!(equip(&mut gear, HEAD, slot::HEAD), Ok(HEAD.to_owned()));
        // The bow's own slot takes another weapon artifact in its place.
        assert_eq!(
            equip(&mut gear, MUSKET, slot::MAIN_HAND_OPTION_1),
            Ok(MUSKET.to_owned())
        );
    }

    #[test]
    fn a_sword_draws_the_shield_with_it_and_a_staff_does_not() {
        const SHIELD: &str = "1hRoundShieldT2";
        let kits = kits_with(&[(SHIELD, "Weapon+EquippableOffHand+Shield+RoundShield")]);
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("kit");
        for item in kits.bag(BACKSTORY) {
            assert!(gear.add(item, 1, ItemReason::GmGive));
        }
        assert!(gear.add(kits.item(SHIELD).expect("shield"), 1, ItemReason::GmGive));
        let bag_slot = |gear: &Gear, item_id: &str| {
            gear.bag
                .iter()
                .position(|stack| stack.as_ref().is_some_and(|stack| stack.item_id == item_id))
                .and_then(|slot_id| u32::try_from(slot_id).ok())
                .expect("in the bag")
        };
        for (item_id, slot_id) in [
            (SHIELD, slot::OFF_HAND_OPTION_1),
            (STAFF, slot::MAIN_HAND_OPTION_2),
        ] {
            gear.equip(
                bag_slot(&gear, item_id),
                slot_id,
                1,
                instance(item_id),
                none_disabled,
            )
            .expect("worn");
        }
        assert_eq!(gear.hands().off_hand, None, "all sheathed");
        assert!(gear.draw(0, 0, 0));
        gear.tick_hands(ATTACH_MS, 0);
        assert_eq!(
            gear.hands().off_hand,
            Some(slot::OFF_HAND_OPTION_1),
            "with the sword"
        );
        assert!(gear.draw(1, ATTACH_MS, 0));
        gear.tick_hands(2 * ATTACH_MS, 0);
        assert_eq!(
            gear.hands().off_hand,
            None,
            "the staff leaves it on the back"
        );
    }

    #[test]
    fn the_worn_perks_are_those_of_the_armor_and_the_weapon_in_the_hand() {
        let mut gear = gear_with_staff();
        for (slot_id, stack) in gear.worn.iter_mut() {
            if let Some(stack) = stack {
                stack.perks = vec![format!("Perk_{slot_id}")];
            }
        }
        let held = gear.held_option().expect("a weapon");
        let mut listed: Vec<String> = gear
            .worn_perks()
            .into_iter()
            .map(|(perk, _)| perk.to_owned())
            .collect();
        listed.sort();
        let mut wanted: Vec<String> = gear
            .worn_stacks()
            .map(|(slot_id, _)| slot_id)
            .filter(|slot_id| {
                !(slot::MAIN_HAND_OPTION_1..=slot::OFF_HAND_OPTION_3).contains(slot_id)
                    || *slot_id == held
            })
            .map(|slot_id| format!("Perk_{slot_id}"))
            .collect();
        wanted.sort();
        assert_eq!(listed, wanted);
        assert!(
            listed.contains(&format!("Perk_{held}")),
            "the weapon in the hand"
        );
        let weapons = gear.main_hand().count();
        assert!(weapons >= 2, "the kit's weapon and the staff");
    }

    #[test]
    fn a_new_item_worn_in_a_slot_sends_the_old_one_to_the_bag() {
        const LONGSWORD: &str = "Infix_Enrage_1hLongsword";
        const TOP: u32 = 800;
        let kits = kits_with(&[(LONGSWORD, "Weapon+EquippableMainHand+Sword+Melee")]);
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("kit");
        let mut longsword = kits.item(LONGSWORD).cloned().expect("item");
        longsword.gear_score = TOP;
        gear.wear_new(&longsword, slot::MAIN_HAND_OPTION_1)
            .expect("worn");
        assert_eq!(gear.main_weapon(), Some((LONGSWORD, TOP)));
        assert_eq!(gear.bag_count(SWORD), 1, "the kit sword went into the bag");
        assert!(
            gear.worn_items()
                .contains(&(slot::MAIN_HAND_OPTION_1, LONGSWORD.to_owned()))
        );
    }

    /// [`kits`] with the master rows of `extra` items too: (item id, item class).
    pub(crate) fn kits_with(extra: &[(&str, &str)]) -> StarterKits {
        let extra: Vec<(&str, &str, Option<u32>)> = extra
            .iter()
            .map(|(item_id, item_class)| (*item_id, *item_class, None))
            .collect();
        kits_with_stacks(&extra)
    }

    /// [`kits_with`] for `extra` items with a stack size: (item id, item class, `MaxStackSize`).
    pub(crate) fn kits_with_stacks(extra: &[(&str, &str, Option<u32>)]) -> StarterKits {
        kits_with_rows(
            extra
                .iter()
                .map(|(item_id, item_class, max_stack)| ItemRow {
                    max_stack: *max_stack,
                    ..gear_row(item_id, item_class)
                }),
        )
    }

    /// [`kits`] with the resource rows of `extra` items too: (item id, item class).
    pub(crate) fn kits_with_resources(extra: &[(&str, &str)]) -> StarterKits {
        kits_with_rows(
            extra
                .iter()
                .map(|(item_id, item_class)| resource_row(item_id, item_class)),
        )
    }

    /// A master row of a bound piece of gear with a gear score and durability of its own.
    fn gear_row(item_id: &str, item_class: &str) -> ItemRow {
        ItemRow {
            item_id: item_id.to_owned(),
            item_class: Some(item_class.to_owned()),
            gear_score: Some(75),
            durability: Some(375),
            bind_on_pickup: true,
            ..ItemRow::default()
        }
    }

    /// A master row of a resource as the data has it (`FlintT1`): no durability, not bound, it
    /// stacks.
    fn resource_row(item_id: &str, item_class: &str) -> ItemRow {
        ItemRow {
            durability: None,
            bind_on_pickup: false,
            ..gear_row(item_id, item_class)
        }
    }

    /// The kit of [`BACKSTORY`] with the master rows of its items and of `extra`.
    fn kits_with_rows(extra: impl IntoIterator<Item = ItemRow>) -> StarterKits {
        let mut rows = vec![
            gear_row("MysticArchetypeChest", "EquippableChest+Armor+Light"),
            gear_row(SWORD, "Weapon+EquippableMainHand+Sword+Melee"),
            gear_row(STAFF, "Weapon+EquippableTwoHand+LifeStaff+Magic"),
            gear_row(POTION, "Consumable+Potion"),
            resource_row(FLINT, "Resource"),
        ];
        rows.extend(extra);
        StarterKits::build(StarterSource {
            item_sheets: vec![("MasterItemDefinitions_Quest".to_owned(), rows)],
            backstories: vec![(
                BACKSTORY.to_owned(),
                format!("MysticArchetypeChest:1,{SWORD}:1,{STAFF}:0"),
            )],
            perk_indexes: std::collections::HashMap::new(),
        })
    }

    /// The whole elements of a list child of whole states.
    fn whole<T: Clone>(list: Option<&ReplicatedList<T>>) -> Vec<T> {
        list.and_then(ReplicatedList::full)
            .expect("a whole list")
            .elements
            .clone()
    }

    fn visible_slots(gear: &PlayerGear) -> Vec<u32> {
        whole(
            gear.paperdoll
                .public
                .as_ref()
                .and_then(|public| public.visible_slots.as_ref()),
        )
    }

    /// The owned-items keys of whole states.
    fn owned_keys(gear: &PlayerGear) -> Vec<u16> {
        gear.owned
            .owned
            .as_ref()
            .and_then(OwnedItems::full)
            .expect("owned")
            .elements
            .iter()
            .map(|owned| owned.key)
            .collect()
    }

    fn instance(item_id: &str) -> [u8; RAW_ID_LEN] {
        *Uuid::new_v5(&CHARACTER, item_id.as_bytes()).as_bytes()
    }

    #[test]
    fn a_test_world_start_tool_is_worn_in_its_tool_slot() {
        const AXE: &str = "LoggingAxeT1";
        const LOGGING_SLOT: u32 = 33;
        let kits = kits_with(&[(AXE, "Tool+LoggingAxe")]);
        let tools = [
            StartTool {
                item: AXE.to_owned(),
                slot: LOGGING_SLOT,
            },
            StartTool {
                item: "NoSuchTool".to_owned(),
                slot: LOGGING_SLOT + 1,
            },
        ];
        let gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY))
            .expect("gear")
            .with_tools(&kits, &tools);
        assert_eq!(gear.worn_item(LOGGING_SLOT), Some(AXE));
        assert_eq!(
            gear.worn_item(LOGGING_SLOT + 1),
            None,
            "an unknown item is left out"
        );
    }

    #[test]
    fn the_kit_is_worn_with_stable_instance_ids() {
        let kits = kits();
        let gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        let states = gear.states();
        assert_eq!(
            visible_slots(&states),
            vec![slot::CHEST, slot::MAIN_HAND_OPTION_1]
        );
        let again = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        assert_eq!(again.states(), states, "the same ids at the next login");
        assert_eq!(Gear::starter(&kits, CHARACTER, None), None);
        assert_eq!(
            Gear::starter(&kits, CHARACTER, Some("Archetype_Nobody")),
            None
        );
    }

    #[test]
    fn a_craft_takes_ingredients_out_of_the_bag_only() {
        const FLINTS: u32 = 3;
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        let flint = kits.item(FLINT).expect("flint");
        assert!(gear.add(flint, FLINTS, ItemReason::GmGive));
        assert_eq!(gear.bag_count("flintt1"), FLINTS);
        assert!(
            !gear.take(FLINT, FLINTS + 1, ItemReason::GmGive),
            "not that many"
        );
        assert_eq!(gear.bag_count(FLINT), FLINTS, "nothing taken");
        assert!(gear.take(FLINT, 2, ItemReason::GmGive));
        assert_eq!(gear.bag_count(FLINT), 1);
        assert!(gear.take(FLINT, 1, ItemReason::GmGive));
        assert_eq!(gear.bag_count(FLINT), 0, "the slot is empty");
        assert!(gear.carried().iter().all(|item| item.item_id != FLINT));
        assert_eq!(gear.bag_count(SWORD), 0, "a worn item is not in the bag");
        assert!(!gear.take(SWORD, 1, ItemReason::GmGive));
    }

    #[test]
    fn the_tutorial_takes_the_sword_and_equips_from_the_bag() {
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        assert_eq!(gear.take_change(), None);
        assert!(gear.remove(SWORD, 0, ItemReason::GmGive));
        assert!(!gear.remove(SWORD, 0, ItemReason::GmGive));
        let after = gear.take_change().expect("change");
        assert_eq!(
            visible_slots(&after),
            vec![slot::CHEST, slot::MAIN_HAND_OPTION_1],
            "retail keeps the sword's slot, emptied"
        );
        for item in kits.bag(BACKSTORY) {
            assert!(gear.add(item, 1, ItemReason::GmGive));
        }
        let potion = kits.item(POTION).expect("potion");
        assert!(gear.add(potion, 1, ItemReason::GmGive));
        assert!(
            gear.add(potion, 1, ItemReason::GmGive),
            "onto the same stack"
        );
        assert_eq!(
            gear.equip(0, slot::CHEST, 1, instance(STAFF), none_disabled),
            Err(EquipRefusal::WrongSlot)
        );
        assert_eq!(
            gear.equip(
                0,
                slot::MAIN_HAND_OPTION_1,
                1,
                instance(POTION),
                none_disabled
            ),
            Err(EquipRefusal::NoSuchItem)
        );
        assert_eq!(
            gear.equip(
                0,
                slot::MAIN_HAND_OPTION_1,
                1,
                instance(STAFF),
                none_disabled
            ),
            Ok(STAFF.to_owned())
        );
        assert_eq!(
            gear.equip(1, POTION_SLOT, POTIONS, instance(POTION), none_disabled),
            Ok(POTION.to_owned())
        );
        assert!(gear.take_change().is_some());
        let states = gear.states();
        assert_eq!(
            visible_slots(&states),
            vec![slot::CHEST, slot::MAIN_HAND_OPTION_1]
        );
        let hidden = whole(
            states
                .paperdoll
                .owner
                .as_ref()
                .and_then(|owner| owner.hidden_items.as_ref()),
        );
        assert_eq!(hidden[0].quantity, POTIONS);
        assert!(
            gear.bag.iter().all(Option::is_none),
            "the bag is empty again"
        );
        assert_eq!(
            gear.main_weapon(),
            Some((STAFF, 75)),
            "the staff in the hand"
        );
        // Drinking: one potion less per use; the last one empties the slot.
        assert_eq!(gear.worn_item(POTION_SLOT), Some(POTION));
        assert_eq!(
            gear.use_one(POTION_SLOT, ItemReason::GmGive),
            Some(POTION.to_owned())
        );
        assert!(gear.take_change().is_some());
        assert_eq!(
            gear.use_one(POTION_SLOT, ItemReason::GmGive),
            Some(POTION.to_owned())
        );
        assert_eq!(gear.worn_item(POTION_SLOT), None);
        assert_eq!(gear.use_one(POTION_SLOT, ItemReason::GmGive), None);
        // The quest's end: a fresh stack of potions in the quick slot.
        gear.renew(potion, (POTIONS, POTION_SLOT), 0, ItemReason::GmGive);
        assert_eq!(gear.worn_item(POTION_SLOT), Some(POTION));
        assert_eq!(
            gear.use_one(POTION_SLOT, ItemReason::GmGive),
            Some(POTION.to_owned())
        );
        assert_eq!(gear.worn_item(POTION_SLOT), Some(POTION), "one left");
    }

    #[test]
    fn a_removed_weapon_leaves_the_hand_and_its_place_for_the_next() {
        const DRAWN_NS: u64 = 1;
        const REMOVED_NS: u64 = 2;
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        assert!(gear.draw(0, 0, DRAWN_NS));
        gear.tick_hands(ATTACH_MS, DRAWN_NS);
        assert!(gear.remove(SWORD, REMOVED_NS, ItemReason::GmGive));
        let after = gear.take_change().expect("change");
        let public = after.paperdoll.public.as_ref().expect("public");
        assert_eq!(whole(public.visuals.as_ref())[1], ItemVisual::of(0));
        assert_eq!(
            gear.hands(),
            Hands {
                drawn: None,
                active: Some(slot::MAIN_HAND_OPTION_1),
                attached: false,
                off_hand: None,
                ammo: [
                    Some(LoadedAmmo {
                        count: 0,
                        time_ns: REMOVED_NS
                    }),
                    Some(LoadedAmmo {
                        count: 0,
                        time_ns: DRAWN_NS
                    }),
                ],
            },
            "nothing in the hand; the put-away option stamped at the removal (retail 2026-09-18: \
             option 1's ammo 0 at the server time), still the selected one"
        );
        assert_eq!(gear.main_weapon(), None);
        assert!(
            gear.carried().iter().all(|item| item.item_id != SWORD),
            "not saved"
        );
        // The next weapon goes into the sword's place: owned key 1, as retail's greatsword.
        for item in kits.bag(BACKSTORY) {
            assert!(gear.add(item, 1, ItemReason::GmGive));
        }
        assert_eq!(
            gear.equip(
                0,
                slot::MAIN_HAND_OPTION_1,
                1,
                instance(STAFF),
                none_disabled
            ),
            Ok(STAFF.to_owned())
        );
        assert!(gear.take_change().is_some());
        let states = gear.states();
        assert_eq!(
            visible_slots(&states),
            vec![slot::CHEST, slot::MAIN_HAND_OPTION_1]
        );
        assert_eq!(owned_keys(&states), [0, 1]);
    }

    /// A worn bag and its weight perk raise the bag state's carry bonus (retail values of
    /// `BagAT4` at 525 with `PerkID_Bags_WeightAdd`: 2,750 + 886).
    #[test]
    fn a_worn_bag_and_its_weight_perk_raise_the_carry_bonus() {
        use nw_content::generated::{
            AffixStatData, ArmorItemDefinitions, MasterItemDefinitions, PerkData, Tables,
        };
        use nw_content::table::Table;

        const BAG: &str = "BagAT4";
        const WEIGHT_ADD: &str = "PerkID_Bags_WeightAdd";
        const BAG_GEAR_SCORE: u32 = 525;
        const RETAIL_BAG_CARRY: u32 = 2_750 + 886;
        /// Any worn slot: the carry weight does not depend on the slot.
        const WORN_SLOT: u32 = slot::CHEST;
        fn table<T>(rows: Vec<T>) -> Vec<Table<T>> {
            vec![Table {
                source_path: String::new(),
                unique_id: String::new(),
                rows,
            }]
        }
        fn row<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> T {
            serde_json::from_value(value).expect("row")
        }
        let tables = Tables {
            master_item_definitions: table(vec![row::<MasterItemDefinitions>(
                serde_json::json!({"item_id": BAG, "item_stats_ref": BAG, "min_gear_score": 400}),
            )]),
            armor_item_definitions: table(vec![row::<ArmorItemDefinitions>(
                serde_json::json!({"weapon_id": BAG, "encumbrance": 2250, "encumbrance_per_gs": 4}),
            )]),
            affix_stat_data: table(vec![row::<AffixStatData>(
                serde_json::json!({"status_id": "Affix_Bags_WeightAdd", "encumbrance": 500.0}),
            )]),
            perk_data: table(vec![row::<PerkData>(serde_json::json!({
                "perk_id": WEIGHT_ADD,
                "affix": "Affix_Bags_WeightAdd",
                "scaling_per_gear_score": "0.00181818181818182",
                "channel": 0,
                "condition_event": "",
                "perk_type": "Generated",
            }))]),
            ..Tables::default()
        };
        let bonuses = CarryBonuses::from_tables(&tables);
        let kits = kits_with(&[(BAG, "Equippable+Bag")]);
        let bag = CarriedItem {
            item_id: BAG.to_owned(),
            quantity: 1,
            place: ItemPlace::Worn(WORN_SLOT),
            state: nw_bus::ItemState {
                gear_score: Some(BAG_GEAR_SCORE),
                perks: Some(vec![WEIGHT_ADD.to_owned()]),
                ..nw_bus::ItemState::default()
            },
        };
        let mut gear = Gear::carried_in(&kits, CHARACTER, &[bag], None, None);
        let first = gear.first_states();
        assert_eq!(first.bag.bonus_max_encumbrance, Some(0));
        let carry = gear.carry_weight(&bonuses);
        assert_eq!(carry, RETAIL_BAG_CARRY);
        gear.set_carry_bonus(carry);
        let change = gear.take_change().expect("the bonus changed");
        assert_eq!(change.bag.bonus_max_encumbrance, Some(RETAIL_BAG_CARRY));
        gear.set_carry_bonus(carry);
        assert_eq!(gear.take_change(), None, "the same bonus sends nothing");
    }

    #[test]
    fn a_taken_players_item_states_go_on_above_its_clients() {
        /// The item states version a client holds after a while on the sim before.
        const CLIENT_VERSION: u64 = 45;
        let kits = kits();
        let gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        let carried = gear.carried();
        let joined = Gear::carried_in(&kits, CHARACTER, &carried, None, None).above(0);
        assert_eq!(
            joined.version(),
            FIRST_GEAR_VERSION,
            "a login starts at the retail value"
        );
        let mut taken =
            Gear::carried_in(&kits, CHARACTER, &carried, None, None).above(CLIENT_VERSION);
        assert!(
            taken.version() > CLIENT_VERSION,
            "the client drops item states that are not newer than its own"
        );
        let first = taken.version();
        taken.add(&kits.bag(BACKSTORY)[0], 1, ItemReason::GmGive);
        taken.take_change().expect("a change");
        assert!(taken.version() > first);
    }

    #[test]
    fn carried_items_come_back_the_same() {
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        for item in kits.bag(BACKSTORY) {
            gear.add(item, 1, ItemReason::GmGive);
        }
        let mut carried = gear.carried();
        let again = Gear::carried_in(&kits, CHARACTER, &carried, None, None);
        assert_eq!(again.states(), gear.states());
        carried.push(CarriedItem {
            item_id: "NoSuchItem".to_owned(),
            quantity: 1,
            place: ItemPlace::Bag(0),
            state: nw_bus::ItemState::default(),
        });
        let potion = CarriedItem {
            item_id: POTION.to_owned(),
            quantity: 1,
            place: ItemPlace::Bag(0),
            state: nw_bus::ItemState::default(),
        };
        carried.push(potion);
        let moved = Gear::carried_in(&kits, CHARACTER, &carried, None, None);
        assert_eq!(
            moved.bag[1].as_ref().map(|stack| stack.item_id.as_str()),
            Some(POTION),
            "a taken bag slot sends it to a free one"
        );
    }

    #[test]
    fn a_change_of_items_is_taken_for_a_save_once() {
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        assert_eq!(gear.take_unsaved(), None, "a new kit has nothing to save");
        gear.draw(slot::MAIN_HAND_OPTION_1, 0, 0);
        assert_eq!(
            gear.take_unsaved(),
            None,
            "drawing a weapon changes no item"
        );
        let flint = kits.item(FLINT).expect("flint").clone();
        assert!(gear.add(&flint, 1, ItemReason::GmGive));
        assert_eq!(gear.take_unsaved(), Some(gear.carried()));
        assert_eq!(gear.take_unsaved(), None);
        assert!(gear.remove(FLINT, 0, ItemReason::GmGive));
        assert!(gear.take_unsaved().is_some());
    }

    #[test]
    fn a_stack_holds_one_to_the_largest_stored_quantity() {
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        let flint = kits.item(FLINT).expect("flint").clone();
        assert!(
            !gear.add(&flint, 0, ItemReason::GmGive),
            "no stack of nothing"
        );
        assert!(gear.add(&flint, MAX_STACK_QUANTITY, ItemReason::GmGive));
        assert!(gear.add(&flint, 1, ItemReason::GmGive));
        let stacks: Vec<u32> = gear
            .carried()
            .iter()
            .filter(|stack| stack.item_id == FLINT)
            .map(|stack| stack.quantity)
            .collect();
        assert_eq!(
            stacks,
            [MAX_STACK_QUANTITY, 1],
            "the database stores at most i32::MAX per stack; the rest starts a new one"
        );
    }

    #[test]
    fn the_drawn_weapon_goes_with_the_items_to_another_sim() {
        const SECOND_OPTION: u32 = slot::MAIN_HAND_OPTION_1 + 1;
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        gear.draw(1, 0, 0);
        assert_eq!(gear.drawn(), Some(SECOND_OPTION));
        let taken = Gear::carried_in(
            &kits,
            CHARACTER,
            &gear.carried(),
            gear.drawn(),
            Some(gear.active()),
        );
        assert_eq!(taken.drawn(), Some(SECOND_OPTION));
        assert!(taken.hands().attached, "already in the hand");
        let fresh = Gear::carried_in(&kits, CHARACTER, &gear.carried(), None, None);
        assert_eq!(fresh.drawn(), None);
        assert_eq!(fresh.active(), slot::MAIN_HAND_OPTION_1, "the first one");
        // Sheathed on the other sim, the second option stays the selected one.
        let sheathed =
            Gear::carried_in(&kits, CHARACTER, &gear.carried(), None, Some(gear.active()));
        assert_eq!(sheathed.drawn(), None);
        assert_eq!(sheathed.active(), SECOND_OPTION);
    }

    #[test]
    fn a_worn_item_goes_back_to_the_bag_slot() {
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        for item in kits.bag(BACKSTORY) {
            gear.add(item, 1, ItemReason::GmGive);
        }
        assert_eq!(
            gear.equip(
                0,
                slot::MAIN_HAND_OPTION_1,
                1,
                instance(STAFF),
                none_disabled
            ),
            Ok(STAFF.to_owned())
        );
        let back = gear.bag[0].as_ref().expect("the sword is in the bag");
        assert_eq!(back.item_id, SWORD);
    }

    #[test]
    fn a_drawn_weapon_reaches_the_hand_and_a_shot_weapon_reloads() {
        const SHOTS: u8 = 2;
        const RELOAD_MS: u64 = 1_460;
        const NOW: u64 = 10_000;
        const TIME_NS: u64 = 7;
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        // The kit sword is a two-shot weapon here.
        gear.arm(
            |item| (item == SWORD).then_some((SHOTS, RELOAD_MS)),
            TIME_NS,
        );
        let hands = gear.hands();
        assert_eq!(hands.drawn, None, "every weapon sheathed at login");
        assert_eq!(
            hands.ammo[0],
            Some(LoadedAmmo {
                count: SHOTS,
                time_ns: TIME_NS
            })
        );
        gear.draw(0, NOW, TIME_NS);
        assert_eq!(gear.hands().drawn, Some(slot::MAIN_HAND_OPTION_1));
        assert!(!gear.hands().attached);
        gear.tick_hands(NOW + ATTACH_MS, 0);
        assert!(gear.hands().attached, "in the hand after the attach time");
        assert!(gear.fire(NOW));
        assert!(gear.fire(NOW));
        assert!(!gear.fire(NOW), "empty after two shots");
        assert_eq!(gear.hands().ammo[0].map(|ammo| ammo.count), Some(0));
        gear.tick_hands(NOW + RELOAD_MS - 1, 0);
        assert!(!gear.fire(NOW + RELOAD_MS - 1));
        gear.tick_hands(NOW + RELOAD_MS, 0);
        assert_eq!(gear.hands().ammo[0].map(|ammo| ammo.count), Some(SHOTS));
        // The same weapon again keeps its shots; arming checks only changed slots.
        assert!(gear.fire(NOW + RELOAD_MS));
        gear.arm(|_| Some((SHOTS, RELOAD_MS)), TIME_NS);
        assert_eq!(gear.hands().ammo[0].map(|ammo| ammo.count), Some(SHOTS - 1));
    }

    /// An action's load passes what the weapon holds, a shot takes one of it, an emptied weapon
    /// loads again after its reload, and a full load fills it (the Mortar Shot's 3 shots in a
    /// blunderbuss of 2, its mode's empty weapon on exit, the reload's `WeaponReloaded`).
    #[test]
    fn an_action_loads_the_weapon_in_the_hand() {
        const SHOTS: u8 = 2;
        const MORTAR_SHOTS: u8 = 3;
        const RELOAD_MS: u64 = 1_460;
        const NOW: u64 = 10_000;
        const TIME_NS: u64 = 7;
        let mut gear = gun_kit_gear(SHOTS, RELOAD_MS, TIME_NS);
        gear.draw(0, NOW, TIME_NS);
        assert!(gear.load_held(AmmoLoad::Count(MORTAR_SHOTS), NOW));
        assert_eq!(gear.held_loaded(), Some(MORTAR_SHOTS));
        assert!(gear.fire(NOW));
        assert_eq!(gear.held_loaded(), Some(MORTAR_SHOTS - 1));
        assert!(gear.load_held(AmmoLoad::Count(0), NOW));
        gear.tick_hands(NOW + RELOAD_MS - 1, 0);
        assert_eq!(gear.held_loaded(), Some(0));
        gear.tick_hands(NOW + RELOAD_MS, 0);
        assert_eq!(
            gear.held_loaded(),
            Some(SHOTS),
            "loaded again after its reload"
        );
        assert!(gear.fire(NOW + RELOAD_MS));
        assert!(gear.fire(NOW + RELOAD_MS));
        assert!(gear.load_held(AmmoLoad::Full, NOW + RELOAD_MS));
        gear.tick_hands(NOW + 2 * RELOAD_MS, 0);
        assert_eq!(gear.held_loaded(), Some(SHOTS), "full, no reload left");
    }

    /// The kit gear with its sword a gun of `shots` shots and a reload of `reload_ms`, armed at
    /// `time_ns`.
    fn gun_kit_gear(shots: u8, reload_ms: u64, time_ns: u64) -> Gear {
        let mut gear = starter_gear().expect("gear");
        gear.arm(
            |item| (item == SWORD).then_some((shots, reload_ms)),
            time_ns,
        );
        gear
    }

    /// The changed elements of `list`.
    fn changes<T: Clone>(list: Option<&ReplicatedList<T>>) -> Vec<(u32, T)> {
        match list {
            Some(ReplicatedList::Changes(changes)) => changes
                .iter()
                .map(|change| (change.index, change.value.clone()))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Retail `Fishing`: the musket of weapon option 1 put away at the fishing key, the pole of
    /// hidden slot 37 in the gather hand at 1782652225355 (sheathed `00 00 00 3f`, attached
    /// `00 02 00 00`, visible slot 9 with the pole's visual, hidden slot 37 an empty record in
    /// its place) and out of it at 1782652274088 (sheathed `00 02 00 3f`, nothing attached, the
    /// visual of slot 9 empty in its place, the pole back in slot 37).
    #[test]
    fn a_tool_in_the_gather_hand_shows_in_slot_9_and_goes_back_to_its_slot() {
        const MUSKET: &str = "2hMusketT1";
        const POLE: &str = "2hFishingPoleT1";
        const FISHING_SLOT: u32 = 37;
        const IN_HAND_SHEATHED: SlotBits = SlotBits([0, 0, 0, 63, 0, 0, 0]);
        const IN_HAND_ATTACHED: SlotBits = SlotBits([0, 2, 0, 0, 0, 0, 0]);
        const PUT_AWAY_SHEATHED: SlotBits = SlotBits([0, 2, 0, 63, 0, 0, 0]);
        const NOTHING_ATTACHED: SlotBits = SlotBits([0; 7]);
        const TIME_NS: u64 = 1_782_652_224_871_000_000;
        const LATER_MS: u64 = 1_000;
        let kits = kits_with(&[
            (MUSKET, "EquippableTwoHand+Musket"),
            (POLE, "EquippableTool+FishingPole"),
        ]);
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        let musket = kits.item(MUSKET).expect("musket");
        let pole = kits.item(POLE).expect("pole");
        gear.renew(
            musket,
            (1, slot::MAIN_HAND_OPTION_1),
            TIME_NS,
            ItemReason::GmGive,
        );
        gear.renew(pole, (1, FISHING_SLOT), TIME_NS, ItemReason::GmGive);
        assert!(gear.draw(0, 0, TIME_NS));
        gear.tick_hands(LATER_MS, TIME_NS);
        gear.take_change();
        assert!(
            !gear.hold_tool(Some(slot::GATHERABLE_HAND)),
            "nothing worn there"
        );
        // The fishing key puts the musket away; the pole comes into the hand.
        assert!(gear.put_away(TIME_NS));
        assert!(gear.hold_tool(Some(FISHING_SLOT)));
        assert!(!gear.hold_tool(Some(FISHING_SLOT)), "once");
        let states = gear.take_change().expect("the client is told");
        let public = states.paperdoll.public.as_ref().expect("public");
        assert_eq!(public.sheathed, Some(IN_HAND_SHEATHED));
        assert_eq!(public.attached, Some(IN_HAND_ATTACHED));
        let [(shown_at, shown_slot)] = changes(public.visible_slots.as_ref())[..] else {
            panic!("one new visible slot: {:?}", public.visible_slots);
        };
        assert_eq!(shown_slot, slot::GATHERABLE_HAND);
        let visuals = changes(public.visuals.as_ref());
        assert_eq!(
            visuals
                .iter()
                .map(|(at, look)| (*at, look.item_index))
                .collect::<Vec<_>>(),
            [(shown_at, pole.item_index)]
        );
        let owner = states.paperdoll.owner.as_ref().expect("owner");
        let hidden = changes(owner.hidden_items.as_ref());
        let [(_, empty)] = hidden[..] else {
            panic!("the pole's hidden record is emptied in its place: {hidden:?}");
        };
        assert_eq!(
            (empty.quantity, empty.sync_reason),
            (0, nw_messages::items::SYNC_UNEQUIPPED)
        );
        assert!(
            owner.hidden_slots.is_none(),
            "the hidden slots keep their order"
        );
        assert_eq!(
            gear.visible_items()
                .iter()
                .find(|worn| worn.slot == slot::GATHERABLE_HAND)
                .and_then(|worn| worn.item)
                .map(|item| item.item_index),
            Some(pole.item_index),
            "the others see the pole"
        );
        assert_eq!(
            gear.worn_item(FISHING_SLOT),
            Some(POLE),
            "still worn in its slot"
        );
        assert_eq!(gear.drawn(), None, "no weapon to shoot");
        // The pole goes back: slot 9 stays, empty, in its place.
        assert!(gear.hold_tool(None));
        let states = gear.take_change().expect("the client is told");
        let public = states.paperdoll.public.as_ref().expect("public");
        assert_eq!(public.sheathed, Some(PUT_AWAY_SHEATHED));
        assert_eq!(public.attached, Some(NOTHING_ATTACHED));
        assert!(public.visible_slots.is_none(), "slot 9 keeps its place");
        assert_eq!(
            changes(public.visuals.as_ref())
                .iter()
                .map(|(at, look)| (*at, look.item_index))
                .collect::<Vec<_>>(),
            [(shown_at, 0)]
        );
        let owner = states.paperdoll.owner.as_ref().expect("owner");
        assert_eq!(
            changes(owner.hidden_items.as_ref())
                .iter()
                .map(|(_, record)| record.item_index)
                .collect::<Vec<_>>(),
            [pole.item_index]
        );
    }

    #[test]
    fn an_attack_with_every_weapon_sheathed_draws_it_into_the_hand_and_tells_the_client() {
        /// Retail newchar 2026-09-12 at 1792415139441 and 2026-09-18 at 1792695769648, 32 and
        /// 35 ms after the first attack press of the ship fight: the own paperdoll's sheathed map
        /// (slots 9, 25 to 29) and attached map (slot 24).
        const RETAIL_SHEATHED: SlotBits = SlotBits([0, 2, 0, 62, 0, 0, 0]);
        const RETAIL_ATTACHED: SlotBits = SlotBits([0, 0, 0, 1, 0, 0, 0]);
        const NOW_NS: u64 = 1_792_695_769_624_369_200;
        const LATER_NS: u64 = NOW_NS + 1;
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        assert_eq!(gear.take_change(), None);
        assert!(gear.draw_to_attack(NOW_NS));
        let states = gear.take_change().expect("the client is told");
        let public = states.paperdoll.public.as_ref().expect("public");
        assert_eq!(public.sheathed, Some(RETAIL_SHEATHED));
        assert_eq!(
            public.attached,
            Some(RETAIL_ATTACHED),
            "in the hand at once"
        );
        assert_eq!(
            gear.hands().ammo,
            [
                Some(LoadedAmmo {
                    count: 0,
                    time_ns: 0
                }),
                Some(LoadedAmmo {
                    count: 0,
                    time_ns: NOW_NS
                }),
            ],
            "only the other option is stamped (retail a2=0 at the server time)"
        );
        assert!(!gear.draw_to_attack(LATER_NS), "a drawn weapon stays");
        assert_eq!(gear.take_change(), None);
    }

    #[test]
    fn an_attack_with_every_weapon_sheathed_draws_the_selected_option() {
        const SECOND_OPTION: u32 = slot::MAIN_HAND_OPTION_1 + 1;
        const NOW_NS: u64 = 5;
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        assert!(gear.add(kits.item(STAFF).expect("staff"), 1, ItemReason::GmGive));
        assert_eq!(
            gear.equip(0, SECOND_OPTION, 1, instance(STAFF), none_disabled),
            Ok(STAFF.to_owned())
        );
        // Selected on another sim, every weapon sheathed: the second option is drawn.
        let mut moved =
            Gear::carried_in(&kits, CHARACTER, &gear.carried(), None, Some(SECOND_OPTION));
        assert!(moved.draw_to_attack(NOW_NS));
        assert_eq!(moved.drawn(), Some(SECOND_OPTION));
        assert_eq!(moved.main_weapon().map(|(item, _)| item), Some(STAFF));
        assert_eq!(
            moved.hands().ammo[0].map(|ammo| ammo.time_ns),
            Some(NOW_NS),
            "the first option is the other one"
        );
        // An empty selected option draws nothing.
        let mut empty =
            Gear::carried_in(&kits, CHARACTER, &gear.carried(), None, Some(SECOND_OPTION));
        assert!(empty.remove(STAFF, NOW_NS, ItemReason::GmGive));
        assert!(!empty.draw_to_attack(NOW_NS));
        assert_eq!(empty.drawn(), None);
    }

    #[test]
    fn a_put_away_gun_is_stamped_when_it_is_loaded_again() {
        /// The retail blunderbuss: `MaxLoadedAmmo` 2, `AutoReloadAmmoSeconds` 1.46.
        const SHOTS: u8 = 2;
        const RELOAD_MS: u64 = 1_460;
        const ARMED_NS: u64 = 1;
        const KEY_NS: u64 = 1_000_000_000;
        // Retail newchar 2026-09-18 at 1792695954760: the second weapon key put the blunderbuss
        // away with its 2 shots, loaded at the server time plus 1.46 s.
        let mut gear = gun_kit_gear(SHOTS, RELOAD_MS, ARMED_NS);
        assert!(gear.draw(0, 0, ARMED_NS));
        assert!(gear.draw(1, 0, KEY_NS));
        assert_eq!(
            gear.hands().ammo[0],
            Some(LoadedAmmo {
                count: SHOTS,
                time_ns: KEY_NS + RELOAD_MS * NS_PER_MS
            })
        );
    }

    #[test]
    fn a_weapon_key_from_all_sheathed_stamps_the_selected_and_the_other_option() {
        const FIRST_NS: u64 = 3;
        const SECOND_NS: u64 = 4;
        // The selected option picked again (retail: both options stamped, 47 of 49).
        let mut gear = starter_gear().expect("gear");
        assert!(gear.draw(0, 0, FIRST_NS));
        let stamps = |gear: &Gear| gear.hands().ammo.map(|ammo| ammo.map(|ammo| ammo.time_ns));
        assert_eq!(stamps(&gear), [Some(FIRST_NS), Some(FIRST_NS)]);
        // A swap stamps the option put away only (retail: 1,243 of 1,243).
        assert!(gear.draw(1, 0, SECOND_NS));
        assert_eq!(stamps(&gear), [Some(SECOND_NS), Some(FIRST_NS)]);
        assert_eq!(gear.active(), slot::MAIN_HAND_OPTION_1 + 1);
    }

    #[test]
    fn a_put_away_sheathes_the_weapon_and_stamps_its_option() {
        const DRAWN_NS: u64 = 1;
        const AWAY_NS: u64 = 2;
        let stamps = |gear: &Gear| gear.hands().ammo.map(|ammo| ammo.map(|ammo| ammo.time_ns));
        let mut gear = starter_gear().expect("gear");
        assert!(gear.draw_to_attack(DRAWN_NS));
        assert!(gear.take_change().is_some());
        assert!(gear.put_away(AWAY_NS));
        let away = gear.take_change().expect("the client is told");
        let public = away.paperdoll.public.as_ref().expect("public");
        assert_eq!(public.sheathed, Some(SlotBits([0, 2, 0, 63, 0, 0, 0])));
        assert_eq!(public.attached, Some(SlotBits([0; 7])));
        assert_eq!(
            stamps(&gear),
            [Some(AWAY_NS), Some(DRAWN_NS)],
            "the put-away option"
        );
        assert_eq!(gear.hands().drawn, None);
        assert!(!gear.put_away(AWAY_NS), "nothing drawn");
    }

    /// The main hand the player's actions leave: a draw from all sheathed, a swap, a put-away,
    /// another option selected while sheathed, and nothing for a hand the gear holds or an
    /// empty option.
    #[test]
    fn the_gear_takes_the_hand_the_actions_leave() {
        const NOW: u64 = 10;
        const TIME_NS: u64 = 3;
        let mut gear = gear_with_staff();
        let mut take = |option, drawn| gear.take_hands((option, drawn), NOW, TIME_NS);
        assert_eq!(take(0, false), HandMove::Kept, "sheathed already");
        assert_eq!(take(0, true), HandMove::Drawn);
        assert_eq!(take(0, true), HandMove::Kept, "drawn already");
        assert_eq!(take(1, true), HandMove::Swapped);
        assert_eq!(take(1, false), HandMove::Sheathed);
        assert_eq!(take(0, false), HandMove::Sheathed, "the first selected");
        assert_eq!(take(2, true), HandMove::Kept, "the third option is empty");
        assert_eq!(gear.drawn(), None);
        assert_eq!(gear.active(), slot::MAIN_HAND_OPTION_1);
        assert_eq!(
            gear.take_hands((1, true), NOW, TIME_NS),
            HandMove::Drawn,
            "from all sheathed: a draw, no swap"
        );
        assert_eq!(gear.main_weapon().map(|(item, _)| item), Some(STAFF));
    }

    #[test]
    fn the_sheathe_action_puts_the_weapon_away_at_its_marker_once() {
        const MARKER_MS: u64 = 400;
        const NOW: u64 = 10;
        const AWAY_NS: u64 = 5;
        let mut gear = starter_gear().expect("gear");
        assert!(!gear.sheathe(NOW, MARKER_MS), "nothing drawn");
        assert!(gear.draw_to_attack(1));
        assert!(gear.take_change().is_some());
        assert!(gear.sheathe(NOW, MARKER_MS));
        assert!(!gear.sheathe(NOW + 1, MARKER_MS), "one put-away at a time");
        gear.tick_hands(NOW + MARKER_MS - 1, AWAY_NS);
        assert_eq!(gear.drawn(), Some(slot::MAIN_HAND_OPTION_1));
        gear.tick_hands(NOW + MARKER_MS, AWAY_NS);
        assert_eq!(gear.drawn(), None);
        assert_eq!(
            gear.hands().ammo[0].map(|ammo| ammo.time_ns),
            Some(AWAY_NS),
            "stamped as a put-away"
        );
        assert!(gear.take_change().is_some(), "the client is told");
        // A new draw before the marker ends the action.
        assert!(gear.draw_to_attack(1));
        assert!(gear.sheathe(NOW, MARKER_MS));
        assert!(gear.draw(1, NOW, 1));
        gear.tick_hands(NOW + MARKER_MS, AWAY_NS);
        assert_eq!(gear.drawn(), Some(slot::MAIN_HAND_OPTION_1 + 1));
    }

    #[test]
    fn a_change_of_the_hands_goes_out_as_its_children_alone() {
        /// Retail newchar 2026-09-18 at 1792695769648: the draw of the attack press sent the
        /// own paperdoll's `a2`, `sheathed` and `attached`, not the item lists or the bag.
        const DRAW_NS: u64 = 1_792_695_769_624_369_200;
        let mut gear = starter_gear().expect("gear");
        let first = gear.first_states();
        assert!(
            first
                .paperdoll
                .owner
                .as_ref()
                .is_some_and(|owner| owner.visible_items.is_some())
        );
        assert_eq!(gear.take_change(), None, "the first states told the hands");
        assert!(gear.draw_to_attack(DRAW_NS));
        let draw = gear.take_change().expect("the client is told");
        let owner = draw.paperdoll.owner.as_ref().expect("owner");
        assert_eq!(
            (
                owner.main_hand_ammo_1,
                owner.main_hand_ammo_2.map(|ammo| ammo.time_ns)
            ),
            (None, Some(DRAW_NS)),
            "the stamped option alone"
        );
        assert_eq!(
            (
                owner.visible_items.as_ref(),
                owner.loadouts.as_ref(),
                owner.is_local_player
            ),
            (None, None, None)
        );
        let public = draw.paperdoll.public.as_ref().expect("public");
        assert!(public.sheathed.is_some() && public.attached.is_some());
        assert_eq!(
            (
                public.active,
                public.visible_slots.as_ref(),
                public.visuals.as_ref()
            ),
            (None, None, None),
            "the selected option did not change; no slot or look list"
        );
        assert_eq!(draw.bag, ContainerState::default(), "no bag");
        assert_eq!(gear.take_change(), None, "once");
        // A change of the items sends its changed children at a new version.
        let version = gear.shown_version();
        assert!(gear.remove(SWORD, DRAW_NS, ItemReason::GmGive));
        let whole = gear.take_change().expect("change");
        assert!(
            whole
                .paperdoll
                .owner
                .is_some_and(|owner| owner.visible_items.is_some())
        );
        assert!(gear.shown_version() > version);
    }

    /// The bag record that `change` sets in bag slot `bag_slot`.
    fn bag_record(change: &PlayerGear, bag_slot: u32) -> Option<nw_messages::ItemRecord> {
        changes(change.bag.items.as_ref())
            .into_iter()
            .find_map(|(index, record)| (index == bag_slot).then_some(record))
    }

    #[test]
    fn a_worn_item_taken_off_goes_to_the_bag_marked_unequipped() {
        // Retail newchar 2026-09-18 at 1792696532378: the chest put on from bag slot 5 sent
        // the chest it replaced back in bag slot 5, sync reason 5 ("Item Unequipped"), its
        // container slot 5. The live client did not show the great axe that the life staff
        // replaced while its record carried reason 6 ("Container Transfer").
        const SALVAGED_SLOT: u32 = 1;
        let kits = kits();
        let mut gear = starter_gear().expect("gear");
        let staff = kits.item(STAFF).expect("staff");
        let potion = kits.item(POTION).expect("potion");
        assert!(gear.add(staff, 1, ItemReason::GmGive));
        assert!(gear.add(potion, 1, ItemReason::GmGive));
        let _ = gear.first_states();
        assert_eq!(
            gear.equip(
                FIRST_BAG_SLOT,
                slot::MAIN_HAND_OPTION_1,
                1,
                instance(STAFF),
                none_disabled
            ),
            Ok(STAFF.to_owned())
        );
        let change = gear.take_change().expect("change");
        let sword = bag_record(&change, FIRST_BAG_SLOT).expect("the sword's record");
        assert_eq!(
            (
                sword.item_index,
                sword.sync_reason,
                sword.container_slot.map(u32::from)
            ),
            (
                kits.item(SWORD).expect("sword").item_index,
                SYNC_UNEQUIPPED,
                Some(FIRST_BAG_SLOT)
            ),
            "the sword went into the slot the staff left"
        );
        assert_eq!(gear.bag_count(SWORD), 1, "no item is lost");
        // A slot a salvage emptied is the first free one: an unequip to any slot goes there.
        assert!(gear.take_from_slot_as(
            SALVAGED_SLOT,
            (1, nw_messages::items::SYNC_SALVAGED),
            ItemReason::GmGive
        ));
        let _ = gear.take_change();
        assert_eq!(
            gear.unequip(slot::MAIN_HAND_OPTION_1, ANY_BAG_SLOT),
            Ok(SALVAGED_SLOT)
        );
        let change = gear.take_change().expect("change");
        let staff_record = bag_record(&change, SALVAGED_SLOT).expect("the staff's record");
        assert_eq!(
            (
                staff_record.item_index,
                staff_record.sync_reason,
                staff_record.container_slot.map(u32::from)
            ),
            (staff.item_index, SYNC_UNEQUIPPED, Some(SALVAGED_SLOT))
        );
        assert_eq!((gear.bag_count(STAFF), gear.bag_count(SWORD)), (1, 1));
    }

    /// Retail (8 slot swaps in 5 ledgers): a swap of the two weapon options sends both items
    /// at their new slots and clears the ammo of both options (no shots, time 0).
    #[test]
    fn a_weapon_option_swap_clears_the_ammo_of_both_options() {
        const SECOND_OPTION: u32 = slot::MAIN_HAND_OPTION_1 + 1;
        const DRAWN_NS: u64 = 5;
        const CLEARED: Option<LoadedAmmo> = Some(LoadedAmmo {
            count: 0,
            time_ns: 0,
        });
        let mut gear = gear_with_staff();
        assert!(gear.draw(0, 0, DRAWN_NS));
        assert!(gear.put_away(DRAWN_NS));
        assert!(gear.take_change().is_some());
        assert_ne!(gear.hands().ammo, [CLEARED; AMMO_OPTIONS], "stamped before");
        gear.swap(
            slot::MAIN_HAND_OPTION_1,
            SECOND_OPTION,
            instance(SWORD),
            instance(STAFF),
        )
        .expect("swapped");
        let change = gear.take_change().expect("the client is told");
        let owner = change.paperdoll.owner.as_ref().expect("owner");
        assert_eq!(
            (owner.main_hand_ammo_1, owner.main_hand_ammo_2),
            (CLEARED, CLEARED)
        );
        assert_eq!(gear.worn_item(slot::MAIN_HAND_OPTION_1), Some(STAFF));
        assert_eq!(gear.worn_item(SECOND_OPTION), Some(SWORD));
    }

    #[test]
    fn weapons_swap_slots_and_the_picked_one_is_in_the_hand() {
        const SECOND_OPTION: u32 = slot::MAIN_HAND_OPTION_1 + 1;
        const EMPTY: [u8; RAW_ID_LEN] = [0; RAW_ID_LEN];
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        assert_eq!(
            gear.swap(slot::MAIN_HAND_OPTION_1, SECOND_OPTION, EMPTY, EMPTY),
            Err(EquipRefusal::NotWorn),
            "the ids must match the worn items"
        );
        assert_eq!(
            gear.swap(
                slot::CHEST,
                SECOND_OPTION,
                instance("MysticArchetypeChest"),
                EMPTY
            ),
            Err(EquipRefusal::WrongSlot)
        );
        assert_eq!(
            gear.swap(
                slot::MAIN_HAND_OPTION_1,
                SECOND_OPTION,
                instance(SWORD),
                EMPTY
            ),
            Ok(())
        );
        assert!(gear.take_change().is_some());
        assert_eq!(gear.main_weapon(), Some((SWORD, 75)), "the only weapon");
        gear.draw(0, 0, 0);
        assert_eq!(
            gear.main_weapon(),
            Some((SWORD, 75)),
            "an empty pick keeps one"
        );
        gear.draw(1, 0, 0);
        assert_eq!(gear.main_weapon(), Some((SWORD, 75)));
        assert_eq!(
            gear.unequip(slot::MAIN_HAND_OPTION_1, ANY_BAG_SLOT),
            Err(EquipRefusal::NotWorn)
        );
        // The starter bag is empty: the first free slot.
        assert_eq!(
            gear.unequip(SECOND_OPTION, ANY_BAG_SLOT),
            Ok(FIRST_BAG_SLOT)
        );
        assert_eq!(gear.main_weapon(), None);
        assert_eq!(
            gear.bag[0].as_ref().map(|stack| stack.item_id.as_str()),
            Some(SWORD)
        );
    }

    #[test]
    fn an_item_of_a_disabled_class_stays_in_the_bag() {
        let kits = kits();
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");
        assert!(gear.add(kits.item(STAFF).expect("staff"), 1, ItemReason::GmGive));
        let staff = |item_id: &str| item_id == STAFF;
        assert_eq!(
            gear.equip(0, slot::MAIN_HAND_OPTION_1, 1, instance(STAFF), staff),
            Err(EquipRefusal::Disabled)
        );
        assert_eq!(gear.bag_count(STAFF), 1, "it stays in the bag");
        assert_ne!(gear.worn_item(slot::MAIN_HAND_OPTION_1), Some(STAFF));
        assert_eq!(
            gear.equip(
                0,
                slot::MAIN_HAND_OPTION_1,
                1,
                instance(STAFF),
                none_disabled
            ),
            Ok(STAFF.to_owned()),
            "another item class equips"
        );
    }

    #[test]
    fn equipping_a_bind_on_equip_item_binds_it_and_persists_bound_state() {
        const RAPIER: &str = "1hRapier_EnchantedSabreT2_V2";
        const STORAGE_RAPIER: &str = "1hRapier_StorageBoeT2";
        let boe_row = |id: &str| ItemRow {
            bind_on_pickup: false,
            bind_on_equip: true,
            ..gear_row(id, "Weapon+EquippableMainHand+Rapier+Melee")
        };
        let kits = kits_with_rows([boe_row(RAPIER), boe_row(STORAGE_RAPIER)]);
        let mut gear = Gear::starter(&kits, CHARACTER, Some(BACKSTORY)).expect("gear");

        // Bag equip binds BoE item and keeps it bound after unequip.
        assert!(gear.add(kits.item(RAPIER).expect("rapier"), 1, ItemReason::GmGive));
        let bag_inst = gear.bag[0].as_ref().expect("in bag").item.instance;
        assert!(
            !gear.bag[0].as_ref().expect("in bag").item.bound,
            "BoE item starts unbound in bag"
        );
        assert_eq!(
            gear.equip(0, slot::MAIN_HAND_OPTION_1, 1, bag_inst, none_disabled),
            Ok(RAPIER.to_owned())
        );
        let worn_rapier = gear
            .worn
            .iter()
            .find_map(|(s, stack)| (*s == slot::MAIN_HAND_OPTION_1).then_some(stack.as_ref()?))
            .expect("worn rapier");
        assert!(worn_rapier.item.bound, "equipping BoE item binds it");
        assert_eq!(worn_rapier.state().bound, Some(true));
        // bag slot 0 holds the starter weapon the rapier replaced
        let into = gear
            .unequip(slot::MAIN_HAND_OPTION_1, FIRST_BAG_SLOT)
            .expect("unequipped");
        let returned = &gear.bag[usize::try_from(into).expect("bag index")];
        assert_eq!(
            returned.as_ref().map(|stack| stack.item_id.as_str()),
            Some(RAPIER)
        );
        assert!(
            returned.as_ref().expect("returned to bag").item.bound,
            "unequipping keeps BoE item bound"
        );

        // Storage equip also binds BoE item.
        gear.open_storage([1; RAW_ID_LEN], true);
        let storage_kit = kits.item(STORAGE_RAPIER).expect("storage rapier");
        assert!(gear.add(storage_kit, 1, ItemReason::GmGive));
        let st_inst = gear
            .bag
            .iter()
            .flatten()
            .find(|s| s.item_id == STORAGE_RAPIER)
            .expect("in bag")
            .item
            .instance;
        assert_eq!(gear.deposit(st_inst, 1), Ok(()));
        assert_eq!(
            gear.equip_from_storage(slot::MAIN_HAND_OPTION_1, st_inst, 1),
            Ok(STORAGE_RAPIER.to_owned())
        );
        let worn_storage = gear
            .worn
            .iter()
            .find_map(|(s, stack)| (*s == slot::MAIN_HAND_OPTION_1).then_some(stack.as_ref()?))
            .expect("worn storage rapier");
        assert!(
            worn_storage.item.bound,
            "equipping BoE item from storage binds it"
        );
    }
}
