use anyhow::Result;
use icu_properties::{
    CodePointMapData, CodePointSetData,
    props::{ExtendedPictographic, GraphemeClusterBreak as Gcb, IndicConjunctBreak as Incb},
};
use protocol::PullProvider;
use rusqlite::params;

pub(crate) struct GroupStatus {
    pub number: i64,
    pub title: String,
    pub closed: bool,
    pub completion_run: Option<String>,
    prefix: &'static str,
    summary: Option<&'static str>,
    pulls: Vec<(PullProvider, i64)>,
}

impl GroupStatus {
    pub fn title(&self, limit: usize) -> String {
        format_status_title(self.prefix, self.number, &self.title, &self.pulls, limit)
    }

    pub fn title_before_completion(&self, limit: usize) -> String {
        format_status_title("", self.number, &self.title, &self.pulls, limit)
    }

    pub fn navigation_entry(&self, origin: &str) -> String {
        format!(
            "Tend #{} · {}\n{origin}/issues/{}",
            self.number, self.title, self.number
        )
    }

    pub fn telegram_navigation(&self, origin: &str) -> String {
        let mut text = self.navigation_entry(origin);
        if let Some(summary) = self.summary {
            text.push('\n');
            text.push_str(summary);
        }
        text
    }
}

fn format_status_title(
    status: &str,
    number: i64,
    title: &str,
    pulls: &[(PullProvider, i64)],
    limit: usize,
) -> String {
    let prefix = format!("{status}#{number}");
    let suffix = " · Tend";
    let Some(budget) = limit.checked_sub(prefix.chars().count() + suffix.chars().count()) else {
        // Neither caller uses a limit this small. Keep the issue anchor first.
        return prefix.chars().chain(suffix.chars()).take(limit).collect();
    };
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let has_title = !title.is_empty() && budget > 1;
    let budget = budget - usize::from(has_title);
    if !has_title {
        let pulls = format_pull_segment(pulls, budget);
        return format!("{prefix}{pulls}{suffix}");
    }
    let chars: Vec<_> = title.chars().collect();
    let min_title = budget.min(chars.len()).min(10);
    let pull_segment = format_pull_segment(pulls, budget - min_title);
    let budget = budget - pull_segment.chars().count();
    if chars.len() <= budget {
        return format!("{prefix} {title}{pull_segment}{suffix}");
    }
    let left = (0..=budget / 2)
        .rfind(|&i| grapheme_boundary(&chars, i))
        .unwrap_or(0);
    // Spend any space freed by the left cut on whole clusters at the end.
    let right = (chars.len() - (budget - left - 1)..chars.len())
        .find(|&i| grapheme_boundary(&chars, i))
        .unwrap_or(chars.len());
    format!(
        "{prefix} {}…{}{pull_segment}{suffix}",
        chars[..left].iter().collect::<String>(),
        chars[right..].iter().collect::<String>()
    )
}

// Default extended grapheme boundary rules (UAX #29). Use the already-locked
// Unicode property data, and only test candidate cuts in the scalar budget.
fn grapheme_boundary(chars: &[char], at: usize) -> bool {
    if at == 0 || at == chars.len() {
        return true;
    }
    let gcb = CodePointMapData::<Gcb>::new();
    let (left, right) = (gcb.get(chars[at - 1]), gcb.get(chars[at]));
    match (left, right) {
        (Gcb::CR, Gcb::LF) => return false,
        (Gcb::Control | Gcb::CR | Gcb::LF, _) | (_, Gcb::Control | Gcb::CR | Gcb::LF) => {
            return true;
        }
        (Gcb::L, Gcb::L | Gcb::V | Gcb::LV | Gcb::LVT)
        | (Gcb::LV | Gcb::V, Gcb::V | Gcb::T)
        | (Gcb::LVT | Gcb::T, Gcb::T)
        | (_, Gcb::Extend | Gcb::ZWJ | Gcb::SpacingMark)
        | (Gcb::Prepend, _) => return false,
        _ => {}
    }

    let incb = CodePointMapData::<Incb>::new();
    if incb.get(chars[at]) == Incb::Consonant {
        // Unicode 18 GB9c does not require a consonant before the linker.
        let mut preceding = chars[..at].iter().rev().map(|&c| incb.get(c));
        if preceding.find(|&p| p != Incb::Extend) == Some(Incb::Linker) {
            return false;
        }
    }
    if left == Gcb::ZWJ {
        let pictographic = CodePointSetData::new::<ExtendedPictographic>();
        if pictographic.contains(chars[at])
            && chars[..at - 1]
                .iter()
                .rev()
                .find(|&&c| gcb.get(c) != Gcb::Extend)
                .is_some_and(|&c| pictographic.contains(c))
        {
            return false;
        }
    }
    if left == Gcb::RegionalIndicator && right == Gcb::RegionalIndicator {
        let indicators = chars[..at]
            .iter()
            .rev()
            .take_while(|&&c| gcb.get(c) == Gcb::RegionalIndicator)
            .count();
        return indicators % 2 == 0;
    }
    true
}

