//! 同步：把同步包放进一个「哑存储」目标目录（文件系统 / WebDAV，见 sync_target.rs）——
//! 和 Joplin 同步目标同一个思路：所有逻辑在本地，远端只会列目录、读写小文件。
//!
//! 远端布局（按时间追加，不用锁）：
//! `<目标>/inkvault-<保管库id>/sync-<毫秒时间戳>-<设备名>.dtjsync`
//! - 拉取：列出本地没见过的包（sync_seen 表），按时间从旧到新逐个合并
//! - 推送：检查点 → 导出同步包（擦掉目标凭据）→ 上传一个新文件
//! - 清理：远端超过 KEEP_BUNDLES 个包时删最旧的。被删的包都已被删除者合并进它随后推送的包，
//!   落后很多的设备合并最新包就能拿到全部内容
//!
//! 正文合并是 git 式三路合并（merge::reconcile）：基点 = 本地 notes.sync_base（最后一次整合过的
//! 远端状态），推送不改它。两台设备各自离线修改、之后依次同步，靠这个收敛；改了同一处用
//! `<<<<<<< 本机 / ======= / >>>>>>> 另一设备` 标记保留双方。
//! 同步包 = 同一保管库的整库快照，主密钥相同，所以用会话里的主密钥就能打开，不需要再问密码。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};
use serde::Serialize;

use crate::crypto;
use crate::error::VaultError;
use crate::merge::{reconcile_symmetric, Outcome};
use crate::model::{BundleStats, MergeReport, SyncReport};
use crate::notes;
use crate::schema;
use crate::search;
use crate::sync_target::{self, Target, TargetConfig};
use crate::vault::Vault;
use crate::versioning::{add_version, all_versions, body_in_history};

const BUNDLE_MAGIC: &str = "DTJSYNC1 ";
const META_TARGET: &str = "sync.target";
const META_INTERVAL: &str = "sync.interval_secs";
const META_VAULT_ID: &str = "vault.id";
const META_DEVICE: &str = "device.name";
const LAST_SYNC: &str = "last_sync";
/// 上次成功推送的内容指纹（只在推送成功后写；和它一样就不重复上传）
const META_PUSHED_FP: &str = "sync.pushed_fingerprint";
/// 导出同步包时内容的指纹，随包传播：克隆出来的设备据此知道远端已经有自己这份内容
const META_CONTENT_FP: &str = "sync.content_fingerprint";
/// 远端保留的同步包数量（超过就删最旧的）
pub const KEEP_BUNDLES: usize = 10;
/// 自动同步的默认间隔
pub const DEFAULT_INTERVAL_SECS: i64 = 15 * 60;

fn meta_get(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).ok()
}

fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<(), VaultError> {
    conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)", params![key, value])?;
    Ok(())
}

fn temp_path(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "inkvault-{}-{}-{}-{}.db",
        tag,
        std::process::id(),
        crypto::now_ms(),
        n
    ))
}

// ---------------------------------------------------------------- 目标配置

/// 保管库的同步目标（存在加密库里；WebDAV 密码受主密码保护）
pub fn get_target(vault: &Vault) -> Result<Option<TargetConfig>, VaultError> {
    match meta_get(vault.conn(), META_TARGET) {
        None => Ok(None),
        Some(json) => Ok(Some(
            serde_json::from_str(&json).map_err(|e| VaultError::Other(format!("同步目标配置损坏: {}", e)))?,
        )),
    }
}

pub fn set_target(vault: &Vault, cfg: &TargetConfig) -> Result<(), VaultError> {
    let cfg = cfg.normalized()?;
    meta_set(vault.conn(), META_TARGET, &serde_json::to_string(&cfg)?)
}

pub fn clear_target(vault: &Vault) -> Result<(), VaultError> {
    vault.conn().execute("DELETE FROM meta WHERE key = ?1", [META_TARGET])?;
    Ok(())
}

/// 自动同步间隔（秒）；未设置或非法 → 默认 15 分钟
pub fn interval_secs(vault: &Vault) -> i64 {
    meta_get(vault.conn(), META_INTERVAL)
        .and_then(|v| v.parse().ok())
        .filter(|v: &i64| *v >= 60)
        .unwrap_or(DEFAULT_INTERVAL_SECS)
}

pub fn set_interval_secs(vault: &Vault, secs: i64) -> Result<(), VaultError> {
    if secs < 60 {
        return Err(VaultError::Other("同步间隔至少 60 秒".into()));
    }
    meta_set(vault.conn(), META_INTERVAL, &secs.to_string())
}

pub fn last_sync_ms(vault: &Vault) -> Option<i64> {
    meta_get(vault.conn(), LAST_SYNC).and_then(|v| v.parse().ok())
}

