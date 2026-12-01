//! 入力欄のコントロールの行: プラグインが渡すドロップダウン（permission mode や model など）、
//! 案内、送信/停止ボタン。

use gpui::{
    AnyElement, Context, KeyDownEvent, MouseButton, Pixels, Window, div, prelude::*, px, rgb, svg,
};

use super::{ChatView, SMALL};
use crate::chat::{ChatEvent, Dropdown};
// メニューに一度に出す行の数は補完のポップアップと同じ。超えたらスクロールする
use crate::completion::VISIBLE_ROWS;
use crate::icons::Icon;
use crate::ui::tagged;

/// メニューの上下の余白。
const MENU_PADDING: f32 = 4.0;
/// ボタンの高さ（文字の大きさに対する割合）。行の高さもこれで決まる。
const CONTROL_HEIGHT: f32 = 1.9;

impl ChatView {
    /// ドロップダウンを置き換える。開いているメニューは、その id が残っていれば開いたまま。
    /// 切り離した後は何もしない（選んでも届かないので持たない）。
    pub(super) fn set_dropdowns(&mut self, dropdowns: Vec<Dropdown>, cx: &mut Context<Self>) {
        if self.detached {
            return;
        }
        self.dropdowns = dropdowns;
        if let Some(open) = &self.open_dropdown
            && !self.has_dropdown(open)
        {
            self.open_dropdown = None;
        }
        cx.notify();
    }

    /// ドロップダウン `id` のメニューを開く（開いていれば閉じる）。描き直す前に置き換わってもう無い
    /// ドロップダウンなら何もしない（描かれないメニューが開いたままにならないように）。
    pub(super) fn toggle_dropdown(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.has_dropdown(id) {
            return;
        }
        self.open_dropdown = match &self.open_dropdown {
            Some(open) if open == id => None,
            _ => Some(id.to_string()),
        };
        cx.notify();
    }

    pub(super) fn close_dropdown(&mut self, cx: &mut Context<Self>) {
        if self.open_dropdown.take().is_some() {
            cx.notify();
        }
    }

    fn has_dropdown(&self, id: &str) -> bool {
        self.dropdowns.iter().any(|dropdown| dropdown.id == id)
    }

    /// ドロップダウンを消す（切り離したとき）。
    pub(super) fn clear_dropdowns(&mut self) {
        self.dropdowns.clear();
        self.open_dropdown = None;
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

    /// メニューが開いているときのキー（capture）。どのキーでもメニューを閉じ、伝播はそのまま
    /// （文字は入力欄へ、数字はリクエストの option へ）。Esc は閉じるだけにして止める。ただし変換中の
    /// Esc は IME のものなので止めない。prefix などワークスペースが先に止めるキーはここに届かないが、
    /// タブやペインを移ると入力欄のフォーカスが外れて閉じる。
    pub(super) fn close_dropdown_on_key(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_dropdown.is_none() {
            return;
        }
        self.close_dropdown(cx);
        if event.keystroke.key == "escape" && !self.composer.read(cx).is_composing() {
            cx.stop_propagation();
        }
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
        let open = self.open_dropdown.as_deref() == Some(dropdown.id.as_str());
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
                .when(open, |button| button.bg(rgb(ui.raised_background)))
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
            .when(open, |wrapper| {
                wrapper
                    .child(self.render_menu(number, dropdown, cx))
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
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ui = &self.colors;
        let row_height = self.control_height();
        let rows = dropdown.options.iter().enumerate().map(|(index, option)| {
            let selected = index == dropdown.selected;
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
                // 値で選ぶ（描き直す前に選択肢が入れ替わっても、もう無い値は送らない）
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.select(&id, &value, cx);
                    }),
                )
                .child(option.label.clone());
            // debug_selector は 1 つしか持てないので、選択の印は空の子に付ける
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
                .flex()
                .flex_col()
                .py(px(MENU_PADDING))
                .rounded(px(8.0))
                .border_1()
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
