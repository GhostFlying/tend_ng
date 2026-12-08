use super::issue_group_provider::{
    GroupBot, GroupEdit, GroupMessage, GroupPostReceipt, ReviewMembership,
};
use super::{Reader, now};
use crate::store::{
    Store,
    feishu_groups::{Binding, Incoming, Outgoing, OutgoingBody},
    feishu_realtime::{EntryLookup, GroupPostLocation, Progress},
};
use anyhow::{Context, Result, ensure};
use std::{
    cell::OnceCell,
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

mod discovery;
mod post;
mod report;
mod schedule;

use schedule::{Tier, TierSchedule};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(alias = "discussion")]
    intake: Option<super::group_intake::Config>,
    app_id: String,
    owner_open_id: String,
    #[serde(default = "super::default_cli")]
    cli: std::path::PathBuf,
    profile: Option<String>,
    cq_cli: Option<std::path::PathBuf>,
}

pub(super) fn load(
    path: &Path,
) -> Result<(
    Reader,
    String,
    std::path::PathBuf,
    super::group_intake::Gateway,
)> {
    let path = path
        .canonicalize()
        .context("resolve Feishu Issue group config")?;
    let config: Config = serde_json::from_reader(std::fs::File::open(&path)?)
        .context("parse Feishu Issue group config")?;
    ensure!(
        super::provider_id(&config.app_id, "cli_")
            && super::provider_id(&config.owner_open_id, "ou_"),
        "Feishu Issue group config requires the app and owner open IDs"
    );
    let resolve_cli = |cli: std::path::PathBuf| -> Result<std::path::PathBuf> {
        if cli.components().count() > 1 {
            Ok(path
                .parent()
                .context("invalid Feishu config path")?
                .join(cli)
                .canonicalize()?)
        } else {
            Ok(cli)
        }
    };
    let cli = if config.cli.is_absolute() || config.cli.components().count() > 1 {
        let qualified = path
            .parent()
            .context("invalid Feishu config path")?
            .join(config.cli);
        qualified.canonicalize().unwrap_or(qualified)
    } else {
        config.cli
    };
    let reader = Reader {
        deadline: None,
        owner_open_id: config.owner_open_id,
        cli,
        profile: config.profile,
        gate: Default::default(),
    };
    let gateway = super::group_intake::Gateway::new(
        config.intake.unwrap_or_default(),
        reader.clone(),
        &config.app_id,
    )?;
    Ok((
        reader,
        config.app_id,
        resolve_cli(config.cq_cli.unwrap_or_else(|| "dev-lynx".into()))?,
        gateway,
    ))
}

const RECONCILE: Duration = Duration::from_secs(30);
const HOT_RECONCILE: Duration = Duration::from_secs(5);
const COLD_RECONCILE: Duration = Duration::from_secs(180);
const COLD_BATCH_LIMIT: usize = 2;
static WAKE: Wake = Wake::new();
static HISTORY_WAKE: Wake = Wake::new();

struct MissingNavigation {
    chat: String,
    id: String,
}

struct Wake {
    generation: Mutex<u64>,
    changed: Condvar,
}

impl Wake {
    const fn new() -> Self {
        Self {
            generation: Mutex::new(0),
            changed: Condvar::new(),
        }
    }

    fn notify(&self) {
        let mut generation = self.generation.lock().unwrap();
        *generation = generation.wrapping_add(1);
        self.changed.notify_all();
    }

    fn wait(&self, observed: &mut u64, timeout: Duration) {
        let generation = self.generation.lock().unwrap();
        let (generation, _) = self
            .changed
            .wait_timeout_while(generation, timeout, |n| *n == *observed)
            .unwrap();
        *observed = *generation;
    }
}

pub(super) fn wake_event_history() {
    // Different event keys can report the same source transition. Coalesce
    // the event lane without delaying ordinary outbox and membership wakes.
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(200)) {
        *last = Some(Instant::now());
        wake_history();
    }
}

pub(crate) fn wake_history() {
    HISTORY_WAKE.notify();
}

// Issue milestones also drive Telegram's dedicated topic titles.
pub(crate) fn wake() {
    crate::main_channels::wake();
    WAKE.notify();
}

pub(super) fn spawn(
    db: &Path,
    reader: Option<Reader>,
    app: Option<String>,
    cq_cli: Option<std::path::PathBuf>,
    origin: Option<&str>,
    realtime_intake: bool,
) -> Result<()> {
    let mut store = Store::open(db)?;
    store.configure_issue_groups(reader.is_some() && origin.is_some())?;
    let (Some(reader), Some(origin)) = (reader, origin) else {
        return Ok(());
    };
    if let Some(cli) = cq_cli {
        discovery::spawn(db, cli)?;
    }
    let origin = origin.trim_end_matches('/').to_owned();
    let artifacts = db.with_extension("artifacts");
    let mut history_store = Store::open(db)?;
    let history_reader = reader.clone();
    let history_app = app.clone();
    thread::Builder::new()
        .name("feishu-group-history".into())
        .spawn(move || {
            let mut observed = 0;
            let mut schedule = TierSchedule::default();
            let mut overlap = HashMap::new();
            loop {
                let timeout = match reconcile(
                    &mut history_store,
                    &history_reader,
                    history_app.as_deref(),
                    realtime_intake,
                    &mut schedule,
                    &mut overlap,
                ) {
                    Ok(timeout) => timeout,
                    Err(error) => {
                        eprintln!("Feishu Issue group reconciliation: {error}");
                        HOT_RECONCILE
                    }
                };
                HISTORY_WAKE.wait(&mut observed, timeout);
            }
        })?;
    let reaction_store = Store::open(db)?;
    let reaction_reader = reader.clone();
    let reaction_app = app.clone();
    thread::Builder::new()
        .name("feishu-group-reactions".into())
        .spawn(move || {
            let mut observed = 0;
            loop {
                let timeout = match sync_reactions(
                    &reaction_store,
                    &reaction_reader,
                    reaction_app.as_deref(),
                ) {
                    Ok(timeout) => timeout,
                    Err(error) => {
                        eprintln!("Feishu Issue group reactions: {error}");
                        RECONCILE
                    }
                };
                WAKE.wait(&mut observed, timeout);
            }
        })?;
    let probe_store = Store::open(db)?;
    let probe_reader = reader.clone();
    let probe_app = app.clone();
    let missing_navigation = Arc::new(Mutex::new(HashMap::new()));
    let recovery = Arc::clone(&missing_navigation);
    thread::Builder::new()
        .name("feishu-group-navigation-probe".into())
        .spawn(move || {
            let mut schedule = TierSchedule::default();
            loop {
                let timeout = match probe_navigation(
                    &probe_store,
                    &probe_reader,
                    probe_app.as_deref(),
                    &recovery,
                    &mut schedule,
                ) {
                    Ok(timeout) => timeout,
                    Err(error) => {
                        eprintln!("Feishu Issue group navigation probe: {error}");
                        schedule.wait(Instant::now(), false)
                    }
                };
                thread::sleep(timeout);
            }
        })?;
    thread::Builder::new()
        .name("feishu-issue-groups".into())
        .spawn(move || {
            let mut observed = 0;
            loop {
                let missing = std::mem::take(&mut *missing_navigation.lock().unwrap());
                let timeout = match fast_cycle(
                    &mut store,
                    &reader,
                    app.as_deref(),
                    &origin,
                    &artifacts,
                    &missing,
                ) {
                    Ok(timeout) => timeout,
                    Err(error) => {
                        eprintln!("Feishu Issue group outbound: {error}");
                        RECONCILE
                    }
                };
                WAKE.wait(&mut observed, timeout);
            }
        })?;
    Ok(())
}

