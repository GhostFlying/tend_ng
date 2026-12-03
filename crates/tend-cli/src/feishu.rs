use anyhow::{Context, Result, bail, ensure};
use protocol::{
    DEFAULT_LISTEN, FEISHU_SUGGESTIONS_PATH, TOKEN_ENV, valid_feishu_chat_id, valid_id,
};
use serde_json::{Value, json};
use std::{env, time::Duration};

const USAGE: &str = "Usage:
  tend feishu-suggestions list [before]
  tend feishu-suggestions list-all [before]
  tend feishu-suggestions name-rules
  tend feishu-suggestions add-name-rule [--regex] <pattern>
  tend feishu-suggestions remove-name-rule <id>
  tend feishu-suggestions threshold <positive-count>
  tend feishu-suggestions mute <oc_chat_id> <1h|2h|4h|8h|1d|3d|7d|forever|off>
  tend feishu-suggestions remove-todo <oc_chat_id> <item> <revision> <todo>
  tend feishu-suggestions sync
  tend feishu-suggestions read <oc_chat_id> [before]
  tend feishu-suggestions item <oc_chat_id> <item> [before-revision]
  tend feishu-suggestions ignore <oc_chat_id> <item> <revision>
  tend feishu-suggestions restore <oc_chat_id> <item> <revision>
  tend feishu-suggestions ignore-chat <oc_chat_id>
  tend feishu-suggestions ignored-chats
  tend feishu-suggestions restore-chat <oc_chat_id>
  tend feishu-suggestions discuss <oc_chat_id> <item> <revision> [existing-chat]
  tend feishu-suggestions handoff <oc_chat_id> <item> <revision>
  tend feishu-suggestions todo-preview|todo-work|todo-sync <oc_chat_id> <item> <revision> <todo>
  tend feishu-suggestions input-status <main-message-id>
  tend feishu-suggestions input-retry <main-message-id> <input-seq> <failed-generation>
  tend feishu-suggestions handoff-status <oc_chat_id> <item> <revision>
  tend feishu-suggestions handoff-retry <oc_chat_id> <item> <revision> <failed-generation>

Discuss attaches a reference without posting a message.
The whole-item handoff and todo-sync share context. todo-preview reads the frozen selection.
todo-work asks Main Chat to handle the selected todo now.
Keep the Feishu chat ID, item ID and revision to replay or check the original transfer.";

pub fn issue_group_change(args: &[String]) -> Result<protocol::ChangeIssueFeishuGroup> {
    use protocol::FeishuGroupAction::{Bind, Create, Stop};
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (action, chat_id, remaining) = match args.as_slice() {
        ["create", rest @ ..] => (Create, None, rest),
        ["bind", chat, rest @ ..] if valid_feishu_chat_id(chat) => {
            (Bind, Some(chat.to_string()), rest)
        }
        ["stop", rest @ ..] => (Stop, None, rest),
        _ => bail!("use create, bind <oc_chat_id> or stop"),
    };
    let operation_id = match remaining {
        [] => protocol::new_id(),
        [id] if valid_id(id) => id.to_string(),
        _ => bail!("expected at most one valid operation ID"),
    };
    Ok(protocol::ChangeIssueFeishuGroup {
        operation_id,
        change: protocol::FeishuGroupChange { action, chat_id },
    })
}

