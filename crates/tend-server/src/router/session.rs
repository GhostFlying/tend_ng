use super::{Config, ROUTER_INSTRUCTIONS, Store, open_router_app, router_tools};
use anyhow::{Context, Result, ensure};
use codex_app::{Client, router_session::RouterSession};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) struct RouterApp {
    pub client: Client,
    pub session: Arc<RouterSession>,
    pub fingerprint: String,
    pub loaded_thread: Option<String>,
    prepared_new: Option<String>,
    missing_thread: Option<String>,
    pub restricted: bool,
}

fn resolve_program(program: &OsStr, cwd: &Path) -> Result<PathBuf> {
    let path = Path::new(program);
    if path.components().count() > 1 {
        return Ok(cwd.join(path).canonicalize()?);
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .find_map(|dir| cwd.join(dir).join(program).canonicalize().ok())
        .context("resolve Router launcher executable")
}

// For an interpreter, the script or module selects the harness. Credentials,
// DB/scratch paths, listening addresses and arbitrary trailing arguments
// are not launcher identities. Native options are resolved by config/read.
fn launcher_identity(config: &Config) -> Result<Value> {
    let program = resolve_program(&config.program, &config.cwd)?;
    let name = program
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    let mut entry = Value::Null;
    if name.starts_with("python")
        || matches!(
            name,
            "node" | "nodejs" | "sh" | "bash" | "dash" | "zsh" | "ruby"
        )
    {
        let mut args = config.args.iter();
        while let Some(arg) = args.next() {
            if arg == "-m" {
                entry = json!(args.next().and_then(|s| s.to_str()));
                break;
            }
            if matches!(arg.to_str(), Some("-c" | "-e" | "--eval")) {
                if let Some(source) = args.next() {
                    entry = json!(format!("{:x}", Sha256::digest(source.as_encoded_bytes())));
                }
                break;
            }
            if !arg.to_string_lossy().starts_with('-') {
                let script = config.cwd.join(arg).canonicalize()?;
                entry = json!([
                    script,
                    format!("{:x}", Sha256::digest(std::fs::read(&script)?))
                ]);
                break;
            }
        }
    }
    Ok(json!([program, entry]))
}

pub fn digest(identity: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(identity).expect("JSON configuration"))
    )
}

impl RouterApp {
    pub fn open(config: &Config, chat: &str, restricted: bool) -> Result<Self> {
        let mut client = open_router_app(config, restricted)?;
        let session = Self::capture(&mut client, config, chat)?;
        let fingerprint = digest(&session.identity);
        Ok(Self {
            client,
            session: Arc::new(session),
            fingerprint,
            loaded_thread: None,
            prepared_new: None,
            missing_thread: None,
            restricted,
        })
    }

    fn capture(client: &mut Client, config: &Config, chat: &str) -> Result<RouterSession> {
        client.prepare_router_session(
            &config.cwd,
            &config.codex_home,
            &launcher_identity(config)?,
            ROUTER_INSTRUCTIONS,
            &router_tools(chat),
            config.model.as_deref(),
            config.effort.as_deref(),
        )
    }

    // Codex parses disk configuration again on thread/start and thread/resume.
    // Finish that native operation before publishing a successful configuration
    // load. An unused fresh thread has no turn, receipt or dispatch.
    fn prepare_main(&mut self, config: &Config, store: &Store, resume: bool) -> Result<()> {
        let previous = store.router_thread("main", &self.fingerprint, false)?;
        if resume
            && let Some(id) = previous
            && !store.router_thread_in_flight(&id)?
        {
            if self.client.resume_router_session(&id, &self.session)? {
                self.loaded_thread = Some(id);
            } else {
                self.missing_thread = Some(id);
            }
        }
        if self.loaded_thread.is_none() {
            self.prepared_new = Some(self.client.start_router_session(&self.session)?);
        }
        self.check_main_config(config)
    }

