use super::*;

pub(in crate::store) fn summaries(
    db: &Connection,
    roots: &str,
) -> Result<std::collections::HashMap<String, protocol::ScheduleSummary>> {
    Ok(db
        .prepare_cached(
            "SELECT issue_id,min(next_ms),sum(state='paused') FROM issue_schedules
        WHERE issue_id IN (SELECT value FROM json_each(?)) AND state!='finished' GROUP BY issue_id",
        )?
        .query_map([roots], |r| {
            Ok((
                r.get(0)?,
                protocol::ScheduleSummary {
                    next_ms: r.get(1)?,
                    paused: r.get(2)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?)
}
impl Store {
    pub fn schedules(&self, issue: Option<&str>) -> Result<Vec<Value>> {
        let sql="SELECT s.name,s.issue_id,i.title,n.number,s.objective,s.rule,s.timezone,s.creator,s.creator_ref,
            s.state,s.next_ms,s.last_ms,s.notify,CASE WHEN o.state='admitted' THEN t.status ELSE o.state END,o.seq,s.group_notify
            FROM issue_schedules s JOIN issues i ON i.id=s.issue_id JOIN issue_short_numbers n ON n.issue_id=i.id
            LEFT JOIN schedule_occurrences o ON o.seq=(SELECT seq FROM schedule_occurrences
                WHERE schedule=s.seq ORDER BY seq DESC LIMIT 1)
            LEFT JOIN tasks t ON t.id=o.task_id";
        let filter = if issue.is_some() {
            "WHERE s.issue_id=?1"
        } else {
            "WHERE ?1 IS NULL"
        };
        let sql = format!("{sql} {filter} ORDER BY s.next_ms IS NULL,s.next_ms,s.seq");
        Ok(self.db.prepare(&sql)?.query_map([issue],|r|Ok(json!({
            "id":r.get::<_,String>(0)?,"issue_id":r.get::<_,String>(1)?,"title":r.get::<_,String>(2)?,"number":r.get::<_,i64>(3)?,
            "objective":r.get::<_,String>(4)?,"rule":r.get::<_,String>(5)?,"timezone":r.get::<_,String>(6)?,
            "creator":r.get::<_,String>(7)?,"creator_ref":r.get::<_,String>(8)?,"state":r.get::<_,String>(9)?,
            "next_ms":r.get::<_,Option<i64>>(10)?,"last_ms":r.get::<_,Option<i64>>(11)?,"notify":r.get::<_,String>(12)?,
            "latest":r.get::<_,Option<String>>(13)?, "latest_seq":r.get::<_,Option<i64>>(14)?, "group_notify":r.get::<_,bool>(15)?
        })))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn schedule_history(&self, issue: &str, name: &str, before: i64) -> Result<Value> {
        let mut rows=self.db.prepare("SELECT o.seq,o.planned_ms,o.manual,o.task_id,CASE WHEN o.state='admitted' THEN t.status ELSE o.state END,o.objective,o.reason FROM issue_schedules s
            JOIN schedule_occurrences o ON o.schedule=s.seq LEFT JOIN tasks t ON t.id=o.task_id
            WHERE s.issue_id=? AND s.name=? AND o.seq<? ORDER BY o.seq DESC LIMIT 51")?.query_map(params![issue,name,before],|r|Ok(json!({
                "seq":r.get::<_,i64>(0)?,"planned_ms":r.get::<_,i64>(1)?,"manual":r.get::<_,bool>(2)?,"task_id":r.get::<_,Option<String>>(3)?,
                "result":r.get::<_,String>(4)?,"objective":r.get::<_,String>(5)?,"reason":r.get::<_,Option<String>>(6)?
            })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let next = if rows.len() > 50 {
            rows.pop();
            rows.last().map(|r| r["seq"].clone())
        } else {
            None
        };
        Ok(json!({"items":rows,"next_before":next}))
    }
}
