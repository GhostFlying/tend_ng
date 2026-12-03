use super::*;
use crate::store::token_usage::tests::{
    Fixture, assignment, base, issue, native_run, observation, sync,
};
use serde_json::{Value, json, to_value};

fn overview(
    store: &Store,
    parent: Option<&str>,
    before: Option<&TokenOverviewCursor>,
) -> Result<Value> {
    Ok(to_value(store.token_overview(parent, before)?.unwrap())?)
}

#[test]
fn global_counts_direct_contributions_exactly_once_and_seeds_from_existing_rollups() -> Result<()> {
    let file = Fixture::new()?;
    let mut store = Store::initialize(&file.file())?;
    let empty = overview(&store, None, None)?;
    assert_eq!(empty["issues"], json!([]));
    assert_eq!(empty["total"]["started_runs"], 0);
    assert_eq!(empty["total"]["total_tokens"]["tokens"], Value::Null);
    base(&store.db)?;
    issue(&store.db, "root", None)?;
    issue(&store.db, "child", Some("root"))?;
    issue(&store.db, "grand", Some("child"))?;
    issue(&store.db, "other", None)?;
    issue(&store.db, "empty", None)?;
    for id in ["root", "child", "grand", "other"] {
        assignment(&store.db, id, id, "runner")?;
    }
    let root = native_run("run-root", "root");
    let child = native_run("run-child", "child");
    let grand = native_run("run-grand", "grand");
    let other = native_run("run-other", "other");
    let root_usage = observation(&root, 0, Some(i64::MAX));
    let child_usage = observation(&child, 0, Some(0));
    let grand_usage = observation(&grand, 0, Some(i64::MAX));
    sync(
        &mut store,
        "runner",
        &[root, child, grand, other],
        &[
            root_usage,
            child_usage.clone(),
            grand_usage.clone(),
            grand_usage,
        ],
    )?;
    let first = overview(&store, None, None)?;
    assert_eq!(
        first["total"]["total_tokens"],
        json!({"tokens": "18446744073709551614", "reported_requests": 3})
    );
    assert_eq!(first["total"]["observed_runs"], 3);
    assert_eq!(first["total"]["started_runs"], 4);
    assert_eq!(first["total"]["unobserved_no_usage"], 1);
    assert_eq!(first["issues"].as_array().unwrap().len(), 3);
    let children = overview(&store, Some("root"), None)?;
    assert!(children.get("total").is_none());
    let [child] = children["issues"].as_array().unwrap().as_slice() else {
        panic!("expected only the direct child")
    };
    assert_eq!(child["issue_id"], "child");
    assert_eq!(child["direct"]["total_tokens"]["tokens"], "0");
    assert_eq!(
        child["subtree"]["total_tokens"]["tokens"],
        i64::MAX.to_string()
    );
    assert_eq!(child["has_children"], true);
    assert_eq!(
        overview(&store, Some("child"), None)?["issues"][0]["issue_id"],
        "grand"
    );
    assert_eq!(overview(&store, Some("empty"), None)?["issues"], json!([]));
    assert!(store.token_overview(Some("absent"), None)?.is_none());

    assignment(&store.db, "other-metered", "other", "runner")?;
    let outside = native_run("run-other-metered", "other-metered");
    let outside_usage = observation(&outside, 0, Some(13));
    sync(&mut store, "runner", &[outside], &[outside_usage])?;
    let across_roots = overview(&store, None, None)?;
    assert_eq!(
        across_roots["total"]["total_tokens"],
        json!({"tokens": "18446744073709551627", "reported_requests": 4})
    );

    crate::store::remove_token_usage_overview_schema(&store.db)?;
    store.db.pragma_update(None, "user_version", 43)?;
    // Migration reads only the earlier rollups, independently of raw source facts.
    store.db.execute_batch("DELETE FROM token_requests;")?;
    let mut store = Store::initialize(&file.file())?;
    assert_eq!(overview(&store, None, None)?, across_roots);
    // Explicit rebuild is the operation that may consult raw facts.
    store.rebuild_token_usage(&protocol::TokenUsageScope::All)?;
    let rebuilt = overview(&store, None, None)?;
    assert_eq!(rebuilt["total"]["started_runs"], 5);
    assert_eq!(rebuilt["total"]["observed_runs"], 0);
    assert_eq!(rebuilt["total"]["total_tokens"]["tokens"], Value::Null);

    let mut conflict = child_usage.clone();
    conflict.event_id = "conflict".into();
    conflict.last.total_tokens = Some(2);
    sync(&mut store, "runner", &[], &[child_usage])?;
    assert_eq!(
        overview(&store, None, None)?["total"]["total_tokens"]["tokens"],
        "0"
    );
    sync(&mut store, "runner", &[], &[conflict])?;
    assert_eq!(overview(&store, None, None)?["total"], rebuilt["total"]);
    Ok(())
}

