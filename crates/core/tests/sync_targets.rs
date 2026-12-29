//! 同步目标：两个保管库共用一个「哑存储」目录（文件系统 / WebDAV），模拟两台设备同步。

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use dtj_core::notes;
use dtj_core::sync;
use dtj_core::sync_target::{self, TargetConfig};
use dtj_core::vault::Vault;
use dtj_core::VaultError;
use tempfile::TempDir;

const PW: &str = "sync targets password";
const SHARED: &str = "工作/共享.md";
const BASE_BODY: &str = "L1\nL2\nL3\nL4";

fn body_of(v: &Vault, path: &str) -> String {
    v.conn().query_row("SELECT body FROM notes WHERE path = ?1", [path], |r| r.get(0)).unwrap()
}

fn id_of(v: &Vault, path: &str) -> String {
    v.conn().query_row("SELECT id FROM notes WHERE path = ?1", [path], |r| r.get(0)).unwrap()
}

fn count(v: &Vault, sql: &str) -> i64 {
    v.conn().query_row(sql, [], |r| r.get(0)).unwrap()
}

fn list_bundles(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".dtjsync"))
        .collect();
    sync_target::sort_bundles(&mut names);
    names
}

/// A 设备建库、写好初始内容、配好目标；返回（保管库, 目标配置, 远端目录, 共享笔记 id）
fn device_a(dir: &TempDir, device: &str) -> (Vault, TargetConfig, std::path::PathBuf, String) {
    let remote = dir.path().join("remote");
    let cfg = TargetConfig::Filesystem { path: remote.clone() };
    let (a, _) = Vault::create(&dir.path().join("a.dtj"), PW, false).unwrap();
    sync::set_device_name(&a, device).unwrap();
    sync::set_target(&a, &cfg).unwrap();
    let (id, _) = notes::create_note(&a, SHARED, BASE_BODY).unwrap();
    notes::create_note(&a, "工作/只有A.md", "A only").unwrap();
    let vault_dir = remote.join(sync_target::vault_dir_name(&sync::vault_id(&a).unwrap()));
    (a, cfg, vault_dir, id)
}