    pub fn select_thread(
        &mut self,
        config: &Config,
        chat: &str,
        previous: Option<String>,
    ) -> Result<(String, bool)> {
        let main = chat == "main" && !self.restricted;
        if let Some(id) = previous {
            if self.loaded_thread.as_ref() == Some(&id) {
                return Ok((id, false));
            }
            if self.missing_thread.as_ref() != Some(&id)
                && self.client.resume_router_session(&id, &self.session)?
            {
                if main {
                    self.check_main_config(config)?;
                }
                return Ok((id, false));
            }
        }
        if let Some(id) = self.prepared_new.take() {
            return Ok((id, true));
        }
        let id = self.client.start_router_session(&self.session)?;
        if main {
            self.check_main_config(config)?;
        }
        Ok((id, true))
    }

    fn check_main_config(&mut self, config: &Config) -> Result<()> {
        let current = Self::capture(&mut self.client, config, "main")?;
        ensure!(
            self.session.same_launch(&current),
            "Router configuration changed during native thread setup"
        );
        Ok(())
    }
}

static RELOAD: AtomicBool = AtomicBool::new(false);
extern "C" fn request_reload(_: libc::c_int) {
    RELOAD.store(true, Ordering::Relaxed);
}

#[derive(Default)]
struct Active {
    snapshot: Option<Arc<RouterSession>>,
    idle: Option<RouterApp>,
}

#[derive(Clone, Default)]
pub(super) struct MainSession(Arc<Mutex<Active>>);

impl MainSession {
    pub fn new() -> Result<Self> {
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
        self.0.lock().expect("main Router session").idle.take()
    }

    pub fn return_idle(&self, app: &mut Option<RouterApp>) {
        let Some(candidate) = app else { return };
        let mut state = self.0.lock().expect("main Router session");
        if state.idle.is_none()
            && state
                .snapshot
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &candidate.session))
        {
            state.idle = app.take();
        }
    }

    pub fn reopen(&self, config: &Config, store: &Store) -> Result<RouterApp> {
        let mut app = RouterApp::open(config, "main", false)?;
        let mut state = self.0.lock().expect("main Router session");
        if let Some(ready) = state.idle.take() {
            return Ok(ready);
        }
        if let Some(active) = &state.snapshot {
            // An ordinary native process can die independently of the Server.
            // Keep the last accepted snapshot until its environment is available
            // again or a successful reload explicitly installs another one.
            ensure!(
                app.session.same_launch(active),
                "replacement Router process does not match the active configuration; reload the effective configuration"
            );
            app.session = Arc::clone(active);
            app.fingerprint = digest(&active.identity);
        }
        app.prepare_main(config, store, true)?;
        state.snapshot = Some(app.session.clone());
        Ok(app)
    }

    pub fn reload_if_requested(&self, config: &Config, store: &Store) {
        if RELOAD.swap(false, Ordering::Relaxed) {
            self.load(config, store);
        }
    }

    pub fn load(&self, config: &Config, store: &Store) {
        let install = || -> Result<()> {
            let mut next = RouterApp::open(config, "main", false)?;
            let mut state = self.0.lock().expect("main Router session");
            // One Arc is retained by Active. A second owner means an ordinary
            // worker still holds this generation, even between queued turns.
            let checked_out = state.idle.is_none()
                && state
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| Arc::strong_count(s) > 1);
            if checked_out
                && state
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.same_launch(&next.session))
            {
                return Ok(());
            }
            next.prepare_main(config, store, !checked_out)?;
            state.snapshot = Some(next.session.clone());
            let previous = state.idle.replace(next);
            drop(state);
            drop(previous);
            Ok(())
        };
        match install() {
            Ok(()) => eprintln!("Main Router configuration reloaded"),
            Err(e) => eprintln!(
                "Main Router reload failed: {}",
                codex_app::failure_reason(&e)
            ),
        }
    }
}
