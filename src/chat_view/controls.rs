//! 入力欄のコントロールの行: プラグインが渡すドロップダウン（permission mode や model など）、
//! 案内、送信/停止ボタン。

use gpui::{
    AnyElement, Context, KeyDownEvent, Keystroke, MouseButton, Pixels, Window, deferred, div,
    point, prelude::*, px, rgb, svg,
};

use super::{ChatView, SMALL};
use crate::chat::{ChatEvent, Dropdown};
// メニューに一度に出す行の数は補完のポップアップと同じ。超えたらスクロールする
use crate::completion::VISIBLE_ROWS;
use crate::icons::Icon;
use crate::tabs::prefix::same_key;
use crate::ui::{tagged, with_alpha};

/// メニューの上下の余白。
const MENU_PADDING: f32 = 4.0;
/// メニューの枠の太さ（`border_1`）。
const MENU_BORDER: f32 = 1.0;
/// ボタンの高さ（文字の大きさに対する割合）。行の高さもこれで決まる。
const CONTROL_HEIGHT: f32 = 1.9;
/// キーで選んでいる行に敷くアクセントの色の濃さ。
const HIGHLIGHT_ALPHA: f32 = 0.25;

/// 開いているメニュー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OpenMenu {
    /// ドロップダウンの id。
    pub id: String,
    /// ↑↓ で選んでいる option の value（Enter で選ぶ）。描き直す前に option が入れ替わっても、
    /// 見えていたものと違う option を選ばないよう、位置ではなく値で持つ。
    pub highlighted: String,
}

/// メニューの行 `index` が見えるスクロール量（上へ隠れている高さ。0 以上）。今の `scrolled` から
/// 必要なだけ動かす。行の上下には余白（`MENU_PADDING`）があり、見える高さは枠の内側。
fn offset_for_row(scrolled: Pixels, index: usize, row_height: Pixels) -> Pixels {
    let padding = px(MENU_PADDING);
    let visible = row_height * VISIBLE_ROWS as f32 + padding * 2.0 - px(MENU_BORDER * 2.0);
    let top = padding + row_height * index as f32;
    let bottom = top + row_height;
    if top - padding < scrolled {
        top - padding
    } else if bottom + padding > scrolled + visible {
        bottom + padding - visible
    } else {
        scrolled
    }
}

impl ChatView {
    /// ドロップダウンを置き換える。開いているメニューは、その id が残っていれば開いたまま
    /// （選んでいる value が無くなっていれば、選ばれている option に戻す）。
    /// 切り離した後は何もしない（選んでも届かないので持たない）。
    pub(super) fn set_dropdowns(&mut self, dropdowns: Vec<Dropdown>, cx: &mut Context<Self>) {
        if self.detached {
            return;
        }
        self.dropdowns = dropdowns;
        if let Some(menu) = self.menu.take() {
            let dropdown = self.dropdown(&menu.id);
            self.menu = dropdown.map(|dropdown| {
                let kept = dropdown
                    .options
                    .iter()
                    .any(|option| option.value == menu.highlighted);
                OpenMenu {
                    highlighted: if kept {
                        menu.highlighted
                    } else {
                        dropdown.selected_value().to_string()
                    },
                    id: menu.id,
                }
            });
            self.scroll_to_highlighted(false);
        }
        cx.notify();
    }

    /// ドロップダウン `id` のメニューを開く（開いていれば閉じる）。描き直す前に置き換わってもう無い
    /// ドロップダウンなら何もしない（描かれないメニューが開いたままにならないように）。
    pub(super) fn toggle_dropdown(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(dropdown) = self.dropdown(id) else {
            return;
        };
        let highlighted = dropdown.selected_value().to_string();
        self.menu = match &self.menu {
            Some(open) if open.id == id => None,
            _ => Some(OpenMenu {
                id: id.to_string(),
                highlighted,
            }),
        };
        // 前に開いたメニューのスクロールを持ち越さない
        self.scroll_to_highlighted(true);
        cx.notify();
    }

