// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: the routes a character drew on its world map (world migrations 5005 and 0060).
//! They belong to the progression ([`crate::SavedProgression`]): loaded and saved with it, in
//! its transaction.

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::batch::insert_rows;
use crate::error::DbError;
use crate::progression::from_column;

/// One map route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedMapRoute {
    /// Its id, 1 or more, unique per character.
    pub id: u16,
    /// Its name.
    pub name: String,
    /// Its colour, an index into the client's list.
    pub color: u8,
    /// Whether its last waypoint joins its first.
    pub looped: bool,
    /// Whether it is drawn.
    pub shown: bool,
    /// Its waypoints in order: x and y in whole metres on the map, and an icon (0 a plain dot,
    /// 1 and more an icon of the client's list, from 1; world migration 5005).
    pub points: Vec<(i32, i32, u8)>,
}

type RouteRow = (i16, String, i16, bool, bool, Vec<i32>, Vec<i16>);

/// The map routes of `character_id`, by id.
pub(crate) async fn character_map_routes(
    world: &PgPool,
    character_id: Uuid,
) -> Result<Vec<SavedMapRoute>, DbError> {
    let rows: Vec<RouteRow> = sqlx::query_as(
        "SELECT route, name, color, looped, shown, points, icons FROM character_map_route \
         WHERE character_id = $1 ORDER BY route",
    )
    .bind(character_id)
    .fetch_all(world)
    .await?;
    rows.into_iter()
        .map(|(id, name, color, looped, shown, points, icons)| {
            // A route saved before its icons (or with fewer) has dots.
            let points = points
                .chunks_exact(2)
                .enumerate()
                .map(|(at, pair)| {
                    let icon = icons.get(at).copied().unwrap_or(0);
                    Ok((
                        pair[0],
                        pair[1],
                        from_column(i64::from(icon), "map route icon")?,
                    ))
                })
                .collect::<Result<_, DbError>>()?;
            Ok(SavedMapRoute {
                id: from_column(i64::from(id), "map route")?,
                name,
                color: from_column(i64::from(color), "map route color")?,
                looped,
                shown,
                points,
            })
        })
        .collect()
}

/// Replaces the map routes of `character_id` with `routes`, in `transaction`.
pub(crate) async fn save_character_map_routes(
    transaction: &mut Transaction<'_, Postgres>,
    character_id: Uuid,
    routes: &[SavedMapRoute],
) -> Result<(), DbError> {
    sqlx::query("DELETE FROM character_map_route WHERE character_id = $1")
        .bind(character_id)
        .execute(&mut **transaction)
        .await?;
    let rows = routes
        .iter()
        .map(|route| {
            let id =
                i16::try_from(route.id).map_err(|_| DbError::OutOfRange { field: "map route" })?;
            let points: Vec<i32> = route.points.iter().flat_map(|&(x, y, _)| [x, y]).collect();
            let icons: Vec<i16> = route
                .points
                .iter()
                .map(|&(_, _, icon)| i16::from(icon))
                .collect();
            Ok((route, id, points, icons))
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    insert_rows(
        transaction,
        "INSERT INTO character_map_route \
         (character_id, route, name, color, looped, shown, points, icons) ",
        &rows,
        |row, (route, id, points, icons)| {
            row.push_bind(character_id)
                .push_bind(*id)
                .push_bind(&route.name)
                .push_bind(i16::from(route.color))
                .push_bind(route.looped)
                .push_bind(route.shown)
                .push_bind(points)
                .push_bind(icons);
        },
    )
    .await?;
    Ok(())
}
