//! リクエスト（`view:ask`）のカード: 選択肢を選ぶ・チェックする・メッセージを付けて答える操作と、
//! カードの描画。

use gpui::{
    AnyElement, Context, FontWeight, KeyDownEvent, ScrollHandle, SharedString, Window, div,
    prelude::*, px, relative, rgb, svg,
};

use super::{
    ASK_BODY_MAX_HEIGHT, ASK_OPTIONS_MAX_HEIGHT, ASK_TINT, ChatView, SMALL, SMALLER,
    TRANSCRIPT_PADDING, items,
};
use crate::chat::markdown::Block;
use crate::chat::{Ask, AskChoice, AskId, AskOption, ChatEvent};
use crate::icons::Icon;
use crate::ui::{tagged, with_alpha};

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
        // `multiple` のリクエストでは、押し続けたときのリピートでチェックを行き来させず、
        // Enter で次のリクエストにまで答えない
        if event.is_held && self.shows_checklist() {
            return;
        }
        if keystroke.key == "enter" {
            self.confirm(cx);
        } else if let Ok(option) = keystroke.key.parse::<usize>()
            && option >= 1
        {
            // リクエストの option を数字キーで選ぶ
            self.pick(option, window, cx);
        }
    }

    /// 表示中の question（リクエストの番号と、その question）。
    pub(super) fn shown_question(&self) -> Option<(AskId, &Ask)> {
        let (ask_id, request) = self.transcript.front_ask()?;
        Some((ask_id, request.questions().first()?))
    }

    /// 表示中のリクエストの `option`（1 始まり）を選ぶ。
    /// `multiple` のリクエストでは option のチェックを切り替える。
    pub(super) fn pick(&mut self, option: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((ask_id, ask)) = self.shown_question() else {
            return;
        };
        let Some(picked) = option
            .checked_sub(1)
            .and_then(|index| ask.options.get(index))
        else {
            return;
        };
        if ask.multiple {
            self.toggle_check(ask_id, option, cx);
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
            self.answer(AskChoice::One(option), None, cx);
        }
    }

    /// `multiple` のリクエスト `ask` の `option` のチェックを切り替える（昇順を保つ）。
    /// メッセージを書いている間は変えない（Esc でチェックリストに戻ってから）。
    pub(super) fn toggle_check(&mut self, ask: AskId, option: usize, cx: &mut Context<Self>) {
        if self.message_option.is_some() {
            return;
        }
        let mut checked = self.checked_options().to_vec();
        match checked.binary_search(&option) {
            Ok(index) => {
                checked.remove(index);
            }
            Err(index) => checked.insert(index, option),
        }
        self.checked = Some((ask, checked));
        cx.notify();
    }

    /// 表示中のリクエストが `multiple`（チェックリスト）か。
    pub(super) fn shows_checklist(&self) -> bool {
        self.shown_question().is_some_and(|(_, ask)| ask.multiple)
    }

    /// 表示中の `multiple` のリクエストでチェックしている option（昇順）。答えた・取り消された
    /// リクエストのチェックは、番号が違うので残っていても使わない。
    pub(super) fn checked_options(&self) -> &[usize] {
        match (&self.checked, self.shown_question()) {
            (Some((ask, checked)), Some((shown, _))) if *ask == shown => checked,
            _ => &[],
        }
    }

    /// `multiple` のリクエストを送れるか（答えを待つ間の Enter とカードの送信ボタン）。
    /// チェックがあり、メッセージを書いていないとき。
    pub(super) fn can_confirm(&self) -> bool {
        self.shows_checklist()
            && !self.checked_options().is_empty()
            && self.message_option.is_none()
    }

    /// `multiple` のリクエストにチェックした option で答える。チェックした中に message の option が
    /// あれば、先にメッセージを聞く（入力欄の Enter で答える）。
    pub(super) fn confirm(&mut self, cx: &mut Context<Self>) {
        if !self.can_confirm() {
            return;
        }
        let Some((_, ask)) = self.shown_question() else {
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
            None => self.answer(AskChoice::Many(checked.to_vec()), None, cx),
        }
    }

    pub(super) fn answer(
        &mut self,
        choice: AskChoice,
        message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(ask) = self.transcript.answer() {
            cx.emit(ChatEvent::Answer {
                ask,
                choice,
                message,
            });
        }
        self.reset_ask_scroll();
        self.leave_message(cx);
        cx.notify();
    }

    /// メッセージを書いているとき、それを付けて答える option。1 つだけ選ぶリクエストではメッセージを
    /// 書いている option、`multiple` のリクエストではチェックした option すべて。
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

    /// 次に出すリクエストの選択肢と body を先頭から見せる。
    pub(super) fn reset_ask_scroll(&mut self) {
        self.ask_scroll = ScrollHandle::new();
        self.ask_body_scroll = ScrollHandle::new();
    }

    /// メッセージを書くのをやめ、書きかけを捨てる（本文は `sync_composer` が戻す）。
    pub(super) fn leave_message(&mut self, cx: &mut Context<Self>) {
        self.message_option = None;
        self.sync_composer(cx);
    }

    /// `multiple` のリクエストのカードの送信ボタン。送れない間は無効。
    pub(super) fn render_ask_submit(
        &self,
        prefix: &str,
        tint: u32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let ui = &self.colors;
        let enabled = self.can_confirm();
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
                .id(SharedString::from(format!("{prefix}-submit")))
                .flex()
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
                .child("Submit")
                .child(
                    div()
                        .font_family(self.mono.clone())
                        .opacity(0.7)
                        .child("Enter"),
                )
                .when(enabled, |button| {
                    button
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.confirm(cx)))
                }),
            format!("{prefix}-submit:{state}"),
        )
    }

    /// リクエストの選択肢 1 つ分のボタン。1 段目に label と番号（`multiple` のリクエストでは
    /// 先頭にチェックボックス）、2 段目に説明。
    pub(super) fn render_ask_option(
        &self,
        prefix: &str,
        number: usize,
        option: &AskOption,
        ask: &Ask,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let ui = &self.colors;
        let tint = ui.agent_blocked;
        let is_checked = self.checked_options().contains(&number);
        let selected = if ask.multiple {
            is_checked
        } else {
            self.message_option == Some(number)
        };
        let name = format!("{prefix}-option-{number}");
        // `multiple` のリクエストでは先頭にチェックボックスを出す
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
                .on_click(cx.listener(move |this, _, window, cx| this.pick(number, window, cx))),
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

    pub(super) fn render_ask(
        &self,
        ask_id: AskId,
        ask: &Ask,
        body: &[Block],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ui = &self.colors;
        let tint = ui.agent_blocked;
        let prefix = format!("chat-ask-{ask_id}");
        let small = px(self.font_size * SMALL);
        let stacked = stacks_options(ask);
        let has_body = !body.is_empty();
        let body_element = has_body.then(|| self.render_ask_body(&prefix, body, window));
        let options = ask
            .options
            .iter()
            .enumerate()
            .map(|(index, option)| self.render_ask_option(&prefix, index + 1, option, ask, cx))
            .collect::<Vec<_>>();
        let submit = ask
            .multiple
            .then(|| self.render_ask_submit(&prefix, tint, cx));
        // 送信ボタンは、横並びなら選択肢に続けて置き、縦に並べてスクロールする列なら列の外（下）に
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
        tagged(
            div()
                .flex()
                .flex_col()
                // 縦に並べた列や body が縮めるよう、カードも中身より小さくなれるようにする。
                // どちらも無ければ横並びのボタンは縮められないので縮めない（中身が枠からはみ出さ
                // ない）。body があれば縮むのは body（縦の列もあれば列も）で、横並びのボタンは、body が
                // 0 まで縮んでも足りない低いペインでは枠からはみ出す
                .when(stacked || has_body, |card| card.min_h(px(0.0)))
                .gap(px(10.0))
                .mx(px(TRANSCRIPT_PADDING))
                .mb(px(10.0))
                .p(px(14.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(rgb(tint))
                .bg(with_alpha(tint, ASK_TINT))
                // header はタイトルの行の上に、自分の行で出す（タイトルと幅を取り合わない）。
                // 長ければカードの幅で 1 行に切り詰める
                .children(ask.header.as_ref().map(|header| {
                    div().flex().child(tagged(
                        self.chip().truncate().child(header.clone()),
                        format!("{prefix}-header:{header}"),
                    ))
                }))
                .child(tagged(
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
                ))
                .children(ask.input.as_ref().map(|input| {
                    tagged(
                        self.prose().code_block(input, self.font_size * SMALL),
                        format!("{prefix}-input"),
                    )
                }))
                .children(ask.description.clone().map(|description| {
                    tagged(
                        div()
                            .text_size(small)
                            .text_color(rgb(ui.inactive_foreground))
                            .child(description),
                        format!("{prefix}-description"),
                    )
                }))
                .children(body_element)
                .child(options)
                .children(submit_below.map(|submit| div().flex().flex_none().child(submit)))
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
}

/// 選択肢を縦に並べるか（説明のある選択肢が 1 つでもあれば並べる）。
pub(super) fn stacks_options(ask: &Ask) -> bool {
    ask.options
        .iter()
        .any(|option| option.description.is_some())
}
