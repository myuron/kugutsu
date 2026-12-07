//! ウィンドウのルートビュー。複数のタブを持ち、各タブはターミナルを分割したペインを並べる。
//! タブバーとアクティブなタブのペインを描画する。

use futures::channel::mpsc::UnboundedReceiver;
use gpui::{
    Animation, AnimationExt, AnyElement, App, BoxShadow, Context, ElementId, Entity, FocusHandle,
    Focusable, FontWeight, KeyDownEvent, MouseButton, Render, Rgba, ScrollHandle, SharedString,
    Stateful, Subscription, Svg, Task, Window, deferred, div, point, prelude::*, pulsating_between,
    px, rgb, rgba, svg,
};

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use mlua::Lua;

use crate::agents::{self, AgentState, AgentTracker};
use crate::chat::ChatEvent;
use crate::chat_view::ChatView;
use crate::config::{
    Config, CwdReader, Loaded, ReportedAgent, Runtime, ViewId, ViewKind, ViewRequest, ViewSpec,
    dispatch_chat_event, dispatch_process, dispatch_view_close, fire_timer, run_command,
};
use crate::icons::{Icon, state_icon};
use crate::panes::{Axis, Node, PaneId, Panes};
use crate::sidebar_view::render_section;
use crate::tabs::Tabs;
use crate::tabs::prefix::{Action, Command, KeyOutcome, PrefixKeymap};
use crate::terminal::size::GridSize;
use crate::terminal::{PtyEvent, SpawnOptions, Terminal};
use crate::terminal_view::{TerminalView, TerminalViewEvent};
use crate::theme::{Theme, UiColors};
use crate::ui::{spinning, with_alpha};

/// 起動直後の仮サイズ。最初の描画で表示領域に合わせてリサイズされる。
pub const INITIAL_SIZE: GridSize = GridSize {
    cols: 80,
    rows: 24,
    cell_width: 8.0,
    cell_height: 18.0,
};

const DEFAULT_TITLE: &str = "kugutsu";
/// タイトルの無いターミナルのタブに表示する名前。
const UNTITLED_TERMINAL: &str = "shell";
/// タイトルの無いチャットのタブに表示する名前。
const UNTITLED_CHAT: &str = "chat";
pub(crate) const WORKSPACE_BAR_HEIGHT: f32 = 34.0;
const TAB_BAR_HEIGHT: f32 = 34.0;
/// UI の文字の大きさ（補足・本文・見出し）。
pub(crate) const TEXT_SM: f32 = 11.0;
pub(crate) const TEXT_MD: f32 = 12.0;
pub(crate) const TEXT_LG: f32 = 13.0;
/// blocked のアイコンが点滅する周期（working のスピナーは [`spinning`]）。
const PULSE_PERIOD: Duration = Duration::from_millis(1600);
/// workspace ライン・タブバーの左右の余白と、項目の間隔・角丸。
const BAR_PADDING: f32 = 8.0;
const BAR_ITEM_GAP: f32 = 4.0;
const BAR_ITEM_RADIUS: f32 = 6.0;
/// バーの項目とボタンの高さ（ボタンは正方形）。
const BAR_BUTTON_SIZE: f32 = 24.0;
/// ペインの間とペイン領域の縁の余白、ペインの角丸、ペインの内側の余白。
const PANE_GAP: f32 = 6.0;
const PANE_RADIUS: f32 = 8.0;
const PANE_PADDING: f32 = 6.0;
const STATUS_LINE_HEIGHT: f32 = 26.0;
pub(crate) const SIDEBAR_WIDTH: f32 = 260.0;
/// Agent の状態を調べる間隔。
const AGENT_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// キーマップ一覧の後ろに敷く半透明の背景（RGBA）。
const KEYMAP_BACKDROP: u32 = 0x000000aa;
/// キーマップ一覧のキー列の幅。
const KEYMAP_KEY_COLUMN_WIDTH: f32 = 130.0;
/// which-key の 1 項目（キー＋説明）の幅と、そのうちキー部分の幅。
const WHICH_KEY_ITEM_WIDTH: f32 = 220.0;
const WHICH_KEY_KEY_WIDTH: f32 = 64.0;
/// 浮いたパネルと画面の端・ステータスラインとの間隔。
const OVERLAY_MARGIN: f32 = 8.0;
/// which-key とキーマップ一覧を描く順。ペインの中で deferred にした補完のポップアップやメニュー
/// （priority 0）より上に描き、クリックもこちらが受ける。
const OVERLAY_PRIORITY: usize = 1;

/// ペインの中身。
enum PaneContent {
    Terminal(Entity<TerminalView>),
    /// プラグインが `kugutsu.view.open({ kind = "chat" })` で開いたチャットビュー。
    Chat(Entity<ChatView>),
}

struct Pane {
    content: PaneContent,
    /// プラグインが決めたタイトル。`None` なら中身から決める。
    title: Option<String>,
    /// プラグインが決めたアイコン。`None` なら中身の既定。
    icon: Option<Icon>,
    /// `kugutsu.view.open` で開いたなら、その view id。`reload_config` で `None` にして
    /// Lua から切り離す（新しい Lua state は番号を 0 から振り直す）。
    owner: Option<ViewId>,
    /// プラグインが `view:set_agent` で報告した Agent。ターミナルが検出した Agent より優先する。
    /// `reload_config` で Lua から切り離すときに外す。
    reported_agent: Option<AgentTracker<String>>,
    /// 中身のイベントの購読（ターミナルのタイトルの変化や終了）。
    _subscription: Option<Subscription>,
}

impl Pane {
    /// プラグインが名前もアイコンも決めていない、どのビューのものでもないペイン。
    fn new(content: PaneContent, subscription: Option<Subscription>) -> Self {
        Self {
            content,
            title: None,
            icon: None,
            owner: None,
            reported_agent: None,
            _subscription: subscription,
        }
    }

    fn terminal(&self) -> Option<&Entity<TerminalView>> {
        match &self.content {
            PaneContent::Terminal(view) => Some(view),
            PaneContent::Chat(_) => None,
        }
    }

    fn chat(&self) -> Option<&Entity<ChatView>> {
        match &self.content {
            PaneContent::Chat(view) => Some(view),
            PaneContent::Terminal(_) => None,
        }
    }

    /// ペインで動いている Agent の名前と状態。プラグインが報告した Agent があればそれを、
    /// 無ければターミナルが検出した Agent を返す。
    fn agent<'a>(&'a self, cx: &App) -> Option<(&'a str, AgentState)> {
        if let Some(agent) = &self.reported_agent {
            return Some((&agent.kind, agent.state));
        }
        let agent = self.terminal()?.read(cx).agent()?;
        Some((agent.kind.label(), agent.state))
    }

    /// サイドバーで、Agent がペインのどこで動いているかを表すもの。`pane_number` はタブの中で
    /// 左上から数えた 1 始まりの番号。
    fn agent_place(&self, pane_number: usize) -> AgentPlace {
        match &self.content {
            PaneContent::Terminal(_) => AgentPlace::Pane(pane_number),
            PaneContent::Chat(_) => AgentPlace::Gui,
        }
    }

    /// タブ・ウィンドウ・ステータスラインに出す名前。プラグインが決めた名前を、プログラムが
    /// OSC で決めた名前より優先する。
    fn title<'a>(&'a self, cx: &'a App) -> Option<&'a str> {
        self.title.as_deref().or_else(|| match &self.content {
            PaneContent::Terminal(view) => view.read(cx).title(),
            PaneContent::Chat(_) => None,
        })
    }

    /// 名前が無いときにタブに出す名前。
    fn untitled(&self) -> &'static str {
        match &self.content {
            PaneContent::Terminal(_) => UNTITLED_TERMINAL,
            PaneContent::Chat(_) => UNTITLED_CHAT,
        }
    }

    /// タブバーに出す名前（番号付き）。
    fn tab_label(&self, index: usize, cx: &App) -> String {
        tab_label(index, self.title(cx).unwrap_or(self.untitled()))
    }

    fn icon(&self) -> Icon {
        self.icon.unwrap_or(match &self.content {
            PaneContent::Terminal(_) => Icon::Terminal,
            PaneContent::Chat(_) => Icon::Chat,
        })
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.content {
            PaneContent::Terminal(view) => view.focus_handle(cx),
            PaneContent::Chat(view) => view.focus_handle(cx),
        }
    }

    fn apply_config(&self, config: &Config, window: &mut Window, cx: &mut App) {
        match &self.content {
            PaneContent::Terminal(view) => {
                view.update(cx, |view, cx| view.apply_config(config, window, cx))
            }
            PaneContent::Chat(view) => {
                view.update(cx, |view, cx| view.apply_config(config, window, cx))
            }
        }
    }

    /// ペインの中身を描く要素。
    fn element(&self) -> AnyElement {
        match &self.content {
            PaneContent::Terminal(view) => view.clone().into_any_element(),
            PaneContent::Chat(view) => view.clone().into_any_element(),
        }
    }
}

struct Tab {
    panes: Panes<Pane>,
}

impl Tab {
    fn active_pane(&self) -> Option<&Pane> {
        self.panes.active()
    }

    fn active_terminal(&self) -> Option<&Entity<TerminalView>> {
        self.active_pane().and_then(Pane::terminal)
    }
}

/// タブのグループ。workspace ラインで切り替える。
struct Workspace {
    tabs: Tabs<Tab>,
    /// kugutsu の作業ディレクトリのベース名（作ったときのもの）。アクティブなペインがまだ
    /// ディレクトリを報告していないときや、チャットビューのときに使う。
    launch_name: Option<String>,
}

impl Workspace {
    /// 最初のペインは kugutsu を起動したディレクトリで始まるので、報告が来るまではその名前を使う。
    fn new(first: Pane) -> Self {
        Self {
            tabs: Tabs::new(Tab {
                panes: Panes::new(first),
            }),
            launch_name: workspace_name(std::env::current_dir().ok().as_deref()),
        }
    }

    /// workspace ライン・サイドバー・ステータスラインに出す名前。アクティブなタブのアクティブな
    /// ペインのシェルが OSC 7 で報告したディレクトリから決める（[`display_name`]）。
    fn name(&self, cx: &App) -> Option<String> {
        let terminal = self.tabs.active().and_then(Tab::active_terminal);
        let reported = terminal.and_then(|view| view.read(cx).reported_directory());
        display_name(reported, self.launch_name.as_deref())
    }
}

pub struct WorkspaceView {
    workspaces: Tabs<Workspace>,
    keymap: PrefixKeymap,
    /// 新しいタブ・ペインで起動するプログラム。分割では `cwd` だけ分割元のものに変える。
    spawn_options: SpawnOptions,
    /// Agent 一覧のサイドバーを表示するか。
    sidebar_visible: bool,
    /// キーマップ一覧のオーバーレイを表示しているか。
    keymap_help_visible: bool,
    /// workspace ライン・タブバーの横スクロール位置。
    workspace_scroll: ScrollHandle,
    tab_scroll: ScrollHandle,
    /// ユーザー設定（`init.lua`）。
    config: Config,
    /// `init.lua` の読み込みで起きたエラー。ステータスラインに表示する。
    config_errors: Vec<String>,
    /// spec にあるが、まだインストールされていないプラグインの名前。
    missing_plugins: Vec<String>,
    /// UI に使うフォント。`None` なら gpui の既定。
    ui_font: Option<SharedString>,
    /// `reload_config` で `init.lua` を読み込み直す関数。
    load_config: ConfigLoader,
    /// 今の設定を評価した Lua state。`reload_config` で置き換える。
    lua: Option<Runtime>,
    /// `lua` を置き換えるたびに増やす。古い Lua state で始めたタスクの結果を捨てるのに使う。
    lua_generation: u64,
    /// 今の Lua state で始めたタスク（キーは [`Self::spawn_lua`] が振る番号）。
    /// `reload_config` で捨てると、タスクも止まる。
    lua_tasks: HashMap<u64, Task<()>>,
    next_lua_task: u64,
    _agent_poll: Task<()>,
    /// ウィンドウに最後に設定したタイトル（テスト用。gpui のテスト用ウィンドウからは読めない）。
    #[cfg(test)]
    applied_window_title: std::cell::RefCell<String>,
}

/// 設定（`init.lua`）を読み込む関数。呼ぶたびに新しい Lua state で評価する。
pub type ConfigLoader = Rc<dyn Fn() -> Loaded>;

impl WorkspaceView {
    /// 起動済みのターミナルを最初のタブとして持つワークスペースを作る。
    /// 以降に開くタブ・ペインでは `spawn_options` のプログラムを起動する。
    /// `config` は起動時に読み込んだ設定で、`reload_config` では `load_config` で読み込み直す。
    pub fn new(
        terminal: Terminal,
        events: UnboundedReceiver<PtyEvent>,
        spawn_options: SpawnOptions,
        config: Loaded,
        load_config: ConfigLoader,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Loaded {
            config,
            errors: config_errors,
            missing_plugins,
            runtime,
        } = config;
        let first = Self::create_pane(terminal, events, &config, window, cx);
        let ui_font = resolve_ui_font(&config, window);
        let mut this = Self {
            workspaces: Tabs::new(Workspace::new(first)),
            keymap: PrefixKeymap::new(config.prefix.clone(), config.keymap.clone()),
            config,
            config_errors,
            missing_plugins,
            ui_font,
            load_config,
            lua: runtime,
            lua_generation: 0,
            lua_tasks: HashMap::new(),
            next_lua_task: 0,
            spawn_options,
            sidebar_visible: true,
            keymap_help_visible: false,
            workspace_scroll: ScrollHandle::new(),
            tab_scroll: ScrollHandle::new(),
            _agent_poll: Self::poll_agents(window, cx),
            #[cfg(test)]
            applied_window_title: Default::default(),
        };
        // `init.lua` とプラグインが予定したタイマーと、頼んだコマンド
        this.start_lua_tasks(window, cx);
        this.activate(window, cx);
        this
    }