/// 保管库的稳定 id（远端子目录名用它；首次调用时生成）
pub fn vault_id(vault: &Vault) -> Result<String, VaultError> {
    if let Some(id) = meta_get(vault.conn(), META_VAULT_ID) {
        return Ok(id);
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    vault
        .conn()
        .execute("INSERT OR IGNORE INTO meta(key, value) VALUES (?1, ?2)", params![META_VAULT_ID, &id])?;
    Ok(meta_get(vault.conn(), META_VAULT_ID).unwrap_or(id))
}

/// 本设备名（出现在同步包文件名和冲突标记里）：环境变量 INKVAULT_DEVICE / 主机名，首次同步后固定
fn device_name(vault: &Vault) -> Result<String, VaultError> {
    if let Some(d) = meta_get(vault.conn(), META_DEVICE) {
        return Ok(d);
    }
    // 桌面启动的 GUI 进程里往往没有 HOSTNAME 这个环境变量，所以最后问系统
    let raw = std::env::var("INKVAULT_DEVICE")
        .or_else(|_| std::env::var("HOSTNAME"))
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .or_else(|_| -> Result<String, std::env::VarError> {
            Ok(gethostname::gethostname().to_string_lossy().into_owned())
        })
        .unwrap_or_else(|_| "device".to_string());
    let name: String = raw.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(32).collect();
    let name = if name.is_empty() { "device".to_string() } else { name };
    meta_set(vault.conn(), META_DEVICE, &name)?;
    Ok(name)
}

/// 给这台设备起名（同步包文件名、冲突标记里用它）。只留字母数字、- 和 _，最多 32 个字符。
pub fn set_device_name(vault: &Vault, name: &str) -> Result<String, VaultError> {
    let cleaned: String =
        name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(32).collect();
    if cleaned.is_empty() {
        return Err(VaultError::Other("设备名至少要有一个字母或数字".into()));
    }
    meta_set(vault.conn(), META_DEVICE, &cleaned)?;
    Ok(cleaned)
}

pub fn device_name_of(vault: &Vault) -> Result<String, VaultError> {
    device_name(vault)
}

// ---------------------------------------------------------------- 同步包读写

/// 拆包头：返回（密钥参数 JSON, 数据库字节）
fn split_bundle(raw: &[u8]) -> Result<(String, Vec<u8>), VaultError> {
    let nl = raw
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(|| VaultError::Other("不是墨匣同步包（缺少包头）".into()))?;
    let header = String::from_utf8_lossy(&raw[..nl]).into_owned();
    let json = header
        .strip_prefix(BUNDLE_MAGIC)
        .ok_or_else(|| VaultError::Other("不是墨匣同步包（包头不匹配）".into()))?;
    if json.trim().is_empty() {
        return Err(VaultError::Other("同步包头部缺少密钥参数".into()));
    }
    Ok((json.trim().to_string(), raw[nl + 1..].to_vec()))
}

/// 导出同步包的字节。先做检查点，确保未快照改动进包；包里不带目标凭据
/// （同步包会上传到服务器本身，不能把服务器的密码带上去）。
pub fn export_bundle_bytes(vault: &Vault) -> Result<Vec<u8>, VaultError> {
    notes::checkpoint(vault, "sync")?;
    let tmp = temp_path("export");
    let r = (|| -> Result<Vec<u8>, VaultError> {
        let tmp_display = tmp.display().to_string().replace('\'', "''");
        vault.conn().execute_batch(&format!("VACUUM INTO '{}';", tmp_display))?;
        {
            let copy = vault.open_copy(&tmp)?;
            copy.execute_batch("DELETE FROM meta WHERE key = 'sync.target'; VACUUM;")?;
        }
        let kdf_json = serde_json::to_string(&crypto::load_kdf_file(&vault.db_path)?)?;
        let db = fs::read(&tmp)?;
        let mut bytes = format!("{}{}\n", BUNDLE_MAGIC, kdf_json).into_bytes();
        bytes.extend_from_slice(&db);
        Ok(bytes)
    })();
    let _ = fs::remove_file(&tmp);
    r
}

/// 导出同步包到文件（手动传输用）。返回包大小（字节）。
pub fn export_bundle(vault: &Vault, bundle_path: &Path) -> Result<i64, VaultError> {
    if bundle_path.exists() {
        return Err(VaultError::Other(format!(
            "同步包已存在: {}（先删除或换名）",
            bundle_path.display()
        )));
    }
    let bytes = export_bundle_bytes(vault)?;
    fs::write(bundle_path, &bytes)?;
    Ok(bytes.len() as i64)
}

/// 把同步包字节展开成工作保管库（db + 密钥参数侧车）。返回打开的保管库和包内统计
fn unpack_bytes(raw: &[u8], work_path: &Path, password: &str) -> Result<(Vault, BundleStats), VaultError> {
    if work_path.exists() {
        return Err(VaultError::Other(format!(
            "目标已存在: {}（换个路径或先删除）",
            work_path.display()
        )));
    }
    let (kdf_json, db) = split_bundle(raw)?;
    if let Some(parent) = work_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(work_path, &db)?;
    fs::write(crypto::kdf_file_path(work_path), kdf_json.as_bytes())?;
    let r = Vault::open(work_path, password).map(|v| {
        // 展开出来的副本已经「见过」包里的状态：包里的正文就是它整合远端的基点
        let _ = v.conn().execute("UPDATE notes SET sync_base = body WHERE sync_base IS NULL", []);
        let st = stats(v.conn());
        (v, st)
    });
    if r.is_err() {
        // 密码错误等：清掉半成品
        let _ = fs::remove_file(work_path);
        let _ = fs::remove_file(crypto::kdf_file_path(work_path));
    }
    r
}

/// 把同步包展开成工作保管库（另一台设备上的本地副本，可直接编辑）
pub fn unpack_bundle(bundle_path: &Path, work_path: &Path, password: &str) -> Result<BundleStats, VaultError> {
    unpack_bytes(&fs::read(bundle_path)?, work_path, password).map(|(_, st)| st)
}

fn stats(conn: &Connection) -> BundleStats {
    let one = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap_or(0) };
    BundleStats {
        notes: one("SELECT COUNT(*) FROM notes"),
        versions: one("SELECT COUNT(*) FROM note_versions"),
        blobs: one("SELECT COUNT(*) FROM blobs"),
    }
}

/// 把一个同步包合并进保管库。包必须是同一保管库的快照（主密钥相同，用会话里的主密钥打开）。
pub fn merge_bytes(vault: &Vault, raw: &[u8]) -> Result<(MergeReport, BundleStats), VaultError> {
    merge_bytes_at(vault, raw, None)
}

/// 同 [`merge_bytes`]，`bundle_ts` 是这个包在远端的毫秒时间戳（文件名里的那个）：
/// 用来判断它比本机的冲突标记更早还是更晚
pub fn merge_bytes_at(
    vault: &Vault,
    raw: &[u8],
    bundle_ts: Option<i64>,
) -> Result<(MergeReport, BundleStats), VaultError> {
    let (_kdf_json, db) = split_bundle(raw)?;
    let tmp_db = temp_path("merge");
    let run = || -> Result<(MergeReport, BundleStats), VaultError> {
        fs::write(&tmp_db, &db)?;
        let src = vault.open_copy(&tmp_db)?;
        // 旧版本导出的包：先补齐 schema
        schema::migrate(&src)?;
        let st = stats(&src);
        let report = merge_from(vault, &src, bundle_ts)?;
        Ok((report, st))
    };
    let result = run();
    let _ = fs::remove_file(&tmp_db);
    result
}

/// 合并一个同步包文件
pub fn merge_bundle(vault: &Vault, bundle_path: &Path) -> Result<(MergeReport, BundleStats), VaultError> {
    let ts = bundle_path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(sync_target::bundle_timestamp);
    merge_bytes_at(vault, &fs::read(bundle_path)?, ts)
}

// ---------------------------------------------------------------- 笔记级合并

/// 保管库里一条笔记的全部字段
#[derive(Clone)]
struct NoteRow {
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
    joplin_base: Option<String>,
    sync_base: Option<String>,
}

const NOTE_COLS: &str = "id, path, title, body, is_todo, todo_due, todo_completed, source, source_url, created_time, updated_time, imported_from, trashed, joplin_base, sync_base";

fn read_note(row: &rusqlite::Row) -> rusqlite::Result<NoteRow> {
    Ok(NoteRow {
        id: row.get(0)?,
        path: row.get(1)?,
        title: row.get(2)?,
        body: row.get(3)?,
        is_todo: row.get(4)?,
        todo_due: row.get(5)?,
        todo_completed: row.get(6)?,
        source: row.get(7)?,
        source_url: row.get(8)?,
        created_time: row.get(9)?,
        updated_time: row.get(10)?,
        imported_from: row.get(11)?,
        trashed: row.get(12)?,
        joplin_base: row.get(13)?,
        sync_base: row.get(14)?,
    })
}

