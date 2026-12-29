use async_trait::async_trait;
use surrealdb::types::SurrealValue;

use crate::db::Database;
use crate::people::{
    AddressConfirmedPayload, FactRecordedPayload, FactRetractedPayload, MentionAnswer,
    MentionAnsweredPayload, MentionExcludedPayload, MentionRecordedPayload, PersonAddedPayload,
    PersonMergeSetPayload, PersonRemovedPayload, PersonUpdatedPayload, SourceKind,
};

use super::lww;
use super::projection::Projection;
use super::store::{Event, EventError};

/// The value an edit of a person left on its stamp, for a create that folds after it.
fn carried(stamp: &str) -> String {
    format!("(SELECT VALUE value FROM type::record('edit_stamps', ${stamp}))[0]")
}

/// A guarded edit of one person field that also leaves its value on the stamp: a row needs a
/// name, so it is never created here, and the create that folds later starts from the value.
fn carry(stamp: &str, field: &str, value: &str) -> String {
    lww::guarded(
        "people",
        stamp,
        "key",
        &format!(
            "UPDATE type::record('people', $id) SET {field} = {value};
             UPSERT type::record('edit_stamps', ${stamp}) SET value = {value}"
        ),
    )
}

/// Bind the edit key and the three person-field stamps every person write names.
fn person_stamps<'a>(q: lww::Query<'a>, event: &Event, person: &str) -> lww::Query<'a> {
    q.bind(("key", lww::edit_key(event)))
        .bind(("s_name", lww::stamp_id("people", person, "name")))
        .bind((
            "s_provisional",
            lww::stamp_id("people", person, "provisional"),
        ))
        .bind((
            "s_merged_into",
            lww::stamp_id("people", person, "merged_into"),
        ))
        .bind(("s_removed", lww::stamp_id("people", person, "removed")))
}

/// Projection over people, their mentions and the answers about them, and confirmed facts
/// (`docs/src/people.md`). Rows keep ids as written; merges are read through `merged_into`.
pub struct PeopleProjection;

impl PeopleProjection {
    pub const NAME: &'static str = "people";
}

#[async_trait]
impl Projection for PeopleProjection {
    fn name(&self) -> &str {
        Self::NAME
    }

    // 2: fields, answers and toggles fold by edit time (ruling 140); a retraction is final.
    fn version(&self) -> u32 {
        2
    }

    async fn init_schema(&self, db: &Database) -> Result<(), EventError> {
        db.query(
            "DEFINE TABLE IF NOT EXISTS people SCHEMAFULL;
             DEFINE FIELD IF NOT EXISTS name ON people TYPE string;
             DEFINE FIELD IF NOT EXISTS provisional ON people TYPE bool;
             DEFINE FIELD IF NOT EXISTS merged_into ON people TYPE option<string>;
             -- Added without a version bump: rows from before it read as not removed.
             DEFINE FIELD IF NOT EXISTS removed ON people TYPE option<bool>;

             DEFINE TABLE IF NOT EXISTS people_mentions SCHEMAFULL;
             DEFINE FIELD IF NOT EXISTS source_kind ON people_mentions TYPE string;
             DEFINE FIELD IF NOT EXISTS source_id ON people_mentions TYPE string;
             -- YYYY-MM-DD, so it sorts.
             DEFINE FIELD IF NOT EXISTS date ON people_mentions TYPE string;
             DEFINE FIELD IF NOT EXISTS line ON people_mentions TYPE string;
             DEFINE FIELD IF NOT EXISTS name ON people_mentions TYPE string;
             DEFINE FIELD IF NOT EXISTS address ON people_mentions TYPE option<string>;
             DEFINE INDEX IF NOT EXISTS idx_people_mention_address ON people_mentions
                 FIELDS address;

             -- One row per mention: the answer in force. Cleared answers are kept as rows.
             DEFINE TABLE IF NOT EXISTS people_answers SCHEMAFULL;
             DEFINE FIELD IF NOT EXISTS body ON people_answers TYPE string;
             DEFINE FIELD IF NOT EXISTS person_id ON people_answers TYPE option<string>;
             DEFINE FIELD IF NOT EXISTS guessed ON people_answers TYPE bool;
             DEFINE FIELD IF NOT EXISTS answered_at ON people_answers TYPE datetime;
             DEFINE INDEX IF NOT EXISTS idx_people_answer_person ON people_answers
                 FIELDS person_id;

             DEFINE TABLE IF NOT EXISTS people_exclusions SCHEMAFULL;
             DEFINE FIELD IF NOT EXISTS mention_id ON people_exclusions TYPE string;
             DEFINE FIELD IF NOT EXISTS person_id ON people_exclusions TYPE string;

             DEFINE TABLE IF NOT EXISTS people_addresses SCHEMAFULL;
             DEFINE FIELD IF NOT EXISTS person_id ON people_addresses TYPE string;

             DEFINE TABLE IF NOT EXISTS people_facts SCHEMAFULL;
             DEFINE FIELD IF NOT EXISTS person_id ON people_facts TYPE string;
             DEFINE FIELD IF NOT EXISTS body ON people_facts TYPE string;
             DEFINE FIELD IF NOT EXISTS recorded_at ON people_facts TYPE datetime;",
        )
        .await?
        .check()?;
        db.query(lww::STAMPS_SCHEMA).await?.check()?;
        Ok(())
    }

