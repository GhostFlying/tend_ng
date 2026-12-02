use super::{ChildRollouts, Rollouts, child_header, rollout_thread};
use protocol::TokenSourceGap;
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

#[derive(PartialEq, Eq)]
struct Revision {
    modified: SystemTime,
    length: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl Revision {
    fn read(path: &Path, directory: bool) -> io::Result<Self> {
        let meta = fs::symlink_metadata(path)?;
        if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
            return Err(io::Error::other("session entry changed type"));
        }
        Ok(Self {
            modified: meta.modified()?,
            length: meta.len(),
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
        })
    }
}

#[derive(Default)]
pub(super) struct Directory {
    dirs: Vec<PathBuf>,
    files: Vec<(String, PathBuf)>,
}

impl Directory {
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let mut found = Self::default();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                found.dirs.push(entry.path());
            } else if kind.is_file()
                && let Some(thread) = entry.file_name().to_str().and_then(rollout_thread)
            {
                found.files.push((thread.to_owned(), entry.path()));
            }
        }
        Ok(found)
    }

    pub(super) fn collect_into(&self, dirs: &mut Vec<PathBuf>, result: &mut Rollouts) {
        dirs.extend_from_slice(&self.dirs);
        for (thread, path) in &self.files {
            result
                .entry(thread.clone())
                .and_modify(|slot| *slot = None)
                .or_insert_with(|| Some(path.clone()));
        }
    }
}

#[derive(Default)]
pub struct RolloutCatalog {
    dirs: HashMap<PathBuf, (Revision, Directory, bool)>,
    headers: HashMap<PathBuf, (Revision, Header)>,
}

enum Header {
    Ready(Option<String>),
    Incomplete,
    Gap(TokenSourceGap),
}

impl RolloutCatalog {
    pub fn refresh(&mut self, home: &Path) -> Result<(Rollouts, ChildRollouts), TokenSourceGap> {
        self.refresh_with(home, child_header)
            .map_err(|_| TokenSourceGap::SourceUnreadable)
    }

    pub(super) fn refresh_with(
        &mut self,
        home: &Path,
        mut read: impl FnMut(&Path, &str) -> io::Result<Option<String>>,
    ) -> io::Result<(Rollouts, ChildRollouts)> {
        let mut pending = crate::home::session_roots(home)?;
        let mut dirs = HashMap::new();
        let mut changed = HashSet::new();
        let mut rollouts = Rollouts::new();
        while let Some(dir) = pending.pop() {
            let revision = Revision::read(&dir, true)?;
            let settled = revision
                .modified
                .elapsed()
                .is_ok_and(|age| age > Duration::from_secs(2));
            let entries = match self.dirs.remove(&dir) {
                Some((old, entries, true)) if old == revision => entries,
                _ => {
                    changed.insert(dir.clone());
                    Directory::read(&dir)?
                }
            };
            entries.collect_into(&mut pending, &mut rollouts);
            dirs.insert(dir, (revision, entries, settled));
        }
        self.dirs = dirs;
        let mut headers = HashMap::new();
        let mut incomplete = false;
        let mut gap = None;
        let mut children = ChildRollouts::from_headers(&rollouts, |path, thread| {
            let old = self.headers.remove(path);
            let entry = match old {
                Some(entry)
                    if matches!(entry.1, Header::Ready(_)) && !changed.contains(path.parent()?) =>
                {
                    entry
                }
                old => {
                    let Ok(revision) = Revision::read(path, false) else {
                        gap = Some(TokenSourceGap::SourceUnreadable);
                        return None;
                    };
                    match old {
                        Some(entry)
                            if entry.0 == revision
                                && !matches!(
                                    entry.1,
                                    Header::Gap(TokenSourceGap::SourceUnreadable)
                                ) =>
                        {
                            entry
                        }
                        _ => (
                            revision,
                            match read(path, thread) {
                                Ok(session) => Header::Ready(session),
                                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                                    Header::Incomplete
                                }
                                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                                    Header::Gap(TokenSourceGap::SourceCorrupt)
                                }
                                Err(_) => Header::Gap(TokenSourceGap::SourceUnreadable),
                            },
                        ),
                    }
                }
            };
            let session = match &entry.1 {
                Header::Ready(session) => session.clone(),
                Header::Incomplete => {
                    incomplete = true;
                    None
                }
                Header::Gap(reason) => {
                    gap.get_or_insert(*reason);
                    None
                }
            };
            headers.insert(path.to_owned(), entry);
            session
        });
        children.incomplete_header = incomplete;
        children.gap = children.gap.or(gap);
        self.headers = headers;
        Ok((rollouts, children))
    }
}
