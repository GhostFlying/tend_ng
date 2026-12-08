use super::*;
use crate::store::Store;
use rusqlite::Connection;
use std::{fs, path::PathBuf, process::Command};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Result<Self> {
        let path = std::env::temp_dir().join(format!("tend-schema-{}", protocol::new_id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn version(db: &Connection) -> Result<i64> {
    Ok(db.pragma_query_value(None, "user_version", |r| r.get(0))?)
}

fn migrate(db: &mut Connection, steps: &[Migration]) -> Result<()> {
    let tx = db.transaction()?;
    apply(&tx, steps)?;
    tx.commit()?;
    Ok(())
}

#[test]
fn schema_128_seeds_link_review_baselines_without_delivering_history() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(127 - BASELINE) as usize])?;
    assert_eq!(version(&db)?, 127);
    db.execute_batch(
        r#"INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Work');
         INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Title','Scope');
         INSERT INTO pulls(url,repository,number,provider,facts,due_at) VALUES
           ('gh','example/guide',73,'github','{"state":"open"}',unixepoch()+300),
           ('mr','example/guide',204,'codebase',NULL,unixepoch()+300);
         INSERT INTO issue_pulls VALUES('issue','gh'),('issue','mr');"#,
    )?;
    migrate(&mut db, &MIGRATIONS[..(128 - BASELINE) as usize])?;
    assert_eq!(version(&db)?, 128);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pull_review_links WHERE issue_id='issue'
          AND NOT baseline_ready AND head_sha IS NULL AND NOT review_passed AND approved_by='[]'",
            [],
            |r| r.get::<_, u32>(0),
        )?,
        2
    );
    assert!(
        db.prepare("SELECT 1 FROM pulls WHERE url='gh' AND due_at<=unixepoch()")?
            .exists([])?
    );
    assert!(
        !db.prepare("SELECT 1 FROM external_deliveries")?
            .exists([])?
    );
    Ok(())
}

#[test]
fn schema_127_preserves_old_room_progress_without_guessing_inbox_watermarks() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(126 - BASELINE) as usize])?;
    assert_eq!(version(&db)?, 126);
    db.execute_batch(
        "INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Work');
         INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Title','Scope');
         INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
            VALUES('task','issue','implementation','running','[]','[]');
         INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
         INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
            VALUES('assign','task','runner','{}','accepted',0);
         INSERT INTO task_runs(id,assignment_id,task_id,observation)
            VALUES('live','assign','task','{}'),('closed','assign','task','{}');
         INSERT INTO issue_group_bindings(id,issue_id,chat_id,state,creation_key)
            VALUES('bind','issue','oc_fixture','active','key');
         INSERT INTO main_channel_bindings(id,platform,enabled) VALUES('tg','telegram',1);
         INSERT INTO telegram_issue_topics(issue_id,channel,chat_id,thread,dedicated,create_state)
            VALUES('issue','tg',-100,42,1,'confirmed');
         INSERT INTO issue_group_progress(binding,run_id,provider_id,attempt_thread,pending_text,finished)
            VALUES('bind','live',NULL,'','Frozen send',0),('bind','closed','om_progress','',NULL,1);
         INSERT INTO issue_group_outbox(seq,binding,kind,source,provider_id)
            VALUES(1,'bind','report_parts','report','om_old_part');
         INSERT INTO issue_group_report_parts(seq,part,provider_id) VALUES(1,1,'om_old_part');
         INSERT INTO telegram_issue_progress(issue,run,provider_id,send_unconfirmed,fenced,finished)
            VALUES('issue','live',NULL,1,1,1),('issue','closed',10,0,1,1);",
    )?;

    for _ in 0..2 {
        migrate(&mut db, &MIGRATIONS[..(127 - BASELINE) as usize])?;
        assert_eq!(version(&db)?, 127);
        let invalid = db.query_row(
            "SELECT 4 - (
                (SELECT count(*) FROM issue_group_progress WHERE binding='bind' AND inbox_rowid IS NULL AND provider_sent_ms IS NULL AND
                    ((run_id='live' AND provider_id IS NULL AND NOT finished AND pending_text='Frozen send' AND attempt_thread='')
                    OR (run_id='closed' AND provider_id='om_progress' AND finished))) +
                (SELECT count(*) FROM telegram_issue_progress WHERE issue='issue' AND fenced AND finished AND
                    ((run='live' AND provider_id IS NULL AND send_unconfirmed)
                    OR (run='closed' AND provider_id=10 AND NOT send_unconfirmed))))",
            [],
            |r| r.get::<_, i64>(0),
        )?;
        assert_eq!(invalid, 0);
        assert!(
            db.prepare(
                "SELECT 1 FROM issue_group_report_parts WHERE seq=1 AND part=1
                            AND provider_id='om_old_part' AND provider_sent_ms IS NULL"
            )?
            .exists([])?
        );
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    }
    Ok(())
}

#[test]
fn completion_upgrade_preserves_only_live_legacy_progress_uncertainty() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(125 - BASELINE) as usize])?;
    assert_eq!(version(&db)?, 125);
    db.execute_batch(
        r#"INSERT INTO chat_messages(id,chat_id,text) VALUES('seed','main','Fixture');
        INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
        INSERT INTO main_channel_bindings(id,platform,enabled) VALUES('telegram','telegram',1),('old-telegram','telegram',0);
        INSERT INTO telegram_forum(channel,chat_id) VALUES('telegram',-100123);
        CREATE TEMP TABLE sample(id TEXT, phase TEXT, dedicated INTEGER, stopped INTEGER, provider INTEGER);
        INSERT INTO sample VALUES
            ('live','started',1,0,NULL),('received','started',1,0,1001),
            ('historical','stopped',1,0,NULL),('external','started',0,0,NULL),
            ('disabled','started',1,1,NULL),('replaced','started',1,0,NULL),
            ('synthetic','stopped',1,0,NULL),('no-forum','started',1,0,NULL);
        INSERT INTO issues(id,source_seq,title,objective) SELECT id,1,id,'' FROM sample;
        INSERT INTO telegram_issue_topics(issue_id,channel,chat_id,thread,dedicated,stopped,create_state)
          SELECT id,CASE WHEN id='no-forum' THEN 'old-telegram' ELSE 'telegram' END,
            CASE WHEN dedicated THEN -100123 ELSE -100456 END,rowid,dedicated,stopped,'confirmed' FROM sample;
        INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
          SELECT id,id,'implementation',CASE phase WHEN 'started' THEN 'running' ELSE 'completed' END,'[]','[]' FROM sample;
        INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
          SELECT id,id,'runner','{}','accepted',0 FROM sample;
        UPDATE tasks SET current_assignment=id WHERE id<>'replaced';
        INSERT INTO task_runs(id,assignment_id,task_id,observation)
          SELECT id,id,id,json_object('turn_id','turn','phase',json_object('state',phase)) FROM sample;
        INSERT INTO telegram_issue_progress(issue,run,provider_id,fenced,finished)
          SELECT id,id,provider,1,1 FROM sample;"#,
    )?;
    migrate(&mut db, MIGRATIONS)?;
    migrate(&mut db, MIGRATIONS)?;
    let unresolved = db
        .prepare("SELECT run FROM telegram_issue_progress WHERE send_unconfirmed ORDER BY run")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(unresolved, ["disabled", "live", "no-forum"]);
    assert_eq!(
        db.query_row(
            "SELECT provider_id FROM telegram_issue_progress WHERE run='received'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        1001
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM telegram_issue_progress WHERE fenced AND finished",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        8
    );
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn board_backlog_upgrade_reprojects_open_rows_without_inventing_entry_times() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(123 - BASELINE) as usize])?;
    assert_eq!(version(&db)?, 123);
    db.execute_batch(
        "INSERT INTO chat_messages(id,chat_id,text) VALUES('seed','main','Fixture');
         INSERT INTO issues(id,source_seq,title,objective,state,board_stage,board_entered_at,parent_issue_id) VALUES
            ('a-idle',1,'Fixture','','open','backlog',100,NULL),
            ('child',1,'Fixture','','open',NULL,NULL,'a-idle'),
            ('unstarted',1,'Fixture','','open','backlog',200,NULL),
            ('parked',1,'Fixture','','open','backlog',300,NULL),
            ('scheduled',1,'Fixture','','open','backlog',400,NULL),
            ('queued',1,'Fixture','','open','todo',450,NULL),
            ('terminal',1,'Fixture','','closed',NULL,NULL,NULL),
            ('z-idle',1,'Fixture','','open','backlog',500,NULL);
         INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) VALUES
            ('child-work','child','implementation','failed','[]','[]'),
            ('parked-work','parked','implementation','completed','[]','[]'),
            ('scheduled-work','scheduled','implementation','completed','[]','[]'),
            ('queued-work','queued','implementation','schedule_queued','[]','[]'),
            ('z-work','z-idle','implementation','completed','[]','[]');
         INSERT INTO issue_parks(issue_id) VALUES('parked');
         INSERT INTO issue_schedules(issue_id,name,objective,timezone,rule,notify,creator,creator_ref,state)
            VALUES ('scheduled','sample','','UTC','hourly','none','router','seed','paused'),
                   ('queued','sample','','UTC','hourly','none','router','seed','paused');
         INSERT INTO schedule_occurrences(schedule,planned_ms,manual,task_id,objective,state,notify)
            SELECT seq,1,1,'queued-work','','queued','none' FROM issue_schedules WHERE issue_id='queued';
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 128)
         INSERT INTO issues(id,source_seq,title,objective)
            SELECT printf('fixture-%03d',i),1,'Unstarted','' FROM n;",
    )?;

    migrate(&mut db, &MIGRATIONS[..(124 - BASELINE) as usize])?;
    assert_eq!(version(&db)?, 124);
    for (id, stage, entered) in [
        ("a-idle", Some("waiting"), None),
        ("child", Some("waiting"), None),
        ("unstarted", Some("backlog"), Some(200)),
        ("parked", Some("backlog"), Some(300)),
        ("scheduled", Some("backlog"), Some(400)),
        ("queued", Some("backlog"), None),
        ("fixture-128", Some("backlog"), None),
        ("terminal", None, None),
        ("z-idle", Some("waiting"), None),
    ] {
        let saved = db.query_row(
            "SELECT board_stage,board_entered_at,board_ready_at FROM issues WHERE id=?",
            [id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            },
        )?;
        assert_eq!(saved, (stage.map(String::from), entered, None), "{id}");
    }
    migrate(&mut db, MIGRATIONS)?;
    migrate(&mut db, MIGRATIONS)?;
    assert_eq!(version(&db)?, SCHEMA_VERSION);
    Ok(())
}

