//! 右サイドバーに出すプラグインのセクション（`kugutsu.sidebar`）を描く。
//!
//! [`Section`] を読んで描くだけで、描画中に Lua は呼ばない。

use std::sync::Arc;

use gpui::{AnyElement, FontFeatures, FontWeight, div, prelude::*, px, relative, rgb};

use crate::sidebar::{Bar, Body, Item, Section, fractions};
use crate::theme::UiColors;
use crate::workspace_view::{TEXT_LG, TEXT_SM, WORKSPACE_BAR_HEIGHT};

/// `items` の項目どうし・card の中の項目どうしの間隔と、`items` の左右の余白。
const ITEM_GAP: f32 = 10.0;
const CARD_RADIUS: f32 = 8.0;
const CARD_PADDING_Y: f32 = 12.0;
const CARD_PADDING_X: f32 = 14.0;
/// stat の値の文字の大きさ。
const STAT_VALUE_SIZE: f32 = 26.0;
/// heading の値の文字の大きさ。
const HEADING_VALUE_SIZE: f32 = 15.0;
/// 棒グラフの 1 行の高さ。ラベル・溝・値の列で揃える。
const BAR_ROW_HEIGHT: f32 = 20.0;
const BAR_COLUMN_GAP: f32 = 8.0;
const TRACK_HEIGHT: f32 = 8.0;
/// 正の値の棒の最小の長さ。
const MIN_FILL_WIDTH: f32 = 3.0;

/// セクションの見出しの行と中身。デバッグ用セレクタは `plugin-section-{id}` で始まる。
pub fn render_section(ui: &UiColors, section: &Section) -> gpui::Div {
    let prefix = format!("plugin-section-{}", section.id);
    let title = div()
        .debug_selector({
            let selector = format!("{prefix}-title");
            move || selector
        })
        .flex()
        .flex_none()
        .items_center()
        .h(px(WORKSPACE_BAR_HEIGHT))
        .px(px(16.0))
        .text_size(px(TEXT_LG))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(ui.foreground))
        .child(section.title.clone());
    let body = match &section.body {
        Body::Lines(lines) => div()
            .flex()
            .flex_col()
            .children(lines.iter().enumerate().map(|(index, line)| {
                let selector = format!("{prefix}-line-{}", index + 1);
                render_text(ui, line)
                    .debug_selector(move || selector)
                    .px(px(14.0))
            })),
        Body::Items(items) => div()
            .flex()
            .flex_col()
            .gap(px(ITEM_GAP))
            .px(px(ITEM_GAP))
            .children(render_items(ui, items, &format!("{prefix}-item"))),
    };
    div()
        .debug_selector(move || prefix)
        .flex()
        .flex_col()
        .flex_none()
        .child(title)
        .child(body)
}

/// 項目を順に描く。`prefix` の後ろに 1 始まりの番号を付けてセレクタにする。
fn render_items(ui: &UiColors, items: &[Item], prefix: &str) -> Vec<AnyElement> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| render_item(ui, item, format!("{prefix}-{}", index + 1)))
        .collect()
}

