use std::fs;
use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::error::VaultError;

pub const KEY_LEN: usize = 32;
pub const SALT_LEN: usize = 16;
// 128 MiB / t=3 / p=4：解锁耗时约几百毫秒，显著抬高离线爆破成本
pub const DEFAULT_M_COST: u32 = 131_072;
pub const DEFAULT_T_COST: u32 = 3;
pub const DEFAULT_P_COST: u32 = 4;

/// 保管库文件旁的密钥参数文件（明文，只含盐、Argon2 参数和 XOR blob，不含明文密钥）
///
/// 密钥体系：数据库用**随机 32 字节主密钥**加密（一次性生成，与密码无关）；
/// pw_blob = master XOR password_key（Argon2id(密码, 盐)）——改密码只需重写这个 blob，秒改；
/// recovery_blob = master XOR recovery_key（SHA256(助记词熵)）——改密码不影响恢复。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KdfInfo {
    pub format: u32,
    pub kdf: String,
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub salt_b64: String,
    pub pw_blob_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_blob_b64: Option<String>,
    /// 连续解锁失败次数（0 = 正常）；成功解锁即清零
    #[serde(default)]
    pub failed_attempts: u32,
    /// 最近一次失败的时间戳（毫秒），用于计算剩余锁定时间
    #[serde(default)]
    pub last_fail_time: i64,
}

pub const SIDECAR_FORMAT: u32 = 2;

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn kdf_file_path(db_path: &Path) -> PathBuf {
    let mut s = db_path.as_os_str().to_os_string();
    s.push(".kdf.json");
    PathBuf::from(s)
}

pub fn new_kdf_info() -> KdfInfo {
    let salt = random_salt();
    KdfInfo {
        format: SIDECAR_FORMAT,
        kdf: "argon2id".to_string(),
        m_cost: DEFAULT_M_COST,
        t_cost: DEFAULT_T_COST,
        p_cost: DEFAULT_P_COST,
        salt_b64: B64.encode(salt),
        pw_blob_b64: String::new(),
        recovery_format: None,
        recovery_blob_b64: None,
        failed_attempts: 0,
        last_fail_time: 0,
    }
}

/// 解锁失败递增锁定：5 次 5s → 10 次 30s → 15 次 2min → 20+ 次 10min。
/// 这是防「现场暴力试密码」的软措施——侧车可被改写，真正的防线
/// 是 Argon2id 成本 + 密码强度（拷走文件离线爆破不受此限制）。
pub fn retry_delay_secs(info: &KdfInfo) -> Option<u64> {
    if info.failed_attempts == 0 || info.last_fail_time == 0 {
        return None;
    }
    let wait: u64 = match info.failed_attempts {
        0..=4 => return None,
        5..=9 => 5,
        10..=14 => 30,
        15..=19 => 120,
        _ => 600,
    };
    let elapsed = ((now_ms() - info.last_fail_time).max(0) / 1000) as u64;
    if elapsed >= wait {
        None
    } else {
        Some(wait - elapsed)
    }
}

pub fn random_salt() -> [u8; SALT_LEN] {
    let mut salt = [0u8; SALT_LEN];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    salt
}

pub fn encode_b64(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

pub fn decode_b64(s: &str) -> Result<Vec<u8>, VaultError> {
    Ok(B64.decode(s)?)
}

/// XOR 一次性密码本：两个 32 字节等长输入 → 输出（任一方保密即可还原另一方）
pub fn xor_bytes(a: &[u8], b: &[u8]) -> Zeroizing<Vec<u8>> {
    assert_eq!(a.len(), b.len(), "xor_bytes: 长度不一致");
    Zeroizing::new(a.iter().zip(b.iter()).map(|(x, y)| x ^ y).collect())
}

pub fn write_kdf_file(db_path: &Path, info: &KdfInfo) -> Result<(), VaultError> {
    let path = kdf_file_path(db_path);
    let tmp = kdf_file_path(db_path).with_extension("tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(info)?)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn load_kdf_file(db_path: &Path) -> Result<KdfInfo, VaultError> {
    let path = kdf_file_path(db_path);
    if !path.exists() {
        return Err(VaultError::Other(format!(
            "缺少密钥参数文件 {}（没有它无法派生密钥，数据无法解锁）",
            path.display()
        )));
    }
    let info: KdfInfo = serde_json::from_slice(&fs::read(&path)?)?;
    if info.format != SIDECAR_FORMAT {
        return Err(VaultError::Other(format!(
            "密钥参数文件格式过旧（format={}），请重建保管库",
            info.format
        )));
    }
    if info.kdf != "argon2id" {
        return Err(VaultError::Other("不支持的密钥参数格式".into()));
    }
    Ok(info)
}

pub fn derive_key(password: &str, info: &KdfInfo) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    let salt = B64.decode(&info.salt_b64)?;
    let params = Params::new(info.m_cost, info.t_cost, info.p_cost, Some(KEY_LEN))?;
    let a2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = vec![0u8; KEY_LEN];
    a2.hash_password_into(password.as_bytes(), &salt, &mut key)?;
    Ok(Zeroizing::new(key))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex_encode(&Sha256::digest(data))
}
