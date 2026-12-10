use crate::feishu::event_hub;
use crate::store::feishu_realtime::EntryLookup;
use crate::store::telegram_topics::{NewSession, Reaction, RoomInput};
use anyhow::Result;
use std::{
    path::PathBuf,
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

mod feishu;
pub(crate) mod markdown;
mod telegram;
pub(crate) mod telegram_mirror;
pub(crate) use telegram::{ALBUM_LIMIT, photo_compatible};

static OUTBOUND: Wake = Wake::new();
static REACTIONS: Wake = Wake::new();
static ROOM_INTAKE: Wake = Wake::new();

struct Wake(Mutex<u64>, Condvar);

impl Wake {
    const fn new() -> Self {
        Self(Mutex::new(0), Condvar::new())
    }
    fn signal(&self) {
        let mut generation = self.0.lock().unwrap();
        *generation = generation.wrapping_add(1);
        self.1.notify_all();
    }
    fn wait(&self, observed: &mut u64, timeout: Duration) {
        let generation = self.0.lock().unwrap();
        let (generation, _) = self
            .1
            .wait_timeout_while(generation, timeout, |n| *n == *observed)
            .unwrap();
        *observed = *generation;
    }
}

pub(crate) fn wake() {
    wake_outbound();
    wake_reactions();
}
pub(crate) fn wake_outbound() {
    OUTBOUND.signal();
}
pub(crate) fn wake_reactions() {
    REACTIONS.signal();
}
pub(crate) fn wake_room_intake() {
    ROOM_INTAKE.signal();
}

#[derive(Debug)]
pub(crate) struct IncomingFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum IncomingKind {
    Message {
        text: String,
        reply_to: Option<String>,
        files: Vec<IncomingFile>,
        individual_reaction: bool,
        feishu_forward: bool,
    },
    FeishuForward(feishu::ForwardRecord),
    NewTelegramIssue(NewSession),
    TelegramRoom(RoomInput),
    TelegramUpdate {
        raw: serde_json::Value,
        since_ms: i64,
        now_ms: i64,
    },
    NewIssueGroup {
        prompt: String,
    },
    Approve {
        provider_message_id: String,
        version: u32,
    },
    Unsupported {
        reason: String,
        quote_original: bool,
    },
    LocalNotice {
        text: String,
    },
    Ignore,
}

// cursor is durable after acceptance. Include Ignore entries for platform events that advance it.
#[derive(Debug)]
pub(crate) struct Incoming {
    pub event_id: String,
    pub message_id: String,
    pub cursor: String,
    pub kind: IncomingKind,
}

pub(crate) enum Part {
    Edit {
        target: String,
        text: String,
        approval_version: Option<u32>,
        telegram_entities: Vec<serde_json::Value>,
    },
    Text {
        text: String,
        approval_version: Option<u32>,
        telegram_entities: Vec<serde_json::Value>,
    },
    File {
        name: String,
        path: PathBuf,
    },
    Album(Vec<Photo>),
}

pub(crate) struct Photo {
    pub name: String,
    pub path: PathBuf,
}

// An album crosses the provider boundary once, with one receipt per staged original.
pub(crate) struct Outgoing {
    pub key: String,
    pub reply_to: Option<String>,
    pub silent: bool,
    pub part: Part,
}

pub(crate) trait Provider: Send {
    // Include bot identity + user/chat id, never the token.
    fn binding_id(&self) -> String;
    fn receive(
        &mut self,
        cursor: Option<&str>,
        received: &dyn Fn(&str) -> Result<bool>,
    ) -> Result<Vec<Incoming>>;
    fn receive_live(&mut self, _event: &event_hub::LiveMessage, _id: &str) -> Result<Incoming> {
        anyhow::bail!("this channel does not support Feishu live events")
    }
    fn invalidate_intake_identity(&mut self) {}
    fn resolve_incoming(
        &mut self,
        _event: &mut Incoming,
        _store: &crate::Store,
        _binding: &str,
    ) -> Result<()> {
        Ok(())
    }
    fn resolve_feishu_forward(
        &self,
        _record: &mut feishu::ForwardRecord,
        _attach: &mut dyn FnMut(&str, &IncomingFile) -> Result<bool>,
    ) -> Result<IncomingKind> {
        anyhow::bail!("this channel does not support Feishu forwards")
    }
    fn telegram_forum(&self) -> Option<i64> {
        None
    }
    fn telegram_topics(
        &mut self,
        _store: &mut crate::Store,
        _binding: &str,
        _db: &std::path::Path,
        _origin: Option<&str>,
    ) -> Result<Duration> {
        Ok(Duration::from_secs(5))
    }
    fn telegram_react(&mut self, _action: &Reaction) -> Result<()> {
        anyhow::bail!("not a Telegram provider")
    }
    fn telegram_room_intake(
        &mut self,
        _store: &mut crate::Store,
        _binding: &str,
        _db: &std::path::Path,
    ) -> Result<bool> {
        Ok(false)
    }
    fn telegram_entries(&mut self, _store: &crate::Store, _binding: &str) -> Result<()> {
        Ok(())
    }
    fn send(&mut self, out: &Outgoing) -> Result<Vec<String>>;
    fn send_group_entry(
        &mut self,
        _notice: &crate::store::feishu_realtime::EntryNotice,
    ) -> Result<String> {
        anyhow::bail!("this channel does not support Feishu group cards")
    }
    fn find_group_entry(
        &mut self,
        _notice: &crate::store::feishu_realtime::EntryNotice,
    ) -> Result<EntryLookup> {
        anyhow::bail!("this channel does not support Feishu group cards")
    }
    fn reaction_client(&self) -> Box<dyn Provider>;
    fn set_processing(
        &mut self,
        target: &str,
        add: bool,
        still_wants_add: &dyn Fn() -> Result<bool>,
    ) -> Result<()>;
    fn accepted(&mut self, _input: &Incoming, _feedback: &str) {}
    fn can_replay_send(&self) -> bool {
        true
    }
    fn replay_window_seconds(&self) -> Option<i64> {
        None
    }
}

#[derive(Debug)]
pub(crate) struct EditUnavailable;
impl std::fmt::Display for EditUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "platform no longer allows editing the message")
    }
}
impl std::error::Error for EditUnavailable {}