#[test]
fn collaborative_upgrade_preserves_delivered_history_and_discards_dormant_only_wake() -> Result<()>
{
    let fixture = Fixture::new()?;
    let path = fixture.0.join("server.sqlite");
    let mut db = Connection::open(&path)?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(118 - BASELINE) as usize])?;
    assert_eq!(version(&db)?, 118);
    db.execute_batch(
        r#"INSERT INTO chat_messages(id,chat_id,text) VALUES('root','main','Fixture');
         INSERT INTO issues(id,source_seq,title,objective,board_stage,board_entered_at)
            VALUES('issue',1,'Fixture','Original work','todo',123);
         INSERT INTO pulls(url,provider,repository,number) VALUES('mr','codebase','lynx/repo',17);
         INSERT INTO issue_group_bindings(id,issue_id,chat_id,review_url,state)
            VALUES('review','issue','oc_group','mr','active');
         INSERT INTO issue_group_inbox(chat,provider_id,binding,local_id,author_id,is_owner)
            VALUES('oc_group','om_read','review','read','ou_peer',0),
                  ('oc_group','om_stale','review','stale','ou_peer',0);
         INSERT INTO issue_messages(id,issue_id,kind,author,text)
            VALUES('read','issue','user','Peer','Delivered'),('stale','issue','user','Peer','Old CQ card');
         INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities,previous_task_id)
            VALUES('finished','issue','implementation','completed','[]','[]',NULL),
                  ('wake','issue','implementation','awaiting_assignment','[]','[]','finished');
         INSERT INTO issue_inputs(id,task_id,payload)
            VALUES('stale','wake','{"kind":"issue_message","message":{"id":"stale"}}');
         INSERT INTO issue_group_outbox(binding,kind,source,provider_id)
            VALUES('review','message_post','old-reply','om_reply');
         INSERT INTO issue_group_outbox(binding,kind,source)
            VALUES('review','message_post','old-pending');"#,
    )?;
    // The v119 cutover cancels the wake before board tracking is installed.
    migrate(&mut db, &MIGRATIONS[..(123 - BASELINE) as usize])?;
    assert!(
        db.prepare(
            "SELECT 1 FROM issue_group_bindings WHERE id='review'
        AND activated_at_ms IS NULL AND activation_floor_ms>0"
        )?
        .exists([])?
    );
    assert!(
        db.prepare("SELECT 1 FROM issue_inputs WHERE id='stale' AND withheld")?
            .exists([])?
    );
    assert!(
        db.prepare("SELECT 1 FROM tasks WHERE id='wake' AND status='cancelled'")?
            .exists([])?
    );
    assert!(
        db.prepare(
            "SELECT 1 FROM issues WHERE id='issue' AND state='open'
                    AND board_stage='todo' AND board_entered_at=123"
        )?
        .exists([])?
    );

    drop(db);
    let store = Store::initialize(&path)?;
    let db = &store.db;
    assert_eq!(version(db)?, SCHEMA_VERSION);
    let saved = db.query_row(
        "SELECT board_stage,board_entered_at FROM issues WHERE id='issue'",
        [],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)),
    )?;
    assert_eq!(saved, ("waiting".into(), None));
    let counts = store.issue_board_view("view=counts")?.unwrap();
    assert_eq!(counts["counts"]["todo"], 0);
    assert_eq!(counts["counts"]["waiting"], 1);
    let todo = store.issue_board_view("view=column&stage=todo")?.unwrap();
    assert!(todo["issues"].as_array().unwrap().is_empty());
    let waiting = store
        .issue_board_view("view=column&stage=waiting")?
        .unwrap();
    assert_eq!(waiting["issues"][0]["id"], "issue");
    assert_eq!(waiting["issues"][0]["stage"], "waiting");
    assert_eq!(waiting["issues"][0]["waiting_for"], "continuation");
    let search = store.issue_board_view("view=search&q=Fixture")?.unwrap();
    assert_eq!(search["issues"][0]["id"], "issue");
    assert_eq!(search["issues"][0]["stage"], "waiting");
    assert_eq!(
        store.issue_overview("issue")?.unwrap().stage,
        protocol::BoardStage::Waiting
    );

    assert!(
        db.prepare("SELECT 1 FROM issue_messages WHERE id='read'")?
            .exists([])?
    );
    assert!(
        db.prepare(
            "SELECT 1 FROM issue_group_outbox WHERE source='old-reply' AND provider_id='om_reply'"
        )?
        .exists([])?
    );
    assert!(
        db.prepare("SELECT 1 FROM issue_group_outbox WHERE source='old-pending' AND skipped")?
            .exists([])?
    );
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn collaborative_upgrade_replays_an_offered_start_and_steer_with_original_ids() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(118 - BASELINE) as usize])?;
    db.execute_batch(r#"
        INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Fixture');
        INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Fixture','Scope');
        INSERT INTO pulls(url,provider,repository,number) VALUES('mr','codebase','lynx/repo',17);
        INSERT INTO issue_group_bindings(id,issue_id,chat_id,review_url,state) VALUES('room','issue','oc_case','mr','active');
        INSERT INTO issue_group_inbox(chat,provider_id,binding,local_id,author_id,is_owner)
            VALUES('oc_case','om_start','room','offered','ou_peer',0),
                ('oc_case','om_steer','room','steer','ou_peer',0);
        INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
        INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities,previous_task_id)
           VALUES('prior','issue','implementation','completed','[]','[]',NULL),
                 ('next','issue','implementation','accepted','[]','[]','prior'),
                 ('live','issue','implementation','running','[]','[]',NULL);
        INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
           VALUES('offer','next','runner','{"placement":{"agent":{"id":"Legacy"}}}','accepted',0),
                 ('live-assignment','live','runner','{"placement":{"agent":{"id":"Legacy"}}}','accepted',0);
        UPDATE tasks SET current_assignment='offer' WHERE id='next';
        UPDATE tasks SET current_assignment='live-assignment' WHERE id='live';
        INSERT INTO issue_inputs(id,task_id,payload) VALUES
           ('offered','next','{"kind":"issue_message","message":{"id":"offered"}}'),
           ('steer','live','{"kind":"issue_message","message":{"id":"steer"}}');
        INSERT INTO task_runs(id,assignment_id,task_id,observation)
           VALUES('already-started','live-assignment','live','{"turn_id":"turn","phase":{"state":"started"}}');
        INSERT INTO issue_input_steers(input_id,run_id) VALUES('steer','already-started');
    "#)?;
    migrate(&mut db, MIGRATIONS)?;
    assert!(
        db.prepare("SELECT 1 FROM task_controls WHERE task_id='next' AND state='pending'")?
            .exists([])?
    );
    assert!(
        crate::store::coordination::pending_inputs_for(
            &db,
            "runner",
            None,
            2,
            true,
            true,
            true,
            true,
            false,
            i64::MAX
        )?
        .is_empty()
    );
    let start = serde_json::from_value(serde_json::json!({
        "event_id":"late-start","assignment_id":"offer","task_id":"next","run_id":"already-offered",
        "thread_id":"thread","turn_id":"turn","input_ids":["offered"],"phase":{"state":"started"}
    }))?;
    let steer = protocol::IssueSteerReceipt {
        event_id: "late-steer".into(),
        assignment_id: "live-assignment".into(),
        input_id: "steer".into(),
        run_id: "already-started".into(),
        received_ms: None,
    };
    for _ in 0..2 {
        assert!(crate::store::run::apply(&db, "runner", &start)?);
        assert!(crate::store::coordination::confirm_issue_steer(
            &db, "runner", &steer
        )?);
    }
    assert!(db.prepare("SELECT 1 FROM issue_inputs WHERE id='offered' AND withheld AND run_id='already-offered'")?.exists([])?);
    assert!(
        db.prepare(
            "SELECT 1 FROM issue_input_steers WHERE input_id='steer' AND receipt_id='late-steer'"
        )?
        .exists([])?
    );
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn collaborative_upgrade_keeps_prepared_external_sends_and_skips_only_unsent_silence() -> Result<()>
{
    let mut db = Connection::open_in_memory()?;
    migrate(&mut db, &MIGRATIONS[..(118 - BASELINE) as usize])?;
    db.execute_batch(r#"
        INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Fixture');
        INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Fixture','Scope');
        INSERT INTO issue_group_bindings(id,issue_id,chat_id,state)
            VALUES('manual','issue','oc_manual','active');
        INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
            ('single','issue','agent','Agent','Prepared'),('silent','issue','agent','Agent',char(9)||'<silent/>'||char(10));
        INSERT OR IGNORE INTO issue_group_outbox(binding,kind,source) VALUES
            ('manual','message_post','single'),('manual','message_post','silent'),('manual','report_parts','split');
        UPDATE issue_group_outbox SET reply_id='om_parent',reply_thread='omt_original',single_content='{}' WHERE source='single';
        UPDATE issue_group_outbox SET reply_id='om_parent',reply_thread='omt_original' WHERE source='split';
        INSERT INTO issue_group_report_parts(seq,part,provider_id)
            SELECT seq,1,'om_first' FROM issue_group_outbox WHERE source='split';
        INSERT INTO issue_group_report_parts(seq,part,content)
            SELECT seq,2,'{}' FROM issue_group_outbox WHERE source='split';
    "#)?;
    migrate(&mut db, MIGRATIONS)?;
    assert!(
        db.prepare(
            "SELECT 1 FROM issue_group_bindings WHERE id='manual' AND activated_at_ms IS NOT NULL"
        )?
        .exists([])?
    );
    let preserved:i64=db.query_row("SELECT count(*) FROM issue_group_outbox
        WHERE binding='manual' AND NOT skipped AND legacy_reply AND reply_id='om_parent' AND reply_thread='omt_original'",[],|r|r.get(0))?;
    assert_eq!(preserved, 2);
    assert!(
        db.prepare("SELECT 1 FROM issue_group_outbox WHERE source='silent' AND skipped")?
            .exists([])?
    );
    assert!(
        db.prepare("SELECT 1 FROM issue_messages WHERE id='silent'")?
            .exists([])?
    );
    assert!(
        db.prepare(
            "SELECT 1 FROM issue_group_report_parts WHERE part=1 AND provider_id='om_first'"
        )?
        .exists([])?
    );
    Ok(())
}

#[test]
fn collaborative_upgrade_and_topic_queue_hold_only_unconfirmed_silence() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    migrate(&mut db, &MIGRATIONS[..(118 - BASELINE) as usize])?;
    db.execute_batch(r#"
        INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Fixture');
        INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Fixture','Scope');
        INSERT INTO main_channel_bindings(id,platform,enabled) VALUES('tg','telegram',1);
        INSERT INTO telegram_issue_topics(issue_id,channel,chat_id,thread,dedicated,create_state)
            VALUES('issue','tg',-100123,42,1,'confirmed');
        INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
            ('unprepared','issue','agent','Agent','    <silent/>'),
            ('prepared','issue','agent','Agent',char(160)||'<silent/>'||char(9)),
            ('confirmed','issue','agent','Agent','    <silent/>');
        INSERT OR IGNORE INTO telegram_issue_outbox(issue,kind,source)
            SELECT 'issue','message_post',id FROM issue_messages;
        UPDATE telegram_issue_outbox SET prepared=1 WHERE source IN ('prepared','confirmed');
        INSERT INTO telegram_issue_parts(seq,part,body,state,provider_id)
            SELECT seq,0,'    <silent/>',CASE source WHEN 'confirmed' THEN 'sent' ELSE 'pending' END,
                   CASE source WHEN 'confirmed' THEN 333 END
            FROM telegram_issue_outbox WHERE prepared;
        INSERT INTO telegram_issue_parts(seq,part,body,state)
            SELECT seq,1,'    <silent/>','uncertain' FROM telegram_issue_outbox WHERE source='prepared';
    "#)?;
    migrate(&mut db, MIGRATIONS)?;
    let parts = db
        .prepare(
            "SELECT o.source,p.state,p.provider_id FROM telegram_issue_outbox o
         LEFT JOIN telegram_issue_parts p ON p.seq=o.seq WHERE o.prepared ORDER BY o.source,p.part",
        )?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<i64>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        parts,
        [
            ("confirmed".into(), Some("sent".into()), Some(333)),
            ("prepared".into(), Some("skipped".into()), None),
            ("prepared".into(), Some("uncertain".into()), None),
            ("unprepared".into(), None, None),
        ]
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM issue_messages", [], |r| r
            .get::<_, i64>(0))?,
        3
    );

    let mut store = Store { db };
    let topic = store.telegram_topics("tg", Some(-100123))?.pop().unwrap();
    assert!(!store.telegram_deliveries_pending(&topic)?);
    store.db.execute_batch(
        r#"
        INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
            ('late-unprepared','issue','agent','Agent','    <silent/>'),
            ('late-prepared','issue','agent','Agent','    <silent/>');
        INSERT OR IGNORE INTO telegram_issue_outbox(issue,kind,source)
            SELECT 'issue','message_post',id FROM issue_messages WHERE id GLOB 'late-*';
        UPDATE telegram_issue_outbox SET prepared=1 WHERE source='late-prepared';
        INSERT INTO telegram_issue_parts(seq,part,body)
            SELECT seq,0,'    <silent/>' FROM telegram_issue_outbox WHERE source='late-prepared';
    "#,
    )?;
    assert!(store.prepare_telegram_delivery(&topic, None)?);
    assert!(!store.prepare_telegram_delivery(&topic, None)?);
    assert!(!store.telegram_deliveries_pending(&topic)?);
    assert!(store.next_telegram_delivery(&topic)?.is_none());
    store.db.execute_batch(
        "INSERT INTO issue_messages(id,issue_id,kind,author,text)
             VALUES('ordinary','issue','agent','Agent','An ordinary reply.');
         INSERT OR IGNORE INTO telegram_issue_outbox(issue,kind,source)
             VALUES('issue','message_post','ordinary');",
    )?;
    assert!(store.prepare_telegram_delivery(&topic, None)?);
    assert_eq!(
        store.next_telegram_delivery(&topic)?.unwrap().text,
        "An ordinary reply."
    );
    Ok(())
}

