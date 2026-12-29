//! dtj-app：Tauri 2 桌面壳。
//!
//! 前端是纯静态 HTML/JS（ui/，编译期嵌入），通过 IPC 调用这里的命令；
//! 所有数据操作都在 dtj-core 里，连接与密钥只存在于本进程内存。
//! 空闲看门狗线程在超过 DTJ_IDLE_LOCK_SECS（默认 600 秒，0 = 关闭）后
//! 先做检查点快照再锁定。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use dtj_core::error::VaultError;
use dtj_core::sync::VaultAccess;
use dtj_core::sync_target::TargetConfig;
use dtj_core::Vault;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_updater::UpdaterExt;

struct Session {
    vault: Vault,
    last_activity: Instant,
}

struct AppState {
    session: Mutex<Option<Session>>,
    idle_secs: u64,
    /// 上次本地写入（保存/新建/删除…）的时刻：自动同步据此防抖
    last_save: Mutex<Option<Instant>>,
    /// 上次同步跑完的时刻（不论有没有上传）
    last_sync: Mutex<Option<Instant>>,
    /// 是否有同步线程在跑
    syncing: AtomicBool,
}

/// 保存后过多久自动同步（防抖：连续编辑不会每次都上传）
const SYNC_DEBOUNCE_SECS: u64 = 30;
/// 同步失败后多久重试
const SYNC_RETRY_SECS: u64 = 120;

fn mark_saved(state: &AppState) {
    if let Ok(mut g) = state.last_save.lock() {
        *g = Some(Instant::now());
    }
}

fn touch(g: &mut Option<Session>) {
    if let Some(s) = g.as_mut() {
        s.last_activity = Instant::now();
    }
}

fn with_session<T>(
    state: &AppState,
    f: impl FnOnce(&Vault) -> Result<T, String>,
) -> Result<T, String> {
    let mut g = state.session.lock().map_err(|_| "内部状态错误".to_string())?;
    touch(&mut g);
    let s = g.as_mut().ok_or("保管库已锁定")?;
    f(&s.vault)
}

/// 解锁时读取的摘要信息
fn summary(vault: &Vault) -> Result<serde_json::Value, String> {
    let conn = vault.conn();
    let notes: i64 = conn
        .query_row("SELECT COUNT(*) FROM notes WHERE trashed = 0", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let trashed: i64 = conn
        .query_row("SELECT COUNT(*) FROM notes WHERE trashed = 1", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let versions: i64 = conn
        .query_row("SELECT COUNT(*) FROM note_versions", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "notes": notes, "trashed": trashed, "versions": versions }))
}

fn open_and_store(state: &AppState, vault: Vault, path: &str) -> Result<serde_json::Value, String> {
    let s = summary(&vault)?;
    let mut g = state.session.lock().map_err(|_| "内部状态错误".to_string())?;
    *g = Some(Session { vault, last_activity: Instant::now() });
    // 记住这次用的保管库，下次启动预填
    let _ = dtj_core::config::save_last_vault(Path::new(path));
    Ok(s)
}

/// `~/…` 展开成用户目录（解锁屏和建库表单里可以直接写 ~）
fn expand_home(p: &str) -> PathBuf {
    let s = p.trim();
    if let Some(rest) = s.strip_prefix('~') {
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
            if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
                return PathBuf::from(home).join(rest.trim_start_matches(['/', '\\']));
            }
        }
    }
    PathBuf::from(s)
}

#[tauri::command]
fn open_vault(app: AppHandle, state: State<AppState>, path: String, password: String) -> Result<serde_json::Value, String> {
    let path = expand_home(&path);
    let vault = Vault::open(&path, &password).map_err(|e| e.to_string())?;
    let r = open_and_store(&state, vault, &path.to_string_lossy());
    // 解锁后先同步一次（配了目标才会真的跑）
    spawn_sync(&app);
    r
}

#[tauri::command]
fn open_vault_recovery(app: AppHandle, state: State<AppState>, path: String, recovery: String) -> Result<serde_json::Value, String> {
    let path = expand_home(&path);
    let vault = Vault::open_with_recovery(&path, &recovery).map_err(|e| e.to_string())?;
    let r = open_and_store(&state, vault, &path.to_string_lossy());
    spawn_sync(&app);
    r
}

/// 解锁屏预填：上次使用的保管库
#[tauri::command]
fn default_vault() -> Option<String> {
    dtj_core::config::last_vault()
}

/// 锁定：先为未快照的改动做检查点，再关闭连接
fn lock_now(state: &AppState) -> usize {
    let snapshotted = with_session(state, |vault| {
        dtj_core::notes::checkpoint(vault, "lock").map_err(|e| e.to_string())
    })
    .unwrap_or(0);
    if let Ok(mut g) = state.session.lock() {
        *g = None; // 连接关闭，主密钥随内存释放
    }
    snapshotted
}

#[tauri::command]
fn lock(state: State<AppState>) -> Result<serde_json::Value, String> {
    let n = lock_now(&state);
    Ok(serde_json::json!({ "snapshotted": n }))
}

