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
    os::unix::{ffi::OsStringExt, fs::MetadataExt},
    path::{Component, Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const CACHE_TAG: &str = concat!(
    "Signature: 8a477f597d28d172789f06886806bc55\n",
    "# This file is a cache directory tag created by cargo.\n",
    "# For information about cache directory tags see https://bford.info/cachedir/\n"
);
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
        for path in [repo.join("target"), normalize(&meta.target_directory)] {
            if !seen.insert(path.clone()) {
                continue;
            }
            let label = display(&path);
            let inspected = safe_target(stage, &repo, &path);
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

fn safe_target(stage: &Path, repo: &Path, target: &Path) -> Result<String> {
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
            git.current_dir(repo).args(args).arg(relative);
            Ok(output(git)
                .context("git_path_check_failed")?
                .stdout
                .is_empty())
        };
        ensure!(
            is_unclaimed(&[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
                "--"
            ])?,
            "tracked_or_unignored_files"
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
    let rustc = target.join(".rustc_info.json");
    ensure!(
        tag.symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() < 4096)
            && rustc
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() < 1024 * 1024),
        "no_cargo_cache_markers"
    );
    ensure!(
        fs::read_to_string(tag)? == CACHE_TAG,
        "invalid_cargo_cache_tag"
    );
    let info: serde_json::Value = serde_json::from_slice(&fs::read(rustc)?)?;
    ensure!(
        info["rustc_fingerprint"].is_number() && info["outputs"].is_object(),
        "invalid_cargo_compiler_cache"
    );
    let mut walk = TreeWalk {
        dev: meta.dev(),
        remaining: WALK_LIMIT,
        digest: Sha256::new(),
    };
    walk.inspect(target, Layout::Root, 0)?;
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

#[derive(Copy, Clone)]
enum Layout {
    Root,
    Triple,
    Profile,
    Artifact,
    Fingerprint,
    FingerprintUnit,
    Build,
    Incremental,
    IncrementalUnit,
    IncrementalState,
}

struct TreeWalk {
    dev: u64,
    remaining: usize,
    digest: Sha256,
}

impl TreeWalk {
    fn inspect(&mut self, dir: &Path, layout: Layout, depth: usize) -> Result<()> {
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
        entries.sort_unstable_by_key(|entry| entry.file_name());
        self.digest.update(b"start directory");
        for entry in entries {
            let metadata = entry.path().symlink_metadata()?;
            ensure!(metadata.dev() == self.dev, "target_mount_boundary");
            ensure!(!metadata.is_symlink(), "symlink_in_target");
            let name = entry.file_name();
            let name = name.to_str().context("non_utf8_cache_entry")?;
            self.digest.update((name.len() as u64).to_le_bytes());
            self.digest.update(name.as_bytes());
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
                let child = match (layout, name) {
                    (Layout::Root | Layout::Triple, "debug" | "release") => Layout::Profile,
                    (Layout::Root, triple)
                        if triple.contains('-')
                            && triple
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                            && (entry.path().join("debug").is_dir()
                                || entry.path().join("release").is_dir()) =>
                    {
                        Layout::Triple
                    }
                    (Layout::Root, "tmp") if fs::read_dir(entry.path())?.next().is_none() => {
                        continue;
                    }
                    (Layout::Profile, ".fingerprint") => Layout::Fingerprint,
                    (Layout::Profile, "build") => Layout::Build,
                    (Layout::Profile, "deps" | "examples") => Layout::Artifact,
                    (Layout::Profile, "incremental") => Layout::Incremental,
                    (Layout::Fingerprint, name) if unit_hash(name) => Layout::FingerprintUnit,
                    (Layout::Build, _) => bail!("opaque_cargo_build_script_output"),
                    (Layout::Incremental, name) if name.contains('-') => Layout::IncrementalUnit,
                    (Layout::IncrementalUnit, name) if name.starts_with("s-") => {
                        Layout::IncrementalState
                    }
                    _ => bail!("unrecognized_directory_in_cargo_target"),
                };
                self.inspect(&entry.path(), child, depth + 1)?;
                continue;
            }
            ensure!(metadata.is_file(), "non_regular_cache_entry");
            let extension = Path::new(name).extension().and_then(|ext| ext.to_str());
            let recognized = match layout {
                Layout::Root => matches!(name, "CACHEDIR.TAG" | ".rustc_info.json"),
                Layout::Triple => {
                    name == "CACHEDIR.TAG"
                        && prefix(&entry.path(), 4096)
                            .is_some_and(|data| data == CACHE_TAG.as_bytes())
                }
                Layout::Profile | Layout::Artifact => {
                    let artifact = entry.path();
                    match extension {
                        Some("d") => depfile(&artifact),
                        Some(
                            "a" | "dll" | "dylib" | "exe" | "lib" | "o" | "pdb" | "rlib" | "rmeta"
                            | "so" | "wasm",
                        ) => {
                            let stem = artifact
                                .file_stem()
                                .and_then(|stem| stem.to_str())
                                .unwrap_or("");
                            let stem = stem.strip_prefix("lib").unwrap_or(stem);
                            binary_artifact(&artifact) && depfile(&dir.join(format!("{stem}.d")))
                        }
                        None if name == ".cargo-lock" => metadata.len() == 0,
                        None if metadata.mode() & 0o111 != 0 => {
                            binary_artifact(&artifact) && depfile(&dir.join(format!("{name}.d")))
                        }
                        _ => false,
                    }
                }
                Layout::FingerprintUnit => fingerprint_file(dir, name),
                Layout::IncrementalUnit => {
                    name.starts_with("s-") && extension == Some("lock") && metadata.len() == 0
                }
                Layout::IncrementalState => {
                    (matches!(
                        name,
                        "dep-graph.bin" | "query-cache.bin" | "work-products.bin"
                    ) && prefix(&entry.path(), 7)
                        .is_some_and(|data| data.starts_with(b"RSIC\0\0")))
                        || matches!(extension, Some("o" | "bc" | "rmeta"))
                            && binary_artifact(&entry.path())
                }
                Layout::Fingerprint | Layout::Build | Layout::Incremental => false,
            };
            ensure!(recognized, "unrecognized_file_in_cargo_target");
        }
        self.digest.update(b"end directory");
        Ok(())
    }
}

