//! リクエスト（`view:ask`）のカード: 選択肢を選ぶ・チェックする・メッセージを付けて答える操作と、
//! カードの描画。
//!
//! `questions` のリクエストは question をタブで切り替える。option を選ぶとその question の答えを
//! 記録して次の未回答へ進み、最後の Submit タブでまとめて答える。

use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, KeyDownEvent, Keystroke, ScrollHandle,
    SharedString, Window, div, prelude::*, px, relative, rgb, svg,
};

use super::{
    ASK_BODY_MAX_HEIGHT, ASK_OPTIONS_MAX_HEIGHT, ASK_TINT, ChatView, ComposerMode, SMALL, SMALLER,
    TRANSCRIPT_PADDING, items,
};
use crate::chat::markdown::Block;
use crate::chat::{Ask, AskAnswer, AskChoice, AskId, AskOption, ChatEvent};
use crate::icons::Icon;
use crate::tabs::prefix::same_key;
use crate::ui::{tagged, with_alpha};

/// タブのラベルの幅の上限（本文の文字の大きさの何倍か）。長い header は切り詰める。
const TAB_MAX_WIDTH: f32 = 12.0;
/// 表示中のタブに敷く色の濃さ。
const TAB_TINT: f32 = 0.2;

/// 表示中のリクエストへの答えかけ。表示中のリクエストが替わったら [`ChatView::reset_ask`] で
/// 作り直す。
#[derive(Debug, Default)]
pub(super) struct AskState {
    /// 表示中の question（0 始まり）。question の数と等しければ Submit タブ。
    question: usize,
    /// question ごとに記録した答え（`questions` のリクエストだけで使う）。
    answers: Vec<Option<AskAnswer>>,
    /// question ごとにチェックした option（1 始まり、昇順）。
    checked: Vec<Vec<usize>>,
}

/// リクエストのカードのクリック。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CardClick {
    /// option（1 始まり）。
    Option(usize),
    /// チェックリストの確定ボタン（`questions` のリクエストでは Next）。
    Confirm,
    /// `questions` のリクエストのタブ（0 始まり。question の数なら Submit タブ）。
    Tab(usize),
    /// Submit タブの送信ボタン。
    Finish,
}

impl AskState {
    fn new(questions: usize) -> Self {
        Self {
            question: 0,
            answers: vec![None; questions],
            checked: vec![Vec::new(); questions],
        }
    }
}