/// 把一段正文存为 merge 版本（历史里已有就不重复）
fn preserve(dst: &Connection, note_id: &str, created_time: i64, name: &str, body: &str) -> Result<(), VaultError> {
    if !body_in_history(dst, note_id, body)? {
        add_version(dst, note_id, created_time, "merge", name, body, "[]")?;
    }
    Ok(())
}



/// 两台设备版本历史里最近的共同正文 = 它们最后一次交换到的状态，也就是三路合并的基点
/// （git 的 merge-base）。每台设备上当过「当前正文」的内容都在版本历史里，拉取时又会把对方的
/// 版本搬过来，所以取两边都有、created_time 最新的那个就行；两边算出来一样，冲突标记才对称。
fn latest_common_body(dst: &Connection, src: &Connection, note_id: &str) -> Result<Option<String>, VaultError> {
    let theirs = all_versions(src, note_id)?;
    if theirs.is_empty() {
        return Ok(None);
    }
    let ours = all_versions(dst, note_id)?;
    let mut best: Option<(i64, &str)> = None;
    for t in &theirs {
        if let Some(t_at) = ours.iter().filter(|o| o.body == t.body).map(|o| o.created_time).max() {
            if best.is_none_or(|(at, _)| t_at > at) {
                best = Some((t_at, t.body.as_str()));
            }
        }
    }
    Ok(best.map(|(_, b)| b.to_string()))
}

/// 一条还没处理完的冲突：合并出标记后的正文、冲突前本机的那一版、当时的基点、产生时间
struct Pending {
    merged_body: String,
    ours_before: String,
    base: Option<String>,
    created_ms: i64,
}

fn read_pending(dst: &Connection, note_id: &str) -> Result<Option<Pending>, VaultError> {
    Ok(dst
        .query_row(
            "SELECT merged_body, ours_before, base, created_ms FROM sync_pending WHERE note_id = ?1",
            [note_id],
            |r| {
                Ok(Pending {
                    merged_body: r.get(0)?,
                    ours_before: r.get(1)?,
                    base: r.get(2)?,
                    created_ms: r.get(3)?,
                })
            },
        )
        .ok())
}

/// 记下一条笔记合并出冲突标记后的正文（以及冲突前本机的版本和基点，供之后更早的包重新合并）
fn set_pending(
    dst: &Connection,
    note_id: &str,
    merged_body: &str,
    ours_before: &str,
    base: Option<&str>,
    created_ms: i64,
) -> Result<(), VaultError> {
    dst.execute(
        "INSERT OR REPLACE INTO sync_pending(note_id, merged_body, ours_before, base, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![note_id, merged_body, ours_before, base, created_ms],
    )?;
    Ok(())
}

/// 正文按冲突标记块拆开：普通文本，或者一个冲突块（两边各自的标签和内容）
#[derive(Debug, Clone, PartialEq)]
pub enum Segment {
    Text(String),
    Conflict {
        first: ConflictSide,
        second: ConflictSide,
        /// 这个块在正文里的原样（没动的块按原样放回去）
        raw: String,
    },
}

/// 冲突块里的一边：标签是标记里的设备名（分不出设备时是「本机」「另一设备」）
#[derive(Debug, Clone, PartialEq)]
pub struct ConflictSide {
    pub label: String,
    pub text: String,
}

/// 把带冲突标记的正文拆成「普通文本 / 冲突块」。`<<<<<<< X` 到 `=======` 是第一边，到 `>>>>>>> Y`
/// 是第二边。没有闭合的标记当普通文字，不丢内容。
pub fn split_conflicts(body: &str) -> Vec<Segment> {
    enum St {
        Text,
        First,
        Second,
    }
    let mut out = Vec::new();
    let mut text = String::new();
    let (mut l1, mut c1, mut c2) = (String::new(), String::new(), String::new());
    let mut raw = String::new();
    let mut st = St::Text;
    for line in body.split_inclusive('\n') {
        let t = line.strip_suffix('\n').unwrap_or(line);
        let t = t.strip_suffix('\r').unwrap_or(t);
        match st {
            St::Text => {
                if let Some(label) = t.strip_prefix("<<<<<<< ") {
                    l1 = label.trim().to_string();
                    c1.clear();
                    c2.clear();
                    raw = format!("<<<<<<< {}\n", l1);
                    st = St::First;
                } else {
                    text.push_str(line);
                }
            }
            St::First => {
                if t == "=======" {
                    raw.push_str(line);
                    st = St::Second;
                } else {
                    c1.push_str(line);
                    raw.push_str(line);
                }
            }
            St::Second => {
                if let Some(label) = t.strip_prefix(">>>>>>> ") {
                    raw.push_str(line);
                    if !text.is_empty() {
                        out.push(Segment::Text(std::mem::take(&mut text)));
                    }
                    out.push(Segment::Conflict {
                        first: ConflictSide { label: std::mem::take(&mut l1), text: std::mem::take(&mut c1) },
                        second: ConflictSide { label: label.trim().to_string(), text: std::mem::take(&mut c2) },
                        raw: std::mem::take(&mut raw),
                    });
                    st = St::Text;
                } else {
                    c2.push_str(line);
                    raw.push_str(line);
                }
            }
        }
    }
    // 没闭合的块：原样当文字
    if !matches!(st, St::Text) {
        text.push_str(&format!("<<<<<<< {}\n", l1));
        text.push_str(&c1);
        if matches!(st, St::Second) {
            text.push_str("=======\n");
            text.push_str(&c2);
        }
    }
    if !text.is_empty() {
        out.push(Segment::Text(text));
    }
    out
}

/// 正文里是否有冲突标记块
pub fn has_conflict_markers(body: &str) -> bool {
    split_conflicts(body).iter().any(|s| matches!(s, Segment::Conflict { .. }))
}

/// 冲突块的个数
pub fn count_conflicts(body: &str) -> usize {
    split_conflicts(body).iter().filter(|s| matches!(s, Segment::Conflict { .. })).count()
}

/// 采用某一边：`block` 是冲突块序号（从 0 数；None = 全部），`take_first` 为真取 `<<<<<<<` 那边。
/// 其他没点到的块原样保留。块序号越界返回 None。
pub fn resolve_conflicts(body: &str, block: Option<usize>, take_first: bool) -> Option<String> {
    let segments = split_conflicts(body);
    let n = segments.iter().filter(|s| matches!(s, Segment::Conflict { .. })).count();
    if block.is_some_and(|i| i >= n) {
        return None;
    }
    let mut out = String::new();
    let mut k = 0usize;
    for seg in segments {
        match seg {
            Segment::Text(t) => out.push_str(&t),
            Segment::Conflict { first, second, raw } => {
                if block.is_none_or(|i| i == k) {
                    out.push_str(&if take_first { first.text } else { second.text });
                } else {
                    out.push_str(&raw);
                }
                k += 1;
            }
        }
    }
    Some(out)
}

