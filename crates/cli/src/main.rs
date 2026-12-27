use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use dtj_core::import::{self, ImportOptions};
use dtj_core::notes;
use dtj_core::search;
use dtj_core::vault;
use dtj_core::versioning;
use dtj_core::Vault;

#[derive(Parser)]
#[command(name = "dtj", version, about = "dtj —— 本地加密笔记保管库（SQLCipher 整库加密 · 版本管理 · Joplin 导入）")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 创建新的加密保管库
    Init {
        /// 保管库文件路径，例如 notes.dtj
        path: PathBuf,
        /// 不生成恢复密钥（不建议）
        #[arg(long)]
        no_recovery: bool,
    },
    /// 修改主密码
    Passwd {
        /// 保管库文件
        path: PathBuf,
    },
    /// 用恢复密钥重置主密码（忘记主密码时使用）
    Recover {
        /// 保管库文件
        path: PathBuf,
    },
    /// 重新生成恢复密钥（旧的随即失效）
    RecoveryRotate {
        /// 保管库文件
        path: PathBuf,
    },
    /// 保管库统计信息
    Stats {
        /// 保管库文件
        path: PathBuf,
    },
    /// 列出笔记
    Notes {
        /// 保管库文件
        path: PathBuf,
        /// 按路径前缀过滤
        #[arg(long)]
        folder: Option<String>,
    },
    /// 显示笔记内容
    Show {
        /// 保管库文件
        path: PathBuf,
        /// 笔记 id 或路径
        target: String,
    },
    /// 从 Joplin 导入（database.sqlite + resources/）
    ImportJoplin {
        /// 保管库文件（--dry-run 时可省略）
        #[arg(long)]
        vault: Option<PathBuf>,
        /// Joplin 的 database.sqlite 路径
        #[arg(long)]
        db: PathBuf,
        /// Joplin 的 resources 目录
        #[arg(long)]
        resources: Option<PathBuf>,
        /// 只统计不写入
        #[arg(long)]
        dry_run: bool,
    },
    /// 检查 Joplin 修订 diff 能否回放（只读源库，输出统计）
    CheckRevisions {
        /// Joplin 的 database.sqlite 路径
        #[arg(long)]
        db: PathBuf,
    },
    /// 显示笔记某个历史版本的内容
    ShowVersion {
        /// 保管库文件
        path: PathBuf,
        /// 笔记 id 或路径
        note: String,
        /// 版本序号
        #[arg(long)]
        seq: i64,
    },
    /// 新建笔记（用 $EDITOR 编辑初始内容；内容未改动则取消）
    New {
        /// 保管库文件
        path: PathBuf,
        /// 笔记路径，例如 "工作/项目A/新笔记"
        note_path: String,
    },
    /// 编辑笔记正文（用 $EDITOR；保存时自动生成版本）
    Edit {
        /// 保管库文件
        path: PathBuf,
        /// 笔记 id 或路径
        note: String,
    },
    /// 检查点：为正文有变化但尚未生成版本的笔记补快照
    Checkpoint {
        /// 保管库文件
        path: PathBuf,
    },
    /// 对比历史版本与当前正文（--to-seq 给出则对比两个版本），输出统一 diff
    Diff {
        /// 保管库文件
        path: PathBuf,
        /// 笔记 id 或路径
        note: String,
        /// 基准版本序号
        #[arg(long)]
        seq: i64,
        /// 目标版本序号（省略时与当前正文对比）
        #[arg(long)]
        to_seq: Option<i64>,
    },
    /// 软删除笔记（移入回收站，可恢复，历史保留）
    Delete {
        /// 保管库文件
        path: PathBuf,
        /// 笔记 id 或路径
        note: String,
    },
    /// 从回收站恢复笔记
    UnDelete {
        /// 保管库文件
        path: PathBuf,
        /// 笔记 id 或路径
        note: String,
    },
    /// 列出回收站
    Trash {
        /// 保管库文件
        path: PathBuf,
    },
    /// 导出同步包（整库单文件加密快照，密码同保管库；可放网盘/Syncthing 在设备间传递）
    SyncExport {
        /// 保管库文件
        path: PathBuf,
        /// 输出文件，例如 /sync 目录/notes-20261227.dtjsync
        out: PathBuf,
    },
    /// 合并同步包（同一保管库的另一份副本；远端较新者胜，输家内容自动存为版本）
    SyncMerge {
        /// 保管库文件
        path: PathBuf,
        /// 同步包文件
        bundle: PathBuf,
    },
    /// 把同步包展开成工作保管库（另一台设备上的本地副本，可直接编辑）
    SyncUnpack {
        /// 同步包文件
        bundle: PathBuf,
        /// 工作保管库路径
        work: PathBuf,
    },
    /// 全文搜索
    Search {
        /// 保管库文件
        path: PathBuf,
        /// 搜索词
        query: String,
        /// 最多返回条数
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// 导出为普通文件夹（Markdown + attachments）
    Export {
        /// 保管库文件
        path: PathBuf,
        /// 输出目录
        out: PathBuf,
        /// 目标目录已存在时覆盖
        #[arg(long)]
        force: bool,
    },
    /// 列出笔记的版本历史
    Versions {
        /// 保管库文件
        path: PathBuf,
        /// 笔记 id 或路径
        note: String,
    },
    /// 为笔记创建命名快照
    Snapshot {
        /// 保管库文件
        path: PathBuf,
        /// 笔记 id 或路径
        note: String,
        /// 快照名称
        #[arg(long)]
        name: String,
    },
    /// 恢复到指定版本（恢复动作本身会生成新版本，不覆盖历史）
    Restore {
        /// 保管库文件
        path: PathBuf,
        /// 笔记 id 或路径
        note: String,
        /// 版本序号
        #[arg(long)]
        seq: i64,
    },
}

