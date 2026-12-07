//! transcript の項目（メッセージ・tool・diff・todo）の描画。

use gpui::{
    AnyElement, Context, Div, FontStyle, FontWeight, Hsla, SharedString, StyledText, TextRun,
    TextStyle, Window, div, font, prelude::*, px, relative, rgb, svg,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthChar;

use super::{CARD_RADIUS, ChatView, SMALL, TRANSCRIPT_PADDING};
use crate::chat::diff::{Diff, DiffLine};
use crate::chat::markdown::{Block, Marker, Span};
use crate::chat::transcript::{Rendered, todo_progress};
use crate::chat::{
    ChatItem, DiffItem, ItemId, MAX_LINES, TodoItem, TodoStatus, ToolCall, ToolStatus, UserMessage,
};
use crate::icons::Icon;
use crate::theme::UiColors;
use crate::ui::{tagged, with_alpha};

/// transcript の項目の間隔。
const ITEM_GAP: f32 = 14.0;
/// diff の追加・削除の行に敷く色の濃さ。
const DIFF_TINT: f32 = 0.12;

impl ChatView {
    /// transcript の `index` 番目の項目。
    pub(super) fn render_entry(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entry) = self.transcript.entries().get(index) else {
            return div().into_any_element();
        };
        let prefix = format!("chat-item-{}", entry.id);
        let body = match (&entry.item, &entry.rendered) {
            (ChatItem::User(message), _) => self.render_user(message, &prefix),
            (ChatItem::Assistant(_), Rendered::Markdown(blocks)) => {
                self.render_assistant(blocks, &prefix, window)
            }
            (ChatItem::Tool(tool), _) => {
                self.render_tool(entry.id, tool, entry.expanded, &prefix, cx)
            }
            (ChatItem::Diff(item), Rendered::Diff(diff)) => {
                self.render_diff(entry.id, item, diff, &prefix, cx)
            }
            (ChatItem::Todo(items), _) => self.render_todo(items, &prefix),
            // Transcript が項目の種類に合わせて作るので、ほかの組み合わせは無い
            (ChatItem::Assistant(_) | ChatItem::Diff(_), _) => div().into_any_element(),
        };
        div()
            .w_full()
            .px(px(TRANSCRIPT_PADDING))
            .pb(px(ITEM_GAP))
            .child(body)
            .into_any_element()
    }

    fn render_user(&self, message: &UserMessage, prefix: &str) -> AnyElement {
        let ui = &self.colors;
        let chips = message.attachments.iter().enumerate().map(|(index, name)| {
            tagged(
                self.chip().child(name.clone()),
                format!("{prefix}-chip-{}:{name}", index + 1),
            )
        });
        div()
            .flex()
            .justify_end()
            .child(tagged(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .max_w(relative(0.8))
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(rgb(ui.strong_border))
                    .bg(rgb(ui.overlay_background))
                    .child(message.text.clone())
                    .when(!message.attachments.is_empty(), |bubble| {
                        bubble.child(div().flex().flex_wrap().gap(px(6.0)).children(chips))
                    }),
                format!("{prefix}-user"),
            ))
            .into_any_element()
    }

    fn render_assistant(&self, blocks: &[Block], prefix: &str, window: &Window) -> AnyElement {
        let base = markdown_base(window.text_style(), self.colors.foreground);
        tagged(
            self.render_markdown(blocks, base, prefix),
            format!("{prefix}-assistant"),
        )
        .into_any_element()
    }

    /// Markdown のブロックの列（assistant の項目とリクエストの body）。`base` は文字の土台の
    /// 見た目で、[`markdown_base`] で作る。コードブロックには `{prefix}-code-N`、ブロックの列には
    /// 土台の色の `{prefix}-color:#rrggbb` の目印を付ける（呼ぶ側が外側に別の目印を付けられる
    /// よう、列は 1 段内側の要素にする）。
    pub(super) fn render_markdown(&self, blocks: &[Block], base: TextStyle, prefix: &str) -> Div {
        let prose = self.prose();
        let color = marker_hex(base.color);
        let mut code_blocks = 0;
        let children = blocks.iter().map(|block| match block {
            Block::Paragraph(spans) | Block::Heading { spans, .. } => prose
                .paragraph(spans, &block_style(block, &base, &self.colors))
                .into_any_element(),
            Block::Code { text, .. } => {
                code_blocks += 1;
                tagged(
                    prose.code_block(text, self.font_size),
                    format!("{prefix}-code-{code_blocks}"),
                )
                .into_any_element()
            }
            Block::ListItem {
                depth,
                marker,
                spans,
            } => {
                let marker = match marker {
                    Marker::Bullet => "•".to_string(),
                    Marker::Number(number) => format!("{number}."),
                };
                div()
                    .flex()
                    .gap(px(8.0))
                    .pl(px(*depth as f32 * 16.0))
                    .child(
                        div()
                            .flex_none()
                            .text_color(rgb(self.colors.inactive_foreground))
                            .child(marker),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(prose.paragraph(spans, &base)),
                    )
                    .into_any_element()
            }
            Block::Quote(spans) => div()
                .pl(px(12.0))
                .child(prose.paragraph(spans, &block_style(block, &base, &self.colors)))
                .into_any_element(),
            Block::Rule => div()
                .h(px(1.0))
                .bg(rgb(self.colors.bar_border))
                .into_any_element(),
        });
        let column = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .line_height(relative(1.6))
            .children(children.collect::<Vec<_>>());
        // テストで、run に渡した土台の色を確かめるための目印
        div().child(tagged(column, format!("{prefix}-color:{color}")))
    }

    fn render_tool(
        &self,
        item: ItemId,
        tool: &ToolCall,
        expanded: bool,
        prefix: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ui = &self.colors;
        let (status, status_name) = match tool.status {
            ToolStatus::Running => (ui.agent_working, "running"),
            ToolStatus::Done => (ui.agent_done, "done"),
            ToolStatus::Error => (ui.error, "error"),
        };
        let small = px(self.font_size * SMALL);
        let row = tagged(
            div()
                .id(SharedString::from(format!("{prefix}-tool")))
                .flex()
                .items_center()
                .gap(px(10.0))
                .text_size(small)
                .when(tool.output.is_some(), |row| row.cursor_pointer())
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(item, cx)))
                .child(tagged(
                    div()
                        .flex_none()
                        .size(px(6.0))
                        .rounded(px(3.0))
                        .bg(rgb(status)),
                    format!("{prefix}-status:{status_name}"),
                ))
                .child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::MEDIUM)
                        .child(tool.name.clone()),
                )
                .children(tool.summary.clone().map(|summary| {
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .font_family(self.mono.clone())
                        .text_color(rgb(ui.inactive_foreground))
                        .child(summary)
                }))
                .child(div().flex_1())
                .children(self.render_links(Some(item), &tool.links, prefix, cx)),
            format!("{prefix}-tool"),
        );
        let output = tool.output.as_ref().filter(|_| expanded).map(|output| {
            let lines: Vec<&str> = output.lines().collect();
            let hidden = lines.len().saturating_sub(MAX_LINES);
            let shown = &lines[..lines.len().min(MAX_LINES)];
            tagged(
                self.prose()
                    .code_block(&shown.join("\n"), self.font_size * SMALL)
                    .children((hidden > 0).then(|| more_lines(hidden, prefix, ui))),
                format!("{prefix}-output:{}", shown.len()),
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(row)
            .children(output)
            .into_any_element()
    }

    fn render_diff(
        &self,
        id: ItemId,
        item: &DiffItem,
        diff: &Diff,
        prefix: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ui = &self.colors;
        let small = px(self.font_size * SMALL);
        let Diff {
            lines,
            added,
            removed,
            hidden,
        } = diff;
        let header = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .px(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(rgb(ui.bar_border))
            .text_size(small)
            .child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .font_family(self.mono.clone())
                    .child(item.path.clone()),
            )
            .child(tagged(
                div()
                    .flex()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_color(rgb(ui.diff_added))
                            .child(format!("+{added}")),
                    )
                    .child(
                        div()
                            .text_color(rgb(ui.diff_removed))
                            .child(format!("−{removed}")),
                    ),
                format!("{prefix}-counts:+{added}-{removed}"),
            ))
            .child(div().flex_1())
            .children(self.render_links(Some(id), &item.links, prefix, cx));
        let rows = lines.iter().map(|line| {
            let (number, sign, text, tint) = match line {
                DiffLine::Context { number, text } => (Some(*number), " ", text.as_str(), None),
                DiffLine::Added { number, text } => {
                    (Some(*number), "+", text.as_str(), Some(ui.diff_added))
                }
                DiffLine::Removed { number, text } => {
                    (Some(*number), "-", text.as_str(), Some(ui.diff_removed))
                }
                DiffLine::Gap => (None, " ", "⋯", None),
            };
            div()
                .flex()
                .gap(px(10.0))
                .px(px(12.0))
                .when_some(tint, |row, tint| row.bg(with_alpha(tint, DIFF_TINT)))
                .child(
                    div()
                        .flex_none()
                        .w(px(40.0))
                        .text_color(rgb(ui.inactive_foreground))
                        .child(number.map(|number| number.to_string()).unwrap_or_default()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(rgb(tint.unwrap_or(ui.inactive_foreground)))
                        .child(sign),
                )
                .child(div().min_w(px(0.0)).child(text.to_string()))
        });
        tagged(
            div()
                .flex()
                .flex_col()
                .rounded(px(CARD_RADIUS))
                .border_1()
                .border_color(rgb(ui.strong_border))
                .overflow_hidden()
                .child(header)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .py(px(6.0))
                        .font_family(self.mono.clone())
                        .text_size(small)
                        .children(rows)
                        .children((*hidden > 0).then(|| more_lines(*hidden, prefix, ui))),
                ),
            format!("{prefix}-diff"),
        )
        .into_any_element()
    }

    fn render_todo(&self, items: &[TodoItem], prefix: &str) -> AnyElement {
        let ui = &self.colors;
        let (done, total) = todo_progress(items);
        let rows = items.iter().enumerate().map(|(index, item)| {
            let (icon_name, color, name) = match item.status {
                TodoStatus::Done => (Icon::Check, ui.agent_done, "done"),
                TodoStatus::InProgress => (Icon::Spinner, ui.agent_working, "in_progress"),
                TodoStatus::Pending => (Icon::Circle, ui.inactive_foreground, "pending"),
            };
            tagged(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        svg()
                            .path(icon_name.path())
                            .flex_none()
                            .size(px(13.0))
                            .text_color(rgb(color)),
                    )
                    .child(
                        div()
                            .when(item.status == TodoStatus::Done, |text| {
                                text.text_color(rgb(ui.inactive_foreground)).line_through()
                            })
                            .child(item.text.clone()),
                    ),
                format!("{prefix}-todo-{}:{name}", index + 1),
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .px(px(14.0))
            .py(px(10.0))
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(rgb(ui.strong_border))
            .child(tagged(
                div()
                    .text_size(px(self.font_size * SMALL))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(ui.inactive_foreground))
                    .child(format!("TODO · {done} / {total}")),
                format!("{prefix}-todo:{done}/{total}"),
            ))
            .children(rows)
            .into_any_element()
    }

    /// 本文の文字を描く道具。
    pub(super) fn prose(&self) -> Prose<'_> {
        Prose {
            mono: &self.mono,
            colors: &self.colors,
        }
    }
}

