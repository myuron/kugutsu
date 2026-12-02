//! ビューで共有する描画の部品。

use std::time::Duration;

use gpui::{
    Animation, AnimationElement, AnimationExt, ElementId, Hsla, InteractiveElement, Rgba, Svg,
    Transformation, percentage, rgb,
};

/// 選択したテキストに重ねる色の不透明度。
const SELECTION_OPACITY: f32 = 0.35;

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

/// 選択したテキストに重ねる色（強調色 `accent` を半透明にしたもの。入力欄とターミナルで共通）。
pub fn selection_color(accent: u32) -> Hsla {
    Hsla::from(rgb(accent)).opacity(SELECTION_OPACITY)
}

/// アイコンを回し続ける（working のスピナー）。
pub fn spinning(icon: Svg, id: impl Into<ElementId>) -> AnimationElement<Svg> {
    icon.with_animation(id, Animation::new(SPINNER_PERIOD).repeat(), |svg, delta| {
        svg.with_transformation(Transformation::rotate(percentage(delta)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_color_is_the_accent_made_translucent() {
        let color = selection_color(0xff0000);
        let opaque = Hsla::from(rgb(0xff0000));
        assert_eq!((color.h, color.s, color.l), (opaque.h, opaque.s, opaque.l));
        assert_eq!(color.a, 0.35);
    }
}
