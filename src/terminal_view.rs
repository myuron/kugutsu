//! gpui でターミナルを描画・操作するビュー。

use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use std::cell::Cell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, DispatchPhase, ElementInputHandler,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, Font, FontFeatures, FontStyle,
    FontWeight, Hsla, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, ScrollWheelEvent, StrikethroughStyle,
    Subscription, Task, TextRun, UTF16Selection, UnderlineStyle, Window, canvas, div, fill, font,
    point, prelude::*, px, rgb, size,
};

use crate::agents::{self, AgentTracker};
use crate::config::Config;
use crate::font;
use crate::terminal::content::{Cursor, Segment, Snapshot, Style};
use crate::terminal::scroll::{
    self, ButtonAction, ClickReporting, PointerMode, Wheel, WheelAccumulator, WheelMode,
};
use crate::terminal::scroll_mode::{Anchor, ScrollModeAction, scroll_mode_action};
use crate::terminal::selection::selection_type;
use crate::terminal::size::GridSize;
use crate::terminal::{PtyEvent, Scroll, Side, Terminal, TerminalEvent, keys};
use crate::theme::TerminalColors;
use crate::ui;
use crate::utf16;

const PADDING: f32 = 4.0;
const CURSOR_OPACITY: f32 = 0.6;
/// 等幅フォントが見つからないときに gpui へ渡すファミリー名。
const FALLBACK_FONT_FAMILY: &str = "monospace";

/// 親（タブなど）が反応すべきビューのイベント。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalViewEvent {
    /// [`TerminalView::title`] が変わった。
    TitleChanged,
    /// [`TerminalView::reported_directory`] が変わった。
    DirectoryChanged,
    /// プロセスが終了した。
    Exited,
}

pub struct TerminalView {
    terminal: Terminal,
    focus_handle: FocusHandle,
    metrics: CellMetrics,
    /// テーマのターミナル配色。
    colors: TerminalColors,
    title: Option<String>,
    /// シェルが OSC 7 で最後に知らせた作業ディレクトリ。
    reported_directory: Option<PathBuf>,
    /// IME で変換中の文字列（preedit）。PTY には確定するまで送らない。
    marked_text: Option<String>,
    /// フォアグラウンドで動いている Agent（[`TerminalView::refresh_agent`] で更新する）。
    agent: Option<AgentTracker>,
    /// ホイールの 1 行に満たない移動量の持ち越し。
    wheel: WheelAccumulator,
    /// 前回描画したセル格子の左上（ホイール位置をセルに換算するため）。
    grid_origin: Rc<Cell<Point<Pixels>>>,
    /// スクロールモード中なら、新しい出力で表示位置を保つための前回の状態。
    scroll_mode: Option<Anchor>,
    /// 選択したテキストに重ねる色（テーマの `ui.accent` から作る）。
    selection_color: Hsla,
    /// ボタンを押したままマウスを動かしている間の状態（押していなければ `None`）。
    drag: Option<Drag>,
    _events: Task<()>,
    _blur: Subscription,
}

/// マウスのボタンを押したままの操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drag {
    /// 左ボタンでテキストを選択している。`last` は最後に選択の終点にしたセル、`position` はそのときの
    /// マウスの位置。
    Selecting {
        last: PointerCell,
        position: Point<Pixels>,
    },
    /// マウスを使うプログラムへ `button` の操作を報告している。`last` は最後に報告したセル（列, 行）。
    /// 報告には左右どちらの半分か（`Side`）は関係ないので持たない。
    Reporting {
        button: MouseButton,
        last: (usize, usize),
    },
}

/// セル格子の描画に使うフォントとセルサイズ。
#[derive(Clone)]
struct CellMetrics {
    font: Font,
    font_size: Pixels,
    cell_width: Pixels,
    cell_height: Pixels,
}

impl CellMetrics {
    fn measure(window: &Window, config: &Config) -> Self {
        let text_system = window.text_system();
        let family =
            font::resolve_family(config.font_family.as_deref(), &text_system.all_font_names())
                .unwrap_or_else(|| {
                    eprintln!("warning: no monospace font found; terminal cells may be misaligned");
                    FALLBACK_FONT_FAMILY.to_string()
                });
        let font = Font {
            // 合字（-> や != など）はセル格子を崩すので無効にする
            features: FontFeatures::disable_ligatures(),
            ..font(family)
        };
        let font_size = px(config.font_size);
        let font_id = text_system.resolve_font(&font);
        let cell_width = text_system
            .advance(font_id, font_size, 'm')
            .map(|advance| advance.width)
            .unwrap_or(font_size * 0.6);
        Self {
            font,
            font_size,
            cell_width,
            cell_height: (font_size * config.line_height).round(),
        }
    }

    fn grid_size(&self, bounds: Bounds<Pixels>) -> GridSize {
        GridSize::from_pixels(
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            f32::from(self.cell_width),
            f32::from(self.cell_height),
        )
    }
}

impl TerminalView {
    pub fn new(
        terminal: Terminal,
        events: UnboundedReceiver<PtyEvent>,
        config: &Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        // フォーカスが移ると IME は変換中文字列をこのビューに消しに来ないことがある。
        // 残るとキー入力を握りつぶし続けるので、ここで捨てる
        let blur = cx.on_blur(&focus_handle, window, |view, _, cx| {
            if view.marked_text.take().is_some() {
                cx.notify();
            }
        });
        Self {
            terminal,
            focus_handle,
            metrics: CellMetrics::measure(window, config),
            colors: config.theme.terminal.clone(),
            title: None,
            reported_directory: None,
            marked_text: None,
            agent: None,
            wheel: WheelAccumulator::default(),
            grid_origin: Rc::default(),
            scroll_mode: None,
            selection_color: ui::selection_color(config.theme.ui.accent),
            drag: None,
            _events: Self::handle_events(events, window, cx),
            _blur: blur,
        }
    }

    /// 読み込み直した設定のフォントと配色に切り替える。
    pub fn apply_config(&mut self, config: &Config, window: &Window, cx: &mut Context<Self>) {
        // グリッドのサイズは次の描画で新しいセルサイズから計算し直す
        self.metrics = CellMetrics::measure(window, config);
        self.colors = config.theme.terminal.clone();
        self.selection_color = ui::selection_color(config.theme.ui.accent);
        cx.notify();
    }

