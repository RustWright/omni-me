//! Writing people events and reading people back, merges followed.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use surrealdb::types::SurrealValue;

use super::{FactRecordedPayload, MentionAnswer};
use crate::db::Database;

/// Longest merge chain followed; past it the record is treated as its own (a cycle).
const MAX_MERGE_HOPS: usize = 16;

#[derive(Debug, Clone, SurrealValue)]
struct PersonRow {
    id: String,
    name: String,
    provisional: bool,
    merged_into: Option<String>,
    removed: Option<bool>,
}

async fn person_rows(db: &Database) -> Result<HashMap<String, PersonRow>, String> {
    let mut resp = db
        .query("SELECT record::id(id) AS id, name, provisional, merged_into, removed FROM people")
        .await
        .map_err(|e| e.to_string())?;
    let rows: Vec<PersonRow> = resp.take(0).map_err(|e| e.to_string())?;
    Ok(rows.into_iter().map(|r| (r.id.clone(), r)).collect())
}

/// The record `id` resolves to, following merges.
fn canonical(rows: &HashMap<String, PersonRow>, id: &str) -> String {
    let mut at = id.to_string();
    for _ in 0..MAX_MERGE_HOPS {
        match rows.get(&at).and_then(|r| r.merged_into.clone()) {
            Some(next) if next != at => at = next,
            _ => return at,
        }
    }
    tracing::warn!(person = %id, "people: a merge chain loops; reading the record as its own");
    id.to_string()
}

pub async fn resolve(db: &Database, id: &str) -> Result<String, String> {
    Ok(canonical(&person_rows(db).await?, id))
}

/// Folds merges: every id a person was ever written under, to who they are now.
pub fn resolver(people: &[Person]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for p in people {
        map.insert(p.id.clone(), p.id.clone());
        for m in &p.merged {
            map.insert(m.clone(), p.id.clone());
        }
    }
    map
}

#[derive(SurrealValue)]
struct ExclusionRow {
    mention_id: String,
    person_id: String,
}

/// Every (mention, person) pair he has said is not a match.
pub async fn exclusions(db: &Database) -> Result<HashSet<(String, String)>, String> {
    let mut resp = db
        .query("SELECT mention_id, person_id FROM people_exclusions")
        .await
        .map_err(|e| e.to_string())?;
    let rows: Vec<ExclusionRow> = resp.take(0).map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|r| (r.mention_id, r.person_id))
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Alias {
    pub name: String,
    /// Shown as "also …"; a hidden one is a typo, kept only to match again.
    pub shown: bool,
}

/// One person as the views read them: every record merged into it folded in.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub provisional: bool,
    /// The records merged into this one, for unmerge.
    pub merged: Vec<String>,
    pub aliases: Vec<Alias>,
    pub addresses: Vec<String>,
    pub facts: Vec<FactRecordedPayload>,
    /// Mentions linked to this person, guessed ones included.
    pub mentions: usize,
}

#[derive(SurrealValue)]
struct AnswerRow {
    id: String,
    body: String,
    person_id: Option<String>,
}

#[derive(SurrealValue)]
struct NameRow {
    id: String,
    name: String,
}

#[derive(SurrealValue)]
struct AddressRow {
    id: String,
    person_id: String,
}

#[derive(SurrealValue)]
struct FactRow {
    person_id: String,
    body: String,
}

/// Removed people (ruling 143), by name, for bringing one back: who they are now, merges followed.
pub async fn removed(db: &Database) -> Result<Vec<(String, String)>, String> {
    let rows = person_rows(db).await?;
    let mut out: Vec<(String, String)> = rows
        .values()
        .filter(|r| r.removed == Some(true) && canonical(&rows, &r.id) == r.id)
        .map(|r| (r.id.clone(), r.name.clone()))
        .collect();
    out.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    Ok(out)
}

