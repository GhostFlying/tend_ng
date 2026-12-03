//! Server-local equivalent of a Runner agent selecting app_servers by ID.
use anyhow::{Context, Result};
use codex_app::launcher::{AppServer, normalize};
use serde::Deserialize;
use std::{
    collections::HashMap,
    ffi::OsString,
    path::{Path, PathBuf},
};

#[derive(Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub codex_home: PathBuf,
    pub id: String,
}

#[derive(Deserialize)]
pub struct Deployment {
    router: Selection,
    app_servers: HashMap<String, AppServer>,
}

#[derive(Deserialize)]
struct Selection {
    app_server: String,
}

fn service_home(selected: Option<PathBuf>) -> Result<PathBuf> {
    let home = selected
        .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
        .context("set Router CODEX_HOME to a dedicated path")?;
    codex_app::service_home_path(&home)
}

impl Deployment {
    pub fn read(path: &Path) -> Result<Self> {
        let resolved = path
            .canonicalize()
            .context("resolve Router configuration")?;
        let mut deployment: Self = serde_json::from_reader(std::fs::File::open(&resolved)?)?;
        normalize(
            &mut deployment.app_servers,
            resolved
                .parent()
                .context("Router configuration has no parent")?,
        )?;
        Ok(deployment)
    }

    pub fn homes(&self) -> Vec<PathBuf> {
        let inherited = std::env::var_os("CODEX_HOME").map(PathBuf::from);
        self.app_servers
            .values()
            .filter_map(|app| app.codex_home.as_ref().or(inherited.as_ref()).cloned())
            .collect()
    }

    pub fn select(&self) -> Result<Launch> {
        self.resolve(&self.router.app_server)
    }

    pub fn resolve(&self, id: &str) -> Result<Launch> {
        let app = self
            .app_servers
            .get(id)
            .cloned()
            .with_context(|| format!("Router names an unconfigured App Server {id}"))?;
        Ok(Launch {
            program: app.program.into(),
            args: app.args.into_iter().map(Into::into).collect(),
            codex_home: service_home(app.codex_home)?,
            id: id.into(),
        })
    }
}
