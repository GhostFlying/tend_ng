use super::{Store, coordination};
use anyhow::Result;
use codex_app::ToolCall;
use protocol::{
    AnswerIssueAttention, Attention, AttentionRequest, AttentionState, AttentionStatus,
    AttentionWithdrawal, ClearedAttention, IssueAttentionReceipt, IssueInput, IssueInputCause,
    OwnerApprovalInput, OwnerMessageOrigin, OwnerMessageSource, WithdrawAttention, WorkOperation,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

// Only called during verified deployment-owner message intake. Keep the
// original message as evidence, not a synthetic Runner operation or answer.
pub(super) fn clear_ordinary_for_owner_message(
    db: &Connection,
    issue: &str,
    message: &str,
) -> Result<()> {
    db.execute(
        "UPDATE attentions AS a SET cleared_by_message_id = ?2, pending_parent_issue_id = NULL
         WHERE a.issue_id = ?1 AND a.question_seq IS NOT NULL AND a.answer_input_id IS NULL
           AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL
           AND NOT EXISTS (SELECT 1 FROM proposal_versions v WHERE v.attention_id = a.id)
           AND NOT EXISTS (SELECT 1 FROM investigation_conclusions c WHERE c.review_attention_id = a.id)
           AND NOT EXISTS (
               SELECT 1 FROM runner_operations op
               JOIN task_runs r ON r.id = op.operation->>'$.run_id'
               WHERE op.id = a.id AND r.observation->'phase'->>'state' = 'started'
           )",
        params![issue, message],
    )?;
    Ok(())
}

// Read before enqueue, including staged group delivery. Once enqueued the
// payload is replayed as saved. The order does not depend on UPDATE order.
pub(super) fn cleared_by_message(db: &Connection, message: &str) -> Result<Vec<ClearedAttention>> {
    Ok(db
        .prepare_cached(
            "SELECT id, request->>'$.question' FROM attentions
             WHERE cleared_by_message_id = ?1 ORDER BY rowid",
        )?
        .query_map([message], |row| {
            Ok(ClearedAttention {
                attention_id: row.get(0)?,
                question: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

// Applied after authenticating the originating Run and saving its immutable
// operation. A competing answer or stale target is a settled no-op, not a
// malformed operation that blocks every later record in the sync batch.
pub(super) fn withdraw(
    db: &Connection,
    issue: &str,
    operation: &WorkOperation,
    request: &WithdrawAttention,
) -> Result<()> {
    let changed = db.execute(
        "UPDATE attentions AS a SET withdrawal_operation_id = ?1, pending_parent_issue_id = NULL
          WHERE a.id = ?2 AND a.issue_id = ?3
            AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL
            AND NOT EXISTS (SELECT 1 FROM proposal_versions v WHERE v.attention_id = a.id)
            AND (?4 IS NULL OR EXISTS (SELECT 1 FROM issue_messages m
                  WHERE m.id = ?4 AND m.issue_id = a.issue_id AND m.kind IN ('user', 'relay')))",
        params![
            operation.operation_id,
            request.attention_id,
            issue,
            request.feedback_message_id
        ],
    )?;
    if changed != 0 {
        // A paginated work-history entry, not an Issue message input or an
        // ancestor wake. Its actor and Run are the actual assignment's.
        db.execute(
            "INSERT INTO issue_messages (id, issue_id, kind, author, text, reply_to, run_id)
             SELECT ?1, a.issue_id, 'agent', assigned.contract->>'$.placement.agent.id',
                    a.request->>'question', ?3, r.id
             FROM attentions a
             JOIN task_runs r ON r.id = ?2
             JOIN runner_assignments assigned ON assigned.id = r.assignment_id
             WHERE a.withdrawal_operation_id = ?1",
            params![
                operation.operation_id,
                operation.run_id,
                request.feedback_message_id
            ],
        )?;
    }
    Ok(())
}

pub(super) fn withdrawal_applied(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS (SELECT 1 FROM attentions WHERE withdrawal_operation_id = ?1)",
        [id],
        |row| row.get(0),
    )?)
}

// Record the same public withdrawal history as an Owner withdrawal. This
// operation belongs to Server and is attached to the original failed Run.
pub(super) fn withdraw_failed_runs(db: &Connection, issue: &str) -> Result<()> {
    withdraw_superseded(db, issue, None)
}

pub(super) fn withdraw_idle_wait(db: &Connection, issue: &str, task: &str) -> Result<()> {
    withdraw_superseded(db, issue, Some(task))
}

fn withdraw_superseded(db: &Connection, issue: &str, idle: Option<&str>) -> Result<()> {
    let mut query = db.prepare_cached(
        "SELECT a.id, r.id, r.assignment_id, assigned.runner_id, a.request->>'question'
         FROM attentions a JOIN runner_operations op ON op.id=a.id
         JOIN task_runs r ON r.id=op.operation->>'run_id' AND r.task_id=a.task_id
         JOIN runner_assignments assigned ON assigned.id=r.assignment_id
         WHERE a.issue_id=?1 AND ((?2 IS NULL AND op.operation->'action'->>'kind'='register_failed_run_attention') OR a.task_id=?2)
           AND NOT EXISTS(SELECT 1 FROM proposal_versions v WHERE v.attention_id=a.id)
           AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL",
    )?;
    let pending = query
        .query_map(params![issue, idle], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (attention, run, assignment, runner, question) in pending {
        let id = protocol::new_id();
        let operation = serde_json::json!({"operation_id": id, "run_id": run, "assignment_id": assignment,
            "action": {"kind":"withdraw_superseded_attention", "request":{"reason":"An explicit Issue action superseded this Task's question"}}});
        db.execute(
            "INSERT INTO runner_operations(id,runner_id,operation) VALUES(?1,?2,?3)",
            params![id, runner, operation.to_string()],
        )?;
        db.execute("INSERT INTO issue_messages(id,issue_id,kind,author,text,run_id) VALUES (?1,?2,'agent','Tend',?3,?4)", params![id,issue,question,run])?;
        db.execute("UPDATE attentions SET withdrawal_operation_id=?2,pending_parent_issue_id=NULL WHERE id=?1",params![attention,id])?;
    }
    Ok(())
}

pub(super) fn withdrawal_removes_last_wait(db: &Connection, task: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attentions WHERE task_id = ?1
             AND (withdrawal_operation_id IS NOT NULL OR cleared_by_message_id IS NOT NULL OR closed_by_user_id IS NOT NULL))
         AND NOT EXISTS (
             SELECT 1 FROM attentions a LEFT JOIN issue_inputs i ON i.id = a.answer_input_id
             WHERE a.task_id = ?1 AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL AND i.run_id IS NULL
         )",
        [task],
        |row| row.get(0),
    )?)
}

// Decode the same immutable record for both Chat and Issue history.
pub(super) const WITHDRAWAL_JSON: &str = "CASE WHEN wo.id IS NOT NULL THEN json_object(
        'attention_id', a.id, 'operation_id', wo.id, 'agent_id', wm.author,
        'recorded_at', wm.created_at, 'reason', wo.operation->>'$.action.request.reason',
        'feedback_message_id', wm.reply_to)
     WHEN cm.id IS NOT NULL THEN json_object(
        'attention_id', a.id, 'operation_id', cm.id, 'agent_id', cm.author,
        'recorded_at', cm.created_at, 'reason', '部署者发送新留言后自动解除挂起',
        'feedback_message_id', cm.id)
     WHEN uc.id IS NOT NULL THEN json_object(
        'attention_id', a.id, 'operation_id', uc.id, 'agent_id', '你',
        'recorded_at', uc.recorded_ms / 1000, 'reason', '你已结束评阅并结案') END";
pub(super) const WITHDRAWAL_JOINS: &str =
    "LEFT JOIN runner_operations wo ON wo.id = a.withdrawal_operation_id
     LEFT JOIN issue_messages wm ON wm.id = wo.id
     LEFT JOIN issue_messages cm ON cm.id = a.cleared_by_message_id
     LEFT JOIN issue_user_closures uc ON uc.id = a.closed_by_user_id";

pub(super) fn read_withdrawal(
    row: &rusqlite::Row<'_>,
    column: usize,
) -> rusqlite::Result<Option<AttentionWithdrawal>> {
    row.get::<_, Option<String>>(column)?
        .map(|raw| {
            serde_json::from_str(&raw).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    column,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
        })
        .transpose()
}

// The exact linked report has reached the Chat. Questions with no dependency
// retain their existing behavior. Publication, not an upload receipt, is the gate.
pub(super) const REPORT_DELIVERED: &str = "NOT EXISTS (
    SELECT 1 FROM attention_report_dependencies dep WHERE dep.attention_id = a.id
    AND NOT EXISTS (
        SELECT 1 FROM issue_report_publications pub WHERE pub.report_id = dep.report_id
    )
)";

pub(super) fn depend_on_report(db: &Connection, id: &str, report: &str) -> Result<()> {
    db.execute(
        "INSERT INTO attention_report_dependencies (attention_id, report_id) VALUES (?1, ?2)
         ON CONFLICT(attention_id) DO UPDATE SET report_id=excluded.report_id",
        params![id, report],
    )?;
    // The report and Attention can land in two sync batches.
    // A report already settled without a reply now has a dependent.
    if let Some(input) = db
        .query_row(
            "SELECT seq FROM router_inputs WHERE report_id=? AND outcome IS NOT NULL",
            [report],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
    {
        super::reports::publish_fallback(db, input)?;
    }
    Ok(())
}

// The same assigned-task checks apply to approvals and ordinary replies.
macro_rules! assigned_target {
    () => {
        " AND (t.status IN ('accepted','waiting','running') OR (
              t.status='failed' AND t.id=(SELECT latest.id FROM admitted_tasks latest
                 WHERE latest.issue_id=i.id ORDER BY latest.rowid DESC LIMIT 1)
              AND NOT EXISTS(SELECT 1 FROM issue_parks p WHERE p.issue_id=i.id)
              AND NOT EXISTS(SELECT 1 FROM proposal_versions v WHERE v.attention_id=a.id)))
          AND t.current_assignment IS NOT NULL AND a.question_seq IS NOT NULL
          AND NOT EXISTS (SELECT 1 FROM task_controls c WHERE c.assignment_id = t.current_assignment
                          AND c.state = 'pending' AND json_extract(c.action, '$.kind') = 'stop')"
    };
}

