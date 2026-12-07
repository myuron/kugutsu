//! PTY 上でシェルを動かすターミナルのモデル。

pub mod colors;
pub mod content;
pub mod keys;
mod listener;
mod osc7;
pub mod process;
mod pty;
pub mod scroll;
pub mod scroll_mode;
pub mod selection;
pub mod size;

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, Notify, OnResize};
use alacritty_terminal::event_loop::{EventLoop, Msg, Notifier};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::tty::{self, Options, Shell};
use futures::channel::mpsc::{self, UnboundedReceiver};

pub use alacritty_terminal::grid::Scroll;
pub use alacritty_terminal::index::Side;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::selection::Selection;
pub use alacritty_terminal::selection::SelectionType;
use content::{Cursor, Snapshot};
use listener::Listener;
use process::ProcessInfo;
use pty::ScanningPty;
use scroll::{ClickReporting, PointerMode, WheelMode};
use scroll_mode::Anchor;
use size::GridSize;

use crate::theme::TerminalColors;

/// 起動するプログラム。`None` なら `$SHELL`（未設定なら passwd に登録されたシェル）。
#[derive(Debug, Clone, Default)]
pub struct SpawnOptions {
    pub program: Option<(String, Vec<String>)>,
    /// 作業ディレクトリ。`None` なら kugutsu の作業ディレクトリ。
    pub cwd: Option<PathBuf>,
}

/// ビューが反応すべきターミナルのイベント。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    /// 画面内容が変わった。
    Wakeup,
    Title(String),
    ResetTitle,
    /// シェルが OSC 7 で作業ディレクトリを知らせた。
    Directory(PathBuf),
    /// プロセスが終了したか、PTY の I/O スレッドが止まった。
    Exit,
}

/// [`Terminal::spawn`] が返すチャネルに届くイベント。[`Terminal::handle_event`] に渡す。
#[derive(Debug)]
pub enum PtyEvent {
    /// alacritty からのイベント。
    Term(Event),
    /// 出力に OSC 7 があった（alacritty はイベントにしないので PTY の読み取りで拾う）。
    Directory(PathBuf),
}

/// PTY と接続されたターミナル。
pub struct Terminal {
    term: Arc<FairMutex<Term<Listener>>>,
    notifier: Notifier,
    size: GridSize,
    /// フォアグラウンドのプロセスを調べるために複製した PTY の master 側。
    /// [`Terminal::cwd_reader`] は `Weak` でしか持たないので、`Terminal` を落とせば閉じる。
    master: Arc<File>,
}

