//! `kugutsu.view.open(opts)`。プラグインのビュー（チャットビューや、コマンドを指定した
//! ターミナル）をアクティブな workspace の新しいタブとして開き、ハンドルで書き換える。
//!
//! Lua から呼ばれたときは検証して [`Views`]（Lua の app data）に積むだけで、ビューが
//! [`take_requests`] で取り出してタブを開く・書き換える・閉じる。タブが閉じたら
//! [`dispatch_close`] で `on_close` を、チャットビューで操作されたら [`dispatch_chat_event`] で
//! そのコールバックを呼ぶ。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use mlua::{Function, Lua, Table, Value};

use super::chat::{
    parse_ask_request, parse_attachment, parse_completion_items, parse_dropdowns, parse_header,
    parse_item, parse_trigger, parse_working,
};
use super::fields::value_text;
use super::lua_type_name;
use super::process::expand_home;
use super::system;
use crate::agents::AgentState;
use crate::chat::{AskChoice, AskId, ChatChange, ChatEvent, ChatItem, ItemId};
use crate::icons::Icon;

/// `kugutsu.view.open` で開いたビューの番号。Lua state ごとに 0 から振る。
pub type ViewId = u64;

/// ビューへの操作。頼まれた順に行う。
#[derive(Debug, Clone, PartialEq)]
pub enum ViewRequest {
    Open {
        id: ViewId,
        spec: ViewSpec,
    },
    SetTitle {
        id: ViewId,
        title: String,
    },
    /// ビューで動く Agent を報告する。`None` なら外す。
    SetAgent {
        id: ViewId,
        agent: Option<ReportedAgent>,
    },
    Close {
        id: ViewId,
    },
    /// チャットビューの中身を変える（`view:append` など）。
    Chat {
        id: ViewId,
        change: ChatChange,
    },
}

/// プラグインが `view:set_agent` で報告した Agent。
#[derive(Debug, Clone, PartialEq)]
pub struct ReportedAgent {
    /// サイドバーに出す Agent の名前（`"Claude Code"` など）。空にはならない。
    pub kind: String,
    /// working・blocked・idle のどれか。done は Kugutsu が導くので報告されない。
    pub state: AgentState,
}

/// `set_agent` の `state` に指定できる状態。
const REPORTABLE_STATES: &[(&str, AgentState)] = &[
    ("working", AgentState::Working),
    ("blocked", AgentState::Blocked),
    ("idle", AgentState::Idle),
];

/// 開くビュー。
#[derive(Debug, Clone, PartialEq)]
pub struct ViewSpec {
    pub kind: ViewKind,
    /// タブなどに出す名前。`None` なら中身から決める。
    pub title: Option<String>,
    /// タブのアイコン。`None` なら中身の既定。
    pub icon: Option<Icon>,
}

/// ビューの中身。
#[derive(Debug, Clone, PartialEq)]
pub enum ViewKind {
    /// エージェントのチャットビュー。
    Chat,
    /// ターミナル。`program` が `None` なら新しいタブと同じプログラム、`cwd` が `None` なら
    /// kugutsu の作業ディレクトリで起動する。
    Terminal {
        program: Option<(String, Vec<String>)>,
        cwd: Option<PathBuf>,
    },
}

/// プラグインが `icon` に指定できる名前。UI の内部のアイコンは公開しない。
const ICONS: &[(&str, Icon)] = &[("chat", Icon::Chat), ("terminal", Icon::Terminal)];

/// Lua state の app data に置く、`kugutsu.view.open` で開いたビュー。
#[derive(Default)]
struct Views {
    next_id: ViewId,
    /// まだ閉じていないビュー。
    /// mlua の値は Lua を弱参照で持つので、app data に置いても循環参照にならない。
    active: HashMap<ViewId, ActiveView>,
    /// まだビューに渡していない操作。
    requests: Vec<ViewRequest>,
}

/// 閉じていないビュー。
struct ActiveView {
    on_close: Option<Function>,
    /// チャットビューなら、その状態。ターミナルなら `None`。
    chat: Option<ChatState>,
}

