use std::io::Cursor;

use rusqlite::params;

use crate::crypto;
use crate::error::VaultError;
use crate::model::{AttachmentRef, VersionInfo};
use crate::search;
use crate::vault::Vault;

/// 为笔记当前正文创建一个版本快照（zstd 压缩）
pub fn snapshot(vault: &Vault, note_id: &str, trigger_kind: &str, name: &str) -> Result<i64, VaultError> {
    let conn = vault.conn();
    let body: String = conn
        .query_row("SELECT body FROM notes WHERE id = ?1", [note_id], |r| r.get(0))
        .map_err(|_| VaultError::Other(format!("笔记不存在: {}", note_id)))?;
    let z = zstd::encode_all(Cursor::new(body.as_bytes()), 3)?;
    let seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM note_versions WHERE note_id = ?1",
        [note_id],
        |r| r.get(0),
    )?;
    let atts = current_attachments(vault, note_id)?;
    let att_json = serde_json::to_string(&atts)?;
    conn.execute(
        "INSERT INTO note_versions(note_id, seq, created_time, trigger_kind, name, body_zstd, attachments_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![note_id, seq, crypto::now_ms(), trigger_kind, name, z, att_json],
    )?;
    Ok(seq)
}

fn current_attachments(vault: &Vault, note_id: &str) -> Result<Vec<AttachmentRef>, VaultError> {
    let mut stmt = vault.conn().prepare(
        "SELECT r.id, r.blob_hash, r.filename, r.file_extension FROM note_resources nr JOIN resources_meta r ON r.id = nr.resource_id WHERE nr.note_id = ?1",
    )?;
    let rows = stmt.query_map([note_id], |r| {
        let id: String = r.get(0)?;
        let hash: String = r.get(1)?;
        let filename: String = r.get(2)?;
        let ext: String = r.get(3)?;
        let filename = if filename.trim().is_empty() {
            if ext.is_empty() { id.clone() } else { format!("{}.{}", id, ext) }
        } else {
            filename
        };
        Ok(AttachmentRef { id, hash, filename })
    })?;
    Ok(rows.filter_map(|x| x.ok()).collect())
}

pub fn list_versions(vault: &Vault, note_id: &str) -> Result<Vec<VersionInfo>, VaultError> {
    let mut stmt = vault.conn().prepare(
        "SELECT note_id, seq, created_time, trigger_kind, name, LENGTH(body_zstd) FROM note_versions WHERE note_id = ?1 ORDER BY seq",
    )?;
    let rows = stmt.query_map([note_id], |r| {
        Ok(VersionInfo {
            note_id: r.get(0)?,
            seq: r.get(1)?,
            created_time: r.get(2)?,
            trigger_kind: r.get(3)?,
            name: r.get(4)?,
            size: r.get(5)?,
        })
    })?;
    Ok(rows.filter_map(|x| x.ok()).collect())
}

pub fn version_body(vault: &Vault, note_id: &str, seq: i64) -> Result<String, VaultError> {
    let blob: Vec<u8> = vault
        .conn()
        .query_row(
            "SELECT body_zstd FROM note_versions WHERE note_id = ?1 AND seq = ?2",
            params![note_id, seq],
            |r| r.get(0),
        )
        .map_err(|_| VaultError::Other(format!("版本不存在: {} #{}", note_id, seq)))?;
    let s = zstd::decode_all(Cursor::new(&blob))?;
    String::from_utf8(s).map_err(|e| VaultError::Other(e.to_string()))
}

/// 恢复 = 以历史版本内容覆盖当前正文，并生成一个 trigger=restore 的新版本
pub fn restore(vault: &Vault, note_id: &str, seq: i64) -> Result<i64, VaultError> {
    let body = version_body(vault, note_id, seq)?;
    vault.conn().execute(
        "UPDATE notes SET body = ?2, updated_time = ?3 WHERE id = ?1",
        params![note_id, body, crypto::now_ms()],
    )?;
    let new_seq = snapshot(vault, note_id, "restore", &format!("恢复自 #{}", seq))?;
    search::update_note(vault, note_id)?;
    Ok(new_seq)
}

/// 两段文本的统一 diff（无文件头，上下文半径默认 3 行）
pub fn unified_diff(a: &str, b: &str) -> String {
    use similar::TextDiff;
    TextDiff::from_lines(a, b).unified_diff().to_string()
}

/// 历史版本 vs 当前正文
pub fn diff_version_to_current(vault: &Vault, note_id: &str, seq: i64) -> Result<String, VaultError> {
    let old = version_body(vault, note_id, seq)?;
    let current: String = vault
        .conn()
        .query_row("SELECT body FROM notes WHERE id = ?1", [note_id], |r| r.get(0))
        .map_err(|_| VaultError::Other(format!("笔记不存在: {}", note_id)))?;
    Ok(unified_diff(&old, &current))
}

/// 两个历史版本之间
pub fn diff_versions(vault: &Vault, note_id: &str, seq_a: i64, seq_b: i64) -> Result<String, VaultError> {
    let a = version_body(vault, note_id, seq_a)?;
    let b = version_body(vault, note_id, seq_b)?;
    Ok(unified_diff(&a, &b))
}