pub(super) const LIVE_TARGET: &str = concat!("i.state = 'open'", assigned_target!());

// A manual close withdraws exactly its review. Keep other ordinary replies
// available for that closed epoch. An earlier manual close must not affect
// a later Owner close or cancellation.
pub(super) const ISSUE_REPLY_TARGET: &str = concat!(
    "(i.state='open' OR (i.state='closed' AND EXISTS (
        SELECT 1 FROM issue_user_closures c WHERE c.issue_id=i.id AND c.transition_seq=(
            SELECT max(s.seq) FROM issue_activity s
            WHERE s.issue_id=i.id AND s.task_id IS NULL AND s.current IN ('open','closed','cancelled')
        )
    )))",
    assigned_target!()
);

pub(super) const ORDINARY_ROUTED: &str =
    "NOT EXISTS (SELECT 1 FROM proposal_versions v WHERE v.attention_id = a.id)
     AND EXISTS (SELECT 1 FROM router_inputs route WHERE route.attention_id = a.id)";

pub fn register(
    db: &Connection,
    id: &str,
    issue: &str,
    task: &str,
    source: i64,
    parent: Option<&str>,
    request: &AttentionRequest,
) -> Result<()> {
    // Destination is frozen independently before registration. Older parents
    // expect the original Attention request shape in their durable input.
    let mut request = request.clone();
    request.reply_to = None;
    let inserted = db.execute(
        "INSERT INTO attentions (id, issue_id, task_id, source_seq, request, pending_parent_issue_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO NOTHING",
        params![id, issue, task, source, serde_json::to_string(&request)?, parent],
    )?;
    if inserted != 0 {
        notify_upstream(db, id, id, issue, task, parent, request)?;
    }
    Ok(())
}