#[tauri::command]
fn session_status(state: State<AppState>) -> serde_json::Value {
    let g = state.session.lock().unwrap();
    match g.as_ref() {
        Some(s) => serde_json::json!({
            "locked": false,
            "idleSeconds": s.last_activity.elapsed().as_secs(),
            "idleLimit": state.idle_secs,
        }),
        None => serde_json::json!({ "locked": true, "idleSeconds": null, "idleLimit": state.idle_secs }),
    }
}

#[tauri::command]
fn list_notes(state: State<AppState>, folder: Option<String>) -> Result<Vec<serde_json::Value>, String> {
    with_session(&state, |vault| {
        let conn = vault.conn();
        let like = folder.as_ref().map(|f| format!("{}%", f));
        let mut stmt = conn
            .prepare("SELECT path, title, is_todo, updated_time FROM notes WHERE (?1 IS NULL OR path LIKE ?1) ORDER BY path")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([like], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        Ok(rows
            .filter_map(|x| x.ok())
            .map(|(path, title, is_todo, updated)| {
                serde_json::json!({
                    "path": path, "title": title,
                    "isTodo": is_todo == 1,
                    "updated": updated,
                })
            })
            .collect())
    })
}

/// 附件 id → (mime, base64 数据)；笔记 id（含 Joplin 原 id）→ path
fn build_link_maps(vault: &Vault) -> Result<(HashMap<String, (String, String)>, HashMap<String, String>), String> {
    let conn = vault.conn();
    let mut res = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT r.id, r.mime, b.data FROM resources_meta r JOIN blobs b ON b.hash = r.blob_hash")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for row in rows.filter_map(|x| x.ok()) {
            let (id, mime, data) = row;
            res.insert(id, (mime, B64.encode(&data)));
        }
    }
    let mut note_map = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT id, COALESCE(imported_from, ''), path FROM notes")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for row in rows.filter_map(|x| x.ok()) {
            let (id, imported_from, path) = row;
            note_map.insert(id, path.clone());
            if !imported_from.is_empty() {
                note_map.insert(imported_from, path);
            }
        }
    }
    Ok((res, note_map))
}

/// 把渲染后的 HTML 里的 Joplin 引用改写为可显示/可点击的形式：
/// 附件图片 src=":/id" → data URI（CSP 允许 img-src data:）；
/// 笔记链接 href=":/id" → data-dtj-path（前端拦截点击跳转）。
fn decorate_html(
    html: &str,
    res: &HashMap<String, (String, String)>,
    note_map: &HashMap<String, String>,
) -> String {
    let re_src = regex::Regex::new(r#"src=":/([0-9a-fA-F]{32})""#).unwrap();
    let re_href = regex::Regex::new(r#"href=":/([0-9a-fA-F]{32})""#).unwrap();
    let with_imgs = re_src
        .replace_all(html, |c: &regex::Captures| {
            let id = c[1].to_lowercase();
            match res.get(&id) {
                Some((mime, b64)) => format!(r#"src="data:{};base64,{}""#, mime, b64),
                None => c[0].to_string(),
            }
        })
        .into_owned();
    re_href
        .replace_all(&with_imgs, |c: &regex::Captures| {
            let id = c[1].to_lowercase();
            match note_map.get(&id) {
                Some(path) => {
                    format!(r##"href="#" data-dtj-path="{}""##, path.replace('"', "&quot;"))
                }
                None => c[0].to_string(),
            }
        })
        .into_owned()
}

fn render_markdown(body: &str) -> String {
    let parser = pulldown_cmark::Parser::new(body);
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, parser);
    html
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// 冲突块里的一边：设备名标签 + 「采用这边」按钮 + 这一边的内容（仍按 Markdown 渲染）
fn conflict_side_html(block: usize, side: u8, s: &dtj_core::sync::ConflictSide) -> String {
    let label = html_escape(&s.label);
    let inner = render_markdown(&s.text);
    let inner = if inner.trim().is_empty() { "<p class=\"muted\">（这一边没有内容）</p>".to_string() } else { inner };
    format!(
        "<div class=\"conflict-side side{side}\"><div class=\"conflict-side-head\"><span class=\"conflict-label\" data-device=\"{label}\">{label}</span>\
         <button class=\"conflict-take\" data-block=\"{block}\" data-side=\"{side}\">✓ 采用这边</button></div>\
         <div class=\"conflict-content\">{inner}</div></div>"
    )
}

/// 正文 → HTML。带冲突标记的块渲染成上下对照的两边（各带「采用」按钮），其余照常渲染。
/// 没有冲突的笔记走普通路径，和以前完全一样。
fn render_body(body: &str) -> String {
    use dtj_core::sync::Segment;
    let segments = dtj_core::sync::split_conflicts(body);
    if !segments.iter().any(|s| matches!(s, Segment::Conflict { .. })) {
        return render_markdown(body);
    }
    let conflicts = segments.iter().filter(|s| matches!(s, Segment::Conflict { .. })).count();
    let mut out = String::new();
    // k 是冲突块的序号（和 resolve_conflicts 的 block 对应），不是段落序号
    let mut k = 0usize;
    for seg in &segments {
        match seg {
            Segment::Text(t) => out.push_str(&render_markdown(t)),
            Segment::Conflict { first, second, .. } => {
                out.push_str(&format!(
                    "<div class=\"conflict-block\"><div class=\"conflict-head\">⚠ 冲突 {} / {conflicts}：两台设备改了同一处。点「采用这边」保留一边，或点「编辑」手动合并。</div>{}</div>",
                    k + 1,
                    conflict_side_html(k, 0, first) + &conflict_side_html(k, 1, second)
                ));
                k += 1;
            }
        }
    }
    out
}

#[tauri::command]
fn read_note(state: State<AppState>, path: String) -> Result<serde_json::Value, String> {
    with_session(&state, |vault| {
        let conn = vault.conn();
        let (id, title, body): (String, String, String) = conn
            .query_row(
                "SELECT id, title, body FROM notes WHERE path = ?1",
                [&path],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|_| format!("找不到笔记: {}", path))?;
        let html = render_body(&body);
        let (res, note_map) = build_link_maps(vault)?;
        let html = decorate_html(&html, &res, &note_map);
        Ok(serde_json::json!({
            "id": id, "path": path, "title": title,
            "html": html, "body": body,
            "conflicts": dtj_core::sync::count_conflicts(&body),
        }))
    })
}

#[tauri::command]
fn search_notes(state: State<AppState>, query: String, limit: Option<usize>) -> Result<Vec<serde_json::Value>, String> {
    with_session(&state, |vault| {
        let hits = dtj_core::search::search(vault, &query, limit.unwrap_or(50)).map_err(|e| e.to_string())?;
        Ok(hits
            .into_iter()
            .map(|(id, path, title)| serde_json::json!({ "id": id, "path": path, "title": title }))
            .collect())
    })
}

#[tauri::command]
fn save_note(state: State<AppState>, note_id: String, body: String) -> Result<serde_json::Value, String> {
    let r = with_session(&state, |vault| {
        let seq = dtj_core::notes::save_note(vault, &note_id, &body).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "seq": seq }))
    });
    if r.as_ref().map(|r| r["seq"].as_i64().unwrap_or(0) > 0).unwrap_or(false) {
        mark_saved(&state);
    }
    r
}

#[tauri::command]
fn create_note(state: State<AppState>, path: String, body: String) -> Result<serde_json::Value, String> {
    let r = with_session(&state, |vault| {
        let (id, seq) = dtj_core::notes::create_note(vault, &path, &body).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({
            "id": id,
            "seq": seq,
            "path": dtj_core::notes::normalize_path(&path),
        }))
    });
    if r.is_ok() {
        mark_saved(&state);
    }
    r
}

