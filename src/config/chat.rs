//! チャットビューのハンドル（`view:append` など）に渡す table の検証。

use std::time::Duration;

use gpui::Keystroke;
use mlua::Value;

use super::fields::{Fields, list, value_text};
use super::lua_type_name;
use crate::chat::{
    Ask, AskOption, AskRequest, Attachment, ChatItem, CompletionItem, DiffItem, Dropdown,
    DropdownOption, Header, TodoItem, TodoStatus, ToolCall, ToolStatus, Trigger, UserMessage,
    Working,
};
use crate::tabs::prefix::{Trigger as KeyTrigger, same_key};

/// 項目の種類（`type`）。
const ITEM_TYPES: &[&str] = &["user", "assistant", "tool", "diff", "todo"];
/// `set_working` の `elapsed` の上限（1 週間）。
const MAX_ELAPSED_SECS: f64 = 604_800.0;
/// `ask` の options の数の上限（数字キーの 1–9 で選べる数）。
const MAX_OPTIONS: usize = 9;

/// `view:set_completions(trigger, items)` の trigger。
pub(super) fn parse_trigger(value: &Value) -> Result<Trigger, String> {
    let given = match value {
        Value::String(text) => {
            let text = text.to_string_lossy();
            let mut chars = text.chars();
            if let (Some(c), None) = (chars.next(), chars.next())
                && let Some(trigger) = Trigger::from_char(c)
            {
                return Ok(trigger);
            }
            format!("{text:?}")
        }
        other => value_text(other),
    };
    Err(format!(r#"trigger: expected "/" or "@", got {given}"#))
}

/// `view:set_completions(trigger, items)` の候補。`nil` は空。
pub(super) fn parse_completion_items(value: &Value) -> Result<Vec<CompletionItem>, String> {
    if value.is_nil() {
        return Ok(Vec::new());
    }
    list(value, "items", "strings or tables")?
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let path = format!("items[{}]", index + 1);
            match entry {
                Value::String(text) => Ok(CompletionItem {
                    label: one_line_label(text.to_string_lossy(), &path)?,
                    detail: None,
                }),
                Value::Table(_) => {
                    let fields = Fields::of(entry, &path)?;
                    fields.only(&["label", "detail"])?;
                    Ok(CompletionItem {
                        label: one_line_label(fields.string("label")?, &format!("{path}.label"))?,
                        detail: fields.optional_string("detail")?,
                    })
                }
                other => Err(format!(
                    "{path}: expected a string or a table, got {}",
                    lua_type_name(other)
                )),
            }
        })
        .collect()
}

/// `view:attach(attachment)` のチップ。文字列なら label と value の両方になる。
pub(super) fn parse_attachment(value: &Value) -> Result<Attachment, String> {
    let path = "attachment";
    match value {
        Value::String(text) => {
            let label = one_line_label(text.to_string_lossy(), path)?;
            Ok(Attachment {
                value: label.clone(),
                label,
            })
        }
        Value::Table(_) => {
            let fields = Fields::of(value, path)?;
            fields.only(&["label", "value"])?;
            let label = one_line_label(fields.string("label")?, &format!("{path}.label"))?;
            let value = fields
                .optional_string("value")?
                .unwrap_or_else(|| label.clone());
            Ok(Attachment { label, value })
        }
        other => Err(format!(
            "{path}: expected a string or a table, got {}",
            lua_type_name(other)
        )),
    }
}

/// `view:set_dropdowns(dropdowns)` のドロップダウン。`nil` は空。
pub(super) fn parse_dropdowns(value: &Value) -> Result<Vec<Dropdown>, String> {
    if value.is_nil() {
        return Ok(Vec::new());
    }
    let mut dropdowns: Vec<Dropdown> = Vec::new();
    // すべてのドロップダウンの key と cycle_key（同じキーは 1 回だけ）
    let mut keys: Vec<Keystroke> = Vec::new();
    for (index, entry) in list(value, "dropdowns", "tables")?.iter().enumerate() {
        let path = format!("dropdowns[{}]", index + 1);
        let (dropdown, dropdown_keys) = parse_dropdown(entry, &path)?;
        if dropdowns.iter().any(|existing| existing.id == dropdown.id) {
            return Err(format!("{path}.id: '{}' is already used", dropdown.id));
        }
        for (name, keystroke) in dropdown_keys {
            if keys.iter().any(|used| same_key(used, &keystroke)) {
                return Err(format!(
                    "{path}.{name}: '{}' is already used",
                    keystroke.unparse()
                ));
            }
            keys.push(keystroke);
        }
        dropdowns.push(dropdown);
    }
    Ok(dropdowns)
}

/// ドロップダウンの `key` か `cycle_key`。gpui のキーの表記（例: "alt-p"）で、prefix の後のキーは使えない。
fn parse_dropdown_key(
    fields: &Fields,
    name: &str,
    path: &str,
) -> Result<Option<Keystroke>, String> {
    let Some(text) = fields.optional_string(name)? else {
        return Ok(None);
    };
    match KeyTrigger::parse(&text).map_err(|error| format!("{path}.{name}: {error}"))? {
        KeyTrigger::Direct(keystroke) => Ok(Some(keystroke)),
        KeyTrigger::Prefixed(_) => Err(format!(
            "{path}.{name}: a key after the prefix is not allowed"
        )),
    }
}

