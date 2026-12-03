use super::issue_group_provider::{GroupBot, ReviewMembership};
use super::{Reader, now};
use crate::store::{
    Store,
    feishu_groups::{Binding, Incoming, Outgoing, OutgoingBody},
};
use anyhow::{Context, Result, ensure};
use std::{
    cell::OnceCell,
    collections::{HashMap, HashSet},
    path::Path,
    thread,
    time::Duration,
};

mod discovery;
mod post;
mod report;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(alias = "discussion")]
    intake: Option<super::group_intake::Config>,
    app_id: String,
    owner_open_id: String,
    #[serde(default = "super::default_cli")]
    cli: std::path::PathBuf,
    profile: Option<String>,
    cq_cli: Option<std::path::PathBuf>,
}

pub(super) fn load(
    path: &Path,
) -> Result<(
    Reader,
    String,
    std::path::PathBuf,
    Option<super::group_intake::Gateway>,
)> {
    let path = path
        .canonicalize()
        .context("resolve Feishu Issue group config")?;
    let config: Config = serde_json::from_reader(std::fs::File::open(&path)?)
        .context("parse Feishu Issue group config")?;
    ensure!(
        super::provider_id(&config.app_id, "cli_")
            && super::provider_id(&config.owner_open_id, "ou_"),
        "Feishu Issue group config requires the app and owner open IDs"
    );
    let resolve_cli = |cli: std::path::PathBuf| -> Result<std::path::PathBuf> {
        if cli.components().count() > 1 {
            Ok(path
                .parent()
                .context("invalid Feishu config path")?
                .join(cli)
                .canonicalize()?)
        } else {
            Ok(cli)
        }
    };
    let cli = resolve_cli(config.cli)?;
    let reader = Reader {
        deadline: None,
        owner_open_id: config.owner_open_id,
        cli,
        profile: config.profile,
        gate: Default::default(),
    };
    let gateway = config
        .intake
        .map(|cfg| super::group_intake::Gateway::new(cfg, reader.clone(), &config.app_id))
        .transpose()?;
    Ok((
        reader,
        config.app_id,
        resolve_cli(config.cq_cli.unwrap_or_else(|| "dev-lynx".into()))?,
        gateway,
    ))
}

pub(super) fn spawn(
    db: &Path,
    reader: Option<Reader>,
    app: Option<String>,
    cq_cli: Option<std::path::PathBuf>,
    origin: Option<&str>,
) -> Result<()> {
    let mut store = Store::open(db)?;
    store.configure_issue_groups(reader.is_some() && origin.is_some())?;
    let (Some(reader), Some(origin)) = (reader, origin) else {
        return Ok(());
    };
    if let Some(cli) = cq_cli {
        discovery::spawn(db, cli)?;
    }
    let origin = origin.trim_end_matches('/').to_owned();
    let artifacts = db.with_extension("artifacts");
    thread::Builder::new()
        .name("feishu-issue-groups".into())
        .spawn(move || {
            let mut navigation = HashMap::new();
            loop {
                if cycle(
                    &mut store,
                    &reader,
                    app.as_deref(),
                    &mut navigation,
                    &origin,
                    &artifacts,
                )
                .is_err()
                {
                    eprintln!("Feishu Issue group worker could not complete its cycle");
                }
                thread::sleep(Duration::from_secs(30));
            }
        })?;
    Ok(())
}

