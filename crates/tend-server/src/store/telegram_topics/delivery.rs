use super::{Store, Topic, params};
use crate::store::coordination::{SUPERSEDED_ROOM_PROGRESS, consumed_room_messages};
use crate::store::feishu_groups::review::ordinary_progress;
use crate::store::issue_links::{self, Scope};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

const NOW_MS: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";

fn telegram_progress_followups() -> String {
    let consumed = consumed_room_messages(
        "p.run",
        // Telegram quote answers carry the original provider message on the
        // reaction for the persisted Attention answer input.
        "SELECT f.local_id FROM telegram_issue_reactions x
         JOIN telegram_issue_inbox f ON f.issue=x.issue AND f.provider_id=x.message
         WHERE x.input_id=input.id AND x.issue=p.issue AND x.in_room",
    );
    format!(
        "SELECT f.provider_id FROM ({consumed}) messages
         JOIN telegram_issue_inbox f ON f.local_id=messages.local_id
         WHERE f.issue=p.issue AND f.provider_id>p.provider_id"
    )
}

pub(crate) struct Delivery {
    pub seq: i64,
    pub part: i64,
    pub text: String,
    pub reply: Option<i64>,
    pub artifact: Option<String>,
    pub final_run: Option<String>,
}

pub(crate) struct Progress {
    pub run: String,
    pub provider: Option<i64>,
    pub reply: Option<i64>,
    pub item: String,
    pub text: String,
    pub wait_ms: i64,
}

pub(crate) struct Reaction {
    pub chat: i64,
    pub message: i64,
    pub add: bool,
}

