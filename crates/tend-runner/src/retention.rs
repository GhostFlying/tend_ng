mod cargo;

use crate::{Server, config::Config, store::Store, workspace};
use anyhow::{Context, Result, ensure};
use protocol::{
    RetentionAction, RetentionGrant, RetentionObservation, RetentionPage, RetentionRequest,
    RetentionWorkspace, WorkspaceStamp, valid_id, valid_workspace_path,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File},
    io::{ErrorKind, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Target {
    index: usize,
    stamp: WorkspaceStamp,
    tree: String,
    checkout: PathBuf,
}

#[derive(Deserialize, Serialize)]
struct Journal {
    origin: String,
    grant: RetentionGrant,
    stage: WorkspaceStamp,
    targets: Vec<Target>,
    observation: RetentionObservation,
    finalized_at: Option<u64>,
}

impl Journal {
    fn load(dir: &Path) -> Result<Option<Self>> {
        Ok(match File::open(dir.join("journal.json")) {
            Ok(file) => Some(serde_json::from_reader(file)?),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        })
    }

    fn save(&self, dir: &Path) -> Result<()> {
        let tmp = dir.join("journal.tmp");
        let mut file = File::create(&tmp)?;
        serde_json::to_writer(&mut file, self)?;
        file.flush()?;
        file.sync_all()?;
        fs::rename(tmp, dir.join("journal.json"))?;
        File::open(dir)?.sync_all()?;
        Ok(())
    }
}

struct Worker {
    store: Store,
    config: Arc<Config>,
    root: PathBuf,
    spool: PathBuf,
    server: Arc<Server>,
}

pub fn start(store: Store, config: Arc<Config>, root: PathBuf, server: Arc<Server>) {
    thread::spawn(move || {
        let result = (|| {
            let root = root.canonicalize()?;
            let spool = crate::host_data_root(&root, &config.host_id).join("workspace-retention");
            fs::create_dir_all(&spool)?;
            ensure!(
                spool.canonicalize()? == spool,
                "retention spool path changed"
            );
            Worker {
                store,
                config,
                root,
                spool,
                server,
            }
            .run()
        })();
        if let Err(error) = result {
            eprintln!("Workspace retention worker: {error:#}");
        }
    });
}

#[derive(Deserialize)]
struct Authorization {
    authorized: bool,
    reason: Option<String>,
}

#[derive(Deserialize)]
struct Recorded {
    recorded: bool,
}

impl Worker {
    fn request<T: DeserializeOwned>(&self, action: RetentionAction) -> Result<T> {
        let url = format!(
            "{}/api/v1/runners/{}/workspace-retention",
            self.server.base, self.config.runner_id
        );
        let request = RetentionRequest {
            workspace_root: self
                .root
                .to_str()
                .context("non-UTF-8 workspace root")?
                .to_owned(),
            action,
        };
        Ok(self
            .server
            .http
            .post(&url)
            .set("Authorization", &self.server.auth)
            .send_json(serde_json::to_value(request)?)?
            .into_json()?)
    }

    fn run(&self) -> Result<()> {
        let mut next_daily = Instant::now();
        let mut after = 0;
        let mut recover_after = 0;
        loop {
            match self.cycle(
                (Instant::now() >= next_daily).then_some(after),
                &mut recover_after,
            ) {
                Ok(Some(cursor)) => {
                    after = cursor;
                    if cursor == 0 {
                        next_daily =
                            Instant::now() + Duration::from_secs(protocol::RETENTION_DAY as u64);
                    }
                }
                Ok(None) => (),
                Err(error)
                    if matches!(
                        error.downcast_ref::<ureq::Error>(),
                        Some(ureq::Error::Status(404 | 405 | 409, _))
                    ) =>
                {
                    // Older Server, first heartbeat, or a drained predecessor.
                }
                Err(error) => eprintln!("Workspace retention: {error:#}"),
            }
            thread::sleep(Duration::from_secs(5));
        }
    }

    fn cycle(&self, after: Option<i64>, recover_after: &mut i64) -> Result<Option<i64>> {
        let page: RetentionPage = self.request(RetentionAction::Poll {
            after,
            recover_after: *recover_after,
        })?;
        // A problem restoring one workspace must neither unlock it nor
        // prevent inspection and settlement of other workspaces on this Host.
        *recover_after = page.recovery.as_ref().map_or(0, |item| item.seq);
        if let Some(item) = page.recovery
            && let Err(error) = self.recover(item.grant)
        {
            eprintln!(
                "Resume workspace retention operation {}: {error:#}",
                item.seq
            );
        }
        if let Err(error) = self.retry_journals() {
            eprintln!("Read Host retention spool: {error:#}");
        }
        for workspace in page.candidates {
            let id = workspace.id;
            if let Err(error) = self.inspect(workspace) {
                eprintln!("Inspect retention for workspace {id}: {error:#}");
            }
        }
        Ok(after
            .filter(|_| page.scan_allowed)
            .map(|_| page.next.unwrap_or(0)))
    }

    fn stage(&self, path: &str) -> Result<PathBuf> {
        workspace::checked_directory(&self.root, path, false)?.context("workspace_missing")
    }

    fn local_conflict(&self, path: &str, stamp: &WorkspaceStamp) -> Result<Option<String>> {
        ensure!(
            self.stage(path)? == stamp.path && workspace::stamp(&stamp.path)? == *stamp,
            "workspace_path_changed"
        );
        if let Err(error) = workspace::check_workspace_aliases(&self.root, &stamp.path)
            .and_then(|()| cargo::check_managed_mounts(&self.root))
        {
            return Ok(Some(error.to_string()));
        }
        Ok(self
            .store
            .retention_conflict(path, stamp)?
            .map(str::to_owned))
    }

    fn finish(&self, grant: &RetentionGrant, observation: &RetentionObservation) -> Result<bool> {
        Ok(self
            .request::<Recorded>(RetentionAction::Finish {
                grant: grant.clone(),
                observation: observation.clone(),
            })?
            .recorded)
    }

    fn inspect(&self, workspace: RetentionWorkspace) -> Result<()> {
        let mut grant = RetentionGrant {
            operation_id: protocol::new_id(),
            workspace,
            workspace_stamp: None,
        };
        let mut observation = RetentionObservation::default();
        let stage = match self.stage(&grant.workspace.path) {
            Ok(stage) => stage,
            Err(error) => {
                if grant.workspace.measure {
                    observation.size_unavailable = Some(error.to_string());
                }
                observation.reason = Some(error.to_string());
                self.finish(&grant, &observation)?;
                return Ok(());
            }
        };
        let Some(_lock) = workspace::try_mount_fence(&stage)? else {
            observation.reason = Some("workspace_fence_busy".into());
            self.finish(&grant, &observation)?;
            return Ok(());
        };
        let stamp = workspace::stamp(&stage)?;
        if let Some(reason) = self.local_conflict(&grant.workspace.path, &stamp)? {
            observation.reason = Some(reason);
            self.finish(&grant, &observation)?;
            return Ok(());
        }
        grant.workspace_stamp = Some(stamp.clone());
        let (observation, targets) =
            cargo::probe(&stage, &self.config.repos, grant.workspace.measure);
        if !grant.workspace.cleanup_due || targets.is_empty() {
            self.finish(&grant, &observation)?;
            return Ok(());
        }
        let journal = Journal {
            origin: self.config.runner_id.clone(),
            stage: stamp,
            grant,
            targets,
            observation,
            finalized_at: None,
        };
        self.create_journal(journal)
    }

    fn create_journal(&self, mut journal: Journal) -> Result<()> {
        let dir = self.spool.join(&journal.grant.operation_id);
        fs::create_dir(&dir)?;
        File::open(&self.spool)?.sync_all()?;
        journal.save(&dir)?;
        let _journal_lock =
            workspace::try_mount_fence(&dir)?.context("new cleanup journal is busy")?;
        self.apply(&dir, &mut journal, true, None)
    }

    fn recover(&self, grant: RetentionGrant) -> Result<()> {
        let dir = self.spool.join(&grant.operation_id);
        ensure!(
            valid_id(&grant.operation_id),
            "invalid retention operation identity"
        );
        let _journal_lock = if let Some(meta) = maybe_metadata(&dir)? {
            ensure!(
                meta.is_dir() && dir.canonicalize()? == dir,
                "retention journal path changed"
            );
            let Some(lock) = workspace::try_mount_fence(&dir)? else {
                return Ok(());
            };
            Some(lock)
        } else {
            None
        };
        if let Some(mut journal) = Journal::load(&dir)? {
            ensure!(
                serde_json::to_value(&journal.grant)? == serde_json::to_value(&grant)?,
                "workspace retention journal does not match the Server grant"
            );
            return self.resume(&dir, &mut journal);
        }
        // Missing evidence is neither a successful cleanup nor permission
        // to release an operation that may already have moved a directory.
        anyhow::bail!("original_cleanup_journal_missing")
    }

    fn retry_journals(&self) -> Result<()> {
        // Only the small Host retention spool, never historical workspaces.
        for entry in fs::read_dir(&self.spool)? {
            let result = (|| {
                let entry = entry?;
                if !valid_id(entry.file_name().to_str().unwrap_or_default())
                    || !entry.file_type()?.is_dir()
                {
                    return Ok(());
                }
                let path = entry.path();
                let Some(_lock) = workspace::try_mount_fence(&path)? else {
                    return Ok(());
                };
                if let Some(mut journal) = Journal::load(&path)?
                    && (journal.finalized_at.is_some() || journal.origin == self.config.runner_id)
                {
                    self.resume(&path, &mut journal)?;
                }
                Ok::<_, anyhow::Error>(())
            })();
            if let Err(error) = result
                && !matches!(
                    error.downcast_ref::<ureq::Error>(),
                    Some(ureq::Error::Status(409, _))
                )
                && !error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == ErrorKind::NotFound)
            {
                eprintln!("Retry Host retention journal: {error:#}");
            }
        }
        Ok(())
    }

    fn resume(&self, dir: &Path, journal: &mut Journal) -> Result<()> {
        if journal.finalized_at.is_some() {
            return self.settle(dir, journal);
        }
        let stage = self.stage(&journal.grant.workspace.path);
        let guard = match stage.as_ref() {
            Ok(stage) => {
                let Some(lock) = workspace::try_mount_fence(stage)? else {
                    return Ok(());
                };
                Some(lock)
            }
            Err(_) => None,
        };
        let same = stage
            .as_ref()
            .ok()
            .is_some_and(|path| workspace::stamp(path).is_ok_and(|stamp| stamp == journal.stage));
        let valid = guard.is_some() && same;
        // When retrying after releasing the local fence, recheck the tree
        // itself, not just the inode of its root.
        let (_, checked) = if valid
            && journal
                .targets
                .iter()
                .any(|target| target.stamp.path.exists())
        {
            cargo::probe(&journal.stage.path, &self.config.repos, false)
        } else {
            (RetentionObservation::default(), Vec::new())
        };
        self.apply(dir, journal, valid, Some(&checked))
    }

    fn apply(
        &self,
        dir: &Path,
        journal: &mut Journal,
        stage_valid: bool,
        checked: Option<&[Target]>,
    ) -> Result<()> {
        let stage = &journal.stage.path;
        let mut to_move = Vec::new();
        for target in &journal.targets {
            let trash = dir.join(format!("cache-{}", target.index));
            let state = journal
                .observation
                .directories
                .get_mut(target.index)
                .context("invalid journal directory index")?;
            if maybe_metadata(&trash)?.is_some() {
                self.confirm_isolation(&journal.stage, target, &trash, state, stage_valid)?;
            } else if stage_valid
                && matches_stamp(&target.stamp)?
                && checked
                    .is_none_or(|checked| checked.iter().any(|other| same_tree(target, other)))
            {
                to_move.push(target);
            } else {
                state.state = "skipped".into();
                state.reason = Some("workspace_or_target_changed".into());
            }
        }
        if !to_move.is_empty() {
            let mut authorization = if let Some(reason) =
                self.local_conflict(&journal.grant.workspace.path, &journal.stage)?
            {
                Authorization {
                    authorized: false,
                    reason: Some(reason),
                }
            } else {
                self.request::<Authorization>(RetentionAction::Grant {
                    grant: journal.grant.clone(),
                })?
            };
            let mut current = Vec::new();
            if authorization.authorized {
                // Git scope, Cargo configuration and the complete bounded
                // tree must still match after the Server roundtrip.
                if let Some(reason) =
                    self.local_conflict(&journal.grant.workspace.path, &journal.stage)?
                {
                    authorization = Authorization {
                        authorized: false,
                        reason: Some(reason),
                    };
                } else {
                    (_, current) = cargo::probe(stage, &self.config.repos, false);
                }
            }
            if authorization.authorized
                && to_move
                    .iter()
                    .any(|target| current.iter().any(|other| same_tree(target, other)))
            {
                // Do not treat time spent probing as authority to ignore an
                // input that arrived meanwhile. This read uses the original
                // operation and its already-held workspace fence.
                authorization = self.request::<Authorization>(RetentionAction::Grant {
                    grant: journal.grant.clone(),
                })?;
            }
            for target in to_move {
                let state = journal
                    .observation
                    .directories
                    .get_mut(target.index)
                    .context("invalid journal directory index")?;
                if !authorization.authorized
                    || !current.iter().any(|other| same_tree(target, other))
                {
                    state.state = "skipped".into();
                    state.reason = authorization
                        .reason
                        .clone()
                        .or_else(|| Some("cargo_tree_changed_since_probe".into()));
                    continue;
                }
                let trash = dir.join(format!("cache-{}", target.index));
                let result = (|| {
                    ensure!(
                        workspace::stamp(stage)? == journal.stage && matches_stamp(&target.stamp)?,
                        "workspace_or_target_changed"
                    );
                    cargo::check_mounts(stage, &target.stamp.path)?;
                    ensure!(
                        maybe_metadata(&trash)?.is_none(),
                        "isolation_destination_already_exists"
                    );
                    rename_without_replace(&target.stamp.path, &trash)
                        .context("could_not_isolate_cargo_output")?;
                    Ok::<_, anyhow::Error>(())
                })();
                if let Err(error) = result {
                    state.state = "skipped".into();
                    state.reason = Some(error.to_string());
                } else {
                    self.confirm_isolation(&journal.stage, target, &trash, state, stage_valid)?;
                }
            }
        }
        // Measure the remaining footprint, without the detached output.
        if journal.grant.workspace.measure
            && journal
                .observation
                .directories
                .iter()
                .any(|entry| entry.state == "detached")
        {
            if stage_valid {
                cargo::measure_size(stage, &mut journal.observation);
            } else {
                journal.observation.allocated_bytes = None;
                journal.observation.size_unavailable =
                    Some("workspace_changed_after_cleanup".into());
            }
        }
        journal.finalized_at = Some(u64::try_from(
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
        )?);
        journal.save(dir)?;
        self.settle(dir, journal)
    }

    fn confirm_isolation(
        &self,
        stamp: &WorkspaceStamp,
        target: &Target,
        trash: &Path,
        state: &mut protocol::RetentionDirectory,
        stage_valid: bool,
    ) -> Result<()> {
        sync_rename(&target.stamp.path, trash)?;
        let verified = maybe_metadata(trash)?
            .is_some_and(|meta| matches_inode(&target.stamp, &meta))
            && cargo::check_mounts(&self.spool, trash)
                .and_then(|()| cargo::git_scope(&stamp.path, &target.checkout, &target.stamp.path))
                .and_then(|()| cargo::tree_evidence(trash))
                .is_ok_and(|tree| tree == target.tree);
        if verified {
            state.state = "detached".into();
            state.reason = None;
            return Ok(());
        }
        // No unlink is allowed for an unverified tree. Restore the original
        // name if the still-fenced path is empty and within the same stage.
        let original = &target.stamp.path;
        let parent = original.parent().context("cache has no original parent")?;
        let stage = &stamp.path;
        if stage_valid
            && workspace::stamp(stage).is_ok_and(|current| current == *stamp)
            && parent.starts_with(stage)
            && parent.canonicalize().is_ok_and(|p| p == parent)
            && maybe_metadata(original)?.is_none()
            && cargo::check_mounts(stage, original).is_ok()
            && rename_without_replace(trash, original).is_ok()
        {
            sync_rename(trash, original)?;
            state.state = "skipped".into();
            state.reason = Some("cargo_tree_changed_restored".into());
        } else {
            state.state = "retained".into();
            state.reason = Some("cargo_tree_changed_preserved_in_host_spool".into());
        }
        Ok(())
    }

    fn settle(&self, dir: &Path, journal: &Journal) -> Result<()> {
        self.publish_property(journal)?;
        if !self.finish(&journal.grant, &journal.observation)? {
            ensure!(
                !journal
                    .observation
                    .directories
                    .iter()
                    .any(|entry| matches!(entry.state.as_str(), "detached" | "retained")),
                "Server rejected the original Cargo isolation receipt"
            );
        }
        for target in &journal.targets {
            if journal
                .observation
                .directories
                .get(target.index)
                .context("invalid journal directory index")?
                .state
                != "detached"
            {
                continue;
            }
            let path = dir.join(format!("cache-{}", target.index));
            if let Some(meta) = maybe_metadata(&path)? {
                ensure!(
                    matches_inode(&target.stamp, &meta),
                    "isolated Cargo output identity changed"
                );
                cargo::check_mounts(&self.spool, &path)?;
                fs::remove_dir_all(&path)?;
            }
        }
        if journal
            .observation
            .directories
            .iter()
            .any(|entry| entry.state == "retained")
        {
            let root = self.spool.join("preserved");
            fs::create_dir_all(&root)?;
            ensure!(
                root.canonicalize()? == root,
                "preserved retention spool was replaced"
            );
            let destination = root.join(&journal.grant.operation_id);
            ensure!(
                maybe_metadata(&destination)?.is_none(),
                "preserved operation destination exists"
            );
            rename_without_replace(dir, &destination)?;
            File::open(&root)?.sync_all()?;
            File::open(&self.spool)?.sync_all()?;
            return Ok(());
        }
        fs::remove_file(dir.join("journal.json"))?;
        fs::remove_dir(dir)?;
        File::open(&self.spool)?.sync_all()?;
        Ok(())
    }

    fn publish_property(&self, journal: &Journal) -> Result<()> {
        let directories = journal
            .observation
            .directories
            .iter()
            .filter(|entry| entry.state == "detached")
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>();
        if directories.is_empty() {
            return Ok(());
        }
        let Some(path) = property_path(&self.spool, &journal.grant.workspace.path) else {
            anyhow::bail!("invalid retention property binding");
        };
        let parent = path.parent().context("retention property has no parent")?;
        fs::create_dir_all(parent)?;
        ensure!(
            parent.canonicalize()? == parent,
            "retention property path changed"
        );
        let _guard = workspace::try_mount_fence(parent)?.context("retention property is busy")?;
        let property = Property {
            workspace: journal.stage.clone(),
            operation_id: journal.grant.operation_id.clone(),
            detached_at_ms: journal
                .finalized_at
                .context("retention operation has not completed")?,
            directories,
        };
        if read_property(&path).is_some_and(|saved| saved.detached_at_ms >= property.detached_at_ms)
        {
            return Ok(());
        }
        let temp = path.with_extension(&journal.grant.operation_id);
        let mut file = File::create(&temp)?;
        serde_json::to_writer(&mut file, &property)?;
        file.sync_all()?;
        fs::rename(temp, &path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
struct Property {
    workspace: WorkspaceStamp,
    operation_id: String,
    detached_at_ms: u64,
    directories: Vec<String>,
}

fn property_path(spool: &Path, path: &str) -> Option<PathBuf> {
    valid_workspace_path(path).then(|| spool.join("properties").join(format!("{path}.json")))
}

fn read_property(path: &Path) -> Option<Property> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 65_536 {
        return None;
    }
    serde_json::from_reader(File::open(path).ok()?).ok()
}

// This is background for the current Run, not an Issue input or a wake.
pub fn background(root: &Path, host: &str, cwd: &Path) -> Option<serde_json::Value> {
    let root = root.canonicalize().ok()?;
    let cwd = cwd.canonicalize().ok()?;
    let path = cwd.strip_prefix(&root).ok()?.to_str()?;
    let spool = crate::host_data_root(&root, host).join("workspace-retention");
    let saved = read_property(&property_path(&spool, path)?)?;
    if workspace::stamp(&cwd).ok()? != saved.workspace {
        return None;
    }
    Some(serde_json::json!({
        "operation_id": saved.operation_id,
        "detached_at_ms": saved.detached_at_ms,
        "cargo_directories": saved.directories,
    }))
}

fn same_tree(left: &Target, right: &Target) -> bool {
    left.stamp == right.stamp && left.tree == right.tree && left.checkout == right.checkout
}

fn matches_inode(stamp: &WorkspaceStamp, metadata: &fs::Metadata) -> bool {
    metadata.is_dir() && metadata.ino() == stamp.inode && metadata.dev() == stamp.device
}

fn matches_stamp(stamp: &WorkspaceStamp) -> Result<bool> {
    let Some(meta) = maybe_metadata(&stamp.path)? else {
        return Ok(false);
    };
    Ok(matches_inode(stamp, &meta) && stamp.path.canonicalize()? == stamp.path)
}

fn maybe_metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    Ok(match path.symlink_metadata() {
        Ok(meta) => Some(meta),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    })
}

#[cfg(target_os = "linux")]
fn rename_without_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // Both C strings remain alive for the syscall. This operation cannot
    // replace even an empty directory created at the destination meanwhile.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn rename_without_replace(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

fn sync_rename(original: &Path, isolated: &Path) -> Result<()> {
    if let Some(parent) = original.parent() {
        match File::open(parent) {
            Ok(dir) => dir.sync_all()?,
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    File::open(isolated.parent().context("isolated cache has no parent")?)?.sync_all()?;
    Ok(())
}
