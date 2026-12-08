use super::{
    Store,
    coordination::{SUPERSEDED_ROOM_PROGRESS, consumed_room_messages},
    direct_issues::Admission,
    feishu_groups,
};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

const DUE_GROUP_PROGRESS: &str = "FROM issue_group_progress p
    JOIN task_runs r ON r.id=p.run_id
    WHERE NOT p.finished AND p.provider_id IS NULL AND p.reconcile_after<=unixepoch() AND (
        p.fenced OR (p.attempt_thread IS NULL AND r.observation->>'$.phase.state'='started')
        OR (r.observation->>'$.phase.state'='stopped' AND NOT EXISTS(
            SELECT 1 FROM issue_group_outbox o JOIN issue_native_replies n ON n.run_id=p.run_id
            WHERE o.binding=p.binding AND o.source=coalesce(n.explicit_message_id,
               CASE WHEN n.result_id IS NULL THEN n.message_id END)
            AND o.provider_id IS NULL AND NOT o.skipped)))";

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "ALTER TABLE issue_group_bindings ADD COLUMN single_human INTEGER NOT NULL DEFAULT 0;
         ALTER TABLE issue_group_bindings ADD COLUMN membership_generation INTEGER NOT NULL DEFAULT 0;
         ALTER TABLE issue_group_bindings ADD COLUMN membership_observed_ms INTEGER NOT NULL DEFAULT 0;
         CREATE INDEX issue_group_original_order ON issue_group_inbox(binding,sent_ms,provider_id);
         CREATE TABLE issue_group_message_order (
            version INTEGER PRIMARY KEY, local_id TEXT NOT NULL REFERENCES issue_messages(id), seq INTEGER NOT NULL
         );
         CREATE INDEX issue_group_message_order_original ON issue_group_message_order(local_id,version);
         CREATE TABLE issue_group_message_cursors (
            id INTEGER PRIMARY KEY, issue TEXT NOT NULL REFERENCES issues(id),
            slot INTEGER NOT NULL, version INTEGER NOT NULL, UNIQUE(issue,slot,version)
         );
         CREATE TABLE issue_group_entries (
            issue_id TEXT PRIMARY KEY REFERENCES direct_issue_admissions(issue_id),
            app TEXT NOT NULL, owner TEXT NOT NULL, channel TEXT,
            start_on_message INTEGER NOT NULL, creation_key TEXT NOT NULL,
            notice_started INTEGER, notice_id TEXT, notice_scan TEXT,
            notice_generation INTEGER NOT NULL DEFAULT 0, notice_retry_at INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX issue_group_entry_notice ON issue_group_entries(app, channel) WHERE notice_id IS NULL;
         CREATE TABLE issue_group_reactions (
            local_id TEXT PRIMARY KEY REFERENCES issue_messages(id),
            binding TEXT NOT NULL REFERENCES issue_group_bindings(id),
            input_id TEXT, initial_task TEXT,
            attempted INTEGER NOT NULL DEFAULT 0,
            applied INTEGER NOT NULL DEFAULT 0,
            finished INTEGER NOT NULL DEFAULT 0,
            retry_at INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX issue_group_reaction_pending ON issue_group_reactions(binding, retry_at) WHERE NOT finished;
         CREATE TABLE issue_group_progress (
            binding TEXT NOT NULL REFERENCES issue_group_bindings(id),
            run_id TEXT NOT NULL REFERENCES task_runs(id),
            provider_id TEXT, reply_to TEXT,
            first_attempt INTEGER NOT NULL DEFAULT (unixepoch()),
            pending_seq INTEGER, pending_item TEXT, pending_text TEXT,
            rendered_seq INTEGER, rendered_item TEXT, rendered_text TEXT,
            edit_after INTEGER NOT NULL DEFAULT 0,
            fenced INTEGER NOT NULL DEFAULT 0,
            reconcile_after INTEGER NOT NULL DEFAULT 0,
            negative_reads INTEGER NOT NULL DEFAULT 0,
            finished INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(binding, run_id)
         );
         CREATE INDEX issue_group_progress_pending ON issue_group_progress(binding) WHERE NOT finished;",
    )?;
    Ok(())
}

pub(crate) fn new_prompt(text: &str) -> Option<&str> {
    let text = text.trim();
    let remainder = text.strip_prefix("/new")?;
    (remainder.is_empty() || remainder.starts_with(char::is_whitespace)).then(|| remainder.trim())
}

fn key(scope: &str, id: &str) -> String {
    let digest = Sha256::digest(format!("{scope}\0{id}").as_bytes());
    format!("feishu-entry-{digest:x}")
}

pub(super) fn request_group(db: &Connection, issue: &str, operation: &str) -> Result<Value> {
    let result = feishu_groups::operate(
        db,
        issue,
        &key("request-group", operation),
        "create",
        None,
        feishu_groups::CreatePolicy::AllowResume,
    )?;
    ensure!(
        result.get("error").is_none(),
        "could not request dedicated Feishu group: {result}"
    );
    Ok(result)
}

