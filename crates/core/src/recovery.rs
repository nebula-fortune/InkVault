//! BIP39 助记词恢复密钥（英文词表，12 词 = 128 位熵 + 4 位校验和）。
//!
//! 词表来自 bitcoin/bips 仓库的 bip-0039/english.txt（公共领域）。
//! recovery_key = SHA256(entropy)：128 位安全强度，远超任何人类可记忆密码的熵。
//! 校验和让抄写错误在解析时就能被发现，而不是解锁失败后才发现。

use std::collections::HashMap;
use std::sync::OnceLock;

use rand::RngCore;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::error::VaultError;

const WORDLIST_RAW: &str = include_str!("../assets/bip39-english.txt");
const WORD_COUNT: usize = 12;
pub const RECOVERY_FORMAT: &str = "bip39-en-12";

fn wordlist() -> &'static Vec<&'static str> {
    static WL: OnceLock<Vec<&'static str>> = OnceLock::new();
    WL.get_or_init(|| WORDLIST_RAW.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect())
}

fn word_index() -> &'static HashMap<&'static str, u16> {
    static WI: OnceLock<HashMap<&'static str, u16>> = OnceLock::new();
    WI.get_or_init(|| wordlist().iter().enumerate().map(|(i, w)| (*w, i as u16)).collect())
}

/// 容忍多空格/换行/大小写
pub fn normalize_phrase(phrase: &str) -> String {
    phrase
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn generate_mnemonic() -> (String, [u8; 16]) {
    let mut entropy = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut entropy);
    (mnemonic_from_entropy(&entropy), entropy)
}

pub fn mnemonic_from_entropy(entropy: &[u8; 16]) -> String {
    let digest = Sha256::digest(entropy);
    let checksum = digest[0] >> 4;
    let wl = wordlist();
    let mut words: Vec<&str> = Vec::with_capacity(WORD_COUNT);
    for w in 0..WORD_COUNT {
        let mut idx = 0usize;
        for b in 0..11 {
            let bit = w * 11 + b;
            let v = if bit < 128 {
                (entropy[bit / 8] >> (7 - bit % 8)) & 1
            } else {
                let c = bit - 128;
                (checksum >> (3 - c)) & 1
            };
            idx = (idx << 1) | v as usize;
        }
        words.push(wl[idx]);
    }
    words.join(" ")
}

/// 解析并校验助记词，返回 16 字节熵
pub fn parse_mnemonic(phrase: &str) -> Result<[u8; 16], VaultError> {
    let normalized = normalize_phrase(phrase);
    let words: Vec<&str> = normalized.split(' ').collect();
    if words.len() != WORD_COUNT {
        return Err(VaultError::Other(format!(
            "恢复密钥应为 {} 个单词，收到 {} 个",
            WORD_COUNT,
            words.len()
        )));
    }
    let wi = word_index();
    let mut bits = [0u8; 132];
    for (w, word) in words.iter().enumerate() {
        let idx = wi
            .get(*word)
            .copied()
            .ok_or_else(|| VaultError::Other(format!("词表中没有第 {} 个单词", w + 1)))?;
        for b in 0..11 {
            let bit = w * 11 + b;
            bits[bit] = ((idx >> (10 - b)) & 1) as u8;
        }
    }
    let mut entropy = [0u8; 16];
    for i in 0..128 {
        if bits[i] == 1 {
            entropy[i / 8] |= 1 << (7 - i % 8);
        }
    }
    let mut checksum = 0u8;
    for i in 0..4 {
        checksum = (checksum << 1) | bits[128 + i];
    }
    let digest = Sha256::digest(entropy);
    if digest[0] >> 4 != checksum {
        return Err(VaultError::Other("恢复密钥校验失败（有抄写错误）".into()));
    }
    Ok(entropy)
}

pub fn recovery_key_from_entropy(entropy: &[u8; 16]) -> Zeroizing<Vec<u8>> {
    Zeroizing::new(Sha256::digest(entropy).to_vec())
}

pub fn recovery_key_from_mnemonic(phrase: &str) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    let entropy = parse_mnemonic(phrase)?;
    Ok(recovery_key_from_entropy(&entropy))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bip39_official_vector() {
        // BIP39 官方测试向量：全零熵 → abandon × 11 + about
        let phrase = mnemonic_from_entropy(&[0u8; 16]);
        assert_eq!(phrase, "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about");
        let entropy = parse_mnemonic(&phrase).unwrap();
        assert_eq!(entropy, [0u8; 16]);
    }

    #[test]
    fn checksum_rejects_typo() {
        // 12 个 abandon：校验和应不匹配
        let bad = "abandon ".repeat(12).trim_end().to_string();
        assert!(parse_mnemonic(&bad).is_err());
        // 不是词表里的词
        assert!(parse_mnemonic("hello world foo bar baz qux quux corge grault garply waldo fred").is_err());
        // 词数不对
        assert!(parse_mnemonic("abandon abandon").is_err());
    }

    #[test]
    fn normalize_tolerates_whitespace_and_case() {
        let phrase = mnemonic_from_entropy(&[0u8; 16]);
        let messy = format!("  {}\n", phrase.to_uppercase());
        assert_eq!(parse_mnemonic(&messy).unwrap(), [0u8; 16]);
    }

    #[test]
    fn roundtrip_random() {
        let (phrase, entropy) = generate_mnemonic();
        assert_eq!(phrase.split_whitespace().count(), 12);
        assert_eq!(parse_mnemonic(&phrase).unwrap(), entropy);
    }
}
