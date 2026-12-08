use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimerWait {
    pub due_at: String,
    pub reason: String,
}

impl TimerWait {
    pub fn deadline_ms(&self) -> Option<i64> {
        if self.reason.trim().is_empty() || self.reason.len() > 2048 {
            return None;
        }
        let time = chrono::DateTime::parse_from_rfc3339(&self.due_at).ok()?;
        Some(time.timestamp_millis() + i64::from(time.timestamp_subsec_nanos() % 1_000_000 != 0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalCondition {
    pub url: String,
    pub event: ExternalKind,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_attempt: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalKind {
    Pull,
    Ci,
    Cq,
    Review,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CqNode {
    pub workflow: String,
    pub workflow_run_id: i64,
    pub run_number: i64,
    pub node_run_id: i64,
    pub tested_sha: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalFact {
    pub url: String,
    pub event: ExternalKind,
    pub state: String,
    pub head_sha: Option<String>,
    pub check: Option<String>,
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cq_node: Option<CqNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_passed: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodebaseCommentSource {
    ThreadComment,
    ReviewNote,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuMessageRef {
    pub chat_id: String,
    pub message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodebaseReviewComment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_source: Option<FeishuMessageRef>,
    pub id: String,
    pub source: CodebaseCommentSource,
    pub repository: String,
    pub number: i64,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub created_at: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub positions: Vec<CodebaseCommentPosition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<CodebaseCommentDiff>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outdating_diff: Option<CodebaseCommentDiff>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodebaseCommentPosition {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_column: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_column: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodebaseCommentDiff {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_patch: Option<String>,
}

impl ExternalFact {
    pub fn has_terminal_conclusion(&self) -> bool {
        matches!(
            self.state.as_str(),
            "success" | "failure" | "cancelled" | "skipped"
        )
    }
}

impl ExternalCondition {
    pub fn normalize(&mut self) -> bool {
        let Some(pull) = crate::GitHubPull::parse(&self.url) else {
            return false;
        };
        self.url = pull.url();
        if !self.normalize_head() {
            return false;
        }
        match self.event {
            ExternalKind::Cq | ExternalKind::Review => false,
            ExternalKind::Pull => {
                self.run_attempt.is_none()
                    && matches!(self.state.as_str(), "open" | "merged" | "closed")
                    && self.check.is_none()
                    && self.run_id.is_none()
            }
            ExternalKind::Ci => {
                matches!(
                    self.state.as_str(),
                    "pending" | "success" | "failure" | "cancelled" | "skipped" | "terminal"
                ) && self
                    .check
                    .as_ref()
                    .is_none_or(|check| !check.trim().is_empty())
                    && match self.run_attempt {
                        Some(attempt) => {
                            attempt > 0
                                && self.head_sha.is_some()
                                && self.check.is_none()
                                && self.run_id.as_ref().is_some_and(|id| {
                                    id.parse::<u64>()
                                        .is_ok_and(|n| n > 0 && n.to_string() == *id)
                                })
                        }
                        None => self
                            .run_id
                            .as_ref()
                            .is_none_or(|id| self.check.is_some() && !id.trim().is_empty()),
                    }
            }
        }
    }

    fn normalize_head(&mut self) -> bool {
        if let Some(sha) = &mut self.head_sha {
            if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return false;
            }
            sha.make_ascii_lowercase();
        }
        true
    }

    pub fn normalize_owner(&mut self) -> bool {
        if !matches!(self.event, ExternalKind::Cq | ExternalKind::Review) {
            return self.normalize();
        }
        let Some(pull) = crate::PullRef::parse(&self.url) else {
            return false;
        };
        self.url = pull.url();
        if self.run_attempt.is_some() || self.check.is_some() {
            return false;
        }
        if self.event == ExternalKind::Review {
            return self.state == "approved" && self.run_id.is_none() && self.normalize_head();
        }
        pull.provider == crate::PullProvider::Codebase
            && self.state == "terminal"
            && self.head_sha.is_none()
            && self.run_id.as_ref().is_some_and(|id| {
                id.parse::<i64>()
                    .is_ok_and(|number| number > 0 && number.to_string() == *id)
            })
    }

    /// A mutable CI observation or approval can change after it was cached.
    pub fn requires_fresh_wait(&self) -> bool {
        self.event == ExternalKind::Review
            || self.event == ExternalKind::Ci && self.run_id.is_none()
    }

    pub fn matches(&self, fact: &ExternalFact) -> bool {
        self.url == fact.url
            && self.event == fact.event
            && self
                .head_sha
                .as_ref()
                .is_none_or(|sha| fact.head_sha.as_ref() == Some(sha))
            && self.run_attempt == fact.run_attempt
            && self.check == fact.check
            && self
                .run_id
                .as_ref()
                .is_none_or(|id| fact.run_id.as_ref() == Some(id))
            && (self.state == fact.state
                || self.state == "terminal" && fact.has_terminal_conclusion())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchMode {
    Optional,
    Required,
    Wait,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RequireExternal {
    pub operation_id: String,
    pub condition: ExternalCondition,
}