pub(super) fn create_entry(
    tx: &Transaction<'_>,
    app: &str,
    owner: &str,
    channel: Option<&str>,
    event: &str,
    prompt: &str,
) -> Result<Admission> {
    let blank = prompt.trim().is_empty();
    let scope = channel.unwrap_or(app);
    let result = Store::create_issue_in_tx(
        tx,
        protocol::CreateIssue {
            operation_id: key(scope, event),
            prompt: if blank {
                "新会话".into()
            } else {
                prompt.into()
            },
            title: None,
            category: None,
            repo_ids: vec![],
            record_only: blank,
            create_feishu_group: true,
            requirements: Default::default(),
            create_telegram_topic: false,
        },
    )?;
    if let Admission::Created(receipt) = &result {
        tx.execute(
            "INSERT OR IGNORE INTO issue_group_entries(issue_id,app,owner,channel,start_on_message,creation_key)
             SELECT ?1,?2,?3,?4,?5,b.creation_key FROM issue_group_bindings b
             WHERE b.issue_id=?1 AND b.creation_key IS NOT NULL ORDER BY b.rowid LIMIT 1",
            params![receipt.issue_id, app, owner, channel, blank],
        )?;
        if blank {
            // The empty menu entry has no user assignment to mirror. Its first
            // real message arrives in the room and already has a provider ID.
            tx.execute("UPDATE issue_group_outbox SET skipped=1 WHERE kind='message_post'
                AND binding=(SELECT creation_key FROM issue_group_entries WHERE issue_id=?1)
                AND source=(SELECT c.id FROM direct_issue_admissions d JOIN chat_messages c ON c.seq=d.source_seq
                    WHERE d.issue_id=?1)", [&receipt.issue_id])?;
        }
    }
    Ok(result)
}

#[derive(serde::Serialize)]
pub(crate) struct EntryHistoryCursor {
    pub chat: String,
    pub until: i64,
    pub page: String,
}

pub(crate) enum EntryLookup<T = String> {
    Found(T),
    Absent,
    More(EntryHistoryCursor),
    Restart,
}

impl<T> EntryLookup<T> {
    pub(crate) fn map<U>(self, f: impl FnOnce(T) -> U) -> EntryLookup<U> {
        match self {
            Self::Found(value) => EntryLookup::Found(f(value)),
            Self::Absent => EntryLookup::Absent,
            Self::More(cursor) => EntryLookup::More(cursor),
            Self::Restart => EntryLookup::Restart,
        }
    }
}

pub(crate) struct EntryNotice {
    pub issue: String,
    pub owner: String,
    pub number: i64,
    pub title: String,
    pub url: String,
    pub blank: bool,
    pub app: String,
    pub started: Option<i64>,
    pub scan: Option<EntryHistoryCursor>,
    generation: i64,
}

impl EntryNotice {
    pub fn key(&self) -> String {
        if self.generation == 0 {
            format!("entry-card-{}", self.issue)
        } else {
            format!("entry-card-{}-{}", self.issue, self.generation)
        }
    }

    pub fn marker(&self) -> String {
        format!("Tend entry {}", self.issue)
    }

    pub fn needs_reconciliation(&self) -> bool {
        self.started
            .is_some_and(|start| start <= crate::feishu::now() - 3500)
    }

    pub fn content(&self, interactive: bool) -> Value {
        use serde_json::json;
        let next = if self.blank {
            "\n在群里发第一句话即可开始。"
        } else {
            ""
        };
        let mut card = json!({
            "elements": [{
                "tag":"div",
                "text":{"tag":"lark_md","content":format!("**Issue #{}** · {}\n[打开飞书群]({}){}", self.number,
                    self.title.replace(['[',']','<','>','*','`'], ""), self.url, next)}
            }]
        });
        if interactive {
            card["elements"].as_array_mut().unwrap().push(json!({
                "tag":"action","actions":[{"tag":"button","type":"primary",
                "text":{"tag":"plain_text","content":"+ 新建会话群"},
                "value":{"tend_action":"new_issue_group"}
            }]}));
        }
        card["elements"].as_array_mut().unwrap().push(json!({
            "tag":"note","elements":[{"tag":"plain_text","content":self.marker()}]
        }));
        card
    }
}

impl Store {
    pub(crate) fn create_group_entry(
        &mut self,
        app: &str,
        owner: &str,
        channel: Option<&str>,
        event: &str,
        prompt: &str,
    ) -> Result<Admission> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(channel) = channel
            && !tx
                .prepare_cached("SELECT 1 FROM main_channel_bindings WHERE id=? AND enabled")?
                .exists([channel])?
        {
            return Ok(Admission::Invalid("Feishu P2P chat is not bound".into()));
        }
        let result = create_entry(&tx, app, owner, channel, event, prompt)?;
        if matches!(result, Admission::Created(_)) {
            super::board::commit(tx)?;
        }
        Ok(result)
    }

    pub(crate) fn next_group_entry_notice(
        &self,
        app: Option<&str>,
        owner: Option<&str>,
        channel: Option<&str>,
    ) -> Result<Option<EntryNotice>> {
        Ok(self.db.query_row(
            "SELECT e.issue_id,e.owner,n.number,d.receipt->>'title',b.chat_id,d.recorded,e.app,e.notice_started,e.notice_generation,
                    e.notice_scan->>'chat',e.notice_scan->>'until',e.notice_scan->>'page'
             FROM issue_group_entries e JOIN direct_issue_admissions d ON d.issue_id=e.issue_id
             JOIN issue_short_numbers n ON n.issue_id=e.issue_id
             JOIN issue_group_bindings b ON b.issue_id=e.issue_id AND b.state='active' AND b.creation_key=e.creation_key
             WHERE e.notice_id IS NULL AND e.channel IS ?1
             AND (?1 IS NOT NULL OR (e.app=?2 AND e.owner=?3))
             AND e.notice_retry_at<=unixepoch()
             ORDER BY n.number LIMIT 1",
            params![channel,app,owner],
            |r| {
                let scan = if let Some(chat) = r.get(9)? {
                    Some(EntryHistoryCursor {chat,until:r.get(10)?,page:r.get(11)?})
                } else { None };
                Ok(EntryNotice { issue:r.get(0)?,owner:r.get(1)?,number:r.get(2)?,title:r.get(3)?,
                    url:feishu_groups::group_url(&r.get::<_,String>(4)?),blank:r.get(5)?, app:r.get(6)?,
                    started:r.get(7)?,generation:r.get(8)?,scan })
            },
        ).optional()?)
    }

    pub(crate) fn group_entry_retry_delay(
        &self,
        app: &str,
        owner: &str,
    ) -> Result<Option<std::time::Duration>> {
        let delay: Option<u64> = self.db.query_row(
            "SELECT max(1,min(e.notice_retry_at)-unixepoch())
             FROM issue_group_entries e JOIN issue_group_bindings b
               ON b.issue_id=e.issue_id AND b.creation_key=e.creation_key AND b.state='active'
             WHERE e.notice_id IS NULL AND e.channel IS NULL AND e.app=? AND e.owner=?",
            params![app, owner],
            |r| r.get(0),
        )?;
        Ok(delay.map(std::time::Duration::from_secs))
    }

    pub(crate) fn deliver_group_entry_notice(
        &self,
        notice: &EntryNotice,
        mut provider: impl FnMut(bool) -> Result<EntryLookup>,
    ) -> Result<()> {
        let reconcile = notice.needs_reconciliation();
        if !reconcile {
            self.begin_group_entry_notice(notice)?;
        }
        match provider(reconcile) {
            Ok(EntryLookup::Found(id)) => self.group_entry_notified(&notice.issue, &id)?,
            Ok(EntryLookup::Absent) => self.rotate_group_entry_notice(notice)?,
            Ok(EntryLookup::More(cursor)) => {
                self.checkpoint_group_entry_notice(notice, Some(cursor))?
            }
            Ok(EntryLookup::Restart) => self.checkpoint_group_entry_notice(notice, None)?,
            Err(error) => {
                self.retry_group_entry_notice(
                    notice,
                    !reconcile && error.is::<crate::feishu::EntryNotDispatched>(),
                )?;
                return Err(error);
            }
        }
        Ok(())
    }

    fn checkpoint_group_entry_notice(
        &self,
        notice: &EntryNotice,
        cursor: Option<EntryHistoryCursor>,
    ) -> Result<()> {
        let raw = cursor.as_ref().map(serde_json::to_string).transpose()?;
        self.db.execute(
            "UPDATE issue_group_entries SET notice_scan=?3,notice_retry_at=unixepoch()+1
             WHERE issue_id=?1 AND notice_generation=?2 AND notice_id IS NULL",
            params![notice.issue, notice.generation, raw],
        )?;
        Ok(())
    }

    pub(crate) fn begin_group_entry_notice(&self, notice: &EntryNotice) -> Result<()> {
        self.db.execute(
            "UPDATE issue_group_entries SET notice_started=coalesce(notice_started,unixepoch())
             WHERE issue_id=? AND notice_generation=? AND notice_id IS NULL",
            params![notice.issue, notice.generation],
        )?;
        Ok(())
    }

    pub(crate) fn retry_group_entry_notice(
        &self,
        notice: &EntryNotice,
        not_dispatched: bool,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE issue_group_entries SET notice_retry_at=unixepoch()+2,
                 notice_started=CASE WHEN ?3 THEN NULL ELSE notice_started END
             WHERE issue_id=?1 AND notice_generation=?2 AND notice_id IS NULL",
            params![
                notice.issue,
                notice.generation,
                not_dispatched && notice.started.is_none()
            ],
        )?;
        Ok(())
    }

    pub(crate) fn rotate_group_entry_notice(&self, notice: &EntryNotice) -> Result<()> {
        self.db.execute(
            "UPDATE issue_group_entries SET notice_generation=notice_generation+1,notice_started=NULL,notice_scan=NULL
             WHERE issue_id=? AND notice_generation=? AND notice_id IS NULL",
            params![notice.issue,notice.generation],
        )?;
        Ok(())
    }

    pub(crate) fn group_entry_notified(&self, issue: &str, message: &str) -> Result<()> {
        self.db.execute(
            "UPDATE issue_group_entries SET notice_id=?,notice_scan=NULL WHERE issue_id=?",
            params![message, issue],
        )?;
        Ok(())
    }
}