/// 两台设备共用一个文件夹：A 推送，B 克隆；不相干的修改三路合并收敛
#[test]
fn sync_targets_flow() {
    let dir = TempDir::new().unwrap();
    let (a, cfg, vault_dir, shared_a) = device_a(&dir, "phone");
    let rep = sync::run(&a).unwrap();
    assert_eq!(rep.pulled, 0);
    assert!(rep.pushed_name.is_some());
    assert_eq!(list_bundles(&vault_dir).len(), 1);

    // 没有变化：不重复上传
    let rep = sync::run(&a).unwrap();
    assert!(rep.pushed_name.is_none(), "无变化时不应推送");
    assert_eq!(list_bundles(&vault_dir).len(), 1);

    // B 新设备：从目标克隆
    let b_path = dir.path().join("b.dtj");
    let (_, st) = sync::clone_from_target(&cfg, &b_path, PW, None).unwrap();
    assert_eq!(st.notes, 2);
    let b = Vault::open(&b_path, PW).unwrap();
    assert_eq!(sync::get_target(&b).unwrap(), Some(cfg.clone()));
    sync::set_device_name(&b, "laptop").unwrap();
    assert_eq!(body_of(&b, SHARED), BASE_BODY);
    // 克隆出来的库已见过远端状态：没有修改就不推送
    let rb = sync::run(&b).unwrap();
    assert_eq!(rb.pulled, 0);
    assert!(rb.pushed_name.is_none());

    // 两边改同一篇的不同位置
    notes::save_note(&a, &shared_a, "A1\nL2\nL3\nL4").unwrap();
    let shared_b = id_of(&b, SHARED);
    notes::save_note(&b, &shared_b, "L1\nL2\nL3\nB4").unwrap();
    sync::run(&a).unwrap();
    let rb = sync::run(&b).unwrap();
    assert_eq!(rb.pulled, 1);
    assert_eq!(rb.merge.merged, 1, "{:?}", rb.merge);
    assert_eq!(rb.merge.conflicted, 0);
    assert_eq!(body_of(&b, SHARED), "A1\nL2\nL3\nB4");
    // A 拉到 B 合并好的正文：自己的修改已经在里面，直接采用（git 的 fast-forward）
    let ra = sync::run(&a).unwrap();
    assert_eq!(ra.pulled, 1);
    assert_eq!(ra.merge.applied, 1, "{:?}", ra.merge);
    assert_eq!(ra.merge.conflicted, 0);
    assert_eq!(body_of(&a, SHARED), "A1\nL2\nL3\nB4", "两边收敛到同一正文");
    // 收敛之后再同步：无事可做
    let ra = sync::run(&a).unwrap();
    assert_eq!(ra.pulled, 0);
    assert!(ra.pushed_name.is_none());
    let rb = sync::run(&b).unwrap();
    assert_eq!(rb.pulled, 1, "A 合并后推的包");
    assert_eq!(rb.merge.unchanged, 2);
    assert!(rb.pushed_name.is_none());

    // 推上去的包里没有目标凭据（文件系统目标的路径也不带）
    let first = vault_dir.join(list_bundles(&vault_dir)[0].clone());
    let work = dir.path().join("peek.dtj");
    sync::unpack_bundle(&first, &work, PW).unwrap();
    let w = Vault::open(&work, PW).unwrap();
    assert_eq!(sync::get_target(&w).unwrap(), None, "同步包不能带目标配置");
    let has: i64 = count(&w, "SELECT COUNT(*) FROM meta WHERE key LIKE 'sync.target%'");
    assert_eq!(has, 0);

    // 连推 12 次：远端只保留 KEEP_BUNDLES 个，最旧的被删
    let only_a = id_of(&a, "工作/只有A.md");
    let mut pushed = Vec::new();
    for i in 0..12 {
        notes::save_note(&a, &only_a, &format!("第 {} 次修改", i)).unwrap();
        let r = sync::run(&a).unwrap();
        pushed.push(r.pushed_name.clone().expect("有修改就要推送"));
    }
    let remaining = list_bundles(&vault_dir);
    assert_eq!(remaining.len(), sync::KEEP_BUNDLES);
    assert_eq!(remaining.last().unwrap(), pushed.last().unwrap());
    assert!(!remaining.contains(&pushed[0].clone()), "最旧的包被清理");

    // B 落后很多（中间的包已被清理）：合并现有的包同样追上
    let rb = sync::run(&b).unwrap();
    assert_eq!(rb.pulled, sync::KEEP_BUNDLES);
    assert_eq!(body_of(&b, "工作/只有A.md"), "第 11 次修改");
    drop(b);

    // 别的保管库的包混进目录：明确报错、不合并，移走后恢复
    let (c, _) = Vault::create(&dir.path().join("c.dtj"), "another vault", false).unwrap();
    notes::create_note(&c, "入侵.md", "not yours").unwrap();
    let foreign = dir.path().join("foreign.dtjsync");
    sync::export_bundle(&c, &foreign).unwrap();
    drop(c);
    let notes_before = count(&a, "SELECT COUNT(*) FROM notes");
    std::fs::copy(&foreign, vault_dir.join("sync-1-intruder.dtjsync")).unwrap();
    let err = sync::run(&a).unwrap_err();
    assert!(matches!(err, VaultError::Other(ref m) if m.contains("不属于这个保管库")), "{err}");
    assert_eq!(count(&a, "SELECT COUNT(*) FROM notes"), notes_before);
    std::fs::remove_file(vault_dir.join("sync-1-intruder.dtjsync")).unwrap();
    sync::run(&a).unwrap();
    assert_eq!(count(&a, "SELECT COUNT(*) FROM notes"), notes_before);
}