/// `kugutsu.view.open` に渡したコールバック。
#[derive(Default)]
struct Callbacks {
    on_close: Option<Function>,
    chat: ChatCallbacks,
}

/// チャットビューでだけ指定できるコールバック。[`ChatCallbacks::NAMES`] の順に持つ。
#[derive(Default)]
struct ChatCallbacks([Option<Function>; 4]);

impl ChatCallbacks {
    /// コールバックの名前（`kugutsu.view.open` のキー）。
    const NAMES: [&'static str; 4] = ["on_submit", "on_interrupt", "on_link", "on_select"];

    /// 名前 `name` のコールバックを入れる場所。チャットのコールバックでなければ `None`。
    fn slot(&mut self, name: &str) -> Option<&mut Option<Function>> {
        let index = Self::NAMES
            .iter()
            .position(|candidate| *candidate == name)?;
        Some(&mut self.0[index])
    }

    /// 指定されたコールバックのうち、最初のものの名前。
    fn first_given(&self) -> Option<&'static str> {
        Self::NAMES
            .into_iter()
            .zip(&self.0)
            .find(|(_, function)| function.is_some())
            .map(|(name, _)| name)
    }

    /// 操作 `event` を受け取るコールバック（ask の答えは除く）。
    fn for_event(&self, event: &ChatEvent) -> Option<Function> {
        let name = match event {
            ChatEvent::Submit { .. } => "on_submit",
            ChatEvent::Interrupt => "on_interrupt",
            ChatEvent::Link { .. } => "on_link",
            ChatEvent::Answer { .. } | ChatEvent::AnswerQuestions { .. } => return None,
            ChatEvent::Select { .. } => "on_select",
        };
        // 位置ではなく名前で引くので、NAMES の並びを変えても取り違えない
        let index = Self::NAMES
            .iter()
            .position(|candidate| *candidate == name)
            .expect("every chat callback is listed in NAMES");
        self.0[index].clone()
    }
}

/// チャットビューのコールバックと、Lua 側で覚えておく中身。
#[derive(Default)]
struct ChatState {
    callbacks: ChatCallbacks,
    next_item: ItemId,
    next_ask: AskId,
    /// 項目ごとの、検証済みのフィールドの写し（浅いコピー）。`view:update` でここに重ねて
    /// 検証し直す。入れ子の table はプラグインと共有するが、update のたびに検証する。
    items: HashMap<ItemId, Table>,
    /// 答えを待っているリクエストの callback。
    asks: HashMap<AskId, Function>,
}

/// PRELUDE に渡す `open` / `set_title` / `set_agent` / `close` とチャットビューの関数。
/// `home` は `cwd` の先頭の `~` を置き換えるディレクトリ。
pub(super) fn functions(lua: &Lua, home: Option<PathBuf>) -> mlua::Result<Table> {
    lua.set_app_data(Views::default());
    let open = lua.create_function(move |lua, opts: Value| {
        let opened = parse(&opts, home.as_deref())
            .map(|(spec, callbacks)| register(lua, spec, callbacks))
            .map_err(|reason| format!("kugutsu.view.open: {reason}"));
        Ok(match opened {
            Ok(id) => (Some(id), None),
            Err(err) => (None, Some(err)),
        })
    })?;
    let set_title = lua.create_function(|lua, (id, title): (ViewId, Value)| {
        let Value::String(title) = title else {
            return Ok(Some(format!(
                "kugutsu.view: set_title: expected string, got {}",
                lua_type_name(&title)
            )));
        };
        let title = title.to_string_lossy();
        request(lua, id, ViewRequest::SetTitle { id, title });
        Ok(None)
    })?;
    let set_agent = lua.create_function(|lua, (id, agent): (ViewId, Value)| {
        let agent = match parse_agent(&agent) {
            Ok(agent) => agent,
            Err(reason) => return Ok(Some(format!("kugutsu.view: set_agent: {reason}"))),
        };
        request(lua, id, ViewRequest::SetAgent { id, agent });
        Ok(None)
    })?;
    let close = lua.create_function(|lua, id: ViewId| {
        request(lua, id, ViewRequest::Close { id });
        Ok(())
    })?;
    let functions = lua.create_table()?;
    functions.set("open", open)?;
    functions.set("set_title", set_title)?;
    functions.set("set_agent", set_agent)?;
    functions.set("close", close)?;
    chat_functions(lua, &functions)?;
    Ok(functions)
}

