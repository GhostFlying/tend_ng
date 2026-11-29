use super::*;

#[test]
fn feishu_legacy_request_start_fixture() -> Result<()> {
    let file = Fixture::new()?;
    let mut store = Store::initialize(&file.file())?;
    let day0 = chrono::DateTime::parse_from_rfc3339("2026-11-23T16:00:00Z")?.to_utc();
    for day in 0..4 {
        for slot in 0..46 {
            let id = format!("legacy-{day}-{slot}");
            let launched = day0 + chrono::TimeDelta::seconds(day * 86_400 + slot * 1_919);
            launch(
                &store.db,
                &id,
                Source::Feishu,
                &id,
                None,
                &codex_app::ProcessIdentity {
                    pid: 11,
                    started_at: launched.format("%a %b %e %T %Y").to_string(),
                },
            )?;
            bind(&store.db, &id, "turn")?;
            let mut request = response("response", Some(1_000));
            request.meter.counts.input_tokens = Some(1_000);
            request.meter.counts.output_tokens = Some(0);
            request.meter.model = Some(TokenModel::Response(
                if slot % 2 == 0 {
                    "gpt-6.2-sol"
                } else {
                    "gpt-6.2-astra"
                }
                .into(),
            ));
            store.record_agent_response(&id, &id, "turn", request);
        }
    }
    // Export the pre-feature shape for the isolated Server/CLI migration
    // fixture. The application owns the backfill and all aggregation.
    let initial = root_page(&store)?;
    assert_eq!(initial["total"]["reported_requests"], 184);
    assert_eq!(initial["total"]["total_tokens"]["tokens"], "184000");
    assert_eq!(initial["total"]["models"].as_array().unwrap().len(), 2);
    if let Some(dest) = std::env::var_os("TEND_REQUEST_START_FIXTURE_DB") {
        store.db.execute_batch(
            "DROP TABLE token_feishu_rejected_native_keys;
             ALTER TABLE token_feishu_attempt_launch DROP COLUMN turn_sent_ms;
             ALTER TABLE token_feishu_attempt_launch DROP COLUMN turn_completed;
             DROP INDEX token_agent_attempts_turn;
             PRAGMA user_version=62;",
        )?;
        store
            .db
            .execute("VACUUM INTO ?1", [Path::new(&dest).to_str().unwrap()])?;
    } else {
        let job = protocol::StartTokenBackfill {
            job_id: "fixture".into(),
            scope: protocol::TokenUsageScope::All,
            policy: Default::default(),
        };
        store.start_token_backfill(&job)?;
        history::drain(&mut store, Path::new("/fixture/router"), None)?;
        let status = store.token_backfill_status(&job.job_id, 0)?.unwrap();
        assert_eq!(status["server"][0]["attempts"], 184);
        assert_eq!(
            status["server"][0]["detail"],
            "ephemeral_no_history_time_reconciled"
        );
        assert_eq!(root_page(&store)?, initial);
    }
    Ok(())
}

