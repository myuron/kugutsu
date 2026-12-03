//! `init.lua` の評価。`kugutsu.opt` への代入と `kugutsu.keymap` によるキーの割り当てを
//! 検証して [`Config`] に書き込み、`kugutsu.plugins.setup` で宣言したプラグインを読み込む。

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use gpui::Keystroke;
use mlua::{Function, Lua, LuaSerdeExt, Table, Value};

use super::pane::{self, CwdReader};
use super::process::{self, ProcessStart};
use super::sidebar::{self, SharedSidebar};
use super::system::{self, SystemRequest};
use super::view::{self, ViewRequest};
use super::{Config, Loaded, json};
use crate::plugins::loader::{self, LuaPath};
use crate::plugins::paths::Paths;
use crate::plugins::spec::{self, PluginSpec, Spec};
use crate::sidebar::Sidebar;
use crate::tabs::prefix::{Action, Command, PREFIX_PLACEHOLDER, Trigger};
use crate::theme;

/// `kugutsu` グローバルを組み立てる Lua コード。`set` / `get` などは Rust の関数で、
/// 不正な値ならエラーメッセージを返す。`error(..., 2)` で呼び出した行をエラー位置にする。
const PRELUDE: &str = r#"
local set, get, ui_set, ui_get, keymap_set, keymap_del, action, action_names, plugins_setup,
    theme_register, json_decode, json_encode, json_array, json_null, sidebar_functions,
    async_functions = ...
local timer_functions, system, process_functions, view_functions, pane_functions =
    async_functions.timer, async_functions.system, async_functions.process, async_functions.view,
    async_functions.pane
local function check(err)
    if err then error(err, 3) end
end
-- 代入と参照を Rust の関数で検証する table（`kugutsu.opt` / `kugutsu.ui`）
local function options(set, get)
    return setmetatable({}, {
        __newindex = function(_, key, value)
            check(set(key, value))
        end,
        __index = function(_, key)
            local value, err = get(key)
            check(err)
            return value
        end,
    })
end
local opt = options(set, get)
local ui = options(ui_set, ui_get)
local keymap = {
    set = function(key, rhs, opts)
        check(keymap_set(key, rhs, opts))
    end,
    del = function(key)
        check(keymap_del(key))
    end,
}
local actions = {}
for _, name in ipairs(action_names) do
    actions[name] = function()
        check(action(name))
    end
end
actions.select_tab = function(number)
    check(action("select_tab", number))
end
local plugins = {
    setup = function(spec)
        check(plugins_setup(spec))
    end,
}
local theme = {
    register = function(t)
        check(theme_register(t))
    end,
}
-- 値と、不正ならエラーメッセージを返す Rust の関数を、エラーを投げる関数にする
local function checked(f)
    return function(value)
        local result, err = f(value)
        check(err)
        return result
    end
end
local json = {
    decode = checked(json_decode),
    encode = checked(json_encode),
    array = checked(json_array),
    null = json_null,
}
-- キューに積まず、その場でサイドバーを書き換える
local sidebar = {}
for _, name in ipairs({ "set", "del", "toggle", "show", "hide" }) do
    local f = sidebar_functions[name]
    sidebar[name] = function(...)
        check(f(...))
    end
end
-- 予定したタイマーを `:stop()` で止めるハンドル
local function timer(name, repeating)
    return function(ms, fn)
        local id, err = timer_functions.start(name, ms, fn, repeating)
        check(err)
        return {
            stop = function()
                timer_functions.stop(id)
            end,
        }
    end
end
-- 起動したプロセスに書いたり、止めたりするハンドル（`proc:write(text)` のように呼ぶ）
local process = {
    spawn = function(cmd, opts)
        local id, err = process_functions.spawn(cmd, opts)
        check(err)
        return {
            write = function(_, text)
                check(process_functions.write(id, text))
            end,
            close_stdin = function()
                process_functions.close_stdin(id)
            end,
            kill = function()
                process_functions.kill(id)
            end,
        }
    end,
}
-- 開いたビューを書き換えたり閉じたりするハンドル（`view:set_title(text)` のように呼ぶ）
local view = {
    open = function(opts)
        local id, err = view_functions.open(opts)
        check(err)
        local handle
        handle = {
            set_title = function(_, title)
                check(view_functions.set_title(id, title))
            end,
            set_agent = function(self, agent)
                -- `view.set_agent(agent)` だと agent が nil になり、黙って外れてしまう
                if self ~= handle then
                    check("kugutsu.view: set_agent: call it as view:set_agent(agent)")
                end
                check(view_functions.set_agent(id, agent))
            end,
            close = function()
                view_functions.close(id)
            end,
            -- チャットビューの中身（ターミナルのビューではエラー）
            append = function(_, item)
                local item_id, err = view_functions.append(id, item)
                check(err)
                return item_id
            end,
            update = function(_, item_id, fields)
                check(view_functions.update(id, item_id, fields))
            end,
            clear = function()
                check(view_functions.clear(id))
            end,
            set_header = function(_, header)
                check(view_functions.set_header(id, header))
            end,
            set_working = function(_, working)
                check(view_functions.set_working(id, working))
            end,
            ask = function(_, request, callback)
                local ask_id, err = view_functions.ask(id, request, callback)
                check(err)
                return ask_id
            end,
            cancel_ask = function(_, ask_id)
                check(view_functions.cancel_ask(id, ask_id))
            end,
            set_completions = function(_, trigger, items)
                check(view_functions.set_completions(id, trigger, items))
            end,
            attach = function(_, attachment)
                check(view_functions.attach(id, attachment))
            end,
            set_dropdowns = function(self, dropdowns)
                -- `view.set_dropdowns(dropdowns)` だと dropdowns が nil になり、黙って消えてしまう
                if self ~= handle then
                    check("kugutsu.view: set_dropdowns: call it as view:set_dropdowns(dropdowns)")
                end
                check(view_functions.set_dropdowns(id, dropdowns))
            end,
        }
        return handle
    end,
}
kugutsu = {
    opt = opt,
    ui = ui,
    keymap = keymap,
    action = actions,
    plugins = plugins,
    theme = theme,
    json = json,
    sidebar = sidebar,
    timer = {
        every = timer("every", true),
        after = timer("after", false),
    },
    system = function(cmd, callback)
        check(system(cmd, callback))
    end,
    process = process,
    view = view,
    -- Lua を呼んでいる間のアクティブなペインを、その場で読む
    pane = {
        cwd = pane_functions.cwd,
    },
}
-- Lua 5.4 の require はローダーのデータ（ファイルのパス）も返すので、
-- `setup({ "a/b", require("plugins.ui") })` のように table の最後に書いても値が 1 つになるようにする
local lua_require = require
require = function(name)
    local ok, result = pcall(lua_require, name)
    if not ok then
        -- エラー位置は require を呼んだ行にする
        error(result, type(result) == "string" and 2 or 0)
    end
    return result
end
"#;

/// 評価中に Lua から書き込む状態。
#[derive(Debug, Default)]
struct State {
    config: Config,
    /// `kugutsu.opt.theme` に代入された名前。テーマはプラグインを読み込んだ後に引く。
    theme: Option<String>,
    /// `kugutsu.theme.register` で登録したテーマ（登録順）。
    registered_themes: Vec<theme::Theme>,
    /// `kugutsu.opt.theme_overrides`。テーマを引いた後に掛ける。
    theme_overrides: Option<theme::ThemePatch>,
    /// 最後の `kugutsu.plugins.setup` で宣言したプラグイン。
    plugins: Vec<PluginSpec>,
}

type SharedState = Rc<RefCell<State>>;

/// `kugutsu.action.*` が積む操作の行き先。`None` のときはキーマップの実行中ではない。
type ActionQueue = Rc<RefCell<Option<Vec<Command>>>>;

/// キーに割り当てた Lua 関数。
///
/// mlua の値は Lua 本体を弱参照でしか持たないので、`init.lua` の評価後も呼べるよう
/// `Lua` を一緒に持って生かしておく。
#[derive(Clone)]
pub struct LuaCallback {
    _lua: Lua,
    function: Function,
    queue: ActionQueue,
}

impl LuaCallback {
    /// 関数を呼び、その中で `kugutsu.action.*` が呼ばれた操作を順に返す。
    pub fn call(&self) -> Result<Vec<Command>, String> {
        let previous = self.queue.replace(Some(Vec::new()));
        let result = self.function.call::<()>(());
        let commands = std::mem::replace(&mut *self.queue.borrow_mut(), previous);
        result.map_err(|err| error_message(&err))?;
        Ok(commands.unwrap_or_default())
    }
}

impl fmt::Debug for LuaCallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LuaCallback")
    }
}

impl PartialEq for LuaCallback {
    fn eq(&self, other: &Self) -> bool {
        // 同じキューなら同じ Lua の関数なので比べられる（別の Lua の値を比べると panic する）
        Rc::ptr_eq(&self.queue, &other.queue) && self.function == other.function
    }
}

/// `kugutsu.timer.every` / `after` で作ったタイマーの番号。
pub type TimerId = u64;

/// Lua state の app data に置くタイマー。Lua は予定を積むだけで、待つのはビュー
/// （[`Runtime::take_scheduled_timers`] で取り出し、待ち終えたら [`fire_timer`] を呼ぶ）。
#[derive(Default)]
struct Timers {
    next_id: TimerId,
    /// 止めていないタイマー。発火した `after` と `stop` したものは消す。
    active: HashMap<TimerId, Timer>,
    /// まだビューに渡していない、待ち始めるタイマーと待つ時間。
    scheduled: Vec<(TimerId, Duration)>,
}

struct Timer {
    /// mlua の値は Lua を弱参照で持つので、app data に置いても循環参照にならない。
    function: Function,
    delay: Duration,
    repeating: bool,
}

/// 待ち終えたタイマー `id` の関数を呼ぶ。止めたタイマー・発火済みの `after` なら何もしない。
/// `every` は呼ぶ前に予定を積み直すので、関数がエラーでも続き、関数の中で止められる。
pub fn fire_timer(lua: &Lua, id: TimerId) -> mlua::Result<()> {
    let function = {
        let Some(mut timers) = lua.app_data_mut::<Timers>() else {
            return Ok(());
        };
        let Some(timer) = timers.active.get(&id) else {
            return Ok(());
        };
        let (function, delay, repeating) = (timer.function.clone(), timer.delay, timer.repeating);
        if repeating {
            timers.scheduled.push((id, delay));
        } else {
            timers.active.remove(&id);
        }
        function
    };
    // 関数の中でタイマーを作ったり止めたりできるよう、app data の借用を外してから呼ぶ
    function.call(())
}

/// `kugutsu.timer.<name>(ms, fn)` の引数を検証してタイマーを予定する。
fn start_timer(
    lua: &Lua,
    name: &str,
    ms: &Value,
    function: Value,
    repeating: bool,
) -> Result<TimerId, String> {
    let path = format!("kugutsu.timer.{name}");
    let delay = timer_delay(ms).map_err(|reason| format!("{path}: {reason}"))?;
    let Value::Function(function) = function else {
        return Err(type_error(&path, "function", &function));
    };
    let mut timers = lua
        .app_data_mut::<Timers>()
        .ok_or_else(|| format!("{path}: timers are not available"))?;
    let id = timers.next_id;
    timers.next_id += 1;
    timers.active.insert(
        id,
        Timer {
            function,
            delay,
            repeating,
        },
    );
    timers.scheduled.push((id, delay));
    Ok(id)
}

/// タイマーの間隔の上限（ミリ秒、約 24.8 日）。大きすぎる時間は gpui のタイマーで桁があふれる。
const MAX_TIMER_MS: f64 = i32::MAX as f64;

/// タイマーの間隔（1〜[`MAX_TIMER_MS`] の整数のミリ秒）。
fn timer_delay(ms: &Value) -> Result<Duration, String> {
    let expected = format!("expected an integer between 1 and {MAX_TIMER_MS}");
    let (number, shown) = match *ms {
        // 大きな整数は f64 にすると丸まるので、メッセージにはそのまま出す
        Value::Integer(n) => (n as f64, n.to_string()),
        Value::Number(n) => (n, n.to_string()),
        ref other => return Err(format!("{expected}, got {}", lua_type_name(other))),
    };
    if !(number.fract() == 0.0 && (1.0..=MAX_TIMER_MS).contains(&number)) {
        return Err(format!("{expected}, got {shown}"));
    }
    Ok(Duration::from_millis(number as u64))
}

/// `init.lua` を評価した Lua。評価の後もビューが持ち、gpui のタスクなどから Lua を呼び戻す。
#[derive(Clone)]
pub struct Runtime {
    lua: Rc<Lua>,
    /// `kugutsu.sidebar` で書き込んだ右サイドバーのセクション。
    sidebar: SharedSidebar,
    system_requests: SystemQueue,
}

/// `kugutsu.system` で頼まれ、まだ起動していないコマンド。
type SystemQueue = Rc<RefCell<Vec<SystemRequest>>>;

impl Runtime {
    /// 右サイドバーのセクション。ビューは描画のたびに読む。
    pub fn sidebar(&self) -> &RefCell<Sidebar> {
        &self.sidebar
    }

    /// メインスレッドで Lua を呼ぶ。エラーはスタックトレースを落としたメッセージで返す。
    pub fn call(&self, f: impl FnOnce(&Lua) -> mlua::Result<()>) -> Result<(), String> {
        f(&self.lua).map_err(|err| error_message(&err))
    }

    /// `kugutsu.pane` がアクティブなペインを `reader` で読むようにして `f` を呼び、呼び終えたら
    /// 前の読み出しに戻す。ビューは Lua を呼ぶたびにこれで包む。
    pub fn with_active_pane<R>(&self, reader: Option<CwdReader>, f: impl FnOnce() -> R) -> R {
        let previous = pane::replace_active(&self.lua, reader);
        let result = f();
        pane::replace_active(&self.lua, previous);
        result
    }

    /// 前に呼んでから予定されたタイマーと待つ時間を取り出す。
    pub fn take_scheduled_timers(&self) -> Vec<(TimerId, Duration)> {
        self.lua
            .app_data_mut::<Timers>()
            .map(|mut timers| std::mem::take(&mut timers.scheduled))
            .unwrap_or_default()
    }

    /// `kugutsu.system` で頼まれたコマンドを取り出す。起動するのは呼んだ側。
    pub fn take_system_requests(&self) -> Vec<SystemRequest> {
        std::mem::take(&mut self.system_requests.borrow_mut())
    }

    /// `kugutsu.view` で頼まれたビューへの操作を取り出す。行うのは呼んだ側。
    pub fn take_view_requests(&self) -> Vec<ViewRequest> {
        view::take_requests(&self.lua)
    }

    /// `kugutsu.process.spawn` で頼まれたプロセスを取り出す。起動するのは呼んだ側。
    pub fn take_process_starts(&self) -> Vec<ProcessStart> {
        process::take_starts(&self.lua)
    }
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Runtime")
    }
}

impl PartialEq for Runtime {
    /// 同じ Lua state を指すときだけ等しい。
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.lua, &other.lua)
    }
}

