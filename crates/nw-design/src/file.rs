// SPDX-License-Identifier: AGPL-3.0-or-later
//! The design file model: kinds, actions, one file, and the set of all files.

use std::fmt;
use std::path::PathBuf;

use nw_content::Tables;
use nw_content::generated::{
    ArmorItemDefinitions, ConsumableItemDefinitions, ConversationStateData, LootTablesData,
    MasterItemDefinitions, NPCData, ObjectiveTasks, Objectives, PerkData, ShopData, VariationData,
    VitalsBaseData, WeaponItemDefinitions,
};
use nw_content::table::{FromDatasheet, Table};
use serde::de::{self, DeserializeOwned, Visitor};
use serde::{Deserialize, Serialize};

/// What a design file changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A `MasterItemDefinitions` row.
    Item,
    /// A `WeaponItemDefinitions` row.
    Weapon,
    /// An `ArmorItemDefinitions` row.
    Armor,
    /// A `ConsumableItemDefinitions` row.
    Consumable,
    /// A `PerkData` row.
    Perk,
    /// A `LootTablesData` row.
    LootTable,
    /// A `VitalsBaseData` row (a mob type, with its loot table, drop chance and loot tags).
    Mob,
    /// An `NPCData` row.
    Npc,
    /// An `Objectives` row.
    Objective,
    /// An `ObjectiveTasks` row.
    ObjectiveTask,
    /// A retail creature spawn point of a world file.
    SpawnPoint,
    /// A retail NPC point of a world file.
    NpcPoint,
    /// An AI profile: a behaviour and brain numbers for spawns (spec section 6.5).
    AiProfile,
    /// A patrol path of one level (spec section 6.4).
    Path,
    /// New mob spawns of one level, with their profile and path (spec section 7.1).
    SpawnGroup,
    /// A visual block script of one level (spec section 7.5).
    Script,
    /// An event of one level: waves of mobs a GM starts (spec section 8.3).
    Event,
    /// A row of the NPC variation table (`VariationData`, table `NPC`): an NPC's model, name and
    /// NPC row. Added looks go at the end of that table, as the client's own copy gets them.
    NpcLook,
    /// A `ShopData` row.
    Shop,
    /// A `ConversationStateData` row: what talking to an NPC offers (`Open_Shop`).
    ConversationState,
    /// The stock of one shop: its items, prices, purchase limits and rotation.
    ShopStock,
    /// An NPC look the sims place on one level.
    NpcSpawn,
}

/// Every kind with its name in files and its folder under the design folder. Point kinds add
/// `/<map>` to the folder.
const KINDS: [(Kind, &str, &str); 22] = [
    (Kind::Item, "item", "items"),
    (Kind::Weapon, "weapon", "items/weapons"),
    (Kind::Armor, "armor", "items/armor"),
    (Kind::Consumable, "consumable", "items/consumables"),
    (Kind::Perk, "perk", "perks"),
    (Kind::LootTable, "loot_table", "loot/tables"),
    (Kind::Mob, "mob", "mobs"),
    (Kind::Npc, "npc", "npcs/types"),
    (Kind::Objective, "objective", "quests"),
    (Kind::ObjectiveTask, "objective_task", "quests/tasks"),
    (Kind::SpawnPoint, "spawn_point", "spawns"),
    (Kind::NpcPoint, "npc_point", "npcs"),
    (Kind::AiProfile, "ai_profile", "ai"),
    (Kind::Path, "path", "paths"),
    (Kind::SpawnGroup, "spawn_group", "spawns"),
    (Kind::Script, "script", "scripts"),
    (Kind::Event, "event", "events"),
    (Kind::NpcLook, "npc_look", "npcs/looks"),
    (Kind::Shop, "shop", "shops"),
    (
        Kind::ConversationState,
        "conversation_state",
        "npcs/conversations",
    ),
    (Kind::ShopStock, "shop_stock", "shops/stock"),
    (Kind::NpcSpawn, "npc_spawn", "npcs/spawns"),
];

