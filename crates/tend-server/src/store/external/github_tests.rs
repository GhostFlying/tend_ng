use super::*;
use crate::{github, store::feishu_usage::tests::TempDir};
use std::{fs, os::unix::fs::PermissionsExt};

const URL: &str = "https://github.com/example/repo/pull/8";
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Fixture {
    dir: TempDir,
    store: Store,
    pull: GitHubPull,
}

impl Fixture {
    fn new() -> Result<Self> {
        let dir = TempDir::new()?;
        let store = Store::test_fixture(&dir.0.join("server.db"))?;
        store.db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text) VALUES ('source','main','test');
             INSERT INTO issues(id,source_seq,title,objective) VALUES ('issue',1,'PR owner','');
             INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
              VALUES ('owner','issue','work','waiting','[]','[]');",
        )?;
        let cli = dir.0.join("gh");
        fs::write(
            &cli,
            r#"#!/bin/sh
cd "$(dirname "$0")"
case "$*" in
    *graphql*mergeable*) cat pr.json ;;
    *graphql*sha=*) echo '{"data":{"repository":{"object":null}}}' ;;
    *repos/example/repo/actions/runs/51/attempts/*)
        if test -f actions-forbidden; then echo '{"status":"403"}'; exit 1; fi
        cat "attempt-${4##*/}.json" ;;
    *) exit 1 ;;
esac
"#,
        )?;
        fs::set_permissions(cli, fs::Permissions::from_mode(0o700))?;
        let pull = GitHubPull::parse(URL).unwrap();
        super::super::pull::ensure_observed(&store.db, &(&pull).into())?;
        Ok(Self { dir, store, pull })
    }

    fn pr(&self, mergeable: &str, ci: Option<&str>) -> Result<()> {
        let rollup = ci.map(|state| json!({"state":state}));
        fs::write(self.dir.0.join("pr.json"), json!({"data":{"repository":{"pullRequest":{
            "title":"fixture","state":"OPEN","isDraft":false,"headRefOid":SHA,"mergeable":mergeable,
            "commits":{"nodes":[{"commit":{"oid":SHA,"statusCheckRollup":rollup}}]}
        }}}}).to_string())?;
        Ok(())
    }

    fn attempt(&self, target: u32, actual: u32, pr: i64, sha: &str, state: &str) -> Result<()> {
        fs::write(self.dir.0.join(format!("attempt-{target}.json")), json!({
            "id":51,"run_attempt":actual,"head_sha":sha,"status":"completed","conclusion":state,
            "pull_requests":[{"number":pr,"base":{"repo":{"url":"https://api.github.com/repos/example/repo"}}}]
        }).to_string())?;
        Ok(())
    }

    fn poll(&mut self) -> Result<()> {
        let scope = self.store.github_watch_scope(&self.pull)?;
        let observation =
            github::observe(&self.dir.0.join("gh").into_os_string(), &self.pull, &scope);
        self.store.finish_pull(
            &(&self.pull).into(),
            observation,
            None,
            super::super::pull::WatchFrontier {
                watches: scope.frontier,
                links: i64::MAX,
            },
        )
    }

    fn watch(&self, id: &str, head: &str, attempt: Option<u32>, mode: WatchMode) -> Result<()> {
        let condition = ExternalCondition {
            url: URL.into(),
            event: ExternalKind::Ci,
            head_sha: Some(head.into()),
            state: if mode == WatchMode::Wait {
                "terminal"
            } else {
                "success"
            }
            .into(),
            run_id: attempt.map(|_| "51".into()),
            run_attempt: attempt,
            check: None,
        };
        register(&self.store.db, id, "issue", "owner", &condition, mode)
    }

    fn deliveries(&self, watch: &str) -> Result<Vec<ExternalFact>> {
        let mut q = self.store.db.prepare(
            "SELECT f.fact FROM external_deliveries d
            JOIN external_facts f ON f.id=d.fact_id WHERE d.watch_id=?1 ORDER BY d.rowid",
        )?;
        q.query_map([watch], |r| r.get::<_, String>(0))?
            .map(|r| Ok(serde_json::from_str(&r?)?))
            .collect()
    }

    fn reopen(&mut self) -> Result<()> {
        self.store = Store::open(&self.dir.0.join("server.db"))?;
        Ok(())
    }
}

