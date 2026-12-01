//! チャットの入力欄。複数行の編集・選択・コピーと貼り付け・IME を扱い、Enter で送信する。
//!
//! 文字列と選択は [`TextBuffer`] が持ち、このビューは折り返し（表示行）に依る移動・描画・
//! マウス・スクロール・IME の入力ハンドラを受け持つ。

use std::ops::Range;

use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, ContentMask, Context, DispatchPhase, Element,
    ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle,
    Focusable, Font, GlobalElementId, Hsla, KeyDownEvent, Keystroke, LayoutId, LineLayout,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render,
    ScrollWheelEvent, ShapedLine, SharedString, Style, Subscription, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, WrappedLine, div, fill, point, prelude::*, px,
    relative, rgb, size,
};

use crate::chat::{CompletionItem, Trigger};
use crate::completion::{self, CompletionMenu, Completions, token_at};
use crate::composer::{EditKey, TextBuffer, edit_key, normalize_newlines};
use crate::config::Config;
use crate::theme::UiColors;
use crate::utf16;

/// これより多い行はスクロールして見せる。
const MAX_LINES: usize = 8;
const CURSOR_WIDTH: f32 = 1.5;
/// 改行を選択したときに行末に足して見せる幅。
const NEWLINE_SELECTION_WIDTH: f32 = 4.0;
const SELECTION_OPACITY: f32 = 0.35;

/// 入力欄が親に知らせること。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerEvent {
    /// Enter が押された（空や空白だけでも）。送るかどうかは受け取った側が決め、
    /// 送るなら [`ComposerView::take`] で中身を取り出す。
    Submit,
    /// `@` の補完で、この label のファイルが選ばれた。入力欄は語を消しただけで、
    /// どう扱うか（チップにするなど）は受け取った側が決める。
    FilePicked(String),
    /// 入力ハンドラ（IME の確定・変換中の文字、文字のキー）に文字が届いた。使えないとき（書き込まない
    /// とき）も知らせる。Wayland の IME はキーの KeyDown を送らずに文字だけを送ることがあるので、
    /// 親はキーの代わりにこれで開いているメニューを閉じる。キーによる編集や [`ComposerView::set_text`] の
    /// ようなプログラムからの書き換えでは知らせない（それらでメニューを閉じないため）。
    TextInput,
}

/// 補完のポップアップの 1 行（親が描く）。
#[derive(Debug, Clone, PartialEq)]
pub struct CompletionRow {
    /// 一致の中の番号（[`ComposerView::accept_completion`] に渡す）。
    pub index: usize,
    pub label: SharedString,
    pub detail: Option<SharedString>,
    pub selected: bool,
}

/// IME の候補窓の位置に関わる状態（中身・選択・カーソルの行・スクロール）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImeState {
    version: u64,
    selection: Range<usize>,
    affinity: Affinity,
    scroll_top: Pixels,
}

/// ↑↓ の向き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Up,
    Down,
}

/// Home・End で移る表示行の端。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Start,
    End,
}

/// 折り返し位置のカーソルが、前の表示行の末尾（`Upstream`）と次の表示行の先頭
/// （`Downstream`）のどちらにあるか。同じバイトオフセットになるので区別して持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Affinity {
    Upstream,
    Downstream,
}

/// テキストのシェイプに使う見た目。キーや入力ハンドラからは継承したテキストスタイルが
/// 見えないので、描画したときのものを [`Layout`] に残して取り直しに使う。
#[derive(Clone)]
struct ShapeStyle {
    font: Font,
    font_size: Pixels,
    line_height: Pixels,
    color: Hsla,
}

/// 表示行。位置は `text` のバイトオフセット。
#[derive(Debug, Clone, Copy)]
struct Row {
    /// 論理行（`\n` 区切り）の番号。
    line: usize,
    /// 論理行の先頭のオフセット。
    line_start: usize,
    start: usize,
    end: usize,
    /// 表示行の先頭の、論理行の中での x。
    start_x: Pixels,
}

/// テキストを折り返したレイアウト。
#[derive(Clone)]
struct Layout {
    /// シェイプしたときの [`TextBuffer::version`]。
    version: u64,
    style: ShapeStyle,
    width: Option<Pixels>,
    /// 論理行ごとのシェイプ結果。
    lines: Vec<WrappedLine>,
    /// 表示行。空にはならない。
    rows: Vec<Row>,
    /// テキスト領域（描画したときの位置と大きさ）。
    bounds: Bounds<Pixels>,
}

/// シェイプする中身（[`TextBuffer`] のうちレイアウトに要るものだけ。計測のために複製する）。
#[derive(Clone)]
struct Content {
    text: SharedString,
    marked: Option<Range<usize>>,
    version: u64,
}

impl Content {
    fn of(buffer: &TextBuffer) -> Self {
        Self {
            text: SharedString::from(buffer.text().to_string()),
            marked: buffer.marked(),
            version: buffer.version(),
        }
    }
}

impl Layout {
    /// 計測・描画・取り直しのすべてがこれでシェイプする（折り返しを一致させるため）。
    fn build(
        content: &Content,
        style: ShapeStyle,
        width: Option<Pixels>,
        bounds: Bounds<Pixels>,
        window: &Window,
    ) -> Self {
        let lines = shape(&content.text, content.marked.clone(), &style, width, window);
        let rows = rows_of(&lines);
        Self {
            version: content.version,
            style,
            width,
            lines,
            rows,
            bounds,
        }
    }

    fn line_height(&self) -> Pixels {
        self.style.line_height
    }

    fn content_height(&self) -> Pixels {
        self.line_height() * self.rows.len() as f32
    }

    fn max_scroll(&self) -> Pixels {
        (self.content_height() - self.bounds.size.height).max(px(0.0))
    }

    fn text_len(&self) -> usize {
        self.rows.last().map_or(0, |row| row.end)
    }

    /// 次の表示行が同じ論理行の続き（折り返し）で、`row` の末尾から始まるか。
    fn wraps_after(&self, row: usize) -> bool {
        match (self.rows.get(row), self.rows.get(row + 1)) {
            (Some(row), Some(next)) => next.line == row.line,
            _ => false,
        }
    }

    /// `offset` を含む表示行。折り返し位置では `affinity` で前後を選ぶ。
    fn row_index(&self, offset: usize, affinity: Affinity) -> usize {
        let Some(index) = self
            .rows
            .iter()
            .position(|row| row.start <= offset && offset <= row.end)
        else {
            return self.rows.len().saturating_sub(1);
        };
        if affinity == Affinity::Downstream
            && offset == self.rows[index].end
            && self.wraps_after(index)
        {
            index + 1
        } else {
            index
        }
    }

    /// 表示行の中での `offset` の x。
    fn x_in_row(&self, row: &Row, offset: usize) -> Pixels {
        let Some(line) = self.lines.get(row.line) else {
            return px(0.0);
        };
        line.unwrapped_layout.x_for_index(offset - row.line_start) - row.start_x
    }

    /// テキスト領域の左上を原点とし、スクロールしていないときの `offset` の位置（行の上端）。
    fn position(&self, offset: usize, affinity: Affinity) -> Point<Pixels> {
        let index = self.row_index(offset, affinity);
        let row = &self.rows[index];
        let offset = offset.clamp(row.start, row.end);
        point(
            self.x_in_row(row, offset),
            self.line_height() * index as f32,
        )
    }

    /// 表示行 `index` の中で x に一番近い位置。
    fn hit_row(&self, index: usize, x: Pixels) -> (usize, Affinity) {
        let row = &self.rows[index];
        let offset = self.lines.get(row.line).map_or(row.start, |line| {
            closest_index(&line.unwrapped_layout, x + row.start_x) + row.line_start
        });
        let offset = offset.clamp(row.start, row.end);
        let affinity = if offset == row.end && self.wraps_after(index) {
            Affinity::Upstream
        } else {
            Affinity::Downstream
        };
        (offset, affinity)
    }

    /// スクロールしていないときのテキスト領域での位置に一番近い位置。上下の外は先頭・末尾。
    fn hit(&self, position: Point<Pixels>) -> (usize, Affinity) {
        if position.y < px(0.0) {
            return (0, Affinity::Downstream);
        }
        let index = (position.y / self.line_height()).floor() as usize;
        if index >= self.rows.len() {
            return (self.text_len(), Affinity::Downstream);
        }
        self.hit_row(index, position.x)
    }
}

/// テキストを論理行ごとにシェイプして折り返す。変換中の範囲には下線を引く。
fn shape(
    text: &SharedString,
    marked: Option<Range<usize>>,
    style: &ShapeStyle,
    width: Option<Pixels>,
    window: &Window,
) -> Vec<WrappedLine> {
    let run = text_run(text.len(), &style.font, style.color);
    let runs = match marked {
        Some(marked) => vec![
            TextRun {
                len: marked.start,
                ..run.clone()
            },
            TextRun {
                len: marked.len(),
                underline: Some(UnderlineStyle {
                    color: Some(style.color),
                    thickness: px(1.0),
                    wavy: false,
                }),
                ..run.clone()
            },
            TextRun {
                len: text.len() - marked.end,
                ..run
            },
        ],
        None => vec![run],
    };
    window
        .text_system()
        .shape_text(text.clone(), style.font_size, &runs, width, None)
        .map(|lines| lines.into_vec())
        .unwrap_or_default()
}

/// 論理行の中で x に一番近い文字の境界。gpui の `LineLayout::closest_index_for_x` は
/// 最後の文字の左端より右をすべて行末にするので、行末（行の幅）とも比べて選ぶ。
fn closest_index(line: &LineLayout, x: Pixels) -> usize {
    line.runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .map(|glyph| (glyph.index, glyph.position.x))
        .chain([(line.len, line.width)])
        .min_by(|(_, a), (_, b)| f32::from((*a - x).abs()).total_cmp(&f32::from((*b - x).abs())))
        .map_or(0, |(index, _)| index)
}

/// 論理行ごとのシェイプ結果から表示行を作る。空のテキストでも 1 行ある。
fn rows_of(lines: &[WrappedLine]) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut line_start = 0;
    for (line, wrapped) in lines.iter().enumerate() {
        let (mut start, mut start_x) = (0, px(0.0));
        for boundary in wrapped.wrap_boundaries() {
            let glyph = &wrapped.unwrapped_layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix];
            rows.push(Row {
                line,
                line_start,
                start: line_start + start,
                end: line_start + glyph.index,
                start_x,
            });
            (start, start_x) = (glyph.index, glyph.position.x);
        }
        rows.push(Row {
            line,
            line_start,
            start: line_start + start,
            end: line_start + wrapped.len(),
            start_x,
        });
        line_start += wrapped.len() + 1;
    }
    if rows.is_empty() {
        rows.push(Row {
            line: 0,
            line_start: 0,
            start: 0,
            end: 0,
            start_x: px(0.0),
        });
    }
    rows
}

pub struct ComposerView {
    focus_handle: FocusHandle,
    buffer: TextBuffer,
    colors: UiColors,
    affinity: Affinity,
    /// ↑↓ を続けたときに保つ x。横の移動や編集で忘れる。
    goal_x: Option<Pixels>,
    /// 前回描画したときのレイアウト。
    layout: Option<Layout>,
    /// テキスト領域の上端から隠れている高さ。
    scroll_top: Pixels,
    /// 次の描画でカーソルが見える位置までスクロールするか。編集・移動で立て、ホイールでは立てない。
    autoscroll: bool,
    /// マウスでドラッグして選択している途中か。
    dragging: bool,
    /// 書き込めるか。使えないときはキー・IME・マウスで書き込まず、プレースホルダを出す。
    enabled: bool,
    placeholder: SharedString,
    /// 前のフレームのカーソルまわりの状態。変わったら IME の候補窓の位置を更新させる。
    ime_state: Option<ImeState>,
    /// 補完の候補（プラグインが渡す）。
    completions: Completions,
    /// 開いている補完のポップアップ。
    completion_menu: Option<CompletionMenu>,
    /// Esc などで閉じた語の先頭。カーソルがその語にある間は開かない。
    dismissed: Option<usize>,
    /// 補完を使うか（親が、本文を書いているときだけ使う）。
    completion_enabled: bool,
    _blur: Subscription,
    /// キーの処理に届いたキー（テスト用）。親が capture で止めたキーが届かないことを確かめる。
    #[cfg(test)]
    received_keys: Vec<String>,
}

