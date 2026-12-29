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
use crate::notes;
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

/// 保管库里一条已导入的 Joplin 笔记
#[derive(Clone)]
struct ExistingNote {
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
    trashed: bool,
    /// 最近一次对账时 Joplin 的正文（三路合并的共同基点）；None = 未知
    base: Option<String>,
}

impl ExistingNote {
    /// 除正文与路径外的状态整体换成 another 的
    fn take_state_from(&mut self, another: &ExistingNote) {
        self.title = another.title.clone();
        self.is_todo = another.is_todo;
        self.todo_due = another.todo_due;
        self.todo_completed = another.todo_completed;
        self.source = another.source.clone();
        self.source_url = another.source_url.clone();
        self.created_time = another.created_time;
        self.updated_time = another.updated_time;
        self.trashed = another.trashed;
        self.base = another.base.clone();
    }
}

/// 本次对账进保管库的笔记；body = 对账后保管库里的现行正文
struct Matched {
    vault_id: String,
    body: String,
    /// 源库里的更新时间（新增/更新笔记的 import 快照时间）
    updated_time: i64,
    new: bool,
    /// 本次正文变了（更新到 Joplin 版本 / 合并结果）
    replaced: bool,
    /// 三路合并的结果：最后补一个 merge 版本（这里是版本名）；None = 不是合并
    merge_snapshot: Option<String>,
}

/// 三路对账的结论
#[derive(Debug)]
enum Outcome {
    /// Joplin 的正文没变（或两边已经相同）：墨匣的不动
    Unchanged,
    /// 墨匣没改：直接更新到 Joplin 的版本
    TakeTheirs,
    /// 两边都改了：把 Joplin 的改动叠加到墨匣版本上的合并结果
    Merged { body: String, conflicted: bool },
}

/// 以 base 为共同基点对账 ours（墨匣现行）与 theirs（Joplin 现行）——git 的做法：
/// 谁改了什么看内容，不看时间。基点未知（极旧数据）时才退回按时间取舍。
fn reconcile(base: Option<&str>, ours: &str, theirs: &str, ours_time: i64, theirs_time: i64) -> Outcome {
    if ours == theirs {
        return Outcome::Unchanged;
    }
    match base {
        Some(b) if b == theirs => Outcome::Unchanged,
        Some(b) if b == ours => Outcome::TakeTheirs,
        Some(b) => {
            let (body, conflicted) = crate::merge::three_way(b, ours, theirs, "墨匣", "Joplin");
            // Joplin 的改动墨匣里早就有了：合并结果与墨匣现行相同
            if body == ours { Outcome::Unchanged } else { Outcome::Merged { body, conflicted } }
        }
        None if theirs_time > ours_time => Outcome::TakeTheirs,
        None => Outcome::Unchanged,
    }
}

/// 保管库里一条已有的版本（正文已解压）
struct StoredVersion {
    created_time: i64,
    trigger_kind: String,
    name: String,
    body: String,
    attachments_json: String,
}

/// 按 Joplin 笔记 id 分组读出保管库里已导入的笔记（组内按导入先后）
fn load_existing(conn: &Connection) -> Result<HashMap<String, Vec<ExistingNote>>, VaultError> {
    let rows: Vec<(String, ExistingNote)> = {
        let mut stmt = conn.prepare(
            "SELECT id, COALESCE(imported_from, ''), path, title, body, COALESCE(is_todo, 0), COALESCE(todo_due, 0), \
             COALESCE(todo_completed, 0), COALESCE(source, ''), COALESCE(source_url, ''), COALESCE(created_time, 0), \
             COALESCE(updated_time, 0), COALESCE(trashed, 0), joplin_base FROM notes WHERE imported_from != '' ORDER BY rowid",
        )?;
        let rows = stmt.query_map([], |r| {
            let src: String = r.get(1)?;
            Ok((
                src,
                ExistingNote {
                    id: r.get(0)?,
                    path: r.get(2)?,
                    title: r.get(3)?,
                    body: r.get(4)?,
                    is_todo: r.get(5)?,
                    todo_due: r.get(6)?,
                    todo_completed: r.get(7)?,
                    source: r.get(8)?,
                    source_url: r.get(9)?,
                    created_time: r.get(10)?,
                    updated_time: r.get(11)?,
                    trashed: r.get::<_, i64>(12)? != 0,
                    base: r.get(13)?,
                },
            ))
        })?;
        rows.filter_map(|x| x.ok()).collect()
    };
    let mut out: HashMap<String, Vec<ExistingNote>> = HashMap::new();
    for (src, mut n) in rows {
        fill_base(conn, &mut n)?;
        out.entry(src).or_default().push(n);
    }
    Ok(out)
}

