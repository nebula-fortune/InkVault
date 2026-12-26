use rusqlite::{params, Connection};

use crate::crypto;
use crate::error::VaultError;

pub const SCHEMA_VERSION: &str = "1";

pub const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS notes (
    id TEXT PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL DEFAULT '',
    is_todo INTEGER NOT NULL DEFAULT 0,
    todo_due INTEGER NOT NULL DEFAULT 0,
    todo_completed INTEGER NOT NULL DEFAULT 0,
    source TEXT NOT NULL DEFAULT '',
    source_url TEXT NOT NULL DEFAULT '',
    created_time INTEGER NOT NULL DEFAULT 0,
    updated_time INTEGER NOT NULL DEFAULT 0,
    imported_from TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS blobs (hash TEXT PRIMARY KEY, size INTEGER NOT NULL, data BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS resources_meta (
    id TEXT PRIMARY KEY,
    blob_hash TEXT NOT NULL,
    filename TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    mime TEXT NOT NULL DEFAULT '',
    file_extension TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS note_resources (
    note_id TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    PRIMARY KEY (note_id, resource_id)
);
CREATE TABLE IF NOT EXISTS note_versions (
    note_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    created_time INTEGER NOT NULL,
    trigger_kind TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    body_zstd BLOB NOT NULL,
    attachments_json TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY (note_id, seq)
);
CREATE TABLE IF NOT EXISTS links (
    note_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    cnt INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (note_id, target_id, kind)
);
CREATE TABLE IF NOT EXISTS joplin_revisions_raw (
    revision_id TEXT PRIMARY KEY,
    parent_id TEXT NOT NULL DEFAULT '',
    item_id TEXT NOT NULL,
    item_type INTEGER NOT NULL DEFAULT 0,
    title_diff TEXT NOT NULL DEFAULT '',
    body_diff TEXT NOT NULL DEFAULT '',
    metadata_diff TEXT NOT NULL DEFAULT '',
    created_time INTEGER NOT NULL DEFAULT 0,
    updated_time INTEGER NOT NULL DEFAULT 0
);
CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(note_id UNINDEXED, title_t, body_t);
"#;

pub fn init(conn: &Connection) -> Result<(), VaultError> {
    conn.execute_batch(SCHEMA_SQL)?;
    let kv: [(&str, String); 3] = [
        ("vault.format", SCHEMA_VERSION.to_string()),
        ("vault.created_at", crypto::now_ms().to_string()),
        ("app.version", env!("CARGO_PKG_VERSION").to_string()),
    ];
    for (k, v) in &kv {
        conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)", params![k, v])?;
    }
    Ok(())
}
