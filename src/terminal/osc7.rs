//! シェルが OSC 7（`ESC ] 7 ; file://<host>/<path>` を BEL か ST で終える）で知らせる
//! 作業ディレクトリを読み取る。alacritty_terminal は OSC 7 をイベントにしないので自前で拾う。

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use alacritty_terminal::vte::{Parser, Perform};

/// OSC 7 のペイロード（URL）として受け付ける最大のバイト数。
const MAX_URL_LEN: usize = 4096;

/// PTY の出力から OSC 7 を探す。チャンクをまたいだシーケンスも拾えるよう状態を持つ。
///
/// 終端（BEL/ST）や OSC の途中の ESC・CAN・SUB の扱いは、alacritty と同じ vte のパーサに任せる。
/// vte は通常の文字を `memchr` で読み飛ばすので、出力が多くても負荷は小さい。
#[derive(Default)]
pub(super) struct Osc7Scanner {
    parser: Parser,
}

impl Osc7Scanner {
    /// 出力の続きを読み、その中で終わった OSC 7 のパスを順に返す。
    pub(super) fn feed(&mut self, bytes: &[u8]) -> Vec<PathBuf> {
        let mut found = Osc7Perform::default();
        self.parser.advance(&mut found, bytes);
        found.0
    }
}

/// vte が OSC を区切るパラメータの最大数（vte 0.15 の `MAX_OSC_PARAMS`）。これに達した OSC は、
/// 後ろのパラメータが捨てられているかもしれない。
const MAX_OSC_PARAMS: usize = 16;

/// OSC 7 のパスを集める。
#[derive(Default)]
struct Osc7Perform(Vec<PathBuf>);

impl Perform for Osc7Perform {
    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        let [b"7", url @ ..] = params else { return };
        if url.is_empty() || params.len() >= MAX_OSC_PARAMS {
            return;
        }
        // 長すぎるものはつなぎ直す前に捨てる（終端の無い長い出力を写さないため）
        let len = url.iter().map(|part| part.len()).sum::<usize>() + url.len() - 1;
        if len > MAX_URL_LEN {
            return;
        }
        // vte はパスの中の `;` でも区切るので、つなぎ直す
        if let Some(path) = parse_url(&url.join(&b';')) {
            self.0.push(path);
        }
    }
}

/// OSC 7 のペイロード（`file://<host>/<path>`）からパスを取り出す。パスは percent-encoding を
/// デコードしたバイト列そのまま（UTF-8 でなくてもよい）。不正なら `None`。
pub(super) fn parse_url(payload: &[u8]) -> Option<PathBuf> {
    const SCHEME: &[u8] = b"file://";
    if payload.len() > MAX_URL_LEN || payload.len() < SCHEME.len() {
        return None;
    }
    let (scheme, rest) = payload.split_at(SCHEME.len());
    if !scheme.eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    // ホスト部（次の `/` まで）は見ない
    let path = &rest[rest.iter().position(|&byte| byte == b'/')?..];
    let decoded = percent_decode(path)?;
    if decoded.contains(&0) {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(decoded)))
}

