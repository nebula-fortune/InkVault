use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use regex::Regex;
use rusqlite::{params, Connection, OpenFlags};

use crate::crypto::sha256_hex;
use crate::error::VaultError;
use crate::joplin_diff;
use crate::model::{AttachmentRef, DryRunStats, ImportReport, ReplayStats};
use crate::search;
use crate::vault::Vault;
use crate::export::sanitize_segment;

const LINK_RE_SRC: &str = r"\]\(:/([0-9a-fA-F]{32})\)";

pub struct ImportOptions {
    pub resources_dir: Option<PathBuf>,
    pub import_trashed: bool,
}

fn link_re() -> Result<Regex, VaultError> {
    Regex::new(LINK_RE_SRC).map_err(|e| VaultError::Other(e.to_string()))
}

fn open_source(path: &Path) -> Result<Connection, VaultError> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let have: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('notes', 'folders', 'resources')",
        [],
        |r| r.get(0),
    )?;
    if have < 3 {
        return Err(VaultError::Other(
            "源文件不是 Joplin 数据库（缺少 notes/folders/resources 表）".into(),
        ));
    }
    Ok(conn)
}

fn collect_ids(conn: &Connection, sql: &str) -> Result<HashSet<String>, VaultError> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.filter_map(|x| x.ok()).collect())
}

pub fn dry_run(src_db: &Path, resources_dir: Option<&Path>) -> Result<DryRunStats, VaultError> {
    let conn = open_source(src_db)?;
    let one = |sql: &str| -> Result<i64, VaultError> { Ok(conn.query_row(sql, [], |r| r.get(0))?) };

    let mut st = DryRunStats::default();
    let has_version: i64 =
        conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'version'", [], |r| r.get(0))?;
    st.schema_version = if has_version > 0 { one("SELECT MAX(version) FROM version")? } else { 0 };
    st.folders = one("SELECT COUNT(*) FROM folders")?;
    st.folders_trashed = one("SELECT COUNT(*) FROM folders WHERE deleted_time > 0")?;
    st.notes = one("SELECT COUNT(*) FROM notes")?;
    st.notes_trashed = one("SELECT COUNT(*) FROM notes WHERE deleted_time > 0")?;
    st.conflicts = one("SELECT COUNT(*) FROM notes WHERE is_conflict = 1")?;
    st.todos = one("SELECT COUNT(*) FROM notes WHERE is_todo = 1")?;
    st.resources = one("SELECT COUNT(*) FROM resources")?;
    st.body_bytes = one("SELECT COALESCE(SUM(LENGTH(body)), 0) FROM notes")?;
    st.revisions = one("SELECT COUNT(*) FROM revisions")?;
    st.revisions_payload_bytes = one(
        "SELECT COALESCE(SUM(LENGTH(COALESCE(title_diff, '')) + LENGTH(COALESCE(body_diff, '')) + LENGTH(COALESCE(metadata_diff, ''))), 0) FROM revisions",
    )?;

    let re = link_re()?;
    let res_ids = collect_ids(&conn, "SELECT id FROM resources")?;
    let note_ids = collect_ids(&conn, "SELECT id FROM notes")?;
    let mut stmt = conn.prepare("SELECT body FROM notes")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let body: String = row.get(0)?;
        for cap in re.captures_iter(&body) {
            let t = cap[1].to_lowercase();
            if res_ids.contains(&t) {
                st.resource_links += 1;
            } else if note_ids.contains(&t) {
                st.note_links += 1;
            }
        }
    }
    drop(rows);
    drop(stmt);

    if let Some(rd) = resources_dir {
        let mut stmt = conn.prepare("SELECT id, COALESCE(file_extension, '') FROM resources")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let ext: String = row.get(1)?;
            let found = if ext.is_empty() {
                rd.join(&id).is_file()
            } else {
                rd.join(format!("{}.{}", id, ext)).is_file() || rd.join(&id).is_file()
            };
            if found {
                st.resources_on_disk += 1;
            }
        }
    }
    Ok(st)
}