fn notify_upstream(
    db: &Connection,
    input: &str,
    id: &str,
    issue: &str,
    task: &str,
    parent: Option<&str>,
    request: AttentionRequest,
) -> Result<()> {
    let Some(parent) = parent else {
        return enqueue_router(db, id);
    };
    if let Some(target) = coordination::target_task(db, parent)? {
        coordination::enqueue(
            db,
            &target,
            IssueInput {
                input_id: input.to_owned(),
                child_issue_id: issue.to_owned(),
                child_task_id: task.to_owned(),
                summary: request.question.clone(),
                cause: IssueInputCause::AttentionRequested {
                    attention_id: id.to_owned(),
                    request,
                },
            },
        )?;
    }
    Ok(())
}

fn enqueue_router(db: &Connection, id: &str) -> Result<()> {
    db.execute(
        "INSERT INTO router_inputs (chat_id, message_seq, attention_id)
         SELECT m.chat_id, a.source_seq, a.id FROM attentions a
         JOIN chat_messages m ON m.seq = a.source_seq
         WHERE a.id = ?1 AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL ON CONFLICT(attention_id) DO NOTHING",
        [id],
    )?;
    Ok(())
}

pub fn apply_parent(
    db: &Connection,
    actor: &str,
    actor_task: &str,
    id: &str,
    operation: &str,
    answer: Option<&str>,
) -> Result<()> {
    let child = db
        .query_row(
            "SELECT a.issue_id, a.task_id, a.request, i.parent_issue_id FROM attentions a JOIN issues i ON i.id = a.pending_parent_issue_id
         WHERE a.id = ?1 AND i.id = ?2 AND a.answer_input_id IS NULL
           AND a.question_seq IS NULL AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL
           AND NOT EXISTS (SELECT 1 FROM proposal_versions WHERE attention_id = a.id)",
            params![id, actor],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, Option<String>>(3)?)),
        )
        .optional()?;
    if let Some((issue, task, request, next_parent)) = child {
        if let Some(answer) = answer {
            answer_task(db, id, &issue, &task, operation, answer, None)?;
        } else {
            db.execute(
                "UPDATE attentions SET pending_parent_issue_id=?2 WHERE id=?1",
                params![id, next_parent],
            )?;
            notify_upstream(
                db,
                operation,
                id,
                actor,
                actor_task,
                next_parent.as_deref(),
                serde_json::from_str(&request)?,
            )?;
        }
    }
    Ok(())
}

pub(super) struct AnswerOrigin {
    pub issue_message: Option<String>,
    pub chat_message: Option<String>,
    pub feishu_message: Option<String>,
}

// Use the answer's persisted origin. Web/CLI Issue answers can lack a
// separate Issue message; the saved conclusion anchors the reply there.

pub(super) fn answer_origin(
    db: &Connection,
    issue: &str,
    input: &str,
) -> Result<Option<AnswerOrigin>> {
    Ok(db.query_row("SELECT coalesce(r.feishu_local_id,c.message_id),source.id,r.feishu_local_id
        FROM issue_inputs i JOIN attentions a ON a.id=i.payload->>'attention_id' AND a.answer_input_id=i.id
        LEFT JOIN issue_attention_replies r ON r.input_id=i.id
        LEFT JOIN investigation_conclusions c ON c.review_attention_id=a.id
        LEFT JOIN chat_messages source ON source.seq=a.answer_seq
        WHERE i.id=? AND a.issue_id=? AND i.payload->>'kind'='attention_answered'",
        params![input,issue], |r| Ok(AnswerOrigin {issue_message:r.get(0)?,chat_message:r.get(1)?,feishu_message:r.get(2)?})).optional()?)
}

pub(super) fn answer_task(
    db: &Connection,
    id: &str,
    issue: &str,
    task: &str,
    input_id: &str,
    answer: &str,
    source: Option<&UserInput>,
) -> Result<()> {
    let successor;
    let task = if db
        .prepare_cached("SELECT 1 FROM tasks WHERE id=? AND status='failed'")?
        .exists([task])?
        && coordination::latest_task(db, issue)?.as_deref() == Some(task)
    {
        successor = coordination::target_answer_task(db, issue)?;
        successor.as_deref().unwrap_or(task)
    } else {
        task
    };
    coordination::enqueue(
        db,
        task,
        IssueInput {
            input_id: input_id.to_owned(),
            child_issue_id: issue.to_owned(),
            child_task_id: task.to_owned(),
            summary: answer.to_owned(),
            cause: IssueInputCause::AttentionAnswered {
                attention_id: id.to_owned(),
                answer: answer.to_owned(),
                user_message_id: source.map(|message| message.id.clone()),
                user_text: source.map(|message| message.text.clone()),
                user_source: None,
                approval: None,
            },
        },
    )?;
    db.execute(
        "UPDATE attentions SET pending_parent_issue_id=NULL, answer_input_id = ?2, answer_seq = ?3, answer = ?4 WHERE id = ?1",
        params![id, input_id, source.map(|message| message.seq), answer],
    )?;
    Ok(())
}