/// 两台设备离线各改同一行：都带冲突标记、双方内容都在，两边的标记逐字相同、不来回翻转；
/// 一台设备上处理好之后另一台自动跟上
#[test]
fn same_line_conflict_is_symmetric_and_resolves() {
    let dir = TempDir::new().unwrap();
    let (a, cfg, _vault_dir, shared_a) = device_a(&dir, "phone");
    sync::run(&a).unwrap();
    let b_path = dir.path().join("b.dtj");
    sync::clone_from_target(&cfg, &b_path, PW, None).unwrap();
    let b = Vault::open(&b_path, PW).unwrap();
    sync::set_device_name(&b, "laptop").unwrap();
    let shared_b = id_of(&b, SHARED);

    notes::save_note(&a, &shared_a, "L1\nPHONE\nL3\nL4").unwrap();
    notes::save_note(&b, &shared_b, "L1\nLAPTOP\nL3\nL4").unwrap();
    sync::run(&a).unwrap();
    let rb = sync::run(&b).unwrap();
    assert_eq!(rb.merge.conflicted, 1);
    assert_eq!(rb.merge.conflicted_paths, vec![SHARED.to_string()]);
    let marked = "<<<<<<< laptop\nLAPTOP\n=======\nPHONE\n>>>>>>> phone";
    assert_eq!(body_of(&b, SHARED), format!("L1\n{marked}\nL3\nL4"));
    assert_eq!(sync::pending_conflicts(&b).unwrap(), vec![SHARED.to_string()]);

    let ra = sync::run(&a).unwrap();
    assert_eq!(ra.merge.conflicted, 1);
    assert_eq!(body_of(&a, SHARED), body_of(&b, SHARED), "两台设备的冲突标记逐字相同");

    // 没人处理：再同步也不翻转、不套娃、不重复推送
    let rb = sync::run(&b).unwrap();
    assert_eq!(rb.pulled, 1);
    assert!(rb.pushed_name.is_none());
    assert_eq!(body_of(&b, SHARED), body_of(&a, SHARED));
    assert_eq!(body_of(&b, SHARED).matches("<<<<<<< ").count(), 1);

    // 在 B 上处理好冲突 → A 的标记自动被替换成处理好的正文
    notes::save_note(&b, &shared_b, "L1\n已处理\nL3\nL4").unwrap();
    sync::run(&b).unwrap();
    let ra = sync::run(&a).unwrap();
    assert_eq!(ra.merge.applied, 1);
    assert_eq!(body_of(&a, SHARED), "L1\n已处理\nL3\nL4");
    assert!(sync::pending_conflicts(&a).unwrap().is_empty());
    // A 原来的那一版还在历史里
    let versions = dtj_core::versioning::list_versions(&a, &shared_a).unwrap();
    let has_phone = (1..=versions.len() as i64)
        .any(|s| dtj_core::versioning::version_body(&a, &shared_a, s).unwrap().contains("PHONE"));
    assert!(has_phone);
}

/// A 先合并了冲突并推送，B 之后才同步：B 直接采用 A 合并好的结果，不再套一层标记
#[test]
fn conflict_already_merged_elsewhere_is_not_nested() {
    let dir = TempDir::new().unwrap();
    let (a, cfg, _vault_dir, shared_a) = device_a(&dir, "phone");
    sync::run(&a).unwrap();
    let b_path = dir.path().join("b.dtj");
    sync::clone_from_target(&cfg, &b_path, PW, None).unwrap();
    let b = Vault::open(&b_path, PW).unwrap();
    sync::set_device_name(&b, "laptop").unwrap();
    let shared_b = id_of(&b, SHARED);

    notes::save_note(&a, &shared_a, "L1\nPHONE\nL3\nL4").unwrap();
    notes::save_note(&b, &shared_b, "L1\nLAPTOP\nL3\nL4").unwrap();
    sync::run(&b).unwrap(); // B 先推
    let ra = sync::run(&a).unwrap(); // A 拉到 B 的修改：冲突、合并、推送
    assert_eq!(ra.merge.conflicted, 1);
    let rb = sync::run(&b).unwrap(); // B 拉到 A 合并好的结果
    // 直接采用（不是再合并一次）；标记还在，所以仍然提示有冲突要处理
    assert_eq!(rb.merge.applied, 1, "{:?}", rb.merge);
    assert_eq!(rb.merge.merged, 0, "不应再合并一次");
    assert_eq!(rb.merge.conflicted, 1);
    assert_eq!(body_of(&b, SHARED), body_of(&a, SHARED));
    assert_eq!(body_of(&b, SHARED).matches("<<<<<<< ").count(), 1, "不套娃");
    assert!(body_of(&b, SHARED).contains("LAPTOP") && body_of(&b, SHARED).contains("PHONE"));
}