impl Kind {
    /// The kind of a file's `kind` value.
    pub fn from_name(name: &str) -> Option<Self> {
        KINDS
            .iter()
            .find(|(_, known, _)| *known == name)
            .map(|(kind, _, _)| *kind)
    }

    /// The name used in files.
    pub fn name(self) -> &'static str {
        Self::entry(self).1
    }

    /// The folder of this kind under the design folder; point kinds add `/<map>`.
    pub fn folder(self) -> &'static str {
        Self::entry(self).2
    }

    /// The kind whose folder holds the design file `path` (relative to the design folder);
    /// `spawns/<map>/` gives [`Kind::SpawnGroup`], whose folder spawn point changes share. `None`
    /// outside every kind folder.
    pub fn of_path(path: &std::path::Path) -> Option<Self> {
        let folder = path.parent()?;
        KINDS
            .iter()
            .rev()
            .find(|(kind, _, name)| {
                let own = std::path::Path::new(name);
                if kind.needs_map() {
                    folder.parent() == Some(own)
                } else {
                    folder == own
                }
            })
            .map(|(kind, _, _)| *kind)
    }

    /// True for the retail world file point kinds.
    pub fn is_point(self) -> bool {
        matches!(self, Self::SpawnPoint | Self::NpcPoint)
    }

    /// True for the kinds that the client data does not have: only design files make them.
    pub fn is_own(self) -> bool {
        matches!(
            self,
            Self::AiProfile
                | Self::Path
                | Self::SpawnGroup
                | Self::Script
                | Self::Event
                | Self::ShopStock
                | Self::NpcSpawn
        )
    }

    /// True for the kinds of one level: their files name it with `map` and lie in
    /// `<folder>/<map>/`.
    pub fn needs_map(self) -> bool {
        self.is_point()
            || matches!(
                self,
                Self::Path | Self::SpawnGroup | Self::Script | Self::Event | Self::NpcSpawn
            )
    }

    /// True for the kinds of one level whose files make the design step write a merged world
    /// file of their level; NPC spawns go only into the design data.
    pub fn merges_world(self) -> bool {
        self.needs_map() && self != Self::NpcSpawn
    }

    /// True when files of this kind may use `action`. Retail points can only be changed or
    /// disabled (new spawns come with spawn groups); own kinds can only be added.
    pub fn allows(self, action: Action) -> bool {
        if self.is_own() {
            action == Action::Add
        } else {
            !self.is_point() || action != Action::Add
        }
    }

    fn entry(self) -> &'static (Kind, &'static str, &'static str) {
        KINDS
            .iter()
            .find(|(kind, _, _)| *kind == self)
            .expect("KINDS lists every kind")
    }

    /// Calls `visitor` with the row type of a table kind; `None` for point kinds.
    pub(crate) fn visit_row<V: RowVisitor>(self, visitor: V) -> Option<V::Output> {
        Some(match self {
            Self::Item => visitor.visit::<MasterItemDefinitions>(),
            Self::Weapon => visitor.visit::<WeaponItemDefinitions>(),
            Self::Armor => visitor.visit::<ArmorItemDefinitions>(),
            Self::Consumable => visitor.visit::<ConsumableItemDefinitions>(),
            Self::Perk => visitor.visit::<PerkData>(),
            Self::LootTable => visitor.visit::<LootTablesData>(),
            Self::Mob => visitor.visit::<VitalsBaseData>(),
            Self::Npc => visitor.visit::<NPCData>(),
            Self::Objective => visitor.visit::<Objectives>(),
            Self::ObjectiveTask => visitor.visit::<ObjectiveTasks>(),
            Self::NpcLook => visitor.visit::<VariationData>(),
            Self::Shop => visitor.visit::<ShopData>(),
            Self::ConversationState => visitor.visit::<ConversationStateData>(),
            Self::SpawnPoint
            | Self::NpcPoint
            | Self::AiProfile
            | Self::Path
            | Self::SpawnGroup
            | Self::Script
            | Self::Event
            | Self::ShopStock
            | Self::NpcSpawn => {
                return None;
            }
        })
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// What a design file does to its record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Replaces the named fields of the client record.
    Override,
    /// Makes a new record.
    Add,
    /// Removes the client record.
    Disable,
}