fn verify_identity(
    reader: &Reader,
    app: Option<&str>,
    bot: &OnceCell<GroupBot>,
) -> Option<&'static str> {
    if reader.access().verify_identity().is_err() {
        Some("owner_identity_unavailable")
    } else if app
        .is_some_and(|app| bot.get_or_init(|| reader.group_bot()).app_id.as_deref() != Some(app))
    {
        Some("bot_identity_unavailable")
    } else {
        None
    }
}

fn probe_navigation(
    store: &Store,
    reader: &Reader,
    app: Option<&str>,
    recovery: &Mutex<HashMap<String, MissingNavigation>>,
    schedule: &mut TierSchedule,
) -> Result<Duration> {
    let bot = OnceCell::new();
    let verification = OnceCell::new();
    let groups: Vec<_> = store
        .active_groups()?
        .into_iter()
        .filter(|g| g.active && g.pinned && g.dedicated() && g.chat.is_some() && g.nav_id.is_some())
        .collect();
    let sweep = schedule.sweep(
        Instant::now(),
        groups.iter().map(|g| {
            (
                g.id.as_str(),
                if g.issue_open { Tier::Warm } else { Tier::Cold },
            )
        }),
    );
    for &index in &sweep.due {
        let g = &groups[index];
        let chat = g.chat.as_deref().unwrap();
        let id = g.nav_id.as_deref().unwrap();
        if verification
            .get_or_init(|| verify_identity(reader, app, &bot))
            .is_some()
        {
            break;
        }
        let Some(app) = app.or_else(|| bot.get_or_init(|| reader.group_bot()).app_id.as_deref())
        else {
            break;
        };
        if !store.group_profile_matches(&g.id, Some(app), &reader.owner_open_id)? {
            schedule.retry(&g.id, Instant::now(), HOT_RECONCILE);
            continue;
        }
        // Healthy or inconclusive reads do not wake the writer. It alone
        // may repair a confirmed loss, after matching the exact observation.
        match reader
            .bounded(Duration::from_secs(4))
            .owns_group_navigation(chat, id, app)
        {
            Ok(owned) => {
                schedule.complete(&g.id, Instant::now());
                if !owned {
                    recovery.lock().unwrap().insert(
                        g.id.clone(),
                        MissingNavigation {
                            chat: chat.to_owned(),
                            id: id.to_owned(),
                        },
                    );
                    WAKE.notify();
                }
            }
            Err(_) => schedule.retry(&g.id, Instant::now(), HOT_RECONCILE),
        }
    }
    Ok(schedule.wait(Instant::now(), sweep.has_hot))
}

