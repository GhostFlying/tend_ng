use super::post::{fits, fits_with_history_link, link, literal, post};
use crate::main_channels::markdown;
use protocol::Artifact;
use std::{fs::File, path::Path};

// Leave room for a worst-case second round of JSON escaping and send metadata.
const INNER_BUDGET: usize = 14_000;
const HEADING_BUDGET: usize = 256;

fn escaped_char_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        '\0'..='\u{1f}' => 6,
        c => c.len_utf8(),
    }
}

fn split_summary(summary: &str) -> Vec<&str> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut bytes = 0;
    for (offset, c) in summary.char_indices() {
        let len = escaped_char_len(c);
        if bytes + len > INNER_BUDGET - HEADING_BUDGET {
            chunks.push(&summary[start..offset]);
            start = offset;
            bytes = 0;
        }
        bytes += len;
    }
    chunks.push(&summary[start..]);
    chunks
}

pub(super) fn body_rows(summary: &str, formatted: Option<String>) -> Vec<serde_json::Value> {
    match formatted {
        Some(text) => markdown::split_normalized(&text)
            .iter()
            .map(|chunk| markdown::feishu_md_row(chunk))
            .collect(),
        None => split_summary(summary).into_iter().map(literal).collect(),
    }
}

pub(super) fn render(
    id: &str,
    summary: &str,
    issue_link: &str,
    origin: &str,
    artifacts: &Path,
    files: &[Artifact],
) -> Vec<String> {
    let formatted = markdown::feishu_markdown(summary);
    if files.is_empty() && summary.len() <= INNER_BUDGET {
        let body = formatted
            .as_deref()
            .map_or_else(|| literal(summary), markdown::feishu_md_row);
        let short = post("交付报告", &[body, link(issue_link)]);
        if fits_with_history_link(&short, issue_link) {
            return vec![short];
        }
    }
    let heading = format!("交付报告 · {id}");
    let rows = body_rows(summary, formatted);
    let mut parts: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            post(
                &format!("{heading} · 正文 {}/{}", i + 1, rows.len()),
                std::slice::from_ref(row),
            )
        })
        .collect();
    let heading = format!("{heading} · 附件（准备发送时的状态）");
    let mut manifest = Vec::new();
    let mut bytes = 0;
    for file in files {
        let original = artifacts.join(&file.id);
        // Validate the immutable copy as well as the recorded availability. A
        // later open still uses the existing Tend download and authorization.
        let available = file.available
            && original.is_file()
            && File::open(&original)
                .and_then(|file| file.metadata())
                .is_ok_and(|info| info.is_file() && info.len() == file.bytes);
        let status = if available {
            "原件可用，仅限已有 Tend 下载权限，群成员身份不授予访问权限"
        } else {
            "原件当前不可用（未同步、缺失或无法读取），请联系报告提交者。"
        };
        let mut rows = vec![literal(&format!("{:?} · {status}", file.name))];
        if available {
            let url = format!("{origin}{}", protocol::artifact_path(&file.id));
            let download = link(&url);
            if fits(&post(&heading, &[rows[0].clone(), download.clone()])) {
                rows.push(download);
            } else {
                rows.push(literal("下载地址过长，请在 Tend 中打开原件。"));
            }
        }
        let len: usize = rows.iter().map(|row| row.to_string().len() + 1).sum();
        if bytes + len > INNER_BUDGET - HEADING_BUDGET && !manifest.is_empty() {
            parts.push(post(&heading, &manifest));
            manifest.clear();
            bytes = 0;
        }
        manifest.extend(rows);
        bytes += len;
    }
    if !manifest.is_empty() {
        parts.push(post(&heading, &manifest));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_plain_reports_preserve_bytes_and_fit_the_wire_budget() {
        let summary = "标点 \"\\ 及 emoji 🧪\u{1b}\r\n".repeat(3200);
        let id = "a".repeat(128);
        let parts = render(
            &id,
            &summary,
            "https://tend.example/issues/1",
            "https://tend.example",
            Path::new(""),
            &[],
        );
        assert!(parts.len() > 1);
        let mut recovered = String::new();
        for (i, content) in parts.iter().enumerate() {
            assert!(fits(content));
            let payload: serde_json::Value = serde_json::from_str(content).unwrap();
            let post = &payload["zh_cn"];
            assert_eq!(
                post["title"],
                format!("交付报告 · {id} · 正文 {}/{}", i + 1, parts.len())
            );
            let node = &post["content"][0][0];
            assert_eq!(node["tag"], "text");
            recovered.push_str(node["text"].as_str().unwrap());
        }
        assert_eq!(recovered, summary);
    }
}