fn render_item(ui: &UiColors, item: &Item, selector: String) -> AnyElement {
    let element = match item {
        Item::Card(items) => div()
            .flex()
            .flex_col()
            .gap(px(ITEM_GAP))
            .rounded(px(CARD_RADIUS))
            .bg(rgb(ui.raised_background))
            .border_1()
            .border_color(rgb(ui.strong_border))
            .py(px(CARD_PADDING_Y))
            .px(px(CARD_PADDING_X))
            .children(render_items(ui, items, &selector)),
        Item::Stat { label, value, note } => div()
            .flex()
            .flex_col()
            .child(small_label(ui, label))
            .child(
                tabular(div())
                    .text_size(px(STAT_VALUE_SIZE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(ui.chart_highlight))
                    .child(value.clone()),
            )
            .children(note.as_ref().map(|note| {
                tabular(div())
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(ui.inactive_foreground))
                    .child(note.clone())
            })),
        Item::Heading { text, value } => div()
            .flex()
            .items_center()
            .gap(px(BAR_COLUMN_GAP))
            .child(small_label(ui, text).flex_1())
            .children(value.as_ref().map(|value| {
                tabular(div())
                    .text_size(px(HEADING_VALUE_SIZE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(ui.chart_highlight))
                    .child(value.clone())
            })),
        Item::Bars { bars, highlight } => render_bars(ui, bars, *highlight, &selector),
        Item::Text(text) => render_text(ui, text),
    };
    element.debug_selector(move || selector).into_any_element()
}

/// `lines` の 1 行・`text` の項目。
fn render_text(ui: &UiColors, text: &str) -> gpui::Div {
    div().text_color(rgb(ui.foreground)).child(text.to_string())
}

/// stat のラベル・heading の見出し。
fn small_label(ui: &UiColors, text: &str) -> gpui::Div {
    div()
        .text_size(px(TEXT_SM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(ui.inactive_foreground))
        .child(text.to_string())
}

/// 横棒グラフ。ラベル・溝・値の 3 列に分け、各列に同じ高さの行を並べて揃える。
/// ラベルの列は一番長いラベルの幅、値の列は右揃え。
fn render_bars(ui: &UiColors, bars: &[Bar], highlight: Option<usize>, prefix: &str) -> gpui::Div {
    let row = || {
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(BAR_ROW_HEIGHT))
    };
    let colors: Vec<_> = (1..=bars.len())
        .map(|n| bar_colors(ui, highlight == Some(n)))
        .collect();
    let selector = |n: usize, part: &str| format!("{prefix}-bar-{n}-{part}");
    let labels = bars
        .iter()
        .zip(&colors)
        .enumerate()
        .map(|(index, (bar, colors))| {
            let selector = selector(index + 1, "label");
            row().child(
                div()
                    .debug_selector(move || selector)
                    .text_color(rgb(colors.text))
                    .child(bar.label.clone()),
            )
        });
    let tracks = bars
        .iter()
        .zip(fractions(bars))
        .zip(&colors)
        .enumerate()
        .map(|(index, ((bar, fraction), colors))| {
            let track_selector = selector(index + 1, "track");
            let fill_selector = selector(index + 1, "fill");
            row().child(
                div()
                    .debug_selector(move || track_selector)
                    .w_full()
                    .h(px(TRACK_HEIGHT))
                    .rounded(px(TRACK_HEIGHT / 2.0))
                    .bg(rgb(ui.chart_track))
                    .when(bar.value > 0.0, |track| {
                        track.child(
                            div()
                                .debug_selector(move || fill_selector)
                                .h_full()
                                .w(relative(fraction as f32))
                                .min_w(px(MIN_FILL_WIDTH))
                                .rounded(px(TRACK_HEIGHT / 2.0))
                                .bg(rgb(colors.fill)),
                        )
                    }),
            )
        });
    let texts = bars
        .iter()
        .zip(&colors)
        .enumerate()
        .map(|(index, (bar, colors))| {
            let selector = selector(index + 1, "text");
            row().children(bar.text.as_ref().map(|text| {
                tabular(div())
                    .debug_selector(move || selector)
                    .text_color(rgb(colors.text))
                    .child(text.clone())
            }))
        });
    div()
        .flex()
        .gap(px(BAR_COLUMN_GAP))
        .text_size(px(TEXT_SM))
        .child(div().flex().flex_col().flex_none().children(labels))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .children(tracks),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .items_end()
                .children(texts),
        )
}

/// 1 本の棒の色。
#[derive(Debug, PartialEq)]
struct BarColors {
    fill: u32,
    /// ラベルと値の文字。
    text: u32,
}

/// 強調する棒は `chart_highlight` で塗り、ラベルと値を明るくする。
fn bar_colors(ui: &UiColors, highlighted: bool) -> BarColors {
    if highlighted {
        BarColors {
            fill: ui.chart_highlight,
            text: ui.foreground,
        }
    } else {
        BarColors {
            fill: ui.chart_fill,
            text: ui.inactive_foreground,
        }
    }
}

/// 数字を等幅（`tnum`）にして桁を揃える。対応していないフォントでは何もしない。
fn tabular<E: Styled>(mut element: E) -> E {
    element
        .text_style()
        .get_or_insert_with(Default::default)
        .font_features = Some(FontFeatures(Arc::new(vec![("tnum".into(), 1)])));
    element
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    #[test]
    fn highlighted_bars_use_the_highlight_color_and_brighter_text() {
        let ui = Theme::default().ui;
        assert_eq!(
            bar_colors(&ui, true),
            BarColors {
                fill: ui.chart_highlight,
                text: ui.foreground,
            }
        );
        assert_eq!(
            bar_colors(&ui, false),
            BarColors {
                fill: ui.chart_fill,
                text: ui.inactive_foreground,
            }
        );
        assert_ne!(ui.chart_highlight, ui.chart_fill);
    }
}
