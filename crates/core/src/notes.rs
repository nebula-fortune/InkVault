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

/// 自动保存草稿：更新当前正文与搜索索引，但**不生成版本**——版本里程碑由
/// 显式保存（save_note）和检查点（checkpoint，锁定/空闲超时触发）产生。
/// 返回是否有变化。
pub fn autosave_note(vault: &Vault, note_id: &str, new_body: &str) -> Result<bool, VaultError> {
    let conn = vault.conn();
    let old: String = conn
        .query_row("SELECT body FROM notes WHERE id = ?1", [note_id], |r| r.get(0))
        .map_err(|_| VaultError::Other(format!("笔记不存在: {}", note_id)))?;
    if old == new_body {
        return Ok(false);
    }
    conn.execute(
        "UPDATE notes SET body = ?2, updated_time = ?3 WHERE id = ?1",
        params![note_id, new_body, crypto::now_ms()],
    )?;
    search::update_note(vault, note_id)?;
    Ok(true)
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

/// 软删除：移入回收站（路径改写到 .__trash/ 前缀），从搜索索引移除，历史保留。
/// 更新 updated_time，让删除状态在同步合并时参与新旧判定。
pub fn delete_note(vault: &Vault, note_id: &str) -> Result<(), VaultError> {
    let conn = vault.conn();
    let path: String = conn
        .query_row(
            "SELECT path FROM notes WHERE id = ?1 AND trashed = 0",
            [note_id],
            |r| r.get(0),
        )
        .map_err(|_| VaultError::Other(format!("笔记不存在（或已在回收站）: {}", note_id)))?;
    conn.execute(
        "UPDATE notes SET trashed = 1, path = ?2, updated_time = ?3 WHERE id = ?1",
        params![note_id, format!(".__trash/{}", path), crypto::now_ms()],
    )?;
    conn.execute("DELETE FROM notes_fts WHERE note_id = ?1", [note_id])?;
    Ok(())
}

/// 从回收站恢复。若原路径已被新笔记占用，文件名追加「(已恢复)」。返回恢复后的路径。
/// 同样更新 updated_time（恢复动作在同步时也参与新旧判定）。
pub fn restore_note(vault: &Vault, note_id: &str) -> Result<String, VaultError> {
    let conn = vault.conn();
    let trash_path: String = conn
        .query_row(
            "SELECT path FROM notes WHERE id = ?1 AND trashed = 1",
            [note_id],
            |r| r.get(0),
        )
        .map_err(|_| VaultError::Other(format!("回收站中没有这条笔记: {}", note_id)))?;
    let original = trash_path.strip_prefix(".__trash/").unwrap_or(&trash_path).to_string();
    let exists = |p: &str| -> Result<bool, VaultError> {
        Ok(conn.query_row("SELECT COUNT(*) FROM notes WHERE path = ?1", [p], |r| r.get::<_, i64>(0))? > 0)
    };
    let mut final_path = original.clone();
    if exists(&final_path)? {
        let stem = original.strip_suffix(".md").unwrap_or(&original);
        let mut i = 2;
        loop {
            let suffix = if i == 2 { " (已恢复)".to_string() } else { format!(" (已恢复 {})", i) };
            final_path = format!("{}{}.md", stem, suffix);
            if !exists(&final_path)? {
                break;
            }
            i += 1;
        }
    }
    conn.execute(
        "UPDATE notes SET trashed = 0, path = ?2, updated_time = ?3 WHERE id = ?1",
        params![note_id, final_path, crypto::now_ms()],
    )?;
    search::update_note(vault, note_id)?;
    Ok(final_path)
}

/// 回收站清单：(id, 路径, 标题, 更新时间)
pub fn list_trashed(vault: &Vault) -> Result<Vec<(String, String, String, i64)>, VaultError> {
    let conn = vault.conn();
    let mut stmt = conn.prepare(
        "SELECT id, path, title, updated_time FROM notes WHERE trashed = 1 ORDER BY path",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })?;
    Ok(rows.filter_map(|x| x.ok()).collect())
}

/// 检查点：为「当前正文 ≠ 最新版本正文」的笔记补快照（锁定/退出时调用）。
/// 回收站里的笔记跳过。返回生成快照的笔记数量。
pub fn checkpoint(vault: &Vault, trigger_kind: &str) -> Result<usize, VaultError> {
    let pairs: Vec<(String, String)> = {
        let conn = vault.conn();
        let mut stmt = conn.prepare("SELECT id, body FROM notes WHERE trashed = 0 ORDER BY path")?;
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