#[tauri::command]
fn autosave_note(state: State<AppState>, note_id: String, body: String) -> Result<serde_json::Value, String> {
    let r = with_session(&state, |vault| {
        let changed = dtj_core::notes::autosave_note(vault, &note_id, &body).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "changed": changed }))
    });
    if r.as_ref().map(|r| r["changed"].as_bool().unwrap_or(false)).unwrap_or(false) {
        mark_saved(&state);
    }
    r
}

#[tauri::command]
fn list_note_versions(state: State<AppState>, note_id: String) -> Result<Vec<serde_json::Value>, String> {
    with_session(&state, |vault| {
        let list = dtj_core::versioning::list_versions(vault, &note_id).map_err(|e| e.to_string())?;
        Ok(list
            .into_iter()
            .map(|v| {
                serde_json::json!({
                    "seq": v.seq,
                    "createdTime": v.created_time,
                    "triggerKind": v.trigger_kind,
                    "name": v.name,
                    "size": v.size,
                })
            })
            .collect())
    })
}

#[tauri::command]
fn version_body(state: State<AppState>, note_id: String, seq: i64) -> Result<String, String> {
    with_session(&state, |vault| {
        dtj_core::versioning::version_body(vault, &note_id, seq).map_err(|e| e.to_string())
    })
}

/// 历史版本 vs 当前正文；给了 to_seq 则对比两个版本
#[tauri::command]
fn diff_version(state: State<AppState>, note_id: String, seq: i64, to_seq: Option<i64>) -> Result<String, String> {
    with_session(&state, |vault| {
        match to_seq {
            Some(to) => dtj_core::versioning::diff_versions(vault, &note_id, seq, to)
                .map_err(|e| e.to_string()),
            None => dtj_core::versioning::diff_version_to_current(vault, &note_id, seq)
                .map_err(|e| e.to_string()),
        }
    })
}

/// 恢复历史版本（恢复本身生成新版本，历史永不丢失，无需确认）
#[tauri::command]
fn restore_version(state: State<AppState>, note_id: String, seq: i64) -> Result<serde_json::Value, String> {
    let r = with_session(&state, |vault| {
        let new_seq = dtj_core::versioning::restore(vault, &note_id, seq).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "newSeq": new_seq }))
    });
    if r.is_ok() {
        mark_saved(&state);
    }
    r
}

