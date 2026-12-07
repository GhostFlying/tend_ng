use super::{Store, coordination, direct_issues::Admission, issue_chat};
use anyhow::Result;
use protocol::{CreateIssue, IssueInput, IssueInputCause};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

mod delivery;
pub(super) mod intake;
mod reconcile;
pub(crate) use delivery::{Delivery, Reaction};
pub(crate) use intake::{Hydration, RoomAttachment, RoomNoticeOutcome};
pub(crate) use reconcile::{DeliveryResolution, TOPIC_SEND};

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("telegram_topics.sql"))?;
    Ok(())
}

pub(crate) const UNAVAILABLE: &str =
    "Telegram issue topics need a configured Telegram forum_chat_id";

#[derive(Debug)]
pub(crate) struct Unavailable;
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(UNAVAILABLE)
    }
}
impl std::error::Error for Unavailable {}

// Telegram's Bot API dialog IDs reserve a distinct range for regular
// supergroups and channels. Private links carry the underlying MTProto ID.
const BOT_CHANNEL_OFFSET: i64 = 1_000_000_000_000;
const MAX_MTPROTO_CHANNEL: i64 = 997_852_516_352;

fn bot_chat_id(internal: i64) -> Option<i64> {
    (1..=MAX_MTPROTO_CHANNEL)
        .contains(&internal)
        .then(|| -(BOT_CHANNEL_OFFSET + internal))
}

pub(crate) fn topic_link(chat: i64, thread: i64) -> Option<String> {
    let internal = chat.checked_neg()?.checked_sub(BOT_CHANNEL_OFFSET)?;
    (bot_chat_id(internal) == Some(chat) && thread > 0)
        .then(|| format!("https://t.me/c/{internal}/{thread}"))
}

