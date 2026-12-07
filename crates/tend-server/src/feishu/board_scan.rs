use super::{
    Access, CardContent, DAY, FeishuMessage, OVERLAP, Reader, SCAN_INTERVAL, ScanError, ScanResult,
    Store, now, page_rows, parse_message, people, provider_id, rows, sender_open_id,
};
use crate::store::feishu::board_scan::{PEER_DM_SCOPE, ScanPage};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::Instant,
};

mod peer_dm;

// Feishu returns user_count as a decimal string. Missing or unavailable
// membership leaves explicit mentions available and suspends ordinary work.
pub(super) fn refresh_group(
    store: &mut Store,
    reader: &Reader,
    chat: &str,
) -> Result<bool, ScanError> {
    // Serialize membership samples from the scanner and the claim worker so
    // a slower, earlier response cannot overwrite a newer crossing.
    static MEMBERSHIP: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _sample = MEMBERSHIP.lock().map_err(|_| ScanError::Storage)?;
    let chats = [chat];
    let access = Access {
        metadata_only: true,
        scan_chats: Some((store, &chats)),
        ..reader.access()
    };
    let data = access
        .messages(&["im", "chats", "get", "--as", "user", "--chat-id", chat])
        .unwrap_or_default();
    let count = {
        let value = &data["user_count"];
        value
            .as_i64()
            .or_else(|| value.as_str()?.parse().ok())
            .filter(|n| *n > 0)
    };
    let name = data["name"]
        .as_str()
        .filter(|n| !n.is_empty())
        .unwrap_or_default();
    let _guard = super::lock_rules(&reader.gate).map_err(|_| ScanError::Storage)?;
    let owner = &reader.owner_open_id;
    let small = store
        .board_group_info(owner, chat, name, count)
        .map_err(|_| ScanError::Storage)?;
    let rule = store
        .feishu_chat_rule(owner, chat)
        .map_err(|_| ScanError::Storage)?;
    Ok(small && !rule.blocked)
}

// Each pass gets one page per source. A busy group cannot hold another group's
// first @ behind all of its pages. Fixed windows and tokens survive restarts.
pub(super) fn scan(
    store: &mut Store,
    reader: &Reader,
    end: i64,
    requested: bool,
) -> ScanResult<()> {
    let access = reader.access();
    let owner = access.owner();
    store
        .feishu_scan_phase(owner, "running", None)
        .map_err(|_| ScanError::Storage)?;
    access.verify_identity()?;
    let start = store.board_cutover().map_err(|_| ScanError::Storage)?;
    let checkpoint = store
        .feishu_checkpoint(owner)
        .map_err(|_| ScanError::Storage)?;
    if checkpoint.is_some_and(|t| t.max(start) < end - 3 * DAY) {
        store
            .feishu_scan_phase(owner, "catching_up", None)
            .map_err(|_| ScanError::Storage)?;
    }
    let (peer_start, peer_checkpoint) = store
        .peer_dm_scan_position(owner)
        .map_err(|_| ScanError::Storage)?;
    let mut scopes = VecDeque::from([
        (String::new(), start, checkpoint.unwrap_or(start)),
        (PEER_DM_SCOPE.to_owned(), peer_start, peer_checkpoint),
    ]);
    for watch in store.board_watches(owner).map_err(|_| ScanError::Storage)? {
        scopes.push_back((
            watch.chat_id,
            start.max(watch.observe_from),
            watch.scanned_at,
        ));
    }
    let scan_sample = store.name_sample().map_err(|_| ScanError::Storage)?;
    let mut measured = HashSet::new();
    let mut last_discovery = Instant::now();
    let mut discovery_end = end;
    while let Some((scope, observed_from, checkpoint)) = scopes.pop_front() {
        // Keep the normal @ discovery cadence during a long watched-group catch-up.
        if scope.is_empty() {
            last_discovery = Instant::now();
        } else if last_discovery.elapsed() >= SCAN_INTERVAL
            && !scopes.iter().any(|(s, _, _)| s.is_empty())
        {
            discovery_end = now();
            let global = store
                .feishu_checkpoint(owner)
                .map_err(|_| ScanError::Storage)?;
            scopes.push_front((String::new(), start, global.unwrap_or(start)));
        }
        let target = if scope.is_empty() { discovery_end } else { end };
        let mut floor = observed_from;
        if !scope.is_empty() && scope != PEER_DM_SCOPE {
            let rule = store
                .feishu_chat_rule(owner, &scope)
                .map_err(|_| ScanError::Storage)?;
            if rule.explicitly_blocked {
                continue;
            }
            if measured.insert(scope.clone()) {
                refresh_group(store, reader, &scope)?;
            }
            if !store
                .board_scannable(owner, &scope)
                .map_err(|_| ScanError::Storage)?
            {
                continue;
            }
            if let Some(ms) = rule.observe_from_ms {
                floor = floor.max(ms / 1000);
            }
        }
        let through = target.min(checkpoint.max(floor).saturating_add(DAY));
        let page = store
            .board_scan_page(
                owner,
                &scope,
                floor,
                floor.max(checkpoint.saturating_sub(OVERLAP)),
                through,
            )
            .map_err(|_| ScanError::Storage)?;
        if page.retry_at > now() && !requested {
            if scope.is_empty() {
                store
                    .feishu_scan_phase(owner, "failed", None)
                    .map_err(|_| ScanError::Storage)?;
            }
            continue;
        }
        let outcome = if scope == PEER_DM_SCOPE {
            peer_dm::read_and_record(store, &access, &page)
        } else {
            read_and_record(store, &access, &scope, &page, &mut measured, scan_sample)
        };
        match outcome {
            Ok(Some((stage, token))) => {
                if store
                    .board_scan_next_page(owner, &scope, &stage, &token)
                    .is_ok()
                {
                    scopes.push_back((scope, observed_from, checkpoint));
                } else {
                    fail(store, owner, &scope, ScanError::Coverage)?;
                }
            }
            Ok(None) => {
                store
                    .board_scan_finish(owner, &scope, page.through, now(), page.through >= target)
                    .map_err(|_| ScanError::Storage)?;
                if page.through < target {
                    scopes.push_back((scope, observed_from, page.through));
                }
            }
            Err(error) => {
                fail(store, owner, &scope, error)?;
            }
        }
    }
    retry_unresolved(store, &access, &mut measured, scan_sample)?;
    recheck_evidence(store, &access, scan_sample)?;
    Ok(())
}

