// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-row INSERTs: one statement for many rows instead of one per row.

use sqlx::query_builder::Separated;
use sqlx::{PgConnection, Postgres, QueryBuilder};

use crate::error::DbError;

/// Rows per statement: well under PostgreSQL's 65 535 binds for the few columns our rows have.
const ROWS_PER_STATEMENT: usize = 1_000;

/// Inserts `rows` in order with `head` (`INSERT INTO table (columns) `), `bind` pushing the
/// values of one row; no rows, no statement.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub(crate) async fn insert_rows<T>(
    connection: &mut PgConnection,
    head: &'static str,
    rows: &[T],
    mut bind: impl FnMut(&mut Separated<'_, Postgres, &'static str>, &T),
) -> Result<(), DbError> {
    for chunk in rows.chunks(ROWS_PER_STATEMENT) {
        let mut builder = QueryBuilder::<Postgres>::new(head);
        builder.push_values(chunk, |mut row, value| bind(&mut row, value));
        // Every row count is its own SQL: kept out of the statement cache.
        builder
            .build()
            .persistent(false)
            .execute(&mut *connection)
            .await?;
    }
    Ok(())
}
