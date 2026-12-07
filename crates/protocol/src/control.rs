use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct ControlRequest {
    pub operation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ControlAction {
    Stop,
    Steer { text: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerControl {
    pub id: String,
    pub task_id: String,
    pub assignment_id: String,
    pub run_id: Option<String>,
    pub action: ControlAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlAck {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub event_id: String,
    pub id: String,
    pub assignment_id: String,
    pub state: ControlState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlState {
    Pending,
    Stopped,
    Delivered,
    Undelivered,
    Unknown,
    Queued,
}

impl ControlState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Stopped => "stopped",
            Self::Delivered => "delivered",
            Self::Undelivered => "undelivered",
            Self::Unknown => "unknown",
            Self::Queued => "queued",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ControlView {
    pub operation_id: String,
    pub task_id: String,
    pub run_id: Option<String>,
    pub state: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct IssueTransition {
    pub operation_id: String,
    pub state: String,
    pub reason: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct IssueAdmission {
    #[serde(flatten)]
    pub requirements: crate::ModelRequirements,
    // Optional only for the original first-start API.
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct IssueAssignmentChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(flatten)]
    pub requirements: crate::ModelRequirements,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_now: Option<bool>,
}

impl IssueAssignmentChange {
    pub fn valid(&self) -> bool {
        self.agent_id.as_deref().is_none_or(crate::valid_id)
            && self
                .category
                .as_deref()
                .is_none_or(crate::valid_category_id)
            && self.requirements.valid()
            && (self.agent_id.is_some()
                || self.category.is_some()
                || self.requirements.requested()
                || self
                    .prompt
                    .as_ref()
                    .is_some_and(|text| !text.trim().is_empty()))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AssignIssue {
    pub operation_id: String,
    #[serde(flatten)]
    pub change: IssueAssignmentChange,
}
