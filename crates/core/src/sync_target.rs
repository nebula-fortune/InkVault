//! 同步目标：墨匣把同步包放进一个「哑存储」目录——只能列目录、读写小文件，所有逻辑都在本地
//! （和 Joplin 的同步目标是同一个思路）。文件系统目录（本机文件夹、NAS 挂载、OneDrive/Dropbox
//! 桌面客户端的同步文件夹、Syncthing）和 WebDAV（Nextcloud、坚果云等）对同步逻辑来说是同一回事。
//!
//! 目录里只有同步包文件：`sync-<毫秒时间戳>-<设备名>.dtjsync`，按时间追加。

use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::VaultError;

pub const BUNDLE_EXT: &str = ".dtjsync";
const TIMEOUT: Duration = Duration::from_secs(30);

/// 目标配置（JSON 存在保管库 meta 表里；WebDAV 密码受主密码保护）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum TargetConfig {
    Filesystem {
        path: PathBuf,
    },
    Webdav {
        url: String,
        #[serde(default)]
        user: String,
        #[serde(default)]
        password: String,
    },
}

impl TargetConfig {
    /// 基本校验 + 规范化（URL 补末尾斜杠、去空白）
    pub fn normalized(&self) -> Result<TargetConfig, VaultError> {
        match self {
            TargetConfig::Filesystem { path } => {
                let p = path.as_os_str().to_string_lossy().trim().to_string();
                if p.is_empty() {
                    return Err(VaultError::Other("同步目标文件夹不能为空".into()));
                }
                Ok(TargetConfig::Filesystem { path: PathBuf::from(p) })
            }
            TargetConfig::Webdav { url, user, password } => {
                let u = url.trim().trim_end_matches('/').to_string();
                if !(u.starts_with("https://") || u.starts_with("http://")) {
                    return Err(VaultError::Other("WebDAV 地址必须以 http:// 或 https:// 开头".into()));
                }
                Ok(TargetConfig::Webdav { url: u, user: user.trim().to_string(), password: password.clone() })
            }
        }
    }

    /// 给人看的描述（不含密码）
    pub fn describe(&self) -> String {
        match self {
            TargetConfig::Filesystem { path } => format!("文件夹 {}", path.display()),
            TargetConfig::Webdav { url, user, .. } => {
                if user.is_empty() { format!("WebDAV {}", url) } else { format!("WebDAV {}（用户 {}）", url, user) }
            }
        }
    }
}

/// 哑存储目录：所有同步逻辑只依赖这几个操作
pub trait Target: Send + Sync {
    /// 确保目录存在（文件系统：创建；WebDAV：MKCOL，已存在则忽略）
    fn ensure_dir(&self) -> Result<(), VaultError>;
    /// 目录里的同步包文件名（未排序；只含安全的文件名）
    fn list(&self) -> Result<Vec<String>, VaultError>;
    /// 目录下的子目录名（新设备克隆时用来找 inkvault-<id>）
    fn list_dirs(&self) -> Result<Vec<String>, VaultError>;
    fn get(&self, name: &str) -> Result<Vec<u8>, VaultError>;
    fn put(&self, name: &str, data: &[u8]) -> Result<(), VaultError>;
    fn delete(&self, name: &str) -> Result<(), VaultError>;
}

/// 目标根目录下的保管库子目录名：同一个目标可以服务多个保管库，互不混淆
pub fn vault_dir_name(vault_id: &str) -> String {
    format!("inkvault-{}", vault_id)
}

/// 按配置打开目标根目录本身（测试连接、列根目录用）
pub fn open_root(cfg: &TargetConfig) -> Result<Box<dyn Target>, VaultError> {
    let cfg = cfg.normalized()?;
    Ok(match cfg {
        TargetConfig::Filesystem { path } => Box::new(FilesystemTarget { dir: path }),
        TargetConfig::Webdav { url, user, password } => {
            Box::new(WebDavTarget::new(format!("{}/", url), user, password))
        }
    })
}

/// 按配置打开某个保管库在目标上的子目录
pub fn open_vault_dir(cfg: &TargetConfig, vault_id: &str) -> Result<Box<dyn Target>, VaultError> {
    let cfg = cfg.normalized()?;
    let sub = vault_dir_name(vault_id);
    Ok(match cfg {
        TargetConfig::Filesystem { path } => Box::new(FilesystemTarget { dir: path.join(&sub) }),
        TargetConfig::Webdav { url, user, password } => {
            Box::new(WebDavTarget::new(format!("{}/{}/", url, sub), user, password))
        }
    })
}

