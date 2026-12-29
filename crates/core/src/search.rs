use std::sync::OnceLock;

use jieba_rs::Jieba;
use rusqlite::params;

use crate::error::VaultError;
use crate::vault::Vault;

/// jieba 预分词 + FTS5（unicode61）：中文按词索引，英文按小写词索引
pub fn tokenize(text: &str) -> String {
    static JIEBA: OnceLock<Jieba> = OnceLock::new();
    let jb = JIEBA.get_or_init(Jieba::new);
    let mut out: Vec<String> = Vec::new();
    for t in jb.cut(text, true) {
        let t = t.trim();
        if t.is_empty() {
            continue;
        }
        if !t.chars().any(|c| c.is_alphanumeric()) {
            continue;
        }
        out.push(t.to_lowercase());
    }
    out.join(" ")
}

pub fn rebuild_index(vault: &Vault) -> Result<usize, VaultError> {
    let conn = vault.conn();
    conn.execute("DELETE FROM notes_fts", [])?;
    let mut sel = conn.prepare("SELECT id, title, body FROM notes WHERE trashed = 0 ORDER BY path")?;
    let mut ins = conn.prepare("INSERT INTO notes_fts(note_id, title_t, body_t) VALUES (?1, ?2, ?3)")?;
    let mut rows = sel.query([])?;
    let mut n = 0usize;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let title: String = row.get(1)?;
        let body: String = row.get(2)?;
        ins.execute(params![id, tokenize(&title), tokenize(&body)])?;
        n += 1;
    }
    Ok(n)
}

/// 把一条笔记移出索引（进了回收站）
pub fn remove_note(vault: &Vault, note_id: &str) -> Result<(), VaultError> {
    vault.conn().execute("DELETE FROM notes_fts WHERE note_id = ?1", [note_id])?;
    Ok(())
}

pub fn update_note(vault: &Vault, note_id: &str) -> Result<(), VaultError> {
    let conn = vault.conn();
    conn.execute("DELETE FROM notes_fts WHERE note_id = ?1", [note_id])?;
    let r: (String, String) = conn
        .query_row("SELECT title, body FROM notes WHERE id = ?1", [note_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|_| VaultError::Other(format!("笔记不存在: {}", note_id)))?;
    conn.execute(
        "INSERT INTO notes_fts(note_id, title_t, body_t) VALUES (?1, ?2, ?3)",
        params![note_id, tokenize(&r.0), tokenize(&r.1)],
    )?;
    Ok(())
}

/// 返回 (id, path, title)
pub fn search(vault: &Vault, query: &str, limit: usize) -> Result<Vec<(String, String, String)>, VaultError> {
    let terms: Vec<String> = tokenize(query)
        .split_whitespace()
        .filter(|t| !t.contains('"'))
        .map(|t| format!("\"{}\"", t))
        .collect();
    if terms.is_empty() {
        return Ok(vec![]);
    }
    let match_q = terms.join(" AND ");
    let mut stmt = vault.conn().prepare(
        "SELECT notes.id, notes.path, notes.title FROM notes_fts JOIN notes ON notes.id = notes_fts.note_id \
         WHERE notes_fts MATCH ?1 AND notes.trashed = 0 ORDER BY rank LIMIT ?2",
    )?;
    let rows =
        stmt.query_map(params![match_q, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.filter_map(|x| x.ok()).collect())
}
