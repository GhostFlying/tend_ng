use super::*;
use crate::store::Store;
use std::path::Path;

const ORIGIN: &str = "https://tend.example";

fn fixture() -> Result<Store> {
    let store = Store::test_fixture(Path::new(":memory:"))?;
    store.db.execute_batch(
        "INSERT INTO chat_messages(seq,id,chat_id,text) VALUES
        (1,'source','main',''),(2,'elsewhere','main','')",
    )?;
    for (number, title) in [
        (1, "Parent"),
        (2, "Two"),
        (3, "Three"),
        (45, "Sibling"),
        (46, "Other"),
        (66, "Local"),
        (348, "生产"),
        (353, " 修复\n[RFC]\t路径\\ "),
    ] {
        store.db.execute(
            "UPDATE sqlite_sequence SET seq=? WHERE name='issue_short_numbers'",
            [number - 1],
        )?;
        store.db.execute(
            "INSERT INTO issues(id,title,source_seq,objective) VALUES(?,?,?,'')",
            params![number.to_string(), title, if number == 1 { 1 } else { 2 }],
        )?;
    }
    Ok(store)
}

#[test]
fn screenshot_and_preexisting_local_links() -> Result<()> {
    let store = fixture()?;
    let project = |body: &str| expand(&store.db, Scope::Issue("1"), ORIGIN, body.into());
    let text = "PR #66 已修复 #353 的两项发现，当前候选 `d228e2c` ... [PR #66](https://github.com/GhostFlying/tend_ng/pull/66) ... 原 #353 不接受 ... 未触碰生产 #348 或真实飞书群";
    let titled = r"[#353 修复 \[RFC\] 路径\\](https://tend.example/issues/353)";
    let short = "[#353](https://tend.example/issues/353)";
    assert_eq!(
        project(text)?,
        text.replacen("#353", titled, 1)
            .replace("原 #353", &format!("原 {short}"))
            .replace("#348", "[#348 生产](https://tend.example/issues/348)")
    );
    assert_eq!(
        project("#353 之前 [查看](https://tend.example/issues/353)；#353")?,
        format!("{short} 之前 [查看](https://tend.example/issues/353)；{short}")
    );
    let links = crate::main_channels::markdown::parse(titled).collect::<Vec<_>>();
    assert!(
        matches!(&links[1], pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link {dest_url,..}) if dest_url.as_ref()=="https://tend.example/issues/353")
    );
    Ok(())
}

#[test]
fn only_canonical_inline_issue_paths_are_resolved_for_im() -> Result<()> {
    let store = fixture()?;
    let text = "[#1](/issues/1) [Open](/issues/2) [External](https://elsewhere.example/issues/1) \
                [Other](/settings) [Alias](/issues/01) [Zero](/issues/0) \
                [Unsafe](//elsewhere.example/issues/1) [Details](/issues/1?view=all) \
                ![Image](/issues/1) `[#1](/issues/1)`\n\n```md\n[#1](/issues/1)\n```";
    assert_eq!(
        expand(&store.db, Scope::Issue("1"), ORIGIN, text.into())?,
        text.replacen("(/issues/1)", &format!("({ORIGIN}/issues/1)"), 1)
            .replacen("(/issues/2)", &format!("({ORIGIN}/issues/2)"), 1),
    );
    Ok(())
}

