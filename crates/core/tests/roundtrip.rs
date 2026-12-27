use std::fs;
use std::path::PathBuf;

use dtj_core::error::VaultError;
use dtj_core::export::ExportOptions;
use dtj_core::import::{self, ImportOptions};
use dtj_core::search;
use dtj_core::vault;
use dtj_core::versioning;
use dtj_core::Vault;
use rusqlite::{params, Connection};
use tempfile::TempDir;

const RES_ID: &str = "11111111111111111111111111111111";
const NOTE2_ID: &str = "22222222222222222222222222222222";
// n1 修订链的第一个版本（后续 diff 由它生成）
const REV_V1: &str = "# 会议记录\n\n服务器 密码 关键词";

fn setup_joplin(dir: &TempDir) -> (PathBuf, PathBuf) {
    let db = dir.path().join("joplin.sqlite");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE version (version INTEGER);
        INSERT INTO version VALUES (53);
        CREATE TABLE folders (id TEXT PRIMARY KEY, title TEXT, parent_id TEXT DEFAULT '', created_time INTEGER DEFAULT 0, updated_time INTEGER DEFAULT 0, deleted_time INTEGER DEFAULT 0);
        CREATE TABLE notes (id TEXT PRIMARY KEY, parent_id TEXT DEFAULT '', title TEXT, body TEXT DEFAULT '', created_time INTEGER DEFAULT 0, updated_time INTEGER DEFAULT 0, is_conflict INTEGER DEFAULT 0, is_todo INTEGER DEFAULT 0, todo_due INTEGER DEFAULT 0, todo_completed INTEGER DEFAULT 0, source TEXT DEFAULT '', source_url TEXT DEFAULT '', deleted_time INTEGER DEFAULT 0);
        CREATE TABLE resources (id TEXT PRIMARY KEY, title TEXT DEFAULT '', mime TEXT DEFAULT '', filename TEXT DEFAULT '', file_extension TEXT DEFAULT '', size INTEGER DEFAULT 0, deleted_time INTEGER DEFAULT 0);
        CREATE TABLE note_resources (id TEXT PRIMARY KEY, note_id TEXT, resource_id TEXT, is_associated INTEGER DEFAULT 0, last_seen_time INTEGER DEFAULT 0);
        CREATE TABLE revisions (id TEXT PRIMARY KEY, parent_id TEXT DEFAULT '', item_type INTEGER DEFAULT 0, item_id TEXT, item_updated_time INTEGER DEFAULT 0, title_diff TEXT DEFAULT '', body_diff TEXT DEFAULT '', metadata_diff TEXT DEFAULT '', updated_time INTEGER DEFAULT 0, created_time INTEGER DEFAULT 0);
        "#,
    )
    .unwrap();

    conn.execute("INSERT INTO folders(id, title, parent_id) VALUES ('f1', '工作', '')", []).unwrap();
    conn.execute("INSERT INTO folders(id, title, parent_id) VALUES ('f2', '项目A', 'f1')", []).unwrap();

    let body1 = format!(
        "{}\n\n[附件](:/{})\n\n[另一篇](:/{})",
        REV_V1, RES_ID, NOTE2_ID
    );
    conn.execute("INSERT INTO notes(id, parent_id, title, body) VALUES ('n1', 'f2', '会议记录', ?1)", [&body1]).unwrap();
    conn.execute("INSERT INTO notes(id, parent_id, title, body) VALUES (?, 'f1', '随笔', '普通内容')", [NOTE2_ID]).unwrap();
    conn.execute("INSERT INTO notes(id, parent_id, title, body, is_conflict) VALUES ('n3', 'f2', '会议记录-冲突', '冲突内容', 1)", []).unwrap();
    conn.execute("INSERT INTO notes(id, parent_id, title, body, deleted_time) VALUES ('n4', 'f1', '已删除', 'x', 1798094438051)", []).unwrap();

    let res_dir = dir.path().join("resources");
    fs::create_dir_all(&res_dir).unwrap();
    let res_path = res_dir.join(format!("{}.png", RES_ID));
    fs::write(&res_path, b"\x89PNG fake image bytes").unwrap();
    conn.execute(
        "INSERT INTO resources(id, title, mime, filename, file_extension, size) VALUES (?, '截图', 'image/png', '截图.png', 'png', 20)",
        [RES_ID],
    )
    .unwrap();

    // n1 的修订链（diff-match-patch JSON 格式）：REV_V1 → +附件链接 → +笔记链接（链末 = 当前正文）
    let attach = format!("\n\n[附件](:/{})", RES_ID);
    let v2 = format!("{}{}", REV_V1, attach);
    let tail = format!("\n\n[另一篇](:/{})", NOTE2_ID);
    let p1 = serde_json::json!([{ "diffs": [[1, REV_V1]], "start1": 0, "start2": 0, "length1": 0, "length2": 0 }]).to_string();
    let p2 = serde_json::json!([{ "diffs": [[0, REV_V1], [1, attach]], "start1": 0, "start2": 0 }]).to_string();
    let p3 = serde_json::json!([{ "diffs": [[0, v2.clone()], [1, tail]], "start1": 0, "start2": 0 }]).to_string();
    conn.execute("INSERT INTO revisions(id, item_id, item_type, body_diff, item_updated_time) VALUES ('r1', 'n1', 1, ?1, 1000)", [&p1]).unwrap();
    conn.execute("INSERT INTO revisions(id, item_id, item_type, body_diff, item_updated_time) VALUES ('r2', 'n1', 1, ?1, 2000)", [&p2]).unwrap();
    conn.execute("INSERT INTO revisions(id, item_id, item_type, body_diff, item_updated_time) VALUES ('r3', 'n1', 1, ?1, 3000)", [&p3]).unwrap();
    // n5 用旧式 @@ 补丁：回放应标记为 partial，保留原始暂存
    conn.execute("INSERT INTO revisions(id, item_id, item_type, body_diff, item_updated_time) VALUES ('r4', ?, 1, '@@ -0,0 +1,1 @@\n+x', 4000)", [NOTE2_ID]).unwrap();
    // n5：正向断链（start1 失效）但反向（start2 + 内容）可救回——模拟 Joplin 真实数据怪癖
    conn.execute("INSERT INTO notes(id, parent_id, title, body) VALUES ('n5', 'f1', '救回笔记', 'aaaaBBBB')", []).unwrap();
    let q1 = serde_json::json!([{ "diffs": [[1, "aaaa"]], "start1": 0, "start2": 0 }]).to_string();
    let q2 = serde_json::json!([{ "diffs": [[0, "aaaa"], [1, "BBBB"]], "start1": 10, "start2": 0 }]).to_string();
    conn.execute("INSERT INTO revisions(id, item_id, item_type, body_diff, item_updated_time) VALUES ('r5', 'n5', 1, ?1, 5000)", [&q1]).unwrap();
    conn.execute("INSERT INTO revisions(id, item_id, item_type, body_diff, item_updated_time) VALUES ('r6', 'n5', 1, ?1, 6000)", [&q2]).unwrap();

    (db, res_dir)
}