/// `%XX` をデコードする。`%` の後が 16 進 2 桁でなければ `None`。
fn percent_decode(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let [high, low, ..] = *tail else { return None };
            decoded.push((hex_digit(high)? << 4) | hex_digit(low)?);
            rest = &tail[2..];
        } else {
            decoded.push(byte);
            rest = tail;
        }
    }
    Some(decoded)
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(bytes: &[u8]) -> Option<PathBuf> {
        Some(PathBuf::from(OsString::from_vec(bytes.to_vec())))
    }

    #[test]
    fn parse_url_accepts_a_host() {
        assert_eq!(parse_url(b"file://host/tmp/x"), path(b"/tmp/x"));
    }

    #[test]
    fn parse_url_accepts_an_empty_host() {
        assert_eq!(parse_url(b"file:///tmp/x"), path(b"/tmp/x"));
    }

    #[test]
    fn parse_url_ignores_the_case_of_the_scheme() {
        assert_eq!(parse_url(b"FILE://host/tmp/x"), path(b"/tmp/x"));
    }

    #[test]
    fn parse_url_accepts_the_root() {
        assert_eq!(parse_url(b"file://host/"), path(b"/"));
    }

    #[test]
    fn parse_url_decodes_percent_encoding() {
        assert_eq!(parse_url(b"file:///tmp/a%20b"), path(b"/tmp/a b"));
        assert_eq!(parse_url(b"file:///%E3%81%82"), path("/あ".as_bytes()));
        assert_eq!(parse_url(b"file:///%e3%81%82"), path("/あ".as_bytes()));
        assert_eq!(parse_url(b"file:///a%2Fb"), path(b"/a/b"));
    }

    #[test]
    fn parse_url_keeps_non_utf8_bytes() {
        assert_eq!(parse_url(b"file:///tmp/%FF"), path(b"/tmp/\xff"));
    }

    #[test]
    fn parse_url_rejects_malformed_urls() {
        for url in [
            &b""[..],
            b"http://host/tmp",
            b"file:",
            b"file:/tmp",
            b"file://host",
            b"file:///tmp/%zz",
            b"file:///tmp/%2",
            b"file:///tmp/%",
            b"file:///tmp/%00",
            b"file:///tmp/a\0b",
        ] {
            assert_eq!(parse_url(url), None, "{}", String::from_utf8_lossy(url));
        }
    }

    #[test]
    fn parse_url_limits_the_length() {
        let prefix = b"file:///";
        let fits = [prefix, &[b'a'; MAX_URL_LEN - 8][..]].concat();
        assert_eq!(fits.len(), MAX_URL_LEN);
        assert!(parse_url(&fits).is_some());
        let too_long = [&fits[..], b"a"].concat();
        assert_eq!(parse_url(&too_long), None);
    }

    fn scan(chunks: &[&[u8]]) -> Vec<PathBuf> {
        let mut scanner = Osc7Scanner::default();
        chunks
            .iter()
            .flat_map(|chunk| scanner.feed(chunk))
            .collect()
    }

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn scanner_finds_bel_and_st_terminated_sequences() {
        assert_eq!(scan(&[b"\x1b]7;file://h/tmp/a\x07"]), paths(&["/tmp/a"]));
        assert_eq!(scan(&[b"\x1b]7;file://h/tmp/b\x1b\\"]), paths(&["/tmp/b"]));
    }

    #[test]
    fn scanner_finds_sequences_among_other_output() {
        let output = b"ls\r\n\x1b[1mbold\x1b[0m\x1b]7;file:///tmp/a\x07$ ";
        assert_eq!(scan(&[output]), paths(&["/tmp/a"]));
    }

    #[test]
    fn scanner_keeps_its_state_across_chunks() {
        // どこで分かれても同じ結果になることを、1 バイトずつ流して確かめる
        let output = b"x\x1b]7;file:///tmp/a%20b\x1b\\y";
        let chunks: Vec<&[u8]> = output.chunks(1).collect();
        assert_eq!(scan(&chunks), paths(&["/tmp/a b"]));
    }

    #[test]
    fn scanner_reports_every_sequence_in_order() {
        let output = b"\x1b]7;file:///a\x07\x1b]7;file:///b\x07";
        assert_eq!(scan(&[output]), paths(&["/a", "/b"]));
    }

    #[test]
    fn scanner_ignores_other_oscs() {
        for output in [
            &b"\x1b]0;title\x07"[..],
            b"\x1b]70;file:///x\x07",
            b"\x1b]17;file:///x\x07",
            b"\x1b]7\x07",
            b"\x1b]7;\x07",
        ] {
            assert_eq!(scan(&[output]), paths(&[]), "{output:?}");
        }
    }

    #[test]
    fn scanner_keeps_semicolons_in_the_path() {
        assert_eq!(scan(&[b"\x1b]7;file:///a;b\x07"]), paths(&["/a;b"]));
    }

    #[test]
    fn scanner_ignores_paths_the_parser_may_have_cut() {
        // vte は OSC を 16 個までしか区切らないので、それを超えうるものは捨てる
        let fits = format!("/{}", "a;".repeat(13));
        let cut = format!("/{}", "a;".repeat(14));
        let output =
            format!("\x1b]7;file://{fits}\x07\x1b]7;file://{cut}\x07\x1b]7;file:///ok\x07");
        assert_eq!(scan(&[output.as_bytes()]), paths(&[&fits, "/ok"]));
    }

    #[test]
    fn scanner_skips_malformed_urls() {
        let output = b"\x1b]7;file:///bad%zz\x07\x1b]7;http://h/x\x07\x1b]7;file:///ok\x07";
        assert_eq!(scan(&[output]), paths(&["/ok"]));
    }

    #[test]
    fn scanner_limits_the_length_of_urls_with_semicolons() {
        // `;` で分かれていても、つなぎ直した長さで上限を見る
        let url = |len: usize| {
            let prefix = "file:///a;b;";
            format!("{prefix}{}", "c".repeat(len - prefix.len()))
        };
        let (fits, too_long) = (url(MAX_URL_LEN), url(MAX_URL_LEN + 1));
        let output = format!("\x1b]7;{fits}\x07\x1b]7;{too_long}\x07");
        let found = scan(&[output.as_bytes()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0], parse_url(fits.as_bytes()).unwrap());
    }
}