    /// 一定間隔で各ペインの Agent の状態を更新する。
    fn poll_agents(window: &Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(AGENT_POLL_INTERVAL).await;
                if this.update(cx, Self::refresh_agents).is_err() {
                    break;
                }
            }
        })
    }

    /// 今の Lua state で `f` を呼ぶ。エラーはステータスラインに出し、呼んだ後は描き直す。
    fn run_lua(
        &mut self,
        f: impl FnOnce(&Lua) -> mlua::Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = self.with_active_pane(cx, |runtime| runtime.map(|runtime| runtime.call(f)));
        if let Some(Err(err)) = result {
            self.push_lua_error(err);
        }
        self.start_lua_tasks(window, cx);
        cx.notify();
    }

    /// `kugutsu.pane` がアクティブなペインを読めるようにして、今の Lua state を渡して `f`
    /// （Lua の呼び出し）を呼ぶ。Lua を呼ぶ入口（`run_lua` と `perform`）はすべてこれで包む。
    fn with_active_pane<R>(&self, cx: &App, f: impl FnOnce(Option<&Runtime>) -> R) -> R {
        match &self.lua {
            Some(runtime) => {
                runtime.with_active_pane(self.active_cwd_reader(cx), || f(Some(runtime)))
            }
            None => f(None),
        }
    }

    /// アクティブなペインの作業ディレクトリを読む関数。ターミナルでなければ `None`。
    /// `TerminalView` を `update` している最中に呼ぶと panic する（`read` するため）。
    fn active_cwd_reader(&self, cx: &App) -> Option<CwdReader> {
        let view = self.active_tab().and_then(Tab::active_terminal)?;
        Some(Rc::new(view.read(cx).cwd_reader()))
    }

    /// Lua で起きたエラーをステータスラインに出す。失敗し続ける `kugutsu.timer.every` などで
    /// 一覧が際限なく伸びないよう、既にある同じエラーは足さない。
    fn push_lua_error(&mut self, err: String) {
        if !self.config_errors.contains(&err) {
            self.config_errors.push(err);
        }
    }

    /// Lua が `kugutsu.timer` で予定したタイマー・`kugutsu.system` で頼んだコマンド・
    /// `kugutsu.process` で頼んだプロセスを始める。Lua を呼んだ後に毎回呼ぶ。
    fn start_lua_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_timers(window, cx);
        self.start_system_commands(window, cx);
        self.start_processes(window, cx);
        self.apply_view_requests(window, cx);
    }

    /// Lua から `kugutsu.process.spawn` で頼まれたプロセスを起動し、届いた行と終了を Lua に渡す。
    fn start_processes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let starts = self
            .lua
            .as_ref()
            .map(Runtime::take_process_starts)
            .unwrap_or_default();
        for start in starts {
            let id = start.id;
            // 受け取る側が遅れたら読むのを待つ（出力が止まらないプロセスでもメモリを使い切らない）
            let (events, received) = smol::channel::bounded(256);
            // プロセスはメインスレッドの外で動かす。タスクを落とすと（reload）プロセスも kill される
            let process = cx.background_spawn(start.run(events));
            self.spawn_lua_stream(
                process,
                received,
                move |lua, event| dispatch_process(lua, id, event),
                window,
                cx,
            );
        }
    }

    /// `received` に届くたびに、その値でメインスレッドの Lua を呼び戻す（`then`）。`keep` は
    /// 届け終えるまで生かしておくタスク。`reload_config` したら、`keep` ごと落として `then` は呼ばない。
    fn spawn_lua_stream<T: 'static>(
        &mut self,
        keep: Task<()>,
        received: smol::channel::Receiver<T>,
        mut then: impl FnMut(&Lua, T) -> mlua::Result<()> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.lua_generation;
        let id = self.next_lua_task;
        self.next_lua_task += 1;
        let task = cx.spawn_in(window, async move |this, cx| {
            let _keep = keep;
            while let Ok(value) = received.recv().await {
                let current = this.update_in(cx, |this, window, cx| {
                    let current = this.lua_generation == generation;
                    if current {
                        this.run_lua(|lua| then(lua, value), window, cx);
                    }
                    current
                });
                if !matches!(current, Ok(true)) {
                    return;
                }
            }
            this.update(cx, |this, _| {
                if this.lua_generation == generation {
                    this.lua_tasks.remove(&id);
                }
            })
            .ok();
        });
        self.lua_tasks.insert(id, task);
    }

    /// Lua で予定した `kugutsu.timer` のタイマーを待ち始める。
    fn start_timers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(runtime) = &self.lua else {
            return;
        };
        for (id, delay) in runtime.take_scheduled_timers() {
            let timer = cx.background_executor().timer(delay);
            self.spawn_lua(timer, move |lua, ()| fire_timer(lua, id), window, cx);
        }
    }

    /// Lua から `kugutsu.system` で頼まれたコマンドを起動する。
    fn start_system_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let requests = self
            .lua
            .as_ref()
            .map(Runtime::take_system_requests)
            .unwrap_or_default();
        for request in requests {
            // 出力を読むのはメインスレッドの外で行う。タスクを落とすと（reload）コマンドも kill される
            let command = cx.background_spawn(run_command(request.argv.clone()));
            self.spawn_lua(
                command,
                move |lua, output| request.respond(lua, output),
                window,
                cx,
            );
        }
    }

    /// `work` を待ってから、その結果でメインスレッドの Lua を呼び戻す（`then`）。
    /// 待っている間に `reload_config` したら、タスクを止めて（`work` を落として）`then` は呼ばない。
    fn spawn_lua<T: 'static>(
        &mut self,
        work: impl Future<Output = T> + 'static,
        then: impl FnOnce(&Lua, T) -> mlua::Result<()> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.lua_generation;
        let id = self.next_lua_task;
        self.next_lua_task += 1;
        let task = cx.spawn_in(window, async move |this, cx| {
            let value = work.await;
            this.update_in(cx, |this, window, cx| {
                if this.lua_generation != generation {
                    return;
                }
                this.lua_tasks.remove(&id);
                this.run_lua(|lua| then(lua, value), window, cx);
            })
            .ok();
        });
        self.lua_tasks.insert(id, task);
    }

    /// Lua から `kugutsu.view` で頼まれた操作を、頼まれた順に行う。
    fn apply_view_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let requests = self
            .lua
            .as_ref()
            .map(Runtime::take_view_requests)
            .unwrap_or_default();
        for request in requests {
            // 最後のペインを閉じてウィンドウを閉じたら、残りは行わない
            if self.workspaces.is_empty() {
                return;
            }
            match request {
                ViewRequest::Open { id, spec } => self.open_view(id, spec, window, cx),
                ViewRequest::SetTitle { id, title } => {
                    if let Some(pane) = self.view_pane_mut(id) {
                        pane.title = Some(title);
                        self.sync_window_title(window, cx);
                        cx.notify();
                    }
                }
                ViewRequest::SetAgent { id, agent } => self.set_view_agent(id, agent, cx),
                ViewRequest::Close { id } => {
                    if let Some((workspace_index, tab_index, pane_id)) = self.find_view(id) {
                        self.close_pane(workspace_index, tab_index, pane_id, window, cx);
                    }
                }
                ViewRequest::Chat { id, change } => {
                    if let Some(view) = self.view_pane_mut(id).and_then(|pane| pane.chat()) {
                        view.update(cx, |view, cx| view.apply_change(change, cx));
                    }
                }
            }
        }
    }

    /// ビュー `id` のペインでプラグインが報告した Agent を更新する（`None` なら外す）。
    /// 閉じたビューなら何もしない。
    fn set_view_agent(&mut self, id: ViewId, agent: Option<ReportedAgent>, cx: &mut Context<Self>) {
        let Some(location) = self.find_view(id) else {
            return;
        };
        let focused = self.focused_location() == Some(location);
        let Some(pane) = self.view_pane_mut(id) else {
            return;
        };
        // キーマップなどから呼んだ Lua の後は `run_lua` も描き直すが、ここでも変化があれば描き直す
        let agent = agent.map(|agent| (agent.kind, agent.state));
        if agents::report(&mut pane.reported_agent, agent, focused) {
            cx.notify();
        }
    }

    /// ユーザーが見ているペインの場所（アクティブな workspace・タブ・ペイン）。
    fn focused_location(&self) -> Option<(usize, usize, PaneId)> {
        let workspace_index = self.workspaces.active_index();
        let tabs = &self.workspaces.active()?.tabs;
        let tab_index = tabs.active_index();
        Some((workspace_index, tab_index, tabs.active()?.panes.active_id()))
    }

    /// プラグインのビューをアクティブな workspace の新しいタブとして開き、そのタブを選ぶ。
    /// 開けなければエラーをステータスラインに出し、`on_close` でプラグインに知らせる。
    fn open_view(
        &mut self,
        id: ViewId,
        spec: ViewSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = match spec.kind {
            ViewKind::Chat => {
                let config = &self.config;
                let view = cx.new(|cx| ChatView::new(config, window, cx));
                let subscription = cx.subscribe_in(&view, window, Self::on_chat_event);
                Ok(Pane::new(PaneContent::Chat(view), Some(subscription)))
            }
            ViewKind::Terminal { program, cwd } => {
                let options = SpawnOptions {
                    program: program.or_else(|| self.spawn_options.program.clone()),
                    cwd,
                };
                let name = options
                    .program
                    .as_ref()
                    .map_or(UNTITLED_TERMINAL.to_string(), |(program, _)| {
                        program.clone()
                    });
                self.spawn_terminal_pane(options, window, cx)
                    .map_err(|err| format!("kugutsu.view.open: {name}: {err}"))
            }
        };
        let pane = match pane {
            Ok(pane) => Pane {
                title: spec.title,
                icon: spec.icon,
                owner: Some(id),
                ..pane
            },
            Err(err) => {
                self.push_lua_error(err);
                self.notify_view_closed(id, window, cx);
                cx.notify();
                return;
            }
        };
        let Some(tabs) = self.active_tabs_mut() else {
            // 開く先が無い（今は `apply_view_requests` が先に確かめるので通らない）
            self.notify_view_closed(id, window, cx);
            return;
        };
        tabs.push(Tab {
            panes: Panes::new(pane),
        });
        self.activate(window, cx);
        cx.notify();
    }

    /// ビュー `id` が閉じたことを、次のティックに Lua の `on_close` で知らせる。
    /// その場で呼ばないので、ペインを閉じている途中や頼まれた操作を行っている途中に Lua が
    /// 割り込まない。`reload_config` で Lua state を置き換えたら呼ばない。
    fn notify_view_closed(&mut self, id: ViewId, window: &mut Window, cx: &mut Context<Self>) {
        self.spawn_lua(
            async {},
            move |lua, ()| dispatch_view_close(lua, id),
            window,
            cx,
        );
    }

    /// 今の Lua state で開いたビュー `id` のペインの場所（workspace・タブ・ペイン）。
    fn find_view(&self, id: ViewId) -> Option<(usize, usize, PaneId)> {
        self.workspaces
            .iter()
            .enumerate()
            .find_map(|(workspace_index, workspace)| {
                workspace
                    .tabs
                    .iter()
                    .enumerate()
                    .find_map(|(tab_index, tab)| {
                        let pane_id = tab.panes.find(|pane| pane.owner == Some(id))?;
                        Some((workspace_index, tab_index, pane_id))
                    })
            })
    }

    fn view_pane_mut(&mut self, id: ViewId) -> Option<&mut Pane> {
        self.workspaces
            .iter_mut()
            .flat_map(|workspace| workspace.tabs.iter_mut())
            .flat_map(|tab| tab.panes.iter_mut())
            .map(|(_, pane)| pane)
            .find(|pane| pane.owner == Some(id))
    }

    /// アクティブな workspace のタブ集合。
    fn active_tabs(&self) -> Option<&Tabs<Tab>> {
        self.workspaces.active().map(|workspace| &workspace.tabs)
    }

    fn active_tabs_mut(&mut self) -> Option<&mut Tabs<Tab>> {
        self.workspaces
            .active_mut()
            .map(|workspace| &mut workspace.tabs)
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.active_tabs().and_then(Tabs::active)
    }

    fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.active_tabs_mut().and_then(Tabs::active_mut)
    }

    /// 各ペインの Agent の状態を更新する。ターミナルは画面から検出し直し、プラグインが報告した
    /// Agent はフォーカスの移動だけを反映する（done のペインを見たら idle に戻す）。
    fn refresh_agents(&mut self, cx: &mut Context<Self>) {
        let focused_location = self.focused_location();
        let mut changed = false;
        for (workspace_index, workspace) in self.workspaces.iter_mut().enumerate() {
            for (tab_index, tab) in workspace.tabs.iter_mut().enumerate() {
                for (pane_id, pane) in tab.panes.iter_mut() {
                    let focused = focused_location == Some((workspace_index, tab_index, pane_id));
                    // 両方とも必ず更新する（`||` で片方を飛ばさない）
                    changed |= pane
                        .terminal()
                        .is_some_and(|view| view.update(cx, |view, _| view.refresh_agent(focused)));
                    changed |= pane
                        .reported_agent
                        .as_mut()
                        .is_some_and(|agent| agent.refocus(focused));
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn create_pane(
        terminal: Terminal,
        events: UnboundedReceiver<PtyEvent>,
        config: &Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Pane {
        let view = cx.new(|cx| TerminalView::new(terminal, events, config, window, cx));
        let subscription = cx.subscribe_in(&view, window, Self::on_terminal_event);
        Pane::new(PaneContent::Terminal(view), Some(subscription))
    }

    /// アクティブなペインと同じサイズで `options` のターミナルを起動してペインにする。新しい
    /// ペインは今のペインと同程度の領域に出るので、再描画時のリサイズを小さく抑えられる。
    fn spawn_terminal_pane(
        &self,
        options: SpawnOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> std::io::Result<Pane> {
        let size = self
            .active_tab()
            .and_then(Tab::active_terminal)
            .map_or(INITIAL_SIZE, |view| view.read(cx).grid_size());
        let (terminal, events) = Terminal::spawn(options, size)?;
        Ok(Self::create_pane(
            terminal,
            events,
            &self.config,
            window,
            cx,
        ))
    }

    /// `spawn_options` のままターミナルを起動する（新しいタブ・workspace のペイン）。
    fn spawn_pane(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Pane> {
        match self.spawn_terminal_pane(self.spawn_options.clone(), window, cx) {
            Ok(pane) => Some(pane),
            Err(err) => {
                eprintln!("failed to start terminal: {err}");
                None
            }
        }
    }

    /// 分割したペインのターミナルを、分割元の作業ディレクトリ `cwd` で起動する。`cwd` が読めなかった
    /// （`None`）ときや、もう無いなどで起動できないときは、新しいタブと同じ場所で起動する。
    fn spawn_split_pane(
        &self,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Pane> {
        if cwd.is_some() {
            let options = SpawnOptions {
                cwd,
                ..self.spawn_options.clone()
            };
            match self.spawn_terminal_pane(options, window, cx) {
                Ok(pane) => return Some(pane),
                Err(err) => {
                    eprintln!("failed to start terminal in the active pane's directory: {err}");
                }
            }
        }
        self.spawn_pane(window, cx)
    }

    /// チャットビューでの操作を、そのビューを開いた Lua のコールバックに渡す。reload で
    /// 切り離したビュー（`owner` が `None`）の操作は捨てる（新しい Lua state の同じ番号の
    /// ビューに届かないように）。
    fn on_chat_event(
        &mut self,
        view: &Entity<ChatView>,
        event: &ChatEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = self
            .workspaces
            .iter()
            .flat_map(|workspace| workspace.tabs.iter())
            .flat_map(|tab| tab.panes.iter())
            .find(|(_, pane)| pane.chat() == Some(view))
            .and_then(|(_, pane)| pane.owner);
        if let Some(id) = owner {
            let event = event.clone();
            self.run_lua(|lua| dispatch_chat_event(lua, id, event), window, cx);
        }
    }

    fn on_terminal_event(
        &mut self,
        view: &Entity<TerminalView>,
        event: &TerminalViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // workspace の名前（workspace ライン・サイドバー・ステータスライン）が変わりうる
            TerminalViewEvent::DirectoryChanged => cx.notify(),
            TerminalViewEvent::TitleChanged => {
                self.sync_window_title(window, cx);
                cx.notify();
            }
            TerminalViewEvent::Exited => {
                let found =
                    self.workspaces
                        .iter()
                        .enumerate()
                        .find_map(|(workspace_index, workspace)| {
                            workspace
                                .tabs
                                .iter()
                                .enumerate()
                                .find_map(|(tab_index, tab)| {
                                    let id =
                                        tab.panes.find(|pane| pane.terminal() == Some(view))?;
                                    Some((workspace_index, tab_index, id))
                                })
                        });
                if let Some((workspace_index, tab_index, pane_id)) = found {
                    self.close_pane(workspace_index, tab_index, pane_id, window, cx);
                }
            }
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.keymap_help_visible {
            // 一覧の表示中はキーをターミナルにも prefix にも渡さない
            cx.stop_propagation();
            let keystroke = &event.keystroke;
            if !keystroke.modifiers.modified()
                && matches!(keystroke.key.as_str(), "escape" | "q" | "?")
            {
                self.close_keymap_help(cx);
            }
            return;
        }
        // スクロールモード中は、スクロールのキーを prefix や Direct の割り当てより先に処理する。
        // フォーカスに依らずアクティブなペインを動かす。prefix が押された後のキーは prefix のものにする
        if !self.keymap.is_armed()
            && let Some(view) = self.active_tab().and_then(Tab::active_terminal)
            && view.update(cx, |view, cx| {
                view.handle_scroll_mode_key(&event.keystroke, cx)
            })
        {
            cx.stop_propagation();
            return;
        }
        let was_armed = self.keymap.is_armed();
        match self.keymap.handle(&event.keystroke) {
            // スクロールモード中は、TerminalView が受け取ったキーを PTY へ送らずに捨てる
            // （prefix を 2 回押したときの prefix も含む）
            KeyOutcome::Forward => {}
            KeyOutcome::Consumed => cx.stop_propagation(),
            KeyOutcome::Action(action) => {
                cx.stop_propagation();
                self.perform(action, window, cx);
            }
        }
        if was_armed != self.keymap.is_armed() {
            cx.notify();
        }
    }

    /// キーに割り当てた動作を実行する。Lua 関数のエラーはステータスラインに出す。
    fn perform(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let callback = match action {
            Action::Command(command) => return self.run(command, window, cx),
            Action::Lua(callback) => callback,
        };
        // 関数が Lua から書き換えた状態を描き直す
        cx.notify();
        // 割り当てた関数は `self.lua` と同じ Lua state で動く（`apply_config` でキーマップと
        // runtime を一緒に入れ替える）ので、`self.lua` に置いた読み出しが関数から見える
        match self.with_active_pane(cx, |_| callback.call()) {
            // `kugutsu.action.*` を先に行い、その後で頼まれたビューを開く。
            // `kugutsu.action.new_workspace()` の後の `kugutsu.view.open` は新しい workspace に開く
            Ok(commands) => {
                for command in commands {
                    self.run(command, window, cx);
                }
            }
            Err(err) => self.push_lua_error(err),
        }
        // エラーで止まっても、それまでに予定したタイマーや頼んだコマンドは始める
        self.start_lua_tasks(window, cx);
    }

    fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::NewTab => return self.new_tab(window, cx),
            Command::NewWorkspace => return self.new_workspace(window, cx),
            Command::Split(axis) => return self.split(axis, window, cx),
            Command::ClosePane => {
                let workspace_index = self.workspaces.active_index();
                if let Some(tabs) = self.active_tabs() {
                    let tab_index = tabs.active_index();
                    if let Some(pane_id) = tabs.active().map(|tab| tab.panes.active_id()) {
                        self.close_pane(workspace_index, tab_index, pane_id, window, cx);
                    }
                }
                return;
            }
            Command::NextTab => self.active_tabs_mut().into_iter().for_each(Tabs::next),
            Command::PrevTab => self.active_tabs_mut().into_iter().for_each(Tabs::prev),
            Command::SelectTab(index) => {
                if let Some(tabs) = self.active_tabs_mut() {
                    tabs.select(index);
                }
            }
            Command::NextWorkspace => self.workspaces.next(),
            Command::PrevWorkspace => self.workspaces.prev(),
            Command::ToggleSidebar => self.sidebar_visible = !self.sidebar_visible,
            Command::ShowKeymap => self.keymap_help_visible = true,
            Command::ScrollMode => {
                if let Some(view) = self.active_tab().and_then(Tab::active_terminal) {
                    view.update(cx, |view, cx| view.enter_scroll_mode(cx));
                }
            }
            Command::ReloadConfig => return self.reload_config(window, cx),
            Command::Focus(direction) => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.panes.focus(direction);
                }
            }
        }
        self.activate(window, cx);
        cx.notify();
    }

    /// `init.lua` を新しい Lua state で読み込み直し、動いているビューに反映する。
    fn reload_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let loaded = (self.load_config)();
        self.apply_config(loaded, window, cx);
    }

    fn apply_config(&mut self, loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) {
        let Loaded {
            config,
            errors,
            missing_plugins,
            runtime,
        } = loaded;
        // 古い Lua state で始めたタスクを止め、まだ届いていない結果も捨てる
        self.lua_generation += 1;
        self.lua_tasks.clear();
        // セクションは新しい Lua state で set し直してもらう。隠していた id は隠したままにする
        if let (Some(old), Some(new)) = (&self.lua, &runtime) {
            let hidden = old.sidebar().borrow().hidden_ids();
            new.sidebar().borrow_mut().restore_hidden(hidden);
        }
        self.lua = runtime;
        // キーマップごと置き換えるので、古い Lua 関数と一緒に古い Lua state も捨てられる
        self.keymap = PrefixKeymap::new(config.prefix.clone(), config.keymap.clone());
        self.ui_font = resolve_ui_font(&config, window);
        window.set_background_appearance(config.window_background());
        for workspace in self.workspaces.iter_mut() {
            for tab in workspace.tabs.iter_mut() {
                for (_, pane) in tab.panes.iter_mut() {
                    pane.apply_config(&config, window, cx);
                    // 古い Lua state で開いたビューは開いたまま切り離す（新しいハンドルは届かず、
                    // `on_close` も呼ばない）。報告した Agent も、もう誰も更新しないので外す
                    pane.owner = None;
                    if let Some(view) = pane.chat() {
                        view.update(cx, |view, cx| view.detach(cx));
                    }
                    pane.reported_agent = None;
                }
            }
        }
        self.config = config;
        self.config_errors = errors;
        self.missing_plugins = missing_plugins;
        self.start_lua_tasks(window, cx);
        cx.notify();
    }

    fn close_keymap_help(&mut self, cx: &mut Context<Self>) {
        self.keymap_help_visible = false;
        cx.notify();
    }

    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.spawn_pane(window, cx) else {
            return;
        };
        let Some(tabs) = self.active_tabs_mut() else {
            return;
        };
        tabs.push(Tab {
            panes: Panes::new(pane),
        });
        self.activate(window, cx);
        cx.notify();
    }

    fn new_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.spawn_pane(window, cx) else {
            return;
        };
        self.workspaces.push(Workspace::new(pane));
        self.activate(window, cx);
        cx.notify();
    }

    fn select_workspace(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.workspaces.select(index);
        self.activate(window, cx);
        cx.notify();
    }

    fn split(&mut self, axis: Axis, window: &mut Window, cx: &mut Context<Self>) {
        // ターミナルでなければ何もしない（プラグインのビューを分割して並べるのはまだできない）
        let Some(read_cwd) = self.active_cwd_reader(cx) else {
            return;
        };
        let Some(pane) = self.spawn_split_pane(read_cwd(), window, cx) else {
            return;
        };
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        tab.panes.split(axis, pane);
        self.activate(window, cx);
        cx.notify();
    }

    /// 指定した workspace・タブのペインへ移る（サイドバーの Agent をクリックしたとき）。
    fn focus_agent_pane(
        &mut self,
        workspace_index: usize,
        tab_index: usize,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspaces.select(workspace_index);
        if let Some(tabs) = self.active_tabs_mut() {
            tabs.select(tab_index);
        }
        self.focus_pane(pane_id, window, cx);
    }

    /// アクティブなタブの中で指定したペインをアクティブにする（クリック時）。
    fn focus_pane(&mut self, pane_id: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab_mut() {
            tab.panes.set_active(pane_id);
        }
        self.activate(window, cx);
        cx.notify();
    }

    /// ペインを閉じる（ターミナルは破棄時にシェルを終了させる）。最後のペインならタブを閉じる。
    fn close_pane(
        &mut self,
        workspace_index: usize,
        tab_index: usize,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self
            .workspaces
            .get_mut(workspace_index)
            .and_then(|workspace| workspace.tabs.get_mut(tab_index))
        else {
            return;
        };
        let Some(pane) = tab.panes.remove(pane_id) else {
            return;
        };
        let empty = tab.panes.is_empty();
        if let Some(id) = pane.owner {
            self.notify_view_closed(id, window, cx);
        }
        if empty {
            return self.close_tab(workspace_index, tab_index, window, cx);
        }
        self.activate(window, cx);
        cx.notify();
    }

    /// タブを閉じる。最後のタブなら workspace を閉じる。
    fn close_tab(
        &mut self,
        workspace_index: usize,
        tab_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspaces.get_mut(workspace_index) else {
            return;
        };
        if workspace.tabs.remove(tab_index).is_none() {
            return;
        }
        if workspace.tabs.is_empty() {
            return self.close_workspace(workspace_index, window, cx);
        }
        self.activate(window, cx);
        cx.notify();
    }

    /// workspace を閉じる。最後の workspace ならウィンドウを閉じる。
    fn close_workspace(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspaces.remove(index).is_none() {
            return;
        }
        if self.workspaces.is_empty() {
            window.remove_window();
            return;
        }
        self.activate(window, cx);
        cx.notify();
    }

    /// アクティブなタブのアクティブなペインにフォーカスを移し、ウィンドウタイトルを合わせる。
    /// アクティブな workspace・タブがバーからはみ出していれば、見える位置までスクロールする。
    fn activate(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace_scroll
            .scroll_to_item(self.workspaces.active_index());
        if let Some(tabs) = self.active_tabs() {
            self.tab_scroll.scroll_to_item(tabs.active_index());
        }
        if let Some(pane) = self.active_tab().and_then(Tab::active_pane) {
            window.focus(&pane.focus_handle(cx));
        }
        self.sync_window_title(window, cx);
    }

    fn sync_window_title(&self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.window_title_text(cx);
        window.set_window_title(title);
        #[cfg(test)]
        self.applied_window_title.replace(title.to_string());
    }

    /// ウィンドウタイトル（アクティブなペインの名前）。
    fn window_title_text<'a>(&'a self, cx: &'a App) -> &'a str {
        window_title(
            self.active_tab()
                .and_then(Tab::active_pane)
                .and_then(|pane| pane.title(cx)),
        )
    }

    /// タブバーの上に置く workspace の一覧。クリックでその workspace へ切り替える。
    fn render_workspace_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_index = self.workspaces.active_index();
        let groups = self.agent_groups(cx);
        let items =
            groups
                .iter()
                .map(|group| {
                    let index = group.index;
                    let dots = agent_dots(group.agents.iter());
                    bar_item(
                        &format!("workspace-{index}"),
                        index == active_index,
                        Icon::Workspace,
                        self.workspace_label_at(index, cx),
                        &dots,
                        &self.config,
                    )
                    .id(("workspace", index))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_workspace(index, window, cx)
                    }))
                })
                .collect();
        scrollable_bar(
            "workspace",
            WORKSPACE_BAR_HEIGHT,
            &self.workspace_scroll,
            items,
            Command::NewWorkspace,
            &self.config,
            cx,
        )
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut items = Vec::new();
        let groups = self.agent_groups(cx);
        let agents = groups
            .iter()
            .find(|group| group.active)
            .map_or(&[][..], |group| &group.agents[..]);
        if let Some(tabs) = self.active_tabs() {
            let active_index = tabs.active_index();
            for (index, tab) in tabs.iter().enumerate() {
                let Some(pane) = tab.active_pane() else {
                    continue;
                };
                let dots = agent_dots(agents.iter().filter(|agent| agent.tab_index == index));
                items.push(
                    bar_item(
                        &format!("tab-{index}"),
                        index == active_index,
                        pane.icon(),
                        pane.tab_label(index, cx),
                        &dots,
                        &self.config,
                    )
                    .id(("tab", index))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run(Command::SelectTab(index), window, cx)
                    })),
                );
            }
        }
        scrollable_bar(
            "tab",
            TAB_BAR_HEIGHT,
            &self.tab_scroll,
            items,
            Command::NewTab,
            &self.config,
            cx,
        )
    }

    /// アクティブなタブのペインを分割どおりに並べる。
    fn render_panes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panes = &self.active_tab()?.panes;
        let root = panes.root()?;
        // ペインが 1 つだけなら強調も減光もしない
        let highlight = matches!(root, Node::Split { .. }).then_some(panes.active_id());
        let order: Vec<PaneId> = panes.iter().map(|(id, _)| id).collect();
        Some(render_node(root, highlight, &order, &self.config, cx))
    }

    /// 全 workspace・全タブ・全ペインで動いている Agent を workspace ごとにまとめる。
    fn agent_groups(&self, cx: &App) -> Vec<WorkspaceGroup> {
        let active_workspace = self.workspaces.active_index();
        let focused_location = self.focused_location();
        self.workspaces
            .iter()
            .enumerate()
            .map(|(workspace_index, workspace)| {
                let active = workspace_index == active_workspace;
                let mut agents = Vec::new();
                for (tab_index, tab) in workspace.tabs.iter().enumerate() {
                    for (pane_number, (pane_id, pane)) in tab.panes.iter().enumerate() {
                        let Some((label, state)) = pane.agent(cx) else {
                            continue;
                        };
                        agents.push(AgentRow {
                            workspace_index,
                            tab_index,
                            pane_id,
                            label: label.to_string(),
                            state,
                            location: agent_location(
                                &pane.tab_label(tab_index, cx),
                                pane.agent_place(pane_number + 1),
                            ),
                            active: focused_location == Some((workspace_index, tab_index, pane_id)),
                        });
                    }
                }
                WorkspaceGroup {
                    index: workspace_index,
                    active,
                    agents,
                }
            })
            .collect()
    }

    /// 全 workspace・全タブ・全ペインで動いている Agent の一覧。クリックでそのペインへ移る。
    /// workspace ごとに見出しを置き、その下に Agent を並べる。
    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ui = &self.config.theme.ui;
        let groups = self.agent_groups(cx);
        let (blocked, total) = self.sidebar_counts(&groups);
        let mut next_row = 0;
        let mut elements = Vec::new();
        for group in groups {
            let first_row = next_row;
            next_row += group.agents.len();
            elements.push(self.render_agent_group(group, first_row, cx));
        }

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .overflow_hidden()
            .text_size(px(TEXT_MD))
            .bg(self.config.translucent(ui.bar_background))
            .border_r_1()
            .border_color(rgb(ui.bar_border))
            .child(
                // workspace ラインと高さを揃える
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .h(px(WORKSPACE_BAR_HEIGHT))
                    .px(px(16.0))
                    .text_size(px(TEXT_LG))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(ui.foreground))
                    .child("kugutsu"),
            )
            .child(
                sidebar_heading(ui, "AGENTS")
                    .children(blocked.map(|blocked| {
                        div()
                            .debug_selector(|| "agents-blocked-count".into())
                            .text_color(rgb(ui.agent_blocked))
                            .child(blocked)
                    }))
                    .child(div().text_color(rgb(ui.inactive_foreground)).child(total)),
            )
            .child(
                div()
                    .id("agent-groups")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .gap(px(10.0))
                    .px(px(10.0))
                    .pb(px(10.0))
                    .children(elements),
            )
    }

    /// プラグインが `kugutsu.sidebar` で書き込んだセクションを並べる右サイドバー。
    /// 見えるセクションが無ければ `None`（描かない）。描画中に Lua は呼ばない。
    fn render_plugin_sidebar(&self) -> Option<impl IntoElement + use<>> {
        let sidebar = self.lua.as_ref()?.sidebar().borrow();
        let ui = &self.config.theme.ui;
        let sections: Vec<_> = sidebar
            .visible()
            .map(|section| render_section(&self.config.theme, section))
            .collect();
        if sections.is_empty() {
            return None;
        }
        Some(
            div()
                .id("plugin-sidebar")
                .debug_selector(|| "plugin-sidebar".into())
                .flex()
                .flex_col()
                .flex_none()
                .w(px(SIDEBAR_WIDTH))
                .h_full()
                .overflow_y_scroll()
                .text_size(px(TEXT_MD))
                .bg(self.config.translucent(ui.bar_background))
                .border_l_1()
                .border_color(rgb(ui.bar_border))
                .pb(px(10.0))
                .children(sections),
        )
    }

    /// サイドバーのヘッダに出す blocked の数（0 なら `None`）と Agent の総数。
    fn sidebar_counts(&self, groups: &[WorkspaceGroup]) -> (Option<String>, String) {
        let counts = AgentCounts::of(groups);
        let blocked = (counts.blocked > 0).then(|| format!("{} blocked", counts.blocked));
        (blocked, format!("{} total", counts.total()))
    }

    /// workspace の見出しと、細い縦線（操り糸）でつないだ Agent の行。
    /// `first_row` はこの workspace の最初の行の通し番号（`agent-{n}` のセレクタに使う）。
    fn render_agent_group(
        &self,
        group: WorkspaceGroup,
        first_row: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ui = &self.config.theme.ui;
        let index = group.index;
        let note = if group.agents.is_empty() {
            Some(("no agents", format!("agent-group-{index}-empty")))
        } else if group.active {
            Some(("current", format!("agent-group-{index}-current")))
        } else {
            None
        };
        let heading_color = rgb(if group.active {
            ui.foreground
        } else {
            ui.inactive_foreground
        });
        let heading = div()
            .debug_selector(move || format!("agent-group-{index}"))
            .flex()
            .items_center()
            .gap(px(6.0))
            .h(px(24.0))
            .px(px(4.0))
            .child(icon(Icon::Workspace, 13.0).text_color(heading_color))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(TEXT_LG))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(heading_color)
                    .child(self.workspace_label_at(index, cx)),
            )
            .children(note.map(|(text, selector)| {
                div()
                    .debug_selector(move || selector)
                    .flex_none()
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(ui.inactive_foreground))
                    .child(text)
            }));
        let mut rows = Vec::new();
        for (offset, agent) in group.agents.into_iter().enumerate() {
            rows.push(self.render_agent_row(agent, first_row + offset, cx));
        }
        div()
            .flex()
            .flex_col()
            .child(heading)
            .when(!rows.is_empty(), |group| {
                group.child(
                    div()
                        .debug_selector(move || format!("agent-group-{index}-strings"))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .ml(px(10.0))
                        .py(px(2.0))
                        .border_l_1()
                        .border_color(rgb(ui.strong_border))
                        .children(rows),
                )
            })
            .into_any_element()
    }

    /// サイドバーの Agent の 1 行。クリックでそのペインへ移る。
    fn render_agent_row(&self, agent: AgentRow, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let ui = &self.config.theme.ui;
        let color = state_color(ui, agent.state);
        let blocked = agent.state == AgentState::Blocked;
        let AgentRow {
            workspace_index,
            tab_index,
            pane_id,
            ..
        } = agent;
        let item = div()
            .id(("agent", row))
            .debug_selector(move || format!("agent-{row}"))
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .items_center()
            .gap(px(10.0))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(Rgba::default())
            .cursor_pointer()
            .hover(|item| item.bg(rgb(ui.raised_background)))
            .when(agent.active, |item| item.bg(rgb(ui.raised_background)))
            .when(blocked, |item| {
                item.bg(with_alpha(ui.agent_blocked, 0.10))
                    .border_color(with_alpha(ui.agent_blocked, 0.45))
            })
            .child(state_icon_element(agent.state, color, ("agent-icon", row)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(TEXT_LG))
                            .text_color(rgb(ui.foreground))
                            .child(agent.label),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(TEXT_SM))
                            .text_color(rgb(ui.inactive_foreground))
                            .child(agent.location),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(TEXT_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(color))
                    .child(agent.state.label()),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus_agent_pane(workspace_index, tab_index, pane_id, window, cx)
            }));
        // 縦線から各行へ短い横線を伸ばす
        div()
            .flex()
            .items_center()
            .child(
                div()
                    .flex_none()
                    .w(px(8.0))
                    .h(px(1.0))
                    .bg(rgb(ui.strong_border)),
            )
            .child(item)
            .into_any_element()
    }

    /// `index` 番目の workspace の、workspace ライン・サイドバー・ステータスラインに出す名前。
    fn workspace_label_at(&self, index: usize, cx: &App) -> String {
        let name = self.workspaces.iter().nth(index).and_then(|w| w.name(cx));
        workspace_label(index, name.as_deref())
    }

    /// 全 workspace の名前（並び順）。
    #[cfg(test)]
    fn workspace_labels(&self, cx: &App) -> Vec<String> {
        (0..self.workspaces.iter().count())
            .map(|index| self.workspace_label_at(index, cx))
            .collect()
    }

    /// ステータスラインに出す、今いる workspace・タブ・ペインの場所。
    fn status_location(&self, cx: &App) -> Option<String> {
        let tab = self.active_tab()?;
        let tab_index = self.active_tabs()?.active_index();
        let tab_label = tab.active_pane()?.tab_label(tab_index, cx);
        let active = tab.panes.active_id();
        let pane_number = tab.panes.iter().position(|(id, _)| id == active)? + 1;
        Some(status_location(
            &self.workspace_label_at(self.workspaces.active_index(), cx),
            &tab_label,
            pane_number,
            tab.panes.iter().count(),
        ))
    }

    /// 画面下部のステータスライン。左から prefix キー、今いる場所、状態ごとの Agent の数、
    /// 設定のエラーを並べる。prefix 入力待ちのときは prefix キーを強調する。
    fn render_status_line(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ui = &self.config.theme.ui;
        let armed = self.keymap.is_armed();
        let counts = AgentCounts::of(&self.agent_groups(cx));
        let agents = status_agents(counts).into_iter().map(|(state, count)| {
            let color = state_color(ui, state);
            div()
                .debug_selector(move || format!("status-agents-{}", state.label()))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.0))
                .ml(px(12.0))
                .text_color(rgb(if state == AgentState::Working {
                    ui.foreground
                } else {
                    color
                }))
                .child(icon(state_icon(state), 12.0).text_color(rgb(color)))
                .child(format!("{count} {}", state.label()))
        });
        let prefix = div()
            .debug_selector(|| "status-prefix".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.0))
            .h(px(STATUS_LINE_HEIGHT - 6.0))
            .px(px(7.0))
            .rounded(px(4.0))
            .border_1()
            .map(|chip| {
                if armed {
                    chip.bg(rgb(ui.raised_background))
                        .border_color(rgb(ui.prefix_indicator))
                        .text_color(rgb(ui.prefix_indicator))
                } else {
                    chip.border_color(rgb(ui.strong_border))
                        .text_color(rgb(ui.inactive_foreground))
                }
            })
            .child(icon(Icon::Keyboard, 12.0).text_color(rgb(if armed {
                ui.prefix_indicator
            } else {
                ui.inactive_foreground
            })))
            .child(self.prefix_label());
        // アクティブなペインがスクロールモードなら、その表示位置
        let scroll = self
            .active_tab()
            .and_then(Tab::active_terminal)
            .and_then(|view| view.read(cx).scroll_position())
            .map(|(offset, history)| {
                div()
                    .debug_selector(|| "status-scroll".into())
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(STATUS_LINE_HEIGHT - 6.0))
                    .ml(px(8.0))
                    .px(px(7.0))
                    .rounded(px(4.0))
                    .bg(rgb(ui.raised_background))
                    .text_color(rgb(ui.prefix_indicator))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(scroll_status(offset, history))
            });
        div()
            .debug_selector(|| "status-line".into())
            .flex()
            .flex_none()
            .items_center()
            .h(px(STATUS_LINE_HEIGHT))
            .px(px(8.0))
            .text_size(px(TEXT_SM))
            .bg(self.config.translucent(ui.bar_background))
            .border_t_1()
            .border_color(rgb(ui.bar_border))
            .child(prefix)
            .children(scroll)
            // 場所の表示が残りの幅を取り、Agent の数とエラーを右端に寄せる
            .child(
                div()
                    .debug_selector(|| "status-location".into())
                    .flex_1()
                    .min_w(px(0.0))
                    .ml(px(12.0))
                    .truncate()
                    .text_color(rgb(ui.inactive_foreground))
                    .children(self.status_location(cx)),
            )
            .children(agents)
            .children(self.missing_plugins_message().map(|message| {
                div()
                    .debug_selector(|| "plugins-missing".into())
                    .flex_none()
                    .ml(px(12.0))
                    .text_color(rgb(self.config.theme.ui.error))
                    .child(message)
            }))
            .children(self.config_error_message().map(|message| {
                div()
                    .debug_selector(|| "config-error".into())
                    .ml(px(12.0))
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(rgb(self.config.theme.ui.error))
                    .child(message)
            }))
    }

    /// 表示用の prefix キー（gpui の表記）。
    fn prefix_label(&self) -> String {
        self.keymap.prefix().unparse()
    }

    /// ステータスラインに出す設定のエラー。エラーが無ければ `None`。
    fn config_error_message(&self) -> Option<String> {
        config_error_message(&self.config_errors)
    }

    /// ステータスラインに出す、インストールされていないプラグインの数。全部あれば `None`。
    fn missing_plugins_message(&self) -> Option<String> {
        (!self.missing_plugins.is_empty()).then(|| {
            format!(
                "plugins: {} missing — run kugutsu install",
                self.missing_plugins.len()
            )
        })
    }

    /// prefix 入力待ちのとき、ステータスラインのすぐ上に重ねて出す次のキーの候補
    /// （vim の which-key 風）。ターミナルを縮めてリサイズさせないよう、レイアウトには
    /// 参加させずに重ねる。
    fn render_which_key(&self) -> impl IntoElement {
        let items = self
            .keymap
            .keymap()
            .entries()
            .into_iter()
            .map(|(key, description)| {
                let selector = format!("which-key:{key}:{description}");
                div()
                    .debug_selector(move || selector)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .w(px(WHICH_KEY_ITEM_WIDTH))
                    .overflow_hidden()
                    .child(
                        div().flex().flex_none().w(px(WHICH_KEY_KEY_WIDTH)).child(
                            keycap(&self.config.theme.ui, &key)
                                .debug_selector(move || format!("which-key-cap:{key}")),
                        ),
                    )
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_color(rgb(self.config.theme.ui.foreground))
                            .child(description),
                    )
            });
        // ステータスラインの上に浮かせたパネル。画面を縦に埋めないよう横幅いっぱいに並べる
        overlay_panel(&self.config.theme.ui)
            .debug_selector(|| "which-key".into())
            .absolute()
            .left(px(OVERLAY_MARGIN))
            .right(px(OVERLAY_MARGIN))
            .bottom(px(STATUS_LINE_HEIGHT + OVERLAY_MARGIN))
            .flex()
            .flex_wrap()
            .gap_y(px(6.0))
            .px(px(14.0))
            .py(px(10.0))
            .text_size(px(TEXT_MD))
            .children(items)
    }

    /// ウィンドウ全体に重ねるキーマップ一覧。背景をクリックすると閉じる。
    fn render_keymap_help(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ui = &self.config.theme.ui;
        // 分類ごとに見出しを付け、prefix 付きの割り当ての後に prefix を使わない割り当てを並べる
        let groups = self
            .keymap
            .keymap()
            .help_groups(&self.prefix_label())
            .into_iter()
            .map(|(group, entries)| {
                let rows = entries.into_iter().map(|(key, description)| {
                    let selector = format!("keymap-help:{key}:{description}");
                    div()
                        .debug_selector(move || selector)
                        .flex()
                        .items_center()
                        .gap(px(16.0))
                        .child(
                            div()
                                .flex()
                                .w(px(KEYMAP_KEY_COLUMN_WIDTH))
                                .flex_none()
                                .child(keycap(ui, &key)),
                        )
                        .child(
                            div()
                                .min_w(px(0.0))
                                .truncate()
                                .text_color(rgb(ui.foreground))
                                .child(description),
                        )
                });
                let name = group.label().to_lowercase();
                div()
                    .debug_selector(move || format!("keymap-help-group-{name}"))
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .pb(px(2.0))
                            .text_size(px(TEXT_SM))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(ui.inactive_foreground))
                            .child(group.label().to_uppercase()),
                    )
                    .children(rows)
            });
        let panel = overlay_panel(ui)
            .id("keymap-help")
            .debug_selector(|| "keymap-help".into())
            .occlude()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(20.0))
            .text_size(px(TEXT_MD))
            .child(
                div()
                    .text_size(px(TEXT_LG))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(ui.foreground))
                    .child("Key bindings"),
            )
            .children(groups)
            .child(
                div()
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(ui.inactive_foreground))
                    .child("esc / q to close"),
            );
        div()
            .id("keymap-help-backdrop")
            .debug_selector(|| "keymap-help-backdrop".into())
            .occlude()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(KEYMAP_BACKDROP))
            .on_click(cx.listener(|this, _, _, cx| this.close_keymap_help(cx)))
            .child(panel)
    }
}