/// チャットビューのハンドルの関数（`append` など）を `functions` に足す。どれも
/// `(値, エラーメッセージ)` を返す。閉じたビューには何もせず、値は `nil`。
fn chat_functions(lua: &Lua, functions: &Table) -> mlua::Result<()> {
    let append = lua.create_function(|lua, (id, item): (ViewId, Value)| {
        Ok(split(with_chat(lua, id, "append", |chat, requests| {
            let parsed = parse_item(&item)?;
            let Value::Table(table) = &item else {
                unreachable!("parse_item accepts only tables");
            };
            let copy = shallow_copy(lua, table)?;
            let item_id = chat.next_item;
            chat.next_item += 1;
            chat.items.insert(item_id, copy);
            requests.push(ViewRequest::Chat {
                id,
                change: ChatChange::Append {
                    item_id,
                    item: parsed,
                },
            });
            Ok(item_id)
        })))
    })?;
    let update = lua.create_function(|lua, (id, item, fields): (ViewId, Value, Value)| {
        Ok(error_of(with_chat(lua, id, "update", |chat, requests| {
            let item_id = match &item {
                Value::Integer(item_id) => *item_id,
                other => {
                    return Err(format!(
                        "item: expected an item id, got {}",
                        lua_type_name(other)
                    ));
                }
            };
            let Value::Table(fields) = fields else {
                return Err(format!(
                    "fields: expected a table, got {}",
                    lua_type_name(&fields)
                ));
            };
            if !fields
                .raw_get::<Value>("type")
                .map_err(|err| err.to_string())?
                .is_nil()
            {
                return Err("fields.type: cannot be changed".to_string());
            }
            let stored = u64::try_from(item_id)
                .ok()
                .and_then(|item_id| chat.items.get(&item_id).map(|table| (item_id, table)));
            let Some((item_id, stored)) = stored else {
                return Err(format!("unknown item {}", value_text(&item)));
            };
            let (merged, parsed) = merge_item(lua, stored, &fields)?;
            chat.items.insert(item_id, merged);
            requests.push(ViewRequest::Chat {
                id,
                change: ChatChange::Set {
                    item_id,
                    item: parsed,
                },
            });
            Ok(())
        })))
    })?;
    let clear = lua.create_function(|lua, id: ViewId| {
        Ok(error_of(with_chat(lua, id, "clear", |chat, requests| {
            chat.items.clear();
            requests.push(ViewRequest::Chat {
                id,
                change: ChatChange::Clear,
            });
            Ok(())
        })))
    })?;
    let set_header = lua.create_function(|lua, (id, header): (ViewId, Value)| {
        Ok(error_of(with_chat(lua, id, "set_header", |_, requests| {
            let change = ChatChange::Header(parse_header(&header)?);
            requests.push(ViewRequest::Chat { id, change });
            Ok(())
        })))
    })?;
    let set_working = lua.create_function(|lua, (id, working): (ViewId, Value)| {
        Ok(error_of(with_chat(
            lua,
            id,
            "set_working",
            |_, requests| {
                let change = ChatChange::Working(parse_working(&working)?);
                requests.push(ViewRequest::Chat { id, change });
                Ok(())
            },
        )))
    })?;
    let ask = lua.create_function(|lua, (id, request, callback): (ViewId, Value, Value)| {
        Ok(split(with_chat(lua, id, "ask", |chat, requests| {
            let ask = parse_ask_request(&request)?;
            let Value::Function(callback) = callback else {
                return Err(format!(
                    "callback: expected function, got {}",
                    lua_type_name(&callback)
                ));
            };
            let ask_id = chat.next_ask;
            chat.next_ask += 1;
            chat.asks.insert(ask_id, callback);
            requests.push(ViewRequest::Chat {
                id,
                change: ChatChange::Ask { ask_id, ask },
            });
            Ok(ask_id)
        })))
    })?;
    let cancel_ask = lua.create_function(|lua, (id, ask): (ViewId, Value)| {
        Ok(error_of(with_chat(
            lua,
            id,
            "cancel_ask",
            |chat, requests| {
                // 答え済み・取り消し済み・知らない番号（閉じたビューの ask が返した nil も）は何もしない
                if let Value::Integer(ask_id) = ask
                    && let Ok(ask_id) = u64::try_from(ask_id)
                    && chat.asks.remove(&ask_id).is_some()
                {
                    requests.push(ViewRequest::Chat {
                        id,
                        change: ChatChange::CancelAsk(ask_id),
                    });
                }
                Ok(())
            },
        )))
    })?;
    let set_completions =
        lua.create_function(|lua, (id, trigger, items): (ViewId, Value, Value)| {
            Ok(error_of(with_chat(
                lua,
                id,
                "set_completions",
                |_, requests| {
                    let change = ChatChange::Completions {
                        trigger: parse_trigger(&trigger)?,
                        items: parse_completion_items(&items)?,
                    };
                    requests.push(ViewRequest::Chat { id, change });
                    Ok(())
                },
            )))
        })?;
    let attach = lua.create_function(|lua, (id, attachment): (ViewId, Value)| {
        Ok(error_of(with_chat(lua, id, "attach", |_, requests| {
            let change = ChatChange::Attach(parse_attachment(&attachment)?);
            requests.push(ViewRequest::Chat { id, change });
            Ok(())
        })))
    })?;
    let set_dropdowns = lua.create_function(|lua, (id, dropdowns): (ViewId, Value)| {
        Ok(error_of(with_chat(
            lua,
            id,
            "set_dropdowns",
            |_, requests| {
                let change = ChatChange::Dropdowns(parse_dropdowns(&dropdowns)?);
                requests.push(ViewRequest::Chat { id, change });
                Ok(())
            },
        )))
    })?;
    functions.set("append", append)?;
    functions.set("update", update)?;
    functions.set("clear", clear)?;
    functions.set("set_header", set_header)?;
    functions.set("set_working", set_working)?;
    functions.set("ask", ask)?;
    functions.set("cancel_ask", cancel_ask)?;
    functions.set("set_completions", set_completions)?;
    functions.set("attach", attach)?;
    functions.set("set_dropdowns", set_dropdowns)?;
    Ok(())
}

