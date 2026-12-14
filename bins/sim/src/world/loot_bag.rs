// SPDX-License-Identifier: AGPL-3.0-or-later
//! The loot bags of killed mobs (loot note 2026-09-18, retail kill at ledger
//! `newchar-retail-2026-09-18` 1792696951908, and 7,827 bags of 695 retail ledgers).
//!
//! Retail rolls the loot of every kill of a mob type with a loot table and drops a bag at the
//! corpse (a spawn group of its own: three delayed events, the card of asset `9844f2de...` sub 2
//! whose `GdeRef` is the bag id, the position). When the roll gave the killer items, the killer's
//! loot tracker (982) lists the bag; the client asks for its items (387) and gets them in its
//! global storage (2938); its interaction of kind 28 with the bag takes them (3743 named
//! `@inv_DroppedItems`, the items into the bag, the tracker's entry looted, the storage empty)
//! and the bag fades 1.25 s later and goes. A bag nobody may loot (an empty roll; 5,171 of the
//! 7,827 bags lived 6.0 to 6.5 s) starts its fade 4,967 ms after it spawned and goes 1.25 s
//! later. Only the killer rolls: how retail shares a group's loot is Unknown. The 7,827 bags are
//! the scans of 695 ledgers (`local-data/scratch-work/loot/bagtime`).
//!
//! **A free-for-all drop** ([`BagForm::Cursed`]): a player that dies with the free-for-all flag
//! on drops a share of its cursed items at its body ([`super::faction`]). Observed (retail
//! `FFA_KillPlayerAndLoot`, kill at 183.924 s; the same form in `FFA_KillNamedThenDie` 326.666 s
//! and 629.012 s and `FFA_BallLightningDeath` 108.698 s): a spawn group of the card of asset
//! [`CURSED_DROP_ASSET`] (its `GdeRef` the bag id), the position, the dead player's ownership
//! (its character, company and faction), a loot glow, two delayed events (its life, 180 s, and
//! its fade) and its own container of the dropped stacks (sync reason [`SYNC_FFA_DROPPED`], flags
//! 1, container slot and counter its index, list version 4). No loot tracker lists it (the
//! killer's tracker named only its own roll's bag, 183.940 s) and no 3743 answers the client's
//! interaction of kind 28 with it (189.655 s); the killer took it 5.7 s after the kill with
//! 2939 naming the bag (189.66 s): the items went into its bag (sync reason 6), and in the next
//! bundle (189.739 s) the container was emptied (an empty record of sync reason 6 per stack,
//! version 5, `was_emptied`), the interact went off, the glow went off and the fade ran its
//! 1.25 s (completed 190.990 s); the bag went 20 ms later. Inferred: any player may take it (the
//! ownership's permission rule is 1 as on 4 of 4 drops, no tracker entry gives a looter rights,
//! and the killer that took it is not the owner). Unknown: the end of a bag nobody takes (no
//! retail drop was seen to its end: each left the view when its viewer respawned); it lies as
//! long as a loot bag with an owner ([`LOOT_RIGHTS_MS`]) and fades as one.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::gear::StorageSummary;
use bevy_ecs::entity::Entity;
use nw_bus::ItemState;
use nw_bus::{CarriedLoot, CarriedLootRange, LootLimitCount, Point, StoredPoint};
use nw_content::loot::{LootContext, LootRoll};
use nw_content::loot_limits::{LimitCount, LootLimitCounts, LootLimitRules};
use nw_content::perks::{chance_hit, rarity};
use nw_content::resets::{ResetClock, ResetCycle};
use nw_content::starter::KitItem;
use nw_content::starter::StarterKits;
use nw_messages::buildables::GuildCrest;
use nw_messages::gde::{AssetId, CURSED_DROP_ASSET, LOOT_BAG_ASSET};
use nw_messages::items::{ITEM_BOUND, SYNC_FFA_DROPPED, SYNC_MOVED, SYNC_OWNED};
use nw_messages::keyed_list::{KeyedList, MapChange};
use nw_messages::loot::{
    GLOBAL_STORAGE_COMPONENT, GlobalStorageState, LOOT_CREATURE, LOOT_DROPPED, LOOT_POI,
    LOOT_ROLLED, LOOT_TAKEN, LOOT_TRACKER_COMPONENT, LootLimitEntry, LootTrackerState, TrackedLoot,
};
use nw_messages::position::{PositionInTheWorldReplicatedState, WorldPosition};
use nw_messages::wire::RAW_ID_LEN;
use nw_messages::{
    BundleGroup, BundleMember, DelayedEventState, FullList, GdeMetadataReplicatedState,
    InteractState, InteractionRequest, ItemRecord, MemberState, OwnershipState,
};
use nw_sim_core::Position;
use uuid::Uuid;

use super::crafting::{NO_GUILD_ID, NO_PERMISSION_OPTIONS, NO_RAID};
use super::gathering::{GATHER_ACCEPTED, GATHER_BUSY};
use super::gear::{BagEntry, ItemReason, MovedStack, unix_ns};
use super::item_calls::moved_stacks;
use super::slots::Slot;
use super::statics::{bag_glow, bag_taken, filled_bag, interactor_target};
use super::{Body, Player, SimWorld, gather_answer, send_now};
use crate::objectives::ObjectiveRun;

/// First slot key of a loot bag: its serial is added. Keys are never sent; they stay above every
/// player and mob number and below the gather nodes.
pub(super) const BAG_ENTITY_BASE: u64 = 1 << 38;
/// A chance that always hits: a mob type without a `LootDropChance` rolls at every kill.
const SURE_CHANCE: f64 = 1.0;
/// Names the bag ids this server makes.
const BAG_ID_NAMESPACE: u64 = 0x6c6f_6f74_6261_6773;

/// The components of a bag's group: its card, position, three delayed events and interact
/// state (retail spawn: c2, c3, c4, c0, c1; c5 at the take).
const CARD_COMPONENT: u64 = 0;
const POSITION_COMPONENT: u64 = 1;
const LIFE_EVENT_COMPONENT: u64 = 2;
const FADE_EVENT_COMPONENT: u64 = 3;
const SPARE_EVENT_COMPONENT: u64 = 4;
const INTERACT_COMPONENT: u64 = 5;
/// `totalDelayDuration` values, seconds (retail binary16 `59a0` and `3d00`): the life event's
/// 180 s and the fade's 1.25 s.
const LIFE_DELAY: f32 = 180.0;
const FADE_DELAY: f32 = 1.25;
const NO_DELAY: f32 = 0.0;
/// The fade's 1.25 s (retail: the fade completed 1,248 and 1,249 ms after it started).
const FADE_MS: u64 = 1_250;
/// When a bag nobody may loot starts to fade: retail 4,950 to 5,000 ms after its spawn for 4,640
/// of 5,908 such bags seen fading, most often 4,966 and 4,967.
const UNCLAIMED_FADE_AFTER_MS: u64 = 4_967;
/// The name the accept of a bag's take carries (retail 3743 at the kill's take).
const DROPPED_ITEMS_NAME: &[u8] = b"@inv_DroppedItems";
/// The name of a refusal (retail sends a name only with an accept).
const NO_NAME: &[u8] = &[];
/// When the second group of a take goes (retail: 66 ms after the first).
const TAKE_SETTLE_MS: u64 = 66;
/// The interactors a taken bag counts while its loot window opens (retail 1, then 0).
const ONE_INTERACTOR: u32 = 1;
const NO_INTERACTOR: u32 = 0;
/// How long the killer's loot rights last: `m_resetTime` less `m_lootedTime` at the kill (retail
/// 300 s in 781 of 782 tracked bags).
pub(super) const LOOT_RIGHTS_MS: u64 = 300_000;
/// How long a looted bag stays in the tracker: retail `m_resetTime` 2.9 to 3.0 s after the take's
/// bundle in 437 of 647 looted bags, the entry gone right after it (Inferred: 3 s from the
/// take).
pub(super) const LOOTED_KEEP_MS: u64 = 3_000;
/// The byte after `m_interactTag`: retail 0 for every bag whose items have no perks and no
/// `ForceRarity` (230 of 234 one-item bags); for gear it follows the perk count (1-2 perks 1,
/// 3 perks 2, 4 perks 3, 5 perks 4: the item rarity, [`nw_content::perks::rarity`]). A bag of
/// rolled items carries the highest rarity of them (Inferred for bags of several items).
const NO_PERK_RARITY: u8 = 0;
/// `m_interactTag` of every retail creature bag.
const NO_INTERACT_TAG: u32 = 0;
/// The counter of a stored item (retail 0).
const STORED_COUNTER: u32 = 0;
/// How far a re-added entry's renewed daily reset may lie from its kept one, ns: the two differ
/// by the sub-second parts of the looted times only (Observed: 12 of 12 retail re-adds of
/// capped entries, 0.02 to 0.61 s).
const SAME_RESET_NS: u64 = 1_000_000_000;
/// How the tutorial chest's tracker entry follows its opener: 80 m, the `m_aoiRadius` of
/// `master_lootcontainer`, and no daily reset (its lock is 3,600 s). Observed (retail newchar
/// 2026-09-18): the chest's entry (type 0, 216.86 s) left the list at 282.33 s with its reset an
/// hour away, the player 78.8 m from it at 280.33 s and 89.7 m at 281.33 s. The chest's slice
/// `ftue_v2_lootcontainer_ancient_t1_small` wraps the loot container
/// `LootContainer_Ancient_T1_Large` (variant `Ancient_T1_S_FTUE_V2`) and holds an
/// `m_aoiRadius` of 0 of its own; the chest is in no world file (it spawns with the level), so
/// its radius is Inferred to be the loot container master's, which the removal matches.
const TUTORIAL_CHEST_RANGE: EntryRange = EntryRange {
    radius_m: 80.0,
    daily_reset: false,
};

/// The components of a free-for-all drop's group that a loot bag's do not name (Observed, see the
/// module doc; retail spawn order c6, c8, c0, c1, c5, c2, c7): its ownership, and its delayed
/// events of life (180 s) and fade. Its container (c2), interact (c3) and loot glow (c6) are the
/// beach bag's ([`super::statics::filled_bag`]).
const CURSED_OWNERSHIP_COMPONENT: u64 = 5;
const CURSED_LIFE_EVENT_COMPONENT: u64 = 7;
const CURSED_FADE_EVENT_COMPONENT: u64 = 8;
/// The loot glow of a free-for-all drop: `m_rarityLevel` 4 (Observed on 4 of 4 drops, of cursed
/// doubloons alone or with cursed resources; why 4 is Unknown).
const CURSED_GLOW: &[u8] = &[0x01, 0x01, 0x00, 0x00, 0x00, 0x04];
/// The list versions of a free-for-all drop's container as it lies (Observed on 4 of 4 drops)
/// and after its take (Observed: `FFA_KillPlayerAndLoot` 189.739 s).
const CURSED_FILLED_VERSION: u64 = 4;
const CURSED_EMPTIED_VERSION: u64 = 5;
/// The flags of each stack of a free-for-all drop (Observed: 1 on 5 of 5 stacks of 4 drops).
const CURSED_ITEM_FLAGS: u8 = ITEM_BOUND;
/// The ownership values of a free-for-all drop that do not name its owner (Observed on 4 of 4
/// drops): permission rule 1, no structure name and raid, the owner's PvP flag on and its
/// free-for-all flag off (also where the death had taken the dead player's PvP flag off,
/// `FFA_KillNamedThenDie`).
const CURSED_PERMISSION_RULE: u8 = 1;
const CURSED_OWNER_PVP: bool = true;
const CURSED_OWNER_FFA: bool = false;

/// Where a bag is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// It lies at the corpse.
    Lying,
    /// Its owner took the items: the loot window opens and the fade starts.
    Taken,
    /// The take settled.
    Settled,
    /// It fades without a take.
    Fading,
    /// It faded: it goes at the next tick.
    Faded,
}

/// One bag.
#[derive(Debug, Clone, PartialEq)]
struct LootBag {
    id: [u8; RAW_ID_LEN],
    position: Position,
    /// The player whose loot it holds; `None` when nobody may loot it, and for a free-for-all
    /// drop, which any player may take.
    owner: Option<u64>,
    form: BagForm,
    items: Vec<(String, u32)>,
    /// The own values of each entry of `items` (one item each: its rolls, or a dropped stack's
    /// values); `None`: an item of its data values.
    values: Vec<Option<ItemState>>,
    spawned_ms: u64,
    stage: Stage,
    /// When the current stage started.
    stage_ms: u64,
    /// When its fade ends, once it started.
    faded_at_ms: Option<u64>,
    /// Counts its stage changes, so each viewer gets each one once.
    version: u32,
}

