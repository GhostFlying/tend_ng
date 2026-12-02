//! Reads for a single chat wake. History, scope and the observation cutoff
//! come from the run, even when its native session is entirely new.
use super::{Access, context, evidence, provider_id};
use crate::store::{Store, feishu_board::BoardRun};
use anyhow::{Context, Result, anyhow, ensure};
use codex_app::{ToolCall, ToolOutput};
use protocol::FeishuEvidence;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

pub(super) fn tools() -> Vec<Value> {
    let text = json!({"type":"string"});
    let timestamp = json!({"type":"integer","minimum":0});
    let tool = |name, description, properties, required| {
        json!({
            "name":name, "description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
        })
    };
    vec![
        tool(
            "feishu_read_messages",
            "Read trigger messages or other known message IDs in this chat. For long messages, continue with one ID and its next_offset (Unicode characters).",
            json!({"ids":{"type":"array","minItems":1,"maxItems":20,"items":text},"offset":{"type":"integer","minimum":0}}),
            vec!["ids"],
        ),
        tool(
            "feishu_history",
            "Read a chronological page of chat history including ordinary replies. Bounds are inclusive Unix seconds. To read a thread, first read a message in that thread. Pass next_cursor alone to continue.",
            json!({"from":timestamp,"until":timestamp,"order":{"enum":["asc","desc"]},"thread":text,"cursor":text}),
            vec![],
        ),
        tool(
            "feishu_search",
            "Search this chat by words, author open ID or time. Read returned hits as evidence. Pass next_cursor alone to continue. If search is unavailable, use feishu_history.",
            json!({"query":text,"author":text,"from":timestamp,"until":timestamp,"cursor":text}),
            vec![],
        ),
        tool(
            "feishu_board_items",
            "List all items and their todos including closed and ignored. Optional state filter. Pass next_cursor with the same state to continue.",
            json!({"state":{"enum":["mine","waiting","uncertain","done"]},"cursor":text}),
            vec![],
        ),
        tool(
            "feishu_board_item",
            "Read one item, its todos and evidence, and a page of past revisions. Use history_next_before as before_revision to continue.",
            json!({"id":text,"before_revision":{"type":"integer","minimum":1}}),
            vec!["id"],
        ),
    ]
}

#[derive(Clone, Deserialize, Serialize)]
struct Query {
    from: i64,
    until: i64,
    descending: bool,
    thread: Option<String>,
    search: Option<String>,
    author: Option<String>,
}
#[derive(Clone, Deserialize, Serialize)]
struct PageToken {
    query: Query,
    provider_token: String,
}

/// Shift native mention offsets along with the excerpt. The provider's
/// content key continues to identify the entire source version.
fn clip_message(m: &mut FeishuEvidence, offset: usize) -> Result<Option<usize>> {
    let end = m.text.chars().count();
    ensure!(offset <= end, "offset_out_of_range");
    let next = m.source.truncated.then_some(end);
    if offset > 0 {
        m.text = m.text.chars().skip(offset).collect();
        m.source.mention_bindings.retain_mut(|binding| {
            if binding.start < offset {
                return false;
            }
            binding.start -= offset;
            binding.end -= offset;
            true
        });
        m.source.truncated = true;
    }
    Ok(next)
}

pub(super) struct Reads<'a> {
    store: &'a Store,
    access: &'a Access<'a>,
    run: &'a BoardRun,
    pub delivered: HashMap<String, FeishuEvidence>,
    pub gaps: BTreeSet<String>,
    pages: HashMap<String, PageToken>,
    calls: usize,
}

impl<'a> Reads<'a> {
    pub fn new(store: &'a Store, access: &'a Access<'a>, run: &'a BoardRun) -> Result<Self> {
        let mut pages = HashMap::new();
        if let Some(checkpoint) = run.previous_checkpoint.as_deref() {
            let page: PageToken = serde_json::from_str(checkpoint)?;
            pages.insert("resume".to_owned(), page);
        }
        Ok(Self {
            store,
            access,
            run,
            delivered: HashMap::new(),
            gaps: BTreeSet::new(),
            pages,
            calls: 0,
        })
    }