/// Every person, merges folded, a provisional person nothing links to left out: undoing the
/// answer that made one takes it off the list with nothing deleted. A removed person is left
/// out with everything attached, so their addresses link no mail (ruling 143).
pub async fn everyone(db: &Database) -> Result<Vec<Person>, String> {
    let rows = person_rows(db).await?;
    let take = |q: &'static str| async move { db.query(q).await.map_err(|e| e.to_string()) };

    let answers: Vec<AnswerRow> = take(
        "SELECT record::id(id) AS id, body, person_id FROM people_answers
         WHERE person_id IS NOT NONE",
    )
    .await?
    .take(0)
    .map_err(|e| e.to_string())?;
    let names: HashMap<String, String> =
        take("SELECT record::id(id) AS id, name FROM people_mentions")
            .await?
            .take::<Vec<NameRow>>(0)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|r| (r.id, r.name))
            .collect();
    let addresses: Vec<AddressRow> =
        take("SELECT record::id(id) AS id, person_id FROM people_addresses")
            .await?
            .take(0)
            .map_err(|e| e.to_string())?;
    let facts: Vec<FactRow> = take("SELECT person_id, body FROM people_facts ORDER BY recorded_at")
        .await?
        .take(0)
        .map_err(|e| e.to_string())?;

    let mut out: HashMap<String, Person> = HashMap::new();
    for r in rows.values() {
        let at = canonical(&rows, &r.id);
        if at != r.id || r.removed == Some(true) {
            continue;
        }
        out.insert(
            at.clone(),
            Person {
                id: at,
                name: r.name.clone(),
                provisional: r.provisional,
                merged: Vec::new(),
                aliases: Vec::new(),
                addresses: Vec::new(),
                facts: Vec::new(),
                mentions: 0,
            },
        );
    }
    for r in rows.values() {
        let at = canonical(&rows, &r.id);
        if at != r.id
            && let Some(p) = out.get_mut(&at)
        {
            p.merged.push(r.id.clone());
        }
    }
    for a in answers {
        let Some(pid) = a.person_id else { continue };
        let Some(p) = out.get_mut(&canonical(&rows, &pid)) else {
            continue;
        };
        p.mentions += 1;
        if let Ok(MentionAnswer::Alias { shown, .. }) = serde_json::from_str(&a.body)
            && let Some(name) = names.get(&a.id)
        {
            let alias = Alias {
                name: name.clone(),
                shown,
            };
            if !p.aliases.contains(&alias) {
                p.aliases.push(alias);
            }
        }
    }
    for a in addresses {
        if let Some(p) = out.get_mut(&canonical(&rows, &a.person_id)) {
            p.addresses.push(a.id);
        }
    }
    for f in facts {
        let Some(p) = out.get_mut(&canonical(&rows, &f.person_id)) else {
            continue;
        };
        match serde_json::from_str(&f.body) {
            Ok(fact) => p.facts.push(fact),
            Err(e) => tracing::warn!(error = %e, "people: skipping a fact this build cannot read"),
        }
    }

    let mut list: Vec<Person> = out
        .into_values()
        .filter(|p| !p.provisional || p.mentions > 0)
        .map(|mut p| {
            // A second mention settles a new person as his confirmation does (ruling 118).
            p.provisional &= p.mentions < 2;
            p.merged.sort();
            p.addresses.sort();
            p
        })
        .collect();
    list.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    Ok(list)
}

/// Every spelling People holds, for a privacy guard that must over-block: each record's name and
/// each mention's name as written, merged, provisional and unanswered ones included.
pub async fn every_name(db: &Database) -> Result<Vec<String>, String> {
    let mut resp = db
        .query("SELECT VALUE name FROM people; SELECT VALUE name FROM people_mentions;")
        .await
        .map_err(|e| e.to_string())?;
    let mut names: Vec<String> = resp.take(0).map_err(|e| e.to_string())?;
    names.extend(resp.take::<Vec<String>>(1).map_err(|e| e.to_string())?);
    names.sort();
    names.dedup();
    Ok(names)
}

/// One person, by any id that resolves to them.
pub async fn person(db: &Database, id: &str) -> Result<Option<Person>, String> {
    let at = resolve(db, id).await?;
    Ok(everyone(db).await?.into_iter().find(|p| p.id == at))
}

#[cfg(test)]
mod tests {

    use super::*;

    use crate::events::{EventType, EventWriter, PeopleProjection};
    use crate::people::{
        MentionAnsweredPayload, MentionRecordedPayload, PersonAddedPayload, PersonMergeSetPayload,
        SourceKind, SourceRef, mention_id,
    };

    async fn harness() -> (Database, EventWriter) {
        let (db, writer) = crate::testkit::writer(vec![Box::new(PeopleProjection)], "d").await;
        (db, writer)
    }

    async fn add(w: &EventWriter, id: &str, name: &str, provisional: bool) {
        let p = PersonAddedPayload {
            person_id: id.into(),
            name: name.into(),
            provisional,
        };
        w.append_json(EventType::PersonAdded, id, &p).await.unwrap();
    }

    async fn mention(w: &EventWriter, day: &str, line: &str, name: &str) -> String {
        let source = SourceRef {
            kind: SourceKind::Journal,
            id: day.into(),
            date: day.parse().unwrap(),
        };
        let id = mention_id(&source, line, name);
        let p = MentionRecordedPayload {
            mention_id: id.clone(),
            source,
            line: line.into(),
            name: name.into(),
            address: None,
        };
        w.append_json(EventType::MentionRecorded, &id, &p)
            .await
            .unwrap();
        id
    }