/// ドロップダウンの `key`・`cycle_key` の名前と解析したキー。
type DropdownKeys = Vec<(&'static str, Keystroke)>;

/// ドロップダウン 1 つ（`{ id, options, selected, key, cycle_key }`）。キー（名前と解析したもの）も返す。
fn parse_dropdown(value: &Value, path: &str) -> Result<(Dropdown, DropdownKeys), String> {
    let fields = Fields::of(value, path)?;
    fields.only(&["id", "options", "selected", "key", "cycle_key"])?;
    let id = one_line_label(fields.string("id")?, &format!("{path}.id"))?;
    let options_path = format!("{path}.options");
    let entries = list(
        &fields.required("options")?,
        &options_path,
        "strings or tables",
    )?;
    if entries.is_empty() {
        return Err(format!("{options_path}: must not be empty"));
    }
    let mut options: Vec<DropdownOption> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let path = format!("{options_path}[{}]", index + 1);
        let (option, value_path) = parse_dropdown_option(entry, &path)?;
        if options
            .iter()
            .any(|existing| existing.value == option.value)
        {
            return Err(format!("{value_path}: '{}' is already used", option.value));
        }
        options.push(option);
    }
    let selected = match fields.optional_string("selected")? {
        None => 0,
        Some(selected) => options
            .iter()
            .position(|option| option.value == selected)
            .ok_or_else(|| format!("{path}.selected: '{selected}' is not one of the options"))?,
    };
    let key = parse_dropdown_key(&fields, "key", path)?;
    let cycle_key = parse_dropdown_key(&fields, "cycle_key", path)?;
    let dropdown = Dropdown {
        id,
        options,
        selected,
        key: key.as_ref().map(Keystroke::unparse),
        cycle_key: cycle_key.as_ref().map(Keystroke::unparse),
    };
    let keys = [("key", key), ("cycle_key", cycle_key)]
        .into_iter()
        .filter_map(|(name, keystroke)| Some((name, keystroke?)))
        .collect();
    Ok((dropdown, keys))
}

/// ドロップダウンの option。文字列なら value と label の両方になる。value の位置（重複のエラーに使う）も返す。
fn parse_dropdown_option(value: &Value, path: &str) -> Result<(DropdownOption, String), String> {
    match value {
        Value::String(text) => {
            let value = one_line_label(text.to_string_lossy(), path)?;
            Ok((
                DropdownOption {
                    label: value.clone(),
                    value,
                },
                path.to_string(),
            ))
        }
        Value::Table(_) => {
            let fields = Fields::of(value, path)?;
            fields.only(&["value", "label"])?;
            let value_path = format!("{path}.value");
            let value = one_line_label(fields.string("value")?, &value_path)?;
            let label = match fields.optional_string("label")? {
                Some(label) => one_line_label(label, &format!("{path}.label"))?,
                None => value.clone(),
            };
            Ok((DropdownOption { value, label }, value_path))
        }
        other => Err(format!(
            "{path}: expected a string or a table, got {}",
            lua_type_name(other)
        )),
    }
}

/// 1 行の名前（補完の候補とチップの label、ドロップダウンの id・value・label、リクエストの
/// header）。空と改行（入れると複数行になる）はエラー。
fn one_line_label(label: String, path: &str) -> Result<String, String> {
    if label.is_empty() {
        Err(format!("{path}: must not be empty"))
    } else if label.contains(['\n', '\r']) {
        Err(format!("{path}: must not contain a newline"))
    } else {
        Ok(label)
    }
}

/// `view:append(item)` の項目。
pub(super) fn parse_item(value: &Value) -> Result<ChatItem, String> {
    let path = "item";
    let fields = Fields::of(value, path)?;
    let kind = fields.string("type")?;
    let keys: &[&str] = match kind.as_str() {
        "user" => &["type", "text", "attachments"],
        "assistant" => &["type", "text"],
        "tool" => &["type", "name", "summary", "status", "output", "links"],
        "diff" => &["type", "path", "old", "new", "line", "links"],
        "todo" => &["type", "items"],
        other => {
            return Err(format!(
                "{path}.type: unknown type '{other}' (expected one of: {})",
                ITEM_TYPES.join(", ")
            ));
        }
    };
    fields.only(keys)?;
    Ok(match kind.as_str() {
        "user" => ChatItem::User(UserMessage {
            text: fields.string("text")?,
            attachments: fields.optional_strings("attachments")?.unwrap_or_default(),
        }),
        "assistant" => ChatItem::Assistant(fields.string("text")?),
        "tool" => ChatItem::Tool(ToolCall {
            name: fields.string("name")?,
            summary: fields.optional_string("summary")?,
            status: choice(
                &fields,
                "status",
                &[
                    ("running", ToolStatus::Running),
                    ("done", ToolStatus::Done),
                    ("error", ToolStatus::Error),
                ],
            )?
            .unwrap_or(ToolStatus::Running),
            output: fields.optional_string("output")?,
            links: links(&fields)?,
        }),
        "diff" => ChatItem::Diff(DiffItem {
            path: fields.string("path")?,
            old: fields.string("old")?,
            new: fields.string("new")?,
            line: line(&fields)?,
            links: links(&fields)?,
        }),
        _ => ChatItem::Todo(todo_items(&fields.required("items")?)?),
    })
}

/// todo の項目の list。
fn todo_items(value: &Value) -> Result<Vec<TodoItem>, String> {
    list(value, "item.items", "tables")?
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let path = format!("item.items[{}]", index + 1);
            let fields = Fields::of(entry, &path)?;
            fields.only(&["text", "status"])?;
            Ok(TodoItem {
                text: fields.string("text")?,
                status: choice(
                    &fields,
                    "status",
                    &[
                        ("pending", TodoStatus::Pending),
                        ("in_progress", TodoStatus::InProgress),
                        ("done", TodoStatus::Done),
                    ],
                )?
                .unwrap_or(TodoStatus::Pending),
            })
        })
        .collect()
}

/// `choices` の名前のどれかの文字列。無ければ `None`。
fn choice<T: Copy>(
    fields: &Fields,
    name: &str,
    choices: &[(&str, T)],
) -> Result<Option<T>, String> {
    let path = fields.path();
    let Some(given) = fields.optional_string(name)? else {
        return Ok(None);
    };
    choices
        .iter()
        .find(|(candidate, _)| *candidate == given)
        .map(|&(_, value)| Some(value))
        .ok_or_else(|| {
            let names: Vec<_> = choices
                .iter()
                .map(|(name, _)| format!("{name:?}"))
                .collect();
            let (last, rest) = names.split_last().expect("choices are not empty");
            format!(
                "{path}.{name}: expected {} or {last}, got {given:?}",
                rest.join(", ")
            )
        })
}

/// リンクのラベル。空の文字列と重複はエラー（`on_link` はラベルで見分ける）。
fn links(fields: &Fields) -> Result<Vec<String>, String> {
    let path = fields.path();
    let links = fields.optional_strings("links")?.unwrap_or_default();
    for (index, link) in links.iter().enumerate() {
        if link.is_empty() {
            return Err(format!("{path}.links[{}]: must not be empty", index + 1));
        }
        if links[..index].contains(link) {
            return Err(format!("{path}.links: duplicate link '{link}'"));
        }
    }
    Ok(links)
}