/// 開いているチャットビュー `id` の状態と、積む操作の列で `f` を呼ぶ。閉じたビューなら何もせず
/// `Ok(None)`。エラーにはメソッドの名前を付ける。
fn with_chat<T>(
    lua: &Lua,
    id: ViewId,
    method: &str,
    f: impl FnOnce(&mut ChatState, &mut Vec<ViewRequest>) -> Result<T, String>,
) -> Result<Option<T>, String> {
    let mut views = lua
        .app_data_mut::<Views>()
        .expect("views are set up with the functions");
    let Views {
        active, requests, ..
    } = &mut *views;
    let Some(view) = active.get_mut(&id) else {
        return Ok(None);
    };
    let Some(chat) = view.chat.as_mut() else {
        return Err(format!("kugutsu.view: {method}: not a chat view"));
    };
    f(chat, requests)
        .map(Some)
        .map_err(|reason| format!("kugutsu.view: {method}: {reason}"))
}

/// 結果を Lua に返す `(値, エラーメッセージ)` の組にする。
fn split<T>(result: Result<Option<T>, String>) -> (Option<T>, Option<String>) {
    match result {
        Ok(value) => (value, None),
        Err(err) => (None, Some(err)),
    }
}

/// エラーメッセージだけを Lua に返す。
fn error_of(result: Result<Option<()>, String>) -> Option<String> {
    result.err()
}