#[test]
fn rerun_matches_only_confirmed_attempt_including_fast_completion() -> Result<()> {
    let mut f = Fixture::new()?;
    f.pr("MERGEABLE", Some("FAILURE"))?;
    f.watch("first", SHA, Some(1), WatchMode::Wait)?;
    f.attempt(1, 1, 8, SHA, "failure")?;
    f.poll()?;
    assert_eq!(f.deliveries("first")?[0].run_attempt, Some(1));

    for (attempt, conclusion) in [(2, "failure"), (3, "success"), (4, "cancelled")] {
        let wait = format!("wait-{attempt}");
        let sub = format!("success-{attempt}");
        // GitHub finished before registration. No intermediate pending fact is needed.
        f.attempt(attempt, attempt, 8, SHA, conclusion)?;
        f.watch(&wait, SHA, Some(attempt), WatchMode::Wait)?;
        f.watch(&sub, SHA, Some(attempt), WatchMode::Required)?;
        assert!(f.deliveries(&wait)?.is_empty());
        if attempt == 2 {
            for (old, pr, sha) in [(1, 8, SHA), (2, 9, SHA), (2, 8, "other")] {
                f.attempt(2, old, pr, sha, "success")?;
                f.poll()?;
                assert!(f.deliveries(&wait)?.is_empty());
            }
            f.attempt(2, 2, 8, SHA, conclusion)?;
        }
        f.poll()?;
        f.reopen()?;
        f.poll()?;
        // An exact subscription cannot acquire any more transitions after completion.
        assert!(f.store.github_watch_scope(&f.pull)?.attempts.is_empty());
        let facts = f.deliveries(&wait)?;
        assert_eq!(facts.len(), 1);
        assert_eq!(
            (&*facts[0].state, facts[0].run_attempt),
            (conclusion, Some(attempt))
        );
        assert_eq!(
            f.deliveries(&sub)?.len(),
            usize::from(conclusion == "success")
        );
    }
    Ok(())
}