/// diff の `line`。既定は 1。
fn line(fields: &Fields) -> Result<u32, String> {
    let value = fields.get("line")?;
    match value {
        Value::Nil => return Ok(1),
        Value::Integer(i) => {
            if let Ok(line @ 1..) = u32::try_from(i) {
                return Ok(line);
            }
        }
        _ => {}
    }
    Err(format!(
        "{}.line: expected an integer from 1 to {}, got {}",
        fields.path(),
        u32::MAX,
        value_text(&value)
    ))
}

/// `view:set_header(header)` の見出し。`nil` なら消す。
pub(super) fn parse_header(value: &Value) -> Result<Option<Header>, String> {
    if value.is_nil() {
        return Ok(None);
    }
    let path = "header";
    let fields = Fields::of(value, path)?;
    fields.only(&["title", "directory", "branch", "context", "links"])?;
    let context = match fields.optional_number("context")? {
        Some(context) if !(0.0..=1.0).contains(&context) => {
            return Err(format!(
                "{path}.context: expected a number from 0 to 1, got {}",
                value_text(&fields.get("context")?)
            ));
        }
        context => context,
    };
    Ok(Some(Header {
        title: fields.string("title")?,
        directory: fields.optional_string("directory")?,
        branch: fields.optional_string("branch")?,
        context,
        links: links(&fields)?,
    }))
}

/// `view:set_working(working)`。`nil` なら消す。
pub(super) fn parse_working(value: &Value) -> Result<Option<Working>, String> {
    if value.is_nil() {
        return Ok(None);
    }
    let path = "working";
    let fields = Fields::of(value, path)?;
    fields.only(&["label", "detail", "elapsed"])?;
    let elapsed = match fields.optional_number("elapsed")? {
        // NaN は範囲の比較で外れる
        Some(seconds) if (0.0..=MAX_ELAPSED_SECS).contains(&seconds) => {
            Some(Duration::from_secs_f64(seconds))
        }
        Some(_) => {
            return Err(format!(
                "{path}.elapsed: expected seconds from 0 to {MAX_ELAPSED_SECS}, got {}",
                value_text(&fields.get("elapsed")?)
            ));
        }
        None => None,
    };
    Ok(Some(Working {
        label: fields.string("label")?,
        detail: fields.optional_string("detail")?,
        elapsed,
    }))
}

/// question のキー（`questions` の 1 問と、1 つのリクエストに共通）。
const QUESTION_KEYS: &[&str] = &[
    "title",
    "header",
    "description",
    "body",
    "multiple",
    "options",
];

/// `view:ask(request, callback)` のリクエスト。`questions` があれば question をタブで切り替える
/// リクエスト、無ければ 1 つのリクエスト。
pub(super) fn parse_ask_request(value: &Value) -> Result<AskRequest, String> {
    let path = "request";
    let fields = Fields::of(value, path)?;
    let questions = match fields.get("questions")? {
        Value::Nil => return parse_single_ask(&fields).map(AskRequest::One),
        questions => questions,
    };
    // ほかのキーとは一緒に書けない
    fields.only(&["questions"])?;
    let questions_path = format!("{path}.questions");
    let questions = list(&questions, &questions_path, "tables")?;
    if questions.is_empty() {
        return Err(format!(
            "{questions_path}: expected at least 1 question, got 0"
        ));
    }
    questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let path = format!("{questions_path}[{}]", index + 1);
            let fields = Fields::of(question, &path)?;
            fields.only(QUESTION_KEYS)?;
            parse_question(&fields)
        })
        .collect::<Result<_, String>>()
        .map(AskRequest::Questions)
}

/// `view:ask(request, callback)` の `questions` の無いリクエスト（`fields` はリクエストの table）。
fn parse_single_ask(fields: &Fields) -> Result<Ask, String> {
    let mut keys = QUESTION_KEYS.to_vec();
    keys.extend(["tool", "input"]);
    fields.only(&keys)?;
    Ok(Ask {
        tool: fields.optional_string("tool")?,
        input: fields.optional_string("input")?,
        ..parse_question(fields)?
    })
}

