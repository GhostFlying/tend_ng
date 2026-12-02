//! Explicit offline binding of already-metered Feishu attempts. No native
//! payload or new request gets written. Non-Feishu homes are never searched.
use super::register;
use crate::feishu::{ASSESSMENT_PROMPT, assessment_input_digest};
use anyhow::{Context, Result, bail, ensure};
use chrono::DateTime;
use codex_app::{usage::rollout_index, validate_home};
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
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
         WHERE a.source='feishu' AND f.attempt IS NULL
           AND NOT EXISTS(SELECT 1 FROM feishu_board_runs b WHERE b.id=a.id)
           AND (t.attempt IS NULL OR t.attempt=a.id)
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
    anchor: Option<Anchor>,
    anchor_id: Option<String>,
    kind: Option<String>,
    owner: Option<Person>,
}

impl Packet {
    fn valid(&self) -> bool {
        let anchor = match (self.kind.as_deref(), &self.anchor, &self.anchor_id) {
            (None, Some(anchor), None) => Some(anchor.id.as_str()),
            (Some("delta"), None, Some(id)) => Some(id.as_str()),
            _ => None,
        };
        protocol::valid_id(&self.id) && self.revision > 0 && anchor.is_some_and(|id| !id.is_empty())
    }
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
    let mut input = None;
    visit_rollout(File::open(path)?, thread, |value, active| {
        let payload = &value["payload"];
        let kind = value["type"].as_str();
        if kind != Some("response_item")
            || payload["type"] != "message"
            || payload["role"] != "user"
        {
            return Ok(());
        }
        let Some(content) = payload["content"].as_array() else {
            return Ok(());
        };
        if !content.iter().all(|item| item["type"] == "input_text") {
            return Ok(());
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
        let Some(paper) = paper else { return Ok(()) };
        let active = active.context("Feishu input outside a native turn")?;
        if active != turn {
            return Ok(());
        }
        ensure!(input.is_none(), "ambiguous Feishu input");
        let packet: Packet = serde_json::from_str(paper)?;
        ensure!(packet.valid(), "invalid Feishu packet identity");
        let started_at = value["timestamp"]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.timestamp());
        input = Some(Input { packet, started_at });
        Ok(())
    })?;
    input.context("no Feishu packet")
}

/// Proof from the original retained log, independent of the card's current
/// session or whether its old App Server profile is still configured.
pub(in crate::store) struct NativeAssessmentTurn {
    pub id: String,
    pub completed: bool,
}

