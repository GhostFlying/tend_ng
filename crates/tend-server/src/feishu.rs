mod agent;
pub(crate) use agent::{ASSESSMENT_PROMPT, assessment_input_digest};
pub(crate) mod api;
mod board_scan;
mod context;
pub(crate) mod evidence;
mod issue_group_provider;
pub(crate) use issue_group_provider::{EntryNotDispatched, page_rows, request_key};
mod board_reads;
pub(crate) mod event_hub;
pub(crate) mod group_intake;
pub(crate) use issue_groups::wake as wake_issue_groups;
pub(crate) use issue_groups::wake_history as wake_issue_group_history;

static ENTRY_CALLBACK_PROFILE: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();

pub(crate) fn entry_callback_matches(app: &str, owner: &str) -> bool {
    ENTRY_CALLBACK_PROFILE
        .get()
        .is_some_and(|(a, o)| a == app && o == owner)
}
pub(crate) mod handoff_history;
mod issue_groups;
pub(crate) mod locator;
pub(crate) mod provider_process;
pub(crate) mod source_reads;

use crate::http::Request;
use crate::store::{Store, feishu::FeishuMessage};
use anyhow::{Context, Result, ensure};
use protocol::{FeishuEvidence, FeishuMentionBinding, FeishuPerson, FeishuSource};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const DAY: i64 = 86_400;
const OVERLAP: i64 = 15 * 60;
const SCAN_INTERVAL: Duration = Duration::from_secs(180);

pub(crate) type RuleGate = Arc<Mutex<()>>;

fn lock_rules(gate: &RuleGate) -> Result<MutexGuard<'_, ()>> {
    gate.lock()
        .map_err(|_| anyhow::anyhow!("Feishu rule gate is unavailable"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    owner_open_id: String,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default = "default_cli")]
    cli: PathBuf,
    #[serde(default)]
    agent: Option<agent::Config>,
}

fn default_cli() -> PathBuf {
    "lark-cli".into()
}

pub fn load(path: Option<&Path>, router_home: &Path) -> Result<Option<Config>> {
    path.map(|path| -> Result<Config> {
        let path = path
            .canonicalize()
            .context("resolve Feishu suggestions config")?;
        let root = path.parent().context("invalid Feishu config path")?;
        let mut config: Config = serde_json::from_reader(File::open(&path)?)
            .context("parse Feishu suggestions config")?;
        ensure!(
            provider_id(&config.owner_open_id, "ou_"),
            "Feishu config must pin the user's open ID"
        );
        if config.cli.components().count() > 1 {
            config.cli = root.join(&config.cli).canonicalize()?;
        }
        if let Some(agent) = &mut config.agent {
            agent.resolve(root, router_home)?;
        }
        Ok(config)
    })
    .transpose()
}

impl Config {
    pub fn owner(&self) -> &str {
        &self.owner_open_id
    }

    pub fn private_paths(&self) -> Option<[PathBuf; 2]> {
        self.agent.as_ref().map(agent::Config::private_paths)
    }
}