fn configured(db: &Connection) -> Result<Option<(String, i64)>> {
    Ok(db
        .query_row("SELECT channel,chat_id FROM telegram_forum", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?)
}

pub(super) fn enabled(db: &Connection) -> Result<bool> {
    Ok(configured(db)?.is_some())
}

pub(super) fn status(db: &Connection, issue: &str) -> Result<Value> {
    let enabled = enabled(db)?;
    Ok(db.query_row(
        "SELECT chat_id,thread,dedicated,stopped,create_state,synced_title,synced_closed,
                last_error,nav_pinned FROM telegram_issue_topics WHERE issue_id=?",
        [issue], |r| {
            let chat: i64 = r.get(0)?;
            let thread: i64 = r.get(1)?;
            let stopped: bool = r.get(3)?;
            let creation: String = r.get(4)?;
            let state = if stopped { "stopped" } else if creation=="confirmed" { "active" } else { &creation };
            Ok(json!({"issue_id":issue,"state":state,"chat_id":chat,
                "message_thread_id":(thread>0).then_some(thread),"topic_url":topic_link(chat,thread),
                "dedicated":r.get::<_,bool>(2)?,"synced_title":r.get::<_,Option<String>>(5)?,
                "synced_closed":r.get::<_,bool>(6)?,"last_error":r.get::<_,Option<String>>(7)?,
                "navigation_pinned":r.get::<_,bool>(8)?,"creation_enabled":enabled}))
        },
    ).optional()?.unwrap_or_else(|| json!({"issue_id":issue,"state":"unbound","creation_enabled":enabled})))
}

pub(super) fn request_topic(db: &Connection, issue: &str) -> Result<Value> {
    let (channel, chat) = configured(db)?.ok_or(Unavailable)?;
    db.execute(
        "INSERT OR IGNORE INTO telegram_issue_topics(issue_id,channel,chat_id,dedicated) VALUES(?,?,?,1)",
        params![issue,channel,chat],
    )?;
    status(db, issue)
}

#[derive(Debug)]
pub(crate) struct Topic {
    pub issue: String,
    pub chat: i64,
    pub thread: i64,
    pub dedicated: bool,
    pub create_state: String,
    pub title: Option<String>,
    pub rename_pending: bool,
    pub closed: bool,
    pub nav_id: Option<i64>,
    pub nav_text: Option<String>,
    pub nav_pinned: bool,
    pub nav_uncertain: bool,
}

pub(crate) struct EntryNotice {
    pub issue: String,
    pub text: String,
    pub url: Option<String>,
    pub pending: bool,
}

#[derive(Debug)]
pub(crate) struct NewSession {
    pub prompt: String,
    pub chat: i64,
    pub message: Option<i64>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct RoomInput {
    pub chat: i64,
    pub thread: i64,
    pub message: i64,
    pub parent: Option<i64>,
    pub actor: i64,
    pub actor_name: String,
    pub owner: bool,
    pub targeted: bool,
    pub time: i64,
    pub text: String,
    pub attachment: Option<RoomAttachment>,
    pub problem: Option<String>,
}

enum RoomAdmission {
    Ignore,
    Bound { issue: String, dedicated: bool },
    External,
    EarlyTopic,
}

fn room_admission(
    db: &Connection,
    channel: &str,
    chat: i64,
    thread: i64,
    owner: bool,
    targeted: bool,
) -> Result<RoomAdmission> {
    let forum = configured(db)?.is_some_and(|(scope, id)| scope == channel && id == chat);
    let binding = db
        .query_row(
            "SELECT issue_id,stopped,dedicated FROM telegram_issue_topics
         WHERE channel=? AND chat_id=? AND thread=? AND create_state='confirmed'",
            params![channel, chat, thread],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            },
        )
        .optional()?;
    Ok(match binding {
        Some((issue, false, dedicated))
            if (dedicated && forum) || (!dedicated && !forum && owner && targeted) =>
        {
            RoomAdmission::Bound { issue, dedicated }
        }
        Some(_) => RoomAdmission::Ignore,
        None if forum => {
            if thread > 0 && db.prepare_cached(
                "SELECT 1 FROM telegram_issue_topics WHERE channel=? AND chat_id=? AND dedicated
                 AND NOT stopped AND create_state IN ('pending','uncertain')",
            )?.exists(params![channel,chat])? {
                RoomAdmission::EarlyTopic
            } else {
                RoomAdmission::Ignore
            }
        }
        None if owner && targeted => RoomAdmission::External,
        None => RoomAdmission::Ignore,
    })
}

impl Store {
    pub fn configure_telegram_forum(&mut self, forum: Option<(&str, i64)>) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM telegram_forum", [])?;
        if let Some((channel, chat)) = forum {
            tx.execute(
                "INSERT INTO telegram_forum VALUES(?,?)",
                params![channel, chat],
            )?;
        }
        intake::prune_early_rooms(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn issue_telegram_topic(&self, issue: &str) -> Result<Option<Value>> {
        if !self
            .db
            .prepare_cached("SELECT 1 FROM issues WHERE id=?")?
            .exists([issue])?
        {
            return Ok(None);
        }
        let mut result = status(&self.db, issue)?;
        if result["state"] == "active" && result["dedicated"] == true {
            result["unconfirmed_deliveries"] = json!(reconcile::unconfirmed(&self.db, issue)?);
        }
        Ok(Some(result))
    }

    pub fn include_telegram_topic(&self, issue: &str, body: &mut Value) -> Result<()> {
        let topic = status(&self.db, issue)?;
        if topic["state"] != "unbound" {
            body["telegram_topic"] = topic;
        }
        Ok(())
    }

    pub fn change_telegram_topic(
        &mut self,
        issue: &str,
        operation: &str,
        action: &str,
    ) -> Result<Value> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::apply_telegram_topic(tx, issue, operation, action)
    }

    pub fn create_dedicated_telegram_topic(
        &mut self,
        issue: &str,
        operation: &str,
    ) -> Result<Value> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut current = status(&tx, issue)?;
        if current["dedicated"] == false {
            current["error"] =
                json!("The Issue already has an external Telegram binding, not a dedicated topic");
            return Ok(current);
        }
        let result = Self::apply_telegram_topic(tx, issue, operation, "create")?;
        if let Some(error) = result.get("error") {
            current["error"] = error.clone();
            return Ok(current);
        }
        Ok(result)
    }

    fn apply_telegram_topic(
        tx: Transaction<'_>,
        issue: &str,
        operation: &str,
        action: &str,
    ) -> Result<Value> {
        if let Some((old, verb)) = tx
            .query_row(
                "SELECT issue_id,action FROM telegram_topic_operations WHERE id=?",
                [operation],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            return if old == issue && verb == action {
                status(&tx, issue)
            } else {
                Ok(json!({"error":"operation ID already used for another command"}))
            };
        }
        if !tx
            .prepare_cached("SELECT 1 FROM issues WHERE id=?")?
            .exists([issue])?
        {
            return Ok(json!({"error":"Issue not found"}));
        }
        if action=="stop" {
            tx.execute("UPDATE telegram_issue_topics SET stopped=1 WHERE issue_id=?", [issue])?;
            // Resuming sync is not permission to start a previously stopped
            // blank session. The owner can still start the Issue explicitly.
            tx.execute("UPDATE telegram_issue_entries SET blank_origin=0 WHERE issue_id=?", [issue])?;
        } else if tx.execute(
            "UPDATE telegram_issue_topics SET stopped=0 WHERE issue_id=?1 AND
                (NOT dedicated OR EXISTS(SELECT 1 FROM telegram_forum f
                    WHERE f.channel=telegram_issue_topics.channel AND f.chat_id=telegram_issue_topics.chat_id))",
            [issue],
        )? == 0 {
            if tx.prepare_cached("SELECT 1 FROM telegram_issue_topics WHERE issue_id=?")?.exists([issue])? {
                return Ok(json!({"error":"original Telegram forum configuration required"}));
            }
            if !enabled(&tx)? {return Ok(json!({"error":UNAVAILABLE}));}
            request_topic(&tx,issue)?;
        }
        tx.execute(
            "INSERT INTO telegram_topic_operations VALUES(?,?,?)",
            params![operation, issue, action],
        )?;
        let value = status(&tx, issue)?;
        super::board::commit(tx)?;
        Ok(value)
    }

    pub fn telegram_room_wanted(
        &self,
        channel: &str,
        chat: i64,
        thread: i64,
        owner: bool,
        targeted: bool,
    ) -> Result<bool> {
        Ok(!matches!(
            room_admission(&self.db, channel, chat, thread, owner, targeted)?,
            RoomAdmission::Ignore
        ))
    }

    pub fn telegram_topics(&self, channel: &str, forum: Option<i64>) -> Result<Vec<Topic>> {
        Ok(self.db.prepare_cached(
            "SELECT issue_id,chat_id,thread,dedicated,create_state,synced_title,synced_closed,
                nav_id,nav_text,nav_pinned,nav_uncertain,rename_attempt_title IS NOT NULL
             FROM telegram_issue_topics WHERE channel=?1 AND NOT stopped AND (NOT dedicated OR chat_id=?2)
             ORDER BY rowid",
        )?.query_map(params![channel,forum], |r| Ok(Topic {
            issue:r.get(0)?, chat:r.get(1)?, thread:r.get(2)?, dedicated:r.get(3)?,
            create_state:r.get(4)?, title:r.get(5)?, closed:r.get(6)?, nav_id:r.get(7)?,
            nav_text:r.get(8)?, nav_pinned:r.get(9)?, nav_uncertain:r.get(10)?, rename_pending:r.get(11)?,
        }))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn begin_telegram_topic_create(&self, topic: &Topic) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE telegram_issue_topics SET create_state='uncertain',last_error='Topic creation receipt not confirmed'
             WHERE issue_id=? AND NOT stopped AND dedicated AND create_state='pending'",
            [&topic.issue],
        )? == 1)
    }

    pub fn telegram_topic_created(
        &mut self,
        topic: &Topic,
        thread: i64,
        title: &str,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((channel, stopped)) = tx.query_row(
            "UPDATE telegram_issue_topics SET thread=?2,synced_title=?3,create_state='confirmed',last_error=NULL
             WHERE issue_id=?1 AND chat_id=?4 AND dedicated AND create_state='uncertain'
             RETURNING channel,stopped",
            params![topic.issue,thread,title,topic.chat],
            |r| Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?)),
        ).optional()? {
            tx.execute(
                "UPDATE telegram_issue_entries SET origin_chat=?2,origin_thread=?3
                 WHERE issue_id=?1 AND blank_origin AND origin_thread IS NULL",
                params![topic.issue,topic.chat,thread],
            )?;
            intake::release_topic(&tx, &channel, topic.chat, thread, stopped)?;
        }
        tx.commit()?;
        crate::main_channels::wake_room_intake();
        crate::main_channels::wake_outbound();
        Ok(())
    }

    pub fn retry_telegram_topic_create(&self, topic: &Topic) -> Result<()> {
        self.db.execute("UPDATE telegram_issue_topics SET create_state='pending',last_error='Topic creation failed'
            WHERE issue_id=? AND dedicated AND create_state='uncertain'",[&topic.issue])?;
        Ok(())
    }

    pub fn telegram_topic_live(&self, topic: &Topic) -> Result<bool> {
        Ok(self.db.prepare_cached(
            "SELECT 1 FROM telegram_issue_topics b WHERE issue_id=?1 AND chat_id=?2 AND thread=?3
                AND NOT stopped AND create_state='confirmed' AND (NOT dedicated OR EXISTS(
                    SELECT 1 FROM telegram_forum f WHERE f.channel=b.channel AND f.chat_id=b.chat_id))",
        )?.exists(params![topic.issue,topic.chat,topic.thread])?)
    }

    pub fn sync_telegram_title(&self, topic: &Topic, title: &str) -> Result<()> {
        self.db.execute(
            "UPDATE telegram_issue_topics SET synced_title=?2,rename_attempt_title=NULL WHERE issue_id=?1 AND dedicated",
            params![topic.issue, title],
        )?;
        Ok(())
    }

    pub fn begin_telegram_title_update(&self, topic: &Topic, title: &str) -> Result<()> {
        self.db.execute(
            "UPDATE telegram_issue_topics SET rename_attempt_title=?2 WHERE issue_id=?1 AND dedicated",
            params![topic.issue, title],
        )?;
        Ok(())
    }

    pub fn sync_telegram_closed(&self, topic: &Topic, closed: bool) -> Result<()> {
        self.db.execute(
            "UPDATE telegram_issue_topics SET synced_closed=?2 WHERE issue_id=?1 AND dedicated",
            params![topic.issue, closed],
        )?;
        Ok(())
    }

    pub fn begin_telegram_nav(&self, topic: &Topic) -> Result<bool> {
        Ok(self.db.execute("UPDATE telegram_issue_topics SET nav_uncertain=1
            WHERE issue_id=?1 AND dedicated AND NOT stopped AND nav_id IS NULL AND NOT nav_uncertain",
            [&topic.issue])? == 1)
    }

    pub fn save_telegram_nav(
        &self,
        topic: &Topic,
        id: Option<i64>,
        text: Option<&str>,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE telegram_issue_topics SET nav_id=?2,nav_text=?3,nav_uncertain=0
            WHERE issue_id=?1 AND dedicated",
            params![topic.issue, id, text],
        )?;
        Ok(())
    }

    pub fn pin_telegram_nav(&self, topic: &Topic) -> Result<()> {
        self.db.execute(
            "UPDATE telegram_issue_topics SET nav_pinned=1 WHERE issue_id=? AND dedicated",
            [&topic.issue],
        )?;
        Ok(())
    }

    pub fn telegram_forum_error(
        &self,
        channel: &str,
        chat: i64,
        error: Option<&str>,
    ) -> Result<()> {
        let error = error.map(|reason| format!("Telegram forum verification: {reason}"));
        let changed = self.db.execute(
            "UPDATE telegram_issue_topics SET last_error=?3 WHERE channel=?1 AND chat_id=?2
                 AND dedicated AND NOT stopped AND last_error IS NOT ?3
                 AND (last_error IS NULL OR last_error LIKE 'Telegram forum verification:%')",
            params![channel, chat, error],
        )?;
        if changed != 0 {
            crate::main_channels::wake_outbound();
        }
        Ok(())
    }

    pub fn next_telegram_notice(&self, channel: &str) -> Result<Option<EntryNotice>> {
        // A pending hint and a confirmed link have independent send receipts.
        // The private lane need not wait for a slow Forum verification.
        Ok(self.db.query_row(
            "SELECT e.issue_id,n.number,i.title,b.chat_id,b.thread,b.create_state,
                 e.requires_topic AND b.create_state<>'confirmed' AND NOT b.stopped,
                 e.forum_notice_state
             FROM telegram_issue_entries e JOIN issues i ON i.id=e.issue_id
             JOIN issue_short_numbers n ON n.issue_id=i.id
             LEFT JOIN telegram_issue_topics b ON b.issue_id=i.id
             WHERE e.channel=? AND (
               (e.notice_state=0 AND (NOT e.requires_topic OR b.create_state='confirmed' OR b.stopped))
               OR (e.forum_notice_state=0 AND e.requires_topic AND b.create_state<>'confirmed' AND NOT b.stopped
                 AND ((b.create_state='pending' AND b.last_error IS NOT NULL) OR e.created_at<=unixepoch()-6)))
             ORDER BY n.number LIMIT 1",
            [channel], |r| {
                let number:i64=r.get(1)?;
                let title:String=r.get(2)?;
                let chat:Option<i64>=r.get(3)?;
                let thread:Option<i64>=r.get(4)?;
                let creation:Option<String>=r.get(5)?;
                let pending:bool=r.get(6)?;
                let hinted=r.get::<_,u8>(7)?!=0;
                let prefix=if hinted && creation.as_deref()==Some("confirmed") {"话题已就绪"} else {"已创建"};
                let note=if pending { "\nTelegram 话题尚未就绪，可先在 Tend 查看 Issue。" } else {""};
                Ok(EntryNotice {issue:r.get(0)?,text:format!("{prefix} #{number} · {title}{note}"),
                    url:chat.zip(thread).and_then(|(chat,thread)|topic_link(chat,thread)),pending})
            },
        ).optional()?)
    }

    pub fn mark_telegram_notice(&self, notice: &EntryNotice, state: u8) -> Result<()> {
        let sql = if notice.pending {
            "UPDATE telegram_issue_entries SET forum_notice_state=?2 WHERE issue_id=?1"
        } else {
            "UPDATE telegram_issue_entries SET notice_state=?2 WHERE issue_id=?1"
        };
        self.db.execute(sql, params![notice.issue, state])?;
        Ok(())
    }
}