/// 老数据没有 joplin_base 列（或为 NULL）时，从历史里推导共同基点：最新的导入快照/修订版本
/// 就是首次导入时 Joplin 的正文。推导出来就写回列里，下次不用再算。
fn fill_base(conn: &Connection, note: &mut ExistingNote) -> Result<(), VaultError> {
    if note.base.is_some() {
        return Ok(());
    }
    let blob: Option<Vec<u8>> = conn
        .query_row(
            "SELECT body_zstd FROM note_versions WHERE note_id = ?1 AND trigger_kind IN ('import', 'joplin_history') ORDER BY seq DESC LIMIT 1",
            [&note.id],
            |r| r.get(0),
        )
        .ok();
    if let Some(blob) = blob {
        note.base = Some(decode_body(&blob)?);
        conn.execute("UPDATE notes SET joplin_base = ?2 WHERE id = ?1", params![note.id, note.base])?;
    }
    Ok(())
}

/// 合并保管库里同一条 Joplin 笔记的多条记录（旧版重复导入的遗留）——git 的做法：
/// 保留最早导入的那条（路径不带「(2)」后缀）作为主干，按时间从旧到新把每个副本上的
/// 修改叠加到主干上（三路合并，改了同一处就留冲突标记）；副本自己的版本搬过来；
/// 回收站状态等以 updated_time 最新者为准；最后删除副本。
/// 返回 (删除的副本数, 合并出冲突标记的主记录 id)。
fn consolidate_duplicates(
    conn: &Connection,
    groups: &mut HashMap<String, Vec<ExistingNote>>,
    used_paths: &mut HashSet<String>,
) -> Result<(usize, Vec<String>), VaultError> {
    let mut removed = 0usize;
    let mut conflicted_ids: Vec<String> = Vec::new();
    for group in groups.values_mut() {
        if group.len() < 2 {
            continue;
        }
        let (head, tail) = group.split_at_mut(1);
        let primary = &mut head[0];
        // 副本按更新时间从旧到新处理
        tail.sort_by_key(|n| n.updated_time);
        let mut have: HashSet<(i64, String)> =
            all_versions(conn, &primary.id)?.into_iter().map(|v| (v.created_time, v.body)).collect();
        let mut changed = false;
        for extra in tail {
            // 副本自己的版本（在墨匣里改过的）搬到主记录上，已有的不重复
            for v in all_versions(conn, &extra.id)? {
                if have.insert((v.created_time, v.body.clone())) {
                    add_version(conn, &primary.id, v.created_time, &v.trigger_kind, &v.name, &v.body, &v.attachments_json)?;
                }
            }
            // 副本上的修改叠加到主干
            let base = extra.base.as_deref();
            match reconcile(base, &primary.body, &extra.body, primary.updated_time, extra.updated_time) {
                Outcome::Unchanged => {}
                Outcome::TakeTheirs => {
                    primary.body = extra.body.clone();
                    changed = true;
                }
                Outcome::Merged { body, conflicted } => {
                    if preserve_current(conn, &primary.id, primary.updated_time, "重复记录合并：合并前的墨匣版本", &primary.body)? {
                        have.insert((primary.updated_time, primary.body.clone()));
                    }
                    let name = if conflicted { "重复记录合并（含冲突标记，需手动处理）" } else { "重复记录合并" };
                    add_version(conn, &primary.id, extra.updated_time, "merge", name, &body, "[]")?;
                    have.insert((extra.updated_time, body.clone()));
                    primary.body = body;
                    changed = true;
                    if conflicted {
                        conflicted_ids.push(primary.id.clone());
                    }
                }
            }
            // 回收站状态、元数据、基点以 updated_time 最新的副本为准
            if extra.updated_time > primary.updated_time {
                primary.take_state_from(extra);
                changed = true;
            }
            conn.execute("DELETE FROM notes WHERE id = ?1", [&extra.id])?;
            for table in ["note_versions", "links", "note_resources"] {
                conn.execute(&format!("DELETE FROM {} WHERE note_id = ?1", table), [&extra.id])?;
            }
            used_paths.remove(&extra.path);
            removed += 1;
        }
        if changed {
            // 回收站状态跟着最新状态走：路径的 .__trash/ 前缀对齐
            let (_, live_path) = split_trash(&primary.path);
            let in_trash = primary.path.starts_with(".__trash/");
            if in_trash != primary.trashed {
                used_paths.remove(&primary.path);
                let wanted = if primary.trashed { format!(".__trash/{}", live_path) } else { live_path.to_string() };
                primary.path = claim_path(used_paths, &wanted);
            }
            conn.execute(
                "UPDATE notes SET path = ?2, title = ?3, body = ?4, is_todo = ?5, todo_due = ?6, todo_completed = ?7, source = ?8, source_url = ?9, created_time = ?10, updated_time = ?11, trashed = ?12, joplin_base = ?13 WHERE id = ?1",
                params![primary.id, primary.path, primary.title, primary.body, primary.is_todo, primary.todo_due, primary.todo_completed, primary.source, primary.source_url, primary.created_time, primary.updated_time, primary.trashed, primary.base],
            )?;
        }
    }
    Ok((removed, conflicted_ids))
}