/// which-key やキーマップ一覧に使う、浮いたパネル。
fn overlay_panel(ui: &UiColors) -> gpui::Div {
    div()
        .rounded(px(8.0))
        .border_1()
        .border_color(rgb(ui.strong_border))
        .bg(rgb(ui.overlay_background))
        .shadow(vec![BoxShadow {
            color: with_alpha(0x000000, 0.45).into(),
            offset: point(px(0.0), px(6.0)),
            blur_radius: px(20.0),
            spread_radius: px(0.0),
        }])
}

/// キーをキーキャップ風に描く。
fn keycap(ui: &UiColors, key: &str) -> gpui::Div {
    div()
        .flex_none()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .border_1()
        .border_b_2()
        .border_color(rgb(ui.strong_border))
        .bg(rgb(ui.raised_background))
        .text_size(px(TEXT_SM))
        .text_color(rgb(ui.foreground))
        .child(key.to_string())
}

/// 分割の中でのペインの立場。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaneState {
    /// 分割されていない、ただ 1 つのペイン。
    Only,
    Active,
    Inactive,
}

/// ペイン木の節を描画する。分割は子を均等な大きさで並べ、間を少し空ける。
/// `highlight` が指すペインは枠とグローで強調し、ほかのペインは薄くする。
/// `order` はペインを左上から並べた順で、デバッグ用セレクタ `pane-{n}` の番号に使う。
fn render_node(
    node: &Node<Pane>,
    highlight: Option<PaneId>,
    order: &[PaneId],
    config: &Config,
    cx: &mut Context<WorkspaceView>,
) -> AnyElement {
    match node {
        Node::Leaf { id, item } => {
            let id = *id;
            let number = order.iter().position(|&candidate| candidate == id);
            let state = match highlight {
                None => PaneState::Only,
                Some(active) if active == id => PaneState::Active,
                Some(_) => PaneState::Inactive,
            };
            let theme = &config.theme;
            div()
                .when_some(number, |pane, number| {
                    pane.debug_selector(move || format!("pane-{number}"))
                })
                .size_full()
                .p(px(PANE_PADDING))
                .overflow_hidden()
                .rounded(px(PANE_RADIUS))
                .border_1()
                .border_color(pane_border_color(theme, state == PaneState::Active))
                .bg(config.translucent(theme.terminal.background))
                .opacity(pane_opacity(config, state))
                .when(state == PaneState::Active, |pane| {
                    pane.shadow(vec![BoxShadow {
                        color: with_alpha(theme.ui.accent, 0.18).into(),
                        offset: point(px(0.0), px(0.0)),
                        blur_radius: px(12.0),
                        spread_radius: px(0.0),
                    }])
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| this.focus_pane(id, window, cx)),
                )
                .child(item.element())
                .into_any_element()
        }
        Node::Split { axis, children } => {
            let mut container = div().size_full().flex().gap(px(PANE_GAP));
            container = match axis {
                Axis::Horizontal => container.flex_row(),
                Axis::Vertical => container.flex_col(),
            };
            for child in children {
                container = container.child(
                    // 中身の大きさに引きずられず均等に分けるため、基準サイズ 0 から伸ばす
                    div()
                        .flex_1()
                        .flex_basis(px(0.0))
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .child(render_node(child, highlight, order, config, cx)),
                );
            }
            container.into_any_element()
        }
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .when_some(self.ui_font.clone(), |root, family| {
                root.font_family(family)
            })
            .flex()
            .flex_col()
            .capture_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.0))
                    .children(self.sidebar_visible.then(|| self.render_sidebar(cx)))
                    // タブバーはターミナル領域の上にだけ置く
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.render_workspace_bar(cx))
                            .child(self.render_tab_bar(cx))
                            .child(
                                div()
                                    .debug_selector(|| "panes".into())
                                    .bg(self
                                        .config
                                        .translucent(self.config.theme.ui.bar_background))
                                    .p(px(PANE_GAP))
                                    .flex_1()
                                    .min_h(px(0.0))
                                    .overflow_hidden()
                                    .children(self.render_panes(cx)),
                            ),
                    )
                    .children(self.render_plugin_sidebar()),
            )
            .child(self.render_status_line(cx))
            .when(self.keymap.is_armed(), |root| {
                root.child(deferred(self.render_which_key()).with_priority(OVERLAY_PRIORITY))
            })
            .when(self.keymap_help_visible, |root| {
                root.child(deferred(self.render_keymap_help(cx)).with_priority(OVERLAY_PRIORITY))
            })
    }
}

/// サイドバーの見出しの行（`AGENTS` やプラグインのセクション名）。右に要素を足せる。
fn sidebar_heading(ui: &UiColors, title: impl Into<SharedString>) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.0))
        .h(px(TAB_BAR_HEIGHT))
        .px(px(14.0))
        .text_size(px(TEXT_SM))
        .child(
            div()
                .flex_1()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(ui.inactive_foreground))
                .child(title.into()),
        )
}

/// workspace ライン・タブバー。項目は横スクロールし、右端の `<` `>` で 1 項目分ずつ動かす。
/// 項目の後ろの `+` で `new_command` を実行する。
/// `name` はデバッグ用セレクタ（`{name}-bar`, `{name}-scroll-left`, `{name}-new` など）の接頭辞。
fn scrollable_bar(
    name: &'static str,
    height: f32,
    scroll: &ScrollHandle,
    items: Vec<Stateful<gpui::Div>>,
    new_command: Command,
    config: &Config,
    cx: &mut Context<WorkspaceView>,
) -> gpui::Div {
    let ui = &config.theme.ui;
    let step = bar_item_step(config);
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(height))
        .px(px(BAR_PADDING))
        .text_size(px(TEXT_MD))
        .bg(config.translucent(ui.bar_background))
        .border_b_1()
        .border_color(rgb(ui.bar_border))
        .child(
            div()
                .id(SharedString::from(format!("{name}-bar")))
                .debug_selector(move || format!("{name}-bar"))
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .items_center()
                .gap(px(BAR_ITEM_GAP))
                .overflow_x_scroll()
                .track_scroll(scroll)
                .children(items)
                .child(bar_button(name, "new", Icon::Plus, ui).on_click(
                    cx.listener(move |this, _, window, cx| this.run(new_command, window, cx)),
                )),
        )
        .child(scroll_button(
            name,
            "left",
            Icon::ChevronLeft,
            step,
            scroll,
            ui,
            cx,
        ))
        .child(scroll_button(
            name,
            "right",
            Icon::ChevronRight,
            -step,
            scroll,
            ui,
            cx,
        ))
}

/// バーの小さなアイコンのボタン（`{name}-{action}`）。
fn bar_button(
    name: &'static str,
    action: &'static str,
    glyph: Icon,
    ui: &UiColors,
) -> Stateful<gpui::Div> {
    let hover_background = rgb(ui.raised_background);
    div()
        .id(SharedString::from(format!("{name}-{action}")))
        .debug_selector(move || format!("{name}-{action}"))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(BAR_BUTTON_SIZE))
        .rounded(px(BAR_ITEM_RADIUS))
        .text_color(rgb(ui.inactive_foreground))
        .cursor_pointer()
        .hover(move |button| button.bg(hover_background))
        // svg は親の文字色を継承しないので色を直接付ける
        .child(icon(glyph, 12.0).text_color(rgb(ui.inactive_foreground)))
}

/// バーを `delta` だけ横にスクロールするボタン（正の値で左端側へ戻る）。
fn scroll_button(
    name: &'static str,
    side: &'static str,
    glyph: Icon,
    delta: f32,
    scroll: &ScrollHandle,
    ui: &UiColors,
    cx: &mut Context<WorkspaceView>,
) -> impl IntoElement {
    let scroll = scroll.clone();
    let action = if side == "left" {
        "scroll-left"
    } else {
        "scroll-right"
    };
    bar_button(name, action, glyph, ui).on_click(cx.listener(move |_, _, _, cx| {
        scroll_by(&scroll, delta);
        cx.notify();
    }))
}

/// 横スクロール位置を `delta` だけ動かす（スクロールできる範囲に収める）。
fn scroll_by(scroll: &ScrollHandle, delta: f32) {
    let offset = scroll.offset();
    let min = -scroll.max_offset().width;
    let x = (offset.x + px(delta)).clamp(min, px(0.0));
    scroll.set_offset(point(x, offset.y));
}

/// バーの項目の幅と間隔を足した、スクロールボタンで 1 項目分動かす量。
fn bar_item_step(config: &Config) -> f32 {
    config.ui.item_width + BAR_ITEM_GAP
}

/// 項目に並べる Agent の状態のドット。注意が必要な順に、状態ごとに 1 つ。
fn agent_dots<'a>(agents: impl Iterator<Item = &'a AgentRow>) -> Vec<AgentState> {
    let states: Vec<_> = agents.map(|agent| agent.state).collect();
    [
        AgentState::Blocked,
        AgentState::Working,
        AgentState::Done,
        AgentState::Idle,
    ]
    .into_iter()
    .filter(|state| states.contains(state))
    .collect()
}

/// workspace ライン・タブバーの 1 項目（デバッグ用セレクタは `selector`）。アクティブなものは
/// 背景を浮かせて強調する。上下の段で揃うよう幅は固定し、収まらないラベルは省略する。
/// `dots` の Agent の状態をラベルの後ろに色付きの点で示す。
fn bar_item(
    selector: &str,
    active: bool,
    glyph: Icon,
    label: String,
    dots: &[AgentState],
    config: &Config,
) -> gpui::Div {
    let ui = &config.theme.ui;
    let text_color = if active {
        ui.foreground
    } else {
        ui.inactive_foreground
    };
    let hover_color = rgb(ui.foreground);
    let item_selector = selector.to_string();
    let icon_selector = format!("{selector}-icon-{}", glyph.name());
    let dots = dots.iter().map(|&state| {
        let dot_selector = format!("{selector}-dot-{}", state.label());
        div()
            .debug_selector(move || dot_selector)
            .flex_none()
            .size(px(6.0))
            .rounded_full()
            .bg(rgb(state_color(ui, state)))
    });
    div()
        .debug_selector(move || item_selector)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .w(px(config.ui.item_width))
        .h(px(BAR_BUTTON_SIZE))
        .overflow_hidden()
        .px(px(10.0))
        .rounded(px(BAR_ITEM_RADIUS))
        .border_1()
        .border_color(Rgba::default())
        .text_color(rgb(text_color))
        .cursor_pointer()
        .hover(move |item| item.text_color(hover_color))
        .when(active, |item| {
            item.bg(rgb(ui.raised_background))
                .border_color(rgb(ui.strong_border))
                .font_weight(FontWeight::MEDIUM)
        })
        .child(
            icon(glyph, 12.0)
                .debug_selector(move || icon_selector)
                .text_color(rgb(text_color)),
        )
        .child(div().flex_1().min_w(px(0.0)).truncate().child(label))
        .children(dots)
}

/// 同梱の SVG アイコン（色は `text_color` で付ける）。
pub(crate) fn icon(icon: Icon, size: f32) -> Svg {
    svg().path(icon.path()).flex_none().size(px(size))
}

/// Agent の状態のアイコン。working は回し、blocked は点滅させて注意を引く。
fn state_icon_element(state: AgentState, color: u32, id: impl Into<ElementId>) -> AnyElement {
    let element = icon(state_icon(state), 14.0).text_color(rgb(color));
    match state {
        AgentState::Working => spinning(element, id).into_any_element(),
        AgentState::Blocked => element
            .with_animation(
                id,
                Animation::new(PULSE_PERIOD)
                    .repeat()
                    .with_easing(pulsating_between(0.35, 1.0)),
                |svg, delta| svg.opacity(delta),
            )
            .into_any_element(),
        AgentState::Done | AgentState::Idle => element.into_any_element(),
    }
}

/// サイドバーで Agent の状態を表す色。
fn state_color(ui: &UiColors, state: AgentState) -> u32 {
    match state {
        AgentState::Working => ui.agent_working,
        AgentState::Blocked => ui.agent_blocked,
        AgentState::Done => ui.agent_done,
        AgentState::Idle => ui.inactive_foreground,
    }
}

/// ペインの枠の色。分割時のアクティブなペインだけを目立たせる。
fn pane_border_color(theme: &Theme, active: bool) -> Rgba {
    rgb(if active {
        theme.ui.active_pane_border
    } else {
        theme.ui.strong_border
    })
}

/// 設定の UI フォントを、インストール済みのフォントから決める。
fn resolve_ui_font(config: &Config, window: &Window) -> Option<SharedString> {
    crate::font::resolve_ui_family(
        config.ui_font_family.as_deref(),
        &window.text_system().all_font_names(),
    )
    .map(SharedString::from)
}

/// ペインの不透明度。分割時に非アクティブなペインだけを薄くする。
fn pane_opacity(config: &Config, state: PaneState) -> f32 {
    match state {
        PaneState::Inactive => config.inactive_pane_opacity,
        PaneState::Active | PaneState::Only => 1.0,
    }
}

/// 設定のエラーの表示。最初のエラーを出し、ほかにもあれば件数を添える。
fn config_error_message(errors: &[String]) -> Option<String> {
    let (first, rest) = errors.split_first()?;
    Some(if rest.is_empty() {
        first.clone()
    } else {
        format!("{first} (+{})", rest.len())
    })
}

/// スクロールモードのステータスの表示（最下部から何行さかのぼっているか / スクロールバックの行数）。
fn scroll_status(offset: usize, history: usize) -> String {
    format!("SCROLL [{offset}/{history}]")
}

/// タブバーに表示する名前（番号は prefix + 数字キーで選ぶときの番号）。
fn tab_label(index: usize, title: &str) -> String {
    format!("{}: {title}", index + 1)
}

/// workspace ラインに表示する名前。番号はタブと同じく prefix + 数字キーで選ぶときの番号。
/// 名前が無ければ `Workspace N` にする。
fn workspace_label(index: usize, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("{}: {name}", index + 1),
        None => format!("Workspace {}", index + 1),
    }
}

/// workspace の名前にする、作業ディレクトリのベース名。
/// ディレクトリが分からないときやベース名が無いとき（`/` など）は `None`。
fn workspace_name(dir: Option<&Path>) -> Option<String> {
    Some(dir?.file_name()?.to_string_lossy().into_owned())
}

/// [`Workspace::name`] の決め方。アクティブなペインが報告したディレクトリ `reported` があれば
/// そのベース名（ベース名の無い `/` などはパスそのもの。報告済みなら起動時の名前には戻さない）、
/// 無ければ [`Workspace::launch_name`] の `launch`。
fn display_name(reported: Option<&Path>, launch: Option<&str>) -> Option<String> {
    match reported {
        Some(dir) => Some(
            dir.file_name()
                .map_or_else(|| dir.to_string_lossy(), |name| name.to_string_lossy())
                .into_owned(),
        ),
        None => launch.map(String::from),
    }
}

/// Agent がタブの中のどこで動いているか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentPlace {
    /// GUI のビュー（チャットビュー）。分割できないので番号は要らない。
    Gui,
    /// ターミナルのペイン。タブの中で左上から数えた 1 始まりの番号。
    Pane(usize),
}

/// サイドバーで Agent が workspace の中のどのタブ・ペインにいるかを表す
/// （`1: claude · pane 2`、`2: Claude Code · GUI`）。
fn agent_location(tab_label: &str, place: AgentPlace) -> String {
    match place {
        AgentPlace::Gui => format!("{tab_label} · GUI"),
        AgentPlace::Pane(number) => format!("{tab_label} · pane {number}"),
    }
}

/// ステータスラインに出す場所（`1: kugutsu › 1: claude › pane 1/3`）。
fn status_location(
    workspace_label: &str,
    tab_label: &str,
    pane_number: usize,
    pane_count: usize,
) -> String {
    format!("{workspace_label} › {tab_label} › pane {pane_number}/{pane_count}")
}

/// ステータスラインに出す Agent の数。1 つ以上いる状態だけを working・blocked・done の順に
/// 並べる（idle は目を向ける必要が無いので出さない）。
fn status_agents(counts: AgentCounts) -> Vec<(AgentState, usize)> {
    [
        (AgentState::Working, counts.working),
        (AgentState::Blocked, counts.blocked),
        (AgentState::Done, counts.done),
    ]
    .into_iter()
    .filter(|&(_, count)| count > 0)
    .collect()
}

/// サイドバーの Agent の 1 行。
#[derive(Debug, Clone)]
struct AgentRow {
    workspace_index: usize,
    tab_index: usize,
    pane_id: PaneId,
    /// Agent の名前（`Claude Code` など）。
    label: String,
    state: AgentState,
    location: String,
    /// ユーザーが今見ているペインか。
    active: bool,
}

/// サイドバーの workspace ごとのまとまり。
#[derive(Debug, Clone)]
struct WorkspaceGroup {
    index: usize,
    active: bool,
    agents: Vec<AgentRow>,
}

/// 状態ごとの Agent の数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AgentCounts {
    working: usize,
    blocked: usize,
    done: usize,
    idle: usize,
}

impl AgentCounts {
    fn of(groups: &[WorkspaceGroup]) -> Self {
        let mut counts = Self::default();
        for agent in groups.iter().flat_map(|group| &group.agents) {
            *match agent.state {
                AgentState::Working => &mut counts.working,
                AgentState::Blocked => &mut counts.blocked,
                AgentState::Done => &mut counts.done,
                AgentState::Idle => &mut counts.idle,
            } += 1;
        }
        counts
    }

    fn total(self) -> usize {
        self.working + self.blocked + self.done + self.idle
    }
}

