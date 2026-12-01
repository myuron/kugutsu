//! 入力欄の補完（`/` でコマンド、`@` でファイル）。候補はプラグインが渡し、ここで語の判定・
//! 絞り込み・選択を計算する。gpui には依存しない。
//!
//! 位置はすべて入力欄の文字列のバイトオフセット。

use std::ops::Range;

use crate::chat::{CompletionItem, Trigger};

/// 絞り込んだ候補の数の上限。
pub const MAX_MATCHES: usize = 100;
/// ポップアップに一度に見せる行の数。
pub const VISIBLE_ROWS: usize = 8;

/// カーソルを含む、補完する語。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub trigger: Trigger,
    /// 語の範囲（trigger を含む。空白で区切られた連続）。
    pub range: Range<usize>,
    /// trigger の後ろからカーソルまで。
    pub query: String,
}

impl Token {
    /// 同じ trigger・同じ語の先頭・同じ query か（語の後ろだけが違ってもよい）。同じなら絞り込みは
    /// 変わらない。
    pub fn same_query(&self, other: &Token) -> bool {
        self.trigger == other.trigger
            && self.range.start == other.range.start
            && self.query == other.query
    }
}

/// カーソル `cursor` を含む語。カーソルが語の先頭（trigger の前）にあるときや、語が trigger で
/// 始まらないときは `None`。`/` は入力の先頭の語だけ。
pub fn token_at(text: &str, cursor: usize) -> Option<Token> {
    let before = text.get(..cursor)?;
    let start = before
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(index, c)| index + c.len_utf8());
    let end = text[cursor..]
        .find(char::is_whitespace)
        .map_or(text.len(), |offset| cursor + offset);
    let trigger = Trigger::from_char(text[start..].chars().next()?)?;
    if cursor == start || (trigger == Trigger::Command && start != 0) {
        return None;
    }
    // trigger はどれも 1 バイト
    Some(Token {
        trigger,
        range: start..end,
        query: text[start + 1..cursor].to_string(),
    })
}

/// trigger ごとの候補。
#[derive(Debug, Default)]
pub struct Completions {
    commands: Source,
    files: Source,
    /// これまでに候補を置き換えた回数（置き換えた候補の世代に使う）。
    sets: u64,
}

/// 1 つの trigger の候補と、絞り込みに使う小文字の label。
#[derive(Debug, Default)]
struct Source {
    items: Vec<CompletionItem>,
    lower: Vec<String>,
    /// 置き換えるたびに変わる（開いているメニューの絞り込みが古いかの判定に使う）。
    generation: u64,
}

impl Completions {
    pub fn set(&mut self, trigger: Trigger, items: Vec<CompletionItem>) {
        let lower = items.iter().map(|item| item.label.to_lowercase()).collect();
        self.sets += 1;
        let generation = self.sets;
        *self.source_mut(trigger) = Source {
            items,
            lower,
            generation,
        };
    }

    pub fn items(&self, trigger: Trigger) -> &[CompletionItem] {
        &self.source(trigger).items
    }

    fn source(&self, trigger: Trigger) -> &Source {
        match trigger {
            Trigger::Command => &self.commands,
            Trigger::File => &self.files,
        }
    }

    fn source_mut(&mut self, trigger: Trigger) -> &mut Source {
        match trigger {
            Trigger::Command => &mut self.commands,
            Trigger::File => &mut self.files,
        }
    }

    /// `trigger` の候補の世代。ほかの trigger の候補を置き換えても変わらない。
    pub fn generation(&self, trigger: Trigger) -> u64 {
        self.source(trigger).generation
    }

    /// `query` を含む候補の番号。大文字小文字まで同じ label、大文字小文字を除いて同じ label、
    /// `query` で始まる label、それ以外の順に、それぞれ渡された順で並べ、[`MAX_MATCHES`] 件までにする。
    pub fn filter(&self, trigger: Trigger, query: &str) -> Vec<usize> {
        let source = self.source(trigger);
        let query_lower = query.to_lowercase();
        // 0: 大文字小文字まで同じ、1: 大文字小文字を除いて同じ、2: 先頭一致、3: 部分一致
        let mut ranks: [Vec<usize>; 4] = Default::default();
        for (index, (item, lower)) in source.items.iter().zip(&source.lower).enumerate() {
            let rank = if item.label == query {
                0
            } else if *lower == query_lower {
                1
            } else if lower.starts_with(&query_lower) {
                2
            } else if lower.contains(&query_lower) {
                3
            } else {
                continue;
            };
            ranks[rank].push(index);
        }
        ranks.into_iter().flatten().take(MAX_MATCHES).collect()
    }
}