fn create_issue(
    tx: &Transaction<'_>,
    channel: &str,
    event: &str,
    prompt: &str,
    blank: bool,
    dedicated: bool,
    bind: impl FnOnce(&protocol::CreateIssueReceipt) -> Result<()>,
) -> Result<Admission> {
    Store::create_issue_with_source(
        tx,
        CreateIssue {
            operation_id: crate::main_channels::operation_key(channel, event, "issue"),
            prompt: if blank {
                "新会话".into()
            } else {
                prompt.into()
            },
            title: None,
            category: None,
            repo_ids: vec![],
            record_only: blank,
            create_feishu_group: false,
            requirements: Default::default(),
            create_telegram_topic: dedicated,
        },
        bind,
    )
}

pub(super) fn new_session(
    tx: &Transaction<'_>,
    channel: &str,
    event: &str,
    input: &NewSession,
) -> Result<String> {
    let dedicated = configured(tx)?.is_some_and(|(c, _)| c == channel);
    let blank = input.prompt.is_empty();
    match create_issue(
        tx,
        channel,
        event,
        &input.prompt,
        blank,
        dedicated,
        |receipt| {
            tx.execute(
                "INSERT INTO telegram_issue_entries(issue_id,channel,blank_origin,requires_topic)
            VALUES(?,?,?,?)",
                params![receipt.issue_id, channel, blank && dedicated, dedicated],
            )?;
            if let (Some(message), Some(task)) = (input.message, receipt.task_id.as_deref()) {
                reaction(
                    tx,
                    channel,
                    &receipt.issue_id,
                    input.chat,
                    message,
                    None,
                    Some(task),
                )?;
                tx.execute(
                    "UPDATE telegram_issue_reactions SET in_room=0 WHERE channel=? AND chat=? AND message=?",
                    params![channel, input.chat, message],
                )?;
            }
            Ok(())
        },
    )? {
        Admission::Created(_) => Ok(String::new()),
        Admission::Invalid(reason) => Ok(reason),
        Admission::Conflict => Ok("该消息已用于另一个 Issue。".into()),
    }
}