    /// プログラムが OSC で設定したタイトル。
    /// テーマのターミナル配色。
    #[cfg(test)]
    pub fn colors(&self) -> &TerminalColors {
        &self.colors
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn grid_size(&self) -> GridSize {
        self.terminal.size()
    }

    /// 最下部の画面の文字列（テスト用）。
    #[cfg(test)]
    pub fn screen_text(&self) -> String {
        self.terminal.screen_lines().concat()
    }

    /// シェルが OSC 7 で最後に知らせた作業ディレクトリ。まだ知らせていなければ `None`。
    /// [`TerminalView::cwd_reader`]（フォアグラウンドのプロセスから読む）とは別のもの。
    pub fn reported_directory(&self) -> Option<&Path> {
        self.reported_directory.as_deref()
    }

    /// フォアグラウンドのプロセスの作業ディレクトリを、呼ぶたびに読み直す関数
    /// （[`Terminal::cwd_reader`]）。
    pub fn cwd_reader(&self) -> impl Fn() -> Option<PathBuf> + use<> {
        self.terminal.cwd_reader()
    }

    /// フォアグラウンドで動いている Agent とその状態。
    pub fn agent(&self) -> Option<AgentTracker> {
        self.agent
    }

    /// Agent の状態を直接決める（表示のテスト用）。
    #[cfg(test)]
    pub fn set_agent(&mut self, agent: Option<AgentTracker>) {
        self.agent = agent;
    }

    /// フォアグラウンドのプロセスと画面から Agent の状態を更新する。`focused` はユーザーが
    /// このペインを見ているか。変化があれば true を返す。
    pub fn refresh_agent(&mut self, focused: bool) -> bool {
        let kind = self
            .terminal
            .foreground_process()
            .and_then(|process| agents::detect_agent(&process));
        let terminal = &self.terminal;
        agents::refresh(&mut self.agent, kind, || terminal.screen_lines(), focused)
    }

    fn handle_events(
        mut events: UnboundedReceiver<PtyEvent>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let Ok(event) = this.update(cx, |view, _| {
                    view.terminal.handle_event(event, &view.colors)
                }) else {
                    break;
                };
                let Some(event) = event else { continue };
                let exited = event == TerminalEvent::Exit;
                let updated = this.update(cx, |view, cx| match event {
                    TerminalEvent::Wakeup => {
                        view.keep_scroll_position();
                        cx.notify()
                    }
                    TerminalEvent::Title(title) => view.set_title(Some(title), cx),
                    TerminalEvent::ResetTitle => view.set_title(None, cx),
                    TerminalEvent::Directory(path) => view.set_reported_directory(path, cx),
                    TerminalEvent::Exit => cx.emit(TerminalViewEvent::Exited),
                });
                if exited || updated.is_err() {
                    break;
                }
            }
        })
    }

    fn set_title(&mut self, title: Option<String>, cx: &mut Context<Self>) {
        if self.title != title {
            self.title = title;
            cx.emit(TerminalViewEvent::TitleChanged);
        }
    }

    fn set_reported_directory(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.reported_directory.as_ref() != Some(&path) {
            self.reported_directory = Some(path);
            cx.emit(TerminalViewEvent::DirectoryChanged);
        }
    }

    /// スクロールモードに入る。alternate screen（less や vim）にはスクロールバックが無いので入らない。
    /// IME の変換中文字列は捨てる（モード中は PTY へ送らないため）。
    pub fn enter_scroll_mode(&mut self, cx: &mut Context<Self>) {
        if self.scroll_mode.is_some() || self.terminal.alt_screen() {
            return;
        }
        self.marked_text = None;
        self.scroll_mode = Some(self.terminal.anchor());
        cx.notify();
    }

    /// スクロールモード中なら、表示位置（最下部から何行さかのぼっているか）とスクロールバックの行数。
    pub fn scroll_position(&self) -> Option<(usize, usize)> {
        self.scroll_mode.map(|_| self.terminal.position())
    }

    /// スクロールモード中、新しい出力があっても表示位置を保つ。
    fn keep_scroll_position(&mut self) {
        if let Some(anchor) = self.scroll_mode {
            self.scroll_mode = Some(self.terminal.keep_position(anchor));
        }
    }

    /// スクロールモードでスクロールバックを動かす。まだ反映していない出力の分を先に補ってから動かす。
    fn scroll_in_mode(&mut self, scroll: Scroll) {
        if let Some(anchor) = self.scroll_mode {
            self.scroll_mode = Some(self.terminal.scroll_keeping(anchor, scroll));
        }
    }

    /// スクロールモード中にスクロールモードのキーを処理する。処理したら true（モード外や
    /// 割り当ての無いキーは false）。
    pub fn handle_scroll_mode_key(
        &mut self,
        keystroke: &Keystroke,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.scroll_mode.is_none() {
            return false;
        }
        let Some(action) = scroll_mode_action(keystroke, self.terminal.size().rows) else {
            return false;
        };
        self.scroll_in_mode(action.scroll());
        if action == ScrollModeAction::Exit {
            self.scroll_mode = None;
        }
        cx.notify();
        true
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // 変換中のキーは IME のものなので PTY に送らない。伝播させると未処理キーとして
        // input handler に文字が渡ってしまうので、ここで止める
        if self.marked_text.is_some() {
            cx.stop_propagation();
            return;
        }
        // 選択があればコピーキーでコピーする（スクロールモード中も）。無ければ今までどおりキーとして扱う
        if keys::is_copy_key(&event.keystroke)
            && let Some(text) = self.terminal.selection_text()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            cx.stop_propagation();
            return;
        }
        // スクロールモード中のキーは PTY へ送らない（割り当ての無いキーも捨てる）
        if self.scroll_mode.is_some() {
            self.handle_scroll_mode_key(&event.keystroke, cx);
            cx.stop_propagation();
            return;
        }
        if let Some(scroll) = self.page_scroll(&event.keystroke) {
            self.terminal.scroll(scroll);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if let Some(bytes) = keys::keystroke_to_bytes(&event.keystroke, self.terminal.app_cursor())
        {
            // スクロールバックを見ていれば最下部に戻るので描き直す
            self.terminal.write(bytes);
            cx.notify();
            cx.stop_propagation();
        }
    }

    /// Shift+PageUp / Shift+PageDown でスクロールバックをページ単位で動かす。
    /// alternate screen にはスクロールバックが無いので、プログラムにそのまま渡す。
    fn page_scroll(&self, keystroke: &Keystroke) -> Option<Scroll> {
        let modifiers = &keystroke.modifiers;
        let shift_only = modifiers.shift
            && !(modifiers.control || modifiers.alt || modifiers.platform || modifiers.function);
        if !shift_only || self.terminal.alt_screen() {
            return None;
        }
        match keystroke.key.as_str() {
            "pageup" => Some(Scroll::PageUp),
            "pagedown" => Some(Scroll::PageDown),
            _ => None,
        }
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let lines = self.wheel.lines(event.delta, self.metrics.cell_height);
        if lines == 0 {
            return;
        }
        // スクロールモード中はプログラムへ送らず、スクロールバックを動かす
        if self.scroll_mode.is_some() {
            self.scroll_in_mode(Scroll::Delta(lines));
            cx.notify();
            return;
        }
        match self.terminal.wheel_mode() {
            WheelMode::Report { sgr } => {
                let (col, row) = cell_at(
                    event.position,
                    self.grid_origin.get(),
                    &self.metrics,
                    self.terminal.size(),
                );
                let wheel = if lines > 0 { Wheel::Up } else { Wheel::Down };
                let report = scroll::wheel_report(wheel, col, row, &event.modifiers, sgr);
                self.terminal
                    .write(report.repeat(lines.unsigned_abs() as usize));
            }
            WheelMode::Arrows { app_cursor } => {
                self.terminal
                    .write(scroll::alternate_scroll(lines, app_cursor));
            }
            WheelMode::Scrollback => {
                self.scroll_scrollback(lines);
                cx.notify();
            }
        }
    }

    /// スクロールバックを `lines` 行動かす（正の値は上）。スクロールモード中は、まだ反映していない
    /// 出力の分を補ってから動かす（[`TerminalView::scroll_in_mode`]）。
    fn scroll_scrollback(&mut self, lines: i32) {
        if self.scroll_mode.is_some() {
            self.scroll_in_mode(Scroll::Delta(lines));
        } else {
            self.terminal.scroll(Scroll::Delta(lines));
        }
    }

    /// ウィンドウ上の位置にあるセル（前回描画したセル格子で換算する）。
    fn pointer_cell(&self, position: Point<Pixels>) -> PointerCell {
        pointer_cell(
            position,
            self.grid_origin.get(),
            &self.metrics,
            self.terminal.size(),
        )
    }

    /// マウスを使うプログラムへボタンの操作を報告する。左・中・右以外のボタンは送らない。
    /// 送ったら true。
    fn report_button(
        &self,
        button: MouseButton,
        action: ButtonAction,
        cell: PointerCell,
        modifiers: &Modifiers,
        reporting: ClickReporting,
    ) -> bool {
        let Some(report) =
            scroll::button_report(button, action, cell.col, cell.row, modifiers, reporting.sgr)
        else {
            return false;
        };
        self.terminal.write(report);
        true
    }

    /// プログラムへ報告している `button` のドラッグを終える。プログラムがまだマウスを使っていれば
    /// 離しを送る（途中でやめていれば送らない）。
    fn end_reporting(&mut self, button: MouseButton, cell: PointerCell, modifiers: &Modifiers) {
        self.drag = None;
        if let Some(reporting) = self.terminal.click_reporting() {
            self.report_button(button, ButtonAction::Release, cell, modifiers, reporting);
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // ペインをアクティブにする親のハンドラにも届くよう、伝播は止めない
        let cell = self.pointer_cell(event.position);
        // 報告中に別のボタンを押したら（Shift+左クリックで選択を始める場合も）、前のボタンは離したことに
        // する。ドラッグは 1 つしか追えないので、離しを送らずに捨てるとプログラムには押したままに見える
        if let Some(Drag::Reporting { button, .. }) = self.drag
            && button != event.button
        {
            self.end_reporting(button, cell, &event.modifiers);
        }
        let mode = self
            .terminal
            .pointer_mode(event.modifiers.shift, self.scroll_mode.is_some());
        match mode {
            PointerMode::Report(reporting) => {
                if self.report_button(
                    event.button,
                    ButtonAction::Press,
                    cell,
                    &event.modifiers,
                    reporting,
                ) {
                    self.drag = Some(Drag::Reporting {
                        button: event.button,
                        last: (cell.col, cell.row),
                    });
                }
            }
            // 選択は左ボタンだけ。押しただけ（ドラッグなし）の選択は空なので、それまでの選択が消える
            PointerMode::Select if event.button == MouseButton::Left => {
                self.terminal.start_selection(
                    selection_type(event.click_count),
                    cell.col,
                    cell.row,
                    cell.side,
                );
                self.drag = Some(Drag::Selecting {
                    last: cell,
                    position: event.position,
                });
                cx.notify();
            }
            PointerMode::Select => {}
        }
    }

    /// ボタンを押したままの移動。ペインの外でも受ける。ボタンが離れていれば（up を受け取れなかった
    /// ときも）ドラッグを終える。
    fn on_drag_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else {
            return;
        };
        let cell = self.pointer_cell(event.position);
        match drag {
            Drag::Selecting { last, position } => {
                // Wayland の gpui はどのボタンを離しても pressed_button を None にするので、選択中に
                // 右ボタンを押して離しても選択のドラッグは終わる（up の取りこぼしに備えた判定の副作用）
                if event.pressed_button != Some(MouseButton::Left) {
                    self.drag = None;
                    return;
                }
                // 上端・下端の外では、マウスを動かすたびにスクロールバックを 1 行動かして選択を伸ばす。
                // macOS の gpui は止めている間も同じ位置の移動を送り直すので、位置が変わったときだけ動かす
                let scroll = match cell.beyond {
                    Some(Beyond::Above) => 1,
                    Some(Beyond::Below) => -1,
                    None => 0,
                };
                if scroll != 0 && event.position != position {
                    self.scroll_scrollback(scroll);
                } else if cell == last {
                    return;
                }
                self.terminal
                    .update_selection(cell.col, cell.row, cell.side);
                self.drag = Some(Drag::Selecting {
                    last: cell,
                    position: event.position,
                });
                cx.notify();
            }
            Drag::Reporting { button, last } => {
                if event.pressed_button != Some(button) {
                    self.end_reporting(button, cell, &event.modifiers);
                    return;
                }
                // 途中でプログラムがマウスを使うのをやめていれば、もう送らない
                let Some(reporting) = self.terminal.click_reporting() else {
                    self.drag = None;
                    return;
                };
                if !reporting.drag || (cell.col, cell.row) == last {
                    return;
                }
                self.report_button(
                    button,
                    ButtonAction::Drag,
                    cell,
                    &event.modifiers,
                    reporting,
                );
                self.drag = Some(Drag::Reporting {
                    button,
                    last: (cell.col, cell.row),
                });
            }
        }
    }

    /// ドラッグしていたボタンが離れたらドラッグを終える。ペインの外でも受ける。
    fn on_drag_up(&mut self, event: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        match self.drag {
            Some(Drag::Selecting { .. }) if event.button == MouseButton::Left => self.drag = None,
            Some(Drag::Reporting { button, .. }) if event.button == button => {
                let cell = self.pointer_cell(event.position);
                self.end_reporting(button, cell, &event.modifiers);
            }
            _ => {}
        }
    }
}

impl EventEmitter<TerminalViewEvent> for TerminalView {}