impl Terminal {
    /// PTY を作成してプログラムを起動する。返り値の受信側にはターミナルからのイベントが届き、
    /// それぞれ [`Terminal::handle_event`] に渡す必要がある。
    pub fn spawn(
        options: SpawnOptions,
        size: GridSize,
    ) -> io::Result<(Self, UnboundedReceiver<PtyEvent>)> {
        let cwd = options.cwd.map(working_directory).transpose()?;
        // `$PWD` を信じるシェルやツールがずれないよう、作業ディレクトリに合わせる。alacritty は
        // 環境変数を文字列でしか受け取らないので、UTF-8 でないパス（分割元から引き継いだもの）では設定
        // しない。kugutsu の `$PWD` が残るが、シェルは実際のディレクトリと違えば直す
        let env = cwd
            .as_deref()
            .and_then(|cwd| cwd.to_str())
            .map(|cwd| HashMap::from([("PWD".to_string(), cwd.to_string())]))
            .unwrap_or_default();
        let pty_options = Options {
            shell: options
                .program
                .map(|(program, args)| Shell::new(program, args)),
            working_directory: cwd,
            drain_on_exit: true,
            env,
        };
        let pty = tty::new(&pty_options, size.window_size(), 0)?;
        let master = Arc::new(pty.file().try_clone()?);

        let (sender, events) = mpsc::unbounded();
        let listener = Listener::new(sender.clone());
        let term = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &size,
            listener.clone(),
        )));
        let pty = ScanningPty::new(pty, sender);
        let event_loop = EventLoop::new(term.clone(), listener.clone(), pty, true, false)?;
        let notifier = Notifier(event_loop.channel());
        let io_thread = event_loop.spawn();

        // I/O スレッドは子プロセス終了時以外（I/O エラーや panic）では Exit を送らずに止まるため、
        // 終了を監視して必ず Exit を通知する。
        let watcher = thread::Builder::new()
            .name("PTY watcher".into())
            .spawn(move || {
                // join の戻り値（EventLoop と、ScanningPty が持つ Pty）を破棄すると Pty の Drop が子プロセスの
                // 終了を待つため、先に Exit を通知してから破棄する
                let stopped = io_thread.join();
                listener.send_event(Event::Exit);
                drop(stopped);
            });
        if let Err(err) = watcher {
            let _ = notifier.0.send(Msg::Shutdown);
            return Err(err);
        }

        Ok((
            Self {
                term,
                notifier,
                size,
                master,
            },
            events,
        ))
    }

    /// [`Terminal::spawn`] のチャネルに届いたイベントを処理する。PTY への応答が必要なもの
    /// （端末への問い合わせ）はここで書き戻し、ビューが反応すべきものだけを返す。
    pub fn handle_event(&self, event: PtyEvent, theme: &TerminalColors) -> Option<TerminalEvent> {
        let event = match event {
            PtyEvent::Term(event) => event,
            PtyEvent::Directory(path) => return Some(TerminalEvent::Directory(path)),
        };
        match event {
            Event::Wakeup => Some(TerminalEvent::Wakeup),
            Event::Title(title) => Some(TerminalEvent::Title(title)),
            Event::ResetTitle => Some(TerminalEvent::ResetTitle),
            Event::Exit => Some(TerminalEvent::Exit),
            Event::PtyWrite(text) => {
                self.reply(text.into_bytes());
                None
            }
            // fish などは起動時に色を問い合わせ、応答を待つので必ず返す
            Event::ColorRequest(index, format) => {
                let rgb = colors::index_to_rgb(index, self.term.lock().colors(), theme);
                if let Some(rgb) = rgb {
                    self.reply(format(rgb).into_bytes());
                }
                None
            }
            Event::TextAreaSizeRequest(format) => {
                self.reply(format(self.size.window_size()).into_bytes());
                None
            }
            // クリップボード連携・ベル・マウスカーソル形状は未対応
            Event::ClipboardStore(..)
            | Event::ClipboardLoad(..)
            | Event::Bell
            | Event::MouseCursorDirty
            | Event::CursorBlinkingChange
            | Event::ChildExit(_) => None,
        }
    }

    /// ユーザーの入力を PTY に書き込む。スクロールバックを見ていれば最下部に戻る。
    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        self.scroll(Scroll::Bottom);
        self.notifier.notify(bytes);
    }

    /// 端末への問い合わせに応答する（ユーザーの入力ではないのでスクロール位置は変えない）。
    fn reply(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        self.notifier.notify(bytes);
    }

    /// スクロールバックの表示位置を動かす。
    pub fn scroll(&self, scroll: Scroll) {
        self.term.lock().scroll_display(scroll);
    }

    /// 最下部から何行さかのぼって表示しているか。
    #[cfg(test)]
    pub fn display_offset(&self) -> usize {
        self.term.lock().grid().display_offset()
    }

    /// スクロールバックの行数（alternate screen では 0）。
    #[cfg(test)]
    pub fn history_size(&self) -> usize {
        self.term.lock().grid().history_size()
    }

    /// 表示位置を保つための今の状態。
    pub fn anchor(&self) -> Anchor {
        anchor_of(&self.term.lock())
    }

    /// 前回の状態 `base` から出力でスクロールバックが増えていれば、その分さかのぼって
    /// 表示位置を保つ（[`scroll_mode::lines_to_keep`]）。今の状態を返す。
    pub fn keep_position(&self, base: Anchor) -> Anchor {
        keep_position(&mut self.term.lock(), base)
    }

    /// [`Terminal::keep_position`] で表示位置を保ってから `scroll` で動かし、動かした後の状態を返す。
    /// 間に出力が割り込んで補正を取りこぼさないよう、1 回のロックの中で行う。
    pub fn scroll_keeping(&self, base: Anchor, scroll: Scroll) -> Anchor {
        let mut term = self.term.lock();
        keep_position(&mut term, base);
        term.scroll_display(scroll);
        anchor_of(&term)
    }

    /// 表示位置（最下部から何行さかのぼっているか）とスクロールバックの行数。
    pub fn position(&self) -> (usize, usize) {
        let term = self.term.lock();
        let grid = term.grid();
        (grid.display_offset(), grid.history_size())
    }

    /// ホイールを今どう扱うか。
    pub fn wheel_mode(&self) -> WheelMode {
        scroll::wheel_mode(*self.term.lock().mode())
    }

    /// グリッドと PTY のサイズを変更する。
    pub fn resize(&mut self, size: GridSize) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.notifier.on_resize(size.window_size());
        let mut term = self.term.lock();
        term.resize(size);
        // alacritty は列数が変わったときだけ選択を消すが、行数だけの変化でも消す
        term.selection = None;
    }

    /// プログラムがマウスを使っていれば、クリックの送り方。
    pub fn click_reporting(&self) -> Option<ClickReporting> {
        scroll::click_reporting(*self.term.lock().mode())
    }

    /// マウスのボタンを今どう扱うか（[`scroll::pointer_mode`]）。
    pub fn pointer_mode(&self, shift: bool, scroll_mode: bool) -> PointerMode {
        scroll::pointer_mode(*self.term.lock().mode(), shift, scroll_mode)
    }

    /// 表示中の `row` 行 `col` 列のセルから選択を始める（それまでの選択は捨てる）。
    /// スクロールバックを表示中なら、選択はスクロールバックの行から始まる。
    pub fn start_selection(&self, ty: SelectionType, col: usize, row: usize, side: Side) {
        let mut term = self.term.lock();
        let point = view_point(&term, col, row);
        term.selection = Some(Selection::new(ty, point, side));
    }

    /// 選択の終点を表示中の `row` 行 `col` 列のセルに動かす。選択が無ければ（出力やリサイズで
    /// 消えていれば）何もしない。
    pub fn update_selection(&self, col: usize, row: usize, side: Side) {
        let mut term = self.term.lock();
        let point = view_point(&term, col, row);
        if let Some(selection) = term.selection.as_mut() {
            selection.update(point, side);
        }
    }

    /// コピーする選択の文字列（[`selection::selection_text`]）。有効な選択が無ければ `None`。
    pub fn selection_text(&self) -> Option<String> {
        selection::selection_text(&self.term.lock())
    }

    pub fn size(&self) -> GridSize {
        self.size
    }

    /// DECCKM（アプリケーションカーソルキーモード）が有効か。
    pub fn app_cursor(&self) -> bool {
        self.term.lock().mode().contains(TermMode::APP_CURSOR)
    }

    /// alternate screen（less や vim の全画面表示）を使っているか。
    pub fn alt_screen(&self) -> bool {
        self.term.lock().mode().contains(TermMode::ALT_SCREEN)
    }

    pub fn snapshot(&self, colors: &TerminalColors) -> Snapshot {
        content::snapshot(&self.term.lock(), colors)
    }

    /// 表示・非表示に関わらないカーソル位置（IME の変換中文字列を置く場所）。画面全体を走査しない。
    pub fn cursor_position(&self) -> Option<Cursor> {
        content::cursor_position(&self.term.lock())
    }

    /// 画面の各行の文字列（行末の空白は除く）。スクロールバックを見ていても最下部の画面を返す。
    pub fn screen_lines(&self) -> Vec<String> {
        content::bottom_screen_lines(&self.term.lock())
    }

    /// PTY のフォアグラウンドで動いているプロセス。
    pub fn foreground_process(&self) -> Option<ProcessInfo> {
        process::foreground_process(&self.master)
    }

    /// フォアグラウンドのプロセスの作業ディレクトリを、呼ぶたびに読み直す関数。
    ///
    /// PTY の master は弱参照でしか持たない（`Terminal` を落とした後は `None` を返す）。master の
    /// 複製が残ると、最後の master が閉じたときのカーネルの hangup が起きず、PTY も残り続けるため。
    /// `kugutsu.pane` は Lua を呼び終えたら読み出しを外すが、念のため弱参照にしておく。
    pub fn cwd_reader(&self) -> impl Fn() -> Option<PathBuf> + use<> {
        let master = Arc::downgrade(&self.master);
        move || process::foreground_cwd(&*master.upgrade()?)
    }
}

