//! Previous Server inspection endpoint during the Runner compatibility window.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub fn discussion_workspace_ids(path: &str) -> Option<(&str, &str, &str)> {
    let (issue, suffix) = path
        .strip_prefix("/api/v1/inspect/discussion-workspaces/")?
        .split_once('/')?;
    let (task, assignment) = suffix.split_once('/')?;
    [issue, task, assignment]
        .into_iter()
        .all(crate::valid_id)
        .then_some((issue, task, assignment))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DiscussionWorkspace {
    pub assignment_id: String,
    pub task_id: String,
    pub issue_id: String,
    pub runner_id: String,
    pub host_id: String,
    pub mounts: Vec<DiscussionMount>,
    pub unavailable: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DiscussionMount {
    pub repo_id: String,
    pub stamp: crate::WorkspaceStamp,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
}