// Reuse the initial direct origin as the first real user message, so the
// objective, Issue timeline and native reply all identify the same input.
pub(super) fn blank_origin(db: &Connection, issue: &str, binding: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT m.id FROM issue_group_entries e
         JOIN direct_issue_admissions d ON d.issue_id=e.issue_id
         JOIN chat_messages m ON m.seq=d.source_seq JOIN issues i ON i.id=e.issue_id
         JOIN issue_group_bindings b ON b.id=?2 AND b.issue_id=e.issue_id AND b.state='active'
         WHERE e.issue_id=?1 AND e.start_on_message AND d.task_id IS NULL AND i.state='open'
           AND EXISTS (SELECT 1 FROM issue_group_bindings original WHERE original.issue_id=e.issue_id
                AND original.creation_key=e.creation_key AND original.chat_id=b.chat_id)",
            params![issue,binding],
            |r| r.get(0),
        )
        .optional()?)
}

pub(super) fn start_blank(
    db: &Connection,
    issue: &str,
    local: &str,
    prompt: &str,
) -> Result<String> {
    let title = super::interactive_title(prompt, "新会话");
    let raw: String = db.query_row(
        "SELECT request FROM direct_issue_admissions WHERE issue_id=?",
        [issue],
        |r| r.get(0),
    )?;
    let mut request = super::DispatchRequest::parse(serde_json::from_str(&raw)?)?;
    request.work.title.clone_from(&title);
    request.work.objective = prompt.into();
    db.execute(
        "UPDATE issues SET title=?,objective=? WHERE id=?",
        params![title, prompt, issue],
    )?;
    db.execute(
        "UPDATE chat_messages SET text=? WHERE id=?",
        params![prompt, local],
    )?;
    db.execute(
        "UPDATE direct_issue_admissions SET request=? WHERE issue_id=?",
        params![serde_json::to_string(&request)?, issue],
    )?;
    db.execute(
        "UPDATE issue_group_entries SET start_on_message=0 WHERE issue_id=?",
        [issue],
    )?;
    let task = protocol::new_id();
    super::work::start_first_task(db, issue, &request, &task)?;
    Ok(task)
}

