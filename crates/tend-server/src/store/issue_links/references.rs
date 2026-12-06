use crate::main_channels::markdown::parse;
use linkify::{LinkFinder, LinkKind};
use pulldown_cmark::{Event, Tag, TagEnd};
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::LazyLock,
};

// Match the qualifier with its number, giving "GitHub Issue" precedence over "Issue".
static MENTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:(?P<repo>(?-i:[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*))|",
        r"(?-u:\b)(?:(?P<external>(?:gh|github|gitlab)(?:[ \t]+issues?)?|",
        r"prs?|pulls?|pull[ \t]+requests?|mrs?|merge[ \t]+requests?|",
        r"runs?|builds?|steps?|checks?|attempts?|jobs?)|",
        r"(?P<local>tend|issues?))[ \t]+)?(?P<reference>#[1-9][0-9]*)",
    ))
    .unwrap()
});

pub(super) struct Mention {
    range: Range<usize>,
    pub number: i64,
    pub explicit: bool,
}

#[derive(Default)]
pub(super) struct References {
    pub mentions: Vec<Mention>,
    pub shadowed: HashSet<i64>,
    seen: HashSet<i64>,
}

// Only literal spans can be spliced. Decoded entities and soft breaks still
// contribute their visible text to qualifier and token-boundary checks.
#[derive(Default)]
struct TextRun {
    text: String,
    spans: Vec<TextSpan>,
}

struct TextSpan {
    visible: Range<usize>,
    source_start: usize,
    editable: bool,
}

impl TextRun {
    fn push(&mut self, value: &str, source: &str, range: Range<usize>, editable: bool) {
        let start = self.text.len();
        self.text.push_str(value);
        if value == &source[range.clone()] {
            self.spans.push(TextSpan {
                visible: start..self.text.len(),
                source_start: range.start,
                editable,
            });
        }
    }

    fn source_range(&self, visible: Range<usize>) -> Option<(Range<usize>, bool)> {
        let index = self
            .spans
            .partition_point(|span| span.visible.end <= visible.start);
        let span = self.spans.get(index)?;
        if visible.start < span.visible.start || visible.end > span.visible.end {
            return None;
        }
        let start = span.source_start + (visible.start - span.visible.start);
        Some((start..start + visible.len(), span.editable))
    }
}

const PROSE_PUNCT: &[char] = &['。', '，', '、', '；', '！', '？'];

fn raw_url(raw: &str) -> &str {
    let excess = |open, close| {
        raw.matches(close)
            .count()
            .saturating_sub(raw.matches(open).count())
    };
    let mut ascii = excess('(', ')');
    let mut cjk = excess('（', '）');
    raw.trim_end_matches(|c| match c {
        ')' if ascii > 0 => {
            ascii -= 1;
            true
        }
        '）' if cjk > 0 => {
            cjk -= 1;
            true
        }
        _ => PROSE_PUNCT.contains(&c),
    })
}

static ANCHOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^<(/?)a(?:\s|/?>)").unwrap());
static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\s+([^\s=/>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?"#).unwrap()
});

fn list_separator(text: &str) -> bool {
    let sep = text.trim_matches([' ', '\t']);
    if matches!(sep, "" | "," | "，" | "、" | "/") {
        return true;
    }
    let conjunction = sep
        .strip_prefix([',', '，', '、'])
        .unwrap_or(sep)
        .trim_start_matches([' ', '\t']);
    conjunction == "和" || conjunction.eq_ignore_ascii_case("and")
}

// LinkFinder can interpret a dotted repository path (host/group/repo#N)
// as a schemeless URL. Keep the repository qualification for a full match.
fn repo_covers_url(repo: Option<regex::Match<'_>>, end: usize, url: &Range<usize>) -> bool {
    repo.is_some_and(|repo| {
        repo.start() == url.start
            && end == url.end
            && !repo
                .as_str()
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("www."))
    })
}

