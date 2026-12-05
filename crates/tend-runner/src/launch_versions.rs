use crate::config::{AppServer, Inventory};
use anyhow::{Context, Result, ensure};
use protocol::AgentProfile;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

/// Only the current inventory is advertised. Older launchers remain readable
/// on this Host for contracts the Server reserved before a configuration edit.
pub struct LaunchVersions {
    database: PathBuf,
    default: AppServer,
}

impl LaunchVersions {
    pub fn open(root: &Path, default: AppServer) -> Result<Self> {
        std::fs::create_dir_all(root)?;
        let versions = Self {
            database: root.join("agent-launches.sqlite"),
            default,
        };
        versions.connect()?.execute_batch(
            "CREATE TABLE IF NOT EXISTS versions (
                 profile TEXT PRIMARY KEY, agent_id TEXT NOT NULL, revision TEXT NOT NULL,
                 launcher TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS named_revision ON versions(agent_id, revision);",
        )?;
        Ok(versions)
    }

    fn connect(&self) -> Result<Connection> {
        let db = Connection::open(&self.database)?;
        db.busy_timeout(Duration::from_secs(5))?;
        Ok(db)
    }

    fn effective(&self, configured: Option<&AppServer>) -> AppServer {
        let mut app = configured.unwrap_or(&self.default).clone();
        if app.codex_home.is_none() {
            app.codex_home.clone_from(&self.default.codex_home);
        }
        // Keep the program selected by this generation's PATH. Local fixture
        // or unavailable binaries may only become available at execution time.
        let program = Path::new(&app.program);
        if program.components().count() == 1
            && let Some(path) = std::env::var_os("PATH")
            && let Some(found) = std::env::split_paths(&path)
                .map(|dir| dir.join(program))
                .find(|file| {
                    file.metadata()
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                })
            && let Ok(absolute) = std::path::absolute(found)
            && let Some(absolute) = absolute.to_str()
        {
            app.program = absolute.to_owned();
        }
        app
    }

