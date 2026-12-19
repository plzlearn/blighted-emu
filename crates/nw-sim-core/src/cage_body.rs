// SPDX-License-Identifier: AGPL-3.0-or-later
//! The body, control and vital facts of a player that the engine tests of its action lists read
//! ([`crate::cage_runner`]): one home for the sim's runner engine and the replay tool.

use crate::character::{CapsuleShape, capsule_fits};
use crate::equip_load::EquipLoad;
use crate::movement::{Ground, Position};
use crate::traversal::{TRAVERSAL_TEST, TraversalFacts};
use nw_content::status_effects::Control;
use nw_formats::mannequin::{EngineTest, ValueCompare};
use nw_formats::objectstream::lowercase_crc32;
use nw_messages::fishing::FishingState;

/// The control tests. Observed: each test function (`FUN_142bfc7d0`, `FUN_142bfc7a0`,
/// `FUN_142bfc730`, `FUN_142bfc700`, `FUN_142c68640`, `FUN_142c68670`) reads one bit of the
/// input record's control byte (record +8: bits 0 to 5), and the record builder
/// `FUN_142a2e1a0` fills that byte from the status effect component (method 0x208 with the
/// flags 1, 2, 3, 5, 6, 7): sprint, run, walk and dodge are allowed while no effect holds its
/// flag, and silenced and stunned are set while one does. Inferred: the flags are the
/// `NoSprint`, `NoRun`, `NoNav`, `NoDodge`, `Silenced` and `Stunned` columns of the status
/// effect data (same order as the bits and the test names). Unknown: a second source in the
/// same builder (the object of context method 0x58, its methods 0x148 to 0x198) also clears
/// the allowed bits and sets the silenced and stunned bits; this server folds the stun (its
/// effects and the hit reactions) into the allowed bits for it.
const CAN_NAV_TEST: &str = "IfCanNav";
const CAN_RUN_TEST: &str = "IfCanRun";
pub(crate) const CAN_SPRINT_TEST: &str = "IfCanSprint";
const CAN_DODGE_TEST: &str = "IfCanDodge";
const STUNNED_TEST: &str = "IsStunned";
const SILENCED_TEST: &str = "IsSilenced";
const MOUNTED_TEST: &str = "IsMounted";
/// The mount tests (Observed test functions; the names of the rider methods they call are
/// Unknown, so the state each reads is Inferred from the test's name and its use in
/// `playeractions_mount.actionlist`).
/// `IfShouldBeMounted` (`FUN_142c46e90`, rider method 0x158; false with no rider).
const SHOULD_BE_MOUNTED_TEST: &str = "IfShouldBeMounted";
/// `IfTakingTooLongToMount` (`FUN_142c53ee0`, rider method 0x150): one of the summon cancel
/// reasons of the `Disable Mount Summon` branch.
const TAKING_TOO_LONG_TO_MOUNT_TEST: &str = "IfTakingTooLongToMount";
/// `IsMountDashing` (`FUN_142c62950`, rider method 0xa0; false with no rider).
const MOUNT_DASHING_TEST: &str = "IsMountDashing";
/// `IfMountDashToggle` (`FUN_142c3afd0`) and `IfMountSlowWalk` (`FUN_142c3b020`): mount bus
/// requests on the character entity; the player's settings that make the dash key a toggle
/// and the walk key a slow walk (`MountDashToggle` needs both the setting and the dash key).
const MOUNT_DASH_TOGGLE_TEST: &str = "IfMountDashToggle";
const MOUNT_SLOW_WALK_TEST: &str = "IfMountSlowWalk";
/// `IfMountChangeOpen` (`FUN_142c3afa0`): byte +0x27e of the character's UI state component,
/// the mount choice window (6066 sets it on the server).
const MOUNT_CHANGE_OPEN_TEST: &str = "IfMountChangeOpen";
/// `IfMountStamina ComparisonType ComparisonValue` (`FUN_142c3b070`): the mount's stamina
/// (method 0x1b8 of its stamina part) compares with the value; false with no mount.
const MOUNT_STAMINA_TEST: &str = "IfMountStamina";
/// `IfMountType MountTypeId` (`FUN_142c40e50`): the ridden mount's type id (method 0x78)
/// equals the test's; false with no mount. Inferred: the reader turns the type name into the
/// same id as the mount data's `MountType` (compared here by the CRC of the lowercase name).
const MOUNT_TYPE_TEST: &str = "IfMountType";
const MOUNT_TYPE_ATTRIBUTE: &str = "MountTypeId";
/// `IfInGroup` (`FUN_142c29980`): the group component of the character entity.
const IN_GROUP_TEST: &str = "IfInGroup";
/// `IfInWar CheckPvpWar CheckInvasion` (`FUN_142c299b0`): the character takes part in the war
/// that runs (`FUN_145c6a8c0`), and the war is a PvP war (`FUN_145c6a830`) with
/// `CheckPvpWar`, or an invasion (`FUN_145c69bc0`) with `CheckInvasion`.
const IN_WAR_TEST: &str = "IfInWar";
const CHECK_PVP_WAR_ATTRIBUTE: &str = "CheckPvpWar";
const CHECK_INVASION_ATTRIBUTE: &str = "CheckInvasion";
/// `IfInArena` (`FUN_142c24800`): the arena component's methods 8 or 0x10. Inferred: its
/// `isInArena` state (the instance stay).
const IN_ARENA_TEST: &str = "IfInArena";
/// `IfInGameMode GameModeName` (`FUN_142c29900`): with no game mode participant, false; the
/// name `Any` (CRC `0x64f3f7b4` of `any`) asks method 0x80 (in any game mode), any other name
/// method 0x18 with the CRC of its lowercase name.
const IN_GAME_MODE_TEST: &str = "IfInGameMode";
const GAME_MODE_NAME_ATTRIBUTE: &str = "GameModeName";
const ANY_GAME_MODE: &str = "Any";
/// `IfCurrentGamemodeAllowsMounts` (`FUN_142c023a0`): false when a game mode of the
/// character's list bans mounts. Inferred: the open world allows them (the `Mounted` action
/// ends on its `Not`, and retail riders stay mounted); Unknown: the game mode rule, so a
/// player in a game mode is answered as not allowed.
const GAME_MODE_ALLOWS_MOUNTS_TEST: &str = "IfCurrentGamemodeAllowsMounts";
/// `IfP2PTrading` (`FUN_142c411f0`): the trade component's method 0x50; false with none.
const P2P_TRADING_TEST: &str = "IfP2PTrading";
/// `IfIsInHousingPlot` (`FUN_142c30540`): character context method 0x6f0, the housing
/// component's method 8. Inferred: the player is in a house.
const IN_HOUSING_PLOT_TEST: &str = "IfIsInHousingPlot";
/// `IfFastTravelTeleporting` (`FUN_142c0fdf0`) and `IfUnstuckTeleporting` (`FUN_142c5be60`):
/// travel bus requests on the character entity. Inferred: a fast travel channels, an accepted
/// unstuck waits.
const FAST_TRAVEL_TEST: &str = "IfFastTravelTeleporting";
const UNSTUCK_TEST: &str = "IfUnstuckTeleporting";
/// `IfAutoTraverse` (no attributes): the client climbs and vaults on its own. Retail
/// `playeractions_traversal` `Vault`, `Mantle` and `StepUp` take it in place of the jump input,
/// and the client sends the option in 4272 (`SyncIsAutoTraversalEnabled`). Inferred: the test
/// reads that option (its test function is in no sweep function).
const AUTO_TRAVERSE_TEST: &str = "IfAutoTraverse";
/// `IfPlayerIsLoggedOff` (`FUN_142c46d00`). Inferred false: the runner steps only on the
/// input records of a connected client.
const LOGGED_OFF_TEST: &str = "IfPlayerIsLoggedOff";
/// Tests whose test function is `FUN_140294ab0` (`xor al, al; ret`): false in the client too
/// (Observed: slot 18 of their vtables).
const CLIENT_FALSE_TESTS: [&str; 3] = ["IfTeleportPending", "IfSlope", "IfActionStateFlag"];
/// Tests that answer only for the local player: each first asks context method 0x1c0 (the
/// local player test, findings `2026-12-03-cage-engine.md` section 6) and is false without it
/// (Observed: `FUN_142c62730`, `FUN_142c4d5e0`, `FUN_144841600` behind `FUN_142c17cd0`,
/// `FUN_142bf59a0`, `FUN_142c5c570`, `FUN_142c5c5c0`). Inferred: the server is not the local
/// player.
const LOCAL_PLAYER_TESTS: [&str; 6] = [
    "IsInDungeon",
    "IfSpectatorMode",
    "IfFTUE",
    "IfCameraLockTargetInSpellRange",
    "IsEmotePreviewEnabled",
    "IsEmotePreviewStopped",
];
/// `IfGameModeFlag Flag` (`FUN_142c18000`): the game mode participant's method 8 with the flag;
/// false with none. Unknown: the flags of a game mode (`IsInBossFight`,
/// `CancelPendingAbilityCooldownsRequested`, `EnablePlayerToPlayerCollision`); no game mode
/// here sets one.
const GAME_MODE_FLAG_TEST: &str = "IfGameModeFlag";
/// `IfEncumbered`: the bag weighs more than the encumbrance limit times a scale (client text
/// `inv_equipLoadEncumberedTooltip`: encumbered "when the inventory weight limit is exceeded").
/// Client `FUN_142c10d90` reads the attributes `scaleMaxEncumbrance`, `immobilized` and
/// `maxLimit`; `FUN_142c0faf0` gives `immobilized` the global setting `Encumbrance
/// Immobilization Modifier` (`playerbaseattributes.pbadb`: 1.5) in place of the scale 1. Build
/// 25810808 lists give `immobilized true` (35 tests, the attacks a heavier bag stops) or no
/// attribute (2,337 tests); none gives the other two.
const ENCUMBERED_TEST: &str = "IfEncumbered";
const IMMOBILIZED_ATTRIBUTE: &str = "immobilized";
/// The limit scale of a plain `IfEncumbered` (`FUN_142c0b720`: `scaleMaxEncumbrance` 1).
const ENCUMBERED_SCALE: f64 = 1.0;
/// The limit scale of `IfEncumbered immobilized` (`Encumbrance Immobilization Modifier`).
const IMMOBILIZED_SCALE: f64 = 1.5;
/// `HeightToGround ActivationHeight`: the feet are more than `ActivationHeight` metres over the
/// floor under them. Inferred from the attribute's name and the values the lists give it (`Fall`
/// starts past 0.60 and ends at 0.01; 2,784 tests of 0.5 keep abilities on the floor); the
/// client function is Unknown. Observed (live 2026-12-08 10:44:12 UTC, records 720 to 731): the
/// body stepped 0.28 m up onto a ledge and dropped about 0.45 m; the client sprinted on with no
/// `Fall`, ours played `Fall` (2582) for nine records because it answered "off the floor" alone.
pub(crate) const HEIGHT_TO_GROUND_TEST: &str = "HeightToGround";
/// The runner's own form of [`HEIGHT_TO_GROUND_TEST`], of the height the record's move leaves the
/// feet at ([`BodyFacts::height_after_move_m`]): the landing from a jump reads it.
pub(crate) const HEIGHT_AFTER_MOVE_TEST: &str = "HeightToGroundAfterMove";
/// See [`HEIGHT_TO_GROUND_TEST`].
pub(crate) const ACTIVATION_HEIGHT_ATTRIBUTE: &str = "ActivationHeight";
/// `IfWaterDepth WaterDepth Comparison`: the water's depth at the body against a depth class.
const WATER_DEPTH_TEST: &str = "IfWaterDepth";
const WATER_DEPTH_ATTRIBUTE: &str = "WaterDepth";
const COMPARISON_ATTRIBUTE: &str = "Comparison";
/// `IfHealthPercentage Comparison Percentage`: the health as a share of its max (0 to 1).
const HEALTH_TEST: &str = "IfHealthPercentage";
const PERCENTAGE_ATTRIBUTE: &str = "Percentage";
/// `IfStaminaValue ComparisonType ComparisonValue ComparisonValueIsPercentage`: the stamina, or
/// its share of the max when the value is a percentage (Inferred: the lists give such values from
/// 0 to 1, `0.00`).
const STAMINA_TEST: &str = "IfStaminaValue";
const COMPARISON_TYPE_ATTRIBUTE: &str = "ComparisonType";
const COMPARISON_VALUE_ATTRIBUTE: &str = "ComparisonValue";
const VALUE_IS_PERCENTAGE_ATTRIBUTE: &str = "ComparisonValueIsPercentage";
const TRUE_TEXT: &str = "true";
/// `IfDead`, `IfDeathsDoor`: the player is dead, or on death's door.
const DEAD_TEST: &str = "IfDead";
const DEATHS_DOOR_TEST: &str = "IfDeathsDoor";
/// `IfCombatStatus InCombat`: the player is in combat (`true`) or out of it.
const COMBAT_TEST: &str = "IfCombatStatus";
const IN_COMBAT_ATTRIBUTE: &str = "InCombat";
/// `IfAmmoTypeInSlot`: the bow's arrows or the gun's cartridges are in their slot.
const AMMO_IN_SLOT_TEST: &str = "IfAmmoTypeInSlot";
/// `ActionConditionEquipLoadCategory Value` (the reader drops the class prefix): `Fast`,
/// `Normal`, `Slow`, or `Overburdened`.
const EQUIP_LOAD_TEST: &str = "EquipLoadCategory";
const VALUE_ATTRIBUTE: &str = "Value";
/// `CameraCharacterAngle AngleThreshold`: whether the signed angle between camera and body
/// yaw is at least `AngleThreshold` degrees.
const CAMERA_ANGLE_TEST: &str = "CameraCharacterAngle";
const ANGLE_THRESHOLD_ATTRIBUTE: &str = "AngleThreshold";
/// `IfCanBreakReaction StunToBreakout`: whether consecutive hit reactions allow a dodge breakout.
const CAN_BREAK_REACTION_TEST: &str = "IfCanBreakReaction";
const STUN_TO_BREAKOUT_ATTRIBUTE: &str = "StunToBreakout";
/// `IfAmmoLoaded ComparisonAmmoCount ComparisonType` (`FUN_142bed070`): the loaded shots of the
/// active weapon slot (inventory method 0x338) compare with the count; false with no active
/// weapon slot.
const AMMO_LOADED_TEST: &str = "IfAmmoLoaded";
const AMMO_COUNT_ATTRIBUTE: &str = "ComparisonAmmoCount";
/// `IfManaValue ComparisonType ComparisonValue ComparisonValueIsPercentage`: mana or mana share.
const MANA_TEST: &str = "IfManaValue";
/// `IfOnRoad ComparisonType ComparisonValue` (`FUN_142c41000`): the road value at the body's
/// place (`FUN_145c52f40`) compares with the value. Inferred: the road share of the level's
/// road map.
const ON_ROAD_TEST: &str = "IfOnRoad";
/// `IfIsLoadoutOpen`: whether the inventory/loadout screen is open.
const LOADOUT_OPEN_TEST: &str = "IfIsLoadoutOpen";
/// `IfDamaged` and its settings as the client reads them (Observed: the reader `FUN_142c09c90`
/// reads these nine names, any case; the lists' `FailifDamageSettoNoReaction` and
/// `RequireRangedAttack` are names it does not read, so they change nothing).
const DAMAGED_TEST: &str = "IfDamaged";
const REQUIRE_BLOCKED_ATTRIBUTE: &str = "RequireDamageWasBlocked";
const REQUIRE_CRITICAL_ATTRIBUTE: &str = "RequireCriticalHit";
const REQUIRE_DEPLETED_ATTRIBUTE: &str = "RequireDamageDepletedStamina";
const REQUIRE_DEFLECT_ATTRIBUTE: &str = "RequireDeflectDamage";
const FAIL_ON_NO_REACTION_ATTRIBUTE: &str = "FailOnNoReactionDamage";
const IGNORE_DEFLECT_ATTRIBUTE: &str = "IgnoreDeflectDamage";
const REQUIRE_RANGED_ATTRIBUTE: &str = "RequireRanged";
const REQUIRE_HIT_VOLUME_ATTRIBUTE: &str = "RequireHitVolumeName";
/// `IfDamagedByPowerLevel Comparison Value FailOnNoReactionDamage` (Observed reader
/// `FUN_142c0a920`; its `QueryData` is in no player list).
const DAMAGED_POWER_TEST: &str = "IfDamagedByPowerLevel";
/// `IfGritValue RequireGritActive ComparisonType ComparisonValue ComparisonValueIsPercentage`.
const GRIT_TEST: &str = "IfGritValue";
const REQUIRE_GRIT_ACTIVE_ATTRIBUTE: &str = "RequireGritActive";
/// `IfCanResizeCharacterController ResizeType` (`FUN_142bfc760` -> `FUN_14415c800`, Observed):
/// reads a status byte of the body's character controller (`+0x198`, method 0x70); size 0 is
/// bit 4, 1 bit 5, 2 bit 6, 3 bit 7; false with no controller or another size. Inferred: the sizes
/// 0-3 are `Default`, `Crouch`, `Prone`, `Mount` (the four `ResizeType` texts of the lists, in
/// this order), and a bit says that a capsule of that size fits where the body stands.
const CAN_RESIZE_TEST: &str = "IfCanResizeCharacterController";
/// The capsule size of [`CAN_RESIZE_TEST`].
const RESIZE_TYPE_ATTRIBUTE: &str = "ResizeType";
/// `IsRequestingInteraction` (`FUN_142c68570`, Observed): the interaction kind bytes `+0x170` and
/// `+0x171` of the input record (context method 0x70) are not 0 and one is in the test's
/// `<Interactions><Interaction InteractionId="..."/></Interactions>` list. Inferred: the bytes are
/// the kind of the interaction request in the client's input (its body names the kind, and a
/// second time or 0). The test keeps the kind it last passed with (`+0x38`) and is false once
/// when the kind changes to another listed kind with no input of no request between; the runner
/// keeps no state per test, so a direct change from one listed kind to another passes.
const REQUESTING_INTERACTION_TEST: &str = "IsRequestingInteraction";
/// The attribute of one listed interaction of [`REQUESTING_INTERACTION_TEST`].
const INTERACTION_ID_ATTRIBUTE: &str = "InteractionId";
/// The `InteractionUIActions` names and values (Observed: the enum registration
/// `FUN_1435eaa20` of `NewWorld.exe` build 25810808; value 0 is `INVALID`, no request). The
/// server's known request kinds agree (gather 14, crafting 20, loot 28, revive 30, talk 63,
/// dungeon exit 74, cinematic video 81).
const INTERACTION_UI_ACTIONS: [(&str, u8); 86] = [
    ("CyclePermissions", 1),
    ("PickupBuildable", 2),
    ("RepairBuildable", 3),
    ("RemoveRespawn", 4),
    ("ToggleDoor", 5),
    ("UseQuickslot1", 6),
    ("UseQuickslot2", 7),
    ("UseQuickslot3", 8),
    ("UseQuickslot4", 9),
    ("UseQuickslot5", 10),
    ("UseQuickslot6", 11),
    ("SelectStructureAttachment", 12),
    ("SetStructureState", 13),
    ("GatherResource", 14),
    ("GatherWaterResource", 15),
    ("ApplyAllResources", 16),
    ("ApplyResources", 17),
    ("SetSpawnPoint", 18),
    ("Dismantle", 19),
    ("OpenCrafting", 20),
    ("OpenTradingPost", 21),
    ("OpenAttachment", 22),
    ("OpenPrefabRefinery", 23),
    ("OpenGenerator", 24),
    ("OpenTerritoryMarker", 25),
    ("OpenStorage", 26),
    ("OpenContracts", 27),
    ("TakeAll", 28),
    ("ToggleOnOff", 29),
    ("RevivePlayer", 30),
    ("OpenPaint", 31),
    ("OpenLootStorage", 32),
    ("Trigger", 33),
    ("AddTerritoryClaimTime", 34),
    ("OpenInteractScreen", 35),
    ("OpenStartClaimScreen", 36),
    ("UpgradeBuildable", 37),
    ("CancelUpgradeBuildable", 38),
    ("IncreaseStructureSecurityLevel", 39),
    ("DecreaseStructureSecurityLevel", 40),
    ("TakeOverBuildable", 41),
    ("SetStructureSecurityLevel", 42),
    ("StructureDeposit", 43),
    ("StructureWithdraw", 44),
    ("StructureDepositUnequip", 45),
    ("StructureWithdrawEquip", 46),
    ("OpenRead", 47),
    ("ModifyStatusEffect", 48),
    ("SetStructureName", 49),
    ("AddToJournal", 50),
    ("OpenObjectiveProvider", 51),
    ("UseTurret", 52),
    ("InteractWithItemCost", 53),
    ("OpenTerritoryInterface", 54),
    ("OpenTerritoryProgression", 55),
    ("PurchaseClaim", 56),
    ("HousingPurchase", 57),
    ("HousingEnter", 58),
    ("HousingQuickEnter", 59),
    ("HousingExit", 60),
    ("OpenRaidSetup", 61),
    ("OpenTurretSelection", 62),
    ("OpenConversation", 63),
    ("PlayInteractionAnimation", 64),
    ("ObjectiveInteraction", 65),
    ("OpenArenaMenu", 66),
    ("TeleportToOtherSideOfDoor", 67),
    ("UseArenaItem", 68),
    ("InteractWithHousingItem", 69),
    ("OpenInnScreen", 70),
    ("OpenDungeonMenu", 71),
    ("EnterDungeon", 72),
    ("BindToCamp", 73),
    ("ExitDungeon", 74),
    ("OpenSummoningSelection", 76),
    ("OpenMap", 77),
    ("OpenArmory", 78),
    ("OpenCampSkins", 79),
    ("OpenEventShop", 80),
    ("OpenHorseShop", 85),
    ("OpenWolfShop", 86),
    ("OpenLionShop", 87),
    ("PlayCinematicVideo", 81),
    ("InteractTeleporter", 82),
    ("TipPerformers", 83),
    ("EquipGearSet", 84),
];
/// `SpellSpawnLocationState Value` (`FUN_142c8aee0`, Observed): the spell spawn location state of
/// the body's ability component (its method 0x128) equals `Value`; false with no component.
/// The lists write `ActionConditionSpellSpawnLocationState`; the reader drops the class prefix.
const SPELL_SPAWN_STATE_TEST: &str = "SpellSpawnLocationState";
/// `IfVelocity`: compares the body's `(x, y, z)` velocity components.
const VELOCITY_TEST: &str = "IfVelocity";
/// `IfVelocityDirection CompareToCharacterFacing Angle AngleTolerance`: the body moves within
/// `AngleTolerance` degrees of `Angle`, degrees clockwise from the way it faces (else from the
/// camera); false at rest. The player lists use it for the sprint 180 turns (`Angle` 90 with the
/// left key, 270 with the right key) and the mount's moves (`Angle` 0). Inferred from those
/// names and values and the clockwise angles of `IfAnalogInput`: a client function that answers
/// it is Unknown (no function text of the sweep names its attributes). Observed (live
/// 2026-12-08 10:41:54 UTC, a great sword sheathed, strafe lock on, records 371 to 379): with
/// the right key let go and the left key down, the client played `Sprint_RightToLeft_180` while
/// the body still slid right; ours, with no answer, played `Sprint_Start` three records late.
const VELOCITY_DIRECTION_TEST: &str = "IfVelocityDirection";
const COMPARE_TO_FACING_ATTRIBUTE: &str = "CompareToCharacterFacing";
const ANGLE_ATTRIBUTE: &str = "Angle";
const ANGLE_TOLERANCE_ATTRIBUTE: &str = "AngleTolerance";
/// `IfMusicalPerformanceState StateToCheck`: musical performance state (`Unknown` when idle).
const MUSICAL_STATE_TEST: &str = "IfMusicalPerformanceState";
const STATE_TO_CHECK_ATTRIBUTE: &str = "StateToCheck";
const MUSICAL_UNKNOWN_STATE: &str = "Unknown";
/// `IfFishingIsInState StateToCheck`: the newest state of the fishing machine
/// ([`FishingFacts::state`]).
const FISHING_STATE_TEST: &str = "IfFishingIsInState";
/// `HasTool GatheringType`: a tool of the gathering type is in its paperdoll slot. Observed: the
/// fishing list's `Fishing_SubState` is the only player action list test of it, always with
/// `GatheringType="Fishing"`; another type holds for none. Inferred from the test's name and its
/// `GatheringType` attribute (`FUN_142be6730`); the test body is Unknown. Observed (live VM
/// 2026-12-11 15:11:03 UTC, a tester's report of the same day): with no answer the server's
/// `Fishing_SubState` never started, the attack key started the flail's `Attack_Start_Charge`
/// in each cast and reel, and the tester saw a swing in place of the cast.
const HAS_TOOL_TEST: &str = "HasTool";
const GATHERING_TYPE_ATTRIBUTE: &str = "GatheringType";
const FISHING_GATHERING_TYPE: &str = "Fishing";
/// `IfForcingMountWalk IsForced`: whether mount walk is currently forced (`False` normally).
const FORCING_MOUNT_WALK_TEST: &str = "IfForcingMountWalk";
const IS_FORCED_ATTRIBUTE: &str = "IsForced";
const FALSE_TEXT: &str = "false";
/// Full turn in degrees, for wrapping `body_turn_deg` to `[-180, 180]`.
const HALF_TURN_DEG: f32 = 180.0;
const FULL_TURN_DEG: f32 = 360.0;
/// Hundredths of a degree in one degree (`IfDamagedByAngle Tolerance`).
const CENTI_PER_DEGREE: i32 = 100;
/// The depth classes of `IfWaterDepth`, shallowest first (the values of the player lists).
const WATER_DEPTHS: [&str; 3] = ["VeryShallow", "Shallow", "Deep"];
/// The depth class of a swimming body: the deepest (Inferred: a body swims only in deep water).
const SWIM_DEPTH: i32 = 3;
/// The depth class of a dry body: below every class.
const DRY_DEPTH: i32 = 0;