/// 带冲突标记的正文按「只留前一边 / 只留后一边」还原出的两个版本。
/// 用来判断对方的正文是不是已经把本机这一边合进去了。
fn conflict_variants(body: &str) -> (Option<String>, Option<String>) {
    let (mut v1, mut v2) = (String::new(), String::new());
    let mut found = false;
    for seg in split_conflicts(body) {
        match seg {
            Segment::Text(t) => {
                v1.push_str(&t);
                v2.push_str(&t);
            }
            Segment::Conflict { first, second, .. } => {
                found = true;
                v1.push_str(&first.text);
                v2.push_str(&second.text);
            }
        }
    }
    if found { (Some(v1), Some(v2)) } else { (None, None) }
}

/// 还带着冲突标记、尚未处理的笔记路径（合并报告之外，随时可查）
pub fn pending_conflicts(vault: &Vault) -> Result<Vec<String>, VaultError> {
    let mut stmt = vault.conn().prepare(
        "SELECT n.path FROM sync_pending p JOIN notes n ON n.id = p.note_id \
         WHERE n.trashed = 0 AND n.body = p.merged_body ORDER BY n.path",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.filter_map(|x| x.ok()).collect())
}

/// 一套冲突标记算哪一刻产生的（`sync_pending.created_ms`，决定之后来的包是「对方处理过的进展」
/// 还是「对方还没见过这个冲突的旧状态」）。正文和包里的一模一样 = 对方也带着这套标记，
/// 就以对方的时间为准，再早也早不过本机已经记着的那次；本机刚合并出来的则以现在为准。
fn pending_created(body_is_remote: bool, remote_at: i64, known_since: Option<i64>) -> i64 {
    let now = crypto::now_ms();
    if !body_is_remote {
        return now;
    }
    known_since.into_iter().fold(now.min(remote_at), |t, k| t.min(k))
}

/// 从包里复制某条笔记的全部版本（seq 顺延到本地最大值之后）。
/// 时间戳和正文都相同的版本视为同一个（两台设备各自经历的共同历史），不重复搬入。
fn copy_versions(dst: &Connection, src: &Connection, note_id: &str) -> Result<usize, VaultError> {
    let mut have: Vec<(i64, String)> =
        all_versions(dst, note_id)?.into_iter().map(|v| (v.created_time, v.body)).collect();
    let mut n = 0usize;
    for v in all_versions(src, note_id)? {
        if have.iter().any(|(ct, b)| *ct == v.created_time && *b == v.body) {
            continue;
        }
        add_version(dst, note_id, v.created_time, &v.trigger_kind, &v.name, &v.body, &v.attachments_json)?;
        have.push((v.created_time, v.body));
        n += 1;
    }
    Ok(n)
}

fn write_row(dst: &Connection, r: &NoteRow) -> Result<(), VaultError> {
    dst.execute(
        "UPDATE notes SET path=?2, title=?3, body=?4, is_todo=?5, todo_due=?6, todo_completed=?7, source=?8, source_url=?9, created_time=?10, updated_time=?11, imported_from=?12, trashed=?13, joplin_base=?14, sync_base=?15 WHERE id=?1",
        params![r.id, r.path, r.title, r.body, r.is_todo, r.todo_due, r.todo_completed, r.source, r.source_url, r.created_time, r.updated_time, r.imported_from, r.trashed, r.joplin_base, r.sync_base],
    )?;
    Ok(())
}

