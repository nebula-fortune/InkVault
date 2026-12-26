use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use regex::Regex;

use crate::error::VaultError;
use crate::model::ExportReport;
use crate::vault::Vault;

pub struct ExportOptions {
    pub force: bool,
    pub write_attachments: bool,
}

/// 路径段清洗：替换文件系统不友好字符，拒绝 ".." 等目录穿越
pub fn sanitize_segment(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '\0' => '_',
            _ => c,
        })
        .collect();
    let s = s.trim().to_string();
    if s.is_empty() || s == "." || s == ".." {
        "_".to_string()
    } else {
        s
    }
}

fn md_target(t: &str) -> String {
    if t.contains(' ') || t.contains('(') || t.contains(')') {
        format!("<{}>", t)
    } else {
        t.to_string()
    }
}

pub fn export(vault: &Vault, out_dir: &Path, opts: &ExportOptions) -> Result<ExportReport, VaultError> {
    if out_dir.exists() && !opts.force {
        return Err(VaultError::Other(format!(
            "目录已存在: {}（加 --force 覆盖）",
            out_dir.display()
        )));
    }
    fs::create_dir_all(out_dir)?;
    let mut report = ExportReport::default();
    let conn = vault.conn();

    // 附件文件名分配（全局去重）
    let mut res_file: HashMap<String, String> = HashMap::new();
    let mut res_hash: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, blob_hash, COALESCE(filename, ''), COALESCE(file_extension, '') FROM resources_meta")?;
        let mut rows = stmt.query([])?;
        let mut used: HashSet<String> = HashSet::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let hash: String = row.get(1)?;
            let filename: String = row.get(2)?;
            let ext: String = row.get(3)?;
            let mut fname = if filename.trim().is_empty() {
                if ext.is_empty() {
                    id.clone()
                } else {
                    format!("{}.{}", id, ext)
                }
            } else {
                filename
            };
            fname = fname.chars().map(|c| match c { '/' | '\\' => '_', _ => c }).collect();
            let base = fname.clone();
            let mut i = 2;
            while used.contains(&fname) {
                let (stem, e) = match base.rsplit_once('.') {
                    Some((s, e)) if !s.is_empty() && !e.is_empty() => (s.to_string(), format!(".{}", e)),
                    _ => (base.clone(), String::new()),
                };
                fname = format!("{} ({}){}", stem, i, e);
                i += 1;
            }
            used.insert(fname.clone());
            res_file.insert(id.clone(), fname);
            res_hash.insert(id.clone(), hash);
        }
    }

    if opts.write_attachments && !res_file.is_empty() {
        fs::create_dir_all(out_dir.join("attachments"))?;
        for (id, fname) in &res_file {
            let hash = &res_hash[id];
            let data: Vec<u8> = conn.query_row("SELECT data FROM blobs WHERE hash = ?1", [hash], |r| r.get(0))?;
            fs::write(out_dir.join("attachments").join(fname), data)?;
            report.attachments += 1;
        }
    }

    // 笔记正文：Joplin 内部链接改写（标题表同时按 vault id 和 Joplin 原始 id 建键）
    let re = Regex::new(r"\[([^\]]*)\]\(:/([0-9a-fA-F]{32})\)").map_err(|e| VaultError::Other(e.to_string()))?;
    let mut titles: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, COALESCE(imported_from, ''), title FROM notes")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let imported_from: String = row.get(1)?;
            let title: String = row.get(2)?;
            titles.insert(id.clone(), title.clone());
            if !imported_from.is_empty() {
                titles.insert(imported_from, title);
            }
        }
    }
    let mut stmt = conn.prepare("SELECT path, body FROM notes WHERE trashed = 0 ORDER BY path")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let path: String = row.get(0)?;
        let body: String = row.get(1)?;
        let body2 = rewrite_links(&body, &re, &res_file, &titles);
        let fp = out_dir.join(&path);
        if let Some(parent) = fp.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(fp, body2)?;
        report.notes += 1;
    }
    Ok(report)
}

fn rewrite_links(
    body: &str,
    re: &Regex,
    res_file: &HashMap<String, String>,
    titles: &HashMap<String, String>,
) -> String {
    re.replace_all(body, |caps: &regex::Captures| {
        let text = caps[1].to_string();
        let id = caps[2].to_lowercase();
        if let Some(fname) = res_file.get(&id) {
            return format!("[{}]({})", text, md_target(&format!("attachments/{}", fname)));
        }
        if let Some(title) = titles.get(&id) {
            let t: String = title.chars().filter(|c| *c != '[' && *c != ']').collect();
            return format!("[[{}]]", t);
        }
        caps[0].to_string()
    })
    .into_owned()
}
