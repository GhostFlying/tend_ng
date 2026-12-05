//! A Router process resolves its launch configuration once. The same parameters
//! that identify a compatible native thread are sent when starting its replacement.
use super::*;
use sha2::Digest;
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;

pub type ConfigFiles = BTreeMap<PathBuf, Vec<u8>>;

fn read_source(path: &Path, pinned: Option<&ConfigFiles>) -> std::io::Result<Vec<u8>> {
    match pinned.and_then(|files| files.get(path)) {
        Some(bytes) => Ok(bytes.clone()),
        None => std::fs::read(path),
    }
}
use url::{Host, Url};

#[derive(Clone)]
pub struct RouterSession {
    pub(super) start: Value,
    pub effort: Option<String>,
    pub identity: Value,
    pub store_identity: Value,
    pub config_layers: ConfigFiles,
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

fn credential_names(defaults: &[&str], setting: &str) -> BTreeSet<String> {
    let configured = std::env::var(setting).unwrap_or_default();
    defaults
        .iter()
        .copied()
        .chain(configured.split(','))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

// Authentication fields and volatile loopback transport ports are not identities.
fn endpoint(value: &Value) -> Option<Value> {
    let url = Url::parse(value.as_str()?).ok()?;
    let host = url.host_str()?;
    let local = match url.host()? {
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
        Host::Domain(name) => name.eq_ignore_ascii_case("localhost"),
    };
    let credentials = credential_names(
        &[
            "key",
            "api_key",
            "api-key",
            "access_token",
            "token",
            "signature",
            "sig",
            "password",
            "x-amz-signature",
            "x-amz-credential",
            "x-amz-security-token",
            "x-amz-date",
            "x-amz-expires",
        ],
        "TEND_ROUTER_CREDENTIAL_QUERY_PARAMS",
    );
    let mut routing: Vec<_> = url
        .query_pairs()
        .filter(|(name, _)| !credentials.contains(&name.to_ascii_lowercase()))
        .collect();
    routing.sort();
    Some(json!([
        url.scheme(),
        host,
        (!local).then(|| url.port()).flatten(),
        url.path().trim_end_matches('/'),
        routing
    ]))
}

impl RouterSession {
    pub fn same_launch(&self, other: &Self) -> bool {
        self.start == other.start && self.identity == other.identity
    }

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
        pinned: Option<&ConfigFiles>,
    ) -> Result<RouterSession> {
        let response = self.call("config/read", json!({"includeLayers":true,"cwd":cwd}))?;
        let config = &response["config"];
        ensure!(
            config.is_object(),
            "Router App Server did not return its effective config"
        );
        let mut config_layers = std::collections::BTreeMap::new();
        for layer in response["layers"].as_array().into_iter().flatten() {
            let source = &layer["name"];
            let path = source["file"].as_str().map(PathBuf::from).or_else(|| {
                source["dotCodexFolder"]
                    .as_str()
                    .map(|p| Path::new(p).join("config.toml"))
            });
            if let Some(path) = path
                && path.is_absolute()
                && layer["disabledReason"].is_null()
            {
                match read_source(&path, pinned) {
                    Ok(bytes) => {
                        config_layers.insert(path, bytes);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e).context("read native Router configuration layer"),
                }
            }
        }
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
            let path = cwd.join(path);
            let bytes = read_source(&path, pinned).context("read Router base instructions")?;
            start["baseInstructions"] = json!(std::str::from_utf8(&bytes)?);
            config_layers.insert(path, bytes);
        } else if let Some(base) = config["instructions"].as_str() {
            start["baseInstructions"] = json!(base);
        }
        let provider = config["model_provider"].as_str().unwrap_or("openai");
        start["modelProvider"] = json!(provider);
        let settings = &config["model_providers"][provider];
        let url = endpoint(&settings["base_url"]).or_else(|| {
            if provider == "openai" {
                endpoint(&config["openai_base_url"])
            } else {
                None
            }
        });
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
        let capabilities =
            self.router_capabilities(config, cwd, &home.path, pinned, &mut config_layers)?;
        // Forward effective policy on both start and resume. Restricted processes
        // already have server-enforced overrides in their start parameters.
        // config/read includes null placeholders for unset native feature tables.
        // thread/start accepts only configured TOML values. Keep restricted overrides.
        if let Some(features) = config["features"].as_object() {
            for (name, value) in features {
                if !value.is_null() && start["config"]["features"][name].is_null() {
                    start["config"]["features"][name] = value.clone();
                }
            }
        }
        for key in [
            "enabled",
            "max_concurrent_threads_per_session",
            "max_depth",
            "default_subagent_model",
            "default_subagent_reasoning_effort",
        ] {
            if !config["agents"][key].is_null() && start["config"]["agents"][key].is_null() {
                start["config"]["agents"][key] = config["agents"][key].clone();
            }
        }
        for key in [
            "web_search",
            "include_permissions_instructions",
            "include_apps_instructions",
            "include_environment_context",
            "include_environment_context_time",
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
        // The effective transport URL goes only to the native process. Its
        // userinfo and query string never enter the compatibility identity.
        let mut normalized = start.clone();
        if let Some(base) = settings["base_url"].as_str() {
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
        // The provider consumes its request headers from the accepted configuration.
        // Keep actual transport values in memory, and only compare public routing
        // selectors. Tokens, cookies and opaque vendor credentials are never
        // included in the persistent compatibility digest.
        let credentials = credential_names(
            &[
                "authorization",
                "proxy-authorization",
                "cookie",
                "api-key",
                "x-api-key",
                "x-auth-token",
                "x-goog-api-key",
                "ocp-apim-subscription-key",
            ],
            "TEND_ROUTER_CREDENTIAL_HEADERS",
        );
        let mut routes = std::collections::BTreeMap::new();
        let route_variables: BTreeSet<&str> = settings["env_http_headers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(name, _)| !credentials.contains(&name.to_ascii_lowercase()))
            .map(|(_, value)| value.as_str().context("invalid Router routing variable"))
            .collect::<Result<_>>()?;
        let writer_env = if route_variables.is_empty() {
            BTreeMap::new()
        } else {
            self.router_routing_variables(&route_variables)?
        };
        for field in ["http_headers", "env_http_headers"] {
            if let Some(headers) = settings[field].as_object() {
                start["config"]["model_providers"][provider][field] = json!(headers);
                // Codex inserts this table into a case-insensitive HTTP HeaderMap
                // in unspecified order. Every alias must select the same value.
                let mut aliases = BTreeMap::new();
                for (name, value) in headers {
                    let name = name.to_ascii_lowercase();
                    ensure!(
                        aliases
                            .insert(name.clone(), value)
                            .is_none_or(|old| old == value),
                        "conflicting case-insensitive header names in provider {field}"
                    );
                    if credentials.contains(&name) {
                        continue;
                    }
                    let value = value.as_str().and_then(|value| {
                        if field == "env_http_headers" {
                            writer_env
                                .get(value)
                                .map(String::as_str)
                                .filter(|v| !v.trim().is_empty())
                        } else {
                            Some(value)
                        }
                    });
                    // Native HeaderMap first inserts valid static fields, then only
                    // replaces them when the environment supplies a valid value.
                    if let Some(value) =
                        value.filter(|v| v.bytes().all(|b| b == b'\t' || (b >= 32 && b != 127)))
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                        && !name.is_empty()
                    {
                        let digest = format!(
                            "{:x}",
                            sha2::Sha256::digest(json!(value).to_string().as_bytes())
                        );
                        routes.insert(name, digest);
                    }
                }
            }
        }
        if provider == "openai"
            && let Some(base) = config["openai_base_url"].as_str()
        {
            start["config"]["openai_base_url"] = json!(base);
            normalized["config"]["openai_base_url"] = endpoint(&json!(base)).unwrap_or(Value::Null);
        }
        // A replacement process can only serve a retained snapshot when the
        // provider it resolves still has the same routing and account identity.
        let provider_identity = json!([
            provider,
            url,
            settings["wire_api"],
            settings["env_key"],
            routes,
            account
        ]);
        let identity = json!({
            "protocol":"codex-app-server", "harness":self.harness, "launcher":launcher,
            "workspace":directory(cwd)?, "home":home,
            "storage":[config["sqlite_home"],config["experimental_thread_store"],endpoint(&config["experimental_thread_store_endpoint"])],
            "provider":provider_identity,
            "capabilities":capabilities,
            "start":normalized, "effort":effort
        });
        Ok(RouterSession {
            start,
            effort,
            identity,
            store_identity,
            config_layers,
            home,
        })
    }

    // Ask the process serving the native connection to identify itself. A launcher
    // may exec the writer, or remain as its parent with a different environment.
    // Only explicitly non-credential routing variables are used by the caller.
    #[cfg(target_os = "linux")]
    fn router_routing_variables(
        &mut self,
        names: &BTreeSet<&str>,
    ) -> Result<BTreeMap<String, String>> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let response = self.call("fs/readFile", json!({"path":"/proc/self/stat"}))?;
        let stat = STANDARD.decode(
            response["dataBase64"]
                .as_str()
                .context("missing Router process identity")?,
        )?;
        let reported = std::str::from_utf8(&stat)?;
        let pid: u32 = reported
            .split_once(' ')
            .context("invalid Router process identity")?
            .0
            .parse()?;
        use std::io::{BufRead, BufReader};
        use std::os::fd::AsRawFd;
        let directory = std::fs::File::open(format!("/proc/{pid}"))?;
        let proc_dir = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
        let current = std::fs::read_to_string(proc_dir.join("stat"))?;
        fn start_ticks(stat: &str) -> Result<&str> {
            stat.rsplit_once(')')
                .and_then(|(_, fields)| fields.split_whitespace().nth(19))
                .context("missing Router process creation time")
        }
        ensure!(
            start_ticks(&current)? == start_ticks(reported)?,
            "native Router process changed"
        );
        let root = self.process_identity()?;
        let mut ancestor = pid;
        while ancestor != root.pid {
            ensure!(ancestor > 1, "Router process is outside its launcher");
            let stat = std::fs::read_to_string(format!("/proc/{ancestor}/stat"))?;
            ancestor = stat
                .rsplit_once(')')
                .and_then(|(_, s)| s.split_whitespace().nth(1))
                .context("missing Router process parent")?
                .parse()?;
        }
        let file = std::fs::File::open(proc_dir.join("environ"))
            .context("read native Router routing environment")?;
        let mut routes = BTreeMap::new();
        for entry in BufReader::new(file).split(0) {
            let entry = entry?;
            if let Some(sep) = entry.iter().position(|b| *b == b'=')
                && let Ok(name) = std::str::from_utf8(&entry[..sep])
                && names.contains(name)
                && let Ok(value) = std::str::from_utf8(&entry[sep + 1..])
            {
                routes.insert(name.to_owned(), value.to_owned());
            }
        }
        ensure!(
            !root.is_stopped()?,
            "Router launcher exited during configuration capture"
        );
        Ok(routes)
    }

    #[cfg(not(target_os = "linux"))]
    fn router_routing_variables(&mut self, _: &BTreeSet<&str>) -> Result<BTreeMap<String, String>> {
        anyhow::bail!(
            "native Router cannot verify an environment-backed routing header on this platform"
        )
    }

    pub fn select_prepared_router_thread(&mut self, id: &str, rollout: Option<PathBuf>) {
        self.work_rollout = rollout.map(|p| (id.to_owned(), p));
        self.rollout_fresh = true;
    }

    pub fn start_router_session(&mut self, session: &RouterSession) -> Result<String> {
        let (thread, actual) = self.start_prepared(session.start.clone())?;
        ensure!(
            actual.as_deref().is_none_or(|m| Some(m) == session.model()),
            "native Router started a different model"
        );
        Ok(thread)
    }

    /// Read the launcher-specific catalogue without opening a thread or running a turn.
    pub fn work_model_catalog(command: &mut Command) -> Result<Vec<Value>> {
        let mut client = Self::connect_inner(command, Some(Duration::from_secs(5)))?;
        client.router_catalog("model/list", json!({"limit":100,"includeHidden":true}))
    }

    pub fn confirmed_work_effort(&self, model: &str) -> Result<Option<&str>> {
        let (actual, effort) = self
            .work_settings
            .as_ref()
            .context("native thread did not confirm the Task model")?;
        ensure!(
            actual == model,
            "native thread selected {actual}, expected registered model {model}"
        );
        Ok(effort.as_deref())
    }

    /// Resolve a missing named default only on the actual work process and workspace.
    pub fn work_default_effort(&mut self, cwd: &Path, model: &str) -> Result<String> {
        if let Some(effort) = self.confirmed_work_effort(model)? {
            return Ok(effort.to_owned());
        }
        let response = self.call("config/read", json!({"includeLayers":false,"cwd":cwd}))?;
        if let Some(effort) = response["config"]["model_reasoning_effort"].as_str() {
            return Ok(effort.to_owned());
        }
        self.router_catalog("model/list", json!({"limit":100,"includeHidden":true}))?.iter()
            .find(|row| row["model"] == model)
            .and_then(|row| row["defaultReasoningEffort"].as_str()).map(str::to_owned)
            .context("cannot confirm this model's default reasoning effort in the Task workspace; configure the named Agent's effort")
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

    fn router_capabilities(
        &mut self,
        config: &Value,
        cwd: &Path,
        home: &Path,
        pinned: Option<&ConfigFiles>,
        files: &mut ConfigFiles,
    ) -> Result<Value> {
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
                        let path = Path::new(path);
                        let body =
                            read_source(path, pinned).context("read enabled Router skill")?;
                        let hash = format!("{:x}", sha2::Sha256::digest(&body));
                        if path.starts_with(home) || path.starts_with(cwd) {
                            files.insert(path.to_owned(), body);
                        }
                        let key = serde_json::to_string(&(
                            &skill["scope"],
                            &skill["pluginId"],
                            &skill["name"],
                        ))?;
                        skills.insert(key, hash);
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
