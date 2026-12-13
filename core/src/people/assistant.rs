//! What the assistant reads about people and proposes about them (rulings 102, 107, 128): the
//! `person` verb, offered only on a zero-retention seat, and the `person.fact` action's citation
//! check. Rationale: `docs/src/people.md` § The assistant.

use chrono::NaiveDate;
use serde_json::{Value, json};
use surrealdb::types::SurrealValue;

use super::records::{self, Person};
use super::{FactKind, SourceKind, matcher, view};
use crate::db::Database;

/// The verb's name. Not in `assistant::verbs::VERB_NAMES`: those six are offered on every seat.
pub const PERSON_VERB: &str = "person";
/// The action's name, and the `person.` prefix `describe_type` would match on.
pub const PERSON_FACT: &str = "person.fact";

/// People one lookup returns: recall wants the one he means, not a directory.
const MAX_PEOPLE: usize = 5;
/// Recent mentions shown per person.
const MAX_RECENT: usize = 5;

/// The kinds a fact may take (ruling 128), as the action's `kind` argument spells them.
pub const FACT_KINDS: &[&str] = &[
    "relationship",
    "work_or_school",
    "life_event",
    "identifying",
    "where_found",
];

pub fn fact_kind(text: &str) -> Option<FactKind> {
    serde_json::from_value(Value::String(text.to_string())).ok()
}

fn kind_name(kind: FactKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// One person as the model reads them: facts with their sources, then where they came up.
async fn card(db: &Database, p: &Person) -> Result<Value, String> {
    let shown = view::person(db, &p.id).await?;
    let recent = view::recent(db, &p.id, MAX_RECENT).await?;
    Ok(json!({
        "id": p.id,
        "name": p.name,
        "new": p.provisional,
        "also": p.aliases.iter().filter(|a| a.shown).map(|a| &a.name).collect::<Vec<_>>(),
        "addresses": p.addresses,
        "facts": p.facts.iter().map(|f| json!({
            "kind": kind_name(f.kind),
            "line": f.line,
            "as_of": f.as_of.to_string(),
            "cites": f.cites.as_ref().map(|c| c.quote.clone()),
        })).collect::<Vec<_>>(),
        "appears": shown.and_then(|v| v.appears),
        "recent": recent,
    }))
}

/// The `person` verb: someone by id, or everyone matching a name, an alias, an address or a
/// fact. Local reads only; no model call.
pub async fn lookup(db: &Database, args: &Value) -> Value {
    match lookup_inner(db, args).await {
        Ok(v) => v,
        Err(e) => json!({ "error": e }),
    }
}

async fn lookup_inner(db: &Database, args: &Value) -> Result<Value, String> {
    let people = match (args["id"].as_str(), args["name"].as_str()) {
        (Some(id), _) => records::person(db, id).await?.into_iter().collect(),
        (None, Some(name)) => {
            let everyone = records::everyone(db).await?;
            matcher::search(&everyone, name)
                .into_iter()
                .take(MAX_PEOPLE)
                .cloned()
                .collect::<Vec<_>>()
        }
        (None, None) => return Err("person needs a `name` or an `id`".into()),
    };
    let mut cards = Vec::with_capacity(people.len());
    for p in &people {
        cards.push(card(db, p).await?);
    }
    let mut out = json!({ "people": cards });
    if people.is_empty() {
        out["note"] = json!("Nobody on file matches. Do not guess who they are.");
    } else {
        // Repeated where the model looks: the verb's description alone is missed, and a missed
        // action gets filed as a belief instead (ruling 102).
        out["to_record_a_fact"] = json!(format!(
            "propose action `{PERSON_FACT}` with `person_id` from above; quote a `recent` line \
             exactly, with its `source`"
        ));
    }
    Ok(out)
}

/// The tool definition. Its own description carries how to propose a fact, since `people` has no
/// catalogue entry for `describe_type` to list actions under.
pub fn tool() -> crate::llm::ToolDef {
    crate::llm::ToolDef {
        name: PERSON_VERB.to_string(),
        description: format!(
            "Look someone up in the user's people records: who they are, the facts the user \
             confirmed with their sources, and where they came up recently. Pass `name` (a name, \
             nickname, email address or a fact's words) or `id` (from an earlier result). Use \
             this, not `search`, for anything about a person. To record a fact the user's records \
             state about someone, use `propose` with action `{PERSON_FACT}`: args `person_id`, \
             `kind` (one of {}), `line` (one short line in the user's words), `as_of` \
             (YYYY-MM-DD), and, when it comes from a record you read, `quote` (the exact text) \
             with `source` (`journal:YYYY-MM-DD`, `task:<id>` or `email:<document id>`). Never \
             propose health, a home address or money unless the user asked you to record it.",
            FACT_KINDS.join(", ")
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Who to find." },
                "id": { "type": "string", "description": "A person's id from an earlier result." }
            }
        }),
    }
}