pub(super) fn project_owner_answer(db: &Connection, input: &mut IssueInput) -> Result<()> {
    let IssueInputCause::AttentionAnswered {
        user_source,
        user_message_id,
        user_text,
        approval,
        ..
    } = &mut input.cause
    else {
        return Ok(());
    };
    *user_source = db
        .prepare_cached(
            "SELECT m.id, m.chat_id, m.created_at,
                    EXISTS(SELECT 1 FROM legacy_chat_handoffs h WHERE h.message_id = m.id)
               FROM attentions a JOIN chat_messages m ON m.seq = a.answer_seq
              WHERE a.answer_input_id = ?1",
        )?
        .query_row([&input.input_id], |row| {
            let material: bool = row.get(3)?;
            Ok(OwnerMessageSource {
                origin: if material {
                    OwnerMessageOrigin::DiscussionMaterial
                } else {
                    OwnerMessageOrigin::ChatUser
                },
                conversation_id: row.get(1)?,
                message_id: Some(row.get(0)?),
                operation_id: None,
                author: if material {
                    "discussion handoff".into()
                } else {
                    "user".into()
                },
                author_id: None,
                created_at: row.get(2)?,
            })
        })
        .optional()?;
    if user_source.is_none()
        && let Some((local, text)) = db
            .query_row(
                "SELECT f.local_id,m.text FROM telegram_issue_reactions x
             JOIN telegram_issue_inbox f ON f.issue=x.issue AND f.provider_id=x.message AND f.owner
             JOIN issue_attention_replies r ON r.input_id=x.input_id AND r.operation_id=f.local_id
             JOIN issue_messages m ON m.id=f.local_id AND m.issue_id=r.scope_issue_id
             JOIN attentions a ON a.answer_input_id=r.input_id AND a.answer=m.text
             WHERE x.input_id=?",
                [&input.input_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
    {
        let mut message = super::issue_chat::message(db, &local)?;
        *user_source = super::telegram_topics::message_source(db, &mut message)?;
        *user_message_id = Some(local);
        *user_text = Some(text);
    }
    if user_source.is_none() {
        // Legacy Feishu answers shared the local message ID as operation ID.
        // Require the original owner's message, exact quote and scope, not a
        // display author or a coincidentally matching string.
        *user_source = db.prepare_cached(
            "SELECT r.operation_id, r.scope_issue_id, r.received_at, f.chat, f.provider_id,
                    f.author_id, m.author, m.created_at
             FROM issue_attention_replies r JOIN attentions a ON a.answer_input_id = r.input_id
             LEFT JOIN issue_group_inbox f ON f.is_owner AND f.local_id = coalesce(r.feishu_local_id, r.operation_id)
                 AND (r.feishu_local_id IS NOT NULL OR (r.received_at IS NULL AND EXISTS (
                    SELECT 1 FROM issue_group_outbox o JOIN issue_group_bindings b ON b.id=o.binding
                     WHERE o.provider_id=f.parent_id AND b.chat_id=f.chat AND o.kind='attention'
                       AND o.source=r.attention_id AND o.proposal_version IS NULL)))
             LEFT JOIN issue_messages m ON m.id=f.local_id AND m.issue_id=r.scope_issue_id AND m.text=a.answer
             WHERE r.input_id=?1",
        )?.query_row([&input.input_id], |row| {
            let operation_id = Some(row.get(0)?);
            Ok(if let Some(author) = row.get(6)? {
                OwnerMessageSource {
                    origin: OwnerMessageOrigin::FeishuOwner,
                    conversation_id: row.get(3)?,
                    message_id: Some(row.get(4)?),
                    operation_id, author,
                    author_id: Some(row.get(5)?),
                    created_at: row.get(7)?,
                }
            } else {
                OwnerMessageSource {
                    origin: OwnerMessageOrigin::IssueUser,
                    conversation_id: row.get(1)?,
                    message_id: None,
                    operation_id,
                    author: "user".into(),
                    author_id: None,
                    created_at: row.get(2)?,
                }
            })
        }).optional()?;
    }
    *approval = db
        .prepare_cached(
            "SELECT d.version, v.report_id, v.artifact_id, d.decided_at FROM proposal_decisions d
         JOIN proposal_versions v USING (attention_id, version) WHERE d.input_id = ?1",
        )?
        .query_row([&input.input_id], |row| {
            Ok(OwnerApprovalInput {
                version: row.get(0)?,
                report_id: row.get(1)?,
                artifact_id: row.get(2)?,
                decided_at: row.get(3)?,
            })
        })
        .optional()?;
    Ok(())
}

fn view_query() -> String {
    format!(
        "SELECT a.id, a.issue_id, a.task_id, a.request, origin.id, q.id, answer.id, a.answer,
   CASE WHEN a.withdrawal_operation_id IS NOT NULL OR a.cleared_by_message_id IS NOT NULL OR a.closed_by_user_id IS NOT NULL THEN 4
        WHEN json_extract(r.observation, '$.turn_id') IS NOT NULL THEN 3
        WHEN a.answer_input_id IS NOT NULL THEN 2 WHEN a.question_seq IS NOT NULL THEN 1 ELSE 0 END,
   CASE WHEN direct.input_id IS NOT NULL THEN a.answer END, {WITHDRAWAL_JSON}
   FROM attentions a JOIN chat_messages origin ON origin.seq = a.source_seq
   JOIN router_inputs route ON route.attention_id = a.id
   LEFT JOIN chat_messages q ON q.seq = a.question_seq
   LEFT JOIN chat_messages answer ON answer.seq = a.answer_seq
   LEFT JOIN issue_inputs i ON i.id = a.answer_input_id LEFT JOIN task_runs r ON r.id = i.run_id
   LEFT JOIN issue_attention_replies direct ON direct.input_id = a.answer_input_id
   {WITHDRAWAL_JOINS}"
    )
}

fn state(code: i64) -> AttentionState {
    match code {
        4 => AttentionState::Withdrawn,
        3 => AttentionState::Delivered,
        2 => AttentionState::Answered,
        1 => AttentionState::AwaitingUser,
        _ => AttentionState::Pending,
    }
}

fn view(row: &rusqlite::Row<'_>) -> rusqlite::Result<Attention> {
    let encoded: String = row.get(3)?;
    Ok(Attention {
        status: AttentionStatus {
            id: row.get(0)?,
            state: state(row.get(8)?),
            proposal: None,
            issue_reply: row.get(9)?,
            withdrawal: read_withdrawal(row, 10)?,
        },
        issue_id: row.get(1)?,
        task_id: row.get(2)?,
        request: serde_json::from_str(&encoded).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?,
        source_message_id: row.get(4)?,
        question_message_id: row.get(5)?,
        user_message_id: row.get(6)?,
        answer: row.get(7)?,
    })
}

pub(super) fn lookup(db: &Connection, chat: &str, id: &str) -> Result<Option<Attention>> {
    let mut fact = db
        .query_row(
            &format!("{} WHERE origin.chat_id = ?1 AND a.id = ?2", view_query()),
            params![chat, id],
            view,
        )
        .optional()?;
    if let Some(fact) = &mut fact {
        fact.status.proposal = super::proposals::status(db, id)?;
    }
    Ok(fact)
}

#[derive(Debug)]
pub(super) struct UserInput {
    id: String,
    seq: i64,
    reply_to: Option<String>,
    text: String,
}

struct RouterInput {
    chat: String,
    user: Option<UserInput>,
}

fn router_input(db: &Connection, attempt: &str, call: &ToolCall) -> Result<Option<RouterInput>> {
    Ok(db
        .query_row(
            "SELECT i.chat_id, m.id, m.seq, m.reply_to,
                i.is_request
                    AND NOT EXISTS(SELECT 1 FROM legacy_chat_handoffs h
                        WHERE h.generated AND h.message_id=m.id), m.text
         FROM router_attempts r JOIN router_inputs i ON i.seq = r.seq
         JOIN chat_messages m ON m.seq = i.message_seq
         WHERE r.id = ?1 AND r.thread_id = ?2 AND r.turn_id = ?3 AND i.outcome IS NULL",
            params![attempt, call.thread_id, call.turn_id],
            |row| {
                let user = if row.get::<_, bool>(4)? {
                    Some(UserInput {
                        id: row.get(1)?,
                        seq: row.get(2)?,
                        reply_to: row.get(3)?,
                        text: row.get(5)?,
                    })
                } else {
                    None
                };
                Ok(RouterInput {
                    chat: row.get(0)?,
                    user,
                })
            },
        )
        .optional()?)
}

pub(super) fn insert_question(
    db: &Connection,
    id: &str,
    chat: &str,
    source: &str,
    text: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO chat_messages(id, chat_id, text, reply_to) VALUES (?1, ?2, ?3, coalesce((
            SELECT c.message_id FROM attention_report_dependencies d JOIN investigation_conclusions c ON c.message_id=d.report_id
            WHERE d.attention_id=?5),?4))",
        params![protocol::new_id(), chat, text, source, id],
    )?;
    db.execute(
        "UPDATE attentions SET question_seq = ?2 WHERE id = ?1",
        params![id, db.last_insert_rowid()],
    )?;
    Ok(())
}

pub(super) fn publish_failed_question_for_input(db: &Connection, seq: i64) -> Result<()> {
    publish_failed_questions(db, "i.seq=?1", seq)
}

pub(super) fn publish_failed_questions_for_report(db: &Connection, report: &str) -> Result<()> {
    publish_failed_questions(
        db,
        "a.id IN (SELECT attention_id FROM attention_report_dependencies WHERE report_id=?1)",
        report,
    )
}

// Shared by settlement and report publication so either arrival order can
// complete the same Attention without re-running the Router or losing its error.
fn publish_failed_questions(db: &Connection, scope: &str, key: impl rusqlite::ToSql) -> Result<()> {
    let pending = db
        .prepare_cached(&format!(
            "SELECT a.id, source.chat_id, source.id, a.request->>'question'
             FROM router_inputs i JOIN attentions a ON a.id=i.attention_id AND a.source_seq=i.message_seq
             JOIN chat_messages source ON source.seq=a.source_seq AND source.chat_id=i.chat_id
             WHERE {scope} AND i.outcome='failed'
               AND a.question_seq IS NULL AND a.answer_input_id IS NULL
               AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM proposal_versions v WHERE v.attention_id=a.id)
               AND ({REPORT_DELIVERED}) ORDER BY i.seq"
        ))?
        .query_map([key], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, chat, source, question) in pending {
        insert_question(db, &id, &chat, &source, &question)?;
    }
    Ok(())
}

