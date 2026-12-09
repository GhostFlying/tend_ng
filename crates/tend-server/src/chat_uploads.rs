//! Immutable, Server-owned originals attached to Chat and Issue messages.
use anyhow::{Result, ensure};
use protocol::{Artifact, ISSUE_ATTACHMENT_MAX_BYTES as ISSUE_FILE_BYTES, ISSUE_UPLOAD_PREFIX};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

pub const ISSUE_DIRECTORY: &str = "issue-discussion";
pub const ISSUE_MESSAGE_BYTES: u64 = 32 * 1024 * 1024;
pub const ISSUE_MESSAGE_FILES: usize = 8;
const ISSUE_CAPACITY_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const ISSUE_CAPACITY_FILES: u64 = 4096;
const ISSUE_DRAFT_TTL: i64 = 24 * 60 * 60;

pub fn migrate(db: &rusqlite::Transaction<'_>) -> Result<()> {
    db.execute_batch(
        "ALTER TABLE chat_uploads ADD COLUMN issue_scope TEXT REFERENCES issues(id);
         ALTER TABLE chat_uploads ADD COLUMN upload_key TEXT;
         ALTER TABLE chat_uploads ADD COLUMN content_type TEXT;
         ALTER TABLE chat_uploads ADD COLUMN staged_at INTEGER;
         CREATE UNIQUE INDEX issue_upload_key ON chat_uploads(upload_key) WHERE upload_key IS NOT NULL;
         CREATE INDEX issue_upload_staged ON chat_uploads(staged_at) WHERE issue_scope IS NOT NULL;
         CREATE TABLE issue_message_uploads (
             message_id TEXT NOT NULL REFERENCES issue_messages(id),
             position INTEGER NOT NULL,
             upload_id TEXT NOT NULL REFERENCES chat_uploads(id),
             PRIMARY KEY(message_id, position), UNIQUE(message_id, upload_id)
         );
         CREATE INDEX issue_message_files_by_upload ON issue_message_uploads(upload_id);",
    )?;
    Ok(())
}

pub fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
}

#[derive(Debug)]
pub struct Conflict;
impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Upload identity conflicts with existing file")
    }
}
impl std::error::Error for Conflict {}

#[derive(Debug)]
pub enum Rejection {
    Size,
    Type,
    Capacity,
}
impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Size => "Issue attachment exceeds 16 MiB",
            Self::Type => "Unsupported Issue attachment type or file signature",
            Self::Capacity => "Issue attachment storage is full",
        })
    }
}
impl std::error::Error for Rejection {}

fn issue_mime(name: &str) -> Option<&'static str> {
    Some(
        match name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "avif" => "image/avif",
            "pdf" => "application/pdf",
            "zip" => "application/zip",
            "txt" | "log" => "text/plain",
            "md" => "text/markdown",
            "csv" => "text/csv",
            "json" => "application/json",
            "rtf" => "application/rtf",
            "doc" => "application/msword",
            "xls" => "application/vnd.ms-excel",
            "ppt" => "application/vnd.ms-powerpoint",
            "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "odt" => "application/vnd.oasis.opendocument.text",
            "ods" => "application/vnd.oasis.opendocument.spreadsheet",
            "odp" => "application/vnd.oasis.opendocument.presentation",
            _ => return None,
        },
    )
}

fn matches_signature(mime: &str, prefix: &[u8]) -> bool {
    match mime {
        "image/png" => prefix.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => prefix.starts_with(b"\xff\xd8\xff"),
        "image/gif" => prefix.starts_with(b"GIF87a") || prefix.starts_with(b"GIF89a"),
        "image/webp" => prefix.starts_with(b"RIFF") && prefix.get(8..12) == Some(b"WEBP"),
        "image/avif" => {
            prefix.get(4..8) == Some(b"ftyp")
                && matches!(prefix.get(8..12), Some(b"avif" | b"avis"))
        }
        "application/pdf" => prefix.starts_with(b"%PDF-"),
        mime if mime == "application/zip"
            || mime.starts_with("application/vnd.openxmlformats-")
            || mime.starts_with("application/vnd.oasis.opendocument.") =>
        {
            prefix.starts_with(b"PK\x03\x04") || prefix.starts_with(b"PK\x05\x06")
        }
        _ => true,
    }
}

