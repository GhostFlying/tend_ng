use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag};
use std::{collections::BTreeMap, ops::Range};

struct Block {
    span: Range<usize>,
    paragraph: bool,
    indented_code: bool,
}

struct MarkdownSource {
    blocks: Vec<Block>,
    // Source offset of each reference link or image and its winning definition.
    references: Vec<(usize, Range<usize>)>,
}

impl MarkdownSource {
    fn parse(text: &str) -> Self {
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        let mut events = Parser::new_ext(text, options).into_offset_iter();
        let mut blocks = Vec::new();
        let mut references = Vec::new();
        let mut depth = 0;
        while let Some((event, span)) = events.next() {
            if matches!(event, Event::End(_)) {
                depth -= 1;
                continue;
            }
            if let Event::Start(Tag::Link { id, .. } | Tag::Image { id, .. }) = &event
                && !id.is_empty()
                && let Some(definition) = events.reference_definitions().get(id)
            {
                references.push((span.start, definition.span.clone()));
            }
            if depth == 0 {
                blocks.push(Block {
                    span: span.start..span.start + text[span.clone()].trim_end().len(),
                    paragraph: matches!(event, Event::Start(Tag::Paragraph)),
                    indented_code: matches!(
                        event,
                        Event::Start(Tag::CodeBlock(CodeBlockKind::Indented))
                    ),
                });
            }
            if matches!(event, Event::Start(_)) {
                depth += 1;
            }
        }
        // Definitions are source blocks without rendering events. Nested
        // definitions stay inside their enclosing list or quotation.
        let definitions: Vec<_> = events
            .reference_definitions()
            .iter()
            .filter_map(|(_, def)| {
                let span = def.span.clone();
                let next = blocks.partition_point(|b| b.span.end <= span.start);
                if blocks.get(next).is_some_and(|b| b.span.start < span.end) {
                    return None;
                }
                Some(Block {
                    span: span.start..span.start + text[span].trim_end().len(),
                    paragraph: false,
                    indented_code: false,
                })
            })
            .collect();
        blocks.extend(definitions);
        blocks.sort_unstable_by_key(|b| b.span.start);
        Self { blocks, references }
    }

    // A match can span several complete blocks. Gaps between events can
    // also contain shadowed reference definitions omitted by CommonMark.
    // Accept their boundaries only on whole source lines.
    fn echo(&self, text: &str, start: usize, end: usize) -> Option<Range<usize>> {
        let first = self.blocks.partition_point(|b| b.span.end <= start);
        let begin = match self.blocks.get(first) {
            Some(b) if b.span.start <= start => {
                let prefix = &text[b.span.start..start];
                if b.indented_code
                    || !(prefix.is_empty() || b.paragraph && conclusion_caption(prefix))
                {
                    return None;
                }
                b.span.start
            }
            _ if start == 0 || text[..start].ends_with('\n') => start,
            _ => return None,
        };
        let last = self.blocks.partition_point(|b| b.span.end < end);
        match self.blocks.get(last) {
            Some(b) if b.span.start < end => (b.span.end == end).then_some(begin..end),
            _ if text[end..]
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .is_empty() =>
            {
                Some(begin..end)
            }
            _ => None,
        }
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
    let mut needed = BTreeMap::new();
    for (usage, definition) in source.references {
        if !removed(usage) && removed(definition.start) {
            needed.insert(definition.start, definition);
        }
    }
    let mut result = String::new();
    let mut copied = 0;
    for span in echoes {
        result.push_str(&text[copied..span.start]);
        for (_, definition) in needed.range(span.clone()) {
            // Keep the winning definition at its original position relative
            // to any later definition of the same label.
            if !result.is_empty() && !result.ends_with("\n\n") {
                result.push_str("\n\n");
            }
            result.push_str(&text[definition.clone()]);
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