/// ターミナルは編集可能な文書を持たないので、IME の変換中文字列だけを「文書」として扱う。
/// 範囲はすべて変換中文字列の UTF-16 オフセット。
impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let marked = self.marked_text.as_deref()?;
        let bytes = utf16::range_to_bytes(marked, range.clone());
        *adjusted_range = Some(range);
        Some(marked[bytes].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.marked_text.as_deref().map_or(0, utf16::len);
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_text.as_deref().map(|text| 0..utf16::len(text))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked_text = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = None;
        // スクロールモード中は PTY へ送らない
        if self.scroll_mode.is_some() {
            cx.notify();
            return;
        }
        if !text.is_empty() {
            self.terminal.write(text.as_bytes().to_vec());
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text =
            (!new_text.is_empty() && self.scroll_mode.is_none()).then(|| new_text.to_string());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cursor = self.terminal.cursor_position()?;
        Some(cursor_cell_bounds(
            element_bounds.origin,
            &self.metrics,
            cursor.row,
            cursor.col,
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Wakeup が届く前に描くと 1 フレームだけ出力に追従してしまうので、ここでも補う
        self.keep_scroll_position();
        let snapshot = self.terminal.snapshot(&self.colors);
        let colors = self.colors.clone();
        let current_size = self.terminal.size();
        let entity = cx.entity();
        let view = entity.downgrade();
        let prepaint_metrics = self.metrics.clone();
        let paint_metrics = self.metrics.clone();
        let focus_handle = self.focus_handle.clone();
        let grid_origin = self.grid_origin.clone();
        let selection_color = self.selection_color;
        // TUI はカーソルを隠して自前で描くので、表示状態に関わらないカーソル位置に置く
        let preedit = self.marked_text.clone().and_then(|text| {
            Some(Preedit {
                text,
                cursor: self.terminal.cursor_position()?,
            })
        });

        div()
            .id("terminal")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .on_any_mouse_down(cx.listener(Self::on_mouse_down))
            // 既定の背景はペイン領域が（背景の不透明度を掛けて）塗る。重ねて塗ると透過が濃くなるので塗らない
            .size_full()
            .p(px(PADDING))
            .child(
                canvas(
                    // 要素自身の大きさからグリッドサイズを決める。変わっていれば PTY をリサイズし、
                    // 同じフレームで描けるようにスナップショットを取り直す（描画中の notify は無視されるため）
                    move |bounds, _, cx| {
                        grid_origin.set(bounds.origin);
                        let size = prepaint_metrics.grid_size(bounds);
                        if size == current_size {
                            return snapshot;
                        }
                        view.update(cx, |view, _| {
                            view.terminal.resize(size);
                            view.terminal.snapshot(&view.colors)
                        })
                        .unwrap_or(snapshot)
                    },
                    move |bounds, snapshot, window, cx| {
                        // ドラッグはペインの外へ出ても続けるので、hover に依らずに受ける
                        let view = entity.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble {
                                view.update(cx, |view, cx| view.on_drag_move(event, window, cx));
                            }
                        });
                        let view = entity.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble {
                                view.update(cx, |view, cx| view.on_drag_up(event, window, cx));
                            }
                        });
                        // IME の確定・変換中文字列をこのビューで受け取る
                        window.handle_input(
                            &focus_handle,
                            ElementInputHandler::new(bounds, entity),
                            cx,
                        );
                        paint_snapshot(
                            &snapshot,
                            preedit.as_ref(),
                            &paint_metrics,
                            &colors,
                            selection_color,
                            bounds,
                            window,
                            cx,
                        )
                    },
                )
                .size_full(),
            )
    }
}

/// `origin` を左上とするセル格子で、`row` 行 `col` 列のセルの矩形。
fn cursor_cell_bounds(
    origin: Point<Pixels>,
    metrics: &CellMetrics,
    row: usize,
    col: usize,
) -> Bounds<Pixels> {
    Bounds::new(
        point(
            origin.x + metrics.cell_width * col as f32,
            origin.y + metrics.cell_height * row as f32,
        ),
        size(metrics.cell_width, metrics.cell_height),
    )
}

/// ウィンドウ上の位置 `position` にある、`origin` を左上とするセル格子のセル（列, 行）。
/// 格子の外は端のセルに丸める。
fn cell_at(
    position: Point<Pixels>,
    origin: Point<Pixels>,
    metrics: &CellMetrics,
    grid: GridSize,
) -> (usize, usize) {
    let index = |offset: Pixels, cell: Pixels, count: u16| {
        let cells = (f32::from(offset) / f32::from(cell)).floor();
        (cells.max(0.0) as usize).min(usize::from(count).saturating_sub(1))
    };
    (
        index(position.x - origin.x, metrics.cell_width, grid.cols),
        index(position.y - origin.y, metrics.cell_height, grid.rows),
    )
}

/// `origin` を左上とするセル格子で、`row` 行の `cols` の列（終端は含まない）を覆う矩形。
fn selection_area(
    origin: Point<Pixels>,
    metrics: &CellMetrics,
    row: usize,
    cols: &Range<usize>,
) -> Bounds<Pixels> {
    Bounds::new(
        cursor_cell_bounds(origin, metrics, row, cols.start).origin,
        size(metrics.cell_width * cols.len() as f32, metrics.cell_height),
    )
}

/// マウスの位置がセル格子の上端より上か、下端より下か。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Beyond {
    Above,
    Below,
}

/// マウスの位置にあるセルと、セルの左右どちらの半分にあるか（選択の端を決める）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PointerCell {
    col: usize,
    row: usize,
    side: Side,
    /// 格子の上下の外にあれば、どちら側か（`row` は端の行に丸めてある）。
    beyond: Option<Beyond>,
}

/// ウィンドウ上の位置 `position` にある、`origin` を左上とするセル格子のセル。格子の外は端のセルに
/// 丸め、左右の外はその端のセルの外側の半分とする。
fn pointer_cell(
    position: Point<Pixels>,
    origin: Point<Pixels>,
    metrics: &CellMetrics,
    grid: GridSize,
) -> PointerCell {
    let (col, row) = cell_at(position, origin, metrics, grid);
    let x = f32::from(position.x - origin.x) / f32::from(metrics.cell_width);
    let side = if x < col as f32 + 0.5 {
        Side::Left
    } else {
        Side::Right
    };
    let y = position.y - origin.y;
    let beyond = if y < px(0.0) {
        Some(Beyond::Above)
    } else if y >= metrics.cell_height * f32::from(grid.rows) {
        Some(Beyond::Below)
    } else {
        None
    };
    PointerCell {
        col,
        row,
        side,
        beyond,
    }
}

/// スナップショットをセル格子に沿って描画する。`preedit` は IME の変換中文字列で、カーソル位置に重ねる。
/// 選択されたセルには `selection_color` を重ねる。
#[allow(clippy::too_many_arguments)]
fn paint_snapshot(
    snapshot: &Snapshot,
    preedit: Option<&Preedit>,
    metrics: &CellMetrics,
    colors: &TerminalColors,
    selection_color: Hsla,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let CellMetrics {
        cell_width,
        cell_height,
        ..
    } = *metrics;
    let cell_origin =
        |row: usize, col: usize| cursor_cell_bounds(bounds.origin, metrics, row, col).origin;

    for (row_index, row) in snapshot.rows.iter().enumerate() {
        // 背景 → 選択 → 文字の順に描く（選択を不透明な背景で隠さず、文字を選択の色で覆わない）
        for segment in &row.segments {
            if segment.style.bg != colors.background {
                let area = Bounds::new(
                    cell_origin(row_index, segment.col),
                    size(cell_width * segment.cells as f32, cell_height),
                );
                window.paint_quad(fill(area, rgb(segment.style.bg)));
            }
        }
        if let Some(cols) = &row.selection {
            let area = selection_area(bounds.origin, metrics, row_index, cols);
            window.paint_quad(fill(area, selection_color));
        }
        for segment in &row.segments {
            let origin = cell_origin(row_index, segment.col);
            if is_blank(&segment.text, &segment.style) {
                continue;
            }
            let run = segment_run(segment, &metrics.font);
            // 半角の連続区間はグリフ送り幅をセル幅に固定し、フォールバックグリフでも格子からずれないようにする
            let force_width = segment.monospaced.then_some(cell_width);
            let line = window.text_system().shape_line(
                segment.text.clone().into(),
                metrics.font_size,
                &[run],
                force_width,
            );
            let _ = line.paint(origin, cell_height, window, cx);
        }
    }

    if let Some(preedit) = preedit {
        paint_preedit(preedit, metrics, colors, bounds, window, cx);
    } else if let Some(cursor) = snapshot.cursor {
        let area = Bounds::new(
            cell_origin(cursor.row, cursor.col),
            size(cell_width * cursor.cells as f32, cell_height),
        );
        paint_cursor(area, colors, window);
    }
}

fn paint_cursor(area: Bounds<Pixels>, colors: &TerminalColors, window: &mut Window) {
    let mut color: Hsla = rgb(colors.cursor).into();
    color.a = CURSOR_OPACITY;
    window.paint_quad(fill(area, color));
}

/// IME の変換中文字列と、その位置（カーソルが非表示でも分かる位置）。
struct Preedit {
    text: String,
    cursor: Cursor,
}

/// 変換中文字列をカーソル位置に重ね、その後ろにカーソルを描く。ターミナルの外には描かない。
fn paint_preedit(
    preedit: &Preedit,
    metrics: &CellMetrics,
    colors: &TerminalColors,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    // 自然な幅で描く（全角は 2 セル相当）
    let line = window.text_system().shape_line(
        preedit.text.clone().into(),
        metrics.font_size,
        &[preedit_run(preedit.text.len(), &metrics.font, colors)],
        None,
    );
    let anchor = cursor_cell_bounds(
        bounds.origin,
        metrics,
        preedit.cursor.row,
        preedit.cursor.col,
    )
    .origin;
    let (text_origin, cursor) = preedit_layout(anchor, line.width, metrics, bounds);
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        let area = Bounds::new(text_origin, size(line.width, metrics.cell_height));
        window.paint_quad(fill(area, rgb(colors.background)));
        let _ = line.paint(text_origin, metrics.cell_height, window, cx);
        paint_cursor(cursor, colors, window);
    });
}

/// 変換中文字列の描画位置と、その後ろに置くカーソルの矩形。
///
/// カーソルは挿入位置を示すので、下のセルが全角でも 1 セル幅にする。文字列とカーソルが右端から
/// はみ出す場合は左へずらす（それでも収まらなければ左端から描き、はみ出した分は切り取られる）。
fn preedit_layout(
    anchor: Point<Pixels>,
    text_width: Pixels,
    metrics: &CellMetrics,
    bounds: Bounds<Pixels>,
) -> (Point<Pixels>, Bounds<Pixels>) {
    let total_width = text_width + metrics.cell_width;
    let x = anchor
        .x
        .min(bounds.right() - total_width)
        .max(bounds.left());
    let text_origin = point(x, anchor.y);
    let cursor = Bounds::new(
        point(x + text_width, anchor.y),
        size(metrics.cell_width, metrics.cell_height),
    );
    (text_origin, cursor)
}

/// IME の変換中文字列のスタイル（既定の前景色に下線）。
fn preedit_run(len: usize, base_font: &Font, colors: &TerminalColors) -> TextRun {
    text_run(
        &Style {
            underline: true,
            ..Style::plain(colors)
        },
        len,
        base_font,
    )
}

/// 描画しても見た目が変わらない区間（空白のみで線の装飾も無い）か。
fn is_blank(text: &str, style: &Style) -> bool {
    !style.underline && !style.strikethrough && text.chars().all(|c| c == ' ')
}

/// 区間の文字の TextRun。全角文字は斜体の指定があっても立体にする。
///
/// gpui 0.2.2 が Linux で使う cosmic-text 0.14 は、フォールバック先を同じ style のフォントに限る。
/// CJK フォントは普通は斜体を持たないので、斜体のままだと豆腐になる（pop-os/cosmic-text#114）。
/// gpui が cosmic-text 0.17 以降を使うようになれば、この回避策は要らない。
fn segment_run(segment: &Segment, base_font: &Font) -> TextRun {
    let style = Style {
        italic: segment.style.italic && !segment.is_wide(),
        ..segment.style
    };
    text_run(&style, segment.text.len(), base_font)
}