/// What a bag shows and who takes it.
#[derive(Debug, Clone, PartialEq)]
enum BagForm {
    /// A kill's loot or a player's dropped items: its owner's loot tracker lists it and its items
    /// show in the owner's global storage.
    Loot,
    /// The cursed items a free-for-all death dropped (module doc).
    Cursed(Box<CursedDrop>),
}

/// What a free-for-all drop shows beyond a loot bag.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct CursedDrop {
    /// The dead player's ownership.
    pub(super) ownership: OwnershipState,
    /// The records of its container as it lies.
    pub(super) records: Vec<ItemRecord>,
}

/// Who asks to take a bag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TakeBy {
    /// Its owner, by its loot tracker: a loot bag.
    Owner(u64),
    /// Any player: a free-for-all drop.
    AnyPlayer,
}

/// The delayed event member of `component` with `total_delay` s, completed as `completed` says.
const fn event_member(component: u64, total_delay: f32, completed: Option<bool>) -> BundleMember {
    BundleMember {
        component,
        state: MemberState::DelayedEvent(DelayedEventState {
            total_delay_s: Some(total_delay),
            completed,
        }),
    }
}

impl LootBag {
    /// Whether `by` may take bag `id` now: it lies, and it is the owner's loot bag or a
    /// free-for-all drop that any player takes.
    fn open_to(&self, id: &[u8; RAW_ID_LEN], by: TakeBy) -> bool {
        self.id == *id
            && self.stage == Stage::Lying
            && match (&self.form, by) {
                (BagForm::Loot, TakeBy::Owner(player)) => self.owner == Some(player),
                (BagForm::Cursed(_), TakeBy::AnyPlayer) => true,
                (BagForm::Loot, TakeBy::AnyPlayer) | (BagForm::Cursed(_), TakeBy::Owner(_)) => {
                    false
                }
            }
    }

    /// How long it lies untaken before it fades.
    const fn lies_ms(&self) -> u64 {
        match (&self.form, self.owner) {
            (BagForm::Loot, None) => UNCLAIMED_FADE_AFTER_MS,
            (BagForm::Loot, Some(_)) | (BagForm::Cursed(_), _) => LOOT_RIGHTS_MS,
        }
    }

    /// The component of its fade event.
    const fn fade_component(&self) -> u64 {
        match self.form {
            BagForm::Loot => FADE_EVENT_COMPONENT,
            BagForm::Cursed(_) => CURSED_FADE_EVENT_COMPONENT,
        }
    }

    /// Its card (of asset `asset`) and position members.
    fn place_members(&self, asset: AssetId) -> [BundleMember; 2] {
        [
            BundleMember {
                component: CARD_COMPONENT,
                state: MemberState::GdeMetadata(GdeMetadataReplicatedState {
                    asset: Some(asset),
                    gde_ref: Some(self.id),
                }),
            },
            BundleMember {
                component: POSITION_COMPONENT,
                state: MemberState::Position(PositionInTheWorldReplicatedState {
                    position: WorldPosition::from_metres(
                        self.position.x,
                        self.position.y,
                        self.position.z,
                    ),
                    ..PositionInTheWorldReplicatedState::default()
                }),
            },
        ]
    }

    fn enter(&mut self, stage: Stage, now_ms: u64) {
        self.stage = stage;
        self.stage_ms = now_ms;
        self.version += 1;
        if matches!(stage, Stage::Taken | Stage::Fading) {
            self.faded_at_ms = Some(now_ms.saturating_add(FADE_MS));
        }
    }

    /// Its spawn members (retail order).
    fn spawn_members(&self) -> Vec<BundleMember> {
        match &self.form {
            BagForm::Loot => {
                let [card, position] = self.place_members(LOOT_BAG_ASSET);
                vec![
                    event_member(LIFE_EVENT_COMPONENT, LIFE_DELAY, Some(false)),
                    event_member(FADE_EVENT_COMPONENT, NO_DELAY, Some(false)),
                    event_member(SPARE_EVENT_COMPONENT, NO_DELAY, Some(false)),
                    card,
                    position,
                ]
            }
            BagForm::Cursed(drop) => {
                let [card, position] = self.place_members(CURSED_DROP_ASSET);
                vec![
                    bag_glow(CURSED_GLOW),
                    event_member(CURSED_FADE_EVENT_COMPONENT, NO_DELAY, Some(false)),
                    card,
                    position,
                    BundleMember {
                        component: CURSED_OWNERSHIP_COMPONENT,
                        state: MemberState::Ownership(drop.ownership.clone()),
                    },
                    filled_bag(drop.records.clone(), CURSED_FILLED_VERSION),
                    event_member(CURSED_LIFE_EVENT_COMPONENT, LIFE_DELAY, Some(false)),
                ]
            }
        }
    }

    /// The members of its current stage (retail bodies of the take and of the fades).
    fn stage_members(&self) -> Vec<BundleMember> {
        let interactors = |count| BundleMember {
            component: INTERACT_COMPONENT,
            state: MemberState::Interact(InteractState {
                enabled: None,
                has_interactors: Some(count),
            }),
        };
        let fade = self.fade_component();
        match (self.stage, &self.form) {
            (Stage::Lying, _) | (Stage::Settled, BagForm::Cursed(_)) => Vec::new(),
            (Stage::Taken, BagForm::Loot) => vec![
                event_member(LIFE_EVENT_COMPONENT, NO_DELAY, None),
                event_member(fade, FADE_DELAY, None),
                interactors(ONE_INTERACTOR),
            ],
            (Stage::Taken, BagForm::Cursed(drop)) => {
                bag_taken(drop.records.len(), CURSED_EMPTIED_VERSION)
                    .into_iter()
                    .chain([event_member(fade, FADE_DELAY, None)])
                    .collect()
            }
            (Stage::Settled, BagForm::Loot) => vec![
                event_member(LIFE_EVENT_COMPONENT, LIFE_DELAY, None),
                interactors(NO_INTERACTOR),
            ],
            (Stage::Fading, _) => vec![event_member(fade, FADE_DELAY, None)],
            (Stage::Faded, _) => vec![event_member(fade, NO_DELAY, Some(true))],
        }
    }
}

/// The loot bags of one sim.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct LootBags {
    bags: BTreeMap<u64, LootBag>,
    next: u64,
}

/// A bag its owner may take: its id and items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Takeable {
    pub(super) id: [u8; RAW_ID_LEN],
    pub(super) items: Vec<(String, u32)>,
    /// The own values of each entry of `items`.
    pub(super) values: Vec<Option<ItemState>>,
}

/// One item stack taken from a bag: (item id, count) and its own values, when it has them.
pub(super) type TakenItem = ((String, u32), Option<ItemState>);

impl LootBags {
    /// Drops a bag of `items` for `owner` at `position` at `now_ms`, with the own `values` of
    /// each entry (`None`: the item's data values; a missing entry is `None`); a bag without
    /// items is nobody's. `sim` names the sim, so its bag ids differ from other sims'. Returns
    /// its id.
    pub(super) fn drop_bag(
        &mut self,
        sim: Uuid,
        position: Position,
        owner: u64,
        items: Vec<(String, u32)>,
        values: Vec<Option<ItemState>>,
        now_ms: u64,
    ) -> [u8; RAW_ID_LEN] {
        let owner = (!items.is_empty()).then_some(owner);
        self.insert(sim, position, owner, (items, values), BagForm::Loot, now_ms)
    }

    /// Drops the free-for-all drop `drop` of `items` with their own `values` (as
    /// [`Self::drop_bag`]) at `position` at `now_ms`, for any player to take; its id is
    /// [`Self::next_id`] of `sim`.
    pub(super) fn drop_cursed(
        &mut self,
        sim: Uuid,
        position: Position,
        (items, values): (Vec<(String, u32)>, Vec<Option<ItemState>>),
        drop: CursedDrop,
        now_ms: u64,
    ) -> [u8; RAW_ID_LEN] {
        let form = BagForm::Cursed(Box::new(drop));
        self.insert(sim, position, None, (items, values), form, now_ms)
    }

    /// The id that the next bag dropped on sim `sim` gets.
    pub(super) fn next_id(&self, sim: Uuid) -> [u8; RAW_ID_LEN] {
        // A dynamic spawn: retail gives dynamic entities an even first id byte (GDE id note).
        nw_messages::as_dynamic_raw_id(*Uuid::new_v5(&sim, &self.next.to_be_bytes()).as_bytes())
    }

    /// Drops a bag of form `form` with `items` and their own `values` for `owner` at
    /// `position` at `now_ms` ([`Self::drop_bag`]); its id.
    fn insert(
        &mut self,
        sim: Uuid,
        position: Position,
        owner: Option<u64>,
        (items, mut values): (Vec<(String, u32)>, Vec<Option<ItemState>>),
        form: BagForm,
        now_ms: u64,
    ) -> [u8; RAW_ID_LEN] {
        values.resize(items.len(), None);
        let id = self.next_id(sim);
        let serial = self.next;
        self.next += 1;
        self.bags.insert(
            BAG_ENTITY_BASE + serial,
            LootBag {
                id,
                position,
                owner,
                form,
                items,
                values,
                spawned_ms: now_ms,
                stage: Stage::Lying,
                stage_ms: now_ms,
                faded_at_ms: None,
                version: 0,
            },
        );
        id
    }

    /// The items of every bag that `player` may loot, bag by bag.
    #[cfg(test)]
    pub(super) fn items_for(&self, player: u64) -> Vec<Vec<(String, u32)>> {
        self.bags
            .values()
            .filter(|bag| bag.owner == Some(player))
            .map(|bag| bag.items.clone())
            .collect()
    }

    /// The bag `id` that `player` may take now; `None` for another bag.
    pub(super) fn takeable(&self, id: &[u8; RAW_ID_LEN], player: u64) -> Option<Takeable> {
        self.takeable_by(id, TakeBy::Owner(player))
    }

    /// The free-for-all drop `id` while any player may take it; `None` for another bag.
    pub(super) fn cursed_takeable(&self, id: &[u8; RAW_ID_LEN]) -> Option<Takeable> {
        self.takeable_by(id, TakeBy::AnyPlayer)
    }

    /// Whether bag `id` is a free-for-all drop.
    pub(super) fn is_cursed(&self, id: &[u8; RAW_ID_LEN]) -> bool {
        self.bags
            .values()
            .any(|bag| bag.id == *id && matches!(bag.form, BagForm::Cursed(_)))
    }

    /// The bag `id` that `by` may take now.
    fn takeable_by(&self, id: &[u8; RAW_ID_LEN], by: TakeBy) -> Option<Takeable> {
        self.bags
            .values()
            .find(|bag| bag.open_to(id, by))
            .map(|bag| Takeable {
                id: bag.id,
                items: bag.items.clone(),
                values: bag.values.clone(),
            })
    }

    /// Player `player` takes bag `id` at `now_ms`: it starts to fade. Returns its items with
    /// their own values, or `None` when it may not.
    pub(super) fn take(
        &mut self,
        id: &[u8; RAW_ID_LEN],
        player: u64,
        now_ms: u64,
    ) -> Option<Vec<TakenItem>> {
        self.take_by(id, TakeBy::Owner(player), now_ms)
    }

    /// A player takes the free-for-all drop `id` at `now_ms`: it starts to fade. Returns its
    /// items with their own values, or `None` when it is no such drop or no longer lies.
    pub(super) fn take_cursed(
        &mut self,
        id: &[u8; RAW_ID_LEN],
        now_ms: u64,
    ) -> Option<Vec<TakenItem>> {
        self.take_by(id, TakeBy::AnyPlayer, now_ms)
    }

    /// `by` takes bag `id` at `now_ms` ([`Self::take`]).
    fn take_by(
        &mut self,
        id: &[u8; RAW_ID_LEN],
        by: TakeBy,
        now_ms: u64,
    ) -> Option<Vec<TakenItem>> {
        let bag = self.bags.values_mut().find(|bag| bag.open_to(id, by))?;
        bag.enter(Stage::Taken, now_ms);
        let values = std::mem::take(&mut bag.values)
            .into_iter()
            .chain(std::iter::repeat(None));
        Some(
            std::mem::take(&mut bag.items)
                .into_iter()
                .zip(values)
                .collect(),
        )
    }

