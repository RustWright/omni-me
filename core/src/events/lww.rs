//! Folding in edit-time order, whatever order events arrive in: `docs/src/sync.md`
//! § "Edit-time order". Each guarded field keeps a stamp in `edit_stamps`, outside the
//! projection's own rows, so no reader, screen or assistant query ever sees one.

use super::store::{Event, EventError};
use crate::db::Database;

/// A query being built, for helpers that take the caller's binds as a closure.
pub type Query<'a> = surrealdb::method::Query<'a, surrealdb::engine::local::Db>;

/// Defined by every projection that guards a field; idempotent.
pub const STAMPS_SCHEMA: &str = "DEFINE TABLE IF NOT EXISTS edit_stamps SCHEMALESS;
     DEFINE INDEX IF NOT EXISTS edit_stamps_tb ON edit_stamps FIELDS tb;";

/// An event's place in edit-time order (ruling 140): the authoring time in UTC to the
/// nanosecond, then the event id, so a tie resolves the same way on every node. Fixed width,
/// so string order is time order.
pub fn edit_key(event: &Event) -> String {
    format!(
        "{}|{}",
        event.timestamp.format("%Y-%m-%dT%H:%M:%S%.9fZ"),
        event.id
    )
}

/// The stamp id for one field of one record.
pub fn stamp_id(table: &str, record: &str, field: &str) -> String {
    format!("{table}/{record}/{field}")
}

/// The tombstone id for a record removed for good (ruling 142).
pub fn tombstone_id(table: &str, record: &str) -> String {
    stamp_id(table, record, "deleted")
}

/// `body` runs, and the stamp bound as `$<stamp>` moves to `$<key>`, only when `$<key>` is at
/// least the stamp: equal re-applies the same event, which every guarded body tolerates.
/// `table` is the projection table the stamp belongs to, so a rebuild can clear it.
pub fn guarded(table: &str, stamp: &str, key: &str, body: &str) -> String {
    format!(
        "IF ((SELECT VALUE at FROM type::record('edit_stamps', ${stamp}))[0] ?? '') <= ${key} {{
            {body};
            UPSERT type::record('edit_stamps', ${stamp}) SET at = ${key}, tb = '{table}';
        }};"
    )
}

/// One record's write: an UPSERT setting `defaults` (which must keep every held value), then
/// each `(field, SET clause)` guarded by that field's stamp, bound by [`bind_stamps`] under
/// `prefix`. The edit key is `$key`; the record id is `$<rec>`.
///
/// Without `defaults` the write runs only on a row that exists. A guard over an UPDATE that
/// matched nothing would still move the stamp, and the create arriving later would then lose
/// every field to an edit that never landed.
pub fn record_write(
    table: &str,
    rec: &str,
    defaults: Option<&str>,
    fields: &[(&str, &str)],
    prefix: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(defaults) = defaults {
        out.push(format!(
            "UPSERT type::record('{table}', ${rec}) SET {defaults};"
        ));
    }
    for (i, (_, set)) in fields.iter().enumerate() {
        let write = guarded(
            table,
            &format!("{prefix}_{i}"),
            "key",
            &format!("UPDATE type::record('{table}', ${rec}) SET {set}"),
        );
        out.push(match defaults {
            Some(_) => write,
            None => format!("IF record::exists(type::record('{table}', ${rec})) {{ {write} }};"),
        });
    }
    out
}

/// Bind the stamps [`record_write`] named.
pub fn bind_stamps<'a>(
    mut q: Query<'a>,
    table: &str,
    record: &str,
    fields: &[(&str, &str)],
    prefix: &str,
) -> Query<'a> {
    for (i, (field, _)) in fields.iter().enumerate() {
        q = q.bind((format!("{prefix}_{i}"), stamp_id(table, record, field)));
    }
    q
}

/// `body` runs only while the record bound as `$<tomb>` has no tombstone.
pub fn unless_deleted(tomb: &str, body: &str) -> String {
    format!("IF !record::exists(type::record('edit_stamps', ${tomb})) {{ {body}; }};")
}

/// Lay the tombstone bound as `$<tomb>`. Never lifted (ruling 142).
pub fn bury(table: &str, tomb: &str) -> String {
    format!("UPSERT type::record('edit_stamps', ${tomb}) SET at = 'deleted', tb = '{table}';")
}

/// `statements` as one transaction: a guard and the write it gates must land together.
pub fn transaction(statements: &[String]) -> String {
    format!(
        "BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;",
        statements.join("\n")
    )
}

/// `updated_at` only ever moves forward, whatever order its events fold in.
pub const TOUCH_UPDATED_AT: &str = "updated_at = IF updated_at != NONE AND updated_at > type::datetime($ts) \
     { updated_at } ELSE { type::datetime($ts) }";

/// `created_at` only ever moves back.
pub const KEEP_EARLIEST_CREATED_AT: &str = "created_at = IF created_at != NONE AND created_at < type::datetime($ts) \
     { created_at } ELSE { type::datetime($ts) }";

/// Drop the stamps of `tables`, beside the rows a rebuild clears.
pub async fn clear_stamps(db: &Database, tables: &[&str]) -> Result<(), EventError> {
    db.query(STAMPS_SCHEMA).await?.check()?;
    db.query("DELETE edit_stamps WHERE tb IN $tables")
        .bind((
            "tables",
            tables.iter().map(|t| t.to_string()).collect::<Vec<_>>(),
        ))
        .await?
        .check()?;
    Ok(())
}

/// The stamp held for `id`, or `None`. For read-modify-write folds that decide in Rust.
pub async fn held(db: &Database, id: &str) -> Result<Option<String>, EventError> {
    let mut resp = db
        .query("SELECT VALUE at FROM type::record('edit_stamps', $id)")
        .bind(("id", id.to_string()))
        .await?
        .check()?;
    let rows: Vec<Option<String>> = resp.take(0)?;
    Ok(rows.into_iter().next().flatten())
}

/// Move the stamp `id` to `key`. Pair with [`held`] inside one fold; `ProjectionRunner`
/// applies one event at a time per database, so the pair cannot interleave with another fold.
pub async fn stamp(db: &Database, table: &str, id: &str, key: &str) -> Result<(), EventError> {
    db.query("UPSERT type::record('edit_stamps', $id) SET at = $key, tb = $tb")
        .bind(("id", id.to_string()))
        .bind(("key", key.to_string()))
        .bind(("tb", table.to_string()))
        .await?
        .check()?;
    Ok(())
}

/// Whether `key` is at least the stamp `id` holds: the Rust-side form of [`guarded`].
pub async fn wins(db: &Database, id: &str, key: &str) -> Result<bool, EventError> {
    Ok(held(db, id).await?.is_none_or(|at| key >= at.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(secs: i64, nanos: u32, id: &str) -> Event {
        Event {
            id: id.into(),
            event_type: "t".into(),
            aggregate_id: "a".into(),
            timestamp: chrono::Utc.timestamp_opt(secs, nanos).unwrap(),
            device_id: "d".into(),
            payload: serde_json::json!({}),
            received_at: None,
        }
    }

    #[test]
    fn keys_sort_by_time_then_id() {
        let early = edit_key(&at(1_000, 5, "Z"));
        let late = edit_key(&at(1_000, 50, "A"));
        assert!(early < late, "{early} vs {late}");
        assert!(edit_key(&at(1_000, 5, "A")) < early);
        assert!(edit_key(&at(999, 999_999_999, "Z")) < early);
    }
}
