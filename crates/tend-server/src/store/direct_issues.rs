use super::{Store, work};
use anyhow::Result;
use protocol::{CreateIssue, CreateIssueReceipt, DispatchIssue};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::HashSet;

const ORIGIN_PREFIX: &str = "issue-origin-";

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE direct_issue_admissions (
            operation_id TEXT PRIMARY KEY,
            issue_id TEXT NOT NULL UNIQUE REFERENCES issues(id),
            source_seq INTEGER NOT NULL UNIQUE REFERENCES chat_messages(seq),
            dispatch_id TEXT NOT NULL UNIQUE,
            task_id TEXT UNIQUE REFERENCES tasks(id),
            request TEXT NOT NULL,
            recorded INTEGER NOT NULL,
            normalized TEXT NOT NULL,
            receipt TEXT NOT NULL
        );
        CREATE VIEW issue_admissions(operation_id, issue_id, task_id, request, recorded) AS
            SELECT operation_id, issue_id, task_id, request, recorded FROM router_dispatches
            UNION ALL
            SELECT dispatch_id, issue_id, task_id, request, recorded FROM direct_issue_admissions;",
    )?;
    Ok(())
}

pub(crate) enum Admission {
    Created(CreateIssueReceipt),
    Invalid(String),
    Conflict,
}

