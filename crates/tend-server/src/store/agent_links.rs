use anyhow::Result;
use protocol::{AgentDefinitionLink, Placement, valid_id};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};

pub(super) fn assignment(db: &Connection, id: &str) -> Result<Option<Placement>> {
    let evidence = db
        .prepare_cached(
            "SELECT runner_id, json_extract(contract, '$.placement')
             FROM runner_assignments WHERE id = ?1 AND state = 'accepted'",
        )?
        .query_row([id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .optional()?;
    let Some((runner, Some(raw))) = evidence else {
        return Ok(None);
    };
    // Older records may retain an author without a full original placement.
    Ok(serde_json::from_str::<Placement>(&raw).ok().filter(|p| {
        p.assignment_id == id
            && p.runner_id == runner
            && valid_id(&p.runner_id)
            && valid_id(&p.host_id)
            && valid_id(&p.agent.id)
            && !p.agent.category.is_empty()
            && !p.agent.revision.is_empty()
    }))
}

pub(super) struct Definitions<'a> {
    db: &'a Connection,
    // Bounded by the distinct assignments and Runners on this response page.
    links: HashMap<String, Option<AgentDefinitionLink>>,
    runners: HashMap<String, Option<(String, HashSet<String>)>>,
}

impl<'a> Definitions<'a> {
    pub(super) fn new(db: &'a Connection) -> Self {
        Self {
            db,
            links: HashMap::new(),
            runners: HashMap::new(),
        }
    }

    pub(super) fn link(
        &mut self,
        assignment_id: Option<&str>,
        author: &str,
    ) -> Result<Option<AgentDefinitionLink>> {
        let Some(id) = assignment_id else {
            return Ok(None);
        };
        if !self.links.contains_key(id) {
            let link = match assignment(self.db, id)? {
                Some(p) if self.has_definition(&p)? => Some(AgentDefinitionLink::Runner {
                    runner_id: p.runner_id,
                    agent_id: p.agent.id,
                    assignment_id: p.assignment_id,
                }),
                _ => None,
            };
            self.links.insert(id.to_owned(), link);
        }
        Ok(self.links[id].as_ref().filter(|link| {
            matches!(link, AgentDefinitionLink::Runner { agent_id, .. } if agent_id == author)
        }).cloned())
    }

    fn has_definition(&mut self, placement: &Placement) -> Result<bool> {
        let runner = &placement.runner_id;
        if !self.runners.contains_key(runner) {
            let roster = self
                .db
                .prepare_cached(
                    "SELECT r.host_id, json_extract(r.profile, '$.runner_id'),
                        json_extract(r.profile, '$.host_id'), json_extract(r.profile, '$.agents')
                 FROM runners r LEFT JOIN runner_replacements p ON p.predecessor = r.id
                 WHERE r.id = ?1 AND p.retired_at IS NULL",
                )?
                .query_row([runner], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })
                .optional()?;
            let valid = roster.and_then(|(host, profile_runner, profile_host, agents)| {
                if profile_runner.as_ref() != Some(runner) || profile_host.as_ref() != Some(&host) {
                    return None;
                }
                let agents: Vec<protocol::AgentProfile> = serde_json::from_str(&agents?).ok()?;
                let mut unique = HashSet::new();
                let mut duplicates = HashSet::new();
                for agent in agents {
                    if !unique.insert(agent.id.clone()) {
                        duplicates.insert(agent.id);
                    }
                }
                unique.retain(|id| !duplicates.contains(id));
                Some((host, unique))
            });
            self.runners.insert(runner.to_owned(), valid);
        }
        Ok(self.runners[runner].as_ref().is_some_and(|(host, ids)| {
            host == &placement.host_id && ids.contains(&placement.agent.id)
        }))
    }
}
