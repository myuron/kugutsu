//! チャットの入力欄（composer）の編集モデル。描画に依らない部分だけを持つ。
//!
//! 位置はすべて `text` のバイトオフセット。表示行（折り返し）に依る移動はレイアウトを知る
//! ビュー（`composer_view`）が受け持つ。

use std::ops::Range;

use gpui::Keystroke;
use unicode_segmentation::UnicodeSegmentation;

/// 入力欄の文字列・選択・IME の変換中範囲。
#[derive(Debug, Default, Clone)]
pub struct TextBuffer {
    text: String,
    /// 選択の動かない端。
    anchor: usize,
    /// 選択の動く端（カーソル）。
    head: usize,
    /// IME で変換中の範囲。
    marked: Option<Range<usize>>,
    /// 文字列か変換中範囲が変わるたびに増える（レイアウトを使い回せるかの判定に使う）。
    version: u64,
}

impl TextBuffer {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// カーソルの位置。
    pub fn cursor(&self) -> usize {
        self.head
    }

    /// 選択範囲（前から後ろの順）。選択が無ければカーソルの位置の空の範囲。
    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// カーソルが選択の前の端にあるか。
    pub fn is_reversed(&self) -> bool {
        self.head < self.anchor
    }

    pub fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// 変換中範囲（無ければ選択）を `text` で置き換え、カーソルをその後ろに置く。変換は終える。
    pub fn insert(&mut self, text: &str) {
        let range = self.marked.clone().unwrap_or_else(|| self.selection());
        self.replace(range, text);
    }

    /// `range` を `text` で置き換え、カーソルをその後ろに置く。変換は終える。
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        let range = self.clamp_range(range);
        self.text.replace_range(range.clone(), text);
        self.collapse_to(range.start + text.len());
        self.marked = None;
        self.version += 1;
    }

    /// IME の変換中文字列を入れる。`range` が `None` なら変換中範囲（無ければ選択）を置き換える。
    /// `selected` は `text` の中でのカーソル・選択の範囲で、`None` なら `text` の後ろ。
    /// `text` が空なら変換を終える。
    pub fn mark(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection());
        let range = self.clamp_range(range);
        self.text.replace_range(range.clone(), text);
        let start = range.start;
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
        let selected = selected.unwrap_or(text.len()..text.len());
        let clamp = |offset: usize| start + offset.min(text.len());
        self.anchor = clamp(selected.start);
        self.head = clamp(selected.end);
        self.version += 1;
    }

    /// 変換を終える。変換中だった文字は本文に残す。
    pub fn unmark(&mut self) {
        if self.marked.take().is_some() {
            self.version += 1;
        }
    }

    /// 変換中の文字を本文から消して変換を終える。
    pub fn discard_marked(&mut self) {
        if let Some(marked) = self.marked.clone() {
            self.replace(marked, "");
        }
    }

    /// 選択があれば消し、無ければカーソルの前の書記素を消す。
    pub fn backspace(&mut self) {
        if self.anchor == self.head {
            let start = self.previous_boundary(self.head);
            self.replace(start..self.head, "");
        } else {
            self.replace(self.selection(), "");
        }
    }

    /// 選択があれば消し、無ければカーソルの後ろの書記素を消す。
    pub fn delete(&mut self) {
        if self.anchor == self.head {
            let end = self.next_boundary(self.head);
            self.replace(self.head..end, "");
        } else {
            self.replace(self.selection(), "");
        }
    }

    /// カーソルを前の書記素へ動かす。`extend` でなく選択があれば、選択の前の端へ畳む。
    pub fn move_left(&mut self, extend: bool) {
        if !extend && self.anchor != self.head {
            return self.collapse_to(self.selection().start);
        }
        self.move_to(self.previous_boundary(self.head), extend);
    }

    /// カーソルを次の書記素へ動かす。`extend` でなく選択があれば、選択の後ろの端へ畳む。
    pub fn move_right(&mut self, extend: bool) {
        if !extend && self.anchor != self.head {
            return self.collapse_to(self.selection().end);
        }
        self.move_to(self.next_boundary(self.head), extend);
    }

    /// カーソルを `offset` へ動かす。範囲外は末尾に、書記素の途中は直前の境界に寄せる。
    /// `extend` なら選択を広げる。
    pub fn move_to(&mut self, offset: usize, extend: bool) {
        let offset = self.snap(offset);
        self.head = offset;
        if !extend {
            self.anchor = offset;
        }
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.head = self.text.len();
    }

    /// 選択を消す。選択が無ければ何もしない。
    pub fn delete_selection(&mut self) {
        let selection = self.selection();
        if !selection.is_empty() {
            self.replace(selection, "");
        }
    }

    /// 中身を空にする。
    pub fn clear(&mut self) {
        self.text.clear();
        self.collapse_to(0);
        self.marked = None;
        self.version += 1;
    }

    fn collapse_to(&mut self, offset: usize) {
        self.anchor = offset;
        self.head = offset;
    }

    /// 書記素の先頭のオフセット（末尾は含まない）。
    fn boundaries(&self) -> impl Iterator<Item = usize> + '_ {
        self.text.grapheme_indices(true).map(|(start, _)| start)
    }

    /// `offset` を範囲内の書記素の境界（途中なら直前の境界）に寄せる。カーソルの位置に使う。
    fn snap(&self, offset: usize) -> usize {
        if offset >= self.text.len() {
            return self.text.len();
        }
        self.boundaries()
            .take_while(|&start| start <= offset)
            .last()
            .unwrap_or(0)
    }

    /// `offset` を範囲内の文字境界（途中なら直前の境界）に丸める。
    fn char_floor(&self, offset: usize) -> usize {
        let mut offset = offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    /// 置き換える範囲を文字境界に丸める。IME は結合文字だけを変換中にすることがあるので、
    /// 書記素の境界には寄せない（寄せると前の基底文字まで置き換えてしまう）。
    fn clamp_range(&self, range: Range<usize>) -> Range<usize> {
        let end = self.char_floor(range.end);
        self.char_floor(range.start).min(end)..end
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.boundaries()
            .take_while(|&start| start < offset)
            .last()
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.boundaries()
            .find(|&start| start > offset)
            .unwrap_or(self.text.len())
    }
}

