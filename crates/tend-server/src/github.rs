use protocol::{ExternalFact, ExternalKind, GitHubPull, PullFacts, WorkBranch};
use serde_json::Value;
use std::{
    ffi::OsString,
    io::Read,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const QUERY: &str = "query($owner:String!, $repo:String!, $number:Int!) {
  repository(owner:$owner, name:$repo) {
    pullRequest(number:$number) {
      title state isDraft mergeable headRefOid headRefName headRepository { nameWithOwner }
      reviewDecision latestOpinionatedReviews(first:100) {
        pageInfo { hasNextPage endCursor } nodes { state author { login __typename } }
      }
      commits(last:1) { nodes { commit { oid statusCheckRollup {
        state contexts(first:100) { nodes {
          ... on CheckRun { databaseId name status conclusion }
          ... on StatusContext { context state }
        } }
      } } } }
    }
  }
}";

const REVIEW_PAGE: &str = "query($owner:String!, $repo:String!, $number:Int!, $cursor:String!) {
  repository(owner:$owner, name:$repo) { pullRequest(number:$number) {
    state headRefOid reviewDecision
    latestOpinionatedReviews(first:100, after:$cursor) {
      pageInfo { hasNextPage endCursor } nodes { state author { login __typename } }
    }
  } }
}";

const CHECKS_AT_COMMIT: &str = "query($owner:String!, $repo:String!, $sha:GitObjectID!) {
  repository(owner:$owner, name:$repo) { object(oid:$sha) { ... on Commit {
    oid statusCheckRollup { state contexts(first:100) { nodes {
      ... on CheckRun { databaseId name status conclusion }
      ... on StatusContext { context state }
    } } }
  } } }
}";

#[derive(Default)]
pub struct WatchScope {
    pub frontier: i64,
    pub heads: Vec<String>,
    pub attempts: Vec<(String, String, u32)>,
}

pub fn observe(
    program: &OsString,
    pull: &GitHubPull,
    watched: &WatchScope,
) -> Result<crate::pull_worker::Observation, &'static str> {
    let (owner, repo) = pull.repository.split_once('/').ok_or("invalid_reference")?;
    let output = request(
        program,
        &[
            "api",
            "graphql",
            "--hostname",
            "github.com",
            "-f",
            &format!("query={QUERY}"),
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("repo={repo}"),
            "-F",
            &format!("number={}", pull.number),
        ],
    )?;
    let pr = &output["data"]["repository"]["pullRequest"];
    if pr.is_null() {
        return Err("not_accessible");
    }
    let title = pr["title"].as_str().ok_or("invalid_response")?.to_owned();
    let state = match pr["state"].as_str() {
        Some("OPEN") => "open",
        Some("CLOSED") => "closed",
        Some("MERGED") => "merged",
        _ => return Err("invalid_response"),
    }
    .to_owned();
    let draft = pr["isDraft"].as_bool().ok_or("invalid_response")?;
    let head_sha = pr["headRefOid"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("invalid_response")?
        .to_owned();
    let commit = &pr["commits"]["nodes"][0]["commit"];
    let ci = if commit["oid"] == head_sha {
        ci_summary(&commit["statusCheckRollup"])
    } else {
        None
    };
    let mut check_facts = if commit["oid"] == head_sha {
        checks(
            pull,
            &head_sha,
            &commit["statusCheckRollup"]["contexts"]["nodes"],
        )
    } else {
        Vec::new()
    };
    let head_repository = pr["headRepository"]["nameWithOwner"]
        .as_str()
        .map(str::to_ascii_lowercase);
    let check_repository = head_repository.as_deref().unwrap_or(&pull.repository);
    for sha in watched.heads.iter().filter(|sha| **sha != head_sha) {
        if let Ok(facts) = candidate_checks(program, check_repository, pull, sha) {
            check_facts.extend(facts);
        }
    }
    for (sha, run, attempt) in &watched.attempts {
        if let Some(fact) = workflow_attempt(program, pull, sha, run, *attempt) {
            check_facts.push(fact);
        }
    }
    // Omitted or incomplete review fields are not evidence of a withdrawal.
    let (review, approved_by, review_verified) = if let Some(reviews) =
        complete_reviews(pr, |cursor| {
            let response = request(
                program,
                &[
                    "api",
                    "graphql",
                    "--hostname",
                    "github.com",
                    "-f",
                    &format!("query={REVIEW_PAGE}"),
                    "-f",
                    &format!("owner={owner}"),
                    "-f",
                    &format!("repo={repo}"),
                    "-F",
                    &format!("number={}", pull.number),
                    "-f",
                    &format!("cursor={cursor}"),
                ],
            )
            .ok()?;
            Some(response["data"]["repository"]["pullRequest"].clone())
        }) {
        let (state, approvers) = review_status(pr["reviewDecision"].as_str(), &reviews);
        (state, approvers, true)
    } else {
        (None, Vec::new(), false)
    };
    Ok(crate::pull_worker::Observation {
        facts: PullFacts {
            title,
            state,
            draft,
            head_sha,
            review: review.map(str::to_owned),
            approved_by,
            ci: ci.map(str::to_owned),
            head_branch: pr["headRefName"].as_str().map(str::to_owned),
            head_repository,
            mergeable: match pr["mergeable"].as_str() {
                Some("CONFLICTING") => Some(false),
                Some("MERGEABLE") => Some(true),
                _ => None,
            },
            merge_commit_sha: None,
        },
        checks: check_facts,
        review_verified,
        ci_error: None,
    })
}

