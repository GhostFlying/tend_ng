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
const MESSAGE_COLUMNS: &str = "m.id, m.issue_id, i.title, m.kind, m.author, m.text, m.reply_to,
     m.run_id, m.source_message_id, m.created_at, m.forwarded_from, n.number,
     CASE WHEN m.kind = 'dispatch' THEN
          (SELECT source.chat_id FROM chat_messages source WHERE source.id = m.source_message_id)
     END, m.dispatcher_name";

pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE INDEX issues_by_parent ON issues(parent_issue_id);
         CREATE TABLE issue_messages (
             seq INTEGER PRIMARY KEY,
             id TEXT NOT NULL UNIQUE,
             issue_id TEXT NOT NULL REFERENCES issues(id),
             kind TEXT NOT NULL CHECK(kind IN ('user', 'agent', 'dispatch', 'relay', 'run')),
             author TEXT NOT NULL,
             text TEXT NOT NULL,
             reply_to TEXT REFERENCES issue_messages(id),
             run_id TEXT REFERENCES task_runs(id),
             source_message_id TEXT REFERENCES chat_messages(id),
             forwarded_from TEXT REFERENCES issue_messages(id),
             operation_id TEXT UNIQUE,
             viewed_issue_id TEXT REFERENCES issues(id),
             created_at INTEGER DEFAULT (unixepoch())
         );
         CREATE INDEX issue_message_pages ON issue_messages(issue_id, seq);
         CREATE UNIQUE INDEX issue_relay_by_source ON issue_messages(issue_id, source_message_id) WHERE kind = 'relay';
         CREATE UNIQUE INDEX issue_relay_by_message ON issue_messages(issue_id, forwarded_from) WHERE forwarded_from IS NOT NULL;
         INSERT INTO issue_messages (id, issue_id, kind, author, text, source_message_id, created_at)
          SELECT coalesce(d.operation_id, c.operation_id), i.id, 'dispatch',
                 coalesce(json_extract(a.contract, '$.placement.agent.id'), 'Router'), i.objective,
                 CASE WHEN d.operation_id IS NOT NULL THEN m.id END, m.created_at
          FROM issues i JOIN chat_messages m ON m.seq = i.source_seq
          LEFT JOIN router_dispatches d ON d.issue_id = i.id
          LEFT JOIN tasks t ON t.issue_id = i.id AND t.previous_task_id IS NULL
          LEFT JOIN child_dispatches c ON c.task_id = t.id
          LEFT JOIN runner_operations op ON op.id = c.operation_id
          LEFT JOIN runner_assignments a ON a.id = json_extract(op.operation, '$.assignment_id')
          WHERE d.operation_id IS NOT NULL OR c.operation_id IS NOT NULL ORDER BY i.rowid;
         INSERT INTO issue_messages (id, issue_id, kind, author, text, run_id, created_at)
          SELECT r.id, t.issue_id, 'run', json_extract(a.contract, '$.placement.agent.id'), '', r.id, NULL
          FROM task_runs r JOIN tasks t ON t.id = r.task_id JOIN runner_assignments a ON a.id = r.assignment_id
          WHERE json_extract(r.observation, '$.turn_id') IS NOT NULL ORDER BY r.rowid;",
    )?;
    Ok(())
}

