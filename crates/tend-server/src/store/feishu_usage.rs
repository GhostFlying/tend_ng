//! Frozen Feishu association and detail-only projection of the native ledger.
use anyhow::Result;
use protocol::RequestMeter;
use rusqlite::{Connection, params};
use serde::{Serialize, Serializer};

mod reconcile;
pub(crate) use reconcile::command;
pub(in crate::store) use reconcile::recover_native_turn;

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS feishu_assessment_attempts (
            attempt TEXT PRIMARY KEY REFERENCES token_agent_attempts(id) NOT NULL,
            owner TEXT NOT NULL,
            suggestion_id TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK(revision > 0),
            started_at INTEGER
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS feishu_assessment_attempts_by_suggestion
            ON feishu_assessment_attempts(owner,suggestion_id);",
    )?;
    Ok(())
}

pub(super) fn register(
    db: &Connection,
    attempt: &str,
    owner: &str,
    suggestion: &str,
    revision: i64,
    started_at: Option<i64>,
) -> Result<bool> {
    // Keep the original ID after aliasing/expiry. Never move or overwrite an
    // association, including on repeated offline runs.
    Ok(db.execute(
        "INSERT INTO feishu_assessment_attempts(attempt,owner,suggestion_id,revision,started_at)
         VALUES(?1,?2,?3,?4,?5)
         ON CONFLICT(attempt) DO NOTHING",
        params![attempt, owner, suggestion, revision, started_at],
    )? == 1)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
struct Counts {
    #[serde(serialize_with = "exact")]
    input: Option<i64>,
    #[serde(serialize_with = "exact")]
    cached: Option<i64>,
    #[serde(serialize_with = "exact")]
    output: Option<i64>,
}

fn exact<S: Serializer>(value: &Option<i64>, serializer: S) -> Result<S::Ok, S::Error> {
    value.map(|count| count.to_string()).serialize(serializer)
}

impl Counts {
    const ZERO: Self = Self {
        input: Some(0),
        cached: Some(0),
        output: Some(0),
    };

    fn add(&mut self, other: Self) {
        fn sum(left: Option<i64>, right: Option<i64>) -> Option<i64> {
            left?.checked_add(right?)
        }
        self.input = sum(self.input, other.input);
        self.cached = sum(self.cached, other.cached);
        self.output = sum(self.output, other.output);
    }
}

#[derive(Serialize)]
struct Round {
    attempt: String,
    revision: i64,
    started_at: Option<i64>,
    turn_confirmed: bool,
    requests: usize,
    #[serde(flatten)]
    counts: Counts,
}

impl Round {
    fn finish(&mut self) {
        if self.requests == 0 {
            self.counts = Counts::default();
        }
    }
}

#[derive(Serialize)]
pub(super) struct Usage {
    #[serde(flatten)]
    total: Counts,
    rounds: Vec<Round>,
}

#[cfg(test)]
pub(super) fn detail(db: &Connection, owner: &str, suggestion: &str) -> Result<Usage> {
    scoped_detail(
        db,
        owner,
        suggestion,
        "SELECT f.attempt,f.revision,f.started_at FROM feishu_assessment_attempts f
         WHERE f.owner=?1 AND f.suggestion_id IN (SELECT ?2 UNION ALL SELECT former_id
             FROM feishu_suggestion_aliases WHERE owner=?1 AND suggestion_id=?2)",
    )
}

pub(super) fn scoped_detail(
    db: &Connection,
    owner: &str,
    scope: &str,
    attempts_sql: &'static str,
) -> Result<Usage> {
    // Each request belongs to one canonical turn, including attributable
    // children. Attempts that merely reference a shared root are not rounds.
    // A global Issue shadow doesn't duplicate the key in this card projection.
    // A rejected native observation without a metered counterpart is identity
    // evidence only. Do not silently turn that round's known subtotal into a total.
    let mut stmt = db.prepare_cached(&format!(
        "WITH scoped AS ({attempts_sql}), rounds AS MATERIALIZED (
            SELECT f.attempt,f.revision,coalesce(l.turn_sent_ms/1000,f.started_at) at,
                   a.turn IS NOT NULL confirmed,a.rowid seq
            FROM scoped f
            JOIN token_agent_attempts a ON a.id=f.attempt AND a.source='feishu'
            LEFT JOIN token_feishu_attempt_launch l ON l.attempt=f.attempt
            WHERE NOT EXISTS (
                 SELECT 1 FROM token_agent_turns root
                    WHERE (root.thread,root.turn)=(a.thread,a.turn) AND root.attempt<>a.id
             )
         )
         SELECT r.attempt,r.revision,r.at,r.confirmed,q.response,q.meter,q.conflict IS NOT NULL,r.seq
         FROM rounds r
         LEFT JOIN token_agent_turns t ON t.attempt=r.attempt AND t.source='feishu'
         LEFT JOIN token_agent_requests q ON (q.thread,q.turn)=(t.thread,t.turn)
         UNION ALL
         SELECT r.attempt,r.revision,r.at,r.confirmed,g.response,NULL,1,r.seq
         FROM rounds r JOIN token_feishu_rejected_native_keys g ON g.attempt=r.attempt
         WHERE NOT EXISTS (
             SELECT 1 FROM token_agent_requests q
             WHERE (q.thread,q.turn,q.response)=(g.thread,g.turn,g.response)
         )
         ORDER BY at DESC,seq DESC",
    ))?;
    let mut rows = stmt.query(params![owner, scope])?;
    let mut rounds = Vec::<Round>::new();
    while let Some(row) = rows.next()? {
        let attempt: String = row.get(0)?;
        if rounds.last().is_none_or(|r| r.attempt != attempt) {
            rounds.push(Round {
                attempt,
                revision: row.get(1)?,
                started_at: row.get(2)?,
                turn_confirmed: row.get(3)?,
                requests: 0,
                counts: Counts::ZERO,
            });
        }
        if row.get::<_, Option<String>>(4)?.is_some() {
            let round = rounds.last_mut().expect("round for request");
            round.requests += 1;
            let counts = if row.get::<_, bool>(6)? {
                Counts::default()
            } else {
                let meter: RequestMeter = serde_json::from_str(&row.get::<_, String>(5)?)?;
                Counts {
                    input: meter.counts.input_tokens,
                    cached: meter.counts.cached_input_tokens,
                    output: meter.counts.output_tokens,
                }
            };
            round.counts.add(counts);
        }
    }
    let mut total = if rounds.is_empty() {
        Counts::default()
    } else {
        Counts::ZERO
    };
    for round in &mut rounds {
        round.finish();
        total.add(round.counts);
    }
    Ok(Usage { total, rounds })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::store::Store;
    use serde_json::{Value, json};
    use std::{fs, path::PathBuf};

    pub(in crate::store) struct TempDir(pub PathBuf);

    impl TempDir {
        pub(in crate::store) fn new() -> Result<Self> {
            let dir =
                std::env::temp_dir().join(format!("tend-feishu-usage-{}", protocol::new_id()));
            fs::create_dir(&dir)?;
            Ok(Self(dir))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn session_migration_keeps_preexisting_associations_without_inventing_versions() -> Result<()> {
        let root = TempDir::new()?;
        let path = root.0.join("fixture.sqlite");
        let store = Store::initialize(&path)?;
        store.db.execute_batch(
            "DROP TABLE feishu_assessment_sessions;
             ALTER TABLE feishu_assessment_attempts DROP COLUMN recovery_proof;
             ALTER TABLE feishu_assessment_attempts DROP COLUMN chat_rule_version;
             ALTER TABLE feishu_assessment_attempts DROP COLUMN material_revision;
             INSERT INTO token_agent_attempts(id,source,thread,turn)
               VALUES ('existing','feishu','old-thread','old-turn');
             PRAGMA user_version=66;",
        )?;
        assert!(register(
            &store.db,
            "existing",
            "ou_fixture",
            "card",
            7,
            Some(123)
        )?);
        drop(store);

        let store = Store::initialize(&path)?;
        let association = store.db.query_row(
            "SELECT owner,suggestion_id,revision,started_at,material_revision,chat_rule_version,recovery_proof
             FROM feishu_assessment_attempts WHERE attempt='existing'",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ))
            },
        )?;
        assert_eq!(
            association,
            (
                "ou_fixture".into(),
                "card".into(),
                7,
                Some(123),
                None,
                None,
                None
            )
        );
        let count: i64 =
            store
                .db
                .query_row("SELECT count(*) FROM feishu_assessment_sessions", [], |r| {
                    r.get(0)
                })?;
        assert_eq!(count, 0);
        Ok(())
    }

    #[test]
    fn feishu_usage_migration_and_projection_keep_exact_keys_and_unknown_fields() -> Result<()> {
        let path = TempDir::new()?;
        let db = path.0.join("tend.sqlite");
        let store = Store::initialize(&db)?;
        store.db.execute_batch(
            "DROP TABLE feishu_assessment_attempts;
             PRAGMA user_version=64;
             INSERT INTO token_agent_attempts(id,source,thread,turn) VALUES
                ('a','feishu','thread-a','turn-a'), ('shared','feishu','thread-a','turn-a'),
                ('b','feishu','thread-b','turn-b'), ('c','feishu','thread-c',NULL),
                ('d','feishu','thread-d','turn-d'), ('r','router','thread-r','turn-r');
             INSERT INTO token_agent_turns(thread,turn,source,attempt,legacy) VALUES
                ('thread-a','turn-a','feishu','a',0), ('child','sub','feishu','a',0),
                ('thread-b','turn-b','feishu','b',0), ('thread-d','turn-d','feishu','d',0);
             INSERT INTO feishu_suggestions(id,owner,chat_id,first_at,last_at,updated_at,evidence)
                VALUES ('card','owner','oc_fixture',0,0,0,
                 json_object('id','card','revision',1,'chat_name','fixture','mentions',json_array(),
                 'replies',json_array(),'context_status','pending','anchor',json_object(
                 'id','om_fixture','sender','fixture','text','fixture','created_at',0,'updated_at',0,'href','')));
             INSERT INTO feishu_suggestion_aliases VALUES ('owner','old','card');",
        )?;
        drop(store);
        let store = Store::initialize(&db)?;
        assert_eq!(
            store
                .db
                .query_row("SELECT count(*) FROM feishu_assessment_attempts", [], |r| r
                    .get::<_, i64>(0))?,
            0
        );
        for (id, owner, card, revision, start) in [
            ("a", "owner", "old", 1, 100),
            ("shared", "owner", "old", 1, 100),
            ("b", "owner", "card", 1, 200),
            ("d", "other", "card", 1, 400),
            ("r", "owner", "card", 1, 500),
        ] {
            assert!(register(&store.db, id, owner, card, revision, Some(start))?);
        }
        assert!(!register(&store.db, "a", "other", "wrong", 99, None)?);
        let one = |input, cached, output| json!({"input_tokens":input,"cached_input_tokens":cached,"output_tokens":output});
        for (thread, turn, counts, conflict, shadowed) in [
            ("thread-a", "turn-a", one(20, Some(12), 3), None, 0),
            ("child", "sub", one(10, Some(0), 2), None, 1),
            ("thread-b", "turn-b", one(22, None, 0), None, 0),
            ("thread-d", "turn-d", one(12, Some(6), 4), Some("{}"), 0),
        ] {
            store.db.execute(
                "INSERT INTO token_agent_requests VALUES(?1,?2,'same-response',?3,?4,?5)",
                params![thread, turn, counts.to_string(), conflict, shadowed],
            )?;
        }
        store.db.execute_batch(
            "INSERT INTO token_feishu_rejected_native_keys(attempt,thread,turn,response)
             VALUES('a','child','sub','same-response');
             INSERT INTO token_feishu_attempt_launch(attempt,codex_home,selected_model,turn_sent_ms)
             VALUES('b','/isolated/feishu','fixture',200581);",
        )?;
        let read = |owner| -> Result<Value> { Ok(json!(detail(&store.db, owner, "card")?)) };
        let usage = read("owner")?;
        assert_eq!(usage["input"], "52");
        assert_eq!(usage["cached"], Value::Null);
        assert_eq!(usage["output"], "5");
        let rounds = usage["rounds"].as_array().unwrap();
        assert_eq!(rounds.len(), 2);
        assert_eq!(rounds[0]["attempt"], "b");
        assert_eq!(rounds[0]["output"], "0");
        assert_eq!(rounds[0]["started_at"], 200);
        assert_eq!(rounds[1]["requests"], 2);
        assert_eq!(rounds[1]["cached"], "12");
        let other = read("other")?;
        assert_eq!(other["rounds"][0]["requests"], 1);
        assert_eq!(other["input"], Value::Null);
        assert!(register(&store.db, "c", "owner", "card", 2, None)?);
        store.db.execute(
            "INSERT INTO token_feishu_rejected_native_keys(attempt,thread,turn,response)
             VALUES('b','thread-b','turn-b','different-response')",
            [],
        )?;
        let unknown = read("owner")?;
        assert_eq!(unknown["input"], Value::Null);
        assert_eq!(unknown["rounds"][0]["requests"], 2);
        assert_eq!(unknown["rounds"][0]["output"], Value::Null);
        assert_eq!(unknown["rounds"][2]["turn_confirmed"], false);
        assert_eq!(unknown["rounds"][2]["requests"], 0);
        assert_eq!(read("unrelated")?["rounds"], json!([]));
        Ok(())
    }
}
