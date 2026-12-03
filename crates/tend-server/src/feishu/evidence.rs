use super::ScanError;
use protocol::{FeishuEvidence, FeishuMentionBinding};

pub(super) fn version_visible(e: &FeishuEvidence, through: i64) -> bool {
    let uncertainty = |minute, subsecond| if minute { 59 } else { i64::from(subsecond) };
    !e.source.edit_time_unknown
        && e.created_at
            + uncertainty(
                e.source.created_minute_precision,
                e.source.created_subsecond,
            )
            <= through
        && e.updated_at + uncertainty(e.source.edited_minute_precision, e.source.edited_subsecond)
            <= through
}

pub(super) fn gap(error: ScanError) -> &'static str {
    match error {
        ScanError::Permission => "permission_denied",
        ScanError::Identity => "identity_unavailable",
        ScanError::Coverage => "page_incomplete",
        ScanError::Provider | ScanError::NotCurrent => "source_unavailable",
        ScanError::Storage => "storage_unavailable",
    }
}

pub(super) fn bound_text(
    text: &str,
    bindings: &[FeishuMentionBinding],
) -> (String, Vec<FeishuMentionBinding>) {
    let mut rendered = String::new();
    let mut projected = Vec::with_capacity(bindings.len());
    let mut chars = text.chars();
    let mut end = 0;
    let mut offset = 0;
    for binding in bindings {
        if binding.start < end || binding.start >= binding.end {
            continue;
        }
        rendered.extend(chars.by_ref().take(binding.start - end));
        offset += binding.start - end;
        let marker = format!("@{{{}}}", binding.id);
        rendered.push_str(&marker);
        projected.push(FeishuMentionBinding {
            start: offset,
            end: offset + marker.chars().count(),
            id: binding.id.clone(),
        });
        offset = projected.last().unwrap().end;
        for _ in chars.by_ref().take(binding.end - binding.start) {}
        end = binding.end;
    }
    rendered.extend(chars);
    (rendered, projected)
}

pub(super) fn for_model(e: &FeishuEvidence, owner: &str) -> FeishuEvidence {
    let mut shown = e.clone();
    shown.source.content_key = None;
    if !e.source.mention_bindings.is_empty() {
        (shown.text, shown.source.mention_bindings) =
            bound_text(&e.text, &e.source.mention_bindings);
    }
    if shown.source.author_id.as_deref() == Some(owner) {
        shown.sender = "本人".into();
    }
    for person in &mut shown.source.mentions {
        if person.id == owner {
            person.name.clear();
        }
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::FeishuSource;

    fn msg(id: &str, created: i64) -> FeishuEvidence {
        FeishuEvidence {
            id: id.into(),
            sender: "小林".into(),
            text: "内容".into(),
            href: "".into(),
            created_at: created,
            updated_at: created,
            source: FeishuSource::default(),
        }
    }

    #[test]
    fn a_minute_label_does_not_prove_a_visible_version_at_the_cutoff() {
        let mut m = msg("edited", 590);
        m.updated_at = 600;
        m.source.edited_minute_precision = true;
        assert!(!version_visible(&m, 640));
        assert!(version_visible(&m, 659));
        m.source.edited_minute_precision = false;
        assert!(version_visible(&m, 640));
        m.source.created_minute_precision = true;
        assert!(!version_visible(&m, 640));
    }

    #[test]
    fn an_unknown_edit_cannot_be_used_at_any_cutoff() {
        let mut message = msg("unknown-edit", 590);
        message.source.edit_time_unknown = true;
        assert!(!version_visible(&message, 900));
        message.source.edit_time_unknown = false;
        message.updated_at = 900;
        message.source.edited_subsecond = true;
        assert!(!version_visible(&message, 900));
        assert!(version_visible(&message, 901));
    }
}
