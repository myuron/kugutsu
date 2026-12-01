//! 出力から OSC 7 を拾う PTY。alacritty の `EventLoop` に `tty::Pty` の代わりに渡す。

use std::fs::File;
use std::io::{self, Read};
use std::sync::Arc;

use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty::{ChildEvent, EventedPty, EventedReadWrite, Pty};
use futures::channel::mpsc::UnboundedSender;
use polling::{Event, PollMode, Poller};

use super::PtyEvent;
use super::osc7::Osc7Scanner;

/// `Pty` を包み、`EventLoop` が読んだ出力を [`Osc7Scanner`] にも流す。見つけたディレクトリは
/// [`PtyEvent::Directory`] として送る。それ以外の操作はすべて `Pty` に委ねる。
///
/// 読み取りは `Pty` の fd をそのまま使う（複製すると、最後の master が閉じたときのカーネルの
/// hangup が遅れるため）。
pub struct ScanningPty {
    pty: Pty,
    scanner: Osc7Scanner,
    sender: UnboundedSender<PtyEvent>,
}

impl ScanningPty {
    pub fn new(pty: Pty, sender: UnboundedSender<PtyEvent>) -> Self {
        Self {
            pty,
            scanner: Osc7Scanner::default(),
            sender,
        }
    }
}

impl Read for ScanningPty {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.pty.reader().read(buf)?;
        for path in self.scanner.feed(&buf[..read]) {
            // 受信側（ビュー）が既に破棄されていれば捨てる
            let _ = self.sender.unbounded_send(PtyEvent::Directory(path));
        }
        Ok(read)
    }
}

impl EventedReadWrite for ScanningPty {
    type Reader = Self;
    type Writer = File;

    unsafe fn register(
        &mut self,
        poll: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        // SAFETY: 登録する fd は `self.pty` のもので、呼び出し側の約束（登録が外れるまで
        // 生きている）はそのまま `Pty` に引き継がれる
        unsafe { self.pty.register(poll, interest, mode) }
    }

    fn reregister(
        &mut self,
        poll: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        self.pty.reregister(poll, interest, mode)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        self.pty.deregister(poll)
    }

    fn reader(&mut self) -> &mut Self {
        self
    }

    fn writer(&mut self) -> &mut File {
        self.pty.writer()
    }
}

impl EventedPty for ScanningPty {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        self.pty.next_child_event()
    }
}

impl OnResize for ScanningPty {
    fn on_resize(&mut self, window_size: WindowSize) {
        self.pty.on_resize(window_size);
    }
}