#[test]
fn full_roundtrip() {
    let dir = TempDir::new().unwrap();
    let (db, res_dir) = setup_joplin(&dir);

    // dry-run 统计
    let st = import::dry_run(&db, Some(&res_dir)).unwrap();
    assert_eq!(st.folders, 2);
    assert_eq!(st.notes, 5);
    assert_eq!(st.notes_trashed, 1);
    assert_eq!(st.conflicts, 1);
    assert_eq!(st.resources, 1);
    assert_eq!(st.resources_on_disk, 1);
    assert_eq!(st.revisions, 6);
    assert_eq!(st.resource_links, 1);
    assert_eq!(st.note_links, 1);

    // 建库（含恢复密钥）+ 导入
    let vault_path = dir.path().join("vault.dtj");
    let (v, recovery) = Vault::create(&vault_path, "correct horse battery", true).unwrap();
    let phrase = recovery.expect("init 应生成恢复密钥");
    assert_eq!(phrase.split_whitespace().count(), 12);
    let opts = ImportOptions { resources_dir: Some(res_dir.clone()), import_trashed: false };
    let rep = import::import(&v, &db, &opts).unwrap();
    assert_eq!(rep.notes, 4);
    assert_eq!(rep.notes_trashed_skipped, 1);
    assert_eq!(rep.folders, 2);
    assert_eq!(rep.resources, 1);
    assert!(rep.resources_missing.is_empty());
    assert_eq!(rep.resource_links, 1);
    assert_eq!(rep.note_links, 1);
    assert_eq!(rep.revisions, 6);
    assert_eq!(rep.history_notes, 2); // n1 正向完整 + n5 反向救回
    assert_eq!(rep.history_partial, 1); // n2 旧式补丁
    assert_eq!(rep.history_versions, 4); // n1 三版 + n5 一版
    assert_eq!(rep.history_skipped, 0);
    drop(v);

    // 错误密码
    let err = Vault::open(&vault_path, "wrong password").unwrap_err();
    assert!(matches!(err, VaultError::AuthFailed));

    // 重新打开
    let v = Vault::open(&vault_path, "correct horse battery").unwrap();
    let n1_id: String = v
        .conn()
        .query_row("SELECT id FROM notes WHERE path = '工作/项目A/会议记录.md'", [], |r| r.get(0))
        .unwrap();
    let conflict_path: String = v
        .conn()
        .query_row("SELECT path FROM notes WHERE title = '会议记录-冲突'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(conflict_path, "工作/项目A/__冲突副本/会议记录-冲突.md");

    // 搜索
    let hits = search::search(&v, "服务器", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].1, "工作/项目A/会议记录.md");

    // 版本：n1 回放出 3 条历史（链末 = 当前正文，因此没有 import 快照）
    let list = versioning::list_versions(&v, &n1_id).unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(list[0].trigger_kind, "joplin_history");
    assert_eq!(list[0].name, "Joplin 历史");
    let original = versioning::version_body(&v, &n1_id, 1).unwrap();
    assert_eq!(original, REV_V1);
    let expected_final = format!("{}\n\n[附件](:/{})\n\n[另一篇](:/{})", REV_V1, RES_ID, NOTE2_ID);
    assert_eq!(versioning::version_body(&v, &n1_id, 3).unwrap(), expected_final);

    // n2 回放失败（旧式补丁），只有 1 个 import 快照
    let n2_id: String = v
        .conn()
        .query_row("SELECT id FROM notes WHERE path = '工作/随笔.md'", [], |r| r.get(0))
        .unwrap();
    let n2_list = versioning::list_versions(&v, &n2_id).unwrap();
    assert_eq!(n2_list.len(), 1);
    assert_eq!(n2_list[0].trigger_kind, "import");

    // n5 反向救回：历史版本 = "aaaa"，当前正文 "aaaaBBBB" 由 import 快照补位
    let n5_id: String = v
        .conn()
        .query_row("SELECT id FROM notes WHERE path = '工作/救回笔记.md'", [], |r| r.get(0))
        .unwrap();
    let n5_list = versioning::list_versions(&v, &n5_id).unwrap();
    assert_eq!(n5_list.len(), 2);
    assert_eq!(versioning::version_body(&v, &n5_id, 1).unwrap(), "aaaa");

    // 手动快照 + 直接改坏 + 恢复
    let seq2 = versioning::snapshot(&v, &n1_id, "manual", "检查点").unwrap();
    assert_eq!(seq2, 4);
    v.conn().execute("UPDATE notes SET body = '被改坏的内容' WHERE id = ?1", [&n1_id]).unwrap();
    let seq3 = versioning::restore(&v, &n1_id, 3).unwrap();
    assert_eq!(seq3, 5);
    let body_now: String =
        v.conn().query_row("SELECT body FROM notes WHERE id = ?1", [&n1_id], |r| r.get(0)).unwrap();
    assert_eq!(body_now, expected_final);
    let list = versioning::list_versions(&v, &n1_id).unwrap();
    assert_eq!(list.len(), 5);
    let hits = search::search(&v, "服务器", 10).unwrap();
    assert_eq!(hits.len(), 1);

    // 导出
    let out = dir.path().join("exported");
    let eopts = ExportOptions { force: false, write_attachments: true };
    let erep = dtj_core::export::export(&v, &out, &eopts).unwrap();
    assert_eq!(erep.notes, 4);
    assert_eq!(erep.attachments, 1);
    let exported = fs::read_to_string(out.join("工作/项目A/会议记录.md")).unwrap();
    assert!(exported.contains("](attachments/"));
    assert!(exported.contains("[[随笔]]"));
    assert!(out.join("attachments/截图.png").exists());
    drop(v);

    // 改密码
    vault::change_password(&vault_path, "correct horse battery", "new password 123").unwrap();
    assert!(matches!(
        Vault::open(&vault_path, "correct horse battery").unwrap_err(),
        VaultError::AuthFailed
    ));
    let v2 = Vault::open(&vault_path, "new password 123").unwrap();
    let cnt: i64 = v2.conn().query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0)).unwrap();
    assert_eq!(cnt, 4); // n1 + n2 + n3(冲突副本) + n5，n4 在回收站源库被跳过
}