pub(super) fn publish_board_review_fallback(
    tx: &rusqlite::Transaction<'_>,
    seq: i64,
) -> Result<()> {
    // A settled background turn can lack a tool publication. Publish the Owner's
    // original ordinary question only after its exact report reached this topic.
    let pending = tx.query_row(
        "SELECT a.id, source.chat_id, source.id, a.request->>'question'
         FROM router_inputs i JOIN attentions a ON a.id=i.attention_id AND a.source_seq=i.message_seq
         JOIN chat_messages source ON source.seq=a.source_seq AND source.chat_id=i.chat_id
         JOIN feishu_todo_deliveries d ON d.message_id=source.id AND d.mode='work'
         JOIN attention_report_dependencies dep ON dep.attention_id=a.id
         JOIN issue_reports r ON r.id=dep.report_id AND r.issue_id=a.issue_id
         JOIN issue_report_publications p ON p.report_id=r.id
         JOIN chat_messages reply ON reply.id=p.message_id AND reply.chat_id=source.chat_id
           AND (reply.reply_to=source.id OR EXISTS(SELECT 1 FROM investigation_conclusions c
                WHERE c.message_id=p.message_id AND c.corrects=reply.reply_to))
         WHERE i.seq=?1 AND a.question_seq IS NULL AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL
           AND NOT EXISTS (SELECT 1 FROM proposal_versions v WHERE v.attention_id=a.id)",
        [seq],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        },
    ).optional()?;
    if let Some((id, chat, source, question)) = pending {
        insert_question(tx, &id, &chat, &source, &question)?;
        super::board::refresh(tx)?;
    }
    Ok(())
}

