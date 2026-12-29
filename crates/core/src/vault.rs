use std::fs;
use std::path::{Path, PathBuf};

use rand::RngCore;
use rusqlite::Connection;
use zeroize::Zeroizing;

use crate::crypto::{self, KdfInfo, KEY_LEN};
use crate::error::VaultError;
use crate::recovery::{self, RECOVERY_FORMAT};
use crate::schema;

pub struct Vault {
    conn: Connection,
    pub db_path: PathBuf,
    pub kdf: KdfInfo,
    /// 会话期间保留的主密钥：同步时用它打开同步包 / 导出用的临时副本
    /// （SQLCipher 连接本来就持有密钥，暴露面不变；锁定时随会话一起释放）
    master: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vault").field("db_path", &self.db_path).finish()
    }
}

pub(crate) fn open_conn(db_path: &Path, key: &[u8]) -> Result<Connection, VaultError> {
    let conn = Connection::open(db_path)?;
    let hex = crypto::hex_encode(key);
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex))?;
    conn.execute_batch("PRAGMA temp_store = MEMORY;")?;
    Ok(conn)
}

fn verify_meta(conn: &Connection, db_path: &Path) -> Result<(), VaultError> {
    let r: Result<String, rusqlite::Error> =
        conn.query_row("SELECT value FROM meta WHERE key = 'vault.format'", [], |row| row.get(0));
    match r {
        Ok(_) => Ok(()),
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            Err(VaultError::NotAVault(db_path.display().to_string()))
        }
        // 密钥错误时 SQLCipher 页解密失败，通常报 SQLITE_NOTADB
        Err(_) => Err(VaultError::AuthFailed),
    }
}

fn load_master_from_password(
    db_path: &Path,
    password: &str,
) -> Result<(Zeroizing<Vec<u8>>, KdfInfo), VaultError> {
    let info = crypto::load_kdf_file(db_path)?;
    if let Some(wait) = crypto::retry_delay_secs(&info) {
        return Err(VaultError::AuthLocked {
            attempts: info.failed_attempts,
            wait_secs: wait,
        });
    }
    let pw_key = crypto::derive_key(password, &info)?;
    let blob = crypto::decode_b64(&info.pw_blob_b64)?;
    if blob.len() != KEY_LEN {
        return Err(VaultError::Other("密钥参数文件损坏（pw_blob 长度不对）".into()));
    }
    let master = crypto::xor_bytes(&blob, &pw_key);
    Ok((master, info))
}

fn load_master_from_recovery(
    db_path: &Path,
    phrase: &str,
) -> Result<(Zeroizing<Vec<u8>>, KdfInfo), VaultError> {
    let info = crypto::load_kdf_file(db_path)?;
    if let Some(wait) = crypto::retry_delay_secs(&info) {
        return Err(VaultError::AuthLocked {
            attempts: info.failed_attempts,
            wait_secs: wait,
        });
    }
    let blob_b64 = info
        .recovery_blob_b64
        .as_ref()
        .ok_or_else(|| VaultError::Other("该保管库未启用恢复密钥".into()))?;
    let blob = crypto::decode_b64(blob_b64)?;
    if blob.len() != KEY_LEN {
        return Err(VaultError::Other("密钥参数文件损坏（recovery_blob 长度不对）".into()));
    }
    let rk = recovery::recovery_key_from_mnemonic(phrase)?;
    let master = crypto::xor_bytes(&blob, &rk);
    Ok((master, info))
}

/// 记录一次解锁失败（计数 + 时间戳写侧车）
fn record_failure(db_path: &Path, info: &KdfInfo) -> Result<(), VaultError> {
    let mut info = info.clone();
    info.failed_attempts = info.failed_attempts.saturating_add(1);
    info.last_fail_time = crypto::now_ms();
    crypto::write_kdf_file(db_path, &info)
}

/// 解锁成功后清零失败计数（best effort，失败不影响打开）
fn reset_failures(db_path: &Path) {
    if let Ok(mut info) = crypto::load_kdf_file(db_path) {
        if info.failed_attempts > 0 {
            info.failed_attempts = 0;
            info.last_fail_time = 0;
            let _ = crypto::write_kdf_file(db_path, &info);
        }
    }
}

fn open_with_master(db_path: &Path, master: &[u8], info: KdfInfo) -> Result<Vault, VaultError> {
    let conn = open_conn(db_path, master)?;
    if let Err(e) = verify_meta(&conn, db_path) {
        // 只有「密钥错误」（= 密码/恢复密钥不对）才计数；库损坏等不算
        if matches!(e, VaultError::AuthFailed) {
            let _ = record_failure(db_path, &info);
        }
        return Err(e);
    }
    schema::migrate(&conn)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    reset_failures(db_path);
    Ok(Vault { conn, db_path: db_path.to_path_buf(), kdf: info, master: Zeroizing::new(master.to_vec()) })
}

fn random_master_key() -> Zeroizing<Vec<u8>> {
    let mut key = vec![0u8; KEY_LEN];
    rand::rngs::OsRng.fill_bytes(&mut key);
    Zeroizing::new(key)
}

impl Vault {
    /// 创建保管库。with_recovery = true 时返回一次性展示的 12 词恢复密钥。
    pub fn create(db_path: &Path, password: &str, with_recovery: bool) -> Result<(Vault, Option<String>), VaultError> {
        if db_path.exists() {
            return Err(VaultError::Other(format!("文件已存在: {}", db_path.display())));
        }
        if crypto::kdf_file_path(db_path).exists() {
            return Err(VaultError::Other(format!(
                "密钥参数文件已存在: {}（换个文件名或先删除它）",
                crypto::kdf_file_path(db_path).display()
            )));
        }
        let r = Self::create_inner(db_path, password, with_recovery);
        if r.is_err() {
            let _ = fs::remove_file(db_path);
            let _ = fs::remove_file(crypto::kdf_file_path(db_path));
        }
        r
    }

