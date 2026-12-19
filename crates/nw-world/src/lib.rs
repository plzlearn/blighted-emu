// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed New World world data (M1b spec): levels, ground height, spawn and point lists,
//! capitals, the world file, and the level collision file with its search index; the places and
//! level facts that the sim and a client bot both read (door frames, sign boards, gather points,
//! settlements, influence towers, the Outpost Rush and capture the flag maps).

pub mod alias_spawners;
pub mod camps;
pub mod capitals;
pub mod catacomb_tiles;
pub mod claim_plots;
pub mod collision;
pub mod collision_index;
pub mod control_point_rules;
pub mod ctf_maps;
pub mod door_frames;
pub mod dungeon_areas;
pub mod dungeon_scripts;
pub mod effect_areas;
pub mod gather_points;
pub mod height;
pub mod instanced_loot;
pub mod interact_tags;
pub mod interaction_animations;
pub mod level_script;
pub mod map_tiles;
pub mod metadata;
pub mod outpost_rush_maps;
pub mod own_content;
pub mod position;
pub mod quest_volumes;
pub mod quick_courses;
pub mod random_encounters;
pub mod records;
pub mod roads;
pub mod script;
pub mod seasonal_solids;
pub mod seasonal_spawns;
pub mod settlements;
pub mod sign_boards;
pub mod slice_data;
pub mod spawner_slices;
pub mod stations;
pub mod structure_boxes;
pub mod territory_areas;
pub mod time_of_day;
pub mod travel_slices;
pub mod water;
pub mod world_file;

pub use records::WorldFile;
pub mod slice_triggers;