/// The body, control and vital facts of a player for the engine tests ([`BodyFacts::answer`]).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BodyFacts {
    /// Its speed over the ground, hundredths of a metre a second (`MoveSpeed`).
    pub centi_mps: i32,
    /// What its status effects keep it from.
    pub control: Control,
    /// It rides a mount.
    pub mounted: bool,
    /// The weight of its bag as a share of its encumbrance limit; 0 with no limit
    /// ([`ENCUMBERED_TEST`]).
    pub encumbrance: f64,
    /// How far its feet are over the floor under them while it is off the floor and does not
    /// swim, metres; 0 on the floor ([`HEIGHT_TO_GROUND_TEST`]).
    pub height_to_ground_m: f32,
    /// How far its feet will be over the floor once this record has moved it, metres
    /// ([`crate::TrackedBody::feet_after`]); 0 on the floor.
    pub height_after_move_m: f32,
    /// It swims.
    pub swimming: bool,
    /// Its health as a share of its max (0 to 1).
    pub health_share: f64,
    /// It is dead.
    pub dead: bool,
    /// It is on death's door.
    pub deaths_door: bool,
    /// Its stamina.
    pub stamina: f64,
    /// Its stamina as a share of the max.
    pub stamina_share: f64,
    /// It is in combat.
    pub in_combat: bool,
    /// Its weapons need no ammo (the client setting `javelin.enable-ammoless-weapons`):
    /// `IfAmmoTypeInSlot` passes (Inferred from the setting's name).
    pub ammoless: bool,
    /// Its equip load category (`ActionConditionEquipLoadCategory`).
    pub equip_load: EquipLoad,
    /// Clockwise turn of the body from the camera yaw in degrees (`[0, 360)`).
    pub body_turn_deg: f32,
    /// Consecutive hit-reaction count (`IfCanBreakReaction`).
    pub reaction_count: u8,
    /// The shots loaded in the weapon in the hand; `None` with no main-hand option in the hand
    /// (`IfAmmoLoaded`).
    pub ammo_loaded: Option<i32>,
    /// Current mana (`IfManaValue`).
    pub mana: f64,
    /// Current mana as a share of max (0 to 1, `IfManaValue`).
    pub mana_share: f64,
    /// Road share at the body's position (`IfOnRoad`, 0.0 off-road, >0 on-road).
    pub road_share: f64,
    /// Whether the inventory/loadout screen is open (`IfIsLoadoutOpen`).
    pub loadout_open: bool,
    /// Its grit (`IfGritValue`).
    pub grit: GritLevel,
    /// Current velocity vector `[x, y, z]` in m/s (`IfVelocity`, `IfVelocityDirection`).
    pub velocity: [f64; 3],
    /// The yaw of the way it faces, radians, in the camera's yaw frame
    /// ([`crate::character::yaw_axes`]; `IfVelocityDirection`).
    pub facing_yaw: f32,
    /// Its mount.
    pub mount: MountFacts,
    /// Its group, wars, arena and game mode.
    pub belong: Belonging,
    /// It trades with another player (`IfP2PTrading`).
    pub trading: bool,
    /// It is in a house (`IfIsInHousingPlot`).
    pub in_house: bool,
    /// A fast travel channels (`IfFastTravelTeleporting`).
    pub fast_travel: bool,
    /// An accepted unstuck waits (`IfUnstuckTeleporting`).
    pub unstuck: bool,
    /// Its client climbs and vaults on its own (`IfAutoTraverse`, message 4272).
    pub auto_traverse: bool,
    /// The raycast state of the newest ability's spell place (`SpellSpawnLocationState`).
    pub spell_spawn: SpellSpawnState,
    /// The capsule sizes that fit where it stands (`IfCanResizeCharacterController`).
    pub controller_fits: ControllerFits,
    /// The obstacles ahead of it that it may climb (`IfTraversal`).
    pub traversal: TraversalFacts,
    /// The `InteractionUIActions` kind of the interaction request in its newest input; `None`
    /// with no request (`IsRequestingInteraction`).
    pub interaction_request: Option<u8>,
    /// Its fishing.
    pub fishing: FishingFacts,
}