fn prompt_existing() -> Result<String> {
    Ok(rpassword::prompt_password("主密码: ")?)
}

fn prompt_new() -> Result<String> {
    let a = rpassword::prompt_password("设置主密码（至少 8 个字符）: ")?;
    if a.chars().count() < 8 {
        bail!("密码太短（至少 8 个字符）");
    }
    let b = rpassword::prompt_password("再输入一次: ")?;
    if a != b {
        bail!("两次输入的密码不一致");
    }
    Ok(a)
}

fn fmt_time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| ms.to_string())
}

fn human_size(n: i64) -> String {
    if n >= 1_048_576 {
        format!("{:.1} MB", n as f64 / 1_048_576.0)
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{} B", n)
    }
}

fn resolve_note(v: &Vault, target: &str) -> Result<(String, String, String)> {
    let conn = v.conn();
    for sql in [
        "SELECT id, path, title FROM notes WHERE id = ?1",
        "SELECT id, path, title FROM notes WHERE path = ?1",
    ] {
        if let Ok(row) = conn.query_row(sql, [target], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))) {
            return Ok(row);
        }
    }
    bail!("找不到笔记: {}", target);
}

fn open_vault(path: &PathBuf) -> Result<Vault> {
    let pw = prompt_existing()?;
    Vault::open(path, &pw).map_err(Into::into)
}

fn print_mnemonic(phrase: &str, path: &PathBuf) -> Result<()> {
    println!();
    println!("恢复密钥（丢失主密码时用于重置；只会显示这一次）:");
    let words: Vec<&str> = phrase.split(' ').collect();
    for chunk in words.chunks(4) {
        println!("  {}", chunk.join("  "));
    }
    println!();
    println!("请立即抄写到纸上并妥善保存（不要存在这台电脑上）。");
    let mut ans = String::new();
    print!("已抄写并确认？(y/N): ");
    use std::io::Write as _;
    std::io::stdout().flush()?;
    std::io::stdin().read_line(&mut ans)?;
    if !ans.trim().eq_ignore_ascii_case("y") {
        println!("提醒：未确认备份。以后可用 `dtj recovery-rotate {}` 重新生成。", path.display());
    }
    Ok(())
}

