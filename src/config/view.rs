//! `kugutsu.view.open(opts)`。プラグインのビュー（チャットビューや、コマンドを指定した
//! ターミナル）をアクティブな workspace の新しいタブとして開き、ハンドルで書き換える。
//!
//! Lua から呼ばれたときは検証して [`Views`]（Lua の app data）に積むだけで、ビューが
//! [`take_requests`] で取り出してタブを開く・書き換える・閉じる。タブが閉じたら
//! [`dispatch_close`] で `on_close` を呼ぶ。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use mlua::{Function, Lua, Table, Value};

use super::lua_type_name;
use super::process::expand_home;
use super::system;
use crate::agents::AgentState;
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
    /// エージェントのチャットビュー（#77 で中身を足す）。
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
    /// まだ閉じていないビューと、その `on_close`。
    /// mlua の値は Lua を弱参照で持つので、app data に置いても循環参照にならない。
    active: HashMap<ViewId, Option<Function>>,
    /// まだビューに渡していない操作。
    requests: Vec<ViewRequest>,
}

/// PRELUDE に渡す `open` / `set_title` / `set_agent` / `close`。
/// `home` は `cwd` の先頭の `~` を置き換えるディレクトリ。
pub(super) fn functions(lua: &Lua, home: Option<PathBuf>) -> mlua::Result<Table> {
    lua.set_app_data(Views::default());
    let open = lua.create_function(move |lua, opts: Value| {
        let opened = parse(&opts, home.as_deref())
            .map(|(spec, on_close)| register(lua, spec, on_close))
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
    Ok(functions)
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
fn parse(opts: &Value, home: Option<&Path>) -> Result<(ViewSpec, Option<Function>), String> {
    let Value::Table(opts) = opts else {
        return Err(format!("opts: expected table, got {}", lua_type_name(opts)));
    };
    let (mut title, mut icon, mut on_close, mut cmd, mut cwd) = (None, None, None, None, None);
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
        match (name.as_str(), value) {
            ("kind", _) => {}
            ("title", Value::String(text)) => title = Some(text.to_string_lossy()),
            ("icon", Value::String(text)) => icon = Some(icon_named(&text.to_string_lossy())?),
            ("on_close", Value::Function(function)) => on_close = Some(function),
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
            ("on_close", other) => {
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
        Value::String(kind) if kind.as_bytes() == b"terminal" => ViewKind::Terminal {
            program: cmd.as_ref().map(terminal_program).transpose()?,
            cwd,
        },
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
    Ok((ViewSpec { kind, title, icon }, on_close))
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
fn register(lua: &Lua, spec: ViewSpec, on_close: Option<Function>) -> ViewId {
    let mut views = lua
        .app_data_mut::<Views>()
        .expect("views are set up with the functions");
    let id = views.next_id;
    views.next_id += 1;
    views.active.insert(id, on_close);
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
/// 何もしない。
pub fn dispatch_close(lua: &Lua, id: ViewId) -> mlua::Result<()> {
    let on_close = {
        let Some(mut views) = lua.app_data_mut::<Views>() else {
            return Ok(());
        };
        views.active.remove(&id).flatten()
    };
    // 関数の中でビューを開いたり書き換えたりできるよう、app data の借用を外してから呼ぶ
    match on_close {
        Some(on_close) => on_close.call(()),
        None => Ok(()),
    }
}
