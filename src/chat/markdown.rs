//! assistant のメッセージの Markdown を、描くためのブロックの並びにする。
//!
//! 段落・見出し・コードブロック・箇条書き・引用・罫線と、inline code・強調だけを扱う。
//! 表・画像・HTML は書かれた文字のまま出す。リンクは文字だけ。

use pulldown_cmark::{CodeBlockKind, Event, Tag, TagEnd};

/// 描くときの 1 ブロック。
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Paragraph(Vec<Span>),
    /// `level` は 1–6。
    Heading {
        level: u8,
        spans: Vec<Span>,
    },
    Code {
        language: Option<String>,
        text: String,
    },
    /// 箇条書きの 1 項目。`depth` は入れ子の深さ（0 始まり）。
    ListItem {
        depth: usize,
        marker: Marker,
        spans: Vec<Span>,
    },
    Quote(Vec<Span>),
    Rule,
}

/// 箇条書きの印。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Marker {
    Bullet,
    Number(u64),
}

/// 同じ見た目の文字の並び。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub code: bool,
    pub strong: bool,
    pub emphasis: bool,
}

/// `text` を解析する。
pub fn parse(text: &str) -> Vec<Block> {
    let mut parser = Parser::default();
    for event in pulldown_cmark::Parser::new(text) {
        parser.event(event);
    }
    parser.blocks
}

/// イベントを順に受け取って、ブロックに積む。
#[derive(Default)]
struct Parser {
    blocks: Vec<Block>,
    /// まだブロックにしていない文字。
    spans: Vec<Span>,
    strong: usize,
    emphasis: usize,
    quote: usize,
    /// 入れ子の箇条書き。番号つきなら次の番号。
    lists: Vec<Option<u64>>,
    /// 開いている項目の印。印を使ってブロックにしたら `None`。
    item: Option<Marker>,
    heading: Option<u8>,
    /// コードブロックの中なら、その言語と文字。
    code_block: Option<(Option<String>, String)>,
}

