use super::*;
use crate::store::{
    Store,
    token_usage::{
        system::{self, Source},
        tests::{Fixture, assignment, base, issue, native_run, observation, sync},
    },
};
use codex_app::usage::Response;
use protocol::{RequestOccurrence, TokenCounts, TokenModel, TokenUsageScope};
use serde_json::{Value, to_value};
use tiny_http::Method;

fn ms(text: &str) -> i64 {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .timestamp_millis()
}

#[test]
fn rolling_and_local_calendar_ranges_share_one_cutoff() {
    use TokenRange::*;
    let end = ms("2026-11-01T16:12:34.123Z"); // Monday in Shanghai, Sunday in New York.
    let start = |range, zone| Window::new(range, zone, end).unwrap().starts_at;
    let shanghai = chrono_tz::Asia::Shanghai;
    assert_eq!(start(All, shanghai), None);
    assert_eq!(start(Last24Hours, shanghai), Some(end - 86_400_000));
    assert_eq!(start(Last7Days, shanghai), Some(end - 7 * 86_400_000));
    assert_eq!(start(Last30Days, shanghai), Some(end - 30 * 86_400_000));
    assert_eq!(start(Today, shanghai), Some(ms("2026-11-01T16:00:00Z")));
    assert_eq!(start(ThisWeek, shanghai), start(Today, shanghai));
    assert_eq!(start(ThisMonth, shanghai), Some(ms("2026-10-31T16:00:00Z")));

    let new_york = chrono_tz::America::New_York;
    assert_eq!(start(Last24Hours, new_york), start(Last24Hours, shanghai));
    assert_eq!(start(Today, new_york), Some(ms("2026-11-01T04:00:00Z")));
    assert_eq!(start(ThisWeek, new_york), Some(ms("2026-10-26T04:00:00Z")));
    assert_eq!(start(ThisMonth, new_york), start(Today, new_york));

    let gap = Window::new(
        Today,
        chrono_tz::America::Sao_Paulo,
        ms("2018-11-04T04:00:00Z"),
    )
    .unwrap();
    assert_eq!(gap.starts_at, Some(ms("2018-11-04T03:00:00Z")));
}

fn row<'a>(page: &'a Value, collection: &str, field: &str, key: &str) -> &'a Value {
    page[collection]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry[field] == key)
        .unwrap()
}