/// The fishing facts of a player for its fishing tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FishingFacts {
    /// The newest state of its fishing machine (`IfFishingIsInState`).
    pub state: FishingState,
    /// A fishing pole is in its fishing slot (`HasTool GatheringType="Fishing"`).
    pub pole: bool,
}

impl Default for FishingFacts {
    /// No pole out and none worn: `FishingUnequipped`, the state of a player who does not fish.
    fn default() -> Self {
        Self {
            state: FishingState::FishingUnequipped,
            pole: false,
        }
    }
}

/// The character controller capsule sizes that fit where a body stands: the status bits 4-7 of
/// its controller (`FUN_14415c800`). Each field is named by its `ResizeType` text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ControllerFits {
    /// The standing capsule fits (`Default`, bit 4).
    pub default: bool,
    /// The crouch capsule fits (`Crouch`, bit 5).
    pub crouch: bool,
    /// The prone capsule fits (`Prone`, bit 6).
    pub prone: bool,
    /// The mount capsule fits (`Mount`, bit 7).
    pub mount: bool,
}

impl ControllerFits {
    /// The sizes that fit a body whose feet stand at `feet` on `ground` ([`capsule_fits`], in
    /// the client's `ResizeType` order).
    #[must_use]
    pub fn at(ground: &(impl Ground + ?Sized), feet: Position) -> Self {
        let [default, crouch, prone, mount] =
            CapsuleShape::ALL.map(|shape| capsule_fits(ground, feet, shape));
        Self {
            default,
            crouch,
            prone,
            mount,
        }
    }

