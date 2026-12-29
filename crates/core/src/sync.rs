//! 同步第一阶段：同步包。
//!
//! 同步包 = 单文件传输产物，自描述：
//! ```text
//! DTJSYNC1 <密钥参数 JSON（一行）>\n<SQLCipher 数据库字节>
//! ```
//! 密钥参数（盐/blob）明文放在包头——攻击者拿到包只能离线爆破密码
//! （Argon2id 128MiB 门槛），与保管库+侧车文件的暴露模型一致。
//!
//! 工作流：sync-export 导出包 → 网盘/Syncthing 传输 → sync-unpack 展开成
//! 工作保管库（编辑）→ sync-export 再导出 → sync-merge 并回任何一份副本。
//! 合并按笔记对账：updated_time 新者为正文，输家内容自动存为 merge 版本，
//! 双方内容都不会丢。

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use rusqlite::params;

use crate::crypto;
use crate::error::VaultError;
use crate::model::{BundleStats, MergeReport};
use crate::notes;
use crate::search;
use crate::vault::Vault;

const BUNDLE_MAGIC: &str = "DTJSYNC1 ";

/// 导出同步包（先做检查点，确保未快照改动进包）。返回包大小（字节）。
pub fn export_bundle(vault: &Vault, bundle_path: &Path) -> Result<i64, VaultError> {
    if bundle_path.exists() {
        return Err(VaultError::Other(format!(
            "同步包已存在: {}（先删除或换名）",
            bundle_path.display()
        )));
    }
    notes::checkpoint(vault, "sync")?;
    // VACUUM INTO 到临时文件，再与包头拼成单文件
    let tmp = bundle_path.with_extension("tmpdb");
    let tmp_display = tmp.display().to_string().replace('\'', "''");
    vault.conn().execute_batch(&format!("VACUUM INTO '{}';", tmp_display))?;
    let kdf_json = serde_json::to_string(&crypto::load_kdf_file(&vault.db_path)?)?;
    let db = fs::read(&tmp)?;
    let _ = fs::remove_file(&tmp);
    let mut out = String::new();
    out.push_str(BUNDLE_MAGIC);
    out.push_str(&kdf_json);
    out.push('\n');
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(&db);
    fs::write(bundle_path, &bytes)?;
    Ok(bytes.len() as i64)
}

/// 解析同步包：返回（密钥参数 JSON, 数据库字节）
fn read_bundle(bundle_path: &Path) -> Result<(String, Vec<u8>), VaultError> {
    let raw = fs::read(bundle_path)?;
    let nl = raw
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(|| VaultError::Other("不是 dtj 同步包（缺少包头）".into()))?;
    let header = String::from_utf8_lossy(&raw[..nl]).into_owned();
    let json = header
        .strip_prefix(BUNDLE_MAGIC)
        .ok_or_else(|| VaultError::Other("不是 dtj 同步包（包头不匹配）".into()))?;
    if json.trim().is_empty() {
        return Err(VaultError::Other("同步包头部缺少密钥参数".into()));
    }
    Ok((json.trim().to_string(), raw[nl + 1..].to_vec()))
}

/// 把同步包展开成工作保管库（db + 密钥参数侧车），返回包内统计
pub fn unpack_bundle(
    bundle_path: &Path,
    work_path: &Path,
    password: &str,
) -> Result<BundleStats, VaultError> {
    if work_path.exists() {
        return Err(VaultError::Other(format!(
            "目标已存在: {}（换个路径或先删除）",
            work_path.display()
        )));
    }
    let (kdf_json, db) = read_bundle(bundle_path)?;
    if let Some(parent) = work_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(work_path, &db)?;
    fs::write(crypto::kdf_file_path(work_path), kdf_json.as_bytes())?;
    let r = Vault::open(work_path, password).map(|v| {
        let st = crate::sync::stats(&v);
        st
    });
    if r.is_err() {
        // 密码错误等：清掉半成品
        let _ = fs::remove_file(work_path);
        let _ = fs::remove_file(crypto::kdf_file_path(work_path));
    }
    r
}