#[derive(Debug)]
pub(crate) struct DeliveryUncertain;
impl std::fmt::Display for DeliveryUncertain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("platform may have accepted this message; receipt unavailable")
    }
}
impl std::error::Error for DeliveryUncertain {}

#[derive(Debug)]
pub(crate) struct DeliveryUnsupported(pub String);
impl std::fmt::Display for DeliveryUnsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for DeliveryUnsupported {}

#[derive(Debug)]
pub(crate) struct AlbumRejected;
impl std::fmt::Display for AlbumRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Telegram explicitly rejected the photo album")
    }
}
impl std::error::Error for AlbumRejected {}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    telegram: Option<telegram::Config>,
    feishu: Option<feishu::Config>,
}

pub(crate) fn prepare(
    path: &std::path::Path,
    config: Option<&std::path::Path>,
    origin: Option<&str>,
    events: &mut event_hub::Hub,
) -> Result<impl FnOnce() -> Result<()> + use<>> {
    let mut providers = Vec::new();
    let mut feishu_inbox = None;
    if let Some(config) = config {
        let cfg: Config = serde_json::from_reader(std::fs::File::open(config)?)?;
        if let Some(config) = cfg.telegram {
            providers.push(("telegram", telegram::connect(config)?));
        }
        if let Some(config) = cfg.feishu {
            let (provider, inbox) = feishu::connect(config, events)?;
            providers.push(("feishu", provider));
            feishu_inbox = Some(inbox);
        }
    }
    let mut store = crate::Store::open(path)?;
    let scope: Vec<_> = providers
        .iter()
        .map(|(platform, provider)| (*platform, format!("{platform}:{}", provider.binding_id())))
        .collect();
    store.configure_main_channels(&scope)?;
    let forum = providers
        .iter()
        .zip(&scope)
        .find_map(|((_, p), (_, binding))| p.telegram_forum().map(|chat| (binding.as_str(), chat)));
    store.configure_telegram_forum(forum)?;
    let path = path.to_owned();
    let origin = origin.map(str::to_owned);
    Ok(move || {
        for ((platform, mut provider), (_, binding)) in providers.into_iter().zip(scope) {
            let path = path.clone();
            let origin = origin.clone();
            spawn_reactions(&path, platform, binding.clone(), provider.reaction_client())?;
            let mut inbox = crate::Store::open(&path)?;
            let mut reader = provider.reaction_client();
            let inbound_path = path.clone();
            let inbound_binding = binding.clone();
            let live = if platform == "feishu" {
                feishu_inbox.take()
            } else {
                None
            };
            std::thread::Builder::new()
                .name(format!("{platform}-inbound"))
                .spawn(move || {
                    if let Some(live) = live {
                        feishu_inbound(
                            &mut inbox,
                            &inbound_binding,
                            &inbound_path,
                            reader.as_mut(),
                            &live,
                        );
                    } else {
                        loop {
                            if let Err(error) = receive(
                                &mut inbox,
                                &inbound_binding,
                                &inbound_path,
                                reader.as_mut(),
                            ) {
                                eprintln!("main Chat {platform} inbound: {error}");
                                std::thread::sleep(Duration::from_secs(5));
                            }
                        }
                    }
                })?;
            if platform == "telegram" {
                for _ in 0..3 {
                    let mut media = provider.reaction_client();
                    let mut intake = crate::Store::open(&path)?;
                    let (media_db, media_binding) = (path.clone(), binding.clone());
                    std::thread::Builder::new()
                        .name("telegram-room-intake".into())
                        .spawn(move || {
                            let mut observed = 0;
                            loop {
                                match media.telegram_room_intake(
                                    &mut intake,
                                    &media_binding,
                                    &media_db,
                                ) {
                                    Ok(true) => continue,
                                    Ok(false) => (),
                                    Err(error) => eprintln!("Telegram room intake: {error}"),
                                }
                                ROOM_INTAKE.wait(&mut observed, Duration::from_secs(1));
                            }
                        })?;
                }
                let mut topics = provider.reaction_client();
                let mut store = crate::Store::open(&path)?;
                let (db, key, origin) = (path.clone(), binding.clone(), origin.clone());
                std::thread::Builder::new()
                    .name("telegram-issue-topics".into())
                    .spawn(move || {
                        let mut observed = 0;
                        loop {
                            let delay = topics
                                .telegram_topics(&mut store, &key, &db, origin.as_deref())
                                .unwrap_or_else(|error| {
                                    eprintln!("Telegram issue topics: {error}");
                                    Duration::from_secs(5)
                                });
                            OUTBOUND.wait(&mut observed, delay);
                        }
                    })?;
            }
            let mut store = crate::Store::open(&path)?;
            std::thread::Builder::new()
                .name(format!("{platform}-outbound"))
                .spawn(move || {
                    let mut observed = 0;
                    loop {
                        if let Err(error) = deliver(
                            &mut store,
                            &binding,
                            &path,
                            origin.as_deref(),
                            provider.as_mut(),
                        ) {
                            eprintln!("main Chat {platform} outbound: {error}");
                        }
                        if platform == "feishu"
                            && let Err(error) =
                                deliver_group_entries(&store, &binding, provider.as_mut())
                        {
                            eprintln!("main Chat Feishu group entry: {error}");
                        }
                        if platform == "telegram"
                            && let Err(error) = provider.telegram_entries(&store, &binding)
                        {
                            eprintln!("Telegram Issue entry: {error}");
                        }
                        OUTBOUND.wait(&mut observed, Duration::from_secs(2));
                    }
                })?;
        }
        Ok(())
    })
}