/// 上限を超えて出さなかった行の数。
fn more_lines(hidden: usize, prefix: &str, ui: &UiColors) -> impl IntoElement {
    tagged(
        div()
            .px(px(12.0))
            .text_color(rgb(ui.inactive_foreground))
            .child(format!("… {hidden} more lines")),
        format!("{prefix}-more:{hidden}"),
    )
}

/// 本文の文字（段落・コード）を描く道具。
pub(super) struct Prose<'a> {
    mono: &'a SharedString,
    colors: &'a UiColors,
}

impl Prose<'_> {
    /// 見た目の違う文字の並び（inline code・強調）を、`base` の見た目の 1 つの段落として描く。
    fn paragraph(&self, spans: &[Span], base: &TextStyle) -> StyledText {
        let code_background = rgb(self.colors.overlay_background).into();
        let (text, runs) = text_runs(spans, base, self.mono, code_background);
        StyledText::new(text).with_runs(runs)
    }

    /// 等幅の文字の箱（コードブロック・tool の output・リクエストの入力）。
    pub(super) fn code_block(&self, code: &str, size: f32) -> gpui::Div {
        div()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(self.colors.bar_border))
            .bg(rgb(self.colors.bar_background))
            .font_family(self.mono.clone())
            .text_size(px(size))
            .child(code.to_string())
    }
}