    async fn answer(w: &EventWriter, mention: &str, answer: MentionAnswer, guessed: bool) {
        let p = MentionAnsweredPayload {
            mention_id: mention.into(),
            answer,
            guessed,
        };
        w.append_json(EventType::MentionAnswered, mention, &p)
            .await
            .unwrap();
    }

    fn link(person: &str) -> MentionAnswer {
        MentionAnswer::Link {
            person_id: person.into(),
        }
    }

    #[tokio::test]
    async fn a_guess_never_replaces_his_answer_but_a_cleared_one_reopens() {
        let (db, w) = harness().await;
        add(&w, "sarah-o", "Sarah Okafor", false).await;
        add(&w, "sarah-s", "Sarah", false).await;
        let m = mention(&w, "2026-11-19", "Lunch with Sarah.", "Sarah").await;

        answer(&w, &m, link("sarah-o"), false).await;
        answer(&w, &m, link("sarah-s"), true).await;
        let count = |people: &[Person], id: &str| {
            people.iter().find(|p| p.id == id).map_or(0, |p| p.mentions)
        };
        let people = everyone(&db).await.unwrap();
        assert_eq!(
            (count(&people, "sarah-o"), count(&people, "sarah-s")),
            (1, 0)
        );

        answer(&w, &m, MentionAnswer::Cleared, false).await;
        answer(&w, &m, link("sarah-s"), true).await;
        let people = everyone(&db).await.unwrap();
        assert_eq!(
            (count(&people, "sarah-o"), count(&people, "sarah-s")),
            (0, 1)
        );
    }

    #[tokio::test]
    async fn an_undone_new_person_leaves_the_list_and_nothing_is_deleted() {
        let (db, w) = harness().await;
        let m = mention(
            &w,
            "2026-11-19",
            "Marcus lent me his belay device.",
            "Marcus",
        )
        .await;
        add(&w, "marcus", "Marcus", true).await;
        answer(&w, &m, link("marcus"), false).await;
        assert_eq!(everyone(&db).await.unwrap().len(), 1);

        answer(&w, &m, MentionAnswer::Cleared, false).await;
        assert!(everyone(&db).await.unwrap().is_empty());
        answer(&w, &m, link("marcus"), false).await;
        assert_eq!(everyone(&db).await.unwrap()[0].name, "Marcus");
        assert!(everyone(&db).await.unwrap()[0].provisional);

        let again = mention(&w, "2026-11-21", "Climbed with Marcus.", "Marcus").await;
        answer(&w, &again, link("marcus"), true).await;
        assert!(
            !everyone(&db).await.unwrap()[0].provisional,
            "a second mention settles them"
        );
    }

    #[tokio::test]
    async fn every_name_keeps_what_the_views_leave_out() {
        let (db, w) = harness().await;
        add(&w, "sarah-o", "Sarah Okafor", false).await;
        // Provisional with no linked mention: off every list, still a name to guard.
        add(&w, "marcus", "Marcus", true).await;
        mention(&w, "2026-11-19", "Talked to Shara.", "Shara").await;
        mention(&w, "2026-11-20", "Shara again.", "Shara").await;
        assert_eq!(
            every_name(&db).await.unwrap(),
            ["Marcus", "Sarah Okafor", "Shara"]
        );
    }

    #[tokio::test]
    async fn an_alias_shows_or_hides_by_his_answer() {
        let (db, w) = harness().await;
        add(&w, "sarah-o", "Sarah Okafor", false).await;
        let typo = mention(&w, "2026-11-19", "Talked to Shara.", "Shara").await;
        let nick = mention(&w, "2026-11-20", "Sare called.", "Sare").await;
        let alias = |shown| MentionAnswer::Alias {
            person_id: "sarah-o".into(),
            shown,
        };
        answer(&w, &typo, alias(false), false).await;
        answer(&w, &nick, alias(true), false).await;
        let mut aliases = person(&db, "sarah-o").await.unwrap().unwrap().aliases;
        aliases.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(
            aliases,
            vec![
                Alias {
                    name: "Sare".into(),
                    shown: true
                },
                Alias {
                    name: "Shara".into(),
                    shown: false
                },
            ]
        );
    }

    #[tokio::test]
    async fn unmerge_puts_every_attached_record_back() {
        let (db, w) = harness().await;
        add(&w, "bob", "Bob", false).await;
        add(&w, "bobby", "Bobby Chen", false).await;
        let a = mention(&w, "2026-10-30", "Coffee with Bob.", "Bob").await;
        let b = mention(&w, "2026-11-02", "Bobby wrote back.", "Bobby").await;
        answer(&w, &a, link("bob"), false).await;
        answer(&w, &b, link("bobby"), false).await;

        let merge = |into: Option<&str>| PersonMergeSetPayload {
            from: "bob".into(),
            into: into.map(str::to_string),
        };
        w.append_json(EventType::PersonMergeSet, "bob", &merge(Some("bobby")))
            .await
            .unwrap();
        let merged = everyone(&db).await.unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, "bobby");
        assert_eq!(merged[0].mentions, 2);
        assert_eq!(merged[0].merged, vec!["bob".to_string()]);
        assert_eq!(resolve(&db, "bob").await.unwrap(), "bobby");

