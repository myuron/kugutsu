//! UTF-16 のオフセットと UTF-8 のバイトオフセットの変換。
//!
//! gpui の入力ハンドラ（IME）は文書の位置を UTF-16 のオフセットで受け渡しする。

use std::ops::Range;

/// `text` の UTF-16 での長さ。
pub fn len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// バイトオフセットを UTF-16 のオフセットにする。範囲外は末尾、文字の途中は次の文字境界に丸める。
pub fn from_byte(text: &str, byte: usize) -> usize {
    let mut utf16 = 0;
    for (start, c) in text.char_indices() {
        if start >= byte {
            return utf16;
        }
        utf16 += c.len_utf16();
    }
    utf16
}

/// バイト範囲を UTF-16 の範囲にする。
pub fn range_from_bytes(text: &str, range: Range<usize>) -> Range<usize> {
    from_byte(text, range.start)..from_byte(text, range.end)
}

/// UTF-16 のオフセットをバイトオフセットにする。範囲外は末尾、サロゲートペアの途中は
/// 次の文字境界に丸める。
pub fn to_byte(text: &str, offset: usize) -> usize {
    let mut utf16 = 0;
    for (byte, c) in text.char_indices() {
        if utf16 >= offset {
            return byte;
        }
        utf16 += c.len_utf16();
    }
    text.len()
}

/// UTF-16 の範囲をバイト範囲にする。`end < start` なら空の範囲にする。
pub fn range_to_bytes(text: &str, range: Range<usize>) -> Range<usize> {
    to_byte(text, range.start)..to_byte(text, range.end.max(range.start))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions_handle_multibyte_and_surrogate_pairs() {
        // "a" は 1 バイト・1 単位、"日" は 3 バイト・1 単位、"😀" は 4 バイト・2 単位
        let text = "a日😀b";
        assert_eq!(len(text), 5);
        assert_eq!(len(""), 0);

        assert_eq!(to_byte(text, 0), 0);
        assert_eq!(to_byte(text, 1), 1);
        assert_eq!(to_byte(text, 2), 4);
        // サロゲートペアの途中は次の文字境界へ
        assert_eq!(to_byte(text, 3), 8);
        assert_eq!(to_byte(text, 4), 8);
        assert_eq!(to_byte(text, 5), 9);
        // 範囲外は末尾
        assert_eq!(to_byte(text, 99), 9);

        assert_eq!(from_byte(text, 0), 0);
        assert_eq!(from_byte(text, 4), 2);
        assert_eq!(from_byte(text, 8), 4);
        // 文字の途中は次の文字境界へ、範囲外は末尾
        assert_eq!(from_byte(text, 2), 2);
        assert_eq!(from_byte(text, 99), 5);

        assert_eq!(range_to_bytes(text, 1..4), 1..8);
        assert_eq!(range_from_bytes(text, 1..8), 1..4);
        // 終わりが始まりより前なら空の範囲
        let reversed = Range { start: 4, end: 1 };
        assert_eq!(range_to_bytes(text, reversed), 8..8);
    }
}