fn fast_cycle(
    store: &mut Store,
    reader: &Reader,
    app: Option<&str>,
    origin: &str,
    artifacts: &Path,
    missing: &HashMap<String, MissingNavigation>,
) -> Result<Duration> {
    let bot = OnceCell::new();
    let verification = OnceCell::new();
    let mut timeout = RECONCILE;
    if store.drain_owner_group_commands()? {
        timeout = timeout.min(Duration::from_secs(2));
    }
    // Check remote identity only when there is provider work. History and all
    // its pagination run separately, so a slow room cannot occupy this loop.
    let mut groups = store.active_groups()?;
    groups.sort_by_key(|g| !g.active);
    for mut g in groups {
        if g.review_url.is_some() && (!g.active || g.activated_at_ms.is_none()) {
            continue;
        }
        if !g.active {
            // Creation and manual bind checks belong to this lane. Pending
            // bindings have the same retry cadence as pending review joins.
            timeout = timeout.min(HOT_RECONCILE);
        }
        let dedicated = g.dedicated();
        let status = if dedicated {
            Some(store.group_milestone(&g.issue)?)
        } else {
            None
        };
        let desired = status
            .as_ref()
            .map(|status| feishu_group_title(store, &g.id, status))
            .transpose()?;
        let nav_text = if let Some(status) = &status {
            let mut text = status.navigation_entry(origin);
            for pull in store.issue_pulls(&g.issue)?.unwrap_or_default() {
                text.push('\n');
                text.push_str(&pull.url);
            }
            Some(text)
        } else {
            None
        };
        let replace = missing.get(&g.id).is_some_and(|lost| {
            g.chat.as_deref() == Some(lost.chat.as_str())
                && g.nav_id.as_deref() == Some(lost.id.as_str())
        });
        let navigate = nav_text
            .as_ref()
            .is_some_and(|text| replace || !g.pinned || g.nav_text.as_ref() != Some(text));
        let rename =
            desired.is_some() && (desired != g.synced_title || g.rename_attempt_title.is_some());
        if g.active && !navigate && !rename && !store.has_fast_group_work(&g.id)? {
            if let Some(retry) = store.group_outbox_retry_delay(&g.id)? {
                timeout = timeout.min(retry);
            }
            continue;
        }
        if let Some(error) = *verification.get_or_init(|| verify_identity(reader, app, &bot)) {
            store.group_error(&g.id, Some(error))?;
            continue;
        }
        let profile_app = app.or_else(|| bot.get_or_init(|| reader.group_bot()).app_id.as_deref());
        if !store.group_profile_matches(&g.id, profile_app, &reader.owner_open_id)? {
            store.group_error(&g.id, Some("original_group_profile_required"))?;
            continue;
        }
        if !g.active {
            let sample = store.begin_group_membership_read(&g.id)?;
            let mut created_title = None;
            let linked = if let Some(chat) = &g.chat {
                reader
                    .group_check(chat)
                    .map(|count| (chat.clone(), count == Some(1)))
            } else {
                let key = g.creation_key.as_deref().unwrap_or(&g.id);
                let Some(app) = bot.get_or_init(|| reader.group_bot()).app_id.as_deref() else {
                    store.group_error(&g.id, Some("bot_identity_unavailable"))?;
                    continue;
                };
                let desired = desired
                    .as_deref()
                    .context("missing dedicated group title")?;
                let Some(initial) = store.begin_group_create_with_title(
                    key,
                    &reader.owner_open_id,
                    app,
                    Some(desired),
                )?
                else {
                    store.group_error(&g.id, Some("creation outcome unknown outside original provider identity or ten-hour retry window; verify and bind the original group"))?;
                    continue;
                };
                // A pre-upgrade attempt may already have created the group
                // under a title that this binary cannot reconstruct.
                created_title = initial;
                reader
                    .group_create(key, created_title.as_deref().unwrap_or(desired))
                    // Even a first receipt can arrive after members have joined.
                    // The independently woken history worker verifies membership.
                    .map(|chat| (chat, false))
            };
            let Ok((chat, single)) = linked else {
                store.group_error(&g.id, Some("group_setup_failed"))?;
                continue;
            };
            if !store.activate_group_with_title(
                &g.id,
                &chat,
                single,
                sample,
                created_title.as_deref(),
            )? {
                continue;
            }
            if created_title.is_some() {
                g.synced_title = created_title;
            }
            g.chat = Some(chat);
            g.active = true;
            HISTORY_WAKE.notify();
            wake();
        }
        let chat = g
            .chat
            .as_deref()
            .context("active Feishu group missing chat ID")?;
        let send = sync_outbox(store, reader, origin, &g, chat, artifacts);
        let allow_progress = dedicated && store.pending_group_history(&g.id)?.is_none();
        let progress = if allow_progress {
            sync_progress(store, reader, &g, chat).inspect(|delay| timeout = timeout.min(*delay))
        } else {
            Ok(RECONCILE)
        };
        let settle = if allow_progress {
            settle_progress(store, reader, &g)
        } else {
            Ok(())
        };
        let nav = if navigate {
            sync_navigation(
                store,
                reader,
                nav_text.as_deref().unwrap(),
                &g,
                chat,
                profile_app,
                replace,
            )
        } else {
            Ok(())
        };
        let title = (|| -> Result<()> {
            if dedicated {
                let room = store.group_room_fence(chat);
                let title_guard = room.lock().unwrap();
                let result = (|| -> Result<()> {
                    // The outbox may just have received the final edit ACK,
                    // or a new Run may have started during provider I/O.
                    let status = store.group_milestone(&g.issue)?;
                    let title = feishu_group_title(store, &g.id, &status)?;
                    if (g.synced_title.as_deref() != Some(&title)
                        || g.rename_attempt_title.is_some())
                        && store.can_update_group_title(&g.id, chat)?
                    {
                        let recovered = g.rename_attempt_title.is_some()
                            && reader
                                .bounded(Duration::from_secs(2))
                                .group_has_title(chat, &title)
                                .is_ok_and(|matches| matches);
                        if !recovered {
                            store.begin_group_title_update(&g.id, &title)?;
                            reader.group_rename(chat, &title)?;
                        }
                        store.group_title_synced(&g.id, &title)?;
                    }
                    Ok(())
                })();
                drop(title_guard);
                if store.has_pending_owner_group_commands()? {
                    wake();
                }
                result?;
            }
            Ok(())
        })();
        let retry = store.group_outbox_retry_delay(&g.id)?;
        if let Some(retry) = retry {
            timeout = timeout.min(retry);
        }
        if send.is_err() {
            store.group_error(&g.id, Some("send_group_message_failed"))?;
            // An unknown send may already have replies in the room. Try
            // recovering them without tying this lane to history latency.
            HISTORY_WAKE.notify();
        } else if nav.is_err() {
            store.group_error(&g.id, Some("pin_navigation_failed"))?;
        } else if title.is_err() {
            store.group_error(&g.id, Some("update_group_title_failed"))?;
            timeout = timeout.min(Duration::from_secs(2));
        } else if progress.is_err() || settle.is_err() {
            store.group_error(&g.id, Some("update_group_progress_failed"))?;
            timeout = timeout.min(Duration::from_secs(2));
        } else if retry.is_none() {
            store.group_clear_outbound_error(&g.id)?;
        }
    }
    if let Some(app) = app {
        for _ in 0..16 {
            let Some(notice) =
                store.next_group_entry_notice(Some(app), Some(&reader.owner_open_id), None)?
            else {
                break;
            };
            if verification
                .get_or_init(|| verify_identity(reader, Some(app), &bot))
                .is_some()
            {
                break;
            }
            if let Err(error) = store.deliver_group_entry_notice(&notice, |reconcile| {
                if reconcile {
                    reader.find_group_entry(&notice, None)
                } else {
                    reader
                        .group_entry_card(&notice, true)
                        .map(EntryLookup::Found)
                }
            }) {
                eprintln!("Feishu Issue group entry: {error}");
                timeout = timeout.min(Duration::from_secs(2));
            }
        }
        if let Some(retry) = store.group_entry_retry_delay(app, &reader.owner_open_id)? {
            timeout = timeout.min(retry);
        }
    }
    Ok(timeout)
}

fn feishu_group_title(
    store: &Store,
    binding: &str,
    status: &crate::store::group_milestone::GroupStatus,
) -> Result<String> {
    if let Some(run) = &status.completion_run
        && store.feishu_completion_pending(binding, run)?
    {
        return Ok(status.title_before_completion(60));
    }
    Ok(status.title(60))
}

fn history_tier(
    active: bool,
    open: bool,
    dormant_review: bool,
    realtime: bool,
    recover: bool,
) -> Tier {
    if !active || recover {
        Tier::Hot
    } else if !open {
        Tier::Cold
    } else if dormant_review && realtime {
        Tier::Warm
    } else {
        Tier::Hot
    }
}

