use super::{Config, ROUTER_INSTRUCTIONS, open_router_app, router_tools};
use anyhow::{Result, ensure};
use codex_app::{Client, router_session::RouterSession};
use sha2::{Digest, Sha256};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

pub(super) struct RouterApp {
    pub client: Client,
    pub session: RouterSession,
    pub fingerprint: String,
    pub loaded_thread: Option<String>,
    pub restricted: bool,
}

impl RouterApp {
    pub fn open(config: &Config, chat: &str, restricted: bool) -> Result<Self> {
        let mut client = open_router_app(config, restricted)?;
        let session = client.prepare_router_session(
            &config.cwd,
            &config.codex_home,
            &config.program,
            ROUTER_INSTRUCTIONS,
            &router_tools(chat),
            config.model.as_deref(),
            config.effort.as_deref(),
        )?;
        let fingerprint = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&session.identity)?)
        );
        Ok(Self {
            client,
            session,
            fingerprint,
            loaded_thread: None,
            restricted,
        })
    }
}

static RELOAD: AtomicBool = AtomicBool::new(false);
extern "C" fn request_reload(_: libc::c_int) {
    RELOAD.store(true, Ordering::Relaxed);
}

/// A slot holds either the ordinary idle process or a validated reload candidate.
/// Only the main Chat worker can acquire it. No lock spans a native call.
#[derive(Clone, Default)]
pub(super) struct MainSession(Arc<Mutex<Option<RouterApp>>>);

impl MainSession {
    pub fn new() -> Result<Self> {
        // The handler only sets a lock-free flag. The scheduler performs the reload.
        ensure!(
            unsafe {
                libc::signal(
                    libc::SIGHUP,
                    request_reload as *const () as libc::sighandler_t,
                )
            } != libc::SIG_ERR,
            "could not install Router reload handler"
        );
        Ok(Self::default())
    }

    pub fn take(&self) -> Option<RouterApp> {
        self.0.lock().expect("main Router session").take()
    }

    pub fn return_idle(&self, app: &mut Option<RouterApp>) {
        let mut slot = self.0.lock().expect("main Router session");
        if slot.is_none() {
            *slot = app.take();
        }
    }

    pub fn reload_if_requested(&self, config: &Config) {
        if RELOAD.swap(false, Ordering::Relaxed) {
            self.load(config);
        }
    }

    pub fn load(&self, config: &Config) {
        match RouterApp::open(config, "main", false) {
            Ok(next) => {
                let previous = self.0.lock().expect("main Router session").replace(next);
                drop(previous);
                eprintln!("Main Router configuration reloaded");
            }
            Err(e) => eprintln!(
                "Main Router reload failed: {}",
                codex_app::failure_reason(&e)
            ),
        }
    }
}
