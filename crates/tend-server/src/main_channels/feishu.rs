//! A private bot conversation is a second view of main. Unlike an Issue group,
//! only its bound human can supply Router input, and messages are never batched.
use super::{Incoming, IncomingKind, Outgoing, Part, Provider};
use crate::feishu::{event_hub, page_rows, provider_process, request_key, visible_message_text};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

mod media;
mod merge_forward;
pub(super) use merge_forward::Record as ForwardRecord;

const HISTORY: &str = "/open-apis/im/v1/messages";
const INTAKE_CALL_LIMIT: Duration = Duration::from_secs(60);

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    #[serde(default = "default_cli")]
    cli: PathBuf,
    #[serde(default)]
    profile: Option<String>,
    app_id: String,
    owner_open_id: String,
    chat_id: String,
    #[serde(default)]
    event_mode: EventMode,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EventMode {
    #[default]
    LongConnection,
    Poll,
}

fn default_cli() -> PathBuf {
    "lark-cli".into()
}

fn is_id(id: &str, prefix: &str) -> bool {
    id.len() > prefix.len() && id.starts_with(prefix) && protocol::valid_id(id)
}

pub(super) fn connect(
    config: Config,
    events: &mut event_hub::Hub,
) -> Result<(Box<dyn Provider>, Arc<event_hub::Inbox>)> {
    ensure!(
        is_id(&config.app_id, "cli_")
            && is_id(&config.owner_open_id, "ou_")
            && is_id(&config.chat_id, "oc_"),
        "Feishu requires the bot app, owner open ID and P2P chat ID"
    );
    let inbox = Arc::new(event_hub::Inbox::default());
    if matches!(config.event_mode, EventMode::LongConnection) {
        events.main(
            &config.cli,
            config.profile.as_deref(),
            &config.app_id,
            &config.chat_id,
            &config.owner_open_id,
            inbox.clone(),
        );
    }
    Ok((
        Box::new(Feishu {
            config,
            verified: false,
            generation: None,
        }),
        inbox,
    ))
}

#[derive(Clone)]
struct Feishu {
    config: Config,
    verified: bool,
    generation: Option<u64>,
}

impl Feishu {
    fn entry_reader(&self) -> crate::feishu::Reader {
        crate::feishu::Reader::for_entry(
            self.config.cli.clone(),
            self.config.profile.clone(),
            self.config.owner_open_id.clone(),
        )
    }

    fn run(&self, args: &[&str], dir: Option<&Path>, input: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut cmd =
            provider_process::command(&self.config.cli, INTAKE_CALL_LIMIT, Duration::from_secs(1))?;
        cmd.args(args);
        if let Some(profile) = &self.config.profile {
            cmd.args(["--profile", profile]);
        }
        if let Some(dir) = dir {
            cmd.current_dir(dir);
        }
        if input.is_some() {
            cmd.stdin(Stdio::piped());
        }
        provider_process::start(cmd)?
            .output(input)
            .context("Feishu CLI failed")
    }

    fn json(&self, args: &[&str], input: Option<&[u8]>) -> Result<Value> {
        let output = self.run(args, None, input)?;
        let envelope: Value = serde_json::from_slice(&output)?;
        ensure!(
            envelope["identity"] == "bot" && envelope["ok"] == true,
            "Feishu bot request declined"
        );
        Ok(envelope["data"].clone())
    }

    fn verify(&mut self) -> Result<()> {
        if !self.verified {
            let output = self.run(&["whoami", "--as", "bot"], None, None)?;
            let identity: Value = serde_json::from_slice(&output)?;
            ensure!(
                identity["brand"] == "feishu"
                    && identity["identity"] == "bot"
                    && identity["available"] == true
                    && identity["appId"] == self.config.app_id,
                "Feishu bot profile does not match the binding"
            );
            let chat = self.json(
                &[
                    "api",
                    "GET",
                    &format!("/open-apis/im/v1/chats/{}", self.config.chat_id),
                    "--as",
                    "bot",
                ],
                None,
            )?;
            ensure!(
                chat["chat_mode"] == "p2p",
                "Feishu main Chat requires a P2P conversation"
            );
            self.verified = true;
        }
        Ok(())
    }

    fn from_bound_owner(&self, raw: &Value) -> bool {
        // The message list endpoint may omit chat_id; its container is already pinned.
        raw["deleted"] != true
            && merge_forward::upper_id(raw).is_none()
            && raw["sender"]["sender_type"] == "user"
            && raw["sender"]["id_type"] == "open_id"
            && raw["sender"]["id"] == self.config.owner_open_id
            && raw["chat_id"]
                .as_str()
                .is_none_or(|chat| chat == self.config.chat_id)
    }