fn reconcile(
    store: &mut Store,
    reader: &Reader,
    app: Option<&str>,
    realtime_intake: bool,
    schedule: &mut TierSchedule,
    overlap: &mut HashMap<String, ReconciledMessages>,
) -> Result<Duration> {
    let bot = OnceCell::new();
    let verification = OnceCell::new();
    let groups = store.active_groups()?;
    let recover = store.groups_with_missing_progress()?;
    let sweep = schedule.sweep(
        Instant::now(),
        groups.iter().map(|g| {
            (
                g.id.as_str(),
                history_tier(
                    g.active,
                    g.issue_open,
                    g.review_url.is_some() && g.activated_at_ms.is_none(),
                    realtime_intake,
                    g.dedicated() && recover.contains(&g.id),
                ),
            )
        }),
    );
    let live_bindings: HashSet<_> = groups.iter().map(|g| g.id.as_str()).collect();
    overlap.retain(|id, _| live_bindings.contains(id.as_str()));
    for &index in &sweep.due {
        let g = &groups[index];
        let Some(chat) = g
            .chat
            .as_deref()
            .filter(|_| g.active || g.review_url.is_some())
        else {
            continue;
        };
        if let Some(error) = *verification.get_or_init(|| verify_identity(reader, app, &bot)) {
            store.group_error(&g.id, Some(error))?;
            continue;
        }
        let profile_app = app.or_else(|| bot.get_or_init(|| reader.group_bot()).app_id.as_deref());
        if !store.group_profile_matches(&g.id, profile_app, &reader.owner_open_id)? {
            schedule.retry(&g.id, Instant::now(), HOT_RECONCILE);
            continue;
        }
        if g.review_url.is_some() {
            let Some(app) = app else {
                store.group_error(&g.id, Some("dedicated_bot_profile_required"))?;
                schedule.retry(&g.id, Instant::now(), HOT_RECONCILE);
                continue;
            };
            let pending = store.invitation_pending(chat, app)?;
            match reader.review_group_check_verified(chat, app, pending) {
                Ok(ReviewMembership::PendingApproval) => {
                    store.review_invitation(chat, app, true)?;
                    store.group_error(
                        &g.id,
                        Some("awaiting group owner or administrator approval"),
                    )?;
                    schedule.retry(&g.id, Instant::now(), HOT_RECONCILE);
                    continue;
                }
                Ok(ReviewMembership::Joined(count)) => {
                    if pending {
                        store.review_invitation(chat, app, false)?;
                    }
                    let sample = store.begin_group_membership_read(&g.id)?;
                    if !g.active {
                        if !store.activate_group_with_members(
                            &g.id,
                            chat,
                            count == Some(1),
                            sample,
                        )? {
                            continue;
                        }
                        wake();
                    }
                    store.group_members_observed(&g.id, sample, count == Some(1))?;
                }
                Err(err) => {
                    schedule.retry(&g.id, Instant::now(), HOT_RECONCILE);
                    store.group_error(&g.id, Some(&err.to_string()))?;
                    continue;
                }
            }
        } else {
            let sample = store.begin_group_membership_read(&g.id)?;
            if let Some(count) = reader.group_user_count(chat) {
                store.group_members_observed(&g.id, sample, count == 1)?;
            }
        }
        match sync_history(
            store,
            reader,
            g,
            chat,
            &bot,
            overlap.entry(g.id.clone()).or_default(),
            now(),
        ) {
            Ok(true) => {
                schedule.complete(&g.id, Instant::now());
                store.group_history_result(&g.id, true)?;
            }
            Ok(false) => {
                // No window completed. Keep the previous read result and
                // retry before the normal tier interval.
                schedule.retry(&g.id, Instant::now(), HOT_RECONCILE);
            }
            Err(_) => {
                schedule.retry(&g.id, Instant::now(), HOT_RECONCILE);
                store.group_history_result(&g.id, false)?;
            }
        }
        let pending = if g.dedicated() {
            store.missing_group_progress(&g.id)?
        } else {
            vec![]
        };
        if !pending.is_empty()
            && let Some(app) =
                app.or_else(|| bot.get_or_init(|| reader.group_bot()).app_id.as_deref())
        {
            for pending in pending {
                let route = store.group_progress_recovery(
                    &g.id,
                    pending.reply.as_deref(),
                    pending.attempt.as_ref(),
                )?;
                match reader.find_own_message(
                    chat,
                    route,
                    app,
                    pending.started,
                    &progress_marker(&g.id, &pending.run)?,
                ) {
                    Ok(Some(receipt)) => {
                        store.found_group_progress(
                            &g.id,
                            &pending.run,
                            &receipt.id,
                            receipt.location.as_ref(),
                            receipt.sent_ms,
                        )?;
                        wake();
                    }
                    result => store.note_group_progress_lookup(
                        &g.id,
                        &pending.run,
                        matches!(result, Ok(None)),
                    )?,
                }
            }
        }
    }
    Ok(schedule.wait(Instant::now(), sweep.has_hot))
}

fn sync_navigation(
    store: &Store,
    reader: &Reader,
    text: &str,
    g: &Binding,
    chat: &str,
    app: Option<&str>,
    confirmed_loss: bool,
) -> Result<()> {
    if !store.group_live(&g.id)? {
        return Ok(());
    }
    let mut pinned = g.pinned;
    // An exact background observation needs no second remote read. For
    // ordinary edits and pin retries keep the original ownership check.
    let replace = confirmed_loss
        || match (&g.nav_id, app) {
            (Some(id), Some(app)) => !reader
                .bounded(Duration::from_secs(4))
                .owns_group_navigation(chat, id, app)?,
            _ => false,
        };
    if !replace && pinned && g.nav_id.is_some() && g.nav_text.as_deref() == Some(text) {
        return Ok(());
    }
    group_write(store, g, chat, || {
        let id = match g.nav_id.as_ref() {
            Some(id) if !replace && g.nav_text.as_deref() == Some(text) => id.clone(),
            Some(id) if !replace && reader.group_edit(id, text)? => {
                store.group_nav_sent(&g.id, id, text)?;
                id.clone()
            }
            prior => {
                let key = prior.map_or_else(|| g.id.clone(), |id| format!("{}-{id}", g.id));
                let id = reader.group_send(chat, &key, text)?;
                store.group_nav_sent(&g.id, &id, text)?;
                pinned = false;
                id
            }
        };
        if !pinned {
            reader.group_pin(&id, chat)?;
            store.group_nav_pinned(&g.id)?;
        }
        Ok(())
    })?;
    Ok(())
}

fn group_write<T>(
    store: &Store,
    g: &Binding,
    chat: &str,
    write: impl FnOnce() -> Result<T>,
) -> Result<Option<T>> {
    let room = store.group_outbound_fence(chat);
    let fence = room.lock().unwrap();
    if !store.group_live_at_write_barrier(&g.id)? {
        return Ok(None);
    }
    let result = write();
    drop(fence);
    if store.has_pending_owner_group_commands()? {
        wake();
    }
    result.map(Some)
}

fn legacy_reply(
    store: &Store,
    reader: &Reader,
    g: &Binding,
    chat: &str,
    out: &Outgoing,
) -> Result<Option<bool>> {
    let Some(parent) = &out.reply_id else {
        return Ok(None);
    };
    if g.review_url.is_some()
        || out.legacy_thread.is_some()
        || store.group_reply_thread(&g.id, parent)?.is_some()
    {
        return Ok(Some(true));
    }
    // v117 looked up the parent when the local ledger had no topic. If
    // that read is still uncertain, retry later instead of changing the
    // flags on an already attempted UUID.
    let location = reader
        .bounded(Duration::from_millis(850))
        .group_message_location(chat, parent)?;
    Ok(Some(location.in_thread()))
}

fn sync_outbox(
    store: &Store,
    reader: &Reader,
    origin: &str,
    g: &Binding,
    chat: &str,
    artifacts: &Path,
) -> Result<()> {
    let mut failed = false;
    for _ in 0..32 {
        if !store.group_live(&g.id)? {
            break;
        }
        let Some(out) = store.group_outgoing(g, origin)? else {
            break;
        };
        let seq = out.seq;
        let threaded = out.reply_id.is_some();
        if let Err(err) = send_outgoing(store, reader, origin, g, chat, artifacts, out) {
            store.retry_group_delivery(seq)?;
            if !threaded {
                return Err(err);
            }
            failed = true;
        }
    }
    ensure!(!failed, "review thread send failed");
    Ok(())
}