/// 項目の写し `stored` に `fields` を重ね、項目として検証する。`stored` は変えない。
fn merge_item(lua: &Lua, stored: &Table, fields: &Table) -> Result<(Table, ChatItem), String> {
    let merged = shallow_copy(lua, stored)?;
    for pair in fields.pairs::<Value, Value>() {
        let (key, value) = pair.map_err(|err| err.to_string())?;
        merged.raw_set(key, value).map_err(|err| err.to_string())?;
    }
    let parsed = parse_item(&Value::Table(merged.clone()))?;
    Ok((merged, parsed))
}

/// table の浅いコピー（プラグインが後から書き換えても、覚えた写しは変わらない）。
fn shallow_copy(lua: &Lua, table: &Table) -> Result<Table, String> {
    let copy = lua.create_table().map_err(|err| err.to_string())?;
    for pair in table.pairs::<Value, Value>() {
        let (key, value) = pair.map_err(|err| err.to_string())?;
        copy.raw_set(key, value).map_err(|err| err.to_string())?;
    }
    Ok(copy)
}

/// 閉じていないビューへの操作を積む。閉じたビューなら何もしない。
fn request(lua: &Lua, id: ViewId, request: ViewRequest) {
    if let Some(mut views) = lua.app_data_mut::<Views>()
        && views.active.contains_key(&id)
    {
        views.requests.push(request);
    }
}

/// `kugutsu.view.open(opts)` の引数を検証する。番号はまだ振らない。
fn parse(opts: &Value, home: Option<&Path>) -> Result<(ViewSpec, Callbacks), String> {
    let Value::Table(opts) = opts else {
        return Err(format!("opts: expected table, got {}", lua_type_name(opts)));
    };
    let (mut title, mut icon, mut cmd, mut cwd) = (None, None, None, None);
    let mut callbacks = Callbacks::default();
    for pair in opts.clone().pairs::<Value, Value>() {
        let (key, value) = pair.map_err(|err| err.to_string())?;
        let name = match &key {
            Value::String(name) => name.to_string_lossy(),
            other => {
                return Err(format!(
                    "opts: unknown key of type {}",
                    lua_type_name(other)
                ));
            }
        };
        let path = format!("opts.{name}");
        if let Value::Function(function) = &value
            && let Some(slot) = callbacks.chat.slot(&name)
        {
            *slot = Some(function.clone());
            continue;
        }
        match (name.as_str(), value) {
            ("kind", _) => {}
            ("title", Value::String(text)) => title = Some(text.to_string_lossy()),
            ("icon", Value::String(text)) => icon = Some(icon_named(&text.to_string_lossy())?),
            ("on_close", Value::Function(function)) => callbacks.on_close = Some(function),
            ("cmd", value) => cmd = Some(value),
            ("cwd", Value::String(dir)) => {
                // ターミナルの `$PWD` に入れるので、UTF-8 の文字列でなければならない
                let dir = dir
                    .to_str()
                    .map_err(|_| format!("{path}: expected UTF-8 text"))?;
                cwd = Some(expand_home(PathBuf::from(&*dir), home));
            }
            ("title" | "icon" | "cwd", other) => {
                return Err(format!(
                    "{path}: expected string, got {}",
                    lua_type_name(&other)
                ));
            }
            (name, other) if name == "on_close" || ChatCallbacks::NAMES.contains(&name) => {
                return Err(format!(
                    "{path}: expected function, got {}",
                    lua_type_name(&other)
                ));
            }
            _ => return Err(format!("opts: unknown key '{name}'")),
        }
    }
    let kind = match opts.get::<Value>("kind").map_err(|err| err.to_string())? {
        Value::String(kind) if kind.as_bytes() == b"chat" => {
            for (name, given) in [("cmd", cmd.is_some()), ("cwd", cwd.is_some())] {
                if given {
                    return Err(format!(
                        "opts.{name}: only allowed with kind = \"terminal\""
                    ));
                }
            }
            ViewKind::Chat
        }
        Value::String(kind) if kind.as_bytes() == b"terminal" => {
            if let Some(name) = callbacks.chat.first_given() {
                return Err(format!("opts.{name}: only allowed with kind = \"chat\""));
            }
            ViewKind::Terminal {
                program: cmd.as_ref().map(terminal_program).transpose()?,
                cwd,
            }
        }
        other => {
            let got = match &other {
                Value::String(kind) => format!("{:?}", kind.to_string_lossy()),
                other => lua_type_name(other).to_string(),
            };
            return Err(format!(
                "opts.kind: expected \"chat\" or \"terminal\", got {got}"
            ));
        }
    };
    Ok((ViewSpec { kind, title, icon }, callbacks))
}

