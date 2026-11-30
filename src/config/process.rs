//! `kugutsu.process.spawn(cmd, opts)`。長く動くプロセスを起動し、stdin へ書き、
//! stdout / stderr を 1 行ずつ Lua の関数に渡す。
//!
//! Lua から呼ばれたときは検証して [`Processes`]（Lua の app data）に積むだけで、ビューが
//! [`take_starts`] で取り出して [`ProcessStart::run`] をバックグラウンドで動かし、
//! 届いた [`ProcessEvent`] ごとにメインスレッドで [`dispatch`] を呼ぶ。

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use mlua::{Function, Lua, Table, Value};
use smol::channel::{Receiver, Sender};
use smol::future;
use smol::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use smol::process::ChildStdin;

use super::lua_type_name;
use super::system::{self, KillGroup, drain, unread_bytes};

/// `kugutsu.process.spawn` で起動したプロセスの番号。
pub type ProcessId = u64;

/// プロセスから届くもの。`Exit` は最後に 1 回だけ届く。
#[derive(Debug, Clone, PartialEq)]
pub enum ProcessEvent {
    /// stdout の 1 行（改行は含まない）。
    Stdout(Vec<u8>),
    /// stderr の 1 行（改行は含まない）。
    Stderr(Vec<u8>),
    /// 終了コード。起動できなかったときやシグナルで終わったときは `None`。
    Exit(Option<i32>),
}

/// stdin への操作。
#[derive(Debug, Clone, PartialEq)]
pub enum StdinCommand {
    Write(Vec<u8>),
    Close,
}

/// まだ起動していないプロセス。
pub struct ProcessStart {
    pub id: ProcessId,
    /// プログラムと引数。shell は通さず、プログラムは `PATH` から探す。
    pub argv: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    /// 起動する前に頼まれた操作もたまり、起動してから順に行う。
    stdin: Receiver<StdinCommand>,
    kill: Receiver<()>,
}

/// Lua state の app data に置く、`kugutsu.process.spawn` で起動したプロセス。
#[derive(Default)]
struct Processes {
    next_id: ProcessId,
    /// まだ `Exit` が届いていないプロセス。
    active: HashMap<ProcessId, Handle>,
    /// まだビューに渡していない、起動するプロセス。
    starts: Vec<ProcessStart>,
}

/// Lua 側から見たプロセス。
struct Handle {
    /// mlua の値は Lua を弱参照で持つので、app data に置いても循環参照にならない。
    on_stdout: Option<Function>,
    on_stderr: Option<Function>,
    on_exit: Option<Function>,
    stdin: Sender<StdinCommand>,
    kill: Sender<()>,
}

/// PRELUDE に渡す `spawn` / `write` / `close_stdin` / `kill`。
/// `home` は `cwd` の先頭の `~` を置き換えるディレクトリ。
pub(super) fn functions(lua: &Lua, home: Option<PathBuf>) -> mlua::Result<Table> {
    lua.set_app_data(Processes::default());
    let spawn = lua.create_function(move |lua, (cmd, opts): (Value, Value)| {
        let spawned = parse(&cmd, &opts, home.as_deref())
            .map(|(start, handle)| register(lua, start, handle))
            .map_err(|reason| format!("kugutsu.process.spawn: {reason}"));
        Ok(match spawned {
            Ok(id) => (Some(id), None),
            Err(err) => (None, Some(err)),
        })
    })?;
    let write = lua.create_function(|lua, (id, text): (ProcessId, Value)| {
        let Value::String(text) = text else {
            return Ok(Some(format!(
                "kugutsu.process: write: expected string, got {}",
                lua_type_name(&text)
            )));
        };
        send_stdin(lua, id, StdinCommand::Write(text.as_bytes().to_vec()));
        Ok(None)
    })?;
    let close_stdin = lua.create_function(|lua, id: ProcessId| {
        send_stdin(lua, id, StdinCommand::Close);
        Ok(())
    })?;
    let kill = lua.create_function(|lua, id: ProcessId| {
        if let Some(processes) = lua.app_data_ref::<Processes>()
            && let Some(handle) = processes.active.get(&id)
        {
            // 2 回目以降はもう頼んであるので捨ててよい
            let _ = handle.kill.try_send(());
        }
        Ok(())
    })?;
    let functions = lua.create_table()?;
    functions.set("spawn", spawn)?;
    functions.set("write", write)?;
    functions.set("close_stdin", close_stdin)?;
    functions.set("kill", kill)?;
    Ok(functions)
}

