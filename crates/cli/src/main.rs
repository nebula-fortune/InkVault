use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use dtj_core::import::{self, ImportOptions};
use dtj_core::notes;
use dtj_core::search;
use dtj_core::vault;
use dtj_core::versioning;
use dtj_core::Vault;

#[derive(Parser)]
#[command(name = "inkvault", version, about = "墨匣 InkVault —— 本地加密笔记保管库（SQLCipher 整库加密 · 版本管理 · Joplin 导入）")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 创建新的加密保管库
    Init {
        /// 保管库文件路径，例如 notes.dtj
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 不生成恢复密钥（不建议）
        #[arg(long)]
        no_recovery: bool,
    },
    /// 修改主密码
    Passwd {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
    },
    /// 用恢复密钥重置主密码（忘记主密码时使用）
    Recover {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
    },
    /// 重新生成恢复密钥（旧的随即失效）
    RecoveryRotate {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
    },
    /// 保管库统计信息
    Stats {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
    },
    /// 列出笔记
    Notes {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 按路径前缀过滤
        #[arg(long)]
        folder: Option<String>,
    },
    /// 显示笔记内容
    Show {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 笔记 id 或路径
        target: Option<String>,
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
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 笔记 id 或路径
        note: Option<String>,
        /// 版本序号
        #[arg(long)]
        seq: i64,
    },
    /// 新建笔记（用 $EDITOR 编辑初始内容；内容未改动则取消）
    New {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 笔记路径，例如 "工作/项目A/新笔记"
        note_path: Option<String>,
    },
    /// 编辑笔记正文（用 $EDITOR；保存时自动生成版本）
    Edit {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 笔记 id 或路径
        note: Option<String>,
    },
    /// 检查点：为正文有变化但尚未生成版本的笔记补快照
    Checkpoint {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
    },
    /// 对比历史版本与当前正文（--to-seq 给出则对比两个版本），输出统一 diff
    Diff {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 笔记 id 或路径
        note: Option<String>,
        /// 基准版本序号
        #[arg(long)]
        seq: i64,
        /// 目标版本序号（省略时与当前正文对比）
        #[arg(long)]
        to_seq: Option<i64>,
    },
    /// 软删除笔记（移入回收站，可恢复，历史保留）
    Delete {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 笔记 id 或路径
        note: Option<String>,
    },
    /// 从回收站恢复笔记
    UnDelete {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 笔记 id 或路径
        note: Option<String>,
    },
    /// 列出回收站
    Trash {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
    },
    /// 同步：拉取目标里的新同步包并合并，再推送本机的状态（需先 sync-setup）
    Sync {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
    },
    /// 只拉取（合并其他设备推上去的同步包）
    SyncPull {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
    },
    /// 只推送（把本机状态作为一个新同步包上传）
    SyncPush {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
    },
    /// 配置同步目标（文件夹或 WebDAV；配置存在加密库里，WebDAV 密码受主密码保护）
    SyncSetup {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        #[command(flatten)]
        target: TargetArgs,
        /// 本设备名（出现在同步包文件名和冲突标记里；默认取主机名）
        #[arg(long)]
        device: Option<String>,
        /// 自动同步间隔（分钟，GUI 用；至少 1）
        #[arg(long)]
        interval_minutes: Option<i64>,
    },
    /// 查看当前同步目标（密码不显示）
    SyncTarget {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
    },
    /// 清除同步目标配置（不影响已有数据）
    SyncUnset {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
    },
    /// 测试同步目标能否连接（不带参数 = 测试保管库里配置的目标）
    SyncTest {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        #[command(flatten)]
        target: TargetArgs,
    },
    /// 新设备：从同步目标上最新的同步包建一个本地保管库
    SyncClone {
        /// 新保管库文件路径，例如 ~/notes.dtj
        new_path: PathBuf,
        #[command(flatten)]
        target: TargetArgs,
        /// 目标上有多个保管库时指定是哪一个
        #[arg(long)]
        vault_id: Option<String>,
        /// 本设备名
        #[arg(long)]
        device: Option<String>,
        /// 自动同步间隔（分钟，GUI 用）
        #[arg(long)]
        interval_minutes: Option<i64>,
    },
    /// 导出同步包（整库单文件加密快照，密码同保管库；手动传递时用，日常同步请用 sync）
    SyncExport {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 输出文件，例如 /tmp/notes-20261227.dtjsync
        out: Option<PathBuf>,
    },
    /// 合并一个同步包文件（同一保管库在另一台设备上的快照；正文走 git 式三路合并）
    SyncMerge {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 同步包文件
        bundle: Option<PathBuf>,
    },
    /// 把同步包展开成工作保管库（另一台设备上的本地副本，可直接编辑）
    SyncUnpack {
        /// 同步包文件
        bundle: PathBuf,
        /// 工作保管库路径（留空 = ~/notes.dtj）
        work: Option<PathBuf>,
    },
    /// 检查更新（读取更新端点清单，比较版本号）
    CheckUpdate {},
    /// 全文搜索
    Search {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 搜索词
        query: String,
        /// 最多返回条数
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// 导出为普通文件夹（Markdown + attachments）
    Export {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 输出目录
        out: PathBuf,
        /// 目标目录已存在时覆盖
        #[arg(long)]
        force: bool,
    },
    /// 列出笔记的版本历史
    Versions {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 笔记 id 或路径
        note: Option<String>,
    },
    /// 为笔记创建命名快照
    Snapshot {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 笔记 id 或路径
        note: Option<String>,
        /// 快照名称
        #[arg(long)]
        name: String,
    },
    /// 恢复到指定版本（恢复动作本身会生成新版本，不覆盖历史）
    Restore {
        /// 保管库文件（留空 = 上次使用的；init 留空 = ~/notes.dtj）
        path: Option<PathBuf>,
        /// 笔记 id 或路径
        note: Option<String>,
        /// 版本序号
        #[arg(long)]
        seq: i64,
    },
}

