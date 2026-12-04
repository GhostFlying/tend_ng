//! The CLI owns the WebSocket and local bus. Tend owns subscriptions, route
//! identity and bounded delivery to workers which may use SQLite or the API.
use super::{
    group_intake::Gateway,
    issue_groups,
    provider_process::{self, event_consumer},
};
use crate::Store;
use anyhow::Result;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{self, Read},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::Child,
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

pub(super) const MESSAGE: &str = "im.message.receive_v1";
pub(super) const MEMBER_ADDED: &str = "im.chat.member.user.added_v1";
pub(super) const MEMBER_DELETED: &str = "im.chat.member.user.deleted_v1";
pub(super) const MENU: &str = "application.bot.menu_v6";
pub(super) const CARD: &str = "card.action.trigger";

const PIPE_LIMIT: usize = 1024 * 1024;
const QUEUE_LIMIT: usize = 32;
const DM_BATCH: usize = 4;
const IDENTITY_TIMEOUT: Duration = Duration::from_secs(3);
static GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(crate) struct Hub(HashMap<App, Routes>);

#[derive(Clone, Eq, PartialEq, Hash)]
struct App {
    program: PathBuf,
    profile: Option<String>,
    id: String,
}

impl App {
    fn new(cli: &Path, profile: Option<&str>, app: &str) -> Self {
        Self {
            program: cli.into(),
            profile: profile.map(str::to_owned),
            id: app.into(),
        }
    }

