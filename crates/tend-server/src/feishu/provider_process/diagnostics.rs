use std::{
    ffi::OsString,
    io::{self, Write},
};

const LOG_PREFIX: &str = "Feishu CLI failure ";
const SUMMARY_LIMIT: usize = 512;
const SAMPLE_LIMIT: usize = 4096;
const STRUCTURED_LIMIT: usize = 64 * 1024;

pub(super) struct Stderr {
    bytes: Vec<u8>,
    limit: usize,
    truncated: bool,
}

impl Stderr {
    pub(super) fn new(structured: bool) -> Self {
        Self {
            bytes: Vec::new(),
            limit: if structured {
                STRUCTURED_LIMIT
            } else {
                SAMPLE_LIMIT
            },
            truncated: false,
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        let keep = bytes.len().min(self.limit - self.bytes.len());
        self.bytes.extend_from_slice(&bytes[..keep]);
        self.truncated |= keep < bytes.len();
    }

    pub(super) fn structured_response<'a>(&'a self, stdout: &'a [u8]) -> &'a [u8] {
        // The CLI emits the whole envelope on one stream. Accept either
        // stream, but not an ambiguous or incomplete pair.
        if self.truncated {
            &[]
        } else if self.bytes.iter().all(u8::is_ascii_whitespace) {
            stdout
        } else if stdout.iter().all(u8::is_ascii_whitespace) {
            &self.bytes
        } else {
            &[]
        }
    }

    fn summary(&self) -> (String, bool) {
        // Never copy provider text into a log. Secrets and echoed requests
        // can occur anywhere, including unnamed values or a partial line.
        // Recognize fixed diagnostic phrases and omit all other text.
        const PHRASES: &[&str] = &[
            "request failed",
            "failed to execute",
            "invalid argument",
            "permission denied",
            "access denied",
            "unauthorized",
            "forbidden",
            "insufficient scope",
            "authentication failed",
            "not authenticated",
            "not logged in",
            "token expired",
            "invalid token",
            "login required",
            "no such file or directory",
            "not found",
            "unknown command",
            "unknown flag",
            "invalid configuration",
            "failed to read configuration",
            "connection refused",
            "connection reset",
            "network is unreachable",
            "no such host",
            "temporary failure in name resolution",
            "certificate verify failed",
            "tls handshake timeout",
            "context deadline exceeded",
            "operation timed out",
            "i/o timeout",
            "unexpected eof",
            "broken pipe",
            "too many requests",
            "rate limit",
            "service unavailable",
            "bad gateway",
            "internal server error",
            "请求失败",
            "权限不足",
            "连接超时",
            "未登录",
        ];
        let sample = &self.bytes[..self.bytes.len().min(SAMPLE_LIMIT)];
        let text = String::from_utf8_lossy(sample).to_ascii_lowercase();
        let mut summary = String::new();
        let mut truncated = self.truncated || self.bytes.len() > SAMPLE_LIMIT;
        for phrase in PHRASES.iter().filter(|phrase| text.contains(**phrase)) {
            let separator = if summary.is_empty() { "" } else { ", " };
            if summary.len() + separator.len() + phrase.len() > SUMMARY_LIMIT {
                truncated = true;
                break;
            }
            summary.push_str(separator);
            summary.push_str(phrase);
        }
        if summary.is_empty() {
            summary.push_str(if sample.is_empty() {
                "[empty]"
            } else {
                "[redacted]"
            });
        }
        (summary, truncated)
    }
}

pub(super) fn operation(args: &[OsString]) -> String {
    let mut args = args.iter().map(|arg| arg.to_str().unwrap_or_default());
    match args.next() {
        Some("whoami") => "whoami".into(),
        Some("im") => match (args.next(), args.next()) {
            (Some("chats"), Some("get")) => "im.chats.get".into(),
            (Some("images"), Some("create")) => "im.images.create".into(),
            _ => "im.other".into(),
        },
        Some("api") => {
            let method = match args.next() {
                Some(method @ ("GET" | "POST" | "PATCH" | "PUT" | "DELETE")) => method,
                _ => "unknown",
            };
            let resource = match args
                .next()
                .unwrap_or_default()
                .split('/')
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["", "open-apis", "im", "v1", "messages", "mget"] => "messages.mget",
                ["", "open-apis", "im", "v1", "messages", "search"] => "messages.search",
                ["", "open-apis", "im", "v1", "messages", _, "reply"] => "messages.reply",
                ["", "open-apis", "im", "v1", "messages", _, "resources", ..] => {
                    "messages.resources"
                }
                ["", "open-apis", "im", "v1", "messages", _, "reactions", ..] => {
                    "messages.reactions"
                }
                ["", "open-apis", "im", "v1", "messages", ..] => "messages",
                ["", "open-apis", "im", "v1", "chats", _, "members", ..] => "chats.members",
                ["", "open-apis", "im", "v1", "chats", ..] => "chats",
                ["", "open-apis", "im", "v1", "images", ..] => "images",
                ["", "open-apis", "im", "v1", "files", ..] => "files",
                ["", "open-apis", "im", "v1", "pins", ..] => "pins",
                ["", "open-apis", "bot", "v3", "info"] => "bot.info",
                _ => "other",
            };
            format!("api.{method}.{resource}")
        }
        _ => "other".into(),
    }
}

