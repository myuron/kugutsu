//! エージェントのチャットビューの中身。プラグインが Lua から流し込み、`ChatView` が描く。
//! gpui には依存しない。

pub mod diff;
pub mod markdown;
pub mod transcript;

use std::time::Duration;

/// diff と tool の output で、出す行の数の上限。超えた分は数だけ出す。
pub const MAX_LINES: usize = 200;

/// transcript の項目の番号。ビューごとに 0 から振る。
pub type ItemId = u64;
/// リクエスト（`view:ask`）の番号。ビューごとに 0 から振る。
pub type AskId = u64;

/// transcript の 1 項目。
#[derive(Debug, Clone, PartialEq)]
pub enum ChatItem {
    User(UserMessage),
    /// Markdown の文字。
    Assistant(String),
    Tool(ToolCall),
    Diff(DiffItem),
    Todo(Vec<TodoItem>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct UserMessage {
    pub text: String,
    /// 添付（ファイル名などのチップ）。
    pub attachments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub name: String,
    /// 1 行の要約（ファイル名やコマンドなど）。
    pub summary: Option<String>,
    pub status: ToolStatus,
    /// 開いたときに出す出力。
    pub output: Option<String>,
    pub links: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Done,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiffItem {
    pub path: String,
    pub old: String,
    pub new: String,
    /// `old` の 1 行目のファイル上の行番号。
    pub line: u32,
    pub links: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TodoItem {
    pub text: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Done,
}

/// セッションの見出しの行。
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub title: String,
    pub directory: Option<String>,
    pub branch: Option<String>,
    /// コンテキストの使用率（0–1）。
    pub context: Option<f64>,
    pub links: Vec<String>,
}

/// 作業中の表示。
#[derive(Debug, Clone, PartialEq)]
pub struct Working {
    pub label: String,
    pub detail: Option<String>,
    /// 経過時間をこの値から数え直す。`None` なら表示中の経過時間を続ける。
    pub elapsed: Option<Duration>,
}

/// `view:ask` のリクエスト。
#[derive(Debug, Clone, PartialEq)]
pub enum AskRequest {
    /// `questions` の無いリクエスト。option を選ぶとすぐ答える。
    One(Ask),
    /// `questions` のリクエスト。question をタブで切り替えて答え、Submit でまとめて答える。
    /// 1 問以上で、どの question も `tool` と `input` を持たない。
    Questions(Vec<Ask>),
}

impl AskRequest {
    /// リクエストの question（`One` なら 1 つ）。
    pub fn questions(&self) -> &[Ask] {
        match self {
            Self::One(ask) => std::slice::from_ref(ask),
            Self::Questions(questions) => questions,
        }
    }

    /// question をタブで切り替えるリクエスト（`questions`）か。
    pub fn is_tabbed(&self) -> bool {
        matches!(self, Self::Questions(_))
    }
}

impl From<Ask> for AskRequest {
    fn from(ask: Ask) -> Self {
        Self::One(ask)
    }
}

/// 許可の確認や質問（`view:ask` のリクエスト、または `questions` の 1 問）。
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub title: String,
    /// タイトルの上にチップで出す短いラベル（質問の "Auth method" など）。空や改行は含まない。
    pub header: Option<String>,
    /// ツールの名前（タイトルの行の右端に出す。長ければ切り詰める）。
    pub tool: Option<String>,
    /// 実行するコマンドや入力。
    pub input: Option<String>,
    pub description: Option<String>,
    /// 判断の材料になる長い文（Markdown。assistant の項目と同じく描く）。
    pub body: Option<String>,
    /// option をいくつでもチェックして答える（チェックリスト）。
    pub multiple: bool,
    /// 1–9 個。
    pub options: Vec<AskOption>,
}

/// リクエストへの答えで選んだ option（1 始まり）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskChoice {
    /// 1 つだけ選ぶリクエストで選んだ option。
    One(usize),
    /// `multiple` のリクエストでチェックした option。option の順で、空にはならない。
    Many(Vec<usize>),
}

/// question 1 つへの答え。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskAnswer {
    pub choice: AskChoice,
    /// message の option に書いたメッセージ。空白だけなら `None`。
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AskOption {
    pub label: String,
    /// 選んだら、答えにメッセージを書いてもらう。
    pub message: bool,
    /// label の下に小さく添える説明。空ではない。
    pub description: Option<String>,
}

/// 入力欄の補完を始める文字。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// `/`: コマンド。入力の先頭でだけ補完する。
    Command,
    /// `@`: ファイル。語の先頭で補完する。
    File,
}