    /// Its answer to [`CAN_RESIZE_TEST`]: the bit of the size; false for a size it does not name.
    fn holds(self, test: &EngineTest) -> bool {
        let Some(size) = test.attribute(RESIZE_TYPE_ATTRIBUTE) else {
            return false;
        };
        [
            ("Default", self.default),
            ("Crouch", self.crouch),
            ("Prone", self.prone),
            ("Mount", self.mount),
        ]
        .into_iter()
        .find(|(name, _)| size.eq_ignore_ascii_case(name))
        .is_some_and(|(_, fits)| fits)
    }
}

/// The raycast state of an ability's spell place. The names are the `Value` texts of
/// `SpellSpawnLocationState` in the player action lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SpellSpawnState {
    /// No raycast placed the spell yet (`RaycastNone`).
    #[default]
    None,
    /// The raycast placed the spell (`RaycastPassed`).
    Passed,
    /// The raycast found no place for the spell (`RaycastFailed`).
    Failed,
}

impl SpellSpawnState {
    /// Its `Value` text in the action lists.
    const fn name(self) -> &'static str {
        match self {
            Self::None => "RaycastNone",
            Self::Passed => "RaycastPassed",
            Self::Failed => "RaycastFailed",
        }
    }

    /// The `SpellSpawnLocationState` test `test` with this state; `None` for another test.
    #[must_use]
    pub fn answer(self, test: &EngineTest) -> Option<bool> {
        (test.name == SPELL_SPAWN_STATE_TEST).then(|| self.holds(test))
    }

    /// The state `Value` of the `SpellSpawnLocationState` test `test` is this state.
    fn holds(self, test: &EngineTest) -> bool {
        test.attribute(VALUE_ATTRIBUTE)
            .is_some_and(|value| value.eq_ignore_ascii_case(self.name()))
    }
}

/// The mount facts of a player for its mount tests.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MountFacts {
    /// It rides.
    pub riding: bool,
    /// It rides, or the server authorized its summon (`IfShouldBeMounted`).
    pub should_ride: bool,
    /// Its summon passed the end of its window (`IfTakingTooLongToMount`).
    pub summon_overdue: bool,
    /// The mount dashes.
    pub dashing: bool,
    /// The dash key toggles the dash (setting 6268).
    pub dash_toggle: bool,
    /// The walk key gives the slow walk (setting 6271).
    pub slow_walk: bool,
    /// The mount choice window is open (6066).
    pub changing_mount: bool,
    /// The mount's stamina.
    pub stamina: f64,
    /// The CRC of the lowercase type name of the ridden mount (`MountType`).
    pub type_crc: Option<u32>,
}

/// What a player belongs to for the group, war, arena and game mode tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Belonging {
    /// It is in a group.
    pub group: bool,
    /// It takes part in the PvP war this sim runs.
    pub pvp_war: bool,
    /// It takes part in the invasion this sim runs.
    pub invasion: bool,
    /// It is in an instance (`isInArena`).
    pub arena: bool,
    /// The CRC of the lowercase name of its game mode (`Duel`, `Arena3v3`, `OutpostRush`,
    /// `CaptureTheFlag`).
    pub game_mode_crc: Option<u32>,
}

impl BodyFacts {
    /// Its speed compares with `centi_mps` as `compare` says (`MoveSpeed`).
    #[must_use]
    pub const fn moves(&self, centi_mps: i32, compare: ValueCompare) -> bool {
        compare.holds(self.centi_mps, centi_mps)
    }

    /// Its answer to the engine test `test`; `None` for a test of no body, control or vital fact.
    #[must_use]
    pub fn answer(&self, test: &EngineTest) -> Option<bool> {
        let control = self.control;
        Some(match test.name.as_str() {
            HEALTH_TEST => compare_value(
                test,
                COMPARISON_ATTRIBUTE,
                PERCENTAGE_ATTRIBUTE,
                self.health_share,
            ),
            STAMINA_TEST => {
                let share = test
                    .attribute(VALUE_IS_PERCENTAGE_ATTRIBUTE)
                    .is_some_and(|value| value.eq_ignore_ascii_case(TRUE_TEXT));
                compare_value(
                    test,
                    COMPARISON_TYPE_ATTRIBUTE,
                    COMPARISON_VALUE_ATTRIBUTE,
                    if share {
                        self.stamina_share
                    } else {
                        self.stamina
                    },
                )
            }
            DEAD_TEST => self.dead,
            DEATHS_DOOR_TEST => self.deaths_door,
            COMBAT_TEST => {
                test.attribute(IN_COMBAT_ATTRIBUTE)
                    .is_some_and(|value| value.eq_ignore_ascii_case(TRUE_TEXT))
                    == self.in_combat
            }
            AMMO_IN_SLOT_TEST => self.ammoless,
            CAN_NAV_TEST => !control.no_nav && !control.stunned,
            CAN_RUN_TEST => !control.no_run && !control.stunned,
            CAN_SPRINT_TEST => !control.no_sprint && !control.stunned,
            CAN_DODGE_TEST => control.may_dodge(),
            STUNNED_TEST => control.stunned,
            SILENCED_TEST => control.silenced,
            MOUNTED_TEST => self.mounted,
            ENCUMBERED_TEST => {
                let immobilized = test
                    .attribute(IMMOBILIZED_ATTRIBUTE)
                    .is_some_and(|value| value.eq_ignore_ascii_case(TRUE_TEXT));
                let scale = if immobilized {
                    IMMOBILIZED_SCALE
                } else {
                    ENCUMBERED_SCALE
                };
                self.encumbrance > scale
            }
            HEIGHT_TO_GROUND_TEST => test
                .attribute(ACTIVATION_HEIGHT_ATTRIBUTE)
                .and_then(|value| value.trim().parse::<f32>().ok())
                .is_some_and(|height| self.height_to_ground_m > height),
            HEIGHT_AFTER_MOVE_TEST => test
                .attribute(ACTIVATION_HEIGHT_ATTRIBUTE)
                .and_then(|value| value.trim().parse::<f32>().ok())
                .is_some_and(|height| self.height_after_move_m > height),
            WATER_DEPTH_TEST => water_depth_holds(test, self.swimming),
            EQUIP_LOAD_TEST => equip_load_matches(test, self.equip_load),
            CAMERA_ANGLE_TEST => camera_angle_holds(test, self.body_turn_deg),
            CAN_BREAK_REACTION_TEST => can_break_reaction(test, self.reaction_count),
            AMMO_LOADED_TEST => self.ammo_loaded.is_some_and(|loaded| {
                compare_value(
                    test,
                    COMPARISON_TYPE_ATTRIBUTE,
                    AMMO_COUNT_ATTRIBUTE,
                    f64::from(loaded),
                )
            }),
            MANA_TEST => {
                let share = test
                    .attribute(VALUE_IS_PERCENTAGE_ATTRIBUTE)
                    .is_some_and(|value| value.eq_ignore_ascii_case(TRUE_TEXT));
                compare_value(
                    test,
                    COMPARISON_TYPE_ATTRIBUTE,
                    COMPARISON_VALUE_ATTRIBUTE,
                    if share { self.mana_share } else { self.mana },
                )
            }
            ON_ROAD_TEST => compare_value(
                test,
                COMPARISON_TYPE_ATTRIBUTE,
                COMPARISON_VALUE_ATTRIBUTE,
                self.road_share,
            ),
            LOADOUT_OPEN_TEST => self.loadout_open,
            GRIT_TEST => self.grit.holds(test),
            VELOCITY_TEST => velocity_holds(test, self.velocity),
            VELOCITY_DIRECTION_TEST => {
                velocity_direction_holds(test, self.velocity, self.facing_yaw, self.body_turn_deg)
            }
            CAN_RESIZE_TEST => self.controller_fits.holds(test),
            TRAVERSAL_TEST => self.traversal.holds(test),
            REQUESTING_INTERACTION_TEST => self.requests_listed_interaction(test),
            SPELL_SPAWN_STATE_TEST => self.spell_spawn.holds(test),
            MUSICAL_STATE_TEST => test
                .attribute(STATE_TO_CHECK_ATTRIBUTE)
                .is_some_and(|state| state.eq_ignore_ascii_case(MUSICAL_UNKNOWN_STATE)),
            FISHING_STATE_TEST => test
                .attribute(STATE_TO_CHECK_ATTRIBUTE)
                .is_some_and(|state| state.eq_ignore_ascii_case(self.fishing.state.name())),
            HAS_TOOL_TEST => {
                self.fishing.pole
                    && test
                        .attribute(GATHERING_TYPE_ATTRIBUTE)
                        .is_some_and(|kind| kind.eq_ignore_ascii_case(FISHING_GATHERING_TYPE))
            }
            FORCING_MOUNT_WALK_TEST => test
                .attribute(IS_FORCED_ATTRIBUTE)
                .is_some_and(|value| value.eq_ignore_ascii_case(FALSE_TEXT)),
            _ => {
                return self
                    .belonging_answer(test)
                    .or_else(|| self.mount.answer(test));
            }
        })
    }

