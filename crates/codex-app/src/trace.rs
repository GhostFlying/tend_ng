//! Read the user-visible steps of a single recorded turn. The history API on
//! some Codex versions omits code-mode tool calls when rebuilding old turns.
use crate::{Turn, TurnStatus, usage::rollout_index, validate_home};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::Path,
};

pub fn read(home: &Path, thread: &str, turn: &str) -> Option<Turn> {
    let home = validate_home(home).ok()?;
    let paths = rollout_index(&home).ok()?;
    let path = paths.get(thread)?.as_ref()?;
    project(BufReader::new(File::open(path).ok()?), thread, turn).ok()?
}

fn excerpt(value: &Value) -> String {
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        _ => value.to_string(),
    };
    let mut chars = text.chars();
    let mut clipped: String = chars.by_ref().take(2048).collect();
    if chars.next().is_some() {
        clipped.push_str("\n…（节选）");
    }
    clipped
}

fn project(mut reader: impl BufRead, thread: &str, turn: &str) -> io::Result<Option<Turn>> {
    let mut found = false;
    let mut verified = false;
    let mut items = Vec::<Value>::new();
    let mut calls = HashMap::new();
    const MAX_RECORD: u64 = 8 * 1024 * 1024;
    let mut line = Vec::new();
    let mut status = TurnStatus::InProgress;
    loop {
        line.clear();
        let bytes = (&mut reader)
            .take(MAX_RECORD)
            .read_until(b'\n', &mut line)?;
        if bytes == 0 {
            break;
        }
        // An active writer may not have finished its final record yet.
        if line.last() != Some(&b'\n') {
            // A large attachment can exceed the parser budget. Fall back to
            // Codex history rather than crossing an unverified turn boundary.
            if bytes as u64 == MAX_RECORD {
                return Ok(None);
            }
            break;
        }
        let record: Value = serde_json::from_slice(&line).map_err(io::Error::other)?;
        let p = &record["payload"];
        let category = record["type"].as_str().unwrap_or_default();
        let kind = p["type"].as_str().unwrap_or_default();
        if category == "session_meta" {
            if p["id"] != thread {
                return Ok(None);
            }
            verified = true;
        }
        if category == "turn_context" || (category == "event_msg" && kind == "task_started") {
            if found && p["turn_id"] != turn {
                break;
            }
            found = verified && p["turn_id"] == turn;
        }
        if !found {
            continue;
        }
        let at = &record["timestamp"];
        match (category, kind) {
            ("event_msg", "task_complete" | "turn_aborted")
                if p["turn_id"].is_null() || p["turn_id"] == turn =>
            {
                status = if kind == "turn_aborted" {
                    TurnStatus::Interrupted
                } else {
                    TurnStatus::Completed
                };
                break;
            }
            ("event_msg", "agent_message")
                if p["message"].as_str().is_some_and(|s| !s.is_empty()) =>
            {
                items.push(json!({"type":"agentMessage","text":p["message"],"timestamp":at}));
            }
            ("response_item", "function_call" | "custom_tool_call") => {
                let Some(id) = p["call_id"].as_str() else {
                    continue;
                };
                calls.insert(id.to_owned(), items.len());
                let args = if kind == "function_call" {
                    &p["arguments"]
                } else {
                    &p["input"]
                };
                items.push(json!({"type":"traceCall","id":id,"tool":p["name"],"input":excerpt(args),"timestamp":at}));
            }
            ("response_item", "function_call_output" | "custom_tool_call_output") => {
                if let Some(index) = p["call_id"].as_str().and_then(|id| calls.remove(id)) {
                    items[index]["output"] = Value::String(excerpt(&p["output"]));
                    items[index]["returnedAt"] = at.clone();
                }
            }
            _ => {}
        }
    }
    Ok((found && !items.is_empty()).then(|| Turn {
        id: turn.into(),
        status,
        items_view: None,
        items,
        error: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projects_only_the_requested_turn_and_pairs_interleaved_calls() {
        let data = [
            json!({"type":"session_meta","payload":{"id":"thread"}}),
            json!({"type":"turn_context","payload":{"turn_id":"old"}}),
            json!({"type":"event_msg","payload":{"type":"agent_message","message":"other turn"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"target"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"private input"}}),
            json!({"type":"event_msg","payload":{"type":"agent_reasoning","text":"private reasoning"}}),
            json!({"type":"event_msg","payload":{"type":"agent_message","message":"waiting"}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call","call_id":"a","name":"exec","input":"echo 1"}}),
            json!({"type":"response_item","payload":{"type":"function_call","call_id":"b","name":"wait","arguments":"{}"}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"b","output":"second"}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"a","output":[{"type":"input_text","text":"first"}]}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"target"}}),
            json!({"type":"event_msg","payload":{"type":"agent_message","message":"late"}}),
        ].iter().map(|r|format!("{r}\n")).collect::<String>();
        let result = project(data.as_bytes(), "thread", "target")
            .unwrap()
            .unwrap();
        assert_eq!(result.status, TurnStatus::Completed);
        assert_eq!(result.items.len(), 3);
        assert_eq!(result.items[1]["output"], "first");
        assert_eq!(result.items[2]["output"], "second");
        assert!(
            project(data.as_bytes(), "different", "target")
                .unwrap()
                .is_none()
        );
    }
}
