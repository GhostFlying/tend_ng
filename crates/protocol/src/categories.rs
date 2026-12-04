use serde::{Deserialize, Serialize};
use std::{
    env, io,
    num::NonZeroU64,
    time::{Duration, Instant},
};

/// Deployment configuration is initially read at startup; subsequent reads
/// have their own cadence regardless of scheduling or heartbeat frequency.
pub struct AgentConfigReload {
    checked_at: Instant,
    interval: Duration,
}

impl AgentConfigReload {
    pub fn from_env() -> io::Result<Self> {
        const KEY: &str = "TEND_AGENT_CONFIG_RELOAD_SECONDS";
        let seconds = match env::var_os(KEY) {
            None => 60,
            Some(value) => value
                .to_str()
                .and_then(|s| s.parse::<NonZeroU64>().ok())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{KEY} must be a positive integer"),
                    )
                })?
                .get(),
        };
        Ok(Self {
            checked_at: Instant::now(),
            interval: Duration::from_secs(seconds),
        })
    }

    pub fn due(&mut self, now: Instant) -> bool {
        if now.duration_since(self.checked_at) < self.interval {
            return false;
        }
        self.checked_at = now;
        true
    }
}

pub const AGENT_CATEGORIES_PATH: &str = "/api/v1/agent-categories";

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    Coordinator,
    Work,
    Review,
    Router,
    Feishu,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentCategory {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub role: AgentRole,
    #[serde(default)]
    pub top_level: bool,
    #[serde(default)]
    pub delegated: bool,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

impl AgentCategory {
    pub fn valid_declaration(&self) -> bool {
        valid_category_id(&self.id)
            && !self.display_name.trim().is_empty()
            && self.display_name.len() <= 128
            && !self.description.trim().is_empty()
            && self.description.len() <= 1024
            && (self.top_level || self.delegated)
            && match self.role {
                AgentRole::Coordinator => !self.delegated,
                AgentRole::Work => true,
                AgentRole::Review => !self.top_level,
                AgentRole::Router | AgentRole::Feishu => false,
            }
    }

    pub fn same_identity(&self, other: &Self) -> bool {
        self.id == other.id
            && self.role == other.role
            && self.top_level == other.top_level
            && self.delegated == other.delegated
    }

    pub fn dispatchable(&self, top_level: bool) -> bool {
        self.enabled
            && if top_level {
                self.top_level
            } else {
                self.delegated
            }
    }
}

pub fn valid_category_id(id: &str) -> bool {
    crate::valid_id(id)
}

/// Only descriptions of selectable categories, not runner or Agent identities.
pub fn category_choices(categories: &[AgentCategory], top_level: bool) -> serde_json::Value {
    serde_json::Value::Array(
        categories
            .iter()
            .filter(|entry| entry.dispatchable(top_level))
            // Independent review has a separate Owner action and lifecycle.
            .filter(|entry| top_level || entry.role == AgentRole::Work)
            .map(|entry| {
                serde_json::json!({
                    "id": entry.id,
                    "description": entry.description.split_whitespace().collect::<Vec<_>>().join(" "),
                })
            })
            .collect(),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Capability {
    pub id: String,
    pub description: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
}

pub fn default_capabilities() -> Vec<Capability> {
    vec![Capability {
        id: "image_gen".into(),
        description: "Native image generation".into(),
        enabled: true,
    }]
}

#[derive(Debug, Serialize)]
pub struct SelectionError {
    pub code: &'static str,
    pub error: String,
}

impl SelectionError {
    pub fn no_match(category: &str) -> Self {
        Self {
            code: "no_matching_configuration",
            error: format!(
                "No registered configuration matches category {category} and all requested repositories, capabilities and pins"
            ),
        }
    }
}

impl std::fmt::Display for SelectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.error)
    }
}

impl std::error::Error for SelectionError {}