    fn detail_input(&self, id: &str, expect_forward: bool) -> Result<IncomingKind> {
        let data = self.json(
            &["api", "GET", &format!("{HISTORY}/{id}"), "--as", "bot"],
            None,
        )?;
        self.read_detail(&data, id, expect_forward)
    }

    fn read_detail(&self, data: &Value, id: &str, expect_forward: bool) -> Result<IncomingKind> {
        let items = data["items"].as_array();
        let raw = match items {
            Some(items) => items.iter().find(|row| row["message_id"] == id),
            None => (data["message_id"] == id).then_some(data),
        }
        .context("missing Feishu message detail")?;
        ensure!(
            !expect_forward || raw["msg_type"] == "merge_forward",
            "missing Feishu merge-forward detail"
        );
        if raw["msg_type"] == "merge_forward" {
            if !self.from_bound_owner(raw) {
                return Ok(IncomingKind::Ignore);
            }
            return Ok(IncomingKind::FeishuForward(ForwardRecord::new(
                id,
                items.map_or(&[], Vec::as_slice),
                Self::parent(raw),
            )));
        }
        self.user_input(raw, id)
    }

    fn parent(raw: &Value) -> Option<String> {
        raw["parent_id"]
            .as_str()
            .filter(|id| is_id(id, "om_"))
            .map(str::to_owned)
    }

    fn forward_input(
        text: String,
        reply_to: Option<String>,
        files: Vec<super::IncomingFile>,
    ) -> IncomingKind {
        IncomingKind::Message {
            text,
            reply_to,
            individual_reaction: true,
            files,
            feishu_forward: true,
        }
    }

    fn history_input(&self, raw: &Value, id: &str) -> Result<IncomingKind> {
        if raw["msg_type"] != "merge_forward" {
            return self.user_input(raw, id);
        }
        if !self.from_bound_owner(raw) {
            return Ok(IncomingKind::Ignore);
        }
        // History already identifies a verified outer message. A failed detail
        // read must not prevent committing this page or accepting later inputs.
        Ok(self.detail_input(id, true).unwrap_or_else(|_| {
            Self::forward_input(
                merge_forward::unavailable_record(),
                Self::parent(raw),
                Vec::new(),
            )
        }))
    }

    fn user_input(&self, raw: &Value, id: &str) -> Result<IncomingKind> {
        if !self.from_bound_owner(raw) {
            return Ok(IncomingKind::Ignore);
        }
        let parent = Self::parent(raw);
        let ty = raw["msg_type"].as_str().unwrap_or_default();
        let text = visible_message_text(raw).unwrap_or_default();
        if ty == "text" {
            return Ok(Self::text_input(text, parent));
        }
        match ty {
            "post" | "image" | "file" => {
                let files = match self.incoming_files(raw, id) {
                    Ok(files) => files,
                    Err(err) if err.is::<super::DeliveryUnsupported>() => {
                        return Ok(IncomingKind::Unsupported {
                            reason: err.to_string(),
                            quote_original: false,
                        });
                    }
                    Err(err) => return Err(err),
                };
                if !text.trim().is_empty() || !files.is_empty() {
                    return Ok(IncomingKind::Message {
                        text,
                        reply_to: parent,
                        individual_reaction: true,
                        files,
                        feishu_forward: false,
                    });
                }
            }
            _ => (),
        }
        Ok(Self::unsupported())
    }

    fn unsupported() -> IncomingKind {
        IncomingKind::Unsupported {
            reason: "飞书主会话支持文字、图片、文件和群聊合并转发。".into(),
            quote_original: false,
        }
    }