impl Parser {
    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => match &mut self.code_block {
                Some((_, code)) => code.push_str(&text),
                None => self.push(&text, false),
            },
            Event::Code(text) => self.push(&text, true),
            // HTML ブロックは 1 行ずつ（改行を含めて）届く。最後の改行は flush で落とす
            Event::Html(text) | Event::InlineHtml(text) => self.push(&text, false),
            Event::SoftBreak | Event::HardBreak => self.push("\n", false),
            Event::Rule => {
                self.flush();
                self.blocks.push(Block::Rule);
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => self.push(&text, true),
            Event::FootnoteReference(text) => self.push(&text, false),
            Event::TaskListMarker(done) => self.push(if done { "[x] " } else { "[ ] " }, false),
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush();
                self.heading = Some(level as u8);
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let language = match kind {
                    CodeBlockKind::Fenced(language) if !language.is_empty() => {
                        Some(language.to_string())
                    }
                    _ => None,
                };
                self.code_block = Some((language, String::new()));
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote += 1;
            }
            Tag::List(start) => {
                // 項目の中の入れ子の箇条書きは、親の項目の文字を先にブロックにする
                self.flush();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let marker = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = Marker::Number(*number);
                        *number += 1;
                        marker
                    }
                    _ => Marker::Bullet,
                };
                self.item = Some(marker);
            }
            Tag::Paragraph if !self.spans.is_empty() => {
                // 項目の中の 2 つ目の段落などは、改行でつなぐ
                self.push("\n", false);
            }
            Tag::Strong => self.strong += 1,
            Tag::Emphasis => self.emphasis += 1,
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph if self.item.is_none() => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.heading = None;
            }
            TagEnd::CodeBlock => {
                if let Some((language, text)) = self.code_block.take() {
                    let text = text.trim_end_matches('\n').to_string();
                    self.blocks.push(Block::Code { language, text });
                }
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_sub(1);
            }
            TagEnd::List(_) => {
                self.lists.pop();
            }
            TagEnd::Item => {
                self.flush();
                self.item = None;
            }
            TagEnd::HtmlBlock => self.flush(),
            TagEnd::Strong => self.strong = self.strong.saturating_sub(1),
            TagEnd::Emphasis => self.emphasis = self.emphasis.saturating_sub(1),
            _ => {}
        }
    }

    /// 今の見た目で文字を足す。同じ見た目の文字が続いていればつなげる。
    fn push(&mut self, text: &str, code: bool) {
        if text.is_empty() {
            return;
        }
        let span = Span {
            text: String::new(),
            code,
            strong: self.strong > 0,
            emphasis: self.emphasis > 0,
        };
        match self.spans.last_mut() {
            Some(last)
                if (last.code, last.strong, last.emphasis)
                    == (span.code, span.strong, span.emphasis) =>
            {
                last.text.push_str(text);
            }
            _ => self.spans.push(Span {
                text: text.to_string(),
                ..span
            }),
        }
    }

    /// 溜まった文字を、今いる場所に合ったブロックにする。
    fn flush(&mut self) {
        // 次の段落の前に足した改行などで終わらないようにする
        if let Some(last) = self.spans.last_mut()
            && !last.code
        {
            let trimmed = last.text.trim_end_matches('\n').len();
            last.text.truncate(trimmed);
            if last.text.is_empty() {
                self.spans.pop();
            }
        }
        if self.spans.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.spans);
        let block = if let Some(level) = self.heading {
            Block::Heading { level, spans }
        } else if let Some(marker) = self.item.take() {
            Block::ListItem {
                depth: self.lists.len().saturating_sub(1),
                marker,
                spans,
            }
        } else if self.quote > 0 {
            Block::Quote(spans)
        } else {
            Block::Paragraph(spans)
        };
        self.blocks.push(block);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Span {
        Span {
            text: text.into(),
            ..Span::default()
        }
    }

    fn code(text: &str) -> Span {
        Span {
            text: text.into(),
            code: true,
            ..Span::default()
        }
    }

    #[test]
    fn empty_text_has_no_blocks() {
        assert_eq!(parse(""), []);
    }

    #[test]
    fn paragraphs_keep_inline_code_and_emphasis() {
        assert_eq!(
            parse("Use `render_row` **now** and *here*.\n\nNext."),
            [
                Block::Paragraph(vec![
                    plain("Use "),
                    code("render_row"),
                    plain(" "),
                    Span {
                        text: "now".into(),
                        strong: true,
                        ..Span::default()
                    },
                    plain(" and "),
                    Span {
                        text: "here".into(),
                        emphasis: true,
                        ..Span::default()
                    },
                    plain("."),
                ]),
                Block::Paragraph(vec![plain("Next.")]),
            ]
        );
    }

    #[test]
    fn line_breaks_inside_a_paragraph_are_kept() {
        assert_eq!(
            parse("one\ntwo"),
            [Block::Paragraph(vec![plain("one\ntwo")])]
        );
    }

    #[test]
    fn links_keep_only_their_text() {
        assert_eq!(
            parse("See [the docs](https://example.com)."),
            [Block::Paragraph(vec![plain("See the docs.")])]
        );
    }

    #[test]
    fn code_blocks_keep_their_text_and_language() {
        assert_eq!(
            parse("```rust\nfn main() {}\n```\n\n    indented\n"),
            [
                Block::Code {
                    language: Some("rust".into()),
                    text: "fn main() {}".into(),
                },
                Block::Code {
                    language: None,
                    text: "indented".into(),
                },
            ]
        );
    }

    #[test]
    fn headings_have_a_level() {
        assert_eq!(
            parse("## Plan"),
            [Block::Heading {
                level: 2,
                spans: vec![plain("Plan")],
            }]
        );
    }

    #[test]
    fn lists_are_items_with_markers_and_depth() {
        assert_eq!(
            parse("- a\n  - b\n- `c`\n\n3. x\n4. y"),
            [
                Block::ListItem {
                    depth: 0,
                    marker: Marker::Bullet,
                    spans: vec![plain("a")],
                },
                Block::ListItem {
                    depth: 1,
                    marker: Marker::Bullet,
                    spans: vec![plain("b")],
                },
                Block::ListItem {
                    depth: 0,
                    marker: Marker::Bullet,
                    spans: vec![code("c")],
                },
                Block::ListItem {
                    depth: 0,
                    marker: Marker::Number(3),
                    spans: vec![plain("x")],
                },
                Block::ListItem {
                    depth: 0,
                    marker: Marker::Number(4),
                    spans: vec![plain("y")],
                },
            ]
        );
    }

    #[test]
    fn quotes_and_rules() {
        assert_eq!(
            parse("> quoted\n\n---\n\nafter"),
            [
                Block::Quote(vec![plain("quoted")]),
                Block::Rule,
                Block::Paragraph(vec![plain("after")]),
            ]
        );
    }

    #[test]
    fn html_is_shown_as_text() {
        assert_eq!(
            parse("a <b>bold</b>"),
            [Block::Paragraph(vec![plain("a <b>bold</b>")])]
        );
        assert_eq!(
            parse("<div>x</div>"),
            [Block::Paragraph(vec![plain("<div>x</div>")])]
        );
        assert_eq!(
            parse("<div>\n<p>x</p>\n</div>\n\nafter"),
            [
                Block::Paragraph(vec![plain("<div>\n<p>x</p>\n</div>")]),
                Block::Paragraph(vec![plain("after")]),
            ]
        );
    }
}