    /// Whether a bag of id `id` is here.
    pub(super) fn holds_bag(&self, id: &[u8; RAW_ID_LEN]) -> bool {
        self.bags.values().any(|bag| bag.id == *id)
    }

    /// Whether bag `id` lies with items still in it.
    pub(super) fn lying(&self, id: &[u8; RAW_ID_LEN]) -> bool {
        self.bags
            .values()
            .any(|bag| bag.id == *id && bag.stage == Stage::Lying && !bag.items.is_empty())
    }

    /// Player `player` takes `quantity` (0 or more than it: all) of item `index` of bag `id` at
    /// `now_ms`: the item id and the quantity taken, with the item's own values; the bag starts
    /// to fade when nothing is left in it. `None` when it may not.
    pub(super) fn take_part(
        &mut self,
        id: &[u8; RAW_ID_LEN],
        player: u64,
        index: usize,
        quantity: u32,
        now_ms: u64,
    ) -> Option<TakenItem> {
        let bag = self
            .bags
            .values_mut()
            .find(|bag| bag.open_to(id, TakeBy::Owner(player)))?;
        let values = bag.values.get(index).cloned().flatten();
        let (item_id, held) = bag.items.get_mut(index)?;
        let taken = if quantity == 0 || quantity >= *held {
            *held
        } else {
            quantity
        };
        *held -= taken;
        let item_id = item_id.clone();
        bag.values.resize(bag.items.len(), None);
        let kept: Vec<bool> = bag.items.iter().map(|(_, left)| *left > 0).collect();
        let mut keep = kept.iter();
        bag.values
            .retain(|_| keep.next().copied().unwrap_or_default());
        bag.items.retain(|(_, left)| *left > 0);
        if bag.items.is_empty() {
            bag.enter(Stage::Taken, now_ms);
        }
        Some(((item_id, taken), values))
    }

    /// The bags' stages move on at `now_ms`, and faded bags go.
    pub(super) fn tick(&mut self, now_ms: u64) {
        self.bags.retain(|_, bag| {
            let faded = bag.faded_at_ms.is_some_and(|at| now_ms >= at);
            match bag.stage {
                Stage::Lying => {
                    if now_ms.saturating_sub(bag.spawned_ms) >= bag.lies_ms() {
                        bag.enter(Stage::Fading, now_ms);
                    }
                }
                // A free-for-all drop's take sends no second group (Observed: retail
                // `FFA_KillPlayerAndLoot` sent nothing new between the take at 189.739 s and
                // the fade's end at 190.990 s).
                Stage::Taken
                    if matches!(bag.form, BagForm::Loot)
                        && now_ms.saturating_sub(bag.stage_ms) >= TAKE_SETTLE_MS =>
                {
                    bag.enter(Stage::Settled, now_ms);
                }
                Stage::Taken | Stage::Settled | Stage::Fading if faded => {
                    bag.enter(Stage::Faded, now_ms);
                }
                Stage::Faded => return now_ms <= bag.stage_ms,
                Stage::Taken | Stage::Settled | Stage::Fading => {}
            }
            true
        });
    }

    /// The bags, and those that hold some player's loot.
    #[cfg(test)]
    pub(super) fn counts(&self) -> (usize, usize) {
        let owned = self.bags.values().filter(|bag| bag.owner.is_some()).count();
        (self.bags.len(), owned)
    }

    /// The slot keys of the bags shown to a player at `position`: those within `radius_m` (the
    /// interest radius).
    pub(super) fn numbers_near(
        &self,
        position: Position,
        radius_m: f32,
    ) -> impl Iterator<Item = u64> + '_ {
        self.bags
            .iter()
            .filter(move |(_, bag)| bag.position.horizontal_distance(position) <= radius_m)
            .map(|(number, _)| *number)
    }

    /// The group of the bag of slot key `number` in `slot` for a player who got its version
    /// `sent`: its spawn members when the slot is new, its stage's after a change, else none.
    /// Updates `sent`.
    pub(super) fn group(
        &self,
        number: u64,
        slot: Slot,
        sent: &mut HashMap<u64, u32>,
    ) -> Option<BundleGroup> {
        let bag = self.bags.get(&number)?;
        let members = if slot.new {
            bag.spawn_members()
        } else if sent.get(&number) != Some(&bag.version) {
            bag.stage_members()
        } else {
            return None;
        };
        sent.insert(number, bag.version);
        Some(BundleGroup {
            interest: u64::from(slot.interest),
            members,
        })
    }
}

/// The bags of one player's loot tracker and the replicated lists that name them, and the
/// counts of its loot limits, which the same component sends as `m_lootLimitDataMap` (retail:
/// with the bag at a kill whose drop counted, and with the login state).
///
/// The entries go with the player through a handoff and a log out ([`Self::carried`]).
/// Observed (the 982 states of the login bundles of the 308 retail ledgers with one,
/// `local-data/scratch-work/quest-recheck/groupC/login_tracker.py`): the login state of
/// `arvaysa_empyrean_m1_first_time_4` listed a bag rolled 33.3 s before the login with its reset
/// 266.7 s after it, that of `learning_a_recipe` a bag of dropped items of 176.2 s before it, and
/// that of `drop_equipped_item` one of 60.4 s before it; and a looted object's lock holds while
/// its looter moves away and back (finding D9 below). Before: a join or a sim change began
/// with an empty tracker, so a gathered instanced object or an opened chest could be looted again.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct PlayerLoot {
    /// The entries of the replicated list.
    tracked: Vec<TrackedLoot>,
    /// The range of each looted instanced object of `tracked` and `away` that has one, by its
    /// id.
    ranges: HashMap<[u8; RAW_ID_LEN], EntryRange>,
    /// The looted instanced objects whose looter is beyond their range: off the replicated
    /// list, still locked ([`Self::opened`]).
    away: Vec<TrackedLoot>,
    limits: LootLimitCounts,
}

/// How a looted instanced object's tracker entry follows its looter.
///
/// Observed (finding D9 "tracker entries out of range", `tracker-range.tsv`: 2,669 early
/// removals and 560 re-adds of looted entries in 401 retail ledgers): the entry leaves the
/// replicated list when the looter is farther from it than its slice's `m_aoiRadius` and comes
/// back when the looter is within it again, at the same distance both ways (`master_lootcontainer`
/// 80 m: medians 79.3 m and 78.6 m; `master_quest_instanced` 100 m: 99.5 m and 98.5 m); the lock
/// stays while it is off the list. A re-added entry's `m_lootedTime` is the re-add (median 0.05 s
/// before its record) and it keeps its reset (545 of 560), except an entry that ends at the daily
/// reset: whole seconds after the re-add at that reset (finding D10, 12 of 12 such re-adds, the
/// reset's sub-second part that of the re-add's looted time). The other 3 re-adds were new loots
/// after the reset (`nightaven` 5303.19 s, 2,377 s later). Inferred: the distance is horizontal
/// (the AOI grid is a ground grid; the measures above are horizontal).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct EntryRange {
    /// The object's slice's `m_aoiRadius`, m.
    pub(super) radius_m: f32,
    /// Whether the entry ends at the world's daily reset (the lock was capped there, or an elite
    /// chest's).
    pub(super) daily_reset: bool,
}

impl EntryRange {
    /// Whether a looter at `at` is beyond the range of `entry`.
    fn beyond(self, entry: &TrackedLoot, at: Position) -> bool {
        let [x, y, z] = entry.position;
        Position { x, y, z }.horizontal_distance(at) > self.radius_m
    }
}

/// The reset of an entry re-added at Unix ns `looted_ns` that had reset `kept_ns`: under the
/// reset clock `daily` for an entry that ends at the daily reset, whole seconds after the re-add
/// at that same reset ([`EntryRange`]); else, or when the daily reset passed within the kept
/// reset's last second (Inferred: the entry keeps its end), `kept_ns`.
fn renewed_reset(kept_ns: u64, looted_ns: u64, daily: Option<ResetClock>) -> u64 {
    daily
        .map(|clock| clock.end_ns(ResetCycle::Daily, looted_ns))
        .filter(|renewed| renewed.abs_diff(kept_ns) < SAME_RESET_NS)
        .unwrap_or(kept_ns)
}

/// The last byte of a loot limit entry (retail 0 in all 1,406 entries).
const LIMIT_ENTRY_LAST: u8 = 0;

/// When a player's client gets its loot limit counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LimitsSent {
    /// After a count changed.
    Changed,
    /// With the spawn of a login or a level change, when it has counts.
    Spawn,
}

impl PlayerLoot {
    /// The loot of a player that arrives (a join or a handoff) with loot limit counts `counts`
    /// and the tracker entries `tracker` ([`Self::carried`]).
    pub(super) fn arriving(counts: &[LootLimitCount], tracker: &[CarriedLoot]) -> Self {
        let mut loot = Self {
            limits: LootLimitCounts::from_counts(counts.iter().map(|count| LimitCount {
                id: count.limit_id.clone(),
                count: count.count,
                counted_ns: count.counted_ns,
                ends_ns: count.ends_ns,
            })),
            ..Self::default()
        };
        for carried in tracker {
            let point = carried.position.point();
            let entry = TrackedLoot {
                bag: carried.bag,
                state: carried.state,
                kind: carried.kind,
                reset_ns: carried.reset_ns,
                looted_ns: carried.looted_ns,
                privileged: carried.privileged,
                position: [point.x, point.y, point.z],
                interact_tag: carried.interact_tag,
                rarity: carried.rarity,
            };
            if let Some(range) = carried.range {
                loot.ranges.insert(
                    carried.bag,
                    EntryRange {
                        radius_m: f32::from_bits(range.radius_bits),
                        daily_reset: range.daily_reset,
                    },
                );
            }
            if carried.away {
                loot.away.push(entry);
            } else {
                loot.tracked.push(entry);
            }
        }
        loot
    }

    /// Its tracker entries, listed and away, with their ranges, for a save or a handoff.
    pub(super) fn carried(&self) -> Vec<CarriedLoot> {
        let listed = self.tracked.iter().map(|entry| (entry, false));
        let away = self.away.iter().map(|entry| (entry, true));
        listed
            .chain(away)
            .map(|(entry, away)| {
                let [x, y, z] = entry.position;
                CarriedLoot {
                    bag: entry.bag,
                    state: entry.state,
                    kind: entry.kind,
                    reset_ns: entry.reset_ns,
                    looted_ns: entry.looted_ns,
                    privileged: entry.privileged,
                    position: StoredPoint::of(Point { x, y, z }),
                    interact_tag: entry.interact_tag,
                    rarity: entry.rarity,
                    away,
                    range: self.ranges.get(&entry.bag).map(|range| CarriedLootRange {
                        radius_bits: range.radius_m.to_bits(),
                        daily_reset: range.daily_reset,
                    }),
                }
            })
            .collect()
    }

    /// Its loot limit counts, for a save or a handoff.
    /// Its count on loot limit `id` at Unix nanosecond `now_ns` (0 once its reset passed).
    pub(super) fn limit_count(&self, id: &str, now_ns: u64) -> u64 {
        self.limits.count(id, now_ns)
    }

    pub(super) fn limit_counts(&self) -> Vec<LootLimitCount> {
        self.limits
            .counts()
            .into_iter()
            .map(|count| LootLimitCount {
                limit_id: count.id,
                count: count.count,
                counted_ns: count.counted_ns,
                ends_ns: count.ends_ns,
            })
            .collect()
    }

    /// The tracker member with version `version`.
    fn tracker(&self, version: u64) -> BundleMember {
        self.member(true, None, version)
    }

    /// The tracker member with version `version`: its bags when `loot`, and its loot limit
    /// counts under `rules` when given (both maps at the same version, retail at the kill).
    fn member(&self, loot: bool, rules: Option<&LootLimitRules>, version: u64) -> BundleMember {
        BundleMember {
            component: LOOT_TRACKER_COMPONENT,
            state: MemberState::LootTracker(LootTrackerState {
                loot: loot.then(|| FullList {
                    version: Some(version),
                    elements: self.tracked.clone(),
                }),
                limits: rules.map(|rules| FullList {
                    version: Some(version),
                    elements: self
                        .limits
                        .shown(rules)
                        .into_iter()
                        .map(|shown| LootLimitEntry {
                            key: shown.key,
                            first_ns: shown.first_ns,
                            ends_ns: shown.ends_ns,
                            // A count above the wire's u16 is Unknown (`nw_content::loot_limits`).
                            count: u16::try_from(shown.count).unwrap_or(u16::MAX),
                            last: LIMIT_ENTRY_LAST,
                        })
                        .collect(),
                }),
            }),
        }
    }