#[test]
fn kdf_file_required() {
    let dir = TempDir::new().unwrap();
    let vp = dir.path().join("v.dtj");
    let (_, _) = Vault::create(&vp, "password123", false).unwrap();
    fs::remove_file(dtj_core::crypto::kdf_file_path(&vp)).unwrap();
    let err = Vault::open(&vp, "password123").unwrap_err();
    assert!(matches!(err, VaultError::Other(_)));
}

#[test]
fn refuse_duplicate_create() {
    let dir = TempDir::new().unwrap();
    let vp = dir.path().join("v.dtj");
    let (_, _) = Vault::create(&vp, "password123", true).unwrap();
    assert!(Vault::create(&vp, "password123", true).is_err());
}

#[test]
fn create_edit_checkpoint() {
    let dir = TempDir::new().unwrap();
    let vp = dir.path().join("v.dtj");
    let (v, _) = Vault::create(&vp, "password123", false).unwrap();

    // 新建：路径规范化 + 初始版本 + 可搜索
    let (id, seq1) = dtj_core::notes::create_note(&v, "工作/新笔记", "# 初稿").unwrap();
    let path: String =
        v.conn().query_row("SELECT path FROM notes WHERE id = ?1", [&id], |r| r.get(0)).unwrap();
    assert_eq!(path, "工作/新笔记.md");
    assert_eq!(seq1, 1);
    let hits = dtj_core::search::search(&v, "初稿", 5).unwrap();
    assert_eq!(hits.len(), 1);

    // 重复路径拒绝
    assert!(dtj_core::notes::create_note(&v, "工作/新笔记", "x").is_err());

    // 未变化保存 → 0，不产生新版本
    assert_eq!(dtj_core::notes::save_note(&v, &id, "# 初稿").unwrap(), 0);
    assert_eq!(dtj_core::notes::latest_version_body(&v, &id).unwrap().unwrap(), "# 初稿");

    // 变更保存 → 新版本，索引同步
    let seq2 = dtj_core::notes::save_note(&v, &id, "# 修改版 关键词XYZ").unwrap();
    assert_eq!(seq2, 2);
    let hits = dtj_core::search::search(&v, "关键词XYZ", 5).unwrap();
    assert_eq!(hits.len(), 1);
    let hits = dtj_core::search::search(&v, "初稿", 5).unwrap();
    assert_eq!(hits.len(), 0);

    // 保存后正文与最新版本一致 → 检查点无事可做
    assert_eq!(dtj_core::notes::checkpoint(&v, "lock").unwrap(), 0);

    // 绕过 save_note 直接改库（模拟异常退出前的未保存改动）→ 检查点补快照
    v.conn()
        .execute("UPDATE notes SET body = '外部修改 未快照' WHERE id = ?1", [&id])
        .unwrap();
    assert_eq!(dtj_core::notes::checkpoint(&v, "lock").unwrap(), 1);
    assert_eq!(dtj_core::notes::checkpoint(&v, "lock").unwrap(), 0);
    let list = dtj_core::versioning::list_versions(&v, &id).unwrap();
    assert_eq!(list.len(), 3); // create + save + lock 检查点
}