fn stats(vault: &Vault) -> BundleStats {
    let one = |sql: &str| -> i64 {
        vault
            .conn()
            .query_row(sql, [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
    };
    BundleStats {
        notes: one("SELECT COUNT(*) FROM notes"),
        versions: one("SELECT COUNT(*) FROM note_versions"),
        blobs: one("SELECT COUNT(*) FROM blobs"),
    }
}

/// 合并同步包到保管库。远端较新者为正文，输家内容自动存为 merge 版本。
pub fn merge_bundle(
    vault: &Vault,
    bundle_path: &Path,
    password: &str,
) -> Result<(MergeReport, BundleStats), VaultError> {
    // 把包展开到临时文件再按保管库打开
    let tmp_db: PathBuf = std::env::temp_dir().join(format!(
        "dtj-merge-{}-{}.db",
        std::process::id(),
        crypto::now_ms()
    ));
    let tmp_side = crypto::kdf_file_path(&tmp_db);
    let run = || -> Result<(MergeReport, BundleStats), VaultError> {
        let (kdf_json, db) = read_bundle(bundle_path)?;
        fs::write(&tmp_db, &db)?;
        fs::write(&tmp_side, kdf_json.as_bytes())?;
        let bundle = Vault::open(&tmp_db, password)?;
        let st = stats(&bundle);
        let report = merge_from(vault, &bundle)?;
        Ok((report, st))
    };
    let result = run();
    let _ = fs::remove_file(&tmp_db);
    let _ = fs::remove_file(&tmp_side);
    result
}

fn merge_from(vault: &Vault, bundle: &Vault) -> Result<MergeReport, VaultError> {
    // 本地先检查点：合并比较基于已提交状态
    notes::checkpoint(vault, "sync")?;
    let dst = vault.conn();
    let src = bundle.conn();
    let mut report = MergeReport::default();
    report.notes_scanned =
        src.query_row("SELECT COUNT(*) FROM notes", [], |r| r.get::<_, i64>(0))? as usize;

    // ---- 附件与元数据：内容寻址，幂等并入 ----
    let before: i64 = dst.query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))?;
    {
        let mut stmt = src.prepare("SELECT hash, size, data FROM blobs")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Vec<u8>>(2)?,
            ))
        })?;
        for row in rows.filter_map(|x| x.ok()) {
            dst.execute(
                "INSERT OR IGNORE INTO blobs(hash, size, data) VALUES (?1, ?2, ?3)",
                params![row.0, row.1, row.2],
            )?;
        }
    }
    let after: i64 = dst.query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))?;
    report.blobs_added = (after - before) as usize;
    for (table, cols) in [
        (
            "resources_meta",
            "id, blob_hash, filename, title, mime, file_extension, size",
        ),
        ("note_resources", "note_id, resource_id"),
        ("links", "note_id, target_id, kind, cnt"),
        (
            "joplin_revisions_raw",
            "revision_id, parent_id, item_id, item_type, title_diff, body_diff, metadata_diff, created_time, updated_time",
        ),
    ] {
        let ncols = cols.split(',').count();
        let mut stmt = src.prepare(&format!("SELECT {} FROM {}", cols, table))?;
        let rows = stmt.query_map([], |r| {
            (0..ncols)
                .map(|i| r.get::<_, rusqlite::types::Value>(i))
                .collect::<Result<Vec<_>, _>>()
        })?;
        for row in rows.filter_map(|x| x.ok()) {
            let placeholders: Vec<String> = (1..=ncols).map(|i| format!("?{}", i)).collect();
            let sql = format!(
                "INSERT OR IGNORE INTO {}({}) VALUES ({})",
                table,
                cols,
                placeholders.join(", ")
            );
            let refs: Vec<&rusqlite::types::Value> = row.iter().collect();
            dst.execute(&sql, rusqlite::params_from_iter(refs))?;
        }
    }

    // ---- 笔记级合并 ----
    #[derive(Debug)]
    struct SrcNote {
        id: String,
        path: String,
        title: String,
        body: String,
        is_todo: i64,
        todo_due: i64,
        todo_completed: i64,
        source: String,
        source_url: String,
        created_time: i64,
        updated_time: i64,
        imported_from: String,
        trashed: i64,
        /// 最近一次对账时 Joplin 的正文；NULL = 未知（原样传递，不能变成空串）
        joplin_base: Option<String>,
    }
    let src_notes: Vec<SrcNote> = {
        let mut stmt = src.prepare(
            "SELECT id, path, title, body, COALESCE(is_todo,0), COALESCE(todo_due,0), COALESCE(todo_completed,0), \
             COALESCE(source,''), COALESCE(source_url,''), COALESCE(created_time,0), COALESCE(updated_time,0), \
             COALESCE(imported_from,''), COALESCE(trashed,0), joplin_base FROM notes",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SrcNote {
                id: r.get(0)?,
                path: r.get(1)?,
                title: r.get(2)?,
                body: r.get(3)?,
                is_todo: r.get(4)?,
                todo_due: r.get(5)?,
                todo_completed: r.get(6)?,
                source: r.get(7)?,
                source_url: r.get(8)?,
                created_time: r.get(9)?,
                updated_time: r.get(10)?,
                imported_from: r.get(11)?,
                trashed: r.get(12)?,
                joplin_base: r.get(13)?,
            })
        })?;
        rows.filter_map(|x| x.ok()).collect()
    };

    /// 把某条笔记的某个正文存为 merge 版本（冲突双保留的载体）
    fn add_merge_version(
        vault: &Vault,
        note_id: &str,
        body: &str,
        created_time: i64,
        name: &str,
    ) -> Result<i64, VaultError> {
        let z = zstd::encode_all(Cursor::new(body.as_bytes()), 3)?;
        let seq: i64 = vault.conn().query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM note_versions WHERE note_id = ?1",
            [note_id],
            |r| r.get(0),
        )?;
        vault.conn().execute(
            "INSERT INTO note_versions(note_id, seq, created_time, trigger_kind, name, body_zstd, attachments_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![note_id, seq, created_time, "merge", name, z, "[]"],
        )?;
        Ok(seq)
    }

    /// 从包里复制某条笔记的全部版本（seq 顺延到本地最大值之后）
    fn copy_versions(
        vault: &Vault,
        src: &rusqlite::Connection,
        note_id: &str,
    ) -> Result<usize, VaultError> {
        let base: i64 = vault.conn().query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM note_versions WHERE note_id = ?1",
            [note_id],
            |r| r.get(0),
        )?;
        let mut stmt = src.prepare(
            "SELECT seq, created_time, trigger_kind, name, body_zstd, attachments_json FROM note_versions WHERE note_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map([note_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Vec<u8>>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        let mut n = 0usize;
        for (seq, ct, tk, name, z, att) in rows.filter_map(|x| x.ok()) {
            vault.conn().execute(
                "INSERT OR IGNORE INTO note_versions(note_id, seq, created_time, trigger_kind, name, body_zstd, attachments_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![note_id, base + seq, ct, tk, name, z, att],
            )?;
            n += 1;
        }
        Ok(n)
    }

    for n in &src_notes {
        let local: Option<(i64, String, String)> = dst
            .query_row(
                "SELECT updated_time, body, path FROM notes WHERE id = ?1",
                [&n.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();

        match local {
            None => {
                // 远端新增：整条搬入（含版本）
                dst.execute(
                    "INSERT INTO notes(id, path, title, body, is_todo, todo_due, todo_completed, source, source_url, created_time, updated_time, imported_from, trashed, joplin_base) \
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
                    params![n.id, n.path, n.title, n.body, n.is_todo, n.todo_due, n.todo_completed,
                            n.source, n.source_url, n.created_time, n.updated_time, n.imported_from, n.trashed, n.joplin_base],
                )?;
                copy_versions(vault, src, &n.id)?;
                search::update_note(vault, &n.id)?;
                report.added += 1;
            }
            Some((local_updated, local_body, local_path)) => {
                let bodies_differ = local_body != n.body;
                if n.updated_time > local_updated {
                    // 远端较新：远端为正文；本地正文若不同，先存为 merge 版本再覆盖
                    if bodies_differ {
                        add_merge_version(vault, &n.id, &local_body, local_updated, "合并：保留本地")?;
                        report.conflict_preserved += 1;
                    }
                    // 路径若被其他笔记占用则保留本地路径
                    let taken: i64 = dst.query_row(
                        "SELECT COUNT(*) FROM notes WHERE path = ?1 AND id != ?2",
                        params![n.path, n.id],
                        |r| r.get(0),
                    )?;
                    let new_path = if taken > 0 { local_path.clone() } else { n.path.clone() };
                    dst.execute(
                        "UPDATE notes SET path=?2, title=?3, body=?4, is_todo=?5, todo_due=?6, todo_completed=?7, source=?8, source_url=?9, created_time=?10, updated_time=?11, imported_from=?12, trashed=?13, joplin_base=?14 WHERE id=?1",
                        params![n.id, new_path, n.title, n.body, n.is_todo, n.todo_due, n.todo_completed,
                                n.source, n.source_url, n.created_time, n.updated_time, n.imported_from, n.trashed, n.joplin_base],
                    )?;
                    copy_versions(vault, src, &n.id)?;
                    search::update_note(vault, &n.id)?;
                    report.applied += 1;
                } else if n.updated_time < local_updated {
                    // 本地较新：若双方正文不同，把远端内容存为 merge 版本
                    if bodies_differ {
                        add_merge_version(vault, &n.id, &n.body, n.updated_time, "合并：来自另一设备")?;
                        report.conflict_preserved += 1;
                    }
                    report.unchanged += 1;
                } else {
                    // 同一时刻但正文不同：极罕见分叉，保双方
                    if bodies_differ {
                        add_merge_version(vault, &n.id, &n.body, n.updated_time, "合并：分叉保留")?;
                        report.conflict_preserved += 1;
                    }
                    report.unchanged += 1;
                }
            }
        }
    }

    search::rebuild_index(vault)?;
    vault.conn().execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES ('last_sync', ?1)",
        [crypto::now_ms().to_string()],
    )?;
    Ok(report)
}
