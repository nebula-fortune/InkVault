//! dtj 本地配置：记录上次使用的保管库路径。
//!
//! 路径本身不是秘密（保管库内容才是），所以明文存放在 XDG 配置目录：
//! `$XDG_CONFIG_HOME/dtj/config.json`，默认 `~/.config/dtj/config.json`。
//! GUI 与 CLI 的「默认保管库」都读这里。

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::VaultError;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_vault: Option<String>,
}

pub fn config_path() -> PathBuf {
    let base = match std::env::var("XDG_CONFIG_HOME") {
        Ok(v) if !v.is_empty() => PathBuf::from(v),
        _ => {
            let home = std::env::var("HOME").unwrap_or_default();
            if home.is_empty() {
                return PathBuf::from("dtj-config.json");
            }
            PathBuf::from(home).join(".config")
        }
    };
    base.join("dtj").join("config.json")
}

pub fn load() -> Config {
    fs::read(config_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn last_vault() -> Option<String> {
    load().last_vault
}

pub fn save_last_vault(path: &std::path::Path) -> Result<(), VaultError> {
    let p = config_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    let cfg = Config { last_vault: Some(path.display().to_string()) };
    fs::write(&p, serde_json::to_vec_pretty(&cfg)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_with_xdg_override() {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        assert_eq!(last_vault(), None);
        save_last_vault(std::path::Path::new("/tmp/xxx.dtj")).unwrap();
        assert_eq!(last_vault().as_deref(), Some("/tmp/xxx.dtj"));
        // 落盘位置符合 XDG 约定
        assert!(dir.path().join("dtj/config.json").exists());
        std::env::remove_var("XDG_CONFIG_HOME");
    }
}