/// 测试连接：确保根目录存在并能列目录。返回根目录下现有的同步包数。
pub fn test_connection(cfg: &TargetConfig) -> Result<usize, VaultError> {
    let t = open_root(cfg)?;
    t.ensure_dir()?;
    Ok(t.list()?.len())
}

/// 文件名是否是同步包（Syncthing 之类的冲突副本名里也带 .dtjsync，同样当作一个版本）
pub fn is_bundle_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.contains('\\')
        && name != "."
        && name != ".."
        && name.contains(BUNDLE_EXT)
        && !name.contains(".part-")
}

/// 同步包的合并顺序：按文件名里的时间戳从旧到新；看不出时间戳的排最后
pub fn sort_bundles(names: &mut [String]) {
    names.sort_by_key(|n| match bundle_timestamp(n) {
        Some(ts) => (0u8, ts, n.clone()),
        None => (1u8, 0i64, n.clone()),
    });
}

/// 从 `sync-<毫秒>-…` 里取时间戳
pub fn bundle_timestamp(name: &str) -> Option<i64> {
    let rest = name.strip_prefix("sync-")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

// ---------------------------------------------------------------- 文件系统

struct FilesystemTarget {
    dir: PathBuf,
}

impl Target for FilesystemTarget {
    fn ensure_dir(&self) -> Result<(), VaultError> {
        fs::create_dir_all(&self.dir)?;
        Ok(())
    }

    fn list(&self) -> Result<Vec<String>, VaultError> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_file() && is_bundle_name(&name) {
                out.push(name);
            }
        }
        Ok(out)
    }

    fn list_dirs(&self) -> Result<Vec<String>, VaultError> {
        let mut out = Vec::new();
        if !self.dir.exists() {
            return Ok(out);
        }
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_dir() && !name.starts_with('.') {
                out.push(name);
            }
        }
        Ok(out)
    }

    fn get(&self, name: &str) -> Result<Vec<u8>, VaultError> {
        if !is_bundle_name(name) {
            return Err(VaultError::Other(format!("非法的同步包文件名: {}", name)));
        }
        fs::read(self.dir.join(name)).map_err(|e| VaultError::Other(format!("读取同步包失败 {}: {}", name, e)))
    }

    fn put(&self, name: &str, data: &[u8]) -> Result<(), VaultError> {
        if !is_bundle_name(name) {
            return Err(VaultError::Other(format!("非法的同步包文件名: {}", name)));
        }
        self.ensure_dir()?;
        // 先写临时文件再改名，别的设备不会读到写了一半的包
        let tmp = self.dir.join(format!(".{}.part-{}", name, std::process::id()));
        fs::write(&tmp, data)?;
        if let Err(e) = fs::rename(&tmp, self.dir.join(name)) {
            let _ = fs::remove_file(&tmp);
            return Err(VaultError::Other(format!("写入同步包失败 {}: {}", name, e)));
        }
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), VaultError> {
        if !is_bundle_name(name) {
            return Err(VaultError::Other(format!("非法的同步包文件名: {}", name)));
        }
        match fs::remove_file(self.dir.join(name)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(VaultError::Other(format!("删除同步包失败 {}: {}", name, e))),
        }
    }
}

// ---------------------------------------------------------------- WebDAV

struct WebDavTarget {
    /// 目录 URL，以 / 结尾
    base: String,
    user: String,
    password: String,
    /// 连接池：一次同步里的多个请求复用连接
    agent: ureq::Agent,
}

impl WebDavTarget {
    fn new(base: String, user: String, password: String) -> WebDavTarget {
        WebDavTarget {
            base,
            user,
            password,
            agent: ureq::AgentBuilder::new().timeout(TIMEOUT).build(),
        }
    }

    fn request(&self, method: &str, url: &str) -> ureq::Request {
        let mut r = self.agent.request(method, url);
        if !self.user.is_empty() {
            r = r.set("Authorization", &format!("Basic {}", crate::crypto::encode_b64(format!("{}:{}", self.user, self.password).as_bytes())));
        }
        r
    }

