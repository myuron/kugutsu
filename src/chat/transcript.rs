//! チャットビューが持つ中身。項目の並び・見出し・作業中の表示・リクエストの待ち行列。
//!
//! [`ChatChange`] を当てると、transcript の list のどこが変わったか（[`ListSplice`]）を返す。
//! 時刻は呼ぶ側から渡す（gpui のテストの時計で進められるように）。

use std::collections::VecDeque;
use std::ops::Range;
use std::time::{Duration, Instant};

use super::diff::{self, Diff};
use super::markdown::{self, Block};
use super::{
    AskId, AskRequest, ChatChange, ChatItem, Header, ItemId, TodoItem, TodoStatus, Working,
};

/// transcript の 1 項目と、描くために作っておいたもの。
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: ItemId,
    pub item: ChatItem,
    pub rendered: Rendered,
    /// tool の output を開いているか。
    pub expanded: bool,
}

/// 項目の中身から作っておく、描くためのもの。中身が変わったときだけ作り直す。
#[derive(Debug, Clone, PartialEq)]
pub enum Rendered {
    /// 中身をそのまま描く（user・tool・todo）。
    Plain,
    Markdown(Vec<Block>),
    Diff(Diff),
}

/// transcript の list の変わった範囲。`gpui::ListState::splice` に渡す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListSplice {
    pub range: Range<usize>,
    pub count: usize,
}

/// 作業中の表示の経過時間を数える時計。経過時間 = `now - since + offset`。
/// 引き算で起点を作らないので、`offset` がどんなに大きくても panic しない。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clock {
    since: Instant,
    offset: Duration,
}

impl Clock {
    /// `now` の時点で `offset` を指す時計。
    pub fn new(now: Instant, offset: Duration) -> Self {
        Self { since: now, offset }
    }

    pub fn elapsed(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.since)
            .saturating_add(self.offset)
    }
}

#[derive(Debug, Default)]
pub struct Transcript {
    entries: Vec<Entry>,
    header: Option<Header>,
    /// 作業中の表示と、その経過時間の時計。
    working: Option<(Working, Clock)>,
    asks: VecDeque<PendingAsk>,
}

/// 待ち行列のリクエストと、描くために解析しておいた body。
#[derive(Debug)]
struct PendingAsk {
    id: AskId,
    ask: AskRequest,
    /// question ごとの body の Markdown（question の順）。body が無ければ空。
    bodies: Vec<Vec<Block>>,
}

impl Transcript {
    /// `change` を当てる。transcript の list が変わったら、その範囲を返す。
    pub fn apply(&mut self, change: ChatChange, now: Instant) -> Option<ListSplice> {
        match change {
            ChatChange::Append { item_id, item } => {
                let index = self.entries.len();
                self.entries.push(Entry {
                    id: item_id,
                    rendered: render(&item),
                    item,
                    expanded: false,
                });
                Some(ListSplice {
                    range: index..index,
                    count: 1,
                })
            }
            ChatChange::Set { item_id, item } => {
                let index = self.index_of(item_id)?;
                let entry = &mut self.entries[index];
                entry.rendered = render(&item);
                entry.expanded &= has_output(&item);
                entry.item = item;
                Some(ListSplice {
                    range: index..index + 1,
                    count: 1,
                })
            }
            ChatChange::Clear => {
                let len = self.entries.len();
                self.entries.clear();
                Some(ListSplice {
                    range: 0..len,
                    count: 0,
                })
            }
            ChatChange::Header(header) => {
                self.header = header;
                None
            }
            ChatChange::Working(working) => {
                self.working = working.map(|working| {
                    let clock = match (self.working.take(), working.elapsed) {
                        // 表示中なら、数え直すよう頼まれない限り時計を保つ
                        (Some((_, clock)), None) => clock,
                        (_, elapsed) => Clock::new(now, elapsed.unwrap_or_default()),
                    };
                    (working, clock)
                });
                None
            }
            ChatChange::Ask { ask_id, ask } => {
                let bodies = ask
                    .questions()
                    .iter()
                    .map(|question| {
                        question
                            .body
                            .as_deref()
                            .map(markdown::parse)
                            .unwrap_or_default()
                    })
                    .collect();
                self.asks.push_back(PendingAsk {
                    id: ask_id,
                    ask,
                    bodies,
                });
                None
            }
            ChatChange::CancelAsk(ask_id) => {
                self.asks.retain(|pending| pending.id != ask_id);
                None
            }
            // 入力欄の候補・チップ・ドロップダウン。ChatView が先に取るので、ここには来ない
            ChatChange::Completions { .. } | ChatChange::Attach(_) | ChatChange::Dropdowns(_) => {
                None
            }
        }
    }

