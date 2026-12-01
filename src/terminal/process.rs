//! PTY のフォアグラウンドで動いているプロセスを調べる。

use std::fs::File;
use std::path::PathBuf;

/// フォアグラウンドのプロセスグループのリーダー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    /// カーネルが保持するプロセス名（Linux は `/proc/<pid>/comm`、macOS は `proc_name`）。
    pub comm: String,
    /// コマンドライン引数（Linux は `/proc/<pid>/cmdline`、macOS は `KERN_PROCARGS2`）。
    pub argv: Vec<String>,
}

/// PTY のフォアグラウンドのプロセスグループの ID（リーダーの pid）。
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn foreground_pgid(master: &File) -> Option<libc::pid_t> {
    use std::os::fd::AsRawFd;

    // SAFETY: master は開いている PTY の fd で、tcgetpgrp は fd を読むだけ
    let pgid = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
    (pgid > 0).then_some(pgid)
}

/// PTY の master 側からフォアグラウンドのプロセスを得る。
#[cfg(target_os = "linux")]
pub fn foreground_process(master: &File) -> Option<ProcessInfo> {
    let pgid = foreground_pgid(master)?;
    let comm = std::fs::read_to_string(format!("/proc/{pgid}/comm")).ok()?;
    let cmdline = std::fs::read(format!("/proc/{pgid}/cmdline")).ok()?;
    Some(ProcessInfo {
        comm: comm.trim_end().to_string(),
        argv: parse_cmdline(&cmdline),
    })
}

/// PTY の master 側からフォアグラウンドのプロセスを得る。
#[cfg(target_os = "macos")]
pub fn foreground_process(master: &File) -> Option<ProcessInfo> {
    let pgid = foreground_pgid(master)?;

    let mut name = [0u8; 2 * libc::MAXCOMLEN + 1];
    // SAFETY: name は buffersize バイトの書き込める領域
    let len = unsafe { libc::proc_name(pgid, name.as_mut_ptr().cast(), name.len() as u32) };
    let len = usize::try_from(len).ok().filter(|&len| len > 0)?;
    let comm = String::from_utf8_lossy(&name[..len]).into_owned();

    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pgid];
    let mut size: libc::size_t = 0;
    // SAFETY: oldp が NULL なので、必要なバイト数を size に書くだけ
    let ret = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ret != 0 || size == 0 {
        return None;
    }
    let mut args = vec![0u8; size];
    // SAFETY: args は size バイトの書き込める領域で、書いたバイト数が size に返る
    let ret = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            args.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ret != 0 {
        return None;
    }
    args.truncate(size);

    Some(ProcessInfo {
        comm,
        argv: parse_procargs2(&args)?,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn foreground_process(_master: &File) -> Option<ProcessInfo> {
    None
}

/// PTY の master 側からフォアグラウンドのプロセスの作業ディレクトリ（絶対パス）を得る。
///
/// ファイルシステムには触れない（応答の無いネットワークのファイルシステムに `cd` していても
/// 固まらない）。そのため、ディレクトリが今もあるかは確かめない。
#[cfg(target_os = "linux")]
pub fn foreground_cwd(master: &File) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let pgid = foreground_pgid(master)?;
    let cwd = std::fs::read_link(format!("/proc/{pgid}/cwd")).ok()?;
    // 消えたディレクトリは末尾に " (deleted)" が付く（本当にこの名前で終わるディレクトリも落ちる）
    if cwd.as_os_str().as_bytes().ends_with(b" (deleted)") {
        return None;
    }
    absolute(cwd)
}

/// PTY の master 側からフォアグラウンドのプロセスの作業ディレクトリ（絶対パス）を得る。
///
/// ファイルシステムには触れない（応答の無いネットワークのファイルシステムに `cd` していても
/// 固まらない）。そのため、ディレクトリが今もあるかは確かめない。
#[cfg(target_os = "macos")]
pub fn foreground_cwd(master: &File) -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;

    let pgid = foreground_pgid(master)?;
    let size = size_of::<libc::proc_vnodepathinfo>();
    let mut info = MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    // SAFETY: info は size バイトの書き込める領域で、proc_pidinfo は書いたバイト数を返す
    let written = unsafe {
        libc::proc_pidinfo(
            pgid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            libc::c_int::try_from(size).ok()?,
        )
    };
    if usize::try_from(written).ok()? != size {
        return None;
    }
    // SAFETY: zeroed で初期化してあり、proc_pidinfo が全体を書いた
    let info = unsafe { info.assume_init() };
    let bytes: Vec<u8> = info
        .pvi_cdir
        .vip_path
        .as_flattened()
        .iter()
        .map(|&c| c as u8)
        .collect();
    let path = CStr::from_bytes_until_nul(&bytes).ok()?;
    absolute(PathBuf::from(OsStr::from_bytes(path.to_bytes())))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn foreground_cwd(_master: &File) -> Option<PathBuf> {
    None
}

/// 絶対パスだけを残す。
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn absolute(path: PathBuf) -> Option<PathBuf> {
    path.is_absolute().then_some(path)
}

/// NUL 区切りのコマンドラインを引数に分ける。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_cmdline(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|&byte| byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect()
}