#[test]
fn feishu_request_start_needs_one_confirmed_request_and_loses_to_exact_evidence() -> Result<()> {
    use protocol::{RequestOccurrence, RequestStartSource::*};

    let file = Fixture::new()?;
    let mut store = Store::initialize(&file.file())?;
    let process = codex_app::ProcessIdentity {
        pid: 11,
        started_at: "Mon Nov 23 15:59:59 2026".into(),
    };
    let legacy_start =
        chrono::DateTime::parse_from_rfc3339("2026-11-23T15:59:59Z")?.timestamp_millis();
    for scenario in [
        "legacy-single",
        "legacy-exact",
        "legacy-multi",
        "legacy-shared",
        "legacy-invalid",
        "legacy-conflict",
        "legacy-no-count",
        "legacy-empty",
        "modern-single",
        "modern-not-completed",
        "modern-no-send",
        "modern-multi",
    ] {
        if scenario.starts_with("legacy") {
            let missing = codex_app::ProcessIdentity {
                pid: 11,
                started_at: "invalid".into(),
            };
            launch(
                &store.db,
                scenario,
                Source::Feishu,
                scenario,
                None,
                if scenario == "legacy-invalid" {
                    &missing
                } else {
                    &process
                },
            )?;
        } else {
            store.start_feishu_metering(
                scenario,
                scenario,
                &process,
                Path::new("/fixture/feishu"),
                "fixture",
                None,
            )?;
            if scenario != "modern-no-send" {
                store.record_feishu_turn_sent(scenario, legacy_start + 1)?;
                store.record_feishu_turn_sent(scenario, legacy_start + 2)?;
            }
        }
        bind(&store.db, scenario, "turn")?;
        let mut request = response("response", (scenario != "legacy-no-count").then_some(40));
        if scenario == "legacy-exact" {
            request.meter.occurrence =
                Some(RequestOccurrence::response(legacy_start + 1_000, false));
        }
        if scenario != "legacy-empty" {
            // Duplicate exact identity remains one request.
            store.record_agent_response(
                scenario,
                scenario,
                "turn",
                Response {
                    id: request.id.clone(),
                    meter: request.meter.clone(),
                },
            );
            store.record_agent_response(scenario, scenario, "turn", request);
        }
        if scenario.ends_with("-multi") {
            store.record_agent_response(scenario, scenario, "turn", response("second", Some(10)));
            assert!(
                agent_meter(&store.db, (scenario, "turn", "second"))?
                    .unwrap()
                    .occurrence
                    .is_none()
            );
        }
        if scenario == "legacy-shared" {
            attempt(&store, "duplicate", Source::Feishu, scenario, "turn")?;
        }
        if scenario == "legacy-conflict" {
            store.record_agent_response(scenario, scenario, "turn", response("response", Some(50)));
        }
        if scenario.starts_with("modern") {
            assert!(
                agent_meter(&store.db, (scenario, "turn", "response"))?
                    .unwrap()
                    .occurrence
                    .is_none()
            );
            if scenario != "modern-not-completed" {
                store.complete_feishu_metering(scenario)?;
            }
        }
    }
    let before = root_page(&store)?;
    let job = protocol::StartTokenBackfill {
        job_id: "historical-time".into(),
        scope: protocol::TokenUsageScope::All,
        policy: Default::default(),
    };
    let occurrence = |store: &Store, id: &str| -> Result<Option<RequestOccurrence>> {
        Ok(agent_meter(&store.db, (id, "turn", "response"))?.and_then(|meter| meter.occurrence))
    };
    for _ in 0..2 {
        store.start_token_backfill(&job)?;
        history::drain(&mut store, Path::new("/fixture/router"), None)?;
        assert_eq!(root_page(&store)?, before);
        assert_eq!(
            occurrence(&store, "legacy-single")?,
            Some(RequestOccurrence::request_start(
                legacy_start,
                FeishuEphemeralProcessStart
            ))
        );
        assert_eq!(
            occurrence(&store, "modern-single")?,
            Some(RequestOccurrence::request_start(
                legacy_start + 1,
                FeishuTurnSent
            ))
        );
        assert_eq!(
            occurrence(&store, "legacy-exact")?,
            Some(RequestOccurrence::response(legacy_start + 1_000, false))
        );
        for id in [
            "legacy-multi",
            "legacy-shared",
            "legacy-invalid",
            "legacy-conflict",
            "legacy-no-count",
            "legacy-empty",
            "modern-not-completed",
            "modern-no-send",
            "modern-multi",
        ] {
            assert_eq!(occurrence(&store, id)?, None, "{id}");
        }
    }

    // Later exact time wins even after midnight. Replays without an
    // occurrence and a new history job cannot restore the earlier estimate.
    let daily = |store: &Store, cutoff: i64| -> Result<Value> {
        let query = format!("range=today&time_zone=Asia%2FShanghai&as_of={cutoff}");
        let (status, page) =
            crate::token_usage_api::overview(store, &tiny_http::Method::Get, &query)?;
        assert_eq!(status, 200);
        Ok(page["total"].clone())
    };
    let midnight = legacy_start + 1_000;
    assert_eq!(daily(&store, midnight - 1)?["total_tokens"]["tokens"], "80");
    assert_eq!(daily(&store, midnight + 1)?["total_tokens"]["tokens"], "40");
    let mut exact = response("response", Some(40));
    let exact_time = Some(RequestOccurrence::response(midnight, false));
    exact.meter.occurrence = exact_time;
    store.record_agent_response("legacy-single", "legacy-single", "turn", exact);
    store.record_agent_response(
        "legacy-single",
        "legacy-single",
        "turn",
        response("response", Some(40)),
    );
    store.start_token_backfill(&protocol::StartTokenBackfill {
        job_id: "rescan".into(),
        ..job
    })?;
    history::drain(&mut store, Path::new("/fixture/router"), None)?;
    assert_eq!(occurrence(&store, "legacy-single")?, exact_time);
    assert_eq!(daily(&store, midnight - 1)?["total_tokens"]["tokens"], "40");
    assert_eq!(daily(&store, midnight + 1)?["total_tokens"]["tokens"], "80");
    assert_eq!(root_page(&store)?, before);

    // Advancing from one response to multiple revokes only fallback times.
    store.record_agent_child_response(
        "modern-single",
        ("modern-single", "turn"),
        ("child", "child-turn"),
        response("response", Some(1)),
    );
    assert_eq!(occurrence(&store, "modern-single")?, None);
    store.complete_feishu_metering("modern-single")?;
    assert_eq!(occurrence(&store, "modern-single")?, None);
    store.record_agent_response(
        "legacy-single",
        "legacy-single",
        "turn",
        response("late", Some(1)),
    );
    assert_eq!(occurrence(&store, "legacy-single")?, exact_time);
    Ok(())
}

