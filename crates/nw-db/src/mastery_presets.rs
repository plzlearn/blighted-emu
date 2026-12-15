// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: the weapon mastery presets of a character (world migration 5001): for each weapon
//! tree, three tabs of points and mapped slots, the tab the tree is on and the tabs' names
//! (migration 5002). They belong to the
//! progression ([`crate::SavedProgression`]): loaded and saved with it, in its transaction.

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::batch::insert_rows;
use crate::error::DbError;
use crate::progression::from_column;

/// A point of a preset: the weapon mastery of the tree, the tab (0 to 2), the
/// `ProgressionPointId` and its level.
pub type SavedPresetPoint = (String, u8, String, u16);
/// A mapped slot of a preset: the weapon mastery of the tree, the tab, the slot (0 to 2) and the
/// ability's `ProgressionPointId`.
pub type SavedPresetSlot = (String, u8, u8, String);

/// A preset tab's name: the weapon mastery of the tree, the tab and the name.
pub type SavedPresetName = (String, u8, String);

/// A character's mastery presets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedMasteryPresets {
    /// The tab each tree is on, by mastery; a tree not listed is on tab 0.
    pub active: Vec<(String, u8)>,
    /// The points of the tabs, in each tab's assignment order.
    pub points: Vec<SavedPresetPoint>,
    /// The mapped slots of the tabs.
    pub slots: Vec<SavedPresetSlot>,
    /// The names given to tabs (migration 5002); a tab not listed has its default name.
    pub names: Vec<SavedPresetName>,
}

type PointRow = (String, i16, String, i32);
type SlotRow = (String, i16, i16, String);
type ActiveRow = (String, i16);
type NameRow = (String, i16, String);

fn tab(value: i16, field: &'static str) -> Result<u8, DbError> {
    from_column(i64::from(value), field)
}

/// The mastery presets of `character_id`.
pub(crate) async fn character_mastery_presets(
    world: &PgPool,
    character_id: Uuid,
) -> Result<SavedMasteryPresets, DbError> {
    let points: Vec<PointRow> = sqlx::query_as(
        "SELECT mastery, preset, point_id, level FROM character_mastery_preset_point \
         WHERE character_id = $1 ORDER BY mastery, preset, position",
    )
    .bind(character_id)
    .fetch_all(world)
    .await?;
    let slots: Vec<SlotRow> = sqlx::query_as(
        "SELECT mastery, preset, slot, ability FROM character_mastery_preset_slot \
         WHERE character_id = $1 ORDER BY mastery, preset, slot",
    )
    .bind(character_id)
    .fetch_all(world)
    .await?;
    let active: Vec<ActiveRow> = sqlx::query_as(
        "SELECT mastery, preset FROM character_mastery_preset_active \
         WHERE character_id = $1 ORDER BY mastery",
    )
    .bind(character_id)
    .fetch_all(world)
    .await?;
    let names: Vec<NameRow> = sqlx::query_as(
        "SELECT mastery, preset, name FROM character_mastery_preset_name \
         WHERE character_id = $1 ORDER BY mastery, preset",
    )
    .bind(character_id)
    .fetch_all(world)
    .await?;
    Ok(SavedMasteryPresets {
        names: names
            .into_iter()
            .map(|(mastery, preset, name)| Ok((mastery, tab(preset, "preset")?, name)))
            .collect::<Result<_, DbError>>()?,
        active: active
            .into_iter()
            .map(|(mastery, preset)| Ok((mastery, tab(preset, "preset")?)))
            .collect::<Result<_, DbError>>()?,
        points: points
            .into_iter()
            .map(|(mastery, preset, point, level)| {
                Ok((
                    mastery,
                    tab(preset, "preset")?,
                    point,
                    from_column(i64::from(level), "preset point level")?,
                ))
            })
            .collect::<Result<_, DbError>>()?,
        slots: slots
            .into_iter()
            .map(|(mastery, preset, slot, ability)| {
                Ok((
                    mastery,
                    tab(preset, "preset")?,
                    tab(slot, "preset slot")?,
                    ability,
                ))
            })
            .collect::<Result<_, DbError>>()?,
    })
}

/// Replaces the mastery presets of `character_id` with `presets`, in `transaction`.
pub(crate) async fn save_character_mastery_presets(
    transaction: &mut Transaction<'_, Postgres>,
    character_id: Uuid,
    presets: &SavedMasteryPresets,
) -> Result<(), DbError> {
    for delete in [
        "DELETE FROM character_mastery_preset_point WHERE character_id = $1",
        "DELETE FROM character_mastery_preset_slot WHERE character_id = $1",
        "DELETE FROM character_mastery_preset_active WHERE character_id = $1",
        "DELETE FROM character_mastery_preset_name WHERE character_id = $1",
    ] {
        sqlx::query(delete)
            .bind(character_id)
            .execute(&mut **transaction)
            .await?;
    }
    let points = presets
        .points
        .iter()
        .enumerate()
        .map(|(position, point)| {
            Ok((
                point,
                i32::try_from(position).map_err(|_| DbError::OutOfRange {
                    field: "preset point position",
                })?,
            ))
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    insert_rows(
        transaction,
        "INSERT INTO character_mastery_preset_point \
         (character_id, mastery, preset, point_id, level, position) ",
        &points,
        |row, ((mastery, preset, point, level), position)| {
            row.push_bind(character_id)
                .push_bind(mastery)
                .push_bind(i16::from(*preset))
                .push_bind(point)
                .push_bind(i32::from(*level))
                .push_bind(*position);
        },
    )
    .await?;
    insert_rows(
        transaction,
        "INSERT INTO character_mastery_preset_slot \
         (character_id, mastery, preset, slot, ability) ",
        &presets.slots,
        |row, (mastery, preset, slot, ability)| {
            row.push_bind(character_id)
                .push_bind(mastery)
                .push_bind(i16::from(*preset))
                .push_bind(i16::from(*slot))
                .push_bind(ability);
        },
    )
    .await?;
    insert_rows(
        transaction,
        "INSERT INTO character_mastery_preset_active (character_id, mastery, preset) ",
        &presets.active,
        |row, (mastery, preset)| {
            row.push_bind(character_id)
                .push_bind(mastery)
                .push_bind(i16::from(*preset));
        },
    )
    .await?;
    insert_rows(
        transaction,
        "INSERT INTO character_mastery_preset_name (character_id, mastery, preset, name) ",
        &presets.names,
        |row, (mastery, preset, name)| {
            row.push_bind(character_id)
                .push_bind(mastery)
                .push_bind(i16::from(*preset))
                .push_bind(name);
        },
    )
    .await?;
    Ok(())
}
