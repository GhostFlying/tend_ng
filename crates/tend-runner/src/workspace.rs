use crate::{config::Repo, store::run::LocalRun};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs,
    io::{self, BufRead, Read, Seek, Write},
    os::unix::fs::{DirEntryExt, MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

const WORKSPACE_GUIDE: &str = "# Tend workspace\n\nFollow each repository's own AGENTS.md.\n\n";

#[derive(Deserialize, Serialize)]
struct Mount {
    repo_id: String,
    path: PathBuf,
    base: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directory: Option<DirectoryIdentity>,
    #[serde(default, skip_serializing_if = "is_false")]
    preparing: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct DirectoryIdentity {
    device: u64,
    inode: u64,
}

impl DirectoryIdentity {
    fn read(path: &Path) -> Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(metadata.is_dir(), "expected a real workspace directory");
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

impl Mount {
    fn verify_directory(&self, path: &Path) -> Result<()> {
        if let Some(identity) = &self.directory {
            ensure!(
                &DirectoryIdentity::read(path)? == identity,
                "workspace mount directory was replaced"
            );
        }
        Ok(())
    }
}

pub fn directory(root: &Path, run: &LocalRun) -> PathBuf {
    root.join(
        run.review_workspace
            .clone()
            .unwrap_or_else(|| run.assignment.workspace_path()),
    )
}

// Use the same non-symlink binding when opening a Run and when resolving
// a workspace for maintenance. Namespace and leaf are checked before use.
pub(crate) fn checked_directory(
    root: &Path,
    relative: &str,
    create: bool,
) -> Result<Option<PathBuf>> {
    ensure!(
        protocol::valid_workspace_path(relative),
        "invalid_workspace_binding"
    );
    let root = root.canonicalize()?;
    let (namespace, key) = relative
        .split_once('/')
        .expect("validated workspace binding");
    let mut path = root;
    for part in [namespace, key] {
        path.push(part);
        if create {
            match fs::create_dir(&path) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.into()),
            }
        }
        match path.symlink_metadata() {
            Ok(meta) => ensure!(
                meta.is_dir() && path.canonicalize()? == path,
                "workspace_binding_is_aliased"
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound && !create => return Ok(None),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Some(path))
}

pub(crate) fn check_workspace_aliases(root: &Path, stage: &Path) -> Result<()> {
    let identity = DirectoryIdentity::read(stage)?;
    for path in [root.join("workspaces"), root.join("tasks")] {
        match path.symlink_metadata() {
            Ok(meta) => ensure!(
                meta.is_dir() && path.canonicalize()? == path,
                "workspace_namespace_is_aliased"
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
        // Only immediate binding names. Never walk another checkout or task.
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            let alias = entry.path();
            if alias == stage || !protocol::valid_id(entry.file_name().to_str().unwrap_or_default())
            {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                match alias.canonicalize() {
                    Ok(real) => ensure!(
                        !real.starts_with(stage) && !stage.starts_with(real),
                        "workspace_has_structural_alias"
                    ),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e.into()),
                }
            } else if kind.is_dir() && entry.ino() == identity.inode {
                ensure!(
                    DirectoryIdentity::read(&alias)? != identity,
                    "workspace_has_structural_alias"
                );
            }
        }
    }
    Ok(())
}

fn workspace_key(run: &LocalRun) -> Option<&str> {
    run.assignment.workspace_key()
}

pub fn prepare(
    root: &Path,
    run: &LocalRun,
    store: &crate::store::Store,
    preparation: &mut crate::store::preparation::Preparation<'_>,
    poll: &mut impl FnMut() -> Result<()>,
) -> Result<PathBuf> {
    ensure!(
        run.assignment.review.is_none(),
        "bound reviews cannot prepare a new worktree"
    );
    let path = checked_directory(root, &run.assignment.workspace_path(), true)?
        .context("could not create managed workspace")?;
    let Some(issue) = workspace_key(run) else {
        return Ok(path);
    };
    let mut mounts = read_mounts(&path)?;
    prepare_mount_directory(&path)?;
    let proof = stamp(&path)?;
    for repo in &run.repos {
        preparation.stage(&repo.id, None);
        add_mount(
            &path,
            issue,
            &mut mounts,
            repo,
            run.assignment
                .work
                .base_refs
                .get(&repo.id)
                .map(String::as_str),
            &mut |cwd, args| {
                if args.first() == Some(&"fetch") {
                    startup_fetch(store, &run.id, repo, || {
                        preparation.stage(&repo.id, Some(protocol::PreparationPhase::Fetch));
                        supervised_git(&proof, cwd, args, None, poll)
                    })
                } else if args.first() == Some(&"worktree") {
                    preparation.stage(&repo.id, Some(protocol::PreparationPhase::Checkout));
                    supervised_git(&proof, cwd, args, None, poll)
                } else {
                    if args.starts_with(&["rev-parse", "--verify", "--end-of-options"]) {
                        preparation.stage(&repo.id, Some(protocol::PreparationPhase::Resolve));
                    }
                    git(cwd, args)
                }
            },
        )?;
    }
    record_mounts(&path, &mounts)?;
    Ok(path)
}

// Persist the budget immediately before dispatching the retry. On recovery,
// an interrupted retry has no verified result and must never be issued again.
fn startup_fetch(
    store: &crate::store::Store,
    run: &str,
    repo: &Repo,
    mut fetch: impl FnMut() -> Result<String>,
) -> Result<String> {
    if store.completed_fetch_retry(run, &repo.id)? {
        return Ok(String::new());
    }
    let Err(first) = fetch() else {
        return Ok(String::new());
    };
    if !first.is::<RefValueChanged>()
        || !store.reserve_fetch_retry(run, &repo.id, &format!("{first:#}"))?
    {
        return Err(first);
    }
    let result = fetch();
    store.finish_fetch_retry(
        run,
        &result
            .as_ref()
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default(),
    )?;
    result
}

/// Add to the workspace already held by this Run, without changing its
/// assignment, native thread, or recorded set of work branches.
pub fn mount_repo(
    run: &LocalRun,
    proof: &protocol::WorkspaceStamp,
    repo: &Repo,
    run_git: &mut Git<'_>,
) -> Result<(PathBuf, String)> {
    let path = &proof.path;
    ensure!(
        path.canonicalize()? == *path && stamp(path)? == *proof,
        "current Run workspace was replaced"
    );
    let mut mounts = read_mounts(path)?;
    prepare_mount_directory(path)?;
    let key = workspace_key(run).unwrap_or(&run.assignment.task_id);
    let mount = add_mount(path, key, &mut mounts, repo, None, run_git)?;
    let result = (path.join(&mount.path), mount.base.clone());
    record_mounts(path, &mounts)?;
    Ok(result)
}

/// The manifest is shared by sibling Tasks. The caller also checks which
/// repositories belong to the current Task before projecting guidance.
pub fn mounted_repo_ids(path: &Path) -> Result<Vec<String>> {
    Ok(read_mounts(path)?
        .into_iter()
        .filter(|mount| !mount.preparing && path.join(&mount.path).is_dir())
        .map(|mount| mount.repo_id)
        .collect())
}

fn read_workspace_file(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file(),
                "{} is not a regular file",
                path.display()
            );
            Ok(Some(fs::read(path)?))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn read_mounts(path: &Path) -> Result<Vec<Mount>> {
    read_workspace_file(&path.join("mounts.json"))?
        .map(|bytes| serde_json::from_slice(&bytes))
        .transpose()
        .context("read workspace mount manifest")
        .map(Option::unwrap_or_default)
}

fn prepare_mount_directory(path: &Path) -> Result<()> {
    let repos = path.join("repos");
    fs::create_dir_all(&repos)?;
    ensure!(
        repos.canonicalize()? == repos,
        "workspace repos path changed"
    );
    Ok(())
}

pub type Git<'a> = dyn FnMut(&Path, &[&str]) -> Result<String> + 'a;

fn add_mount<'a>(
    path: &Path,
    key: &str,
    mounts: &'a mut Vec<Mount>,
    repo: &Repo,
    reference: Option<&str>,
    run_git: &mut Git<'_>,
) -> Result<&'a Mount> {
    let relative = PathBuf::from("repos").join(component(&repo.id));
    let target = path.join(&relative);
    let existing = mounts.iter().position(|mount| mount.repo_id == repo.id);
    if let Some(index) = existing {
        ensure!(
            mounts[index].path == relative,
            "workspace mount path changed"
        );
    }
    match fs::symlink_metadata(&target) {
        Ok(_) => {
            let index = existing
                .context("workspace path is occupied by an unregistered worktree or directory")?;
            let mount = &mounts[index];
            mount.verify_directory(&target)?;
            ensure!(
                !mount.preparing,
                "a previous worktree checkout did not complete; the workspace still holds that attempt"
            );
            verify_worktree(repo, &target, run_git)?;
            return Ok(mount);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }

    let workspace = DirectoryIdentity::read(path)?;
    let (name, branch_exists, base) = worktree_start(repo, key, reference, run_git)?;
    ensure!(
        DirectoryIdentity::read(path)? == workspace,
        "current Run workspace was replaced"
    );
    prepare_mount_directory(path)?;
    // Reserve an empty directory ourselves. Record its identity before Git
    // can write anything, so a failed checkout stays attributable without
    // adopting an arbitrary linked worktree at the same path.
    fs::create_dir(&target).context("reserve the new workspace worktree directory")?;
    let pending = Mount {
        repo_id: repo.id.clone(),
        path: relative,
        base,
        directory: Some(DirectoryIdentity::read(&target)?),
        preparing: true,
    };
    let index = existing.unwrap_or(mounts.len());
    if index == mounts.len() {
        mounts.push(pending);
    } else {
        mounts[index] = pending;
    }
    if let Err(error) = write_mounts(path, mounts) {
        let _ = fs::remove_dir(&target);
        return Err(error);
    }
    let target_path = target.to_str().context("workspace path must be UTF-8")?;
    if branch_exists {
        run_git(&repo.path, &["worktree", "add", target_path, &name])?;
    } else {
        run_git(
            &repo.path,
            &[
                "worktree",
                "add",
                "-b",
                &name,
                target_path,
                &mounts[index].base,
            ],
        )?;
    }
    mounts[index].verify_directory(&target)?;
    verify_worktree(repo, &target, run_git)?;
    mounts[index].base = run_git(&target, &["rev-parse", "HEAD"])?;
    mounts[index].preparing = false;
    write_mounts(path, mounts)?;
    Ok(&mounts[index])
}

fn write_mounts(path: &Path, mounts: &[Mount]) -> Result<()> {
    write_if_changed(
        &path.join("mounts.json"),
        &serde_json::to_vec_pretty(mounts)?,
    )
}

fn record_mounts(path: &Path, mounts: &[Mount]) -> Result<()> {
    write_mounts(path, mounts)?;
    let guide = path.join("AGENTS.md");
    let old = read_workspace_file(&guide)?;
    let mut instructions = match &old {
        Some(content) => String::from_utf8(content.clone())?,
        None => WORKSPACE_GUIDE.to_owned(),
    };
    for mount in mounts.iter().filter(|mount| !mount.preparing) {
        let line = mount_guide_line(mount);
        if !instructions.lines().any(|existing| existing == line) {
            if !instructions.ends_with('\n') {
                instructions.push('\n');
            }
            instructions.push_str(&line);
            instructions.push('\n');
        }
    }
    if old.as_deref() != Some(instructions.as_bytes()) {
        replace_file(&guide, instructions.as_bytes())?;
    }
    Ok(())
}

fn mount_guide_line(mount: &Mount) -> String {
    format!(
        "- Repository `{}` is at `{}` and started at `{}`.",
        mount.repo_id,
        mount.path.display(),
        mount.base,
    )
}

fn write_if_changed(path: &Path, contents: &[u8]) -> Result<()> {
    if read_workspace_file(path)?.as_deref() != Some(contents) {
        replace_file(path, contents)?;
    }
    Ok(())
}

fn replace_file(path: &Path, contents: &[u8]) -> Result<()> {
    let staging = path.with_extension(format!("tend-{}.tmp", protocol::new_id()));
    let mut file = fs::File::create_new(&staging)?;
    let result = file
        .write_all(contents)
        .and_then(|()| fs::rename(&staging, path));
    if result.is_err() {
        let _ = fs::remove_file(staging);
    }
    result.context("publish workspace metadata")
}

pub fn stamp(path: &Path) -> Result<protocol::WorkspaceStamp> {
    let metadata = fs::metadata(path)?;
    ensure!(metadata.is_dir(), "workspace is not a directory");
    Ok(protocol::WorkspaceStamp {
        path: path.to_owned(),
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

pub fn existing_author_directory(root: &Path, run: &LocalRun) -> Result<PathBuf> {
    let relative = run
        .review_workspace
        .as_deref()
        .context("cannot verify the original author workspace on this Runner")?;
    let path = checked_directory(root, relative, false)?
        .context("original author workspace is missing")?;
    let proof = run
        .author_workspace_stamp
        .as_ref()
        .context("original author workspace identity is not available")?;
    ensure!(
        &stamp(&path)? == proof,
        "original author workspace identity changed"
    );
    Ok(path)
}

pub fn verify_review(root: &Path, run: &LocalRun, repos: &[Repo]) -> Result<PathBuf> {
    let path = existing_author_directory(root, run)?;
    let review = run
        .assignment
        .review
        .as_ref()
        .context("missing bound review request")?;
    ensure!(
        protocol::valid_shared_review_target(&review.candidate, &run.assignment.work),
        "review candidate does not identify a local artifact or exact Git object"
    );
    if !run.assignment.work.base_refs.is_empty() {
        let mounts: Vec<Mount> = serde_json::from_slice(
            &fs::read(path.join("mounts.json"))
                .context("read original author workspace mount manifest")?,
        )?;
        for (id, sha) in &run.assignment.work.base_refs {
            let repo = repos
                .iter()
                .find(|repo| &repo.id == id)
                .context("original Git registration is unavailable")?;
            let relative = PathBuf::from("repos").join(component(id));
            let mount = mounts
                .iter()
                .find(|mount| &mount.repo_id == id && mount.path == relative && !mount.preparing)
                .with_context(|| format!("original author worktree for {id} is not mounted"))?;
            let target = path.join(relative);
            mount.verify_directory(&target)?;
            verify_registration(repo, &target)?;
            let object = format!("{sha}^{{commit}}");
            let commit = git_command(
                &target,
                &["rev-parse", "--verify", "--end-of-options", &object],
                true,
            )
            .with_context(|| format!("bound commit for {id} is not available locally"))?;
            ensure!(
                sha.eq_ignore_ascii_case(&commit),
                "review reference for {id} did not resolve to the exact commit"
            );
        }
    }
    Ok(path)
}

pub fn branches(run: &LocalRun, cwd: &Path) -> Vec<protocol::WorkBranch> {
    if workspace_key(run).is_none() || run.assignment.review.is_some() {
        return Vec::new();
    }
    run.repos
        .iter()
        .filter_map(|repo| {
            let path = cwd.join("repos").join(component(&repo.id));
            let branch = git(&path, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()?;
            let origin = git(&path, &["config", "--get", "remote.origin.url"]).ok()?;
            let (provider, repository) = [
                protocol::PullProvider::GitHub,
                protocol::PullProvider::Codebase,
            ]
            .into_iter()
            .find_map(|provider| provider.repository(&origin).map(|repo| (provider, repo)))?;
            let branch_remote_key = format!("branch.{branch}.pushRemote");
            let branch_remote = format!("branch.{branch}.remote");
            let preferred = git(&path, &["config", "--get", &branch_remote_key])
                .or_else(|_| git(&path, &["config", "--get", "remote.pushDefault"]))
                .or_else(|_| git(&path, &["config", "--get", &branch_remote]))
                .unwrap_or_else(|_| "origin".to_owned());
            let head_repository = if provider == protocol::PullProvider::Codebase {
                codebase_push_repository(&path, &preferred)?
            } else {
                let push = git(
                    &path,
                    &["config", "--get", &format!("remote.{preferred}.pushurl")],
                )
                .or_else(|_| {
                    git(
                        &path,
                        &["config", "--get", &format!("remote.{preferred}.url")],
                    )
                })
                .ok()?;
                provider.repository(&push)?
            };
            Some(protocol::WorkBranch {
                repo_id: repo.id.clone(),
                provider,
                repository,
                head_repository,
                branch,
            })
        })
        .collect()
}

fn codebase_push_repository(path: &Path, remote: &str) -> Option<String> {
    // Git expands insteadOf / pushInsteadOf and returns every effective
    // destination. No single raw config value is sufficient for discovery.
    let urls = git(
        path,
        &["remote", "get-url", "--push", "--all", "--", remote],
    )
    .ok()?;
    let provider = protocol::PullProvider::Codebase;
    let mut repositories = urls.lines().map(|url| provider.repository(url));
    let first = repositories.next()??;
    repositories
        .all(|repo| repo.as_deref() == Some(first.as_str()))
        .then_some(first)
}

fn worktree_start(
    repo: &Repo,
    issue: &str,
    reference: Option<&str>,
    run_git: &mut Git<'_>,
) -> Result<(String, bool, String)> {
    run_git(&repo.path, &["fetch", "origin"])
        .with_context(|| format!("fetch registered repository {}", repo.id))?;
    let base = if let Some(reference) = reference {
        let fetched = format!("refs/remotes/origin/{reference}^{{commit}}");
        let explicit = format!("{reference}^{{commit}}");
        run_git(
            &repo.path,
            &["rev-parse", "--verify", "--end-of-options", &fetched],
        )
        .or_else(|_| {
            run_git(
                &repo.path,
                &["rev-parse", "--verify", "--end-of-options", &explicit],
            )
        })
        .with_context(|| format!("resolve requested base for {}", repo.id))?
    } else {
        let branches = repo
            .default_branch
            .as_deref()
            .map(|branch| vec![branch])
            .unwrap_or_else(|| vec!["main", "master", "develop"]);
        branches
            .into_iter()
            .find_map(|branch| {
                run_git(
                    &repo.path,
                    &[
                        "rev-parse",
                        "--verify",
                        "--end-of-options",
                        &format!("refs/remotes/origin/{branch}^{{commit}}"),
                    ],
                )
                .ok()
            })
            .with_context(|| format!("resolve fetched default branch for {}", repo.id))?
    };
    let name = format!("tend/{issue}/{}", component(&repo.id));
    let existing_branch = run_git(
        &repo.path,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("refs/heads/{name}^{{commit}}"),
        ],
    )
    .ok();
    Ok((
        name,
        existing_branch.is_some(),
        existing_branch.unwrap_or(base),
    ))
}

fn verify_registration(repo: &Repo, target: &Path) -> Result<()> {
    verify_worktree(repo, target, &mut git)
}

fn verify_worktree(repo: &Repo, target: &Path, run_git: &mut Git<'_>) -> Result<()> {
    ensure!(
        target.canonicalize()? == target,
        "workspace worktree path changed"
    );
    let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    ensure!(
        target.join(".git").is_file() && run_git(&repo.path, &args)? == run_git(target, &args)?,
        "workspace has a different Git registration"
    );
    ensure!(
        Path::new(&run_git(target, &["rev-parse", "--show-toplevel"])?) == target,
        "workspace Git worktree root changed"
    );
    Ok(())
}

fn component(value: &str) -> String {
    let mut name = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_".contains(&byte) {
            name.push(byte as char);
        } else {
            name.push_str(&format!("%{byte:02x}"));
        }
    }
    name
}

fn git(cwd: &Path, arguments: &[&str]) -> Result<String> {
    git_command(cwd, arguments, false)
}

pub fn supervised_git(
    proof: &protocol::WorkspaceStamp,
    cwd: &Path,
    arguments: &[&str],
    deadline: Option<std::time::Instant>,
    poll: &mut impl FnMut() -> Result<()>,
) -> Result<String> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--run-mount-git")
        .arg(serde_json::to_string(proof)?)
        .args(arguments)
        .current_dir(cwd)
        .env_remove(protocol::TOKEN_ENV);
    let output = codex_app::supervised_capture(command, deadline, poll)
        .with_context(|| format!("run Git {} for the Tend workspace", arguments[0]))?;
    if !output.status.success() {
        return Err(command_failure(arguments[0], output.stderr)?);
    }
    git_result(arguments, output.output()?)
}

pub(crate) fn try_mount_fence(path: &Path) -> Result<Option<fs::File>> {
    let file = fs::File::open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

pub fn mount_command_stopped(path: &Path) -> Result<bool> {
    match path.metadata() {
        Ok(metadata) if metadata.is_dir() => Ok(try_mount_fence(path)?.is_some()),
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(true)
        }
        Err(error) => Err(error.into()),
    }
}

pub fn run_mount_git(
    proof: &protocol::WorkspaceStamp,
    arguments: impl Iterator<Item = OsString>,
) -> Result<std::process::ExitStatus> {
    let fence =
        try_mount_fence(&proof.path)?.context("workspace already has a supervised Git command")?;
    let metadata = fence.metadata()?;
    ensure!(
        metadata.is_dir()
            && metadata.dev() == proof.device
            && metadata.ino() == proof.inode
            && proof.path.canonicalize()? == proof.path,
        "mount workspace identity changed"
    );
    let mut arguments = arguments.peekable();
    let mut command = Command::new("git");
    command.env("GIT_TERMINAL_PROMPT", "0");
    let common = if arguments.peek().is_some_and(|arg| arg == "fetch") {
        let path = git(
            Path::new("."),
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        command.env("LC_ALL", "C");
        Some(fs::File::open(path).context("open Git common directory for fetch")?)
    } else {
        None
    };
    codex_app::supervise_command(command.args(arguments), common.as_ref())
}

fn git_command(cwd: &Path, arguments: &[&str], review: bool) -> Result<String> {
    let mut git = Command::new("git");
    if review {
        git.env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1");
    }
    let output = git
        .args(arguments)
        .current_dir(cwd)
        .output()
        .context("run Git for the Tend workspace")?;
    git_result(arguments, output)
}

#[derive(Debug)]
struct RefValueChanged(String);

impl std::fmt::Display for RefValueChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "git fetch failed: {}", self.0)
    }
}
impl std::error::Error for RefValueChanged {}