impl ChatView {
    /// 答えを待つ間（入力欄が使えないとき）に bubble で届いたキー。Enter と数字キーで答える。
    pub(super) fn ask_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        // 押し続けたときのリピートでは、`multiple` のリクエストのチェックを行き来させず、Enter で
        // 次のリクエストにまで答えない。`questions` のリクエストは選ぶと次の question へ進むので、
        // 数字でも Enter でも記録も送信もしない（次の question や Submit タブに続けて答えない）
        if event.is_held && (self.shows_checklist() || self.is_tabbed()) {
            return;
        }
        if keystroke.key == "enter" {
            if self.on_submit_tab() {
                self.finish(cx);
            } else {
                self.confirm(cx);
            }
        } else if let Ok(option) = keystroke.key.parse::<usize>()
            && option >= 1
        {
            // リクエストの option を数字キーで選ぶ
            self.pick(option, window, cx);
        }
    }

    /// `questions` のリクエストの答えを待つ間（メニューが閉じているとき）、question を切り替える
    /// キー（←→・Tab・Shift-Tab）。扱ったら true。メッセージを書いている間は入力欄のキー、
    /// メニューが開いている間はメニューのキーなので扱わない。
    pub(super) fn question_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        if self.menu.is_some() || self.composer_mode != ComposerMode::Waiting || !self.is_tabbed() {
            return false;
        }
        // key_char は比べず、修飾キーまで同じものだけ（alt-left や ctrl-tab は取らない）
        let is = |text: &str| Keystroke::parse(text).is_ok_and(|key| same_key(keystroke, &key));
        let question = self.ask_state.question;
        let question = if is("left") || is("shift-tab") {
            question.saturating_sub(1)
        } else if is("right") || is("tab") {
            question + 1
        } else {
            return false;
        };
        self.go_to_question(question, cx);
        true
    }

    /// 表示中のリクエストが `questions` のリクエスト（タブで切り替える）か。
    fn is_tabbed(&self) -> bool {
        self.transcript
            .front_ask()
            .is_some_and(|(_, request)| request.is_tabbed())
    }

    /// 表示中のリクエストの question の数。
    fn question_count(&self) -> usize {
        self.transcript
            .front_ask()
            .map_or(0, |(_, request)| request.questions().len())
    }

    /// `questions` のリクエストの Submit タブを表示しているか。
    fn on_submit_tab(&self) -> bool {
        self.is_tabbed() && self.ask_state.question >= self.question_count()
    }

    /// 表示中の question。Submit タブでは `None`。
    fn shown_question(&self) -> Option<&Ask> {
        let (_, request) = self.transcript.front_ask()?;
        request.questions().get(self.ask_state.question)
    }

    /// 表示中のリクエストが替わった（答えた・取り消された・次が出た・切り離された）。
    /// 書きかけのメッセージ、答えかけ、スクロールを捨てる（入力欄は呼ぶ側が `sync_composer` で
    /// 合わせる）。
    pub(super) fn reset_ask(&mut self) {
        self.message_option = None;
        self.ask_state = AskState::new(self.question_count());
        self.reset_ask_scroll();
    }

    /// `questions` のリクエストの question `question`（0 始まり。question の数なら Submit タブ）に
    /// 移る。範囲外なら端で止まる。メッセージを書いていれば捨てる（記録は変えない）。今の question
    /// なら何もしない（書きかけも残す）。`questions` のリクエストでなければ何もしない（念のため。
    /// 呼ぶ側はどれも `questions` のリクエストのときだけ呼ぶ）。
    fn go_to_question(&mut self, question: usize, cx: &mut Context<Self>) {
        let question = question.min(self.question_count());
        if !self.is_tabbed() || question == self.ask_state.question {
            return;
        }
        self.ask_state.question = question;
        self.reset_ask_scroll();
        self.leave_message(cx);
        cx.notify();
    }

    /// 表示中のリクエストの `option`（1 始まり）を選ぶ。
    /// `multiple` のリクエストでは option のチェックを切り替える。
    pub(super) fn pick(&mut self, option: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ask) = self.shown_question() else {
            return;
        };
        let Some(picked) = option
            .checked_sub(1)
            .and_then(|index| ask.options.get(index))
        else {
            return;
        };
        if ask.multiple {
            self.toggle_check(option, cx);
        } else if picked.message {
            // 既にメッセージを書いているなら option を切り替えるだけ（書きかけはそのまま）
            let stacked = stacks_options(ask);
            self.message_option = Some(option);
            if stacked {
                self.scroll_to_ask_option(option, window, cx);
            }
            self.sync_composer(cx);
            cx.notify();
        } else {
            self.record(AskChoice::One(option), None, cx);
        }
    }

    /// 表示中の `multiple` の question の `option` のチェックを切り替える（昇順を保つ）。
    /// メッセージを書いている間は変えない（Esc でチェックリストに戻ってから）。`questions` の
    /// リクエストでは、記録した答えを消す（もう一度確定する）。
    pub(super) fn toggle_check(&mut self, option: usize, cx: &mut Context<Self>) {
        if self.message_option.is_some() {
            return;
        }
        let question = self.ask_state.question;
        let Some(checked) = self.ask_state.checked.get_mut(question) else {
            return;
        };
        match checked.binary_search(&option) {
            Ok(index) => {
                checked.remove(index);
            }
            Err(index) => checked.insert(index, option),
        }
        if let Some(answer) = self.ask_state.answers.get_mut(question) {
            *answer = None;
        }
        cx.notify();
    }

    /// 表示中の question が `multiple`（チェックリスト）か。
    pub(super) fn shows_checklist(&self) -> bool {
        self.shown_question().is_some_and(|ask| ask.multiple)
    }

    /// 表示中の question でチェックしている option（昇順）。
    pub(super) fn checked_options(&self) -> &[usize] {
        self.ask_state
            .checked
            .get(self.ask_state.question)
            .map_or(&[], Vec::as_slice)
    }

    /// 表示中の question に記録した答え（`questions` のリクエストだけ）。
    fn recorded(&self) -> Option<&AskAnswer> {
        self.ask_state
            .answers
            .get(self.ask_state.question)
            .and_then(Option::as_ref)
    }

    /// `multiple` の question を確定できるか（答えを待つ間の Enter とカードの確定ボタン）。
    /// チェックがあり、メッセージを書いていないとき。
    pub(super) fn can_confirm(&self) -> bool {
        self.shows_checklist()
            && !self.checked_options().is_empty()
            && self.message_option.is_none()
    }

    /// `multiple` の question をチェックした option で確定する。チェックした中に message の option が
    /// あれば、先にメッセージを聞く（入力欄の Enter で答える）。
    pub(super) fn confirm(&mut self, cx: &mut Context<Self>) {
        if !self.can_confirm() {
            return;
        }
        let Some(ask) = self.shown_question() else {
            return;
        };
        let checked = self.checked_options();
        let message_option = checked
            .iter()
            .copied()
            .find(|&option| ask.options[option - 1].message);
        match message_option {
            Some(option) => {
                self.message_option = Some(option);
                self.sync_composer(cx);
                cx.notify();
            }
            None => self.record(AskChoice::Many(checked.to_vec()), None, cx),
        }
    }

    /// 表示中の question の答えが決まった。`questions` の無いリクエストならそのまま答え、
    /// `questions` のリクエストなら記録して次の未回答の question（無ければ Submit タブ）へ進む。
    pub(super) fn record(
        &mut self,
        choice: AskChoice,
        message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_tabbed() {
            self.answer_shown(
                |ask| ChatEvent::Answer {
                    ask,
                    choice,
                    message,
                },
                cx,
            );
            return;
        }
        let question = self.ask_state.question;
        if let Some(answer) = self.ask_state.answers.get_mut(question) {
            *answer = Some(AskAnswer { choice, message });
        }
        // 今の次から末尾まで、続けて先頭から今の手前まで
        let count = self.ask_state.answers.len();
        let next = (1..count)
            .map(|offset| (question + offset) % count)
            .find(|&index| self.ask_state.answers[index].is_none())
            .unwrap_or(count);
        // next は今の question と違うので、メッセージを抜けて移る
        self.go_to_question(next, cx);
    }

    /// 表示中のリクエストに答え（`event` は番号から作る答えのイベント）、待ち行列から外して次の
    /// リクエストを出す。
    fn answer_shown(&mut self, event: impl FnOnce(AskId) -> ChatEvent, cx: &mut Context<Self>) {
        if let Some(ask) = self.transcript.answer() {
            cx.emit(event(ask));
        }
        self.reset_ask();
        self.sync_composer(cx);
        cx.notify();
    }

    /// `questions` のリクエストに答えたか（全 question に記録があるか）。
    fn all_answered(&self) -> bool {
        self.is_tabbed() && self.ask_state.answers.iter().all(Option::is_some)
    }

    /// `questions` のリクエストに、記録した答えでまとめて答える（Submit タブの Enter とボタン）。
    /// 未回答の question があれば何もしない。
    fn finish(&mut self, cx: &mut Context<Self>) {
        if !self.on_submit_tab() || !self.all_answered() {
            return;
        }
        let answers = self.ask_state.answers.iter().flatten().cloned().collect();
        self.answer_shown(|ask| ChatEvent::AnswerQuestions { ask, answers }, cx);
    }

    /// メッセージを書いているとき、それを付けて答える option。1 つだけ選ぶ question ではメッセージを
    /// 書いている option、`multiple` の question ではチェックした option すべて。
    pub(super) fn message_choice(&self) -> Option<AskChoice> {
        let option = self.message_option?;
        Some(if self.shows_checklist() {
            AskChoice::Many(self.checked_options().to_vec())
        } else {
            AskChoice::One(option)
        })
    }

    /// 縦に並べた選択肢の列を、`option`（1 始まり）の枠の上端（label と番号）が見えるまで
    /// スクロールする。
    pub(super) fn scroll_to_ask_option(
        &self,
        option: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = option - 1;
        self.ask_scroll.scroll_to_top_of_item(index);
        // gpui は列の位置を前のフレームの値で合わせる。メッセージ入力に移ると入力欄が伸びて
        // 列が動くので、動いた後のフレームでもう一度合わせる。次のフレームの callback は
        // そのフレームを描く前に呼ばれるため、もう 1 フレーム待つ（テストのプラットフォームは
        // この callback を呼ばないので、テストでは最初のフレームまでを確かめる）
        cx.on_next_frame(window, move |_, window, cx| {
            cx.on_next_frame(window, move |this, _, cx| {
                if this.message_option == Some(option) {
                    this.ask_scroll.scroll_to_top_of_item(index);
                    cx.notify();
                }
            });
        });
    }

    /// 次に出すリクエストや question の選択肢と body（Submit タブの一覧）を先頭から見せる。
    pub(super) fn reset_ask_scroll(&mut self) {
        self.ask_scroll = ScrollHandle::new();
        self.ask_body_scroll = ScrollHandle::new();
    }

    /// メッセージを書くのをやめ、書きかけを捨てる（本文は `sync_composer` が戻す）。
    pub(super) fn leave_message(&mut self, cx: &mut Context<Self>) {
        self.message_option = None;
        self.sync_composer(cx);
    }

    /// リクエスト `ask_id` を描いたときのカードの `click`。`clicks` はクリックの回数。描いた後に表示中の
    /// リクエストが替わっていれば何もしない。`questions` のリクエストでは、ダブルクリックの 2 回目も
    /// 何もしない（1 回目で次の question や Submit タブに移った後の、同じ位置のクリックで続けて答えない）。
    pub(super) fn click_card(
        &mut self,
        ask_id: AskId,
        clicks: usize,
        click: CardClick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = self.transcript.front_ask().map(|(id, _)| id) == Some(ask_id);
        if !shown || (self.is_tabbed() && clicks > 1) {
            return;
        }
        match click {
            CardClick::Option(number) => self.pick(number, window, cx),
            CardClick::Confirm => self.confirm(cx),
            CardClick::Tab(question) => self.go_to_question(question, cx),
            CardClick::Finish => self.finish(cx),
        }
    }

    /// カードのクリックを `click_card` に渡す listener。
    fn on_card_click(
        ask_id: AskId,
        click: CardClick,
        cx: &mut Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |this, event: &ClickEvent, window, cx| {
            this.click_card(ask_id, event.click_count(), click, window, cx)
        })
    }

    /// カードの主ボタン（チェックリストの確定と、Submit タブの送信）。押せない間は無効。
    fn render_ask_button(
        &self,
        ask_id: AskId,
        name: String,
        label: &'static str,
        enabled: bool,
        click: CardClick,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let ui = &self.colors;
        let tint = ui.agent_blocked;
        let state = if enabled { "enabled" } else { "disabled" };
        let (background, border, foreground) = if enabled {
            (tint, tint, ui.raised_background)
        } else {
            (
                ui.raised_background,
                ui.strong_border,
                ui.inactive_foreground,
            )
        };
        tagged(
            div()
                .id(SharedString::from(name.clone()))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.0))
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(border))
                .bg(rgb(background))
                .text_color(rgb(foreground))
                .text_size(px(self.font_size * SMALL))
                .child(tagged(div().child(label), format!("{name}-label:{label}")))
                .child(
                    div()
                        .font_family(self.mono.clone())
                        .opacity(0.7)
                        .child("Enter"),
                )
                .when(enabled, |button| {
                    button
                        .cursor_pointer()
                        .on_click(Self::on_card_click(ask_id, click, cx))
                }),
            format!("{name}:{state}"),
        )
    }

    /// `multiple` の question の確定ボタン。`questions` のリクエストでは次へ進むので「Next」。
    fn render_ask_submit(&self, ask_id: AskId, cx: &mut Context<Self>) -> impl IntoElement {
        let label = if self.is_tabbed() { "Next" } else { "Submit" };
        self.render_ask_button(
            ask_id,
            format!("chat-ask-{ask_id}-submit"),
            label,
            self.can_confirm(),
            CardClick::Confirm,
            cx,
        )
    }

    /// リクエストの選択肢 1 つ分のボタン。1 段目に label と番号（`multiple` の question では
    /// 先頭にチェックボックス）、2 段目に説明。
    fn render_ask_option(
        &self,
        ask_id: AskId,
        number: usize,
        option: &AskOption,
        ask: &Ask,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let ui = &self.colors;
        let tint = ui.agent_blocked;
        let is_checked = self.checked_options().contains(&number);
        // 記録した option（`questions` のリクエストで戻ったとき）。メッセージを書いている間は、
        // 書いている option のほうを出す
        let recorded = !ask.multiple
            && self.message_option.is_none()
            && self
                .recorded()
                .is_some_and(|answer| answer.choice == AskChoice::One(number));
        let selected = if ask.multiple {
            is_checked
        } else {
            self.message_option == Some(number) || recorded
        };
        let name = format!("chat-ask-{ask_id}-option-{number}");
        // `multiple` の question では先頭にチェックボックスを出す
        let check_box = ask.multiple.then(|| {
            let state = if is_checked { "checked" } else { "unchecked" };
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(14.0))
                .rounded(px(3.0))
                .border_1()
                .border_color(rgb(if is_checked { tint } else { ui.strong_border }))
                .when(is_checked, |check_box| {
                    check_box.bg(rgb(tint)).child(
                        svg()
                            .path(Icon::Check.path())
                            .size(px(10.0))
                            .text_color(rgb(ui.raised_background)),
                    )
                })
                .child(tagged(div(), format!("{name}:{state}")))
        });
        let label = tagged(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .children(check_box)
                .child(option.label.clone())
                .child(
                    div()
                        .font_family(self.mono.clone())
                        .text_color(rgb(ui.inactive_foreground))
                        .child(number.to_string()),
                ),
            format!("{name}-label"),
        );
        let description = option.description.clone().map(|description| {
            let color = ui.inactive_foreground;
            tagged(
                div()
                    .text_size(px(self.font_size * SMALLER))
                    .text_color(rgb(color))
                    .child(description),
                // テストで色を確かめるための目印を兼ねる
                format!("{name}-description:#{color:06x}"),
            )
        });
        let border = if selected { tint } else { ui.strong_border };
        // チェックリストでメッセージを書いている間は、クリックしても変わらない
        let clickable = !(ask.multiple && self.message_option.is_some());
        tagged(
            div()
                .id(SharedString::from(name.clone()))
                .flex()
                .flex_col()
                .justify_center()
                .flex_none()
                .min_h(px(30.0))
                .py(px(4.0))
                .px(px(12.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(border))
                .bg(rgb(ui.raised_background))
                .text_size(px(self.font_size * SMALL))
                .when(clickable, |option| option.cursor_pointer())
                .child(label)
                .children(description)
                .children(recorded.then(|| tagged(div(), format!("{name}:recorded"))))
                .on_click(Self::on_card_click(ask_id, CardClick::Option(number), cx)),
            name,
        )
    }

    /// リクエストの body（解析した Markdown）。高さに上限があり、長ければカードの中で
    /// スクロールする。低いペインでは縮んで、選択肢と入力欄を押し出さない。
    pub(super) fn render_ask_body(
        &self,
        prefix: &str,
        body: &[Block],
        window: &Window,
    ) -> AnyElement {
        // カードは `Render::render` の中で組み立てるので、window の文字の見た目にはまだ
        // ルートの文字色が積まれていない。色は明示する
        let base = items::markdown_base(window.text_style(), self.colors.foreground);
        let name = format!("{prefix}-body");
        tagged(
            div()
                .id(SharedString::from(name.clone()))
                .max_h(px(self.font_size * ASK_BODY_MAX_HEIGHT))
                .overflow_y_scroll()
                .track_scroll(&self.ask_body_scroll)
                .child(self.render_markdown(body, base, &name)),
            name,
        )
        .into_any_element()
    }

    /// `questions` のリクエストのタブ 1 つ。`question` は 0 始まりで、`questions` の数なら Submit
    /// タブ。表示中なら tint の枠と背景にし、答え済みの question には check アイコンを付ける。
    fn render_question_tab(
        &self,
        ask_id: AskId,
        questions: &[Ask],
        question: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let ui = &self.colors;
        let tint = ui.agent_blocked;
        let current = question == self.ask_state.question;
        let answered = self
            .ask_state
            .answers
            .get(question)
            .is_some_and(Option::is_some);
        let (name, label, state) = match questions.get(question) {
            Some(ask) => {
                let state = match (current, answered) {
                    (true, false) => "current",
                    (true, true) => "current-answered",
                    (false, true) => "answered",
                    (false, false) => "unanswered",
                };
                let name = format!("chat-ask-{ask_id}-tab-{}", question + 1);
                (name, question_label(question, ask), state)
            }
            None => {
                let state = if current { "current" } else { "other" };
                (
                    format!("chat-ask-{ask_id}-tab-submit"),
                    "Submit".into(),
                    state,
                )
            }
        };
        tagged(
            div()
                .id(SharedString::from(name.clone()))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.0))
                .max_w(px(self.font_size * TAB_MAX_WIDTH))
                .h(px(26.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(if current { tint } else { ui.strong_border }))
                .bg(if current {
                    with_alpha(tint, TAB_TINT)
                } else {
                    rgb(ui.raised_background)
                })
                .text_size(px(self.font_size * SMALL))
                .when(!current, |tab| tab.text_color(rgb(ui.inactive_foreground)))
                .cursor_pointer()
                .children(answered.then(|| {
                    svg()
                        .path(Icon::Check.path())
                        .flex_none()
                        .size(px(12.0))
                        .text_color(rgb(tint))
                }))
                .child(tagged(
                    div().min_w(px(0.0)).truncate().child(label.clone()),
                    format!("{name}-label:{label}"),
                ))
                // 伝播は止めない（ペインのクリックで入力欄にフォーカスを戻す）
                .on_click(Self::on_card_click(ask_id, CardClick::Tab(question), cx)),
            format!("{name}:{state}"),
        )
    }

    /// `questions` のリクエストのタブの行。各 question のタブと、最後の Submit タブ。
    fn render_question_tabs(
        &self,
        ask_id: AskId,
        questions: &[Ask],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tabs = (0..=questions.len())
            .map(|question| self.render_question_tab(ask_id, questions, question, cx))
            .collect::<Vec<_>>();
        div()
            .flex()
            .flex_wrap()
            .flex_none()
            .gap(px(6.0))
            .children(tabs)
            .into_any_element()
    }

    /// Submit タブ: question ごとの答えの一覧と送信ボタン。一覧は長ければカードの中でスクロールする。
    fn render_submit_tab(
        &self,
        ask_id: AskId,
        questions: &[Ask],
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let ui = &self.colors;
        let small = px(self.font_size * SMALL);
        let prefix = format!("chat-ask-{ask_id}");
        let rows = questions.iter().enumerate().map(|(index, question)| {
            let number = index + 1;
            let label = question_label(index, question);
            let answer = self.ask_state.answers.get(index).and_then(Option::as_ref);
            let text = answer.map_or_else(
                || "Not answered".to_string(),
                |answer| answer_text(question, answer),
            );
            tagged(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(relative(0.3))
                                    .truncate()
                                    .text_size(small)
                                    .text_color(rgb(ui.inactive_foreground))
                                    .child(label),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(question.title.clone()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(small)
                            .when(answer.is_none(), |row| {
                                row.text_color(rgb(ui.inactive_foreground))
                            })
                            .child(text.clone()),
                    ),
                format!("{prefix}-summary-{number}:{text}"),
            )
        });
        let name = format!("{prefix}-summary");
        let summary = tagged(
            div()
                .id(SharedString::from(name.clone()))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .max_h(px(self.font_size * ASK_BODY_MAX_HEIGHT))
                .overflow_y_scroll()
                .track_scroll(&self.ask_body_scroll)
                .children(rows),
            name,
        );
        let button = self.render_ask_button(
            ask_id,
            format!("{prefix}-finish"),
            "Submit",
            self.all_answered(),
            CardClick::Finish,
            cx,
        );
        vec![
            summary.into_any_element(),
            div().flex().flex_none().child(button).into_any_element(),
        ]
    }

    /// 表示中のリクエストのカード。`questions` のリクエストなら先頭にタブの行を出し、表示中の
    /// question か Submit タブを描く。
    pub(super) fn render_ask(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (ask_id, request) = self.transcript.front_ask()?;
        let ui = &self.colors;
        let tint = ui.agent_blocked;
        let prefix = format!("chat-ask-{ask_id}");
        let tabbed = request.is_tabbed();
        let tabs = tabbed.then(|| self.render_question_tabs(ask_id, request.questions(), cx));
        let (content, shrinks) = match self.shown_question() {
            Some(ask) => {
                let body = self.transcript.front_ask_body(self.ask_state.question);
                let shrinks = stacks_options(ask) || !body.is_empty();
                // `questions` のリクエストでは header をタブに出すので、チップにしない
                (
                    self.render_question(ask_id, ask, !tabbed, body, window, cx),
                    shrinks,
                )
            }
            None => (
                self.render_submit_tab(ask_id, request.questions(), cx),
                true,
            ),
        };
        Some(
            tagged(
                div()
                    .flex()
                    .flex_col()
                    // 縦に並べた列や body（Submit タブの一覧）が縮めるよう、カードも中身より小さく
                    // なれるようにする。どちらも無ければ横並びのボタンは縮められないので縮めない（中身が
                    // 枠からはみ出さない）。body があれば縮むのは body（縦の列もあれば列も）で、横並びの
                    // ボタンは、body が 0 まで縮んでも足りない低いペインでは枠からはみ出す。
                    //
                    // タブの行のあるカードはいつも縮め、タブが多くても入力欄を押し出さない
                    .when(shrinks || tabbed, |card| card.min_h(px(0.0)))
                    .gap(px(10.0))
                    .mx(px(TRANSCRIPT_PADDING))
                    .mb(px(10.0))
                    .p(px(14.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(rgb(tint))
                    .bg(with_alpha(tint, ASK_TINT))
                    .children(tabs)
                    .children(content)
                    .children(
                        self.message_option
                            .map(|option| tagged(div(), format!("{prefix}-message:{option}"))),
                    )
                    // テストで色を確かめるための目印
                    .child(tagged(div(), format!("{prefix}-tint:#{tint:06x}"))),
                prefix,
            )
            .into_any_element(),
        )
    }

    /// question 1 つ分の中身: header のチップ（`header_chip` のとき）、タイトルの行、入力、説明、
    /// body、選択肢と確定ボタン。
    fn render_question(
        &self,
        ask_id: AskId,
        ask: &Ask,
        header_chip: bool,
        body: &[Block],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let ui = &self.colors;
        let tint = ui.agent_blocked;
        let prefix = &format!("chat-ask-{ask_id}");
        let small = px(self.font_size * SMALL);
        let stacked = stacks_options(ask);
        let body_element = (!body.is_empty()).then(|| self.render_ask_body(prefix, body, window));
        let options = ask
            .options
            .iter()
            .enumerate()
            .map(|(index, option)| self.render_ask_option(ask_id, index + 1, option, ask, cx))
            .collect::<Vec<_>>();
        let submit = ask.multiple.then(|| self.render_ask_submit(ask_id, cx));
        // 確定ボタンは、横並びなら選択肢に続けて置き、縦に並べてスクロールする列なら列の外（下）に
        // 置いて、スクロールしなくても見えるようにする
        let (submit_in_row, submit_below) = if stacked {
            (None, submit)
        } else {
            (submit, None)
        };
        let options = div()
            .flex()
            .gap(px(8.0))
            .children(options)
            .children(submit_in_row);
        // 説明があれば縦に並べて幅いっぱいに折り返す。長くなる列はカードの中でスクロールし、
        // 低いペインでは縮んで入力欄を押し出さない（スクロールする要素は中身より小さくなれる）
        let options = if stacked {
            let name = format!("{prefix}-options");
            tagged(
                options
                    .id(SharedString::from(name.clone()))
                    .flex_col()
                    .max_h(px(self.font_size * ASK_OPTIONS_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .track_scroll(&self.ask_scroll),
                name,
            )
            .into_any_element()
        } else {
            options.flex_wrap().into_any_element()
        };
        // header はタイトルの行の上に、自分の行で出す（タイトルと幅を取り合わない）。
        // 長ければカードの幅で 1 行に切り詰める
        let header = ask.header.as_ref().filter(|_| header_chip).map(|header| {
            div()
                .flex()
                .child(tagged(
                    self.chip().truncate().child(header.clone()),
                    format!("{prefix}-header:{header}"),
                ))
                .into_any_element()
        });
        let title = tagged(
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
                // 残りの幅を取って tool を右端に寄せ、長ければ折り返す（文字は折り返さない
                // 幅より縮まないので、`min_w(0)` で縮められるようにする）。tool は縮めず、
                // 長ければ行の 3 割で切り詰めて、タイトルの幅を残す
                .child(tagged(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(ask.title.clone()),
                    format!("{prefix}-title-text"),
                ))
                .children(ask.tool.as_ref().map(|tool| {
                    tagged(
                        div()
                            .flex_none()
                            .max_w(relative(0.3))
                            .truncate()
                            .text_size(small)
                            .text_color(rgb(ui.inactive_foreground))
                            .child(tool.clone()),
                        format!("{prefix}-tool:{tool}"),
                    )
                })),
            format!("{prefix}-title"),
        )
        .into_any_element();
        let input = ask.input.as_ref().map(|input| {
            tagged(
                self.prose().code_block(input, self.font_size * SMALL),
                format!("{prefix}-input"),
            )
            .into_any_element()
        });
        let description = ask.description.clone().map(|description| {
            tagged(
                div()
                    .text_size(small)
                    .text_color(rgb(ui.inactive_foreground))
                    .child(description),
                format!("{prefix}-description"),
            )
            .into_any_element()
        });
        header
            .into_iter()
            .chain([title])
            .chain(input)
            .chain(description)
            .chain(body_element)
            .chain([options])
            .chain(
                submit_below
                    .map(|submit| div().flex().flex_none().child(submit).into_any_element()),
            )
            .collect()
    }
}

/// 選択肢を縦に並べるか（説明のある選択肢が 1 つでもあれば並べる）。
pub(super) fn stacks_options(ask: &Ask) -> bool {
    ask.options
        .iter()
        .any(|option| option.description.is_some())
}

/// タブと Submit タブの一覧に出す question のラベル: header、無ければ番号（1 始まり）。
fn question_label(index: usize, question: &Ask) -> String {
    question
        .header
        .clone()
        .unwrap_or_else(|| (index + 1).to_string())
}

/// 記録した答えの文: option の label（複数なら `, ` でつなぐ）と、あればメッセージ。
fn answer_text(question: &Ask, answer: &AskAnswer) -> String {
    let options = match &answer.choice {
        AskChoice::One(option) => std::slice::from_ref(option),
        AskChoice::Many(options) => options.as_slice(),
    };
    let labels = options
        .iter()
        .filter_map(|option| question.options.get(option.checked_sub(1)?))
        .map(|option| option.label.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    match &answer.message {
        Some(message) => format!("{labels} — {message}"),
        None => labels,
    }
}
