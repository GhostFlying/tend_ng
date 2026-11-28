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
    let mut store = Store::initialize(&fixture.file())?;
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
        request.occurrence = time.map(|millis| RequestOccurrence {
            millis,
            native: true,
        });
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
            occurrence: Some(RequestOccurrence {
                millis: time,
                native: false,
            }),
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
    let detail = page(&store, Some("root"), today)?;
    assert!(detail.get("total").is_none());
    assert_eq!(tokens(&detail["issues"][0]["direct"]), "7");
    assert_eq!(tokens(&detail["issues"][0]["subtree"]), "16");

    let rolling = Window::new(TokenRange::Last24Hours, zone, end).unwrap();
    assert_eq!(tokens(&page(&store, None, rolling)?["total"]), "648");
    let all = Window::new(TokenRange::All, zone, end).unwrap();
    assert_eq!(tokens(&page(&store, None, all)?["total"]), "1648");
    assert_eq!(
        tokens(&page(&store, Some("root"), all)?["issues"][0]["subtree"]),
        "16"
    );

    // A later receipt cannot move the original timestamp. A real same-key
    // usage disagreement is still quarantined in both cached read paths.
    let mut replay = at_start;
    replay.occurrence = Some(RequestOccurrence {
        millis: end + 1,
        native: false,
    });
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
fn sql_plans_seek_on_the_time_and_issue_indexes() -> Result<()> {
    let fixture = Fixture::new()?;
    let store = Store::initialize(&fixture.file())?;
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
