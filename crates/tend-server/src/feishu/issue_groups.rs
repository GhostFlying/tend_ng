use super::issue_group_provider::GroupBot;
use super::{Reader, now};
use crate::store::{
    Store,
    feishu_groups::{Binding, Incoming},
};
use anyhow::{Context, Result, ensure};
use std::{
    cell::OnceCell,
    collections::{HashMap, HashSet},
    path::Path,
    thread,
    time::Duration,
};

pub(super) fn spawn(db: &Path, reader: Option<Reader>, origin: Option<&str>) -> Result<()> {
    let mut store = Store::open(db)?;
    store.configure_issue_groups(reader.is_some() && origin.is_some())?;
    let (Some(reader), Some(origin)) = (reader, origin) else {
        return Ok(());
    };
    let origin = origin.trim_end_matches('/').to_owned();
    thread::Builder::new()
        .name("feishu-issue-groups".into())
        .spawn(move || {
            loop {
                if cycle(&mut store, &reader, &origin).is_err() {
                    eprintln!("Feishu Issue group worker could not complete its cycle");
                }
                thread::sleep(Duration::from_secs(30));
            }
        })?;
    Ok(())
}

fn cycle(store: &mut Store, reader: &Reader, origin: &str) -> Result<()> {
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
    for mut g in groups {
        let user_count = if g.active {
            g.chat
                .as_deref()
                .and_then(|chat| reader.group_user_count(chat))
        } else {
            let linked = if let Some(chat) = &g.chat {
                reader.group_check(chat).map(|count| (chat.clone(), count))
            } else {
                reader
                    .group_create(&g.id, &format!("Tend #{} · {}", g.number, g.title))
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
        let nav = sync_navigation(store, reader, origin, &g, chat);
        let send = sync_outbox(store, reader, origin, &g, chat);
        let receive = sync_history(store, reader, &g, chat, user_count == Some(1), &bot);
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
    let id = match g.nav_id.as_ref() {
        Some(id) if g.nav_text.as_deref() == Some(text.as_str()) => id.clone(),
        Some(id) if reader.group_edit(id, &text)? => {
            store.group_nav_sent(&g.id, id, &text)?;
            id.clone()
        }
        prior => {
            let key = prior.map_or_else(|| g.id.clone(), |id| format!("{}-{id}", g.id));
            let id = reader.group_send(chat, &key, &text)?;
            store.group_nav_sent(&g.id, &id, &text)?;
            pinned = false;
            id
        }
    };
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
) -> Result<()> {
    for _ in 0..32 {
        if !store.group_live(&g.id)? {
            break;
        }
        let Some(out) = store.group_outgoing(g, origin)? else {
            break;
        };
        let receipt = out
            .text
            .map(|text| {
                // Provider limits apply to bytes of the serialized content. Keep a
                // working link to the complete local record even for a long report.
                let text = if text.len() > 15_000 {
                    format!(
                        "{}…\n{origin}/issues/{}",
                        text.chars().take(3000).collect::<String>(),
                        g.number
                    )
                } else {
                    text
                };
                reader.group_send(chat, &out.key, &text)
            })
            .transpose()?;
        store.group_outcome(out.seq, receipt.as_deref())?;
    }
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
                    immediate: message.human && (single_human || message.mentions_tend),
                    time: message.created_at,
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