pub fn stage(db_path: &Path, id: &str, name: &str, bytes: &[u8]) -> Result<Artifact> {
    let root = db_path.with_extension("artifacts");
    let db = Connection::open(db_path)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    write(&db, &root, id, name, &mut &*bytes, Some(bytes.len()))
}

// Binary transfer is outside SQLite transactions. A complete original is linked
// before its registration commits, so an acknowledged upload can always be read.
pub fn write(
    db: &Connection,
    root: &Path,
    key: &str,
    name: &str,
    input: &mut dyn Read,
    expected: Option<usize>,
) -> Result<Artifact> {
    write_original(db, root, key, name, input, expected, None)
}

pub fn write_issue(
    db: &Connection,
    root: &Path,
    issue: &str,
    key: &str,
    name: &str,
    input: &mut dyn Read,
    expected: Option<usize>,
) -> Result<Artifact> {
    let mime = issue_mime(name).ok_or(Rejection::Type)?;
    ensure!(
        expected.is_none_or(|size| size as u64 <= ISSUE_FILE_BYTES),
        Rejection::Size
    );
    write_original(
        db,
        &root.join(ISSUE_DIRECTORY),
        key,
        name,
        input,
        expected,
        Some((issue, mime)),
    )
}

fn write_original(
    db: &Connection,
    root: &Path,
    key: &str,
    name: &str,
    input: &mut dyn Read,
    expected: Option<usize>,
    issue: Option<(&str, &str)>,
) -> Result<Artifact> {
    ensure!(
        protocol::valid_id(key) && key.len() <= 120,
        "invalid upload operation ID"
    );
    ensure!(valid_name(name), "invalid attachment filename");
    fs::create_dir_all(root)?;
    let temporary = root.join(format!("{}.part", protocol::new_id()));
    let mut output = File::create_new(&temporary)?;
    let result = (|| {
        let mut digest = Sha256::new();
        let mut size = 0u64;
        let mut prefix = Vec::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            size += read as u64;
            if issue.is_some() {
                ensure!(size <= ISSUE_FILE_BYTES, Rejection::Size);
                let needed = (12 - prefix.len()).min(read);
                prefix.extend_from_slice(&buffer[..needed]);
            }
            output.write_all(&buffer[..read])?;
            digest.update(&buffer[..read]);
        }
        ensure!(
            expected.is_none_or(|bytes| bytes as u64 == size),
            "incomplete upload"
        );
        let signature = format!("{:x}", digest.finalize());
        let id = if let Some((scope, mime)) = issue {
            ensure!(matches_signature(mime, &prefix), Rejection::Type);
            // Expiring an unsent registration must not let different bytes,
            // names or scopes reuse its old immutable reference.
            let identity = format!("{scope}\0{key}\0{name}\0{signature}");
            format!("{ISSUE_UPLOAD_PREFIX}{:x}", Sha256::digest(identity))
        } else {
            format!("upload-{key}")
        };
        output.sync_all()?;
        let path = root.join(&id);
        let tx =
            rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
        let original = tx
            .query_row(
                if issue.is_some() {
                    "SELECT id,name,sha256 FROM chat_uploads WHERE upload_key=?1"
                } else {
                    "SELECT id,name,sha256 FROM chat_uploads WHERE id=?1"
                },
                [if issue.is_some() { key } else { &id }],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        if let Some((original_id, original_name, original_hash)) = original {
            ensure!(
                original_id == id && original_name == name && original_hash == signature,
                Conflict
            );
            if issue.is_some() {
                tx.execute(
                    "UPDATE chat_uploads SET staged_at=unixepoch() WHERE id=?1",
                    [&id],
                )?;
            }
        } else {
            ensure!(
                !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM artifacts WHERE id=?1)",
                    [&id],
                    |r| r.get::<_, bool>(0)
                )?,
                Conflict
            );
            if let Some((scope, mime)) = issue {
                let (count, bytes): (u64, u64) = tx.query_row(
                    "SELECT count(*), coalesce(sum(bytes),0) FROM chat_uploads WHERE issue_scope IS NOT NULL",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                ensure!(
                    count < ISSUE_CAPACITY_FILES && bytes + size <= ISSUE_CAPACITY_BYTES,
                    Rejection::Capacity
                );
                tx.execute(
                    "INSERT INTO chat_uploads(id,name,bytes,sha256,issue_scope,upload_key,content_type,staged_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,unixepoch())",
                    params![id, name, size, signature, scope, key, mime],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO chat_uploads(id,name,bytes,sha256) VALUES (?1,?2,?3,?4)",
                    params![id, name, size, signature],
                )?;
            }
        }
        // A prior attempt may have crashed after rename and before its commit.
        // The stable ID is exclusively registered inside this transaction.
        fs::rename(&temporary, &path)?;
        File::open(root)?.sync_all()?;
        tx.commit()?;
        Ok(Artifact {
            id,
            name: name.to_owned(),
            bytes: size,
            available: true,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub fn ids(db: &Connection, message_id: &str) -> Result<Vec<String>> {
    let mut query = db.prepare(
        "SELECT u.upload_id FROM chat_message_uploads u JOIN chat_messages m ON m.seq=u.message_seq
         WHERE m.id=?1 ORDER BY u.position",
    )?;
    Ok(query
        .query_map([message_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn ready(db: &Connection, ids: &[String]) -> Result<bool> {
    let mut read = db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM chat_uploads WHERE id=?1 AND issue_scope IS NULL)",
    )?;
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !seen.insert(id) || !read.query_row([id], |r| r.get::<_, bool>(0))? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn attach(db: &Connection, seq: i64, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut insert = db.prepare_cached(
        "INSERT INTO chat_message_uploads(message_seq,position,upload_id) VALUES (?1,?2,?3)",
    )?;
    for (position, id) in ids.iter().enumerate() {
        insert.execute(params![seq, position, id])?;
    }
    Ok(())
}

pub fn issue_ids(db: &Connection, message: &str) -> Result<Vec<String>> {
    let mut select = db.prepare_cached(
        "SELECT upload_id FROM issue_message_uploads WHERE message_id=?1 ORDER BY position",
    )?;
    Ok(select
        .query_map([message], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn issue_upload_receipt(
    db: &Connection,
    issue: &str,
    key: &str,
    name: &str,
) -> Result<Option<Artifact>> {
    Ok(db.query_row(
        "SELECT id,name,bytes FROM chat_uploads u WHERE upload_key=?1 AND issue_scope=?2 AND name=?3
         AND (staged_at > unixepoch()-?4 OR EXISTS(SELECT 1 FROM issue_message_uploads f WHERE f.upload_id=u.id))",
        params![key, issue, name, ISSUE_DRAFT_TTL],
        |row| Ok(Artifact { id: row.get(0)?, name: row.get(1)?, bytes: row.get(2)?, available: true }),
    ).optional()?)
}

pub fn issue_ready(db: &Connection, issue: &str, ids: &[String]) -> Result<bool> {
    if ids.len() > ISSUE_MESSAGE_FILES {
        return Ok(false);
    }
    let mut read = db.prepare_cached(
        "SELECT bytes FROM chat_uploads u WHERE id=?1 AND issue_scope=?2
           AND (staged_at > unixepoch()-?3
                OR EXISTS(SELECT 1 FROM issue_message_uploads f WHERE f.upload_id=u.id))",
    )?;
    let mut seen = std::collections::HashSet::new();
    let mut total = 0;
    for id in ids {
        if !seen.insert(id) {
            return Ok(false);
        }
        let Some(bytes) = read
            .query_row(params![id, issue, ISSUE_DRAFT_TTL], |r| r.get::<_, u64>(0))
            .optional()?
        else {
            return Ok(false);
        };
        total += bytes;
    }
    Ok(total <= ISSUE_MESSAGE_BYTES)
}

pub fn attach_to_issue(db: &Connection, message: &str, ids: &[String]) -> Result<()> {
    let mut insert = db.prepare_cached(
        "INSERT INTO issue_message_uploads(message_id,position,upload_id) VALUES (?1,?2,?3)",
    )?;
    for (position, id) in ids.iter().enumerate() {
        insert.execute(params![message, position, id])?;
    }
    Ok(())
}

pub fn issue_files(
    db: &Connection,
    messages: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<HashMap<String, Vec<Artifact>>> {
    let selected = serde_json::to_string(
        &messages
            .into_iter()
            .map(|id| id.as_ref().to_owned())
            .collect::<Vec<_>>(),
    )?;
    let mut select = db.prepare_cached(
        "SELECT f.message_id, u.id, u.name, u.bytes FROM json_each(?1) selected
         CROSS JOIN issue_message_uploads f ON f.message_id=selected.value
         JOIN chat_uploads u ON u.id=f.upload_id ORDER BY selected.key,f.position",
    )?;
    let mut result = HashMap::<_, Vec<_>>::new();
    for row in select.query_map([selected], |row| {
        Ok((
            row.get::<_, String>(0)?,
            Artifact {
                id: row.get(1)?,
                name: row.get(2)?,
                bytes: row.get(3)?,
                available: true,
            },
        ))
    })? {
        let (message, file) = row?;
        result.entry(message).or_default().push(file);
    }
    Ok(result)
}

fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

// Run before the transfer workers can open files. This separate directory
// contains only discussion originals and in-progress discussion uploads.
pub fn recover_issue_files(db: &Connection, root: &Path) -> Result<()> {
    let dir = root.join(ISSUE_DIRECTORY);
    fs::create_dir_all(&dir)?;
    File::open(root)?.sync_all()?;
    let mut known = db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM chat_uploads WHERE id=?1 AND issue_scope IS NOT NULL)",
    )?;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if (name.ends_with(".part")
            || name.starts_with("issue-upload-")
                && !known.query_row([name], |r| r.get::<_, bool>(0))?)
            && entry.file_type()?.is_file()
        {
            remove_if_present(&entry.path())?;
        }
    }
    Ok(())
}

pub fn prune_issue_drafts(db: &Connection, root: &Path) -> Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    let ids = tx
        .prepare_cached(
            "SELECT id FROM chat_uploads u WHERE issue_scope IS NOT NULL
         AND staged_at <= unixepoch()-?1
         AND NOT EXISTS(SELECT 1 FROM issue_message_uploads f WHERE f.upload_id=u.id)
         ORDER BY staged_at LIMIT 64",
        )?
        .query_map([ISSUE_DRAFT_TTL], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let dir = root.join(ISSUE_DIRECTORY);
    for id in &ids {
        remove_if_present(&dir.join(id))?;
        tx.execute("DELETE FROM chat_uploads WHERE id=?1", [id])?;
    }
    if !ids.is_empty() {
        File::open(dir)?.sync_all()?;
    }
    tx.commit()?;
    Ok(())
}

pub fn on_page(
    db: &Connection,
    chat: &str,
    oldest: i64,
    before: i64,
    files: &mut HashMap<i64, Vec<Artifact>>,
) -> Result<()> {
    let mut query = db.prepare(
        "SELECT m.seq, a.id,a.name,a.bytes FROM chat_messages m
         JOIN chat_message_uploads u ON m.seq=u.message_seq JOIN chat_uploads a ON a.id=u.upload_id
         WHERE m.chat_id=?1 AND m.seq>=?2 AND m.seq<?3 ORDER BY m.seq,u.position",
    )?;
    let rows = query.query_map(params![chat, oldest, before], |r| {
        Ok((
            r.get(0)?,
            Artifact {
                id: r.get(1)?,
                name: r.get(2)?,
                bytes: r.get(3)?,
                available: true,
            },
        ))
    })?;
    for row in rows {
        let (seq, file) = row?;
        files.entry(seq).or_default().push(file);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_draft_recovery_keeps_sent_originals_and_does_not_rebind_expired_ids() -> Result<()> {
        let root = std::env::temp_dir().join(format!("tend-issue-upload-{}", protocol::new_id()));
        fs::create_dir(&root)?;
        let path = root.join("fixture.sqlite");
        crate::store::Store::initialize(&path)?;
        let db = Connection::open(&path)?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Request');
             INSERT INTO issues(id,source_seq,title,objective)
             SELECT 'fixture',seq,'Issue','' FROM chat_messages WHERE id='source';
             INSERT INTO issue_messages(id,issue_id,kind,author,text)
             VALUES('message','fixture','user','user','Files');",
        )?;
        let stage = |key, data: &[u8]| {
            write_issue(
                &db,
                &root,
                "fixture",
                key,
                "note.txt",
                &mut &*data,
                Some(data.len()),
            )
        };
        let transient = stage("abandoned", b"temporary")?;
        let sent = stage("sent", b"keep this")?;
        attach_to_issue(&db, "message", std::slice::from_ref(&sent.id))?;
        db.execute("UPDATE chat_uploads SET staged_at=0", [])?;
        let dir = root.join(ISSUE_DIRECTORY);
        let partial = dir.join("interrupted.part");
        let unregistered = dir.join("issue-upload-uncommitted");
        fs::write(&partial, b"partial bytes")?;
        fs::write(&unregistered, b"not committed")?;
        recover_issue_files(&db, &root)?;
        assert!(!partial.exists() && !unregistered.exists());
        assert!(dir.join(&transient.id).exists());
        assert!(issue_upload_receipt(&db, "fixture", "abandoned", "note.txt")?.is_none());
        assert!(!issue_ready(
            &db,
            "fixture",
            std::slice::from_ref(&transient.id)
        )?);
        prune_issue_drafts(&db, &root)?;
        assert!(!dir.join(&transient.id).exists());
        assert_eq!(fs::read(dir.join(&sent.id))?, b"keep this");
        assert_eq!(issue_files(&db, ["message"])?["message"], [sent]);
        let different = stage("abandoned", b"new bytes")?;
        assert_ne!(transient.id, different.id);
        assert!(!issue_ready(&db, "fixture", &[transient.id])?);

        let mut oversized = std::io::repeat(0).take(ISSUE_FILE_BYTES + 1);
        assert!(matches!(
            write_issue(
                &db,
                &root,
                "fixture",
                "large",
                "note.txt",
                &mut oversized,
                None
            )
            .unwrap_err()
            .downcast_ref::<Rejection>(),
            Some(Rejection::Size)
        ));
        assert_eq!(fs::read_dir(&dir)?.count(), 2);
        db.execute(
            "UPDATE chat_uploads SET bytes=?1 WHERE id=?2",
            params![ISSUE_CAPACITY_BYTES, different.id],
        )?;
        assert!(matches!(
            stage("too-full", b"more")
                .unwrap_err()
                .downcast_ref::<Rejection>(),
            Some(Rejection::Capacity)
        ));
        assert_eq!(fs::read_dir(&dir)?.count(), 2);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn retry_keeps_original_bytes_and_rejects_partial_or_changed_uploads() -> Result<()> {
        let root = std::env::temp_dir().join(format!("tend-chat-upload-{}", protocol::new_id()));
        fs::create_dir(&root)?;
        let path = root.join("fixture.sqlite");
        crate::store::Store::initialize(&path)?;
        let db = Connection::open(&path)?;
        let key = "test";
        let mut input: &[u8] = b"short";
        assert!(write(&db, &root, key, "notes.txt", &mut input, Some(100)).is_err());
        assert!(!root.join("upload-test").is_file());
        let mut original: &[u8] = b"original";
        let file = write(&db, &root, key, "notes.txt", &mut original, Some(8))?;
        let mut repeated: &[u8] = b"original";
        assert_eq!(
            file,
            write(&db, &root, key, "notes.txt", &mut repeated, None)?
        );
        let mut replacement: &[u8] = b"new text";
        assert!(
            write(&db, &root, key, "notes.txt", &mut replacement, None)
                .unwrap_err()
                .is::<Conflict>()
        );
        assert_eq!(fs::read(root.join(file.id))?, b"original");
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