    fn url_for(&self, name: &str) -> String {
        format!("{}{}", self.base, percent_encode(name))
    }

    /// 本目录自己的名字（URL 最后一段），列目录时要把它自己排除
    fn dir_name(&self) -> &str {
        let trimmed = self.base.trim_end_matches('/');
        trimmed.rsplit_once('/').map(|(_, last)| last).unwrap_or(trimmed)
    }

    /// PROPFIND Depth:1 → 目录下的条目 (名字, 是否目录)
    fn propfind(&self) -> Result<Vec<(String, bool)>, VaultError> {
        let body = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/></d:prop></d:propfind>"#;
        let resp = self
            .request("PROPFIND", &self.base)
            .set("Depth", "1")
            .set("Content-Type", "application/xml; charset=utf-8")
            .send_string(body)
            .map_err(|e| http_error("列出 WebDAV 目录失败", e))?;
        let mut text = String::new();
        resp.into_reader()
            .take(8 * 1024 * 1024)
            .read_to_string(&mut text)
            .map_err(|e| VaultError::Other(format!("读取 WebDAV 目录列表失败: {}", e)))?;
        let own = self.dir_name().to_string();
        Ok(parse_propfind_entries(&text).into_iter().filter(|(n, _)| !n.is_empty() && *n != own).collect())
    }
}

/// 把 HTTP 状态码/传输错误翻译成能看懂的提示
fn http_error(what: &str, e: ureq::Error) -> VaultError {
    match e {
        ureq::Error::Status(code, _) => {
            let hint = match code {
                401 => "认证失败（检查用户名和应用密码；Nextcloud 需用「应用密码」而不是登录密码）",
                403 => "服务器拒绝访问（检查该目录的权限）",
                404 => "目录不存在（检查地址里的路径）",
                405 => "服务器不支持这个操作（确认地址指向 WebDAV 目录）",
                409 => "上级目录不存在（先在服务器上建好上级目录）",
                507 => "服务器空间不足",
                _ if code >= 500 => "服务器内部错误",
                _ => "请求被拒绝",
            };
            VaultError::Other(format!("{}：HTTP {}，{}", what, code, hint))
        }
        other => VaultError::Other(format!("{}：无法连接服务器（{}）", what, other)),
    }
}

impl Target for WebDavTarget {
    fn ensure_dir(&self) -> Result<(), VaultError> {
        // MKCOL 对已存在的目录多半回 405，少数回 2xx，都算成功
        let url = self.base.trim_end_matches('/');
        match self.request("MKCOL", url).call() {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(405, _)) | Err(ureq::Error::Status(301, _)) | Err(ureq::Error::Status(302, _)) => Ok(()),
            Err(e) => Err(http_error("创建 WebDAV 目录失败", e)),
        }
    }

    fn list(&self) -> Result<Vec<String>, VaultError> {
        Ok(self.propfind()?.into_iter().filter(|(n, is_dir)| !*is_dir && is_bundle_name(n)).map(|(n, _)| n).collect())
    }

    fn list_dirs(&self) -> Result<Vec<String>, VaultError> {
        Ok(self.propfind()?.into_iter().filter(|(_, is_dir)| *is_dir).map(|(n, _)| n).collect())
    }

    fn get(&self, name: &str) -> Result<Vec<u8>, VaultError> {
        if !is_bundle_name(name) {
            return Err(VaultError::Other(format!("非法的同步包文件名: {}", name)));
        }
        let resp = self.request("GET", &self.url_for(name)).call().map_err(|e| http_error(&format!("下载同步包失败 {}", name), e))?;
        let mut buf = Vec::new();
        resp.into_reader()
            .take(1024 * 1024 * 1024)
            .read_to_end(&mut buf)
            .map_err(|e| VaultError::Other(format!("下载同步包失败 {}: {}", name, e)))?;
        Ok(buf)
    }

    fn put(&self, name: &str, data: &[u8]) -> Result<(), VaultError> {
        if !is_bundle_name(name) {
            return Err(VaultError::Other(format!("非法的同步包文件名: {}", name)));
        }
        self.request("PUT", &self.url_for(name))
            .set("Content-Type", "application/octet-stream")
            .send_bytes(data)
            .map_err(|e| http_error(&format!("上传同步包失败 {}", name), e))?;
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), VaultError> {
        if !is_bundle_name(name) {
            return Err(VaultError::Other(format!("非法的同步包文件名: {}", name)));
        }
        match self.request("DELETE", &self.url_for(name)).call() {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(404, _)) => Ok(()),
            Err(e) => Err(http_error(&format!("删除同步包失败 {}", name), e)),
        }
    }
}