fn prefix(path: &Path, bytes: u64) -> Option<Vec<u8>> {
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(bytes)
        .read_to_end(&mut data)
        .ok()?;
    Some(data)
}

fn depfile(path: &Path) -> bool {
    prefix(path, 8192).is_some_and(|bytes| {
        // rustc's make-style dependency records start with an output path.
        let first = bytes
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default();
        first.starts_with(b"/") && first.windows(2).any(|pair| pair == b": ")
    })
}

fn binary_artifact(path: &Path) -> bool {
    prefix(path, 32).is_some_and(|head| {
        [
            b"\x7fELF".as_slice(),
            b"!<arch>\n",
            b"\0asm",
            b"MZ",
            b"rust\0",
            b"BC\xc0\xde",
            b"\xcf\xfa\xed\xfe",
            b"\xce\xfa\xed\xfe",
            b"Microsoft C/C++ MSF",
        ]
        .iter()
        .any(|magic| head.starts_with(magic))
    })
}

fn fingerprint_file(dir: &Path, name: &str) -> bool {
    if name == "invoked.timestamp" {
        return prefix(&dir.join(name), 256)
            .is_some_and(|data| data == b"This file has an mtime of when this was started.");
    }
    let unit = name.strip_prefix("dep-").unwrap_or(name);
    let unit = unit.strip_suffix(".json").unwrap_or(unit);
    if ![
        "bin-",
        "lib-",
        "test-",
        "example-",
        "build-script-",
        "run-build-script-",
    ]
    .iter()
    .any(|prefix| unit.starts_with(prefix))
        || unit.contains('.')
    {
        return false;
    }
    let fingerprint = dir.join(format!("{unit}.json"));
    let Some(data) = prefix(&fingerprint, 1024 * 1024) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&data) else {
        return false;
    };
    if !(value["rustc"].is_number() && value["target"].is_number() && value["profile"].is_number())
    {
        return false;
    }
    if name.ends_with(".json") {
        true
    } else if name.starts_with("dep-") {
        prefix(&dir.join(name), 6).is_some_and(|data| data == [1, 0, 0, 0, 255, 1])
    } else {
        prefix(&dir.join(name), 17)
            .is_some_and(|data| data.len() == 16 && data.iter().all(u8::is_ascii_hexdigit))
    }
}

fn unit_hash(name: &str) -> bool {
    name.rsplit_once('-').is_some_and(|(_, suffix)| {
        suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    })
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
