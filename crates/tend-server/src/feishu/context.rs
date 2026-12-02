use super::{Access, ScanResult, Store, evidence, locator, parse_excerpt, parse_message, rows};
use crate::store::feishu::source_since;
use protocol::FeishuEvidence;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) fn exact(
    store: &Store,
    reader: &Access<'_>,
    chat: &str,
    ids: &[String],
    excerpt_limit: usize,
    resumed_at_ms: Option<i64>,
) -> ScanResult<Vec<FeishuEvidence>> {
    let mut messages = Vec::new();
    for chunk in ids.chunks(20) {
        let ids: Vec<_> = chunk.iter().map(String::as_str).collect();
        let data = reader.mget(&ids)?;
        for raw in rows(&data)? {
            if let Some(m) = parse_exact(store, raw, chat, excerpt_limit)
                && chunk.contains(&m.id)
                && source_since(&m, resumed_at_ms)
            {
                messages.push(m);
            }
        }
    }
    Ok(messages)
}

// Exact reads must prove chat scope independently. Access to a target in
// some other chat is not permission to include it in this assessment.
fn parse_exact(store: &Store, raw: &Value, chat: &str, limit: usize) -> Option<FeishuEvidence> {
    let message = parse_excerpt(store, raw, None, limit).ok()?;
    (message.chat_id == chat).then_some(message.evidence)
}

#[derive(Clone, Copy)]
pub(super) struct PageQuery<'a> {
    pub chat: &'a str,
    pub thread: Option<&'a str>,
    pub from: i64,
    pub resumed_at_ms: Option<i64>,
    pub through: i64,
    pub end: Option<i64>,
    pub order: &'a str,
    pub size: &'a str,
    pub token: Option<&'a str>,
}

pub(super) struct Page {
    pub messages: Vec<FeishuEvidence>,
    pub next: Option<String>,
    pub gaps: BTreeSet<String>,
}

pub(super) fn read_board_page(
    store: &Store,
    reader: &Access<'_>,
    q: PageQuery<'_>,
) -> ScanResult<Page> {
    let from = q.resumed_at_ms.map_or(q.from, |ms| q.from.max(ms / 1000));
    if from > q.end.unwrap_or(q.through) {
        return Ok(Page {
            messages: Vec::new(),
            next: None,
            gaps: BTreeSet::new(),
        });
    }
    let mut params = json!({
        "container_id_type": if q.thread.is_some() { "thread" } else { "chat" },
        "container_id": q.thread.unwrap_or(q.chat), "page_size": q.size,
        "sort_type": if q.order == "desc" { "ByCreateTimeDesc" } else { "ByCreateTimeAsc" },
        "with_sender_name": true, "card_msg_content_type": "raw_card_content",
    });
    if q.thread.is_none() {
        params["start_time"] = json!(from.to_string());
        params["end_time"] = json!(q.end.unwrap_or(q.through).saturating_add(1).to_string());
        params["only_thread_root_messages"] = json!(false);
    }
    if let Some(token) = q.token {
        params["page_token"] = json!(token);
    }
    let data = reader.message_api("/open-apis/im/v1/messages", params)?;
    let mut gaps = BTreeSet::new();
    if data["notice"].as_str().is_some_and(|s| !s.is_empty()) {
        gaps.insert("provider_notice".into());
    }
    let mut messages = Vec::new();
    let raw_rows = if data["has_more"] == false && data["items"].is_null() {
        &[]
    } else {
        rows(&data)?
    };
    for raw in raw_rows {
        let Ok(m) = parse_message(store, raw, Some(q.chat)) else {
            gaps.insert("message_unavailable".into());
            continue;
        };
        if m.chat_id != q.chat {
            continue;
        }
        let mut e = m.evidence;
        if let Some(thread) = q.thread {
            if m.thread_id
                .as_deref()
                .is_some_and(|actual| actual != thread)
            {
                continue;
            }
            e.source.thread_id = Some(thread.to_owned());
            (e.source.position, e.href, e.source.chat_link_only) =
                locator::resolve(raw, q.chat, Some(thread));
        }
        let at = e.created_at;
        if at < from || at > q.end.unwrap_or(q.through) || !source_since(&e, q.resumed_at_ms) {
            continue;
        }
        if !evidence::version_visible(&e, q.through) {
            gaps.insert("version_not_proven_at_cutoff".into());
            continue;
        }
        // A deletion without a timestamp can't prove it was already
        // withdrawn when an earlier observation closed.
        if e.source.withdrawn && e.updated_at <= e.created_at {
            gaps.insert("withdrawal_time_unknown".into());
            continue;
        }
        messages.push(e);
    }
    let next = match data["has_more"].as_bool() {
        Some(false) => None,
        Some(true) => data["page_token"]
            .as_str()
            .filter(|token| !token.is_empty() && token.len() <= 4096 && Some(*token) != q.token)
            .map(str::to_owned)
            .or_else(|| {
                gaps.insert("pagination_gap".into());
                None
            }),
        None => {
            gaps.insert("pagination_gap".into());
            None
        }
    };
    Ok(Page {
        messages,
        next,
        gaps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn direct_read_proves_same_chat_and_can_return_original_older_than_a_week() -> anyhow::Result<()>
    {
        let store = Store::initialize(Path::new(":memory:"))?;
        let mut raw = json!({"message_id":"om_before","chat_id":"oc_a","create_time":"1710000000000","msg_type":"text","body":{"content":"{\"text\":\"测试应用只有 100 台\"}"}});
        let old = parse_exact(&store, &raw, "oc_a", 1000).unwrap();
        assert_eq!(old.text, "测试应用只有 100 台");
        assert!(evidence::version_visible(&old, old.created_at + 20 * 86400));
        assert!(parse_exact(&store, &raw, "oc_b", 1000).is_none());
        raw.as_object_mut().unwrap().remove("chat_id");
        assert!(parse_exact(&store, &raw, "oc_a", 1000).is_none());
        Ok(())
    }
}