fn window_title(title: Option<&str>) -> &str {
    title.unwrap_or(DEFAULT_TITLE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentKind;
    use gpui::{TestAppContext, VisualTestContext};
    use std::cell::{Cell, RefCell};

    fn sleep_options() -> SpawnOptions {
        SpawnOptions {
            program: Some(("sleep".into(), vec!["30".into()])),
            cwd: None,
        }
    }

    /// テスト用の空のディレクトリ（実パス）。
    fn fresh_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("kugutsu-view-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    /// 最初のペインで `first` を動かし、以降のペインは `sleep` を動かすワークスペースを開く。
    fn open_workspace_with(
        cx: &mut TestAppContext,
        first: SpawnOptions,
    ) -> (Entity<WorkspaceView>, &mut VisualTestContext) {
        open_workspace_with_config(cx, first, Loaded::default())
    }

    fn open_workspace_with_config(
        cx: &mut TestAppContext,
        first: SpawnOptions,
        config: Loaded,
    ) -> (Entity<WorkspaceView>, &mut VisualTestContext) {
        open_workspace_with_loader(cx, first, config, Rc::new(Loaded::default))
    }

    fn open_workspace_with_loader(
        cx: &mut TestAppContext,
        first: SpawnOptions,
        config: Loaded,
        load_config: ConfigLoader,
    ) -> (Entity<WorkspaceView>, &mut VisualTestContext) {
        open_workspace_with_panes(cx, first, sleep_options(), config, load_config)
    }

    /// 最初のペインで `first` を、以降のペインで `later` を動かすワークスペースを開く。
    fn open_workspace_with_panes(
        cx: &mut TestAppContext,
        first: SpawnOptions,
        later: SpawnOptions,
        config: Loaded,
        load_config: ConfigLoader,
    ) -> (Entity<WorkspaceView>, &mut VisualTestContext) {
        let (terminal, events) = Terminal::spawn(first, INITIAL_SIZE).unwrap();
        cx.add_window_view(|window, cx| {
            WorkspaceView::new(terminal, events, later, config, load_config, window, cx)
        })
    }

    /// `init.lua` の内容から設定を読み込んでワークスペースを開く。
    fn open_workspace_with_init_lua<'a>(
        cx: &'a mut TestAppContext,
        init_lua: &str,
    ) -> (Entity<WorkspaceView>, &'a mut VisualTestContext) {
        let config = crate::config::evaluate(init_lua, crate::config::FILE_NAME);
        open_workspace_with_config(cx, sleep_options(), config)
    }

    /// 書き換えられる `init.lua` の内容から設定を読み込んでワークスペースを開く。
    /// 返す `RefCell` を書き換えてから `reload_config` すると、その内容を読み込み直す。
    fn open_reloadable_workspace<'a>(
        cx: &'a mut TestAppContext,
        init_lua: &str,
    ) -> (
        Entity<WorkspaceView>,
        &'a mut VisualTestContext,
        Rc<RefCell<String>>,
    ) {
        let source = Rc::new(RefCell::new(init_lua.to_string()));
        let load: ConfigLoader = Rc::new({
            let source = source.clone();
            move || crate::config::evaluate(&source.borrow(), crate::config::FILE_NAME)
        });
        let (workspace, cx) = open_workspace_with_loader(cx, sleep_options(), load(), load);
        (workspace, cx, source)
    }

    #[gpui::test]
    fn reload_applies_the_new_prefix(cx: &mut TestAppContext) {
        let (workspace, cx, source) = open_reloadable_workspace(cx, "");
        *source.borrow_mut() = r#"kugutsu.opt.prefix = "ctrl-a""#.into();
        cx.simulate_keystrokes("ctrl-b r");
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.prefix_label()),
            "ctrl-a"
        );
        cx.simulate_keystrokes("ctrl-b c");
        assert_eq!(active_tab_count(&workspace, cx), 1);
        cx.simulate_keystrokes("ctrl-a c");
        assert_eq!(active_tab_count(&workspace, cx), 2);
    }

    #[gpui::test]
    fn reload_replaces_lua_mappings(cx: &mut TestAppContext) {
        let (workspace, cx, source) = open_reloadable_workspace(
            cx,
            r#"kugutsu.keymap.set("<prefix>w", function() kugutsu.action.new_tab() end)"#,
        );
        cx.simulate_keystrokes("ctrl-b w");
        assert_eq!(active_tab_count(&workspace, cx), 2);
        *source.borrow_mut() =
            r#"kugutsu.keymap.set("<prefix>w", function() kugutsu.action.split_horizontal() end)"#
                .into();
        cx.simulate_keystrokes("ctrl-b r ctrl-b w");
        assert_eq!(active_tab_count(&workspace, cx), 2);
        assert_eq!(active_pane_count(&workspace, cx), 2);
    }

    #[gpui::test]
    fn reload_can_be_called_from_a_lua_mapping(cx: &mut TestAppContext) {
        let (workspace, cx, source) = open_reloadable_workspace(
            cx,
            r#"kugutsu.keymap.set("<prefix>u", function() kugutsu.action.reload_config() end)"#,
        );
        *source.borrow_mut() = r#"kugutsu.opt.font_size = 20"#.into();
        cx.simulate_keystrokes("ctrl-b u");
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.config.font_size, 20.0)
        });
        // 読み込み直した設定には `<prefix>u` が無い
        assert!(workspace.read_with(cx, |workspace, _| {
            workspace
                .keymap
                .keymap()
                .lookup(&crate::tabs::prefix::Trigger::parse("<prefix>u").unwrap())
                .is_none()
        }));
    }

    #[gpui::test]
    fn reload_shows_errors_and_keeps_values_set_before_them(cx: &mut TestAppContext) {
        let (workspace, cx, source) = open_reloadable_workspace(cx, "");
        cx.run_until_parked();
        assert!(cx.debug_bounds("config-error").is_none());
        *source.borrow_mut() = "kugutsu.opt.font_size = 20\nkugutsu.opt.foo = 1\n\
                                kugutsu.opt.line_height = 2"
            .into();
        cx.simulate_keystrokes("ctrl-b r");
        cx.run_until_parked();
        assert!(cx.debug_bounds("config-error").is_some());
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.config_error_message().as_deref(),
                Some("init.lua:2: unknown option 'foo'")
            );
            assert_eq!(workspace.config.font_size, 20.0);
            assert_eq!(workspace.config.line_height, Config::default().line_height);
        });

        // 直して読み込み直すとエラーは消える（gpui の debug_bounds は一度描いた要素を
        // 消さないので、表示ではなく状態で確かめる）
        *source.borrow_mut() = "kugutsu.opt.font_size = 20".into();
        cx.simulate_keystrokes("ctrl-b r");
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            None
        );
    }

    #[gpui::test]
    fn reload_updates_missing_plugins(cx: &mut TestAppContext) {
        let load: ConfigLoader = Rc::new(|| Loaded {
            missing_plugins: vec!["a.kugutsu".into()],
            ..Loaded::default()
        });
        let (workspace, cx) =
            open_workspace_with_loader(cx, sleep_options(), Loaded::default(), load);
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.missing_plugins_message()),
            None
        );
        cx.simulate_keystrokes("ctrl-b r");
        assert!(
            workspace
                .read_with(cx, |workspace, _| workspace.missing_plugins_message())
                .is_some()
        );
    }

    #[gpui::test]
    fn reload_applies_the_theme_to_every_pane(cx: &mut TestAppContext) {
        let (workspace, cx, source) = open_reloadable_workspace(cx, "");
        cx.simulate_keystrokes("ctrl-b v ctrl-b c");
        *source.borrow_mut() = r#"kugutsu.opt.theme = "kugutsu-light"
            kugutsu.opt.background_opacity = 0.8"#
            .into();
        cx.simulate_keystrokes("ctrl-b r");
        let light = crate::theme::builtin("kugutsu-light").unwrap().clone();
        let views: Vec<_> = workspace.read_with(cx, |workspace, _| {
            workspace
                .workspaces
                .iter()
                .flat_map(|workspace| workspace.tabs.iter())
                .flat_map(|tab| {
                    tab.panes
                        .iter()
                        .filter_map(|(_, pane)| pane.terminal().cloned())
                })
                .collect()
        });
        assert_eq!(views.len(), 3);
        for view in views {
            view.read_with(cx, |view, _| assert_eq!(view.colors(), &light.terminal));
        }
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.config.theme, light);
            assert_eq!(workspace.config.background_opacity, 0.8);
        });
    }

    #[gpui::test]
    fn configured_prefix_drives_commands(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(cx, r#"kugutsu.opt.prefix = "ctrl-a""#);
        cx.simulate_keystrokes("ctrl-b c");
        assert_eq!(active_tab_count(&workspace, cx), 1);
        cx.simulate_keystrokes("ctrl-a c");
        assert_eq!(active_tab_count(&workspace, cx), 2);
    }

    #[gpui::test]
    fn configured_prefix_is_shown(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(cx, r#"kugutsu.opt.prefix = "ctrl-a""#);
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.prefix_label()),
            "ctrl-a"
        );
        cx.simulate_keystrokes("ctrl-a");
        cx.run_until_parked();
        assert!(cx.debug_bounds("which-key").is_some());
    }

    #[gpui::test]
    fn ui_font_follows_the_config(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_workspace_with_init_lua(cx, r#"kugutsu.opt.ui_font_family = "Some Sans""#);
        let expected = cx.update(|window, _| {
            crate::font::resolve_ui_family(
                Some("Some Sans"),
                &window.text_system().all_font_names(),
            )
        });
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.ui_font.clone()),
            expected.map(SharedString::from)
        );
    }

    #[gpui::test]
    fn config_errors_are_shown_in_status_line(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(cx, "kugutsu.opt.foo = 1");
        cx.run_until_parked();
        let error = bounds(cx, "config-error");
        assert!(bounds(cx, "status-line").contains(&error.center()));
        let message = workspace.read_with(cx, |workspace, _| workspace.config_error_message());
        assert_eq!(message.as_deref(), Some("init.lua:1: unknown option 'foo'"));
    }

    #[gpui::test]
    fn unknown_theme_is_reported_and_falls_back_to_default(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(cx, "kugutsu.opt.theme = 'nope'");
        cx.run_until_parked();
        assert!(cx.debug_bounds("config-error").is_some());
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.config_error_message().as_deref(),
                Some("kugutsu.opt.theme: unknown theme 'nope'")
            );
            assert_eq!(workspace.config.theme, crate::theme::Theme::default());
        });
    }

    #[gpui::test]
    fn no_config_error_without_errors(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.run_until_parked();
        assert!(cx.debug_bounds("config-error").is_none());
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            None
        );
    }

    #[gpui::test]
    fn missing_plugins_are_shown_in_status_line(cx: &mut TestAppContext) {
        let config = Loaded {
            missing_plugins: vec!["a.kugutsu".into(), "b.kugutsu".into()],
            errors: vec!["boom".into()],
            ..Loaded::default()
        };
        let (workspace, cx) = open_workspace_with_config(cx, sleep_options(), config);
        cx.run_until_parked();
        let missing = bounds(cx, "plugins-missing");
        assert!(bounds(cx, "status-line").contains(&missing.center()));
        // 設定のエラーと並べて出す
        assert!(missing.right() <= bounds(cx, "config-error").left());
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.missing_plugins_message()),
            Some("plugins: 2 missing — run kugutsu install".to_string())
        );
    }

    #[gpui::test]
    fn no_missing_plugins_message_when_all_are_installed(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.run_until_parked();
        assert!(cx.debug_bounds("plugins-missing").is_none());
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.missing_plugins_message()),
            None
        );
    }

    #[test]
    fn config_error_message_counts_extra_errors() {
        let errors = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(config_error_message(&errors).as_deref(), Some("a (+2)"));
        assert_eq!(config_error_message(&errors[..1]).as_deref(), Some("a"));
        assert_eq!(config_error_message(&[]), None);
    }

    fn light() -> crate::theme::Theme {
        crate::theme::builtin("kugutsu-light").unwrap().clone()
    }

    #[test]
    fn state_colors_come_from_the_theme() {
        let ui = light().ui;
        assert_eq!(state_color(&ui, AgentState::Working), ui.agent_working);
        assert_eq!(state_color(&ui, AgentState::Blocked), ui.agent_blocked);
        assert_eq!(state_color(&ui, AgentState::Done), ui.agent_done);
        assert_eq!(state_color(&ui, AgentState::Idle), ui.inactive_foreground);
    }

    #[test]
    fn pane_border_uses_the_theme() {
        let theme = light();
        assert_eq!(
            pane_border_color(&theme, true),
            rgb(theme.ui.active_pane_border)
        );
        assert_eq!(
            pane_border_color(&theme, false),
            rgb(theme.ui.strong_border)
        );
    }

    #[test]
    fn only_inactive_split_panes_are_dimmed() {
        let config = Config {
            inactive_pane_opacity: 0.6,
            ..Config::default()
        };
        assert_eq!(pane_opacity(&config, PaneState::Inactive), 0.6);
        assert_eq!(pane_opacity(&config, PaneState::Active), 1.0);
        assert_eq!(pane_opacity(&config, PaneState::Only), 1.0);
    }

    #[gpui::test]
    fn split_panes_are_separated_by_a_gap(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b v");
        cx.run_until_parked();
        let left = bounds(cx, "pane-0");
        let right = bounds(cx, "pane-1");
        assert_eq!(right.left() - left.right(), px(PANE_GAP));
        assert_eq!(left.top(), right.top());
        // ペイン領域の縁からも離す
        assert_eq!(left.left() - bounds(cx, "panes").left(), px(PANE_GAP));
    }

    #[gpui::test]
    fn clicking_a_terminal_pane_makes_it_active(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        let active = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |workspace, _| {
                workspace
                    .active_tab()
                    .and_then(Tab::active_terminal)
                    .map(|view| view.entity_id())
            })
        };
        let first = active(cx);
        cx.simulate_keystrokes("ctrl-b v");
        cx.run_until_parked();
        let second = active(cx);
        assert_ne!(first, second);
        // ターミナルがクリックで選択を始めても、親がペインをアクティブにする
        click(cx, "pane-0");
        assert_eq!(active(cx), first);
        click(cx, "pane-1");
        assert_eq!(active(cx), second);
    }

    #[gpui::test]
    fn panes_use_the_configured_theme(cx: &mut TestAppContext) {
        let theme = light();
        let config = Loaded {
            config: Config {
                theme: theme.clone(),
                ..Config::default()
            },
            ..Loaded::default()
        };
        let (workspace, cx) = open_workspace_with_config(cx, sleep_options(), config);
        // 後から開いたタブのペインもテーマを使う
        cx.simulate_keystrokes("ctrl-b c");
        workspace.read_with(cx, |workspace, cx| {
            let view = workspace
                .active_tab()
                .and_then(Tab::active_terminal)
                .unwrap()
                .read(cx);
            assert_eq!(view.colors(), &theme.terminal);
        });
    }

    #[gpui::test]
    fn panes_use_theme_overrides_from_init_lua(cx: &mut TestAppContext) {
        let config = crate::config::evaluate(
            r##"kugutsu.opt.theme = "kugutsu-light"
            kugutsu.opt.theme_overrides = {
                terminal = { background = "#010203" },
                ui = { active_pane_border = "#040506" },
            }"##,
            "init.lua",
        );
        assert_eq!(config.errors, Vec::<String>::new());
        let (workspace, cx) = open_workspace_with_config(cx, sleep_options(), config);
        cx.simulate_keystrokes("ctrl-b c");
        workspace.read_with(cx, |workspace, cx| {
            let view = workspace
                .active_tab()
                .and_then(Tab::active_terminal)
                .unwrap()
                .read(cx);
            assert_eq!(view.colors().background, 0x010203);
            assert_eq!(view.colors().foreground, light().terminal.foreground);
            assert_eq!(
                pane_border_color(&workspace.config.theme, true),
                rgb(0x040506)
            );
        });
    }

    /// シェルの代わりに終了しない軽いプログラムを動かすワークスペースを開く。
    fn open_workspace(cx: &mut TestAppContext) -> (Entity<WorkspaceView>, &mut VisualTestContext) {
        open_workspace_with(cx, sleep_options())
    }

    /// `claude` という名前で動く（Claude Code として検出される）偽の Agent。
    fn fake_claude() -> SpawnOptions {
        // テストは並行に動くので、呼ぶたびに別のディレクトリを使う。動いているバイナリを
        // 別のテストが上書きすると、macOS では署名が壊れてプロセスが kill される
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kugutsu-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("claude");
        let args = write_fake_claude(&program);
        SpawnOptions {
            program: Some((program.to_string_lossy().into_owned(), args)),
            cwd: None,
        }
    }

    /// Linux はシェバンのスクリプトでも comm がスクリプト名になる。NixOS には `/bin/sleep` が
    /// 無いので、スクリプトで `sleep` を呼ぶ。
    #[cfg(not(target_os = "macos"))]
    fn write_fake_claude(path: &std::path::Path) -> Vec<String> {
        std::fs::write(path, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        Vec::new()
    }

    /// macOS はシェバンのスクリプトをインタプリタの名前で報告するので、`sleep` 自体を
    /// `claude` という名前でコピーする。コピーは Apple のプラットフォームバイナリの署名を
    /// 持ったままで、システムの場所の外では実行時に kill されるので、ad-hoc で署名し直す。
    #[cfg(target_os = "macos")]
    fn write_fake_claude(path: &std::path::Path) -> Vec<String> {
        std::fs::copy("/bin/sleep", path).unwrap();
        let output = std::process::Command::new("/usr/bin/codesign")
            .args(["--sign", "-", "--force"])
            .arg(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "codesign failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        vec!["30".to_string()]
    }

    /// ポーリングを進め、条件を満たすまで待つ（PTY 上のプロセスは実時間で動くため）。
    fn poll_until(
        workspace: &Entity<WorkspaceView>,
        cx: &mut VisualTestContext,
        mut done: impl FnMut(&WorkspaceView, &App) -> bool,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            cx.executor().advance_clock(AGENT_POLL_INTERVAL);
            cx.run_until_parked();
            if workspace.read_with(cx, |workspace, cx| done(workspace, cx)) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "condition never met");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// アクティブな workspace の位置と、その中のアクティブなタブの位置。
    fn active_position(
        workspace: &Entity<WorkspaceView>,
        cx: &mut VisualTestContext,
    ) -> (usize, usize) {
        workspace.read_with(cx, |w, _| {
            (
                w.workspaces.active_index(),
                w.active_tabs().unwrap().active_index(),
            )
        })
    }

    fn workspace_count(workspace: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> usize {
        workspace.read_with(cx, |w, _| w.workspaces.iter().count())
    }

    fn active_tab_count(workspace: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> usize {
        workspace.read_with(cx, |w, _| w.active_tabs().unwrap().iter().count())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[gpui::test]
    fn clicking_agent_in_sidebar_focuses_its_tab(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with(cx, fake_claude());
        cx.simulate_keystrokes("ctrl-b c");
        assert_eq!(active_position(&workspace, cx), (0, 1));

        poll_until(&workspace, cx, |workspace, cx| {
            let first_tab = workspace.active_tabs().unwrap().iter().next().unwrap();
            first_tab
                .active_terminal()
                .is_some_and(|view| view.read(cx).agent().is_some())
        });

        let row = cx.debug_bounds("agent-0").expect("agent row is rendered");
        cx.simulate_click(row.center(), gpui::Modifiers::none());
        assert_eq!(active_position(&workspace, cx), (0, 0));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[gpui::test]
    fn clicking_agent_in_other_workspace_switches_to_it(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with(cx, fake_claude());
        cx.simulate_keystrokes("ctrl-b shift-c");
        assert_eq!(active_position(&workspace, cx), (1, 0));

        poll_until(&workspace, cx, |workspace, cx| {
            let first = workspace.workspaces.iter().next().unwrap();
            first
                .tabs
                .active()
                .and_then(Tab::active_terminal)
                .is_some_and(|view| view.read(cx).agent().is_some())
        });

        let row = cx.debug_bounds("agent-0").expect("agent row is rendered");
        cx.simulate_click(row.center(), gpui::Modifiers::none());
        assert_eq!(active_position(&workspace, cx), (0, 0));
    }

    #[gpui::test]
    fn prefix_shift_c_opens_new_workspace(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        assert_eq!(workspace_count(&workspace, cx), 1);

        cx.simulate_keystrokes("ctrl-b shift-c");
        assert_eq!(workspace_count(&workspace, cx), 2);
        assert_eq!(active_position(&workspace, cx), (1, 0));
        assert_eq!(active_tab_count(&workspace, cx), 1);
    }

    #[gpui::test]
    fn workspaces_keep_their_own_tabs(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b c");
        cx.simulate_keystrokes("ctrl-b shift-c");
        assert_eq!(active_tab_count(&workspace, cx), 1);

        cx.simulate_keystrokes("ctrl-b shift-p");
        assert_eq!(active_position(&workspace, cx), (0, 1));
        assert_eq!(active_tab_count(&workspace, cx), 2);

        cx.simulate_keystrokes("ctrl-b shift-n");
        assert_eq!(active_position(&workspace, cx), (1, 0));
        // 末尾からは先頭へ循環する
        cx.simulate_keystrokes("ctrl-b shift-n");
        assert_eq!(active_position(&workspace, cx), (0, 1));
    }

    #[gpui::test]
    fn clicking_workspace_selects_it(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b shift-c");
        assert_eq!(active_position(&workspace, cx), (1, 0));

        let item = cx
            .debug_bounds("workspace-0")
            .expect("workspace item is rendered");
        cx.simulate_click(item.center(), gpui::Modifiers::none());
        assert_eq!(active_position(&workspace, cx), (0, 0));
    }

    #[gpui::test]
    fn workspace_and_tab_items_have_same_width(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace(cx);
        cx.run_until_parked();

        let workspace_item = cx
            .debug_bounds("workspace-0")
            .expect("workspace item is rendered");
        let tab_item = cx.debug_bounds("tab-0").expect("tab item is rendered");
        // ラベルの長さ（"1: kugutsu" と "1: shell"）が違っても幅は揃う
        assert_eq!(workspace_item.size.width, tab_item.size.width);
        assert_eq!(
            workspace_item.size.width,
            px(Config::default().ui.item_width)
        );
        // 上下の段で項目の左端も揃う
        assert_eq!(workspace_item.left(), tab_item.left());
    }

    #[gpui::test]
    fn bar_item_width_is_configurable(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace_with_init_lua(cx, "kugutsu.ui.item_width = 200");
        cx.run_until_parked();
        assert_eq!(bounds(cx, "workspace-0").size.width, px(200.0));
        assert_eq!(bounds(cx, "tab-0").size.width, px(200.0));
    }

    #[gpui::test]
    fn plus_buttons_open_a_workspace_and_a_tab(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.run_until_parked();
        click(cx, "tab-new");
        assert_eq!(active_tab_count(&workspace, cx), 2);
        click(cx, "workspace-new");
        assert_eq!(workspace_count(&workspace, cx), 2);
        assert_eq!(active_position(&workspace, cx), (1, 0));
    }

    #[gpui::test]
    fn bar_items_show_agent_state_dots(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_agents(cx);
        // workspace 1 は blocked と working、workspace 2 は done
        assert!(
            bounds(cx, "workspace-0").contains(&bounds(cx, "workspace-0-dot-blocked").center())
        );
        assert!(cx.debug_bounds("workspace-0-dot-working").is_some());
        assert!(cx.debug_bounds("workspace-1-dot-done").is_some());
        assert!(cx.debug_bounds("tab-0-dot-blocked").is_some());
        assert_eq!(
            workspace.read_with(cx, |w, cx| {
                let groups = w.agent_groups(cx);
                (
                    agent_dots(groups[0].agents.iter()),
                    agent_dots(groups[2].agents.iter()),
                )
            }),
            (vec![AgentState::Blocked, AgentState::Working], vec![])
        );
    }

    /// 項目が 5 個ほどしか並ばない幅のウィンドウで、`keys` を `count` 回押す。
    fn overflow_bar(cx: &mut VisualTestContext, keys: &str, count: usize) {
        cx.simulate_resize(gpui::size(px(800.0), px(500.0)));
        for _ in 0..count {
            cx.simulate_keystrokes(keys);
        }
        cx.run_until_parked();
    }

    fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> gpui::Bounds<gpui::Pixels> {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is rendered"))
    }

    /// 今の状態を描くと `selector` の要素が出るか（[`crate::test_support::is_rendered`]）。
    fn is_rendered(cx: &mut VisualTestContext, selector: &'static str) -> bool {
        crate::test_support::is_rendered::<WorkspaceView>(cx, selector)
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let center = bounds(cx, selector).center();
        cx.simulate_click(center, gpui::Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn active_tab_stays_visible_when_tabs_overflow(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace(cx);
        overflow_bar(cx, "ctrl-b c", 8);

        // 末尾の（アクティブな）タブは右端のボタンより左に収まる
        let last = bounds(cx, "tab-8");
        let button = bounds(cx, "tab-scroll-left");
        assert!(last.right() <= button.left(), "{last:?} / {button:?}");

        // 先頭のタブへ切り替えると、そこが見える位置まで戻る
        cx.simulate_keystrokes("ctrl-b 1");
        cx.run_until_parked();
        let bar = bounds(cx, "tab-bar");
        assert!(bounds(cx, "tab-0").left() >= bar.left());
    }

    #[gpui::test]
    fn scroll_buttons_scroll_tab_bar_by_one_item(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace(cx);
        overflow_bar(cx, "ctrl-b c", 8);
        let start = bounds(cx, "tab-0").left();

        click(cx, "tab-scroll-left");
        assert_eq!(
            bounds(cx, "tab-0").left(),
            start + px(bar_item_step(&Config::default()))
        );

        click(cx, "tab-scroll-right");
        assert_eq!(bounds(cx, "tab-0").left(), start);
    }

    #[gpui::test]
    fn scroll_buttons_scroll_workspace_bar_by_one_item(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace(cx);
        overflow_bar(cx, "ctrl-b shift-c", 8);
        let last = bounds(cx, "workspace-8");
        assert!(last.right() <= bounds(cx, "workspace-scroll-left").left());
        let start = bounds(cx, "workspace-0").left();

        click(cx, "workspace-scroll-left");
        assert_eq!(
            bounds(cx, "workspace-0").left(),
            start + px(bar_item_step(&Config::default()))
        );

        click(cx, "workspace-scroll-right");
        assert_eq!(bounds(cx, "workspace-0").left(), start);
    }

    #[gpui::test]
    fn closing_last_tab_closes_workspace(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b shift-c");
        assert_eq!(workspace_count(&workspace, cx), 2);

        cx.simulate_keystrokes("ctrl-b x");
        assert_eq!(workspace_count(&workspace, cx), 1);
        assert_eq!(active_position(&workspace, cx), (0, 0));
    }

    #[test]
    fn workspace_label_numbers_from_one() {
        assert_eq!(workspace_label(0, Some("kugutsu")), "1: kugutsu");
        assert_eq!(workspace_label(2, Some("dotfiles")), "3: dotfiles");
    }

    #[test]
    fn workspace_label_without_a_name_falls_back_to_the_index() {
        assert_eq!(workspace_label(0, None), "Workspace 1");
        assert_eq!(workspace_label(2, None), "Workspace 3");
    }

    #[test]
    fn workspace_name_is_the_base_name_of_the_directory() {
        assert_eq!(
            workspace_name(Some(Path::new("/home/me/ghq/github.com/myuron/kugutsu"))),
            Some("kugutsu".to_string())
        );
        assert_eq!(
            workspace_name(Some(Path::new("/home/me/dotfiles/"))),
            Some("dotfiles".to_string())
        );
    }

    #[test]
    fn workspace_name_is_none_without_a_base_name() {
        assert_eq!(workspace_name(Some(Path::new("/"))), None);
        assert_eq!(workspace_name(None), None);
    }

    /// テストを動かしているディレクトリ（新しいペインが始まるディレクトリ）で作った、
    /// `index` 番目の workspace のラベル。ベース名が無い（`/` で動かした）ときは `Workspace N`。
    fn launch_dir_label(index: usize) -> String {
        let name = std::env::current_dir()
            .ok()
            .and_then(|dir| Some(dir.file_name()?.to_string_lossy().into_owned()));
        match name {
            Some(name) => format!("{}: {name}", index + 1),
            None => format!("Workspace {}", index + 1),
        }
    }

    #[gpui::test]
    fn workspaces_are_named_after_the_launch_directory(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b shift-c");
        assert_eq!(
            workspace.read_with(cx, |w, cx| w.workspace_labels(cx)),
            vec![launch_dir_label(0), launch_dir_label(1)]
        );
    }

    #[test]
    fn display_name_prefers_the_reported_directory() {
        assert_eq!(
            display_name(Some(Path::new("/home/me/alpha")), Some("kugutsu")),
            Some("alpha".to_string())
        );
        assert_eq!(
            display_name(Some(Path::new("/home/me/alpha")), None),
            Some("alpha".to_string())
        );
    }

    #[test]
    fn display_name_shows_the_root_instead_of_falling_back() {
        assert_eq!(
            display_name(Some(Path::new("/")), Some("kugutsu")),
            Some("/".to_string())
        );
    }

    #[test]
    fn display_name_falls_back_to_the_launch_name() {
        assert_eq!(
            display_name(None, Some("kugutsu")),
            Some("kugutsu".to_string())
        );
        assert_eq!(display_name(None, None), None);
    }

    #[test]
    fn display_name_replaces_non_utf8_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let dir = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/a\xff"));
        assert_eq!(display_name(Some(dir), None), Some("a\u{FFFD}".to_string()));
    }

    /// `script` を `sh -c` で動かす。
    fn sh(script: impl Into<String>) -> SpawnOptions {
        SpawnOptions {
            program: Some(("sh".into(), vec!["-c".into(), script.into()])),
            cwd: None,
        }
    }

    /// `dir` を OSC 7 で報告する `printf`。
    fn report(dir: &str) -> String {
        format!("printf '\\033]7;file://host{dir}\\007'")
    }

    /// `dir` を報告してから動き続ける（ペインが閉じない）プログラム。
    fn reporting(dir: &str) -> SpawnOptions {
        sh(format!("{}; sleep 30", report(dir)))
    }

    /// 最初のペインで `first` を、以降のペインで `later` を動かすワークスペースを開く。
    fn open_workspace_reporting(
        cx: &mut TestAppContext,
        first: SpawnOptions,
        later: SpawnOptions,
    ) -> (Entity<WorkspaceView>, &mut VisualTestContext) {
        open_workspace_with_panes(
            cx,
            first,
            later,
            Loaded::default(),
            Rc::new(Loaded::default),
        )
    }

    /// workspace のラベルが `expected` になるまで待つ（シェルは実時間で報告するため）。
    ///
    /// gpui のテストからは描いた文字を読めないので、workspace ライン・サイドバー・ステータス
    /// ラインがどれも使う `workspace_label_at` の結果で確かめる。描き直すことは
    /// `workspace_name_follows_a_new_directory` が notify で確かめる。
    fn wait_for_labels(
        workspace: &Entity<WorkspaceView>,
        cx: &mut VisualTestContext,
        expected: &[&str],
    ) {
        wait_for(cx, |cx| {
            let labels = workspace.read_with(cx, |w, cx| w.workspace_labels(cx));
            if labels == expected {
                Ok(())
            } else {
                Err(format!("with labels {labels:?}, expected {expected:?}"))
            }
        });
    }

    #[gpui::test]
    fn workspace_is_named_after_the_reported_directory(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with(cx, reporting("/tmp/alpha"));
        wait_for_labels(&workspace, cx, &["1: alpha"]);
        // ステータスラインの場所も同じ名前になる
        let location = workspace.read_with(cx, |w, cx| w.status_location(cx));
        assert!(
            location
                .as_deref()
                .is_some_and(|l| l.starts_with("1: alpha ›")),
            "{location:?}"
        );
    }

    #[gpui::test]
    fn workspace_name_follows_a_new_directory(cx: &mut TestAppContext) {
        let script = format!(
            "{}; read _; {}; sleep 30",
            report("/tmp/alpha"),
            report("/tmp/beta")
        );
        let (workspace, cx) = open_workspace_with(cx, sh(script));
        wait_for_labels(&workspace, cx, &["1: alpha"]);
        cx.run_until_parked();
        let (notifications, _subscription) = count_notifications(&workspace, cx);
        cx.simulate_keystrokes("enter");
        wait_for_labels(&workspace, cx, &["1: beta"]);
        // ラベルが変わったことを描き直して見せる
        assert!(notifications.get() > 0);
    }

    #[gpui::test]
    fn workspace_name_follows_the_active_pane(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_workspace_reporting(cx, reporting("/tmp/alpha"), reporting("/tmp/beta"));
        wait_for_labels(&workspace, cx, &["1: alpha"]);
        cx.simulate_keystrokes("ctrl-b v");
        wait_for_labels(&workspace, cx, &["1: beta"]);
        cx.simulate_keystrokes("ctrl-b h");
        wait_for_labels(&workspace, cx, &["1: alpha"]);
    }

    #[gpui::test]
    fn workspace_name_falls_back_when_the_active_pane_has_not_reported(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_workspace_reporting(cx, reporting("/tmp/alpha"), sleep_options());
        wait_for_labels(&workspace, cx, &["1: alpha"]);
        cx.simulate_keystrokes("ctrl-b v");
        wait_for_labels(&workspace, cx, &[&launch_dir_label(0)]);
        cx.simulate_keystrokes("ctrl-b h");
        wait_for_labels(&workspace, cx, &["1: alpha"]);
    }

    #[gpui::test]
    fn workspace_name_follows_the_active_tab(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_workspace_reporting(cx, reporting("/tmp/alpha"), reporting("/tmp/beta"));
        wait_for_labels(&workspace, cx, &["1: alpha"]);
        cx.simulate_keystrokes("ctrl-b c");
        wait_for_labels(&workspace, cx, &["1: beta"]);
        cx.simulate_keystrokes("ctrl-b p");
        wait_for_labels(&workspace, cx, &["1: alpha"]);
    }

    #[gpui::test]
    fn each_workspace_follows_its_own_active_pane(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_workspace_reporting(cx, reporting("/tmp/alpha"), reporting("/tmp/beta"));
        wait_for_labels(&workspace, cx, &["1: alpha"]);
        cx.simulate_keystrokes("ctrl-b shift-c");
        wait_for_labels(&workspace, cx, &["1: alpha", "2: beta"]);
        cx.simulate_keystrokes("ctrl-b shift-p");
        // workspace 1 に戻っても、どちらも自分のペインの名前のまま
        assert_eq!(active_position(&workspace, cx).0, 0);
        wait_for_labels(&workspace, cx, &["1: alpha", "2: beta"]);
    }

    #[test]
    fn agent_location_includes_tab_and_pane() {
        assert_eq!(
            agent_location(&tab_label(1, "kugutsu"), AgentPlace::Pane(2)),
            "2: kugutsu · pane 2"
        );
        assert_eq!(
            agent_location(&tab_label(0, "shell"), AgentPlace::Pane(1)),
            "1: shell · pane 1"
        );
    }

    #[test]
    fn agent_location_marks_gui_views() {
        assert_eq!(
            agent_location(&tab_label(1, "Claude Code"), AgentPlace::Gui),
            "2: Claude Code · GUI"
        );
    }

    /// `workspace_index` 番目の workspace・`tab_index` 番目のタブの `pane_nth` 番目のペインに
    /// Agent がいることにする（ポーリングを進めない限り上書きされない）。
    fn inject_terminal_agent(
        workspace: &Entity<WorkspaceView>,
        cx: &mut VisualTestContext,
        (workspace_index, tab_index, pane_nth): (usize, usize, usize),
        kind: AgentKind,
        state: AgentState,
    ) {
        let view = workspace.read_with(cx, |w, _| {
            let tab = w
                .workspaces
                .iter()
                .nth(workspace_index)
                .and_then(|ws| ws.tabs.iter().nth(tab_index))
                .unwrap();
            tab.panes
                .iter()
                .nth(pane_nth)
                .unwrap()
                .1
                .terminal()
                .unwrap()
                .clone()
        });
        view.update(cx, |view, _| {
            view.set_agent(Some(AgentTracker { kind, state }))
        });
        workspace.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }

    /// Agent が 3 つの workspace にまたがる状態。workspace 1 のタブ 1 は 2 ペイン。
    fn open_workspace_with_agents(
        cx: &mut TestAppContext,
    ) -> (Entity<WorkspaceView>, &mut VisualTestContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b v");
        cx.simulate_keystrokes("ctrl-b shift-c");
        cx.simulate_keystrokes("ctrl-b shift-c");
        cx.simulate_keystrokes("ctrl-b shift-n");
        inject_terminal_agent(
            &workspace,
            cx,
            (0, 0, 0),
            AgentKind::Codex,
            AgentState::Blocked,
        );
        let claude = AgentKind::ClaudeCode;
        inject_terminal_agent(&workspace, cx, (0, 0, 1), claude, AgentState::Working);
        inject_terminal_agent(&workspace, cx, (1, 0, 0), claude, AgentState::Done);
        (workspace, cx)
    }

    #[gpui::test]
    fn agents_are_grouped_by_workspace(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_agents(cx);
        let groups = workspace.read_with(cx, |w, cx| w.agent_groups(cx));
        let summary: Vec<_> = groups
            .iter()
            .map(|group| {
                let agents: Vec<_> = group
                    .agents
                    .iter()
                    .map(|agent| (agent.label.as_str(), agent.state, agent.location.as_str()))
                    .collect();
                (group.index, group.active, agents)
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    0,
                    true,
                    vec![
                        ("Codex", AgentState::Blocked, "1: shell · pane 1"),
                        ("Claude Code", AgentState::Working, "1: shell · pane 2"),
                    ]
                ),
                (
                    1,
                    false,
                    vec![("Claude Code", AgentState::Done, "1: shell · pane 1")]
                ),
                (2, false, vec![]),
            ]
        );
    }

    #[gpui::test]
    fn sidebar_lists_agents_under_their_workspace(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace_with_agents(cx);
        let top = |cx: &mut VisualTestContext, selector| bounds(cx, selector).top();
        let order = [
            "agent-group-0",
            "agent-0",
            "agent-1",
            "agent-group-1",
            "agent-2",
            "agent-group-2",
        ];
        let tops: Vec<_> = order.iter().map(|selector| top(cx, selector)).collect();
        assert!(tops.windows(2).all(|pair| pair[0] < pair[1]), "{tops:?}");
        // Agent のいない workspace は見出しだけ
        assert!(cx.debug_bounds("agent-group-2-empty").is_some());
        // Agent のいるアクティブな workspace には current と出す
        assert!(cx.debug_bounds("agent-group-0-current").is_some());
        // 見出しから Agent へ糸のような線でつなぐ
        let strings = bounds(cx, "agent-group-0-strings");
        assert!(strings.contains(&bounds(cx, "agent-1").center()));
    }

    #[gpui::test]
    fn sidebar_header_counts_blocked_agents(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_agents(cx);
        let (blocked, total) =
            workspace.read_with(cx, |w, cx| w.sidebar_counts(&w.agent_groups(cx)));
        assert_eq!(blocked.as_deref(), Some("1 blocked"));
        assert_eq!(total, "3 total");
        assert!(cx.debug_bounds("agents-blocked-count").is_some());
    }

    #[gpui::test]
    fn sidebar_header_hides_blocked_count_without_blocked_agents(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.run_until_parked();
        assert!(cx.debug_bounds("agents-blocked-count").is_none());
        assert!(cx.debug_bounds("agent-group-0-empty").is_some());
        let (blocked, total) =
            workspace.read_with(cx, |w, cx| w.sidebar_counts(&w.agent_groups(cx)));
        assert_eq!(blocked, None);
        assert_eq!(total, "0 total");
    }

    #[test]
    fn status_location_names_workspace_tab_and_pane() {
        assert_eq!(
            status_location("1: kugutsu", "1: claude", 1, 3),
            "1: kugutsu › 1: claude › pane 1/3"
        );
    }

    #[test]
    fn status_agents_skip_empty_states_and_idle() {
        let counts = AgentCounts {
            working: 2,
            blocked: 0,
            done: 1,
            idle: 4,
        };
        assert_eq!(
            status_agents(counts),
            vec![(AgentState::Working, 2), (AgentState::Done, 1)]
        );
    }

    #[gpui::test]
    fn status_line_shows_prefix_location_and_agents(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_agents(cx);
        assert_eq!(
            workspace.read_with(cx, |w, cx| w.status_location(cx)),
            Some(format!("{} › 1: shell › pane 2/2", launch_dir_label(0)))
        );
        let line = bounds(cx, "status-line");
        let order = [
            "status-prefix",
            "status-location",
            "status-agents-working",
            "status-agents-blocked",
            "status-agents-done",
        ];
        let parts: Vec<_> = order.iter().map(|selector| bounds(cx, selector)).collect();
        assert!(parts.iter().all(|part| line.contains(&part.center())));
        assert!(
            parts
                .windows(2)
                .all(|pair| pair[0].right() <= pair[1].left()),
            "{parts:?}"
        );
    }

    #[gpui::test]
    fn agents_are_counted_by_state(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_agents(cx);
        let counts = workspace.read_with(cx, |w, cx| AgentCounts::of(&w.agent_groups(cx)));
        assert_eq!(
            counts,
            AgentCounts {
                working: 1,
                blocked: 1,
                done: 1,
                idle: 0,
            }
        );
        assert_eq!(counts.total(), 3);
    }

    #[gpui::test]
    fn prefix_b_toggles_sidebar(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        assert!(workspace.read_with(cx, |workspace, _| workspace.sidebar_visible));

        cx.simulate_keystrokes("ctrl-b b");
        assert!(!workspace.read_with(cx, |workspace, _| workspace.sidebar_visible));

        cx.simulate_keystrokes("ctrl-b b");
        assert!(workspace.read_with(cx, |workspace, _| workspace.sidebar_visible));
    }

    fn keymap_help_visible(workspace: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> bool {
        workspace.read_with(cx, |workspace, _| workspace.keymap_help_visible)
    }

    #[gpui::test]
    fn prefix_question_shows_keymap_help(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        assert!(!keymap_help_visible(&workspace, cx));
        assert!(cx.debug_bounds("keymap-help").is_none());

        cx.simulate_keystrokes("ctrl-b ?");
        assert!(keymap_help_visible(&workspace, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("keymap-help").is_some());
    }

    #[gpui::test]
    fn keymap_help_closes_with_escape_q_or_question(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        for key in ["escape", "q", "?"] {
            cx.simulate_keystrokes("ctrl-b ?");
            assert!(keymap_help_visible(&workspace, cx), "{key}");
            cx.simulate_keystrokes(key);
            assert!(!keymap_help_visible(&workspace, cx), "{key}");
        }
    }

    #[gpui::test]
    fn keys_are_consumed_while_keymap_help_is_open(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b ?");
        cx.simulate_keystrokes("ctrl-b c");
        assert_eq!(active_tab_count(&workspace, cx), 1);
        assert!(keymap_help_visible(&workspace, cx));
    }

    #[gpui::test]
    fn clicking_backdrop_closes_keymap_help(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b ?");
        cx.run_until_parked();

        // パネルの外側（背景の左上隅）をクリックする
        let backdrop = bounds(cx, "keymap-help-backdrop");
        let corner = backdrop.origin + gpui::point(px(5.0), px(5.0));
        cx.simulate_click(corner, gpui::Modifiers::none());
        assert!(!keymap_help_visible(&workspace, cx));
    }

    #[gpui::test]
    fn prefix_shows_which_key_above_status_line(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace(cx);
        cx.run_until_parked();
        assert!(cx.debug_bounds("which-key").is_none());
        let panes_before = bounds(cx, "panes");

        cx.simulate_keystrokes("ctrl-b");
        cx.run_until_parked();
        let which_key = bounds(cx, "which-key");
        // ステータスラインから少し浮かせ、左右の端にも付けない
        assert_eq!(
            bounds(cx, "status-line").top() - which_key.bottom(),
            px(OVERLAY_MARGIN)
        );
        assert_eq!(which_key.left(), px(OVERLAY_MARGIN));
        // 縦に伸ばさないよう、ウィンドウの横幅いっぱいに広げて並べる
        let line = bounds(cx, "status-line");
        assert_eq!(line.right() - which_key.right(), px(OVERLAY_MARGIN));
        // キーはキーキャップとして説明と分けて描く
        let keycap = bounds(cx, "which-key-cap:c");
        assert!(which_key.contains(&keycap.center()));
        // ターミナルを縮めず（リサイズさせず）上に重ねる
        assert_eq!(bounds(cx, "panes"), panes_before);

        cx.simulate_keystrokes("b");
        cx.run_until_parked();
        assert!(!is_rendered(cx, "which-key"));
    }

    /// prefix 待ちの間にターミナルの出力などで描き直されても、次のキーで which-key は消える。
    #[gpui::test]
    fn which_key_hides_after_redraw_while_armed(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b");
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(is_rendered(cx, "which-key"));

        cx.simulate_keystrokes("b");
        cx.run_until_parked();
        assert!(!is_rendered(cx, "which-key"));
    }

    #[gpui::test]
    fn which_key_hides_after_unknown_key(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b z");
        cx.run_until_parked();
        assert!(!is_rendered(cx, "which-key"));
    }

    fn active_pane_count(workspace: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> usize {
        workspace.read_with(cx, |w, _| {
            w.active_tabs()
                .unwrap()
                .active()
                .unwrap()
                .panes
                .iter()
                .count()
        })
    }

    fn active_terminal_view(
        workspace: &Entity<WorkspaceView>,
        cx: &mut VisualTestContext,
    ) -> Entity<TerminalView> {
        workspace.read_with(cx, |w, _| {
            w.active_tab().unwrap().active_terminal().unwrap().clone()
        })
    }

    fn scroll_position(
        workspace: &Entity<WorkspaceView>,
        cx: &mut VisualTestContext,
    ) -> Option<(usize, usize)> {
        let view = active_terminal_view(workspace, cx);
        view.read_with(cx, |view, _| view.scroll_position())
    }

    /// 最初のペインで画面からあふれる出力をするワークスペースを開き、出力が終わるまで待つ。
    fn open_workspace_with_scrollback<'a>(
        cx: &'a mut TestAppContext,
        init_lua: &str,
    ) -> (Entity<WorkspaceView>, &'a mut VisualTestContext) {
        let config = crate::config::evaluate(init_lua, crate::config::FILE_NAME);
        let first = SpawnOptions {
            program: Some((
                "sh".into(),
                vec!["-c".into(), "seq 1 200; printf ready; sleep 30".into()],
            )),
            cwd: None,
        };
        let (workspace, cx) = open_workspace_with_config(cx, first, config);
        poll_until(&workspace, cx, |w, cx| {
            let view = w.active_tab().and_then(Tab::active_terminal).unwrap();
            view.read(cx).screen_text().contains("ready")
        });
        (workspace, cx)
    }

    #[gpui::test]
    fn prefix_bracket_enters_scroll_mode_and_shows_it_in_status_line(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_scrollback(cx, "");
        cx.run_until_parked();
        assert!(!is_rendered(cx, "status-scroll"));

        cx.simulate_keystrokes("ctrl-b [");
        let (offset, history) = scroll_position(&workspace, cx).unwrap();
        assert_eq!(offset, 0);
        assert!(history > 0);
        cx.run_until_parked();
        let line = bounds(cx, "status-line");
        let chip = bounds(cx, "status-scroll");
        assert!(line.contains(&chip.center()));
        // prefix の後、場所の前に置く
        assert!(bounds(cx, "status-prefix").right() <= chip.left());
        assert!(chip.right() <= bounds(cx, "status-location").left());

        cx.simulate_keystrokes("q");
        assert_eq!(scroll_position(&workspace, cx), None);
        assert!(!is_rendered(cx, "status-scroll"));
    }

    #[test]
    fn scroll_status_shows_position_and_history() {
        assert_eq!(scroll_status(12, 340), "SCROLL [12/340]");
    }

    #[gpui::test]
    fn scroll_keys_win_over_the_prefix_in_scroll_mode(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_scrollback(cx, "");
        let rows = {
            let view = active_terminal_view(&workspace, cx);
            view.read_with(cx, |view, _| view.grid_size().rows as usize)
        };
        cx.simulate_keystrokes("ctrl-b [ ctrl-b");
        assert!(!workspace.read_with(cx, |w, _| w.keymap.is_armed()));
        assert_eq!(
            scroll_position(&workspace, cx).map(|(offset, _)| offset),
            Some(rows)
        );
        // 割り当ての無いキーは捨て、prefix の後のキーとしても扱わない
        cx.simulate_keystrokes("c");
        assert_eq!(active_tab_count(&workspace, cx), 1);
    }

    #[gpui::test]
    fn another_prefix_still_works_in_scroll_mode(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_workspace_with_scrollback(cx, r#"kugutsu.opt.prefix = "ctrl-a""#);
        cx.simulate_keystrokes("ctrl-a [ k");
        assert_eq!(
            scroll_position(&workspace, cx).map(|(offset, _)| offset),
            Some(1)
        );
        // prefix を 2 回押すと prefix をターミナルへ送る操作になるが、モード中は送らずに捨てる
        cx.simulate_keystrokes("ctrl-a ctrl-a");
        assert_eq!(
            scroll_position(&workspace, cx).map(|(offset, _)| offset),
            Some(1)
        );
        cx.simulate_keystrokes("ctrl-a c");
        assert_eq!(active_tab_count(&workspace, cx), 2);
    }

    #[gpui::test]
    fn direct_mappings_other_than_scroll_keys_work_in_scroll_mode(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_scrollback(
            cx,
            r#"kugutsu.keymap.set("ctrl-shift-t", "new_tab")
            kugutsu.keymap.set("ctrl-u", "new_tab")"#,
        );
        cx.simulate_keystrokes("ctrl-b [");
        // スクロールのキーは Direct の割り当てより優先する
        cx.simulate_keystrokes("ctrl-u");
        assert_eq!(active_tab_count(&workspace, cx), 1);
        assert!(scroll_position(&workspace, cx).is_some_and(|(offset, _)| offset > 0));
        cx.simulate_keystrokes("ctrl-shift-t");
        assert_eq!(active_tab_count(&workspace, cx), 2);
    }

    #[gpui::test]
    fn status_line_follows_the_active_pane(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_scrollback(cx, "");
        cx.simulate_keystrokes("ctrl-b [ q");
        cx.simulate_keystrokes("ctrl-b [");
        // スクロールモードのペインから抜けずに、別のペインを開いてフォーカスを移す
        workspace.update_in(cx, |w, window, cx| {
            w.run(Command::Split(Axis::Horizontal), window, cx)
        });
        assert_eq!(scroll_position(&workspace, cx), None);
        assert!(!is_rendered(cx, "status-scroll"));

        cx.simulate_keystrokes("ctrl-b h");
        assert!(scroll_position(&workspace, cx).is_some());
        assert!(is_rendered(cx, "status-scroll"));
    }

    #[gpui::test]
    fn which_key_lists_scroll_mode(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b");
        assert!(is_rendered(cx, "which-key:[:Enter scroll mode"));
    }

    #[gpui::test]
    fn mapped_key_after_prefix_runs_its_action(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_workspace_with_init_lua(cx, r#"kugutsu.keymap.set("<prefix>t", "new_tab")"#);
        cx.simulate_keystrokes("ctrl-b t");
        assert_eq!(active_tab_count(&workspace, cx), 2);
    }

    #[gpui::test]
    fn mappings_follow_the_configured_prefix(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.keymap.set("<prefix>t", "new_tab")
            kugutsu.opt.prefix = "ctrl-a""#,
        );
        cx.simulate_keystrokes("ctrl-b t");
        assert_eq!(active_tab_count(&workspace, cx), 1);
        cx.simulate_keystrokes("ctrl-a t");
        assert_eq!(active_tab_count(&workspace, cx), 2);
    }

    #[gpui::test]
    fn direct_mapping_runs_without_the_prefix(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_workspace_with_init_lua(cx, r#"kugutsu.keymap.set("ctrl-shift-t", "new_tab")"#);
        cx.simulate_keystrokes("ctrl-shift-t");
        assert_eq!(active_tab_count(&workspace, cx), 2);
    }

    #[gpui::test]
    fn deleted_mapping_does_nothing(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_workspace_with_init_lua(cx, r#"kugutsu.keymap.del("<prefix>c")"#);
        cx.simulate_keystrokes("ctrl-b c");
        assert_eq!(active_tab_count(&workspace, cx), 1);
    }

    #[gpui::test]
    fn lua_mapping_runs_the_actions_it_calls(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.keymap.set("<prefix>w", function()
                kugutsu.action.new_tab()
                kugutsu.action.split_horizontal()
            end)"#,
        );
        cx.simulate_keystrokes("ctrl-b w");
        assert_eq!(active_tab_count(&workspace, cx), 2);
        assert_eq!(active_pane_count(&workspace, cx), 2);
    }

    #[gpui::test]
    fn lua_mapping_errors_are_shown_in_status_line(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.keymap.set("<prefix>w", function() error("boom") end)"#,
        );
        cx.run_until_parked();
        assert!(cx.debug_bounds("config-error").is_none());
        cx.simulate_keystrokes("ctrl-b w");
        cx.run_until_parked();
        assert!(cx.debug_bounds("config-error").is_some());
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            Some("init.lua:1: boom".to_string())
        );
    }

    /// ビューが持つ Lua state のグローバル変数 `name`（整数）。
    fn lua_global(
        workspace: &Entity<WorkspaceView>,
        cx: &mut VisualTestContext,
        name: &str,
    ) -> i64 {
        workspace.read_with(cx, |workspace, _| {
            let mut value = 0;
            let runtime = workspace.lua.as_ref().expect("runtime");
            runtime
                .call(|lua| {
                    value = lua.globals().get(name)?;
                    Ok(())
                })
                .unwrap();
            value
        })
    }

    /// `delay` 経ってから、ビューの Lua state で `source` を実行するタスクを始める。
    fn run_lua_after(
        workspace: &Entity<WorkspaceView>,
        cx: &mut VisualTestContext,
        delay: Duration,
        source: &'static str,
    ) {
        workspace.update_in(cx, |workspace, window, cx| {
            let timer = cx.background_executor().timer(delay);
            workspace.spawn_lua(
                timer,
                move |lua, ()| lua.load(source).set_name("=callback").exec(),
                window,
                cx,
            );
        });
    }

    /// `workspace` が notify した回数を数える。
    fn count_notifications(
        workspace: &Entity<WorkspaceView>,
        cx: &mut VisualTestContext,
    ) -> (Rc<Cell<usize>>, Subscription) {
        let count = Rc::new(Cell::new(0));
        let subscription = cx.update(|_, cx| {
            cx.observe(workspace, {
                let count = count.clone();
                move |_, _| count.set(count.get() + 1)
            })
        });
        (count, subscription)
    }

    #[gpui::test]
    fn lua_callbacks_run_after_the_work_finishes(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(cx, "count = 0");
        run_lua_after(
            &workspace,
            cx,
            Duration::from_millis(100),
            "count = count + 1",
        );
        cx.run_until_parked();
        assert_eq!(lua_global(&workspace, cx, "count"), 0);
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert_eq!(lua_global(&workspace, cx, "count"), 1);
    }

    #[gpui::test]
    fn lua_callbacks_redraw_the_view(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(cx, "");
        run_lua_after(&workspace, cx, Duration::from_millis(100), "");
        cx.run_until_parked();
        let (count, _subscription) = count_notifications(&workspace, cx);
        // Agent の状態を調べるより前に呼び戻す
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(count.get() > 0);
    }

    #[gpui::test]
    fn errors_from_lua_callbacks_are_shown_in_status_line(cx: &mut TestAppContext) {
        let (workspace, cx) =
            open_workspace_with_init_lua(cx, r#"function boom() error("boom") end"#);
        run_lua_after(&workspace, cx, Duration::from_millis(100), "boom()");
        cx.run_until_parked();
        assert!(cx.debug_bounds("config-error").is_none());
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(cx.debug_bounds("config-error").is_some());
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            Some("init.lua:1: boom".to_string())
        );
    }

    #[gpui::test]
    fn reload_discards_callbacks_of_the_old_runtime(cx: &mut TestAppContext) {
        let (workspace, cx, _source) = open_reloadable_workspace(cx, "");
        let called = Rc::new(Cell::new(false));
        workspace.update_in(cx, |workspace, window, cx| {
            let timer = cx.background_executor().timer(Duration::from_millis(100));
            let called = called.clone();
            workspace.spawn_lua(
                timer,
                move |_, ()| {
                    called.set(true);
                    Ok(())
                },
                window,
                cx,
            );
        });
        cx.simulate_keystrokes("ctrl-b r");
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(!called.get());
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            None
        );
    }

    #[gpui::test]
    fn reload_replaces_the_lua_runtime(cx: &mut TestAppContext) {
        let (workspace, cx, source) = open_reloadable_workspace(cx, "x = 1");
        assert_eq!(lua_global(&workspace, cx, "x"), 1);
        *source.borrow_mut() = "x = 2".into();
        cx.simulate_keystrokes("ctrl-b r");
        assert_eq!(lua_global(&workspace, cx, "x"), 2);
    }

    /// 時計を `ms` ミリ秒進め、その間に動くタスクを全部動かす。
    fn advance(cx: &mut VisualTestContext, ms: u64) {
        cx.executor().advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn timer_every_from_init_lua_fires_repeatedly(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            "count = 0\nkugutsu.timer.every(100, function() count = count + 1 end)",
        );
        cx.run_until_parked();
        assert_eq!(lua_global(&workspace, cx, "count"), 0);
        advance(cx, 99);
        assert_eq!(lua_global(&workspace, cx, "count"), 0);
        advance(cx, 1);
        assert_eq!(lua_global(&workspace, cx, "count"), 1);
        advance(cx, 100);
        assert_eq!(lua_global(&workspace, cx, "count"), 2);
        advance(cx, 300);
        assert_eq!(lua_global(&workspace, cx, "count"), 5);
    }

    #[gpui::test]
    fn timer_after_fires_once(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            "count = 0\nkugutsu.timer.after(100, function() count = count + 1 end)",
        );
        advance(cx, 100);
        assert_eq!(lua_global(&workspace, cx, "count"), 1);
        advance(cx, 500);
        assert_eq!(lua_global(&workspace, cx, "count"), 1);
    }

    #[gpui::test]
    fn stopped_timers_do_not_fire(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"count = 0
            local handle = kugutsu.timer.every(100, function() count = count + 1 end)
            kugutsu.keymap.set("<prefix>s", function() handle:stop() end)"#,
        );
        advance(cx, 100);
        assert_eq!(lua_global(&workspace, cx, "count"), 1);
        cx.simulate_keystrokes("ctrl-b s");
        advance(cx, 500);
        assert_eq!(lua_global(&workspace, cx, "count"), 1);
    }

    #[gpui::test]
    fn timer_errors_are_shown_and_every_keeps_running(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"count = 0
            kugutsu.timer.every(100, function() count = count + 1; error("boom") end)"#,
        );
        cx.run_until_parked();
        assert!(cx.debug_bounds("config-error").is_none());
        advance(cx, 100);
        assert!(cx.debug_bounds("config-error").is_some());
        advance(cx, 300);
        assert_eq!(lua_global(&workspace, cx, "count"), 4);
        // 同じエラーは何度起きても 1 件にする
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_errors.clone()),
            vec!["init.lua:2: boom".to_string()]
        );
    }

    #[gpui::test]
    fn different_lua_errors_are_all_kept(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"count = 0
            kugutsu.timer.every(100, function() count = count + 1; error("boom " .. count) end)"#,
        );
        advance(cx, 200);
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            Some("init.lua:2: boom 1 (+1)".to_string())
        );
    }

    #[gpui::test]
    fn repeated_mapping_errors_are_shown_once(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.keymap.set("<prefix>w", function() error("boom") end)"#,
        );
        cx.simulate_keystrokes("ctrl-b w ctrl-b w");
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            Some("init.lua:1: boom".to_string())
        );
    }

    #[gpui::test]
    fn timers_can_be_started_from_mappings_and_callbacks(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"count = 0
            kugutsu.keymap.set("<prefix>t", function()
                kugutsu.timer.after(100, function()
                    count = count + 1
                    kugutsu.timer.after(100, function() count = count + 10 end)
                end)
            end)"#,
        );
        cx.simulate_keystrokes("ctrl-b t");
        advance(cx, 100);
        assert_eq!(lua_global(&workspace, cx, "count"), 1);
        advance(cx, 100);
        assert_eq!(lua_global(&workspace, cx, "count"), 11);
    }

    #[gpui::test]
    fn reload_stops_every_timer(cx: &mut TestAppContext) {
        let (workspace, cx, source) = open_reloadable_workspace(
            cx,
            r#"kugutsu.timer.every(100, function() error("old") end)"#,
        );
        advance(cx, 100);
        assert!(
            workspace
                .read_with(cx, |workspace, _| workspace.config_error_message())
                .is_some()
        );
        *source.borrow_mut() = "".into();
        cx.simulate_keystrokes("ctrl-b r");
        advance(cx, 500);
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            None
        );
    }

    #[gpui::test]
    fn lua_mapping_without_actions_redraws_the_view(cx: &mut TestAppContext) {
        // prefix を使わないので、prefix の解除による描き直しは起きない
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.keymap.set("ctrl-shift-w", function() end)"#,
        );
        cx.run_until_parked();
        let (count, _subscription) = count_notifications(&workspace, cx);
        cx.simulate_keystrokes("ctrl-shift-w");
        assert!(count.get() > 0);
    }

    /// ビューが持つ Lua state で `expr` を評価し、`tostring` した値。
    fn lua_value(
        workspace: &Entity<WorkspaceView>,
        cx: &mut VisualTestContext,
        expr: &str,
    ) -> String {
        workspace.read_with(cx, |workspace, _| {
            let mut value = String::new();
            let runtime = workspace.lua.as_ref().expect("runtime");
            runtime
                .call(|lua| {
                    value = lua.load(format!("return tostring({expr})")).eval()?;
                    Ok(())
                })
                .unwrap();
            value
        })
    }

    /// 本物のプロセスの終了を待つ。`done` が真になるまでタスクを進める。
    fn wait_until(
        cx: &mut VisualTestContext,
        mut done: impl FnMut(&mut VisualTestContext) -> bool,
    ) {
        wait_for(cx, |cx| done(cx).then_some(()).ok_or_else(String::new));
    }

    /// [`wait_until`] と同じく待つ。`check` は済んでいなければ今の様子を返し、時間切れのときに
    /// それを表示する。
    fn wait_for(
        cx: &mut VisualTestContext,
        mut check: impl FnMut(&mut VisualTestContext) -> Result<(), String>,
    ) {
        cx.executor().allow_parking();
        let start = std::time::Instant::now();
        loop {
            cx.run_until_parked();
            let Err(state) = check(cx) else { return };
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timed out {state}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Lua のグローバル変数 `result` が設定されるまで待ち、その値を返す。
    fn wait_for_result(workspace: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> String {
        wait_until(cx, |cx| lua_value(workspace, cx, "result") != "nil");
        lua_value(workspace, cx, "result")
    }

    #[gpui::test]
    fn system_callbacks_receive_the_command_output(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.system({ "sh", "-c", "printf out; printf err >&2; exit 3" }, function(r)
                result = r.code .. " " .. r.stdout .. " " .. r.stderr
            end)"#,
        );
        assert_eq!(wait_for_result(&workspace, cx), "3 out err");
    }

    #[gpui::test]
    fn system_reports_programs_that_cannot_be_started(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.system({ "kugutsu-no-such-program" }, function(r)
                result = tostring(r.code) .. " " .. r.stderr
            end)"#,
        );
        let result = wait_for_result(&workspace, cx);
        assert!(
            result.starts_with("nil kugutsu-no-such-program: "),
            "{result}"
        );
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            None
        );
    }

    #[gpui::test]
    fn system_can_be_called_from_mapped_functions(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.keymap.set("ctrl-shift-w", function()
                kugutsu.system({ "sh", "-c", "exit 4" }, function(r) result = r.code end)
            end)"#,
        );
        cx.simulate_keystrokes("ctrl-shift-w");
        assert_eq!(wait_for_result(&workspace, cx), "4");
    }

    #[gpui::test]
    fn system_can_be_called_from_callbacks(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.system({ "true" }, function()
                kugutsu.system({ "sh", "-c", "exit 5" }, function(r) result = r.code end)
            end)"#,
        );
        assert_eq!(wait_for_result(&workspace, cx), "5");
    }

    #[gpui::test]
    fn system_callback_errors_are_shown_in_status_line(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.system({ "true" }, function() error("boom") end)"#,
        );
        wait_until(cx, |cx| {
            workspace.read_with(cx, |workspace, _| {
                workspace.config_error_message().is_some()
            })
        });
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            Some("init.lua:1: boom".to_string())
        );
    }

    #[gpui::test]
    fn system_runs_commands_of_the_reloaded_init_lua(cx: &mut TestAppContext) {
        let (workspace, cx, source) = open_reloadable_workspace(cx, "");
        *source.borrow_mut() =
            r#"kugutsu.system({ "sh", "-c", "exit 6" }, function(r) result = r.code end)"#.into();
        cx.simulate_keystrokes("ctrl-b r");
        assert_eq!(wait_for_result(&workspace, cx), "6");
    }

    #[gpui::test]
    fn system_commands_of_the_old_runtime_are_killed_on_reload(cx: &mut TestAppContext) {
        let dir = SystemTestDir::new("system-reload");
        let init_lua = dir.init_lua(
            "touch '{dir}/started'; sleep 1; touch '{dir}/marker'",
            r#"error("called")"#,
        );
        let (workspace, cx, source) = open_reloadable_workspace(cx, &init_lua);
        wait_until(cx, |_| dir.has("started"));
        *source.borrow_mut() = String::new();
        cx.simulate_keystrokes("ctrl-b r");
        dir.wait_for_marker(cx);
        assert!(!dir.has("marker"));
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            None
        );
    }

    #[gpui::test]
    fn reload_leaves_processes_that_finished_commands_started(cx: &mut TestAppContext) {
        let dir = SystemTestDir::new("system-reload-background");
        // sh はすぐ終わり、バックグラウンドのサブシェルが stdout を開いたまま残る
        let init_lua = dir.init_lua(
            "(touch '{dir}/started'; sleep 3; touch '{dir}/marker') & printf done",
            "result = r.stdout",
        );
        let (workspace, cx, source) = open_reloadable_workspace(cx, &init_lua);
        assert_eq!(wait_for_result(&workspace, cx), "done");
        // サブシェルが終わるのを待たずに callback が呼ばれる
        assert!(!dir.has("marker"));
        wait_until(cx, |_| dir.has("started"));
        *source.borrow_mut() = String::new();
        cx.simulate_keystrokes("ctrl-b r");
        // kill されていなければ、サブシェルはやがて marker を作る（10 秒で諦める）
        wait_until(cx, |_| dir.has("marker"));
    }

    #[gpui::test]
    fn process_lines_and_exit_reach_the_callbacks(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"local lines = ""
            local proc = kugutsu.process.spawn({ "cat" }, {
                on_stdout = function(line) lines = lines .. line .. ";" end,
                on_exit = function(code) result = lines .. " exit " .. tostring(code) end,
            })
            proc:write("a\nb\n")
            proc:close_stdin()"#,
        );
        assert_eq!(wait_for_result(&workspace, cx), "a;b; exit 0");
    }

    #[gpui::test]
    fn process_callbacks_can_reply_through_the_handle(cx: &mut TestAppContext) {
        // stdout を読んでから stdin に書き、その返事を受け取る（Claude Code の制御プロトコルの形）
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"local proc
            proc = kugutsu.process.spawn({ "sh", "-c", "echo ask; read answer; echo got $answer" }, {
                on_stdout = function(line)
                    if line == "ask" then proc:write("yes\n") else result = line end
                end,
            })"#,
        );
        assert_eq!(wait_for_result(&workspace, cx), "got yes");
    }

    #[gpui::test]
    fn process_callback_errors_are_shown_and_later_lines_still_arrive(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.process.spawn({ "sh", "-c", "echo a; echo b" }, {
                on_stdout = function(line) error("boom " .. line) end,
                on_exit = function(code) result = code end,
            })"#,
        );
        assert_eq!(wait_for_result(&workspace, cx), "0");
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_errors.clone()),
            vec![
                "init.lua:2: boom a".to_string(),
                "init.lua:2: boom b".to_string()
            ]
        );
    }

    #[gpui::test]
    fn process_can_be_spawned_from_mapped_functions_and_callbacks(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.keymap.set("ctrl-shift-w", function()
                kugutsu.process.spawn({ "true" }, { on_exit = function()
                    kugutsu.process.spawn({ "sh", "-c", "exit 4" }, {
                        on_exit = function(code) result = code end,
                    })
                end })
            end)"#,
        );
        cx.simulate_keystrokes("ctrl-shift-w");
        assert_eq!(wait_for_result(&workspace, cx), "4");
    }

    #[gpui::test]
    fn process_kill_stops_the_process(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"local proc = kugutsu.process.spawn({ "sleep", "30" }, {
                on_exit = function(code) result = "exit " .. tostring(code) end,
            })
            proc:kill()"#,
        );
        assert_eq!(wait_for_result(&workspace, cx), "exit nil");
    }

    #[gpui::test]
    fn processes_of_the_old_runtime_are_killed_on_reload(cx: &mut TestAppContext) {
        let dir = SystemTestDir::new("process-reload");
        let script = "(touch '{dir}/started'; sleep 1; touch '{dir}/marker') & wait"
            .replace("{dir}", &dir.0.display().to_string());
        let init_lua = format!(
            r#"kugutsu.process.spawn({{ "sh", "-c", "{script}" }}, {{
                on_exit = function() error("called") end,
            }})"#
        );
        let (workspace, cx, source) = open_reloadable_workspace(cx, &init_lua);
        wait_until(cx, |_| dir.has("started"));
        *source.borrow_mut() = String::new();
        cx.simulate_keystrokes("ctrl-b r");
        dir.wait_for_marker(cx);
        assert!(!dir.has("marker"));
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            None
        );
    }

    /// `kugutsu.system` のテストで、コマンドに印のファイルを作らせる一時ディレクトリ。
    /// 落とすと消す。
    struct SystemTestDir(std::path::PathBuf);

    impl SystemTestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("kugutsu-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        /// `script` を `sh -c` で動かし、終わったら `callback`（引数は `r`）を実行する init.lua。
        /// `script` の `{dir}` はこのディレクトリに置き換える。
        fn init_lua(&self, script: &str, callback: &str) -> String {
            let script = script.replace("{dir}", &self.0.display().to_string());
            format!(r#"kugutsu.system({{ "sh", "-c", "{script}" }}, function(r) {callback} end)"#)
        }

        fn has(&self, name: &str) -> bool {
            self.0.join(name).exists()
        }

        /// `started` を作ってから 1 秒後に `marker` を作るコマンドが、作り終えるのに十分な時間待つ。
        /// marker が無いことを確かめる用なので、遅れても誤って失敗はしない。
        fn wait_for_marker(&self, cx: &mut VisualTestContext) {
            let start = std::time::Instant::now();
            wait_until(cx, |_| start.elapsed() > Duration::from_millis(1500));
        }
    }

    impl Drop for SystemTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[gpui::test]
    fn which_key_shows_mapping_descriptions(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.keymap.set("<prefix>t", "new_tab", { desc = "Open a tab" })
            kugutsu.keymap.set("ctrl-shift-t", "new_tab", { desc = "Tab right away" })"#,
        );
        cx.simulate_keystrokes("ctrl-b");
        cx.run_until_parked();
        assert!(cx.debug_bounds("which-key:t:Open a tab").is_some());
        assert!(cx.debug_bounds("which-key:1-9:Select tab N").is_some());
        // prefix を使わない割り当ては which-key に出さない
        assert!(
            cx.debug_bounds("which-key:ctrl-shift-t:Tab right away")
                .is_none()
        );
    }

    #[gpui::test]
    fn keymap_help_lists_prefixed_and_direct_mappings(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.keymap.set("<prefix>t", "new_tab", { desc = "Open a tab" })
            kugutsu.keymap.set("ctrl-shift-t", "new_tab", { desc = "Tab right away" })"#,
        );
        cx.simulate_keystrokes("ctrl-b ?");
        cx.run_until_parked();
        assert!(cx.debug_bounds("keymap-help:ctrl-b t:Open a tab").is_some());
        assert!(
            cx.debug_bounds("keymap-help:ctrl-shift-t:Tab right away")
                .is_some()
        );
        // 分類ごとの見出しの下に並ぶ
        let tabs = bounds(cx, "keymap-help-group-tabs");
        assert!(tabs.contains(&bounds(cx, "keymap-help:ctrl-b t:Open a tab").center()));
        assert!(tabs.contains(&bounds(cx, "keymap-help:ctrl-shift-t:Tab right away").center()));
        let panes = bounds(cx, "keymap-help-group-panes");
        assert!(panes.contains(&bounds(cx, "keymap-help:ctrl-b x:Close pane").center()));
        assert!(cx.debug_bounds("keymap-help-group-workspaces").is_some());
        assert!(cx.debug_bounds("keymap-help-group-general").is_some());
    }

    #[gpui::test]
    fn clicking_keymap_help_panel_keeps_it_open(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace(cx);
        cx.simulate_keystrokes("ctrl-b ?");
        cx.run_until_parked();

        click(cx, "keymap-help");
        assert!(keymap_help_visible(&workspace, cx));
    }

    #[test]
    fn tab_label_numbers_from_one() {
        assert_eq!(tab_label(0, "vim"), "1: vim");
        assert_eq!(tab_label(2, "shell"), "3: shell");
    }

    #[test]
    fn agent_states_have_distinct_colors() {
        for theme in [crate::theme::Theme::default(), light()] {
            let colors = [
                AgentState::Working,
                AgentState::Blocked,
                AgentState::Done,
                AgentState::Idle,
            ]
            .map(|state| state_color(&theme.ui, state));
            for (i, a) in colors.iter().enumerate() {
                for b in &colors[i + 1..] {
                    assert_ne!(a, b, "{}", theme.name);
                }
            }
        }
    }

    #[test]
    fn window_title_falls_back_to_app_name() {
        assert_eq!(window_title(Some("vim")), "vim");
        assert_eq!(window_title(None), "kugutsu");
    }

    /// `<prefix>u` で `kugutsu.sidebar.toggle("a")` する割り当て。
    const TOGGLE_A: &str =
        r#"kugutsu.keymap.set("<prefix>u", function() kugutsu.sidebar.toggle("a") end)"#;

    #[gpui::test]
    fn plugin_sidebar_is_not_rendered_without_sections(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace_with_init_lua(cx, "");
        cx.run_until_parked();
        assert!(!is_rendered(cx, "plugin-sidebar"));
    }

    #[gpui::test]
    fn plugin_sidebar_lists_sections_right_of_the_panes(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.sidebar.set("a", { title = "A", lines = { "1", "2" } })
            kugutsu.sidebar.set("b", { title = "B", lines = { "3" } })"#,
        );
        cx.run_until_parked();
        let sidebar = bounds(cx, "plugin-sidebar");
        assert!(sidebar.left() >= bounds(cx, "panes").right());
        assert_eq!(sidebar.size.width, px(SIDEBAR_WIDTH));
        // ステータスラインの上まで
        assert!(sidebar.bottom() <= bounds(cx, "status-line").top());
        let a = bounds(cx, "plugin-section-a");
        let b = bounds(cx, "plugin-section-b");
        assert!(sidebar.contains(&a.center()) && sidebar.contains(&b.center()));
        assert!(a.bottom() <= b.top());
        let title = bounds(cx, "plugin-section-a-title");
        let first = bounds(cx, "plugin-section-a-line-1");
        let second = bounds(cx, "plugin-section-a-line-2");
        assert!(title.bottom() <= first.top() && first.bottom() <= second.top());
        assert!(a.contains(&second.center()));
        assert!(b.contains(&bounds(cx, "plugin-section-b-line-1").center()));
        assert!(cx.debug_bounds("plugin-section-b-line-2").is_none());
    }

    #[gpui::test]
    fn mapped_toggle_hides_and_shows_the_latest_lines(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            &format!(
                r#"kugutsu.sidebar.set("a", {{ title = "A", lines = {{ "1" }} }})
                {TOGGLE_A}"#
            ),
        );
        cx.run_until_parked();
        assert!(is_rendered(cx, "plugin-section-a"));
        cx.simulate_keystrokes("ctrl-b u");
        assert!(!is_rendered(cx, "plugin-sidebar"));
        // 隠している間も更新を受ける
        run_lua_after(
            &workspace,
            cx,
            Duration::from_millis(100),
            r#"kugutsu.sidebar.set("a", { title = "A", lines = { "1", "2" } })"#,
        );
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(!is_rendered(cx, "plugin-sidebar"));
        cx.simulate_keystrokes("ctrl-b u");
        assert!(is_rendered(cx, "plugin-section-a-line-2"));
    }

    #[gpui::test]
    fn callbacks_add_and_delete_sections(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(cx, "");
        run_lua_after(
            &workspace,
            cx,
            Duration::from_millis(100),
            r#"kugutsu.sidebar.set("a", { title = "A", lines = { "1" } })"#,
        );
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(is_rendered(cx, "plugin-section-a-line-1"));
        run_lua_after(
            &workspace,
            cx,
            Duration::from_millis(100),
            r#"kugutsu.sidebar.del("a")"#,
        );
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(!is_rendered(cx, "plugin-sidebar"));
    }

    #[gpui::test]
    fn reload_clears_sections_and_keeps_hidden_ones_hidden(cx: &mut TestAppContext) {
        let (workspace, cx, source) = open_reloadable_workspace(
            cx,
            &format!(
                r#"kugutsu.sidebar.set("a", {{ title = "A", lines = {{}} }})
                kugutsu.sidebar.set("b", {{ title = "B", lines = {{}} }})
                {TOGGLE_A}"#
            ),
        );
        run_lua_after(
            &workspace,
            cx,
            Duration::from_millis(100),
            r#"kugutsu.sidebar.set("c", { title = "C", lines = {} })"#,
        );
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(is_rendered(cx, "plugin-section-c"));
        cx.simulate_keystrokes("ctrl-b u");
        assert!(!is_rendered(cx, "plugin-section-a"));

        cx.simulate_keystrokes("ctrl-b r");
        // init.lua が set し直したものだけが出て、隠していた a は隠したまま
        assert!(is_rendered(cx, "plugin-section-b"));
        assert!(!is_rendered(cx, "plugin-section-a"));
        assert!(!is_rendered(cx, "plugin-section-c"));
        cx.simulate_keystrokes("ctrl-b u");
        assert!(is_rendered(cx, "plugin-section-a"));

        *source.borrow_mut() = String::new();
        cx.simulate_keystrokes("ctrl-b r");
        assert!(!is_rendered(cx, "plugin-sidebar"));
    }

    #[gpui::test]
    fn sidebar_errors_from_mappings_are_shown_in_status_line(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(cx, TOGGLE_A);
        cx.simulate_keystrokes("ctrl-b u");
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.config_error_message()),
            Some("init.lua:1: kugutsu.sidebar.toggle: no section 'a'".to_string())
        );
    }

    #[gpui::test]
    fn section_titles_are_header_rows_aligned_with_the_workspace_bar(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.sidebar.set("a", { title = "A", lines = { "1" } })
            kugutsu.sidebar.set("b", { title = "B", items = {} })"#,
        );
        cx.run_until_parked();
        // `workspace-bar` は workspace ラインの内側のスクロール領域
        let workspace_bar = bounds(cx, "workspace-bar");
        let a = bounds(cx, "plugin-section-a-title");
        assert_eq!(a.top(), bounds(cx, "plugin-sidebar").top());
        assert!(a.top() <= workspace_bar.top() && workspace_bar.bottom() <= a.bottom());
        assert_eq!(a.size.height, px(WORKSPACE_BAR_HEIGHT));
        assert_eq!(
            bounds(cx, "plugin-section-b-title").size.height,
            px(WORKSPACE_BAR_HEIGHT)
        );
    }

    /// card・stat・heading・bars・text を持つセクション `u`。
    const ITEMS: &str = r#"kugutsu.sidebar.set("u", { title = "U", items = {
      { type = "card", items = {
        { type = "stat", label = "TODAY", value = "$1", note = "note" },
      } },
      { type = "card", items = {
        { type = "heading", text = "WEEK", value = "$50.01" },
        { type = "bars", highlight = 2, bars = {
          { label = "Tuesday", value = 40, text = "$40" },
          { label = "W", value = 10, text = "$10" },
          { label = "T", value = 0 },
          { label = "F", value = 0.01, text = "$0.01" },
        } },
      } },
      { type = "text", text = "updated" },
    } })"#;

    #[gpui::test]
    fn items_are_stacked_in_cards(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace_with_init_lua(cx, ITEMS);
        cx.run_until_parked();
        let sidebar = bounds(cx, "plugin-sidebar");
        let title = bounds(cx, "plugin-section-u-title");
        let first = bounds(cx, "plugin-section-u-item-1");
        let second = bounds(cx, "plugin-section-u-item-2");
        let text = bounds(cx, "plugin-section-u-item-3");
        assert!(title.bottom() <= first.top());
        // 10px の間隔で縦に並び、左右に 10px の余白
        assert_eq!(second.top() - first.bottom(), px(10.0));
        assert_eq!(text.top() - second.bottom(), px(10.0));
        assert_eq!(sidebar.right() - first.right(), px(10.0));
        assert_eq!(first.size.width, second.size.width);
        assert!(first.contains(&bounds(cx, "plugin-section-u-item-1-1").center()));
        let heading = bounds(cx, "plugin-section-u-item-2-1");
        let chart = bounds(cx, "plugin-section-u-item-2-2");
        assert!(second.contains(&heading.center()) && second.contains(&chart.center()));
        assert!(heading.bottom() <= chart.top());
        assert!(sidebar.contains(&text.center()));
    }

    #[gpui::test]
    fn bars_are_scaled_to_the_largest_value(cx: &mut TestAppContext) {
        let (_workspace, cx) = open_workspace_with_init_lua(cx, ITEMS);
        cx.run_until_parked();
        let tracks = [
            bounds(cx, "plugin-section-u-item-2-2-bar-1-track"),
            bounds(cx, "plugin-section-u-item-2-2-bar-2-track"),
            bounds(cx, "plugin-section-u-item-2-2-bar-3-track"),
            bounds(cx, "plugin-section-u-item-2-2-bar-4-track"),
        ];
        // ラベルの列は一番長いラベルの幅で、溝は揃う
        let longest = bounds(cx, "plugin-section-u-item-2-2-bar-1-label");
        let short = bounds(cx, "plugin-section-u-item-2-2-bar-2-label");
        assert!(short.size.width < longest.size.width);
        for track in &tracks {
            assert_eq!(track.left(), tracks[0].left());
            assert_eq!(track.size.width, tracks[0].size.width);
            assert_eq!(track.size.height, px(8.0));
            assert!(track.left() > longest.right());
        }
        assert!(tracks[0].top() < tracks[1].top());
        let width = tracks[0].size.width;
        let fill = |cx: &mut VisualTestContext, selector| bounds(cx, selector).size.width;
        assert_eq!(fill(cx, "plugin-section-u-item-2-2-bar-1-fill"), width);
        let quarter = fill(cx, "plugin-section-u-item-2-2-bar-2-fill") / width;
        assert!((quarter - 0.25).abs() < 0.01, "{quarter}");
        // 0 は溝だけ、小さい正の値も 3px は描く
        assert!(
            cx.debug_bounds("plugin-section-u-item-2-2-bar-3-fill")
                .is_none()
        );
        assert_eq!(fill(cx, "plugin-section-u-item-2-2-bar-4-fill"), px(3.0));
        // 値の文字は右に揃える
        let text = bounds(cx, "plugin-section-u-item-2-2-bar-1-text");
        let other = bounds(cx, "plugin-section-u-item-2-2-bar-2-text");
        assert_eq!(text.right(), other.right());
        assert!(text.left() > tracks[0].right());
    }

    #[gpui::test]
    fn event_items_are_drawn_in_the_plugin_sidebar(cx: &mut TestAppContext) {
        let (workspace, cx) = open_workspace_with_init_lua(
            cx,
            r#"kugutsu.sidebar.set("t", { title = "T", items = {
              { type = "card", items = {
                { type = "heading", text = "kugutsu", value = "2m ago" },
                { type = "event", icon = "agent", color = "magenta", label = "Agent",
                  text = "Explore: Find the hooks", time = "20:58" },
                { type = "event", icon = "dot", label = "Bash", text = "cargo test", time = "21:01" },
              } },
            } })"#,
        );
        cx.run_until_parked();
        let theme = workspace.read_with(cx, |w, _| w.config.theme.clone());
        let magenta = theme.terminal.ansi[5];
        assert_ne!(magenta, theme.ui.inactive_foreground);
        let card = bounds(cx, "plugin-section-t-item-1");
        let label = bounds(cx, "plugin-section-t-item-1-2-label");
        assert!(card.contains(&label.center()));
        assert!(bounds(cx, "plugin-section-t-item-1-1").bottom() <= label.top());
        let icon = |n: usize, color: u32| {
            crate::test_support::selector(format!("plugin-section-t-item-1-{n}-icon-{color:06x}"))
        };
        assert!(cx.debug_bounds(icon(2, magenta)).is_some());
        assert!(
            cx.debug_bounds(icon(3, theme.ui.inactive_foreground))
                .is_some()
        );
        assert_eq!(
            bounds(cx, "plugin-section-t-item-1-2-text").left(),
            bounds(cx, "plugin-section-t-item-1-3-text").left()
        );
    }

    /// `kugutsu.view` で開くプラグインのビュー。
    mod views {
        use super::*;

        /// `<prefix>o` で `opts` のビューを開き、ハンドルを `v` に入れる `init.lua`。
        fn open_on_o(opts: &str) -> String {
            format!(
                r#"kugutsu.keymap.set("<prefix>o", function() v = kugutsu.view.open({opts}) end)"#
            )
        }

        /// アクティブな workspace のタブの名前。
        fn tab_labels(
            workspace: &Entity<WorkspaceView>,
            cx: &mut VisualTestContext,
        ) -> Vec<String> {
            workspace.read_with(cx, |w, cx| {
                w.active_tabs()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .map(|(index, tab)| tab.active_pane().unwrap().tab_label(index, cx))
                    .collect()
            })
        }

        /// アクティブな workspace の `tab_index` 番目のタブのチャットビュー。
        fn chat_at(
            workspace: &Entity<WorkspaceView>,
            cx: &mut VisualTestContext,
            tab_index: usize,
        ) -> Option<Entity<ChatView>> {
            workspace.read_with(cx, |w, _| {
                let tab = w.active_tabs()?.iter().nth(tab_index)?;
                match &tab.active_pane()?.content {
                    PaneContent::Chat(view) => Some(view.clone()),
                    _ => None,
                }
            })
        }

        fn chat_keys(
            workspace: &Entity<WorkspaceView>,
            cx: &mut VisualTestContext,
            tab_index: usize,
        ) -> Vec<String> {
            let chat = chat_at(workspace, cx, tab_index).expect("chat view");
            chat.read_with(cx, |chat, _| chat.received_keys().to_vec())
        }

        fn is_focused(chat: &Entity<ChatView>, cx: &mut VisualTestContext) -> bool {
            cx.update(|window, cx| chat.focus_handle(cx).is_focused(window))
        }

        fn status_location_text(
            workspace: &Entity<WorkspaceView>,
            cx: &mut VisualTestContext,
        ) -> String {
            workspace.read_with(cx, |w, cx| w.status_location(cx).unwrap())
        }

        /// ウィンドウに最後に設定したタイトル。
        fn applied_window_title(
            workspace: &Entity<WorkspaceView>,
            cx: &mut VisualTestContext,
        ) -> String {
            workspace.read_with(cx, |w, _| w.applied_window_title.borrow().clone())
        }

        fn active_screen_text(w: &WorkspaceView, cx: &App) -> String {
            let view = w.active_tab().and_then(Tab::active_terminal);
            view.map(|view| view.read(cx).screen_text())
                .unwrap_or_default()
        }

        #[gpui::test]
        fn view_open_adds_an_active_chat_tab(cx: &mut TestAppContext) {
            let (workspace, cx) =
                open_workspace_with_init_lua(cx, &open_on_o(r#"{ kind = "chat" }"#));
            cx.simulate_keystrokes("ctrl-b o");
            assert_eq!(active_tab_count(&workspace, cx), 2);
            assert_eq!(active_position(&workspace, cx), (0, 1));
            let chat = chat_at(&workspace, cx, 1).expect("chat view");
            assert!(is_focused(&chat, cx));
            cx.run_until_parked();
            assert!(bounds(cx, "pane-0").contains(&bounds(cx, "chat-view").center()));
        }

        #[gpui::test]
        fn workspace_name_falls_back_for_a_chat_view(cx: &mut TestAppContext) {
            let config = crate::config::evaluate(
                &open_on_o(r#"{ kind = "chat" }"#),
                crate::config::FILE_NAME,
            );
            let (workspace, cx) = open_workspace_with_config(cx, reporting("/tmp/alpha"), config);
            wait_for_labels(&workspace, cx, &["1: alpha"]);
            cx.simulate_keystrokes("ctrl-b o");
            assert!(chat_at(&workspace, cx, 1).is_some());
            wait_for_labels(&workspace, cx, &[&launch_dir_label(0)]);
            cx.simulate_keystrokes("ctrl-b p");
            wait_for_labels(&workspace, cx, &["1: alpha"]);
        }

        #[gpui::test]
        fn view_opens_in_the_active_workspace(cx: &mut TestAppContext) {
            let (workspace, cx) =
                open_workspace_with_init_lua(cx, &open_on_o(r#"{ kind = "chat" }"#));
            cx.simulate_keystrokes("ctrl-b shift-c ctrl-b o");
            assert_eq!(active_position(&workspace, cx), (1, 1));
            assert!(chat_at(&workspace, cx, 1).is_some());
            cx.simulate_keystrokes("ctrl-b shift-p");
            assert_eq!(active_tab_count(&workspace, cx), 1);
        }

        #[gpui::test]
        fn view_title_and_icon_show_in_tab_bar_window_and_status(cx: &mut TestAppContext) {
            let init = format!(
                "{}\n{}",
                open_on_o(r#"{ kind = "chat", title = "Claude Code", icon = "chat" }"#),
                r#"kugutsu.keymap.set("<prefix>t", function() v:set_title("Refactor") end)
                kugutsu.keymap.set("<prefix>u", function() kugutsu.view.open({ kind = "chat" }) end)
                kugutsu.keymap.set("<prefix>i", function()
                    kugutsu.view.open({ kind = "terminal", cmd = { "sleep", "30" }, icon = "chat" })
                end)"#
            );
            let (workspace, cx) = open_workspace_with_init_lua(cx, &init);
            cx.simulate_keystrokes("ctrl-b o");
            cx.run_until_parked();
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: Claude Code"]);
            assert!(cx.debug_bounds("tab-1-icon-chat").is_some());
            assert!(cx.debug_bounds("tab-0-icon-terminal").is_some());
            assert_eq!(applied_window_title(&workspace, cx), "Claude Code");
            assert!(
                status_location_text(&workspace, cx).ends_with(" › 2: Claude Code › pane 1/1"),
                "{}",
                status_location_text(&workspace, cx)
            );

            cx.simulate_keystrokes("ctrl-b t");
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: Refactor"]);
            assert_eq!(applied_window_title(&workspace, cx), "Refactor");
            assert!(status_location_text(&workspace, cx).ends_with(" › 2: Refactor › pane 1/1"));

            // title と icon を省くと、チャットの既定の名前とアイコン
            cx.simulate_keystrokes("ctrl-b u");
            cx.run_until_parked();
            assert_eq!(
                tab_labels(&workspace, cx),
                ["1: shell", "2: Refactor", "3: chat"]
            );
            assert!(cx.debug_bounds("tab-2-icon-chat").is_some());

            // 中身の既定と違うアイコンも指定できる
            cx.simulate_keystrokes("ctrl-b i");
            assert!(is_rendered(cx, "tab-3-icon-chat"));
            assert!(!is_rendered(cx, "tab-3-icon-terminal"));
        }

        #[gpui::test]
        fn prefix_keys_work_in_a_chat_view_and_other_keys_go_to_it(cx: &mut TestAppContext) {
            let init = format!(
                "{}\n{}",
                open_on_o(r#"{ kind = "chat" }"#),
                r#"kugutsu.keymap.set("ctrl-shift-w", "new_tab")"#
            );
            let (workspace, cx) = open_workspace_with_init_lua(cx, &init);
            cx.simulate_keystrokes("ctrl-b o");
            cx.simulate_keystrokes("ctrl-b c");
            assert_eq!(active_tab_count(&workspace, cx), 3);
            cx.simulate_keystrokes("ctrl-b 2 a");
            assert_eq!(chat_keys(&workspace, cx, 1), ["a"]);
            // タブを選ぶと入力欄にフォーカスが入り、文字が入る
            let chat = chat_at(&workspace, cx, 1).expect("chat view");
            assert_eq!(chat.read_with(cx, |chat, cx| chat.composer(cx)), "a");
            // prefix を使わない割り当ても効き、チャットには届かない
            cx.simulate_keystrokes("ctrl-shift-w");
            assert_eq!(active_tab_count(&workspace, cx), 4);
            assert_eq!(chat_keys(&workspace, cx, 1), ["a"]);
            // prefix を 2 回押すと prefix のキーがビューに届く
            cx.simulate_keystrokes("ctrl-b 2 ctrl-b ctrl-b");
            assert_eq!(chat_keys(&workspace, cx, 1), ["a", "ctrl-b"]);
        }

        #[gpui::test]
        fn the_keymap_help_is_drawn_over_chat_popups(cx: &mut TestAppContext) {
            use crate::chat::{ChatChange, Trigger};
            let (workspace, cx) =
                open_workspace_with_init_lua(cx, &open_on_o(r#"{ kind = "chat" }"#));
            cx.simulate_keystrokes("ctrl-b o");
            let chat = chat_at(&workspace, cx, 1).expect("chat view");
            chat.update(cx, |chat, cx| {
                chat.apply_change(
                    ChatChange::Completions {
                        trigger: Trigger::Command,
                        items: vec!["compact".into()],
                    },
                    cx,
                )
            });
            cx.simulate_input("/");
            cx.run_until_parked();
            // prefix はワークスペースが先に取るので、補完のポップアップは開いたまま
            cx.simulate_keystrokes("ctrl-b ?");
            cx.run_until_parked();
            assert!(is_rendered(cx, "chat-completion-row:0:compact"));
            let row = bounds(cx, "chat-completion-row:0:compact");
            assert!(bounds(cx, "keymap-help-backdrop").contains(&row.center()));
            assert!(!bounds(cx, "keymap-help").contains(&row.center()));
            // ポップアップの上を押しても、背景が受けて閉じるだけで候補は入らない
            cx.simulate_click(row.center(), gpui::Modifiers::none());
            assert!(!keymap_help_visible(&workspace, cx));
            assert_eq!(chat.read_with(cx, |chat, cx| chat.composer(cx)), "/");
        }

        #[gpui::test]
        fn scroll_mode_does_nothing_in_a_chat_view(cx: &mut TestAppContext) {
            let (workspace, cx) =
                open_workspace_with_init_lua(cx, &open_on_o(r#"{ kind = "chat" }"#));
            cx.simulate_keystrokes("ctrl-b o ctrl-b [");
            cx.run_until_parked();
            assert!(!is_rendered(cx, "status-scroll"));
            cx.simulate_keystrokes("k");
            assert_eq!(chat_keys(&workspace, cx, 1), ["k"]);
            // ターミナルのタブでスクロールモードに入ってからチャットに移っても、キーはチャットへ。
            // スクロールモードでは ctrl-b もスクロールのキーなので、タブはクリックで移る
            cx.simulate_keystrokes("ctrl-b 1 ctrl-b [");
            assert!(scroll_position(&workspace, cx).is_some());
            cx.run_until_parked();
            click(cx, "tab-1");
            cx.simulate_keystrokes("k");
            assert_eq!(chat_keys(&workspace, cx, 1), ["k", "k"]);
        }

        #[gpui::test]
        fn terminal_views_can_be_split(cx: &mut TestAppContext) {
            let init = format!(
                "{}\n{}",
                counting(r#"kind = "terminal", title = "T", cmd = { "sleep", "30" }"#),
                r#"kugutsu.keymap.set("<prefix>k", function() v:close() end)"#
            );
            let (workspace, cx) = open_workspace_with_init_lua(cx, &init);
            cx.simulate_keystrokes("ctrl-b o");
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: T"]);
            // 分割で増えたペインはビューのものではないので、アクティブになるとその名前が出る
            cx.simulate_keystrokes("ctrl-b v");
            assert_eq!(active_pane_count(&workspace, cx), 2);
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: shell"]);
            cx.simulate_keystrokes("ctrl-b h");
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: T"]);
            // view:close() はビュー自身のペインだけを閉じ、タブは残る
            cx.simulate_keystrokes("ctrl-b k");
            cx.run_until_parked();
            assert_eq!(active_pane_count(&workspace, cx), 1);
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: shell"]);
            assert_eq!(lua_global(&workspace, cx, "closed"), 1);
        }

        #[gpui::test]
        fn split_does_nothing_in_a_chat_view(cx: &mut TestAppContext) {
            let (workspace, cx) =
                open_workspace_with_init_lua(cx, &open_on_o(r#"{ kind = "chat" }"#));
            cx.simulate_keystrokes("ctrl-b o ctrl-b v ctrl-b s ctrl-b l ctrl-b h");
            assert_eq!(active_pane_count(&workspace, cx), 1);
            assert!(chat_at(&workspace, cx, 1).is_some());
            cx.simulate_keystrokes("ctrl-b shift-c");
            assert_eq!(workspace_count(&workspace, cx), 2);
        }

        /// `<prefix>o` で `on_close` で `closed` を数えるビューを開く `init.lua`。
        fn counting(opts: &str) -> String {
            format!(
                "closed = 0\n{}",
                open_on_o(&format!(
                    "{{ {opts}, on_close = function() closed = closed + 1 end }}"
                ))
            )
        }

        #[gpui::test]
        fn closing_a_view_tab_calls_on_close(cx: &mut TestAppContext) {
            let (workspace, cx) = open_workspace_with_init_lua(cx, &counting(r#"kind = "chat""#));
            cx.simulate_keystrokes("ctrl-b o ctrl-b x");
            assert_eq!(active_tab_count(&workspace, cx), 1);
            cx.run_until_parked();
            assert_eq!(lua_global(&workspace, cx, "closed"), 1);
        }

        #[gpui::test]
        fn view_close_from_lua_closes_the_tab_once(cx: &mut TestAppContext) {
            let init = format!(
                "{}\n{}",
                counting(r#"kind = "chat""#),
                r#"kugutsu.keymap.set("<prefix>k", function() v:close(); v:close() end)
                kugutsu.keymap.set("<prefix>i", function()
                    local w = kugutsu.view.open({ kind = "chat", on_close = function() closed = closed + 1 end })
                    w:close()
                end)"#
            );
            let (workspace, cx) = open_workspace_with_init_lua(cx, &init);
            cx.simulate_keystrokes("ctrl-b o ctrl-b k");
            cx.run_until_parked();
            assert_eq!(active_tab_count(&workspace, cx), 1);
            assert_eq!(lua_global(&workspace, cx, "closed"), 1);
            // 開いてすぐ閉じる
            cx.simulate_keystrokes("ctrl-b i");
            cx.run_until_parked();
            assert_eq!(active_tab_count(&workspace, cx), 1);
            assert_eq!(lua_global(&workspace, cx, "closed"), 2);
        }

        #[gpui::test]
        fn on_close_can_open_and_close_views(cx: &mut TestAppContext) {
            let (workspace, cx) = open_workspace_with_init_lua(
                cx,
                r#"closed_first, closed_other = 0, 0
                kugutsu.keymap.set("<prefix>o", function()
                    other = kugutsu.view.open({ kind = "chat", title = "other",
                        on_close = function() closed_other = closed_other + 1 end })
                    kugutsu.view.open({ kind = "chat", title = "first", on_close = function()
                        closed_first = closed_first + 1
                        other:close()
                        kugutsu.view.open({ kind = "chat", title = "again" })
                    end })
                end)"#,
            );
            cx.simulate_keystrokes("ctrl-b o");
            assert_eq!(
                tab_labels(&workspace, cx),
                ["1: shell", "2: other", "3: first"]
            );
            cx.simulate_keystrokes("ctrl-b x");
            cx.run_until_parked();
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: again"]);
            assert_eq!(lua_global(&workspace, cx, "closed_first"), 1);
            assert_eq!(lua_global(&workspace, cx, "closed_other"), 1);
        }

        #[gpui::test]
        fn view_open_works_from_callbacks(cx: &mut TestAppContext) {
            let (workspace, cx) = open_workspace_with_init_lua(
                cx,
                r#"kugutsu.timer.after(10, function() kugutsu.view.open({ kind = "chat", title = "timer" }) end)
                kugutsu.system({ "true" }, function() kugutsu.view.open({ kind = "chat", title = "system" }) end)
                kugutsu.process.spawn({ "sh", "-c", "echo hi" }, {
                    on_stdout = function() kugutsu.view.open({ kind = "chat", title = "process" }) end,
                })"#,
            );
            cx.executor().advance_clock(Duration::from_millis(10));
            wait_until(cx, |cx| active_tab_count(&workspace, cx) == 4);
            let mut labels: Vec<_> = tab_labels(&workspace, cx)
                .into_iter()
                .map(|label| label.split_once(": ").unwrap().1.to_string())
                .collect();
            labels.sort();
            assert_eq!(labels, ["process", "shell", "system", "timer"]);
        }

        #[gpui::test]
        fn view_open_while_loading_init_lua(cx: &mut TestAppContext) {
            let (workspace, cx) = open_workspace_with_init_lua(
                cx,
                r#"kugutsu.view.open({ kind = "chat", title = "boot" })"#,
            );
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: boot"]);
            assert_eq!(active_position(&workspace, cx), (0, 1));
            let chat = chat_at(&workspace, cx, 1).unwrap();
            assert!(is_focused(&chat, cx));
        }

        #[gpui::test]
        fn actions_run_before_views_in_a_mapping(cx: &mut TestAppContext) {
            let (workspace, cx) = open_workspace_with_init_lua(
                cx,
                r#"kugutsu.keymap.set("<prefix>o", function()
                    kugutsu.view.open({ kind = "chat" })
                    kugutsu.action.new_workspace()
                end)"#,
            );
            cx.simulate_keystrokes("ctrl-b o");
            assert_eq!(workspace_count(&workspace, cx), 2);
            assert_eq!(active_position(&workspace, cx), (1, 1));
            assert!(chat_at(&workspace, cx, 1).is_some());
        }

        #[gpui::test]
        fn terminal_view_runs_the_command_in_the_directory(cx: &mut TestAppContext) {
            let dir = fresh_dir("terminal");
            let init = open_on_o(&format!(
                r#"{{ kind = "terminal", cmd = {{ "sh", "-c", "pwd -P; sleep 30" }}, cwd = {:?} }}"#,
                dir.to_str().unwrap()
            ));
            let (workspace, cx) = open_workspace_with_init_lua(cx, &init);
            cx.simulate_keystrokes("ctrl-b o");
            assert_eq!(active_position(&workspace, cx), (0, 1));
            let dir = dir.to_string_lossy().into_owned();
            poll_until(&workspace, cx, |w, cx| {
                active_screen_text(w, cx).contains(&dir)
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("tab-1-icon-terminal").is_some());
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: shell"]);
        }

        #[gpui::test]
        fn plugin_title_wins_over_osc_title(cx: &mut TestAppContext) {
            let osc = r#"cmd = { "sh", "-c", "printf '\\033]0;osc\\007'; sleep 30" }"#;
            let open_titled = open_on_o(&format!(
                r#"{{ kind = "terminal", title = "Plugin", {osc} }}"#
            ));
            let init = format!(
                r#"{open_titled}
                kugutsu.keymap.set("<prefix>u", function() kugutsu.view.open({{ kind = "terminal", {osc} }}) end)"#
            );
            let (workspace, cx) = open_workspace_with_init_lua(cx, &init);
            cx.simulate_keystrokes("ctrl-b o");
            poll_until(&workspace, cx, |w, cx| {
                let view = w.active_tab().and_then(Tab::active_terminal).unwrap();
                view.read(cx).title() == Some("osc")
            });
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: Plugin"]);
            cx.simulate_keystrokes("ctrl-b u");
            poll_until(&workspace, cx, |w, cx| {
                let view = w.active_tab().and_then(Tab::active_terminal).unwrap();
                view.read(cx).title() == Some("osc")
            });
            assert_eq!(
                tab_labels(&workspace, cx),
                ["1: shell", "2: Plugin", "3: osc"]
            );
        }

        #[gpui::test]
        fn terminal_view_exit_calls_on_close(cx: &mut TestAppContext) {
            let (workspace, cx) = open_workspace_with_init_lua(
                cx,
                &counting(r#"kind = "terminal", cmd = { "sh", "-c", "exit 0" }"#),
            );
            cx.simulate_keystrokes("ctrl-b o");
            wait_until(cx, |cx| {
                active_tab_count(&workspace, cx) == 1 && lua_global(&workspace, cx, "closed") == 1
            });
        }

        #[gpui::test]
        fn closing_a_terminal_view_from_lua_calls_on_close_once(cx: &mut TestAppContext) {
            let init = format!(
                "{}\n{}",
                counting(r#"kind = "terminal", cmd = { "sleep", "30" }"#),
                r#"kugutsu.keymap.set("<prefix>k", function() v:close() end)"#
            );
            let (workspace, cx) = open_workspace_with_init_lua(cx, &init);
            cx.simulate_keystrokes("ctrl-b o ctrl-b k");
            // 閉じたペインはターミナルも購読も落ちるので、プロセスの終了は届かず 1 回のまま
            cx.run_until_parked();
            assert_eq!(active_tab_count(&workspace, cx), 1);
            assert_eq!(lua_global(&workspace, cx, "closed"), 1);
        }

        #[gpui::test]
        fn terminal_view_that_fails_to_start_reports_an_error_and_calls_on_close(
            cx: &mut TestAppContext,
        ) {
            let init = format!(
                "{}\n{}",
                counting(r#"kind = "terminal", cwd = "/nonexistent-kugutsu-dir""#),
                r#"kugutsu.keymap.set("<prefix>u", function()
                    kugutsu.view.open({ kind = "terminal", cmd = { "kugutsu-no-such-program" },
                        on_close = function() closed = closed + 1 end })
                end)"#
            );
            let (workspace, cx) = open_workspace_with_init_lua(cx, &init);
            cx.simulate_keystrokes("ctrl-b o");
            cx.run_until_parked();
            assert_eq!(active_tab_count(&workspace, cx), 1);
            assert_eq!(lua_global(&workspace, cx, "closed"), 1);
            let message = workspace
                .read_with(cx, |w, _| w.config_error_message())
                .unwrap();
            assert!(message.contains("/nonexistent-kugutsu-dir"), "{message}");

            cx.simulate_keystrokes("ctrl-b u");
            cx.run_until_parked();
            assert_eq!(active_tab_count(&workspace, cx), 1);
            assert_eq!(lua_global(&workspace, cx, "closed"), 2);
            let errors = workspace.read_with(cx, |w, _| w.config_errors.clone());
            assert!(
                errors
                    .iter()
                    .any(|error| error.contains("kugutsu-no-such-program")),
                "{errors:?}"
            );
        }

        #[gpui::test]
        fn on_close_is_dropped_when_reloading_before_it_runs(cx: &mut TestAppContext) {
            // 起動時も reload 後も、init.lua が最初に開くビューの id は 0
            let (workspace, cx, _source) = open_reloadable_workspace(
                cx,
                r#"closed = 0
                kugutsu.view.open({ kind = "chat", title = "boot",
                    on_close = function() closed = closed + 1 end })"#,
            );
            // 閉じた直後、on_close が呼ばれる次のティックより前に reload する
            workspace.update_in(cx, |w, window, cx| {
                w.run(Command::ClosePane, window, cx);
                w.reload_config(window, cx);
            });
            cx.run_until_parked();
            // 古い state で予約した on_close は、新しい state の id 0 のビューに届かない
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: boot"]);
            assert_eq!(lua_global(&workspace, cx, "closed"), 0);
        }

        #[gpui::test]
        fn reload_detaches_open_views(cx: &mut TestAppContext) {
            let (workspace, cx, _source) = open_reloadable_workspace(
                cx,
                r#"closed = 0
                v = kugutsu.view.open({ kind = "chat", title = "boot",
                    on_close = function() closed = closed + 1 end })
                kugutsu.keymap.set("<prefix>t", function() v:set_title("New") end)"#,
            );
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: boot"]);
            // init.lua が開くビューは reload でもう一度開く
            cx.simulate_keystrokes("ctrl-b r");
            assert_eq!(
                tab_labels(&workspace, cx),
                ["1: shell", "2: boot", "3: boot"]
            );
            // 新しいハンドルは新しいタブだけを変える
            cx.simulate_keystrokes("ctrl-b t");
            assert_eq!(
                tab_labels(&workspace, cx),
                ["1: shell", "2: boot", "3: New"]
            );
            // 切り離したタブを閉じても、新しい Lua state の on_close は呼ばない
            cx.simulate_keystrokes("ctrl-b 2 ctrl-b x");
            cx.run_until_parked();
            assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: New"]);
            assert_eq!(lua_global(&workspace, cx, "closed"), 0);
            cx.simulate_keystrokes("ctrl-b 2 ctrl-b x");
            cx.run_until_parked();
            assert_eq!(lua_global(&workspace, cx, "closed"), 1);
        }

        #[gpui::test]
        fn reload_applies_the_config_to_chat_views(cx: &mut TestAppContext) {
            let mapping = open_on_o(r#"{ kind = "chat" }"#);
            let (workspace, cx, source) = open_reloadable_workspace(cx, &mapping);
            cx.simulate_keystrokes("ctrl-b o");
            *source.borrow_mut() = format!("kugutsu.opt.theme = \"kugutsu-light\"\n{mapping}");
            cx.simulate_keystrokes("ctrl-b r");
            let chat = chat_at(&workspace, cx, 1).unwrap();
            chat.read_with(cx, |chat, _| assert_eq!(chat.colors(), &light().ui));
        }

        #[gpui::test]
        fn agents_in_plugin_terminals_use_the_plugin_title(cx: &mut TestAppContext) {
            let (program, args) = fake_claude().program.unwrap();
            let cmd: Vec<_> = std::iter::once(program)
                .chain(args)
                .map(|arg| format!("{arg:?}"))
                .collect();
            let init = format!(
                "{}\n{}",
                open_on_o(&format!(
                    r#"{{ kind = "terminal", title = "X", cmd = {{ {} }} }}"#,
                    cmd.join(", ")
                )),
                r#"kugutsu.keymap.set("<prefix>u", function() kugutsu.view.open({ kind = "chat" }) end)"#
            );
            let (workspace, cx) = open_workspace_with_init_lua(cx, &init);
            cx.simulate_keystrokes("ctrl-b o ctrl-b u");
            poll_until(&workspace, cx, |w, cx| {
                w.agent_groups(cx)
                    .iter()
                    .flat_map(|group| &group.agents)
                    .any(|agent| agent.location == "2: X · pane 1")
            });
            let agents = workspace.read_with(cx, |w, cx| w.agent_groups(cx)[0].agents.len());
            assert_eq!(agents, 1);
        }

        #[gpui::test]
        fn closing_the_last_view_closes_the_window(cx: &mut TestAppContext) {
            let init = format!(
                "{}\n{}",
                open_on_o(r#"{ kind = "chat" }"#),
                r#"kugutsu.keymap.set("<prefix>k", function() v:close() end)"#
            );
            let (workspace, cx) = open_workspace_with_init_lua(cx, &init);
            cx.simulate_keystrokes("ctrl-b o ctrl-b 1 ctrl-b x");
            assert_eq!(tab_labels(&workspace, cx), ["1: chat"]);
            cx.simulate_keystrokes("ctrl-b k");
            cx.cx.run_until_parked();
            assert!(cx.cx.windows().is_empty());
        }

        /// Lua のグローバル変数の文字列。
        fn lua_text(
            workspace: &Entity<WorkspaceView>,
            cx: &mut VisualTestContext,
            name: &str,
        ) -> String {
            workspace.read_with(cx, |workspace, _| {
                let mut value = String::new();
                let runtime = workspace.lua.as_ref().expect("runtime");
                runtime
                    .call(|lua| {
                        value = lua.globals().get(name)?;
                        Ok(())
                    })
                    .unwrap();
                value
            })
        }

        #[gpui::test]
        fn chat_views_show_content_and_report_actions(cx: &mut TestAppContext) {
            let (workspace, cx) = open_workspace_with_init_lua(
                cx,
                r#"log = ""
                v = kugutsu.view.open({
                  kind = "chat",
                  on_submit = function(text)
                    log = log .. "submit:" .. text .. ";"
                    v:append({ type = "user", text = text })
                  end,
                  on_interrupt = function() log = log .. "interrupt;" end,
                })
                v:append({ type = "assistant", text = "hello" })"#,
            );
            assert!(is_rendered(cx, "chat-item-0-assistant"));
            cx.simulate_keystrokes("h i enter");
            cx.run_until_parked();
            assert_eq!(lua_text(&workspace, cx, "log"), "submit:hi;");
            // コールバックの中で足した項目も出る
            assert!(is_rendered(cx, "chat-item-1-user"));
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert_eq!(lua_text(&workspace, cx, "log"), "submit:hi;interrupt;");
        }

        #[gpui::test]
        fn removing_a_chip_focuses_the_pane_and_submit_reports_the_rest(cx: &mut TestAppContext) {
            let (workspace, cx) = open_workspace_with_init_lua(
                cx,
                r#"log = ""
                v = kugutsu.view.open({
                  kind = "chat",
                  on_submit = function(text, attachments)
                    log = log .. "submit:" .. text
                    for _, attachment in ipairs(attachments) do
                      log = log .. ":" .. attachment.label .. "=" .. attachment.value
                    end
                    log = log .. ";"
                  end,
                })
                v:attach("a.rs")
                v:attach({ label = "b.rs", value = "src/b.rs" })"#,
            );
            // フォーカスが外れていても、× のクリックはペインまで届いて入力欄にフォーカスを戻す
            cx.update(|window, _| window.blur());
            cx.run_until_parked();
            click(cx, "chat-composer-chip-1-remove");
            cx.simulate_keystrokes("h i enter");
            cx.run_until_parked();
            assert_eq!(lua_text(&workspace, cx, "log"), "submit:hi:b.rs=src/b.rs;");
            assert!(!is_rendered(cx, "chat-composer-chips"));
        }

        #[gpui::test]
        fn dropdowns_report_picks_and_the_stop_button_interrupts(cx: &mut TestAppContext) {
            let (workspace, cx) = open_workspace_with_init_lua(
                cx,
                r#"log = ""
                local options = { "default", { value = "plan", label = "Plan" } }
                v = kugutsu.view.open({
                  kind = "chat",
                  on_interrupt = function() log = log .. "interrupt;" end,
                  on_select = function(id, value)
                    log = log .. "select:" .. id .. "=" .. value .. ";"
                    -- プラグインが受け付けず、元の選択に戻す
                    v:set_dropdowns({ { id = "mode", options = options, selected = "default" } })
                  end,
                })
                v:set_dropdowns({ { id = "mode", options = options } })
                v:set_working({ label = "Bash" })"#,
            );
            click(cx, "chat-dropdown-1:default");
            click(cx, "chat-dropdown-option-2:Plan");
            assert_eq!(lua_text(&workspace, cx, "log"), "select:mode=plan;");
            assert!(is_rendered(cx, "chat-dropdown-1:default"));
            assert!(!is_rendered(cx, "chat-dropdown-menu:mode"));
            click(cx, "chat-composer-stop");
            assert_eq!(
                lua_text(&workspace, cx, "log"),
                "select:mode=plan;interrupt;"
            );
        }

        #[gpui::test]
        fn moving_to_another_tab_closes_the_menu(cx: &mut TestAppContext) {
            let (_workspace, cx) = open_workspace_with_init_lua(
                cx,
                r#"v = kugutsu.view.open({ kind = "chat" })
                v:set_dropdowns({ { id = "mode", options = { "default" } } })"#,
            );
            // 非アクティブなウィンドウではフォーカスの変化が通知されない
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            click(cx, "chat-dropdown-1:default");
            assert!(is_rendered(cx, "chat-dropdown-menu:mode"));
            // prefix のキーはチャットビューに届かないが、タブを移ると入力欄のフォーカスが外れて閉じる
            cx.simulate_keystrokes("ctrl-b 1");
            cx.run_until_parked();
            cx.simulate_keystrokes("ctrl-b 2");
            cx.run_until_parked();
            assert!(is_rendered(cx, "chat-dropdown-1:default"));
            assert!(!is_rendered(cx, "chat-dropdown-menu:mode"));
        }

        #[gpui::test]
        fn asks_are_answered_from_the_keyboard(cx: &mut TestAppContext) {
            let (workspace, cx) = open_workspace_with_init_lua(
                cx,
                r#"log = ""
                v = kugutsu.view.open({ kind = "chat" })
                v:ask({ title = "Run?", options = { { label = "Allow" }, { label = "Deny" } } },
                  function(option) log = log .. option .. ";" end)"#,
            );
            assert!(is_rendered(cx, "chat-ask-0"));
            // prefix は答えを待つ間も効く
            cx.simulate_keystrokes("ctrl-b c");
            assert_eq!(active_tab_count(&workspace, cx), 3);
            cx.simulate_keystrokes("ctrl-b 2 2");
            cx.run_until_parked();
            assert_eq!(lua_text(&workspace, cx, "log"), "2;");
            assert!(!is_rendered(cx, "chat-ask-0"));
        }

        #[gpui::test]
        fn multiple_asks_pass_the_checked_options(cx: &mut TestAppContext) {
            let (workspace, cx) = open_workspace_with_init_lua(
                cx,
                r#"log = ""
                v = kugutsu.view.open({ kind = "chat" })
                v:ask({ title = "Pick", multiple = true,
                        options = { { label = "A" }, { label = "B" }, { label = "Other", message = true } } },
                  function(options, message)
                    log = table.concat(options, ",") .. ":" .. tostring(message)
                  end)"#,
            );
            // チャットビューのタブに移ってから、3 と 1 をチェックして送る
            cx.simulate_keystrokes("ctrl-b 2");
            cx.simulate_keystrokes("3 1 enter");
            cx.run_until_parked();
            assert_eq!(lua_text(&workspace, cx, "log"), "");
            cx.simulate_keystrokes("h i enter");
            cx.run_until_parked();
            assert_eq!(lua_text(&workspace, cx, "log"), "1,3:hi");
            assert!(!is_rendered(cx, "chat-ask-0"));
        }

        #[gpui::test]
        fn chat_callback_errors_are_shown(cx: &mut TestAppContext) {
            let (_workspace, cx) = open_workspace_with_init_lua(
                cx,
                r#"kugutsu.view.open({ kind = "chat", on_submit = function() error("boom") end })"#,
            );
            assert!(!is_rendered(cx, "config-error"));
            cx.simulate_keystrokes("x enter");
            cx.run_until_parked();
            assert!(is_rendered(cx, "config-error"));
        }

        #[gpui::test]
        fn reload_detaches_chat_views(cx: &mut TestAppContext) {
            // 起動時も reload 後も、init.lua が最初に開くビューと ask の id は 0
            let (workspace, cx, _source) = open_reloadable_workspace(
                cx,
                r#"log = ""
                v = kugutsu.view.open({ kind = "chat", title = "boot",
                  on_submit = function(text) log = log .. "submit:" .. text .. ";" end,
                  on_link = function(item, label) log = log .. "link:" .. label .. ";" end })
                v:set_header({ title = "boot", links = { "Open" } })
                v:ask({ title = "Run?", options = { { label = "Allow" } } },
                  function(option) log = log .. "ask:" .. option .. ";" end)
                v:set_working({ label = "Bash" })
                v:set_dropdowns({ { id = "mode", options = { "plan" } } })"#,
            );
            assert!(is_rendered(cx, "chat-dropdown-1:plan"));
            cx.simulate_keystrokes("ctrl-b r");
            cx.run_until_parked();
            assert_eq!(
                tab_labels(&workspace, cx),
                ["1: shell", "2: boot", "3: boot"]
            );
            // 切り離したビューは ask と working を消し、入力を受け付けない
            cx.simulate_keystrokes("ctrl-b 2");
            cx.run_until_parked();
            assert!(!is_rendered(cx, "chat-ask-0"));
            assert!(!is_rendered(cx, "chat-working"));
            assert!(is_rendered(cx, "chat-composer-detached"));
            // ドロップダウンも消え、停止ボタンは送信ボタン（無効）に戻る
            assert!(!is_rendered(cx, "chat-dropdown-1:plan"));
            assert!(is_rendered(cx, "chat-composer-send:disabled"));
            cx.simulate_keystrokes("1 x enter");
            cx.run_until_parked();
            // リンクのクリックは切り離した後も emit されるが、Lua には渡さない
            click(cx, "chat-header-link-1:Open");
            // 新しい Lua state の同じ id のビューには届かない
            assert_eq!(lua_text(&workspace, cx, "log"), "");
            cx.simulate_keystrokes("ctrl-b 3 1");
            cx.run_until_parked();
            assert_eq!(lua_text(&workspace, cx, "log"), "ask:1;");
        }

        /// `view:set_agent` で報告する Agent。
        mod reported_agents {
            use super::*;

            /// `<prefix>o` で `opts` のビューを開き、ほかのキーでその Agent を報告する `init.lua`。
            fn init_lua(opts: &str) -> String {
                format!(
                    "{}\n{}",
                    open_on_o(opts),
                    r#"local function report(kind, state)
                        return function() v:set_agent({ kind = kind, state = state }) end
                    end
                    kugutsu.keymap.set("<prefix>w", report("Claude Code", "working"))
                    kugutsu.keymap.set("<prefix>a", report("Claude Code", "blocked"))
                    kugutsu.keymap.set("<prefix>i", report("Claude Code", "idle"))
                    kugutsu.keymap.set("<prefix>g", report("Codex", "idle"))
                    kugutsu.keymap.set("<prefix>z", function() v:set_agent(nil) end)
                    kugutsu.keymap.set("<prefix>q", function()
                        v:close()
                        v:set_agent({ kind = "Claude Code", state = "working" })
                    end)"#
                )
            }

            const CHAT: &str = r#"{ kind = "chat", title = "Claude Code" }"#;
            const TERMINAL: &str = r#"{ kind = "terminal", title = "X", cmd = { "sleep", "30" } }"#;

            fn open<'a>(
                cx: &'a mut TestAppContext,
                opts: &str,
            ) -> (Entity<WorkspaceView>, &'a mut VisualTestContext) {
                open_workspace_with_init_lua(cx, &init_lua(opts))
            }

            /// 全 workspace の Agent の名前・状態・場所。
            fn agents(
                workspace: &Entity<WorkspaceView>,
                cx: &mut VisualTestContext,
            ) -> Vec<(String, AgentState, String)> {
                workspace.read_with(cx, |w, cx| {
                    w.agent_groups(cx)
                        .into_iter()
                        .flat_map(|group| group.agents)
                        .map(|agent| (agent.label, agent.state, agent.location))
                        .collect()
                })
            }

            fn agent(
                label: &str,
                state: AgentState,
                location: &str,
            ) -> (String, AgentState, String) {
                (label.into(), state, location.into())
            }

            fn states(
                workspace: &Entity<WorkspaceView>,
                cx: &mut VisualTestContext,
            ) -> Vec<AgentState> {
                agents(workspace, cx)
                    .into_iter()
                    .map(|(_, state, _)| state)
                    .collect()
            }

            /// 全 workspace の Agent の行が、ユーザーが見ているペインのものか。
            fn active_rows(
                workspace: &Entity<WorkspaceView>,
                cx: &mut VisualTestContext,
            ) -> Vec<bool> {
                workspace.read_with(cx, |w, cx| {
                    w.agent_groups(cx)
                        .into_iter()
                        .flat_map(|group| group.agents)
                        .map(|agent| agent.active)
                        .collect()
                })
            }

            /// Agent のポーリングを 1 回進める。
            fn poll_once(cx: &mut VisualTestContext) {
                cx.executor().advance_clock(AGENT_POLL_INTERVAL);
                cx.run_until_parked();
            }

            #[gpui::test]
            fn plugin_agent_is_listed_in_the_sidebar(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, CHAT);
                cx.simulate_keystrokes("ctrl-b o ctrl-b w");
                // ポーリングを待たずに出る
                assert_eq!(
                    agents(&workspace, cx),
                    [agent(
                        "Claude Code",
                        AgentState::Working,
                        "2: Claude Code · GUI"
                    )]
                );
                assert!(is_rendered(cx, "agent-0"));
                assert!(is_rendered(cx, "status-agents-working"));
                // 見ている間だけ行を強調する
                assert_eq!(active_rows(&workspace, cx), [true]);
                cx.simulate_keystrokes("ctrl-b 1");
                assert_eq!(active_rows(&workspace, cx), [false]);
            }

            #[gpui::test]
            fn plugin_agent_becomes_done_when_unfocused(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, CHAT);
                cx.simulate_keystrokes("ctrl-b o ctrl-b w ctrl-b 1 ctrl-b i");
                assert_eq!(states(&workspace, cx), [AgentState::Done]);
                assert!(is_rendered(cx, "status-agents-done"));
                // 見ていない間は done のまま
                poll_once(cx);
                assert_eq!(states(&workspace, cx), [AgentState::Done]);
                // フォーカスすると次のポーリングで idle に戻る
                cx.simulate_keystrokes("ctrl-b 2");
                poll_once(cx);
                assert_eq!(states(&workspace, cx), [AgentState::Idle]);
                assert!(!is_rendered(cx, "status-agents-done"));
            }

            #[gpui::test]
            fn plugin_agent_becomes_done_in_another_workspace(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, CHAT);
                // ビューは workspace 1 のタブ 2 でアクティブのまま、workspace 2 のタブ 2 へ移る。
                // workspace の番号だけが違う
                cx.simulate_keystrokes("ctrl-b o ctrl-b w ctrl-b shift-c ctrl-b c ctrl-b i");
                assert_eq!(active_position(&workspace, cx), (1, 1));
                assert_eq!(states(&workspace, cx), [AgentState::Done]);
                // workspace 1 へ戻ると次のポーリングで idle に戻る
                cx.simulate_keystrokes("ctrl-b shift-p");
                poll_once(cx);
                assert_eq!(states(&workspace, cx), [AgentState::Idle]);
            }

            #[gpui::test]
            fn plugin_agent_in_an_unfocused_split_pane_becomes_done(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, TERMINAL);
                // ビューのタブを分割し、新しいペインにフォーカスがある
                cx.simulate_keystrokes("ctrl-b o ctrl-b w ctrl-b v ctrl-b i");
                let (label, state, location) = agents(&workspace, cx).remove(0);
                assert_eq!((label.as_str(), state), ("Claude Code", AgentState::Done));
                // 分割しても、ビューのペインの名前と番号のまま
                assert_eq!(location, "2: X · pane 1");
            }

            #[gpui::test]
            fn plugin_agent_finishing_while_focused_goes_idle(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, CHAT);
                cx.simulate_keystrokes("ctrl-b o ctrl-b w ctrl-b i");
                assert_eq!(states(&workspace, cx), [AgentState::Idle]);
            }

            #[gpui::test]
            fn blocked_plugin_agent_does_not_become_done(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, CHAT);
                cx.simulate_keystrokes("ctrl-b o ctrl-b a ctrl-b 1 ctrl-b i");
                assert_eq!(states(&workspace, cx), [AgentState::Idle]);
            }

            #[gpui::test]
            fn changing_the_kind_starts_a_new_agent(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, CHAT);
                cx.simulate_keystrokes("ctrl-b o ctrl-b w ctrl-b 1 ctrl-b g");
                assert_eq!(
                    agents(&workspace, cx),
                    [agent("Codex", AgentState::Idle, "2: Claude Code · GUI")]
                );
            }

            #[gpui::test]
            fn clicking_a_plugin_agent_focuses_its_view(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, CHAT);
                cx.simulate_keystrokes("ctrl-b o ctrl-b w ctrl-b 1");
                assert_eq!(active_position(&workspace, cx), (0, 0));
                let row = bounds(cx, "agent-0");
                cx.simulate_click(row.center(), gpui::Modifiers::none());
                assert_eq!(active_position(&workspace, cx), (0, 1));
                let chat = chat_at(&workspace, cx, 1).expect("chat view");
                assert!(is_focused(&chat, cx));
            }

            #[gpui::test]
            fn blocked_plugin_agents_show_in_dots_and_counts(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, CHAT);
                cx.simulate_keystrokes("ctrl-b o ctrl-b a ctrl-b 1");
                assert_eq!(states(&workspace, cx), [AgentState::Blocked]);
                for selector in [
                    "agent-0",
                    "agents-blocked-count",
                    "workspace-0-dot-blocked",
                    "tab-1-dot-blocked",
                    "status-agents-blocked",
                ] {
                    assert!(is_rendered(cx, selector), "{selector}");
                }
            }

            #[gpui::test]
            fn set_agent_nil_removes_the_agent(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, CHAT);
                cx.simulate_keystrokes("ctrl-b o ctrl-b w");
                assert!(is_rendered(cx, "agent-0"));
                cx.simulate_keystrokes("ctrl-b z");
                assert_eq!(agents(&workspace, cx), []);
                assert!(!is_rendered(cx, "agent-0"));
                assert!(!is_rendered(cx, "status-agents-working"));
            }

            #[gpui::test]
            fn set_agent_after_close_is_ignored(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, CHAT);
                cx.simulate_keystrokes("ctrl-b o ctrl-b q");
                cx.run_until_parked();
                assert_eq!(tab_labels(&workspace, cx), ["1: shell"]);
                assert_eq!(agents(&workspace, cx), []);
            }

            #[gpui::test]
            fn reported_agent_overrides_terminal_detection(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, TERMINAL);
                cx.simulate_keystrokes("ctrl-b o");
                // ポーリングを進めないので、検出した Agent は上書きされない
                inject_terminal_agent(
                    &workspace,
                    cx,
                    (0, 1, 0),
                    AgentKind::Codex,
                    AgentState::Working,
                );
                cx.simulate_keystrokes("ctrl-b a");
                assert_eq!(
                    agents(&workspace, cx),
                    [agent("Claude Code", AgentState::Blocked, "2: X · pane 1")]
                );
                // 報告を外すと検出した Agent に戻る
                cx.simulate_keystrokes("ctrl-b z");
                assert_eq!(
                    agents(&workspace, cx),
                    [agent("Codex", AgentState::Working, "2: X · pane 1")]
                );
            }

            /// ポーリングでターミナルの検出と報告した Agent の両方を更新する。`||` で短絡すると、
            /// 先に走査したペインに変化があったときに報告側の refocus が飛ばされ、これが落ちる。
            #[gpui::test]
            fn polling_refreshes_terminals_and_reported_agents_alike(cx: &mut TestAppContext) {
                let (workspace, cx) = open(cx, CHAT);
                cx.simulate_keystrokes("ctrl-b o ctrl-b w ctrl-b 1 ctrl-b i ctrl-b 2");
                // 先に走査するシェルのペインの検出結果は、次のポーリングで消える（変化がある）
                inject_terminal_agent(
                    &workspace,
                    cx,
                    (0, 0, 0),
                    AgentKind::Codex,
                    AgentState::Working,
                );
                assert_eq!(
                    states(&workspace, cx),
                    [AgentState::Working, AgentState::Done]
                );
                poll_once(cx);
                // シェルの変化があっても、報告した Agent の done も戻る
                assert_eq!(states(&workspace, cx), [AgentState::Idle]);
                assert!(!is_rendered(cx, "status-agents-done"));
            }

            #[gpui::test]
            fn reload_forgets_reported_agents(cx: &mut TestAppContext) {
                let (workspace, cx, _source) = open_reloadable_workspace(cx, &init_lua(CHAT));
                cx.simulate_keystrokes("ctrl-b o ctrl-b w");
                assert_eq!(states(&workspace, cx), [AgentState::Working]);
                cx.simulate_keystrokes("ctrl-b r");
                assert_eq!(tab_labels(&workspace, cx), ["1: shell", "2: Claude Code"]);
                assert_eq!(agents(&workspace, cx), []);
            }

            #[gpui::test]
            fn reload_shows_the_detected_agent_of_a_terminal_view_again(cx: &mut TestAppContext) {
                let (workspace, cx, _source) = open_reloadable_workspace(cx, &init_lua(TERMINAL));
                cx.simulate_keystrokes("ctrl-b o");
                // ポーリングを進めないので、検出した Agent は上書きされない
                inject_terminal_agent(
                    &workspace,
                    cx,
                    (0, 1, 0),
                    AgentKind::Codex,
                    AgentState::Working,
                );
                cx.simulate_keystrokes("ctrl-b a");
                assert_eq!(states(&workspace, cx), [AgentState::Blocked]);
                cx.simulate_keystrokes("ctrl-b r");
                assert_eq!(
                    agents(&workspace, cx),
                    [agent("Codex", AgentState::Working, "2: X · pane 1")]
                );
            }
        }
    }

    /// `kugutsu.pane.cwd()`: Lua を呼んでいる間のアクティブなペインの作業ディレクトリ。
    mod pane_cwd {
        use super::*;

        /// `<prefix>w` で `cwd = kugutsu.pane.cwd()` を入れる割り当て。
        const STORE_CWD_ON_W: &str =
            r#"kugutsu.keymap.set("<prefix>w", function() cwd = kugutsu.pane.cwd() end)"#;

        struct Setup<'a> {
            workspace: Entity<WorkspaceView>,
            cx: &'a mut VisualTestContext,
            /// 最初のペインの作業ディレクトリ。
            first: String,
            /// 以降に開くペインが起動後に `cd` するディレクトリ。
            later: String,
        }

        /// 最初のペインを `<name>-first`、以降のペインを `<name>-later` のディレクトリで動かし、
        /// `init_lua` を読み込んだ（reload できる）ワークスペースを開く。最初のペインの
        /// ディレクトリが読めるようになるまで待ってから返す。
        fn open<'a>(cx: &'a mut TestAppContext, name: &str, init_lua: &str) -> Setup<'a> {
            let first = fresh_dir(&format!("{name}-first"));
            let later = fresh_dir(&format!("{name}-later"));
            let first_options = SpawnOptions {
                cwd: Some(first.clone()),
                ..sleep_options()
            };
            // 分割したペインは分割元のディレクトリで始まるので、起動した後で `later` に移す
            let later_options = sh(format!("cd '{}' && exec sleep 30", later.display()));
            let source = init_lua.to_string();
            let load: ConfigLoader =
                Rc::new(move || crate::config::evaluate(&source, crate::config::FILE_NAME));
            let (workspace, cx) =
                open_workspace_with_panes(cx, first_options, later_options, load(), load);
            let reader = active_terminal_view(&workspace, cx).read_with(cx, |v, _| v.cwd_reader());
            wait_until(cx, |_| reader().as_deref() == Some(first.as_path()));
            Setup {
                workspace,
                cx,
                first: first.display().to_string(),
                later: later.display().to_string(),
            }
        }

        impl Setup<'_> {
            fn value(&mut self, expr: &str) -> String {
                lua_value(&self.workspace, self.cx, expr)
            }

            /// `keys` を押した後の Lua のグローバル `cwd`。
            fn press_and_read_cwd(&mut self, keys: &str) -> String {
                self.cx.simulate_keystrokes(keys);
                self.cx.run_until_parked();
                self.value("cwd")
            }

            /// 新しいペインは起動した後で `later` に `cd` するので、`<prefix>w` を押し直しながら待つ。
            fn press_until_cwd(&mut self, expected: &str) {
                let workspace = self.workspace.clone();
                wait_until(self.cx, |cx| {
                    cx.simulate_keystrokes("ctrl-b w");
                    lua_value(&workspace, cx, "cwd") == expected
                });
            }

            fn error(&mut self) -> Option<String> {
                self.workspace
                    .read_with(self.cx, |workspace, _| workspace.config_error_message())
            }
        }

        #[gpui::test]
        fn returns_the_active_terminal_directory(cx: &mut TestAppContext) {
            let mut s = open(
                cx,
                "pane-active",
                &format!(
                    r#"{STORE_CWD_ON_W}
                    kugutsu.keymap.set("<prefix>e", function() kugutsu.pane.cwd(); error("boom") end)"#
                ),
            );
            assert_eq!(s.press_and_read_cwd("ctrl-b w"), s.first);
            // 呼び終えた後は読み出しが残っていない
            assert_eq!(s.value("kugutsu.pane.cwd()"), "nil");
            // 関数がエラーで止まっても残らない
            s.cx.simulate_keystrokes("ctrl-b e");
            s.cx.run_until_parked();
            assert!(s.error().is_some_and(|err| err.contains("boom")));
            assert_eq!(s.value("kugutsu.pane.cwd()"), "nil");
        }

        #[gpui::test]
        fn follows_the_active_tab_pane_and_workspace(cx: &mut TestAppContext) {
            let mut s = open(cx, "pane-follow", STORE_CWD_ON_W);
            let later = s.later.clone();
            // タブ
            s.cx.simulate_keystrokes("ctrl-b c");
            s.press_until_cwd(&later);
            assert_eq!(s.press_and_read_cwd("ctrl-b p ctrl-b w"), s.first);
            // タブの中の分割
            s.cx.simulate_keystrokes("ctrl-b v");
            s.press_until_cwd(&later);
            assert_eq!(s.press_and_read_cwd("ctrl-b h ctrl-b w"), s.first);
            // workspace
            s.cx.simulate_keystrokes("ctrl-b shift-c");
            s.press_until_cwd(&later);
            assert_eq!(s.press_and_read_cwd("ctrl-b shift-p ctrl-b w"), s.first);
        }

        #[gpui::test]
        fn is_nil_in_a_chat_view(cx: &mut TestAppContext) {
            let mut s = open(
                cx,
                "pane-chat",
                &format!(
                    r#"{STORE_CWD_ON_W}
                    kugutsu.keymap.set("<prefix>o", function() kugutsu.view.open({{ kind = "chat" }}) end)"#
                ),
            );
            assert_eq!(s.press_and_read_cwd("ctrl-b w"), s.first);
            assert_eq!(s.press_and_read_cwd("ctrl-b o ctrl-b w"), "nil");
            assert_eq!(s.error(), None);
        }

        /// README に書いた振る舞いの確認（`kugutsu.action.*` は関数の後で行う）。
        #[gpui::test]
        fn is_read_before_the_mapping_actions_run(cx: &mut TestAppContext) {
            let mut s = open(
                cx,
                "pane-actions",
                r#"kugutsu.keymap.set("<prefix>w", function()
                    kugutsu.action.new_tab()
                    cwd = kugutsu.pane.cwd()
                end)"#,
            );
            assert_eq!(s.press_and_read_cwd("ctrl-b w"), s.first);
            assert_eq!(active_tab_count(&s.workspace, s.cx), 2);
        }

        #[gpui::test]
        fn works_in_timer_system_and_process_callbacks(cx: &mut TestAppContext) {
            let s = open(
                cx,
                "pane-callbacks",
                r#"kugutsu.timer.after(10, function() timer_cwd = kugutsu.pane.cwd() end)
                kugutsu.system({ "true" }, function() system_cwd = kugutsu.pane.cwd() end)
                kugutsu.process.spawn({ "sh", "-c", "echo hi" }, {
                    on_stdout = function() process_cwd = kugutsu.pane.cwd() end,
                })"#,
            );
            s.cx.executor().advance_clock(Duration::from_millis(10));
            let (workspace, first) = (s.workspace.clone(), s.first.clone());
            wait_until(s.cx, |cx| {
                ["timer_cwd", "system_cwd", "process_cwd"]
                    .iter()
                    .all(|name| lua_value(&workspace, cx, name) == first)
            });
        }

        #[gpui::test]
        fn on_close_reads_the_pane_that_becomes_active(cx: &mut TestAppContext) {
            let s = open(
                cx,
                "pane-on-close",
                r#"kugutsu.keymap.set("<prefix>o", function()
                    kugutsu.view.open({
                        kind = "chat",
                        on_close = function() closed_cwd = kugutsu.pane.cwd() end,
                    })
                end)"#,
            );
            s.cx.simulate_keystrokes("ctrl-b o ctrl-b x");
            let (workspace, first) = (s.workspace.clone(), s.first.clone());
            wait_until(s.cx, |cx| lua_value(&workspace, cx, "closed_cwd") == first);
        }

        /// イベントを出したチャットではなく、アクティブなペインのディレクトリを返す。
        #[gpui::test]
        fn chat_events_read_the_active_pane(cx: &mut TestAppContext) {
            let mut s = open(
                cx,
                "pane-chat-event",
                r#"kugutsu.keymap.set("<prefix>o", function()
                    kugutsu.view.open({
                        kind = "chat",
                        on_submit = function() submit_cwd = kugutsu.pane.cwd() end,
                    })
                end)"#,
            );
            s.cx.simulate_keystrokes("ctrl-b o");
            s.cx.run_until_parked();
            let chat = s.workspace.read_with(s.cx, |w, _| {
                w.active_tab()
                    .and_then(Tab::active_pane)
                    .and_then(Pane::chat)
                    .cloned()
                    .expect("chat view")
            });
            // チャットのタブから最初のタブに戻ってから、チャットのイベントを送る
            s.cx.simulate_keystrokes("ctrl-b p");
            let event = ChatEvent::Submit {
                text: "hi".into(),
                attachments: Vec::new(),
            };
            s.workspace.update_in(s.cx, |w, window, cx| {
                w.on_chat_event(&chat, &event, window, cx)
            });
            assert_eq!(s.value("submit_cwd"), s.first);
        }

        #[gpui::test]
        fn works_after_reload(cx: &mut TestAppContext) {
            let mut s = open(cx, "pane-reload", STORE_CWD_ON_W);
            let runtime = |s: &mut Setup| s.workspace.read_with(s.cx, |w, _| w.lua.clone());
            let before = runtime(&mut s);
            s.cx.simulate_keystrokes("ctrl-b r");
            // 新しい Lua state に入れ替わっている
            assert_ne!(runtime(&mut s), before);
            assert_eq!(s.press_and_read_cwd("ctrl-b w"), s.first);
        }
    }

    /// 分割したペインは、分割元のペインの作業ディレクトリで始まる。
    mod split_cwd {
        use super::*;

        struct Setup<'a> {
            workspace: Entity<WorkspaceView>,
            cx: &'a mut VisualTestContext,
            /// 最初のペインが起動後に `cd` したディレクトリ。
            first: PathBuf,
            /// 最初のペインで Enter を押すと `cd` するディレクトリ。
            moved: PathBuf,
            /// `spawn_options` の作業ディレクトリ（分割元に従わないペインが始まる場所）。
            later: PathBuf,
        }

        /// 最初のペインが `<name>-first` に `cd` し終えたワークスペースを開く。
        fn open<'a>(cx: &'a mut TestAppContext, name: &str) -> Setup<'a> {
            let [first, moved, later] =
                ["first", "moved", "later"].map(|dir| fresh_dir(&format!("{name}-{dir}")));
            let script = format!(
                "cd '{}' && read _ && cd '{}' && exec sleep 30",
                first.display(),
                moved.display()
            );
            let later_options = SpawnOptions {
                cwd: Some(later.clone()),
                ..sleep_options()
            };
            let (workspace, cx) = open_workspace_reporting(cx, sh(script), later_options);
            let mut setup = Setup {
                workspace,
                cx,
                first: first.clone(),
                moved,
                later,
            };
            setup.wait_for_active_cwd(&first);
            setup
        }

        impl Setup<'_> {
            /// アクティブなペインの作業ディレクトリが `expected` になるまで待つ。
            fn wait_for_active_cwd(&mut self, expected: &Path) {
                let view = active_terminal_view(&self.workspace, self.cx);
                self.wait_for_cwd(&view, expected);
            }

            fn wait_for_cwd(&mut self, view: &Entity<TerminalView>, expected: &Path) {
                let reader = view.read_with(self.cx, |view, _| view.cwd_reader());
                wait_for(self.cx, |_| {
                    let cwd = reader();
                    if cwd.as_deref() == Some(expected) {
                        Ok(())
                    } else {
                        Err(format!("in {cwd:?}, expected {expected:?}"))
                    }
                });
            }
        }

        #[gpui::test]
        fn new_tabs_and_workspaces_do_not_follow_the_active_pane(cx: &mut TestAppContext) {
            let mut s = open(cx, "split-new-tab");
            let (first, later) = (s.first.clone(), s.later.clone());
            s.cx.simulate_keystrokes("ctrl-b c");
            assert_eq!(active_tab_count(&s.workspace, s.cx), 2);
            s.wait_for_active_cwd(&later);
            s.cx.simulate_keystrokes("ctrl-b p");
            s.wait_for_active_cwd(&first);
            s.cx.simulate_keystrokes("ctrl-b shift-c");
            assert_eq!(workspace_count(&s.workspace, s.cx), 2);
            s.wait_for_active_cwd(&later);
        }

        #[gpui::test]
        fn split_starts_in_the_active_panes_directory(cx: &mut TestAppContext) {
            let mut s = open(cx, "split-active");
            let first = s.first.clone();
            for (keys, panes) in [("ctrl-b v", 2), ("ctrl-b s", 3)] {
                s.cx.simulate_keystrokes(keys);
                assert_eq!(active_pane_count(&s.workspace, s.cx), panes);
                s.wait_for_active_cwd(&first);
            }
        }

        #[gpui::test]
        fn split_follows_the_active_pane_not_the_first_one(cx: &mut TestAppContext) {
            let mut s = open(cx, "split-follow");
            let (first, moved) = (s.first.clone(), s.moved.clone());
            s.cx.simulate_keystrokes("ctrl-b v");
            s.wait_for_active_cwd(&first);
            // 最初のペインだけを `moved` に移す
            s.cx.simulate_keystrokes("ctrl-b h enter");
            s.wait_for_active_cwd(&moved);
            s.cx.simulate_keystrokes("ctrl-b l ctrl-b s");
            assert_eq!(active_pane_count(&s.workspace, s.cx), 3);
            s.wait_for_active_cwd(&first);
            s.cx.simulate_keystrokes("ctrl-b h ctrl-b s");
            assert_eq!(active_pane_count(&s.workspace, s.cx), 4);
            s.wait_for_active_cwd(&moved);
        }

        /// 読めたディレクトリが kugutsu から開けない場合。`split` からこの経路を通るかは OS による
        /// （Linux では消えたディレクトリは読めない）ので、直接呼ぶ。
        #[gpui::test]
        fn spawn_split_pane_retries_without_a_missing_directory(cx: &mut TestAppContext) {
            let mut s = open(cx, "split-missing");
            let (missing, later) = (s.first.join("nope"), s.later.clone());
            let pane = s
                .workspace
                .update_in(s.cx, |w, window, cx| {
                    w.spawn_split_pane(Some(missing), window, cx)
                })
                .expect("a pane opens without the directory");
            let view = pane.terminal().cloned().expect("terminal pane");
            s.wait_for_cwd(&view, &later);
        }

        #[gpui::test]
        fn split_falls_back_when_the_directory_was_removed(cx: &mut TestAppContext) {
            let mut s = open(cx, "split-removed");
            let later = s.later.clone();
            std::fs::remove_dir(&s.first).unwrap();
            s.cx.simulate_keystrokes("ctrl-b v");
            assert_eq!(active_pane_count(&s.workspace, s.cx), 2);
            s.wait_for_active_cwd(&later);
        }
    }
}