/// 同步目标参数（sync-setup / sync-test / sync-clone 共用）：--kind filesystem --dir DIR 或 --kind webdav --url U --user U
#[derive(clap::Args, Default, Clone)]
struct TargetArgs {
    /// 目标类型：filesystem（文件夹）或 webdav
    #[arg(long, value_enum)]
    kind: Option<TargetKind>,
    /// 文件夹路径（kind = filesystem）
    #[arg(long)]
    dir: Option<PathBuf>,
    /// WebDAV 目录地址（kind = webdav），例如 https://example.com/dav/notes
    #[arg(long)]
    url: Option<String>,
    /// WebDAV 用户名
    #[arg(long)]
    user: Option<String>,
    /// WebDAV 密码（省略则提示输入；也可用环境变量 INKVAULT_WEBDAV_PASSWORD）
    #[arg(long)]
    password: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum TargetKind {
    Filesystem,
    Webdav,
}

impl TargetArgs {
    fn is_empty(&self) -> bool {
        self.kind.is_none() && self.dir.is_none() && self.url.is_none() && self.user.is_none() && self.password.is_none()
    }

    /// 目标类型：--kind 指定，或按给的参数推断
    fn kind(&self) -> Option<TargetKind> {
        self.kind.or(if self.url.is_some() {
            Some(TargetKind::Webdav)
        } else if self.dir.is_some() {
            Some(TargetKind::Filesystem)
        } else {
            None
        })
    }

