//! `GET /api/v1/admin/help` — the built-in Help tab's answer book and
//! warning-to-topic map. Read-only and owner-only (signed-in admin session or
//! the admin token, like the status/doctor endpoints). All content is static,
//! bundled Rust data; nothing is read from the database, the network or logs.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::error::AppError;
use crate::help::{self, AiPrompt, IndexEntry, Topic, WarningHelp};
use crate::routes::AppState;

/// Longest search query accepted; anything past this is ignored rather than
/// kept in memory.
const MAX_QUERY_CHARS: usize = 200;

fn slice_is_empty<T>(s: &&[T]) -> bool {
    s.is_empty()
}

/// Additive JSON wrapper around [`Topic`] attaching optional copy-paste AI
/// helper prompts without altering any existing topic fields.
#[derive(Debug, Serialize)]
pub struct TopicView {
    #[serde(flatten)]
    pub topic: &'static Topic,
    #[serde(skip_serializing_if = "slice_is_empty")]
    pub ai_prompts: &'static [AiPrompt],
}

#[derive(Debug, Default, Deserialize)]
pub struct HelpQuery {
    /// Free-text search. Empty returns every answer in curated order.
    pub q: Option<String>,
    /// Stable topic id, used when a Home warning's "What does this mean?" opens
    /// an article before the full list is loaded.
    pub topic: Option<String>,
    /// Emitted warning id (Home check, phone alert rule or phone notice).
    pub warning: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct HelpResponse {
    /// The server release this bundled answer book shipped with.
    pub version: &'static str,
    /// The trimmed search text that was actually used (empty when browsing all).
    pub query: String,
    /// Number of topics in `topics`.
    pub count: usize,
    /// Number of topics in the whole answer book.
    pub total: usize,
    /// Matching articles, best match first. With no query, all articles in
    /// curated order. With `topic`/`warning`, the one matching article (or none).
    pub topics: Vec<TopicView>,
    /// Warning class -> topic map, so callers can resolve every emitted warning.
    pub warnings: &'static [WarningHelp],
    /// Id and title for every article, for labelling related answers.
    pub index: Vec<IndexEntry>,
}

/// `GET /api/v1/admin/help?q=...` (also `?topic=<id>` or `?warning=<id>`).
pub async fn get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HelpQuery>,
) -> Result<Json<HelpResponse>, AppError> {
    // Same read-only owner check as the Home status and doctor report.
    super::admin::authorize(&state, &headers).await?;

    let query: String = params
        .q
        .unwrap_or_default()
        .trim()
        .chars()
        .take(MAX_QUERY_CHARS)
        .collect();
    let topic_id = params
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let warning_id = params
        .warning
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let raw_topics: Vec<&'static Topic> = if let Some(id) = warning_id {
        help::topic_for_warning(id)
            .and_then(help::topic_by_id)
            .into_iter()
            .collect()
    } else if let Some(id) = topic_id {
        help::topic_by_id(id).into_iter().collect()
    } else {
        help::search(&query)
    };
    let topics: Vec<TopicView> = raw_topics
        .into_iter()
        .map(|topic| TopicView {
            ai_prompts: help::ai_prompts_for(topic.id),
            topic,
        })
        .collect();

    Ok(Json(HelpResponse {
        version: crate::VERSION,
        query,
        count: topics.len(),
        total: help::all().len(),
        topics,
        warnings: help::warnings(),
        index: help::index(),
    }))
}
