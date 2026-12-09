//! Resolve references only while preparing a private IM projection.
use anyhow::Result;
use protocol::Message;
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};

mod references;
#[cfg(test)]
mod tests;
use references::References;

pub(super) enum Scope<'a> {
    Issue(&'a str),
    Chat(&'a Message),
}

fn associated_pulls(db: &Connection, scope: Scope<'_>) -> Result<HashSet<i64>> {
    const TREE_PULLS: &str = "SELECT p.number FROM related r
        JOIN issues i ON i.id=r.id JOIN issues tree ON tree.root_issue_id=i.root_issue_id
        JOIN issue_pulls ip ON ip.issue_id=tree.id JOIN pulls p ON p.url=ip.url";
    let query = |sql: &str, args: &[&dyn rusqlite::ToSql]| -> Result<HashSet<i64>> {
        Ok(db
            .prepare_cached(sql)?
            .query_map(args, |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    match scope {
        Scope::Issue(id) => query(&format!("WITH related(id) AS (VALUES (?1)) {TREE_PULLS}"), &[&id]),
        Scope::Chat(m) => query(
            &format!("WITH RECURSIVE exchange(id,seq,reply_to) AS (
                    SELECT id,seq,reply_to FROM chat_messages WHERE id=?1
                    UNION ALL SELECT m.id,m.seq,m.reply_to FROM chat_messages m JOIN exchange e ON m.id=e.reply_to),
                receipts(message,issue_id) AS (
                    SELECT e.id,f.issue_id FROM exchange e JOIN router_chat_feedback f ON f.message_seq=e.seq WHERE f.issue_id IS NOT NULL
                    UNION ALL SELECT e.id,a.issue_id FROM exchange e JOIN attentions a ON a.question_seq=e.seq
                    UNION ALL SELECT e.id,r.issue_id FROM exchange e JOIN issue_report_publications pub ON pub.message_id=e.id
                        JOIN issue_reports r ON r.id=pub.report_id),
                quoted_issue(id) AS (SELECT issue_id FROM receipts WHERE message=(SELECT reply_to FROM exchange WHERE id=?2)),
                issue_exchange AS (SELECT id,seq FROM exchange
                    WHERE id IN (?1,?2) OR NOT EXISTS(SELECT 1 FROM quoted_issue)),
                inputs AS (SELECT r.report_id,r.attention_id,r.external_batch FROM issue_exchange e
                    JOIN router_inputs r ON r.message_seq=e.seq WHERE NOT r.is_request),
                deliveries AS (SELECT d.origin_issue,r.url FROM inputs i
                    JOIN external_route_deliveries d ON d.batch_id=i.external_batch
                    JOIN external_routes r ON r.id=d.route_id),
                related(id) AS (
                    SELECT id FROM quoted_issue
                    UNION SELECT i.id FROM issue_exchange e JOIN issues i ON i.source_seq=e.seq
                    UNION SELECT r.issue_id FROM issue_exchange e JOIN receipts r ON r.message=e.id
                    UNION SELECT r.issue_id FROM inputs i JOIN issue_reports r ON r.id=i.report_id
                    UNION SELECT a.issue_id FROM inputs i JOIN attentions a ON a.id=i.attention_id
                    UNION SELECT origin_issue FROM deliveries)
                {TREE_PULLS} UNION SELECT p.number FROM deliveries d JOIN pulls p ON p.url=d.url
                    UNION SELECT p.number FROM exchange e JOIN external_routes r ON r.message_seq=e.seq
                        JOIN pulls p ON p.url=r.url"),
            &[&m.id, &m.reply_to],
        ),
    }
}

pub(super) fn expand(
    db: &Connection,
    scope: Scope<'_>,
    origin: &str,
    mut text: String,
) -> Result<String> {
    // The Web transcript uses same-origin Issue paths. Native IM renderers
    // accept absolute links only. Resolve just canonical inline Issue paths
    // before interpreting numbered mentions or filtering Markdown links.
    if text.contains("(/issues/") {
        resolve_inline_issue_paths(&mut text, origin);
    }
    if !text.contains('#') {
        return Ok(text);
    }
    let mut refs = References::scan(&text, origin);
    if refs
        .mentions
        .iter()
        .any(|m| !m.explicit && !refs.shadowed.contains(&m.number))
    {
        refs.shadowed.extend(associated_pulls(db, scope)?);
    }
    refs.mentions
        .retain(|m| m.explicit || !refs.shadowed.contains(&m.number));
    if refs.mentions.is_empty() {
        return Ok(text);
    }
    let numbers: HashSet<_> = refs.mentions.iter().map(|m| m.number).collect();
    let titles = db
        .prepare_cached(
            "SELECT n.number,i.title FROM issue_short_numbers n JOIN issues i ON i.id=n.issue_id
         WHERE n.number IN (SELECT value FROM json_each(?))",
        )?
        .query_map(params![serde_json::to_string(&numbers)?], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(refs.render(&text, origin, &titles))
}

fn resolve_inline_issue_paths(text: &mut String, origin: &str) {
    use pulldown_cmark::{Event, LinkType, Tag};

    let mut insertions = Vec::new();
    let mut skip_until = 0;
    for (event, range) in crate::main_channels::markdown::parse(text).into_offset_iter() {
        if range.start < skip_until {
            continue;
        }
        match event {
            Event::Start(Tag::Image { .. }) => skip_until = range.end,
            Event::Start(Tag::Link {
                link_type: LinkType::Inline,
                dest_url,
                ..
            }) => {
                let Some(number) = dest_url.strip_prefix("/issues/") else {
                    continue;
                };
                if number.starts_with('0')
                    || !number.bytes().all(|b| b.is_ascii_digit())
                    || number.parse::<i64>().is_err()
                {
                    continue;
                }
                // Check the actual source before replacing. The parser can
                // decode escapes and entities in the destination.
                let suffix = format!("({dest_url})");
                if text[range.clone()].ends_with(&suffix) {
                    insertions.push(range.end - suffix.len() + 1);
                }
            }
            _ => {}
        }
    }
    for at in insertions.into_iter().rev() {
        text.insert_str(at, origin);
    }
}
