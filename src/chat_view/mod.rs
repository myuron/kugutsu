//! エージェントのチャットビュー。プラグインが `kugutsu.view.open({ kind = "chat" })` で
//! タブとして開き、ハンドル（`view:append` など）で中身を流し込む。
//!
//! 中身は [`Transcript`] が持ち、描画はそれを読むだけで Lua は呼ばない。ユーザーの操作は
//! [`ChatEvent`] として emit し、ワークスペースが Lua のコールバックに渡す。

use gpui::{
    AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    KeyDownEvent, ListAlignment, ListState, MouseButton, Pixels, Render, ScrollHandle,
    SharedString, Subscription, Window, deferred, div, list, prelude::*, px, relative, rgb, svg,
};

use crate::chat::transcript::{ListSplice, Transcript};
use crate::chat::{Attachment, ChatChange, ChatEvent, Dropdown, Header, ItemId, Trigger};
use crate::composer_view::{CompletionRow, ComposerEvent, ComposerView};
use crate::config::Config;
use crate::font::resolve_family;
use crate::icons::Icon;
use crate::theme::UiColors;
use crate::ui::tagged;
use ask::AskState;
use controls::OpenMenu;
use working::WorkingIndicator;

mod ask;
mod controls;
mod items;
mod working;

/// 等幅のフォントが見つからないときの名前（ターミナルと同じ）。
const FALLBACK_MONO: &str = "monospace";
/// transcript などの左右の余白。
const TRANSCRIPT_PADDING: f32 = 20.0;
const CARD_RADIUS: f32 = 8.0;
/// 補足の文字を本文より小さくする割合。
const SMALL: f32 = 0.85;
/// リクエストの選択肢に添える説明の大きさ（label の `SMALL` よりさらに小さくする）。
const SMALLER: f32 = 0.75;
/// 説明付きの選択肢を縦に並べた列の高さの上限（本文の文字の大きさの何倍か）。
const ASK_OPTIONS_MAX_HEIGHT: f32 = 18.0;
/// リクエストの body（Markdown）の高さの上限（本文の文字の大きさの何倍か）。
const ASK_BODY_MAX_HEIGHT: f32 = 16.0;
/// リクエストのカードに敷く色の濃さ。
const ASK_TINT: f32 = 0.08;

/// 入力欄の使い方。チャットビューの状態から決まり、[`ChatView::sync_composer`] が入力欄を
/// これに合わせる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComposerMode {
    /// 本文を書く。`draft` は空。
    Normal,
    /// リクエストに答えるのを待つ。入力欄は空で使えず、本文は `draft` に退避する。
    Waiting,
    /// リクエストの option に付けるメッセージを書く。本文は `draft` に退避したまま。
    Message,
    /// reload で切り離された。入力欄も `draft` も空で、使えない。
    Detached,
}

impl ComposerMode {
    /// 入力欄に書けるか。
    fn enabled(self) -> bool {
        matches!(self, Self::Normal | Self::Message)
    }

    /// 入力欄の案内（空のときと使えないときに出す）。
    fn placeholder(self) -> &'static str {
        match self {
            Self::Normal => "Message",
            Self::Waiting => "Answer the request above to type",
            Self::Message => "Write a message for this answer",
            Self::Detached => "Detached after reload",
        }
    }

    /// 入力欄の枠に付ける目印。
    fn marker(self) -> &'static str {
        match self {
            Self::Normal => "chat-composer-enabled",
            Self::Waiting => "chat-composer-disabled",
            Self::Message => "chat-composer-message",
            Self::Detached => "chat-composer-detached",
        }
    }
}

pub struct ChatView {
    /// テーマの UI の配色（背景はペイン領域がターミナルと同じ色で塗る）。
    colors: UiColors,
    /// code に使う等幅のフォントと、本文の文字の大きさ（ターミナルと同じ）。
    mono: SharedString,
    font_size: f32,
    transcript: Transcript,
    list: ListState,
    /// 作業中の表示。スピナーが毎フレーム描き直すので、ChatView 全体を描き直さないよう分ける。
    working: Option<Entity<WorkingIndicator>>,
    /// 入力欄（複数行の編集と IME）。フォーカスはここに置く。
    composer: Entity<ComposerView>,
    /// 入力欄を今どう使っているか（`sync_composer` が最後に合わせたもの）。
    composer_mode: ComposerMode,
    /// リクエストで、メッセージを書いている option（1 始まり）。`multiple` のリクエストでは、
    /// 送った後にメッセージを書いていることを表し、チェックした中で最初の message の option になる。
    message_option: Option<usize>,
    /// 表示中のリクエストの、表示中の question・記録した答え・チェック。表示中のリクエストが替わったら
    /// `reset_ask` で作り直す。
    ask_state: AskState,
    /// リクエストに答える間、退避しておく本文（答え終えたら入力欄に戻す）。
    draft: String,
    /// 入力欄のチップ。本文を書いているとき（Normal）だけ出し、送ると空にする。
    attachments: Vec<Attachment>,
    /// コントロールの行のドロップダウン（`view:set_dropdowns`）。
    dropdowns: Vec<Dropdown>,
    /// 開いている選択肢のメニュー。開けるのは 1 つだけ。
    menu: Option<OpenMenu>,
    /// 開いているメニューのスクロール（開くたびに選んでいる行が見える位置に合わせる）。
    menu_scroll: ScrollHandle,
    /// リクエストで、縦に並べた選択肢の列のスクロール（リクエストが替わったら先頭に戻す）。
    ask_scroll: ScrollHandle,
    /// リクエストの body のスクロール。ビューが持ち、タブを切り替えて戻っても位置を保つ
    /// （リクエストが替わったら先頭に戻す）。
    ask_body_scroll: ScrollHandle,
    /// reload で Lua から切り離された。
    detached: bool,
    _composer_events: Subscription,
    /// 入力欄のフォーカスが外れたら（タブの移動・ウィンドウの切り替え）メニューを閉じる。
    _composer_blur: Subscription,
    /// 受け取ったキー（テスト用）。prefix を 2 回押したときに prefix がビューへ届くことなど、
    /// 入力欄の文字では見えないキーを確かめる。
    #[cfg(test)]
    received_keys: Vec<String>,
}

impl EventEmitter<ChatEvent> for ChatView {}

impl ChatView {
    pub fn new(config: &Config, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer = cx.new(|cx| ComposerView::new(config, window, cx));
        let composer_events = cx.subscribe(&composer, |this, _, event, cx| match event {
            ComposerEvent::Submit => this.submit(cx),
            // `@` で選んだファイルはチップにする（value は label そのまま。使い方はプラグインが決める）
            ComposerEvent::FilePicked(label) => this.attach(
                Attachment {
                    label: label.clone(),
                    value: label.clone(),
                },
                cx,
            ),
            // Wayland の IME は KeyDown を送らずに文字だけを送ることがあるので、文字でも閉じる
            ComposerEvent::TextInput => this.close_dropdown(cx),
        });
        let composer_focus = composer.focus_handle(cx);
        let composer_blur = cx.on_blur(&composer_focus, window, |this, _, cx| {
            this.close_dropdown(cx)
        });
        let mut this = Self {
            colors: config.theme.ui.clone(),
            mono: mono_family(config, window),
            font_size: config.font_size,
            transcript: Transcript::default(),
            list: ListState::new(0, ListAlignment::Bottom, px(0.0)),
            working: None,
            composer,
            composer_mode: ComposerMode::Normal,
            message_option: None,
            ask_state: AskState::default(),
            draft: String::new(),
            attachments: Vec::new(),
            dropdowns: Vec::new(),
            menu: None,
            menu_scroll: ScrollHandle::new(),
            ask_scroll: ScrollHandle::new(),
            ask_body_scroll: ScrollHandle::new(),
            detached: false,
            _composer_events: composer_events,
            _composer_blur: composer_blur,
            #[cfg(test)]
            received_keys: Vec::new(),
        };
        this.sync_composer(cx);
        this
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
        self.composer
            .update(cx, |composer, cx| composer.apply_config(config, cx));
        cx.notify();
    }

    /// Lua から頼まれた変更を当てる。
    pub fn apply_change(&mut self, change: ChatChange, cx: &mut Context<Self>) {
        // 補完の候補・チップ・ドロップダウンは入力欄のもの（transcript もリクエストも変わらない）
        let change = match change {
            ChatChange::Dropdowns(dropdowns) => {
                self.set_dropdowns(dropdowns, cx);
                return;
            }
            ChatChange::Completions { trigger, items } => {
                self.composer.update(cx, |composer, cx| {
                    composer.set_completions(trigger, items, cx)
                });
                cx.notify();
                return;
            }
            ChatChange::Attach(attachment) => {
                self.attach(attachment, cx);
                return;
            }
            change => change,
        };
        let now = cx.background_executor().now();
        let shown_ask = self.transcript.front_ask().map(|(id, _)| id);
        if let Some(splice) = self.transcript.apply(change, now) {
            self.apply_splice(splice);
        }
        // 表示中のリクエストが替わったら（取り消された・次が出た）、書きかけのメッセージや答えかけを
        // 捨てる
        if self.transcript.front_ask().map(|(id, _)| id) != shown_ask {
            self.reset_ask();
        }
        self.sync_working(cx);
        // リクエストが出た・消えた・取り消されたことを入力欄に反映する
        self.sync_composer(cx);
        cx.notify();
    }

    /// Lua から切り離された（reload）。答えても届かないリクエストと作業中の表示を消し、
    /// 入力欄を空にして使えなくする。
    pub fn detach(&mut self, cx: &mut Context<Self>) {
        self.transcript.detach();
        self.detached = true;
        self.reset_ask();
        self.working = None;
        // 選んでも届かないので、ドロップダウンも消す
        self.clear_dropdowns();
        self.sync_composer(cx);
        cx.notify();
    }

    /// 今の状態（切り離し・リクエスト・メッセージ）から決まる入力欄の使い方。
    fn current_composer_mode(&self) -> ComposerMode {
        if self.detached {
            ComposerMode::Detached
        } else if self.message_option.is_some() {
            ComposerMode::Message
        } else if self.transcript.front_ask().is_some() {
            ComposerMode::Waiting
        } else {
            ComposerMode::Normal
        }
    }

    /// 入力欄を今の状態に合わせる: 本文の退避と復元、書き込めるか、プレースホルダ。
    /// 状態を変える入口の最後で呼ぶ。同じ状態なら入力欄の中身は変えない（ストリーミング中の更新で
    /// 書きかけや変換中の文字を消さない）。
    fn sync_composer(&mut self, cx: &mut Context<Self>) {
        use ComposerMode::*;
        let mode = self.current_composer_mode();
        let from = std::mem::replace(&mut self.composer_mode, mode);
        let draft = &mut self.draft;
        // チップは本文と違い入力欄から取り出さず、Normal でないときは隠すだけ
        let attachments = &mut self.attachments;
        self.composer.update(cx, |composer, cx| {
            match (from, mode) {
                (Normal, Normal)
                | (Waiting, Waiting)
                | (Message, Message)
                | (Detached, Detached) => {}
                // 切り離したら本文もメッセージもチップも捨てる
                (_, Detached) => {
                    composer.take(cx);
                    draft.clear();
                    attachments.clear();
                }
                // 答えるのを待つ間は本文を退避する
                (Normal, Waiting | Message) => *draft = composer.take(cx),
                // 退避したまま、空の入力欄にメッセージを書く
                (Waiting, Message) => {}
                // 書きかけのメッセージは捨てる（option 選びに戻る・取り消された）
                (Message, Waiting) => {
                    composer.take(cx);
                }
                // 答え終えたら本文を戻す
                (Waiting | Message, Normal) => composer.set_text(std::mem::take(draft), cx),
                // 切り離した後は戻らない
                (Detached, _) => {}
            }
            composer.set_enabled(mode.enabled(), cx);
            // 補完は本文を書いているときだけ（リクエストへのメッセージには使わない）
            composer.set_completion_enabled(mode == Normal, cx);
            composer.set_placeholder(mode.placeholder().into(), cx);
        });
    }

    #[cfg(test)]
    pub fn colors(&self) -> &UiColors {
        &self.colors
    }

    #[cfg(test)]
    pub fn received_keys(&self) -> &[String] {
        &self.received_keys
    }

    /// 入力欄の中身。
    #[cfg(test)]
    pub fn composer(&self, cx: &App) -> String {
        self.composer.read(cx).text().to_string()
    }