impl References {
    pub fn scan(source: &str, origin: &str) -> Self {
        let local = format!("{origin}/issues/");
        let mut refs = Self::default();
        let mut finder = LinkFinder::new();
        finder.kinds(&[LinkKind::Url]).url_must_have_scheme(false);
        let mut run = TextRun::default();
        let mut skip_until = 0;
        let mut markdown_link = false;
        let mut html_anchor = false;
        for (event, range) in parse(source).into_offset_iter() {
            if range.start < skip_until {
                continue;
            }
            match event {
                Event::Text(value) => {
                    run.push(&value, source, range, !markdown_link && !html_anchor);
                    continue;
                }
                Event::Start(Tag::Link { dest_url, .. }) => {
                    markdown_link = true;
                    refs.record_url(&dest_url, &local, true);
                    continue;
                }
                Event::End(TagEnd::Link) => {
                    markdown_link = false;
                    continue;
                }
                Event::SoftBreak => {
                    run.text.push(' ');
                    continue;
                }
                Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough)
                | Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough) => continue,
                _ => {}
            }
            if !run.text.is_empty() {
                refs.scan_run(source, &run, &finder, &local);
                run.text.clear();
                run.spans.clear();
            }
            match event {
                Event::Start(Tag::Image { .. } | Tag::CodeBlock(_)) => skip_until = range.end,
                Event::InlineHtml(html) => {
                    if let Some(tag) = ANCHOR.captures(&html) {
                        let opening = tag[1].is_empty();
                        html_anchor = opening && !html.ends_with("/>");
                        if opening
                            && let Some(attr) = ATTRIBUTE
                                .captures_iter(&html)
                                .find(|a| a[1].eq_ignore_ascii_case("href"))
                            && let Some(href) = (2..=4).find_map(|i| attr.get(i))
                        {
                            refs.record_url(href.as_str(), &local, true);
                        }
                    }
                }
                _ => {}
            }
        }
        refs
    }

    fn record_url(&mut self, raw: &str, local: &str, linked: bool) {
        if let Some(path) = raw.strip_prefix(local) {
            if linked
                && let Ok(n) = path
                    .split(['#', '?'])
                    .next()
                    .unwrap()
                    .trim_end_matches('/')
                    .parse()
            {
                self.seen.insert(n);
            }
            return;
        }
        let address = raw.split(['?', '#']).next().unwrap();
        let host_path = match address.split_once("://") {
            Some((scheme, rest))
                if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") =>
            {
                rest
            }
            None if !linked => address, // LinkFinder also recognizes schemeless domains.
            _ => return,
        };
        let Some((_, path)) = host_path.split_once('/') else {
            return;
        };
        let mut segments = path.split('/').peekable();
        while let Some(kind) = segments.next() {
            if matches!(kind, "pull" | "pulls" | "merge_requests" | "issues")
                && let Some(&segment) = segments.peek()
            {
                // A raw IRI can absorb adjacent prose, as in "/pull/66。Tend #66".
                // Recognize the external number while preserving the entire URL span.
                let number = if linked {
                    segment
                } else {
                    segment.split(PROSE_PUNCT).next().unwrap()
                };
                if let Ok(n) = number.parse::<i64>() {
                    self.shadowed.insert(n);
                }
            }
        }
    }

    fn scan_run(&mut self, source: &str, run: &TextRun, finder: &LinkFinder, local: &str) {
        let text = &run.text;
        let urls: Vec<_> = finder
            .links(text)
            .map(|link| {
                let url = raw_url(link.as_str());
                self.record_url(url, local, false);
                link.start()..link.start() + url.len()
            })
            .collect();
        let mut external_end = None;
        for captures in MENTION.captures_iter(text) {
            let token = captures.name("reference").unwrap();
            let repository = captures.name("repo");
            let next_url = urls.partition_point(|url| url.end <= token.start());
            if urls.get(next_url).is_some_and(|url| {
                url.start < token.end() && !repo_covers_url(repository, token.end(), url)
            }) || text
                .as_bytes()
                .get(token.end())
                .is_some_and(|c| c.is_ascii_alphanumeric() || b"_-".contains(c))
            {
                continue;
            }
            let Ok(number) = token.as_str()[1..].parse::<i64>() else {
                continue;
            };
            let before = &text.as_bytes()[..token.start()];
            let chained = external_end.is_some_and(|end| list_separator(&text[end..token.start()]));
            if let Some(repo) = repository {
                if text[..repo.start()].ends_with(['#', '&']) {
                    continue;
                }
            } else if before.last().is_some_and(|c| {
                c.is_ascii_alphanumeric() || b"_-.#!&".contains(c) || (*c == b'/' && !chained)
            }) {
                continue;
            }
            let range = run.source_range(token.range());
            if range.as_ref().is_some_and(|(r, _)| {
                source.as_bytes()[..r.start]
                    .iter()
                    .rev()
                    .take_while(|c| **c == b'\\')
                    .count()
                    % 2
                    == 1
            }) {
                continue;
            }
            let explicit = captures.name("local").is_some();
            if repository.is_some() || captures.name("external").is_some() || (chained && !explicit)
            {
                self.shadowed.insert(number);
                external_end = Some(token.end());
            } else {
                external_end = None;
                if let Some((range, true)) = range {
                    self.mentions.push(Mention {
                        range,
                        number,
                        explicit,
                    });
                }
            }
        }
    }

    pub fn render(mut self, source: &str, origin: &str, titles: &HashMap<i64, String>) -> String {
        use std::fmt::Write;
        let mut result = String::with_capacity(source.len());
        let mut from = 0;
        for Mention { range, number, .. } in self.mentions {
            let Some(title) = titles.get(&number) else {
                continue;
            };
            result.push_str(&source[from..range.start]);
            write!(result, "[#{number}").unwrap();
            if self.seen.insert(number) {
                for word in title.split_whitespace() {
                    result.push(' ');
                    for c in word.chars() {
                        if matches!(
                            c,
                            '\\' | '[' | ']' | '<' | '&' | '*' | '_' | '~' | '|' | '`'
                        ) {
                            result.push('\\');
                        }
                        result.push(c);
                    }
                }
            }
            write!(result, "]({origin}/issues/{number})").unwrap();
            from = range.end;
        }
        result.push_str(&source[from..]);
        result
    }
}
