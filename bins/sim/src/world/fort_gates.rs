// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: the gates of a territory's fort in the open world, shown while a company owns the
//! territory, whose doors let only PvP-flagged players through.
//!
//! **Retail** (the user's account, 2026-12-13): once a territory has an owner, the fort's gates
//! spawn, and only players flagged for PvP can enter the fort. No open world capture holds a
//! fort gate (every fort gate of the captures is a war instance's, [`super::siege_structures`]),
//! and the level holds none.
//!
//! **Inferred**: the open world gates are the war fort's gates as its war capture showed them
//! ([`nw_content::war_forts::WarFort::structures`] of role
//! [`nw_content::war_forts::StructureRole::FortGate`]: their slice, `GdeRef`, place, facing and
//! first members), and the gates of the fort's war camp too
//! ([`nw_content::war_forts::StructureRole::WarCampGate`], naming no company, as a retail war camp
//! gate before the war's run; the user's account, 2026-12-14: the war camp lacks its doors as the
//! fort does). The war captures show nine forts' gates (territories 2, 4, 5, 8, 10, 11, 15, 16
//! and 17); no client file, Server.pak file or retail capture holds the other four's (6, 12, 13
//! and 14). Those get the template fort's gates carried to their own fort and war camp, as the
//! level places them ([`FortFrames`]: the method puts the template's gates on every recorded
//! gate of the other eight forts to under 5 cm), with their own `GdeRef`s and place members, so
//! every world has all 13 forts' gates from the content alone. A gate stands whole (its retail
//! first members) with
//! the owner company's ownership and the war gate's resting rule
//! ([`super::siege_structures::GATE_PERMISSION_RULE`], raid 0, faction 0), on the sim whose cells
//! hold its place. Its door (interaction 67, `TeleportToOtherSideOfDoor_FortGate`) passes a
//! PvP-flagged player as a war gate's door does ([`nw_world::door_frames`]) and refuses every
//! other player. A territory without an owner has no gates.

use std::collections::BTreeMap;

use nw_content::war_forts::{FortStructure, StructureRole, WarForts};
use nw_messages::gde::AssetId;
use nw_messages::{
    BundleMember, CLAIM_KEYS, ClaimOwner, DYNAMIC_SLICE_SUB_ID, GdeMetadataReplicatedState,
    MemberState, OwnershipState,
};
use nw_sim_core::Position;
use nw_world::records::Capital;

use bevy_ecs::entity::Entity;

use super::crafting::{Station, Stations};
use super::encounter_roots::place_member;
use super::land_claims::Territories;
use super::siege_structures::{GATE_PERMISSION_RULE, GateDoor};
use super::turrets::turret_ownership;
use super::{Player, SimWorld};
use nw_messages::land_claim::CLAIM_POSITIONS;
use nw_world::door_frames::DoorFrame;

/// The territory whose recorded gates the forts without a war capture copy: Reekwater's, whose
/// fort and war camp gates are tier 1 (an unupgraded fort's; Inferred) and whose war camp has
/// all four gates (Brightwood's and Brimstone Sands' have three of those four).
const TEMPLATE_TERRITORY: u16 = 5;
/// How far a fort capital stands from its claim, at most, metres (Observed: 0.0 for all 13).
const FORT_ON_CLAIM_M: f32 = 2.0;
/// How far a war camp capital stands from its fort's, at most, metres (Observed: 186 to 228).
const CAMP_FROM_FORT_M: f32 = 300.0;
/// The capital slice names of a fort and of a war camp (Observed: `Structures/Siege/
/// Siege_Fort_Reekwater`, `CoatGen\\bfbb7d6d\Siege_Fort_Dunwood_3407430195.dynamicslice`,
/// `CoatGen\\8d616dd7\Siege_WarCamp_V3_3064486062.dynamicslice`), lowercase.
const FORT_CAPITAL: &str = "siege_fort_";
const CAMP_CAPITAL: &str = "siege_warcamp_v3";

/// Where the level places one fort or war camp: its place and its turn about the up axis,
/// radians (from its capital's rotation; the same sense as [`FortStructure::yaw`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Frame {
    place: [f32; 3],
    yaw: f32,
}

impl Frame {
    /// The frame of `capital`.
    fn of(capital: &Capital) -> Self {
        let [_, _, z, w] = capital.rotation;
        Self {
            place: capital.position,
            yaw: 2.0 * z.atan2(w),
        }
    }