/// B 落后两个包：前一个带着 A 合并出的冲突标记，后一个已经是 A 处理好的正文。
/// 一次拉取追上后 B 的正文干净，报告里也不该再把这条列为「需要手动处理」
/// （各包的统计是累加的，冲突要以拉取结束后的实际状态为准）
#[test]
fn catching_up_in_one_pull_reports_only_unresolved_conflicts() {
    let dir = TempDir::new().unwrap();
    let (a, cfg, _vault_dir, shared_a) = device_a(&dir, "phone");
    sync::run(&a).unwrap();
    let b_path = dir.path().join("b.dtj");
    sync::clone_from_target(&cfg, &b_path, PW, None).unwrap();
    let b = Vault::open(&b_path, PW).unwrap();
    sync::set_device_name(&b, "laptop").unwrap();
    let shared_b = id_of(&b, SHARED);

    notes::save_note(&a, &shared_a, "L1\nPHONE\nL3\nL4").unwrap();
    notes::save_note(&b, &shared_b, "L1\nLAPTOP\nL3\nL4").unwrap();
    sync::run(&b).unwrap(); // B 先推
    let ra = sync::run(&a).unwrap(); // A 撞上冲突：带标记推送
    assert_eq!(ra.merge.conflicted, 1);
    notes::save_note(&a, &shared_a, "L1\n已处理\nL3\nL4").unwrap();
    sync::run(&a).unwrap(); // A 处理好后再推

    let rb = sync::run(&b).unwrap();
    assert_eq!(rb.pulled, 2);
    assert_eq!(body_of(&b, SHARED), "L1\n已处理\nL3\nL4");
    assert_eq!(rb.merge.conflicted, 0, "{:?}", rb.merge);
    assert!(rb.merge.conflicted_paths.is_empty());
    assert!(sync::pending_conflicts(&b).unwrap().is_empty());
    // A 原来两边的内容都还在 B 的历史里
    let versions = dtj_core::versioning::list_versions(&b, &shared_b).unwrap();
    for word in ["LAPTOP", "PHONE"] {
        let kept = (1..=versions.len() as i64)
            .any(|s| dtj_core::versioning::version_body(&b, &shared_b, s).unwrap().contains(word));
        assert!(kept, "{word} 应留在版本历史里");
    }
}

/// B 采用的是 A 合并出的标记：这套冲突对方见过，之后 A 处理好推上来，B 直接跟上、不再撞一次
#[test]
fn markers_adopted_from_other_device_follow_its_resolution() {
    let dir = TempDir::new().unwrap();
    let (a, cfg, _vault_dir, shared_a) = device_a(&dir, "phone");
    sync::run(&a).unwrap();
    let b_path = dir.path().join("b.dtj");
    sync::clone_from_target(&cfg, &b_path, PW, None).unwrap();
    let b = Vault::open(&b_path, PW).unwrap();
    sync::set_device_name(&b, "laptop").unwrap();
    let shared_b = id_of(&b, SHARED);

    notes::save_note(&a, &shared_a, "L1\nPHONE\nL3\nL4").unwrap();
    notes::save_note(&b, &shared_b, "L1\nLAPTOP\nL3\nL4").unwrap();
    sync::run(&b).unwrap();
    sync::run(&a).unwrap(); // A 带着标记推送
    let rb = sync::run(&b).unwrap();
    assert_eq!(rb.merge.conflicted, 1);
    assert_eq!(sync::pending_conflicts(&b).unwrap(), vec![SHARED.to_string()]);

    notes::save_note(&a, &shared_a, "L1\n已处理\nL3\nL4").unwrap();
    sync::run(&a).unwrap();
    let rb = sync::run(&b).unwrap();
    assert_eq!(rb.merge.applied, 1, "{:?}", rb.merge);
    assert_eq!(rb.merge.conflicted, 0, "{:?}", rb.merge);
    assert_eq!(body_of(&b, SHARED), "L1\n已处理\nL3\nL4");
    assert!(sync::pending_conflicts(&b).unwrap().is_empty());
}