pub fn serve(
    mut config: Option<Config>,
    gate: RuleGate,
    groups_config: Option<&Path>,
    db: &Path,
    web_origin: Option<&str>,
    events: &mut event_hub::Hub,
) -> Result<(
    SyncSender<(Request, api::Endpoint)>,
    source_reads::SourceAccess,
)> {
    spawn_retention(db)?;
    let (group_reader, group_app, cq_cli, gateway) = if let Some(path) = groups_config {
        let (reader, app, cli, gateway) = issue_groups::load(path)?;
        (Some(reader), Some(app), Some(cli), Some(gateway))
    } else {
        (config.as_ref().map(|c| c.reader(&gate)), None, None, None)
    };
    ensure!(
        groups_config.is_none() || web_origin.is_some(),
        "Feishu Issue groups config requires --web-origin for navigation links"
    );
    if let Some(gateway) = &gateway
        && let (Some(app), Some(reader)) = (&group_app, &group_reader)
    {
        if gateway.webhook() || gateway.long_connection() {
            let _ = ENTRY_CALLBACK_PROFILE.set((app.clone(), reader.owner_open_id.clone()));
        }
        if gateway.long_connection() {
            events.groups(reader, app, gateway.clone(), db)?;
        }
    }
    let realtime_intake = gateway
        .as_ref()
        .is_some_and(|gateway| gateway.long_connection() || gateway.webhook());
    let source_access = source_reads::SourceAccess {
        user: config
            .as_ref()
            .map(|config| config.reader(&gate))
            .or_else(|| group_reader.clone()),
        gateway,
    };
    issue_groups::spawn(
        db,
        group_reader,
        group_app,
        cq_cli,
        web_origin,
        realtime_intake,
    )?;
    let (owner, assessor) = if let Some(config) = &mut config {
        if let Some(assessment) = config.agent.take() {
            let name = assessment.id.clone();
            agent::spawn(db, config.reader(&gate), assessment)?;
            (Some(config.owner_open_id.clone()), Some(name))
        } else {
            (Some(config.owner_open_id.clone()), None)
        }
    } else {
        (None, None)
    };
    let scan = config
        .map(|config| spawn_scanner(db, config.reader(&gate)))
        .transpose()?;
    Ok((api::serve(db, owner, assessor, scan, gate)?, source_access))
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn spawn_retention(db: &Path) -> Result<()> {
    let mut store = Store::open(db)?;
    store.prune_feishu(now())?;
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(30));
            if store.prune_feishu(now()).is_err() {
                eprintln!("Feishu retention could not prune expired material");
            }
        }
    });
    Ok(())
}

fn spawn_scanner(db: &Path, reader: Reader) -> Result<SyncSender<()>> {
    let mut store = Store::open(db)?;
    let (tx, rx) = mpsc::sync_channel(1);
    store.init_peer_dm_scan(&reader.owner_open_id, now())?;
    store.interrupt_feishu_scan(&reader.owner_open_id)?;
    thread::spawn(move || {
        let mut requested = false;
        loop {
            if let Err(error) = board_scan::scan(&mut store, &reader, now(), requested) {
                let _ = store.feishu_scan_phase(
                    &reader.owner_open_id,
                    "failed",
                    Some(error.category()),
                );
            }
            requested = match rx.recv_timeout(SCAN_INTERVAL) {
                Ok(()) => true,
                Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => return,
            };
        }
    });
    Ok(tx)
}

#[derive(Clone, Copy, Debug)]
enum ScanError {
    Identity,
    Provider,
    Permission,
    Coverage,
    Storage,
    NotCurrent,
}

impl ScanError {
    fn category(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Permission => "permission_denied",
            Self::Provider | Self::NotCurrent => "provider_unavailable",
            Self::Coverage => "incomplete_search",
            Self::Storage => "storage",
        }
    }
}

type ScanResult<T> = std::result::Result<T, ScanError>;

pub(crate) fn provider_id(value: &str, prefix: &str) -> bool {
    value.starts_with(prefix) && value.len() > prefix.len() && protocol::valid_id(value)
}

#[derive(Clone)]
pub(crate) struct Reader {
    deadline: Option<Instant>,
    owner_open_id: String,
    cli: PathBuf,
    profile: Option<String>,
    gate: RuleGate,
}

impl Config {
    pub(crate) fn reader(&self, gate: &RuleGate) -> Reader {
        Reader {
            deadline: None,
            owner_open_id: self.owner_open_id.clone(),
            cli: self.cli.clone(),
            profile: self.profile.clone(),
            gate: gate.clone(),
        }
    }
}

impl Reader {
    pub(crate) fn for_entry(cli: PathBuf, profile: Option<String>, owner_open_id: String) -> Self {
        Self {
            cli,
            profile,
            owner_open_id,
            deadline: None,
            gate: Default::default(),
        }
    }

    fn bounded(&self, timeout: Duration) -> Self {
        let deadline = Instant::now() + timeout;
        Self {
            deadline: Some(self.deadline.map_or(deadline, |d| d.min(deadline))),
            ..self.clone()
        }
    }