/// Lua のソースを評価して設定を読み込む。`chunk_name` はエラーメッセージに出す名前。
/// エラーが起きてもそこまでに設定された値は残す。プラグインの置き場所は無いものとする。
#[cfg(test)]
pub fn evaluate(source: &str, chunk_name: &str) -> Loaded {
    evaluate_with(source, chunk_name, None)
}

/// [`evaluate`] に加えて、`paths` の `lua/` を `require` でき、宣言したプラグインを読み込む。
pub fn evaluate_with(source: &str, chunk_name: &str, paths: Option<&Paths>) -> Loaded {
    evaluate_in(source, chunk_name, paths, true).0
}

/// プラグインを読み込まずに `init.lua` を評価し、プラグインの宣言とエラーを返す（CLI 用）。
pub fn evaluate_spec(
    source: &str,
    chunk_name: &str,
    paths: Option<&Paths>,
) -> (Vec<Spec>, Vec<String>) {
    let (loaded, specs) = evaluate_in(source, chunk_name, paths, false);
    (specs, loaded.errors)
}

fn evaluate_in(
    source: &str,
    chunk_name: &str,
    paths: Option<&Paths>,
    load_plugins: bool,
) -> (Loaded, Vec<Spec>) {
    let state = SharedState::default();
    let system_requests = SystemQueue::default();
    let lua = Lua::new();
    let mut errors = Vec::new();
    let sidebar = SharedSidebar::default();
    let lua_path = match prepare(&lua, &state, &sidebar, &system_requests, paths) {
        Ok(lua_path) => {
            // `=` で始まる名前はそのままエラー位置に出る（`init.lua:3: ...`）
            let result = lua.load(source).set_name(format!("={chunk_name}")).exec();
            if let Err(err) = result {
                errors.push(error_message(&err));
            }
            Some(lua_path)
        }
        Err(err) => {
            errors.push(error_message(&err));
            None
        }
    };

    let plugins = std::mem::take(&mut state.borrow_mut().plugins);
    let specs = plugins.iter().map(|plugin| plugin.spec.clone()).collect();
    let mut missing_plugins = Vec::new();
    let mut plugin_color_dirs = Vec::new();
    if let (true, Some(lua_path)) = (load_plugins, &lua_path) {
        // プラグインも `kugutsu.opt` などに書き込むので、設定を取り出す前に読み込む
        let plugins_dir = paths.and_then(|paths| paths.plugins_dir.as_deref());
        let report = loader::load(&lua, &plugins, lua_path, plugins_dir);
        errors.extend(report.errors);
        missing_plugins = report.missing;
        plugin_color_dirs = report.color_dirs;
    }
    drop(plugins);

    // Lua に登録した関数は `state` を持ち続ける。割り当てた Lua 関数は Lua 本体を持つので、
    // 中身を取り出して Lua → `state` → Lua の循環参照を作らない
    let State {
        mut config,
        theme,
        registered_themes,
        theme_overrides,
        ..
    } = std::mem::take(&mut *state.borrow_mut());
    if let (true, Some(name)) = (load_plugins, theme) {
        // テーマは init.lua とプラグインの後に引くので、setup・register と opt.theme の順序は問わない
        let catalog = theme::Catalog {
            user_dir: paths.map(|paths| paths.config_dir.join("colors")),
            registered: registered_themes,
            plugin_dirs: plugin_color_dirs,
        };
        match catalog.find(&name) {
            Ok(theme) => config.theme = theme,
            Err(err) => errors.push(format!("kugutsu.opt.theme: {err}")),
        }
    }
    // テーマが見つからなくても、上書きは既定のテーマに掛ける
    if let Some(overrides) = &theme_overrides {
        config.theme.apply(overrides);
    }
    // prefix は後から変えられるので、prefix と同じキーへの直接の割り当ては最後に確かめる
    if config.keymap.del(&Trigger::Direct(config.prefix.clone())) {
        errors.push(format!(
            "kugutsu.keymap: '{}' is the prefix key and cannot be mapped without {PREFIX_PLACEHOLDER}",
            config.prefix.unparse()
        ));
    }
    let loaded = Loaded {
        config,
        errors,
        missing_plugins,
        runtime: Some(Runtime {
            lua: Rc::new(lua),
            sidebar,
            system_requests,
        }),
    };
    (loaded, specs)
}

/// `kugutsu` グローバルを組み立て、`package.path` を設定する。
fn prepare(
    lua: &Lua,
    state: &SharedState,
    sidebar: &SharedSidebar,
    system_requests: &SystemQueue,
    paths: Option<&Paths>,
) -> mlua::Result<LuaPath> {
    let queue: ActionQueue = Rc::default();
    let (set, get) = option_functions(lua, state, set_option, get_option)?;
    let (ui_set, ui_get) = option_functions(lua, state, set_ui_option, get_ui_option)?;
    let target = Rc::clone(state);
    let callback_queue = Rc::clone(&queue);
    let keymap_set = lua.create_function(move |lua, (key, rhs, opts): (Value, Value, Value)| {
        let mapping = parse_mapping(lua, &callback_queue, &key, rhs, &opts);
        Ok(mapping
            .map(|(trigger, action, desc)| {
                target.borrow_mut().config.keymap.set(trigger, action, desc)
            })
            .err())
    })?;
    let target = Rc::clone(state);
    let keymap_del = lua.create_function(move |_, key: Value| {
        Ok(delete_mapping(&mut target.borrow_mut().config, &key).err())
    })?;
    let action = lua.create_function(move |_, (name, arg): (String, Value)| {
        Ok(push_action(&queue, &name, &arg).err())
    })?;
    let action_names = Command::NAMED.iter().map(|&(name, _)| name);
    let action_names = lua.create_sequence_from(action_names)?;
    let target = Rc::clone(state);
    let context = spec::Context {
        home: paths.and_then(|paths| paths.home.clone()),
        config_dir: paths.map(|paths| paths.config_dir.clone()),
    };
    let plugins_setup = lua.create_function(move |_, value: Value| {
        Ok(match spec::parse(&value, &context) {
            Ok(plugins) => {
                target.borrow_mut().plugins = plugins;
                None
            }
            Err(err) => Some(format!("kugutsu.plugins.setup: {err}")),
        })
    })?;
    let target = Rc::clone(state);
    let theme_register = lua.create_function(move |_, value: Value| {
        Ok(match theme::from_table(&value) {
            Ok(theme) => {
                target.borrow_mut().registered_themes.push(theme);
                None
            }
            Err(err) => Some(format!("kugutsu.theme.register: {err}")),
        })
    })?;
    let json_decode =
        lua.create_function(|lua, text: Value| Ok(split(json::decode(lua, &text))))?;
    let json_encode =
        lua.create_function(|lua, value: Value| Ok(split(json::encode(lua, &value))))?;
    let json_array =
        lua.create_function(|lua, value: Value| Ok(split(json::array(lua, &value))))?;
    lua.set_app_data(Timers::default());
    let timer_start = lua.create_function(
        |lua, (name, ms, function, repeating): (String, Value, Value, bool)| {
            Ok(split(start_timer(lua, &name, &ms, function, repeating)))
        },
    )?;
    let timer_stop = lua.create_function(|lua, id: TimerId| {
        // ビューがまだ受け取っていない予定も取り消す。受け取り済みなら、待ち終えても何もしない
        if let Some(mut timers) = lua.app_data_mut::<Timers>() {
            timers.active.remove(&id);
            timers.scheduled.retain(|&(scheduled, _)| scheduled != id);
        }
        Ok(())
    })?;
    let timer_functions = lua.create_table_from([("start", timer_start), ("stop", timer_stop)])?;
    let target = Rc::clone(system_requests);
    let system = lua.create_function(move |_, (cmd, callback): (Value, Value)| {
        Ok(match system::parse(&cmd, callback) {
            Ok(request) => {
                target.borrow_mut().push(request);
                None
            }
            Err(err) => Some(err),
        })
    })?;
    // mlua の引数の組は 16 個までなので、table にまとめて渡す（その場で値を返す `pane` も入る）
    let async_functions = lua.create_table()?;
    async_functions.set("timer", timer_functions)?;
    async_functions.set("system", system)?;
    let home = paths.and_then(|paths| paths.home.clone());
    async_functions.set("process", process::functions(lua, home.clone())?)?;
    async_functions.set("view", view::functions(lua, home)?)?;
    async_functions.set("pane", pane::functions(lua)?)?;
    lua.load(PRELUDE).set_name("=prelude").call::<()>((
        set,
        get,
        ui_set,
        ui_get,
        keymap_set,
        keymap_del,
        action,
        action_names,
        plugins_setup,
        theme_register,
        json_decode,
        json_encode,
        json_array,
        lua.null(),
        sidebar::functions(lua, sidebar)?,
        async_functions,
    ))?;
    LuaPath::install(lua, paths.map(|paths| paths.config_dir.as_path()))
}

/// 結果を Lua に返す `(値, エラーメッセージ)` の組にする。
fn split<T>(result: Result<T, String>) -> (Option<T>, Option<String>) {
    match result {
        Ok(value) => (Some(value), None),
        Err(err) => (None, Some(err)),
    }
}

type SetOption = fn(&mut State, &str, &Value) -> Result<(), String>;
type GetOption = fn(&Lua, &State, &str) -> Result<Value, String>;

/// 設定の table（`kugutsu.opt` など）の代入・参照を検証する Lua 関数の組。
/// どちらも不正なら最後の戻り値にエラーメッセージを返す。
fn option_functions(
    lua: &Lua,
    state: &SharedState,
    set: SetOption,
    get: GetOption,
) -> mlua::Result<(Function, Function)> {
    let target = Rc::clone(state);
    let setter = lua.create_function(move |_, (key, value): (String, Value)| {
        Ok(set(&mut target.borrow_mut(), &key, &value).err())
    })?;
    let source = Rc::clone(state);
    let getter = lua.create_function(move |lua, key: String| {
        Ok(match get(lua, &source.borrow(), &key) {
            Ok(value) => (value, None),
            Err(err) => (Value::Nil, Some(err)),
        })
    })?;
    Ok((setter, getter))
}

/// `kugutsu.keymap.set(key, rhs, opts)` の引数を検証する。
fn parse_mapping(
    lua: &Lua,
    queue: &ActionQueue,
    key: &Value,
    rhs: Value,
    opts: &Value,
) -> Result<(Trigger, Action, Option<String>), String> {
    let error = |reason: String| format!("kugutsu.keymap.set: {reason}");
    let trigger = parse_trigger(key).map_err(error)?;
    let action = match rhs {
        Value::String(name) => {
            let name = name.to_string_lossy();
            Command::from_name(&name)
                .map(Action::Command)
                .ok_or_else(|| error(format!("unknown action '{name}'")))?
        }
        Value::Function(function) => Action::Lua(LuaCallback {
            _lua: lua.clone(),
            function,
            queue: Rc::clone(queue),
        }),
        other => {
            return Err(error(format!(
                "action: expected string or function, got {}",
                lua_type_name(&other)
            )));
        }
    };
    let desc = match opts {
        Value::Nil => None,
        Value::Table(table) => description(table).map_err(error)?,
        other => {
            return Err(error(format!(
                "opts: expected table, got {}",
                lua_type_name(other)
            )));
        }
    };
    Ok((trigger, action, desc))
}

/// `opts.desc`。
fn description(opts: &Table) -> Result<Option<String>, String> {
    match opts.get::<Value>("desc").map_err(|err| err.to_string())? {
        Value::Nil => Ok(None),
        Value::String(text) => Ok(Some(text.to_string_lossy())),
        other => Err(format!(
            "desc: expected string, got {}",
            lua_type_name(&other)
        )),
    }
}

/// `kugutsu.keymap.del(key)`。
fn delete_mapping(config: &mut Config, key: &Value) -> Result<(), String> {
    let error = |reason: String| format!("kugutsu.keymap.del: {reason}");
    let trigger = parse_trigger(key).map_err(error)?;
    if config.keymap.del(&trigger) {
        Ok(())
    } else {
        Err(error(format!("no mapping for '{trigger}'")))
    }
}

/// `<prefix>t` や `ctrl-shift-t` のようなキーの表記。
fn parse_trigger(key: &Value) -> Result<Trigger, String> {
    match key {
        Value::String(text) => Trigger::parse(&text.to_string_lossy()),
        other => Err(format!(
            "key: expected string, got {}",
            lua_type_name(other)
        )),
    }
}

/// `kugutsu.action.<name>(arg)` の操作をキューに積む。
fn push_action(queue: &ActionQueue, name: &str, arg: &Value) -> Result<(), String> {
    let error = |reason: &str| format!("kugutsu.action.{name}: {reason}");
    let command = match name {
        "select_tab" => Command::SelectTab(tab_number(arg).map_err(|reason| error(&reason))? - 1),
        _ => Command::from_name(name).ok_or_else(|| error("unknown action"))?,
    };
    match queue.borrow_mut().as_mut() {
        Some(commands) => {
            commands.push(command);
            Ok(())
        }
        None => Err(error("can only be called from a key mapping")),
    }
}

/// `select_tab` に渡すタブの番号（1〜9）。
fn tab_number(arg: &Value) -> Result<usize, String> {
    let expected = "expected an integer between 1 and 9";
    let number = match *arg {
        Value::Integer(n) => n as f64,
        Value::Number(n) => n,
        ref other => return Err(format!("{expected}, got {}", lua_type_name(other))),
    };
    if number.fract() == 0.0 && (1.0..=9.0).contains(&number) {
        Ok(number as usize)
    } else {
        Err(format!("{expected}, got {number}"))
    }
}

/// `kugutsu.opt.<key> = value` を検証して設定に書き込む。
fn set_option(state: &mut State, key: &str, value: &Value) -> Result<(), String> {
    let path = &format!("kugutsu.opt.{key}");
    let invalid = |reason: &str| format!("{path}: {reason}");
    let config = &mut state.config;
    match key {
        "prefix" => {
            let text = string(path, value)?;
            config.prefix = parse_keystroke(&text)
                .ok_or_else(|| invalid(&format!("invalid keystroke {text:?}")))?;
        }
        "font_family" => config.font_family = Some(font_name(path, value)?),
        "ui_font_family" => config.ui_font_family = Some(font_name(path, value)?),
        "inactive_pane_opacity" => config.inactive_pane_opacity = unit_number(path, value)?,
        "font_size" => config.font_size = positive_number(path, value)?,
        "line_height" => config.line_height = positive_number(path, value)?,
        "background_opacity" => config.background_opacity = unit_number(path, value)?,
        "background_blur" => config.background_blur = boolean(path, value)?,
        // 名前だけを覚え、テーマは評価の最後に引く
        "theme" => state.theme = Some(string(path, value)?),
        "theme_overrides" => {
            state.theme_overrides = Some(theme::overrides(value).map_err(|e| invalid(&e))?)
        }
        _ => return Err(unknown(key)),
    }
    Ok(())
}