impl Action {
    /// The action of a file's `action` value.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "override" => Some(Self::Override),
            "add" => Some(Self::Add),
            "disable" => Some(Self::Disable),
            _ => None,
        }
    }
}

/// One loaded design file.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DesignFile {
    /// The file, relative to the design folder, with `/` separators.
    pub path: PathBuf,
    /// What it changes.
    pub kind: Kind,
    /// What it does.
    pub action: Action,
    /// The record id (the point key for point kinds).
    pub id: String,
    /// The client record an `add` starts from.
    pub base: Option<String>,
    /// The level of a point kind.
    pub map: Option<String>,
    /// Every key except the header keys.
    pub fields: toml::Table,
    /// The version of the file text ([`crate::file_version`]); a page sends it back so a save
    /// replaces only the text it opened.
    pub version: String,
}

/// Every design file, sorted by kind, then id, then path.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DesignSet {
    /// The files.
    pub files: Vec<DesignFile>,
}

/// A client row type that design files can change.
pub(crate) trait Row: FromDatasheet + Serialize + DeserializeOwned + Clone {
    /// The serde name of the id field.
    const KEY_FIELD: &'static str;
    /// The `unique_id` of the one table of this type that files change, when the type serves
    /// several kinds of tables (the variation tables): rows of the others are not records of
    /// the kind, and an `add` goes at the end of that table instead of the design table.
    const OWN_TABLE: Option<&'static str> = None;
    /// The id of the row.
    fn key(&self) -> &str;
    /// Sets the id of the row.
    fn set_key(&mut self, key: String);
    /// The table list of this type in `tables`.
    fn tables_mut(tables: &mut Tables) -> &mut Vec<Table<Self>>;
    /// The table list of this type in `tables`, to read.
    fn tables(tables: &Tables) -> &Vec<Table<Self>>;
}

macro_rules! row {
    ($ty:ty, $key:ident, $list:ident) => {
        impl Row for $ty {
            const KEY_FIELD: &'static str = stringify!($key);
            fn key(&self) -> &str {
                &self.$key
            }
            fn set_key(&mut self, key: String) {
                self.$key = key;
            }
            fn tables_mut(tables: &mut Tables) -> &mut Vec<Table<Self>> {
                &mut tables.$list
            }
            fn tables(tables: &Tables) -> &Vec<Table<Self>> {
                &tables.$list
            }
        }
    };
}

row!(MasterItemDefinitions, item_id, master_item_definitions);
row!(WeaponItemDefinitions, weapon_id, weapon_item_definitions);
row!(ArmorItemDefinitions, weapon_id, armor_item_definitions);
row!(
    ConsumableItemDefinitions,
    consumable_id,
    consumable_item_definitions
);
row!(PerkData, perk_id, perk_data);
row!(LootTablesData, loot_table_id, loot_tables_data);
row!(VitalsBaseData, vitals_id, vitals_base_data);
row!(NPCData, npc_id, npc_data);
row!(Objectives, objective_id, objectives);
row!(ObjectiveTasks, task_id, objective_tasks);
row!(ShopData, shop_id, shop_data);

/// A row type whose id column is optional: a row without an id has the id "" (no file can name
/// it, as a file's id is never empty).
macro_rules! optional_key_row {
    ($ty:ty, $key:ident, $list:ident, $own_table:expr) => {
        impl Row for $ty {
            const KEY_FIELD: &'static str = stringify!($key);
            const OWN_TABLE: Option<&'static str> = $own_table;
            fn key(&self) -> &str {
                self.$key.as_deref().unwrap_or_default()
            }
            fn set_key(&mut self, key: String) {
                self.$key = Some(key);
            }
            fn tables_mut(tables: &mut Tables) -> &mut Vec<Table<Self>> {
                &mut tables.$list
            }
            fn tables(tables: &Tables) -> &Vec<Table<Self>> {
                &tables.$list
            }
        }
    };
}

