//! Test scaffolding shared across modules: a writer over a fresh database, a scripted model, and
//! the view fixture the frontend also reads.

use std::sync::Arc;

use serde_json::Value;

use crate::config::ALL_FEATURES;
use crate::db::Database;
use crate::events::{EventWriter, Projection, ProjectionRunner, SurrealEventStore};
use crate::llm::{ChatRequest, ChatResponse, LlmClient, LlmError, LlmResponse, ToolDef};

/// A fresh database and a writer folding through `projections`, every feature on.
pub(crate) async fn writer(
    projections: Vec<Box<dyn Projection>>,
    device: &str,
) -> (Database, EventWriter) {
    let db = crate::db::test_db().await;
    let store = Arc::new(SurrealEventStore::new(db.clone()));
    let runner = ProjectionRunner::new(db.clone(), projections);
    runner.init_all().await.unwrap();
    let writer = EventWriter::new(
        store,
        runner,
        ALL_FEATURES.iter().copied().collect(),
        device,
    );
    (db, writer)
}

/// One section of `fixtures/view_agreement.json`. A core view must serialise to it exactly,
/// and the frontend's mirror of that view must read it back unchanged.
pub(crate) fn view_fixture(key: &str) -> Value {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/view_agreement.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let all: Value = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("cannot parse {}: {e}", path.display()));
    let section = all[key].clone();
    assert!(section.is_object(), "the fixture has no `{key}`");
    section
}

/// A model whose every JSON completion is the value it was built with.
pub(crate) struct Scripted(pub Value);

#[async_trait::async_trait]
impl LlmClient for Scripted {
    fn model_name(&self) -> &str {
        "scripted"
    }
    async fn complete(&self, _p: &str) -> Result<String, LlmError> {
        unimplemented!()
    }
    async fn complete_json(&self, _p: &str, _s: &Value) -> Result<Value, LlmError> {
        Ok(self.0.clone())
    }
    async fn complete_with_tools(&self, _p: &str, _t: &[ToolDef]) -> Result<LlmResponse, LlmError> {
        unimplemented!()
    }
    async fn chat(&self, _r: &ChatRequest) -> Result<ChatResponse, LlmError> {
        unimplemented!()
    }
}