#[test]
fn autosave_and_diff() {
    let dir = TempDir::new().unwrap();
    let vp = dir.path().join("v.dtj");
    let (v, _) = Vault::create(&vp, "password123", false).unwrap();

    let (id, _) = dtj_core::notes::create_note(&v, "工作/草稿", "A\nB\n").unwrap();

    // 自动保存：更新正文与索引，但不产生版本
    assert!(dtj_core::notes::autosave_note(&v, &id, "A\nB\nC\n").unwrap());
    assert!(!dtj_core::notes::autosave_note(&v, &id, "A\nB\nC\n").unwrap()); // 无变化
    let versions = dtj_core::versioning::list_versions(&v, &id).unwrap();
    assert_eq!(versions.len(), 1); // 只有 create
    let hits = dtj_core::search::search(&v, "B", 5).unwrap();
    assert_eq!(hits.len(), 1); // 索引已跟着草稿更新

    // 显式保存 → 版本 2
    assert_eq!(dtj_core::notes::save_note(&v, &id, "A\nX\nC\n").unwrap(), 2);

    // 版本 1 vs 当前：-B +X
    let d = dtj_core::versioning::diff_version_to_current(&v, &id, 1).unwrap();
    assert!(d.contains("-B") && d.contains("+X"));
    // 两个版本之间：版本 1 vs 版本 2
    let d2 = dtj_core::versioning::diff_versions(&v, &id, 1, 2).unwrap();
    assert!(d2.contains("-B") && d2.contains("+X"));

    // 恢复到版本 1 → 正文回 "A\nB\n"，生成版本 3
    assert_eq!(dtj_core::versioning::restore(&v, &id, 1).unwrap(), 3);
    let body: String =
        v.conn().query_row("SELECT body FROM notes WHERE id = ?1", [&id], |r| r.get(0)).unwrap();
    assert_eq!(body, "A\nB\n");
}