    /// 項目 `item` の位置。
    fn index_of(&self, item: ItemId) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == item)
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn header(&self) -> Option<&Header> {
        self.header.as_ref()
    }

    /// 作業中の表示と、その経過時間の時計。
    pub fn working(&self) -> Option<(&Working, Clock)> {
        self.working
            .as_ref()
            .map(|(working, clock)| (working, *clock))
    }

    /// 表示するリクエスト（待ち行列の先頭）。
    pub fn front_ask(&self) -> Option<(AskId, &AskRequest)> {
        self.asks.front().map(|pending| (pending.id, &pending.ask))
    }

    /// 表示するリクエストの `question` 番目（0 始まり）の body を解析したもの。リクエストや body が
    /// 無いときと、`question` が範囲外のときは空。
    pub fn front_ask_body(&self, question: usize) -> &[Block] {
        self.asks
            .front()
            .and_then(|pending| pending.bodies.get(question))
            .map_or(&[], Vec::as_slice)
    }

    /// 表示中のリクエストに答えたので、待ち行列から外す。外したリクエストの番号を返す。
    pub fn answer(&mut self) -> Option<AskId> {
        self.asks.pop_front().map(|pending| pending.id)
    }

    /// 項目 `item` の tool の output を開閉する。開閉できなければ `None`。描いた後に clear や
    /// append があっても、位置ではなく番号で引くので別の項目は開かない。
    pub fn toggle(&mut self, item: ItemId) -> Option<ListSplice> {
        let index = self.index_of(item)?;
        let entry = &mut self.entries[index];
        if !has_output(&entry.item) {
            return None;
        }
        entry.expanded = !entry.expanded;
        Some(ListSplice {
            range: index..index + 1,
            count: 1,
        })
    }

    /// Lua から切り離された。答えても届かないリクエストと、作業中の表示を消す。
    pub fn detach(&mut self) {
        self.asks.clear();
        self.working = None;
    }
}

/// 項目を描くために作っておくもの。
fn render(item: &ChatItem) -> Rendered {
    match item {
        ChatItem::Assistant(text) => Rendered::Markdown(markdown::parse(text)),
        ChatItem::Diff(item) => Rendered::Diff(diff::diff(&item.old, &item.new, item.line)),
        _ => Rendered::Plain,
    }
}

/// 開いて出す output がある tool か。
fn has_output(item: &ChatItem) -> bool {
    matches!(item, ChatItem::Tool(tool) if tool.output.is_some())
}

