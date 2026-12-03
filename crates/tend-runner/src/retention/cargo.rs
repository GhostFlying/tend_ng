use super::Target;
use crate::workspace;
use anyhow::{Context, Result, bail, ensure};
use protocol::{RetentionDirectory, RetentionObservation};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    ffi::OsString,
    fs::{self, Metadata},
    io::{ErrorKind, Read},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Component, Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const CACHE_SIGNATURE: &[u8; 43] = b"Signature: 8a477f597d28d172789f06886806bc55";
const WALK_LIMIT: usize = 200_000;
const MAX_TARGETS: usize = 64;

#[derive(Deserialize)]
struct CargoMetadata {
    workspace_root: PathBuf,
    target_directory: PathBuf,
}

fn output(mut command: Command) -> Result<std::process::Output> {
    command.env_remove(protocol::TOKEN_ENV);
    let result = codex_app::supervised_output(
        command,
        Instant::now() + Duration::from_secs(8),
        &mut || Ok(()),
    )?;
    ensure!(result.status.success(), "command_failed");
    Ok(result)
}

fn metadata(repo: &Path) -> Result<CargoMetadata> {
    let manifest = repo.join("Cargo.toml");
    ensure!(
        manifest.symlink_metadata().is_ok_and(|meta| meta.is_file()),
        "no_cargo_manifest"
    );
    let mut cargo = Command::new("cargo");
    cargo.current_dir(repo).args([
        "metadata",
        "--offline",
        "--no-deps",
        "--format-version",
        "1",
    ]);
    let meta: CargoMetadata =
        serde_json::from_slice(&output(cargo).context("cargo_metadata_unavailable")?.stdout)?;
    ensure!(
        meta.workspace_root.starts_with(repo)
            && meta.workspace_root.canonicalize()? == meta.workspace_root,
        "cargo_workspace_outside_checkout"
    );
    Ok(meta)
}

pub(super) fn probe(
    stage: &Path,
    repos: &[crate::config::Repo],
    measure: bool,
) -> (RetentionObservation, Vec<Target>) {
    let mut observation = RetentionObservation::default();
    let mut targets = Vec::new();
    let mut seen = HashSet::new();
    let mounts = match workspace::retention_mounts(stage, repos) {
        Ok(mounts) => mounts,
        Err(error) => {
            observation.reason = Some(error.to_string());
            if measure {
                measure_size(stage, &mut observation);
            }
            return (observation, targets);
        }
    };
    if mounts.is_empty() {
        observation.reason = Some("no_registered_worktree".into());
    }
    for repo in mounts {
        if observation.directories.len() + 2 > MAX_TARGETS {
            observation.reason = Some("too_many_workspace_mounts".into());
            break;
        }
        let display = |path: &Path| {
            path.strip_prefix(stage).map_or_else(
                |_| "<outside workspace>".into(),
                |p| p.to_string_lossy().into_owned(),
            )
        };
        let meta = match metadata(&repo) {
            Ok(meta) => meta,
            Err(error) => {
                observation
                    .directories
                    .push(skipped(display(&repo.join("target")), error));
                continue;
            }
        };
        let current = normalize(&meta.target_directory);
        for path in [repo.join("target"), current.clone()] {
            if !seen.insert(path.clone()) {
                continue;
            }
            let label = display(&path);
            let inspected = safe_target(stage, &repo, &path, path == current);
            match inspected {
                Ok(tree) => match workspace::stamp(&path) {
                    Ok(stamp) => {
                        let index = observation.directories.len();
                        observation.directories.push(RetentionDirectory {
                            path: label,
                            state: "eligible".into(),
                            reason: None,
                        });
                        targets.push(Target {
                            index,
                            stamp,
                            tree,
                            checkout: repo.clone(),
                        });
                    }
                    Err(error) => observation.directories.push(skipped(label, error)),
                },
                Err(error) => observation.directories.push(skipped(label, error)),
            }
        }
    }
    if measure {
        measure_size(stage, &mut observation);
    }
    (observation, targets)
}

fn skipped(path: String, error: anyhow::Error) -> RetentionDirectory {
    RetentionDirectory {
        path,
        state: "skipped".into(),
        reason: Some(error.to_string()),
    }
}

// Cargo can return a path containing '..'. Do not use lexical cleanup to
// authorize traversal: reject symlinked components in the original spelling.
fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        if component == Component::ParentDir {
            if !result.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                return path.to_owned();
            }
            result.pop();
        } else {
            result.push(component);
            if result.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                return path.to_owned();
            }
        }
    }
    result
}

