//! diff の項目に出す、行ごとの差分。`similar` で行単位に比べ、変更の前後 3 行だけを残す。

use std::time::Duration;

use similar::{ChangeTag, TextDiff};

/// 差分を計算する時間の上限。超えたら粗い差分になる（巨大なファイルで UI を止めない）。
const TIMEOUT: Duration = Duration::from_millis(100);
/// 変更の前後に残す行の数。
const CONTEXT: usize = 3;
/// カードに出す行の数の上限。超えた分は数だけ出す。
pub const MAX_LINES: usize = 200;

/// 差分の行と、追加・削除の件数。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diff {
    pub lines: Vec<DiffLine>,
    pub added: usize,
    pub removed: usize,
    /// 上限を超えて出さなかった行の数。
    pub hidden: usize,
}

/// 差分の 1 行。
#[derive(Debug, Clone, PartialEq)]
pub enum DiffLine {
    /// 変わらない行。`number` は新しい text での行番号。
    Context {
        number: u32,
        text: String,
    },
    Added {
        number: u32,
        text: String,
    },
    /// 削除した行。`number` は古い text での行番号。
    Removed {
        number: u32,
        text: String,
    },
    /// 省略した変わらない行。
    Gap,
}

/// `old` から `new` への差分。`first_line` は `old` の 1 行目のファイル上の行番号。
pub fn diff(old: &str, new: &str, first_line: u32) -> Diff {
    // 最後の行に改行があるかどうかの違いは、変更として出さない
    let (old, new) = (with_final_newline(old), with_final_newline(new));
    let text_diff = TextDiff::configure()
        .timeout(TIMEOUT)
        .diff_lines(old.as_str(), new.as_str());
    let number = |index: usize| first_line.saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
    let old_len = text_diff
        .ops()
        .last()
        .map_or(0, |op| op.old_range().end);
    let groups = text_diff.grouped_ops(CONTEXT);
    let mut rows = Vec::new();
    let mut result = Diff::default();
    for (index, group) in groups.iter().enumerate() {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        if index > 0 || first.old_range().start > 0 {
            rows.push(DiffLine::Gap);
        }
        for op in group {
            for change in text_diff.iter_changes(op) {
                let text = change.value().trim_end_matches(['\n', '\r']).to_string();
                rows.push(match change.tag() {
                    ChangeTag::Equal => DiffLine::Context {
                        number: number(change.new_index().unwrap_or_default()),
                        text,
                    },
                    ChangeTag::Insert => {
                        result.added += 1;
                        DiffLine::Added {
                            number: number(change.new_index().unwrap_or_default()),
                            text,
                        }
                    }
                    ChangeTag::Delete => {
                        result.removed += 1;
                        DiffLine::Removed {
                            number: number(change.old_index().unwrap_or_default()),
                            text,
                        }
                    }
                });
            }
        }
        if index + 1 == groups.len() && last.old_range().end < old_len {
            rows.push(DiffLine::Gap);
        }
    }
    if rows.len() > MAX_LINES {
        result.hidden = rows[MAX_LINES..]
            .iter()
            .filter(|line| **line != DiffLine::Gap)
            .count();
        rows.truncate(MAX_LINES);
    }
    result.lines = rows;
    result
}

/// 空でなく、改行で終わっていなければ改行を足した text。
fn with_final_newline(text: &str) -> String {
    let mut text = text.to_string();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(number: u32, text: &str) -> DiffLine {
        DiffLine::Context {
            number,
            text: text.into(),
        }
    }

    fn added(number: u32, text: &str) -> DiffLine {
        DiffLine::Added {
            number,
            text: text.into(),
        }
    }

    fn removed(number: u32, text: &str) -> DiffLine {
        DiffLine::Removed {
            number,
            text: text.into(),
        }
    }

    /// `1` から `n` までの行（`"1\n2\n..."`）。
    fn numbered(n: u32) -> String {
        (1..=n).map(|i| format!("{i}\n")).collect()
    }

    #[test]
    fn replaced_lines_are_removed_and_added() {
        let diff = diff("a\nb\nc\n", "a\nB\nc\nd\n", 1);
        assert_eq!(
            diff.lines,
            [
                context(1, "a"),
                removed(2, "b"),
                added(2, "B"),
                context(3, "c"),
                added(4, "d"),
            ]
        );
        assert_eq!((diff.added, diff.removed, diff.hidden), (2, 1, 0));
    }

    #[test]
    fn line_numbers_start_at_the_first_line() {
        let diff = diff("a\nb\n", "a\nc\n", 131);
        assert_eq!(
            diff.lines,
            [context(131, "a"), removed(132, "b"), added(132, "c")]
        );
    }

    #[test]
    fn line_numbers_do_not_overflow() {
        let diff = diff("a\nb\n", "a\nc\n", u32::MAX);
        assert_eq!(diff.lines[1], removed(u32::MAX, "b"));
    }

    #[test]
    fn identical_texts_have_no_lines() {
        assert_eq!(diff("a\nb\n", "a\nb\n", 1), Diff::default());
        assert_eq!(diff("", "", 1), Diff::default());
    }

    #[test]
    fn a_missing_final_newline_is_not_a_change() {
        assert_eq!(diff("a\nb", "a\nb\n", 1), Diff::default());
        let diff = diff("a", "b", 1);
        assert_eq!(diff.lines, [removed(1, "a"), added(1, "b")]);
    }

    #[test]
    fn a_new_file_is_all_added() {
        let diff = diff("", "a\nb\n", 1);
        assert_eq!(diff.lines, [added(1, "a"), added(2, "b")]);
        assert_eq!((diff.added, diff.removed), (2, 0));
    }

    #[test]
    fn only_three_lines_around_changes_are_kept() {
        // 1..=20 の 10 行目だけを変える
        let new = numbered(20).replace("\n10\n", "\nten\n");
        let diff = diff(&numbered(20), &new, 1);
        assert_eq!(
            diff.lines,
            [
                DiffLine::Gap,
                context(7, "7"),
                context(8, "8"),
                context(9, "9"),
                removed(10, "10"),
                added(10, "ten"),
                context(11, "11"),
                context(12, "12"),
                context(13, "13"),
                DiffLine::Gap,
            ]
        );
    }

    #[test]
    fn changes_six_lines_apart_are_joined() {
        // 2 行目と 9 行目の間は 6 行
        let new = numbered(10)
            .replace("\n2\n", "\nzwei\n")
            .replace("\n9\n", "\nneun\n");
        let diff = diff(&numbered(10), &new, 1);
        assert!(!diff.lines.contains(&DiffLine::Gap), "{:?}", diff.lines);
    }

    #[test]
    fn changes_seven_lines_apart_are_split_by_a_gap() {
        // 2 行目と 10 行目の間は 7 行
        let new = numbered(12)
            .replace("\n2\n", "\nzwei\n")
            .replace("\n10\n", "\nzehn\n");
        let diff = diff(&numbered(12), &new, 1);
        let gaps = diff.lines.iter().filter(|l| **l == DiffLine::Gap).count();
        assert_eq!(gaps, 1, "{:?}", diff.lines);
        assert_eq!(diff.lines.first(), Some(&context(1, "1")));
        assert_eq!(diff.lines.last(), Some(&context(12, "12")));
    }

    #[test]
    fn lines_beyond_the_limit_are_counted() {
        let new = numbered(250).replace('\n', "x\n");
        let diff = diff(&numbered(250), &new, 1);
        assert_eq!(diff.lines.len(), MAX_LINES);
        assert_eq!((diff.added, diff.removed), (250, 250));
        assert_eq!(diff.hidden, 500 - MAX_LINES);
    }
}