/// 两台设备都离线、各自推送了没拉取过的包，再各自同步：收敛到同一正文
#[test]
fn offline_concurrent_pushes_converge() {
    let dir = TempDir::new().unwrap();
    let (a, cfg, _vault_dir, shared_a) = device_a(&dir, "phone");
    sync::run(&a).unwrap();
    let b_path = dir.path().join("b.dtj");
    sync::clone_from_target(&cfg, &b_path, PW, None).unwrap();
    let b = Vault::open(&b_path, PW).unwrap();
    sync::set_device_name(&b, "laptop").unwrap();
    let shared_b = id_of(&b, SHARED);

    // 离线：各自只推送不拉取
    notes::save_note(&a, &shared_a, "A1\nL2\nL3\nL4").unwrap();
    notes::create_note(&a, "工作/A离线新增.md", "from A").unwrap();
    sync::push(&a, &cfg).unwrap();
    notes::save_note(&b, &shared_b, "L1\nL2\nL3\nB4").unwrap();
    notes::create_note(&b, "工作/B离线新增.md", "from B").unwrap();
    sync::push(&b, &cfg).unwrap();

    // 各自同步（顺序任意）
    sync::run(&b).unwrap();
    sync::run(&a).unwrap();
    sync::run(&b).unwrap();
    sync::run(&a).unwrap();
    assert_eq!(body_of(&a, SHARED), "A1\nL2\nL3\nB4");
    assert_eq!(body_of(&b, SHARED), body_of(&a, SHARED));
    assert_eq!(count(&a, "SELECT COUNT(*) FROM notes WHERE trashed = 0"), 4);
    assert_eq!(count(&b, "SELECT COUNT(*) FROM notes WHERE trashed = 0"), 4);
    assert_eq!(body_of(&a, "工作/B离线新增.md"), "from B");
    assert_eq!(body_of(&b, "工作/A离线新增.md"), "from A");
}

/// 新设备建库（GUI 解锁界面的「从同步目标建库」）：能列出目标上的保管库；文件夹不存在明确报错；
/// 克隆出来的库用自己的设备名，不沿用包里带来的对方设备名
#[test]
fn clone_lists_vaults_and_uses_local_device_name() {
    let dir = TempDir::new().unwrap();
    let (a, cfg, _vault_dir, _) = device_a(&dir, "phone");
    sync::run(&a).unwrap();
    let id = sync::vault_id(&a).unwrap();
    let found = sync::list_vaults_on_target(&cfg).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].id.as_str(), found[0].bundles), (id.as_str(), 1));
    let missing = TargetConfig::Filesystem { path: dir.path().join("不存在的目录") };
    let err = sync::list_vaults_on_target(&missing).unwrap_err().to_string();
    assert!(err.contains("文件夹不存在"), "{err}");

    let new_path = dir.path().join("c.dtj");
    let (c, st) = sync::clone_from_target_opened(&cfg, &new_path, PW, Some(&id)).unwrap();
    assert_eq!(st.notes, 2);
    let local = sync::device_name_of(&c).unwrap();
    let expected = std::env::var("INKVAULT_DEVICE")
        .or_else(|_| std::env::var("HOSTNAME"))
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| gethostname::gethostname().to_string_lossy().into_owned());
    let expected: String = expected.chars().filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_').take(32).collect();
    assert_eq!(local, if expected.is_empty() { "device".to_string() } else { expected });
    assert_ne!(local, "phone", "不能沿用包里对方设备的名字");
    assert_eq!(sync::get_target(&c).unwrap(), Some(cfg.clone()));
    drop(c);
    // 旧接口仍然可用（CLI 在用）
    let again = sync::clone_from_target(&cfg, &dir.path().join("d.dtj"), PW, None).unwrap();
    assert_eq!(again.1.notes, 2);
}

