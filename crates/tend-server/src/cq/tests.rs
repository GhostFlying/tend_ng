use super::*;
use serde_json::json;
use std::cell::Cell;

fn scope() -> Scope {
    Scope {
        pull: PullRef::parse("https://code.byted.org/example/repo/merge_requests/2").unwrap(),
        build: "12".into(),
        after_run: 0,
        generation: 1,
        watch_frontier: 1,
    }
}

#[test]
fn mismatched_build_or_mr_does_not_inspect_nodes() -> Result<()> {
    let scope = scope();
    for (id, mr) in [
        (13, scope.pull.url()),
        (12, scope.pull.url().replace("/2", "/3")),
    ] {
        let round = collect(
            &scope,
            Instant::now(),
            |args| {
                assert_eq!(args[1], "build-changes");
                Ok(
                    json!({"build":{"id":id,"phase":"FINISHED","status":"SUCCESS","workflow_run_ids":[3]},
                "changes":[{"external_id":"2","web_url":mr}]}),
                )
            },
            |_| panic!("foreign build"),
        )?;
        assert_eq!(round.error, Some("cq_build_mr_mismatch"));
        assert!(round.terminal.is_none());
    }
    Ok(())
}

#[test]
fn terminal_is_independent_and_verified_failures_publish_before_later_queries() -> Result<()> {
    let scope = scope();
    for (phase, status, list_error, result) in [
        ("RUNNING", "UNKNOWN", false, None),
        ("FINISHED", "FAILURE", false, Some("failure")),
        ("FINISHED", "SUCCESS", true, Some("success")),
    ] {
        let delivered = Cell::new(0);
        let round = collect(
            &scope,
            Instant::now() + Duration::from_secs(5),
            |args| match args[1] {
                "build-changes" => Ok(
                    json!({"build":{"id":12,"workflow_run_ids":[3,4],"phase":phase,"status":status},
                "changes":[{"external_id":"2","web_url":scope.pull.url()}]}),
                ),
                "workflow-runs" if list_error => Err("unavailable"),
                "workflow-runs" => Ok(
                    json!([{"id":3,"num":9,"workflow_name":"a"},{"id":4,"num":7,"workflow_name":"b"}]),
                ),
                "workflow-run-detail" if args[5] == "a" => Ok(
                    json!({"workflow_run_detail":{"id":3,"num":9,"workflow":{"name":"a"},"tags":[]},
                "failed_nodes":[{"node_run_id":10,"status":"Fail","node_name":"test"},{"node_run_id":11,"status":"Fail","node_name":"lint"}]}),
                ),
                "workflow-run-detail" => {
                    assert_eq!(delivered.get(), 2);
                    Err("unavailable")
                }
                _ => unreachable!(),
            },
            |facts| {
                assert!(facts.iter().all(|fact| fact.state == "node_failure"));
                delivered.set(facts.len());
                Ok(())
            },
        )?;
        assert_eq!(round.error, Some("unavailable"));
        assert_eq!(
            round.terminal.as_ref().map(|fact| fact.state.as_str()),
            result
        );
        assert_eq!(delivered.get(), if list_error { 0 } else { 2 });
    }
    Ok(())
}

#[test]
fn pass_cut_short_retains_first_unfinished_run_for_next_poll() -> Result<()> {
    let mut scope = scope();
    let mut order = Vec::new();
    for pass in 0..2 {
        let observed = std::cell::RefCell::new(Vec::new());
        let round = collect(
            &scope,
            Instant::now() + Duration::from_secs(1),
            |args| match args[1] {
                "build-changes" => Ok(
                    json!({"build":{"id":12,"phase":"RUNNING","workflow_run_ids":[1,2,3]},
                "changes":[{"external_id":"2","web_url":scope.pull.url()}]}),
                ),
                "workflow-runs" => Ok(
                    json!([{"id":1,"num":1,"workflow_name":"a"},{"id":2,"num":2,"workflow_name":"b"},
                {"id":3,"num":3,"workflow_name":"c"}]),
                ),
                "workflow-run-detail" => {
                    observed.borrow_mut().push(args[5].to_owned());
                    if pass == 0 && args[5] == "c" {
                        Err("cq_pass_timeout")
                    } else {
                        Err("cq_query_timeout")
                    }
                }
                _ => unreachable!(),
            },
            |_| unreachable!(),
        )?;
        scope.after_run = round.after_run;
        order.push(observed.into_inner());
    }
    assert_eq!(order, [["a", "b", "c"], ["c", "a", "b"]]);
    Ok(())
}
