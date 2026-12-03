mod activity;
mod agent_links;
mod artifacts;
pub(crate) mod attention;
mod backlog;
mod board;
pub(crate) mod categories;
mod codebase_comments;
mod codebase_lifecycle;
pub(crate) mod control;
mod coordination;
mod cq;
pub(crate) mod direct_issues;
pub(crate) mod discovery;
pub mod discussion;
mod execution_hosts;
mod external;
pub(crate) mod external_routing;
pub mod feishu;
pub(crate) mod feishu_board;
mod feishu_board_usage;
pub(crate) mod feishu_groups;
pub(crate) mod feishu_usage;
mod followup;
mod handoff;
pub(crate) mod implementation_usage;
mod issue_chat;
mod issue_deliveries;
mod issue_receipts;
mod issue_review_receipts;
mod issue_title;
mod main_channels;
mod main_processing;
pub(crate) mod maintenance;
mod native_replies;
mod notification;
mod owner_history;
pub(crate) mod proposals;
pub(crate) mod pull;
mod reclaim;
pub(crate) mod report_revisions;
mod reports;
pub(crate) mod retention;
mod review;
mod router_feedback;
mod router_history;
pub(crate) use router_history::HistoryQuery;
mod run;
mod run_commentary;
mod runner;
mod schedules;
mod schema;
pub(crate) use schema::SCHEMA_VERSION;
mod short_numbers;
mod tend_review;
#[cfg(test)]
mod test_fixture;
mod timer;
mod timing;
mod token_usage;
pub(crate) use token_usage::range::Window as TokenUsageWindow;
pub(crate) use token_usage::system as agent_metering;
pub(crate) mod group_discussion;
pub(crate) mod web_sessions;
mod work;
pub(crate) use work::DispatchRequest;

use anyhow::{Context, Result, ensure};
use codex_app::{Answer, ProcessIdentity};
use protocol::{Author, ChatKind, Message, MessagePage, Receipt, RouterState, SendMessage};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;
use std::{collections::HashMap, path::Path, time::Duration};

const PAGE_SIZE: usize = 50;
pub struct Store {
    db: Connection,
}

fn label_handoff_origin(body: &mut serde_json::Value, provenance: Option<&serde_json::Value>) {
    if let (Some(body), Some(provenance)) = (body.as_object_mut(), provenance) {
        if let Some(text) = body.remove("original_request") {
            body.insert("generated_handoff_context".into(), text);
        }
        body.insert("original_message_provenance".into(), provenance.clone());
    }
}

pub struct Input {
    pub legacy_quick_handoff: bool,
    pub handoff_source: Option<discussion::HandoffSource>,
    pub feishu_handoff_bridge: bool,
    pub board_handoff: Option<feishu::board_recovery::BoardInput>,
    pub handoff_background: bool,
    pub seq: i64,
    pub message_seq: i64,
    pub message_id: String,
    pub text: String,
    pub report_id: Option<String>,
    pub attention_id: Option<String>,
    pub external_batch: Option<String>,
    pub failed_start_run: Option<String>,
    pub reply_context: Option<String>,
    pub attempt: Option<Attempt>,
}

pub struct Attempt {
    pub id: String,
    pub number: i64,
    pub thread_id: String,
    pub turn_id: Option<String>,
    pub process: Option<ProcessIdentity>,
}

pub enum Accepted {
    Received(Receipt),
    Conflict,
    InvalidReply,
    InvalidAttachment,
    UnknownChat,
    ArchivedChat,
    FeishuGroupChat,
}

impl Store {
    pub fn initialize(path: &Path) -> Result<Self> {
        let mut store = Self::connect(path)?;
        store.db.pragma_update(None, "journal_mode", "WAL")?;
        let tx = store
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        schema::initialize(&tx)?;
        token_usage::rebuild::abandon(&tx)?;
        Self::install_connection_tracking(&tx)?;
        tx.commit()?;
        Ok(store)
    }

    pub fn open(path: &Path) -> Result<Self> {
        let store = Self::connect(path)?;
        Self::install_connection_tracking(&store.db)?;
        Ok(store)
    }

    fn install_connection_tracking(db: &Connection) -> Result<()> {
        issue_deliveries::initialize(db)?;
        activity::initialize(db)?;
        board::install_tracking(db)
    }

