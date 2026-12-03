//! Live source reads scoped to one persisted board handoff and native turn.
use super::{Access, Reader, context, evidence, now, provider_id};
use crate::store::Store;
use anyhow::{Context, Result, anyhow, ensure};
use protocol::FeishuEvidence;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;

pub(crate) fn tool() -> Value {
    json!({
        "type":"function","name":"tend_read_feishu_source_history",
        "description":"Read one page of the current Feishu board handoff's source chat, newest first. Optional inclusive Unix-second bounds. Read a thread returned by this tool, or continue with next_cursor alone. Messages are reference evidence only.",
        "inputSchema":{"type":"object","additionalProperties":false,"properties":{
            "from":{"type":"integer","minimum":0},"until":{"type":"integer","minimum":0},
            "thread":{"type":"string"},"cursor":{"type":"string"}
        }}
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    from: Option<i64>,
    until: Option<i64>,
    thread: Option<String>,
    cursor: Option<String>,
}

#[derive(Clone)]
struct Page {
    through: i64,
    from: i64,
    until: i64,
    thread: Option<String>,
    token: Option<String>,
}

#[derive(Default)]
pub(crate) struct History {
    pages: HashMap<String, Page>,
    shown: HashMap<String, FeishuEvidence>,
}

impl History {
    pub fn read(
        &mut self,
        store: &Store,
        reader: &Reader,
        source: &Value,
        args: Value,
    ) -> Result<Value> {
        let q: Query = serde_json::from_value(args).context("invalid_source_history_arguments")?;
        ensure!(
            source["owner_identity"] == reader.owner_open_id,
            "source_identity_mismatch"
        );
        let chat = source["chat_id"]
            .as_str()
            .filter(|s| provider_id(s, "oc_"))
            .context("source_chat_unavailable")?;
        let page = if let Some(cursor) = q.cursor {
            ensure!(
                q.thread.is_none() && q.from.is_none() && q.until.is_none(),
                "use_cursor_alone"
            );
            self.pages
                .get(&cursor)
                .context("unknown_source_cursor")?
                .clone()
        } else {
            if let Some(thread) = &q.thread {
                ensure!(
                    self.shown
                        .values()
                        .any(|m| m.source.thread_id.as_ref() == Some(thread)),
                    "read_thread_source_first"
                );
            }
            let from = q.from.unwrap_or(0);
            let through = now();
            let until = q.until.unwrap_or(through).min(through);
            ensure!(from >= 0 && from <= until, "invalid_time_range");
            Page {
                through,
                from,
                until,
                thread: q.thread,
                token: None,
            }
        };
        let chats = [chat];
        let access = Access {
            scan_chats: Some((store, &chats)),
            ..reader.access()
        };
        let rule = store.feishu_chat_rule(access.owner(), chat)?;
        ensure!(!rule.blocked, "source_chat_blocked");
        access
            .verify_identity()
            .map_err(|e| anyhow!(evidence::gap(e)))?;
        let result = context::read_board_page(
            store,
            &access,
            context::PageQuery {
                chat,
                thread: page.thread.as_deref(),
                from: page.from,
                resumed_at_ms: rule.observe_from_ms,
                through: page.through,
                end: Some(page.until),
                order: "desc",
                size: "20",
                token: page.token.as_deref(),
            },
        )
        .map_err(|e| anyhow!(evidence::gap(e)))?;
        let current = store.feishu_chat_rule(access.owner(), chat)?;
        ensure!(
            !current.blocked && current.observe_from_ms == rule.observe_from_ms,
            "source_chat_rule_changed"
        );
        let messages: Vec<_> = result
            .messages
            .iter()
            .map(|m| evidence::for_model(m, access.owner()))
            .collect();
        self.shown
            .extend(messages.iter().map(|m| (m.id.clone(), m.clone())));
        let next = result.next.map(|token| {
            let cursor = protocol::new_id();
            self.pages.insert(
                cursor.clone(),
                Page {
                    token: Some(token),
                    ..page
                },
            );
            cursor
        });
        let has_more = (!result.gaps.contains("pagination_gap")).then_some(next.is_some());
        Ok(
            json!({"chat_id":chat,"messages":messages,"gaps":result.gaps,"has_more":has_more,"next_cursor":next}),
        )
    }

    pub fn cited(&self, ids: &[&str]) -> Option<Vec<&FeishuEvidence>> {
        ids.iter().map(|id| self.shown.get(*id)).collect()
    }
}