#[tauri::command]
fn delete_note(state: State<AppState>, note_id: String) -> Result<(), String> {
    let r = with_session(&state, |vault| {
        dtj_core::notes::delete_note(vault, &note_id).map_err(|e| e.to_string())
    });
    if r.is_ok() {
        mark_saved(&state);
    }
    r
}

#[tauri::command]
fn restore_note(state: State<AppState>, note_id: String) -> Result<serde_json::Value, String> {
    let r = with_session(&state, |vault| {
        let path = dtj_core::notes::restore_note(vault, &note_id).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "path": path }))
    });
    if r.is_ok() {
        mark_saved(&state);
    }
    r
}

#[tauri::command]
fn list_trashed(state: State<AppState>) -> Result<Vec<serde_json::Value>, String> {
    with_session(&state, |vault| {
        let rows = dtj_core::notes::list_trashed(vault).map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, path, title, updated)| {
                serde_json::json!({ "id": id, "path": path, "title": title, "updated": updated })
            })
            .collect())
    })
}

// ---- 同步 ----

/// 后台同步线程借保管库的方式：每次 with_vault 加一下会话锁，网络请求期间不占锁
///（占着会让界面上的保存、列表都卡住等网络）。会话锁定时返回 Locked，同步静默中止。
struct SyncAccess {
    app: AppHandle,
}

impl VaultAccess for SyncAccess {
    fn with_vault<T>(&self, f: &mut dyn FnMut(&Vault) -> Result<T, VaultError>) -> Result<T, VaultError> {
        let st = self.app.state::<AppState>();
        let mut g = st.session.lock().map_err(|_| VaultError::Other("内部状态错误".into()))?;
        let s = g.as_mut().ok_or(VaultError::Locked)?;
        f(&s.vault)
    }
}

/// 起一个后台线程跑同步（拉取 → 合并 → 推送）；已在同步中就忽略。返回是否真的起了。
fn spawn_sync(app: &AppHandle) -> bool {
    let st = app.state::<AppState>();
    if st.syncing.swap(true, Ordering::SeqCst) {
        return false;
    }
    let _ = app.emit("sync-progress", serde_json::json!({ "stage": "start" }));
    let handle = app.clone();
    std::thread::spawn(move || {
        let access = SyncAccess { app: handle.clone() };
        let result = dtj_core::sync::run_with(&access, &mut |stage| {
            let name = match stage {
                dtj_core::sync::Stage::Pull => "pull",
                dtj_core::sync::Stage::Push => "push",
            };
            let _ = handle.emit("sync-progress", serde_json::json!({ "stage": name }));
        });
        let st = handle.state::<AppState>();
        if let Ok(mut g) = st.last_sync.lock() {
            // 失败：按「距上次同步已过了间隔 - 重试时间」记，让下一轮更快重试；成功：从现在重新计时
            *g = Some(match &result {
                Err(_) => {
                    let interval = Duration::from_secs(
                        access.with_vault(&mut |v| Ok(dtj_core::sync::interval_secs(v) as u64)).unwrap_or(900),
                    );
                    Instant::now().checked_sub(interval.saturating_sub(Duration::from_secs(SYNC_RETRY_SECS))).unwrap_or_else(Instant::now)
                }
                Ok(_) => Instant::now(),
            });
        }
        st.syncing.store(false, Ordering::SeqCst);
        match result {
            Ok(rep) => {
                let pending: Vec<String> =
                    access.with_vault(&mut |v| dtj_core::sync::pending_conflicts(v)).unwrap_or_default();
                let _ = handle.emit(
                    "sync-done",
                    serde_json::json!({
                        "pulled": rep.pulled,
                        "pushed": rep.pushed_name.is_some(),
                        "pushedBytes": rep.pushed_bytes,
                        "pruned": rep.pruned,
                        "added": rep.merge.added,
                        "applied": rep.merge.applied,
                        "merged": rep.merge.merged,
                        "conflicted": rep.merge.conflicted,
                        "conflictedPaths": rep.merge.conflicted_paths,
                        "unchanged": rep.merge.unchanged,
                        "pendingConflicts": pending,
                        "finishedAt": rep.finished_at,
                    }),
                );
                if rep.pulled > 0 {
                    let _ = handle.emit("notes-changed", ());
                }
            }
            // 同步途中锁定：不提示
            Err(VaultError::Locked) => {}
            Err(e) => {
                let _ = handle.emit("sync-error", serde_json::json!({ "message": e.to_string() }));
            }
        }
    });
    true
}

fn target_json(t: &TargetConfig) -> serde_json::Value {
    match t {
        // 文件夹和 WebDAV 的地址都放在 path / url 字段；密码只给「有没有」
        TargetConfig::Filesystem { path } => serde_json::json!({
            "kind": "filesystem", "path": path.display().to_string(), "url": "", "user": "", "hasPassword": false,
        }),
        TargetConfig::Webdav { url, user, password } => serde_json::json!({
            "kind": "webdav", "path": "", "url": url, "user": user, "hasPassword": !password.is_empty(),
        }),
    }
}

