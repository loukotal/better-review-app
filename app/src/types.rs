//! Serde mirrors of the better-review wire types (packages/shared/src). Unknown fields are
//! ignored and most fields default, so additive server changes don't break the client.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CiStatus {
    pub passed: u32,
    pub total: u32,
    pub state: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Repository {
    pub name: String,
    #[serde(rename = "nameWithOwner")]
    pub name_with_owner: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Login {
    pub login: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchedPr {
    pub review_decision: Option<String>,
    pub number: u64,
    pub head_ref_oid: String,
    pub title: String,
    pub url: String,
    pub repository: Repository,
    pub author: Login,
    pub created_at: String,
    pub is_draft: bool,
    pub my_review_state: Option<String>,
    pub is_author: bool,
    pub review_requested: bool,
    pub additions: u64,
    pub deletions: u64,
    pub ci_status: Option<CiStatus>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct PrList {
    pub prs: Vec<SearchedPr>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct GhUser {
    pub login: String,
    pub avatar_url: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrCommit {
    pub sha: String,
    pub message: String,
    pub author: GhUser,
    pub date: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct PrInfo {
    pub owner: String,
    pub repo: String,
    pub number: Value,
}

impl PrInfo {
    pub fn number(&self) -> u64 {
        match &self.number {
            Value::Number(n) => n.as_u64().unwrap_or(0),
            Value::String(s) => s.parse().unwrap_or(0),
            _ => 0,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrCore {
    pub diff: String,
    pub info: PrInfo,
    pub commits: Vec<PrCommit>,
    pub head_sha: String,
    pub comparison_base_sha: String,
}

/// Inline review comment (REST shape, snake_case).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PrComment {
    pub id: u64,
    pub node_id: String,
    pub path: String,
    pub line: Option<u32>,
    pub original_line: Option<u32>,
    pub side: String,
    pub body: String,
    pub html_url: String,
    pub user: GhUser,
    pub created_at: String,
    pub in_reply_to_id: Option<u64>,
    #[serde(rename = "canEdit")]
    pub can_edit: bool,
    #[serde(rename = "isResolved")]
    pub is_resolved: Option<bool>,
    #[serde(rename = "threadId")]
    pub thread_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct IssueComment {
    pub id: u64,
    pub body: String,
    pub html_url: String,
    pub user: GhUser,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct CheckRun {
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrStatus {
    pub review_decision: Option<String>,
    pub state: String,
    pub draft: bool,
    pub mergeable: Option<bool>,
    pub title: String,
    pub body: String,
    pub author: String,
    pub url: String,
    pub head_ref: String,
    pub checks: Vec<CheckRun>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrExtras {
    #[serde(deserialize_with = "null_default")]
    pub comments: Vec<PrComment>,
    #[serde(deserialize_with = "null_default")]
    pub issue_comments: Vec<IssueComment>,
    /// Null when the server's GitHub lookup failed (rate limit, network); the rest still shows.
    #[serde(deserialize_with = "null_default")]
    pub status: PrStatus,
}

/// A field the server sends as `null` when one of its GitHub lookups fails, read as empty.
fn null_default<'de, D: serde::Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// `{ status: "available", data } | { status: "unavailable", message }`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Section<T> {
    pub status: String,
    pub data: Option<T>,
    pub message: Option<String>,
}

impl<T> Section<T> {
    pub fn get(&self) -> Option<&T> {
        if self.status == "available" { self.data.as_ref() } else { None }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Actor {
    pub id: String,
    pub login: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database_id: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Ref {
    pub name: String,
    pub sha: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrMetadata {
    pub id: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    pub body: String,
    pub author: Option<String>,
    pub state: String,
    pub draft: bool,
    pub viewer_did_author: Option<bool>,
    pub head: Ref,
    pub base: Ref,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Label {
    pub name: String,
    pub color: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DetailCheck {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DetailReview {
    pub id: String,
    pub author: Option<String>,
    pub state: String,
    pub body: String,
    pub submitted_at: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct MergeAction {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MergeActionState {
    pub action: MergeAction,
    pub enabled: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MergeCapabilities {
    pub allowed_methods: Vec<String>,
    pub mergeable: Option<String>,
    pub merge_state_status: Option<String>,
    pub review_decision: Option<String>,
    pub actions: Vec<MergeActionState>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrDetail {
    pub url: String,
    pub actor: Section<Actor>,
    pub metadata: Section<PrMetadata>,
    pub labels: Section<Vec<Label>>,
    pub checks: Section<Vec<DetailCheck>>,
    pub reviews: Section<Vec<DetailReview>>,
    pub merge_capabilities: Section<MergeCapabilities>,
    pub stage_capabilities: Section<StageCapabilities>,
}

/// Whether the viewer may change the PR's draft status (author, or write access).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StageCapabilities {
    pub can_set_draft: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MergeAttempt {
    pub status: String,
    pub message: String,
}

// ---------------------------------------------------------------------------------------------
// Review (AI) sessions
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewPart {
    #[serde(rename = "type")]
    pub kind: String,
    pub text: Option<String>,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub input: Option<Value>,
    pub state: Option<String>,
    pub output: Option<String>,
    pub error_text: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewMessage {
    pub metadata: Option<MessageMetadata>,
    pub id: String,
    pub role: String,
    pub submission_id: Option<String>,
    pub parts: Vec<ReviewPart>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MessageMetadata {
    pub timestamp: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settlement {
    pub submission_id: String,
    pub outcome: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Usage {
    pub input: f64,
    pub output: f64,
    pub cost: f64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewSnapshot {
    pub session_id: String,
    pub messages: Vec<ReviewMessage>,
    pub settlements: Vec<Settlement>,
    pub running: bool,
    pub compacting: bool,
    pub revision: Option<String>,
    pub usage: Option<Usage>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewUpdateMessages {
    pub start: usize,
    pub delete_count: usize,
    pub items: Vec<ReviewMessage>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewUpdate {
    pub base_version: u64,
    pub version: u64,
    pub state: ReviewSnapshot,
    pub messages: ReviewUpdateMessages,
}

/// Port of `applyReviewUpdate` (packages/shared/src/review-conversation.ts).
pub fn apply_review_update(current: &ReviewSnapshot, version: u64, update: ReviewUpdate) -> Result<ReviewSnapshot, String> {
    let m = &update.messages;
    if update.base_version != version
        || update.version != version + 1
        || update.state.session_id != current.session_id
        || m.start + m.delete_count > current.messages.len()
    {
        return Err("Review stream is out of sync; reconnecting…".into());
    }
    let mut messages = Vec::with_capacity(current.messages.len() + m.items.len());
    messages.extend_from_slice(&current.messages[..m.start]);
    messages.extend(update.messages.items.iter().cloned());
    messages.extend_from_slice(&current.messages[m.start + m.delete_count..]);
    Ok(ReviewSnapshot { messages, ..update.state })
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SessionRef {
    pub id: String,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionPayload {
    pub session: SessionRef,
    pub session_head_sha: Option<String>,
    pub head_sha: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutomaticStatus {
    pub state: String,
    pub session_id: Option<String>,
    /// The commit the review's session is for.
    pub head_sha: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CheckoutStatus {
    pub state: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelInfo {
    pub provider_id: String,
    pub model_id: String,
    pub name: String,
    pub reasoning: bool,
    pub thinking_levels: Vec<String>,
    pub variants: Vec<String>,
    pub variant: Option<String>,
    pub thinking_level: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ModelList {
    pub models: Vec<ModelInfo>,
    #[serde(rename = "connectedProvidersCount")]
    pub connected_providers_count: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SetModelResult {
    pub model: Option<ModelInfo>,
}

/// `ReviewModelIntent` (packages/shared/src/review-model.ts).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelIntent {
    pub provider_id: String,
    pub model_id: String,
    pub variant: Option<String>,
    pub thinking_level: String,
}

// ---------------------------------------------------------------------------------------------
// Reading view
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReadingStats {
    pub original_changed_lines: u64,
    pub reading_changed_lines: u64,
    pub compression_percent: f64,
    pub original_files: u64,
    pub reading_files: u64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReadingDiff {
    pub smart_diff: String,
    pub summary: String,
    pub report_markdown: String,
    pub stats: ReadingStats,
    pub model: String,
    pub cached: bool,
}

// ---------------------------------------------------------------------------------------------
// Comment feed
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FeedItem {
    pub id: String,
    pub pr_url: String,
    pub pr_number: u64,
    pub pr_title: String,
    pub repository: String,
    pub kind: String,
    pub review_state: Option<String>,
    pub author_login: String,
    pub is_bot: bool,
    pub body: String,
    pub file_path: Option<String>,
    pub line: Option<u32>,
    pub created_at: String,
    pub read_at: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FeedList {
    pub items: Vec<FeedItem>,
    pub unread_count: u64,
    pub total_count: u64,
    pub sync_error: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// GitHub outbox (durable writes)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct GithubActor {
    pub id: u64,
    pub login: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Identity {
    pub actor: Option<GithubActor>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct OutboxError {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct OutboxAction {
    pub kind: String,
    pub body: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxCommand {
    pub operation_id: String,
    pub action: OutboxAction,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxOperation {
    pub command: OutboxCommand,
    pub revision: u64,
    pub attempts: u64,
    pub archived_at: Option<String>,
    pub status: String,
    pub error: Option<OutboxError>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutboxReceipt {
    pub outcome: String,
    pub operation: Option<OutboxOperation>,
    pub error: Option<OutboxError>,
}