impl Store {
    pub(crate) fn create_issue(&mut self, input: CreateIssue) -> Result<Admission> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = Self::create_issue_in_tx(&tx, input)?;
        if matches!(result, Admission::Created(_)) {
            super::board::commit(tx)?;
        }
        Ok(result)
    }

    pub(super) fn create_issue_in_tx(
        tx: &Transaction<'_>,
        input: CreateIssue,
    ) -> Result<Admission> {
        Self::create_issue_with_source(tx, input, |_| Ok(()))
    }

    pub(super) fn create_issue_with_source(
        tx: &Transaction<'_>,
        mut input: CreateIssue,
        bind_source: impl FnOnce(&CreateIssueReceipt) -> Result<()>,
    ) -> Result<Admission> {
        if !protocol::valid_id(&input.operation_id) {
            return Ok(Admission::Invalid("invalid operation ID".into()));
        }
        input.prompt = input.prompt.trim().into();
        if input.prompt.is_empty() {
            return Ok(Admission::Invalid(
                "a nonempty Issue prompt is required".into(),
            ));
        }
        let title = if let Some(title) = input.title.as_deref().filter(|t| !t.trim().is_empty()) {
            let Some(title) = protocol::normalize_issue_title(title) else {
                return Ok(Admission::Invalid("invalid Issue title".into()));
            };
            title.to_owned()
        } else {
            super::interactive_title(&input.prompt, "New Issue")
        };
        input.title = Some(title.clone());
        let mut seen = HashSet::new();
        input.repo_ids.retain(|id| seen.insert(id.clone()));

        let prior: Option<(String, String)> = tx
            .query_row(
                "SELECT normalized,receipt FROM direct_issue_admissions WHERE operation_id=?1",
                [&input.operation_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((normalized, receipt)) = prior {
            let mut receipt: CreateIssueReceipt = serde_json::from_str(&receipt)?;
            input
                .category
                .get_or_insert_with(|| receipt.category.clone());
            return Ok(if normalized == serde_json::to_string(&input)? {
                if input.create_feishu_group {
                    receipt.feishu_group =
                        Some(super::feishu_groups::status(tx, &receipt.issue_id, None)?);
                }
                if input.create_telegram_topic {
                    receipt.telegram_topic =
                        Some(super::telegram_topics::status(tx, &receipt.issue_id)?);
                }
                Admission::Created(receipt)
            } else {
                Admission::Conflict
            });
        }

        if input.create_feishu_group && !super::feishu_groups::enabled(tx)? {
            return Ok(Admission::Invalid(
                super::feishu_groups::Unavailable.to_string(),
            ));
        }
        if input.create_telegram_topic && !super::telegram_topics::enabled(tx)? {
            return Ok(Admission::Invalid(
                super::telegram_topics::UNAVAILABLE.into(),
            ));
        }
        let catalogue = super::categories::read(tx)?;
        if !input.requirements.valid() {
            return Ok(Admission::Invalid(
                "invalid model or reasoning effort".into(),
            ));
        }
        let work = DispatchIssue {
            requirements: input.requirements.clone(),
            title: title.clone(),
            objective: input.prompt.clone(),
            repo_ids: input.repo_ids.clone(),
            required_capabilities: vec![],
            base_refs: Default::default(),
            agent: None,
        };
        let category = match work::new_category(
            tx,
            &catalogue,
            input.category.as_deref(),
            input.record_only,
            &work,
        )? {
            Ok(entry) => entry,
            Err(reason) => return Ok(Admission::Invalid(reason)),
        };
        input.category = Some(category.id.clone());
        for id in &input.repo_ids {
            if !protocol::valid_id(id)
                || !tx
                    .prepare_cached(
                        "SELECT 1 FROM runners r JOIN json_each(r.profile,'$.repos') repo
                 WHERE repo.value=?1 AND NOT EXISTS(
                    SELECT 1 FROM runner_replacements p WHERE p.predecessor=r.id)",
                    )?
                    .exists([id])?
            {
                return Ok(Admission::Invalid(format!("unknown repository {id}")));
            }
        }

        if work.requirements.requested() && !input.record_only {
            super::runner::check_new_work(tx, &category.id, true, &work, None, None, None)?;
        }
        let issue_id = protocol::new_id();
        let dispatch_id = protocol::new_id();
        let source_id = protocol::new_id();
        let chat_id = format!("{ORIGIN_PREFIX}{issue_id}");
        tx.execute(
            "INSERT INTO chat_messages(id,chat_id,text) VALUES (?1,?2,?3)",
            params![source_id, chat_id, input.prompt],
        )?;
        let source_seq = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO issues(id,source_seq,title,objective) VALUES (?1,?2,?3,?4)",
            params![issue_id, source_seq, title, input.prompt],
        )?;
        tx.execute(
            "INSERT INTO issue_messages(id,issue_id,kind,author,text,source_message_id)
             VALUES (?1,?2,'user','user',?3,?1)",
            params![source_id, issue_id, input.prompt],
        )?;
        let dispatch = work::DispatchRequest {
            create_feishu_group: input.create_feishu_group,
            create_telegram_topic: input.create_telegram_topic,
            category: input.category.clone(),
            work,
        };
        let task_id = (!input.record_only).then(protocol::new_id);
        let feishu_group = input
            .create_feishu_group
            .then(|| super::feishu_realtime::request_group(tx, &issue_id, &input.operation_id))
            .transpose()?;
        let telegram_topic = input
            .create_telegram_topic
            .then(|| super::telegram_topics::request_topic(tx, &issue_id))
            .transpose()?;
        let receipt = CreateIssueReceipt {
            telegram_topic,
            feishu_group,
            short_number: tx.query_row(
                "SELECT number FROM issue_short_numbers WHERE issue_id=?1",
                [&issue_id],
                |r| r.get(0),
            )?,
            issue_id,
            title,
            category: category.id.clone(),
            repo_ids: input.repo_ids.clone(),
            recorded: input.record_only,
            task_id,
        };
        tx.execute(
            "INSERT INTO direct_issue_admissions
               (operation_id,issue_id,source_seq,dispatch_id,request,recorded,normalized,receipt)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                input.operation_id,
                receipt.issue_id,
                source_seq,
                dispatch_id,
                serde_json::to_string(&dispatch)?,
                input.record_only,
                serde_json::to_string(&input)?,
                serde_json::to_string(&receipt)?
            ],
        )?;
        bind_source(&receipt)?;
        if let Some(task) = &receipt.task_id {
            work::start_first_task(tx, &receipt.issue_id, &dispatch, task)?;
        }
        Ok(Admission::Created(receipt))
    }

    pub(crate) fn is_direct_origin(&self, chat: &str) -> Result<bool> {
        is_origin(&self.db, chat)
    }

    // Run the existing publication readiness/decision ledger for this private
    // origin, without a native Router turn or fabricated Router attempt.
    pub(crate) fn settle_direct_origin(&mut self, input: &super::Input, chat: &str) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(report) = &input.report_id {
            let message = protocol::new_id();
            tx.execute(
                "INSERT INTO chat_messages(id,chat_id,text,reply_to)
                 SELECT ?4,?2,summary,?3 FROM issue_reports WHERE id=?1",
                params![report, chat, input.message_id, message],
            )?;
            super::reports::attach(&tx, &message, input.seq)?;
        }
        if let Some(id) = &input.attention_id
            && let Some(attention) = super::attention::lookup(&tx, chat, id)?
            && attention.question_message_id.is_none()
            && attention.status.state == protocol::AttentionState::Pending
        {
            let question = attention
                .status
                .proposal
                .as_ref()
                .map_or(attention.request.question.as_str(), |p| p.question.as_str());
            super::attention::insert_question(&tx, id, chat, &input.message_id, question)?;
        }
        tx.execute(
            "UPDATE router_inputs SET outcome='completed' WHERE seq=?1 AND outcome IS NULL",
            [input.seq],
        )?;
        super::board::commit(tx)
    }
}

