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
    pub config: Arc<Config>,
    pub client: Client,
    pub session: Arc<RouterSession>,
    pub fingerprint: String,
    pub loaded_thread: Option<String>,
    prepared_new: Option<(String, Option<PathBuf>)>,
    missing_thread: Option<String>,
    pub restricted: bool,
    view: Option<super::config_view::ViewDirectory>,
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
    let program = resolve_program(&config.launch.program, &config.cwd)?;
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
        let mut args = config.launch.args.iter();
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
        let session = Self::capture(&mut client, config, chat, None)?;
        Ok(Self::from_client(
            config,
            client,
            Arc::new(session),
            restricted,
        ))
    }

    fn from_client(
        config: &Config,
        client: Client,
        session: Arc<RouterSession>,
        restricted: bool,
    ) -> Self {
        let fingerprint = digest(&session.identity);
        Self {
            config: Arc::new(config.clone()),
            client,
            session,
            fingerprint,
            loaded_thread: None,
            prepared_new: None,
            missing_thread: None,
            restricted,
            view: None,
        }
    }

    fn capture(
        client: &mut Client,
        config: &Config,
        chat: &str,
        files: Option<&codex_app::router_session::ConfigFiles>,
    ) -> Result<RouterSession> {
        client.prepare_router_session(
            &config.cwd,
            &config.launch.codex_home,
            &launcher_identity(config)?,
            ROUTER_INSTRUCTIONS,
            &router_tools(chat),
            config.model.as_deref(),
            config.effort.as_deref(),
            files,
        )
    }

    // Codex parses disk configuration again on thread/start and thread/resume.
    // Finish that native operation before publishing a successful configuration
    // load. An unused fresh thread has no turn, receipt or dispatch.
    fn prepare_main(&mut self, store: &Store, resume: bool) -> Result<()> {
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
            let id = self.client.start_router_session(&self.session)?;
            let rollout = self.client.work_rollout(&id).map(Path::to_owned);
            self.prepared_new = Some((id, rollout));
        }
        self.check_main_config()
    }

    pub fn select_thread(
        &mut self,
        chat: &str,
        previous: Option<String>,
    ) -> Result<(String, bool)> {
        let main = chat == "main" && !self.restricted;
        if let Some(id) = previous {
            if self.loaded_thread.as_ref() == Some(&id) {
                return Ok((id, false));
            }
            if self.missing_thread.as_ref() != Some(&id) {
                let resume = self
                    .client
                    .resume_router_session(&id, &self.session)
                    .and_then(|found| {
                        if found && main {
                            self.check_main_config()?;
                        }
                        Ok(found)
                    });
                match resume {
                    Ok(true) => return Ok((id, false)),
                    Ok(false) => (),
                    Err(e) if self.prepared_new.is_some() && !self.client.exited()? => {
                        // Resume can reject changed local configuration even though
                        // the candidate already owns a validated, unused native thread.
                        // No turn has been submitted to either thread for this input.
                        eprintln!(
                            "Cannot resume original Router thread; using the prepared replacement: {}",
                            codex_app::failure_reason(&e)
                        );
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        if let Some((id, rollout)) = self.prepared_new.take() {
            self.client.select_prepared_router_thread(&id, rollout);
            return Ok((id, true));
        }
        let id = self.client.start_router_session(&self.session)?;
        if main {
            self.check_main_config()?;
        }
        Ok((id, true))
    }

    fn check_main_config(&mut self) -> Result<()> {
        let files = self.view.is_some().then_some(&self.session.config_layers);
        let current = Self::capture(&mut self.client, &self.config, "main", files)?;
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
    snapshot: Option<(Arc<Config>, Arc<RouterSession>)>,
    idle: Option<RouterApp>,
}

#[derive(Clone)]
pub(super) struct MainSession {
    active: Arc<Mutex<Active>>,
    // HTTP readers never wait on native configuration or thread preparation.
    pub profile: super::PublicProfile,
}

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
        Ok(Self {
            active: Default::default(),
            profile: Arc::new(std::sync::RwLock::new(Value::Null)),
        })
    }

    pub fn take(&self) -> Option<RouterApp> {
        self.active.lock().expect("main Router session").idle.take()
    }

    pub fn return_idle(&self, app: &mut Option<RouterApp>) {
        let Some(candidate) = app else { return };
        let mut state = self.active.lock().expect("main Router session");
        if state.idle.is_none()
            && state
                .snapshot
                .as_ref()
                .is_some_and(|(_, s)| Arc::ptr_eq(s, &candidate.session))
        {
            state.idle = app.take();
        }
    }

    pub fn accepted_config(&self) -> Result<Config> {
        let state = self.active.lock().expect("main Router session");
        match &state.snapshot {
            Some((config, _)) => Ok((**config).clone()),
            None => anyhow::bail!("Router launcher has not been accepted"),
        }
    }

    pub fn launch_changed(&self, prior: &Config) -> bool {
        self.active
            .lock()
            .expect("main Router session")
            .snapshot
            .as_ref()
            .is_some_and(|(current, _)| current.launch != prior.launch)
    }

    fn publish(&self, state: &mut Active, app: &RouterApp) {
        state.snapshot = Some((app.config.clone(), app.session.clone()));
        *self.profile.write().unwrap() = app.config.profile(&app.session);
    }

    pub fn reopen(&self, config: &Config, store: &Store) -> Result<RouterApp> {
        let mut state = self.active.lock().expect("main Router session");
        if let Some(ready) = state.idle.take() {
            return Ok(ready);
        }
        let mut app = if let Some((config, active)) = &state.snapshot {
            let view = super::config_view::connect(config, &active.config_layers)?;
            let (client, view) = match view {
                Some((client, directory)) => (client, Some(directory)),
                None => (open_router_app(config, false)?, None),
            };
            let mut app = RouterApp::from_client(config, client, Arc::clone(active), false);
            app.view = view;
            app.check_main_config()?;
            app
        } else {
            RouterApp::open(config, "main", false)?
        };
        app.prepare_main(store, true)?;
        self.publish(&mut state, &app);
        Ok(app)
    }

    pub fn reload_if_requested(&self, config: &Config, store: &Store) {
        if RELOAD.swap(false, Ordering::Relaxed) {
            let mut candidate = config.clone();
            match super::launcher::Deployment::read(&config.router_file).and_then(|deployment| {
                let launch = deployment.select()?;
                ensure!(
                    config
                        .feishu_paths
                        .iter()
                        .flatten()
                        .all(|p| !p.starts_with(&launch.codex_home)
                            && !launch.codex_home.starts_with(p)),
                    "Router home overlaps Feishu assessment paths"
                );
                config.discussion.check_router_home(&launch.codex_home)?;
                codex_app::prepare_home(&launch.codex_home)?;
                Ok((deployment, launch))
            }) {
                Ok((deployment, launch)) => {
                    candidate.deployment = Arc::new(deployment);
                    candidate.launch = launch;
                }
                Err(e) => {
                    eprintln!("Main Router reload failed: {e:#}");
                    return;
                }
            }
            self.load(&candidate, store);
        }
    }

    pub fn load(&self, config: &Config, store: &Store) {
        let install = || -> Result<()> {
            let mut next = RouterApp::open(config, "main", false)?;
            let mut state = self.active.lock().expect("main Router session");
            // An idle worker also owns a native writer lease. Prepare on a fresh
            // thread before releasing either an idle writer or a running turn.
            let first = state.snapshot.is_none();
            if let Some((client, directory)) =
                super::config_view::connect(config, &next.session.config_layers)?
            {
                next.client = client;
                next.view = Some(directory);
            }
            next.prepare_main(store, first)?;
            self.publish(&mut state, &next);
            let mut previous = state.idle.replace(next);
            super::stop_router_app(&mut previous, "main");
            drop(state);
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