/// 删除和恢复也随状态同步：A 删 → B 看到回收站；B 恢复 → A 回来
#[test]
fn trash_and_restore_sync_as_state() {
    let dir = TempDir::new().unwrap();
    let (a, cfg, _vault_dir, _shared) = device_a(&dir, "phone");
    sync::run(&a).unwrap();
    let b_path = dir.path().join("b.dtj");
    sync::clone_from_target(&cfg, &b_path, PW, None).unwrap();
    let b = Vault::open(&b_path, PW).unwrap();
    sync::set_device_name(&b, "laptop").unwrap();
    let only_a = id_of(&a, "工作/只有A.md");
    notes::delete_note(&a, &only_a).unwrap();
    sync::run(&a).unwrap();
    let rb = sync::run(&b).unwrap();
    assert_eq!(rb.merge.applied, 1);
    let trashed: i64 = b.conn().query_row("SELECT trashed FROM notes WHERE id = ?1", [&only_a], |r| r.get(0)).unwrap();
    assert_eq!(trashed, 1);
    notes::restore_note(&b, &only_a).unwrap();
    sync::run(&b).unwrap();
    sync::run(&a).unwrap();
    let trashed: i64 = a.conn().query_row("SELECT trashed FROM notes WHERE id = ?1", [&only_a], |r| r.get(0)).unwrap();
    assert_eq!(trashed, 0);
}

/// B 落后了两个包、自己又改了同一行：追上来时本机先和旧包撞出冲突，但那个包比冲突更早、
/// 对方不可能见过它——所以拿冲突前本机的那一版和最新的包重新合并：不套娃、本机修改不丢
#[test]
fn catching_up_behind_several_bundles_redoes_conflict_with_latest() {
    let dir = TempDir::new().unwrap();
    let (a, cfg, _vault_dir, shared_a) = device_a(&dir, "phone");
    sync::run(&a).unwrap();
    let b_path = dir.path().join("b.dtj");
    sync::clone_from_target(&cfg, &b_path, PW, None).unwrap();
    let b = Vault::open(&b_path, PW).unwrap();
    sync::set_device_name(&b, "laptop").unwrap();
    let shared_b = id_of(&b, SHARED);

    // A 在线改两次、各推一个包；B 离线也改同一行
    notes::save_note(&a, &shared_a, "L1\nL2\nL3\nA-edit1").unwrap();
    sync::run(&a).unwrap();
    notes::save_note(&a, &shared_a, "L1\nL2\nL3\nA-edit2").unwrap();
    sync::run(&a).unwrap();
    notes::save_note(&b, &shared_b, "L1\nL2\nL3\nB-edit").unwrap();

    let rb = sync::run(&b).unwrap();
    assert_eq!(rb.pulled, 2);
    let body = body_of(&b, SHARED);
    assert_eq!(body, "L1\nL2\nL3\n<<<<<<< laptop\nB-edit\n=======\nA-edit2\n>>>>>>> phone", "{body}");
    // 然后在 B 上处理，A 跟上
    notes::save_note(&b, &shared_b, "L1\nL2\nL3\n已处理").unwrap();
    sync::run(&b).unwrap();
    sync::run(&a).unwrap();
    assert_eq!(body_of(&a, SHARED), "L1\nL2\nL3\n已处理");
    assert_eq!(body_of(&b, SHARED), "L1\nL2\nL3\n已处理");
    assert!(sync::pending_conflicts(&a).unwrap().is_empty());
    assert!(sync::pending_conflicts(&b).unwrap().is_empty());
}

// ---------------------------------------------------------------- WebDAV 回环服务器

struct DavState {
    dirs: HashSet<String>,
    files: HashMap<String, Vec<u8>>,
}