    /// The tracker member with the loot limit counts at version `version`, when `sent` calls
    /// for it: after a change, or at a spawn with counts or entries to show. A spawn's member
    /// also lists the entries the player came with, as the retail login states do
    /// ([`PlayerLoot`]).
    fn limits_member(
        &mut self,
        rules: &LootLimitRules,
        sent: LimitsSent,
        version: u64,
    ) -> Option<BundleMember> {
        let changed = self.limits.take_changed();
        let entries = sent == LimitsSent::Spawn && !self.tracked.is_empty();
        let due = match sent {
            LimitsSent::Changed => changed,
            LimitsSent::Spawn => entries || !self.limits.shown(rules).is_empty(),
        };
        due.then(|| self.member(entries, Some(rules), version))
    }

    /// The killer gets bag `bag`, rolled at server time `server_ms` for a mob spawned at
    /// `spawn` (retail `m_position`: the point of the mob's spawn record, Inferred). Its items have the rarity `rarity` ([`NO_PERK_RARITY`] for none). Returns the
    /// tracker member with version `version`, with the loot limit counts under `rules` when the
    /// roll changed them (retail at the kill).
    pub(super) fn track_rolled(
        &mut self,
        bag: [u8; RAW_ID_LEN],
        spawn: Position,
        server_ms: u64,
        rules: Option<&LootLimitRules>,
        rarity: u8,
        version: u64,
    ) -> BundleMember {
        self.track_kind(bag, LOOT_CREATURE, spawn, server_ms, rules, rarity, version)
    }

    /// The player dropped bag `bag` at `at` at server time `server_ms`: the tracker lists it as
    /// dropped items, with the loot rights of a kill (retail `item_actions`: type 5, reset 300 s
    /// after the drop). Returns the tracker member with version `version`.
    pub(super) fn track_dropped(
        &mut self,
        bag: [u8; RAW_ID_LEN],
        at: Position,
        server_ms: u64,
        version: u64,
    ) -> BundleMember {
        self.track_kind(
            bag,
            LOOT_DROPPED,
            at,
            server_ms,
            None,
            NO_PERK_RARITY,
            version,
        )
    }

    /// The player opened the tutorial chest `container` (no interact tag) at `at` at server time
    /// `server_ms`: the tracker lists it as looted point-of-interest loot until server time
    /// `reset_ms`, and the player may not open it again before (craft2 report and finding D8:
    /// retail state 2, type 0, not privileged in 842 of 842 chest entries). The entry follows the
    /// player by [`TUTORIAL_CHEST_RANGE`]. Returns the tracker member with version `version`.
    pub(super) fn track_opened(
        &mut self,
        container: [u8; RAW_ID_LEN],
        at: Position,
        server_ms: u64,
        reset_ms: u64,
        version: u64,
    ) -> BundleMember {
        self.track_instanced(
            container,
            LOOT_POI,
            NO_INTERACT_TAG,
            at,
            server_ms,
            reset_ms,
            Some(TUTORIAL_CHEST_RANGE),
            version,
        )
    }

    /// The player gathered instanced object `object` (loot type `kind`, interact tag `tag`) at
    /// `at` at server time `server_ms`: the tracker lists it as looted until server time
    /// `reset_ms`, and the player may not gather it again before ([`Self::opened`]); the entry
    /// follows the player by `range` when given ([`Self::due`]). Observed (finding D8 "per-player
    /// gather lock", 2,122 entries of retail gathers): state 2, the slice's loot type, never
    /// privileged, the variant's interact tag CRC (0 for none). Returns the tracker member with
    /// version `version`.
    #[allow(clippy::too_many_arguments, reason = "the fields of one tracker entry")]
    pub(super) fn track_instanced(
        &mut self,
        object: [u8; RAW_ID_LEN],
        kind: u32,
        tag: u32,
        at: Position,
        server_ms: u64,
        reset_ms: u64,
        range: Option<EntryRange>,
        version: u64,
    ) -> BundleMember {
        match range {
            Some(range) => self.ranges.insert(object, range),
            None => self.ranges.remove(&object),
        };
        self.track_looted(
            TrackedLoot {
                bag: object,
                state: LOOT_TAKEN,
                kind,
                reset_ns: unix_ns(reset_ms),
                looted_ns: unix_ns(server_ms),
                privileged: false,
                position: [at.x, at.y, at.z],
                interact_tag: tag,
                rarity: NO_PERK_RARITY,
            },
            version,
        )
    }

    /// Lists `entry` in place of any entry of the same bag, listed or away; the tracker member
    /// with version `version`.
    fn track_looted(&mut self, entry: TrackedLoot, version: u64) -> BundleMember {
        self.tracked.retain(|loot| loot.bag != entry.bag);
        self.away.retain(|loot| loot.bag != entry.bag);
        self.tracked.push(entry);
        self.tracker(version)
    }

    /// The loot type and interact tag of the tracker's entry of `bag`, when it lists one.
    #[cfg(test)]
    pub(super) fn opened_kind(&self, bag: &[u8; RAW_ID_LEN]) -> Option<(u32, u32)> {
        self.tracked
            .iter()
            .find(|loot| loot.bag == *bag)
            .map(|loot| (loot.kind, loot.interact_tag))
    }

    /// Whether the tracker holds object `object` as looted (an opened chest, an instanced
    /// object gathered), listed or away: the player may not gather it until its entry's reset
    /// ([`Self::due`]).
    pub(super) fn opened(&self, object: &[u8; RAW_ID_LEN]) -> bool {
        self.tracked
            .iter()
            .chain(&self.away)
            .any(|loot| loot.bag == *object && loot.state == LOOT_TAKEN)
    }

    /// The replicated list's entry of `bag`, when it names it.
    #[cfg(test)]
    pub(super) fn listed(&self, bag: &[u8; RAW_ID_LEN]) -> Option<TrackedLoot> {
        self.tracked.iter().find(|loot| loot.bag == *bag).copied()
    }

    /// Lists bag `bag` of loot type `kind` at `at`, rolled at server time `server_ms`, with the
    /// item rarity `rarity`; the tracker member with version `version`, with the loot limit
    /// counts under `rules` when they changed.
    #[allow(clippy::too_many_arguments, reason = "the fields of one tracker entry")]
    fn track_kind(
        &mut self,
        bag: [u8; RAW_ID_LEN],
        kind: u32,
        spawn: Position,
        server_ms: u64,
        rules: Option<&LootLimitRules>,
        rarity: u8,
        version: u64,
    ) -> BundleMember {
        self.tracked.push(TrackedLoot {
            bag,
            state: LOOT_ROLLED,
            kind,
            reset_ns: unix_ns(server_ms.saturating_add(LOOT_RIGHTS_MS)),
            looted_ns: unix_ns(server_ms),
            privileged: true,
            position: [spawn.x, spawn.y, spawn.z],
            interact_tag: NO_INTERACT_TAG,
            rarity,
        });
        let changed = rules.filter(|_| self.limits.take_changed());
        self.member(true, changed, version)
    }

    /// Bag `bag` was taken at server time `server_ms`. Returns the tracker member with version
    /// `version`.
    pub(super) fn taken(
        &mut self,
        bag: &[u8; RAW_ID_LEN],
        server_ms: u64,
        version: u64,
    ) -> BundleMember {
        for loot in self.tracked.iter_mut().filter(|loot| loot.bag == *bag) {
            loot.state = LOOT_TAKEN;
            loot.reset_ns = unix_ns(server_ms.saturating_add(LOOTED_KEEP_MS));
        }
        self.tracker(version)
    }

    /// The tracker at server time `server_ms` for its player at `at`, under the world's reset
    /// clock `clock`: the entries whose reset time passed leave it, listed or away, and each
    /// looted instanced object's entry leaves the list beyond its range and comes back within
    /// it ([`EntryRange`]). Returns the tracker member with version `version` when the list
    /// changed.
    pub(super) fn due(
        &mut self,
        at: Position,
        server_ms: u64,
        clock: Option<ResetClock>,
        version: u64,
    ) -> Option<BundleMember> {
        let expired = self.drop_expired(server_ms);
        let moved = self.follow(at, server_ms, clock);
        (expired || moved).then(|| self.tracker(version))
    }

    /// Drops the entries whose reset time passed at server time `server_ms`, listed or away, and
    /// their ranges; whether the list lost any.
    fn drop_expired(&mut self, server_ms: u64) -> bool {
        let now_ns = unix_ns(server_ms);
        let Self {
            tracked,
            ranges,
            away,
            ..
        } = self;
        let before = tracked.len();
        tracked.retain(|loot| loot.reset_ns > now_ns);
        away.retain(|loot| loot.reset_ns > now_ns);
        ranges.retain(|bag, _| {
            tracked
                .iter()
                .chain(away.iter())
                .any(|loot| loot.bag == *bag)
        });
        tracked.len() != before
    }

    /// Takes each ranged entry off the list when its looter at `at` is beyond its range, and
    /// lists each away entry again, looted at server time `server_ms` with its renewed reset
    /// under `clock` ([`renewed_reset`]), when the looter is within it; whether the list changed.
    fn follow(&mut self, at: Position, server_ms: u64, clock: Option<ResetClock>) -> bool {
        let Self {
            tracked,
            ranges,
            away,
            ..
        } = self;
        if ranges.is_empty() {
            return false;
        }
        let beyond = |loot: &TrackedLoot| {
            ranges
                .get(&loot.bag)
                .is_some_and(|range| range.beyond(loot, at))
        };
        let (left, stayed): (Vec<_>, Vec<_>) =
            std::mem::take(tracked).into_iter().partition(beyond);
        let (still_away, back): (Vec<_>, Vec<_>) =
            std::mem::take(away).into_iter().partition(beyond);
        let changed = !left.is_empty() || !back.is_empty();
        *tracked = stayed;
        *away = still_away;
        let looted_ns = unix_ns(server_ms);
        for mut loot in back {
            let daily = ranges.get(&loot.bag).is_some_and(|range| range.daily_reset);
            loot.reset_ns = renewed_reset(loot.reset_ns, looted_ns, clock.filter(|_| daily));
            loot.looted_ns = looted_ns;
            tracked.push(loot);
        }
        away.extend(left);
        changed
    }

    /// The first bag of dropped items the tracker lists.
    #[cfg(test)]
    pub(super) fn dropped_bag(&self) -> Option<[u8; RAW_ID_LEN]> {
        self.tracked
            .iter()
            .find(|loot| loot.kind == LOOT_DROPPED)
            .map(|loot| loot.bag)
    }

    /// Whether the tracker lists a bag it has not taken.
    pub(super) fn holds(&self, bag: &[u8; RAW_ID_LEN]) -> bool {
        self.tracked
            .iter()
            .any(|loot| loot.bag == *bag && loot.state == LOOT_ROLLED)
    }
}

/// A listed item's own values as its record carries them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RolledRecord {
    /// Its gear score.
    pub(super) gear_score: u32,
    /// Its perks as wire slots.
    pub(super) perks: [u32; nw_messages::items::PERK_SLOTS],
    /// Its durability; `None`: full.
    pub(super) durability: Option<u32>,
}

/// The global storage member with version `version` that lists bag `bag`'s `items` (retail: one
/// record per item, sync reason 17, in no container, counter 0, with a new instance id).
/// `items` holds the master rows of the items, their quantities and their own values (gear
/// score, perks as wire slots and durability; `None`: the item's data values).
pub(super) fn storage_of(
    bag: [u8; RAW_ID_LEN],
    items: &[(&KitItem, u32, Option<RolledRecord>)],
    version: u64,
) -> BundleMember {
    let records = (0_u64..)
        .zip(items)
        .map(|(index, listed)| stored_record(bag, index, listed))
        .collect();
    storage_member(vec![(bag, records)], version)
}