    fn text_input(text: String, parent: Option<String>) -> IncomingKind {
        if let Some(prompt) = crate::store::feishu_realtime::new_prompt(&text) {
            return IncomingKind::NewIssueGroup {
                prompt: prompt.into(),
            };
        }
        if text.split_whitespace().next() == Some("/approve") {
            let mut args = text.split_whitespace().skip(1);
            let version = args
                .next()
                .and_then(|s| s.strip_prefix('v'))
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|n| *n > 0);
            if let (Some(provider_message_id), Some(version), None) = (parent, version, args.next())
            {
                return IncomingKind::Approve {
                    provider_message_id,
                    version,
                };
            }
            return IncomingKind::Unsupported {
                reason: "请引用待批准消息，按显示的版本回复 /approve vN。".into(),
                quote_original: false,
            };
        }
        if text.trim().is_empty() {
            return Self::unsupported();
        }
        IncomingKind::Message {
            text,
            reply_to: parent,
            individual_reaction: true,
            files: Vec::new(),
            feishu_forward: false,
        }
    }

    fn scan(
        &self,
        cursor: &str,
        now_ms: i64,
        received: &dyn Fn(&str) -> Result<bool>,
    ) -> Result<Vec<Incoming>> {
        let mut window = Window::from_cursor(cursor, now_ms)?;
        if window.end <= window.start {
            return Ok(Vec::new());
        }
        let mut params = json!({"container_id_type":"chat","container_id":self.config.chat_id,
            "sort_type":"ByCreateTimeAsc","start_time":(window.start/1000).to_string(),
            "end_time":(window.end/1000).to_string(),"page_size":25});
        if let Some(token) = &window.page_token {
            params["page_token"] = json!(token);
        }
        let page = self.json(
            &[
                "api",
                "GET",
                HISTORY,
                "--as",
                "bot",
                "--params",
                &params.to_string(),
            ],
            None,
        )?;
        let (items, next_page) =
            page_rows(&page, window.page_token.as_deref().unwrap_or_default())?;
        let mut incoming = Vec::new();
        for raw in items {
            if merge_forward::upper_id(raw).is_some() {
                continue;
            }
            let created = raw["create_time"]
                .as_str()
                .and_then(|v| v.parse::<i64>().ok())
                .context("Feishu message missing timestamp")?;
            if created < window.start || created >= window.end {
                continue;
            }
            let id = raw["message_id"]
                .as_str()
                .filter(|id| is_id(id, "om_"))
                .context("Feishu message missing ID")?;
            if received(id)? {
                continue;
            }
            let kind = self.history_input(raw, id)?;
            if !matches!(kind, IncomingKind::Ignore) {
                incoming.push(Incoming {
                    event_id: id.into(),
                    message_id: id.into(),
                    cursor: cursor.into(),
                    kind,
                });
            }
        }
        let next = if let Some(token) = next_page {
            window.page_token = Some(token.to_owned());
            serde_json::to_string(&window)?
        } else {
            window.end.to_string()
        };
        incoming.push(checkpoint(next));
        Ok(incoming)
    }

    fn dispatch(&self, out: &Outgoing, ty: &str, content: Value) -> Result<String> {
        let mut body =
            json!({"msg_type":ty,"content":content.to_string(),"uuid":request_key(&out.key)?});
        let result = if let Some(target) = &out.reply_to {
            ensure!(is_id(target, "om_"), "invalid mapped Feishu target");
            self.json(
                &[
                    "api",
                    "POST",
                    &format!("{HISTORY}/{target}/reply"),
                    "--as",
                    "bot",
                    "--data",
                    "-",
                ],
                Some(&serde_json::to_vec(&body)?),
            )
        } else {
            // Address the exact human. A stale hand-entered conversation ID cannot
            // redirect this user's Web/Telegram messages to another Feishu chat.
            body["receive_id"] = json!(self.config.owner_open_id);
            self.json(
                &[
                    "api",
                    "POST",
                    HISTORY,
                    "--as",
                    "bot",
                    "--params",
                    r#"{"receive_id_type":"open_id"}"#,
                    "--data",
                    "-",
                ],
                Some(&serde_json::to_vec(&body)?),
            )
        }?;
        ensure!(
            result["chat_id"]
                .as_str()
                .is_none_or(|chat| chat == self.config.chat_id),
            "delivery receipt belongs to a different Feishu conversation"
        );
        Ok(result["message_id"]
            .as_str()
            .filter(|id| is_id(id, "om_"))
            .context("missing Feishu message receipt")?
            .to_owned())
    }
}