fn send_outgoing(
    store: &Store,
    reader: &Reader,
    origin: &str,
    g: &Binding,
    chat: &str,
    artifacts: &Path,
    out: Outgoing,
) -> Result<()> {
    let target = GroupPostLocation::Chat;
    // Stopping sync must not wait for provider reads or let a stale binding
    // begin a write after those reads return.
    if !store.group_live(&g.id)? {
        return Ok(());
    }
    // A retry must use the bytes and UUID selected before its first POST,
    // even when the current Web origin would change the rendering threshold.
    if let Some((part, content)) = store.next_group_report_part(out.seq)? {
        return send_part(store, reader, g, chat, &out, part, &content);
    }
    let text = match &out.body {
        OutgoingBody::PreparedSingle { post, content } => {
            return send_single(store, reader, g, chat, &out, *post, content);
        }
        OutgoingBody::ReportCopy(report) => return store.group_report_copy(out.seq, *report),
        OutgoingBody::Report(source) => {
            let (mut summary, files, inline) = store.group_report(source, g, origin)?;
            if let Some(status) = store.scheduled_report_status(out.seq)? {
                summary = format!("{status}\n\n{summary}");
            }
            let mut issue_link = format!("{origin}/issues/{}", g.number);
            if inline {
                issue_link.push_str(&format!("#message-{source}"));
            }
            let parts = report::render(source, &summary, &issue_link, origin, artifacts, &files);
            return send_parts(store, reader, origin, g, chat, &out, parts);
        }
        OutgoingBody::Message { author, text, link } => {
            if out.historical {
                let parts = post::message_parts(author, text, link);
                return send_parts(store, reader, origin, g, chat, &out, parts);
            }
            let full = post::full_message(author, text, link);
            if g.dedicated()
                && let Some(mut progress) = store.group_final_progress(out.seq)?
            {
                if let Some(content) = &full {
                    if progress.provider.is_none()
                        && let Some((pending, started)) =
                            store.pending_group_progress(&g.id, &progress.run)?
                    {
                        let mut found = None;
                        // Only retry the original POST when still eligible for
                        // replacement. A later input can only trigger a read
                        // of the existing provider post, not a new one.
                        if !progress.superseded
                            && pending.reply.is_none()
                            && started > now() - 3500
                            && pending.attempt.as_ref().is_some_and(|attempt| {
                                progress.same_destination(attempt, &target, None)
                            })
                        {
                            if !store.group_live(&g.id)? {
                                return Ok(());
                            }
                            found = group_write(store, g, chat, || {
                                send_progress(
                                    &reader.bounded(Duration::from_millis(1250)),
                                    &g.id,
                                    chat,
                                    &pending,
                                )
                            })
                            .ok()
                            .flatten();
                        }
                        // Resending or resolving the app cannot consume the
                        // history search deadline.
                        if found.is_none()
                            && let Some(app) = reader
                                .bounded(Duration::from_millis(750))
                                .group_bot()
                                .app_id
                        {
                            let route = store.group_progress_recovery(
                                &g.id,
                                pending.reply.as_deref(),
                                pending.attempt.as_ref(),
                            )?;
                            found = reader
                                .find_own_message(
                                    chat,
                                    route,
                                    &app,
                                    started,
                                    &progress_marker(&g.id, &progress.run)?,
                                )
                                .ok()
                                .flatten();
                            if !store.group_live(&g.id)? {
                                return Ok(());
                            }
                        }
                        if let Some(receipt) = found {
                            store.group_progress_rendered(
                                &g.id,
                                &pending,
                                &receipt.id,
                                receipt.location.as_ref(),
                                receipt.sent_ms,
                            )?;
                            // Until the receipt arrives, inbox order is only a
                            // fallback. The provider time can change the choice.
                            let Some(recovered) = store.group_final_progress(out.seq)? else {
                                return Ok(());
                            };
                            progress = recovered;
                        }
                    }
                    if !progress.superseded
                        && let Some(id) = &progress.provider
                    {
                        if progress.location.is_none() {
                            let location = reader
                                .bounded(Duration::from_millis(850))
                                .group_message_location(chat, id);
                            if !store.group_live(&g.id)? {
                                return Ok(());
                            }
                            if let Ok(location) = location {
                                store.confirm_group_progress_location(
                                    &g.id,
                                    &progress.run,
                                    id,
                                    &location,
                                )?;
                                progress.location = Some(location);
                            }
                        }
                        if progress.location.as_ref().is_some_and(|location| {
                            progress.same_destination(location, &target, None)
                        }) {
                            if !store.group_live(&g.id)? {
                                return Ok(());
                            }
                            let edited = group_write(store, g, chat, || {
                                match edit_final_progress(
                                    store,
                                    reader,
                                    &g.id,
                                    chat,
                                    &progress.run,
                                    id,
                                    content,
                                )? {
                                    GroupEdit::Missing => {
                                        store.group_progress_finished(&g.id, &progress.run)?;
                                        return Ok(false);
                                    }
                                    // The normal separate-final fallback can
                                    // deliver the text, but still owes cleanup
                                    // of this existing progress message.
                                    GroupEdit::Rejected => return Ok(false),
                                    GroupEdit::Applied => (),
                                }
                                store.group_progress_final_sent(
                                    out.seq,
                                    &g.id,
                                    &progress.run,
                                    id,
                                )?;
                                Ok(true)
                            })?;
                            if edited != Some(false) {
                                wake();
                                return Ok(());
                            }
                        }
                    }
                }
                // Persist the separate-final choice before issuing its POST.
                // Any older progress POST can only be reconciled read-side now.
                if !store.group_live(&g.id)? {
                    return Ok(());
                }
                store.fence_group_progress(&g.id, &progress.run)?;
                if progress.provider.is_none() {
                    HISTORY_WAKE.notify();
                }
            }
            let content = match full {
                Some(body) => body,
                None if store.legacy_group_preview(out.seq)? => {
                    post::legacy_message(author, text, link)
                }
                None => {
                    let parts = post::message_parts(author, text, link);
                    return send_parts(store, reader, origin, g, chat, &out, parts);
                }
            };
            if !store.group_live(&g.id)? {
                return Ok(());
            }
            store.prepare_group_single(out.seq, &content)?;
            return send_single(store, reader, g, chat, &out, true, &content);
        }
        OutgoingBody::ScheduledRun(text) => {
            let link = format!("{origin}/issues/{}", g.number);
            let content = post::post("定时运行结果", &[post::literal(text), post::link(&link)]);
            return send_parts(store, reader, origin, g, chat, &out, vec![content]);
        }
        OutgoingBody::Text(text) => text,
    };
    if let Some(text) = text {
        // Keep the existing wire format for ordinary messages and
        // in-flight legacy deliveries (which may already have been sent).
        if out.historical
            || ((out.ordinary_attention || text.len() > 15_000)
                && !store.legacy_group_preview(out.seq)?)
        {
            let link = format!("{origin}/issues/{}", g.number);
            let parts = post::message_parts("Issue", text, &link);
            return send_parts(store, reader, origin, g, chat, &out, parts);
        }
        let text = if text.len() > 15_000 {
            format!(
                "{}…\n{origin}/issues/{}",
                text.chars().take(3000).collect::<String>(),
                g.number
            )
        } else {
            text.clone()
        };
        if !store.group_live(&g.id)? {
            return Ok(());
        }
        store.prepare_group_single(out.seq, &text)?;
        return send_single(store, reader, g, chat, &out, false, &text);
    }
    store.group_outcome(out.seq, None)
}