impl Store {
    pub fn attention(&self, chat: &str, id: &str) -> Result<Option<Attention>> {
        lookup(&self.db, chat, id)
    }

    pub fn attentions(&self, chat: &str, open_only: bool) -> Result<Vec<Attention>> {
        let mut statement = self.db.prepare(&format!(
            "{} WHERE origin.chat_id = ?1 AND (NOT ?2 OR (a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL))
                     ORDER BY a.rowid DESC LIMIT 50", view_query()
        ))?;
        let mut rows = statement
            .query_map(params![chat, open_only], view)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for fact in &mut rows {
            fact.status.proposal = super::proposals::status(&self.db, &fact.status.id)?;
        }
        Ok(rows)
    }

    pub fn router_attentions(&self, attempt: &str, call: &ToolCall) -> Result<Vec<Attention>> {
        match router_input(&self.db, attempt, call)? {
            Some(input) => self.attentions(&input.chat, true),
            None => Ok(Vec::new()),
        }
    }

    pub fn answer_issue_attention(
        &mut self,
        scope: &str,
        id: &str,
        request: &AnswerIssueAttention,
    ) -> Result<IssueReply> {
        let (tx, timing) = super::timing::begin(&mut self.db, "issue_attention_answer")?;
        let reply = record_issue_answer(&tx, scope, id, request, None)?;
        if matches!(reply, IssueReply::Recorded(_)) {
            super::board::refresh(&tx)?;
        }
        super::timing::commit(tx, timing)?;
        crate::feishu::wake_issue_groups();
        Ok(reply)
    }

    pub fn publish_attention(
        &mut self,
        attempt: &str,
        call: &ToolCall,
        id: &str,
        text: &str,
    ) -> Result<Option<Attention>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(input) = router_input(&tx, attempt, call)? else {
            return Ok(None);
        };
        let Some(existing) = lookup(&tx, &input.chat, id)? else {
            return Ok(None);
        };
        if existing.status.state == AttentionState::Withdrawn {
            return Ok(None);
        }
        if existing.question_message_id.is_some() {
            return Ok(Some(existing));
        }
        if existing.status.state != AttentionState::Pending
            || !tx.query_row(
                &format!("SELECT ({REPORT_DELIVERED}) FROM attentions a WHERE a.id = ?1"),
                [id],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(None);
        }
        let text = existing
            .status
            .proposal
            .as_ref()
            .map_or(text, |proposal| proposal.question.as_str());
        insert_question(&tx, id, &input.chat, &existing.source_message_id, text)?;
        let result = lookup(&tx, &input.chat, id)?;
        super::board::commit(tx)?;
        Ok(result)
    }

    pub fn answer_attention(
        &mut self,
        attempt: &str,
        call: &ToolCall,
        id: &str,
        answer: &str,
    ) -> Result<Option<Attention>> {
        let (tx, timing) = super::timing::begin(&mut self.db, "attention_answer")?;
        let Some(input) = router_input(&tx, attempt, call)? else {
            return Ok(None);
        };
        let Some(user) = input.user else {
            return Ok(None);
        };
        let Some(existing) = lookup(&tx, &input.chat, id)? else {
            return Ok(None);
        };
        if existing.user_message_id.as_deref() == Some(&user.id) {
            return Ok(Some(existing));
        }
        let (posted, can_receive): (Option<i64>, bool) = tx.query_row(
            &format!(
                "SELECT a.question_seq, (t.status!='failed' OR ({LIVE_TARGET}))
                      FROM attentions a JOIN tasks t ON t.id=a.task_id
                      JOIN issues i ON i.id=a.issue_id WHERE a.id = ?1"
            ),
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if existing.status.proposal.is_some()
            || existing.status.state != AttentionState::AwaitingUser
            || !can_receive
            || posted.is_none_or(|seq| seq >= user.seq)
            || user
                .reply_to
                .as_ref()
                .is_some_and(|message| Some(message) != existing.question_message_id.as_ref())
        {
            return Ok(None);
        }
        answer_task(
            &tx,
            id,
            &existing.issue_id,
            &existing.task_id,
            &protocol::new_id(),
            answer,
            Some(&user),
        )?;
        let result = lookup(&tx, &input.chat, id)?;
        super::board::refresh(&tx)?;
        super::timing::commit(tx, timing)?;
        crate::feishu::wake_issue_groups();
        Ok(result)
    }
}