/// 最小 WebDAV：PROPFIND / GET / PUT / DELETE / MKCOL，Basic 认证。返回 (http://127.0.0.1:端口, 状态)
fn spawn_webdav(user: &str, pass: &str) -> (String, Arc<Mutex<DavState>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let state = Arc::new(Mutex::new(DavState {
        dirs: HashSet::from(["/dav".to_string()]),
        files: HashMap::new(),
    }));
    let expected = format!("Basic {}", dtj_core::crypto::encode_b64(format!("{user}:{pass}").as_bytes()));
    let st = state.clone();
    thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { break };
            let st = st.clone();
            let expected = expected.clone();
            thread::spawn(move || {
                let _ = handle(conn, st, &expected);
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), state)
}

fn handle(mut conn: TcpStream, st: Arc<Mutex<DavState>>, expected: &str) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = conn.read(&mut tmp)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.lines();
    let mut req = lines.next().unwrap_or("").split_whitespace();
    let method = req.next().unwrap_or("").to_string();
    let path = req.next().unwrap_or("/").split('?').next().unwrap_or("/").to_string();
    let mut len = 0usize;
    let mut auth = String::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            match k.trim().to_ascii_lowercase().as_str() {
                "content-length" => len = v.trim().parse().unwrap_or(0),
                "authorization" => auth = v.trim().to_string(),
                _ => {}
            }
        }
    }
    while buf.len() < head_end + len {
        let n = conn.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = buf[head_end..(head_end + len).min(buf.len())].to_vec();

    let (status, payload) = if auth != expected {
        ("401 Unauthorized".to_string(), Vec::new())
    } else {
        route(&mut st.lock().unwrap(), &method, &path, &body)
    };
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/xml; charset=utf-8\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    conn.write_all(resp.as_bytes())?;
    conn.write_all(&payload)?;
    conn.flush()
}

fn parent_of(p: &str) -> String {
    let t = p.trim_end_matches('/');
    match t.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => t[..i].to_string(),
    }
}

fn route(st: &mut DavState, method: &str, path: &str, body: &[u8]) -> (String, Vec<u8>) {
    let p = path.trim_end_matches('/').to_string();
    let p = if p.is_empty() { "/".to_string() } else { p };
    match method {
        "MKCOL" => {
            if st.dirs.contains(&p) {
                ("405 Method Not Allowed".into(), Vec::new())
            } else if st.dirs.contains(&parent_of(&p)) {
                st.dirs.insert(p.clone());
                ("201 Created".into(), Vec::new())
            } else {
                ("409 Conflict".into(), Vec::new())
            }
        }
        "PROPFIND" => {
            if st.dirs.contains(&p) {
                let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">\n");
                let entry = |href: &str, dir: bool| {
                    let kind = if dir { "<D:collection/>" } else { "" };
                    format!("<D:response><D:href>{href}</D:href><D:propstat><D:prop><D:resourcetype>{kind}</D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\n")
                };
                xml.push_str(&entry(&format!("{p}/"), true));
                let prefix = format!("{p}/");
                let mut children: Vec<(String, bool)> = st
                    .dirs
                    .iter()
                    .filter(|d| d.starts_with(&prefix) && !d[prefix.len()..].contains('/'))
                    .map(|d| (d.clone(), true))
                    .collect();
                children.extend(
                    st.files
                        .keys()
                        .filter(|f| f.starts_with(&prefix) && !f[prefix.len()..].contains('/'))
                        .map(|f| (f.clone(), false)),
                );
                children.sort();
                for (c, dir) in children {
                    let href = if dir { format!("{c}/") } else { c };
                    xml.push_str(&entry(&href, dir));
                }
                xml.push_str("</D:multistatus>\n");
                ("207 Multi-Status".into(), xml.into_bytes())
            } else if st.files.contains_key(&p) {
                ("207 Multi-Status".into(), format!("<D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>{p}</D:href></D:response></D:multistatus>").into_bytes())
            } else {
                ("404 Not Found".into(), Vec::new())
            }
        }
        "GET" => match st.files.get(&p) {
            Some(d) => ("200 OK".into(), d.clone()),
            None => ("404 Not Found".into(), Vec::new()),
        },
        "PUT" => {
            if st.dirs.contains(&parent_of(&p)) {
                st.files.insert(p.clone(), body.to_vec());
                ("201 Created".into(), Vec::new())
            } else {
                ("409 Conflict".into(), Vec::new())
            }
        }
        "DELETE" => {
            if st.files.remove(&p).is_some() || st.dirs.remove(&p) {
                ("204 No Content".into(), Vec::new())
            } else {
                ("404 Not Found".into(), Vec::new())
            }
        }
        _ => ("405 Method Not Allowed".into(), Vec::new()),
    }
}