    /// Its answer to [`REQUESTING_INTERACTION_TEST`]: its request kind is one the test lists.
    fn requests_listed_interaction(&self, test: &EngineTest) -> bool {
        let Some(kind) = self.interaction_request else {
            return false;
        };
        test.attributes
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(INTERACTION_ID_ATTRIBUTE))
            .filter_map(|(_, name)| {
                INTERACTION_UI_ACTIONS
                    .iter()
                    .find(|(own, _)| own.eq_ignore_ascii_case(name))
            })
            .any(|&(_, value)| value == kind)
    }

    /// Its answer to a group, war, arena, game mode, trade, house, travel or client-only test.
    fn belonging_answer(&self, test: &EngineTest) -> Option<bool> {
        let belong = self.belong;
        let name = test.name.as_str();
        Some(match name {
            IN_GROUP_TEST => belong.group,
            IN_WAR_TEST => {
                (is_true(test, CHECK_PVP_WAR_ATTRIBUTE) && belong.pvp_war)
                    || (is_true(test, CHECK_INVASION_ATTRIBUTE) && belong.invasion)
            }
            IN_ARENA_TEST => belong.arena,
            IN_GAME_MODE_TEST => match test.attribute(GAME_MODE_NAME_ATTRIBUTE) {
                Some(mode) if mode.eq_ignore_ascii_case(ANY_GAME_MODE) => {
                    belong.game_mode_crc.is_some()
                }
                Some(mode) => belong.game_mode_crc == Some(lowercase_crc32(mode)),
                None => false,
            },
            GAME_MODE_ALLOWS_MOUNTS_TEST => belong.game_mode_crc.is_none(),
            P2P_TRADING_TEST => self.trading,
            IN_HOUSING_PLOT_TEST => self.in_house,
            FAST_TRAVEL_TEST => self.fast_travel,
            UNSTUCK_TEST => self.unstuck,
            AUTO_TRAVERSE_TEST => self.auto_traverse,
            LOGGED_OFF_TEST | GAME_MODE_FLAG_TEST => false,
            _ if CLIENT_FALSE_TESTS.contains(&name) || LOCAL_PLAYER_TESTS.contains(&name) => false,
            _ => return None,
        })
    }
}

impl MountFacts {
    /// Its answer to a mount test; `None` for another test.
    fn answer(&self, test: &EngineTest) -> Option<bool> {
        Some(match test.name.as_str() {
            SHOULD_BE_MOUNTED_TEST => self.should_ride,
            TAKING_TOO_LONG_TO_MOUNT_TEST => self.summon_overdue,
            MOUNT_DASHING_TEST => self.dashing,
            MOUNT_DASH_TOGGLE_TEST => self.dash_toggle,
            MOUNT_SLOW_WALK_TEST => self.slow_walk,
            MOUNT_CHANGE_OPEN_TEST => self.changing_mount,
            MOUNT_STAMINA_TEST => {
                self.riding
                    && compare_value(
                        test,
                        COMPARISON_TYPE_ATTRIBUTE,
                        COMPARISON_VALUE_ATTRIBUTE,
                        self.stamina,
                    )
            }
            MOUNT_TYPE_TEST => self.type_crc.is_some_and(|own| {
                test.attribute(MOUNT_TYPE_ATTRIBUTE)
                    .is_some_and(|name| lowercase_crc32(name) == own)
            }),
            _ => return None,
        })
    }
}

/// Whether the test's attribute `key` is `true`, any case.
fn is_true(test: &EngineTest, key: &str) -> bool {
    test.attribute(key)
        .is_some_and(|value| value.eq_ignore_ascii_case(TRUE_TEXT))
}

/// The grit of a character (`GritComponent` of `slices/player.dynamicslice`): on while an attack
/// that turns it on plays (`ActivateGrit`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GritLevel {
    /// It is on.
    pub active: bool,
    /// Its value.
    pub value: f64,
    /// Its max (`m_initMax`).
    pub max: f64,
}

impl GritLevel {
    /// `IfGritValue`: grit on when the test requires it, and its value (or its share of the max
    /// with `ComparisonValueIsPercentage`) compares so.
    fn holds(self, test: &EngineTest) -> bool {
        let required = test
            .attribute(REQUIRE_GRIT_ACTIVE_ATTRIBUTE)
            .is_some_and(|value| value.eq_ignore_ascii_case(TRUE_TEXT));
        if required && !self.active {
            return false;
        }
        let share = test
            .attribute(VALUE_IS_PERCENTAGE_ATTRIBUTE)
            .is_some_and(|value| value.eq_ignore_ascii_case(TRUE_TEXT));
        let value = if share {
            if self.max > 0.0 {
                self.value / self.max
            } else {
                0.0
            }
        } else {
            self.value
        };
        compare_value(
            test,
            COMPARISON_TYPE_ATTRIBUTE,
            COMPARISON_VALUE_ATTRIBUTE,
            value,
        )
    }
}

/// One hit the character took, as the damage tests of its lists read it (`IfDamaged`,
/// `IfDamagedByPowerLevel`, `IfDamagedByAngle`). It stays until an action's `ClearDamaged` takes
/// it or a newer hit takes its place (Inferred from the lists: each action that a hit starts picks
/// its fragment and then clears the hit, as their comments say).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Damage {
    /// The hit's power level.
    pub power_level: u32,
    /// A block met it.
    pub blocked: bool,
    /// It took the blocker's last stamina (a guard break).
    pub depleted_stamina: bool,
    /// It was deflected.
    pub deflected: bool,
    /// It was a critical hit.
    pub critical: bool,
    /// It came from a ranged attack.
    pub ranged: bool,
    /// It plays no reaction: the character's grit took it (`GritComponent`
    /// `m_setNoReactionWhenActive` true) or the hit has no reaction.
    pub no_reaction: bool,
    /// The hit volume it struck (`Head`), any case.
    pub hit_volume: Option<String>,
    /// The side it came from: degrees clockwise of the character's facing, -180 to 180.
    pub angle_deg: f32,
    /// Its stun, ms (the damage row's `HitStun`, [`nw_content::player_attacks::hit_stun_ms`]);
    /// 0 for none. A hit reaction's fragment ends at it
    /// ([`nw_content::player_abilities::FragmentEnd::Stunned`]).
    pub stun_ms: u64,
}

impl Damage {
    /// The answer of the hit `damage` (`None`: no hit) to a damage test: false for each with no
    /// hit; `None` for another test.
    #[must_use]
    pub fn answer_of(damage: Option<&Self>, test: &EngineTest) -> Option<bool> {
        match damage {
            Some(damage) => damage.answer(test),
            None => [DAMAGED_TEST, DAMAGED_POWER_TEST]
                .contains(&test.name.as_str())
                .then_some(false),
        }
    }

    /// Its answer to a damage test (`IfDamaged`, `IfDamagedByPowerLevel`); `None` for another
    /// test. Each `Require...` setting that is true asks for its fact; one that is false asks
    /// nothing (Inferred from the lists: `Reaction` writes `Not IfDamaged RequireDamageWasBlocked`
    /// for an unblocked hit).
    #[must_use]
    pub fn answer(&self, test: &EngineTest) -> Option<bool> {
        let on = |key: &str| {
            test.attribute(key)
                .is_some_and(|value| value.eq_ignore_ascii_case(TRUE_TEXT))
        };
        let reacts = !on(FAIL_ON_NO_REACTION_ATTRIBUTE) || !self.no_reaction;
        Some(match test.name.as_str() {
            DAMAGED_TEST => {
                let volume = test
                    .attribute(REQUIRE_HIT_VOLUME_ATTRIBUTE)
                    .filter(|name| !name.is_empty());
                reacts
                    && (!on(REQUIRE_BLOCKED_ATTRIBUTE) || self.blocked)
                    && (!on(REQUIRE_CRITICAL_ATTRIBUTE) || self.critical)
                    && (!on(REQUIRE_DEPLETED_ATTRIBUTE) || self.depleted_stamina)
                    && (!on(REQUIRE_DEFLECT_ATTRIBUTE) || self.deflected)
                    && (!on(IGNORE_DEFLECT_ATTRIBUTE) || !self.deflected)
                    && (!on(REQUIRE_RANGED_ATTRIBUTE) || self.ranged)
                    && volume.is_none_or(|volume| {
                        self.hit_volume
                            .as_deref()
                            .is_some_and(|own| own.eq_ignore_ascii_case(volume))
                    })
            }
            DAMAGED_POWER_TEST => {
                let level = test
                    .attribute(VALUE_ATTRIBUTE)
                    .and_then(|value| value.trim().parse::<i32>().ok())
                    .unwrap_or_default();
                reacts
                    && ValueCompare::of(test.attribute(COMPARISON_ATTRIBUTE))
                        .holds(i32::try_from(self.power_level).unwrap_or(i32::MAX), level)
            }
            _ => return None,
        })
    }

    /// `IfDamagedByAngle Min Max Tolerance`: it came from between `min_deg` and `max_deg`, each
    /// widened by `tolerance_centi_deg` hundredths of a degree.
    #[must_use]
    pub fn from_side(&self, min_deg: i32, max_deg: i32, tolerance_centi_deg: i32) -> bool {
        // Hundredths of a degree within one turn.
        let angle = (self.angle_deg * CENTI_PER_DEGREE as f32).round() as i32;
        let centi = |deg: i32| deg.saturating_mul(CENTI_PER_DEGREE);
        (centi(min_deg) - tolerance_centi_deg..=centi(max_deg) + tolerance_centi_deg)
            .contains(&angle)
    }
}

/// Whether `value` compares with the test's number (attribute `number`) as its comparison
/// (attribute `comparison`) says; false without a number. Observed (the client's value tests,
/// slot 18 of each test's vtable: `IfStaminaValue` `FUN_142c4d6c0`, `IfManaValue`
/// `FUN_142c36250`, `IfHealthPercentage` `FUN_142c24650`, `IfOnRoad` `FUN_142c41000`,
/// `IfMountStamina` `FUN_142c3b070`, `IfGritValue` `FUN_142c1daf0`): each compares in `f32`
/// within [`f32::EPSILON`] (`DAT_147f41070`): `Equal` is `|value - number| <= eps`, `LessThan`
/// `value < number - eps`, `LessThanOrEqual` `value < number + eps`, `GreaterThan`
/// `number + eps < value`, `GreaterThanOrEqual` `number - eps < value` (the `Equal` of
/// `IfHealthPercentage` leaves out its two bounds: no other value differs). So a stamina share
/// of 0.999999 is not `Equal 1.00`, and a share of 0.004 is not `LessThanOrEqual 0.00`.
/// `IfAmmoLoaded` (`FUN_142bed070`) compares whole counts, which this rule compares the same.
fn compare_value(test: &EngineTest, comparison: &str, number: &str, value: f64) -> bool {
    let Some(limit) = test
        .attribute(number)
        .and_then(|limit| limit.trim().parse::<f32>().ok())
    else {
        return false;
    };
    // The client's values are `f32`.
    let value = value as f32;
    match ValueCompare::of(test.attribute(comparison)) {
        ValueCompare::Equal => (value - limit).abs() <= f32::EPSILON,
        ValueCompare::Below => value < limit - f32::EPSILON,
        ValueCompare::AtMost => value < limit + f32::EPSILON,
        ValueCompare::Above => limit + f32::EPSILON < value,
        ValueCompare::AtLeast => limit - f32::EPSILON < value,
    }
}

