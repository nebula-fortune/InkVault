//! dtj-app：Tauri 2 桌面壳。
//!
//! 前端是纯静态 HTML/JS（ui/，编译期嵌入），通过 IPC 调用这里的命令；
//! 所有数据操作都在 dtj-core 里，连接与密钥只存在于本进程内存。
//! 空闲看门狗线程在超过 DTJ_IDLE_LOCK_SECS（默认 600 秒，0 = 关闭）后
//! 先做检查点快照再锁定。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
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

#[tauri::command]
fn open_vault(state: State<AppState>, path: String, password: String) -> Result<serde_json::Value, String> {
    let vault = Vault::open(&PathBuf::from(&path), &password).map_err(|e| e.to_string())?;
    open_and_store(&state, vault, &path)
}

#[tauri::command]
fn open_vault_recovery(state: State<AppState>, path: String, recovery: String) -> Result<serde_json::Value, String> {
    let vault = Vault::open_with_recovery(&PathBuf::from(&path), &recovery).map_err(|e| e.to_string())?;
    open_and_store(&state, vault, &path)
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
        let parser = pulldown_cmark::Parser::new(&body);
        let mut html = String::new();
        pulldown_cmark::html::push_html(&mut html, parser);
        let (res, note_map) = build_link_maps(vault)?;
        let html = decorate_html(&html, &res, &note_map);
        Ok(serde_json::json!({
            "id": id, "path": path, "title": title,
            "html": html, "body": body,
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
    with_session(&state, |vault| {
        let seq = dtj_core::notes::save_note(vault, &note_id, &body).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "seq": seq }))
    })
}

#[tauri::command]
fn create_note(state: State<AppState>, path: String, body: String) -> Result<serde_json::Value, String> {
    with_session(&state, |vault| {
        let (id, seq) = dtj_core::notes::create_note(vault, &path, &body).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({
            "id": id,
            "seq": seq,
            "path": dtj_core::notes::normalize_path(&path),
        }))
    })
}

#[tauri::command]
fn autosave_note(state: State<AppState>, note_id: String, body: String) -> Result<serde_json::Value, String> {
    with_session(&state, |vault| {
        let changed = dtj_core::notes::autosave_note(vault, &note_id, &body).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "changed": changed }))
    })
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
    with_session(&state, |vault| {
        let new_seq = dtj_core::versioning::restore(vault, &note_id, seq).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "newSeq": new_seq }))
    })
}

#[tauri::command]
fn delete_note(state: State<AppState>, note_id: String) -> Result<(), String> {
    with_session(&state, |vault| {
        dtj_core::notes::delete_note(vault, &note_id).map_err(|e| e.to_string())
    })
}

#[tauri::command]
fn restore_note(state: State<AppState>, note_id: String) -> Result<serde_json::Value, String> {
    with_session(&state, |vault| {
        let path = dtj_core::notes::restore_note(vault, &note_id).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "path": path }))
    })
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
        .manage(AppState { session: Mutex::new(None), idle_secs })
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
            update_install
        ])
        .run(tauri::generate_context!())
        .expect("dtj-app 运行失败");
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
}