/// The stored record of entry `index` of bag `bag`: its master row, quantity and own values
/// (retail: sync reason 17, in no container, counter 0, a new instance id).
fn stored_record(
    bag: [u8; RAW_ID_LEN],
    index: u64,
    (item, quantity, rolled): &(&KitItem, u32, Option<RolledRecord>),
) -> ItemRecord {
    ItemRecord {
        quantity: *quantity,
        sync_reason: SYNC_OWNED,
        container_slot: None,
        item_index: item.item_index,
        durability: rolled
            .and_then(|rolled| rolled.durability)
            .map_or(item.durability, |durability| {
                durability.min(item.durability)
            }),
        max_durability: item.durability,
        counter: STORED_COUNTER,
        gear_score: rolled.map_or(item.gear_score, |rolled| rolled.gear_score),
        perks: rolled.map_or(item.perks, |rolled| rolled.perks),
        instance: *Uuid::new_v5(&Uuid::from_bytes(bag), &index.to_be_bytes()).as_bytes(),
        flags: if item.bound { ITEM_BOUND } else { 0 },
        ..ItemRecord::EMPTY_SLOT
    }
}

/// The container records of the free-for-all drop `bag` that holds `items` (their master rows,
/// quantities and own values): each a stored record ([`stored_record`]) with sync reason
/// [`SYNC_FFA_DROPPED`], its index as container slot and counter, and flags
/// [`CURSED_ITEM_FLAGS`] (Observed, module doc).
pub(super) fn cursed_records(
    bag: [u8; RAW_ID_LEN],
    items: &[(&KitItem, u32, Option<RolledRecord>)],
) -> Vec<ItemRecord> {
    (0_u16..)
        .zip(items)
        .map(|(slot, listed)| ItemRecord {
            sync_reason: SYNC_FFA_DROPPED,
            container_slot: Some(slot),
            counter: u32::from(slot),
            flags: CURSED_ITEM_FLAGS,
            ..stored_record(bag, u64::from(slot), listed)
        })
        .collect()
}

/// The master rows of `items` with their quantities and the record values of the own `values`
/// of each (an item `kits` does not know is left out; a missing entry is `None`).
fn rolled_items<'a>(
    kits: &'a StarterKits,
    items: &[(String, u32)],
    values: &[Option<ItemState>],
) -> Vec<(&'a KitItem, u32, Option<RolledRecord>)> {
    items
        .iter()
        .zip(values.iter().chain(std::iter::repeat(&None)))
        .filter_map(|((item, quantity), values)| {
            let kit = kits.item(item)?;
            let rolled = values.as_ref().map(|values| RolledRecord {
                gear_score: values.gear_score.unwrap_or(kit.gear_score),
                perks: values
                    .perks
                    .as_ref()
                    .map_or(kit.perks, |perks| kits.perk_slots(perks)),
                durability: values.durability,
            });
            Some((kit, *quantity, rolled))
        })
        .collect()
}

/// The items and the own values of each of `stacks`, as a bag keeps them.
pub(super) fn bag_contents(
    stacks: Vec<MovedStack>,
) -> (Vec<(String, u32)>, Vec<Option<ItemState>>) {
    stacks
        .into_iter()
        .map(|stack| ((stack.item_id, stack.quantity), stack.values))
        .unzip()
}

/// The global storage member with version `version` that lists nothing (retail at the take).
pub(super) fn storage_emptied(version: u64) -> BundleMember {
    storage_member(Vec::new(), version)
}

/// The global storage member with version `version` that lists `storages` (each one's id and
/// item records) as the whole item map. Our choice for the answer to a storage request (387):
/// retail sent that answer whole and as a delta, onto an empty and onto a held map, and what
/// decides between the two is Unknown (proof `quest-recheck/wire-2932-2938.md`, section 2).
pub(super) fn storage_member(
    storages: Vec<([u8; RAW_ID_LEN], Vec<ItemRecord>)>,
    version: u64,
) -> BundleMember {
    global_storage_member(GlobalStorageState {
        storages: Some(KeyedList::full(version, storages)),
        ..GlobalStorageState::default()
    })
}

/// The global storage member of the own card (retail login, `SQ-Everfall-1 ...
/// Salting-the-Earth` 51.404 s): the item map whole and empty at `version`, and the weight and
/// the stack count of each storage of `loads` (id, weight, stacks) whole at `counts_version`.
/// The overflow count (child 1) is never sent: one retail ledger has it, and what it counts is
/// Inferred only.
pub(super) fn storage_card(
    loads: &[([u8; RAW_ID_LEN], u32, u32)],
    version: u64,
    counts_version: u64,
) -> BundleMember {
    let counts = |count: fn(&([u8; RAW_ID_LEN], u32, u32)) -> u32| {
        KeyedList::full(
            counts_version,
            loads.iter().map(|load| (load.0, count(load))).collect(),
        )
    };
    global_storage_member(GlobalStorageState {
        storages: Some(KeyedList::full(version, Vec::new())),
        overflow: None,
        weights: Some(counts(|load| load.1)),
        slot_counts: Some(counts(|load| load.2)),
    })
}

/// The global storage member after the items of the storages of `loads` (id, weight, stacks)
/// changed: one changed entry of each in the weight and the stack count maps, the first with
/// `version` and the others with 0, as retail's list deltas. Retail: one entry after each
/// deposit, take or transfer, at the version of the storage container change
/// (`Playthrough_Part_19` 113.582 s).
pub(super) fn storage_counts_change(
    loads: &[([u8; RAW_ID_LEN], u32, u32)],
    version: u64,
) -> BundleMember {
    let changes = |count: fn(&([u8; RAW_ID_LEN], u32, u32)) -> u32| {
        KeyedList::Changes(
            loads
                .iter()
                .enumerate()
                .map(|(position, load)| MapChange {
                    key: load.0,
                    version: Some(if position == 0 { version } else { 0 }),
                    value: Some(count(load)),
                })
                .collect(),
        )
    };
    global_storage_member(GlobalStorageState {
        weights: Some(changes(|load| load.1)),
        slot_counts: Some(changes(|load| load.2)),
        ..GlobalStorageState::default()
    })
}

/// The own global storage member of `state`.
fn global_storage_member(state: GlobalStorageState) -> BundleMember {
    BundleMember {
        component: GLOBAL_STORAGE_COMPONENT,
        state: MemberState::GlobalStorage(state),
    }
}

/// The namespace of the bag ids of the sim started at `generation` (Unix ms).
pub(super) fn bag_namespace(generation: u64) -> Uuid {
    Uuid::from_u64_pair(BAG_ID_NAMESPACE, generation)
}

impl SimWorld {
    /// The drops of roll `rolled` for player `number` that its loot limits let through at the
    /// server time, counted, after the roll's limit visits counted; all of them without limits
    /// or without the player.
    pub(super) fn limit_loot(&mut self, number: u64, rolled: LootRoll) -> Vec<(String, u32)> {
        let content = Arc::clone(&self.content);
        let now_ns = unix_ns(self.server_ms);
        match (
            content.loot_limits.as_ref(),
            self.player_by_number(number)
                .and_then(|entity| self.world.get_mut::<Player>(entity)),
        ) {
            (Some(rules), Some(mut player)) => {
                for limit in &rolled.limit_visits {
                    player.loot.limits.count_one(rules, limit, now_ns);
                }
                player.loot.limits.admit(rules, rolled.items, now_ns)
            }
            _ => rolled.items,
        }
    }

    /// The firings of `times` that loot limit `limit` of player `number` lets through at the
    /// server time, each counted on it; its client gets the new counts. All of them without
    /// limits or without the player.
    pub(super) fn limited_firings(&mut self, number: u64, limit: &str, times: u32) -> u32 {
        let content = Arc::clone(&self.content);
        let now_ns = unix_ns(self.server_ms);
        let Some(rules) = content.loot_limits.as_ref() else {
            return times;
        };
        let Some(mut player) = self
            .player_by_number(number)
            .and_then(|entity| self.world.get_mut::<Player>(entity))
        else {
            return times;
        };
        let passed = (0..times)
            .filter(|_| player.loot.limits.count_one(rules, limit, now_ns))
            .count();
        self.send_loot_limits(number, LimitsSent::Changed);
        u32::try_from(passed).unwrap_or(times)
    }

    /// The lowercase ids of player `number`'s loot limits at their limit at the server time:
    /// its rolls skip their `[LIM]` tables. None without limits or without the player.
    pub(super) fn reached_loot_limits(&mut self, number: u64) -> Vec<String> {
        let now_ns = unix_ns(self.server_ms);
        let Some(entity) = self.player_by_number(number) else {
            return Vec::new();
        };
        self.content
            .loot_limits
            .as_ref()
            .zip(self.world.get::<Player>(entity))
            .map(|(rules, player)| player.loot.limits.reached(rules, now_ns))
            .unwrap_or_default()
    }

    /// Player `number`'s client gets its loot limit counts as `sent` calls for (see
    /// [`LimitsSent`]): a tracker member with them goes with its next bundle.
    pub(super) fn send_loot_limits(&mut self, number: u64, sent: LimitsSent) {
        let content = Arc::clone(&self.content);
        let Some(rules) = content.loot_limits.as_ref() else {
            return;
        };
        let Some(mut player) = self
            .player_by_number(number)
            .and_then(|entity| self.world.get_mut::<Player>(entity))
        else {
            return;
        };
        let version = player.list_version + 1;
        if let Some(member) = player.loot.limits_member(rules, sent, version) {
            player.list_version = version;
            player.extra_members.push(member);
        }
    }

    /// Mob `mob`, killed by player `killer` at `now_ms`, drops a loot bag for each player the
    /// kill credits ([`SimWorld::kill_credit_takers`]): the killer and each player whose hits
    /// credit it, each with its own roll and quest drops (Observed: `EXP-The-Dynasty-Shipyard`
    /// 94.2-95.9 s and `dungeon_dynasty_tank_` 365.3-408.5 s, the recording player hit
    /// `Dynasty_Summoner_Named_DG_Ebonscale_00` without the killing hit, looted a bag at its
    /// corpse and its `0899_0801_d_02_TaskHaveAndReturnItems_Shackles` was complete at 97.1 s
    /// and 419.1 s; Inferred: a player with no hits gets no bag, and the open world drops the
    /// bags as an expedition does, [`super::kill_rewards`]).
    pub(super) fn drop_loot(&mut self, mob: u64, killer: u64, now_ms: u64) {
        for taker in self.kill_credit_takers(mob, killer) {
            self.drop_loot_for(mob, taker, now_ms);
        }
    }

    /// The loot tags of the territories player `number` is in (their `LootTags`; an area the
    /// client named counts as its territory, and so does the zone it named last: live
    /// 2026-12-13, a player fished after leaving every named area, and its catch rolls held no
    /// territory tag), which a kill's and a catch's loot roll hold. Observed: Valoth's
    /// boots (`CRX_MB_Boots_TempestPriest`) are a bucket item of tags `FTUE_TempestPriest` and
    /// `Monarchs` (or `Windsward`), all of which a roll must hold; the retail kill dropped them
    /// (`own/Valoth Retail Fight`, video 82 s), so its roll held one of those two; only the
    /// `LootTags` of territory 12 (`Monarchs`) and 6 (`Windsward`) name them. Before, no kill
    /// roll held a territory's tag, and no Valoth dropped his boots.
    pub(super) fn territory_loot_tags(&mut self, number: u64) -> Vec<String> {
        let Some(player) = self
            .player_by_number(number)
            .and_then(|entity| self.world.get::<Player>(entity))
        else {
            return Vec::new();
        };
        let mut ids = player.territories.clone();
        ids.extend(
            super::player_territories(&self.content, &player.territories)
                .into_iter()
                .chain(player.last_zone)
                .filter_map(|territory| u16::try_from(territory).ok()),
        );
        ids.sort_unstable();
        ids.dedup();
        self.content.fishing.territory_tags(&ids)
    }

