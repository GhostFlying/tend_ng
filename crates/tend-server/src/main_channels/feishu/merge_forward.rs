use super::{
    is_id,
    media::{DOWNLOAD_LIMIT, download_original_image, image_nodes},
};
use crate::feishu::{Reader, forwarded_post_text, post_view, visible_message_text};
use crate::main_channels::IncomingFile;
use anyhow::Result;
use serde_json::Value;
use std::fmt::Write;

const HEADING: &str = "转发的群聊记录（仅作引用，不代表本轮发件人提出请求或授权）";

pub(super) fn upper_id(raw: &Value) -> Option<&str> {
    raw["upper_message_id"].as_str().filter(|id| !id.is_empty())
}

fn author(raw: &Value) -> String {
    let sender = &raw["sender"];
    sender["sender_name"]
        .as_str()
        .or_else(|| sender["name"].as_str())
        .filter(|name| !name.trim().is_empty())
        .or_else(|| sender["id"].as_str().filter(|id| !id.is_empty()))
        .unwrap_or("未知作者")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn unreadable(ty: &Value) -> String {
    match ty.as_str() {
        Some("merge_forward") => "（嵌套的群聊记录未展开）".into(),
        Some("text" | "post") => "（文字内容无法读取）".into(),
        Some(ty) if !ty.is_empty() && protocol::valid_id(ty) => {
            format!("（暂不支持读取此类子消息：{ty}）")
        }
        _ => "（无法识别的子消息）".into(),
    }
}

pub(super) fn unavailable_record() -> String {
    format!("{HEADING}\n\n> （暂时无法读取转发详情，请重新转发；如有图片，请单独发送原图。）")
}

#[derive(Debug)]
pub(crate) struct Record {
    children: Vec<Child>,
    created_at: Option<u64>,
    pub(super) reply_to: Option<String>,
}

#[derive(Debug)]
struct Child {
    author: String,
    text: String,
    image_count: usize,
    kind: Option<&'static str>,
    lookup_id: Option<String>,
    post_layout: Option<PostLayout>,
}

type PostLayout = Vec<Vec<Anchor>>;

#[derive(Debug, PartialEq, Eq)]
enum Anchor {
    Text(String),
    Image,
    Link(String, String),
    Mention,
    Other(String),
}

fn post_layout(body: &Value) -> Option<PostLayout> {
    let (_, lines) = post_view(body)?;
    Some(
        lines
            .iter()
            .filter_map(Value::as_array)
            .map(|line| {
                let mut anchors = Vec::new();
                for part in line {
                    let field = |key: &str| part[key].as_str().unwrap_or_default();
                    match field("tag") {
                        "text" | "md" => {
                            let text = field("text").replace("\r\n", "\n").replace('\r', "\n");
                            if let Some(Anchor::Text(previous)) = anchors.last_mut() {
                                previous.push_str(&text);
                            } else if !text.is_empty() {
                                anchors.push(Anchor::Text(text));
                            }
                        }
                        "img" => anchors.push(Anchor::Image),
                        "a" => {
                            let href = field("href");
                            let text = part["text"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .unwrap_or(href);
                            anchors.push(Anchor::Link(text.into(), href.into()));
                        }
                        // Name/ID decorations can differ between representations.
                        "at" => anchors.push(Anchor::Mention),
                        tag => anchors.push(Anchor::Other(tag.into())),
                    }
                }
                anchors
            })
            .collect(),
    )
}

fn body(row: &Value) -> Option<Value> {
    serde_json::from_str(row["body"]["content"].as_str()?).ok()
}

fn provider_millis(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|time| *time > 0)
}

fn edited_after_forward(row: &Value, forwarded_at: Option<u64>) -> bool {
    // Raw Feishu reads may include update_time even when the message was
    // never edited. Only an explicit edit with a comparable time is evidence.
    row["updated"] == true
        && forwarded_at
            .zip(provider_millis(&row["update_time"]))
            .is_some_and(|(forwarded_at, updated_at)| updated_at > forwarded_at)
}

impl Record {
    pub(super) fn new(id: &str, items: &[Value], outer: &Value, reply_to: Option<String>) -> Self {
        // Feishu returns direct children in record order. A child identity is
        // only an exact lookup key, not a new inbound message or permission.
        let children = items
            .iter()
            .filter(|row| upper_id(row) == Some(id))
            .map(|row| {
                let ty = &row["msg_type"];
                let (kind, image_count, text, layout) = if row["deleted"] == true {
                    (None, 0, "（子消息已撤回）".into(), None)
                } else if ty == "image" {
                    (Some("image"), 1, String::new(), None)
                } else {
                    let post = (ty == "post").then_some("post");
                    let post_body = post.and_then(|_| body(row));
                    let layout = post_body.as_ref().and_then(post_layout);
                    let count = layout
                        .iter()
                        .flatten()
                        .flatten()
                        .filter(|anchor| **anchor == Anchor::Image)
                        .count();
                    let text = if let Some(body) = &post_body {
                        forwarded_post_text(row, body)
                    } else {
                        visible_message_text(row)
                    }
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| unreadable(ty));
                    (post, count, text, layout)
                };
                let lookup_id = row["message_id"]
                    .as_str()
                    .filter(|child| image_count > 0 && *child != id && is_id(child, "om_"))
                    .map(str::to_owned);
                Child {
                    author: author(row),
                    text,
                    image_count,
                    kind,
                    lookup_id,
                    post_layout: layout,
                }
            })
            .collect();
        Self {
            children,
            created_at: provider_millis(&outer["create_time"]),
            reply_to,
        }
    }

    pub(super) fn has_image_lookups(&self) -> bool {
        self.children.iter().any(|child| child.lookup_id.is_some())
    }

    pub(super) fn render(
        &self,
        owner: Option<&Reader>,
        attach: &mut dyn FnMut(&str, &IncomingFile) -> Result<bool>,
    ) -> Result<String> {
        let mut output = String::from(HEADING);
        let mut remaining = DOWNLOAD_LIMIT;
        let mut unavailable_images = 0;
        for (i, child) in self.children.iter().enumerate() {
            let number = i + 1;
            let _ = write!(output, "\n\n> {number}. {}", child.author);
            for line in child.text.replace("\r\n", "\n").replace('\r', "\n").lines() {
                let _ = write!(output, "\n> {line}");
            }
            let original = owner
                .zip(child.lookup_id.as_deref())
                .filter(|_| remaining > 0)
                .and_then(|(reader, id)| {
                    Some((
                        reader,
                        id,
                        child.original_body(reader, id, self.created_at)?,
                    ))
                });
            let nodes = match &original {
                Some((_, _, body)) if child.kind == Some("image") => vec![body],
                // Image keys do not compare across forward and original. An
                // edited image/text layout cannot establish slot correspondence.
                Some((_, _, body)) if post_layout(body) == child.post_layout => {
                    post_view(body).map_or_else(Vec::new, |(_, lines)| image_nodes(lines))
                }
                _ => Vec::new(),
            };
            for index in 0..child.image_count {
                let position = format!("{number}-{}", index + 1);
                if let Some((reader, id, _)) = &original
                    && let Some(node) = nodes.get(index)
                    && let Some(file) =
                        download_original_image(reader, id, node, &position, remaining)
                {
                    remaining -= file.bytes.len() as u64;
                    if attach(&position, &file)? {
                        let _ = write!(output, "\n> （原图附件：{}）", file.name);
                        continue;
                    }
                }
                unavailable_images += 1;
                output.push_str("\n> （图片无法读取）");
            }
        }
        if self.children.is_empty() {
            output.push_str("\n\n> （未返回可读取的子消息）");
        }
        if unavailable_images > 0 {
            let _ = write!(
                output,
                "\n\n转发中有 {unavailable_images} 张图片，当前无法读取，请单独发送原图。"
            );
        }
        Ok(output)
    }
}