// Preserve the exact start and end when paging. Local time precision is ms;
// Feishu's window parameters are seconds. The next window owns the boundary.
#[derive(Serialize, Deserialize)]
struct Window {
    start: i64,
    end: i64,
    page_token: Option<String>,
}
impl Window {
    fn from_cursor(cursor: &str, now_ms: i64) -> Result<Self> {
        if let Ok(start) = cursor.parse::<i64>() {
            ensure!(start >= 0, "invalid Feishu cursor");
            // Wait for completed seconds to become visible in chat history.
            return Ok(Self {
                start,
                end: (now_ms / 1000 - 2) * 1000,
                page_token: None,
            });
        }
        let win: Self = serde_json::from_str(cursor).context("invalid Feishu pagination state")?;
        ensure!(
            win.start >= 0 && win.end > win.start && win.page_token.is_some(),
            "invalid Feishu pagination window"
        );
        Ok(win)
    }
}
fn checkpoint(cursor: String) -> Incoming {
    Incoming {
        event_id: "history-cursor".into(),
        message_id: String::new(),
        cursor,
        kind: IncomingKind::Ignore,
    }
}

impl Provider for Feishu {
    fn send_group_entry(
        &mut self,
        notice: &crate::store::feishu_realtime::EntryNotice,
    ) -> Result<String> {
        self.verify()
            .map_err(|_| crate::feishu::EntryNotDispatched)?;
        let can_click =
            crate::feishu::entry_callback_matches(&self.config.app_id, &self.config.owner_open_id);
        self.entry_reader().group_entry_card(notice, can_click)
    }

    fn find_group_entry(
        &mut self,
        notice: &crate::store::feishu_realtime::EntryNotice,
    ) -> Result<super::EntryLookup> {
        self.verify()?;
        self.entry_reader()
            .find_group_entry(notice, Some(&self.config.chat_id))
    }

    fn reaction_client(&self) -> Box<dyn Provider> {
        Box::new(self.clone())
    }