/// 終わっていないプロセスの stdin への操作を積む。終わったプロセスなら何もしない。
fn send_stdin(lua: &Lua, id: ProcessId, command: StdinCommand) {
    if let Some(processes) = lua.app_data_ref::<Processes>()
        && let Some(handle) = processes.active.get(&id)
    {
        let _ = handle.stdin.try_send(command);
    }
}

/// `kugutsu.process.spawn(cmd, opts)` の引数を検証する。番号はまだ振らない。
fn parse(cmd: &Value, opts: &Value, home: Option<&Path>) -> Result<(ProcessStart, Handle), String> {
    let argv = system::argv(cmd)?;
    let (mut cwd, mut on_stdout, mut on_stderr, mut on_exit) = (None, None, None, None);
    match opts {
        Value::Nil => {}
        Value::Table(table) => {
            for pair in table.clone().pairs::<Value, Value>() {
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
                    ("cwd", Value::String(dir)) => {
                        let dir = PathBuf::from(OsString::from_vec(dir.as_bytes().to_vec()));
                        cwd = Some(expand_home(dir, home));
                    }
                    ("cwd", other) => {
                        return Err(format!(
                            "{path}: expected string, got {}",
                            lua_type_name(&other)
                        ));
                    }
                    ("on_stdout" | "on_stderr" | "on_exit", Value::Function(function)) => {
                        let slot = match name.as_str() {
                            "on_stdout" => &mut on_stdout,
                            "on_stderr" => &mut on_stderr,
                            _ => &mut on_exit,
                        };
                        *slot = Some(function);
                    }
                    ("on_stdout" | "on_stderr" | "on_exit", other) => {
                        return Err(format!(
                            "{path}: expected function, got {}",
                            lua_type_name(&other)
                        ));
                    }
                    _ => return Err(format!("opts: unknown key '{name}'")),
                }
            }
        }
        other => {
            return Err(format!(
                "opts: expected table, got {}",
                lua_type_name(other)
            ));
        }
    }
    let (stdin_tx, stdin) = smol::channel::unbounded();
    let (kill_tx, kill) = smol::channel::bounded(1);
    let start = ProcessStart {
        id: 0,
        argv,
        cwd,
        stdin,
        kill,
    };
    let handle = Handle {
        on_stdout,
        on_stderr,
        on_exit,
        stdin: stdin_tx,
        kill: kill_tx,
    };
    Ok((start, handle))
}

/// 番号を振って、起動を待つプロセスとして積む。
fn register(lua: &Lua, mut start: ProcessStart, handle: Handle) -> ProcessId {
    let mut processes = lua
        .app_data_mut::<Processes>()
        .expect("processes are set up with the functions");
    let id = processes.next_id;
    processes.next_id += 1;
    start.id = id;
    processes.active.insert(id, handle);
    processes.starts.push(start);
    id
}

/// 先頭の `~` を `home` に置き換える。`home` が分からなければそのまま。
pub(super) fn expand_home(dir: PathBuf, home: Option<&Path>) -> PathBuf {
    match (dir.strip_prefix("~"), home) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => dir,
    }
}

/// 前に呼んでから `kugutsu.process.spawn` で頼まれたプロセスを取り出す。起動するのは呼んだ側。
pub fn take_starts(lua: &Lua) -> Vec<ProcessStart> {
    lua.app_data_mut::<Processes>()
        .map(|mut processes| std::mem::take(&mut processes.starts))
        .unwrap_or_default()
}

/// プロセス `id` から届いたものを Lua の関数に渡す。`Exit` の後に届いたものは捨てる。
pub fn dispatch(lua: &Lua, id: ProcessId, event: ProcessEvent) -> mlua::Result<()> {
    let callback = {
        let Some(mut processes) = lua.app_data_mut::<Processes>() else {
            return Ok(());
        };
        let callback = match &event {
            ProcessEvent::Exit(_) => processes
                .active
                .remove(&id)
                .and_then(|handle| handle.on_exit),
            ProcessEvent::Stdout(_) => processes
                .active
                .get(&id)
                .and_then(|handle| handle.on_stdout.clone()),
            ProcessEvent::Stderr(_) => processes
                .active
                .get(&id)
                .and_then(|handle| handle.on_stderr.clone()),
        };
        let Some(callback) = callback else {
            return Ok(());
        };
        callback
    };
    // 関数の中でプロセスを起動したり書いたりできるよう、app data の借用を外してから呼ぶ
    match event {
        ProcessEvent::Stdout(line) | ProcessEvent::Stderr(line) => {
            // UTF-8 でない行もバイト列のまま渡す
            callback.call(lua.create_string(line)?)
        }
        ProcessEvent::Exit(code) => callback.call(code),
    }
}