        w.append_json(EventType::PersonMergeSet, "bob", &merge(None))
            .await
            .unwrap();
        let apart = everyone(&db).await.unwrap();
        assert_eq!(apart.len(), 2);
        assert!(apart.iter().all(|p| p.mentions == 1 && p.merged.is_empty()));
    }

    async fn set_removed(w: &EventWriter, id: &str, removed: bool) {
        let p = crate::people::PersonRemovedPayload {
            person_id: id.into(),
            removed,
        };
        w.append_json(EventType::PersonRemoved, id, &p)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn removal_hides_everything_attached_and_undo_brings_it_all_back() {
        let (db, w) = harness().await;
        add(&w, "grace", "Grace Hart", false).await;
        add(&w, "ada", "Ada Byron", false).await;
        let m = mention(&w, "2026-12-20", "Lunch with Grace.", "Grace").await;
        answer(&w, &m, link("grace"), false).await;
        let addr = crate::people::AddressConfirmedPayload {
            person_id: "grace".into(),
            address: "grace@example.org".into(),
            confirmed: true,
        };
        w.append_json(EventType::AddressConfirmed, "grace@example.org", &addr)
            .await
            .unwrap();
        let fact = FactRecordedPayload {
            fact_id: "f1".into(),
            person_id: "grace".into(),
            kind: crate::people::FactKind::WorkOrSchool,
            line: "Met at the lab".into(),
            as_of: "2026-12-20".parse().unwrap(),
            cites: None,
        };
        w.append_json(EventType::FactRecorded, "f1", &fact)
            .await
            .unwrap();

        set_removed(&w, "grace", true).await;
        let left = everyone(&db).await.unwrap();
        assert_eq!(
            left.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["ada"]
        );
        assert!(
            left.iter().all(|p| p.addresses.is_empty()),
            "her address links no mail"
        );
        assert!(person(&db, "grace").await.unwrap().is_none());
        assert_eq!(
            removed(&db).await.unwrap(),
            vec![("grace".to_string(), "Grace Hart".to_string())]
        );

        set_removed(&w, "grace", false).await;
        let grace = person(&db, "grace").await.unwrap().expect("back");
        assert_eq!(grace.mentions, 1);
        assert_eq!(grace.addresses, vec!["grace@example.org".to_string()]);
        assert_eq!(grace.facts, vec![fact]);
        assert!(removed(&db).await.unwrap().is_empty());
    }

    /// Sync can deliver the removal before the person it removes; the create folds after it.
    #[tokio::test]
    async fn a_removal_that_arrives_before_the_person_still_holds() {
        let (db, w) = harness().await;
        set_removed(&w, "grace", true).await;
        add(&w, "grace", "Grace Hart", false).await;
        assert!(everyone(&db).await.unwrap().is_empty());
        assert_eq!(removed(&db).await.unwrap().len(), 1);
    }

    /// Two devices merge two people into each other before either syncs (review T16). The
    /// views show one person or two, never a pair listing each other, and no mention twice.
    #[tokio::test]
    async fn two_people_merged_into_each_other_never_list_each_other() {
        let (db, w) = harness().await;
        add(&w, "bob", "Bob", false).await;
        add(&w, "bobby", "Bobby Chen", false).await;
        let a = mention(&w, "2026-10-30", "Coffee with Bob.", "Bob").await;
        let b = mention(&w, "2026-11-02", "Bobby wrote back.", "Bobby").await;
        answer(&w, &a, link("bob"), false).await;
        answer(&w, &b, link("bobby"), false).await;
        for (from, into) in [("bob", "bobby"), ("bobby", "bob")] {
            let merge = PersonMergeSetPayload {
                from: from.into(),
                into: Some(into.into()),
            };
            w.append_json(EventType::PersonMergeSet, from, &merge)
                .await
                .unwrap();
        }
        let people = everyone(&db).await.unwrap();
        assert!(matches!(people.len(), 1 | 2), "{people:?}");
        assert_eq!(people.iter().map(|p| p.mentions).sum::<usize>(), 2);
        for p in &people {
            for other in &p.merged {
                let listed_back = people
                    .iter()
                    .any(|q| &q.id == other && q.merged.contains(&p.id));
                assert!(!listed_back, "{} and {other} list each other", p.id);
            }
        }
    }
}
