//! エージェントのチャットビュー。プラグインが `kugutsu.view.open({ kind = "chat" })` で
//! タブとして開き、ハンドル（`view:append` など）で中身を流し込む。
//!
//! 中身は [`Transcript`] が持ち、描画はそれを読むだけで Lua は呼ばない。ユーザーの操作は
//! [`ChatEvent`] として emit し、ワークスペースが Lua のコールバックに渡す。

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    KeyDownEvent, ListAlignment, ListState, Render, SharedString, Window, div, list, prelude::*,
    px, relative, rgb, svg,
};

use crate::chat::transcript::{ListSplice, Transcript};
use crate::chat::{Ask, AskId, ChatChange, ChatEvent, Header, ItemId};
use crate::config::Config;
use crate::font::resolve_family;
use crate::icons::Icon;
use crate::theme::UiColors;
use crate::ui::{tagged, with_alpha};
use working::WorkingIndicator;

mod items;
mod working;

/// 等幅のフォントが見つからないときの名前（ターミナルと同じ）。
const FALLBACK_MONO: &str = "monospace";
/// transcript などの左右の余白。
const TRANSCRIPT_PADDING: f32 = 20.0;
const CARD_RADIUS: f32 = 8.0;
/// 補足の文字を本文より小さくする割合。
const SMALL: f32 = 0.85;
/// 許可のリクエストのカードに敷く色の濃さ。
const ASK_TINT: f32 = 0.08;

pub struct ChatView {
    focus_handle: FocusHandle,
    /// テーマの UI の配色（背景はペイン領域がターミナルと同じ色で塗る）。
    colors: UiColors,
    /// code に使う等幅のフォントと、本文の文字の大きさ（ターミナルと同じ）。
    mono: SharedString,
    font_size: f32,
    transcript: Transcript,
    list: ListState,
    /// 作業中の表示。スピナーが毎フレーム描き直すので、ChatView 全体を描き直さないよう分ける。
    working: Option<Entity<WorkingIndicator>>,
    /// 入力欄の文字。
    composer: String,
    /// 許可のリクエストで、メッセージを書いている option（1 始まり）。
    message_option: Option<usize>,
    /// メッセージを書き始める前の入力欄の文字（書き終えたら戻す）。
    draft: String,
    /// reload で Lua から切り離された。
    detached: bool,
    /// 受け取ったキー（テスト用）。prefix を 2 回押したときに prefix がビューへ届くことなど、
    /// 入力欄の文字では見えないキーを確かめる。
    #[cfg(test)]
    received_keys: Vec<String>,
}

impl EventEmitter<ChatEvent> for ChatView {}