    pub(super) fn close_dropdown(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    fn dropdown(&self, id: &str) -> Option<&Dropdown> {
        self.dropdowns.iter().find(|dropdown| dropdown.id == id)
    }

    /// ドロップダウンを消す（切り離したとき）。
    pub(super) fn clear_dropdowns(&mut self) {
        self.dropdowns.clear();
        self.menu = None;
    }

    /// ドロップダウン `id` の、value が `value` の option を選ぶ。メニューは閉じる。今のドロップダウンから
    /// 引き直すので、描き直す前に置き換わってもう無いものや、今選ばれているものなら何も知らせない。
    pub(super) fn select(&mut self, id: &str, value: &str, cx: &mut Context<Self>) {
        self.close_dropdown(cx);
        let Some(dropdown) = self.dropdowns.iter_mut().find(|dropdown| dropdown.id == id) else {
            return;
        };
        let Some(index) = dropdown
            .options
            .iter()
            .position(|option| option.value == value)
        else {
            return;
        };
        if index == dropdown.selected {
            return;
        }
        // プラグインの返事を待たずに表示を変える（違ったらプラグインが set_dropdowns で戻す）
        dropdown.selected = index;
        cx.emit(ChatEvent::Select {
            dropdown: id.to_string(),
            value: value.to_string(),
        });
        cx.notify();
    }

    /// ドロップダウン `id` の次の option（末尾の次は先頭）を選ぶ。option が 1 つなら何もしない。
    fn cycle(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(dropdown) = self.dropdown(id) else {
            return;
        };
        if dropdown.options.len() < 2 {
            return;
        }
        let next = (dropdown.selected + 1) % dropdown.options.len();
        let value = dropdown.options[next].value.clone();
        self.select(id, &value, cx);
    }

    /// 開いているメニューで選んでいる行を `step` だけ動かす（補完のポップアップと同じく端で回り込む）。
    fn move_highlight(&mut self, step: isize, cx: &mut Context<Self>) {
        let (Some(menu), Some(index)) = (&self.menu, self.highlighted_index()) else {
            return;
        };
        let Some(dropdown) = self.dropdown(&menu.id) else {
            return;
        };
        let next = (index as isize + step).rem_euclid(dropdown.options.len() as isize) as usize;
        let value = dropdown.options[next].value.clone();
        if let Some(menu) = &mut self.menu {
            menu.highlighted = value;
        }
        self.scroll_to_highlighted(false);
        cx.notify();
    }

    /// 開いているメニューで選んでいる行の位置。
    fn highlighted_index(&self) -> Option<usize> {
        let menu = self.menu.as_ref()?;
        self.dropdown(&menu.id)?
            .options
            .iter()
            .position(|option| option.value == menu.highlighted)
    }

    /// 選んでいる行が見えるようにメニューをスクロールする。`reset` なら一番上から数え直す。
    /// 行の高さは決まっているので、描く前（開いた直後）でも位置を計算できる。
    fn scroll_to_highlighted(&mut self, reset: bool) {
        let Some(index) = self.highlighted_index() else {
            return;
        };
        // gpui のスクロールの offset は、下へスクロールすると負になる
        let scrolled = if reset {
            px(0.0)
        } else {
            -self.menu_scroll.offset().y
        };
        let scrolled = offset_for_row(scrolled, index, self.control_height());
        self.menu_scroll.set_offset(point(px(0.0), -scrolled));
    }

    /// `key` が返すキーが `keystroke` のドロップダウンの id。
    fn dropdown_for_key(
        &self,
        keystroke: &Keystroke,
        key: impl Fn(&Dropdown) -> Option<&str>,
    ) -> Option<String> {
        self.dropdowns
            .iter()
            .find(|dropdown| {
                // key_char は比べない（macOS の option+m には "µ" が付いて届く）ので same_key で比べる
                key(dropdown)
                    .and_then(|text| Keystroke::parse(text).ok())
                    .is_some_and(|expected| same_key(keystroke, &expected))
            })
            .map(|dropdown| dropdown.id.clone())
    }

    /// 入力欄より先に受け取るキー（capture）。
    ///
    /// - 変換中: メニューを閉じるだけで、キーは IME（入力欄）へ（Esc も止めない）
    /// - `questions` のリクエストの答えを待つ間（メニューが閉じているとき）: ←→・Tab・Shift-Tab で
    ///   question を切り替える。ドロップダウンのキーより先に取る
    /// - ドロップダウンの `key`: そのメニューを開閉する。`cycle_key`: 次の option を選ぶ
    /// - メニューが開いているとき: ↑↓ で行を選び、Enter で決め、Esc・Tab で閉じる。ほかのキーはメニューを
    ///   閉じて伝播させる（文字は入力欄へ、数字はリクエストの option へ）
    ///
    /// prefix などワークスペースが先に止めるキーはここに届かないが、タブやペインを移ると入力欄の
    /// フォーカスが外れて閉じる。
    pub(super) fn on_capture_key(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer.read(cx).is_composing() {
            self.close_dropdown(cx);
            return;
        }
        let keystroke = &event.keystroke;
        if self.menu.is_none() && self.question_key(keystroke, cx) {
            cx.stop_propagation();
            return;
        }
        if let Some(id) = self.dropdown_for_key(keystroke, |dropdown| dropdown.key.as_deref()) {
            cx.stop_propagation();
            self.toggle_dropdown(&id, cx);
            return;
        }
        if let Some(id) = self.dropdown_for_key(keystroke, |dropdown| dropdown.cycle_key.as_deref())
        {
            cx.stop_propagation();
            self.close_dropdown(cx);
            self.cycle(&id, cx);
            return;
        }
        let Some(menu) = &self.menu else {
            return;
        };
        let plain = !keystroke.modifiers.modified();
        match keystroke.key.as_str() {
            // Tab も閉じるだけ（メニューの間は補完のポップアップを隠しているので、見えていない候補を入れない）
            "escape" => self.close_dropdown(cx),
            "tab" if plain => self.close_dropdown(cx),
            "up" if plain => self.move_highlight(-1, cx),
            "down" if plain => self.move_highlight(1, cx),
            "enter" if plain => {
                let (id, value) = (menu.id.clone(), menu.highlighted.clone());
                self.select(&id, &value, cx);
            }
            _ => {
                self.close_dropdown(cx);
                return;
            }
        }
        cx.stop_propagation();
    }

    /// 送信/停止ボタンを押した。`drawn_as_stop` は描いたときに停止ボタンだったか。クリックは離したときに届くので、
    /// その間に作業中かどうかが変わったら何もしない（停止のつもりで送ったり、送るつもりで中断したり
    /// しない）。
    pub(super) fn send_or_stop(&mut self, drawn_as_stop: bool, cx: &mut Context<Self>) {
        match (drawn_as_stop, self.transcript.working().is_some()) {
            (true, true) => cx.emit(ChatEvent::Interrupt),
            (false, false) => self.submit(cx),
            _ => {}
        }
    }

    fn control_height(&self) -> Pixels {
        px(self.font_size * SMALL * CONTROL_HEIGHT)
    }

    /// コントロールの行。左からドロップダウン、案内（`hint`）、送信/停止ボタン。
    /// 高さはボタンで決まり、ドロップダウンの有無や送信と停止の切り替えで変わらない。
    pub(super) fn render_controls(
        &self,
        hint: &'static str,
        hint_name: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ui = &self.colors;
        let dropdowns = self
            .dropdowns
            .iter()
            .enumerate()
            .map(|(index, dropdown)| self.render_dropdown(index + 1, dropdown, cx));
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .h(self.control_height())
            .text_size(px(self.font_size * SMALL))
            .text_color(rgb(ui.inactive_foreground))
            .children(dropdowns)
            // 狭いときは案内が先に縮み、ボタンは常に見える
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .justify_end()
                    .child(tagged(
                        div().min_w(px(0.0)).truncate().child(hint),
                        format!("chat-composer-hint:{hint_name}"),
                    )),
            )
            .child(self.render_send_button(cx))
            .into_any_element()
    }

