use crate::{config::Config, inspect::indexed_launch, store::Store, usage::native_snapshot};
use protocol::{
    NativeTokenRecord, RUNNER_SYNC_BATCH, TokenBackfillContent, TokenBackfillPage,
    TokenBackfillWork,
    TokenSourceGap::{self, *},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io,
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::Duration,
};

pub struct Worker {
    work: SyncSender<TokenBackfillWork>,
    results: Receiver<TokenBackfillPage>,
    inflight: Option<TokenBackfillWork>,
    pub page: Option<TokenBackfillPage>,
}

impl Worker {
    pub fn start(store: Store, config: Arc<Config>, root: PathBuf) -> Self {
        let (work, input) = mpsc::sync_channel::<TokenBackfillWork>(1);
        let (output, results) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut scanner = Scanner {
                store,
                history: crate::host_data_root(&root, &config.host_id).join("history"),
                runner: config.runner_id.clone(),
                job: String::new(),
                homes: HashMap::new(),
                children: HashMap::new(),
                catalogs: HashMap::new(),
                cached: None,
            };
            for work in input {
                let content = scanner.read(&work);
                if output
                    .send(TokenBackfillPage {
                        item: work.item,
                        offset: work.offset,
                        content,
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            work,
            results,
            inflight: None,
            page: None,
        }
    }

    pub fn accept(&mut self, work: Option<TokenBackfillWork>) {
        // A successful reply's offset is the durable acknowledgement.
        if let (Some(page), Some(next)) = (&self.page, &work)
            && page.item == next.item
            && page.offset == next.offset
        {
            return;
        }
        self.page = None;
        if self.inflight.is_none()
            && let Some(work) = work
            && self.work.try_send(work.clone()).is_ok()
        {
            self.inflight = Some(work);
        }
    }

    pub fn wait(&mut self, interval: Duration) {
        if self.inflight.is_some()
            && let Ok(page) = self.results.recv_timeout(interval)
        {
            self.inflight = None;
            self.page = Some(page);
        } else if self.inflight.is_none() {
            thread::sleep(interval);
        }
    }
}

use crate::usage::{
    ChildRollouts, RolloutCatalog, Rollouts, native_snapshot_legacy, native_terminal_prefix,
    rollout_index,
};
struct Snapshot {
    item: i64,
    digest: String,
    occurrence_digest: String,
    records: Vec<NativeTokenRecord>,
    active: bool,
    child_gap: Option<TokenSourceGap>,
    child_checked: bool,
}
struct NativeScan {
    records: Vec<NativeTokenRecord>,
    active: bool,
    child_gap: Option<TokenSourceGap>,
    incomplete_tail: bool,
}

impl NativeScan {
    fn awaits_model(&self, expected: &HashSet<String>) -> bool {
        if expected.is_empty() {
            return false;
        }
        let observed =
            self.records
                .iter()
                .filter(|record| {
                    record.model.as_ref().is_some_and(|model| {
                        !matches!(model.basis(), protocol::TokenModel::Unresolved)
                    })
                })
                .map(NativeTokenRecord::cursor)
                .collect();
        !expected.is_subset(&observed)
    }
}

struct Scanner {
    store: Store,
    history: PathBuf,
    runner: String,
    job: String,
    homes: HashMap<PathBuf, Result<Rollouts, TokenSourceGap>>,
    children: HashMap<PathBuf, ChildRollouts>,
    catalogs: HashMap<PathBuf, RolloutCatalog>,
    cached: Option<Snapshot>,
}

impl Scanner {
    fn read(&mut self, work: &TokenBackfillWork) -> TokenBackfillContent {
        if self.job != work.job_id {
            self.job.clone_from(&work.job_id);
            self.homes.clear();
            self.children.clear();
            self.cached = None;
        }
        if !self.cached.as_ref().is_some_and(|scan| {
            scan.item == work.item && scan.child_checked == work.include_children
        }) {
            self.cached = None;
            match self.settled_snapshot(work) {
                Ok(NativeScan {
                    mut records,
                    active,
                    child_gap,
                    incomplete_tail,
                }) => {
                    // The existing digest binds keys, order and usage. The
                    // second binds the corresponding times, including None.
                    let times: Vec<_> = records.iter_mut().map(|r| r.occurrence.take()).collect();
                    let occurrence_bytes =
                        serde_json::to_vec(&times).expect("serializable occurrence evidence");
                    let bytes = if work.include_children {
                        serde_json::to_vec(&(&records, active, child_gap))
                    } else {
                        serde_json::to_vec(&(&records, active))
                    }
                    .expect("serializable Token evidence");
                    for (record, time) in records.iter_mut().zip(times) {
                        record.occurrence = time;
                    }
                    self.cached = Some(Snapshot {
                        item: work.item,
                        digest: format!("{:x}", Sha256::digest(bytes)),
                        occurrence_digest: format!("{:x}", Sha256::digest(occurrence_bytes)),
                        records,
                        active: active || incomplete_tail,
                        child_gap,
                        child_checked: work.include_children,
                    });
                }
                Err(reason) => return TokenBackfillContent::Gap { reason },
            }
        }
        let scan = self.cached.as_ref().unwrap();
        let Ok(offset) = usize::try_from(work.offset) else {
            return TokenBackfillContent::Gap {
                reason: SourceChanged,
            };
        };
        let Some(rest) = scan.records.get(offset..).filter(|rest| !rest.is_empty()) else {
            return TokenBackfillContent::Gap {
                reason: SourceChanged,
            };
        };
        let mut records = rest[..rest.len().min(RUNNER_SYNC_BATCH)].to_vec();
        if !work.freeze_occurrence {
            for record in &mut records {
                record.occurrence = None;
            }
        }
        TokenBackfillContent::Records {
            snapshot: scan.digest.clone(),
            occurrence_snapshot: work
                .freeze_occurrence
                .then(|| scan.occurrence_digest.clone()),
            records,
            done: rest.len() <= RUNNER_SYNC_BATCH,
            prefix: scan.active,
            child_gap: scan.child_gap,
            child_checked: scan.child_checked,
        }
    }

    fn settled_snapshot(&mut self, work: &TokenBackfillWork) -> Result<NativeScan, TokenSourceGap> {
        let terminal =
            work.include_children && work.job_id == protocol::terminal_backfill_id(&work.run_id);
        let mut result = self.snapshot(work, terminal);
        if terminal && work.offset == 0 {
            let expected = if self.runner == work.runner_id {
                self.store
                    .unclassified_request_cursors(&work.run_id)
                    .map_err(|_| SourceUnreadable)?
            } else {
                Default::default()
            };
            for millis in [50, 200] {
                if !match &result {
                    Ok(scan) => {
                        scan.incomplete_tail
                            || scan.awaits_model(&expected)
                            || matches!(
                                scan.child_gap,
                                Some(
                                    SourceChanged
                                        | SourceMissing
                                        | SourceUnreadable
                                        | NoNativeRecords
                                )
                            )
                    }
                    Err(reason) => matches!(
                        reason,
                        SourceChanged | SourceMissing | SourceUnreadable | NoNativeRecords
                    ),
                } {
                    break;
                }
                thread::sleep(Duration::from_millis(millis));
                self.homes.clear();
                self.children.clear();
                result = self.snapshot(work, terminal);
            }
        }
        result
    }

    fn snapshot(
        &mut self,
        work: &TokenBackfillWork,
        terminal: bool,
    ) -> Result<NativeScan, TokenSourceGap> {
        let index = self.history.join(format!("{}.sqlite", work.runner_id));
        let indexed = match index.try_exists() {
            Ok(true) => indexed_launch(&index, &work.thread_id).map_err(|_| SourceUnreadable)?,
            Ok(false) => None,
            Err(_) => return Err(SourceUnreadable),
        };
        let (launch, active) = if work.runner_id == self.runner {
            let (thread, turn, launch) = self
                .store
                .native_turn(&work.run_id)
                .map_err(|_| SourceUnreadable)?
                .ok_or(BindingMissing)?;
            if thread != work.thread_id || turn != work.turn_id {
                return Err(BindingMissing);
            }
            let active = self
                .store
                .native_turn_active(&work.run_id)
                .map_err(|_| SourceUnreadable)?;
            (indexed.or(launch), active)
        } else {
            (indexed, false)
        };
        let path = launch
            .and_then(|app| app.codex_home)
            .filter(|path| path.is_absolute())
            .ok_or(BindingMissing)?;
        if terminal {
            let (rollouts, children) = self
                .catalogs
                .entry(path.clone())
                .or_default()
                .refresh(&path)?;
            self.homes.insert(path.clone(), Ok(rollouts));
            self.children.insert(path.clone(), children);
        }
        let mut incomplete_tail = false;
        let index = self
            .homes
            .entry(path.clone())
            .or_insert_with(|| rollout_index(&path));
        let index = index.as_ref().map_err(|error| *error)?;
        let root = match index.get(&work.thread_id) {
            Some(Some(path)) => File::open(path)
                .map_err(|error| match error.kind() {
                    io::ErrorKind::NotFound => SourceMissing,
                    _ => SourceUnreadable,
                })
                .and_then(|file| {
                    if terminal {
                        return native_terminal_prefix(
                            file,
                            &work.thread_id,
                            &work.turn_id,
                            &mut incomplete_tail,
                        );
                    }
                    let read = if work.include_children {
                        native_snapshot
                    } else {
                        native_snapshot_legacy
                    };
                    read(file, &work.thread_id, &work.turn_id, active)
                }),
            Some(None) => Err(SourceAmbiguous),
            None => Err(SourceMissing),
        };
        if !work.include_children {
            return root.map(|records| NativeScan {
                records,
                active,
                child_gap: None,
                incomplete_tail,
            });
        }
        let children = self
            .children
            .entry(path)
            .or_insert_with(|| ChildRollouts::from_rollouts(index));
        let (mut rows, child_gap) = if terminal {
            children.terminal_prefix(&work.thread_id, &work.turn_id, &mut incomplete_tail)
        } else {
            children.snapshot(&work.thread_id, &work.turn_id, active)
        };
        let gap = match root {
            Ok(root) => {
                rows.extend(root);
                child_gap
            }
            Err(reason) if rows.is_empty() => return Err(reason),
            Err(reason) => Some(reason),
        };
        rows.sort_by_cached_key(NativeTokenRecord::cursor);
        Ok(NativeScan {
            records: rows,
            active,
            child_gap: gap,
            incomplete_tail,
        })
    }
}