#[test]
fn date_range_reports_request_totals_sources_prices_tree_and_legacy_gaps() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut store = Store::test_fixture(&fixture.file())?;
    base(&store.db)?;
    issue(&store.db, "root", None)?;
    issue(&store.db, "child", Some("root"))?;
    issue(&store.db, "grand", Some("child"))?;
    for id in ["root", "child", "grand"] {
        assignment(&store.db, id, id, "runner")?;
    }
    let end = ms("2026-11-01T17:00:00Z");
    let start = ms("2026-11-01T16:00:00Z");
    let root = native_run("root-run", "root");
    let child = native_run("child-run", "child");
    let grand = native_run("grand-run", "grand");
    let metered = |run, id, time: Option<i64>, total: i64, priced: bool| {
        let mut request = observation(run, id, Some(total));
        request.occurrence = time.map(|millis| RequestOccurrence::response(millis, true));
        request.last = if priced {
            TokenCounts::from_fields([Some(total), Some(total - 4), Some(3), None, Some(4), None])
        } else {
            request.last
        };
        if priced {
            request.provider_counts = true;
            request.model = Some(TokenModel::Response("gpt-6.2-sol".into()));
        }
        request
    };
    let before = metered(&root, 1, Some(start - 1), 100, true);
    let at_start = metered(&root, 2, Some(start), 20, true);
    let at_end = metered(&root, 3, Some(end), 300, true);
    let unknown = metered(&root, 4, None, 1000, false);
    let child_usage = metered(&child, 1, Some(end - 1), 7, false);
    let grand_usage = metered(&grand, 1, Some(start + 50), 9, true);
    // All responses including the prior date are delivered in the same batch.
    sync(
        &mut store,
        "runner",
        &[root, child, grand],
        &[
            before,
            at_start.clone(),
            at_end,
            unknown,
            child_usage.clone(),
            grand_usage,
        ],
    )?;
    let process = codex_app::ProcessIdentity {
        pid: 1,
        started_at: "fixture".into(),
    };
    system::launch(
        &store.db,
        "router",
        Source::Router,
        "router-thread",
        None,
        &process,
    )?;
    system::bind(&store.db, "router", "router-turn")?;
    let agent = |id: &str, total, time| Response {
        id: id.into(),
        meter: RequestMeter {
            occurrence: Some(RequestOccurrence::response(time, false)),
            counts: TokenCounts {
                total_tokens: Some(total),
                ..TokenCounts::default()
            },
            model: Some(TokenModel::Unresolved),
            provider_counts: false,
        },
    };
    store.record_agent_response(
        "router",
        "router-thread",
        "router-turn",
        agent("out", 501, start - 1),
    );
    store.record_agent_response(
        "router",
        "router-thread",
        "router-turn",
        agent("in", 11, start + 1),
    );
    store.record_agent_response(
        "router",
        "router-thread",
        "router-turn",
        agent("at-end", 600, end),
    );
    let zone = chrono_tz::Asia::Shanghai;
    let today = Window::new(TokenRange::Today, zone, end).unwrap();
    let page = |store: &Store, parent, window| -> Result<Value> {
        Ok(to_value(
            store.token_overview_at(parent, None, window)?.unwrap(),
        )?)
    };
    let current = page(&store, None, today)?;
    let tokens = |usage: &Value| usage["total_tokens"]["tokens"].clone();
    let root_row = row(&current, "issues", "issue_id", "root");
    let source = |key| row(&current, "sources", "source", key)["usage"].clone();
    assert_eq!(tokens(&current["total"]), "47");
    assert_eq!(current["total"]["reported_requests"], 4);
    assert_eq!(current["total"]["estimate"]["unpriced_requests"], 2);
    assert!(current["total"]["estimate"]["usd"].as_str().is_some());
    assert_eq!(current["total"]["started_runs"], 0);
    assert_eq!(current["total"]["models"].as_array().unwrap().len(), 2);
    assert_eq!(tokens(&source("router")), "11");
    assert_eq!(tokens(&source("runner")), "36");
    assert_eq!(tokens(&root_row["direct"]), "20");
    assert_eq!(tokens(&root_row["subtree"]), "36");
    let sample =
        |usage: &Value| row(usage, "models", "model", "gpt-6.2-sol")["cache_hit_sample"].clone();
    let paired = serde_json::json!({"requests":2,"input_tokens":"21","cached_input_tokens":"6"});
    assert_eq!(sample(&current["total"]), paired);
    assert_eq!(sample(&source("runner")), paired);
    assert_eq!(sample(&root_row["subtree"]), paired);
    assert_eq!(sample(&root_row["direct"])["input_tokens"], "16");
    let detail = page(&store, Some("root"), today)?;
    assert!(detail.get("total").is_none());
    assert_eq!(tokens(&detail["issues"][0]["direct"]), "7");
    assert_eq!(tokens(&detail["issues"][0]["subtree"]), "16");

    let rolling = Window::new(TokenRange::Last24Hours, zone, end).unwrap();
    assert_eq!(tokens(&page(&store, None, rolling)?["total"]), "648");
    let all = Window::new(TokenRange::All, zone, end).unwrap();
    assert_eq!(tokens(&page(&store, None, all)?["total"]), "1648");
    assert_eq!(
        sample(&page(&store, None, all)?["total"]),
        serde_json::json!({"requests":3,"input_tokens":"117","cached_input_tokens":"9"})
    );
    assert_eq!(
        tokens(&page(&store, Some("root"), all)?["issues"][0]["subtree"]),
        "16"
    );

    // A later receipt cannot move the original timestamp. A real same-key
    // usage disagreement is still quarantined in both cached read paths.
    let mut replay = at_start;
    replay.occurrence = Some(RequestOccurrence::response(end + 1, false));
    sync(&mut store, "runner", &[], &[replay])?;
    let mut conflict = child_usage;
    conflict.last.total_tokens = Some(100);
    sync(&mut store, "runner", &[], &[conflict])?;
    assert_eq!(tokens(&page(&store, None, today)?["total"]), "40");
    store.rebuild_token_usage(&TokenUsageScope::All)?;
    assert_eq!(tokens(&page(&store, None, today)?["total"]), "40");

    let (status, response) = crate::token_usage_api::overview(
        &store,
        &Method::Get,
        &format!("range=today&time_zone=Asia%2FShanghai&as_of={end}"),
    )?;
    assert_eq!(status, 200);
    assert_eq!(response["window"]["starts_at"], start);
    assert_eq!(response["window"]["as_of"], end);
    assert_eq!(response["window"]["time_zone"], "Asia/Shanghai");
    assert!(
        crate::token_usage_api::overview(&store, &Method::Get, "")?
            .1
            .get("window")
            .is_none()
    );
    for query in [
        "range=yesterday",
        "as_of=-1",
        "time_zone=+08:00",
        "range=today&range=all",
    ] {
        assert_eq!(
            crate::token_usage_api::overview(&store, &Method::Get, query)?.0,
            400
        );
    }
    Ok(())
}