    /// `structure` of a fort or war camp placed at `self`, moved to the same place of `to`.
    fn carry(self, structure: &FortStructure, to: Self) -> FortStructure {
        let turn = to.yaw - self.yaw;
        let (sin, cos) = turn.sin_cos();
        let [x, y, z] = structure.place;
        let [dx, dy, dz] = [x - self.place[0], y - self.place[1], z - self.place[2]];
        FortStructure {
            place: [
                to.place[0] + dx * cos - dy * sin,
                to.place[1] + dx * sin + dy * cos,
                to.place[2] + dz,
            ],
            yaw: structure.yaw + turn,
            ..structure.clone()
        }
    }
}

/// The frames of the level's forts and war camps, by territory.
///
/// **Observed** (the open world's world file, build 25810808): every territory's fort is the
/// same slice (`ftw_truestone_fort_geo_a_master`, at its claim's place) with a `Siege_Fort_<name>`
/// capital at that place, and every war camp a `Siege_WarCamp_V3` variant with its own
/// capital; the recorded gates of the nine forts that the war captures show all stand at the
/// same places of their fort's (or war camp's) capital, turned by its rotation (to under a
/// centimetre). **Inferred**: so the forts without a war capture have their gates at those
/// places of their own capitals too, and a war camp variant of a territory without a capture
/// (Weaver's Fen's, Edengrove's) has the four gates of the plain variant.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FortFrames {
    forts: BTreeMap<u16, Frame>,
    camps: BTreeMap<u16, Frame>,
}

impl FortFrames {
    /// The fort and war camp frames of the level capitals `capitals`.
    pub fn of_level(capitals: &[Capital]) -> Self {
        let forts: BTreeMap<u16, Frame> = frames_named(capitals, FORT_CAPITAL)
            .filter_map(|frame| {
                CLAIM_KEYS
                    .iter()
                    .zip(CLAIM_POSITIONS)
                    .find(|(_, claim)| flat_distance(*claim, frame.place) <= FORT_ON_CLAIM_M)
                    .map(|(territory, _)| (*territory, frame))
            })
            .collect();
        let camps = frames_named(capitals, CAMP_CAPITAL)
            .filter_map(|camp| {
                forts
                    .iter()
                    .map(|(territory, fort)| (*territory, flat_distance(fort.place, camp.place)))
                    .filter(|(_, distance)| *distance <= CAMP_FROM_FORT_M)
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(territory, _)| (territory, camp))
            })
            .collect();
        Self { forts, camps }
    }

    /// How many forts and war camps the level places.
    pub fn len(&self) -> (usize, usize) {
        (self.forts.len(), self.camps.len())
    }
}

/// The frames of the capitals of `capitals` whose slice name holds `part` (lowercase).
fn frames_named<'a>(capitals: &'a [Capital], part: &'a str) -> impl Iterator<Item = Frame> + 'a {
    capitals
        .iter()
        .filter(move |capital| capital.slice_name.to_lowercase().contains(part))
        .map(Frame::of)
}

/// The distance of `a` and `b` across the ground, metres.
fn flat_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// The `GdeRef` of the copy of the template gate `gde_ref` for `territory`: the template's with
/// the territory in bytes 6 and 14, so each copy has its own (and its own facet entity, the
/// first eight bytes). Inferred: the client takes any `GdeRef` a spawn card names.
fn copy_ref(gde_ref: [u8; 16], territory: u16) -> [u8; 16] {
    let mut copy = gde_ref;
    let [low, high] = territory.to_le_bytes();
    copy[6] ^= low ^ 0x5a;
    copy[14] ^= high ^ 0xa5;
    copy
}

/// One fort gate of the open world.
#[derive(Debug, Clone, PartialEq)]
struct FortGate {
    /// The territory of its fort.
    territory: u16,
    /// A gate of the fort's war camp: it names no company.
    war_camp: bool,
    /// A copy of a template gate at another fort: its place member is made from its place.
    copied: bool,
    /// The gate as the war fort table holds it.
    structure: FortStructure,
    /// Its slot key in the stations and the company it shows, while it stands.
    shown: Option<(u64, [u8; nw_messages::buildables::GUILD_ID_LEN])>,
}

/// The open world fort gates of this sim.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct FortGates {
    gates: Vec<FortGate>,
}

/// The place of `structure`.
fn place_of(structure: &FortStructure) -> Position {
    let [x, y, z] = structure.place;
    Position { x, y, z }
}