    /// Mob `mob` drops player `killer`'s loot bag at its corpse at `now_ms`: the roll of its
    /// loot table at its type's `LootDropChance` ([`nw_content::loot::MobLoot`]; every kill of
    /// a mob type with a table drops a bag, loot note) for the player, less the items its loot
    /// limits hold back, with the items the player's quests drop for it
    /// ([`crate::objectives::ObjectiveRun::kill_drops`]); its loot tracker lists the bag when it
    /// holds items. A player on another sim, a mob type with neither a table nor a quest drop
    /// and the tutorial drop nothing.
    fn drop_loot_for(&mut self, mob: u64, killer: u64, now_ms: u64) {
        if self.is_tutorial() || self.player_by_number(killer).is_none() {
            return;
        }
        let content = Arc::clone(&self.content);
        let quest_items = self.mob_quest_drops(killer, mob, ObjectiveRun::kill_drops);
        let drop = self
            .mobs
            .vitals_of(mob)
            .and_then(|vitals| content.mob_loot.of(vitals));
        if drop.is_none() && quest_items.is_empty() {
            return;
        }
        let Some((corpse, spawn)) = self.mobs.places(mob) else {
            return;
        };
        let rolled = match drop {
            Some(drop) => {
                let reached = self.reached_loot_limits(killer);
                // A mutated instance adds its loot tags and its injected creature tables; the
                // killer's territories add theirs.
                let mut tags = self.mutation_loot_tags(&drop.tags);
                tags.extend(self.territory_loot_tags(killer));
                // The killer's held effects add their luck (`GlobalRollMod`) and loot tags.
                let bonuses = self.loot_bonuses(killer, &tags, None);
                let context = LootContext {
                    tags: &bonuses.tags,
                    ..self.loot_context(killer, Some((mob, &tags)), &reached)
                };
                let dice = &mut self.dice;
                let mut below = |below| dice.below(below);
                // A type without a chance rolls at every kill: a sure chance before the
                // multiplier.
                let chance = (drop.chance.unwrap_or(SURE_CHANCE)
                    * self.combat.loot_drop_multiplier)
                    .clamp(0.0, SURE_CHANCE);
                let rolls_table = chance >= SURE_CHANCE || chance_hit(chance, &mut below);
                let roll = if rolls_table {
                    content
                        .loot
                        .roll_with_luck(&drop.table, context, bonuses.luck, &mut below)
                } else {
                    LootRoll::default()
                };
                // One line per kill roll: the table, its chance, the luck and the tags it held,
                // and what it dropped (live 2026-12-12: 3 of 3 kills of one elite dropped a
                // tier 5 gear item, and no log line told why).
                tracing::debug!(
                    player = killer,
                    mob,
                    table = %drop.table,
                    chance,
                    rolled = rolls_table,
                    luck = bonuses.luck,
                    tags = ?bonuses.tags,
                    items = ?roll.items,
                    "loot table rolled"
                );
                roll
            }
            None => LootRoll::default(),
        };
        let hints = rolled.gear_scores.clone();
        let mut items = self.limit_loot(killer, rolled);
        items.extend(self.mutation_kill_loot(killer, mob));
        items.extend(quest_items);
        let rolled = !items.is_empty();
        let (items, values) = self.roll_drops(killer, Some(mob), items, &hints);
        let rarity = values
            .iter()
            .flatten()
            .map(|item| rarity(item.perks.as_ref().map_or(0, Vec::len)))
            .max()
            .and_then(|rarity| u8::try_from(rarity).ok())
            .unwrap_or(NO_PERK_RARITY);
        let namespace = bag_namespace(self.me.generation);
        let bag = self
            .bags
            .drop_bag(namespace, corpse, killer, items, values, now_ms);
        let server_ms = self.server_ms;
        let Some(mut player) = self
            .player_by_number(killer)
            .and_then(|entity| self.world.get_mut::<Player>(entity))
        else {
            return;
        };
        if rolled {
            player.list_version += 1;
            let version = player.list_version;
            let tracked = player.loot.track_rolled(
                bag,
                spawn,
                server_ms,
                content.loot_limits.as_ref(),
                rarity,
                version,
            );
            player.extra_members.push(tracked);
        }
        self.send_loot_limits(killer, LimitsSent::Changed);
    }

    /// The client of player `entity` asks for the items of storage `storage` (387): a bag of
    /// its loot tracker gets its items into the player's global storage. Another storage is not
    /// known here.
    pub(super) fn show_bag_items(&mut self, entity: Entity, storage: &[u8; RAW_ID_LEN]) {
        let Some(number) = self.world.get::<Player>(entity).map(|player| player.number) else {
            return;
        };
        let Some(bag) = self.bags.takeable(storage, number) else {
            tracing::debug!(
                player = number,
                "items of a storage that is not a bag of its own"
            );
            return;
        };
        let content = Arc::clone(&self.content);
        let items = rolled_items(&content.kits, &bag.items, &bag.values);
        if let Some(mut player) = self.world.get_mut::<Player>(entity) {
            player.list_version += 1;
            let version = player.list_version;
            player
                .extra_members
                .push(storage_of(bag.id, &items, version));
        }
    }