fn fail(store: &mut Store, owner: &str, scope: &str, error: ScanError) -> ScanResult<()> {
    store
        .board_scan_failure(owner, scope, error.category(), now())
        .map_err(|_| ScanError::Storage)?;
    if scope.is_empty() {
        store
            .feishu_scan_phase(owner, "failed", Some(error.category()))
            .map_err(|_| ScanError::Storage)?;
    }
    Ok(())
}

fn page_data<'a>(response: &'a Value, token: &str) -> ScanResult<(&'a [Value], Option<&'a str>)> {
    if response["notice"].as_str().is_some_and(|s| !s.is_empty()) {
        return Err(ScanError::Coverage);
    }
    let (rows, next) = page_rows(response, token).map_err(|_| ScanError::Coverage)?;
    if next.is_some_and(|s| s.len() > 4096) {
        return Err(ScanError::Coverage);
    }
    Ok((rows, next))
}

fn read_and_record(
    store: &mut Store,
    access: &Access<'_>,
    scope: &str,
    page: &ScanPage,
    measured: &mut HashSet<String>,
    scan_sample: i64,
) -> ScanResult<Option<(String, String)>> {
    let (mut messages, next) = {
        let scoped_chats = [scope];
        let scoped = Access {
            scan_chats: (!scope.is_empty()).then_some((store, scoped_chats.as_slice())),
            ..access.reader.access()
        };

        let mut params = json!({"page_size":50});
        if !page.token.is_empty() {
            params["page_token"] = json!(page.token);
        }
        if page.stage == "history" {
            params["container_id_type"] = json!("chat");
            params["container_id"] = json!(scope);
            params["sort_type"] = json!("ByCreateTimeAsc");
            params["start_time"] = json!(page.start.to_string());
            params["end_time"] = json!(page.through.saturating_add(1).to_string());
            params["with_sender_name"] = json!(true);
            params["only_thread_root_messages"] = json!(false);
            let response = scoped.message_api("/open-apis/im/v1/messages", params)?;
            let (rows, next) = page_data(&response, &page.token)?;
            let parsed = rows
                .iter()
                .map(|raw| parse(store, access, raw, Some(scope)))
                .collect::<ScanResult<Vec<_>>>()?;
            // Feishu chat history may omit replies inside old threads. The group-scoped
            // search below covers these rows and late search results are caught by overlap.
            let next = next.map_or_else(
                || ("search".into(), String::new()),
                |t| ("history".into(), t.into()),
            );
            (parsed, Some(next))
        } else {
            params["page_size"] = json!("50");
            let iso = |s| store.feishu_iso(s).map_err(|_| ScanError::Storage);
            let mut filter = json!({"time_range":{"start_time":iso(page.start)?,"end_time":iso(page.through.saturating_add(1))?}});
            if scope.is_empty() {
                filter["is_at_me"] = json!(true);
            } else {
                filter["chat_ids"] = json!([scope]);
            }
            let body = json!({"query":"","filter":filter});
            let response = scoped.messages(&[
                "api",
                "POST",
                "/open-apis/im/v1/messages/search",
                "--as",
                "user",
                "--params",
                &params.to_string(),
                "--data",
                &body.to_string(),
            ])?;
            let (hits, next) = page_data(&response, &page.token)?;
            let mut ids = HashMap::new();
            for hit in hits {
                let meta = &hit["meta_data"];
                let chat = meta["chat_id"]
                    .as_str()
                    .filter(|id| protocol::valid_feishu_chat_id(id));
                if !scope.is_empty() && chat.is_some_and(|c| c != scope) {
                    return Err(ScanError::Coverage);
                }
                if let Some(chat) = chat {
                    let rule = store
                        .feishu_chat_rule(access.owner(), chat)
                        .map_err(|_| ScanError::Storage)?;
                    if rule.explicitly_blocked {
                        continue;
                    }
                    if rule.blocked {
                        if measured.insert(chat.to_owned()) {
                            refresh_group(store, access.reader, chat)?;
                        }
                        if store
                            .feishu_chat_rule(access.owner(), chat)
                            .map_err(|_| ScanError::Storage)?
                            .blocked
                        {
                            continue;
                        }
                    }
                }
                let id = meta["message_id"]
                    .as_str()
                    .filter(|id| provider_id(id, "om_"))
                    .ok_or(ScanError::Coverage)?;
                ids.insert(id, chat.or_else(|| (!scope.is_empty()).then_some(scope)));
            }
            let (parsed, complete) = hydrate(store, access, ids)?;
            if !complete {
                return Err(ScanError::Coverage);
            }
            (parsed, next.map(|t| ("search".into(), t.into())))
        }
    };
    messages.sort_by(|a, b| {
        (a.evidence.created_at, &a.evidence.id).cmp(&(b.evidence.created_at, &b.evidence.id))
    });
    for m in &mut messages {
        if !(page.start..=page.through).contains(&m.evidence.created_at) {
            continue;
        }
        if m.direct_mention && measured.insert(m.chat_id.clone()) {
            refresh_group(store, access.reader, &m.chat_id)?;
        }
        record(store, access, m, m.direct_mention, scan_sample)?;
    }
    Ok(next)
}

