use crate::{IssueInput, IssueInputCause, IssueMessage, IssueMessageKind};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OwnerMessageOrigin {
    IssueUser,
    ChatUser,
    FeishuOwner,
    FeishuParticipant,
    DiscussionMaterial,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct OwnerMessageSource {
    pub origin: OwnerMessageOrigin,
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    pub created_at: Option<i64>,
}

/// Read-side evidence attached to the existing Attention wake. It never
/// creates approval or moves the wake to a different Task.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct OwnerApprovalInput {
    pub version: u32,
    pub report_id: String,
    pub artifact_id: String,
    pub decided_at: i64,
}

impl OwnerMessageSource {
    pub fn same_message(&self, other: &Self) -> bool {
        self.origin == other.origin
            && self.conversation_id == other.conversation_id
            && self.message_id == other.message_id
            && (self.message_id.is_some() || self.operation_id == other.operation_id)
    }
}

impl IssueMessage {
    pub fn owner_instruction_source(&self) -> Option<OwnerMessageSource> {
        if let Some(source) = &self.owner_source {
            return matches!(
                source.origin,
                OwnerMessageOrigin::IssueUser
                    | OwnerMessageOrigin::ChatUser
                    | OwnerMessageOrigin::FeishuOwner
            )
            .then(|| source.clone());
        }
        // Older Runners and Servers did not project a source. Native Issue
        // posts already have a server-assigned kind and author; a relay or
        // group post, however, cannot prove its original actor this way.
        (self.kind == IssueMessageKind::User && self.author == "user").then(|| OwnerMessageSource {
            origin: OwnerMessageOrigin::IssueUser,
            conversation_id: self.issue_id.clone(),
            message_id: Some(self.id.clone()),
            operation_id: None,
            author: self.author.clone(),
            author_id: None,
            created_at: self.created_at,
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct OwnerMessageHistory {
    pub input_id: String,
    pub issue_message_id: String,
    pub source: OwnerMessageSource,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub external_feishu_group: bool,
    // Null represents an oversized original. Read it by the original ID.
    pub text: Option<String>,
}

impl IssueInput {
    pub fn has_external_feishu_source(&self) -> bool {
        match &self.cause {
            IssueInputCause::IssueMessage { message } => {
                message.feishu_review_source.is_some()
                    || message.external_feishu_group == Some(true)
            }
            IssueInputCause::CodebaseReviewComment {
                comment,
                review_message,
                ..
            } => comment.feishu_source.is_some() || review_message.is_some(),
            _ => false,
        }
    }
}

impl OwnerMessageHistory {
    pub fn from_input(input: &IssueInput) -> Option<Self> {
        let message = match &input.cause {
            IssueInputCause::IssueMessage { message } => message,
            IssueInputCause::CodebaseReviewComment {
                review_message: Some(message),
                ..
            } => message.as_ref(),
            _ => return None,
        };
        Some(Self {
            input_id: input.input_id.clone(),
            issue_message_id: message.id.clone(),
            source: message.owner_instruction_source()?,
            external_feishu_group: input.has_external_feishu_source(),
            text: Some(message.text.clone()),
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct OwnerHistorySnapshot {
    /// Latest Run of this assignment with a native turn confirmed by Server.
    pub frontier_run_id: Option<String>,
    pub messages: Vec<OwnerMessageHistory>,
    /// Pending inputs whose completion the deployment owner delegated from an external room.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub external_handoff_inputs: std::collections::BTreeSet<String>,
}

pub fn owner_history_path(runner_id: &str, assignment_id: &str) -> String {
    format!("/api/v1/runners/{runner_id}/owner-history/{assignment_id}")
}

const OWNER_HISTORY_COUNT: usize = 8;
const OWNER_HISTORY_BYTES: usize = 64 * 1024;

/// Select a bounded suffix from newest-first, returning original intake order.
/// Use source keys so a relay of the same original never appears twice.
pub fn owner_message_history<E: From<serde_json::Error>>(
    recent_first: impl IntoIterator<Item = Result<OwnerMessageHistory, E>>,
    exclude: &[OwnerMessageSource],
) -> Result<Vec<OwnerMessageHistory>, E> {
    let mut history = Vec::<OwnerMessageHistory>::new();
    let mut remaining = OWNER_HISTORY_BYTES - 2;
    for item in recent_first {
        let mut item = item?;
        if exclude
            .iter()
            .any(|source| source.same_message(&item.source))
            || history
                .iter()
                .any(|prior| prior.source.same_message(&item.source))
        {
            continue;
        }
        if item.text.is_none() && !history.is_empty() {
            break;
        }
        let mut bytes = serde_json::to_vec(&item)?.len() + 1;
        if bytes > remaining {
            if !history.is_empty() {
                break;
            }
            item.text = None;
            bytes = serde_json::to_vec(&item)?.len() + 1;
            if bytes > remaining {
                break;
            }
        }
        history.push(item);
        remaining -= bytes;
        if history.len() == OWNER_HISTORY_COUNT {
            break;
        }
    }
    history.reverse();
    Ok(history)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u32) -> OwnerMessageHistory {
        OwnerMessageHistory {
            input_id: format!("input-{id}"),
            issue_message_id: format!("local-{id}"),
            external_feishu_group: false,
            source: OwnerMessageSource {
                origin: OwnerMessageOrigin::ChatUser,
                conversation_id: "main".into(),
                message_id: Some(format!("original-{id}")),
                operation_id: None,
                author: "user".into(),
                author_id: None,
                // A provider clock never overrides durable intake order.
                created_at: Some(-i64::from(id)),
            },
            text: Some(format!("  原话 {id}\n")),
        }
    }

    #[test]
    fn selects_newest_in_intake_order_without_relay_duplicates() -> serde_json::Result<()> {
        let mut duplicate = item(11);
        duplicate.issue_message_id = "different-relay".into();
        let recent = [item(12), item(11), duplicate]
            .into_iter()
            .chain((0..11).rev().map(item));
        let history = owner_message_history(recent.map(Ok), &[item(12).source])?;
        assert_eq!(history, (4..=11).map(item).collect::<Vec<_>>());
        Ok(())
    }

    #[test]
    fn oversized_history_keeps_original_reference_and_bounds_encoding() -> serde_json::Result<()> {
        let mut latest = item(3);
        latest.text = Some("\\\"\n原".repeat(OWNER_HISTORY_BYTES / 4));
        let recent = [latest, item(2), item(1)];
        let history = owner_message_history(recent.into_iter().map(Ok), &[])?;
        assert_eq!(history[2].source, item(3).source);
        assert_eq!(history[2].text, None);
        assert_eq!(history[..2], [item(1), item(2)]);
        assert!(serde_json::to_vec(&history)?.len() <= OWNER_HISTORY_BYTES);
        Ok(())
    }
}
