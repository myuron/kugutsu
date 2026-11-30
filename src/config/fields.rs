//! Lua の table の検証に使う部品。エラーメッセージには `path`（`items[1].text` など）を付ける。

use mlua::{Table, Value};

use super::lua::lua_type_name;

/// エラーメッセージの位置 `path` と組にした、項目の table。
pub(super) struct Fields<'a> {
    table: &'a Table,
    path: &'a str,
}

impl<'a> Fields<'a> {
    pub(super) fn of(value: &'a Value, path: &'a str) -> Result<Self, String> {
        match value {
            Value::Table(table) => Ok(Self { table, path }),
            other => Err(format!(
                "{path}: expected a table, got {}",
                lua_type_name(other)
            )),
        }
    }

    /// 数（整数か浮動小数点数）。無ければ `None`。
    pub(super) fn optional_number(&self, name: &str) -> Result<Option<f64>, String> {
        match self.get(name)? {
            Value::Nil => Ok(None),
            Value::Integer(i) => Ok(Some(i as f64)),
            Value::Number(n) => Ok(Some(n)),
            other => Err(self.expected(name, "number", &other)),
        }
    }

    /// Lua の整数（`2.0` のような浮動小数点数は受け付けない）。無ければ `None`。
    pub(super) fn optional_integer(&self, name: &str) -> Result<Option<i64>, String> {
        match self.get(name)? {
            Value::Nil => Ok(None),
            Value::Integer(i) => Ok(Some(i)),
            other => Err(format!(
                "{}.{name}: expected an integer, got {}",
                self.path,
                value_text(&other)
            )),
        }
    }

    pub(super) fn optional_bool(&self, name: &str) -> Result<Option<bool>, String> {
        match self.get(name)? {
            Value::Nil => Ok(None),
            Value::Boolean(b) => Ok(Some(b)),
            other => Err(self.expected(name, "boolean", &other)),
        }
    }

