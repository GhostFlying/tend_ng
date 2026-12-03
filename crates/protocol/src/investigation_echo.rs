use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Paragraph,
    IndentedCode,
    Definitions,
    Other,
}

struct Block {
    span: Range<usize>,
    kind: BlockKind,
}

struct MarkdownSource {
    blocks: Vec<Block>,
    // Source offsets of reference uses and their winning definitions.
    references: Vec<(usize, usize)>,
    definitions: BTreeMap<usize, String>,
}

fn push_gap(blocks: &mut Vec<Block>, text: &str, gap: Range<usize>) {
    let raw = &text[gap.clone()];
    if !raw.trim().is_empty() {
        let start = gap.end - raw.trim_start().len();
        blocks.push(Block {
            span: start..gap.start + raw.trim_end().len(),
            kind: BlockKind::Definitions,
        });
    }
}

// Re-emit semantic values on a single Markdown line. Entity-encode syntax
// delimiters and line breaks after the parser has decoded the original.
fn definition_value(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('\\', "&#92;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\r', "&#13;")
        .replace('\n', "&#10;")
}

impl MarkdownSource {
    fn parse(text: &str) -> Self {
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        let mut events = Parser::new_ext(text, options).into_offset_iter();
        let mut blocks = Vec::new();
        let mut references = Vec::new();
        let mut depth = 0;
        let mut previous = 0;
        while let Some((event, span)) = events.next() {
            if matches!(event, Event::End(_)) {
                depth -= 1;
                continue;
            }
            if let Event::Start(Tag::Link { id, .. } | Tag::Image { id, .. }) = &event
                && !id.is_empty()
                && let Some(definition) = events.reference_definitions().get(id)
            {
                references.push((span.start, definition.span.start));
            }
            if depth == 0 {
                push_gap(&mut blocks, text, previous..span.start);
                previous = span.end;
                let kind = match &event {
                    Event::Start(Tag::Paragraph) => BlockKind::Paragraph,
                    Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)) => {
                        BlockKind::IndentedCode
                    }
                    _ => BlockKind::Other,
                };
                blocks.push(Block {
                    span: span.start..span.start + text[span.clone()].trim_end().len(),
                    kind,
                });
            }
            if matches!(event, Event::Start(_)) {
                depth += 1;
            }
        }
        // Invisible gaps include *all* definitions, including shadowed
        // definitions whose spans are absent from reference_definitions().
        push_gap(&mut blocks, text, previous..text.len());
        let definitions = events
            .reference_definitions()
            .iter()
            .map(|(label, def)| {
                let raw = &text[def.span.clone()];
                let standalone = if raw.contains(['\n', '\r']) {
                    // The source of a multiline definition can contain interior
                    // list/quote markers while omitting its first container marker.
                    let mut definition = format!("[{label}]: <{}>", definition_value(&def.dest));
                    if let Some(title) = &def.title {
                        definition.push_str(&format!(" \"{}\"", definition_value(title)));
                    }
                    definition
                } else {
                    raw.to_owned()
                };
                (def.span.start, standalone)
            })
            .collect();
        Self {
            blocks,
            references,
            definitions,
        }
    }

    // Remove complete rendered blocks only. When a match touches part of
    // an invisible gap, leave the entire gap with the surviving Markdown.
    // Cutting it on a line boundary could expose a definition's title.
    fn echo(&self, text: &str, start: usize, end: usize) -> Option<Range<usize>> {
        let first = self.blocks.partition_point(|b| b.span.end <= start);
        let last = self.blocks.partition_point(|b| b.span.end < end);
        let opening = self.blocks.get(first)?;
        let closing = self.blocks.get(last)?;
        if start < opening.span.start || end <= closing.span.start {
            return None;
        }
        let begin = match opening.kind {
            BlockKind::IndentedCode => return None,
            _ if opening.span.start == start => start,
            BlockKind::Paragraph if conclusion_caption(&text[opening.span.start..start]) => {
                opening.span.start
            }
            BlockKind::Definitions => self.blocks.get(first + 1)?.span.start,
            _ => return None,
        };
        let finish = if closing.span.end == end {
            end
        } else if closing.kind == BlockKind::Definitions {
            self.blocks.get(last.checked_sub(1)?)?.span.end
        } else {
            return None;
        };
        (begin < finish).then_some(begin..finish)
    }
}

/// Remove standalone repetitions from a native final while preserving
/// authored evidence and the definitions used by the remaining Markdown.
pub fn remove_conclusion_echo(text: &mut String, body: &str) {
    let body = body.trim();
    if body.is_empty() || !text.contains(body) {
        return;
    }
    let source = MarkdownSource::parse(text);
    let echoes: Vec<_> = text
        .match_indices(body)
        .filter_map(|(start, _)| source.echo(text, start, start + body.len()))
        .collect();
    if echoes.is_empty() {
        return;
    }
    let removed = |offset| {
        let next = echoes.partition_point(|span| span.end <= offset);
        echoes.get(next).is_some_and(|span| span.contains(&offset))
    };
    let mut needed = BTreeSet::new();
    for (usage, definition) in source.references {
        if !removed(usage) && removed(definition) {
            needed.insert(definition);
        }
    }
    let mut result = String::new();
    let mut copied = 0;
    for span in echoes {
        result.push_str(&text[copied..span.start]);
        for definition in needed.range(span.clone()) {
            // Keep the winning definition at its original position relative
            // to any later definition of the same label.
            if !result.is_empty() && !result.ends_with("\n\n") {
                result.push_str("\n\n");
            }
            result.push_str(&source.definitions[definition]);
            if !text[span.end..].starts_with("\n\n") {
                result.push_str("\n\n");
            }
        }
        copied = span.end;
    }
    result.push_str(&text[copied..]);
    // Leading spaces may delimit an indented log.
    *text = result.trim_matches(['\n', '\r']).to_owned();
    if text.trim().is_empty() {
        text.clear();
    }
}