#[test]
fn overlapping_keys_keep_issue_ownership_and_one_effective_time() -> Result<()> {
    let boundary = ms("2026-01-03T00:00:00Z");
    let time = |after: bool, native| {
        Some(RequestOccurrence::response(
            boundary + if after { 1 } else { -1 },
            native,
        ))
    };
    for agent_first in [true, false] {
        for (issue_time, agent_time, compatible, day) in [
            (None, time(false, false), true, Some(0)),
            (time(true, false), time(false, true), true, Some(0)),
            (time(true, true), time(false, false), true, Some(1)),
            (time(true, true), time(false, true), true, Some(0)),
            (time(true, true), time(true, false), true, Some(1)),
            (time(true, true), None, true, Some(1)),
            (None, time(false, true), false, None),
        ] {
            let fixture = Fixture::new()?;
            let mut store = Store::test_fixture(&fixture.file())?;
            base(&store.db)?;
            issue(&store.db, "root", None)?;
            issue(&store.db, "child", Some("root"))?;
            assignment(&store.db, "job", "child", "runner")?;
            let run = native_run("run", "job");
            let thread = run.thread_id.as_deref().unwrap();
            let turn = run.turn_id.as_deref().unwrap();
            let mut copy = observation(&run, 1, Some(11));
            copy.occurrence = issue_time;
            copy.last = TokenCounts::from_fields([Some(11), Some(9), Some(0), None, Some(2), None]);
            copy.provider_counts = true;
            copy.model = Some(TokenModel::Response("gpt-6.2-sol".into()));
            system::launch(
                &store.db,
                "attempt",
                Source::Router,
                thread,
                None,
                &codex_app::ProcessIdentity {
                    pid: 1,
                    started_at: "fixture".into(),
                },
            )?;
            system::bind(&store.db, "attempt", turn)?;
            let agent = |store: &Store| {
                store.record_agent_response(
                    "attempt",
                    thread,
                    turn,
                    Response {
                        id: copy.response_id.clone(),
                        meter: RequestMeter {
                            occurrence: agent_time,
                            counts: TokenCounts {
                                total_tokens: Some(if compatible { 11 } else { 22 }),
                                ..copy.last
                            },
                            provider_counts: true,
                            model: copy.model.clone(),
                        },
                    },
                )
            };
            if agent_first {
                agent(&store);
            }
            sync(
                &mut store,
                "runner",
                std::slice::from_ref(&run),
                std::slice::from_ref(&copy),
            )?;
            if !agent_first {
                agent(&store);
            }
            let page = |store: &Store, range, end, parent| {
                let window = Window::new(range, chrono_tz::UTC, end).unwrap();
                to_value(
                    store
                        .token_overview_at(parent, None, window)
                        .unwrap()
                        .unwrap(),
                )
                .unwrap()
            };
            let ends = [boundary, boundary + 1_000];
            for (index, end) in ends.into_iter().enumerate() {
                // At midnight "today" is already the new day, so use the
                // half-open rolling date for the first day instead.
                let range = if index == 0 {
                    TokenRange::Last24Hours
                } else {
                    TokenRange::Today
                };
                let overview = page(&store, range, end, None);
                let selected = day == Some(index);
                let total = &overview["total"];
                assert_eq!(
                    total["reported_requests"],
                    i64::from(selected),
                    "{overview}"
                );
                assert_eq!(total["estimate"]["usd"].is_string(), selected, "{overview}");
                assert_eq!(total["estimate"]["unpriced_requests"], 0);
                let branch = page(&store, range, end, Some("root"));
                if selected {
                    assert_eq!(total["total_tokens"]["tokens"], "11");
                    assert_eq!(total["models"][0]["model"], "gpt-6.2-sol");
                    let [runner] = overview["sources"].as_array().unwrap().as_slice() else {
                        panic!("the shadowed source must not appear: {overview}");
                    };
                    assert_eq!(runner["source"], "runner");
                    assert_eq!(&runner["usage"], total);
                    let root = row(&overview, "issues", "issue_id", "root");
                    assert_eq!(root["direct"]["reported_requests"], 0);
                    assert_eq!(&root["subtree"], total);
                    assert_eq!(&branch["issues"][0]["direct"], total);
                    assert_eq!(&branch["issues"][0]["subtree"], total);
                } else {
                    assert_eq!(overview["issues"], serde_json::json!([]));
                    assert_eq!(overview["sources"], serde_json::json!([]));
                    assert_eq!(branch["issues"], serde_json::json!([]));
                }
                let slice = Window::new(range, chrono_tz::UTC, end).unwrap().slice();
                let projected = root_issues(&store.db, None, &slice)?;
                assert_eq!(
                    projected.shared.get("router").copied(),
                    selected.then_some(1)
                );
            }
            let pinned = page(&store, TokenRange::All, boundary, Some("root"));
            assert_eq!(
                pinned["issues"][0]["direct"]["reported_requests"],
                i64::from(day != Some(1))
            );
            let all = page(&store, TokenRange::All, boundary + 1_000, None);
            assert_eq!(all["total"]["total_tokens"]["tokens"], "11");
            let router = row(&all, "sources", "source", "router");
            assert_eq!(router["usage"]["reported_requests"], 0);
            assert_eq!(router["shared_issue_responses"], 1);
            store.rebuild_token_usage(&TokenUsageScope::All)?;
            assert_eq!(page(&store, TokenRange::All, boundary + 1_000, None), all);
        }
    }
    Ok(())
}