// This goes only to the Server through the supervisor's private stderr pipe.
// The bounded line fits in the pipe even if the Server is still writing stdin.
pub(super) fn send(operation: &str, phase: &str, outcome: &str, stderr: &Stderr) {
    let (summary, truncated) = stderr.summary();
    let _ = writeln!(
        io::stderr().lock(),
        "{LOG_PREFIX}operation={operation} phase={phase} {outcome} stderr_truncated={truncated} stderr={summary:?}"
    );
}

pub(super) fn log(diagnostics: &[u8]) {
    // The provider does not inherit this descriptor. Ignore unrelated
    // supervisor messages and keep them out of the returned provider error.
    if let Some(line) = diagnostics
        .split(|&b| b == b'\n')
        .find(|line| line.len() <= SUMMARY_LIMIT + 256 && line.starts_with(LOG_PREFIX.as_bytes()))
    {
        let mut log = io::stderr().lock();
        let _ = log.write_all(line).and_then(|()| log.write_all(b"\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_never_replays_provider_text_or_untrusted_arguments() {
        let mut stderr = Stderr::new(false);
        stderr.push(b"\x1b[31mPermission denied: Authorization: Bearer test-secret\napp_secret=second-secret\n\xff\nhttps://user:encoded-secret@example.invalid/?token=third-secret\nunknown-private-body");
        assert_eq!(stderr.summary(), ("permission denied".into(), false));
        let mut stderr = Stderr::new(false);
        stderr.push(b"{\"error\":\"unrecognized\",\"password\":\"bare-secret\"}");
        assert_eq!(stderr.summary(), ("[redacted]".into(), false));
        let args = [
            "api",
            "GET",
            "/open-apis/im/v1/messages/om_private/resources/private-file",
            "--profile",
            "private-profile",
        ]
        .map(OsString::from);
        assert_eq!(operation(&args), "api.GET.messages.resources");
    }

    #[test]
    fn bounds_capture_and_final_utf8_summary_bytes() {
        let mut stderr = Stderr::new(false);
        let sample = "request failed 权限不足 permission denied";
        stderr.push(sample.repeat(SAMPLE_LIMIT).as_bytes());
        assert_eq!(stderr.bytes.len(), SAMPLE_LIMIT);
        assert_eq!(
            stderr.summary(),
            ("request failed, permission denied, 权限不足".into(), true)
        );

        // All recognized causes together exceed the presentation budget.
        let mut stderr = Stderr::new(false);
        stderr.push(b"request failed failed to execute invalid argument permission denied access denied unauthorized forbidden insufficient scope authentication failed not authenticated not logged in token expired invalid token login required no such file or directory not found unknown command unknown flag invalid configuration failed to read configuration connection refused connection reset network is unreachable no such host temporary failure in name resolution certificate verify failed tls handshake timeout context deadline exceeded operation timed out i/o timeout unexpected eof broken pipe too many requests rate limit service unavailable bad gateway internal server error");
        let (summary, truncated) = stderr.summary();
        assert!(summary.len() <= SUMMARY_LIMIT && summary.len() > SAMPLE_LIMIT / 10);
        assert!(truncated);
    }
}