struct SrcNote {
    id: String,
    parent_id: String,
    title: String,
    body: String,
    is_todo: i64,
    todo_due: i64,
    todo_completed: i64,
    source: String,
    source_url: String,
    created_time: i64,
    updated_time: i64,
    is_conflict: i64,
    deleted: i64,
}

#[derive(Clone)]
struct RevRow {
    id: String,
    parent_id: String,
    body_diff: String,
    item_updated_time: i64,
    created_time: i64,
}

struct ChainResult {
    /// 重建出的历史状态（按链序）：(正文 UTF-16, 该状态的修订时间)
    versions: Vec<(Vec<u16>, i64)>,
    /// 版本之间无空洞（正向 + 反向拼接覆盖了全部修订状态）
    complete: bool,
    /// 反向回放参与了重建（即正向断链后被当前正文救回）
    used_backward: bool,
}

/// 回放一条修订链：
/// 1) 正向：从空串按链序精确应用每个 diff；
/// 2) 正向断链时，以当前正文为链末真值反向回放补丁链，把断点之后的状态救回来；
/// 3) 两段状态并集拼接，中间有空洞则 complete=false（对应状态保持未知，不做猜测）。
fn replay_chain(revs: Vec<RevRow>, current_body: &str) -> ChainResult {
    let n = revs.len();
    // 链序优先（同毫秒修订只有链序可靠），无法成链时回退时间排序
    let mut revs = revs;
    revs.sort_by_key(|r| (r.item_updated_time, r.created_time));
    let revs = joplin_diff::order_by_parent_chain(
        revs.iter().map(|r| (r.id.clone(), r.parent_id.clone(), r.clone())).collect(),
    )
    .unwrap_or(revs);
    // ---- 正向 ----
    let mut forward: Vec<Option<Vec<u16>>> = vec![None; n];
    let mut text: Vec<u16> = Vec::new();
    let mut chain_ok = true;
    for (i, r) in revs.iter().enumerate() {
        match joplin_diff::apply_body_patch(&mut text, &r.body_diff) {
            Ok(_) => forward[i] = Some(text.clone()),
            Err(_) => {
                chain_ok = false;
                break;
            }
        }
    }
    if chain_ok {
        let versions = forward
            .into_iter()
            .zip(revs.iter().map(|r| r.item_updated_time))
            .filter_map(|(t, iut)| t.map(|t| (t, iut)))
            .collect();
        return ChainResult { versions, complete: true, used_backward: false };
    }

    // ---- 正向断链：反向回补 ----
    let mut union: std::collections::BTreeMap<usize, Vec<u16>> = std::collections::BTreeMap::new();
    for (i, t) in forward.into_iter().enumerate() {
        if let Some(t) = t {
            union.insert(i, t);
        }
    }
    let mut cur: Vec<u16> = current_body.encode_utf16().collect();
    for i in (0..n).rev() {
        match joplin_diff::apply_body_patch_backward(&mut cur, &revs[i].body_diff) {
            Ok(_) => {
                if i > 0 {
                    union.insert(i - 1, cur.clone());
                }
            }
            Err(_) => break,
        }
    }
    // ---- 拼接 ----
    let mut versions: Vec<(Vec<u16>, i64)> = Vec::new();
    let mut complete = false;
    if let (Some(&min), Some(&max)) = (union.keys().next(), union.keys().next_back()) {
        let mut missing = 0usize;
        for idx in min..=max {
            match union.get(&idx) {
                Some(t) => versions.push((t.clone(), revs[idx].item_updated_time)),
                None => missing += 1,
            }
        }
        complete = missing == 0;
    }
    ChainResult { versions, complete, used_backward: true }
}

