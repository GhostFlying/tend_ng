use crate::{
    AgentCategory, AgentRole, AttentionRequest, DispatchIssue, IssueMessage, legacy_agent_role,
};
use serde::{Deserialize, Serialize};

pub const RUNNER_PROTOCOL: u32 = 2;
pub const EXECUTION_HOSTS_PATH: &str = "/api/v1/execution-hosts";
pub const RUNNER_SYNC_BATCH: usize = 32;
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct AgentProfile {
    pub id: String,
    pub category: String,
    pub revision: String,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_server: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AgentPin {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_id: Option<String>,
}

impl AgentPin {
    pub fn valid(&self) -> bool {
        crate::valid_id(&self.id) && self.runner_id.as_deref().is_none_or(crate::valid_id)
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct AgentQuery {
    pub category: String,
    #[serde(default)]
    pub repo_ids: Vec<String>,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
}

impl AgentQuery {
    pub fn valid(&self) -> bool {
        crate::valid_category_id(&self.category)
            && self
                .repo_ids
                .iter()
                .chain(&self.required_capabilities)
                .all(|id| !id.trim().is_empty())
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct AgentCandidate {
    pub runner_id: String,
    pub available: bool,
    pub agent: AgentProfile,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RunnerProfile {
    pub runner_id: String,
    pub host_id: String,
    pub repos: Vec<String>,
    pub agents: Vec<AgentProfile>,
    pub slot_limit: u32,
    pub running_slots: u32,
    pub available_for_assignment: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspect_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub standby: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared_reviews: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub handoff_slots: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub codebase_review_comments: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct_issue_owners: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cq_watches: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timer_waits: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dynamic_categories: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal_usage: bool,
}

impl RunnerProfile {
    pub fn supports_category(&self, category: &AgentCategory, top_level: bool) -> bool {
        (self.dynamic_categories || legacy_agent_role(&category.id) == Some(category.role))
            && (!top_level || category.role == AgentRole::Coordinator || self.direct_issue_owners)
    }

    pub fn valid(&self) -> bool {
        crate::valid_id(&self.runner_id)
            && crate::valid_id(&self.host_id)
            && self.running_slots <= self.slot_limit
            && self.available_for_assignment <= self.slot_limit - self.running_slots
            && self.agents.iter().all(|agent| {
                crate::valid_id(&agent.id)
                    && agent.app_server.as_deref().is_none_or(crate::valid_id)
                    && !agent.category.is_empty()
                    && (!self.dynamic_categories || crate::valid_category_id(&agent.category))
                    && !agent.revision.is_empty()
            })
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Placement {
    pub assignment_id: String,
    pub runner_id: String,
    pub host_id: String,
    pub agent: AgentProfile,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct TaskAssignment {
    pub placement: Placement,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub issue_cancelled_at_assignment: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_role: Option<AgentRole>,
    pub task_id: String,
    pub issue_id: String,
    pub source_message_id: String,
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_issue_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<crate::HandoffContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followup: Option<CoordinationFollowup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub investigation: Option<InvestigationReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<crate::TendReview>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_history: Vec<IssueInput>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owner_message_history: Vec<crate::OwnerMessageHistory>,
    pub work: DispatchIssue,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct InvestigationReceipt {
    pub message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_attention_id: Option<String>,
}

/// Remove an exact copy of a published body from a native final. Keep the
/// surrounding answer, including a short conclusion word used in a sentence.
pub fn remove_conclusion_echo(text: &mut String, body: &str) {
    let body = body.trim();
    if body.is_empty() || !text.contains(body) {
        return;
    }
    use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag};

    // Offsets refer to the original Markdown. Only whole top-level blocks
    // may be removed. In particular, the bytes inside a fenced log, quoted
    // message, list item or multiline paragraph belong to that evidence.
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut blocks = Vec::new();
    let mut depth = 0;
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        if matches!(event, Event::End(_)) {
            depth -= 1;
            continue;
        }
        if depth == 0 {
            let end = range.start + text[range.clone()].trim_end().len();
            // The parser may exclude indentation from a code block's start.
            let indented = matches!(event, Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)));
            let paragraph = matches!(event, Event::Start(Tag::Paragraph));
            blocks.push((range.start..end, paragraph, indented));
        }
        if matches!(event, Event::Start(_)) {
            depth += 1;
        }
    }
    let mut result = String::new();
    let mut copied = 0;
    for (start, _) in text.match_indices(body) {
        let end = start + body.len();
        let first = blocks.partition_point(|(r, _, _)| r.end <= start);
        let Some((range, paragraph, indented)) = blocks.get(first) else {
            break;
        };
        if *indented
            || start < range.start
            || blocks
                .binary_search_by_key(&end, |(r, _, _)| r.end)
                .is_err()
        {
            continue;
        }
        let prefix = &text[range.start..start];
        if !prefix.is_empty() && !(*paragraph && conclusion_caption(prefix)) {
            continue;
        }
        result.push_str(&text[copied..range.start]);
        copied = end;
    }
    if copied != 0 {
        result.push_str(&text[copied..]);
        // Leading spaces can be the delimiter of an indented log.
        *text = result.trim_matches(['\n', '\r']).to_owned();
        if text.trim().is_empty() {
            text.clear();
        }
    }
}

fn conclusion_caption(prefix: &str) -> bool {
    let prefix = prefix.trim();
    let caption = prefix
        .trim_matches('*')
        .trim_end_matches([':', '：'])
        .trim_end()
        .trim_matches('*');
    caption != prefix
        && (matches!(caption, "结论" | "调查结论")
            || caption.eq_ignore_ascii_case("conclusion")
            || caption.eq_ignore_ascii_case("investigation conclusion"))
}

#[test]
fn conclusion_echo_preserves_the_followup_answer() {
    for (body, native, expected) in [
        (
            "Original.",
            "Conclusion: Original.\n\nTwo weeks.",
            "Two weeks.",
        ),
        (
            "Original.",
            "Two weeks. Evidence: Original.",
            "Two weeks. Evidence: Original.",
        ),
        (
            "未确认。",
            "调查结论：未确认。\n\niOS 样本未确认。Android 已确认。",
            "iOS 样本未确认。Android 已确认。",
        ),
        (
            "未确认。",
            "调查结论：未确认。\n\n~~~text\n未确认。\n~~~\n\n> 未确认。\n\n    未确认。\n\n- 未确认。",
            "~~~text\n未确认。\n~~~\n\n> 未确认。\n\n    未确认。\n\n- 未确认。",
        ),
        (
            "First.\n\nSecond.",
            "First.\n\nSecond.\n\nAnswer.",
            "Answer.",
        ),
        ("未确认。", "未确认。\n\n    未确认。", "    未确认。"),
        ("未确认。", "iOS 样本：未确认。", "iOS 样本：未确认。"),
        (
            "1.0",
            "The sample is version 1.0.1",
            "The sample is version 1.0.1",
        ),
        (
            "Yes",
            "Yes\n\nYes is the recorded response.",
            "Yes is the recorded response.",
        ),
    ] {
        let mut text = native.to_owned();
        remove_conclusion_echo(&mut text, body);
        assert_eq!(text, expected);
    }
}

impl TaskAssignment {
    pub fn role(&self) -> Option<AgentRole> {
        legacy_agent_role(&self.placement.agent.category).or(self.agent_role)
    }

    pub fn owns_root(&self) -> bool {
        self.parent_issue_id.is_none() && self.uses_owner_input()
    }

    pub fn uses_owner_input(&self) -> bool {
        matches!(self.role(), Some(AgentRole::Coordinator | AgentRole::Work))
    }

    pub fn workspace_path(&self) -> String {
        match self
            .workspace_key
            .as_deref()
            .or(self.parent_issue_id.as_deref())
        {
            Some(key) => format!("workspaces/{key}"),
            None => format!("tasks/{}", self.task_id),
        }
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CoordinationFollowup {
    pub previous_task_id: String,
    pub issue_state: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_candidates: Vec<FollowupNativeTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_report: Option<FollowupReport>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FollowupNativeTurn {
    pub run_id: String,
    pub thread_id: String,
    pub turn_id: String,
    /// Older stop receipts can be checked against the exact original local Run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<crate::NativeExecutionStamp>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FollowupReport {
    pub report_id: String,
    pub summary: String,
    pub artifact_ids: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum ClaimDecision {
    Accepted,
    Rejected { reason: String },
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ClaimReceipt {
    pub assignment_id: String,
    pub decision: ClaimDecision,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RunnerSync {
    pub protocol: u32,
    /// The Runner can upload immutable files retained by its same-host predecessors.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repair_host_artifacts: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drained: bool,
    // Present only after the local drain fence is installed. Counts prepared,
    // running and recovering executions until they actually settle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_active_slots: Option<u32>,
    pub profile: RunnerProfile,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reclaim_receipts: Vec<crate::WorkspaceReclaimReceipt>,
    pub receipts: Vec<ClaimReceipt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<RunObservation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub records: Vec<RunnerRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub token_usage: Vec<crate::RunTokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_backfill: Option<crate::TokenBackfillSync>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RunnerSyncReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_categories: Option<Vec<AgentCategory>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_slot_limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_acknowledged: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub proposal_approval: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stage_attention: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub issue_rename: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub attention_withdrawal: bool,
    /// Confirmed withdrawal operations that actually removed a question.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applied_attention_withdrawals: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub issue_feishu_group: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_group_replies: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub independent_group_posts: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inline_investigations: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cq_watches: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timer_waits: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub additional_work_delegation: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_reclaims: Vec<crate::WorkspaceReclaim>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmed_reclaims: Vec<String>,
    pub assignments: Vec<TaskAssignment>,
    pub confirmed_receipts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmed_runs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmed_operations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmed_token_usage: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub token_usage_supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_backfill: Option<crate::TokenBackfillWork>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<IssueDelivery>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub controls: Vec<crate::RunnerControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_to: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uploads: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum RunnerRecord {
    Run(RunObservation),
    Operation(WorkOperation),
    Control(crate::ControlAck),
    IssueSteered(IssueSteerReceipt),
    Handoff(crate::HandoffProof),
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct IssueSteerReceipt {
    pub event_id: String,
    pub input_id: String,
    pub run_id: String,
    pub assignment_id: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct WorkOperation {
    pub operation_id: String,
    pub assignment_id: String,
    pub run_id: String,
    pub action: WorkAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission: Option<ChildTaskAdmission>,
}

/// Captured together with the local tool receipt, before a possibly offline sync.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ChildTaskAdmission {
    pub agent: Option<AgentProfile>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkAction {
    ObserveSubagent {
        observation: crate::SubagentObservation,
    },
    RecordReview {
        review: crate::ReviewConclusion,
    },
    Delegate {
        issue_id: String,
        task_id: String,
        category: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        isolated_workspace: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        additional_work_reason: Option<String>,
        work: DispatchIssue,
    },
    RequestReview {
        issue_id: String,
        task_id: String,
        candidate: String,
        scope: String,
        work: DispatchIssue,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        rereview: bool,
    },
    DeliverReview {
        result: crate::TendReviewConclusion,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    StopTask {
        task_id: String,
    },
    SetIssueState {
        state: String,
        reason: String,
    },
    ManageFeishuGroup {
        #[serde(flatten)]
        change: crate::FeishuGroupChange,
    },
    RenameIssue {
        issue_id: String,
        title: String,
    },
    CloseIssue {
        summary: String,
    },
    SubmitArtifact {
        name: String,
        bytes: u64,
    },
    PublishInvestigation {
        text: String,
        corrects: Option<String>,
        artifact_ids: Vec<String>,
    },
    ReportIssue {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
        summary: String,
        artifact_ids: Vec<String>,
    },
    AskAttention {
        request: AttentionRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<crate::ProposalRequest>,
    },
    // A distinct tag makes an unnegotiated transfer fail, not silently
    // become a question without a delivery dependency on an older Server.
    AskStageAttention {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        investigation_review: bool,
        request: AttentionRequest,
        report_id: String,
    },
    WithdrawAttention {
        request: crate::WithdrawAttention,
    },
    EscalateAttention {
        attention_id: String,
    },
    AnswerChildAttention {
        attention_id: String,
        answer: String,
    },
    ForwardIssueMessage {
        child_issue_id: String,
        message_id: String,
    },
    LinkPull {
        url: String,
    },
    WatchExternal {
        condition: crate::ExternalCondition,
        mode: crate::WatchMode,
    },
    WaitUntil {
        timer: crate::TimerWait,
    },
    ClearExternalWaits,
    ConfirmExternal {
        fact_id: String,
        fact: crate::ExternalFact,
    },
    FindPull {
        task_id: String,
    },
    PostIssueMessage {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        independent: bool,
    },
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct IssueDelivery {
    pub assignment_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer_run_id: Option<String>,
    #[serde(flatten)]
    pub input: IssueInput,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct IssueInput {
    pub input_id: String,
    pub child_issue_id: String,
    pub child_task_id: String,
    #[serde(flatten)]
    pub cause: IssueInputCause,
    pub summary: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IssueInputCause {
    TimerDue {
        watch_id: String,
        #[serde(flatten)]
        timer: crate::TimerWait,
    },
    ExternalFact {
        watch_id: String,
        fact_id: String,
        mode: crate::WatchMode,
        fact: crate::ExternalFact,
        error: Option<String>,
    },
    CodebaseReviewComment {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review_message: Option<Box<IssueMessage>>,
        mode: crate::WatchMode,
        comment: crate::CodebaseReviewComment,
    },
    IssueClosed,
    IssueMessage {
        message: IssueMessage,
    },
    AttentionRequested {
        attention_id: String,
        request: AttentionRequest,
    },
    AttentionAnswered {
        attention_id: String,
        answer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_message_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_source: Option<crate::OwnerMessageSource>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval: Option<crate::OwnerApprovalInput>,
    },
    ArtifactAvailable {
        artifact: Artifact,
    },
    NoCandidate {
        missing_repo_ids: Vec<String>,
        category: String,
        required_capabilities: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    ReviewFinished {
        review: crate::TendReview,
        source_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<crate::TendReviewConclusion>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    ReviewRequested {
        review: crate::TendReview,
        base_refs: std::collections::BTreeMap<String, String>,
    },
    TaskCancelled {
        control_id: String,
    },
    TaskStopped {
        run_id: String,
        outcome: RunOutcome,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Artifact {
    pub id: String,
    pub name: String,
    pub bytes: u64,
    pub available: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RunObservation {
    pub event_id: String,
    pub assignment_id: String,
    pub task_id: String,
    pub run_id: String,
    pub thread_id: Option<String>,
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<crate::WorkBranch>,
    /// Runner wall clock when it received confirmation of this native start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    /// Final assistant text from the completed native turn, carried by its stop receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_reply: Option<String>,
    /// Private resume provenance, present only after a verified native stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_execution: Option<crate::NativeExecutionStamp>,
    pub phase: RunPhase,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RunPhase {
    Started,
    Stopped {
        outcome: RunOutcome,
        error: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        waiting_for_children: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        waiting_for_attention: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        queued_input: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        waiting_for_external: bool,
    },
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Completed,
    Failed,
    Cancelled,
}

pub fn runner_sync_path(runner_id: &str) -> String {
    format!("/api/v1/runners/{runner_id}/sync")
}

pub fn reconcile_path(runner_id: &str, task_id: &str) -> String {
    format!("/api/v1/runners/{runner_id}/reconcile/{task_id}")
}

pub fn matching_task_agent<'a>(
    profile: &'a RunnerProfile,
    category: &AgentCategory,
    categories: &[AgentCategory],
    work: &DispatchIssue,
    named: Option<&str>,
) -> Option<&'a AgentProfile> {
    matching_agents(
        profile,
        category,
        categories,
        &work.repo_ids,
        &work.required_capabilities,
    )
    .find(|agent| named.is_none_or(|id| agent.id == id))
}

pub fn matching_agents<'profile, 'filters>(
    profile: &'profile RunnerProfile,
    category: &'filters AgentCategory,
    categories: &[AgentCategory],
    repos: &[String],
    capabilities: &'filters [String],
) -> impl Iterator<Item = &'profile AgentProfile> + use<'profile, 'filters> {
    let satisfies = move |agent: &AgentProfile| {
        capabilities
            .iter()
            .all(|cap| agent.capabilities.contains(cap))
    };
    let coordinator = category.role == AgentRole::Coordinator;
    let eligible = repos.iter().all(|repo| profile.repos.contains(repo))
        && (!coordinator
            || capabilities.is_empty()
            || profile.agents.iter().any(|agent| {
                categories.iter().any(|entry| {
                    // Before category negotiation, issue-router capability matching
                    // included all four built-in delegated categories, including review.
                    let can_provide_capabilities = entry.role == AgentRole::Work
                        || (!profile.dynamic_categories && entry.id == "review");
                    entry.id == agent.category
                        && can_provide_capabilities
                        && entry.dispatchable(false)
                        && profile.supports_category(entry, false)
                }) && satisfies(agent)
            }));
    profile.agents.iter().filter(move |agent| {
        eligible && agent.category == category.id && (coordinator || satisfies(agent))
    })
}