#[test]
fn released_schema_and_populated_database_survive_startup() -> Result<()> {
    let fixture = Fixture::new()?;
    let packed = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/server-v97/issue_business_deliveries.sqlite.gz"
    );
    let unpack = Command::new("gzip").args(["-dc", packed]).output()?;
    ensure!(unpack.status.success(), "unpack released fixture");
    let original = fixture.0.join("released.sqlite");
    fs::write(&original, unpack.stdout)?;
    let candidate = fixture.0.join("server.sqlite");
    fs::copy(&original, &candidate)?;

    let mut baseline = Connection::open_in_memory()?;
    migrate(&mut baseline, &[])?;
    baseline.execute("ATTACH ?1 AS released", [original.to_str().unwrap()])?;
    let schema = "type, name, tbl_name, sql";
    assert_same_rows(&baseline, "sqlite_schema", schema)?;
    assert_eq!(version(&baseline)?, BASELINE);

    let store = Store::initialize(&candidate)?;
    assert_eq!(version(&store.db)?, SCHEMA_VERSION);
    assert!(
        !store
            .db
            .prepare("SELECT 1 FROM main.issues WHERE state='open' AND board_stage IS NULL")?
            .exists([])?
    );
    assert_eq!(
        store
            .db
            .pragma_query_value(None, "foreign_keys", |r| r.get::<_, i64>(0))?,
        1
    );
    assert!(!store.db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    store
        .db
        .execute("ATTACH ?1 AS released", [original.to_str().unwrap()])?;
    // Compare every committed column and row identity, including allocator state.
    // A later migration that intentionally transforms rows needs its own assertions here.
    let tables = store.db.prepare("SELECT name,wr FROM pragma_table_list WHERE schema='released' AND type='table' AND name != 'sqlite_schema'")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?,r.get::<_, bool>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (name, without_rowid) in tables {
        if name == "tasks" {
            assert!(!store.db.prepare("SELECT 1 FROM tasks WHERE requested_model IS NOT NULL OR requested_effort IS NOT NULL OR resolved_effort IS NOT NULL")?.exists([])?);
        }
        if name == "issue_admission_operations" {
            assert!(
                !store
                    .db
                    .prepare(
                        "SELECT 1 FROM issue_admission_operations WHERE requirements IS NOT NULL"
                    )?
                    .exists([])?
            );
        }
        if matches!(
            name.as_str(),
            "feishu_discussion_reads"
                | "feishu_discussion_originals"
                | "feishu_discussion_decisions"
                | "feishu_discussion_replies"
                | "feishu_discussion_mentions"
                | "feishu_discussion_history_keys"
                | "feishu_group_discussions"
                | "discussion_edit_sends"
                | "discussion_action_sources"
                | "discussion_prompt_references"
                | "discussion_thread_tools"
                | "discussion_scope_refresh"
                | "discussion_progress"
                | "feishu_handoff_bridges"
                | "feishu_discussion_links"
                | "feishu_discussion_snapshots"
                | "maintenance_default_discussions"
                | "discussion_handoffs"
                | "discussion_quick_handoffs"
                | "discussion_drafts"
                | "discussion_references"
                | "discussions"
        ) {
            assert!(!store.db.table_exists(Some("main"), name.as_str())?);
            continue;
        }
        if name == "router_inputs" {
            assert!(
                !store
                    .db
                    .prepare("SELECT 1 FROM router_inputs WHERE failed_start_run IS NOT NULL")?
                    .exists([])?
            );
        }
        let columns = store
            .db
            .prepare("SELECT name FROM pragma_table_info(?1,'released')
                      WHERE ?1 != 'issues' OR name NOT IN ('board_stage','board_entered_at','board_ready_at')
                      ORDER BY cid")?
            .query_map([&name], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .join(",");
        let columns = if without_rowid {
            columns
        } else {
            format!("rowid,{columns}")
        };
        // New activity occurrences can add projection rows, never replace a released identity.
        if matches!(
            name.as_str(),
            "issue_delivery_entries" | "activity_originals" | "activity_scope" | "activity_clock"
        ) {
            assert!(!store.db.prepare(&format!("SELECT {columns} FROM released.{name} EXCEPT SELECT {columns} FROM main.{name}"))?.exists([])?);
        } else {
            assert_same_rows(&store.db, &name, &columns)?;
        }
    }
    Ok(())
}

fn assert_same_rows(db: &Connection, table: &str, columns: &str) -> Result<()> {
    for (left, right) in [("main", "released"), ("released", "main")] {
        let sql = format!(
            "SELECT {columns} FROM {left}.\"{table}\" EXCEPT SELECT {columns} FROM {right}.\"{table}\""
        );
        assert!(!db.prepare(&sql)?.exists([])?, "{table} differs in {left}");
    }
    Ok(())
}

#[test]
fn retirement_keeps_existing_group_and_delivered_item_receipts() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(108 - BASELINE) as usize])?;
    db.execute_batch(
        "INSERT INTO discussions(chat_id,operation_id,creation,title) VALUES
            ('group-origin','create-group','{}','Group'),
            ('bridge','create-bridge','{}','Board');
         INSERT INTO chat_messages(id,chat_id,text) VALUES
            ('mention','group-origin','Original'),('draft-message','bridge','Draft'),
            ('delivered','main','Frozen summary');
         INSERT INTO issues(id,source_seq,title,objective)
            SELECT 'issue',seq,'Bound work','Original' FROM chat_messages WHERE id='mention';
         INSERT INTO issue_group_bindings(id,issue_id,chat_id,state)
            VALUES('binding','issue','oc_group','active');
         INSERT INTO feishu_group_discussions VALUES
            ('oc_group','group-origin','cli_original','ou_owner','ou_bot','binding',1234);
         INSERT INTO feishu_discussion_mentions VALUES ('oc_group','om_original','mention','{}');
         INSERT INTO feishu_discussion_history_keys VALUES ('oc_group','thread','omt_original');
         INSERT INTO discussion_drafts(id,chat_id,message_id) VALUES ('draft','bridge','draft-message');
         INSERT INTO discussion_handoffs(operation_id,chat_id,draft_id,intent,message_id)
            VALUES('discussion-handoff-bridge','bridge','draft','{}','delivered');
         INSERT INTO feishu_handoff_bridges VALUES ('ou_owner','board:ou_owner:oc_group:item',4,'bridge');
         INSERT INTO feishu_discussion_snapshots VALUES ('bridge','board:ou_owner:oc_group:item',4,
            json_object('owner_identity','ou_owner','chat_id','oc_group','item',json_object('id','item')));",
    )?;
    migrate(&mut db, MIGRATIONS)?;
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    for (sql, expected) in [
        (
            "SELECT legacy_origin FROM issue_group_origins WHERE binding='binding'",
            "group-origin",
        ),
        (
            "SELECT provider_id FROM issue_group_seen_mentions WHERE chat='oc_group'",
            "om_original",
        ),
        (
            "SELECT token FROM issue_group_source_keys WHERE binding='binding'",
            "omt_original",
        ),
        (
            "SELECT message_id FROM feishu_item_syncs WHERE revision=4 AND item_id='item'",
            "delivered",
        ),
        (
            "SELECT text FROM chat_messages WHERE id='mention'",
            "Original",
        ),
    ] {
        assert_eq!(db.query_row(sql, [], |r| r.get::<_, String>(0))?, expected);
    }
    Ok(())
}