impl ComposerView {
    pub fn new(config: &Config, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        // フォーカスが移ると（ウィンドウが非アクティブになったときも）IME は変換中文字列を
        // 消しに来ないことがある。残すとキーを握りつぶし続け、戻ってから IME が変換中文字列を
        // 送り直すと二重になるので捨てる（TerminalView と同じ）
        // 補完のポップアップも閉じる（戻ったときに、語の外へ出て戻るまで出さない）
        let blur = cx.on_blur(&focus_handle, window, |this, _, cx| {
            this.buffer.discard_marked();
            this.refresh_completion();
            this.dismiss_completion();
            cx.notify();
        });
        Self {
            focus_handle,
            buffer: TextBuffer::default(),
            colors: config.theme.ui.clone(),
            affinity: Affinity::Downstream,
            goal_x: None,
            layout: None,
            scroll_top: px(0.0),
            autoscroll: false,
            dragging: false,
            enabled: true,
            placeholder: SharedString::default(),
            ime_state: None,
            completions: Completions::default(),
            completion_menu: None,
            dismissed: None,
            completion_enabled: true,
            _blur: blur,
            #[cfg(test)]
            received_keys: Vec::new(),
        }
    }

    /// 読み込み直した設定の配色に切り替える（文字の大きさは親から引き継ぐ）。
    pub fn apply_config(&mut self, config: &Config, cx: &mut Context<Self>) {
        self.colors = config.theme.ui.clone();
        cx.notify();
    }

    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    /// IME で変換中か。
    pub fn is_composing(&self) -> bool {
        self.buffer.marked().is_some()
    }

    /// 中身を取り出して空にする。変換中の文字は取り出さずに捨てる。
    pub fn take(&mut self, cx: &mut Context<Self>) -> String {
        self.buffer.discard_marked();
        let text = self.buffer.text().to_string();
        self.set_text(String::new(), cx);
        text
    }

    /// 中身を置き換え、カーソルを末尾に置く。変換中の文字は捨てる。
    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.buffer.set_text(&text);
        self.dragging = false;
        self.edited(cx);
        // 戻した下書きでは勝手に開かない（使えるか・補完が有効かに関係なく閉じた扱いにする）
        self.dismissed =
            token_at(self.buffer.text(), self.buffer.cursor()).map(|token| token.range.start);
        self.completion_menu = None;
    }

    /// `trigger` の補完の候補を置き換える。空なら消す。開いているポップアップも作り直す。
    pub fn set_completions(
        &mut self,
        trigger: Trigger,
        items: Vec<CompletionItem>,
        cx: &mut Context<Self>,
    ) {
        self.completions.set(trigger, items);
        self.refresh_completion();
        cx.notify();
    }

    /// 補完を使うかを切り替える。
    pub fn set_completion_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.completion_enabled != enabled {
            self.completion_enabled = enabled;
            self.refresh_completion();
            cx.notify();
        }
    }

    /// 補完のポップアップの trigger と、見せる行。開いていなければ `None`。
    pub fn completion_rows(&self) -> Option<(Trigger, Vec<CompletionRow>)> {
        let menu = self.completion_menu.as_ref()?;
        let trigger = menu.token().trigger;
        let items = self.completions.items(trigger);
        Some((
            trigger,
            menu.visible()
                .map(|index| {
                    let item = &items[menu.matches()[index]];
                    CompletionRow {
                        index,
                        label: item.label.clone().into(),
                        detail: item.detail.clone().map(Into::into),
                        selected: index == menu.selected(),
                    }
                })
                .collect(),
        ))
    }

    /// ポップアップの一致した label と選んでいる番号（テスト用）。
    #[cfg(test)]
    pub fn completion_labels(&self) -> Option<(Vec<String>, usize)> {
        let menu = self.completion_menu.as_ref()?;
        let items = self.completions.items(menu.token().trigger);
        let labels = menu
            .matches()
            .iter()
            .map(|&item| items[item].label.clone())
            .collect();
        Some((labels, menu.selected()))
    }

    /// ポップアップの `index` 番目（一致の中の番号）の候補を選ぶ。`/` は語を候補で置き換え、
    /// `@` は語を消して [`ComposerEvent::FilePicked`] で知らせる。開いていないか、範囲外なら
    /// 何もしない（描いた後に候補が変わった場合）。
    pub fn accept_completion(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(menu), Some(label)) = (&self.completion_menu, self.completion_label(index))
        else {
            return;
        };
        let token = menu.token();
        let (edit, picked) = match token.trigger {
            Trigger::Command => (completion::accept(self.buffer.text(), token, label), None),
            Trigger::File => (
                completion::remove(self.buffer.text(), token),
                Some(label.to_string()),
            ),
        };
        self.buffer.replace(edit.range, &edit.text);
        self.buffer.move_to(edit.cursor, false);
        self.edited(cx);
        if let Some(label) = picked {
            cx.emit(ComposerEvent::FilePicked(label));
        }
    }

    /// ポップアップの `index` 番目（一致の中の番号）の候補の label。
    fn completion_label(&self, index: usize) -> Option<&str> {
        let menu = self.completion_menu.as_ref()?;
        let item = *menu.matches().get(index)?;
        Some(&self.completions.items(menu.token().trigger)[item].label)
    }

    /// 語が、選んでいる `/` の候補をすでに入れたものと同じか（大文字小文字も区別する）。
    /// `@` は本文に残さず選ぶので、同じでも false。
    fn token_is_selected_command(&self) -> bool {
        let Some(menu) = &self.completion_menu else {
            return false;
        };
        let token = menu.token();
        if token.trigger != Trigger::Command {
            return false;
        }
        let typed = self.buffer.text()[token.range.clone()].strip_prefix(token.trigger.as_char());
        matches!(
            (typed, self.completion_label(menu.selected())),
            (Some(typed), Some(label)) if typed == label
        )
    }

    /// ポップアップを閉じ、カーソルの語では開かないようにする。開いていなければ何もしない。
    fn dismiss_completion(&mut self) {
        if let Some(menu) = self.completion_menu.take() {
            self.dismissed = Some(menu.token().range.start);
        }
    }

    /// 文字列・カーソル・状態からポップアップを作り直す。語と候補が前と同じなら選択を保つ。
    fn refresh_completion(&mut self) {
        let text = self.buffer.text();
        let token = if self.buffer.selection().is_empty() {
            token_at(text, self.buffer.cursor())
        } else {
            None
        };
        // 閉じた記憶は、ほかの条件で開かないときも先に更新する（選択・語の外で忘れる）
        let start = token.as_ref().map(|token| token.range.start);
        if self.dismissed != start {
            self.dismissed = None;
        }
        let token = token.filter(|token| {
            self.enabled
                && self.completion_enabled
                && !self.is_composing()
                && self.dismissed != Some(token.range.start)
        });
        let Some(token) = token else {
            self.completion_menu = None;
            return;
        };
        let generation = self.completions.generation(token.trigger);
        if let Some(menu) = &mut self.completion_menu
            && menu.generation() == generation
            && menu.token().same_query(&token)
        {
            // 語の後ろが変わっても、置き換える範囲は今の語にする
            menu.set_token(token);
            return;
        }
        let matches = self.completions.filter(token.trigger, &token.query);
        self.completion_menu = CompletionMenu::new(token, matches, generation);
    }

    /// ポップアップが開いているときのキー。扱ったら true。
    fn completion_key(
        &mut self,
        keystroke: &Keystroke,
        key: Option<EditKey>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = &mut self.completion_menu else {
            return false;
        };
        let selected = menu.selected();
        match key {
            // チャットビューの interrupt と同じく、Esc は修飾キーを見ない
            _ if keystroke.key == "escape" => self.dismiss_completion(),
            Some(EditKey::Up { extend: false }) => menu.select_previous(),
            Some(EditKey::Down { extend: false }) => menu.select_next(),
            Some(EditKey::Tab) => self.accept_completion(selected, cx),
            // 語が選んだコマンドそのものなら、入れずに送る
            Some(EditKey::Submit) if !self.token_is_selected_command() => {
                self.accept_completion(selected, cx)
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// 書き込めるかを切り替える。使えなくするときは変換中の文字を捨て、ドラッグを終える。
    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        if !enabled {
            self.buffer.discard_marked();
            self.dragging = false;
        }
        // 使えるように戻ったとき、カーソルが見える位置までスクロールし直す
        self.autoscroll = true;
        self.refresh_completion();
        cx.notify();
    }

    /// 空のときと使えないときに出す案内。
    pub fn set_placeholder(&mut self, placeholder: SharedString, cx: &mut Context<Self>) {
        if self.placeholder != placeholder {
            self.placeholder = placeholder;
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn colors(&self) -> &UiColors {
        &self.colors
    }

    #[cfg(test)]
    pub fn received_keys(&self) -> &[String] {
        &self.received_keys
    }

    #[cfg(test)]
    fn cursor(&self) -> usize {
        self.buffer.cursor()
    }

    #[cfg(test)]
    fn selection(&self) -> Range<usize> {
        self.buffer.selection()
    }

    #[cfg(test)]
    pub fn scroll_top(&self) -> Pixels {
        self.scroll_top
    }

    #[cfg(test)]
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    #[cfg(test)]
    pub fn placeholder(&self) -> &str {
        &self.placeholder
    }

    pub(crate) fn shows_placeholder(&self) -> bool {
        !self.enabled || self.buffer.text().is_empty()
    }

    /// 前回描画したときのカーソルの矩形（ウィンドウ座標）。描画と同じ計算で求める。
    /// 使えないときは描かないので `None`。
    #[cfg(test)]
    fn cursor_bounds(&self) -> Option<Bounds<Pixels>> {
        if !self.enabled {
            return None;
        }
        Some(self.cursor_position(self.layout.as_ref()?))
    }

    /// 今のテキストに合ったレイアウト。描画の後に編集されていれば、描画したときの見た目と幅で
    /// シェイプし直す（描画の前に複数のキーが届いても古い位置を使わない）。
    /// 一度も描画していなければ `None`（入力ハンドラは描画で登録され、フォーカスも描画の後に
    /// 入るので、実際には届かない）。
    fn fresh_layout(&mut self, window: &Window) -> Option<&Layout> {
        let layout = self.layout.as_mut()?;
        if layout.version != self.buffer.version() {
            *layout = Layout::build(
                &Content::of(&self.buffer),
                layout.style.clone(),
                layout.width,
                layout.bounds,
                window,
            );
        }
        self.layout.as_ref()
    }

    /// ウィンドウ座標に一番近い位置。
    fn hit(&mut self, position: Point<Pixels>, window: &Window) -> Option<(usize, Affinity)> {
        let scroll_top = self.scroll_top;
        let layout = self.fresh_layout(window)?;
        let local = position - layout.bounds.origin;
        Some(layout.hit(point(local.x, local.y + scroll_top)))
    }

    /// 文字列を変えた後に呼ぶ。
    fn edited(&mut self, cx: &mut Context<Self>) {
        self.moved(Affinity::Downstream, cx);
    }

    /// カーソルを動かした後に呼ぶ。縦の移動の後は呼んだ側が `goal_x` を戻す。
    /// IME の候補窓の位置は、次の描画で変化を見て更新させる。
    fn moved(&mut self, affinity: Affinity, cx: &mut Context<Self>) {
        self.affinity = affinity;
        self.goal_x = None;
        self.refresh_completion();
        self.autoscroll = true;
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(test)]
        self.received_keys.push(event.keystroke.unparse());
        // 使えないときはキーを扱わずに親（チャットビュー）に任せる
        if !self.enabled {
            return;
        }
        let keystroke = &event.keystroke;
        let key = edit_key(keystroke);
        // ctrl・cmd 付きで割り当ての無いキーは文字にしない（テスト環境や macOS では文字が付くことが
        // ある）。alt 付きは文字にしてよい（macOS の option で打つ文字）
        let modifiers = &keystroke.modifiers;
        let may_type = key.is_none() && !(modifiers.control || modifiers.platform);
        // 変換中のキーは IME のもの。伝播させると未処理キーとして入力ハンドラに文字が渡るので止める。
        // ただし Linux の gpui はデッドキー・Compose キーで合成した文字を、文字の付いたキーとして
        // 届ける。それは伝播させ、入力ハンドラに変換中の文字を置き換えて確定させる
        if self.is_composing() {
            if !(may_type && keystroke.key_char.is_some()) {
                cx.stop_propagation();
            }
            return;
        }
        // 補完のポップアップが出ていれば、Esc・↑↓・Tab・Enter はポップアップのもの
        if self.completion_key(keystroke, key, cx) {
            cx.stop_propagation();
            return;
        }
        let Some(key) = key else {
            // 文字を入れてよいキーは伝播させ、gpui が入力ハンドラに文字を渡す
            if !may_type {
                cx.stop_propagation();
            }
            return;
        };
        // テスト環境などでは Enter や Tab にも文字が付くので、扱ったキーは止める
        cx.stop_propagation();
        match key {
            // 押し続けたときのリピートでは送らない（リクエストへの答えで入力欄が使えるように
            // なった直後に、同じ Enter で空のメッセージを送ってしまわない）
            EditKey::Submit if event.is_held => {}
            EditKey::Submit => cx.emit(ComposerEvent::Submit),
            EditKey::Newline => {
                self.buffer.insert("\n");
                self.edited(cx);
            }
            EditKey::Left { extend } => {
                self.buffer.move_left(extend);
                self.moved(Affinity::Downstream, cx);
            }
            EditKey::Right { extend } => {
                self.buffer.move_right(extend);
                self.moved(Affinity::Downstream, cx);
            }
            EditKey::Up { extend } => self.move_vertically(Direction::Up, extend, window, cx),
            EditKey::Down { extend } => self.move_vertically(Direction::Down, extend, window, cx),
            EditKey::Home { extend } => self.move_to_row_edge(Edge::Start, extend, window, cx),
            EditKey::End { extend } => self.move_to_row_edge(Edge::End, extend, window, cx),
            EditKey::Backspace => {
                self.buffer.backspace();
                self.edited(cx);
            }
            EditKey::Delete => {
                self.buffer.delete();
                self.edited(cx);
            }
            EditKey::SelectAll => {
                self.buffer.select_all();
                self.moved(Affinity::Downstream, cx);
            }
            EditKey::Copy => {
                self.copy(cx);
            }
            EditKey::Cut => {
                if self.copy(cx) {
                    self.buffer.delete_selection();
                    self.edited(cx);
                }
            }
            EditKey::Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.buffer.paste(&normalize_newlines(&text));
                    self.edited(cx);
                }
            }
            EditKey::Tab | EditKey::Ignore => {}
            EditKey::WordLeft { extend } => {
                self.buffer.move_word_left(extend);
                self.moved(Affinity::Downstream, cx);
            }
            EditKey::WordRight { extend } => {
                self.buffer.move_word_right(extend);
                self.moved(Affinity::Downstream, cx);
            }
            EditKey::DeleteWordBackward => {
                self.buffer.delete_word_backward();
                self.edited(cx);
            }
            EditKey::DeleteWordForward => {
                self.buffer.delete_word_forward();
                self.edited(cx);
            }
            EditKey::DocStart { extend } => {
                self.buffer.move_to(0, extend);
                self.moved(Affinity::Downstream, cx);
            }
            EditKey::DocEnd { extend } => {
                self.buffer.move_to(self.buffer.text().len(), extend);
                self.moved(Affinity::Downstream, cx);
            }
            EditKey::DeleteToRowStart => self.delete_to_row_start(window, cx),
            EditKey::Undo => {
                if self.buffer.undo() {
                    self.edited(cx);
                }
            }
            EditKey::Redo => {
                if self.buffer.redo() {
                    self.edited(cx);
                }
            }
        }
    }

    /// 選択があれば消し、無ければカーソルの表示行の先頭まで消す。表示行の先頭にいれば前の書記素を
    /// 消す（改行の直後なら改行、折り返しなら前の表示行の最後の書記素）。
    fn delete_to_row_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (cursor, affinity) = (self.buffer.cursor(), self.affinity);
        let Some(layout) = self.fresh_layout(window) else {
            return;
        };
        let start = layout.rows[layout.row_index(cursor, affinity)].start;
        if start < cursor || !self.buffer.selection().is_empty() {
            self.buffer.delete_backward_to(start);
        } else {
            self.buffer.backspace();
        }
        self.edited(cx);
    }

    /// 選択をクリップボードに書く。選択が無ければ何もせず false。
    fn copy(&self, cx: &mut Context<Self>) -> bool {
        let selected = self.buffer.selected_text();
        if selected.is_empty() {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(selected.to_string()));
        true
    }

    /// 表示行を 1 つ上か下へ移る。最初の行の ↑ は先頭へ、最後の行の ↓ は末尾へ。
    /// 選択があり `extend` でなければ、↑ は選択の前の端、↓ は後ろの端から動く。
    fn move_vertically(
        &mut self,
        direction: Direction,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = self.buffer.selection();
        let (cursor, affinity) = if extend || selection.is_empty() {
            (self.buffer.cursor(), self.affinity)
        } else {
            match direction {
                Direction::Up => (selection.start, Affinity::Downstream),
                Direction::Down => (selection.end, Affinity::Downstream),
            }
        };
        let goal_x = self.goal_x;
        let Some(layout) = self.fresh_layout(window) else {
            return;
        };
        let index = layout.row_index(cursor, affinity);
        let x = goal_x.unwrap_or_else(|| layout.position(cursor, affinity).x);
        let (offset, affinity) = match direction {
            Direction::Down if index + 1 < layout.rows.len() => layout.hit_row(index + 1, x),
            Direction::Down => (layout.text_len(), Affinity::Downstream),
            Direction::Up if index > 0 => layout.hit_row(index - 1, x),
            Direction::Up => (0, Affinity::Downstream),
        };
        self.buffer.move_to(offset, extend);
        self.moved(affinity, cx);
        self.goal_x = Some(x);
    }

    /// 今の表示行の先頭（Home）か末尾（End）へ動かす。
    fn move_to_row_edge(
        &mut self,
        edge: Edge,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (cursor, affinity) = (self.buffer.cursor(), self.affinity);
        let Some(layout) = self.fresh_layout(window) else {
            return;
        };
        let index = layout.row_index(cursor, affinity);
        let row = layout.rows[index];
        let (offset, affinity) = match edge {
            Edge::End if layout.wraps_after(index) => (row.end, Affinity::Upstream),
            Edge::End => (row.end, Affinity::Downstream),
            Edge::Start => (row.start, Affinity::Downstream),
        };
        self.buffer.move_to(offset, extend);
        self.moved(affinity, cx);
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // ペインをアクティブにする親のハンドラにも届くよう、伝播は止めない
        window.focus(&self.focus_handle);
        if !self.enabled {
            return;
        }
        // 変換中なら、変換中の文字を残して変換を終えてから動かす（Linux の gpui がクリックの
        // 前に送る UnmarkText と同じ）。残したままだと次の変換が離れた位置を置き換える
        self.buffer.unmark();
        let Some((offset, affinity)) = self.hit(event.position, window) else {
            cx.notify();
            return;
        };
        self.buffer.move_to(offset, event.modifiers.shift);
        self.dragging = true;
        self.moved(affinity, cx);
    }

    /// ドラッグ中の移動。ボタンが離れていれば（up を受け取れなかったときも）ドラッグを終える。
    fn on_drag_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.dragging {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.dragging = false;
            return;
        }
        if let Some((offset, affinity)) = self.hit(event.position, window) {
            self.buffer.move_to(offset, true);
            self.moved(affinity, cx);
        }
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(layout) = &self.layout else {
            return;
        };
        let max = layout.max_scroll();
        // 内容が収まっていれば親に任せる
        if max <= px(0.0) {
            return;
        }
        cx.stop_propagation();
        let delta = event.delta.pixel_delta(layout.line_height()).y;
        let top = (self.scroll_top - delta).clamp(px(0.0), max);
        if top != self.scroll_top {
            self.scroll_top = top;
            cx.notify();
        }
    }

    /// 確定した幅でシェイプし直してレイアウトを残し、スクロール量を合わせ、描くものを返す。
    fn prepaint_text(
        &mut self,
        bounds: Bounds<Pixels>,
        style: ShapeStyle,
        window: &mut Window,
    ) -> TextPaint {
        let layout = Layout::build(
            &Content::of(&self.buffer),
            style,
            Some(bounds.size.width),
            bounds,
            window,
        );
        let line_height = layout.line_height();
        if self.autoscroll {
            self.autoscroll = false;
            let y = layout.position(self.buffer.cursor(), self.affinity).y;
            if y < self.scroll_top {
                self.scroll_top = y;
            } else if y + line_height > self.scroll_top + bounds.size.height {
                self.scroll_top = y + line_height - bounds.size.height;
            }
        }
        self.scroll_top = self.scroll_top.clamp(px(0.0), layout.max_scroll());
        // 中身・選択・スクロールが変わったら IME の候補窓の位置を更新させる（X11 は変換して
        // いない間の位置をこれでしか知らない）
        let ime_state = ImeState {
            version: self.buffer.version(),
            selection: self.buffer.selection(),
            affinity: self.affinity,
            scroll_top: self.scroll_top,
        };
        if self.ime_state.as_ref() != Some(&ime_state) {
            self.ime_state = Some(ime_state);
            window.invalidate_character_coordinates();
        }
        let paint = self.text_paint(&layout, window);
        self.layout = Some(layout);
        paint
    }

    /// 見えている論理行・選択・カーソル・プレースホルダ。使えないときはプレースホルダだけ。
    fn text_paint(&self, layout: &Layout, window: &mut Window) -> TextPaint {
        let bounds = layout.bounds;
        let line_height = layout.line_height();
        let selection_color = Hsla::from(rgb(self.colors.accent)).opacity(SELECTION_OPACITY);
        let cursor_color = rgb(self.colors.accent).into();
        let placeholder = self.shows_placeholder().then(|| {
            let run = text_run(
                self.placeholder.len(),
                &layout.style.font,
                rgb(self.colors.inactive_foreground).into(),
            );
            window.text_system().shape_line(
                self.placeholder.clone(),
                layout.style.font_size,
                &[run],
                None,
            )
        });
        if !self.enabled {
            return TextPaint {
                lines: Vec::new(),
                selections: Vec::new(),
                selection_color,
                cursor: None,
                cursor_color,
                placeholder,
                line_height,
            };
        }
        let top = |row: usize| bounds.top() + line_height * row as f32 - self.scroll_top;
        let mut lines = Vec::new();
        for (line, wrapped) in layout.lines.iter().enumerate() {
            let Some(first) = layout.rows.iter().position(|row| row.line == line) else {
                continue;
            };
            let y = top(first);
            let height = line_height * (wrapped.wrap_boundaries().len() + 1) as f32;
            if y + height >= bounds.top() && y <= bounds.bottom() {
                lines.push((wrapped.clone(), point(bounds.left(), y)));
            }
        }
        let selection = self.buffer.selection();
        let mut selections = Vec::new();
        if !selection.is_empty() {
            for (index, row) in layout.rows.iter().enumerate() {
                let (start, end) = (selection.start.max(row.start), selection.end.min(row.end));
                // 論理行の末尾の改行が選択に入っていれば、少し広げて見せる
                let newline = !layout.wraps_after(index)
                    && selection.start <= row.end
                    && row.end < selection.end;
                if start > end || (start == end && !newline) {
                    continue;
                }
                let left = layout.x_in_row(row, start);
                let mut right = layout.x_in_row(row, end);
                if newline {
                    right += px(NEWLINE_SELECTION_WIDTH);
                }
                selections.push(Bounds::new(
                    point(bounds.left() + left, top(index)),
                    size(right - left, line_height),
                ));
            }
        }
        let cursor = (selection.is_empty() && self.focus_handle.is_focused(window))
            .then(|| self.cursor_position(layout));
        TextPaint {
            lines,
            selections,
            selection_color,
            cursor,
            cursor_color,
            placeholder,
            line_height,
        }
    }

    fn cursor_position(&self, layout: &Layout) -> Bounds<Pixels> {
        let position = layout.position(self.buffer.cursor(), self.affinity);
        Bounds::new(
            layout.bounds.origin + point(position.x, position.y - self.scroll_top),
            size(px(CURSOR_WIDTH), layout.line_height()),
        )
    }
}

