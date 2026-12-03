//! A Router process resolves its launch configuration once. The same parameters
//! that identify a compatible native thread are sent when starting its replacement.
use super::*;
use sha2::Digest;
use std::os::unix::fs::MetadataExt;
use url::Url;

#[derive(Clone)]
pub struct RouterSession {
    pub(super) start: Value,
    pub effort: Option<String>,
    pub identity: Value,
    pub store_identity: Value,
    pub environment: Value,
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

fn public_endpoint(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| {
        u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
    })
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
        launcher: &Value,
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
            let models =
                self.router_catalog("model/list", json!({"limit":100,"includeHidden":true}))?;
            let selected = models.iter().find(|m| match model.as_deref() {
                Some(name) => m["model"] == name || m["id"] == name,
                None => m["isDefault"] == true,
            });
            if let Some(selected) = selected {
                model = selected["model"].as_str().map(str::to_owned).or(model);
                effort = effort.or_else(|| {
                    selected["defaultReasoningEffort"]
                        .as_str()
                        .map(str::to_owned)
                });
            }
            ensure!(model.is_some(), "no effective Router model");
            // Custom models need not appear in the public model catalogue.
            // None leaves effort with that explicitly selected model's native default.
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
                response["userId"],
                account["email"],
                response["workspaceRouting"]["chatgptAccountId"],
                endpoint(&response["workspaceRouting"]["backendOrigin"]),
                config["forced_chatgpt_workspace_id"]
            ])
        } else {
            Value::Null
        };
        let home = directory(home)?;
        let store_identity = json!([
            launcher,
            home,
            config["sqlite_home"],
            config["experimental_thread_store"],
            endpoint(&config["experimental_thread_store_endpoint"])
        ]);
        let capabilities = self.router_capabilities(config, cwd)?;
        // Forward the same effective, non-secret native policy used below when
        // starting or resuming. Restricted process values already include our
        // overrides. Never serialize provider credentials into a thread record.
        for key in [
            "features",
            "web_search",
            "include_permissions_instructions",
            "include_apps_instructions",
            "include_collaboration_mode_instructions",
            "model_context_window",
            "model_verbosity",
            "model_reasoning_summary",
            "compact_prompt",
        ] {
            if !config[key].is_null() && start["config"][key].is_null() {
                start["config"][key] = config[key].clone();
            }
        }
        for (key, field) in [
            ("personality", "personality"),
            ("service_tier", "serviceTier"),
            ("approvals_reviewer", "approvalsReviewer"),
        ] {
            if !config[key].is_null() {
                start[field] = config[key].clone();
            }
        }
        let mut normalized = start.clone();
        if let Some(base) = settings["base_url"].as_str().filter(|s| public_endpoint(s)) {
            for key in [
                "name",
                "wire_api",
                "env_key",
                "requires_openai_auth",
                "supports_websockets",
            ] {
                if !settings[key].is_null() {
                    start["config"]["model_providers"][provider][key] = settings[key].clone();
                }
            }
            start["config"]["model_providers"][provider]["base_url"] = json!(base);
            normalized = start.clone();
            normalized["config"]["model_providers"][provider]["base_url"] = json!(url);
        }
        let environment = json!([self.harness, store_identity, account, capabilities]);
        let identity = json!({
            "protocol":"codex-app-server", "harness":self.harness, "launcher":launcher,
            "workspace":directory(cwd)?, "home":home,
            "storage":[config["sqlite_home"],config["experimental_thread_store"],endpoint(&config["experimental_thread_store_endpoint"])],
            "provider":[url,settings["wire_api"],settings["env_key"],account],
            "capabilities":capabilities,
            "start":normalized, "effort":effort
        });
        Ok(RouterSession {
            start,
            effort,
            identity,
            store_identity,
            environment,
            home,
        })
    }

    pub fn start_router_session(&mut self, session: &RouterSession) -> Result<String> {
        let (thread, actual) = self.start_prepared(session.start.clone())?;
        ensure!(
            actual.as_deref().is_none_or(|m| Some(m) == session.model()),
            "native Router started a different model"
        );
        Ok(thread)
    }

    fn router_catalog(&mut self, method: &str, mut params: Value) -> Result<Vec<Value>> {
        let mut all = Vec::new();
        let mut seen = BTreeSet::new();
        loop {
            let page = self.call(method, params.clone())?;
            all.extend(
                page["data"]
                    .as_array()
                    .context("missing native catalogue page")?
                    .iter()
                    .cloned(),
            );
            let Some(cursor) = page["nextCursor"].as_str() else {
                return Ok(all);
            };
            ensure!(
                seen.insert(cursor.to_owned()),
                "repeated native catalogue cursor"
            );
            params["cursor"] = json!(cursor);
        }
    }

    fn router_capabilities(&mut self, config: &Value, cwd: &Path) -> Result<Value> {
        // Query only catalogues provided by this native configuration. Capture
        // contracts and installed versions, excluding transport auth and status.
        let mut plugins = std::collections::BTreeMap::new();
        if config["plugins"]
            .as_object()
            .is_some_and(|p| p.values().any(|v| v["enabled"] == true))
        {
            let result = self.call("plugin/list", json!({"cwds":[cwd],"forceRefetch":false}))?;
            for market in result["marketplaces"]
                .as_array()
                .context("missing native plugin catalogue")?
            {
                for plugin in market["plugins"]
                    .as_array()
                    .context("missing marketplace plugins")?
                {
                    if plugin["enabled"] == true && plugin["installed"] == true {
                        let id = plugin["id"].as_str().context("missing plugin ID")?;
                        plugins.insert(
                            id.to_owned(),
                            json!([
                                plugin["localVersion"],
                                plugin["version"],
                                plugin["source"]["sha"]
                            ]),
                        );
                    }
                }
            }
        }
        let mut skills = std::collections::BTreeMap::new();
        if config.get("skills").is_some() {
            let result = self.call("skills/list", json!({"cwds":[cwd],"forceReload":false}))?;
            for dir in result["data"]
                .as_array()
                .context("missing native skill catalogue")?
            {
                for skill in dir["skills"].as_array().context("missing native skills")? {
                    if skill["enabled"] == true {
                        let path = skill["path"]
                            .as_str()
                            .context("missing enabled skill path")?;
                        let body = std::fs::read(path).context("read enabled Router skill")?;
                        let key = serde_json::to_string(&(
                            &skill["scope"],
                            &skill["pluginId"],
                            &skill["name"],
                        ))?;
                        skills.insert(key, format!("{:x}", sha2::Sha256::digest(body)));
                    }
                }
            }
        }
        let mut servers = std::collections::BTreeMap::new();
        if !plugins.is_empty()
            || config["mcp_servers"]
                .as_object()
                .is_some_and(|v| !v.is_empty())
        {
            for server in self.router_catalog(
                "mcpServerStatus/list",
                json!({"limit":100,"detail":"toolsAndAuthOnly"}),
            )? {
                ensure!(
                    server["toolsError"].is_null(),
                    "could not load enabled Router tool catalogue"
                );
                let mut contracts = std::collections::BTreeMap::new();
                for (name, tool) in server["tools"]
                    .as_object()
                    .context("missing native tool catalogue")?
                {
                    contracts.insert(
                        name,
                        json!([
                            tool["description"],
                            tool["inputSchema"],
                            tool["outputSchema"],
                            tool["annotations"]
                        ]),
                    );
                }
                servers.insert(
                    server["name"]
                        .as_str()
                        .context("missing MCP server identity")?
                        .to_owned(),
                    json!([
                        server["pluginId"],
                        server["serverInfo"],
                        endpoint(&server["httpOrigin"]),
                        contracts
                    ]),
                );
            }
        }
        Ok(json!({"plugins":plugins,"skills":skills,"servers":servers}))
    }

    pub fn exited(&mut self) -> Result<bool> {
        Ok(self.child.try_wait()?.is_some())
    }
}