pub fn check_capabilities(
    directory: &[Capability],
    required: &[String],
) -> Result<(), SelectionError> {
    for id in required {
        match directory.iter().find(|entry| entry.id == *id) {
            None => {
                return Err(SelectionError {
                    code: "unknown_capability",
                    error: format!("Unknown capability {id}"),
                });
            }
            Some(entry) if !entry.enabled => {
                return Err(SelectionError {
                    code: "disabled_capability",
                    error: format!("Capability {id} is disabled"),
                });
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn selection_choices(
    categories: &[AgentCategory],
    capabilities: Vec<Capability>,
    top_level: bool,
) -> serde_json::Value {
    serde_json::json!({
        "categories": category_choices(categories, top_level),
        "enabled_capabilities": capabilities.into_iter().filter(|c| c.enabled).collect::<Vec<_>>(),
    })
}

pub const CAPABILITY_GUIDANCE: &str = "Use required_capabilities only for indispensable tools from enabled_capabilities. Technical keywords, skills, languages and acceptance criteria belong in the objective. After rejection correct your own selections in this turn and preserve every explicit user requirement.";

pub const CATEGORY_CHOICE_GUIDANCE: &str = "Choose by the actual work in the original delegation, not by a target category mix. Use only the category IDs and descriptions provided for this decision. Their descriptions define deployment-specific scope and fit, so do not assume any other category or tier exists. Explain any concrete difficulty that supports the chosen category in the objective. No directory lookup is needed just to discover an ID; use candidate lookup only for current availability or a named configuration.";

pub fn valid_additional_work_reason(reason: &str) -> bool {
    !reason.trim().is_empty() && reason.len() <= 2048
}

pub fn legacy_agent_role(id: &str) -> Option<AgentRole> {
    Some(match id {
        "issue-router" => AgentRole::Coordinator,
        "implementation" | "implementation-economy" | "investigation" => AgentRole::Work,
        "review" => AgentRole::Review,
        _ => return None,
    })
}

pub fn default_agent_categories() -> Vec<AgentCategory> {
    use AgentRole::*;
    [
        (
            "issue-router",
            "Issue coordination",
            "Coordinate multiple independent deliveries as the top-level Owner.",
            Coordinator,
            true,
            false,
        ),
        (
            "implementation",
            "Implementation",
            "Own a regular implementation or other directly deliverable change that does not match a more specific implementation description.",
            Work,
            true,
            true,
        ),
        (
            "implementation-economy",
            "Economy implementation",
            "Small, clear implementations with straightforward acceptance, especially when an existing pattern can be reused and the location, approach and acceptance check are clear.",
            Work,
            true,
            true,
        ),
        (
            "investigation",
            "Investigation",
            "Investigate and report evidence without unrequested changes.",
            Work,
            true,
            true,
        ),
        (
            "review",
            "Independent review",
            "Review a specific candidate or delegated scope.",
            Review,
            false,
            true,
        ),
        (
            "router",
            "Main Chat Router",
            "Server-local Main Chat routing. Not a Runner assignment.",
            Router,
            false,
            false,
        ),
        (
            "feishu-router",
            "Feishu assessment",
            "Server-local optional Feishu assessment. Not a Runner assignment.",
            Feishu,
            false,
            false,
        ),
    ]
    .into_iter()
    .map(
        |(id, display_name, description, role, top_level, delegated)| AgentCategory {
            id: id.into(),
            display_name: display_name.into(),
            description: description.into(),
            role,
            top_level,
            delegated,
            enabled: true,
        },
    )
    .collect()
}

pub fn check_agent_category<'a>(
    categories: &'a [AgentCategory],
    id: &str,
    top_level: Option<bool>,
) -> Result<&'a AgentCategory, String> {
    let category = admitted_agent_category(categories, id, top_level)?;
    if !category.enabled {
        return Err(format!("Agent category {id} is disabled"));
    }
    Ok(category)
}

/// Role and scope are immutable. Existing Tasks retain them across catalogue edits.
pub fn admitted_agent_category<'a>(
    categories: &'a [AgentCategory],
    id: &str,
    top_level: Option<bool>,
) -> Result<&'a AgentCategory, String> {
    let category = categories
        .iter()
        .find(|category| category.id == id)
        .ok_or_else(|| format!("Unknown Agent category {id}"))?;
    if !category.top_level && !category.delegated {
        return Err(format!(
            "Agent category {id} runs on the Server and cannot be assigned to a Runner"
        ));
    }
    if let Some(top_level) = top_level
        && !(if top_level {
            category.top_level
        } else {
            category.delegated
        })
    {
        let scope = if top_level {
            "top-level dispatch"
        } else {
            "delegation"
        };
        return Err(format!("Agent category {id} does not allow {scope}"));
    }
    Ok(category)
}

