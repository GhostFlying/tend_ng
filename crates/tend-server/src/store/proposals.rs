use super::{Store, attention};
use anyhow::Result;
use protocol::{
    ApprovalDecision, ApproveProposal, Artifact, AttentionRequest, IssueApprovalEvent,
    IssueProposal, ProposalRequest, ProposalStatus, ProposalVersion, WorkOperation,
};
use rusqlite::{Connection, OptionalExtension, params};

/// Initial asks always retain the ordinary wait if the candidate cannot be bound.
/// Revisions never create a new wait or replace a decision already made.
pub(super) fn register(
    db: &Connection,
    op: &WorkOperation,
    issue: &str,
    task: &str,
    source: i64,
    parent: Option<&str>,
    request: &AttentionRequest,
    proposal: &ProposalRequest,
) -> Result<()> {
    let valid = parent.is_none()
        && proposal.valid()
        && db.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM issue_reports r JOIN runner_operations o ON o.id = r.id
                JOIN task_runs run ON run.id = json_extract(o.operation, '$.run_id')
                JOIN report_artifacts link ON link.report_id = r.id
                JOIN artifacts file ON file.id = link.artifact_id
                WHERE r.id = ?1 AND r.issue_id = ?2 AND run.task_id = ?3 AND file.id = ?4
                  AND (file.published = 1 OR file.issue_id = ?2) AND (lower(file.name) GLOB '*.md' OR lower(file.name) GLOB '*.markdown')
                  AND NOT EXISTS (SELECT 1 FROM proposal_versions WHERE report_id = r.id)
            )",
            params![proposal.report_id, issue, task, proposal.artifact_id],
            |row| row.get::<_, bool>(0),
        )?;
    let (id, backfilled) = if let Some(id) = &proposal.replaces {
        let revisable = valid && db.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM attentions a JOIN issues i ON i.id = a.issue_id
                 WHERE a.id = ?1 AND a.issue_id = ?2 AND a.task_id = ?3 AND a.answer_input_id IS NULL
                 AND i.state = 'open'
                 AND (SELECT max(version) FROM proposal_versions WHERE attention_id = a.id) = ?4 - 1
                 AND NOT EXISTS (SELECT 1 FROM proposal_versions v
                     WHERE v.attention_id = a.id AND v.artifact_id = ?5)
             )",
            params![id, issue, task, proposal.version, proposal.artifact_id],
            |row| row.get::<_, bool>(0),
        )?;
        if !revisable {
            eprintln!(
                "Proposal revision {} did not match an open candidate",
                op.operation_id
            );
            return Ok(());
        }
        (
            id,
            super::reports::enqueue_for_router(db, source, &proposal.report_id)?,
        )
    } else {
        let fallback;
        let request = if valid {
            request
        } else {
            fallback = AttentionRequest {
                question: "Which report and version should we review before proceeding?".into(),
                context: format!(
                    "The proposed candidate could not be bound. The original request was: {}",
                    request.question
                ),
                ..request.clone()
            };
            &fallback
        };
        let backfilled =
            valid && super::reports::enqueue_for_router(db, source, &proposal.report_id)?;
        attention::register(db, &op.operation_id, issue, task, source, parent, request)?;
        if !valid {
            return Ok(());
        }
        (&op.operation_id, backfilled)
    };
    db.execute(
        "INSERT INTO proposal_versions
         (attention_id, version, operation_id, report_id, artifact_id, question, title, highlights, action)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![id, proposal.version, op.operation_id, proposal.report_id, proposal.artifact_id,
                request.question, proposal.title, serde_json::to_string(&proposal.highlights)?, proposal.action],
    )?;
    // A foreground turn can publish an Attention outside the input queue.
    // First publication needs the report even when it was queued earlier.
    if backfilled
        || db
            .prepare_cached(
                "SELECT 1 FROM attention_report_dependencies WHERE attention_id=?1
                 UNION ALL
                 SELECT 1 FROM router_inputs report JOIN attentions a ON a.id=?1
                 WHERE report.report_id=?2 AND a.question_seq IS NULL
                   AND NOT EXISTS (SELECT 1 FROM issue_report_publications p WHERE p.report_id=report.report_id)",
            )?
            .exists(params![id, proposal.report_id])?
    {
        attention::depend_on_report(db, id, &proposal.report_id)?;
    }
    publish_waiting_question(db, &proposal.report_id)
}

