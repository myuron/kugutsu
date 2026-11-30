//! 作業中の表示（スピナー・label・経過時間）。
//!
//! スピナーは毎フレーム描き直すので、ChatView 全体を描き直さないよう別の entity にする。

use std::time::Duration;

use gpui::{Context, FontWeight, Render, Task, Window, div, prelude::*, px, rgb, svg};

use super::TRANSCRIPT_PADDING;
use crate::chat::Working;
use crate::chat::transcript::Clock;
use crate::icons::Icon;
use crate::theme::UiColors;
use crate::ui::{spinning, tagged};

/// 描き直して経過時間を進める間隔。
const TICK: Duration = Duration::from_secs(1);

pub(super) struct WorkingIndicator {
    working: Working,
    clock: Clock,
    colors: UiColors,
    /// 1 秒ごとに描き直して経過時間を進める。entity を落とすと止まる。
    _tick: Task<()>,
}

impl WorkingIndicator {
    pub(super) fn new(
        working: Working,
        clock: Clock,
        colors: UiColors,
        cx: &mut Context<Self>,
    ) -> Self {
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            working,
            clock,
            colors,
            _tick: tick,
        }
    }

    /// 表示する内容と時計を差し替える。
    pub(super) fn set(&mut self, working: Working, clock: Clock, cx: &mut Context<Self>) {
        self.working = working;
        self.clock = clock;
        cx.notify();
    }

    pub(super) fn set_colors(&mut self, colors: UiColors, cx: &mut Context<Self>) {
        self.colors = colors;
        cx.notify();
    }
}

impl Render for WorkingIndicator {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let elapsed = format_elapsed(self.clock.elapsed(cx.background_executor().now()));
        let ui = &self.colors;
        let spinner = spinning(
            svg()
                .path(Icon::Spinner.path())
                .flex_none()
                .size(px(14.0))
                .text_color(rgb(ui.agent_working)),
            "chat-working-spinner",
        );
        let hint = "Esc to interrupt";
        let muted = |text: String| {
            div()
                .flex_none()
                .text_color(rgb(ui.inactive_foreground))
                .child(text)
        };
        div()
            .debug_selector(|| "chat-working".into())
            .flex()
            .items_center()
            .gap(px(10.0))
            .px(px(TRANSCRIPT_PADDING))
            .pb(px(10.0))
            .child(spinner)
            .child(tagged(
                div()
                    .flex_none()
                    .font_weight(FontWeight::MEDIUM)
                    .child(self.working.label.clone()),
                format!("chat-working-label:{}", self.working.label),
            ))
            .children(self.working.detail.clone().map(|detail| {
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(rgb(ui.inactive_foreground))
                    .child(detail)
            }))
            .child(tagged(
                muted(format!("· {elapsed}")),
                format!("chat-working-elapsed:{elapsed}"),
            ))
            .child(tagged(
                muted(format!("· {hint}")),
                format!("chat-working-hint:{hint}"),
            ))
    }
}

/// 経過時間の表示（`12s`、`1m 05s`、`1h 02m`）。
fn format_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_is_formatted_in_seconds_minutes_and_hours() {
        assert_eq!(format_elapsed(Duration::from_millis(999)), "0s");
        assert_eq!(format_elapsed(Duration::from_secs(59)), "59s");
        assert_eq!(format_elapsed(Duration::from_secs(60)), "1m 00s");
        assert_eq!(format_elapsed(Duration::from_secs(3599)), "59m 59s");
        assert_eq!(format_elapsed(Duration::from_secs(3600)), "1h 00m");
        assert_eq!(format_elapsed(Duration::from_secs(604_800)), "168h 00m");
    }
}
