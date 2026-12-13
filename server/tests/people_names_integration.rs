//! `GET /people/names`, the privacy guard's feed: its JSON key, the bearer gate, and every
//! spelling People holds. A shorter list or a renamed key leaves names unguarded silently.

mod common;

use std::sync::Arc;

use omni_me_core::config::ALL_FEATURES;
use omni_me_core::events::{EventStore, EventType, EventWriter, SurrealEventStore};
use omni_me_core::people::{
    MentionAnswer, MentionAnsweredPayload, MentionRecordedPayload, PersonAddedPayload, SourceKind,
    SourceRef, mention_id,
};

async fn mention(w: &EventWriter, line: &str, name: &str) -> String {
    let source = SourceRef {
        kind: SourceKind::Journal,
        id: "2026-11-20".into(),
        date: "2026-11-20".parse().unwrap(),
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

#[tokio::test]
async fn names_lists_a_record_its_alias_and_a_mention_only_name() {
    let (url, db, _h) = common::start_full_server_with_auth_and_db("token").await;
    let store: Arc<dyn EventStore> = Arc::new(SurrealEventStore::new(db.clone()));
    let writer = EventWriter::new(
        store,
        common::server_projections(&db).await,
        ALL_FEATURES.iter().copied().collect(),
        "phone",
    );
    let person = PersonAddedPayload {
        person_id: "p1".into(),
        name: "Ada Quill".into(),
        provisional: false,
    };
    writer
        .append_json(EventType::PersonAdded, "p1", &person)
        .await
        .unwrap();
    let alias = mention(&writer, "Lunch with Adda.", "Adda").await;
    let answer = MentionAnsweredPayload {
        mention_id: alias.clone(),
        answer: MentionAnswer::Alias {
            person_id: "p1".into(),
            shown: false,
        },
        guessed: false,
    };
    writer
        .append_json(EventType::MentionAnswered, &alias, &answer)
        .await
        .unwrap();
    mention(&writer, "Called Bram.", "Bram").await;

    let client = reqwest::Client::new();
    let refused = client
        .get(format!("{url}/people/names"))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::UNAUTHORIZED);

    let body: serde_json::Value = client
        .get(format!("{url}/people/names"))
        .bearer_auth("token")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    // A hidden alias is off every view and still a name to guard.
    assert_eq!(
        body,
        serde_json::json!({ "names": ["Ada Quill", "Adda", "Bram"] })
    );
}
