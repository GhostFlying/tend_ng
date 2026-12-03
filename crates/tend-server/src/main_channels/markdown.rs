//! Keep the Web transcript as source; render its Markdown in each platform's native message.
use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};
use serde_json::{Value, json};

const LIMIT: usize = 3500; // Reserve room for the per-channel approval instruction.
pub(super) fn parse(text: &str) -> Parser<'_> {
    Parser::new_ext(
        text,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    )
}

pub(super) fn parse_web_url(url: &str) -> Option<url::Url> {
    url::Url::parse(url).ok().filter(|u| {
        matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none()
    })
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn plain(source: &str, links: bool) -> String {
    let mut out = String::new();
    let mut link = None;
    for event in parse(source) {
        match event {
            Event::Text(s) | Event::Code(s) => out.push_str(&s),
            Event::Start(Tag::Link { dest_url, .. })
                if links && parse_web_url(&dest_url).is_some() =>
            {
                link = Some(dest_url)
            }
            Event::End(TagEnd::Link) if link.is_some() => {
                let url = link.take().unwrap();
                if !out.ends_with(url.as_ref()) {
                    out.push_str(&format!(" ({url})"));
                }
            }
            Event::Start(Tag::Item) => out.push_str("• "),
            Event::TaskListMarker(done) => out.push_str(if done { "☑ " } else { "☐ " }),
            Event::End(TagEnd::Paragraph) => out.push_str("\n\n"),
            Event::SoftBreak
            | Event::HardBreak
            | Event::End(
                TagEnd::Item | TagEnd::Heading(_) | TagEnd::CodeBlock | TagEnd::TableRow,
            ) => out.push('\n'),
            Event::End(TagEnd::TableCell) => out.push(' '),
            _ => {}
        }
    }
    out.trim_end_matches('\n').to_owned()
}

// Native rich formats also accept raw HTML, mentions and remote media. Web skips raw
// HTML and shows the alt text for external images; files are delivered separately.
pub(crate) fn channel_source(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut copied = 0;
    for (event, range) in parse(source).into_offset_iter() {
        if range.start < copied {
            continue;
        }
        let replacement = match event {
            Event::Html(_) | Event::InlineHtml(_) => String::new(),
            Event::Start(Tag::Image { .. }) => escape(&plain(&source[range.clone()], false)),
            Event::Start(Tag::Link { ref dest_url, .. }) if parse_web_url(dest_url).is_none() => {
                escape(&plain(&source[range.clone()], false))
            }
            Event::Start(Tag::Link {
                link_type: LinkType::Reference | LinkType::Collapsed | LinkType::Shortcut,
                ref dest_url,
                ..
            }) => format!(
                "[{}](<{}>)",
                escape(&plain(&source[range.clone()], false)),
                dest_url.replace('>', "%3E")
            ),
            _ => continue,
        };
        out.push_str(&source[copied..range.start]);
        out.push_str(&replacement);
        copied = range.end;
    }
    out.push_str(&source[copied..]);
    out
}

fn has_formatting(text: &str) -> bool {
    parse(text).any(|e| {
        matches!(&e, Event::Start(tag) if !matches!(tag, Tag::Paragraph))
            || matches!(e, Event::Code(_) | Event::Rule)
    })
}

pub(super) fn telegram_plain(args: &mut Value, text: &str) {
    args.as_object_mut().unwrap().remove("rich_message");
    args["text"] = json!(plain(text, true));
    args["link_preview_options"] = json!({"is_disabled":true});
}

pub(super) fn telegram_body(args: &mut Value, text: &str) -> &'static str {
    if has_formatting(text) {
        args["rich_message"] = json!({"markdown": text});
        "sendRichMessage"
    } else {
        telegram_plain(args, text);
        "sendMessage"
    }
}

pub(crate) fn feishu_markdown(source: &str) -> Option<String> {
    has_formatting(source)
        .then(|| channel_source(source))
        .filter(|text| !text.trim().is_empty())
}