/// 開いているポップアップ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionMenu {
    token: Token,
    /// 一致した候補の番号（[`Completions::items`] の中）。空にはならない。
    matches: Vec<usize>,
    /// 選んでいる一致（`matches` の中の番号）。
    selected: usize,
    /// 表示の先頭（`matches` の中の番号）。
    top: usize,
    /// 絞り込んだときの [`Completions::generation`]。
    generation: u64,
}

impl CompletionMenu {
    /// 一致が無ければ `None`。
    pub fn new(token: Token, matches: Vec<usize>, generation: u64) -> Option<Self> {
        (!matches.is_empty()).then_some(Self {
            token,
            matches,
            selected: 0,
            top: 0,
            generation,
        })
    }

    pub fn token(&self) -> &Token {
        &self.token
    }

    /// 語を差し替える（語の先頭と query が同じで、語の後ろだけが変わったとき）。一致と選択は保つ。
    pub fn set_token(&mut self, token: Token) {
        self.token = token;
    }

    pub fn matches(&self) -> &[usize] {
        &self.matches
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// 絞り込んだときの、その trigger の候補の世代。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 表示する一致の範囲（`matches` の中の番号）。
    pub fn visible(&self) -> Range<usize> {
        self.top..(self.top + VISIBLE_ROWS).min(self.matches.len())
    }

    /// 次の候補を選ぶ。末尾の次は先頭。
    pub fn select_next(&mut self) {
        self.select((self.selected + 1) % self.matches.len());
    }

    /// 前の候補を選ぶ。先頭の前は末尾。
    pub fn select_previous(&mut self) {
        let len = self.matches.len();
        self.select((self.selected + len - 1) % len);
    }

    /// `selected` を選び、見えるよう表示の先頭をずらす。
    fn select(&mut self, selected: usize) {
        self.selected = selected;
        if selected < self.top {
            self.top = selected;
        } else if selected >= self.top + VISIBLE_ROWS {
            self.top = selected + 1 - VISIBLE_ROWS;
        }
    }
}

/// 候補を選んだときの語 `token` の編集（[`accept`] で置き換える、[`remove`] で消す）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accept {
    /// 置き換える範囲。
    pub range: Range<usize>,
    pub text: String,
    /// 置き換えた後のカーソル。
    pub cursor: usize,
}

/// 語全体を trigger と `label` にし、続きが（改行でない）空白ならその後ろへ、そうでなければ
/// 空白を 1 つ足してその後ろへカーソルを置く。
pub fn accept(text: &str, token: &Token, label: &str) -> Accept {
    let mut replacement = format!("{}{label}", token.trigger.as_char());
    let start = token.range.start;
    let cursor = match text[token.range.end..].chars().next() {
        Some(space) if space.is_whitespace() && space != '\n' => {
            start + replacement.len() + space.len_utf8()
        }
        _ => {
            replacement.push(' ');
            start + replacement.len()
        }
    };
    Accept {
        range: token.range.clone(),
        text: replacement,
        cursor,
    }
}