fn complete_reviews(pr: &Value, mut next: impl FnMut(&str) -> Option<Value>) -> Option<Vec<Value>> {
    let first = &pr["latestOpinionatedReviews"];
    let mut reviews = first["nodes"].as_array()?.clone();
    let mut info = first["pageInfo"].clone();
    let mut seen = std::collections::HashSet::new();
    // Bound the extra work without emitting a supposedly complete approval
    // list from a truncated or moving connection.
    while info["hasNextPage"] == true {
        let cursor = info["endCursor"].as_str()?.to_owned();
        if cursor.is_empty() || seen.len() == 9 || !seen.insert(cursor.clone()) {
            return None;
        }
        let page = next(&cursor)?;
        if page["headRefOid"] != pr["headRefOid"]
            || page["state"] != pr["state"]
            || page["reviewDecision"] != pr["reviewDecision"]
        {
            return None;
        }
        let connection = &page["latestOpinionatedReviews"];
        reviews.extend_from_slice(connection["nodes"].as_array()?);
        info = connection["pageInfo"].clone();
        info["hasNextPage"].as_bool()?;
    }
    Some(reviews)
}

fn review_status(decision: Option<&str>, reviews: &[Value]) -> (Option<&'static str>, Vec<String>) {
    let mut approved = Vec::new();
    let mut changes_requested = false;
    for review in reviews {
        if review["author"]["__typename"] == "Bot" {
            continue;
        }
        match review["state"].as_str() {
            Some("APPROVED") => {
                if let Some(login) = review["author"]["login"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                {
                    approved.push(login.to_owned());
                }
            }
            Some("CHANGES_REQUESTED") => changes_requested = true,
            _ => (),
        }
    }
    approved.sort_unstable();
    approved.dedup();
    let state = match decision {
        Some("CHANGES_REQUESTED") => Some("changes_requested"),
        Some("REVIEW_REQUIRED") => Some("review_required"),
        None if changes_requested => Some("changes_requested"),
        None | Some("APPROVED") if !approved.is_empty() => Some("approved"),
        _ => None,
    };
    (state, approved)
}

#[cfg(test)]
mod review_tests {
    use super::{complete_reviews, review_status};
    use serde_json::{Value, json};

    #[test]
    fn latest_human_opinions_and_branch_gate_determine_approval() {
        let mut pr = json!({"reviewDecision":null,"latestOpinionatedReviews":{"nodes":[]}});
        let read = |pr: &Value| {
            review_status(
                pr["reviewDecision"].as_str(),
                &complete_reviews(pr, |_| panic!("fixture fits one page")).unwrap_or_default(),
            )
        };
        assert_eq!(read(&json!({})), (None, vec![]));
        assert_eq!(read(&pr), (None, vec![]));
        pr["reviewDecision"] = json!("APPROVED");
        assert_eq!(read(&pr), (None, vec![]));
        pr["latestOpinionatedReviews"]["nodes"] = json!([
            {"state":"APPROVED","author":{"login":"zoe","__typename":"User"}},
            {"state":"APPROVED","author":{"login":"alice"}},
            {"state":"APPROVED","author":{"login":"zoe"}},
            {"state":"APPROVED","author":{"login":""}},
            {"state":"APPROVED","author":{"login":"bot","__typename":"Bot"}},
            {"state":"DISMISSED","author":{"login":"dismissed"}}
        ]);
        for (decision, expected) in [
            (json!("REVIEW_REQUIRED"), "review_required"),
            (json!("APPROVED"), "approved"),
            (json!(null), "approved"),
            (json!("CHANGES_REQUESTED"), "changes_requested"),
        ] {
            pr["reviewDecision"] = decision;
            assert_eq!(
                read(&pr),
                (Some(expected), vec!["alice".into(), "zoe".into()])
            );
        }
        pr["reviewDecision"] = json!(null);
        pr["latestOpinionatedReviews"]["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"state":"CHANGES_REQUESTED","author":{"login":"bob"}}));
        assert_eq!(read(&pr).0, Some("changes_requested"));
    }

    #[test]
    fn review_pages_require_the_same_head_and_gate() {
        let first = json!({"state":"OPEN","headRefOid":"head","reviewDecision":"APPROVED",
            "latestOpinionatedReviews":{"nodes":[{"author":{"login":"alice"},"state":"APPROVED"}],
                "pageInfo":{"hasNextPage":true,"endCursor":"next"}}});
        let mut second = json!({"state":"OPEN","headRefOid":"head","reviewDecision":"APPROVED",
            "latestOpinionatedReviews":{"nodes":[{"author":{"login":"zoe"},"state":"APPROVED"}],
                "pageInfo":{"hasNextPage":false}}});
        let all = complete_reviews(&first, |cursor| {
            assert_eq!(cursor, "next");
            Some(second.clone())
        })
        .unwrap();
        assert_eq!(review_status(Some("APPROVED"), &all).1, ["alice", "zoe"]);
        second["headRefOid"] = json!("advanced");
        assert!(complete_reviews(&first, |_| Some(second.clone())).is_none());
    }
}

fn workflow_attempt(
    program: &OsString,
    pull: &GitHubPull,
    sha: &str,
    run: &str,
    attempt: u32,
) -> Option<ExternalFact> {
    let endpoint = format!(
        "repos/{}/actions/runs/{run}/attempts/{attempt}",
        pull.repository
    );
    let result = read_json(program, &["api", "--hostname", "github.com", &endpoint]);
    let state = match result {
        Ok(value) => workflow_attempt_state(&value, pull, sha, run, attempt)?,
        Err("not_accessible") => "unavailable",
        Err(_) => return None,
    };
    Some(ExternalFact {
        url: pull.url(),
        event: ExternalKind::Ci,
        state: state.into(),
        head_sha: Some(sha.into()),
        check: None,
        run_id: Some(run.into()),
        run_attempt: Some(attempt),
        approved_by: Vec::new(),
        review_passed: None,
        cq_node: None,
    })
}

fn workflow_attempt_state(
    value: &Value,
    pull: &GitHubPull,
    sha: &str,
    run: &str,
    attempt: u32,
) -> Option<&'static str> {
    if value["id"].as_u64()?.to_string() != run
        || value["run_attempt"].as_u64()? != u64::from(attempt)
        || value["head_sha"] != sha
    {
        return None;
    }
    let Some(prs) = value["pull_requests"]
        .as_array()
        .filter(|prs| !prs.is_empty())
    else {
        return Some("pr_association_unknown");
    };
    let repo_url = format!("https://api.github.com/repos/{}", pull.repository);
    let associated = prs.iter().any(|pr| {
        pr["number"].as_i64() == Some(pull.number)
            && pr["base"]["repo"]["url"]
                .as_str()
                .is_some_and(|url| repo_url.eq_ignore_ascii_case(url))
    });
    if !associated {
        return None;
    }
    Some(match value["status"].as_str()? {
        "completed" => match value["conclusion"].as_str()? {
            "success" => "success",
            "cancelled" => "cancelled",
            "skipped" | "neutral" => "skipped",
            "failure" | "timed_out" | "action_required" | "startup_failure" | "stale" => "failure",
            _ => return None,
        },
        "queued" | "in_progress" | "pending" | "requested" | "waiting" => "pending",
        _ => return None,
    })
}

fn ci_summary(rollup: &Value) -> Option<&'static str> {
    match rollup["state"].as_str() {
        Some("SUCCESS") => Some("success"),
        Some("FAILURE" | "ERROR") => Some("failure"),
        Some("PENDING" | "EXPECTED") => Some("pending"),
        _ => None,
    }
}