#[test]
fn sql_plans_seek_on_the_time_and_issue_indexes() -> Result<()> {
    let fixture = Fixture::new()?;
    let store = Store::test_fixture(&fixture.file())?;
    let explain = |sql: &str, params| -> Result<String> {
        let mut query = store.db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let lines = query
            .query_map(params, |row| row.get::<_, String>(3))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(lines.join("\n"))
    };
    let root = explain(ROOT_REQUESTS, params![10, 20])?;
    assert!(
        root.contains("token_requests_occurrence (<expr>>? AND <expr><?)"),
        "{root}"
    );
    let page = explain(PAGE_REQUESTS, params![10, 20, "[\"child\"]"])?;
    assert!(page.contains("token_runs_by_issue (issue_id=?)"), "{page}");
    assert!(
        page.contains("token_requests_run_occurrence (run_id=? AND <expr>>? AND <expr><?)"),
        "{page}"
    );
    assert!(
        root.contains("token_agent_shared_occurrence (<expr>>? AND <expr><?)"),
        "{root}"
    );
    assert!(
        page.contains("token_requests_run_agent_occurrence (run_id=? AND agent_occurrence_ms>? AND agent_occurrence_ms<?)"),
        "{page}"
    );
    assert!(!page.contains("token_agent_shared_occurrence"), "{page}");
    Ok(())
}