impl ChatView {
    pub fn new(config: &Config, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            colors: config.theme.ui.clone(),
            mono: mono_family(config, window),
            font_size: config.font_size,
            transcript: Transcript::default(),
            list: ListState::new(0, ListAlignment::Bottom, px(0.0)),
            working: None,
            composer: String::new(),
            message_option: None,
            draft: String::new(),
            detached: false,
            #[cfg(test)]
            received_keys: Vec::new(),
        }
    }

    /// 読み込み直した設定の配色と文字に切り替える。
    pub fn apply_config(&mut self, config: &Config, window: &mut Window, cx: &mut Context<Self>) {
        self.colors = config.theme.ui.clone();
        let mono = mono_family(config, window);
        if mono != self.mono || config.font_size != self.font_size {
            self.mono = mono;
            self.font_size = config.font_size;
            // 項目の高さが変わるので測り直す（一番下へ戻る）
            self.list.reset(self.transcript.entries().len());
        }
        if let Some(working) = &self.working {
            let colors = self.colors.clone();
            working.update(cx, |working, cx| working.set_colors(colors, cx));
        }
        cx.notify();
    }

    /// Lua から頼まれた変更を当てる。
    pub fn apply_change(&mut self, change: ChatChange, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let shown_ask = self.transcript.front_ask().map(|(id, _)| id);
        if let Some(splice) = self.transcript.apply(change, now) {
            self.apply_splice(splice);
        }
        // 表示中のリクエストが取り消されたら、書きかけのメッセージを捨てる
        if self.transcript.front_ask().map(|(id, _)| id) != shown_ask {
            self.leave_message();
        }
        self.sync_working(cx);
        cx.notify();
    }

    /// Lua から切り離された（reload）。答えても届かないリクエストと作業中の表示を消し、
    /// 入力欄を使えなくする。
    pub fn detach(&mut self, cx: &mut Context<Self>) {
        self.transcript.detach();
        self.detached = true;
        self.message_option = None;
        self.composer.clear();
        self.draft.clear();
        self.working = None;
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

    #[cfg(test)]
    pub fn composer(&self) -> &str {
        &self.composer
    }

    /// transcript の list の `splice` の範囲を作り直す。
    fn apply_splice(&mut self, splice: ListSplice) {
        // splice は先頭の項目を作り直すと項目の中の位置を 0 に戻すので、読み返し中なら元に戻す。
        // 一番下で追従しているときの `item_ix` は項目の数と等しく、作り直す範囲には入らないので、
        // 戻すのは上へスクロールしているときだけになる。
        let top = self.list.logical_scroll_top();
        let rebuilt = splice.count == splice.range.len() && splice.range.contains(&top.item_ix);
        self.list.splice(splice.range, splice.count);
        if rebuilt {
            self.list.scroll_to(top);
        }
    }

    /// 作業中の表示の entity を、transcript の作業中の表示に合わせる。
    fn sync_working(&mut self, cx: &mut Context<Self>) {
        let Some((working, clock)) = self.transcript.working() else {
            self.working = None;
            return;
        };
        let working = working.clone();
        match &self.working {
            Some(entity) => entity.update(cx, |indicator, cx| indicator.set(working, clock, cx)),
            None => {
                let colors = self.colors.clone();
                self.working = Some(cx.new(|cx| WorkingIndicator::new(working, clock, colors, cx)));
            }
        }
    }

    /// 項目 `item` の tool の output を開閉する。描いた後に clear や append があっても、
    /// 位置ではなく番号で引くので別の項目は開かない。
    fn toggle(&mut self, item: ItemId, cx: &mut Context<Self>) {
        let index = self
            .transcript
            .entries()
            .iter()
            .position(|entry| entry.id == item);
        if let Some(splice) = index.and_then(|index| self.transcript.toggle(index)) {
            self.apply_splice(splice);
            cx.notify();
        }
    }

    /// 表示中のリクエストの `option`（1 始まり）を選ぶ。
    fn pick(&mut self, option: usize, cx: &mut Context<Self>) {
        let Some((_, ask)) = self.transcript.front_ask() else {
            return;
        };
        let Some(picked) = option
            .checked_sub(1)
            .and_then(|index| ask.options.get(index))
        else {
            return;
        };
        if picked.message {
            // 既にメッセージを書いているなら option を切り替えるだけ（下書きを書きかけで上書きしない）
            if self.message_option.replace(option).is_none() {
                self.draft = std::mem::take(&mut self.composer);
            }
            cx.notify();
        } else {
            self.answer(option, None, cx);
        }
    }

    fn answer(&mut self, option: usize, message: Option<String>, cx: &mut Context<Self>) {
        if let Some(ask) = self.transcript.answer() {
            cx.emit(ChatEvent::Answer {
                ask,
                option,
                message,
            });
        }
        self.leave_message();
        cx.notify();
    }

    /// メッセージを書くのをやめ、書きかけを捨てて下書きに戻す。
    fn leave_message(&mut self) {
        if self.message_option.take().is_some() {
            self.composer = std::mem::take(&mut self.draft);
        }
    }

    /// 入力欄で Enter。
    fn submit(&mut self, cx: &mut Context<Self>) {
        if let Some(option) = self.message_option {
            let message = std::mem::take(&mut self.composer);
            let message = (!message.trim().is_empty()).then_some(message);
            self.answer(option, message, cx);
        } else if !self.composer.trim().is_empty() {
            cx.emit(ChatEvent::Submit(std::mem::take(&mut self.composer)));
            cx.notify();
        }
    }

    /// 入力欄に書けるか（リクエストに答える前と、切り離された後は書けない）。
    fn composer_enabled(&self) -> bool {
        !self.detached && (self.message_option.is_some() || self.transcript.front_ask().is_none())
    }

    /// prefix とその割り当て以外のキー（ワークスペースが先に処理する）を受け取る。
    /// ターミナルなどほかのビューへは渡さない。
    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        #[cfg(test)]
        self.received_keys.push(event.keystroke.unparse());
        cx.stop_propagation();
        if self.detached {
            return;
        }
        let keystroke = &event.keystroke;
        let modifiers = &keystroke.modifiers;
        if keystroke.key == "escape" {
            if self.message_option.is_some() {
                self.leave_message();
                cx.notify();
            } else {
                cx.emit(ChatEvent::Interrupt);
            }
            return;
        }
        if !self.composer_enabled() {
            // リクエストの option を数字キーで選ぶ
            if !modifiers.modified()
                && let Ok(option) = keystroke.key.parse::<usize>()
                && option >= 1
            {
                self.pick(option, cx);
            }
            return;
        }
        // enter の key_char は "\n" なので、文字より先に見る
        match keystroke.key.as_str() {
            "enter" if modifiers.shift => self.composer.push('\n'),
            "enter" => {
                self.submit(cx);
                return;
            }
            "backspace" => {
                self.composer.pop();
            }
            _ => match &keystroke.key_char {
                Some(text) if !modifiers.control && !modifiers.platform => {
                    self.composer.push_str(text)
                }
                _ => return,
            },
        }
        cx.notify();
    }

    fn render_header(&self, header: &Header, cx: &mut Context<Self>) -> AnyElement {
        let ui = &self.colors;
        let location = match (&header.directory, &header.branch) {
            (Some(directory), Some(branch)) => Some(format!("{directory} · {branch}")),
            (Some(text), None) | (None, Some(text)) => Some(text.clone()),
            (None, None) => None,
        };
        let meter = header.context.map(|context| {
            let percent = (context * 100.0).round();
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.0))
                .text_size(px(self.font_size * SMALL))
                .text_color(rgb(ui.inactive_foreground))
                .child(tagged(
                    div().child(format!("context {percent}%")),
                    format!("chat-header-context:{percent}%"),
                ))
                .child(
                    div()
                        .debug_selector(|| "chat-header-meter".into())
                        .w(px(64.0))
                        .h(px(4.0))
                        .rounded(px(2.0))
                        .bg(rgb(ui.chart_track))
                        .child(
                            div()
                                .debug_selector(|| "chat-header-meter-fill".into())
                                .h_full()
                                .w(relative(context as f32))
                                .rounded(px(2.0))
                                .bg(rgb(ui.chart_highlight)),
                        ),
                )
        });
        div()
            .debug_selector(|| "chat-header".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.0))
            .h(px(40.0))
            .px(px(TRANSCRIPT_PADDING))
            .border_b_1()
            .border_color(rgb(ui.bar_border))
            .child(tagged(
                div()
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(header.title.clone()),
                format!("chat-header-title:{}", header.title),
            ))
            .children(location.map(|location| {
                tagged(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .font_family(self.mono.clone())
                        .text_size(px(self.font_size * SMALL))
                        .text_color(rgb(ui.inactive_foreground))
                        .child(location.clone()),
                    format!("chat-header-location:{location}"),
                )
            }))
            .child(div().flex_1())
            .children(meter)
            .children(self.render_links(None, &header.links, "chat-header", cx))
            .into_any_element()
    }

    /// リンクのボタン。`item` は項目の番号で、見出しなら `None`。
    fn render_links(
        &self,
        item: Option<ItemId>,
        links: &[String],
        prefix: &str,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        links
            .iter()
            .enumerate()
            .map(|(index, label)| {
                let label = label.clone();
                let name = format!("{prefix}-link-{}", index + 1);
                tagged(
                    div()
                        .id(SharedString::from(name.clone()))
                        .flex_none()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(rgb(self.colors.strong_border))
                        .bg(rgb(self.colors.raised_background))
                        .text_size(px(self.font_size * SMALL))
                        .cursor_pointer()
                        .child(label.clone())
                        .on_click(cx.listener(move |_, _, _, cx| {
                            // tool の行の中にあるので、行の開閉まで伝えない
                            cx.stop_propagation();
                            cx.emit(ChatEvent::Link {
                                item,
                                label: label.clone(),
                            })
                        })),
                    format!("{name}:{}", links[index]),
                )
                .into_any_element()
            })
            .collect()
    }
    fn render_ask(&self, ask_id: AskId, ask: &Ask, cx: &mut Context<Self>) -> AnyElement {
        let ui = &self.colors;
        let tint = self.colors.agent_blocked;
        let prefix = format!("chat-ask-{ask_id}");
        let small = px(self.font_size * SMALL);
        let options = ask.options.iter().enumerate().map(|(index, option)| {
            let number = index + 1;
            let selected = self.message_option == Some(number);
            let name = format!("{prefix}-option-{number}");
            tagged(
                div()
                    .id(SharedString::from(name.clone()))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .h(px(30.0))
                    .px(px(12.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(if selected { tint } else { ui.strong_border }))
                    .bg(rgb(ui.raised_background))
                    .text_size(small)
                    .cursor_pointer()
                    .child(option.label.clone())
                    .child(
                        div()
                            .font_family(self.mono.clone())
                            .text_color(rgb(ui.inactive_foreground))
                            .child(number.to_string()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.pick(number, cx))),
                name,
            )
        });
        tagged(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .mx(px(TRANSCRIPT_PADDING))
                .mb(px(10.0))
                .p(px(14.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(rgb(tint))
                .bg(with_alpha(tint, ASK_TINT))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            svg()
                                .path(Icon::Alert.path())
                                .flex_none()
                                .size(px(16.0))
                                .text_color(rgb(tint)),
                        )
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(ask.title.clone()),
                        )
                        .child(div().flex_1())
                        .children(ask.tool.clone().map(|tool| {
                            div()
                                .text_size(small)
                                .text_color(rgb(ui.inactive_foreground))
                                .child(tool)
                        })),
                )
                .children(
                    ask.input
                        .as_ref()
                        .map(|input| self.prose().code_block(input, self.font_size * SMALL)),
                )
                .children(ask.description.clone().map(|description| {
                    div()
                        .text_size(small)
                        .text_color(rgb(ui.inactive_foreground))
                        .child(description)
                }))
                .child(div().flex().flex_wrap().gap(px(8.0)).children(options))
                .children(
                    self.message_option
                        .map(|option| tagged(div(), format!("{prefix}-message:{option}"))),
                )
                // テストで色を確かめるための目印
                .child(tagged(div(), format!("{prefix}-tint:#{tint:06x}"))),
            prefix.clone(),
        )
        .into_any_element()
    }

    fn render_composer(&self) -> impl IntoElement {
        let ui = &self.colors;
        let small = px(self.font_size * SMALL);
        let (state, placeholder) = if self.detached {
            ("chat-composer-detached", "Detached after reload")
        } else if !self.composer_enabled() {
            ("chat-composer-disabled", "Answer the request above to type")
        } else if self.message_option.is_some() {
            ("chat-composer-message", "Write a message for this answer")
        } else {
            ("chat-composer-enabled", "Message")
        };
        // 答えを待つ間は、残っている下書きの代わりに案内を出す
        let text = if self.composer.is_empty() || !self.composer_enabled() {
            div()
                .text_color(rgb(ui.inactive_foreground))
                .child(placeholder)
        } else {
            tagged(
                div().child(self.composer.clone()),
                format!("chat-composer-text:{}", self.composer),
            )
        };
        div()
            .flex_none()
            .px(px(TRANSCRIPT_PADDING))
            .pb(px(14.0))
            .child(tagged(
                div()
                    .debug_selector(|| "chat-composer".into())
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(rgb(ui.strong_border))
                    .child(text)
                    .child(
                        div()
                            .flex()
                            .text_size(small)
                            .text_color(rgb(ui.inactive_foreground))
                            .child(div().flex_1())
                            .child("Enter to send · Shift+Enter for a new line · Esc to interrupt"),
                    ),
                state.to_string(),
            ))
    }
}