/// `view:set_agent(agent)` の引数を検証する。`nil` なら Agent を外す。
fn parse_agent(agent: &Value) -> Result<Option<ReportedAgent>, String> {
    let agent = match agent {
        Value::Nil => return Ok(None),
        Value::Table(agent) => agent,
        other => {
            return Err(format!(
                "expected table or nil, got {}",
                lua_type_name(other)
            ));
        }
    };
    let (mut kind, mut state) = (Value::Nil, Value::Nil);
    for pair in agent.clone().pairs::<Value, Value>() {
        let (key, value) = pair.map_err(|err| err.to_string())?;
        let name = match &key {
            Value::String(name) => name.to_string_lossy(),
            other => return Err(format!("unknown key of type {}", lua_type_name(other))),
        };
        match name.as_str() {
            "kind" => kind = value,
            "state" => state = value,
            _ => return Err(format!("unknown key '{name}'")),
        }
    }
    let expected = "kind: expected a non-empty string";
    let kind = match kind {
        Value::String(kind) if kind.as_bytes().is_empty() => {
            return Err(format!("{expected}, got an empty string"));
        }
        Value::String(kind) => kind.to_string_lossy(),
        other => return Err(format!("{expected}, got {}", lua_type_name(&other))),
    };
    Ok(Some(ReportedAgent {
        kind,
        state: reportable_state(&state)?,
    }))
}

/// `set_agent` の `state` に指定された状態。
fn reportable_state(state: &Value) -> Result<AgentState, String> {
    let got = match state {
        Value::String(name) => {
            let found = REPORTABLE_STATES
                .iter()
                .find(|(candidate, _)| name.as_bytes() == candidate.as_bytes());
            if let Some(&(_, state)) = found {
                return Ok(state);
            }
            format!("{:?}", name.to_string_lossy())
        }
        other => lua_type_name(other).to_string(),
    };
    let names: Vec<_> = REPORTABLE_STATES
        .iter()
        .map(|(name, _)| format!("{name:?}"))
        .collect();
    let (last, rest) = names.split_last().expect("there are reportable states");
    Err(format!(
        "state: expected {} or {last}, got {got}",
        rest.join(", ")
    ))
}

/// `icon` に指定された名前のアイコン。
fn icon_named(name: &str) -> Result<Icon, String> {
    ICONS
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|&(_, icon)| icon)
        .ok_or_else(|| {
            let names: Vec<_> = ICONS.iter().map(|(name, _)| *name).collect();
            format!(
                "opts.icon: unknown icon '{name}' (expected one of: {})",
                names.join(", ")
            )
        })
}

