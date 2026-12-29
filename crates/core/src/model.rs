use serde::Serialize;

#[derive(Debug, Clone, Serialize, Default)]
pub struct ImportReport {
    pub folders: usize,
    /// 源库里仍活着的笔记中已对账入库的总数（新增 + 更新 + 合并 + 无变化）
    pub notes: usize,
    /// 保管库里没有，本次新增
    pub notes_added: usize,
    /// Joplin 改了、墨匣没改 → 更新到 Joplin 的版本
    pub notes_updated: usize,
    /// 两边都改了、改的不是同一处 → 三路合并成新版本
    pub notes_merged: usize,
    /// 两边改了同一处 → 合并后带冲突标记，需要手动处理
    pub notes_conflicted: usize,
    /// 带冲突标记的笔记路径
    pub conflicted_paths: Vec<String>,
    /// Joplin 没改 → 无需改动
    pub notes_unchanged: usize,
    /// 无法确定共同基点的极旧数据：按时间取舍、保留了墨匣的内容
    pub notes_kept_local: usize,
    /// 之前导入过、Joplin 已删且墨匣没改 → 移入墨匣回收站
    pub notes_trashed: usize,
    /// Joplin 已删、但墨匣改过 → 保留（git 的 modify/delete 冲突）
    pub notes_trashed_kept: usize,
    /// 保管库里同一条 Joplin 笔记的多条记录（旧版重复导入的遗留），已合并为一条
    pub duplicates_merged: usize,
    /// 之前导入过、但源库里已彻底删除的笔记（保持不动）
    pub notes_gone_from_source: usize,
    /// Joplin 回收站里从未导入过的笔记，跳过
    pub notes_trashed_skipped: usize,
    pub conflicts: usize,
    pub todos: usize,
    pub resources: usize,
    pub resources_missing: Vec<String>,
    pub note_links: usize,
    pub resource_links: usize,
    pub revisions: usize,
    /// 本次新写入的历史版本（已在历史里的不重复写）
    pub history_versions: i64,
    pub history_notes: i64,
    pub history_partial: usize,
    pub history_skipped: usize,
    pub body_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DryRunStats {
    pub schema_version: i64,
    pub folders: i64,
    pub folders_trashed: i64,
    pub notes: i64,
    pub notes_trashed: i64,
    pub conflicts: i64,
    pub todos: i64,
    pub resources: i64,
    pub resources_on_disk: i64,
    pub note_links: i64,
    pub resource_links: i64,
    pub revisions: i64,
    pub revisions_payload_bytes: i64,
    pub body_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ExportReport {
    pub notes: usize,
    pub attachments: usize,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ReplayStats {
    pub items: i64,
    pub revisions: i64,
    pub notes_replayed: i64,
    pub backward_rescued: i64,
    pub versions_built: i64,
    pub partial_notes: i64,
    pub last_matches_current: i64,
    pub total_reconstructed_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct BundleStats {
    pub notes: i64,
    pub versions: i64,
    pub blobs: i64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct MergeReport {
    /// 包里的笔记总数
    pub notes_scanned: usize,
    /// 远端新增（整条搬入，含版本）
    pub added: usize,
    /// 远端较新、已应用到本地
    pub applied: usize,
    /// 双方正文不同、已按 merge 版本双保留
    pub conflict_preserved: usize,
    /// 本地较新或相同（无需改动）
    pub unchanged: usize,
    /// 新并入的附件 blob 数
    pub blobs_added: usize,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AttachmentRef {
    pub id: String,
    pub hash: String,
    pub filename: String,
}

#[derive(Debug, Clone)]
pub struct VersionInfo {
    pub note_id: String,
    pub seq: i64,
    pub created_time: i64,
    pub trigger_kind: String,
    pub name: String,
    pub size: i64,
}
