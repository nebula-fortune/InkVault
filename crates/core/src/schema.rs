use rusqlite::{params, Connection};

use crate::crypto;
use crate::error::VaultError;

pub const SCHEMA_VERSION: &str = "4";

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
    imported_from TEXT NOT NULL DEFAULT '',
    trashed INTEGER NOT NULL DEFAULT 0,
    joplin_base TEXT,
    sync_base TEXT
);
CREATE TABLE IF NOT EXISTS sync_seen (
    name TEXT PRIMARY KEY,
    merged_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sync_pending (
    note_id TEXT PRIMARY KEY,
    merged_body TEXT NOT NULL,
    ours_before TEXT NOT NULL,
    base TEXT,
    created_ms INTEGER NOT NULL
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
    migrate(conn)?;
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

/// 就地迁移旧格式库到当前 schema（保持向后兼容）。建库与每次打开时都会调用。
pub fn migrate(conn: &Connection) -> Result<(), VaultError> {
    let fmt: String = conn
        .query_row("SELECT value FROM meta WHERE key = 'vault.format'", [], |r| r.get(0))
        .unwrap_or_else(|_| "1".to_string());
    let fmt: u32 = fmt.parse().unwrap_or(1);
    if fmt >= 4 {
        return Ok(());
    }
    // v1 → v2：notes 增加 trashed 列（软删除）
    if fmt < 2 {
        add_column(conn, "ALTER TABLE notes ADD COLUMN trashed INTEGER NOT NULL DEFAULT 0;")?;
    }
    // v2 → v3：notes 增加 joplin_base 列（最近一次对账时 Joplin 的正文 = 三路合并的基点；
    // NULL = 未知，导入时从历史推导后写回）
    if fmt < 3 {
        add_column(conn, "ALTER TABLE notes ADD COLUMN joplin_base TEXT;")?;
    }
    // v3 → v4：notes 增加 sync_base 列（最后一次整合过的远端正文 = 设备间三路合并的基点，
    // NULL = 从未整合过）；sync_seen 表记录已合并过的同步包；sync_pending 表记下合并出冲突
    // 标记的正文（正文还是它 = 用户还没处理）
    if fmt < 4 {
        add_column(conn, "ALTER TABLE notes ADD COLUMN sync_base TEXT;")?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sync_seen (name TEXT PRIMARY KEY, merged_at INTEGER NOT NULL); \
         CREATE TABLE IF NOT EXISTS sync_pending (note_id TEXT PRIMARY KEY, merged_body TEXT NOT NULL, ours_before TEXT NOT NULL, base TEXT, created_ms INTEGER NOT NULL);",
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES ('vault.format', ?1)",
        [SCHEMA_VERSION],
    )?;
    Ok(())
}

/// 加一列；列已存在（上次迁移中断后重跑）视为成功
fn add_column(conn: &Connection, sql: &str) -> Result<(), VaultError> {
    if let Err(e) = conn.execute_batch(sql) {
        let msg = e.to_string();
        if !msg.contains("duplicate column") {
            return Err(VaultError::Other(format!("schema 迁移失败: {}", msg)));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 模拟 v1 旧库：无 trashed/joplin_base/sync_base 列、meta 格式=1，迁移后应补上列并升到当前版本
    #[test]
    fn migrate_v1_to_current() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE notes (id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, title TEXT);
            INSERT INTO meta(key, value) VALUES ('vault.format', '1');
            INSERT INTO notes(id, path, title) VALUES ('n1', 'x.md', '旧库笔记');
            "#,
        )
        .unwrap();
        migrate(&conn).unwrap();
        let cnt: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM notes WHERE trashed = 0 AND joplin_base IS NULL AND sync_base IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cnt, 1);
        assert_current(&conn);
        // 幂等
        migrate(&conn).unwrap();
    }

    /// v2 库（已有 trashed）只补后面两列和 sync_seen 表
    #[test]
    fn migrate_v2_to_current() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE notes (id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, title TEXT, trashed INTEGER NOT NULL DEFAULT 0);
            INSERT INTO meta(key, value) VALUES ('vault.format', '2');
            INSERT INTO notes(id, path, title, trashed) VALUES ('n1', 'x.md', 'v2 笔记', 1);
            "#,
        )
        .unwrap();
        migrate(&conn).unwrap();
        let trashed: i64 =
            conn.query_row("SELECT trashed FROM notes WHERE id = 'n1'", [], |r| r.get(0)).unwrap();
        assert_eq!(trashed, 1);
        assert_current(&conn);
    }

    /// v3 库（已有 joplin_base）只补 sync_base 列和 sync_seen 表，原有数据不动
    #[test]
    fn migrate_v3_to_current() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE notes (id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, title TEXT, trashed INTEGER NOT NULL DEFAULT 0, joplin_base TEXT);
            INSERT INTO meta(key, value) VALUES ('vault.format', '3');
            INSERT INTO notes(id, path, title, joplin_base) VALUES ('n1', 'x.md', 'v3 笔记', '基点');
            "#,
        )
        .unwrap();
        migrate(&conn).unwrap();
        let (base, sync_base): (String, Option<String>) = conn
            .query_row("SELECT joplin_base, sync_base FROM notes WHERE id = 'n1'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(base, "基点");
        assert_eq!(sync_base, None);
        assert_current(&conn);
    }

    fn assert_current(conn: &Connection) {
        let fmt: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'vault.format'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fmt, SCHEMA_VERSION);
        conn.execute("INSERT INTO sync_seen(name, merged_at) VALUES ('x', 1)", []).unwrap();
    }
}
