//! gpui のビューのテストで共有する部品。

use gpui::{Render, VisualTestContext};

/// 今の状態を描くと `selector` の要素が出るか。`V` はウィンドウのルートのビュー。
///
/// gpui 0.2.2 は 2 枚のフレームを交互に描き直すが、`debug_bounds` は消さない。そのため一度
/// 描いた要素は、消えた後も `cx.debug_bounds` に残ることがある（描き直しの回数で変わる）。
/// 消えたことは、描いたことのない新しいウィンドウに同じルートのビューを描いて確かめる。
///
/// プローブのウィンドウは同じ entity を別の大きさで描くので、`ListState` などの共有の状態も
/// 描き直す。スクロール位置・項目の位置・高さを確かめるテストでは使わないこと。
pub fn is_rendered<V: Render>(cx: &mut VisualTestContext, selector: &'static str) -> bool {
    let root = cx
        .update(|window, _| window.root::<V>())
        .flatten()
        .expect("the window shows the root view");
    let probe = cx.cx.update(|cx| {
        let bounds = gpui::Bounds::maximized(None, cx);
        cx.open_window(
            gpui::WindowOptions {
                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, _| root,
        )
        .unwrap()
    });
    let mut probe_cx = VisualTestContext::from_window(probe.into(), &cx.cx);
    probe_cx.run_until_parked();
    let rendered = probe_cx.debug_bounds(selector).is_some();
    probe_cx.update(|window, _| window.remove_window());
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    rendered
}

/// 実行時に組み立てたセレクタ（`debug_bounds` は `&'static str` しか取らない）。
pub fn selector(text: impl Into<String>) -> &'static str {
    Box::leak(text.into().into_boxed_str())
}