fn merge_from(vault: &Vault, src: &Connection, bundle_ts: Option<i64>) -> Result<MergeReport, VaultError> {
    let dst = vault.conn();
    dst.execute_batch("BEGIN")?;
    match merge_in_tx(vault, dst, src, bundle_ts) {
        Ok(r) => {
            dst.execute_batch("COMMIT")?;
            Ok(r)
        }
        Err(e) => {
            let _ = dst.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

fn merge_in_tx(vault: &Vault, dst: &Connection, src: &Connection, bundle_ts: Option<i64>) -> Result<MergeReport, VaultError> {
    // 本地先检查点：合并比较基于已提交状态
    notes::checkpoint(vault, "sync")?;
    let mut report = MergeReport {
        notes_scanned: src.query_row("SELECT COUNT(*) FROM notes", [], |r| r.get::<_, i64>(0))? as usize,
        ..MergeReport::default()
    };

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

    // 用户已经在别处处理掉的冲突（正文不再等于带标记的那版）顺手清掉
    dst.execute(
        "DELETE FROM sync_pending WHERE NOT EXISTS (SELECT 1 FROM notes n WHERE n.id = sync_pending.note_id AND n.body = sync_pending.merged_body)",
        [],
    )?;

    // ---- 笔记级合并：正文走 git 式三路合并，其余字段 updated_time 新者为准 ----
    // 索引只重建内容真的变了的笔记：全量重建要把所有正文重新分词（真实库 365 篇要 1 秒多），
    // 而合并通常只动几篇
    let mut index: Vec<(String, bool)> = Vec::new();
    let src_notes: Vec<NoteRow> = {
        let mut stmt = src.prepare(&format!("SELECT {} FROM notes", NOTE_COLS))?;
        let rows = stmt.query_map([], read_note)?;
        rows.filter_map(|x| x.ok()).collect()
    };
    // 冲突标记里两边的顺序按设备名排：两台设备各自合并同一个冲突，结果逐字相同
    let local_device = device_name(vault)?;
    let remote_device = meta_get(src, META_DEVICE);
    let (ours_label, theirs_label) = match &remote_device {
        // 同名（同一台机器的两个副本 / 旧包）：分不出先后，就用本机 / 另一设备
        Some(r) if r != &local_device => (local_device.as_str(), r.as_str()),
        _ => ("本机", "另一设备"),
    };
    let ours_first = remote_device.as_deref().is_none_or(|r| local_device.as_str() <= r);

    for n in &src_notes {
        let local: Option<NoteRow> = dst
            .query_row(&format!("SELECT {} FROM notes WHERE id = ?1", NOTE_COLS), [&n.id], read_note)
            .ok();
        match local {
            None => {
                // 远端新增：整条搬入（含版本）；它的正文就是本机第一次见到的远端状态
                let mut new = n.clone();
                new.sync_base = Some(n.body.clone());
                dst.execute(
                    "INSERT INTO notes(id, path, title, body, is_todo, todo_due, todo_completed, source, source_url, created_time, updated_time, imported_from, trashed, joplin_base, sync_base) \
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                    params![new.id, new.path, new.title, new.body, new.is_todo, new.todo_due, new.todo_completed, new.source, new.source_url, new.created_time, new.updated_time, new.imported_from, new.trashed, new.joplin_base, new.sync_base],
                )?;
                copy_versions(dst, src, &n.id)?;
                if has_conflict_markers(&n.body) {
                    let remote_at = bundle_ts.unwrap_or(0).max(n.updated_time);
                    let created = pending_created(true, remote_at, None);
                    set_pending(dst, &n.id, &n.body, "", None, created)?;
                }
                index.push((n.id.clone(), n.trashed == 1));
                report.added += 1;
            }
            Some(mut cur) => {
                let remote_newer = n.updated_time > cur.updated_time;
                // 基点要在搬远端版本之前算（只看两边各自经历过的历史）
                let base = latest_common_body(dst, src, &n.id)?;
                let base_known = base.is_some() || cur.sync_base.is_some();
                // 远端版本先搬过来：采用远端正文时，它的最新版本可能已经在里面
                copy_versions(dst, src, &n.id)?;
                let local_before = cur.body.clone();
                let (title_before, trashed_before) = (cur.title.clone(), cur.trashed);
                // 上次合并留下的冲突标记：正文还是它 = 用户还没处理
                let pending = read_pending(dst, &n.id)?;
                let pending_open = pending.as_ref().is_some_and(|p| p.merged_body == cur.body);
                let remote_at = bundle_ts.unwrap_or(0).max(n.updated_time);
                // Unchanged：正文没动，冲突前本机的那一版和基点照旧留着
                let mut keeps_pending_memory = false;
                if pending.is_some() && !pending_open {
                    dst.execute("DELETE FROM sync_pending WHERE note_id = ?1", [&n.id])?;
                }
                // 本次合并眼里「本机这一边」和基点：正常就是现行正文和历史里算出的基点
                let mut ours = cur.body.clone();
                let mut base_used: Option<String> = base.clone().or(cur.sync_base.clone());
                let mut outcome = match pending.as_ref().filter(|_| pending_open) {
                    Some(p) => {
                        if n.body == cur.body {
                            Outcome::Unchanged
                        } else if remote_at > p.created_ms {
                            // 对方在这个冲突之后又推了新状态（多半是已经处理好的）：本机没动过，直接取代
                            Outcome::TakeTheirs
                        } else {
                            // 这个包比本机的冲突还早，对方不可能见过它：拿冲突前本机的那一版和它重新合并，
                            // 既不套娃，本机的修改也不会丢
                            ours = p.ours_before.clone();
                            base_used = p.base.clone().or(base).or(cur.sync_base.clone());
                            reconcile_symmetric(
                                base_used.as_deref(),
                                &ours,
                                &n.body,
                                cur.updated_time,
                                n.updated_time,
                                ours_label,
                                theirs_label,
                                ours_first,
                            )
                        }
                    }
                    None => reconcile_symmetric(
                        base_used.as_deref(),
                        &ours,
                        &n.body,
                        cur.updated_time,
                        n.updated_time,
                        ours_label,
                        theirs_label,
                        ours_first,
                    ),
                };
                // 对方的正文已经把本机这一边合进去了（对方先处理了同一个冲突）：直接采用，
                // 不再套一层标记
                if let Outcome::Merged { conflicted: true, .. } = outcome {
                    let (v1, v2) = conflict_variants(&n.body);
                    if v1.as_deref() == Some(ours.as_str()) || v2.as_deref() == Some(ours.as_str()) {
                        outcome = Outcome::TakeTheirs;
                    }
                }
                let mut body_counted = false;
                match outcome {
                    Outcome::Unchanged => {
                        keeps_pending_memory = true;
                        if !base_known && cur.body != n.body {
                            // 基点未知、按时间保留了本机正文：远端的存为版本，不丢
                            preserve(dst, &n.id, n.updated_time, "合并：来自另一设备", &n.body)?;
                            report.conflict_preserved += 1;
                            body_counted = true;
                        }
                    }
                    Outcome::TakeTheirs => {
                        preserve(dst, &n.id, cur.updated_time, "合并：保留本机", &local_before)?;
                        // 基点未知时本机正文可能也是改过的：按时间输了，但已存为版本，算「保留」而非单纯采用
                        if !base_known && cur.body != n.body {
                            report.conflict_preserved += 1;
                        }
                        cur.body = n.body.clone();
                        cur.updated_time = n.updated_time;
                        // 采用的正文要进历史：之后它成为基点，三路合并靠它
                        if notes::latest_version_body(vault, &n.id)?.as_deref() != Some(cur.body.as_str()) {
                            add_version(dst, &n.id, n.updated_time, "merge", "来自另一设备的修改", &cur.body, "[]")?;
                        }
                        report.applied += 1;
                        body_counted = true;
                        // 采用的正文带着冲突标记：这处冲突还没人处理，要告诉用户
                        if has_conflict_markers(&cur.body) {
                            report.conflicted += 1;
                            report.conflicted_paths.push(cur.path.clone());
                        }
                    }
                    Outcome::Merged { body, conflicted } => {
                        preserve(dst, &n.id, cur.updated_time, "合并前的本机版本", &local_before)?;
                        let name = if conflicted {
                            "合并另一设备的修改（含冲突标记，需手动处理）"
                        } else {
                            "合并另一设备的修改"
                        };
                        add_version(dst, &n.id, crypto::now_ms(), "merge", name, &body, "[]")?;
                        if conflicted {
                            report.conflicted += 1;
                            report.conflicted_paths.push(cur.path.clone());
                        } else {
                            report.merged += 1;
                        }
                        cur.body = body;
                        cur.updated_time = crypto::now_ms();
                        body_counted = true;
                    }
                }
                // 回收站/恢复/标题/待办这些状态 updated_time 新者为准（删除、恢复靠它传递）
                let mut state_changed = false;
                if remote_newer {
                    // 路径若被其他笔记占用则保留本机路径
                    let taken: i64 = dst.query_row(
                        "SELECT COUNT(*) FROM notes WHERE path = ?1 AND id != ?2",
                        params![n.path, n.id],
                        |r| r.get(0),
                    )?;
                    let new_path = if taken > 0 { cur.path.clone() } else { n.path.clone() };
                    state_changed = new_path != cur.path
                        || n.title != cur.title
                        || n.is_todo != cur.is_todo
                        || n.todo_due != cur.todo_due
                        || n.todo_completed != cur.todo_completed
                        || n.source != cur.source
                        || n.source_url != cur.source_url
                        || n.created_time != cur.created_time
                        || n.imported_from != cur.imported_from
                        || n.trashed != cur.trashed
                        || n.joplin_base != cur.joplin_base;
                    cur.path = new_path;
                    cur.title = n.title.clone();
                    cur.is_todo = n.is_todo;
                    cur.todo_due = n.todo_due;
                    cur.todo_completed = n.todo_completed;
                    cur.source = n.source.clone();
                    cur.source_url = n.source_url.clone();
                    cur.created_time = n.created_time;
                    cur.imported_from = n.imported_from.clone();
                    cur.trashed = n.trashed;
                    cur.joplin_base = n.joplin_base.clone();
                    cur.updated_time = cur.updated_time.max(n.updated_time);
                }
                if !body_counted {
                    if state_changed {
                        report.applied += 1;
                    } else {
                        report.unchanged += 1;
                    }
                }
                // 整合过的远端状态成为新的基点；正文里还带冲突标记 = 还没处理完，记下来
                //（连同冲突前本机的版本和基点，之后来的更早的包要拿它们重新合并）
                cur.sync_base = Some(n.body.clone());
                write_row(dst, &cur)?;
                if has_conflict_markers(&cur.body) {
                    let open = pending.as_ref().filter(|_| pending_open);
                    let (ours_before, base_kept) = match open {
                        Some(p) if keeps_pending_memory => (p.ours_before.clone(), p.base.clone()),
                        _ => (ours.clone(), base_used.clone()),
                    };
                    let created = pending_created(
                        cur.body == n.body,
                        remote_at,
                        open.map(|p| p.created_ms),
                    );
                    set_pending(dst, &n.id, &cur.body, &ours_before, base_kept.as_deref(), created)?;
                } else {
                    dst.execute("DELETE FROM sync_pending WHERE note_id = ?1", [&n.id])?;
                }
                if cur.body != local_before || cur.title != title_before || cur.trashed != trashed_before {
                    index.push((n.id.clone(), cur.trashed == 1));
                }
            }
        }
    }
    for (id, trashed) in &index {
        if *trashed {
            search::remove_note(vault, id)?;
        } else {
            search::update_note(vault, id)?;
        }
    }

    dst.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES ('last_sync', ?1)",
        [crypto::now_ms().to_string()],
    )?;
    Ok(report)
}

// ---------------------------------------------------------------- 拉取 / 推送

/// 同步时访问保管库的方式。CLI 直接传 `&Vault`；GUI 在后台线程里同步，网络请求期间
/// 不能占着会话锁（会让界面卡住），所以只在真正读写保管库的瞬间借一下——每调一次
/// `with_vault` 加一次锁。会话已锁定时返回 [`VaultError::Locked`]，同步静默中止。
pub trait VaultAccess {
    fn with_vault<T>(&self, f: &mut dyn FnMut(&Vault) -> Result<T, VaultError>) -> Result<T, VaultError>;
}

impl VaultAccess for Vault {
    fn with_vault<T>(&self, f: &mut dyn FnMut(&Vault) -> Result<T, VaultError>) -> Result<T, VaultError> {
        f(self)
    }
}

fn seen_set(vault: &Vault) -> Result<HashSet<String>, VaultError> {
    let mut stmt = vault.conn().prepare("SELECT name FROM sync_seen")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.filter_map(|x| x.ok()).collect())
}

fn mark_seen(vault: &Vault, name: &str) -> Result<(), VaultError> {
    vault.conn().execute(
        "INSERT OR REPLACE INTO sync_seen(name, merged_at) VALUES (?1, ?2)",
        params![name, crypto::now_ms()],
    )?;
    Ok(())
}

/// 打开本保管库在目标上的目录
pub fn open_target(vault: &Vault, cfg: &TargetConfig) -> Result<Box<dyn Target>, VaultError> {
    sync_target::open_vault_dir(cfg, &vault_id(vault)?)
}

/// 目录里本地还没合并过的同步包，按时间从旧到新
pub fn unseen_bundles(target: &dyn Target, seen: &HashSet<String>) -> Result<Vec<String>, VaultError> {
    let mut names = target.list()?;
    sync_target::sort_bundles(&mut names);
    Ok(names.into_iter().filter(|n| !seen.contains(n)).collect())
}

/// 新推送的同步包文件名：`sync-<毫秒时间戳>-<设备名>-<随机后缀>.dtjsync`
/// （后缀防止同名设备同一毫秒各推一个包时互相覆盖）
pub fn new_bundle_name(vault: &Vault) -> Result<String, VaultError> {
    let suffix: String = (0..4).map(|_| format!("{:x}", rand::random::<u8>() & 0xf)).collect();
    Ok(format!("sync-{}-{}-{}.dtjsync", crypto::now_ms(), device_name(vault)?, suffix))
}

/// 保管库内容指纹：笔记、附件、版本、链接这些「会被同步的数据」的哈希（不含 meta 里的
/// 本机配置和同步状态，也不含 joplin_base / sync_base 这类只在本机用的合并基点）。
/// 用来判断自上次推送以来有没有变化——没变就不上传重复的包。
pub fn content_fingerprint(vault: &Vault) -> Result<String, VaultError> {
    use rusqlite::types::Value;
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let conn = vault.conn();
    for sql in [
        "SELECT id, path, title, body, is_todo, todo_due, todo_completed, source, source_url, created_time, updated_time, imported_from, trashed FROM notes ORDER BY id",
        "SELECT hash, size FROM blobs ORDER BY hash",
        "SELECT note_id, seq, created_time, trigger_kind, name, body_zstd, attachments_json FROM note_versions ORDER BY note_id, seq",
        "SELECT id, blob_hash, filename, title, mime, file_extension, size FROM resources_meta ORDER BY id",
        "SELECT note_id, resource_id FROM note_resources ORDER BY note_id, resource_id",
        "SELECT note_id, target_id, kind, cnt FROM links ORDER BY note_id, target_id, kind",
        "SELECT revision_id, parent_id, item_id, item_type, title_diff, body_diff, metadata_diff, created_time, updated_time FROM joplin_revisions_raw ORDER BY revision_id",
    ] {
        let mut stmt = conn.prepare(sql)?;
        let ncols = stmt.column_count();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            for i in 0..ncols {
                match row.get::<_, Value>(i)? {
                    Value::Null => h.update(b"N;"),
                    Value::Integer(x) => {
                        h.update(b"I");
                        h.update(x.to_le_bytes());
                    }
                    Value::Real(x) => {
                        h.update(b"R");
                        h.update(x.to_bits().to_le_bytes());
                    }
                    Value::Text(t) => {
                        h.update(b"T");
                        h.update((t.len() as u64).to_le_bytes());
                        h.update(t.as_bytes());
                    }
                    Value::Blob(b) => {
                        h.update(b"B");
                        h.update((b.len() as u64).to_le_bytes());
                        h.update(&b);
                    }
                }
            }
            h.update(b"|");
        }
    }
    Ok(crypto::hex_encode(&h.finalize()))
}

