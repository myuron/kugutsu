//! 右サイドバーに出すプラグインのセクション（`kugutsu.sidebar`）を描く。
//!
//! [`Section`] を読んで描くだけで、描画中に Lua は呼ばない。

use std::sync::Arc;

use gpui::{AnyElement, FontFeatures, FontWeight, div, prelude::*, px, relative, rgb};

use crate::sidebar::{Bar, Body, Event, Item, Section, ThemeColor, fractions};
use crate::theme::{Theme, UiColors};
use crate::workspace_view::{TEXT_LG, TEXT_SM, WORKSPACE_BAR_HEIGHT, icon};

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
/// event の 1 行の高さ。アイコン・ラベル・説明・時刻の列で揃える。
const EVENT_ROW_HEIGHT: f32 = 20.0;
const EVENT_ICON_SIZE: f32 = 12.0;

/// セクションの見出しの行と中身。デバッグ用セレクタは `plugin-section-{id}` で始まる。
pub fn render_section(theme: &Theme, section: &Section) -> gpui::Div {
    let ui = &theme.ui;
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
            .children(render_items(theme, items, &format!("{prefix}-item"))),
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
/// 連続する event は 1 つのまとまりにして描く（番号は項目の位置のまま）。
fn render_items(theme: &Theme, items: &[Item], prefix: &str) -> Vec<AnyElement> {
    let mut first = 1;
    items
        .chunk_by(|a, b| as_event(a).is_some() && as_event(b).is_some())
        .map(|chunk| {
            let events: Vec<_> = chunk.iter().filter_map(as_event).collect();
            let element = if events.is_empty() {
                // event でない項目は 1 つずつの塊になる
                debug_assert_eq!(chunk.len(), 1);
                render_item(theme, &chunk[0], format!("{prefix}-{first}"))
            } else {
                render_events(theme, &events, prefix, first).into_any_element()
            };
            first += chunk.len();
            element
        })
        .collect()
}

fn as_event(item: &Item) -> Option<&Event> {
    match item {
        Item::Event(event) => Some(event),
        _ => None,
    }
}

/// event 以外の項目。event は [`render_events`] でまとめて描くので渡さない。
fn render_item(theme: &Theme, item: &Item, selector: String) -> AnyElement {
    let ui = &theme.ui;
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
            .children(render_items(theme, items, &selector)),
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
        Item::Event(_) => unreachable!("events are drawn by render_events"),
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

/// 連続する event。アイコン・ラベル・説明・時刻の列に分け、各列に同じ高さの行を並べて揃える。
/// ラベルの列は一番長いラベルの幅（行の幅の半分まで）、説明の列が残りを埋めて縮み、
/// 時刻の列は右揃え。`first` は先頭の event の 1 始まりの番号。
fn render_events(theme: &Theme, events: &[&Event], prefix: &str, first: usize) -> gpui::Div {
    let ui = &theme.ui;
    let selector = |index: usize, part: &str| format!("{prefix}-{}{part}", first + index);
    let cell = || div().flex().items_center().h(px(EVENT_ROW_HEIGHT));
    // 列の下に敷く、横幅いっぱいの行。列はイベントを受けないので、行が受けられる
    let rows = (0..events.len()).map(|index| {
        let selector = selector(index, "");
        div()
            .debug_selector(move || selector)
            .absolute()
            .left_0()
            .right_0()
            .top(px(index as f32 * EVENT_ROW_HEIGHT))
            .h(px(EVENT_ROW_HEIGHT))
    });
    let icon_column = events.iter().any(|event| event.icon.is_some()).then(|| {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .children(events.iter().enumerate().map(|(index, event)| {
                cell()
                    .w(px(EVENT_ICON_SIZE))
                    .children(event.icon.map(|glyph| {
                        let color = event
                            .color
                            .map_or(ui.inactive_foreground, |color| theme_color(theme, color));
                        let cell_selector = selector(index, "-icon");
                        let color_selector = selector(index, &format!("-icon-{color:06x}"));
                        div().debug_selector(move || cell_selector).flex().child(
                            icon(glyph, EVENT_ICON_SIZE)
                                .debug_selector(move || color_selector)
                                .text_color(rgb(color)),
                        )
                    }))
            }))
    });
    let labels = events.iter().enumerate().map(|(index, event)| {
        let selector = selector(index, "-label");
        cell().child(
            div()
                .debug_selector(move || selector)
                .min_w(px(0.0))
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(ui.foreground))
                .child(one_line(&event.label)),
        )
    });
    let texts = events.iter().enumerate().map(|(index, event)| {
        let selector = selector(index, "-text");
        cell()
            .min_w(px(0.0))
            .children(event.text.as_ref().map(|text| {
                div()
                    .debug_selector(move || selector)
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(rgb(ui.inactive_foreground))
                    .child(one_line(text))
            }))
    });
    let time_column = events.iter().any(|event| event.time.is_some()).then(|| {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .items_end()
            .children(events.iter().enumerate().map(|(index, event)| {
                let selector = selector(index, "-time");
                cell().children(event.time.as_ref().map(|time| {
                    tabular(div())
                        .debug_selector(move || selector)
                        .whitespace_nowrap()
                        .text_color(rgb(ui.inactive_foreground))
                        .child(one_line(time))
                }))
            }))
    });
    div()
        .debug_selector({
            let selector = selector(0, "-events");
            move || selector
        })
        .relative()
        .flex()
        .gap(px(BAR_COLUMN_GAP))
        .text_size(px(TEXT_SM))
        .children(rows)
        .children(icon_column)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .max_w(relative(0.5))
                .children(labels),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .children(texts),
        )
        .children(time_column)
}