/// 区間のスタイルを gpui の TextRun に変換する（背景は別途矩形で塗る）。
fn text_run(style: &Style, len: usize, base_font: &Font) -> TextRun {
    let color: Hsla = rgb(style.fg).into();
    TextRun {
        len,
        font: Font {
            weight: if style.bold {
                FontWeight::BOLD
            } else {
                base_font.weight
            },
            style: if style.italic {
                FontStyle::Italic
            } else {
                base_font.style
            },
            ..base_font.clone()
        },
        color,
        background_color: None,
        underline: style.underline.then(|| UnderlineStyle {
            thickness: px(1.0),
            color: Some(color),
            wavy: false,
        }),
        strikethrough: style.strikethrough.then(|| StrikethroughStyle {
            thickness: px(1.0),
            color: Some(color),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{self, Theme};

    fn plain() -> Style {
        Style::plain(&Theme::default().terminal)
    }

    #[test]
    fn text_run_uses_foreground_and_length() {
        let style = Style {
            fg: 0x112233,
            ..plain()
        };
        let run = text_run(&style, 5, &font("Mono"));
        assert_eq!(run.len, 5);
        assert_eq!(run.color, rgb(0x112233).into());
        assert_eq!(run.background_color, None);
        assert_eq!(run.font.weight, FontWeight::default());
        assert_eq!(run.font.style, FontStyle::Normal);
        assert!(run.underline.is_none() && run.strikethrough.is_none());
    }

    #[test]
    fn text_run_attributes() {
        let style = Style {
            bold: true,
            italic: true,
            underline: true,
            strikethrough: true,
            ..plain()
        };
        let run = text_run(&style, 1, &font("Mono"));
        assert_eq!(run.font.family.as_ref(), "Mono");
        assert_eq!(run.font.weight, FontWeight::BOLD);
        assert_eq!(run.font.style, FontStyle::Italic);
        assert!(run.underline.is_some());
        assert!(run.strikethrough.is_some());
    }

    #[test]
    fn italic_wide_characters_stay_upright() {
        let style = Style {
            fg: 0x112233,
            bold: true,
            italic: true,
            underline: true,
            strikethrough: true,
            ..plain()
        };
        let segment = Segment {
            col: 0,
            cells: 2,
            text: "か\u{3099}".into(),
            style,
            monospaced: false,
        };
        // 斜体のほかの見た目は変わらない
        let mut expected = text_run(&style, segment.text.len(), &font("Mono"));
        expected.font.style = FontStyle::Normal;
        assert_eq!(segment_run(&segment, &font("Mono")), expected);
    }

    #[test]
    fn italic_narrow_characters_stay_italic() {
        let style = Style {
            italic: true,
            ..plain()
        };
        for (text, cells, monospaced) in [("ab", 2, true), ("e\u{301}", 1, false)] {
            let segment = Segment {
                col: 0,
                cells,
                text: text.into(),
                style,
                monospaced,
            };
            assert_eq!(
                segment_run(&segment, &font("Mono")),
                text_run(&style, text.len(), &font("Mono")),
                "{text}"
            );
        }
    }

    #[test]
    fn blank_segments() {
        let plain = plain();
        assert!(is_blank("   ", &plain));
        assert!(!is_blank(" a ", &plain));
        let underlined = Style {
            underline: true,
            ..plain
        };
        assert!(!is_blank("   ", &underlined));
    }

    #[test]
    fn preedit_run_is_underlined() {
        let light = &theme::builtin("kugutsu-light").unwrap().terminal;
        let run = preedit_run(6, &font("Mono"), light);
        assert_eq!(run.len, 6);
        assert_eq!(run.font.family.as_ref(), "Mono");
        assert_eq!(run.color, rgb(light.foreground).into());
        assert!(run.underline.is_some());
    }

    #[test]
    fn cursor_cell_bounds_follow_the_grid() {
        let metrics = CellMetrics {
            font: font("Mono"),
            font_size: px(14.0),
            cell_width: px(8.0),
            cell_height: px(16.0),
        };
        let bounds = cursor_cell_bounds(point(px(10.0), px(20.0)), &metrics, 2, 3);
        assert_eq!(bounds.origin, point(px(34.0), px(52.0)));
        assert_eq!(bounds.size, size(px(8.0), px(16.0)));
    }

    fn test_metrics() -> CellMetrics {
        CellMetrics {
            font: font("Mono"),
            font_size: px(14.0),
            cell_width: px(10.0),
            cell_height: px(20.0),
        }
    }

    #[test]
    fn preedit_starts_at_cursor_and_cursor_follows_it() {
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(100.0)));
        let (text_origin, cursor) =
            preedit_layout(point(px(30.0), px(40.0)), px(50.0), &test_metrics(), bounds);
        assert_eq!(text_origin, point(px(30.0), px(40.0)));
        // 挿入位置を示すので、下のセルが全角でもカーソルは 1 セル幅
        assert_eq!(
            cursor,
            Bounds::new(point(px(80.0), px(40.0)), size(px(10.0), px(20.0)))
        );
    }

    #[test]
    fn preedit_near_right_edge_is_shifted_left() {
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(100.0)));
        let (text_origin, cursor) = preedit_layout(
            point(px(170.0), px(40.0)),
            px(50.0),
            &test_metrics(),
            bounds,
        );
        // 文字列とカーソル（計 60px）が右端に収まるよう左へずらす
        assert_eq!(text_origin, point(px(140.0), px(40.0)));
        assert_eq!(cursor.origin, point(px(190.0), px(40.0)));
    }

    #[test]
    fn preedit_wider_than_terminal_starts_at_left_edge() {
        let bounds = Bounds::new(point(px(5.0), px(0.0)), size(px(100.0), px(100.0)));
        let (text_origin, _) = preedit_layout(
            point(px(50.0), px(40.0)),
            px(300.0),
            &test_metrics(),
            bounds,
        );
        assert_eq!(text_origin, point(px(5.0), px(40.0)));
    }

    #[test]
    fn cell_at_maps_positions_into_the_grid() {
        let metrics = test_metrics();
        let origin = point(px(5.0), px(5.0));
        let grid = GridSize::from_pixels(100.0, 100.0, 10.0, 20.0);
        assert_eq!(
            cell_at(point(px(5.0), px(5.0)), origin, &metrics, grid),
            (0, 0)
        );
        assert_eq!(
            cell_at(point(px(39.0), px(46.0)), origin, &metrics, grid),
            (3, 2)
        );
        // 余白や外側は端のセルに丸める
        assert_eq!(
            cell_at(point(px(0.0), px(0.0)), origin, &metrics, grid),
            (0, 0)
        );
        assert_eq!(
            cell_at(point(px(999.0), px(999.0)), origin, &metrics, grid),
            (9, 4)
        );
    }

    #[test]
    fn selection_area_covers_the_selected_cells_of_the_row() {
        let area = selection_area(point(px(5.0), px(5.0)), &test_metrics(), 2, &(3..7));
        assert_eq!(
            area,
            Bounds::new(point(px(35.0), px(45.0)), size(px(40.0), px(20.0)))
        );
    }

    #[test]
    fn pointer_cell_tells_the_side_of_the_cell() {
        let metrics = test_metrics();
        let origin = point(px(5.0), px(5.0));
        let grid = GridSize::from_pixels(100.0, 100.0, 10.0, 20.0);
        let cell = |x: f32, y: f32| pointer_cell(point(px(x), px(y)), origin, &metrics, grid);
        // 2 列目（x = 15..25）の左半分と右半分
        assert_eq!(
            cell(17.0, 30.0),
            PointerCell {
                col: 1,
                row: 1,
                side: Side::Left,
                beyond: None
            }
        );
        assert_eq!(cell(23.0, 30.0).side, Side::Right);
        // 左右の外は端のセルの外側
        assert_eq!((cell(0.0, 30.0).col, cell(0.0, 30.0).side), (0, Side::Left));
        assert_eq!(
            (cell(999.0, 30.0).col, cell(999.0, 30.0).side),
            (9, Side::Right)
        );
    }

    #[test]
    fn pointer_cell_tells_when_it_is_above_or_below_the_grid() {
        let metrics = test_metrics();
        let origin = point(px(5.0), px(5.0));
        let grid = GridSize::from_pixels(100.0, 100.0, 10.0, 20.0);
        let cell = |y: f32| pointer_cell(point(px(17.0), px(y)), origin, &metrics, grid);
        // 上端より上は 1 行目、下端より下は最終行に丸め、外に出たことを返す
        assert_eq!((cell(4.0).row, cell(4.0).beyond), (0, Some(Beyond::Above)));
        assert_eq!((cell(5.0).row, cell(5.0).beyond), (0, None));
        assert_eq!((cell(104.0).row, cell(104.0).beyond), (4, None));
        assert_eq!(
            (cell(105.0).row, cell(105.0).beyond),
            (4, Some(Beyond::Below))
        );
    }

    mod config {
        use super::*;
        use crate::config::Config;
        use crate::terminal::{SpawnOptions, Terminal};
        use crate::workspace_view::INITIAL_SIZE;
        use gpui::TestAppContext;

        #[gpui::test]
        fn uses_configured_font_size_and_line_height(cx: &mut TestAppContext) {
            let options = SpawnOptions {
                program: Some(("sleep".into(), vec!["30".into()])),
                cwd: None,
            };
            let (terminal, events) = Terminal::spawn(options, INITIAL_SIZE).unwrap();
            let config = Config {
                font_size: 20.0,
                line_height: 1.5,
                ..Config::default()
            };
            let (view, cx) = cx.add_window_view(|window, cx| {
                TerminalView::new(terminal, events, &config, window, cx)
            });
            view.read_with(cx, |view, _| {
                assert_eq!(view.metrics.font_size, px(20.0));
                assert_eq!(view.metrics.cell_height, px(30.0));
            });
        }

        #[gpui::test]
        fn uses_terminal_colors_of_the_theme(cx: &mut TestAppContext) {
            let options = SpawnOptions {
                program: Some(("sleep".into(), vec!["30".into()])),
                cwd: None,
            };
            let (terminal, events) = Terminal::spawn(options, INITIAL_SIZE).unwrap();
            let light = crate::theme::builtin("kugutsu-light").unwrap().clone();
            let config = Config {
                theme: light.clone(),
                ..Config::default()
            };
            let (view, cx) = cx.add_window_view(|window, cx| {
                TerminalView::new(terminal, events, &config, window, cx)
            });
            view.read_with(cx, |view, _| {
                assert_eq!(view.colors, light.terminal);
                assert_eq!(view.selection_color, ui::selection_color(light.ui.accent));
            });
        }

        #[gpui::test]
        fn apply_config_replaces_metrics_and_colors(cx: &mut TestAppContext) {
            let options = SpawnOptions {
                program: Some(("sleep".into(), vec!["30".into()])),
                cwd: None,
            };
            let (terminal, events) = Terminal::spawn(options, INITIAL_SIZE).unwrap();
            let (view, cx) = cx.add_window_view(|window, cx| {
                TerminalView::new(terminal, events, &Config::default(), window, cx)
            });
            let light = crate::theme::builtin("kugutsu-light").unwrap().clone();
            let config = Config {
                font_size: 20.0,
                line_height: 1.5,
                theme: light.clone(),
                ..Config::default()
            };
            view.update_in(cx, |view, window, cx| {
                view.apply_config(&config, window, cx)
            });
            view.read_with(cx, |view, _| {
                assert_eq!(view.metrics.font_size, px(20.0));
                assert_eq!(view.metrics.cell_height, px(30.0));
                assert_eq!(view.colors, light.terminal);
                assert_eq!(view.selection_color, ui::selection_color(light.ui.accent));
            });
        }
    }

    mod scrolling {
        use super::ime::{open_script, wait_for_screen};
        use super::*;
        use gpui::{Entity, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext};

        /// 画面からあふれる出力をした後に `ready` を表示し、1 行読んで `got:<行>|` と表示する。
        const LONG_OUTPUT: &str =
            "seq 1 200; printf ready; read line; printf \"got:$line|\"; sleep 30";

        fn wheel(cx: &mut VisualTestContext, lines: f32) {
            wheel_at(cx, point(px(20.0), px(20.0)), lines);
        }

        fn wheel_at(cx: &mut VisualTestContext, position: Point<Pixels>, lines: f32) {
            cx.simulate_event(ScrollWheelEvent {
                position,
                delta: ScrollDelta::Lines(point(0.0, lines)),
                ..ScrollWheelEvent::default()
            });
        }

        fn display_offset(view: &Entity<TerminalView>, cx: &mut VisualTestContext) -> usize {
            view.read_with(cx, |view, _| view.terminal.display_offset())
        }

        #[gpui::test]
        fn wheel_scrolls_through_scrollback(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, LONG_OUTPUT);
            wheel(cx, 3.0);
            assert_eq!(display_offset(&view, cx), 3);
            wheel(cx, -1.0);
            assert_eq!(display_offset(&view, cx), 2);
        }

        #[gpui::test]
        fn typing_returns_to_bottom(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, LONG_OUTPUT);
            wheel(cx, 3.0);
            cx.simulate_input("ab");
            assert_eq!(display_offset(&view, cx), 0);
            cx.simulate_keystrokes("enter");
            wait_for_screen(&view, cx, "got:ab|");
        }

        #[gpui::test]
        fn shift_page_keys_scroll_without_reaching_the_program(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, LONG_OUTPUT);
            let rows = view.read_with(cx, |view, _| view.grid_size().rows as usize);
            cx.simulate_keystrokes("shift-pageup shift-pageup");
            assert_eq!(display_offset(&view, cx), rows * 2);
            cx.simulate_keystrokes("shift-pagedown");
            assert_eq!(display_offset(&view, cx), rows);
            cx.simulate_keystrokes("enter");
            wait_for_screen(&view, cx, "got:|");
        }

        #[gpui::test]
        fn wheel_is_reported_to_programs_using_the_mouse(cx: &mut TestAppContext) {
            // SGR 形式のマウスレポートを有効にし、届いた 10 バイトを表示する
            let script = "stty raw -echo; printf '\\033[?1000h\\033[?1006hready'; \
                reply=$(dd bs=1 count=10 2>/dev/null); \
                printf 'got:%s|' \"$reply\" | tr -d '\\033'; sleep 30";
            let (view, cx) = open_script(cx, script);
            let metrics = view.read_with(cx, |view, _| view.metrics.clone());
            // 3 列目・2 行目のセルの中
            let position = point(
                px(PADDING) + metrics.cell_width * 2.5,
                px(PADDING) + metrics.cell_height * 1.5,
            );
            wheel_at(cx, position, 1.0);
            wait_for_screen(&view, cx, "got:[<64;3;2M|");
        }

        #[gpui::test]
        fn wheel_sends_arrows_on_alternate_screen(cx: &mut TestAppContext) {
            let script = "stty raw -echo; printf '\\033[?1049hready'; \
                reply=$(dd bs=1 count=6 2>/dev/null); \
                printf 'got:%s|' \"$reply\" | tr -d '\\033'; sleep 30";
            let (view, cx) = open_script(cx, script);
            wheel(cx, -2.0);
            wait_for_screen(&view, cx, "got:[B[B|");
        }
    }

    mod scroll_mode {
        use super::ime::{open_script, set_preedit, wait_for_screen};
        use super::*;
        use gpui::{Entity, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext};
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        /// 画面からあふれる出力をした後に `ready` を表示し、1 行読んで `got:<行>|` と表示する。
        const LONG_OUTPUT: &str =
            "seq 1 200; printf ready; read line; printf \"got:$line|\"; sleep 30";

        pub(super) fn display_offset(
            view: &Entity<TerminalView>,
            cx: &mut VisualTestContext,
        ) -> usize {
            view.read_with(cx, |view, _| view.terminal.display_offset())
        }

        fn enter(view: &Entity<TerminalView>, cx: &mut VisualTestContext) {
            view.update(cx, |view, cx| view.enter_scroll_mode(cx));
        }

        fn in_scroll_mode(view: &Entity<TerminalView>, cx: &mut VisualTestContext) -> bool {
            view.read_with(cx, |view, _| view.scroll_position().is_some())
        }

        pub(super) fn top_row(view: &Entity<TerminalView>, cx: &mut VisualTestContext) -> String {
            view.read_with(cx, |view, _| {
                view.terminal.snapshot(&view.colors).rows[0].text()
            })
        }

        /// `condition` が成り立つまで待つ（PTY の出力と Wakeup の到着は実時間で起きるため）。
        pub(super) fn wait_until(
            view: &Entity<TerminalView>,
            cx: &mut VisualTestContext,
            what: &str,
            condition: impl Fn(&TerminalView) -> bool,
        ) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                cx.run_until_parked();
                if view.read_with(cx, |view, _| condition(view)) {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        /// テストごとに異なる一時ファイルのパス（スクリプトに出力のきっかけを伝える）。
        fn signal_path() -> PathBuf {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            std::env::temp_dir().join(format!(
                "kugutsu-scroll-mode-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ))
        }

        /// `path` ができるまで待つシェルの断片。
        fn wait_for_file(path: &std::path::Path) -> String {
            format!("while [ ! -e '{}' ]; do sleep 0.05; done", path.display())
        }

        #[gpui::test]
        fn keys_scroll_by_lines_half_pages_and_pages(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, LONG_OUTPUT);
            let rows = view.read_with(cx, |view, _| view.grid_size().rows as usize);
            let half = (rows / 2).max(1);
            enter(&view, cx);
            let steps = [
                ("k k", 2),
                ("j", 1),
                ("up", 2),
                ("down", 1),
                ("ctrl-u", 1 + half),
                ("ctrl-d", 1),
                ("ctrl-b", 1 + rows),
                ("pageup", 1 + rows * 2),
                ("ctrl-f", 1 + rows),
                ("pagedown", 1),
                ("shift-g", 0),
            ];
            for (keys, expected) in steps {
                cx.simulate_keystrokes(keys);
                assert_eq!(display_offset(&view, cx), expected, "{keys}");
            }
            cx.simulate_keystrokes("g");
            let history = view.read_with(cx, |view, _| view.terminal.history_size());
            assert_eq!(display_offset(&view, cx), history);
            assert_eq!(
                view.read_with(cx, |view, _| view.scroll_position()),
                Some((history, history))
            );
        }

        #[gpui::test]
        fn q_and_escape_leave_scroll_mode_at_the_bottom(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, LONG_OUTPUT);
            for key in ["q", "escape"] {
                enter(&view, cx);
                assert!(in_scroll_mode(&view, cx), "{key}");
                cx.simulate_keystrokes("k k k");
                cx.simulate_keystrokes(key);
                assert!(!in_scroll_mode(&view, cx), "{key}");
                assert_eq!(display_offset(&view, cx), 0, "{key}");
            }
        }

        #[gpui::test]
        fn keys_in_scroll_mode_do_not_reach_the_program(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, LONG_OUTPUT);
            enter(&view, cx);
            cx.simulate_keystrokes("a x enter");
            assert!(in_scroll_mode(&view, cx));
            cx.simulate_keystrokes("q b enter");
            wait_for_screen(&view, cx, "got:b|");
        }

        #[gpui::test]
        fn scroll_mode_is_not_entered_on_alternate_screen(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, "printf '\\033[?1049hready'; sleep 30");
            enter(&view, cx);
            assert!(!in_scroll_mode(&view, cx));
        }

        /// モードに入ってから一時ファイルを作ると、10 行出力して `done` を表示する。
        fn open_with_delayed_output(
            cx: &mut TestAppContext,
        ) -> (Entity<TerminalView>, &mut VisualTestContext, PathBuf) {
            let signal = signal_path();
            let script = format!(
                "seq 1 200; printf ready; {}; seq 1 10; printf done; sleep 30",
                wait_for_file(&signal)
            );
            let (view, cx) = open_script(cx, &script);
            (view, cx, signal)
        }

        #[gpui::test]
        fn new_output_keeps_the_position_at_the_bottom(cx: &mut TestAppContext) {
            let (view, cx, signal) = open_with_delayed_output(cx);
            enter(&view, cx);
            let top = top_row(&view, cx);
            std::fs::write(&signal, "").unwrap();
            wait_for_screen(&view, cx, "done");
            wait_until(&view, cx, "position kept", |view| {
                view.terminal.display_offset() > 0
            });
            assert_eq!(top_row(&view, cx), top);
            let _ = std::fs::remove_file(signal);
        }

        #[gpui::test]
        fn new_output_keeps_the_position_when_scrolled_back(cx: &mut TestAppContext) {
            let (view, cx, signal) = open_with_delayed_output(cx);
            enter(&view, cx);
            cx.simulate_keystrokes("k k k");
            let top = top_row(&view, cx);
            std::fs::write(&signal, "").unwrap();
            wait_for_screen(&view, cx, "done");
            wait_until(&view, cx, "position kept", |view| {
                view.terminal.display_offset() > 3
            });
            assert_eq!(top_row(&view, cx), top);
            let _ = std::fs::remove_file(signal);
        }

        #[gpui::test]
        fn alternate_screen_in_between_does_not_move_the_view(cx: &mut TestAppContext) {
            let enter_alt = signal_path();
            let leave_alt = signal_path();
            let script = format!(
                "seq 1 200; printf ready; {}; printf '\\033[?1049h'; {}; \
                 printf '\\033[?1049ldone'; sleep 30",
                wait_for_file(&enter_alt),
                wait_for_file(&leave_alt)
            );
            let (view, cx) = open_script(cx, &script);
            enter(&view, cx);
            std::fs::write(&enter_alt, "").unwrap();
            // alternate screen 中の状態（スクロールバック 0）を基準として見るまで待つ
            wait_until(&view, cx, "alternate screen seen", |view| {
                view.scroll_mode.is_some_and(|anchor| anchor.alt_screen)
            });
            std::fs::write(&leave_alt, "").unwrap();
            wait_until(&view, cx, "primary screen seen", |view| {
                view.scroll_mode.is_some_and(|anchor| !anchor.alt_screen)
            });
            assert_eq!(display_offset(&view, cx), 0);
            let _ = std::fs::remove_file(enter_alt);
            let _ = std::fs::remove_file(leave_alt);
        }

        #[gpui::test]
        fn narrowing_the_window_does_not_move_the_view(cx: &mut TestAppContext) {
            // 狭めると折り返しがやり直され、スクロールバックが増える長い行
            let script = "for i in $(seq 1 50); do printf '%0150d\\n' 0; done; \
                printf ready; sleep 30";
            let (view, cx) = open_script(cx, script);
            cx.run_until_parked();
            enter(&view, cx);
            let before = view.read_with(cx, |view, _| view.terminal.anchor());
            // 高さはそのままで幅だけ狭める（行数も変わると、列数を見なくても基準を取り直してしまう）
            let viewport = cx.update(|window, _| window.viewport_size());
            cx.simulate_resize(size(px(300.0), viewport.height));
            wait_until(&view, cx, "resize", |view| {
                view.terminal.size().cols as usize != before.cols
            });
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let after = view.read_with(cx, |view, _| view.terminal.anchor());
            assert_eq!(after.rows, before.rows);
            assert!(after.history > before.history, "{before:?} {after:?}");
            assert_eq!(display_offset(&view, cx), 0);
        }

        #[gpui::test]
        fn wheel_scrolls_back_even_when_the_program_uses_the_mouse(cx: &mut TestAppContext) {
            let script = "seq 1 200; printf '\\033[?1000h\\033[?1006hready'; sleep 30";
            let (view, cx) = open_script(cx, script);
            enter(&view, cx);
            cx.simulate_event(ScrollWheelEvent {
                position: point(px(20.0), px(20.0)),
                delta: ScrollDelta::Lines(point(0.0, 3.0)),
                ..ScrollWheelEvent::default()
            });
            assert_eq!(display_offset(&view, cx), 3);
        }

        #[gpui::test]
        fn ime_text_is_discarded_in_scroll_mode(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, LONG_OUTPUT);
            set_preedit(&view, cx, "にほん");
            // 変換中にモードに入ると変換中文字列は捨てる
            enter(&view, cx);
            assert_eq!(view.read_with(cx, |view, _| view.marked_text.clone()), None);
            set_preedit(&view, cx, "にほん");
            assert_eq!(view.read_with(cx, |view, _| view.marked_text.clone()), None);
            view.update_in(cx, |view, window, cx| {
                view.replace_text_in_range(None, "日本", window, cx)
            });
            cx.simulate_keystrokes("q b enter");
            wait_for_screen(&view, cx, "got:b|");
        }
    }

    mod selection {
        use super::ime::{open_script, wait_for_screen};
        use super::scroll_mode::{display_offset, top_row, wait_until};
        use super::*;
        use gpui::{Entity, ScrollDelta, TestAppContext, VisualTestContext};

        /// 2 行の文字列を表示し、1 行読んで `got:<行>|` と表示する。
        const TWO_LINES: &str = "printf 'hello world\\r\\nsecond line\\r\\nready'; \
            read line; printf \"got:$line|\"; sleep 30";

        /// 画面からあふれる出力をした後に `ready` を表示する。
        const LONG_OUTPUT: &str = "seq 1 200; printf ready; sleep 30";

        /// この OS のコピーキー。
        const COPY: &str = if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-shift-c"
        };

        /// マウスレポートを有効にし（`modes` は DECSET の番号）、届いた `count` バイトを ESC を除いて
        /// `got:<バイト列>|` と表示する。
        fn reporting_script(modes: &str, count: usize) -> String {
            format!(
                "stty raw -echo; printf '{modes}ready'; \
                 reply=$(dd bs=1 count={count} 2>/dev/null); \
                 printf 'got:%s|' \"$reply\" | tr -d '\\033'; sleep 30"
            )
        }

        /// `col` 列 `row` 行のセルの中の位置。`x` はセルの幅に対する割合（0.25 なら左寄り）。
        fn cell(
            view: &Entity<TerminalView>,
            cx: &mut VisualTestContext,
            col: usize,
            row: usize,
            x: f32,
        ) -> Point<Pixels> {
            let metrics = view.read_with(cx, |view, _| view.metrics.clone());
            point(
                px(PADDING) + metrics.cell_width * (col as f32 + x),
                px(PADDING) + metrics.cell_height * (row as f32 + 0.5),
            )
        }

        fn selection_text(
            view: &Entity<TerminalView>,
            cx: &mut VisualTestContext,
        ) -> Option<String> {
            view.read_with(cx, |view, _| view.terminal.selection_text())
        }

        /// 画面の先頭行の文字列（行末の空白は除く）。
        fn top_line(view: &Entity<TerminalView>, cx: &mut VisualTestContext) -> String {
            top_row(view, cx).trim_end().to_string()
        }

        /// 実機と同じく、1 回目から `count` 回目までのクリックを down と up の順に送る。
        fn click_n(cx: &mut VisualTestContext, position: Point<Pixels>, count: usize) {
            for click_count in 1..=count {
                cx.simulate_event(MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::none(),
                    click_count,
                    first_mouse: false,
                });
                cx.simulate_event(MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::none(),
                    click_count,
                });
            }
        }

        fn drag(
            cx: &mut VisualTestContext,
            from: Point<Pixels>,
            to: Point<Pixels>,
            modifiers: Modifiers,
        ) {
            cx.simulate_mouse_down(from, MouseButton::Left, modifiers);
            cx.simulate_mouse_move(to, Some(MouseButton::Left), modifiers);
            cx.simulate_mouse_up(to, MouseButton::Left, modifiers);
        }

        fn clipboard(cx: &mut VisualTestContext) -> Option<String> {
            cx.read_from_clipboard().and_then(|item| item.text())
        }

        #[gpui::test]
        fn dragging_selects_text(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, TWO_LINES);
            let from = cell(&view, cx, 6, 0, 0.25);
            let to = cell(&view, cx, 5, 1, 0.75);
            drag(cx, from, to, Modifiers::none());
            assert_eq!(selection_text(&view, cx).as_deref(), Some("world\nsecond"));
            // ハイライトに使う範囲もスナップショットに載る
            let (rows, cols) = view.read_with(cx, |view, _| {
                (
                    view.terminal.snapshot(&view.colors).rows,
                    usize::from(view.grid_size().cols),
                )
            });
            assert_eq!(rows[0].selection, Some(6..cols));
            assert_eq!(rows[1].selection, Some(0..6));
        }

        #[gpui::test]
        fn double_click_selects_a_word(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, TWO_LINES);
            let at = cell(&view, cx, 8, 0, 0.5);
            click_n(cx, at, 2);
            assert_eq!(selection_text(&view, cx).as_deref(), Some("world"));
        }

        #[gpui::test]
        fn triple_click_selects_a_line(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, TWO_LINES);
            let at = cell(&view, cx, 2, 1, 0.5);
            click_n(cx, at, 3);
            assert_eq!(selection_text(&view, cx).as_deref(), Some("second line\n"));
        }

        #[gpui::test]
        fn plain_click_clears_the_selection(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, TWO_LINES);
            let from = cell(&view, cx, 0, 0, 0.25);
            let to = cell(&view, cx, 4, 0, 0.75);
            drag(cx, from, to, Modifiers::none());
            assert_eq!(selection_text(&view, cx).as_deref(), Some("hello"));
            let at = cell(&view, cx, 2, 1, 0.5);
            cx.simulate_click(at, Modifiers::none());
            assert_eq!(selection_text(&view, cx), None);
        }

        #[gpui::test]
        fn dragging_past_the_edges_scrolls_the_scrollback(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, LONG_OUTPUT);
            let top: usize = top_line(&view, cx).parse().unwrap();
            let start = cell(&view, cx, 0, 0, 0.25);
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            // 上端より上へ動かすたびに 1 行ずつさかのぼる
            for y in [3.0, 2.0, 1.0] {
                let above = point(start.x, px(y));
                cx.simulate_mouse_move(above, Some(MouseButton::Left), Modifiers::none());
            }
            assert_eq!(display_offset(&view, cx), 3);
            // 終点は 3 行上の行頭、始点は元の先頭行の行頭なので、その間の 3 行が選ばれる（末尾の改行は付かない）
            let expected = format!("{}\n{}\n{}", top - 3, top - 2, top - 1);
            assert_eq!(
                selection_text(&view, cx).as_deref(),
                Some(expected.as_str())
            );
            // 下端より下へ動かすと最下部の方へ戻る
            for y in [10_000.0, 10_001.0] {
                let below = point(start.x, px(y));
                cx.simulate_mouse_move(below, Some(MouseButton::Left), Modifiers::none());
            }
            assert_eq!(display_offset(&view, cx), 1);
            // 終点は最下行（1 行さかのぼっているので ready の 1 行上の 200）の行頭
            let expected: Vec<String> = (top..200).map(|n| n.to_string()).collect();
            assert_eq!(selection_text(&view, cx), Some(expected.join("\n")));
            cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
        }

        #[gpui::test]
        fn holding_still_past_the_edge_scrolls_only_once(cx: &mut TestAppContext) {
            // macOS の gpui はボタンを押したまま止めている間も、同じ位置の移動を送り直す
            let (view, cx) = open_script(cx, LONG_OUTPUT);
            let start = cell(&view, cx, 0, 0, 0.25);
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            let above = point(start.x, px(1.0));
            for _ in 0..3 {
                cx.simulate_mouse_move(above, Some(MouseButton::Left), Modifiers::none());
            }
            assert_eq!(display_offset(&view, cx), 1);
            cx.simulate_mouse_up(above, MouseButton::Left, Modifiers::none());
        }

        #[gpui::test]
        fn dragging_while_scrolled_back_selects_the_scrollback(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, LONG_OUTPUT);
            cx.simulate_event(ScrollWheelEvent {
                position: point(px(20.0), px(20.0)),
                delta: ScrollDelta::Lines(point(0.0, 5.0)),
                ..ScrollWheelEvent::default()
            });
            assert_eq!(display_offset(&view, cx), 5);
            let top = top_line(&view, cx);
            let from = cell(&view, cx, 0, 0, 0.25);
            let to = cell(&view, cx, 2, 0, 0.75);
            drag(cx, from, to, Modifiers::none());
            assert_eq!(selection_text(&view, cx), Some(top));
        }

        #[gpui::test]
        fn copy_key_writes_the_selection_to_the_clipboard(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, TWO_LINES);
            let from = cell(&view, cx, 0, 1, 0.25);
            let to = cell(&view, cx, 10, 1, 0.75);
            drag(cx, from, to, Modifiers::none());
            cx.simulate_keystrokes(COPY);
            assert_eq!(clipboard(cx).as_deref(), Some("second line"));
            // コピーしても選択は残る
            assert_eq!(selection_text(&view, cx).as_deref(), Some("second line"));
            // キーはプログラムへ届かない（Linux で 0x03 が届けば sh が終了し、got: は表示されない）
            cx.simulate_keystrokes("x enter");
            wait_for_screen(&view, cx, "got:x|");
        }

        #[cfg(not(target_os = "macos"))]
        #[gpui::test]
        fn copy_key_without_selection_reaches_the_program(cx: &mut TestAppContext) {
            // 届いた 1 バイトを 8 進で表示する
            let script = "stty raw -echo; printf ready; \
                reply=$(dd bs=1 count=1 2>/dev/null | od -An -to1 | tr -s ' \\n' ' '); \
                printf 'got:%s|' \"$reply\"; sleep 30";
            let (view, cx) = open_script(cx, script);
            cx.simulate_keystrokes(COPY);
            wait_for_screen(&view, cx, "got: 003 |");
            assert_eq!(clipboard(cx), None);
        }

        #[gpui::test]
        fn copy_key_copies_in_scroll_mode(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, LONG_OUTPUT);
            view.update(cx, |view, cx| view.enter_scroll_mode(cx));
            let top = top_line(&view, cx);
            let from = cell(&view, cx, 0, 0, 0.25);
            let to = cell(&view, cx, 2, 0, 0.75);
            drag(cx, from, to, Modifiers::none());
            cx.simulate_keystrokes(COPY);
            assert_eq!(clipboard(cx), Some(top));
            assert!(view.read_with(cx, |view, _| view.scroll_position().is_some()));
        }

        #[gpui::test]
        fn drag_is_reported_to_programs_using_the_mouse(cx: &mut TestAppContext) {
            // 押下 ESC[<0;3;2M（9 バイト）、ドラッグ ESC[<32;5;2M（10）、離し ESC[<0;5;2m（9）
            let script = reporting_script("\\033[?1002h\\033[?1006h", 28);
            let (view, cx) = open_script(cx, &script);
            let from = cell(&view, cx, 2, 1, 0.5);
            let to = cell(&view, cx, 4, 1, 0.25);
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
            // 同じセルの中の移動は送らない
            let same_cell = cell(&view, cx, 4, 1, 0.75);
            cx.simulate_mouse_move(same_cell, Some(MouseButton::Left), Modifiers::none());
            cx.simulate_mouse_up(same_cell, MouseButton::Left, Modifiers::none());
            wait_for_screen(&view, cx, "got:[<0;3;2M[<32;5;2M[<0;5;2m|");
            assert_eq!(selection_text(&view, cx), None);
        }

        #[gpui::test]
        fn drags_are_not_reported_in_click_only_mode(cx: &mut TestAppContext) {
            // DECSET 1000 だけなら押下と離しだけを送る（9 + 9 バイト）
            let script = reporting_script("\\033[?1000h\\033[?1006h", 18);
            let (view, cx) = open_script(cx, &script);
            let from = cell(&view, cx, 2, 1, 0.5);
            let to = cell(&view, cx, 4, 1, 0.5);
            drag(cx, from, to, Modifiers::none());
            wait_for_screen(&view, cx, "got:[<0;3;2M[<0;5;2m|");
        }

        #[gpui::test]
        fn middle_and_right_clicks_are_reported_to_programs_using_the_mouse(
            cx: &mut TestAppContext,
        ) {
            // 中ボタンの押下と離し、右ボタンの押下と離し（9 バイトずつ）
            let script = reporting_script("\\033[?1000h\\033[?1006h", 36);
            let (view, cx) = open_script(cx, &script);
            let at = cell(&view, cx, 2, 1, 0.5);
            for button in [MouseButton::Middle, MouseButton::Right] {
                cx.simulate_mouse_down(at, button, Modifiers::none());
                cx.simulate_mouse_up(at, button, Modifiers::none());
            }
            wait_for_screen(&view, cx, "got:[<1;3;2M[<1;3;2m[<2;3;2M[<2;3;2m|");
        }

        #[gpui::test]
        fn pressing_another_button_releases_the_first_one(cx: &mut TestAppContext) {
            // 左の押下、右を押したときに送る左の離し、右の押下（9 バイトずつ）
            let script = reporting_script("\\033[?1002h\\033[?1006h", 27);
            let (view, cx) = open_script(cx, &script);
            let at = cell(&view, cx, 2, 1, 0.5);
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            wait_for_screen(&view, cx, "got:[<0;3;2M[<0;3;2m[<2;3;2M|");
        }

        #[gpui::test]
        fn drag_ends_when_the_program_stops_using_the_mouse(cx: &mut TestAppContext) {
            // 押下の 9 バイトを読んだらマウスレポートをやめ、次に届いた 1 バイトを表示する
            let script = "stty raw -echo; printf '\\033[?1002h\\033[?1006hready'; \
                dd bs=1 count=9 >/dev/null 2>&1; printf '\\033[?1002l\\033[?1006loff'; \
                reply=$(dd bs=1 count=1 2>/dev/null); printf 'got:%s|' \"$reply\"; sleep 30";
            let (view, cx) = open_script(cx, script);
            let from = cell(&view, cx, 2, 1, 0.5);
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            wait_for_screen(&view, cx, "off");
            wait_until(&view, cx, "mouse reporting off", |view| {
                view.terminal.click_reporting().is_none()
            });
            // 移動も離しも送らない（最初に届くのが目印の z）
            let to = cell(&view, cx, 4, 1, 0.5);
            cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
            cx.simulate_keystrokes("z");
            wait_for_screen(&view, cx, "got:z|");
        }

        #[gpui::test]
        fn shift_drag_selects_while_the_program_uses_the_mouse(cx: &mut TestAppContext) {
            let script = format!(
                "printf 'hello world\\r\\n'; {}",
                reporting_script("\\033[?1002h\\033[?1006h", 1)
            );
            let (view, cx) = open_script(cx, &script);
            let from = cell(&view, cx, 0, 0, 0.25);
            let to = cell(&view, cx, 4, 0, 0.75);
            drag(cx, from, to, Modifiers::shift());
            assert_eq!(selection_text(&view, cx).as_deref(), Some("hello"));
            // プログラムには何も届いていない（最初に届くのが目印の z）
            cx.simulate_keystrokes("z");
            wait_for_screen(&view, cx, "got:z|");
        }

        #[gpui::test]
        fn other_buttons_do_nothing_without_mouse_reporting(cx: &mut TestAppContext) {
            let script = "printf 'hello world\\r\\n'; stty raw -echo; printf ready; \
                reply=$(dd bs=1 count=1 2>/dev/null); printf 'got:%s|' \"$reply\"; sleep 30";
            let (view, cx) = open_script(cx, script);
            let from = cell(&view, cx, 0, 0, 0.25);
            let to = cell(&view, cx, 4, 0, 0.75);
            for button in [MouseButton::Middle, MouseButton::Right] {
                cx.simulate_mouse_down(from, button, Modifiers::none());
                cx.simulate_mouse_move(to, Some(button), Modifiers::none());
                cx.simulate_mouse_up(to, button, Modifiers::none());
                assert_eq!(selection_text(&view, cx), None, "{button:?}");
            }
            cx.simulate_keystrokes("z");
            wait_for_screen(&view, cx, "got:z|");
        }

        #[gpui::test]
        fn drag_in_scroll_mode_selects_even_when_the_program_uses_the_mouse(
            cx: &mut TestAppContext,
        ) {
            let script = format!(
                "seq 1 200; {}",
                reporting_script("\\033[?1002h\\033[?1006h", 1)
            );
            let (view, cx) = open_script(cx, &script);
            view.update(cx, |view, cx| view.enter_scroll_mode(cx));
            let top = top_line(&view, cx);
            let from = cell(&view, cx, 0, 0, 0.25);
            let to = cell(&view, cx, 2, 0, 0.75);
            drag(cx, from, to, Modifiers::none());
            assert_eq!(selection_text(&view, cx), Some(top));
            cx.simulate_keystrokes("q z");
            wait_for_screen(&view, cx, "got:z|");
        }

        #[gpui::test]
        fn lost_mouse_up_ends_the_selecting_drag(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, TWO_LINES);
            let from = cell(&view, cx, 0, 0, 0.25);
            let to = cell(&view, cx, 4, 0, 0.75);
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
            // up を受け取れずにボタンが離れていた
            let elsewhere = cell(&view, cx, 6, 1, 0.75);
            cx.simulate_mouse_move(elsewhere, None, Modifiers::none());
            cx.simulate_mouse_move(elsewhere, Some(MouseButton::Left), Modifiers::none());
            assert_eq!(selection_text(&view, cx).as_deref(), Some("hello"));
        }

        #[gpui::test]
        fn lost_mouse_up_sends_the_release_to_the_program(cx: &mut TestAppContext) {
            // 押下 ESC[<0;3;2M と、ボタンが離れていたと分かったときの離し ESC[<0;3;2m（9 + 9 バイト）、
            // 目印の z（1 バイト）
            let script = reporting_script("\\033[?1002h\\033[?1006h", 19);
            let (view, cx) = open_script(cx, &script);
            let at = cell(&view, cx, 2, 1, 0.5);
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(at, None, Modifiers::none());
            // 遅れて届いた up では離しを二重に送らない
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
            cx.simulate_keystrokes("z");
            wait_for_screen(&view, cx, "got:[<0;3;2M[<0;3;2mz|");
        }

        #[gpui::test]
        fn shift_click_while_reporting_releases_the_reported_button(cx: &mut TestAppContext) {
            // 右の押下と、Shift+左クリックで選択を始めるときに送る右の離し（9 + 9 バイト）。離しには
            // そのとき押している Shift が付く（2 + 4）
            let script = reporting_script("\\033[?1002h\\033[?1006h", 18);
            let (view, cx) = open_script(cx, &script);
            let at = cell(&view, cx, 2, 1, 0.5);
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::shift());
            wait_for_screen(&view, cx, "got:[<2;3;2M[<6;3;2m|");
        }

        /// ビューが描き直しを求めた（`cx.notify`）回数を数える。
        fn count_notifications(
            view: &Entity<TerminalView>,
            cx: &mut VisualTestContext,
        ) -> (Rc<Cell<usize>>, gpui::Subscription) {
            let count = Rc::new(Cell::new(0));
            let subscription = cx.update({
                let count = count.clone();
                |_, cx| cx.observe(view, move |_, _| count.set(count.get() + 1))
            });
            (count, subscription)
        }

        #[gpui::test]
        fn selecting_redraws_only_when_the_end_moves(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, TWO_LINES);
            let (count, _subscription) = count_notifications(&view, cx);
            let from = cell(&view, cx, 0, 0, 0.25);
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            let after_down = count.get();
            assert!(after_down > 0, "pressing starts a selection to draw");
            let to = cell(&view, cx, 4, 0, 0.75);
            cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
            let after_move = count.get();
            assert!(after_move > after_down, "moving to another cell redraws");
            // 同じセルの同じ半分の中では描き直さない
            let same = cell(&view, cx, 4, 0, 0.9);
            cx.simulate_mouse_move(same, Some(MouseButton::Left), Modifiers::none());
            assert_eq!(count.get(), after_move);
            cx.simulate_mouse_up(same, MouseButton::Left, Modifiers::none());
        }

        #[gpui::test]
        fn resizing_clears_the_selection(cx: &mut TestAppContext) {
            let (view, cx) = open_script(cx, TWO_LINES);
            let from = cell(&view, cx, 0, 0, 0.25);
            let to = cell(&view, cx, 4, 0, 0.75);
            drag(cx, from, to, Modifiers::none());
            assert!(selection_text(&view, cx).is_some());
            let before = view.read_with(cx, |view, _| view.grid_size());
            let viewport = cx.update(|window, _| window.viewport_size());
            cx.simulate_resize(size(viewport.width, viewport.height - px(100.0)));
            wait_until(&view, cx, "resize", |view| view.grid_size() != before);
            assert_eq!(selection_text(&view, cx), None);
        }
    }

    mod keyboard {
        use super::ime::{open_script, wait_for_screen};
        use gpui::TestAppContext;

        #[gpui::test]
        fn shift_enter_reaches_the_program_as_escape_return(cx: &mut TestAppContext) {
            // 届いた 2 バイトを 8 進で表示する（ESC CR なら 033 015）
            let script = "stty raw -echo; printf ready; \
                reply=$(dd bs=1 count=2 2>/dev/null | od -An -to1 | tr -s ' \\n' ' '); \
                printf 'got:%s|' \"$reply\"; sleep 30";
            let (view, cx) = open_script(cx, script);
            cx.simulate_keystrokes("shift-enter");
            wait_for_screen(&view, cx, "got: 033 015 |");
        }
    }

    mod ime {
        use super::*;
        use crate::terminal::{SpawnOptions, Terminal};
        use crate::workspace_view::INITIAL_SIZE;
        use gpui::{Entity, EntityInputHandler, TestAppContext, VisualTestContext};
        use std::time::{Duration, Instant};

        /// 1 行読んで `got:<行>|` と表示するプログラムを動かすビューを開き、フォーカスする。
        fn open_reader(cx: &mut TestAppContext) -> (Entity<TerminalView>, &mut VisualTestContext) {
            // 出力直後にプロセスが終了するとその出力が画面に反映されないことがあるため、
            // 表示後もしばらく動かしておく
            open_script(
                cx,
                "printf ready; read line; printf \"got:$line|\"; sleep 30",
            )
        }

        /// `script` を動かすビューを開いてフォーカスし、`ready` が表示されるまで待つ。
        pub(super) fn open_script<'a>(
            cx: &'a mut TestAppContext,
            script: &str,
        ) -> (Entity<TerminalView>, &'a mut VisualTestContext) {
            let options = SpawnOptions {
                program: Some(("sh".into(), vec!["-c".into(), script.into()])),
                cwd: None,
            };
            let (terminal, events) = Terminal::spawn(options, INITIAL_SIZE).unwrap();
            let (view, cx) = cx.add_window_view(|window, cx| {
                TerminalView::new(terminal, events, &Config::default(), window, cx)
            });
            cx.update(|window, cx| window.focus(&view.focus_handle(cx)));
            wait_for_screen(&view, cx, "ready");
            (view, cx)
        }

        /// 画面に `needle` が現れるまで待つ（PTY 上のプロセスは実時間で動くため）。
        pub(super) fn wait_for_screen(
            view: &Entity<TerminalView>,
            cx: &mut VisualTestContext,
            needle: &str,
        ) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                cx.run_until_parked();
                let text = view.read_with(cx, |view, _| view.terminal.screen_lines().concat());
                if text.contains(needle) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "{needle:?} never shown: {text:?}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        pub(super) fn set_preedit(
            view: &Entity<TerminalView>,
            cx: &mut VisualTestContext,
            text: &str,
        ) {
            view.update_in(cx, |view, window, cx| {
                view.replace_and_mark_text_in_range(None, text, None, window, cx)
            });
        }

        fn commit(
            view: &Entity<TerminalView>,
            cx: &mut VisualTestContext,
            range: Option<std::ops::Range<usize>>,
            text: &str,
        ) {
            view.update_in(cx, |view, window, cx| {
                view.replace_text_in_range(range, text, window, cx)
            });
        }

        fn marked_range(
            view: &Entity<TerminalView>,
            cx: &mut VisualTestContext,
        ) -> Option<std::ops::Range<usize>> {
            view.update_in(cx, |view, window, cx| view.marked_text_range(window, cx))
        }

        #[gpui::test]
        fn ime_commit_writes_text_to_pty(cx: &mut TestAppContext) {
            let (view, cx) = open_reader(cx);
            set_preedit(&view, cx, "にほん");
            assert_eq!(marked_range(&view, cx), Some(0..3));

            commit(&view, cx, None, "日本");
            assert_eq!(marked_range(&view, cx), None);
            cx.simulate_keystrokes("enter");
            wait_for_screen(&view, cx, "got:日本|");
        }

        #[gpui::test]
        fn cancelled_preedit_is_not_sent_to_pty(cx: &mut TestAppContext) {
            let (view, cx) = open_reader(cx);
            set_preedit(&view, cx, "にほん");
            commit(&view, cx, Some(0..3), "");
            assert_eq!(marked_range(&view, cx), None);
            cx.simulate_keystrokes("enter");
            wait_for_screen(&view, cx, "got:|");
        }

        #[gpui::test]
        fn keys_are_not_sent_while_composing(cx: &mut TestAppContext) {
            let (view, cx) = open_reader(cx);
            set_preedit(&view, cx, "にほん");
            cx.simulate_keystrokes("enter");
            commit(&view, cx, None, "日本");
            cx.simulate_keystrokes("enter");
            wait_for_screen(&view, cx, "got:日本|");
        }

        #[gpui::test]
        fn ascii_input_is_not_doubled(cx: &mut TestAppContext) {
            let (view, cx) = open_reader(cx);
            cx.simulate_input("ab");
            cx.simulate_keystrokes("enter");
            wait_for_screen(&view, cx, "got:ab|");
        }

        #[gpui::test]
        fn selection_sits_at_end_of_preedit(cx: &mut TestAppContext) {
            let (view, cx) = open_reader(cx);
            set_preedit(&view, cx, "にほん");
            let selection = view
                .update_in(cx, |view, window, cx| {
                    view.selected_text_range(false, window, cx)
                })
                .unwrap();
            assert_eq!(selection.range, 3..3);
            let text = view.update_in(cx, |view, window, cx| {
                view.text_for_range(1..3, &mut None, window, cx)
            });
            assert_eq!(text.as_deref(), Some("ほん"));
        }

        #[gpui::test]
        fn ime_area_follows_hidden_cursor(cx: &mut TestAppContext) {
            // TUI のようにカーソルを隠して描くプログラム（2 行目の 3 列目にカーソル）
            let (view, cx) = open_script(cx, "printf 'ready\\r\\nab\\033[?25l'; sleep 30");
            set_preedit(&view, cx, "にほん");
            let element = Bounds::new(point(px(0.0), px(0.0)), size(px(400.0), px(300.0)));
            let (area, metrics) = view.update_in(cx, |view, window, cx| {
                (
                    view.bounds_for_range(0..0, element, window, cx),
                    view.metrics.clone(),
                )
            });
            assert_eq!(
                area,
                Some(cursor_cell_bounds(element.origin, &metrics, 1, 2))
            );
        }

        #[gpui::test]
        fn losing_focus_discards_preedit(cx: &mut TestAppContext) {
            let (view, cx) = open_reader(cx);
            // 非アクティブなウィンドウではフォーカスの変化が通知されない
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            set_preedit(&view, cx, "にほん");
            cx.update(|window, _| window.blur());
            cx.run_until_parked();
            assert_eq!(marked_range(&view, cx), None);

            // 戻ってきたらキー入力が効く
            cx.update(|window, cx| window.focus(&view.focus_handle(cx)));
            cx.simulate_input("ab");
            cx.simulate_keystrokes("enter");
            wait_for_screen(&view, cx, "got:ab|");
        }
    }

    mod directory {
        use super::scroll_mode::wait_until;
        use super::*;
        use crate::terminal::{SpawnOptions, Terminal};
        use crate::workspace_view::INITIAL_SIZE;
        use gpui::TestAppContext;
        use std::cell::RefCell;

        #[gpui::test]
        fn records_reported_directories_and_emits_only_on_change(cx: &mut TestAppContext) {
            // 購読してから入力で始め、同じディレクトリを 2 回続けて報告してから、別のディレクトリを
            // 報告する
            let script = "read _; \
                printf '\\033]7;file://h/tmp/a\\007\\033]7;file://h/tmp/a\\007'; \
                printf '\\033]7;file://h/tmp/b\\007'; sleep 30";
            let options = SpawnOptions {
                program: Some(("sh".into(), vec!["-c".into(), script.into()])),
                cwd: None,
            };
            let (terminal, events) = Terminal::spawn(options, INITIAL_SIZE).unwrap();
            let (view, cx) = cx.add_window_view(|window, cx| {
                TerminalView::new(terminal, events, &Config::default(), window, cx)
            });
            // DirectoryChanged を受けた時点のディレクトリを記録する
            let seen = Rc::new(RefCell::new(Vec::new()));
            let _subscription = cx.update({
                let seen = seen.clone();
                |_, cx| {
                    cx.subscribe(&view, move |view, event, cx| {
                        if *event == TerminalViewEvent::DirectoryChanged {
                            let dir = view.read(cx).reported_directory().map(Path::to_path_buf);
                            seen.borrow_mut().push(dir);
                        }
                    })
                }
            });
            assert!(view.read_with(cx, |view, _| view.reported_directory().is_none()));
            view.read_with(cx, |view, _| view.terminal.write(b"\r".as_slice()));

            let b = Path::new("/tmp/b");
            wait_until(&view, cx, "/tmp/b", |view| {
                view.reported_directory() == Some(b)
            });
            assert_eq!(
                *seen.borrow(),
                vec![Some(PathBuf::from("/tmp/a")), Some(PathBuf::from("/tmp/b"))]
            );
        }
    }
}
