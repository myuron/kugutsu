//! `kugutsu.pane`: アクティブなペインについて Lua からその場で読む関数。
//!
//! Lua は gpui の entity を読めないので、ビューは Lua を呼ぶ直前にアクティブなペインの作業
//! ディレクトリを読む関数を app data に置き、呼び終えたら前の値に戻す
//! （[`Runtime::with_active_pane`](super::Runtime::with_active_pane)）。

use std::path::PathBuf;
use std::rc::Rc;

use mlua::{Lua, Table, Value};

/// アクティブなペインの作業ディレクトリを、呼ぶたびに読み直す関数。
pub type CwdReader = Rc<dyn Fn() -> Option<PathBuf>>;

/// Lua state の app data に置く、アクティブなペインの読み出し。`None` のときはペインに
/// 紐づかない（`init.lua` とプラグインの読み込み中）か、ターミナルでないペイン。
struct ActivePane(Option<CwdReader>);

/// PRELUDE に渡す `cwd` の関数。
pub(super) fn functions(lua: &Lua) -> mlua::Result<Table> {
    lua.set_app_data(ActivePane(None));
    let cwd = lua.create_function(|lua, ()| {
        // 借用を外してから呼ぶ（読み出しの中で app data に触れても panic しない）
        let reader = lua
            .app_data_ref::<ActivePane>()
            .and_then(|active| active.0.clone());
        match reader.and_then(|reader| reader()) {
            Some(path) => path_to_lua(lua, path),
            None => Ok(Value::Nil),
        }
    })?;
    lua.create_table_from([("cwd", cwd)])
}

/// パスを Lua の文字列にする。Unix では UTF-8 でないパスもバイト列のまま渡す。
#[cfg(unix)]
fn path_to_lua(lua: &Lua, path: PathBuf) -> mlua::Result<Value> {
    use std::os::unix::ffi::OsStrExt;

    lua.create_string(path.as_os_str().as_bytes())
        .map(Value::String)
}

#[cfg(not(unix))]
fn path_to_lua(lua: &Lua, path: PathBuf) -> mlua::Result<Value> {
    lua.create_string(path.to_string_lossy().as_bytes())
        .map(Value::String)
}

/// アクティブなペインの読み出しを `reader` に置き換え、前の値を返す。`kugutsu.pane` を
/// 組み立てる前に失敗した Lua state では何もしない。
pub(super) fn replace_active(lua: &Lua, reader: Option<CwdReader>) -> Option<CwdReader> {
    // `set_app_data` は app data を借用中だと panic するので、置いてある値を入れ替える
    let mut active = lua.app_data_mut::<ActivePane>()?;
    std::mem::replace(&mut active.0, reader)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::rc::Rc;

    use super::CwdReader;
    use crate::config::{Runtime, evaluate};

    fn runtime() -> Runtime {
        let loaded = evaluate("", "init.lua");
        assert_eq!(loaded.errors, Vec::<String>::new());
        loaded.runtime.expect("runtime")
    }

    fn reader(path: Option<&'static str>) -> Option<CwdReader> {
        Some(Rc::new(move || path.map(PathBuf::from)))
    }

    /// Lua で `kugutsu.pane.cwd()` を呼び、`tostring` した値。
    fn cwd(runtime: &Runtime) -> String {
        let mut value = String::new();
        runtime
            .call(|lua| {
                value = lua.load("return tostring(kugutsu.pane.cwd())").eval()?;
                Ok(())
            })
            .unwrap();
        value
    }

    #[test]
    fn pane_cwd_is_nil_while_loading_init_lua() {
        let loaded = evaluate(
            "assert(kugutsu.pane.cwd() == nil)\nloaded = true",
            "init.lua",
        );
        assert_eq!(loaded.errors, Vec::<String>::new());
        let mut done = false;
        loaded
            .runtime
            .expect("runtime")
            .call(|lua| {
                done = lua.globals().get("loaded")?;
                Ok(())
            })
            .unwrap();
        assert!(done);
    }

    #[test]
    fn pane_cwd_returns_the_readers_path() {
        let runtime = runtime();
        let value = runtime.with_active_pane(reader(Some("/tmp/x")), || cwd(&runtime));
        assert_eq!(value, "/tmp/x");
    }

    #[test]
    fn pane_cwd_is_nil_when_the_reader_returns_none() {
        let runtime = runtime();
        let value = runtime.with_active_pane(reader(None), || cwd(&runtime));
        assert_eq!(value, "nil");
    }

    #[test]
    fn inner_with_active_pane_without_a_reader_hides_the_outer_one() {
        let runtime = runtime();
        let value = runtime.with_active_pane(reader(Some("/outer")), || {
            runtime.with_active_pane(None, || cwd(&runtime))
        });
        assert_eq!(value, "nil");
    }

    #[test]
    fn with_active_pane_restores_the_previous_reader() {
        let runtime = runtime();
        let (inner, outer) = runtime.with_active_pane(reader(Some("/outer")), || {
            let inner = runtime.with_active_pane(reader(Some("/inner")), || cwd(&runtime));
            (inner, cwd(&runtime))
        });
        assert_eq!(inner, "/inner");
        assert_eq!(outer, "/outer");
        assert_eq!(cwd(&runtime), "nil");
    }

    #[test]
    fn with_active_pane_restores_the_reader_after_a_lua_error() {
        let runtime = runtime();
        let result = runtime.with_active_pane(reader(Some("/tmp/x")), || {
            runtime.call(|lua| lua.load("kugutsu.pane.cwd(); error('boom')").exec())
        });
        assert!(result.unwrap_err().contains("boom"));
        assert_eq!(cwd(&runtime), "nil");
    }

    #[cfg(unix)]
    #[test]
    fn pane_cwd_keeps_non_utf8_bytes() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let runtime = runtime();
        let path = b"/tmp/\xff\xfe";
        let reader: CwdReader = Rc::new(|| Some(PathBuf::from(OsStr::from_bytes(path))));
        let mut bytes = Vec::new();
        runtime
            .with_active_pane(Some(reader), || {
                runtime.call(|lua| {
                    let value: mlua::LuaString = lua.load("return kugutsu.pane.cwd()").eval()?;
                    bytes = value.as_bytes().to_vec();
                    Ok(())
                })
            })
            .unwrap();
        assert_eq!(bytes, path);
    }
}