/// 改行を空白にした 1 行の文字列。gpui は nowrap でも改行で行を分けるので、
/// そのまま描くと行の高さを超えて隣の行に重なる。
fn one_line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

/// プラグインが名前で指定したテーマの色。ANSI の色は bright でない方（`terminal.ansi` の 1〜6）。
fn theme_color(theme: &Theme, color: ThemeColor) -> u32 {
    let ansi = &theme.terminal.ansi;
    match color {
        ThemeColor::Red => ansi[1],
        ThemeColor::Green => ansi[2],
        ThemeColor::Yellow => ansi[3],
        ThemeColor::Blue => ansi[4],
        ThemeColor::Magenta => ansi[5],
        ThemeColor::Cyan => ansi[6],
        ThemeColor::Accent => theme.ui.accent,
        ThemeColor::Error => theme.ui.error,
        ThemeColor::ChartHighlight => theme.ui.chart_highlight,
    }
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
    use crate::icons::Icon;
    use crate::workspace_view::{SIDEBAR_WIDTH, TEXT_MD};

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

    /// ANSI の 16 色と、event で使う ui の色がすべて違うテーマ。
    fn distinct_theme() -> Theme {
        let mut theme = Theme::default();
        for (index, color) in theme.terminal.ansi.iter_mut().enumerate() {
            *color = 0x100000 + index as u32;
        }
        theme.ui.accent = 0x200001;
        theme.ui.error = 0x200002;
        theme.ui.chart_highlight = 0x200003;
        theme.ui.inactive_foreground = 0x200004;
        theme
    }

    #[test]
    fn line_breaks_become_spaces() {
        assert_eq!(one_line("a\r\nb\rc\nd"), "a b c d");
        assert_eq!(one_line("cargo test"), "cargo test");
    }

    #[test]
    fn theme_colors_are_resolved_from_the_theme() {
        let theme = distinct_theme();
        let ansi = theme.terminal.ansi;
        for (color, expected) in [
            (ThemeColor::Red, ansi[1]),
            (ThemeColor::Green, ansi[2]),
            (ThemeColor::Yellow, ansi[3]),
            (ThemeColor::Blue, ansi[4]),
            (ThemeColor::Magenta, ansi[5]),
            (ThemeColor::Cyan, ansi[6]),
            (ThemeColor::Accent, theme.ui.accent),
            (ThemeColor::Error, theme.ui.error),
            (ThemeColor::ChartHighlight, theme.ui.chart_highlight),
        ] {
            assert_eq!(theme_color(&theme, color), expected, "{color:?}");
        }
    }

    /// サイドバーと同じ幅・文字の大きさで、セクションを 1 つ描くだけのビュー。
    struct SectionView {
        theme: Theme,
        section: Section,
    }

    impl Render for SectionView {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div()
                .w(px(SIDEBAR_WIDTH))
                .text_size(px(TEXT_MD))
                .child(render_section(&self.theme, &self.section))
        }
    }

    /// `items` のセクション `s` を描く。項目のセレクタは `plugin-section-s-item-…`。
    fn open(cx: &mut gpui::TestAppContext, items: Vec<Item>) -> &mut gpui::VisualTestContext {
        let section = Section {
            id: "s".into(),
            title: "S".into(),
            body: Body::Items(items),
        };
        let (_view, cx) = cx.add_window_view(|_, _| SectionView {
            theme: distinct_theme(),
            section,
        });
        cx.run_until_parked();
        cx
    }

    /// `plugin-section-s-item-{suffix}` の位置。
    fn bounds(cx: &mut gpui::VisualTestContext, suffix: &str) -> gpui::Bounds<gpui::Pixels> {
        let selector = format!("plugin-section-s-item-{suffix}");
        cx.debug_bounds(crate::test_support::selector(selector.clone()))
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    fn drawn(cx: &mut gpui::VisualTestContext, suffix: &str) -> bool {
        let selector = format!("plugin-section-s-item-{suffix}");
        cx.debug_bounds(crate::test_support::selector(selector))
            .is_some()
    }

    fn event(label: &str) -> Event {
        Event {
            label: label.into(),
            ..Default::default()
        }
    }

    fn full_event(label: &str, text: &str, time: &str) -> Event {
        Event {
            text: Some(text.into()),
            time: Some(time.into()),
            icon: Some(Icon::Dot),
            color: Some(ThemeColor::Blue),
            ..event(label)
        }
    }

    fn long_text() -> String {
        "src/sidebar_view.rs ".repeat(10)
    }

    #[gpui::test]
    fn event_parts_are_drawn(cx: &mut gpui::TestAppContext) {
        let cx = open(
            cx,
            vec![
                Item::Event(full_event("Bash", "cargo test", "21:01")),
                Item::Event(event("Edit")),
                Item::Text("x".into()),
                Item::Event(event("Read")),
            ],
        );
        let icon = bounds(cx, "1-icon");
        let label = bounds(cx, "1-label");
        let text = bounds(cx, "1-text");
        let time = bounds(cx, "1-time");
        assert!(icon.right() <= label.left());
        assert!(label.right() <= text.left());
        assert!(text.right() <= time.left());
        // label だけの event は、全キーありの event と並んでも単独でも、ほかの部品を描かない
        for n in [2, 4] {
            assert!(drawn(cx, &format!("{n}-label")), "{n}");
            for part in ["icon", "text", "time"] {
                assert!(!drawn(cx, &format!("{n}-{part}")), "{n}-{part}");
            }
        }
        assert!(drawn(cx, "3"));
        // 各 event には横幅いっぱいの行の要素がある
        let events = bounds(cx, "1-events");
        let first = bounds(cx, "1");
        let second = bounds(cx, "2");
        for row in [first, second] {
            assert_eq!(row.left(), events.left());
            assert_eq!(row.size.width, events.size.width);
            assert_eq!(row.size.height, px(EVENT_ROW_HEIGHT));
        }
        assert_eq!(first.top(), events.top());
        assert_eq!(second.top(), first.bottom());
        assert!(first.contains(&label.center()));
        assert!(second.contains(&bounds(cx, "2-label").center()));
    }

    #[gpui::test]
    fn icons_get_the_theme_color_of_color(cx: &mut gpui::TestAppContext) {
        let theme = distinct_theme();
        let cx = open(
            cx,
            vec![
                Item::Event(Event {
                    icon: Some(Icon::Dot),
                    color: Some(ThemeColor::Blue),
                    ..event("Bash")
                }),
                Item::Event(Event {
                    icon: Some(Icon::Agent),
                    color: Some(ThemeColor::Accent),
                    ..event("Agent")
                }),
                Item::Event(Event {
                    icon: Some(Icon::Check),
                    ..event("Done")
                }),
            ],
        );
        for (n, color) in [
            (1, theme.terminal.ansi[4]),
            (2, theme.ui.accent),
            (3, theme.ui.inactive_foreground),
        ] {
            let icon = bounds(cx, &format!("{n}-icon"));
            assert!(icon.contains(&bounds(cx, &format!("{n}-icon-{color:06x}")).center()));
        }
    }

    #[gpui::test]
    fn times_are_aligned_to_the_right(cx: &mut gpui::TestAppContext) {
        let cx = open(
            cx,
            vec![
                Item::Event(full_event("Bash", "a", "9:00")),
                Item::Event(full_event("Bash", "b", "21:01:59")),
            ],
        );
        let short = bounds(cx, "1-time");
        let long = bounds(cx, "2-time");
        assert!(short.size.width < long.size.width);
        assert_eq!(short.right(), long.right());
        assert_eq!(long.right(), bounds(cx, "1-events").right());
    }

    #[gpui::test]
    fn consecutive_event_labels_share_a_column(cx: &mut gpui::TestAppContext) {
        let cx = open(
            cx,
            vec![
                Item::Card(vec![
                    Item::Event(full_event("Bash", "a", "21:01")),
                    Item::Event(Event {
                        text: Some("b".into()),
                        ..event("Compact")
                    }),
                ]),
                Item::Event(full_event("Bash", "c", "21:00")),
            ],
        );
        let short = bounds(cx, "1-1-label");
        let long = bounds(cx, "1-2-label");
        assert!(short.size.width < long.size.width);
        // icon の無い行も、ラベルと説明の左端が揃う
        assert_eq!(short.left(), long.left());
        assert_eq!(bounds(cx, "1-1-text").left(), bounds(cx, "1-2-text").left());
        // card の外の別のまとまりは、自分のラベルの幅で揃う
        let in_card = bounds(cx, "1-1-text").left() - short.left();
        let alone = bounds(cx, "2-text").left() - bounds(cx, "2-label").left();
        assert!(alone < in_card);
    }

    #[gpui::test]
    fn items_are_numbered_by_position_across_event_groups(cx: &mut gpui::TestAppContext) {
        let cx = open(
            cx,
            vec![
                Item::Event(event("A")),
                Item::Event(event("B")),
                Item::Text("x".into()),
                Item::Event(event("C")),
            ],
        );
        assert!(drawn(cx, "3"));
        assert!(drawn(cx, "4-label"));
        assert!(drawn(cx, "1-events"));
        assert!(drawn(cx, "4-events"));
        assert!(!drawn(cx, "2-events"));
        assert!(!drawn(cx, "3-label"));
        assert!(bounds(cx, "2-label").bottom() <= bounds(cx, "3").top());
    }

    #[gpui::test]
    fn long_text_is_cut_to_one_line(cx: &mut gpui::TestAppContext) {
        let cx = open(
            cx,
            vec![
                Item::Event(full_event("Bash", "ok", "21:01")),
                Item::Event(full_event("Bash", &long_text(), "21:01")),
                Item::Event(full_event("Bash", "ok", "21:01")),
                Item::Text("x".into()),
                // 長い text の無い、別のまとまり（label と time の幅の基準）
                Item::Event(full_event("Bash", "ok", "21:01")),
            ],
        );
        let labels = [1, 2, 3].map(|n| bounds(cx, &format!("{n}-label")));
        assert_eq!(labels[1].top() - labels[0].top(), px(EVENT_ROW_HEIGHT));
        assert_eq!(labels[2].top() - labels[1].top(), px(EVENT_ROW_HEIGHT));
        let short = bounds(cx, "1-text");
        let long = bounds(cx, "2-text");
        assert_eq!(long.size.height, short.size.height);
        let time = bounds(cx, "2-time");
        assert!(long.right() <= time.left());
        // label と time は縮まない
        assert_eq!(labels[1].size.width, bounds(cx, "5-label").size.width);
        assert_eq!(time.size.width, bounds(cx, "5-time").size.width);
        assert_eq!(time.right(), bounds(cx, "1-events").right());
    }

    #[gpui::test]
    fn line_breaks_are_drawn_as_spaces(cx: &mut gpui::TestAppContext) {
        let cx = open(
            cx,
            vec![
                Item::Event(full_event("Bash", "ok", "21:01")),
                Item::Event(full_event("Ba\nsh", "cat <<EOF\nx\r\nEOF", "21:01\n")),
            ],
        );
        for part in ["label", "text", "time"] {
            assert_eq!(
                bounds(cx, &format!("2-{part}")).size.height,
                bounds(cx, &format!("1-{part}")).size.height,
                "{part}"
            );
        }
    }

    #[gpui::test]
    fn very_long_labels_do_not_push_the_time_out(cx: &mut gpui::TestAppContext) {
        let cx = open(
            cx,
            vec![
                Item::Event(full_event(&"Label".repeat(20), &long_text(), "21:01")),
                Item::Text("x".into()),
                Item::Event(full_event("Bash", "ok", "21:01")),
            ],
        );
        let events = bounds(cx, "1-events");
        let label = bounds(cx, "1-label");
        let time = bounds(cx, "1-time");
        assert_eq!(time.right(), events.right());
        assert_eq!(time.size.width, bounds(cx, "3-time").size.width);
        // 長すぎるラベルは折り返さず、1 行に切る
        assert!(label.size.width <= events.size.width / 2.0);
        assert_eq!(label.size.height, bounds(cx, "3-label").size.height);
    }

    #[gpui::test]
    fn columns_without_icons_or_times_are_omitted(cx: &mut gpui::TestAppContext) {
        let cx = open(
            cx,
            vec![Item::Event(Event {
                text: Some(long_text()),
                ..event("Bash")
            })],
        );
        let events = bounds(cx, "1-events");
        assert_eq!(bounds(cx, "1-label").left(), events.left());
        assert_eq!(bounds(cx, "1-text").right(), events.right());
    }
}