fn record(
    store: &mut Store,
    access: &Access<'_>,
    m: &FeishuMessage,
    mention: bool,
    scan_sample: i64,
) -> ScanResult<()> {
    // A name embedded in a message can retire the run, just like a chat metadata sample.
    let _guard = super::lock_rules(&access.reader.gate).map_err(|_| ScanError::Storage)?;
    store
        .board_observe_message(
            access.owner(),
            &m.chat_id,
            &m.chat_name,
            &m.evidence,
            if mention {
                crate::store::feishu_board::Observation::Mention
            } else {
                crate::store::feishu_board::Observation::Tracked
            },
            now(),
            scan_sample,
        )
        .map_err(|_| ScanError::Storage)
}

fn parse(
    store: &Store,
    access: &Access<'_>,
    raw: &Value,
    expected: Option<&str>,
) -> ScanResult<FeishuMessage> {
    if expected
        .zip(raw["chat_id"].as_str())
        .is_some_and(|(a, b)| a != b)
    {
        return Err(ScanError::Coverage);
    }
    let direct = raw["deleted"] != true && people(raw).iter().any(|p| p.id == access.owner());
    if direct && sender_open_id(raw).is_none() {
        return Err(ScanError::Coverage);
    }
    let mut m = parse_message(store, raw, expected)?;
    m.direct_mention = direct && sender_open_id(raw) != Some(access.owner());
    Ok(m)
}

