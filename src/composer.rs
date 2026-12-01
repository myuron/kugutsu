//! チャットの入力欄（composer）の編集モデル。描画に依らない部分だけを持つ。
//!
//! 位置はすべて `text` のバイトオフセット。表示行（折り返し）に依る移動はレイアウトを知る
//! ビュー（`composer_view`）が受け持つ。

use std::collections::VecDeque;
use std::ops::Range;

use gpui::Keystroke;
use unicode_segmentation::UnicodeSegmentation;

/// undo で戻れる回数の上限。
const HISTORY_LIMIT: usize = 100;

/// 入力欄の文字列・選択・IME の変換中範囲と、undo の履歴。
///
/// 描画のたびに複製しないよう `Clone` にしない（履歴ごと複製されるため）。
#[derive(Debug, Default)]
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
    history: History,
}

/// 編集の種類。続けて同じ種類（`Other` 以外）の編集をすると、1 回の undo でまとめて戻る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditKind {
    /// 1 文字ずつの入力（IME の変換も含む）。
    Typing,
    /// 1 つずつの削除（backspace・delete・単語の削除）。
    Deleting,
    /// それぞれが 1 回の undo になる編集（貼り付け・改行・選択の削除・補完など）。
    Other,
}

/// undo・redo で戻す状態。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    text: String,
    anchor: usize,
    head: usize,
}

/// undo・redo の履歴。
#[derive(Debug, Default)]
struct History {
    undo: VecDeque<Snapshot>,
    redo: Vec<Snapshot>,
    /// 続けている編集の種類。次の同じ種類の編集はまとめる（積まない）。カーソルを動かすと忘れる。
    group: Option<EditKind>,
    /// 変換を始める前の状態。変換を終えたとき、文字列が変わっていれば積む。
    pending: Option<Snapshot>,
}

impl History {
    /// 新しい編集の前の状態を積み、redo を捨てる。
    fn push(&mut self, snapshot: Snapshot) {
        self.push_undo(snapshot);
        self.redo.clear();
    }

    /// undo に積む（redo は残す）。上限を超えたら古いものから捨てる。
    fn push_undo(&mut self, snapshot: Snapshot) {
        self.undo.push_back(snapshot);
        if self.undo.len() > HISTORY_LIMIT {
            self.undo.pop_front();
        }
    }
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
    /// 改行でない 1 書記素は 1 文字の入力として続けてまとめ、それ以外（貼り付けなど）は 1 回の undo にする。
    pub fn insert(&mut self, text: &str) {
        let range = self.input_range();
        let kind = if text.graphemes(true).count() == 1 && !text.contains('\n') {
            EditKind::Typing
        } else {
            EditKind::Other
        };
        self.edit(range, text, kind);
    }

    /// 変換中範囲（無ければ選択）を貼り付ける文字列で置き換える。1 文字でも前後の入力とまとめず、
    /// 1 回の undo にする。
    pub fn paste(&mut self, text: &str) {
        let range = self.input_range();
        self.edit(range, text, EditKind::Other);
    }