// A slow reaction must not occupy the binding's normal send/receive loop.
fn spawn_reactions(
    path: &std::path::Path,
    platform: &'static str,
    binding: String,
    mut provider: Box<dyn Provider>,
) -> Result<()> {
    let mut store = crate::Store::open(path)?;
    std::thread::Builder::new()
        .name("main-chat-reactions".to_owned())
        .spawn(move || {
            let mut observed = 0;
            loop {
                if platform == "telegram" {
                    match store.next_telegram_reaction(&binding) {
                        Ok(Some(action)) => {
                            let result =
                                store
                                    .begin_telegram_reaction(&binding, &action)
                                    .and_then(|send| {
                                        if send {
                                            provider.telegram_react(&action)
                                        } else {
                                            Ok(())
                                        }
                                    });
                            if let Err(error) = &result {
                                eprintln!("Telegram Issue reaction: {error}");
                            }
                            match store.finish_telegram_reaction(&binding, &action, result.is_ok())
                            {
                                Ok(()) => continue,
                                Err(error) => eprintln!("Telegram Issue reaction receipt: {error}"),
                            }
                        }
                        Ok(None) => (),
                        Err(error) => eprintln!("Telegram Issue reaction lookup: {error}"),
                    }
                }
                match store.next_processing_reaction(&binding) {
                    Ok(Some(action)) => {
                        let result = provider.set_processing(&action.target, action.add, &|| {
                            store.still_wants_processing(&binding, &action)
                        });
                        if let Err(error) = &result {
                            eprintln!("main Chat {platform} reaction: {error}");
                        }
                        match store.processing_reaction_result(&binding, &action, result.is_ok()) {
                            Ok(()) => continue,
                            Err(error) => {
                                eprintln!("main Chat {platform} reaction receipt: {error}")
                            }
                        }
                    }
                    Ok(None) => (),
                    Err(error) => eprintln!("main Chat {platform} reaction lookup: {error}"),
                }
                REACTIONS.wait(&mut observed, Duration::from_secs(1));
            }
        })?;
    Ok(())
}