fn safe_target(stage: &Path, repo: &Path, target: &Path, current: bool) -> Result<String> {
    let rel = target
        .strip_prefix(stage)
        .context("target_outside_workspace")?;
    ensure!(
        !rel.as_os_str().is_empty()
            && rel.components().all(|part| match part {
                Component::Normal(name) => name.to_str().is_some_and(|s| !matches!(
                    s,
                    ".cargo" | ".git" | ".tend-host" | "artifacts" | "spool" | "rollouts"
                ) && !s
                    .starts_with(".tend-")),
                _ => false,
            }),
        "reserved_or_ambiguous_target_path"
    );
    let meta = match target.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            // An absent leaf under a symlink is not an ordinary missing target.
            ensure!(
                target
                    .ancestors()
                    .take_while(|p| *p != stage)
                    .all(|p| !p.symlink_metadata().is_ok_and(|m| m.is_symlink())),
                "symlink_target"
            );
            bail!("target_missing");
        }
        Err(error) => return Err(error.into()),
    };
    ensure!(
        meta.is_dir() && target.canonicalize()? == target,
        "symlink_or_non_directory_target"
    );
    ensure!(
        meta.dev() == stage.symlink_metadata()?.dev(),
        "target_mount_boundary"
    );
    check_mounts(stage, target)?;
    git_scope(stage, repo, target)?;
    if !current {
        // Cargo can be reconfigured after a build. A generic cache tag at
        // the old default path alone cannot attribute that tree to Cargo.
        let rustc = target.join(".rustc_info.json");
        ensure!(
            rustc
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() < 1024 * 1024),
            "no_cargo_compiler_cache"
        );
        let info: serde_json::Value = serde_json::from_slice(&fs::read(rustc)?)?;
        ensure!(
            info["rustc_fingerprint"].is_number() && info["outputs"].is_object(),
            "invalid_cargo_compiler_cache"
        );
    }
    tree_evidence(target)
}

pub(super) fn git_scope(stage: &Path, repo: &Path, target: &Path) -> Result<()> {
    ensure!(
        repo.starts_with(stage) && repo.canonicalize()? == repo,
        "checkout_scope_changed"
    );
    if let Ok(relative) = target.strip_prefix(repo) {
        ensure!(!relative.as_os_str().is_empty(), "target_is_worktree_root");
        for ancestor in target.ancestors().take_while(|p| *p != repo) {
            ensure!(!repository_marker(ancestor)?, "nested_repository");
        }
        let is_unclaimed = |args: &[&str]| -> Result<bool> {
            let mut git = Command::new("git");
            git.current_dir(repo)
                .arg("--literal-pathspecs")
                .args(args)
                .arg(relative);
            Ok(output(git)
                .context("git_path_check_failed")?
                .stdout
                .is_empty())
        };
        ensure!(
            is_unclaimed(&["ls-files", "-z", "--cached", "--"])?,
            "tracked_in_index"
        );
        ensure!(
            is_unclaimed(&["ls-tree", "-z", "HEAD", "--"])?,
            "tracked_in_head"
        );
    } else {
        // A custom output may sit beside the registered mounts, but not
        // above, inside another checkout, or inside an enclosing repository.
        let rel = target
            .strip_prefix(stage)
            .context("target_outside_workspace")?;
        ensure!(
            !rel.starts_with("repos"),
            "target_overlaps_registered_mounts"
        );
        for ancestor in target.ancestors() {
            ensure!(
                !repository_marker(ancestor)?,
                "nested_or_enclosing_repository"
            );
        }
    }
    Ok(())
}

// The root inode is tracked separately by the journal. Renaming a directory
// alters its ctime but not the identity or relative contents of its children.
pub(super) fn tree_evidence(target: &Path) -> Result<String> {
    let meta = target.symlink_metadata()?;
    ensure!(meta.is_dir(), "cargo_target_directory_changed");
    let tag = target.join("CACHEDIR.TAG");
    ensure!(
        tag.symlink_metadata().is_ok_and(|m| m.is_file()),
        "no_cargo_cache_markers"
    );
    let mut signature = [0; CACHE_SIGNATURE.len()];
    fs::File::open(tag)?
        .read_exact(&mut signature)
        .context("invalid_cargo_cache_tag")?;
    ensure!(&signature == CACHE_SIGNATURE, "invalid_cargo_cache_tag");
    let mut walk = TreeWalk {
        dev: meta.dev(),
        remaining: WALK_LIMIT,
        digest: Sha256::new(),
    };
    walk.inspect(target, 0)?;
    Ok(format!("{:x}", walk.digest.finalize()))
}

fn repository_marker(path: &Path) -> Result<bool> {
    let exists = |name| match path.join(name).symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    };
    Ok(exists(".git")? || (exists("HEAD")? && (exists("objects")? || exists("commondir")?)))
}

#[cfg(target_os = "linux")]
fn mountpoints() -> Result<Vec<PathBuf>> {
    let mut mounts = Vec::new();
    for line in fs::read_to_string("/proc/self/mountinfo")?.lines() {
        let Some(field) = line.split_ascii_whitespace().nth(4) else {
            bail!("invalid_mount_info")
        };
        let mut field = field.as_bytes().iter().copied();
        let mut bytes = Vec::new();
        while let Some(b) = field.next() {
            if b == b'\\' {
                let a = field
                    .next()
                    .context("invalid_mount_info")?
                    .wrapping_sub(b'0');
                let b = field
                    .next()
                    .context("invalid_mount_info")?
                    .wrapping_sub(b'0');
                let c = field
                    .next()
                    .context("invalid_mount_info")?
                    .wrapping_sub(b'0');
                ensure!(a <= 3 && b < 8 && c < 8, "invalid_mount_info");
                bytes.push(a * 64 + b * 8 + c);
            } else {
                bytes.push(b);
            }
        }
        mounts.push(PathBuf::from(OsString::from_vec(bytes)));
    }
    Ok(mounts)
}

