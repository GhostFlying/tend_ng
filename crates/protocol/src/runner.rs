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
    /// Native model/list evidence for this Agent's selected launcher and model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_model: Option<NativeModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_server: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl AgentProfile {
    /// The launcher binding is independent of the latest model/list response.
    pub fn execution_config(mut self) -> Self {
        self.native_model = None;
        self
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct NativeModel {
    pub model: String,
    pub supported_efforts: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ModelRequirements {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

impl ModelRequirements {
    pub fn needs_native_default(&self, agent: &AgentProfile) -> bool {
        self.model.is_some() && self.reasoning_effort.is_none() && agent.reasoning_effort.is_none()
    }

    pub fn requested(&self) -> bool {
        self.model.is_some() || self.reasoning_effort.is_some()
    }

    pub fn valid(&self) -> bool {
        [&self.model, &self.reasoning_effort]
            .into_iter()
            .flatten()
            .all(|v| !v.is_empty() && v.trim() == v && !v.chars().any(char::is_control))
    }

    pub fn matches(&self, agent: &AgentProfile) -> bool {
        self.model
            .as_ref()
            .is_none_or(|model| Some(model) == agent.model.as_ref())
            && self.reasoning_effort.as_ref().is_none_or(|effort| {
                agent.native_model.as_ref().is_some_and(|native| {
                    agent
                        .model
                        .as_ref()
                        .is_some_and(|model| model == &native.model)
                        && native.supported_efforts.contains(effort)
                })
            })
    }

    pub fn selection_error(&self, category: &str) -> crate::SelectionError {
        let mut error = crate::SelectionError::no_match(category);
        if self.requested() {
            error.error = format!("{}: {}", error.error, self.no_match());
        }
        error
    }

    pub fn no_match(&self) -> String {
        format!(
            "No eligible registered Agent matches these requirements (model: {}, reasoning effort: {}). Check the named Agent's configured model, its launcher's supported efforts, repositories and capabilities.",
            self.model.as_deref().unwrap_or("any"),
            self.reasoning_effort
                .as_deref()
                .unwrap_or("configured default")
        )
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(flatten)]
    pub requirements: ModelRequirements,
    pub category: String,
    #[serde(default)]
    pub repo_ids: Vec<String>,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
}

impl AgentQuery {
    pub fn valid(&self) -> bool {
        self.requirements.valid()
            && self.agent_id.as_deref().is_none_or(crate::valid_id)
            && crate::valid_category_id(&self.category)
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host_id: String,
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
    pub github_attempts: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cq_watches: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_watches: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timer_waits: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dynamic_categories: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal_usage: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repo_guidance: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub task_model_requirements: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub task_workspace_continuation: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recursive_issue_trees: bool,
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

impl Placement {
    pub fn execution_agent(&self) -> AgentProfile {
        let mut agent = self.agent.clone();
        if let Some(effort) = &self.reasoning_effort {
            agent.reasoning_effort = Some(effort.clone());
        }
        agent
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Placement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub assignment_id: String,
    pub runner_id: String,
    pub host_id: String,
    pub agent: AgentProfile,
}

/// Root Work has depth zero. A bound Review may sit one level below the deepest Work.
pub const MAX_ISSUE_DEPTH: u32 = 3;
pub const DELEGATION_DEPTH_ERROR: &str =
    "Maximum Issue delegation depth reached; complete this work in the current Task";

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct TaskAssignment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_guidance_version: Option<String>,
    /// This Issue took over its existing Feishu group after an owner mention.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub feishu_group_source: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<crate::ScheduledOccurrence>,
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
    pub root_issue_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_owner_refs: Option<OwnerRoutingRefs>,
    pub work: DispatchIssue,
}

/// Existing Issue references a successor can use without the predecessor's local receipts.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct OwnerRoutingRefs {
    pub artifacts: Vec<String>,
    pub attentions: Vec<String>,
    pub children: Vec<String>,
    pub messages: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct InvestigationReceipt {
    pub message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_attention_id: Option<String>,
}

pub fn can_mount_registered_repo(role: AgentRole, top_level: bool) -> bool {
    role == AgentRole::Work || (role == AgentRole::Coordinator && top_level)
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

    pub fn can_delegate(&self) -> bool {
        self.uses_owner_input()
            && self
                .depth
                .unwrap_or(u32::from(self.parent_issue_id.is_some()))
                < MAX_ISSUE_DEPTH
    }

    pub fn workspace_key(&self) -> Option<&str> {
        self.workspace_key
            .as_deref()
            .or(self.root_issue_id.as_deref())
            .or(self.parent_issue_id.as_deref())
            .filter(|key| !key.starts_with("tasks/"))
    }

    pub fn workspace_path(&self) -> String {
        // A legacy top-level coordinator used a Task-scoped directory. A
        // successor can explicitly preserve that binding without relocating files.
        if let Some(path) = &self.workspace_key
            && path.starts_with("tasks/")
        {
            return path.clone();
        }
        match self.workspace_key() {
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

pub const RUN_COMMENTARY_BATCH: usize = 8;
pub const RUN_COMMENTARY_WINDOW: usize = 12;
pub const MAX_RUN_COMMENTARY_BYTES: usize = 4096;
pub const MAX_RUN_COMMENTARY_ITEM_ID_BYTES: usize = 256;

pub fn valid_commentary_item_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_RUN_COMMENTARY_ITEM_ID_BYTES
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RunCommentary {
    pub run_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub seq: i64,
    pub text: String,
    pub created_at_ms: i64,
}

impl RunCommentary {
    pub fn receipt_id(&self) -> String {
        serde_json::to_string(&[&self.run_id, &self.turn_id, &self.item_id])
            .expect("commentary receipt strings serialize")
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RunnerSync {
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub repo_guidance_cursors: std::collections::BTreeMap<String, Option<String>>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commentary: Vec<RunCommentary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_preparations: Vec<WorkspacePreparation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_backfill: Option<crate::TokenBackfillSync>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RepoGuidanceEdit {
    pub version: String,
    pub text: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RepoGuidanceDelta {
    pub through: String,
    pub repositories: std::collections::BTreeMap<String, Vec<RepoGuidanceEdit>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RunnerSyncReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_guidance_delta: Option<RepoGuidanceDelta>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub run_commentary: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmed_commentary: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub workspace_preparation: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmed_preparations: Vec<PreparationReceipt>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub issue_schedules: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub issue_reassignment: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_categories: Option<Vec<AgentCategory>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_capabilities: Option<Vec<crate::Capability>>,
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
    pub github_attempts: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub task_model_requirements: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recursive_issue_trees: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cq_watches: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_watches: bool,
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

pub const WORKSPACE_PREPARATION_BATCH: usize = 16;

/// The latest known workspace preparation for a local launch attempt, not
/// evidence that the native turn started. The source may coalesce revisions.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct WorkspacePreparation {
    pub attempt: String,
    pub revision: i64,
    pub assignment_id: String,
    pub run_id: String,
    pub status: PreparationStatus,
    pub started_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<PreparationPhase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PreparationReceipt {
    pub attempt: String,
    pub revision: i64,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PreparationStatus {
    Preparing,
    Complete,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PreparationPhase {
    Fetch,
    Resolve,
    Checkout,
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
    /// Runner clock when native receipt was confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub received_ms: Option<i64>,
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
    AssignChildIssue {
        child_issue_id: String,
        change: crate::IssueAssignmentChange,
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
    ManageSchedule {
        change: crate::ScheduleChange,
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
    /// Server intake order, independent of when the input becomes deliverable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_seq: Option<i64>,
    /// Non-input reconciliation facts, supplied only with a real continuation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_review_waits: Vec<ClosedReviewWait>,
    #[serde(flatten)]
    pub input: IssueInput,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ClosedReviewWait {
    pub attention_id: String,
    pub closure_id: String,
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
    ChildReport {
        artifacts: Vec<Artifact>,
    },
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
    /// Native workspace default bound before turn submission for a model-only Task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_effort: Option<String>,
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
    /// The automatic fetch retry budget used before this failed native start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_retry: Option<StartupRetry>,
    /// Millisecond precision from the same sample as started_at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    /// Runner clock at durable stop, including preparation failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_ms: Option<i64>,
    /// Final assistant text from the completed native turn, carried by its stop receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_reply: Option<String>,
    /// Private resume provenance, present only after a verified native stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_execution: Option<crate::NativeExecutionStamp>,
    pub phase: RunPhase,
}

impl RunObservation {
    pub fn failed_before_turn(&self) -> bool {
        self.turn_id.is_none()
            && matches!(
                self.phase,
                RunPhase::Stopped {
                    outcome: RunOutcome::Failed,
                    ..
                }
            )
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum StartupRetry {
    NotRetried,
    Retried { first_error: String },
    Interrupted { first_error: String },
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

pub fn admit_child_agent<'a>(
    profile: &'a RunnerProfile,
    catalogue: &[AgentCategory],
    capabilities: &[crate::Capability],
    id: &str,
    work: &DispatchIssue,
) -> Result<&'a AgentProfile, crate::SelectionError> {
    crate::check_capabilities(capabilities, &work.required_capabilities)?;
    let category = crate::check_agent_category(catalogue, id, Some(false)).map_err(|error| {
        crate::SelectionError {
            code: "category_unavailable",
            error,
        }
    })?;
    if profile.supports_category(category, false)
        && let Some(agent) = matching_task_agent(
            profile,
            category,
            catalogue,
            work,
            work.agent.as_ref().map(|pin| pin.id.as_str()),
        )
    {
        return Ok(agent);
    }
    Err(work.requirements.selection_error(id))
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
        &work.requirements,
        named,
    )
    .next()
}

pub fn matching_agents<'profile, 'filters>(
    profile: &'profile RunnerProfile,
    category: &'filters AgentCategory,
    categories: &[AgentCategory],
    repos: &[String],
    capabilities: &'filters [String],
    requirements: &'filters ModelRequirements,
    named: Option<&'filters str>,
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
        eligible
            && (!requirements.requested() || profile.task_model_requirements)
            && named.is_none_or(|id| agent.id == id)
            && requirements.matches(agent)
            && agent.category == category.id
            && (coordinator || satisfies(agent))
    })
}
