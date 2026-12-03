use crate::store::feishu_realtime::EntryLookup;
use anyhow::Result;
use std::path::PathBuf;

mod feishu;
pub(crate) mod markdown;
mod telegram;
pub(crate) mod telegram_mirror;
pub(crate) use telegram::{ALBUM_LIMIT, photo_compatible};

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
    fn receive(&mut self, cursor: Option<&str>) -> Result<Vec<Incoming>>;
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
) -> Result<impl FnOnce() -> Result<()> + use<>> {
    let mut providers = Vec::new();
    if let Some(config) = config {
        let cfg: Config = serde_json::from_reader(std::fs::File::open(config)?)?;
        if let Some(config) = cfg.telegram {
            providers.push(("telegram", telegram::connect(config)?));
        }
        if let Some(config) = cfg.feishu {
            providers.push(("feishu", feishu::connect(config)?));
        }
    }
    let mut store = crate::Store::open(path)?;
    let scope: Vec<_> = providers
        .iter()
        .map(|(platform, provider)| (*platform, format!("{platform}:{}", provider.binding_id())))
        .collect();
    store.configure_main_channels(&scope)?;
    let path = path.to_owned();
    let origin = origin.map(str::to_owned);
    Ok(move || {
        for ((platform, mut provider), (_, binding)) in providers.into_iter().zip(scope) {
            let path = path.clone();
            let origin = origin.clone();
            spawn_reactions(&path, platform, binding.clone(), provider.reaction_client())?;
            let mut store = crate::Store::open(&path)?;
            std::thread::Builder::new()
                .name("main-chat-channel".to_owned())
                .spawn(move || {
                    loop {
                        let outbound = deliver(
                            &mut store,
                            &binding,
                            &path,
                            origin.as_deref(),
                            provider.as_mut(),
                        );
                        if let Err(error) = &outbound {
                            eprintln!("main Chat {platform} outbound: {error}");
                        }
                        let inbound = receive(&mut store, &binding, &path, provider.as_mut());
                        if platform == "feishu"
                            && let Err(error) =
                                deliver_group_entries(&store, &binding, provider.as_mut())
                        {
                            eprintln!("main Chat Feishu group entry: {error}");
                        }
                        if let Err(error) = &inbound {
                            eprintln!("main Chat {platform} inbound: {error}");
                        }
                        let delay = if outbound.is_err() || inbound.is_err() {
                            5
                        } else {
                            2
                        };
                        std::thread::sleep(std::time::Duration::from_secs(delay));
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
            loop {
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
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        })?;
    Ok(())
}

fn receive(
    store: &mut crate::Store,
    binding: &str,
    path: &std::path::Path,
    provider: &mut dyn Provider,
) -> Result<()> {
    let cursor = store.channel_cursor(binding)?;
    for mut event in provider.receive(cursor.as_deref())? {
        if let IncomingKind::Message { files, .. } = &event.kind
            && files
                .iter()
                .any(|file| !crate::chat_uploads::valid_name(&file.name))
        {
            event.kind = IncomingKind::Unsupported {
                reason: "附件名含有路径、控制字符或过长，请重命名并重发。".to_owned(),
            };
        }
        let mut files = Vec::new();
        if let IncomingKind::Message {
            files: incoming, ..
        } = &event.kind
        {
            for (i, file) in incoming.iter().enumerate() {
                let id = operation_key(binding, &event.event_id, &i.to_string());
                files.push(crate::chat_uploads::stage(path, &id, &file.name, &file.bytes)?.id);
            }
        }
        let feedback = store.accept_channel_event(binding, &event, files)?;
        provider.accepted(&event, &feedback);
    }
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