fn build_folder_paths(folders: &HashMap<String, (String, String, i64)>) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for id in folders.keys() {
        let mut segs: Vec<String> = Vec::new();
        let mut cur = Some(id.clone());
        let mut depth = 0;
        let mut ok = true;
        while let Some(cid) = cur {
            match folders.get(&cid) {
                Some((title, parent, deleted)) => {
                    if *deleted > 0 {
                        ok = false;
                        break;
                    }
                    segs.push(sanitize_segment(title));
                    cur = if parent.is_empty() { None } else { Some(parent.clone()) };
                }
                None => {
                    ok = false;
                    break;
                }
            }
            depth += 1;
            if depth > 64 {
                ok = false;
                break;
            }
        }
        if ok && !segs.is_empty() {
            segs.reverse();
            out.insert(id.clone(), segs);
        }
    }
    out
}

fn find_resource_file(dir: Option<&Path>, id: &str, ext: &str) -> Option<PathBuf> {
    let dir = dir?;
    let cands: Vec<PathBuf> = if ext.is_empty() {
        vec![dir.join(id)]
    } else {
        vec![dir.join(format!("{}.{}", id, ext)), dir.join(id)]
    };
    cands.into_iter().find(|p| p.is_file())
}

pub fn import(vault: &Vault, src_db: &Path, opts: &ImportOptions) -> Result<ImportReport, VaultError> {
    let src = open_source(src_db)?;
    let re = link_re()?;
    let mut report = ImportReport::default();

    // ---- 笔记本树 → 路径前缀 ----
    let mut folders: HashMap<String, (String, String, i64)> = HashMap::new();
    {
        let mut stmt = src.prepare("SELECT id, COALESCE(title, ''), COALESCE(parent_id, ''), COALESCE(deleted_time, 0) FROM folders")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            folders.insert(row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?));
        }
    }
    let folder_paths = build_folder_paths(&folders);
    report.folders = folders.values().filter(|(_, _, d)| *d == 0).count();

    let note_ids = collect_ids(&src, "SELECT id FROM notes")?;
    let res_ids = collect_ids(&src, "SELECT id FROM resources")?;

    // ---- 读入全部笔记 ----
    let mut src_notes: Vec<SrcNote> = Vec::new();
    {
        let mut stmt = src.prepare(
            "SELECT id, COALESCE(parent_id, ''), COALESCE(title, ''), COALESCE(body, ''), \
             COALESCE(is_todo, 0), COALESCE(todo_due, 0), COALESCE(todo_completed, 0), \
             COALESCE(source, ''), COALESCE(source_url, ''), COALESCE(created_time, 0), \
             COALESCE(updated_time, 0), COALESCE(is_conflict, 0), COALESCE(deleted_time, 0) FROM notes",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            src_notes.push(SrcNote {
                id: row.get(0)?,
                parent_id: row.get(1)?,
                title: row.get(2)?,
                body: row.get(3)?,
                is_todo: row.get(4)?,
                todo_due: row.get(5)?,
                todo_completed: row.get(6)?,
                source: row.get(7)?,
                source_url: row.get(8)?,
                created_time: row.get(9)?,
                updated_time: row.get(10)?,
                is_conflict: row.get(11)?,
                deleted: row.get(12)?,
            });
        }
    }

    let conn = vault.conn();
    let mut used_paths: HashSet<String> = HashSet::new();
    let mut id_map: HashMap<String, String> = HashMap::new();

    // ---- 写入笔记 ----
    for n in &src_notes {
        if n.deleted > 0 && !opts.import_trashed {
            report.notes_trashed_skipped += 1;
            continue;
        }
        let mut segs = folder_paths
            .get(&n.parent_id)
            .cloned()
            .unwrap_or_else(|| vec!["__未归类".to_string()]);
        if n.is_conflict == 1 {
            segs.push("__冲突副本".to_string());
            report.conflicts += 1;
        }
        if n.is_todo == 1 {
            report.todos += 1;
        }
        let title_seg = sanitize_segment(if n.title.trim().is_empty() { "无标题" } else { &n.title });
        let mut path = format!("{}/{}.md", segs.join("/"), title_seg);
        if used_paths.contains(&path) {
            let base = path[..path.len() - 3].to_string();
            let mut i = 2;
            loop {
                let cand = format!("{} ({}).md", base, i);
                if !used_paths.contains(&cand) {
                    path = cand;
                    break;
                }
                i += 1;
            }
        }
        used_paths.insert(path.clone());

        let new_id = uuid::Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO notes(id, path, title, body, is_todo, todo_due, todo_completed, source, source_url, created_time, updated_time, imported_from) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                new_id, path, n.title, n.body, n.is_todo, n.todo_due, n.todo_completed,
                n.source, n.source_url, n.created_time, n.updated_time, n.id
            ],
        )?;
        id_map.insert(n.id.clone(), new_id);
        report.notes += 1;
        report.body_bytes += n.body.len() as i64;
    }

    // ---- 附件 → 内容寻址 blob ----
    let mut res_rows: Vec<(String, String, String, String, String, i64)> = Vec::new();
    {
        let mut stmt = src.prepare(
            "SELECT id, COALESCE(title, ''), COALESCE(mime, ''), COALESCE(filename, ''), COALESCE(file_extension, ''), COALESCE(size, 0) FROM resources",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            res_rows.push((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?));
        }
    }
    for (id, title, mime, filename, ext, size) in &res_rows {
        let file = find_resource_file(opts.resources_dir.as_deref(), id, ext);
        match file {
            Some(fp) => {
                let data = fs::read(&fp)?;
                let hash = sha256_hex(&data);
                conn.execute(
                    "INSERT OR IGNORE INTO blobs(hash, size, data) VALUES (?1, ?2, ?3)",
                    params![hash, data.len() as i64, data],
                )?;
                conn.execute(
                    "INSERT OR REPLACE INTO resources_meta(id, blob_hash, filename, title, mime, file_extension, size) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![id, hash, filename, title, mime, ext, size],
                )?;
                report.resources += 1;
            }
            None => report.resources_missing.push(id.clone()),
        }
    }

    // ---- 链接分类与附件关联 ----
    let mut link_counts: HashMap<(String, String, String), i64> = HashMap::new();
    for n in &src_notes {
        if n.deleted > 0 && !opts.import_trashed {
            continue;
        }
        let new_id = match id_map.get(&n.id) {
            Some(x) => x.clone(),
            None => continue,
        };
        for cap in re.captures_iter(&n.body) {
            let t = cap[1].to_lowercase();
            if res_ids.contains(&t) {
                report.resource_links += 1;
                *link_counts.entry((new_id.clone(), t.clone(), "resource".into())).or_insert(0) += 1;
            } else if note_ids.contains(&t) {
                report.note_links += 1;
                *link_counts.entry((new_id.clone(), t.clone(), "note".into())).or_insert(0) += 1;
            }
        }
    }
    for (key, c) in &link_counts {
        let (nid, target, kind) = (&key.0, &key.1, &key.2);
        conn.execute(
            "INSERT OR REPLACE INTO links(note_id, target_id, kind, cnt) VALUES (?1, ?2, ?3, ?4)",
            params![nid, target, kind, c],
        )?;
        if kind == "resource" {
            conn.execute(
                "INSERT OR IGNORE INTO note_resources(note_id, resource_id) VALUES (?1, ?2)",
                params![nid, target],
            )?;
        }
    }

    // ---- Joplin 修订：原样暂存 + 回放为初始版本历史 ----
    let mut revs_by_item: HashMap<String, Vec<RevRow>> = HashMap::new();
    {
        let mut stmt = src.prepare(
            "SELECT id, COALESCE(parent_id, ''), COALESCE(item_id, ''), COALESCE(item_type, 0), COALESCE(title_diff, ''), \
             COALESCE(body_diff, ''), COALESCE(metadata_diff, ''), COALESCE(created_time, 0), COALESCE(updated_time, 0) FROM revisions",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let rid: String = row.get(0)?;
            let parent_id: String = row.get(1)?;
            let item_id: String = row.get(2)?;
            let itype: i64 = row.get(3)?;
            let td: String = row.get(4)?;
            let bd: String = row.get(5)?;
            let md: String = row.get(6)?;
            let ct: i64 = row.get(7)?;
            let ut: i64 = row.get(8)?;
            conn.execute(
                "INSERT OR REPLACE INTO joplin_revisions_raw(revision_id, parent_id, item_id, item_type, title_diff, body_diff, metadata_diff, created_time, updated_time) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![rid, parent_id, item_id, itype, td, bd, md, ct, ut],
            )?;
            report.revisions += 1;
            if itype == 1 {
                revs_by_item.entry(item_id).or_default().push(RevRow {
                    id: rid,
                    parent_id,
                    body_diff: bd,
                    item_updated_time: ut,
                    created_time: ct,
                });
            }
        }
    }

    // 回放修订链为初始版本历史（正向失败时以当前正文反向回补）
    let bodies_by_item: HashMap<String, String> =
        src_notes.iter().map(|n| (n.id.clone(), n.body.clone())).collect();
    let mut last_replayed: HashMap<String, String> = HashMap::new();
    for (item_id, rows) in revs_by_item {
        let new_id = match id_map.get(&item_id) {
            Some(x) => x.clone(),
            None => {
                report.history_skipped += 1;
                continue;
            }
        };
        let current = bodies_by_item.get(&item_id).cloned().unwrap_or_default();
        let result = replay_chain(rows, &current);
        let mut insert_ok = true;
        for (t16, iut) in &result.versions {
            let body = match String::from_utf16(t16) {
                Ok(s) => s,
                Err(_) => {
                    insert_ok = false;
                    break;
                }
            };
            let z = zstd::encode_all(Cursor::new(body.as_bytes()), 3)?;
            let seq: i64 = conn.query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM note_versions WHERE note_id = ?1",
                [&new_id],
                |r| r.get(0),
            )?;
            conn.execute(
                "INSERT INTO note_versions(note_id, seq, created_time, trigger_kind, name, body_zstd, attachments_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![new_id, seq, iut, "joplin_history", "Joplin 历史", z, "[]"],
            )?;
            report.history_versions += 1;
        }
        let last_body = result.versions.last().and_then(|(t, _)| String::from_utf16(t).ok());
        if result.complete && insert_ok {
            report.history_notes += 1;
        } else {
            report.history_partial += 1;
        }
        // 链末版本与当前正文一致时，快照循环会跳过重复的 import 快照
        if insert_ok && last_body.as_deref() == Some(current.as_str()) {
            last_replayed.insert(new_id, current);
        }
    }

    // ---- 每条笔记一个导入版本快照 ----
    let mut hash_by_res: HashMap<String, (String, String, String)> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, blob_hash, COALESCE(filename, ''), COALESCE(file_extension, '') FROM resources_meta")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            hash_by_res.insert(row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?));
        }
    }
    for n in &src_notes {
        if n.deleted > 0 && !opts.import_trashed {
            continue;
        }
        let new_id = match id_map.get(&n.id) {
            Some(x) => x.clone(),
            None => continue,
        };
        // 回放链完整且链末正文与当前正文一致时，跳过重复的 import 快照
        if last_replayed.get(&new_id).map(|s| s.as_str()) == Some(n.body.as_str()) {
            continue;
        }
        let z = zstd::encode_all(Cursor::new(n.body.as_bytes()), 3)?;
        let mut atts: Vec<AttachmentRef> = Vec::new();
        for cap in re.captures_iter(&n.body) {
            let t = cap[1].to_lowercase();
            if let Some((h, fname, ext)) = hash_by_res.get(&t) {
                let filename = if fname.trim().is_empty() {
                    if ext.is_empty() { t.clone() } else { format!("{}.{}", t, ext) }
                } else {
                    fname.clone()
                };
                atts.push(AttachmentRef { id: t, hash: h.clone(), filename });
            }
        }
        let att_json = serde_json::to_string(&atts)?;
        let seq: i64 = conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM note_versions WHERE note_id = ?1",
            [&new_id],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT INTO note_versions(note_id, seq, created_time, trigger_kind, name, body_zstd, attachments_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![new_id, seq, n.updated_time, "import", "导入自 Joplin", z, att_json],
        )?;
    }

    search::rebuild_index(vault)?;

    let meta_json = serde_json::to_string(&report)?;
    conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES ('last_import', ?1)", [&meta_json])?;
    Ok(report)
}

