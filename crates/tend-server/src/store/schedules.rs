use super::{Store, board, work};
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use codex_app::ToolCall;
use croner::Cron;
use protocol::{ScheduleChange, ScheduleNotify};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::str::FromStr;

mod dispatch;
mod views;
pub(super) use views::summaries;
#[cfg(test)]
mod tests;

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("schedules.sql"))?;
    Ok(())
}

enum Calendar {
    Once(i64),
    Cron(Cron, Tz),
}

impl Calendar {
    fn parse(rule: &str, timezone: &str) -> Result<Self> {
        let tz = timezone.parse::<Tz>()?;
        if let Ok(date) = DateTime::parse_from_rfc3339(rule) {
            return Ok(Self::Once(date.timestamp_millis()));
        }
        let expr = match rule {
            "hourly" => "0 * * * *",
            "daily" => "0 9 * * *",
            "weekdays" => "0 9 * * 1-5",
            "weekly" => "0 9 * * 1",
            s => s,
        };
        ensure!(
            expr.len() <= 128 && expr.split_whitespace().count() == 5,
            "expected five cron fields or a supported frequency"
        );
        Ok(Self::Cron(Cron::from_str(expr)?, tz))
    }
    fn next(&self, now: i64) -> Result<i64> {
        match self {
            Self::Once(at) => {
                ensure!(*at > now, "one-time occurrence must be in the future");
                Ok(*at)
            }
            Self::Cron(cron, tz) => Ok(cron
                .find_next_occurrence(&instant(now)?.with_timezone(tz), false)?
                .timestamp_millis()),
        }
    }
    fn latest(&self, now: i64) -> Result<i64> {
        match self {
            Self::Once(at) => Ok(*at),
            Self::Cron(cron, tz) => Ok(cron
                .find_previous_occurrence(&instant(now)?.with_timezone(tz), true)?
                .timestamp_millis()),
        }
    }
}
fn instant(ms: i64) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ms).ok_or_else(|| anyhow::anyhow!("invalid timestamp"))
}
fn clock(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT CAST(unixepoch('subsec')*1000 AS INTEGER)",
        [],
        |r| r.get(0),
    )?)
}

fn notify_mode(notify: ScheduleNotify) -> &'static str {
    match notify {
        ScheduleNotify::Each => "each",
        ScheduleNotify::Exceptions => "exceptions",
    }
}

impl Store {
    pub fn router_schedule(
        &mut self,
        attempt: &str,
        call: &ToolCall,
        issue: &str,
        change: &ScheduleChange,
    ) -> Result<Option<Value>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(source) = work::verified_main_user_request(&tx, attempt, call)? else {
            return Ok(None);
        };
        // Stable over native retries, including replacement call IDs on this input.
        let op = format!("router:{source}:{issue}:{}", serde_json::to_string(change)?);
        let result = manage(&tx, issue, "router", &source, &op, change, clock(&tx)?)?;
        board::commit(tx)?;
        Ok(Some(result))
    }
}

pub(super) fn owner(
    db: &Connection,
    issue: &str,
    assignment: &str,
    operation: &str,
    change: &ScheduleChange,
) -> Result<()> {
    let notification_error = change.owner_notification_error();
    if let Some((current, Some(agent))) = work::accepted_owner(db, issue)?
        && current == assignment
        && notification_error.is_none()
    {
        manage(db, issue, &agent, assignment, operation, change, clock(db)?)?;
    } else {
        db.execute(
            "INSERT INTO schedule_operations(id,issue_id,actor,request,result)
             SELECT ?1,?2,coalesce(a.contract->>'$.placement.agent.id',a.id),?4,?5
             FROM runner_assignments a JOIN tasks t ON t.id=a.task_id
             WHERE a.id=?3 AND t.issue_id=?2 ON CONFLICT(id) DO NOTHING",
            params![
                operation,
                issue,
                assignment,
                serde_json::to_string(change)?,
                json!({"error": notification_error.unwrap_or(
                    "The source assignment is no longer the current Issue Owner"
                )})
                .to_string()
            ],
        )?;
    }
    Ok(())
}

fn manage(
    db: &Connection,
    issue: &str,
    actor: &str,
    actor_ref: &str,
    op: &str,
    change: &ScheduleChange,
    now: i64,
) -> Result<Value> {
    let raw = serde_json::to_string(change)?;
    if let Some(result)=db.query_row("SELECT result FROM schedule_operations WHERE id=?1 AND issue_id=?2 AND request=?3 AND actor=?4",
        params![op,issue,raw,actor],|r|r.get::<_,String>(0)).optional()? {return Ok(serde_json::from_str(&result)?)}
    let state: Option<String> = db
        .query_row("SELECT state FROM issues WHERE id=?", [issue], |r| r.get(0))
        .optional()?;
    if state.is_none() {
        return Ok(json!({"error":"Issue not found"}));
    }
    let result = if state.as_deref() != Some("open") {
        json!({"error":"Issue must be open"})
    } else if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM tend_reviews WHERE review_issue_id=?)",
        [issue],
        |r| r.get::<_, bool>(0),
    )? {
        json!({"error":"A bound Review Issue requires an explicit candidate and review round. Schedule work on its owning Work Issue."})
    } else if change.id().is_some_and(|s| !protocol::valid_id(s)) {
        json!({"error":"Invalid schedule ID"})
    } else {
        apply_change(db, issue, actor, actor_ref, change, now)?
    };
    db.execute(
        "INSERT INTO schedule_operations VALUES(?,?,?,?,?)",
        params![op, issue, actor, raw, result.to_string()],
    )?;
    Ok(result)
}