fn format_pull_segment(pulls: &[(PullProvider, i64)], budget: usize) -> String {
    const SEPARATOR: &str = " · ";
    let count_suffix = |hidden| match hidden {
        0 => String::new(),
        n => format!(" +{n}"),
    };
    let mut tokens = String::new();
    let mut previous = None;
    let mut hidden = pulls.len();
    let separator_len = SEPARATOR.chars().count();
    for &(provider, number) in pulls {
        let (label, symbol) = match provider {
            PullProvider::GitHub => ("PR ", '#'),
            PullProvider::Codebase => ("MR ", '!'),
        };
        let label = if previous == Some(provider) {
            ""
        } else {
            label
        };
        let space = if previous.is_some() { " " } else { "" };
        let token = format!("{space}{label}{symbol}{number}");
        // Tokens and the count are ASCII. Reserve the count before adding any
        // token so truncation never splits a number or forgets hidden links.
        if separator_len + tokens.len() + token.len() + count_suffix(hidden - 1).len() > budget {
            break;
        }
        tokens.push_str(&token);
        previous = Some(provider);
        hidden -= 1;
    }
    let count = count_suffix(hidden);
    tokens.push_str(if tokens.is_empty() {
        count.trim_start()
    } else {
        &count
    });
    if tokens.is_empty() || separator_len + tokens.len() > budget {
        String::new()
    } else {
        format!("{SEPARATOR}{tokens}")
    }
}

