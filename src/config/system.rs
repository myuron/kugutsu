//! `kugutsu.system(cmd, callback)`。外部コマンドを非同期に実行し、結果で Lua の関数を呼び戻す。
//!
//! Lua から呼ばれたときは検証してキューに積むだけで、ビューがキューを取り出して
//! [`run`] をバックグラウンドで待ち、メインスレッドで [`SystemRequest::respond`] を呼ぶ。

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::process::{Output, Stdio};

use mlua::{Function, Lua, Value};
use smol::future;
use smol::io::{AsyncRead, AsyncReadExt};

use super::lua_type_name;

/// 実行したコマンドの結果。
#[derive(Debug, Clone, PartialEq)]
pub struct SystemOutput {
    /// 終了コード。起動できなかったときやシグナルで終わったときは `None`。
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// `kugutsu.system` で頼まれた、まだ起動していないコマンド。
pub struct SystemRequest {
    /// プログラムと引数。shell は通さず、プログラムは `PATH` から探す。
    pub argv: Vec<OsString>,
    callback: Function,
}

impl SystemRequest {
    /// 結果を `{ code, stdout, stderr }` の table にして callback を呼ぶ。
    pub fn respond(self, lua: &Lua, output: SystemOutput) -> mlua::Result<()> {
        let result = lua.create_table()?;
        result.set("code", output.code)?;
        // UTF-8 でない出力もバイト列のまま渡す
        result.set("stdout", lua.create_string(output.stdout)?)?;
        result.set("stderr", lua.create_string(output.stderr)?)?;
        self.callback.call(result)
    }
}

/// `kugutsu.system(cmd, callback)` の引数を検証する。
pub fn parse(cmd: &Value, callback: Value) -> Result<SystemRequest, String> {
    let error = |reason: String| format!("kugutsu.system: {reason}");
    let argv = argv(cmd).map_err(error)?;
    match callback {
        Value::Function(callback) => Ok(SystemRequest { argv, callback }),
        other => Err(error(format!(
            "callback: expected function, got {}",
            lua_type_name(&other)
        ))),
    }
}

/// `{ "ccusage", "daily", "--json" }` のような、文字列だけの空でない list。
pub(super) fn argv(cmd: &Value) -> Result<Vec<OsString>, String> {
    let expected = "cmd: expected a non-empty list of strings";
    let Value::Table(table) = cmd else {
        return Err(format!("{expected}, got {}", lua_type_name(cmd)));
    };
    let len = table.raw_len();
    if len == 0 && table.clone().pairs::<Value, Value>().next().is_none() {
        return Err(format!("{expected}, got an empty table"));
    }
    for pair in table.clone().pairs::<Value, Value>() {
        let (key, _) = pair.map_err(|err| err.to_string())?;
        let key = match key {
            Value::Integer(index) if (1..=len as i64).contains(&index) => continue,
            Value::Integer(index) => index.to_string(),
            Value::String(name) => format!("{:?}", name.to_string_lossy()),
            other => format!("of type {}", lua_type_name(&other)),
        };
        return Err(format!("{expected}, got a table with key {key}"));
    }
    (1..=len)
        .map(|index| match table.raw_get::<Value>(index) {
            // UTF-8 でないファイル名なども、バイト列のまま渡す
            Ok(Value::String(arg)) => Ok(OsString::from_vec(arg.as_bytes().to_vec())),
            Ok(other) => Err(format!(
                "cmd[{index}]: expected string, got {}",
                lua_type_name(&other)
            )),
            Err(err) => Err(err.to_string()),
        })
        .collect()
}

/// `argv` を実行して終わるまで待つ。future を落とすと、コマンドが起動したプロセスも含めて kill する。
pub async fn run(argv: Vec<OsString>) -> SystemOutput {
    let (program, args) = argv.split_first().expect("argv is checked to be non-empty");
    match output(program, args).await {
        Ok(output) => SystemOutput {
            code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        },
        Err(err) => SystemOutput {
            code: None,
            stdout: Vec::new(),
            stderr: format!("{}: {err}", program.to_string_lossy()).into_bytes(),
        },
    }
}

async fn output(program: &OsStr, args: &[OsString]) -> io::Result<Output> {
    let mut command = std::process::Command::new(program);
    // `sh -c` などが起動した子プロセスもまとめて kill できるよう、新しいプロセスグループで動かす
    command.args(args).process_group(0);
    let mut child = smol::process::Command::from(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut group = KillGroup(Some(child.id() as libc::pid_t));
    let mut stdout_pipe = child.stdout.take().expect("stdout is piped");
    let mut stderr_pipe = child.stderr.take().expect("stderr is piped");
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let status = read_until(
        child.status(),
        &mut stdout_pipe,
        &mut stderr_pipe,
        &mut stdout,
        &mut stderr,
    )
    .await;
    // コマンドは終わって回収された。残ったプロセスはコマンドが意図して残したものなので止めないし、
    // 回収したリーダーの番号は使い回されうるので、もうグループに kill を送ってはいけない
    group.0 = None;
    let status = status?;
    // 終わった時点で残っていた分だけ読む。それより後に書かれた分はバックグラウンドのプロセスのもの
    let (stdout_left, stderr_left) = (unread_bytes(&stdout_pipe), unread_bytes(&stderr_pipe));
    drain(&mut stdout_pipe, &mut stdout, stdout_left).await;
    drain(&mut stderr_pipe, &mut stderr, stderr_left).await;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// パイプが詰まってコマンドが止まらないよう、`exited` を待つ間 2 つのパイプを読み続ける。
/// バックグラウンドのプロセスがパイプを開いたままだと EOF は来ないので、終了だけを待つ。
async fn read_until<T>(
    exited: impl Future<Output = T>,
    stdout: &mut (impl AsyncRead + Unpin),
    stderr: &mut (impl AsyncRead + Unpin),
    out: &mut Vec<u8>,
    err: &mut Vec<u8>,
) -> T {
    let reading = async {
        future::zip(read_into(stdout, out), read_into(stderr, err)).await;
        future::pending::<T>().await
    };
    future::or(exited, reading).await
}

/// `pipe` を EOF まで `buf` に読む。読むたびに制御を返し、データが途切れない出力でも
/// ほかのタスク（コマンドの終了の確認や、タスクの取り消し）を止めない。
async fn read_into(pipe: &mut (impl AsyncRead + Unpin), buf: &mut Vec<u8>) {
    let mut chunk = vec![0; 64 * 1024];
    while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
        buf.extend_from_slice(&chunk[..n]);
        future::yield_now().await;
    }
}

/// コマンドが終わる前に書き、まだ読んでいない出力（`limit` バイトまで）を読む。
/// EOF は待たず、パイプを開いたままのプロセスが書き足した分も追いかけない。
pub(super) async fn drain(
    pipe: &mut (impl AsyncRead + Unpin),
    buf: &mut Vec<u8>,
    mut limit: usize,
) {
    let mut chunk = [0; 8192];
    while limit > 0 {
        let len = chunk.len().min(limit);
        match future::poll_once(pipe.read(&mut chunk[..len])).await {
            Some(Ok(n @ 1..)) => {
                buf.extend_from_slice(&chunk[..n]);
                limit -= n;
            }
            _ => break,
        }
    }
}

/// パイプにたまっていて、まだ読んでいないバイト数。
pub(super) fn unread_bytes(pipe: &impl AsRawFd) -> usize {
    let mut unread: libc::c_int = 0;
    // FIONREAD は読めるバイト数を書き込むだけで、パイプの状態は変えない
    let result = unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut unread) };
    if result == 0 {
        unread.max(0) as usize
    } else {
        0
    }
}