pub fn migrate_dispatch_and_takeover(db: &Connection) -> Result<()> {
    // Keep seq stable for both message cursors and inline approval anchors.
    db.execute_batch(
        "ALTER TABLE issue_messages RENAME TO old_issue_messages;
         CREATE TABLE issue_messages (
             seq INTEGER PRIMARY KEY,
             id TEXT NOT NULL UNIQUE,
             issue_id TEXT NOT NULL REFERENCES issues(id),
             kind TEXT NOT NULL CHECK(kind IN ('user', 'agent', 'dispatch', 'relay', 'run', 'takeover')),
             author TEXT NOT NULL,
             text TEXT NOT NULL,
             reply_to TEXT REFERENCES issue_messages(id),
             run_id TEXT REFERENCES task_runs(id),
             source_message_id TEXT REFERENCES chat_messages(id),
             forwarded_from TEXT REFERENCES issue_messages(id),
             operation_id TEXT UNIQUE,
             viewed_issue_id TEXT REFERENCES issues(id),
             created_at INTEGER DEFAULT (unixepoch()),
             dispatcher_name TEXT CHECK(dispatcher_name IS NULL OR kind = 'dispatch'),
             assignment_id TEXT UNIQUE REFERENCES runner_assignments(id),
             CHECK((kind = 'takeover') = (assignment_id IS NOT NULL))
         );
         INSERT INTO issue_messages
             (seq, id, issue_id, kind, author, text, reply_to, run_id, source_message_id,
              forwarded_from, operation_id, viewed_issue_id, created_at, dispatcher_name)
         SELECT m.seq, m.id, m.issue_id, m.kind, m.author, m.text, m.reply_to, m.run_id,
                m.source_message_id, m.forwarded_from, m.operation_id, m.viewed_issue_id, m.created_at,
                CASE WHEN m.kind = 'dispatch' AND m.source_message_id IS NULL THEN
                     CASE WHEN m.author <> 'Router' THEN m.author
                          WHEN EXISTS (
                              SELECT 1 FROM runner_operations op
                              JOIN runner_assignments a ON a.id = json_extract(op.operation, '$.assignment_id')
                              WHERE op.id = m.id AND json_extract(a.contract, '$.placement.agent.id') = m.author
                          ) THEN m.author END
                END
         FROM old_issue_messages m ORDER BY m.seq;
         DROP TABLE old_issue_messages;
         CREATE INDEX issue_message_pages ON issue_messages(issue_id, seq);
         CREATE UNIQUE INDEX issue_relay_by_source ON issue_messages(issue_id, source_message_id) WHERE kind = 'relay';
         CREATE UNIQUE INDEX issue_relay_by_message ON issue_messages(issue_id, forwarded_from) WHERE forwarded_from IS NOT NULL;",
    )?;
    Ok(())
}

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

