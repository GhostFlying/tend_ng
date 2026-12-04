use super::Store;
use anyhow::{Context, Result, ensure};
use protocol::{AgentCategory, default_agent_categories};
use rusqlite::{Connection, OptionalExtension};
use std::path::Path;

pub(super) fn read(db: &Connection) -> Result<Vec<AgentCategory>> {
    let saved: Option<String> = db
        .query_row(
            "SELECT catalogue FROM agent_category_snapshot WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    saved.map_or_else(
        || Ok(default_agent_categories()),
        |raw| Ok(serde_json::from_str(&raw)?),
    )
}

pub(super) fn capabilities(db: &Connection) -> Result<Vec<protocol::Capability>> {
    let raw: Option<String> = db
        .query_row(
            "SELECT catalogue FROM agent_capability_snapshot WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    raw.map_or_else(
        || Ok(protocol::default_capabilities()),
        |s| Ok(serde_json::from_str(&s)?),
    )
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Declaration {
    Categories(Vec<AgentCategory>),
    Directory(Directory),
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Directory {
    #[serde(default)]
    categories: Vec<AgentCategory>,
    #[serde(default)]
    capabilities: Vec<protocol::Capability>,
}

fn update_capabilities(
    previous: Vec<protocol::Capability>,
    declared: Vec<protocol::Capability>,
) -> Result<Vec<protocol::Capability>> {
    let mut entries = std::collections::BTreeMap::new();
    for cap in declared {
        ensure!(
            protocol::valid_id(&cap.id)
                && !cap.description.trim().is_empty()
                && cap.description.len() <= 1024,
            "invalid capability declaration for {}",
            cap.id
        );
        ensure!(
            entries.insert(cap.id.clone(), cap).is_none(),
            "duplicate capability ID"
        );
    }
    for builtin in protocol::default_capabilities() {
        entries.entry(builtin.id.clone()).or_insert(builtin);
    }
    for mut old in previous {
        old.enabled = false;
        entries.entry(old.id.clone()).or_insert(old);
    }
    Ok(entries.into_values().collect())
}

#[derive(Debug)]
pub(crate) struct Unavailable(pub String);

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unavailable {}

fn update(
    previous: Vec<AgentCategory>,
    declared: Vec<AgentCategory>,
) -> Result<Vec<AgentCategory>> {
    let mut defaults = default_agent_categories();
    let mut unique = std::collections::HashSet::new();
    for entry in declared {
        ensure!(
            entry.valid_declaration(),
            "invalid Agent category declaration for {}",
            entry.id
        );
        ensure!(
            unique.insert(entry.id.clone()),
            "duplicate Agent category ID {}",
            entry.id
        );
        if let Some(old) = previous.iter().find(|old| old.id == entry.id) {
            ensure!(
                old.same_identity(&entry),
                "cannot change role or scope of Agent category {}; use a new ID",
                entry.id
            );
        }
        if let Some(builtin) = defaults.iter_mut().find(|old| old.id == entry.id) {
            ensure!(
                builtin.same_identity(&entry),
                "reserved Agent category {}",
                entry.id
            );
            *builtin = entry;
        } else {
            defaults.push(entry);
        }
    }
    for mut old in previous {
        if !defaults.iter().any(|entry| entry.id == old.id) {
            // Retain tombstones so that removing and readding an ID cannot
            // change the meaning of a pending or offline dispatch.
            old.enabled = false;
            defaults.push(old);
        }
    }
    defaults.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(defaults)
}

impl Store {
    pub fn selection_directory(&self) -> Result<(Vec<AgentCategory>, Vec<protocol::Capability>)> {
        let snapshot = self.db.unchecked_transaction()?;
        Ok((read(&snapshot)?, capabilities(&snapshot)?))
    }

    pub fn capabilities(&self) -> Result<Vec<protocol::Capability>> {
        capabilities(&self.db)
    }

    pub fn agent_categories(&self) -> Result<Vec<AgentCategory>> {
        read(&self.db)
    }

    /// A replay of this input sees the same decision context. Admission still
    /// checks the deployment's effective catalogue when it creates a Task.
    pub fn router_category_choices(&self, seq: i64) -> Result<String> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        if let Some(choices) = self
            .db
            .query_row(
                "SELECT choices FROM router_category_choices WHERE input_seq = ?1",
                [seq],
                |row| row.get(0),
            )
            .optional()?
        {
            return Ok(choices);
        }
        let choices =
            protocol::selection_choices(&self.agent_categories()?, self.capabilities()?, true)
                .to_string();
        let saved = tx.query_row(
            "INSERT INTO router_category_choices VALUES (?1, ?2)
             ON CONFLICT(input_seq) DO UPDATE SET choices = router_category_choices.choices
             RETURNING choices",
            rusqlite::params![seq, choices],
            |row| row.get(0),
        )?;
        tx.commit()?;
        Ok(saved)
    }

    pub fn has_saved_category_snapshot(&self) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM agent_category_snapshot) OR EXISTS(SELECT 1 FROM agent_capability_snapshot)",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn refresh_agent_categories(&mut self, path: &Path, optional: bool) -> Result<()> {
        let file = match std::fs::File::open(path) {
            Err(error) if optional && error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            result => {
                result.with_context(|| format!("open category configuration {}", path.display()))?
            }
        };
        let declaration: Declaration =
            serde_json::from_reader(file).context("parse category configuration")?;
        let (declared, caps) = match declaration {
            Declaration::Categories(categories) => (categories, Vec::new()),
            Declaration::Directory(entries) => (entries.categories, entries.capabilities),
        };
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let previous_caps = capabilities(&tx)?;
        let next_caps = update_capabilities(previous_caps.clone(), caps)?;
        let previous = read(&tx)?;
        let next = update(previous.clone(), declared)?;
        if next_caps != previous_caps {
            tx.execute("INSERT INTO agent_capability_snapshot VALUES (1,?1) ON CONFLICT(singleton) DO UPDATE SET catalogue=excluded.catalogue", [serde_json::to_string(&next_caps)?])?;
        }
        if next != previous {
            tx.execute(
                "INSERT INTO agent_category_snapshot VALUES (1, ?1)
                 ON CONFLICT(singleton) DO UPDATE SET catalogue = excluded.catalogue",
                [serde_json::to_string(&next)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::AgentRole;

    #[test]
    fn category_identity_survives_removal() -> Result<()> {
        let entry = AgentCategory {
            id: "lab-work".into(),
            display_name: "Lab work".into(),
            description: "Lab tasks".into(),
            role: AgentRole::Work,
            top_level: true,
            delegated: false,
            enabled: true,
        };
        let current = update(default_agent_categories(), vec![entry.clone()])?;
        let removed = update(current, vec![])?;
        assert!(
            !removed
                .iter()
                .find(|category| category.id == entry.id)
                .unwrap()
                .enabled
        );
        assert!(
            update(
                removed.clone(),
                vec![AgentCategory {
                    role: AgentRole::Coordinator,
                    ..entry.clone()
                }]
            )
            .is_err()
        );
        assert!(update(removed.clone(), vec![entry.clone(), entry.clone()]).is_err());
        assert!(update(removed, vec![entry]).is_ok());
        Ok(())
    }
}
