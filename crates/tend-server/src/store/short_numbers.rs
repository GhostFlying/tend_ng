use super::Store;
use anyhow::Result;
use rusqlite::OptionalExtension;
use std::borrow::Cow;

impl Store {
    pub fn resolve_issue<'a>(&self, reference: &'a str) -> Result<Option<Cow<'a, str>>> {
        if let Some(number) = protocol::parse_issue_number(reference) {
            return Ok(self
                .db
                .query_row(
                    "SELECT issue_id FROM issue_short_numbers WHERE number = ?1",
                    [number],
                    |row| row.get(0),
                )
                .optional()?
                .map(Cow::Owned));
        }
        Ok(protocol::valid_id(reference).then_some(Cow::Borrowed(reference)))
    }
}