#[test]
fn conflict_wakes_current_ci_wait_on_fresh_observation_without_any_check() -> Result<()> {
    let mut f = Fixture::new()?;
    f.pr("MERGEABLE", Some("SUCCESS"))?;
    f.poll()?;
    // Registration during an already running poll cannot use its snapshot.
    let stale = f.store.github_watch_scope(&f.pull)?;
    f.pr("CONFLICTING", None)?;
    let observation = github::observe(&f.dir.0.join("gh").into_os_string(), &f.pull, &stale);
    f.watch("waiting", SHA, None, WatchMode::Wait)?;
    f.watch("other-head", &"b".repeat(40), None, WatchMode::Wait)?;
    f.watch("only-success", SHA, None, WatchMode::Optional)?;
    f.store.finish_pull(
        &(&f.pull).into(),
        observation,
        None,
        super::super::pull::WatchFrontier {
            watches: stale.frontier,
            links: i64::MAX,
        },
    )?;
    assert!(f.deliveries("waiting")?.is_empty());
    f.pr("UNKNOWN", None)?;
    f.poll()?;
    assert!(f.deliveries("waiting")?.is_empty());
    f.pr("CONFLICTING", None)?;
    f.poll()?;
    f.watch("already-conflicts", SHA, None, WatchMode::Wait)?;
    f.reopen()?;
    f.poll()?;
    f.poll()?;
    for id in ["waiting", "already-conflicts"] {
        let facts = f.deliveries(id)?;
        assert_eq!(facts.len(), 1);
        assert_eq!(
            (facts[0].event, facts[0].state.as_str()),
            (ExternalKind::Pull, "conflicting")
        );
        assert_eq!(facts[0].head_sha.as_deref(), Some(SHA));
    }
    assert!(f.deliveries("other-head")?.is_empty());
    // The success subscription received only the earlier cached success.
    assert_eq!(f.deliveries("only-success")?.len(), 1);
    assert_eq!(f.deliveries("only-success")?[0].state, "success");
    assert_eq!(
        f.store
            .db
            .query_row("SELECT count(*) FROM external_route_deliveries", [], |r| {
                r.get::<_, usize>(0)
            })?,
        0
    );
    f.store
        .db
        .execute("UPDATE external_batches SET due_at=0", [])?;
    f.store.release_external()?;
    f.reopen()?;
    f.poll()?;
    f.store.release_external()?;
    let inputs: u32 = f.store.db.query_row(
        "SELECT count(*) FROM issue_inputs WHERE task_id='owner'
        AND payload->>'$.fact.event'='pull' AND payload->>'$.fact.state'='conflicting'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(inputs, 2); // One input for each of the two separate registrations.
    Ok(())
}

#[test]
fn confirmed_attempt_replays_for_new_subscription_during_pr_outage() -> Result<()> {
    let mut f = Fixture::new()?;
    f.pr("MERGEABLE", None)?;
    f.watch("original", SHA, Some(2), WatchMode::Wait)?;
    f.attempt(2, 2, 8, SHA, "success")?;
    f.poll()?;
    let fact_id: String = f.store.db.query_row(
        "SELECT fact_id FROM external_deliveries WHERE watch_id='original'",
        [],
        |r| r.get(0),
    )?;
    f.store
        .observe_pull(&(&f.pull).into(), Err("not_accessible"))?;
    f.watch("required", SHA, Some(2), WatchMode::Required)?;
    let route_condition = serde_json::from_value(json!({
        "url":URL,"event":"ci","state":"success","head_sha":SHA,"run_id":"51","run_attempt":2
    }))?;
    f.store.db.execute(
        "UPDATE chat_messages SET operation_id='source' WHERE id='source'",
        [],
    )?;
    f.store
        .require_external("explicit-route", "source", &route_condition)?;
    let routed: String = f.store.db.query_row(
        "SELECT fact_id FROM external_route_deliveries WHERE route_id='explicit-route'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(routed, fact_id);
    f.store.db.execute_batch("INSERT INTO archived_chats VALUES ('archive');
        INSERT INTO chat_messages(id,chat_id,text,operation_id) VALUES ('archived-source','archive','prior','op1'),
        ('retired-source','retired-discussion','prior','op2')")?;
    use crate::store::external_routing::Registration;
    assert!(matches!(
        f.store
            .require_external("archived-route", "archived-source", &route_condition)?,
        Registration::Saved(_)
    ));
    assert!(matches!(
        f.store
            .require_external("retired-route", "retired-source", &route_condition)?,
        Registration::Missing
    ));
    f.watch("next-attempt", SHA, Some(3), WatchMode::Required)?;
    f.reopen()?;
    f.poll()?;
    f.poll()?;
    let ids = f
        .store
        .db
        .prepare("SELECT fact_id FROM external_deliveries WHERE watch_id='required'")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(ids, [fact_id]);
    assert!(f.deliveries("next-attempt")?.is_empty());
    Ok(())
}

#[test]
fn missing_pr_association_is_one_diagnostic_until_verified_result() -> Result<()> {
    let mut f = Fixture::new()?;
    f.pr("MERGEABLE", None)?;
    f.watch("owner-wait", SHA, Some(2), WatchMode::Wait)?;
    f.watch("success-only", SHA, Some(2), WatchMode::Required)?;
    let path = f.dir.0.join("attempt-2.json");
    let mut response =
        json!({"id":51,"run_attempt":2,"head_sha":SHA,"status":"completed","conclusion":"success"});
    fs::write(&path, response.to_string())?;
    f.poll()?;
    f.reopen()?;
    response["pull_requests"] = json!([]);
    fs::write(&path, response.to_string())?;
    f.poll()?;
    let facts = f.deliveries("owner-wait")?;
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].state, "pr_association_unknown");
    assert_eq!(
        f.store
            .external_watches("issue")?
            .iter()
            .find(|w| w["id"] == "owner-wait")
            .unwrap()["state"],
        "active"
    );
    assert!(f.deliveries("success-only")?.is_empty());
    f.attempt(2, 2, 8, SHA, "success")?;
    f.poll()?;
    f.poll()?;
    assert_eq!(f.deliveries("success-only")?.len(), 1);
    assert_eq!(
        f.deliveries("owner-wait")?
            .iter()
            .map(|f| f.state.as_str())
            .collect::<Vec<_>>(),
        ["pr_association_unknown", "success"]
    );
    Ok(())
}

#[test]
fn verified_attempt_spans_registration_frontier_and_survives_late_actions_errors() -> Result<()> {
    let mut f = Fixture::new()?;
    f.pr("MERGEABLE", None)?;
    f.watch("first-sub", SHA, Some(2), WatchMode::Required)?;
    f.attempt(2, 2, 8, SHA, "success")?;
    let scope = f.store.github_watch_scope(&f.pull)?;
    let cli = f.dir.0.join("gh").into_os_string();
    let success = github::observe(&cli, &f.pull, &scope);
    f.watch("inflight-wait", SHA, Some(2), WatchMode::Wait)?;
    f.store.finish_pull(
        &(&f.pull).into(),
        success,
        None,
        super::super::pull::WatchFrontier {
            watches: scope.frontier,
            links: i64::MAX,
        },
    )?;
    assert_eq!(f.deliveries("inflight-wait")?[0].state, "success");

    // A normal refresh has no reason to read this attempt again. Apply even
    // an outstanding read of the old scope with PR readable and Actions denied.
    fs::write(f.dir.0.join("actions-forbidden"), "")?;
    assert!(f.store.github_watch_scope(&f.pull)?.attempts.is_empty());
    let denied = github::observe(&cli, &f.pull, &scope);
    assert_eq!(
        denied.as_ref().unwrap().checks.last().unwrap().state,
        "unavailable"
    );
    f.store.finish_pull(
        &(&f.pull).into(),
        denied,
        None,
        super::super::pull::WatchFrontier {
            watches: scope.frontier,
            links: i64::MAX,
        },
    )?;
    f.watch("late-sub", SHA, Some(2), WatchMode::Required)?;
    assert_eq!(f.deliveries("late-sub")?[0].state, "success");
    f.reopen()?;
    fs::remove_file(f.dir.0.join("actions-forbidden"))?;
    let repeated = github::observe(&cli, &f.pull, &scope);
    f.store.finish_pull(
        &(&f.pull).into(),
        repeated,
        None,
        super::super::pull::WatchFrontier {
            watches: scope.frontier,
            links: i64::MAX,
        },
    )?;
    assert_eq!(f.store.db.query_row(
        "SELECT count(*),count(DISTINCT watch_id),count(DISTINCT fact_id) FROM external_deliveries",
        [], |r| Ok((r.get::<_,u32>(0)?,r.get::<_,u32>(1)?,r.get::<_,u32>(2)?)))?, (3,3,1));
    Ok(())
}