fn edit_in_editor(initial: &str) -> Result<Option<String>> {
    let file = std::env::temp_dir().join(format!(
        "dtj-edit-{}-{}.md",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&file, initial)?;
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".to_string());
    let status = std::process::Command::new(&editor)
        .arg(&file)
        .status()
        .map_err(|e| anyhow::anyhow!("无法启动编辑器 {}: {}（用 VISUAL/EDITOR 环境变量指定）", editor, e))?;
    if !status.success() {
        let _ = std::fs::remove_file(&file);
        bail!("编辑器异常退出，未保存");
    }
    let new_body = std::fs::read_to_string(&file)?;
    let _ = std::fs::remove_file(&file);
    Ok(if new_body == initial { None } else { Some(new_body) })
}

fn editor_name() -> String {
    std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".to_string())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("错误: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Init { path, no_recovery } => {
            let pw = prompt_new()?;
            let (v, recovery) = Vault::create(&path, &pw, !no_recovery)?;
            drop(v);
            println!("保管库已创建: {}", path.display());
            println!("密钥参数文件: {}", dtj_core::crypto::kdf_file_path(&path).display());
            if let Some(phrase) = recovery {
                print_mnemonic(&phrase, &path)?;
            }
            println!("重要: 请另外备份密钥参数文件。它丢失或主密码遗忘（且无恢复密钥），数据都无法恢复。");
        }
        Cmd::Recover { path } => {
            let phrase = rpassword::prompt_password("恢复密钥（12 个英文单词）: ")?;
            let new = prompt_new()?;
            vault::reset_password_with_recovery(&path, &phrase, &new)?;
            println!("主密码已重置，恢复密钥仍然有效。");
        }
        Cmd::RecoveryRotate { path } => {
            let old = prompt_existing()?;
            let phrase = vault::rotate_recovery(&path, &old)?;
            print_mnemonic(&phrase, &path)?;
        }
        Cmd::Passwd { path } => {
            let old = prompt_existing()?;
            let new = prompt_new()?;
            vault::change_password(&path, &old, &new)?;
            println!("主密码已修改（立即生效，无需重加密）。");
        }
        Cmd::Stats { path } => {
            let v = open_vault(&path)?;
            let c = v.conn();
            let one = |sql: &str| -> Result<i64> { Ok(c.query_row(sql, [], |r| r.get(0))?) };
            let notes = one("SELECT COUNT(*) FROM notes WHERE trashed = 0")?;
            let trashed: i64 = one("SELECT COUNT(*) FROM notes WHERE trashed = 1")?;
            let versions = one("SELECT COUNT(*) FROM note_versions")?;
            let blobs: i64 = one("SELECT COUNT(*) FROM blobs")?;
            let blob_bytes: i64 = one("SELECT COALESCE(SUM(size), 0) FROM blobs")?;
            let links = one("SELECT COUNT(*) FROM links")?;
            let revs = one("SELECT COUNT(*) FROM joplin_revisions_raw")?;
            let fts = one("SELECT COUNT(*) FROM notes_fts")?;
            let body_bytes: i64 = one("SELECT COALESCE(SUM(LENGTH(body)), 0) FROM notes WHERE trashed = 0")?;
            println!("笔记:        {}", notes);
            println!("回收站:      {}", trashed);
            println!("版本快照:    {}", versions);
            println!("附件 blob:   {} ({})", blobs, human_size(blob_bytes));
            println!("内部链接:    {}", links);
            println!("Joplin 修订: {}（已暂存待回放）", revs);
            println!("全文索引:    {} 条", fts);
            println!("正文总量:    {}", human_size(body_bytes));
            println!("库文件大小:  {}", human_size(std::fs::metadata(&path)?.len() as i64));
            println!("密钥:        Argon2id m={} t={} p={}", v.kdf.m_cost, v.kdf.t_cost, v.kdf.p_cost);
        }
        Cmd::Notes { path, folder } => {
            let v = open_vault(&path)?;
            let conn = v.conn();
            let like = folder.as_ref().map(|f| format!("{}%", f));
            let mut stmt =
                conn.prepare("SELECT path, title, is_todo, updated_time FROM notes WHERE (?1 IS NULL OR path LIKE ?1) ORDER BY path")?;
            let rows = stmt.query_map([like], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
            })?;
            for row in rows {
                let (p, t, todo, up) = row?;
                let mark = if todo == 1 { "  [待办]" } else { "" };
                println!("{}{}  {}  {}", p, mark, t, fmt_time(up));
            }
        }
        Cmd::Show { path, target } => {
            let v = open_vault(&path)?;
            let (id, p, t) = resolve_note(&v, &target)?;
            let body: String = v.conn().query_row("SELECT body FROM notes WHERE id = ?1", [&id], |r| r.get(0))?;
            println!("路径: {}", p);
            println!("标题: {}", t);
            println!("------");
            println!("{}", body);
        }
        Cmd::ImportJoplin { vault: vault_path, db, resources, dry_run } => {
            if dry_run {
                let st = import::dry_run(&db, resources.as_deref())?;
                println!("源库 schema 版本: {}", st.schema_version);
                println!("笔记本: {}（回收站 {}）", st.folders, st.folders_trashed);
                println!("笔记: {}（回收站 {}，冲突 {}，待办 {}）", st.notes, st.notes_trashed, st.conflicts, st.todos);
                println!("附件: {}（磁盘上可找到 {}）", st.resources, st.resources_on_disk);
                println!("正文链接: 笔记链接 {}，附件引用 {}", st.note_links, st.resource_links);
                println!("历史修订: {}（diff 载荷 {}）", st.revisions, human_size(st.revisions_payload_bytes));
                println!("正文总量: {}", human_size(st.body_bytes));
                return Ok(());
            }
            let vp = vault_path.context("导入需要 --vault 指定保管库文件")?;
            let v = open_vault(&vp)?;
            let opts = ImportOptions { resources_dir: resources.clone(), import_trashed: false };
            let rep = import::import(&v, &db, &opts)?;
            println!("导入完成:");
            println!("  笔记本: {}", rep.folders);
            println!("  笔记: {}（回收站跳过 {}，冲突 {}，待办 {}）", rep.notes, rep.notes_trashed_skipped, rep.conflicts, rep.todos);
            println!("  附件: {}（缺失 {}）", rep.resources, rep.resources_missing.len());
            for m in &rep.resources_missing {
                println!("    缺失: {}", m);
            }
            println!("  链接: 笔记链接 {}，附件引用 {}", rep.note_links, rep.resource_links);
            println!("  修订暂存: {}（diff 原样保存）", rep.revisions);
            println!(
                "  历史回放: {} 条版本（{} 条笔记完整，{} 条部分回放，{} 条未导入项跳过）",
                rep.history_versions, rep.history_notes, rep.history_partial, rep.history_skipped
            );
            println!("  版本快照: 回放后仍需要的笔记各 1 个（trigger=import）");
        }
        Cmd::CheckRevisions { db } => {
            let st = import::check_revisions(&db)?;
            println!("修订条目: {}（涉及 {} 个条目）", st.revisions, st.items);
            println!(
                "完整回放: {} 条笔记，重建版本 {} 条，链末与当前正文一致 {} 条",
                st.notes_replayed, st.versions_built, st.last_matches_current
            );
            println!("反向回放救回: {} 条（正向断链、靠当前正文反向重建）", st.backward_rescued);
            println!("部分回放: {} 条（旧式 @@ 补丁或正反向都无法对齐）", st.partial_notes);
            println!("重建正文总量: {}", human_size(st.total_reconstructed_bytes));
        }
        Cmd::ShowVersion { path, note, seq } => {
            let v = open_vault(&path)?;
            let (id, p, _) = resolve_note(&v, &note)?;
            let body = versioning::version_body(&v, &id, seq)?;
            println!("{} 版本 #{}", p, seq);
            println!("------");
            println!("{}", body);
        }
        Cmd::New { path, note_path } => {
            let v = open_vault(&path)?;
            let normalized = notes::normalize_path(&note_path);
            let title = normalized.rsplit('/').next().unwrap_or("无标题").trim_end_matches(".md");
            let template = format!("# {}\n\n", title);
            println!("在 {} 中打开编辑器；清空或原样退出表示取消。", editor_name());
            match edit_in_editor(&template)? {
                Some(body) => {
                    let (id, seq) = notes::create_note(&v, &note_path, &body)?;
                    println!("已创建 {}（{}），初始版本 #{}", normalized, id, seq);
                }
                None => println!("已取消（内容未变化）。"),
            }
        }
        Cmd::Edit { path, note } => {
            let v = open_vault(&path)?;
            let (id, p, _) = resolve_note(&v, &note)?;
            let body: String =
                v.conn().query_row("SELECT body FROM notes WHERE id = ?1", [&id], |r| r.get(0))?;
            println!("在 {} 中打开编辑器；原样退出表示未修改。", editor_name());
            match edit_in_editor(&body)? {
                Some(new_body) => {
                    let seq = notes::save_note(&v, &id, &new_body)?;
                    println!("已保存 {}，新版本 #{}", p, seq);
                }
                None => println!("内容未变化，未保存。"),
            }
        }
        Cmd::Checkpoint { path } => {
            let v = open_vault(&path)?;
            let n = notes::checkpoint(&v, "lock")?;
            println!("检查点完成：{} 条笔记生成快照。", n);
        }
        Cmd::Diff { path, note, seq, to_seq } => {
            let v = open_vault(&path)?;
            let (id, p, _) = resolve_note(&v, &note)?;
            let text = match to_seq {
                Some(to) => dtj_core::versioning::diff_versions(&v, &id, seq, to)?,
                None => dtj_core::versioning::diff_version_to_current(&v, &id, seq)?,
            };
            println!("{}：版本 #{} {}", p, seq, match to_seq {
                Some(to) => format!("→ #{}", to),
                None => "→ 当前".to_string(),
            });
            print!("{}", text);
        }
        Cmd::Delete { path, note } => {
            let v = open_vault(&path)?;
            let (id, p, _) = resolve_note(&v, &note)?;
            notes::delete_note(&v, &id)?;
            println!("已移入回收站: {}（用 trash / undelete 查看、恢复）", p);
        }
        Cmd::UnDelete { path, note } => {
            let v = open_vault(&path)?;
            let (id, _, _) = resolve_note(&v, &note)?;
            let fp = notes::restore_note(&v, &id)?;
            println!("已恢复: {}", fp);
        }
        Cmd::Trash { path } => {
            let v = open_vault(&path)?;
            let rows = notes::list_trashed(&v)?;
            if rows.is_empty() {
                println!("（回收站为空）");
            }
            for (id, p, t, up) in rows {
                println!("{}  {}  {}", p, t, fmt_time(up));
                println!("  id: {}", id);
            }
        }
        Cmd::SyncExport { path, out } => {
            let v = open_vault(&path)?;
            let size = dtj_core::sync::export_bundle(&v, &out)?;
            println!(
                "同步包已导出: {}（{}，{} 条笔记）",
                out.display(),
                human_size(size),
                {
                    let c = v.conn();
                    c.query_row("SELECT COUNT(*) FROM notes", [], |r| r.get::<_, i64>(0))?
                }
            );
            println!("提示: 把包放进网盘/Syncthing 传到另一台设备后，用 sync-merge 合并。");
        }
        Cmd::SyncMerge { path, bundle } => {
            let v = open_vault(&path)?;
            println!("输入同步包的密码（通常与保管库相同）:");
            let pw = prompt_existing()?;
            let (rep, stats) = dtj_core::sync::merge_bundle(&v, &bundle, &pw)?;
            println!(
                "包内: {} 条笔记 / {} 个版本 / {} 个附件",
                stats.notes, stats.versions, stats.blobs
            );
            println!(
                "合并完成: 新增 {}，应用远端 {}，冲突双保留 {}，无变化 {}（附件新增 {}）",
                rep.added, rep.applied, rep.conflict_preserved, rep.unchanged, rep.blobs_added
            );
            if rep.conflict_preserved > 0 {
                println!("提示: 冲突双方的正文都已保留，输家内容在历史面板里以 merge 版本存在。");
            }
        }
        Cmd::SyncUnpack { bundle, work } => {
            println!("输入同步包的密码（通常与保管库相同）:");
            let pw = prompt_existing()?;
            let st = dtj_core::sync::unpack_bundle(&bundle, &work, &pw)?;
            println!(
                "工作保管库已创建: {}（包内 {} 条笔记 / {} 个版本）",
                work.display(),
                st.notes,
                st.versions
            );
        }
        Cmd::Search { path, query, limit } => {
            let v = open_vault(&path)?;
            let hits = search::search(&v, &query, limit)?;
            if hits.is_empty() {
                println!("（无结果）");
            }
            for (id, p, t) in hits {
                println!("{}  —  {}  ({})", p, t, id);
            }
        }
        Cmd::Export { path, out, force } => {
            let v = open_vault(&path)?;
            let opts = dtj_core::export::ExportOptions { force, write_attachments: true };
            let rep = dtj_core::export::export(&v, &out, &opts)?;
            println!("导出完成: {} 条笔记, {} 个附件 → {}", rep.notes, rep.attachments, out.display());
            println!("提示: 导出内容为明文，请妥善处理或及时删除。");
        }
        Cmd::Versions { path, note } => {
            let v = open_vault(&path)?;
            let (id, p, _) = resolve_note(&v, &note)?;
            let list = versioning::list_versions(&v, &id)?;
            println!("{}（{}）", p, id);
            for vi in list {
                println!(
                    "  #{:<3} {:<8} {:<14} {:<10} {}",
                    vi.seq, vi.trigger_kind, vi.name, human_size(vi.size), fmt_time(vi.created_time)
                );
            }
        }
        Cmd::Snapshot { path, note, name } => {
            let v = open_vault(&path)?;
            let (id, p, _) = resolve_note(&v, &note)?;
            let seq = versioning::snapshot(&v, &id, "manual", &name)?;
            println!("已创建快照 {} #{}：{}", p, seq, name);
        }
        Cmd::Restore { path, note, seq } => {
            let v = open_vault(&path)?;
            let (id, p, _) = resolve_note(&v, &note)?;
            let new_seq = versioning::restore(&v, &id, seq)?;
            println!("已把 {} 恢复到 #{}，生成新版本 #{}", p, seq, new_seq);
        }
    }
    Ok(())
}