/// 同步状态：目标配置（不含密码）、间隔、设备名、上次同步、带冲突标记待处理的笔记
#[tauri::command]
fn sync_status(state: State<AppState>) -> Result<serde_json::Value, String> {
    let syncing = state.syncing.load(Ordering::SeqCst);
    let g = state.session.lock().map_err(|_| "内部状态错误".to_string())?;
    match g.as_ref() {
        None => Ok(serde_json::json!({ "locked": true, "syncing": syncing })),
        Some(s) => {
            let v = &s.vault;
            let target = dtj_core::sync::get_target(v).map_err(|e| e.to_string())?;
            Ok(serde_json::json!({
                "locked": false,
                "syncing": syncing,
                "target": target.as_ref().map(target_json),
                "describe": target.as_ref().map(|t| t.describe()),
                "intervalMinutes": dtj_core::sync::interval_secs(v) / 60,
                "device": dtj_core::sync::device_name_of(v).map_err(|e| e.to_string())?,
                "lastSyncMs": dtj_core::sync::last_sync_ms(v),
                "pendingConflicts": dtj_core::sync::pending_conflicts(v).map_err(|e| e.to_string())?,
            }))
        }
    }
}

/// 保存同步目标设置。WebDAV 密码留空 = 沿用已保存的（同一地址、同一用户时）
#[tauri::command]
#[allow(clippy::too_many_arguments)] // 表单字段逐个传
fn sync_set_target(
    state: State<AppState>,
    kind: String,
    path: Option<String>,
    url: Option<String>,
    user: Option<String>,
    password: Option<String>,
    interval_minutes: Option<i64>,
    device: Option<String>,
) -> Result<(), String> {
    with_session(&state, |vault| {
        let old = dtj_core::sync::get_target(vault).map_err(|e| e.to_string())?;
        let cfg = match kind.as_str() {
            "filesystem" => TargetConfig::Filesystem {
                path: PathBuf::from(path.unwrap_or_default().trim()),
            },
            "webdav" => {
                let url = url.unwrap_or_default().trim().to_string();
                let user = user.unwrap_or_default().trim().to_string();
                let password = match password {
                    Some(p) if !p.is_empty() => p,
                    _ => match &old {
                        Some(TargetConfig::Webdav { url: ou, user: ou_user, password: op })
                            if *ou == url.trim_end_matches('/') && *ou_user == user => op.clone(),
                        _ => String::new(),
                    },
                };
                TargetConfig::Webdav { url, user, password }
            }
            _ => return Err("未知的目标类型".into()),
        };
        let cfg = cfg.normalized().map_err(|e| e.to_string())?;
        if let Some(m) = interval_minutes {
            dtj_core::sync::set_interval_secs(vault, m * 60).map_err(|e| e.to_string())?;
        }
        if let Some(d) = device {
            if !d.trim().is_empty() {
                dtj_core::sync::set_device_name(vault, &d).map_err(|e| e.to_string())?;
            }
        }
        dtj_core::sync::set_target(vault, &cfg).map_err(|e| e.to_string())
    })
}

#[tauri::command]
fn sync_clear_target(state: State<AppState>) -> Result<(), String> {
    with_session(&state, |vault| dtj_core::sync::clear_target(vault).map_err(|e| e.to_string()))
}

