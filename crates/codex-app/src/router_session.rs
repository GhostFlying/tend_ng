//! A Router process resolves its launch configuration once. The same parameters
//! that identify a compatible native thread are sent when starting its replacement.
use super::*;
use std::os::unix::fs::MetadataExt;
use url::Url;

pub struct RouterSession {
    pub(super) start: Value,
    pub effort: Option<String>,
    pub identity: Value,
    pub home: protocol::WorkspaceStamp,
}

pub fn directory(path: &Path) -> Result<protocol::WorkspaceStamp> {
    let stat = path.metadata()?;
    ensure!(stat.is_dir(), "expected Router directory");
    Ok(protocol::WorkspaceStamp {
        path: path.to_owned(),
        device: stat.dev(),
        inode: stat.ino(),
    })
}

// Authentication fields and volatile loopback transport ports are not identities.
fn endpoint(value: &Value) -> Option<Value> {
    let url = Url::parse(value.as_str()?).ok()?;
    let host = url.host_str()?;
    let local = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|a| a.is_loopback());
    Some(json!([
        url.scheme(),
        host,
        (!local).then(|| url.port()).flatten(),
        url.path().trim_end_matches('/')
    ]))
}

impl RouterSession {
    pub fn model(&self) -> Option<&str> {
        self.start["model"].as_str()
    }
}

impl Client {
    pub fn prepare_router_session(
        &mut self,
        cwd: &Path,
        home: &Path,
        launcher: &std::ffi::OsStr,
        instructions: &str,
        tools: &[Value],
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<RouterSession> {
        let response = self.call("config/read", json!({"includeLayers":false,"cwd":cwd}))?;
        let config = &response["config"];
        ensure!(
            config.is_object(),
            "Router App Server did not return its effective config"
        );
        let mut model = model.or(config["model"].as_str()).map(str::to_owned);
        let mut effort = effort
            .or(config["model_reasoning_effort"].as_str())
            .map(str::to_owned);
        if model.is_none() || effort.is_none() {
            let list = self.call("model/list", json!({"limit":100,"includeHidden":true}))?;
            let rows = list["data"]
                .as_array()
                .context("Router model catalogue unavailable")?;
            let selected = rows.iter().find(|m| match model.as_deref() {
                Some(name) => m["model"] == name || m["id"] == name,
                None => m["isDefault"] == true,
            });
            if let Some(selected) = selected {
                if model.is_none() {
                    model = selected["model"].as_str().map(str::to_owned);
                }
                if effort.is_none() {
                    effort = selected["defaultReasoningEffort"]
                        .as_str()
                        .map(str::to_owned);
                }
            }
        }
        let mut start = self.thread_params(cwd, instructions, tools, model.as_deref())?;
        // The native API overrides developer_instructions with developerInstructions.
        // Preserve the complete configured base text, including file-backed instructions.
        if let Some(path) = config["model_instructions_file"].as_str() {
            start["baseInstructions"] = json!(
                std::fs::read_to_string(cwd.join(path)).context("read Router base instructions")?
            );
        } else if let Some(base) = config["instructions"].as_str() {
            start["baseInstructions"] = json!(base);
        }
        let provider = config["model_provider"].as_str().unwrap_or("openai");
        start["modelProvider"] = json!(provider);
        let settings = &config["model_providers"][provider];
        let url = endpoint(&settings["base_url"]).or_else(|| endpoint(&config["openai_base_url"]));
        let account = if provider == "openai" || settings["requires_openai_auth"] == true {
            let response = self.call("account/read", json!({"refreshToken":false}))?;
            let account = &response["account"];
            json!([
                account["type"],
                account["email"],
                config["forced_chatgpt_workspace_id"]
            ])
        } else {
            Value::Null
        };
        let home = directory(home)?;
        let identity = json!({
            "protocol":"codex-app-server", "harness":self.harness, "launcher":launcher.to_str(),
            "workspace":directory(cwd)?, "home":home,
            "storage":[config["sqlite_home"],config["experimental_thread_store"],endpoint(&config["experimental_thread_store_endpoint"])],
            "provider":[url,settings["wire_api"],settings["env_key"],account],
            "features":config["features"], "plugins":config["plugins"],
            "start":start, "effort":effort
        });
        Ok(RouterSession {
            start,
            effort,
            identity,
            home,
        })
    }

    pub fn start_router_session(&mut self, session: &RouterSession) -> Result<String> {
        self.start_prepared(session.start.clone()).map(|(id, _)| id)
    }

    pub fn exited(&mut self) -> Result<bool> {
        Ok(self.child.try_wait()?.is_some())
    }
}