pub(super) fn stage_reaction(
    db: &Connection,
    binding: &str,
    local: &str,
    input: Option<&str>,
    task: Option<&str>,
) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO issue_group_reactions(local_id,binding,input_id,initial_task) VALUES(?,?,?,?)",
        params![local,binding,input,task],
    )?;
    Ok(())
}

// A reply/report is scoped to this binding and Run, never merely the most
// recent output in the Issue. A successful Run may briefly wait for delivery.
const REACTION_STATE: &str = "
    SELECT x.local_id,f.provider_id,x.attempted,x.applied,
           CASE WHEN b.state='active' AND r.observation->>'$.phase.state'='started'
           THEN NOT EXISTS(
               SELECT 1 FROM issue_group_outbox o JOIN issue_messages m ON m.id=o.source
               WHERE o.binding=x.binding AND o.provider_id IS NOT NULL AND m.run_id=r.id AND m.reply_to=x.local_id
           ) AND NOT EXISTS(
               SELECT 1 FROM issue_group_outbox o JOIN runner_operations op ON op.id=o.source
               WHERE o.binding=x.binding AND o.provider_id IS NOT NULL AND o.kind IN ('report','report_parts')
                 AND op.operation->>'$.run_id'=r.id
           ) END AS want_add,
           b.state='stopped' OR (r.id IS NOT NULL AND r.observation->>'$.phase.state'='stopped'
             AND (r.observation->>'$.phase.outcome'!='completed' OR NOT EXISTS(
                 SELECT 1 FROM issue_group_outbox o
                 LEFT JOIN issue_native_replies n ON n.run_id=r.id
                 LEFT JOIN runner_operations op ON op.id=o.source AND o.kind IN ('report','report_parts')
                 WHERE o.binding=x.binding AND o.provider_id IS NULL AND NOT o.skipped
                 AND (o.source=coalesce(n.explicit_message_id,
                       CASE WHEN n.result_id IS NULL THEN n.message_id END)
                    OR op.operation->>'$.run_id'=r.id)
             ))) AS terminal
    FROM issue_group_reactions x JOIN issue_group_inbox f ON f.local_id=x.local_id
    JOIN issue_group_bindings b ON b.id=x.binding
    LEFT JOIN issue_inputs p ON p.id=x.input_id
    LEFT JOIN task_runs r ON r.id=coalesce(p.run_id,(
         SELECT first.id FROM task_runs first WHERE first.task_id=x.initial_task ORDER BY first.rowid LIMIT 1))
    WHERE x.binding=?1 AND NOT x.finished AND x.retry_at<=unixepoch()";

pub(crate) struct Reaction {
    pub local: String,
    pub provider: String,
    pub add: bool,
    pub attempted: bool,
}

impl Store {
    pub(crate) fn group_reaction_retry_delay(&self) -> Result<Option<std::time::Duration>> {
        let delay: Option<u64> = self.db.query_row(
            "SELECT min(retry_at)-unixepoch() FROM issue_group_reactions WHERE NOT finished AND retry_at>unixepoch()",
            [], |r| r.get(0),
        )?;
        Ok(delay.map(std::time::Duration::from_secs))
    }