/// 貼り付ける文字列の改行（`\r\n`・`\r`）を `\n` にそろえる。
pub fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// 入力欄がキーで行う編集。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKey {
    Submit,
    Newline,
    Left {
        extend: bool,
    },
    Right {
        extend: bool,
    },
    Up {
        extend: bool,
    },
    Down {
        extend: bool,
    },
    Home {
        extend: bool,
    },
    End {
        extend: bool,
    },
    Backspace,
    Delete,
    SelectAll,
    Copy,
    Cut,
    Paste,
    /// 補完のポップアップが出ていれば候補を入れる。出ていなければ何もしない（文字も入れない）。
    Tab,
    /// 何もしないが、文字も入れない（Shift+Tab）。
    Ignore,
}

/// キーを入力欄の編集にする。修飾キーは完全に一致するものだけを扱う（Backspace・Delete・Tab は
/// shift 付きも同じに扱う）。文字を入れるキーは `None`（入力ハンドラが受け取る）。
pub fn edit_key(keystroke: &Keystroke) -> Option<EditKey> {
    let m = &keystroke.modifiers;
    let others = m.alt || m.function;
    let plain = !(m.control || m.platform || m.shift || others);
    let shift_only = m.shift && !(m.control || m.platform || others);
    // gpui の `Modifiers::secondary()` と同じく、macOS は cmd、それ以外は ctrl
    let secondary_only = if cfg!(target_os = "macos") {
        m.platform && !(m.control || m.shift || others)
    } else {
        m.control && !(m.platform || m.shift || others)
    };
    let key = keystroke.key.as_str();
    if secondary_only {
        return match key {
            "a" => Some(EditKey::SelectAll),
            "c" => Some(EditKey::Copy),
            "x" => Some(EditKey::Cut),
            "v" => Some(EditKey::Paste),
            _ => None,
        };
    }
    if !(plain || shift_only) {
        return None;
    }
    let extend = shift_only;
    match key {
        "enter" if extend => Some(EditKey::Newline),
        "enter" => Some(EditKey::Submit),
        "left" => Some(EditKey::Left { extend }),
        "right" => Some(EditKey::Right { extend }),
        "up" => Some(EditKey::Up { extend }),
        "down" => Some(EditKey::Down { extend }),
        "home" => Some(EditKey::Home { extend }),
        "end" => Some(EditKey::End { extend }),
        "backspace" => Some(EditKey::Backspace),
        "delete" => Some(EditKey::Delete),
        "tab" if extend => Some(EditKey::Ignore),
        "tab" => Some(EditKey::Tab),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(text: &str) -> TextBuffer {
        let mut buffer = TextBuffer::default();
        buffer.insert(text);
        buffer
    }

    #[test]
    fn insert_replaces_the_selection_and_moves_the_cursor() {
        let mut b = buffer("hello");
        assert_eq!((b.text(), b.cursor()), ("hello", 5));
        b.move_to(1, false);
        b.move_to(4, true);
        assert_eq!(b.selected_text(), "ell");
        b.insert("ipp");
        assert_eq!((b.text(), b.cursor()), ("hippo", 4));
        assert_eq!(b.selection(), 4..4);
        b.replace(0..1, "日本");
        assert_eq!((b.text(), b.cursor()), ("日本ippo", 6));
    }

    #[test]
    fn backspace_and_delete_remove_a_grapheme_or_the_selection() {
        // "e\u{301}" は結合文字で 1 書記素、"👍🏽" も 1 書記素、"\r\n" も 1 書記素
        let mut b = buffer("ae\u{301}👍🏽\r\nz");
        b.backspace();
        assert_eq!(b.text(), "ae\u{301}👍🏽\r\n");
        b.backspace();
        assert_eq!(b.text(), "ae\u{301}👍🏽");
        b.backspace();
        assert_eq!(b.text(), "ae\u{301}");
        b.move_to(0, false);
        b.backspace();
        assert_eq!(b.text(), "ae\u{301}");
        b.delete();
        assert_eq!(b.text(), "e\u{301}");
        b.delete();
        assert_eq!(b.text(), "");
        b.delete();
        assert_eq!(b.text(), "");

        let mut b = buffer("abcd");
        b.move_to(1, false);
        b.move_to(3, true);
        b.backspace();
        assert_eq!((b.text(), b.cursor()), ("ad", 1));
        b.move_to(0, false);
        b.move_to(2, true);
        b.delete();
        assert_eq!((b.text(), b.cursor()), ("", 0));
    }

    #[test]
    fn left_and_right_move_by_grapheme_and_collapse_the_selection() {
        let mut b = buffer("a👍🏽b");
        b.move_left(false);
        assert_eq!(b.cursor(), "a👍🏽".len());
        b.move_left(false);
        assert_eq!(b.cursor(), 1);
        b.move_left(false);
        b.move_left(false);
        assert_eq!(b.cursor(), 0);
        b.move_right(false);
        b.move_right(false);
        assert_eq!(b.cursor(), "a👍🏽".len());
        // 選択があれば、extend でない移動は選択の端へ畳む
        b.select_all();
        b.move_left(false);
        assert_eq!(b.selection(), 0..0);
        b.select_all();
        b.move_right(false);
        assert_eq!(b.selection(), b.text().len()..b.text().len());
    }

    #[test]
    fn extending_the_selection_keeps_the_anchor() {
        let mut b = buffer("abcd");
        b.move_to(2, false);
        b.move_right(true);
        assert_eq!((b.selection(), b.is_reversed()), (2..3, false));
        b.move_left(true);
        b.move_left(true);
        assert_eq!((b.selection(), b.is_reversed()), (1..2, true));
        assert_eq!(b.cursor(), 1);
        b.move_to(4, true);
        assert_eq!((b.selection(), b.is_reversed()), (2..4, false));
    }

    #[test]
    fn move_to_clamps_and_snaps_to_grapheme_boundaries() {
        let mut b = buffer("a日e\u{301}");
        b.move_to(99, false);
        assert_eq!(b.cursor(), b.text().len());
        // "日" の途中は "日" の前へ
        b.move_to(2, false);
        assert_eq!(b.cursor(), 1);
        // 結合文字の前（書記素の途中）は書記素の前へ
        b.move_to("a日e".len(), false);
        assert_eq!(b.cursor(), "a日".len());
    }

    #[test]
    fn select_all_selected_text_and_clear() {
        let mut b = buffer("one\ntwo");
        b.select_all();
        assert_eq!(b.selected_text(), "one\ntwo");
        assert_eq!(b.cursor(), 7);
        b.clear();
        assert_eq!((b.text(), b.selection(), b.marked()), ("", 0..0, None));
    }

    #[test]
    fn marking_replaces_the_marked_range_unmark_keeps_and_discard_removes() {
        let mut b = buffer("日本😀");
        let end = b.text().len();
        b.mark(None, "k", None);
        assert_eq!(b.text(), "日本😀k");
        assert_eq!(b.marked(), Some(end..end + 1));
        b.mark(None, "か", None);
        assert_eq!(b.text(), "日本😀か");
        assert_eq!(b.marked(), Some(end..end + 3));
        assert_eq!(b.cursor(), end + 3);
        // 変換中範囲の中のカーソル位置
        b.mark(None, "かな", Some(3..3));
        assert_eq!((b.text(), b.cursor()), ("日本😀かな", end + 3));
        b.unmark();
        assert_eq!((b.text(), b.marked()), ("日本😀かな", None));

        // 空文字で mark すると変換中の文字が消えて変換が終わる
        b.mark(None, "x", None);
        b.mark(None, "", None);
        assert_eq!((b.text(), b.marked()), ("日本😀かな", None));

        // 捨てると変換中の文字は消える
        b.mark(None, "にほん", None);
        b.discard_marked();
        assert_eq!((b.text(), b.marked()), ("日本😀かな", None));
        // カーソルは変換を始めた位置（unmark した時点の「か|な」）に戻る
        assert_eq!(b.cursor(), end + 3);

        // 選択があるとき変換を始めると選択を置き換える
        let mut b = buffer("abc");
        b.move_to(1, false);
        b.move_to(2, true);
        b.mark(None, "に", None);
        assert_eq!((b.text(), b.marked()), ("aにc", Some(1..4)));
        // 確定（insert）は変換中範囲を置き換える
        b.insert("二");
        assert_eq!((b.text(), b.marked(), b.cursor()), ("a二c", None, 4));
    }

    #[test]
    fn version_changes_on_every_edit() {
        let mut b = TextBuffer::default();
        let mut last = b.version();
        let mut changed = |b: &TextBuffer| {
            let changed = b.version() != last;
            last = b.version();
            changed
        };
        b.insert("ab");
        assert!(changed(&b));
        b.move_left(false);
        assert!(!changed(&b));
        b.backspace();
        assert!(changed(&b));
        b.mark(None, "x", None);
        assert!(changed(&b));
        b.unmark();
        assert!(changed(&b));
        b.clear();
        assert!(changed(&b));
    }

    #[test]
    fn marking_keeps_the_base_character_before_a_combining_mark() {
        // IME が結合文字だけを変換中にしても、確定・破棄で前の基底文字は消さない
        let mut b = buffer("e");
        b.mark(None, "\u{301}", None);
        assert_eq!(b.marked(), Some(1..3));
        b.insert("\u{300}");
        assert_eq!((b.text(), b.cursor()), ("e\u{300}", 3));
        b.mark(None, "\u{301}", None);
        b.discard_marked();
        assert_eq!((b.text(), b.cursor()), ("e\u{300}", 3));
        // 書記素の途中の範囲を渡されても広げない（文字境界にだけ合わせる）
        let mut b = buffer("ae\u{301}");
        b.replace(2..4, "\u{300}");
        assert_eq!(b.text(), "ae\u{300}");
        // 文字の途中は文字境界に丸める
        let mut b = buffer("日");
        b.replace(1..3, "x");
        assert_eq!(b.text(), "x");
    }

    #[test]
    fn delete_selection_removes_only_the_selection() {
        let mut b = buffer("abcd");
        b.delete_selection();
        assert_eq!(b.text(), "abcd");
        b.move_to(1, false);
        b.move_to(3, true);
        b.delete_selection();
        assert_eq!((b.text(), b.cursor()), ("ad", 1));
    }

    #[test]
    fn newlines_are_normalized() {
        assert_eq!(normalize_newlines("a\r\nb\rc\nd"), "a\nb\nc\nd");
    }

    #[test]
    fn edit_key_maps_keystrokes() {
        let key = |text: &str| edit_key(&Keystroke::parse(text).unwrap());
        assert_eq!(key("enter"), Some(EditKey::Submit));
        assert_eq!(key("shift-enter"), Some(EditKey::Newline));
        assert_eq!(key("left"), Some(EditKey::Left { extend: false }));
        assert_eq!(key("shift-right"), Some(EditKey::Right { extend: true }));
        assert_eq!(key("up"), Some(EditKey::Up { extend: false }));
        assert_eq!(key("shift-down"), Some(EditKey::Down { extend: true }));
        assert_eq!(key("home"), Some(EditKey::Home { extend: false }));
        assert_eq!(key("shift-end"), Some(EditKey::End { extend: true }));
        assert_eq!(key("backspace"), Some(EditKey::Backspace));
        assert_eq!(key("delete"), Some(EditKey::Delete));
        assert_eq!(key("secondary-a"), Some(EditKey::SelectAll));
        assert_eq!(key("secondary-c"), Some(EditKey::Copy));
        assert_eq!(key("secondary-x"), Some(EditKey::Cut));
        assert_eq!(key("secondary-v"), Some(EditKey::Paste));
        assert_eq!(key("tab"), Some(EditKey::Tab));
        assert_eq!(key("shift-tab"), Some(EditKey::Ignore));
        // 大文字を打つ途中で押しがちな shift 付きの削除も消す
        assert_eq!(key("shift-backspace"), Some(EditKey::Backspace));
        assert_eq!(key("shift-delete"), Some(EditKey::Delete));
        // 修飾キーは完全に一致するものだけ
        assert_eq!(key("secondary-shift-v"), None);
        assert_eq!(key("alt-enter"), None);
        assert_eq!(key("alt-left"), None);
        // 文字や割り当ての無いキーは入力ハンドラか親に任せる
        assert_eq!(key("a"), None);
        assert_eq!(key("shift-a"), None);
        assert_eq!(key("ctrl-b"), None);
        assert_eq!(key("secondary-b"), None);
        // ctrl・alt・cmd 付きの削除は扱わない（単語・行単位の削除は範囲外）
        assert_eq!(key("ctrl-backspace"), None);
        assert_eq!(key("alt-backspace"), None);
        assert_eq!(key("alt-delete"), None);
    }
}
