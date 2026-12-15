// SPDX-License-Identifier: AGPL-3.0-or-later
//! The bus between `rep-gateway`, `sim` and `world-director` (M4 spec section 6, M5 spec
//! section 5, parent spec section 7.3): every
//! NATS subject and every bus message type is defined here, so both sides agree. Core NATS only,
//! with request/reply for `join`. Bus messages are `postcard` bytes.

pub mod admin;
pub mod client;
pub mod ghost_parts;
pub mod id;
pub mod instance;
pub mod matchmaking;
pub mod message;
pub mod publisher;
pub mod snapshot;
pub mod social;
pub mod subject;
#[cfg(any(test, feature = "test-util"))]
pub mod test_support;

pub use admin::{
    AdminAction, AdminCommand, AdminReply, ITEM_INDEX_PREFIX, RunningEvent, ScriptLog,
    ScriptLogLine,
};
pub use client::{Bus, BusError, Incoming, Subscription};
pub use ghost_parts::{GhostAssembly, ghost_parts};
pub use id::{BusId, BusIdError, MAX_BUS_ID_LEN};
pub use instance::{
    ArenaSeat, EntranceRunNews, GroupAnswer, GroupQuery, InstanceBeat, InstanceCommand,
    InstanceOpened, InstanceRefusal, InstanceReply, InstanceRequest, InstanceStay, PlayerArena,
    RunningInstance, WAR_GAME_MODE, WarInstance, WarInstanceNews,
};
pub use matchmaking::{MatchPlace, QueueCall, QueueJoin, QueueNews, QueueNewsKind};
pub use message::{
    AccountBalances, Admit, AdmitReply, CarriedCommunityGoal, CarriedItem, CarriedLoot,
    CarriedLootRange, CarriedMount, CellTable, ConnectionRef, DYE_CHANNELS, EffectRepeat,
    GHOST_VISIBLE_ITEMS, GatewayOutput, Ghost, GhostItem, GhostMount, GhostName, GhostPosture,
    GhostPvpFlags, GhostSlayer, GhostSlotChange, GhostUpperSlots, Ghosts, HandoffMessage,
    HandoffMotion, HandoffOffer, HandoffReply, Heartbeat, Hit, HomeRecord, HousingItem, InputBatch,
    ItemLookState, ItemPlace, ItemState, Join, JoinCancel, JoinReply, KillCredit, ListVersions,
    LootLimitCount, MAX_BATCH_BYTES, MAX_BUS_MESSAGE_BYTES, MAX_GHOST_BYTES, MISSION_BOARD_ID_LEN,
    MOB_ENTITY_BASE, MOUNT_DYE_LEN, MissionTake, MobGhost, MountMotion, OutputBatch, OwnStream,
    OwnedHome, PlacedCamp, PlayerAbilityCooldown, PlayerActivityCard, PlayerConsumableCooldown,
    PlayerFaction, PlayerGhost, PlayerInventory, PlayerMapMarker, PlayerMapRoute,
    PlayerMasteryPresets, PlayerMounts, PlayerMusic, PlayerProgression, PlayerQuests, PlayerSeason,
    PlayerShopPurchase, PlayerStatusEffect, PlayerTravel, Point, QuestCredit, QuestCreditEvent,
    QuestEvent, QuestFishingStep, QuestRun, QuestTask, RecipeCooldownCount, Release, ReleaseReply,
    ResumeOf, RunnerMotion, SavedLoadout, SimHeartbeat, SimInput, SimSlot, StaffHolds, StoredItem,
    StoredPoint, VitalsAtSave, decode, encode, heartbeat_silence, split_batches,
};
pub use publisher::Publisher;
pub use snapshot::{
    MOB_STATES, SNAPSHOT_PART_ENTITIES, SimSnapshot, SnapMob, SnapPlayer, snapshot_parts,
};
pub use social::ICON_LEN as SOCIAL_ICON_LEN;
pub use social::{
    CoinReply, CoinTransfer, CompanyAnswer, CompanyCreated, GroupEntityDelivery, GroupEntityView,
    GroupFinderEntityDelivery, GroupFinderEntityView, LeaveReason, OwnStateDelivery, PlayerPlace,
    PlayerVitals, RaidEntityDelivery, RaidEntityView, RaidInviteAnswer, RaidSpec, ReportPlace,
    ReportProofAnswer, ReportProofQuery, ReportRefusal, SocialBatch, SocialDeliveries,
    SocialDelivery, SocialFacetKind, SocialHeader, SocialInput, SocialPlayer, SocialStateKind,
    TownProjectAnswer, TownProjectBuff, TownProjectCancel, TownProjectStart, UpkeepAnswer,
    UpkeepPayment,
};