    pub(crate) fn group_reaction_bindings(&self) -> Result<Vec<String>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT DISTINCT binding FROM issue_group_reactions WHERE NOT finished AND retry_at<=unixepoch()",
        )?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn next_group_reaction(&self, binding: &str) -> Result<Option<Reaction>> {
        Ok(self.db.prepare_cached(&format!(
            "WITH actions AS ({REACTION_STATE}) SELECT local_id,provider_id,want_add IS TRUE,attempted
             FROM actions WHERE (want_add AND NOT applied) OR terminal
             OR (attempted AND want_add IS FALSE) LIMIT 1"
        ))?.query_row([binding], |r| Ok(Reaction {
            local:r.get(0)?, provider:r.get(1)?, add:r.get(2)?, attempted:r.get(3)?,
        })).optional()?)
    }

    pub(crate) fn still_wants_group_reaction(&self, binding: &str, local: &str) -> Result<bool> {
        Ok(self.db.prepare_cached(&format!(
            "WITH actions AS ({REACTION_STATE}) SELECT 1 FROM actions WHERE local_id=?2 AND want_add"
        ))?.exists(params![binding,local])?)
    }

    pub(crate) fn group_reaction_attempt(&self, local: &str) -> Result<()> {
        self.db.execute(
            "UPDATE issue_group_reactions SET attempted=1 WHERE local_id=?",
            [local],
        )?;
        Ok(())
    }
    pub(crate) fn group_reaction_result(&self, local: &str, add: bool, ok: bool) -> Result<()> {
        if ok {
            self.db.execute(
                "UPDATE issue_group_reactions SET applied=?2,finished=NOT ?2 WHERE local_id=?1",
                params![local, add],
            )?;
        } else {
            self.db.execute(
                "UPDATE issue_group_reactions SET retry_at=unixepoch()+2 WHERE local_id=?",
                [local],
            )?;
        }
        Ok(())
    }
}

pub(super) fn migrate_progress_placement(tx: &Transaction<'_>) -> Result<()> {
    // NULL preserves uncertainty for existing rows. An empty string is a
    // known main-timeline placement, while an omt_ ID names a specific topic.
    tx.execute_batch(
        "ALTER TABLE issue_group_progress ADD COLUMN attempt_thread TEXT;
         ALTER TABLE issue_group_progress ADD COLUMN provider_thread TEXT;",
    )?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GroupPostLocation {
    Chat,
    Thread(String),
}

impl GroupPostLocation {
    fn decode(thread: String) -> Self {
        if thread.is_empty() {
            Self::Chat
        } else {
            Self::Thread(thread)
        }
    }

    fn encode(&self) -> &str {
        match self {
            Self::Chat => "",
            Self::Thread(thread) => thread,
        }
    }

    pub(crate) fn in_thread(&self) -> bool {
        matches!(self, Self::Thread(_))
    }
}

pub(crate) struct FinalProgress {
    pub run: String,
    pub provider: Option<String>,
    pub reply: Option<String>,
    pub location: Option<GroupPostLocation>,
    pub superseded: bool,
}

impl FinalProgress {
    pub(crate) fn same_destination(
        &self,
        progress: &GroupPostLocation,
        target: &GroupPostLocation,
        reply: Option<&str>,
    ) -> bool {
        progress == target
            && (target.in_thread() || reply.is_none() || reply == self.reply.as_deref())
    }
}

pub(crate) struct MissingProgress {
    pub run: String,
    pub reply: Option<String>,
    pub attempt: Option<GroupPostLocation>,
    pub started: i64,
}

pub(crate) struct ProgressRecovery<'a> {
    pub reply: Option<&'a str>,
    pub attempt: Option<&'a GroupPostLocation>,
    pub inbox_thread: Option<String>,
}

pub(crate) struct Progress {
    pub run: String,
    pub provider: Option<String>,
    pub reply: Option<String>,
    pub attempt: Option<GroupPostLocation>,
    pub seq: i64,
    pub item: String,
    pub text: String,
    pub wait_ms: i64,
}

pub(crate) struct SettledProgress {
    pub run: String,
    pub provider: String,
    pub title: String,
    pub status: &'static str,
}

fn group_progress_followups() -> String {
    let consumed = consumed_room_messages(
        "p.run_id",
        // Same persisted inbound origin as attention::answer_origin, without
        // its fallback to the conclusion (which is not an inbound answer).
        "SELECT reply.feishu_local_id FROM issue_attention_replies reply
         JOIN attentions a ON a.answer_input_id=reply.input_id
         WHERE reply.input_id=input.id AND a.id=input.payload->>'attention_id'",
    );
    format!(
        "SELECT f.sent_ms FROM ({consumed}) messages JOIN issue_group_inbox f ON f.local_id=messages.local_id
         WHERE f.binding=p.binding AND CASE
             WHEN p.provider_sent_ms>0 AND f.sent_ms>0 AND f.sent_ms<>p.provider_sent_ms
                 THEN f.sent_ms>p.provider_sent_ms
             ELSE f.rowid>p.inbox_rowid END"
    )
}

