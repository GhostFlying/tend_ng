use serde::{Deserialize, Serialize};

pub const RETENTION_DEFAULT_DAYS: u32 = 30;
pub const RETENTION_DAY: i64 = 86_400;
pub const RETENTION_STAT_DAYS: i64 = 180;

pub fn valid_workspace_path(path: &str) -> bool {
    path.split_once('/')
        .is_some_and(|(kind, key)| matches!(kind, "tasks" | "workspaces") && crate::valid_id(key))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RetentionWorkspace {
    pub id: i64,
    pub path: String,
    pub generation: String,
    pub cleanup_due: bool,
    pub measure: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RetentionGrant {
    pub operation_id: String,
    pub workspace: RetentionWorkspace,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_stamp: Option<crate::WorkspaceStamp>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RetentionPage {
    pub scan_allowed: bool,
    pub next: Option<i64>,
    pub candidates: Vec<RetentionWorkspace>,
    pub recovery: Option<RetentionRecovery>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RetentionRecovery {
    pub seq: i64,
    pub grant: RetentionGrant,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RetentionDirectory {
    pub path: String,
    pub state: String,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct RetentionObservation {
    pub directories: Vec<RetentionDirectory>,
    pub reason: Option<String>,
    pub allocated_bytes: Option<i64>,
    pub size_unavailable: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RetentionRequest {
    pub workspace_root: String,
    #[serde(flatten)]
    pub action: RetentionAction,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RetentionAction {
    Poll {
        after: Option<i64>,
        recover_after: i64,
    },
    Grant {
        grant: RetentionGrant,
    },
    Finish {
        grant: RetentionGrant,
        observation: RetentionObservation,
    },
}
