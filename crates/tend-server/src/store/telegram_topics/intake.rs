//! Admission order is local to a physical Telegram room. The bot's update
//! cursor only waits for this ledger, never for getFile or byte transfer.
use super::{RoomAdmission, RoomInput, Store, ingest, room_admission};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct RoomAttachment {
    pub file_id: String,
    pub file_name: String,
    pub file_size: Option<u64>,
    pub is_photo: bool,
}

pub(crate) struct PendingRoom {
    pub seq: i64,
    pub event: String,
    pub input: RoomInput,
    pub attempts: u32,
}

pub(crate) enum Hydration<'a> {
    Ready(&'a [String]),
    Unavailable(&'a str),
    Rejected(&'a str),
}

pub(crate) struct RoomNotice {
    pub event: String,
    pub chat: i64,
    pub thread: i64,
    pub reply_to: i64,
    pub text: String,
}

pub(crate) enum RoomNoticeOutcome {
    Sent(i64),
    Retry,
    Skipped,
}

fn notice(
    db: &Connection,
    channel: &str,
    event: &str,
    room: &RoomInput,
    reason: &str,
    first_contact: bool,
) -> Result<()> {
    if !room.owner {
        return Ok(());
    }
    match room_admission(
        db,
        channel,
        room.chat,
        room.thread,
        room.owner,
        room.targeted,
    )? {
        RoomAdmission::Bound { issue, .. } => {
            db.execute(
                "INSERT OR IGNORE INTO telegram_issue_outbox(issue,kind,source,detail)
                 VALUES(?,'room_notice',?,?)",
                params![issue, room.message.to_string(), reason],
            )?;
        }
        RoomAdmission::External if first_contact => {
            direct_notice(
                db,
                channel,
                event,
                room.chat,
                room.thread,
                room.message,
                reason,
            )?;
        }
        _ => (),
    }
    Ok(())
}

fn direct_notice(
    db: &Connection,
    channel: &str,
    event: &str,
    chat: i64,
    thread: i64,
    reply_to: i64,
    text: &str,
) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO telegram_room_notices(channel,event,chat,thread,reply_to,text)
         VALUES(?,?,?,?,?,?)",
        params![channel, event, chat, thread, reply_to, text],
    )?;
    Ok(())
}

pub(crate) fn accept(
    tx: &Transaction<'_>,
    channel: &str,
    event: &str,
    room: &RoomInput,
) -> Result<()> {
    let waiting = match room_admission(
        tx,
        channel,
        room.chat,
        room.thread,
        room.owner,
        room.targeted,
    )? {
        RoomAdmission::Ignore => return Ok(()),
        RoomAdmission::EarlyTopic => true,
        _ => false,
    };
    if waiting
        || room.attachment.is_some()
        || tx
            .prepare_cached(
                "SELECT 1 FROM telegram_room_pending WHERE channel=? AND chat=? AND thread=?",
            )?
            .exists(params![channel, room.chat, room.thread])?
    {
        tx.execute(
            "INSERT OR IGNORE INTO telegram_room_pending(channel,chat,thread,event,original,awaiting_topic_until)
             VALUES(?,?,?,?,?,CASE WHEN ? THEN unixepoch()+300 END)",
            params![
                channel,
                room.chat,
                room.thread,
                event,
                serde_json::to_string(room)?,
                waiting,
            ],
        )?;
        Ok(())
    } else if let Some(problem) = &room.problem {
        notice(tx, channel, event, room, problem, true)
    } else {
        ingest(tx, channel, event, room, &[])
    }
}

pub(super) fn release_topic(
    tx: &Transaction<'_>,
    channel: &str,
    chat: i64,
    thread: i64,
    stopped: bool,
) -> Result<()> {
    tx.execute(
        "DELETE FROM telegram_room_pending WHERE channel=? AND chat=? AND thread=?
         AND awaiting_topic_until IS NOT NULL AND (? OR awaiting_topic_until<=unixepoch())",
        params![channel, chat, thread, stopped],
    )?;
    tx.execute(
        "UPDATE telegram_room_pending SET awaiting_topic_until=NULL WHERE channel=? AND chat=? AND thread=?
         AND awaiting_topic_until IS NOT NULL",
        params![channel,chat,thread],
    )?;
    Ok(())
}

pub(super) fn prune_early_rooms(db: &Connection) -> Result<()> {
    if !db
        .prepare_cached(
            "SELECT 1 FROM telegram_room_pending WHERE awaiting_topic_until IS NOT NULL",
        )?
        .exists([])?
    {
        return Ok(());
    }
    db.execute(
        "DELETE FROM telegram_room_pending AS p WHERE p.awaiting_topic_until IS NOT NULL
             AND (p.awaiting_topic_until<=unixepoch() OR NOT EXISTS(
                SELECT 1 FROM telegram_forum f JOIN telegram_issue_topics b
                ON b.channel=f.channel AND b.chat_id=f.chat_id
                WHERE f.channel=p.channel AND f.chat_id=p.chat AND b.dedicated AND NOT b.stopped
                  AND b.create_state IN ('pending','uncertain')
             ))",
        [],
    )?;
    Ok(())
}