fn keep_position(term: &mut Term<Listener>, base: Anchor) -> Anchor {
    let now = anchor_of(term);
    let lines = scroll_mode::lines_to_keep(base, now, term.grid().display_offset());
    if lines > 0 {
        term.scroll_display(Scroll::Delta(lines.try_into().unwrap_or(i32::MAX)));
    }
    now
}

/// 表示中の `row` 行 `col` 列のセルのグリッド上の位置（スクロールバックは負の行）。
fn view_point(term: &Term<Listener>, col: usize, row: usize) -> Point {
    let offset = term.grid().display_offset() as i32;
    let row = i32::try_from(row).unwrap_or(i32::MAX);
    Point::new(Line(row - offset), Column(col))
}

fn anchor_of(term: &Term<Listener>) -> Anchor {
    let grid = term.grid();
    Anchor {
        history: grid.history_size(),
        alt_screen: term.mode().contains(TermMode::ALT_SCREEN),
        rows: grid.screen_lines(),
        cols: grid.columns(),
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.notifier.0.send(Msg::Shutdown);
    }
}

/// 起動するプログラムの作業ディレクトリ（絶対パス）。相対パスは kugutsu の作業ディレクトリから
/// たどる。alacritty は起動したプロセスの中でディレクトリを変え、失敗しても無視する
/// （kugutsu のディレクトリのまま動く）ので、ディレクトリでなければ先にエラーにする。
fn working_directory(cwd: PathBuf) -> io::Result<PathBuf> {
    let cwd = if cwd.is_absolute() {
        cwd
    } else {
        std::env::current_dir()?.join(cwd)
    };
    if cwd.is_dir() {
        Ok(cwd)
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{}: no such directory", cwd.display()),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{self, Theme};
    use futures::channel::mpsc::TryRecvError;
    use std::time::{Duration, Instant};

    const SIZE: GridSize = GridSize {
        cols: 40,
        rows: 5,
        cell_width: 8.0,
        cell_height: 16.0,
    };

    fn sh(script: &str) -> SpawnOptions {
        SpawnOptions {
            program: Some(("sh".into(), vec!["-c".into(), script.into()])),
            ..SpawnOptions::default()
        }
    }

    /// 次のイベントを待つ。チャネルが閉じたか期限切れなら panic。
    fn next_event(events: &mut UnboundedReceiver<PtyEvent>, deadline: Instant) -> PtyEvent {
        loop {
            match events.try_recv() {
                Ok(event) => return event,
                Err(TryRecvError::Closed) => panic!("event channel closed"),
                Err(TryRecvError::Empty) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(TryRecvError::Empty) => panic!("timed out waiting for terminal event"),
            }
        }
    }

    fn dark() -> TerminalColors {
        Theme::default().terminal
    }

    fn run_until_exit(
        terminal: &Terminal,
        events: &mut UnboundedReceiver<PtyEvent>,
    ) -> Vec<TerminalEvent> {
        run_until_exit_with(terminal, events, &dark())
    }

    /// ビューと同じように `handle_event` でイベントを処理し、`Exit` まで進める。
    fn run_until_exit_with(
        terminal: &Terminal,
        events: &mut UnboundedReceiver<PtyEvent>,
        colors: &TerminalColors,
    ) -> Vec<TerminalEvent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut handled = Vec::new();
        loop {
            if let Some(event) = terminal.handle_event(next_event(events, deadline), colors) {
                let exit = event == TerminalEvent::Exit;
                handled.push(event);
                if exit {
                    return handled;
                }
            }
        }
    }

    /// テスト用の空のディレクトリ（実パス。macOS の `/var` → `/private/var` を解決しておく）。
    fn fresh_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kugutsu-term-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    #[test]
    fn cwd_sets_the_working_directory() {
        let dir = fresh_dir("cwd");
        let options = SpawnOptions {
            cwd: Some(dir.clone()),
            ..sh("pwd -P; printf \"pwd=$PWD\"")
        };
        // 一時ディレクトリのパスは長い（macOS では 80 文字ほど）ので、折り返さない幅にする
        let size = GridSize { cols: 300, ..SIZE };
        let (terminal, mut events) = Terminal::spawn(options, size).unwrap();
        run_until_exit(&terminal, &mut events);
        let text = screen_text(&terminal);
        let dir = dir.to_string_lossy();
        assert!(text.contains(&format!("{dir} ")), "{text}");
        assert!(text.contains(&format!("pwd={dir}")), "{text}");
    }

    #[test]
    fn relative_cwd_starts_from_the_current_directory() {
        let options = SpawnOptions {
            cwd: Some(PathBuf::from("src")),
            ..sh("pwd -P; printf \"pwd=$PWD\"")
        };
        let size = GridSize { cols: 300, ..SIZE };
        let (terminal, mut events) = Terminal::spawn(options, size).unwrap();
        run_until_exit(&terminal, &mut events);
        let expected = std::env::current_dir().unwrap().join("src");
        let text = screen_text(&terminal);
        let real = std::fs::canonicalize(&expected).unwrap();
        assert!(text.contains(&format!("{} ", real.display())), "{text}");
        assert!(
            text.contains(&format!("pwd={}", expected.display())),
            "{text}"
        );
    }

    /// macOS のファイルシステム（APFS）は UTF-8 でない名前を作れないので Linux だけ。
    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_cwd_sets_the_working_directory() {
        use std::os::unix::ffi::OsStrExt;

        let dir = fresh_dir("non-utf8").join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        std::fs::create_dir_all(&dir).unwrap();
        let options = SpawnOptions {
            cwd: Some(dir.clone()),
            // シェルが `$PWD` を実際のディレクトリに直していなければ、すぐに終わって読めなくなる
            ..sh("[ \"$PWD\" -ef . ] && exec sleep 30")
        };
        let (terminal, _events) = Terminal::spawn(options, SIZE).unwrap();
        wait_for_sleep(&terminal);
        assert_eq!(terminal.cwd_reader()(), Some(dir));
    }

    #[test]
    fn missing_cwd_is_an_error() {
        let dir = fresh_dir("missing-cwd");
        let file = dir.join("file");
        std::fs::write(&file, "").unwrap();
        for cwd in [dir.join("nope"), file] {
            let options = SpawnOptions {
                cwd: Some(cwd.clone()),
                ..sh("true")
            };
            let err = Terminal::spawn(options, SIZE).err().expect("spawn fails");
            assert_eq!(err.kind(), io::ErrorKind::NotFound, "{}", cwd.display());
        }
    }

    fn screen_text(terminal: &Terminal) -> String {
        terminal
            .snapshot(&dark())
            .rows
            .iter()
            .map(|r| r.text())
            .collect()
    }

    #[test]
    fn renders_program_output() {
        let (terminal, mut events) = Terminal::spawn(sh("printf hello"), SIZE).unwrap();
        run_until_exit(&terminal, &mut events);
        assert!(
            terminal.snapshot(&dark()).rows[0]
                .text()
                .starts_with("hello")
        );
    }

    #[test]
    fn forwards_input_to_program() {
        let (terminal, mut events) =
            Terminal::spawn(sh("read line; printf \"got:$line\""), SIZE).unwrap();
        terminal.write(b"abc\r".as_slice());
        run_until_exit(&terminal, &mut events);
        let text = screen_text(&terminal);
        assert!(text.contains("got:abc"), "{text:?}");
    }

    #[test]
    fn resize_updates_grid_and_pty() {
        let (mut terminal, mut events) = Terminal::spawn(sh("read _; stty size"), SIZE).unwrap();
        let bigger = GridSize {
            cols: 50,
            rows: 7,
            ..SIZE
        };
        terminal.resize(bigger);
        assert_eq!(terminal.size(), bigger);
        terminal.write(b"\r".as_slice());
        run_until_exit(&terminal, &mut events);
        assert_eq!(terminal.snapshot(&dark()).rows.len(), 7);
        let text = screen_text(&terminal);
        assert!(text.contains("7 50"), "{text:?}");
    }

    #[test]
    fn reports_title_changes() {
        let (terminal, mut events) =
            Terminal::spawn(sh("printf '\\033]2;hello\\007'"), SIZE).unwrap();
        let handled = run_until_exit(&terminal, &mut events);
        assert!(handled.contains(&TerminalEvent::Title("hello".into())));
    }

    #[test]
    fn reports_osc7_directories() {
        let (terminal, mut events) =
            Terminal::spawn(sh("printf '\\033]7;file://host/tmp/a%%20b\\007'"), SIZE).unwrap();
        let handled = run_until_exit(&terminal, &mut events);
        assert!(
            handled.contains(&TerminalEvent::Directory("/tmp/a b".into())),
            "{handled:?}"
        );
    }

    /// 2 回の read に分かれることは保証できない（分かれ方によらないことは
    /// `osc7::tests::scanner_keeps_its_state_across_chunks` が確かめる）。本物の PTY でも
    /// 途中で間が空いた OSC 7 を拾えることを確かめる。
    #[test]
    fn reports_osc7_written_in_two_parts() {
        let (terminal, mut events) = Terminal::spawn(
            sh("printf '\\033]7;file://h/tm'; sleep 0.1; printf 'p/x\\007'"),
            SIZE,
        )
        .unwrap();
        let handled = run_until_exit(&terminal, &mut events);
        assert!(
            handled.contains(&TerminalEvent::Directory("/tmp/x".into())),
            "{handled:?}"
        );
    }

    #[test]
    fn osc7_does_not_change_the_screen() {
        let (terminal, mut events) =
            Terminal::spawn(sh("printf 'before\\033]7;file:///x\\007after'"), SIZE).unwrap();
        run_until_exit(&terminal, &mut events);
        let text = screen_text(&terminal);
        assert!(text.starts_with("beforeafter"), "{text:?}");
    }

    #[test]
    fn answers_color_queries_with_current_palette() {
        // 背景色を OSC 11 で変更してから問い合わせ、返ってきた応答（24 バイト）を表示させる
        let script = "stty raw -echo; \
            printf '\\033]11;#ffffff\\007\\033]11;?\\007'; \
            reply=$(dd bs=1 count=24 2>/dev/null); \
            printf 'got:%s' \"$reply\" | tr -d '\\033\\007'";
        let (terminal, mut events) = Terminal::spawn(sh(script), SIZE).unwrap();
        run_until_exit(&terminal, &mut events);
        let text = screen_text(&terminal);
        assert!(text.contains("got:]11;rgb:ffff/ffff/ffff"), "{text:?}");
    }

    #[test]
    fn answers_color_queries_with_theme_colors() {
        let script = "stty raw -echo; \
            printf '\\033]11;?\\007'; \
            reply=$(dd bs=1 count=24 2>/dev/null); \
            printf 'got:%s' \"$reply\" | tr -d '\\033\\007'";
        let light = theme::builtin("kugutsu-light").unwrap().terminal.clone();
        let (terminal, mut events) = Terminal::spawn(sh(script), SIZE).unwrap();
        run_until_exit_with(&terminal, &mut events, &light);
        let text: String = terminal
            .snapshot(&light)
            .rows
            .iter()
            .map(|r| r.text())
            .collect();
        assert!(text.contains("got:]11;rgb:fafa/fafa/fafa"), "{text:?}");
    }

    #[test]
    fn tracks_app_cursor_mode() {
        let (terminal, mut events) = Terminal::spawn(sh("printf '\\033[?1h'"), SIZE).unwrap();
        run_until_exit(&terminal, &mut events);
        assert!(terminal.app_cursor());
    }

    #[test]
    fn tracks_alt_screen() {
        let (terminal, mut events) = Terminal::spawn(sh("printf '\\033[?1049h'"), SIZE).unwrap();
        assert!(!terminal.alt_screen());
        run_until_exit(&terminal, &mut events);
        assert!(terminal.alt_screen());
    }

    #[test]
    fn screen_lines_trim_trailing_spaces() {
        let (terminal, mut events) = Terminal::spawn(sh("printf 'ab\\ncd'"), SIZE).unwrap();
        run_until_exit(&terminal, &mut events);
        let lines = terminal.screen_lines();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "ab");
        assert_eq!(lines[1], "cd");
        assert_eq!(lines[2], "");
    }

    /// 5 行の画面に 1〜20 を出力して終了するターミナル。
    fn terminal_with_scrollback() -> Terminal {
        let (terminal, mut events) = Terminal::spawn(sh("seq 1 20"), SIZE).unwrap();
        run_until_exit(&terminal, &mut events);
        terminal
    }

    #[test]
    fn scrolls_through_scrollback() {
        let terminal = terminal_with_scrollback();
        assert_eq!(terminal.display_offset(), 0);
        terminal.scroll(Scroll::Delta(10));
        assert_eq!(terminal.display_offset(), 10);
        assert!(screen_text(&terminal).contains("10"));
        assert!(!screen_text(&terminal).contains("20"));
        terminal.scroll(Scroll::Bottom);
        assert_eq!(terminal.display_offset(), 0);
    }

    #[test]
    fn anchor_describes_scrollback_and_screen() {
        let terminal = terminal_with_scrollback();
        // 1〜20 と最後の空行の 21 行のうち、画面の 5 行を除いた分
        assert_eq!(
            terminal.anchor(),
            Anchor {
                history: 16,
                alt_screen: false,
                rows: 5,
                cols: 40,
            }
        );
        assert_eq!(terminal.history_size(), 16);
    }

    #[test]
    fn keep_position_scrolls_back_by_new_history_at_the_bottom() {
        let terminal = terminal_with_scrollback();
        let now = terminal.anchor();
        let base = Anchor { history: 10, ..now };
        assert_eq!(terminal.keep_position(base), now);
        assert_eq!(terminal.display_offset(), 6);
        // 基準が今と同じなら動かさない
        assert_eq!(terminal.keep_position(now), now);
        assert_eq!(terminal.display_offset(), 6);
    }

    #[test]
    fn scroll_keeping_corrects_before_scrolling() {
        let terminal = terminal_with_scrollback();
        let now = terminal.anchor();
        let base = Anchor { history: 10, ..now };
        // まだ補っていない 6 行の分をさかのぼってから、さらに 2 行上へ
        assert_eq!(terminal.scroll_keeping(base, Scroll::Delta(2)), now);
        assert_eq!(terminal.display_offset(), 8);
        assert_eq!(terminal.position(), (8, 16));
    }

    #[test]
    fn screen_lines_show_bottom_while_scrolled() {
        let terminal = terminal_with_scrollback();
        let bottom = terminal.screen_lines();
        terminal.scroll(Scroll::PageUp);
        assert_eq!(terminal.screen_lines(), bottom);
    }

    #[test]
    fn writing_input_returns_to_bottom() {
        let terminal = terminal_with_scrollback();
        terminal.scroll(Scroll::Delta(3));
        terminal.write(b"x".as_slice());
        assert_eq!(terminal.display_offset(), 0);
    }

    #[test]
    fn answering_queries_keeps_scroll_position() {
        let terminal = terminal_with_scrollback();
        terminal.scroll(Scroll::Delta(3));
        terminal.handle_event(PtyEvent::Term(Event::PtyWrite("\x1b[0n".into())), &dark());
        assert_eq!(terminal.display_offset(), 3);
    }

    #[test]
    fn wheel_mode_follows_terminal_modes() {
        let (terminal, mut events) =
            Terminal::spawn(sh("printf '\\033[?1000h\\033[?1006h'"), SIZE).unwrap();
        run_until_exit(&terminal, &mut events);
        assert_eq!(terminal.wheel_mode(), WheelMode::Report { sgr: true });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn reports_foreground_process() {
        // macOS はプロセス名に symlink を解決した後の名前を使う。Nix の coreutils の `sleep` は
        // `coreutils` への symlink なので、symlink ではない `/bin/sleep` を使う（NixOS には無い）
        let sleep = if cfg!(target_os = "macos") {
            "/bin/sleep"
        } else {
            "sleep"
        };
        let (terminal, _events) = Terminal::spawn(sh(&format!("exec {sleep} 5")), SIZE).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last = None;
        loop {
            let process = terminal.foreground_process();
            if let Some(process) = process.clone().filter(|p| p.comm == "sleep") {
                assert_eq!(process.argv, [sleep, "5"]);
                break;
            }
            last = process.or(last);
            assert!(
                Instant::now() < deadline,
                "sleep never became foreground (last seen: {last:?})"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `reader` が `expected` を返すまで待つ。期限までに返さなければ panic。
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn wait_for_cwd(reader: impl Fn() -> Option<PathBuf>, expected: &std::path::Path) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last = None;
        loop {
            let cwd = reader();
            if cwd.as_deref() == Some(expected) {
                return;
            }
            last = cwd.or(last);
            assert!(
                Instant::now() < deadline,
                "cwd never became {expected:?} (last seen: {last:?})"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// シェルが `exec sleep` し終えるまで待つ。
    #[cfg(target_os = "linux")]
    fn wait_for_sleep(terminal: &Terminal) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while terminal
            .foreground_process()
            .is_none_or(|process| process.comm != "sleep")
        {
            assert!(Instant::now() < deadline, "sleep never became foreground");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn reports_foreground_cwd() {
        let dir = fresh_dir("foreground-cwd");
        let options = SpawnOptions {
            cwd: Some(dir.clone()),
            ..sh("exec sleep 30")
        };
        let (terminal, _events) = Terminal::spawn(options, SIZE).unwrap();
        wait_for_cwd(terminal.cwd_reader(), &dir);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn foreground_cwd_follows_the_foreground_job() {
        // ジョブ制御で、シェルは `shell` に残したまま、別のプロセスグループの子だけを `job` に移す。
        // 前面のプロセスグループではなく PTY の子（シェル）を読むと `shell` になる
        let shell = fresh_dir("job-shell");
        let job = fresh_dir("job-child");
        let options = SpawnOptions {
            cwd: Some(shell),
            ..sh(&format!(
                "set -m; (cd '{}' && exec sleep 30); :",
                job.display()
            ))
        };
        let (terminal, _events) = Terminal::spawn(options, SIZE).unwrap();
        wait_for_cwd(terminal.cwd_reader(), &job);
    }

    /// macOS の `proc_pidinfo` が消えたディレクトリで何を返すかは保証しないので Linux だけ。
    #[cfg(target_os = "linux")]
    #[test]
    fn foreground_cwd_of_a_removed_directory_is_none() {
        let dir = fresh_dir("removed");
        let options = sh(&format!(
            "cd '{0}' && rmdir '{0}' && exec sleep 30",
            dir.display()
        ));
        let (terminal, _events) = Terminal::spawn(options, SIZE).unwrap();
        wait_for_sleep(&terminal);
        assert_eq!(terminal.cwd_reader()(), None);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn cwd_reader_does_not_keep_the_terminal_alive() {
        // 子は SIGHUP を無視して、ターミナルを落とした後も同じディレクトリで動き続ける
        // （watcher スレッドは子が終わるまで待つので、sleep は短くしておく）
        let dir = fresh_dir("reader-after-drop");
        let options = SpawnOptions {
            cwd: Some(dir.clone()),
            ..sh("trap '' HUP; exec sleep 8")
        };
        let (terminal, _events) = Terminal::spawn(options, SIZE).unwrap();
        let reader = terminal.cwd_reader();
        wait_for_cwd(&reader, &dir);
        drop(terminal);
        assert_eq!(reader(), None);
    }

    #[test]
    fn dropping_terminal_reports_exit() {
        let (terminal, mut events) = Terminal::spawn(sh("sleep 10"), SIZE).unwrap();
        drop(terminal);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(
            next_event(&mut events, deadline),
            PtyEvent::Term(Event::Exit)
        ) {}
    }

    #[test]
    fn reports_exit_without_waiting_for_child_that_ignores_sighup() {
        // 子が SIGHUP を無視すると Pty の Drop（SIGHUP → wait）がブロックするが、Exit はその前に届くべき
        let (terminal, mut events) =
            Terminal::spawn(sh("trap '' HUP; echo ready; sleep 8"), SIZE).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        // trap が設定されるまで待つ
        while !terminal.snapshot(&dark()).rows[0]
            .text()
            .starts_with("ready")
        {
            terminal.handle_event(next_event(&mut events, deadline), &dark());
        }
        drop(terminal);
        while !matches!(
            next_event(&mut events, deadline),
            PtyEvent::Term(Event::Exit)
        ) {}
    }

    mod selection {
        use super::*;

        /// 1 から 20 までを 1 行ずつ出力して終わったターミナル（5 行の画面には 17 から 20 と、最後の改行の後の空行が残る）。
        fn numbers() -> Terminal {
            let (terminal, mut events) = Terminal::spawn(sh("seq 1 20"), SIZE).unwrap();
            run_until_exit(&terminal, &mut events);
            terminal
        }

        #[test]
        fn selection_uses_rows_of_the_view() {
            let terminal = numbers();
            // 最下部を見ていれば 2 行目は 18
            terminal.start_selection(SelectionType::Simple, 0, 1, Side::Left);
            terminal.update_selection(1, 1, Side::Right);
            assert_eq!(terminal.selection_text().as_deref(), Some("18"));
        }

        #[test]
        fn selection_started_in_the_scrollback() {
            let terminal = numbers();
            // 3 行さかのぼると画面の先頭は 14
            terminal.scroll(Scroll::Delta(3));
            terminal.start_selection(SelectionType::Simple, 0, 0, Side::Left);
            terminal.update_selection(1, 1, Side::Right);
            assert_eq!(terminal.selection_text().as_deref(), Some("14\n15"));
            // 選択を伸ばす前に最下部へ戻っても、始点はスクロールバックの 14 のまま
            terminal.scroll(Scroll::Bottom);
            terminal.update_selection(1, 0, Side::Right);
            assert_eq!(terminal.selection_text().as_deref(), Some("14\n15\n16\n17"));
        }

        #[test]
        fn line_selection_and_update_without_selection() {
            let terminal = numbers();
            // 選択が無ければ何もしない
            terminal.update_selection(1, 1, Side::Right);
            assert_eq!(terminal.selection_text(), None);
            terminal.start_selection(SelectionType::Lines, 0, 0, Side::Left);
            assert_eq!(terminal.selection_text().as_deref(), Some("17\n"));
        }

        #[test]
        fn resizing_clears_the_selection() {
            let mut terminal = numbers();
            terminal.start_selection(SelectionType::Lines, 0, 0, Side::Left);
            // alacritty は行数だけの変化では選択を残すが、ここでは消す
            terminal.resize(GridSize { rows: 6, ..SIZE });
            assert_eq!(terminal.selection_text(), None);
        }

        #[test]
        fn pointer_mode_follows_the_program() {
            let script = "printf '\\033[?1002h\\033[?1006h'";
            let (terminal, mut events) = Terminal::spawn(sh(script), SIZE).unwrap();
            run_until_exit(&terminal, &mut events);
            let reporting = scroll::ClickReporting {
                sgr: true,
                drag: true,
            };
            assert_eq!(terminal.click_reporting(), Some(reporting));
            assert_eq!(
                terminal.pointer_mode(false, false),
                scroll::PointerMode::Report(reporting)
            );
            assert_eq!(
                terminal.pointer_mode(true, false),
                scroll::PointerMode::Select
            );
        }
    }
}
