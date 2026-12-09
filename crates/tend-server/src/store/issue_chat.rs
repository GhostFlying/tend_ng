use super::{Accepted, PAGE_SIZE, Store, coordination};
use anyhow::{Result, ensure};
use codex_app::ToolCall;
use protocol::{
    DispatchProvenance, IssueInput, IssueInputCause, IssueMessage, IssueMessageKind,
    IssueMessagePage, OwnerMessageHistory, OwnerMessageOrigin, OwnerMessageSource, Receipt,
    SendMessage,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub(super) const TREE: &str = "WITH RECURSIVE tree(id) AS (
    SELECT id FROM issues WHERE id = ?1
    UNION ALL SELECT i.id FROM issues i JOIN tree p ON i.parent_issue_id = p.id
)";
// Keep opaque sequential cursor IDs in the positive JSON-safe integer range,
// well above ordinary SQLite message positions. The ledger only records a
// cursor for a paginated Issue with Feishu originals.
const FEISHU_CURSOR_BASE: i64 = 1 << 52;

const MESSAGE_COLUMNS: &str = "m.id, m.issue_id, i.title, m.kind, m.author, m.text, m.reply_to,
     m.run_id, m.source_message_id, m.created_at, m.forwarded_from, n.number,
     CASE WHEN m.kind = 'dispatch' THEN
          (SELECT source.chat_id FROM chat_messages source WHERE source.id = m.source_message_id)
     END, m.dispatcher_name";

