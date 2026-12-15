// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: the company banners of an owned territory's fort and town.
//!
//! **Retail** (the user's account, 2026-12-14): an owned territory shows its owner company's
//! banners on its fort's walls and in its main town.
//!
//! **The client** (Observed, build 25810808): the banners are `RenderGuildFlagComponent`s
//! (`{FC98A154-6A92-4A71-95BC-1AA8926ECC82}`, material `jav_prp_cloth_company_banner`) of the
//! level's fort and settlement slices, which the level places as capitals: each of the 13
//! `Siege_Fort_<name>` slices holds 20 banners and one ownership component
//! (`{2A333C23-A549-BC11-1A9A-AE905170F2F6}`, `m_replicationIndex` 2); each of the 13
//! `V2_Settlements/<name>_Complete` slices holds 9 to 33 banners, an ownership component on its
//! root (index 1) and, on all but Durevos and Edengrove, a second one on its `Guild_Banner(s)`
//! entity (index 4). A claim plot's totem banner reads its claim entity's ownership the same way
//! ([`super::claim_entities`]).
//!
//! **Inferred**: the banners show the company of their slice's ownership, so while a territory
//! has an owner its fort and its town are sent as level entities (the level form of a card: no
//! asset, the capital's id and the zero phase tail, as the level doors are,
//! [`super::level_doors`]) whose ownership components carry the owner (its company, name, crest
//! and faction, as the claim entity's do); without an owner they are not sent and the client
//! keeps its own start. No capture shows these entities (no retail capture is on hand).

use nw_messages::{BundleMember, ClaimOwner, GdeMetadataReplicatedState, MemberState};
use nw_sim_core::Position;
use nw_world::capitals::capital_id;
use nw_world::records::Capital;

use super::claim_entities::claim_ownership;
use super::crafting::{Station, Stations};
use super::land_claims::Territories;
use nw_messages::entity_ids::gde_ref_of;

/// The card component of a level capital's entity (as the level doors', Observed).
const CARD_COMPONENT: u64 = 0;
/// The ownership component of a fort slice (Observed: all 13 `Siege_Fort_*` slices).
const FORT_OWNERSHIP: &[u64] = &[2];
/// The ownership components of a settlement slice: its root's and its banners' (Observed).
const TOWN_OWNERSHIP: &[u64] = &[1, 4];
/// The ownership component of a settlement slice without a `Guild_Banners` entity (Observed:
/// Durevos and Edengrove).
const TOWN_ROOT_OWNERSHIP: &[u64] = &[1];

/// Each territory's fort and town capitals, by a lowercase part of their slice name, with the
/// territory and the ownership components of the slice. Observed: the level's names (the claim
/// plot at each fort is `Zone_CapitalPlot_<name>` of the same name as its town:
/// `SouthWindsward` at Windsward's fort, `WindswardShores` at Cutlass Keys', `NorthWindsward` at
/// Everfall's, `EastConsolation` at Restless Shores', `Morrowtide` at Mourningdale's, Durevos is
/// Dunwood's town).
const BANNER_CAPITALS: [(&str, u16, &[u64]); 26] = [
    ("siege_fort_brightwood", 2, FORT_OWNERSHIP),
    ("siege_fort_everfall", 4, FORT_OWNERSHIP),
    ("siege_fort_reekwater", 5, FORT_OWNERSHIP),
    ("siege_fort_windsward", 6, FORT_OWNERSHIP),
    ("siege_fort_queensport", 8, FORT_OWNERSHIP),
    ("siege_fort_cutlasskeys", 10, FORT_OWNERSHIP),
    ("siege_fort_mourningdale", 11, FORT_OWNERSHIP),
    ("siege_fort_monarchsbluffs", 12, FORT_OWNERSHIP),
    ("siege_fort_weaversfen", 13, FORT_OWNERSHIP),
    ("siege_fort_edengrove", 14, FORT_OWNERSHIP),
    ("siege_fort_restlessshores", 15, FORT_OWNERSHIP),
    ("siege_fort_brimstonesands", 16, FORT_OWNERSHIP),
    ("siege_fort_dunwood", 17, FORT_OWNERSHIP),
    ("fortress_brightwood_complete", 2, TOWN_OWNERSHIP),
    ("settlement_northwindsward_complete", 4, TOWN_OWNERSHIP),
    ("settlement_reekwater_complete", 5, TOWN_OWNERSHIP),
    ("settlement_southwindsward_complete", 6, TOWN_OWNERSHIP),
    ("ebonscale_reach_settlement_complete", 8, TOWN_OWNERSHIP),
    ("settlement_windswardshores_complete", 10, TOWN_OWNERSHIP),
    ("settlement_morrowtide_complete", 11, TOWN_OWNERSHIP),
    (
        "pirate_footprint_a_monarchsbluffs_complete",
        12,
        TOWN_OWNERSHIP,
    ),
    ("shanty_weaversfen_complete", 13, TOWN_OWNERSHIP),
    ("edengrove_settlement_complete", 14, TOWN_ROOT_OWNERSHIP),
    ("settlement_eastconsolation_complete", 15, TOWN_OWNERSHIP),
    ("brimstone_sands_settlement_complete", 16, TOWN_OWNERSHIP),
    ("durevos_settlement_complete", 17, TOWN_ROOT_OWNERSHIP),
];