#[test]
fn branch_agent_time_cache_migrates_and_tracks_both_ledgers() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut store = Store::initialize(&fixture.file())?;
    base(&store.db)?;
    issue(&store.db, "root", None)?;
    issue(&store.db, "child", Some("root"))?;
    assignment(&store.db, "job", "child", "runner")?;
    let run = native_run("run", "job");
    let thread = run.thread_id.as_deref().unwrap();
    let turn = run.turn_id.as_deref().unwrap();
    let milli = ms("2026-01-02T03:04:05Z");
    let borrowed = |store: &Store| -> Result<Option<i64>> {
        Ok(store.db.query_row(
            "SELECT agent_occurrence_ms FROM token_requests WHERE response_id='resp-1'",
            [],
            |row| row.get(0),
        )?)
    };
    let branch_count = |store: &Store| -> Result<Option<i64>> {
        let window = Window::new(TokenRange::Today, chrono_tz::UTC, milli + 1).unwrap();
        let page = to_value(
            store
                .token_overview_at(Some("root"), None, window)?
                .unwrap(),
        )?;
        Ok(page["issues"][0]["direct"]["reported_requests"].as_i64())
    };
    let mut copy = observation(&run, 1, Some(11));
    system::launch(
        &store.db,
        "attempt",
        Source::Router,
        thread,
        None,
        &codex_app::ProcessIdentity {
            pid: 1,
            started_at: "fixture".into(),
        },
    )?;
    system::bind(&store.db, "attempt", turn)?;
    let agent = |store: &Store, total, ms, native| {
        store.record_agent_response(
            "attempt",
            thread,
            turn,
            Response {
                id: "resp-1".into(),
                meter: RequestMeter {
                    occurrence: Some(RequestOccurrence::response(ms, native)),
                    counts: TokenCounts {
                        total_tokens: Some(total),
                        ..TokenCounts::default()
                    },
                    model: None,
                    provider_counts: true,
                },
            },
        );
    };
    agent(&store, 11, milli, false);
    sync(
        &mut store,
        "runner",
        std::slice::from_ref(&run),
        std::slice::from_ref(&copy),
    )?;
    assert_eq!(borrowed(&store)?, Some(milli));
    assert_eq!(branch_count(&store)?, Some(1));

    // Preserve the original schema-61 ledger and amputate only the new
    // cache schema, as a preexisting candidate DB would appear to migration.
    store.db.execute_batch(
        "DROP TRIGGER token_request_bind_agent_occurrence;
         DROP TRIGGER token_agent_occurrence_insert;
         DROP TRIGGER token_agent_occurrence_update;
         DROP TRIGGER token_agent_occurrence_delete;
         DROP INDEX token_requests_run_agent_occurrence;
         ALTER TABLE token_requests DROP COLUMN agent_occurrence_ms;
         PRAGMA user_version = 61;",
    )?;
    drop(store);
    let mut store = Store::initialize(&fixture.file())?;
    assert_eq!(borrowed(&store)?, Some(milli));
    assert_eq!(branch_count(&store)?, Some(1));
    agent(&store, 11, milli + 86_400_000, true);
    assert_eq!(borrowed(&store)?, Some(milli + 86_400_000));
    assert_eq!(branch_count(&store)?, None);
    agent(&store, 12, milli, true);
    assert_eq!(borrowed(&store)?, None);
    assert_eq!(branch_count(&store)?, None);

    store
        .db
        .execute("UPDATE token_agent_requests SET conflict=NULL", [])?;
    assert_eq!(borrowed(&store)?, Some(milli));
    assert_eq!(branch_count(&store)?, Some(1));
    store.db.execute("DELETE FROM token_requests", [])?;
    copy.event_id = "replacement-copy".into();
    sync(&mut store, "runner", &[], &[copy])?;
    assert_eq!(borrowed(&store)?, Some(milli));
    assert_eq!(branch_count(&store)?, Some(1));
    store.db.execute("DELETE FROM token_agent_requests", [])?;
    assert_eq!(borrowed(&store)?, None);
    assert_eq!(branch_count(&store)?, None);
    Ok(())
}