/// 远端超过 KEEP_BUNDLES 个包时删最旧的（只删本地已合并过的，别的设备刚推的留给下次拉取）。
/// 返回删掉的个数。
pub fn prune(target: &dyn Target, seen: &HashSet<String>) -> Result<usize, VaultError> {
    let mut names = target.list()?;
    sync_target::sort_bundles(&mut names);
    let mut pruned = 0usize;
    if names.len() > KEEP_BUNDLES {
        for old in &names[..names.len() - KEEP_BUNDLES] {
            if seen.contains(old) {
                target.delete(old)?;
                pruned += 1;
            }
        }
    }
    Ok(pruned)
}

/// 拉取：合并所有没见过的同步包。返回（合并的包数, 合计统计）。
/// 下载不占会话锁；每个包合并时才借一下保管库。
pub fn pull<A: VaultAccess>(access: &A, cfg: &TargetConfig) -> Result<(usize, MergeReport), VaultError> {
    let target = access.with_vault(&mut |v| open_target(v, cfg))?;
    target.ensure_dir()?;
    let seen = access.with_vault(&mut |v| seen_set(v))?;
    let names = unseen_bundles(target.as_ref(), &seen)?;
    let mut total = MergeReport::default();
    for name in &names {
        let raw = target.get(name)?;
        let ts = sync_target::bundle_timestamp(name);
        let (rep, _) = access
            .with_vault(&mut |v| merge_bytes_at(v, &raw, ts))
            .map_err(|e| match e {
                // 整次拉取中止（之前合并过的包保持有效），别的保管库的包不能混进来
                VaultError::ForeignBundle => VaultError::Other(format!(
                    "同步包 {} 不属于这个保管库（主密钥不匹配），请把它从同步目录移走后再试",
                    name
                )),
                other => other,
            })?;
        access.with_vault(&mut |v| mark_seen(v, name))?;
        total.add(&rep);
    }
    // 一次补好几个包时，靠后的包可能已经把前面包带来的冲突处理掉了（对方手动解决后又推了一次）：
    // 报告里只留拉取结束后仍带标记的
    if !total.conflicted_paths.is_empty() {
        let still: HashSet<String> =
            access.with_vault(&mut |v| pending_conflicts(v))?.into_iter().collect();
        total.conflicted_paths.retain(|p| still.contains(p));
        total.conflicted = total.conflicted_paths.len();
    }
    Ok((names.len(), total))
}

