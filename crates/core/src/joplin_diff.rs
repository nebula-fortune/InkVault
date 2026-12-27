//! Joplin 修订 diff 的解析与回放。
//!
//! Joplin 用 diff-match-patch 存修订：新式补丁是 JSON 数组
//! `[{"diffs": [[0,"相同"],[-1,"删除"],[1,"插入"]], "start1": n, ...}]`，
//! 旧式补丁是 GNU diff 文本（`@@` 开头）。修订链从空串开始，
//! 每条补丁都在与回放链完全相同的文本上生成，因此可以精确应用，
//! 无需 DMP 的模糊匹配。位置按 UTF-16 码元计算（与 JS 实现一致）。

use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct RawPatch {
    diffs: Vec<(i8, String)>,
    #[serde(default)]
    start1: i64,
    #[serde(default)]
    start2: i64,
}

pub struct DmpPatch {
    start1: usize,
    start2: usize,
    diffs: Vec<(i8, String)>,
}

pub enum BodyPatch {
    /// 空补丁（'' 或 '[]'）：状态不变
    Empty,
    /// 旧式 GNU diff 或无法解析的补丁：跳过该条
    Legacy,
    New(Vec<DmpPatch>),
}

pub fn parse_body_patch(patch: &str) -> BodyPatch {
    let t = patch.trim();
    if t.is_empty() || t == "[]" {
        return BodyPatch::Empty;
    }
    if t.starts_with("@@") {
        return BodyPatch::Legacy;
    }
    match serde_json::from_str::<Vec<RawPatch>>(t) {
        Ok(raws) => BodyPatch::New(
            raws.into_iter()
                .map(|r| DmpPatch {
                    start1: r.start1.max(0) as usize,
                    start2: r.start2.max(0) as usize,
                    diffs: r.diffs,
                })
                .collect(),
        ),
        Err(_) => BodyPatch::Legacy,
    }
}

/// 精确应用一组补丁到 UTF-16 码元序列
fn apply_patches(text: &[u16], patches: &[DmpPatch]) -> Result<Vec<u16>, String> {
    let mut out: Vec<u16> = Vec::with_capacity(text.len());
    let mut pos: usize = 0;
    for p in patches {
        if p.start1 > text.len() {
            return Err(format!("start1 {} 超出文本长度 {}", p.start1, text.len()));
        }
        if p.start1 < pos {
            return Err("补丁位置回退（链不完整）".into());
        }
        out.extend_from_slice(&text[pos..p.start1]);
        let mut i = p.start1;
        for (op, s) in &p.diffs {
            let s16: Vec<u16> = s.encode_utf16().collect();
            let end = i + s16.len();
            match *op {
                0 | -1 => {
                    if end > text.len() || text[i..end] != s16[..] {
                        return Err(format!("补丁与文本不一致 @{}", i));
                    }
                    if *op == 0 {
                        out.extend_from_slice(&s16);
                    }
                    i = end;
                }
                1 => out.extend_from_slice(&s16),
                other => return Err(format!("未知操作码 {}", other)),
            }
        }
        pos = i;
    }
    out.extend_from_slice(&text[pos..]);
    Ok(out)
}

/// 应用一条 body_diff。Ok(true) = 已应用；Ok(false) = 空补丁无变化；Err = 旧式/损坏补丁
pub fn apply_body_patch(text_u16: &mut Vec<u16>, patch: &str) -> Result<bool, String> {
    match parse_body_patch(patch) {
        BodyPatch::Empty => Ok(false),
        BodyPatch::Legacy => Err("旧式（@@）补丁不支持精确回放".into()),
        BodyPatch::New(ps) => {
            let new = apply_patches(text_u16, &ps)?;
            *text_u16 = new;
            Ok(true)
        }
    }
}

/// 反向应用：给定补丁的**结果文本**（新状态），重建补丁的前置状态（旧状态）。
/// 逐补丁以 start2（新文本坐标）走：间隙原样保留、相同段校验并保留、
/// 插入段校验后剔除、删除段校验位置后重新插回。
/// 每一步都严格校验——反向回放不会产生猜测内容。
fn apply_patches_backward(text2: &[u16], patches: &[DmpPatch]) -> Result<Vec<u16>, String> {
    let mut out: Vec<u16> = Vec::with_capacity(text2.len());
    let mut pos: usize = 0;
    for (si, p) in patches.iter().enumerate() {
        if p.start2 > text2.len() {
            return Err(format!("start2 {} 超出文本长度 {}", p.start2, text2.len()));
        }
        if p.start2 < pos {
            return Err(format!("补丁位置回退 @patch {}", si));
        }
        out.extend_from_slice(&text2[pos..p.start2]);
        let mut i = p.start2;
        for (op, s) in &p.diffs {
            let s16: Vec<u16> = s.encode_utf16().collect();
            let end = i + s16.len();
            match *op {
                // 相同段与插入段都必须真实存在于新文本
                0 | 1 => {
                    if end > text2.len() || text2[i..end] != s16[..] {
                        return Err(format!("新文本与补丁不一致 @{}", i));
                    }
                    if *op == 0 {
                        out.extend_from_slice(&s16);
                    }
                    i = end;
                }
                // 删除段：重新插回旧文本
                -1 => out.extend_from_slice(&s16),
                other => return Err(format!("未知操作码 {}", other)),
            }
        }
        pos = i;
    }
    out.extend_from_slice(&text2[pos..]);
    Ok(out)
}