impl Store {
    pub fn prune_telegram_early_rooms(&self) -> Result<()> {
        prune_early_rooms(&self.db)
    }

    pub fn next_telegram_room(
        &self,
        channel: &str,
        claimed: &[i64],
    ) -> Result<Option<PendingRoom>> {
        let row = self
            .db
            .query_row(
                "SELECT p.seq,p.event,p.original,p.attempts FROM telegram_room_pending p
             WHERE p.channel=?1 AND p.awaiting_topic_until IS NULL AND p.retry_at<=unixepoch()
               AND p.seq NOT IN (SELECT value FROM json_each(?2))
               AND p.seq=(SELECT min(older.seq) FROM telegram_room_pending older
                   WHERE older.channel=p.channel AND older.chat=p.chat AND older.thread=p.thread)
             ORDER BY p.seq LIMIT 1",
                params![channel, serde_json::to_string(claimed)?],
                |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get(3)?)),
            )
            .optional()?;
        row.map(|(seq, event, raw, attempts)| {
            Ok(PendingRoom {
                seq,
                event,
                input: serde_json::from_str(&raw)?,
                attempts,
            })
        })
        .transpose()
    }

    pub fn defer_telegram_room(&self, pending: &PendingRoom) -> Result<()> {
        let delay = 1i64 << pending.attempts.min(3);
        self.db.execute(
            "UPDATE telegram_room_pending SET attempts=attempts+1,retry_at=unixepoch()+?2 WHERE seq=?1",
            params![pending.seq,delay],
        )?;
        Ok(())
    }

    pub fn finish_telegram_room(
        &mut self,
        channel: &str,
        mut pending: PendingRoom,
        outcome: Hydration<'_>,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match outcome {
            Hydration::Ready(uploads) => {
                if let Some(problem) = &pending.input.problem {
                    notice(&tx, channel, &pending.event, &pending.input, problem, true)?;
                } else {
                    ingest(&tx, channel, &pending.event, &pending.input, uploads)?;
                }
            }
            Hydration::Rejected(reason) => {
                notice(&tx, channel, &pending.event, &pending.input, reason, true)?
            }
            Hydration::Unavailable(reason) => {
                notice(&tx, channel, &pending.event, &pending.input, reason, false)?;
                if !pending.input.owner || !pending.input.text.trim().is_empty() {
                    // Keep the caption useful without presenting a missing original
                    // as readable or starting a Run on a failed file alone.
                    pending
                        .input
                        .text
                        .push_str(&format!("\n\n[Telegram 附件未收到：{reason}]"));
                    ingest(&tx, channel, &pending.event, &pending.input, &[])?;
                }
            }
        }
        tx.execute(
            "DELETE FROM telegram_room_pending WHERE seq=? AND channel=?",
            params![pending.seq, channel],
        )?;
        super::super::board::commit(tx)?;
        Ok(())
    }

    pub fn claim_telegram_room_notice(&self, channel: &str) -> Result<Option<RoomNotice>> {
        let Some(row) = self
            .db
            .query_row(
                "SELECT rowid FROM telegram_room_notices WHERE channel=? AND state='pending'
             AND retry_at<=unixepoch() ORDER BY rowid LIMIT 1",
                [channel],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok(None);
        };
        // Telegram has no send idempotency key. A lost receipt stays fenced,
        // like a main Chat send, rather than risking a second explanation.
        Ok(self
            .db
            .query_row(
                "UPDATE telegram_room_notices SET state='uncertain' WHERE rowid=? AND state='pending'
             RETURNING event,chat,thread,reply_to,text",
                [row],
                |r| {
                    Ok(RoomNotice {
                        event: r.get(0)?,
                        chat: r.get(1)?,
                        thread: r.get(2)?,
                        reply_to: r.get(3)?,
                        text: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn finish_telegram_room_notice(
        &self,
        channel: &str,
        event: &str,
        outcome: RoomNoticeOutcome,
    ) -> Result<()> {
        let (state, provider) = match outcome {
            RoomNoticeOutcome::Sent(id) => ("sent", Some(id)),
            RoomNoticeOutcome::Retry => ("pending", None),
            RoomNoticeOutcome::Skipped => ("skipped", None),
        };
        self.db.execute(
            "UPDATE telegram_room_notices SET state=?,provider_id=?,retry_at=unixepoch()+5
             WHERE channel=? AND event=? AND state='uncertain'",
            params![state, provider, channel, event],
        )?;
        Ok(())
    }
}