fn insert_inbox(
    tx: &Connection,
    issue: &str,
    local: &str,
    input: &RoomInput,
    uploads: &[String],
) -> Result<()> {
    tx.execute("INSERT INTO telegram_issue_inbox(issue,provider_id,local_id,author_id,owner) VALUES(?,?,?,?,?)",
        params![issue,input.message,local,input.actor,input.owner])?;
    for upload in uploads {
        tx.execute(
            "INSERT INTO telegram_issue_uploads(local_id,upload_id) VALUES(?,?)",
            params![local, upload],
        )?;
    }
    Ok(())
}

fn reaction(
    tx: &Connection,
    channel: &str,
    issue: &str,
    chat: i64,
    message: i64,
    input: Option<&str>,
    task: Option<&str>,
) -> Result<()> {
    tx.execute("INSERT OR IGNORE INTO telegram_issue_reactions(channel,issue,chat,message,input_id,initial_task)
            VALUES(?,?,?,?,?,?)",params![channel,issue,chat,message,input,task])?;
    Ok(())
}

pub(super) fn ingest(
    tx: &Transaction<'_>,
    channel: &str,
    event: &str,
    input: &RoomInput,
    uploads: &[String],
) -> Result<()> {
    let text = if input.text.trim().is_empty() {
        "收到附件"
    } else {
        input.text.trim()
    };
    let (issue, dedicated) = match room_admission(
        tx,
        channel,
        input.chat,
        input.thread,
        input.owner,
        input.targeted,
    )? {
        RoomAdmission::Bound { issue, dedicated } => (issue, dedicated),
        RoomAdmission::External => {
            create_issue(tx, channel, event, text, false, false, |receipt| {
                tx.execute("INSERT INTO telegram_issue_topics(issue_id,channel,chat_id,thread,dedicated,create_state)
                    VALUES(?,?,?,?,0,'confirmed')",params![receipt.issue_id,channel,input.chat,input.thread])?;
                let (seq,local) = tx.query_row("SELECT c.seq,c.id FROM issues i JOIN chat_messages c ON c.seq=i.source_seq WHERE i.id=?",
                    [&receipt.issue_id], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?;
                insert_inbox(tx, &receipt.issue_id, &local, input, uploads)?;
                crate::chat_uploads::attach(tx, seq, uploads)?;
                reaction(
                    tx,
                    channel,
                    &receipt.issue_id,
                    input.chat,
                    input.message,
                    None,
                    receipt.task_id.as_deref(),
                )
            })?;
            return Ok(());
        }
        RoomAdmission::Ignore | RoomAdmission::EarlyTopic => return Ok(()),
    };
    if tx
        .prepare_cached("SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=?")?
        .exists(params![issue, input.message])?
    {
        return Ok(());
    }
    let blank = if dedicated && input.owner {
        tx.query_row("SELECT c.seq,c.id FROM telegram_issue_entries e JOIN direct_issue_admissions d ON d.issue_id=e.issue_id
            JOIN issues i ON i.id=e.issue_id JOIN chat_messages c ON c.seq=d.source_seq
            WHERE e.issue_id=?1 AND e.channel=?2 AND e.origin_chat=?3 AND e.origin_thread=?4
              AND e.blank_origin AND d.task_id IS NULL AND i.state='open'",
            params![issue,channel,input.chat,input.thread], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).optional()?
    } else {
        None
    };
    if let Some((seq, local)) = blank {
        insert_inbox(tx, &issue, &local, input, uploads)?;
        crate::chat_uploads::attach(tx, seq, uploads)?;
        tx.execute(
            "UPDATE issue_messages SET author='Telegram · 你',text=?2,created_at=?3 WHERE id=?1",
            params![local, text, input.time],
        )?;
        let task = super::feishu_realtime::start_blank(tx, &issue, &local, text)?;
        tx.execute(
            "UPDATE telegram_issue_entries SET blank_origin=0 WHERE issue_id=?",
            [&issue],
        )?;
        reaction(
            tx,
            channel,
            &issue,
            input.chat,
            input.message,
            None,
            Some(&task),
        )?;
        return Ok(());
    }

    let local = protocol::new_id();
    let author = if input.owner {
        "Telegram · 你".into()
    } else {
        format!("Telegram · {}", input.actor_name)
    };
    let now_ms: i64 = tx.query_row(
        "SELECT CAST(unixepoch('subsec')*1000 AS INTEGER)",
        [],
        |r| r.get(0),
    )?;
    let parent = if let Some(parent) = input.parent {
        tx.query_row("SELECT local_id FROM telegram_issue_inbox WHERE issue=?1 AND provider_id=?2
              AND EXISTS(SELECT 1 FROM issue_messages m WHERE m.id=local_id)
            UNION ALL SELECT o.source FROM telegram_issue_parts p JOIN telegram_issue_outbox o ON o.seq=p.seq
              WHERE o.issue=?1 AND p.provider_id=?2 AND o.kind='message_post'
            LIMIT 1",params![issue,parent],|r|r.get::<_,String>(0)).optional()?
    } else {
        None
    };
    insert_inbox(tx, &issue, &local, input, uploads)?;
    tx.execute("INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at,reply_to) VALUES(?,?,'user',?,?,?,?)",
        params![local,issue,author,text,input.time,parent])?;
    if input.owner
        && let Some(parent) = input.parent
    {
        let question=tx.query_row("SELECT o.source FROM telegram_issue_outbox o JOIN telegram_issue_parts p ON p.seq=o.seq
            WHERE o.issue=? AND p.provider_id=? AND o.kind='attention' AND o.version IS NULL",
            params![issue,parent],|r|r.get::<_,String>(0)).optional()?;
        if let Some(id) = question {
            let request = protocol::AnswerIssueAttention {
                operation_id: local.clone(),
                text: text.into(),
            };
            if matches!(
                super::attention::record_issue_answer(tx, &issue, &id, &request, None)?,
                super::attention::IssueReply::Recorded(_)
            ) {
                let answer: String = tx.query_row(
                    "SELECT input_id FROM issue_attention_replies WHERE operation_id=?",
                    [&local],
                    |r| r.get(0),
                )?;
                reaction(
                    tx,
                    channel,
                    &issue,
                    input.chat,
                    input.message,
                    Some(&answer),
                    None,
                )?;
            }
            // An exact stale question is never silently turned into a new command.
            return Ok(());
        }
    }
    let task = if input.owner {
        super::attention::clear_ordinary_for_owner_message(tx, &issue, &local)?;
        coordination::target_task(tx, &issue)?
    } else {
        coordination::latest_task(tx, &issue)?
    };
    let mut summary = if input.owner {
        text.to_owned()
    } else {
        format!("telegram_participant {author} (reference only): {text}")
    };
    for upload in uploads {
        let name: String =
            tx.query_row("SELECT name FROM chat_uploads WHERE id=?", [upload], |r| {
                r.get(0)
            })?;
        summary.push_str(&format!("\nTelegram attachment: {name} (upload {upload})"));
    }
    if let Some(task) = task {
        deliver_input(tx, &task, &local, summary, input.owner, now_ms)?;
        if input.owner {
            reaction(
                tx,
                channel,
                &issue,
                input.chat,
                input.message,
                Some(&local),
                None,
            )?;
        }
    } else {
        tx.execute("INSERT INTO issue_group_unassigned(local_id,issue_id,summary,urgent,received_ms) VALUES(?,?,?,?,?)",
            params![local,issue,summary,input.owner,now_ms])?;
    }
    Ok(())
}

fn deliver_input(
    db: &Connection,
    task: &str,
    local: &str,
    summary: String,
    urgent: bool,
    timestamp: i64,
) -> Result<()> {
    let message = issue_chat::input_message(db, local)?;
    let input = IssueInput {
        input_id: local.into(),
        child_issue_id: message.issue_id.clone(),
        child_task_id: task.into(),
        summary: issue_chat::input_summary(&message, summary),
        cause: IssueInputCause::IssueMessage { message },
    };
    coordination::enqueue_with_window(db, task, input, timestamp, !urgent)?;
    if urgent {
        coordination::prefer_issue_steer(db, task, local)?;
    }
    Ok(())
}

pub(super) fn message_source(
    db: &Connection,
    message: &mut protocol::IssueMessage,
) -> Result<Option<protocol::OwnerMessageSource>> {
    use protocol::{OwnerMessageOrigin as Origin, OwnerMessageSource};
    let source = db
        .query_row(
            "SELECT f.provider_id,b.chat_id,f.author_id,f.owner FROM telegram_issue_inbox f
            JOIN telegram_issue_topics b ON b.issue_id=f.issue WHERE f.local_id=?",
            [&message.id],
            |r| {
                let owner: bool = r.get(3)?;
                Ok(OwnerMessageSource {
                    origin: if owner {
                        Origin::IssueUser
                    } else {
                        Origin::DiscussionMaterial
                    },
                    conversation_id: format!("telegram:{}", r.get::<_, i64>(1)?),
                    message_id: Some(r.get::<_, i64>(0)?.to_string()),
                    operation_id: None,
                    author: message.author.clone(),
                    author_id: Some(r.get::<_, i64>(2)?.to_string()),
                    created_at: message.created_at,
                })
            },
        )
        .optional()?;
    if source.is_some() {
        message.artifacts = db.prepare_cached(
            "SELECT u.id,u.name,u.bytes,1 FROM telegram_issue_uploads f JOIN chat_uploads u ON u.id=f.upload_id
             WHERE f.local_id=? ORDER BY f.rowid"
        )?.query_map([&message.id],super::artifacts::artifact)?.collect::<rusqlite::Result<_>>()?;
    }
    Ok(source)
}