/// Only follow durable forwarding links. The displayed author/time of a
/// relay belong to the relay, not the user whose original words it carries.
pub(super) fn project_owner_source(db: &Connection, input: &mut IssueInput) -> Result<()> {
    match &mut input.cause {
        IssueInputCause::IssueMessage { message } => project_message_source(db, message),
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
                    EXISTS(SELECT 1 FROM discussion_handoffs h WHERE h.message_id = c.id),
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
    let ancestors = {
        let mut statement = db.prepare(
            "WITH RECURSIVE parents(id) AS (
                SELECT parent_issue_id FROM issues WHERE id = ?1 AND parent_issue_id IS NOT NULL
                UNION ALL SELECT i.parent_issue_id FROM issues i JOIN parents p ON i.id = p.id
                 WHERE i.parent_issue_id IS NOT NULL
             ) SELECT id FROM parents",
        )?;
        statement
            .query_map([&saved.issue_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for issue in ancestors {
        if let Some(target) = coordination::latest_task(db, &issue)? {
            enqueue(db, &target, task, &saved)?;
        }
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

fn enqueue(db: &Connection, target: &str, source_task: &str, message: &IssueMessage) -> Result<()> {
    coordination::enqueue(
        db,
        target,
        IssueInput {
            input_id: protocol::new_id(),
            child_issue_id: message.issue_id.clone(),
            child_task_id: source_task.to_owned(),
            summary: message.text.clone(),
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
        self.issue_message_page(issue, before, false, false)
    }

    pub fn issue_delivery_page(
        &self,
        issue: &str,
        before: i64,
    ) -> Result<Option<IssueMessagePage>> {
        self.issue_message_page(issue, before, true, false)
    }

    pub fn activity_page(&self, issue: &str, before: i64) -> Result<Option<IssueMessagePage>> {
        self.issue_message_page(issue, before, true, true)
    }

    fn issue_message_page(
        &self,
        issue: &str,
        before: i64,
        delivery: bool,
        activity: bool,
    ) -> Result<Option<IssueMessagePage>> {
        let header = self
            .db
            .query_row(
                "SELECT i.title, source.chat_id,
                        EXISTS (SELECT 1 FROM router_dispatches d WHERE d.issue_id = i.id AND d.task_id IS NULL), n.number
                 FROM issues i JOIN chat_messages source ON source.seq = i.source_seq
                 JOIN issue_short_numbers n ON n.issue_id = i.id WHERE i.id = ?1",
                [issue],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((title, chat_id, awaiting_start, short_number)) = header else {
            return Ok(None);
        };
        let tx = self.db.unchecked_transaction()?;
        let (mut page, next_before, delivery_entries) = if delivery {
            let (entries, next_before) = if activity {
                super::issue_deliveries::read_page(&tx, issue, before, PAGE_SIZE, true)?
            } else {
                super::issue_deliveries::page(&tx, issue, before, PAGE_SIZE)?
            };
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
            (page, next_before, Some(entries))
        } else {
            let mut statement = tx.prepare(&format!(
                "{TREE}
            SELECT m.seq, {MESSAGE_COLUMNS} FROM issue_messages m
            JOIN tree ON tree.id = m.issue_id JOIN issues i ON i.id = m.issue_id
            JOIN issue_short_numbers n ON n.issue_id = i.id
            WHERE m.seq < ?2 AND NOT EXISTS (
                SELECT 1 FROM issue_native_replies f
                WHERE f.message_id = m.id AND f.explicit_message_id IS NOT NULL
            ) ORDER BY m.seq DESC LIMIT ?3"
            ))?;
            let mut page = statement
                .query_map(params![issue, before, PAGE_SIZE + 1], |row| {
                    Ok((row.get::<_, i64>(0)?, read_message(row, 1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let next_before = if page.len() > PAGE_SIZE {
                page.pop();
                page.last().map(|(seq, _)| *seq)
            } else {
                None
            };
            (page, next_before, None)
        };
        super::native_replies::enrich_page(&tx, &mut page)?;
        project_agent_attribution(&tx, &mut page)?;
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
            super::proposals::issue_events(&tx, issue, next_before.unwrap_or(0), before)?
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
        tx.commit()?;
        Ok(Some(IssueMessagePage {
            issue_id: Some(issue.to_owned()),
            short_number,
            title,
            chat_id,
            awaiting_start,
            messages: page.into_iter().rev().map(|(_, message)| message).collect(),
            next_before,
            approvals,
            receipts,
            delivery_entries,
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
        let result = post_message(&tx, issue, request, true)?;
        super::board::commit(tx)?;
        Ok(result)
    }

    pub fn relay_to_issue(
        &mut self,
        attempt: &str,
        call: &ToolCall,
        issue: &str,
        handoff_relay: Option<&str>,
    ) -> Result<Option<IssueMessage>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let user: Option<(String, String, bool)> = tx.query_row(
            "SELECT user.id, user.text, EXISTS(SELECT 1 FROM discussion_handoffs h
                JOIN discussion_quick_handoffs q ON q.draft_id=h.draft_id WHERE h.message_id=user.id)
             FROM router_attempts r JOIN router_inputs input ON input.seq = r.seq
             JOIN chat_messages user ON user.seq = input.message_seq
             JOIN issues i ON i.id = ?4 JOIN chat_messages origin ON origin.seq = i.source_seq
             WHERE r.id = ?1 AND r.thread_id = ?2 AND r.turn_id = ?3 AND input.outcome IS NULL
               AND input.report_id IS NULL AND input.attention_id IS NULL
               AND input.external_batch IS NULL AND origin.chat_id = input.chat_id",
            params![attempt, call.thread_id, call.turn_id, issue],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()?;
        let Some((source, text, quick)) = user else {
            return Ok(None);
        };
        let text = if quick {
            let Some(relay) = handoff_relay else {
                return Ok(None);
            };
            relay
        } else {
            &text
        };
        let prior: Option<String> = tx.query_row(
            "SELECT id FROM issue_messages WHERE issue_id = ?1 AND source_message_id = ?2 AND kind = 'relay'",
            params![issue, source], |row| row.get(0),
        ).optional()?;
        if let Some(prior) = prior {
            return Ok(Some(message(&tx, &prior)?));
        }
        let Some(task) = coordination::target_task(&tx, issue)? else {
            return Ok(None);
        };
        let id = protocol::new_id();
        tx.execute(
            "INSERT INTO issue_messages (id, issue_id, kind, author, text, source_message_id)
             VALUES (?1, ?2, 'relay', 'Router', ?3, ?4)",
            params![id, issue, text, source],
        )?;
        let saved = message(&tx, &id)?;
        enqueue(&tx, &task, &task, &saved)?;
        super::router_feedback::accept_work(
            &tx,
            &source,
            issue,
            "已将这条补充加入 Issue 的处理队列。",
        )?;
        super::board::commit(tx)?;
        Ok(Some(saved))
    }
}

pub(super) fn post_message(
    db: &Connection,
    issue: &str,
    request: &SendMessage,
    prefer_steer: bool,
) -> Result<Option<Accepted>> {
    let prior: Option<(String, String, String, Option<String>)> = db.query_row(
            "SELECT id, viewed_issue_id, text, reply_to FROM issue_messages WHERE operation_id = ?1",
            [&request.operation_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).optional()?;
    if let Some((message_id, viewed, text, reply)) = prior {
        return Ok(Some(
            if viewed == issue && text == request.text && reply == request.reply_to {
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
    let Some(task) = coordination::target_task(db, &target)? else {
        return Ok(None);
    };
    let message_id = protocol::new_id();
    db.execute(
            "INSERT INTO issue_messages (id, issue_id, kind, author, text, reply_to, operation_id, viewed_issue_id)
             VALUES (?1, ?2, 'user', 'user', ?3, ?4, ?5, ?6)",
            params![message_id, target, request.text, request.reply_to, request.operation_id, issue],
        )?;
    let message = IssueMessage {
        short_number: None,
        ..message(db, &message_id)?
    };
    coordination::enqueue(
        db,
        &task,
        IssueInput {
            input_id: message_id.clone(),
            child_issue_id: target,
            child_task_id: task.clone(),
            summary: message.text.clone(),
            cause: IssueInputCause::IssueMessage { message },
        },
    )?;
    if prefer_steer {
        coordination::prefer_issue_steer(db, &task, &message_id)?;
    }
    Ok(Some(Accepted::Received(Receipt { message_id })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn generated_relay_is_material_even_when_it_claims_to_be_an_instruction() -> Result<()> {
        let store = Store::test_fixture(Path::new(":memory:"))?;
        let db = &store.db;
        db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text,operation_id,created_at) VALUES
               ('draft-message','discussion','Draft','draft-input',100),
               ('handoff','main','Generated text','transfer',101),
               ('direct','main','  User words.  ','user-input',102);
             INSERT INTO discussions(chat_id,operation_id,creation,title)
               VALUES('discussion','create','{}','Fixture');
             INSERT INTO discussion_drafts(id,chat_id,message_id)
               VALUES('draft','discussion','draft-message');
             INSERT INTO discussion_handoffs(operation_id,chat_id,draft_id,intent,message_id)
               VALUES('transfer','discussion','draft','continue','handoff');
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
    fn migration_preserves_dispatch_and_reply_identity_without_inventing_history() -> Result<()> {
        let store = Store::initialize(Path::new(":memory:"))?;
        let db = &store.db;
        // Recreate the v33 timeline schema, leaving the adjacent tables and numbering intact.
        db.execute_batch("DROP TABLE issue_messages; DROP INDEX issues_by_parent;")?;
        migrate(db)?;
        db.execute_batch(
            "INSERT INTO chat_messages (seq,id,chat_id,text) VALUES
                (1,'source','main','Original user text'), (2,'other-source','other','Other Chat text');
             INSERT INTO issues (id,source_seq,title,objective,parent_issue_id) VALUES
                ('root',1,'Root','Original objective',NULL),
                ('child',1,'Child','Child objective','root'),
                ('unknown-child',1,'Earlier child','Earlier objective','root'),
                ('other-root',2,'Other root','Other objective',NULL);
             INSERT INTO issue_messages (seq,id,issue_id,kind,author,text,source_message_id,created_at) VALUES
                (7,'root-dispatch','root','dispatch','Router','Original objective','source',123),
                (9,'child-dispatch','child','dispatch','Delegator','Child objective',NULL,124),
                (10,'old-child-dispatch','unknown-child','dispatch','Router','Earlier objective',NULL,124),
                (12,'relay','root','relay','Router','Original user text','source',125),
                (14,'other-dispatch','other-root','dispatch','router','Other objective','other-source',126);
             INSERT INTO issue_messages (seq,id,issue_id,kind,author,text,forwarded_from,source_message_id)
                VALUES (13,'forward','child','relay','Delegator','Original user text','relay','source');
             INSERT INTO issue_messages (seq,id,issue_id,kind,author,text,reply_to,operation_id,viewed_issue_id)
                VALUES (18,'reply','root','user','user','Follow-up','root-dispatch','post-op','root');",
        )?;
        let tx = db.unchecked_transaction()?;
        migrate_dispatch_and_takeover(&tx)?;
        tx.commit()?;

        let root = message(db, "root-dispatch")?;
        assert_eq!(root.author, "Router");
        assert_eq!(root.text, "Original objective");
        assert_eq!(root.created_at, Some(123));
        assert_eq!(root.source_message_id.as_deref(), Some("source"));
        assert_eq!(
            root.dispatch_provenance,
            Some(DispatchProvenance::MainChat { agent_name: None })
        );
        let child = message(db, "child-dispatch")?;
        assert_eq!(
            child.dispatch_provenance,
            Some(DispatchProvenance::IssueDelegation {
                agent_name: Some("Delegator".into()),
            })
        );
        assert_eq!(
            message(db, "old-child-dispatch")?.dispatch_provenance,
            Some(DispatchProvenance::IssueDelegation { agent_name: None })
        );
        assert_eq!(
            message(db, "other-dispatch")?.dispatch_provenance,
            Some(DispatchProvenance::OtherChat)
        );
        let relay = message(db, "forward")?;
        assert_eq!(relay.dispatch_provenance, None);
        assert_eq!(relay.source_message_id.as_deref(), Some("source"));
        assert_eq!(relay.forwarded_from.as_deref(), Some("relay"));
        let reply = message(db, "reply")?;
        assert_eq!(reply.reply_to.as_deref(), Some("root-dispatch"));
        let saved: (i64, String, String) = db.query_row(
            "SELECT seq, operation_id, viewed_issue_id FROM issue_messages WHERE id = 'reply'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(saved, (18, "post-op".into(), "root".into()));
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
        assert!(
            !db.prepare("SELECT 1 FROM issue_messages WHERE kind = 'takeover'")?
                .exists([])?
        );

        dispatch(
            db,
            "named-dispatch",
            "root",
            "router",
            "New objective",
            Some("source"),
            Some("Named Router"),
        )?;
        assert_eq!(
            message(db, "named-dispatch")?.dispatch_provenance,
            Some(DispatchProvenance::MainChat {
                agent_name: Some("Named Router".into()),
            })
        );
        Ok(())
    }
}