pub(super) fn publish_waiting_question_for_input(db: &Connection, input: i64) -> Result<()> {
    let report = db
        .prepare_cached(
            "SELECT v.report_id FROM router_inputs routed
             JOIN proposal_versions v ON v.attention_id=routed.attention_id
             WHERE routed.seq=? ORDER BY v.version DESC LIMIT 1",
        )?
        .query_row([input], |row| row.get::<_, String>(0))
        .optional()?;
    if let Some(report) = report {
        publish_waiting_question(db, &report)?;
    }
    Ok(())
}

// Proposal registration, report publication, and Router settlement can arrive
// in any order. Recover the question when all three facts are present.
pub(super) fn publish_waiting_question(db: &Connection, report: &str) -> Result<()> {
    let question = db
        .query_row(
            "SELECT a.id, routed.chat_id, source.id, v.question FROM proposal_versions v
             JOIN attentions a ON a.id=v.attention_id
             JOIN issues i ON i.id=a.issue_id
             JOIN router_inputs routed ON routed.attention_id=a.id
             JOIN chat_messages source ON source.seq=routed.message_seq
             WHERE v.report_id=? AND i.state='open' AND routed.outcome IS NOT NULL
               AND a.question_seq IS NULL AND a.answer_input_id IS NULL
               AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM proposal_versions latest
                               WHERE latest.attention_id=a.id AND latest.version>v.version)
               AND EXISTS (SELECT 1 FROM issue_report_publications p WHERE p.report_id=v.report_id)",
            [report],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    if let Some((id, chat, source, text)) = question {
        attention::insert_question(db, &id, &chat, &source, &text)?;
    }
    Ok(())
}

const DECISION_COLUMNS: &str = "d.input_id, d.version, d.decided_at,
    CASE WHEN json_extract(run.observation, '$.turn_id') IS NOT NULL THEN run.id END,
    json_extract(run.observation, '$.turn_id') IS NULL
      AND (run.id IS NOT NULL OR t.status IN ('completed','failed','cancelled'))";
const DECISION_RUN: &str =
    "LEFT JOIN issue_inputs input ON input.id = d.input_id AND input.task_id = a.task_id
    LEFT JOIN task_runs run ON run.id = input.run_id AND run.task_id = a.task_id";
fn read_decision(
    row: &rusqlite::Row<'_>,
    offset: usize,
) -> rusqlite::Result<Option<ApprovalDecision>> {
    let Some(id) = row.get(offset)? else {
        return Ok(None);
    };
    Ok(Some(ApprovalDecision {
        id,
        version: row.get(offset + 1)?,
        decided_at: row.get(offset + 2)?,
        continuation_run_id: row.get(offset + 3)?,
        continuation_blocked: row.get(offset + 4)?,
    }))
}

pub(super) fn status(db: &Connection, id: &str) -> Result<Option<ProposalStatus>> {
    use attention::LIVE_TARGET;
    Ok(db.query_row(
        &format!(
            "SELECT a.issue_id, v.version, v.question, v.action,
                ({LIVE_TARGET}) AND a.answer_input_id IS NULL AND file.available = 1, {DECISION_COLUMNS}
             FROM attentions a JOIN issues i ON i.id = a.issue_id JOIN tasks t ON t.id = a.task_id
             JOIN proposal_versions v ON v.attention_id = a.id JOIN artifacts file ON file.id = v.artifact_id
             LEFT JOIN proposal_decisions d ON d.attention_id = a.id
             {DECISION_RUN}
             WHERE a.id = ?1 ORDER BY v.version DESC LIMIT 1"
        ),
        [id],
        |row| {
            Ok(ProposalStatus {
                issue_id: row.get(0)?,
                version: row.get(1)?,
                question: row.get(2)?,
                action: row.get(3)?,
                can_approve: row.get(4)?,
                decision: read_decision(row, 5)?,
            })
        },
    ).optional()?)
}