pub(super) fn is_origin(db: &Connection, chat: &str) -> Result<bool> {
    let Some(issue) = chat.strip_prefix(ORIGIN_PREFIX) else {
        return Ok(db
            .prepare_cached("SELECT 1 FROM issue_group_origins WHERE legacy_origin=?")?
            .exists([chat])?);
    };
    Ok(db
        .prepare_cached(
            "SELECT 1 FROM direct_issue_admissions d JOIN chat_messages m ON m.seq=d.source_seq
         WHERE d.issue_id=?1 AND m.chat_id=?2",
        )?
        .exists(params![issue, chat])?)
}

pub(super) fn record_failed_start(db: &Connection, run: &protocol::RunObservation) -> Result<bool> {
    use protocol::{RunPhase, StartupRetry};
    let RunPhase::Stopped { error, .. } = &run.phase else {
        return Ok(false);
    };
    let retry = match &run.startup_retry {
        None => "not reported by Runner".to_owned(),
        Some(StartupRetry::NotRetried) => "not retried".to_owned(),
        Some(StartupRetry::Retried { first_error }) => {
            format!("retried once\n\nFirst error\n\n{first_error}")
        }
        Some(StartupRetry::Interrupted { first_error }) => {
            format!("retry interrupted\n\nFirst error\n\n{first_error}")
        }
    };
    let id = format!("startup-failure-{}", run.run_id);
    let text = format!(
        "Runner startup failed before the model turn.\n\nRun `{}`\n\n{}\n\nFetch retry status: {}.",
        run.run_id,
        error.as_deref().unwrap_or("No cause reported."),
        retry,
    );
    let changed = db.execute(
        "INSERT INTO issue_messages(id,issue_id,kind,author,text,run_id)
         SELECT ?1,t.issue_id,'agent','Tend',?2,?3 FROM tasks t
         JOIN direct_issue_admissions d ON d.issue_id=t.issue_id WHERE t.id=?4
         ON CONFLICT(id) DO UPDATE SET text=excluded.text",
        params![id, text, run.run_id, run.task_id],
    )? != 0;
    if changed {
        // This is a local execution notice, not a public Agent message.
        for table in ["issue_group_outbox", "issue_review_deferred"] {
            db.execute(
                &format!("DELETE FROM {table} WHERE kind='message_post' AND source=?1"),
                [&id],
            )?;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn direct_admission_replays_a_saved_coordinator_after_retirement() -> Result<()> {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        let input = || {
            serde_json::from_value::<CreateIssue>(serde_json::json!({
                "operation_id":"record", "prompt":"Original request", "record_only":true
            }))
        };
        let Admission::Created(_) = store.create_issue(input()?)? else {
            panic!("expected recorded Issue");
        };
        // v119 normalized an omitted category to the selected ID in the receipt and request.
        store.db.execute(
            "UPDATE direct_issue_admissions SET
            normalized=json_set(normalized,'$.category','issue-router'),
            request=json_set(request,'$.category','issue-router'),
            receipt=json_set(receipt,'$.category','issue-router') WHERE operation_id='record'",
            [],
        )?;
        let saved: String =
            store
                .db
                .query_row("SELECT receipt FROM direct_issue_admissions", [], |r| {
                    r.get(0)
                })?;
        let Admission::Created(replay) = store.create_issue(input()?)? else {
            panic!("expected historical receipt");
        };
        assert_eq!(
            serde_json::to_value(replay)?,
            serde_json::from_str::<serde_json::Value>(&saved)?
        );
        Ok(())
    }

    #[test]
    fn receipt_survives_start_and_normalizes_title_and_prompt() -> Result<()> {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        let prompt = format!("讨论   {}\n只讨论。", "界".repeat(85));
        let input = |prompt: String, title: Option<String>| CreateIssue {
            operation_id: "record-direct".into(),
            prompt,
            title,
            category: None,
            repo_ids: vec![],
            record_only: true,
            create_feishu_group: false,
            requirements: Default::default(),
            create_telegram_topic: false,
        };
        let Admission::Created(recorded) =
            store.create_issue(input(format!("  \n {prompt}\n  "), Some(" ".into())))?
        else {
            panic!("direct admission");
        };
        assert_eq!(recorded.title, format!("讨论 {}", "界".repeat(77)));
        let detail = store.issue(&recorded.issue_id)?.unwrap();
        let protocol::IssueDetail::Recorded(detail) = detail else {
            panic!("expected backlog Issue");
        };
        assert_eq!(detail.work.objective, prompt);
        assert!(store.is_direct_origin(&detail.chat_id)?);
        assert!(
            !store
                .db
                .prepare("SELECT 1 FROM router_inputs")?
                .exists([])?
        );
        let messages = store.issue_messages(&recorded.issue_id, i64::MAX)?.unwrap();
        assert_eq!(messages.messages[0].id, detail.source_message_id);
        assert_eq!(messages.messages[0].text, prompt);
        store.register_full_fixture_runner(&recorded.category)?;
        store
            .start_recorded_issue(&recorded.issue_id, None)?
            .unwrap();
        let Admission::Created(replay) =
            store.create_issue(input(prompt, Some(recorded.title.clone())))?
        else {
            panic!("equivalent request must return original receipt");
        };
        assert_eq!(
            serde_json::to_value(replay)?,
            serde_json::to_value(recorded)?
        );
        assert!(matches!(
            store.create_issue(input("different".into(), None))?,
            Admission::Conflict
        ));
        Ok(())
    }

    #[test]
    fn default_category_follows_current_top_level_catalogue() -> Result<()> {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        let mut catalogue = protocol::default_agent_categories();
        let only_work = catalogue
            .iter()
            .find(|c| c.top_level && c.role == protocol::AgentRole::Work && c.id != "investigation")
            .unwrap()
            .id
            .clone();
        let choose = |store: &mut Store, catalogue: &[protocol::AgentCategory]| -> Result<String> {
            store.db.execute(
                "INSERT OR REPLACE INTO agent_category_snapshot VALUES(1,?1)",
                [serde_json::to_string(catalogue)?],
            )?;
            let Admission::Created(result) = store.create_issue(CreateIssue {
                operation_id: protocol::new_id(),
                prompt: "Let's discuss.".into(),
                title: None,
                category: None,
                repo_ids: vec![],
                record_only: true,
                create_feishu_group: false,
                requirements: Default::default(),
                create_telegram_topic: false,
            })?
            else {
                panic!("expected fallback");
            };
            Ok(result.category)
        };
        for category in &mut catalogue {
            category.enabled =
                matches!(category.id.as_str(), "issue-router") || category.id == only_work;
        }
        assert_eq!(choose(&mut store, &catalogue)?, only_work);
        catalogue
            .iter_mut()
            .find(|c| c.id == only_work)
            .unwrap()
            .enabled = false;
        assert!(
            work::new_category(
                &store.db,
                &catalogue,
                None,
                true,
                &DispatchIssue {
                    requirements: Default::default(),
                    title: "Discuss".into(),
                    objective: "Discuss".into(),
                    repo_ids: vec![],
                    required_capabilities: vec![],
                    base_refs: Default::default(),
                    agent: None
                }
            )?
            .is_err()
        );
        Ok(())
    }
}