/// question のキー（`QUESTION_KEYS`）を読む。`tool` と `input` は `None`。エラーには
/// `fields` の位置を付ける。
fn parse_question(fields: &Fields) -> Result<Ask, String> {
    let path = fields.path();
    let title = fields.string("title")?;
    let options_path = format!("{path}.options");
    let options = list(&fields.required("options")?, &options_path, "tables")?;
    if !(1..=MAX_OPTIONS).contains(&options.len()) {
        return Err(format!(
            "{options_path}: expected 1 to {MAX_OPTIONS} options, got {}",
            options.len()
        ));
    }
    let options = options
        .iter()
        .enumerate()
        .map(|(index, option)| {
            let path = format!("{options_path}[{}]", index + 1);
            let fields = Fields::of(option, &path)?;
            fields.only(&["label", "message", "description"])?;
            let label = fields.string("label")?;
            let message = fields.optional_bool("message")?.unwrap_or(false);
            // 選択肢の説明は答えに直結するので、空はプラグインの間違いとして知らせる
            let description = fields.optional_string("description")?;
            if description.as_deref() == Some("") {
                return Err(format!("{path}.description: must not be empty"));
            }
            Ok(AskOption {
                label,
                message,
                description,
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(Ask {
        title,
        header: fields
            .optional_string("header")?
            .map(|header| one_line_label(header, &format!("{path}.header")))
            .transpose()?,
        tool: None,
        input: None,
        description: fields.optional_string("description")?,
        body: fields.optional_string("body")?,
        multiple: fields.optional_bool("multiple")?.unwrap_or(false),
        options,
    })
}

#[cfg(test)]
mod tests {
    use mlua::Lua;

    use super::*;
    use crate::chat::{
        AskOption, DiffItem, TodoItem, TodoStatus, ToolCall, ToolStatus, UserMessage,
    };

    /// `questions` の無いリクエスト。
    fn parse_ask(value: &Value) -> Result<Ask, String> {
        parse_ask_request(value).map(|request| match request {
            AskRequest::One(ask) => ask,
            other => panic!("expected a single request, got {other:?}"),
        })
    }

    /// `source` を評価した値で `parse` を呼ぶ。
    fn with<T>(source: &str, parse: fn(&Value) -> Result<T, String>) -> Result<T, String> {
        let lua = Lua::new();
        let value: Value = lua.load(format!("return {source}")).eval().unwrap();
        parse(&value)
    }

    fn item(source: &str) -> Result<ChatItem, String> {
        with(source, parse_item)
    }

    fn assert_err<T: std::fmt::Debug>(result: Result<T, String>, expected: &str) {
        assert_eq!(result.unwrap_err(), expected);
    }

    #[test]
    fn user_messages() {
        assert_eq!(
            item(r#"{ type = "user", text = "hi" }"#).unwrap(),
            ChatItem::User(UserMessage {
                text: "hi".into(),
                attachments: vec![],
            })
        );
        assert_eq!(
            item(r#"{ type = "user", text = "hi", attachments = { "a.rs", "b.rs" } }"#).unwrap(),
            ChatItem::User(UserMessage {
                text: "hi".into(),
                attachments: vec!["a.rs".into(), "b.rs".into()],
            })
        );
        assert_err(item(r#"{ type = "user" }"#), "item.text: missing");
        assert_err(
            item(r#"{ type = "user", text = 1 }"#),
            "item.text: expected string, got number",
        );
        assert_err(
            item(r#"{ type = "user", text = "", attachments = { 1 } }"#),
            "item.attachments[1]: expected string, got number",
        );
    }

    #[test]
    fn assistant_messages() {
        assert_eq!(
            item(r#"{ type = "assistant", text = "**hi**" }"#).unwrap(),
            ChatItem::Assistant("**hi**".into())
        );
        assert_err(
            item(r#"{ type = "assistant", text = "x", attachments = {} }"#),
            "item: unknown key 'attachments'",
        );
    }

    #[test]
    fn tool_calls() {
        assert_eq!(
            item(r#"{ type = "tool", name = "Read" }"#).unwrap(),
            ChatItem::Tool(ToolCall {
                name: "Read".into(),
                summary: None,
                status: ToolStatus::Running,
                output: None,
                links: vec![],
            })
        );
        assert_eq!(
            item(
                r#"{ type = "tool", name = "Bash", summary = "ls", status = "error",
                     output = "no such file", links = { "Open in editor" } }"#
            )
            .unwrap(),
            ChatItem::Tool(ToolCall {
                name: "Bash".into(),
                summary: Some("ls".into()),
                status: ToolStatus::Error,
                output: Some("no such file".into()),
                links: vec!["Open in editor".into()],
            })
        );
        assert_eq!(
            item(r#"{ type = "tool", name = "x", status = "done" }"#).unwrap(),
            ChatItem::Tool(ToolCall {
                name: "x".into(),
                summary: None,
                status: ToolStatus::Done,
                output: None,
                links: vec![],
            })
        );
        assert_err(
            item(r#"{ type = "tool", name = "x", status = "ok" }"#),
            r#"item.status: expected "running", "done" or "error", got "ok""#,
        );
        assert_err(
            item(r#"{ type = "tool", name = "x", status = 1 }"#),
            "item.status: expected string, got number",
        );
    }

    #[test]
    fn links_must_be_unique_and_not_empty() {
        assert_err(
            item(r#"{ type = "tool", name = "x", links = { "a", "a" } }"#),
            "item.links: duplicate link 'a'",
        );
        assert_err(
            item(r#"{ type = "tool", name = "x", links = { "" } }"#),
            "item.links[1]: must not be empty",
        );
        assert_err(
            item(r#"{ type = "tool", name = "x", links = "a" }"#),
            "item.links: expected a list of strings, got string",
        );
    }

    #[test]
    fn diffs() {
        assert_eq!(
            item(r#"{ type = "diff", path = "a.rs", old = "a", new = "b" }"#).unwrap(),
            ChatItem::Diff(DiffItem {
                path: "a.rs".into(),
                old: "a".into(),
                new: "b".into(),
                line: 1,
                links: vec![],
            })
        );
        let with_line = item(r#"{ type = "diff", path = "a", old = "", new = "", line = 131 }"#);
        assert!(matches!(
            with_line,
            Ok(ChatItem::Diff(DiffItem { line: 131, .. }))
        ));
        let max = item(r#"{ type = "diff", path = "a", old = "", new = "", line = 4294967295 }"#);
        assert!(matches!(
            max,
            Ok(ChatItem::Diff(DiffItem { line: u32::MAX, .. }))
        ));
        for (line, got) in [
            ("0", "0"),
            ("-1", "-1"),
            ("4294967296", "4294967296"),
            ("2.0", "2.0"),
            ("1.5", "1.5"),
            ("'1'", "string"),
        ] {
            assert_err(
                item(&format!(
                    r#"{{ type = "diff", path = "a", old = "", new = "", line = {line} }}"#
                )),
                &format!("item.line: expected an integer from 1 to 4294967295, got {got}"),
            );
        }
        assert_err(
            item(r#"{ type = "diff", path = "a", new = "" }"#),
            "item.old: missing",
        );
    }

    #[test]
    fn todos() {
        assert_eq!(
            item(
                r#"{ type = "todo", items = { { text = "a" }, { text = "b", status = "in_progress" },
                     { text = "c", status = "done" } } }"#
            )
            .unwrap(),
            ChatItem::Todo(vec![
                TodoItem {
                    text: "a".into(),
                    status: TodoStatus::Pending,
                },
                TodoItem {
                    text: "b".into(),
                    status: TodoStatus::InProgress,
                },
                TodoItem {
                    text: "c".into(),
                    status: TodoStatus::Done,
                },
            ])
        );
        assert_eq!(
            item(r#"{ type = "todo", items = {} }"#).unwrap(),
            ChatItem::Todo(vec![])
        );
        assert_err(
            item(r#"{ type = "todo", items = { { text = "a", status = "x" } } }"#),
            r#"item.items[1].status: expected "pending", "in_progress" or "done", got "x""#,
        );
        assert_err(
            item(r#"{ type = "todo", items = { { text = "a", foo = 1 } } }"#),
            "item.items[1]: unknown key 'foo'",
        );
        assert_err(
            item(r#"{ type = "todo", items = { "a" } }"#),
            "item.items[1]: expected a table, got string",
        );
    }

    #[test]
    fn invalid_items() {
        assert_err(item("1"), "item: expected a table, got number");
        assert_err(item("{}"), "item.type: missing");
        assert_err(
            item(r#"{ type = "card" }"#),
            "item.type: unknown type 'card' (expected one of: user, assistant, tool, diff, todo)",
        );
        assert_err(
            item(r#"{ type = "user", text = "x", foo = 1 }"#),
            "item: unknown key 'foo'",
        );
    }

    #[test]
    fn headers() {
        assert_eq!(with("nil", parse_header).unwrap(), None);
        assert_eq!(
            with(r#"{ title = "Refactor" }"#, parse_header).unwrap(),
            Some(Header {
                title: "Refactor".into(),
                directory: None,
                branch: None,
                context: None,
                links: vec![],
            })
        );
        assert_eq!(
            with(
                r#"{ title = "t", directory = "~/src", branch = "main", context = 0.38,
                     links = { "Open in TUI" } }"#,
                parse_header
            )
            .unwrap(),
            Some(Header {
                title: "t".into(),
                directory: Some("~/src".into()),
                branch: Some("main".into()),
                context: Some(0.38),
                links: vec!["Open in TUI".into()],
            })
        );
        for context in ["0", "1"] {
            let header = format!(r#"{{ title = "t", context = {context} }}"#);
            assert!(with(&header, parse_header).is_ok(), "{context}");
        }
        for (context, got) in [
            ("-0.01", "-0.01"),
            ("1.01", "1.01"),
            ("math.huge", "inf"),
            ("0/0", "NaN"),
        ] {
            assert_err(
                with(
                    &format!(r#"{{ title = "t", context = {context} }}"#),
                    parse_header,
                ),
                &format!("header.context: expected a number from 0 to 1, got {got}"),
            );
        }
        assert_err(with("{}", parse_header), "header.title: missing");
        assert_err(
            with("true", parse_header),
            "header: expected a table, got boolean",
        );
    }

    #[test]
    fn working() {
        assert_eq!(with("nil", parse_working).unwrap(), None);
        assert_eq!(
            with(
                r#"{ label = "Bash", detail = "cargo test" }"#,
                parse_working
            )
            .unwrap(),
            Some(Working {
                label: "Bash".into(),
                detail: Some("cargo test".into()),
                elapsed: None,
            })
        );
        for (elapsed, expected) in [
            ("0", Duration::ZERO),
            ("12", Duration::from_secs(12)),
            ("1.5", Duration::from_millis(1500)),
            ("604800", Duration::from_secs(604_800)),
        ] {
            let working = with(
                &format!(r#"{{ label = "x", elapsed = {elapsed} }}"#),
                parse_working,
            )
            .unwrap()
            .unwrap();
            assert_eq!(working.elapsed, Some(expected), "{elapsed}");
        }
        for (elapsed, got) in [
            ("-1", "-1"),
            ("604801", "604801"),
            ("1e300", "1e300"),
            ("math.huge", "inf"),
            ("0/0", "NaN"),
        ] {
            assert_err(
                with(
                    &format!(r#"{{ label = "x", elapsed = {elapsed} }}"#),
                    parse_working,
                ),
                &format!("working.elapsed: expected seconds from 0 to 604800, got {got}"),
            );
        }
        assert_err(with("{}", parse_working), "working.label: missing");
    }

    #[test]
    fn asks() {
        assert_eq!(
            with(
                r#"{ title = "Run this command?", header = "Auth method",
                     tool = "Bash", input = "cargo test",
                     description = "Runs the tests",
                     options = { { label = "Allow", description = "Run it once" },
                                 { label = "Deny", message = true },
                                 { label = "Edit", description = "Change it\nthen run" } } }"#,
                parse_ask
            )
            .unwrap(),
            Ask {
                title: "Run this command?".into(),
                header: Some("Auth method".into()),
                tool: Some("Bash".into()),
                input: Some("cargo test".into()),
                description: Some("Runs the tests".into()),
                body: None,
                multiple: false,
                options: vec![
                    AskOption {
                        label: "Allow".into(),
                        message: false,
                        description: Some("Run it once".into()),
                    },
                    AskOption {
                        label: "Deny".into(),
                        message: true,
                        description: None,
                    },
                    AskOption {
                        label: "Edit".into(),
                        message: false,
                        description: Some("Change it\nthen run".into()),
                    },
                ],
            }
        );
        let nine = (1..=9)
            .map(|i| format!(r#"{{ label = "{i}" }}"#))
            .collect::<Vec<_>>()
            .join(", ");
        let ask = with(
            &format!(r#"{{ title = "t", options = {{ {nine} }} }}"#),
            parse_ask,
        );
        assert_eq!(ask.unwrap().options.len(), 9);
        let ten = format!(r#"{nine}, {{ label = "10" }}"#);
        assert_err(
            with(
                &format!(r#"{{ title = "t", options = {{ {ten} }} }}"#),
                parse_ask,
            ),
            "request.options: expected 1 to 9 options, got 10",
        );
        assert_err(
            with(r#"{ title = "t", options = {} }"#, parse_ask),
            "request.options: expected 1 to 9 options, got 0",
        );
        assert_err(
            with(r#"{ title = "t", options = { {} } }"#, parse_ask),
            "request.options[1].label: missing",
        );
        assert_err(
            with(
                r#"{ title = "t", options = { { label = "a", message = 1 } } }"#,
                parse_ask,
            ),
            "request.options[1].message: expected boolean, got number",
        );
        assert_err(
            with(
                r#"{ title = "t", options = { { label = "a", description = 1 } } }"#,
                parse_ask,
            ),
            "request.options[1].description: expected string, got number",
        );
        assert_err(
            with(
                r#"{ title = "t", options = { { label = "a" }, { label = "b", description = "" } } }"#,
                parse_ask,
            ),
            "request.options[2].description: must not be empty",
        );
        // 選択肢ごとの preview はまだ無い
        assert_err(
            with(
                r#"{ title = "t", options = { { label = "a", preview = "x" } } }"#,
                parse_ask,
            ),
            "request.options[1]: unknown key 'preview'",
        );
        assert_err(
            with(r#"{ options = { { label = "a" } } }"#, parse_ask),
            "request.title: missing",
        );
        assert_err(
            with(
                r#"{ title = "t", options = { { label = "a" } }, x = 1 }"#,
                parse_ask,
            ),
            "request: unknown key 'x'",
        );
    }

    #[test]
    fn ask_headers() {
        let header = |source: &str| with(source, parse_ask).map(|ask| ask.header);
        assert_eq!(
            header(r#"{ title = "t", options = { { label = "a" } } }"#),
            Ok(None)
        );
        // 空白だけはチップの label と同じく許す
        assert_eq!(
            header(r#"{ title = "t", header = " ", options = { { label = "a" } } }"#),
            Ok(Some(" ".into()))
        );
        assert_err(
            header(r#"{ title = "t", header = 1, options = { { label = "a" } } }"#),
            "request.header: expected string, got number",
        );
        assert_err(
            header(r#"{ title = "t", header = "", options = { { label = "a" } } }"#),
            "request.header: must not be empty",
        );
        assert_err(
            header(r#"{ title = "t", header = "a\nb", options = { { label = "a" } } }"#),
            "request.header: must not contain a newline",
        );
        assert_err(
            header(r#"{ title = "t", header = "a\rb", options = { { label = "a" } } }"#),
            "request.header: must not contain a newline",
        );
    }

    #[test]
    fn ask_bodies() {
        let body = |source: &str| with(source, parse_ask).map(|ask| ask.body);
        assert_eq!(
            body(r##"{ title = "t", body = "# Plan\n- step", options = { { label = "a" } } }"##),
            Ok(Some("# Plan\n- step".into()))
        );
        // 空は description と同じく許し、何も描かない
        assert_eq!(
            body(r#"{ title = "t", body = "", options = { { label = "a" } } }"#),
            Ok(Some(String::new()))
        );
        assert_eq!(
            body(r#"{ title = "t", options = { { label = "a" } } }"#),
            Ok(None)
        );
        assert_err(
            with(
                r#"{ title = "t", body = 1, options = { { label = "a" } } }"#,
                parse_ask,
            ),
            "request.body: expected string, got number",
        );
    }

    #[test]
    fn multiple_asks() {
        let multiple = |source: &str| with(source, parse_ask).map(|ask| ask.multiple);
        assert_eq!(
            multiple(r#"{ title = "t", multiple = true, options = { { label = "a" } } }"#),
            Ok(true)
        );
        assert_eq!(
            multiple(r#"{ title = "t", multiple = false, options = { { label = "a" } } }"#),
            Ok(false)
        );
        assert_eq!(
            multiple(r#"{ title = "t", options = { { label = "a" } } }"#),
            Ok(false)
        );
        assert_err(
            multiple(r#"{ title = "t", multiple = 1, options = { { label = "a" } } }"#),
            "request.multiple: expected boolean, got number",
        );
    }

    #[test]
    fn ask_requests_with_and_without_questions() {
        let request = |source: &str| with(source, parse_ask_request);
        // `questions` が無ければ今までの 1 つのリクエスト
        let single = r#"{ title = "t", tool = "Bash", options = { { label = "a" } } }"#;
        assert_eq!(
            request(single),
            Ok(AskRequest::One(Ask {
                tool: Some("Bash".into()),
                ..with(
                    r#"{ title = "t", options = { { label = "a" } } }"#,
                    parse_ask
                )
                .unwrap()
            }))
        );
        assert_err(
            request(r#"{ title = "t", options = {} }"#),
            "request.options: expected 1 to 9 options, got 0",
        );
        let question = |title: &str, header: Option<&str>, labels: &[&str]| Ask {
            title: title.into(),
            header: header.map(Into::into),
            tool: None,
            input: None,
            description: None,
            body: None,
            multiple: false,
            options: labels
                .iter()
                .map(|label| AskOption {
                    label: (*label).into(),
                    message: false,
                    description: None,
                })
                .collect(),
        };
        assert_eq!(
            request(
                r##"{ questions = {
                      { header = "Color", title = "Which color?",
                        options = { { label = "Red" }, { label = "Blue" } } },
                      { title = "Which fruit?", description = "Pick some", body = "# Fruit",
                        multiple = true,
                        options = { { label = "Apple", description = "Red" },
                                    { label = "Other", message = true } } },
                    } }"##
            ),
            Ok(AskRequest::Questions(vec![
                question("Which color?", Some("Color"), &["Red", "Blue"]),
                Ask {
                    description: Some("Pick some".into()),
                    body: Some("# Fruit".into()),
                    multiple: true,
                    options: vec![
                        AskOption {
                            label: "Apple".into(),
                            message: false,
                            description: Some("Red".into()),
                        },
                        AskOption {
                            label: "Other".into(),
                            message: true,
                            description: None,
                        },
                    ],
                    ..question("Which fruit?", None, &[])
                },
            ]))
        );
        // 1 問だけでも questions のリクエスト
        assert_eq!(
            request(r#"{ questions = { { title = "q", options = { { label = "a" } } } } }"#),
            Ok(AskRequest::Questions(vec![question("q", None, &["a"])]))
        );
        let one = r#"{ title = "q", options = { { label = "a" } } }"#;
        assert_err(
            request(r#"{ questions = {} }"#),
            "request.questions: expected at least 1 question, got 0",
        );
        assert_err(
            request(r#"{ questions = "x" }"#),
            "request.questions: expected a list of tables, got string",
        );
        assert_err(
            request(r#"{ questions = { "x" } }"#),
            "request.questions[1]: expected a table, got string",
        );
        // questions は 1 つのリクエストのキーと一緒に書けない
        assert_err(
            request(&format!(r#"{{ title = "t", questions = {{ {one} }} }}"#)),
            "request: unknown key 'title'",
        );
        // question には tool と input が無い
        for key in ["tool", "input"] {
            assert_err(
                request(&format!(
                    r#"{{ questions = {{ {one}, {{ title = "q", {key} = "x", options = {{ {{ label = "a" }} }} }} }} }}"#
                )),
                &format!("request.questions[2]: unknown key '{key}'"),
            );
        }
        // question の中のエラーは位置を付けて知らせる
        assert_err(
            request(&format!(
                r#"{{ questions = {{ {one}, {{ title = "q", options = {{}} }} }} }}"#
            )),
            "request.questions[2].options: expected 1 to 9 options, got 0",
        );
        assert_err(
            request(&format!(
                r#"{{ questions = {{ {one}, {{ title = "q", header = "a\nb", options = {{ {{ label = "a" }} }} }} }} }}"#
            )),
            "request.questions[2].header: must not contain a newline",
        );
        assert_err(
            request(&format!(
                r#"{{ questions = {{ {one}, {{ options = {{ {{ label = "a" }} }} }} }} }}"#
            )),
            "request.questions[2].title: missing",
        );
        assert_err(
            request(&format!(
                r#"{{ questions = {{ {one}, {{ title = "q", options = {{ {{ label = "a", description = "" }} }} }} }} }}"#
            )),
            "request.questions[2].options[1].description: must not be empty",
        );
    }

    fn completion_item(label: &str, detail: Option<&str>) -> CompletionItem {
        CompletionItem {
            label: label.into(),
            detail: detail.map(Into::into),
        }
    }

    #[test]
    fn triggers() {
        assert_eq!(with(r#""/""#, parse_trigger), Ok(Trigger::Command));
        assert_eq!(with(r#""@""#, parse_trigger), Ok(Trigger::File));
        assert_eq!(
            with(r#""x""#, parse_trigger).unwrap_err(),
            r#"trigger: expected "/" or "@", got "x""#
        );
        assert_eq!(
            with("{}", parse_trigger).unwrap_err(),
            r#"trigger: expected "/" or "@", got table"#
        );
    }

    #[test]
    fn completion_items() {
        assert_eq!(
            with(
                r#"{ { label = "compact", detail = "Summarize" }, "review", { label = "x" } }"#,
                parse_completion_items
            ),
            Ok(vec![
                completion_item("compact", Some("Summarize")),
                completion_item("review", None),
                completion_item("x", None),
            ])
        );
        assert_eq!(with("nil", parse_completion_items), Ok(vec![]));
        assert_eq!(with("{}", parse_completion_items), Ok(vec![]));
        for (source, expected) in [
            (
                r#""a""#,
                "items: expected a list of strings or tables, got string",
            ),
            (
                r#"{ x = "a" }"#,
                "items: expected a list of strings or tables, got a table with key 'x'",
            ),
            (
                r#"{ 1 }"#,
                "items[1]: expected a string or a table, got number",
            ),
            (r#"{ "" }"#, "items[1]: must not be empty"),
            (r#"{ "a\nb" }"#, "items[1]: must not contain a newline"),
            (
                r#"{ "a", { label = "" } }"#,
                "items[2].label: must not be empty",
            ),
            (
                r#"{ { label = "a\nb" } }"#,
                "items[1].label: must not contain a newline",
            ),
            (r#"{ {} }"#, "items[1].label: missing"),
            (
                r#"{ { label = "a", detail = 1 } }"#,
                "items[1].detail: expected string, got number",
            ),
            (
                r#"{ { label = "a", insert = "b" } }"#,
                "items[1]: unknown key 'insert'",
            ),
        ] {
            assert_eq!(
                with(source, parse_completion_items).unwrap_err(),
                expected,
                "{source}"
            );
        }
    }

    fn attachment(label: &str, value: &str) -> Attachment {
        Attachment {
            label: label.into(),
            value: value.into(),
        }
    }

    #[test]
    fn attachments_are_strings_or_tables() {
        for (source, expected) in [
            (r#""main.rs""#, attachment("main.rs", "main.rs")),
            (r#"{ label = "main.rs" }"#, attachment("main.rs", "main.rs")),
            (
                r#"{ label = "main.rs:3-5", value = "src/main.rs#L3-5" }"#,
                attachment("main.rs:3-5", "src/main.rs#L3-5"),
            ),
            // 空の value は空のまま（label で埋めない）
            (r#"{ label = "x", value = "" }"#, attachment("x", "")),
            // value は改行を含んでよい（ペインの出力など）
            (
                r#"{ label = "output", value = "a\nb" }"#,
                attachment("output", "a\nb"),
            ),
        ] {
            assert_eq!(with(source, parse_attachment), Ok(expected), "{source}");
        }
    }

    #[test]
    fn bad_attachments_are_errors() {
        for (source, expected) in [
            ("nil", "attachment: expected a string or a table, got nil"),
            ("1", "attachment: expected a string or a table, got number"),
            (r#""""#, "attachment: must not be empty"),
            (r#""a\nb""#, "attachment: must not contain a newline"),
            (r#""a\rb""#, "attachment: must not contain a newline"),
            ("{}", "attachment.label: missing"),
            (r#"{ label = "" }"#, "attachment.label: must not be empty"),
            (
                r#"{ label = "a\nb" }"#,
                "attachment.label: must not contain a newline",
            ),
            (
                r#"{ label = "a", value = 1 }"#,
                "attachment.value: expected string, got number",
            ),
            (
                r#"{ label = "a", path = "b" }"#,
                "attachment: unknown key 'path'",
            ),
        ] {
            assert_eq!(
                with(source, parse_attachment).unwrap_err(),
                expected,
                "{source}"
            );
        }
    }

    fn dropdown(id: &str, options: &[(&str, &str)], selected: usize) -> Dropdown {
        Dropdown {
            id: id.into(),
            options: options
                .iter()
                .map(|&(value, label)| DropdownOption {
                    value: value.into(),
                    label: label.into(),
                })
                .collect(),
            selected,
            key: None,
            cycle_key: None,
        }
    }

    #[test]
    fn dropdowns_take_keys() {
        let keystroke = |text: &str| Some(text.to_string());
        assert_eq!(
            with(
                r#"{
                  { id = "mode", options = { "default", "plan" }, cycle_key = "shift-tab" },
                  { id = "model", options = { "opus" }, key = "alt-p", cycle_key = "ctrl-shift-m" },
                }"#,
                parse_dropdowns
            ),
            Ok(vec![
                Dropdown {
                    cycle_key: keystroke("shift-tab"),
                    ..dropdown("mode", &[("default", "default"), ("plan", "plan")], 0)
                },
                Dropdown {
                    key: keystroke("alt-p"),
                    cycle_key: keystroke("ctrl-shift-m"),
                    ..dropdown("model", &[("opus", "opus")], 0)
                },
            ])
        );
    }

    #[test]
    fn dropdowns_are_lists_of_options() {
        assert_eq!(
            with(
                r#"{
                  { id = "mode", selected = "acceptEdits", options = {
                      { value = "default", label = "Ask before edits" },
                      { value = "acceptEdits", label = "Edit automatically" },
                      { value = "plan" },
                      "bypass",
                  } },
                  { id = "model", options = { "opus", { value = "sonnet", label = "opus" } } },
                }"#,
                parse_dropdowns
            ),
            Ok(vec![
                dropdown(
                    "mode",
                    &[
                        ("default", "Ask before edits"),
                        ("acceptEdits", "Edit automatically"),
                        ("plan", "plan"),
                        ("bypass", "bypass"),
                    ],
                    1
                ),
                // selected を省くと先頭。label は重複してよい
                dropdown("model", &[("opus", "opus"), ("sonnet", "opus")], 0),
            ])
        );
        assert_eq!(with("nil", parse_dropdowns), Ok(vec![]));
        assert_eq!(with("{}", parse_dropdowns), Ok(vec![]));
    }

    #[test]
    fn bad_dropdowns_are_errors() {
        for (source, expected) in [
            ("1", "dropdowns: expected a list of tables, got number"),
            (
                "{ x = 1 }",
                "dropdowns: expected a list of tables, got a table with key 'x'",
            ),
            (r#"{ "a" }"#, "dropdowns[1]: expected a table, got string"),
            (
                r#"{ { id = "a", options = { "x" }, label = "A" } }"#,
                "dropdowns[1]: unknown key 'label'",
            ),
            (r#"{ { options = { "x" } } }"#, "dropdowns[1].id: missing"),
            (
                r#"{ { id = 1, options = { "x" } } }"#,
                "dropdowns[1].id: expected string, got number",
            ),
            (
                r#"{ { id = "", options = { "x" } } }"#,
                "dropdowns[1].id: must not be empty",
            ),
            (
                r#"{ { id = "a\nb", options = { "x" } } }"#,
                "dropdowns[1].id: must not contain a newline",
            ),
            (
                r#"{ { id = "a", options = { "x" } }, { id = "a", options = { "y" } } }"#,
                "dropdowns[2].id: 'a' is already used",
            ),
            (r#"{ { id = "a" } }"#, "dropdowns[1].options: missing"),
            (
                r#"{ { id = "a", options = {} } }"#,
                "dropdowns[1].options: must not be empty",
            ),
            (
                r#"{ { id = "a", options = "x" } }"#,
                "dropdowns[1].options: expected a list of strings or tables, got string",
            ),
            (
                r#"{ { id = "a", options = { y = "x" } } }"#,
                "dropdowns[1].options: expected a list of strings or tables, got a table with key 'y'",
            ),
            (
                r#"{ { id = "a", options = { 1 } } }"#,
                "dropdowns[1].options[1]: expected a string or a table, got number",
            ),
            (
                r#"{ { id = "a", options = { { value = "x", detail = "y" } } } }"#,
                "dropdowns[1].options[1]: unknown key 'detail'",
            ),
            (
                r#"{ { id = "a", options = { { label = "x" } } } }"#,
                "dropdowns[1].options[1].value: missing",
            ),
            (
                r#"{ { id = "a", options = { "" } } }"#,
                "dropdowns[1].options[1]: must not be empty",
            ),
            (
                r#"{ { id = "a", options = { "x\ny" } } }"#,
                "dropdowns[1].options[1]: must not contain a newline",
            ),
            (
                r#"{ { id = "a", options = { { value = "x\ry" } } } }"#,
                "dropdowns[1].options[1].value: must not contain a newline",
            ),
            (
                r#"{ { id = "a", options = { { value = "x", label = "" } } } }"#,
                "dropdowns[1].options[1].label: must not be empty",
            ),
            (
                r#"{ { id = "a", options = { { value = "x", label = "a\nb" } } } }"#,
                "dropdowns[1].options[1].label: must not contain a newline",
            ),
            (
                r#"{ { id = "a", options = { "x", { value = "x", label = "X" } } } }"#,
                "dropdowns[1].options[2].value: 'x' is already used",
            ),
            (
                r#"{ { id = "a", options = { "x" }, selected = 1 } }"#,
                "dropdowns[1].selected: expected string, got number",
            ),
            (
                r#"{ { id = "a", options = { "x" }, selected = "y" } }"#,
                "dropdowns[1].selected: 'y' is not one of the options",
            ),
            (
                r#"{ { id = "a", options = { "x" }, key = 1 } }"#,
                "dropdowns[1].key: expected string, got number",
            ),
            (
                r#"{ { id = "a", options = { "x" }, key = "" } }"#,
                "dropdowns[1].key: invalid key \"\"",
            ),
            (
                r#"{ { id = "a", options = { "x" }, cycle_key = "ctrl-" } }"#,
                "dropdowns[1].cycle_key: invalid key \"ctrl-\"",
            ),
            (
                r#"{ { id = "a", options = { "x" }, key = "<prefix>m" } }"#,
                "dropdowns[1].key: a key after the prefix is not allowed",
            ),
            (
                r#"{ { id = "a", options = { "x" }, key = "alt-m", cycle_key = "alt-m" } }"#,
                "dropdowns[1].cycle_key: 'alt-m' is already used",
            ),
            (
                r#"{ { id = "a", options = { "x" }, cycle_key = "shift-tab" },
                     { id = "b", options = { "y" }, key = "shift-tab" } }"#,
                "dropdowns[2].key: 'shift-tab' is already used",
            ),
        ] {
            assert_eq!(
                with(source, parse_dropdowns).unwrap_err(),
                expected,
                "{source}"
            );
        }
    }
}