    /// `range` を `text` で置き換え、カーソルをその後ろに置く。変換は終える。
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        self.edit(range, text, EditKind::Other);
    }

    /// 入力で置き換える範囲。変換中範囲、無ければ選択。
    fn input_range(&self) -> Range<usize> {
        self.marked.clone().unwrap_or_else(|| self.selection())
    }

    /// 中身を置き換えてカーソルを末尾に置き、変換と undo の履歴を捨てる。
    pub fn set_text(&mut self, text: &str) {
        self.text = text.to_string();
        self.collapse_to(self.text.len());
        self.marked = None;
        self.version += 1;
        self.history = History::default();
    }

    /// 直前の編集（まとまり）を取り消す。変換中や、戻すものが無ければ何もせず false。
    pub fn undo(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let Some(snapshot) = self.history.undo.pop_back() else {
            return false;
        };
        let current = self.snapshot();
        self.history.redo.push(current);
        self.restore(snapshot);
        true
    }

    /// 取り消した編集をやり直す。変換中や、やり直すものが無ければ何もせず false。
    pub fn redo(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let Some(snapshot) = self.history.redo.pop() else {
            return false;
        };
        // やり直しを続けられるよう、redo は捨てずに undo へ戻す
        let current = self.snapshot();
        self.history.push_undo(current);
        self.restore(snapshot);
        true
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            anchor: self.anchor,
            head: self.head,
        }
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.text = snapshot.text;
        self.anchor = snapshot.anchor;
        self.head = snapshot.head;
        self.marked = None;
        self.version += 1;
        self.history.group = None;
        self.history.pending = None;
    }

    /// 編集の前に呼び、必要なら今の状態を undo に積む。変換中は積まない（変換の続き）。
    /// 同じ種類の編集が続いていて、選択が無ければまとめる。
    fn record(&mut self, kind: EditKind) {
        if self.marked.is_some() {
            return;
        }
        let continues =
            kind != EditKind::Other && self.history.group == Some(kind) && self.anchor == self.head;
        if !continues {
            let snapshot = self.snapshot();
            self.history.push(snapshot);
        }
        self.history.group = (kind != EditKind::Other).then_some(kind);
    }

    /// `range` を `text` で置き換える編集。文字列が変わるときだけ履歴に積む。変換中だったなら
    /// 変換を終えたことにする。
    fn edit(&mut self, range: Range<usize>, text: &str, kind: EditKind) {
        let range = self.clamp_range(range);
        let composing = self.marked.is_some();
        if self.text[range.clone()] != *text {
            self.record(kind);
        }
        self.splice(range, text);
        if composing {
            self.composition_ended();
        }
    }

    /// `range`（文字境界に丸めたもの）を `text` で置き換え、カーソルをその後ろに置く。変換は終える。
    /// 履歴には積まない。
    fn splice(&mut self, range: Range<usize>, text: &str) {
        debug_assert!(
            self.text.is_char_boundary(range.start) && self.text.is_char_boundary(range.end)
        );
        self.text.replace_range(range.clone(), text);
        self.collapse_to(range.start + text.len());
        self.marked = None;
        self.version += 1;
    }

    /// 変換が終わった（確定した）。変換を始める前の状態を持っていれば、文字列が変わったときだけ積む。
    /// 持っていなければ（前の入力とまとめた変換）そのまま入力を続けていることにする。
    fn composition_ended(&mut self) {
        let Some(pending) = self.history.pending.take() else {
            return;
        };
        if pending.text == self.text {
            self.history.group = None;
        } else {
            self.history.push(pending);
            self.history.group = Some(EditKind::Typing);
        }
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
        // 変換を始めるとき、続けている入力があればまとめ、無ければ始める前の状態を持っておく
        if self.marked.is_none() {
            let continues =
                self.history.group == Some(EditKind::Typing) && self.anchor == self.head;
            if !continues {
                self.history.pending = Some(self.snapshot());
            }
        }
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
        if self.marked.is_none() {
            self.composition_ended();
        }
    }

    /// 変換を終える。変換中だった文字は本文に残す。
    pub fn unmark(&mut self) {
        if self.marked.take().is_some() {
            self.version += 1;
            self.composition_ended();
        }
    }

    /// 変換中の文字を本文から消して変換を終える。履歴は変換を始める前のまま。
    pub fn discard_marked(&mut self) {
        if let Some(marked) = self.marked.clone() {
            self.splice(marked, "");
            if self.history.pending.take().is_some() {
                self.history.group = None;
            }
        }
    }

    /// 選択があれば消し、無ければカーソルの前の書記素を消す。
    pub fn backspace(&mut self) {
        let start = self.previous_boundary(self.head);
        self.delete_backward_to(start);
    }

    /// 選択があれば消し、無ければカーソルの後ろの書記素を消す。
    pub fn delete(&mut self) {
        let end = self.next_boundary(self.head);
        self.delete_forward_to(end);
    }

    /// 選択があれば消し、無ければカーソルから前の語の先頭まで消す。
    pub fn delete_word_backward(&mut self) {
        let start = self.previous_word_start(self.head);
        self.delete_backward_to(start);
    }

    /// 選択があれば消し、無ければカーソルから次の語の末尾まで消す。
    pub fn delete_word_forward(&mut self) {
        let end = self.next_word_end(self.head);
        self.delete_forward_to(end);
    }

    /// 選択があれば消し、無ければ `start` からカーソルまで消す。続けた削除は 1 回の undo にまとめる。
    pub fn delete_backward_to(&mut self, start: usize) {
        if self.anchor == self.head {
            self.edit(start.min(self.head)..self.head, "", EditKind::Deleting);
        } else {
            self.edit(self.selection(), "", EditKind::Other);
        }
    }

    /// 選択があれば消し、無ければカーソルから `end` まで消す。
    fn delete_forward_to(&mut self, end: usize) {
        if self.anchor == self.head {
            self.edit(self.head..end.max(self.head), "", EditKind::Deleting);
        } else {
            self.edit(self.selection(), "", EditKind::Other);
        }
    }

    /// 前の語の先頭へ動かす。`extend` でなく選択があれば、選択の前の端から動く。
    pub fn move_word_left(&mut self, extend: bool) {
        let from = if extend {
            self.head
        } else {
            self.selection().start
        };
        self.move_to(self.previous_word_start(from), extend);
    }

    /// 次の語の末尾へ動かす。`extend` でなく選択があれば、選択の後ろの端から動く。
    pub fn move_word_right(&mut self, extend: bool) {
        let from = if extend {
            self.head
        } else {
            self.selection().end
        };
        self.move_to(self.next_word_end(from), extend);
    }

    /// カーソルを前の書記素へ動かす。`extend` でなく選択があれば、選択の前の端へ畳む。
    pub fn move_left(&mut self, extend: bool) {
        let offset = if !extend && self.anchor != self.head {
            self.selection().start
        } else {
            self.previous_boundary(self.head)
        };
        self.move_to(offset, extend);
    }

    /// カーソルを次の書記素へ動かす。`extend` でなく選択があれば、選択の後ろの端へ畳む。
    pub fn move_right(&mut self, extend: bool) {
        let offset = if !extend && self.anchor != self.head {
            self.selection().end
        } else {
            self.next_boundary(self.head)
        };
        self.move_to(offset, extend);
    }

    /// カーソルを `offset` へ動かす。範囲外は末尾に、書記素の途中は直前の境界に寄せる。
    /// `extend` なら選択を広げる。続けている入力・削除のまとまりは終える。
    pub fn move_to(&mut self, offset: usize, extend: bool) {
        let offset = self.snap(offset);
        self.head = offset;
        if !extend {
            self.anchor = offset;
        }
        self.history.group = None;
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.head = self.text.len();
        self.history.group = None;
    }

    /// 選択を消す。選択が無ければ何もしない。
    pub fn delete_selection(&mut self) {
        let selection = self.selection();
        if !selection.is_empty() {
            self.edit(selection, "", EditKind::Other);
        }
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

    /// 語の範囲。UAX #29 の単語の区切りのうち、英数字（CJK も含む）か `_` を含むもの。
    /// 記号や空白だけの区切りは語の間として飛ばす。
    fn words(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        self.text
            .split_word_bound_indices()
            .filter(|(_, word)| word.chars().any(|c| c.is_alphanumeric() || c == '_'))
            .map(|(start, word)| start..start + word.len())
    }

    /// `offset` より前から始まる最後の語の先頭。無ければ 0。
    fn previous_word_start(&self, offset: usize) -> usize {
        self.words()
            .take_while(|word| word.start < offset)
            .last()
            .map_or(0, |word| word.start)
    }

    /// `offset` より後ろで終わる最初の語の末尾。無ければ末尾。
    fn next_word_end(&self, offset: usize) -> usize {
        self.words()
            .find(|word| word.end > offset)
            .map_or(self.text.len(), |word| word.end)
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
    /// 前の語の先頭へ。
    WordLeft {
        extend: bool,
    },
    /// 次の語の末尾へ。
    WordRight {
        extend: bool,
    },
    /// 前の語の先頭まで消す。
    DeleteWordBackward,
    /// 次の語の末尾まで消す。
    DeleteWordForward,
    /// 全体の先頭へ（macOS の cmd-↑）。
    DocStart {
        extend: bool,
    },
    /// 全体の末尾へ（macOS の cmd-↓）。
    DocEnd {
        extend: bool,
    },
    /// 表示行の先頭まで消す（macOS の cmd-backspace）。
    DeleteToRowStart,
    Undo,
    Redo,
}

/// キーを入力欄の編集にする（この OS の割り当て）。
pub fn edit_key(keystroke: &Keystroke) -> Option<EditKey> {
    edit_key_for(keystroke, cfg!(target_os = "macos"))
}

/// キーを入力欄の編集にする。`mac` なら macOS の割り当て。修飾キーは完全に一致するものだけを扱う
/// （Backspace・Delete・Tab は shift 付きも同じに扱う）。文字を入れるキーは `None`（入力ハンドラが
/// 受け取る）。
pub fn edit_key_for(keystroke: &Keystroke, mac: bool) -> Option<EditKey> {
    let m = &keystroke.modifiers;
    // shift 以外に押されている修飾キーの数
    let others = [m.control, m.alt, m.platform, m.function]
        .into_iter()
        .filter(|&pressed| pressed)
        .count();
    // 押されている修飾キーが `modifier` だけか（`allow_shift` なら shift も許す）
    let exactly =
        |modifier: bool, allow_shift: bool| modifier && others == 1 && (allow_shift || !m.shift);
    let plain = others == 0 && !m.shift;
    let shift_only = others == 0 && m.shift;
    // gpui の `Modifiers::secondary()` と同じく、macOS は cmd、それ以外は ctrl。
    // 単語の移動・削除は macOS は alt（option）、それ以外は ctrl
    let (secondary, word) = if mac {
        (m.platform, m.alt)
    } else {
        (m.control, m.control)
    };
    let key = keystroke.key.as_str();
    let extend = m.shift;
    if exactly(word, true) {
        let edit = match key {
            "left" => Some(EditKey::WordLeft { extend }),
            "right" => Some(EditKey::WordRight { extend }),
            "backspace" => Some(EditKey::DeleteWordBackward),
            "delete" => Some(EditKey::DeleteWordForward),
            _ => None,
        };
        if edit.is_some() {
            return edit;
        }
    }
    if mac && exactly(m.platform, true) {
        let edit = match key {
            "left" => Some(EditKey::Home { extend }),
            "right" => Some(EditKey::End { extend }),
            "up" => Some(EditKey::DocStart { extend }),
            "down" => Some(EditKey::DocEnd { extend }),
            "backspace" if !extend => Some(EditKey::DeleteToRowStart),
            _ => None,
        };
        if edit.is_some() {
            return edit;
        }
    }
    if exactly(secondary, true) && extend {
        return match key {
            "z" => Some(EditKey::Redo),
            _ => None,
        };
    }
    if exactly(secondary, false) {
        return match key {
            "a" => Some(EditKey::SelectAll),
            "c" => Some(EditKey::Copy),
            "x" => Some(EditKey::Cut),
            "v" => Some(EditKey::Paste),
            "z" => Some(EditKey::Undo),
            "y" if !mac => Some(EditKey::Redo),
            _ => None,
        };
    }
    if !(plain || shift_only) {
        return None;
    }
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
    fn select_all_selected_text_and_set_text() {
        let mut b = buffer("one\ntwo");
        b.select_all();
        assert_eq!(b.selected_text(), "one\ntwo");
        assert_eq!(b.cursor(), 7);
        b.set_text("");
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
        b.set_text("");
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

    /// `text` の `at` の位置にカーソルを置いたバッファ（履歴は空）。
    fn at(text: &str, at: usize) -> TextBuffer {
        let mut b = TextBuffer::default();
        b.set_text(text);
        b.move_to(at, false);
        b
    }

    #[test]
    fn word_moves_follow_word_boundaries() {
        // UAX #29: "bar.baz" は 1 語、", " は語の間
        let text = "foo bar.baz, qux";
        let mut b = at(text, text.len());
        b.move_word_left(false);
        assert_eq!(b.cursor(), 13);
        b.move_word_left(false);
        assert_eq!(b.cursor(), 4);
        b.move_word_left(false);
        assert_eq!(b.cursor(), 0);
        b.move_word_left(false);
        assert_eq!(b.cursor(), 0);
        b.move_word_right(false);
        assert_eq!(b.cursor(), 3);
        b.move_word_right(false);
        assert_eq!(b.cursor(), 11);
        b.move_word_right(false);
        assert_eq!(b.cursor(), text.len());
        b.move_word_right(false);
        assert_eq!(b.cursor(), text.len());
        // 語の途中からはその語の端へ
        let mut b = at(text, 5);
        b.move_word_left(false);
        assert_eq!(b.cursor(), 4);
        let mut b = at(text, 5);
        b.move_word_right(false);
        assert_eq!(b.cursor(), 11);
        // extend は選択を広げる
        let mut b = at(text, 5);
        b.move_word_right(true);
        b.move_word_right(true);
        assert_eq!((b.selection(), b.is_reversed()), (5..text.len(), false));
        let mut b = at(text, 5);
        b.move_word_left(true);
        assert_eq!((b.selection(), b.is_reversed()), (4..5, true));
        // extend でなく選択があれば、選択の端から動く
        let mut b = at(text, 5);
        b.move_to(9, true);
        b.move_word_left(false);
        assert_eq!(b.selection(), 4..4);
        let mut b = at(text, 9);
        b.move_to(5, true);
        b.move_word_right(false);
        assert_eq!(b.selection(), 11..11);
        // 漢字は 1 文字ずつ、カタカナの並びは 1 語
        let text = "日本 テスト";
        let mut b = at(text, text.len());
        b.move_word_left(false);
        assert_eq!(b.cursor(), "日本 ".len());
        b.move_word_left(false);
        assert_eq!(b.cursor(), "日".len());
        // 結合文字・絵文字の途中に止まらない
        let text = "cafe\u{301} 👍🏽 x";
        let mut b = at(text, 0);
        b.move_word_right(false);
        assert_eq!(b.cursor(), "cafe\u{301}".len());
        b.move_word_right(false);
        assert_eq!(b.cursor(), text.len());
        b.move_word_left(false);
        assert_eq!(b.cursor(), text.len() - 1);
        b.move_word_left(false);
        assert_eq!(b.cursor(), 0);
    }

    #[test]
    fn word_deletes_remove_to_the_word_boundary() {
        let text = "foo bar.baz, qux";
        let mut b = at(text, 11);
        b.delete_word_backward();
        assert_eq!((b.text(), b.cursor()), ("foo , qux", 4));
        b.delete_word_forward();
        assert_eq!((b.text(), b.cursor()), ("foo ", 4));
        // 選択があれば選択だけ
        let mut b = at(text, 1);
        b.move_to(2, true);
        b.delete_word_backward();
        assert_eq!(b.text(), "fo bar.baz, qux");
        let mut b = at(text, 1);
        b.move_to(2, true);
        b.delete_word_forward();
        assert_eq!(b.text(), "fo bar.baz, qux");
        // 端では何もせず、履歴も積まない
        let mut b = at(text, 0);
        b.delete_word_backward();
        let mut b2 = at(text, text.len());
        b2.delete_word_forward();
        assert_eq!((b.text(), b2.text()), (text, text));
        assert!(!b.undo() && !b2.undo());
    }

    #[test]
    fn delete_backward_to_removes_up_to_the_offset() {
        let mut b = at("one two", 7);
        b.delete_backward_to(4);
        assert_eq!((b.text(), b.cursor()), ("one ", 4));
        // 連続した削除は 1 つにまとまる
        b.backspace();
        assert_eq!(b.text(), "one");
        assert!(b.undo());
        assert_eq!(b.text(), "one two");
    }

    #[test]
    fn undo_and_redo_restore_text_and_selection() {
        let mut b = TextBuffer::default();
        assert!(!b.undo() && !b.redo());
        b.insert("hello world");
        b.move_to(6, false);
        b.move_to(11, true);
        b.insert("there");
        assert_eq!(b.text(), "hello there");
        assert!(b.undo());
        assert_eq!((b.text(), b.selection()), ("hello world", 6..11));
        assert!(b.undo());
        assert_eq!((b.text(), b.cursor()), ("", 0));
        assert!(!b.undo());
        assert!(b.redo());
        assert_eq!(b.text(), "hello world");
        // 何も変わらない編集では redo は残る
        b.move_to(0, false);
        b.backspace();
        assert!(b.redo());
        assert_eq!(b.text(), "hello there");
        assert_eq!(b.selection(), 11..11);
        assert!(!b.redo());
        // 新しい編集で redo は消える
        assert!(b.undo());
        b.move_to(0, false);
        b.insert("X");
        assert!(!b.redo());
        assert_eq!(b.text(), "Xhello world");
    }

    #[test]
    fn undo_changes_the_version() {
        let mut b = TextBuffer::default();
        b.insert("a");
        let version = b.version();
        b.undo();
        assert_ne!(b.version(), version);
    }

    #[test]
    fn typing_and_deleting_are_grouped() {
        let mut b = TextBuffer::default();
        for c in ["h", "i"] {
            b.insert(c);
        }
        b.insert("\n");
        for c in ["y", "o"] {
            b.insert(c);
        }
        b.backspace();
        b.backspace();
        assert_eq!(b.text(), "hi\n");
        // 削除 2 つ → 入力 "yo" → 改行 → 入力 "hi"
        assert!(b.undo());
        assert_eq!(b.text(), "hi\nyo");
        assert!(b.undo());
        assert_eq!(b.text(), "hi\n");
        assert!(b.undo());
        assert_eq!(b.text(), "hi");
        assert!(b.undo());
        assert_eq!(b.text(), "");
        // カーソルを動かすと区切られる
        let mut b = TextBuffer::default();
        b.insert("a");
        b.insert("b");
        b.move_left(false);
        b.move_right(false);
        b.insert("c");
        assert!(b.undo());
        assert_eq!(b.text(), "ab");
        // 貼り付け（複数文字）は 1 つで、前後の入力とはまとまらない
        let mut b = TextBuffer::default();
        b.insert("a");
        b.insert("pasted");
        b.insert("b");
        assert!(b.undo());
        assert_eq!(b.text(), "apasted");
        assert!(b.undo());
        assert_eq!(b.text(), "a");
        // 選択を置き換える入力は区切られる
        let mut b = TextBuffer::default();
        b.insert("a");
        b.insert("b");
        b.select_all();
        b.insert("c");
        b.insert("d");
        assert!(b.undo());
        assert_eq!(b.text(), "ab");
    }

    #[test]
    fn a_composition_is_one_undo_step() {
        // mark → mark → 確定（insert）は 1 つ
        let mut b = at("x ", 2);
        b.mark(None, "n", None);
        b.mark(None, "に", None);
        b.insert("二");
        assert!(b.undo());
        assert_eq!(b.text(), "x ");
        assert!(b.redo());
        assert_eq!(b.text(), "x 二");
        // 範囲付きの確定（macOS）も 1 つ
        let mut b = at("x ", 2);
        b.mark(None, "に", None);
        b.mark(None, "にほ", None);
        let marked = b.marked().unwrap();
        b.replace(marked, "日本");
        assert_eq!(b.text(), "x 日本");
        assert!(b.undo());
        assert_eq!(b.text(), "x ");
        assert!(!b.undo());
        // 変換中の文字を空で置き換えて終える（Wayland の DeleteText）と、履歴は変わらない
        let mut b = at("x", 1);
        b.mark(None, "に", None);
        let marked = b.marked().unwrap();
        b.replace(marked, "");
        assert_eq!((b.text(), b.marked()), ("x", None));
        assert!(!b.undo());
        // その後の確定を undo しても、変換中だった文字は出ない
        b.mark(None, "ほ", None);
        b.insert("本");
        assert!(b.undo());
        assert_eq!(b.text(), "x");
        assert!(!b.undo());
        // DeleteText の直後に（変換し直さずに）確定が来ても同じ
        b.mark(None, "に", None);
        let marked = b.marked().unwrap();
        b.replace(marked, "");
        b.insert("二");
        assert!(b.undo());
        assert_eq!(b.text(), "x");
        assert!(!b.undo());
        // 捨てても履歴は変わらない
        b.mark(None, "に", None);
        b.discard_marked();
        assert!(!b.undo());
        // 変換中は undo しない
        b.insert("a");
        b.move_to(1, false);
        b.mark(None, "に", None);
        assert!(!b.undo());
        assert_eq!(b.text(), "xにa");
        // "ab" を打ってから変換を確定すると、1 つにまとまる（連続した入力）
        let mut b = TextBuffer::default();
        b.insert("a");
        b.insert("b");
        b.mark(None, "に", None);
        b.insert("二");
        b.mark(None, "ほ", None);
        b.insert("本");
        b.insert("c");
        assert!(b.undo());
        assert_eq!(b.text(), "");
        // カーソルを動かしてからの変換は別
        let mut b = TextBuffer::default();
        b.insert("a");
        b.move_to(0, false);
        b.mark(None, "に", None);
        b.unmark();
        assert_eq!(b.text(), "にa");
        assert!(b.undo());
        assert_eq!(b.text(), "a");
    }

    #[test]
    fn a_paste_is_its_own_undo_step() {
        // 1 文字の貼り付けも、前後の入力とまとめない
        let mut b = TextBuffer::default();
        b.insert("a");
        b.paste("b");
        b.insert("c");
        assert!(b.undo());
        assert_eq!(b.text(), "ab");
        assert!(b.undo());
        assert_eq!(b.text(), "a");
        // 選択を置き換える
        b.select_all();
        b.paste("xy");
        assert_eq!((b.text(), b.cursor()), ("xy", 2));
    }

    #[test]
    fn set_text_clears_the_history() {
        let mut b = TextBuffer::default();
        b.insert("draft");
        b.set_text("other");
        assert_eq!((b.text(), b.cursor()), ("other", 5));
        assert!(!b.undo() && !b.redo());
        b.insert("!");
        b.undo();
        b.set_text("");
        assert!(!b.redo());
        // 変換中でも捨てる
        b.mark(None, "に", None);
        b.set_text("x");
        assert_eq!((b.text(), b.marked()), ("x", None));
        b.insert("y");
        assert!(b.undo());
        assert_eq!(b.text(), "x");
    }

    #[test]
    fn history_is_capped() {
        let mut b = TextBuffer::default();
        for _ in 0..101 {
            b.insert("ab");
        }
        let mut undone = 0;
        while b.undo() {
            undone += 1;
        }
        assert_eq!(undone, 100);
        assert_eq!(b.text(), "ab");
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
        // 文字や割り当ての無いキーは入力ハンドラか親に任せる
        assert_eq!(key("a"), None);
        assert_eq!(key("shift-a"), None);
        assert_eq!(key("ctrl-b"), None);
        assert_eq!(key("secondary-b"), None);
        assert_eq!(key("secondary-z"), Some(EditKey::Undo));
        assert_eq!(key("secondary-shift-z"), Some(EditKey::Redo));
        // 単語の移動・削除と macOS の cmd の割り当ては edit_key_for_maps_platform_keys で確かめる
    }

    #[test]
    fn edit_key_for_maps_platform_keys() {
        let mac = |text: &str| edit_key_for(&Keystroke::parse(text).unwrap(), true);
        let linux = |text: &str| edit_key_for(&Keystroke::parse(text).unwrap(), false);
        use EditKey::*;
        // 単語の移動と削除: Linux は ctrl、macOS は alt
        for (is_mac, word) in [(false, "ctrl"), (true, "alt")] {
            let key = |rest: &str| {
                edit_key_for(
                    &Keystroke::parse(&format!("{word}-{rest}")).unwrap(),
                    is_mac,
                )
            };
            assert_eq!(key("left"), Some(WordLeft { extend: false }));
            assert_eq!(key("right"), Some(WordRight { extend: false }));
            assert_eq!(key("shift-left"), Some(WordLeft { extend: true }));
            assert_eq!(key("shift-right"), Some(WordRight { extend: true }));
            assert_eq!(key("backspace"), Some(DeleteWordBackward));
            assert_eq!(key("delete"), Some(DeleteWordForward));
            assert_eq!(key("shift-backspace"), Some(DeleteWordBackward));
            assert_eq!(key("shift-delete"), Some(DeleteWordForward));
            assert_eq!(key("up"), None);
            assert_eq!(key("enter"), None);
        }
        // もう一方の修飾キーでは単語にならない
        assert_eq!(linux("alt-left"), None);
        assert_eq!(linux("alt-backspace"), None);
        assert_eq!(mac("ctrl-left"), None);
        assert_eq!(mac("ctrl-backspace"), None);
        // 修飾キーは完全に一致するものだけ
        assert_eq!(linux("ctrl-alt-left"), None);
        assert_eq!(mac("alt-cmd-left"), None);
        assert_eq!(mac("ctrl-cmd-left"), None);
        // undo/redo（secondary）。Linux は ctrl-y も redo
        assert_eq!(linux("ctrl-z"), Some(Undo));
        assert_eq!(linux("ctrl-shift-z"), Some(Redo));
        assert_eq!(linux("ctrl-y"), Some(Redo));
        assert_eq!(linux("ctrl-alt-z"), None);
        assert_eq!(mac("cmd-z"), Some(Undo));
        assert_eq!(mac("cmd-shift-z"), Some(Redo));
        assert_eq!(mac("cmd-y"), None);
        assert_eq!(mac("ctrl-y"), None);
        assert_eq!(mac("ctrl-z"), None);
        assert_eq!(linux("cmd-z"), None);
        // macOS の cmd と矢印・backspace
        assert_eq!(mac("cmd-left"), Some(Home { extend: false }));
        assert_eq!(mac("cmd-right"), Some(End { extend: false }));
        assert_eq!(mac("cmd-shift-left"), Some(Home { extend: true }));
        assert_eq!(mac("cmd-shift-right"), Some(End { extend: true }));
        assert_eq!(mac("cmd-up"), Some(DocStart { extend: false }));
        assert_eq!(mac("cmd-down"), Some(DocEnd { extend: false }));
        assert_eq!(mac("cmd-shift-up"), Some(DocStart { extend: true }));
        assert_eq!(mac("cmd-shift-down"), Some(DocEnd { extend: true }));
        assert_eq!(mac("cmd-backspace"), Some(DeleteToRowStart));
        assert_eq!(mac("cmd-shift-backspace"), None);
        assert_eq!(linux("cmd-left"), None);
        assert_eq!(linux("cmd-up"), None);
        assert_eq!(linux("cmd-backspace"), None);
        assert_eq!(linux("ctrl-shift-up"), None);
        // 既存の割り当ては両方で同じ
        assert_eq!(linux("ctrl-a"), Some(SelectAll));
        assert_eq!(mac("cmd-v"), Some(Paste));
        assert_eq!(mac("left"), Some(Left { extend: false }));
        assert_eq!(linux("shift-home"), Some(Home { extend: true }));
        assert_eq!(linux("ctrl-shift-v"), None);
        assert_eq!(mac("cmd-shift-v"), None);
    }
}