/// The ownership a gate shows for `owner`: the company's, with the gate's resting rule; a war
/// camp gate's names no company, as a retail war camp gate's before the war's run
/// ([`super::siege_structures`]).
fn gate_ownership(owner: &ClaimOwner, war_camp: bool) -> OwnershipState {
    let shown = if war_camp { &ClaimOwner::NONE } else { owner };
    OwnershipState {
        permission_rule: Some(GATE_PERMISSION_RULE),
        ..turret_ownership(shown)
    }
}

/// The spawn members of `structure` owned by `owner`: its card, its retail first members and its
/// ownership.
fn gate_members(
    structure: &FortStructure,
    owner: &ClaimOwner,
    war_camp: bool,
    copied: bool,
) -> Vec<BundleMember> {
    let mut members = vec![BundleMember {
        component: structure.card_component,
        state: MemberState::GdeMetadata(GdeMetadataReplicatedState {
            asset: Some(AssetId {
                id: structure.asset,
                sub_id: DYNAMIC_SLICE_SUB_ID,
            }),
            gde_ref: Some(structure.gde_ref),
        }),
    }];
    for bytes in &structure.members {
        match BundleMember::read_from(bytes) {
            Ok((
                BundleMember {
                    component,
                    state: MemberState::Position(retail),
                },
                _,
            )) if copied => {
                // The place and turn of the copy, with the template's scale: retail scales each
                // war camp gate to its opening (Observed: 1.209 to 1.415; live 2026-12-14, a copy
                // without it left the opening's sides open).
                let mut moved = place_member(component, structure.place, structure.yaw / 2.0);
                if let MemberState::Position(place) = &mut moved.state {
                    place.scale = retail.scale;
                }
                members.push(moved);
            }
            Ok((member, _)) => members.push(member),
            Err(_) => tracing::warn!(gate = ?structure.gde_ref, "fort gate member does not read"),
        }
    }
    if let Some(component) = structure.ownership_component {
        members.retain(|member| member.component != component);
        members.push(BundleMember {
            component,
            state: MemberState::Ownership(gate_ownership(owner, war_camp)),
        });
    }
    members
}

impl FortGates {
    /// Every fort gate of the war fort table `forts`, and for each fort of `frames` that the
    /// table does not hold, the template fort's gates carried to it ([`FortFrames`]).
    pub(super) fn of(forts: &WarForts, frames: &FortFrames) -> Self {
        let mut gates: Vec<FortGate> = forts
            .iter()
            .flat_map(|fort| {
                fort.structures.iter().filter_map(|structure| {
                    let role = forts.structure_kind(&structure.asset)?.role;
                    let war_camp = match role {
                        StructureRole::FortGate => false,
                        StructureRole::WarCampGate => true,
                        _ => return None,
                    };
                    Some(FortGate {
                        territory: fort.territory,
                        war_camp,
                        copied: false,
                        structure: structure.clone(),
                        shown: None,
                    })
                })
            })
            .collect();
        let template: Vec<FortGate> = gates
            .iter()
            .filter(|gate| gate.territory == TEMPLATE_TERRITORY)
            .cloned()
            .collect();
        let recorded: Vec<u16> = forts.iter().map(|fort| fort.territory).collect();
        for (territory, fort) in &frames.forts {
            if recorded.contains(territory) {
                continue;
            }
            for gate in &template {
                let pair = if gate.war_camp {
                    frames
                        .camps
                        .get(&TEMPLATE_TERRITORY)
                        .zip(frames.camps.get(territory))
                } else {
                    frames.forts.get(&TEMPLATE_TERRITORY).zip(Some(fort))
                };
                let Some((from, to)) = pair else {
                    continue;
                };
                let mut structure = from.carry(&gate.structure, *to);
                structure.gde_ref = copy_ref(structure.gde_ref, *territory);
                gates.push(FortGate {
                    territory: *territory,
                    war_camp: gate.war_camp,
                    copied: true,
                    structure,
                    shown: None,
                });
            }
        }
        Self { gates }
    }