#[test]
fn feishu_history_reconciles_identity_and_time_even_when_native_counts_are_rejected() -> Result<()>
{
    use protocol::RequestOccurrence;
    use std::fs;

    let fixture = Fixture::new()?;
    let db_path = fixture.file();
    let mut store = Store::initialize(&db_path)?;
    let home = db_path.with_file_name("feishu-home");
    let sessions = home.join("sessions");
    fs::create_dir_all(&sessions)?;
    let home = home.canonicalize()?;
    let midnight = chrono::DateTime::parse_from_rfc3339("2026-11-23T16:00:00Z")?.timestamp_millis();
    let usage = || {
        let mut reported = response("first", Some(40));
        reported.meter.counts.input_tokens = Some(40);
        reported.meter.counts.output_tokens = Some(0);
        reported
    };
    for id in [
        "same-key",
        "invalid-same-key",
        "other-key",
        "child-key",
        "first-seen-native",
        "first-clean-native",
        "first-scan-conflict",
    ] {
        store.start_feishu_metering(
            id,
            id,
            &codex_app::ProcessIdentity {
                pid: 99_999_999,
                started_at: "fixture".into(),
            },
            &home,
            "gpt-6.2-sol",
            None,
        )?;
        store.bind_feishu_metering(id, "turn")?;
        store.record_feishu_turn_sent(id, midnight - 1_000)?;
        if !id.starts_with("first-") {
            store.record_agent_response(id, id, "turn", usage());
        }
        store.complete_feishu_metering(id)?;
    }
    store.record_agent_response(
        "first-scan-conflict",
        "first-scan-conflict",
        "turn",
        usage(),
    );
    let initial = root_page(&store)?;
    let daily = |store: &Store, after: bool| -> Result<Value> {
        let cutoff = midnight + if after { 10_000 } else { -1 };
        let query = format!("range=today&time_zone=Asia%2FShanghai&as_of={cutoff}");
        let (status, page) =
            crate::token_usage_api::overview(store, &tiny_http::Method::Get, &query)?;
        assert_eq!(status, 200);
        Ok(page["total"].clone())
    };
    assert_eq!(daily(&store, false)?["total_tokens"]["tokens"], "160");
    assert_eq!(daily(&store, true)?["reported_requests"], 0);

    let rollout =
        |thread: &str| sessions.join(format!("rollout-2026-11-23T16-00-00-{thread}.jsonl"));
    let write = |thread, lines: &[Value]| -> Result<()> {
        fs::write(
            rollout(thread),
            lines
                .iter()
                .map(|line| format!("{line}\n"))
                .collect::<String>(),
        )?;
        Ok(())
    };
    let native = |thread: &str, turn: &str, key: &str, total: i64, timestamp: Option<&str>| {
        json!({
            "type": "token_usage_record", "timestamp": timestamp, "payload": {
                "thread_id": thread, "turn_id": turn, "response_id": key,
                "session_id": "child-key", "root_turn_id": "turn",
                "usage": { "total_tokens": total },
                "thread_token_usage": { "total_tokens": 100 },
            },
        })
    };
    for id in ["same-key", "first-scan-conflict"] {
        let time = (id != "first-scan-conflict").then_some("2026-11-23T16:00:01Z");
        write(
            id,
            &[
                native(id, "turn", "first", 51, time),
                native(id, "turn", "first", 50, time),
            ],
        )?;
    }
    for id in [
        "invalid-same-key",
        "first-seen-native",
        "first-clean-native",
    ] {
        write(
            id,
            &[native(
                id,
                "turn",
                "first",
                -1,
                Some("2026-11-23T16:00:01Z"),
            )],
        )?;
    }
    // A distinct proven key with malformed usage must still disqualify the
    // attempt's shared start. It need not have a valid native occurrence.
    write(
        "other-key",
        &[native("other-key", "turn", "second", -1, None)],
    )?;
    write(
        "child",
        &[
            json!({"type":"session_meta","payload":{
            "id":"child","session_id":"child-key","source":{"subagent":{}}}}),
            native(
                "child",
                "child-turn",
                "first",
                -1,
                Some("2026-11-23T16:00:02Z"),
            ),
        ],
    )?;
    let history = |store: &mut Store, id: &str| -> Result<Value> {
        store.start_token_backfill(&protocol::StartTokenBackfill {
            job_id: id.to_owned(),
            scope: protocol::TokenUsageScope::All,
            policy: Default::default(),
        })?;
        history::drain(store, &home, None)?;
        Ok(store.token_backfill_status(id, 0)?.unwrap()["server"].clone())
    };
    let status = history(&mut store, "native-conflict")?;
    assert_eq!(status[0]["detail"], "invalid_native_keys");
    assert_eq!(status[0]["attempts"], 7);
    let occurrence = |store: &Store, id| -> Result<Option<RequestOccurrence>> {
        Ok(agent_meter(&store.db, (id, "turn", "first"))?.and_then(|meter| meter.occurrence))
    };
    let native_time = Some(RequestOccurrence::response(midnight + 1_000, true));
    assert_eq!(occurrence(&store, "same-key")?, native_time);
    assert_eq!(occurrence(&store, "invalid-same-key")?, native_time);
    for id in [
        "other-key",
        "child-key",
        "first-scan-conflict",
        "first-seen-native",
        "first-clean-native",
    ] {
        assert_eq!(occurrence(&store, id)?, None, "{id}");
    }
    assert_eq!(root_page(&store)?, initial);
    assert_eq!(daily(&store, false)?["reported_requests"], 0);
    assert_eq!(daily(&store, true)?["total_tokens"]["tokens"], "80");
    let reject_count: i64 = store.db.query_row(
        "SELECT count(*) FROM token_feishu_rejected_native_keys",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(reject_count, 7);
    let child_time: i64 = store.db.query_row(
        "SELECT native_ms FROM token_feishu_rejected_native_keys
         WHERE attempt='child-key' AND thread='child' AND turn='child-turn' AND response='first'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(child_time, midnight + 2_000);

    // Replaying without the files, including across restart, cannot infer
    // the disproved start again. A later usable copy inherits its exact time.
    fs::remove_dir_all(&sessions)?;
    drop(store);
    let mut store = Store::initialize(&db_path)?;
    history(&mut store, "missing-rescan")?;
    assert_eq!(daily(&store, false)?["reported_requests"], 0);
    assert_eq!(root_page(&store)?, initial);
    store.record_agent_response("first-seen-native", "first-seen-native", "turn", usage());
    assert_eq!(occurrence(&store, "first-seen-native")?, native_time);
    assert_eq!(daily(&store, true)?["total_tokens"]["tokens"], "120");
    assert_eq!(root_page(&store)?["total"]["total_tokens"]["tokens"], "240");

    // Clean native evidence can resolve a rejected same key. The formerly
    // unseen second root/child keys remain known and do not disappear.
    fs::create_dir_all(&sessions)?;
    write(
        "first-scan-conflict",
        &[native("first-scan-conflict", "turn", "first", 40, None)],
    )?;
    write(
        "first-seen-native",
        &[native("first-seen-native", "turn", "first", 40, None)],
    )?;
    let latest = root_page(&store)?;
    history(&mut store, "resolved")?;
    assert_eq!(root_page(&store)?, latest);
    assert_eq!(daily(&store, false)?["total_tokens"]["tokens"], "40");
    assert_eq!(daily(&store, true)?["total_tokens"]["tokens"], "120");
    assert_eq!(occurrence(&store, "first-seen-native")?, native_time);
    assert_eq!(occurrence(&store, "other-key")?, None);
    assert_eq!(occurrence(&store, "child-key")?, None);

    // The first accepted meter can also be a clean native record with no
    // timestamp. Resolving the gap must transfer its stored time atomically.
    write(
        "first-clean-native",
        &[native("first-clean-native", "turn", "first", 40, None)],
    )?;
    history(&mut store, "clean-first-meter")?;
    assert_eq!(occurrence(&store, "first-clean-native")?, native_time);
    assert_eq!(daily(&store, false)?["total_tokens"]["tokens"], "40");
    assert_eq!(daily(&store, true)?["total_tokens"]["tokens"], "160");
    assert_eq!(root_page(&store)?["total"]["total_tokens"]["tokens"], "280");
    Ok(())
}