/// One fort or town capital with banners.
#[derive(Debug, Clone, PartialEq)]
struct BannerCapital {
    /// Its territory.
    territory: u16,
    /// Its `GdeRef` (the capital's id, the zero phase tail).
    gde_ref: [u8; nw_messages::RAW_ID_LEN],
    /// Its place.
    place: [f32; 3],
    /// The ownership components of its slice.
    ownership: &'static [u64],
    /// Its slot key and the company it shows, while it is sent.
    shown: Option<(u64, [u8; nw_messages::buildables::GUILD_ID_LEN])>,
}

/// The fort and town capitals of the level that hold banners.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TerritoryBanners {
    capitals: Vec<BannerCapital>,
}

/// The members of the entity of `capital` owned by `owner`: its card and its ownerships.
fn members_of(capital: &BannerCapital, owner: &ClaimOwner) -> Vec<BundleMember> {
    let card = BundleMember {
        component: CARD_COMPONENT,
        state: MemberState::GdeMetadata(GdeMetadataReplicatedState {
            asset: None,
            gde_ref: Some(capital.gde_ref),
        }),
    };
    std::iter::once(card)
        .chain(ownerships(capital, owner))
        .collect()
}

/// The ownership members of `capital` for `owner`.
fn ownerships(capital: &BannerCapital, owner: &ClaimOwner) -> Vec<BundleMember> {
    capital
        .ownership
        .iter()
        .map(|component| BundleMember {
            component: *component,
            state: MemberState::Ownership(claim_ownership(Some(owner), 0)),
        })
        .collect()
}

impl TerritoryBanners {
    /// The banner capitals of the level capitals `capitals` ([`BANNER_CAPITALS`]).
    pub fn of_level(capitals: &[Capital]) -> Self {
        let capitals = capitals
            .iter()
            .filter_map(|capital| {
                let name = capital.slice_name.to_lowercase();
                let (_, territory, ownership) = BANNER_CAPITALS
                    .iter()
                    .find(|(part, _, _)| name.contains(part))?;
                Some(BannerCapital {
                    territory: *territory,
                    gde_ref: gde_ref_of(capital_id(&capital.id)?),
                    place: capital.position,
                    ownership,
                    shown: None,
                })
            })
            .collect();
        Self { capitals }
    }

    /// How many fort and town capitals hold banners.
    pub fn len(&self) -> usize {
        self.capitals.len()
    }

    /// Whether no capital holds banners.
    pub fn is_empty(&self) -> bool {
        self.capitals.is_empty()
    }