#[test]
fn trash_flow() {
    let dir = TempDir::new().unwrap();
    let vp = dir.path().join("v.dtj");
    let (v, _) = Vault::create(&vp, "password123", false).unwrap();

    let (id, _) = dtj_core::notes::create_note(&v, "工作/删除我", "回收站测试内容XYZ").unwrap();

    // 删除：列表排除、搜索排除、检查点跳过
    dtj_core::notes::delete_note(&v, &id).unwrap();
    let live: i64 = v
        .conn()
        .query_row("SELECT COUNT(*) FROM notes WHERE trashed = 0", [], |r| r.get(0))
        .unwrap();
    assert_eq!(live, 0);
    let hits = dtj_core::search::search(&v, "XYZ", 5).unwrap();
    assert_eq!(hits.len(), 0);
    assert_eq!(dtj_core::notes::checkpoint(&v, "lock").unwrap(), 0);
    assert_eq!(dtj_core::notes::list_trashed(&v).unwrap().len(), 1);

    // 原路径释放：可新建同名笔记
    let (_, _) = dtj_core::notes::create_note(&v, "工作/删除我", "新笔记").unwrap();

    // 恢复 → 原路径被占 → 改名 "(已恢复)"
    let fp = dtj_core::notes::restore_note(&v, &id).unwrap();
    assert_eq!(fp, "工作/删除我 (已恢复).md");
    assert_eq!(dtj_core::notes::list_trashed(&v).unwrap().len(), 0);

    // 恢复后重新可搜索，历史版本保留
    let hits = dtj_core::search::search(&v, "XYZ", 5).unwrap();
    assert_eq!(hits.len(), 1);
    let versions = dtj_core::versioning::list_versions(&v, &id).unwrap();
    assert_eq!(versions.len(), 1);

    // 再次恢复不在回收站的笔记 → 明确报错
    assert!(dtj_core::notes::restore_note(&v, &id).is_err());
}

