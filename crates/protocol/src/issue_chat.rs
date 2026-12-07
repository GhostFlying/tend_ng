use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IssueMessageKind {
    User,
    Agent,
    Dispatch,
    Relay,
    Run,
    Takeover,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "origin", rename_all = "snake_case")]
pub enum DispatchProvenance {
    MainChat {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_name: Option<String>,
    },
    OtherChat,
    IssueDelegation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_name: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IssueReplyPrimary {
    Native,
    Message,
    Report,
    Review,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct IssueNativeReply {
    pub primary: IssueReplyPrimary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    pub user_message_ids: Vec<String>,
}

/// Read-side association with a formal report part in the same Feishu group.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct FeishuReportQuote {
    pub report_id: String,
    pub part: u64,
    pub provider_message_id: String,
}

/// Exact directory target for a structured, named author on a user read.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentDefinitionLink {
    Runner {
        runner_id: String,
        agent_id: String,
        assignment_id: String,
    },
    Router {
        name: String,
    },
}

/// The display fields shared by the signature preview and the directory.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct AgentPreviewConfig {
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

impl From<&crate::AgentProfile> for AgentPreviewConfig {
    fn from(agent: &crate::AgentProfile) -> Self {
        Self {
            category: agent.category.clone(),
            app_server: agent.app_server.clone(),
            model: agent.model.clone(),
            reasoning_effort: agent.reasoning_effort.clone(),
        }
    }
}

/// Configuration evidence may outlive the directory target.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentNamePreview {
    Runner {
        agent_id: String,
        runner_id: String,
        host_id: String,
        source: AgentPreviewConfig,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current: Option<AgentPreviewConfig>,
    },
    Router {
        name: String,
        current: AgentPreviewConfig,
    },
}