#[test]
fn branch_lookup_steps_do_not_grow_with_unrelated_or_out_of_window_overlaps() -> Result<()> {
    use rusqlite::StatementStatus::VmStep;

    let fixture = Fixture::new()?;
    let mut store = Store::test_fixture(&fixture.file())?;
    base(&store.db)?;
    issue(&store.db, "root", None)?;
    for issue_id in ["target", "unrelated"] {
        issue(&store.db, issue_id, Some("root"))?;
        assignment(&store.db, issue_id, issue_id, "runner")?;
        let run = native_run(issue_id, issue_id);
        system::launch(
            &store.db,
            issue_id,
            Source::Router,
            run.thread_id.as_deref().unwrap(),
            None,
            &codex_app::ProcessIdentity {
                pid: 1,
                started_at: "fixture".into(),
            },
        )?;
        system::bind(&store.db, issue_id, run.turn_id.as_deref().unwrap())?;
        sync(&mut store, "runner", &[run], &[])?;
    }
    let seed = |run, offset, n, time| -> Result<()> {
        let tx = store.db.unchecked_transaction()?;
        tx.execute(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<?3)
             INSERT INTO token_requests (thread_id, turn_id, response_id, run_id, last, observed_at)
             SELECT 'thread-'||?1, 'turn-'||?1, format('%08d',?2+i), ?1, '{\"total_tokens\":11}', 0 FROM n",
            params![run, offset, n],
        )?;
        tx.execute(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<?3)
             INSERT INTO token_agent_requests (thread, turn, response, meter, shadowed)
             SELECT 'thread-'||?1, 'turn-'||?1, format('%08d',?2+i),
                 json_object('total_tokens', 11, 'occurrence', json_object('millis', ?4, 'native', json('true'))), 1
             FROM n",
            params![run, offset, n, time],
        )?;
        tx.commit()?;
        Ok(())
    };
    seed("target", 0, 1, 15)?;
    let read = || -> Result<i32> {
        let mut stmt = store.db.prepare(PAGE_REQUESTS)?;
        {
            let mut rows = stmt.query(params![10, 20, "[\"target\"]"])?;
            let row = rows.next()?.expect("one same-window target");
            assert_eq!(row.get_ref(0)?.as_str()?, "target");
            assert_eq!(projected_meter(row, 2)?.0.occurrence.unwrap().millis, 15);
            assert!(rows.next()?.is_none());
        }
        Ok(stmt.get_status(VmStep))
    };
    let base_steps = read()?;
    seed("unrelated", 0, 10_000, 15)?;
    let other_10k = read()?;
    seed("unrelated", 10_000, 90_000, 15)?;
    let other_100k = read()?;
    seed("target", 1, 100_000, 9)?;
    let other_and_old_100k = read()?;
    println!(
        "branch VM steps: baseline={base_steps}, other_10k={other_10k}, other_100k={other_100k}, other_and_old_100k={other_and_old_100k}"
    );
    // A seek may end on another Run's key instead of at the end of the index.
    assert!(other_10k <= base_steps + 2);
    assert_eq!([other_100k, other_and_old_100k], [other_10k; 2]);
    Ok(())
}

#[test]
#[ignore = "synthetic range-query benchmark; run in release mode"]
fn scans_only_the_selected_span_of_the_durable_cache() -> Result<()> {
    use std::time::Instant;

    let fixture = Fixture::new()?;
    let mut store = Store::initialize(&fixture.file())?;
    base(&store.db)?;
    issue(&store.db, "root", None)?;
    assignment(&store.db, "job", "root", "runner")?;
    sync(&mut store, "runner", &[native_run("bench-run", "job")], &[])?;
    let end = ms("2026-11-01T17:00:00Z");
    let day = 86_400_000_i64;
    // 500k clean cached responses distributed over 150 days. No application
    // ledger rebuild or native history is involved in any query.
    store.db.execute(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<500000)
         INSERT INTO token_requests (thread_id, turn_id, response_id, run_id, last, observed_at)
         SELECT 'thread-bench-run', 'turn-bench-run', format('%08d',i), 'bench-run',
           json_object('total_tokens', 200, 'input_tokens', 150, 'cached_input_tokens', 10,
                       'output_tokens', 50, 'provider_counts', json('true'),
                       'occurrence', json_object('millis', ?1 - i * ?2, 'native', json('true')),
                       'model', json_object('source', 'response', 'id', 'gpt-6.2-sol')),
           0 FROM n",
        params![end, 150 * day / 500_000],
    )?;
    for range in [
        TokenRange::Last24Hours,
        TokenRange::Last7Days,
        TokenRange::Last30Days,
    ] {
        let window = Window::new(range, chrono_tz::Asia::Shanghai, end).unwrap();
        let before = Instant::now();
        let got = to_value(store.token_overview_at(None, None, window)?.unwrap())?;
        let requests = got["total"]["reported_requests"].as_i64().unwrap();
        let expected = (end - window.starts_at.unwrap()) / (150 * day / 500_000);
        assert_eq!(requests, expected);
        println!("{range:?}: {requests} requests in {:?}", before.elapsed());
    }
    Ok(())
}