#[test]
fn retirement_separates_legacy_originals_and_live_cursors() -> Result<()> {
    use crate::store::group_source::Group;
    use serde_json::json;

    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(108 - BASELINE) as usize])?;
    db.execute_batch(
        "INSERT INTO discussions(chat_id,operation_id,creation,title) VALUES
            ('group-origin','create-group','{}','Group'),('unbound','create-unbound','{}','Unbound');
         INSERT INTO chat_messages(id,chat_id,text) VALUES ('mention','group-origin','Original');
         INSERT INTO issues(id,source_seq,title,objective)
            SELECT 'issue',seq,'Bound work','Original' FROM chat_messages WHERE id='mention';
         INSERT INTO issue_group_bindings(id,issue_id,chat_id,state)
            VALUES ('binding','issue','oc_group','active');
         INSERT INTO feishu_group_discussions VALUES
            ('oc_group','group-origin','cli_original','ou_owner','ou_bot','binding',1234),
            ('oc_unbound','unbound','cli_original','ou_owner','ou_bot',NULL,NULL);
         INSERT INTO feishu_discussion_originals VALUES
            (40,'oc_group','om_first','oc_group',json_object('text','first'),X'01'),
            (41,'oc_group','om_second','omt_original',json_object('text','second'),X'02'),
            (90,'oc_unbound','om_unbound','oc_unbound','{}',X'03');",
    )?;
    migrate(&mut db, MIGRATIONS)?;
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    assert!(
        !db.prepare("SELECT 1 FROM issue_group_legacy_originals WHERE seq=90")?
            .exists([])?
    );
    let mut store = Store { db };
    let group = Group {
        binding: "binding".into(),
        chat: "oc_group".into(),
        app: "cli_original".into(),
        owner: "ou_owner".into(),
        bot: "ou_bot".into(),
    };
    let saved = store.legacy_group_source_page(&group, 41, 0)?.unwrap();
    assert_eq!(
        saved["items"],
        json!([{"container":"oc_group","original":{"text":"first"}}])
    );
    let page = store.group_source_page(
        &group,
        "oc_group",
        Some("provider-continuation"),
        json!({"items":[],"next_page_token":"provider-continuation",
               "text":"雪".repeat(protocol::MAX_OWNER_READ_BYTES / 4)}),
    )?;
    assert!(page["next_before"].as_i64().unwrap() > 42);
    let cursor: i64 = store
        .db
        .query_row("SELECT id FROM issue_group_source_cursors", [], |r| {
            r.get(0)
        })?;
    assert!(cursor > 42);
    let other = Group {
        binding: "other".into(),
        ..group
    };
    assert!(store.legacy_group_source_page(&other, 41, 0)?.is_none());
    Ok(())
}