    /// 文字列の list。無ければ `None`。
    pub(super) fn optional_strings(&self, name: &str) -> Result<Option<Vec<String>>, String> {
        let value = self.get(name)?;
        if value.is_nil() {
            return Ok(None);
        }
        let path = format!("{}.{name}", self.path);
        list(&value, &path, "strings")?
            .into_iter()
            .enumerate()
            .map(|(index, item)| match item {
                Value::String(text) => Ok(text.to_string_lossy()),
                other => Err(format!(
                    "{path}[{}]: expected string, got {}",
                    index + 1,
                    lua_type_name(&other)
                )),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    fn expected(&self, name: &str, what: &str, got: &Value) -> String {
        format!(
            "{}.{name}: expected {what}, got {}",
            self.path,
            lua_type_name(got)
        )
    }

    /// `keys` のほかにキーが無いこと。
    pub(super) fn only(&self, keys: &[&str]) -> Result<(), String> {
        for pair in self.table.pairs::<Value, Value>() {
            let (key, _) = pair.map_err(|err| err.to_string())?;
            let known = matches!(&key, Value::String(name)
                if name.to_str().is_ok_and(|name| keys.contains(&&*name)));
            if !known {
                return Err(format!("{}: unknown key '{}'", self.path, key_text(&key)));
            }
        }
        Ok(())
    }

    pub(super) fn get(&self, name: &str) -> Result<Value, String> {
        self.table.raw_get(name).map_err(|err| err.to_string())
    }

    pub(super) fn required(&self, name: &str) -> Result<Value, String> {
        field(self.table, name).map_err(|reason| format!("{}.{reason}", self.path))
    }

    pub(super) fn string(&self, name: &str) -> Result<String, String> {
        let value = self.required(name)?;
        self.as_string(name, &value)
    }

    pub(super) fn optional_string(&self, name: &str) -> Result<Option<String>, String> {
        match self.get(name)? {
            Value::Nil => Ok(None),
            value => self.as_string(name, &value).map(Some),
        }
    }

    pub(super) fn as_string(&self, name: &str, value: &Value) -> Result<String, String> {
        match value {
            Value::String(text) => Ok(text.to_string_lossy()),
            other => Err(format!(
                "{}.{name}: expected string, got {}",
                self.path,
                lua_type_name(other)
            )),
        }
    }
}

/// 必須のフィールド。
pub(super) fn field(opts: &Table, name: &str) -> Result<Value, String> {
    match opts.raw_get::<Value>(name).map_err(|err| err.to_string())? {
        Value::Nil => Err(format!("{name}: missing")),
        value => Ok(value),
    }
}

/// list（キーが `1..=#list` だけの table）の要素。`what` はエラーメッセージに出す要素の種類。
pub(super) fn list(value: &Value, path: &str, what: &str) -> Result<Vec<Value>, String> {
    let expected = format!("{path}: expected a list of {what}");
    let Value::Table(list) = value else {
        return Err(format!("{expected}, got {}", lua_type_name(value)));
    };
    let len = list.raw_len();
    for pair in list.pairs::<Value, Value>() {
        let (key, _) = pair.map_err(|err| err.to_string())?;
        let in_range = matches!(key, Value::Integer(i) if i >= 1 && i as usize <= len);
        if !in_range {
            return Err(format!(
                "{expected}, got a table with key '{}'",
                key_text(&key)
            ));
        }
    }
    (1..=len)
        .map(|index| list.raw_get::<Value>(index).map_err(|err| err.to_string()))
        .collect()
}

/// エラーメッセージに出す値。数はそのまま、ほかは型名。
pub(super) fn value_text(value: &Value) -> String {
    match value {
        Value::Integer(_) | Value::Number(_) => key_text(value),
        other => lua_type_name(other).to_string(),
    }
}

/// エラーメッセージに出す table のキー。
pub(super) fn key_text(key: &Value) -> String {
    match key {
        Value::String(text) => text.to_string_lossy(),
        Value::Integer(i) => i.to_string(),
        // Lua と同じく、整数の値の浮動小数点数も `2.0` と書く
        Value::Number(n) => format!("{n:?}"),
        other => lua_type_name(other).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use mlua::Lua;

    use super::*;

    /// Lua の値。Lua を落とすと値も使えなくなるので、一緒に返す。
    fn table(source: &str) -> (Lua, Value) {
        let lua = Lua::new();
        let value = lua.load(source).eval().unwrap();
        (lua, value)
    }

    #[test]
    fn only_does_not_allow_type_implicitly() {
        let (_lua, value) = table(r#"return { type = "x", text = "a" }"#);
        let fields = Fields::of(&value, "item").unwrap();
        assert_eq!(
            fields.only(&["text"]).unwrap_err(),
            "item: unknown key 'type'"
        );
        fields.only(&["type", "text"]).unwrap();
    }

    #[test]
    fn optional_numbers() {
        let (_lua, value) = table(r#"return { a = 1, b = 0.5, c = "x" }"#);
        let fields = Fields::of(&value, "t").unwrap();
        assert_eq!(fields.optional_number("a").unwrap(), Some(1.0));
        assert_eq!(fields.optional_number("b").unwrap(), Some(0.5));
        assert_eq!(fields.optional_number("z").unwrap(), None);
        assert_eq!(
            fields.optional_number("c").unwrap_err(),
            "t.c: expected number, got string"
        );
    }

    #[test]
    fn optional_integers_accept_only_lua_integers() {
        let (_lua, value) = table(r#"return { a = 3, b = 2.0, c = "x" }"#);
        let fields = Fields::of(&value, "t").unwrap();
        assert_eq!(fields.optional_integer("a").unwrap(), Some(3));
        assert_eq!(fields.optional_integer("z").unwrap(), None);
        assert_eq!(
            fields.optional_integer("b").unwrap_err(),
            "t.b: expected an integer, got 2.0"
        );
        assert_eq!(
            fields.optional_integer("c").unwrap_err(),
            "t.c: expected an integer, got string"
        );
    }

    #[test]
    fn optional_booleans() {
        let (_lua, value) = table(r#"return { a = true, b = false, c = 1 }"#);
        let fields = Fields::of(&value, "t").unwrap();
        assert_eq!(fields.optional_bool("a").unwrap(), Some(true));
        assert_eq!(fields.optional_bool("b").unwrap(), Some(false));
        assert_eq!(fields.optional_bool("z").unwrap(), None);
        assert_eq!(
            fields.optional_bool("c").unwrap_err(),
            "t.c: expected boolean, got number"
        );
    }

    #[test]
    fn optional_string_lists() {
        let (_lua, value) =
            table(r#"return { a = { "x", "y" }, b = {}, c = { "x", 1 }, d = "x" }"#);
        let fields = Fields::of(&value, "t").unwrap();
        assert_eq!(
            fields.optional_strings("a").unwrap(),
            Some(vec!["x".to_string(), "y".to_string()])
        );
        assert_eq!(fields.optional_strings("b").unwrap(), Some(vec![]));
        assert_eq!(fields.optional_strings("z").unwrap(), None);
        assert_eq!(
            fields.optional_strings("c").unwrap_err(),
            "t.c[2]: expected string, got number"
        );
        assert_eq!(
            fields.optional_strings("d").unwrap_err(),
            "t.d: expected a list of strings, got string"
        );
    }
}