/// 从 PROPFIND 的 207 Multi-Status 响应里取出所有条目 (名字, 是否目录)。
/// 名字是 href 的最后一段（已做百分号解码）；href 以 / 结尾的是目录。
/// 各家服务器的前缀写法不一（D: / d: / 无前缀），href 可能是完整 URL 也可能是绝对路径。
pub fn parse_propfind_entries(xml: &str) -> Vec<(String, bool)> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"<(?:[A-Za-z0-9_]+:)?href[^>]*>([^<]+)<").expect("合法的正则"));
    let mut out = Vec::new();
    for cap in re.captures_iter(xml) {
        let href = cap[1].trim();
        let is_dir = href.ends_with('/');
        let href = href.trim_end_matches('/');
        let name = match href.rsplit_once('/') {
            Some((_, last)) => last,
            None => href,
        };
        if !name.is_empty() {
            out.push((percent_decode(name), is_dir));
        }
    }
    out
}

/// 只要文件名（不要目录标记）
pub fn parse_propfind_hrefs(xml: &str) -> Vec<String> {
    parse_propfind_entries(xml).into_iter().map(|(n, _)| n).collect()
}

/// %XX 解码（UTF-8，解不出合法字符的按替换字符处理；坏的转义原样保留）
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 文件名里需要转义的字符做百分号编码（只保留 URL 安全字符）
pub fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn propfind_hrefs_in_all_shapes() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:D="FOO:">
 <d:response><D:href>https://host/remote.php/dav/files/me/inkvault-abc/</D:href></d:response>
 <d:response><d:href>/remote.php/dav/files/me/inkvault-abc/sync-1700000000000-pc.dtjsync</d:href></d:response>
 <d:response><href>https://host/remote.php/dav/files/me/inkvault-abc/sync-1700000000001-%E6%89%8B%E6%9C%BA.dtjsync</href></d:response>