fn candidate_checks(
    program: &OsString,
    repository: &str,
    pull: &GitHubPull,
    sha: &str,
) -> Result<Vec<ExternalFact>, &'static str> {
    let (owner, repo) = repository.split_once('/').ok_or("invalid_reference")?;
    let output = request(
        program,
        &[
            "api",
            "graphql",
            "--hostname",
            "github.com",
            "-f",
            &format!("query={CHECKS_AT_COMMIT}"),
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("repo={repo}"),
            "-f",
            &format!("sha={sha}"),
        ],
    )?;
    let commit = &output["data"]["repository"]["object"];
    if commit["oid"] != sha {
        return Ok(Vec::new());
    }
    let rollup = &commit["statusCheckRollup"];
    let mut facts = checks(pull, sha, &rollup["contexts"]["nodes"]);
    if let Some(state) = ci_summary(rollup) {
        facts.push(ExternalFact {
            url: pull.url(),
            event: ExternalKind::Ci,
            state: state.to_owned(),
            head_sha: Some(sha.to_owned()),
            check: None,
            run_id: None,
            run_attempt: None,
            approved_by: Vec::new(),
            review_passed: None,
            cq_node: None,
        });
    }
    Ok(facts)
}

fn checks(pull: &GitHubPull, head: &str, nodes: &Value) -> Vec<ExternalFact> {
    nodes
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let check = item["name"].as_str().or_else(|| item["context"].as_str())?;
            let state = match (
                item["status"].as_str(),
                item["conclusion"].as_str(),
                item["state"].as_str(),
            ) {
                (Some("COMPLETED"), Some("SUCCESS"), _) | (_, _, Some("SUCCESS")) => "success",
                (_, Some("CANCELLED"), _) => "cancelled",
                (_, Some("SKIPPED" | "NEUTRAL"), _) => "skipped",
                (
                    _,
                    Some("FAILURE" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE" | "STALE"),
                    _,
                )
                | (_, _, Some("ERROR" | "FAILURE")) => "failure",
                (Some("QUEUED" | "IN_PROGRESS" | "PENDING" | "WAITING" | "REQUESTED"), _, _)
                | (_, _, Some("PENDING" | "EXPECTED")) => "pending",
                _ => return None,
            };
            let run_id = item["databaseId"].as_i64().map(|id| id.to_string());
            Some(ExternalFact {
                url: pull.url(),
                event: ExternalKind::Ci,
                state: state.into(),
                head_sha: Some(head.to_owned()),
                check: Some(check.to_owned()),
                run_id,
                run_attempt: None,
                approved_by: Vec::new(),
                review_passed: None,
                cq_node: None,
            })
        })
        .collect()
}