fn send_single(
    store: &Store,
    reader: &Reader,
    g: &Binding,
    chat: &str,
    out: &Outgoing,
    post: bool,
    content: &str,
) -> Result<()> {
    let legacy = legacy_reply(store, reader, g, chat, out)?;
    group_write(store, g, chat, || {
        if out.ordinary_attention && store.withdrawn_group_question(out.seq)? {
            return store.settle_withdrawn_group_questions(&g.id);
        }
        let id = match (out.reply_id.as_deref(), legacy) {
            (Some(parent), Some(thread)) => {
                reader
                    .retry_group_reply(parent, thread, &out.key, post, content)?
                    .id
            }
            _ if post => reader.group_send_post(chat, &out.key, content)?,
            _ => reader.group_send(chat, &out.key, content)?,
        };
        store.group_outcome(out.seq, Some(&id))
    })?;
    Ok(())
}

// Persist the complete rendered payload before any provider call. The UUID
// and receipt are scoped to the original outbox row and segment.
#[allow(clippy::too_many_arguments)]
fn send_parts(
    store: &Store,
    reader: &Reader,
    origin: &str,
    g: &Binding,
    chat: &str,
    out: &Outgoing,
    mut parts: Vec<String>,
) -> Result<()> {
    // Live formal reports keep their pre-existing wire identity and receipts.
    if out.reconcile_parts() {
        let (anchor, author) = store.history_reference(out.seq)?;
        let fragment = anchor.map_or_else(String::new, |id| format!("#message-{id}"));
        let label = author.map_or_else(
            || "查看原记录".to_owned(),
            |name| format!("{name} · 查看原记录"),
        );
        let issue_link = format!("{origin}/issues/{}", g.number);
        for (i, content) in parts.iter_mut().enumerate() {
            let mut body: serde_json::Value = serde_json::from_str(content)?;
            let rows = body["zh_cn"]["content"]
                .as_array_mut()
                .context("invalid group post")?;
            // Replace the ordinary navigation link when present.
            if rows.last().is_some_and(|row| {
                row[0]["href"].as_str().is_some_and(|href| {
                    href == issue_link || href.strip_prefix(&issue_link) == Some(&fragment)
                })
            }) {
                rows.pop();
            }
            let url = format!("{issue_link}?delivery={}-{}{fragment}", out.key, i + 1);
            rows.push(post::history_link(url, &label));
            *content = body.to_string();
        }
    }
    store.prepare_group_report(out.seq, &parts)?;
    send_part(store, reader, g, chat, out, 1, &parts[0])
}

#[allow(clippy::too_many_arguments)]
fn send_part(
    store: &Store,
    reader: &Reader,
    g: &Binding,
    chat: &str,
    out: &Outgoing,
    part: i64,
    content: &str,
) -> Result<()> {
    if out.reconcile_parts() {
        let app = reader
            .group_bot()
            .app_id
            .context("missing group bot identity")?;
        let Some(attempt) = store.group_part_attempt(out.seq, part, &app)? else {
            return store.group_outcome(out.seq, None);
        };
        let started = attempt.started;
        let withdrawn = out.ordinary_attention && store.withdrawn_group_question(out.seq)?;
        if withdrawn || started <= now() - 3500 || attempt.sender != app {
            // Only retries within the original provider UUID window can have
            // written a message. Scan that fixed interval under its sender.
            // A Web origin change after sending must not change the identity
            // we search for. Read the marker from the frozen wire payload.
            let body: serde_json::Value = serde_json::from_str(content)?;
            let saved_marker = body["zh_cn"]["content"]
                .as_array()
                .and_then(|rows| rows.last())
                .and_then(|row| row[0]["href"].as_str())
                .context("missing saved group history link")?;
            let lookup = reader.bounded(Duration::from_secs(4)).marker_history_page(
                chat,
                attempt.thread.as_deref(),
                &attempt.sender,
                "post",
                saved_marker,
                started,
                started + 3600,
                attempt.page.as_deref().unwrap_or(""),
            )?;
            match lookup {
                EntryLookup::Found(receipt) => {
                    store.group_report_receipt(out.seq, part, &receipt.id, receipt.sent_ms)?
                }
                EntryLookup::More(cursor) => store.group_part_scan(
                    out.seq,
                    part,
                    attempt.thread.as_deref(),
                    Some(&cursor.page),
                )?,
                EntryLookup::Restart => {
                    store.group_part_scan(out.seq, part, attempt.thread.as_deref(), Some(""))?
                }
                EntryLookup::Absent => {
                    if !withdrawn {
                        ensure!(
                            now() >= started + 3600,
                            "waiting for original send window to close"
                        );
                    }
                    // A quoted send may land in its parent's topic even when
                    // initially requested on the main timeline.
                    let topic = if attempt.thread.is_none()
                        && let Some(parent) = &out.reply_id
                    {
                        match store.group_reply_thread(&g.id, parent)? {
                            Some(known) => Some(known),
                            None => match reader.group_message_location(chat, parent)? {
                                GroupPostLocation::Thread(id) => Some(id),
                                GroupPostLocation::Chat => None,
                            },
                        }
                    } else {
                        None
                    };
                    if let Some(thread) = topic {
                        store.group_part_scan(out.seq, part, Some(&thread), Some(""))?;
                    } else if withdrawn {
                        store.group_outcome(out.seq, None)?;
                    } else {
                        store.group_part_scan(out.seq, part, None, None)?;
                    }
                }
            }
            wake();
            return Ok(());
        }
    }
    let legacy = legacy_reply(store, reader, g, chat, out)?;
    group_write(store, g, chat, || {
        let key = format!("{}-part-{part}", out.key);
        let receipt = match (out.reply_id.as_deref(), legacy) {
            (Some(parent), Some(thread)) => {
                reader.retry_group_reply(parent, thread, &key, true, content)?
            }
            _ => reader.group_post_receipt(chat, &key, content)?,
        };
        store.group_report_receipt(out.seq, part, &receipt.id, receipt.sent_ms)
    })?;
    Ok(())
}

const RECONCILED_MESSAGE_LIMIT: usize = 512;

