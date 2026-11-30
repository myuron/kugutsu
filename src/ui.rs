//! ビューで共有する描画の部品。

use std::time::Duration;

use gpui::{
    Animation, AnimationElement, AnimationExt, ElementId, InteractiveElement, Rgba, Svg,
    Transformation, percentage, rgb,
};

/// working のスピナーが 1 回転する時間。
const SPINNER_PERIOD: Duration = Duration::from_millis(1200);

/// デバッグ用のセレクタ（テストで描かれたかを確かめる）を付ける。
pub fn tagged<E: InteractiveElement>(element: E, selector: String) -> E {
    element.debug_selector(move || selector)
}

/// 色 `color` に不透明度 `alpha` を付ける。
pub fn with_alpha(color: u32, alpha: f32) -> Rgba {
    Rgba {
        a: alpha,
        ..rgb(color)
    }
}

/// アイコンを回し続ける（working のスピナー）。
pub fn spinning(icon: Svg, id: impl Into<ElementId>) -> AnimationElement<Svg> {
    icon.with_animation(id, Animation::new(SPINNER_PERIOD).repeat(), |svg, delta| {
        svg.with_transformation(Transformation::rotate(percentage(delta)))
    })
}