fn conclusion_caption(prefix: &str) -> bool {
    let prefix = prefix.trim();
    let caption = prefix
        .trim_matches('*')
        .trim_end_matches([':', '：'])
        .trim_end()
        .trim_matches('*');
    caption != prefix
        && (matches!(caption, "结论" | "调查结论")
            || caption.eq_ignore_ascii_case("conclusion")
            || caption.eq_ignore_ascii_case("investigation conclusion"))
}

#[test]
fn conclusion_echo_preserves_the_followup_answer() {
    for (body, native, expected) in [
        (
            "Original.",
            "Conclusion: Original.\n\nTwo weeks.",
            "Two weeks.",
        ),
        (
            "Original.",
            "Two weeks. Evidence: Original.",
            "Two weeks. Evidence: Original.",
        ),
        (
            "未确认。",
            "调查结论：未确认。\n\niOS 样本未确认。Android 已确认。",
            "iOS 样本未确认。Android 已确认。",
        ),
        (
            "未确认。",
            "调查结论：未确认。\n\n~~~text\n未确认。\n~~~\n\n> 未确认。\n\n    未确认。\n\n- 未确认。",
            "~~~text\n未确认。\n~~~\n\n> 未确认。\n\n    未确认。\n\n- 未确认。",
        ),
        (
            "First.\n\nSecond.",
            "First.\n\nSecond.\n\nAnswer.",
            "Answer.",
        ),
        ("未确认。", "未确认。\n\n    未确认。", "    未确认。"),
        ("未确认。", "iOS 样本：未确认。", "iOS 样本：未确认。"),
        (
            "1.0",
            "The sample is version 1.0.1",
            "The sample is version 1.0.1",
        ),
        (
            "Yes",
            "Yes\n\nYes is the recorded response.",
            "Yes is the recorded response.",
        ),
    ] {
        let mut text = native.to_owned();
        remove_conclusion_echo(&mut text, body);
        assert_eq!(text, expected);
    }
}

#[test]
fn reference_definitions_follow_the_remaining_links() {
    use pulldown_cmark::LinkType;

    let definitions = r#"[record]: https://example.invalid/a "original""#;
    let body = format!("录屏见 [A][record]。\n\n{definitions}");
    let mut unused = format!("调查结论：{body}\n\n只覆盖两周。");
    remove_conclusion_echo(&mut unused, &body);
    assert_eq!(unused, "只覆盖两周。");

    let answer = "[同期记录][RECORD]、[record][]、![record]。";
    let shadow = "[record]: https://example.invalid/later";
    let mut shared = format!("{body}\n\n{body}\n\n{answer}\n\n{shadow}");
    remove_conclusion_echo(&mut shared, &body);
    assert_eq!(shared, format!("{definitions}\n\n\n\n{answer}\n\n{shadow}"));
    let destinations: Vec<_> = Parser::new(&shared)
        .filter_map(|event| match event {
            Event::Start(
                Tag::Link {
                    link_type,
                    dest_url,
                    ..
                }
                | Tag::Image {
                    link_type,
                    dest_url,
                    ..
                },
            ) => Some((link_type, dest_url.to_string())),
            _ => None,
        })
        .collect();
    assert_eq!(
        destinations,
        [LinkType::Reference, LinkType::Collapsed, LinkType::Shortcut]
            .map(|kind| (kind, "https://example.invalid/a".to_owned()))
    );
}

#[test]
fn multiline_definitions_keep_their_destination_title_and_visibility() {
    let url = "https://example.invalid/a?x=1&y=2";
    let body = "See [A][record].\n\n> [record]:\n> https://example.invalid/a?x=1&amp;y=2\n> 'A &quot;title&quot;'";
    let mut text = format!("Conclusion: {body}\n\nUse [record] again.");
    remove_conclusion_echo(&mut text, body);
    let links: Vec<_> = Parser::new(&text)
        .filter_map(|e| match e {
            Event::Start(Tag::Link {
                dest_url, title, ..
            }) => Some((dest_url.to_string(), title.to_string())),
            _ => None,
        })
        .collect();
    assert_eq!(links, [(url.to_owned(), "A \"title\"".to_owned())]);
    assert!(!text.contains("See [A]"));

    let shorter = "See [A][record].\n\n[record]: /a";
    let mut shadowed = format!("[record]: /b\n\n{shorter}\n  \"旧标题\"\n\nUse [record].");
    remove_conclusion_echo(&mut shadowed, shorter);
    let visible: String = Parser::new(&shadowed)
        .filter_map(|e| match e {
            Event::Text(s) => Some(s.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(visible, "Use record.");
    assert_eq!(
        Parser::new(&shadowed)
            .reference_definitions()
            .get("record")
            .unwrap()
            .dest
            .as_ref(),
        "/b"
    );
}