    async fn clear_tables(&self, db: &Database) -> Result<(), EventError> {
        db.query(
            "DELETE FROM people; DELETE FROM people_mentions; DELETE FROM people_answers;
             DELETE FROM people_exclusions; DELETE FROM people_addresses;
             DELETE FROM people_facts;",
        )
        .await?
        .check()?;
        lww::clear_stamps(
            db,
            &[
                "people",
                "people_answers",
                "people_exclusions",
                "people_addresses",
                "people_facts",
            ],
        )
        .await
    }

    async fn apply(&self, event: &Event, db: &Database) -> Result<(), EventError> {
        let ts = event.timestamp.to_rfc3339();
        match event.event_type.as_str() {
            "person_added" => {
                let Some(p) = event.payload_as::<PersonAddedPayload>("people") else {
                    return Ok(());
                };
                // An edit that folded before this create left its value on its stamp, and the
                // row starts from it; the create's own values land only where they are later.
                let sql = lww::transaction(&[
                    format!(
                        "UPSERT type::record('people', $id) SET
                            name = name ?? {} ?? $name,
                            provisional = provisional ?? {} ?? $provisional,
                            merged_into = merged_into ?? {},
                            removed = removed ?? {};",
                        carried("s_name"),
                        carried("s_provisional"),
                        carried("s_merged_into"),
                        carried("s_removed"),
                    ),
                    lww::guarded(
                        "people",
                        "s_name",
                        "key",
                        "UPDATE type::record('people', $id) SET name = $name",
                    ),
                    lww::guarded(
                        "people",
                        "s_provisional",
                        "key",
                        "UPDATE type::record('people', $id) SET provisional = $provisional",
                    ),
                ]);
                person_stamps(db.query(sql), event, &p.person_id)
                    .bind(("id", p.person_id))
                    .bind(("name", p.name))
                    .bind(("provisional", p.provisional))
                    .await?
                    .check()?;
            }
            "person_updated" => {
                let Some(p) = event.payload_as::<PersonUpdatedPayload>("people") else {
                    return Ok(());
                };
                let mut statements = Vec::new();
                if p.name.is_some() {
                    statements.push(carry("s_name", "name", "$name"));
                }
                if p.confirmed {
                    statements.push(carry("s_provisional", "provisional", "false"));
                }
                if statements.is_empty() {
                    return Ok(());
                }
                person_stamps(db.query(lww::transaction(&statements)), event, &p.person_id)
                    .bind(("id", p.person_id))
                    .bind(("name", p.name))
                    .await?
                    .check()?;
            }
            "mention_recorded" => {
                let Some(p) = event.payload_as::<MentionRecordedPayload>("people") else {
                    return Ok(());
                };
                db.query(
                    "UPSERT type::record('people_mentions', $id) SET source_kind = $kind,
                        source_id = $source_id, date = $date, line = $line, name = $name,
                        address = $address",
                )
                .bind(("id", p.mention_id))
                .bind(("kind", source_kind(p.source.kind)))
                .bind(("source_id", p.source.id))
                .bind(("date", p.source.date.to_string()))
                .bind(("line", p.line))
                .bind(("name", p.name))
                .bind(("address", p.address.map(|a| a.trim().to_lowercase())))
                .await?
                .check()?;
            }
            "mention_answered" => {
                let Some(p) = event.payload_as::<MentionAnsweredPayload>("people") else {
                    return Ok(());
                };
                // His answers settle among themselves by edit time and always beat a guess. A
                // guess lands only on no standing answer of his, and never over a later one,
                // a clear included.
                let key = lww::edit_key(event);
                let his = lww::stamp_id("people_answers", &p.mention_id, "his");
                let guess = lww::stamp_id("people_answers", &p.mention_id, "guess");
                let lands = if p.guessed {
                    !his_answer_stands(db, &p.mention_id).await?
                        && lww::wins(db, &his, &key).await?
                        && lww::wins(db, &guess, &key).await?
                } else {
                    lww::wins(db, &his, &key).await?
                };
                if !lands {
                    return Ok(());
                }
                let body = serde_json::to_string(&p.answer)
                    .map_err(|e| EventError::Validation(e.to_string()))?;
                db.query(
                    "UPSERT type::record('people_answers', $id) SET body = $body,
                        person_id = $person, guessed = $guessed,
                        answered_at = type::datetime($ts)",
                )
                .bind(("id", p.mention_id))
                .bind(("body", body))
                .bind(("person", p.answer.person().map(str::to_string)))
                .bind(("guessed", p.guessed))
                .bind(("ts", ts))
                .await?
                .check()?;
                let stamp = if p.guessed { guess } else { his };
                lww::stamp(db, "people_answers", &stamp, &key).await?;
            }
            "mention_excluded" => {
                let Some(p) = event.payload_as::<MentionExcludedPayload>("people") else {
                    return Ok(());
                };
                // A toggle: exclude and include share one stamp, and the later one stands.
                let id = format!("{}/{}", p.mention_id, p.person_id);
                let q = if p.excluded {
                    "UPSERT type::record('people_exclusions', $id) SET
                        mention_id = $mention, person_id = $person"
                } else {
                    "DELETE type::record('people_exclusions', $id)"
                };
                let q = lww::guarded("people_exclusions", "stamp", "key", q);
                db.query(lww::transaction(&[q]))
                    .bind(("stamp", lww::stamp_id("people_exclusions", &id, "state")))
                    .bind(("key", lww::edit_key(event)))
                    .bind(("id", id))
                    .bind(("mention", p.mention_id))
                    .bind(("person", p.person_id))
                    .await?
                    .check()?;
            }
            "address_confirmed" => {
                let Some(p) = event.payload_as::<AddressConfirmedPayload>("people") else {
                    return Ok(());
                };
                // A toggle, as exclusions are.
                let q = if p.confirmed {
                    "UPSERT type::record('people_addresses', $id) SET person_id = $person"
                } else {
                    "DELETE type::record('people_addresses', $id)"
                };
                let address = p.address.trim().to_lowercase();
                let q = lww::guarded("people_addresses", "stamp", "key", q);
                db.query(lww::transaction(&[q]))
                    .bind((
                        "stamp",
                        lww::stamp_id("people_addresses", &address, "state"),
                    ))
                    .bind(("key", lww::edit_key(event)))
                    .bind(("id", address))
                    .bind(("person", p.person_id))
                    .await?
                    .check()?;
            }
            "fact_recorded" => {
                let Some(p) = event.payload_as::<FactRecordedPayload>("people") else {
                    return Ok(());
                };
                let body =
                    serde_json::to_string(&p).map_err(|e| EventError::Validation(e.to_string()))?;
                // A retracted fact stays gone, whenever its record arrives (ruling 142).
                let write = lww::guarded(
                    "people_facts",
                    "stamp",
                    "key",
                    "UPSERT type::record('people_facts', $id) SET person_id = $person,
                        body = $body, recorded_at = type::datetime($ts)",
                );
                db.query(lww::transaction(&[lww::unless_deleted("tomb", &write)]))
                    .bind(("tomb", lww::tombstone_id("people_facts", &p.fact_id)))
                    .bind(("stamp", lww::stamp_id("people_facts", &p.fact_id, "body")))
                    .bind(("key", lww::edit_key(event)))
                    .bind(("id", p.fact_id))
                    .bind(("person", p.person_id))
                    .bind(("body", body))
                    .bind(("ts", ts))
                    .await?
                    .check()?;
            }
            "fact_retracted" => {
                let Some(p) = event.payload_as::<FactRetractedPayload>("people") else {
                    return Ok(());
                };
                db.query(lww::transaction(&[
                    lww::bury("people_facts", "tomb"),
                    "DELETE type::record('people_facts', $id);".to_string(),
                ]))
                .bind(("tomb", lww::tombstone_id("people_facts", &p.fact_id)))
                .bind(("id", p.fact_id))
                .await?
                .check()?;
            }
            "person_merge_set" => {
                let Some(p) = event.payload_as::<PersonMergeSetPayload>("people") else {
                    return Ok(());
                };
                let sql = lww::transaction(&[carry("s_merged_into", "merged_into", "$into")]);
                person_stamps(db.query(sql), event, &p.from)
                    .bind(("id", p.from))
                    .bind(("into", p.into))
                    .await?
                    .check()?;
            }
            // A build older than this one skips the event for good, and there is no version bump:
            // only this build's Remove emits it, so a device left on an old app keeps showing the
            // person until its next People rebuild (ruling 143, RULINGS.md).
            "person_removed" => {
                let Some(p) = event.payload_as::<PersonRemovedPayload>("people") else {
                    return Ok(());
                };
                let sql = lww::transaction(&[carry("s_removed", "removed", "$removed")]);
                person_stamps(db.query(sql), event, &p.person_id)
                    .bind(("id", p.person_id))
                    .bind(("removed", p.removed))
                    .await?
                    .check()?;
            }
            _ => {}
        }
        Ok(())
    }
}

/// Whether the mention already carries an answer of his that a guess must not replace. A
/// cleared answer reopens the mention to guesses.
async fn his_answer_stands(db: &Database, mention_id: &str) -> Result<bool, EventError> {
    #[derive(SurrealValue)]
    struct Row {
        body: String,
        guessed: bool,
    }
    let mut resp = db
        .query("SELECT body, guessed FROM type::record('people_answers', $id)")
        .bind(("id", mention_id.to_string()))
        .await?;
    let rows: Vec<Row> = resp.take(0)?;
    Ok(rows.into_iter().any(|r| {
        !r.guessed
            && serde_json::from_str::<MentionAnswer>(&r.body)
                .is_ok_and(|a| a != MentionAnswer::Cleared)
    }))
}

pub(crate) fn source_kind(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Journal => "journal",
        SourceKind::Task => "task",
        SourceKind::Email => "email",
    }
}
