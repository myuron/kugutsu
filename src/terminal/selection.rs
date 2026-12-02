//! マウスで選択した範囲（alacritty の `Term::selection`）の扱い。選択の状態は alacritty に任せ、
//! ここでは選択の種類の決め方と、表示・コピーに使う範囲と文字列を求める。

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::selection::{SelectionRange, SelectionType};

/// クリック回数から選択の種類を決める（1 回は文字、2 回は単語、3 回以上は行）。
pub fn selection_type(click_count: usize) -> SelectionType {
    match click_count {
        0 | 1 => SelectionType::Simple,
        2 => SelectionType::Semantic,
        _ => SelectionType::Lines,
    }
}

/// 今も有効な選択の範囲。選択が無い、空（クリックしただけ）、または選択した行の一部でも
/// 出力でバッファの外へ押し出されたなら `None`。
///
/// alacritty は出力でスクロールすると選択を内容と一緒に動かす（スクロールバックに残る間は残る）。
/// バッファの上端より上へ出た部分は端に丸めて範囲を返すので、別の行を選んだことにならないよう
/// ここで捨てる。
pub(super) fn live_range<T>(term: &Term<T>) -> Option<SelectionRange> {
    let selection = term.selection.as_ref()?;
    if selection.intersects_range(..term.topmost_line()) {
        return None;
    }
    selection.to_range(term)
}

/// コピーする選択の文字列。ソフトラップした行はつなぎ、各行の末尾の空白は除く。
pub fn selection_text<T>(term: &Term<T>) -> Option<String> {
    // 押し出された選択は、alacritty が端に丸めて別の行を含めてしまうので文字列にしない
    live_range(term)?;
    term.selection_to_string()
        .map(|text| trim_trailing_spaces(&text))
}

