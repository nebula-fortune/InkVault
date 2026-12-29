#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("密码错误")]
    AuthFailed,
    #[error("已连续失败 {attempts} 次，请等待 {wait_secs} 秒后再试")]
    AuthLocked { attempts: u32, wait_secs: u64 },
    #[error("不是有效的保管库（{0}）")]
    NotAVault(String),
    #[error("主密钥不匹配：这不是本保管库的副本")]
    ForeignBundle,
    #[error("保管库已锁定")]
    Locked,
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("数据库错误: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("JSON 错误: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Base64 错误: {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("密钥派生错误: {0}")]
    Kdf(String),
    #[error("{0}")]
    Other(String),
}

// argon2::Error 只实现了 Display，未实现 std::error::Error，手动转换
impl From<argon2::Error> for VaultError {
    fn from(e: argon2::Error) -> Self {
        VaultError::Kdf(e.to_string())
    }
}