/// 测试一个还没保存的目标配置能不能连上（密码留空且和已保存的目标相同时用已保存的密码）
#[tauri::command]
async fn sync_test_target(
    state: State<'_, AppState>,
    kind: String,
    path: Option<String>,
    url: Option<String>,
    user: Option<String>,
    password: Option<String>,
) -> Result<serde_json::Value, String> {
    let saved: Option<TargetConfig> = {
        let g = state.session.lock().map_err(|_| "内部状态错误".to_string())?;
        match g.as_ref() {
            Some(s) => dtj_core::sync::get_target(&s.vault).map_err(|e| e.to_string())?,
            None => None,
        }
    };
    let cfg = match kind.as_str() {
        "filesystem" => TargetConfig::Filesystem { path: PathBuf::from(path.unwrap_or_default().trim()) },
        "webdav" => {
            let url = url.unwrap_or_default().trim().to_string();
            let user = user.unwrap_or_default().trim().to_string();
            let password = match password {
                Some(p) if !p.is_empty() => p,
                _ => match &saved {
                    Some(TargetConfig::Webdav { url: ou, user: ou_user, password: op })
                        if *ou == url.trim_end_matches('/') && *ou_user == user => op.clone(),
                    _ => String::new(),
                },
            };
            TargetConfig::Webdav { url, user, password }
        }
        _ => return Err("未知的目标类型".into()),
    };
    let cfg = cfg.normalized().map_err(|e| e.to_string())?;
    // 已解锁时顺便看看本保管库自己的目录里有多少包
    let vault_id: Option<String> = {
        let g = state.session.lock().map_err(|_| "内部状态错误".to_string())?;
        match g.as_ref() {
            Some(s) => dtj_core::sync::vault_id(&s.vault).ok(),
            None => None,
        }
    };
    let started = Instant::now();
    let r = tauri::async_runtime::spawn_blocking(move || {
        let n = dtj_core::sync_target::test_connection(&cfg)?;
        let mine = match &vault_id {
            Some(id) => {
                let t = dtj_core::sync_target::open_vault_dir(&cfg, id)?;
                let count = t.list().map(|v| v.len()).unwrap_or(0);
                format!("；本保管库的同步目录里有 {} 个同步包", count)
            }
            None => String::new(),
        };
        Ok::<_, dtj_core::error::VaultError>((n, mine))
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(match r {
        Ok((n, mine)) => serde_json::json!({ "ok": true, "message": format!("连接正常（{} ms），目标根目录下有 {} 个同步包{}", started.elapsed().as_millis(), n, mine) }),
        Err(e) => serde_json::json!({ "ok": false, "message": e.to_string() }),
    })
}

/// 按表单拼目标配置。还没解锁时用：没有已保存的密码可以沿用，WebDAV 必须把密码填全
fn target_from_form(
    kind: &str,
    path: Option<String>,
    url: Option<String>,
    user: Option<String>,
    password: Option<String>,
) -> Result<TargetConfig, String> {
    let cfg = match kind {
        "filesystem" => TargetConfig::Filesystem { path: expand_home(&path.unwrap_or_default()) },
        "webdav" => TargetConfig::Webdav {
            url: url.unwrap_or_default().trim().to_string(),
            user: user.unwrap_or_default().trim().to_string(),
            password: password.unwrap_or_default(),
        },
        _ => return Err("未知的目标类型".into()),
    };
    cfg.normalized().map_err(|e| e.to_string())
}

/// 新设备建库第一步：目标上有哪些保管库（`inkvault-<id>` 子目录）
#[tauri::command]
async fn sync_list_vaults(
    kind: String,
    path: Option<String>,
    url: Option<String>,
    user: Option<String>,
    password: Option<String>,
) -> Result<serde_json::Value, String> {
    let cfg = target_from_form(&kind, path, url, user, password)?;
    let r = tauri::async_runtime::spawn_blocking(move || dtj_core::sync::list_vaults_on_target(&cfg))
        .await
        .map_err(|e| e.to_string())?;
    Ok(match r {
        Ok(vaults) => serde_json::json!({ "ok": true, "vaults": vaults, "message": String::new() }),
        Err(e) => serde_json::json!({ "ok": false, "vaults": [], "message": e.to_string() }),
    })
}

/// 新设备建库：从目标上最新的同步包在本机展开成一个保管库，直接解锁。
/// 主密码就是那个保管库在别的设备上用的主密码（同步包只认它）；目标配置随包写入，解锁后自动同步
#[tauri::command]
#[allow(clippy::too_many_arguments)] // 表单字段逐个传
async fn sync_clone(
    app: AppHandle,
    state: State<'_, AppState>,
    kind: String,
    path: Option<String>,
    url: Option<String>,
    user: Option<String>,
    password: Option<String>,
    vault_id: Option<String>,
    new_path: String,
    vault_password: String,
    device: Option<String>,
) -> Result<serde_json::Value, String> {
    let cfg = target_from_form(&kind, path, url, user, password)?;
    let new_path = expand_home(&new_path);
    if new_path.as_os_str().is_empty() {
        return Err("请填写新保管库文件的位置".into());
    }
    let vault_id = vault_id.filter(|s| !s.trim().is_empty());
    let device = device.map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
    let path_str = new_path.display().to_string();
    let started = Instant::now();
    let (vault, st) = tauri::async_runtime::spawn_blocking(move || {
        let (v, st) =
            dtj_core::sync::clone_from_target_opened(&cfg, &new_path, &vault_password, vault_id.as_deref())?;
        if let Some(d) = device.as_deref() {
            dtj_core::sync::set_device_name(&v, d)?;
        }
        Ok::<_, VaultError>((v, st))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    let summary = open_and_store(&state, vault, &path_str)?;
    // 和解锁一样：进来先同步一次
    spawn_sync(&app);
    Ok(serde_json::json!({
        "path": path_str,
        "notes": st.notes,
        "versions": st.versions,
        "blobs": st.blobs,
        "elapsedMs": started.elapsed().as_millis() as u64,
        "summary": summary,
    }))
}

/// 冲突块采用某一边（side 0 = `<<<<<<<` 那边，1 = `>>>>>>>` 那边；block 省略 = 所有块）。
/// 像普通保存一样生成新版本；之后的自动同步会把它推给其他设备，其他设备上的标记随之消失。
#[tauri::command]
fn sync_resolve_conflict(
    state: State<AppState>,
    note_id: String,
    block: Option<usize>,
    side: u8,
) -> Result<serde_json::Value, String> {
    let r = with_session(&state, |vault| {
        let body: String = vault
            .conn()
            .query_row("SELECT body FROM notes WHERE id = ?1", [&note_id], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        let new_body = dtj_core::sync::resolve_conflicts(&body, block, side == 0)
            .ok_or_else(|| "这个冲突块已经不在了（笔记可能刚被同步更新），重新打开笔记再试".to_string())?;
        let seq = dtj_core::notes::save_note(vault, &note_id, &new_body).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "seq": seq, "remaining": dtj_core::sync::count_conflicts(&new_body) }))
    });
    if r.is_ok() {
        mark_saved(&state);
    }
    r
}

/// 手动同步：立即返回，进度和结果走 sync-progress / sync-done / sync-error 事件
#[tauri::command]
fn sync_run(app: AppHandle) -> bool {
    let started = spawn_sync(&app);
    if !started {
        let _ = app.emit("sync-progress", serde_json::json!({ "stage": "busy" }));
    }
    started
}

// ---- 自动更新 ----

/// 更新端点：默认用配置里的；DTJ_UPDATE_ENDPOINT 可覆盖（本地测试/换源）
fn updater_builder(
    app: &AppHandle,
) -> Result<tauri_plugin_updater::UpdaterBuilder, String> {
    let mut b = app.updater_builder();
    if let Ok(ep) = std::env::var("DTJ_UPDATE_ENDPOINT") {
        if !ep.is_empty() {
            let u = url::Url::parse(&ep).map_err(|e| format!("DTJ_UPDATE_ENDPOINT 无效: {e}"))?;
            b = b.endpoints(vec![u]).map_err(|e| e.to_string())?;
        }
    }
    Ok(b)
}

#[derive(serde::Serialize)]
struct UpdateInfo {
    version: String,
    current: String,
    notes: Option<String>,
}

async fn do_check(app: &AppHandle) -> Result<Option<UpdateInfo>, String> {
    let updater = updater_builder(app)?.build().map_err(|e| e.to_string())?;
    let update = updater.check().await.map_err(|e| e.to_string())?;
    Ok(update.map(|u| UpdateInfo {
        version: u.version.clone(),
        current: u.current_version.clone(),
        notes: u.body.clone(),
    }))
}

#[tauri::command]
async fn check_update(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
    do_check(&app).await
}

/// 下载并安装更新；安装后由插件自动重启（deb 走 dpkg -i，会弹系统授权窗口）
#[tauri::command]
async fn update_install(app: AppHandle) -> Result<String, String> {
    let updater = updater_builder(&app)?
        .restart_after_install(true)
        .build()
        .map_err(|e| e.to_string())?;
    let update = updater
        .check()
        .await
        .map_err(|e| e.to_string())?
        .ok_or("当前已是最新版本")?;
    let version = update.version.clone();
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(|e| e.to_string())?;
    Ok(format!("更新 {version} 已安装，应用即将重启"))
}

fn main() {
    let idle_secs: u64 = std::env::var("DTJ_IDLE_LOCK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);

    tauri::Builder::default()
        .manage(AppState {
            session: Mutex::new(None),
            idle_secs,
            last_save: Mutex::new(None),
            last_sync: Mutex::new(None),
            syncing: AtomicBool::new(false),
        })
        .setup(|app| {
            // 自动更新插件（桌面端）
            #[cfg(desktop)]
            app.handle().plugin(tauri_plugin_updater::Builder::new().build())?;

            // 启动静默检查：有新版本就广播给界面（不打断使用）
            let up_handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(2));
                let _ = tauri::async_runtime::block_on(async {
                    if let Ok(Some(info)) = do_check(&up_handle).await {
                        let _ = up_handle.emit("update-available", &info);
                    }
                });
            });

            // 托盘：显示窗口 / 立即锁定 / 退出
            let show = MenuItem::with_id(app, "show", "显示窗口", true, None::<&str>)?;
            let lock = MenuItem::with_id(app, "lock", "立即锁定", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &lock, &quit])?;
            let mut tray = TrayIconBuilder::with_id("dtj-tray")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .tooltip("墨匣 InkVault —— 加密笔记保管库")
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show" => show_main_window(app),
                    "lock" => {
                        lock_now(&app.state::<AppState>());
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: tauri::tray::MouseButton::Left,
                        button_state: tauri::tray::MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon().cloned() {
                tray = tray.icon(icon);
            }
            tray.build(app)?;

            // 空闲看门狗
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(15));
                let st = handle.state::<AppState>();
                if st.idle_secs == 0 {
                    continue;
                }
                let mut g = match st.session.lock() {
                    Ok(g) => g,
                    Err(_) => continue,
                };
                let expired = g
                    .as_ref()
                    .map(|s| s.last_activity.elapsed().as_secs() > st.idle_secs)
                    .unwrap_or(false);
                if expired {
                    if let Some(s) = g.as_mut() {
                        // 空闲超时：先保住未快照的改动，再关闭连接
                        let _ = dtj_core::notes::checkpoint(&s.vault, "lock");
                    }
                    *g = None;
                }
            });

            // 自动同步：每 10 秒看一次——已解锁 + 配了目标 + 没在同步，
            // 且（上次保存已过 30 秒并有新改动 或 距上次同步超过间隔）就起一个同步线程
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(10));
                if sync_due(&handle) {
                    spawn_sync(&handle);
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // 关闭窗口 = 隐藏到托盘，并在隐藏前锁定（检查点 + 清密钥）
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                lock_now(&window.app_handle().state::<AppState>());
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            open_vault,
            open_vault_recovery,
            default_vault,
            lock,
            session_status,
            list_notes,
            read_note,
            search_notes,
            save_note,
            create_note,
            autosave_note,
            list_note_versions,
            version_body,
            diff_version,
            restore_version,
            delete_note,
            restore_note,
            list_trashed,
            check_update,
            update_install,
            sync_status,
            sync_set_target,
            sync_clear_target,
            sync_test_target,
            sync_list_vaults,
            sync_clone,
            sync_run,
            sync_resolve_conflict
        ])
        .run(tauri::generate_context!())
        .expect("dtj-app 运行失败");
}

