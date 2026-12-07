//! Discover recent human-to-human messages independent of group watches.
use super::{Access, ScanError, ScanPage, ScanResult, Store, now, page_data, provider_id, rows};
use crate::{
    feishu::{CardContent, lock_rules, parse_message, provider_process, sender_open_id},
    store::feishu_board::Observation,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn read_and_record(
    store: &mut Store,
    access: &Access<'_>,
    page: &ScanPage,
) -> ScanResult<Option<(String, String)>> {
    let iso = |s| store.feishu_iso(s).map_err(|_| ScanError::Storage);
    let body = json!({
        "query": "",
        "filter": {
            "chat_type": "p2p",
            "from_types": ["user"],
            "time_range": {
                "start_time": iso(page.start)?,
                "end_time": iso(page.through.saturating_add(1))?,
            },
        },
    });
    let mut params = json!({"page_size": "50"});
    if !page.token.is_empty() {
        params["page_token"] = json!(page.token);
    }
    let found = post(access, "/open-apis/im/v1/messages/search", params, body)?;
    let (hits, next) = page_data(&found, &page.token)?;
    if hits.len() > 50 {
        return Err(ScanError::Coverage);
    }
    let next = next.map(|t| ("search".into(), t.to_owned()));
    let mut ids = BTreeMap::new();
    for hit in hits {
        let meta = &hit["meta_data"];
        let chat = meta["chat_id"]
            .as_str()
            .filter(|id| protocol::valid_feishu_chat_id(id))
            .ok_or(ScanError::Coverage)?;
        if store
            .feishu_chat_rule(access.owner(), chat)
            .map_err(|_| ScanError::Storage)?
            .blocked
        {
            continue;
        }
        let id = meta["message_id"]
            .as_str()
            .filter(|id| provider_id(id, "om_"))
            .ok_or(ScanError::Coverage)?;
        if ids
            .insert(id, chat)
            .is_some_and(|previous| previous != chat)
        {
            return Err(ScanError::Coverage);
        }
    }
    if ids.is_empty() {
        return Ok(next);
    }

    // Search is an index, not a conversation type/participant authority. Verify
    // the human peer before hydrating any source content.
    let chats = ids.values().copied().collect::<BTreeSet<_>>();
    let peers = human_peers(store, access, &chats)?;
    ids.retain(|_, chat| peers.contains_key(chat));
    if ids.is_empty() {
        return Ok(next);
    }
    let response = {
        let chats = ids
            .values()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let scoped = Access {
            scan_chats: Some((store, &chats)),
            ..access.reader.access()
        };
        scoped.mget(
            &ids.keys().copied().collect::<Vec<_>>(),
            CardContent::Visible,
        )?
    };
    let mut messages = Vec::new();
    for raw in rows(&response)? {
        let id = raw["message_id"].as_str().ok_or(ScanError::Coverage)?;
        let chat = ids.remove(id).ok_or(ScanError::Coverage)?;
        if raw["chat_id"] != chat {
            return Err(ScanError::Coverage);
        }
        if raw["deleted"] == true || raw["sender"]["sender_type"] == "app" {
            continue;
        }
        let sender = sender_open_id(raw)
            .filter(|id| raw["sender"]["sender_type"] == "user" && provider_id(id, "ou_"))
            .ok_or(ScanError::Coverage)?;
        if sender == access.owner() {
            continue;
        }
        if sender != peers[chat] {
            return Err(ScanError::Coverage);
        }
        let message = parse_message(store, raw, Some(chat))?;
        if (page.start..=page.through).contains(&message.evidence.created_at) {
            messages.push(message);
        }
    }
    if !ids.is_empty() {
        return Err(ScanError::Coverage);
    }
    let created_ms = |m: &super::FeishuMessage| {
        m.evidence
            .source
            .created_millis
            .unwrap_or(m.evidence.created_at.saturating_mul(1000))
    };
    messages.sort_by(|a, b| (created_ms(a), &a.evidence.id).cmp(&(created_ms(b), &b.evidence.id)));
    for m in &messages {
        let _guard = lock_rules(&access.reader.gate).map_err(|_| ScanError::Storage)?;
        store
            .board_observe_message(
                access.owner(),
                &m.chat_id,
                &m.evidence.sender,
                &m.evidence,
                Observation::PeerDm,
                now(),
                0,
            )
            .map_err(|_| ScanError::Storage)?;
    }
    Ok(next)
}

fn human_peers<'a>(
    store: &Store,
    access: &Access<'_>,
    chats: &BTreeSet<&'a str>,
) -> ScanResult<BTreeMap<&'a str, String>> {
    let list = chats.iter().copied().collect::<Vec<_>>();
    let scoped = Access {
        metadata_only: true,
        scan_chats: Some((store, &list)),
        ..access.reader.access()
    };
    let response = post(
        &scoped,
        "/open-apis/im/v1/chats/batch_query",
        json!({"user_id_type": "open_id"}),
        json!({"chat_ids": list}),
    )?;
    let mut unseen = chats.clone();
    let mut peers = BTreeMap::new();
    for row in rows(&response)? {
        let id = row["chat_id"].as_str().ok_or(ScanError::Coverage)?;
        let chat = unseen.take(id).ok_or(ScanError::Coverage)?;
        match row["chat_mode"].as_str() {
            Some("group" | "topic") => continue,
            Some("p2p") => {}
            _ => return Err(ScanError::Coverage),
        }
        match row["p2p_target_type"].as_str().filter(|s| !s.is_empty()) {
            Some("user") => {}
            Some(_) => continue,
            None => return Err(ScanError::Coverage),
        }
        let peer = row["p2p_target_id"]
            .as_str()
            .filter(|id| provider_id(id, "ou_"))
            .ok_or(ScanError::Coverage)?;
        if peer != access.owner() {
            peers.insert(chat, peer.to_owned());
        }
    }
    if !unseen.is_empty() {
        // Permission and temporary metadata omissions must not advance the window.
        return Err(ScanError::Coverage);
    }
    Ok(peers)
}

fn post(access: &Access<'_>, path: &str, params: Value, body: Value) -> ScanResult<Value> {
    access.messages(&[
        provider_process::USER_ERROR_CODE,
        "api",
        "POST",
        path,
        "--as",
        "user",
        "--params",
        &params.to_string(),
        "--data",
        &body.to_string(),
    ])
}