pub fn find(program: &OsString, branch: &WorkBranch) -> Result<Option<GitHubPull>, &'static str> {
    let (owner, _) = branch
        .head_repository
        .split_once('/')
        .ok_or("invalid_reference")?;
    let response = request(
        program,
        &[
            "api",
            "--hostname",
            "github.com",
            "--method",
            "GET",
            &format!("repos/{}/pulls", branch.repository),
            "-f",
            "state=all",
            "-f",
            &format!("head={owner}:{}", branch.branch),
            "-F",
            "per_page=2",
        ],
    )?;
    let candidates = response.as_array().ok_or("invalid_response")?;
    match candidates.as_slice() {
        [] => Ok(None),
        [pr] if pr["head"]["ref"] == branch.branch
            && pr["head"]["repo"]["full_name"]
                .as_str()
                .is_some_and(|repo| repo.eq_ignore_ascii_case(&branch.head_repository)) =>
        {
            let number = pr["number"]
                .as_i64()
                .filter(|number| *number > 0)
                .ok_or("invalid_response")?;
            Ok(Some(GitHubPull {
                repository: branch.repository.clone(),
                number,
            }))
        }
        [_] => Ok(None),
        _ => Err("ambiguous"),
    }
}

fn request(program: &OsString, args: &[&str]) -> Result<Value, &'static str> {
    read_json(program, args).map_err(|e| {
        if e == "not_found" {
            "not_accessible"
        } else {
            e
        }
    })
}

fn read_json(program: &OsString, args: &[&str]) -> Result<Value, &'static str> {
    let mut child = Command::new(program)
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env_remove(protocol::TOKEN_ENV)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| "github_cli_unavailable")?;
    let mut stdout = child
        .stdout
        .take()
        .expect("GitHub CLI stdout pipe")
        .take(128 * 1024);
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("github_query_timeout");
            }
        }
    };
    let bytes = reader
        .join()
        .map_err(|_| "invalid_response")?
        .map_err(|_| "invalid_response")?;
    let output: Value = serde_json::from_slice(&bytes).map_err(|_| {
        if status.success() {
            "invalid_response"
        } else {
            "github_query_failed"
        }
    })?;
    if let Some(errors) = output["errors"]
        .as_array()
        .filter(|errors| !errors.is_empty())
    {
        if errors.iter().any(|error| {
            matches!(
                error["type"].as_str(),
                Some("FORBIDDEN" | "UNAUTHORIZED" | "NOT_FOUND")
            )
        }) {
            return Err("not_accessible");
        }
        return Err("github_query_failed");
    }
    if !status.success() {
        let code = output["status"]
            .as_str()
            .and_then(|value| value.parse::<i64>().ok())
            .or_else(|| output["status"].as_i64());
        if code == Some(404) {
            return Err("not_found");
        }
        if matches!(code, Some(401 | 403))
            || output["message"] == "Resource not accessible by integration"
            || output["message"] == "Resource not accessible by personal access token"
        {
            return Err("not_accessible");
        }
        return Err("github_query_failed");
    }
    Ok(output)
}