pub fn run(args: &[String]) -> Result<()> {
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    if matches!(args.as_slice(), [] | ["--help"]) {
        println!("{USAGE}");
        return Ok(());
    }
    let base = env::var("TEND_URL").unwrap_or_else(|_| format!("http://{DEFAULT_LISTEN}"));
    let token = env::var(TOKEN_ENV).context("set TEND_TOKEN before calling Tend")?;
    ensure!(!token.is_empty(), "TEND_TOKEN is empty");
    let http = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .build();
    let auth = format!("Bearer {token}");
    let root = format!("{}{FEISHU_SUGGESTIONS_PATH}", base.trim_end_matches('/'));
    let response = match args.as_slice() {
        [cmd @ ("list" | "list-all"), rest @ ..] if rest.len() <= 1 => {
            let request = http
                .get(&format!("{root}/boards"))
                .set("Authorization", &auth);
            let request = if *cmd == "list-all" {
                request.query("view", "all")
            } else {
                request
            };
            let request = if let Some(before) = rest.first() {
                request.query("before", before)
            } else {
                request
            };
            super::checked(request.call())?
        }
        ["input-status", message] if valid_id(message) => super::checked(
            http.get(&format!("{root}/handoff-inputs/{message}"))
                .set("Authorization", &auth)
                .call(),
        )?,
        ["input-retry", message, seq, generation] if valid_id(message) => super::send(
            &http,
            &format!("{root}/handoff-inputs/{message}"),
            &auth,
            &json!({"input_seq":positive(seq)?, "generation":positive(generation)?}),
        )?,
        ["name-rules"] => super::checked(
            http.get(&format!("{root}/name-rules"))
                .set("Authorization", &auth)
                .call(),
        )?,
        ["add-name-rule", pattern] => super::send(
            &http,
            &format!("{root}/name-rules"),
            &auth,
            &json!({"pattern":pattern}),
        )?,
        ["add-name-rule", "--regex", pattern] => super::send(
            &http,
            &format!("{root}/name-rules"),
            &auth,
            &json!({"kind":"regex","pattern":pattern}),
        )?,
        ["remove-name-rule", id] => super::send(
            &http,
            &format!("{root}/name-rules/{}/remove", positive(id)?),
            &auth,
            &json!({}),
        )?,
        ["threshold", value] => super::send(
            &http,
            &format!("{root}/settings"),
            &auth,
            &json!({"member_threshold":positive(value)?}),
        )?,
        ["mute", chat, duration] if valid_feishu_chat_id(chat) => super::send(
            &http,
            &format!("{root}/boards/{chat}/mute"),
            &auth,
            &json!({"duration":duration}),
        )?,
        ["remove-todo", chat, item, rev, todo]
            if valid_feishu_chat_id(chat) && valid_id(item) && valid_id(todo) =>
        {
            super::send(
                &http,
                &format!("{root}/boards/{chat}/items/{item}/todos/{todo}/remove"),
                &auth,
                &json!({"revision":positive(rev)?}),
            )?
        }
        ["sync"] => super::send(&http, &format!("{root}/sync"), &auth, &json!({}))?,
        ["ignored-chats"] => super::checked(
            http.get(&format!("{root}/ignored-chats"))
                .set("Authorization", &auth)
                .call(),
        )?,
        [command @ ("ignore-chat" | "restore-chat"), chat] => {
            ensure!(
                valid_feishu_chat_id(chat),
                "expected a stable Feishu oc_ chat ID"
            );
            super::send(
                &http,
                &format!("{root}/ignored-chats"),
                &auth,
                &json!({"chat_id":chat,"ignored":*command=="ignore-chat"}),
            )?
        }
        ["read", chat, rest @ ..] if valid_feishu_chat_id(chat) && rest.len() <= 1 => {
            let request = http
                .get(&format!("{root}/boards/{chat}"))
                .set("Authorization", &auth);
            let request = if let Some(before) = rest.first() {
                request.query("before", before)
            } else {
                request
            };
            super::checked(request.call())?
        }
        ["item", chat, id, rest @ ..]
            if valid_feishu_chat_id(chat) && valid_id(id) && rest.len() <= 1 =>
        {
            let request = http
                .get(&format!("{root}/boards/{chat}/items/{id}"))
                .set("Authorization", &auth);
            let request = if let Some(before) = rest.first() {
                positive(before)?;
                request.query("before_revision", before)
            } else {
                request
            };
            super::checked(request.call())?
        }
        [command, chat, id, revision, rest @ ..] if valid_feishu_chat_id(chat) && valid_id(id) => {
            let version = positive(revision)?;
            let path = format!("{root}/boards/{chat}/items/{id}");
            (match (*command, rest) {
                ("ignore" | "restore", []) => super::send(
                    &http,
                    &format!("{path}/ignore"),
                    &auth,
                    &json!({"revision":version,"ignored":*command=="ignore"}),
                ),
                ("discuss", [] | [_]) if rest.first().is_none_or(|chat| valid_id(chat)) => {
                    super::send(
                        &http,
                        &format!("{path}/discussions"),
                        &auth,
                        &json!({"revision":version,"chat_id":rest.first()}),
                    )
                }
                ("todo-preview", [todo]) if valid_id(todo) => super::checked(
                    http.get(&format!("{path}/todos/{todo}/handoff")).set("Authorization",&auth).query("revision",revision).call()
                ),
                (cmd @ ("todo-work" | "todo-sync"), [todo]) if valid_id(todo) => super::send(
                    &http, &format!("{path}/todos/{todo}/handoff"), &auth,
                    &json!({"revision":version,"mode":if cmd=="todo-work" { "work" } else { "sync" }}),
                ),
                ("handoff", []) => super::send(
                    &http,
                    &format!("{path}/handoff"),
                    &auth,
                    &json!({"revision":version}),
                ),
                ("handoff-status", []) => super::checked(
                    http.get(&format!("{path}/handoff"))
                        .set("Authorization", &auth)
                        .query("revision", revision)
                        .call(),
                ),
                ("handoff-retry", [generation]) => super::send(
                    &http,
                    &format!("{path}/handoff"),
                    &auth,
                    &json!({"revision":version,"retry_generation":positive(generation)?}),
                ),
                _ => bail!("{USAGE}"),
            })
            .with_context(|| format!("Feishu chat {chat}, item {id}, revision {version}"))?
        }
        _ => bail!("{USAGE}"),
    };
    let body: Value = response.into_json()?;
    println!("{}", serde_json::to_string(&body)?);
    Ok(())
}

fn positive(value: &str) -> Result<i64> {
    let value = value
        .parse()
        .context("expected a positive revision or generation")?;
    ensure!(value > 0, "expected a positive revision or generation");
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_group_command_preserves_replay_identity() -> Result<()> {
        let args = ["bind", "oc_demo", "original"].map(String::from);
        let wire = serde_json::to_value(issue_group_change(&args)?)?;
        assert_eq!(
            wire,
            json!({"action":"bind","chat_id":"oc_demo","operation_id":"original"})
        );
        let request: protocol::ChangeIssueFeishuGroup = serde_json::from_value(wire)?;
        assert!(request.change.valid());
        assert!(issue_group_change(&["bind".into(), "unknown".into()]).is_err());
        Ok(())
    }
}