/// Markdown の文字の土台の見た目。`window_style` の色を `foreground` にする。run は文字の色を
/// 焼き込むので、まだ文字色が積まれていない所（`Render::render` の中で組み立てるリクエストの
/// カード）でも、テーマの前景色で描けるようにする。
pub(super) fn markdown_base(window_style: TextStyle, foreground: u32) -> TextStyle {
    TextStyle {
        color: rgb(foreground).into(),
        ..window_style
    }
}

/// 目印に書く色の `#rrggbb`（テストで、テーマの `u32` の色と `{:06x}` で比べる）。
fn marker_hex(color: Hsla) -> String {
    let rgba = gpui::Rgba::from(color);
    let byte = |channel: f32| (channel * 255.0).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        byte(rgba.r),
        byte(rgba.g),
        byte(rgba.b)
    )
}

/// ブロックの文字の土台の見た目。見出しは太く、引用は薄い色にする。run は親の要素の文字の
/// 見た目を上書きするので、親の div ではなくここで決めて run に渡す。
fn block_style(block: &Block, base: &TextStyle, colors: &UiColors) -> TextStyle {
    match block {
        Block::Heading { .. } => TextStyle {
            font_weight: FontWeight::BOLD,
            ..base.clone()
        },
        Block::Quote(_) => TextStyle {
            color: rgb(colors.inactive_foreground).into(),
            ..base.clone()
        },
        _ => base.clone(),
    }
}