</d:multistatus>"#;
        let names = parse_propfind_hrefs(xml);
        assert_eq!(names, vec!["inkvault-abc", "sync-1700000000000-pc.dtjsync", "sync-1700000000001-手机.dtjsync"]);
    }

    /// WsgiDAV 4.4（真实服务器，用 ns0: 前缀、response 里带一大段 propstat）返回的样子
    #[test]
    fn propfind_hrefs_wsgidav_shape() {
        let xml = r#"<?xml version="1.0" encoding="utf-8" ?>
<ns0:multistatus xmlns:ns0="DAV:"><ns0:response><ns0:href>/dav/inkvault-abc/</ns0:href><ns0:propstat><ns0:prop><ns0:resourcetype><ns0:collection /></ns0:resourcetype><ns0:creationdate>2026-12-29T11:55:29Z</ns0:creationdate><ns0:quota-used-bytes>42577920</ns0:quota-used-bytes><ns0:getlastmodified>Tue, 29 Dec 2026 11:55:29 GMT</ns0:getlastmodified><ns0:displayname>dav-root</ns0:displayname></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat></ns0:response><ns0:response><ns0:href>/dav/inkvault-abc/sync-1798545737421-phone-e326.dtjsync</ns0:href><ns0:propstat><ns0:prop><ns0:resourcetype /><ns0:getcontentlength>115002</ns0:getcontentlength></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat><ns0:propstat><ns0:prop><ns0:quota-available-bytes /></ns0:prop><ns0:status>HTTP/1.1 404 Not Found</ns0:status></ns0:propstat></ns0:response></ns0:multistatus>"#;
        let names = parse_propfind_hrefs(xml);
        assert_eq!(names, vec!["inkvault-abc", "sync-1798545737421-phone-e326.dtjsync"]);
    }

    #[test]
    fn propfind_entries_mark_dirs() {
        let xml = r#"<D:multistatus xmlns:D="DAV:">
 <D:response><D:href>/dav/inkvault-abc/</D:href></D:response>
 <D:response><D:href>/dav/inkvault-abc/sync-1-pc.dtjsync</D:href></D:response>
 <D:response><D:href>/dav/inkvault-abc/sub/</D:href></D:response>
</D:multistatus>"#;
        assert_eq!(
            parse_propfind_entries(xml),
            vec![("inkvault-abc".to_string(), true), ("sync-1-pc.dtjsync".to_string(), false), ("sub".to_string(), true)]
        );
    }

    #[test]
    fn bundle_name_filter_and_order() {
        assert!(is_bundle_name("sync-1700000000000-pc.dtjsync"));
        assert!(is_bundle_name("sync-1700000000000-pc.dtjsync.sync-conflict-20261229-120000-ABCDEFG")); // Syncthing 冲突副本
        assert!(!is_bundle_name(".sync-1-pc.dtjsync.part-123")); // 写了一半的临时文件
        assert!(!is_bundle_name("../evil.dtjsync"));
        assert!(!is_bundle_name("notes.md"));
        assert_eq!(bundle_timestamp("sync-1700000000000-pc.dtjsync"), Some(1_700_000_000_000));
        assert_eq!(bundle_timestamp("whatever.dtjsync"), None);
        let mut names = vec!["sync-20-b.dtjsync".to_string(), "zz.dtjsync".to_string(), "sync-10-a.dtjsync".to_string()];
        sort_bundles(&mut names);
        assert_eq!(names, vec!["sync-10-a.dtjsync", "sync-20-b.dtjsync", "zz.dtjsync"]);
    }

    #[test]
    fn percent_roundtrip() {
        assert_eq!(percent_decode("%E6%89%8B%E6%9C%BA.dtjsync"), "手机.dtjsync");
        assert_eq!(percent_decode("a%2Gb"), "a%2Gb"); // 坏的转义原样保留
        assert_eq!(percent_encode("手机 a.dtjsync"), "%E6%89%8B%E6%9C%BA%20a.dtjsync");
        assert_eq!(percent_decode(&percent_encode("sync-1-笔记本.dtjsync")), "sync-1-笔记本.dtjsync");
    }

    #[test]
    fn filesystem_target_roundtrip() {
        let dir = tempfile::TempDir::new().unwrap();
        let t = FilesystemTarget { dir: dir.path().join("nested") };
        t.ensure_dir().unwrap();
        assert!(t.list().unwrap().is_empty());
        t.put("sync-1-a.dtjsync", b"hello").unwrap();
        t.put("sync-2-b.dtjsync", b"world").unwrap();
        let mut names = t.list().unwrap();
        sort_bundles(&mut names);
        assert_eq!(names, vec!["sync-1-a.dtjsync", "sync-2-b.dtjsync"]);
        assert_eq!(t.get("sync-2-b.dtjsync").unwrap(), b"world");
        assert!(t.get("../x.dtjsync").is_err());
        t.delete("sync-1-a.dtjsync").unwrap();
        t.delete("sync-1-a.dtjsync").unwrap(); // 已不存在也算成功
        assert_eq!(t.list().unwrap(), vec!["sync-2-b.dtjsync"]);
        fs::create_dir(t.dir.join("inkvault-x")).unwrap();
        fs::create_dir(t.dir.join(".hidden")).unwrap();
        assert_eq!(t.list_dirs().unwrap(), vec!["inkvault-x"]);
    }

    #[test]
    fn config_normalize_and_describe() {
        let fs = TargetConfig::Filesystem { path: PathBuf::from("  /tmp/sync dir ") };
        let fs = fs.normalized().unwrap();
        assert_eq!(fs.describe(), "文件夹 /tmp/sync dir");
        assert!(TargetConfig::Filesystem { path: PathBuf::from("  ") }.normalized().is_err());

        let wd = TargetConfig::Webdav { url: " https://example.com/dav/ ".into(), user: " me ".into(), password: "SECRET-PW-9f3".into() };
        let wd = wd.normalized().unwrap();
        assert_eq!(wd.describe(), "WebDAV https://example.com/dav（用户 me）");
        assert!(!wd.describe().contains("SECRET-PW-9f3"), "描述里不能带密码");
        assert!(TargetConfig::Webdav { url: "ftp://x".into(), user: String::new(), password: String::new() }.normalized().is_err());

        // JSON 往返（存在 meta 表里的形式）
        let json = serde_json::to_string(&wd).unwrap();
        let back: TargetConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, wd);
    }
}