pub(in crate::store) fn recover_native_turn(
    file: File,
    thread: &str,
    attempt: &str,
    input_sha256: &str,
) -> Result<Option<NativeAssessmentTurn>> {
    let mut recovered: Option<NativeAssessmentTurn> = None;
    let mut failed = BTreeSet::new();
    visit_rollout(file, thread, |value, active| {
        let payload = &value["payload"];
        if value["type"] != "event_msg" {
            return Ok(());
        }
        match payload["type"].as_str() {
            Some("user_message") if payload["client_id"] == attempt => {
                let id = active.context("original assessment input outside a native turn")?;
                ensure!(protocol::valid_id(id), "invalid recovered native turn");
                ensure!(recovered.is_none(), "ambiguous original assessment input");
                let text = payload["message"]
                    .as_str()
                    .context("no original assessment text")?;
                ensure!(
                    [
                        "images",
                        "local_images",
                        "audio",
                        "local_audio",
                        "text_elements"
                    ]
                    .iter()
                    .all(|key| payload[*key].is_null()
                        || payload[*key].as_array().is_some_and(Vec::is_empty))
                        && assessment_input_digest([text]) == input_sha256,
                    "native input does not match the admitted assessment"
                );
                recovered = Some(NativeAssessmentTurn {
                    id: id.to_owned(),
                    completed: false,
                });
            }
            Some("error") => {
                if let Some(id) = active {
                    failed.insert(id.to_owned());
                }
            }
            Some("task_complete" | "turn_complete") => {
                if let Some(confirmed) = &mut recovered
                    && active == Some(confirmed.id.as_str())
                    && !failed.contains(&confirmed.id)
                {
                    confirmed.completed = true;
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(recovered)
}

fn visit_rollout(
    file: File,
    thread: &str,
    mut visit: impl FnMut(&Value, Option<&str>) -> Result<()>,
) -> Result<()> {
    const MAX_LINE: u64 = 1024 * 1024;
    const MAX_FILE: u64 = 32 * MAX_LINE;
    let mut reader = BufReader::new(file).take(MAX_FILE);
    let mut bytes = Vec::new();
    let mut session = false;
    let mut active_turn: Option<String> = None;
    let mut closed = BTreeSet::new();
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
            let id = payload["turn_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .context("unknown native turn")?;
            if ends {
                ensure!(
                    active_turn.as_deref().is_none_or(|active| active == id),
                    "native turn ended outside its own boundary"
                );
                visit(&value, active_turn.as_deref())?;
                active_turn = None;
                closed.insert(id.to_owned());
                continue;
            } else {
                ensure!(!closed.contains(id), "native turn reopened after its end");
                if active_turn.as_deref() != Some(id)
                    && let Some(previous) = active_turn.replace(id.to_owned())
                {
                    // A process can exit after recording a turn's input but
                    // before its closing event. A distinct starting turn is
                    // still a boundary, not proof of the prior turn settling.
                    closed.insert(previous);
                }
            }
        }
        visit(&value, active_turn.as_deref())?;
    }
    Ok(())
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
    fn recovers_only_a_unique_complete_client_input_in_its_original_turn() -> Result<()> {
        let temp = TempDir::new()?;
        let path = temp.0.join("fixture.jsonl");
        let encode = |kind: &str, payload: Value| json!({"type":kind,"payload":payload});
        let binding = encode("session_meta", json!({"id":"thread"}));
        let event =
            |kind: &str, turn: &str| encode("event_msg", json!({"type":kind,"turn_id":turn}));
        let user = |attempt: &str, message: &str| {
            encode(
                "event_msg",
                json!({"type":"user_message","client_id":attempt,"message":message}),
            )
        };
        let input = format!("{{}}{ASSESSMENT_PROMPT}");
        let digest = assessment_input_digest([&input[..]]);
        let subject = || recover_native_turn(File::open(&path)?, "thread", "attempt", &digest);
        let write = |rows: &[Value]| -> Result<()> {
            fs::write(
                &path,
                rows.iter()
                    .map(|row| format!("{row}\n"))
                    .collect::<String>(),
            )?;
            Ok(())
        };
        let prefix = [
            binding.clone(),
            event("task_started", "other"),
            user("another-attempt", &input),
            event("task_complete", "other"),
            event("task_started", "original"),
        ];
        let mut rows = prefix.to_vec();
        rows.push(user("attempt", ""));
        write(&rows)?;
        assert!(subject().is_err());
        rows.pop();
        write(&rows)?;
        assert!(subject()?.is_none());
        rows.push(user("attempt", &input));
        write(&rows)?;
        let partial = subject()?.expect("matching input");
        assert_eq!(partial.id, "original");
        assert!(!partial.completed);
        rows.push(event("task_complete", "original"));
        write(&rows)?;
        assert!(subject()?.expect("matching input and completion").completed);
        rows.insert(rows.len() - 1, event("error", "original"));
        write(&rows)?;
        assert!(!subject()?.expect("matching failed input").completed);
        rows.insert(rows.len() - 1, user("attempt", &input));
        write(&rows)?;
        assert!(subject().is_err());
        Ok(())
    }

    #[test]
    fn feishu_usage_reconciliation_requires_original_thread_bound_turn_and_exact_packet()
    -> Result<()> {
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
        let mut continued = rows.clone();
        let delta = json!({
            "kind":"delta", "id":"original", "revision":5, "anchor_id":"om_fixture",
            "upsert":[],"active_evidence_ids":["om_fixture"]
        });
        continued.extend([
            json!({"type":"turn_context","payload":{"turn_id":"next-turn"}}),
            user_item(vec![format!("{delta}{ASSESSMENT_PROMPT}")]),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"next-turn"}}),
        ]);
        write(&continued)?;
        assert_eq!(
            read_input(&path, "native-thread", "native-turn")?
                .packet
                .revision,
            4
        );
        assert_eq!(
            read_input(&path, "native-thread", "next-turn")?
                .packet
                .revision,
            5
        );
        assert!(read_input(&path, "native-thread", "absent-turn").is_err());
        continued.push(json!({"type":"turn_context","payload":{"turn_id":"native-turn"}}));
        write(&continued)?;
        assert!(read_input(&path, "native-thread", "next-turn").is_err());
        altered[0]["payload"]["forked_from_id"] = json!("source");
        write(&altered)?;
        assert!(read_input(&path, "native-thread", "native-turn").is_err());
        Ok(())
    }
}