/// 到没到该自动同步的时候（判断期间短暂持有会话锁，起线程前放开）
fn sync_due(app: &AppHandle) -> bool {
    let st = app.state::<AppState>();
    if st.syncing.load(Ordering::SeqCst) {
        return false;
    }
    let since_save = st.last_save.lock().ok().and_then(|g| (*g).map(|t| t.elapsed().as_secs()));
    let since_sync = st.last_sync.lock().ok().and_then(|g| (*g).map(|t| t.elapsed().as_secs()));
    let g = match st.session.lock() {
        Ok(g) => g,
        Err(_) => return false,
    };
    let Some(s) = g.as_ref() else { return false };
    let configured = dtj_core::sync::get_target(&s.vault).map(|t| t.is_some()).unwrap_or(false);
    if !configured {
        return false;
    }
    let interval = dtj_core::sync::interval_secs(&s.vault) as u64;
    drop(g);
    // 保存后防抖 30 秒，且这次保存还没同步过
    let due_save = match (since_save, since_sync) {
        (Some(a), Some(b)) => a >= SYNC_DEBOUNCE_SECS && a < b,
        (Some(a), None) => a >= SYNC_DEBOUNCE_SECS,
        _ => false,
    };
    let due_interval = since_sync.is_none_or(|b| b >= interval);
    due_save || due_interval
}