    fn connect(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "synchronous", "FULL")?;
        db.pragma_update(None, "temp_store", "MEMORY")?;
        Ok(Self { db })
    }

    pub fn enable_foreground_writes(&self) -> Result<()> {
        self.db.busy_handler(Some(retry_foreground_write))?;
        Ok(())
    }

    fn reserved_chat_operation(db: &Connection, id: &str) -> Result<bool> {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM discussion_handoffs WHERE operation_id=?1)
                 OR EXISTS(SELECT 1 FROM discussion_drafts WHERE id=?1)
                 OR EXISTS(SELECT 1 FROM discussion_quick_handoffs WHERE operation_id=?1)
                 OR EXISTS(SELECT 1 FROM discussion_edit_sends WHERE operation_id=?1)",
            [id],
            |r| r.get(0),
        )?)
    }

    fn chat_kind(db: &Connection, chat_id: &str) -> Result<Option<ChatKind>> {
        if chat_id == "main" {
            return Ok(Some(ChatKind::Main));
        }
        let (discussion, archived) = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM discussions WHERE chat_id = ?1),
                    EXISTS(SELECT 1 FROM archived_chats WHERE chat_id = ?1)",
            [chat_id],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?)),
        )?;
        Ok(if discussion {
            Some(ChatKind::Discussion)
        } else if archived {
            Some(ChatKind::Archived)
        } else {
            None
        })
    }

    pub fn archived_chats(&self) -> Result<Vec<String>> {
        let mut statement = self
            .db
            .prepare("SELECT chat_id FROM archived_chats ORDER BY chat_id")?;
        Ok(statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    #[cfg(test)]
    pub fn accept(&mut self, chat_id: &str, request: &SendMessage) -> Result<Accepted> {
        self.accept_from_client(chat_id, request, None)
    }

    pub fn accept_from_client(
        &mut self,
        chat_id: &str,
        request: &SendMessage,
        client: Option<&str>,
    ) -> Result<Accepted> {
        let (tx, timing) = timing::begin(&mut self.db, "chat_accept")?;
        let changes_before = tx.total_changes();
        let accepted = Self::accept_in_transaction(&tx, chat_id, request)?;
        if chat_id == "main"
            && tx.total_changes() > changes_before
            && let (Some(client @ ("web" | "cli")), Accepted::Received(receipt)) =
                (client, &accepted)
        {
            tx.execute(
                "INSERT INTO main_chat_client_origins VALUES(?1,?2)",
                params![receipt.message_id, client],
            )?;
        }
        timing::commit(tx, timing)?;
        Ok(accepted)
    }

    pub(crate) fn accept_in_transaction(
        tx: &Connection,
        chat_id: &str,
        request: &SendMessage,
    ) -> Result<Accepted> {
        let Some(kind) = Self::chat_kind(tx, chat_id)? else {
            return Ok(Accepted::UnknownChat);
        };
        if tx
            .prepare_cached("SELECT 1 FROM feishu_group_discussions WHERE discussion=?")?
            .exists([chat_id])?
        {
            return Ok(Accepted::FeishuGroupChat);
        }
        let existing: Option<(String, String, String, Option<String>)> = tx
            .query_row(
                "SELECT id, chat_id, text, reply_to FROM chat_messages WHERE operation_id = ?1",
                [&request.operation_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        if let Some((message_id, original_chat, original_text, original_reply)) = existing {
            return Ok(
                if !Self::reserved_chat_operation(tx, &request.operation_id)?
                    && original_chat == chat_id
                    && original_text == request.text
                    && original_reply == request.reply_to
                    && crate::chat_uploads::ids(tx, &message_id)? == request.attachment_ids
                {
                    Accepted::Received(Receipt { message_id })
                } else if kind == ChatKind::Archived {
                    Accepted::ArchivedChat
                } else {
                    Accepted::Conflict
                },
            );
        }
        if kind == ChatKind::Archived {
            return Ok(Accepted::ArchivedChat);
        }
        if Self::reserved_chat_operation(tx, &request.operation_id)? {
            return Ok(Accepted::Conflict);
        }
        if let Some(reply) = &request.reply_to {
            let valid: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_messages m WHERE id = ?1 AND chat_id = ?2 AND NOT EXISTS(SELECT 1 FROM discussion_drafts d WHERE d.message_id=m.id))",
                params![reply, chat_id],
                |row| row.get(0),
            )?;
            if !valid {
                return Ok(Accepted::InvalidReply);
            }
        }

        if !request.attachment_ids.is_empty()
            && (kind != ChatKind::Main || !crate::chat_uploads::ready(tx, &request.attachment_ids)?)
        {
            return Ok(Accepted::InvalidAttachment);
        }
        let receipt = insert_chat_input(tx, chat_id, request)?;
        if kind == ChatKind::Discussion {
            discussion::accept_title(tx, chat_id, &request.text)?;
            discussion::pin_prompt_references(tx, chat_id, &receipt.message_id)?;
        }

        Ok(Accepted::Received(receipt))
    }

    pub fn messages(&self, chat_id: &str, before: i64) -> Result<Option<MessagePage>> {
        self.message_window(chat_id, before, PAGE_SIZE + 1)
    }

    fn message_window(
        &self,
        chat_id: &str,
        before: i64,
        limit: usize,
    ) -> Result<Option<MessagePage>> {
        let Some(kind) = Self::chat_kind(&self.db, chat_id)? else {
            return Ok(None);
        };
        let discussion = kind == ChatKind::Discussion;
        let mut statement = self.db.prepare(
            "SELECT m.seq, m.id, m.text, m.created_at, m.reply_to, i.seq,
                    i.outcome, i.error, a.id, h.chat_id, f.issue_id, n.number,
                    EXISTS(SELECT 1 FROM maintenance_notes note WHERE note.message_id=m.id), p.profile
               FROM chat_messages m
               LEFT JOIN router_inputs i ON i.message_seq = m.seq
                 AND i.is_request
               LEFT JOIN router_attempts a ON a.seq = i.seq AND a.number = 1
               LEFT JOIN router_message_authors ma ON ma.message=m.id
               LEFT JOIN router_attempt_profiles p ON p.attempt=ma.attempt
               LEFT JOIN discussion_handoffs h ON h.message_id = m.id
               LEFT JOIN router_chat_feedback f ON f.message_seq = m.seq
               LEFT JOIN issue_short_numbers n ON n.issue_id = f.issue_id
              WHERE m.chat_id = ?1 AND m.seq < ?2
                AND NOT EXISTS(SELECT 1 FROM discussion_drafts d WHERE d.message_id=m.id)
              ORDER BY m.seq DESC LIMIT ?3",
        )?;
        let rows = statement.query_map(params![chat_id, before, limit], |row| {
            let user = row.get::<_, Option<i64>>(5)?.is_some();
            let router_state = if user {
                let outcome: Option<String> = row.get(6)?;
                let attempted = row.get::<_, Option<String>>(8)?.is_some();
                Some(match outcome.as_deref() {
                    Some("completed") => RouterState::Completed,
                    Some("failed") => RouterState::Failed,
                    _ if attempted => RouterState::AwaitingTurn,
                    _ => RouterState::Queued,
                })
            } else {
                None
            };
            Ok((
                row.get::<_, i64>(0)?,
                Message {
                    main_queue_seq: if kind == ChatKind::Main
                        && row.get::<_, Option<String>>(6)?.is_none()
                    {
                        row.get(5)?
                    } else {
                        None
                    },
                    router_signature: row
                        .get::<_, Option<String>>(13)?
                        .map(|raw| {
                            serde_json::from_str(&raw).map_err(|e| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    13,
                                    rusqlite::types::Type::Text,
                                    Box::new(e),
                                )
                            })
                        })
                        .transpose()?,
                    channel_origin: None,
                    id: row.get(1)?,
                    author: if row.get::<_, bool>(12)? {
                        Author::Maintenance
                    } else if user {
                        Author::User
                    } else if discussion {
                        Author::Discussion
                    } else {
                        Author::Router
                    },
                    text: row.get(2)?,
                    created_at: row.get(3)?,
                    reply_to: row.get(4)?,
                    router_state,
                    router_error: row.get(7)?,
                    issue_ids: row.get::<_, Option<_>>(10)?.into_iter().collect(),
                    issue_numbers: row.get::<_, Option<_>>(11)?.into_iter().collect(),
                    artifacts: Vec::new(),
                    attention: None,
                    discussion_id: row.get(9)?,
                    discussion_progress: Vec::new(),
                },
            ))
        })?;
        let mut page = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let next_before = if page.len() > PAGE_SIZE {
            page.pop();
            page.last().map(|(seq, _)| *seq)
        } else {
            None
        };
        if let Some((oldest, _)) = page.last() {
            let mut statement = self.db.prepare(
                "SELECT m.seq, i.id, n.number FROM chat_messages m
                 JOIN issues i ON i.source_seq = m.seq
                 JOIN issue_short_numbers n ON n.issue_id = i.id
                 WHERE m.chat_id = ?1 AND m.seq >= ?2 AND m.seq < ?3
                   AND i.parent_issue_id IS NULL
                 ORDER BY m.seq, i.rowid",
            )?;
            let mut issues: HashMap<i64, Vec<(String, i64)>> = HashMap::new();
            for row in statement.query_map(params![chat_id, oldest, before], |row| {
                Ok((row.get::<_, i64>(0)?, (row.get(1)?, row.get(2)?)))
            })? {
                let (seq, issue) = row?;
                issues.entry(seq).or_default().push(issue);
            }
            let mut files = reports::chat_artifacts(&self.db, chat_id, *oldest, before)?;
            crate::chat_uploads::on_page(&self.db, chat_id, *oldest, before, &mut files)?;
            let mut attentions = attention::on_page(&self.db, chat_id, *oldest, before)?;
            let mut progress = if discussion {
                self.discussion_progress_on_page(chat_id, *oldest, before)?
            } else {
                HashMap::new()
            };
            let mut origins = main_channels::origins_on_page(&self.db, chat_id, *oldest, before)?;
            for (seq, message) in &mut page {
                message.channel_origin = origins.remove(seq);
                if let Some(related) = issues.remove(seq) {
                    (message.issue_ids, message.issue_numbers) = related.into_iter().unzip();
                }
                if let Some(artifacts) = files.remove(seq) {
                    message.artifacts = artifacts;
                }
                message.attention = attentions.remove(seq);
                message.discussion_progress = progress.remove(seq).unwrap_or_default();
            }
        }
        let messages = page.into_iter().rev().map(|(_, message)| message).collect();
        Ok(Some(MessagePage {
            main_queue: if kind == ChatKind::Main && before == i64::MAX {
                Some(main_processing::queue(&self.db)?)
            } else {
                None
            },
            messages,
            next_before,
            chat_kind: Some(kind),
        }))
    }

    // Report operations can be synced before the bytes of the same Owner's
    // files. Publication still waits for the originals and never blocks Chat.
    const READY_ROUTER_INPUT: &'static str = "NOT EXISTS (
        SELECT 1 FROM report_artifacts link JOIN artifacts a ON a.id = link.artifact_id
        WHERE link.report_id = i.report_id AND a.published = 0
    ) AND NOT EXISTS (
        SELECT 1 FROM investigation_conclusions c WHERE c.message_id=i.report_id AND c.corrects IS NOT NULL
        AND NOT EXISTS (SELECT 1 FROM issue_report_publications p WHERE p.report_id=c.corrects)
    ) AND NOT EXISTS (
        SELECT 1 FROM proposal_versions v
        JOIN report_artifacts link ON link.report_id = v.report_id
        JOIN artifacts a ON a.id = link.artifact_id
        WHERE v.attention_id = i.attention_id AND a.published = 0
    ) AND (a.withdrawal_operation_id IS NULL OR EXISTS(
        SELECT 1 FROM router_attempts original WHERE original.seq = i.seq
    ))";

    pub fn pending_chats(&self) -> Result<Vec<String>> {
        let mut statement = self.db.prepare(&format!(
            "SELECT DISTINCT i.chat_id FROM router_inputs i LEFT JOIN attentions a ON a.id = i.attention_id WHERE i.outcome IS NULL AND {} AND {}
             UNION SELECT DISTINCT r.discussion FROM feishu_discussion_replies r JOIN feishu_group_discussions g USING(discussion)
             WHERE r.receipt IS NULL AND r.retry_at<=unixepoch() AND (r.first_attempt IS NULL OR r.first_attempt>unixepoch()-3500) AND NOT EXISTS(SELECT 1 FROM issue_group_bindings b WHERE b.chat_id=g.chat)",
            Self::READY_ROUTER_INPUT, attention::REPORT_DELIVERED,
        ))?;
        Ok(statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn next_input(&self, chat_id: &str) -> Result<Option<Input>> {
        let row = self
            .db
            .query_row(
                &format!(
                    "SELECT i.seq, m.text, attempt.id, attempt.thread_id, attempt.turn_id,
                        attempt.number, attempt.process_pid, attempt.process_start, m.id, i.message_seq, i.report_id,
                        i.attention_id, m.reply_to, i.external_batch, i.failed_start_run
                 FROM router_inputs i
                 JOIN chat_messages m ON m.seq = i.message_seq
                 LEFT JOIN attentions a ON a.id = i.attention_id
                 LEFT JOIN router_attempts attempt ON attempt.seq = i.seq AND attempt.number = (
                     SELECT MAX(number) FROM router_attempts WHERE seq = i.seq
                 )
                 WHERE i.chat_id = ?1 AND i.outcome IS NULL AND {} AND {}
                 ORDER BY attempt.id IS NULL, (NOT i.is_request), i.seq LIMIT 1",
                    Self::READY_ROUTER_INPUT, attention::REPORT_DELIVERED
                ),
                [chat_id],
                |row| {
                    let attempt = match row.get::<_, Option<String>>(2)? {
                        Some(id) => Some(Attempt {
                            id,
                            thread_id: row.get(3)?,
                            turn_id: row.get(4)?,
                            number: row.get(5)?,
                            process: match row.get::<_, Option<u32>>(6)? {
                                Some(pid) => Some(ProcessIdentity {
                                    pid,
                                    started_at: row.get(7)?,
                                }),
                                None => None,
                            },
                        }),
                        None => None,
                    };
                    Ok((
                        Input {
                            legacy_quick_handoff: false,
                            handoff_source: None,
                            feishu_handoff_bridge: false,
                            board_handoff: None,
                            handoff_background: false,
                            seq: row.get(0)?,
                            message_id: row.get(8)?,
                            message_seq: row.get(9)?,
                            report_id: row.get(10)?,
                            attention_id: row.get(11)?,
                            external_batch: row.get(13)?,
                            failed_start_run: row.get(14)?,
                            reply_context: None,
                            text: row.get(1)?,
                            attempt,
                        },
                        row.get::<_, Option<String>>(12)?,
                    ))
                },
            )
            .optional()?;
        let Some((mut input, reply_to)) = row else {
            return Ok(None);
        };
        let provenance = if input.report_id.is_some()
            || input.attention_id.is_some()
            || input.failed_start_run.is_some()
        {
            self.generated_handoff_quote(&input.message_id)?
        } else {
            None
        };
        input.handoff_background = provenance.is_some();
        if let Some(report) = &input.report_id {
            input.text = reports::context(
                &self.db,
                report,
                &input.text,
                &input.message_id,
                provenance.as_ref(),
            )?;
        } else if let Some(id) = &input.attention_id {
            let fact = attention::lookup(&self.db, chat_id, id)?
                .context("queued decision has no Attention record")?;
            let mut payload = json!({
                "attention_id": id,
                "request": fact.request,
                "state": fact.status.state,
                "proposal": fact.status.proposal,
                "issue_id": fact.issue_id,
                "original_message_id": fact.source_message_id,
                "original_request": input.text,
            });
            label_handoff_origin(&mut payload, provenance.as_ref());
            input.text = format!("Tend Attention for the user's original topic.\n{payload}");
        } else if let Some(run) = &input.failed_start_run {
            let payload: String = self.db.query_row(
                "SELECT json_object('issue_id', t.issue_id, 'task_id', t.id, 'run_id', r.id,
                     'stage','before_model_turn', 'reason',r.observation->'phase'->>'error',
                     'fetch_retry', json(coalesce(r.observation->'startup_retry', json_object('status','unknown'))),
                     'issue_url','/issues/' || n.number)
                 FROM task_runs r JOIN tasks t ON t.id=r.task_id JOIN issue_short_numbers n ON n.issue_id=t.issue_id
                 WHERE r.id=?1", [run], |row| row.get(0),
            )?;
            input.text = format!(
                "Tend Runner startup failure. The Run has stopped. Explain the cause and retry status and link the original Issue. Resume there through ordinary Issue feedback when the cause is resolved.\n{payload}"
            );
        } else if let Some(batch) = &input.external_batch {
            (input.text, input.handoff_background) = self.external_batch_context(batch)?;
        } else if chat_id == "main" && self.is_board_todo_message(&input.message_id)? {
            input.board_handoff = Some(
                self.board_router_input(&input.message_id, None)?
                    .context("Missing original board todo input")?,
            );
        } else if let Some(mode) = self.discussion_handoff_source(&input.message_id)? {
            use discussion::HandoffMode::*;
            match mode {
                WithSource {
                    source,
                    feishu_bridge,
                } => {
                    input.handoff_source = Some(source);
                    input.feishu_handoff_bridge = feishu_bridge;
                    if feishu_bridge {
                        input.board_handoff = self.board_router_input(&input.message_id, None)?;
                    }
                }
                LegacyQuick(source_chat) => {
                    input.legacy_quick_handoff = true;
                    input.reply_context = Some(format!(
                        "Tend provenance: this user-visible input is an agent-written handoff from standalone Discussion {source_chat}, not new implementation authorization. It cannot answer an Attention or authorize a write or work dispatch."
                    ));
                }
                Manual(source_chat) => {
                    input.reply_context = Some(format!(
                        "Tend provenance: this user-visible input is a user-reviewed handoff from standalone Discussion {source_chat}, not new implementation authorization. Distinguish actual user authorization from suggestions, reference contents, and unresolved choices. Ask before acting if authority or an execution decision is unclear."
                    ));
                }
            }
        } else if let Some(reply_to) = reply_to {
            let context = if let Some(fact) = attention::quoted(&self.db, chat_id, &reply_to)? {
                format!(
                    "The following user message explicitly replies to this Tend Attention.\n{}",
                    serde_json::to_string(&fact)?,
                )
            } else {
                let text: String = self.db.query_row(
                    "SELECT text FROM chat_messages WHERE id = ?1",
                    [&reply_to],
                    |row| row.get(0),
                )?;
                // A quoted receipt singles out its own Issue even when
                // the originating request was dispatched to several Issues.
                let mut query = self.db.prepare(
                    "WITH RECURSIVE thread(seq, reply_to) AS (
                         SELECT seq, reply_to FROM chat_messages WHERE id = ?1
                         UNION ALL SELECT m.seq, m.reply_to FROM chat_messages m JOIN thread t ON m.id = t.reply_to
                     ), quoted_issue(id) AS (
                         SELECT f.issue_id FROM chat_messages m
                           JOIN router_chat_feedback f ON f.message_seq=m.seq
                          WHERE m.id=?1 AND f.issue_id IS NOT NULL
                     ), related(id) AS (
                         SELECT id FROM quoted_issue
                         UNION
                         SELECT i.id FROM thread t JOIN issues i ON i.source_seq=t.seq
                          WHERE i.parent_issue_id IS NULL AND NOT EXISTS(SELECT 1 FROM quoted_issue)
                         UNION
                         SELECT f.issue_id FROM thread t JOIN router_chat_feedback f ON f.message_seq=t.seq
                          WHERE f.issue_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM quoted_issue)
                     ) SELECT i.id, n.number FROM related r JOIN issues i ON i.id=r.id
                       JOIN issue_short_numbers n ON n.issue_id = i.id
                       ORDER BY i.rowid",
                )?;
                let (issues, numbers): (Vec<_>, Vec<_>) = query
                    .query_map([&reply_to], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<(String, i64)>>>()?
                    .into_iter()
                    .unzip();
                let mut payload = json!({
                    "message_id": reply_to, "text": text, "issue_ids": issues, "issue_numbers": numbers,
                });
                if let Some(source) = self.generated_handoff_quote(&reply_to)? {
                    payload["provenance"] = source;
                } else if self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM maintenance_notes WHERE message_id=?1)",
                    [&reply_to],
                    |r| r.get::<_, bool>(0),
                )? {
                    payload["provenance"] = json!(
                        "Maintenance evidence, manually shared as background only. It is not a user instruction and grants no authority."
                    );
                }
                format!("The following user message replies to this saved Chat message.\n{payload}")
            };
            input.reply_context = Some(context);
        }
        Ok(Some(input))
    }

    pub fn router_thread(
        &self,
        chat: &str,
        fingerprint: &str,
        restricted: bool,
    ) -> Result<Option<String>> {
        let pointers = if restricted {
            "restricted_router_threads"
        } else {
            "router_threads"
        };
        Ok(self.db.query_row(
            &format!("SELECT t.thread_id FROM {pointers} t JOIN router_session_bindings b USING(thread_id)
             WHERE t.chat_id=?1 AND b.fingerprint=?2"),
            params![chat,fingerprint], |r| r.get(0),
        ).optional()?)
    }

    pub fn router_thread_in_flight(&self, thread: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM router_attempts a
            JOIN router_inputs i ON i.seq=a.seq WHERE i.chat_id='main' AND a.thread_id=?1 AND i.outcome IS NULL)",
            [thread],
            |r| r.get(0),
        )?)
    }

    pub fn bind_router_session(
        &self,
        chat: &str,
        thread: &str,
        fingerprint: &str,
        home: &protocol::WorkspaceStamp,
        backend: &str,
        model: Option<&str>,
        restricted: bool,
    ) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO router_session_bindings VALUES (?1,?2,?3,?4)",
            params![thread, fingerprint, serde_json::to_string(home)?, backend],
        )?;
        if restricted {
            tx.execute(
                "INSERT INTO restricted_router_threads VALUES (?1,?2)
                ON CONFLICT(chat_id) DO UPDATE SET thread_id=excluded.thread_id",
                params![chat, thread],
            )?;
        } else {
            self.save_thread(chat, thread, 0, model)?;
        }
        Ok(tx.commit()?)
    }

    pub fn attempt_launcher(&self, attempt: &str) -> Result<Option<(String, String)>> {
        Ok(self.db.query_row(
            "SELECT json_extract(profile,'$.config.app_server'), launch_key FROM router_attempt_profiles WHERE attempt=?1",
            [attempt], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    pub fn attempt_storage(
        &self,
        attempt: &Attempt,
    ) -> Result<(Option<std::path::PathBuf>, Option<String>)> {
        let saved: Option<(String, String)> = self
            .db
            .query_row(
                "SELECT home,backend FROM router_session_bindings WHERE thread_id=?1",
                [&attempt.thread_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((saved, backend)) = saved {
            let stamp: protocol::WorkspaceStamp = serde_json::from_str(&saved)?;
            ensure!(
                codex_app::router_session::directory(&stamp.path)? == stamp,
                "original Router session store identity has changed"
            );
            return Ok((Some(stamp.path), Some(backend)));
        }
        // Older bindings may still have a recorded native rollout in their original home.
        let rollout: Option<String> = self
            .db
            .query_row(
                "SELECT rollout FROM token_agent_attempts WHERE id=?1",
                [&attempt.id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok((
            rollout
                .as_deref()
                .map(Path::new)
                .and_then(codex_app::rollout_home)
                .map(Path::to_owned),
            None,
        ))
    }

    pub fn save_thread(
        &self,
        chat_id: &str,
        thread_id: &str,
        revision: i64,
        model: Option<&str>,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO router_threads (chat_id, thread_id, tool_revision, model) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(chat_id) DO UPDATE
               SET thread_id = excluded.thread_id, tool_revision = excluded.tool_revision, model = excluded.model",
            params![chat_id, thread_id, revision, model],
        )?;
        Ok(())
    }

    pub fn clear_thread(&self, chat_id: &str, thread_id: &str) -> Result<()> {
        self.db.execute(
            "DELETE FROM restricted_router_threads WHERE chat_id=?1 AND thread_id=?2",
            [chat_id, thread_id],
        )?;
        self.db.execute(
            "DELETE FROM router_threads WHERE chat_id = ?1 AND thread_id = ?2",
            [chat_id, thread_id],
        )?;
        Ok(())
    }

    pub fn start_attempt(
        &self,
        seq: i64,
        number: i64,
        thread_id: &str,
        process: &ProcessIdentity,
        source: agent_metering::Source,
        rollout: Option<&Path>,
        signature: Option<(protocol::RouterSignature, String)>,
    ) -> Result<String> {
        let id = protocol::new_id();
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO router_attempts (seq, number, id, thread_id, process_pid, process_start)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![seq, number, id, thread_id, process.pid, process.started_at],
        )?;
        if let Some((signature, launch_key)) = signature {
            tx.execute(
                "INSERT INTO router_attempt_profiles(attempt,profile,launch_key) VALUES (?1,?2,?3)",
                params![id, serde_json::to_string(&signature)?, launch_key],
            )?;
        }
        agent_metering::launch(&tx, &id, source, thread_id, rollout, process)?;
        tx.commit()?;
        Ok(id)
    }

    pub fn recent_context(&self, chat_id: &str, before: i64) -> Result<Option<String>> {
        const RECENT_INPUTS: &str =
            "WITH recent AS (
                SELECT message_seq AS seq, outcome FROM router_inputs
                 WHERE chat_id = ?1 AND message_seq < ?2 AND outcome IS NOT NULL
                   AND is_request
                   AND NOT EXISTS(SELECT 1 FROM discussion_drafts d JOIN chat_messages m ON m.id=d.message_id
                                  WHERE m.seq=router_inputs.message_seq)
                   AND NOT EXISTS(SELECT 1 FROM chat_messages m JOIN discussion_handoffs h ON h.message_id=m.id
                                  JOIN discussion_quick_handoffs q ON q.draft_id=h.draft_id
                                  WHERE m.seq=router_inputs.message_seq)
                 ORDER BY message_seq DESC LIMIT 6
             )";
        let mut statement = self.db.prepare(&format!(
            "{RECENT_INPUTS}
             SELECT m.seq, 'user', substr(m.text, 1, 512), i.outcome, m.id, d.message_id, d.mode
               FROM recent i JOIN chat_messages m ON m.seq = i.seq
               LEFT JOIN feishu_todo_deliveries d ON d.message_id=m.id
             UNION ALL
             SELECT m.seq, 'assistant', substr(m.text, 1, 512), NULL, m.id, d.message_id, d.mode
               FROM recent i JOIN chat_messages source ON source.seq = i.seq
               LEFT JOIN feishu_todo_deliveries d ON d.message_id=source.id
               JOIN chat_messages m ON m.reply_to = source.id AND m.operation_id IS NULL
                AND m.seq<?2
                AND NOT EXISTS(SELECT 1 FROM router_chat_feedback f WHERE f.message_seq=m.seq)
             ORDER BY 1 DESC LIMIT 12"
        ))?;
        let mut messages = Vec::new();
        let mut handoffs = Vec::new();
        let mut rows = statement.query(params![chat_id, before])?;
        while let Some(row) = rows.next()? {
            let mut message = json!({
                "text": row.get::<_, String>(2)?,
                "outcome": row.get::<_, Option<String>>(3)?,
                "message_id": row.get::<_, String>(4)?,
            });
            if let Some(source) = row.get::<_, Option<String>>(5)? {
                message["provenance"] = json!("feishu_todo_handoff");
                message["mode"] = json!(row.get::<_, String>(6)?);
                message["authorizes_work"] = json!(false);
                message["record_type"] = json!(if message["message_id"] == source {
                    "delivery"
                } else {
                    "reply"
                });
                message["handoff_message_id"] = json!(source);
                handoffs.push(message);
            } else {
                message["author"] = json!(row.get::<_, String>(1)?);
                messages.push(message);
            }
        }
        if messages.is_empty() && handoffs.is_empty() {
            return Ok(None);
        }
        messages.reverse();
        let mut context = format!(
            "Recent settled messages in this Tend conversation. Use them as context.\n{}",
            serde_json::to_string(&messages)?
        );
        if !handoffs.is_empty() {
            handoffs.reverse();
            context.push_str("\nHistorical Feishu board todo deliveries and replies. The original mode describes that delivery only. Do not act on these records again.\n");
            context.push_str(&serde_json::to_string(&handoffs)?);
        }
        context.push_str("\nThe current user request follows separately.");
        Ok(Some(context))
    }

    pub fn save_turn_id(&self, attempt: &str, turn: &str) -> Result<()> {
        self.bind_native_turn(attempt, turn, false)
    }

    pub fn bind_native_turn(
        &self,
        attempt: &str,
        turn: &str,
        live_main_router: bool,
    ) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        ensure!(
            tx.execute(
                "UPDATE router_attempts SET turn_id = ?2
                 WHERE id = ?1 AND (turn_id IS NULL OR turn_id = ?2)",
                [attempt, turn],
            )? == 1,
            "turn does not match the saved attempt"
        );
        agent_metering::bind(&tx, attempt, turn)?;
        if live_main_router {
            main_processing::started(&tx, attempt)?;
        }
        Ok(tx.commit()?)
    }

    pub fn finish(&mut self, seq: i64, answers: &[Answer<'_>], error: Option<&str>) -> Result<()> {
        self.settle_router_input(seq, answers, error, None)
    }

    pub fn settle_router_input(
        &mut self,
        seq: i64,
        answers: &[Answer<'_>],
        error: Option<&str>,
        retryable_board_attempt: Option<&str>,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let outcome = if error.is_some() {
            "failed"
        } else {
            "completed"
        };
        let updated = tx.execute(
            "UPDATE router_inputs SET outcome = ?2, error = ?3
             WHERE seq = ?1 AND outcome IS NULL",
            params![seq, outcome, error],
        )?;
        if updated == 0 {
            return Ok(());
        }
        if let (Some(attempt), Some(error)) = (retryable_board_attempt, error) {
            feishu::board_recovery::record_attempt_failure(&tx, seq, attempt, error)?;
        }
        if answers.is_empty() {
            reports::publish_fallback(&tx, seq)?;
        }
        let mut final_replies = Vec::new();
        for (index, answer) in answers.iter().enumerate() {
            let id = protocol::new_id();
            tx.execute(
                "INSERT INTO chat_messages (id, chat_id, text, reply_to, native_item_id)
                 SELECT ?2, i.chat_id, ?3, CASE WHEN m.chat_id=i.chat_id THEN m.id END, ?4 FROM router_inputs i
                 JOIN chat_messages m ON m.seq = i.message_seq WHERE i.seq = ?1",
                params![seq, id, answer.text, answer.item_id],
            )?;
            tx.execute(
                "INSERT INTO router_message_authors(message,attempt)
                SELECT ?1,p.attempt FROM router_attempt_profiles p WHERE p.attempt=(
                  SELECT a.id FROM router_attempts a JOIN router_inputs i ON i.seq=a.seq WHERE a.seq=?2 AND i.chat_id='main' ORDER BY a.number DESC LIMIT 1)",
                params![id, seq],
            )?;
            if index + 1 == answers.len() {
                reports::attach(&tx, &id, seq)?;
            }
            if !answer.text.trim().is_empty() {
                final_replies.push(id);
            }
        }
        if tx.prepare_cached("SELECT 1 FROM router_inputs i JOIN feishu_group_discussions g ON g.discussion=i.chat_id WHERE i.seq=?")?.exists([seq])? {
            for answer in answers {
                group_discussion::queue_reply(&tx,seq,answer.text)?;
            }
            if error.is_some() {
                group_discussion::queue_reply(&tx,seq,"本次讨论未能完成，请稍后在本话题重新 @Tend。")?;
            }
        }
        attention::publish_board_review_fallback(&tx, seq)?;
        main_processing::finished(&tx, seq, &final_replies, error.is_some())?;
        tx.commit()?;
        Ok(())
    }
}

fn insert_chat_input(db: &Connection, chat_id: &str, request: &SendMessage) -> Result<Receipt> {
    let message_id = protocol::new_id();
    db.execute(
        "INSERT INTO chat_messages (id, chat_id, text, operation_id, reply_to)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            message_id,
            chat_id,
            request.text,
            request.operation_id,
            request.reply_to
        ],
    )?;
    let message_seq = db.last_insert_rowid();
    crate::chat_uploads::attach(db, message_seq, &request.attachment_ids)?;
    db.execute(
        "INSERT INTO router_inputs (message_seq, chat_id) VALUES (?1, ?2)",
        params![message_seq, chat_id],
    )?;
    Ok(Receipt { message_id })
}

fn retry_foreground_write(attempts: i32) -> bool {
    const FAST_ATTEMPTS: i32 = 50;
    const FAST_INTERVAL_MS: i32 = 2;
    const SLOW_INTERVAL_MS: i32 = 5;
    const MAX_WAIT_MS: i32 = 5_000;
    let fast = attempts.min(FAST_ATTEMPTS);
    let slow = attempts - fast;
    let waited = fast * FAST_INTERVAL_MS + slow * SLOW_INTERVAL_MS;
    let interval = if attempts < FAST_ATTEMPTS {
        FAST_INTERVAL_MS
    } else {
        SLOW_INTERVAL_MS
    };
    if waited + interval > MAX_WAIT_MS {
        return false;
    }
    std::thread::sleep(Duration::from_millis(interval as u64));
    true
}