pub enum IssueReply {
    Recorded(IssueAttentionReceipt),
    NotFound,
    Conflict(&'static str),
}

pub(super) fn on_page(
    db: &Connection,
    chat: &str,
    oldest: i64,
    before: i64,
) -> Result<std::collections::HashMap<i64, AttentionStatus>> {
    let mut query = db.prepare(&format!(
        "SELECT a.question_seq, a.id,
            CASE WHEN a.withdrawal_operation_id IS NOT NULL OR a.cleared_by_message_id IS NOT NULL OR a.closed_by_user_id IS NOT NULL THEN 4
            WHEN json_extract(r.observation, '$.turn_id') IS NOT NULL THEN 3
            WHEN a.answer_input_id IS NOT NULL THEN 2 ELSE 1 END,
            CASE WHEN direct.input_id IS NOT NULL THEN a.answer END, {WITHDRAWAL_JSON}
         FROM chat_messages q JOIN attentions a ON a.question_seq = q.seq
         LEFT JOIN issue_inputs i ON i.id = a.answer_input_id LEFT JOIN task_runs r ON r.id = i.run_id
         LEFT JOIN issue_attention_replies direct ON direct.input_id = a.answer_input_id
         {WITHDRAWAL_JOINS}
         WHERE q.chat_id = ?1 AND q.seq >= ?2 AND q.seq < ?3"
    ))?;
    let mut statuses = query
        .query_map(params![chat, oldest, before], |row| {
            Ok((
                row.get(0)?,
                AttentionStatus {
                    id: row.get(1)?,
                    state: state(row.get(2)?),
                    proposal: None,
                    issue_reply: row.get(3)?,
                    withdrawal: read_withdrawal(row, 4)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?;
    for status in statuses.values_mut() {
        status.proposal = super::proposals::status(db, &status.id)?;
    }
    Ok(statuses)
}

pub(super) fn quoted(db: &Connection, chat: &str, message: &str) -> Result<Option<Attention>> {
    let mut fact = db
        .query_row(
            &format!("{} WHERE origin.chat_id = ?1 AND q.id = ?2", view_query()),
            params![chat, message],
            view,
        )
        .optional()?;
    if let Some(fact) = &mut fact {
        fact.status.proposal = super::proposals::status(db, &fact.status.id)?;
    }
    Ok(fact)
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{RunObservation, RunOutcome, RunPhase};
    use std::path::Path;

    #[test]
    fn failed_original_run_cannot_spawn_a_successor_for_an_issue_reply() -> Result<()> {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        let tx = store.db.transaction()?;
        tx.execute_batch(
            r#"INSERT INTO chat_messages (seq, id, chat_id, text) VALUES
                (1, 'source', 'main', 'Synthetic request'), (2, 'question', 'main', 'Continue?');
             INSERT INTO issues (id, source_seq, title, objective) VALUES
                ('owner', 1, 'Owner', ''), ('unrelated', 1, 'Other Issue', '');
             INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities)
                VALUES ('original', 'owner', 'fixture', 'accepted', '[]', '[]');
             INSERT INTO runners (id, host_id, profile, last_seen) VALUES ('runner', 'fixture', '{}', 0);
             INSERT INTO runner_assignments (id, task_id, runner_id, contract, state, expires_at)
                VALUES ('assignment', 'original', 'runner',
                  '{"placement":{"assignment_id":"assignment","runner_id":"runner","host_id":"fixture",
                    "agent":{"id":"agent","category":"fixture","revision":"1"}},"task_id":"original",
                    "issue_id":"owner","source_message_id":"source","chat_id":"main",
                    "work":{"title":"Fixture","objective":"Test only"}}', 'accepted', 0);
             UPDATE tasks SET current_assignment = 'assignment' WHERE id = 'original';
             INSERT INTO runner_operations (id, runner_id, operation) VALUES ('attention', 'runner', '{}');"#,
        )?;
        register(
            &tx,
            "attention",
            "owner",
            "original",
            1,
            None,
            &AttentionRequest {
                reply_to: None,
                question: "Continue?".into(),
                context: String::new(),
                options: vec![],
                priority: None,
                due_at: None,
            },
        )?;
        tx.execute("UPDATE attentions SET question_seq = 2", [])?;
        let mut run = RunObservation {
            resolved_effort: None,
            startup_retry: None,
            event_id: "started".into(),
            assignment_id: "assignment".into(),
            task_id: "original".into(),
            run_id: "run".into(),
            thread_id: Some("thread".into()),
            turn_id: Some("turn".into()),
            input_ids: vec![],
            branches: vec![],
            started_at: None,
            started_ms: None,
            stopped_ms: None,
            final_reply: None,
            stopped_execution: None,
            phase: RunPhase::Started,
        };
        assert!(super::super::run::apply(&tx, "runner", &run)?);
        super::super::board::commit(tx)?;
        // A regular delivery row with no reply_to is normally a candidate
        // user decision. Its persisted quick-handoff origin must override that.
        let operation_id = "legacy-generated";
        let receipt = store.accept(
            "main",
            &protocol::SendMessage {
                operation_id: operation_id.into(),
                text: "The draft said to continue.".into(),
                reply_to: None,
                attachment_ids: vec![],
            },
        )?;
        let crate::store::Accepted::Received(receipt) = receipt else {
            panic!("fixture")
        };
        store.db.execute(
            "INSERT INTO legacy_chat_handoffs VALUES(?,1)",
            [&receipt.message_id],
        )?;
        store.db.execute(
            "INSERT INTO router_attempts (seq,number,id,thread_id,turn_id)
             SELECT i.seq,1,'quick-attempt','router-thread','router-turn' FROM router_inputs i
               JOIN chat_messages m ON m.seq=i.message_seq WHERE m.operation_id=?1",
            [&operation_id],
        )?;
        let call = ToolCall {
            tool: "tend_answer_attention".into(),
            namespace: None,
            thread_id: "router-thread".into(),
            turn_id: "router-turn".into(),
            call_id: "generated-decision".into(),
            arguments: serde_json::json!({}),
        };
        assert!(
            store
                .answer_attention("quick-attempt", &call, "attention", "continue")?
                .is_none()
        );
        let unanswered = store.attention("main", "attention")?.unwrap();
        assert_eq!(unanswered.status.state, AttentionState::AwaitingUser);
        assert!(unanswered.user_message_id.is_none());

        let request = AnswerIssueAttention {
            operation_id: "reply".into(),
            text: "  keep this text\n exactly  ".into(),
        };
        assert!(matches!(
            store.answer_issue_attention("unrelated", "attention", &request)?,
            IssueReply::NotFound
        ));
        let IssueReply::Recorded(receipt) =
            store.answer_issue_attention("owner", "attention", &request)?
        else {
            panic!("expected the Issue reply to be recorded");
        };
        let answered_at = receipt.answered_at.expect("new reply time");
        let overview = store.issue_overview("owner")?.unwrap();
        let decision = overview
            .decisions
            .iter()
            .find(|decision| decision.reply.is_some())
            .expect("recorded decision");
        assert_eq!(decision.answered_at, Some(answered_at));
        // The already-started Run fails without consuming the newly accepted input.
        run.event_id = "failed".into();
        run.phase = RunPhase::Stopped {
            outcome: RunOutcome::Failed,
            error: Some("Synthetic failure before takeover".into()),
            waiting_for_children: false,
            waiting_for_attention: false,
            waiting_for_external: false,
            queued_input: false,
        };
        let tx = store.db.transaction()?;
        assert!(super::super::run::apply(&tx, "runner", &run)?);
        super::super::board::commit(tx)?;
        let tasks: i64 = store
            .db
            .query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))?;
        assert_eq!(tasks, 1);
        assert_eq!(
            store.attention("main", "attention")?.unwrap().status.state,
            AttentionState::Answered
        );

        // Separate follow-up work can proceed without picking up the reply.
        let successor = coordination::target_task(&store.db, "owner")?.unwrap();
        assert_ne!(successor, "original");
        let input: (String, Option<String>) = store.db.query_row(
            "SELECT task_id, run_id FROM issue_inputs WHERE id = (SELECT input_id FROM issue_attention_replies)",
            [], |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(input, ("original".to_owned(), None));
        Ok(())
    }
}

pub(super) fn record_issue_answer(
    tx: &Connection,
    scope: &str,
    id: &str,
    request: &AnswerIssueAttention,
    feishu_local_id: Option<&str>,
) -> Result<IssueReply> {
    let receipt = |answer, answered_at| {
        IssueReply::Recorded(IssueAttentionReceipt {
            operation_id: request.operation_id.clone(),
            attention_id: id.to_owned(),
            answer,
            answered_at,
        })
    };
    if let Some((saved_scope, saved_attention, answer, answered_at)) = tx
        .query_row(
            "SELECT r.scope_issue_id, r.attention_id, a.answer, r.received_at
             FROM issue_attention_replies r JOIN attentions a ON a.id = r.attention_id
             WHERE r.operation_id = ?1",
            [&request.operation_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .optional()?
    {
        return Ok(
            if saved_scope == scope && saved_attention == id && answer == request.text {
                receipt(answer, answered_at)
            } else {
                IssueReply::Conflict("operation ID already used for a different Attention reply")
            },
        );
    }
    let Some((issue, task, eligible)) = tx.query_row(
            &format!(
                "WITH RECURSIVE ancestors(id, parent_issue_id, source_seq) AS (
                    SELECT id, parent_issue_id, source_seq FROM issues
                    WHERE id = (SELECT issue_id FROM attentions WHERE id = ?2)
                    UNION ALL SELECT p.id, p.parent_issue_id, p.source_seq FROM issues p
                    JOIN ancestors child ON child.parent_issue_id = p.id
                 )
                 SELECT a.issue_id, a.task_id, ({ISSUE_REPLY_TARGET}) AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL
                 FROM attentions a JOIN issues i ON i.id = a.issue_id
                 JOIN tasks t ON t.id = a.task_id AND t.issue_id = i.id
                 JOIN chat_messages question ON question.seq = a.question_seq
                 JOIN chat_messages origin ON origin.seq = a.source_seq AND origin.chat_id = question.chat_id
                 JOIN ancestors scope ON scope.id = ?1
                 JOIN chat_messages source ON source.seq = scope.source_seq AND source.chat_id = origin.chat_id
                 WHERE a.id = ?2 AND ({ORDINARY_ROUTED})"
            ),
            params![scope, id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, bool>(2)?)),
        ).optional()? else {
            return Ok(IssueReply::NotFound);
        };
    if !eligible {
        return Ok(IssueReply::Conflict(
            "the Attention is already answered, withdrawn, or its original Task can no longer receive a reply",
        ));
    }
    let input = protocol::new_id();
    answer_task(tx, id, &issue, &task, &input, &request.text, None)?;
    tx.execute(
            "INSERT INTO issue_attention_replies
                (operation_id, scope_issue_id, owner_issue_id, attention_id, input_id, received_at, feishu_local_id)
             VALUES (?1, ?2, ?3, ?4, ?5, unixepoch(), ?6)",
            params![request.operation_id, scope, issue, id, input, feishu_local_id],
        )?;
    let answered_at = tx.query_row(
        "SELECT received_at FROM issue_attention_replies WHERE operation_id = ?1",
        [&request.operation_id],
        |row| row.get(0),
    )?;
    Ok(receipt(request.text.clone(), answered_at))
}