#[derive(Default)]
struct ReconciledMessages {
    ids: HashSet<String>,
    order: VecDeque<String>,
}

#[cfg(test)]
mod polling_tests {
    use super::*;

    #[test]
    fn history_tiers_preserve_pending_recovery_and_poll_only_activation() {
        assert_eq!(history_tier(false, false, true, true, false), Tier::Hot);
        assert_eq!(history_tier(true, false, false, true, true), Tier::Hot);
        assert_eq!(history_tier(true, true, false, true, false), Tier::Hot);
        assert_eq!(history_tier(true, true, true, false, false), Tier::Hot);
        assert_eq!(history_tier(true, true, true, true, false), Tier::Warm);
        assert_eq!(history_tier(true, false, true, true, false), Tier::Cold);
        assert_eq!(history_tier(true, false, false, false, false), Tier::Cold);
    }

    #[test]
    fn history_cursor_at_current_second_does_not_count_as_a_read() -> Result<()> {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        let reader = Reader {
            deadline: None,
            owner_open_id: "ou_owner".into(),
            cli: "/unused-feishu-provider".into(),
            profile: None,
            gate: Default::default(),
        };
        let binding = Binding {
            id: "binding".into(),
            issue: "issue".into(),
            chat: Some("oc_test".into()),
            active: true,
            issue_open: false,
            title: String::new(),
            number: 1,
            since: 90,
            cursor: 100,
            external_since_ms: None,
            activated_at_ms: None,
            nav_id: None,
            nav_text: None,
            pinned: false,
            review_url: None,
            creation_key: None,
            synced_title: None,
            rename_attempt_title: None,
        };
        assert!(!sync_history(
            &mut store,
            &reader,
            &binding,
            "oc_test",
            &OnceCell::new(),
            &mut ReconciledMessages::default(),
            binding.cursor,
        )?);
        Ok(())
    }

    fn history_message(id: &str, name: &str) -> GroupMessage {
        GroupMessage {
            id: id.into(),
            author_id: "ou_user".into(),
            author_name: name.into(),
            created_ms: 0,
            created_at: 0,
            text: String::new(),
            parent: None,
            thread: None,
            sender_kind: "user".into(),
            root: None,
            human: true,
            mentions_tend: false,
        }
    }

    #[test]
    fn overlap_skips_only_named_history_own_receipts_and_history_ingests() -> Result<()> {
        let window = [
            ("om_named", "User"),
            ("om_sender_id", "ou_user"),
            ("om_generic", "飞书"),
            ("om_empty", ""),
        ]
        .into_iter()
        .map(|(id, name)| (id.into(), history_message(id, name)))
        .collect();
        let mut reconciled = ReconciledMessages::default();
        reconciled.record("om_previous".into());
        for id in ["om_named", "om_previous"] {
            assert!(
                reconciled.skip_search_detail(id, &window, || panic!("known before DB lookup"))?
            );
        }
        assert!(reconciled.skip_search_detail("om_own", &window, || Ok(true))?);
        // A callback-only message has neither a history observation nor an
        // outbound receipt. It is treated like any other thread-only reply.
        for id in [
            "om_thread",
            "om_callback",
            "om_sender_id",
            "om_generic",
            "om_empty",
        ] {
            assert!(!reconciled.skip_search_detail(id, &window, || Ok(false))?);
        }
        reconciled.record("om_callback".into());
        assert!(reconciled.skip_search_detail("om_callback", &window, || Ok(false))?);
        Ok(())
    }

    #[test]
    fn overlap_cache_bounds_distinct_ids_per_binding() {
        let mut reconciled = ReconciledMessages::default();
        for n in 0..=RECONCILED_MESSAGE_LIMIT {
            let id = n.to_string();
            reconciled.record(id.clone());
            reconciled.record(id);
        }
        assert_eq!(reconciled.ids.len(), RECONCILED_MESSAGE_LIMIT);
        assert_eq!(reconciled.order.len(), RECONCILED_MESSAGE_LIMIT);
        assert!(!reconciled.ids.contains("0"));
        assert!(reconciled.ids.contains("1"));
    }
}

impl ReconciledMessages {
    fn record(&mut self, id: String) {
        if self.ids.insert(id.clone()) {
            self.order.push_back(id);
            if self.order.len() > RECONCILED_MESSAGE_LIMIT {
                self.ids.remove(&self.order.pop_front().unwrap());
            }
        }
    }

    fn skip_search_detail(
        &self,
        id: &str,
        window: &HashMap<String, GroupMessage>,
        own_message: impl FnOnce() -> Result<bool>,
    ) -> Result<bool> {
        if self.ids.contains(id)
            || window.get(id).is_some_and(|m| {
                !m.author_name.is_empty() && m.author_name != m.author_id && m.author_name != "飞书"
            })
        {
            Ok(true)
        } else {
            own_message()
        }
    }
}

