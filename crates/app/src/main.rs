//! dtj-app：Tauri 2 桌面壳。
//!
//! 前端是纯静态 HTML/JS（ui/，编译期嵌入），通过 IPC 调用这里的命令；
//! 所有数据操作都在 dtj-core 里，连接与密钥只存在于本进程内存。
//! 空闲看门狗线程在超过 DTJ_IDLE_LOCK_SECS（默认 600 秒，0 = 关闭）后自动锁定。

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dtj_core::Vault;
use tauri::{Manager, State};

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

#[tauri::command]
fn open_vault(state: State<AppState>, path: String, password: String) -> Result<serde_json::Value, String> {
    let vault = Vault::open(&PathBuf::from(&path), &password).map_err(|e| e.to_string())?;
    let notes: i64 = vault
        .conn()
        .query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let versions: i64 = vault
        .conn()
        .query_row("SELECT COUNT(*) FROM note_versions", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let mut g = state.session.lock().map_err(|_| "内部状态错误".to_string())?;
    *g = Some(Session { vault, last_activity: Instant::now() });
    Ok(serde_json::json!({ "notes": notes, "versions": versions }))
}

#[tauri::command]
fn open_vault_recovery(state: State<AppState>, path: String, recovery: String) -> Result<serde_json::Value, String> {
    let vault = Vault::open_with_recovery(&PathBuf::from(&path), &recovery).map_err(|e| e.to_string())?;
    let notes: i64 = vault
        .conn()
        .query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let versions: i64 = vault
        .conn()
        .query_row("SELECT COUNT(*) FROM note_versions", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let mut g = state.session.lock().map_err(|_| "内部状态错误".to_string())?;
    *g = Some(Session { vault, last_activity: Instant::now() });
    Ok(serde_json::json!({ "notes": notes, "versions": versions }))
}

#[tauri::command]
fn lock(state: State<AppState>) -> Result<(), String> {
    let mut g = state.session.lock().map_err(|_| "内部状态错误".to_string())?;
    *g = None; // 连接关闭，主密钥随内存释放
    Ok(())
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

#[tauri::command]
fn read_note(state: State<AppState>, path: String) -> Result<serde_json::Value, String> {
    with_session(&state, |vault| {
        let conn = vault.conn();
        let (title, body): (String, String) = conn
            .query_row(
                "SELECT title, body FROM notes WHERE path = ?1",
                [&path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| format!("找不到笔记: {}", path))?;
        let parser = pulldown_cmark::Parser::new(&body);
        let mut html = String::new();
        pulldown_cmark::html::push_html(&mut html, parser);
        Ok(serde_json::json!({ "path": path, "title": title, "html": html }))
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

fn main() {
    let idle_secs: u64 = std::env::var("DTJ_IDLE_LOCK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);

    tauri::Builder::default()
        .manage(AppState { session: Mutex::new(None), idle_secs })
        .setup(|app| {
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
                if let Some(s) = g.as_ref() {
                    if s.last_activity.elapsed().as_secs() > st.idle_secs {
                        *g = None; // 空闲超时：关闭连接，密钥随内存释放
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            open_vault,
            open_vault_recovery,
            lock,
            session_status,
            list_notes,
            read_note,
            search_notes
        ])
        .run(tauri::generate_context!())
        .expect("dtj-app 运行失败");
}
