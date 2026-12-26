//! 笔记的创建与编辑：每次实质修改都会生成版本快照，搜索索引同步更新。

use std::io::Cursor;

use rusqlite::params;

use crate::crypto;
use crate::error::VaultError;
use crate::export::sanitize_segment;
use crate::search;
use crate::vault::Vault;
use crate::versioning;

/// 规范化笔记路径：段清洗 + 自动补 .md
pub fn normalize_path(path: &str) -> String {
    let p = path.trim().trim_start_matches('/');
    let with_md = if p.to_lowercase().ends_with(".md") {
        p.to_string()
    } else {
        format!("{}.md", p)
    };
    with_md
        .split('/')
        .filter(|s| !s.is_empty())
        .map(sanitize_segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// 新建笔记。path 形如 "工作/项目A/标题"（自动补 .md，标题取最后一段）。
/// 返回 (笔记 id, 初始版本号)。
pub fn create_note(vault: &Vault, path: &str, body: &str) -> Result<(String, i64), VaultError> {
    let normalized = normalize_path(path);
    if normalized.is_empty() || normalized == "_.md" {
        return Err(VaultError::Other("路径无效".into()));
    }
    let title = normalized
        .rsplit('/')
        .next()
        .unwrap_or("无标题")
        .trim_end_matches(".md")
        .trim()
        .to_string();
    let title = if title.is_empty() { "无标题".to_string() } else { title };

    let conn = vault.conn();
    let exists: i64 =
        conn.query_row("SELECT COUNT(*) FROM notes WHERE path = ?1", [&normalized], |r| r.get(0))?;
    if exists > 0 {
        return Err(VaultError::Other(format!("笔记已存在: {}", normalized)));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let now = crypto::now_ms();
    conn.execute(
        "INSERT INTO notes(id, path, title, body, created_time, updated_time) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, normalized, title, body, now, now],
    )?;
    let seq = versioning::snapshot(vault, &id, "create", "新建")?;
    search::update_note(vault, &id)?;
    Ok((id, seq))
}

/// 保存正文。内容有变化时生成 trigger=save 的版本并更新索引，返回新版本号；
/// 内容未变化返回 Ok(0)。
pub fn save_note(vault: &Vault, note_id: &str, new_body: &str) -> Result<i64, VaultError> {
    let conn = vault.conn();
    let old: String = conn
        .query_row("SELECT body FROM notes WHERE id = ?1", [note_id], |r| r.get(0))
        .map_err(|_| VaultError::Other(format!("笔记不存在: {}", note_id)))?;
    if old == new_body {
        return Ok(0);
    }
    conn.execute(
        "UPDATE notes SET body = ?2, updated_time = ?3 WHERE id = ?1",
        params![note_id, new_body, crypto::now_ms()],
    )?;
    let seq = versioning::snapshot(vault, note_id, "save", "保存")?;
    search::update_note(vault, note_id)?;
    Ok(seq)
}

/// 某条笔记最新版本的正文（无任何版本时 None）
pub fn latest_version_body(vault: &Vault, note_id: &str) -> Result<Option<String>, VaultError> {
    let r: Result<Vec<u8>, rusqlite::Error> = vault.conn().query_row(
        "SELECT body_zstd FROM note_versions WHERE note_id = ?1 ORDER BY seq DESC LIMIT 1",
        [note_id],
        |r| r.get(0),
    );
    match r {
        Ok(blob) => {
            let s = zstd::decode_all(Cursor::new(&blob))?;
            Ok(Some(String::from_utf8(s).map_err(|e| VaultError::Other(e.to_string()))?))
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// 检查点：为「当前正文 ≠ 最新版本正文」的笔记补快照（锁定/退出时调用）。
/// 返回生成快照的笔记数量。
pub fn checkpoint(vault: &Vault, trigger_kind: &str) -> Result<usize, VaultError> {
    let pairs: Vec<(String, String)> = {
        let conn = vault.conn();
        let mut stmt = conn.prepare("SELECT id, body FROM notes ORDER BY path")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.filter_map(|x| x.ok()).collect()
    };
    let mut n = 0usize;
    for (id, body) in pairs {
        let latest = latest_version_body(vault, &id)?;
        if latest.as_deref() != Some(body.as_str()) {
            versioning::snapshot(vault, &id, trigger_kind, "检查点")?;
            n += 1;
        }
    }
    Ok(n)
}