/// 語全体を消す（`@` の候補をチップにするとき）。続きが（改行でない）空白なら 1 つ一緒に消し、
/// 空白が二重に残らないようにする（語の前は行頭か空白なので）。カーソルは語のあった位置。
pub fn remove(text: &str, token: &Token) -> Accept {
    let mut end = token.range.end;
    if let Some(space) = text[end..].chars().next()
        && space.is_whitespace()
        && space != '\n'
    {
        end += space.len_utf8();
    }
    Accept {
        range: token.range.start..end,
        text: String::new(),
        cursor: token.range.start,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(trigger: Trigger, range: Range<usize>, query: &str) -> Option<Token> {
        Some(Token {
            trigger,
            range,
            query: query.into(),
        })
    }

    fn items(labels: &[&str]) -> Vec<CompletionItem> {
        labels.iter().map(|&label| label.into()).collect()
    }

    fn completions(trigger: Trigger, labels: &[&str]) -> Completions {
        let mut completions = Completions::default();
        completions.set(trigger, items(labels));
        completions
    }

    /// 絞り込んだ label。
    fn filtered(labels: &[&str], query: &str) -> Vec<String> {
        let completions = completions(Trigger::File, labels);
        completions
            .filter(Trigger::File, query)
            .into_iter()
            .map(|index| labels[index].to_string())
            .collect()
    }

    #[test]
    fn a_slash_starts_a_token_only_at_the_start_of_the_input() {
        assert_eq!(token_at("/co", 3), token(Trigger::Command, 0..3, "co"));
        assert_eq!(token_at("/", 1), token(Trigger::Command, 0..1, ""));
        assert_eq!(token_at("  /x", 4), None);
        assert_eq!(token_at("a\n/x", 4), None);
        assert_eq!(token_at("see /etc", 8), None);
    }

    #[test]
    fn an_at_sign_starts_a_token_after_any_whitespace() {
        assert_eq!(token_at("@sr", 3), token(Trigger::File, 0..3, "sr"));
        assert_eq!(token_at("x @sr", 5), token(Trigger::File, 2..5, "sr"));
        assert_eq!(token_at("x\n@sr", 5), token(Trigger::File, 2..5, "sr"));
        assert_eq!(token_at("x\t@sr", 5), token(Trigger::File, 2..5, "sr"));
        // 全角空白（U+3000）も区切り
        assert_eq!(token_at("x\u{3000}@s", 6), token(Trigger::File, 4..6, "s"));
        assert_eq!(token_at("a@b", 3), None);
        // 全角の ＠ は trigger にしない
        assert_eq!(token_at("＠a", "＠a".len()), None);
    }

    #[test]
    fn the_token_ends_at_whitespace_and_the_query_at_the_cursor() {
        // カーソルが語の途中: query はカーソルまで、語は空白まで
        assert_eq!(token_at("@foo bar", 3), token(Trigger::File, 0..4, "fo"));
        assert_eq!(
            token_at("@日本 x", "@日".len()),
            token(Trigger::File, 0..7, "日")
        );
        // カーソルが trigger の前（語の先頭）なら語は無い
        assert_eq!(token_at("@x", 0), None);
        assert_eq!(token_at("x @x", 2), None);
        // 空白の後ろ
        assert_eq!(token_at("@x ", 3), None);
        assert_eq!(token_at("", 0), None);
    }

    #[test]
    fn filtering_ignores_case_and_ranks_exact_then_prefix_matches() {
        assert_eq!(
            filtered(&["src/main.rs", "Main.rs", "README.md", "domain"], "MAIN"),
            ["Main.rs", "src/main.rs", "domain"]
        );
        // ASCII 以外も大文字小文字を区別しない
        assert_eq!(filtered(&["ÉTÉ", "x"], "été"), ["ÉTÉ"]);
        // 完全一致は渡された順に関係なく先頭一致より先、大文字小文字まで同じものが先
        assert_eq!(
            filtered(
                &["compact-all", "Compact", "compact", "recompact"],
                "compact"
            ),
            ["compact", "Compact", "compact-all", "recompact"]
        );
        assert_eq!(filtered(&["a", "b"], "zz"), Vec::<String>::new());
    }

    #[test]
    fn an_empty_query_matches_everything_in_order() {
        assert_eq!(filtered(&["b", "a", "c"], ""), ["b", "a", "c"]);
    }

    #[test]
    fn matches_are_cut_after_ranking() {
        let labels: Vec<String> = (0..=MAX_MATCHES).map(|i| format!("x{i}")).collect();
        let mut with_prefix: Vec<&str> = labels.iter().map(String::as_str).collect();
        assert_eq!(filtered(&with_prefix, "x").len(), MAX_MATCHES);
        // 101 件目にある先頭一致は、部分一致より先に並んで残る
        let mut middle: Vec<String> = (0..100).map(|i| format!("ax{i}")).collect();
        middle.push("xlast".into());
        with_prefix = middle.iter().map(String::as_str).collect();
        let result = filtered(&with_prefix, "x");
        assert_eq!(result.len(), MAX_MATCHES);
        assert_eq!(result[0], "xlast");
    }

    #[test]
    fn set_replaces_the_items_and_bumps_the_generation() {
        let mut completions = completions(Trigger::Command, &["a"]);
        let commands = completions.generation(Trigger::Command);
        let files = completions.generation(Trigger::File);
        completions.set(Trigger::Command, items(&["b", "c"]));
        assert_eq!(completions.items(Trigger::Command), items(&["b", "c"]));
        assert!(completions.items(Trigger::File).is_empty());
        assert_ne!(completions.generation(Trigger::Command), commands);
        // ほかの trigger の世代は変わらない
        assert_eq!(completions.generation(Trigger::File), files);
        assert!(completions.filter(Trigger::File, "").is_empty());
    }

    fn menu(count: usize) -> CompletionMenu {
        CompletionMenu::new(
            Token {
                trigger: Trigger::File,
                range: 0..1,
                query: String::new(),
            },
            (0..count).collect(),
            0,
        )
        .unwrap()
    }

    #[test]
    fn same_query_ignores_only_the_end_of_the_token() {
        let token = |range: Range<usize>, query: &str| Token {
            trigger: Trigger::File,
            range,
            query: query.into(),
        };
        assert!(token(0..3, "a").same_query(&token(0..5, "a")));
        // `"@a @a"` で別の語へ移ったときは別のメニュー
        assert!(!token(0..2, "a").same_query(&token(3..5, "a")));
        assert!(!token(0..3, "a").same_query(&token(0..3, "ab")));
        let command = Token {
            trigger: Trigger::Command,
            ..token(0..3, "a")
        };
        assert!(!command.same_query(&token(0..3, "a")));
    }

    #[test]
    fn a_menu_needs_a_match() {
        let token = Token {
            trigger: Trigger::File,
            range: 0..1,
            query: String::new(),
        };
        assert_eq!(CompletionMenu::new(token, vec![], 0), None);
    }

    #[test]
    fn selection_wraps_around() {
        let mut menu = menu(3);
        assert_eq!(menu.selected(), 0);
        menu.select_previous();
        assert_eq!(menu.selected(), 2);
        menu.select_next();
        assert_eq!(menu.selected(), 0);
        menu.select_next();
        assert_eq!(menu.selected(), 1);
    }

    #[test]
    fn the_visible_rows_follow_the_selection() {
        assert_eq!(menu(3).visible(), 0..3);
        assert_eq!(menu(VISIBLE_ROWS).visible(), 0..VISIBLE_ROWS);
        let mut menu = menu(12);
        assert_eq!(menu.visible(), 0..8);
        for _ in 0..8 {
            menu.select_next();
        }
        assert_eq!(menu.selected(), 8);
        assert_eq!(menu.visible(), 1..9);
        // 先頭から ↑ で末尾へ回ると、窓も末尾へ
        let mut menu = self::menu(12);
        menu.select_previous();
        assert_eq!(menu.selected(), 11);
        assert_eq!(menu.visible(), 4..12);
        // 末尾から ↓ で先頭へ
        menu.select_next();
        assert_eq!(menu.selected(), 0);
        assert_eq!(menu.visible(), 0..8);
        // 窓の中で動くときは窓をずらさない
        menu.select_previous();
        menu.select_previous();
        assert_eq!(menu.selected(), 10);
        assert_eq!(menu.visible(), 4..12);
    }

    #[test]
    fn accepting_replaces_the_whole_token_and_adds_a_space() {
        let text = "x @fo";
        let token = token_at(text, 5).unwrap();
        assert_eq!(
            accept(text, &token, "src/foo.rs"),
            Accept {
                range: 2..5,
                text: "@src/foo.rs ".into(),
                cursor: 2 + "@src/foo.rs ".len(),
            }
        );
        // カーソルが語の途中でも語全体を置き換え、続きの空白の後ろへ
        let text = "@foo bar";
        let token = token_at(text, 3).unwrap();
        assert_eq!(
            accept(text, &token, "food"),
            Accept {
                range: 0..4,
                text: "@food".into(),
                cursor: "@food ".len(),
            }
        );
        // 続きが改行なら空白を足し、カーソルは改行の手前（次の行へは行かない）
        let text = "/co\nnext";
        let token = token_at(text, 3).unwrap();
        assert_eq!(
            accept(text, &token, "compact"),
            Accept {
                range: 0..3,
                text: "/compact ".into(),
                cursor: "/compact ".len(),
            }
        );
        // マルチバイトの label
        let text = "@日";
        let token = token_at(text, text.len()).unwrap();
        assert_eq!(
            accept(text, &token, "日本.md"),
            Accept {
                range: 0..text.len(),
                text: "@日本.md ".into(),
                cursor: "@日本.md ".len(),
            }
        );
    }

    /// `text` のカーソル `cursor` の語を消した後の文字列とカーソル。
    fn removed(text: &str, cursor: usize) -> (String, usize) {
        let token = token_at(text, cursor).unwrap();
        let edit = remove(text, &token);
        assert!(edit.text.is_empty());
        let mut text = text.to_string();
        text.replace_range(edit.range, "");
        (text, edit.cursor)
    }

    #[test]
    fn removing_drops_the_token_and_one_following_space() {
        // 文の途中: 後ろの空白を 1 つ一緒に消す
        assert_eq!(removed("fix @sr now", 7), ("fix now".into(), 4));
        // 行頭
        assert_eq!(removed("@sr now", 3), ("now".into(), 0));
        // 行末
        assert_eq!(removed("fix @sr", 7), ("fix ".into(), 4));
        // 後ろが改行なら改行は残す
        assert_eq!(removed("fix @sr\nnow", 7), ("fix \nnow".into(), 4));
        assert_eq!(removed("a\n@", 3), ("a\n".into(), 2));
        // カーソルが語の途中でも語全体
        assert_eq!(removed("@src x", 3), ("x".into(), 0));
        // 空白は 1 つだけ
        assert_eq!(removed("@sr  now", 3), (" now".into(), 0));
        // 全角スペースとタブ（マルチバイトの空白も 1 文字分）
        assert_eq!(removed("fix @sr\u{3000}now", 7), ("fix now".into(), 4));
        assert_eq!(removed("@sr\tnow", 3), ("now".into(), 0));
    }
}