/// 只读检查一个 Joplin 源库：验证修订 diff 能否被我们的回放器精确重建。
/// 只输出统计（不打印任何笔记内容）。
pub fn check_revisions(src_db: &Path) -> Result<ReplayStats, VaultError> {
    let conn = open_source(src_db)?;
    let mut st = ReplayStats::default();

    let mut bodies: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, COALESCE(body, '') FROM notes")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            bodies.insert(row.get(0)?, row.get(1)?);
        }
    }

    let mut revs: HashMap<String, Vec<RevRow>> = HashMap::new();
    let mut total_revs = 0i64;
    {
        let mut stmt = conn.prepare(
            "SELECT id, COALESCE(parent_id, ''), item_id, COALESCE(body_diff, ''), COALESCE(item_updated_time, 0), COALESCE(created_time, 0) FROM revisions WHERE item_type = 1",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let rid: String = row.get(0)?;
            let parent_id: String = row.get(1)?;
            let item_id: String = row.get(2)?;
            let bd: String = row.get(3)?;
            let ut: i64 = row.get(4)?;
            let ct: i64 = row.get(5)?;
            total_revs += 1;
            revs.entry(item_id).or_default().push(RevRow {
                id: rid,
                parent_id,
                body_diff: bd,
                item_updated_time: ut,
                created_time: ct,
            });
        }
    }
    st.revisions = total_revs;
    st.items = revs.len() as i64;

    for (item_id, rows) in revs {
        let current = bodies.get(&item_id).cloned().unwrap_or_default();
        let result = replay_chain(rows, &current);
        if !result.complete {
            st.partial_notes += 1;
            continue;
        }
        st.notes_replayed += 1;
        if result.used_backward {
            st.backward_rescued += 1;
        }
        st.versions_built += result.versions.len() as i64;
        if let Some((t, _)) = result.versions.last() {
            if let Ok(s) = String::from_utf16(t) {
                st.total_reconstructed_bytes += s.encode_utf16().count() as i64;
                if bodies.get(&item_id).map(|b| *b == s).unwrap_or(false) {
                    st.last_matches_current += 1;
                }
            }
        }
    }
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_chain_backward_rescue() {
        let rows = vec![
            RevRow {
                id: "r5".into(),
                parent_id: "".into(),
                body_diff: r#"[{"diffs":[[1,"aaaa"]],"start1":0,"start2":0}]"#.into(),
                item_updated_time: 5000,
                created_time: 0,
            },
            RevRow {
                id: "r6".into(),
                parent_id: "".into(),
                body_diff: r#"[{"diffs":[[0,"aaaa"],[1,"BBBB"]],"start1":10,"start2":0}]"#.into(),
                item_updated_time: 6000,
                created_time: 0,
            },
        ];
        let r = replay_chain(rows, "aaaaBBBB");
        eprintln!("DEBUG chain complete={} versions={} used_backward={}", r.complete, r.versions.len(), r.used_backward);
        assert!(r.complete);
        assert_eq!(r.versions.len(), 1);
    }
}