#[test]
fn keyset_pages_roots_and_direct_children_with_indexed_bounds() -> Result<()> {
    let file = Fixture::new()?;
    let store = Store::test_fixture(&file.file())?;
    base(&store.db)?;
    store.db.execute("INSERT INTO chat_messages (seq, id, chat_id, text) VALUES (2, 'new-source', 'fixture', 'New')", [])?;
    for n in 0..70 {
        issue(&store.db, &format!("root-{n:02}"), None)?;
        if n % 2 == 0 {
            store.db.execute(
                "UPDATE issues SET source_seq = 2 WHERE id = ?1",
                [format!("root-{n:02}")],
            )?;
        }
    }
    for n in 0..35 {
        issue(&store.db, &format!("child-{n:02}"), Some("root-00"))?;
    }
    issue(&store.db, "grandchild", Some("child-00"))?;
    store.db.execute(
        "UPDATE issues SET state = 'cancelled' WHERE id = 'root-00'",
        [],
    )?;
    for (parent, expected) in [
        (
            None,
            (0..70)
                .rev()
                .filter(|n| n % 2 == 0)
                .chain((0..70).rev().filter(|n| n % 2 == 1))
                .map(|n| format!("root-{n:02}"))
                .collect::<Vec<_>>(),
        ),
        (
            Some("root-00"),
            (0..35).rev().map(|n| format!("child-{n:02}")).collect(),
        ),
    ] {
        let mut actual = Vec::new();
        let mut before = None;
        for expected_page in expected.chunks(PAGE_SIZE) {
            let page = overview(&store, parent, before.as_ref())?;
            let issues = page["issues"].as_array().unwrap();
            assert_eq!(issues.len(), expected_page.len());
            actual.extend(
                issues
                    .iter()
                    .map(|issue| issue["issue_id"].as_str().unwrap().to_owned()),
            );
            assert_eq!(page.get("total").is_some(), parent.is_none());
            before = page["next_before"]
                .as_str()
                .map(|value| TokenOverviewCursor::decode(value).unwrap());
        }
        assert_eq!(actual, expected);
        assert!(before.is_none());
    }
    let plan = store
        .db
        .prepare(&format!("EXPLAIN QUERY PLAN {PAGE_QUERY}"))?
        .query_map(params![None::<&str>, 2, "root-24", PAGE_SIZE + 1], |row| {
            row.get::<_, String>(3)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert!(
        plan.iter().any(|step| step
            .contains("issues_token_usage_page (parent_issue_id=? AND (source_seq,id)<(?,?))")),
        "{plan:?}"
    );
    let page_scan = plan
        .iter()
        .position(|step| step == "SCAN p")
        .expect("materialized page scan");
    assert!(
        !plan[..page_scan]
            .iter()
            .any(|step| step.contains("TEMP B-TREE")),
        "unbounded sort before LIMIT: {plan:?}"
    );
    assert!(
        !plan.iter().any(|step| step.contains("token_requests")
            || step.contains("token_runs")
            || step.contains("token_issue_tree")),
        "{plan:?}"
    );
    Ok(())
}

fn dated_page(
    store: &Store,
    parent: Option<&str>,
    before: Option<&TokenOverviewCursor>,
    window: Window,
) -> Result<Value> {
    Ok(to_value(
        store.token_overview_at(parent, before, window)?.unwrap(),
    )?)
}

#[test]
fn finite_pages_are_filled_with_matches_and_continue_from_last_returned_key() -> Result<()> {
    use protocol::{RequestOccurrence, TokenRange};
    let fixture = Fixture::new()?;
    let mut store = Store::test_fixture(&fixture.file())?;
    base(&store.db)?;
    issue(&store.db, "z-parent", None)?;
    // The two levels reuse the same source_seq, testing the Issue ID tie-break.
    // Match 30 sparse rows near the front and one far beyond the first page.
    let end = chrono::DateTime::parse_from_rfc3339("2026-11-29T12:00:00Z")?.timestamp_millis();
    for prefix in ["root", "child"] {
        for n in 0..110 {
            let id = format!("{prefix}-{n:03}");
            issue(&store.db, &id, (prefix == "child").then_some("z-parent"))?;
            if !(n == 0 || n >= 50 && n % 2 == 0) {
                continue;
            }
            assignment(&store.db, &id, &id, "runner")?;
            let run = native_run(&format!("run-{id}"), &id);
            let mut usage = observation(&run, 0, Some(0));
            usage.occurrence = Some(RequestOccurrence::response(
                if n == 0 { end - 43_200_001 } else { end - 1 },
                true,
            ));
            sync(&mut store, "runner", &[run], &[usage])?;
        }
    }
    for (parent, prefix) in [(None, "root"), (Some("z-parent"), "child")] {
        for range in [TokenRange::Today, TokenRange::Last24Hours] {
            let window = Window::new(range, chrono_tz::UTC, end).unwrap();
            let first = dated_page(&store, parent, None, window)?;
            let rows = first["issues"].as_array().unwrap();
            let mut expected: Vec<String> = (50..110)
                .rev()
                .filter(|n| n % 2 == 0)
                .map(|n| format!("{prefix}-{n:03}"))
                .collect();
            if parent.is_none() {
                expected.insert(0, "z-parent".into());
            }
            let row_ids = |rows: &[Value]| {
                rows.iter()
                    .map(|row| row["issue_id"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            };
            assert_eq!(row_ids(rows), expected[..PAGE_SIZE]);
            if range == TokenRange::Today {
                let excluding_first = TokenOverviewCursor {
                    source_seq: 1,
                    issue_id: "z-parent".into(),
                };
                let exact = if parent.is_some() {
                    first.clone()
                } else {
                    dated_page(&store, parent, Some(&excluding_first), window)?
                };
                assert_eq!(exact["issues"].as_array().unwrap().len(), PAGE_SIZE);
                assert!(exact["next_before"].is_null(), "exactly full final page");
                if parent.is_some() {
                    continue;
                }
            }
            let cursor = TokenOverviewCursor::decode(first["next_before"].as_str().unwrap())
                .expect("another matching row");
            assert_eq!(cursor.source_seq, 1);
            assert_eq!(cursor.issue_id, expected[PAGE_SIZE - 1]);
            if range == TokenRange::Last24Hours {
                expected.push(format!("{prefix}-000"));
            }
            let second = dated_page(&store, parent, Some(&cursor), window)?;
            assert_eq!(
                row_ids(second["issues"].as_array().unwrap()),
                expected[PAGE_SIZE..]
            );
            assert!(second["next_before"].is_null());
            assert_eq!(first.get("total"), second.get("total"));
            assert_eq!(first.get("sources"), second.get("sources"));
        }
    }
    Ok(())
}

#[test]
fn finite_ranges_keep_matching_paths_and_requests_without_tokens_or_price() -> Result<()> {
    use crate::store::token_usage::system::{self, Source};
    use protocol::{RequestOccurrence, TokenCounts, TokenRange};
    let fixture = Fixture::new()?;
    let mut store = Store::test_fixture(&fixture.file())?;
    base(&store.db)?;
    for (id, parent) in [
        ("root", None),
        ("branch", Some("root")),
        ("missing-counts", Some("branch")),
        ("empty-grandchild", Some("branch")),
        ("empty-child", Some("root")),
        ("zero", None),
        ("legacy-child", Some("zero")),
        ("out-of-window", None),
        ("empty", None),
    ] {
        issue(&store.db, id, parent)?;
    }
    let end = chrono::DateTime::parse_from_rfc3339("2026-11-29T13:30:00+08:00")?.timestamp_millis();
    for (id, total, when) in [
        ("missing-counts", None, Some(end - 1)),
        ("zero", Some(0), Some(end - 1)),
        ("legacy-child", Some(5), None),
        ("out-of-window", Some(10), Some(end)),
    ] {
        assignment(&store.db, id, id, "runner")?;
        let run = native_run(&format!("run-{id}"), id);
        let mut usage = observation(&run, 0, total);
        usage.last = TokenCounts {
            total_tokens: total,
            ..TokenCounts::default()
        };
        if total.is_none() {
            usage.model = Some(protocol::TokenModel::Unresolved);
        }
        usage.occurrence = when.map(|millis| RequestOccurrence::response(millis, true));
        sync(&mut store, "runner", &[run], &[usage])?;
    }

    let process = codex_app::ProcessIdentity {
        pid: 1,
        started_at: "fixture".into(),
    };
    for (source, id, counts, millis) in [
        (
            Source::Router,
            "unknown-session",
            TokenCounts::default(),
            end - 1,
        ),
        (
            Source::Discussion,
            "zero-session",
            TokenCounts {
                total_tokens: Some(0),
                ..TokenCounts::default()
            },
            end - 1,
        ),
        (
            Source::DiscussionSummary,
            "later-session",
            TokenCounts {
                total_tokens: Some(90),
                ..TokenCounts::default()
            },
            end,
        ),
    ] {
        system::launch(&store.db, id, source, id, None, &process)?;
        system::bind(&store.db, id, id)?;
        store.record_agent_response(
            id,
            id,
            id,
            codex_app::usage::Response {
                id: format!("response-{id}"),
                meter: protocol::RequestMeter {
                    counts,
                    occurrence: Some(RequestOccurrence::response(millis, true)),
                    model: Some(protocol::TokenModel::Unresolved),
                    provider_counts: false,
                },
            },
        );
    }

    let zone = chrono_tz::Asia::Shanghai;
    for range in [
        TokenRange::Last24Hours,
        TokenRange::Today,
        TokenRange::Last7Days,
        TokenRange::ThisWeek,
        TokenRange::Last30Days,
        TokenRange::ThisMonth,
    ] {
        let window = Window::new(range, zone, end).unwrap();
        let page = dated_page(&store, None, None, window)?;
        let [zero, root] = page["issues"].as_array().unwrap().as_slice() else {
            panic!("expected only the matching roots: {}", page["issues"]);
        };
        assert_eq!(zero["issue_id"], "zero");
        assert_eq!(zero["direct"]["total_tokens"]["tokens"], "0");
        assert_eq!(zero["has_children"], false);
        assert_eq!(root["issue_id"], "root");
        assert_eq!(root["direct"]["reported_requests"], 0);
        assert_eq!(root["subtree"]["reported_requests"], 1);
        assert_eq!(root["has_children"], true);
        assert_eq!(page["total"]["reported_requests"], 4);
        let [runner, router, discussion] = page["sources"].as_array().unwrap().as_slice() else {
            panic!("expected only positive sources: {}", page["sources"]);
        };
        assert_eq!(runner["source"], "runner");
        assert_eq!(router["source"], "router");
        assert_eq!(router["usage"]["reported_requests"], 1);
        assert_eq!(router["usage"]["total_tokens"]["tokens"], Value::Null);
        assert_eq!(router["responses_without_usage"], 1);
        assert_eq!(discussion["source"], "discussion");
        assert_eq!(discussion["usage"]["total_tokens"]["tokens"], "0");
        let child = dated_page(&store, Some("root"), None, window)?;
        let [branch] = child["issues"].as_array().unwrap().as_slice() else {
            panic!("expected only the matching branch");
        };
        assert_eq!(branch["issue_id"], "branch");
        assert_eq!(branch["direct"]["reported_requests"], 0);
        assert_eq!(branch["has_children"], true);
        let grandchildren = dated_page(&store, Some("branch"), None, window)?;
        let [leaf] = grandchildren["issues"].as_array().unwrap().as_slice() else {
            panic!("expected only the matching grandchild");
        };
        assert_eq!(leaf["issue_id"], "missing-counts");
        assert_eq!(leaf["direct"]["reported_requests"], 1);
        assert_eq!(leaf["direct"]["total_tokens"]["tokens"], Value::Null);
        assert_eq!(leaf["direct"]["estimate"]["unpriced_requests"], 1);
        assert_eq!(leaf["has_children"], false);
        let none = dated_page(&store, Some("zero"), None, window)?;
        assert_eq!(none["issues"], json!([]));
        assert!(none["next_before"].is_null());
    }
    let empty = dated_page(
        &store,
        None,
        None,
        Window::new(TokenRange::Today, zone, end - 1).unwrap(),
    )?;
    assert_eq!(empty["issues"], json!([]));
    assert_eq!(empty["sources"], json!([]));
    assert_eq!(empty["total"]["reported_requests"], 0);
    assert!(empty["next_before"].is_null());

    let all = dated_page(
        &store,
        None,
        None,
        Window::new(TokenRange::All, zone, end).unwrap(),
    )?;
    assert_eq!(all["issues"].as_array().unwrap().len(), 4);
    assert_eq!(all["issues"][0]["has_children"], true);
    assert_eq!(all["sources"].as_array().unwrap().len(), 6);
    Ok(())
}