    /// Shows each gate whose place `owns` holds while its territory has an owner in
    /// `territories`, with that owner; takes it away when the territory has none.
    pub(super) fn show(
        &mut self,
        stations: &mut Stations,
        territories: &Territories,
        owns: impl Fn(Position) -> bool,
    ) {
        for gate in &mut self.gates {
            let owner = territories
                .owner(gate.territory)
                .filter(|_| owns(place_of(&gate.structure)));
            match (owner, gate.shown) {
                (None, None) => {}
                (None, Some((number, _))) => {
                    stations.remove_camp(number);
                    gate.shown = None;
                }
                (Some(owner), None) => {
                    let structure = &gate.structure;
                    let number = stations.place_camp(|_| Station {
                        gde_ref: structure.gde_ref,
                        position: place_of(structure),
                        station_type: String::new(),
                        name: Vec::new(),
                        members: gate_members(structure, owner, gate.war_camp, gate.copied),
                    });
                    gate.shown = Some((number, owner.guild_id));
                }
                (Some(owner), Some((number, shown))) if shown != owner.guild_id => {
                    if let Some(component) = gate
                        .structure
                        .ownership_component
                        .filter(|_| !gate.war_camp)
                    {
                        let ownership = BundleMember {
                            component,
                            state: MemberState::Ownership(gate_ownership(owner, false)),
                        };
                        let merged = ownership.clone();
                        stations.change_camp(
                            number,
                            |members| {
                                members
                                    .iter_mut()
                                    .filter(|member| member.component == merged.component)
                                    .for_each(|member| *member = merged.clone());
                            },
                            vec![ownership],
                        );
                    }
                    gate.shown = Some((number, owner.guild_id));
                }
                (Some(_), Some(_)) => {}
            }
        }
    }

    /// The door frame of the standing gate whose `GdeRef` is `target`; `None` for no such gate.
    pub(super) fn door(&self, target: &[u8; nw_messages::RAW_ID_LEN]) -> Option<DoorFrame> {
        self.gates
            .iter()
            .find(|gate| gate.shown.is_some() && gate.structure.gde_ref == *target)
            .map(|gate| DoorFrame::of_turn(gate.structure.place, gate.structure.yaw))
    }

    /// How many gates the table gives.
    pub(super) fn len(&self) -> usize {
        self.gates.len()
    }

    /// The gates of the table `gates`, for tests.
    #[cfg(test)]
    fn of_gates(gates: Vec<(u16, FortStructure)>) -> Self {
        Self {
            gates: gates
                .into_iter()
                .map(|(territory, structure)| FortGate {
                    territory,
                    war_camp: false,
                    copied: false,
                    structure,
                    shown: None,
                })
                .collect(),
        }
    }
}

impl SimWorld {
    /// Shows the fort gates of the territories with an owner on this sim's cells, reading the
    /// gates from the war fort table the first time.
    pub(super) fn show_fort_gates(&mut self) {
        let content = std::sync::Arc::clone(&self.content);
        let gates = self.claim_entities.gates.get_or_insert_with(|| {
            let gates = FortGates::of(&content.war_forts, &content.fort_frames);
            tracing::info!(gates = gates.len(), "open world fort gates read");
            gates
        });
        let cells = &self.cells;
        let owns = |place: Position| {
            cells
                .as_ref()
                .is_some_and(|cells| cells.owners.owner_at(place) == Some(cells.me))
        };
        gates.show(&mut self.stations, &self.territories, owns);
        let banners = self.claim_entities.banners.get_or_insert_with(|| {
            tracing::info!(
                capitals = content.territory_banners.len(),
                "fort and town banner capitals"
            );
            content.territory_banners.clone()
        });
        banners.show(&mut self.stations, &self.territories, owns);
    }

