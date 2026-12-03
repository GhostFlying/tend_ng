use super::Store;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

// The ordinary queue is FIFO, even when the active original has scrolled off
// the latest page. Include its frontier in the conditional page response.
pub(super) fn queue(db: &Connection) -> Result<protocol::MainQueue> {
    let head = db.query_row(
        "SELECT i.seq,p.accepted FROM router_inputs i LEFT JOIN main_processing_inputs p ON p.input=i.seq
         WHERE i.chat_id='main' AND i.outcome IS NULL AND i.report_id IS NULL
           AND i.attention_id IS NULL AND i.external_batch IS NULL ORDER BY i.seq LIMIT 1",
        [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,Option<bool>>(1)?)))
        .optional()?;
    Ok(protocol::MainQueue {
        first_pending: head.map(|(seq, _)| seq),
        activity: head.and_then(|(_, accepted)| accepted).map(|accepted| {
            if accepted {
                protocol::MainActivity::Accepted
            } else {
                protocol::MainActivity::Processing
            }
        }),
    })
}

pub(super) fn started(db: &Connection, attempt: &str) -> Result<()> {
    let source: Option<String> = db
        .query_row(
            "INSERT INTO main_processing_inputs(input,source)
         SELECT i.seq,m.id FROM router_attempts a JOIN router_inputs i ON i.seq=a.seq
         JOIN chat_messages m ON m.seq=i.message_seq
         WHERE a.id=?1 AND a.turn_id IS NOT NULL AND i.chat_id='main' AND i.outcome IS NULL
           AND i.report_id IS NULL AND i.attention_id IS NULL AND i.external_batch IS NULL
           AND NOT EXISTS(SELECT 1 FROM discussion_handoffs h WHERE h.message_id=m.id)
         ON CONFLICT(input) DO NOTHING RETURNING source",
            [attempt],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(source) = source {
        db.execute(
            "INSERT INTO main_processing_reactions(binding,source)
                    SELECT id,?1 FROM main_channel_bindings WHERE enabled",
            [source],
        )?;
    }
    Ok(())
}

pub(super) fn acceptance(db: &Connection, source: &str, reply: &str) -> Result<()> {
    if db.execute(
        "UPDATE main_processing_inputs SET accepted=1 WHERE source=?1",
        [source],
    )? != 0
    {
        settles(db, source, reply, false)?;
    }
    Ok(())
}

fn settles(db: &Connection, source: &str, reply: &str, is_final: bool) -> Result<()> {
    db.execute(
        "UPDATE main_channel_events SET settles_source=?1,settles_final=?3
         WHERE binding IN (SELECT binding FROM main_processing_reactions WHERE source=?1)
           AND message=?2 AND kind='message'",
        params![source, reply, is_final],
    )?;
    Ok(())
}

pub(super) fn finished(
    db: &Connection,
    input: i64,
    final_replies: &[String],
    failed: bool,
) -> Result<()> {
    let source: Option<String> = db
        .query_row(
            "DELETE FROM main_processing_inputs WHERE input=?1 RETURNING source",
            [input],
            |r| r.get(0),
        )
        .optional()?;
    let Some(source) = source else { return Ok(()) };
    for reply in final_replies {
        settles(db, &source, reply, true)?;
    }
    // A late mirror can no longer start a reaction. An attempted add (even
    // without its response) still needs cleanup on this exact target.
    db.execute(
        "DELETE FROM main_processing_reactions WHERE source=?1 AND target IS NULL",
        [&source],
    )?;
    db.execute("UPDATE main_processing_reactions AS r SET phase=CASE WHEN ?2 OR NOT EXISTS(
                    SELECT 1 FROM main_channel_events e WHERE e.binding=r.binding AND e.settles_source=r.source)
                THEN 'clear' ELSE 'waiting' END, retry_after=0
                WHERE source=?1 AND phase='active'", params![source,failed])?;
    Ok(())
}

pub(super) fn delivery_progress(db: &Connection, event: i64) -> Result<()> {
    db.execute("UPDATE main_processing_reactions SET phase='clear',retry_after=0
        WHERE (binding,source) IN (
            SELECT e.binding,e.settles_source FROM main_channel_events e
            WHERE e.seq=?1 AND e.prepared AND e.settles_source IS NOT NULL
              AND NOT EXISTS(SELECT 1 FROM main_channel_parts rest WHERE rest.event=e.seq AND rest.state!='sent')
              AND (NOT e.settles_final OR NOT EXISTS(
                SELECT 1 FROM main_channel_events other WHERE other.binding=e.binding AND other.settles_source=e.settles_source
                  AND other.settles_final AND (NOT other.prepared OR EXISTS(
                    SELECT 1 FROM main_channel_parts part WHERE part.event=other.seq AND part.state!='sent')))))",
        [event])?;
    Ok(())
}

pub(crate) struct Reaction {
    pub source: String,
    pub target: String,
    pub add: bool,
}

impl Store {
    pub fn next_processing_reaction(&mut self, binding: &str) -> Result<Option<Reaction>> {
        // A single worker owns each binding. Persist the exact target before
        // I/O, including across a lost add response or a Server restart.
        let action = self.db.query_row(
            "WITH candidates AS (
                SELECT source,phase,coalesce(target,
                   (SELECT m.provider_id FROM main_channel_map m WHERE m.binding=r.binding AND m.message=r.source AND m.incoming AND m.individual_reaction),
                   (SELECT p.remote FROM main_channel_events e JOIN main_channel_parts p ON p.event=e.seq
                    WHERE e.binding=r.binding AND e.message=r.source AND e.kind='message' ORDER BY p.seq LIMIT 1)
                ) AS remote FROM main_processing_reactions r WHERE binding=?1 AND retry_after<=unixepoch()
                    AND ((phase='clear' AND target IS NOT NULL) OR (phase='active' AND NOT applied))
             ) SELECT source,phase='active',remote FROM candidates WHERE remote IS NOT NULL
               ORDER BY phase='clear' DESC,source LIMIT 1", [binding],
            |r| Ok(Reaction {source:r.get(0)?, add:r.get(1)?,target:r.get(2)?})).optional()?;
        if let Some(action) = &action
            && action.add
            && self.db.execute(
                "UPDATE main_processing_reactions SET target=?3 WHERE binding=?1 AND source=?2
                 AND phase='active' AND NOT applied AND (target IS NULL OR target=?3)",
                params![binding, action.source, action.target],
            )? == 0
        {
            // The Router settled after the mapping lookup.
            return Ok(None);
        }
        Ok(action)
    }

    pub fn still_wants_processing(&self, binding: &str, action: &Reaction) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM main_processing_reactions WHERE binding=?1 AND source=?2
             AND target=?3 AND phase='active' AND NOT applied)",
            params![binding, action.source, action.target],
            |r| r.get(0),
        )?)
    }

    pub fn processing_reaction_result(
        &self,
        binding: &str,
        action: &Reaction,
        ok: bool,
    ) -> Result<()> {
        let query = if !ok {
            "UPDATE main_processing_reactions SET retry_after=unixepoch()+5 WHERE binding=?1 AND source=?2 AND target=?3"
        } else if action.add {
            "UPDATE main_processing_reactions SET applied=1 WHERE binding=?1 AND source=?2 AND target=?3 AND phase='active'"
        } else {
            "DELETE FROM main_processing_reactions WHERE binding=?1 AND source=?2 AND target=?3 AND phase='clear'"
        };
        self.db
            .execute(query, params![binding, action.source, action.target])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::main_channels::ResolveDelivery;
    use codex_app::Answer;

    #[test]
    fn ambiguous_first_block_waits_for_its_original_channel_receipt() -> Result<()> {
        let root = super::super::feishu_usage::tests::TempDir::new()?;
        let path = root.0.join("channels.sqlite");
        let mut store = Store::test_fixture(&path)?;
        let binding = "telegram:fixture";
        store.configure_main_channels(&[("telegram", binding.into())])?;
        store.accept_from_client(
            "main",
            &protocol::SendMessage {
                operation_id: "request".into(),
                text: "check".into(),
                reply_to: None,
                attachment_ids: vec![],
            },
            Some("web"),
        )?;
        let input = store.next_input("main")?.unwrap();
        store.db.execute(
            "INSERT INTO router_attempts(seq,number,id,thread_id,turn_id)
                          VALUES(?1,1,'attempt','thread','turn')",
            [input.seq],
        )?;
        started(&store.db, "attempt")?;
        let (mirror, _) = store
            .next_channel_part(binding, &path, None, false, None)?
            .unwrap();
        assert!(store.finish_channel_part(mirror, &["10".into()])?);
        let add = store.next_processing_reaction(binding)?.unwrap();
        assert!(add.add && add.target == "10");
        store.processing_reaction_result(binding, &add, true)?;
        store.finish(
            input.seq,
            &[
                Answer {
                    item_id: "one",
                    text: "first block",
                },
                Answer {
                    item_id: "two",
                    text: "last visible block",
                },
                Answer {
                    item_id: "three",
                    text: "<!-- stripped by the channel renderer -->",
                },
            ],
            None,
        )?;
        let (unknown, _) = store
            .next_channel_part(binding, &path, None, false, None)?
            .unwrap();
        store.fail_channel_part(unknown, true)?;
        let (last, _) = store
            .next_channel_part(binding, &path, None, false, None)?
            .unwrap();
        assert!(store.finish_channel_part(last, &["12".into()])?);
        assert!(
            store
                .next_channel_part(binding, &path, None, false, None)?
                .is_none()
        );
        assert!(store.next_processing_reaction(binding)?.is_none());
        drop(store);
        let mut store = Store::open(&path)?;
        assert!(store.resolve_channel_delivery(
            unknown,
            ResolveDelivery::Received {
                provider_id: "11".into()
            }
        )?);
        let clear = store.next_processing_reaction(binding)?.unwrap();
        assert!(!clear.add && clear.target == "10");
        store.processing_reaction_result(binding, &clear, true)?;
        started(&store.db, "attempt")?;
        assert!(store.next_processing_reaction(binding)?.is_none());
        Ok(())
    }
}