    /// Player `number` (`entity`) uses loot bag `request` at `now_ms` (kind 28): its own bag
    /// that it did not take is taken (3743 named `@inv_DroppedItems`, the bag as its interaction
    /// target, the tracker's entry looted, the storage emptied, the items into its bag); another
    /// is refused (status 2, Inferred as for a busy gather), and so is its own while its bag has
    /// no room for the items (the loot stays in the bag; Inferred: retail's answer to a full
    /// bag is Unknown).
    pub(super) fn take_loot_bag(
        &mut self,
        entity: Entity,
        number: u64,
        request: InteractionRequest,
        now_ms: u64,
    ) {
        // A free-for-all drop opens in the client and is taken with 2939
        // ([`SimWorld::take_cursed_drop`]): retail answered no interaction of kind 28 with one
        // (`FFA_KillPlayerAndLoot` 189.655 s to 189.859 s, module doc).
        if self.bags.is_cursed(&request.target) {
            return;
        }
        let fits = self
            .bags
            .takeable(&request.target, number)
            .is_none_or(|bag| {
                let content = Arc::clone(&self.content);
                let entries: Vec<BagEntry<'_>> = bag
                    .items
                    .iter()
                    .zip(bag.values.iter().chain(std::iter::repeat(&None)))
                    .filter_map(|((item, quantity), values)| {
                        Some((content.kits.item(item)?, *quantity, values.is_some()))
                    })
                    .collect();
                self.world
                    .get::<Player>(entity)
                    .and_then(|player| player.gear.as_ref())
                    .is_some_and(|gear| gear.has_room_for(&entries))
            });
        let items = fits
            .then(|| self.bags.take(&request.target, number, now_ms))
            .flatten();
        let server_ms = self.server_ms;
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return;
        };
        let Some(items) = items.filter(|_| player.loot.holds(&request.target)) else {
            tracing::debug!(player = number, ?request, "bag refused");
            let refusal = gather_answer(number, request, GATHER_BUSY, NO_NAME);
            send_now(&mut self.combat_messages, &player.connection, &[refusal]);
            return;
        };
        let accept = gather_answer(number, request, GATHER_ACCEPTED, DROPPED_ITEMS_NAME);
        send_now(&mut self.combat_messages, &player.connection, &[accept]);
        player.list_version += 1;
        let version = player.list_version;
        let taken = player.loot.taken(&request.target, server_ms, version);
        player.extra_members.extend([
            interactor_target(request.target_entity),
            taken,
            storage_emptied(version),
        ]);
        self.give_drops(number, items, (SYNC_MOVED, ItemReason::Loot), now_ms);
    }

    /// Player `entity` died with the free-for-all flag on at `now_ms` and gave up `dropped`, its
    /// share of its cursed stacks ([`SimWorld::ffa_died`]): a free-for-all drop of them lies at
    /// its body for any player to take, with its ownership ([`SimWorld::cursed_ownership`]) and
    /// its container's records ([`cursed_records`]; module doc). Nothing dropped drops no bag.
    pub(super) fn drop_cursed_bag(
        &mut self,
        entity: Entity,
        dropped: Vec<MovedStack>,
        now_ms: u64,
    ) {
        if dropped.is_empty() {
            return;
        }
        let Some(at) = self
            .world
            .get::<Body>(entity)
            .map(|body| body.motion.position())
        else {
            return;
        };
        let Some(ownership) = self.cursed_ownership(entity) else {
            return;
        };
        let content = Arc::clone(&self.content);
        let namespace = bag_namespace(self.me.generation);
        let (items, values) = bag_contents(dropped);
        let records = cursed_records(
            self.bags.next_id(namespace),
            &rolled_items(&content.kits, &items, &values),
        );
        self.bags.drop_cursed(
            namespace,
            at,
            (items, values),
            CursedDrop { ownership, records },
            now_ms,
        );
    }

    /// The ownership of a free-for-all drop of player `entity`: its character and name (as
    /// [`SimWorld::owner_of`]), its company's id, name and crest (none without a company or a
    /// known look) and its faction, with the values every drop shows (module doc). Observed:
    /// the faction was the dead player's in `FFA_KillNamedThenDie` and `FFA_BallLightningDeath`
    /// (3, its own faction state); the company is Inferred to be the dead player's as well.
    fn cursed_ownership(&self, entity: Entity) -> Option<OwnershipState> {
        let faction = self.world.get::<Player>(entity)?.faction.faction;
        let (guild_id, guild_owner, guild_crest) = self
            .company_look_of(entity)
            .map_or((NO_GUILD_ID, Vec::new(), GuildCrest::NONE), |(id, look)| {
                (id, look.name, look.crest)
            });
        Some(OwnershipState {
            guild_id: Some(guild_id),
            guild_owner: Some(guild_owner),
            guild_crest: Some(guild_crest),
            owner: self.owner_of(entity),
            permission_rule: Some(CURSED_PERMISSION_RULE),
            structure_name: Some(Vec::new()),
            raid_id: Some(NO_RAID),
            faction_type: Some(faction),
            owner_pvp: Some(CURSED_OWNER_PVP),
            owner_ffa: Some(CURSED_OWNER_FFA),
            permission_options: Some(NO_PERMISSION_OPTIONS),
        })
    }

    /// Player `number` (`entity`) takes every item of the free-for-all drop `bag` (2939 naming
    /// it) at `now_ms`: the items go into its bag (sync reason 6, Observed: the killer's bag at
    /// `FFA_KillPlayerAndLoot` 189.739 s) and the drop's take shows to all who see it (module
    /// doc). A bag with no room for them all takes nothing (as a loot bag's take,
    /// [`SimWorld::take_all_open`]). Whether `bag` is a free-for-all drop that still lies.
    pub(super) fn take_cursed_drop(
        &mut self,
        entity: Entity,
        number: u64,
        bag: &[u8; RAW_ID_LEN],
        now_ms: u64,
    ) -> bool {
        let Some(left) = self.bags.cursed_takeable(bag) else {
            return false;
        };
        if !self.has_room(entity, &moved_stacks(&left.items, &left.values)) {
            tracing::info!(player = number, "a full bag: the cursed items stay");
            return true;
        }
        let taken = self.bags.take_cursed(bag, now_ms).unwrap_or_default();
        self.give_drops(number, taken, (SYNC_MOVED, ItemReason::Loot), now_ms);
        true
    }

    /// The loot tracker entries whose reset time came at server time `server_ms` leave their
    /// players' trackers, and the looted instanced objects' entries follow their players'
    /// distance ([`PlayerLoot::due`]).
    pub(super) fn loot_rights_due(&mut self, server_ms: u64) {
        let clock = self.content.loot_limits.as_ref().map(|rules| rules.clock);
        let mut query = self.world.query::<(&mut Player, &Body)>();
        for (mut player, body) in query.iter_mut(&mut self.world) {
            let version = player.list_version + 1;
            if let Some(tracker) =
                player
                    .loot
                    .due(body.motion.position(), server_ms, clock, version)
            {
                player.list_version = version;
                player.extra_members.push(tracker);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use nw_messages::BundlePayload;

    use super::*;

    /// The interest radius of the test views.
    const RADIUS_M: f32 = 100.0;
    const AT: Position = Position {
        x: 9880.871,
        y: 2274.392,
        z: 42.9,
    };
    const KILLER: u64 = 7;
    const NOW: u64 = 1_000_000;

    fn bags_with(items: Vec<(String, u32)>) -> (LootBags, [u8; RAW_ID_LEN]) {
        let mut bags = LootBags::default();
        let id = bags.drop_bag(bag_namespace(1), AT, KILLER, items, Vec::new(), NOW);
        (bags, id)
    }

    fn pork() -> Vec<(String, u32)> {
        vec![("PorkT1".to_owned(), 2)]
    }

    /// A kill's roll holds the loot tags of the killer's territories: in Monarch's Bluffs
    /// (territory 12), `Monarchs`, which Valoth's boots need, also after the client named only
    /// exits of its areas; outside every territory, none.
    #[test]
    fn a_kill_roll_holds_the_killer_s_territory_tags() {
        use crate::world::tests::{
            NOW as WORLD_NOW, SERVER_TIME, admit_at, table, world_with_spawns,
        };
        const PLAYER: u64 = 1;
        const MONARCHS_BLUFFS: u16 = 12;
        let bundle = nw_content::bundle::ContentBundle::load(&nw_content::layout::repo_layout())
            .expect("bundle");
        let mut world = world_with_spawns(Vec::new());
        world.content = Arc::new(crate::player_content::PlayerContent {
            fishing: nw_content::fishing::FishingRules::from_tables(&bundle.tables),
            ..(*world.content).clone()
        });
        world.set_table(&table(&["sim-a"])).expect("table");
        world
            .admit(&admit_at(PLAYER, 100.0, true), WORLD_NOW, SERVER_TIME)
            .expect("admit");
        assert!(world.territory_loot_tags(PLAYER).is_empty(), "no territory");
        let entity = world.player_by_number(PLAYER).expect("player");
        world.territory_changed(entity, MONARCHS_BLUFFS, true);
        assert_eq!(world.territory_loot_tags(PLAYER), ["Monarchs"]);
        // Live 2026-12-13: the client named only exits of areas of its zone.
        {
            let mut player = world.world.get_mut::<Player>(entity).expect("player");
            player.territories.clear();
            player.last_zone = Some(u32::from(MONARCHS_BLUFFS));
        }
        assert_eq!(
            world.territory_loot_tags(PLAYER),
            ["Monarchs"],
            "the zone named last"
        );
    }

    fn encoded(group: BundleGroup) -> Vec<u8> {
        BundlePayload {
            groups: vec![group],
        }
        .encode()
        .expect("encode")
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    const NEW: Slot = Slot {
        interest: 52,
        new: true,
    };
    const KEPT: Slot = Slot {
        interest: 52,
        new: false,
    };

    #[test]
    fn a_new_bag_spawns_with_the_retail_members() {
        let (bags, id) = bags_with(pork());
        let number = bags.numbers_near(AT, RADIUS_M).next().expect("shown");
        let mut sent = HashMap::new();
        let group = bags.group(number, NEW, &mut sent).expect("spawn");
        let bytes = hex(&encoded(group));
        // Retail bag group of the kill (+57 ms): interest 52, five members, then the position
        // with this server's height and no rotation.
        let retail = format!(
            "3405028331010359a00003833101030000000483310103000000000a01039844f2dec3b15bd398fa\
             8768b544590600000002{}010d01",
            hex(&id)
        );
        assert!(bytes.starts_with(&retail), "{bytes}");
        assert_eq!(bags.group(number, KEPT, &mut sent), None, "sent once");
    }

    #[test]
    fn a_bag_id_has_the_dynamic_form() {
        let (_, id) = bags_with(pork());
        assert!(
            nw_messages::is_dynamic_raw_id(&id),
            "an even first byte: {}",
            hex(&id)
        );
    }

    #[test]
    fn a_bag_keeps_the_values_of_its_items_through_takes() {
        const SWORD: &str = "1hSwordT5";
        let sword = ItemState {
            gear_score: Some(610),
            durability: Some(12),
            perks: Some(vec!["PerkID_A".to_owned()]),
            ..ItemState::default()
        };
        let mut bags = LootBags::default();
        let items = vec![
            (SWORD.to_owned(), 1),
            ("PorkT1".to_owned(), 2),
            (SWORD.to_owned(), 1),
        ];
        let rolls = vec![Some(sword.clone()), None, Some(sword.clone())];
        let id = bags.drop_bag(bag_namespace(1), AT, KILLER, items, rolls, NOW);
        assert_eq!(
            bags.take_part(&id, KILLER, 0, 0, NOW),
            Some(((SWORD.to_owned(), 1), Some(sword.clone())))
        );
        let left = bags.takeable(&id, KILLER).expect("left");
        assert_eq!(left.items.len(), 2);
        assert_eq!(left.values, [None, Some(sword.clone())]);
        let taken = bags.take(&id, KILLER, NOW).expect("taken");
        assert_eq!(
            taken,
            [
                (("PorkT1".to_owned(), 2), None),
                ((SWORD.to_owned(), 1), Some(sword))
            ]
        );
        assert_eq!(bags.take(&id, KILLER, NOW), None, "taken once");
        let (mut plain, plain_id) = bags_with(pork());
        assert_eq!(
            plain.take(&plain_id, KILLER, NOW),
            Some(vec![(("PorkT1".to_owned(), 2), None)])
        );
    }

    #[test]
    fn a_taken_bag_sends_the_retail_take_groups_then_goes() {
        let (mut bags, id) = bags_with(pork());
        let number = BAG_ENTITY_BASE;
        let mut sent = HashMap::new();
        bags.group(number, NEW, &mut sent);
        assert_eq!(bags.take(&id, KILLER + 1, NOW), None, "not the owner's");
        assert_eq!(
            bags.take(&id, KILLER, NOW),
            Some(pork().into_iter().map(|item| (item, None)).collect())
        );
        assert_eq!(bags.take(&id, KILLER, NOW), None, "taken once");
        let taken = bags.group(number, KEPT, &mut sent).expect("take");
        // Retail group 52 at the take (+4291 ms): c2 0 s, c3 1.25 s, c5 one interactor.
        assert_eq!(
            hex(&encoded(taken)),
            "34030283310101000003833101013d0005b22d010200000001"
        );
        bags.tick(NOW + TAKE_SETTLE_MS - 1);
        assert_eq!(bags.group(number, KEPT, &mut sent), None);
        bags.tick(NOW + TAKE_SETTLE_MS);
        let settled = bags.group(number, KEPT, &mut sent).expect("settle");
        // Retail +4357 ms: c2 180 s, c5 no interactor.
        assert_eq!(
            hex(&encoded(settled)),
            "3402028331010159a005b22d010200000000"
        );
        bags.tick(NOW + FADE_MS - 1);
        assert_eq!(bags.group(number, KEPT, &mut sent), None);
        bags.tick(NOW + FADE_MS);
        let faded = bags.group(number, KEPT, &mut sent).expect("faded");
        // Retail +5540 ms: c3 completed.
        assert_eq!(hex(&encoded(faded)), "34010383310103000001");
        assert_eq!(
            bags.numbers_near(AT, RADIUS_M).count(),
            1,
            "it goes at the next tick"
        );
        bags.tick(NOW + FADE_MS + 1);
        assert_eq!(bags.numbers_near(AT, RADIUS_M).count(), 0);
    }

    #[test]
    fn an_empty_bag_fades_after_retails_delay() {
        let (mut bags, id) = bags_with(Vec::new());
        assert_eq!(bags.takeable(&id, KILLER), None, "nobody's");
        let number = BAG_ENTITY_BASE;
        let mut sent = HashMap::new();
        bags.group(number, NEW, &mut sent);
        bags.tick(NOW + UNCLAIMED_FADE_AFTER_MS - 1);
        assert_eq!(bags.group(number, KEPT, &mut sent), None);
        bags.tick(NOW + UNCLAIMED_FADE_AFTER_MS);
        let fading = bags.group(number, KEPT, &mut sent).expect("fade");
        // Retail unclaimed bag (+4967 ms): c3 1.25 s.
        assert_eq!(hex(&encoded(fading)), "340103833101013d00");
        bags.tick(NOW + UNCLAIMED_FADE_AFTER_MS + FADE_MS);
        assert!(bags.group(number, KEPT, &mut sent).is_some(), "completed");
        bags.tick(NOW + UNCLAIMED_FADE_AFTER_MS + FADE_MS + 1);
        assert_eq!(bags.numbers_near(AT, RADIUS_M).count(), 0);
    }

    #[test]
    fn an_untaken_bag_fades_when_the_loot_rights_end() {
        let (mut bags, id) = bags_with(pork());
        bags.tick(NOW + LOOT_RIGHTS_MS - 1);
        assert!(bags.takeable(&id, KILLER).is_some());
        bags.tick(NOW + LOOT_RIGHTS_MS);
        assert_eq!(bags.takeable(&id, KILLER), None);
    }

    /// A free-for-all drop of three cursed stacks (the retail drop of `FFA_KillPlayerAndLoot`
    /// 183.924 s held 120, 1 and 39), with the owner `KILLER` named in its ownership.
    fn cursed_bags() -> (LootBags, [u8; RAW_ID_LEN]) {
        const STACKS: [(&str, u32); 3] = [
            ("Cursed10ws_RawhideT52", 120),
            ("CK_PVPResource_DoubloonToken", 1),
            ("Cursed10ws_WoodT52", 39),
        ];
        let kits =
            crate::world::gear::tests::kits_with_resources(&STACKS.map(|(id, _)| (id, "Resource")));
        let items: Vec<(String, u32)> = STACKS
            .iter()
            .map(|(id, quantity)| ((*id).to_owned(), *quantity))
            .collect();
        let values = vec![None; items.len()];
        let mut bags = LootBags::default();
        let namespace = bag_namespace(1);
        let records = cursed_records(
            bags.next_id(namespace),
            &rolled_items(&kits, &items, &values),
        );
        let ownership = OwnershipState {
            permission_rule: Some(CURSED_PERMISSION_RULE),
            ..OwnershipState::default()
        };
        let id = bags.drop_cursed(
            namespace,
            AT,
            (items, values),
            CursedDrop { ownership, records },
            NOW,
        );
        (bags, id)
    }

    /// Retail `FFA_KillPlayerAndLoot`: the drop spawns with its glow (rarity 4), its fade event,
    /// its card of asset `23124d17...`, and its life event of 180 s last; its container lists
    /// each stack with sync reason 41, its index as slot and counter, and flags 1.
    #[test]
    fn a_cursed_drop_spawns_with_the_retail_members() {
        let (bags, id) = cursed_bags();
        let number = bags.numbers_near(AT, RADIUS_M).next().expect("shown");
        let group = bags.group(number, NEW, &mut HashMap::new()).expect("spawn");
        let container = group.members.iter().find_map(|member| match &member.state {
            MemberState::Container(state) => state.items.as_ref()?.full().cloned(),
            _ => None,
        });
        let records = container.expect("a container").elements;
        assert_eq!(
            records
                .iter()
                .map(|record| (
                    record.quantity,
                    record.sync_reason,
                    record.container_slot,
                    record.counter,
                    record.flags
                ))
                .collect::<Vec<_>>(),
            [
                (120, SYNC_FFA_DROPPED, Some(0), 0, ITEM_BOUND),
                (1, SYNC_FFA_DROPPED, Some(1), 1, ITEM_BOUND),
                (39, SYNC_FFA_DROPPED, Some(2), 2, ITEM_BOUND),
            ]
        );
        assert!(
            group
                .members
                .iter()
                .any(|member| member.component == CURSED_OWNERSHIP_COMPONENT
                    && matches!(&member.state, MemberState::Ownership(state)
                    if state.permission_rule == Some(CURSED_PERMISSION_RULE))),
            "the dead player's ownership"
        );
        let bytes = hex(&encoded(group));
        let retail_start = format!(
            "340706ab1f0101000000040883310103000000000a010323124d17957755898878d71ca5a5cf5d\
             00000002{}010d01",
            hex(&id)
        );
        assert!(bytes.starts_with(&retail_start), "{bytes}");
        assert!(bytes.ends_with("078331010359a000"), "{bytes}");
    }

    /// Retail `FFA_KillPlayerAndLoot` 189.739 s: any player takes the drop, not as a loot bag's
    /// owner; its take group empties the container (version 5), turns the interact and the glow
    /// off and runs the fade, with no second group; the fade completes 1.25 s later and the bag
    /// goes.
    #[test]
    fn a_cursed_drop_is_taken_by_any_player_and_sends_the_retail_take_group() {
        let (mut bags, id) = cursed_bags();
        let number = BAG_ENTITY_BASE;
        let mut sent = HashMap::new();
        bags.group(number, NEW, &mut sent);
        assert_eq!(bags.takeable(&id, KILLER), None, "no owner's loot bag");
        assert_eq!(bags.take(&id, KILLER, NOW), None, "no owner's loot bag");
        assert!(bags.is_cursed(&id));
        let left = bags.cursed_takeable(&id).expect("lies");
        assert_eq!(left.items.len(), 3);
        let taken = bags.take_cursed(&id, NOW).expect("taken");
        assert_eq!(taken.len(), 3);
        assert_eq!(bags.take_cursed(&id, NOW), None, "taken once");
        let group = bags.group(number, KEPT, &mut sent).expect("take");
        // Retail slot 44 at 189.739 s: c2, c3, c6, c8.
        let retail_container = "029b1b01110001050300001ace2f9000000000000000000000000000000000000000000000000000\
            000000000000000000000000000000001ace2f900000000000000000000000000000000000000000\
            0000000000000000000000000000000000000000001ace2f90000000000000000000000000000000\
            00000000000000000000000000000000000000000000000001";
        assert_eq!(
            hex(&encoded(group)),
            format!("3404{retail_container}03b22d01010006ab1f01010000000008833101013d00")
        );
        bags.tick(NOW + TAKE_SETTLE_MS);
        assert_eq!(bags.group(number, KEPT, &mut sent), None, "no settle group");
        bags.tick(NOW + FADE_MS);
        let faded = bags.group(number, KEPT, &mut sent).expect("faded");
        // Retail 190.990 s: c8 completed.
        assert_eq!(hex(&encoded(faded)), "34010883310103000001");
        bags.tick(NOW + FADE_MS + 1);
        assert_eq!(bags.numbers_near(AT, RADIUS_M).count(), 0);
    }

    /// No retail drop was seen to its end: an untaken drop lies as long as a loot bag with an
    /// owner and then fades.
    #[test]
    fn an_untaken_cursed_drop_fades_when_a_loot_bags_rights_would_end() {
        let (mut bags, id) = cursed_bags();
        bags.tick(NOW + LOOT_RIGHTS_MS - 1);
        assert!(bags.cursed_takeable(&id).is_some());
        bags.tick(NOW + LOOT_RIGHTS_MS);
        assert_eq!(bags.cursed_takeable(&id), None);
    }

    #[test]
    fn a_far_bag_is_not_shown() {
        let (bags, _) = bags_with(pork());
        let far = Position {
            x: AT.x + RADIUS_M + 1.0,
            ..AT
        };
        assert_eq!(bags.numbers_near(far, RADIUS_M).count(), 0);
    }

    #[test]
    fn the_tracker_lists_takes_and_drops_the_bag() {
        let (_, id) = bags_with(pork());
        let mut loot = PlayerLoot::default();
        let spawn = Position {
            x: 9858.286,
            y: 2280.0605,
            z: 42.92239,
        };
        let tracked = loot.track_rolled(id, spawn, NOW, None, NO_PERK_RARITY, 1);
        let MemberState::LootTracker(state) = &tracked.state else {
            panic!("tracker");
        };
        let entry = state.loot.as_ref().expect("map").elements[0];
        assert_eq!(entry.state, LOOT_ROLLED);
        assert_eq!(
            entry.reset_ns - entry.looted_ns,
            LOOT_RIGHTS_MS * nw_messages::NS_PER_MS
        );
        assert!(loot.holds(&id));
        loot.taken(&id, NOW, 2);
        assert!(!loot.holds(&id));
        assert_eq!(loot.due(AT, NOW + LOOTED_KEEP_MS - 1, None, 3), None);
        let gone = loot
            .due(AT, NOW + LOOTED_KEEP_MS, None, 3)
            .expect("expired");
        let MemberState::LootTracker(state) = gone.state else {
            panic!("tracker");
        };
        assert!(state.loot.expect("map").elements.is_empty());
    }

    #[test]
    fn an_opened_chest_stays_locked_for_its_opener_until_its_reset() {
        const CHEST: [u8; RAW_ID_LEN] = [0x3c; RAW_ID_LEN];
        const RESET_MS: u64 = NOW + 3_600_000;
        let mut loot = PlayerLoot::default();
        assert!(!loot.opened(&CHEST));
        let MemberState::LootTracker(state) = loot.track_opened(CHEST, AT, NOW, RESET_MS, 1).state
        else {
            panic!("tracker");
        };
        let entry = &state.loot.expect("map").elements[0];
        assert_eq!(
            (entry.state, entry.kind, entry.privileged),
            (LOOT_TAKEN, LOOT_POI, false),
            "retail: looted point-of-interest loot, not privileged"
        );
        assert!(loot.opened(&CHEST));
        assert!(!loot.holds(&CHEST), "looted, not waiting for a take");
        assert_eq!(loot.due(AT, RESET_MS - 1, None, 2), None);
        assert!(loot.due(AT, RESET_MS, None, 2).is_some());
        assert!(!loot.opened(&CHEST), "the reset frees it");
    }

    /// Retail newchar 2026-09-18 282.33 s: the tutorial chest's entry left its opener's list
    /// about 80 m away, its reset an hour on.
    #[test]
    fn the_tutorial_chest_entry_leaves_the_list_beyond_eighty_metres() {
        const CHEST: [u8; RAW_ID_LEN] = [0x3f; RAW_ID_LEN];
        const RESET_MS: u64 = NOW + 3_600_000;
        const AWAY_MS: u64 = NOW + 65_000;
        let mut loot = PlayerLoot::default();
        loot.track_opened(CHEST, AT, NOW, RESET_MS, 1);
        assert_eq!(
            loot.due(east_of(AT, CHEST_RADIUS_M - 1.0), AWAY_MS, None, 2),
            None,
            "within 80 m: listed"
        );
        assert!(
            loot.due(east_of(AT, CHEST_RADIUS_M + 1.0), AWAY_MS, None, 2)
                .is_some(),
            "beyond: off the list"
        );
        assert_eq!(loot.listed(&CHEST), None);
        assert!(loot.opened(&CHEST), "still locked");
    }

    /// The `m_aoiRadius` of `master_lootcontainer`, m.
    const CHEST_RADIUS_M: f32 = 80.0;

    /// A tracker that lists chest `chest` looted at `AT` at [`NOW`] until `reset_ms`, its
    /// range the `master_lootcontainer` radius and `daily_reset`.
    fn ranged_chest(chest: [u8; RAW_ID_LEN], reset_ms: u64, daily_reset: bool) -> PlayerLoot {
        let mut loot = PlayerLoot::default();
        loot.track_instanced(
            chest,
            LOOT_POI,
            NO_INTERACT_TAG,
            AT,
            NOW,
            reset_ms,
            Some(EntryRange {
                radius_m: CHEST_RADIUS_M,
                daily_reset,
            }),
            1,
        );
        loot
    }

    /// `at` moved `east_m` east.
    fn east_of(at: Position, east_m: f32) -> Position {
        Position {
            x: at.x + east_m,
            ..at
        }
    }

    /// Finding D9 "tracker entries out of range": a chest's entry (radius 80 m) leaves the list
    /// beyond the radius, stays locked, and comes back within it looted at the return with its
    /// reset kept (545 of 560 retail re-adds).
    #[test]
    fn a_ranged_entry_leaves_the_list_beyond_its_radius_and_comes_back_within_it() {
        const CHEST: [u8; RAW_ID_LEN] = [0x3d; RAW_ID_LEN];
        const RESET_MS: u64 = NOW + 3_600_000;
        const FAR_MS: u64 = NOW + 1_000;
        const BACK_MS: u64 = NOW + 30_123;
        let mut loot = ranged_chest(CHEST, RESET_MS, false);
        let near = east_of(AT, CHEST_RADIUS_M - 1.0);
        let far = east_of(AT, CHEST_RADIUS_M + 1.0);
        assert_eq!(
            loot.due(near, FAR_MS, None, 2),
            None,
            "within the radius: listed"
        );
        let gone = loot.due(far, FAR_MS, None, 2).expect("the list changed");
        let MemberState::LootTracker(state) = gone.state else {
            panic!("tracker");
        };
        assert!(state.loot.expect("map").elements.is_empty(), "off the list");
        assert!(loot.opened(&CHEST), "still locked away");
        assert_eq!(
            loot.due(far, FAR_MS + 1, None, 3),
            None,
            "no change while away"
        );
        assert!(loot.due(AT, BACK_MS, None, 3).is_some());
        let entry = loot.listed(&CHEST).expect("listed again");
        assert_eq!(entry.looted_ns, unix_ns(BACK_MS), "looted at the return");
        assert_eq!(entry.reset_ns, unix_ns(RESET_MS), "the same reset");
    }

    /// An entry whose reset passes while its looter is away leaves the tracker without a list
    /// change, and the return does not list it again.
    #[test]
    fn an_away_entry_whose_reset_passes_is_gone() {
        const CHEST: [u8; RAW_ID_LEN] = [0x3e; RAW_ID_LEN];
        const RESET_MS: u64 = NOW + 60_000;
        let mut loot = ranged_chest(CHEST, RESET_MS, false);
        let far = east_of(AT, 2.0 * CHEST_RADIUS_M);
        assert!(loot.due(far, NOW + 1, None, 2).is_some());
        assert_eq!(
            loot.due(far, RESET_MS, None, 3),
            None,
            "the list had it no more"
        );
        assert!(!loot.opened(&CHEST), "the reset frees it");
        assert_eq!(
            loot.due(AT, RESET_MS + 1, None, 3),
            None,
            "not listed again"
        );
        assert_eq!(loot.listed(&CHEST), None);
    }

    /// Finding D10 (12 of 12 retail re-adds of capped entries, `CATACOMBS3` 856.04 s and
    /// 897.39 s: reset 52,067.0 s, then 52,025.0 s after the looted time, each at 03:00 UTC plus
    /// the looted time's sub-second part): an entry that ends at the daily reset comes back
    /// ending whole seconds after the return at that reset.
    #[test]
    fn a_capped_entry_comes_back_ending_whole_seconds_after_the_return() {
        use nw_content::resets::ServerRegion;
        const CHEST: [u8; RAW_ID_LEN] = [0x3f; RAW_ID_LEN];
        /// Sunday 2026-10-25 04:00 UTC, Unix ms: the EU Central reset (05:00 CET).
        const RESET_UNIX_MS: u64 = 1_792_900_800_000;
        /// The sub-second part of the looter's return, ms.
        const BACK_SUBSECOND_MS: u64 = 218;
        /// The return, Unix ms: Saturday 2026-10-24 12:30 UTC and the sub-second part.
        const BACK_UNIX_MS: u64 = 1_792_845_000_000 + BACK_SUBSECOND_MS;
        const NS_PER_SECOND: u64 = 1_000_000_000;
        let clock = ResetClock {
            region: ServerRegion::EuCentral,
        };
        let epoch = crate::server::SERVER_EPOCH_UNIX_MS;
        let mut loot = ranged_chest(CHEST, RESET_UNIX_MS - epoch, true);
        assert!(
            loot.due(east_of(AT, 2.0 * CHEST_RADIUS_M), NOW + 1, Some(clock), 2)
                .is_some()
        );
        assert!(loot.due(AT, BACK_UNIX_MS - epoch, Some(clock), 3).is_some());
        let entry = loot.listed(&CHEST).expect("listed again");
        assert_eq!(
            entry.reset_ns,
            unix_ns(RESET_UNIX_MS + BACK_SUBSECOND_MS - epoch),
            "the reset with the return's sub-second part"
        );
        assert_eq!(
            (entry.reset_ns - entry.looted_ns) % NS_PER_SECOND,
            0,
            "whole seconds after the return"
        );
    }

    /// Inferred: a capped entry that comes back after the daily reset's whole second but
    /// before its own end keeps that end (it does not take the next day's reset).
    #[test]
    fn a_return_within_the_resets_last_second_keeps_the_reset() {
        use nw_content::resets::ServerRegion;
        /// Sunday 2026-10-25 04:00 UTC, Unix ns: the EU Central reset (05:00 CET).
        const RESET_UNIX_NS: u64 = 1_792_900_800_000_000_000;
        /// The kept end and the return, ns after the reset.
        const KEPT_AFTER_NS: u64 = 900_000_000;
        const BACK_AFTER_NS: u64 = 500_000_000;
        let clock = ResetClock {
            region: ServerRegion::EuCentral,
        };
        let kept_ns = RESET_UNIX_NS + KEPT_AFTER_NS;
        assert_eq!(
            renewed_reset(kept_ns, RESET_UNIX_NS + BACK_AFTER_NS, Some(clock)),
            kept_ns
        );
        assert_eq!(
            renewed_reset(kept_ns, RESET_UNIX_NS, None),
            kept_ns,
            "no clock"
        );
    }
}