    fn access(&self) -> Access<'_> {
        Access {
            reader: self,
            board: None,
            scan_chats: None,
            metadata_only: false,
        }
    }

    // In the main DM, the app ID is already pinned. Open IDs from a
    // different app (including a separate suggestion profile) cannot prove
    // that the logged-in user is the one bound to this conversation.
    pub(crate) fn main_owner(&self, app: &str, timeout: Duration) -> Option<Self> {
        let reader = self.bounded(timeout);
        let identity = reader.access().read(&["whoami", "--as", "user"]).ok()?;
        (identity["brand"] == "feishu"
            && identity["identity"] == "user"
            && identity["available"] == true
            && identity["appId"] == app
            && identity["onBehalfOf"]["openId"] == reader.owner_open_id)
            .then_some(reader)
    }

    pub(crate) fn exact_messages(&self, ids: &[&str]) -> Option<Value> {
        self.access().mget(ids, CardContent::Visible).ok()
    }

    pub(crate) fn download_message_image(
        &self,
        id: &str,
        key: &str,
        directory: &Path,
        output: &str,
    ) -> bool {
        self.access()
            .output(
                &[
                    "api",
                    "GET",
                    &format!("/open-apis/im/v1/messages/{id}/resources/{key}"),
                    "--as",
                    "user",
                    "--params",
                    r#"{"type":"image"}"#,
                    "--output",
                    output,
                ],
                None,
                Some(directory),
            )
            .is_ok()
    }
}

enum CardContent {
    Visible,
    Raw,
}

struct Access<'a> {
    reader: &'a Reader,
    metadata_only: bool,
    scan_chats: Option<(&'a Store, &'a [&'a str])>,
    board: Option<(&'a Store, &'a crate::store::feishu_board::BoardRun)>,
}

impl Access<'_> {
    fn owner(&self) -> &str {
        &self.reader.owner_open_id
    }

    fn current(&self) -> ScanResult<()> {
        if let Some((store, chats)) = self.scan_chats {
            for chat in chats {
                let rule = store
                    .feishu_chat_rule(self.owner(), chat)
                    .map_err(|_| ScanError::Storage)?;
                if rule.explicitly_blocked || (!self.metadata_only && rule.blocked) {
                    return Err(ScanError::NotCurrent);
                }
            }
        }
        if let Some((store, run)) = self.board
            && !store.board_current(run).map_err(|_| ScanError::Storage)?
        {
            return Err(ScanError::NotCurrent);
        }
        Ok(())
    }

    fn read(&self, args: &[&str]) -> ScanResult<Value> {
        self.read_with_input(args, None)
    }

    fn read_with_input(&self, args: &[&str], input: Option<&[u8]>) -> ScanResult<Value> {
        let output = self.output(args, input, None)?;
        serde_json::from_slice(&output).map_err(|_| ScanError::Coverage)
    }

    fn output(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        dir: Option<&Path>,
    ) -> ScanResult<Vec<u8>> {
        let max_call = Duration::from_secs(25);
        let (limit, grace) = if let Some(deadline) = self.reader.deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining <= Duration::from_millis(300) {
                return Err(ScanError::Provider);
            }
            let grace = Duration::from_millis(250);
            ((remaining - grace).min(max_call), grace)
        } else {
            (max_call, Duration::from_secs(3))
        };
        let mut command = provider_process::command(&self.reader.cli, limit, grace)
            .map_err(|_| ScanError::Provider)?;
        command.args(args);
        if input.is_some() {
            command.stdin(Stdio::piped());
        }
        if let Some(profile) = &self.reader.profile {
            command.args(["--profile", profile]);
        }
        if let Some(dir) = dir {
            command.current_dir(dir);
        }
        let child = if self.board.is_some() || self.scan_chats.is_some() {
            // Keep the gate until the supervisor confirms the real CLI exec.
            // The provider output and process cleanup never hold this gate.
            let _guard = lock_rules(&self.reader.gate).map_err(|_| ScanError::Storage)?;
            self.current()?;
            provider_process::start(command)
        } else {
            provider_process::start(command)
        }
        .map_err(|_| ScanError::Provider)?;
        let output = child.output(input).map_err(|_| ScanError::Provider)?;
        self.current()?;
        Ok(output)
    }

    fn verify_identity(&self) -> ScanResult<FeishuPerson> {
        let identity = self.read(&["whoami"]).map_err(|err| match err {
            ScanError::NotCurrent | ScanError::Storage => err,
            _ => ScanError::Identity,
        })?;
        if identity["brand"] != "feishu"
            || identity["identity"] != "user"
            || identity["available"] != true
            || identity["onBehalfOf"]["openId"] != self.owner()
        {
            return Err(ScanError::Identity);
        }
        let person = &identity["onBehalfOf"];
        Ok(FeishuPerson {
            id: self.owner().to_owned(),
            name: person["userName"]
                .as_str()
                .or_else(|| person["name"].as_str())
                .or_else(|| person["displayName"].as_str())
                .unwrap_or_default()
                .chars()
                .take(100)
                .collect(),
        })
    }

    // Native reads retain parent_id alongside thread_id. Suggestion reads
    // use the default visible card representation on both mget and list.
    fn message_api(&self, path: &str, params: Value) -> ScanResult<Value> {
        self.messages(&[
            provider_process::USER_ERROR_CODE,
            "api",
            "GET",
            path,
            "--as",
            "user",
            "--params",
            &params.to_string(),
        ])
    }

    fn mget(&self, ids: &[&str], cards: CardContent) -> ScanResult<Value> {
        let mut params = json!({"message_ids": ids, "with_sender_name": true});
        if matches!(cards, CardContent::Raw) {
            params["card_msg_content_type"] = json!("raw_card_content");
        }
        self.message_api("/open-apis/im/v1/messages/mget", params)
    }

    fn messages(&self, args: &[&str]) -> ScanResult<Value> {
        let response = self.read(args)?;
        if response["ok"] == false
            && response["identity"] == "user"
            && matches!(
                response["error"]["code"].as_i64(),
                Some(99991672 | 99991679)
            )
        {
            return Err(ScanError::Permission);
        }
        if response["ok"] != true || response["identity"] != "user" {
            return Err(ScanError::Provider);
        }
        Ok(response["data"].clone())
    }
}