impl super::Store {
    pub(crate) fn group_milestone(&self, issue: &str) -> Result<GroupStatus> {
        let (number, title, closed, prefix, summary, pulls, completion_run) = self.db.query_row(
            "WITH RECURSIVE tree(id) AS (
                SELECT ?1 UNION ALL SELECT i.id FROM issues i JOIN tree ON tree.id=i.parent_issue_id
             ), linked AS (
                SELECT p.provider, p.number,
                    min(CASE WHEN link.issue_id=?1 THEN link.rowid END) AS own_rowid,
                    min(link.rowid) AS first_rowid
                FROM tree JOIN issue_pulls link ON link.issue_id=tree.id JOIN pulls p ON p.url=link.url
                GROUP BY p.url
             )
             SELECT n.number,i.title,i.state,
               EXISTS(SELECT 1 FROM tree JOIN attentions a ON a.issue_id=tree.id
                  WHERE a.question_seq IS NOT NULL AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL),
               EXISTS(SELECT 1 FROM issue_parks p WHERE p.issue_id=i.id),
               EXISTS(SELECT 1 FROM tree JOIN tasks t ON t.issue_id=tree.id WHERE t.status='running'),
               EXISTS(SELECT 1 FROM tree JOIN tasks t ON t.issue_id=tree.id
                  WHERE t.status IN ('awaiting_assignment','reserved','awaiting_receipt','accepted')),
               EXISTS(SELECT 1 FROM tree JOIN tasks t ON t.issue_id=tree.id WHERE t.status='waiting'),
               (SELECT json_group_array(json_array(provider, number)
                    ORDER BY own_rowid IS NULL, coalesce(own_rowid, first_rowid)) FROM linked),
               c.run_id
             FROM issues i JOIN issue_short_numbers n ON n.issue_id=i.id
             LEFT JOIN issue_run_closures c ON c.issue_id=i.id AND c.completed AND i.state='closed'
             WHERE i.id=?1",
            params![issue],
            |r| {
                let state: String = r.get(2)?;
                let (prefix, summary) = match state.as_str() {
                    "closed" => ("✓ ", Some("已完成")),
                    "cancelled" => ("× ", Some("已取消")),
                    _ if r.get(3)? => ("🔴 ", Some("待你决定")),
                    _ if r.get(4)? => ("⏸ ", Some("已停放")),
                    _ if r.get(5)? => ("", Some("进行中")),
                    _ if r.get(6)? => ("", Some("待推进")),
                    _ if r.get(7)? => ("", Some("等待中")),
                    _ => ("", None),
                };
                Ok((r.get(0)?, r.get(1)?, matches!(state.as_str(), "closed" | "cancelled"),
                    prefix, summary, r.get::<_, String>(8)?, r.get(9)?))
            },
        )?;
        Ok(GroupStatus {
            number,
            title,
            closed,
            completion_run,
            prefix,
            summary,
            pulls: serde_json::from_str(&pulls)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{format_status_title, grapheme_boundary};
    use crate::Store;
    use anyhow::Result;
    use protocol::PullProvider::{Codebase, GitHub};
    use std::path::Path;

    #[test]
    fn titles_preserve_milestone_and_suffix_at_both_platform_limits() {
        for limit in [60, 128] {
            let title = format_status_title(
                "🔴 ",
                123,
                &format!("  {}\n末尾 ", "长".repeat(140)),
                &[],
                limit,
            );
            assert_eq!(title.chars().count(), limit);
            assert!(title.starts_with("🔴 #123 ") && title.ends_with("末尾 · Tend"));
            assert!(title.contains('…'));
        }
        assert_eq!(
            format_status_title("", 1, "tree\n\t state", &[], 60),
            "#1 tree state · Tend"
        );
    }

    #[test]
    fn linked_titles_only_truncate_between_whole_graphemes() {
        let pulls = [(GitHub, 45)];
        let output = format_status_title("", 12, &"👩‍💻".repeat(30), &pulls, 60);
        assert_eq!(
            output,
            format!("#12 {}…{} · PR #45 · Tend", "👩‍💻".repeat(6), "👩‍💻".repeat(7))
        );
        assert_eq!(output.chars().count(), 60);

        for cluster in [
            "🇺🇸",
            "e\u{0301}",
            "✋🏽",
            "☃\u{fe0e}",
            "☃\u{fe0f}",
            "1\u{fe0f}\u{20e3}",
            "👩🏽\u{200d}💻",
            "각",
            "क्ष",
        ] {
            let output = format_status_title("", 12, &cluster.repeat(30), &pulls, 60);
            assert!(output.chars().count() <= 60, "{output}");
            let body = output
                .strip_prefix("#12 ")
                .unwrap()
                .strip_suffix(" · PR #45 · Tend")
                .unwrap();
            let (left, right) = body.split_once('…').unwrap();
            for side in [left, right] {
                assert!(!side.is_empty());
                assert_eq!(
                    side,
                    cluster.repeat(side.chars().count() / cluster.chars().count())
                );
            }
        }
    }

    #[test]
    fn unicode_18_linkers_join_without_a_preceding_consonant() {
        assert!(!grapheme_boundary(&['\u{094d}', '\u{0915}'], 1));
        assert!(!grapheme_boundary(&['\u{094d}', '\u{0308}', '\u{0915}'], 2));

        let cluster = "\u{1b05}\u{1b44}\u{1b33}\u{1b03}";
        // At each limit the nominal left cut falls just after U+1B44.
        for (limit, head_len, right_len) in [(60, 18, 21), (128, 52, 55)] {
            let head = "a".repeat(head_len);
            let input = format!("{head}{cluster}{}", "z".repeat(limit));
            let title = format_status_title("", 12, &input, &[(GitHub, 45)], limit);
            assert_eq!(
                title,
                format!("#12 {head}…{} · PR #45 · Tend", "z".repeat(right_len))
            );
            assert_eq!(title.chars().count(), limit);
        }
    }

    #[test]
    fn exact_fit_preserves_anchors_without_a_body_delimiter() {
        let title =
            |limit| format_status_title("✓ ", 999999999, "An issue", &[(GitHub, 45)], limit);
        assert_eq!(title(19), "✓ #999999999 · Tend");
        assert_eq!(title(18), "✓ #999999999 · Ten");
        assert_eq!(title(20), "✓ #999999999 · Tend");
        assert_eq!(title(21), "✓ #999999999 … · Tend");
        assert_eq!(
            format_status_title("", 12, "  ", &[(GitHub, 45)], 60),
            "#12 · PR #45 · Tend"
        );
    }

    #[test]
    fn titles_use_searchable_provider_labels_without_reordering() {
        for limit in [60, 128] {
            for (pulls, suffix) in [
                (vec![], ""),
                (vec![(GitHub, 45)], " · PR #45"),
                (vec![(Codebase, 849201)], " · MR !849201"),
                (
                    vec![(GitHub, 45), (Codebase, 849201)],
                    " · PR #45 MR !849201",
                ),
                (
                    vec![(GitHub, 45), (GitHub, 46), (Codebase, 849201), (GitHub, 47)],
                    " · PR #45 #46 MR !849201 PR #47",
                ),
            ] {
                assert_eq!(
                    format_status_title("", 12, "优化\n新建弹窗", &pulls, limit),
                    format!("#12 优化 新建弹窗{suffix} · Tend")
                );
            }
        }
    }

    #[test]
    fn overflow_keeps_whole_numbers_a_hidden_count_and_readable_title() {
        let long = format!("头部{}尾部", "🚧长".repeat(100));
        let mrs: Vec<_> = (0..10).map(|i| (Codebase, i64::MAX - i)).collect();
        for (limit, displayed) in [(60, 1), (128, 4)] {
            let title = format_status_title("", 12, &long, &mrs, limit);
            assert_eq!(title.chars().count(), limit);
            let (issue, pulls) = title.split_once(" · MR ").unwrap();
            assert!(issue.starts_with("#12 头部") && issue.ends_with("尾部"));
            assert!(issue.contains('…') && issue.trim_start_matches("#12 ").chars().count() >= 10);
            let numbers: Vec<_> = mrs[..displayed]
                .iter()
                .map(|(_, n)| format!("!{n}"))
                .collect();
            assert_eq!(
                pulls,
                format!("{} +{} · Tend", numbers.join(" "), 10 - displayed)
            );
        }
        assert_eq!(
            format_status_title("🔴 ", i64::MAX, "短", &mrs, 60),
            format!("🔴 #{} 短 · MR !{} +9 · Tend", i64::MAX, i64::MAX)
        );
        let title = format_status_title("🔴 ", i64::MAX, &long, &mrs, 60);
        assert!(title.starts_with(&format!("🔴 #{} 头部", i64::MAX)));
        assert!(title.ends_with("尾部 · +10 · Tend"));
    }

    #[test]
    fn title_character_budgets_hold_for_all_statuses_and_pull_counts() {
        let long = format!("  {}\n末尾 ", "汉🧪".repeat(100));
        for limit in [60, 128] {
            for prefix in ["", "✓ ", "× ", "🔴 ", "⏸ "] {
                for number in [1, i64::MAX] {
                    for count in [0, 1, 2, 10] {
                        for providers in
                            [[GitHub, GitHub], [Codebase, Codebase], [GitHub, Codebase]]
                        {
                            let pulls: Vec<_> = (0..count)
                                .map(|i| (providers[i % 2], i64::MAX - i as i64))
                                .collect();
                            for issue in ["", "短🧪", "1234567890", &long] {
                                let title =
                                    format_status_title(prefix, number, issue, &pulls, limit);
                                assert!(title.chars().count() <= limit, "{title}");
                                let tail =
                                    title.strip_prefix(&format!("{prefix}#{number}")).unwrap();
                                let body = tail.strip_suffix(" · Tend").unwrap();
                                let text = body.split(" · ").next().unwrap().trim_start();
                                assert!(text.chars().count() >= issue.chars().count().min(10));
                            }
                        }
                    }
                }
            }
        }
        for limit in 0..32 {
            assert!(
                format_status_title("🔴 ", i64::MAX, &long, &[], limit)
                    .chars()
                    .count()
                    <= limit
            );
        }
    }

    #[test]
    fn milestone_inherits_tree_pulls_root_first_and_deduplicates_by_url() -> Result<()> {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        store.db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text) VALUES ('original','main','Original');
             INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) VALUES
               ('parent',1,'Parent','',NULL),('child',1,'Child','','parent'),
               ('grandchild',1,'Grandchild','','child'),('unrelated',1,'Other','',NULL);",
        )?;
        let title =
            |store: &Store| Ok::<_, anyhow::Error>(store.group_milestone("parent")?.title(128));
        assert_eq!(title(&store)?, "#1 Parent · Tend");
        let mut link = |issue: &str, url: &str, id: &str| -> Result<()> {
            let request = protocol::LinkPull {
                operation_id: id.into(),
                url: url.into(),
            };
            store.link_pull(
                issue,
                &request,
                &protocol::PullRef::parse(url).unwrap(),
                None,
            )?;
            Ok(())
        };
        let shared = "https://github.com/example/one/pull/45";
        link("child", shared, "child-pr")?;
        link(
            "unrelated",
            "https://github.com/example/one/pull/99",
            "other-pr",
        )?;
        link(
            "grandchild",
            "https://code.byted.org/example/one/merge_requests/77",
            "grandchild-mr",
        )?;
        link(
            "parent",
            "https://github.com/example/one/pull/46",
            "parent-pr",
        )?;
        link("parent", shared, "parent-duplicate-pr")?;
        link(
            "child",
            "https://github.com/example/two/pull/45",
            "child-same-number",
        )?;
        assert_eq!(
            title(&store)?,
            "#1 Parent · PR #46 #45 MR !77 PR #45 · Tend"
        );
        Ok(())
    }

    #[test]
    fn published_child_attention_wins_over_park_and_never_over_terminal_state() -> Result<()> {
        let store = Store::test_fixture(Path::new(":memory:"))?;
        store.db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text) VALUES
               ('original','main','Original'),('question','main','Question');
             INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) VALUES
               ('parent',1,'Parent','',NULL),('child',1,'Child','','parent');
             INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
               VALUES('task','child','implementation','waiting','[]','[]');
             INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
             INSERT INTO runner_operations(id,runner_id,operation) VALUES
               ('attention','runner','{}'),('withdrawal','runner','{}');
             INSERT INTO issue_parks(issue_id) VALUES('parent');
             INSERT INTO attentions(id,issue_id,task_id,source_seq,request)
               VALUES('attention','child','task',1,'{}');",
        )?;
        let title = || Ok::<_, anyhow::Error>(store.group_milestone("parent")?.title(60));
        assert_eq!(title()?, "⏸ #1 Parent · Tend");
        store.db.execute(
            "UPDATE attentions SET question_seq=2 WHERE id='attention'",
            [],
        )?;
        assert_eq!(title()?, "🔴 #1 Parent · Tend");
        store
            .db
            .execute("UPDATE issues SET state='closed' WHERE id='parent'", [])?;
        assert_eq!(title()?, "✓ #1 Parent · Tend");
        store.db.execute_batch(
            "UPDATE issues SET state='open' WHERE id='parent';
             UPDATE attentions SET withdrawal_operation_id='withdrawal' WHERE id='attention';",
        )?;
        assert_eq!(title()?, "⏸ #1 Parent · Tend");
        Ok(())
    }
}