// Read every local diagnostic even when a large fetch prints megabytes of
// successful ref updates. Bound both individual lines and the two errors that
// can travel together in one 256 KiB sync request (including JSON escaping).
fn ref_change_diagnostic(line: &str) -> Option<bool> {
    let oid = |s: &str| matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit());
    if line.starts_with("fatal:")
        || (line.trim_start().starts_with('!') && !line.ends_with("(unable to update local ref)"))
    {
        return Some(false);
    }
    let error = line.strip_prefix("error: ")?;
    let parsed = error
        .strip_prefix("cannot lock ref 'refs/")
        .and_then(|s| s.split_once("': is at "))
        .and_then(|(_, s)| s.split_once(" but expected "));
    Some(
        parsed.is_some_and(|(actual, expected)| oid(actual) && oid(expected) && actual != expected),
    )
}

fn command_failure(command: &str, file: fs::File) -> Result<anyhow::Error> {
    const LIMIT: usize = 4096;
    let len = file.metadata()?.len();
    let mut reader = io::BufReader::new(file);
    let mut line = Vec::new();
    let mut first_change = None;
    let mut first_other = None;
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(LIMIT as u64)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        if line.len() == LIMIT && !line.ends_with(b"\n") {
            reader.skip_until(b'\n')?;
        }
        let text = String::from_utf8_lossy(&line);
        match ref_change_diagnostic(text.trim_end()) {
            Some(true) if first_change.is_none() => first_change = Some(text.trim_end().to_owned()),
            Some(false) if first_other.is_none() => first_other = Some(text.trim_end().to_owned()),
            _ => (),
        }
    }
    let retryable = command == "fetch" && first_change.is_some() && first_other.is_none();
    let mut bytes = Vec::new();
    let diagnostic = if len <= LIMIT as u64 {
        reader.rewind()?;
        reader.read_to_end(&mut bytes)?;
        String::from_utf8_lossy(&bytes).trim().to_owned()
    } else {
        reader.seek(io::SeekFrom::End(-1024))?;
        reader.read_to_end(&mut bytes)?;
        let mut lines = vec![format!(
            "[{} bytes of Git stderr; selected diagnostics and tail]",
            len
        )];
        lines.extend(first_change);
        lines.extend(first_other);
        lines.push(String::from_utf8_lossy(&bytes).trim().to_owned());
        lines.join("\n")
    };
    Ok(if retryable {
        RefValueChanged(diagnostic).into()
    } else {
        anyhow::anyhow!("git {command} failed: {diagnostic}")
    })
}