pub(super) fn overview(db: &Connection, issue: &str) -> Result<Vec<IssueProposal>> {
    let mut facts = db.prepare(
        "SELECT a.id, q.id FROM attentions a LEFT JOIN chat_messages q ON q.seq = a.question_seq
         WHERE a.issue_id = ?1 AND EXISTS (SELECT 1 FROM proposal_versions WHERE attention_id = a.id)
         ORDER BY a.rowid DESC",
    )?;
    let mut versions = db.prepare(
        "SELECT v.version, v.report_id, v.title, v.highlights, v.updated_at, file.id, file.name, file.bytes, file.available,
            (SELECT p.message_id FROM issue_report_publications p JOIN chat_messages m ON m.id = p.message_id
             WHERE p.report_id = v.report_id ORDER BY m.seq DESC LIMIT 1)
         FROM proposal_versions v JOIN artifacts file ON file.id = v.artifact_id
         WHERE v.attention_id = ?1 ORDER BY v.version DESC",
    )?;
    let mut other_files = db.prepare(
        "SELECT a.id, a.name, a.bytes, a.available FROM report_artifacts link
         JOIN artifacts a ON a.id = link.artifact_id WHERE link.report_id = ?1 AND a.id != ?2 ORDER BY link.rowid",
    )?;
    let mut result = Vec::new();
    let mut rows = facts.query([issue])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let Some(status) = status(db, &id)? else {
            continue;
        };
        let mut history = Vec::new();
        let mut items = versions.query([&id])?;
        while let Some(item) = items.next()? {
            let report_id: String = item.get(1)?;
            let file_id: String = item.get(5)?;
            let other_artifacts = other_files
                .query_map(params![report_id, file_id], super::artifacts::artifact)?
                .collect::<rusqlite::Result<_>>()?;
            history.push(ProposalVersion {
                version: item.get(0)?,
                report_id,
                other_artifacts,
                message_id: item.get(9)?,
                title: item.get(2)?,
                highlights: serde_json::from_str(&item.get::<_, String>(3)?)?,
                updated_at: item.get(4)?,
                artifact: Artifact {
                    id: file_id,
                    name: item.get(6)?,
                    bytes: item.get(7)?,
                    available: item.get(8)?,
                },
            });
        }
        result.push(IssueProposal {
            attention_id: id,
            question_message_id: row.get(1)?,
            status,
            versions: history,
        });
    }
    Ok(result)
}

pub enum Approval {
    Recorded(ApprovalDecision),
    NotFound,
    Conflict,
    ArchivedChat,
}

impl Store {
    pub fn approve_proposal(
        &mut self,
        chat: &str,
        id: &str,
        request: &ApproveProposal,
    ) -> Result<Approval> {
        let (tx, timing) = super::timing::begin(&mut self.db, "proposal_approve")?;
        let result = record_approval(&tx, chat, id, request)?;
        if matches!(result, Approval::Recorded(_)) {
            super::board::refresh(&tx)?;
        }
        super::timing::commit(tx, timing)?;
        crate::feishu::wake_issue_groups();
        Ok(result)
    }
}