/// `spans` の文字と、その見た目の run。`base` の見た目（太さ・色）に、span の見た目を重ねる。
/// run を渡すと親の要素の文字の見た目は効かないので、見出しや引用の見た目も `base` で渡す。
fn text_runs(
    spans: &[Span],
    base: &TextStyle,
    mono: &SharedString,
    code_background: Hsla,
) -> (String, Vec<TextRun>) {
    let mut text = String::new();
    let mut runs = Vec::with_capacity(spans.len());
    for span in spans {
        text.push_str(&span.text);
        let mut run = base.to_run(span.text.len());
        if span.code {
            run.font = font(mono.clone());
            run.font.weight = base.font_weight;
            run.background_color = Some(code_background);
        }
        if span.strong {
            run.font.weight = FontWeight::BOLD;
        }
        if span.emphasis {
            for (len, wide) in split_wide(&span.text) {
                let mut part = TextRun { len, ..run.clone() };
                if !wide {
                    part.font.style = FontStyle::Italic;
                }
                runs.push(part);
            }
        } else {
            runs.push(run);
        }
    }
    (text, runs)
}

/// `text` を全角文字の連続とそれ以外の連続に分けた、バイト長と全角か。強調の中の全角文字を
/// 立体で描くために使う。結合文字は前の文字と分けない。
///
/// gpui 0.2.2 が Linux で使う cosmic-text 0.14 は、フォールバック先を同じ style のフォントに限る。
/// CJK フォントは普通は斜体を持たないので、斜体のままだと豆腐になる（pop-os/cosmic-text#114）。
/// gpui が cosmic-text 0.17 以降を使うようになれば、この回避策は要らない。
fn split_wide(text: &str) -> Vec<(usize, bool)> {
    let mut parts: Vec<(usize, bool)> = Vec::new();
    for grapheme in text.graphemes(true) {
        let wide = grapheme.chars().next().and_then(|c| c.width()) == Some(2);
        match parts.last_mut() {
            Some((len, last)) if *last == wide => *len += grapheme.len(),
            _ => parts.push((grapheme.len(), wide)),
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str, code: bool, strong: bool, emphasis: bool) -> Span {
        Span {
            text: text.into(),
            code,
            strong,
            emphasis,
        }
    }

    #[test]
    fn headings_are_bold_and_quotes_are_muted() {
        let colors = crate::theme::Theme::default().ui;
        let base = TextStyle::default();
        let heading = Block::Heading {
            level: 1,
            spans: vec![],
        };
        assert_eq!(
            block_style(&heading, &base, &colors).font_weight,
            FontWeight::BOLD
        );
        let quote = block_style(&Block::Quote(vec![]), &base, &colors);
        assert_eq!(quote.color, Hsla::from(rgb(colors.inactive_foreground)));
        assert_eq!(quote.font_weight, base.font_weight);
        let paragraph = block_style(&Block::Paragraph(vec![]), &base, &colors);
        assert_eq!(paragraph.font_weight, base.font_weight);
        assert_eq!(paragraph.color, base.color);
    }

    #[test]
    fn markdown_base_uses_the_foreground() {
        let window_style = TextStyle {
            font_weight: FontWeight::BOLD,
            ..TextStyle::default()
        };
        let base = markdown_base(window_style.clone(), 0x123456);
        assert_eq!(base.color, Hsla::from(rgb(0x123456)));
        // 色のほかは window の見た目のまま
        assert_eq!(
            TextStyle {
                color: window_style.color,
                ..base
            },
            window_style
        );
    }

    #[test]
    fn runs_follow_the_spans_and_the_base_style() {
        let mono = SharedString::from("Mono");
        let background: Hsla = rgb(0x111111).into();
        let base = TextStyle {
            font_weight: FontWeight::BOLD,
            color: rgb(0x808080).into(),
            ..TextStyle::default()
        };
        let (text, runs) = text_runs(
            &[
                span("a ", false, false, false),
                span("code", true, false, false),
                span("é", false, false, true),
            ],
            &base,
            &mono,
            background,
        );
        assert_eq!(text, "a codeé");
        assert_eq!(
            runs.iter().map(|run| run.len).collect::<Vec<_>>(),
            [2, 4, "é".len()]
        );
        // 見出しの太さや引用の色は、どの run にも効く
        assert!(runs.iter().all(|run| run.font.weight == FontWeight::BOLD));
        assert!(runs.iter().all(|run| run.color == base.color));
        assert_eq!(runs[1].font.family, mono);
        assert_eq!(runs[1].background_color, Some(background));
        assert_eq!(runs[0].background_color, None);
        assert_eq!(runs[2].font.style, FontStyle::Italic);
        let (_, plain) = text_runs(
            &[span("x", false, true, false)],
            &TextStyle::default(),
            &mono,
            background,
        );
        assert_eq!(plain[0].font.weight, FontWeight::BOLD);
    }

    /// `span` の run の長さと、斜体か。
    fn run_styles(span: Span) -> Vec<(usize, FontStyle)> {
        let background = rgb(0x111111).into();
        let (text, runs) = text_runs(
            std::slice::from_ref(&span),
            &TextStyle::default(),
            &"Mono".into(),
            background,
        );
        assert_eq!(text, span.text);
        runs.iter().map(|run| (run.len, run.font.style)).collect()
    }

    #[test]
    fn wide_characters_in_emphasis_stay_upright() {
        use FontStyle::{Italic, Normal};
        let cases: [(&str, &[(usize, FontStyle)]); 7] = [
            ("ab", &[(2, Italic)]),
            ("日本", &[(6, Normal)]),
            ("日a", &[(3, Normal), (1, Italic)]),
            ("a日", &[(1, Italic), (3, Normal)]),
            ("a日本b", &[(1, Italic), (6, Normal), (1, Italic)]),
            // 段落の中の改行は span に "\n" として入る
            ("日\n本", &[(3, Normal), (1, Italic), (3, Normal)]),
            // ターミナルと同じく、幅 1 の文字は全角として扱わない
            ("①ｱ", &[(6, Italic)]),
        ];
        for (text, expected) in cases {
            assert_eq!(
                run_styles(span(text, false, false, true)),
                expected,
                "{text:?}"
            );
        }
        // 強調でなければ分けない
        assert_eq!(
            run_styles(span("a日本b", false, false, false)),
            [(8, Normal)]
        );
    }

    #[test]
    fn emphasis_is_split_at_grapheme_boundaries() {
        assert_eq!(
            run_styles(span("か\u{3099}e\u{301}", false, false, true)),
            [
                ("か\u{3099}".len(), FontStyle::Normal),
                ("e\u{301}".len(), FontStyle::Italic)
            ]
        );
    }

    #[test]
    fn split_emphasis_keeps_the_other_styles() {
        let mono = SharedString::from("Mono");
        let background: Hsla = rgb(0x111111).into();
        let base = TextStyle {
            color: rgb(0x808080).into(),
            ..TextStyle::default()
        };
        let (_, runs) = text_runs(&[span("a日", true, true, true)], &base, &mono, background);
        assert_eq!(runs.len(), 2);
        for run in runs {
            assert_eq!(run.font.family, mono);
            assert_eq!(run.font.weight, FontWeight::BOLD);
            assert_eq!(run.background_color, Some(background));
            assert_eq!(run.color, base.color);
        }
    }
}
