use crate::{
    config::{AppServer, Config},
    store::{
        Store,
        run::{GuardedNativeSource, LocalRun},
    },
};
use crate::{tools, workspace};
use anyhow::{Context, Result};
use codex_app::{
    AsyncUserMessage, Client, ToolCall, ToolOutput, Turn, TurnHandler, TurnInput, TurnStatus,
    WorkThreadResume,
};
use protocol::{ControlAction, ControlState, NativeExecutionStamp, RunOutcome, TOKEN_ENV};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::OsString,
    hash::{DefaultHasher, Hash, Hasher},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
pub struct Runtime {
    pub wake_sync: std::sync::mpsc::SyncSender<()>,
    pub(crate) server: Arc<crate::Server>,
    pub(crate) originals: crate::owner_input::Originals,
    pub proposal_approval: Arc<AtomicBool>,
    pub stage_attention: Arc<AtomicBool>,
    pub root: PathBuf,
    pub artifacts: crate::artifacts::Transfer,
    pub program: OsString,
    pub args: Vec<OsString>,
    pub codex_home: Option<PathBuf>,
}

pub fn serve(mut store: Store, db: PathBuf, config: Arc<Config>, runtime: Runtime) {
    let mut workers: HashMap<String, JoinHandle<()>> = HashMap::new();
    let mut next_original_cleanup = std::time::Instant::now();
    loop {
        workers.retain(|_, worker| !worker.is_finished());
        if std::time::Instant::now() >= next_original_cleanup {
            runtime.originals.clean_stopped(&store);
            next_original_cleanup = std::time::Instant::now() + Duration::from_secs(2);
        }
        let result = (|| {
            let active = store.active_runs()?;
            let mut candidates = Vec::new();
            for id in &active {
                if !workers.contains_key(id) {
                    let run = store.load_run(id)?;
                    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
                    if run.resume_retry_at <= now
                        && run
                            .process
                            .as_ref()
                            .map(|process| process.is_stopped())
                            .transpose()?
                            .unwrap_or(true)
                    {
                        candidates.push((run, true));
                    }
                }
            }
            for _ in active.len()..config.slot_limit as usize {
                let Some(run) = store.next_queued_run(config.slot_limit)? else {
                    break;
                };
                candidates.push((run, false));
            }
            for (run, recovering) in candidates {
                let local = Store::open(&db, &config)?.notifying(runtime.wake_sync.clone());
                let runtime = runtime.clone();
                let config = config.clone();
                workers.insert(
                    run.id.clone(),
                    thread::spawn(move || {
                        if let Err(error) = advance(local, &runtime, &run, &config, recovering) {
                            eprintln!("Runner execution {}: {error:#}", run.id);
                        }
                    }),
                );
            }
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = result {
            eprintln!("Runner execution scheduler: {error:#}");
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn advance(
    mut store: Store,
    runtime: &Runtime,
    run: &LocalRun,
    config: &Config,
    recovering: bool,
) -> Result<()> {
    let cwd = workspace::directory(&runtime.root, run);
    if recovering && !workspace::mount_command_stopped(&cwd)? {
        // A Git supervisor can outlive a crashed Runner and its App Server.
        // Do not release this Run or start its replacement until Git exits.
        return Ok(());
    }
    if run.process.is_none()
        && run.resume_guard.is_none()
        && store.has_stop(&run.assignment.placement.assignment_id)?
    {
        return settle(
            &mut store,
            run,
            &cwd,
            Err(anyhow::anyhow!("Task cancelled before launch")),
            false,
        );
    }
    if let Some(process) = &run.process
        && run.thread_id.is_none()
    {
        // The scheduler confirmed the exact allocation process has exited.
        // This phase could never submit a turn, including before a restart.
        return store.release_empty_thread(&run.id, process);
    }
    if run.process.is_some() {
        let result = if run.assignment.review.is_some() {
            workspace::existing_author_directory(&runtime.root, run)
                .and_then(|path| recover(runtime, run, &path))
        } else {
            recover(runtime, run, &cwd)
        };
        if let Err(error) = &result
            && run.native_execution.is_some()
            && (!store.has_stop(&run.assignment.placement.assignment_id)?
                || store.sending_issue_steer(&run.id)?.is_some())
        {
            eprintln!("Native turn for Run {} still unresolved: {error:#}", run.id);
            return store.retry_native_turn(&run.id);
        }
        if let Ok(history) = &result
            && let Some(input) = store.sending_issue_steer(&run.id)?
            && let Err(error) = store.reconcile_issue_steer(&run.id, &input, history)
        {
            eprintln!("Cannot verify Issue input {input}: {error:#}");
            return store.retry_native_turn(&run.id);
        }
        settle(&mut store, run, &cwd, result, true)?;
    } else {
        // The process receipt precedes turn/start. This prepared Run can
        // only have left a copy before a native turn was submitted.
        if run.assignment.uses_owner_input() {
            runtime.originals.remove_own(&run.id);
        }
        launch(&mut store, runtime, run, config)?;
    }
    if run.assignment.uses_owner_input() {
        runtime.originals.clean_run_if_stopped(&store, &run.id);
    }
    Ok(())
}

fn app_server_command(
    runtime: &Runtime,
    cwd: &Path,
    app_server: Option<&AppServer>,
) -> Result<Command> {
    let mut command = match app_server {
        Some(app) => {
            let mut command = Command::new(&app.program);
            command.args(&app.args);
            command
        }
        None => {
            let mut command = Command::new(&runtime.program);
            command.args(&runtime.args);
            command
        }
    };
    let path = configured_home(
        runtime,
        app_server.and_then(|app| app.codex_home.as_deref()),
    )?;
    let home = codex_app::validate_home(path).context("open original Runner Codex home")?;
    command
        .current_dir(cwd)
        .env("CODEX_HOME", home)
        .env_remove(TOKEN_ENV);
    Ok(command)
}

pub(crate) fn inspection_client(
    runtime: &Runtime,
    cwd: &Path,
    app_server: Option<&AppServer>,
) -> Result<Client> {
    Client::connect(&mut app_server_command(runtime, cwd, app_server)?)
}

fn client(
    runtime: &Runtime,
    cwd: &Path,
    app_server: Option<&AppServer>,
    run: &LocalRun,
) -> Result<Client> {
    Client::connect_runner(
        &mut app_server_command(runtime, cwd, app_server)?,
        run.assignment.review.is_none(),
    )
}

fn configured_home<'a>(runtime: &'a Runtime, configured: Option<&'a Path>) -> Result<&'a Path> {
    configured
        .or(runtime.codex_home.as_deref())
        .context("set Runner CODEX_HOME or configure a dedicated app_servers.codex_home")
}

fn recover(runtime: &Runtime, run: &LocalRun, cwd: &Path) -> Result<Turn> {
    if let Some(stamp) = &run.native_execution {
        let home = configured_home(
            runtime,
            run.app_server
                .as_ref()
                .and_then(|app| app.codex_home.as_deref()),
        )?;
        anyhow::ensure!(
            workspace::stamp(&cwd.canonicalize()?)? == stamp.workspace
                && workspace::stamp(&codex_app::validate_home(home)?)? == stamp.codex_home,
            "original native Run workspace or home is not available"
        );
    }
    let mut app = client(runtime, cwd, run.app_server.as_ref(), run)?;
    let thread = run
        .thread_id
        .as_deref()
        .context("missing original native thread")?;
    let turn = app
        .find_turn(thread, run.turn_id.as_deref(), &run.id)?
        .filter(|turn| turn.status != TurnStatus::InProgress)
        .context("App Server stopped without a recoverable terminal turn")?;
    app.stop()?;
    Ok(turn)
}

fn frozen_launch(
    runtime: &Runtime,
    configured: Option<&AppServer>,
    cwd: &Path,
) -> Result<AppServer> {
    let mut launch = match configured {
        Some(app) => app.clone(),
        None => AppServer {
            program: runtime
                .program
                .to_str()
                .context("App Server program is not UTF-8")?
                .to_owned(),
            args: runtime
                .args
                .iter()
                .map(|arg| {
                    arg.to_str()
                        .map(str::to_owned)
                        .context("App Server argument is not UTF-8")
                })
                .collect::<Result<_>>()?,
            codex_home: None,
        },
    };
    let program = Path::new(&launch.program);
    let executable = if program.components().count() > 1 {
        Some(cwd.join(program))
    } else {
        use std::os::unix::fs::PermissionsExt;
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| cwd.join(dir).join(program))
                .find(|file| {
                    file.metadata()
                        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                })
        })
    }
    .context("App Server executable was not found")?;
    launch.program = executable
        .to_str()
        .context("App Server path is not UTF-8")?
        .to_owned();
    launch.codex_home = Some(codex_app::prepare_home(configured_home(
        runtime,
        launch.codex_home.as_deref(),
    )?)?);
    Ok(launch)
}

fn native_context(
    runtime: &Runtime,
    run: &LocalRun,
    agent: &protocol::AgentProfile,
    app_server: Option<&AppServer>,
    cwd: &Path,
    instructions: &str,
    tools: &[serde_json::Value],
) -> Result<String> {
    // Preserve the existing resume key. The separate historical launch profile
    // captures the effective program and home used by this Run.
    let (program, args, home) = match app_server {
        Some(app) => (
            OsString::from(&app.program),
            app.args.iter().map(OsString::from).collect::<Vec<_>>(),
            app.codex_home.clone(),
        ),
        None => (runtime.program.clone(), runtime.args.clone(), None),
    };
    let executable = if Path::new(&program).components().count() > 1 {
        cwd.join(&program).canonicalize().ok()
    } else {
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .find_map(|dir| cwd.join(dir).join(&program).canonicalize().ok())
        })
    };
    let binary = executable
        .as_ref()
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|metadata| (metadata.len(), metadata.modified().ok()));
    let home = home.or_else(|| runtime.codex_home.clone());
    let home_config = home
        .as_ref()
        .and_then(|home| std::fs::metadata(home.join("config.toml")).ok())
        .map(|metadata| (metadata.len(), metadata.modified().ok()));
    let configuration = serde_json::to_string(&json!({
        "runner": run.assignment.placement.runner_id,
        "binding": run.assignment.workspace_key(),
        "cwd": cwd,
        "agent": agent,
        "program": program,
        "executable": executable,
        "binary": binary,
        "args": args,
        "home": home,
        "home_config": home_config,
        "instructions": instructions,
        "tools": tools,
    }))?;
    let mut hash = DefaultHasher::new();
    configuration.hash(&mut hash);
    Ok(format!("{:016x}", hash.finish()))
}