/// todo の完了数と全数。
pub fn todo_progress(items: &[TodoItem]) -> (usize, usize) {
    let done = items
        .iter()
        .filter(|item| item.status == TodoStatus::Done)
        .count();
    (done, items.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{Ask, AskOption, ToolCall, ToolStatus};

    fn assistant(text: &str) -> ChatItem {
        ChatItem::Assistant(text.into())
    }

    fn tool(output: Option<&str>) -> ChatItem {
        ChatItem::Tool(ToolCall {
            name: "Bash".into(),
            summary: None,
            status: ToolStatus::Running,
            output: output.map(Into::into),
            links: vec![],
        })
    }

    fn ask(title: &str) -> Ask {
        Ask {
            title: title.into(),
            header: None,
            tool: None,
            input: None,
            description: None,
            body: None,
            multiple: false,
            options: vec![AskOption {
                label: "Allow".into(),
                message: false,
                description: None,
            }],
        }
    }

    fn working(label: &str, elapsed: Option<u64>) -> ChatChange {
        ChatChange::Working(Some(Working {
            label: label.into(),
            detail: None,
            elapsed: elapsed.map(Duration::from_secs),
        }))
    }

    /// 作業中の表示の経過時間。表示していなければ `None`。
    fn elapsed(transcript: &Transcript, now: Instant) -> Option<Duration> {
        transcript.working().map(|(_, clock)| clock.elapsed(now))
    }

    fn splice(range: Range<usize>, count: usize) -> Option<ListSplice> {
        Some(ListSplice { range, count })
    }

    fn ids(transcript: &Transcript) -> Vec<ItemId> {
        transcript.entries().iter().map(|entry| entry.id).collect()
    }

    fn append(transcript: &mut Transcript, item_id: ItemId, item: ChatItem) -> Option<ListSplice> {
        transcript.apply(ChatChange::Append { item_id, item }, Instant::now())
    }

    fn set(transcript: &mut Transcript, item_id: ItemId, item: ChatItem) -> Option<ListSplice> {
        transcript.apply(ChatChange::Set { item_id, item }, Instant::now())
    }

    #[test]
    fn append_adds_at_the_end() {
        let mut transcript = Transcript::default();
        assert_eq!(append(&mut transcript, 0, assistant("a")), splice(0..0, 1));
        assert_eq!(append(&mut transcript, 1, assistant("b")), splice(1..1, 1));
        assert_eq!(ids(&transcript), [0, 1]);
    }

    #[test]
    fn set_replaces_the_item_with_the_id() {
        let mut transcript = Transcript::default();
        append(&mut transcript, 0, assistant("a"));
        append(&mut transcript, 1, assistant("b"));
        assert_eq!(set(&mut transcript, 1, assistant("c")), splice(1..2, 1));
        assert_eq!(transcript.entries()[1].item, assistant("c"));
        assert_eq!(set(&mut transcript, 9, assistant("x")), None);
        assert_eq!(ids(&transcript), [0, 1]);
    }

    #[test]
    fn clear_removes_the_items_and_new_ids_find_their_place() {
        let mut transcript = Transcript::default();
        append(&mut transcript, 0, assistant("a"));
        append(&mut transcript, 1, assistant("b"));
        transcript.apply(
            ChatChange::Ask {
                ask_id: 0,
                ask: ask("t").into(),
            },
            Instant::now(),
        );
        assert_eq!(
            transcript.apply(ChatChange::Clear, Instant::now()),
            splice(0..2, 0)
        );
        assert!(transcript.entries().is_empty());
        // ask は残す
        assert!(transcript.front_ask().is_some());
        assert_eq!(set(&mut transcript, 0, assistant("x")), None);
        append(&mut transcript, 2, assistant("c"));
        append(&mut transcript, 3, assistant("d"));
        assert_eq!(set(&mut transcript, 3, assistant("e")), splice(1..2, 1));
    }

    #[test]
    fn markdown_and_diffs_are_rendered_when_set() {
        let mut transcript = Transcript::default();
        append(&mut transcript, 0, assistant("a"));
        assert_eq!(
            transcript.entries()[0].rendered,
            Rendered::Markdown(markdown::parse("a"))
        );
        set(&mut transcript, 0, assistant("```\ncode\n```"));
        assert_eq!(
            transcript.entries()[0].rendered,
            Rendered::Markdown(markdown::parse("```\ncode\n```"))
        );
        let diff_item = ChatItem::Diff(crate::chat::DiffItem {
            path: "a".into(),
            old: "a\n".into(),
            new: "b\n".into(),
            line: 5,
            links: vec![],
        });
        append(&mut transcript, 1, diff_item);
        assert_eq!(
            transcript.entries()[1].rendered,
            Rendered::Diff(diff::diff("a\n", "b\n", 5))
        );
        append(&mut transcript, 2, tool(None));
        assert_eq!(transcript.entries()[2].rendered, Rendered::Plain);
    }

    #[test]
    fn tools_with_output_can_be_toggled() {
        let mut transcript = Transcript::default();
        // clear の後に足して、項目の番号と並びの位置をずらす
        append(&mut transcript, 0, assistant("cleared"));
        transcript.apply(ChatChange::Clear, Instant::now());
        append(&mut transcript, 10, assistant("a"));
        append(&mut transcript, 11, tool(None));
        append(&mut transcript, 12, tool(Some("out")));
        assert_eq!(transcript.toggle(10), None);
        assert_eq!(transcript.toggle(11), None);
        assert_eq!(transcript.toggle(2), None);
        assert_eq!(transcript.toggle(12), splice(2..3, 1));
        assert!(transcript.entries()[2].expanded);
        // 開いたまま中身を変えても開いたまま
        set(&mut transcript, 12, tool(Some("more")));
        assert!(transcript.entries()[2].expanded);
        // output が無くなったら閉じる
        set(&mut transcript, 12, tool(None));
        assert!(!transcript.entries()[2].expanded);
        set(&mut transcript, 12, tool(Some("again")));
        assert!(!transcript.entries()[2].expanded);
        transcript.toggle(12);
        transcript.toggle(12);
        assert!(!transcript.entries()[2].expanded);
    }

    #[test]
    fn header_is_replaced_or_removed() {
        let mut transcript = Transcript::default();
        let header = Header {
            title: "t".into(),
            directory: None,
            branch: None,
            context: None,
            links: vec![],
        };
        assert_eq!(
            transcript.apply(ChatChange::Header(Some(header.clone())), Instant::now()),
            None
        );
        assert_eq!(transcript.header(), Some(&header));
        transcript.apply(ChatChange::Header(None), Instant::now());
        assert_eq!(transcript.header(), None);
    }

    #[test]
    fn asks_are_shown_one_at_a_time_in_order() {
        let mut transcript = Transcript::default();
        let now = Instant::now();
        assert_eq!(transcript.front_ask(), None);
        transcript.apply(
            ChatChange::Ask {
                ask_id: 0,
                ask: ask("first").into(),
            },
            now,
        );
        transcript.apply(
            ChatChange::Ask {
                ask_id: 1,
                ask: ask("second").into(),
            },
            now,
        );
        assert_eq!(transcript.front_ask(), Some((0, &ask("first").into())));
        assert_eq!(transcript.answer(), Some(0));
        assert_eq!(transcript.front_ask(), Some((1, &ask("second").into())));
        assert_eq!(transcript.answer(), Some(1));
        assert_eq!(transcript.answer(), None);
    }

    #[test]
    fn asks_can_be_cancelled() {
        let mut transcript = Transcript::default();
        let now = Instant::now();
        transcript.apply(
            ChatChange::Ask {
                ask_id: 0,
                ask: ask("first").into(),
            },
            now,
        );
        transcript.apply(
            ChatChange::Ask {
                ask_id: 1,
                ask: ask("second").into(),
            },
            now,
        );
        transcript.apply(
            ChatChange::Ask {
                ask_id: 2,
                ask: ask("third").into(),
            },
            now,
        );
        // 後ろのものを取り消しても、表示中のものはそのまま
        assert_eq!(transcript.apply(ChatChange::CancelAsk(1), now), None);
        assert_eq!(transcript.front_ask().map(|(id, _)| id), Some(0));
        // 表示中のものを取り消すと次が出る
        transcript.apply(ChatChange::CancelAsk(0), now);
        assert_eq!(transcript.front_ask().map(|(id, _)| id), Some(2));
        // 知らない id・答え済みの id は無視する
        transcript.apply(ChatChange::CancelAsk(0), now);
        transcript.apply(ChatChange::CancelAsk(9), now);
        assert_eq!(transcript.front_ask().map(|(id, _)| id), Some(2));
    }

    #[test]
    fn ask_bodies_are_parsed_as_markdown() {
        let mut transcript = Transcript::default();
        let now = Instant::now();
        let with_body = |body: Option<&str>| Ask {
            body: body.map(Into::into),
            ..ask("t")
        };
        let bodies = [
            Some("# Plan\n\n- step"),
            None,
            Some(""),
            Some("\n\n"),
            Some("cancelled"),
            Some("last"),
        ];
        for (ask_id, body) in (0..).zip(bodies) {
            transcript.apply(
                ChatChange::Ask {
                    ask_id,
                    ask: with_body(body).into(),
                },
                now,
            );
        }
        assert_eq!(
            transcript.front_ask_body(0),
            markdown::parse("# Plan\n\n- step").as_slice()
        );
        // 後ろのものを取り消しても、表示中の body はそのまま
        transcript.apply(ChatChange::CancelAsk(4), now);
        assert_eq!(
            transcript.front_ask_body(0),
            markdown::parse("# Plan\n\n- step").as_slice()
        );
        // body 無し・空・空白だけは空。答えても取り消しても次の body に替わる
        transcript.answer();
        assert!(transcript.front_ask_body(0).is_empty());
        transcript.apply(ChatChange::CancelAsk(1), now);
        assert!(transcript.front_ask_body(0).is_empty());
        transcript.answer();
        assert!(transcript.front_ask_body(0).is_empty());
        transcript.answer();
        assert_eq!(
            transcript.front_ask_body(0),
            markdown::parse("last").as_slice()
        );
        transcript.detach();
        assert!(transcript.front_ask_body(0).is_empty());
    }

    #[test]
    fn question_bodies_are_parsed_per_question_in_one_request() {
        let mut transcript = Transcript::default();
        let now = Instant::now();
        let with_body = |body: Option<&str>| Ask {
            body: body.map(Into::into),
            ..ask("t")
        };
        let questions = AskRequest::Questions(vec![
            with_body(Some("first")),
            with_body(None),
            with_body(Some("# third")),
        ]);
        transcript.apply(
            ChatChange::Ask {
                ask_id: 0,
                ask: questions.clone(),
            },
            now,
        );
        transcript.apply(
            ChatChange::Ask {
                ask_id: 1,
                ask: ask("next").into(),
            },
            now,
        );
        assert_eq!(transcript.front_ask(), Some((0, &questions)));
        assert_eq!(
            transcript.front_ask_body(0),
            markdown::parse("first").as_slice()
        );
        assert!(transcript.front_ask_body(1).is_empty());
        assert_eq!(
            transcript.front_ask_body(2),
            markdown::parse("# third").as_slice()
        );
        // 範囲外（Submit タブ）は空
        assert!(transcript.front_ask_body(3).is_empty());
        // リクエスト全体が待ち行列の 1 件
        transcript.answer();
        assert_eq!(transcript.front_ask(), Some((1, &ask("next").into())));
        transcript.apply(
            ChatChange::Ask {
                ask_id: 2,
                ask: questions.clone(),
            },
            now,
        );
        transcript.apply(ChatChange::CancelAsk(1), now);
        assert_eq!(transcript.front_ask(), Some((2, &questions)));
        transcript.apply(ChatChange::CancelAsk(2), now);
        assert_eq!(transcript.front_ask(), None);
    }

    #[test]
    fn working_counts_from_when_it_is_shown() {
        let mut transcript = Transcript::default();
        let start = Instant::now();
        assert_eq!(elapsed(&transcript, start), None);
        transcript.apply(working("Bash", None), start);
        assert_eq!(
            transcript.working().map(|(w, _)| w.label.as_str()),
            Some("Bash")
        );
        let later = start + Duration::from_secs(5);
        assert_eq!(elapsed(&transcript, later), Some(Duration::from_secs(5)));
        // 表示中に変えても数え続ける
        transcript.apply(working("Read", None), later);
        assert_eq!(
            transcript.working().map(|(w, _)| w.label.as_str()),
            Some("Read")
        );
        assert_eq!(
            elapsed(&transcript, later + Duration::from_secs(1)),
            Some(Duration::from_secs(6))
        );
        // elapsed を渡すとそこから数え直す
        transcript.apply(working("Read", Some(100)), later);
        assert_eq!(
            elapsed(&transcript, later + Duration::from_secs(1)),
            Some(Duration::from_secs(101))
        );
        transcript.apply(ChatChange::Working(None), later);
        assert!(transcript.working().is_none());
        assert_eq!(elapsed(&transcript, later), None);
        // 消した後に出し直すと 0 から
        transcript.apply(working("Bash", None), later);
        assert_eq!(elapsed(&transcript, later), Some(Duration::ZERO));
    }

    #[test]
    fn a_large_elapsed_does_not_panic() {
        let mut transcript = Transcript::default();
        let now = Instant::now();
        transcript.apply(working("x", Some(604_800)), now);
        assert_eq!(
            elapsed(&transcript, now),
            Some(Duration::from_secs(604_800))
        );
    }

    #[test]
    fn detach_drops_asks_and_working() {
        let mut transcript = Transcript::default();
        let now = Instant::now();
        append(&mut transcript, 0, assistant("a"));
        transcript.apply(
            ChatChange::Ask {
                ask_id: 0,
                ask: ask("t").into(),
            },
            now,
        );
        transcript.apply(working("x", None), now);
        transcript.detach();
        assert_eq!(transcript.front_ask(), None);
        assert!(transcript.working().is_none());
        assert_eq!(ids(&transcript), [0]);
    }

    #[test]
    fn todo_progress_counts_done_items() {
        let item = |status| TodoItem {
            text: "x".into(),
            status,
        };
        assert_eq!(todo_progress(&[]), (0, 0));
        assert_eq!(
            todo_progress(&[
                item(TodoStatus::Done),
                item(TodoStatus::InProgress),
                item(TodoStatus::Pending),
            ]),
            (1, 3)
        );
    }
}