    /// The door of the open world fort gate whose `GdeRef` is `target` for player `entity`: a
    /// pass for a PvP-flagged player, else refused (module doc); `None` for no standing gate.
    pub(super) fn fort_gate_door(
        &self,
        entity: Entity,
        target: &[u8; nw_messages::RAW_ID_LEN],
    ) -> Option<GateDoor> {
        let frame = self.claim_entities.gates.as_ref()?.door(target)?;
        let flagged = self
            .world
            .get::<Player>(entity)
            .is_some_and(|player| player.pvp_flagged);
        Some(if flagged {
            GateDoor::Pass(frame)
        } else {
            GateDoor::Refused
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nw_content::crafting::StructureCosts;
    use nw_content::town_props::TownProps;

    use crate::world::slots::Slot;
    use nw_messages::position::PositionInTheWorldReplicatedState;

    const TERRITORY: u16 = 10;
    const GATE_REF: [u8; 16] = [9; 16];
    const OWNERSHIP_COMPONENT: u64 = 6;

    fn gate() -> FortStructure {
        FortStructure {
            asset: [3; 16],
            gde_ref: GATE_REF,
            place: [6851.0, 1360.0, 63.0],
            yaw: 0.0,
            side: 0,
            card_component: 0,
            turret_component: None,
            interact_component: None,
            spawner_component: None,
            ownership_component: Some(OWNERSHIP_COMPONENT),
            generator_component: None,
            container_component: None,
            members: Vec::new(),
        }
    }

    fn owner(id: u8) -> nw_db::TerritoryOwner {
        nw_db::TerritoryOwner {
            territory: TERRITORY,
            company: uuid::Uuid::from_bytes([id; 16]),
            name: "Made Up Company".to_owned(),
            faction: 2,
            crest: [0; nw_db::CREST_LEN],
            since_ms: 1,
            upkeep_due_ms: 2,
        }
    }

    fn ownership_of(members: &[BundleMember]) -> OwnershipState {
        members
            .iter()
            .find_map(|member| match &member.state {
                MemberState::Ownership(state) => Some(state.clone()),
                _ => None,
            })
            .expect("an ownership")
    }

    #[test]
    fn a_carried_structure_keeps_its_place_in_the_frame() {
        let from = Frame {
            place: [100.0, 200.0, 10.0],
            yaw: 0.0,
        };
        let to = Frame {
            place: [1000.0, 2000.0, 50.0],
            yaw: std::f32::consts::FRAC_PI_2,
        };
        let structure = FortStructure {
            place: [110.0, 200.0, 12.0],
            yaw: 0.25,
            ..gate()
        };
        let carried = from.carry(&structure, to);
        let [x, y, z] = carried.place;
        assert!(
            (x - 1000.0).abs() < 1e-3 && (y - 2010.0).abs() < 1e-3,
            "{x} {y}"
        );
        assert!((z - 52.0).abs() < 1e-3, "the height above the frame kept");
        assert!((carried.yaw - (0.25 + std::f32::consts::FRAC_PI_2)).abs() < 1e-6);
        assert_ne!(copy_ref(GATE_REF, 6), copy_ref(GATE_REF, 12));
        assert_ne!(
            copy_ref(GATE_REF, 6)[..8],
            GATE_REF[..8],
            "its own facet entity"
        );
    }

    /// The war fort table and the fort frames of the open world of the repository's content.
    fn level_forts() -> (WarForts, FortFrames) {
        let layout = nw_content::layout::repo_layout();
        let forts = WarForts::load(&layout).expect("war forts");
        let world = nw_world::WorldFile::load(&layout, nw_content::layout::OPEN_WORLD_LEVEL)
            .expect("world file");
        (forts, FortFrames::of_level(&world.capitals))
    }

    #[test]
    fn the_template_gates_carried_to_each_recorded_fort_stand_on_its_recorded_gates() {
        let (forts, frames) = level_forts();
        assert_eq!(frames.len(), (CLAIM_KEYS.len(), CLAIM_KEYS.len()));
        let gates = FortGates::of(&forts, &frames);
        let template: Vec<&FortGate> = gates
            .gates
            .iter()
            .filter(|gate| gate.territory == TEMPLATE_TERRITORY)
            .collect();
        let recorded: Vec<&FortGate> = gates
            .gates
            .iter()
            .filter(|gate| !gate.copied && gate.territory != TEMPLATE_TERRITORY)
            .collect();
        assert_eq!(recorded.len(), 70, "the other eight forts' recorded gates");
        for gate in recorded {
            let territory = gate.territory;
            let pick = |map: &BTreeMap<u16, Frame>| (map[&TEMPLATE_TERRITORY], map[&territory]);
            let (from, to) = if gate.war_camp {
                pick(&frames.camps)
            } else {
                pick(&frames.forts)
            };
            let nearest = template
                .iter()
                .filter(|candidate| candidate.war_camp == gate.war_camp)
                .map(|candidate| from.carry(&candidate.structure, to))
                .min_by(|a, b| {
                    let off = |s: &FortStructure| flat_distance(s.place, gate.structure.place);
                    off(a).total_cmp(&off(b))
                })
                .expect("a template gate");
            let off = flat_distance(nearest.place, gate.structure.place);
            let height = (nearest.place[2] - gate.structure.place[2]).abs();
            let turn = (nearest.yaw - gate.structure.yaw).rem_euclid(std::f32::consts::TAU);
            let turn = turn.min(std::f32::consts::TAU - turn);
            assert!(
                off < 0.05 && height < 0.05 && turn < 0.01,
                "territory {territory} camp {}: {off} m, {height} m, {turn} rad",
                gate.war_camp
            );
        }
    }

    #[test]
    fn the_forts_without_a_war_capture_get_the_template_gates() {
        let (forts, frames) = level_forts();
        let gates = FortGates::of(&forts, &frames);
        for territory in [6, 12, 13, 14] {
            let copies: Vec<&FortGate> = gates
                .gates
                .iter()
                .filter(|gate| gate.territory == territory)
                .collect();
            assert!(copies.iter().all(|gate| gate.copied));
            let camp = copies.iter().filter(|gate| gate.war_camp).count();
            assert_eq!((copies.len() - camp, camp), (5, 4), "territory {territory}");
            let scaled = copies.iter().any(|gate| {
                gate_members(&gate.structure, &ClaimOwner::NONE, gate.war_camp, true)
                    .iter()
                    .any(|member| {
                        matches!(
                            &member.state,
                            MemberState::Position(PositionInTheWorldReplicatedState {
                                scale: Some(_),
                                ..
                            })
                        )
                    })
            });
            assert!(
                scaled,
                "territory {territory}: the war camp gates keep their scale"
            );
            let members = gate_members(&copies[0].structure, &ClaimOwner::NONE, false, true);
            let [x, y, z] = copies[0].structure.place;
            assert!(members.iter().any(|member| matches!(
                &member.state,
                MemberState::Position(PositionInTheWorldReplicatedState { position: Some(at), .. })
                    if (at.x - x).abs() < 0.01 && (at.y - y).abs() < 0.01 && (at.z() - z).abs() < 0.1
            )));
        }
        let mut refs: Vec<[u8; 16]> = gates
            .gates
            .iter()
            .map(|gate| gate.structure.gde_ref)
            .collect();
        let count = refs.len();
        refs.sort_unstable();
        refs.dedup();
        assert_eq!(refs.len(), count, "every gate its own GdeRef");
        assert_eq!(count, 79 + 4 * 9);
    }

    #[test]
    fn a_war_camp_gate_names_no_company() {
        let owner = ClaimOwner {
            guild_id: [7; nw_messages::buildables::GUILD_ID_LEN],
            ..ClaimOwner::NONE
        };
        assert_eq!(
            gate_ownership(&owner, true),
            gate_ownership(&ClaimOwner::NONE, false)
        );
        assert_ne!(
            gate_ownership(&owner, false),
            gate_ownership(&ClaimOwner::NONE, false)
        );
    }

    #[test]
    fn a_gate_stands_while_its_territory_has_an_owner() {
        let mut stations = Stations::build(&[], &StructureCosts::default(), &TownProps::default());
        let mut gates = FortGates::of_gates(vec![(TERRITORY, gate())]);
        let mut territories = Territories::default();
        gates.show(&mut stations, &territories, |_| true);
        assert_eq!(gates.door(&GATE_REF), None, "no owner: no gate");
        territories.read_again_for_test(vec![owner(1)]);
        gates.show(&mut stations, &territories, |_| false);
        assert_eq!(gates.door(&GATE_REF), None, "another sim's place");
        gates.show(&mut stations, &territories, |_| true);
        assert!(gates.door(&GATE_REF).is_some(), "owned: the gate stands");
        let (number, _) = gates.gates[0].shown.expect("a station");
        let members = stations.members(number).expect("members");
        let ownership = ownership_of(members);
        assert_eq!(ownership.guild_id, Some([1; 16]));
        assert_eq!(ownership.permission_rule, Some(GATE_PERMISSION_RULE));
        assert!(matches!(
            &members[0].state,
            MemberState::GdeMetadata(card) if card.gde_ref == Some(GATE_REF)
        ));
        territories.read_again_for_test(vec![owner(2)]);
        gates.show(&mut stations, &territories, |_| true);
        let unchanged = Slot {
            interest: 1,
            new: false,
        };
        let change = stations.group(number, unchanged).expect("the owner change");
        assert_eq!(ownership_of(&change.members).guild_id, Some([2; 16]));
        territories.read_again_for_test(Vec::new());
        gates.show(&mut stations, &territories, |_| true);
        assert_eq!(gates.door(&GATE_REF), None, "no owner again: gone");
        assert_eq!(stations.members(number), None);
    }
}