impl ProcessStart {
    /// テスト用。起動する前に頼まれた stdin への操作と、kill を頼まれたか。
    #[cfg(test)]
    pub fn pending_input(&self) -> (Vec<StdinCommand>, bool) {
        let commands = std::iter::from_fn(|| self.stdin.try_recv().ok()).collect();
        (commands, self.kill.try_recv().is_ok())
    }

    /// プロセスを起動して終わるまで動かし、出力と終了を `events` に送る。
    /// future を落とすと、プロセスが起動したプロセスも含めて kill する。
    pub async fn run(self, events: Sender<ProcessEvent>) {
        let (program, args) = self
            .argv
            .split_first()
            .expect("argv is checked to be non-empty");
        let mut command = std::process::Command::new(program);
        // 子プロセスもまとめて kill できるよう、新しいプロセスグループで動かす
        command.args(args).process_group(0);
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        let spawned = smol::process::Command::from(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(err) => {
                let program = program.to_string_lossy();
                // cwd が無くても同じ ENOENT になるので、どちらが原因か分かるようにする
                let reason = match &self.cwd {
                    Some(cwd) if !cwd.is_dir() => {
                        format!("{program}: cwd {}: {err}", cwd.display())
                    }
                    _ => format!("{program}: {err}"),
                };
                let _ = events.send(ProcessEvent::Stderr(reason.into_bytes())).await;
                let _ = events.send(ProcessEvent::Exit(None)).await;
                return;
            }
        };
        let pid = child.id() as libc::pid_t;
        let mut group = KillGroup(Some(pid));
        let stdin = child.stdin.take();
        let mut stdout_pipe = child.stdout.take().expect("stdout is piped");
        let mut stderr_pipe = child.stderr.take().expect("stderr is piped");
        let mut stdout = Lines::new(ProcessEvent::Stdout);
        let mut stderr = Lines::new(ProcessEvent::Stderr);
        let status = {
            let reading = async {
                future::zip(
                    stdout.read(&mut stdout_pipe, &events),
                    stderr.read(&mut stderr_pipe, &events),
                )
                .await;
                future::pending().await
            };
            let writing = async {
                write_stdin(stdin, &self.stdin).await;
                future::pending().await
            };
            let killing = async {
                // 受け取ったのは終了を待つ（回収する）前なので、番号は使い回されていない
                if self.kill.recv().await.is_ok() {
                    unsafe {
                        libc::kill(-pid, libc::SIGKILL);
                    }
                }
                future::pending().await
            };
            future::or(
                child.status(),
                future::or(reading, future::or(writing, killing)),
            )
            .await
        };
        // 回収したリーダーの番号は使い回されうるので、もうグループに kill を送ってはいけない
        group.0 = None;
        // 終わった時点で残っていた分だけ読む。それより後に書かれた分はバックグラウンドのプロセスのもの
        let (stdout_left, stderr_left) = (unread_bytes(&stdout_pipe), unread_bytes(&stderr_pipe));
        stdout.finish(&mut stdout_pipe, stdout_left, &events).await;
        stderr.finish(&mut stderr_pipe, stderr_left, &events).await;
        let code = status.ok().and_then(|status| status.code());
        let _ = events.send(ProcessEvent::Exit(code)).await;
    }
}

/// stdin への操作を順に行う。閉じた後や、プロセスが読まなくなった後の書き込みは捨てる。
async fn write_stdin(mut stdin: Option<ChildStdin>, commands: &Receiver<StdinCommand>) {
    while let Ok(command) = commands.recv().await {
        match command {
            StdinCommand::Write(bytes) => {
                if let Some(pipe) = &mut stdin
                    && (pipe.write_all(&bytes).await.is_err() || pipe.flush().await.is_err())
                {
                    stdin = None;
                }
            }
            StdinCommand::Close => stdin = None,
        }
    }
}

/// パイプから読んだバイト列を行に分けて送る。
struct Lines {
    kind: fn(Vec<u8>) -> ProcessEvent,
    /// まだ改行が来ていない行。
    pending: Vec<u8>,
    /// できたが、まだ送っていない行。
    ready: VecDeque<Vec<u8>>,
}