    /// ドロップダウンのボタンと、開いていればその上に重ねるメニュー。`number` は 1 始まり。
    fn render_dropdown(
        &self,
        number: usize,
        dropdown: &Dropdown,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ui = &self.colors;
        let open = self.menu.as_ref().filter(|menu| menu.id == dropdown.id);
        let label = &dropdown.options[dropdown.selected].label;
        let icon_size = px(self.font_size * SMALL);
        let id = dropdown.id.clone();
        let button = tagged(
            div()
                .id(("chat-dropdown", number))
                .flex()
                .items_center()
                .gap(px(6.0))
                .min_w(px(0.0))
                .h(self.control_height())
                .px(px(10.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(ui.strong_border))
                .when(open.is_some(), |button| {
                    button.bg(rgb(ui.raised_background))
                })
                .text_color(rgb(ui.foreground))
                .cursor_pointer()
                .child(div().min_w(px(0.0)).truncate().child(label.clone()))
                .child(
                    svg()
                        .path(Icon::ChevronDown.path())
                        .flex_none()
                        .size(icon_size)
                        .text_color(rgb(ui.inactive_foreground)),
                )
                // 伝播は止めない（外側のペインのクリックで、ペインと入力欄にフォーカスが入る）
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.toggle_dropdown(&id, cx)),
                ),
            format!("chat-dropdown-{number}:{label}"),
        );
        div()
            // メニューをボタンの上端・左端にそろえる
            .relative()
            .flex()
            .min_w(px(0.0))
            .child(button)
            .when_some(open, |wrapper, open| {
                wrapper
                    // 短いペインでも切れないよう、ペインのクリップの外で最後に描く
                    .child(deferred(self.render_menu(number, dropdown, open, cx)))
                    // 外を押すと閉じる。メニューは absolute でこの要素の外にはみ出すので、option を
                    // 押したときも先にここで閉じ、そのあと option の mouse down が選ぶ。ボタンは中なので
                    // ここでは閉じず、ボタンが開閉する
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_dropdown(cx)))
            })
            .into_any_element()
    }

    /// ドロップダウンの選択肢のメニュー。transcript の上に重なるので、クリックとホイールを下へ通さない。
    fn render_menu(
        &self,
        number: usize,
        dropdown: &Dropdown,
        open: &OpenMenu,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ui = &self.colors;
        let row_height = self.control_height();
        let rows = dropdown.options.iter().enumerate().map(|(index, option)| {
            let selected = index == dropdown.selected;
            let highlighted = option.value == open.highlighted;
            let option_number = index + 1;
            let id = dropdown.id.clone();
            let value = option.value.clone();
            let row = div()
                .id(("chat-dropdown-option", index))
                .flex()
                .flex_none()
                .items_center()
                .h(row_height)
                .px(px(12.0))
                .whitespace_nowrap()
                .text_color(rgb(ui.foreground))
                .cursor_pointer()
                .when(selected, |row| row.bg(rgb(ui.raised_background)))
                .when(highlighted, |row| {
                    row.bg(with_alpha(ui.accent, HIGHLIGHT_ALPHA))
                })
                // 値で選ぶ（描き直す前に選択肢が入れ替わっても、もう無い値は送らない）
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.select(&id, &value, cx);
                    }),
                )
                .child(option.label.clone());
            // debug_selector は 1 つしか持てないので、選択とハイライトの印は空の子に付ける
            tagged(
                row,
                format!("chat-dropdown-option-{option_number}:{}", option.label),
            )
            .when(selected, |row| {
                row.child(tagged(
                    div(),
                    format!("chat-dropdown-selected:{option_number}"),
                ))
            })
            .when(highlighted, |row| {
                row.child(tagged(
                    div(),
                    format!("chat-dropdown-highlighted:{option_number}"),
                ))
            })
        });
        tagged(
            div()
                .id(("chat-dropdown-menu", number))
                .occlude()
                .absolute()
                .left_0()
                .bottom_full()
                .mb(px(4.0))
                .min_w_full()
                .max_h(row_height * VISIBLE_ROWS as f32 + px(MENU_PADDING * 2.0))
                .overflow_y_scroll()
                .track_scroll(&self.menu_scroll)
                .flex()
                .flex_col()
                .py(px(MENU_PADDING))
                .rounded(px(8.0))
                .border(px(MENU_BORDER))
                .border_color(rgb(ui.strong_border))
                .bg(rgb(ui.overlay_background))
                .children(rows),
            format!("chat-dropdown-menu:{}", dropdown.id),
        )
        .into_any_element()
    }

    /// 送信/停止ボタン。作業中は停止（押すと中断）、それ以外は送信（押すと Enter と同じ）。
    /// 送れないときの送信ボタンは無効の見た目で、押しても何もしない。
    fn render_send_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let ui = &self.colors;
        let working = self.transcript.working().is_some();
        let enabled = working || self.can_submit(cx);
        let (icon, name) = match (working, enabled) {
            (true, _) => (Icon::Stop, "chat-composer-stop"),
            (false, true) => (Icon::ArrowUp, "chat-composer-send:enabled"),
            (false, false) => (Icon::ArrowUp, "chat-composer-send:disabled"),
        };
        let size = self.control_height();
        let (background, foreground) = if enabled {
            (ui.foreground, ui.bar_background)
        } else {
            (ui.raised_background, ui.inactive_foreground)
        };
        tagged(
            div()
                .id("chat-composer-send")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(size)
                .rounded(px(8.0))
                .bg(rgb(background))
                .child(
                    svg()
                        .path(icon.path())
                        .size(size * 0.5)
                        .text_color(rgb(foreground)),
                )
                // 伝播は止めない（外側のペインのクリックで、ペインと入力欄にフォーカスが入る）
                .when(enabled, |button| {
                    button
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| this.send_or_stop(working, cx)))
                }),
            name.to_string(),
        )
        .into_any_element()
    }
}