/// 飾りの無い文字の run。
fn text_run(len: usize, font: &Font, color: Hsla) -> TextRun {
    TextRun {
        len,
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

impl EventEmitter<ComposerEvent> for ComposerView {}

impl Focusable for ComposerView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// 範囲はすべて `text` の UTF-16 オフセット。
impl EntityInputHandler for ComposerView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.buffer.text();
        let bytes = utf16::range_to_bytes(text, range);
        *adjusted_range = Some(utf16::range_from_bytes(text, bytes.clone()));
        Some(text[bytes].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: utf16::range_from_bytes(self.buffer.text(), self.buffer.selection()),
            reversed: self.buffer.is_reversed(),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let marked = self.buffer.marked()?;
        Some(utf16::range_from_bytes(self.buffer.text(), marked))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.buffer.unmark();
        // 確定だけの経路（moved を通らない）でも、確定した語のポップアップを出す
        self.refresh_completion();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.emit(ComposerEvent::TextInput);
        // 使えないときは IME の確定も入れない
        if !self.enabled {
            return;
        }
        match range {
            Some(range) => {
                let range = utf16::range_to_bytes(self.buffer.text(), range);
                self.buffer.replace(range, text);
            }
            None => self.buffer.insert(text),
        }
        self.edited(cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.emit(ComposerEvent::TextInput);
        if !self.enabled {
            return;
        }
        let range = range.map(|range| utf16::range_to_bytes(self.buffer.text(), range));
        let selected = new_selected_range.map(|range| utf16::range_to_bytes(new_text, range));
        self.buffer.mark(range, new_text, selected);
        self.edited(cx);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let bytes = utf16::range_to_bytes(self.buffer.text(), range);
        // 空の範囲がカーソルなら、カーソルを描いている行で求める
        let affinity = if bytes.is_empty() && bytes.start == self.buffer.cursor() {
            self.affinity
        } else {
            Affinity::Downstream
        };
        let scroll_top = self.scroll_top;
        let layout = self.fresh_layout(window)?;
        let start = layout.position(bytes.start, affinity);
        let end = layout.position(bytes.end, affinity);
        let line_height = layout.line_height();
        let width = if end.y == start.y {
            (end.x - start.x).max(px(CURSOR_WIDTH))
        } else {
            px(CURSOR_WIDTH)
        };
        // Wayland は描画を待たずに候補窓の位置を聞くので、スクロールが追いつく前でも領域に収める
        let bottom = (element_bounds.size.height - line_height).max(px(0.0));
        let y = (start.y - scroll_top).clamp(px(0.0), bottom);
        let x = start.x.clamp(px(0.0), element_bounds.size.width);
        Some(Bounds::new(
            element_bounds.origin + point(x, y),
            size(width, line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let (offset, _) = self.hit(point, window)?;
        Some(utf16::from_byte(self.buffer.text(), offset))
    }
}

impl Render for ComposerView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("composer")
            .debug_selector(|| "composer".into())
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            // 枠と余白はチャットビューが描く
            .w_full()
            .text_color(rgb(self.colors.foreground))
            .child(
                div()
                    .debug_selector(|| "composer-text".into())
                    .w_full()
                    .child(ComposerText { view: cx.entity() }),
            )
    }
}

/// [`ComposerView::text_paint`] が返す、1 フレームで描くもの。
struct TextPaint {
    lines: Vec<(WrappedLine, Point<Pixels>)>,
    selections: Vec<Bounds<Pixels>>,
    selection_color: Hsla,
    cursor: Option<Bounds<Pixels>>,
    cursor_color: Hsla,
    placeholder: Option<ShapedLine>,
    line_height: Pixels,
}

/// 入力欄のテキスト領域。折り返した行数に合わせて（上限まで）高さが伸びる。
struct ComposerText {
    view: Entity<ComposerView>,
}

impl ComposerText {
    fn style(view: &ComposerView, window: &Window) -> ShapeStyle {
        // フォント・文字の大きさ・行の高さは親（チャットビュー）のテキストスタイルを引き継ぐ
        let text_style = window.text_style();
        let rem_size = window.rem_size();
        ShapeStyle {
            font: text_style.font(),
            font_size: text_style.font_size.to_pixels(rem_size),
            line_height: text_style.line_height_in_pixels(rem_size),
            color: rgb(view.colors.foreground).into(),
        }
    }
}

impl IntoElement for ComposerText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for ComposerText {
    type RequestLayoutState = ();
    type PrepaintState = TextPaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let view = self.view.read(cx);
        let content = Content::of(&view.buffer);
        let shape_style = Self::style(view, window);
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        // 幅が決まってから行数を数える。候補の幅で何度も呼ばれるので、ビューには残さない
        let layout_id =
            window.request_measured_layout(style, move |known, available, window, _| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let bounds = Bounds::default();
                let layout = Layout::build(&content, shape_style.clone(), width, bounds, window);
                let rows = layout.rows.len().clamp(1, MAX_LINES);
                size(
                    width.unwrap_or_default(),
                    layout.line_height() * rows as f32,
                )
            });
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let style = Self::style(self.view.read(cx), window);
        self.view
            .update(cx, |view, _| view.prepaint_text(bounds, style, window))
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        paint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.view.read(cx).focus_handle.clone();
        // IME の確定・変換中文字列をこの入力欄で受け取る
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );
        // ドラッグは入力欄の外へ出ても続けるので、hover に依らずに受ける
        let view = self.view.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                view.update(cx, |view, cx| view.on_drag_move(event, window, cx));
            }
        });
        let view = self.view.clone();
        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                view.update(cx, |view, _| view.dragging = false);
            }
        });
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for selection in &paint.selections {
                window.paint_quad(fill(*selection, paint.selection_color));
            }
            if let Some(placeholder) = &paint.placeholder {
                placeholder
                    .paint(bounds.origin, paint.line_height, window, cx)
                    .ok();
            }
            for (line, origin) in &paint.lines {
                line.paint(
                    *origin,
                    paint.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                )
                .ok();
            }
            if let Some(cursor) = paint.cursor {
                window.paint_quad(fill(cursor, paint.cursor_color));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        ClipboardItem, Entity, Keystroke, Modifiers, MouseButton, ScrollDelta, ScrollWheelEvent,
        TestAppContext, VisualTestContext, point, px,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Host が設定する文字の大きさと行の高さ（入力欄は親から引き継ぐ）。丸めの誤差が出ない値。
    const FONT_SIZE: f32 = 20.0;
    const LINE_HEIGHT: f32 = 30.0;
    /// テスト用テキストシステムの 1 文字の幅（文字の大きさ × 0.6）。
    const CHAR_WIDTH: f32 = FONT_SIZE * 0.6;

    /// 入力欄をウィンドウの下端に置く親。`width` を渡すとその幅に狭める。
    struct Host {
        composer: Entity<ComposerView>,
        width: Option<Pixels>,
        font_size: Pixels,
        /// 入力欄が止めずに伝播させたキー（bubble）。
        bubbled: Vec<String>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, _| {
                    this.bubbled.push(event.keystroke.unparse())
                }))
                .size_full()
                .flex()
                .flex_col()
                .justify_end()
                .text_size(self.font_size)
                .line_height(self.font_size * (LINE_HEIGHT / FONT_SIZE))
                .child(
                    div()
                        .when_some(self.width, |this, width| this.w(width))
                        .child(self.composer.clone()),
                )
        }
    }

    fn open(cx: &mut TestAppContext) -> (Entity<ComposerView>, &mut VisualTestContext) {
        open_with_width(cx, None)
    }

    /// テキスト領域に `chars` 文字だけ入る幅で開く。
    fn open_narrow(
        cx: &mut TestAppContext,
        chars: usize,
    ) -> (Entity<ComposerView>, &mut VisualTestContext) {
        // 入力欄は枠を持たないので、テキスト領域の幅がそのまま入力欄の幅になる
        let width = CHAR_WIDTH * chars as f32 + 0.5;
        open_with_width(cx, Some(px(width)))
    }

    fn open_with_width(
        cx: &mut TestAppContext,
        width: Option<Pixels>,
    ) -> (Entity<ComposerView>, &mut VisualTestContext) {
        let (host, cx) = cx.add_window_view(|window, cx| Host {
            composer: cx.new(|cx| ComposerView::new(&Config::default(), window, cx)),
            width,
            font_size: px(FONT_SIZE),
            bubbled: Vec::new(),
        });
        let composer = host.read_with(cx, |host, _| host.composer.clone());
        cx.update(|window, cx| window.focus(&composer.focus_handle(cx)));
        cx.run_until_parked();
        (composer, cx)
    }

    fn text(composer: &Entity<ComposerView>, cx: &mut VisualTestContext) -> String {
        composer.read_with(cx, |composer, _| composer.text().to_string())
    }

    fn cursor(composer: &Entity<ComposerView>, cx: &mut VisualTestContext) -> usize {
        composer.read_with(cx, |composer, _| composer.cursor())
    }

    fn selection(composer: &Entity<ComposerView>, cx: &mut VisualTestContext) -> Range<usize> {
        composer.read_with(cx, |composer, _| composer.selection())
    }

    fn scroll_top(composer: &Entity<ComposerView>, cx: &mut VisualTestContext) -> Pixels {
        composer.read_with(cx, |composer, _| composer.scroll_top())
    }

    /// IME の確定と同じ経路で文字列を入れる（`simulate_input` は `-` などを区切りとして扱うため）。
    fn type_text(composer: &Entity<ComposerView>, cx: &mut VisualTestContext, text: &str) {
        composer.update_in(cx, |composer, window, cx| {
            composer.replace_text_in_range(None, text, window, cx)
        });
        cx.run_until_parked();
    }

    fn set_preedit(composer: &Entity<ComposerView>, cx: &mut VisualTestContext, text: &str) {
        composer.update_in(cx, |composer, window, cx| {
            composer.replace_and_mark_text_in_range(None, text, None, window, cx)
        });
        cx.run_until_parked();
    }

    fn marked_range(
        composer: &Entity<ComposerView>,
        cx: &mut VisualTestContext,
    ) -> Option<Range<usize>> {
        composer.update_in(cx, |composer, window, cx| {
            composer.marked_text_range(window, cx)
        })
    }

    fn cursor_bounds(
        composer: &Entity<ComposerView>,
        cx: &mut VisualTestContext,
    ) -> Bounds<Pixels> {
        composer
            .read_with(cx, |composer, _| composer.cursor_bounds())
            .expect("cursor is painted")
    }

    fn text_area(cx: &mut VisualTestContext) -> Bounds<Pixels> {
        cx.debug_bounds("composer-text").expect("text area")
    }

    /// テキスト領域の `row` 行目（0 始まり）。
    fn row_of(bounds: Bounds<Pixels>, cx: &mut VisualTestContext) -> usize {
        let area = text_area(cx);
        ((bounds.center().y - area.top()) / line_height()).floor() as usize
    }

    fn line_height() -> Pixels {
        px(LINE_HEIGHT)
    }

    /// テキスト領域の `row` 行目・`col` 文字目の左端に近い位置。
    fn position(cx: &mut VisualTestContext, row: usize, col: f32) -> Point<Pixels> {
        let area = text_area(cx);
        point(
            area.left() + px(CHAR_WIDTH * col + 1.0),
            area.top() + line_height() * (row as f32 + 0.5),
        )
    }

    /// Enter で送られたときの入力欄の中身を集める。
    fn submitted(
        composer: &Entity<ComposerView>,
        cx: &mut VisualTestContext,
    ) -> Rc<RefCell<Vec<String>>> {
        let submitted = Rc::new(RefCell::new(Vec::new()));
        let sink = submitted.clone();
        cx.update(|_, cx| {
            cx.subscribe(composer, move |composer, event, cx| {
                if *event == ComposerEvent::Submit {
                    sink.borrow_mut().push(composer.read(cx).text().to_string())
                }
            })
            .detach()
        });
        submitted
    }

    /// `@` の候補で選ばれたファイルの label を集める。
    fn picked(
        composer: &Entity<ComposerView>,
        cx: &mut VisualTestContext,
    ) -> Rc<RefCell<Vec<String>>> {
        let picked = Rc::new(RefCell::new(Vec::new()));
        let sink = picked.clone();
        cx.update(|_, cx| {
            cx.subscribe(composer, move |_, event, _| {
                if let ComposerEvent::FilePicked(label) = event {
                    sink.borrow_mut().push(label.clone())
                }
            })
            .detach()
        });
        picked
    }

    fn shows_placeholder(composer: &Entity<ComposerView>, cx: &mut VisualTestContext) -> bool {
        composer.read_with(cx, |composer, _| composer.shows_placeholder())
    }

    #[gpui::test]
    fn typing_inserts_text_once(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        cx.simulate_input("ab");
        cx.simulate_keystrokes("shift-enter");
        cx.simulate_input("c");
        cx.simulate_keystrokes("tab");
        assert_eq!(text(&composer, cx), "ab\nc");
    }

    #[gpui::test]
    fn enter_emits_submit_and_keeps_the_text(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        let submitted = submitted(&composer, cx);
        // 空でも空白だけでも知らせる（送るかどうかは受け取った側が決める）
        cx.simulate_keystrokes("enter");
        cx.simulate_input("  ");
        cx.simulate_keystrokes("shift-enter enter");
        assert_eq!(*submitted.borrow(), ["", "  \n"]);
        cx.simulate_input("hi ");
        cx.simulate_keystrokes("enter");
        assert_eq!(submitted.borrow().last().unwrap(), "  \nhi ");
        // 押し続けたときのリピートでは知らせない
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
            is_held: true,
        });
        assert_eq!(submitted.borrow().len(), 3);
        // 中身は受け取った側が取り出す
        assert_eq!(text(&composer, cx), "  \nhi ");
        let taken = composer.update(cx, |composer, cx| composer.take(cx));
        assert_eq!(taken, "  \nhi ");
        assert_eq!(text(&composer, cx), "");
        assert!(shows_placeholder(&composer, cx));
    }

    #[gpui::test]
    fn take_and_set_text_reset_the_cursor_and_drop_the_preedit(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        for _ in 0..12 {
            cx.simulate_input("ab");
            cx.simulate_keystrokes("shift-enter");
        }
        set_preedit(&composer, cx, "に");
        // 変換中の文字は取り出さない
        let taken = composer.update(cx, |composer, cx| composer.take(cx));
        assert_eq!(taken, "ab\n".repeat(12));
        assert_eq!(marked_range(&composer, cx), None);
        cx.run_until_parked();
        assert_eq!(scroll_top(&composer, cx), px(0.0));
        // 戻すとカーソルは末尾にあり、見える位置までスクロールする
        composer.update(cx, |composer, cx| composer.set_text(taken.clone(), cx));
        cx.run_until_parked();
        assert_eq!(text(&composer, cx), taken);
        assert_eq!(cursor(&composer, cx), taken.len());
        assert_eq!(scroll_top(&composer, cx), line_height() * 5.0);
        // 変換中に置き換えても、変換中の文字は残らない
        set_preedit(&composer, cx, "に");
        composer.update(cx, |composer, cx| composer.set_text("x".into(), cx));
        assert_eq!(
            (text(&composer, cx), marked_range(&composer, cx)),
            ("x".into(), None)
        );
        assert!(!composer.read_with(cx, |composer, _| composer.is_composing()));
    }

    #[gpui::test]
    fn a_disabled_composer_takes_no_input(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        cx.simulate_input("ab");
        set_preedit(&composer, cx, "に");
        // 使えなくすると変換中の文字を捨て、プレースホルダを出す
        composer.update(cx, |composer, cx| {
            composer.set_placeholder("Answer the request above to type".into(), cx);
            composer.set_enabled(false, cx);
        });
        assert_eq!(
            (text(&composer, cx), marked_range(&composer, cx)),
            ("ab".into(), None)
        );
        assert!(shows_placeholder(&composer, cx));
        // キーは扱わずに伝播させ、入力ハンドラ・マウスからも書き込まない
        let submitted = submitted(&composer, cx);
        cx.simulate_keystrokes("backspace left enter");
        assert!(submitted.borrow().is_empty());
        composer.update_in(cx, |composer, window, cx| {
            composer.replace_text_in_range(None, "x", window, cx);
            composer.replace_and_mark_text_in_range(None, "に", None, window, cx);
        });
        assert_eq!(
            (text(&composer, cx), marked_range(&composer, cx)),
            ("ab".into(), None)
        );
        let at = position(cx, 0, 0.0);
        cx.simulate_click(at, Modifiers::none());
        assert_eq!(cursor(&composer, cx), 2);
        assert!(composer.read_with(cx, |composer, _| composer.cursor_bounds().is_none()));
        // 使えるように戻すと書ける
        composer.update(cx, |composer, cx| composer.set_enabled(true, cx));
        cx.simulate_input("c");
        assert_eq!(text(&composer, cx), "abc");
        assert!(!shows_placeholder(&composer, cx));
    }

    #[gpui::test]
    fn modified_keys_without_a_binding_do_not_type(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        cx.simulate_keystrokes("ctrl-q->q cmd-q->q");
        assert_eq!(text(&composer, cx), "");
        // alt 付きは伝播させる（macOS の option で打つ文字）。テスト環境では文字として入る
        cx.simulate_keystrokes("alt-e->é");
        assert_eq!(text(&composer, cx), "é");
    }

    #[gpui::test]
    fn a_dead_key_is_committed_by_the_composed_character(cx: &mut TestAppContext) {
        // Linux の gpui はデッドキー・Compose キーの途中を変換中の文字として渡し、合成した文字は
        // 文字の付いたキーとして届ける（伝播させれば入力ハンドラが確定として受け取る）
        let (composer, cx) = open(cx);
        cx.simulate_input("a");
        set_preedit(&composer, cx, "´");
        cx.simulate_keystrokes("e->é");
        assert_eq!(text(&composer, cx), "aé");
        assert_eq!(marked_range(&composer, cx), None);
        // 変換中でも、編集のキー（テスト環境では Enter・Tab にも文字が付く）と、ctrl・cmd 付きの
        // キーは IME のものとして止める
        set_preedit(&composer, cx, "´");
        cx.simulate_keystrokes("enter tab shift-enter escape ctrl-e->e cmd-e->e");
        assert_eq!(text(&composer, cx), "aé´");
        assert_eq!(marked_range(&composer, cx), Some(2..3));
        // alt 付きで文字の付くキー（macOS の option で打つ文字）は、通常と同じく文字として確定する
        cx.simulate_keystrokes("alt-e->é");
        assert_eq!(text(&composer, cx), "aéé");
        assert_eq!(marked_range(&composer, cx), None);
    }

    #[gpui::test]
    fn the_composer_draws_no_frame(cx: &mut TestAppContext) {
        let (_composer, cx) = open(cx);
        let composer = cx.debug_bounds("composer").expect("composer");
        assert_eq!(composer, text_area(cx));
    }

    #[gpui::test]
    fn the_line_height_follows_the_parent_text_style(cx: &mut TestAppContext) {
        let (host, cx) = cx.add_window_view(|window, cx| Host {
            composer: cx.new(|cx| ComposerView::new(&Config::default(), window, cx)),
            width: None,
            font_size: px(FONT_SIZE),
            bubbled: Vec::new(),
        });
        cx.run_until_parked();
        assert_eq!(text_area(cx).size.height, line_height());
        host.update(cx, |host, cx| {
            host.font_size = px(FONT_SIZE * 2.0);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(text_area(cx).size.height, line_height() * 2.0);
    }

    #[gpui::test]
    fn arrow_keys_and_selection_edit_the_text(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        cx.simulate_input("abcd");
        cx.simulate_keystrokes("left shift-left");
        assert_eq!(selection(&composer, cx), 2..3);
        cx.simulate_keystrokes("backspace");
        assert_eq!(text(&composer, cx), "abd");
        cx.simulate_keystrokes("left delete");
        assert_eq!(text(&composer, cx), "ad");
        cx.simulate_keystrokes("secondary-a");
        assert_eq!(selection(&composer, cx), 0..2);
        cx.simulate_input("z");
        assert_eq!(text(&composer, cx), "z");
    }

    #[gpui::test]
    fn up_and_down_move_between_lines_keeping_the_column(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        type_text(&composer, cx, "abcd\nx\nabcd");
        // 3 行目の列 3 から ↑ で 2 行目の末尾、もう一度 ↑ で 1 行目の列 3（目標の列を保つ）
        cx.simulate_keystrokes("left up");
        assert_eq!(cursor(&composer, cx), 6);
        cx.simulate_keystrokes("up");
        assert_eq!(cursor(&composer, cx), 3);
        // 先頭行の ↑ は先頭へ
        cx.simulate_keystrokes("up");
        assert_eq!(cursor(&composer, cx), 0);
        // 横に動かすと目標の列は今の列に変わる
        cx.simulate_keystrokes("right down down");
        assert_eq!(cursor(&composer, cx), 8);
        // 最終行の ↓ は末尾へ
        cx.simulate_keystrokes("down");
        assert_eq!(cursor(&composer, cx), 11);
        cx.simulate_keystrokes("shift-up");
        assert_eq!(selection(&composer, cx), 6..11);
    }

    #[gpui::test]
    fn a_trailing_newline_puts_the_cursor_on_an_empty_last_line(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        cx.simulate_input("ab");
        cx.simulate_keystrokes("shift-enter");
        assert_eq!(row_of(cursor_bounds(&composer, cx), cx), 1);
        cx.simulate_keystrokes("up");
        assert_eq!(cursor(&composer, cx), 0);
    }

    #[gpui::test]
    fn up_uses_a_fresh_layout_before_the_next_paint(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        cx.simulate_input("abc");
        cx.simulate_keystrokes("left left");
        // 描画を挟まずに続けて送る。古いレイアウト（"abc" の 1 行）のままなら ↑ は先頭へ行く
        cx.update(|window, cx| {
            for key in ["shift-enter", "x", "up"] {
                window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
            }
        });
        assert_eq!(text(&composer, cx), "a\nxbc");
        assert_eq!(cursor(&composer, cx), 1);
    }

    #[gpui::test]
    fn up_and_down_follow_soft_wrapped_lines(cx: &mut TestAppContext) {
        let (composer, cx) = open_narrow(cx, 4);
        type_text(&composer, cx, "abcdefghij");
        // "abcd" "efgh" "ij" の 3 行に折り返す
        cx.simulate_keystrokes("secondary-a left");
        assert_eq!(row_of(cursor_bounds(&composer, cx), cx), 0);
        cx.simulate_keystrokes("down");
        assert_eq!(cursor(&composer, cx), 4);
        assert_eq!(row_of(cursor_bounds(&composer, cx), cx), 1);
        cx.simulate_keystrokes("down");
        assert_eq!(cursor(&composer, cx), 8);
        assert_eq!(row_of(cursor_bounds(&composer, cx), cx), 2);
        cx.simulate_keystrokes("up up");
        assert_eq!(cursor(&composer, cx), 0);
    }

    #[gpui::test]
    fn home_and_end_go_to_the_ends_of_the_visual_line(cx: &mut TestAppContext) {
        let (composer, cx) = open_narrow(cx, 4);
        type_text(&composer, cx, "abcdefghij");
        cx.simulate_keystrokes("secondary-a left down right end");
        // 2 行目の末尾は 3 行目の先頭と同じ位置だが、2 行目に描く
        assert_eq!(cursor(&composer, cx), 8);
        assert_eq!(row_of(cursor_bounds(&composer, cx), cx), 1);
        cx.simulate_keystrokes("home");
        assert_eq!(cursor(&composer, cx), 4);
        assert_eq!(row_of(cursor_bounds(&composer, cx), cx), 1);
        cx.simulate_keystrokes("shift-end");
        assert_eq!(selection(&composer, cx), 4..8);
        cx.simulate_keystrokes("down home");
        assert_eq!(cursor(&composer, cx), 8);
        assert_eq!(row_of(cursor_bounds(&composer, cx), cx), 2);
    }

    /// この OS の単語の修飾キー。
    fn word_modifier() -> &'static str {
        if cfg!(target_os = "macos") {
            "alt"
        } else {
            "ctrl"
        }
    }

    #[gpui::test]
    fn word_keys_move_and_delete(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        let word = word_modifier();
        let keys = |cx: &mut VisualTestContext, keys: &str| {
            cx.simulate_keystrokes(&keys.replace("word", word));
        };
        type_text(&composer, cx, "foo bar.baz qux");
        keys(cx, "word-left");
        assert_eq!(cursor(&composer, cx), 12);
        keys(cx, "word-shift-left");
        assert_eq!(selection(&composer, cx), 4..12);
        // 選択があれば後ろの端から動く
        keys(cx, "word-right");
        assert_eq!(cursor(&composer, cx), 15);
        keys(cx, "word-backspace");
        assert_eq!(text(&composer, cx), "foo bar.baz ");
        keys(cx, "home word-delete");
        assert_eq!(
            (text(&composer, cx), cursor(&composer, cx)),
            (" bar.baz ".into(), 0)
        );
        keys(cx, "word-shift-right");
        assert_eq!(selection(&composer, cx), 0..8);
        // 消した単語は 1 回ずつ戻る（間でカーソルを動かした）
        keys(cx, "secondary-z");
        assert_eq!(text(&composer, cx), "foo bar.baz ");
        keys(cx, "secondary-z");
        assert_eq!(text(&composer, cx), "foo bar.baz qux");
    }

    #[gpui::test]
    fn undo_and_redo_keys(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        // 1 文字ずつ打った文字は 1 つにまとまる
        cx.simulate_input("ab");
        cx.simulate_keystrokes("shift-enter");
        cx.simulate_input("cd");
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(text(&composer, cx), "ab\n");
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(text(&composer, cx), "ab");
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(text(&composer, cx), "");
        cx.simulate_keystrokes("secondary-shift-z");
        assert_eq!(text(&composer, cx), "ab");
        if !cfg!(target_os = "macos") {
            cx.simulate_keystrokes("ctrl-y");
            assert_eq!(text(&composer, cx), "ab\n");
        }
        // 取り出したり置き換えたりした後は戻らない
        composer.update(cx, |composer, cx| composer.take(cx));
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(text(&composer, cx), "");
        composer.update(cx, |composer, cx| composer.set_text("draft".into(), cx));
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(text(&composer, cx), "draft");
        assert_eq!(cursor(&composer, cx), 5);
        // 1 文字の貼り付けも、前後に打った文字とは別に戻る
        composer.update(cx, |composer, cx| composer.set_text(String::new(), cx));
        cx.write_to_clipboard(ClipboardItem::new_string("b".into()));
        cx.simulate_input("a");
        cx.simulate_keystrokes("secondary-v");
        cx.simulate_input("c");
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(text(&composer, cx), "ab");
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(text(&composer, cx), "a");
    }

    #[gpui::test]
    fn platform_line_keys(cx: &mut TestAppContext) {
        let (composer, cx) = open_narrow(cx, 4);
        type_text(&composer, cx, "abcdefghij");
        // "abcd" "efgh" "ij" の 2 行目の途中
        let point = position(cx, 1, 2.0);
        cx.simulate_click(point, Modifiers::none());
        assert_eq!(cursor(&composer, cx), 6);
        if cfg!(target_os = "macos") {
            cx.simulate_keystrokes("cmd-right");
            assert_eq!(cursor(&composer, cx), 8);
            assert_eq!(row_of(cursor_bounds(&composer, cx), cx), 1);
            cx.simulate_keystrokes("cmd-left");
            assert_eq!(cursor(&composer, cx), 4);
            cx.simulate_keystrokes("cmd-shift-down");
            assert_eq!(selection(&composer, cx), 4..10);
            cx.simulate_keystrokes("cmd-up");
            assert_eq!(selection(&composer, cx), 0..0);
            // 3 行目の先頭では、前の表示行の最後の書記素を消す
            cx.simulate_keystrokes("cmd-down left left cmd-backspace");
            assert_eq!(text(&composer, cx), "abcdefgij");
        } else {
            // macOS 以外では cmd の割り当ては無く、文字も入らない
            cx.simulate_keystrokes("cmd-right cmd-up cmd-backspace");
            assert_eq!(
                (text(&composer, cx), cursor(&composer, cx)),
                ("abcdefghij".into(), 6)
            );
        }
    }

    fn delete_to_row_start(composer: &Entity<ComposerView>, cx: &mut VisualTestContext) {
        composer.update_in(cx, |composer, window, cx| {
            composer.delete_to_row_start(window, cx)
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn delete_to_row_start_removes_the_visual_line_before_the_cursor(cx: &mut TestAppContext) {
        let (composer, cx) = open_narrow(cx, 4);
        type_text(&composer, cx, "abcdefghij");
        // "abcd" "efgh" "ij" の 2 行目の途中から、その表示行の先頭まで
        let point = position(cx, 1, 2.0);
        cx.simulate_click(point, Modifiers::none());
        delete_to_row_start(&composer, cx);
        assert_eq!(
            (text(&composer, cx), cursor(&composer, cx)),
            ("abcdghij".into(), 4)
        );
        // 折り返した表示行の先頭では、前の表示行の最後の書記素を消す
        assert_eq!(row_of(cursor_bounds(&composer, cx), cx), 1);
        delete_to_row_start(&composer, cx);
        assert_eq!(
            (text(&composer, cx), cursor(&composer, cx)),
            ("abcghij".into(), 3)
        );
        // 続けて消したものは 1 回の undo で戻る
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(text(&composer, cx), "abcdefghij");
        // 改行の直後では改行を消す
        composer.update(cx, |composer, cx| composer.set_text("ab\ncd".into(), cx));
        cx.run_until_parked();
        delete_to_row_start(&composer, cx);
        assert_eq!(text(&composer, cx), "ab\n");
        delete_to_row_start(&composer, cx);
        assert_eq!(text(&composer, cx), "ab");
        delete_to_row_start(&composer, cx);
        assert_eq!(text(&composer, cx), "");
        // 先頭では何もしない
        delete_to_row_start(&composer, cx);
        assert_eq!(text(&composer, cx), "");
        // 選択があれば選択を消す
        type_text(&composer, cx, "abc");
        cx.simulate_keystrokes("shift-left");
        delete_to_row_start(&composer, cx);
        assert_eq!(text(&composer, cx), "ab");
    }

    /// 入力欄が知らせたイベントを集める。
    fn events(
        composer: &Entity<ComposerView>,
        cx: &mut VisualTestContext,
    ) -> Rc<RefCell<Vec<ComposerEvent>>> {
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(composer, move |_, event, _| {
                sink.borrow_mut().push(event.clone())
            })
            .detach()
        });
        events
    }

    #[gpui::test]
    fn input_handler_writes_emit_text_input(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        let events = events(&composer, cx);
        type_text(&composer, cx, "a");
        assert_eq!(*events.borrow(), [ComposerEvent::TextInput]);
        set_preedit(&composer, cx, "に");
        assert_eq!(*events.borrow(), vec![ComposerEvent::TextInput; 2]);
        // キーの編集やプログラムからの書き換えでは知らせない
        composer.update(cx, |composer, cx| composer.set_text("xy".into(), cx));
        cx.simulate_keystrokes("backspace left secondary-z");
        assert_eq!(*events.borrow(), vec![ComposerEvent::TextInput; 2]);
        // 使えないときも知らせる（書き込みはしない）
        composer.update(cx, |composer, cx| composer.set_enabled(false, cx));
        type_text(&composer, cx, "b");
        set_preedit(&composer, cx, "に");
        assert_eq!(*events.borrow(), vec![ComposerEvent::TextInput; 4]);
        assert_eq!(text(&composer, cx), "xy");
    }

    #[gpui::test]
    fn copy_cut_and_paste_use_the_clipboard(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        cx.write_to_clipboard(ClipboardItem::new_string("keep".into()));
        type_text(&composer, cx, "one\ntwo");
        // 選択が無ければコピーも切り取りもしない
        cx.simulate_keystrokes("secondary-c secondary-x");
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("keep".into())
        );
        assert_eq!(text(&composer, cx), "one\ntwo");
        cx.simulate_keystrokes("secondary-a secondary-c");
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("one\ntwo".into())
        );
        cx.simulate_keystrokes("secondary-x");
        assert_eq!(text(&composer, cx), "");
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("one\ntwo".into())
        );
        cx.write_to_clipboard(ClipboardItem::new_string("a\r\nb\rc".into()));
        cx.simulate_keystrokes("secondary-v");
        assert_eq!(text(&composer, cx), "a\nb\nc");
    }

    #[gpui::test]
    fn ime_preedit_is_shown_and_committed(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        let submitted = submitted(&composer, cx);
        type_text(&composer, cx, "日😀");
        set_preedit(&composer, cx, "にほ");
        // UTF-16 で "日" は 1、"😀" は 2
        assert_eq!(marked_range(&composer, cx), Some(3..5));
        assert!(!composer.read_with(cx, |composer, _| composer.shows_placeholder()));
        let (selected, range_text) = composer.update_in(cx, |composer, window, cx| {
            let selected = composer.selected_text_range(false, window, cx).unwrap();
            let mut adjusted = None;
            let text = composer.text_for_range(1..5, &mut adjusted, window, cx);
            (selected.range, (text, adjusted))
        });
        assert_eq!(selected, 5..5);
        assert_eq!(range_text, (Some("😀にほ".to_string()), Some(1..5)));
        // 変換中のキーは IME のもの
        cx.simulate_keystrokes("enter left backspace");
        assert!(submitted.borrow().is_empty());
        assert_eq!(text(&composer, cx), "日😀にほ");
        assert_eq!(marked_range(&composer, cx), Some(3..5));
        // 範囲を指定して確定する
        composer.update_in(cx, |composer, window, cx| {
            composer.replace_text_in_range(Some(3..5), "日本", window, cx)
        });
        assert_eq!(text(&composer, cx), "日😀日本");
        assert_eq!(marked_range(&composer, cx), None);
        cx.simulate_keystrokes("backspace");
        assert_eq!(text(&composer, cx), "日😀日");
        // 確定せずに変換を終えると、変換中の文字は残る
        set_preedit(&composer, cx, "か");
        composer.update_in(cx, |composer, window, cx| composer.unmark_text(window, cx));
        assert_eq!(
            (text(&composer, cx), marked_range(&composer, cx)),
            ("日😀日か".into(), None)
        );
    }

    #[gpui::test]
    fn losing_focus_or_deactivating_discards_preedit(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        // 非アクティブなウィンドウではフォーカスの変化が通知されない
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        type_text(&composer, cx, "日");
        set_preedit(&composer, cx, "にほん");
        cx.update(|window, _| window.blur());
        cx.run_until_parked();
        assert_eq!(
            (text(&composer, cx), marked_range(&composer, cx)),
            ("日".into(), None)
        );
        // 戻った後に IME が送り直しても二重にならない
        cx.update(|window, cx| window.focus(&composer.focus_handle(cx)));
        set_preedit(&composer, cx, "にほんご");
        assert_eq!(text(&composer, cx), "日にほんご");
        type_text(&composer, cx, "日本語");
        assert_eq!(text(&composer, cx), "日日本語");
        let submitted = submitted(&composer, cx);
        cx.simulate_keystrokes("enter");
        assert_eq!(*submitted.borrow(), ["日日本語"]);

        // ウィンドウが非アクティブになったときも捨てる
        set_preedit(&composer, cx, "か");
        cx.deactivate_window();
        cx.run_until_parked();
        assert_eq!(
            (text(&composer, cx), marked_range(&composer, cx)),
            ("日日本語".into(), None)
        );
    }

    #[gpui::test]
    fn bounds_for_range_is_at_the_marked_text(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        for _ in 0..12 {
            cx.simulate_input("ab");
            cx.simulate_keystrokes("shift-enter");
        }
        set_preedit(&composer, cx, "にほん");
        let area = text_area(cx);
        let marked = composer.update_in(cx, |composer, window, cx| {
            let start = composer.marked_text_range(window, cx).unwrap().start;
            composer.bounds_for_range(start..start, area, window, cx)
        });
        let marked = marked.unwrap();
        // スクロールして最後の行が見えている。変換中範囲の先頭は最後の行の左端
        assert!(area.contains(&marked.origin), "{marked:?} in {area:?}");
        assert_eq!(row_of(marked, cx), MAX_LINES - 1);
        assert!(marked.left() - area.left() < px(1.0));
        // カーソルの位置も見えている領域の中
        let caret = composer.update_in(cx, |composer, window, cx| {
            let cursor = composer
                .selected_text_range(false, window, cx)
                .unwrap()
                .range;
            composer.bounds_for_range(cursor, area, window, cx)
        });
        let caret = caret.unwrap();
        assert!(area.contains(&caret.origin));
        assert!(caret.left() - area.left() > px(CHAR_WIDTH * 2.5));
        // ホイールで 2 行戻すと、9 行目（0 始まりで 8）は見えている 6 行目（同 5）にある。
        // 領域に収める丸めに頼らない位置で、スクロールを引いていることを確かめる
        wheel(cx, 2.0);
        assert_eq!(scroll_top(&composer, cx), line_height() * 3.0);
        let ninth = composer.update_in(cx, |composer, window, cx| {
            composer.bounds_for_range(24..24, area, window, cx)
        });
        assert_eq!(row_of(ninth.unwrap(), cx), 5);
    }

    #[gpui::test]
    fn ime_ranges_are_converted_from_utf16(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        type_text(&composer, cx, "日😀");
        // 範囲と、変換中の文字の中でのカーソルを UTF-16 で受け取る
        let selected = composer.update_in(cx, |composer, window, cx| {
            composer.replace_and_mark_text_in_range(Some(3..3), "にほん", Some(1..1), window, cx);
            composer
                .selected_text_range(false, window, cx)
                .unwrap()
                .range
        });
        assert_eq!(marked_range(&composer, cx), Some(3..6));
        assert_eq!(selected, 4..4);
        assert_eq!(text(&composer, cx), "日😀にほん");
    }

    #[gpui::test]
    fn character_index_for_point_is_in_utf16(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        // "日" は 1 文字分、"😀" は 2 文字分の幅
        type_text(&composer, cx, "日😀ab");
        let at = position(cx, 0, 3.0);
        let index = composer.update_in(cx, |composer, window, cx| {
            composer.character_index_for_point(at, window, cx)
        });
        assert_eq!(index, Some(3));
        // スクロールした状態でも、見えている行で答える
        type_text(&composer, cx, &"\nab".repeat(12));
        assert_eq!(scroll_top(&composer, cx), line_height() * 5.0);
        let at = position(cx, 0, 0.0);
        let index = composer.update_in(cx, |composer, window, cx| {
            composer.character_index_for_point(at, window, cx)
        });
        // 6 行目（0 始まりで 5）の先頭: "日😀ab" の 5 単位と、"\nab" 4 つ分の 12 単位と改行 1
        assert_eq!(index, Some(5 + 3 * 4 + 1));
    }

    #[gpui::test]
    fn editing_forgets_the_goal_column(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        type_text(&composer, cx, "abcd\na\nabcd");
        // 3 行目の末尾（列 4）から ↑ で 2 行目の末尾（列 1）
        cx.simulate_keystrokes("up");
        assert_eq!(cursor(&composer, cx), 6);
        // 文字を打つと列 2 が新しい基準になる（列 4 のままなら 3 行目の末尾へ行く）
        cx.simulate_input("z");
        cx.simulate_keystrokes("down");
        assert_eq!(cursor(&composer, cx), "abcd\naz\nab".len());
    }

    #[gpui::test]
    fn up_and_down_start_from_the_ends_of_the_selection(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        type_text(&composer, cx, "abcd\nabcd\nabcd");
        // 全選択（カーソルは末尾）から ↑ は選択の前の端から動くので、先頭行の ↑ で先頭へ
        cx.simulate_keystrokes("secondary-a up");
        assert_eq!(selection(&composer, cx), 0..0);
        // ↓ は選択の後ろの端から動く
        cx.simulate_keystrokes("shift-right down");
        assert_eq!(selection(&composer, cx), 6..6);
    }

    #[gpui::test]
    fn the_input_grows_up_to_the_maximum_height_and_scrolls(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        let height = |cx: &mut VisualTestContext| text_area(cx).size.height;
        assert_eq!(height(cx), line_height());
        cx.simulate_input("a");
        cx.simulate_keystrokes("shift-enter");
        assert_eq!(height(cx), line_height() * 2.0);
        for _ in 2..MAX_LINES {
            cx.simulate_keystrokes("shift-enter");
        }
        // 8 行ちょうどならスクロールしない
        assert_eq!(height(cx), line_height() * MAX_LINES as f32);
        assert_eq!(scroll_top(&composer, cx), px(0.0));
        // 9 行目からは高さを保ったままスクロールし、カーソルのある最後の行が見える
        cx.simulate_keystrokes("shift-enter");
        assert_eq!(height(cx), line_height() * MAX_LINES as f32);
        assert_eq!(scroll_top(&composer, cx), line_height());
        assert_eq!(row_of(cursor_bounds(&composer, cx), cx), MAX_LINES - 1);
        // 先頭へ戻るとスクロールも戻る
        cx.simulate_keystrokes("up up up up up up up up up");
        assert_eq!(cursor(&composer, cx), 0);
        assert_eq!(scroll_top(&composer, cx), px(0.0));
    }

    fn wheel(cx: &mut VisualTestContext, lines: f32) {
        let position = text_area(cx).center();
        cx.simulate_event(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Lines(point(0.0, lines)),
            ..Default::default()
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn wheel_scrolls_without_being_undone(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        // 内容が収まっていれば動かない
        cx.simulate_input("a");
        wheel(cx, 1.0);
        assert_eq!(scroll_top(&composer, cx), px(0.0));
        for _ in 0..11 {
            cx.simulate_keystrokes("shift-enter");
        }
        // 12 行のうち最後の 8 行が見えている
        let bottom = line_height() * 4.0;
        assert_eq!(scroll_top(&composer, cx), bottom);
        // 上へ 1 行回すと（カーソルは末尾のままでも）描き直した後もその位置に留まる
        wheel(cx, 1.0);
        let scrolled = scroll_top(&composer, cx);
        assert_eq!(scrolled, bottom - line_height());
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(scroll_top(&composer, cx), scrolled);
        // 上端・下端で止まる
        wheel(cx, 100.0);
        assert_eq!(scroll_top(&composer, cx), px(0.0));
        wheel(cx, -100.0);
        assert_eq!(scroll_top(&composer, cx), bottom);
        // 入力するとカーソルが見える位置へ戻る
        wheel(cx, 100.0);
        cx.simulate_input("b");
        assert_eq!(scroll_top(&composer, cx), bottom);
    }

    #[gpui::test]
    fn clicking_and_dragging_select_text(cx: &mut TestAppContext) {
        let (composer, cx) = open_narrow(cx, 4);
        type_text(&composer, cx, "abcdefghij");
        // クリックでカーソルを置く
        let at = position(cx, 0, 1.0);
        cx.simulate_click(at, Modifiers::none());
        assert_eq!(selection(&composer, cx), 1..1);
        // Shift+クリックで選択を広げる
        let at = position(cx, 2, 1.0);
        cx.simulate_click(at, Modifiers::shift());
        assert_eq!(selection(&composer, cx), 1..9);
        // 2 行目の左端は 2 行目の先頭、1 行目の右端は 1 行目の末尾
        let at = position(cx, 1, 0.0);
        cx.simulate_click(at, Modifiers::none());
        assert_eq!(cursor(&composer, cx), 4);
        assert_eq!(row_of(cursor_bounds(&composer, cx), cx), 1);
        let at = position(cx, 0, 3.9);
        cx.simulate_click(at, Modifiers::none());
        assert_eq!(cursor(&composer, cx), 4);
        assert_eq!(row_of(cursor_bounds(&composer, cx), cx), 0);

        // ドラッグで選択する。領域の中の別の位置まで
        let start = position(cx, 1, 1.0);
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        let inside = position(cx, 2, 1.0);
        cx.simulate_mouse_move(inside, Some(MouseButton::Left), Modifiers::none());
        assert_eq!(selection(&composer, cx), 5..9);
        // 領域の外まで引くと先頭・末尾まで
        let below = text_area(cx).bottom_left() + point(px(1.0), px(40.0));
        cx.simulate_mouse_move(below, Some(MouseButton::Left), Modifiers::none());
        assert_eq!(selection(&composer, cx), 5..10);
        let above = text_area(cx).origin - point(px(0.0), px(40.0));
        cx.simulate_mouse_move(above, Some(MouseButton::Left), Modifiers::none());
        assert_eq!(selection(&composer, cx), 0..5);
        // 外で離した後は、ボタンを押さずに動かしても選択は変わらない
        cx.simulate_mouse_up(above, MouseButton::Left, Modifiers::none());
        let at = position(cx, 2, 1.0);
        cx.simulate_mouse_move(at, None, Modifiers::none());
        assert_eq!(selection(&composer, cx), 0..5);
        // up を受け取れなかったときも、ボタンを押していなければドラッグは終わっている
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        let at = position(cx, 2, 1.0);
        cx.simulate_mouse_move(at, None, Modifiers::none());
        assert_eq!(selection(&composer, cx), 5..5);

        // 変換中にクリックすると変換を終え、文字は残る
        set_preedit(&composer, cx, "に");
        let at = position(cx, 0, 0.0);
        cx.simulate_click(at, Modifiers::none());
        assert_eq!(marked_range(&composer, cx), None);
        assert_eq!(text(&composer, cx), "abcdeにfghij");
        assert_eq!(cursor(&composer, cx), 0);
    }

    #[gpui::test]
    fn placeholder_is_shown_only_when_empty(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        // 非アクティブなウィンドウではフォーカスの変化が通知されない
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert!(shows_placeholder(&composer, cx));
        cx.simulate_input("a");
        assert!(!shows_placeholder(&composer, cx));
        cx.simulate_keystrokes("backspace");
        assert!(shows_placeholder(&composer, cx));
        // 変換中の文字があれば出さず、捨てると出す
        set_preedit(&composer, cx, "に");
        assert!(!shows_placeholder(&composer, cx));
        cx.update(|window, _| window.blur());
        cx.run_until_parked();
        assert!(shows_placeholder(&composer, cx));
    }

    #[gpui::test]
    fn apply_config_changes_colors(cx: &mut TestAppContext) {
        let (composer, cx) = open(cx);
        assert_eq!(
            composer.read_with(cx, |composer, _| composer.colors().clone()),
            Config::default().theme.ui
        );
        let light = Config {
            theme: crate::theme::builtin("kugutsu-light").unwrap().clone(),
            ..Config::default()
        };
        composer.update(cx, |composer, cx| composer.apply_config(&light, cx));
        assert_eq!(
            composer.read_with(cx, |composer, _| composer.colors().clone()),
            light.theme.ui
        );
    }

    mod completion {
        use super::*;
        use crate::chat::{CompletionItem, Trigger};
        use crate::completion::VISIBLE_ROWS;

        fn items(labels: &[&str]) -> Vec<CompletionItem> {
            labels.iter().map(|&label| label.into()).collect()
        }

        fn set_items(
            composer: &Entity<ComposerView>,
            cx: &mut VisualTestContext,
            trigger: Trigger,
            labels: &[&str],
        ) {
            composer.update(cx, |composer, cx| {
                composer.set_completions(trigger, items(labels), cx)
            });
            cx.run_until_parked();
        }

        /// 入力欄を開き、`@` にファイル、`/` にコマンドの候補を渡す。
        fn open_with_items(
            cx: &mut TestAppContext,
        ) -> (Entity<ComposerView>, &mut VisualTestContext) {
            let (composer, cx) = open(cx);
            set_items(
                &composer,
                cx,
                Trigger::File,
                &["src/main.rs", "src/lib.rs", "README.md"],
            );
            set_items(&composer, cx, Trigger::Command, &["compact", "review"]);
            (composer, cx)
        }

        /// 開いているポップアップの一致した label と、選んでいる番号。
        fn menu(
            composer: &Entity<ComposerView>,
            cx: &mut VisualTestContext,
        ) -> Option<(Vec<String>, usize)> {
            composer.read_with(cx, |composer, _| composer.completion_labels())
        }

        fn is_open(composer: &Entity<ComposerView>, cx: &mut VisualTestContext) -> bool {
            menu(composer, cx).is_some()
        }

        fn keys(cx: &mut VisualTestContext, keys: &str) {
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
        }

        /// 入力欄が伝播させ、親が受け取ったキー。
        fn bubbled(cx: &mut VisualTestContext) -> Vec<String> {
            cx.update(|window, cx| {
                window
                    .root::<Host>()
                    .flatten()
                    .expect("the window shows the host")
                    .read(cx)
                    .bubbled
                    .clone()
            })
        }

        fn labels(labels: &[&str]) -> Vec<String> {
            labels.iter().map(|label| label.to_string()).collect()
        }

        #[gpui::test]
        fn a_trigger_with_candidates_opens_the_menu_and_typing_filters_it(cx: &mut TestAppContext) {
            let (composer, cx) = open(cx);
            set_items(&composer, cx, Trigger::File, &["src/main.rs", "src/lib.rs"]);
            type_text(&composer, cx, "@");
            assert_eq!(
                menu(&composer, cx),
                Some((labels(&["src/main.rs", "src/lib.rs"]), 0))
            );
            type_text(&composer, cx, "li");
            assert_eq!(menu(&composer, cx), Some((labels(&["src/lib.rs"]), 0)));
            type_text(&composer, cx, "zz");
            assert_eq!(menu(&composer, cx), None);
            // 候補の無い trigger では出ない
            composer.update(cx, |composer, cx| composer.set_text(String::new(), cx));
            type_text(&composer, cx, "/");
            assert_eq!(menu(&composer, cx), None);
        }

        #[gpui::test]
        fn replacing_the_candidates_updates_the_open_menu(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            type_text(&composer, cx, "@src");
            keys(cx, "down");
            assert_eq!(menu(&composer, cx).unwrap().1, 1);
            // 同じ内容を渡し直しても選択は先頭に戻る
            set_items(&composer, cx, Trigger::File, &["src/main.rs", "src/lib.rs"]);
            assert_eq!(
                menu(&composer, cx),
                Some((labels(&["src/main.rs", "src/lib.rs"]), 0))
            );
            set_items(&composer, cx, Trigger::File, &["src/new.rs"]);
            assert_eq!(menu(&composer, cx), Some((labels(&["src/new.rs"]), 0)));
            set_items(&composer, cx, Trigger::File, &[]);
            assert_eq!(menu(&composer, cx), None);
        }

        #[gpui::test]
        fn replacing_another_triggers_candidates_keeps_the_selection(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            type_text(&composer, cx, "/");
            keys(cx, "down");
            // プラグインがファイルの一覧を更新しても、コマンドのメニューの選択は動かない
            set_items(&composer, cx, Trigger::File, &["src/new.rs"]);
            assert_eq!(
                menu(&composer, cx),
                Some((labels(&["compact", "review"]), 1))
            );
        }

        #[gpui::test]
        fn up_and_down_choose_and_tab_picks_a_file(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            let picked = picked(&composer, cx);
            type_text(&composer, cx, "a\n@");
            let before = cursor(&composer, cx);
            keys(cx, "down down up");
            assert_eq!(menu(&composer, cx).unwrap().1, 1);
            // ↑↓ はカーソルを動かさない
            assert_eq!(cursor(&composer, cx), before);
            keys(cx, "up up");
            assert_eq!(menu(&composer, cx).unwrap().1, 2);
            keys(cx, "down down");
            assert_eq!(menu(&composer, cx).unwrap().1, 1);
            keys(cx, "tab");
            // `@` の候補は本文に入れずに知らせ、語を消す
            assert_eq!(*picked.borrow(), ["src/lib.rs"]);
            assert_eq!(text(&composer, cx), "a\n");
            assert_eq!(cursor(&composer, cx), 2);
            assert!(!is_open(&composer, cx));
            // ポップアップが無いときの Tab は何もしない
            keys(cx, "tab");
            assert_eq!(text(&composer, cx), "a\n");
            assert_eq!(picked.borrow().len(), 1);
            // 処理したキーは親へ伝播させない
            assert!(!bubbled(cx).iter().any(|key| key == "tab"));
        }

        #[gpui::test]
        fn picking_a_file_removes_the_whole_token_and_one_space(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            let picked = picked(&composer, cx);
            type_text(&composer, cx, "fix @src now");
            // カーソルを語の途中（`@sr|c`）へ
            keys(cx, "left left left left left");
            assert!(is_open(&composer, cx));
            keys(cx, "enter");
            assert_eq!(*picked.borrow(), ["src/main.rs"]);
            assert_eq!(text(&composer, cx), "fix now");
            assert_eq!(cursor(&composer, cx), 4);
            assert!(!bubbled(cx).iter().any(|key| key == "enter"));
            // 全角スペースの前でも、カーソルは文字の境界に置かれる
            composer.update(cx, |composer, cx| composer.set_text(String::new(), cx));
            type_text(&composer, cx, "@sr\u{3000}x");
            keys(cx, "left left");
            composer.update(cx, |composer, cx| composer.accept_completion(1, cx));
            assert_eq!(*picked.borrow(), ["src/main.rs", "src/lib.rs"]);
            assert_eq!(text(&composer, cx), "x");
            assert_eq!(cursor(&composer, cx), 0);
        }

        #[gpui::test]
        fn a_new_trigger_after_picking_opens_the_menu(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            type_text(&composer, cx, "@sr");
            keys(cx, "tab");
            assert_eq!(text(&composer, cx), "");
            type_text(&composer, cx, "@");
            assert!(is_open(&composer, cx));
        }

        #[gpui::test]
        fn enter_picks_a_file_that_is_already_typed(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            let submitted = submitted(&composer, cx);
            let picked = picked(&composer, cx);
            // `/` と違い、語が候補そのものでも送らずに選ぶ
            type_text(&composer, cx, "@src/main.rs");
            keys(cx, "enter");
            assert!(submitted.borrow().is_empty());
            assert_eq!(*picked.borrow(), ["src/main.rs"]);
            assert_eq!(text(&composer, cx), "");
            assert!(!bubbled(cx).iter().any(|key| key == "enter"));
            // Esc で閉じた後の Enter は本文のまま送る
            type_text(&composer, cx, "@src/main.rs");
            keys(cx, "escape enter");
            assert_eq!(*submitted.borrow(), ["@src/main.rs"]);
            assert_eq!(picked.borrow().len(), 1);
        }

        #[gpui::test]
        fn enter_inserts_without_submitting(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            let submitted = submitted(&composer, cx);
            type_text(&composer, cx, "/co");
            keys(cx, "enter");
            assert_eq!(text(&composer, cx), "/compact ");
            assert!(submitted.borrow().is_empty());
            keys(cx, "enter");
            assert_eq!(*submitted.borrow(), ["/compact "]);
        }

        #[gpui::test]
        fn undo_after_picking_restores_the_typed_word(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            cx.simulate_input("/co");
            keys(cx, "tab");
            assert_eq!(text(&composer, cx), "/compact ");
            keys(cx, "secondary-z");
            assert_eq!(text(&composer, cx), "/co");
            keys(cx, "secondary-z");
            assert_eq!(text(&composer, cx), "");
        }

        #[gpui::test]
        fn enter_submits_a_token_that_is_already_the_candidate(cx: &mut TestAppContext) {
            let (composer, cx) = open(cx);
            set_items(&composer, cx, Trigger::Command, &["compact-all", "compact"]);
            let submitted = submitted(&composer, cx);
            type_text(&composer, cx, "/compact");
            assert_eq!(
                menu(&composer, cx),
                Some((labels(&["compact", "compact-all"]), 0))
            );
            keys(cx, "enter");
            assert_eq!(*submitted.borrow(), ["/compact"]);
            // 大文字小文字が違えば候補で置き換える
            composer.update(cx, |composer, cx| composer.set_text(String::new(), cx));
            type_text(&composer, cx, "/Compact");
            keys(cx, "enter");
            assert_eq!(text(&composer, cx), "/compact ");
            assert_eq!(submitted.borrow().len(), 1);
            // 比べるのは選んでいる候補（ほかの候補を選べば、それで置き換える）
            composer.update(cx, |composer, cx| composer.set_text(String::new(), cx));
            type_text(&composer, cx, "/compact");
            keys(cx, "down enter");
            assert_eq!(text(&composer, cx), "/compact-all ");
            assert_eq!(submitted.borrow().len(), 1);
        }

        #[gpui::test]
        fn shift_up_and_down_extend_the_selection_and_close_the_menu(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            type_text(&composer, cx, "a\n@s");
            keys(cx, "shift-up");
            assert!(!selection(&composer, cx).is_empty());
            assert!(!is_open(&composer, cx));

            composer.update(cx, |composer, cx| composer.set_text(String::new(), cx));
            type_text(&composer, cx, "@sr");
            keys(cx, "left");
            assert_eq!(menu(&composer, cx).map(|(_, selected)| selected), Some(0));
            keys(cx, "shift-down");
            assert_eq!(selection(&composer, cx), 2..3);
            assert!(!is_open(&composer, cx));
        }

        #[gpui::test]
        fn deleting_after_the_cursor_keeps_the_whole_token_replaced(cx: &mut TestAppContext) {
            let (composer, cx) = open(cx);
            set_items(&composer, cx, Trigger::Command, &["food"]);
            type_text(&composer, cx, "/foo");
            keys(cx, "left");
            assert!(is_open(&composer, cx));
            // 語の先頭と query は同じまま、語の後ろだけが短くなる
            keys(cx, "delete");
            assert_eq!(text(&composer, cx), "/fo");
            keys(cx, "tab");
            assert_eq!(text(&composer, cx), "/food ");
        }

        #[gpui::test]
        fn shift_enter_and_shift_tab_keep_their_meaning(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            type_text(&composer, cx, "@");
            keys(cx, "shift-tab");
            assert_eq!(text(&composer, cx), "@");
            assert!(is_open(&composer, cx));
            keys(cx, "shift-enter");
            assert_eq!(text(&composer, cx), "@\n");
            assert!(!is_open(&composer, cx));
        }

        #[gpui::test]
        fn escape_closes_the_menu_for_the_token(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            type_text(&composer, cx, "@s");
            keys(cx, "escape");
            assert!(!is_open(&composer, cx));
            assert!(bubbled(cx).is_empty());
            // ポップアップが無いときの Esc は親へ伝わる
            keys(cx, "escape");
            assert_eq!(bubbled(cx), ["escape"]);
            // 同じ語では打ち進めても出ない
            type_text(&composer, cx, "r");
            assert!(!is_open(&composer, cx));
            // 語の外（先頭）へ出て戻ると出る
            keys(cx, "home");
            assert!(!is_open(&composer, cx));
            keys(cx, "end");
            assert_eq!(
                menu(&composer, cx),
                Some((labels(&["src/main.rs", "src/lib.rs"]), 0))
            );
            // 修飾キー付きの Esc でも閉じる
            keys(cx, "shift-escape");
            assert!(!is_open(&composer, cx));
            assert_eq!(bubbled(cx), ["escape"]);
            // 次の語では出る
            type_text(&composer, cx, " @");
            assert!(is_open(&composer, cx));
        }

        #[gpui::test]
        fn moving_out_of_the_token_closes_the_menu(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            type_text(&composer, cx, "x @sr");
            keys(cx, "left");
            assert!(is_open(&composer, cx));
            keys(cx, "left left");
            assert!(!is_open(&composer, cx));
            keys(cx, "right");
            assert!(is_open(&composer, cx));
            // 選択を伸ばすと閉じる
            keys(cx, "end shift-left");
            assert!(!is_open(&composer, cx));
        }

        #[gpui::test]
        fn selecting_forgets_the_closed_token(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            type_text(&composer, cx, "/co");
            keys(cx, "escape secondary-a");
            type_text(&composer, cx, "/");
            assert!(is_open(&composer, cx));
        }

        #[gpui::test]
        fn enabling_again_keeps_a_closed_token_closed(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            let set_enabled = |cx: &mut VisualTestContext, enabled: bool| {
                composer.update(cx, |composer, cx| composer.set_enabled(enabled, cx));
                cx.run_until_parked();
            };
            type_text(&composer, cx, "@s");
            set_enabled(cx, false);
            assert!(!is_open(&composer, cx));
            set_enabled(cx, true);
            assert!(is_open(&composer, cx));
            keys(cx, "escape");
            set_enabled(cx, false);
            set_enabled(cx, true);
            assert!(!is_open(&composer, cx));

            composer.update(cx, |composer, cx| composer.set_text(String::new(), cx));
            type_text(&composer, cx, "@s");
            composer.update(cx, |composer, cx| {
                composer.set_completion_enabled(false, cx)
            });
            assert!(!is_open(&composer, cx));
            type_text(&composer, cx, "r");
            assert!(!is_open(&composer, cx));
            composer.update(cx, |composer, cx| composer.set_completion_enabled(true, cx));
            assert!(is_open(&composer, cx));
        }

        #[gpui::test]
        fn set_text_does_not_open_the_menu(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            composer.update(cx, |composer, cx| composer.set_text("@sr".into(), cx));
            cx.run_until_parked();
            assert!(!is_open(&composer, cx));
            // 閉じた語として覚えているので、打ち進めても候補を渡し直しても出ない
            type_text(&composer, cx, "c");
            set_items(&composer, cx, Trigger::File, &["src/main.rs"]);
            assert!(!is_open(&composer, cx));
            keys(cx, "backspace home end");
            assert!(is_open(&composer, cx));
            composer.update(cx, |composer, cx| composer.take(cx));
            assert!(!is_open(&composer, cx));
        }

        #[gpui::test]
        fn composing_hides_the_menu_until_committed(cx: &mut TestAppContext) {
            let (composer, cx) = open(cx);
            set_items(&composer, cx, Trigger::File, &["さくら.md", "x.md"]);
            type_text(&composer, cx, "@");
            set_preedit(&composer, cx, "さ");
            assert!(!is_open(&composer, cx));
            composer.update_in(cx, |composer, window, cx| composer.unmark_text(window, cx));
            assert_eq!(menu(&composer, cx), Some((labels(&["さくら.md"]), 0)));
        }

        #[gpui::test]
        fn losing_focus_closes_the_menu(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            // 非アクティブなウィンドウではフォーカスの変化が通知されない
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            type_text(&composer, cx, "@s");
            assert!(is_open(&composer, cx));
            cx.update(|window, _| window.blur());
            cx.run_until_parked();
            assert!(!is_open(&composer, cx));
            cx.update(|window, cx| window.focus(&composer.focus_handle(cx)));
            cx.run_until_parked();
            assert!(!is_open(&composer, cx));
            keys(cx, "home end");
            assert!(is_open(&composer, cx));
            // 変換中に外れても、変換中の文字を捨てて閉じる
            set_preedit(&composer, cx, "か");
            cx.update(|window, _| window.blur());
            cx.run_until_parked();
            assert_eq!(text(&composer, cx), "@s");
            assert!(!is_open(&composer, cx));
            // その語は閉じた扱いなので、戻って打ち進めても出ない
            cx.update(|window, cx| window.focus(&composer.focus_handle(cx)));
            type_text(&composer, cx, "r");
            assert!(!is_open(&composer, cx));
            // ウィンドウが非アクティブになったときも閉じる
            keys(cx, "home end");
            assert!(is_open(&composer, cx));
            cx.deactivate_window();
            cx.run_until_parked();
            assert!(!is_open(&composer, cx));
        }

        #[gpui::test]
        fn accepting_an_index_out_of_range_does_nothing(cx: &mut TestAppContext) {
            let (composer, cx) = open_with_items(cx);
            let picked = picked(&composer, cx);
            type_text(&composer, cx, "@");
            composer.update(cx, |composer, cx| composer.accept_completion(9, cx));
            assert_eq!(text(&composer, cx), "@");
            assert!(picked.borrow().is_empty());
            composer.update(cx, |composer, cx| composer.accept_completion(2, cx));
            assert_eq!(*picked.borrow(), ["README.md"]);
            assert_eq!(text(&composer, cx), "");
        }

        #[gpui::test]
        fn rows_show_the_visible_window(cx: &mut TestAppContext) {
            let (composer, cx) = open(cx);
            let names: Vec<String> = (0..10).map(|i| format!("f{i}")).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            set_items(&composer, cx, Trigger::File, &names);
            composer.update(cx, |composer, cx| {
                composer.set_completions(
                    Trigger::Command,
                    vec![CompletionItem {
                        label: "compact".into(),
                        detail: Some("Summarize".into()),
                    }],
                    cx,
                )
            });
            type_text(&composer, cx, "@");
            for _ in 0..8 {
                keys(cx, "down");
            }
            let (trigger, rows) = composer
                .read_with(cx, |composer, _| composer.completion_rows())
                .unwrap();
            assert_eq!(trigger, Trigger::File);
            let shown: Vec<_> = rows
                .iter()
                .map(|row| (row.index, row.label.to_string(), row.selected))
                .collect();
            assert_eq!(shown.len(), VISIBLE_ROWS);
            assert_eq!(shown[0], (1, "f1".into(), false));
            assert_eq!(shown[7], (8, "f8".into(), true));
            composer.update(cx, |composer, cx| composer.set_text(String::new(), cx));
            type_text(&composer, cx, "/");
            let (trigger, rows) = composer
                .read_with(cx, |composer, _| composer.completion_rows())
                .unwrap();
            assert_eq!(trigger, Trigger::Command);
            assert_eq!(rows[0].detail, Some("Summarize".into()));
        }
    }
}