impl Lines {
    fn new(kind: fn(Vec<u8>) -> ProcessEvent) -> Self {
        Self {
            kind,
            pending: Vec::new(),
            ready: VecDeque::new(),
        }
    }

    /// `pipe` を EOF まで読み、行ができるたびに送る。読むたびに制御を返し、
    /// データが途切れない出力でもほかのタスク（終了の確認や取り消し）を止めない。
    /// プロセスが終わると途中で落とされるが、読んだ分は `self` に残り、[`Self::finish`] で送る。
    async fn read(&mut self, pipe: &mut (impl AsyncRead + Unpin), events: &Sender<ProcessEvent>) {
        let mut chunk = vec![0; 64 * 1024];
        while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
            self.push(&chunk[..n]);
            if !self.flush(events).await {
                break;
            }
            future::yield_now().await;
        }
    }

    /// `bytes` を足して行に分ける。
    fn push(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while let Some(newline) = rest.iter().position(|&byte| byte == b'\n') {
            self.pending.extend_from_slice(&rest[..newline]);
            rest = &rest[newline + 1..];
            self.ready.push_back(std::mem::take(&mut self.pending));
        }
        self.pending.extend_from_slice(rest);
    }

    /// できた行を順に送る。受け手がいなくなったら `false`。
    async fn flush(&mut self, events: &Sender<ProcessEvent>) -> bool {
        while let Some(line) = self.ready.front() {
            // 送るのを待っている間に落とされても行が残るよう、送り終えてから取り除く
            if events.send((self.kind)(line.clone())).await.is_err() {
                return false;
            }
            self.ready.pop_front();
        }
        true
    }

    /// プロセスが終わった時点で残っていた `limit` バイトを読み、送っていない行と、
    /// 改行の無い残りも 1 行として送る。
    async fn finish(
        &mut self,
        pipe: &mut (impl AsyncRead + Unpin),
        limit: usize,
        events: &Sender<ProcessEvent>,
    ) {
        let mut rest = Vec::new();
        drain(pipe, &mut rest, limit).await;
        self.push(&rest);
        if !self.pending.is_empty() {
            self.ready.push_back(std::mem::take(&mut self.pending));
        }
        self.flush(events).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// テストから操作する、起動前のプロセス。
    struct Control {
        stdin: Sender<StdinCommand>,
        kill: Sender<()>,
    }

    fn start(argv: Vec<OsString>, cwd: Option<PathBuf>) -> (ProcessStart, Control) {
        let (stdin_tx, stdin) = smol::channel::unbounded();
        let (kill_tx, kill) = smol::channel::bounded(1);
        let start = ProcessStart {
            id: 0,
            argv,
            cwd,
            stdin,
            kill,
        };
        (
            start,
            Control {
                stdin: stdin_tx,
                kill: kill_tx,
            },
        )
    }

    fn args(argv: &[&str]) -> Vec<OsString> {
        argv.iter().map(OsString::from).collect()
    }

    /// 別のスレッドで動かし、届いたものを `Exit` まで集める。10 秒で諦める。
    fn events_of(start: ProcessStart) -> Vec<ProcessEvent> {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (tx, rx) = smol::channel::bounded(16);
            smol::block_on(async {
                let collect = async {
                    let mut events = Vec::new();
                    while let Ok(event) = rx.recv().await {
                        events.push(event);
                    }
                    events
                };
                let (_, events) = smol::future::zip(start.run(tx), collect).await;
                let _ = sender.send(events);
            });
        });
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("the process did not finish")
    }

    fn run_events(argv: &[&str]) -> Vec<ProcessEvent> {
        events_of(start(args(argv), None).0)
    }

    fn stdout(line: &str) -> ProcessEvent {
        ProcessEvent::Stdout(line.as_bytes().to_vec())
    }

    fn stderr(line: &str) -> ProcessEvent {
        ProcessEvent::Stderr(line.as_bytes().to_vec())
    }

    /// stdout と stderr の順序は決まらないので分けて見る。
    fn split(events: &[ProcessEvent]) -> (Vec<ProcessEvent>, Vec<ProcessEvent>, Vec<ProcessEvent>) {
        let mut out = (Vec::new(), Vec::new(), Vec::new());
        for event in events {
            match event {
                ProcessEvent::Stdout(_) => out.0.push(event.clone()),
                ProcessEvent::Stderr(_) => out.1.push(event.clone()),
                ProcessEvent::Exit(_) => out.2.push(event.clone()),
            }
        }
        out
    }

    #[test]
    fn output_arrives_line_by_line_and_exit_comes_last() {
        let events = run_events(&["sh", "-c", "echo a; echo b >&2; printf 'c\\nd'; exit 3"]);
        assert_eq!(events.last(), Some(&ProcessEvent::Exit(Some(3))));
        let (out, err, exit) = split(&events);
        // 最後に改行が無い残りも 1 行として届く
        assert_eq!(out, vec![stdout("a"), stdout("c"), stdout("d")]);
        assert_eq!(err, vec![stderr("b")]);
        assert_eq!(exit.len(), 1);
    }

    #[test]
    fn lines_are_not_lost_when_the_receiver_is_slow() {
        // 受け手が遅れて送るのを待っている間にプロセスが終わっても、読んだ行を落とさない
        let (start, _control) = start(args(&["seq", "1", "2000"]), None);
        let events = finishes_within(Duration::from_secs(10), async move {
            let (tx, rx) = smol::channel::bounded(1);
            let collect = async {
                smol::Timer::after(Duration::from_millis(300)).await;
                let mut events = Vec::new();
                while let Ok(event) = rx.recv().await {
                    events.push(event);
                }
                events
            };
            smol::future::zip(start.run(tx), collect).await.1
        })
        .expect("the process did not finish");
        let (out, _, _) = split(&events);
        let expected: Vec<_> = (1..=2000).map(|n| stdout(&n.to_string())).collect();
        assert_eq!(out, expected);
        assert_eq!(events.last(), Some(&ProcessEvent::Exit(Some(0))));
    }

    /// `future` を別のスレッドで動かし、`timeout` までに終われば結果を返す。
    fn finishes_within<T: Send + 'static>(
        timeout: Duration,
        future: impl Future<Output = T> + Send + 'static,
    ) -> Option<T> {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(smol::block_on(future));
        });
        receiver.recv_timeout(timeout).ok()
    }

    #[test]
    fn long_lines_are_not_split() {
        let events = run_events(&["sh", "-c", "head -c 3000000 /dev/zero | tr '\\0' x; echo"]);
        let (out, _, _) = split(&events);
        assert_eq!(out, vec![ProcessEvent::Stdout(vec![b'x'; 3_000_000])]);
    }

    #[test]
    fn lines_that_are_not_utf8_are_passed_as_is() {
        let events = events_of(
            start(
                vec![
                    "printf".into(),
                    "%s\\n".into(),
                    OsString::from_vec(b"caf\xe9".to_vec()),
                ],
                None,
            )
            .0,
        );
        assert_eq!(events[0], ProcessEvent::Stdout(b"caf\xe9".to_vec()));
    }

    #[test]
    fn writes_go_to_stdin_and_closing_it_ends_cat() {
        let (start, control) = start(args(&["cat"]), None);
        // 起動する前に書いた分も順に届く
        control
            .stdin
            .try_send(StdinCommand::Write(b"hello\nwor".to_vec()))
            .unwrap();
        control
            .stdin
            .try_send(StdinCommand::Write(b"ld\n".to_vec()))
            .unwrap();
        control.stdin.try_send(StdinCommand::Close).unwrap();
        let events = events_of(start);
        assert_eq!(
            events,
            vec![
                stdout("hello"),
                stdout("world"),
                ProcessEvent::Exit(Some(0))
            ]
        );
    }

    #[test]
    fn writes_after_closing_stdin_are_ignored() {
        let (start, control) = start(args(&["cat"]), None);
        control.stdin.try_send(StdinCommand::Close).unwrap();
        control
            .stdin
            .try_send(StdinCommand::Write(b"late\n".to_vec()))
            .unwrap();
        assert_eq!(events_of(start), vec![ProcessEvent::Exit(Some(0))]);
    }

    #[test]
    fn cwd_sets_the_working_directory() {
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let (start, _control) = start(args(&["pwd"]), Some(dir.clone()));
        let events = events_of(start);
        assert_eq!(events[0], stdout(&dir.display().to_string()));
    }

    #[test]
    fn missing_programs_are_reported_on_stderr() {
        let events = run_events(&["kugutsu-no-such-program"]);
        assert_eq!(events.len(), 2, "{events:?}");
        let ProcessEvent::Stderr(line) = &events[0] else {
            panic!("{events:?}");
        };
        let line = String::from_utf8_lossy(line);
        assert!(line.starts_with("kugutsu-no-such-program: "), "{line}");
        assert_eq!(events[1], ProcessEvent::Exit(None));
    }

    #[test]
    fn missing_cwd_is_reported_on_stderr() {
        let (start, _control) = start(args(&["true"]), Some("/kugutsu-no-such-directory".into()));
        let events = events_of(start);
        let ProcessEvent::Stderr(line) = &events[0] else {
            panic!("{events:?}");
        };
        // プログラムが無いのではなく、ディレクトリが無いことが分かるようにする
        let line = String::from_utf8_lossy(line);
        assert!(
            line.starts_with("true: cwd /kugutsu-no-such-directory: "),
            "{line}"
        );
        assert_eq!(events[1], ProcessEvent::Exit(None));
    }

    #[test]
    fn processes_killed_by_a_signal_have_no_code() {
        let events = run_events(&["sh", "-c", "kill -9 $$"]);
        assert_eq!(events, vec![ProcessEvent::Exit(None)]);
    }

    #[test]
    fn background_processes_do_not_delay_the_exit() {
        // `sleep` が stdout を開いたままでも、sh が終わった時点で Exit が届く
        let events = run_events(&["sh", "-c", "sleep 30 & echo $! >&2; echo done; exit 7"]);
        let (out, err, _) = split(&events);
        let ProcessEvent::Stderr(pid) = &err[0] else {
            unreachable!()
        };
        kill_pid_in(pid);
        assert_eq!(out, vec![stdout("done")]);
        assert_eq!(events.last(), Some(&ProcessEvent::Exit(Some(7))));
    }

    #[test]
    fn cwd_starting_with_tilde_is_under_home() {
        let home = Some(Path::new("/home/me"));
        let expand = |dir: &str| expand_home(dir.into(), home);
        assert_eq!(expand("~"), Path::new("/home/me"));
        assert_eq!(expand("~/src/x"), Path::new("/home/me/src/x"));
        assert_eq!(expand("/tmp/~"), Path::new("/tmp/~"));
        assert_eq!(expand("~other"), Path::new("~other"));
        assert_eq!(expand_home("~/x".into(), None), Path::new("~/x"));
    }

    /// テストごとの一時ディレクトリ。作り直して返す。
    fn fresh_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kugutsu-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `{dir}/started` を作り、1 秒後に `{dir}/marker` を作るサブシェルを待つ sh。
    fn marker_script(dir: &Path) -> Vec<OsString> {
        let dir = dir.display();
        args(&[
            "sh",
            "-c",
            &format!("(touch '{dir}/started'; sleep 1; touch '{dir}/marker') & wait"),
        ])
    }

    fn wait_for_start(dir: &Path) {
        let start = Instant::now();
        while !dir.join("started").exists() {
            assert!(start.elapsed() < Duration::from_secs(10), "never started");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `{dir}/marker` が作られるのに十分な時間待ち、作られたか。
    fn marker_written(dir: &Path) -> bool {
        std::thread::sleep(Duration::from_millis(1500));
        let written = dir.join("marker").exists();
        std::fs::remove_dir_all(dir).unwrap();
        written
    }

    #[test]
    fn kill_stops_the_process_and_its_children() {
        let dir = fresh_dir("process-kill");
        let (start, control) = start(marker_script(&dir), None);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(events_of(start));
        });
        wait_for_start(&dir);
        control.kill.try_send(()).unwrap();
        let events = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(events, vec![ProcessEvent::Exit(None)]);
        assert!(!marker_written(&dir));
    }

    #[test]
    fn dropping_the_future_kills_the_process_and_its_children() {
        let dir = fresh_dir("process-drop");
        let (start, _control) = start(marker_script(&dir), None);
        let started = dir.join("started");
        smol::block_on(async {
            let (tx, _rx) = smol::channel::unbounded();
            let wait = async {
                while !started.exists() {
                    smol::Timer::after(Duration::from_millis(10)).await;
                }
            };
            smol::future::or(start.run(tx), wait).await;
        });
        assert!(!marker_written(&dir));
    }

    /// `text` に書かれたプロセス ID のプロセスを止める。
    fn kill_pid_in(text: &[u8]) {
        let pid: libc::pid_t = String::from_utf8_lossy(text).trim().parse().unwrap();
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
}