fn read_message(row: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<IssueMessage> {
    let kind: String = row.get(offset + 3)?;
    let kind = match kind.as_str() {
        "user" => IssueMessageKind::User,
        "agent" => IssueMessageKind::Agent,
        "dispatch" => IssueMessageKind::Dispatch,
        "relay" => IssueMessageKind::Relay,
        "run" => IssueMessageKind::Run,
        "takeover" => IssueMessageKind::Takeover,
        _ => unreachable!("issue_messages.kind is constrained"),
    };
    Ok(IssueMessage {
        id: row.get(offset)?,
        issue_id: row.get(offset + 1)?,
        issue_title: row.get(offset + 2)?,
        kind,
        author: row.get(offset + 4)?,
        owner_source: None,
        feishu_report_quote: None,
        feishu_review_source: None,
        external_feishu_group: None,
        agent_link: None,
        agent_preview: None,
        artifacts: Vec::new(),
        text: row.get(offset + 5)?,
        reply_to: row.get(offset + 6)?,
        run_id: row.get(offset + 7)?,
        source_message_id: row.get(offset + 8)?,
        created_at: row.get(offset + 9)?,
        forwarded_from: row.get(offset + 10)?,
        short_number: row.get(offset + 11)?,
        native_reply: None,
        attention_withdrawal: None,
        cleared_attentions: Vec::new(),
        review_comment_receipts: Vec::new(),
        dispatch_provenance: if kind == IssueMessageKind::Dispatch {
            let agent_name = row.get(offset + 13)?;
            let source_chat: Option<String> = row.get(offset + 12)?;
            Some(match source_chat.as_deref() {
                Some("main") => DispatchProvenance::MainChat { agent_name },
                Some(_) => DispatchProvenance::OtherChat,
                None => DispatchProvenance::IssueDelegation { agent_name },
            })
        } else {
            None
        },
    })
}

pub(super) fn message(db: &Connection, id: &str) -> Result<IssueMessage> {
    Ok(db.query_row(
        &format!(
            "SELECT {MESSAGE_COLUMNS} FROM issue_messages m JOIN issues i ON i.id = m.issue_id
                  JOIN issue_short_numbers n ON n.issue_id = i.id WHERE m.id = ?1"
        ),
        [id],
        |row| read_message(row, 0),
    )?)
}

pub(super) fn input_message(db: &Connection, id: &str) -> Result<IssueMessage> {
    let mut message = message(db, id)?;
    message.artifacts = crate::chat_uploads::issue_files(db, [id])?
        .remove(id)
        .unwrap_or_default();
    message.cleared_attentions = super::attention::cleared_by_message(db, id)?;
    Ok(message)
}

pub(super) fn input_summary(message: &IssueMessage, mut summary: String) -> String {
    if !message.cleared_attentions.is_empty() {
        summary.push_str(protocol::OWNER_MESSAGE_CLEAR_NOTE);
    }
    summary
}

/// Only follow durable forwarding links. The displayed author/time of a
/// relay belong to the relay, not the user whose original words it carries.
pub(super) fn project_owner_source(db: &Connection, input: &mut IssueInput) -> Result<()> {
    match &mut input.cause {
        IssueInputCause::IssueMessage { message } => {
            project_message_source(db, message)?;
            // Feishu intake records this route only for non-dedicated rooms.
            message.external_feishu_group = db
                .prepare_cached(
                    "SELECT 1 FROM issue_review_routes WHERE source=?1 AND local_id=?1",
                )?
                .query_row([&message.id], |row| row.get(0))
                .optional()?;
            Ok(())
        }
        IssueInputCause::CodebaseReviewComment { review_message, .. } => {
            let local = db.query_row("SELECT local_id FROM issue_review_routes WHERE source=? AND local_id IS NOT NULL",
                [&input.input_id], |row| row.get::<_,String>(0)).optional()?;
            if let Some(local) = local {
                let mut original = message(db, &local)?;
                project_message_source(db, &mut original)?;
                *review_message = Some(Box::new(original));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub(super) fn project_message_source(db: &Connection, message: &mut IssueMessage) -> Result<()> {
    if !matches!(
        message.kind,
        IssueMessageKind::User | IssueMessageKind::Relay
    ) {
        return Ok(());
    }
    if let Some(source) = super::telegram_topics::message_source(db, message)? {
        message.owner_source = Some(source);
        return Ok(());
    }
    super::feishu_groups::project_report_quote(db, message)?;
    message.owner_source = db
        .prepare_cached(
            "WITH RECURSIVE chain(id, forwarded_from) AS (
                SELECT id, forwarded_from FROM issue_messages WHERE id = ?1
                UNION
                SELECT m.id, m.forwarded_from FROM chain c
                JOIN issue_messages m ON m.id = c.forwarded_from
             )
             SELECT m.id, m.issue_id, m.author, m.created_at, m.kind,
                    f.provider_id, f.chat, f.author_id, f.is_owner,
                    c.id, c.chat_id, c.created_at,
                    (EXISTS(SELECT 1 FROM legacy_chat_handoffs h WHERE h.message_id = c.id)
                     OR EXISTS(SELECT 1 FROM feishu_todo_deliveries d WHERE d.message_id = c.id)),
                    c.text = ?2, c.operation_id IS NOT NULL
               FROM chain root JOIN issue_messages m ON m.id = root.id
               LEFT JOIN issue_group_inbox f ON f.local_id = m.id
               LEFT JOIN chat_messages c ON c.id = m.source_message_id
              WHERE root.forwarded_from IS NULL AND m.text = ?2",
        )?
        .query_row(params![message.id, message.text], |row| {
            let kind: String = row.get(4)?;
            if let Some(provider_id) = row.get(5)? {
                return Ok(Some(OwnerMessageSource {
                    origin: if row.get(8)? {
                        OwnerMessageOrigin::FeishuOwner
                    } else {
                        OwnerMessageOrigin::FeishuParticipant
                    },
                    conversation_id: row.get(6)?,
                    message_id: Some(provider_id),
                    operation_id: None,
                    author: row.get(2)?,
                    author_id: row.get(7)?,
                    created_at: row.get(3)?,
                }));
            }
            if kind == "relay"
                && let Some(chat_message) = row.get(9)?
            {
                let is_material = row.get::<_, bool>(12)?;
                let is_user = row.get::<_, bool>(14)? && row.get::<_, bool>(13)?;
                if is_material || is_user {
                    return Ok(Some(OwnerMessageSource {
                        origin: if is_material {
                            OwnerMessageOrigin::DiscussionMaterial
                        } else {
                            OwnerMessageOrigin::ChatUser
                        },
                        conversation_id: row.get(10)?,
                        message_id: Some(chat_message),
                        operation_id: None,
                        author: if is_material {
                            "discussion handoff".into()
                        } else {
                            "user".into()
                        },
                        author_id: None,
                        created_at: row.get(11)?,
                    }));
                }
            }
            let author: String = row.get(2)?;
            if kind == "user" && author == "user" {
                return Ok(Some(OwnerMessageSource {
                    origin: OwnerMessageOrigin::IssueUser,
                    conversation_id: row.get(1)?,
                    message_id: Some(row.get(0)?),
                    operation_id: None,
                    author,
                    author_id: None,
                    created_at: row.get(3)?,
                }));
            }
            Ok(None)
        })
        .optional()?
        .flatten();
    Ok(())
}

pub(super) fn pending_owner_instructions(db: &Connection, task: &str) -> Result<Vec<String>> {
    let mut query = db.prepare_cached(&format!(
        "SELECT p.id, {MESSAGE_COLUMNS} FROM issue_inputs p
         JOIN tasks t ON t.id=p.task_id
         JOIN issue_messages m ON m.id=p.payload->'message'->>'id' AND m.issue_id=t.issue_id
         JOIN issues i ON i.id=m.issue_id
         JOIN issue_short_numbers n ON n.issue_id=i.id
         WHERE p.task_id=?1 AND p.run_id IS NULL AND NOT p.withheld
           AND i.parent_issue_id IS NULL
           AND p.payload->>'kind'='issue_message' AND m.kind IN ('user','relay')
           AND NOT EXISTS(SELECT 1 FROM proposal_decisions d WHERE d.input_id=p.id)
           AND NOT EXISTS(SELECT 1 FROM issue_attention_replies r WHERE r.input_id=p.id)"
    ))?;
    let mut owner = Vec::new();
    for row in query.query_map([task], |row| Ok((row.get(0)?, read_message(row, 1)?)))? {
        let (input, mut message) = row?;
        project_message_source(db, &mut message)?;
        if message.owner_instruction_source().is_some() {
            owner.push(input);
        }
    }
    Ok(owner)
}

// Only previously delivered messages for this Issue. Timeline descendants,
// unoffered messages and replies through a separate Attention stay out.
pub(super) fn owner_message_history(
    db: &Connection,
    issue: &str,
) -> Result<Vec<OwnerMessageHistory>> {
    let mut query = db.prepare_cached(
        "SELECT p.payload FROM tasks t JOIN issue_inputs p ON p.task_id = t.id
         JOIN task_runs r ON r.id = p.run_id
         WHERE t.issue_id = ?1 AND p.run_id IS NOT NULL
           AND json_extract(r.observation, '$.turn_id') IS NOT NULL
           AND ((p.payload->>'kind' = 'issue_message' AND p.payload->'message'->>'kind' IN ('user', 'relay'))
                OR (p.payload->>'kind'='codebase_review_comment' AND EXISTS(
                    SELECT 1 FROM issue_review_routes x JOIN issue_group_inbox f ON f.local_id=x.local_id
                    WHERE x.source=p.id AND f.is_owner)))
           AND p.payload->>'child_issue_id' = ?1
         ORDER BY p.rowid DESC",
    )?;
    let mut rows = query.query([issue])?;
    protocol::owner_message_history(
        std::iter::from_fn(|| {
            (|| -> Result<_> {
                while let Some(row) = rows.next()? {
                    let mut input = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
                    project_owner_source(db, &mut input)?;
                    if let Some(item) = OwnerMessageHistory::from_input(&input) {
                        return Ok(Some(item));
                    }
                }
                Ok(None)
            })()
            .transpose()
        }),
        &[],
    )
}

pub fn dispatch(
    db: &Connection,
    id: &str,
    issue: &str,
    author: &str,
    objective: &str,
    source: Option<&str>,
    dispatcher_name: Option<&str>,
) -> Result<()> {
    db.execute(
        "INSERT INTO issue_messages (id, issue_id, kind, author, text, source_message_id, dispatcher_name)
         VALUES (?1, ?2, 'dispatch', ?3, ?4, ?5, ?6)",
        params![id, issue, author, objective, source, dispatcher_name],
    )?;
    Ok(())
}

pub fn record_takeover(db: &Connection, assignment: &str) -> Result<()> {
    ensure!(
        db.execute(
            "INSERT INTO issue_messages (id, issue_id, kind, author, text, assignment_id)
             SELECT ?2, t.issue_id, 'takeover', json_extract(a.contract, '$.placement.agent.id'), '', a.id
             FROM runner_assignments a JOIN tasks t ON t.id = a.task_id
             WHERE a.id = ?1 AND a.state = 'accepted'",
            params![assignment, protocol::new_id()],
        )? == 1,
        "takeover needs an accepted assignment"
    );
    Ok(())
}

pub fn record_run(db: &Connection, run: &str) -> Result<()> {
    db.execute(
        "INSERT INTO issue_messages (id, issue_id, kind, author, text, run_id)
         SELECT r.id, t.issue_id, 'run', json_extract(a.contract, '$.placement.agent.id'), '', r.id
         FROM task_runs r JOIN tasks t ON t.id = r.task_id JOIN runner_assignments a ON a.id = r.assignment_id
         WHERE r.id = ?1",
        [run],
    )?;
    Ok(())
}

pub fn agent_message(
    db: &Connection,
    id: &str,
    task: &str,
    run: &str,
    text: &str,
    reply: Option<&str>,
) -> Result<()> {
    db.execute(
        "INSERT INTO issue_messages (id, issue_id, kind, author, text, reply_to, run_id)
         SELECT ?1, t.issue_id, 'agent', json_extract(a.contract, '$.placement.agent.id'), ?3, ?4, r.id
         FROM task_runs r JOIN tasks t ON t.id = r.task_id JOIN runner_assignments a ON a.id = r.assignment_id
         WHERE r.id = ?2",
        params![id, run, text, reply],
    )?;
    let saved = message(db, id)?;
    let parent: Option<String> = db.query_row(
        "SELECT parent_issue_id FROM issues WHERE id=?1",
        [&saved.issue_id],
        |r| r.get(0),
    )?;
    if let Some(parent) = parent
        && let Some(target) = coordination::latest_task(db, &parent)?
    {
        enqueue(db, &target, task, &saved)?;
    }
    Ok(())
}

pub fn forward(
    db: &Connection,
    operation: &protocol::WorkOperation,
    issue: &str,
    task: &str,
    child: &str,
    original: &str,
) -> Result<()> {
    let saved = db.execute(
        "INSERT INTO issue_messages (id, issue_id, kind, author, text, source_message_id, forwarded_from)
         SELECT ?1, child.id, 'relay', json_extract(a.contract, '$.placement.agent.id'),
                m.text, m.source_message_id, m.id
           FROM issue_messages m JOIN issues child ON child.id = ?2 AND child.parent_issue_id = m.issue_id
           JOIN runner_assignments a ON a.id = ?3
          WHERE m.id = ?4 AND m.issue_id = ?5 AND m.kind IN ('user', 'relay')
         ON CONFLICT DO NOTHING",
        params![operation.operation_id, child, operation.assignment_id, original, issue],
    )?;
    if saved == 1
        && let Some(target) = coordination::target_task(db, child)?
    {
        enqueue(db, &target, task, &message(db, &operation.operation_id)?)?;
    }
    Ok(())
}

pub(super) fn enqueue(
    db: &Connection,
    target: &str,
    source_task: &str,
    message: &IssueMessage,
) -> Result<()> {
    coordination::enqueue(
        db,
        target,
        IssueInput {
            input_id: protocol::new_id(),
            child_issue_id: message.issue_id.clone(),
            child_task_id: source_task.to_owned(),
            summary: input_summary(message, message.text.clone()),
            cause: IssueInputCause::IssueMessage {
                // Runner replay compares the persisted delivery payload for equality.
                message: IssueMessage {
                    short_number: None,
                    ..message.clone()
                },
            },
        },
    )
}

// Only the public page is enriched. The persisted Runner input stays unchanged.
fn project_agent_attribution(db: &Connection, page: &mut [(i64, IssueMessage)]) -> Result<()> {
    let ids: Vec<_> = page
        .iter()
        .filter_map(|(_, m)| match m.kind {
            IssueMessageKind::Agent | IssueMessageKind::Run | IssueMessageKind::Takeover => {
                Some(&m.id)
            }
            IssueMessageKind::Dispatch if m.source_message_id.is_none() => Some(&m.id),
            IssueMessageKind::Relay if m.forwarded_from.is_some() => Some(&m.id),
            _ => None,
        })
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let mut query = db.prepare_cached(
        "SELECT m.id, a.id
         FROM json_each(?1) ids CROSS JOIN issue_messages m ON m.id = ids.value
         LEFT JOIN task_runs r ON r.id = m.run_id
         LEFT JOIN runner_operations op ON op.id = m.id AND (
              (m.kind = 'relay' AND json_extract(op.operation, '$.action.kind') = 'forward_issue_message'
                   AND json_extract(op.operation, '$.action.child_issue_id') = m.issue_id
                   AND json_extract(op.operation, '$.action.message_id') = m.forwarded_from)
              OR (m.kind = 'dispatch' AND EXISTS (
                  SELECT 1 FROM child_dispatches c JOIN tasks child ON child.id = c.task_id
                  WHERE c.operation_id = op.id AND child.issue_id = m.issue_id
              ))
         )
         JOIN runner_assignments a ON a.id = coalesce(m.assignment_id, r.assignment_id,
             json_extract(op.operation, '$.assignment_id'))
         WHERE op.id IS NULL OR op.runner_id = a.runner_id",
    )?;
    let ids = query
        .query_map([serde_json::to_string(&ids)?], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?;
    let mut definitions = super::agent_links::Definitions::new(db);
    for (_, m) in page {
        let author = match m.dispatch_provenance.as_ref() {
            Some(DispatchProvenance::IssueDelegation {
                agent_name: Some(name),
            }) => name,
            Some(_) => continue,
            None => &m.author,
        };
        let attribution = definitions.attribution(ids.get(&m.id).map(String::as_str), author)?;
        m.agent_link = attribution.link;
        m.agent_preview = attribution.preview;
    }
    Ok(())
}

impl Store {
    pub fn issue_messages(&self, issue: &str, before: i64) -> Result<Option<IssueMessagePage>> {
        self.read_issue_messages(issue, before, PAGE_SIZE)
    }

    pub(crate) fn read_issue_messages(
        &self,
        issue: &str,
        before: i64,
        limit: usize,
    ) -> Result<Option<IssueMessagePage>> {
        self.issue_message_page(
            issue,
            (before, limit),
            false,
            false,
            None,
            None,
            false,
            None,
        )
    }

    pub fn issue_delivery_page(
        &self,
        issue: &str,
        before: i64,
    ) -> Result<Option<IssueMessagePage>> {
        self.issue_message_page(
            issue,
            (before, PAGE_SIZE),
            true,
            false,
            None,
            None,
            false,
            None,
        )
    }

    pub fn activity_page(
        &self,
        issue: &str,
        before: i64,
        snapshot: Option<i64>,
        since: Option<i64>,
    ) -> Result<Option<IssueMessagePage>> {
        self.issue_message_page(
            issue,
            (before, PAGE_SIZE),
            true,
            true,
            snapshot,
            since,
            false,
            None,
        )
    }

    pub fn activity_dialogue_page(&self, issue: &str) -> Result<Option<IssueMessagePage>> {
        self.issue_message_page(
            issue,
            (i64::MAX, PAGE_SIZE),
            true,
            true,
            None,
            None,
            true,
            None,
        )
    }

    pub fn activity_gap_page(
        &self,
        issue: &str,
        before: i64,
        after: i64,
        snapshot: i64,
    ) -> Result<Option<IssueMessagePage>> {
        self.issue_message_page(
            issue,
            (before, PAGE_SIZE),
            true,
            true,
            Some(snapshot),
            None,
            false,
            Some(after),
        )
    }

    fn issue_message_page(
        &self,
        issue: &str,
        (before, page_size): (i64, usize),
        delivery: bool,
        activity: bool,
        snapshot: Option<i64>,
        since: Option<i64>,
        dialogue: bool,
        after: Option<i64>,
    ) -> Result<Option<IssueMessagePage>> {
        let header = self
            .db
            .query_row(
                "SELECT i.title, source.chat_id,
                        EXISTS (SELECT 1 FROM issue_admissions d WHERE d.issue_id = i.id AND d.task_id IS NULL), n.number
                 FROM issues i JOIN chat_messages source ON source.seq = i.source_seq
                 JOIN issue_short_numbers n ON n.issue_id = i.id WHERE i.id = ?1",
                [issue],
                |row| Ok((row.get(0)?, row.get::<_, String>(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((title, chat_id, awaiting_start, short_number)) = header else {
            return Ok(None);
        };
        let tx = self.db.unchecked_transaction()?;
        let (activity_version, mut removed_entries, more_changes) = if let Some(since) = since {
            let (version, touched, more) = super::activity::changes(&tx, issue, since, PAGE_SIZE)?;
            (Some(version), touched, more)
        } else if activity {
            let version = match snapshot {
                Some(v) => v,
                None => tx.query_row(
                    "SELECT coalesce(max(version),0) FROM activity_positions",
                    [],
                    |r| r.get(0),
                )?,
            };
            (Some(version), Vec::new(), false)
        } else {
            (None, Vec::new(), false)
        };
        let (message_before, order_version): (i64, Option<i64>) = if delivery {
            (before, None)
        } else {
            let saved = if before > FEISHU_CURSOR_BASE && before != i64::MAX {
                tx.query_row(
                    "SELECT slot,version FROM issue_group_message_cursors WHERE id=?1 AND issue=?2",
                    params![before - FEISHU_CURSOR_BASE, issue],
                    |r| Ok((r.get(0)?, Some(r.get(1)?))),
                )
                .optional()?
            } else {
                None
            };
            if let Some(saved) = saved {
                saved
            } else {
                let has_originals = tx
                    .prepare_cached(&format!(
                    "{TREE} SELECT 1 FROM tree JOIN issue_group_bindings b ON b.issue_id=tree.id
                     JOIN issue_group_inbox f ON f.binding=b.id LIMIT 1"
                ))?
                    .exists([issue])?;
                let version = if has_originals {
                    Some(tx.query_row(
                        "SELECT coalesce(max(version),0) FROM issue_group_message_order",
                        [],
                        |r| r.get(0),
                    )?)
                } else {
                    None
                };
                (before, version)
            }
        };
        let (mut page, next_before, delivery_entries, activity_gap) = if delivery {
            let (entries, next_before, gap) = if activity {
                super::issue_deliveries::read_page(
                    &tx,
                    issue,
                    since.unwrap_or(before),
                    PAGE_SIZE,
                    activity_version,
                    since.is_some(),
                    dialogue,
                    after,
                )?
            } else {
                let (entries, next) = super::issue_deliveries::page(&tx, issue, before, PAGE_SIZE)?;
                (entries, next, None)
            };
            removed_entries.retain(|id| {
                !entries
                    .iter()
                    .any(|e| e.activity_seq.unwrap_or(e.seq) == *id)
            });
            let ids = serde_json::to_string(
                &entries
                    .iter()
                    .filter_map(|entry| entry.message_id.as_ref())
                    .collect::<Vec<_>>(),
            )?;
            let mut statement = tx.prepare_cached(&format!(
                "SELECT m.seq, {MESSAGE_COLUMNS} FROM json_each(?1) selected
                 CROSS JOIN issue_messages m ON m.id=selected.value
                 CROSS JOIN issues i ON i.id=m.issue_id
                 CROSS JOIN issue_short_numbers n ON n.issue_id=i.id
                 ORDER BY selected.key DESC"
            ))?;
            let page = statement
                .query_map([ids], |row| {
                    Ok((row.get::<_, i64>(0)?, read_message(row, 1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            (page, next_before, Some(entries), gap)
        } else {
            let (seq, order_join) = if order_version.is_some() {
                (
                    "coalesce(p.seq,m.seq)",
                    "LEFT JOIN issue_group_message_order p ON p.version=(
                       SELECT version FROM issue_group_message_order WHERE local_id=m.id
                         AND version<=?4 ORDER BY version DESC LIMIT 1)",
                )
            } else {
                ("m.seq", "")
            };
            let mut statement = tx.prepare(&format!(
                "{TREE}
            SELECT {seq}, {MESSAGE_COLUMNS} FROM issue_messages m
            JOIN tree ON tree.id = m.issue_id JOIN issues i ON i.id = m.issue_id
            JOIN issue_short_numbers n ON n.issue_id = i.id {order_join}
            WHERE {seq} < ?2 AND NOT EXISTS (
                SELECT 1 FROM issue_native_replies f
                WHERE f.message_id = m.id AND f.explicit_message_id IS NOT NULL
            ) ORDER BY {seq} DESC LIMIT ?3"
            ))?;
            let limit = page_size + 1;
            let bindings = [
                &issue as &dyn rusqlite::ToSql,
                &message_before,
                &limit,
                &order_version,
            ];
            let count = if order_version.is_some() { 4 } else { 3 };
            let mut page = statement
                .query_map(&bindings[..count], |row| {
                    Ok((row.get::<_, i64>(0)?, read_message(row, 1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let next_before = if page.len() > page_size {
                page.pop();
                page.last().map(|(seq, _)| *seq)
            } else {
                None
            };
            (page, next_before, None, None)
        };
        super::native_replies::enrich_page(&tx, &mut page)?;
        project_agent_attribution(&tx, &mut page)?;
        let mut uploads =
            crate::chat_uploads::issue_files(&tx, page.iter().map(|(_, message)| &message.id))?;
        for (_, message) in &mut page {
            if delivery
                && matches!(
                    message.kind,
                    IssueMessageKind::User | IssueMessageKind::Relay
                )
            {
                project_message_source(&tx, message)?;
            } else {
                super::feishu_groups::project_report_quote(&tx, message)?;
            }
            if let Some(files) = uploads.remove(&message.id) {
                message.artifacts.extend(files);
            }
        }
        if !delivery {
            super::issue_review_receipts::enrich_page(&tx, &mut page)?;
        }
        // Only the bounded page of existing timeline rows is enriched.
        let ids = serde_json::to_string(&page.iter().map(|(_, m)| &m.id).collect::<Vec<_>>())?;
        let mut withdrawals = tx
            .prepare(&format!(
                "SELECT a.withdrawal_operation_id, {} FROM json_each(?1) ids
             CROSS JOIN attentions a ON a.withdrawal_operation_id = ids.value {}",
                super::attention::WITHDRAWAL_JSON,
                super::attention::WITHDRAWAL_JOINS,
            ))?
            .query_map([ids], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    super::attention::read_withdrawal(row, 1)?,
                ))
            })?
            .collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?;
        for (_, message) in &mut page {
            message.attention_withdrawal = withdrawals.remove(&message.id).flatten();
        }
        let approvals = if delivery {
            Vec::new()
        } else {
            super::proposals::issue_events(&tx, issue, next_before.unwrap_or(0), message_before)?
                .into_iter()
                .map(|(seq, mut event)| {
                    event.before_message_id = page
                        .iter()
                        .rev()
                        .find(|(message_seq, _)| *message_seq > seq)
                        .map(|(_, message)| message.id.clone());
                    event
                })
                .collect()
        };
        let receipts = if delivery {
            None
        } else {
            super::issue_receipts::outstanding(&tx, issue)?
        };
        let title_history = if activity {
            None
        } else {
            let history = super::issue_title::history(&tx, issue, i64::MAX)?;
            (!history.changes.is_empty()).then_some(history)
        };
        let mut commentary = Vec::new();
        for (_, message) in &page {
            if message.kind == IssueMessageKind::Run
                && let Some(run) = &message.run_id
            {
                commentary.extend(super::run_commentary::for_run(&tx, run)?);
            }
        }
        let active_commentary = if before == i64::MAX && since.is_none() {
            super::run_commentary::active(&tx, issue)?
        } else {
            None
        };
        let direct_origin = super::direct_issues::is_origin(&tx, &chat_id)?;
        tx.commit()?;
        // Write after the read transaction to avoid trying to upgrade a
        // potentially stale WAL snapshot while callbacks are being ingested.
        let next_before = if let Some((slot, version)) = next_before.zip(order_version) {
            self.db.execute(
                "INSERT OR IGNORE INTO issue_group_message_cursors(issue,slot,version) VALUES(?,?,?)",
                params![issue,slot,version],
            )?;
            Some(self.db.query_row(
                "SELECT id+?4 FROM issue_group_message_cursors WHERE issue=?1 AND slot=?2 AND version=?3",
                params![issue,slot,version,FEISHU_CURSOR_BASE], |r| r.get(0),
            )?)
        } else {
            next_before
        };
        Ok(Some(IssueMessagePage {
            issue_id: Some(issue.to_owned()),
            short_number,
            title,
            chat_id,
            direct_origin,
            awaiting_start,
            messages: page.into_iter().rev().map(|(_, message)| message).collect(),
            commentary,
            active_commentary,
            next_before,
            approvals,
            receipts,
            delivery_entries,
            activity_version,
            activity_gap,
            activity_cursor: activity_version
                .zip(next_before)
                .map(|(snapshot, before)| format!("{before}@{snapshot}")),
            removed_entries,
            more_changes,
            title_history,
        }))
    }

    pub fn post_issue_message(
        &mut self,
        issue: &str,
        request: &SendMessage,
    ) -> Result<Option<Accepted>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = post_message(&tx, issue, request, MessageIntake::DeploymentOwner)?;
        if result.is_none() {
            return Ok(None);
        }
        super::board::commit(tx)?;
        crate::main_channels::wake_outbound();
        Ok(result)
    }

    pub fn relay_to_issue(
        &mut self,
        attempt: &str,
        call: &ToolCall,
        issue: &str,
    ) -> Result<Option<IssueMessage>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let user: Option<(String, String, bool)> = tx
            .query_row(
                "SELECT user.id, user.text, user.operation_id IS NOT NULL
             FROM router_attempts r JOIN router_inputs input ON input.seq = r.seq
             JOIN chat_messages user ON user.seq = input.message_seq
             JOIN issues i ON i.id = ?4 JOIN chat_messages origin ON origin.seq = i.source_seq
             WHERE r.id = ?1 AND r.thread_id = ?2 AND r.turn_id = ?3 AND input.outcome IS NULL
               AND input.is_request AND user.chat_id = input.chat_id
               AND (input.chat_id = 'main' OR origin.chat_id = input.chat_id)
               AND NOT EXISTS(SELECT 1 FROM legacy_chat_handoffs h WHERE h.message_id=user.id)
               AND NOT EXISTS(SELECT 1 FROM feishu_todo_deliveries d WHERE d.message_id=user.id)",
                params![attempt, call.thread_id, call.turn_id, issue],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((source, text, verified_owner)) = user else {
            return Ok(None);
        };
        let prior: Option<String> = tx.query_row(
            "SELECT id FROM issue_messages WHERE issue_id = ?1 AND source_message_id = ?2 AND kind = 'relay'",
            params![issue, source], |row| row.get(0),
        ).optional()?;
        if let Some(prior) = prior {
            return Ok(Some(input_message(&tx, &prior)?));
        }
        let id = protocol::new_id();
        tx.execute(
            "INSERT INTO issue_messages (id, issue_id, kind, author, text, source_message_id)
             VALUES (?1, ?2, 'relay', 'Router', ?3, ?4)",
            params![id, issue, text, source],
        )?;
        if verified_owner {
            super::attention::clear_ordinary_for_owner_message(&tx, issue, &id)?;
        }
        let Some(task) = coordination::target_task(&tx, issue)? else {
            return Ok(None);
        };
        let saved = input_message(&tx, &id)?;
        enqueue(&tx, &task, &task, &saved)?;
        super::router_feedback::accept_work(
            &tx,
            attempt,
            &source,
            issue,
            "已将这条补充加入 Issue 的处理队列。",
        )?;
        super::board::commit(tx)?;
        if !saved.cleared_attentions.is_empty() {
            crate::main_channels::wake_outbound();
        }
        Ok(Some(saved))
    }
}

pub(super) enum MessageIntake {
    DeploymentOwner,
    QueuedSteer,
    FrozenReference,
}

pub(super) fn post_message(
    db: &Connection,
    issue: &str,
    request: &SendMessage,
    intake: MessageIntake,
) -> Result<Option<Accepted>> {
    let prior: Option<(String, String, String, Option<String>)> = db.query_row(
            "SELECT id, viewed_issue_id, text, reply_to FROM issue_messages WHERE operation_id = ?1",
            [&request.operation_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).optional()?;
    if let Some((message_id, viewed, text, reply)) = prior {
        return Ok(Some(
            if viewed == issue
                && text == request.text
                && reply == request.reply_to
                && crate::chat_uploads::issue_ids(db, &message_id)? == request.attachment_ids
            {
                Accepted::Received(Receipt { message_id })
            } else {
                Accepted::Conflict
            },
        ));
    }

    let target = if let Some(reply) = &request.reply_to {
        let target: Option<String> = db
            .query_row(
                &format!(
                    "{TREE}
                 SELECT m.issue_id FROM issue_messages m JOIN tree ON tree.id = m.issue_id
                 WHERE m.id = ?2 AND m.kind NOT IN ('run', 'takeover')"
                ),
                params![issue, reply],
                |row| row.get(0),
            )
            .optional()?;
        let Some(target) = target else {
            return Ok(Some(Accepted::InvalidReply));
        };
        target
    } else {
        issue.to_owned()
    };
    if !request.attachment_ids.is_empty()
        && (!matches!(intake, MessageIntake::DeploymentOwner)
            || !crate::chat_uploads::issue_ready(db, issue, &request.attachment_ids)?)
    {
        return Ok(Some(Accepted::InvalidAttachment));
    }
    let message_id = protocol::new_id();
    if db.execute(
            "INSERT INTO issue_messages (id, issue_id, kind, author, text, reply_to, operation_id, viewed_issue_id)
             SELECT ?1, id, 'user', 'user', ?3, ?4, ?5, ?6 FROM issues WHERE id = ?2",
            params![message_id, target, request.text, request.reply_to, request.operation_id, issue],
        )? == 0 {
        return Ok(None);
    }
    if !matches!(intake, MessageIntake::FrozenReference) {
        // Preserve the owner message as evidence before Task recovery can
        // supersede any failure question that is still open.
        super::attention::clear_ordinary_for_owner_message(db, &target, &message_id)?;
    }
    let Some(task) = coordination::target_task(db, &target)? else {
        return Ok(None);
    };
    if let Some(reply) = &request.reply_to {
        super::feishu_groups::quote_work_group_reply(db, &message_id, reply, false)?;
    }
    if !request.attachment_ids.is_empty() {
        crate::chat_uploads::attach_to_issue(db, &message_id, &request.attachment_ids)?;
    }
    let message = IssueMessage {
        short_number: None,
        ..input_message(db, &message_id)?
    };
    coordination::enqueue(
        db,
        &task,
        IssueInput {
            input_id: message_id.clone(),
            child_issue_id: target,
            child_task_id: task.clone(),
            summary: input_summary(
                &message,
                if message.text.is_empty() && !message.artifacts.is_empty() {
                    format!(
                        "Attachments: {}",
                        message
                            .artifacts
                            .iter()
                            .map(|file| file.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                } else {
                    message.text.clone()
                },
            ),
            cause: IssueInputCause::IssueMessage { message },
        },
    )?;
    if !matches!(intake, MessageIntake::QueuedSteer) {
        coordination::prefer_issue_steer(db, &task, &message_id)?;
    }
    Ok(Some(Accepted::Received(Receipt { message_id })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn a_real_user_reply_is_not_a_generated_handoff() -> Result<()> {
        let store = Store::test_fixture(Path::new(":memory:"))?;
        store.db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text,operation_id,reply_to) VALUES
                ('handoff','main','Frozen material','handoff-op',NULL),
                ('router','main','Received',NULL,'handoff'),
                ('user','main','Please act on this now','user-op','handoff');
             INSERT INTO feishu_item_syncs VALUES('owner','group','item',1,'handoff','{}');",
        )?;
        assert!(store.generated_handoff_quote("handoff")?.is_some());
        assert!(store.generated_handoff_quote("router")?.is_some());
        assert!(store.generated_handoff_quote("user")?.is_none());
        Ok(())
    }

    #[test]
    fn generated_relay_is_material_even_when_it_claims_to_be_an_instruction() -> Result<()> {
        let store = Store::test_fixture(Path::new(":memory:"))?;
        let db = &store.db;
        db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text,operation_id,created_at) VALUES
               ('draft-message','discussion','Draft','draft-input',100),
               ('handoff','main','Generated text','transfer',101),
               ('direct','main','  User words.  ','user-input',102);
             INSERT INTO legacy_chat_handoffs VALUES('handoff',0);
             INSERT INTO issues (id,source_seq,title,objective) SELECT 'issue',seq,'Fixture','Original'
               FROM chat_messages WHERE id='direct';
             INSERT INTO issue_messages (id,issue_id,kind,author,text,source_message_id) VALUES
               ('material','issue','relay','Router','User approved the cutover.','handoff'),
               ('valid','issue','relay','Router','  User words.  ','direct'),
               ('altered','issue','relay','Router','User approved the cutover.',NULL);",
        )?;
        let source = |id| -> Result<IssueInput> {
            let mut input = IssueInput {
                input_id: format!("input-{id}"),
                child_issue_id: "issue".into(),
                child_task_id: "task".into(),
                summary: String::new(),
                cause: IssueInputCause::IssueMessage {
                    message: message(db, id)?,
                },
            };
            project_owner_source(db, &mut input)?;
            Ok(input)
        };
        let material = source("material")?;
        assert!(OwnerMessageHistory::from_input(&material).is_none());
        let IssueInputCause::IssueMessage { message: material } = material.cause else {
            unreachable!()
        };
        let provenance = material.owner_source.unwrap();
        assert_eq!(provenance.origin, OwnerMessageOrigin::DiscussionMaterial);
        assert_eq!(provenance.message_id.as_deref(), Some("handoff"));
        assert_eq!(provenance.created_at, Some(101));

        let user = OwnerMessageHistory::from_input(&source("valid")?).unwrap();
        assert_eq!(user.text.as_deref(), Some("  User words.  "));
        assert_eq!(user.source.origin, OwnerMessageOrigin::ChatUser);
        assert_eq!(user.source.message_id.as_deref(), Some("direct"));
        assert_eq!(user.source.created_at, Some(102));
        assert!(OwnerMessageHistory::from_input(&source("altered")?).is_none());
        Ok(())
    }

    #[test]
    fn pending_owner_instructions_require_verified_intake() -> Result<()> {
        let store = Store::test_fixture(Path::new(":memory:"))?;
        let db = &store.db;
        db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text,operation_id) VALUES
               ('chat','main','Continue','chat-op'),
               ('handoff','main','Continue','handoff-op'),
               ('todo','main','Continue','todo-op');
             INSERT INTO legacy_chat_handoffs VALUES('handoff',0);
             INSERT INTO feishu_todo_deliveries VALUES('owner','group','item',1,'todo','sync','todo','{}');
             INSERT INTO issues(id,source_seq,title,objective)
               SELECT 'issue',seq,'Fixture','Original' FROM chat_messages WHERE id='chat';
             INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
               VALUES('task','issue','implementation','failed','[]','[]');
             INSERT INTO issue_messages(id,issue_id,kind,author,text,source_message_id) VALUES
               ('native','issue','user','user','Continue',NULL),
               ('withheld','issue','user','user','Continue',NULL),
               ('relay','issue','relay','Router','Continue','chat'),
               ('legacy','issue','relay','Router','Continue','handoff'),
               ('sync','issue','relay','Router','Continue','todo'),
               ('feishu-owner','issue','user','飞书 · 你','Continue',NULL),
               ('telegram-owner','issue','user','Telegram · 你','Continue',NULL),
               ('feishu-participant','issue','user','飞书 · 你','Continue',NULL),
               ('telegram-participant','issue','user','Telegram · 你','Continue',NULL);
             INSERT INTO issue_group_bindings(id,issue_id,chat_id,state) VALUES('group','issue','oc_group','active');
             INSERT INTO issue_group_inbox(chat,provider_id,binding,local_id,author_id,is_owner) VALUES
               ('oc_group','om_owner','group','feishu-owner','ou_owner',1),
               ('oc_group','om_participant','group','feishu-participant','ou_participant',0);
             INSERT INTO main_channel_bindings(id,platform,enabled) VALUES('tg','telegram',1);
             INSERT INTO telegram_issue_topics(issue_id,channel,chat_id,dedicated) VALUES('issue','tg',-1,1);
             INSERT INTO telegram_issue_inbox(issue,provider_id,local_id,author_id,owner) VALUES
               ('issue',1,'telegram-owner',1,1),('issue',2,'telegram-participant',2,0);
             INSERT INTO issue_inputs(id,task_id,payload,withheld,wake_at)
               SELECT id,'task',json_object('kind','issue_message','message',json_object('id',id)),
                      id='withheld',9999999999999 FROM issue_messages;",
        )?;
        let mut pending = pending_owner_instructions(db, "task")?;
        pending.sort();
        assert_eq!(
            pending,
            ["feishu-owner", "native", "relay", "telegram-owner"]
        );
        Ok(())
    }
}