#[cfg(not(target_os = "linux"))]
fn mountpoints() -> Result<Vec<PathBuf>> {
    bail!("mount_boundary_unverifiable")
}

pub(super) fn check_mounts(stage: &Path, target: &Path) -> Result<()> {
    for mount in mountpoints()? {
        ensure!(
            !mount.starts_with(target) && !(mount.starts_with(stage) && target.starts_with(&mount)),
            "target_mount_boundary"
        );
    }
    Ok(())
}

pub(super) fn check_managed_mounts(root: &Path) -> Result<()> {
    for mount in mountpoints()? {
        for namespace in ["tasks", "workspaces"] {
            if let Ok(relative) = mount.strip_prefix(root.join(namespace))
                && relative.components().count() <= 1
            {
                bail!("workspace_namespace_or_binding_mount");
            }
        }
    }
    Ok(())
}

struct TreeWalk {
    dev: u64,
    remaining: usize,
    digest: Sha256,
}

impl TreeWalk {
    fn inspect(&mut self, dir: &Path, depth: usize) -> Result<()> {
        ensure!(depth < 20, "cargo_output_depth_limit");
        ensure!(!repository_marker(dir)?, "nested_repository");
        let mut entries = Vec::new();
        for entry in fs::read_dir(dir)? {
            self.remaining = self
                .remaining
                .checked_sub(1)
                .context("cargo_output_entry_limit")?;
            entries.push(entry?);
        }
        // Phase-one journals hash an empty top-level tmp as a directory entry
        // only. The parent already included its name, inode and timestamps.
        if depth == 1 && dir.ends_with("tmp") && entries.is_empty() {
            return Ok(());
        }
        entries.sort_unstable_by_key(|entry| entry.file_name());
        self.digest.update(b"start directory");
        for entry in entries {
            let metadata = entry.path().symlink_metadata()?;
            ensure!(metadata.dev() == self.dev, "target_mount_boundary");
            ensure!(!metadata.is_symlink(), "symlink_in_target");
            let name = entry.file_name();
            self.digest.update((name.len() as u64).to_le_bytes());
            self.digest.update(name.as_os_str().as_bytes());
            for part in [
                metadata.mode() as u64,
                metadata.dev(),
                metadata.ino(),
                metadata.len(),
                metadata.mtime() as u64,
                metadata.mtime_nsec() as u64,
                metadata.ctime() as u64,
                metadata.ctime_nsec() as u64,
            ] {
                self.digest.update(part.to_le_bytes());
            }

            if metadata.is_dir() {
                self.inspect(&entry.path(), depth + 1)?;
            } else {
                ensure!(metadata.is_file(), "non_regular_cache_entry");
            }
        }
        self.digest.update(b"end directory");
        Ok(())
    }
}

pub(super) fn measure_size(root: &Path, observation: &mut RetentionObservation) {
    let result = check_mounts(root.parent().unwrap_or(root), root).and_then(|()| size_bytes(root));
    match result {
        Ok(bytes) => {
            observation.allocated_bytes = Some(bytes);
            observation.size_unavailable = None;
        }
        Err(error) => {
            observation.allocated_bytes = None;
            observation.size_unavailable = Some(error.to_string());
        }
    }
}

fn size_bytes(root: &Path) -> Result<i64> {
    fn count(
        path: &Path,
        meta: Metadata,
        dev: u64,
        seen: &mut HashSet<(u64, u64)>,
        remaining: &mut usize,
        depth: usize,
    ) -> Result<u64> {
        ensure!(depth < 60, "size_walk_depth_limit");
        *remaining = remaining.checked_sub(1).context("size_walk_entry_limit")?;
        if meta.dev() != dev || !seen.insert((meta.dev(), meta.ino())) {
            return Ok(0);
        }
        let mut blocks = meta.blocks();
        if meta.is_dir() {
            for entry in fs::read_dir(path)? {
                let path = entry?.path();
                blocks = blocks.saturating_add(count(
                    &path,
                    path.symlink_metadata()?,
                    dev,
                    seen,
                    remaining,
                    depth + 1,
                )?);
            }
        }
        Ok(blocks)
    }
    let meta = root.symlink_metadata()?;
    let dev = meta.dev();
    let blocks = count(
        root,
        meta,
        dev,
        &mut HashSet::new(),
        &mut WALK_LIMIT.clone(),
        0,
    )?;
    Ok(i64::try_from(blocks.saturating_mul(512)).unwrap_or(i64::MAX))
}
