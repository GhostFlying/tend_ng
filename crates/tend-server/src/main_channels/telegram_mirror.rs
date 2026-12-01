//! Telegram user mirrors quote the user's own words. Keep literal text between
//! Markdown links, including whitespace and HTML-like input.
use linkify::{LinkFinder, LinkKind};
use pulldown_cmark::{Event, Tag, TagEnd};
use serde_json::{Value, json};
use std::ops::Range;

use super::markdown::{parse, parse_web_url};

const TEXT_LIMIT: usize = 4096;
// Telegram keeps at most 100 user-defined entities. Two belong to the
// speaker line and the quotation; each named link needs its own destination.
const LINKS_PER_BUBBLE: usize = 98;

struct Link {
    bytes: Range<usize>,
    url: String,
}

// TDLib rejects text_link for single-label hosts and port zero. Leave
// unsupported addresses in the quoted source rather than rejecting the bubble.
fn telegram_url(source: &str) -> Option<url::Url> {
    parse_web_url(source).filter(|url| {
        url.port() != Some(0)
            && url.host().is_some_and(|host| match host {
                url::Host::Domain(domain) => domain.contains('.'),
                _ => true,
            })
    })
}

fn linked_body(source: &str) -> (String, Vec<Link>) {
    let mut body = String::new();
    let mut links = Vec::new();
    let mut finder = LinkFinder::new();
    finder.kinds(&[LinkKind::Url]);
    let literal = |body: &mut String, links: &mut Vec<Link>, text: &str| {
        let start = body.len();
        for link in finder.links(text) {
            let Some(url) = telegram_url(link.as_str()) else {
                continue;
            };
            links.push(Link {
                bytes: start + link.start()..start + link.end(),
                url: url.into(),
            });
        }
        body.push_str(text);
    };
    let mut copied = 0;
    let mut parser = parse(source).into_offset_iter();
    while let Some((event, range)) = parser.next() {
        let Event::Start(Tag::Link { dest_url, .. }) = event else {
            continue;
        };
        let Some(url) = telegram_url(&dest_url) else {
            continue;
        };
        let mut label = String::new();
        for (event, _) in parser.by_ref() {
            match event {
                Event::End(TagEnd::Link) => break,
                Event::Text(s) | Event::Code(s) | Event::InlineHtml(s) => label.push_str(&s),
                Event::SoftBreak | Event::HardBreak => label.push('\n'),
                _ => {}
            }
        }
        literal(&mut body, &mut links, &source[copied..range.start]);
        let start = body.len();
        body.push_str(if label.is_empty() { &dest_url } else { &label });
        links.push(Link {
            bytes: start..body.len(),
            url: url.into(),
        });
        copied = range.end;
    }
    literal(&mut body, &mut links, &source[copied..]);
    (body, links)
}

pub(crate) fn chunks(header: &str, source: &str, error: Option<&str>) -> Vec<(String, Vec<Value>)> {
    let (body, links) = linked_body(source);
    let capacity = TEXT_LIMIT - header.chars().count() - 1;
    let expand = body.lines().count() > 3 || body.chars().count() > 240;
    let mut result = Vec::new();
    let mut start = 0;
    loop {
        let rest = &body[start..];
        let mut end = rest
            .char_indices()
            .nth(capacity)
            .map_or(body.len(), |(i, _)| start + i);
        let first = links.partition_point(|l| l.bytes.end <= start);
        if let Some(extra) = links.get(first + LINKS_PER_BUBBLE) {
            end = end.min(extra.bytes.start);
        }
        // Keep ordinary links whole. A label larger than one bubble gets the
        // same complete destination on every visible fragment.
        let next = links.partition_point(|l| l.bytes.end <= end);
        if let Some(link) = links.get(next)
            && start < link.bytes.start
            && link.bytes.start < end
        {
            end = link.bytes.start;
        }
        let part = &body[start..end];
        let mut text = header.to_owned();
        let mut entities =
            vec![json!({"type":"bold","offset":0,"length":header.encode_utf16().count()})];
        if !part.is_empty() {
            text.push('\n');
            let mut offset = text.encode_utf16().count();
            entities.push(
                json!({"type":if expand { "expandable_blockquote" } else { "blockquote" },
                "offset":offset,"length":part.encode_utf16().count()}),
            );
            text.push_str(part);
            let mut pos = start;
            for link in links[first..].iter().take_while(|l| l.bytes.start < end) {
                let left = link.bytes.start.max(start);
                let right = link.bytes.end.min(end);
                offset += body[pos..left].encode_utf16().count();
                let length = body[left..right].encode_utf16().count();
                entities.push(
                    json!({"type":"text_link","offset":offset,"length":length,"url":link.url}),
                );
                offset += length;
                pos = right;
            }
        }
        if start == 0
            && let Some(error) = error
        {
            // A later failure edits only the first receipt. Preserve the
            // original chunk boundaries even when its body filled the bubble.
            text = text.replacen('·', "⚠", 1);
            if text.chars().count() + 1 + error.chars().count() <= TEXT_LIMIT {
                text.push('\n');
                text.push_str(error);
            }
        }
        result.push((text, entities));
        if end == body.len() {
            break;
        }
        start = end;
    }
    result
}