pub(super) fn record_approval(
    tx: &Connection,
    chat: &str,
    id: &str,
    request: &ApproveProposal,
) -> Result<Approval> {
    let version = request.version;
    let Some(attention) = attention::lookup(tx, chat, id)? else {
        return Ok(Approval::NotFound);
    };
    let Some(status) = attention.status.proposal else {
        return Ok(Approval::NotFound);
    };
    if status.version != version {
        return Ok(Approval::Conflict);
    }
    if let Some(decision) = status.decision {
        return Ok(Approval::Recorded(decision));
    }
    let source_archived = Store::chat_kind(tx, chat)? == Some(protocol::ChatKind::Archived);
    if !request.from_issue && source_archived {
        return Ok(Approval::ArchivedChat);
    }
    if !status.can_approve
        || request.from_issue
            && requires_chat(
                tx,
                &attention.issue_id,
                source_archived || super::direct_issues::is_origin(tx, chat)?,
            )?
    {
        return Ok(Approval::Conflict);
    }
    let input = protocol::new_id();
    // Legacy Runners receive an ordinary wake, with explicit version and
    // exact immutable report reference in the existing answer text.
    let (report_id, artifact_id): (String, String) = tx.query_row(
            "SELECT report_id, artifact_id FROM proposal_versions WHERE attention_id = ?1 AND version = ?2",
            params![id, version],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
    let answer = format!(
        "The user approved proposal v{version}: {}. Report ID: {report_id}. Markdown artifact ID: {artifact_id}.",
        status.action
    );
    attention::answer_task(
        tx,
        id,
        &attention.issue_id,
        &attention.task_id,
        &input,
        &answer,
        None,
    )?;
    tx.execute(
        "INSERT INTO proposal_decisions (attention_id, version, input_id, after_issue_seq)
             VALUES (?1, ?2, ?3, coalesce((SELECT max(seq) FROM issue_messages), 0))",
        params![id, version, input],
    )?;
    let decision = status_decision(tx, id)?;
    Ok(Approval::Recorded(decision))
}

fn status_decision(db: &Connection, id: &str) -> Result<ApprovalDecision> {
    status(db, id)?
        .and_then(|status| status.decision)
        .ok_or_else(|| anyhow::anyhow!("missing saved proposal decision"))
}

pub(super) fn requires_chat(db: &Connection, issue: &str, source_archived: bool) -> Result<bool> {
    // Only a writable original Chat can serve as the multi-decision chooser.
    // With an archived source, the Issue offers each exact proposal instead.
    if source_archived {
        return Ok(false);
    }
    Ok(db.query_row(
        "WITH RECURSIVE tree(id) AS (
             SELECT id FROM issues WHERE id = ?1
             UNION ALL SELECT i.id FROM issues i JOIN tree p ON i.parent_issue_id = p.id
         )
         SELECT count(*) > 1 FROM (
             SELECT a.id FROM tree JOIN attentions a ON a.issue_id = tree.id
             JOIN tasks t ON t.id = a.task_id JOIN issues i ON i.id = a.issue_id
             WHERE a.answer_input_id IS NULL AND i.state = 'open'
               AND t.status NOT IN ('completed','failed','cancelled')
             LIMIT 2
         )",
        [issue],
        |row| row.get(0),
    )?)
}

pub(super) fn issue_events(
    db: &Connection,
    issue: &str,
    after: i64,
    before: i64,
) -> Result<Vec<(i64, IssueApprovalEvent)>> {
    let mut statement = db.prepare(&format!(
        "WITH RECURSIVE tree(id) AS (
             SELECT id FROM issues WHERE id = ?1
             UNION ALL SELECT i.id FROM issues i JOIN tree p ON i.parent_issue_id = p.id
         )
         SELECT d.after_issue_seq, a.issue_id, v.title, {DECISION_COLUMNS}
         FROM tree JOIN attentions a ON a.issue_id = tree.id
         JOIN tasks t ON t.id = a.task_id
         JOIN proposal_decisions d ON d.attention_id = a.id
         JOIN proposal_versions v ON v.attention_id = a.id AND v.version = d.version
         {DECISION_RUN}
         WHERE d.after_issue_seq >= ?2 AND d.after_issue_seq < ?3
         ORDER BY d.after_issue_seq, d.rowid"
    ))?;
    Ok(statement
        .query_map(params![issue, after, before], |row| {
            Ok((
                row.get(0)?,
                IssueApprovalEvent {
                    decision: read_decision(row, 3)?.expect("joined decision"),
                    report_title: row.get(2)?,
                    issue_id: row.get(1)?,
                    before_message_id: None,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn issue_event_for_input(
    db: &Connection,
    input: &str,
) -> Result<Option<IssueApprovalEvent>> {
    Ok(db
        .query_row(
            &format!(
                "SELECT a.issue_id, v.title, {DECISION_COLUMNS}
         FROM proposal_decisions d JOIN attentions a ON a.id=d.attention_id
         JOIN tasks t ON t.id=a.task_id
         JOIN proposal_versions v ON v.attention_id=a.id AND v.version=d.version
         {DECISION_RUN} WHERE d.input_id=?1"
            ),
            [input],
            |r| {
                Ok(IssueApprovalEvent {
                    decision: read_decision(r, 2)?.expect("joined decision"),
                    issue_id: r.get(0)?,
                    report_title: r.get(1)?,
                    before_message_id: None,
                })
            },
        )
        .optional()?)
}
