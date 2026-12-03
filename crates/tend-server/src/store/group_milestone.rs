use anyhow::Result;
use rusqlite::params;

pub(crate) struct GroupStatus {
    pub number: i64,
    pub title: String,
    pub closed: bool,
    prefix: &'static str,
    summary: Option<&'static str>,
}

impl GroupStatus {
    pub fn title(&self, limit: usize) -> String {
        format_status_title(self.prefix, self.number, &self.title, limit)
    }

    pub fn navigation(&self, origin: &str) -> String {
        let mut text = format!(
            "Tend #{} · {}\n{origin}/issues/{}",
            self.number, self.title, self.number
        );
        if let Some(summary) = self.summary {
            text.push('\n');
            text.push_str(summary);
        }
        text
    }
}

fn format_status_title(status: &str, number: i64, title: &str, limit: usize) -> String {
    let prefix = format!("{status}#{number} ");
    let suffix = " · Tend";
    let budget = limit - prefix.chars().count() - suffix.chars().count();
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<_> = title.chars().collect();
    if chars.len() <= budget {
        return format!("{prefix}{title}{suffix}");
    }
    let left = budget / 2;
    let right = budget - left - 1;
    format!(
        "{prefix}{}…{}{suffix}",
        chars[..left].iter().collect::<String>(),
        chars[chars.len() - right..].iter().collect::<String>()
    )
}

impl super::Store {
    pub(crate) fn group_milestone(&self, issue: &str) -> Result<GroupStatus> {
        Ok(self.db.query_row(
            "WITH RECURSIVE tree(id) AS (
                SELECT ?1 UNION ALL SELECT i.id FROM issues i JOIN tree ON tree.id=i.parent_issue_id
             )
             SELECT n.number,i.title,i.state,
               EXISTS(SELECT 1 FROM tree JOIN attentions a ON a.issue_id=tree.id
                  WHERE a.question_seq IS NOT NULL AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL),
               EXISTS(SELECT 1 FROM issue_parks p WHERE p.issue_id=i.id),
               EXISTS(SELECT 1 FROM tree JOIN tasks t ON t.issue_id=tree.id WHERE t.status='running'),
               EXISTS(SELECT 1 FROM tree JOIN tasks t ON t.issue_id=tree.id
                  WHERE t.status IN ('awaiting_assignment','reserved','awaiting_receipt','accepted')),
               EXISTS(SELECT 1 FROM tree JOIN tasks t ON t.issue_id=tree.id WHERE t.status='waiting')
             FROM issues i JOIN issue_short_numbers n ON n.issue_id=i.id WHERE i.id=?1",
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
                Ok(GroupStatus {
                    number: r.get(0)?, title: r.get(1)?,
                    closed: matches!(state.as_str(), "closed" | "cancelled"), prefix, summary,
                })
            },
        )?)
    }
}

#[cfg(test)]
mod tests {
    use crate::Store;
    use anyhow::Result;
    use std::path::Path;

    #[test]
    fn titles_preserve_milestone_and_suffix_at_both_platform_limits() {
        for limit in [60, 128] {
            let title = super::format_status_title(
                "🔴 ",
                123,
                &format!("  {}\n末尾 ", "长".repeat(140)),
                limit,
            );
            assert_eq!(title.chars().count(), limit);
            assert!(title.starts_with("🔴 #123 ") && title.ends_with("末尾 · Tend"));
            assert!(title.contains('…'));
        }
        assert_eq!(
            super::format_status_title("", 1, "tree\n\t state", 60),
            "#1 tree state · Tend"
        );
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