pub(crate) fn feishu_md_row(text: &str) -> Value {
    json!([{"tag":"md", "text":text}])
}

pub(super) fn feishu_body(text: &str) -> (&'static str, Value) {
    if has_formatting(text) {
        ("post", json!({"zh_cn":{"content":[feishu_md_row(text)]}}))
    } else {
        ("text", json!({"text":plain(text,true)}))
    }
}

fn fit(text: &str, limit: usize) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        units += c.len_utf16();
        if units > limit {
            return i;
        }
    }
    text.len()
}

// Oversized single blocks keep complete inline atoms whenever possible. Never send a
// fragment of a URL or fence as Markdown. Inseparable huge atoms remain readable.
fn split_block(block: &str, parts: &mut Vec<String>) {
    let events = parse(block).into_offset_iter();
    let mut depth = 0usize;
    let mut safe = Vec::new();
    for (event, range) in events {
        match event {
            Event::Start(Tag::CodeBlock(kind)) if depth == 0 => {
                let language = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("").to_owned()
                    }
                    _ => String::new(),
                };
                let mut source = String::new();
                for e in parse(block) {
                    if let Event::Text(s) = e {
                        source.push_str(&s);
                    }
                }
                let longest = source.split(|c| c != '`').map(str::len).max().unwrap_or(0);
                let fence = "`".repeat(longest.max(2) + 1);
                let overhead = 2 * fence.len() + language.len() + 2;
                if overhead < LIMIT / 2 {
                    let mut rest = source.as_str();
                    while !rest.is_empty() {
                        let end = fit(rest, LIMIT - overhead);
                        let end = if end == rest.len() {
                            end
                        } else {
                            rest[..end].rfind('\n').map_or(end, |p| p + 1)
                        };
                        parts.push(format!(
                            "{fence}{language}\n{}\n{fence}",
                            rest[..end].strip_suffix('\n').unwrap_or(&rest[..end])
                        ));
                        rest = &rest[end..];
                    }
                    return;
                }
                break;
            }
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth -= 1;
                if depth <= 1 {
                    safe.push(range.end);
                }
            }
            Event::Text(_) if depth == 1 => {
                // Text source can contain backslash escapes; prefer whitespace.
                safe.extend(
                    block[range.clone()]
                        .char_indices()
                        .filter(|(_, c)| c.is_whitespace())
                        .map(|(i, c)| range.start + i + c.len_utf8()),
                );
                safe.push(range.end);
            }
            Event::Code(_) | Event::SoftBreak | Event::HardBreak if depth == 1 => {
                safe.push(range.end)
            }
            _ => {}
        }
    }
    safe.sort_unstable();
    let mut start = 0;
    while start < block.len() {
        let cap = start + fit(&block[start..], LIMIT);
        let end = if cap == block.len() {
            cap
        } else {
            let split = safe.partition_point(|&p| p <= cap);
            if let Some(&end) = split
                .checked_sub(1)
                .and_then(|i| safe.get(i))
                .filter(|&&p| p > start)
            {
                end
            } else {
                // No balanced boundary within this much text. Render that whole
                // remaining block as readable text, keeping link destinations.
                let display = plain(&block[start..], true);
                let mut rest = display.as_str();
                while !rest.is_empty() {
                    let n = fit(rest, LIMIT / 2);
                    parts.push(escape(&rest[..n]));
                    rest = &rest[n..];
                }
                return;
            }
        };
        if !block[start..end].trim().is_empty() {
            parts.push(block[start..end].to_owned());
        }
        start = end;
    }
}

pub(crate) fn chunks(source: &str) -> Vec<String> {
    split_normalized(&channel_source(source))
}