fn decode_body(blob: &[u8]) -> Result<String, VaultError> {
    let raw = zstd::decode_all(Cursor::new(blob))?;
    String::from_utf8(raw).map_err(|e| VaultError::Other(e.to_string()))
}

/// 某条笔记的全部版本（按版本号）
fn all_versions(conn: &Connection, note_id: &str) -> Result<Vec<StoredVersion>, VaultError> {
    let mut stmt = conn.prepare(
        "SELECT created_time, trigger_kind, name, body_zstd, attachments_json FROM note_versions WHERE note_id = ?1 ORDER BY seq",
    )?;
    let rows = stmt.query_map([note_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Vec<u8>>(3)?, r.get::<_, String>(4)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (created_time, trigger_kind, name, blob, attachments_json) = row?;
        out.push(StoredVersion { created_time, trigger_kind, name, body: decode_body(&blob)?, attachments_json });
    }
    Ok(out)
}

/// 某条笔记已有的 Joplin 历史版本：(修订时间, 正文)
fn history_keys(conn: &Connection, note_id: &str) -> Result<HashSet<(i64, String)>, VaultError> {
    let mut stmt = conn.prepare(
        "SELECT created_time, body_zstd FROM note_versions WHERE note_id = ?1 AND trigger_kind = 'joplin_history'",
    )?;
    let rows = stmt.query_map([note_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
    let mut out = HashSet::new();
    for row in rows {
        let (t, blob) = row?;
        out.insert((t, decode_body(&blob)?));
    }
    Ok(out)
}

/// 正文是否已在笔记的版本历史里（避免把历史里已有的内容再存一遍）
fn body_in_history(conn: &Connection, note_id: &str, body: &str) -> Result<bool, VaultError> {
    Ok(all_versions(conn, note_id)?.iter().any(|v| v.body == body))
}

/// 被覆盖/合并之前，把笔记的现行正文存为 merge 版本（历史里已有就不重复）。
/// 返回是否存了。
fn preserve_current(
    conn: &Connection,
    note_id: &str,
    created_time: i64,
    name: &str,
    body: &str,
) -> Result<bool, VaultError> {
    if body_in_history(conn, note_id, body)? {
        return Ok(false);
    }
    add_version(conn, note_id, created_time, "merge", name, body, "[]")?;
    Ok(true)
}

/// 插入一个版本（正文 zstd 压缩），返回版本号
fn add_version(
    conn: &Connection,
    note_id: &str,
    created_time: i64,
    trigger_kind: &str,
    name: &str,
    body: &str,
    attachments_json: &str,
) -> Result<i64, VaultError> {
    let z = zstd::encode_all(Cursor::new(body.as_bytes()), 3)?;
    let seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM note_versions WHERE note_id = ?1",
        [note_id],
        |r| r.get(0),
    )?;
    conn.execute(
        "INSERT INTO note_versions(note_id, seq, created_time, trigger_kind, name, body_zstd, attachments_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![note_id, seq, created_time, trigger_kind, name, z, attachments_json],
    )?;
    Ok(seq)
}

/// 占用一个路径；已被其他笔记占用时追加「 (2)」「 (3)」… 直到空闲
fn claim_path(used: &mut HashSet<String>, wanted: &str) -> String {
    if used.insert(wanted.to_string()) {
        return wanted.to_string();
    }
    let base = wanted.strip_suffix(".md").unwrap_or(wanted);
    let mut i = 2;
    loop {
        let cand = format!("{} ({}).md", base, i);
        if used.insert(cand.clone()) {
            return cand;
        }
        i += 1;
    }
}

/// 拆掉回收站前缀：返回 (前缀, 原路径)。前缀为 ".__trash/" 或空串。
fn split_trash(path: &str) -> (&str, &str) {
    match path.strip_prefix(".__trash/") {
        Some(rest) => (".__trash/", rest),
        None => ("", path),
    }
}

fn parent_dir(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => &path[..i],
        None => "",
    }
}

/// 把 Joplin 库导入保管库。可以重复执行（比如 Joplin 里又改了东西之后再导一次）。
/// 按 Joplin 笔记 id（notes.imported_from）对账，用 git 的做法：历史是一条链，任何修改
/// 都接在最新版本后面依次叠加，而不是谁新谁赢。共同基点 = 上次对账时 Joplin 的正文
/// （notes.joplin_base），于是「谁改了什么」看内容就知道：
/// - 保管库里没有 → 新增
/// - Joplin 没改 → 墨匣的不动
/// - 墨匣没改 → 更新到 Joplin 的版本
/// - 两边都改了 → 三路合并成新版本：改的不是同一处自动合并；改了同一处就像 git 一样
///   用 `<<<<<<< 墨匣 / ======= / >>>>>>> Joplin` 标记把双方都留下，报告里列出待处理
/// - 之前导入过、现在在 Joplin 回收站里 → 墨匣没改过就跟着进墨匣回收站，改过则保留
///   （git 的 modify/delete 冲突）
/// - 标题、待办状态、所在笔记本这些墨匣改不了的字段始终跟 Joplin
/// - 保管库里同一条笔记的多条记录（旧版重复导入的遗留）→ 各副本的修改叠加成一条
///
/// 整个导入在一个事务里完成，中途失败整体回滚。
pub fn import(vault: &Vault, src_db: &Path, opts: &ImportOptions) -> Result<ImportReport, VaultError> {
    let src = open_source(src_db)?;
    let conn = vault.conn();
    conn.execute_batch("BEGIN")?;
    match import_in_tx(&src, vault, opts) {
        Ok(report) => {
            conn.execute_batch("COMMIT")?;
            Ok(report)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

fn import_in_tx(src: &Connection, vault: &Vault, opts: &ImportOptions) -> Result<ImportReport, VaultError> {
    let conn = vault.conn();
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

    let note_ids = collect_ids(src, "SELECT id FROM notes")?;
    let res_ids = collect_ids(src, "SELECT id FROM resources")?;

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

    // ---- 保管库里已有的导入记录；旧版重复导入留下的多条先合并为一条 ----
    let mut groups = load_existing(conn)?;
    let mut used_paths: HashSet<String> = {
        let mut stmt = conn.prepare("SELECT path FROM notes")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.filter_map(|x| x.ok()).collect()
    };
    let (merged, mut conflicted_ids) = consolidate_duplicates(conn, &mut groups, &mut used_paths)?;
    report.duplicates_merged = merged;
    let mut existing: HashMap<String, ExistingNote> =
        groups.into_iter().map(|(k, mut g)| (k, g.swap_remove(0))).collect();
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut matched: Vec<Matched> = Vec::new();

    // ---- 逐条对账：修改在最新版本上依次叠加 ----
    for n in &src_notes {
        let mut segs = folder_paths
            .get(&n.parent_id)
            .cloned()
            .unwrap_or_else(|| vec!["__未归类".to_string()]);
        if n.is_conflict == 1 {
            segs.push("__冲突副本".to_string());
        }
        let dir = segs.join("/");
        let title_seg = sanitize_segment(if n.title.trim().is_empty() { "无标题" } else { &n.title });

        let e = match existing.get_mut(&n.id) {
            None => {
                // 保管库里没有：新增
                if n.deleted > 0 && !opts.import_trashed {
                    report.notes_trashed_skipped += 1;
                    continue;
                }
                let path = claim_path(&mut used_paths, &format!("{}/{}.md", dir, title_seg));
                let new_id = uuid::Uuid::new_v4().to_string();
                conn.execute(
                    "INSERT INTO notes(id, path, title, body, is_todo, todo_due, todo_completed, source, source_url, created_time, updated_time, imported_from, joplin_base) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        new_id, path, n.title, n.body, n.is_todo, n.todo_due, n.todo_completed,
                        n.source, n.source_url, n.created_time, n.updated_time, n.id, n.body
                    ],
                )?;
                id_map.insert(n.id.clone(), new_id.clone());
                report.notes_added += 1;
                report.body_bytes += n.body.len() as i64;
                if n.is_conflict == 1 {
                    report.conflicts += 1;
                }
                if n.is_todo == 1 {
                    report.todos += 1;
                }
                matched.push(Matched {
                    vault_id: new_id,
                    body: n.body.clone(),
                    updated_time: n.updated_time,
                    new: true,
                    replaced: true,
                    merge_snapshot: None,
                });
                continue;
            }
            Some(e) => e,
        };

        let base = e.base.clone();

        if n.deleted > 0 && !opts.import_trashed {
            // 进了 Joplin 回收站：墨匣没改过 → 跟着进墨匣回收站（可恢复）；
            // 墨匣改过 → 保留（git 的 modify/delete 冲突）。已在回收站里的不动。
            let locally_modified = match &base {
                Some(b) => e.body != *b,
                None => n.updated_time < e.updated_time,
            };
            if !e.trashed {
                if locally_modified {
                    report.notes_trashed_kept += 1;
                } else {
                    let new_path = format!(".__trash/{}", e.path);
                    let t = n.deleted.max(n.updated_time);
                    used_paths.remove(&e.path);
                    used_paths.insert(new_path.clone());
                    conn.execute(
                        "UPDATE notes SET trashed = 1, path = ?2, updated_time = ?3 WHERE id = ?1",
                        params![e.id, new_path, t],
                    )?;
                    e.trashed = true;
                    e.path = new_path;
                    e.updated_time = t;
                    report.notes_trashed += 1;
                }
            }
            matched.push(Matched {
                vault_id: e.id.clone(),
                body: e.body.clone(),
                updated_time: e.updated_time,
                new: false,
                replaced: false,
                merge_snapshot: None,
            });
            id_map.insert(n.id.clone(), e.id.clone());
            continue;
        }

        // ---- 正文对账：以共同基点看谁改了什么 ----
        let (_, live_path) = split_trash(&e.path);
        let cur_dir = parent_dir(live_path);
        let outcome = reconcile(base.as_deref(), &e.body, &n.body, e.updated_time, n.updated_time);
        let changed = !matches!(&outcome, Outcome::Unchanged);
        let mut merge_snapshot = None;
        let mut body = e.body.clone();
        let mut updated_time = e.updated_time.max(n.updated_time);
        match outcome {
            Outcome::Unchanged => {
                if base.is_none() && e.body != n.body {
                    // 基点未知、按时间保留了墨匣的内容：Joplin 的正文存为版本，不丢
                    preserve_current(conn, &e.id, n.updated_time, "重新导入：保留 Joplin 版本", &n.body)?;
                    report.notes_kept_local += 1;
                } else {
                    report.notes_unchanged += 1;
                }
            }
            Outcome::TakeTheirs => {
                preserve_current(conn, &e.id, e.updated_time, "更新前的墨匣版本", &e.body)?;
                body = n.body.clone();
                updated_time = n.updated_time;
                report.notes_updated += 1;
                report.body_bytes += n.body.len() as i64;
            }
            Outcome::Merged { body: merged, conflicted } => {
                preserve_current(conn, &e.id, e.updated_time, "合并前的墨匣版本", &e.body)?;
                merge_snapshot = Some(
                    if conflicted { "合并 Joplin 修改（含冲突标记，需手动处理）" } else { "合并 Joplin 修改" }
                        .to_string(),
                );
                report.body_bytes += merged.len() as i64;
                body = merged;
                updated_time = crate::crypto::now_ms();
                if conflicted {
                    report.notes_conflicted += 1;
                    conflicted_ids.push(e.id.clone());
                } else {
                    report.notes_merged += 1;
                }
            }
        }

        // Joplin 里的标题或笔记本变了就跟着挪；墨匣回收站状态是本地决定，不动
        let relocated = n.title != e.title || dir != cur_dir;
        let path = if relocated {
            used_paths.remove(&e.path);
            let prefix = if e.trashed { ".__trash/" } else { "" };
            claim_path(&mut used_paths, &format!("{}{}/{}.md", prefix, dir, title_seg))
        } else {
            e.path.clone()
        };
        // 标题、待办、位置这些墨匣改不了的字段始终跟 Joplin；正文与基点按对账结果
        conn.execute(
            "UPDATE notes SET path = ?2, title = ?3, body = ?4, is_todo = ?5, todo_due = ?6, todo_completed = ?7, source = ?8, source_url = ?9, created_time = ?10, updated_time = ?11, joplin_base = ?12 WHERE id = ?1",
            params![e.id, path, n.title, body, n.is_todo, n.todo_due, n.todo_completed, n.source, n.source_url, n.created_time, updated_time, n.body],
        )?;
        e.path = path;
        e.title = n.title.clone();
        e.body = body;
        e.updated_time = updated_time;
        e.base = Some(n.body.clone());
        if n.is_conflict == 1 {
            report.conflicts += 1;
        }
        if n.is_todo == 1 {
            report.todos += 1;
        }
        id_map.insert(n.id.clone(), e.id.clone());
        matched.push(Matched { vault_id: e.id.clone(), body: e.body.clone(), updated_time: n.updated_time, new: false, replaced: changed, merge_snapshot });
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

    // ---- 链接分类与附件关联（按保管库里对账后的现行正文算；已有笔记先清掉旧的） ----
    let mut link_counts: HashMap<(String, String, String), i64> = HashMap::new();
    for m in &matched {
        if !m.new {
            conn.execute("DELETE FROM links WHERE note_id = ?1", [&m.vault_id])?;
            conn.execute("DELETE FROM note_resources WHERE note_id = ?1", [&m.vault_id])?;
        }
        for cap in re.captures_iter(&m.body) {
            let t = cap[1].to_lowercase();
            if res_ids.contains(&t) {
                report.resource_links += 1;
                *link_counts.entry((m.vault_id.clone(), t.clone(), "resource".into())).or_insert(0) += 1;
            } else if note_ids.contains(&t) {
                report.note_links += 1;
                *link_counts.entry((m.vault_id.clone(), t.clone(), "note".into())).or_insert(0) += 1;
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

    // 回放修订链为历史版本（正向失败时以当前正文反向回补）；已在历史里的状态不重复写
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
        let seen: HashSet<(i64, String)> =
            if existing.contains_key(&item_id) { history_keys(conn, &new_id)? } else { HashSet::new() };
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
            if seen.contains(&(*iut, body.clone())) {
                continue;
            }
            add_version(conn, &new_id, *iut, "joplin_history", "Joplin 历史", &body, "[]")?;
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

    // ---- 导入版本快照 ----
    let mut hash_by_res: HashMap<String, (String, String, String)> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, blob_hash, COALESCE(filename, ''), COALESCE(file_extension, '') FROM resources_meta")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            hash_by_res.insert(row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?));
        }
    }
    // 正文里引用的附件 → 快照的附件清单
    let attachments_json = |body: &str| -> Result<String, VaultError> {
        let mut atts: Vec<AttachmentRef> = Vec::new();
        for cap in re.captures_iter(body) {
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
        Ok(serde_json::to_string(&atts)?)
    };
    for m in &matched {
        let body = m.body.as_str();
        if let Some(name) = &m.merge_snapshot {
            // 合并结果成为链上最新的一个版本（排在 Joplin 新回放出来的历史版本之后）
            let att_json = attachments_json(body)?;
            add_version(conn, &m.vault_id, crate::crypto::now_ms(), "merge", name, body, &att_json)?;
        } else if m.new {
            // 回放链完整且链末正文与当前正文一致时，跳过重复的 import 快照
            if last_replayed.get(&m.vault_id).map(|s| s.as_str()) == Some(body) {
                continue;
            }
            let att_json = attachments_json(body)?;
            add_version(conn, &m.vault_id, m.updated_time, "import", "导入自 Joplin", body, &att_json)?;
        } else if m.replaced {
            // 更新到 Joplin 版本的笔记：现行正文不在最新版本里时补一个快照
            if notes::latest_version_body(vault, &m.vault_id)?.as_deref() != Some(body) {
                let att_json = attachments_json(body)?;
                add_version(conn, &m.vault_id, m.updated_time, "import", "重新导入自 Joplin", body, &att_json)?;
            }
        }
    }

    let src_ids: HashSet<&str> = src_notes.iter().map(|n| n.id.as_str()).collect();
    report.notes_gone_from_source = existing.keys().filter(|k| !src_ids.contains(k.as_str())).count();
    report.notes = report.notes_added
        + report.notes_updated
        + report.notes_merged
        + report.notes_conflicted
        + report.notes_kept_local
        + report.notes_unchanged;
    report.conflicted_paths = conflicted_ids
        .iter()
        .filter_map(|id| conn.query_row("SELECT path FROM notes WHERE id = ?1", [id], |r| r.get(0)).ok())
        .collect();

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