/// `cmd` をターミナルで起動するプログラムと引数にする。PTY に渡すプログラムは UTF-8 の
/// 文字列でしか指定できないので、そうでない引数は（化けさせずに）エラーにする。
fn terminal_program(cmd: &Value) -> Result<(String, Vec<String>), String> {
    let argv = system::argv(cmd).map_err(|reason| format!("opts.{reason}"))?;
    let mut argv = argv
        .into_iter()
        .enumerate()
        .map(|(index, arg)| {
            arg.into_string()
                .map_err(|_| format!("opts.cmd[{}]: expected UTF-8 text", index + 1))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter();
    let program = argv.next().expect("argv is not empty");
    Ok((program, argv.collect()))
}

/// 番号を振って、開くビューとして積む。
fn register(lua: &Lua, spec: ViewSpec, callbacks: Callbacks) -> ViewId {
    let mut views = lua
        .app_data_mut::<Views>()
        .expect("views are set up with the functions");
    let id = views.next_id;
    views.next_id += 1;
    let chat = (spec.kind == ViewKind::Chat).then(|| ChatState {
        callbacks: callbacks.chat,
        ..ChatState::default()
    });
    views.active.insert(
        id,
        ActiveView {
            on_close: callbacks.on_close,
            chat,
        },
    );
    views.requests.push(ViewRequest::Open { id, spec });
    id
}

/// 前に呼んでからビューに頼まれた操作を取り出す。行うのは呼んだ側。
pub fn take_requests(lua: &Lua) -> Vec<ViewRequest> {
    lua.app_data_mut::<Views>()
        .map(|mut views| std::mem::take(&mut views.requests))
        .unwrap_or_default()
}

/// ビュー `id` のタブが閉じたことを伝え、`on_close` を呼ぶ。閉じたビュー・知らないビューなら
/// 何もしない。答えを待っているリクエストの callback は呼ばない。
pub fn dispatch_close(lua: &Lua, id: ViewId) -> mlua::Result<()> {
    let on_close = {
        let Some(mut views) = lua.app_data_mut::<Views>() else {
            return Ok(());
        };
        views.active.remove(&id).and_then(|view| view.on_close)
    };
    // 関数の中でビューを開いたり書き換えたりできるよう、app data の借用を外してから呼ぶ
    match on_close {
        Some(on_close) => on_close.call(()),
        None => Ok(()),
    }
}

/// チャットビュー `id` での操作を、そのコールバックに渡す。コールバックが無い・閉じたビュー・
/// 答え済みや取り消し済みのリクエストなら何もしない。
pub fn dispatch_chat_event(lua: &Lua, id: ViewId, event: ChatEvent) -> mlua::Result<()> {
    // 借用している間は関数を取り出すだけにし、Lua の値は作らない
    let callback = {
        let Some(mut views) = lua.app_data_mut::<Views>() else {
            return Ok(());
        };
        let Some(chat) = views
            .active
            .get_mut(&id)
            .and_then(|view| view.chat.as_mut())
        else {
            return Ok(());
        };
        match &event {
            // 取り除いてから呼ぶので、callback は 1 回だけ
            ChatEvent::Answer { ask, .. } | ChatEvent::AnswerQuestions { ask, .. } => {
                chat.asks.remove(ask)
            }
            other => chat.callbacks.for_event(other),
        }
    };
    let Some(callback) = callback else {
        return Ok(());
    };
    // 関数の中で view API を呼べるよう、app data の借用を外してから呼ぶ
    match event {
        ChatEvent::Submit { text, attachments } => {
            let attachments = lua.create_sequence_from(
                attachments
                    .into_iter()
                    .map(|attachment| {
                        lua.create_table_from([
                            ("label", attachment.label),
                            ("value", attachment.value),
                        ])
                    })
                    .collect::<mlua::Result<Vec<_>>>()?,
            )?;
            callback.call((text, attachments))
        }
        ChatEvent::Interrupt => callback.call(()),
        ChatEvent::Link { item, label } => callback.call((item, label)),
        ChatEvent::Answer {
            choice, message, ..
        } => match choice {
            AskChoice::One(option) => callback.call((option, message)),
            AskChoice::Many(options) => {
                callback.call((lua.create_sequence_from(options)?, message))
            }
        },
        // question の順に `{ option = n, message = m }`（`multiple` なら `options = { ... }`）
        ChatEvent::AnswerQuestions { answers, .. } => {
            let answers = answers
                .into_iter()
                .map(|answer| {
                    let table = lua.create_table()?;
                    match answer.choice {
                        AskChoice::One(option) => table.set("option", option)?,
                        AskChoice::Many(options) => {
                            table.set("options", lua.create_sequence_from(options)?)?
                        }
                    }
                    table.set("message", answer.message)?;
                    Ok(table)
                })
                .collect::<mlua::Result<Vec<_>>>()?;
            callback.call(lua.create_sequence_from(answers)?)
        }
        ChatEvent::Select { dropdown, value } => callback.call((dropdown, value)),
    }
}