fn hydrate(
    store: &Store,
    access: &Access<'_>,
    mut ids: HashMap<&str, Option<&str>>,
) -> ScanResult<(Vec<FeishuMessage>, bool)> {
    if ids.is_empty() {
        return Ok((Vec::new(), true));
    }
    let mut ordered: Vec<_> = ids.keys().copied().collect();
    ordered.sort_unstable();
    let chats = ids
        .values()
        .filter_map(|chat| *chat)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let scoped = Access {
        scan_chats: Some((store, &chats)),
        ..access.reader.access()
    };
    let response = scoped.mget(&ordered, CardContent::Visible)?;
    let mut result = Vec::new();
    for raw in rows(&response)? {
        let id = raw["message_id"].as_str().ok_or(ScanError::Coverage)?;
        let chat = ids.remove(id).ok_or(ScanError::Coverage)?;
        result.push(parse(store, access, raw, chat)?);
    }
    Ok((result, ids.is_empty()))
}

fn retry_unresolved(
    store: &mut Store,
    access: &Access<'_>,
    measured: &mut HashSet<String>,
    scan_sample: i64,
) -> ScanResult<()> {
    let owner = access.owner();
    let mut groups = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (chat, id) in store
        .due_unresolved_mentions(owner, now())
        .map_err(|_| ScanError::Storage)?
    {
        groups.entry(chat).or_default().push(id);
    }
    for (chat, ids) in groups {
        let rule = store
            .feishu_chat_rule(owner, &chat)
            .map_err(|_| ScanError::Storage)?;
        if rule.explicitly_blocked {
            continue;
        }
        if measured.insert(chat.clone()) {
            refresh_group(store, access.reader, &chat)?;
        }
        if store
            .feishu_chat_rule(owner, &chat)
            .map_err(|_| ScanError::Storage)?
            .blocked
        {
            continue;
        }
        let expected = ids
            .iter()
            .map(|id| (id.as_str(), Some(chat.as_str())))
            .collect();
        match hydrate(store, access, expected) {
            Ok((messages, _)) => {
                for m in messages {
                    record(store, access, &m, m.direct_mention, scan_sample)?;
                }
            }
            Err(ScanError::Storage) => return Err(ScanError::Storage),
            Err(_) => continue,
        }
    }
    Ok(())
}

fn recheck_evidence(store: &mut Store, access: &Access<'_>, scan_sample: i64) -> ScanResult<()> {
    let owner = access.owner();
    let (chat, id) = store
        .evidence_scan_cursor(owner)
        .map_err(|_| ScanError::Storage)?;
    let mut pending = store
        .board_evidence_page(owner, &chat, &id, 50)
        .map_err(|_| ScanError::Storage)?;
    if pending.is_empty() && !chat.is_empty() {
        pending = store
            .board_evidence_page(owner, "", "", 50)
            .map_err(|_| ScanError::Storage)?;
    }
    if pending.is_empty() {
        return Ok(());
    }
    // A temporarily unavailable message or group must not starve later evidence.
    let mut grouped: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
    for (chat, id) in &pending {
        grouped.entry(chat).or_default().push(id);
    }
    for (chat, ids) in grouped {
        if store
            .feishu_chat_rule(owner, chat)
            .map_err(|_| ScanError::Storage)?
            .blocked
        {
            continue;
        }
        let expected = ids.iter().map(|id| (*id, Some(chat))).collect();
        let (messages, gap) = match hydrate(store, access, expected) {
            Ok((messages, complete)) => (messages, (!complete).then_some(ScanError::Coverage)),
            Err(error) => (Vec::new(), Some(error)),
        };
        let observed: std::collections::HashSet<_> =
            messages.iter().map(|m| m.evidence.id.as_str()).collect();
        store
            .board_evidence_scan_result(owner, chat, &ids, &observed, gap.map(ScanError::category))
            .map_err(|_| ScanError::Storage)?;
        for message in messages {
            record(store, access, &message, false, scan_sample)?;
        }
    }
    let (chat, id) = pending.last().ok_or(ScanError::Storage)?;
    store
        .set_evidence_scan_cursor(owner, chat, id)
        .map_err(|_| ScanError::Storage)
}