    pub fn publish(&self, inventory: &mut Inventory) -> Result<()> {
        // Read each distinct launcher's native evidence once, outside the ledger transaction.
        let mut catalogs = std::collections::HashMap::new();
        for agent in &mut inventory.agents {
            agent.native_model = None;
            let Some(model) = &agent.model else { continue };
            let app = self.effective(
                agent
                    .app_server
                    .as_ref()
                    .and_then(|id| inventory.app_servers.get(id)),
            );
            let catalog = catalogs
                .entry(serde_json::to_string(&app)?)
                .or_insert_with(|| {
                    let home = codex_app::prepare_home(app.codex_home.as_deref()?).ok()?;
                    let mut cmd = std::process::Command::new(&app.program);
                    cmd.args(&app.args)
                        .current_dir(&home)
                        .env("CODEX_HOME", &home)
                        .env_remove(protocol::TOKEN_ENV);
                    codex_app::Client::work_model_catalog(&mut cmd).ok()
                });
            // Always replace input metadata. Only this launcher can attest support.
            agent.native_model = catalog.as_ref().and_then(|models| {
                let row = models
                    .iter()
                    .find(|row| row["model"].as_str() == Some(model.as_str()))?;
                let mut efforts: Vec<_> = row["supportedReasoningEfforts"]
                    .as_array()?
                    .iter()
                    .filter_map(|option| option["reasoningEffort"].as_str().map(str::to_owned))
                    .collect();
                efforts.sort();
                efforts.dedup();
                Some(protocol::NativeModel {
                    model: row["model"].as_str()?.to_owned(),
                    supported_efforts: efforts,
                })
            });
        }
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for profile in &mut inventory.agents {
            let launcher = self.effective(
                profile
                    .app_server
                    .as_ref()
                    .and_then(|id| inventory.app_servers.get(id)),
            );
            let launcher = serde_json::to_string(&launcher)?;
            bind(&tx, profile, &launcher)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Register a capability-filtered projection with its already frozen launcher.
    pub fn register_filtered(
        &self,
        inventory: &mut Inventory,
        capabilities: &[protocol::Capability],
    ) -> Result<()> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for agent in &mut inventory.agents {
            let original = agent.clone().execution_config();
            agent
                .capabilities
                .retain(|id| capabilities.iter().any(|entry| &entry.id == id));
            if original.capabilities != agent.capabilities {
                let launcher = exact_version(&tx, &serde_json::to_string(&original)?)?
                    .context("filtered Agent has no published launcher")?;
                bind(&tx, agent, &launcher)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn launcher(&self, profile: &AgentProfile) -> Result<Option<AppServer>> {
        exact_version(
            &self.connect()?,
            &serde_json::to_string(&profile.clone().execution_config())?,
        )?
        .map(|json| Ok(serde_json::from_str(&json)?))
        .transpose()
    }

    // Before the first upgrade with launcher history, the predecessor alone
    // knows what it actually accepted. Read its ledger before Server replace
    // allows either generation to relinquish work.
    pub fn import_predecessor(&self, path: &Path, host: &str) -> Result<()> {
        let prior = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let prior_host: String =
            prior.query_row("SELECT host_id FROM runner_instance", [], |r| r.get(0))?;
        ensure!(
            host == prior_host,
            "predecessor launcher ledger belongs to another Host"
        );
        let mut q = prior.prepare(
            "SELECT DISTINCT json_extract(a.contract, '$.placement.agent'),
                 coalesce((SELECT r.app_server FROM local_runs r WHERE r.assignment_id = a.id
                     AND r.app_server IS NOT NULL ORDER BY r.rowid DESC LIMIT 1), a.app_server)
             FROM received_assignments a WHERE execution_state NOT IN ('rejected','cancelled','handed_off')"
        )?;
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows = q.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        for row in rows {
            let (raw, app) = row?;
            let profile = serde_json::from_str::<AgentProfile>(&raw)?.execution_config();
            let app: Option<AppServer> = app.as_deref().map(serde_json::from_str).transpose()?;
            ensure!(
                profile.app_server.is_none() || app.is_some(),
                "missing original launcher for {}",
                profile.id
            );
            let launch = serde_json::to_string(&self.effective(app.as_ref()))?;
            save(&tx, &profile, &serde_json::to_string(&profile)?, &launch)
                .with_context(|| format!("import original launcher for {}", profile.id))?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn bind(db: &Connection, profile: &mut AgentProfile, launcher: &str) -> Result<()> {
    let mut config = profile.clone().execution_config();
    let mut key = serde_json::to_string(&config)?;
    if exact_version(db, &key)?.as_deref() == Some(launcher) {
        return Ok(());
    }
    if db.query_row(
        "SELECT EXISTS (SELECT 1 FROM versions WHERE agent_id=?1 AND revision=?2)",
        params![config.id, config.revision],
        |r| r.get::<_, bool>(0),
    )? {
        let digest = Sha256::digest(serde_json::to_vec(&(&key, launcher))?);
        config.revision = format!("{}@{digest:x}", config.revision);
        profile.revision.clone_from(&config.revision);
        key = serde_json::to_string(&config)?;
    }
    save(db, &config, &key, launcher)
}

fn exact_version(db: &Connection, profile: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT launcher FROM versions WHERE profile=?1",
            [profile],
            |r| r.get(0),
        )
        .optional()?)
}

fn save(db: &Connection, profile: &AgentProfile, key: &str, launcher: &str) -> Result<()> {
    let inserted = db.execute(
        "INSERT INTO versions(profile, agent_id, revision, launcher) VALUES(?1, ?2, ?3, ?4)
          ON CONFLICT(profile) DO NOTHING",
        params![key, profile.id, profile.revision, launcher],
    )?;
    ensure!(
        inserted != 0 || exact_version(db, key)?.as_deref() == Some(launcher),
        "conflicting launcher for Agent {} revision {}",
        profile.id,
        profile.revision
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filtered_heartbeats_reuse_the_published_launcher_without_probing() -> Result<()> {
        let root = std::env::temp_dir().join(protocol::new_id());
        std::fs::create_dir(&root)?;
        let path = root.join("runner.json");
        std::fs::write(
            &path,
            json!({
                "host_id":"host", "runner_id":"runner", "slot_limit":1, "repos":[],
                "agents":[{"id":"leaf", "category":"implementation", "revision":"one",
                           "model":"shared", "capabilities":["future_capability"]}]
            })
            .to_string(),
        )?;
        let probes = root.join("probes");
        let launcher = AppServer {
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                r#"echo probe >> "$1""#.into(),
                "fixture".into(),
                probes.to_string_lossy().into_owned(),
            ],
            codex_home: Some(root.join("home")),
        };
        let config = crate::config::Config::load(
            &path,
            &root.join("runner.sqlite"),
            launcher.clone(),
            None,
        )?;
        assert_eq!(std::fs::read_to_string(&probes)?, "probe\n");
        for _ in 0..2 {
            let profile = config.registered_profile(0, &[])?;
            let agent = &profile.agents[0];
            assert!(agent.capabilities.is_empty());
            assert_eq!(config.versions().launcher(agent)?, Some(launcher.clone()));
        }
        assert_eq!(std::fs::read_to_string(&probes)?, "probe\n");
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn replacements_can_claim_original_launchers_after_reconfiguration() -> Result<()> {
        let root = std::env::temp_dir().join(protocol::new_id());
        let default = AppServer {
            program: "fixture-default-cli".into(),
            args: vec!["app-server".into()],
            codex_home: Some(root.join("default-home")),
        };
        let old = LaunchVersions::open(&root, default.clone())?;
        let inventory = |program: &str, model: &str| -> Result<Inventory> {
            Ok(serde_json::from_value(json!({
                "agents": [
                    {"id":"leaf", "category":"implementation","revision":"one","app_server":"worker","model":model},
                    {"id":"owner", "category":"issue-router","revision":"one"}
                ],
                "app_servers":{"worker":{"program":program,"args":["serve"]}}
            }))?)
        };
        let mut initial = inventory("original-cli", "model-a")?;
        old.publish(&mut initial)?;
        let original = initial.agents[0].clone();
        let previous_default = initial.agents[1].clone();
        drop(old);

        let replacement = LaunchVersions::open(
            &root,
            AppServer {
                program: "new-default".into(),
                codex_home: Some(root.join("new-home")),
                ..default.clone()
            },
        )?;
        let mut cli_edit = inventory("new-cli", "model-a")?;
        replacement.publish(&mut cli_edit)?;
        assert_ne!(cli_edit.agents[0].revision, original.revision);
        assert_ne!(cli_edit.agents[1].revision, previous_default.revision);
        let mut model_edit = inventory("new-cli", "model-b")?;
        replacement.publish(&mut model_edit)?;
        assert_ne!(model_edit.agents[0].revision, cli_edit.agents[0].revision);
        let mut reload = inventory("new-cli", "model-b")?;
        replacement.publish(&mut reload)?;
        assert_eq!(reload.agents, model_edit.agents);
        let original_launch = replacement.launcher(&original)?.unwrap();
        assert_eq!(original_launch.program, "original-cli");
        assert_eq!(original_launch.args, ["serve"]);
        assert_eq!(original_launch.codex_home, default.codex_home);
        assert_eq!(replacement.launcher(&previous_default)?, Some(default));
        assert_eq!(
            replacement
                .launcher(&model_edit.agents[0])?
                .unwrap()
                .program,
            "new-cli"
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