fn git_result(arguments: &[&str], output: std::process::Output) -> Result<String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git {} failed: {}", arguments[0], stderr.trim());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

pub fn serve_reclaims(
    store: crate::store::Store,
    config: std::sync::Arc<crate::config::Config>,
    root: PathBuf,
) {
    std::thread::spawn(move || {
        loop {
            let result = (|| {
                if let Some(request) = store.next_reclaim()? {
                    let result = request
                        .keys
                        .iter()
                        .try_for_each(|key| reclaim_one(&root, "workspaces", key, &config.repos))
                        .and_then(|()| {
                            request
                                .task_keys
                                .iter()
                                .try_for_each(|key| reclaim_one(&root, "tasks", key, &config.repos))
                        });
                    store.save_reclaim(protocol::WorkspaceReclaimReceipt {
                        id: request.id,
                        error: result.err().map(|error| format!("{error:#}")),
                    })?;
                }
                Ok::<_, anyhow::Error>(())
            })();
            if let Err(error) = result {
                eprintln!("Workspace reclaim: {error:#}");
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

fn reclaim_one(root: &Path, namespace: &str, key: &str, repos: &[Repo]) -> Result<()> {
    ensure!(protocol::valid_id(key), "invalid workspace key");
    let workspaces = root.join(namespace);
    let directory = workspaces.join(key);
    if !directory.try_exists()? {
        return Ok(());
    }
    let path = directory.canonicalize()?;
    ensure!(
        path == workspaces.canonicalize()?.join(key),
        "workspace path changed"
    );
    let _fence = try_mount_fence(&path)?.context("workspace mount command has not stopped")?;
    let manifest = path.join("mounts.json");
    if fs::symlink_metadata(&manifest).is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
        if namespace == "tasks" {
            // Fallback Tasks may hold other work. Only repo mount metadata
            // opts one of these directories into workspace reclaim.
            return Ok(());
        }
        if fs::read_dir(&path)?.next().is_none() {
            fs::remove_dir(path)?;
            return Ok(());
        }
        bail!("workspace is missing its ownership manifest");
    }
    let mounts = read_mounts(&path)?;
    if namespace == "tasks"
        && (mounts.is_empty() || mounts.iter().any(|mount| mount.directory.is_none()))
    {
        return Ok(());
    }
    let instructions = path.join("AGENTS.md");
    let old_guide = read_workspace_file(&instructions)?;
    if let Some(old_guide) = old_guide.as_deref() {
        let mut generated = WORKSPACE_GUIDE.to_owned();
        for mount in mounts.iter().filter(|mount| !mount.preparing) {
            generated.push_str(&mount_guide_line(mount));
            generated.push('\n');
        }
        ensure!(
            old_guide == generated.as_bytes(),
            "workspace AGENTS.md contains existing or modified content"
        );
    }
    for entry in fs::read_dir(&path)? {
        let entry = entry?;
        ensure!(
            matches!(
                entry.file_name().to_str(),
                Some("mounts.json" | "repos" | "AGENTS.md")
            ),
            "workspace contains additional files"
        );
    }
    let mounts_root = path.join("repos");
    let mut targets = Vec::new();
    for mount in &mounts {
        let repo = repos
            .iter()
            .find(|repo| repo.id == mount.repo_id)
            .context("workspace repository registration is unavailable")?;
        let target = path.join(&mount.path);
        ensure!(
            mount.path == PathBuf::from("repos").join(component(&repo.id)),
            "workspace mount path changed"
        );
        match fs::symlink_metadata(&target) {
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        }
        mount.verify_directory(&target)?;
        if mount.preparing && fs::read_dir(&target)?.next().is_none() {
            targets.push((None, target));
            continue;
        }
        verify_registration(repo, &target)?;
        if mount.preparing {
            ensure!(
                git(&target, &["symbolic-ref", "HEAD"])?
                    == format!("refs/heads/tend/{key}/{}", component(&repo.id)),
                "incomplete checkout does not have the reserved worktree branch"
            );
        }
        ensure!(
            git(
                &target,
                &[
                    "status",
                    "--porcelain",
                    "--ignored=matching",
                    "--untracked-files=all"
                ]
            )?
            .is_empty(),
            "workspace has uncommitted changes in {}",
            repo.id
        );
        targets.push((Some(repo), target));
    }
    if mounts_root.try_exists()? {
        for entry in fs::read_dir(&mounts_root)? {
            let entry = entry?.path();
            ensure!(
                targets.iter().any(|(_, target)| target == &entry),
                "workspace contains an unregistered mount"
            );
        }
    }
    for (repo, target) in targets {
        if let Some(repo) = repo {
            let target = target.to_str().context("workspace path must be UTF-8")?;
            git(&repo.path, &["worktree", "remove", target])
                .context("remove clean managed Git worktree")?;
        } else {
            fs::remove_dir(target)?;
        }
    }
    if mounts_root.try_exists()? {
        fs::remove_dir(mounts_root)?;
    }
    if old_guide.is_some() {
        fs::remove_file(instructions)?;
    }
    fs::remove_file(manifest)?;
    fs::remove_dir(path)?;
    Ok(())
}

pub(crate) fn retention_mounts(workspace: &Path, repos: &[Repo]) -> Result<Vec<PathBuf>> {
    ensure!(
        workspace
            .join(".git")
            .symlink_metadata()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            && !(workspace.join("HEAD").exists() && workspace.join("objects").exists()),
        "workspace_root_is_an_independent_repository"
    );
    ensure!(
        workspace
            .join("mounts.json")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file()),
        "workspace_mount_manifest_missing_or_changed"
    );
    let mut verified = Vec::new();
    for mount in read_mounts(workspace)? {
        ensure!(
            !mount.preparing && mount.directory.is_some(),
            "unverified_workspace_mount"
        );
        let repo = repos
            .iter()
            .find(|repo| repo.id == mount.repo_id)
            .context("workspace_repo_registration_missing")?;
        ensure!(
            mount.path == PathBuf::from("repos").join(component(&repo.id)),
            "workspace_mount_path_changed"
        );
        let path = workspace.join(&mount.path);
        mount.verify_directory(&path)?;
        verify_registration(repo, &path)?;
        verified.push(path);
    }
    Ok(verified)
}

pub fn discussion_mounts(
    root: &Path,
    relative: &str,
    proof: &protocol::WorkspaceStamp,
    repo_ids: &[String],
    repos: &[Repo],
) -> Result<Vec<protocol::DiscussionMount>> {
    let (namespace, key) = relative
        .split_once('/')
        .context("invalid workspace binding")?;
    ensure!(
        matches!(namespace, "workspaces" | "tasks") && protocol::valid_id(key),
        "invalid workspace binding"
    );
    let expected = root.canonicalize()?.join(relative);
    ensure!(
        expected.canonicalize()? == expected && stamp(&expected)? == *proof,
        "workspace reclaimed or replaced"
    );
    let manifest = expected.join("mounts.json");
    if !manifest.is_file() {
        return Ok(Vec::new());
    }
    ensure!(
        manifest.canonicalize()? == manifest,
        "workspace manifest changed"
    );
    let mounts: Vec<Mount> = serde_json::from_slice(&fs::read(manifest)?)?;
    let mut found = Vec::new();
    for repo in repos.iter().filter(|repo| repo_ids.contains(&repo.id)) {
        let relative = PathBuf::from("repos").join(component(&repo.id));
        let Some(mount) = mounts
            .iter()
            .find(|mount| mount.repo_id == repo.id && mount.path == relative && !mount.preparing)
        else {
            continue;
        };
        let target = expected.join(relative);
        if target.canonicalize().ok().as_ref() != Some(&target)
            || mount.verify_directory(&target).is_err()
            || verify_registration(repo, &target).is_err()
            || git(&target, &["rev-parse", "--show-toplevel"])
                .ok()
                .as_deref()
                != target.to_str()
        {
            continue;
        }
        let git_dir =
            PathBuf::from(git(&target, &["rev-parse", "--absolute-git-dir"])?).canonicalize()?;
        let common_dir = PathBuf::from(git(
            &repo.path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?)
        .canonicalize()?;
        if !git_dir.starts_with(&common_dir) {
            continue;
        }
        found.push(protocol::DiscussionMount {
            repo_id: repo.id.clone(),
            stamp: stamp(&target)?,
            git_dir,
            common_dir,
        });
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_only_a_local_ref_compare_and_swap_failure() {
        let diagnostic = format!(
            "error: cannot lock ref 'refs/remotes/origin/main': is at {} but expected {}",
            "a".repeat(40),
            "b".repeat(40)
        );
        assert_eq!(ref_change_diagnostic(&diagnostic), Some(true));
        for other in [
            "error: cannot open '.git/FETCH_HEAD': Permission denied",
            "fatal: not a git repository",
            "error: cannot lock ref 'refs/remotes/origin/main': File exists",
            " ! [rejected] v1 -> v1 (would clobber existing tag)",
        ] {
            assert_eq!(ref_change_diagnostic(other), Some(false));
        }
        assert_eq!(
            ref_change_diagnostic(&format!("remote: {diagnostic}")),
            None
        );
    }

    #[test]
    fn managed_workspace_open_rejects_namespace_and_leaf_aliases() -> Result<()> {
        let root = std::env::temp_dir().join(format!("tend-workspace-path-{}", protocol::new_id()));
        fs::create_dir(&root)?;
        let result = (|| {
            let stage = checked_directory(&root, "workspaces/example", true)?.unwrap();
            let stage = stage.canonicalize()?;
            std::os::unix::fs::symlink(&stage, root.join("workspaces/alias"))?;
            assert!(checked_directory(&root, "workspaces/alias", true).is_err());
            assert!(checked_directory(&root, "workspaces/alias", false).is_err());
            assert!(check_workspace_aliases(&root.canonicalize()?, &stage).is_err());
            fs::remove_file(root.join("workspaces/alias"))?;
            assert!(check_workspace_aliases(&root.canonicalize()?, &stage).is_ok());
            std::os::unix::fs::symlink(root.join("workspaces"), root.join("tasks"))?;
            assert!(checked_directory(&root, "tasks/example", false).is_err());
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }
}
