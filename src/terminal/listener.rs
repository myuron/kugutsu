//! alacritty のイベントを futures のチャネルへ転送する。

use alacritty_terminal::event::{Event, EventListener};
use futures::channel::mpsc::UnboundedSender;

use super::PtyEvent;

#[derive(Clone)]
pub struct Listener(UnboundedSender<PtyEvent>);

impl Listener {
    pub fn new(sender: UnboundedSender<PtyEvent>) -> Self {
        Self(sender)
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        // 受信側（ビュー）が既に破棄されていれば捨てる
        let _ = self.0.unbounded_send(PtyEvent::Term(event));
    }
}
