//! dtj-core：本地加密笔记保管库核心库。
//!
//! - 存储：SQLCipher 整库加密（rusqlite bundled），密钥由 Argon2id 从主密码派生
//! - 数据模型：文件式（path → Markdown 正文），附件按内容哈希存为 blob
//! - 版本：每条笔记的快照历史，zstd 压缩，恢复 = 生成新版本，永不覆盖
//! - 搜索：jieba 分词 + FTS5，索引在加密库内
//! - Joplin 导入：database.sqlite + resources/，修订 diff 原样暂存待回放；
//!   可重复导入，按内容三路合并（git 的做法），修改在最新版本上依次叠加

pub mod config;
pub mod crypto;
pub mod error;
pub mod export;
pub mod import;
pub mod joplin_diff;
pub mod merge;
pub mod model;
pub mod notes;
pub mod recovery;
pub mod schema;
pub mod search;
pub mod sync;
pub mod sync_target;
pub mod vault;
pub mod versioning;

pub use error::VaultError;
pub use vault::Vault;