fn feishu_inbound(
    store: &mut crate::Store,
    binding: &str,
    path: &std::path::Path,
    provider: &mut dyn Provider,
    inbox: &event_hub::Inbox,
) {
    let mut observed = 0;
    let mut generation = None;
    let mut scan_at = Instant::now();
    let mut recover_at = None::<Instant>;
    let mut recover_through = None::<Instant>;
    let mut gaps = 0;
    loop {
        let mut state = inbox.take();
        let reconnect = state.generation != generation;
        if reconnect {
            generation = state.generation;
            provider.invalidate_intake_identity();
        }
        let mut needs_visibility_scan = (reconnect && generation.is_some()) || state.gap != gaps;
        gaps = state.gap;
        for live in state.messages.drain(..) {
            let Some(id) = live.event["message_id"]
                .as_str()
                .filter(|id| crate::feishu::provider_id(id, "om_"))
            else {
                continue;
            };
            let result = (|| -> Result<()> {
                if !store.feishu_input_known(binding, id)? {
                    let event = provider.receive_live(&live, id)?;
                    if !matches!(event.kind, IncomingKind::Ignore) {
                        accept(store, binding, path, provider, event, true)?;
                    }
                }
                Ok(())
            })();
            if result.is_err() {
                eprintln!("main Chat Feishu live input failed; will reconcile history");
                // The list endpoint excludes the current and previous whole
                // seconds. A scan now alone cannot recover that original.
                needs_visibility_scan = true;
            }
        }
        if needs_visibility_scan {
            let due = Instant::now() + Duration::from_secs(3);
            recover_at = Some(recover_at.map_or(due, |earlier| earlier.min(due)));
            recover_through = Some(due);
        }
        let due = recover_at.is_some_and(|at| Instant::now() >= at);
        if state.revision != observed || Instant::now() >= scan_at || due {
            observed = state.revision;
            if due {
                recover_at = recover_through.filter(|at| *at > Instant::now());
            }
            let catching_up = receive(store, binding, path, provider).and_then(|()| {
                // Complete paged windows without an extra 30s per page.
                Ok(store
                    .channel_cursor(binding)?
                    .is_some_and(|cursor| cursor.starts_with('{')))
            });
            let delay = match catching_up {
                Ok(true) => Duration::ZERO,
                Ok(false) if state.healthy => Duration::from_secs(30),
                Ok(false) => Duration::from_secs(2),
                Err(error) => {
                    eprintln!("main Chat Feishu inbound: {error}");
                    Duration::from_secs(2)
                }
            };
            scan_at = Instant::now() + delay;
        }
        match store.resolve_feishu_references(binding) {
            Ok(true) => scan_at = scan_at.min(Instant::now() + Duration::from_secs(2)),
            Ok(false) => (),
            Err(_) => {
                eprintln!("main Chat Feishu: could not reconcile a pending quote");
                scan_at = scan_at.min(Instant::now() + Duration::from_secs(2));
            }
        }
        let wake_at = recover_at.map_or(scan_at, |due| due.min(scan_at));
        inbox.wait(&state, wake_at.saturating_duration_since(Instant::now()));
    }
}

fn receive(
    store: &mut crate::Store,
    binding: &str,
    path: &std::path::Path,
    provider: &mut dyn Provider,
) -> Result<()> {
    let cursor = store.channel_cursor(binding)?;
    let events = provider.receive(cursor.as_deref(), &|id| {
        if binding.starts_with("feishu:") {
            store.feishu_input_known(binding, id)
        } else {
            store.channel_event_seen(binding, id)
        }
    })?;
    for event in events {
        accept(store, binding, path, provider, event, false)?;
    }
    Ok(())
}