fn execution_stamp(
    run: &LocalRun,
    agent: &protocol::AgentProfile,
    launch: &AppServer,
    cwd: &Path,
    instructions: &str,
    tools: &[serde_json::Value],
) -> Result<NativeExecutionStamp> {
    let home = launch
        .codex_home
        .as_deref()
        .context("missing effective Codex home")?;
    let executable = Path::new(&launch.program).canonicalize()?;
    let binary = executable.metadata()?;
    let home_config = match std::fs::read(home.join("config.toml")) {
        Ok(bytes) => Some(format!("{:x}", Sha256::digest(bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("read effective Codex home configuration"),
    };
    let compatibility = serde_json::to_vec(&json!({
        "agent": agent,
        "agent_role": run.assignment.role(),
        "workspace": run.assignment.workspace_path(),
        "repositories": run.repos,
        "program": launch.program,
        "executable": executable,
        "binary": (binary.dev(), binary.ino(), binary.len(), binary.modified()?),
        "args": launch.args,
        "home_config": home_config,
        "instructions": instructions,
        "tools": tools,
    }))?;
    Ok(NativeExecutionStamp {
        host_id: run.assignment.placement.host_id.clone(),
        workspace: workspace::stamp(cwd)?,
        codex_home: workspace::stamp(home)?,
        compatibility: format!("v1:{:x}", Sha256::digest(compatibility)),
    })
}

fn incompatible_handoff(
    origin: &NativeExecutionStamp,
    current: &NativeExecutionStamp,
) -> Option<&'static str> {
    if origin.host_id != current.host_id {
        Some("host changed")
    } else if origin.workspace != current.workspace {
        Some("workspace identity changed")
    } else if origin.codex_home != current.codex_home {
        Some("isolated Codex home identity changed")
    } else if origin.compatibility != current.compatibility {
        Some("named Agent or effective execution context changed")
    } else {
        None
    }
}

fn verify_guarded_context_drift(
    store: &mut Store,
    runtime: &Runtime,
    run: &LocalRun,
    fallback_launch: &AppServer,
    cwd: &Path,
    model: Option<&str>,
    thread: &str,
) -> Result<()> {
    let Some(source) = store.guarded_native_source(run, thread)? else {
        eprintln!(
            "Task {} cannot verify the source of guarded native thread {thread}; keeping the resume guard",
            run.assignment.task_id
        );
        return store.retry_resume(&run.id);
    };
    let home = match verify_guarded_source(&source, &run.assignment.placement.host_id, cwd) {
        Ok(home) => home,
        Err(error) => {
            eprintln!(
                "Task {} cannot verify the source of guarded native thread {thread}: {error:#}; keeping the resume guard",
                run.assignment.task_id
            );
            return store.retry_resume(&run.id);
        }
    };
    let mut launch = source
        .app_server
        .clone()
        .unwrap_or_else(|| fallback_launch.clone());
    launch.codex_home = Some(home.clone());
    let mut app = match client(runtime, cwd, Some(&launch), run) {
        Ok(app) => app,
        Err(error) => {
            eprintln!(
                "Retry guarded native thread check for Run {}: {error:#}",
                run.id
            );
            return store.retry_resume(&run.id);
        }
    };
    match app.resume_work_thread(thread, cwd, model, true, true) {
        Ok(WorkThreadResume::Active) => {
            store.defer_active_resume(&run.id, thread)?;
            app.stop()?;
            Ok(())
        }
        Ok(WorkThreadResume::Ready) => {
            app.stop()?;
            if let Err(error) =
                verify_guarded_source(&source, &run.assignment.placement.host_id, cwd)
            {
                eprintln!(
                    "Task {} lost the verified source of guarded native thread {thread} after an idle probe: {error:#}; keeping the resume guard",
                    run.assignment.task_id
                );
                return store.retry_resume(&run.id);
            }
            eprintln!(
                "Task {} confirmed its guarded native thread idle after execution context changed; starting a compatible new thread",
                run.assignment.task_id
            );
            store.release_guarded_resume(&run.id, thread)
        }
        Ok(WorkThreadResume::Unavailable) => {
            app.stop()?;
            if let Err(error) =
                verify_guarded_source(&source, &run.assignment.placement.host_id, cwd)
            {
                eprintln!(
                    "Task {} lost the verified source of guarded native thread {thread} after a missing probe: {error:#}; keeping the resume guard",
                    run.assignment.task_id
                );
                return store.retry_resume(&run.id);
            }
            match codex_app::usage::rollout_index(&home) {
                Ok(rollouts) if !rollouts.contains_key(thread) => {
                    if let Err(error) =
                        verify_guarded_source(&source, &run.assignment.placement.host_id, cwd)
                    {
                        eprintln!(
                            "Task {} changed the source of guarded native thread {thread} during the missing-rollout scan: {error:#}; keeping the resume guard",
                            run.assignment.task_id
                        );
                        return store.retry_resume(&run.id);
                    }
                    eprintln!(
                        "Task {} confirmed its guarded native thread missing from the original home; starting a fresh thread",
                        run.assignment.task_id
                    );
                    store.release_guarded_resume(&run.id, thread)
                }
                _ => {
                    eprintln!(
                        "Task {} could not corroborate the missing guarded native thread from its original home; keeping the resume guard",
                        run.assignment.task_id
                    );
                    store.retry_resume(&run.id)
                }
            }
        }
        Err(error) => {
            app.stop()?;
            eprintln!(
                "Retry guarded native thread check for Run {}: {error:#}",
                run.id
            );
            store.retry_resume(&run.id)
        }
    }
}

fn verify_guarded_source(
    source: &GuardedNativeSource,
    host_id: &str,
    cwd: &Path,
) -> Result<PathBuf> {
    anyhow::ensure!(
        source.execution.host_id == host_id,
        "original native thread belongs to another Host"
    );
    anyhow::ensure!(
        workspace::stamp(cwd)? == source.execution.workspace,
        "original native thread workspace identity changed"
    );
    let home = codex_app::validate_home(&source.execution.codex_home.path)?;
    anyhow::ensure!(
        workspace::stamp(&home)? == source.execution.codex_home,
        "original native thread Codex home identity changed"
    );
    Ok(home)
}

fn log_handoff_fallback(run: &LocalRun, original_run: &str, reason: &str) {
    eprintln!(
        "Native thread handoff fallback for Task {}, Run {} (original Run {original_run}): {reason}",
        run.assignment.task_id, run.id,
    );
}

fn launch(store: &mut Store, runtime: &Runtime, run: &LocalRun, config: &Config) -> Result<()> {
    let planned_cwd = workspace::directory(&runtime.root, run);
    let is_review = run.assignment.review.is_some();
    let handoff = store.incoming_thread(run)?;
    let followup = if handoff.is_none() {
        store.followup_threads(run)?
    } else {
        Vec::new()
    };
    // Native continuity checks need their original evidence before changing threads.
    let has_resume_candidate = handoff.is_some() || !followup.is_empty();
    let incoming = handoff.is_some() || run.assignment.followup.is_some();
    let execution_agent = run.assignment.placement.execution_agent();
    let started = (|| {
        let agent = &execution_agent;
        let app_server = run.app_server.as_ref();
        anyhow::ensure!(run.assignment.role().is_some(), "unknown frozen Agent role");
        anyhow::ensure!(
            agent.app_server.is_none() || app_server.is_some(),
            "missing frozen Agent launcher"
        );
        let directory = if is_review {
            workspace::verify_review(&runtime.root, run, &config.repos)
        } else {
            workspace::prepare(&runtime.root, run, store, &mut || {
                if store.has_stop(&run.assignment.placement.assignment_id)? {
                    return Err(StopRequested(None).into());
                }
                Ok(())
            })
        }
        .context("prepare Tend workspace")?;
        Ok((agent, app_server, directory))
    })();
    let started = started.and_then(|(agent, app_server, directory)| {
        let artifact = run
            .assignment
            .review
            .as_ref()
            .and_then(|review| review.candidate.strip_prefix("artifact:"))
            .map(|id| runtime.artifacts.review_file(id))
            .transpose()?;
        Ok((directory, agent, app_server, artifact))
    });
    let (cwd, agent, app_server, artifact) = match started {
        Ok((_, _, _, Some(None))) => return store.retry_resume(&run.id),
        Ok((cwd, agent, app_server, artifact)) => (cwd, agent, app_server, artifact.flatten()),
        Err(error) => {
            if let Some(thread) = &run.resume_guard {
                return store.defer_active_resume(&run.id, thread);
            }
            if has_resume_candidate && is_review {
                eprintln!(
                    "Retry workspace preparation for native Run {}: {error:#}",
                    run.id
                );
                return store.retry_resume(&run.id);
            }
            return settle(store, run, &planned_cwd, Err(error), false);
        }
    };
    let branches = workspace::branches(run, &cwd);
    let additional_work_delegation = store.server_feature("additional_work_delegation")?;
    let (instructions, mut tools) = tools::catalogue(
        &run.assignment,
        runtime.proposal_approval.load(Ordering::Relaxed),
        runtime.stage_attention.load(Ordering::Relaxed),
        store.server_feature("issue_rename")?,
        store.server_feature("attention_withdrawal")?,
        store.server_feature("issue_feishu_group")?,
        additional_work_delegation,
        store.server_feature("review_group_replies")?,
        store.server_feature("inline_investigations")?,
        store.server_feature("github_attempts")?,
        store.server_feature("cq_watches")?,
        store.server_feature("timer_waits")?,
        store.server_feature("task_model_requirements")?,
        store.server_feature("recursive_issue_trees")?,
    );
    if run.assignment.uses_owner_input() && store.server_feature("issue_schedules")? {
        tools.push(protocol::schedule_tool(false));
    }
    if run.assignment.can_delegate() && store.server_feature("issue_reassignment")? {
        tools.push(tools::assign_child_tool());
    }
    let native_default = run
        .assignment
        .work
        .requirements
        .needs_native_default(&run.assignment.placement.agent);
    // Learning a previously implicit default does not change the original launcher identity.
    let context_agent = if native_default {
        &run.assignment.placement.agent
    } else {
        agent
    };
    let native_context = native_context(
        runtime,
        run,
        context_agent,
        app_server,
        &cwd,
        instructions,
        &tools,
    )?;
    let local = store.reusable_thread(run, &native_context)?;
    let launch = frozen_launch(runtime, app_server, &cwd).and_then(|launch| {
        let execution = execution_stamp(run, context_agent, &launch, &cwd, instructions, &tools)?;
        Ok((launch, execution))
    });
    let (launch, execution) = match launch {
        Ok(pair) => pair,
        Err(error)
            if has_resume_candidate
                || (is_review && local.is_some())
                || run.resume_guard.is_some() =>
        {
            eprintln!(
                "Retry native launch preparation for Run {}: {error:#}",
                run.id
            );
            return store.retry_resume(&run.id);
        }
        Err(error) => return settle(store, run, &cwd, Err(error), false),
    };
    let handoff = handoff
        .filter(|binding| {
            if let Some(reason) = incompatible_handoff(&binding.execution, &execution) {
                if run.resume_guard.is_none() {
                    log_handoff_fallback(run, &binding.run_id, reason);
                }
                false
            } else {
                true
            }
        })
        .or_else(|| {
            if local.is_some() {
                return None;
            }
            followup
                .iter()
                .find(|binding| binding.execution == execution)
        });
    let previous = handoff.map(|binding| binding.thread_id.clone()).or(local);
    if let Some(guarded) = &run.resume_guard
        && previous.as_ref() != Some(guarded)
    {
        // Configuration drift cannot clear an unresolved active-thread fence.
        // Ask the App Server about that exact thread before continuing or
        // starting a compatible replacement.
        return verify_guarded_context_drift(
            store,
            runtime,
            run,
            &launch,
            &cwd,
            agent.model.as_deref(),
            guarded,
        );
    }
    let app_server = Some(&launch);
    let mut app = match client(runtime, &cwd, app_server, run) {
        Ok(app) => app,
        Err(error)
            if incoming || (is_review && previous.is_some()) || run.resume_guard.is_some() =>
        {
            eprintln!("Retry native App Server for Run {}: {error:#}", run.id);
            return store.retry_resume(&run.id);
        }
        Err(error) => return settle(store, run, &cwd, Err(error), false),
    };
    let reused = if let Some(thread) = &previous {
        match app.resume_work_thread(
            thread,
            &cwd,
            agent.model.as_deref(),
            run.resume_guard.is_some(),
            is_review || handoff.is_some(),
        ) {
            Ok(WorkThreadResume::Ready) => {
                if let Some(binding) = handoff
                    && let Err(error) = app.confirm_work_frontier(thread, &binding.turn_id)
                {
                    app.stop()?;
                    eprintln!(
                        "Retry native frontier for handed-off Run {}: {error:#}",
                        run.id
                    );
                    // The exact thread was verified idle. An unreadable
                    // frontier fences new turns, not a pre-launch Stop.
                    return store.retry_idle_frontier(&run.id, thread);
                }
                true
            }
            Ok(WorkThreadResume::Active) => {
                store.defer_active_resume(&run.id, thread)?;
                app.stop()?;
                if run.resume_guard.is_none() {
                    eprintln!(
                        "Task {} still has an active native thread; holding the same Run and workspace",
                        run.assignment.task_id
                    );
                }
                return Ok(());
            }
            _ if run.resume_guard.is_some() => {
                // Neither loss of the rollout nor a transport error proves a
                // previously reported active turn has exited.
                app.stop()?;
                return store.defer_active_resume(&run.id, thread);
            }
            Ok(WorkThreadResume::Unavailable) => {
                if let Some(binding) = handoff {
                    // A negative lookup with a surviving original (or an
                    // unreadable store) is not evidence of permanent loss.
                    match codex_app::usage::rollout_index(&execution.codex_home.path) {
                        Ok(rollouts) if !rollouts.contains_key(thread) => {
                            log_handoff_fallback(
                                run,
                                &binding.run_id,
                                "original native thread no longer exists",
                            );
                        }
                        _ => {
                            app.stop()?;
                            eprintln!(
                                "Native lookup for Run {} disagrees with the original rollout store",
                                run.id
                            );
                            return store.retry_resume(&run.id);
                        }
                    }
                }
                false
            }
            Err(error) if is_review || handoff.is_some() => {
                app.stop()?;
                eprintln!(
                    "Retry original native thread for Task {}: {error:#}",
                    run.assignment.task_id
                );
                return store.retry_resume(&run.id);
            }
            Err(error) => {
                // Resume has not submitted any turn. Fence this App Server
                // before trying a fresh session, unlike an unknown turn/start.
                app.stop()
                    .context("confirm stopped App Server after resume error")?;
                eprintln!(
                    "Cannot load native thread for Task {}: {error:#}",
                    run.assignment.task_id
                );
                match client(runtime, &cwd, app_server, run) {
                    Ok(fresh) => app = fresh,
                    Err(error) => return settle(store, run, &cwd, Err(error), false),
                }
                false
            }
        }
    } else {
        false
    };
    let mut may_have_started = false;
    let mut empty_thread_process = None;
    let result = (|| {
        if store.has_stop(&run.assignment.placement.assignment_id)? {
            return Err(StopRequested(None).into());
        }
        let process = app.process_identity()?;
        if !reused && incoming {
            store.begin_empty_thread(&run.id, &process)?;
            empty_thread_process = Some(process);
        }
        let thread_id = if reused {
            previous.expect("reused thread was selected")
        } else {
            app.start_thread(&cwd, instructions, &tools, agent.model.as_deref())?
        };
        if run.assignment.work.requirements.requested() {
            app.confirmed_work_effort(agent.model.as_deref().context("missing registered model")?)?;
        }
        let mut effort = agent.reasoning_effort.clone();
        if native_default {
            let task = &run.assignment.task_id;
            let resolved = match effort.or(store.native_task_default(task)?) {
                Some(frozen) => frozen,
                None => app.work_default_effort(
                    &cwd,
                    agent.model.as_deref().context("missing requested model")?,
                )?,
            };
            store.freeze_native_default(task, &resolved)?;
            effort = Some(resolved);
        }
        // A reopened Issue may reuse its predecessor's thread. That thread
        // has the previous Task, so introduce the new assignment in full.
        let same_assignment = reused
            && !followup
                .iter()
                .any(|candidate| candidate.thread_id == thread_id);
        let mut input = assignment_input(&run.assignment, same_assignment)?;
        if let Some(version) = run.assignment.repo_guidance_version.as_deref() {
            let guidance = config.guidance().for_turn(&run.assignment, &cwd, version)?;
            if guidance.is_empty() {
                input
                    .as_object_mut()
                    .expect("assignment")
                    .remove("repo_guidance_version");
            } else {
                input["owner_repo_guidance"] = json!(guidance);
                input["guidance_scope"] = json!(crate::repo_guidance::SCOPE);
            }
        }
        if native_default {
            input["placement"]["reasoning_effort"] = json!(&effort);
        }
        if let Some(property) = crate::retention::background(&runtime.root, &config.host_id, &cwd) {
            input["last_workspace_cache_cleanup"] = property;
        }
        let owner = run.assignment.uses_owner_input();
        if owner && !same_assignment {
            input["work_objective_kind"] = json!(if run.assignment.scheduled.is_some() {
                "scheduled_occurrence"
            } else {
                "initial_dispatch"
            });
            input
                .as_object_mut()
                .expect("assignment object")
                .remove("owner_message_history");
            if let Some(history) = input
                .get_mut("review_history")
                .and_then(serde_json::Value::as_array_mut)
            {
                *history = crate::store::bounded_background(history.drain(..).map(Ok))?;
            }
        }
        if tools
            .iter()
            .any(|tool| tool["name"] == "tend_delegate_work")
        {
            let choices = store.run_category_choices(&run.id)?;
            input["delegation_decision"] = json!({
                "enabled_work_categories": choices.get("categories").unwrap_or(&choices),
                "enabled_capabilities": choices.get("enabled_capabilities").cloned().unwrap_or_else(|| json!(protocol::default_capabilities())),
            });
        }
        // Native provenance authorizes execution, not a model-facing action.
        if let Some(handoff) = input
            .get_mut("handoff")
            .and_then(serde_json::Value::as_object_mut)
        {
            handoff.remove("native_thread");
            if owner
                && let Some(history) = handoff
                    .get_mut("operations")
                    .and_then(serde_json::Value::as_array_mut)
            {
                let mut bounded =
                    crate::store::bounded_background(history.drain(..).rev().map(Ok))?;
                bounded.reverse();
                *history = bounded;
            }
        }
        if let Some(followup) = input
            .get_mut("followup")
            .and_then(serde_json::Value::as_object_mut)
        {
            followup.remove("native_candidates");
            followup.remove("latest_report");
        }
        let input = serde_json::to_string(&input)?;
        let owner_history = crate::owner_input::History::prepare(
            store,
            run,
            reused,
            &runtime.server,
            &runtime.originals,
        )?;
        let context =
            store.coordination_context(run, reused, artifact.as_deref(), &owner_history)?;
        let (text, context) = turn_parts(&input, context.as_deref());
        let collector = app.work_rollout(&thread_id).and_then(|path| {
            match crate::usage::Collector::new(path, &thread_id, reused) {
                Ok(collector) => collector,
                Err(error) => {
                    eprintln!("Open native usage evidence for Run {}: {error}", run.id);
                    None
                }
            }
        });
        // Persist the exact process and thread before sending a turn/start.
        // Subsequent failures are reconciled by Run ID, never resubmitted.
        anyhow::ensure!(
            execution_stamp(run, context_agent, &launch, &cwd, instructions, &tools)? == execution,
            "native execution context changed before turn submission"
        );
        if store.has_stop(&run.assignment.placement.assignment_id)? {
            return Err(StopRequested(None).into());
        }
        store.attach_process(
            &run.id,
            &thread_id,
            &app.process_identity()?,
            &native_context,
            app_server,
            &execution,
        )?;
        may_have_started = true;
        let mut handler = Handler {
            server: &runtime.server,
            store,
            run,
            cwd: &cwd,
            workspace: &execution.workspace,
            artifacts: &runtime.artifacts.root,
            proposal_approval: &runtime.proposal_approval,
            stage_attention: &runtime.stage_attention,
            branches: &branches,
            config,
            collector,
            usage_turn: None,
        };
        let result = app.run_turn(
            TurnInput {
                image_paths: &[],
                thread_id: &thread_id,
                client_id: &run.id,
                text,
                context,
                effort: effort.as_deref(),
            },
            &mut handler,
        );
        handler.flush_usage(&thread_id);
        let turn = result?;
        anyhow::ensure!(
            turn.status != TurnStatus::InProgress,
            "native turn is not terminal"
        );
        if let Some(input) = store.sending_issue_steer(&run.id)? {
            if turn
                .items
                .iter()
                .any(|item| item["type"] == "userMessage" && item["clientId"] == input)
            {
                store.observe_issue_steer(&run.id, &input)?;
            } else {
                let history = app
                    .find_turn(&thread_id, Some(&turn.id), &run.id)?
                    .context("missing original turn for Issue Steer")?;
                store.reconcile_issue_steer(&run.id, &input, &history)?;
            }
            anyhow::ensure!(
                store.sending_issue_steer(&run.id)?.is_none(),
                "native history has not confirmed the Issue Steer disposition"
            );
        }
        Ok(turn)
    })();
    // A terminal notification alone does not prove the managed process has
    // exited. Leave the active record intact if stop cannot be verified.
    app.stop()?;
    if !may_have_started && let Some(process) = &empty_thread_process {
        store.release_empty_thread(&run.id, process)?;
    }
    if let Err(error) = &result
        && (!error.is::<StopRequested>() || store.sending_issue_steer(&run.id)?.is_some())
    {
        if may_have_started && !codex_app::rejected_turn_start(error) {
            eprintln!(
                "Reconciling original native turn for Run {}: {error:#}",
                run.id
            );
            return store.retry_native_turn(&run.id);
        }
        if !may_have_started && incoming {
            eprintln!("Retry preparation for handed-off Run {}: {error:#}", run.id);
            return store.retry_resume(&run.id);
        }
    }
    settle(store, run, &cwd, result, false)
}

fn settle(
    store: &mut Store,
    run: &LocalRun,
    cwd: &Path,
    result: Result<Turn>,
    recovered: bool,
) -> Result<()> {
    let branches = workspace::branches(run, cwd);
    match result {
        Ok(turn) => {
            let observed = (recovered && run.turn_id.is_none()).then_some(turn.id.as_str());
            if turn.status == TurnStatus::Completed {
                store.finish(
                    run,
                    RunOutcome::Completed,
                    None,
                    observed,
                    &branches,
                    Some(&turn),
                )
            } else {
                let reason = turn.error.as_ref().map_or_else(
                    || format!("Codex turn ended with {:?}", turn.status),
                    |error| error.message.clone(),
                );
                store.finish(
                    run,
                    RunOutcome::Failed,
                    Some(reason),
                    observed,
                    &branches,
                    Some(&turn),
                )
            }
        }
        Err(error) => store.finish(
            run,
            RunOutcome::Failed,
            Some(format!("{error:#}")),
            None,
            &branches,
            None,
        ),
    }
}

#[derive(Debug)]
struct StopRequested(Option<String>);

impl std::fmt::Display for StopRequested {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(control) => write!(f, "Task cancelled by stop control {control}"),
            None => f.write_str("Task cancelled before launch"),
        }
    }
}