fn sync_history(
    store: &mut Store,
    reader: &Reader,
    g: &Binding,
    chat: &str,
    bot: &OnceCell<GroupBot>,
    reconciled: &mut ReconciledMessages,
    end: i64,
) -> Result<bool> {
    // Only commit a window once ordinary posts and thread search have both
    // completed. Search may surface the earlier side of an interleaved reply.
    let mut cursor = g.cursor;
    // Catch up in bounded slices so another active group can make progress.
    for _ in 0..4 {
        if cursor >= end {
            break;
        }
        let until = (cursor + 3600).min(end);
        let start = (cursor - 300).max(g.since);
        let mut page = None;
        let mut tokens = HashSet::new();
        let mut window = HashMap::new();
        loop {
            if !store.group_live(&g.id)? {
                return Ok(false);
            }
            let (messages, next) =
                reader.group_messages_verified(chat, start, until, page.as_deref(), bot, |id| {
                    reconciled.skip_search_detail(id, &window, || store.own_group_message(chat, id))
                })?;
            // Search mget may enrich a history entry with its sender name.
            window.extend(
                messages
                    .into_iter()
                    .map(|message| (message.id.clone(), message)),
            );
            let Some(next) = next else {
                break;
            };
            ensure!(tokens.insert(next.clone()), "Feishu repeated a page cursor");
            page = Some(next);
        }
        if g.review_url.is_some() && g.activated_at_ms.is_some() {
            let ids = store.due_review_originals(g, chat)?;
            let originals = reader.review_originals_verified(chat, &ids, bot)?;
            for id in &ids {
                if !originals.iter().any(|message| message.id == *id) && !window.contains_key(id) {
                    store.unavailable_review_original(chat, id)?;
                }
            }
            for original in originals {
                if original.created_at >= g.since && original.created_at < until {
                    window.insert(original.id.clone(), original);
                }
            }
        }
        let mut window: Vec<_> = window.into_values().collect();
        window.sort_by(|a, b| {
            a.created_ms
                .cmp(&b.created_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        for message in window {
            let conclusive = store.ingest_group_history(
                g,
                chat,
                Incoming {
                    id: &message.id,
                    author_id: &message.author_id,
                    author_name: &message.author_name,
                    owner: message.human && message.author_id == reader.owner_open_id,
                    sender_kind: &message.sender_kind,
                    root: message.root.as_deref(),
                    human: message.human,
                    immediate: message.human && message.mentions_tend,
                    time: message.created_at,
                    created_ms: message.created_ms,
                    text: &message.text,
                    parent: message.parent.as_deref(),
                    thread: message.thread.as_deref(),
                },
                {
                    let identity = bot.get_or_init(|| reader.group_bot());
                    identity
                        .app_id
                        .as_deref()
                        .zip(identity.open_id.as_deref())
                        .map(|(app, bot)| (app, reader.owner_open_id.as_str(), bot))
                },
            )?;
            // Live callbacks never populate this cache. The first history
            // pass can still recover a thread parent or late owner quote.
            if conclusive {
                reconciled.record(message.id);
            }
        }
        store.group_checkpoint(&g.id, until)?;
        cursor = until;
    }
    Ok(cursor > g.cursor)
}

fn sync_reactions(
    store: &Store,
    reader: &Reader,
    configured_app: Option<&str>,
) -> Result<Duration> {
    let bot = OnceCell::new();
    for binding in store.group_reaction_bindings()? {
        for _ in 0..32 {
            let Some(action) = store.next_group_reaction(&binding)? else {
                break;
            };
            if !action.add && !action.attempted {
                store.group_reaction_result(&action.local, false, true)?;
                continue;
            }
            let Some(app) = bot
                .get_or_init(|| reader.group_bot())
                .app_id
                .as_deref()
                .filter(|app| configured_app.is_none_or(|configured| configured == *app))
            else {
                return Ok(Duration::from_secs(2));
            };
            if !store.group_profile_matches(&binding, Some(app), &reader.owner_open_id)? {
                break;
            }
            store.group_reaction_attempt(&action.local)?;
            let outcome = reader.group_processing(&action.provider, app, action.add, || {
                store.still_wants_group_reaction(&binding, &action.local)
            });
            store.group_reaction_result(&action.local, action.add, outcome.is_ok())?;
        }
    }
    Ok(store.group_reaction_retry_delay()?.unwrap_or(RECONCILE))
}

fn progress_marker(binding: &str, run: &str) -> Result<String> {
    Ok(format!(
        "Tend progress {}",
        super::request_key(&format!("progress-{binding}-{run}"))?
    ))
}

fn progress_content(binding: &str, p: &Progress) -> Result<String> {
    Ok(post::post(
        "⏳ 正在处理",
        &[
            post::literal(&p.text),
            post::literal(&progress_marker(binding, &p.run)?),
        ],
    ))
}

fn send_progress(
    reader: &Reader,
    binding: &str,
    chat: &str,
    p: &Progress,
) -> Result<GroupPostReceipt> {
    anyhow::ensure!(
        p.reply.is_none() && p.attempt == Some(GroupPostLocation::Chat),
        "only main-timeline progress can be sent"
    );
    reader.group_post_receipt(
        chat,
        &format!("progress-{binding}-{}", p.run),
        &progress_content(binding, p)?,
    )
}

fn sync_progress(store: &Store, reader: &Reader, g: &Binding, chat: &str) -> Result<Duration> {
    let Some(mut p) = store.next_group_progress(&g.id)? else {
        return Ok(RECONCILE);
    };
    if p.wait_ms > 0 {
        return Ok(Duration::from_millis(p.wait_ms as u64));
    }
    if !store.group_live(&g.id)? {
        return Ok(RECONCILE);
    }
    if p.provider.is_none() && p.attempt.is_none() {
        p.attempt = Some(GroupPostLocation::Chat);
        if !store.group_live(&g.id)? {
            return Ok(RECONCILE);
        }
        store.reserve_group_progress(&g.id, &p)?;
    }
    if let Some(id) = &p.provider {
        let content = progress_content(&g.id, &p)?;
        if !store.group_live(&g.id)? {
            return Ok(RECONCILE);
        }
        match group_write(store, g, chat, || reader.group_edit_post(id, &content))? {
            Some(GroupEdit::Applied) => store.group_progress_rendered(&g.id, &p, id, None, None)?,
            Some(GroupEdit::Missing) => store.group_progress_finished(&g.id, &p.run)?,
            Some(GroupEdit::Rejected) => anyhow::bail!("Feishu progress edit declined"),
            None => (),
        }
    } else {
        if p.reply.is_some() {
            // An old quote-send can only be reconciled, never reissued.
            store.fence_group_progress(&g.id, &p.run)?;
            HISTORY_WAKE.notify();
            return Ok(RECONCILE);
        }
        if !store.group_live(&g.id)? {
            return Ok(RECONCILE);
        }
        group_write(store, g, chat, || {
            let receipt = send_progress(&reader.bounded(Duration::from_secs(2)), &g.id, chat, &p)?;
            store.group_progress_rendered(
                &g.id,
                &p,
                &receipt.id,
                receipt.location.as_ref(),
                receipt.sent_ms,
            )
        })?;
    }
    // Commentary can arrive while the provider call is in flight.
    Ok(store.next_group_progress(&g.id)?.map_or(RECONCILE, |p| {
        Duration::from_millis(p.wait_ms.max(1) as u64)
    }))
}

fn settle_progress(store: &Store, reader: &Reader, g: &Binding) -> Result<()> {
    let mut result = Ok(());
    for p in store.group_settled_progress(&g.id)? {
        if !store.group_live(&g.id)? {
            return Ok(());
        }
        let Some(chat) = g.chat.as_deref() else {
            return Ok(());
        };
        if let Err(error) = group_write(store, g, chat, || {
            let result = edit_final_progress(
                store,
                reader,
                &g.id,
                chat,
                &p.run,
                &p.provider,
                &post::post(&p.title, &[post::literal(p.status)]),
            )?;
            ensure!(
                result != GroupEdit::Rejected,
                "Feishu progress settlement declined"
            );
            store.group_progress_finished(&g.id, &p.run)
        }) {
            // A permanently rejected edit from an older Run must not keep a
            // later Run's independent progress message from settling.
            result = Err(error);
        }
    }
    result
}

fn edit_final_progress(
    store: &Store,
    reader: &Reader,
    binding: &str,
    chat: &str,
    run: &str,
    message: &str,
    content: &str,
) -> Result<GroupEdit> {
    if store.group_final_edit_retry(binding, run)?
        && reader
            .bounded(Duration::from_secs(2))
            .group_has_post(chat, message, content)
            .is_ok_and(|matches| matches)
    {
        return Ok(GroupEdit::Applied);
    }
    // The fallback is an absolute edit of the original provider identity.
    // It cannot create a second message even if read-back is unavailable.
    reader.group_edit_post(message, content)
}