/// 落とされたら、プロセスグループ全体に SIGKILL を送る。
pub(super) struct KillGroup(pub(super) Option<libc::pid_t>);

impl Drop for KillGroup {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            // コマンド（グループのリーダー）をまだ回収していないので、番号は使い回されていない
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    fn run_blocking(argv: &[&str]) -> SystemOutput {
        smol::block_on(run(argv.iter().map(OsString::from).collect()))
    }

    #[test]
    fn passes_arguments_that_are_not_utf8_as_is() {
        let arg = OsString::from_vec(b"caf\xe9".to_vec());
        let output = smol::block_on(run(vec!["printf".into(), "%s".into(), arg]));
        assert_eq!(output.stdout, b"caf\xe9");
    }

    #[test]
    fn captures_exit_code_and_output() {
        let output = run_blocking(&["sh", "-c", "printf out; printf err >&2; exit 3"]);
        assert_eq!(
            output,
            SystemOutput {
                code: Some(3),
                stdout: b"out".to_vec(),
                stderr: b"err".to_vec(),
            }
        );
    }

    #[test]
    fn commands_get_no_stdin() {
        // stdin を閉じていないと cat が終わらない
        let output = run_blocking(&["cat"]);
        assert_eq!(output.code, Some(0));
        assert_eq!(output.stdout, b"");
    }

