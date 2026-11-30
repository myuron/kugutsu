//! エージェントのチャットビュー。プラグインが `kugutsu.view.open({ kind = "chat" })` で
//! タブとして開く。
//!
//! 今は入れ物だけで、フォーカスとキーを受け取る。メッセージなどの中身は #77 で足す。

use gpui::{Context, FocusHandle, Focusable, KeyDownEvent, Render, Window, div, prelude::*, rgb};

use crate::config::Config;
use crate::theme::UiColors;

pub struct ChatView {
    focus_handle: FocusHandle,
    /// テーマの UI の配色（文字色に使う。背景はペイン領域がターミナルと同じ色で塗る）。
    colors: UiColors,
    /// 受け取ったキー（テスト用）。#77 で入力欄ができたら、そちらで確かめる形に置き換える。
    #[cfg(test)]
    received_keys: Vec<String>,
}

impl ChatView {
    pub fn new(config: &Config, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            colors: config.theme.ui.clone(),
            #[cfg(test)]
            received_keys: Vec::new(),
        }
    }

    /// 読み込み直した設定の配色に切り替える。
    pub fn apply_config(&mut self, config: &Config, cx: &mut Context<Self>) {
        self.colors = config.theme.ui.clone();
        cx.notify();
    }

    #[cfg(test)]
    pub fn colors(&self) -> &UiColors {
        &self.colors
    }

    #[cfg(test)]
    pub fn received_keys(&self) -> &[String] {
        &self.received_keys
    }

    /// prefix とその割り当て以外のキー（ワークスペースが先に処理する）を受け取る。
    /// ターミナルなどほかのビューへは渡さない。
    #[cfg_attr(not(test), allow(unused_variables))]
    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        #[cfg(test)]
        self.received_keys.push(event.keystroke.unparse());
        cx.stop_propagation();
    }
}

impl Focusable for ChatView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ChatView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 背景はペイン領域が塗る。中身は #77 で足す
        div()
            .id("chat-view")
            .debug_selector(|| "chat-view".into())
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .text_color(rgb(self.colors.foreground))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Entity, TestAppContext, VisualTestContext};

    fn open(cx: &mut TestAppContext, config: Config) -> (Entity<ChatView>, &mut VisualTestContext) {
        let (view, cx) = cx.add_window_view(|_, cx| ChatView::new(&config, cx));
        cx.update(|window, cx| window.focus(&view.focus_handle(cx)));
        (view, cx)
    }

    #[gpui::test]
    fn keys_go_to_the_chat_view(cx: &mut TestAppContext) {
        let (view, cx) = open(cx, Config::default());
        cx.simulate_keystrokes("a shift-b enter");
        view.read_with(cx, |view, _| {
            assert_eq!(view.received_keys(), ["a", "shift-b", "enter"])
        });
    }

    #[gpui::test]
    fn apply_config_changes_the_colors(cx: &mut TestAppContext) {
        let (view, cx) = open(cx, Config::default());
        view.read_with(cx, |view, _| {
            assert_eq!(view.colors(), &Config::default().theme.ui)
        });
        let light = Config {
            theme: crate::theme::builtin("kugutsu-light").unwrap().clone(),
            ..Config::default()
        };
        view.update(cx, |view, cx| view.apply_config(&light, cx));
        view.read_with(cx, |view, _| assert_eq!(view.colors(), &light.theme.ui));
    }
}