#[test]
fn only_unambiguous_markdown_text_is_replaced() -> Result<()> {
    let store = fixture()?;
    let project = |body: &str| expand(&store.db, Scope::Issue("1"), ORIGIN, body.into());
    let untouched = r##"tend_ng#66 owner/repo#66 C#66 x/#66 a_#66 -#66 .#66 ##66 !#66 &#66; \#66 #L66 #066 #0 #66a #66_branch #66-branch #67 #9223372036854775808
`#66` [Issue #66](https://example.org/) ![#66](image.png) <i data-n="#66"></i>

```sh
#66
```

<div>
#66
</div>"##;
    assert_eq!(project(untouched)?, untouched);
    let title = "[#66 Local](https://tend.example/issues/66)";
    let short = "[#66](https://tend.example/issues/66)";
    assert_eq!(
        project("修复#66的两项发现（#66）、#66 (#66)")?,
        format!("修复{title}的两项发现（{short}）、{short} ({short})")
    );
    for qualifier in [
        "PR",
        "Pull Request",
        "pull",
        "MR",
        "merge request",
        "GH",
        "GitHub",
        "GitHub Issue",
        "GH Issue",
        "GitLab",
        "GitLab Issue",
        "run",
        "build",
        "step",
        "check",
        "attempt",
        "job",
    ] {
        for sep in [" ", "、", ", ", " / ", " and ", " 和 ", "\t"] {
            let source = format!("#45 跟进 #46。{qualifier}\t#45{sep}#46。Tend #45 或 Issue #46");
            let expected = source
                .replace(
                    "Tend #45",
                    "Tend [#45 Sibling](https://tend.example/issues/45)",
                )
                .replace(
                    "或 Issue #46",
                    "或 Issue [#46 Other](https://tend.example/issues/46)",
                );
            assert_eq!(project(&source)?, expected);
        }
    }
    for evidence in [
        "**PR** #66",
        "GitHub **Issue #66**",
        "MR #45、**#66**",
        "https://github.com/o/r/pull/66",
        "[more](https://host/pr/pulls/66/files)",
        "https://code.byted.org/o/r/merge_requests/66",
        "https://gitlab.com/o/r/-/merge_requests/66/diffs",
        "<https://other.example/issues/66?view=all>",
        "[PR #66](https://example.org/)",
    ] {
        let text = format!("#66，见 {evidence}。Tend #66");
        assert_eq!(
            project(&text)?,
            text.replace("Tend #66", &format!("Tend {title}"))
        );
    }
    Ok(())
}

#[test]
fn external_repo_lists_and_visible_markdown_boundaries() -> Result<()> {
    let store = fixture()?;
    let project = |text: &str| expand(&store.db, Scope::Issue("1"), ORIGIN, text.into());
    for source in [
        "repo#66 landed. Recheck #66.",
        "owner/repo#66 landed. Recheck #66.",
        "repo.with.dot#66 landed. Recheck #66.",
        "org.name/repo#66 landed. Recheck #66.",
        "code.byted.org/lynx/template-assembler#2 landed. See #2.",
        "PR #45/#46; #46",
        "PRs #45 and #46",
        "PRs #1, #2, and #3. See #3.",
        "PRs #1，#2，和#3。见 #3。",
        "PRs #1、#2、和#3。见 #3。",
        "PRs [#1](https://github.com/org/repo/pull/1) and #2. See #2.",
        "pulls #45/#46",
        "pull requests #45/#46",
        "MRs #45, #46",
        "merge requests #45/#46",
        "GH Issues #66",
        "GitHub Issues #66",
        "GitLab Issues #66",
        "runs #66",
        "builds #66",
        "steps #66",
        "checks #66",
        "attempts #66",
        "jobs #66",
        "Issue #45**6**",
        "Issue #4**5**",
        "See #45**abc**",
        "P**R** #66. See #66.",
        "PR\n#66. See #66.",
    ] {
        assert_eq!(project(source)?, source);
    }
    assert_eq!(
        project("[#2](https://example.org/guide) and #2")?,
        "[#2](https://example.org/guide) and [#2 Two](https://tend.example/issues/2)"
    );
    let titled = "[#66 Local](https://tend.example/issues/66)";
    for source in ["#repo#66. See #66", "&owner/repo#66. See #66"] {
        assert_eq!(
            project(source)?,
            source.replace("See #66", &format!("See {titled}"))
        );
    }
    assert_eq!(
        project("repo#66. Issues **#66**")?,
        format!("repo#66. Issues **{titled}**")
    );
    Ok(())
}

#[test]
fn preserves_url_fragments_html_anchors_and_table_cells() -> Result<()> {
    use pulldown_cmark::{Event, Tag};
    let store = fixture()?;
    let project = |text: &str| expand(&store.db, Scope::Issue("1"), ORIGIN, text.into());
    for source in [
        "See https://example.com/计划（A）?ref=#45",
        "See www.example.org/?id=#66 or www.example.org/#66",
        "#66 see www.github.com/o/r/pull/66）。",
        "#66 see www.example.org/issues/66?source=https://other.example/",
        r#"<a href="https://example.org/o/r/pull/66">#66</a>. See #66"#,
        "<A title='details' HREF='https://example.org/o/r/pull/66'><b>#45</b></A>. See #66",
    ] {
        assert_eq!(project(source)?, source);
    }
    assert_eq!(
        project("<a href='https://tend.example/issues/66'>#45</a>. See #66")?,
        "<a href='https://tend.example/issues/66'>#45</a>. See [#66](https://tend.example/issues/66)"
    );
    assert_eq!(
        project("www.example.org/section#66. See #66")?,
        "www.example.org/section#66. See [#66 Local](https://tend.example/issues/66)"
    );
    store
        .db
        .execute("UPDATE issues SET title='git | ci' WHERE id='66'", [])?;
    let table = project("| Issue | State |\n|---|---|\n| #66 | done |")?;
    let mut cells = Vec::new();
    let mut destinations = Vec::new();
    for event in crate::main_channels::markdown::parse(&table) {
        match event {
            Event::Start(Tag::Link { dest_url, .. }) => destinations.push(dest_url.into_string()),
            Event::Start(Tag::TableCell) => cells.push(String::new()),
            Event::Text(text) => cells.last_mut().unwrap().push_str(&text),
            _ => {}
        }
    }
    assert_eq!(cells, ["Issue", "State", "#66 git | ci", "done"]);
    assert_eq!(destinations, ["https://tend.example/issues/66"]);
    Ok(())
}

#[test]
fn associated_pulls_are_scoped_to_roots_and_the_chat_exchange() -> Result<()> {
    let store = fixture()?;
    store.db.execute_batch("INSERT INTO issues(id,title,objective,source_seq,parent_issue_id)
           VALUES ('child','Child','',1,'1');
        INSERT INTO pulls(url,repository,number,provider) VALUES
           ('pr','o/r',66,'github'),('mr','org/r',45,'codebase'),('batch-pull','o/r',46,'github');
        INSERT INTO issue_pulls VALUES ('child','pr'),('1','mr');
        INSERT INTO chat_messages(seq,id,chat_id,text,reply_to) VALUES
            (3,'reply','main','#66 / #45','source'),(4,'batch','main','',NULL),
            (5,'batch-reply','main','#46','batch'),(6,'other','main','#45 #66',NULL),
            (7,'question','main','#66',NULL),(8,'feedback','main','#66',NULL),
            (9,'report-input','main','',NULL),(10,'report-reply','main','#66','report-input'),
            (11,'attention-input','main','',NULL),(12,'attention-reply','main','#66','attention-input');
        INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
        INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
            VALUES('task','child','implementation','accepted','[]','[]');
        INSERT INTO runner_operations(id,runner_id,operation) VALUES ('ask','runner','{}'),('report','runner','{}');
        INSERT INTO issue_reports(id,issue_id,summary) VALUES('report','child','See #66');
        INSERT INTO attentions(id,issue_id,task_id,source_seq,question_seq,request) VALUES('ask','child','task',11,7,'{}');
        INSERT INTO router_chat_feedback(message_seq,issue_id) VALUES(8,'child');
        INSERT INTO router_inputs(chat_id,message_seq,report_id) VALUES('main',9,'report');
        INSERT INTO router_inputs(chat_id,message_seq,attention_id) VALUES('main',11,'ask');
        INSERT INTO external_routes VALUES ('route',4,'batch-pull','{}','required');
        INSERT INTO external_facts(id,url,fact) VALUES ('fact','batch-pull','{}');
        INSERT INTO external_route_batches VALUES ('batch-id','main',0,1);
        INSERT INTO external_route_deliveries VALUES ('delivery','route','fact','batch-id',NULL);
        INSERT INTO router_inputs(chat_id,message_seq,external_batch) VALUES ('main',4,'batch-id');")?;
    let project = |scope| expand(&store.db, scope, ORIGIN, "#66 #45。Issue #66".into());
    let local = "[#66 Local](https://tend.example/issues/66)";
    for issue in ["1", "child"] {
        assert_eq!(
            project(Scope::Issue(issue))?,
            format!("#66 #45。Issue {local}")
        );
    }
    assert_eq!(
        project(Scope::Issue("46"))?,
        format!("{local} [#45 Sibling]({ORIGIN}/issues/45)。Issue [#66]({ORIGIN}/issues/66)")
    );
    let messages = store
        .message_window("main", i64::MAX, 20)?
        .unwrap()
        .messages;
    for m in &messages {
        let associations = associated_pulls(&store.db, Scope::Chat(m))?;
        match m.id.as_str() {
            "source" | "reply" | "feedback" | "question" | "report-input" | "report-reply"
            | "attention-input" | "attention-reply" => {
                assert_eq!(associations, HashSet::from([45, 66]))
            }
            "batch" | "batch-reply" => assert_eq!(associations, HashSet::from([46])),
            _ => assert!(associations.is_empty()),
        }
    }
    Ok(())
}

#[test]
fn quoted_dispatch_selects_its_tree_and_includes_registered_routes() -> Result<()> {
    let store = fixture()?;
    store.db.execute_batch("INSERT INTO issues(id,source_seq,title,objective) VALUES('sibling',1,'Sibling dispatch','');
        INSERT INTO pulls(url,repository,number) VALUES ('pr','o/r',66),('sibling-pr','o/r',45),('route-pr','o/r',46);
        INSERT INTO issue_pulls VALUES ('1','pr'),('sibling','sibling-pr');
        INSERT INTO chat_messages(seq,id,chat_id,text,reply_to) VALUES
            (3,'receipt','main','Dispatched','source'), (4,'follow','main','Status?','receipt'),
            (5,'answer','main','#66 #45 #46','follow'),
            (6,'request','main','Watch the PR',NULL), (7,'watching','main','Watching #46','request');
        INSERT INTO router_chat_feedback(message_seq,issue_id) VALUES(3,'1');
        INSERT INTO router_inputs(chat_id,message_seq) VALUES ('main',4),('main',6);
        INSERT INTO external_routes VALUES ('root-route',1,'route-pr','{}','required'),('new-route',6,'route-pr','{}','required');")?;
    let messages = store
        .message_window("main", i64::MAX, 10)?
        .unwrap()
        .messages;
    let project = |id: &str| {
        let m = messages.iter().find(|m| m.id == id).unwrap();
        expand(&store.db, Scope::Chat(m), ORIGIN, m.text.clone())
    };
    assert_eq!(
        project("answer")?,
        "#66 [#45 Sibling](https://tend.example/issues/45) #46"
    );
    assert_eq!(project("watching")?, "Watching #46");
    Ok(())
}

#[test]
fn telegram_prepares_private_message_report_and_decision_links_once() -> Result<()> {
    for (dedicated, origin) in [(true, Some(ORIGIN)), (false, Some(ORIGIN)), (true, None)] {
        let mut store = fixture()?;
        store.configure_main_channels(&[("telegram", "telegram".into())])?;
        store.db.execute("INSERT INTO telegram_issue_topics(issue_id,channel,chat_id,thread,dedicated,create_state)
            VALUES('1','telegram',-10,1,?,'confirmed')", [dedicated])?;
        store.db.execute_batch("INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
                ('agent','1','agent','Owner','See #66'),('user','1','user','Display name','See #66'),
                ('relay','1','relay','Router','See #66');
            INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
            INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
                VALUES('task','1','implementation','accepted','[]','[]');
            INSERT INTO runner_operations(id,runner_id,operation) VALUES
                ('report','runner','{}'),('ask','runner','{}'),('version','runner','{}'),('file','runner','{}');
            INSERT INTO issue_reports(id,issue_id,summary) VALUES('report','1','See #66');
            INSERT INTO artifacts(id,issue_id,task_id,runner_id,name,bytes,available,published)
                VALUES('file','1','task','runner','proposal.md',42,1,1);
            INSERT INTO attentions(id,issue_id,task_id,source_seq,request) VALUES('ask','1','task',1,'{}');
            INSERT INTO chat_messages(seq,id,chat_id,text) VALUES(3,'question','main','See #66');
            UPDATE attentions SET question_seq=3 WHERE id='ask';
            INSERT INTO proposal_versions(attention_id,version,operation_id,report_id,artifact_id,question,title,highlights,action)
                VALUES('ask',1,'version','report','file','See #66','plan','[]','apply');")?;
        let topic = store.telegram_topics("telegram", Some(-10))?.pop().unwrap();
        while store.prepare_telegram_delivery(&topic, origin)? {}
        store
            .db
            .execute("UPDATE issues SET title='Renamed' WHERE id='66'", [])?;
        assert!(!store.prepare_telegram_delivery(&topic, origin)?);
        let parts = store
            .db
            .prepare(
                "SELECT o.source,p.body FROM telegram_issue_outbox o
            JOIN telegram_issue_parts p ON p.seq=o.seq WHERE o.prepared",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<HashMap<String, String>>>()?;
        assert_eq!(parts["user"], "See #66");
        assert_eq!(parts["relay"], "See #66");
        for source in ["agent", "report", "ask", "version"] {
            let text = &parts[source];
            if dedicated && origin.is_some() {
                assert!(
                    text.contains("See [#66 Local](https://tend.example/issues/66)"),
                    "{source}: {text}"
                );
            } else {
                assert!(
                    text.contains("See #66") && !text.contains(ORIGIN),
                    "{source}: {text}"
                );
            }
        }
        assert_eq!(
            store.db.query_row(
                "SELECT text FROM issue_messages WHERE id='agent'",
                [],
                |r| r.get::<_, String>(0)
            )?,
            "See #66"
        );
    }
    Ok(())
}