impl std::error::Error for StopRequested {}

fn assignment_input(assignment: &protocol::TaskAssignment, reused: bool) -> Result<Value> {
    if !reused {
        let mut input = serde_json::to_value(assignment)?;
        input
            .as_object_mut()
            .unwrap()
            .remove("inherited_owner_refs");
        return Ok(input);
    }
    let mut identity = json!({
        "resumed": true,
        "task_id": assignment.task_id, "issue_id": assignment.issue_id,
        "chat_id": assignment.chat_id, "source_message_id": assignment.source_message_id,
        "placement": assignment.placement,
        "root_issue_id": assignment.root_issue_id, "depth": assignment.depth,
        "parent_issue_id": assignment.parent_issue_id, "workspace_key": assignment.workspace_key,
        "agent_role": assignment.agent_role, "scheduled": assignment.scheduled,
        "review": assignment.review, "investigation": assignment.investigation
    });
    identity
        .as_object_mut()
        .unwrap()
        .retain(|_, value| !value.is_null());
    Ok(identity)
}

// App Server places its optional context item before its required text item.
fn turn_parts<'a>(assignment: &'a str, records: Option<&'a str>) -> (&'a str, Option<&'a str>) {
    match records {
        Some(records) => (records, Some(assignment)),
        None => (assignment, None),
    }
}

