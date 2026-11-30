//! Immutable, Server-owned originals attached by the user to a main Chat message.
use anyhow::{Result, ensure};
use protocol::Artifact;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

pub fn create_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_uploads (
             id TEXT PRIMARY KEY, name TEXT NOT NULL, bytes INTEGER NOT NULL,
             sha256 TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS chat_message_uploads (
             message_seq INTEGER NOT NULL REFERENCES chat_messages(seq),
             position INTEGER NOT NULL, upload_id TEXT NOT NULL REFERENCES chat_uploads(id),
             PRIMARY KEY(message_seq, position), UNIQUE(message_seq, upload_id));",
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
    ensure!(
        protocol::valid_id(key) && key.len() <= 120,
        "invalid upload operation ID"
    );
    ensure!(valid_name(name), "invalid attachment filename");
    let id = format!("upload-{key}");
    fs::create_dir_all(root)?;
    let temporary = root.join(format!("{}.part", protocol::new_id()));
    let mut output = File::create_new(&temporary)?;
    let result = (|| {
        let mut digest = Sha256::new();
        let mut size = 0u64;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read])?;
            digest.update(&buffer[..read]);
            size += read as u64;
        }
        ensure!(
            expected.is_none_or(|bytes| bytes as u64 == size),
            "incomplete upload"
        );
        output.sync_all()?;
        let signature = format!("{:x}", digest.finalize());
        let path = root.join(&id);
        let tx =
            rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
        let original = tx
            .query_row(
                "SELECT name, sha256 FROM chat_uploads WHERE id=?1",
                [&id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((original_name, original_hash)) = original {
            ensure!(
                original_name == name && original_hash == signature,
                Conflict
            );
        } else {
            ensure!(
                !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM artifacts WHERE id=?1)",
                    [&id],
                    |r| r.get::<_, bool>(0)
                )?,
                Conflict
            );
            tx.execute(
                "INSERT INTO chat_uploads(id,name,bytes,sha256) VALUES (?1,?2,?3,?4)",
                params![id, name, size, signature],
            )?;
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
    let mut read = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM chat_uploads WHERE id=?1)")?;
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
    fn retry_keeps_original_bytes_and_rejects_partial_or_changed_uploads() -> Result<()> {
        let root = std::env::temp_dir().join(format!("tend-chat-upload-{}", protocol::new_id()));
        let db = Connection::open_in_memory()?;
        create_tables(&db)?;
        db.execute_batch("CREATE TABLE artifacts(id TEXT PRIMARY KEY)")?;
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