    #[test]
    fn missing_programs_are_reported_in_stderr() {
        let output = run_blocking(&["kugutsu-no-such-program"]);
        assert_eq!(output.code, None);
        assert_eq!(output.stdout, b"");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.starts_with("kugutsu-no-such-program: "), "{stderr}");
    }

    #[test]
    fn commands_killed_by_a_signal_have_no_code() {
        let output = run_blocking(&["sh", "-c", "kill -9 $$"]);
        assert_eq!(output.code, None);
    }

    #[test]
    fn background_processes_do_not_delay_the_result() {
        // `sleep` が stdout を開いたままでも、sh が終わった時点で結果を返す
        let output = finishes_within(Duration::from_secs(10), async {
            run(args(&[
                "sh",
                "-c",
                "sleep 30 & echo $! >&2; head -c 200000 /dev/zero; exit 7",
            ]))
            .await
        })
        .expect("waited for the background process");
        kill_pid_in(&output.stderr);
        assert_eq!(output.code, Some(7));
        // 終わる直前に書いた出力も取りこぼさない
        assert_eq!(output.stdout.len(), 200000);
    }

    #[test]
    fn background_processes_that_keep_writing_do_not_delay_the_result() {
        // 読み残しを読むとき、書き続けるバックグラウンドのプロセスを追いかけない
        let output = finishes_within(Duration::from_secs(10), async {
            run(args(&["sh", "-c", "yes & printf started"])).await
        })
        .expect("kept reading the background process");
        assert_eq!(output.code, Some(0));
    }

    #[test]
    fn endless_output_does_not_block_other_work() {
        // 読み続けている間も制御を返すので、ほかの future（ここではタイマー）が動ける
        let dropped = finishes_within(Duration::from_secs(10), async {
            let command = async { Some(run(args(&["cat", "/dev/zero"])).await) };
            let timeout = async {
                smol::Timer::after(Duration::from_millis(200)).await;
                None
            };
            future::or(command, timeout).await.is_none()
        });
        assert_eq!(dropped, Some(true));
    }

    /// `polls` 回目のポーリングで終わる future。そのたびに自分を起こす。
    struct ReadyAfter(usize);

    impl Future for ReadyAfter {
        type Output = ();

        fn poll(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<()> {
            if self.0 <= 1 {
                return std::task::Poll::Ready(());
            }
            self.0 -= 1;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }

    #[test]
    fn reading_pipes_that_are_always_ready_still_notices_the_exit() {
        // パイプにいつでもデータがあっても、読むたびに制御を返して終了を確かめる
        let read = finishes_within(Duration::from_secs(10), async {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut stdout = smol::io::repeat(b'x');
            let mut stderr = smol::io::empty();
            read_until(ReadyAfter(3), &mut stdout, &mut stderr, &mut out, &mut err).await;
            out.len()
        });
        assert!(read.is_some_and(|len| len > 0), "{read:?}");
    }

    #[test]
    fn draining_reads_only_what_was_left_at_exit() {
        // 書き続けるプロセスがパイプを開いたままでも、終了時に残っていた分だけ読む
        let read = finishes_within(Duration::from_secs(10), async {
            let mut buf = b"head".to_vec();
            drain(&mut smol::io::repeat(b'x'), &mut buf, 20000).await;
            buf.len()
        });
        assert_eq!(read, Some(20004));
    }

    fn args(argv: &[&str]) -> Vec<OsString> {
        argv.iter().map(OsString::from).collect()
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

    /// `text` に書かれたプロセス ID のプロセスを止める。
    fn kill_pid_in(text: &[u8]) {
        let pid: libc::pid_t = String::from_utf8_lossy(text).trim().parse().unwrap();
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }

    /// テストごとの一時ディレクトリ。作り直して返す。
    fn fresh_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kugutsu-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `script` を `sh -c` で起動し、`{dir}/started` ができたら future を落とす。
    /// `script` の `{dir}` は一時ディレクトリに置き換え、そのパスを返す。
    fn drop_once_started(name: &str, script: &str) -> PathBuf {
        let dir = fresh_dir(name);
        let script = script.replace("{dir}", &dir.display().to_string());
        let started = dir.join("started");
        smol::block_on(async {
            let command = run(vec!["sh".into(), "-c".into(), script.into()]);
            let wait_for_start = async {
                let start = Instant::now();
                while !started.exists() {
                    assert!(start.elapsed() < Duration::from_secs(10), "never started");
                    smol::Timer::after(Duration::from_millis(10)).await;
                }
                None
            };
            let finished = smol::future::or(async { Some(command.await) }, wait_for_start).await;
            assert_eq!(finished, None);
        });
        dir
    }

    /// コマンドが `{dir}/started` を作ってから 1 秒後に `{dir}/marker` を作るまで待ち、作られたか。
    fn marker_written(dir: &Path) -> bool {
        std::thread::sleep(Duration::from_millis(1500));
        let written = dir.join("marker").exists();
        std::fs::remove_dir_all(dir).unwrap();
        written
    }

    #[test]
    fn dropping_the_future_kills_the_command() {
        let dir = drop_once_started(
            "system-kill",
            "touch '{dir}/started'; sleep 1; touch '{dir}/marker'",
        );
        assert!(!marker_written(&dir));
    }

    #[test]
    fn dropping_the_future_kills_child_processes_of_the_command() {
        // sh が終わってもサブシェルが残らないよう、プロセスグループごと止める
        let dir = drop_once_started(
            "system-kill-children",
            "(touch '{dir}/started'; sleep 1; touch '{dir}/marker') & wait",
        );
        assert!(!marker_written(&dir));
    }
}