fn accept(
    store: &mut crate::Store,
    binding: &str,
    path: &std::path::Path,
    provider: &mut dyn Provider,
    mut event: Incoming,
    live: bool,
) -> Result<()> {
    let mut files = Vec::new();
    if let IncomingKind::FeishuForward(record) = &mut event.kind {
        // A history page can contain duplicate rows before any of its events
        // have been accepted. Do not consume a receipt for a pending quote.
        if store.feishu_input_known(binding, &event.event_id)? {
            return Ok(());
        }
        event.kind = provider.resolve_feishu_forward(record, &mut |position, file| {
            // Use the source slot, not its compacted index or file format. A
            // previous process may have staged bytes before saving the receipt.
            let id = operation_key(
                binding,
                &event.event_id,
                &format!("feishu-forward-{position}"),
            );
            match crate::chat_uploads::stage(path, &id, &file.name, &file.bytes) {
                Ok(staged) => {
                    files.push(staged.id);
                    Ok(true)
                }
                // The retried bytes need not match if the origin was edited.
                // Preserve immutable staged bytes and skip only this slot.
                Err(error) if error.is::<crate::chat_uploads::Conflict>() => Ok(false),
                Err(error) => Err(error),
            }
        })?;
    }
    provider.resolve_incoming(&mut event, store, binding)?;
    if let IncomingKind::Message { files, .. } = &event.kind
        && files
            .iter()
            .any(|file| !crate::chat_uploads::valid_name(&file.name))
    {
        event.kind = IncomingKind::Unsupported {
            reason: "附件名含有路径、控制字符或过长，请重命名并重发。".to_owned(),
            quote_original: false,
        };
    }
    let incoming = match &event.kind {
        IncomingKind::Message { files, .. } => files.as_slice(),
        _ => &[],
    };
    {
        for (i, file) in incoming.iter().enumerate() {
            let id = operation_key(binding, &event.event_id, &i.to_string());
            files.push(crate::chat_uploads::stage(path, &id, &file.name, &file.bytes)?.id);
        }
    }
    if binding.starts_with("feishu:") && store.defer_feishu_reference(binding, &event, &files)? {
        wake_outbound();
        return Ok(());
    }
    let feedback = if live {
        store.accept_live_channel_event(binding, &event, files)?
    } else {
        store.accept_channel_event(binding, &event, files)?
    };
    if matches!(event.kind, IncomingKind::TelegramRoom(_)) {
        wake_room_intake();
    }
    wake();
    provider.accepted(&event, &feedback);
    Ok(())
}

pub(crate) fn operation_key(binding: &str, event: &str, suffix: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for value in [binding, event, suffix] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    format!("channel-{:x}", hash.finalize())
}

fn deliver_group_entries(
    store: &crate::Store,
    binding: &str,
    provider: &mut dyn Provider,
) -> Result<()> {
    for _ in 0..16 {
        let Some(notice) = store.next_group_entry_notice(None, None, Some(binding))? else {
            break;
        };
        if let Err(error) = store.deliver_group_entry_notice(&notice, |reconcile| {
            if reconcile {
                provider.find_group_entry(&notice)
            } else {
                provider.send_group_entry(&notice).map(EntryLookup::Found)
            }
        }) {
            eprintln!("Feishu main Chat group entry: {error}");
        }
    }
    Ok(())
}

fn deliver(
    store: &mut crate::Store,
    binding: &str,
    db: &std::path::Path,
    origin: Option<&str>,
    provider: &mut dyn Provider,
) -> Result<()> {
    for _ in 0..25 {
        let Some((seq, out)) = store.next_channel_part(
            binding,
            db,
            origin,
            provider.can_replay_send(),
            provider.replay_window_seconds(),
        )?
        else {
            break;
        };
        match provider.send(&out) {
            Ok(ids) => {
                if !store.finish_channel_part(seq, &ids)? {
                    store.fail_channel_part(seq, true)?;
                    return Err(DeliveryUncertain.into());
                }
            }
            Err(error) => {
                if let Some(code) = telegram::definitive_send_rejection(&error)
                    && store.skip_rejected_channel_notice(seq, code)?
                {
                    continue;
                }
                if error.is::<AlbumRejected>() {
                    store.release_channel_album(seq)?;
                    continue;
                }
                if let Some(problem) = error.downcast_ref::<DeliveryUnsupported>() {
                    store.fallback_channel_file(seq, origin, &problem.0)?;
                    continue;
                }
                if matches!(out.part, Part::Edit { .. }) {
                    // Retrying the same replacement cannot duplicate a message.
                    // A definitive rejection (e.g. deleted target) is kept as a
                    // diagnostic without blocking subsequent public messages.
                    if error.is::<EditUnavailable>() {
                        store.skip_channel_edit(seq)?;
                        continue;
                    }
                    store.fail_channel_part(seq, false)?;
                    return Err(error);
                }
                // An ambiguous send with a provider deduplication key keeps its
                // original start time. Other failures require a known retry policy.
                let uncertain = error.is::<DeliveryUncertain>();
                if !uncertain || !provider.can_replay_send() {
                    store.fail_channel_part(seq, uncertain)?;
                }
                return Err(error);
            }
        }
    }
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ResolveDelivery {
    Retry,
    Received { provider_id: String },
    ReceivedAlbum { provider_ids: Vec<String> },
}