/// 一次推送的信息（`name` 为 None 表示自上次推送以来没有变化、没有上传）
#[derive(Debug, Clone, Serialize)]
pub struct PushInfo {
    pub name: Option<String>,
    pub bytes: i64,
    pub pruned: usize,
}

/// 推送：检查点 → 导出（不带目标凭据）→ 上传 → 清理旧包。
/// 远端已有包且本地内容和上次推送的一样时不上传（定时同步空跑不浪费流量）。
pub fn push<A: VaultAccess>(access: &A, cfg: &TargetConfig) -> Result<PushInfo, VaultError> {
    let target = access.with_vault(&mut |v| open_target(v, cfg))?;
    target.ensure_dir()?;
    let remote_empty = target.list()?.is_empty();
    // 先检查点：之后算的指纹、写进包里的指纹和导出的内容才是同一份
    let fingerprint =
        access.with_vault(&mut |v| -> Result<String, VaultError> { notes::checkpoint(v, "sync")?; content_fingerprint(v) })?;
    let already_pushed = access
        .with_vault(&mut |v| Ok(meta_get(v.conn(), META_PUSHED_FP).as_deref() == Some(fingerprint.as_str())))?;
    if !remote_empty && already_pushed {
        access.with_vault(&mut |v| meta_set(v.conn(), LAST_SYNC, &crypto::now_ms().to_string()))?;
        return Ok(PushInfo { name: None, bytes: 0, pruned: 0 });
    }
    access.with_vault(&mut |v| meta_set(v.conn(), META_CONTENT_FP, &fingerprint))?;
    let bytes = access.with_vault(&mut |v| export_bundle_bytes(v))?;
    let name = access.with_vault(&mut |v| new_bundle_name(v))?;
    target.put(&name, &bytes)?;
    let seen = access.with_vault(&mut |v| -> Result<HashSet<String>, VaultError> {
        mark_seen(v, &name)?;
        meta_set(v.conn(), META_PUSHED_FP, &fingerprint)?;
        seen_set(v)
    })?;
    let pruned = prune(target.as_ref(), &seen)?;
    access.with_vault(&mut |v| meta_set(v.conn(), LAST_SYNC, &crypto::now_ms().to_string()))?;
    Ok(PushInfo { name: Some(name), bytes: bytes.len() as i64, pruned })
}

/// 同步进行到哪一步了（界面显示进度用）
#[derive(Debug, Clone, Copy, Serialize)]
pub enum Stage {
    Pull,
    Push,
}

/// 拉取 + 推送
pub fn run<A: VaultAccess>(access: &A) -> Result<SyncReport, VaultError> {
    run_with(access, &mut |_| {})
}

/// 带进度回调的 [`run`]
pub fn run_with<A: VaultAccess>(access: &A, progress: &mut dyn FnMut(Stage)) -> Result<SyncReport, VaultError> {
    let cfg = access
        .with_vault(&mut |v| get_target(v))?
        .ok_or_else(|| VaultError::Other("未配置同步目标（先 sync-setup）".into()))?;
    let mut report = SyncReport::default();
    progress(Stage::Pull);
    let (pulled, merge) = pull(access, &cfg)?;
    report.pulled = pulled;
    report.merge = merge;
    progress(Stage::Push);
    let pushed = push(access, &cfg)?;
    report.pushed_name = pushed.name;
    report.pushed_bytes = pushed.bytes;
    report.pruned = pushed.pruned;
    report.finished_at = crypto::now_ms();
    access.with_vault(&mut |v| meta_set(v.conn(), "last_sync_report", &serde_json::to_string(&report)?))?;
    Ok(report)
}

// ---------------------------------------------------------------- 新设备克隆

/// 目标根目录下的一个保管库（新设备建库时列出来选）
#[derive(Debug, Clone, Serialize)]
pub struct VaultOnTarget {
    pub id: String,
    /// 这个保管库目录里现有的同步包数
    pub bundles: usize,
}