/// 反向应用一条 body_diff。Ok(true) = 已应用；Ok(false) = 空补丁无变化；Err = 旧式/损坏补丁
pub fn apply_body_patch_backward(text2_u16: &mut Vec<u16>, patch: &str) -> Result<bool, String> {
    match parse_body_patch(patch) {
        BodyPatch::Empty => Ok(false),
        BodyPatch::Legacy => Err("旧式（@@）补丁不支持精确回放".into()),
        BodyPatch::New(ps) => {
            let old = apply_patches_backward(text2_u16, &ps)?;
            *text2_u16 = old;
            Ok(true)
        }
    }
}

/// 按 parent_id 链排序修订（与 Joplin mergeDiffs 的重建顺序一致）。
/// 恰好一个根且链上无分叉时返回 Some（沿链顺序）；否则 None（调用方回退到时间排序）。
/// 时间排序无法处理同毫秒修订，Joplin 源码也明确依赖 parent_id 处理这种情况。
pub fn order_by_parent_chain<T>(revs: Vec<(String, String, T)>) -> Option<Vec<T>> {
    let n = revs.len();
    let ids: std::collections::HashSet<&str> = revs.iter().map(|r| r.0.as_str()).collect();
    let mut by_parent: std::collections::HashMap<String, Vec<usize>> = std::collections::HashMap::new();
    let mut roots: Vec<usize> = Vec::new();
    for (i, (_, parent, _)) in revs.iter().enumerate() {
        if parent.is_empty() || !ids.contains(parent.as_str()) {
            roots.push(i);
        } else {
            by_parent.entry(parent.clone()).or_default().push(i);
        }
    }
    if roots.len() != 1 {
        return None;
    }
    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut cur = roots[0];
    loop {
        order.push(cur);
        let children = by_parent.get(&revs[cur].0).cloned().unwrap_or_default();
        if children.is_empty() {
            break;
        }
        if children.len() != 1 {
            return None;
        }
        cur = children[0];
    }
    if order.len() != n {
        return None;
    }
    let mut slots: Vec<Option<T>> = revs.into_iter().map(|(_, _, t)| Some(t)).collect();
    Some(order.into_iter().filter_map(|i| slots[i].take()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_json(text: &str, patch_json: &str) -> Result<String, String> {
        let mut t: Vec<u16> = text.encode_utf16().collect();
        apply_body_patch(&mut t, patch_json)?;
        String::from_utf16(&t).map_err(|_| "bad utf16".to_string())
    }

    #[test]
    fn empty_and_legacy_detection() {
        assert!(matches!(parse_body_patch(""), BodyPatch::Empty));
        assert!(matches!(parse_body_patch("[]"), BodyPatch::Empty));
        assert!(matches!(parse_body_patch("@@ -0,0 +1,1 @@\n+x"), BodyPatch::Legacy));
        assert!(matches!(parse_body_patch("not json"), BodyPatch::Legacy));
        assert!(matches!(parse_body_patch("[{\"diffs\":[[1,\"a\"]],\"start1\":0}]"), BodyPatch::New(_)));
    }

    #[test]
    fn insert_from_empty() {
        let out = apply_json("", r#"[{"diffs":[[1,"你好世界"]],"start1":0,"start2":0,"length1":0,"length2":4}]"#).unwrap();
        assert_eq!(out, "你好世界");
    }

    #[test]
    fn chained_change() {
        let v1 = "你好世界";
        let v2 = "你好Rust世界";
        let p = r#"[{"diffs":[[0,"你好"],[1,"Rust"],[0,"世界"]],"start1":0,"start2":0}]"#;
        assert_eq!(apply_json(v1, p).unwrap(), v2);
        let p2 = r#"[{"diffs":[[0,"你好"],[-1,"Rust"],[0,"世界"]],"start1":0,"start2":0}]"#;
        assert_eq!(apply_json(v2, p2).unwrap(), v1);
    }

    #[test]
    fn offset_gap_and_multi_patch() {
        // start1 偏移 + 补丁前间隙
        let p = r#"[{"diffs":[[0,"345"],[1,"X"],[0,"678"]],"start1":3}]"#;
        assert_eq!(apply_json("0123456789", p).unwrap(), "012345X6789");
        // 两个补丁连续应用
        let p2 = r#"[{"diffs":[[0,"b"],[1,"Z"]],"start1":1},{"diffs":[[0,"g"],[-1,"h"]],"start1":6}]"#;
        assert_eq!(apply_json("abcdefghij", p2).unwrap(), "abZcdefgij");
    }

    #[test]
    fn utf16_offsets() {
        // 𠀀 是增补平面字符，占 2 个 UTF-16 码元：start1:3 指向 "b"
        let p = r#"[{"diffs":[[0,"b"],[1,"Q"]],"start1":3}]"#;
        assert_eq!(apply_json("𠀀ab", p).unwrap(), "𠀀abQ");
        // 删除位于码元 2 的 "a"
        let p2 = r#"[{"diffs":[[0,"𠀀"],[-1,"a"],[0,"b"]],"start1":0}]"#;
        assert_eq!(apply_json("𠀀ab", p2).unwrap(), "𠀀b");
    }

    #[test]
    fn mismatch_fails() {
        let p = r#"[{"diffs":[[0,"你好"],[0,"世界"]],"start1":0}]"#;
        assert!(apply_json("完全不同", p).is_err());
    }

    #[test]
    fn parent_chain_ordering() {
        // 链：b → c → a（a 是根），输入乱序
        let out = order_by_parent_chain(vec![
            ("c".to_string(), "b".to_string(), 3),
            ("a".to_string(), "".to_string(), 1),
            ("b".to_string(), "a".to_string(), 2),
        ]);
        assert_eq!(out.unwrap(), vec![1, 2, 3]);

        // 多个根 → 回退时间排序
        let out2 = order_by_parent_chain(vec![
            ("a".to_string(), "".to_string(), 1),
            ("b".to_string(), "".to_string(), 2),
        ]);
        assert!(out2.is_none());

        // 分叉 → 回退
        let out3 = order_by_parent_chain(vec![
            ("a".to_string(), "".to_string(), 1),
            ("b".to_string(), "a".to_string(), 2),
            ("c".to_string(), "a".to_string(), 3),
        ]);
        assert!(out3.is_none());
    }

    #[test]
    fn backward_reverses_forward() {
        // 正向打出的补丁，反向应用应精确还原前置状态
        let v1 = "你好世界";
        let v2 = "你好Rust世界";
        let p = r#"[{"diffs":[[0,"你好"],[1,"Rust"],[0,"世界"]],"start1":0,"start2":0}]"#;
        assert_eq!(apply_json(v1, p).unwrap(), v2);
        let mut t: Vec<u16> = v2.encode_utf16().collect();
        apply_body_patch_backward(&mut t, p).unwrap();
        assert_eq!(String::from_utf16(&t).unwrap(), v1);

        // 删除段反向回放：重新插回
        let p2 = r#"[{"diffs":[[0,"你好"],[-1,"Rust"],[0,"世界"]],"start1":0,"start2":0}]"#;
        let mut t: Vec<u16> = v1.encode_utf16().collect();
        apply_body_patch_backward(&mut t, p2).unwrap();
        assert_eq!(String::from_utf16(&t).unwrap(), v2);
    }

    #[test]
    fn backward_with_offset_and_multi_patch() {
        // start2 偏移 + 多补丁（新文本坐标）
        let p = r#"[{"diffs":[[0,"345"],[1,"X"],[0,"678"]],"start1":3,"start2":3}]"#;
        let mut t: Vec<u16> = "012345X6789".encode_utf16().collect();
        apply_body_patch_backward(&mut t, p).unwrap();
        assert_eq!(String::from_utf16(&t).unwrap(), "0123456789");

        let p2 = r#"[{"diffs":[[0,"b"],[1,"Z"]],"start1":1,"start2":1},{"diffs":[[0,"g"],[-1,"h"]],"start1":6,"start2":7}]"#;
        let mut t: Vec<u16> = "abZcdefgij".encode_utf16().collect();
        apply_body_patch_backward(&mut t, p2).unwrap();
        assert_eq!(String::from_utf16(&t).unwrap(), "abcdefghij");
    }

    #[test]
    fn backward_ignores_bogus_start1() {
        // 模拟 Joplin 真实数据的怪癖：start1 已失效但内容与 start2 仍一致。
        // 正向（依赖 start1）失败；反向（依赖 start2）成功。
        let p = r#"[{"diffs":[[0,"aaaa"],[1,"BBBB"]],"start1":10,"start2":0}]"#;
        let mut f: Vec<u16> = "aaaa".encode_utf16().collect();
        assert!(apply_body_patch(&mut f, p).is_err());
        let mut b: Vec<u16> = "aaaaBBBB".encode_utf16().collect();
        assert!(apply_body_patch_backward(&mut b, p).unwrap());
        assert_eq!(String::from_utf16(&b).unwrap(), "aaaa");
    }

    #[test]
    fn backward_mismatch_fails() {
        let p = r#"[{"diffs":[[0,"你好"],[1,"世界"]],"start1":0,"start2":0}]"#;
        let mut t: Vec<u16> = "完全不同".encode_utf16().collect();
        assert!(apply_body_patch_backward(&mut t, p).is_err());
    }
}