fn now(db: &Connection) -> Result<i64> {
    Ok(db.query_row(&format!("SELECT {NOW_MS}"), [], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn telegram_progress_compares_topic_messages_consumed_by_the_same_run() -> Result<()> {
        for (case, provider, before_reservation, superseded) in [
            ("late", 40, false, true),
            ("early", 25, true, false),
            ("late intake of an earlier post", 25, false, false),
            ("unconfirmed steer", 40, false, false),
            ("queued", 40, false, false),
            ("other topic", 40, false, false),
            ("attention reply", 40, false, true),
        ] {
            let mut store = Store::test_fixture(Path::new(":memory:"))?;
            store.db.execute_batch(r#"
                INSERT INTO main_channel_bindings(id,platform,enabled) VALUES('tg','telegram',1);
                INSERT INTO chat_messages(seq,id,chat_id,text) VALUES(1,'source','main','Work');
                INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Topic',''),('other',1,'Other topic','');
                INSERT INTO telegram_issue_topics(issue_id,channel,chat_id,thread,dedicated,create_state)
                    VALUES('issue','tg',-100,42,1,'confirmed'),('other','tg',-100,43,1,'confirmed');
                INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
                    VALUES('task','issue','implementation','running','[]','[]');
                INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
                INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
                    VALUES('assign','task','runner','{}','accepted',0);
                UPDATE tasks SET current_assignment='assign' WHERE id='task';
                INSERT INTO task_runs(id,assignment_id,task_id,observation)
                    VALUES('run','assign','task','{"phase":{"state":"started"},"input_ids":["initial"]}');
                INSERT INTO issue_inputs(id,task_id,payload,run_id) VALUES
                    ('initial','task','{"kind":"issue_message","message":{"id":"first"}}','run');
                INSERT INTO telegram_issue_inbox(issue,provider_id,local_id,author_id,owner)
                    VALUES('issue',20,'first',56,0);
                INSERT INTO issue_run_commentary VALUES('issue','run','turn','item',1,'Working',42000);
            "#)?;
            let followup = |db: &Connection| -> Result<()> {
                let room = if case == "other topic" {
                    "other"
                } else {
                    "issue"
                };
                db.execute(
                    "INSERT INTO telegram_issue_inbox(issue,provider_id,local_id,author_id,owner)
                     VALUES(?,?,'followup',56,0)",
                    params![room, provider],
                )?;
                let consumed = !matches!(case, "queued" | "unconfirmed steer");
                let payload = if case == "attention reply" {
                    r#"{"kind":"attention_answered","attention_id":"ask"}"#
                } else {
                    r#"{"kind":"issue_message","message":{"id":"followup"}}"#
                };
                db.execute("INSERT INTO issue_inputs(id,task_id,payload,run_id) VALUES('input','task',?,?)",
                    params![payload, consumed.then_some("run")])?;
                if case != "queued" {
                    db.execute("INSERT INTO issue_input_steers(input_id,run_id,receipt_id) VALUES('input','run',?)",
                        [consumed.then_some("ack")])?;
                }
                if case == "attention reply" {
                    db.execute(
                        "INSERT INTO telegram_issue_reactions(channel,issue,chat,message,input_id)
                        VALUES('tg','issue',-100,?,'input')",
                        [provider],
                    )?;
                }
                Ok(())
            };
            let topic = store
                .telegram_topics("tg", Some(-100))?
                .into_iter()
                .find(|topic| topic.issue == "issue")
                .unwrap();
            if before_reservation {
                followup(&store.db)?;
            }
            let mut progress = store.next_telegram_progress(&topic)?.unwrap();
            assert!(store.begin_telegram_progress(&topic, &mut progress)?);
            if !before_reservation {
                followup(&store.db)?;
            }
            store.telegram_progress_sent(&topic, &progress, 30)?;
            store.db.execute_batch(r#"
                UPDATE task_runs SET observation=json_set(observation,'$.phase',json('{"state":"stopped","outcome":"completed"}'));
                INSERT INTO issue_messages(id,issue_id,kind,author,text,run_id)
                    VALUES('answer','issue','agent','Owner','Final answer','run');
                INSERT INTO issue_native_replies(run_id,message_id,user_message_ids) VALUES('run','answer','[]');
                INSERT OR IGNORE INTO telegram_issue_outbox(issue,kind,source) VALUES('issue','message_post','answer');
            "#)?;
            while store.prepare_telegram_delivery(&topic, None)? {}
            let out = store.next_telegram_delivery(&topic)?.unwrap();
            assert_eq!(out.final_run.as_deref(), Some("run"));
            if case != "attention reply" {
                assert_eq!((progress.reply, out.reply), (None, None));
            }
            assert_eq!(
                store.telegram_final_target(&topic, "run", &out)?,
                (!superseded).then_some(30),
                "{case}"
            );
            assert!(store.telegram_completion_pending(&topic, "run")?);
            assert!(store.settled_telegram_progress(&topic)?.is_empty());
            if superseded {
                assert!(store.fence_telegram_delivery(&topic, &out)?);
                assert!(
                    store.settled_telegram_progress(&topic)?.is_empty(),
                    "lost final send receipt"
                );
                assert!(store.telegram_completion_pending(&topic, "run")?);
                store.finish_telegram_part(&topic, &out, 50, false)?;
                assert_eq!(
                    store.settled_telegram_progress(&topic)?,
                    [("run".into(), 30, "↳ 已合并后续追问，见下方回复")]
                );
                assert!(store.telegram_completion_pending(&topic, "run")?);
                store.finish_telegram_progress(&topic, "run")?;
            } else {
                store.finish_telegram_part(&topic, &out, 30, true)?;
                assert!(store.settled_telegram_progress(&topic)?.is_empty());
            }
            assert!(!store.telegram_completion_pending(&topic, "run")?);
        }
        Ok(())
    }

    #[test]
    fn telegram_only_collapses_for_a_report_fully_below_the_latest_consumed_followup() -> Result<()>
    {
        let store = Store::test_fixture(Path::new(":memory:"))?;
        store.db.execute_batch(r#"
            INSERT INTO main_channel_bindings(id,platform,enabled) VALUES('tg','telegram',1);
            INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Work');
            INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Topic','');
            INSERT INTO telegram_issue_topics(issue_id,channel,chat_id,thread,dedicated,create_state)
                VALUES('issue','tg',-100,42,1,'confirmed');
            INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
                VALUES('task','issue','implementation','running','[]','[]');
            INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
            INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
                VALUES('assign','task','runner','{}','accepted',0);
            INSERT INTO task_runs(id,assignment_id,task_id,observation)
                VALUES('run','assign','task','{"phase":{"state":"stopped","outcome":"completed"}}');
            INSERT INTO telegram_issue_progress(issue,run,provider_id) VALUES('issue','run',25);
            INSERT INTO issue_inputs(id,task_id,payload,run_id) VALUES
                ('follow-input','task','{"kind":"issue_message","message":{"id":"follow"}}','run'),
                ('latest-input','task','{"kind":"issue_message","message":{"id":"latest"}}','run');
            INSERT INTO issue_input_steers(input_id,run_id,receipt_id)
                VALUES('follow-input','run','ack-first'),('latest-input','run','ack-last');
            INSERT INTO telegram_issue_inbox(issue,provider_id,local_id,author_id,owner)
                VALUES('issue',40,'follow',42,1),('issue',55,'latest',42,1);
            INSERT INTO runner_operations(id,runner_id,operation) VALUES('report','runner','{"run_id":"run"}');
            INSERT INTO telegram_issue_outbox(seq,issue,kind,source,prepared) VALUES(1,'issue','report_parts','report',1);
            INSERT INTO telegram_issue_parts(seq,part,body,state,provider_id)
                VALUES(1,0,'First','sent',30),(1,1,'Second','sent',31);
        "#)?;
        let topic = store.telegram_topics("tg", Some(-100))?.pop().unwrap();
        let settled = || store.settled_telegram_progress(&topic);
        assert_eq!(settled()?, [("run".into(), 25, "已更新报告")]);

        // Second segment after the latest question, but the first segment
        // only after the older follow-up. The report still straddles the input.
        store
            .db
            .execute("UPDATE telegram_issue_parts SET provider_id=45+part*15", [])?;
        assert_eq!(settled()?, [("run".into(), 25, "已更新报告")]);
        store.db.execute(
            "UPDATE telegram_issue_parts SET provider_id=56 WHERE part=0",
            [],
        )?;
        assert_eq!(settled()?, [("run".into(), 25, SUPERSEDED_ROOM_PROGRESS)]);
        Ok(())
    }

    #[test]
    fn withdrawn_topic_questions_skip_pending_parts_and_keep_existing_receipt_states() -> Result<()>
    {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        store.db.execute_batch(r#"
            INSERT INTO main_channel_bindings(id,platform,enabled) VALUES('tg','telegram',1);
            INSERT INTO chat_messages(seq,id,chat_id,text) VALUES (1,'source','main','Work'),
                (2,'q1','main','Before prepare'),(3,'q2','main','After prepare');
            INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Fixture','Scope');
            INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
                VALUES('task','issue','implementation','waiting','[]','[]');
            INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
            INSERT INTO runner_operations(id,runner_id,operation) VALUES
                ('early','runner','{}'),('late','runner','{}'),('withdraw','runner','{}');
            INSERT INTO issue_messages(id,issue_id,kind,author,text)
                VALUES('feedback','issue','user','user','No decision needed');
            INSERT INTO telegram_issue_topics(issue_id,channel,chat_id,thread,dedicated,create_state)
                VALUES('issue','tg',-100,42,1,'confirmed');
            INSERT INTO attentions(id,issue_id,task_id,source_seq,request,question_seq) VALUES
                ('early','issue','task',1,'{"question":"Before prepare"}',2),
                ('late','issue','task',1,'{"question":"After prepare"}',3);
            INSERT OR IGNORE INTO telegram_issue_outbox(issue,kind,source) VALUES
                ('issue','attention','early'),('issue','attention','late');
            UPDATE attentions SET cleared_by_message_id='feedback' WHERE id='early';
        "#)?;
        let topic = store.telegram_topics("tg", Some(-100))?.pop().unwrap();
        while store.prepare_telegram_delivery(&topic, None)? {}
        let out = store.next_telegram_delivery(&topic)?.unwrap();
        assert!(out.text.contains("After prepare"));
        assert!(store.fence_telegram_delivery(&topic, &out)?);
        store.defer_telegram_part(&out)?;
        store.db.execute_batch(
            "UPDATE attentions SET withdrawal_operation_id='withdraw' WHERE id='late';
             UPDATE telegram_issue_parts SET retry_at=0;
             INSERT INTO telegram_issue_parts(seq,part,body,state,provider_id)
             SELECT seq,1,'original','sent',123 FROM telegram_issue_outbox WHERE source='late'
             UNION ALL SELECT seq,2,'unknown','uncertain',NULL FROM telegram_issue_outbox WHERE source='late';",
        )?;
        assert!(!store.fence_telegram_delivery(&topic, &out)?);
        assert!(store.next_telegram_delivery(&topic)?.is_none());
        assert!(!store.telegram_deliveries_pending(&topic)?);
        let parts = store.db.prepare(
            "SELECT p.state,p.provider_id FROM telegram_issue_parts p JOIN telegram_issue_outbox o ON o.seq=p.seq
             WHERE o.kind='attention' ORDER BY o.source,p.part",
        )?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(
            parts,
            [
                ("skipped".into(), None),
                ("sent".into(), Some(123)),
                ("uncertain".into(), None)
            ]
        );
        Ok(())
    }
}

fn run_target(db: &Connection, topic: &Topic, run: &str) -> Result<Option<i64>> {
    Ok(db.query_row(
        &format!(
            "WITH consumed AS ({})
             SELECT coalesce(f.provider_id,x.message) FROM consumed q
             LEFT JOIN telegram_issue_inbox f ON f.local_id=q.id AND f.issue=:issue AND f.owner
             LEFT JOIN telegram_issue_reactions x ON x.input_id=q.id AND x.issue=:issue AND x.chat=:chat AND x.in_room
             WHERE f.provider_id IS NOT NULL OR x.message IS NOT NULL
             ORDER BY q.phase DESC,q.seq DESC LIMIT 1",
            crate::store::coordination::CONSUMED_INPUTS,
        ),
        rusqlite::named_params!{":run":run,":issue":topic.issue,":chat":topic.chat},
        |r| r.get::<_,i64>(0),
    ).optional()?.or(db.query_row(
        "SELECT x.message FROM telegram_issue_reactions x JOIN task_runs r ON r.task_id=x.initial_task
         WHERE x.issue=?1 AND x.chat=?2 AND x.in_room AND r.id=?3 AND r.id=(
             SELECT first.id FROM task_runs first WHERE first.task_id=r.task_id ORDER BY first.rowid LIMIT 1)
         ORDER BY x.rowid LIMIT 1",
        params![topic.issue,topic.chat,run], |r| r.get(0),
    ).optional()?))
}

impl Store {
    pub fn prepare_telegram_delivery(
        &mut self,
        topic: &Topic,
        origin: Option<&str>,
    ) -> Result<bool> {
        if !self
            .db
            .prepare_cached("SELECT 1 FROM telegram_issue_outbox WHERE issue=? AND NOT prepared")?
            .exists([&topic.issue])?
        {
            return Ok(false);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let next=tx.query_row(
            "SELECT seq,kind,source,version,detail FROM telegram_issue_outbox o
             WHERE issue=? AND NOT prepared
               AND NOT EXISTS(SELECT 1 FROM telegram_issue_topics b WHERE b.issue_id=o.issue AND b.stopped)
             ORDER BY seq LIMIT 1",
            [&topic.issue], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<u32>>(3)?,r.get::<_,Option<String>>(4)?)),
        ).optional()?;
        let Some((seq, kind, source, version, detail)) = next else {
            return Ok(false);
        };
        let mut attachments = Vec::new();
        let render = |text| match origin.filter(|_| topic.dedicated) {
            Some(origin) => issue_links::expand(&tx, Scope::Issue(&topic.issue), origin, text),
            None => Ok(text),
        };
        let (body, reply) = match kind.as_str() {
            "message_post" => {
                let (text, run, parent, suppress, user): (String,Option<String>,Option<String>,bool,bool)=tx.query_row(
                    "SELECT text,run_id,reply_to,EXISTS(SELECT 1 FROM issue_native_replies n
                     WHERE n.message_id=m.id AND (n.result_id IS NOT NULL OR n.explicit_message_id IS NOT NULL)),kind IN ('user','relay')
                     FROM issue_messages m WHERE id=?", [&source],
                    |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)),
                )?;
                let target = if let Some(parent) = parent {
                    tx.query_row(
                        "SELECT provider_id FROM telegram_issue_inbox WHERE local_id=?1 AND issue=?2
                         UNION ALL SELECT p.provider_id FROM telegram_issue_outbox o JOIN telegram_issue_parts p ON p.seq=o.seq
                         WHERE o.source=?1 AND o.issue=?2 AND p.provider_id IS NOT NULL ORDER BY 1 LIMIT 1",
                        params![parent,topic.issue],|r|r.get(0)).optional()?
                } else {
                    None
                };
                let target = if let Some(run) = run {
                    let fallback = run_target(&tx, topic, &run)?;
                    if tx
                        .prepare_cached("SELECT 1 FROM issue_native_replies WHERE message_id=?")?
                        .exists([&source])?
                    {
                        fallback.or(target)
                    } else {
                        target.or(fallback)
                    }
                } else {
                    target
                };
                let body = if suppress || text.trim() == "<silent/>" {
                    None
                } else if user {
                    Some(text)
                } else {
                    Some(render(text)?)
                };
                (body, target)
            }
            "report_parts" => {
                let text: String = tx.query_row(
                    "SELECT summary FROM issue_reports WHERE id=?",
                    [&source],
                    |r| r.get(0),
                )?;
                attachments = tx
                    .prepare_cached(
                        "SELECT artifact_id FROM report_artifacts WHERE report_id=? ORDER BY rowid",
                    )?
                    .query_map([&source], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                let run: Option<String> = tx
                    .query_row(
                        "SELECT operation->>'$.run_id' FROM runner_operations WHERE id=?",
                        [&source],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                let reply = run
                    .as_deref()
                    .map(|run| run_target(&tx, topic, run))
                    .transpose()?
                    .flatten();
                (Some(format!("交付报告\n{}", render(text)?)), reply)
            }
            "attention"
                if topic.dedicated
                    && version.is_none()
                    && tx
                        .prepare_cached(
                            "SELECT 1 FROM attentions WHERE id=? AND
                 (withdrawal_operation_id IS NOT NULL OR cleared_by_message_id IS NOT NULL OR closed_by_user_id IS NOT NULL)",
                        )?
                        .exists([&source])? =>
            {
                (None, None)
            }
            "attention" | "proposal_revision" => {
                let question: String=tx.query_row(
                    "SELECT coalesce(v.question,m.text) FROM attentions a JOIN chat_messages m ON m.seq=a.question_seq
                     LEFT JOIN proposal_versions v ON v.attention_id=a.id AND v.version=?2
                     WHERE a.id=CASE WHEN ?3='attention' THEN ?1 ELSE
                       (SELECT attention_id FROM proposal_versions WHERE operation_id=?1) END",
                    params![source,version,kind],|r|r.get(0))?;
                let question = render(question)?;
                let text = match version {
                    Some(v) => format!("待你决定 · 方案 v{v}\n{question}\n请在 Tend 审阅此版本。"),
                    None => format!("待你决定\n{question}\n请引用本消息作答。"),
                };
                (Some(text), None)
            }
            "room_notice" => (detail, Some(source.parse()?)),
            "artifact" => {
                // A report carries its own originals once, after its text.
                let attached = tx
                    .prepare_cached("SELECT 1 FROM report_artifacts WHERE artifact_id=?")?
                    .exists([&source])?;
                if !attached {
                    attachments.push(source.clone());
                }
                (None, None)
            }
            _ => (None, None),
        };
        let mut parts = Vec::new();
        if let Some(text) = body {
            let text = crate::main_channels::markdown::channel_source(&text);
            if text.encode_utf16().count() <= 4096 {
                if !text.trim().is_empty() {
                    parts.push((text, None));
                }
            } else {
                parts.extend(
                    crate::main_channels::markdown::split_normalized(&text)
                        .into_iter()
                        .map(|text| (text, None)),
                );
            }
        }
        for id in attachments {
            let name: String =
                tx.query_row("SELECT name FROM artifacts WHERE id=?", [&id], |r| r.get(0))?;
            let text = match origin {
                Some(origin) => format!("交付 · {name}\n{origin}{}", protocol::artifact_path(&id)),
                None => format!("交付 · {name}（原件可在 Tend 查看）"),
            };
            parts.push((text, Some(id)));
        }
        for (index, (text, file)) in parts.into_iter().enumerate() {
            tx.execute("INSERT INTO telegram_issue_parts(seq,part,body,reply_to,artifact) VALUES(?,?,?,?,?)",
                params![seq,index,text,reply,file])?;
        }
        tx.execute(
            "UPDATE telegram_issue_outbox SET prepared=1 WHERE seq=?",
            [seq],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn telegram_deliveries_pending(&self, topic: &Topic) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM telegram_issue_outbox o WHERE o.issue=?1
                AND NOT EXISTS(SELECT 1 FROM telegram_issue_silent_deliveries s WHERE s.seq=o.seq)
                AND (NOT o.prepared OR EXISTS(
                    SELECT 1 FROM telegram_issue_parts p WHERE p.seq=o.seq AND p.state='pending')))
              OR EXISTS(SELECT 1 FROM telegram_issue_progress p WHERE p.issue=?1 AND NOT p.finished)",
            [&topic.issue],
            |r| r.get(0),
        )?)
    }

    pub fn telegram_completion_pending(&self, topic: &Topic, run: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT 1 FROM telegram_issue_progress WHERE issue=?1 AND run=?2
                  AND (NOT finished OR send_unconfirmed)
             UNION ALL
             SELECT 1 FROM telegram_issue_outbox o
             LEFT JOIN issue_messages m ON m.id=o.source
             LEFT JOIN runner_operations op ON op.id=o.source
             WHERE o.issue=?1 AND (m.run_id=?2 OR op.operation->>'run_id'=?2)
               AND NOT EXISTS(SELECT 1 FROM telegram_issue_silent_deliveries s WHERE s.seq=o.seq)
               AND (NOT o.prepared OR EXISTS(SELECT 1 FROM telegram_issue_parts p WHERE p.seq=o.seq
                    AND p.state IN ('pending','uncertain'))) LIMIT 1",
            )?
            .exists(params![topic.issue, run])?)
    }

    pub fn telegram_run_active(&self, topic: &Topic) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks t JOIN task_runs r ON r.task_id=t.id
                  AND r.assignment_id=t.current_assignment WHERE t.issue_id=?1
                  AND t.status='running' AND r.observation->>'$.phase.state'='started')",
            [&topic.issue],
            |r| r.get(0),
        )?)
    }

    pub fn next_telegram_delivery(&self, topic: &Topic) -> Result<Option<Delivery>> {
        Ok(self.db.query_row(
            "SELECT p.seq,p.part,p.body,p.reply_to,p.artifact,CASE WHEN o.kind='message_post' THEN n.run_id END
               FROM telegram_issue_outbox o JOIN telegram_issue_parts p ON p.seq=o.seq
               LEFT JOIN issue_native_replies n ON o.source=coalesce(n.explicit_message_id,
                    CASE WHEN n.result_id IS NULL THEN n.message_id END)
               WHERE o.issue=? AND p.state='pending' AND p.retry_at<=unixepoch()
                 AND NOT EXISTS(SELECT 1 FROM telegram_issue_silent_deliveries s WHERE s.seq=o.seq)
                 AND (p.artifact IS NULL OR EXISTS(
                     SELECT 1 FROM artifacts a WHERE a.id=p.artifact AND a.available))
                 AND NOT EXISTS(SELECT 1 FROM telegram_issue_parts prior
                     WHERE prior.seq=o.seq AND prior.part<p.part AND prior.state='pending')
               ORDER BY o.seq,p.part LIMIT 1",
            [&topic.issue], |r|Ok(Delivery{seq:r.get(0)?,part:r.get(1)?,text:r.get(2)?,reply:r.get(3)?,artifact:r.get(4)?,final_run:r.get(5)?}),
        ).optional()?)
    }

    pub fn telegram_final_target(
        &self,
        topic: &Topic,
        run: &str,
        out: &Delivery,
    ) -> Result<Option<i64>> {
        let followups = telegram_progress_followups();
        Ok(self.db.query_row(
            &format!("SELECT provider_id FROM telegram_issue_progress p
             WHERE issue=?1 AND run=?2 AND NOT finished AND NOT fenced AND reply_to IS ?3 AND provider_id IS NOT NULL
               AND (SELECT count(*) FROM telegram_issue_parts WHERE seq=?4)=1
               AND NOT (?5 AND EXISTS({followups}))"),
            params![topic.issue,run,out.reply,out.seq,topic.dedicated], |r|r.get(0),
        ).optional()?)
    }

    pub fn fence_telegram_delivery(&mut self, topic: &Topic, out: &Delivery) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(run) = &out.final_run {
            tx.execute(
                "INSERT INTO telegram_issue_progress(issue,run,fenced,finished) VALUES(?,?,1,1)
                 ON CONFLICT(issue,run) DO UPDATE SET
                    fenced=1,
                    finished=(telegram_issue_progress.finished OR telegram_issue_progress.provider_id IS NULL)",
                params![topic.issue, run],
            )?;
        }
        // Only 'pending' can be skipped: a send with no receipt remains
        // 'uncertain', while a definitive rejection returns to 'pending'.
        let state: Option<String> = tx.query_row(
            "UPDATE telegram_issue_parts SET state=CASE WHEN ?4 AND EXISTS(
                SELECT 1 FROM telegram_issue_outbox o JOIN attentions a ON a.id=o.source
                WHERE o.seq=?1 AND o.kind='attention' AND o.version IS NULL
                  AND (a.withdrawal_operation_id IS NOT NULL OR a.cleared_by_message_id IS NOT NULL OR a.closed_by_user_id IS NOT NULL))
                THEN 'skipped' ELSE 'uncertain' END
             WHERE seq=?1 AND part=?2 AND state='pending'
               AND EXISTS(SELECT 1 FROM telegram_issue_topics b WHERE issue_id=?3 AND NOT stopped)
             RETURNING state",
            params![out.seq,out.part,topic.issue,topic.dedicated],
            |r| r.get(0),
        ).optional()?;
        tx.commit()?;
        Ok(state.as_deref() == Some("uncertain"))
    }

    pub fn finish_telegram_part(
        &mut self,
        topic: &Topic,
        out: &Delivery,
        provider: i64,
        replaced: bool,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE telegram_issue_parts SET state='sent',provider_id=?3 WHERE seq=?1 AND part=?2",
            params![out.seq, out.part, provider],
        )?;
        if replaced && let Some(run) = &out.final_run {
            tx.execute(
                "UPDATE telegram_issue_progress SET finished=1,fenced=1 WHERE issue=? AND run=?",
                params![topic.issue, run],
            )?;
        }
        tx.commit()?;
        crate::main_channels::wake_reactions();
        Ok(())
    }

    pub fn defer_telegram_part(&self, out: &Delivery) -> Result<()> {
        self.db.execute("UPDATE telegram_issue_parts SET state='pending',retry_at=unixepoch()+5 WHERE seq=? AND part=?",
            params![out.seq,out.part])?;
        Ok(())
    }

    pub fn next_telegram_progress(&self, topic: &Topic) -> Result<Option<Progress>> {
        let now = now(&self.db)?;
        let item=self.db.query_row(
            &format!(
            "SELECT r.id,p.provider_id,p.reply_to,c.turn_id || ':' || c.item_id,c.text,
                    max(0,coalesce(p.edit_after,0)-?2)
             FROM tasks t JOIN task_runs r ON r.task_id=t.id AND r.assignment_id=t.current_assignment
             JOIN issue_run_commentary c ON c.run_id=r.id AND (c.turn_id,c.item_id)=(
                 SELECT last.turn_id,last.item_id FROM issue_run_commentary last
                 WHERE last.run_id=r.id AND last.text<>'' ORDER BY last.seq DESC,last.item_id LIMIT 1)
             LEFT JOIN telegram_issue_progress p ON p.issue=t.issue_id AND p.run=r.id
             WHERE t.issue_id=?1 AND t.status='running' AND r.observation->>'$.phase.state'='started'
               AND {}
               AND (p.run IS NULL OR (NOT p.finished AND NOT p.fenced AND p.provider_id IS NOT NULL
                  AND p.item IS NOT (c.turn_id || ':' || c.item_id)))
             ORDER BY c.seq DESC LIMIT 1",
            ordinary_progress("r.id")),
            params![topic.issue,now],
            |r| Ok(Progress{run:r.get(0)?,provider:r.get(1)?,reply:r.get(2)?,item:r.get(3)?,text:r.get(4)?,wait_ms:r.get(5)?}),
        ).optional()?;
        Ok(item)
    }

    pub fn begin_telegram_progress(&self, topic: &Topic, p: &mut Progress) -> Result<bool> {
        p.reply = run_target(&self.db, topic, &p.run)?;
        // Persist uncertainty separately from the no-replay fence. A crash
        // before the receipt must not count as confirmed progress settlement.
        Ok(self.db.execute(
            &format!(
            "INSERT OR IGNORE INTO telegram_issue_progress(issue,run,reply_to,fenced,finished,send_unconfirmed)
             SELECT ?1,?2,?3,1,1,1 WHERE EXISTS(SELECT 1 FROM telegram_issue_topics
                 WHERE issue_id=?1 AND NOT stopped)
               AND EXISTS(SELECT 1 FROM task_runs WHERE id=?2 AND observation->>'$.phase.state'='started')
               AND {}", ordinary_progress("?2")),
            params![topic.issue,p.run,p.reply],
        )?==1)
    }

    pub fn telegram_progress_sent(&self, topic: &Topic, p: &Progress, provider: i64) -> Result<()> {
        self.db.execute("UPDATE telegram_issue_progress SET provider_id=?3,item=?4,
              edit_after=CAST(unixepoch('subsec')*1000 AS INTEGER)+1750,fenced=0,finished=0,send_unconfirmed=0
              WHERE issue=?1 AND run=?2",
            params![topic.issue,p.run,provider,p.item])?;
        crate::main_channels::wake_reactions();
        Ok(())
    }

    pub fn telegram_progress_not_sent(&self, topic: &Topic, run: &str) -> Result<()> {
        self.db.execute(
            "UPDATE telegram_issue_progress SET send_unconfirmed=0 WHERE issue=? AND run=?",
            params![topic.issue, run],
        )?;
        Ok(())
    }

    pub fn settled_telegram_progress(
        &self,
        topic: &Topic,
    ) -> Result<Vec<(String, i64, &'static str)>> {
        let followups = telegram_progress_followups();
        // Report order distinguishes no report, a delivered report, and a
        // complete report entirely below the latest consumed follow-up.
        Ok(self.db.prepare_cached(&format!(
            "WITH candidates AS (
                SELECT p.issue,p.run,p.provider_id,
                    CASE WHEN ?2 AND r.observation->>'$.phase.outcome' IS 'completed'
                        THEN (SELECT max(provider_id) FROM ({followups})) END AS latest_followup
                FROM telegram_issue_progress p JOIN task_runs r ON r.id=p.run
                WHERE p.issue=?1 AND NOT p.finished AND p.provider_id IS NOT NULL
                  AND r.observation->>'$.phase.state'='stopped'
            ), ready AS (
                SELECT c.run,c.provider_id,c.latest_followup,
                    coalesce((SELECT max(CASE WHEN c.latest_followup IS NOT NULL AND NOT EXISTS(
                          SELECT 1 FROM telegram_issue_parts part WHERE part.seq=o.seq
                            AND (part.provider_id IS NULL OR part.provider_id<=c.latest_followup))
                          THEN 2 ELSE 1 END)
                      FROM telegram_issue_outbox o JOIN runner_operations op ON op.id=o.source
                      WHERE o.issue=c.issue AND o.kind='report_parts' AND op.operation->>'$.run_id'=c.run
                        AND EXISTS(SELECT 1 FROM telegram_issue_parts part WHERE part.seq=o.seq AND part.state='sent')
                        AND NOT EXISTS(SELECT 1 FROM telegram_issue_parts part WHERE part.seq=o.seq AND part.state<>'sent')
                    ),0) AS report_order,
                    c.latest_followup IS NOT NULL AND EXISTS(
                        SELECT 1 FROM telegram_issue_outbox o JOIN issue_native_replies n ON n.run_id=c.run
                        WHERE o.issue=c.issue AND o.source=n.message_id AND n.explicit_message_id IS NULL AND n.result_id IS NULL
                          AND EXISTS(SELECT 1 FROM telegram_issue_parts part WHERE part.seq=o.seq AND part.state='sent')
                          AND NOT EXISTS(SELECT 1 FROM telegram_issue_parts part WHERE part.seq=o.seq
                            AND (part.state<>'sent' OR part.provider_id IS c.provider_id))
                    ) AS native_reply
                FROM candidates c
                WHERE NOT EXISTS(
                     SELECT 1 FROM telegram_issue_outbox o
                     LEFT JOIN issue_native_replies n ON n.run_id=c.run
                     LEFT JOIN runner_operations op ON op.id=o.source AND o.kind='report_parts'
                     WHERE o.issue=c.issue AND (o.source=coalesce(n.explicit_message_id,
                        CASE WHEN n.result_id IS NULL THEN n.message_id END) OR op.operation->>'$.run_id'=c.run)
                       AND (NOT o.prepared OR EXISTS(SELECT 1 FROM telegram_issue_parts part
                            WHERE part.seq=o.seq AND (part.state='pending' OR (c.latest_followup IS NOT NULL AND part.state='uncertain')))))
            ) SELECT run,provider_id,report_order=2 OR native_reply,report_order>0 FROM ready LIMIT 16",
        ))?.query_map(params![topic.issue,topic.dedicated],|r|{
            let status = if r.get::<_, bool>(2)? {
                SUPERSEDED_ROOM_PROGRESS
            } else if r.get::<_, bool>(3)? {
                "已更新报告"
            } else {
                "本轮已结束"
            };
            Ok((r.get(0)?,r.get(1)?,status))
        })?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn finish_telegram_progress(&self, topic: &Topic, run: &str) -> Result<()> {
        self.db.execute(
            "UPDATE telegram_issue_progress SET finished=1,fenced=1 WHERE issue=? AND run=?",
            params![topic.issue, run],
        )?;
        Ok(())
    }

    pub fn next_telegram_reaction(&self, channel: &str) -> Result<Option<Reaction>> {
        Ok(self.db.query_row(
            "WITH desired AS (
                 SELECT x.chat,x.message,x.attempted,x.applied,
                     NOT coalesce(b.stopped,0) AND i.state='open'
                      AND NOT EXISTS(SELECT 1 FROM telegram_issue_progress p
                        WHERE p.issue=i.id AND p.run=r.id AND p.provider_id IS NOT NULL)
                      AND (
                          (r.id IS NULL AND coalesce(t.status,'waiting') NOT IN ('failed','cancelled','completed'))
                          OR r.observation->>'$.phase.state'='started'
                          OR (r.observation->>'$.phase.outcome'='completed' AND EXISTS(
                               SELECT 1 FROM telegram_issue_outbox o
                               LEFT JOIN issue_native_replies n ON n.run_id=r.id
                               LEFT JOIN runner_operations op ON op.id=o.source AND o.kind='report_parts'
                               WHERE o.issue=x.issue AND (
                                  o.source=coalesce(n.explicit_message_id,
                                       CASE WHEN n.result_id IS NULL THEN n.message_id END)
                                  OR op.operation->>'$.run_id'=r.id)
                                 AND (NOT o.prepared OR EXISTS(SELECT 1 FROM telegram_issue_parts p
                                     WHERE p.seq=o.seq AND p.state='pending' AND p.part=0))
                          ))
                      ) AS want
                 FROM telegram_issue_reactions x JOIN issues i ON i.id=x.issue
                 LEFT JOIN telegram_issue_topics b ON b.issue_id=x.issue
                 LEFT JOIN issue_inputs q ON q.id=x.input_id
                 LEFT JOIN tasks t ON t.id=coalesce(q.task_id,x.initial_task)
                 LEFT JOIN task_runs r ON r.id=coalesce(q.run_id,
                     (SELECT first.id FROM task_runs first WHERE first.task_id=x.initial_task ORDER BY rowid LIMIT 1))
                 WHERE x.channel=?1 AND NOT x.finished AND retry_at<=unixepoch()
             ) SELECT chat,message,want FROM desired
               WHERE (want AND NOT applied) OR NOT want ORDER BY chat,message LIMIT 1",
            [channel], |r|Ok(Reaction{chat:r.get(0)?,message:r.get(1)?,add:r.get(2)?}),
        ).optional()?)
    }

    pub fn begin_telegram_reaction(&self, channel: &str, action: &Reaction) -> Result<bool> {
        let attempted: bool=self.db.query_row(
            "SELECT attempted FROM telegram_issue_reactions WHERE channel=? AND chat=? AND message=?",
            params![channel,action.chat,action.message],|r|r.get(0))?;
        self.db.execute(
            "UPDATE telegram_issue_reactions SET attempted=1 WHERE channel=? AND chat=? AND message=?",
            params![channel,action.chat,action.message])?;
        Ok(action.add || attempted)
    }

    pub fn finish_telegram_reaction(
        &self,
        channel: &str,
        action: &Reaction,
        ok: bool,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE telegram_issue_reactions SET applied=CASE WHEN ?4 THEN ?5 ELSE applied END,
             finished=(?4 AND NOT ?5),retry_at=CASE WHEN ?4 THEN 0 ELSE unixepoch()+5 END
             WHERE channel=?1 AND chat=?2 AND message=?3",
            params![channel, action.chat, action.message, ok, action.add],
        )?;
        Ok(())
    }
}