/// WebDAV 目标：同一套逻辑跑通列目录 / 上传 / 下载 / 克隆；认证失败有明确的提示
#[test]
fn webdav_target_roundtrip() {
    let dir = TempDir::new().unwrap();
    let (base, state) = spawn_webdav("alice", "s3cret");
    let cfg = TargetConfig::Webdav { url: format!("{base}/dav"), user: "alice".into(), password: "s3cret".into() };
    assert_eq!(sync_target::test_connection(&cfg).unwrap(), 0);

    let (a, _) = Vault::create(&dir.path().join("a.dtj"), PW, false).unwrap();
    sync::set_device_name(&a, "phone").unwrap();
    sync::set_target(&a, &cfg).unwrap();
    let (shared_a, _) = notes::create_note(&a, SHARED, BASE_BODY).unwrap();
    let rep = sync::run(&a).unwrap();
    assert!(rep.pushed_name.is_some());
    assert_eq!(state.lock().unwrap().files.len(), 1);
    assert!(state.lock().unwrap().dirs.iter().any(|d| d.starts_with("/dav/inkvault-")));

    let b_path = dir.path().join("b.dtj");
    sync::clone_from_target(&cfg, &b_path, PW, None).unwrap();
    let b = Vault::open(&b_path, PW).unwrap();
    sync::set_device_name(&b, "laptop").unwrap();
    let shared_b = id_of(&b, SHARED);
    notes::save_note(&b, &shared_b, "L1\nL2\nL3\nB4").unwrap();
    sync::run(&b).unwrap();
    notes::save_note(&a, &shared_a, "A1\nL2\nL3\nL4").unwrap();
    sync::run(&a).unwrap();
    sync::run(&b).unwrap();
    assert_eq!(body_of(&a, SHARED), "A1\nL2\nL3\nB4");
    assert_eq!(body_of(&b, SHARED), "A1\nL2\nL3\nB4");
    let st = state.lock().unwrap();
    assert!(st.files.len() >= 3 && st.files.len() <= 4, "{}", st.files.len());
    drop(st);

    let bad = TargetConfig::Webdav { url: format!("{base}/dav"), user: "alice".into(), password: "wrong".into() };
    let err = sync_target::test_connection(&bad).unwrap_err().to_string();
    assert!(err.contains("认证失败"), "{err}");
    let missing = TargetConfig::Webdav { url: format!("{base}/nope/deep"), user: "alice".into(), password: "s3cret".into() };
    let err = sync_target::test_connection(&missing).unwrap_err().to_string();
    assert!(err.contains("上级目录不存在") || err.contains("409"), "{err}");

    // 新设备建库：通过 WebDAV 列出目标上的保管库；认证失败时给出能看懂的错误
    let vaults = sync::list_vaults_on_target(&cfg).unwrap();
    assert_eq!(vaults.len(), 1);
    assert_eq!(vaults[0].bundles, state.lock().unwrap().files.len());
    let err = sync::list_vaults_on_target(&bad).unwrap_err().to_string();
    assert!(err.contains("认证失败"), "{err}");

    // 存进库里的目标配置带密码（受主密码保护），描述里不显示
    assert_eq!(sync::get_target(&a).unwrap(), Some(cfg.clone()));
    assert!(!cfg.describe().contains("s3cret"));
}
