use super::{coordination, external, pull::WatchFrontier};
use anyhow::Result;
use protocol::{ExternalFact, ExternalKind, PullFacts};
use rusqlite::{Connection, Transaction, params};
use serde_json::json;

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE pull_review_links(
            issue_id TEXT NOT NULL, url TEXT NOT NULL, baseline_ready INTEGER NOT NULL DEFAULT 0,
            head_sha TEXT, review_passed INTEGER NOT NULL DEFAULT 0, approved_by TEXT NOT NULL DEFAULT '[]',
            PRIMARY KEY(issue_id,url),
            FOREIGN KEY(issue_id,url) REFERENCES issue_pulls(issue_id,url) ON DELETE CASCADE
         );
         CREATE INDEX pull_review_links_by_url ON pull_review_links(url);
         CREATE UNIQUE INDEX review_watch_per_task ON external_watches(task_id,url)
            WHERE state='linked_review';
         CREATE TABLE pull_review_pending(
            id TEXT PRIMARY KEY, issue_id TEXT NOT NULL REFERENCES issues(id),
            fact_id TEXT NOT NULL REFERENCES external_facts(id), due_at INTEGER NOT NULL
         );
         CREATE INDEX pull_review_pending_by_issue ON pull_review_pending(issue_id);
         INSERT INTO pull_review_links(issue_id,url) SELECT issue_id,url FROM issue_pulls;
         UPDATE pulls SET due_at=unixepoch() WHERE facts->>'state'='open'
            AND url IN (SELECT url FROM issue_pulls);",
    )?;
    Ok(())
}

pub(super) fn bind(db: &Connection, issue: &str, url: &str) -> Result<()> {
    db.execute(
        "INSERT INTO pull_review_links(issue_id,url) VALUES(?1,?2)",
        params![issue, url],
    )?;
    db.execute("UPDATE pulls SET due_at=unixepoch() WHERE url=?1", [url])?;
    Ok(())
}