impl Store {
    pub(crate) fn group_progress_recovery<'a>(
        &self,
        binding: &str,
        reply: Option<&'a str>,
        attempt: Option<&'a GroupPostLocation>,
    ) -> Result<ProgressRecovery<'a>> {
        let inbox_thread = match reply {
            Some(parent) => self.group_reply_thread(binding, parent)?,
            None => None,
        };
        Ok(ProgressRecovery {
            reply,
            attempt,
            inbox_thread,
        })
    }

    pub(crate) fn has_fast_group_work(&self, binding: &str) -> Result<bool> {
        if self.db.prepare_cached(
            "SELECT 1 FROM issue_group_outbox o WHERE binding=? AND provider_id IS NULL AND NOT skipped
             AND (retry_at IS NULL OR retry_at<=unixepoch())
             AND NOT EXISTS(SELECT 1 FROM scheduled_group_reports report
                 WHERE report.seq=o.seq AND report.phase->>'state'='started') LIMIT 1"
        )?.exists([binding])? {
            return Ok(true);
        }
        Ok(self.next_group_progress(binding)?.is_some()
            || !self.group_settled_progress(binding)?.is_empty())
    }

    pub(crate) fn feishu_completion_pending(&self, binding: &str, run: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT 1 FROM issue_group_progress WHERE binding=?1 AND run_id=?2 AND NOT finished
             UNION ALL
             SELECT 1 FROM issue_group_outbox o
             LEFT JOIN issue_messages m ON m.id=o.source
             LEFT JOIN runner_operations op ON op.id=o.source
             WHERE o.binding=?1 AND o.provider_id IS NULL AND NOT o.skipped
               AND (m.run_id=?2 OR op.operation->>'run_id'=?2
                    OR (o.kind='scheduled_run' AND o.source=?2)) LIMIT 1",
            )?
            .exists(params![binding, run])?)
    }

    // One in-flight send per binding/Run. Preserve the exact first post across
    // lost receipts, then advance to the latest bounded commentary item.
    pub(crate) fn next_group_progress(&self, binding: &str) -> Result<Option<Progress>> {
        let ordinary = feishu_groups::review::ordinary_progress("r.id");
        let queued = self.db.query_row(
            &format!(
            "SELECT run_id,reply_to,pending_seq,pending_item,pending_text,p.attempt_thread FROM issue_group_progress p
             JOIN task_runs r ON r.id=p.run_id
             WHERE p.binding=? AND NOT p.finished AND NOT p.fenced AND p.provider_id IS NULL
               AND p.attempt_thread IS NOT NULL AND r.observation->>'$.phase.state'='started'
               AND NOT EXISTS(SELECT 1 FROM schedule_occurrences s WHERE s.task_id=r.task_id AND s.group_notify)
               AND {ordinary}
               AND p.first_attempt>unixepoch()-3500 ORDER BY p.first_attempt LIMIT 1"),
            [binding], |r| Ok(Progress {
                run:r.get(0)?,provider:None,reply:r.get(1)?,seq:r.get(2)?,item:r.get(3)?,text:r.get(4)?,wait_ms:0,
                attempt:r.get::<_,Option<String>>(5)?.map(GroupPostLocation::decode),
            }),
        ).optional()?;
        if queued.is_some() {
            return Ok(queued);
        }
        Ok(self.db.query_row(
            &format!(
            "SELECT r.id,p.provider_id,c.seq,c.item_id,c.text,
                   max(0,coalesce(p.edit_after,0)-cast(unixepoch('subsec')*1000 AS INTEGER))
             FROM issue_group_bindings b JOIN tasks t ON t.issue_id=b.issue_id AND t.status='running'
             JOIN task_runs r ON r.task_id=t.id AND r.assignment_id=t.current_assignment
             JOIN issue_run_commentary c ON c.run_id=r.id AND (c.turn_id,c.item_id)=(
                 SELECT last.turn_id,last.item_id FROM issue_run_commentary last
                 WHERE last.run_id=r.id AND last.text<>'' ORDER BY last.seq DESC,last.item_id LIMIT 1)
             LEFT JOIN issue_group_progress p ON p.binding=b.id AND p.run_id=r.id
             WHERE b.id=? AND b.state='active' AND b.review_url IS NULL AND b.creation_key IS NOT NULL
             AND r.observation->>'$.phase.state'='started'
             AND NOT EXISTS(SELECT 1 FROM schedule_occurrences s WHERE s.task_id=r.task_id AND s.group_notify)
             AND {ordinary}
             AND (p.run_id IS NULL OR (NOT p.finished AND NOT p.fenced AND p.provider_id IS NOT NULL
                  AND (c.seq,c.item_id) IS NOT (p.rendered_seq,p.rendered_item)))
             ORDER BY c.seq DESC,c.item_id LIMIT 1"),
            [binding], |r| Ok(Progress {
                run:r.get(0)?,provider:r.get(1)?,reply:None,attempt:None,seq:r.get(2)?,item:r.get(3)?,text:r.get(4)?,wait_ms:r.get(5)?,
            }),
        ).optional()?)
    }

    pub(crate) fn reserve_group_progress(&self, binding: &str, p: &Progress) -> Result<()> {
        self.db.execute(
            "INSERT INTO issue_group_progress(binding,run_id,reply_to,pending_seq,pending_item,pending_text,attempt_thread,inbox_rowid)
             VALUES(?1,?2,?3,?4,?5,?6,?7,
                 coalesce((SELECT max(rowid) FROM issue_group_inbox WHERE binding=?1),0))",
            params![binding,p.run,p.reply,p.seq,p.item,p.text,p.attempt.as_ref().map(GroupPostLocation::encode)],
        )?;
        Ok(())
    }

    pub(crate) fn group_progress_rendered(
        &self,
        binding: &str,
        p: &Progress,
        provider: &str,
        location: Option<&GroupPostLocation>,
        provider_sent_ms: Option<i64>,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE issue_group_progress SET provider_id=?3,rendered_seq=?4,rendered_item=?5,rendered_text=?6,
                   provider_thread=coalesce(provider_thread,?7),provider_sent_ms=coalesce(provider_sent_ms,?8),
                   pending_seq=NULL,pending_item=NULL,pending_text=NULL,
                   edit_after=cast(unixepoch('subsec')*1000 AS INTEGER)+1750
             WHERE binding=?1 AND run_id=?2",
            params![binding,p.run,provider,p.seq,p.item,p.text,location.map(GroupPostLocation::encode),provider_sent_ms],
        )?;
        Ok(())
    }

    pub(crate) fn group_final_progress(&self, seq: i64) -> Result<Option<FinalProgress>> {
        let followups = group_progress_followups();
        Ok(self
            .db
            .query_row(
                &format!(
                    "SELECT p.run_id,p.provider_id,p.reply_to,p.provider_thread,EXISTS({followups})
             FROM issue_group_outbox o
             JOIN issue_native_replies n ON o.source=coalesce(n.explicit_message_id,
                 CASE WHEN n.result_id IS NULL THEN n.message_id END)
             JOIN issue_group_progress p ON p.binding=o.binding AND p.run_id=n.run_id
             WHERE o.seq=? AND NOT p.finished AND NOT p.fenced"
                ),
                [seq],
                |r| {
                    Ok(FinalProgress {
                        run: r.get(0)?,
                        provider: r.get(1)?,
                        reply: r.get(2)?,
                        location: r
                            .get::<_, Option<String>>(3)?
                            .map(GroupPostLocation::decode),
                        superseded: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub(crate) fn pending_group_progress(
        &self,
        binding: &str,
        run: &str,
    ) -> Result<Option<(Progress, i64)>> {
        Ok(self.db.query_row(
            "SELECT p.reply_to,p.pending_seq,p.pending_item,p.pending_text,p.first_attempt,p.attempt_thread
             FROM issue_group_progress p
             WHERE p.binding=? AND p.run_id=? AND NOT p.finished AND NOT p.fenced AND p.provider_id IS NULL",
            params![binding,run],
            |r| Ok((Progress { run:run.into(),provider:None,reply:r.get(0)?,
                seq:r.get(1)?,item:r.get(2)?,text:r.get(3)?,wait_ms:0,
                attempt:r.get::<_,Option<String>>(5)?.map(GroupPostLocation::decode) },r.get(4)?)),
        ).optional()?)
    }

    pub(crate) fn fence_group_progress(&self, binding: &str, run: &str) -> Result<()> {
        self.db.execute(
            "UPDATE issue_group_progress SET fenced=1 WHERE binding=? AND run_id=?",
            params![binding, run],
        )?;
        Ok(())
    }

    pub(crate) fn groups_with_missing_progress(&self) -> Result<HashSet<String>> {
        let mut stmt = self
            .db
            .prepare_cached(&format!("SELECT DISTINCT p.binding {DUE_GROUP_PROGRESS}"))?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn missing_group_progress(&self, binding: &str) -> Result<Vec<MissingProgress>> {
        let mut stmt = self.db.prepare_cached(&format!(
            "SELECT p.run_id,p.reply_to,p.first_attempt,p.attempt_thread {DUE_GROUP_PROGRESS}
             AND p.binding=? ORDER BY p.reconcile_after,p.first_attempt LIMIT 4",
        ))?;
        Ok(stmt
            .query_map([binding], |r| {
                Ok(MissingProgress {
                    run: r.get(0)?,
                    reply: r.get(1)?,
                    started: r.get(2)?,
                    attempt: r
                        .get::<_, Option<String>>(3)?
                        .map(GroupPostLocation::decode),
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn note_group_progress_lookup(
        &self,
        binding: &str,
        run: &str,
        complete_absence: bool,
    ) -> Result<()> {
        // Give accepted-but-not-yet-visible originals a second full check on
        // the next reconciliation cycle. Incomplete reads are not evidence.
        self.db.execute(
            "UPDATE issue_group_progress SET reconcile_after=unixepoch()+30,
                negative_reads=negative_reads+?3,
                finished=(?3 AND negative_reads>=1),
                pending_seq=CASE WHEN ?3 AND negative_reads>=1 THEN NULL ELSE pending_seq END,
                pending_item=CASE WHEN ?3 AND negative_reads>=1 THEN NULL ELSE pending_item END,
                pending_text=CASE WHEN ?3 AND negative_reads>=1 THEN NULL ELSE pending_text END
             WHERE binding=?1 AND run_id=?2 AND NOT finished AND provider_id IS NULL",
            params![binding, run, complete_absence],
        )?;
        Ok(())
    }

    pub(crate) fn found_group_progress(
        &self,
        binding: &str,
        run: &str,
        provider: &str,
        location: Option<&GroupPostLocation>,
        provider_sent_ms: Option<i64>,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE issue_group_progress SET provider_id=?3,provider_thread=?4,provider_sent_ms=?5,
                fenced=(fenced OR NOT EXISTS(SELECT 1 FROM task_runs r WHERE r.id=?2
                   AND r.observation->>'$.phase.state'='started')),
                rendered_seq=pending_seq,rendered_item=pending_item,rendered_text=pending_text,
                edit_after=cast(unixepoch('subsec')*1000 AS INTEGER)+1750,
                pending_seq=NULL,pending_item=NULL,pending_text=NULL
             WHERE binding=?1 AND run_id=?2 AND NOT finished AND provider_id IS NULL",
            params![
                binding,
                run,
                provider,
                location.map(GroupPostLocation::encode),
                provider_sent_ms
            ],
        )?;
        Ok(())
    }

    pub(crate) fn confirm_group_progress_location(
        &self,
        binding: &str,
        run: &str,
        provider: &str,
        location: &GroupPostLocation,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE issue_group_progress SET provider_thread=?4
             WHERE binding=?1 AND run_id=?2 AND provider_id=?3 AND provider_thread IS NULL",
            params![binding, run, provider, location.encode()],
        )?;
        Ok(())
    }

    pub(crate) fn group_progress_final_sent(
        &self,
        seq: i64,
        binding: &str,
        run: &str,
        provider: &str,
    ) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "UPDATE issue_group_outbox SET provider_id=?2 WHERE seq=?1 AND provider_id IS NULL",
            params![seq, provider],
        )?;
        tx.execute(
            "UPDATE issue_group_progress SET finished=1 WHERE binding=? AND run_id=?",
            params![binding, run],
        )?;
        feishu_groups::repair_outgoing_parent(&tx, seq, provider)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn group_final_edit_retry(&self, binding: &str, run: &str) -> Result<bool> {
        // Under the original room's outbound fence. Set this before the
        // provider call so a lost ACK or process exit can be read back.
        let first = self.db.execute(
            "UPDATE issue_group_progress SET finish_started=1
             WHERE binding=?1 AND run_id=?2 AND NOT finished AND NOT finish_started",
            params![binding, run],
        )? == 1;
        Ok(!first)
    }

    pub(crate) fn group_progress_finished(&self, binding: &str, run: &str) -> Result<()> {
        self.db.execute(
            "UPDATE issue_group_progress SET finished=1 WHERE binding=? AND run_id=?",
            params![binding, run],
        )?;
        Ok(())
    }

    pub(crate) fn group_settled_progress(&self, binding: &str) -> Result<Vec<SettledProgress>> {
        let followups = group_progress_followups();
        // A native final is produced at stop. An earlier live report can
        // settle the card, but only a fully later report can point below it.
        let mut stmt=self.db.prepare_cached(&format!(
            "WITH candidates AS (
             SELECT p.binding,p.run_id,p.provider_id,r.observation->>'$.phase.outcome' AS outcome,
                 EXISTS({followups}) AS superseded,
                 (SELECT CASE WHEN count(*)=count(CASE WHEN sent_ms>0 THEN 1 END) THEN max(sent_ms) END
                    FROM ({followups})) AS latest_followup_ms,
                 a.contract->>'$.placement.agent.id' AS agent,
                 EXISTS(SELECT 1 FROM issue_group_outbox o JOIN issue_native_replies n ON n.run_id=p.run_id
                   WHERE o.binding=p.binding AND o.provider_id<>p.provider_id AND NOT o.skipped
                     AND o.source=n.message_id AND n.explicit_message_id IS NULL AND n.result_id IS NULL) AS native_reply
             FROM issue_group_progress p JOIN task_runs r ON r.id=p.run_id
             JOIN runner_assignments a ON a.id=r.assignment_id
             WHERE p.binding=? AND NOT p.finished AND p.provider_id IS NOT NULL
               AND r.observation->>'$.phase.state'='stopped'
               AND NOT EXISTS(SELECT 1 FROM issue_group_outbox o JOIN issue_native_replies n ON n.run_id=p.run_id
                  WHERE o.binding=p.binding AND o.source=coalesce(n.explicit_message_id,
                       CASE WHEN n.result_id IS NULL THEN n.message_id END)
                  AND o.provider_id IS NULL AND NOT o.skipped)
               AND NOT EXISTS(SELECT 1 FROM issue_group_outbox o JOIN runner_operations op ON op.id=o.source
                    WHERE o.binding=p.binding AND o.kind IN ('report','report_parts')
                    AND op.operation->>'$.run_id'=p.run_id AND o.provider_id IS NULL AND NOT o.skipped)
             ), ready AS (
               SELECT c.*, coalesce((
                 SELECT max(CASE WHEN c.latest_followup_ms IS NOT NULL AND NOT o.skipped AND EXISTS(
                        SELECT 1 FROM issue_group_report_parts part WHERE part.seq=o.seq)
                      AND NOT EXISTS(SELECT 1 FROM issue_group_report_parts part WHERE part.seq=o.seq
                          AND (part.provider_id IS NULL OR part.provider_sent_ms IS NULL
                               OR part.provider_sent_ms<=c.latest_followup_ms))
                      THEN 2 ELSE 1 END)
                 FROM issue_group_outbox o JOIN runner_operations op ON op.id=o.source
                 WHERE o.binding=c.binding AND o.provider_id IS NOT NULL AND o.kind IN ('report','report_parts')
                   AND op.operation->>'$.run_id'=c.run_id),0) AS report_order
               FROM candidates c
             ) SELECT run_id,provider_id,outcome,report_order>0,
                 outcome IS 'completed' AND superseded AND (report_order=2 OR native_reply),agent FROM ready",
        ))?;
        Ok(stmt
            .query_map([binding], |r| {
                let merged: bool = r.get(4)?;
                Ok(SettledProgress {
                    run: r.get(0)?,
                    provider: r.get(1)?,
                    title: if merged {
                        r.get::<_, Option<String>>(5)?.unwrap_or_default()
                    } else {
                        String::new()
                    },
                    status: if merged {
                        SUPERSEDED_ROOM_PROGRESS
                    } else if r.get::<_, bool>(3)? {
                        "已更新报告"
                    } else {
                        match r.get::<_, Option<String>>(2)?.as_deref() {
                            Some("cancelled") => "本轮已取消",
                            Some("failed") => "本轮未能完成",
                            _ => "本轮已结束",
                        }
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
}