/// 各行の末尾の空白を除く。
fn trim_trailing_spaces(text: &str) -> String {
    text.split('\n')
        .map(|line| line.trim_end_matches(' '))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::terminal::size::GridSize;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::index::{Column, Line, Point, Side};
    use alacritty_terminal::selection::Selection;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    /// `from`（行, 列）のセルの左端から `to` のセルの右端までを選択する（content のテストと共有）。
    pub(crate) fn select<T>(
        term: &mut Term<T>,
        ty: SelectionType,
        from: (i32, usize),
        to: (i32, usize),
    ) {
        let point = |(line, col): (i32, usize)| Point::new(Line(line), Column(col));
        let mut selection = Selection::new(ty, point(from), Side::Left);
        selection.update(point(to), Side::Right);
        term.selection = Some(selection);
    }

    struct Screen {
        term: Term<VoidListener>,
        parser: Processor<StdSyncHandler>,
    }

    impl Screen {
        fn new(cols: u16, rows: u16, bytes: &[u8]) -> Self {
            let size = GridSize {
                cols,
                rows,
                cell_width: 1.0,
                cell_height: 1.0,
            };
            let mut screen = Self {
                term: Term::new(Config::default(), &size, VoidListener),
                parser: Processor::new(),
            };
            screen.write(bytes);
            screen
        }

        fn write(&mut self, bytes: &[u8]) {
            self.parser.advance(&mut self.term, bytes);
        }

        fn select(&mut self, ty: SelectionType, from: (i32, usize), to: (i32, usize)) {
            select(&mut self.term, ty, from, to);
        }

        fn text(&self) -> Option<String> {
            selection_text(&self.term)
        }
    }

    #[test]
    fn click_count_decides_the_selection_type() {
        assert_eq!(selection_type(0), SelectionType::Simple);
        assert_eq!(selection_type(1), SelectionType::Simple);
        assert_eq!(selection_type(2), SelectionType::Semantic);
        assert_eq!(selection_type(3), SelectionType::Lines);
        assert_eq!(selection_type(4), SelectionType::Lines);
    }

    #[test]
    fn trims_trailing_spaces_of_each_line() {
        assert_eq!(trim_trailing_spaces("a  \nb \n"), "a\nb\n");
        assert_eq!(trim_trailing_spaces(" a b "), " a b");
        assert_eq!(trim_trailing_spaces("   \nx"), "\nx");
        assert_eq!(trim_trailing_spaces(""), "");
    }

    #[test]
    fn no_selection_has_no_text() {
        let screen = Screen::new(10, 3, b"abc");
        assert_eq!(screen.text(), None);
        assert_eq!(live_range(&screen.term), None);
    }

    #[test]
    fn empty_selection_has_no_range() {
        let mut screen = Screen::new(10, 3, b"abc");
        let point = Point::new(Line(0), Column(1));
        screen.term.selection = Some(Selection::new(SelectionType::Simple, point, Side::Left));
        assert_eq!(live_range(&screen.term), None);
        assert_eq!(screen.text(), None);
    }

    #[test]
    fn soft_wrapped_lines_are_joined() {
        // 4 列で折り返す。折り返し位置の空白（単語の区切り）は残る
        let mut screen = Screen::new(4, 5, b"abcdefg\r\nabc def");
        screen.select(SelectionType::Simple, (0, 0), (3, 2));
        assert_eq!(screen.text().as_deref(), Some("abcdefg\nabc def"));
    }

    #[test]
    fn trailing_spaces_inside_the_selection_are_trimmed() {
        let mut screen = Screen::new(10, 3, b"ab   cd\r\nxy");
        screen.select(SelectionType::Simple, (0, 0), (0, 3));
        assert_eq!(screen.text().as_deref(), Some("ab"));
        screen.select(SelectionType::Simple, (0, 3), (1, 1));
        assert_eq!(screen.text().as_deref(), Some("  cd\nxy"));
    }

    #[test]
    fn selection_starting_on_the_second_half_of_a_wide_char_includes_it() {
        let mut screen = Screen::new(10, 3, "日本語".as_bytes());
        screen.select(SelectionType::Simple, (0, 1), (0, 3));
        assert_eq!(screen.text().as_deref(), Some("日本"));
    }

    #[test]
    fn line_selection_ends_with_a_newline() {
        let mut screen = Screen::new(10, 3, b"foo\r\nbar");
        screen.select(SelectionType::Lines, (0, 1), (0, 1));
        assert_eq!(screen.text().as_deref(), Some("foo\n"));
    }

    #[test]
    fn word_selection_selects_the_word() {
        let mut screen = Screen::new(20, 3, b"echo hello world");
        screen.select(SelectionType::Semantic, (0, 7), (0, 7));
        assert_eq!(screen.text().as_deref(), Some("hello"));
    }

    #[test]
    fn selection_follows_output_into_the_scrollback() {
        let mut screen = Screen::new(10, 3, b"a\r\nb\r\nc");
        screen.select(SelectionType::Simple, (0, 0), (0, 0));
        screen.write(b"\r\nd\r\ne");
        assert_eq!(screen.text().as_deref(), Some("a"));
    }

    #[test]
    fn selection_pushed_out_of_the_buffer_is_gone() {
        // alternate screen にはスクロールバックが無いので、押し出された行は消える
        let mut screen = Screen::new(10, 3, b"\x1b[?1049ha\r\nb\r\nc");
        screen.select(SelectionType::Simple, (0, 0), (0, 0));
        screen.write(b"\r\nd");
        assert_eq!(live_range(&screen.term), None);
        assert_eq!(screen.text(), None);
    }

    #[test]
    fn clearing_the_screen_clears_the_selection() {
        let mut screen = Screen::new(10, 3, b"a\r\nb");
        screen.select(SelectionType::Simple, (0, 0), (1, 0));
        screen.write(b"\x1b[2J");
        assert_eq!(screen.text(), None);
    }

    #[test]
    fn selection_partly_pushed_out_is_gone() {
        let mut screen = Screen::new(10, 3, b"\x1b[?1049ha\r\nb\r\nc");
        screen.select(SelectionType::Simple, (0, 0), (1, 0));
        assert_eq!(screen.text().as_deref(), Some("a\nb"));
        screen.write(b"\r\nd");
        assert_eq!(live_range(&screen.term), None);
        assert_eq!(screen.text(), None);
    }
}
