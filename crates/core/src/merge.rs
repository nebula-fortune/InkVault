//! 三路文本合并（git 的做法）：以共同基点为准，把两边的修改叠加到一起。
//! 两边改的不是同一处 → 自动合并成一个新版本；改了同一处 → 用冲突标记把双方
//! 都保留下来，由用户手动处理（和 git 一样，不替用户猜）。
//!
//! Joplin 导入和设备间同步共用这里的 [`reconcile`]：基点 = 对方在上一次对账时的正文，
//! 于是「谁改了什么」看内容就知道，不看时间。

use diffy::{ConflictStyle, MergeOptions};

/// 对账的结论
#[derive(Debug)]
pub enum Outcome {
    /// 对方（theirs）的正文没变（或两边已经相同）：本地不动
    Unchanged,
    /// 本地没改：直接采用对方的版本
    TakeTheirs,
    /// 两边都改了：把对方的改动叠加到本地版本上的合并结果
    Merged { body: String, conflicted: bool },
}

/// 以 base 为共同基点对账 ours（本地现行）与 theirs（对方现行）。
/// 基点未知（极旧数据）时才退回按时间取舍，输家正文由调用方存为版本。
pub fn reconcile(
    base: Option<&str>,
    ours: &str,
    theirs: &str,
    ours_time: i64,
    theirs_time: i64,
    ours_label: &str,
    theirs_label: &str,
) -> Outcome {
    reconcile_impl(base, ours, theirs, ours_time, theirs_time, ours_label, theirs_label, false)
}

/// 设备间同步用的 [`reconcile`]：冲突标记里的两边按固定顺序排（`ours_first` = false 时对方在前），
/// 于是两台设备各自合并同一个冲突得到逐字相同的结果。否则各自推送的带标记正文会在
/// 下一轮互当成新修改，套出一层又一层的标记、来回翻转。标签用设备名，顺序由调用方定。
#[allow(clippy::too_many_arguments)] // 两边各是正文、时间、标签三个参数
pub fn reconcile_symmetric(
    base: Option<&str>,
    ours: &str,
    theirs: &str,
    ours_time: i64,
    theirs_time: i64,
    ours_label: &str,
    theirs_label: &str,
    ours_first: bool,
) -> Outcome {
    reconcile_impl(base, ours, theirs, ours_time, theirs_time, ours_label, theirs_label, !ours_first)
}

#[allow(clippy::too_many_arguments)]
fn reconcile_impl(
    base: Option<&str>,
    ours: &str,
    theirs: &str,
    ours_time: i64,
    theirs_time: i64,
    ours_label: &str,
    theirs_label: &str,
    swap: bool,
) -> Outcome {
    if ours == theirs {
        return Outcome::Unchanged;
    }
    match base {
        Some(b) if b == theirs => Outcome::Unchanged,
        Some(b) if b == ours => Outcome::TakeTheirs,
        Some(b) => {
            let (body, conflicted) = if swap {
                three_way(b, theirs, ours, theirs_label, ours_label)
            } else {
                three_way(b, ours, theirs, ours_label, theirs_label)
            };
            // 对方的改动本地早就有了：合并结果与本地现行相同
            if body == ours { Outcome::Unchanged } else { Outcome::Merged { body, conflicted } }
        }
        None if theirs_time > ours_time => Outcome::TakeTheirs,
        None => Outcome::Unchanged,
    }
}

/// 三路合并：base 是双方共同的起点，ours 是本地的现行版本，theirs 是另一边的现行版本。
/// 返回 (合并结果, 是否有冲突)。冲突处的标记形如：
/// `<<<<<<< <ours_label>` … `=======` … `>>>>>>> <theirs_label>`。
///
/// 笔记正文通常末尾没有换行符，按行 diff 时最后一行会变成「不完整行」：只是末尾
/// 换行符不同也会被当成改动，冲突标记还会粘在正文上。所以合并前给三份文本都补上
/// 末尾换行，合并后再按 ours 的习惯还原（末尾换行符不视为内容差异）。
pub fn three_way(base: &str, ours: &str, theirs: &str, ours_label: &str, theirs_label: &str) -> (String, bool) {
    let mut opts = MergeOptions::new();
    // git 默认的 merge 风格（只列双方，不列基点）
    opts.set_conflict_style(ConflictStyle::Merge);
    let result = opts.merge(&final_newline(base), &final_newline(ours), &final_newline(theirs));
    let mut text = match result {
        Ok(merged) => (merged, false),
        Err(conflicted) => (relabel_markers(&conflicted, ours_label, theirs_label), true),
    };
    if !ours.ends_with('\n') {
        text.0.truncate(text.0.trim_end_matches('\n').len());
    }
    text
}

/// 末尾没有换行符就补一个
fn final_newline(s: &str) -> String {
    if s.ends_with('\n') { s.to_string() } else { format!("{}\n", s) }
}