/// `IfWaterDepth`: the body's depth class (deep while it swims, none on dry land) compares with
/// the test's class as its `Comparison` says.
fn water_depth_holds(test: &EngineTest, swimming: bool) -> bool {
    let Some(class) = test.attribute(WATER_DEPTH_ATTRIBUTE).and_then(|depth| {
        WATER_DEPTHS
            .iter()
            .position(|own| own.eq_ignore_ascii_case(depth))
    }) else {
        return false;
    };
    let body = if swimming { SWIM_DEPTH } else { DRY_DEPTH };
    // A class's place in the list, from 1.
    let class = i32::try_from(class + 1).unwrap_or(i32::MAX);
    ValueCompare::of(test.attribute(COMPARISON_ATTRIBUTE)).holds(body, class)
}

/// `ActionConditionEquipLoadCategory Value`: `Fast`, `Normal`, `Slow`, `Overburdened`.
fn equip_load_matches(test: &EngineTest, load: EquipLoad) -> bool {
    let Some(value) = test.attribute(VALUE_ATTRIBUTE) else {
        return false;
    };
    let name = match load {
        EquipLoad::Fast => "Fast",
        EquipLoad::Normal => "Normal",
        EquipLoad::Slow => "Slow",
        EquipLoad::Overburdened => "Overburdened",
    };
    value.eq_ignore_ascii_case(name)
}

/// `CameraCharacterAngle AngleThreshold`: true when `|wrapped_turn_deg| >= AngleThreshold`.
fn camera_angle_holds(test: &EngineTest, body_turn_deg: f32) -> bool {
    let Some(threshold) = test
        .attribute(ANGLE_THRESHOLD_ATTRIBUTE)
        .and_then(|value| value.trim().parse::<f32>().ok())
    else {
        return false;
    };
    wrapped_deg(body_turn_deg).abs() >= threshold
}

/// `deg` wrapped into `(-180, 180]`.
fn wrapped_deg(deg: f32) -> f32 {
    let delta = deg.rem_euclid(FULL_TURN_DEG);
    if delta > HALF_TURN_DEG {
        delta - FULL_TURN_DEG
    } else {
        delta
    }
}

/// [`VELOCITY_DIRECTION_TEST`] of a body that moves at `velocity`, faces yaw `facing_yaw` and is
/// turned `body_turn_deg` clockwise of the camera.
fn velocity_direction_holds(
    test: &EngineTest,
    velocity: [f64; 3],
    facing_yaw: f32,
    body_turn_deg: f32,
) -> bool {
    let degrees = |key| {
        test.attribute(key)
            .and_then(|value| value.trim().parse::<f32>().ok())
    };
    let (Some(angle), Some(tolerance)) =
        (degrees(ANGLE_ATTRIBUTE), degrees(ANGLE_TOLERANCE_ATTRIBUTE))
    else {
        return false;
    };
    let [x, y, _] = velocity.map(|part| part as f32);
    if x.hypot(y) <= f32::EPSILON {
        return false;
    }
    // The forward of yaw `a` is `(-sin a, cos a)` ([`crate::character::yaw_axes`]), so the way
    // `(x, y)` has the yaw `atan2(-x, y)`; a yaw grows anticlockwise.
    let way_yaw = (-x).atan2(y);
    let from_facing = (facing_yaw - way_yaw).to_degrees();
    let to_facing = test
        .attribute(COMPARE_TO_FACING_ATTRIBUTE)
        .is_some_and(|value| value.eq_ignore_ascii_case(TRUE_TEXT));
    let clockwise = if to_facing {
        from_facing
    } else {
        from_facing + body_turn_deg
    };
    wrapped_deg(clockwise - angle).abs() <= tolerance
}

/// `IfCanBreakReaction StunToBreakout`: true when `reaction_count >= StunToBreakout`.
fn can_break_reaction(test: &EngineTest, reaction_count: u8) -> bool {
    let Some(needed) = test
        .attribute(STUN_TO_BREAKOUT_ATTRIBUTE)
        .and_then(|value| value.trim().parse::<u8>().ok())
    else {
        return false;
    };
    reaction_count >= needed
}

/// `IfVelocity`: checks each enabled axis (`CheckXVelocity`, `CheckYVelocity`,
/// `CheckZVelocity` / `CheckZVelocty`).
fn velocity_holds(test: &EngineTest, velocity: [f64; 3]) -> bool {
    let axes = [
        (
            "CheckXVelocity",
            None,
            "XComparisonType",
            "XVelocity",
            velocity[0],
        ),
        (
            "CheckYVelocity",
            None,
            "YComparisonType",
            "YVelocity",
            velocity[1],
        ),
        (
            "CheckZVelocity",
            Some("CheckZVelocty"),
            "ZComparisonType",
            "ZVelocity",
            velocity[2],
        ),
    ];
    let mut checked_any = false;
    for (flag, alt_flag, cmp_attr, val_attr, actual) in axes {
        let on = test
            .attribute(flag)
            .or_else(|| alt_flag.and_then(|a| test.attribute(a)))
            .is_some_and(|v| v.eq_ignore_ascii_case(TRUE_TEXT));
        if !on {
            continue;
        }
        checked_any = true;
        if !compare_value(test, cmp_attr, val_attr, actual) {
            return false;
        }
    }
    checked_any
}

#[cfg(test)]
mod tests {
    use super::*;

    fn depth(depth: &str, comparison: &str) -> EngineTest {
        EngineTest {
            name: WATER_DEPTH_TEST.to_owned(),
            attributes: vec![
                (WATER_DEPTH_ATTRIBUTE.to_owned(), depth.to_owned()),
                (COMPARISON_ATTRIBUTE.to_owned(), comparison.to_owned()),
            ],
        }
    }

    #[test]
    fn the_vital_tests_compare_the_health_share_and_the_stamina() {
        let test = |name: &str, attributes: &[(&str, &str)]| EngineTest {
            name: name.to_owned(),
            attributes: attributes
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        };
        let body = BodyFacts {
            health_share: 0.4,
            stamina: 30.0,
            stamina_share: 0.3,
            ..BodyFacts::default()
        };
        let low = test(
            HEALTH_TEST,
            &[
                (COMPARISON_ATTRIBUTE, "LessThan"),
                (PERCENTAGE_ATTRIBUTE, "0.5"),
            ],
        );
        assert_eq!(body.answer(&low), Some(true));
        let some_stamina = test(
            STAMINA_TEST,
            &[
                (COMPARISON_TYPE_ATTRIBUTE, "GreaterThan"),
                (COMPARISON_VALUE_ATTRIBUTE, "0.0"),
                (VALUE_IS_PERCENTAGE_ATTRIBUTE, "false"),
            ],
        );
        assert_eq!(body.answer(&some_stamina), Some(true));
        let half = test(
            STAMINA_TEST,
            &[
                (COMPARISON_TYPE_ATTRIBUTE, "GreaterThanOrEqual"),
                (COMPARISON_VALUE_ATTRIBUTE, "0.5"),
                (VALUE_IS_PERCENTAGE_ATTRIBUTE, "true"),
            ],
        );
        assert_eq!(body.answer(&half), Some(false), "30 % of the max");
        assert_eq!(body.answer(&test("IfSomethingElse", &[])), None);
    }

    /// `Exhausted` (`playeractions_global.actionlist`) starts on `IfStaminaValue LessThanOrEqual
    /// 0.00` and ends on `Equal 1.00`, both shares; the client compares in `f32` within
    /// [`f32::EPSILON`] ([`compare_value`]): only a full share ends it, only an empty one starts
    /// it.
    #[test]
    fn a_stamina_share_compares_within_the_client_s_epsilon() {
        const NEAR_FULL: f64 = 0.999_999;
        const NEAR_EMPTY: f64 = 0.004;
        let share_test = |comparison: &str, value: &str| {
            engine_test(
                STAMINA_TEST,
                &[
                    (COMPARISON_TYPE_ATTRIBUTE, comparison),
                    (COMPARISON_VALUE_ATTRIBUTE, value),
                    (VALUE_IS_PERCENTAGE_ATTRIBUTE, "true"),
                ],
            )
        };
        let full = share_test("Equal", "1.00");
        let empty = share_test("LessThanOrEqual", "0.00");
        let at = |stamina_share: f64| BodyFacts {
            stamina_share,
            ..BodyFacts::default()
        };
        assert_eq!(at(1.0).answer(&full), Some(true));
        assert_eq!(at(NEAR_FULL).answer(&full), Some(false), "not full yet");
        assert_eq!(at(0.0).answer(&empty), Some(true));
        assert_eq!(at(NEAR_EMPTY).answer(&empty), Some(false), "not empty");
        let above_half = share_test("GreaterThan", "0.5");
        assert_eq!(
            at(0.5).answer(&above_half),
            Some(false),
            "a bound is not above"
        );
        assert_eq!(
            at(0.5).answer(&share_test("GreaterThanOrEqual", "0.5")),
            Some(true)
        );
        assert_eq!(at(0.5).answer(&share_test("LessThan", "0.5")), Some(false));
    }