pub(crate) fn split_normalized(text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return vec![];
    }
    if fit(text, LIMIT) == text.len() {
        return vec![text.to_owned()];
    }
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut pending = String::new();
    let mut previous_end = 0;
    for (event, range) in parse(text).into_offset_iter() {
        match event {
            Event::Start(_) => {
                depth += 1;
                continue;
            }
            Event::End(_) => depth -= 1,
            _ => {}
        }
        if depth != 0 {
            continue;
        }
        let end = range.end;
        let segment = &text[previous_end..end];
        if pending.encode_utf16().count() + segment.encode_utf16().count() > LIMIT {
            if !pending.trim().is_empty() {
                parts.push(std::mem::take(&mut pending));
            }
            let block = segment.trim_start_matches('\n');
            if fit(block, LIMIT) < block.len() {
                split_block(block, &mut parts);
            } else {
                pending.push_str(block);
            }
        } else {
            pending.push_str(segment);
        }
        previous_end = end;
    }
    if !pending.trim().is_empty() {
        parts.push(pending);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_rich_body_and_safe_links() {
        let source = "# 合入 ✅\n\n**完成** *验证* `origin/main`\n\n- [Issue #219](https://example.org/219)\n- ![图片](https://example.org/unregistered.png)\n- [本地](file:///tmp/source)\n\n```rust\nassert!(a < b);\n```";
        let [normalized]: [String; 1] = chunks(source).try_into().unwrap();
        assert!(normalized.contains("**完成** *验证* `origin/main`"));
        assert!(normalized.contains("[Issue #219](https://example.org/219)"));
        assert!(normalized.contains("- 图片\n- 本地"));
        assert!(!normalized.contains("unregistered.png"));
        let mut request = json!({"message_id":42});
        assert_eq!(telegram_body(&mut request, &normalized), "sendRichMessage");
        assert_eq!(request["rich_message"]["markdown"], normalized);
        assert_eq!(request["message_id"], 42);
        let (kind, body) = feishu_body(&normalized);
        assert_eq!(kind, "post");
        assert_eq!(
            body["zh_cn"]["content"][0][0],
            json!({"tag":"md","text":normalized})
        );
        telegram_plain(&mut request, &normalized);
        assert_eq!(request["message_id"], 42);
        assert!(request.get("rich_message").is_none());
        let fallback = request["text"].as_str().unwrap();
        assert!(fallback.contains("Issue #219 (https://example.org/219)"));
        assert!(fallback.contains("完成 验证 origin/main"));
    }

    #[test]
    fn long_unicode_code_and_links_remain_whole_per_part() {
        let line = "  println!(\"中文🙂` & <>\");\n";
        let code = line.repeat(500);
        let blocks = chunks(&format!("正文\n\n```rust\n{code}```"));
        assert_eq!(blocks[0].trim(), "正文");
        let recovered: String = blocks[1..]
            .iter()
            .map(|b| {
                assert!(b.starts_with("```rust\n") && b.ends_with("\n```"));
                assert!(b.encode_utf16().count() <= LIMIT);
                parse(b)
                    .filter_map(|e| {
                        if let Event::Text(s) = e {
                            Some(s.to_string())
                        } else {
                            None
                        }
                    })
                    .collect::<String>()
            })
            .collect();
        assert_eq!(recovered, code);

        let atom = " [中文🙂链接](https://example.org/path?a=1&b=2)";
        let source = atom.repeat(150);
        let parts = chunks(source.trim());
        assert!(parts.len() > 1);
        assert_eq!(
            parts
                .iter()
                .map(|s| parse(s)
                    .filter(|e| matches!(e, Event::Start(Tag::Link { .. })))
                    .count())
                .sum::<usize>(),
            150
        );
    }

    #[test]
    fn ordinary_text_keeps_paragraphs_and_literal_punctuation() {
        let source = "你 · 来自 Web\nhello_world & 1 < 2\n\n下一段🙂";
        let mut args = json!({});
        assert_eq!(telegram_body(&mut args, source), "sendMessage");
        assert_eq!(args["text"], source);
        assert_eq!(feishu_body(source), ("text", json!({"text":source})));
    }
}