fn cycle(
    store: &mut Store,
    reader: &Reader,
    app: Option<&str>,
    navigation: &mut HashMap<String, String>,
    origin: &str,
    artifacts: &Path,
) -> Result<()> {
    let groups = store.active_groups()?;
    if groups.is_empty() {
        return Ok(());
    }
    if reader.access().verify_identity().is_err() {
        for g in groups {
            store.group_error(&g.id, Some("owner_identity_unavailable"))?;
        }
        return Ok(());
    }
    let bot = OnceCell::new();
    if let Some(app) = app
        && bot.get_or_init(|| reader.group_bot()).app_id.as_deref() != Some(app)
    {
        for g in groups {
            store.group_error(&g.id, Some("bot_identity_unavailable"))?;
        }
        return Ok(());
    }
    for mut g in groups {
        if !store.group_profile_matches(&g.id, app, &reader.owner_open_id)? {
            store.group_error(&g.id, Some("original_group_profile_required"))?;
            continue;
        }
        let user_count = if g.review_url.is_some() {
            let (Some(app), Some(chat)) = (app, g.chat.as_deref()) else {
                store.group_error(&g.id, Some("dedicated_bot_profile_required"))?;
                continue;
            };
            let pending = store.invitation_pending(chat, app)?;
            match reader.review_group_check(chat, app, pending) {
                Ok(ReviewMembership::PendingApproval) => {
                    store.review_invitation(chat, app, true)?;
                    store.group_error(
                        &g.id,
                        Some("awaiting group owner or administrator approval"),
                    )?;
                    continue;
                }
                Ok(ReviewMembership::Joined(count)) => {
                    if pending {
                        store.review_invitation(chat, app, false)?;
                    }
                    if !g.active && !store.activate_group(&g.id, chat)? {
                        continue;
                    }
                    count
                }
                Err(err) => {
                    store.group_error(&g.id, Some(&err.to_string()))?;
                    continue;
                }
            }
        } else if g.active {
            g.chat
                .as_deref()
                .and_then(|chat| reader.group_user_count(chat))
        } else {
            let linked = if let Some(chat) = &g.chat {
                reader.group_check(chat).map(|count| (chat.clone(), count))
            } else {
                let key = g.creation_key.as_deref().unwrap_or(&g.id);
                let Some(app) = bot.get_or_init(|| reader.group_bot()).app_id.as_deref() else {
                    store.group_error(&g.id, Some("bot_identity_unavailable"))?;
                    continue;
                };
                if !store.can_attempt_group_create(key, &reader.owner_open_id, app)? {
                    store.group_error(&g.id,Some("creation outcome unknown outside original provider identity or ten-hour retry window; verify and bind the original group"))?;
                    continue;
                }
                reader
                    .group_create(key, &format!("Tend #{} · {}", g.number, g.title))
                    .map(|chat| {
                        let count = reader.group_user_count(&chat);
                        (chat, count)
                    })
            };
            let (chat, count) = match linked {
                Ok(linked) => linked,
                Err(_) => {
                    store.group_error(&g.id, Some("group_setup_failed"))?;
                    continue;
                }
            };
            if !store.activate_group(&g.id, &chat)? {
                continue;
            }
            g.chat = Some(chat);
            count
        };
        let chat = g
            .chat
            .as_deref()
            .context("active Feishu group missing chat ID")?;
        // Failures in a send or pin do not disable inbound discussions.
        let nav = if g.review_url.is_none() && g.external_since_ms.is_none() {
            sync_navigation(store, reader, origin, &g, chat, app, navigation)
        } else {
            Ok(())
        };
        let send = sync_outbox(store, reader, origin, &g, chat, artifacts);
        let receive = if g.external_since_ms.is_some() {
            // Callback intake is the authority for external groups. History is
            // only read on demand and never routes ordinary group traffic.
            Ok(())
        } else {
            sync_history(store, reader, &g, chat, user_count == Some(1), &bot)
        };
        let error = if receive.is_err() {
            Some("read_group_history_failed")
        } else if send.is_err() {
            Some("send_group_message_failed")
        } else if nav.is_err() {
            Some("pin_navigation_failed")
        } else {
            None
        };
        store.group_error(&g.id, error)?;
    }
    Ok(())
}

fn sync_navigation(
    store: &Store,
    reader: &Reader,
    origin: &str,
    g: &Binding,
    chat: &str,
    app: Option<&str>,
    navigation: &mut HashMap<String, String>,
) -> Result<()> {
    if !store.group_live(&g.id)? {
        return Ok(());
    }
    let mut text = format!(
        "Tend #{} · {}\n{origin}/issues/{}",
        g.number, g.title, g.number
    );
    for pull in store.issue_pulls(&g.issue)?.unwrap_or_default() {
        text.push('\n');
        text.push_str(&pull.url);
    }
    let mut pinned = g.pinned;
    // Only the original Feishu app can edit its navigation. Check the sender once
    // per stored navigation on startup, and keep the old message in the receipt ledger.
    let replace = match (&g.nav_id, app) {
        (Some(id), Some(app)) if navigation.get(&g.id) != Some(id) => {
            !reader.owns_group_navigation(chat, id, app)?
        }
        _ => false,
    };
    let id = match g.nav_id.as_ref() {
        Some(id) if !replace && g.nav_text.as_deref() == Some(text.as_str()) => id.clone(),
        Some(id) if !replace && reader.group_edit(id, &text)? => {
            store.group_nav_sent(&g.id, id, &text)?;
            id.clone()
        }
        prior => {
            let key = prior.map_or_else(|| g.id.clone(), |id| format!("{}-{id}", g.id));
            let id = reader.group_send(chat, None, &key, &text)?;
            store.group_nav_sent(&g.id, &id, &text)?;
            pinned = false;
            id
        }
    };
    if app.is_some() && navigation.get(&g.id) != Some(&id) {
        navigation.insert(g.id.clone(), id.clone());
    }
    if !pinned && store.group_live(&g.id)? {
        reader.group_pin(&id, chat)?;
        store.group_nav_pinned(&g.id)?;
    }
    Ok(())
}

fn sync_outbox(
    store: &Store,
    reader: &Reader,
    origin: &str,
    g: &Binding,
    chat: &str,
    artifacts: &Path,
) -> Result<()> {
    let mut failed = false;
    for _ in 0..32 {
        if !store.group_live(&g.id)? {
            break;
        }
        let Some(out) = store.group_outgoing(g, origin)? else {
            break;
        };
        let seq = out.seq;
        let threaded = out.reply_id.is_some();
        if let Err(err) = send_outgoing(store, reader, origin, g, chat, artifacts, out) {
            if !threaded {
                return Err(err);
            }
            store.retry_group_thread(seq)?;
            failed = true;
        }
    }
    ensure!(!failed, "review thread send failed");
    Ok(())
}