/// 等幅のフォント（ターミナルと同じ解決）。
fn mono_family(config: &Config, window: &Window) -> SharedString {
    resolve_family(
        config.font_family.as_deref(),
        &window.text_system().all_font_names(),
    )
    .unwrap_or_else(|| FALLBACK_MONO.to_string())
    .into()
}

impl Focusable for ChatView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ChatView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self
            .transcript
            .header()
            .map(|header| self.render_header(header, cx));
        let ask = self
            .transcript
            .front_ask()
            .map(|(id, ask)| self.render_ask(id, ask, cx));
        let transcript = list(
            self.list.clone(),
            cx.processor(|this, index, window, cx| this.render_entry(index, window, cx)),
        )
        .size_full();
        // 背景はペイン領域が塗る
        div()
            .id("chat-view")
            .debug_selector(|| "chat-view".into())
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .text_size(px(self.font_size))
            .text_color(rgb(self.colors.foreground))
            .children(header)
            .child(
                div()
                    .debug_selector(|| "chat-transcript".into())
                    .flex_1()
                    .min_h(px(0.0))
                    .pt(px(TRANSCRIPT_PADDING))
                    .child(transcript),
            )
            .children(self.working.clone())
            .children(ask)
            .child(self.render_composer())
    }
}
#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui::{
        Entity, Modifiers, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext, point,
        size,
    };

    use super::*;
    use crate::chat::{
        Ask, AskOption, ChatItem, DiffItem, Header, ItemId, TodoItem, TodoStatus, ToolCall,
        ToolStatus, UserMessage, Working,
    };
    use crate::test_support::{is_rendered, selector};

    type Events = Rc<RefCell<Vec<ChatEvent>>>;

    fn open(cx: &mut TestAppContext, config: Config) -> (Entity<ChatView>, &mut VisualTestContext) {
        let (view, cx) = cx.add_window_view(|window, cx| ChatView::new(&config, window, cx));
        cx.update(|window, cx| window.focus(&view.focus_handle(cx)));
        (view, cx)
    }

    /// チャットビューを開き、emit したイベントを集める。
    fn open_chat(cx: &mut TestAppContext) -> (Entity<ChatView>, Events, &mut VisualTestContext) {
        let (view, cx) = open(cx, Config::default());
        let events = Events::default();
        let sink = Rc::clone(&events);
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &ChatEvent, _| {
                sink.borrow_mut().push(event.clone())
            })
            .detach()
        });
        (view, events, cx)
    }

    fn apply(view: &Entity<ChatView>, cx: &mut VisualTestContext, change: ChatChange) {
        view.update(cx, |view, cx| view.apply_change(change, cx));
        cx.run_until_parked();
    }

    fn append(
        view: &Entity<ChatView>,
        cx: &mut VisualTestContext,
        item_id: ItemId,
        item: ChatItem,
    ) {
        apply(view, cx, ChatChange::Append { item_id, item });
    }

    fn set(view: &Entity<ChatView>, cx: &mut VisualTestContext, item_id: ItemId, item: ChatItem) {
        apply(view, cx, ChatChange::Set { item_id, item });
    }

    fn assistant(text: &str) -> ChatItem {
        ChatItem::Assistant(text.into())
    }

    fn tool(output: Option<&str>) -> ChatItem {
        ChatItem::Tool(ToolCall {
            name: "Bash".into(),
            summary: Some("cargo test".into()),
            status: ToolStatus::Done,
            output: output.map(Into::into),
            links: vec![],
        })
    }

    fn ask(options: &[(&str, bool)]) -> Ask {
        Ask {
            title: "Run this command?".into(),
            tool: Some("Bash".into()),
            input: Some("cargo test".into()),
            description: Some("Runs the tests".into()),
            options: options
                .iter()
                .map(|&(label, message)| AskOption {
                    label: label.into(),
                    message,
                })
                .collect(),
        }
    }

    fn ask_change(ask_id: u64, options: &[(&str, bool)]) -> ChatChange {
        ChatChange::Ask {
            ask_id,
            ask: ask(options),
        }
    }

    fn working(label: &str, elapsed: Option<u64>) -> ChatChange {
        ChatChange::Working(Some(Working {
            label: label.into(),
            detail: Some("cargo test".into()),
            elapsed: elapsed.map(Duration::from_secs),
        }))
    }

    /// 最後に描いたフレームに `text` の要素があるか。消えた要素が残ることがあるので、
    /// 出たことを確かめるときだけ使う（消えたことは [`rendered`] で確かめる）。
    fn drawn(cx: &mut VisualTestContext, text: String) -> bool {
        cx.debug_bounds(selector(text)).is_some()
    }

    fn bounds(cx: &mut VisualTestContext, text: String) -> gpui::Bounds<gpui::Pixels> {
        cx.debug_bounds(selector(text.clone()))
            .unwrap_or_else(|| panic!("{text} is drawn"))
    }

    /// `upper` の上端から `lower` の上端までの距離（項目の高さが変わったかを見る）。
    fn gap(cx: &mut VisualTestContext, upper: &str, lower: &str) -> gpui::Pixels {
        bounds(cx, lower.into()).top() - bounds(cx, upper.into()).top()
    }

    fn click(cx: &mut VisualTestContext, text: String) {
        let center = bounds(cx, text).center();
        cx.simulate_click(center, Modifiers::none());
        cx.run_until_parked();
    }

    /// 今の状態を新しいウィンドウに描いて、`text` の要素が出るか（消えたことも確かめられる）。
    /// 同じ `ListState` を別の大きさで描き直すので、位置やスクロールを確かめるテストでは使わない。
    fn rendered(cx: &mut VisualTestContext, text: String) -> bool {
        is_rendered::<ChatView>(cx, selector(text))
    }

    fn answer(ask: u64, option: usize, message: Option<&str>) -> ChatEvent {
        ChatEvent::Answer {
            ask,
            option,
            message: message.map(Into::into),
        }
    }

    fn type_text(cx: &mut VisualTestContext, keys: &str) {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }

    fn scroll(cx: &mut VisualTestContext, dy: f32) {
        let position = bounds(cx, "chat-transcript".into()).center();
        cx.simulate_event(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
            ..Default::default()
        });
        cx.run_until_parked();
    }

    fn following(view: &Entity<ChatView>, cx: &mut VisualTestContext) -> bool {
        view.read_with(cx, |view, _| {
            view.list.logical_scroll_top().item_ix == view.list.item_count()
        })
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
        view.update_in(cx, |view, window, cx| view.apply_config(&light, window, cx));
        view.read_with(cx, |view, _| assert_eq!(view.colors(), &light.theme.ui));
    }

    #[gpui::test]
    fn parts_are_drawn(cx: &mut TestAppContext) {
        let (view, _, cx) = open_chat(cx);
        apply(
            &view,
            cx,
            ChatChange::Header(Some(Header {
                title: "Refactor".into(),
                directory: Some("~/src".into()),
                branch: Some("main".into()),
                context: Some(0.25),
                links: vec!["Open in TUI".into()],
            })),
        );
        append(
            &view,
            cx,
            0,
            ChatItem::User(UserMessage {
                text: "please".into(),
                attachments: vec!["a.rs".into(), "b.rs".into()],
            }),
        );
        append(
            &view,
            cx,
            1,
            assistant("Use `x`.\n\n```rust\nfn main() {}\n```"),
        );
        append(&view, cx, 2, tool(Some("ok")));
        append(
            &view,
            cx,
            3,
            ChatItem::Diff(DiffItem {
                path: "a.rs".into(),
                old: "a\nb\n".into(),
                new: "a\nc\nd\n".into(),
                line: 1,
                links: vec![],
            }),
        );
        append(
            &view,
            cx,
            4,
            ChatItem::Todo(vec![
                TodoItem {
                    text: "x".into(),
                    status: TodoStatus::Done,
                },
                TodoItem {
                    text: "y".into(),
                    status: TodoStatus::InProgress,
                },
                TodoItem {
                    text: "z".into(),
                    status: TodoStatus::Pending,
                },
            ]),
        );
        apply(&view, cx, working("Bash", None));
        for part in [
            "chat-header-title:Refactor",
            "chat-header-location:~/src · main",
            "chat-header-context:25%",
            "chat-header-link-1:Open in TUI",
            "chat-item-0-user",
            "chat-item-0-chip-1:a.rs",
            "chat-item-0-chip-2:b.rs",
            "chat-item-1-assistant",
            "chat-item-1-code-1",
            "chat-item-2-tool",
            "chat-item-2-status:done",
            "chat-item-3-diff",
            "chat-item-3-counts:+2-1",
            "chat-item-4-todo:1/3",
            "chat-item-4-todo-1:done",
            "chat-item-4-todo-2:in_progress",
            "chat-item-4-todo-3:pending",
            "chat-working",
            "chat-working-hint:Esc to interrupt",
        ] {
            assert!(drawn(cx, part.into()), "{part} is drawn");
        }
        // user の吹き出しは右に寄せる
        let bubble = bounds(cx, "chat-item-0-user".into());
        let transcript = bounds(cx, "chat-transcript".into());
        let right = transcript.right() - px(TRANSCRIPT_PADDING);
        assert!(
            (bubble.right() - right).abs() < px(1.0),
            "{bubble:?} {transcript:?}"
        );
        assert!(bubble.left() > transcript.left() + px(TRANSCRIPT_PADDING + 40.0));
        // メーターは使用率の分だけ塗る
        let track = bounds(cx, "chat-header-meter".into());
        let fill = bounds(cx, "chat-header-meter-fill".into());
        let ratio = fill.size.width / track.size.width;
        assert!((ratio - 0.25).abs() < 0.01, "{ratio}");
    }

    #[gpui::test]
    fn items_are_appended_replaced_and_cleared(cx: &mut TestAppContext) {
        let (view, _, cx) = open_chat(cx);
        append(&view, cx, 0, assistant("plain"));
        append(&view, cx, 1, assistant("second"));
        assert!(!rendered(cx, "chat-item-0-code-1".into()));
        set(&view, cx, 0, assistant("```\ncode\n```"));
        assert!(rendered(cx, "chat-item-0-code-1".into()));
        view.read_with(cx, |view, _| assert_eq!(view.list.item_count(), 2));
        apply(&view, cx, ChatChange::Clear);
        assert!(!rendered(cx, "chat-item-0-assistant".into()));
        view.read_with(cx, |view, _| assert_eq!(view.list.item_count(), 0));
        append(&view, cx, 2, assistant("after"));
        assert!(rendered(cx, "chat-item-2-assistant".into()));
    }

    /// 小さいウィンドウに、画面からあふれるだけの項目を積む。
    fn overflow(view: &Entity<ChatView>, cx: &mut VisualTestContext, count: u64) {
        cx.simulate_resize(size(px(600.0), px(300.0)));
        for id in 0..count {
            append(view, cx, id, assistant(&format!("line {id}")));
        }
    }

    #[gpui::test]
    fn the_transcript_follows_new_items_only_at_the_bottom(cx: &mut TestAppContext) {
        let (view, _, cx) = open_chat(cx);
        overflow(&view, cx, 30);
        assert!(following(&view, cx));
        assert!(drawn(cx, "chat-item-29-assistant".into()));
        // 上へスクロールしている間は、新しい項目に付いていかない
        scroll(cx, 400.0);
        assert!(!following(&view, cx));
        append(&view, cx, 30, assistant("new"));
        assert!(!drawn(cx, "chat-item-30-assistant".into()));
        // 一番下へ戻ると、また付いていく
        scroll(cx, -10_000.0);
        append(&view, cx, 31, assistant("newer"));
        assert!(following(&view, cx));
        assert!(drawn(cx, "chat-item-31-assistant".into()));
    }

    #[gpui::test]
    fn updates_at_the_bottom_keep_following(cx: &mut TestAppContext) {
        let (view, _, cx) = open_chat(cx);
        overflow(&view, cx, 30);
        let long = (0..40).map(|i| format!("line {i}\n\n")).collect::<String>();
        set(&view, cx, 29, assistant(&long));
        assert!(following(&view, cx));
        let item = bounds(cx, "chat-item-29-assistant".into());
        let transcript = bounds(cx, "chat-transcript".into());
        assert!((item.bottom() - transcript.bottom()).abs() < px(40.0));
        append(&view, cx, 30, tool(Some("out")));
        click(cx, "chat-item-30-tool".into());
        assert!(following(&view, cx));
        append(&view, cx, 31, assistant("next"));
        assert!(drawn(cx, "chat-item-31-assistant".into()));
    }

    #[gpui::test]
    fn clearing_while_scrolled_up_follows_the_new_items(cx: &mut TestAppContext) {
        let (view, _, cx) = open_chat(cx);
        overflow(&view, cx, 30);
        scroll(cx, 400.0);
        assert!(!following(&view, cx));
        // コールバックの中でまとめて頼まれたように、描き直す前に続けて当てる
        view.update(cx, |view, cx| {
            view.apply_change(ChatChange::Clear, cx);
            for id in 30..60 {
                let item = assistant(&format!("line {id}"));
                view.apply_change(ChatChange::Append { item_id: id, item }, cx);
            }
        });
        cx.run_until_parked();
        assert!(following(&view, cx));
        assert!(drawn(cx, "chat-item-59-assistant".into()));
    }

    #[gpui::test]
    fn updating_the_top_item_while_scrolled_up_keeps_the_position(cx: &mut TestAppContext) {
        let (view, _, cx) = open_chat(cx);
        overflow(&view, cx, 30);
        scroll(cx, 405.0);
        let top = view.read_with(cx, |view, _| view.list.logical_scroll_top());
        assert!(top.offset_in_item > px(0.0), "{top:?}");
        set(&view, cx, top.item_ix as u64, assistant("changed"));
        let after = view.read_with(cx, |view, _| view.list.logical_scroll_top());
        assert_eq!(
            (after.item_ix, after.offset_in_item),
            (top.item_ix, top.offset_in_item)
        );
    }

    #[gpui::test]
    fn tools_open_and_close(cx: &mut TestAppContext) {
        let (view, _, cx) = open_chat(cx);
        // clear の後に足して、項目の番号と並びの位置をずらす
        append(&view, cx, 0, assistant("cleared"));
        apply(&view, cx, ChatChange::Clear);
        append(&view, cx, 5, tool(Some("first\nsecond")));
        append(&view, cx, 6, assistant("below"));
        append(&view, cx, 7, tool(None));
        assert!(!rendered(cx, "chat-item-5-output:2".into()));
        click(cx, "chat-item-5-tool".into());
        assert!(rendered(cx, "chat-item-5-output:2".into()));
        // 開いたまま中身を変えても開いたまま
        set(&view, cx, 5, tool(Some("changed")));
        assert!(rendered(cx, "chat-item-5-output:1".into()));
        click(cx, "chat-item-5-tool".into());
        assert!(!rendered(cx, "chat-item-5-output:1".into()));
        // output が無ければ開かない
        click(cx, "chat-item-7-tool".into());
        assert!(!rendered(cx, "chat-item-7-output:0".into()));
        assert!(!rendered(cx, "chat-item-7-output:1".into()));
    }

    #[gpui::test]
    fn opening_a_tool_changes_its_height(cx: &mut TestAppContext) {
        // 位置を比べるので、プローブ（rendered）は使わない
        let (view, _, cx) = open_chat(cx);
        append(&view, cx, 0, tool(Some("first\nsecond")));
        append(&view, cx, 1, assistant("below"));
        let before = gap(cx, "chat-item-0-tool", "chat-item-1-assistant");
        click(cx, "chat-item-0-tool".into());
        assert!(drawn(cx, "chat-item-0-output:2".into()));
        // 項目は下に寄せるので、開いた項目は上へ伸びる
        assert!(gap(cx, "chat-item-0-tool", "chat-item-1-assistant") > before);
    }

    #[gpui::test]
    fn long_output_is_cut(cx: &mut TestAppContext) {
        let (view, _, cx) = open_chat(cx);
        let output = (1..=201).map(|i| format!("{i}\n")).collect::<String>();
        append(&view, cx, 0, tool(Some(&output)));
        click(cx, "chat-item-0-tool".into());
        assert!(rendered(cx, "chat-item-0-output:200".into()));
        assert!(rendered(cx, "chat-item-0-more:1".into()));
    }

    #[gpui::test]
    fn the_composer_submits_text(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        type_text(cx, "h i backspace i shift-enter x");
        view.read_with(cx, |view, _| assert_eq!(view.composer(), "hi\nx"));
        // ctrl や cmd 付きのキーは文字にしない
        type_text(cx, "ctrl-a->a cmd-a->a");
        view.read_with(cx, |view, _| assert_eq!(view.composer(), "hi\nx"));
        type_text(cx, "enter");
        assert_eq!(*events.borrow(), [ChatEvent::Submit("hi\nx".into())]);
        view.read_with(cx, |view, _| assert_eq!(view.composer(), ""));
        // 空や空白だけなら送らない
        type_text(cx, "enter space enter");
        assert_eq!(events.borrow().len(), 1);
    }

    #[gpui::test]
    fn escape_interrupts(cx: &mut TestAppContext) {
        let (_, events, cx) = open_chat(cx);
        type_text(cx, "escape");
        assert_eq!(*events.borrow(), [ChatEvent::Interrupt]);
    }

    #[gpui::test]
    fn asks_are_answered_with_number_keys_and_clicks(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        apply(
            &view,
            cx,
            ask_change(0, &[("Allow", false), ("Deny", false)]),
        );
        apply(&view, cx, ask_change(1, &[("Allow", false)]));
        assert!(rendered(cx, "chat-ask-0".into()));
        assert!(rendered(cx, "chat-composer-disabled".into()));
        // カードはテーマの agent_blocked で色付けする
        let dark = Config::default().theme.ui.agent_blocked;
        assert!(rendered(cx, format!("chat-ask-0-tint:#{dark:06x}")));
        let light = Config {
            theme: crate::theme::builtin("kugutsu-light").unwrap().clone(),
            ..Config::default()
        };
        let blocked = light.theme.ui.agent_blocked;
        assert_ne!(blocked, dark);
        view.update_in(cx, |view, window, cx| view.apply_config(&light, window, cx));
        assert!(rendered(cx, format!("chat-ask-0-tint:#{blocked:06x}")));
        // 入力欄は使えない。範囲外・0・修飾キー付きの数字は無視する
        type_text(cx, "a 3 0 alt-1");
        view.read_with(cx, |view, _| assert_eq!(view.composer(), ""));
        assert!(events.borrow().is_empty());
        type_text(cx, "2");
        assert_eq!(*events.borrow(), [answer(0, 2, None)]);
        // 次の ask が出る
        assert!(!rendered(cx, "chat-ask-0".into()));
        assert!(rendered(cx, "chat-ask-1".into()));
        click(cx, "chat-ask-1-option-1".into());
        assert_eq!(events.borrow()[1], answer(1, 1, None));
        assert!(!rendered(cx, "chat-composer-disabled".into()));
    }

    #[gpui::test]
    fn the_ninth_option_is_picked_with_nine(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        let options: Vec<_> = (1..=9).map(|_| ("x", false)).collect();
        apply(&view, cx, ask_change(0, &options));
        type_text(cx, "9");
        assert_eq!(*events.borrow(), [answer(0, 9, None)]);
    }

    #[gpui::test]
    fn escape_interrupts_while_asking(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        apply(&view, cx, ask_change(0, &[("Allow", false)]));
        type_text(cx, "escape");
        assert_eq!(*events.borrow(), [ChatEvent::Interrupt]);
        assert!(rendered(cx, "chat-ask-0".into()));
    }

    #[gpui::test]
    fn message_options_take_a_message(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        apply(
            &view,
            cx,
            ask_change(0, &[("Allow", false), ("Deny and tell", true)]),
        );
        type_text(cx, "2");
        assert!(events.borrow().is_empty());
        assert!(rendered(cx, "chat-ask-0-message:2".into()));
        // 数字は文字になる
        type_text(cx, "1 x");
        view.read_with(cx, |view, _| assert_eq!(view.composer(), "1x"));
        // Esc で option 選びに戻る
        type_text(cx, "escape");
        assert!(!rendered(cx, "chat-ask-0-message:2".into()));
        view.read_with(cx, |view, _| assert_eq!(view.composer(), ""));
        assert!(events.borrow().is_empty());
        type_text(cx, "2 n o enter");
        assert_eq!(*events.borrow(), [answer(0, 2, Some("no"))]);
        // 空のメッセージは nil
        apply(&view, cx, ask_change(1, &[("Deny", true)]));
        type_text(cx, "1 enter");
        assert_eq!(events.borrow()[1], answer(1, 1, None));
    }

    #[gpui::test]
    fn cancelled_asks_go_away(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        apply(&view, cx, ask_change(0, &[("Deny", true)]));
        apply(&view, cx, ask_change(1, &[("Allow", false)]));
        type_text(cx, "1 a b");
        // 表示中の ask を取り消すと、書きかけを捨ててメッセージ入力をやめ、次の ask が出る
        apply(&view, cx, ChatChange::CancelAsk(0));
        assert!(rendered(cx, "chat-ask-1".into()));
        assert!(rendered(cx, "chat-composer-disabled".into()));
        assert!(!rendered(cx, "chat-ask-1-message:1".into()));
        view.read_with(cx, |view, _| assert_eq!(view.composer(), ""));
        type_text(cx, "1");
        assert_eq!(*events.borrow(), [answer(1, 1, None)]);
        // メッセージ入力の途中で最後の ask を取り消すと、入力欄が使えるようになる
        apply(&view, cx, ask_change(2, &[("Deny", true)]));
        type_text(cx, "1 a");
        apply(&view, cx, ChatChange::CancelAsk(2));
        assert!(rendered(cx, "chat-composer-enabled".into()));
        type_text(cx, "o k");
        view.read_with(cx, |view, _| assert_eq!(view.composer(), "ok"));
        // clear は ask を消さない
        apply(&view, cx, ask_change(3, &[("Allow", false)]));
        apply(&view, cx, ChatChange::Clear);
        assert!(rendered(cx, "chat-ask-3".into()));
        assert_eq!(events.borrow().len(), 1);
    }

    #[gpui::test]
    fn a_draft_survives_a_message_answer(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        type_text(cx, "d r");
        apply(&view, cx, ask_change(0, &[("Deny", true)]));
        // メッセージを書いてやめても、下書きは戻る
        type_text(cx, "1 x escape");
        view.read_with(cx, |view, _| assert_eq!(view.composer(), "dr"));
        type_text(cx, "1 y enter");
        assert_eq!(*events.borrow(), [answer(0, 1, Some("y"))]);
        view.read_with(cx, |view, _| assert_eq!(view.composer(), "dr"));
        // 取り消されても戻る
        apply(&view, cx, ask_change(1, &[("Deny", true)]));
        type_text(cx, "1 z");
        apply(&view, cx, ChatChange::CancelAsk(1));
        view.read_with(cx, |view, _| assert_eq!(view.composer(), "dr"));
        // メッセージを書いている途中に別の option を押しても、下書きは書きかけで上書きされない
        apply(&view, cx, ask_change(2, &[("Deny", true), ("Ask", true)]));
        // 答えを待つ間は、下書きの代わりに案内を出す
        assert!(rendered(cx, "chat-composer-disabled".into()));
        assert!(!rendered(cx, "chat-composer-text:dr".into()));
        type_text(cx, "1 x");
        click(cx, "chat-ask-2-option-2".into());
        assert!(rendered(cx, "chat-ask-2-message:2".into()));
        type_text(cx, "y enter");
        // 書きかけのメッセージは option を切り替えても残る
        assert_eq!(events.borrow().last(), Some(&answer(2, 2, Some("xy"))));
        view.read_with(cx, |view, _| assert_eq!(view.composer(), "dr"));
        assert!(rendered(cx, "chat-composer-text:dr".into()));
    }

    #[gpui::test]
    fn links_report_their_item(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        apply(
            &view,
            cx,
            ChatChange::Header(Some(Header {
                title: "t".into(),
                directory: None,
                branch: None,
                context: None,
                links: vec!["Open in TUI".into()],
            })),
        );
        append(
            &view,
            cx,
            7,
            ChatItem::Diff(DiffItem {
                path: "a.rs".into(),
                old: "a".into(),
                new: "b".into(),
                line: 1,
                links: vec!["Open in editor".into()],
            }),
        );
        click(cx, "chat-header-link-1:Open in TUI".into());
        click(cx, "chat-item-7-link-1:Open in editor".into());
        assert_eq!(
            *events.borrow(),
            [
                ChatEvent::Link {
                    item: None,
                    label: "Open in TUI".into(),
                },
                ChatEvent::Link {
                    item: Some(7),
                    label: "Open in editor".into(),
                },
            ]
        );
        // tool の行のリンクを押しても、行の開閉は起きない
        append(
            &view,
            cx,
            8,
            ChatItem::Tool(ToolCall {
                links: vec!["Open".into()],
                ..match tool(Some("out")) {
                    ChatItem::Tool(tool) => tool,
                    _ => unreachable!(),
                }
            }),
        );
        click(cx, "chat-item-8-link-1:Open".into());
        assert_eq!(
            events.borrow().last(),
            Some(&ChatEvent::Link {
                item: Some(8),
                label: "Open".into(),
            })
        );
        assert!(!rendered(cx, "chat-item-8-output:1".into()));
    }

    #[gpui::test]
    fn working_shows_the_elapsed_time(cx: &mut TestAppContext) {
        let (view, _, cx) = open_chat(cx);
        apply(&view, cx, working("Bash", None));
        assert!(rendered(cx, "chat-working-elapsed:0s".into()));
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
        assert!(drawn(cx, "chat-working-elapsed:3s".into()));
        // 表示中に変えても数え続ける
        apply(&view, cx, working("Read", None));
        assert!(rendered(cx, "chat-working-label:Read".into()));
        assert!(rendered(cx, "chat-working-elapsed:3s".into()));
        apply(&view, cx, working("Read", Some(59)));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(drawn(cx, "chat-working-elapsed:1m 00s".into()));
        apply(&view, cx, working("Read", Some(65)));
        assert!(rendered(cx, "chat-working-elapsed:1m 05s".into()));
        apply(&view, cx, working("Read", Some(3599)));
        assert!(rendered(cx, "chat-working-elapsed:59m 59s".into()));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(drawn(cx, "chat-working-elapsed:1h 00m".into()));
        apply(&view, cx, ChatChange::Working(None));
        assert!(!rendered(cx, "chat-working".into()));
    }

    #[gpui::test]
    fn detach_drops_asks_and_working_and_the_composer(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        append(&view, cx, 0, assistant("kept"));
        apply(&view, cx, ask_change(0, &[("Allow", false)]));
        apply(&view, cx, working("Bash", None));
        view.update(cx, |view, cx| view.detach(cx));
        cx.run_until_parked();
        assert!(!rendered(cx, "chat-ask-0".into()));
        assert!(!rendered(cx, "chat-working".into()));
        assert!(rendered(cx, "chat-item-0-assistant".into()));
        assert!(rendered(cx, "chat-composer-detached".into()));
        type_text(cx, "a enter escape");
        view.read_with(cx, |view, _| assert_eq!(view.composer(), ""));
        assert!(events.borrow().is_empty());
    }

    #[gpui::test]
    fn a_larger_font_size_remeasures_the_items(cx: &mut TestAppContext) {
        let (view, _, cx) = open_chat(cx);
        append(&view, cx, 0, assistant("```\none\ntwo\nthree\n```"));
        append(&view, cx, 1, assistant("after"));
        let before = gap(cx, "chat-item-0-assistant", "chat-item-1-assistant");
        let larger = Config {
            font_size: Config::default().font_size * 2.0,
            ..Config::default()
        };
        view.update_in(cx, |view, window, cx| {
            view.apply_config(&larger, window, cx)
        });
        cx.run_until_parked();
        assert!(gap(cx, "chat-item-0-assistant", "chat-item-1-assistant") > before);
    }
}
