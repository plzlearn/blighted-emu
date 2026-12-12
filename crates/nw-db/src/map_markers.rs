// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: the named markers a character placed on its world map (world migration 0057). They
//! belong to the progression ([`crate::SavedProgression`]): loaded and saved with it, in its
//! transaction.

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::batch::insert_rows;
use crate::error::DbError;
use crate::progression::from_column;

/// One map marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedMapMarker {
    /// Its id, 1 or more, unique per character.
    pub id: u16,
    /// Its position on the map, in whole metres.
    pub x: i32,
    /// Its position on the map, in whole metres.
    pub y: i32,
    /// Its colour, an index into the client's list.
    pub color: u8,
    /// Its icon, an index into the client's list.
    pub icon: u8,
    /// Its name.
    pub name: String,
}

type MarkerRow = (i16, i32, i32, i16, i16, String);

/// The map markers of `character_id`, by id.
pub(crate) async fn character_map_markers(
    world: &PgPool,
    character_id: Uuid,
) -> Result<Vec<SavedMapMarker>, DbError> {
    let rows: Vec<MarkerRow> = sqlx::query_as(
        "SELECT marker, x, y, color, icon, name FROM character_map_marker \
         WHERE character_id = $1 ORDER BY marker",
    )
    .bind(character_id)
    .fetch_all(world)
    .await?;
    rows.into_iter()
        .map(|(id, x, y, color, icon, name)| {
            Ok(SavedMapMarker {
                id: from_column(i64::from(id), "map marker")?,
                x,
                y,
                color: from_column(i64::from(color), "map marker color")?,
                icon: from_column(i64::from(icon), "map marker icon")?,
                name,
            })
        })
        .collect()
}

/// Replaces the map markers of `character_id` with `markers`, in `transaction`.
pub(crate) async fn save_character_map_markers(
    transaction: &mut Transaction<'_, Postgres>,
    character_id: Uuid,
    markers: &[SavedMapMarker],
) -> Result<(), DbError> {
    sqlx::query("DELETE FROM character_map_marker WHERE character_id = $1")
        .bind(character_id)
        .execute(&mut **transaction)
        .await?;
    let rows = markers
        .iter()
        .map(|marker| {
            let id = i16::try_from(marker.id).map_err(|_| DbError::OutOfRange {
                field: "map marker",
            })?;
            Ok((marker, id))
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    insert_rows(
        transaction,
        "INSERT INTO character_map_marker (character_id, marker, x, y, color, icon, name) ",
        &rows,
        |row, (marker, id)| {
            row.push_bind(character_id)
                .push_bind(*id)
                .push_bind(marker.x)
                .push_bind(marker.y)
                .push_bind(i16::from(marker.color))
                .push_bind(i16::from(marker.icon))
                .push_bind(&marker.name);
        },
    )
    .await?;
    Ok(())
}
