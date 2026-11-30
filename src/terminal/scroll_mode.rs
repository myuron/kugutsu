//! tmux 風のスクロールモードのキー。モード中は、キーをターミナルへ送らずに
//! スクロールバックを動かす操作として解釈する。

use gpui::Keystroke;

use super::Scroll;

/// スクロールモードでキーが起こす操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollModeAction {
    /// 行単位で動かす（正の値は上、スクロールバックの過去側）。
    Lines(i32),
    PageUp,
    PageDown,
    Top,
    Bottom,
    /// モードを抜けて最下部へ戻る。
    Exit,
}

impl ScrollModeAction {
    /// スクロールバックの動かし方（`Exit` は最下部へ戻る）。
    pub fn scroll(self) -> Scroll {
        match self {
            ScrollModeAction::Lines(lines) => Scroll::Delta(lines),
            ScrollModeAction::PageUp => Scroll::PageUp,
            ScrollModeAction::PageDown => Scroll::PageDown,
            ScrollModeAction::Top => Scroll::Top,
            ScrollModeAction::Bottom | ScrollModeAction::Exit => Scroll::Bottom,
        }
    }
}

/// 新しい出力で表示位置を保つための、前回見たターミナルの状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    /// スクロールバックの行数。
    pub history: usize,
    pub alt_screen: bool,
    pub rows: usize,
    pub cols: usize,
}

/// 前回の状態 `base` から今の状態 `now` になる間に、表示位置を保つためにさかのぼる行数。
///
/// 最下部（`display_offset == 0`）にいる間に出力でスクロールバックが増えた分だけ返す。
/// alacritty はさかのぼっていれば（offset > 0）自分で位置を保つので、そのときは 0。
/// alternate screen の出入りやリサイズ（折り返しのやり直し）でもスクロールバックの行数は
/// 変わるので、そのときは補正しない。
pub fn lines_to_keep(base: Anchor, now: Anchor, display_offset: usize) -> usize {
    let same_screen = Anchor {
        history: base.history,
        ..now
    } == base;
    if !same_screen || display_offset != 0 {
        return 0;
    }
    now.history.saturating_sub(base.history)
}

/// スクロールモードでのキーの意味。`rows` は画面の行数（半ページの行数に使う）。
/// 割り当ての無いキー（修飾キー違いを含む）は `None`。
pub fn scroll_mode_action(keystroke: &Keystroke, rows: u16) -> Option<ScrollModeAction> {
    let half = i32::from(rows / 2).max(1);
    let modifiers = &keystroke.modifiers;
    let ctrl = modifiers.control;
    let shift = modifiers.shift;
    if modifiers.alt || modifiers.platform || modifiers.function || (ctrl && shift) {
        return None;
    }
    let action = match (keystroke.key.as_str(), ctrl, shift) {
        ("j" | "down", false, false) => ScrollModeAction::Lines(-1),
        ("k" | "up", false, false) => ScrollModeAction::Lines(1),
        ("d", true, _) => ScrollModeAction::Lines(-half),
        ("u", true, _) => ScrollModeAction::Lines(half),
        ("f", true, _) | ("pagedown", false, false) => ScrollModeAction::PageDown,
        ("b", true, _) | ("pageup", false, false) => ScrollModeAction::PageUp,
        // Caps Lock 中の `g` も shift なしで届くので先頭へ行く（tmux と同じ）
        ("g", false, false) => ScrollModeAction::Top,
        ("g", false, true) => ScrollModeAction::Bottom,
        ("q" | "escape", false, false) => ScrollModeAction::Exit,
        _ => return None,
    };
    Some(action)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(key: &str) -> Option<ScrollModeAction> {
        scroll_mode_action(&Keystroke::parse(key).unwrap(), 24)
    }

    #[test]
    fn maps_keys_to_scrolling() {
        use ScrollModeAction::*;
        let cases = [
            ("j", Lines(-1)),
            ("down", Lines(-1)),
            ("k", Lines(1)),
            ("up", Lines(1)),
            ("ctrl-d", Lines(-12)),
            ("ctrl-u", Lines(12)),
            ("ctrl-f", PageDown),
            ("pagedown", PageDown),
            ("ctrl-b", PageUp),
            ("pageup", PageUp),
            ("g", Top),
            ("shift-g", Bottom),
            ("q", Exit),
            ("escape", Exit),
        ];
        for (key, expected) in cases {
            assert_eq!(action(key), Some(expected), "{key}");
        }
    }

    #[test]
    fn other_keys_and_modifiers_are_not_mapped() {
        for key in [
            "a",
            "enter",
            "shift-j",
            "ctrl-j",
            "alt-k",
            "ctrl-g",
            "shift-q",
            "ctrl-shift-b",
            "shift-pageup",
        ] {
            assert_eq!(action(key), None, "{key}");
        }
    }

    #[test]
    fn half_page_scrolls_at_least_one_line() {
        let ctrl_u = Keystroke::parse("ctrl-u").unwrap();
        assert_eq!(
            scroll_mode_action(&ctrl_u, 1),
            Some(ScrollModeAction::Lines(1))
        );
        assert_eq!(
            scroll_mode_action(&ctrl_u, 5),
            Some(ScrollModeAction::Lines(2))
        );
    }

    const BASE: Anchor = Anchor {
        history: 100,
        alt_screen: false,
        rows: 24,
        cols: 80,
    };

    #[test]
    fn keeps_position_at_the_bottom_when_history_grows() {
        let now = Anchor {
            history: 110,
            ..BASE
        };
        assert_eq!(lines_to_keep(BASE, now, 0), 10);
    }

    #[test]
    fn alacritty_keeps_position_when_scrolled_back() {
        let now = Anchor {
            history: 110,
            ..BASE
        };
        assert_eq!(lines_to_keep(BASE, now, 5), 0);
    }

    #[test]
    fn no_correction_without_new_history() {
        assert_eq!(lines_to_keep(BASE, BASE, 0), 0);
        // clear でスクロールバックが減った
        let cleared = Anchor { history: 0, ..BASE };
        assert_eq!(lines_to_keep(BASE, cleared, 0), 0);
    }

    #[test]
    fn no_correction_across_alt_screen_or_resize() {
        let cases = [
            Anchor {
                history: 300,
                alt_screen: true,
                ..BASE
            },
            Anchor {
                history: 300,
                rows: 20,
                ..BASE
            },
            Anchor {
                history: 300,
                cols: 40,
                ..BASE
            },
        ];
        for now in cases {
            assert_eq!(lines_to_keep(BASE, now, 0), 0, "{now:?}");
            assert_eq!(lines_to_keep(now, BASE, 0), 0, "{now:?}");
        }
    }

    #[test]
    fn actions_become_scrolls() {
        assert!(matches!(
            ScrollModeAction::Lines(-3).scroll(),
            Scroll::Delta(-3)
        ));
        assert!(matches!(ScrollModeAction::PageUp.scroll(), Scroll::PageUp));
        assert!(matches!(
            ScrollModeAction::PageDown.scroll(),
            Scroll::PageDown
        ));
        assert!(matches!(ScrollModeAction::Top.scroll(), Scroll::Top));
        assert!(matches!(ScrollModeAction::Bottom.scroll(), Scroll::Bottom));
        assert!(matches!(ScrollModeAction::Exit.scroll(), Scroll::Bottom));
    }
}
