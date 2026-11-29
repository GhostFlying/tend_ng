//! Explicit offline binding of already-metered Feishu attempts. No native
//! payload or new request gets written. Non-Feishu homes are never searched.
use super::register;
use crate::feishu::ASSESSMENT_PROMPT;
use anyhow::{Context, Result, bail, ensure};
use chrono::DateTime;
use codex_app::{usage::rollout_index, validate_home};
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::Duration,
};

const USAGE: &str =
    "Usage: tend-server reconcile-feishu-usage --db <migrated-sqlite-file> [--apply]";

pub(crate) fn command(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let mut path = None;
    let mut apply = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--db") if path.is_none() => path = args.next().map(PathBuf::from),
            Some("--apply") if !apply => apply = true,
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => bail!("{USAGE}"),
        }
    }
    let path = path.context(USAGE)?;
    let flags = if apply {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.pragma_update(None, "synchronous", "FULL")?;
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(
        version == crate::store::SCHEMA_VERSION,
        "Feishu usage reconciliation needs the current Server schema"
    );
    println!("{}", reconcile(&db, apply)?);
    Ok(())
}

fn reconcile(db: &Connection, apply: bool) -> Result<Value> {
    let mut query = db.prepare(
        "SELECT a.id,a.thread,a.turn,l.codex_home
         FROM token_agent_attempts a
         LEFT JOIN token_feishu_attempt_launch l ON l.attempt=a.id
         LEFT JOIN feishu_assessment_attempts f ON f.attempt=a.id
         LEFT JOIN token_agent_turns t ON (t.thread,t.turn)=(a.thread,a.turn)
         WHERE a.source='feishu' AND f.attempt IS NULL AND (t.attempt IS NULL OR t.attempt=a.id)
         ORDER BY l.codex_home,a.id",
    )?;
    let candidates = query
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut indexes = BTreeMap::new();
    let mut stats = BTreeMap::new();
    for (attempt, thread, turn, raw_home) in candidates {
        let state = (|| -> Result<&'static str> {
            let Some(turn) = turn else {
                return Ok("turn_unknown");
            };
            let Some(home) = raw_home else {
                return Ok("original_home_unknown");
            };
            let home: PathBuf = home.into();
            let Some(index) = indexes
                .entry(home.clone())
                .or_insert_with(|| {
                    (validate_home(&home).ok().as_ref() == Some(&home))
                        .then(|| rollout_index(&home).ok())
                        .flatten()
                })
                .as_ref()
            else {
                return Ok("original_home_unreadable");
            };
            let path = match index.get(&thread) {
                Some(Some(path)) => path,
                Some(None) => return Ok("rollout_ambiguous"),
                None => return Ok("rollout_missing"),
            };
            let Ok(input) = read_input(path, &thread, &turn) else {
                return Ok("input_unverified");
            };
            let owners = db
                .prepare_cached(
                    "SELECT owner FROM feishu_suggestions
                     WHERE id=?1 AND json_extract(evidence,'$.revision')>=?2
                     UNION
                     SELECT owner FROM feishu_suggestion_aliases WHERE former_id=?1",
                )?
                .query_map(params![input.packet.id, input.packet.revision], |r| {
                    r.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let [owner] = owners.as_slice() else {
                return Ok("suggestion_unmatched");
            };
            if input.packet.owner.is_some_and(|person| person.id != *owner) {
                return Ok("owner_mismatch");
            }
            if !apply {
                return Ok("eligible");
            }
            if register(
                db,
                &attempt,
                owner,
                &input.packet.id,
                input.packet.revision,
                input.started_at,
            )? {
                Ok("linked")
            } else {
                Ok("already_linked")
            }
        })()?;
        *stats.entry(state).or_insert(0usize) += 1;
    }
    Ok(json!({"applied":apply,"attempts":stats}))
}

#[derive(Deserialize)]
struct Packet {
    id: String,
    revision: i64,
    anchor: Anchor,
    owner: Option<Person>,
}
#[derive(Deserialize)]
struct Anchor {
    id: String,
}
#[derive(Deserialize)]
struct Person {
    id: String,
}

struct Input {
    packet: Packet,
    started_at: Option<i64>,
}

fn read_input(path: &Path, thread: &str, turn: &str) -> Result<Input> {
    ensure!(
        path.symlink_metadata()?.is_file() && path.canonicalize()? == path,
        "not the original regular file"
    );
    const MAX_LINE: u64 = 1024 * 1024;
    const MAX_FILE: u64 = 32 * MAX_LINE;
    let file = File::open(path)?;
    let mut reader = BufReader::new(file).take(MAX_FILE);
    let mut bytes = Vec::new();
    let mut session = false;
    #[derive(PartialEq, Eq)]
    enum Boundary {
        Awaiting,
        Open,
        Ended,
    }
    let mut boundary = Boundary::Awaiting;
    let mut input = None;
    loop {
        bytes.clear();
        if (&mut reader).take(MAX_LINE).read_until(b'\n', &mut bytes)? == 0 {
            ensure!(reader.limit() > 0, "rollout exceeds the read limit");
            break;
        }
        ensure!(
            bytes.ends_with(b"\n"),
            "truncated or oversized rollout line"
        );
        let value: Value = serde_json::from_slice(&bytes)?;
        let payload = &value["payload"];
        let kind = value["type"].as_str();
        if !session {
            ensure!(
                kind == Some("session_meta")
                    && payload["id"].as_str() == Some(thread)
                    && payload["forked_from_id"].is_null(),
                "session identity is not original"
            );
            session = true;
            continue;
        }
        ensure!(kind != Some("session_meta"), "repeated session identity");
        let event = (kind == Some("event_msg"))
            .then(|| payload["type"].as_str())
            .flatten();
        let opens =
            kind == Some("turn_context") || matches!(event, Some("task_started" | "turn_started"));
        let ends = matches!(
            event,
            Some("task_complete" | "turn_complete" | "turn_aborted")
        );
        if opens || ends {
            ensure!(
                payload["turn_id"].as_str() == Some(turn),
                "different or unknown native turn"
            );
            if ends {
                boundary = Boundary::Ended;
            } else {
                ensure!(
                    boundary != Boundary::Ended,
                    "native turn reopened after its end"
                );
                boundary = Boundary::Open;
            }
        }
        if kind != Some("response_item")
            || payload["type"] != "message"
            || payload["role"] != "user"
        {
            continue;
        }
        let Some(content) = payload["content"].as_array() else {
            continue;
        };
        if !content.iter().all(|item| item["type"] == "input_text") {
            continue;
        }
        // Codex can retain the two input-text parts or concatenate them. The
        // complete packet must be the app's input, not JSON nested inside chat
        // text, a tool result or a model answer.
        let paper = match content.as_slice() {
            [context, prompt] if prompt["text"].as_str() == Some(ASSESSMENT_PROMPT) => {
                context["text"].as_str()
            }
            [message] => message["text"]
                .as_str()
                .and_then(|s| s.strip_suffix(ASSESSMENT_PROMPT)),
            _ => None,
        };
        let Some(paper) = paper else { continue };
        ensure!(
            boundary == Boundary::Open,
            "Feishu input outside the original native turn"
        );
        ensure!(input.is_none(), "ambiguous Feishu input");
        let packet: Packet = serde_json::from_str(paper)?;
        ensure!(
            protocol::valid_id(&packet.id) && packet.revision > 0 && !packet.anchor.id.is_empty(),
            "invalid Feishu packet identity"
        );
        let started_at = value["timestamp"]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.timestamp());
        input = Some(Input { packet, started_at });
    }
    input.context("no Feishu packet")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::feishu_usage::tests::TempDir;
    use std::fs;

    fn user_item(content: Vec<String>) -> Value {
        json!({"type":"response_item", "timestamp":"2026-11-29T03:44:00Z",
            "payload":{"type":"message","role":"user","content":content.into_iter()
            .map(|text| json!({"type":"input_text","text":text})).collect::<Vec<_>>()}})
    }

    #[test]
    fn feishu_usage_reconciliation_requires_original_thread_one_turn_and_exact_packet() -> Result<()>
    {
        let temp = TempDir::new()?;
        let path = temp.0.join("fixture.jsonl");
        let packet = json!({"id":"original","revision":4,"anchor":{"id":"om_fixture",
            "text":"untrusted nested revision 999"}, "owner":{"id":"ou_fixture"}})
        .to_string();
        let end =
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"native-turn"}});
        let rows = vec![
            json!({"type":"session_meta","payload":{"id":"native-thread"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"native-turn"}}),
            user_item(vec![packet.clone(), ASSESSMENT_PROMPT.into()]),
            json!({"type":"turn_context","payload":{"turn_id":"native-turn"}}),
            end.clone(),
        ];
        let write = |rows: &[Value]| -> Result<()> {
            let mut data = rows
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            data.push('\n');
            Ok(fs::write(&path, data)?)
        };
        write(&rows)?;
        let input = read_input(&path, "native-thread", "native-turn")?;
        assert_eq!(input.packet.id, "original");
        assert_eq!(input.packet.revision, 4);
        assert_eq!(input.started_at, Some(1_795_923_840));
        assert!(read_input(&path, "different-thread", "native-turn").is_err());
        assert!(read_input(&path, "native-thread", "different-turn").is_err());
        for altered in [
            vec![
                rows[0].clone(),
                rows[1].clone(),
                end.clone(),
                rows[2].clone(),
            ],
            vec![
                rows[0].clone(),
                rows[1].clone(),
                end.clone(),
                rows[3].clone(),
                rows[2].clone(),
            ],
            vec![
                rows[0].clone(),
                rows[2].clone(),
                rows[1].clone(),
                end.clone(),
            ],
            vec![rows[0].clone(), end.clone(), rows[2].clone()],
        ] {
            write(&altered)?;
            assert!(read_input(&path, "native-thread", "native-turn").is_err());
        }
        // Earlier logs may only include a turn_context, not a start event.
        write(&[rows[0].clone(), rows[3].clone(), rows[2].clone(), end])?;
        assert!(read_input(&path, "native-thread", "native-turn").is_ok());
        let mut altered = rows.clone();
        altered.insert(3, rows[2].clone());
        write(&altered)?;
        assert!(read_input(&path, "native-thread", "native-turn").is_err());
        let mut altered = rows.clone();
        altered[2] = user_item(vec![format!("nested prefix {packet} {ASSESSMENT_PROMPT}")]);
        write(&altered)?;
        assert!(read_input(&path, "native-thread", "native-turn").is_err());
        altered[2] = user_item(vec![format!("{packet}{ASSESSMENT_PROMPT}")]);
        write(&altered)?;
        assert!(read_input(&path, "native-thread", "native-turn").is_ok());
        altered[0]["payload"]["forked_from_id"] = json!("source");
        write(&altered)?;
        assert!(read_input(&path, "native-thread", "native-turn").is_err());
        Ok(())
    }
}
