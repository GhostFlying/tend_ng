use super::*;
use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Default, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuleKind {
    #[default]
    Literal,
    Regex,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NameRule {
    #[serde(default)]
    kind: RuleKind,
    pattern: String,
}

enum Matcher {
    Literal(String),
    Regex(Regex),
}

impl Matcher {
    fn matches(&self, name: &str) -> bool {
        match self {
            Self::Literal(s) => name.contains(s),
            Self::Regex(re) => re.is_match(name),
        }
    }
}

impl NameRule {
    fn compile(&self) -> Result<Matcher> {
        anyhow::ensure!(
            !self.pattern.trim().is_empty(),
            "请输入群名关键词或正则表达式。"
        );
        match self.kind {
            RuleKind::Literal => Ok(Matcher::Literal(self.pattern.clone())),
            RuleKind::Regex => Ok(Matcher::Regex(
                Regex::new(&self.pattern)
                    .map_err(|err| anyhow::anyhow!("无效正则表达式：{err}"))?,
            )),
        }
    }
}

const ACTIVE: &str = "SELECT id,kind,pattern FROM feishu_name_rules WHERE owner=?1 ORDER BY id";

fn rules(db: &Connection, owner: &str, sql: &str) -> Result<Vec<(i64, NameRule)>> {
    Ok(db
        .prepare_cached(sql)?
        .query_map([owner], |r| {
            Ok((
                r.get(0)?,
                NameRule {
                    kind: if r.get::<_, String>(1)? == "regex" {
                        RuleKind::Regex
                    } else {
                        RuleKind::Literal
                    },
                    pattern: r.get(2)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn matchers(db: &Connection, owner: &str) -> Result<Vec<Matcher>> {
    rules(db, owner, ACTIVE)?
        .into_iter()
        .map(|(_, r)| r.compile())
        .collect()
}

pub(in crate::store) fn migrate(db: &Connection) -> Result<()> {
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('feishu_chat_rules') WHERE name='name_excluded')", [], |r| r.get::<_,bool>(0))? {
        db.execute("ALTER TABLE feishu_chat_rules ADD COLUMN name_excluded INTEGER NOT NULL DEFAULT 0",[])?;
    }
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('feishu_board_inputs') WHERE name='source_created_ms')",[],|r|r.get::<_,bool>(0))? {
        db.execute("ALTER TABLE feishu_board_inputs ADD COLUMN source_created_ms INTEGER",[])?;
    }
    db.execute_batch("CREATE TABLE IF NOT EXISTS feishu_name_rules (
        id INTEGER PRIMARY KEY AUTOINCREMENT, owner TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('literal','regex')),
        pattern TEXT NOT NULL, UNIQUE(owner,kind,pattern));
        CREATE TABLE IF NOT EXISTS feishu_name_releases (
            owner TEXT NOT NULL, kind TEXT NOT NULL, pattern TEXT NOT NULL, through_ms INTEGER NOT NULL,
            PRIMARY KEY(owner,kind,pattern)) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS feishu_unresolved_mentions (
            owner TEXT NOT NULL, chat_id TEXT NOT NULL, message_id TEXT NOT NULL,retry_at INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(owner,chat_id,message_id)) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS feishu_unresolved_due ON feishu_unresolved_mentions(owner,retry_at);
        CREATE TABLE IF NOT EXISTS feishu_name_samples (
            owner TEXT NOT NULL, chat_id TEXT NOT NULL, sample INTEGER NOT NULL DEFAULT 0, hint_ms INTEGER NOT NULL DEFAULT 0, checked_ms INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(owner,chat_id)) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS feishu_last_sample ON feishu_name_samples(sample);
        INSERT INTO feishu_chat_rules(owner,chat_id,chat_name,version)
            SELECT owner_identity,chat_id,NULLIF(chat_name,chat_id),0 FROM feishu_boards WHERE true
            ON CONFLICT(owner,chat_id) DO UPDATE SET chat_name=excluded.chat_name WHERE length(excluded.chat_name)>0;
        DROP VIEW IF EXISTS feishu_board_rules;
        CREATE VIEW feishu_board_rules AS SELECT *,
            ignored_at_ms IS NOT NULL OR coalesce(mute_until_ms=-1 OR mute_until_ms>unixepoch('subsec')*1000,0) AS explicitly_blocked,
            ignored_at_ms IS NOT NULL OR coalesce(mute_until_ms=-1 OR mute_until_ms>unixepoch('subsec')*1000,0) OR name_excluded AS blocked,
            nullif(max(coalesce(resumed_at_ms,0),coalesce(mute_until_ms,0)),0) AS observe_from_ms FROM feishu_chat_rules;")?;
    Ok(())
}

fn apply_match(
    db: &Connection,
    owner: &str,
    chat: &str,
    name: &str,
    rules: &[Matcher],
) -> Result<()> {
    if name.is_empty() && !rules.is_empty() {
        // Old databases may contain a board whose name was never resolved.
        // Recheck its pending inputs after metadata discovery before claiming them again.
        db.execute("UPDATE feishu_board_inputs SET state='queued',run_id=NULL WHERE owner_identity=?1 AND chat_id=?2 AND state='running'",params![owner,chat])?;
        db.execute("UPDATE feishu_board_runs SET state='superseded',finished_at=unixepoch() WHERE owner_identity=?1 AND chat_id=?2 AND state='running'",params![owner,chat])?;
        return Ok(());
    }
    let excluded = rules.iter().any(|rule| rule.matches(name));
    let changed = db.execute("UPDATE feishu_chat_rules SET name_excluded=?3,version=version+1,
        resumed_at_ms=CASE WHEN ?3 THEN resumed_at_ms ELSE CAST(unixepoch('subsec')*1000 AS INTEGER) END
        WHERE owner=?1 AND chat_id=?2 AND name_excluded<>?3",params![owner,chat,excluded])?;
    if changed != 0 && excluded {
        db.execute(
            "DELETE FROM feishu_unresolved_mentions WHERE owner=?1 AND chat_id=?2",
            params![owner, chat],
        )?;
        db.execute("UPDATE feishu_board_inputs SET state='name_excluded' WHERE owner_identity=?1 AND chat_id=?2 AND state IN ('queued','running')",params![owner,chat])?;
        db.execute("UPDATE feishu_board_runs SET state='name_excluded',finished_at=unixepoch() WHERE owner_identity=?1 AND chat_id=?2 AND state='running'",params![owner,chat])?;
        db.execute("UPDATE feishu_boards SET session=NULL,session_home=NULL,last_error=NULL,retry_at=0 WHERE owner_identity=?1 AND chat_id=?2",params![owner,chat])?;
    }
    Ok(())
}

pub(in crate::store) fn observe_name(
    db: &Connection,
    owner: &str,
    chat: &str,
    name: &str,
) -> Result<()> {
    if name.is_empty() {
        return Ok(());
    }
    let changed = db.execute(
        "INSERT INTO feishu_chat_rules(owner,chat_id,chat_name,version) VALUES(?1,?2,?3,0)
        ON CONFLICT(owner,chat_id) DO UPDATE SET chat_name=?3 WHERE chat_name IS NOT ?3",
        params![owner, chat, name],
    )?;
    if changed != 0 {
        db.execute(
            "UPDATE feishu_boards SET chat_name=?3 WHERE owner_identity=?1 AND chat_id=?2",
            params![owner, chat, name],
        )?;
        apply_match(db, owner, chat, name, &matchers(db, owner)?)?;
        // A first lookup can finish after deletion, or discover the group on a later overlap page.
        let last_check:i64=db.query_row("SELECT coalesce((SELECT checked_ms FROM feishu_name_samples WHERE owner=?1 AND chat_id=?2),0)",params![owner,chat],|r|r.get(0))?;
        let releases = rules(
            db,
            owner,
            "SELECT through_ms,kind,pattern FROM feishu_name_releases WHERE owner=?1 ORDER BY through_ms DESC",
        )?;
        for (through, rule) in releases.into_iter().take_while(|(at, _)| *at >= last_check) {
            if rule.compile()?.matches(name) {
                advance_release(db, owner, chat, through)?;
                break;
            }
        }
    }
    db.execute("UPDATE feishu_name_samples SET checked_ms=CAST(unixepoch('subsec')*1000 AS INTEGER) WHERE owner=?1 AND chat_id=?2",params![owner,chat])?;
    Ok(())
}

fn advance_release(db: &Connection, owner: &str, chat: &str, through: i64) -> Result<()> {
    let advanced=db.execute("UPDATE feishu_chat_rules SET resumed_at_ms=?3,version=version+1 WHERE owner=?1 AND chat_id=?2
        AND coalesce(resumed_at_ms,0)<?3",params![owner,chat,through])?;
    if advanced != 0 {
        db.execute("UPDATE feishu_board_inputs SET state='name_excluded' WHERE owner_identity=?1 AND chat_id=?2
            AND state IN ('queued','running') AND coalesce(source_created_ms,source_at*1000)<?3",params![owner,chat,through])?;
        db.execute("UPDATE feishu_board_inputs SET state='queued',run_id=NULL WHERE owner_identity=?1 AND chat_id=?2
            AND state IN ('queued','running') AND run_id IS NOT NULL",params![owner,chat])?;
        db.execute("UPDATE feishu_board_runs SET state='superseded',finished_at=unixepoch() WHERE owner_identity=?1 AND chat_id=?2 AND state='running'",params![owner,chat])?;
        db.execute("UPDATE feishu_boards SET session=NULL,session_home=NULL,retry_at=0,last_error=NULL WHERE owner_identity=?1 AND chat_id=?2",params![owner,chat])?;
    }
    Ok(())
}

pub(in crate::store) fn queued_names_ready(
    db: &Connection,
    owner: &str,
    chat: &str,
) -> Result<bool> {
    let oldest=db.query_row("SELECT coalesce(min(coalesce(source_created_ms,source_at*1000)),0) FROM feishu_board_inputs
        WHERE owner_identity=?1 AND chat_id=?2 AND state='queued'",params![owner,chat],|r|r.get(0))?;
    name_ready(db, owner, chat, oldest)
}

fn reconcile(db: &Connection, owner: &str) -> Result<()> {
    let rules = matchers(db, owner)?;
    let mut query = db.prepare_cached(
        "SELECT chat_id,coalesce(chat_name,'') FROM feishu_chat_rules WHERE owner=?1",
    )?;
    let groups = query
        .query_map([owner], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (chat, name) in groups {
        apply_match(db, owner, &chat, &name, &rules)?;
    }
    Ok(())
}

pub(in crate::store) fn name_ready(
    db: &Connection,
    owner: &str,
    chat: &str,
    source_ms: i64,
) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM feishu_chat_rules WHERE owner=?1 AND chat_id=?2 AND length(chat_name)>0)
        OR (NOT EXISTS(SELECT 1 FROM feishu_name_rules WHERE owner=?1)
        AND NOT EXISTS(SELECT 1 FROM feishu_name_releases WHERE owner=?1 AND through_ms>=?3))",params![owner,chat,source_ms],|r|r.get(0))?)
}

impl Store {
    pub fn name_sample(&self) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT coalesce(max(sample),0) FROM feishu_name_samples",
            [],
            |r| r.get(0),
        )?)
    }

    // Rotate unresolved identities in bounded batches. Retain only source IDs until the name is known.
    pub fn due_unresolved_mentions(
        &mut self,
        owner: &str,
        now: i64,
    ) -> Result<Vec<(String, String)>> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_retry_unresolved_names")?;
        let rows=tx.prepare_cached("SELECT chat_id,message_id FROM feishu_unresolved_mentions WHERE owner=?1 AND retry_at<=?2 ORDER BY retry_at,chat_id,message_id LIMIT 50")?
            .query_map(params![owner,now],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for (chat, id) in &rows {
            tx.execute("UPDATE feishu_unresolved_mentions SET retry_at=?4 WHERE owner=?1 AND chat_id=?2 AND message_id=?3",params![owner,chat,id,now+180])?;
        }
        timing::commit(tx, clock)?;
        Ok(rows)
    }
    pub(crate) fn has_name_rules(&self, owner: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM feishu_name_rules WHERE owner=?1)",
            [owner],
            |r| r.get(0),
        )?)
    }
    pub(crate) fn list_name_rules(&self, owner: &str) -> Result<Vec<Value>> {
        Ok(rules(&self.db, owner, ACTIVE)?
            .into_iter()
            .map(|(id, r)| json!({"id":id,"kind":r.kind,"pattern":r.pattern}))
            .collect())
    }
    pub(crate) fn add_name_rule(
        &mut self,
        owner: &str,
        rule: NameRule,
    ) -> Result<std::result::Result<(), String>> {
        if let Err(err) = rule.compile() {
            return Ok(Err(err.to_string()));
        }
        let (tx, clock) = timing::begin(&mut self.db, "feishu_name_rule_add")?;
        let kind = match rule.kind {
            RuleKind::Literal => "literal",
            RuleKind::Regex => "regex",
        };
        if tx.execute("INSERT INTO feishu_name_rules(owner,kind,pattern) VALUES(?1,?2,?3) ON CONFLICT DO NOTHING",params![owner,kind,rule.pattern])? != 0 {
            reconcile(&tx,owner)?;
        }
        timing::commit(tx, clock)?;
        Ok(Ok(()))
    }
    pub(crate) fn remove_name_rule(&mut self, owner: &str, id: i64) -> Result<()> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_name_rule_remove")?;
        tx.execute("INSERT INTO feishu_name_releases(owner,kind,pattern,through_ms)
            SELECT owner,kind,pattern,CAST(unixepoch('subsec')*1000 AS INTEGER) FROM feishu_name_rules WHERE owner=?1 AND id=?2
            ON CONFLICT(owner,kind,pattern) DO UPDATE SET through_ms=max(through_ms,excluded.through_ms)",params![owner,id])?;
        if tx.execute(
            "DELETE FROM feishu_name_rules WHERE owner=?1 AND id=?2",
            params![owner, id],
        )? != 0
        {
            reconcile(&tx, owner)?;
        }
        timing::commit(tx, clock)?;
        Ok(())
    }
}