#[test]
fn password_retry_throttle() {
    let dir = TempDir::new().unwrap();
    let vp = dir.path().join("v.dtj");
    let (_, _) = Vault::create(&vp, "right-password-1", true).unwrap();

    // 前 4 次失败：只报密码错误，不锁定
    for _ in 0..4 {
        assert!(matches!(
            Vault::open(&vp, "wrong-password").unwrap_err(),
            VaultError::AuthFailed
        ));
    }

    // 第 5 次失败后：下次尝试（哪怕密码正确）也要等 5 秒
    let err = Vault::open(&vp, "wrong-password").unwrap_err();
    assert!(matches!(err, VaultError::AuthFailed));
    let err = Vault::open(&vp, "right-password-1").unwrap_err();
    match err {
        VaultError::AuthLocked { attempts, wait_secs } => {
            assert_eq!(attempts, 5);
            assert!(wait_secs > 0 && wait_secs <= 5);
        }
        other => panic!("期望 AuthLocked，得到: {other}"),
    }

    // 把失败时间拨回 60 秒前（模拟等待已过）→ 正确密码解锁成功，计数清零
    let mut info = dtj_core::crypto::load_kdf_file(&vp).unwrap();
    info.last_fail_time = dtj_core::crypto::now_ms() - 60_000;
    dtj_core::crypto::write_kdf_file(&vp, &info).unwrap();
    let v = Vault::open(&vp, "right-password-1").unwrap();
    let sidecar = dtj_core::crypto::load_kdf_file(&vp).unwrap();
    assert_eq!(sidecar.failed_attempts, 0);
    drop(v);

    // 解锁路径与恢复路径共用计数：格式合法但错误的助记词 → AuthFailed（次数 < 5，不锁定）
    let (wrong_phrase, _) = dtj_core::recovery::generate_mnemonic();
    assert!(matches!(
        Vault::open_with_recovery(&vp, &wrong_phrase).unwrap_err(),
        VaultError::AuthFailed
    ));
    let v = Vault::open(&vp, "right-password-1").unwrap();
    let cnt: i64 = v.conn().query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0)).unwrap();
    assert_eq!(cnt, 0);
}

#[test]
fn recovery_flow() {
    let dir = TempDir::new().unwrap();
    let vp = dir.path().join("v.dtj");
    let (v, recovery) = Vault::create(&vp, "original pass 1", true).unwrap();
    let phrase = recovery.unwrap();
    drop(v);

    // 恢复开库 / 密码开库都可用
    Vault::open_with_recovery(&vp, &phrase).unwrap();
    let v = Vault::open(&vp, "original pass 1").unwrap();
    drop(v);

    // 改密码（秒改）后：新密码可用，恢复密钥仍然有效
    vault::change_password(&vp, "original pass 1", "new pass 2").unwrap();
    let v = Vault::open(&vp, "new pass 2").unwrap();
    drop(v);
    let v = Vault::open_with_recovery(&vp, &phrase).unwrap();
    drop(v);

    // 恢复重置密码：旧密码失效，新密码可用，恢复密钥仍有效
    vault::reset_password_with_recovery(&vp, &phrase, "reset pass 3").unwrap();
    assert!(matches!(
        Vault::open(&vp, "new pass 2").unwrap_err(),
        VaultError::AuthFailed
    ));
    let v = Vault::open(&vp, "reset pass 3").unwrap();
    drop(v);
    Vault::open_with_recovery(&vp, &phrase).unwrap();

    // 轮换恢复密钥：旧的失效，新的可用
    let phrase2 = vault::rotate_recovery(&vp, "reset pass 3").unwrap();
    assert_ne!(phrase2, phrase);
    assert!(matches!(
        Vault::open_with_recovery(&vp, &phrase).unwrap_err(),
        VaultError::AuthFailed
    ));
    Vault::open_with_recovery(&vp, &phrase2).unwrap();
}

#[test]
fn recovery_disabled_and_bad_phrase() {
    let dir = TempDir::new().unwrap();

    // 未启用恢复密钥的保管库
    let vp = dir.path().join("a.dtj");
    let (_, recovery) = Vault::create(&vp, "password123", false).unwrap();
    assert!(recovery.is_none());
    let err = Vault::open_with_recovery(&vp, "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about").unwrap_err();
    assert!(matches!(err, VaultError::Other(_)));

    // 格式错误的助记词 → 解析报错（不是 AuthFailed）
    let vp2 = dir.path().join("b.dtj");
    let (_, _) = Vault::create(&vp2, "password123", true).unwrap();
    let err = Vault::open_with_recovery(&vp2, "not a real mnemonic phrase").unwrap_err();
    assert!(matches!(err, VaultError::Other(_)));

    // 合法但错误的助记词（另一把随机密钥）→ AuthFailed
    let (wrong_phrase, _) = dtj_core::recovery::generate_mnemonic();
    let err = Vault::open_with_recovery(&vp2, &wrong_phrase).unwrap_err();
    assert!(matches!(err, VaultError::AuthFailed));
}