/// `kugutsu.opt.<key>` の現在の値。
fn get_option(lua: &Lua, state: &State, key: &str) -> Result<Value, String> {
    let config = &state.config;
    let string = |text: &str| {
        lua.create_string(text)
            .map(Value::String)
            .map_err(|err| err.to_string())
    };
    match key {
        "prefix" => string(&config.prefix.unparse()),
        "font_family" => config.font_family.as_deref().map_or(Ok(Value::Nil), string),
        "ui_font_family" => config
            .ui_font_family
            .as_deref()
            .map_or(Ok(Value::Nil), string),
        "inactive_pane_opacity" => Ok(Value::Number(config.inactive_pane_opacity.into())),
        "font_size" => Ok(Value::Number(config.font_size.into())),
        "line_height" => Ok(Value::Number(config.line_height.into())),
        "theme" => string(state.theme.as_deref().unwrap_or(&config.theme.name)),
        "theme_overrides" => match &state.theme_overrides {
            None => Ok(Value::Nil),
            Some(overrides) => overrides
                .to_lua(lua)
                .map(Value::Table)
                .map_err(|err| err.to_string()),
        },
        "background_opacity" => Ok(Value::Number(config.background_opacity.into())),
        "background_blur" => Ok(Value::Boolean(config.background_blur)),
        _ => Err(unknown(key)),
    }
}

/// `kugutsu.ui.<key> = value` を検証して設定に書き込む。
fn set_ui_option(state: &mut State, key: &str, value: &Value) -> Result<(), String> {
    let path = &format!("kugutsu.ui.{key}");
    let ui = &mut state.config.ui;
    match key {
        "item_width" => ui.item_width = positive_number(path, value)?,
        _ => return Err(unknown_ui(key)),
    }
    Ok(())
}

/// `kugutsu.ui.<key>` の現在の値。
fn get_ui_option(_lua: &Lua, state: &State, key: &str) -> Result<Value, String> {
    let ui = &state.config.ui;
    match key {
        "item_width" => Ok(Value::Number(ui.item_width.into())),
        _ => Err(unknown_ui(key)),
    }
}

fn unknown(key: &str) -> String {
    format!("unknown option '{key}'")
}

fn unknown_ui(key: &str) -> String {
    format!("unknown ui option '{key}'")
}

fn type_error(path: &str, expected: &str, value: &Value) -> String {
    format!("{path}: expected {expected}, got {}", lua_type_name(value))
}

/// Lua の `type()` と同じ型名（mlua は整数を `integer` と呼ぶが、Lua では `number`）。
pub(crate) fn lua_type_name(value: &Value) -> &'static str {
    match value {
        Value::Integer(_) => "number",
        _ => value.type_name(),
    }
}

fn string(path: &str, value: &Value) -> Result<String, String> {
    match value {
        Value::String(text) => Ok(text.to_string_lossy()),
        _ => Err(type_error(path, "string", value)),
    }
}

/// 空白だけではないフォント名。
fn font_name(path: &str, value: &Value) -> Result<String, String> {
    let text = string(path, value)?;
    if text.trim().is_empty() {
        return Err(format!("{path}: must not be empty"));
    }
    Ok(text)
}

fn boolean(path: &str, value: &Value) -> Result<bool, String> {
    match value {
        Value::Boolean(flag) => Ok(*flag),
        _ => Err(type_error(path, "boolean", value)),
    }
}

/// 0 以上 1 以下の数値。
fn unit_number(path: &str, value: &Value) -> Result<f32, String> {
    let number = number(path, value)?;
    if (0.0..=1.0).contains(&number) {
        Ok(number as f32)
    } else {
        Err(format!(
            "{path}: expected a number between 0 and 1, got {number}"
        ))
    }
}

fn number(path: &str, value: &Value) -> Result<f64, String> {
    match *value {
        Value::Integer(n) => Ok(n as f64),
        Value::Number(n) => Ok(n),
        _ => Err(type_error(path, "number", value)),
    }
}

/// 有限で 0 より大きい数値。
fn positive_number(path: &str, value: &Value) -> Result<f32, String> {
    let number = number(path, value)?;
    if number.is_finite() && number > 0.0 {
        Ok(number as f32)
    } else {
        Err(format!("{path}: expected a positive number, got {number}"))
    }
}

fn parse_keystroke(text: &str) -> Option<Keystroke> {
    Keystroke::parse(text)
        .ok()
        .filter(|keystroke| !keystroke.key.is_empty())
}