struct Handler<'a> {
    server: &'a crate::Server,
    store: &'a mut Store,
    run: &'a LocalRun,
    cwd: &'a Path,
    workspace: &'a protocol::WorkspaceStamp,
    artifacts: &'a Path,
    proposal_approval: &'a AtomicBool,
    stage_attention: &'a AtomicBool,
    branches: &'a [protocol::WorkBranch],
    config: &'a Config,
    collector: Option<crate::usage::Collector>,
    usage_turn: Option<String>,
}

impl Handler<'_> {
    fn control(
        store: &mut Store,
        run: &LocalRun,
        client: &mut Client,
        thread: &str,
        turn: &str,
    ) -> Result<()> {
        let assignment = &run.assignment.placement.assignment_id;
        if let Some(control) = store.next_control(assignment, &run.id)? {
            store.sending_control(&control.id)?;
            match &control.action {
                ControlAction::Stop => {
                    let _ = client.interrupt(thread, turn);
                    return Err(StopRequested(Some(control.id)).into());
                }
                ControlAction::Steer { text } => {
                    if let Ok(delivered) = client.steer(thread, turn, &control.id, text) {
                        let state = if delivered {
                            ControlState::Delivered
                        } else {
                            ControlState::Undelivered
                        };
                        store.finish_control(&control, state)?;
                    }
                }
            }
        } else if let Some((input, payload)) = store.begin_issue_steer(&run.id, assignment)? {
            match client.steer_issue_input(thread, turn, &input, &payload) {
                Ok(true) => store.observe_issue_steer(&run.id, &input)?,
                Ok(false) => store.queue_issue_steer(&run.id, &input)?,
                Err(_) => {
                    if let Ok(Some(history)) = client.find_turn(thread, Some(turn), &run.id) {
                        store.reconcile_issue_steer(&run.id, &input, &history)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn flush_usage(&mut self, thread: &str) {
        let (Some(collector), Some(turn)) = (&mut self.collector, &self.usage_turn) else {
            return;
        };
        let result = (|| -> Result<()> {
            for (id, last) in collector.matched(thread, turn)? {
                self.store
                    .persist_token_usage(&self.run.id, thread, turn, &id, last)?;
            }
            Ok(())
        })();
        // This is observational and cannot abort the work turn.
        if let Err(error) = result {
            eprintln!("Persist token usage for Run {}: {error:#}", self.run.id);
        }
    }
}

impl TurnHandler for Handler<'_> {
    fn started(&mut self, turn_id: &str) -> Result<()> {
        self.store.mark_started(self.run, turn_id, self.branches)?;
        self.usage_turn = Some(turn_id.to_owned());
        Ok(())
    }

    fn completed_agent_message(&mut self, thread: &str, turn: &str, item: &Value) {
        if item["delivery"] == "async" {
            if let Some(message) = AsyncUserMessage::from_item(item)
                && let Err(error) = self
                    .store
                    .persist_async_user_message(self.run, thread, turn, message)
            {
                eprintln!(
                    "Persist async user message for Run {}: {error:#}",
                    self.run.id
                );
            }
            return;
        }
        if item["type"] != "agentMessage" || item["phase"] != "commentary" {
            return;
        }
        if let (Some(id), Some(text)) = (item["id"].as_str(), item["text"].as_str())
            && let Err(error) = self
                .store
                .persist_commentary(&self.run.id, thread, turn, id, text)
        {
            eprintln!("Persist commentary for Run {}: {error:#}", self.run.id);
        }
    }

    fn usage(&mut self, thread: &str, _turn: &str, usage: &serde_json::Value) -> Result<()> {
        if let Some(collector) = &mut self.collector {
            collector.notice(usage);
            self.flush_usage(thread);
        }
        Ok(())
    }

    fn request_usage(&mut self, thread: &str, turn: &str, response: crate::usage::Response) {
        if let Err(error) =
            self.store
                .persist_token_usage(&self.run.id, thread, turn, &response.id, response.meter)
        {
            eprintln!(
                "Persist response identity for Run {}: {error:#}",
                self.run.id
            );
        }
    }

    fn child_request_usage(
        &mut self,
        root_thread: &str,
        root_turn: &str,
        thread: &str,
        turn: &str,
        response: crate::usage::Response,
    ) {
        if let Err(error) = self.store.persist_child_token_usage(
            &self.run.id,
            (root_thread, root_turn),
            (thread, turn),
            &response.id,
            response.meter,
        ) {
            eprintln!("Persist child response for Run {}: {error:#}", self.run.id);
        }
    }

    fn checks_controls(&self) -> bool {
        true
    }

    fn native_item(&mut self, thread: &str, turn: &str, item: &serde_json::Value) -> Result<()> {
        let Ok(observation) = serde_json::from_value::<protocol::SubagentObservation>(item.clone())
        else {
            return Ok(());
        };
        if observation.sender_thread_id != thread {
            return Ok(());
        }
        let call = ToolCall {
            thread_id: thread.to_owned(),
            turn_id: turn.to_owned(),
            call_id: format!("native-{}-{}", observation.id, observation.status),
            tool: "observe_native_subagent".to_owned(),
            namespace: None,
            arguments: serde_json::to_value(&observation)?,
        };
        self.store
            .accept_operation(self.run, &call, self.config, |_| {
                Ok(protocol::WorkAction::ObserveSubagent { observation })
            })?;
        Ok(())
    }

    fn observed_user_message(&mut self, client_id: &str) -> Result<()> {
        self.store.observe_issue_steer(&self.run.id, client_id)?;
        self.store.observe_steer(&self.run.id, client_id)
    }

    fn observed_turn_history(&mut self, turn: &Turn) -> Result<()> {
        if let Some(input) = self.store.sending_issue_steer(&self.run.id)? {
            self.store
                .reconcile_issue_steer(&self.run.id, &input, turn)?;
        }
        Ok(())
    }

    fn controls(&mut self, client: &mut Client, thread: &str, turn: &str) -> Result<()> {
        Self::control(self.store, self.run, client, thread, turn)?;
        // Rollout writes can trail their App Server notice. Recheck only
        // pending observations at the existing active-turn control cadence.
        if self
            .collector
            .as_ref()
            .is_some_and(crate::usage::Collector::has_unmatched)
        {
            self.flush_usage(thread);
        }
        Ok(())
    }

    fn active_tool(&mut self, client: &mut Client, call: ToolCall) -> Result<ToolOutput> {
        if call.tool != tools::MOUNT_REPO {
            return self.tool(call);
        }
        let (thread, turn) = (call.thread_id.clone(), call.turn_id.clone());
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut next_control = Instant::now();
        let mut control_error = None;
        let mut poll = || {
            anyhow::ensure!(control_error.is_none(), "native control ended the mount");
            if Instant::now() >= next_control {
                next_control = Instant::now() + Duration::from_millis(250);
                if let Err(error) = Self::control(self.store, self.run, client, &thread, &turn) {
                    control_error = Some(error);
                    anyhow::bail!("native control ended the mount");
                }
            }
            Ok(())
        };
        let output = tools::mount_repo(
            self.run,
            call,
            &self.config.repos,
            self.config.guidance(),
            self.workspace,
            &mut |cwd, args| {
                workspace::supervised_git(self.workspace, cwd, args, Some(deadline), &mut poll)
            },
        );
        match control_error {
            Some(error) => Err(error),
            None => Ok(output),
        }
    }

    fn tool(&mut self, call: ToolCall) -> Result<ToolOutput> {
        if call.tool == tools::READ_ISSUE && call.namespace.is_none() {
            return Ok(self
                .server
                .read_issue(&self.run.assignment.placement, call.arguments));
        }
        if call.tool == "tend_read_group_source" && call.namespace.is_none() {
            let placement = &self.run.assignment.placement;
            let source = call.arguments["source"].as_str().unwrap_or_default();
            let before = call
                .arguments
                .get("before")
                .map_or(Some(i64::MAX), Value::as_i64);
            let offset = call.arguments.get("offset").map_or(Some(0), Value::as_u64);
            let page = if self.run.assignment.uses_owner_input()
                && matches!(source, "discussion" | "history")
                && let Some(before) = before.filter(|n| *n > 0)
                && let Some(offset) = offset
            {
                let query: Vec<_> = ["chat_id", "thread_id", "page_token"]
                    .into_iter()
                    .filter_map(|key| call.arguments[key].as_str().map(|value| (key, value)))
                    .collect();
                self.server.read_owner_input_query::<Value>(
                    &format!(
                        "/api/v1/runners/{}/group-source/{}/{source}/{before}/{offset}",
                        placement.runner_id, placement.assignment_id
                    ),
                    &query,
                    Duration::from_secs(20),
                )
            } else {
                None
            };
            return Ok(ToolOutput {
                success: page.is_some(),
                body: page.unwrap_or_else(
                    || json!({"error":"Feishu group source unavailable. If this Run has just started or Server sync is reconnecting, retry after the assignment is acknowledged."}),
                ),
            });
        }
        if call.tool == "tend_agent_candidates"
            && call.namespace.is_none()
            && self.run.assignment.uses_owner_input()
            && (self.run.assignment.owns_root()
                || self.store.server_feature("recursive_issue_trees")?)
        {
            let (catalogue, directory) = self.store.selection_directory()?;
            if call
                .arguments
                .as_object()
                .is_some_and(|args| args.is_empty())
            {
                let categories: Vec<_> = catalogue
                    .into_iter()
                    .filter(|entry| entry.delegated)
                    .collect();
                return Ok(ToolOutput {
                    success: true,
                    body: json!({
                        "runner_id": self.config.runner_id, "host_id": self.config.host_id,
                        "categories": categories, "capabilities": directory,
                    }),
                });
            }
            let query = serde_json::from_value::<protocol::AgentQuery>(call.arguments.clone());
            let error = if let Ok(query) = query
                && query.valid()
            {
                if let Err(reason) =
                    protocol::check_capabilities(&directory, &query.required_capabilities)
                {
                    return Ok(ToolOutput {
                        success: false,
                        body: json!(reason),
                    });
                }
                match protocol::check_agent_category(&catalogue, &query.category, Some(false)) {
                    Ok(category) => {
                        let repos = if call.arguments.get("repo_ids").is_some() {
                            &query.repo_ids
                        } else {
                            &self.run.assignment.work.repo_ids
                        };
                        let profile = self.config.registered_profile(0, &directory)?;
                        let candidates: Vec<_> = protocol::matching_agents(
                            &profile,
                            category,
                            &catalogue,
                            repos,
                            &query.required_capabilities,
                            &query.requirements,
                            query.agent_id.as_deref(),
                        )
                        .collect();
                        let reason = candidates.is_empty().then(|| query.requirements.no_match());
                        return Ok(ToolOutput {
                            success: true,
                            body: json!({
                                "runner_id": profile.runner_id, "host_id": profile.host_id, "category": category,
                                "candidates": candidates, "reason": reason, "code": candidates.is_empty().then_some("no_matching_configuration"),
                            }),
                        });
                    }
                    Err(error) => error,
                }
            } else {
                "Provide a valid category ID and task requirements".to_owned()
            };
            return Ok(ToolOutput {
                success: false,
                body: json!({"error": error}),
            });
        }
        match self
            .store
            .accept_operation(self.run, &call, self.config, |id| {
                tools::action(
                    self.run,
                    &call,
                    self.cwd,
                    self.artifacts,
                    id,
                    self.proposal_approval.load(Ordering::Relaxed),
                    self.stage_attention.load(Ordering::Relaxed),
                )
            }) {
            Ok(Some(operation)) => Ok(ToolOutput {
                success: true,
                body: serde_json::to_value(operation)?,
            }),
            Ok(None) => Ok(ToolOutput {
                success: false,
                body: json!({"error": "The original tool call has different arguments"}),
            }),
            Err(error) => Ok(ToolOutput {
                success: false,
                body: error
                    .downcast_ref::<protocol::SelectionError>()
                    .map_or_else(
                        || json!({"error": format!("{error:#}")}),
                        |reason| json!(reason),
                    ),
            }),
        }
    }
}

#[cfg(test)]
mod turn_input_tests {
    use super::*;

    #[test]
    fn assignment_precedes_records_and_only_same_task_resumes_are_compact() -> Result<()> {
        for category in ["implementation", "issue-router", "review"] {
            let assignment: protocol::TaskAssignment = serde_json::from_value(json!({
                "task_id":"task","issue_id":"issue","chat_id":"main","source_message_id":"source",
                "placement":{"assignment_id":"assignment","runner_id":"runner","host_id":"host",
                    "agent":{"id":"agent","category":category,"revision":"1"}},
                "work":{"title":"First task","objective":"Read the registered repository"},
                "followup":{"previous_task_id":"old","issue_state":"closed"}
            }))?;
            let full = assignment_input(&assignment, false)?;
            assert_eq!(full["work"]["objective"], assignment.work.objective);
            let delta = assignment_input(&assignment, true)?;
            assert_eq!(delta["resumed"], true);
            for key in [
                "task_id",
                "issue_id",
                "chat_id",
                "source_message_id",
                "placement",
            ] {
                assert_eq!(delta[key], full[key]);
            }
            for key in [
                "work",
                "followup",
                "handoff",
                "owner_message_history",
                "review_history",
            ] {
                assert!(delta.get(key).is_none());
            }
            for item in [full, delta] {
                let json = item.to_string();
                let (text, context) = turn_parts(&json, Some("current records"));
                assert_eq!(context, Some(json.as_str()));
                assert_eq!(text, "current records");
            }
        }
        Ok(())
    }
}
