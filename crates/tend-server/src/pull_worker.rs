use crate::{codebase, codebase_comments, github, store::Store};
use protocol::{BranchResult, ExternalFact, PullFacts, PullProvider};
use std::{
    ffi::OsString,
    thread,
    time::{Duration, Instant},
};

pub(crate) struct Observation {
    pub facts: PullFacts,
    pub checks: Vec<ExternalFact>,
    // A verified snapshot can have neither an approver nor a gate to report.
    pub review_verified: bool,
    pub ci_error: Option<&'static str>,
}

pub fn spawn(mut store: Store, provider: PullProvider, program: OsString) {
    // A provider that is unavailable or slow must not delay the other's observations.
    thread::spawn(move || {
        loop {
            let result = (|| {
                let Some(pull) = store.due_pull(provider)? else {
                    return Ok(false);
                };
                let frontier = store.pull_watch_frontier()?;
                let (observation, lifecycle_sample, frontier) = match pull.github() {
                    Some(github_pull) => {
                        let watched = store.github_watch_scope(&github_pull)?;
                        (
                            github::observe(&program, &github_pull, &watched),
                            None,
                            frontier.with_watches(watched.frontier),
                        )
                    }
                    None => {
                        let (sample, detail) = store.read_mr_detail(
                            &program,
                            &pull,
                            Instant::now() + codebase::TIMEOUT,
                        )?;
                        let observation =
                            detail.and_then(|detail| codebase::observe(&program, &pull, &detail));
                        (observation, sample, frontier)
                    }
                };
                store.finish_pull(&pull, observation, lifecycle_sample, frontier)?;
                Ok::<_, anyhow::Error>(true)
            })();
            match result {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => eprintln!("{} pull observation: {error:#}", provider.as_str()),
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}

pub fn spawn_comments(mut store: Store, program: OsString) {
    thread::spawn(move || {
        loop {
            let result = (|| {
                let Some(pull) = store.due_codebase_comments()? else {
                    return Ok(false);
                };
                let started = store.codebase_poll_started(&pull)?;
                let deadline = Instant::now() + codebase::TIMEOUT;
                let (_, detail) = store.read_mr_detail(&program, &pull, deadline)?;
                let observation = detail
                    .and_then(|mr| codebase_comments::snapshot(&program, &pull, deadline, &mr));
                store.observe_codebase_comments(&pull, &observation, started)?;
                Ok::<_, anyhow::Error>(true)
            })();
            match result {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => eprintln!("Codebase comment observation: {error:#}"),
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}

pub fn spawn_cq(mut store: Store, program: OsString) {
    thread::spawn(move || {
        loop {
            match store.due_cq().and_then(|scope| {
                let Some(scope) = scope else {
                    return Ok(false);
                };
                let round = crate::cq::observe(
                    &program,
                    &scope,
                    || store.cq_active(&scope),
                    |facts| store.cq_progress(&scope, facts),
                )?;
                store.finish_cq(&scope, round)?;
                Ok(true)
            }) {
                Ok(true) => continue,
                Ok(false) => (),
                Err(error) => eprintln!("CQ observation: {error:#}"),
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}

pub fn spawn_discovery(
    mut store: Store,
    worker: PullProvider,
    github_cli: OsString,
    codebase_cli: OsString,
) {
    thread::spawn(move || {
        loop {
            let outcome = (|| {
                let Some(request) = store.pending_discovery(worker)? else {
                    return Ok(false);
                };
                let results: Vec<_> = request
                    .branches
                    .iter()
                    .map(|branch| {
                        let result = match branch.provider {
                            PullProvider::GitHub => {
                                github::find(&github_cli, branch).map(|pull| pull.map(|p| p.url()))
                            }
                            PullProvider::Codebase => codebase::find(&codebase_cli, branch)
                                .map(|pull| pull.map(|p| p.url())),
                        };
                        let (state, url) = match result {
                            Ok(Some(url)) => ("linked", Some(url)),
                            Ok(None) => ("missing", None),
                            Err(reason) => (reason, None),
                        };
                        BranchResult {
                            branch: branch.clone(),
                            state: state.to_owned(),
                            url,
                        }
                    })
                    .collect();
                store.finish_discovery(&request, &results, &codebase_cli)?;
                Ok::<_, anyhow::Error>(true)
            })();
            match outcome {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => eprintln!("{} pull branch discovery: {error:#}", worker.as_str()),
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}