    fn engine_test(name: &str, attributes: &[(&str, &str)]) -> EngineTest {
        EngineTest {
            name: name.to_owned(),
            attributes: attributes
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    /// The damage tests of `Reaction`, `UpperBodyReaction` and the reaction table
    /// (`playeractions_reaction.actionlist`, `playerreactiontableharness.actionlist`).
    #[test]
    fn a_hit_answers_the_damage_tests_as_its_settings_ask() {
        let guard_break = Damage {
            power_level: 2,
            blocked: true,
            depleted_stamina: true,
            ..Damage::default()
        };
        let blocked = engine_test(DAMAGED_TEST, &[(REQUIRE_BLOCKED_ATTRIBUTE, "true")]);
        let broke = engine_test(
            DAMAGED_TEST,
            &[
                (REQUIRE_BLOCKED_ATTRIBUTE, "false"),
                (REQUIRE_DEPLETED_ATTRIBUTE, "true"),
            ],
        );
        assert_eq!(guard_break.answer(&blocked), Some(true));
        assert_eq!(guard_break.answer(&broke), Some(true), "false asks nothing");
        let plain = Damage {
            power_level: 2,
            ..Damage::default()
        };
        assert_eq!(plain.answer(&blocked), Some(false));
        let stagger = engine_test(
            DAMAGED_POWER_TEST,
            &[(COMPARISON_ATTRIBUTE, "LessThan"), (VALUE_ATTRIBUTE, "4")],
        );
        assert_eq!(plain.answer(&stagger), Some(true));
        let reacting = engine_test(
            DAMAGED_POWER_TEST,
            &[
                (COMPARISON_ATTRIBUTE, "GreaterThanOrEqual"),
                (VALUE_ATTRIBUTE, "0"),
                (FAIL_ON_NO_REACTION_ATTRIBUTE, "true"),
            ],
        );
        let gritted = Damage {
            no_reaction: true,
            ..plain.clone()
        };
        assert_eq!(gritted.answer(&reacting), Some(false));
        assert_eq!(plain.answer(&reacting), Some(true));
        let deflect = Damage {
            deflected: true,
            ..plain.clone()
        };
        let not_deflected = engine_test(DAMAGED_TEST, &[(IGNORE_DEFLECT_ATTRIBUTE, "true")]);
        assert_eq!(deflect.answer(&not_deflected), Some(false));
        let unread = engine_test(DAMAGED_TEST, &[("RequireRangedAttack", "true")]);
        assert_eq!(
            plain.answer(&unread),
            Some(true),
            "a name the client does not read"
        );
        let head = engine_test(DAMAGED_TEST, &[(REQUIRE_HIT_VOLUME_ATTRIBUTE, "Head")]);
        let headshot = Damage {
            hit_volume: Some("head".to_owned()),
            ..plain.clone()
        };
        assert_eq!(headshot.answer(&head), Some(true));
        assert_eq!(plain.answer(&head), Some(false));
        assert_eq!(plain.answer(&engine_test("IfDead", &[])), None);
    }

    /// The four sides of `playerreactiontableharness.actionlist`: front within 45 degrees, back
    /// past 135, right and left between, each widened by a hundredth of a degree.
    #[test]
    fn a_hit_comes_from_the_side_its_angle_names() {
        let from = |angle_deg| Damage {
            angle_deg,
            ..Damage::default()
        };
        assert!(from(30.0).from_side(0, 45, 1));
        assert!(from(-45.005).from_side(-45, 0, 1), "within the tolerance");
        assert!(!from(-45.02).from_side(-45, 0, 1));
        assert!(from(90.0).from_side(45, 135, 1));
        assert!(from(-170.0).from_side(-180, -135, 1));
    }

    #[test]
    fn grit_answers_its_value_only_while_it_is_on() {
        let test = engine_test(
            GRIT_TEST,
            &[
                (REQUIRE_GRIT_ACTIVE_ATTRIBUTE, "true"),
                (COMPARISON_VALUE_ATTRIBUTE, "0.00"),
                (VALUE_IS_PERCENTAGE_ATTRIBUTE, "false"),
                (COMPARISON_TYPE_ATTRIBUTE, "LessThanOrEqual"),
            ],
        );
        let broken = GritLevel {
            active: true,
            value: 0.0,
            max: 10_000.0,
        };
        assert!(broken.holds(&test));
        assert!(
            !GritLevel {
                active: false,
                ..broken
            }
            .holds(&test)
        );
        assert!(
            !GritLevel {
                value: 500.0,
                ..broken
            }
            .holds(&test)
        );
    }

    #[test]
    fn the_control_byte_follows_the_status_flags() {
        let held = |control: Control| BodyFacts {
            control,
            ..BodyFacts::default()
        };
        let free = held(Control::default());
        for name in [CAN_NAV_TEST, CAN_RUN_TEST, CAN_SPRINT_TEST, CAN_DODGE_TEST] {
            assert_eq!(free.answer(&engine_test(name, &[])), Some(true), "{name}");
        }
        let no_run = held(Control {
            no_run: true,
            ..Control::default()
        });
        assert_eq!(no_run.answer(&engine_test(CAN_RUN_TEST, &[])), Some(false));
        assert_eq!(no_run.answer(&engine_test(CAN_NAV_TEST, &[])), Some(true));
        let no_nav = held(Control {
            no_nav: true,
            ..Control::default()
        });
        assert_eq!(no_nav.answer(&engine_test(CAN_NAV_TEST, &[])), Some(false));
        assert_eq!(
            no_nav.answer(&engine_test(CAN_SPRINT_TEST, &[])),
            Some(true)
        );
    }

    /// A bag past the limit stops the run, dodge and jump (`IfEncumbered`); one past 1.5 times
    /// the limit stops the attacks too (`IfEncumbered immobilized true`).
    #[test]
    fn the_encumbered_test_weighs_the_bag_against_its_scaled_limit() {
        let plain = engine_test(ENCUMBERED_TEST, &[]);
        let immobilized = engine_test(ENCUMBERED_TEST, &[(IMMOBILIZED_ATTRIBUTE, "true")]);
        let carrying = |encumbrance| BodyFacts {
            encumbrance,
            ..BodyFacts::default()
        };
        for (share, past_limit, past_immobilized) in [
            (0.0, false, false),
            (1.0, false, false),
            (1.2, true, false),
            (1.5, true, false),
            (1.6, true, true),
        ] {
            let body = carrying(share);
            assert_eq!(body.answer(&plain), Some(past_limit), "{share}");
            assert_eq!(body.answer(&immobilized), Some(past_immobilized), "{share}");
        }
        let overburdened_gear = BodyFacts {
            equip_load: EquipLoad::Overburdened,
            ..BodyFacts::default()
        };
        assert_eq!(
            overburdened_gear.answer(&plain),
            Some(false),
            "worn weight is the equip load, not the bag"
        );
    }

    #[test]
    fn the_mount_tests_read_the_rider() {
        let riding = BodyFacts {
            mount: MountFacts {
                riding: true,
                should_ride: true,
                dash_toggle: true,
                stamina: 20.0,
                type_crc: Some(lowercase_crc32("DireWolf")),
                ..MountFacts::default()
            },
            ..BodyFacts::default()
        };
        let wolf = engine_test(MOUNT_TYPE_TEST, &[(MOUNT_TYPE_ATTRIBUTE, "DireWolf")]);
        let lion = engine_test(MOUNT_TYPE_TEST, &[(MOUNT_TYPE_ATTRIBUTE, "Sabretooth")]);
        assert_eq!(riding.answer(&wolf), Some(true));
        assert_eq!(riding.answer(&lion), Some(false));
        let enough = engine_test(
            MOUNT_STAMINA_TEST,
            &[
                (COMPARISON_TYPE_ATTRIBUTE, "GreaterThanOrEqual"),
                (COMPARISON_VALUE_ATTRIBUTE, "15"),
            ],
        );
        assert_eq!(riding.answer(&enough), Some(true));
        assert_eq!(BodyFacts::default().answer(&enough), Some(false), "on foot");
        assert_eq!(
            riding.answer(&engine_test(MOUNT_DASH_TOGGLE_TEST, &[])),
            Some(true)
        );
        assert_eq!(
            riding.answer(&engine_test(SHOULD_BE_MOUNTED_TEST, &[])),
            Some(true)
        );
        for name in [
            TAKING_TOO_LONG_TO_MOUNT_TEST,
            MOUNT_DASHING_TEST,
            MOUNT_SLOW_WALK_TEST,
            MOUNT_CHANGE_OPEN_TEST,
        ] {
            assert_eq!(
                riding.answer(&engine_test(name, &[])),
                Some(false),
                "{name}"
            );
        }
    }

    #[test]
    fn the_belonging_tests_read_the_group_war_and_game_mode() {
        let duel = BodyFacts {
            belong: Belonging {
                group: true,
                invasion: true,
                game_mode_crc: Some(lowercase_crc32("Duel")),
                ..Belonging::default()
            },
            ..BodyFacts::default()
        };
        let mode = |name: &str| engine_test(IN_GAME_MODE_TEST, &[(GAME_MODE_NAME_ATTRIBUTE, name)]);
        assert_eq!(duel.answer(&mode("Duel")), Some(true));
        assert_eq!(duel.answer(&mode("Any")), Some(true));
        assert_eq!(duel.answer(&mode("OutpostRush")), Some(false));
        assert_eq!(BodyFacts::default().answer(&mode("Any")), Some(false));
        let allows = engine_test(GAME_MODE_ALLOWS_MOUNTS_TEST, &[]);
        assert_eq!(duel.answer(&allows), Some(false));
        assert_eq!(BodyFacts::default().answer(&allows), Some(true));
        assert_eq!(duel.answer(&engine_test(IN_GROUP_TEST, &[])), Some(true));
        let pvp = engine_test(IN_WAR_TEST, &[(CHECK_PVP_WAR_ATTRIBUTE, "true")]);
        let invasion = engine_test(IN_WAR_TEST, &[(CHECK_INVASION_ATTRIBUTE, "true")]);
        assert_eq!(duel.answer(&pvp), Some(false));
        assert_eq!(duel.answer(&invasion), Some(true));
        assert_eq!(duel.answer(&engine_test(IN_ARENA_TEST, &[])), Some(false));
    }

    #[test]
    fn the_client_false_and_local_player_tests_are_false_on_the_server() {
        let body = BodyFacts {
            trading: true,
            in_house: true,
            fast_travel: true,
            unstuck: true,
            auto_traverse: true,
            ..BodyFacts::default()
        };
        for name in CLIENT_FALSE_TESTS
            .iter()
            .chain(LOCAL_PLAYER_TESTS.iter())
            .chain([LOGGED_OFF_TEST, GAME_MODE_FLAG_TEST].iter())
        {
            assert_eq!(body.answer(&engine_test(name, &[])), Some(false), "{name}");
        }
        for name in [
            P2P_TRADING_TEST,
            IN_HOUSING_PLOT_TEST,
            FAST_TRAVEL_TEST,
            UNSTUCK_TEST,
            AUTO_TRAVERSE_TEST,
        ] {
            assert_eq!(body.answer(&engine_test(name, &[])), Some(true), "{name}");
        }
    }

    #[test]
    fn the_loaded_shots_answer_only_with_a_weapon_in_the_hand() {
        let empty = engine_test(
            AMMO_LOADED_TEST,
            &[
                (AMMO_COUNT_ATTRIBUTE, "0"),
                (COMPARISON_TYPE_ATTRIBUTE, "Equal"),
            ],
        );
        let gun = |loaded| BodyFacts {
            ammo_loaded: loaded,
            ..BodyFacts::default()
        };
        assert_eq!(gun(Some(0)).answer(&empty), Some(true));
        assert_eq!(gun(Some(2)).answer(&empty), Some(false));
        assert_eq!(gun(None).answer(&empty), Some(false), "no weapon slot");
    }

    #[test]
    fn the_interaction_test_holds_for_a_listed_request_kind_only() {
        use nw_messages::client_input::{GATHER_KIND, TALK_KIND, WATER_GATHER_KIND};
        let gathers = engine_test(
            REQUESTING_INTERACTION_TEST,
            &[
                (INTERACTION_ID_ATTRIBUTE, "GatherResource"),
                (INTERACTION_ID_ATTRIBUTE, "GatherWaterResource"),
            ],
        );
        let asking = |interaction_request| BodyFacts {
            interaction_request,
            ..BodyFacts::default()
        };
        assert_eq!(asking(Some(GATHER_KIND)).answer(&gathers), Some(true));
        assert_eq!(asking(Some(WATER_GATHER_KIND)).answer(&gathers), Some(true));
        assert_eq!(
            asking(Some(TALK_KIND)).answer(&gathers),
            Some(false),
            "not listed"
        );
        assert_eq!(asking(None).answer(&gathers), Some(false), "no request");
        assert_eq!(
            asking(Some(GATHER_KIND)).answer(&engine_test(REQUESTING_INTERACTION_TEST, &[])),
            Some(false),
            "no list"
        );
    }

    #[test]
    fn the_interaction_names_have_the_values_the_server_reads() {
        use nw_messages::client_input::{
            CRAFTING_STATION_KIND, EXIT_DUNGEON_KIND, GATHER_KIND, LOOT_KIND,
            PLAY_CINEMATIC_VIDEO_KIND, REVIVE_PLAYER_KIND, TALK_KIND,
        };
        let value = |name| {
            INTERACTION_UI_ACTIONS
                .iter()
                .find(|(own, _)| *own == name)
                .map(|&(_, value)| value)
        };
        assert_eq!(value("GatherResource"), Some(GATHER_KIND));
        assert_eq!(value("OpenCrafting"), Some(CRAFTING_STATION_KIND));
        assert_eq!(value("TakeAll"), Some(LOOT_KIND));
        assert_eq!(value("RevivePlayer"), Some(REVIVE_PLAYER_KIND));
        assert_eq!(value("OpenConversation"), Some(TALK_KIND));
        assert_eq!(value("ExitDungeon"), Some(EXIT_DUNGEON_KIND));
        assert_eq!(value("PlayCinematicVideo"), Some(PLAY_CINEMATIC_VIDEO_KIND));
        assert_eq!(value("INVALID"), None, "0 is no request");
    }

    /// Open ground with no solid over it holds every capsule size.
    #[test]
    fn every_size_fits_on_open_ground() {
        const GROUND_Z: f32 = 10.0;
        let feet = Position {
            x: 0.0,
            y: 0.0,
            z: GROUND_Z,
        };
        assert_eq!(
            ControllerFits::at(&crate::test_support::FlatGround(GROUND_Z), feet),
            ControllerFits {
                default: true,
                crouch: true,
                prone: true,
                mount: true,
            }
        );
    }

    #[test]
    fn the_resize_test_reads_the_bit_of_its_own_size() {
        let resize = |size| engine_test(CAN_RESIZE_TEST, &[(RESIZE_TYPE_ATTRIBUTE, size)]);
        let crouched_under_a_roof = BodyFacts {
            controller_fits: ControllerFits {
                crouch: true,
                prone: true,
                ..ControllerFits::default()
            },
            ..BodyFacts::default()
        };
        assert_eq!(
            crouched_under_a_roof.answer(&resize("Default")),
            Some(false)
        );
        assert_eq!(crouched_under_a_roof.answer(&resize("Crouch")), Some(true));
        assert_eq!(crouched_under_a_roof.answer(&resize("Prone")), Some(true));
        assert_eq!(crouched_under_a_roof.answer(&resize("Mount")), Some(false));
        assert_eq!(
            crouched_under_a_roof.answer(&resize("Swim")),
            Some(false),
            "a size the controller does not name"
        );
        assert_eq!(
            crouched_under_a_roof.answer(&engine_test(CAN_RESIZE_TEST, &[])),
            Some(false),
            "no size"
        );
    }

    #[test]
    fn the_spell_spawn_test_holds_only_for_its_own_raycast_state() {
        let state_test = |value| engine_test(SPELL_SPAWN_STATE_TEST, &[(VALUE_ATTRIBUTE, value)]);
        let body = |spell_spawn| BodyFacts {
            spell_spawn,
            ..BodyFacts::default()
        };
        let states = [
            SpellSpawnState::None,
            SpellSpawnState::Passed,
            SpellSpawnState::Failed,
        ];
        for held in states {
            for asked in states {
                assert_eq!(
                    body(held).answer(&state_test(asked.name())),
                    Some(held == asked),
                    "{held:?} asked {asked:?}"
                );
            }
        }
        assert_eq!(
            body(SpellSpawnState::None).answer(&engine_test(SPELL_SPAWN_STATE_TEST, &[])),
            Some(false),
            "no value"
        );
        for held in states {
            assert_eq!(
                held.answer(&state_test(held.name())),
                Some(true),
                "the state alone answers its own test"
            );
            assert_eq!(
                held.answer(&engine_test(CAN_RESIZE_TEST, &[])),
                None,
                "the state answers no other test"
            );
        }
    }

    #[test]
    fn a_swimming_body_is_in_deep_water_and_a_dry_one_in_none() {
        assert!(water_depth_holds(&depth("Shallow", "GreaterThan"), true));
        assert!(water_depth_holds(&depth("Deep", "Equal"), true));
        assert!(!water_depth_holds(&depth("Shallow", "Equal"), true));
        assert!(!water_depth_holds(
            &depth("VeryShallow", "GreaterThanOrEqual"),
            false
        ));
        assert!(
            !water_depth_holds(&depth("Murky", "Equal"), true),
            "no such class"
        );
    }

    /// The sprint 180 turns' tests (`playeractions_sprint.actionlist`): the way the body moves,
    /// clockwise from the way it faces, within the tolerance; false at rest.
    #[test]
    fn the_velocity_direction_is_read_clockwise_from_the_facing_or_the_camera() {
        const SIDE_SPEED_MPS: f64 = 6.0;
        const TOLERANCE: &str = "22.5";
        /// A body turned this far clockwise of the camera.
        const BODY_TURN_DEG: f32 = 90.0;
        let test = |angle: &str, to_facing: &str| EngineTest {
            name: VELOCITY_DIRECTION_TEST.to_owned(),
            attributes: vec![
                (COMPARE_TO_FACING_ATTRIBUTE.to_owned(), to_facing.to_owned()),
                (ANGLE_ATTRIBUTE.to_owned(), angle.to_owned()),
                (ANGLE_TOLERANCE_ATTRIBUTE.to_owned(), TOLERANCE.to_owned()),
            ],
        };
        // Yaw 0 faces +y; its right is +x ([`crate::character::yaw_axes`]).
        let (_, right) = crate::character::yaw_axes(0.0);
        let moving = |sign: f64| BodyFacts {
            velocity: [
                sign * f64::from(right[0]) * SIDE_SPEED_MPS,
                sign * f64::from(right[1]) * SIDE_SPEED_MPS,
                0.0,
            ],
            ..BodyFacts::default()
        };
        let rightward = moving(1.0);
        let leftward = moving(-1.0);
        assert_eq!(rightward.answer(&test("90", "true")), Some(true));
        assert_eq!(rightward.answer(&test("270", "true")), Some(false));
        assert_eq!(leftward.answer(&test("270", "true")), Some(true));
        assert_eq!(leftward.answer(&test("90", "true")), Some(false));
        assert_eq!(
            BodyFacts::default().answer(&test("0", "true")),
            Some(false),
            "at rest"
        );
        // The same body turned a quarter clockwise of the camera moves at half a turn from it.
        let turned = BodyFacts {
            body_turn_deg: BODY_TURN_DEG,
            ..rightward
        };
        assert_eq!(turned.answer(&test("180", "false")), Some(true));
        assert_eq!(turned.answer(&test("90", "false")), Some(false));
    }

    /// `Fall` starts past 0.60 m over the floor and ends at 0.01 m
    /// (`playeractions_fall.actionlist`).
    #[test]
    fn the_height_to_ground_compares_the_feet_with_the_activation_height() {
        const LEDGE_DROP_M: f32 = 0.45;
        const FALL_M: f32 = 0.7;
        let test = |height: &str| EngineTest {
            name: HEIGHT_TO_GROUND_TEST.to_owned(),
            attributes: vec![(ACTIVATION_HEIGHT_ATTRIBUTE.to_owned(), height.to_owned())],
        };
        let over = |height_to_ground_m| BodyFacts {
            height_to_ground_m,
            ..BodyFacts::default()
        };
        assert_eq!(over(LEDGE_DROP_M).answer(&test("0.60")), Some(false));
        assert_eq!(over(LEDGE_DROP_M).answer(&test("0.01")), Some(true));
        assert_eq!(over(FALL_M).answer(&test("0.60")), Some(true));
        assert_eq!(over(0.0).answer(&test("0.01")), Some(false), "on the floor");
    }
}