#[test]
fn retirement_settles_only_unconsumable_router_inputs_and_rejects_legacy_retry() -> Result<()> {
    use crate::store::feishu::BoardActionConflict;

    let fixture = Fixture::new()?;
    let path = fixture.0.join("upgrade.sqlite");
    let mut db = Connection::open(&path)?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(108 - BASELINE) as usize])?;
    for (name, rev, state, error) in [
        ("pending", Some(1), None, None),
        ("failed", Some(2), Some("failed"), Some("original failure")),
        ("settled", Some(3), Some("completed"), None),
        ("attempt", Some(4), None, None),
        ("plain", None, None, None),
    ] {
        use rusqlite::params;
        let draft = format!("draft-{name}");
        let send = format!("discussion-handoff-{name}");
        db.execute(
            "INSERT INTO discussions(chat_id,operation_id,creation,title) VALUES(?,?,'{}',?)",
            params![name, format!("create-{name}"), name],
        )?;
        db.execute(
            "INSERT INTO chat_messages(id,chat_id,text) VALUES(?,?,'frozen draft')",
            params![draft, name],
        )?;
        db.execute(
            "INSERT INTO discussion_drafts(id,chat_id,message_id) VALUES(?1,?2,?1)",
            params![draft, name],
        )?;
        db.execute("INSERT INTO chat_messages(id,chat_id,text,operation_id) VALUES(?,'main','frozen handoff',?)", params![name,send])?;
        db.execute(
            "INSERT INTO discussion_handoffs(operation_id,chat_id,draft_id,intent,message_id)
                    VALUES(?1,?2,?3,json_object('route_with_source',1),?2)",
            params![send, name, draft],
        )?;
        db.execute(
            "INSERT INTO router_inputs(chat_id,message_seq,outcome,error)
                    SELECT 'main',seq,?2,?3 FROM chat_messages WHERE id=?1",
            params![name, state, error],
        )?;
        if let Some(rev) = rev {
            db.execute(
                "INSERT INTO discussion_quick_handoffs(operation_id,draft_id,references_snapshot)
                 VALUES(?,?,'[]')",
                params![send, draft],
            )?;
            db.execute("INSERT INTO feishu_handoff_bridges VALUES('ou_owner','board:ou_owner:oc_group:item',?,?)", params![rev,name])?;
            db.execute("INSERT INTO feishu_discussion_snapshots VALUES (?1,'board:ou_owner:oc_group:item',?2,
                        json_object('owner_identity','ou_owner','chat_id','oc_group','item',json_object('id','item')))",
                        params![name,rev])?;
        }
    }
    db.execute_batch(
        "INSERT INTO router_attempts(seq,number,id,thread_id,turn_id)
             SELECT i.seq,1,'original-attempt','original-thread','original-turn' FROM router_inputs i
             JOIN chat_messages m ON m.seq=i.message_seq WHERE m.id='attempt';
         INSERT INTO router_attempts(seq,number,id,thread_id)
             SELECT i.seq,1,'rejected-before-turn','rejected-thread' FROM router_inputs i
             JOIN chat_messages m ON m.seq=i.message_seq WHERE m.id='failed';
         INSERT INTO feishu_board_router_failures(input,generation,after_attempt,error)
             SELECT i.seq,1,1,i.error FROM router_inputs i
             JOIN chat_messages m ON m.seq=i.message_seq WHERE m.id='failed';
         INSERT INTO router_inputs(chat_id,message_seq)
             SELECT chat_id,seq FROM chat_messages WHERE id='draft-plain';
         INSERT INTO chat_messages(id,chat_id,text) VALUES('ordinary','main','new request');
         INSERT INTO router_inputs(chat_id,message_seq) SELECT 'main',seq FROM chat_messages WHERE id='ordinary';",
    )?;
    drop(db);
    let mut store = Store::initialize(&path)?;
    let status = |store: &Store, id| -> Result<_> {
        Ok(store.board_router_input(id, Some("ou_owner"))?.unwrap())
    };
    let pending = status(&store, "pending")?;
    assert_eq!(
        (&*pending.state, pending.attempts, pending.error),
        ("completed", 0, None)
    );
    let failure = status(&store, "failed")?;
    assert_eq!(
        (&*failure.state, failure.error.as_deref()),
        ("failed", Some("original failure"))
    );
    assert!(!failure.retryable);
    assert_eq!(
        failure.last_attempt_id.as_deref(),
        Some("rejected-before-turn")
    );
    assert!(matches!(
        store
            .retry_board_router_input("ou_owner", "failed", failure.input_seq, failure.generation)
            .err()
            .unwrap()
            .downcast_ref::<BoardActionConflict>(),
        Some(BoardActionConflict::HandoffRetired)
    ));
    assert_eq!(status(&store, "settled")?.state, "completed");
    let attempt = status(&store, "attempt")?;
    assert_eq!(
        (&*attempt.state, attempt.last_attempt_id.as_deref()),
        ("failed", Some("original-attempt"))
    );
    assert!(attempt.error.unwrap().contains("outcome was confirmed"));
    assert!(
        store
            .db
            .prepare(
                "SELECT count(*)=2 FROM router_inputs i JOIN chat_messages m ON m.seq=i.message_seq
         WHERE m.id IN ('plain','draft-plain') AND i.outcome='failed' AND i.error LIKE '%retired%'"
            )?
            .query_row([], |r| r.get::<_, bool>(0))?
    );
    let next = store.next_input("main")?.unwrap();
    assert_eq!(next.message_id, "ordinary");
    assert_eq!(
        crate::store::main_processing::queue(&store.db)?.first_pending,
        Some(next.seq)
    );
    assert_eq!(store.pending_chats()?, ["main"]);
    assert!(!store.db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn realtime_groups_upgrade_preserves_bindings_and_outbox_receipts() -> Result<()> {
    const FEISHU_REALTIME_VERSION: i64 = 110;
    let migrations = &MIGRATIONS[..(FEISHU_REALTIME_VERSION - BASELINE) as usize];
    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(109 - BASELINE) as usize])?;
    db.execute_batch(
        "INSERT INTO chat_messages(id,chat_id,text) VALUES ('original','main','Old group');
         INSERT INTO issues(id,source_seq,title,objective) SELECT 'issue',seq,'Title','Scope' FROM chat_messages;
         INSERT INTO issue_group_bindings(id,issue_id,chat_id,state,creation_key)
            VALUES ('binding','issue','oc_previous','active','original-create-key');
         INSERT INTO issue_group_outbox(binding,kind,source,provider_id)
            VALUES ('binding','message','original','om_delivered');",
    )?;

    for _ in 0..2 {
        migrate(&mut db, migrations)?;
        assert_eq!(version(&db)?, FEISHU_REALTIME_VERSION);
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
        assert!(db.prepare("SELECT 1 FROM issue_group_bindings b JOIN issue_group_outbox o ON o.binding=b.id
            WHERE b.id='binding' AND b.chat_id='oc_previous' AND b.state='active' AND NOT b.single_human
              AND b.creation_key='original-create-key' AND o.provider_id='om_delivered'")?.exists([])?);
        for table in [
            "issue_group_entries",
            "issue_group_reactions",
            "issue_group_progress",
            "issue_group_message_order",
            "issue_group_message_cursors",
        ] {
            assert!(!db.prepare(&format!("SELECT 1 FROM {table}"))?.exists([])?);
        }
    }
    for (table, column) in [
        ("issue_group_entries", "notice_scan"),
        ("issue_group_progress", "negative_reads"),
        ("issue_group_message_order", "version"),
    ] {
        assert!(
            db.prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name=?2")?
                .exists([table, column])?
        );
    }
    Ok(())
}

#[test]
fn progress_placement_upgrade_keeps_legacy_attempts_unknown_and_preserves_new_receipts()
-> Result<()> {
    const FEISHU_REFERENCES_VERSION: i64 = 113;
    const FEISHU_PROGRESS_PLACEMENT_VERSION: i64 = 114;
    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(
        &mut db,
        &MIGRATIONS[..(FEISHU_REFERENCES_VERSION - 1 - BASELINE) as usize],
    )?;
    db.execute_batch(
        "INSERT INTO chat_messages(id,chat_id,text) VALUES ('original','main','Old group');
         INSERT INTO issues(id,source_seq,title,objective) SELECT 'issue',seq,'Title','Scope' FROM chat_messages;
         INSERT INTO issue_group_bindings(id,issue_id,chat_id,state) VALUES ('binding','issue','oc_group','active');
         INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
            VALUES ('task','issue','implementation','accepted','[]','[]');
         INSERT INTO runners(id,host_id,profile,last_seen) VALUES ('runner','host','{}',0);
         INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
            VALUES ('assign','task','runner','{}','accepted',0);
         INSERT INTO task_runs(id,assignment_id,task_id,observation)
            VALUES ('pending','assign','task','{}'),('known','assign','task','{}');
         INSERT INTO issue_group_progress(binding,run_id,reply_to,provider_id,first_attempt)
            VALUES ('binding','pending','om_original',NULL,42),('binding','known','om_other','om_progress',43);",
    )?;
    migrate(
        &mut db,
        &MIGRATIONS[..(FEISHU_REFERENCES_VERSION - BASELINE) as usize],
    )?;
    assert_eq!(version(&db)?, FEISHU_REFERENCES_VERSION);
    assert!(
        !db.prepare(
            "SELECT 1 FROM pragma_table_info('issue_group_progress') WHERE name='attempt_thread'"
        )?
        .exists([])?
    );
    db.execute_batch(
        "INSERT INTO main_channel_bindings(id,platform,enabled) VALUES ('dm','feishu',1);
         INSERT INTO main_channel_feishu_references(binding,event,target,first_seen_ms,outbound_through,body)
            VALUES ('dm','om_dm_reply','om_dm_parent',42,9,'{}');",
    )?;
    let migrations = &MIGRATIONS[..(FEISHU_PROGRESS_PLACEMENT_VERSION - BASELINE) as usize];
    migrate(&mut db, migrations)?;
    assert_eq!(version(&db)?, FEISHU_PROGRESS_PLACEMENT_VERSION);
    assert!(
        db.prepare(
            "SELECT 1 FROM issue_group_progress WHERE run_id='pending' AND reply_to='om_original'
        AND first_attempt=42 AND attempt_thread IS NULL AND provider_thread IS NULL"
        )?
        .exists([])?
    );
    assert!(
        db.prepare(
            "SELECT 1 FROM issue_group_progress WHERE run_id='known' AND provider_id='om_progress'
        AND first_attempt=43 AND attempt_thread IS NULL AND provider_thread IS NULL"
        )?
        .exists([])?
    );
    db.execute("UPDATE issue_group_progress SET attempt_thread='',provider_thread='omt_actual' WHERE run_id='known'", [])?;
    migrate(&mut db, migrations)?;
    assert!(
        db.prepare(
            "SELECT 1 FROM issue_group_progress WHERE run_id='known'
        AND attempt_thread='' AND provider_thread='omt_actual'"
        )?
        .exists([])?
    );
    assert!(db.prepare("SELECT 1 FROM main_channel_feishu_references
        WHERE binding='dm' AND event='om_dm_reply' AND target='om_dm_parent' AND first_seen_ms=42 AND outbound_through=9")?
        .exists([])?);
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn baseline_and_later_steps_commit_together_and_resume_once() -> Result<()> {
    fn add_column(tx: &Transaction<'_>) -> Result<()> {
        tx.execute_batch("ALTER TABLE web_sessions ADD COLUMN label TEXT DEFAULT 'existing'")?;
        Ok(())
    }
    fn fail(tx: &Transaction<'_>) -> Result<()> {
        tx.execute_batch("INSERT INTO missing_table VALUES(1)")?;
        Ok(())
    }
    let mut db = Connection::open_in_memory()?;
    assert!(migrate(&mut db, &[add_column, fail]).is_err());
    assert_eq!(version(&db)?, 0);
    assert!(!db.table_exists(None, "web_sessions")?);
    migrate(&mut db, &[])?;
    db.execute("INSERT INTO web_sessions VALUES (zeroblob(32),zeroblob(32),'https://fixture.example',9000)", [])?;
    assert!(
        db.execute(
            "INSERT INTO web_sessions VALUES (zeroblob(1),zeroblob(32),'other',9000)",
            []
        )
        .is_err()
    );
    assert!(migrate(&mut db, &[add_column, fail]).is_err());
    assert_eq!(version(&db)?, BASELINE);
    for _ in 0..2 {
        migrate(&mut db, &[add_column])?;
        assert_eq!(version(&db)?, BASELINE + 1);
        assert_eq!(db.query_row("SELECT label FROM web_sessions WHERE id_digest=zeroblob(32) AND origin='https://fixture.example'", [], |r| r.get::<_,String>(0))?, "existing");
    }
    // A fresh installation also runs the same post-baseline chain.
    let mut fresh = Connection::open_in_memory()?;
    migrate(&mut fresh, &[add_column])?;
    fresh.prepare("SELECT label FROM web_sessions")?;
    assert_eq!(version(&fresh)?, BASELINE + 1);
    Ok(())
}

#[test]
fn unknown_versions_and_nonempty_unversioned_databases_keep_their_data() -> Result<()> {
    for v in [0, BASELINE - 1, SCHEMA_VERSION + 1] {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE original(id INTEGER PRIMARY KEY); INSERT INTO original VALUES(42)",
        )?;
        db.pragma_update(None, "user_version", v)?;
        assert!(migrate(&mut db, MIGRATIONS).is_err());
        assert_eq!(version(&db)?, v);
        assert_eq!(
            db.query_row("SELECT id FROM original", [], |r| r.get::<_, i64>(0))?,
            42
        );
        assert!(!db.table_exists(None, "chat_messages")?);
    }
    Ok(())
}

#[test]
fn fresh_topic_schema_has_no_room_or_provider_receipts() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    migrate(&mut db, MIGRATIONS)?;
    assert_eq!(version(&db)?, SCHEMA_VERSION);
    for table in [
        "telegram_forum",
        "telegram_issue_topics",
        "telegram_issue_entries",
        "telegram_room_pending",
        "telegram_room_notices",
        "telegram_issue_progress",
        "telegram_issue_parts",
        "telegram_issue_reactions",
        "issue_group_pending_owner_commands",
    ] {
        assert!(!db.prepare(&format!("SELECT 1 FROM {table}"))?.exists([])?);
    }
    assert!(
        db.prepare(
            "SELECT 1 FROM pragma_table_info('telegram_room_pending')
        WHERE name='awaiting_topic_until'"
        )?
        .exists([])?
    );
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn pr3_topic_upgrade_preserves_existing_room_and_channel_receipts() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    migrate(&mut db, &MIGRATIONS[..(110 - BASELINE) as usize])?;
    db.execute_batch(
        "
        INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','preserve this message');
        INSERT INTO issues(id,source_seq,title,objective) VALUES('root',1,'Original','objective');
        INSERT INTO issue_group_bindings(id,issue_id,chat_id,state,creation_key)
            VALUES('group','root','oc_group','active','create-key');
        INSERT INTO issue_group_creation_attempts(key,owner,app,started)
            VALUES('create-key','owner','app',18001);
        INSERT INTO issue_group_operations(id,issue_id,action,chat,binding)
            VALUES('old-bind','root','bind','oc_group','group');
        INSERT INTO main_channel_bindings(id,platform,enabled,cursor)
            VALUES('telegram:bot:user:user','telegram',1,'since:1:2:3');
    ",
    )?;
    migrate(&mut db, MIGRATIONS)?;
    migrate(&mut db, MIGRATIONS)?;
    assert_eq!(version(&db)?, SCHEMA_VERSION);
    assert!(
        db.prepare(
            "SELECT 1 FROM chat_messages WHERE id='source' AND text='preserve this message'"
        )?
        .exists([])?
    );
    assert!(
        db.prepare(
            "SELECT 1 FROM issue_group_bindings WHERE id='group' AND chat_id='oc_group'
        AND creation_key='create-key' AND synced_title IS NULL"
        )?
        .exists([])?
    );
    assert!(db.prepare("SELECT 1 FROM issue_group_creation_attempts WHERE key='create-key' AND started=18001 AND initial_title IS NULL")?.exists([])?);
    assert!(db.prepare("SELECT 1 FROM issue_group_operations WHERE id='old-bind' AND binding='group' AND error IS NULL")?.exists([])?);
    assert!(
        !db.prepare("SELECT 1 FROM issue_group_pending_owner_commands")?
            .exists([])?
    );
    assert!(
        db.prepare("SELECT 1 FROM main_channel_bindings WHERE cursor='since:1:2:3'")?
            .exists([])?
    );
    assert!(
        !db.prepare("SELECT 1 FROM telegram_room_notices")?
            .exists([])?
    );
    db.execute_batch(
        "INSERT INTO telegram_room_notices(channel,event,chat,thread,reply_to,text)
            VALUES('telegram:bot:user:user','room:-100222:42',-100222,7,42,'original');
         INSERT OR IGNORE INTO telegram_room_notices(channel,event,chat,thread,reply_to,text)
            VALUES('telegram:bot:user:user','room:-100222:42',-100222,7,42,'duplicate');",
    )?;
    assert_eq!(
        db.query_row("SELECT text FROM telegram_room_notices", [], |r| r
            .get::<_, String>(0))?,
        "original"
    );
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn group_history_upgrade_does_not_seed_existing_bindings_or_replace_pending_uuids() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    migrate(&mut db, &MIGRATIONS[..(114 - BASELINE) as usize])?;
    db.execute_batch("INSERT INTO chat_messages(id,chat_id,text) VALUES('original','main','Prior');
        INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Prior','Original');
        INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES('old','issue','agent','Pine','Original');
        INSERT INTO issue_group_bindings(id,issue_id,state,creation_key) VALUES('binding','issue','pending','binding');
        INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES('inflight','issue','user','user','Pending');")?;
    let key: String = db.query_row("SELECT send_key FROM issue_group_outbox", [], |r| r.get(0))?;
    migrate(&mut db, MIGRATIONS)?;
    assert!(
        !db.prepare("SELECT 1 FROM issue_group_bindings WHERE history_end IS NOT NULL")?
            .exists([])?
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM issue_group_outbox", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    assert!(db.prepare("SELECT 1 FROM issue_group_outbox WHERE source='inflight' AND send_key=? AND legacy_preview")?.exists([key])?);
    Ok(())
}

#[test]
fn dialogue_upgrade_117_preserves_closed_positions_and_indexes_only_current_dialogue() -> Result<()>
{
    let seed = |db: &Connection| -> Result<(i64, i64)> {
        super::super::issue_deliveries::initialize(db)?;
        super::super::activity::initialize(db)?;
        db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Original');
             INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Original','Check the timeline');
             INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at)
                VALUES('reply','issue','agent','Rowan','Latest report',100);
             INSERT INTO activity_positions(issue,entry,pinned,at_ms)
                SELECT issue_id,entry_seq,0,101000 FROM issue_delivery_messages WHERE message_id='reply';",
        )?;
        Ok(db.query_row(
            "SELECT min(p.version),max(p.version) FROM issue_delivery_messages l
             JOIN activity_positions p ON p.issue=l.issue_id AND p.entry=l.entry_seq
             WHERE l.message_id='reply'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    };
    let mut upgraded = Connection::open_in_memory()?;
    migrate(&mut upgraded, &MIGRATIONS[..(116 - BASELINE) as usize])?;
    assert_eq!(version(&upgraded)?, 116);
    let cursors = seed(&upgraded)?;
    migrate(&mut upgraded, &MIGRATIONS[..(117 - BASELINE) as usize])?;
    assert_eq!(version(&upgraded)?, 117);

    let mut fresh = Connection::open_in_memory()?;
    migrate(&mut fresh, MIGRATIONS)?;
    assert_eq!(seed(&fresh)?, cursors);
    let inspect = |db: &Connection| -> Result<Vec<(i64, bool)>> {
        let rows = db
            .prepare(
                "SELECT DISTINCT b.version,b.dialogue FROM activity_snapshot_blocks b
             JOIN issue_delivery_messages l ON l.issue_id=b.issue AND l.entry_seq=b.entry
             WHERE l.message_id='reply' ORDER BY b.version",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    };
    let indexed = inspect(&upgraded)?;
    assert_eq!(indexed, [(cursors.0, false), (cursors.1, true)]);
    migrate(&mut upgraded, MIGRATIONS)?;
    assert_eq!(version(&upgraded)?, SCHEMA_VERSION);
    assert_eq!(inspect(&upgraded)?, indexed);
    assert_eq!(inspect(&upgraded)?, inspect(&fresh)?);
    let history = upgraded
        .prepare(&super::super::activity::entry_query(false))?
        .query_map(rusqlite::params!["issue", i64::MAX, 5, cursors.0], |r| {
            r.get::<_, i64>(7)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert!(history.contains(&-cursors.0));
    assert!(!history.contains(&-cursors.1));
    Ok(())
}

#[test]
fn existing_v119_catalogue_retires_only_issue_router() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    migrate(&mut db, &MIGRATIONS[..(119 - BASELINE) as usize])?;
    let mut entries = protocol::default_agent_categories();
    entries
        .iter_mut()
        .find(|c| c.id == "issue-router")
        .unwrap()
        .enabled = true;
    db.execute(
        "INSERT INTO agent_category_snapshot VALUES (1,?1)",
        [serde_json::to_string(&entries)?],
    )?;
    migrate(&mut db, MIGRATIONS)?;
    assert_eq!(version(&db)?, SCHEMA_VERSION);
    assert_eq!(
        crate::store::categories::read(&db)?,
        protocol::default_agent_categories()
    );
    Ok(())
}

#[test]
fn v120_tree_backfill_preserves_original_attention_recipient_and_router_handoff() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(120 - BASELINE) as usize])?;
    db.execute_batch("INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Work');
        INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) VALUES
            ('root',1,'Root','',NULL),('child',1,'Child','','root'),('leaf',1,'Leaf','','child'),
            ('other',1,'Other','',NULL);
        INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
        INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
            VALUES('task','leaf','implementation','waiting','[]','[]');
        INSERT INTO runner_operations(id,runner_id,operation) VALUES ('local','runner','{}'),('up','runner','{}');
        INSERT INTO attentions(id,issue_id,task_id,source_seq,request) VALUES
            ('local','leaf','task',1,'{}'),('up','leaf','task',1,'{}');
        INSERT INTO router_inputs(chat_id,message_seq,attention_id) VALUES('main',1,'up');")?;
    migrate(&mut db, MIGRATIONS)?;
    assert_eq!(version(&db)?, SCHEMA_VERSION);
    let tree = db
        .prepare("SELECT root_issue_id, depth FROM issues ORDER BY rowid")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        tree,
        [
            ("root".into(), 0),
            ("root".into(), 1),
            ("root".into(), 2),
            ("other".into(), 0)
        ]
    );
    assert_eq!(
        db.query_row(
            "SELECT pending_parent_issue_id FROM attentions WHERE id='local'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "child"
    );
    assert!(db.query_row(
        "SELECT pending_parent_issue_id IS NULL FROM attentions WHERE id='up'",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    Ok(())
}

#[test]
fn v121_scheduled_group_upgrade_preserves_existing_opt_out_and_tree() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(121 - BASELINE) as usize])?;
    db.execute_batch("INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Work');
        INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) VALUES
            ('root',1,'Root','',NULL),('child',1,'Child','','root');
        INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
            VALUES('task','child','implementation','schedule_queued','[]','[]');
        INSERT INTO issue_schedules(seq,issue_id,name,objective,timezone,rule,notify,creator,creator_ref,state)
            VALUES(1,'child','daily','Original scope','UTC','daily','exceptions','router','original','paused');
        INSERT INTO schedule_occurrences(schedule,planned_ms,manual,task_id,objective,state,notify)
            VALUES(1,123,0,'task','Frozen scope','queued','each');")?;
    assert_eq!(version(&db)?, 121);
    migrate(&mut db, MIGRATIONS)?;
    assert_eq!(version(&db)?, SCHEMA_VERSION);
    let row = db.query_row(
        "SELECT d.objective,d.notify,d.group_notify,s.task_id,s.objective,s.state,s.notify,s.group_notify,i.root_issue_id,i.depth
         FROM issue_schedules d JOIN schedule_occurrences s ON s.schedule=d.seq
         JOIN issues i ON i.id=d.issue_id",
        [],
        |r| {
            Ok((
                (r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?),
                (r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, bool>(7)?),
                (r.get::<_, String>(8)?, r.get::<_, u32>(9)?),
            ))
        },
    )?;
    assert_eq!(
        row,
        (
            ("Original scope".into(), "exceptions".into(), false),
            (
                "task".into(),
                "Frozen scope".into(),
                "queued".into(),
                "each".into(),
                false
            ),
            ("root".into(), 1),
        )
    );
    Ok(())
}

#[test]
fn v124_upgrade_clears_only_published_stopped_run_questions_on_the_target_issue() -> Result<()> {
    use crate::store::{attention, issue_chat};
    use protocol::{
        AttentionState, ClearedAttention, SendMessage, WithdrawAttention, WorkAction, WorkOperation,
    };

    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut db, &MIGRATIONS[..(124 - BASELINE) as usize])?;
    db.execute_batch(
        r#"INSERT INTO chat_messages(seq,id,chat_id,text) VALUES
            (1,'source','main','Work'),(2,'q1','main','First'),(3,'q2','main','Second'),
            (4,'q3','main','Active'),(5,'q4','main','Child'),(6,'q5','main','Answered');
        INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) VALUES
            ('root',1,'Root','',NULL),('child',1,'Child','','root');
        INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
        INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) VALUES
            ('parent-task','root','implementation','running','[]','[]'),
            ('child-task','child','implementation','waiting','[]','[]');
        INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
            VALUES('parent-owner','parent-task','runner','{}','accepted',0);
        INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES
            ('past','parent-owner','parent-task','{"phase":{"state":"stopped"}}'),
            ('live','parent-owner','parent-task','{"phase":{"state":"started"}}');
        INSERT INTO runner_operations(id,runner_id,operation) VALUES
            ('first','runner','{"run_id":"past"}'),('second','runner','{"run_id":"past"}'),
            ('active','runner','{"run_id":"live"}'),('child-question','runner','{}'),
            ('answered','runner','{"run_id":"past"}'),('unpublished','runner','{"run_id":"past"}'),
            ('late-tool','runner','{"run_id":"live"}');
        INSERT INTO issue_inputs(id,task_id,payload,run_id)
            VALUES('prior-answer','parent-task','{}','past');
        INSERT INTO attentions(id,issue_id,task_id,source_seq,request,question_seq,answer_input_id) VALUES
            ('first','root','parent-task',1,'{"question":"First"}',2,NULL),
            ('second','root','parent-task',1,'{"question":"Second"}',3,NULL),
            ('active','root','parent-task',1,'{"question":"Active"}',4,NULL),
            ('child-question','child','child-task',1,'{"question":"Child"}',5,NULL),
            ('answered','root','parent-task',1,'{"question":"Answered"}',6,'prior-answer'),
            ('unpublished','root','parent-task',1,'{"question":"Unpublished"}',NULL,NULL);
        INSERT INTO main_channel_bindings(id,platform,enabled) VALUES
            ('tg','telegram',1),('fs','feishu',1);"#,
    )?;
    migrate(&mut db, MIGRATIONS)?;
    assert_eq!(version(&db)?, SCHEMA_VERSION);
    assert!(
        !db.prepare("SELECT 1 FROM attentions WHERE cleared_by_message_id IS NOT NULL")?
            .exists([])?
    );
    let send = |operation: &str, text: &str, intake| -> Result<String> {
        let result = issue_chat::post_message(
            &db,
            "root",
            &SendMessage {
                operation_id: operation.into(),
                text: text.into(),
                reply_to: None,
                attachment_ids: Vec::new(),
            },
            intake,
        )?;
        let Some(crate::store::Accepted::Received(receipt)) = result else {
            anyhow::bail!("expected a saved Issue message");
        };
        Ok(receipt.message_id)
    };
    let material = send(
        "suggestion",
        "Frozen suggestion, not a new instruction.",
        issue_chat::MessageIntake::FrozenReference,
    )?;
    assert!(
        issue_chat::input_message(&db, &material)?
            .cleared_attentions
            .is_empty()
    );
    let feedback = send(
        "feedback",
        "Next step",
        issue_chat::MessageIntake::DeploymentOwner,
    )?;
    assert_eq!(
        issue_chat::input_message(&db, &feedback)?.cleared_attentions,
        [
            ClearedAttention {
                attention_id: "first".into(),
                question: "First".into(),
            },
            ClearedAttention {
                attention_id: "second".into(),
                question: "Second".into(),
            },
        ],
    );
    let request = WithdrawAttention {
        attention_id: "first".into(),
        reason: None,
        feedback_message_id: Some(feedback.clone()),
    };
    let operation = WorkOperation {
        operation_id: "late-tool".into(),
        assignment_id: "parent-owner".into(),
        run_id: "live".into(),
        action: WorkAction::WithdrawAttention {
            request: request.clone(),
        },
        admission: None,
    };
    attention::withdraw(&db, "root", &operation, &request)?;
    assert!(!attention::withdrawal_applied(&db, "late-tool")?);
    let page = attention::on_page(&db, "main", 1, i64::MAX)?;
    for seq in [2, 3] {
        let status = &page[&seq];
        assert_eq!(status.state, AttentionState::Withdrawn);
        let metadata = status.withdrawal.as_ref().unwrap();
        assert_eq!(metadata.operation_id, feedback);
        assert_eq!(
            metadata.feedback_message_id.as_deref(),
            Some(feedback.as_str())
        );
    }
    for seq in [4, 5] {
        assert_eq!(page[&seq].state, AttentionState::AwaitingUser);
    }
    assert_eq!(page[&6].state, AttentionState::Answered);
    let events = db.query_row(
        "SELECT count(*) FROM main_channel_events WHERE kind='withdrawn' AND message IN ('q1','q2')",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    assert_eq!(events, 4);
    assert!(
        !db.prepare("SELECT 1 FROM issue_messages WHERE kind='agent'")?
            .exists([])?
    );
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}
