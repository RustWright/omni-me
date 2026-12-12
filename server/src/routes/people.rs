//! Every name People holds, for a privacy guard to block from public text. Read-only; behind
//! the bearer gate like the rest, since the list is as private as the journal it came from.

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use serde::Serialize;

use omni_me_core::people::records;

use crate::AppState;

pub fn people_routes() -> Router<AppState> {
    Router::new().route("/people/names", get(names))
}

#[derive(Debug, Serialize)]
pub struct NamesView {
    pub names: Vec<String>,
}

async fn names(State(state): State<AppState>) -> Result<Json<NamesView>, (StatusCode, String)> {
    records::every_name(&state.db)
        .await
        .map(|names| Json(NamesView { names }))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
}
