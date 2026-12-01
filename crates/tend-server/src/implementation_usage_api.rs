use crate::{
    api_error,
    store::{Store, implementation_usage::Range},
};
use anyhow::Result;
use serde::{Deserialize, de::value};
use serde_json::Value;
use tiny_http::Method;

pub fn read(store: &Store, method: &Method, query: &str) -> Result<(u16, Value)> {
    if method != &Method::Get {
        return Ok(api_error(405, "method not allowed"));
    }
    let now = (protocol::unix_millis() / 1000) as i64;
    let invalid = || api_error(400, "invalid implementation usage query");
    let (mut range, mut source, mut category, mut as_of, mut through, mut before) =
        (None, None, None, None, None, None);
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "range" if range.is_none() => {
                range =
                    match Range::deserialize(value::StrDeserializer::<value::Error>::new(&value)) {
                        Ok(value) => Some(value),
                        _ => return Ok(invalid()),
                    };
            }
            "source"
                if source.is_none()
                    && matches!(value.as_ref(), "router" | "owner" | "additional") =>
            {
                source = Some(value)
            }
            "category" if category.is_none() && protocol::valid_category_id(&value) => {
                category = Some(value)
            }
            "as_of" if as_of.is_none() => {
                as_of = value
                    .parse::<i64>()
                    .ok()
                    .filter(|&value| (1..=now).contains(&value));
                if as_of.is_none() {
                    return Ok(invalid());
                }
            }
            "through" if through.is_none() => {
                through = value.parse::<i64>().ok().filter(|&value| value >= 0);
                if through.is_none() {
                    return Ok(invalid());
                }
            }
            "before" if before.is_none() => {
                before = value.split_once('.').and_then(|(time, seq)| {
                    let pair = (time.parse::<i64>().ok()?, seq.parse::<i64>().ok()?);
                    (pair.0 > 0 && pair.1 > 0).then_some(pair)
                });
                if before.is_none() {
                    return Ok(invalid());
                }
            }
            _ => return Ok(invalid()),
        }
    }
    let range = range.unwrap_or(Range::Last7Days);
    let body = match (source, category) {
        (None, None) if through.is_none() && before.is_none() => {
            serde_json::to_value(store.implementation_overview(range, as_of.unwrap_or(now))?)?
        }
        (Some(source), None)
            if source == "additional"
                && through.is_some() == as_of.is_some()
                && (before.is_none() || through.is_some()) =>
        {
            serde_json::to_value(store.additional_work_issues(
                range,
                as_of.unwrap_or(now),
                through,
                before,
            )?)?
        }
        (Some(source), Some(category))
            if source != "additional"
                && through.is_some() == as_of.is_some()
                && (before.is_none() || through.is_some()) =>
        {
            serde_json::to_value(store.implementation_issues(
                range,
                as_of.unwrap_or(now),
                through,
                &source,
                &category,
                before,
            )?)?
        }
        _ => return Ok(invalid()),
    };
    Ok((200, body))
}
