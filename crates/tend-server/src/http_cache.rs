use crate::http::Request;

pub fn not_modified(request: &Request, tag: &str) -> bool {
    request
        .headers()
        .iter()
        .filter(|header| header.field.equiv("If-None-Match"))
        .flat_map(|header| header.value.as_str().split(','))
        .map(str::trim)
        .any(|value| value == "*" || value.strip_prefix("W/").unwrap_or(value) == tag)
}
