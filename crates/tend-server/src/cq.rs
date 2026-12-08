use crate::codebase::{Query, command_json};
use anyhow::Result;
use protocol::{CqNode, ExternalFact, ExternalKind, PullRef};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    process::Command,
    time::{Duration, Instant},
};

pub struct Scope {
    pub pull: PullRef,
    pub build: String,
    pub after_run: i64,
    pub generation: i64,
    pub watch_frontier: i64,
}

#[derive(Default)]
pub struct Round {
    pub terminal: Option<ExternalFact>,
    pub error: Option<&'static str>,
    pub after_run: i64,
}

pub fn observe(
    program: &OsStr,
    scope: &Scope,
    active: impl Fn() -> Result<bool>,
    publish: impl FnMut(&[ExternalFact]) -> Result<()>,
) -> Result<Round> {
    let deadline = Instant::now() + Duration::from_secs(90);
    collect(
        scope,
        deadline,
        |args| {
            if !active().map_err(|_| "cq_scope_unavailable")? {
                return Err("cq_scope_withdrawn");
            }
            let call_deadline = Instant::now() + Duration::from_secs(30);
            command_json(
                Command::new(program).args(args),
                deadline.min(call_deadline),
                16 * 1024 * 1024,
            )
            .map_err(|error| match error {
                "codebase_cli_unavailable" => "cq_cli_unavailable",
                "codebase_query_failed" => "cq_query_failed",
                "codebase_query_timeout" if deadline < call_deadline => "cq_pass_timeout",
                "codebase_query_timeout" => "cq_query_timeout",
                other => other,
            })
        },
        publish,
    )
}

fn collect(
    scope: &Scope,
    deadline: Instant,
    query: impl Fn(&[&str]) -> Query<Value>,
    mut publish: impl FnMut(&[ExternalFact]) -> Result<()>,
) -> Result<Round> {
    let mut round = Round {
        after_run: scope.after_run,
        ..Round::default()
    };
    let runs = (|| {
        let response = query(&["job", "build-changes", "--build-id", &scope.build, "--json"])?;
        let build = &response["build"];
        if positive(&build["id"])?.to_string() != scope.build
            || !response["changes"].as_array().is_some_and(|changes| {
                changes.iter().any(|change| {
                    change["external_id"] == scope.pull.number.to_string()
                        && change["web_url"].as_str().and_then(PullRef::parse).as_ref()
                            == Some(&scope.pull)
                })
            })
        {
            return Err("cq_build_mr_mismatch");
        }
        match build["phase"].as_str() {
            Some("FINISHED") => {
                let state = match build["status"].as_str() {
                    Some("SUCCESS") => "success",
                    Some("FAILURE") => "failure",
                    Some("ABORTED") => "cancelled",
                    _ => return Err("unknown_cq_result"),
                };
                round.terminal = Some(scope.fact(state));
            }
            Some("RUNNING" | "PENDING") => (),
            _ => return Err("unknown_cq_phase"),
        }
        let mut expected = build["workflow_run_ids"]
            .as_array()
            .ok_or("invalid_workflow_runs")?
            .iter()
            .map(positive)
            .collect::<Query<BTreeSet<_>>>()?;
        if expected.is_empty() {
            return Ok(Vec::new());
        }
        let runs = query(&[
            "job",
            "workflow-runs",
            "--build-id",
            &scope.build,
            "--repo-name",
            &scope.pull.repository,
            "--json",
        ])?;
        let mut members = Vec::new();
        for run in runs.as_array().ok_or("invalid_workflow_runs")? {
            if let Some(id) = run["id"].as_i64()
                && expected.remove(&id)
            {
                members.push((id, run.clone()));
            }
        }
        if !expected.is_empty() {
            round.error = Some("cq_workflow_missing");
        }
        members.sort_by_key(|(id, _)| (*id <= scope.after_run, *id));
        Ok(members)
    })();
    match runs {
        Err(error) => round.error = Some(error),
        Ok(runs) => {
            for (id, run) in runs {
                if Instant::now() >= deadline {
                    round.error = Some("cq_query_timeout");
                    break;
                }
                let mut facts = Vec::new();
                if let Err(error) = collect_workflow(scope, id, &run, &query, &mut facts) {
                    round.error = Some(error);
                    if matches!(
                        error,
                        "cq_pass_timeout" | "cq_scope_withdrawn" | "cq_scope_unavailable"
                    ) {
                        break;
                    }
                }
                if !facts.is_empty() {
                    publish(&facts)?;
                }
                round.after_run = id;
            }
        }
    }
    Ok(round)
}

fn collect_workflow(
    scope: &Scope,
    run_id: i64,
    run: &Value,
    query: impl Fn(&[&str]) -> Query<Value>,
    facts: &mut Vec<ExternalFact>,
) -> Query<()> {
    let workflow = run["workflow_name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .ok_or("invalid_workflow")?;
    let number = positive(&run["num"])?;
    let response = query(&[
        "job",
        "workflow-run-detail",
        "--repo-name",
        &scope.pull.repository,
        "--workflow",
        workflow,
        "--run-number",
        &number.to_string(),
        "--failed-node",
        "--failed-node-status",
        "Fail",
        "--json",
    ])?;
    let detail = &response["workflow_run_detail"];
    let tags = detail["tags"].as_array().ok_or("invalid_workflow")?;
    let tag = |name| {
        tags.iter()
            .find(|tag| tag["tag"] == name)
            .and_then(|tag| tag["value"].as_str())
    };
    if detail["id"] != run_id
        || detail["num"] != number
        || detail["workflow"]["name"] != workflow
        || tag("cq_build_id").is_some_and(|build| build != scope.build)
    {
        return Err("cq_workflow_mismatch");
    }
    let tested_sha = tag("commit")
        .filter(|sha| {
            matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .map(str::to_ascii_lowercase);
    let nodes = match response.get("failed_nodes") {
        Some(Value::Null) => return Ok(()),
        Some(Value::Array(nodes)) => nodes,
        _ => return Err("invalid_failed_nodes"),
    };
    for node in nodes {
        if node["status"] != "Fail" {
            return Err("invalid_failed_nodes");
        }
        let mut fact = scope.fact("node_failure");
        fact.check = Some(
            node["node_name"]
                .as_str()
                .ok_or("invalid_failed_node")?
                .to_owned(),
        );
        fact.cq_node = Some(CqNode {
            workflow: workflow.to_owned(),
            workflow_run_id: run_id,
            run_number: number,
            node_run_id: positive(&node["node_run_id"])?,
            tested_sha: tested_sha.clone(),
        });
        facts.push(fact);
    }
    Ok(())
}

fn positive(value: &Value) -> Query<i64> {
    value
        .as_i64()
        .filter(|number| *number > 0)
        .ok_or("invalid_cq_id")
}

impl Scope {
    fn fact(&self, state: &str) -> ExternalFact {
        ExternalFact {
            url: self.pull.url(),
            event: ExternalKind::Cq,
            state: state.into(),
            head_sha: None,
            check: None,
            run_id: Some(self.build.clone()),
            run_attempt: None,
            approved_by: Vec::new(),
            review_passed: None,
            cq_node: None,
        }
    }
}

#[cfg(test)]
mod tests;