/// UI に出すエラーメッセージ。スタックトレースは落とす。
pub(crate) fn error_message(err: &mlua::Error) -> String {
    let text = match err {
        mlua::Error::SyntaxError { message, .. } => message.clone(),
        mlua::Error::RuntimeError(message) => message.clone(),
        other => other.to_string(),
    };
    text.split("\nstack traceback:")
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentState;
    use crate::config::UiConfig;
    use crate::config::process::{ProcessEvent, StdinCommand, dispatch as dispatch_process};
    use crate::config::system::SystemOutput;
    use crate::config::view::{
        ReportedAgent, ViewKind, ViewRequest, ViewSpec, dispatch_close as dispatch_view_close,
    };
    use crate::icons::Icon;
    use crate::tabs::prefix::{Action, Binding, Keymap, Trigger};
    use crate::theme::Theme;
    use gpui::Keystroke;
    use std::ffi::OsString;

    fn eval(source: &str) -> Loaded {
        evaluate(source, "init.lua")
    }

    fn eval_ok(source: &str) -> Config {
        let loaded = eval(source);
        assert_eq!(loaded.errors, Vec::<String>::new(), "{source}");
        loaded.config
    }

    /// エラーが 1 つだけ起き、そのメッセージに `expected` が含まれることを確かめる。
    fn eval_err(source: &str, expected: &str) -> Config {
        let loaded = eval(source);
        assert_eq!(loaded.errors.len(), 1, "{source}: {:?}", loaded.errors);
        assert!(
            loaded.errors[0].contains(expected),
            "{source}: {:?} does not contain {expected:?}",
            loaded.errors[0]
        );
        loaded.config
    }

    #[test]
    fn empty_source_means_defaults() {
        assert_eq!(eval_ok(""), Config::default());
    }

    #[test]
    fn sets_every_option() {
        let config = eval_ok(
            r#"
            kugutsu.opt.prefix = "ctrl-a"
            kugutsu.opt.font_family = "Fira Code"
            kugutsu.opt.font_size = 16.5
            kugutsu.opt.line_height = 1.5
            "#,
        );
        assert_eq!(
            config,
            Config {
                prefix: Keystroke::parse("ctrl-a").unwrap(),
                font_family: Some("Fira Code".into()),
                font_size: 16.5,
                line_height: 1.5,
                ..Config::default()
            }
        );
    }

    #[test]
    fn accepts_integers_for_numbers() {
        let config = eval_ok("kugutsu.opt.font_size = 18\nkugutsu.opt.line_height = 2");
        assert_eq!(config.font_size, 18.0);
        assert_eq!(config.line_height, 2.0);
    }

    #[test]
    fn reads_current_values() {
        let config = eval_ok("kugutsu.opt.font_size = kugutsu.opt.font_size + 2");
        assert_eq!(config.font_size, 16.0);
        let config = eval_ok(
            r#"assert(kugutsu.opt.prefix == "ctrl-b")
            assert(kugutsu.opt.font_family == nil)"#,
        );
        assert_eq!(config, Config::default());
    }

    #[test]
    fn unknown_option_is_an_error() {
        eval_err("kugutsu.opt.foo = 1", "unknown option 'foo'");
        eval_err("local x = kugutsu.opt.foo", "unknown option 'foo'");
    }

    #[test]
    fn wrong_type_is_an_error() {
        let config = eval_err(
            r#"kugutsu.opt.font_size = "big""#,
            "kugutsu.opt.font_size: expected number, got string",
        );
        assert_eq!(config, Config::default());
        eval_err(
            "kugutsu.opt.prefix = 1",
            "kugutsu.opt.prefix: expected string, got number",
        );
        eval_err(
            "kugutsu.opt.font_family = true",
            "kugutsu.opt.font_family: expected string, got boolean",
        );
    }

    #[test]
    fn invalid_values_are_errors() {
        eval_err(r#"kugutsu.opt.prefix = "ctrl-""#, "kugutsu.opt.prefix");
        eval_err(r#"kugutsu.opt.prefix = """#, "kugutsu.opt.prefix");
        eval_err(r#"kugutsu.opt.font_family = """#, "kugutsu.opt.font_family");
        eval_err("kugutsu.opt.font_size = 0", "kugutsu.opt.font_size");
        eval_err("kugutsu.opt.font_size = -3", "kugutsu.opt.font_size");
        eval_err("kugutsu.opt.line_height = 0/0", "kugutsu.opt.line_height");
        eval_err(
            "kugutsu.opt.line_height = math.huge",
            "kugutsu.opt.line_height",
        );
    }

    #[test]
    fn selects_a_bundled_theme() {
        let config = eval_ok(r#"kugutsu.opt.theme = "kugutsu-light""#);
        assert_eq!(
            &config.theme,
            crate::theme::builtin("kugutsu-light").unwrap()
        );
        eval_ok(r#"assert(kugutsu.opt.theme == "kugutsu-dark")"#);
        eval_ok(
            r#"kugutsu.opt.theme = "kugutsu-light"
            assert(kugutsu.opt.theme == "kugutsu-light")"#,
        );
    }

    #[test]
    fn unknown_theme_is_an_error() {
        let loaded = eval(r#"kugutsu.opt.theme = "nope""#);
        assert_eq!(
            loaded.errors,
            vec!["kugutsu.opt.theme: unknown theme 'nope'".to_string()]
        );
        assert_eq!(loaded.config.theme, Theme::default());
        // init.lua の評価中は代入した名前が読める
        let loaded = eval(
            r#"kugutsu.opt.theme = "nope"
            assert(kugutsu.opt.theme == "nope")"#,
        );
        assert_eq!(
            loaded.errors,
            vec!["kugutsu.opt.theme: unknown theme 'nope'".to_string()]
        );
        eval_err(
            "kugutsu.opt.theme = 1",
            "kugutsu.opt.theme: expected string, got number",
        );
    }

    #[test]
    fn selects_a_registered_theme() {
        // register と opt.theme の順序は問わない
        let config = eval_ok(
            r##"kugutsu.opt.theme = "mine"
            kugutsu.theme.register({ name = "mine", ui = { error = "#010203" } })"##,
        );
        assert_eq!(config.theme.name, "mine");
        assert_eq!(config.theme.ui.error, 0x010203);
        // 書いていない色は既定のテーマから
        assert_eq!(config.theme.terminal, Theme::default().terminal);
    }

    #[test]
    fn later_registration_wins_and_shadows_bundled_themes() {
        let config = eval_ok(
            r##"kugutsu.theme.register({ name = "kugutsu-light", ui = { error = "#000001" } })
            kugutsu.theme.register({ name = "kugutsu-light", ui = { error = "#000002" } })
            kugutsu.opt.theme = "kugutsu-light""##,
        );
        assert_eq!(config.theme.ui.error, 0x000002);
    }

    #[test]
    fn invalid_registrations_are_errors() {
        for (source, expected) in [
            ("kugutsu.theme.register(1)", "expected a table, got number"),
            ("kugutsu.theme.register({})", "name: missing"),
            (
                "kugutsu.theme.register({ name = 1 })",
                "name: expected string, got number",
            ),
            (
                r#"kugutsu.theme.register({ name = "" })"#,
                "name: must not be empty",
            ),
            (
                r#"kugutsu.theme.register({ name = "x", ui = { error = "red" } })"#,
                "x: ui.error: expected a color",
            ),
        ] {
            let config = eval_err(source, "init.lua:1: kugutsu.theme.register: ");
            eval_err(source, expected);
            assert_eq!(config.theme, Theme::default());
        }
        // 登録に失敗したテーマは選べない
        let loaded = eval(
            r#"pcall(kugutsu.theme.register, { name = "x", ui = { error = "red" } })
            kugutsu.opt.theme = "x""#,
        );
        assert_eq!(
            loaded.errors,
            vec!["kugutsu.opt.theme: unknown theme 'x'".to_string()]
        );
    }

    #[test]
    fn theme_overrides_apply_on_top_of_the_selected_theme() {
        let config = eval_ok(
            r##"kugutsu.opt.theme_overrides = {
                terminal = { cursor = "#010203" },
                ui = { active_pane_border = "#040506" },
            }
            kugutsu.opt.theme = "kugutsu-light""##,
        );
        let light = crate::theme::builtin("kugutsu-light").unwrap();
        assert_eq!(config.theme.name, "kugutsu-light");
        assert_eq!(config.theme.terminal.cursor, 0x010203);
        assert_eq!(config.theme.ui.active_pane_border, 0x040506);
        assert_eq!(config.theme.terminal.background, light.terminal.background);
        assert_eq!(config.theme.ui.bar_background, light.ui.bar_background);

        // テーマを選ばなければ既定のテーマに掛かる。最後の代入が有効
        let config = eval_ok(
            r##"kugutsu.opt.theme_overrides = { ui = { error = "#000001" } }
            kugutsu.opt.theme_overrides = { ui = { agent_done = "#000002" } }"##,
        );
        assert_eq!(config.theme.ui.agent_done, 0x000002);
        assert_eq!(config.theme.ui.error, Theme::default().ui.error);
    }

    #[test]
    fn theme_overrides_apply_even_if_the_theme_is_unknown() {
        let loaded = eval(
            r##"kugutsu.opt.theme = "nope"
            kugutsu.opt.theme_overrides = { ui = { error = "#000001" } }"##,
        );
        assert_eq!(loaded.errors.len(), 1);
        assert_eq!(loaded.config.theme.name, "kugutsu-dark");
        assert_eq!(loaded.config.theme.ui.error, 0x000001);
    }

    #[test]
    fn invalid_theme_overrides_are_errors() {
        for (value, expected) in [
            (
                "1",
                "kugutsu.opt.theme_overrides: expected a table, got number",
            ),
            (
                r#"{ ui = { error = "red" } }"#,
                "kugutsu.opt.theme_overrides: ui.error: expected a color",
            ),
            (
                "{ foo = {} }",
                "kugutsu.opt.theme_overrides: unknown key 'foo'",
            ),
            (
                r#"{ name = "x" }"#,
                "kugutsu.opt.theme_overrides: unknown key 'name'",
            ),
        ] {
            let config = eval_err(&format!("kugutsu.opt.theme_overrides = {value}"), expected);
            assert_eq!(config.theme, Theme::default());
        }
    }

    #[test]
    fn theme_overrides_can_be_read_back() {
        eval_ok("assert(kugutsu.opt.theme_overrides == nil)");
        eval_ok(
            r##"kugutsu.opt.theme_overrides = {
                terminal = { cursor = "#ABCDEF", ansi = { "#000000", "#000001", "#000002", "#000003",
                    "#000004", "#000005", "#000006", "#000007", "#000008", "#000009", "#00000a",
                    "#00000b", "#00000c", "#00000d", "#00000e", "#00000f" } },
                ui = { error = "#010203" },
            }
            local o = kugutsu.opt.theme_overrides
            assert(o.terminal.cursor == "#abcdef")
            assert(o.terminal.foreground == nil)
            assert(#o.terminal.ansi == 16 and o.terminal.ansi[16] == "#00000f")
            assert(o.ui.error == "#010203")
            assert(o.ui.bar_border == nil)
            -- 読み出した table を代入し直せる
            kugutsu.opt.theme_overrides = o"##,
        );
    }

    #[test]
    fn sets_background_transparency() {
        let config =
            eval_ok("kugutsu.opt.background_opacity = 0.85\nkugutsu.opt.background_blur = true");
        assert_eq!(config.background_opacity, 0.85);
        assert!(config.background_blur);
        assert_eq!(
            eval_ok("kugutsu.opt.background_opacity = 0").background_opacity,
            0.0
        );
        assert_eq!(
            eval_ok("kugutsu.opt.background_opacity = 1").background_opacity,
            1.0
        );
        eval_ok(
            "assert(kugutsu.opt.background_opacity == 1)\nassert(kugutsu.opt.background_blur == false)",
        );
    }

    #[test]
    fn sets_ui_font_and_inactive_pane_opacity() {
        let config = eval_ok(
            r#"kugutsu.opt.ui_font_family = "Inter"
            kugutsu.opt.inactive_pane_opacity = 0.6"#,
        );
        assert_eq!(config.ui_font_family.as_deref(), Some("Inter"));
        assert_eq!(config.inactive_pane_opacity, 0.6);
        eval_ok(
            r#"assert(kugutsu.opt.ui_font_family == nil)
            assert(math.abs(kugutsu.opt.inactive_pane_opacity - 0.85) < 1e-6)"#,
        );
        eval_err(
            r#"kugutsu.opt.ui_font_family = " ""#,
            "kugutsu.opt.ui_font_family: must not be empty",
        );
        eval_err(
            "kugutsu.opt.inactive_pane_opacity = 2",
            "kugutsu.opt.inactive_pane_opacity: expected a number between 0 and 1",
        );
    }

    #[test]
    fn sets_ui_item_width() {
        let config = eval_ok("kugutsu.ui.item_width = 200");
        assert_eq!(config.ui.item_width, 200.0);
        eval_ok("assert(kugutsu.ui.item_width == 150)");
        eval_ok(
            "kugutsu.ui.item_width = kugutsu.ui.item_width + 10\nassert(kugutsu.ui.item_width == 160)",
        );
    }

    #[test]
    fn invalid_ui_options_are_errors() {
        let config = eval_err(
            "kugutsu.ui.item_width = 0",
            "kugutsu.ui.item_width: expected a positive number, got 0",
        );
        assert_eq!(config.ui, UiConfig::default());
        eval_err(
            "kugutsu.ui.item_width = 'wide'",
            "kugutsu.ui.item_width: expected number, got string",
        );
        eval_err("kugutsu.ui.foo = 1", "unknown ui option 'foo'");
        eval_err("local x = kugutsu.ui.foo", "unknown ui option 'foo'");
    }

    #[test]
    fn invalid_background_transparency_is_an_error() {
        for value in ["1.5", "-0.1", "0/0", "math.huge"] {
            let config = eval_err(
                &format!("kugutsu.opt.background_opacity = {value}"),
                "kugutsu.opt.background_opacity: expected a number between 0 and 1",
            );
            assert_eq!(config.background_opacity, 1.0);
        }
        eval_err(
            "kugutsu.opt.background_opacity = 'half'",
            "kugutsu.opt.background_opacity: expected number, got string",
        );
        eval_err(
            "kugutsu.opt.background_blur = 1",
            "kugutsu.opt.background_blur: expected boolean, got number",
        );
    }

    #[test]
    fn errors_point_at_the_line_in_init_lua() {
        eval_err(
            "\n\nkugutsu.opt.font_size = 'x'",
            "init.lua:3: kugutsu.opt.font_size",
        );
    }

    #[test]
    fn values_set_before_an_error_still_apply() {
        let config = eval_err(
            "kugutsu.opt.font_size = 20\nkugutsu.opt.foo = 1\nkugutsu.opt.line_height = 2",
            "unknown option 'foo'",
        );
        assert_eq!(config.font_size, 20.0);
        assert_eq!(config.line_height, Config::default().line_height);
    }

    #[test]
    fn runtime_errors_are_reported() {
        let config = eval_err(
            "kugutsu.opt.font_size = 20\nerror('boom')",
            "init.lua:2: boom",
        );
        assert_eq!(config.font_size, 20.0);
    }

    #[test]
    fn syntax_errors_are_reported() {
        let config = eval_err("kugutsu.opt.font_size = 20\nthis is not lua", "init.lua:2:");
        assert_eq!(config, Config::default());
    }

    fn trigger(text: &str) -> Trigger {
        Trigger::parse(text).unwrap()
    }

    fn binding<'a>(config: &'a Config, key: &str) -> Option<&'a Binding> {
        config.keymap.lookup(&trigger(key))
    }

    fn lua_callback(config: &Config, key: &str) -> LuaCallback {
        match &binding(config, key).expect(key).action {
            Action::Lua(callback) => callback.clone(),
            other => panic!("{key} is not a Lua function: {other:?}"),
        }
    }

    #[test]
    fn default_keymap_is_used_without_mappings() {
        assert_eq!(eval_ok("").keymap, Keymap::default());
    }

    #[test]
    fn maps_a_key_to_a_named_action_with_a_description() {
        let config =
            eval_ok(r#"kugutsu.keymap.set("<prefix>t", "new_tab", { desc = "Open a tab" })"#);
        let binding = binding(&config, "<prefix>t").unwrap();
        assert_eq!(binding.action, Action::Command(Command::NewTab));
        assert_eq!(binding.desc, "Open a tab");
    }

    #[test]
    fn description_defaults_to_the_action_description() {
        let config = eval_ok(
            r#"kugutsu.keymap.set("<prefix>|", "split_horizontal")
            kugutsu.keymap.set("ctrl-shift-t", "new_tab", {})"#,
        );
        assert_eq!(
            binding(&config, "<prefix>|").unwrap().desc,
            "Split pane left / right"
        );
        assert_eq!(binding(&config, "ctrl-shift-t").unwrap().desc, "New tab");
        let config = eval_ok(r#"kugutsu.keymap.set("<prefix>w", function() end)"#);
        assert_eq!(binding(&config, "<prefix>w").unwrap().desc, "Lua function");
    }

    #[test]
    fn del_removes_a_mapping() {
        let config = eval_ok(r#"kugutsu.keymap.del("<prefix>x")"#);
        assert_eq!(binding(&config, "<prefix>x"), None);
        assert!(binding(&config, "<prefix>c").is_some());
    }

    #[test]
    fn invalid_mappings_are_errors() {
        let cases = [
            (
                r#"kugutsu.keymap.set(1, "new_tab")"#,
                "kugutsu.keymap.set: key: expected string, got number",
            ),
            (
                r#"kugutsu.keymap.set("<prefix>", "new_tab")"#,
                r#"kugutsu.keymap.set: invalid key "<prefix>""#,
            ),
            (
                r#"kugutsu.keymap.set("ctrl-", "new_tab")"#,
                r#"kugutsu.keymap.set: invalid key "ctrl-""#,
            ),
            (
                r#"kugutsu.keymap.set("<prefix>t", "nope")"#,
                "kugutsu.keymap.set: unknown action 'nope'",
            ),
            (
                r#"kugutsu.keymap.set("<prefix>t", 1)"#,
                "kugutsu.keymap.set: action: expected string or function, got number",
            ),
            (
                r#"kugutsu.keymap.set("<prefix>t", "new_tab", "x")"#,
                "kugutsu.keymap.set: opts: expected table, got string",
            ),
            (
                r#"kugutsu.keymap.set("<prefix>t", "new_tab", { desc = 1 })"#,
                "kugutsu.keymap.set: desc: expected string, got number",
            ),
            (
                r#"kugutsu.keymap.del("<prefix>z")"#,
                "kugutsu.keymap.del: no mapping for '<prefix>z'",
            ),
            (
                r#"kugutsu.keymap.del(true)"#,
                "kugutsu.keymap.del: key: expected string, got boolean",
            ),
        ];
        for (source, expected) in cases {
            let config = eval_err(source, &format!("init.lua:1: {expected}"));
            assert_eq!(config.keymap, Keymap::default(), "{source}");
        }
    }

    #[test]
    fn direct_mapping_of_the_prefix_is_an_error() {
        let config = eval_err(
            r#"kugutsu.keymap.set("ctrl-a", "new_tab")
            kugutsu.opt.prefix = "ctrl-a""#,
            "kugutsu.keymap: 'ctrl-a' is the prefix key and cannot be mapped without <prefix>",
        );
        assert_eq!(binding(&config, "ctrl-a"), None);
        assert_eq!(config.prefix, Keystroke::parse("ctrl-a").unwrap());
    }

    #[test]
    fn lua_function_returns_the_actions_it_calls() {
        let config = eval_ok(
            r#"kugutsu.keymap.set("<prefix>w", function()
                kugutsu.action.new_tab()
                kugutsu.action.split_horizontal()
                kugutsu.action.select_tab(3)
            end, { desc = "Tab with two panes" })"#,
        );
        assert_eq!(
            binding(&config, "<prefix>w").unwrap().desc,
            "Tab with two panes"
        );
        let callback = lua_callback(&config, "<prefix>w");
        let expected = vec![
            Command::NewTab,
            Command::Split(crate::panes::Axis::Horizontal),
            Command::SelectTab(2),
        ];
        assert_eq!(callback.call(), Ok(expected.clone()));
        // 何度呼んでも同じ
        assert_eq!(callback.call(), Ok(expected));
    }

    #[test]
    fn every_named_action_is_callable_from_lua() {
        for &(name, command) in Command::NAMED {
            let config = eval_ok(&format!(
                r#"kugutsu.keymap.set("<prefix>w", function() kugutsu.action.{name}() end)"#
            ));
            assert_eq!(
                lua_callback(&config, "<prefix>w").call(),
                Ok(vec![command]),
                "{name}"
            );
        }
    }

    #[test]
    fn lua_function_keeps_its_upvalues() {
        let config = eval_ok(
            r#"local count = 0
            kugutsu.keymap.set("<prefix>w", function()
                count = count + 1
                for _ = 1, count do kugutsu.action.next_tab() end
            end)"#,
        );
        let callback = lua_callback(&config, "<prefix>w");
        assert_eq!(callback.call(), Ok(vec![Command::NextTab]));
        assert_eq!(
            callback.call(),
            Ok(vec![Command::NextTab, Command::NextTab])
        );
    }

    #[test]
    fn actions_outside_a_mapping_are_errors() {
        eval_err(
            "kugutsu.action.new_tab()",
            "init.lua:1: kugutsu.action.new_tab: can only be called from a key mapping",
        );
    }

    #[test]
    fn errors_in_a_lua_function_are_returned() {
        let config = eval_ok(
            r#"kugutsu.keymap.set("<prefix>w", function()
                kugutsu.action.new_tab()
                error("boom")
            end)"#,
        );
        let callback = lua_callback(&config, "<prefix>w");
        let err = callback.call().unwrap_err();
        assert!(err.contains("init.lua:3: boom"), "{err}");
        assert!(!err.contains("traceback"), "{err}");

        for (arg, shown) in [("0", "0"), ("10", "10"), ("1.5", "1.5"), ("'x'", "string")] {
            let config = eval_ok(&format!(
                r#"kugutsu.keymap.set("<prefix>w", function() kugutsu.action.select_tab({arg}) end)"#
            ));
            let err = lua_callback(&config, "<prefix>w").call().unwrap_err();
            assert!(
                err.contains(
                    "init.lua:1: kugutsu.action.select_tab: expected an integer between 1 and 9"
                ),
                "{arg}: {err}"
            );
            assert!(err.contains(shown), "{arg}: {err}");
        }
    }

    fn spec_names(source: &str) -> (Vec<String>, Vec<String>) {
        let (specs, errors) = evaluate_spec(source, "init.lua", None);
        (specs.into_iter().map(|spec| spec.name).collect(), errors)
    }

    #[test]
    fn plugins_setup_declares_plugins() {
        let (names, errors) = spec_names(
            r#"kugutsu.plugins.setup({ "a/one.kugutsu", { "b/two.kugutsu", rev = "v1" } })"#,
        );
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(names, ["one.kugutsu", "two.kugutsu"]);
        assert_eq!(spec_names("").0, Vec::<String>::new());
    }

    #[test]
    fn last_plugins_setup_wins() {
        let (names, _) = spec_names(
            r#"kugutsu.plugins.setup({ "a/one" })
            kugutsu.plugins.setup({ "b/two" })"#,
        );
        assert_eq!(names, ["two"]);
    }

    #[test]
    fn plugins_setup_errors_point_at_the_call() {
        let (names, errors) = spec_names(
            r#"kugutsu.plugins.setup({ "a/one" })
            kugutsu.plugins.setup({ { "a/b", opt = {} } })"#,
        );
        assert_eq!(names, ["one"]);
        assert_eq!(
            errors,
            vec!["init.lua:2: kugutsu.plugins.setup: a/b: unknown key 'opt'".to_string()]
        );
    }

    #[test]
    fn require_returns_one_value_and_reports_the_calling_line() {
        let (names, errors) = spec_names(
            r#"package.preload["plugins.ui"] = function() return { "a/one" } end
            kugutsu.plugins.setup({ "b/two", require("plugins.ui") })"#,
        );
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(names, ["two", "one"]);
        let loaded = eval("\nrequire('nope')");
        assert!(
            loaded.errors[0].starts_with("init.lua:2: module 'nope' not found"),
            "{:?}",
            loaded.errors
        );
    }

    #[test]
    fn evaluate_spec_does_not_resolve_the_theme() {
        let (_, errors) = evaluate_spec(r#"kugutsu.opt.theme = "from-a-plugin""#, "init.lua", None);
        assert_eq!(errors, Vec::<String>::new());
    }

    #[test]
    fn json_decode_builds_lua_values() {
        eval_ok(
            r#"local data = kugutsu.json.decode('{"totals":{"totalCost":1.5},"items":[1,"two",true],"ok":false}')
            assert(data.totals.totalCost == 1.5)
            assert(#data.items == 3)
            assert(data.items[1] == 1 and data.items[2] == "two" and data.items[3] == true)
            assert(data.ok == false)
            assert(kugutsu.json.decode("42") == 42)
            assert(kugutsu.json.decode('"text"') == "text")"#,
        );
    }

    #[test]
    fn json_null_keeps_array_length() {
        eval_ok(
            r#"local list = kugutsu.json.decode("[1, null, 3]")
            assert(#list == 3)
            assert(list[2] == kugutsu.json.null)
            assert(list[3] == 3)
            assert(kugutsu.json.decode("null") == kugutsu.json.null)"#,
        );
    }

    #[test]
    fn json_encode_writes_json() {
        eval_ok(
            r#"local json = kugutsu.json
            assert(json.encode({ b = { 1, 2 }, a = 1 }) == '{"a":1,"b":[1,2]}')
            assert(json.encode({}) == "{}")
            assert(json.encode(json.array({})) == "[]")
            assert(json.encode(json.decode("[]")) == "[]")
            assert(json.encode(json.decode('{"a":[]}')) == '{"a":[]}')
            assert(json.encode(json.null) == "null")
            assert(json.encode({ 1, json.null, 3 }) == "[1,null,3]")
            assert(json.encode("a\"b") == '"a\\"b"')
            assert(json.encode(true) == "true")"#,
        );
    }

    #[test]
    fn json_encode_keeps_every_key_of_mixed_tables() {
        eval_ok(
            r#"local json = kugutsu.json
            assert(json.encode({ 1, 2, name = "x" }) == '{"1":1,"2":2,"name":"x"}')
            assert(json.encode(table.pack(1, 2)) == '{"1":1,"2":2,"n":2}')
            assert(json.encode({ [1] = "a", [3] = "c" }) == '["a",null,"c"]')"#,
        );
    }

    #[test]
    fn json_encode_rejects_arrays_with_other_keys() {
        eval_err(
            "local t = kugutsu.json.decode('[1]')\nt.name = 'x'\nkugutsu.json.encode(t)",
            "init.lua:3: kugutsu.json.encode: array has a key outside 1..#t: \"name\"",
        );
        eval_err(
            "kugutsu.json.encode({ list = kugutsu.json.array({ [2] = 1 }) })",
            "init.lua:1: kugutsu.json.encode: array has a key outside 1..#t: 2",
        );
    }

    #[test]
    fn json_encode_rejects_nan_and_infinity() {
        for value in [
            "0/0",
            "math.huge",
            "-math.huge",
            "{ cost = 0/0 }",
            "{ 1, math.huge }",
        ] {
            eval_err(
                &format!("kugutsu.json.encode({value})"),
                "init.lua:1: kugutsu.json.encode: cannot encode NaN or infinity",
            );
        }
    }

    #[test]
    fn json_encode_rejects_tables_it_cannot_represent() {
        eval_err(
            "kugutsu.json.encode({ [true] = 1 })",
            "init.lua:1: kugutsu.json.encode: cannot encode a table key of type boolean",
        );
        eval_err(
            "local t = {}\nfor _ = 1, 200 do t = { t } end\nkugutsu.json.encode(t)",
            "init.lua:3: kugutsu.json.encode: nested too deeply",
        );
    }

    #[test]
    fn json_encode_allows_shared_tables() {
        eval_ok(
            r#"local shared = { 1 }
            assert(kugutsu.json.encode({ a = shared, b = shared }) == '{"a":[1],"b":[1]}')"#,
        );
    }

    #[test]
    fn json_array_returns_the_table() {
        eval_ok(
            r#"local t = { 1 }
            assert(kugutsu.json.array(t) == t)"#,
        );
        eval_err(
            "kugutsu.json.array(1)",
            "init.lua:1: kugutsu.json.array: expected table, got number",
        );
    }

    #[test]
    fn json_errors_point_at_the_caller() {
        eval_err(
            r#"kugutsu.json.decode("{")"#,
            "init.lua:1: kugutsu.json.decode:",
        );
        eval_err(
            "kugutsu.json.decode(1)",
            "init.lua:1: kugutsu.json.decode: expected string, got number",
        );
        eval_err(
            "kugutsu.json.encode(function() end)",
            "init.lua:1: kugutsu.json.encode:",
        );
        eval_err(
            "local t = {}\nt.self = t\nkugutsu.json.encode(t)",
            "init.lua:3: kugutsu.json.encode:",
        );
    }

    #[test]
    fn json_errors_can_be_caught() {
        eval_ok(
            r#"local ok, err = pcall(kugutsu.json.decode, "x")
            assert(not ok)
            assert(err:find("kugutsu.json.decode", 1, true))"#,
        );
    }

    #[test]
    fn error_messages_have_no_traceback() {
        let loaded = eval("error('boom')");
        assert!(
            !loaded.errors[0].contains("traceback"),
            "{:?}",
            loaded.errors
        );
    }

    #[test]
    fn runtime_outlives_init_lua_evaluation() {
        let loaded = eval("x = 41");
        let runtime = loaded.runtime.expect("runtime");
        let mut x = 0;
        runtime
            .call(|lua| {
                x = lua.globals().get("x")?;
                Ok(())
            })
            .unwrap();
        assert_eq!(x, 41);
    }

    /// `init.lua` を評価した Runtime と、その中で予定されたタイマー。
    fn timers(source: &str) -> (Runtime, Vec<(TimerId, Duration)>) {
        let loaded = eval(source);
        assert_eq!(loaded.errors, Vec::<String>::new());
        let runtime = loaded.runtime.expect("runtime");
        let scheduled = runtime.take_scheduled_timers();
        (runtime, scheduled)
    }

    fn fire(runtime: &Runtime, id: TimerId) -> Result<(), String> {
        runtime.call(|lua| fire_timer(lua, id))
    }

    fn global(runtime: &Runtime, name: &str) -> i64 {
        let mut value = 0;
        runtime
            .call(|lua| {
                value = lua.globals().get(name)?;
                Ok(())
            })
            .unwrap();
        value
    }

    #[test]
    fn timer_after_fires_once() {
        let (runtime, scheduled) =
            timers("count = 0\nkugutsu.timer.after(250, function() count = count + 1 end)");
        assert_eq!(scheduled.len(), 1);
        let (id, delay) = scheduled[0];
        assert_eq!(delay, Duration::from_millis(250));
        assert_eq!(global(&runtime, "count"), 0);
        fire(&runtime, id).unwrap();
        assert_eq!(global(&runtime, "count"), 1);
        assert_eq!(runtime.take_scheduled_timers(), vec![]);
        // 発火済みのタイマーは何もしない
        fire(&runtime, id).unwrap();
        assert_eq!(global(&runtime, "count"), 1);
    }

    #[test]
    fn timer_every_is_scheduled_again_after_firing() {
        let (runtime, scheduled) =
            timers("count = 0\nkugutsu.timer.every(100, function() count = count + 1 end)");
        let (id, delay) = scheduled[0];
        assert_eq!(delay, Duration::from_millis(100));
        for expected in 1..=3 {
            fire(&runtime, id).unwrap();
            assert_eq!(global(&runtime, "count"), expected);
            assert_eq!(runtime.take_scheduled_timers(), vec![(id, delay)]);
        }
    }

    #[test]
    fn stopped_timers_do_nothing() {
        let (runtime, scheduled) = timers(
            r#"count = 0
            after = kugutsu.timer.after(10, function() count = count + 1 end)
            every = kugutsu.timer.every(10, function() count = count + 1 end)"#,
        );
        assert_eq!(scheduled.len(), 2);
        // ビューが待ち始めた後に止める。2 回止めても何もしない
        runtime
            .call(|lua| lua.load("after:stop() every:stop() every:stop()").exec())
            .unwrap();
        for (id, _) in scheduled {
            fire(&runtime, id).unwrap();
        }
        assert_eq!(global(&runtime, "count"), 0);
        assert_eq!(runtime.take_scheduled_timers(), vec![]);
    }

    #[test]
    fn timers_stopped_before_they_are_taken_are_not_scheduled() {
        let (_, scheduled) = timers("kugutsu.timer.every(10, function() end):stop()");
        assert_eq!(scheduled, vec![]);
    }

    #[test]
    fn stopping_a_fired_timer_does_nothing() {
        let (runtime, scheduled) = timers("handle = kugutsu.timer.after(10, function() end)");
        fire(&runtime, scheduled[0].0).unwrap();
        runtime
            .call(|lua| lua.load("handle:stop() handle.stop()").exec())
            .unwrap();
    }

    #[test]
    fn timer_can_stop_itself_from_its_callback() {
        let (runtime, scheduled) = timers(
            r#"count = 0
            local handle
            handle = kugutsu.timer.every(10, function()
                count = count + 1
                if count == 2 then handle:stop() end
            end)"#,
        );
        let id = scheduled[0].0;
        fire(&runtime, id).unwrap();
        assert_eq!(runtime.take_scheduled_timers().len(), 1);
        fire(&runtime, id).unwrap();
        assert_eq!(runtime.take_scheduled_timers(), vec![]);
        fire(&runtime, id).unwrap();
        assert_eq!(global(&runtime, "count"), 2);
    }

    #[test]
    fn timer_callbacks_can_start_timers() {
        let (runtime, scheduled) = timers(
            r#"count = 0
            kugutsu.timer.after(10, function()
                kugutsu.timer.after(20, function() count = count + 1 end)
            end)"#,
        );
        fire(&runtime, scheduled[0].0).unwrap();
        let next = runtime.take_scheduled_timers();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].1, Duration::from_millis(20));
        fire(&runtime, next[0].0).unwrap();
        assert_eq!(global(&runtime, "count"), 1);
    }

    #[test]
    fn timer_errors_are_returned_and_every_keeps_running() {
        let (runtime, scheduled) =
            timers("kugutsu.timer.every(10, function()\nerror('boom')\nend)");
        let id = scheduled[0].0;
        assert_eq!(fire(&runtime, id), Err("init.lua:2: boom".to_string()));
        assert_eq!(runtime.take_scheduled_timers().len(), 1);
    }

    #[test]
    fn invalid_timer_arguments_are_errors() {
        for name in ["every", "after"] {
            for (ms, shown) in [
                ("0", "0"),
                ("-1", "-1"),
                ("1.5", "1.5"),
                ("0/0", "NaN"),
                ("math.huge", "inf"),
                ("2147483648", "2147483648"),
                ("math.maxinteger", "92233720368547758"),
                ("1e300", "1000000000"),
                ("'x'", "string"),
                ("nil", "nil"),
            ] {
                eval_err(
                    &format!("\nkugutsu.timer.{name}({ms}, function() end)"),
                    &format!(
                        "init.lua:2: kugutsu.timer.{name}: expected an integer between 1 and 2147483647, got {shown}"
                    ),
                );
            }
            // 上限ちょうどは使える
            eval_ok(&format!("kugutsu.timer.{name}(2147483647, function() end)"));
            for (f, shown) in [("nil", "nil"), ("1", "number"), ("{}", "table")] {
                eval_err(
                    &format!("\nkugutsu.timer.{name}(10, {f})"),
                    &format!("init.lua:2: kugutsu.timer.{name}: expected function, got {shown}"),
                );
            }
        }
        let loaded = eval("kugutsu.timer.after(0, function() end)");
        assert_eq!(
            loaded.runtime.expect("runtime").take_scheduled_timers(),
            vec![]
        );
    }

    #[test]
    fn system_queues_commands_without_running_them() {
        let loaded = eval(
            r#"kugutsu.system({ "ccusage", "daily", "--json" }, function() end)
            kugutsu.system({ "true" }, function() end)"#,
        );
        assert_eq!(loaded.errors, Vec::<String>::new());
        let runtime = loaded.runtime.expect("runtime");
        let argvs: Vec<_> = runtime
            .take_system_requests()
            .into_iter()
            .map(|request| request.argv)
            .collect();
        assert_eq!(
            argvs,
            [vec!["ccusage", "daily", "--json"], vec!["true"]]
                .map(|argv| argv.into_iter().map(OsString::from).collect::<Vec<_>>())
        );
        // 取り出した分はキューから消える
        assert!(runtime.take_system_requests().is_empty());
    }

    #[test]
    fn system_keeps_arguments_that_are_not_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let runtime = eval(r#"kugutsu.system({ "cat", "caf\xe9.txt" }, function() end)"#)
            .runtime
            .expect("runtime");
        let request = runtime.take_system_requests().pop().unwrap();
        assert_eq!(
            request.argv,
            [
                OsString::from("cat"),
                OsString::from_vec(b"caf\xe9.txt".to_vec())
            ]
        );
    }

    #[test]
    fn system_rejects_invalid_arguments() {
        eval_err(
            r#"kugutsu.system("ls", function() end)"#,
            "init.lua:1: kugutsu.system: cmd: expected a non-empty list of strings, got string",
        );
        eval_err(
            "kugutsu.system({}, function() end)",
            "init.lua:1: kugutsu.system: cmd: expected a non-empty list of strings, got an empty table",
        );
        eval_err(
            r#"kugutsu.system({ "echo", 1 }, function() end)"#,
            "init.lua:1: kugutsu.system: cmd[2]: expected string, got number",
        );
        eval_err(
            r#"kugutsu.system({ "echo", name = "x" }, function() end)"#,
            "init.lua:1: kugutsu.system: cmd: expected a non-empty list of strings, got a table with key \"name\"",
        );
        eval_err(
            r#"kugutsu.system({ "echo" })"#,
            "init.lua:1: kugutsu.system: callback: expected function, got nil",
        );
    }

    #[test]
    fn system_errors_can_be_caught() {
        let loaded = eval(
            r#"local ok, err = pcall(kugutsu.system, 1, function() end)
            assert(not ok)
            assert(err:find("kugutsu.system", 1, true))"#,
        );
        assert_eq!(loaded.errors, Vec::<String>::new());
        assert!(loaded.runtime.unwrap().take_system_requests().is_empty());
    }

    /// `init.lua` で 1 つだけ頼んだコマンドの callback を `output` で呼ぶ。
    fn respond(source: &str, output: SystemOutput, check: impl FnOnce(&Lua) -> mlua::Result<()>) {
        let runtime = eval(source).runtime.expect("runtime");
        let mut requests = runtime.take_system_requests();
        assert_eq!(requests.len(), 1);
        let request = requests.pop().unwrap();
        runtime
            .call(|lua| {
                request.respond(lua, output)?;
                check(lua)
            })
            .unwrap();
    }

    #[test]
    fn system_callbacks_receive_the_output() {
        respond(
            r#"kugutsu.system({ "x" }, function(result)
                code, stdout, stderr = result.code, result.stdout, result.stderr
            end)"#,
            SystemOutput {
                code: Some(2),
                stdout: b"out\xff".to_vec(),
                stderr: b"err".to_vec(),
            },
            |lua| {
                let globals = lua.globals();
                assert_eq!(globals.get::<i64>("code")?, 2);
                // UTF-8 でない出力もそのまま渡す
                assert_eq!(
                    globals
                        .get::<mlua::LuaString>("stdout")?
                        .as_bytes()
                        .to_vec(),
                    b"out\xff"
                );
                assert_eq!(globals.get::<String>("stderr")?, "err");
                Ok(())
            },
        );
    }

    #[test]
    fn system_callbacks_get_nil_code_when_there_is_none() {
        respond(
            r#"kugutsu.system({ "x" }, function(result) has_code = result.code ~= nil end)"#,
            SystemOutput {
                code: None,
                stdout: Vec::new(),
                stderr: b"x: not found".to_vec(),
            },
            |lua| {
                assert!(!lua.globals().get::<bool>("has_code")?);
                Ok(())
            },
        );
    }

    #[test]
    fn process_spawn_queues_processes_without_starting_them() {
        let loaded = eval(
            r#"kugutsu.process.spawn({ "claude", "-p" }, { cwd = "/tmp" })
            kugutsu.process.spawn({ "cat" })"#,
        );
        assert_eq!(loaded.errors, Vec::<String>::new());
        let runtime = loaded.runtime.expect("runtime");
        let starts = runtime.take_process_starts();
        let started: Vec<_> = starts
            .iter()
            .map(|start| (start.argv.clone(), start.cwd.clone()))
            .collect();
        assert_eq!(
            started,
            [
                (
                    vec![OsString::from("claude"), OsString::from("-p")],
                    Some("/tmp".into())
                ),
                (vec![OsString::from("cat")], None),
            ]
        );
        assert_ne!(starts[0].id, starts[1].id);
        // 取り出した分はキューから消える
        assert!(runtime.take_process_starts().is_empty());
    }

    #[test]
    fn process_spawn_rejects_invalid_arguments() {
        let cases = [
            (
                r#"kugutsu.process.spawn("ls")"#,
                "init.lua:1: kugutsu.process.spawn: cmd: expected a non-empty list of strings, got string",
            ),
            (
                r#"kugutsu.process.spawn({ "ls" }, "x")"#,
                "init.lua:1: kugutsu.process.spawn: opts: expected table, got string",
            ),
            (
                r#"kugutsu.process.spawn({ "ls" }, { on_out = print })"#,
                "init.lua:1: kugutsu.process.spawn: opts: unknown key 'on_out'",
            ),
            (
                r#"kugutsu.process.spawn({ "ls" }, { cwd = 1 })"#,
                "init.lua:1: kugutsu.process.spawn: opts.cwd: expected string, got number",
            ),
            (
                r#"kugutsu.process.spawn({ "ls" }, { on_stdout = "x" })"#,
                "init.lua:1: kugutsu.process.spawn: opts.on_stdout: expected function, got string",
            ),
            (
                r#"kugutsu.process.spawn({ "ls" }, { on_exit = true })"#,
                "init.lua:1: kugutsu.process.spawn: opts.on_exit: expected function, got boolean",
            ),
            (
                r#"local proc = kugutsu.process.spawn({ "cat" })
                proc:write(1)"#,
                "init.lua:2: kugutsu.process: write: expected string, got number",
            ),
        ];
        for (source, expected) in cases {
            eval_err(source, expected);
        }
    }

    #[test]
    fn process_errors_can_be_caught() {
        let loaded = eval(
            r#"local ok, err = pcall(kugutsu.process.spawn, 1)
            assert(not ok)
            assert(err:find("kugutsu.process.spawn", 1, true))"#,
        );
        assert_eq!(loaded.errors, Vec::<String>::new());
        assert!(loaded.runtime.unwrap().take_process_starts().is_empty());
    }

    #[test]
    fn process_handles_send_input_and_kill() {
        let runtime = eval(
            r#"local proc = kugutsu.process.spawn({ "cat" })
            proc:write("a\n")
            proc:write("caf\xe9")
            proc:close_stdin()
            proc:kill()"#,
        )
        .runtime
        .expect("runtime");
        let start = runtime.take_process_starts().pop().unwrap();
        assert_eq!(
            start.pending_input(),
            (
                vec![
                    StdinCommand::Write(b"a\n".to_vec()),
                    StdinCommand::Write(b"caf\xe9".to_vec()),
                    StdinCommand::Close,
                ],
                true
            )
        );
    }

    #[test]
    fn process_callbacks_receive_lines_and_the_exit_code() {
        let runtime = eval(
            r#"events = {}
            proc = kugutsu.process.spawn({ "x" }, {
                on_stdout = function(line) table.insert(events, "out " .. line) end,
                on_stderr = function(line) table.insert(events, "err " .. line) end,
                on_exit = function(code) table.insert(events, "exit " .. tostring(code)) end,
            })"#,
        )
        .runtime
        .expect("runtime");
        let start = runtime.take_process_starts().pop().unwrap();
        let events = [
            ProcessEvent::Stdout(b"a".to_vec()),
            ProcessEvent::Stderr(b"b\xff".to_vec()),
            ProcessEvent::Exit(Some(2)),
            // 終わった後に届いても呼ばない
            ProcessEvent::Stdout(b"late".to_vec()),
        ];
        for event in events {
            runtime
                .call(|lua| dispatch_process(lua, start.id, event))
                .unwrap();
        }
        runtime
            .call(|lua| {
                let events: Vec<mlua::LuaString> = lua.globals().get("events")?;
                let events: Vec<_> = events.iter().map(|e| e.as_bytes().to_vec()).collect();
                assert_eq!(
                    events,
                    [b"out a".to_vec(), b"err b\xff".to_vec(), b"exit 2".to_vec()]
                );
                // 終わった後の write は何もしない
                lua.load(r#"proc:write("x")"#).exec()
            })
            .unwrap();
        assert_eq!(start.pending_input(), (vec![], false));
    }

    #[test]
    fn process_exit_code_is_nil_when_there_is_none() {
        let runtime = eval(
            r#"kugutsu.process.spawn({ "x" }, { on_exit = function(code) has_code = code ~= nil end })"#,
        )
        .runtime
        .expect("runtime");
        let start = runtime.take_process_starts().pop().unwrap();
        runtime
            .call(|lua| {
                dispatch_process(lua, start.id, ProcessEvent::Exit(None))?;
                assert!(!lua.globals().get::<bool>("has_code")?);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn process_callbacks_are_optional() {
        let runtime = eval(r#"kugutsu.process.spawn({ "x" })"#)
            .runtime
            .expect("runtime");
        let start = runtime.take_process_starts().pop().unwrap();
        for event in [
            ProcessEvent::Stdout(b"a".to_vec()),
            ProcessEvent::Exit(Some(0)),
        ] {
            runtime
                .call(|lua| dispatch_process(lua, start.id, event))
                .unwrap();
        }
    }

    fn view_requests(source: &str) -> (Runtime, Vec<ViewRequest>) {
        let loaded = eval(source);
        assert_eq!(loaded.errors, Vec::<String>::new(), "{source}");
        let runtime = loaded.runtime.expect("runtime");
        let requests = runtime.take_view_requests();
        (runtime, requests)
    }

    #[test]
    fn view_open_queues_requests_without_opening() {
        let source = r#"
            local chat = kugutsu.view.open({ kind = "chat", title = "Claude Code", icon = "chat" })
            chat:set_title("Refactor")
            chat:close()
            kugutsu.view.open({ kind = "terminal", cmd = { "claude", "--resume", "x" }, cwd = "~/src" })
            kugutsu.view.open({ kind = "terminal" })"#;
        let paths = Paths::new("/cfg/init.lua".into(), None, Some("/home/me".into()));
        let loaded = evaluate_with(source, "init.lua", Some(&paths));
        assert_eq!(loaded.errors, Vec::<String>::new());
        let runtime = loaded.runtime.expect("runtime");
        let requests = runtime.take_view_requests();
        let chat = 0;
        assert_eq!(
            requests,
            [
                ViewRequest::Open {
                    id: chat,
                    spec: ViewSpec {
                        kind: ViewKind::Chat,
                        title: Some("Claude Code".into()),
                        icon: Some(Icon::Chat),
                    },
                },
                ViewRequest::SetTitle {
                    id: chat,
                    title: "Refactor".into(),
                },
                ViewRequest::Close { id: chat },
                ViewRequest::Open {
                    id: 1,
                    spec: ViewSpec {
                        kind: ViewKind::Terminal {
                            program: Some(("claude".into(), vec!["--resume".into(), "x".into()])),
                            cwd: Some("/home/me/src".into()),
                        },
                        title: None,
                        icon: None,
                    },
                },
                ViewRequest::Open {
                    id: 2,
                    spec: ViewSpec {
                        kind: ViewKind::Terminal {
                            program: None,
                            cwd: None,
                        },
                        title: None,
                        icon: None,
                    },
                },
            ]
        );
        // 取り出した分はキューから消える
        assert!(runtime.take_view_requests().is_empty());
    }

    #[test]
    fn view_open_rejects_invalid_arguments() {
        let open = "init.lua:1: kugutsu.view.open";
        let cases = [
            (
                "kugutsu.view.open()",
                format!("{open}: opts: expected table, got nil"),
            ),
            (
                r#"kugutsu.view.open("chat")"#,
                format!("{open}: opts: expected table, got string"),
            ),
            (
                "kugutsu.view.open({})",
                format!("{open}: opts.kind: expected \"chat\" or \"terminal\", got nil"),
            ),
            (
                r#"kugutsu.view.open({ kind = "web" })"#,
                format!("{open}: opts.kind: expected \"chat\" or \"terminal\", got \"web\""),
            ),
            (
                r#"kugutsu.view.open({ kind = "chat", title = 1 })"#,
                format!("{open}: opts.title: expected string, got number"),
            ),
            (
                r#"kugutsu.view.open({ kind = "chat", icon = 1 })"#,
                format!("{open}: opts.icon: expected string, got number"),
            ),
            (
                r#"kugutsu.view.open({ kind = "chat", icon = "claude" })"#,
                format!(
                    "{open}: opts.icon: unknown icon 'claude' (expected one of: chat, terminal)"
                ),
            ),
            (
                r#"kugutsu.view.open({ kind = "chat", on_close = "x" })"#,
                format!("{open}: opts.on_close: expected function, got string"),
            ),
            (
                r#"kugutsu.view.open({ kind = "chat", foo = 1 })"#,
                format!("{open}: opts: unknown key 'foo'"),
            ),
            (
                r#"kugutsu.view.open({ kind = "chat", [1] = 1 })"#,
                format!("{open}: opts: unknown key of type number"),
            ),
            (
                r#"kugutsu.view.open({ kind = "chat", cmd = { "ls" } })"#,
                format!("{open}: opts.cmd: only allowed with kind = \"terminal\""),
            ),
            (
                r#"kugutsu.view.open({ kind = "chat", cwd = "/" })"#,
                format!("{open}: opts.cwd: only allowed with kind = \"terminal\""),
            ),
            (
                r#"kugutsu.view.open({ kind = "terminal", cmd = {} })"#,
                format!(
                    "{open}: opts.cmd: expected a non-empty list of strings, got an empty table"
                ),
            ),
            (
                r#"kugutsu.view.open({ kind = "terminal", cmd = { "ls", "caf\xe9" } })"#,
                format!("{open}: opts.cmd[2]: expected UTF-8 text"),
            ),
            (
                r#"kugutsu.view.open({ kind = "terminal", cwd = 1 })"#,
                format!("{open}: opts.cwd: expected string, got number"),
            ),
            (
                r#"kugutsu.view.open({ kind = "terminal", cwd = "/tmp/caf\xe9" })"#,
                format!("{open}: opts.cwd: expected UTF-8 text"),
            ),
            (
                r#"kugutsu.view.open({ kind = "terminal", cwd = "~/caf\xe9" })"#,
                format!("{open}: opts.cwd: expected UTF-8 text"),
            ),
            (
                r#"local view = kugutsu.view.open({ kind = "chat" })
                view:set_title()"#,
                "init.lua:2: kugutsu.view: set_title: expected string, got nil".to_string(),
            ),
            (
                r#"local view = kugutsu.view.open({ kind = "chat" })
                view:set_title(1)"#,
                "init.lua:2: kugutsu.view: set_title: expected string, got number".to_string(),
            ),
        ];
        for (source, expected) in cases {
            eval_err(source, &expected);
        }
    }

    #[test]
    fn view_set_agent_queues_requests() {
        let (runtime, requests) = view_requests(
            r#"local v = kugutsu.view.open({ kind = "chat" })
            v:set_agent({ kind = "Claude Code", state = "working" })
            v:set_agent({ kind = "Claude Code", state = "blocked" })
            v:set_agent({ kind = "Codex", state = "idle" })
            v:set_agent(nil)
            v:set_agent()
            closing = kugutsu.view.open({ kind = "chat" })
            closing:close()
            closing:set_agent({ kind = "Claude Code", state = "idle" })"#,
        );
        let agent = |kind: &str, state| {
            Some(ReportedAgent {
                kind: kind.into(),
                state,
            })
        };
        let chat_spec = ViewSpec {
            kind: ViewKind::Chat,
            title: None,
            icon: None,
        };
        assert_eq!(
            requests,
            [
                ViewRequest::Open {
                    id: 0,
                    spec: chat_spec.clone(),
                },
                ViewRequest::SetAgent {
                    id: 0,
                    agent: agent("Claude Code", AgentState::Working),
                },
                ViewRequest::SetAgent {
                    id: 0,
                    agent: agent("Claude Code", AgentState::Blocked),
                },
                ViewRequest::SetAgent {
                    id: 0,
                    agent: agent("Codex", AgentState::Idle),
                },
                ViewRequest::SetAgent { id: 0, agent: None },
                ViewRequest::SetAgent { id: 0, agent: None },
                ViewRequest::Open {
                    id: 1,
                    spec: chat_spec,
                },
                // close は積むだけなので、閉じ終わるまでは後の set_agent も積まれる
                ViewRequest::Close { id: 1 },
                ViewRequest::SetAgent {
                    id: 1,
                    agent: agent("Claude Code", AgentState::Idle),
                },
            ]
        );
        // 閉じたビューへの set_agent は積まない
        runtime.call(|lua| dispatch_view_close(lua, 1)).unwrap();
        runtime
            .call(|lua| {
                lua.load(r#"closing:set_agent({ kind = "Codex", state = "working" })"#)
                    .exec()
            })
            .unwrap();
        assert!(runtime.take_view_requests().is_empty());
    }

    #[test]
    fn view_set_agent_rejects_invalid_arguments() {
        let set_agent = "init.lua:2: kugutsu.view: set_agent";
        let states = r#"expected "working", "blocked" or "idle""#;
        let cases = [
            (
                "1",
                format!("{set_agent}: expected table or nil, got number"),
            ),
            (
                r#""working""#,
                format!("{set_agent}: expected table or nil, got string"),
            ),
            (
                "true",
                format!("{set_agent}: expected table or nil, got boolean"),
            ),
            (
                r#"{ state = "working" }"#,
                format!("{set_agent}: kind: expected a non-empty string, got nil"),
            ),
            (
                r#"{ kind = 1, state = "working" }"#,
                format!("{set_agent}: kind: expected a non-empty string, got number"),
            ),
            (
                r#"{ kind = "", state = "working" }"#,
                format!("{set_agent}: kind: expected a non-empty string, got an empty string"),
            ),
            (
                r#"{ kind = "Claude Code" }"#,
                format!("{set_agent}: state: {states}, got nil"),
            ),
            (
                r#"{ kind = "Claude Code", state = 1 }"#,
                format!("{set_agent}: state: {states}, got number"),
            ),
            (
                r#"{ kind = "Claude Code", state = "done" }"#,
                format!("{set_agent}: state: {states}, got \"done\""),
            ),
            (
                r#"{ kind = "Claude Code", state = "busy" }"#,
                format!("{set_agent}: state: {states}, got \"busy\""),
            ),
            (
                r#"{ kind = "Claude Code", state = "idle", foo = 1 }"#,
                format!("{set_agent}: unknown key 'foo'"),
            ),
            (
                r#"{ kind = "Claude Code", state = "idle", [1] = 1 }"#,
                format!("{set_agent}: unknown key of type number"),
            ),
        ];
        for (agent, expected) in cases {
            let source = format!(
                "local view = kugutsu.view.open({{ kind = \"chat\" }})\nview:set_agent({agent})"
            );
            eval_err(&source, &expected);
        }
        // `view.set_agent(...)` と書くと agent が nil になり、黙って外れてしまうのでエラーにする
        eval_err(
            r#"local view = kugutsu.view.open({ kind = "chat" })
            view.set_agent({ kind = "Claude Code", state = "working" })"#,
            "init.lua:2: kugutsu.view: set_agent: call it as view:set_agent(agent)",
        );
    }

    #[test]
    fn view_set_agent_errors_can_be_caught() {
        let (_, requests) = view_requests(
            r#"local view = kugutsu.view.open({ kind = "chat" })
            local ok, err = pcall(view.set_agent, view, { kind = "x", state = "done" })
            assert(not ok)
            assert(err:find("set_agent", 1, true))"#,
        );
        assert!(
            !requests
                .iter()
                .any(|request| matches!(request, ViewRequest::SetAgent { .. }))
        );
    }

    #[test]
    fn view_errors_can_be_caught() {
        let (_, requests) = view_requests(
            r#"local ok, err = pcall(kugutsu.view.open, { kind = 1 })
            assert(not ok)
            assert(err:find("kugutsu.view.open", 1, true))"#,
        );
        assert!(requests.is_empty());
    }

    #[test]
    fn view_close_callback_is_called_once() {
        let (runtime, requests) = view_requests(
            r#"closed = 0
            view = kugutsu.view.open({ kind = "chat", on_close = function() closed = closed + 1 end })
            kugutsu.view.open({ kind = "chat" })"#,
        );
        assert_eq!(requests.len(), 2);
        runtime.call(|lua| dispatch_view_close(lua, 0)).unwrap();
        assert_eq!(global(&runtime, "closed"), 1);
        // 閉じた後は何もしない
        runtime.call(|lua| dispatch_view_close(lua, 0)).unwrap();
        assert_eq!(global(&runtime, "closed"), 1);
        runtime
            .call(|lua| lua.load(r#"view:set_title("x"); view:close()"#).exec())
            .unwrap();
        assert!(runtime.take_view_requests().is_empty());
        // on_close の無いビュー・知らないビュー
        runtime.call(|lua| dispatch_view_close(lua, 1)).unwrap();
        runtime.call(|lua| dispatch_view_close(lua, 99)).unwrap();
    }

    #[test]
    fn on_close_can_use_the_view_api() {
        let (runtime, _) = view_requests(
            r#"other = kugutsu.view.open({ kind = "chat" })
            kugutsu.view.open({ kind = "chat", on_close = function()
                other:set_title("moved")
                other:close()
                kugutsu.view.open({ kind = "chat", title = "again" })
            end })"#,
        );
        runtime.call(|lua| dispatch_view_close(lua, 1)).unwrap();
        let requests = runtime.take_view_requests();
        assert_eq!(
            requests,
            [
                ViewRequest::SetTitle {
                    id: 0,
                    title: "moved".into()
                },
                ViewRequest::Close { id: 0 },
                ViewRequest::Open {
                    id: 2,
                    spec: ViewSpec {
                        kind: ViewKind::Chat,
                        title: Some("again".into()),
                        icon: None,
                    },
                },
            ]
        );
    }

    #[test]
    fn view_open_is_callable_from_callbacks() {
        let (runtime, scheduled) = timers(
            r#"kugutsu.timer.after(1, function() kugutsu.view.open({ kind = "chat" }) end)"#,
        );
        assert!(runtime.take_view_requests().is_empty());
        fire(&runtime, scheduled[0].0).unwrap();
        assert_eq!(runtime.take_view_requests().len(), 1);
    }

    /// チャットビューのハンドル（`view:append` など）。
    mod chat {
        use super::*;
        use crate::chat::{
            Ask, AskAnswer, AskChoice, AskOption, AskRequest, Attachment, ChatChange, ChatEvent,
            ChatItem, CompletionItem, Dropdown, DropdownOption, Header, ToolCall, ToolStatus,
            Trigger, Working,
        };
        use crate::config::view::{ViewId, dispatch_chat_event};

        /// `source` を評価し、チャットビュー 0 への変更だけを取り出す。
        fn chat_changes(source: &str) -> (Runtime, Vec<ChatChange>) {
            let (runtime, requests) = view_requests(source);
            (runtime, changes_of(requests))
        }

        fn changes_of(requests: Vec<ViewRequest>) -> Vec<ChatChange> {
            requests
                .into_iter()
                .filter_map(|request| match request {
                    ViewRequest::Chat { id: 0, change } => Some(change),
                    _ => None,
                })
                .collect()
        }

        /// `source` を実行したときのエラー（`init.lua:N: ...`）。
        fn chat_error(source: &str) -> String {
            let loaded = eval(source);
            assert_eq!(loaded.errors.len(), 1, "{source}: {:?}", loaded.errors);
            loaded.errors[0].clone()
        }

        fn run(runtime: &Runtime, source: &str) {
            runtime
                .call(|lua| lua.load(source).set_name("=test").exec())
                .unwrap();
        }

        fn dispatch(runtime: &Runtime, id: ViewId, event: ChatEvent) {
            runtime
                .call(|lua| dispatch_chat_event(lua, id, event))
                .unwrap();
        }

        fn text(runtime: &Runtime, expression: &str) -> String {
            let mut value = String::new();
            runtime
                .call(|lua| {
                    value = lua.load(format!("return {expression}")).eval()?;
                    Ok(())
                })
                .unwrap();
            value
        }

        fn tool(status: ToolStatus, output: Option<&str>) -> ChatItem {
            ChatItem::Tool(ToolCall {
                name: "Read".into(),
                summary: Some("a.rs".into()),
                status,
                output: output.map(Into::into),
                links: vec![],
            })
        }

        const OPEN: &str = r#"view = kugutsu.view.open({ kind = "chat" })"#;

        #[test]
        fn append_returns_ids_and_queues_changes() {
            let (runtime, changes) = chat_changes(&format!(
                r#"{OPEN}
                a = view:append({{ type = "assistant", text = "hi" }})
                b = view:append({{ type = "user", text = "yo" }})"#
            ));
            assert_eq!((global(&runtime, "a"), global(&runtime, "b")), (0, 1));
            assert_eq!(
                changes[0],
                ChatChange::Append {
                    item_id: 0,
                    item: ChatItem::Assistant("hi".into()),
                }
            );
            assert!(matches!(changes[1], ChatChange::Append { item_id: 1, .. }));
        }

        #[test]
        fn update_merges_fields_into_the_item() {
            let (runtime, changes) = chat_changes(&format!(
                r#"{OPEN}
                local item = {{ type = "tool", name = "Read", summary = "a.rs" }}
                t = view:append(item)
                item.name = "changed later"
                view:update(t, {{ status = "done" }})
                view:update(t, {{ output = "312 lines" }})"#
            ));
            assert_eq!(global(&runtime, "t"), 0);
            assert_eq!(
                changes[1..],
                [
                    ChatChange::Set {
                        item_id: 0,
                        item: tool(ToolStatus::Done, None),
                    },
                    ChatChange::Set {
                        item_id: 0,
                        item: tool(ToolStatus::Done, Some("312 lines")),
                    },
                ]
            );
        }

        #[test]
        fn failed_updates_change_nothing() {
            let (runtime, _) = chat_changes(&format!(
                r#"{OPEN}
                t = view:append({{ type = "tool", name = "Read", summary = "a.rs" }})"#
            ));
            let result = runtime.call(|lua| {
                lua.load(r#"view:update(t, { status = "bad" })"#)
                    .set_name("=test")
                    .exec()
            });
            assert!(result.unwrap_err().contains("item.status"));
            assert!(runtime.take_view_requests().is_empty());
            run(&runtime, r#"view:update(t, { output = "x" })"#);
            assert_eq!(
                changes_of(runtime.take_view_requests()),
                [ChatChange::Set {
                    item_id: 0,
                    item: tool(ToolStatus::Running, Some("x")),
                }]
            );
        }

        #[test]
        fn update_rejects_types_and_unknown_items() {
            let update = "init.lua:3: kugutsu.view: update";
            let cases = [
                (
                    r#"view:update(t, { type = "user" })"#,
                    format!("{update}: fields.type: cannot be changed"),
                ),
                (
                    r#"view:update(9, { name = "x" })"#,
                    format!("{update}: unknown item 9"),
                ),
                (
                    r#"view:update("x", { name = "x" })"#,
                    format!("{update}: item: expected an item id, got string"),
                ),
                (
                    r#"view:update(t, "x")"#,
                    format!("{update}: fields: expected a table, got string"),
                ),
            ];
            for (call, expected) in cases {
                let source =
                    format!("{OPEN}\nt = view:append({{ type = \"tool\", name = \"x\" }})\n{call}");
                assert_eq!(chat_error(&source), expected, "{call}");
            }
        }

        #[test]
        fn clear_forgets_the_items() {
            let (_, changes) = chat_changes(&format!(
                r#"{OPEN}
                t = view:append({{ type = "assistant", text = "a" }})
                view:clear()
                assert(not pcall(view.update, view, t, {{ text = "b" }}))
                n = view:append({{ type = "assistant", text = "c" }})
                assert(n == 1)"#
            ));
            assert_eq!(changes[1], ChatChange::Clear);
            assert_eq!(changes.len(), 3);
        }

        #[test]
        fn header_and_working() {
            let (_, changes) = chat_changes(&format!(
                r#"{OPEN}
                view:set_header({{ title = "Refactor", context = 0.5 }})
                view:set_header(nil)
                view:set_working({{ label = "Bash" }})
                view:set_working(nil)"#
            ));
            assert_eq!(
                changes,
                [
                    ChatChange::Header(Some(Header {
                        title: "Refactor".into(),
                        directory: None,
                        branch: None,
                        context: Some(0.5),
                        links: vec![],
                    })),
                    ChatChange::Header(None),
                    ChatChange::Working(Some(Working {
                        label: "Bash".into(),
                        detail: None,
                        elapsed: None,
                    })),
                    ChatChange::Working(None),
                ]
            );
        }

        #[test]
        fn completions_replace_the_candidates_of_a_trigger() {
            let (_, changes) = chat_changes(&format!(
                r#"{OPEN}
                view:set_completions("/", {{ {{ label = "compact", detail = "Summarize" }}, "review" }})
                view:set_completions("@", nil)"#
            ));
            assert_eq!(
                changes,
                [
                    ChatChange::Completions {
                        trigger: Trigger::Command,
                        items: vec![
                            CompletionItem {
                                label: "compact".into(),
                                detail: Some("Summarize".into()),
                            },
                            CompletionItem {
                                label: "review".into(),
                                detail: None,
                            },
                        ],
                    },
                    ChatChange::Completions {
                        trigger: Trigger::File,
                        items: vec![],
                    },
                ]
            );
        }

        #[test]
        fn attach_adds_chips() {
            let (_, changes) = chat_changes(&format!(
                r#"{OPEN}
                view:attach("main.rs")
                view:attach({{ label = "main.rs:3-5", value = "src/main.rs#L3-5" }})"#
            ));
            assert_eq!(
                changes,
                [
                    ChatChange::Attach(Attachment {
                        label: "main.rs".into(),
                        value: "main.rs".into(),
                    }),
                    ChatChange::Attach(Attachment {
                        label: "main.rs:3-5".into(),
                        value: "src/main.rs#L3-5".into(),
                    }),
                ]
            );
        }

        #[test]
        fn set_dropdowns_replaces_the_dropdowns() {
            let (_, changes) = chat_changes(&format!(
                r#"{OPEN}
                view:set_dropdowns({{ {{ id = "mode", options = {{ "default", "plan" }}, selected = "plan" }} }})
                view:set_dropdowns({{}})
                view:set_dropdowns(nil)"#
            ));
            assert_eq!(
                changes,
                [
                    ChatChange::Dropdowns(vec![Dropdown {
                        id: "mode".into(),
                        options: vec![
                            DropdownOption {
                                value: "default".into(),
                                label: "default".into(),
                            },
                            DropdownOption {
                                value: "plan".into(),
                                label: "plan".into(),
                            },
                        ],
                        selected: 1,
                        key: None,
                        cycle_key: None,
                    }]),
                    ChatChange::Dropdowns(vec![]),
                    ChatChange::Dropdowns(vec![]),
                ]
            );
        }

        #[test]
        fn invalid_arguments_are_errors() {
            let prefix = "init.lua:2: kugutsu.view";
            let cases = [
                (
                    r#"view:set_completions("x", {})"#,
                    format!(r#"{prefix}: set_completions: trigger: expected "/" or "@", got "x""#),
                ),
                // `view.set_completions` だと trigger に items が入る
                (
                    r#"view.set_completions("@", {})"#,
                    format!(
                        r#"{prefix}: set_completions: trigger: expected "/" or "@", got table"#
                    ),
                ),
                (
                    r#"view:set_completions("@", { "" })"#,
                    format!("{prefix}: set_completions: items[1]: must not be empty"),
                ),
                (
                    "view:attach(nil)",
                    format!("{prefix}: attach: attachment: expected a string or a table, got nil"),
                ),
                // `view.attach` だと attachment が nil になる
                (
                    r#"view.attach("x")"#,
                    format!("{prefix}: attach: attachment: expected a string or a table, got nil"),
                ),
                (
                    r#"view:attach({ label = "" })"#,
                    format!("{prefix}: attach: attachment.label: must not be empty"),
                ),
                (
                    r#"view:set_dropdowns({ { id = "mode", options = {} } })"#,
                    format!("{prefix}: set_dropdowns: dropdowns[1].options: must not be empty"),
                ),
                // `view.set_dropdowns` だと dropdowns が nil になり、黙って消えてしまう
                (
                    r#"view.set_dropdowns({ { id = "mode", options = { "plan" } } })"#,
                    format!("{prefix}: set_dropdowns: call it as view:set_dropdowns(dropdowns)"),
                ),
                (
                    r#"view:append({ type = "x" })"#,
                    format!(
                        "{prefix}: append: item.type: unknown type 'x' \
                         (expected one of: user, assistant, tool, diff, todo)"
                    ),
                ),
                (
                    "view:set_header({})",
                    format!("{prefix}: set_header: header.title: missing"),
                ),
                (
                    "view:set_working({ label = 1 })",
                    format!("{prefix}: set_working: working.label: expected string, got number"),
                ),
                (
                    r#"view:ask({ title = "t", options = { { label = "a" } } })"#,
                    format!("{prefix}: ask: callback: expected function, got nil"),
                ),
                (
                    r#"view:ask({ title = "t", options = {} }, function() end)"#,
                    format!("{prefix}: ask: request.options: expected 1 to 9 options, got 0"),
                ),
            ];
            for (call, expected) in cases {
                assert_eq!(chat_error(&format!("{OPEN}\n{call}")), expected, "{call}");
            }
        }

        #[test]
        fn asks_queue_and_can_be_cancelled() {
            let (runtime, changes) = chat_changes(&format!(
                r#"{OPEN}
                a = view:ask({{ title = "t", header = "Auth method",
                    options = {{ {{ label = "Allow" }} }} }}, function() end)
                b = view:ask({{ title = "u", body = "Plan **now**",
                    options = {{ {{ label = "Deny", message = true }} }} }},
                    function() end)
                view:cancel_ask(a)
                view:cancel_ask(a)
                view:cancel_ask(99)
                view:cancel_ask(nil)"#
            ));
            assert_eq!((global(&runtime, "a"), global(&runtime, "b")), (0, 1));
            assert_eq!(
                changes,
                [
                    ChatChange::Ask {
                        ask_id: 0,
                        ask: AskRequest::One(Ask {
                            title: "t".into(),
                            header: Some("Auth method".into()),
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
                        }),
                    },
                    ChatChange::Ask {
                        ask_id: 1,
                        ask: AskRequest::One(Ask {
                            title: "u".into(),
                            header: None,
                            tool: None,
                            input: None,
                            description: None,
                            body: Some("Plan **now**".into()),
                            multiple: false,
                            options: vec![AskOption {
                                label: "Deny".into(),
                                message: true,
                                description: None,
                            }],
                        }),
                    },
                    ChatChange::CancelAsk(0),
                ]
            );
        }

        #[test]
        fn closed_views_ignore_the_chat_methods() {
            let (runtime, _) = view_requests(OPEN);
            runtime.call(|lua| dispatch_view_close(lua, 0)).unwrap();
            run(
                &runtime,
                r#"
                assert(view:append({ type = "assistant", text = "a" }) == nil)
                view:update(0, { text = "b" })
                view:clear()
                view:set_header({ title = "t" })
                view:set_working({ label = "x" })
                assert(view:ask({ title = "t", options = { { label = "a" } } }, function() end) == nil)
                view:cancel_ask(0)
                view:set_completions("/", { "compact" })
                view:attach("main.rs")
                view:set_dropdowns({ { id = "mode", options = { "plan" } } })"#,
            );
            assert!(runtime.take_view_requests().is_empty());
        }

        #[test]
        fn terminal_views_have_no_chat_methods() {
            let source = r#"view = kugutsu.view.open({ kind = "terminal" })
            view:append({ type = "assistant", text = "a" })"#;
            assert_eq!(
                chat_error(source),
                "init.lua:2: kugutsu.view: append: not a chat view"
            );
            let source = r#"view = kugutsu.view.open({ kind = "terminal" })
            view:set_completions("/", {})"#;
            assert_eq!(
                chat_error(source),
                "init.lua:2: kugutsu.view: set_completions: not a chat view"
            );
            let source = r#"view = kugutsu.view.open({ kind = "terminal" })
            view:attach("main.rs")"#;
            assert_eq!(
                chat_error(source),
                "init.lua:2: kugutsu.view: attach: not a chat view"
            );
            let source = r#"view = kugutsu.view.open({ kind = "terminal" })
            view:set_dropdowns({})"#;
            assert_eq!(
                chat_error(source),
                "init.lua:2: kugutsu.view: set_dropdowns: not a chat view"
            );
        }

        #[test]
        fn chat_callbacks_are_only_for_chat_views() {
            for name in ["on_submit", "on_interrupt", "on_link", "on_select"] {
                let source = format!(
                    r#"kugutsu.view.open({{ kind = "terminal", {name} = function() end }})"#
                );
                assert_eq!(
                    chat_error(&source),
                    format!(
                        "init.lua:1: kugutsu.view.open: opts.{name}: only allowed with kind = \"chat\""
                    )
                );
                let source = format!(r#"kugutsu.view.open({{ kind = "chat", {name} = 1 }})"#);
                assert_eq!(
                    chat_error(&source),
                    format!(
                        "init.lua:1: kugutsu.view.open: opts.{name}: expected function, got number"
                    )
                );
            }
        }

        #[test]
        fn events_call_the_callbacks() {
            let (runtime, _) = view_requests(
                r#"log = ""
                view = kugutsu.view.open({
                  kind = "chat",
                  on_submit = function(text) log = log .. "submit:" .. text .. ";" end,
                  on_interrupt = function() log = log .. "interrupt;" end,
                  on_link = function(item, label) log = log .. "link:" .. tostring(item) .. ":" .. label .. ";" end,
                  on_select = function(id, value) log = log .. "select:" .. id .. "=" .. value .. ";" end,
                })
                kugutsu.view.open({ kind = "chat" })"#,
            );
            let select = || ChatEvent::Select {
                dropdown: "mode".into(),
                value: "plan".into(),
            };
            dispatch(
                &runtime,
                0,
                ChatEvent::Submit {
                    text: "hi".into(),
                    attachments: vec![],
                },
            );
            // 引数 1 つの on_submit は、チップがあっても今まで通り本文だけを受け取る
            dispatch(
                &runtime,
                0,
                ChatEvent::Submit {
                    text: "yo".into(),
                    attachments: vec![Attachment {
                        label: "a".into(),
                        value: "a".into(),
                    }],
                },
            );
            dispatch(&runtime, 0, ChatEvent::Interrupt);
            let link = |item| ChatEvent::Link {
                item,
                label: "Open".into(),
            };
            dispatch(&runtime, 0, link(Some(3)));
            dispatch(&runtime, 0, link(None));
            dispatch(&runtime, 0, select());
            // コールバックの無いビュー・知らないビューは何もしない
            dispatch(&runtime, 1, ChatEvent::Interrupt);
            dispatch(&runtime, 1, select());
            dispatch(&runtime, 9, ChatEvent::Interrupt);
            assert_eq!(
                text(&runtime, "log"),
                "submit:hi;submit:yo;interrupt;link:3:Open;link:nil:Open;select:mode=plan;"
            );
        }

        #[test]
        fn submit_passes_the_attachments_in_order() {
            let (runtime, _) = view_requests(
                r#"log = ""
                view = kugutsu.view.open({
                  kind = "chat",
                  on_submit = function(text, attachments)
                    log = log .. "[" .. text .. "]" .. #attachments
                    for _, attachment in ipairs(attachments) do
                      local keys = {}
                      for key in pairs(attachment) do table.insert(keys, key) end
                      table.sort(keys)
                      log = log .. ";" .. attachment.label .. "=" .. attachment.value
                        .. "(" .. table.concat(keys, ",") .. ")"
                    end
                    log = log .. "|"
                  end,
                })"#,
            );
            let attachment = |label: &str, value: &str| Attachment {
                label: label.into(),
                value: value.into(),
            };
            dispatch(
                &runtime,
                0,
                ChatEvent::Submit {
                    text: "hi".into(),
                    attachments: vec![],
                },
            );
            // 本文が空でもチップだけで届く
            dispatch(
                &runtime,
                0,
                ChatEvent::Submit {
                    text: "".into(),
                    attachments: vec![attachment("b.rs", "src/b.rs"), attachment("a.rs", "")],
                },
            );
            assert_eq!(
                text(&runtime, "log"),
                "[hi]0|[]2;b.rs=src/b.rs(label,value);a.rs=(label,value)|"
            );
        }

        #[test]
        fn answers_call_the_ask_callback_once() {
            let (runtime, _) = view_requests(&format!(
                r#"{OPEN}
                log = ""
                local function ask(name)
                  return view:ask({{ title = name, options = {{ {{ label = "a" }}, {{ label = "b" }} }} }},
                    function(option, message)
                      log = log .. name .. ":" .. option .. ":" .. tostring(message) .. ";"
                    end)
                end
                first = ask("first")
                second = ask("second")
                third = ask("third")"#
            ));
            let answer = |ask, option, message: Option<&str>| ChatEvent::Answer {
                ask,
                choice: AskChoice::One(option),
                message: message.map(Into::into),
            };
            dispatch(&runtime, 0, answer(0, 2, None));
            // 答えた後の cancel_ask では呼ばない
            run(&runtime, "view:cancel_ask(first)");
            dispatch(&runtime, 0, answer(0, 1, None));
            dispatch(&runtime, 0, answer(1, 1, Some("why")));
            // cancel_ask の後に届いた答えでは呼ばない
            run(&runtime, "view:cancel_ask(third)");
            dispatch(&runtime, 0, answer(2, 1, None));
            assert_eq!(text(&runtime, "log"), "first:2:nil;second:1:why;");
        }

        #[test]
        fn multiple_answers_pass_a_list_of_options() {
            let (runtime, _) = view_requests(&format!(
                r#"{OPEN}
                log = ""
                local function ask(name)
                  return view:ask({{ title = name, multiple = true,
                                     options = {{ {{ label = "a" }}, {{ label = "b" }}, {{ label = "c" }} }} }},
                    function(options, message)
                      local picked = {{}}
                      for _, option in ipairs(options) do
                        table.insert(picked, math.type(option) .. option)
                      end
                      log = log .. name .. ":" .. type(options) .. #options .. ":"
                        .. table.concat(picked, ",") .. ":" .. tostring(message) .. ";"
                    end)
                end
                ask("first")
                ask("second")"#
            ));
            let answer = |ask, options: &[usize], message: Option<&str>| ChatEvent::Answer {
                ask,
                choice: AskChoice::Many(options.to_vec()),
                message: message.map(Into::into),
            };
            dispatch(&runtime, 0, answer(0, &[1, 3], None));
            dispatch(&runtime, 0, answer(1, &[2], Some("why")));
            assert_eq!(
                text(&runtime, "log"),
                "first:table2:integer1,integer3:nil;second:table1:integer2:why;"
            );
        }

        #[test]
        fn asks_with_questions_queue_as_one_request() {
            let (runtime, changes) = chat_changes(&format!(
                r#"{OPEN}
                a = view:ask({{ questions = {{
                    {{ header = "Color", title = "Which color?", options = {{ {{ label = "Red" }} }} }},
                    {{ title = "Which fruit?", multiple = true, options = {{ {{ label = "Apple" }} }} }},
                  }} }}, function() end)
                view:cancel_ask(a)"#
            ));
            assert_eq!(global(&runtime, "a"), 0);
            let question = |title: &str, header: Option<&str>, multiple, label: &str| Ask {
                title: title.into(),
                header: header.map(Into::into),
                tool: None,
                input: None,
                description: None,
                body: None,
                multiple,
                options: vec![AskOption {
                    label: label.into(),
                    message: false,
                    description: None,
                }],
            };
            assert_eq!(
                changes,
                [
                    ChatChange::Ask {
                        ask_id: 0,
                        ask: AskRequest::Questions(vec![
                            question("Which color?", Some("Color"), false, "Red"),
                            question("Which fruit?", None, true, "Apple"),
                        ]),
                    },
                    ChatChange::CancelAsk(0),
                ]
            );
        }

        #[test]
        fn answers_to_questions_call_the_callback_once_with_a_list() {
            let (runtime, _) = view_requests(&format!(
                r#"{OPEN}
                log = ""
                local function show(answer)
                  local text = tostring(answer.option)
                  if answer.options then
                    local options = {{}}
                    for _, option in ipairs(answer.options) do
                      table.insert(options, math.type(option) .. option)
                    end
                    text = "{{" .. table.concat(options, ",") .. "}}"
                  else
                    text = math.type(answer.option) .. text
                  end
                  local keys = 0
                  for _ in pairs(answer) do keys = keys + 1 end
                  return text .. ":" .. tostring(answer.message) .. ":" .. keys
                end
                local function ask(name)
                  return view:ask({{ questions = {{
                      {{ title = "q1", options = {{ {{ label = "a" }}, {{ label = "b" }} }} }},
                      {{ title = "q2", multiple = true,
                         options = {{ {{ label = "a" }}, {{ label = "b" }}, {{ label = "c" }} }} }},
                    }} }},
                    function(answers, extra)
                      local shown = {{}}
                      for _, answer in ipairs(answers) do table.insert(shown, show(answer)) end
                      log = log .. name .. ":" .. #answers .. ":" .. table.concat(shown, "|")
                        .. ":" .. tostring(extra) .. ";"
                    end)
                end
                first = ask("first")
                second = ask("second")
                third = ask("third")"#
            ));
            let answers = |ask, message: Option<&str>| ChatEvent::AnswerQuestions {
                ask,
                answers: vec![
                    AskAnswer {
                        choice: AskChoice::One(2),
                        message: None,
                    },
                    AskAnswer {
                        choice: AskChoice::Many(vec![1, 3]),
                        message: message.map(Into::into),
                    },
                ],
            };
            dispatch(&runtime, 0, answers(0, Some("why")));
            // 答えた後の答えと cancel_ask では呼ばない
            dispatch(&runtime, 0, answers(0, None));
            run(&runtime, "view:cancel_ask(first)");
            dispatch(&runtime, 0, answers(1, None));
            // cancel_ask の後や、知らない番号の答えでは呼ばない
            run(&runtime, "view:cancel_ask(third)");
            dispatch(&runtime, 0, answers(2, None));
            dispatch(&runtime, 0, answers(99, None));
            assert_eq!(
                text(&runtime, "log"),
                "first:2:integer2:nil:1|{integer1,integer3}:why:2:nil;\
                 second:2:integer2:nil:1|{integer1,integer3}:nil:1:nil;"
            );
        }

        #[test]
        fn callbacks_can_use_the_view_api() {
            let (runtime, _) = view_requests(
                r#"view = kugutsu.view.open({ kind = "chat", on_submit = function(text)
                  view:append({ type = "user", text = text })
                  view:ask({ title = "t", options = { { label = "a" } } }, function()
                    view:append({ type = "assistant", text = "answered" })
                    view:ask({ title = "again", options = { { label = "a" } } }, function() end)
                  end)
                end })"#,
            );
            dispatch(
                &runtime,
                0,
                ChatEvent::Submit {
                    text: "hi".into(),
                    attachments: vec![],
                },
            );
            let changes = changes_of(runtime.take_view_requests());
            assert!(matches!(changes[0], ChatChange::Append { item_id: 0, .. }));
            assert!(matches!(changes[1], ChatChange::Ask { ask_id: 0, .. }));
            dispatch(
                &runtime,
                0,
                ChatEvent::Answer {
                    ask: 0,
                    choice: AskChoice::One(1),
                    message: None,
                },
            );
            let changes = changes_of(runtime.take_view_requests());
            assert!(matches!(changes[0], ChatChange::Append { item_id: 1, .. }));
            assert!(matches!(changes[1], ChatChange::Ask { ask_id: 1, .. }));
        }
    }

    #[test]
    fn runtime_call_errors_have_no_traceback() {
        let runtime = eval("").runtime.expect("runtime");
        let err = runtime
            .call(|lua| lua.load("error('boom')").set_name("=cb").exec())
            .unwrap_err();
        assert_eq!(err, "cb:1: boom");
    }
}
