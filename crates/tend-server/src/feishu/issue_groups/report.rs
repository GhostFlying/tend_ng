use super::super::issue_group_provider::{REPORT_REQUEST_LIMIT, report_body};
use protocol::Artifact;
use serde_json::{Value, json};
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

fn post(title: &str, rows: &[Value]) -> String {
    json!({"zh_cn": {"title":title, "content":rows}}).to_string()
}

fn literal(text: &str) -> Value {
    // This is a structured post node, not a text-message markup string.
    json!([{"tag":"text", "text":text, "un_escape":false}])
}

fn link(url: &str) -> Value {
    json!([{"tag":"a", "text":url, "href":url}])
}

fn fits(content: &str) -> bool {
    // Match the send guard even with the longest valid group ID.
    report_body(&"x".repeat(128), &"f".repeat(48), content)
        .to_string()
        .len()
        < REPORT_REQUEST_LIMIT
}

pub(super) fn render(
    id: &str,
    summary: &str,
    issue_link: &str,
    origin: &str,
    artifacts: &Path,
    files: &[Artifact],
) -> Vec<String> {
    if files.is_empty() && summary.len() <= INNER_BUDGET {
        let short = post("交付报告", &[literal(summary), link(issue_link)]);
        if fits(&short) {
            return vec![short];
        }
    }
    let heading = format!("交付报告 · {id}");
    let chunks = split_summary(summary);
    let mut parts: Vec<_> = chunks
        .iter()
        .enumerate()
        .map(|(i, chunk)| {
            post(
                &format!("{heading} · 正文 {}/{}", i + 1, chunks.len()),
                &[json!([{"tag":"code_block", "text":chunk}])],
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
    fn reports_preserve_literal_syntax_and_fit_the_serialized_request_budget() {
        let link = "https://tend.example/issues/123";
        let literal =
            " <b>字面</b> [标题](https://example.invalid) <at user_id=\"all\">全部</at> &lt; \n";
        let summary = format!("含有标点 \"\\ 及 emoji 🧪\u{1b}\r\n{literal}").repeat(1600);
        let id = "a".repeat(128);
        let parts = render(
            &id,
            &summary,
            link,
            "https://tend.example",
            Path::new(""),
            &[],
        );
        assert!(parts.len() > 1);
        let mut recovered = String::new();
        for (i, content) in parts.iter().enumerate() {
            assert!(fits(content));
            let payload: Value = serde_json::from_str(content).unwrap();
            let post = &payload["zh_cn"];
            assert_eq!(
                post["title"],
                format!("交付报告 · {id} · 正文 {}/{}", i + 1, parts.len())
            );
            let cell = &post["content"][0][0];
            assert_eq!(cell["tag"], "code_block");
            recovered.push_str(cell["text"].as_str().unwrap());
        }
        assert_eq!(recovered.as_bytes(), summary.as_bytes());
        let short = render(
            &id,
            literal,
            link,
            "https://tend.example",
            Path::new(""),
            &[],
        );
        assert_eq!(short.len(), 1);
        let short: Value = serde_json::from_str(&short[0]).unwrap();
        assert_eq!(
            short["zh_cn"]["content"],
            json!([
                [{"tag":"text", "text":literal, "un_escape":false}],
                [{"tag":"a", "href":link, "text":link}]
            ])
        );
    }
}
