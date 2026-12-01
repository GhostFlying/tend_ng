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

pub(super) fn message(author: &str, text: &str, issue_url: &str) -> String {
    let markdown = markdown::feishu_markdown(text);
    if author.len() + text.len() + issue_url.len() + 2 <= 15_000 {
        let body = markdown
            .as_deref()
            .map_or_else(|| literal(text), markdown::feishu_md_row);
        let content = post(author, &[body, link(issue_url)]);
        if fits(&content) {
            return content;
        }
    }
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