/// `sysctl(KERN_PROCARGS2)` のバッファからコマンドライン引数を取り出す。
///
/// バッファは `argc`（i32）、実行ファイルのパス、NUL の詰め物、`argc` 個の NUL 終端の引数、
/// 環境変数の順に並ぶ。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_procargs2(bytes: &[u8]) -> Option<Vec<String>> {
    let (argc, rest) = bytes.split_first_chunk::<4>()?;
    let argc = usize::try_from(i32::from_ne_bytes(*argc)).ok()?;
    // 実行ファイルのパスと、それに続く NUL の詰め物を飛ばす
    let path_end = rest.iter().position(|&byte| byte == 0)?;
    let rest = &rest[path_end..];
    let start = rest
        .iter()
        .position(|&byte| byte != 0)
        .unwrap_or(rest.len());
    let mut args = rest[start..].split(|&byte| byte == 0);
    let argv = (0..argc)
        .map(|_| {
            args.next()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
        })
        .collect::<Option<Vec<_>>>()?;
    // 最後の引数が NUL で終わっていなければ切れている
    args.next()?;
    Some(argv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nul_separated_cmdline() {
        assert_eq!(
            parse_cmdline(b"node\0/usr/bin/claude\0"),
            ["node", "/usr/bin/claude"]
        );
        assert!(parse_cmdline(b"").is_empty());
    }

    fn procargs2(argc: i32, rest: &[u8]) -> Vec<u8> {
        let mut bytes = argc.to_ne_bytes().to_vec();
        bytes.extend_from_slice(rest);
        bytes
    }

    #[test]
    fn parses_procargs2() {
        let bytes = procargs2(
            2,
            b"/usr/local/bin/node\0\0\0\0node\0/usr/local/bin/claude\0HOME=/Users/me\0",
        );
        assert_eq!(
            parse_procargs2(&bytes).unwrap(),
            ["node", "/usr/local/bin/claude"]
        );
    }

    #[test]
    fn parses_procargs2_without_arguments() {
        let bytes = procargs2(0, b"/bin/sleep\0\0HOME=/Users/me\0");
        assert!(parse_procargs2(&bytes).unwrap().is_empty());
    }

    #[test]
    fn rejects_truncated_procargs2() {
        assert_eq!(parse_procargs2(b"\x01\0"), None);
        assert_eq!(
            parse_procargs2(&procargs2(2, b"/bin/sleep\0\0sleep\0")),
            None
        );
        assert_eq!(parse_procargs2(&procargs2(-1, b"/bin/sleep\0")), None);
    }
}