    fn set_processing(
        &mut self,
        target: &str,
        add: bool,
        still_wants_add: &dyn Fn() -> Result<bool>,
    ) -> Result<()> {
        self.verify()?;
        ensure!(is_id(target, "om_"), "invalid Feishu reaction target");
        let path = format!("{HISTORY}/{target}/reactions");
        // Read back the authenticated app's own reaction, including when a
        // previous POST or DELETE succeeded but its response was lost.
        let mut token = "";
        let mut page;
        loop {
            let mut params = json!({"reaction_type":"OnIt","page_size":50});
            if !token.is_empty() {
                params["page_token"] = json!(token);
            }
            page = self.json(
                &[
                    "api",
                    "GET",
                    &path,
                    "--as",
                    "bot",
                    "--params",
                    &params.to_string(),
                ],
                None,
            )?;
            let (rows, next) = page_rows(&page, params["page_token"].as_str().unwrap_or_default())?;
            if let Some(own) = rows.iter().find(|r| {
                r["operator"]["operator_type"] == "app"
                    && r["operator"]["operator_id"] == self.config.app_id
                    && r["reaction_type"]["emoji_type"] == "OnIt"
            }) {
                if !add {
                    let id = own["reaction_id"]
                        .as_str()
                        .filter(|id| protocol::valid_id(id))
                        .context("invalid Feishu reaction receipt")?;
                    self.json(
                        &["api", "DELETE", &format!("{path}/{id}"), "--as", "bot"],
                        None,
                    )?;
                }
                return Ok(());
            }
            let Some(next) = next else { break };
            token = next;
        }
        // Pagination may have outlasted the turn or the delivery of its reply.
        if add && still_wants_add()? {
            self.json(
                &["api", "POST", &path, "--as", "bot", "--data", "-"],
                Some(br#"{"reaction_type":{"emoji_type":"OnIt"}}"#),
            )?;
        }
        Ok(())
    }

    fn replay_window_seconds(&self) -> Option<i64> {
        Some(3500)
    }
    fn binding_id(&self) -> String {
        format!(
            "{}:{}:{}",
            self.config.app_id, self.config.chat_id, self.config.owner_open_id
        )
    }
    fn receive(
        &mut self,
        cursor: Option<&str>,
        received: &dyn Fn(&str) -> Result<bool>,
    ) -> Result<Vec<Incoming>> {
        self.verify()?;
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
        match cursor {
            Some(cur) => self.scan(cur, now_ms, received),
            None => Ok(vec![checkpoint(now_ms.to_string())]),
        }
    }
    fn invalidate_intake_identity(&mut self) {
        self.verified = false;
        self.generation = None;
    }

    fn resolve_incoming(
        &mut self,
        event: &mut Incoming,
        _store: &crate::Store,
        _binding: &str,
    ) -> Result<()> {
        if let IncomingKind::FeishuForward(record) = &mut event.kind {
            let owner = record
                .has_image_lookups()
                .then(|| {
                    self.entry_reader()
                        .main_owner(&self.config.app_id, INTAKE_CALL_LIMIT)
                })
                .flatten();
            let (text, files) = record.render(owner.as_ref());
            event.kind = Self::forward_input(text, record.reply_to.take(), files);
        }
        Ok(())
    }

    fn receive_live(&mut self, live: &event_hub::LiveMessage, id: &str) -> Result<Incoming> {
        if self.generation != Some(live.generation.serial) {
            self.verified = false;
            self.config.cli = live.generation.program().into();
            self.verify()?;
            self.generation = Some(live.generation.serial);
        }
        let event = &live.event;
        let plain = event["message_type"] == "text"
            && event["mentions"].as_array().is_none_or(Vec::is_empty)
            && !event["content"]
                .as_str()
                .unwrap_or_default()
                .contains("@_user_");
        let kind = if plain {
            let text = event["content"]
                .as_str()
                .context("Feishu event missing text")?;
            let parent = event["reply_to"]
                .as_str()
                .filter(|id| is_id(id, "om_"))
                .map(str::to_owned);
            Self::text_input(text.into(), parent)
        } else {
            self.detail_input(id, event["message_type"] == "merge_forward")?
        };
        Ok(Incoming {
            event_id: id.into(),
            message_id: id.into(),
            cursor: String::new(),
            kind,
        })
    }

    fn send(&mut self, out: &Outgoing) -> Result<Vec<String>> {
        self.verify()?;
        let (ty, content) = match &out.part {
            Part::Edit {
                target,
                text,
                approval_version,
                ..
            } => {
                ensure!(is_id(target, "om_"), "invalid mapped Feishu edit target");
                let (ty, content) =
                    super::markdown::feishu_body(&approval_text(text, *approval_version));
                let body = json!({"msg_type":ty,"content":content.to_string()});
                let output = self.run(
                    &[
                        provider_process::EDIT_ERROR_CODE,
                        "api",
                        "PUT",
                        &format!("{HISTORY}/{target}"),
                        "--as",
                        "bot",
                        "--data",
                        "-",
                    ],
                    None,
                    Some(&serde_json::to_vec(&body)?),
                )?;
                let response: Value = serde_json::from_slice(&output)?;
                ensure!(response["identity"] == "bot", "unexpected Feishu identity");
                if response["ok"] == false
                    && matches!(response["error"]["code"].as_i64(), Some(230072 | 230075))
                {
                    return Err(super::EditUnavailable.into());
                }
                ensure!(
                    response["ok"] == true
                        && response["data"]["message_id"]
                            .as_str()
                            .is_none_or(|id| id == target),
                    "missing Feishu edit receipt"
                );
                return Ok(vec![target.clone()]);
            }
            Part::Text {
                text,
                approval_version,
                ..
            } => super::markdown::feishu_body(&approval_text(text, *approval_version)),
            Part::File { name, path } => self.upload_file(name, path)?,
            Part::Album(_) => anyhow::bail!("photo albums are only supported by Telegram"),
        };
        self.dispatch(out, ty, content)
            .map(|id| vec![id])
            .map_err(|error| error.context(super::DeliveryUncertain))
    }
}

fn approval_text(text: &str, version: Option<u32>) -> String {
    match version {
        Some(n) => format!("{text}\n\n请引用本条消息回复 /approve v{n}。"),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Feishu {
        Feishu {
            config: Config {
                cli: "unused".into(),
                profile: None,
                app_id: "cli_app".into(),
                owner_open_id: "ou_owner".into(),
                chat_id: "oc_main".into(),
                event_mode: EventMode::default(),
            },
            verified: true,
            generation: None,
        }
    }
    fn row(text: &str) -> Value {
        json!({"chat_id":"oc_main","message_id":"om_1","msg_type":"text","body":{"content":json!({"text":text}).to_string()},"sender":{"id_type":"open_id","sender_type":"user","id":"ou_owner"}})
    }

    fn bundle() -> Value {
        serde_json::from_str(include_str!(
            "../../../../tests/fixtures/feishu_main_merge_forward.json"
        ))
        .unwrap()
    }

    #[test]
    fn forward_detail_keeps_provider_order_and_never_routes_child_commands() {
        let cli = fixture();
        let data = bundle();
        let IncomingKind::FeishuForward(record) =
            cli.read_detail(&data, "om_fixture_forward", true).unwrap()
        else {
            panic!("expected a quoted record");
        };
        let (text, files) = record.render(None);
        assert!(files.is_empty());
        assert!(text.starts_with("转发的群聊记录"));
        assert!(text.contains(
            "> 1. 记录作者甲\n> （图片无法读取）\n\n> 2. 记录作者乙\n> @收件人 见 https://example.invalid/notes\n> /approve v2"
        ));
        assert!(text.contains("> 3. ou_owner\n> （图片无法读取）\n\n> 4. 未知作者"));
        assert!(text.ends_with("转发中有 3 张图片，当前无法读取，请单独发送原图。"));
        assert!(cli.read_detail(&data, "om_missing", true).is_err());
    }

    #[test]
    fn forward_children_are_partial_evidence_and_only_the_outer_sender_is_checked() {
        let cli = fixture();
        let mut data = bundle();
        let items = data["items"].as_array_mut().unwrap();
        let post = json!({"zh_cn":{"title":"记录标题","content":[[
            {"tag":"at","user_id":"ou_owner","user_name":"收件人"},
            {"tag":"a","href":"https://example.invalid/runbook","text":"说明"},
            {"tag":"img"}
        ]]}});
        items.extend([
            json!({"message_id":"om_fixture_post","upper_message_id":"om_fixture_forward","msg_type":"post","body":{"content":post.to_string()}}),
            json!({"message_id":"om_fixture_voice","upper_message_id":"om_fixture_forward","msg_type":"audio"}),
            json!({"message_id":"om_fixture_broken","upper_message_id":"om_fixture_forward","msg_type":"text","body":{"content":"{"}}),
            json!({"message_id":"om_fixture_foreign","upper_message_id":"om_fixture_other","msg_type":"image"}),
        ]);
        let IncomingKind::FeishuForward(record) =
            cli.read_detail(&data, "om_fixture_forward", true).unwrap()
        else {
            panic!("expected readable children despite unreadable siblings");
        };
        let (text, files) = record.render(None);
        assert!(files.is_empty());
        assert!(text.contains("@收件人说明 (https://example.invalid/runbook)"));
        assert!(text.contains("暂不支持读取此类子消息：audio"));
        assert!(text.contains("文字内容无法读取"));
        assert!(text.ends_with("转发中有 4 张图片，当前无法读取，请单独发送原图。"));
        data["items"][1]["sender"]["id"] = json!("ou_fixture_not_owner");
        assert!(matches!(
            cli.read_detail(&data, "om_fixture_forward", true).unwrap(),
            IncomingKind::Ignore
        ));
        assert!(matches!(
            cli.history_input(&data["items"][1], "om_fixture_forward")
                .unwrap(),
            IncomingKind::Ignore
        ));
        assert!(matches!(
            cli.user_input(&data["items"][3], "om_fixture_image_b")
                .unwrap(),
            IncomingKind::Ignore
        ));
    }

    #[test]
    fn only_exact_owner_direct_replies_can_approve_the_original_version() {
        let cli = fixture();
        let mut msg = row("/approve v2");
        msg["parent_id"] = json!("om_version");
        assert!(
            matches!(cli.user_input(&msg,"om_1").unwrap(),IncomingKind::Approve{provider_message_id,version:2} if provider_message_id=="om_version")
        );
        msg["sender"]["sender_type"] = json!("app");
        assert!(matches!(
            cli.user_input(&msg, "om_1").unwrap(),
            IncomingKind::Ignore
        ));
        msg["sender"]["sender_type"] = json!("user");
        msg["chat_id"] = json!("oc_other");
        assert!(matches!(
            cli.user_input(&msg, "om_1").unwrap(),
            IncomingKind::Ignore
        ));
        msg["chat_id"] = json!("oc_main");
        msg["sender"]["id"] = json!("ou_other");
        assert!(matches!(
            cli.user_input(&msg, "om_1").unwrap(),
            IncomingKind::Ignore
        ));
        assert!(matches!(
            cli.user_input(&row("同意做"), "om_1").unwrap(),
            IncomingKind::Message { .. }
        ));
    }

    #[test]
    fn window_preserves_subsecond_activation_and_the_page_endpoint() {
        let win = Window::from_cursor("12345", 92001).unwrap();
        assert_eq!((win.start, win.end), (12345, 90000));
        let saved = serde_json::to_string(&Window {
            page_token: Some("page2".into()),
            ..win
        })
        .unwrap();
        let resumed = Window::from_cursor(&saved, 994444).unwrap();
        assert_eq!((resumed.start, resumed.end), (12345, 90000));
        assert_eq!(resumed.page_token.as_deref(), Some("page2"));
    }
}
