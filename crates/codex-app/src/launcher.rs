//! Local deployment definitions shared by the Server and Runner.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct AppServer {
    pub program: String,
    #[serde(default = "stdio_args")]
    pub args: Vec<String>,
    pub codex_home: Option<PathBuf>,
}

fn stdio_args() -> Vec<String> {
    ["app-server", "--listen", "stdio://"]
        .map(str::to_owned)
        .to_vec()
}

pub fn normalize(apps: &mut HashMap<String, AppServer>, root: &Path) -> Result<()> {
    for (id, app) in apps {
        ensure!(
            protocol::valid_id(id) && !app.program.trim().is_empty(),
            "invalid App Server configuration {id}"
        );
        let program = Path::new(&app.program);
        if program.is_relative() && program.components().count() > 1 {
            app.program = root
                .join(program)
                .to_str()
                .context("invalid App Server path")?
                .to_owned();
        }
        if let Some(home) = &mut app.codex_home {
            *home = root.join(&*home);
        }
    }
    Ok(())
}