/// The `unique_id` of the NPC variation table (`javelindata_variations_npcs`).
pub const NPC_VARIATION_TABLE: &str = "NPC";

optional_key_row!(
    VariationData,
    variant_id,
    variation_data,
    Some(NPC_VARIATION_TABLE)
);
optional_key_row!(
    ConversationStateData,
    conversation_state_id,
    conversation_state_data,
    None
);

/// True when `table` holds records of `T` (every table, or only `T::OWN_TABLE`).
pub(crate) fn is_record_table<T: Row>(table: &Table<T>) -> bool {
    T::OWN_TABLE.is_none_or(|own| table.unique_id.eq_ignore_ascii_case(own))
}

/// Work done with the row type of a kind ([`Kind::visit_row`]).
pub(crate) trait RowVisitor {
    /// The result.
    type Output;
    /// Runs with row type `T`.
    fn visit<T: Row>(self) -> Self::Output;
}

/// The serde field names of struct `T`, in struct order; empty when `T` is not a struct.
pub fn struct_fields<T: DeserializeOwned>() -> &'static [&'static str] {
    match T::deserialize(FieldGrab) {
        Err(FieldGrabError::Fields(fields)) => fields,
        _ => &[],
    }
}

/// A deserializer that only asks a struct for its field list.
struct FieldGrab;

#[derive(Debug)]
enum FieldGrabError {
    Fields(&'static [&'static str]),
    NotAStruct,
}

impl fmt::Display for FieldGrabError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("field list read")
    }
}

impl std::error::Error for FieldGrabError {}

impl de::Error for FieldGrabError {
    fn custom<T: fmt::Display>(_: T) -> Self {
        Self::NotAStruct
    }
}

impl<'de> de::Deserializer<'de> for FieldGrab {
    type Error = FieldGrabError;

    fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
        Err(FieldGrabError::NotAStruct)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        fields: &'static [&'static str],
        _: V,
    ) -> Result<V::Value, Self::Error> {
        Err(FieldGrabError::Fields(fields))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier
        ignored_any
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_fields_lists_the_serde_names_in_order() {
        let fields = struct_fields::<LootTablesData>();
        assert_eq!(fields.first(), Some(&"and_or"));
        assert!(fields.contains(&"loot_table_id"));
        assert!(struct_fields::<ObjectiveTasks>().contains(&"type"));
    }

    #[test]
    fn a_non_struct_has_no_fields() {
        assert!(struct_fields::<u32>().is_empty());
    }

    #[test]
    fn every_kind_has_a_name_that_reads_back() {
        for (kind, name, _) in KINDS {
            assert_eq!(Kind::from_name(name), Some(kind));
            assert_eq!(kind.name(), name);
        }
    }

    #[test]
    fn points_cannot_be_added() {
        assert!(!Kind::SpawnPoint.allows(Action::Add));
        assert!(Kind::SpawnPoint.allows(Action::Disable));
        assert!(Kind::LootTable.allows(Action::Add));
    }

    #[test]
    fn a_path_names_the_kind_of_its_folder() {
        use std::path::Path;
        assert_eq!(Kind::of_path(Path::new("items/a.toml")), Some(Kind::Item));
        assert_eq!(
            Kind::of_path(Path::new("items/weapons/a.toml")),
            Some(Kind::Weapon)
        );
        assert_eq!(
            Kind::of_path(Path::new("paths/lv/a.toml")),
            Some(Kind::Path)
        );
        assert_eq!(
            Kind::of_path(Path::new("spawns/lv/a.toml")),
            Some(Kind::SpawnGroup)
        );
        assert_eq!(Kind::of_path(Path::new("ai/a.toml")), Some(Kind::AiProfile));
        assert_eq!(Kind::of_path(Path::new("paths/a.toml")), None);
        assert_eq!(Kind::of_path(Path::new("todo.toml")), None);
    }
}
