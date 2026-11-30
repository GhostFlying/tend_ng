use anyhow::{Context, Result, bail, ensure};
use protocol::{
    DEFAULT_LISTEN, FEISHU_SUGGESTIONS_PATH, TOKEN_ENV, valid_feishu_chat_id, valid_id,
};
use serde_json::{Value, json};
use std::{env, time::Duration};

const USAGE: &str = "Usage:
  tend feishu-suggestions list [before]
  tend feishu-suggestions sync
  tend feishu-suggestions read <suggestion>
  tend feishu-suggestions ignore <suggestion> <revision>
  tend feishu-suggestions restore <suggestion> <revision>
  tend feishu-suggestions ignore-chat <oc_chat_id>
  tend feishu-suggestions ignored-chats
  tend feishu-suggestions restore-chat <oc_chat_id>
  tend feishu-suggestions discuss <suggestion> <revision> [existing-chat]
  tend feishu-suggestions handoff <suggestion> <revision>
  tend feishu-suggestions handoff-status <suggestion> <revision>
  tend feishu-suggestions handoff-retry <suggestion> <revision> <failed-generation>

Discuss attaches a reference without posting a message.
Handoff shares context with Main Chat without adding implementation authorization.
Keep the suggestion ID and revision to replay or check the original transfer.";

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
        ["list", rest @ ..] if rest.len() <= 1 => {
            let request = http.get(&root).set("Authorization", &auth);
            let request = if let Some(before) = rest.first() {
                request.query("before", before)
            } else {
                request
            };
            super::checked(request.call())?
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
        ["read", id] if valid_id(id) => super::checked(
            http.get(&format!("{root}/{id}"))
                .set("Authorization", &auth)
                .call(),
        )?,
        [command, id, revision, rest @ ..] if valid_id(id) => {
            let version = positive(revision)?;
            let path = format!("{root}/{id}");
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
            .with_context(|| format!("Feishu suggestion {id}, revision {version}"))?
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