#[test]
fn sync_flow() {
    let dir = TempDir::new().unwrap();
    let va = dir.path().join("a.dtj");
    let (v, _) = Vault::create(&va, "sync password 1", false).unwrap();

    // A 设备初始状态
    let (n1, _) = dtj_core::notes::create_note(&v, "工作/共享", "初始版本").unwrap();
    let (n2, _) = dtj_core::notes::create_note(&v, "工作/将删除", "待删除内容").unwrap();
    dtj_core::notes::create_note(&v, "工作/两台都有", "两边一样的初始").unwrap();

    // 导出同步包（模拟放进网盘传到 B）
    let bundle = dir.path().join("sync.dtjsync");
    let size = dtj_core::sync::export_bundle(&v, &bundle).unwrap();
    assert!(size > 0);
    drop(v);

    // B 设备：把包展开成工作保管库
    let work_b = dir.path().join("b-work.dtj");
    dtj_core::sync::unpack_bundle(&bundle, &work_b, "sync password 1").unwrap();

    // B 设备：编辑共享笔记、新增远端笔记、删除一条
    let vb = Vault::open(&work_b, "sync password 1").unwrap();
    let n1b: String = vb
        .conn()
        .query_row("SELECT id FROM notes WHERE path = '工作/共享.md'", [], |r| r.get(0))
        .unwrap();
    dtj_core::notes::save_note(&vb, &n1b, "远端编辑").unwrap();
    dtj_core::notes::create_note(&vb, "工作/远端新增", "只有 B 有").unwrap();
    let n2b: String = vb
        .conn()
        .query_row("SELECT id FROM notes WHERE path = '工作/将删除.md'", [], |r| r.get(0))
        .unwrap();
    dtj_core::notes::delete_note(&vb, &n2b).unwrap();

    // B 导出第二版同步包
    let bundle2 = dir.path().join("sync2.dtjsync");
    dtj_core::sync::export_bundle(&vb, &bundle2).unwrap();
    drop(vb);

    // A 设备：本地也编辑了共享笔记，但把 updated_time 拨回过去（保证远端较新）
    let v = Vault::open(&va, "sync password 1").unwrap();
    let local_body = "本地编辑";
    dtj_core::notes::save_note(&v, &n1, local_body).unwrap();
    let past = dtj_core::crypto::now_ms() - 600_000;
    v.conn().execute("UPDATE notes SET updated_time = ?2 WHERE id = ?1", params![&n1, past]).unwrap();

    // 合并（包内自带密钥参数，无需侧车文件）
    let (rep, stats) = dtj_core::sync::merge_bundle(&v, &bundle2, "sync password 1").unwrap();
    assert_eq!(stats.notes, 4);
    assert_eq!(rep.added, 1); // 远端新增
    assert_eq!(rep.applied, 2); // 共享笔记（远端较新）+ 删除状态（远端较新）
    assert_eq!(rep.conflict_preserved, 1); // 共享笔记双方正文不同，本地版本已保留
    assert_eq!(rep.notes_scanned, 4);

    // 远端正文成为当前正文
    let body: String =
        v.conn().query_row("SELECT body FROM notes WHERE id = ?1", [&n1], |r| r.get(0)).unwrap();
    assert_eq!(body, "远端编辑");

    // 删除状态同步过来
    let trashed: i64 =
        v.conn().query_row("SELECT trashed FROM notes WHERE id = ?1", [&n2], |r| r.get(0)).unwrap();
    assert_eq!(trashed, 1);

    // 本地正文没有丢：在 merge 版本里能找回
    let versions = dtj_core::versioning::list_versions(&v, &n1).unwrap();
    // create(1) + 本地 save(2) + merge 保留本地(3) + 远端版本顺延(4,5)
    assert_eq!(versions.len(), 5);
    let found = (1..=versions.len() as i64)
        .any(|s| dtj_core::versioning::version_body(&v, &n1, s).unwrap() == local_body);
    assert!(found, "本地编辑的正文必须在版本历史中");

    // 搜索反映合并后的状态
    let hits = dtj_core::search::search(&v, "远端新增", 5).unwrap();
    assert_eq!(hits.len(), 1);
    let hits = dtj_core::search::search(&v, "远端编辑", 5).unwrap();
    assert_eq!(hits.len(), 1);
}
