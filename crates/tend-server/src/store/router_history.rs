use super::Store;
use anyhow::Result;
use codex_app::ToolCall;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistoryQuery {
    before: Option<i64>,
    keyword: Option<String>,
    message_id: Option<String>,
}

impl HistoryQuery {
    pub fn valid(&self) -> bool {
        self.before.is_none_or(|n| n > 0)
            && self.keyword.as_ref().is_none_or(|s| !s.trim().is_empty())
            && self
                .message_id
                .as_ref()
                .is_none_or(|id| !id.is_empty() && self.before.is_none() && self.keyword.is_none())
    }
}

impl Store {
    pub fn router_history(
        &self,
        attempt: &str,
        call: &ToolCall,
        query: HistoryQuery,
    ) -> Result<Option<Value>> {
        let bound: Option<i64> = self.db.query_row(
            "SELECT i.message_seq FROM router_attempts a JOIN router_inputs i ON i.seq=a.seq
             WHERE a.id=?1 AND a.thread_id=?2 AND a.turn_id=?3 AND i.chat_id='main'
               AND i.outcome IS NULL AND a.number=(SELECT MAX(number) FROM router_attempts WHERE seq=i.seq)",
            params![attempt, call.thread_id, call.turn_id], |row| row.get(0),
        ).optional()?;
        let Some(bound) = bound else { return Ok(None) };

        if let Some(id) = query.message_id {
            let seq: Option<i64> = self
                .db
                .query_row(
                    "SELECT seq FROM chat_messages WHERE chat_id='main' AND id=?1 AND seq<?2",
                    params![id, bound],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(seq) = seq else { return Ok(None) };
            let message = self
                .message_window("main", seq + 1, 1)?
                .and_then(|page| page.messages.into_iter().find(|m| m.id == id));
            let Some(mut m) = message else {
                return Ok(None);
            };
            // The UI also attaches current Issue links to the original request.
            // A queued follow-up cannot see links from admissions published later.
            if matches!(m.author, protocol::Author::User) && !m.issue_ids.is_empty() {
                let mut q = self.db.prepare_cached(
                    "SELECT DISTINCT f.issue_id,n.number
                    FROM chat_messages r JOIN router_chat_feedback f ON f.message_seq=r.seq
                    JOIN issue_short_numbers n ON n.issue_id=f.issue_id
                    WHERE r.chat_id='main' AND r.reply_to=?1 AND r.seq<?2 ORDER BY n.number",
                )?;
                (m.issue_ids, m.issue_numbers) = q
                    .query_map(params![id, bound], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .unzip();
            }
            let provenance = match self.feishu_forward_provenance(&id)? {
                Some(provenance) => Some(provenance),
                None => self.generated_handoff_quote(&id)?,
            };
            // Project the published message, excluding mutable queue/Attention state.
            return Ok(Some(json!({"message":{
                "id": m.id, "text": m.text, "author": m.author, "created_at": m.created_at,
                "reply_to": m.reply_to, "channel_origin": m.channel_origin, "artifacts": m.artifacts,
                "issue_ids": m.issue_ids, "issue_numbers": m.issue_numbers,
                "attention_id": m.attention.map(|a| a.id),
                "provenance": provenance,
            }})));
        }

        const PAGE: usize = 12;
        let mut stmt = self.db.prepare_cached(
            "SELECT m.seq, m.id, substr(m.text,1,256), m.reply_to
             FROM chat_messages m WHERE m.chat_id='main' AND m.seq<?1
               AND (?2 IS NULL OR instr(lower(m.text),lower(?2))>0)
             ORDER BY m.seq DESC LIMIT ?3",
        )?;
        let mut rows = stmt
            .query_map(
                params![
                    query.before.unwrap_or(bound).min(bound),
                    query.keyword,
                    PAGE + 1
                ],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        json!({
                            "id": r.get::<_, String>(1)?, "preview": r.get::<_, String>(2)?,
                            "reply_to": r.get::<_, Option<String>>(3)?,
                        }),
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next_before = (rows.len() > PAGE).then(|| rows[PAGE - 1].0);
        rows.truncate(PAGE);
        let messages: Vec<_> = rows.into_iter().map(|(_, message)| message).collect();
        Ok(Some(json!({"messages":messages,"next_before":next_before})))
    }
}