#[cfg(test)]
mod reload_tests {
    use super::*;

    #[test]
    fn scheduling_ticks_and_heartbeats_do_not_trigger_early_file_reads() {
        let start = Instant::now();
        let interval = Duration::from_secs(60);
        let mut reload = AgentConfigReload {
            checked_at: start,
            interval,
        };
        assert!(!reload.due(start));
        assert!(!reload.due(start + Duration::from_millis(59_999)));
        assert!(reload.due(start + interval));
        // A delayed cycle performs one refresh and starts a fresh interval.
        let late = start + interval * 4;
        assert!(reload.due(late));
        assert!(!reload.due(late));
        assert!(!reload.due(late + Duration::from_secs(59)));
    }
}

#[cfg(test)]
mod choice_tests {
    use super::*;

    fn work(
        id: &str,
        description: &str,
        top_level: bool,
        delegated: bool,
        enabled: bool,
    ) -> AgentCategory {
        AgentCategory {
            id: id.into(),
            display_name: id.into(),
            description: description.into(),
            role: AgentRole::Work,
            top_level,
            delegated,
            enabled,
        }
    }

    fn by_id(choices: &serde_json::Value) -> std::collections::HashMap<String, String> {
        choices
            .as_array()
            .expect("category choices")
            .iter()
            .map(|entry| {
                (
                    entry["id"].as_str().expect("category ID").to_owned(),
                    entry["description"]
                        .as_str()
                        .expect("category description")
                        .to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn choices_follow_scope_and_keep_deployment_descriptions() {
        let categories = vec![
            work("custom-top", "Top-level custom work.", true, false, true),
            work(
                "shared-work",
                "Both top-level and delegated work.",
                true,
                true,
                true,
            ),
            work(
                "delegated-only",
                "Delegated custom work.",
                false,
                true,
                true,
            ),
            work("disabled-work", "Disabled work.", true, true, false),
        ];

        let top = by_id(&category_choices(&categories, true));
        assert_eq!(
            top.keys()
                .cloned()
                .collect::<std::collections::HashSet<_>>(),
            ["custom-top", "shared-work"]
                .into_iter()
                .map(str::to_owned)
                .collect()
        );
        assert_eq!(top["custom-top"], "Top-level custom work.");

        let delegated = by_id(&category_choices(&categories, false));
        assert_eq!(
            delegated
                .keys()
                .cloned()
                .collect::<std::collections::HashSet<_>>(),
            ["shared-work", "delegated-only"]
                .into_iter()
                .map(str::to_owned)
                .collect()
        );
        assert_eq!(delegated["delegated-only"], "Delegated custom work.");
    }

    #[test]
    fn public_guidance_does_not_assume_named_tiers() {
        let guidance = CATEGORY_CHOICE_GUIDANCE.to_ascii_lowercase();
        assert!(guidance.contains("original delegation"));
        assert!(guidance.contains("provided for this decision"));
        assert!(!guidance.contains("economy"));
        assert!(!guidance.contains("complex"));
        assert!(!guidance.contains("regular implementation"));
    }

    #[test]
    fn default_category_descriptions_explain_their_scope() {
        let categories = default_agent_categories();
        let implementation = categories
            .iter()
            .find(|entry| entry.id == "implementation")
            .expect("default implementation category");
        assert!(
            implementation
                .description
                .contains("more specific implementation")
        );

        let economy = categories
            .iter()
            .find(|entry| entry.id == "implementation-economy")
            .expect("default economy category");
        assert!(economy.description.contains("existing pattern"));
        assert!(
            economy
                .description
                .contains("location, approach and acceptance")
        );
    }
}