fn send_outgoing(
    store: &Store,
    reader: &Reader,
    origin: &str,
    g: &Binding,
    chat: &str,
    artifacts: &Path,
    out: Outgoing,
) -> Result<()> {
    let text = match out.body {
        OutgoingBody::ReportCopy(report) => return store.group_report_copy(out.seq, report),
        OutgoingBody::Report(source) => {
            let (part, content) = match store.next_group_report_part(out.seq)? {
                Some(pending) => pending,
                None => {
                    let (summary, files, inline) = store.group_report(&source)?;
                    let mut issue_link = format!("{origin}/issues/{}", g.number);
                    if inline {
                        issue_link.push_str(&format!("#message-{source}"));
                    }
                    let parts =
                        report::render(&source, &summary, &issue_link, origin, artifacts, &files);
                    store.prepare_group_report(out.seq, &parts)?;
                    store
                        .next_group_report_part(out.seq)?
                        .context("missing prepared report")?
                }
            };
            if !store.group_live(&g.id)? {
                return Ok(());
            }
            let receipt = reader.group_send_post(
                chat,
                out.reply_id.as_deref(),
                &format!("{}-part-{part}", out.key),
                &content,
            )?;
            store.group_report_receipt(out.seq, part, &receipt)?;
            return Ok(());
        }
        OutgoingBody::Message { author, text, link } => {
            let content = post::message(&author, &text, &link);
            let receipt =
                reader.group_send_post(chat, out.reply_id.as_deref(), &out.key, &content)?;
            store.group_outcome(out.seq, Some(&receipt))?;
            return Ok(());
        }
        OutgoingBody::Text(text) => text,
    };
    let receipt = text
        .map(|text| {
            // Keep the existing wire format for ordinary messages and
            // in-flight legacy deliveries (which may already have been sent).
            let text = if text.len() > 15_000 {
                format!(
                    "{}…\n{origin}/issues/{}",
                    text.chars().take(3000).collect::<String>(),
                    g.number
                )
            } else {
                text
            };
            reader.group_send(chat, out.reply_id.as_deref(), &out.key, &text)
        })
        .transpose()?;
    store.group_outcome(out.seq, receipt.as_deref())?;
    Ok(())
}

fn sync_history(
    store: &mut Store,
    reader: &Reader,
    g: &Binding,
    chat: &str,
    single_human: bool,
    bot: &OnceCell<GroupBot>,
) -> Result<()> {
    // Only commit a window once ordinary posts and thread search have both
    // completed. Search may surface the earlier side of an interleaved reply.
    let end = now();
    let mut cursor = g.cursor;
    // Catch up in bounded slices so another active group can make progress.
    for _ in 0..4 {
        if cursor >= end {
            break;
        }
        let until = (cursor + 3600).min(end);
        let start = (cursor - 300).max(g.since);
        let mut page = None;
        let mut tokens = HashSet::new();
        let mut window = HashMap::new();
        loop {
            if !store.group_live(&g.id)? {
                return Ok(());
            }
            let (messages, next) =
                reader.group_messages(chat, start, until, page.as_deref(), bot)?;
            // Search mget may enrich a history entry with its sender name.
            window.extend(
                messages
                    .into_iter()
                    .map(|message| (message.id.clone(), message)),
            );
            let Some(next) = next else {
                break;
            };
            ensure!(tokens.insert(next.clone()), "Feishu repeated a page cursor");
            page = Some(next);
        }
        if g.review_url.is_some() {
            let ids = store.due_review_originals(g, chat)?;
            let originals = reader.review_originals(chat, &ids, bot)?;
            for id in &ids {
                if !originals.iter().any(|message| message.id == *id) && !window.contains_key(id) {
                    store.unavailable_review_original(chat, id)?;
                }
            }
            for original in originals {
                if original.created_at >= g.since && original.created_at < until {
                    window.insert(original.id.clone(), original);
                }
            }
        }
        let mut window: Vec<_> = window.into_values().collect();
        window.sort_by(|a, b| {
            a.created_ms
                .cmp(&b.created_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        for message in window {
            store.ingest_group_message(
                g,
                chat,
                Incoming {
                    id: &message.id,
                    author_id: &message.author_id,
                    author_name: &message.author_name,
                    owner: message.human && message.author_id == reader.owner_open_id,
                    sender_kind: &message.sender_kind,
                    root: message.root.as_deref(),
                    human: message.human,
                    immediate: message.human && (single_human || message.mentions_tend),
                    time: message.created_at,
                    created_ms: message.created_ms,
                    text: &message.text,
                    parent: message.parent.as_deref(),
                    thread: message.thread.as_deref(),
                },
            )?;
        }
        store.group_checkpoint(&g.id, until)?;
        cursor = until;
    }
    Ok(())
}
