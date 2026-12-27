use serde::Serialize;

#[derive(Debug, Clone, Serialize, Default)]
pub struct ImportReport {
    pub folders: usize,
    pub notes: usize,
    pub notes_trashed_skipped: usize,
    pub conflicts: usize,
    pub todos: usize,
    pub resources: usize,
    pub resources_missing: Vec<String>,
    pub note_links: usize,
    pub resource_links: usize,
    pub revisions: usize,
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