fn rows(page: &Value) -> ScanResult<&[Value]> {
    page["items"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(ScanError::Coverage)
}

fn people(raw: &Value) -> Vec<FeishuPerson> {
    let mut people: Vec<_> = raw["mentions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|mark| {
            let id = mention_open_id(mark)?;
            Some(FeishuPerson {
                id: id.into(),
                name: mark["name"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(100)
                    .collect(),
            })
        })
        .collect();
    people.sort_by(|a, b| a.id.cmp(&b.id));
    people.dedup_by(|a, b| a.id == b.id);
    people
}

fn mention_open_id(mark: &Value) -> Option<&str> {
    mark["id"]
        .as_str()
        .or_else(|| mark["id"]["open_id"].as_str())
        .filter(|id| provider_id(id, "ou_"))
}

fn sender_open_id(raw: &Value) -> Option<&str> {
    let sender = &raw["sender"];
    sender["id"]["open_id"].as_str().or_else(|| {
        let id = sender["id"].as_str()?;
        // App sender IDs are not the current user, but are still valid authors.
        match sender["id_type"].as_str() {
            Some("open_id") if provider_id(id, "ou_") => Some(id),
            _ if sender["sender_type"] == "app" && !id.is_empty() => Some(id),
            _ => None,
        }
    })
}

fn time(store: &Store, value: &Value) -> ScanResult<i64> {
    if let Some(epoch) = value.as_i64().or_else(|| value.as_str()?.parse().ok()) {
        return Ok(if epoch > 100_000_000_000 {
            epoch / 1000
        } else {
            epoch
        });
    }
    store
        .feishu_epoch(value.as_str().ok_or(ScanError::Coverage)?)
        .map_err(|_| ScanError::Storage)?
        .ok_or(ScanError::Coverage)
}

fn parse_message(
    store: &Store,
    raw: &Value,
    expected_chat: Option<&str>,
) -> ScanResult<FeishuMessage> {
    parse_excerpt(store, raw, expected_chat, 1200)
}

fn parse_excerpt(
    store: &Store,
    raw: &Value,
    expected_chat: Option<&str>,
    excerpt_limit: usize,
) -> ScanResult<FeishuMessage> {
    let id = raw["message_id"]
        .as_str()
        .filter(|id| provider_id(id, "om_"))
        .ok_or(ScanError::Coverage)?;
    let chat = match raw["chat_id"].as_str() {
        Some(id) if provider_id(id, "oc_") => id,
        Some(_) => return Err(ScanError::Coverage),
        None => expected_chat.ok_or(ScanError::Coverage)?,
    };
    let created_at = time(store, &raw["create_time"])?;
    let edited = time(store, &raw["update_time"])
        .ok()
        .filter(|at| *at >= created_at);
    let updated_at = edited.unwrap_or(created_at);
    let edit_time_unknown = raw["updated"] == true
        && (edited.is_none()
            || timestamp_ms(&raw["create_time"])
                .zip(timestamp_ms(&raw["update_time"]))
                .is_some_and(|(created, edited)| edited <= created));
    let withdrawn = raw["deleted"] == true;
    let content = if raw["msg_type"] == "interactive" {
        card_text(raw)
    } else {
        message_text(raw)
    }
    .filter(|body| !body.text.trim().is_empty());
    let display = content.as_ref().map(|body| body.text.as_str());
    let text = if withdrawn {
        "（原消息已撤回）".into()
    } else {
        display
            .unwrap_or(if raw["msg_type"] == "interactive" {
                "（来源未提供可解析的卡片内容）"
            } else {
                "（非文本或来源未提供可显示的内容）"
            })
            .chars()
            .take(excerpt_limit)
            .collect()
    };
    let id_field = |key: &str, prefix: &str| {
        raw[key]
            .as_str()
            .filter(|id| provider_id(id, prefix))
            .map(str::to_owned)
    };
    let reply_to = id_field("reply_to", "om_").or_else(|| id_field("parent_id", "om_"));
    // Trust only structured source IDs, never an ID or URL in rendered text.
    let mut quote_ids: Vec<_> = ["quote_id", "quoted_message_id"]
        .into_iter()
        .filter_map(|key| id_field(key, "om_"))
        .collect();
    if let Some(quotes) = raw["quoted_message_ids"].as_array() {
        quote_ids.extend(
            quotes
                .iter()
                .filter_map(Value::as_str)
                .filter(|id| provider_id(id, "om_"))
                .map(str::to_owned),
        );
    }
    quote_ids.retain(|quote| quote != id);
    quote_ids.sort_unstable();
    quote_ids.dedup();
    let quote_metadata_reported = ["quote_id", "quoted_message_id", "quoted_message_ids"]
        .iter()
        .any(|key| !raw[key].is_null() && !raw[key].as_str().is_some_and(str::is_empty));
    let mentions = if withdrawn { Vec::new() } else { people(raw) };
    let content_key = content.as_ref().filter(|_| !withdrawn).map(|body| {
        // Include structural positions so a literal marker cannot stand
        // in for an actual @, even when both look alike in normalized text.
        let (bound, positions) = evidence::bound_text(&body.text, &body.bindings);
        let key = json!([bound, positions]);
        format!("{:x}", Sha256::digest(key.to_string()))
    });
    let mention_bindings = content
        .as_ref()
        .filter(|_| !withdrawn)
        .into_iter()
        .flat_map(|body| &body.bindings)
        .filter(|binding| binding.end <= excerpt_limit)
        .cloned()
        .collect();
    let thread_id = id_field("thread_id", "omt_");
    let root_id = id_field("root_id", "om_");
    let (scope_position, href, chat_link_only) = locator::resolve(raw, chat, thread_id.as_deref());
    let links_unread = display.is_some_and(|s| {
        s.contains("https://") || s.contains("http://") || s.contains("<a ") || s.contains("www.")
    });
    Ok(FeishuMessage {
        chat_id: chat.to_owned(),
        chat_name: raw["chat_name"].as_str().unwrap_or_default().to_owned(),
        thread_id: thread_id.clone(),
        direct_mention: false,
        evidence: FeishuEvidence {
            id: id.to_owned(),
            created_at,
            updated_at,
            text,
            href,
            source: FeishuSource {
                author_id: sender_open_id(raw).map(str::to_owned),
                mentions,
                mention_bindings,
                reply_to,
                root_id,
                quote_ids,
                quote_metadata_reported,
                thread_id,
                position: scope_position,
                withdrawn,
                truncated: !withdrawn
                    && display.is_some_and(|text| text.chars().nth(excerpt_limit).is_some()),
                content_key,
                non_text: raw["msg_type"]
                    .as_str()
                    .is_some_and(|kind| !matches!(kind, "text" | "post" | "interactive"))
                    || content.is_none(),
                links_unread: !withdrawn && links_unread,
                chat_link_only,
                created_minute_precision: minute_label(&raw["create_time"]),
                edited_minute_precision: minute_label(&raw["update_time"])
                    && (updated_at != created_at || raw["updated"] == true),
                edit_time_unknown,
                created_subsecond: subsecond(&raw["create_time"]),
                edited_subsecond: (updated_at != created_at || raw["updated"] == true)
                    && subsecond(&raw["update_time"]),
                created_millis: timestamp_ms(&raw["create_time"]),
                edited_millis: edited
                    .and_then(|_| timestamp_ms(&raw["update_time"]))
                    .or_else(|| {
                        (!edit_time_unknown && updated_at == created_at)
                            .then(|| timestamp_ms(&raw["create_time"]))
                            .flatten()
                    }),
            },
            sender: raw["sender"]["sender_name"]
                .as_str()
                .or_else(|| raw["sender"]["name"].as_str())
                .filter(|v| !v.is_empty())
                .unwrap_or("未知发送者")
                .chars()
                .take(100)
                .collect(),
        },
    })
}

fn source_position(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn timestamp_ms(value: &Value) -> Option<i64> {
    let epoch = value.as_i64().or_else(|| value.as_str()?.parse().ok())?;
    if epoch > 100_000_000_000 {
        Some(epoch)
    } else {
        epoch.checked_mul(1000)
    }
}

fn subsecond(value: &Value) -> bool {
    timestamp_ms(value).is_some_and(|epoch| epoch % 1000 != 0)
}

#[derive(Default)]
struct MessageText {
    text: String,
    length: usize,
    bindings: Vec<FeishuMentionBinding>,
}

impl MessageText {
    fn push(&mut self, text: &str) {
        self.text.push_str(text);
        self.length += text.chars().count();
    }

    fn mention(&mut self, name: &str, id: Option<&str>) {
        let start = self.length;
        self.push("@");
        self.push(name);
        if let Some(id) = id {
            self.bindings.push(FeishuMentionBinding {
                start,
                end: self.length,
                id: id.into(),
            });
        }
    }
}

fn post_lines(post: &Value) -> Option<&[Value]> {
    let primary = post["content"].as_array();
    primary
        .filter(|lines| !lines.is_empty())
        .or_else(|| post["content_v2"].as_array())
        .or(primary)
        .map(Vec::as_slice)
}

/// Select one representation and one locale for a forwarded post's text and media.
pub(crate) fn post_view(body: &Value) -> Option<(&Value, &[Value])> {
    if let Some(lines) = post_lines(body) {
        return Some((body, lines));
    }
    ["zh_cn", "en_us"]
        .into_iter()
        .filter_map(|key| body.get(key))
        .chain(body.as_object()?.values())
        .find_map(|post| post_lines(post).map(|lines| (post, lines)))
}

fn message_text(raw: &Value) -> Option<MessageText> {
    let body: Value = serde_json::from_str(raw["body"]["content"].as_str()?).ok()?;
    let marks = raw["mentions"].as_array().into_iter().flatten();
    if raw["msg_type"] == "text" {
        let mut remaining = body["text"].as_str()?;
        let mut marks: Vec<_> = marks
            .filter_map(|m| {
                Some((
                    m["key"].as_str()?,
                    m["name"].as_str().unwrap_or_default(),
                    mention_open_id(m),
                ))
            })
            .filter(|(key, _, _)| key.starts_with("@_user_"))
            .collect();
        marks.sort_by_key(|(key, _, _)| std::cmp::Reverse(key.len()));
        let mut output = MessageText::default();
        while let Some(at) = remaining.find('@') {
            output.push(&remaining[..at]);
            remaining = &remaining[at..];
            if let Some((key, name, id)) = marks.iter().find(|(key, _, _)| {
                remaining
                    .strip_prefix(key)
                    .is_some_and(|tail| !tail.as_bytes().first().is_some_and(u8::is_ascii_digit))
            }) {
                output.mention(
                    if name.is_empty() {
                        id.unwrap_or("未知")
                    } else {
                        name
                    },
                    *id,
                );
                remaining = &remaining[key.len()..];
            } else {
                output.push("@");
                remaining = &remaining[1..];
            }
        }
        output.push(remaining);
        return Some(output);
    }
    if raw["msg_type"] != "post" {
        return None;
    }
    let post = if body["content"].is_array() {
        &body
    } else {
        body.get("zh_cn")
            .or_else(|| body.get("en_us"))
            .filter(|post| post["content"].is_array())
            .or_else(|| {
                body.as_object()?
                    .values()
                    .find(|post| post["content"].is_array())
            })?
    };
    Some(render_post_text(raw, post, post["content"].as_array()?))
}

pub(crate) fn forwarded_post_text(raw: &Value, body: &Value) -> Option<String> {
    let (post, lines) = post_view(body)?;
    Some(render_post_text(raw, post, lines).text)
}

fn render_post_text(raw: &Value, post: &Value, lines: &[Value]) -> MessageText {
    let mut output = MessageText::default();
    if let Some(title) = post["title"].as_str().filter(|t| !t.is_empty()) {
        output.push(title);
        output.push("\n");
    }
    for (index, line) in lines.iter().filter_map(Value::as_array).enumerate() {
        if index != 0 {
            output.push("\n");
        }
        for part in line {
            match part["tag"].as_str() {
                Some("text" | "md") => output.push(part["text"].as_str().unwrap_or_default()),
                Some("a") => push_link(&mut output, part),
                Some("at") => push_at(&mut output, part, raw),
                _ => output.push("（非文本内容）"),
            }
        }
    }
    output
}

fn push_link(output: &mut MessageText, part: &Value) {
    let href = part["href"].as_str().unwrap_or_default();
    output.push(
        part["text"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(href),
    );
    if !href.is_empty() {
        output.push(&format!(" ({href})"));
    }
}

fn push_at(output: &mut MessageText, part: &Value, raw: &Value) {
    let target = part["user_id"].as_str().unwrap_or_default();
    let mark = raw["mentions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["key"] == target || mention_open_id(m) == Some(target));
    let id = mark
        .and_then(mention_open_id)
        .or_else(|| provider_id(target, "ou_").then_some(target));
    let name = part["user_name"]
        .as_str()
        .or_else(|| mark.and_then(|m| m["name"].as_str()))
        .filter(|name| !name.is_empty())
        .or(id)
        .unwrap_or("未知");
    output.mention(name, id);
}

// The provider's default card representation contains visible rows. Only
// descend into known display containers, never into action or attachment data.
fn card_text(raw: &Value) -> Option<MessageText> {
    let body: Value = serde_json::from_str(raw["body"]["content"].as_str()?).ok()?;
    if !body["title"].is_string() && !body["elements"].is_array() {
        return None;
    }
    let mut output = MessageText::default();
    if let Some(title) = body["title"].as_str() {
        output.push(title);
    }
    if let Some(rows) = body["elements"].as_array() {
        for row in rows {
            if !output.text.is_empty() {
                output.push("\n");
            }
            if let Some(parts) = row.as_array() {
                for part in parts {
                    push_card_part(&mut output, part, raw);
                }
            } else {
                output.push("（未支持的卡片行）");
            }
        }
    } else {
        output.push("（来源未提供可解析的卡片元素）");
    }
    Some(output)
}

fn push_card_part(output: &mut MessageText, part: &Value, raw: &Value) {
    match part["tag"].as_str() {
        Some("text" | "md") => output.push(part["text"].as_str().unwrap_or("（卡片文字不可读）")),
        Some("a") => push_link(output, part),
        Some("at") => push_at(output, part, raw),
        Some("hr") => {}
        Some("button") => {
            output.push("（按钮");
            if let Some(label) = part["text"].as_str().filter(|s| !s.is_empty()) {
                output.push("：");
                output.push(label);
            }
            output.push("）");
        }
        Some("img") => output.push("（图片内容未读取）"),
        Some("note") => {
            if let Some(children) = part["elements"].as_array() {
                for child in children {
                    push_card_part(output, child, raw);
                }
            } else {
                output.push("（卡片备注不可读）");
            }
        }
        _ => output.push("（未支持的卡片元素）"),
    }
}

fn minute_label(value: &Value) -> bool {
    value.as_str().is_some_and(|label| {
        label.len() == 16
            && label
                .as_bytes()
                .get(10)
                .is_some_and(|b| matches!(b, b' ' | b'T'))
            && label.as_bytes().get(13) == Some(&b':')
    })
}

/// The single chat bridge and group reader consume the same native message body.
pub(crate) fn visible_message_text(raw: &Value) -> Option<String> {
    message_text(raw).map(|message| message.text)
}
