use super::super::issue_group_provider::{POST_REQUEST_LIMIT, post_body};
use crate::main_channels::markdown;
use serde_json::{Value, json};

pub(super) fn post(title: &str, rows: &[Value]) -> String {
    json!({"zh_cn": {"title":title, "content":rows}}).to_string()
}

pub(super) fn literal(text: &str) -> Value {
    // This is a structured post node, not a text-message markup string.
    json!([{"tag":"text", "text":text, "un_escape":false}])
}

pub(super) fn link(url: &str) -> Value {
    json!([{"tag":"a", "text":url, "href":url}])
}

pub(super) fn fits(content: &str) -> bool {
    // Match the send guard even with the longest valid group ID.
    post_body(&"x".repeat(128), &"f".repeat(48), content)
        .to_string()
        .len()
        < POST_REQUEST_LIMIT
}

pub(super) fn history_link(url: String, label: &str) -> Value {
    json!([{"tag":"a","text":label,"href":url}])
}

pub(super) fn fits_with_history_link(content: &str, issue_url: &str) -> bool {
    // Reserve the same footer in both modes when deciding segment boundaries.
    let row = history_link(
        format!("{issue_url}?delivery={}-{}", "f".repeat(32), i64::MAX),
        "部署者 · 查看原记录",
    );
    let reserve = serde_json::to_string(&row.to_string()).unwrap().len() + 1;
    post_body(&"x".repeat(128), &"f".repeat(48), content)
        .to_string()
        .len()
        + reserve
        < POST_REQUEST_LIMIT
}

pub(super) fn full_message(author: &str, text: &str, issue_url: &str) -> Option<String> {
    whole_message(author, text, issue_url, true)
}

fn whole_message(author: &str, text: &str, issue_url: &str, reserve: bool) -> Option<String> {
    if author.len() + text.len() + issue_url.len() + 2 > 15_000 {
        return None;
    }
    let markdown = markdown::feishu_markdown(text);
    let body = markdown
        .as_deref()
        .map_or_else(|| literal(text), markdown::feishu_md_row);
    let content = post(author, &[body, link(issue_url)]);
    (if reserve {
        fits_with_history_link(&content, issue_url)
    } else {
        fits(&content)
    })
    .then_some(content)
}

pub(super) fn legacy_message(author: &str, text: &str, issue_url: &str) -> String {
    if let Some(content) = whole_message(author, text, issue_url, false) {
        return content;
    }
    let markdown = markdown::feishu_markdown(text);
    // An ordinary reply has a single receipt. Keep a readable preview and its exact anchor.
    let preview = match markdown {
        Some(source) => markdown::feishu_md_row(
            &markdown::split_normalized(&source)
                .into_iter()
                .next()
                .unwrap_or_default(),
        ),
        None => literal(&text.chars().take(3000).collect::<String>()),
    };
    post(author, &[preview, literal("…"), link(issue_url)])
}

pub(super) fn message_parts(author: &str, text: &str, issue_url: &str) -> Vec<String> {
    if let Some(one) = full_message(author, text, issue_url) {
        return vec![one];
    }
    let rows = super::report::body_rows(text, markdown::feishu_markdown(text));
    let total = rows.len();
    rows.into_iter()
        .enumerate()
        .map(|(i, row)| {
            post(
                &format!("{author} · {}/{total}", i + 1),
                &[row, link(issue_url)],
            )
        })
        .collect()
}