    /// リクエストに答える間、退避している本文。
    #[cfg(test)]
    pub fn draft(&self) -> &str {
        &self.draft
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

    /// 項目 `item` の tool の output を開閉する。
    fn toggle(&mut self, item: ItemId, cx: &mut Context<Self>) {
        if let Some(splice) = self.transcript.toggle(item) {
            self.apply_splice(splice);
            cx.notify();
        }
    }

    /// 送れるか（Enter と送信ボタンで共通）。入力欄が使えて変換中でなく、メッセージを書いているか、
    /// 本文が空白だけでないか、チップがあるとき。変換中は送らない（確定する前に送ると、変換中の文字を
    /// 捨てるか、OS によっては送った後に確定した文字が入力欄に入り直す）。
    fn can_submit(&self, cx: &App) -> bool {
        let composer = self.composer.read(cx);
        self.composer_enabled()
            && !composer.is_composing()
            && (self.message_option.is_some()
                || !composer.text().trim().is_empty()
                || !self.attachments.is_empty())
    }

    /// 入力欄で Enter（送信ボタンも同じ）。
    fn submit(&mut self, cx: &mut Context<Self>) {
        if !self.can_submit(cx) {
            return;
        }
        let blank = self.composer.read(cx).text().trim().is_empty();
        let text = self.composer.update(cx, |composer, cx| composer.take(cx));
        match self.message_choice() {
            // リクエストへのメッセージにはチップを付けない（本文と一緒に送るまで残す）
            Some(choice) => self.record(choice, (!blank).then_some(text), cx),
            None => {
                cx.emit(ChatEvent::Submit {
                    text,
                    attachments: std::mem::take(&mut self.attachments),
                });
                cx.notify();
            }
        }
    }

    /// チップを末尾に足す。同じ value のチップがあれば何もしない。
    /// 切り離した後は何もしない（送れないので持たない）。
    fn attach(&mut self, attachment: Attachment, cx: &mut Context<Self>) {
        let exists = self
            .attachments
            .iter()
            .any(|existing| existing.value == attachment.value);
        if !self.detached && !exists {
            self.attachments.push(attachment);
            cx.notify();
        }
    }

    /// value が `value` のチップを外す。無ければ何もしない。番号ではなく value で探すので、
    /// 描き直す前にクリックが続けて届いても、ほかのチップは外さない。
    fn remove_attachment(&mut self, value: &str, cx: &mut Context<Self>) {
        let before = self.attachments.len();
        self.attachments
            .retain(|attachment| attachment.value != value);
        if self.attachments.len() != before {
            cx.notify();
        }
    }

    /// 入力欄に書けるか（リクエストに答える前と、切り離された後は書けない）。
    fn composer_enabled(&self) -> bool {
        self.composer_mode.enabled()
    }

    /// 入力欄が扱わなかったキー（bubble）を受け取る。prefix とその割り当てはワークスペースが
    /// 先に処理し、編集のキーと文字は入力欄が受け取る（変換中のキーも、合成した文字を除いて入力欄が
    /// 止める）。
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.detached {
            cx.stop_propagation();
            return;
        }
        let keystroke = &event.keystroke;
        if keystroke.key == "escape" {
            cx.stop_propagation();
            if self.message_option.is_some() {
                self.leave_message(cx);
                cx.notify();
            } else {
                cx.emit(ChatEvent::Interrupt);
            }
            return;
        }
        if !self.composer_enabled() {
            // 入力欄は使えないとき何もせず伝播させるので、ここで止めて文字にしない
            cx.stop_propagation();
            self.ask_key(event, window, cx);
        }
        // 使えるときは止めない（止めると文字が入力欄の入力ハンドラに届かない）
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

    /// 入力欄の枠と案内の行。`text` は入力欄（案内のプレースホルダは入力欄が出す）。
    /// `completions` は補完のポップアップの trigger と行で、枠のすぐ上に重ねる。
    /// チップは本文の上に並べる（枠が上へ伸び、本文の位置は動かない）。
    fn render_composer(
        &self,
        text: impl IntoElement,
        completions: Option<(Trigger, Vec<CompletionRow>)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ui = &self.colors;
        let state = self.composer_mode.marker();
        // メニューが開いている間は補完のポップアップを描かない（入力欄の補完は閉じずに隠すだけ。
        // 補完のキーのうち ↑↓・Enter・Tab・Esc はメニューが受け取るので、見えていない補完には効かない）
        let completions = completions.filter(|_| self.menu.is_none());
        let (hint, hint_name) = if self.menu.is_some() {
            ("↑↓ to choose · Enter to select · Esc to close", "dropdown")
        } else {
            match &completions {
                Some((Trigger::Command, _)) => (
                    "↑↓ to choose · Tab or Enter to insert · Esc to close",
                    "completion",
                ),
                Some((Trigger::File, _)) => (
                    "↑↓ to choose · Tab or Enter to attach · Esc to close",
                    "attach",
                ),
                None => (
                    "Enter to send · Shift+Enter for a new line · Esc to interrupt",
                    "normal",
                ),
            }
        };
        // 短いペインでも切れないよう、ペインのクリップの外で最後に描く
        let popup = completions.map(|(_, rows)| deferred(self.render_completions(rows, cx)));
        let chips = (self.composer_mode == ComposerMode::Normal && !self.attachments.is_empty())
            .then(|| self.render_chips(cx));
        div()
            .flex_none()
            .px(px(TRANSCRIPT_PADDING))
            .pb(px(14.0))
            .child(tagged(
                div()
                    .debug_selector(|| "chat-composer".into())
                    // ポップアップを枠の上端・枠の幅にそろえる
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(rgb(ui.strong_border))
                    .children(popup)
                    .children(chips)
                    .child(text)
                    .child(self.render_controls(hint, hint_name, cx)),
                state.to_string(),
            ))
            .into_any_element()
    }

    /// チップの土台（transcript の user のチップ、入力欄のチップ、リクエストの header で共用する）。
    fn chip(&self) -> Div {
        div()
            .px(px(6.0))
            .rounded(px(4.0))
            .bg(rgb(self.colors.raised_background))
            .font_family(self.mono.clone())
            .text_size(self.chip_text_size())
            .text_color(rgb(self.colors.inactive_foreground))
    }

    /// チップの文字の大きさ（× のアイコンもこれにそろえる）。
    fn chip_text_size(&self) -> Pixels {
        px(self.font_size * SMALL)
    }

    /// 入力欄のチップの行。label は枠の幅で切り、右の × で外す。
    fn render_chips(&self, cx: &mut Context<Self>) -> AnyElement {
        let icon_size = self.chip_text_size();
        let chips = self
            .attachments
            .iter()
            .enumerate()
            .map(|(index, attachment)| {
                let number = index + 1;
                let value = attachment.value.clone();
                let remove = tagged(
                    div()
                        .id(("chat-composer-chip-remove", index))
                        .flex_none()
                        .cursor_pointer()
                        .child(
                            svg()
                                .path(Icon::Close.path())
                                .size(icon_size)
                                .text_color(rgb(self.colors.inactive_foreground)),
                        )
                        // 伝播は止めない（外側のペインのクリックで、ペインと入力欄にフォーカスが入る）
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.remove_attachment(&value, cx)),
                        ),
                    format!("chat-composer-chip-{number}-remove"),
                );
                tagged(
                    self.chip()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .min_w(px(0.0))
                        .max_w_full()
                        .child(
                            div()
                                .min_w(px(0.0))
                                .truncate()
                                .child(attachment.label.clone()),
                        )
                        .child(remove),
                    format!("chat-composer-chip-{number}:{}", attachment.label),
                )
            });
        tagged(
            div().flex().flex_wrap().gap(px(6.0)).children(chips),
            "chat-composer-chips".into(),
        )
        .into_any_element()
    }

    /// 補完のポップアップ。transcript の上に重なるので、クリックとホイールを下へ通さない。
    fn render_completions(&self, rows: Vec<CompletionRow>, cx: &mut Context<Self>) -> AnyElement {
        let ui = &self.colors;
        let small = px(self.font_size * SMALL);
        let rows = rows.into_iter().map(|row| {
            let index = row.index;
            let name = format!("chat-completion-row:{index}:{}", row.label);
            let element = div()
                .id(("chat-completion", index))
                .flex()
                .items_center()
                .gap(px(12.0))
                .px(px(12.0))
                .py(px(4.0))
                .cursor_pointer()
                .when(row.selected, |element| {
                    element.bg(rgb(ui.raised_background))
                })
                // クリックで入れる（入力欄のフォーカスは動かさない）
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.composer
                            .update(cx, |composer, cx| composer.accept_completion(index, cx));
                    }),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(self.mono.clone())
                        .child(row.label),
                )
                .children(row.detail.map(|detail| {
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(small)
                        .text_color(rgb(ui.inactive_foreground))
                        .child(detail)
                }));
            // debug_selector は 1 つしか持てないので、選択の印は空の子に付ける
            tagged(element, name).when(row.selected, |element| {
                element.child(tagged(div(), format!("chat-completion-selected:{index}")))
            })
        });
        tagged(
            div()
                .id("chat-completions")
                .occlude()
                .absolute()
                .left_0()
                .right_0()
                .bottom_full()
                .flex()
                .flex_col()
                .py(px(4.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(rgb(ui.strong_border))
                .bg(rgb(ui.overlay_background))
                .children(rows),
            "chat-completions".into(),
        )
        .into_any_element()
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
    /// タブを選ぶと入力欄にフォーカスが入る（IME の入力ハンドラも入力欄のもの）。
    /// ビューのほかの場所をクリックしても、ペインのクリックで入力欄にフォーカスが戻る。
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self
            .transcript
            .header()
            .map(|header| self.render_header(header, cx));
        let ask = self.render_ask(window, cx);
        let transcript = list(
            self.list.clone(),
            cx.processor(|this, index, window, cx| this.render_entry(index, window, cx)),
        )
        .size_full();
        let text = div().child(self.composer.clone());
        // テストで中身を確かめるための目印（全文のコピーを毎フレーム作らないようテストだけ）
        #[cfg(test)]
        let text = {
            let content = self.composer.read(cx).text();
            if content.is_empty() {
                text
            } else {
                tagged(text, format!("chat-composer-text:{content}"))
            }
        };
        let completions = self.composer.read(cx).completion_rows();
        let composer = self.render_composer(text, completions, cx);
        // 背景はペイン領域が塗る。キーは入力欄（フォーカスの持ち主）から bubble で届く
        let root = div().id("chat-view").debug_selector(|| "chat-view".into());
        // 入力欄やメニューが止めるキーも含めて、届いたキーを記録する（テスト用）。メニューを閉じる
        // capture より先に登録する（同じ要素の capture は登録順に呼ばれる）
        #[cfg(test)]
        let root = root.capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, _| {
            this.received_keys.push(event.keystroke.unparse())
        }));
        root.capture_key_down(cx.listener(Self::on_capture_key))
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
            .child(composer)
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
        Ask, AskChoice, AskOption, AskRequest, Attachment, ChatItem, DiffItem, Header, ItemId,
        TodoItem, TodoStatus, ToolCall, ToolStatus, UserMessage, Working,
    };
    use crate::test_support::{is_rendered, selector};
    use gpui::EntityInputHandler;

    type Events = Rc<RefCell<Vec<ChatEvent>>>;

    fn open(cx: &mut TestAppContext, config: Config) -> (Entity<ChatView>, &mut VisualTestContext) {
        let (view, cx) = cx.add_window_view(|window, cx| ChatView::new(&config, window, cx));
        cx.update(|window, cx| window.focus(&view.focus_handle(cx)));
        (view, cx)
    }

    /// チャットビューを開き、emit したイベントを集める。
    fn open_chat(cx: &mut TestAppContext) -> (Entity<ChatView>, Events, &mut VisualTestContext) {
        let (view, cx) = open(cx, Config::default());
        let events = collect_events(&view, cx);
        (view, events, cx)
    }

    /// チャットビューが emit したイベントを集める。
    fn collect_events(view: &Entity<ChatView>, cx: &mut VisualTestContext) -> Events {
        let events = Events::default();
        let sink = Rc::clone(&events);
        cx.update(|_, cx| {
            cx.subscribe(view, move |_, event: &ChatEvent, _| {
                sink.borrow_mut().push(event.clone())
            })
            .detach()
        });
        events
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

    /// 選択肢は (label, message, description)。
    fn described_ask(options: &[(&str, bool, Option<&str>)]) -> Ask {
        Ask {
            title: "Run this command?".into(),
            header: None,
            tool: Some("Bash".into()),
            input: Some("cargo test".into()),
            description: Some("Runs the tests".into()),
            body: None,
            multiple: false,
            options: options
                .iter()
                .map(|&(label, message, description)| AskOption {
                    label: label.into(),
                    message,
                    description: description.map(Into::into),
                })
                .collect(),
        }
    }

    fn ask(options: &[(&str, bool)]) -> Ask {
        let options: Vec<_> = options
            .iter()
            .map(|&(label, message)| (label, message, None))
            .collect();
        described_ask(&options)
    }

    fn ask_change(ask_id: u64, options: &[(&str, bool)]) -> ChatChange {
        ChatChange::Ask {
            ask_id,
            ask: ask(options).into(),
        }
    }

    fn described_ask_change(ask_id: u64, options: &[(&str, bool, Option<&str>)]) -> ChatChange {
        ChatChange::Ask {
            ask_id,
            ask: described_ask(options).into(),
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
    /// 出たこと（と、一度も描いていないこと）を確かめるときに使う。消えたことは [`rendered`] で確かめる。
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
            choice: AskChoice::One(option),
            message: message.map(Into::into),
        }
    }

    fn type_text(cx: &mut VisualTestContext, keys: &str) {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }

    fn scroll(cx: &mut VisualTestContext, dy: f32) {
        scroll_at(cx, "chat-transcript".into(), dy);
    }

    /// `text` の要素の真ん中でホイールを回す。
    fn scroll_at(cx: &mut VisualTestContext, text: String, dy: f32) {
        let position = bounds(cx, text).center();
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
        // 入力欄にも渡す
        view.read_with(cx, |view, cx| {
            assert_eq!(view.composer.read(cx).colors(), &light.theme.ui)
        });
    }

    #[gpui::test]
    fn emphasis_with_wide_characters_is_drawn(cx: &mut TestAppContext) {
        let (view, _, cx) = open_chat(cx);
        // run の長さの合計が文字列と合わないと、描くときに panic する
        append(&view, cx, 0, assistant("x *日本語 abc\nか\u{3099}* y"));
        assert!(drawn(cx, "chat-item-0-assistant".into()));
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
        // output が無い tool は開かない（Transcript の tools_with_output_can_be_toggled で確かめる）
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
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "hi\nx"));
        // ctrl や cmd 付きのキーは文字にしない
        type_text(cx, "ctrl-a->a cmd-a->a");
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "hi\nx"));
        type_text(cx, "enter");
        assert_eq!(
            *events.borrow(),
            [ChatEvent::Submit {
                text: "hi\nx".into(),
                attachments: vec![]
            }]
        );
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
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
        assert_composer_matches(&view, cx);
        type_text(cx, "a 3 0 alt-1 enter");
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
        assert!(events.borrow().is_empty());
        type_text(cx, "2");
        assert_eq!(*events.borrow(), [answer(0, 2, None)]);
        assert_composer_matches(&view, cx);
        // 次の ask が出る
        assert!(!rendered(cx, "chat-ask-0".into()));
        assert!(rendered(cx, "chat-ask-1".into()));
        click(cx, "chat-ask-1-option-1".into());
        assert_eq!(events.borrow()[1], answer(1, 1, None));
        assert!(!rendered(cx, "chat-composer-disabled".into()));
        assert_composer_matches(&view, cx);
    }

    #[gpui::test]
    fn ask_option_descriptions_are_drawn_under_labels(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        let long = "wraps onto more lines ".repeat(200);
        let options = [
            ("Allow", false, Some("Run it once")),
            ("Always", false, Some(long.as_str())),
            ("Deny", false, None),
        ];
        apply(&view, cx, described_ask_change(0, &options));
        apply(&view, cx, described_ask_change(1, &options));
        let dim = Config::default().theme.ui.inactive_foreground;
        let description = |n: usize| format!("chat-ask-0-option-{n}-description:#{dim:06x}");
        // label の行の下、ボタンの内側に、label より小さく暗く描く
        let label = bounds(cx, "chat-ask-0-option-1-label".into());
        let short = bounds(cx, description(1));
        let button = bounds(cx, "chat-ask-0-option-1".into());
        assert!(short.top() >= label.bottom(), "{label:?} {short:?}");
        assert!(short.bottom() <= button.bottom(), "{short:?} {button:?}");
        assert!(short.size.height < label.size.height, "{short:?} {label:?}");
        // 長い説明は折り返す
        let wrapped = bounds(cx, description(2));
        assert!(
            wrapped.size.height >= short.size.height * 2.0,
            "{wrapped:?} {short:?}"
        );
        // 説明の無い選択肢には描かず、高さも変わらない
        assert!(!drawn(cx, description(3)));
        assert_eq!(
            bounds(cx, "chat-ask-0-option-3".into()).size.height,
            px(30.0)
        );
        // 説明があると、どの選択肢も列の幅いっぱいにして縦に並べる
        let list = bounds(cx, "chat-ask-0-options".into());
        for n in 1..=3 {
            let option = bounds(cx, format!("chat-ask-0-option-{n}"));
            assert_eq!(
                (option.left(), option.size.width),
                (list.left(), list.size.width),
                "option {n}"
            );
        }
        let second = bounds(cx, "chat-ask-0-option-2".into());
        assert!(second.top() >= button.bottom(), "{button:?} {second:?}");
        // 数字キーでも、説明の部分のクリックでも選べる
        type_text(cx, "2");
        assert_eq!(*events.borrow(), [answer(0, 2, None)]);
        assert!(!rendered(cx, "chat-ask-0".into()));
        click(cx, format!("chat-ask-1-option-1-description:#{dim:06x}"));
        assert_eq!(events.borrow()[1], answer(1, 1, None));
    }

    #[gpui::test]
    fn asks_without_descriptions_keep_a_row_of_buttons(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        apply(
            &view,
            cx,
            ask_change(0, &[("Allow", false), ("Deny", false)]),
        );
        let first = bounds(cx, "chat-ask-0-option-1".into());
        let second = bounds(cx, "chat-ask-0-option-2".into());
        assert_eq!(first.top(), second.top());
        assert_eq!(first.size.height, px(30.0));
        assert_eq!(second.size.height, px(30.0));
        // label は今までどおりボタンの縦の真ん中に置く
        let label = bounds(cx, "chat-ask-0-option-1-label".into());
        assert_eq!(label.top() - first.top(), first.bottom() - label.bottom());
        // 文字を大きくすると、ボタンは label に合わせて伸びる
        let larger = Config {
            font_size: Config::default().font_size * 2.0,
            ..Config::default()
        };
        view.update_in(cx, |view, window, cx| {
            view.apply_config(&larger, window, cx)
        });
        cx.run_until_parked();
        let button = bounds(cx, "chat-ask-0-option-1".into());
        let label = bounds(cx, "chat-ask-0-option-1-label".into());
        assert!(button.top() <= label.top(), "{button:?} {label:?}");
        assert!(button.bottom() >= label.bottom(), "{button:?} {label:?}");
    }

    #[gpui::test]
    fn a_row_of_buttons_stays_inside_the_card_in_a_low_pane(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        cx.simulate_resize(size(px(320.0), px(480.0)));
        let mut ask = ask(&[("Allow", false)]);
        ask.input = Some("cargo test\n".repeat(40));
        apply(
            &view,
            cx,
            ChatChange::Ask {
                ask_id: 0,
                ask: ask.into(),
            },
        );
        // 説明の無い ask のカードは縮めない（中身が枠からはみ出さない）
        let card = bounds(cx, "chat-ask-0".into());
        let option = bounds(cx, "chat-ask-0-option-1".into());
        assert!(option.bottom() <= card.bottom(), "{option:?} {card:?}");
    }

    #[gpui::test]
    fn the_option_list_stops_growing_at_a_limit(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        let long = "a long description ".repeat(200);
        let options: Vec<_> = (1..=9).map(|_| ("x", false, Some(long.as_str()))).collect();
        apply(&view, cx, described_ask_change(0, &options));
        // 高いウィンドウでも、列は上限の高さで止まり、残りはスクロールで見る
        let limit = px(Config::default().font_size * ASK_OPTIONS_MAX_HEIGHT);
        let list = bounds(cx, "chat-ask-0-options".into());
        assert_eq!(list.size.height, limit);
        assert!(bounds(cx, "chat-ask-0-option-9".into()).bottom() > list.bottom());
    }

    #[gpui::test]
    fn long_option_lists_scroll_inside_the_card(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        cx.simulate_resize(size(px(320.0), px(480.0)));
        let long = "a long description ".repeat(20);
        let options: Vec<_> = (1..=9).map(|_| ("x", false, Some(long.as_str()))).collect();
        apply(&view, cx, described_ask_change(0, &options));
        // カードは入力欄を押し出さない
        let composer = bounds(cx, "chat-composer-disabled".into());
        let root = bounds(cx, "chat-view".into());
        assert!(composer.bottom() <= root.bottom(), "{composer:?} {root:?}");
        // はみ出た選択肢は列の中でスクロールして見る
        let list = bounds(cx, "chat-ask-0-options".into());
        assert!(bounds(cx, "chat-ask-0-option-9".into()).bottom() > list.bottom());
        scroll_at(cx, "chat-ask-0-options".into(), -10000.0);
        let ninth = bounds(cx, "chat-ask-0-option-9".into());
        assert!(ninth.bottom() <= list.bottom(), "{ninth:?} {list:?}");
        type_text(cx, "9");
        assert_eq!(*events.borrow(), [answer(0, 9, None)]);
    }

    #[gpui::test]
    fn a_hidden_message_option_is_scrolled_into_view(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        cx.simulate_resize(size(px(320.0), px(480.0)));
        // 9 番目は列より背が高い
        let long = "a long description ".repeat(40);
        let mut options: Vec<_> = (1..=9)
            .map(|_| ("x", false, Some("a description on two lines or so")))
            .collect();
        options[8] = ("x", true, Some(long.as_str()));
        apply(&view, cx, described_ask_change(0, &options));
        let list = bounds(cx, "chat-ask-0-options".into());
        let ninth = bounds(cx, "chat-ask-0-option-9".into());
        assert!(ninth.top() >= list.bottom());
        assert!(ninth.size.height > list.size.height, "{ninth:?} {list:?}");
        // メッセージを書く選択肢を数字キーで選ぶと、強調した枠の上端（label と番号）が列の
        // 上端に来るまでスクロールする。入力欄が伸びて列の位置が変わった分は次のフレームで
        // 合わせ直すが、テストのプラットフォームは次のフレームの callback を呼ばない。
        // 低いペインでは列の上端は動かないので、最初のフレームで合う
        type_text(cx, "9");
        assert!(drawn(cx, "chat-ask-0-message:9".into()));
        let ninth = bounds(cx, "chat-ask-0-option-9".into());
        let list = bounds(cx, "chat-ask-0-options".into());
        assert_eq!(ninth.top(), list.top());
    }

    #[gpui::test]
    fn a_new_ask_shows_its_options_from_the_top(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        cx.simulate_resize(size(px(320.0), px(480.0)));
        let long = "a long description ".repeat(20);
        let options: Vec<_> = (1..=9).map(|_| ("x", false, Some(long.as_str()))).collect();
        for id in 0..3 {
            apply(&view, cx, described_ask_change(id, &options));
        }
        let scroll_down = |cx: &mut VisualTestContext, id: u64| {
            let list = bounds(cx, format!("chat-ask-{id}-options"));
            scroll_at(cx, format!("chat-ask-{id}-options"), -10000.0);
            let first = bounds(cx, format!("chat-ask-{id}-option-1"));
            assert!(first.top() < list.top(), "{first:?} {list:?}");
        };
        let at_top = |cx: &mut VisualTestContext, id: u64| {
            let first = bounds(cx, format!("chat-ask-{id}-option-1"));
            let list = bounds(cx, format!("chat-ask-{id}-options"));
            assert_eq!(first.top(), list.top());
        };
        // 答えて替わったとき
        scroll_down(cx, 0);
        type_text(cx, "1");
        at_top(cx, 1);
        // 取り消して替わったとき
        scroll_down(cx, 1);
        apply(&view, cx, ChatChange::CancelAsk(1));
        at_top(cx, 2);
    }

    /// 6 種類のブロックをすべて含む body。
    const PLAN: &str = "# Plan\n\nSome **bold** text.\n\n- step one\n- step two\n\n\
                        > quoted\n\n```\ncargo test\n```\n\n---\n\nAfter the rule.";

    fn bodied_ask(body: &str, options: &[(&str, bool)]) -> Ask {
        Ask {
            body: Some(body.into()),
            ..ask(options)
        }
    }

    fn bodied_ask_change(ask_id: u64, body: &str, options: &[(&str, bool)]) -> ChatChange {
        ChatChange::Ask {
            ask_id,
            ask: bodied_ask(body, options).into(),
        }
    }

    /// 段落が `paragraphs` 個の body。
    fn long_body(paragraphs: usize) -> String {
        "A paragraph of the plan.\n\n".repeat(paragraphs)
    }

    #[gpui::test]
    fn ask_bodies_are_drawn_as_markdown(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        apply(&view, cx, bodied_ask_change(0, PLAN, &[("Approve", false)]));
        // タイトル → input → description → body → 選択肢 の順に並ぶ
        let title = bounds(cx, "chat-ask-0-title".into());
        let input = bounds(cx, "chat-ask-0-input".into());
        let description = bounds(cx, "chat-ask-0-description".into());
        let body = bounds(cx, "chat-ask-0-body".into());
        let option = bounds(cx, "chat-ask-0-option-1".into());
        assert!(title.bottom() <= input.top(), "{title:?} {input:?}");
        assert!(
            input.bottom() <= description.top(),
            "{input:?} {description:?}"
        );
        assert!(
            description.bottom() <= body.top(),
            "{description:?} {body:?}"
        );
        assert!(body.bottom() <= option.top(), "{body:?} {option:?}");
        let dark = ui_foreground();
        // assistant の項目と同じく描く（ブロックごとの見た目は共通の描画で担保する）。コードの
        // 上（見出し・段落・箇条書き・引用）と下（罫線・段落）にもブロックが描かれている
        let blocks = bounds(cx, format!("chat-ask-0-body-color:#{dark:06x}"));
        let code = bounds(cx, "chat-ask-0-body-code-1".into());
        assert!(blocks.top() < code.top(), "{blocks:?} {code:?}");
        assert!(code.bottom() < blocks.bottom(), "{blocks:?} {code:?}");
        // 文字はテーマの前景色で描く（run は文字色を焼き込むので、run に渡した土台の色を目印で
        // 確かめる）
        let light = Config {
            theme: crate::theme::builtin("kugutsu-light").unwrap().clone(),
            ..Config::default()
        };
        let foreground = light.theme.ui.foreground;
        assert_ne!(foreground, dark);
        view.update_in(cx, |view, window, cx| view.apply_config(&light, window, cx));
        assert!(rendered(
            cx,
            format!("chat-ask-0-body-color:#{foreground:06x}")
        ));
        // input も description も無く、body だけのリクエスト（計画の承認など）
        apply(
            &view,
            cx,
            ChatChange::Ask {
                ask_id: 1,
                ask: AskRequest::One(Ask {
                    input: None,
                    description: None,
                    ..bodied_ask("Only the plan", &[("Approve", false)])
                }),
            },
        );
        type_text(cx, "1");
        assert_eq!(*events.borrow(), [answer(0, 1, None)]);
        assert!(rendered(cx, "chat-ask-1-body".into()));
        assert!(!rendered(cx, "chat-ask-1-input".into()));
        assert!(!rendered(cx, "chat-ask-1-description".into()));
    }

    #[gpui::test]
    fn asks_without_a_body_draw_no_body(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        apply(&view, cx, ask_change(0, &[("Allow", false)]));
        assert!(!rendered(cx, "chat-ask-0-body".into()));
        let height = bounds(cx, "chat-ask-0".into()).size.height;
        // 空や空白だけの body は、body が無いのと同じ
        for (id, body) in [(1, ""), (2, "\n\n")] {
            apply(&view, cx, bodied_ask_change(id, body, &[("Allow", false)]));
            // 前のリクエストに答えて、このリクエストを出す
            type_text(cx, "1");
            assert!(!rendered(cx, format!("chat-ask-{id}-body")));
            assert_eq!(bounds(cx, format!("chat-ask-{id}")).size.height, height);
        }
    }

    #[gpui::test]
    fn ask_tool_and_input_are_drawn_only_when_given(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        let both = ask(&[("Allow", false)]);
        let asks = [
            both.clone(),
            Ask {
                input: None,
                ..both.clone()
            },
            Ask {
                tool: None,
                ..both.clone()
            },
            // 質問（AskUserQuestion など）のように、ツールもコマンドも無いリクエスト
            Ask {
                tool: None,
                input: None,
                ..both
            },
        ];
        let expected: Vec<_> = asks
            .iter()
            .map(|ask| (ask.tool.is_some(), ask.input.is_some()))
            .collect();
        for (ask_id, ask) in (0..).zip(asks) {
            apply(
                &view,
                cx,
                ChatChange::Ask {
                    ask_id,
                    ask: ask.into(),
                },
            );
        }
        for (id, (has_tool, has_input)) in (0..).zip(expected) {
            if id > 0 {
                // 前のリクエストに答えて、このリクエストを出す
                type_text(cx, "1");
            }
            assert!(
                rendered(cx, format!("chat-ask-{id}-title-text")),
                "ask {id}"
            );
            assert_eq!(
                rendered(cx, format!("chat-ask-{id}-tool:Bash")),
                has_tool,
                "ask {id}"
            );
            assert_eq!(
                rendered(cx, format!("chat-ask-{id}-input")),
                has_input,
                "ask {id}"
            );
        }
    }

    /// AskUserQuestion のような質問（header があり、ツールもコマンドも無い）。
    fn question(title: &str, header: Option<&str>) -> Ask {
        Ask {
            title: title.into(),
            header: header.map(Into::into),
            tool: None,
            input: None,
            description: None,
            ..ask(&[("OAuth", false), ("Token", false)])
        }
    }

    /// 1 行のままか（切り詰めると 0.5px ほど丸めが変わるので、1px 未満の差は許す）。
    fn same_height(a: gpui::Bounds<gpui::Pixels>, b: gpui::Bounds<gpui::Pixels>) -> bool {
        (a.size.height - b.size.height).abs() < px(1.0)
    }

    #[gpui::test]
    fn ask_cards_fit_headers_titles_and_tools(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        cx.simulate_resize(size(px(240.0), px(480.0)));
        let long_title = "Which way should we sign in ".repeat(10);
        let long_header = "x".repeat(200);
        // MCP のツールのような長い名前
        let long_tool = format!("mcp__server__{}", "y".repeat(100));
        let asks = [
            question("Auth?", Some("Auth method")),
            Ask {
                tool: Some("Bash".into()),
                ..question(&long_title, Some("Auth method"))
            },
            Ask {
                tool: Some(long_tool.clone()),
                ..question("Auth?", Some(&long_header))
            },
            question("Auth?", None),
        ];
        for (ask_id, ask) in (0..).zip(asks) {
            apply(
                &view,
                cx,
                ChatChange::Ask {
                    ask_id,
                    ask: ask.into(),
                },
            );
        }
        // header はタイトルの行の上に、行の左端にそろえてチップで描く
        let header = bounds(cx, "chat-ask-0-header:Auth method".into());
        let title_row = bounds(cx, "chat-ask-0-title".into());
        let title = bounds(cx, "chat-ask-0-title-text".into());
        assert!(
            header.bottom() <= title_row.top(),
            "{header:?} {title_row:?}"
        );
        assert_eq!(header.left(), title_row.left());
        // 長いタイトルは折り返してカードに収まり、tool はその右でカードの中に残る
        type_text(cx, "1");
        let card = bounds(cx, "chat-ask-1".into());
        let wrapped_title = bounds(cx, "chat-ask-1-title-text".into());
        let tool = bounds(cx, "chat-ask-1-tool:Bash".into());
        assert!(
            wrapped_title.size.height > title.size.height,
            "{wrapped_title:?} {title:?}"
        );
        assert!(
            wrapped_title.right() <= tool.left() && tool.right() <= card.right(),
            "{wrapped_title:?} {tool:?} {card:?}"
        );
        // 長い header と長い tool は 1 行に切り詰めてカードからはみ出さず、タイトルは潰れない
        // （1 行のときの高さは、ask 0 の header・タイトルと ask 1 の tool で比べる）
        type_text(cx, "1");
        let card = bounds(cx, "chat-ask-2".into());
        let clipped_header = bounds(cx, format!("chat-ask-2-header:{long_header}"));
        let clipped_tool = bounds(cx, format!("chat-ask-2-tool:{long_tool}"));
        let short_title = bounds(cx, "chat-ask-2-title-text".into());
        for (name, element) in [
            ("header", clipped_header),
            ("tool", clipped_tool),
            ("title", short_title),
        ] {
            assert!(
                element.right() <= card.right(),
                "{name} {element:?} {card:?}"
            );
        }
        assert!(short_title.right() <= clipped_tool.left());
        assert!(same_height(clipped_header, header), "{clipped_header:?}");
        assert!(same_height(clipped_tool, tool), "{clipped_tool:?}");
        assert!(same_height(short_title, title), "{short_title:?} {title:?}");
        // header が無ければチップを描かない（空のチップも描かない）
        type_text(cx, "1");
        assert!(rendered(cx, "chat-ask-3-title-text".into()));
        assert!(!rendered(cx, "chat-ask-3-header:Auth method".into()));
        assert!(!rendered(cx, "chat-ask-3-header:".into()));
    }

    #[gpui::test]
    fn an_empty_body_keeps_a_row_of_buttons_inside_the_card(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        cx.simulate_resize(size(px(320.0), px(480.0)));
        let mut ask = bodied_ask("", &[("Allow", false)]);
        ask.input = Some("cargo test\n".repeat(40));
        apply(
            &view,
            cx,
            ChatChange::Ask {
                ask_id: 0,
                ask: ask.into(),
            },
        );
        // body の無いカードと同じく縮めない
        let card = bounds(cx, "chat-ask-0".into());
        let option = bounds(cx, "chat-ask-0-option-1".into());
        assert!(option.bottom() <= card.bottom(), "{option:?} {card:?}");
    }

    #[gpui::test]
    fn a_long_body_stops_growing_at_a_limit(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        apply(
            &view,
            cx,
            bodied_ask_change(0, &long_body(100), &[("Allow", false)]),
        );
        // 高いウィンドウでも、body は上限の高さで止まり、残りはスクロールで見る
        assert_eq!(
            bounds(cx, "chat-ask-0-body".into()).size.height,
            body_limit()
        );
    }

    /// 既定の文字の大きさでの body の高さの上限。
    fn body_limit() -> Pixels {
        px(Config::default().font_size * ASK_BODY_MAX_HEIGHT)
    }

    /// 既定のテーマの前景色。
    fn ui_foreground() -> u32 {
        Config::default().theme.ui.foreground
    }

    /// 入力欄がビューの中にあるか（カードに押し出されていない）。
    fn assert_composer_inside(cx: &mut VisualTestContext) {
        let composer = bounds(cx, "chat-composer-disabled".into());
        let root = bounds(cx, "chat-view".into());
        assert!(composer.bottom() <= root.bottom(), "{composer:?} {root:?}");
    }

    #[gpui::test]
    fn a_long_body_shrinks_and_scrolls_inside_the_card(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        cx.simulate_resize(size(px(320.0), px(440.0)));
        let mut ask = bodied_ask(
            &format!("{}```\nthe end\n```", long_body(30)),
            &[("Allow", false), ("Deny", false)],
        );
        ask.input = Some("cargo test\n".repeat(4));
        apply(
            &view,
            cx,
            ChatChange::Ask {
                ask_id: 0,
                ask: ask.into(),
            },
        );
        // 低いペインでは body が縮み、横並びのボタンと入力欄は押し出されない
        let body = bounds(cx, "chat-ask-0-body".into());
        let limit = body_limit();
        assert!(
            px(0.0) < body.size.height && body.size.height < limit,
            "{body:?}"
        );
        let card = bounds(cx, "chat-ask-0".into());
        let option = bounds(cx, "chat-ask-0-option-2".into());
        let composer = bounds(cx, "chat-composer-disabled".into());
        assert!(option.bottom() <= card.bottom(), "{option:?} {card:?}");
        assert!(card.bottom() <= composer.top(), "{card:?} {composer:?}");
        assert_composer_inside(cx);
        // 末尾は body の中でスクロールして見る
        let end = bounds(cx, "chat-ask-0-body-code-1".into());
        assert!(end.top() >= body.bottom(), "{end:?} {body:?}");
        scroll_at(cx, "chat-ask-0-body".into(), -10000.0);
        let end = bounds(cx, "chat-ask-0-body-code-1".into());
        assert!(end.bottom() <= body.bottom(), "{end:?} {body:?}");
        click(cx, "chat-ask-0-option-2".into());
        assert_eq!(*events.borrow(), [answer(0, 2, None)]);
    }

    #[gpui::test]
    fn a_long_body_keeps_stacked_options_reachable(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        cx.simulate_resize(size(px(320.0), px(480.0)));
        let options: Vec<_> = (1..=9)
            .map(|_| ("x", false, Some("a description on two lines or so")))
            .collect();
        let ask = Ask {
            body: Some(long_body(30)),
            ..described_ask(&options)
        };
        apply(
            &view,
            cx,
            ChatChange::Ask {
                ask_id: 0,
                ask: ask.into(),
            },
        );
        assert_composer_inside(cx);
        // body と選択肢の列はどちらも縮んで見えたまま
        let body = bounds(cx, "chat-ask-0-body".into());
        let list = bounds(cx, "chat-ask-0-options".into());
        assert!(body.size.height > px(0.0), "{body:?}");
        assert!(list.size.height > px(0.0), "{list:?}");
        // 列の中でスクロールすれば、最後の選択肢にも届く
        scroll_at(cx, "chat-ask-0-options".into(), -10000.0);
        let ninth = bounds(cx, "chat-ask-0-option-9".into());
        assert!(
            list.top() <= ninth.top() && ninth.bottom() <= list.bottom(),
            "{ninth:?} {list:?}"
        );
        click(cx, "chat-ask-0-option-9".into());
        assert_eq!(*events.borrow(), [answer(0, 9, None)]);
    }

    #[gpui::test]
    fn a_long_body_keeps_the_submit_button_in_the_card(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        cx.simulate_resize(size(px(320.0), px(480.0)));
        let ask = Ask {
            multiple: true,
            ..bodied_ask(&long_body(30), &[("A", false), ("B", false)])
        };
        apply(
            &view,
            cx,
            ChatChange::Ask {
                ask_id: 0,
                ask: ask.into(),
            },
        );
        assert_composer_inside(cx);
        click(cx, "chat-ask-0-option-1".into());
        let card = bounds(cx, "chat-ask-0".into());
        let submit = bounds(cx, "chat-ask-0-submit:enabled".into());
        let composer = bounds(cx, "chat-composer-disabled".into());
        assert!(submit.bottom() <= card.bottom(), "{submit:?} {card:?}");
        assert!(card.bottom() <= composer.top(), "{card:?} {composer:?}");
        click(cx, "chat-ask-0-submit:enabled".into());
        assert_eq!(*events.borrow(), [answer_many(0, &[1], None)]);
    }

    /// 先頭がコードブロックの長い body（スクロールしたかを、先頭のコードの位置で見る）。
    fn code_first_body() -> String {
        format!("```\nfirst\n```\n\n{}", long_body(30))
    }

    /// body が先頭から出ているか（先頭のコードブロックの上端が body の上端にある）。
    fn body_at_top(cx: &mut VisualTestContext, ask: u64) -> bool {
        let first = bounds(cx, format!("chat-ask-{ask}-body-code-1"));
        let body = bounds(cx, format!("chat-ask-{ask}-body"));
        first.top() == body.top()
    }

    #[gpui::test]
    fn a_new_ask_shows_its_body_from_the_top(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        for id in 0..3 {
            apply(
                &view,
                cx,
                bodied_ask_change(id, &code_first_body(), &[("Allow", false)]),
            );
        }
        let scroll_down = |cx: &mut VisualTestContext, id: u64| {
            scroll_at(cx, format!("chat-ask-{id}-body"), -100.0);
            assert!(!body_at_top(cx, id));
        };
        // 答えて替わったとき
        scroll_down(cx, 0);
        type_text(cx, "1");
        assert!(body_at_top(cx, 1));
        // 取り消して替わったとき
        scroll_down(cx, 1);
        apply(&view, cx, ChatChange::CancelAsk(1));
        assert!(body_at_top(cx, 2));
    }

    /// 2 つのチャットビューのうち 1 つだけを描く（タブの切り替え相当）。
    struct Tabs {
        chats: [Entity<ChatView>; 2],
        shown: usize,
    }

    impl Render for Tabs {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.chats[self.shown].clone())
        }
    }

    #[gpui::test]
    fn body_scroll_survives_switching_views(cx: &mut TestAppContext) {
        let (tabs, cx) = cx.add_window_view(|window, cx| Tabs {
            chats: [
                cx.new(|cx| ChatView::new(&Config::default(), window, cx)),
                cx.new(|cx| ChatView::new(&Config::default(), window, cx)),
            ],
            shown: 0,
        });
        let chats = tabs.read_with(cx, |tabs, _| tabs.chats.clone());
        for chat in &chats {
            apply(
                chat,
                cx,
                bodied_ask_change(0, &code_first_body(), &[("Allow", false)]),
            );
        }
        let show = |cx: &mut VisualTestContext, index: usize| {
            tabs.update(cx, |tabs, cx| {
                tabs.shown = index;
                cx.notify();
            });
            cx.run_until_parked();
        };
        scroll_at(cx, "chat-ask-0-body".into(), -100.0);
        assert!(!body_at_top(cx, 0));
        // 別のビュー（同じ番号のリクエスト）を出す。こちらはスクロールしていない
        show(cx, 1);
        assert!(body_at_top(cx, 0));
        // 戻るとスクロールした位置のまま
        show(cx, 0);
        assert!(!body_at_top(cx, 0));
    }

    #[gpui::test]
    fn a_long_input_and_a_body_keep_the_composer_in_view(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        cx.simulate_resize(size(px(320.0), px(480.0)));
        // body が 0 まで縮んでも入らないカード。カードは縮み、入力欄は押し出されない（横並びの
        // ボタンは枠からはみ出し得る）。キーでは答えられる
        let mut ask = bodied_ask(&long_body(30), &[("Allow", false), ("Deny", false)]);
        ask.input = Some("cargo test\n".repeat(40));
        apply(
            &view,
            cx,
            ChatChange::Ask {
                ask_id: 0,
                ask: ask.into(),
            },
        );
        assert_eq!(bounds(cx, "chat-ask-0-body".into()).size.height, px(0.0));
        assert_composer_inside(cx);
        type_text(cx, "2");
        assert_eq!(*events.borrow(), [answer(0, 2, None)]);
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
        assert_composer_matches(&view, cx);
        // 数字は文字になる
        type_text(cx, "1 x");
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "1x"));
        // Esc で option 選びに戻る
        type_text(cx, "escape");
        assert!(!rendered(cx, "chat-ask-0-message:2".into()));
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
        assert!(events.borrow().is_empty());
        type_text(cx, "2 n o enter");
        assert_eq!(*events.borrow(), [answer(0, 2, Some("no"))]);
        // 空のメッセージは nil
        apply(&view, cx, ask_change(1, &[("Deny", true)]));
        type_text(cx, "1 enter");
        assert_eq!(events.borrow()[1], answer(1, 1, None));
        // 空白だけでも nil
        apply(&view, cx, ask_change(2, &[("Deny", true)]));
        type_text(cx, "1 space shift-enter enter");
        assert_eq!(events.borrow()[2], answer(2, 1, None));
        assert_composer_matches(&view, cx);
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
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
        assert_composer_matches(&view, cx);
        type_text(cx, "1");
        assert_eq!(*events.borrow(), [answer(1, 1, None)]);
        // メッセージ入力の途中で最後の ask を取り消すと、入力欄が使えるようになる
        apply(&view, cx, ask_change(2, &[("Deny", true)]));
        type_text(cx, "1 a");
        apply(&view, cx, ChatChange::CancelAsk(2));
        assert!(rendered(cx, "chat-composer-enabled".into()));
        type_text(cx, "o k");
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "ok"));
        // clear は ask を消さない
        apply(&view, cx, ask_change(3, &[("Allow", false)]));
        apply(&view, cx, ChatChange::Clear);
        assert!(rendered(cx, "chat-ask-3".into()));
        assert_eq!(events.borrow().len(), 1);
        // 待っている間の更新でも、退避した本文はそのまま
        view.read_with(cx, |view, _| assert_eq!(view.draft(), "ok"));
        assert_composer_matches(&view, cx);
    }

    #[gpui::test]
    fn a_draft_survives_a_message_answer(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        type_text(cx, "d r");
        apply(&view, cx, ask_change(0, &[("Deny", true)]));
        // メッセージを書いてやめても、下書きは戻る
        type_text(cx, "1 x escape");
        // 答えるのを待つ間、入力欄は空で、下書きは退避してある
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
        view.read_with(cx, |view, _| assert_eq!(view.draft(), "dr"));
        assert_composer_matches(&view, cx);
        type_text(cx, "1 y enter");
        assert_eq!(*events.borrow(), [answer(0, 1, Some("y"))]);
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "dr"));
        // 取り消されても戻る
        apply(&view, cx, ask_change(1, &[("Deny", true)]));
        type_text(cx, "1 z");
        apply(&view, cx, ChatChange::CancelAsk(1));
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "dr"));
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
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "dr"));
        assert!(rendered(cx, "chat-composer-text:dr".into()));
    }

    fn multiple_ask_change(ask_id: u64, options: &[(&str, bool)]) -> ChatChange {
        ChatChange::Ask {
            ask_id,
            ask: AskRequest::One(Ask {
                multiple: true,
                ..ask(options)
            }),
        }
    }

    /// 押し続けたときの OS のリピートで届くキー。
    fn held(cx: &mut VisualTestContext, key: &str) {
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held: true,
        });
        cx.run_until_parked();
    }

    fn answer_many(ask: u64, options: &[usize], message: Option<&str>) -> ChatEvent {
        ChatEvent::Answer {
            ask,
            choice: AskChoice::Many(options.to_vec()),
            message: message.map(Into::into),
        }
    }

    /// `view:ask` の `multiple` のリクエスト（チェックリスト）。
    mod multiple_asks {
        use super::*;

        /// ask `ask` の option `option` のチェックの目印。
        fn check(ask: u64, option: usize, checked: bool) -> String {
            let state = if checked { "checked" } else { "unchecked" };
            format!("chat-ask-{ask}-option-{option}:{state}")
        }

        /// ask `ask` の option のうち、チェックが付いているもの（1 から `count` まで）。
        fn checked(cx: &mut VisualTestContext, ask: u64, count: usize) -> Vec<usize> {
            (1..=count)
                .filter(|&option| {
                    let on = rendered(cx, check(ask, option, true));
                    // どちらか一方だけが描かれる
                    assert_ne!(on, rendered(cx, check(ask, option, false)), "{option}");
                    on
                })
                .collect()
        }

        fn submit_button(ask: u64, enabled: bool) -> String {
            let state = if enabled { "enabled" } else { "disabled" };
            format!("chat-ask-{ask}-submit:{state}")
        }

        const ABC: [(&str, bool); 3] = [("A", false), ("B", false), ("C", false)];
        const NONE: [usize; 0] = [];

        #[gpui::test]
        fn number_keys_toggle_options_and_enter_answers(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, multiple_ask_change(0, &ABC));
            apply(
                &view,
                cx,
                ask_change(1, &[("Allow", false), ("Deny", false)]),
            );
            assert!(rendered(cx, "chat-ask-0".into()));
            // questions の無いリクエストの確定ボタンは Submit
            assert!(rendered(cx, "chat-ask-0-submit-label:Submit".into()));
            assert!(rendered(cx, "chat-composer-disabled".into()));
            assert_eq!(
                placeholder(&view, cx),
                Some("Answer the request above to type".into())
            );
            assert_eq!(checked(cx, 0, 3), NONE);
            // 何もチェックしていない間、Enter は何もしない
            type_text(cx, "enter");
            assert!(events.borrow().is_empty());
            // 範囲外・0・修飾キー付きの数字と文字は無視する
            type_text(cx, "4 0 alt-1 a");
            assert_eq!(checked(cx, 0, 3), NONE);
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
            // 同じ数字をもう一度押すと外れ、全部外すと Enter はまた何もしない
            type_text(cx, "1 1 enter");
            assert!(events.borrow().is_empty());
            type_text(cx, "3 1 2 2");
            assert_eq!(checked(cx, 0, 3), [1, 3]);
            // 修飾キー付きの Enter では答えない
            type_text(cx, "shift-enter ctrl-enter alt-enter");
            assert!(events.borrow().is_empty());
            // 答えを待つ間の Esc は中断で、チェックは残る
            type_text(cx, "escape");
            assert_eq!(*events.borrow(), [ChatEvent::Interrupt]);
            assert_eq!(checked(cx, 0, 3), [1, 3]);
            assert_composer_matches(&view, cx);
            // 押した順ではなく option の順で答える
            type_text(cx, "enter");
            assert_eq!(events.borrow()[1], answer_many(0, &[1, 3], None));
            assert_composer_matches(&view, cx);
            // 次の 1 つだけ選ぶ ask は今までどおり: チェックも送信ボタンも無く、Enter では答えない
            assert!(!rendered(cx, "chat-ask-0".into()));
            assert!(rendered(cx, "chat-ask-1".into()));
            assert!(!rendered(cx, check(1, 1, false)));
            assert!(!rendered(cx, submit_button(1, false)));
            assert!(!rendered(cx, submit_button(1, true)));
            type_text(cx, "enter");
            assert_eq!(events.borrow().len(), 2);
            type_text(cx, "2");
            assert_eq!(events.borrow()[2], answer(1, 2, None));
            assert!(rendered(cx, "chat-composer-enabled".into()));
            assert_composer_matches(&view, cx);
        }

        #[gpui::test]
        fn the_ninth_option_is_toggled_with_nine(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            let options: Vec<_> = (1..=9).map(|_| ("x", false)).collect();
            apply(&view, cx, multiple_ask_change(0, &options));
            type_text(cx, "9 enter");
            assert_eq!(*events.borrow(), [answer_many(0, &[9], None)]);
        }

        #[gpui::test]
        fn held_keys_do_not_toggle_or_answer(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, multiple_ask_change(0, &ABC));
            // 押し続けてもチェックが行ったり来たりしない
            type_text(cx, "1");
            for _ in 0..3 {
                held(cx, "1");
                assert_eq!(checked(cx, 0, 3), [1]);
            }
            // Enter を押し続けても答えない（次のリクエストに続けて答えてしまわない）
            held(cx, "enter");
            assert!(events.borrow().is_empty());
            type_text(cx, "enter");
            assert_eq!(*events.borrow(), [answer_many(0, &[1], None)]);
            // メッセージを聞くことになった Enter を押し続けても、空のメッセージで答えない
            apply(&view, cx, multiple_ask_change(1, &[("Tell", true)]));
            type_text(cx, "1 enter");
            assert!(rendered(cx, "chat-ask-1-message:1".into()));
            held(cx, "enter");
            held(cx, "enter");
            assert_eq!(events.borrow().len(), 1);
            type_text(cx, "o k enter");
            assert_eq!(events.borrow()[1], answer_many(1, &[1], Some("ok")));
        }

        #[gpui::test]
        fn clicks_toggle_options_and_the_submit_button_answers(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, multiple_ask_change(0, &ABC));
            // 何もチェックしていない間は無効
            assert!(rendered(cx, submit_button(0, false)));
            click(cx, submit_button(0, false));
            assert!(events.borrow().is_empty());
            click(cx, "chat-ask-0-option-2".into());
            assert_eq!(checked(cx, 0, 3), [2]);
            assert!(rendered(cx, submit_button(0, true)));
            // 外すとまた無効
            click(cx, "chat-ask-0-option-2".into());
            assert_eq!(checked(cx, 0, 3), NONE);
            assert!(rendered(cx, submit_button(0, false)));
            click(cx, "chat-ask-0-option-3".into());
            click(cx, "chat-ask-0-option-1".into());
            click(cx, submit_button(0, true));
            assert_eq!(*events.borrow(), [answer_many(0, &[1, 3], None)]);
            assert!(rendered(cx, "chat-composer-enabled".into()));
            assert_composer_matches(&view, cx);
        }

        #[gpui::test]
        fn a_checklist_with_descriptions_keeps_the_submit_button_below_the_list(
            cx: &mut TestAppContext,
        ) {
            let (view, events, cx) = open_chat(cx);
            cx.simulate_resize(size(px(320.0), px(480.0)));
            let long = "a long description ".repeat(20);
            let options: Vec<_> = (1..=9).map(|_| ("x", false, Some(long.as_str()))).collect();
            apply(
                &view,
                cx,
                ChatChange::Ask {
                    ask_id: 0,
                    ask: AskRequest::One(Ask {
                        multiple: true,
                        ..described_ask(&options)
                    }),
                },
            );
            // 縦に並べた列でもチェックボックスを出し、数字キーで切り替える
            assert_eq!(checked(cx, 0, 9), NONE);
            type_text(cx, "2 9");
            assert_eq!(checked(cx, 0, 9), [2, 9]);
            // 送信ボタンはスクロールする列の外（下）にあり、列をスクロールしなくても見える
            let list = bounds(cx, "chat-ask-0-options".into());
            let submit = bounds(cx, submit_button(0, true));
            assert!(submit.top() >= list.bottom(), "{list:?} {submit:?}");
            let card = bounds(cx, "chat-ask-0".into());
            assert!(submit.bottom() <= card.bottom(), "{submit:?} {card:?}");
            click(cx, submit_button(0, true));
            assert_eq!(*events.borrow(), [answer_many(0, &[2, 9], None)]);
        }

        #[gpui::test]
        fn message_options_ask_for_a_message_on_submit(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            type_text(cx, "d r");
            apply(
                &view,
                cx,
                multiple_ask_change(0, &[("Allow", false), ("Tell", true), ("Other", true)]),
            );
            // message の option も他と一緒にチェックできる
            type_text(cx, "1 2 3");
            assert_eq!(checked(cx, 0, 3), [1, 2, 3]);
            assert!(events.borrow().is_empty());
            // 送ると、チェックした中で最初の message の option についてメッセージを聞く
            type_text(cx, "enter");
            assert!(events.borrow().is_empty());
            assert!(rendered(cx, "chat-ask-0-message:2".into()));
            assert_eq!(
                placeholder(&view, cx),
                Some("Write a message for this answer".into())
            );
            assert_composer_matches(&view, cx);
            // メッセージを書いている間、数字は文字になり、option と送信ボタンのクリックは効かない
            assert!(rendered(cx, submit_button(0, false)));
            type_text(cx, "1");
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "1"));
            click(cx, "chat-ask-0-option-1".into());
            click(cx, submit_button(0, false));
            assert_eq!(checked(cx, 0, 3), [1, 2, 3]);
            assert!(rendered(cx, "chat-ask-0-message:2".into()));
            assert!(events.borrow().is_empty());
            // Esc でチェックリストに戻る。書きかけは捨て、チェックは残す
            type_text(cx, "escape");
            assert!(events.borrow().is_empty());
            assert!(!rendered(cx, "chat-ask-0-message:2".into()));
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
            assert_eq!(checked(cx, 0, 3), [1, 2, 3]);
            assert!(rendered(cx, submit_button(0, true)));
            assert_composer_matches(&view, cx);
            // チェックを変えて送り直すと、残った message の option について聞く
            type_text(cx, "2 enter");
            assert!(rendered(cx, "chat-ask-0-message:3".into()));
            type_text(cx, "n o enter");
            assert_eq!(*events.borrow(), [answer_many(0, &[1, 3], Some("no"))]);
            // 退避した下書きが戻る
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "dr"));
            assert_composer_matches(&view, cx);
            // カードの送信ボタンでもメッセージを聞く
            apply(&view, cx, multiple_ask_change(1, &[("Tell", true)]));
            type_text(cx, "1");
            click(cx, submit_button(1, true));
            assert!(rendered(cx, "chat-ask-1-message:1".into()));
            assert_eq!(events.borrow().len(), 1);
            assert_composer_matches(&view, cx);
            // 空白だけのメッセージは nil。入力欄の送信ボタンでも答えられる
            type_text(cx, "space");
            click(cx, "chat-composer-send:enabled".into());
            assert_eq!(events.borrow()[1], answer_many(1, &[1], None));
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "dr"));
        }

        #[gpui::test]
        fn checks_belong_to_the_shown_ask(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, multiple_ask_change(0, &ABC));
            type_text(cx, "1");
            // 後ろの ask の追加・取り消しや、transcript の更新ではチェックは残る
            apply(&view, cx, ask_change(1, &[("Allow", false)]));
            apply(&view, cx, multiple_ask_change(2, &ABC));
            apply(&view, cx, ChatChange::CancelAsk(1));
            apply(&view, cx, ChatChange::Clear);
            apply(&view, cx, working("Bash", None));
            append(&view, cx, 0, assistant("streaming"));
            assert_eq!(checked(cx, 0, 3), [1]);
            // 表示中の ask を取り消すと、次の ask にチェックは引き継がない
            apply(&view, cx, ChatChange::CancelAsk(0));
            assert!(rendered(cx, "chat-ask-2".into()));
            assert_eq!(checked(cx, 2, 3), NONE);
            assert!(rendered(cx, submit_button(2, false)));
            type_text(cx, "enter");
            assert!(events.borrow().is_empty());
            type_text(cx, "2 enter");
            assert_eq!(*events.borrow(), [answer_many(2, &[2], None)]);
            // 答えた後の次の ask にもチェックは引き継がない
            apply(&view, cx, multiple_ask_change(3, &[("Tell", true)]));
            assert_eq!(checked(cx, 3, 1), NONE);
            // メッセージを書いている途中で取り消されると、入力欄が使えるようになる
            type_text(cx, "1 enter x");
            apply(&view, cx, ChatChange::CancelAsk(3));
            assert!(rendered(cx, "chat-composer-enabled".into()));
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
            assert_composer_matches(&view, cx);
            // 1 つだけ選ぶ ask でメッセージを書いている途中に取り消されても、次の ask は
            // チェックリストのまま
            apply(&view, cx, ask_change(4, &[("Deny", true)]));
            apply(&view, cx, multiple_ask_change(5, &[("Tell", true)]));
            type_text(cx, "1 x");
            apply(&view, cx, ChatChange::CancelAsk(4));
            assert!(!rendered(cx, "chat-ask-5-message:1".into()));
            assert_eq!(checked(cx, 5, 1), NONE);
            assert_composer_matches(&view, cx);
        }

        #[gpui::test]
        fn unchecking_the_message_options_answers_without_a_message(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            type_text(cx, "d r");
            apply(
                &view,
                cx,
                multiple_ask_change(0, &[("Allow", false), ("Tell", true)]),
            );
            type_text(cx, "1 2 enter");
            assert!(rendered(cx, "chat-ask-0-message:2".into()));
            // Esc で戻って message の option を外すと、メッセージを聞かずに答え、下書きが戻る
            type_text(cx, "escape 2 enter");
            assert_eq!(*events.borrow(), [answer_many(0, &[1], None)]);
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "dr"));
            assert_composer_matches(&view, cx);
        }

        #[gpui::test]
        fn a_detached_checklist_takes_no_keys(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, multiple_ask_change(0, &ABC));
            type_text(cx, "1");
            view.update(cx, |view, cx| view.detach(cx));
            cx.run_until_parked();
            assert!(!rendered(cx, "chat-ask-0".into()));
            type_text(cx, "2 enter");
            assert!(events.borrow().is_empty());
            assert_composer_matches(&view, cx);
        }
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
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
        assert!(events.borrow().is_empty());
        assert_composer_matches(&view, cx);
        assert_eq!(placeholder(&view, cx), Some("Detached after reload".into()));
    }

    /// 入力欄が出している案内（出していなければ `None`）。
    fn placeholder(view: &Entity<ChatView>, cx: &mut VisualTestContext) -> Option<String> {
        let composer = composer_entity(view, cx);
        composer.read_with(cx, |composer, _| {
            composer
                .shows_placeholder()
                .then(|| composer.placeholder().to_string())
        })
    }

    #[gpui::test]
    fn updates_while_typing_keep_the_text_and_the_preedit(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        type_text(cx, "d r");
        set_preedit(&view, cx, "に");
        // 状態の変わらない更新（ストリーミングなど）では、書きかけも変換中の文字も消さない
        append(&view, cx, 0, assistant("streaming"));
        apply(&view, cx, working("Bash", None));
        apply(&view, cx, ChatChange::Clear);
        assert!(composing(&view, cx));
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "drに"));
        assert_composer_matches(&view, cx);
    }

    #[gpui::test]
    fn updates_while_writing_a_message_keep_it(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        type_text(cx, "d r");
        apply(&view, cx, ask_change(0, &[("Deny", true)]));
        assert_eq!(
            placeholder(&view, cx),
            Some("Answer the request above to type".into())
        );
        type_text(cx, "1");
        assert_eq!(
            placeholder(&view, cx),
            Some("Write a message for this answer".into())
        );
        type_text(cx, "x");
        // 後ろに次のリクエストが積まれても、作業中の表示が変わっても、書きかけのまま
        apply(&view, cx, ask_change(1, &[("Allow", false)]));
        apply(&view, cx, working("Bash", None));
        apply(&view, cx, ChatChange::Clear);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.composer(cx), "x");
            assert_eq!(view.draft(), "dr");
        });
        assert_composer_matches(&view, cx);
    }

    /// 入力欄（ComposerView）の Entity。
    fn composer_entity(
        view: &Entity<ChatView>,
        cx: &mut VisualTestContext,
    ) -> Entity<ComposerView> {
        view.read_with(cx, |view, _| view.composer.clone())
    }

    /// 入力欄に IME の変換中の文字を入れる。
    fn set_preedit(view: &Entity<ChatView>, cx: &mut VisualTestContext, text: &str) {
        let composer = composer_entity(view, cx);
        composer.update_in(cx, |composer, window, cx| {
            composer.replace_and_mark_text_in_range(None, text, None, window, cx)
        });
        cx.run_until_parked();
    }

    fn composing(view: &Entity<ChatView>, cx: &mut VisualTestContext) -> bool {
        let composer = composer_entity(view, cx);
        composer.read_with(cx, |composer, _| composer.is_composing())
    }

    /// 入力欄（書き込めるか・案内）が、チャットビューの今の状態から決まるものと合っているか
    /// （状態を変えた後に `sync_composer` を呼び忘れていないか）。
    fn assert_composer_matches(view: &Entity<ChatView>, cx: &mut VisualTestContext) {
        view.read_with(cx, |view, cx| {
            let mode = view.current_composer_mode();
            assert_eq!(view.composer_mode, mode);
            let composer = view.composer.read(cx);
            assert_eq!(composer.enabled(), mode.enabled());
            assert_eq!(composer.placeholder(), mode.placeholder());
        });
    }

    #[gpui::test]
    fn the_composer_takes_multi_line_editing(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        assert_composer_matches(&view, cx);
        type_text(cx, "a b shift-enter c d up x");
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "abx\ncd"));
        type_text(cx, "secondary-a backspace o k enter");
        assert_eq!(
            *events.borrow(),
            [ChatEvent::Submit {
                text: "ok".into(),
                attachments: vec![]
            }]
        );
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
    }

    #[gpui::test]
    fn escape_while_composing_does_not_interrupt(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        set_preedit(&view, cx, "に");
        type_text(cx, "escape enter");
        assert!(events.borrow().is_empty());
        assert!(composing(&view, cx));
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "に"));
    }

    #[gpui::test]
    fn an_ask_arriving_while_composing_discards_the_preedit(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        type_text(cx, "d r");
        set_preedit(&view, cx, "に");
        assert!(composing(&view, cx));
        apply(&view, cx, ask_change(0, &[("Allow", false)]));
        assert!(!composing(&view, cx));
        assert_composer_matches(&view, cx);
        // 待つ間は入力欄が空で、数字キーで答えられる
        let composer = composer_entity(&view, cx);
        assert_eq!(
            composer.read_with(cx, |composer, _| composer.text().to_string()),
            ""
        );
        // 退避した本文に変換中の文字は混ざらない
        view.read_with(cx, |view, _| assert_eq!(view.draft(), "dr"));
        type_text(cx, "1");
        assert_eq!(*events.borrow(), [answer(0, 1, None)]);
        // 下書きは変換中の文字を含まずに戻る
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "dr"));
        assert_composer_matches(&view, cx);
        type_text(cx, "escape");
        assert_eq!(events.borrow()[1], ChatEvent::Interrupt);
    }

    #[gpui::test]
    fn a_cancelled_ask_while_composing_a_message_restores_the_draft(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        type_text(cx, "d r");
        apply(&view, cx, ask_change(0, &[("Deny", true)]));
        type_text(cx, "1 x");
        set_preedit(&view, cx, "に");
        assert!(composing(&view, cx));
        apply(&view, cx, ChatChange::CancelAsk(0));
        assert!(!composing(&view, cx));
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "dr"));
        assert_composer_matches(&view, cx);
    }

    #[gpui::test]
    fn detaching_while_composing_disables_the_composer(cx: &mut TestAppContext) {
        let (view, events, cx) = open_chat(cx);
        type_text(cx, "d r");
        set_preedit(&view, cx, "に");
        assert!(composing(&view, cx));
        view.update(cx, |view, cx| view.detach(cx));
        cx.run_until_parked();
        assert!(!composing(&view, cx));
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
        assert_composer_matches(&view, cx);
        type_text(cx, "a enter");
        assert!(events.borrow().is_empty());
        view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
    }

    #[gpui::test]
    fn a_long_draft_is_hidden_while_asking_and_comes_back_scrolled(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        let one_line = cx.debug_bounds("composer-text").unwrap().size.height;
        for _ in 0..12 {
            type_text(cx, "a b shift-enter");
        }
        // 13 行（末尾の空行を含む）のうち 8 行分で止まる
        let full = cx.debug_bounds("composer-text").unwrap().size.height;
        assert_eq!(full, one_line * 8.0);
        // 待つ間は入力欄が空になり、1 行の高さに戻る
        apply(&view, cx, ask_change(0, &[("Allow", false)]));
        assert_eq!(
            cx.debug_bounds("composer-text").unwrap().size.height,
            one_line
        );
        // 答えると下書きが戻り、末尾のカーソルが見える位置までスクロールする
        type_text(cx, "1");
        assert_eq!(cx.debug_bounds("composer-text").unwrap().size.height, full);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.composer(cx), "ab\n".repeat(12));
            // 一番下（隠れている 5 行分）までスクロールしている
            assert_eq!(view.composer.read(cx).scroll_top(), one_line * 5.0);
        });
    }

    #[gpui::test]
    fn a_larger_font_size_makes_the_composer_taller(cx: &mut TestAppContext) {
        let (view, _events, cx) = open_chat(cx);
        let before = cx.debug_bounds("composer-text").unwrap().size.height;
        let larger = Config {
            font_size: Config::default().font_size * 2.0,
            ..Config::default()
        };
        view.update_in(cx, |view, window, cx| {
            view.apply_config(&larger, window, cx)
        });
        cx.run_until_parked();
        let after = cx.debug_bounds("composer-text").unwrap().size.height;
        assert!(after > before * 1.9, "{before:?} -> {after:?}");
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

    /// 入力ハンドラに文字を入れる（IME の確定と同じ経路）。
    fn input(cx: &mut VisualTestContext, text: &str) {
        cx.simulate_input(text);
        cx.run_until_parked();
    }

    fn composer(view: &Entity<ChatView>, cx: &mut VisualTestContext) -> String {
        view.read_with(cx, |view, cx| view.composer(cx))
    }

    mod completion {
        use super::*;

        fn completions(
            view: &Entity<ChatView>,
            cx: &mut VisualTestContext,
            trigger: Trigger,
            labels: &[&str],
        ) {
            let items = labels.iter().map(|&label| label.into()).collect();
            apply(view, cx, ChatChange::Completions { trigger, items });
        }

        /// コマンドの候補を渡したチャットビュー。
        fn open_with_commands(
            cx: &mut TestAppContext,
        ) -> (Entity<ChatView>, Events, &mut VisualTestContext) {
            let (view, events, cx) = open_chat(cx);
            completions(&view, cx, Trigger::Command, &["compact", "review"]);
            (view, events, cx)
        }

        #[gpui::test]
        fn the_popup_shows_the_candidates_and_the_selection(cx: &mut TestAppContext) {
            let (_view, _, cx) = open_with_commands(cx);
            assert!(!rendered(cx, "chat-completions".into()));
            input(cx, "/");
            assert!(drawn(cx, "chat-completions".into()));
            assert!(drawn(cx, "chat-completion-row:0:compact".into()));
            assert!(drawn(cx, "chat-completion-row:1:review".into()));
            assert!(drawn(cx, "chat-completion-selected:0".into()));
            type_text(cx, "down");
            assert!(rendered(cx, "chat-completion-selected:1".into()));
            assert!(!rendered(cx, "chat-completion-selected:0".into()));
        }

        #[gpui::test]
        fn escape_closes_the_popup_without_interrupting(cx: &mut TestAppContext) {
            let (_view, events, cx) = open_with_commands(cx);
            input(cx, "/");
            type_text(cx, "escape");
            assert!(events.borrow().is_empty());
            assert!(!rendered(cx, "chat-completions".into()));
            type_text(cx, "escape");
            assert_eq!(*events.borrow(), [ChatEvent::Interrupt]);
        }

        #[gpui::test]
        fn enter_inserts_the_candidate_without_submitting(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_commands(cx);
            input(cx, "/co");
            type_text(cx, "enter");
            assert_eq!(composer(&view, cx), "/compact ");
            assert!(events.borrow().is_empty());
            type_text(cx, "enter");
            assert_eq!(
                *events.borrow(),
                [ChatEvent::Submit {
                    text: "/compact ".into(),
                    attachments: vec![]
                }]
            );
        }

        #[gpui::test]
        fn the_hint_changes_while_the_popup_is_open(cx: &mut TestAppContext) {
            let (_view, _, cx) = open_with_commands(cx);
            assert!(drawn(cx, "chat-composer-hint:normal".into()));
            input(cx, "/");
            assert!(rendered(cx, "chat-composer-hint:completion".into()));
            assert!(!rendered(cx, "chat-composer-hint:normal".into()));
            type_text(cx, "escape");
            assert!(rendered(cx, "chat-composer-hint:normal".into()));
        }

        #[gpui::test]
        fn clicking_a_row_attaches_it_and_keeps_typing(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            let names: Vec<String> = (0..10).map(|i| format!("f{i}")).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            completions(&view, cx, Trigger::File, &names);
            input(cx, "@");
            // 表示の先頭をずらしてから、見えている行をクリックする（ずれていなければ行 8 は描かれず、
            // click が見つけられずに落ちる）
            for _ in 0..9 {
                type_text(cx, "down");
            }
            click(cx, "chat-completion-row:8:f8".into());
            assert_eq!(composer(&view, cx), "");
            assert!(rendered(cx, "chat-composer-chip-1:f8".into()));
            input(cx, "x");
            assert_eq!(composer(&view, cx), "x");
        }

        #[gpui::test]
        fn picking_a_file_with_keys_attaches_it(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            completions(&view, cx, Trigger::File, &["src/main.rs", "src/lib.rs"]);
            input(cx, "see @ma");
            assert!(rendered(cx, "chat-composer-hint:attach".into()));
            type_text(cx, "enter");
            assert_eq!(composer(&view, cx), "see ");
            assert!(rendered(cx, "chat-composer-chip-1:src/main.rs".into()));
            assert!(rendered(cx, "chat-composer-hint:normal".into()));
            // 同じファイルをもう一度選ぶと、語は消えるがチップは 1 つのまま
            input(cx, "@ma");
            type_text(cx, "tab");
            assert_eq!(composer(&view, cx), "see ");
            assert!(rendered(cx, "chat-composer-chip-1:src/main.rs".into()));
            assert!(!rendered(cx, "chat-composer-chip-2:src/main.rs".into()));
            // value は label そのまま
            type_text(cx, "enter");
            assert_eq!(
                *events.borrow(),
                [ChatEvent::Submit {
                    text: "see ".into(),
                    attachments: vec![Attachment {
                        label: "src/main.rs".into(),
                        value: "src/main.rs".into(),
                    }],
                }]
            );
        }

        #[gpui::test]
        fn the_popup_sits_on_the_composer_without_moving_the_transcript(cx: &mut TestAppContext) {
            let (_view, _, cx) = open_with_commands(cx);
            let transcript = bounds(cx, "chat-transcript".into());
            input(cx, "/");
            let popup = bounds(cx, "chat-completions".into());
            let frame = bounds(cx, "chat-composer-enabled".into());
            assert_eq!(bounds(cx, "chat-transcript".into()), transcript);
            // absolute の子が枠の border の内側を基準にしても 1px の差に収まる
            assert!(
                (popup.bottom() - frame.top()).abs() <= px(1.0),
                "{popup:?} {frame:?}"
            );
            assert!((popup.size.width - frame.size.width).abs() <= px(2.0));
            assert!((popup.left() - frame.left()).abs() <= px(1.0));
        }

        #[gpui::test]
        fn the_popup_takes_clicks_over_the_transcript(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            for id in 0..12 {
                append(&view, cx, id, tool(Some("output")));
            }
            completions(&view, cx, Trigger::Command, &["a", "b", "c", "d", "e", "f"]);
            input(cx, "/");
            // ポップアップの行の下にある tool 行を探す
            let mut covered = None;
            'rows: for (index, label) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
                let row = bounds(cx, format!("chat-completion-row:{index}:{label}"));
                for id in 0..12 {
                    if let Some(tool) = cx.debug_bounds(selector(format!("chat-item-{id}-tool")))
                        && tool.contains(&row.center())
                    {
                        covered = Some((index, *label, id));
                        break 'rows;
                    }
                }
            }
            let (index, label, id) = covered.expect("a row covers a tool row");
            click(cx, format!("chat-completion-row:{index}:{label}"));
            assert_eq!(composer(&view, cx), format!("/{label} "));
            assert!(!rendered(cx, format!("chat-item-{id}-output:1")));
            assert!(events.borrow().is_empty());
        }

        #[gpui::test]
        fn the_wheel_over_the_popup_does_not_scroll_the_transcript(cx: &mut TestAppContext) {
            let (view, _, cx) = open_with_commands(cx);
            overflow(&view, cx, 30);
            input(cx, "/");
            let popup = bounds(cx, "chat-completions".into());
            assert!(bounds(cx, "chat-transcript".into()).contains(&popup.center()));
            cx.simulate_event(ScrollWheelEvent {
                position: popup.center(),
                delta: ScrollDelta::Pixels(point(px(0.0), px(400.0))),
                ..Default::default()
            });
            cx.run_until_parked();
            assert!(following(&view, cx));
        }

        #[gpui::test]
        fn a_request_hides_the_popup_and_the_draft_comes_back_closed(cx: &mut TestAppContext) {
            let (view, _, cx) = open_with_commands(cx);
            input(cx, "/co");
            apply(&view, cx, ask_change(0, &[("Allow", false)]));
            assert!(!rendered(cx, "chat-completions".into()));
            type_text(cx, "1");
            assert_eq!(composer(&view, cx), "/co");
            assert!(!rendered(cx, "chat-completions".into()));
            // 語の外へ出て戻ると出る
            type_text(cx, "home end");
            assert!(rendered(cx, "chat-completions".into()));
        }

        #[gpui::test]
        fn a_message_for_a_request_has_no_popup(cx: &mut TestAppContext) {
            let (view, _, cx) = open_with_commands(cx);
            apply(&view, cx, ask_change(0, &[("Deny", true)]));
            type_text(cx, "1");
            input(cx, "/");
            assert!(!rendered(cx, "chat-completions".into()));
            // 候補を変えても、書きかけのメッセージは消えない
            completions(&view, cx, Trigger::Command, &["compact"]);
            assert!(rendered(cx, "chat-ask-0-message:1".into()));
            assert_eq!(composer(&view, cx), "/");
        }

        #[gpui::test]
        fn detaching_hides_the_popup(cx: &mut TestAppContext) {
            let (view, _, cx) = open_with_commands(cx);
            input(cx, "/");
            view.update(cx, |view, cx| view.detach(cx));
            cx.run_until_parked();
            assert!(!rendered(cx, "chat-completions".into()));
        }

        #[gpui::test]
        fn removing_the_candidates_hides_the_popup(cx: &mut TestAppContext) {
            let (view, _, cx) = open_with_commands(cx);
            input(cx, "/");
            completions(&view, cx, Trigger::Command, &[]);
            assert!(!rendered(cx, "chat-completions".into()));
        }
    }

    mod attachments {
        use super::*;

        fn attachment(label: &str, value: &str) -> Attachment {
            Attachment {
                label: label.into(),
                value: value.into(),
            }
        }

        fn attach(view: &Entity<ChatView>, cx: &mut VisualTestContext, label: &str, value: &str) {
            apply(view, cx, ChatChange::Attach(attachment(label, value)));
        }

        fn chip(index: usize, label: &str) -> String {
            format!("chat-composer-chip-{index}:{label}")
        }

        #[gpui::test]
        fn chips_sit_above_the_text_inside_the_frame(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            input(cx, "hi");
            let text = "chat-composer-text:hi".to_string();
            let text_before = bounds(cx, text.clone());
            let frame_before = bounds(cx, "chat-composer-enabled".into());
            attach(&view, cx, "main.rs", "src/main.rs");
            let chip = bounds(cx, chip(1, "main.rs"));
            let frame = bounds(cx, "chat-composer-enabled".into());
            let text_after = bounds(cx, text);
            assert!(chip.bottom() <= text_after.top());
            assert!(frame.top() <= chip.top());
            assert!(frame.left() <= chip.left() && chip.right() <= frame.right());
            // 枠は上へ伸び、本文（と IME の候補窓）の位置は動かない（チップの行の高さが端数のとき、
            // レイアウトの丸めで 1px 未満ずれることはある）
            let near = |a: Pixels, b: Pixels| (a - b).abs() < px(1.0);
            assert!(near(text_after.bottom(), text_before.bottom()));
            assert!(near(frame.bottom(), frame_before.bottom()));
            assert!(frame.top() < frame_before.top());
            assert!(drawn(cx, "chat-composer-chip-1-remove".into()));
        }

        #[gpui::test]
        fn no_chip_row_without_chips(cx: &mut TestAppContext) {
            let (_view, _, cx) = open_chat(cx);
            assert!(!rendered(cx, "chat-composer-chips".into()));
        }

        #[gpui::test]
        fn chips_with_the_same_value_are_not_repeated(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            attach(&view, cx, "a", "x");
            // 同じ value なら先のチップが残る
            attach(&view, cx, "b", "x");
            assert!(rendered(cx, chip(1, "a")));
            assert!(!rendered(cx, chip(2, "b")));
            assert!(!rendered(cx, chip(1, "b")));
            // label が同じでも value が違えば別のチップ
            attach(&view, cx, "a", "y");
            assert!(rendered(cx, chip(2, "a")));
        }

        #[gpui::test]
        fn clearing_the_transcript_keeps_the_chips(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            attach(&view, cx, "a", "a");
            apply(&view, cx, ChatChange::Clear);
            assert!(rendered(cx, chip(1, "a")));
        }

        #[gpui::test]
        fn submitting_sends_and_clears_the_chips(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            attach(&view, cx, "b.rs", "src/b.rs");
            attach(&view, cx, "a.rs", "src/a.rs");
            input(cx, "hi");
            type_text(cx, "enter");
            assert_eq!(
                *events.borrow(),
                [ChatEvent::Submit {
                    text: "hi".into(),
                    attachments: vec![
                        attachment("b.rs", "src/b.rs"),
                        attachment("a.rs", "src/a.rs"),
                    ],
                }]
            );
            assert!(!rendered(cx, chip(1, "b.rs")));
            assert!(!rendered(cx, "chat-composer-chips".into()));
            // チップだけでも送る（本文が空白だけならそのまま）
            attach(&view, cx, "a.rs", "src/a.rs");
            input(cx, "  ");
            type_text(cx, "enter");
            assert_eq!(
                events.borrow()[1],
                ChatEvent::Submit {
                    text: "  ".into(),
                    attachments: vec![attachment("a.rs", "src/a.rs")],
                }
            );
            // 本文が空白だけでチップも無ければ送らない
            type_text(cx, "shift-enter enter");
            assert_eq!(events.borrow().len(), 2);
            assert_eq!(composer(&view, cx), "\n");
        }

        #[gpui::test]
        fn the_close_button_removes_one_chip(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            for label in ["a", "b", "c"] {
                attach(&view, cx, label, label);
            }
            click(cx, "chat-composer-chip-2-remove".into());
            assert!(rendered(cx, chip(1, "a")));
            assert!(rendered(cx, chip(2, "c")));
            assert!(!rendered(cx, chip(3, "c")));
            assert!(!rendered(cx, chip(2, "b")));
            // フォーカスは入力欄のまま
            input(cx, "x");
            assert_eq!(composer(&view, cx), "x");
        }

        #[gpui::test]
        fn the_close_button_works_without_focus(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            attach(&view, cx, "a", "a");
            cx.update(|window, _| window.blur());
            cx.run_until_parked();
            click(cx, "chat-composer-chip-1-remove".into());
            assert!(!rendered(cx, chip(1, "a")));
        }

        #[gpui::test]
        fn chips_wait_while_a_request_is_answered(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            attach(&view, cx, "a", "a");
            apply(
                &view,
                cx,
                ask_change(0, &[("Allow", false), ("Deny", true)]),
            );
            assert!(!rendered(cx, chip(1, "a")));
            // 待つ間に足したチップも、答えた後に出る
            attach(&view, cx, "b", "b");
            assert!(!rendered(cx, chip(2, "b")));
            type_text(cx, "1");
            assert!(rendered(cx, chip(1, "a")));
            assert!(rendered(cx, chip(2, "b")));
            // メッセージを書く間も隠れ、答えにチップは付かない
            apply(&view, cx, ask_change(1, &[("Deny", true)]));
            type_text(cx, "1");
            assert!(!rendered(cx, chip(1, "a")));
            input(cx, "why");
            type_text(cx, "enter");
            assert_eq!(events.borrow().last(), Some(&answer(1, 1, Some("why"))));
            assert!(rendered(cx, chip(1, "a")));
            // 取り消されても戻る
            apply(&view, cx, ask_change(2, &[("Allow", false)]));
            assert!(!rendered(cx, chip(1, "a")));
            apply(&view, cx, ChatChange::CancelAsk(2));
            assert!(rendered(cx, chip(1, "a")));
            assert!(
                !events
                    .borrow()
                    .iter()
                    .any(|event| matches!(event, ChatEvent::Submit { .. }))
            );
        }

        #[gpui::test]
        fn the_draft_and_the_chips_come_back_together(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            input(cx, "hi");
            attach(&view, cx, "a", "src/a");
            apply(&view, cx, ask_change(0, &[("Allow", false)]));
            assert_eq!(composer(&view, cx), "");
            assert!(!rendered(cx, chip(1, "a")));
            type_text(cx, "1");
            assert_eq!(composer(&view, cx), "hi");
            assert!(rendered(cx, chip(1, "a")));
            type_text(cx, "enter");
            assert_eq!(
                events.borrow().last(),
                Some(&ChatEvent::Submit {
                    text: "hi".into(),
                    attachments: vec![attachment("a", "src/a")],
                })
            );
        }

        #[gpui::test]
        fn removing_goes_by_value(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            for label in ["a", "b", "c"] {
                attach(&view, cx, label, label);
            }
            // 描き直す前に同じ × のクリックが 2 回届いても、外れるのはそのチップだけ
            view.update(cx, |view, cx| {
                view.remove_attachment("b", cx);
                view.remove_attachment("b", cx);
            });
            cx.run_until_parked();
            assert!(rendered(cx, chip(1, "a")));
            assert!(rendered(cx, chip(2, "c")));
            assert!(!rendered(cx, chip(3, "c")));
        }

        #[gpui::test]
        fn the_close_button_removes_its_own_value(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            // label が同じでも、× はそのチップの value で外す
            attach(&view, cx, "a", "x");
            attach(&view, cx, "a", "y");
            click(cx, "chat-composer-chip-2-remove".into());
            type_text(cx, "enter");
            assert_eq!(
                *events.borrow(),
                [ChatEvent::Submit {
                    text: "".into(),
                    attachments: vec![attachment("a", "x")],
                }]
            );
        }

        #[gpui::test]
        fn detaching_drops_the_chips(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            attach(&view, cx, "a", "a");
            view.update(cx, |view, cx| view.detach(cx));
            cx.run_until_parked();
            assert!(!rendered(cx, chip(1, "a")));
            // 切り離した後は元の状態に戻らず、描画では「隠れた」と「捨てた」を区別できないので中を見る
            assert!(view.read_with(cx, |view, _| view.attachments.is_empty()));
            // 切り離した後に届いたチップも持たない
            attach(&view, cx, "b", "b");
            assert!(view.read_with(cx, |view, _| view.attachments.is_empty()));
        }

        #[gpui::test]
        fn attaching_keeps_the_preedit(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            input(cx, "ab");
            set_preedit(&view, cx, "か");
            attach(&view, cx, "a", "a");
            assert!(composing(&view, cx));
            assert_eq!(composer(&view, cx), "abか");
        }

        #[gpui::test]
        fn attaching_keeps_the_popup_selection(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            apply(
                &view,
                cx,
                ChatChange::Completions {
                    trigger: Trigger::File,
                    items: vec!["x".into(), "y".into()],
                },
            );
            input(cx, "@");
            type_text(cx, "down");
            attach(&view, cx, "a", "a");
            assert!(rendered(cx, "chat-completion-selected:1".into()));
            assert_eq!(composer(&view, cx), "@");
        }

        #[gpui::test]
        fn long_labels_stay_inside_the_frame(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            let label = "x".repeat(400);
            attach(&view, cx, &label, "long");
            let chip = bounds(cx, chip(1, &label));
            let frame = bounds(cx, "chat-composer-enabled".into());
            assert!(chip.right() <= frame.right());
            assert!(drawn(cx, "chat-composer-chip-1-remove".into()));
            let remove = bounds(cx, "chat-composer-chip-1-remove".into());
            assert!(remove.right() <= frame.right());
        }
    }

    /// コントロールの行（ドロップダウンと送信/停止ボタン）。
    mod controls {
        use super::*;
        use crate::chat::{Dropdown, DropdownOption};

        fn dropdown(id: &str, options: &[&str], selected: usize) -> Dropdown {
            Dropdown {
                id: id.into(),
                options: options
                    .iter()
                    .map(|&label| DropdownOption {
                        value: label.to_lowercase(),
                        label: label.into(),
                    })
                    .collect(),
                selected,
                key: None,
                cycle_key: None,
            }
        }

        fn mode_and_model() -> Vec<Dropdown> {
            vec![
                dropdown("mode", &["Default", "Plan", "Auto"], 0),
                dropdown("model", &["Opus", "Sonnet"], 0),
            ]
        }

        fn set_dropdowns(
            view: &Entity<ChatView>,
            cx: &mut VisualTestContext,
            dropdowns: Vec<Dropdown>,
        ) {
            apply(view, cx, ChatChange::Dropdowns(dropdowns));
        }

        /// mode と model のドロップダウンを渡したチャットビュー。
        fn open_with_dropdowns(
            cx: &mut TestAppContext,
        ) -> (Entity<ChatView>, Events, &mut VisualTestContext) {
            let (view, events, cx) = open_chat(cx);
            set_dropdowns(&view, cx, mode_and_model());
            (view, events, cx)
        }

        fn button(index: usize, label: &str) -> String {
            format!("chat-dropdown-{index}:{label}")
        }

        fn menu(id: &str) -> String {
            format!("chat-dropdown-menu:{id}")
        }

        fn option(index: usize, label: &str) -> String {
            format!("chat-dropdown-option-{index}:{label}")
        }

        fn select(dropdown: &str, value: &str) -> ChatEvent {
            ChatEvent::Select {
                dropdown: dropdown.into(),
                value: value.into(),
            }
        }

        fn submit(text: &str) -> ChatEvent {
            ChatEvent::Submit {
                text: text.into(),
                attachments: vec![],
            }
        }

        const FRAME: &str = "chat-composer-enabled";
        const SEND: &str = "chat-composer-send:enabled";
        const SEND_DISABLED: &str = "chat-composer-send:disabled";
        const STOP: &str = "chat-composer-stop";

        fn activate(cx: &mut VisualTestContext) {
            // 非アクティブなウィンドウではフォーカスの変化が通知されない
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
        }

        #[gpui::test]
        fn dropdowns_show_the_selected_label(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            assert!(!rendered(cx, button(1, "Default")));
            let frame_before = bounds(cx, FRAME.into());
            let transcript_before = bounds(cx, "chat-transcript".into());
            set_dropdowns(&view, cx, mode_and_model());
            let mode = bounds(cx, button(1, "Default"));
            let model = bounds(cx, button(2, "Opus"));
            let frame = bounds(cx, FRAME.into());
            let text = bounds(cx, "composer-text".into());
            // 本文の下に、mode・model の順に並ぶ
            assert!(mode.right() <= model.left());
            assert!(text.bottom() <= mode.top());
            assert!(frame.contains(&mode.center()) && frame.contains(&model.center()));
            // 行の高さはドロップダウンの有無で変わらない
            assert_eq!(frame, frame_before);
            assert_eq!(bounds(cx, "chat-transcript".into()), transcript_before);
            // 置き換えると選び直した label が出て、空なら消える
            set_dropdowns(&view, cx, vec![dropdown("mode", &["Default", "Plan"], 1)]);
            assert!(rendered(cx, button(1, "Plan")));
            assert!(!rendered(cx, button(2, "Opus")));
            set_dropdowns(&view, cx, vec![]);
            assert!(!rendered(cx, button(1, "Plan")));
        }

        #[gpui::test]
        fn picking_an_option_reports_it(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_dropdowns(cx);
            let frame_before = bounds(cx, FRAME.into());
            let transcript_before = bounds(cx, "chat-transcript".into());
            assert!(drawn(cx, "chat-composer-hint:normal".into()));
            click(cx, button(1, "Default"));
            let menu_bounds = bounds(cx, menu("mode"));
            let mode = bounds(cx, button(1, "Default"));
            // ボタンの上に開き、枠も transcript も動かない
            assert!(menu_bounds.bottom() <= mode.top() + px(1.0));
            assert!(menu_bounds.size.width >= mode.size.width);
            assert_eq!(bounds(cx, FRAME.into()), frame_before);
            assert_eq!(bounds(cx, "chat-transcript".into()), transcript_before);
            assert!(drawn(cx, option(1, "Default")));
            assert!(drawn(cx, option(3, "Auto")));
            assert!(drawn(cx, "chat-dropdown-selected:1".into()));
            assert!(rendered(cx, "chat-composer-hint:dropdown".into()));
            click(cx, option(2, "Plan"));
            assert_eq!(*events.borrow(), [select("mode", "plan")]);
            assert!(!rendered(cx, menu("mode")));
            assert!(rendered(cx, button(1, "Plan")));
            assert!(rendered(cx, "chat-composer-hint:normal".into()));
            // 選ばれているものを選ぶと閉じるだけ
            click(cx, button(1, "Plan"));
            assert!(rendered(cx, "chat-dropdown-selected:2".into()));
            click(cx, option(2, "Plan"));
            assert_eq!(events.borrow().len(), 1);
            assert!(!rendered(cx, menu("mode")));
            // フォーカスは入力欄のまま
            input(cx, "x");
            assert_eq!(composer(&view, cx), "x");
        }

        #[gpui::test]
        fn options_can_be_picked_without_focus(cx: &mut TestAppContext) {
            let (_view, events, cx) = open_with_dropdowns(cx);
            cx.update(|window, _| window.blur());
            cx.run_until_parked();
            click(cx, button(2, "Opus"));
            click(cx, option(2, "Sonnet"));
            assert_eq!(*events.borrow(), [select("model", "sonnet")]);
        }

        #[gpui::test]
        fn the_send_button_works_without_focus(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            input(cx, "hi");
            cx.update(|window, _| window.blur());
            cx.run_until_parked();
            let focus =
                composer_entity(&view, cx).read_with(cx, |composer, cx| composer.focus_handle(cx));
            assert!(!cx.update(|window, _| focus.is_focused(window)));
            click(cx, SEND.into());
            assert_eq!(*events.borrow(), [submit("hi")]);
        }

        #[gpui::test]
        fn the_wheel_over_the_menu_does_not_scroll_the_transcript(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            overflow(&view, cx, 30);
            let labels = ["A", "B", "C", "D", "E", "F", "G", "H"];
            set_dropdowns(&view, cx, vec![dropdown("mode", &labels, 0)]);
            click(cx, button(1, "A"));
            let menu = bounds(cx, menu("mode"));
            assert!(bounds(cx, "chat-transcript".into()).contains(&menu.center()));
            cx.simulate_event(ScrollWheelEvent {
                position: menu.center(),
                delta: ScrollDelta::Pixels(point(px(0.0), px(400.0))),
                ..Default::default()
            });
            cx.run_until_parked();
            assert!(following(&view, cx));
        }

        #[gpui::test]
        fn the_menu_takes_clicks_over_the_transcript(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            for id in 0..12 {
                append(&view, cx, id, tool(Some("output")));
            }
            let labels = ["A", "B", "C", "D", "E", "F"];
            set_dropdowns(&view, cx, vec![dropdown("mode", &labels, 0)]);
            click(cx, button(1, "A"));
            let mut covered = None;
            'rows: for (index, label) in labels.iter().enumerate().skip(1) {
                let row = bounds(cx, option(index + 1, label));
                for id in 0..12 {
                    if let Some(tool) = cx.debug_bounds(selector(format!("chat-item-{id}-tool")))
                        && tool.contains(&row.center())
                    {
                        covered = Some((index + 1, *label, id));
                        break 'rows;
                    }
                }
            }
            let (index, label, id) = covered.expect("an option covers a tool row");
            click(cx, option(index, label));
            assert_eq!(*events.borrow(), [select("mode", &label.to_lowercase())]);
            assert!(!rendered(cx, format!("chat-item-{id}-output:1")));
        }

        #[gpui::test]
        fn long_menus_scroll(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            let labels = numbered("o", 20);
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            set_dropdowns(&view, cx, vec![dropdown("model", &labels[..2], 0)]);
            click(cx, button(1, "o0"));
            let row = bounds(cx, option(1, "o0")).size.height;
            set_dropdowns(&view, cx, vec![dropdown("model", &labels, 0)]);
            // 開いたまま置き換えると、8 行分の高さで止まる
            let height = bounds(cx, menu("model")).size.height;
            assert!(height < row * 9.0, "{height:?} {row:?}");
            assert!(height >= row * 8.0, "{height:?} {row:?}");
        }

        #[gpui::test]
        fn the_menu_closes_on_clicks_and_keys(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_dropdowns(cx);
            // もう一度押すと閉じる
            click(cx, button(1, "Default"));
            click(cx, button(1, "Default"));
            assert!(!rendered(cx, menu("mode")));
            // 別のボタンを押すとそちらだけ開く
            click(cx, button(1, "Default"));
            click(cx, button(2, "Opus"));
            assert!(!rendered(cx, menu("mode")));
            assert!(rendered(cx, menu("model")));
            // 外のクリックで閉じる
            click(cx, "chat-transcript".into());
            assert!(!rendered(cx, menu("model")));
            // Esc は閉じるだけで中断しない
            click(cx, button(1, "Default"));
            type_text(cx, "escape");
            assert!(!rendered(cx, menu("mode")));
            assert!(events.borrow().is_empty());
            type_text(cx, "escape");
            assert_eq!(*events.borrow(), [ChatEvent::Interrupt]);
            // 文字のキーは閉じたうえで入力欄に入る
            click(cx, button(1, "Default"));
            type_text(cx, "a");
            assert!(!rendered(cx, menu("mode")));
            assert_eq!(composer(&view, cx), "a");
        }

        #[gpui::test]
        fn the_menu_closes_when_its_dropdown_goes_away(cx: &mut TestAppContext) {
            let (view, _, cx) = open_with_dropdowns(cx);
            // 置き換えで id が残れば開いたまま、消えれば閉じる
            click(cx, button(1, "Default"));
            set_dropdowns(&view, cx, mode_and_model());
            assert!(rendered(cx, menu("mode")));
            set_dropdowns(&view, cx, vec![dropdown("model", &["Opus"], 0)]);
            assert!(!rendered(cx, menu("mode")));
            set_dropdowns(&view, cx, mode_and_model());
            assert!(!rendered(cx, menu("mode")));
        }

        #[gpui::test]
        fn the_menu_closes_when_the_focus_leaves(cx: &mut TestAppContext) {
            let (_view, _, cx) = open_with_dropdowns(cx);
            activate(cx);
            click(cx, button(1, "Default"));
            cx.update(|window, _| window.blur());
            cx.run_until_parked();
            assert!(!rendered(cx, menu("mode")));
        }

        #[gpui::test]
        fn the_menu_closes_when_the_window_is_deactivated(cx: &mut TestAppContext) {
            let (_view, _, cx) = open_with_dropdowns(cx);
            activate(cx);
            click(cx, button(1, "Default"));
            cx.deactivate_window();
            cx.run_until_parked();
            assert!(!rendered(cx, menu("mode")));
        }

        /// 入力欄（ComposerView）に届いたキー。
        fn composer_keys(view: &Entity<ChatView>, cx: &mut VisualTestContext) -> Vec<String> {
            let composer = composer_entity(view, cx);
            composer.read_with(cx, |composer, _| composer.received_keys().to_vec())
        }

        #[gpui::test]
        fn escape_while_composing_goes_to_the_ime(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_dropdowns(cx);
            set_preedit(&view, cx, "に");
            click(cx, button(1, "Default"));
            // クリックで確定しない入力（gpui の既定）なら、変換中のまま
            assert!(composing(&view, cx));
            type_text(cx, "escape");
            // メニューは閉じ、Esc は IME（入力欄）へ届いて中断しない
            assert!(!rendered(cx, menu("mode")));
            assert_eq!(composer_keys(&view, cx), ["escape"]);
            assert!(events.borrow().is_empty());
            assert!(composing(&view, cx));
            assert_eq!(composer(&view, cx), "に");
            // 変換中でなければ、メニューを閉じる Esc は入力欄に届かない
            let composer_view = composer_entity(&view, cx);
            composer_view.update_in(cx, |composer, window, cx| composer.unmark_text(window, cx));
            click(cx, button(1, "Default"));
            type_text(cx, "escape");
            assert_eq!(composer_keys(&view, cx), ["escape"]);
        }

        #[gpui::test]
        fn stale_clicks_do_not_open_a_removed_dropdown(cx: &mut TestAppContext) {
            let (view, _, cx) = open_with_dropdowns(cx);
            // 描き直す前にドロップダウンが消えたあとの、古いボタンのクリック
            set_dropdowns(&view, cx, vec![dropdown("model", &["Opus"], 0)]);
            view.update(cx, |view, cx| view.toggle_dropdown("mode", cx));
            cx.run_until_parked();
            assert!(!rendered(cx, menu("mode")));
            assert!(rendered(cx, "chat-composer-hint:normal".into()));
        }

        #[gpui::test]
        fn the_button_acts_only_as_it_was_drawn(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            input(cx, "hi");
            // 停止ボタンを押している間に作業が終わっても、離したときに送らない
            view.update(cx, |view, cx| view.send_or_stop(true, cx));
            cx.run_until_parked();
            // 送信ボタンを押している間に作業が始まっても、離したときに中断しない
            apply(&view, cx, working("Bash", None));
            view.update(cx, |view, cx| view.send_or_stop(false, cx));
            cx.run_until_parked();
            assert!(events.borrow().is_empty());
            assert_eq!(composer(&view, cx), "hi");
        }

        #[gpui::test]
        fn a_menu_hides_the_completion_popup_until_it_closes(cx: &mut TestAppContext) {
            let (view, _, cx) = open_with_dropdowns(cx);
            apply(
                &view,
                cx,
                ChatChange::Completions {
                    trigger: Trigger::Command,
                    items: vec!["compact".into(), "review".into()],
                },
            );
            input(cx, "/co");
            assert!(drawn(cx, "chat-completions".into()));
            click(cx, button(1, "Default"));
            assert!(!rendered(cx, "chat-completions".into()));
            // 閉じると同じ語の補完が戻り、続けて打っても出る
            type_text(cx, "escape");
            assert!(rendered(cx, "chat-completions".into()));
            click(cx, button(1, "Default"));
            input(cx, "m");
            assert!(!rendered(cx, menu("mode")));
            assert!(rendered(cx, "chat-completion-row:0:compact".into()));
            assert_eq!(composer(&view, cx), "/com");
            // 見えていない補完を Tab で入れない（メニューを閉じるだけ）
            click(cx, button(1, "Default"));
            type_text(cx, "tab");
            assert!(!rendered(cx, menu("mode")));
            assert_eq!(composer(&view, cx), "/com");
            assert!(rendered(cx, "chat-completions".into()));
        }

        #[gpui::test]
        fn dropdowns_work_while_a_request_waits(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_dropdowns(cx);
            apply(
                &view,
                cx,
                ask_change(0, &[("Allow", false), ("Deny", true)]),
            );
            click(cx, button(1, "Default"));
            click(cx, option(3, "Auto"));
            assert_eq!(*events.borrow(), [select("mode", "auto")]);
            // Esc は閉じるだけで中断しない
            click(cx, button(1, "Auto"));
            type_text(cx, "escape");
            assert!(!rendered(cx, menu("mode")));
            assert_eq!(events.borrow().len(), 1);
            // 開いているときの数字キーは、閉じたうえでリクエストの option を選ぶ
            click(cx, button(1, "Auto"));
            type_text(cx, "2");
            assert!(!rendered(cx, menu("mode")));
            assert!(rendered(cx, "chat-ask-0-message:2".into()));
            // メッセージを書いているときの Esc も閉じるだけで、メッセージはやめない
            click(cx, button(1, "Auto"));
            type_text(cx, "escape");
            assert!(!rendered(cx, menu("mode")));
            assert!(rendered(cx, "chat-ask-0-message:2".into()));
            assert_eq!(events.borrow().len(), 1);
        }

        #[gpui::test]
        fn the_send_button_sends_like_enter(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            // 空白だけでチップも無ければ無効
            assert!(drawn(cx, SEND_DISABLED.into()));
            input(cx, "  ");
            assert!(rendered(cx, SEND_DISABLED.into()));
            click(cx, SEND_DISABLED.into());
            assert!(events.borrow().is_empty());
            input(cx, "hi");
            assert!(rendered(cx, SEND.into()));
            click(cx, SEND.into());
            assert_eq!(*events.borrow(), [submit("  hi")]);
            assert_eq!(composer(&view, cx), "");
            // フォーカスは入力欄のまま
            input(cx, "x");
            assert_eq!(composer(&view, cx), "x");
            // チップだけでも送れる
            type_text(cx, "backspace");
            apply(
                &view,
                cx,
                ChatChange::Attach(Attachment {
                    label: "a".into(),
                    value: "a".into(),
                }),
            );
            click(cx, SEND.into());
            assert_eq!(
                events.borrow()[1],
                ChatEvent::Submit {
                    text: "".into(),
                    attachments: vec![Attachment {
                        label: "a".into(),
                        value: "a".into(),
                    }],
                }
            );
            // 補完が開いていても、候補を入れずに送る
            apply(
                &view,
                cx,
                ChatChange::Completions {
                    trigger: Trigger::Command,
                    items: vec!["compact".into()],
                },
            );
            input(cx, "/co");
            assert!(drawn(cx, "chat-completions".into()));
            click(cx, SEND.into());
            assert_eq!(events.borrow()[2], submit("/co"));
        }

        #[gpui::test]
        fn the_send_button_answers_with_a_message(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            input(cx, "draft");
            apply(&view, cx, ask_change(0, &[("Deny", true)]));
            // 待つ間は無効
            assert!(rendered(cx, SEND_DISABLED.into()));
            click(cx, SEND_DISABLED.into());
            assert!(events.borrow().is_empty());
            // メッセージは空でも答えられる
            type_text(cx, "1");
            assert!(rendered(cx, SEND.into()));
            click(cx, SEND.into());
            assert_eq!(*events.borrow(), [answer(0, 1, None)]);
            assert_eq!(composer(&view, cx), "draft");
        }

        #[gpui::test]
        fn enter_in_an_open_menu_does_not_answer_a_checklist(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_dropdowns(cx);
            apply(&view, cx, multiple_ask_change(0, &[("A", false)]));
            type_text(cx, "1");
            click(cx, button(1, "Default"));
            assert!(rendered(cx, menu("mode")));
            // メニューの Enter はメニューの選択
            type_text(cx, "down enter");
            assert_eq!(*events.borrow(), [select("mode", "plan")]);
            assert!(rendered(cx, "chat-ask-0".into()));
            // 閉じた後の Enter で答える
            type_text(cx, "enter");
            assert_eq!(events.borrow()[1], answer_many(0, &[1], None));
        }

        #[gpui::test]
        fn the_send_button_waits_for_the_preedit(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            set_preedit(&view, cx, "にほん");
            assert!(rendered(cx, SEND_DISABLED.into()));
            click(cx, SEND_DISABLED.into());
            assert!(events.borrow().is_empty());
            assert_eq!(composer(&view, cx), "にほん");
            // 確定すると送れる
            let composer_view = composer_entity(&view, cx);
            composer_view.update_in(cx, |composer, window, cx| composer.unmark_text(window, cx));
            cx.run_until_parked();
            assert!(rendered(cx, SEND.into()));
            click(cx, SEND.into());
            assert_eq!(*events.borrow(), [submit("にほん")]);
        }

        #[gpui::test]
        fn the_button_stops_while_working(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_dropdowns(cx);
            let frame = bounds(cx, FRAME.into()).size.height;
            input(cx, "next");
            apply(
                &view,
                cx,
                ChatChange::Attach(Attachment {
                    label: "a".into(),
                    value: "a".into(),
                }),
            );
            let frame_with_chip = bounds(cx, FRAME.into()).size.height;
            apply(&view, cx, working("Bash", None));
            assert!(rendered(cx, STOP.into()));
            assert!(!rendered(cx, SEND.into()));
            // 行の高さは変わらない
            assert!(frame_with_chip > frame);
            assert_eq!(bounds(cx, FRAME.into()).size.height, frame_with_chip);
            click(cx, STOP.into());
            assert_eq!(*events.borrow(), [ChatEvent::Interrupt]);
            // 書きかけとチップは残る
            assert_eq!(composer(&view, cx), "next");
            assert!(rendered(cx, "chat-composer-chip-1:a".into()));
            // リクエスト待ちでもメッセージを書いていても中断する
            apply(&view, cx, ask_change(0, &[("Deny", true)]));
            click(cx, STOP.into());
            type_text(cx, "1");
            click(cx, STOP.into());
            assert_eq!(
                *events.borrow(),
                [
                    ChatEvent::Interrupt,
                    ChatEvent::Interrupt,
                    ChatEvent::Interrupt
                ]
            );
            assert!(rendered(cx, "chat-ask-0-message:1".into()));
            apply(&view, cx, ChatChange::Working(None));
            assert!(rendered(cx, SEND.into()));
            assert!(!rendered(cx, STOP.into()));
        }

        #[gpui::test]
        fn narrow_panes_keep_the_button(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            let long = "x".repeat(200);
            set_dropdowns(
                &view,
                cx,
                vec![
                    dropdown("mode", &[long.as_str()], 0),
                    dropdown("model", &[long.as_str()], 0),
                ],
            );
            input(cx, "hi");
            let full = bounds(cx, SEND.into()).size;
            cx.simulate_resize(size(px(320.0), px(480.0)));
            cx.run_until_parked();
            let frame = bounds(cx, FRAME.into());
            let send = bounds(cx, SEND.into());
            assert!(frame.left() <= send.left() && send.right() <= frame.right());
            // ボタンは縮まない
            assert_eq!(send.size, full);
            // ドロップダウンは縮んでボタンに重ならない
            for index in [1, 2] {
                let button = bounds(cx, button(index, &long));
                assert!(button.right() <= send.left(), "{button:?} {send:?}");
            }
        }

        #[gpui::test]
        fn detach_drops_the_dropdowns(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_dropdowns(cx);
            click(cx, button(1, "Default"));
            view.update(cx, |view, cx| view.detach(cx));
            cx.run_until_parked();
            assert!(!rendered(cx, menu("mode")));
            assert!(!rendered(cx, button(1, "Default")));
            assert!(rendered(cx, SEND_DISABLED.into()));
            // 切り離した後に届いたドロップダウンも持たない
            set_dropdowns(&view, cx, mode_and_model());
            assert!(!rendered(cx, button(1, "Default")));
            assert!(events.borrow().is_empty());
        }

        #[gpui::test]
        fn stale_picks_are_ignored(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_dropdowns(cx);
            // 描き直す前に選択肢が入れ替わったあとの、古いクリック
            set_dropdowns(&view, cx, vec![dropdown("mode", &["Default"], 0)]);
            view.update(cx, |view, cx| {
                view.select("mode", "plan", cx);
                view.select("gone", "x", cx);
            });
            cx.run_until_parked();
            assert!(events.borrow().is_empty());
            assert!(rendered(cx, button(1, "Default")));
        }

        /// `prefix` に 0 からの番号を付けた `count` 個の名前（例: `numbered("o", 2)` は "o0", "o1"）。
        fn numbered(prefix: &str, count: usize) -> Vec<String> {
            (0..count).map(|i| format!("{prefix}{i}")).collect()
        }

        /// `key`・`cycle_key` を付けたドロップダウン。
        fn keyed(dropdown: Dropdown, key: Option<&str>, cycle_key: Option<&str>) -> Dropdown {
            Dropdown {
                key: key.map(Into::into),
                cycle_key: cycle_key.map(Into::into),
                ..dropdown
            }
        }

        /// mode（alt-m で開き shift-tab で切り替える）と model（alt-p で開く）。
        fn keyed_mode_and_model() -> Vec<Dropdown> {
            vec![
                keyed(
                    dropdown("mode", &["Default", "Plan", "Auto"], 0),
                    Some("alt-m"),
                    Some("shift-tab"),
                ),
                keyed(
                    dropdown("model", &["Opus", "Sonnet"], 0),
                    Some("alt-p"),
                    None,
                ),
            ]
        }

        fn open_with_keyed_dropdowns(
            cx: &mut TestAppContext,
        ) -> (Entity<ChatView>, Events, &mut VisualTestContext) {
            let (view, events, cx) = open_chat(cx);
            set_dropdowns(&view, cx, keyed_mode_and_model());
            (view, events, cx)
        }

        fn highlighted(number: usize) -> String {
            format!("chat-dropdown-highlighted:{number}")
        }

        #[gpui::test]
        fn a_key_opens_the_menu_and_arrows_pick(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_keyed_dropdowns(cx);
            // 下書きがあっても、メニューの Enter では送らない
            input(cx, "hi");
            let keys_before = composer_keys(&view, cx).len();
            type_text(cx, "alt-m");
            assert!(rendered(cx, menu("mode")));
            // 選ばれている行がハイライトされている
            assert!(rendered(cx, highlighted(1)));
            assert!(rendered(cx, "chat-composer-hint:dropdown".into()));
            // もう一度押すと閉じる
            type_text(cx, "alt-m");
            assert!(!rendered(cx, menu("mode")));
            // 別のドロップダウンのキーで切り替わる
            type_text(cx, "alt-m alt-p");
            assert!(!rendered(cx, menu("mode")));
            assert!(rendered(cx, menu("model")));
            type_text(cx, "alt-p");
            // ↑↓ でハイライトが動き、端で回り込む
            type_text(cx, "alt-m down");
            assert!(rendered(cx, highlighted(2)));
            type_text(cx, "down down");
            assert!(rendered(cx, highlighted(1)));
            type_text(cx, "up");
            assert!(rendered(cx, highlighted(3)));
            assert!(rendered(cx, "chat-dropdown-selected:1".into()));
            // Enter で選ぶ
            type_text(cx, "enter");
            assert_eq!(*events.borrow(), [select("mode", "auto")]);
            assert!(!rendered(cx, menu("mode")));
            assert!(rendered(cx, button(1, "Auto")));
            // 選ばれているものの Enter は閉じるだけ
            type_text(cx, "alt-m enter");
            assert!(!rendered(cx, menu("mode")));
            assert_eq!(events.borrow().len(), 1);
            assert_eq!(composer(&view, cx), "hi");
            // ここまでのキーは入力欄に届かない
            assert_eq!(composer_keys(&view, cx).len(), keys_before);
            // ほかのキー（修飾キー付きの矢印も）は閉じたうえで入力欄へ
            type_text(cx, "alt-m left");
            assert!(!rendered(cx, menu("mode")));
            type_text(cx, "alt-m shift-down");
            assert!(!rendered(cx, menu("mode")));
            assert_eq!(
                composer_keys(&view, cx)[keys_before..],
                ["left", "shift-down"]
            );
            assert_eq!(events.borrow().len(), 1);
        }

        #[gpui::test]
        fn keys_match_without_the_typed_character(cx: &mut TestAppContext) {
            // macOS では option+m に "µ" が付いて届く
            let (_view, _, cx) = open_with_keyed_dropdowns(cx);
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: gpui::Keystroke {
                    modifiers: Modifiers {
                        alt: true,
                        ..Modifiers::none()
                    },
                    key: "m".into(),
                    key_char: Some("µ".into()),
                },
                is_held: false,
            });
            cx.run_until_parked();
            assert!(rendered(cx, menu("mode")));
        }

        #[gpui::test]
        fn the_highlight_follows_replaced_options(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_keyed_dropdowns(cx);
            let mode = |labels: &[&str], selected: usize| {
                keyed(dropdown("mode", labels, selected), Some("alt-m"), None)
            };
            type_text(cx, "alt-m down");
            assert!(rendered(cx, highlighted(2)));
            // 並べ替えても同じ value の行がハイライトのまま
            set_dropdowns(&view, cx, vec![mode(&["Plan", "Default", "Auto"], 1)]);
            assert!(rendered(cx, highlighted(1)));
            type_text(cx, "enter");
            assert_eq!(*events.borrow(), [select("mode", "plan")]);
            // ハイライトの value が消えたら、選ばれている行に戻る
            type_text(cx, "alt-m down");
            assert!(rendered(cx, highlighted(2)));
            set_dropdowns(&view, cx, vec![mode(&["Auto", "Plan"], 0)]);
            assert!(rendered(cx, highlighted(1)));
            type_text(cx, "enter");
            assert_eq!(events.borrow().len(), 1);
        }

        #[gpui::test]
        fn the_cycle_key_selects_the_next_option(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_keyed_dropdowns(cx);
            type_text(cx, "shift-tab");
            assert!(rendered(cx, button(1, "Plan")));
            type_text(cx, "shift-tab shift-tab");
            assert_eq!(
                *events.borrow(),
                [
                    select("mode", "plan"),
                    select("mode", "auto"),
                    select("mode", "default")
                ]
            );
            // キーは入力欄に届かない
            assert!(composer_keys(&view, cx).is_empty());
            // 開いているメニューは閉じる
            type_text(cx, "alt-p shift-tab");
            assert!(!rendered(cx, menu("model")));
            assert!(rendered(cx, button(1, "Plan")));
            // option が 1 つなら何もしない
            set_dropdowns(
                &view,
                cx,
                vec![keyed(
                    dropdown("mode", &["Default"], 0),
                    None,
                    Some("shift-tab"),
                )],
            );
            type_text(cx, "shift-tab");
            assert_eq!(events.borrow().len(), 4);
        }

        #[gpui::test]
        fn dropdown_keys_work_while_a_request_waits(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_keyed_dropdowns(cx);
            apply(
                &view,
                cx,
                ask_change(0, &[("Allow", false), ("Deny", true)]),
            );
            // メニューの ↓・Enter はリクエストに届かない
            type_text(cx, "alt-m down enter");
            assert_eq!(*events.borrow(), [select("mode", "plan")]);
            type_text(cx, "shift-tab");
            assert_eq!(events.borrow().len(), 2);
            // 閉じた後の数字キーはリクエストに効く
            type_text(cx, "2");
            assert!(rendered(cx, "chat-ask-0-message:2".into()));
        }

        #[gpui::test]
        fn question_keys_come_before_dropdown_keys(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_keyed_dropdowns(cx);
            let questions = |ask_id| ChatChange::Ask {
                ask_id,
                ask: AskRequest::Questions(vec![
                    ask(&[("A", false), ("Tell", true)]),
                    ask(&[("A", false)]),
                ]),
            };
            let current = |cx: &mut VisualTestContext, number: usize| {
                rendered(cx, format!("chat-ask-0-tab-{number}:current"))
            };
            apply(&view, cx, questions(0));
            // 答えを待つ間、shift-tab は cycle_key のドロップダウンより先に question を戻す
            type_text(cx, "right");
            assert!(current(cx, 2));
            type_text(cx, "shift-tab");
            assert!(current(cx, 1));
            assert!(events.borrow().is_empty());
            // 重ならないキーのドロップダウンは効く
            type_text(cx, "alt-m down enter");
            assert_eq!(*events.borrow(), [select("mode", "plan")]);
            // メニューが開いている間、Tab と → はメニューを閉じるだけ
            type_text(cx, "alt-m tab");
            assert!(!rendered(cx, menu("mode")));
            type_text(cx, "alt-m right");
            assert!(!rendered(cx, menu("mode")));
            assert!(current(cx, 1));
            // メッセージを書いている間は、今までどおりドロップダウンのキーが先に効く
            type_text(cx, "2 shift-tab");
            assert_eq!(events.borrow()[1..], [select("mode", "auto")]);
            assert!(current(cx, 1));
            assert!(rendered(cx, "chat-ask-0-message:2".into()));
            // key に tab を割り当てたドロップダウンも、答えを待つ間は開かない
            type_text(cx, "escape");
            let mut dropdowns = keyed_mode_and_model();
            dropdowns[1].key = Some("tab".into());
            set_dropdowns(&view, cx, dropdowns);
            type_text(cx, "tab");
            assert!(!rendered(cx, menu("model")));
            assert!(current(cx, 2));
            // 答え終えた後と、questions の無いリクエストでは、また shift-tab が cycle_key として効く
            type_text(cx, "1 1 enter");
            assert!(matches!(
                events.borrow()[2],
                ChatEvent::AnswerQuestions { ask: 0, .. }
            ));
            type_text(cx, "shift-tab");
            // set_dropdowns で選択は default に戻っている
            assert_eq!(events.borrow()[3..], [select("mode", "plan")]);
            apply(
                &view,
                cx,
                ask_change(1, &[("Allow", false), ("Deny", false)]),
            );
            type_text(cx, "shift-tab");
            assert_eq!(events.borrow()[4..], [select("mode", "auto")]);
        }

        #[gpui::test]
        fn dropdown_keys_are_ignored_while_composing(cx: &mut TestAppContext) {
            let (view, events, cx) = open_with_keyed_dropdowns(cx);
            set_preedit(&view, cx, "に");
            type_text(cx, "alt-m shift-tab");
            assert!(!rendered(cx, menu("mode")));
            assert!(events.borrow().is_empty());
            // キーは IME（入力欄）へ届く
            assert_eq!(composer_keys(&view, cx), ["alt-m", "shift-tab"]);
        }

        /// `row` の上下が `menu` の中に収まっているか。
        fn inside(row: gpui::Bounds<Pixels>, menu: gpui::Bounds<Pixels>) -> bool {
            row.top() >= menu.top() - px(0.5) && row.bottom() <= menu.bottom() + px(0.5)
        }

        #[gpui::test]
        fn the_highlighted_option_is_visible(cx: &mut TestAppContext) {
            let (view, _, cx) = open_chat(cx);
            let labels = numbered("o", 20);
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            let long = |id: &str, selected: usize, key: &str| {
                keyed(dropdown(id, &labels, selected), Some(key), None)
            };
            set_dropdowns(
                &view,
                cx,
                vec![long("a", 0, "alt-a"), long("b", 0, "alt-b")],
            );
            let visible = |cx: &mut VisualTestContext, id: &str, index: usize| {
                let row = bounds(cx, option(index + 1, &format!("o{index}")));
                inside(row, bounds(cx, menu(id)))
            };
            type_text(cx, "alt-a");
            assert!(visible(cx, "a", 0));
            assert!(!visible(cx, "a", 15));
            for _ in 0..15 {
                type_text(cx, "down");
            }
            // 位置を測るテストなので、別のウィンドウで描き直す rendered は使わない
            assert!(drawn(cx, highlighted(16)));
            assert!(visible(cx, "a", 15));
            assert!(!visible(cx, "a", 0));
            // 別のメニューは前の位置を持ち越さない
            type_text(cx, "escape alt-b");
            assert!(visible(cx, "b", 0));
            // 選ばれている行は、一番上までスクロールした状態から開いた直後に見える
            type_text(cx, "escape");
            set_dropdowns(
                &view,
                cx,
                vec![long("a", 15, "alt-a"), long("b", 0, "alt-b")],
            );
            type_text(cx, "alt-a");
            assert!(visible(cx, "a", 15));
            assert!(!visible(cx, "a", 0));
            // 回り込んでも見える
            type_text(cx, "escape alt-b up");
            assert!(drawn(cx, highlighted(20)));
            assert!(visible(cx, "b", 19));
            type_text(cx, "down");
            assert!(visible(cx, "b", 0));
        }

        #[gpui::test]
        fn text_input_closes_the_menu(cx: &mut TestAppContext) {
            // Wayland の IME は KeyDown を送らずに文字だけを送ることがある
            let (view, _, cx) = open_with_keyed_dropdowns(cx);
            let composer = composer_entity(&view, cx);
            click(cx, button(1, "Default"));
            assert!(rendered(cx, menu("mode")));
            composer.update_in(cx, |composer, window, cx| {
                composer.replace_text_in_range(None, "a", window, cx)
            });
            cx.run_until_parked();
            assert!(!rendered(cx, menu("mode")));
            click(cx, button(1, "Default"));
            assert!(rendered(cx, menu("mode")));
            set_preedit(&view, cx, "に");
            assert!(!rendered(cx, menu("mode")));
        }

        /// 高さの低いペイン（はみ出しを切る）の中のチャットビュー。
        struct ShortPane {
            chat: Entity<ChatView>,
        }

        impl Render for ShortPane {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().flex().flex_col().justify_end().child(
                    div()
                        .debug_selector(|| "short-pane".into())
                        .h(px(160.0))
                        .overflow_hidden()
                        .child(self.chat.clone()),
                )
            }
        }

        #[gpui::test]
        fn menus_and_popups_are_not_clipped_by_short_panes(cx: &mut TestAppContext) {
            let (pane, cx) = cx.add_window_view(|window, cx| ShortPane {
                chat: cx.new(|cx| ChatView::new(&Config::default(), window, cx)),
            });
            let view = pane.read_with(cx, |pane, _| pane.chat.clone());
            let events = collect_events(&view, cx);
            cx.update(|window, cx| {
                window.focus(&view.focus_handle(cx));
                window.activate_window();
            });
            cx.run_until_parked();
            let labels = numbered("o", 8);
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            set_dropdowns(
                &view,
                cx,
                vec![keyed(dropdown("mode", &labels, 7), Some("alt-m"), None)],
            );
            let pane_bounds = bounds(cx, "short-pane".into());
            // メニューの一番上の行はペインの外にはみ出す
            type_text(cx, "alt-m");
            let top = bounds(cx, option(1, "o0"));
            assert!(
                top.center().y < pane_bounds.top(),
                "{top:?} {pane_bounds:?}"
            );
            click(cx, option(1, "o0"));
            assert_eq!(*events.borrow(), [select("mode", "o0")]);
            // 補完のポップアップも同じ
            let commands: Vec<crate::chat::CompletionItem> = numbered("c", 8)
                .iter()
                .map(|label| label.as_str().into())
                .collect();
            apply(
                &view,
                cx,
                ChatChange::Completions {
                    trigger: Trigger::Command,
                    items: commands,
                },
            );
            input(cx, "/c");
            let row = bounds(cx, "chat-completion-row:0:c0".into());
            assert!(
                row.center().y < pane_bounds.top(),
                "{row:?} {pane_bounds:?}"
            );
            click(cx, "chat-completion-row:0:c0".into());
            assert_eq!(composer(&view, cx), "/c0 ");
        }

        #[gpui::test]
        fn sending_clears_the_undo_history(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            input(cx, "hi");
            type_text(cx, "enter");
            assert_eq!(*events.borrow(), [submit("hi")]);
            type_text(cx, "secondary-z");
            assert_eq!(composer(&view, cx), "");
        }
    }

    /// `view:ask` の `questions` のリクエスト（question をタブで切り替える）。
    mod question_asks {
        use super::*;
        use crate::chat::AskAnswer;
        use crate::chat_view::ask::CardClick;

        /// 選択肢は (label, message)。
        fn question(header: Option<&str>, options: &[(&str, bool)]) -> Ask {
            Ask {
                title: "Pick one".into(),
                header: header.map(Into::into),
                tool: None,
                input: None,
                description: None,
                body: None,
                multiple: false,
                options: options
                    .iter()
                    .map(|&(label, message)| AskOption {
                        label: label.into(),
                        message,
                        description: None,
                    })
                    .collect(),
            }
        }

        fn checklist(header: Option<&str>, options: &[(&str, bool)]) -> Ask {
            Ask {
                multiple: true,
                ..question(header, options)
            }
        }

        fn questions_change(ask_id: u64, questions: Vec<Ask>) -> ChatChange {
            ChatChange::Ask {
                ask_id,
                ask: AskRequest::Questions(questions),
            }
        }

        /// 色（header あり）、果物（header 無し、2 番目は message）、大きさ（チェックリスト）。
        fn three() -> Vec<Ask> {
            vec![
                question(Some("Color"), &[("Red", false), ("Blue", false)]),
                question(None, &[("Apple", false), ("Other", true)]),
                checklist(Some("Size"), &[("S", false), ("M", false), ("L", true)]),
            ]
        }

        /// message の無い 1 つ選ぶ question を `count` 個。
        fn plain(count: usize) -> Vec<Ask> {
            (0..count)
                .map(|_| question(None, &[("A", false), ("B", false)]))
                .collect()
        }

        const STATES: [&str; 4] = ["current", "current-answered", "answered", "unanswered"];

        fn tab(ask: u64, number: usize, state: &str) -> String {
            format!("chat-ask-{ask}-tab-{number}:{state}")
        }

        /// ask `ask` の 1 から `count` までのタブの状態。どれか 1 つだけが描かれる。
        fn tab_states(cx: &mut VisualTestContext, ask: u64, count: usize) -> Vec<&'static str> {
            (1..=count)
                .map(|number| {
                    let states: Vec<_> = STATES
                        .into_iter()
                        .filter(|state| rendered(cx, tab(ask, number, state)))
                        .collect();
                    assert_eq!(states.len(), 1, "tab {number}: {states:?}");
                    states[0]
                })
                .collect()
        }

        /// Submit タブを表示しているか（`current` と `other` のどちらか一方だけが描かれる）。
        fn on_submit_tab(cx: &mut VisualTestContext, ask: u64) -> bool {
            let current = rendered(cx, format!("chat-ask-{ask}-tab-submit:current"));
            assert_ne!(
                current,
                rendered(cx, format!("chat-ask-{ask}-tab-submit:other"))
            );
            current
        }

        fn one(option: usize, message: Option<&str>) -> AskAnswer {
            AskAnswer {
                choice: AskChoice::One(option),
                message: message.map(Into::into),
            }
        }

        fn many(options: &[usize], message: Option<&str>) -> AskAnswer {
            AskAnswer {
                choice: AskChoice::Many(options.to_vec()),
                message: message.map(Into::into),
            }
        }

        fn answers(ask: u64, answers: Vec<AskAnswer>) -> ChatEvent {
            ChatEvent::AnswerQuestions { ask, answers }
        }

        #[gpui::test]
        fn question_tabs_are_drawn_with_headers_or_numbers(cx: &mut TestAppContext) {
            let (view, _events, cx) = open_chat(cx);
            apply(&view, cx, questions_change(0, three()));
            apply(&view, cx, ask_change(1, &[("Allow", false)]));
            assert_eq!(
                tab_states(cx, 0, 3),
                ["current", "unanswered", "unanswered"]
            );
            assert!(!on_submit_tab(cx, 0));
            // header が無ければ番号
            for (number, label) in [(1, "Color"), (2, "2"), (3, "Size")] {
                assert!(
                    rendered(cx, format!("chat-ask-0-tab-{number}-label:{label}")),
                    "{label}"
                );
            }
            assert!(rendered(cx, "chat-ask-0-tab-submit-label:Submit".into()));
            // 表示中の question だけを描く。header はタブに出すのでチップにしない
            assert!(rendered(cx, "chat-ask-0-option-2".into()));
            assert!(!rendered(cx, "chat-ask-0-option-3".into()));
            assert!(!rendered(cx, "chat-ask-0-header:Color".into()));
            assert_composer_matches(&view, cx);
            // questions の無いリクエストにはタブが無い
            apply(&view, cx, ChatChange::CancelAsk(0));
            assert!(rendered(cx, "chat-ask-1".into()));
            assert!(!rendered(cx, tab(1, 1, "current")));
            assert!(!rendered(cx, "chat-ask-1-tab-submit:current".into()));
            assert!(!rendered(cx, "chat-ask-1-tab-submit:other".into()));
            // 1 問だけでもタブと Submit を出す
            apply(&view, cx, ChatChange::CancelAsk(1));
            apply(&view, cx, questions_change(2, plain(1)));
            assert_eq!(tab_states(cx, 2, 1), ["current"]);
            assert!(!on_submit_tab(cx, 2));
        }

        #[gpui::test]
        fn many_long_tabs_stay_inside_the_card(cx: &mut TestAppContext) {
            let (view, _events, cx) = open_chat(cx);
            cx.simulate_resize(size(px(480.0), px(900.0)));
            let long = "A very long header for this question ".repeat(3);
            let questions = (0..10)
                .map(|_| question(Some(&long), &[("A", false)]))
                .collect();
            apply(&view, cx, questions_change(0, questions));
            let card = bounds(cx, "chat-ask-0".into());
            let states = tab_states(cx, 0, 10);
            for (number, state) in (1..).zip(states) {
                let tab = bounds(cx, tab(0, number, state));
                assert!(
                    tab.left() >= card.left() && tab.right() <= card.right(),
                    "{number}: {tab:?} {card:?}"
                );
            }
            let submit = bounds(cx, "chat-ask-0-tab-submit:other".into());
            assert!(submit.right() <= card.right(), "{submit:?} {card:?}");
            // カードは入力欄を押し出さない
            let composer = bounds(cx, "chat-composer-disabled".into());
            let root = bounds(cx, "chat-view".into());
            assert!(composer.bottom() <= root.bottom(), "{composer:?} {root:?}");
        }

        #[gpui::test]
        fn picking_an_option_records_it_and_moves_to_the_next_unanswered_question(
            cx: &mut TestAppContext,
        ) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, questions_change(0, three()));
            // 数字キーで選ぶと記録して次へ
            type_text(cx, "2");
            assert_eq!(tab_states(cx, 0, 3), ["answered", "current", "unanswered"]);
            // クリックでも同じ
            click(cx, "chat-ask-0-option-1".into());
            assert_eq!(tab_states(cx, 0, 3), ["answered", "answered", "current"]);
            // 戻ると記録した option に印が付く
            click(cx, tab(0, 1, "answered"));
            assert_eq!(
                tab_states(cx, 0, 3),
                ["current-answered", "answered", "unanswered"]
            );
            assert!(rendered(cx, "chat-ask-0-option-2:recorded".into()));
            assert!(!rendered(cx, "chat-ask-0-option-1:recorded".into()));
            // 選び直すと、答え済みの 2 を飛ばして未回答の 3 へ
            type_text(cx, "1");
            assert_eq!(tab_states(cx, 0, 3), ["answered", "answered", "current"]);
            assert!(events.borrow().is_empty());

            // 次の未回答は今の次から探し、末尾まで無ければ先頭に戻って探す
            apply(&view, cx, ChatChange::CancelAsk(0));
            apply(&view, cx, questions_change(1, plain(3)));
            type_text(cx, "right 1");
            assert_eq!(tab_states(cx, 1, 3), ["unanswered", "answered", "current"]);
            type_text(cx, "1");
            assert_eq!(tab_states(cx, 1, 3), ["current", "answered", "answered"]);
            // 全部答えると Submit タブへ移り、まだ答えない
            type_text(cx, "2");
            assert_eq!(tab_states(cx, 1, 3), ["answered", "answered", "answered"]);
            assert!(on_submit_tab(cx, 1));
            assert!(events.borrow().is_empty());

            // 1 問だけでも、選ぶとすぐには答えず Submit タブへ移る
            apply(&view, cx, ChatChange::CancelAsk(1));
            apply(&view, cx, questions_change(2, plain(1)));
            type_text(cx, "2");
            assert!(on_submit_tab(cx, 2));
            assert!(events.borrow().is_empty());
            assert_composer_matches(&view, cx);
        }

        #[gpui::test]
        fn arrow_and_tab_keys_switch_questions(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, questions_change(0, three()));
            type_text(cx, "right");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "current", "unanswered"]
            );
            type_text(cx, "tab");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "unanswered", "current"]
            );
            type_text(cx, "tab");
            assert!(on_submit_tab(cx, 0));
            // 端で止まり、回り込まない
            type_text(cx, "tab right");
            assert!(on_submit_tab(cx, 0));
            type_text(cx, "shift-tab");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "unanswered", "current"]
            );
            type_text(cx, "left left left");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["current", "unanswered", "unanswered"]
            );
            // ほかの修飾キー付きでは動かない
            type_text(cx, "alt-right ctrl-tab shift-right");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["current", "unanswered", "unanswered"]
            );
            // 押し続けても動き、端で止まる
            for _ in 0..5 {
                held(cx, "right");
            }
            assert!(on_submit_tab(cx, 0));
            type_text(cx, "left left");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "current", "unanswered"]
            );
            // メッセージを書いている間、←→・Tab・Shift-Tab は入力欄のもの
            type_text(cx, "2 a b left x");
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "axb"));
            type_text(cx, "right tab shift-tab");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "current", "unanswered"]
            );
            assert!(rendered(cx, "chat-ask-0-message:2".into()));
            // Esc で option 選びに戻ると、また question を切り替えられる
            type_text(cx, "escape");
            assert_composer_matches(&view, cx);
            type_text(cx, "right");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "unanswered", "current"]
            );
            assert!(events.borrow().is_empty());
        }

        #[gpui::test]
        fn clicking_a_tab_switches_questions(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, questions_change(0, three()));
            click(cx, tab(0, 3, "unanswered"));
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "unanswered", "current"]
            );
            click(cx, "chat-ask-0-tab-submit:other".into());
            assert!(on_submit_tab(cx, 0));
            // メッセージを書いている間のクリックは、書きかけを捨てて移る
            click(cx, tab(0, 2, "unanswered"));
            type_text(cx, "2 h i");
            assert!(rendered(cx, "chat-composer-message".into()));
            // 表示中のタブのクリックでは、書きかけは残る
            click(cx, tab(0, 2, "current"));
            assert!(rendered(cx, "chat-ask-0-message:2".into()));
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), "hi"));
            click(cx, tab(0, 1, "unanswered"));
            assert_eq!(
                tab_states(cx, 0, 3),
                ["current", "unanswered", "unanswered"]
            );
            assert!(!rendered(cx, "chat-ask-0-message:2".into()));
            assert!(rendered(cx, "chat-composer-disabled".into()));
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
            assert_composer_matches(&view, cx);
            assert!(events.borrow().is_empty());
        }

        #[gpui::test]
        fn switching_questions_shows_options_from_the_top(cx: &mut TestAppContext) {
            let (view, _events, cx) = open_chat(cx);
            cx.simulate_resize(size(px(320.0), px(480.0)));
            let long = "a long description ".repeat(20);
            let options: Vec<_> = (0..9)
                .map(|_| AskOption {
                    label: "x".into(),
                    message: false,
                    description: Some(long.clone()),
                })
                .collect();
            let tall = Ask {
                options,
                ..question(None, &[])
            };
            apply(&view, cx, questions_change(0, vec![tall.clone(), tall]));
            scroll_at(cx, "chat-ask-0-options".into(), -10000.0);
            let first = bounds(cx, "chat-ask-0-option-1".into());
            assert!(first.top() < bounds(cx, "chat-ask-0-options".into()).top());
            type_text(cx, "right");
            let first = bounds(cx, "chat-ask-0-option-1".into());
            let list = bounds(cx, "chat-ask-0-options".into());
            assert_eq!(first.top(), list.top());
        }

        #[gpui::test]
        fn each_question_draws_its_own_body(cx: &mut TestAppContext) {
            let (view, _events, cx) = open_chat(cx);
            let with_body = |paragraphs: usize| Ask {
                body: Some(long_body(paragraphs)),
                ..question(None, &[("A", false)])
            };
            apply(
                &view,
                cx,
                questions_change(
                    0,
                    vec![with_body(1), question(None, &[("A", false)]), with_body(4)],
                ),
            );
            let first = bounds(cx, "chat-ask-0-body".into()).size.height;
            type_text(cx, "right");
            assert!(!rendered(cx, "chat-ask-0-body".into()));
            type_text(cx, "right");
            let third = bounds(cx, "chat-ask-0-body".into()).size.height;
            assert!(third > first, "{first:?} {third:?}");
            // Submit タブには body を描かない
            type_text(cx, "right");
            assert!(!rendered(cx, "chat-ask-0-body".into()));
        }

        #[gpui::test]
        fn switching_questions_shows_bodies_from_the_top(cx: &mut TestAppContext) {
            let (view, _events, cx) = open_chat(cx);
            cx.simulate_resize(size(px(320.0), px(440.0)));
            let tall = Ask {
                body: Some(format!("```\ntop\n```\n\n{}", long_body(30))),
                ..question(None, &[("A", false)])
            };
            apply(&view, cx, questions_change(0, vec![tall.clone(), tall]));
            scroll_at(cx, "chat-ask-0-body".into(), -10000.0);
            assert!(!body_at_top(cx, 0));
            type_text(cx, "right");
            assert!(body_at_top(cx, 0));
        }

        #[gpui::test]
        fn a_long_summary_scrolls_inside_the_card(cx: &mut TestAppContext) {
            let (view, _events, cx) = open_chat(cx);
            cx.simulate_resize(size(px(320.0), px(440.0)));
            apply(&view, cx, questions_change(0, plain(20)));
            click(cx, "chat-ask-0-tab-submit:other".into());
            let limit = px(Config::default().font_size * ASK_BODY_MAX_HEIGHT);
            let list = bounds(cx, "chat-ask-0-summary".into());
            assert!(list.size.height <= limit, "{list:?}");
            assert!(bounds(cx, summary(0, 20, "Not answered")).bottom() > list.bottom());
            // 送信ボタンと入力欄はカードとビューの中に残る
            let card = bounds(cx, "chat-ask-0".into());
            let button = bounds(cx, finish(0, false));
            assert!(button.bottom() <= card.bottom(), "{button:?} {card:?}");
            assert_composer_inside(cx);
            // 一覧はスクロールでき、Submit タブに入り直すと先頭から見せる
            scroll_at(cx, "chat-ask-0-summary".into(), -10000.0);
            let last = bounds(cx, summary(0, 20, "Not answered"));
            assert!(
                last.bottom() <= list.bottom() + px(0.5),
                "{last:?} {list:?}"
            );
            type_text(cx, "left right");
            let first = bounds(cx, summary(0, 1, "Not answered"));
            assert_eq!(first.top(), bounds(cx, "chat-ask-0-summary".into()).top());
        }

        #[gpui::test]
        fn stale_clicks_are_ignored(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            let send = |cx: &mut VisualTestContext, ask_id, click: CardClick| {
                view.update_in(cx, |view, window, cx| {
                    view.click_card(ask_id, 1, click, window, cx)
                });
                cx.run_until_parked();
            };
            // 描いた後に表示中のリクエストが替わってから、前のリクエストのクリックが届いた
            apply(&view, cx, questions_change(0, plain(1)));
            apply(
                &view,
                cx,
                questions_change(1, vec![checklist(None, &[("A", false)])]),
            );
            type_text(cx, "1");
            apply(&view, cx, ChatChange::CancelAsk(0));
            type_text(cx, "1");
            for stale in [
                CardClick::Option(1),
                CardClick::Confirm,
                CardClick::Tab(1),
                CardClick::Finish,
            ] {
                send(cx, 0, stale);
            }
            assert_eq!(tab_states(cx, 1, 1), ["current"]);
            assert!(rendered(cx, "chat-ask-1-option-1:checked".into()));
            // 表示中のリクエストのクリックは効く
            send(cx, 1, CardClick::Confirm);
            assert!(on_submit_tab(cx, 1));
            send(cx, 0, CardClick::Finish);
            assert!(events.borrow().is_empty());
            send(cx, 1, CardClick::Finish);
            assert_eq!(*events.borrow(), [answers(1, vec![many(&[1], None)])]);
            // questions の無いリクエストでは、タブのクリックが届いても question は動かず、答えられるまま
            apply(&view, cx, ask_change(2, &[("Allow", false)]));
            send(cx, 2, CardClick::Tab(1));
            type_text(cx, "1");
            assert_eq!(events.borrow()[1], answer(2, 1, None));
        }

        #[gpui::test]
        fn detaching_drops_a_question_request(cx: &mut TestAppContext) {
            let (view, _events, cx) = open_chat(cx);
            apply(&view, cx, questions_change(0, three()));
            type_text(cx, "right 2 h i");
            view.update(cx, |view, cx| view.detach(cx));
            cx.run_until_parked();
            assert!(!rendered(cx, "chat-ask-0".into()));
            assert!(rendered(cx, "chat-composer-detached".into()));
            assert_composer_matches(&view, cx);
        }
        fn summary(ask: u64, number: usize, text: &str) -> String {
            format!("chat-ask-{ask}-summary-{number}:{text}")
        }

        fn finish(ask: u64, enabled: bool) -> String {
            let state = if enabled { "enabled" } else { "disabled" };
            format!("chat-ask-{ask}-finish:{state}")
        }

        #[gpui::test]
        fn message_options_in_questions_record_the_message(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, questions_change(0, three()));
            type_text(cx, "right 2");
            assert!(rendered(cx, "chat-composer-message".into()));
            assert_composer_matches(&view, cx);
            // Esc で option 選びに戻り、書きかけは捨てる
            type_text(cx, "x escape");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "current", "unanswered"]
            );
            assert_composer_matches(&view, cx);
            // Enter でメッセージごと記録して次へ
            type_text(cx, "2 w h y enter");
            assert_eq!(tab_states(cx, 0, 3), ["unanswered", "answered", "current"]);
            assert_composer_matches(&view, cx);
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
            // 答え済みで message の option を選び直し、Esc で抜けると前の記録のまま
            type_text(cx, "left");
            assert!(rendered(cx, "chat-ask-0-option-2:recorded".into()));
            type_text(cx, "2");
            assert!(rendered(cx, "chat-ask-0-message:2".into()));
            assert!(!rendered(cx, "chat-ask-0-option-2:recorded".into()));
            type_text(cx, "n o escape");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "current-answered", "unanswered"]
            );
            click(cx, "chat-ask-0-tab-submit:other".into());
            assert!(rendered(cx, summary(0, 2, "Other — why")));
            // 空白だけのメッセージは nil
            apply(&view, cx, ChatChange::CancelAsk(0));
            apply(
                &view,
                cx,
                questions_change(1, vec![question(None, &[("Tell", true)])]),
            );
            type_text(cx, "1 space space enter");
            assert!(on_submit_tab(cx, 1));
            assert!(rendered(cx, summary(1, 1, "Tell")));
            type_text(cx, "enter");
            assert_eq!(*events.borrow(), [answers(1, vec![one(1, None)])]);
        }

        #[gpui::test]
        fn checklists_in_questions_record_on_next(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, questions_change(0, three()));
            click(cx, tab(0, 3, "unanswered"));
            // 確定ボタンは Next
            assert!(rendered(cx, "chat-ask-0-submit-label:Next".into()));
            assert!(rendered(cx, "chat-ask-0-submit:disabled".into()));
            type_text(cx, "1 2");
            // 確定していないチェックは、タブを移っても残る
            type_text(cx, "left right");
            assert!(rendered(cx, "chat-ask-0-option-1:checked".into()));
            assert!(rendered(cx, "chat-ask-0-option-2:checked".into()));
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "unanswered", "current"]
            );
            // Enter で記録し、先頭に戻って未回答の question へ
            type_text(cx, "enter");
            assert_eq!(tab_states(cx, 0, 3), ["current", "unanswered", "answered"]);
            // 戻ってチェックを変えると、記録は消える
            click(cx, tab(0, 3, "answered"));
            assert!(rendered(cx, "chat-ask-0-option-1:checked".into()));
            type_text(cx, "2");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "unanswered", "current"]
            );
            // message の option をチェックしていれば、メッセージを聞いてから記録する
            type_text(cx, "3 enter");
            assert!(rendered(cx, "chat-ask-0-message:3".into()));
            assert_composer_matches(&view, cx);
            type_text(cx, "b i g enter");
            assert_eq!(tab_states(cx, 0, 3), ["current", "unanswered", "answered"]);
            // ボタンのクリックでも記録する
            apply(&view, cx, ChatChange::CancelAsk(0));
            apply(&view, cx, questions_change(1, three()));
            click(cx, tab(1, 3, "unanswered"));
            type_text(cx, "2");
            click(cx, "chat-ask-1-submit:enabled".into());
            assert_eq!(tab_states(cx, 1, 3), ["current", "unanswered", "answered"]);
            click(cx, "chat-ask-1-tab-submit:other".into());
            assert!(rendered(cx, summary(1, 3, "M")));
            assert!(events.borrow().is_empty());
        }

        #[gpui::test]
        fn submit_answers_all_questions_once(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, questions_change(0, three()));
            apply(&view, cx, questions_change(1, three()));
            click(cx, "chat-ask-0-tab-submit:other".into());
            // 未回答があると送れない
            for number in 1..=3 {
                assert!(rendered(cx, summary(0, number, "Not answered")));
            }
            assert!(rendered(cx, finish(0, false)));
            type_text(cx, "enter 1");
            click(cx, finish(0, false));
            assert!(events.borrow().is_empty());
            assert!(on_submit_tab(cx, 0));
            assert_eq!(
                tab_states(cx, 0, 3),
                ["unanswered", "unanswered", "unanswered"]
            );
            // 全部答える
            click(cx, tab(0, 1, "unanswered"));
            type_text(cx, "2 1 1 3 enter m i n e enter");
            assert!(on_submit_tab(cx, 0));
            assert!(rendered(cx, summary(0, 1, "Blue")));
            assert!(rendered(cx, summary(0, 2, "Apple")));
            assert!(rendered(cx, summary(0, 3, "S, L — mine")));
            assert!(rendered(cx, finish(0, true)));
            // Esc は中断で、記録は残る
            type_text(cx, "escape");
            assert_eq!(*events.borrow(), [ChatEvent::Interrupt]);
            assert!(rendered(cx, finish(0, true)));
            type_text(cx, "enter");
            assert_eq!(
                events.borrow()[1],
                answers(
                    0,
                    vec![one(2, None), one(1, None), many(&[1, 3], Some("mine"))]
                )
            );
            // 次のリクエストは 1 問目から、未回答・チェック無しで始まる
            assert!(!rendered(cx, "chat-ask-0".into()));
            assert_eq!(
                tab_states(cx, 1, 3),
                ["current", "unanswered", "unanswered"]
            );
            type_text(cx, "right right");
            assert!(rendered(cx, "chat-ask-1-option-1:unchecked".into()));
            assert_composer_matches(&view, cx);
            // ボタンでも送れる
            apply(&view, cx, ChatChange::CancelAsk(1));
            apply(&view, cx, questions_change(2, plain(1)));
            type_text(cx, "1");
            click(cx, finish(2, true));
            assert_eq!(events.borrow()[2], answers(2, vec![one(1, None)]));
            assert_eq!(events.borrow().len(), 3);
            assert!(rendered(cx, "chat-composer-enabled".into()));
            assert_composer_matches(&view, cx);
        }

        /// 同じ位置での 2 回目のクリック（ダブルクリック）。
        fn second_click(cx: &mut VisualTestContext, text: String) {
            let position = bounds(cx, text).center();
            cx.simulate_event(gpui::MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count: 2,
                first_mouse: false,
            });
            cx.simulate_event(gpui::MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count: 2,
            });
            cx.run_until_parked();
        }

        #[gpui::test]
        fn held_keys_and_double_clicks_do_not_record_or_submit(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            // 押し続けた数字は記録しない（次の question の同じ番号まで答えない）
            apply(&view, cx, questions_change(0, plain(3)));
            held(cx, "1");
            assert_eq!(
                tab_states(cx, 0, 3),
                ["current", "unanswered", "unanswered"]
            );
            type_text(cx, "1");
            held(cx, "1");
            held(cx, "1");
            assert_eq!(tab_states(cx, 0, 3), ["answered", "current", "unanswered"]);
            // 最後のチェックリストを Enter で記録した後、押し続けた Enter では送らない
            apply(&view, cx, ChatChange::CancelAsk(0));
            apply(
                &view,
                cx,
                questions_change(1, vec![checklist(None, &[("A", false), ("B", false)])]),
            );
            type_text(cx, "1");
            held(cx, "enter");
            assert_eq!(tab_states(cx, 1, 1), ["current"]);
            type_text(cx, "enter");
            assert!(on_submit_tab(cx, 1));
            held(cx, "enter");
            held(cx, "enter");
            assert!(events.borrow().is_empty());
            type_text(cx, "enter");
            assert_eq!(*events.borrow(), [answers(1, vec![many(&[1], None)])]);
            // ダブルクリックの 2 回目では、次の question を記録せず、送らない
            apply(&view, cx, questions_change(2, plain(2)));
            click(cx, "chat-ask-2-option-1".into());
            second_click(cx, "chat-ask-2-option-1".into());
            assert_eq!(tab_states(cx, 2, 2), ["answered", "current"]);
            type_text(cx, "1");
            assert!(on_submit_tab(cx, 2));
            second_click(cx, finish(2, true));
            assert_eq!(events.borrow().len(), 1);
            click(cx, finish(2, true));
            assert_eq!(events.borrow().len(), 2);
        }

        #[gpui::test]
        fn answers_can_be_changed_by_going_back(cx: &mut TestAppContext) {
            let (view, events, cx) = open_chat(cx);
            apply(&view, cx, questions_change(0, plain(2)));
            type_text(cx, "2 2");
            assert!(rendered(cx, summary(0, 1, "B")));
            click(cx, tab(0, 1, "answered"));
            assert!(rendered(cx, "chat-ask-0-option-2:recorded".into()));
            type_text(cx, "1");
            // 全部答えてあるので Submit タブに戻る
            assert!(on_submit_tab(cx, 0));
            assert!(rendered(cx, summary(0, 1, "A")));
            type_text(cx, "enter");
            assert_eq!(
                *events.borrow(),
                [answers(0, vec![one(1, None), one(2, None)])]
            );
        }

        #[gpui::test]
        fn question_state_belongs_to_the_shown_request(cx: &mut TestAppContext) {
            let (view, _events, cx) = open_chat(cx);
            apply(&view, cx, questions_change(0, three()));
            apply(&view, cx, questions_change(1, three()));
            apply(&view, cx, ask_change(2, &[("Allow", false)]));
            type_text(cx, "2");
            // 表示中でないリクエストや transcript の変更では、状態はそのまま
            apply(&view, cx, ask_change(3, &[("Allow", false)]));
            apply(&view, cx, ChatChange::CancelAsk(2));
            append(&view, cx, 0, assistant("hi"));
            apply(&view, cx, working("Bash", None));
            apply(&view, cx, ChatChange::Clear);
            assert_eq!(tab_states(cx, 0, 3), ["answered", "current", "unanswered"]);
            // 表示中のリクエストを取り消すと、次のリクエストは 1 問目・未回答から
            apply(&view, cx, ChatChange::CancelAsk(0));
            assert_eq!(
                tab_states(cx, 1, 3),
                ["current", "unanswered", "unanswered"]
            );
            // メッセージを書いている間に取り消されても、書きかけを捨てて次へ
            type_text(cx, "right 2 h i");
            assert!(rendered(cx, "chat-composer-message".into()));
            apply(&view, cx, ChatChange::CancelAsk(1));
            assert!(rendered(cx, "chat-ask-3".into()));
            assert!(rendered(cx, "chat-composer-disabled".into()));
            view.read_with(cx, |view, cx| assert_eq!(view.composer(cx), ""));
            assert_composer_matches(&view, cx);
        }
    }
}