impl Trigger {
    const ALL: [Trigger; 2] = [Trigger::Command, Trigger::File];

    pub fn as_char(self) -> char {
        match self {
            Self::Command => '/',
            Self::File => '@',
        }
    }

    pub fn from_char(c: char) -> Option<Self> {
        Self::ALL.into_iter().find(|trigger| trigger.as_char() == c)
    }
}

/// テストで label だけの候補を作る。
#[cfg(test)]
impl From<&str> for CompletionItem {
    fn from(label: &str) -> Self {
        Self {
            label: label.into(),
            detail: None,
        }
    }
}

/// 補完の候補。入れるのは trigger と `label`。
#[derive(Debug, Clone, PartialEq)]
pub struct CompletionItem {
    /// 空でなく、改行を含まない。
    pub label: String,
    /// 候補の横に出す説明。
    pub detail: Option<String>,
}

/// チャットビューへの変更。Lua で検証し、ビューが [`Transcript`] か入力欄に当てる。
#[derive(Debug, Clone, PartialEq)]
pub enum ChatChange {
    Append {
        item_id: ItemId,
        item: ChatItem,
    },
    /// 項目を丸ごと置き換える（`view:update`）。
    Set {
        item_id: ItemId,
        item: ChatItem,
    },
    /// transcript の項目を消す（ask は残す）。
    Clear,
    Header(Option<Header>),
    Working(Option<Working>),
    Ask {
        ask_id: AskId,
        ask: AskRequest,
    },
    CancelAsk(AskId),
    /// 入力欄の補完の候補を置き換える（`view:set_completions`）。空なら消す。
    Completions {
        trigger: Trigger,
        items: Vec<CompletionItem>,
    },
    /// 入力欄にチップを足す（`view:attach`）。同じ value のチップがあれば何もしない。
    Attach(Attachment),
    /// コントロールの行のドロップダウンを置き換える（`view:set_dropdowns`）。空なら消す。
    Dropdowns(Vec<Dropdown>),
}

/// コントロールの行のドロップダウン（permission mode や model など。意味はプラグインが決める）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropdown {
    /// `on_select` で見分ける名前。ドロップダウンどうしで重複しない。
    pub id: String,
    /// 1 個以上。value は重複しない。
    pub options: Vec<DropdownOption>,
    /// 選ばれている option の位置。
    pub selected: usize,
    /// メニューを開閉するキー（例: "alt-p"）。gpui のキーの表記で、解析できることは確かめてある。
    pub key: Option<String>,
    /// 次の option を選ぶキー（例: permission mode の "shift-tab"）。
    pub cycle_key: Option<String>,
}

impl Dropdown {
    /// 選ばれている option の value。
    pub fn selected_value(&self) -> &str {
        &self.options[self.selected].value
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropdownOption {
    /// `on_select` に渡す値。空でなく、改行を含まない。
    pub value: String,
    /// ボタンとメニューに出す名前。空でなく、改行を含まない。
    pub label: String,
}

/// 入力欄のチップ（`view:attach` や `@` の補完で足す）。送ると `on_submit` に渡る。
///
/// transcript の [`UserMessage::attachments`] は表示するだけの名前で、プラグインが
/// `on_submit` で受け取った `label` を `view:append` に渡して出す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// チップに出す名前。空でなく、改行を含まない。
    pub label: String,
    /// プラグインが使う値（ファイルのパスなど）。チップの重複はこれで見分ける。
    pub value: String,
}

/// チャットビューでのユーザーの操作。Lua のコールバックに渡す。
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// 入力欄で Enter（`on_submit`）。`attachments` は送った時点のチップ。
    Submit {
        text: String,
        attachments: Vec<Attachment>,
    },
    /// Esc（`on_interrupt`）。
    Interrupt,
    /// リンクのクリック（`on_link`）。`item` は項目の番号で、見出しなら `None`。
    Link { item: Option<ItemId>, label: String },
    /// リクエストへの答え（`view:ask` の callback）。
    Answer {
        ask: AskId,
        choice: AskChoice,
        message: Option<String>,
    },
    /// `questions` のリクエストへの答え（`view:ask` の callback）。question の順に 1 つずつ。
    AnswerQuestions { ask: AskId, answers: Vec<AskAnswer> },
    /// ドロップダウンで今と違う option を選んだ（`on_select`）。`dropdown` はドロップダウンの id。
    Select { dropdown: String, value: String },
}