    /// Sends each capital whose place `owns` holds while its territory has an owner in
    /// `territories`, with that owner; takes it away when the territory has none.
    pub(super) fn show(
        &mut self,
        stations: &mut Stations,
        territories: &Territories,
        owns: impl Fn(Position) -> bool,
    ) {
        for capital in &mut self.capitals {
            let [x, y, z] = capital.place;
            let position = Position { x, y, z };
            let owner = territories
                .owner(capital.territory)
                .filter(|_| owns(position));
            match (owner, capital.shown) {
                (None, Some((number, _))) => {
                    stations.remove_camp(number);
                    capital.shown = None;
                }
                (Some(owner), None) => {
                    let members = members_of(capital, owner);
                    let gde_ref = capital.gde_ref;
                    let number = stations.place_camp(|_| Station {
                        gde_ref,
                        position,
                        station_type: String::new(),
                        name: Vec::new(),
                        members,
                    });
                    capital.shown = Some((number, owner.guild_id));
                }
                (Some(owner), Some((number, shown))) if shown != owner.guild_id => {
                    let changed = ownerships(capital, owner);
                    let merged = changed.clone();
                    stations.change_camp(
                        number,
                        |members| {
                            for change in &merged {
                                members
                                    .iter_mut()
                                    .filter(|member| member.component == change.component)
                                    .for_each(|member| *member = change.clone());
                            }
                        },
                        changed,
                    );
                    capital.shown = Some((number, owner.guild_id));
                }
                (Some(_), Some(_)) | (None, None) => {}
            }
        }
    }
}

/// The banner capitals by territory, for tests.
#[cfg(test)]
fn territories_of(banners: &TerritoryBanners) -> std::collections::BTreeMap<u16, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for capital in &banners.capitals {
        *counts.entry(capital.territory).or_insert(0) += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use nw_content::crafting::StructureCosts;
    use nw_content::town_props::TownProps;
    use nw_messages::CLAIM_KEYS;

    const TERRITORY: u16 = 5;
    /// Observed: the `Siege_Fort_Reekwater` capital of the level.
    const FORT_GUID: &str = "5aa67717-a39e-c983-cf27-ffce4a1e594d";

    fn capital(slice: &str, id: &str) -> Capital {
        Capital {
            id: id.to_owned(),
            position: [10986.032, 2357.098, 45.6],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: None,
            slice_name: slice.to_owned(),
            variant_name: None,
            slice_asset_id: String::new(),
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

    #[test]
    fn a_fort_capital_is_sent_with_its_owner_while_owned() {
        let mut banners = TerritoryBanners::of_level(&[
            capital("Structures/Siege/Siege_Fort_Reekwater", FORT_GUID),
            capital("Structures/Siege/Siege_Something_Else", FORT_GUID),
        ]);
        assert_eq!(banners.len(), 1);
        let mut stations = Stations::build(&[], &StructureCosts::default(), &TownProps::default());
        let mut territories = Territories::default();
        banners.show(&mut stations, &territories, |_| true);
        assert!(banners.capitals[0].shown.is_none(), "no owner: not sent");

        territories.read_again_for_test(vec![owner(1)]);
        banners.show(&mut stations, &territories, |_| true);
        let (number, _) = banners.capitals[0].shown.expect("sent");
        let members = stations.members(number).expect("an entity");
        let Some(MemberState::GdeMetadata(card)) = members.first().map(|member| &member.state)
        else {
            panic!("a card first");
        };
        assert_eq!(card.asset, None, "the level form");
        let id = capital_id(FORT_GUID).expect("an id");
        assert_eq!(card.gde_ref, Some(gde_ref_of(id)));
        let owned: Vec<u64> = members
            .iter()
            .filter_map(|member| match &member.state {
                MemberState::Ownership(state) => {
                    assert_eq!(state.guild_id, Some([1; 16]));
                    Some(member.component)
                }
                _ => None,
            })
            .collect();
        assert_eq!(owned, FORT_OWNERSHIP);

        territories.read_again_for_test(vec![owner(2)]);
        banners.show(&mut stations, &territories, |_| true);
        assert_eq!(
            banners.capitals[0].shown,
            Some((number, [2; 16])),
            "the same entity"
        );

        territories.read_again_for_test(Vec::new());
        banners.show(&mut stations, &territories, |_| true);
        assert!(banners.capitals[0].shown.is_none());
        assert!(stations.members(number).is_none(), "taken away");
    }

    #[test]
    fn every_territory_has_its_fort_and_town_in_the_level() {
        let layout = nw_content::layout::repo_layout();
        let world = nw_world::WorldFile::load(&layout, nw_content::layout::OPEN_WORLD_LEVEL)
            .expect("world file");
        let banners = TerritoryBanners::of_level(&world.capitals);
        let expected: std::collections::BTreeMap<u16, usize> =
            CLAIM_KEYS.iter().map(|key| (*key, 2)).collect();
        assert_eq!(territories_of(&banners), expected);
    }
}
