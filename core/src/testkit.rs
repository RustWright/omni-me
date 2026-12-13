//! Test scaffolding shared across modules: a writer over a fresh database, and a scripted model.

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