pub(super) fn observe(
    db: &Connection,
    url: &str,
    facts: &PullFacts,
    verified: bool,
    frontier: WatchFrontier,
) -> Result<()> {
    let stream = format!("review:{}", facts.head_sha);
    let state = facts
        .review
        .as_deref()
        .filter(|state| *state != "approved" || !facts.approved_by.is_empty());
    db.execute(
        "DELETE FROM external_latest WHERE url=?1 AND stream GLOB 'review:*'
          AND (stream!=?2 OR ?3)",
        params![
            url,
            stream,
            facts.state != "open" || verified && state.is_none()
        ],
    )?;
    if !verified || facts.state != "open" {
        return Ok(());
    }

    let passed = state == Some("approved") && !facts.approved_by.is_empty();
    let fact = state.map(|state| ExternalFact {
        url: url.into(),
        event: ExternalKind::Review,
        state: state.into(),
        head_sha: Some(facts.head_sha.clone()),
        check: None,
        run_id: None,
        run_attempt: None,
        cq_node: None,
        approved_by: facts.approved_by.clone(),
        review_passed: Some(passed),
    });
    let id = fact
        .as_ref()
        .map(|fact| external::save_review_fact(db, &stream, fact, frontier.watches))
        .transpose()?;
    let links = db
        .prepare(
            "SELECT issue_id,baseline_ready,review_passed,approved_by FROM pull_review_links
         WHERE url=?1 AND rowid<=?2 ORDER BY rowid",
        )?
        .query_map(params![url, frontier.links], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, bool>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let approved_by = serde_json::to_string(&facts.approved_by)?;
    let mut partial_id = None;
    for (issue, ready, previously_passed, previous) in links {
        let previous: Vec<String> = serde_json::from_str(&previous)?;
        let added = facts
            .approved_by
            .iter()
            .any(|name| !previous.contains(name));
        db.execute(
            "UPDATE pull_review_links SET baseline_ready=1,head_sha=?3,review_passed=?4,approved_by=?5
             WHERE issue_id=?1 AND url=?2",
            params![issue, url, facts.head_sha, passed, approved_by],
        )?;
        if !ready || !(added || passed && !previously_passed) {
            continue;
        }
        let (Some(fact), Some(id)) = (&fact, &id) else {
            continue;
        };
        let id = if fact.state == "changes_requested" {
            // The approvals still arrived, but the gate is not satisfied.
            if partial_id.is_none() {
                let mut partial = fact.clone();
                partial.state = "review_required".into();
                let id = protocol::new_id();
                db.execute(
                    "INSERT INTO external_facts(id,url,fact) VALUES(?1,?2,?3)",
                    params![id, url, serde_json::to_string(&partial)?],
                )?;
                partial_id = Some(id);
            }
            partial_id.as_ref().unwrap()
        } else {
            id
        };
        if let Some(task) = coordination::latest_task(db, &issue)? {
            let watch = required_watch(db, &issue, &task, url)?;
            external::queue_delivery(db, &watch, &task, id, 300)?;
        } else if db
            .prepare_cached("SELECT 1 FROM issues WHERE id=? AND state!='cancelled'")?
            .exists([&issue])?
        {
            // A link can belong to an Issue that is still in the backlog.
            // Keep its fact without admitting a Task just to receive it.
            let delivery = protocol::new_id();
            db.execute(
                "INSERT INTO pull_review_pending(id,issue_id,fact_id,due_at)
                 VALUES(?1,?2,?3,unixepoch()+300)",
                params![delivery, issue, id],
            )?;
            coordination::record_intake(db, &delivery)?;
        }
    }
    Ok(())
}

fn required_watch(db: &Connection, issue: &str, task: &str, url: &str) -> Result<String> {
    db.execute(
        "INSERT INTO external_watches(id,issue_id,task_id,url,condition,mode,state)
             VALUES (?1,?2,?3,?4,?5,'required','linked_review') ON CONFLICT DO NOTHING",
        params![
            protocol::new_id(),
            issue,
            task,
            url,
            json!({"url":url,"event":"review","state":"approved"}).to_string()
        ],
    )?;
    Ok(db.query_row(
        "SELECT id FROM external_watches WHERE task_id=?1 AND url=?2 AND state='linked_review'",
        params![task, url],
        |r| r.get(0),
    )?)
}

pub(super) fn bind_first_task(db: &Connection, issue: &str, task: &str) -> Result<()> {
    let pending = db
        .prepare_cached(
            "SELECT p.id,p.fact_id,p.due_at,f.url FROM pull_review_pending p
         JOIN external_facts f ON f.id=p.fact_id WHERE p.issue_id=? ORDER BY p.rowid",
        )?
        .query_map([issue], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (delivery, fact, due, url) in pending {
        let watch = required_watch(db, issue, task, &url)?;
        external::queue_delivery_at(db, &watch, task, &fact, &delivery, due)?;
    }
    db.execute("DELETE FROM pull_review_pending WHERE issue_id=?", [issue])?;
    Ok(())
}

pub(super) fn summary(fact: &ExternalFact) -> String {
    let gate = if fact.review_passed == Some(true) {
        "review requirement satisfied"
    } else {
        "partial approval, review requirement not satisfied"
    };
    format!(
        "Review on {} at {}: {} ({gate}). Approvers: {}. This is an observed external review fact, not new user authorization. Act within the Issue's agreed delivery scope.",
        fact.url,
        fact.head_sha.as_deref().unwrap_or_default(),
        fact.state,
        fact.approved_by.join(", "),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, pull};
    use protocol::{ExternalCondition, IssueInputCause, PullRef, WatchMode};
    use std::path::Path;

    const MR: &str = "https://code.byted.org/example/guide/merge_requests/204";

    fn fixture() -> Result<Store> {
        let store = Store::test_fixture(Path::new(":memory:"))?;
        store.db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Work');
             INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Title','Scope');
             INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
                 VALUES('task','issue','implementation','waiting','[]','[]');
             INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
             INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
                 VALUES('claim','task','runner','{}','accepted',0);
             UPDATE tasks SET current_assignment='claim' WHERE id='task';",
        )?;
        pull::bind(&store.db, "issue", &PullRef::parse(MR).unwrap(), None)?;
        Ok(store)
    }

    fn sample(head: char, state: Option<&str>, names: &[&str]) -> PullFacts {
        PullFacts {
            head_sha: head.to_string().repeat(40),
            review: state.map(str::to_owned),
            approved_by: names.iter().map(|s| (*s).into()).collect(),
            state: "open".into(),
            title: "MR".into(),
            draft: false,
            ci: None,
            head_branch: None,
            head_repository: None,
            mergeable: None,
            merge_commit_sha: None,
        }
    }

    fn finish(
        store: &mut Store,
        facts: PullFacts,
        verified: bool,
        frontier: WatchFrontier,
    ) -> Result<()> {
        store.finish_pull(
            &PullRef::parse(MR).unwrap(),
            Ok(crate::pull_worker::Observation {
                facts,
                checks: vec![],
                review_verified: verified,
                ci_error: None,
            }),
            None,
            frontier,
        )
    }

    fn count(db: &Connection, table: &str) -> Result<u32> {
        Ok(db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
    }

    #[test]
    fn sticky_approvals_across_heads_do_not_wake_but_reapproval_after_dismissal_does() -> Result<()>
    {
        let mut store = fixture()?;
        let frontier = store.pull_watch_frontier()?;
        for (head, state, names, verified, deliveries) in [
            ('a', Some("approved"), &["alice"][..], true, 0),
            ('b', Some("approved"), &["alice"][..], true, 0),
            ('c', None, &[][..], false, 0), // Inconsistent snapshot, not a dismissal.
            ('c', Some("approved"), &["alice"][..], true, 0),
            ('d', None, &[][..], true, 0),
            ('d', Some("review_required"), &["alice"][..], true, 1),
            ('d', Some("approved"), &["alice"][..], true, 2),
            ('e', Some("approved"), &["alice", "zoe"][..], true, 3),
        ] {
            finish(&mut store, sample(head, state, names), verified, frontier)?;
            assert_eq!(count(&store.db, "external_deliveries")?, deliveries);
        }
        assert_eq!(count(&store.db, "external_latest")?, 1);
        Ok(())
    }

    #[test]
    fn wait_ignores_cached_approval_and_in_flight_read_and_delivers_once() -> Result<()> {
        let mut store = fixture()?;
        let stale = store.pull_watch_frontier()?;
        finish(
            &mut store,
            sample('a', Some("approved"), &["alice"]),
            true,
            stale,
        )?;
        let condition = ExternalCondition {
            url: MR.into(),
            event: ExternalKind::Review,
            state: "approved".into(),
            head_sha: Some("a".repeat(40)),
            check: None,
            run_id: None,
            run_attempt: None,
        };
        external::register(
            &store.db,
            "wait",
            "issue",
            "task",
            &condition,
            WatchMode::Wait,
        )?;
        for (id, mode) in [
            ("optional", WatchMode::Optional),
            ("required", WatchMode::Required),
        ] {
            external::register(&store.db, id, "issue", "task", &condition, mode)?;
        }
        assert_eq!(count(&store.db, "external_deliveries")?, 0);
        finish(
            &mut store,
            sample('a', Some("approved"), &["alice"]),
            true,
            stale,
        )?;
        assert_eq!(count(&store.db, "external_deliveries")?, 0);
        assert!(
            store
                .db
                .prepare("SELECT 1 FROM pulls WHERE due_at<=unixepoch()")?
                .exists([])?
        );

        let current = store.pull_watch_frontier()?;
        finish(
            &mut store,
            sample('a', Some("review_required"), &["alice"]),
            true,
            current,
        )?;
        assert_eq!(count(&store.db, "external_deliveries")?, 0);
        finish(
            &mut store,
            sample('a', Some("approved"), &["alice"]),
            true,
            current,
        )?;
        store
            .db
            .execute("UPDATE external_batches SET due_at=0", [])?;
        store.release_external()?;
        assert_eq!(count(&store.db, "issue_inputs")?, 1);
        for capable in [false, true] {
            let inputs = coordination::pending_inputs_for(
                &store.db,
                "runner",
                Some("task"),
                2,
                true,
                true,
                true,
                capable,
                true,
                i64::MAX,
            )?;
            assert_eq!(inputs.len(), usize::from(capable));
            if let Some(input) = inputs.first() {
                assert!(matches!(&input.input.cause, IssueInputCause::ExternalFact {
                    mode: WatchMode::Wait, watch_id, fact, ..
                } if watch_id == "wait" && fact.review_passed == Some(true)));
            }
        }
        // A later wait for a gate already received still receives its own
        // verified confirmation, without replaying the canonical subscription fact.
        external::register(
            &store.db,
            "later",
            "issue",
            "task",
            &condition,
            WatchMode::Wait,
        )?;
        let frontier = store.pull_watch_frontier()?;
        finish(
            &mut store,
            sample('a', Some("approved"), &["alice"]),
            true,
            frontier,
        )?;
        store
            .db
            .execute("UPDATE external_batches SET due_at=0", [])?;
        store.release_external()?;
        assert!(store.db.prepare(
            "SELECT 1 FROM issue_inputs WHERE payload->>'watch_id'='later'
             AND payload->>'fact_id' != (SELECT fact_id FROM external_latest WHERE stream LIKE 'review:%')"
        )?.exists([])?);
        assert_eq!(count(&store.db, "issue_inputs")?, 2);
        Ok(())
    }

    #[test]
    fn review_precedence_follows_the_final_recipient_across_batches() -> Result<()> {
        for historical in [false, true] {
            for (terminal, with_wait) in [(false, false), (false, true), (true, false)] {
                for successor_first in [false, true] {
                    let mut store = fixture()?;
                    store.db.execute_batch(
                        "UPDATE tasks SET status='completed' WHERE id='task';
                         INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities,previous_task_id)
                           VALUES('next','issue','implementation','waiting','[]','[]','task');",
                    )?;
                    if terminal {
                        let contract = json!({
                            "placement": {"assignment_id":"next-claim","runner_id":"runner","host_id":"host",
                                "agent":{"id":"owner","category":"implementation","revision":"fixture"}},
                            "task_id":"next","issue_id":"issue","source_message_id":"source","chat_id":"main",
                            "work":{"title":"Title","objective":"Scope"}
                        });
                        store.db.execute(
                            "INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
                             VALUES('next-claim','next','runner',?,'accepted',0)",
                            [contract.to_string()],
                        )?;
                        store.db.execute(
                            "UPDATE tasks SET status='completed',current_assignment='next-claim' WHERE id='next'",
                            [],
                        )?;
                    }
                    if historical {
                        store
                            .db
                            .execute("INSERT INTO parked_tasks VALUES('task',NULL)", [])?;
                    }
                    let condition = ExternalCondition {
                        url: MR.into(),
                        event: ExternalKind::Review,
                        state: "approved".into(),
                        head_sha: Some("a".repeat(40)),
                        check: None,
                        run_id: None,
                        run_attempt: None,
                    };
                    external::register(
                        &store.db,
                        "optional",
                        "issue",
                        "task",
                        &condition,
                        WatchMode::Optional,
                    )?;
                    if with_wait {
                        external::register(
                            &store.db,
                            "next-wait",
                            "issue",
                            "next",
                            &condition,
                            WatchMode::Wait,
                        )?;
                    }
                    let frontier = store.pull_watch_frontier()?;
                    finish(&mut store, sample('a', None, &[]), true, frontier)?;
                    finish(
                        &mut store,
                        sample('a', Some("approved"), &["alice"]),
                        true,
                        frontier,
                    )?;
                    let required: String = store.db.query_row(
                        "SELECT id FROM external_watches WHERE task_id='next' AND mode='required'",
                        [],
                        |r| r.get(0),
                    )?;
                    let (mode, watch) = if with_wait {
                        ("wait", "next-wait")
                    } else {
                        ("required", required.as_str())
                    };
                    let order = if successor_first {
                        ["next", "task"]
                    } else {
                        ["task", "next"]
                    };
                    for (step, task) in order.into_iter().enumerate() {
                        external::release_task_deliveries(&store.db, task, false, None)?;
                        let inputs = store.db.prepare(
                            "SELECT task_id,payload->>'mode',payload->>'watch_id' FROM issue_inputs"
                        )?.query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        if step == 1 || successor_first {
                            let recipient = if terminal {
                                store.db.query_row(
                                    "SELECT id FROM tasks WHERE previous_task_id='next'",
                                    [],
                                    |r| r.get(0),
                                )?
                            } else {
                                "next".to_owned()
                            };
                            assert_eq!(inputs, [(recipient, mode.into(), watch.into())]);
                        } else {
                            assert!(inputs.is_empty(), "{inputs:?}");
                            if terminal && historical {
                                assert_eq!(count(&store.db, "tasks")?, 2);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn approval_on_a_backlog_link_is_attached_only_after_first_admission() -> Result<()> {
        let mut store = fixture()?;
        store.db.execute(
            "INSERT INTO issues(id,source_seq,title,objective) VALUES('backlog',1,'Queued','Scope')",
            [],
        )?;
        pull::bind(&store.db, "backlog", &PullRef::parse(MR).unwrap(), None)?;
        let frontier = store.pull_watch_frontier()?;
        finish(&mut store, sample('a', None, &[]), true, frontier)?;
        finish(
            &mut store,
            sample('a', Some("approved"), &["alice"]),
            true,
            frontier,
        )?;
        assert_eq!(count(&store.db, "tasks")?, 1);
        let (id, due): (String, i64) = store.db.query_row(
            "SELECT id,due_at FROM pull_review_pending WHERE issue_id='backlog'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        store.db.execute(
            "INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
             VALUES('new','backlog','implementation','awaiting_assignment','[]','[]')",
            [],
        )?;
        bind_first_task(&store.db, "backlog", "new")?;
        assert_eq!(count(&store.db, "pull_review_pending")?, 0);
        assert!(store.db.prepare(
            "SELECT 1 FROM external_deliveries d JOIN external_watches w ON w.id=d.watch_id
             JOIN external_batches b USING(task_id) WHERE d.id=?1 AND w.task_id='new' AND b.due_at=?2"
        )?.exists(params![id, due])?);
        Ok(())
    }
}