    pub fn resume_tool(&self) -> Option<&'static str> {
        self.pages.get("resume").map(|p| {
            if p.query.search.is_some() {
                "feishu_search"
            } else {
                "feishu_history"
            }
        })
    }

    pub fn tool(&mut self, call: ToolCall) -> ToolOutput {
        let result = self.read(call);
        match result {
            Ok(body) => ToolOutput {
                success: true,
                body,
            },
            Err(err) => {
                let gap = err.to_string();
                self.gaps.insert(gap.clone());
                ToolOutput {
                    success: false,
                    body: json!({"gap":gap}),
                }
            }
        }
    }

    fn read(&mut self, call: ToolCall) -> Result<Value> {
        ensure!(call.namespace.is_none(), "unknown_tool");
        self.calls += 1;
        ensure!(self.calls <= 64, "read_budget_exhausted");
        self.access
            .current()
            .map_err(|e| anyhow!(evidence::gap(e)))?;
        let args = &call.arguments;
        match call.tool.as_str() {
            "feishu_read_messages" => {
                let ids: Vec<String> =
                    serde_json::from_value(args["ids"].clone()).context("invalid_ids")?;
                ensure!(
                    !ids.is_empty()
                        && ids.len() <= 20
                        && ids.iter().all(|id| provider_id(id, "om_")),
                    "invalid_ids"
                );
                let offset = usize::try_from(args["offset"].as_u64().unwrap_or(0))?;
                ensure!(offset == 0 || ids.len() == 1, "offset_requires_one_message");
                let size = if ids.len() == 1 { 4800 } else { 1200 };
                let mut messages = self.exact(
                    &ids,
                    offset.checked_add(size).context("offset_out_of_range")?,
                )?;
                let mut next_offsets = serde_json::Map::new();
                for m in &mut messages {
                    if let Some(next) = clip_message(m, offset)? {
                        next_offsets.insert(m.id.clone(), json!(next));
                    }
                }
                let missing = ids
                    .iter()
                    .filter(|id| !messages.iter().any(|m| m.id == **id))
                    .collect::<Vec<_>>();
                for id in &missing {
                    self.gaps.insert(format!("message_unavailable:{id}"));
                }
                Ok(
                    json!({"messages": self.remember(messages),"unavailable_ids":missing,"next_offsets":next_offsets}),
                )
            }
            "feishu_history" => self.page(args, false),
            "feishu_search" => self.page(args, true),
            "feishu_board_item" => self
                .store
                .board_item_history(
                    &self.run.owner,
                    &self.run.chat_id,
                    args["id"].as_str().context("missing_item_id")?,
                    args["before_revision"].as_i64(),
                    20,
                )?
                .context("board_item_not_found"),
            "feishu_board_items" => {
                let mut items = self.store.board_items(
                    &self.run.owner,
                    &self.run.chat_id,
                    args["cursor"].as_str(),
                    21,
                )?;
                let next = (items.len() > 20).then(|| items[19]["id"].clone());
                items.truncate(20);
                if let Some(state) = args["state"].as_str() {
                    items.retain(|item| item["state"] == state);
                }
                for item in &mut items {
                    if let Some(fields) = item.as_object_mut() {
                        fields.remove("evidence");
                    }
                }
                Ok(json!({"items":items,"next_cursor":next}))
            }
            _ => Err(anyhow!("unknown_tool")),
        }
    }

    fn remember(&mut self, messages: Vec<FeishuEvidence>) -> Vec<FeishuEvidence> {
        let mut shown = Vec::with_capacity(messages.len());
        for m in messages {
            shown.push(evidence::for_model(&m, &self.run.owner));
            self.delivered.insert(m.id.clone(), m);
        }
        shown
    }

    fn exact(&self, ids: &[String], limit: usize) -> Result<Vec<FeishuEvidence>> {
        self.access
            .verify_identity()
            .map_err(|e| anyhow!(evidence::gap(e)))?;
        let records = context::exact(
            self.store,
            self.access,
            &self.run.chat_id,
            ids,
            limit,
            self.run.resumed_at_ms,
        )
        .map_err(|e| anyhow!(evidence::gap(e)))?;
        let mut visible = Vec::new();
        for m in records {
            if evidence::version_visible(&m, self.run.through)
                && (!m.source.withdrawn || m.updated_at > m.created_at)
                || m.source.withdrawn && self.store.board_observed_version(self.run, &m)?
            {
                visible.push(m);
            }
        }
        Ok(visible)
    }

    fn page(&mut self, args: &Value, search: bool) -> Result<Value> {
        self.access
            .verify_identity()
            .map_err(|e| anyhow!(evidence::gap(e)))?;
        let (q, token) = if let Some(cursor) = args["cursor"].as_str() {
            let saved = self.pages.get(cursor).context("unknown_page_cursor")?;
            ensure!(saved.query.search.is_some() == search, "wrong_page_cursor");
            (saved.query.clone(), Some(saved.provider_token.clone()))
        } else {
            let from = args["from"]
                .as_i64()
                .unwrap_or(0)
                .max(self.run.resumed_at_ms.unwrap_or(0) / 1000);
            let until = args["until"]
                .as_i64()
                .unwrap_or(self.run.through)
                .min(self.run.through);
            ensure!(from >= 0 && from <= until, "invalid_time_range");
            let thread = args["thread"].as_str();
            if let Some(thread) = thread {
                ensure!(
                    provider_id(thread, "omt_")
                        && self
                            .delivered
                            .values()
                            .any(|m| m.source.thread_id.as_deref() == Some(thread)),
                    "read_thread_source_first"
                );
            }
            (
                Query {
                    from,
                    until,
                    descending: args["order"] != "asc",
                    thread: thread.map(str::to_owned),
                    search: search.then(|| args["query"].as_str().unwrap_or_default().to_owned()),
                    author: args["author"].as_str().map(str::to_owned),
                },
                None,
            )
        };
        let (messages, next, gaps) = if let Some(query) = &q.search {
            self.search(&q, query, token.as_deref())?
        } else {
            let page = context::read_board_page(
                self.store,
                self.access,
                context::PageQuery {
                    chat: &self.run.chat_id,
                    thread: q.thread.as_deref(),
                    from: q.from,
                    resumed_at_ms: self.run.resumed_at_ms,
                    through: self.run.through,
                    end: Some(q.until),
                    order: if q.descending { "desc" } else { "asc" },
                    size: "20",
                    token: token.as_deref(),
                },
            )
            .map_err(|e| anyhow!(evidence::gap(e)))?;
            (page.messages, page.next, page.gaps)
        };
        ensure!(next.is_none() || next != token, "pagination_gap");
        let next = if let Some(provider_token) = next {
            let id = protocol::new_id();
            let page = PageToken {
                query: q,
                provider_token,
            };
            self.store
                .board_set_checkpoint(self.run, Some(&serde_json::to_string(&page)?))?;
            self.pages.insert(id.clone(), page);
            Some(id)
        } else {
            self.store.board_set_checkpoint(self.run, None)?;
            None
        };
        self.gaps.extend(gaps.iter().cloned());
        Ok(json!({"messages":self.remember(messages),"gaps":gaps,"next_cursor":next}))
    }

    fn search(
        &self,
        q: &Query,
        query: &str,
        token: Option<&str>,
    ) -> Result<(Vec<FeishuEvidence>, Option<String>, BTreeSet<String>)> {
        let mut params = json!({"page_size":"20"});
        if let Some(token) = token {
            params["page_token"] = json!(token);
        }
        let mut filter = json!({"chat_ids":[self.run.chat_id],"time_range":{"start_time":self.store.feishu_iso(q.from)?,"end_time":self.store.feishu_iso(q.until+1)?}});
        if let Some(author) = &q.author {
            ensure!(provider_id(author, "ou_"), "invalid_author");
            filter["from_ids"] = json!([author]);
        }
        let data = self
            .access
            .messages(&[
                "api",
                "POST",
                "/open-apis/im/v1/messages/search",
                "--as",
                "user",
                "--params",
                &params.to_string(),
                "--data",
                &json!({"query":query,"filter":filter}).to_string(),
            ])
            .map_err(|e| anyhow!(evidence::gap(e)))?;
        let more = data["has_more"]
            .as_bool()
            .context("incomplete_search_page")?;
        let rows = match data["items"].as_array() {
            Some(items) => items.as_slice(),
            None if !more && data["items"].is_null() => &[],
            None => return Err(anyhow!("incomplete_search_page")),
        };
        let mut ids = Vec::new();
        for hit in rows {
            let meta = &hit["meta_data"];
            if meta["chat_id"]
                .as_str()
                .is_some_and(|id| id != self.run.chat_id)
            {
                continue;
            }
            ids.push(
                meta["message_id"]
                    .as_str()
                    .filter(|id| provider_id(id, "om_"))
                    .context("incomplete_search_hit")?
                    .to_owned(),
            );
        }
        let mut messages = self.exact(&ids, 1200)?;
        let mut gaps = BTreeSet::new();
        if messages.len() != ids.len() {
            gaps.insert("search_hit_unavailable".to_owned());
        }
        messages.retain(|m| {
            m.created_at >= q.from
                && m.created_at <= q.until
                && q.author
                    .as_ref()
                    .is_none_or(|a| m.source.author_id.as_ref() == Some(a))
        });
        let next = if more {
            Some(
                data["page_token"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 4096)
                    .context("pagination_gap")?
                    .to_owned(),
            )
        } else {
            None
        };
        Ok((messages, next, gaps))
    }
}