/// diffy 的冲突标记标签固定是 ours/theirs，换成对用户有意义的名字。
/// 只改整行恰好是标记的行，正文里长得像标记的其他内容不动。
fn relabel_markers(text: &str, ours_label: &str, theirs_label: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| {
            let (body, nl) = match line.strip_suffix('\n') {
                Some(b) => (b, "\n"),
                None => (line, ""),
            };
            match body {
                "<<<<<<< ours" => format!("<<<<<<< {}{}", ours_label, nl),
                ">>>>>>> theirs" => format!(">>>>>>> {}{}", theirs_label, nl),
                other => format!("{}{}", other, nl),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "a\nb\nc\nd\ne\n";

    /// 两边改的不是同一处 → 自动合并
    #[test]
    fn disjoint_edits_merge_cleanly() {
        let ours = "a\nB\nc\nd\ne\n";
        let theirs = "a\nb\nc\nD\ne\n";
        let (merged, conflicted) = three_way(A, ours, theirs, "墨匣", "Joplin");
        assert!(!conflicted);
        assert_eq!(merged, "a\nB\nc\nD\ne\n");
    }

    /// 一边在开头插入、另一边在末尾追加 → 自动合并
    #[test]
    fn insert_at_different_places() {
        let ours = "a\nb\nc\nd\ne\nf\n";
        let theirs = "0\na\nb\nc\nd\ne\n";
        let (merged, conflicted) = three_way(A, ours, theirs, "墨匣", "Joplin");
        assert!(!conflicted);
        assert!(merged.starts_with("0\n"));
        assert!(merged.ends_with("e\nf\n"));
        assert_eq!(merged, "0\na\nb\nc\nd\ne\nf\n");
    }

    /// 两边做了相同的修改 → 不算冲突
    #[test]
    fn identical_edits_are_not_conflicts() {
        let (merged, conflicted) = three_way(A, "a\nX\nc\nd\ne\n", "a\nX\nc\nd\ne\n", "墨匣", "Joplin");
        assert!(!conflicted);
        assert_eq!(merged, "a\nX\nc\nd\ne\n");
    }

    /// 两边改了同一行 → 冲突标记，双方都保留
    #[test]
    fn same_line_edit_conflicts() {
        let (merged, conflicted) = three_way(A, "a\nB\nc\nd\ne\n", "a\nB2\nc\nd\ne\n", "墨匣", "Joplin");
        assert!(conflicted);
        assert_eq!(
            merged,
            "a\n<<<<<<< 墨匣\nB\n=======\nB2\n>>>>>>> Joplin\nc\nd\ne\n"
        );
    }

    /// 正文里长得像冲突标记的内容不会被改写
    #[test]
    fn marker_lookalikes_untouched() {
        let ours = "a\n<<<<<<< ours\nb\nc\nd\ne\n";
        let theirs = "a\nb\nc\nd\nE\n";
        let (merged, conflicted) = three_way(A, ours, theirs, "墨匣", "Joplin");
        assert!(!conflicted);
        assert!(merged.contains("<<<<<<< ours\n"));
    }

    /// 末尾没有换行也能合并
    #[test]
    fn without_trailing_newline() {
        let (merged, conflicted) = three_way("a\nb", "A\nb", "a\nb\nc", "墨匣", "Joplin");
        assert!(!conflicted, "{merged:?}");
        assert_eq!(merged, "A\nb\nc");
    }

    /// 只是末尾换行符不同不算改动（Joplin 的正文常没有末尾换行）
    #[test]
    fn trailing_newline_alone_is_not_a_change() {
        let (merged, conflicted) = three_way("a\nb", "a\nb\nc", "a\nb\n", "墨匣", "Joplin");
        assert!(!conflicted);
        assert_eq!(merged, "a\nb\nc");
    }

    /// 末尾没有换行时的冲突：标记仍然各自成行
    #[test]
    fn conflict_without_trailing_newline() {
        let (merged, conflicted) = three_way("a\nb", "a\nB", "a\nB2", "墨匣", "Joplin");
        assert!(conflicted);
        assert_eq!(merged, "a\n<<<<<<< 墨匣\nB\n=======\nB2\n>>>>>>> Joplin");
    }

    /// 末尾没有换行 + 冲突 + ours 以换行结尾：保留 ours 的换行习惯
    #[test]
    fn conflict_keeps_ours_trailing_newline() {
        let (merged, conflicted) = three_way("a\nb", "a\nB\n", "a\nB2", "墨匣", "Joplin");
        assert!(conflicted);
        assert_eq!(merged, "a\n<<<<<<< 墨匣\nB\n=======\nB2\n>>>>>>> Joplin\n");
    }

    /// 两台设备各自合并同一个冲突：按固定顺序排两边，结果逐字相同
    #[test]
    fn symmetric_merge_is_identical_on_both_devices() {
        let base = "L1\nL2\nL3\n";
        let a = "L1\nA改\nL3\n";
        let b = "L1\nB改\nL3\n";
        let on_a = reconcile_symmetric(Some(base), a, b, 1, 2, "laptop", "desktop", true);
        let on_b = reconcile_symmetric(Some(base), b, a, 2, 1, "desktop", "laptop", false);
        let (ra, rb) = match (on_a, on_b) {
            (Outcome::Merged { body: x, conflicted: c1 }, Outcome::Merged { body: y, conflicted: c2 }) => {
                assert!(c1 && c2);
                (x, y)
            }
            _ => panic!("应为冲突合并"),
        };
        assert_eq!(ra, rb);
        // laptop（ours_first 的一边）在前，desktop 在后——两台设备上都是这个顺序
        assert_eq!(ra, "L1\n<<<<<<< laptop\nA改\n=======\nB改\n>>>>>>> desktop\nL3\n");
    }

    /// 不相干的修改在两边也都得到相同结果（含末尾换行的取舍）
    #[test]
    fn symmetric_disjoint_merge_is_identical() {
        let base = "L1\nL2\nL3\nL4";
        let a = "A1\nL2\nL3\nL4\n";
        let b = "L1\nL2\nL3\nB4";
        let on_a = reconcile_symmetric(Some(base), a, b, 1, 2, "laptop", "desktop", true);
        let on_b = reconcile_symmetric(Some(base), b, a, 2, 1, "desktop", "laptop", false);
        match (on_a, on_b) {
            (Outcome::Merged { body: x, conflicted: false }, Outcome::Merged { body: y, conflicted: false }) => {
                assert_eq!(x, y);
                assert_eq!(x, "A1\nL2\nL3\nB4\n");
            }
            _ => panic!("应为无冲突合并"),
        }
    }
}