/// A citation's source, parsed from `journal:2026-11-20`, `task:<id>` or `email:<id>`.
pub fn parse_source(text: &str) -> Result<(SourceKind, String), String> {
    let (kind, id) = text
        .split_once(':')
        .ok_or("a source reads `journal:YYYY-MM-DD`, `task:<id>` or `email:<id>`")?;
    let id = id.trim().to_string();
    if id.is_empty() {
        return Err("the source names no record".into());
    }
    match kind.trim() {
        "journal" => {
            NaiveDate::parse_from_str(&id, "%Y-%m-%d")
                .map_err(|_| "a journal source is its date, `journal:YYYY-MM-DD`")?;
            Ok((SourceKind::Journal, id))
        }
        "task" => Ok((SourceKind::Task, id)),
        "email" => Ok((SourceKind::Email, id)),
        other => Err(format!("`{other}` is not a source this fact can cite")),
    }
}

pub fn valid_source(text: &str) -> Result<(), String> {
    parse_source(text).map(|_| ())
}

pub fn valid_date(text: &str) -> Result<(), String> {
    NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d")
        .map(|_| ())
        .map_err(|_| "a date reads YYYY-MM-DD".to_string())
}

fn squash(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The text a source holds, as the assistant could have read it.
async fn source_text(db: &Database, kind: SourceKind, id: &str) -> Result<String, String> {
    let sql = match kind {
        SourceKind::Journal => "SELECT raw_text AS a FROM journal_entries WHERE date = $id",
        SourceKind::Task => "SELECT title AS a, note AS b FROM tasks WHERE task_id = $id",
        SourceKind::Email => "SELECT title AS a, text AS b FROM documents WHERE document_id = $id",
    };
    #[derive(SurrealValue)]
    struct Parts {
        a: Option<String>,
        b: Option<String>,
    }
    let mut resp = db
        .query(sql)
        .bind(("id", id.to_string()))
        .await
        .map_err(|e| e.to_string())?;
    let parts: Vec<Parts> = resp.take(0).map_err(|e| e.to_string())?;
    let mut text: Vec<String> = parts
        .into_iter()
        .flat_map(|p| [p.a, p.b])
        .flatten()
        .collect();
    // A mention's line is what the people index read: an email's subject among them.
    let mut lines = db
        .query("SELECT VALUE line FROM people_mentions WHERE source_id = $id")
        .bind(("id", id.to_string()))
        .await
        .map_err(|e| e.to_string())?;
    let mention_lines: Vec<String> = lines.take(0).map_err(|e| e.to_string())?;
    text.extend(mention_lines);
    Ok(text.join("\n"))
}

/// Refuse a fact whose person is not on file, or whose quote is not in the source it cites: the
/// chip on the person view would otherwise vouch for words nobody wrote.
pub async fn check_fact(db: &Database, args: &Value) -> Result<(), String> {
    let person_id = args["person_id"].as_str().unwrap_or_default();
    if records::person(db, person_id).await?.is_none() {
        return Err(format!(
            "nobody on file has id `{person_id}`; look them up with `{PERSON_VERB}` first"
        ));
    }
    match (args["quote"].as_str(), args["source"].as_str()) {
        (None, None) => Ok(()),
        (Some(_), None) | (None, Some(_)) => Err(
            "give `quote` and `source` together, or neither when the user said it in chat".into(),
        ),
        (Some(quote), Some(source)) => {
            let (kind, id) = parse_source(source)?;
            let text = source_text(db, kind, &id).await?;
            if text.trim().is_empty() {
                return Err(format!("`{source}` is not a record on file"));
            }
            if !squash(&text).contains(&squash(quote)) {
                return Err(format!(
                    "the quote is not in `{source}`: copy the exact words from the record"
                ));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::config::ALL_FEATURES;
    use crate::events::{
        DocumentsProjection, EventType, EventWriter, NotesProjection, PeopleProjection,
        ProjectionRunner, SurrealEventStore, TasksProjection,
    };
    use crate::people::{
        FactRecordedPayload, MentionAnswer, MentionAnsweredPayload, MentionRecordedPayload,
        PersonAddedPayload, SourceRef, mention_id,
    };

    async fn harness() -> (Database, EventWriter) {
        let db = crate::db::test_db().await;
        let store = Arc::new(SurrealEventStore::new(db.clone()));
        // Every table a citation can name, as on the agent.
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![
                Box::new(PeopleProjection),
                Box::new(NotesProjection),
                Box::new(TasksProjection),
                Box::new(DocumentsProjection),
            ],
        );
        runner.init_all().await.unwrap();
        (
            db.clone(),
            EventWriter::new(store, runner, ALL_FEATURES.iter().copied().collect(), "d"),
        )
    }

    async fn sarah(w: &EventWriter) {
        let p = PersonAddedPayload {
            person_id: "so".into(),
            name: "Sarah Okafor".into(),
            provisional: false,
        };
        w.append_json(EventType::PersonAdded, "so", &p)
            .await
            .unwrap();
        let source = SourceRef {
            kind: SourceKind::Journal,
            id: "2026-11-19".into(),
            date: "2026-11-19".parse().unwrap(),
        };
        let line = "Lunch with Sarah, she starts at the clinic in January.";
        let id = mention_id(&source, line, "Sarah");
        let m = MentionRecordedPayload {
            mention_id: id.clone(),
            source,
            line: line.into(),
            name: "Sarah".into(),
            address: None,
        };
        w.append_json(EventType::MentionRecorded, &id, &m)
            .await
            .unwrap();
        let a = MentionAnsweredPayload {
            mention_id: id.clone(),
            answer: MentionAnswer::Link {
                person_id: "so".into(),
            },
            guessed: false,
        };
        w.append_json(EventType::MentionAnswered, &id, &a)
            .await
            .unwrap();
        let f = FactRecordedPayload {
            fact_id: "f1".into(),
            person_id: "so".into(),
            kind: FactKind::WorkOrSchool,
            line: "Postdoc in my lab".into(),
            as_of: "2026-10-01".parse().unwrap(),
            cites: None,
        };
        w.append_json(EventType::FactRecorded, "f1", &f)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_lookup_returns_facts_and_where_they_came_up() {
        let (db, w) = harness().await;
        sarah(&w).await;
        let out = lookup(&db, &json!({ "name": "sarah" })).await;
        let p = &out["people"][0];
        assert_eq!(p["id"], "so");
        assert_eq!(p["facts"][0]["kind"], "work_or_school");
        assert_eq!(
            p["recent"][0]["line"],
            "Lunch with Sarah, she starts at the clinic in January."
        );
        let none = lookup(&db, &json!({ "name": "Zebedee" })).await;
        assert!(none["people"].as_array().unwrap().is_empty());
        assert!(none["note"].is_string());
        assert!(none.get("to_record_a_fact").is_none());
    }

    #[tokio::test]
    async fn a_person_citation_chip_is_named() {
        let (db, w) = harness().await;
        sarah(&w).await;
        let config = crate::config::ResolvedConfig::new(Default::default(), Default::default());
        let refs = [
            ("person".to_string(), "so".to_string()),
            ("person".to_string(), "gone".to_string()),
        ];
        let titles = crate::assistant::store::citation_titles(&db, &config, &refs)
            .await
            .unwrap();
        assert_eq!(titles.len(), 1);
        assert_eq!(
            titles[&("person".to_string(), "so".to_string())],
            "Sarah Okafor"
        );
    }

    #[tokio::test]
    async fn a_recent_line_cites_as_the_lookup_gives_it() {
        let (db, w) = harness().await;
        sarah(&w).await;
        let out = lookup(&db, &json!({ "name": "sarah" })).await;
        assert!(
            out["to_record_a_fact"]
                .as_str()
                .unwrap()
                .contains(PERSON_FACT)
        );
        let recent = &out["people"][0]["recent"][0];
        assert_eq!(recent["source"], "journal:2026-11-19");
        let args =
            json!({ "person_id": "so", "quote": recent["line"], "source": recent["source"] });
        check_fact(&db, &args).await.unwrap();
    }

    #[tokio::test]
    async fn a_quote_must_be_in_the_record_it_cites() {
        let (db, w) = harness().await;
        sarah(&w).await;
        let fact = |quote: &str, source: &str| json!({ "person_id": "so", "quote": quote, "source": source });
        check_fact(
            &db,
            &fact("she starts at the  clinic in January", "journal:2026-11-19"),
        )
        .await
        .expect("words from the line, spacing aside");
        let invented = check_fact(&db, &fact("she moved to Lagos", "journal:2026-11-19")).await;
        assert!(invented.unwrap_err().contains("not in"));
        assert!(
            check_fact(&db, &json!({ "person_id": "nobody" }))
                .await
                .is_err()
        );
        assert!(
            check_fact(&db, &json!({ "person_id": "so", "quote": "x" }))
                .await
                .is_err(),
            "a quote without a source"
        );
        check_fact(&db, &json!({ "person_id": "so" }))
            .await
            .expect("said in chat");
    }

    /// People has no catalogue entry, so `describe_type` never lists its actions: the verb's
    /// description is the only place the model learns their names.
    #[test]
    fn the_verb_names_every_people_action() {
        let description = tool().description;
        for action in crate::assistant::actions::ALL_ACTIONS
            .iter()
            .filter(|a| a.feature == crate::config::Feature::People)
        {
            assert!(
                description.contains(&format!("`{}`", action.name)),
                "{} is never named to the model, so it can never be proposed",
                action.name
            );
        }
    }

    #[test]
    fn sources_and_kinds_parse_as_documented() {
        assert!(matches!(
            parse_source("journal:2026-11-19"),
            Ok((SourceKind::Journal, _))
        ));
        assert!(parse_source("journal:yesterday").is_err());
        assert!(parse_source("calendar:x").is_err());
        for k in FACT_KINDS {
            assert!(fact_kind(k).is_some(), "{k}");
        }
        assert!(fact_kind("health").is_none());
        assert!(valid_date("2026-11-19").is_ok() && valid_date("19 Nov").is_err());
    }
}