impl AgentNamePreview {
    pub fn name(&self) -> &str {
        match self {
            Self::Runner { agent_id, .. } => agent_id,
            Self::Router { name, .. } => name,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct IssueMessage {
    pub id: String,
    pub issue_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_number: Option<i64>,
    pub issue_title: String,
    pub kind: IssueMessageKind,
    pub author: String,
    /// Only projected on Owner delivery, never used to authorize a write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_source: Option<crate::OwnerMessageSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_report_quote: Option<FeishuReportQuote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_review_source: Option<FeishuReviewSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_feishu_group: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_link: Option<AgentDefinitionLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_preview: Option<Box<AgentNamePreview>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<crate::Artifact>,
    pub text: String,
    pub reply_to: Option<String>,
    pub run_id: Option<String>,
    pub source_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forwarded_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_provenance: Option<DispatchProvenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_reply: Option<IssueNativeReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_withdrawal: Option<crate::AttentionWithdrawal>,
    /// Ordinary waits this owner message cleared at intake. Fixed on delivery.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleared_attentions: Vec<crate::ClearedAttention>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_comment_receipts: Vec<IssueReviewCommentReceipt>,
    pub created_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct FeishuReviewSource {
    pub mr_url: String,
    pub chat_id: String,
    pub message_id: String,
    pub author_id: String,
    pub sender_kind: String,
    pub root_id: Option<String>,
    pub is_owner: bool,
    pub parent_id: Option<String>,
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct IssueReviewCommentReceipt {
    pub mr_number: i64,
    pub mr_url: String,
    pub comments: Vec<IssueReceivedReviewComment>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct IssueReceivedReviewComment {
    pub input_id: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_url: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct IssueMessagePage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_number: Option<i64>,
    pub title: String,
    #[serde(default)]
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct_origin: bool,
    #[serde(default)]
    pub awaiting_start: bool,
    pub messages: Vec<IssueMessage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commentary: Vec<crate::RunCommentary>,
    /// Latest commentary for an active Run, independent of the message cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_commentary: Option<crate::RunCommentary>,
    pub next_before: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approvals: Vec<IssueApprovalEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipts: Option<IssueInputReceipts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_entries: Option<Vec<IssueDeliveryEntry>>,
    /// Snapshot for history pages, or the last consumed revision of a delta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_version: Option<i64>,
    /// Self-contained CLI continuation, preserving the same history snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_cursor: Option<String>,
    /// Two disjoint slices, oldest first, from the same activity snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_gap: Option<IssueActivityGap>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_entries: Vec<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more_changes: bool,
    /// The same bounded title history exposed by the Issue overview. The
    /// timeline merges these existing facts in locally; it never turns a
    /// rename into a chat message or another Agent input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_history: Option<crate::IssueTitleHistory>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct IssueActivityGap {
    pub older_count: usize,
    pub before: i64,
}

/// Outstanding delayed Issue messages in the selected timeline, independent of
/// the message page cursor. A bound input is represented by its normal Run.
#[derive(Debug, Deserialize, Serialize)]
pub struct IssueInputReceipts {
    pub observed_at_ms: i64,
    pub batches: Vec<IssueInputReceipt>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct IssueInputReceipt {
    pub task_id: String,
    pub batch_id: String,
    pub after_message_id: String,
    pub message_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_name: Option<String>,
    pub due_at_ms: i64,
    pub state: IssueInputReceiptState,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueInputReceiptState {
    Delayed,
    Queued,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct IssueApprovalEvent {
    pub decision: crate::ApprovalDecision,
    pub report_title: String,
    pub issue_id: String,
    pub before_message_id: Option<String>,
}

pub fn issue_messages_path(id: &str) -> String {
    format!("/api/v1/issues/{id}/messages")
}

pub const RUN_TRACE_MEDIA_TYPE: &str = "application/vnd.tend.run-trace+json";

pub fn rollout_path(id: &str) -> String {
    format!("/api/v1/runs/{id}/rollout")
}

pub fn rollout_id(path: &str) -> Option<&str> {
    path.strip_prefix("/api/v1/runs/")?
        .strip_suffix("/rollout")
        .filter(|id| crate::valid_id(id))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct NativeTurnRef {
    pub thread_id: String,
    pub turn_id: String,
}

pub fn retired_rollout_path(origin: &str, run: &str) -> String {
    format!("/api/v1/history/{origin}/runs/{run}/rollout")
}

pub fn retired_rollout_ids(path: &str) -> Option<(&str, &str)> {
    let (origin, run) = path
        .strip_prefix("/api/v1/history/")?
        .strip_suffix("/rollout")?
        .split_once("/runs/")?;
    (crate::valid_id(origin) && crate::valid_id(run)).then_some((origin, run))
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ActivityRunClock {
    pub run: String,
    pub start_ms: Option<i64>,
    pub stop_ms: Option<i64>,
    pub outcome: Option<String>,
    pub stop_server_clock: i64,
}

/// The delivery timeline uses its own cursor. Legacy message clients keep
/// paging by the original issue_messages sequence.
#[derive(Debug, Deserialize, Serialize)]
pub struct IssueDeliveryEntry {
    /// Opaque position in the activity snapshot, usable as an exclusive bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_cursor: Option<i64>,
    /// The original question and its existing user decision destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<IssueActivityPrompt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_clock: Option<ActivityRunClock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_seq: Option<i64>,
    pub seq: i64,
    pub recorded_ms: Option<i64>,
    pub message_id: Option<String>,
    pub message_in_scope: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub approval: Option<IssueApprovalEvent>,
    pub event: Option<IssueDeliveryOriginal>,
    pub receipts: IssueDeliveryEvidencePage,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct IssueActivityPrompt {
    pub attention_id: String,
    pub question_id: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_version: Option<u32>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct IssueDeliveryOriginal {
    pub kind: String,
    pub source_issue: IssueDeliveryIssue,
    pub source_task: Option<String>,
    pub source_run: Option<String>,
    /// Original business fact. Not an instruction or authority to act.
    pub fact: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct IssueDeliveryIssue {
    pub id: String,
    pub number: i64,
    pub title: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct IssueDeliveryEvidencePage {
    pub receipts: Vec<IssueDeliveryEvidence>,
    pub next_after: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct IssueDeliveryEvidence {
    pub id: String,
    pub entry_seq: i64,
    pub kind: String,
    pub message_id: Option<String>,
    pub mode: Option<String>,
    pub watch_id: Option<String>,
    pub source_issue: IssueDeliveryIssue,
    /// False when the legacy forwarding record proves where its message
    /// lives, but not the Issue of the sender.
    pub source_verified: bool,
    pub source_task: Option<String>,
    pub source_run: Option<String>,
    pub target_issue: IssueDeliveryIssue,
    pub task_id: String,
    pub enqueued_task: Option<String>,
    pub assignment_id: Option<String>,
    pub agent_name: Option<String>,
    pub run_id: Option<String>,
    pub enqueued_ms: Option<i64>,
    pub received_ms: Option<i64>,
    pub due_ms: Option<i64>,
    pub batch: bool,
    pub flush: bool,
    /// The Issue containing the exact message_id, when present.
    pub original_issue_id: String,
    pub state: IssueDeliveryEvidenceState,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueDeliveryEvidenceState {
    Delayed,
    Queued,
    Received,
    Unconfirmed,
    Undelivered,
    Requeued,
}