    fn create_inner(
        db_path: &Path,
        password: &str,
        with_recovery: bool,
    ) -> Result<(Vault, Option<String>), VaultError> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut info = crypto::new_kdf_info();
        let pw_key = crypto::derive_key(password, &info)?;
        let master = random_master_key();
        info.pw_blob_b64 = crypto::encode_b64(&crypto::xor_bytes(&master, &pw_key));

        let mut mnemonic = None;
        if with_recovery {
            let (phrase, entropy) = recovery::generate_mnemonic();
            let rk = recovery::recovery_key_from_entropy(&entropy);
            info.recovery_format = Some(RECOVERY_FORMAT.to_string());
            info.recovery_blob_b64 = Some(crypto::encode_b64(&crypto::xor_bytes(&master, &rk)));
            mnemonic = Some(phrase);
        }
        crypto::write_kdf_file(db_path, &info)?;

        let conn = open_conn(db_path, &master)?;
        schema::init(&conn)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let vault = Vault { conn, db_path: db_path.to_path_buf(), kdf: info, master: Zeroizing::new(master.to_vec()) };
        Ok((vault, mnemonic))
    }

    pub fn open(db_path: &Path, password: &str) -> Result<Vault, VaultError> {
        if !db_path.exists() {
            return Err(VaultError::Other(format!("保管库不存在: {}", db_path.display())));
        }
        let (master, info) = load_master_from_password(db_path, password)?;
        open_with_master(db_path, &master, info)
    }

    pub fn open_with_recovery(db_path: &Path, phrase: &str) -> Result<Vault, VaultError> {
        if !db_path.exists() {
            return Err(VaultError::Other(format!("保管库不存在: {}", db_path.display())));
        }
        let (master, info) = load_master_from_recovery(db_path, phrase)?;
        open_with_master(db_path, &master, info)
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// 用本保管库的主密钥打开一个数据库副本（同步包、导出用的临时副本）。
    /// 主密钥对不上 → 明确报错；不碰侧车文件、不计解锁失败次数。
    pub(crate) fn open_copy(&self, db_path: &Path) -> Result<Connection, VaultError> {
        let conn = open_conn(db_path, &self.master)?;
        if let Err(e) = verify_meta(&conn, db_path) {
            return Err(match e {
                VaultError::AuthFailed => VaultError::ForeignBundle,
                other => other,
            });
        }
        Ok(conn)
    }
}

/// 改密码：只重写旁车里的 pw_blob（数据库本身不重加密，立即生效），恢复密钥不受影响
pub fn change_password(db_path: &Path, old_password: &str, new_password: &str) -> Result<(), VaultError> {
    if !db_path.exists() {
        return Err(VaultError::Other(format!("保管库不存在: {}", db_path.display())));
    }
    let (master, info) = load_master_from_password(db_path, old_password)?;
    {
        let conn = open_conn(db_path, &master)?;
        verify_meta(&conn, db_path)?;
    }
    let mut new_info = info.clone();
    new_info.salt_b64 = crypto::encode_b64(&crypto::random_salt());
    let new_pw_key = crypto::derive_key(new_password, &new_info)?;
    new_info.pw_blob_b64 = crypto::encode_b64(&crypto::xor_bytes(&master, &new_pw_key));
    crypto::write_kdf_file(db_path, &new_info)?;
    Ok(())
}

/// 用恢复密钥重置主密码（忘记主密码时使用）；数据库不重加密，恢复密钥保持有效
pub fn reset_password_with_recovery(
    db_path: &Path,
    phrase: &str,
    new_password: &str,
) -> Result<(), VaultError> {
    if !db_path.exists() {
        return Err(VaultError::Other(format!("保管库不存在: {}", db_path.display())));
    }
    let (master, info) = load_master_from_recovery(db_path, phrase)?;
    {
        let conn = open_conn(db_path, &master)?;
        verify_meta(&conn, db_path)?;
    }
    let mut new_info = info.clone();
    new_info.salt_b64 = crypto::encode_b64(&crypto::random_salt());
    let new_pw_key = crypto::derive_key(new_password, &new_info)?;
    new_info.pw_blob_b64 = crypto::encode_b64(&crypto::xor_bytes(&master, &new_pw_key));
    crypto::write_kdf_file(db_path, &new_info)?;
    Ok(())
}

/// 重新生成恢复密钥（旧的随即失效）。返回一次性展示的新助记词。
pub fn rotate_recovery(db_path: &Path, password: &str) -> Result<String, VaultError> {
    if !db_path.exists() {
        return Err(VaultError::Other(format!("保管库不存在: {}", db_path.display())));
    }
    let (master, info) = load_master_from_password(db_path, password)?;
    {
        let conn = open_conn(db_path, &master)?;
        verify_meta(&conn, db_path)?;
    }
    let (phrase, entropy) = recovery::generate_mnemonic();
    let rk = recovery::recovery_key_from_entropy(&entropy);
    let mut new_info = info.clone();
    new_info.recovery_format = Some(RECOVERY_FORMAT.to_string());
    new_info.recovery_blob_b64 = Some(crypto::encode_b64(&crypto::xor_bytes(&master, &rk)));
    crypto::write_kdf_file(db_path, &new_info)?;
    Ok(phrase)
}