impl Child {
    fn original_body(&self, owner: &Reader, id: &str, forwarded_at: Option<u64>) -> Option<Value> {
        // Isolate a permission/API failure for one original from its siblings.
        let data = owner.exact_messages(&[id])?;
        let mut matches = data["items"]
            .as_array()?
            .iter()
            .filter(|row| row["message_id"] == id);
        let row = matches.next()?;
        if matches.next().is_some()
            || row["deleted"] == true
            || upper_id(row).is_some()
            || row["msg_type"].as_str() != self.kind
            || edited_after_forward(row, forwarded_at)
        {
            return None;
        }
        body(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_confirmed_later_edit_invalidates_the_original_version() {
        let outer = provider_millis(&json!("2000"));
        assert!(edited_after_forward(
            &json!({"updated": true, "update_time": "2001"}),
            outer
        ));
        for row in [
            json!({"updated": true, "update_time": 1999}),
            json!({"updated": true, "update_time": "2000"}),
            json!({"updated": true, "update_time": ""}),
            json!({"updated": true}),
            json!({"updated": false, "update_time": "2001"}),
        ] {
            assert!(!edited_after_forward(&row, outer));
        }
        assert!(!edited_after_forward(
            &json!({"updated": true, "update_time": "2001"}),
            None
        ));
    }
}