    fn build(&self) -> Result<dtj_core::sync_target::TargetConfig> {
        match self.kind() {
            None => bail!("请指定同步目标：--kind filesystem --dir 文件夹，或 --kind webdav --url 地址 --user 用户名"),
            Some(TargetKind::Filesystem) => {
                let dir = self.dir.clone().filter(|d| !d.as_os_str().is_empty()).or(self.url.as_ref().map(PathBuf::from));
                let Some(dir) = dir else { bail!("文件夹目标需要 --dir 文件夹路径") };
                Ok(dtj_core::sync_target::TargetConfig::Filesystem { path: dir })
            }
            Some(TargetKind::Webdav) => {
                let url = self.url.clone().or_else(|| self.dir.as_ref().map(|d| d.display().to_string()));
                let Some(url) = url else { bail!("WebDAV 目标需要 --url 地址") };
                let user = self.user.clone().unwrap_or_default();
                let password = match self.password.clone() {
                    Some(p) => p,
                    None if user.is_empty() => String::new(),
                    None => match std::env::var("INKVAULT_WEBDAV_PASSWORD") {
                        Ok(p) if !p.is_empty() => p,
                        _ => rpassword::prompt_password("WebDAV 密码（存进加密保管库，不会明文落盘）: ")?,
                    },
                };
                Ok(dtj_core::sync_target::TargetConfig::Webdav { url, user, password })
            }
        }
    }
}

/// `inkvault show [保管库] 笔记`：保管库是可省略的位置参数。只给一个值时按后者理解
///（保管库取上次使用的）——clap 不允许「可选位置参数」排在「必填位置参数」前面，所以两个都设成可选、在这里分辨。
fn split_vault_arg<T>(path: Option<PathBuf>, second: Option<T>, from_path: impl Fn(PathBuf) -> T) -> Result<(Option<PathBuf>, T)> {
    match (path, second) {
        (Some(p), Some(s)) => Ok((Some(p), s)),
        (Some(s), None) => Ok((None, from_path(s))),
        (None, _) => bail!("缺少参数（笔记 id/路径或文件路径）"),
    }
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

/// 路径省略（None 或空）时取上次使用的保管库
fn resolve_existing(path: Option<&Path>) -> Result<PathBuf> {
    match path.filter(|p| !p.as_os_str().is_empty()) {
        Some(p) => Ok(p.to_path_buf()),
        None => match dtj_core::config::last_vault() {
            Some(v) if Path::new(&v).exists() => Ok(PathBuf::from(v)),
            Some(v) => bail!("上次使用的保管库不存在: {}（显式传路径或重新创建）", v),
            None => bail!("未指定保管库，也没有使用记录（先 dtj init 创建，或显式传路径）"),
        },
    }
}

/// 创建类命令的目标路径：省略时默认 ~/notes.dtj
fn resolve_create(path: Option<&Path>) -> Result<PathBuf> {
    match path.filter(|p| !p.as_os_str().is_empty()) {
        Some(p) => Ok(p.to_path_buf()),
        None => {
            let home = std::env::var("HOME").unwrap_or_default();
            if home.is_empty() {
                bail!("无法确定默认位置（HOME 未设置），请显式传路径");
            }
            Ok(PathBuf::from(home).join("notes.dtj"))
        }
    }
}

fn open_vault(path: Option<&Path>) -> Result<Vault> {
    let p = resolve_existing(path)?;
    let pw = prompt_existing()?;
    let v = Vault::open(&p, &pw).map_err(Into::into);
    if v.is_ok() {
        let _ = dtj_core::config::save_last_vault(&p);
    }
    v
}

fn print_mnemonic(phrase: &str, path: &Path) -> Result<()> {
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

fn configured_target(v: &Vault) -> Result<dtj_core::sync_target::TargetConfig> {
    dtj_core::sync::get_target(v)?
        .ok_or_else(|| anyhow::anyhow!("尚未配置同步目标（先运行 `inkvault sync-setup`）"))
}

/// 测试目标连接：列根目录，再列某个保管库目录里的同步包
fn test_target(cfg: &dtj_core::sync_target::TargetConfig, vault_id: Option<&str>) -> Result<()> {
    let started = std::time::Instant::now();
    let root = dtj_core::sync_target::open_root(cfg)?;
    root.ensure_dir().map_err(|e| anyhow::anyhow!("连接失败: {}", e))?;
    let dirs = root.list_dirs()?;
    let dirs: Vec<String> = dirs.into_iter().filter(|d| d.starts_with("inkvault-")).collect();
    println!("连接正常（{} ms）：{}", started.elapsed().as_millis(), cfg.describe());
    if dirs.is_empty() {
        println!("目标根目录下还没有保管库数据。");
    } else {
        println!("目标根目录下的保管库: {}", dirs.iter().map(|d| d.trim_start_matches("inkvault-")).collect::<Vec<_>>().join(", "));
    }
    if let Some(id) = vault_id {
        let t = dtj_core::sync_target::open_vault_dir(cfg, id)?;
        t.ensure_dir()?;
        let mut names = t.list()?;
        dtj_core::sync_target::sort_bundles(&mut names);
        println!("本保管库的同步目录: {} 个同步包{}", names.len(), names.last().map(|n| format!("（最新 {}）", n)).unwrap_or_default());
    }
    Ok(())
}

fn print_merge_report(rep: &dtj_core::model::MergeReport) {
    println!(
        "合并: 新增 {}，采用另一设备 {}，三路合并 {}，无变化 {}（附件新增 {}）",
        rep.added, rep.applied, rep.merged, rep.unchanged, rep.blobs_added
    );
    if rep.conflict_preserved > 0 {
        println!("无法确定共同基点、按时间取舍并保留了输家正文: {}", rep.conflict_preserved);
    }
    if rep.conflicted > 0 {
        println!("两边改了同一处：已用 <<<<<<< 设备A / ======= / >>>>>>> 设备B 标记保留双方，需要手动处理 {} 处:", rep.conflicted);
        for p in &rep.conflicted_paths {
            println!("  冲突: {}", p);
        }
    }
}

fn print_push_info(info: &dtj_core::sync::PushInfo) {
    match &info.name {
        Some(name) => println!("推送: {}（{}）{}", name, human_size(info.bytes), if info.pruned > 0 { format!("，清理了 {} 个旧包", info.pruned) } else { String::new() }),
        None => println!("推送: 自上次同步以来没有变化，未上传"),
    }
}

fn print_pending_conflicts(v: &Vault) -> Result<()> {
    let paths = dtj_core::sync::pending_conflicts(v)?;
    if !paths.is_empty() {
        println!("当前仍带冲突标记、待处理的笔记:");
        for p in &paths {
            println!("  {}", p);
        }
        println!("（编辑这些笔记、删掉 <<<<<<< / ======= / >>>>>>> 标记后保存即可；其他设备会自动跟上）");
    }
    Ok(())
}

fn print_sync_report(rep: &dtj_core::model::SyncReport) {
    if rep.pulled == 0 {
        println!("拉取: 没有新的同步包");
    } else {
        println!("拉取: 合并了 {} 个同步包", rep.pulled);
        print_merge_report(&rep.merge);
    }
    print_push_info(&dtj_core::sync::PushInfo {
        name: rep.pushed_name.clone(),
        bytes: rep.pushed_bytes,
        pruned: rep.pruned,
    });
    println!("同步完成 {}", fmt_time(rep.finished_at));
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
            let path = resolve_create(path.as_deref())?;
            let pw = prompt_new()?;
            let (v, recovery) = Vault::create(&path, &pw, !no_recovery)?;
            drop(v);
            let _ = dtj_core::config::save_last_vault(&path);
            println!("保管库已创建: {}", path.display());
            println!("密钥参数文件: {}", dtj_core::crypto::kdf_file_path(&path).display());
            if let Some(phrase) = recovery {
                print_mnemonic(&phrase, &path)?;
            }
            println!("重要: 请另外备份密钥参数文件。它丢失或主密码遗忘（且无恢复密钥），数据都无法恢复。");
        }
        Cmd::Recover { path } => {
            let path = resolve_existing(path.as_deref())?;
            let phrase = rpassword::prompt_password("恢复密钥（12 个英文单词）: ")?;
            let new = prompt_new()?;
            vault::reset_password_with_recovery(&path, &phrase, &new)?;
            println!("主密码已重置，恢复密钥仍然有效。");
        }
        Cmd::RecoveryRotate { path } => {
            let path = resolve_existing(path.as_deref())?;
            let old = prompt_existing()?;
            let phrase = vault::rotate_recovery(&path, &old)?;
            print_mnemonic(&phrase, &path)?;
        }
        Cmd::Passwd { path } => {
            let path = resolve_existing(path.as_deref())?;
            let old = prompt_existing()?;
            let new = prompt_new()?;
            vault::change_password(&path, &old, &new)?;
            println!("主密码已修改（立即生效，无需重加密）。");
        }
        Cmd::Stats { path } => {
            let path = resolve_existing(path.as_deref())?;
            let v = open_vault(Some(&path))?;
            let path = v.db_path.clone();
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
            let v = open_vault(path.as_deref())?;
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
            let (path, target) = split_vault_arg(path, target, |p| p.display().to_string())?;
            let v = open_vault(path.as_deref())?;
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
            let vp = resolve_existing(vault_path.as_deref())?;
            let v = open_vault(Some(vp.as_path()))?;
            let opts = ImportOptions { resources_dir: resources.clone(), import_trashed: false };
            let rep = import::import(&v, &db, &opts)?;
            println!("导入完成:");
            println!("  笔记本: {}", rep.folders);
            println!(
                "  笔记: {}（新增 {}，更新到 Joplin 版本 {}，两边都改了已合并 {}，无变化 {}；冲突副本 {}，待办 {}）",
                rep.notes, rep.notes_added, rep.notes_updated, rep.notes_merged + rep.notes_conflicted, rep.notes_unchanged, rep.conflicts, rep.todos
            );
            if rep.notes_kept_local > 0 {
                println!("  无法确定共同基点、按时间保留了墨匣内容: {}", rep.notes_kept_local);
            }
            if rep.notes_trashed > 0 {
                println!("  Joplin 已删且墨匣没改 → 移入墨匣回收站: {}", rep.notes_trashed);
            }
            if rep.notes_trashed_kept > 0 {
                println!("  Joplin 已删但墨匣改过 → 保留: {}", rep.notes_trashed_kept);
            }
            if rep.notes_trashed_skipped > 0 {
                println!("  Joplin 回收站中未导入过的笔记（跳过）: {}", rep.notes_trashed_skipped);
            }
            if rep.duplicates_merged > 0 {
                println!("  重复记录已合并（各副本的修改依次叠加成一条）: {}", rep.duplicates_merged);
            }
            if rep.notes_gone_from_source > 0 {
                println!("  以前导入过、源库里已彻底删除（保持不动）: {}", rep.notes_gone_from_source);
            }
            println!("  附件: {}（缺失 {}）", rep.resources, rep.resources_missing.len());
            for m in &rep.resources_missing {
                println!("    缺失: {}", m);
            }
            println!("  链接: 笔记链接 {}，附件引用 {}", rep.note_links, rep.resource_links);
            println!("  修订暂存: {}（diff 原样保存）", rep.revisions);
            println!(
                "  历史回放: 新增 {} 条版本（{} 条笔记完整，{} 条部分回放，{} 条未导入项跳过）",
                rep.history_versions, rep.history_notes, rep.history_partial, rep.history_skipped
            );
            if rep.notes_conflicted > 0 {
                println!(
                    "  两边改了同一处：已像 git 一样用 <<<<<<< 墨匣 / ======= / >>>>>>> Joplin 标记保留双方，需要手动处理: {}",
                    rep.notes_conflicted
                );
                for p in &rep.conflicted_paths {
                    println!("    冲突: {}", p);
                }
            }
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
            let (path, note) = split_vault_arg(path, note, |p| p.display().to_string())?;
            let v = open_vault(path.as_deref())?;
            let (id, p, _) = resolve_note(&v, &note)?;
            let body = versioning::version_body(&v, &id, seq)?;
            println!("{} 版本 #{}", p, seq);
            println!("------");
            println!("{}", body);
        }
        Cmd::New { path, note_path } => {
            let (path, note_path) = split_vault_arg(path, note_path, |p| p.display().to_string())?;
            let v = open_vault(path.as_deref())?;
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
            let (path, note) = split_vault_arg(path, note, |p| p.display().to_string())?;
            let v = open_vault(path.as_deref())?;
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
            let v = open_vault(path.as_deref())?;
            let n = notes::checkpoint(&v, "lock")?;
            println!("检查点完成：{} 条笔记生成快照。", n);
        }
        Cmd::Diff { path, note, seq, to_seq } => {
            let (path, note) = split_vault_arg(path, note, |p| p.display().to_string())?;
            let v = open_vault(path.as_deref())?;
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
            let (path, note) = split_vault_arg(path, note, |p| p.display().to_string())?;
            let v = open_vault(path.as_deref())?;
            let (id, p, _) = resolve_note(&v, &note)?;
            notes::delete_note(&v, &id)?;
            println!("已移入回收站: {}（用 trash / undelete 查看、恢复）", p);
        }
        Cmd::UnDelete { path, note } => {
            let (path, note) = split_vault_arg(path, note, |p| p.display().to_string())?;
            let v = open_vault(path.as_deref())?;
            let (id, _, _) = resolve_note(&v, &note)?;
            let fp = notes::restore_note(&v, &id)?;
            println!("已恢复: {}", fp);
        }
        Cmd::Trash { path } => {
            let v = open_vault(path.as_deref())?;
            let rows = notes::list_trashed(&v)?;
            if rows.is_empty() {
                println!("（回收站为空）");
            }
            for (id, p, t, up) in rows {
                println!("{}  {}  {}", p, t, fmt_time(up));
                println!("  id: {}", id);
            }
        }
        Cmd::Sync { path } => {
            let v = open_vault(path.as_deref())?;
            let rep = dtj_core::sync::run(&v)?;
            print_sync_report(&rep);
            print_pending_conflicts(&v)?;
        }
        Cmd::SyncPull { path } => {
            let v = open_vault(path.as_deref())?;
            let cfg = configured_target(&v)?;
            let (pulled, merge) = dtj_core::sync::pull(&v, &cfg)?;
            println!("拉取完成：合并了 {} 个同步包", pulled);
            print_merge_report(&merge);
            print_pending_conflicts(&v)?;
        }
        Cmd::SyncPush { path } => {
            let v = open_vault(path.as_deref())?;
            let cfg = configured_target(&v)?;
            let info = dtj_core::sync::push(&v, &cfg)?;
            print_push_info(&info);
        }
        Cmd::SyncSetup { path, target, device, interval_minutes } => {
            let cfg = target.build()?;
            let v = open_vault(path.as_deref())?;
            if let Some(d) = device {
                let name = dtj_core::sync::set_device_name(&v, &d)?;
                println!("设备名: {}", name);
            }
            if let Some(m) = interval_minutes {
                dtj_core::sync::set_interval_secs(&v, m * 60)?;
            }
            dtj_core::sync::set_target(&v, &cfg)?;
            println!("同步目标已保存（存在加密库里）: {}", cfg.describe());
            println!("测试连接...");
            let n = dtj_core::sync_target::test_connection(&cfg)?;
            println!("连接正常（目标根目录下现有 {} 个同步包）。", n);
            let hint = match &cfg {
                dtj_core::sync_target::TargetConfig::Webdav { .. } => "",
                _ => "提醒：这个文件夹要能被其他设备访问到（NAS 共享、Syncthing、网盘同步文件夹等）。",
            };
            if !hint.is_empty() {
                println!("{}", hint);
            }
            println!("下一步：运行 `inkvault sync` 开始同步；其他设备用 `inkvault sync-clone` 建库。");
        }
        Cmd::SyncTarget { path } => {
            let v = open_vault(path.as_deref())?;
            match dtj_core::sync::get_target(&v)? {
                None => println!("尚未配置同步目标（用 `inkvault sync-setup` 配置）。"),
                Some(cfg) => {
                    println!("同步目标: {}", cfg.describe());
                    println!("设备名: {}", dtj_core::sync::device_name_of(&v)?);
                    println!("自动同步间隔: {} 分钟", dtj_core::sync::interval_secs(&v) / 60);
                    match dtj_core::sync::last_sync_ms(&v) {
                        Some(t) => println!("上次同步: {}", fmt_time(t)),
                        None => println!("尚未同步过"),
                    }
                    if let dtj_core::sync_target::TargetConfig::Webdav { password, .. } = &cfg {
                        println!("密码: {}（已保存在加密库内）", if password.is_empty() { "（无）" } else { "********" });
                    }
                }
            }
        }
        Cmd::SyncUnset { path } => {
            let v = open_vault(path.as_deref())?;
            dtj_core::sync::clear_target(&v)?;
            println!("同步目标已清除（本地数据不受影响）。");
        }
        Cmd::SyncTest { path, target } => {
            if target.is_empty() {
                let v = open_vault(path.as_deref())?;
                let cfg = configured_target(&v)?;
                test_target(&cfg, Some(dtj_core::sync::vault_id(&v)?.as_str()))?;
            } else {
                let cfg = target.build()?;
                test_target(&cfg, None)?;
            }
        }
        Cmd::SyncClone { new_path, target, vault_id, device, interval_minutes } => {
            let cfg = target.build()?;
            let root = dtj_core::sync_target::open_root(&cfg)?;
            root.ensure_dir()?;
            let dirs: Vec<String> =
                root.list_dirs()?.into_iter().filter(|d| d.starts_with("inkvault-")).collect();
            if dirs.is_empty() {
                bail!("目标里还没有任何墨匣同步数据：先在一台已有数据的设备上 sync-setup + sync");
            }
            let vault_id: Option<String> = match vault_id {
                Some(id) => Some(id.trim_start_matches("inkvault-").to_string()),
                None if dirs.len() > 1 => bail!(
                    "目标里有多个保管库，用 --vault-id 指定一个: {}",
                    dirs.iter().map(|d| d.trim_start_matches("inkvault-").to_string()).collect::<Vec<_>>().join(", ")
                ),
                None => None,
            };
            println!("从 {} 克隆保管库...", cfg.describe());
            let pw = rpassword::prompt_password("这个保管库的主密码: ")?;
            let (created, st) = dtj_core::sync::clone_from_target(&cfg, &new_path, &pw, vault_id.as_deref())?;
            let v = Vault::open(&created, &pw)?;
            if let Some(d) = device {
                dtj_core::sync::set_device_name(&v, &d)?;
            }
            if let Some(m) = interval_minutes {
                dtj_core::sync::set_interval_secs(&v, m * 60)?;
            }
            drop(v);
            let _ = dtj_core::config::save_last_vault(&created);
            println!(
                "已创建: {}（{} 条笔记 / {} 个版本 / {} 个附件），同步目标已配置",
                created.display(),
                st.notes,
                st.versions,
                st.blobs
            );
            println!("下一步：运行 `inkvault sync`；GUI 里解锁后会自动同步。");
        }
        Cmd::SyncExport { path, out } => {
            let (path, out) = split_vault_arg(path, out, |p| p)?;
            let v = open_vault(path.as_deref())?;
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
            println!("提示: 日常设备间同步用 sync-setup + sync 更省事；手动传递的包在另一台设备上用 sync-merge 合并。");
        }
        Cmd::SyncMerge { path, bundle } => {
            let (path, bundle) = split_vault_arg(path, bundle, |p| p)?;
            let v = open_vault(path.as_deref())?;
            let (rep, stats) = dtj_core::sync::merge_bundle(&v, &bundle)?;
            println!("包内: {} 条笔记 / {} 个版本 / {} 个附件", stats.notes, stats.versions, stats.blobs);
            print_merge_report(&rep);
            print_pending_conflicts(&v)?;
        }
        Cmd::SyncUnpack { bundle, work } => {
            let work = resolve_create(work.as_deref())?;
            println!("输入同步包的密码:");
            let pw = prompt_existing()?;
            let st = dtj_core::sync::unpack_bundle(&bundle, &work, &pw)?;
            let _ = dtj_core::config::save_last_vault(&work);
            println!("工作保管库已创建: {}（包内 {} 条笔记 / {} 个版本）", work.display(), st.notes, st.versions);
            println!("提示: 新设备建议改用 `inkvault sync-clone`，会顺带配好同步目标。");
        }
        Cmd::CheckUpdate {} => {
            let endpoint = std::env::var("DTJ_UPDATE_ENDPOINT").unwrap_or_else(|_| {
                "https://gitee.com/zhongyifeng-git-reporter/dt_joplin/raw/main/updates/latest.json".to_string()
            });
            let body = ureq::get(&endpoint)
                .timeout(std::time::Duration::from_secs(15))
                .call()
                .map_err(|e| anyhow::anyhow!("无法获取更新清单: {e}"))?
                .into_string()
                .map_err(|e| anyhow::anyhow!("更新清单编码错误: {e}"))?;
            let v: serde_json::Value = serde_json::from_str(&body)?;
            let latest = v["version"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("更新清单缺少 version 字段"))?
                .trim_start_matches('v')
                .to_string();
            let current = env!("CARGO_PKG_VERSION");
            let parse = |v: &str| -> Vec<u64> {
                v.split('.').map(|x| x.parse().unwrap_or(0)).collect()
            };
            let (a, b) = (parse(&latest), parse(current));
            let newer = a > b;
            if newer {
                println!("发现新版本: {latest}（当前 {current}）");
                if let Some(url) = v["platforms"]["linux-x86_64"]["url"].as_str() {
                    println!("下载: {url}");
                }
                println!("deb 安装的用户重新 dpkg -i 即可；GUI 内也可直接检查更新");
            } else {
                println!("已是最新（{current}）");
            }
        }
        Cmd::Search { path, query, limit } => {
            let v = open_vault(path.as_deref())?;
            let hits = search::search(&v, &query, limit)?;
            if hits.is_empty() {
                println!("（无结果）");
            }
            for (id, p, t) in hits {
                println!("{}  —  {}  ({})", p, t, id);
            }
        }
        Cmd::Export { path, out, force } => {
            let v = open_vault(path.as_deref())?;
            let opts = dtj_core::export::ExportOptions { force, write_attachments: true };
            let rep = dtj_core::export::export(&v, &out, &opts)?;
            println!("导出完成: {} 条笔记, {} 个附件 → {}", rep.notes, rep.attachments, out.display());
            println!("提示: 导出内容为明文，请妥善处理或及时删除。");
        }
        Cmd::Versions { path, note } => {
            let (path, note) = split_vault_arg(path, note, |p| p.display().to_string())?;
            let v = open_vault(path.as_deref())?;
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
            let (path, note) = split_vault_arg(path, note, |p| p.display().to_string())?;
            let v = open_vault(path.as_deref())?;
            let (id, p, _) = resolve_note(&v, &note)?;
            let seq = versioning::snapshot(&v, &id, "manual", &name)?;
            println!("已创建快照 {} #{}：{}", p, seq, name);
        }
        Cmd::Restore { path, note, seq } => {
            let (path, note) = split_vault_arg(path, note, |p| p.display().to_string())?;
            let v = open_vault(path.as_deref())?;
            let (id, p, _) = resolve_note(&v, &note)?;
            let new_seq = versioning::restore(&v, &id, seq)?;
            println!("已把 {} 恢复到 #{}，生成新版本 #{}", p, seq, new_seq);
        }
    }
    Ok(())
}