fn show_main_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decorate_rewrites_images_and_note_links() {
        let mut res = HashMap::new();
        res.insert(
            "11111111111111111111111111111111".to_string(),
            ("image/png".to_string(), "aGk=".to_string()),
        );
        let mut note_map = HashMap::new();
        note_map.insert(
            "22222222222222222222222222222222".to_string(),
            "工作/随笔.md".to_string(),
        );
        let html = r#"<p><img src=":/11111111111111111111111111111111" alt="x" />
<a href=":/22222222222222222222222222222222">随笔</a>
<a href=":/33333333333333333333333333333333">未知</a></p>"#;
        let out = decorate_html(html, &res, &note_map);
        assert!(out.contains(r#"src="data:image/png;base64,aGk=""#));
        assert!(out.contains(r#"data-dtj-path="工作/随笔.md""#));
        // 未知的 id 保持原样
        assert!(out.contains(r#"href=":/33333333333333333333333333333333""#));
    }

    /// 冲突块渲染成两边对照：按钮上的块序号是冲突块的序号（从 0 数），不是段落序号
    #[test]
    fn conflict_blocks_are_numbered_by_conflict_index() {
        let html = render_body("L1\nL2\n<<<<<<< laptop\n本机改\n=======\n另一设备改\n>>>>>>> phone\nL3\n<<<<<<< a\nA\n=======\nB\n>>>>>>> b\n");
        assert!(html.contains("冲突 1 / 2") && html.contains("冲突 2 / 2"), "{html}");
        assert!(html.contains(r#"data-block="0" data-side="0""#));
        assert!(html.contains(r#"data-block="0" data-side="1""#));
        assert!(html.contains(r#"data-block="1" data-side="1""#));
        assert!(!html.contains(r#"data-block="2""#));
        assert!(html.contains("<p>本机改</p>") && html.contains("<p>另一设备改</p>"), "两边内容仍按 Markdown 渲染");
        assert!(!html.contains("&lt;&lt;&lt;&lt;&lt;&lt;&lt;"), "标记本身不再出现在渲染结果里");
        // 没有冲突的正文走普通渲染
        assert_eq!(render_body("plain\n"), "<p>plain</p>\n");
        // 设备名里的特殊字符要转义
        let html = render_body("<<<<<<< a<b\nx\n=======\ny\n>>>>>>> c\n");
        assert!(html.contains("data-device=\"a&lt;b\">a&lt;b</span>"), "{html}");
    }

    #[test]
    fn expand_home_handles_tilde_prefixes() {
        // 和实现用同一套解析（Windows 没有 HOME，只有 USERPROFILE）；都没有就没什么可测
        let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) else {
            return;
        };
        assert_eq!(expand_home("~/notes.dtj"), PathBuf::from(&home).join("notes.dtj"));
        assert_eq!(expand_home("  ~  "), PathBuf::from(&home));
        assert_eq!(expand_home("~foo/notes.dtj"), PathBuf::from("~foo/notes.dtj"), "没有斜杠的 ~ 不展开");
        assert_eq!(expand_home("/etc/x.dtj"), PathBuf::from("/etc/x.dtj"));
    }
}