/// 目标上现有的保管库（`inkvault-<id>` 子目录），按 id 排序。只读，不创建任何目录。
pub fn list_vaults_on_target(cfg: &TargetConfig) -> Result<Vec<VaultOnTarget>, VaultError> {
    let cfg = cfg.normalized()?;
    if let TargetConfig::Filesystem { path } = &cfg {
        if !path.is_dir() {
            return Err(VaultError::Other(format!("文件夹不存在: {}", path.display())));
        }
    }
    let root = sync_target::open_root(&cfg)?;
    let mut dirs: Vec<String> =
        root.list_dirs()?.into_iter().filter(|d| d.starts_with("inkvault-")).collect();
    dirs.sort();
    let mut out = Vec::new();
    for d in dirs {
        let id = d.trim_start_matches("inkvault-").to_string();
        let bundles = sync_target::open_vault_dir(&cfg, &id).and_then(|t| t.list()).map(|v| v.len()).unwrap_or(0);
        out.push(VaultOnTarget { id, bundles });
    }
    Ok(out)
}

/// 新设备：从目标上最新的同步包建一个本地保管库，并把目标配置写进去。
/// 目标上有多个保管库目录时要指定 vault_id。
pub fn clone_from_target(
    cfg: &TargetConfig,
    new_path: &Path,
    password: &str,
    vault_id: Option<&str>,
) -> Result<(PathBuf, BundleStats), VaultError> {
    let (_, st) = clone_from_target_opened(cfg, new_path, password, vault_id)?;
    Ok((new_path.to_path_buf(), st))
}

/// [`clone_from_target`]，返回建好并打开的保管库（省得调用方再解一次密码）。
/// 设备名不沿用包里带来的（那是对方设备的）：这台设备默认用自己的主机名，
/// 之后可用 [`set_device_name`] 改。
pub fn clone_from_target_opened(
    cfg: &TargetConfig,
    new_path: &Path,
    password: &str,
    vault_id: Option<&str>,
) -> Result<(Vault, BundleStats), VaultError> {
    let root = sync_target::open_root(cfg)?;
    root.ensure_dir()?;
    let dir = match vault_id {
        Some(id) => sync_target::vault_dir_name(id),
        None => {
            let dirs: Vec<String> =
                root.list_dirs()?.into_iter().filter(|d| d.starts_with("inkvault-")).collect();
            if dirs.is_empty() {
                return Err(VaultError::Other("目标目录里还没有任何墨匣同步数据".into()));
            }
            if dirs.len() > 1 {
                return Err(VaultError::Other(format!(
                    "目标目录里有多个保管库，请用 --vault-id 指定一个: {}",
                    dirs.iter()
                        .map(|d| d.trim_start_matches("inkvault-").to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
            dirs[0].clone()
        }
    };
    let id = dir.trim_start_matches("inkvault-").to_string();
    let target = sync_target::open_vault_dir(cfg, &id)?;
    let mut names = target.list()?;
    sync_target::sort_bundles(&mut names);
    let newest = names.last().cloned().ok_or_else(|| VaultError::Other("目标目录里还没有同步包".into()))?;
    let bytes = target.get(&newest)?;
    let (v, st) = unpack_bytes(&bytes, new_path, password)?;
    // 最新的包已包含更早的包的全部内容：现有的包都算见过，不重复合并
    for name in &names {
        mark_seen(&v, name)?;
    }
    // 克隆来源的那个包就在远端：内容没变就不必再推
    if let Some(fp) = meta_get(v.conn(), META_CONTENT_FP) {
        meta_set(v.conn(), META_PUSHED_FP, &fp)?;
    }
    set_target(&v, cfg)?;
    v.conn().execute("DELETE FROM meta WHERE key = ?1", [META_DEVICE])?;
    Ok((v, st))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "L1\nL2\n<<<<<<< laptop\n本机改\n多行\n=======\n另一设备改\n>>>>>>> phone\nL3\n";

    #[test]
    fn split_into_text_and_conflict_blocks() {
        let segs = split_conflicts(BODY);
        assert_eq!(
            segs,
            vec![
                Segment::Text("L1\nL2\n".into()),
                Segment::Conflict {
                    first: ConflictSide { label: "laptop".into(), text: "本机改\n多行\n".into() },
                    second: ConflictSide { label: "phone".into(), text: "另一设备改\n".into() },
                    raw: "<<<<<<< laptop\n本机改\n多行\n=======\n另一设备改\n>>>>>>> phone\n".into(),
                },
                Segment::Text("L3\n".into()),
            ]
        );
        assert_eq!(count_conflicts(BODY), 1);
        assert!(has_conflict_markers(BODY));
        assert!(!has_conflict_markers("L1\nL2\n"));
    }

    /// 没闭合的标记当普通文字，内容不丢
    #[test]
    fn unterminated_block_stays_as_text() {
        let body = "a\n<<<<<<< x\nb\n=======\nc\n";
        assert_eq!(split_conflicts(body), vec![Segment::Text(body.into())]);
        assert!(!has_conflict_markers(body));
        let body = "a\n<<<<<<< x\nb\n";
        assert_eq!(split_conflicts(body), vec![Segment::Text(body.into())]);
    }

    /// 末尾没有换行的冲突块也能识别
    #[test]
    fn conflict_at_eof_without_newline() {
        let body = "a\n<<<<<<< x\nb\n=======\nc\n>>>>>>> y";
        assert_eq!(count_conflicts(body), 1);
        let segs = split_conflicts(body);
        match &segs[1] {
            Segment::Conflict { first, second, .. } => {
                assert_eq!(first.text, "b\n");
                assert_eq!(second.text, "c\n");
            }
            _ => panic!("应为冲突块"),
        }
    }

    #[test]
    fn resolve_takes_one_side_and_keeps_other_blocks() {
        // 只处理第 0 块：采用第二边
        assert_eq!(resolve_conflicts(BODY, Some(0), false).as_deref(), Some("L1\nL2\n另一设备改\nL3\n"));
        assert_eq!(resolve_conflicts(BODY, None, true).as_deref(), Some("L1\nL2\n本机改\n多行\nL3\n"));
        // 两块：只动第 1 块，第 0 块原样保留
        let two = format!("{}{}L4\n", BODY, "<<<<<<< a\nA\n=======\nB\n>>>>>>> b\n");
        assert_eq!(count_conflicts(&two), 2);
        assert_eq!(
            resolve_conflicts(&two, Some(1), false).as_deref(),
            Some("L1\nL2\n<<<<<<< laptop\n本机改\n多行\n=======\n另一设备改\n>>>>>>> phone\nL3\nB\nL4\n")
        );
        assert!(resolve_conflicts(&two, Some(2), true).is_none(), "块序号越界");
        // 没有冲突的正文原样返回
        assert_eq!(resolve_conflicts("plain\n", None, true).as_deref(), Some("plain\n"));
    }

    #[test]
    fn variants_match_resolution() {
        let (v1, v2) = conflict_variants(BODY);
        assert_eq!(v1, resolve_conflicts(BODY, None, true));
        assert_eq!(v2, resolve_conflicts(BODY, None, false));
        assert_eq!(conflict_variants("plain"), (None, None));
    }
}