    fn verify(&self) -> io::Result<()> {
        let mut cmd =
            provider_process::command(&self.program, IDENTITY_TIMEOUT, Duration::from_millis(100))?;
        cmd.args(["whoami", "--as", "bot"]);
        if let Some(profile) = &self.profile {
            cmd.args(["--profile", profile]);
        }
        let output = provider_process::start(cmd)?.output(None)?;
        let value: Value =
            serde_json::from_slice(&output).map_err(|_| io::ErrorKind::InvalidData)?;
        if [
            ("brand", "feishu"),
            ("identity", "bot"),
            ("appId", self.id.as_str()),
        ]
        .into_iter()
        .any(|(key, expected)| value[key].as_str().is_some_and(|actual| actual != expected))
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if value["brand"] != "feishu"
            || value["identity"] != "bot"
            || value["appId"] != self.id
            || value["available"] != true
        {
            return Err(io::ErrorKind::NotConnected.into());
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Generation {
    pub(crate) serial: u64,
    app: Arc<App>,
}

impl Generation {
    fn new(app: &Arc<App>) -> Self {
        Self {
            serial: GENERATION.fetch_add(1, Ordering::Relaxed),
            app: app.clone(),
        }
    }

    pub(crate) fn program(&self) -> &Path {
        &self.app.program
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        self.app.verify()
    }
}

pub(crate) struct LiveMessage {
    pub generation: Generation,
    pub event: Value,
}

#[derive(Clone, Default)]
struct Routes {
    main: Option<Arc<MainRoute>>,
    groups: Option<Arc<GroupQueues>>,
}

struct MainRoute {
    inbox: Arc<Inbox>,
    chat: String,
    owner: String,
}

#[derive(Default)]
pub(crate) struct Inbox {
    state: Mutex<InboxState>,
    wake: Condvar,
}

#[derive(Default)]
pub(crate) struct InboxState {
    pub messages: VecDeque<LiveMessage>,
    pub healthy: bool,
    pub revision: u64,
    pub gap: u64,
    pub generation: Option<u64>,
}

impl Inbox {
    pub(crate) fn take(&self) -> InboxState {
        let mut state = self.state.lock().unwrap();
        let count = DM_BATCH.min(state.messages.len());
        InboxState {
            messages: state.messages.drain(..count).collect(),
            healthy: state.healthy,
            revision: state.revision,
            gap: state.gap,
            generation: state.generation,
        }
    }

    pub(crate) fn wait(&self, previous: &InboxState, timeout: Duration) {
        let state = self.state.lock().unwrap();
        drop(self.wake.wait_timeout_while(state, timeout, |s| {
            s.messages.is_empty() && s.revision == previous.revision
        }));
    }

    fn signal(&self, connection: Option<(Option<u64>, bool)>) {
        let mut state = self.state.lock().unwrap();
        if let Some((generation, healthy)) = connection {
            if state.generation == generation && state.healthy == healthy {
                return;
            }
            state.generation = generation;
            state.healthy = healthy;
        } else {
            state.gap = state.gap.wrapping_add(1);
        }
        state.revision = state.revision.wrapping_add(1);
        self.wake.notify_one();
    }

    fn push(&self, message: LiveMessage) {
        let mut state = self.state.lock().unwrap();
        if state.messages.len() < QUEUE_LIMIT {
            state.messages.push_back(message);
        } else {
            // History is the recovery source for DM messages.
            state.gap = state.gap.wrapping_add(1);
            state.revision = state.revision.wrapping_add(1);
        }
        self.wake.notify_one();
    }
}

struct Delivery {
    key: &'static str,
    live: LiveMessage,
}

impl Delivery {
    fn room(&self) -> Option<&str> {
        (self.key == MESSAGE && self.live.event["chat_type"] == "group")
            .then(|| self.live.event["chat_id"].as_str())
            .flatten()
    }
}

struct GroupQueues {
    owner: String,
    actions: SyncSender<Delivery>,
    members: SyncSender<Delivery>,
    shortcuts: SyncSender<Delivery>,
    rooms: [SyncSender<Delivery>; 2],
    overflow: Mutex<Option<Instant>>,
}

impl GroupQueues {
    fn new(db: &Path, gateway: Gateway, owner: String) -> Result<Self> {
        let lane = |name: &str| -> Result<_> {
            let gateway = gateway.clone();
            let store = Store::open(db)?;
            let (tx, rx) = mpsc::sync_channel(QUEUE_LIMIT);
            thread::Builder::new()
                .name(format!("feishu-events-{name}"))
                .spawn(move || group_worker(gateway, store, rx))?;
            Ok(tx)
        };
        Ok(Self {
            owner,
            actions: lane("actions")?,
            members: lane("members")?,
            shortcuts: lane("shortcuts")?,
            rooms: [lane("rooms-a")?, lane("rooms-b")?],
            overflow: Mutex::new(None),
        })
    }

    fn push(&self, key: &'static str, live: LiveMessage) {
        let event = &live.event;
        let (tx, one_shot) = match key {
            MENU | CARD => (&self.actions, true),
            MEMBER_ADDED | MEMBER_DELETED => (&self.members, false),
            MESSAGE if event["chat_type"] == "p2p" && event["sender_id"] == self.owner => {
                (&self.shortcuts, true)
            }
            MESSAGE if event["chat_type"] == "group" => {
                let room = event["chat_id"].as_str().unwrap_or_default();
                let lane =
                    room.bytes().fold(0_u8, |index, byte| index ^ byte) as usize % self.rooms.len();
                let may_admit = event["sender_id"] == self.owner
                    && event["mentions"].as_array().is_some_and(|m| !m.is_empty());
                (&self.rooms[lane], may_admit)
            }
            _ => return,
        };
        if tx.try_send(Delivery { key, live }).is_err() {
            issue_groups::wake_event_history();
            if one_shot {
                let mut previous = self.overflow.lock().unwrap();
                if previous.is_none_or(|t| t.elapsed() >= Duration::from_secs(15)) {
                    eprintln!("Feishu long connection: one-shot input capacity exceeded");
                    *previous = Some(Instant::now());
                }
            }
        }
    }
}

fn group_worker(mut gateway: Gateway, mut store: Store, rx: Receiver<Delivery>) {
    const DELAYS: [u64; 3] = [1, 2, 4];
    let mut pending = VecDeque::<(Instant, usize, Delivery)>::new();
    let mut open = true;
    loop {
        // Only a room's head may become runnable. Backoff does not let
        // its follow-ups pass it, or delay independent rooms in this shard.
        let (index, wait) = {
            let mut rooms = HashSet::new();
            let now = Instant::now();
            let mut selected = None;
            let mut wait = None::<Duration>;
            for (index, (at, _, event)) in pending.iter().enumerate() {
                if event.room().is_some_and(|room| !rooms.insert(room)) {
                    continue;
                }
                let delay = at.saturating_duration_since(now);
                if delay.is_zero() {
                    selected = Some(index);
                    break;
                }
                wait = Some(wait.map_or(delay, |prior| prior.min(delay)));
            }
            (selected, wait)
        };
        let (index, attempt, delivery) = if let Some(index) = index {
            let (_, attempt, delivery) = pending.remove(index).unwrap();
            (index, attempt, delivery)
        } else {
            if !open || pending.len() >= QUEUE_LIMIT {
                let Some(wait) = wait else { break };
                thread::sleep(wait);
                continue;
            }
            let received = if let Some(wait) = wait {
                rx.recv_timeout(wait)
            } else {
                rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            };
            let delivery = match received {
                Ok(delivery) => delivery,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    open = false;
                    continue;
                }
            };
            if delivery.room().is_some_and(|room| {
                pending
                    .iter()
                    .any(|(_, _, prior)| prior.room() == Some(room))
            }) {
                pending.push_back((Instant::now(), 0, delivery));
                continue;
            }
            (pending.len(), 0, delivery)
        };
        if gateway
            .long_event(&mut store, delivery.key, &delivery.live)
            .is_err()
        {
            if let Some(seconds) = DELAYS.get(attempt) {
                pending.insert(
                    index,
                    (
                        Instant::now() + Duration::from_secs(*seconds),
                        attempt + 1,
                        delivery,
                    ),
                );
            } else {
                if matches!(delivery.key, MESSAGE | MEMBER_ADDED | MEMBER_DELETED) {
                    issue_groups::wake_event_history();
                }
                eprintln!(
                    "Feishu long connection: could not apply {} after retry",
                    delivery.key
                );
            }
        }
    }
}

impl Hub {
    pub(crate) fn main(
        &mut self,
        cli: &Path,
        profile: Option<&str>,
        app: &str,
        chat: &str,
        owner: &str,
        inbox: Arc<Inbox>,
    ) {
        self.0.entry(App::new(cli, profile, app)).or_default().main = Some(Arc::new(MainRoute {
            inbox,
            chat: chat.into(),
            owner: owner.into(),
        }));
    }

    pub(super) fn groups(
        &mut self,
        reader: &super::Reader,
        app: &str,
        gateway: Gateway,
        db: &Path,
    ) -> Result<()> {
        self.0
            .entry(App::new(&reader.cli, reader.profile.as_deref(), app))
            .or_default()
            .groups = Some(Arc::new(GroupQueues::new(
            db,
            gateway,
            reader.owner_open_id.clone(),
        )?));
        Ok(())
    }

    pub(crate) fn start(self) -> Result<Consumers> {
        let consumers = Consumers::default();
        if self.0.is_empty() {
            return Ok(consumers);
        }
        let stop = consumers.0.clone();
        thread::Builder::new()
            .name("feishu-event-resolver".into())
            .spawn(move || resolve(self.0, stop))?;
        Ok(consumers)
    }
}

#[derive(Default)]
pub(crate) struct Consumers(Arc<AtomicBool>);

impl Drop for Consumers {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn resolve(mut pending: HashMap<App, Routes>, stop: Arc<AtomicBool>) {
    let mut active = HashMap::<App, (Arc<RwLock<Routes>>, HashSet<&str>)>::new();
    while !stop.load(Ordering::Relaxed) {
        let mut resolved = Vec::new();
        for config in pending.keys() {
            if let Ok(program) = provider_process::cli_program(&config.program) {
                resolved.push((
                    config.clone(),
                    App {
                        program,
                        ..config.clone()
                    },
                ));
            }
        }
        // Fold every newly available route before launching any consumer. A
        // previously resolved app can also acquire a route without respawning.
        for (configured, app) in resolved {
            let addition = pending.remove(&configured).unwrap();
            let mut routes = active.entry(app).or_default().0.write().unwrap();
            if addition.main.is_some() {
                routes.main = addition.main;
            }
            if addition.groups.is_some() {
                routes.groups = addition.groups;
            }
        }
        for (app, (routes, launched)) in &mut active {
            let groups = routes.read().unwrap().groups.is_some();
            let keys = if groups {
                &[MESSAGE, MEMBER_ADDED, MEMBER_DELETED, MENU, CARD][..]
            } else {
                &[MESSAGE][..]
            };
            for &key in keys {
                if !launched.contains(key) {
                    let (app, routes, stop) = (Arc::new(app.clone()), routes.clone(), stop.clone());
                    if thread::Builder::new()
                        .name(format!("feishu-event-{key}"))
                        .spawn(move || consume(&app, &routes, key, &stop))
                        .is_ok()
                    {
                        launched.insert(key);
                    }
                }
            }
        }
        if pending.is_empty()
            && active.values().all(|(routes, keys)| {
                keys.len()
                    == if routes.read().unwrap().groups.is_some() {
                        5
                    } else {
                        1
                    }
            })
        {
            return;
        }
        thread::sleep(Duration::from_secs(1));
    }
}

impl Routes {
    fn signal(&self, key: &str, connection: Option<(Option<u64>, bool)>) {
        if let Some(main) = &self.main
            && (key == MESSAGE || connection.is_none())
        {
            main.inbox.signal(connection);
        }
        if self.groups.is_some() && (key == MESSAGE || connection.is_none()) {
            issue_groups::wake_event_history();
        }
    }

    fn event(&self, key: &'static str, live: LiveMessage) {
        let event = &live.event;
        if key == MESSAGE
            && let Some(main) = &self.main
            && event["chat_type"] == "p2p"
            && event["chat_id"] == main.chat
        {
            if event["sender_type"] == "user" && event["sender_id"] == main.owner {
                main.inbox.push(live);
            }
            return;
        }
        if let Some(groups) = &self.groups {
            groups.push(key, live);
        }
    }
}

fn consume(app: &Arc<App>, routes: &RwLock<Routes>, key: &'static str, stop: &AtomicBool) {
    let delays = [1, 2, 5, 15];
    let mut retry = 0;
    while !stop.load(Ordering::Relaxed) {
        let mut ready_since = None;
        let result = app
            .verify()
            .and_then(|()| event_consumer::start(&app.program, key, app.profile.as_deref()))
            .and_then(|mut child| {
                let result = stream(&mut child, app, routes, key, stop, &mut ready_since);
                routes.read().unwrap().signal(key, Some((None, false)));
                drop(child.stdin.take());
                let status = child.wait().ok();
                result.map(|()| status)
            });
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if ready_since.is_some_and(|since| since.elapsed() >= Duration::from_secs(60)) {
            retry = 0;
        }
        let delay = delays[retry];
        let failure = result.map_or_else(
            |e| e.kind().to_string(),
            |status| status.map_or_else(|| "stream ended".into(), |s| s.to_string()),
        );
        eprintln!("Feishu long connection {key}: {failure}, retrying in {delay}s");
        retry = (retry + 1).min(delays.len() - 1);
        let deadline = Instant::now() + Duration::from_secs(delay);
        while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Source {
    Unknown,
    Offline,
    Online,
}

enum Diagnostic {
    LocalReady,
    Source(Source),
    Gap,
    Other,
}

fn diagnostic(line: &[u8], ready: &[u8]) -> Diagnostic {
    if line == ready {
        return Diagnostic::LocalReady;
    }
    if let Some(state) = line.strip_prefix(b"[source] feishu-websocket: ") {
        let state = state
            .split(|b| *b == b' ' || *b == b'(')
            .next()
            .unwrap_or_default();
        return match state {
            b"connected" => Diagnostic::Source(Source::Online),
            b"disconnected" | b"connecting" | b"reconnecting" => {
                Diagnostic::Source(Source::Offline)
            }
            _ => Diagnostic::Other,
        };
    }
    if line.starts_with(b"WARN: event seq gap ")
        || line.starts_with(b"WARN: consume backpressure, dropped ")
        || line.starts_with(b"WARN: dropping oversized frame ")
        || (line.starts_with(b"WARN: event ")
            && line
                .windows(b" dropped: ".len())
                .any(|s| s == b" dropped: "))
    {
        Diagnostic::Gap
    } else {
        Diagnostic::Other
    }
}

struct StreamState {
    app: Arc<App>,
    local: bool,
    closing: bool,
    source: Source,
    generation: Option<Generation>,
    verification: Option<(u64, Receiver<io::Result<()>>)>,
    verification_epoch: u64,
    retry_at: Instant,
    retries: usize,
    queued: VecDeque<Value>,
    gap_at: Option<Instant>,
}

impl StreamState {
    fn signal(&self, routes: &Routes, key: &str) {
        if self.closing {
            routes.signal(key, Some((None, false)));
            return;
        }
        routes.signal(
            key,
            Some((
                self.generation.as_ref().map(|g| g.serial),
                self.local && self.source == Source::Online && self.generation.is_some(),
            )),
        );
    }

    fn gap(&mut self, routes: &Routes, key: &str) -> bool {
        if self
            .gap_at
            .is_none_or(|then| then.elapsed() >= Duration::from_secs(1))
        {
            self.gap_at = Some(Instant::now());
            routes.signal(key, None);
            return true;
        }
        false
    }

    fn status(&mut self, diagnostic: Diagnostic, routes: &Routes, key: &str) {
        match diagnostic {
            Diagnostic::LocalReady => {
                self.local = true;
                self.signal(routes, key);
            }
            Diagnostic::Source(source) if self.source != source => {
                self.source = source;
                if source == Source::Offline {
                    self.generation = None;
                    self.verification_epoch = self.verification_epoch.wrapping_add(1);
                    self.retries = 0;
                    self.retry_at = Instant::now();
                }
                self.signal(routes, key);
            }
            Diagnostic::Gap => {
                self.gap(routes, key);
            }
            _ => (),
        }
    }

    fn begin_verification(&mut self) -> io::Result<()> {
        if self.verification.is_none()
            && self.generation.is_none()
            && self.local
            && (self.source != Source::Offline || self.closing)
            && (!self.closing || !self.queued.is_empty())
            && Instant::now() >= self.retry_at
        {
            let app = self.app.clone();
            let (tx, rx) = mpsc::sync_channel(1);
            thread::Builder::new()
                .name("feishu-confirm-source".into())
                .spawn(move || {
                    let _ = tx.send(app.verify());
                })?;
            self.verification = Some((self.verification_epoch, rx));
        }
        Ok(())
    }

    fn flush(&mut self, routes: &Routes, key: &'static str) -> io::Result<()> {
        if let Some((epoch, rx)) = &self.verification {
            match rx.try_recv() {
                Ok(result) => {
                    let current = *epoch == self.verification_epoch;
                    self.verification = None;
                    if current {
                        match result {
                            Ok(()) => {
                                self.retries = 0;
                                self.generation = Some(Generation::new(&self.app));
                                self.signal(routes, key);
                            }
                            Err(error) => {
                                let delays = [1, 2, 4];
                                if error.kind() == io::ErrorKind::PermissionDenied
                                    || self.retries >= delays.len()
                                {
                                    if !self.queued.is_empty() {
                                        eprintln!(
                                            "Feishu long connection {key}: buffered input not verified"
                                        );
                                        self.gap(routes, key);
                                    }
                                    return Err(error);
                                }
                                self.retry_at =
                                    Instant::now() + Duration::from_secs(delays[self.retries]);
                                self.retries += 1;
                            }
                        }
                    }
                }
                Err(TryRecvError::Empty) => (),
                Err(TryRecvError::Disconnected) => return Err(io::ErrorKind::NotConnected.into()),
            }
        }
        self.begin_verification()?;
        if let Some(generation) = &self.generation {
            while let Some(event) = self.queued.pop_front() {
                routes.event(
                    key,
                    LiveMessage {
                        generation: generation.clone(),
                        event,
                    },
                );
            }
        }
        Ok(())
    }

    fn line(&mut self, bytes: Option<&[u8]>, routes: &Routes, key: &'static str) {
        if let Some(event) = bytes
            .and_then(|s| serde_json::from_slice::<Value>(s).ok())
            .filter(Value::is_object)
        {
            if let Some(generation) = &self.generation {
                routes.event(
                    key,
                    LiveMessage {
                        generation: generation.clone(),
                        event,
                    },
                );
            } else if self.queued.len() < QUEUE_LIMIT {
                self.queued.push_back(event);
            } else if self.gap(routes, key) {
                // Card/menu operations and new external rooms have no history.
                eprintln!("Feishu long connection {key}: source verification backlog full");
            }
        } else {
            self.gap(routes, key);
        }
    }
}

fn stream(
    child: &mut Child,
    app: &Arc<App>,
    route_map: &RwLock<Routes>,
    key: &'static str,
    stop: &AtomicBool,
    ready_since: &mut Option<Instant>,
) -> io::Result<()> {
    let (mut stdout, mut stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let mut fds = [stderr.as_raw_fd(), stdout.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let mut readers: [&mut dyn Read; 2] = [&mut stderr, &mut stdout];
    let mut lines = [Lines::new(4096), Lines::new(PIPE_LIMIT)];
    let ready = format!("[event] ready event_key={key}");
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut buf = [0; 8192];
    let mut state = StreamState {
        app: app.clone(),
        local: false,
        closing: false,
        source: Source::Unknown,
        generation: None,
        verification: None,
        verification_epoch: 0,
        retry_at: Instant::now(),
        retries: 0,
        queued: VecDeque::new(),
        gap_at: None,
    };
    let mut drain_until = None::<Instant>;
    while !stop.load(Ordering::Relaxed) {
        // An exited watchdog or stdout EOF starts a bounded drain of both
        // pipes. Keep the original source state for its trailing output.
        if drain_until.is_none() && (fds[1].fd < 0 || event_consumer::leader_exited(child)?) {
            state.closing = true;
            state.signal(&route_map.read().unwrap(), key);
            drop(child.stdin.take());
            drain_until = Some(Instant::now() + Duration::from_millis(500));
        }
        if drain_until
            .is_some_and(|until| Instant::now() >= until || fds.iter().all(|fd| fd.fd < 0))
        {
            if fds.iter().any(|fd| fd.fd >= 0) {
                state.gap(&route_map.read().unwrap(), key);
            }
            break;
        }
        let timeout = drain_until.map_or(75, |until| {
            until
                .saturating_duration_since(Instant::now())
                .as_millis()
                .clamp(1, 75) as i32
        });
        // SAFETY: the pollfd array describes both owned, open pipes.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        let routes = route_map.read().unwrap().clone();
        for (i, (fd, reader)) in fds.iter_mut().zip(&mut readers).enumerate() {
            // Account for source transitions before using a completed
            // identity check, and free verified queue capacity before stdout.
            if i == 1 {
                state.flush(&routes, key)?;
            }
            if fd.revents == 0 {
                continue;
            }
            let n = match reader.read(&mut buf) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            if n == 0 {
                fd.fd = -1;
                // The CLI uses NDJSON with a newline. Flag a partial frame
                // for reconciliation rather than routing a truncated value.
                if i == 1 && (!lines[i].bytes.is_empty() || lines[i].discard) {
                    state.gap(&routes, key);
                }
                continue;
            }
            lines[i].push(&buf[..n], |line| {
                if i == 0 {
                    if let Some(line) = line {
                        state.status(diagnostic(line, ready.as_bytes()), &routes, key);
                    }
                } else {
                    state.line(line, &routes, key);
                }
            });
        }
        state.flush(&routes, key)?;
        if state.local && ready_since.is_none() {
            *ready_since = Some(Instant::now());
        }
        if !state.closing && !state.local && Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
    }

    // Four bounded identity checks with 1s/2s/4s backoff may outlive the
    // CLI. Settle its queue before opening another consumer, even on clean
    // EOF. A DB retry still runs in the route worker under this generation.
    let settle_until = Instant::now() + IDENTITY_TIMEOUT * 4 + Duration::from_secs(8);
    state.closing = true;
    while state.local
        && !state.queued.is_empty()
        && !stop.load(Ordering::Relaxed)
        && Instant::now() < settle_until
    {
        let routes = route_map.read().unwrap().clone();
        state.flush(&routes, key)?;
        if !state.queued.is_empty() {
            thread::sleep(Duration::from_millis(25));
        }
    }
    if !state.queued.is_empty() {
        eprintln!("Feishu long connection {key}: consumer exited with unverified input");
        state.gap(&route_map.read().unwrap(), key);
    }
    Ok(())
}

struct Lines {
    bytes: Vec<u8>,
    limit: usize,
    discard: bool,
}

impl Lines {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            discard: false,
        }
    }

    fn push(&mut self, bytes: &[u8], mut line: impl FnMut(Option<&[u8]>)) {
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            let end = part.ends_with(b"\n");
            let payload = if end { &part[..part.len() - 1] } else { part };
            if !self.discard {
                if self.bytes.len() + payload.len() > self.limit {
                    self.discard = true;
                    line(None);
                } else {
                    self.bytes.extend_from_slice(payload);
                }
            }
            if end {
                if !self.discard {
                    line(Some(&self.bytes));
                }
                self.bytes.clear();
                self.discard = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
    };

    #[test]
    fn source_and_gap_signals_never_retain_stderr_details() {
        let marker = b"[event] ready event_key=im.message.receive_v1";
        assert!(matches!(diagnostic(marker, marker), Diagnostic::LocalReady));
        for (line, source) in [
            (
                &b"[source] feishu-websocket: disconnected (opaque)"[..],
                Source::Offline,
            ),
            (
                &b"[source] feishu-websocket: reconnecting (attempt 1)"[..],
                Source::Offline,
            ),
            (
                &b"[source] feishu-websocket: connected (opaque)"[..],
                Source::Online,
            ),
        ] {
            assert!(matches!(diagnostic(line, marker), Diagnostic::Source(s) if s == source));
        }
        assert!(matches!(
            diagnostic(
                b"WARN: event seq gap 1->3, missed 1 events (dropped by bus backpressure)",
                marker
            ),
            Diagnostic::Gap
        ));
        let mut frames = Lines::new(4);
        let mut result = Vec::new();
        frames.push(b"gargantuan-line", |line| {
            result.push(line.map(<[u8]>::to_vec))
        });
        frames.push(b"\n{}\n", |line| result.push(line.map(<[u8]>::to_vec)));
        assert_eq!(result, vec![None, Some(b"{}".to_vec())]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn early_leader_exit_is_detected_with_a_busy_inherited_pipe_and_group_is_reaped() {
        let mut child = Command::new("sh")
            .args(["-c", "(trap '' TERM PIPE; while printf 'busy\\n' 2>/dev/null; do :; done; exec sleep 30) & sleep .1; exit 0"])
            .process_group(0)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn().unwrap();
        let app = Arc::new(App::new(Path::new("/bin/false"), None, "cli_fixture"));
        let group = child.id() as libc::pid_t;
        let start = Instant::now();
        let streamed = stream(
            &mut child,
            &app,
            &RwLock::default(),
            MESSAGE,
            &AtomicBool::new(false),
            &mut None,
        );
        let descendant = event_consumer::group_alive(group);
        event_consumer::reap_group(&mut child);
        let deadline = Instant::now() + Duration::from_secs(1);
        while event_consumer::group_alive(group) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(streamed.is_ok());
        assert!(descendant);
        assert!(!event_consumer::group_alive(group));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