fn apply_change(
    db: &Connection,
    issue: &str,
    actor: &str,
    actor_ref: &str,
    change: &ScheduleChange,
    now: i64,
) -> Result<Value> {
    use ScheduleChange::*;
    let name = change.id();
    let updated = match change {
        Create {
            objective,
            timezone,
            rule,
            notify,
            group_notify,
            ..
        } => {
            if objective.trim().is_empty() || objective.len() > 8192 {
                return Ok(json!({"error":"Provide a bounded nonempty objective"}));
            }
            let next = match Calendar::parse(rule, timezone).and_then(|c| c.next(now)) {
                Ok(t) => t,
                Err(e) => return Ok(json!({"error":e.to_string()})),
            };
            db.execute("INSERT INTO issue_schedules(issue_id,name,objective,timezone,rule,notify,creator,creator_ref,state,next_ms,group_notify)
                VALUES(?,?,?,?,?,?,?,?,'active',?,?) ON CONFLICT(issue_id,name) DO NOTHING",
                params![issue,name,objective,timezone,rule,notify_mode(*notify),actor,actor_ref,next,group_notify])?
        }
        Reschedule { timezone, rule, .. } => {
            let next = match Calendar::parse(rule, timezone).and_then(|c| c.next(now)) {
                Ok(t) => t,
                Err(e) => return Ok(json!({"error":e.to_string()})),
            };
            db.execute("UPDATE issue_schedules SET timezone=?3,rule=?4,state=CASE WHEN state='paused' THEN 'paused' ELSE 'active' END,
                next_ms=CASE WHEN state!='paused' THEN ?5 END WHERE issue_id=?1 AND name=?2",params![issue,name,timezone,rule,next])?
        }
        SetNotify { notify, .. } => {
            let settings = params![issue, name, notify_mode(*notify)];
            let updated = db.execute(
                "UPDATE issue_schedules SET notify=?3 WHERE issue_id=?1 AND name=?2",
                settings,
            )?;
            db.execute(
                "UPDATE schedule_occurrences SET notify=?3
                 WHERE schedule=(SELECT seq FROM issue_schedules WHERE issue_id=?1 AND name=?2)
                   AND state IN ('queued','admitted')",
                settings,
            )?;
            updated
        }
        SetGroupNotify { group_notify, .. } => db.execute(
            "UPDATE issue_schedules SET group_notify=?3 WHERE issue_id=?1 AND name=?2",
            params![issue, name, group_notify],
        )?,
        Pause { .. } | PauseAll {} => db.execute(
            "UPDATE issue_schedules SET state='paused',next_ms=NULL
            WHERE issue_id=?1 AND (?2 IS NULL OR name=?2) AND state='active'",
            params![issue, name],
        )?,
        Resume { .. } | ResumeAll {} => {
            let rows=db.prepare("SELECT seq,rule,timezone FROM issue_schedules WHERE issue_id=? AND (?2 IS NULL OR name=?2) AND state='paused'")?
                .query_map(params![issue,name],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for (seq, rule, tz) in &rows {
                let cal = Calendar::parse(rule, tz)?;
                let next = match cal {
                    Calendar::Once(at) if at <= now => None,
                    _ => Some(cal.next(now)?),
                };
                db.execute("UPDATE issue_schedules SET state=CASE WHEN ? IS NULL THEN 'finished' ELSE 'active' END,next_ms=?1 WHERE seq=?2",params![next,seq])?;
            }
            rows.len()
        }
        RunNow { .. } => {
            let seq = db
                .query_row(
                    "SELECT seq FROM issue_schedules WHERE issue_id=? AND name=?",
                    params![issue, name],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(seq) = seq {
                dispatch::occur(db, seq, now, true, false)?;
                1
            } else {
                0
            }
        }
    };
    if updated == 0 && matches!(change, Create { .. }) {
        Ok(json!({"error":"This Issue already has a schedule with that ID"}))
    } else if updated == 0 {
        Ok(json!({"error":"No matching schedule in the required state"}))
    } else {
        Ok(json!({"issue_id":issue,"schedule_id":name,"updated":updated}))
    }
}
