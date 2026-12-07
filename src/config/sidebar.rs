//! `kugutsu.sidebar`。右サイドバーのセクションを Lua から書き換える。
//!
//! `kugutsu.action` と違ってキューに積まず、その場で [`Sidebar`] に書き込む。

use std::cell::RefCell;
use std::rc::Rc;

use mlua::{Lua, Table, Value};

use super::fields::{Fields, field, key_text, list, value_text};
use super::lua::lua_type_name;
use crate::icons::Icon;
use crate::sidebar::{Bar, Body, Event, Item, Section, Sidebar, ThemeColor};

/// `event` の `icon` に指定できる名前。UI の内部のアイコンは公開しない。
const EVENT_ICONS: &[(&str, Icon)] = &[
    ("dot", Icon::Dot),
    ("circle", Icon::Circle),
    ("check", Icon::Check),
    ("alert", Icon::Alert),
    ("agent", Icon::Agent),
    ("skill", Icon::Skill),
    ("compact", Icon::Compact),
    ("terminal", Icon::Terminal),
    ("chat", Icon::Chat),
];

/// `color` に指定できる名前。hex ではなく名前なので、ユーザーのテーマに従う。
const COLORS: &[(&str, ThemeColor)] = &[
    ("red", ThemeColor::Red),
    ("green", ThemeColor::Green),
    ("yellow", ThemeColor::Yellow),
    ("blue", ThemeColor::Blue),
    ("magenta", ThemeColor::Magenta),
    ("cyan", ThemeColor::Cyan),
    ("accent", ThemeColor::Accent),
    ("error", ThemeColor::Error),
    ("chart_highlight", ThemeColor::ChartHighlight),
];

/// Lua の関数とビューが共有するサイドバー。Lua の値は持たないので循環参照にならない。
pub type SharedSidebar = Rc<RefCell<Sidebar>>;

/// id だけを取る関数（`del` / `toggle` / `show` / `hide`）。
type Change = fn(&mut Sidebar, &str) -> bool;

/// `kugutsu.sidebar.*` の Rust 側の関数を名前で引ける table。
/// どれも不正な引数ならエラーメッセージを返す（PRELUDE でエラーにする）。
pub fn functions(lua: &Lua, sidebar: &SharedSidebar) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    let target = Rc::clone(sidebar);
    let set = lua.create_function(move |_, (id, opts): (Value, Value)| {
        Ok(parse_section(&id, &opts)
            .map(|section| target.borrow_mut().set(section))
            .map_err(|reason| format!("kugutsu.sidebar.set: {reason}"))
            .err())
    })?;
    table.set("set", set)?;
    let changes: [(&str, Change); 4] = [
        ("del", Sidebar::del),
        ("toggle", Sidebar::toggle),
        ("show", Sidebar::show),
        ("hide", Sidebar::hide),
    ];
    for (name, change) in changes {
        let target = Rc::clone(sidebar);
        let function = lua.create_function(move |_, id: Value| {
            Ok(apply(&mut target.borrow_mut(), &id, change)
                .map_err(|reason| format!("kugutsu.sidebar.{name}: {reason}"))
                .err())
        })?;
        table.set(name, function)?;
    }
    Ok(table)
}

fn apply(sidebar: &mut Sidebar, id: &Value, change: Change) -> Result<(), String> {
    let id = section_id(id)?;
    if change(sidebar, &id) {
        Ok(())
    } else {
        Err(format!("no section '{id}'"))
    }
}

/// 空でない文字列の id。
fn section_id(id: &Value) -> Result<String, String> {
    let expected = "id: expected a non-empty string";
    match id {
        Value::String(text) if text.as_bytes().is_empty() => {
            Err(format!("{expected}, got an empty string"))
        }
        Value::String(text) => Ok(text.to_string_lossy()),
        other => Err(format!("{expected}, got {}", lua_type_name(other))),
    }
}

/// `kugutsu.sidebar.set(id, { title = ..., lines = { ... } })` の引数。
fn parse_section(id: &Value, opts: &Value) -> Result<Section, String> {
    let id = section_id(id)?;
    let error = |reason: String| format!("{id}: {reason}");
    let Value::Table(opts) = opts else {
        return Err(error(format!(
            "expected a table, got {}",
            lua_type_name(opts)
        )));
    };
    for pair in opts.pairs::<Value, Value>() {
        let (key, _) = pair.map_err(|err| error(err.to_string()))?;
        match key {
            Value::String(ref name)
                if matches!(&*name.as_bytes(), b"title" | b"lines" | b"items") => {}
            other => return Err(error(format!("unknown key '{}'", key_text(&other)))),
        }
    }
    let title = match field(opts, "title").map_err(error)? {
        Value::String(text) => text.to_string_lossy(),
        other => {
            return Err(error(format!(
                "title: expected string, got {}",
                lua_type_name(&other)
            )));
        }
    };
    let get = |name: &str| {
        opts.raw_get::<Value>(name)
            .map_err(|err| error(err.to_string()))
    };
    let body = match (get("lines")?, get("items")?) {
        (Value::Nil, Value::Nil) => return Err(error("lines or items: missing".into())),
        (Value::Nil, items) => Body::Items(parse_items(&items, "items", false).map_err(error)?),
        (lines_value, Value::Nil) => Body::Lines(lines(&lines_value).map_err(error)?),
        _ => {
            return Err(error("expected either lines or items, got both".into()));
        }
    };
    Ok(Section { id, title, body })
}

/// `items` の list。`path` はエラーメッセージに出す位置（`items` や `items[1].items`）。
/// `in_card` なら card の中なので、card をエラーにする。
fn parse_items(value: &Value, path: &str, in_card: bool) -> Result<Vec<Item>, String> {
    list(value, path, "items")?
        .iter()
        .enumerate()
        .map(|(index, item)| parse_item(item, &format!("{path}[{}]", index + 1), in_card))
        .collect()
}

/// `items` の 1 項目。
fn parse_item(value: &Value, path: &str, in_card: bool) -> Result<Item, String> {
    let fields = Fields::of(value, path)?;
    let kind = fields.string("type")?;
    let keys: &[&str] = match kind.as_str() {
        "card" if in_card => return Err(format!("{path}: a card cannot contain a card")),
        "card" => &["type", "items"],
        "stat" => &["type", "label", "value", "note"],
        "heading" => &["type", "text", "value"],
        "bars" => &["type", "bars", "highlight"],
        "text" => &["type", "text"],
        "event" => &["type", "label", "text", "time", "icon", "color"],
        other => return Err(format!("{path}.type: unknown type '{other}'")),
    };
    fields.only(keys)?;
    Ok(match kind.as_str() {
        "card" => Item::Card(parse_items(
            &fields.required("items")?,
            &format!("{path}.items"),
            true,
        )?),
        "stat" => Item::Stat {
            label: fields.string("label")?,
            value: fields.string("value")?,
            note: fields.optional_string("note")?,
        },
        "heading" => Item::Heading {
            text: fields.string("text")?,
            value: fields.optional_string("value")?,
        },
        "bars" => {
            let bars_path = format!("{path}.bars");
            let bars = list(&fields.required("bars")?, &bars_path, "bars")?
                .iter()
                .enumerate()
                .map(|(index, bar)| parse_bar(bar, &format!("{bars_path}[{}]", index + 1)))
                .collect::<Result<Vec<_>, _>>()?;
            let highlight = match fields.get("highlight")? {
                Value::Nil => None,
                Value::Integer(i) if i >= 1 && i as usize <= bars.len() => Some(i as usize),
                other => {
                    return Err(format!(
                        "{path}.highlight: expected an integer from 1 to {}, got {}",
                        bars.len(),
                        value_text(&other)
                    ));
                }
            };
            Item::Bars { bars, highlight }
        }
        "event" => Item::Event(parse_event(&fields)?),
        _ => Item::Text(fields.string("text")?),
    })
}

/// `event` の項目。キーは確かめ済み。
fn parse_event(fields: &Fields) -> Result<Event, String> {
    let path = fields.path();
    let label = fields.string("label")?;
    if label.is_empty() {
        return Err(format!(
            "{path}.label: expected a non-empty string, got an empty string"
        ));
    }
    Ok(Event {
        label,
        text: fields.optional_string("text")?,
        time: fields.optional_string("time")?,
        icon: optional_named(fields, "icon", EVENT_ICONS)?,
        color: optional_named(fields, "color", COLORS)?,
    })
}

/// キー `key` の名前を `table` から引く。無ければ `None`、知らない名前ならエラー。
fn optional_named<T: Copy>(
    fields: &Fields,
    key: &str,
    table: &[(&str, T)],
) -> Result<Option<T>, String> {
    let Some(name) = fields.optional_string(key)? else {
        return Ok(None);
    };
    table
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|&(_, value)| Some(value))
        .ok_or_else(|| {
            let names: Vec<_> = table.iter().map(|(name, _)| *name).collect();
            format!(
                "{}.{key}: unknown {key} '{name}' (expected one of: {})",
                fields.path(),
                names.join(", ")
            )
        })
}

/// 横棒グラフの 1 本。
fn parse_bar(value: &Value, path: &str) -> Result<Bar, String> {
    let fields = Fields::of(value, path)?;
    // 以前から bar の `type` は黙って許している
    fields.only(&["type", "label", "value", "text"])?;
    let label = fields.string("label")?;
    let number = match fields.required("value")? {
        Value::Integer(i) => Some(i as f64),
        Value::Number(n) => Some(n),
        _ => None,
    };
    let value = match number {
        Some(n) if n.is_finite() && n >= 0.0 => n,
        _ => {
            return Err(format!(
                "{path}.value: expected a non-negative finite number, got {}",
                value_text(&fields.get("value")?)
            ));
        }
    };
    Ok(Bar {
        label,
        value,
        text: fields.optional_string("text")?,
    })
}

/// 文字列の list。
fn lines(value: &Value) -> Result<Vec<String>, String> {
    list(value, "lines", "strings")?
        .into_iter()
        .enumerate()
        .map(|(index, line)| match line {
            Value::String(text) => Ok(text.to_string_lossy()),
            other => Err(format!(
                "lines[{}]: expected string, got {}",
                index + 1,
                lua_type_name(&other)
            )),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use crate::config::{Loaded, evaluate};
    use crate::icons::Icon;
    use crate::sidebar::{Bar, Body, Event, Item, Section, ThemeColor};

    fn eval(source: &str) -> Loaded {
        evaluate(source, "init.lua")
    }

    fn sections(loaded: &Loaded) -> Vec<Section> {
        let runtime = loaded.runtime.as_ref().expect("runtime");
        runtime.sidebar().borrow().visible().cloned().collect()
    }

    fn section(id: &str, title: &str, lines: &[&str]) -> Section {
        Section {
            id: id.into(),
            title: title.into(),
            body: Body::Lines(lines.iter().map(|line| line.to_string()).collect()),
        }
    }

    #[test]
    fn set_accepts_items() {
        let loaded = eval(
            r#"kugutsu.sidebar.set("ccusage", {
              title = "ccusage",
              items = {
                { type = "card", items = {
                  { type = "stat", label = "TODAY", value = "$12.51", note = "-$14.95" },
                  { type = "stat", label = "MONTH", value = "$500" },
                } },
                { type = "card", items = {
                  { type = "heading", text = "LAST 3 MONTHS", value = "$559.75" },
                  { type = "heading", text = "NO VALUE" },
                  { type = "bars", highlight = 2, bars = {
                    { label = "Sep", value = 0, text = "$0.00" },
                    { label = "Oct", value = 49.5 },
                  } },
                } },
                { type = "bars", bars = {} },
                { type = "text", text = "updated" },
              },
            })"#,
        );
        assert_eq!(loaded.errors, Vec::<String>::new());
        let some = |text: &str| Some(text.to_string());
        assert_eq!(
            sections(&loaded),
            [Section {
                id: "ccusage".into(),
                title: "ccusage".into(),
                body: Body::Items(vec![
                    Item::Card(vec![
                        Item::Stat {
                            label: "TODAY".into(),
                            value: "$12.51".into(),
                            note: some("-$14.95"),
                        },
                        Item::Stat {
                            label: "MONTH".into(),
                            value: "$500".into(),
                            note: None,
                        },
                    ]),
                    Item::Card(vec![
                        Item::Heading {
                            text: "LAST 3 MONTHS".into(),
                            value: some("$559.75"),
                        },
                        Item::Heading {
                            text: "NO VALUE".into(),
                            value: None,
                        },
                        Item::Bars {
                            bars: vec![
                                Bar {
                                    label: "Sep".into(),
                                    value: 0.0,
                                    text: some("$0.00"),
                                },
                                Bar {
                                    label: "Oct".into(),
                                    value: 49.5,
                                    text: None,
                                },
                            ],
                            highlight: Some(2),
                        },
                    ]),
                    Item::Bars {
                        bars: vec![],
                        highlight: None,
                    },
                    Item::Text("updated".into()),
                ]),
            }]
        );
    }

    #[test]
    fn event_names_map_to_icons_and_colors() {
        assert_eq!(
            super::EVENT_ICONS,
            [
                ("dot", Icon::Dot),
                ("circle", Icon::Circle),
                ("check", Icon::Check),
                ("alert", Icon::Alert),
                ("agent", Icon::Agent),
                ("skill", Icon::Skill),
                ("compact", Icon::Compact),
                ("terminal", Icon::Terminal),
                ("chat", Icon::Chat),
            ]
        );
        assert_eq!(
            super::COLORS,
            [
                ("red", ThemeColor::Red),
                ("green", ThemeColor::Green),
                ("yellow", ThemeColor::Yellow),
                ("blue", ThemeColor::Blue),
                ("magenta", ThemeColor::Magenta),
                ("cyan", ThemeColor::Cyan),
                ("accent", ThemeColor::Accent),
                ("error", ThemeColor::Error),
                ("chart_highlight", ThemeColor::ChartHighlight),
            ]
        );
    }

    #[test]
    fn set_accepts_event_items() {
        let loaded = eval(
            r#"kugutsu.sidebar.set("timeline", {
              title = "TIMELINE",
              items = {
                { type = "event", icon = "agent", color = "magenta", label = "Agent",
                  text = "Explore: Find the hooks", time = "20:58" },
                { type = "card", items = {
                  { type = "heading", text = "kugutsu" },
                  { type = "event", label = "Bash" },
                  { type = "event", label = "Edit", text = "", time = "" },
                } },
              },
            })"#,
        );
        assert_eq!(loaded.errors, Vec::<String>::new());
        let event = |label: &str| Event {
            label: label.into(),
            text: None,
            time: None,
            icon: None,
            color: None,
        };
        assert_eq!(
            sections(&loaded),
            [Section {
                id: "timeline".into(),
                title: "TIMELINE".into(),
                body: Body::Items(vec![
                    Item::Event(Event {
                        text: Some("Explore: Find the hooks".into()),
                        time: Some("20:58".into()),
                        icon: Some(Icon::Agent),
                        color: Some(ThemeColor::Magenta),
                        ..event("Agent")
                    }),
                    Item::Card(vec![
                        Item::Heading {
                            text: "kugutsu".into(),
                            value: None,
                        },
                        Item::Event(event("Bash")),
                        Item::Event(Event {
                            text: Some(String::new()),
                            time: Some(String::new()),
                            ..event("Edit")
                        }),
                    ]),
                ]),
            }]
        );
    }

    #[test]
    fn invalid_event_items_are_errors() {
        let set = |items: &str| {
            format!(r#"kugutsu.sidebar.set("a", {{ title = "A", items = {items} }})"#)
        };
        let prefix = "kugutsu.sidebar.set: a: ";
        let icons =
            "expected one of: dot, circle, check, alert, agent, skill, compact, terminal, chat";
        let colors = "expected one of: red, green, yellow, blue, magenta, cyan, accent, error, chart_highlight";
        for (items, expected) in [
            (
                r#"{ { type = "event", label = "L", foo = "x" } }"#,
                "items[1]: unknown key 'foo'".to_string(),
            ),
            (
                r#"{ { type = "event", text = "T" } }"#,
                "items[1].label: missing".into(),
            ),
            (
                r#"{ { type = "event", label = "" } }"#,
                "items[1].label: expected a non-empty string, got an empty string".into(),
            ),
            (
                r#"{ { type = "event", label = 1 } }"#,
                "items[1].label: expected string, got number".into(),
            ),
            (
                r#"{ { type = "event", label = "L", text = 1 } }"#,
                "items[1].text: expected string, got number".into(),
            ),
            (
                r#"{ { type = "event", label = "L", time = 1 } }"#,
                "items[1].time: expected string, got number".into(),
            ),
            (
                r#"{ { type = "event", label = "L", icon = 1 } }"#,
                "items[1].icon: expected string, got number".into(),
            ),
            (
                r#"{ { type = "event", label = "L", color = 1 } }"#,
                "items[1].color: expected string, got number".into(),
            ),
            (
                r#"{ { type = "card", items = {
                  { type = "text", text = "a" },
                  { type = "text", text = "b" },
                  { type = "event", label = "L", icon = "star" },
                } } }"#,
                format!("items[1].items[3].icon: unknown icon 'star' ({icons})"),
            ),
            (
                r#"{ { type = "event", label = "L", icon = "spinner" } }"#,
                format!("items[1].icon: unknown icon 'spinner' ({icons})"),
            ),
            (
                r#"{ { type = "event", label = "L", icon = "chevron-left" } }"#,
                format!("items[1].icon: unknown icon 'chevron-left' ({icons})"),
            ),
            (
                r#"{ { type = "event", label = "L", icon = "Dot" } }"#,
                format!("items[1].icon: unknown icon 'Dot' ({icons})"),
            ),
            (
                r#"{ { type = "event", label = "L", icon = "" } }"#,
                format!("items[1].icon: unknown icon '' ({icons})"),
            ),
            (
                r#"{ { type = "event", label = "L", color = "pink" } }"#,
                format!("items[1].color: unknown color 'pink' ({colors})"),
            ),
            (
                r#"{ { type = "event", label = "L", color = "Red" } }"#,
                format!("items[1].color: unknown color 'Red' ({colors})"),
            ),
            (
                r#"{ { type = "event", label = "L", color = "" } }"#,
                format!("items[1].color: unknown color '' ({colors})"),
            ),
        ] {
            assert_error(&set(items), &format!("{prefix}{expected}"));
        }
    }

    #[test]
    fn invalid_items_are_errors() {
        let set = |items: &str| {
            format!(r#"kugutsu.sidebar.set("a", {{ title = "A", items = {items} }})"#)
        };
        let prefix = "kugutsu.sidebar.set: a: ";
        for (items, expected) in [
            (r#""x""#, "items: expected a list of items, got string"),
            (
                r#"{ n = 1 }"#,
                "items: expected a list of items, got a table with key 'n'",
            ),
            (r#"{ "x" }"#, "items[1]: expected a table, got string"),
            (r#"{ {} }"#, "items[1].type: missing"),
            (
                r#"{ { type = 1 } }"#,
                "items[1].type: expected string, got number",
            ),
            (
                r#"{ { type = "pie" } }"#,
                "items[1].type: unknown type 'pie'",
            ),
            (
                r#"{ { type = "text", text = "x", color = "red" } }"#,
                "items[1]: unknown key 'color'",
            ),
            (r#"{ { type = "text" } }"#, "items[1].text: missing"),
            (
                r#"{ { type = "text", text = 1 } }"#,
                "items[1].text: expected string, got number",
            ),
            (
                r#"{ { type = "stat", label = "L" } }"#,
                "items[1].value: missing",
            ),
            (
                r#"{ { type = "stat", label = "L", value = "V", note = 1 } }"#,
                "items[1].note: expected string, got number",
            ),
            (
                r#"{ { type = "heading", text = "T", value = 1 } }"#,
                "items[1].value: expected string, got number",
            ),
            (
                r#"{ { type = "card", items = { { type = "card", items = {} } } } }"#,
                "items[1].items[1]: a card cannot contain a card",
            ),
            (
                r#"{ { type = "card", items = { { type = "text" } } } }"#,
                "items[1].items[1].text: missing",
            ),
            (r#"{ { type = "bars" } }"#, "items[1].bars: missing"),
            (
                r#"{ { type = "bars", bars = { "x" } } }"#,
                "items[1].bars[1]: expected a table, got string",
            ),
            (
                r#"{ { type = "bars", bars = { { label = "a" } } } }"#,
                "items[1].bars[1].value: missing",
            ),
            (
                r#"{ { type = "bars", bars = { { label = "a", value = "1" } } } }"#,
                "items[1].bars[1].value: expected a non-negative finite number, got string",
            ),
            (
                r#"{ { type = "bars", bars = { { label = "a", value = -1 } } } }"#,
                "items[1].bars[1].value: expected a non-negative finite number, got -1",
            ),
            (
                r#"{ { type = "bars", bars = { { label = "a", value = math.huge } } } }"#,
                "items[1].bars[1].value: expected a non-negative finite number, got inf",
            ),
            (
                r#"{ { type = "bars", bars = { { label = "a", value = 1, color = "red" } } } }"#,
                "items[1].bars[1]: unknown key 'color'",
            ),
            (
                r#"{ { type = "bars", bars = { { label = "a", value = 1, text = 1 } } } }"#,
                "items[1].bars[1].text: expected string, got number",
            ),
            (
                r#"{ { type = "bars", highlight = 2, bars = { { label = "a", value = 1 } } } }"#,
                "items[1].highlight: expected an integer from 1 to 1, got 2",
            ),
            (
                r#"{ { type = "bars", highlight = 0, bars = { { label = "a", value = 1 } } } }"#,
                "items[1].highlight: expected an integer from 1 to 1, got 0",
            ),
            (
                r#"{ { type = "bars", highlight = "1", bars = { { label = "a", value = 1 } } } }"#,
                "items[1].highlight: expected an integer from 1 to 1, got string",
            ),
        ] {
            assert_error(&set(items), &format!("{prefix}{expected}"));
        }
    }

    #[test]
    fn set_adds_and_replaces_sections() {
        let loaded = eval(
            r#"kugutsu.sidebar.set("usage", { title = "Usage", lines = { "$1.00" } })
            kugutsu.sidebar.set("git", { title = "Git", lines = {} })
            kugutsu.sidebar.set("usage", { title = "Usage", lines = { "$2.00", "today" } })"#,
        );
        assert_eq!(loaded.errors, Vec::<String>::new());
        assert_eq!(
            sections(&loaded),
            [
                section("usage", "Usage", &["$2.00", "today"]),
                section("git", "Git", &[]),
            ]
        );
    }

    #[test]
    fn del_toggle_show_and_hide_change_the_sections() {
        let loaded = eval(
            r#"kugutsu.sidebar.set("a", { title = "A", lines = {} })
            kugutsu.sidebar.set("b", { title = "B", lines = {} })
            kugutsu.sidebar.set("c", { title = "C", lines = {} })
            kugutsu.sidebar.del("a")
            kugutsu.sidebar.toggle("b")
            kugutsu.sidebar.hide("c")
            kugutsu.sidebar.show("c")"#,
        );
        assert_eq!(loaded.errors, Vec::<String>::new());
        assert_eq!(sections(&loaded), [section("c", "C", &[])]);
        let runtime = loaded.runtime.as_ref().unwrap();
        assert_eq!(
            runtime.sidebar().borrow().hidden_ids(),
            HashSet::from(["b".to_string()])
        );
    }

    #[test]
    fn can_be_called_from_a_mapped_function() {
        let loaded = eval(
            r#"kugutsu.keymap.set("<prefix>w", function()
                kugutsu.sidebar.set("a", { title = "A", lines = { "x" } })
            end)"#,
        );
        assert_eq!(sections(&loaded), []);
        let trigger = crate::tabs::prefix::Trigger::parse("<prefix>w").unwrap();
        let crate::tabs::prefix::Action::Lua(callback) =
            &loaded.config.keymap.lookup(&trigger).unwrap().action
        else {
            panic!("not a Lua function");
        };
        assert_eq!(callback.call(), Ok(vec![]));
        assert_eq!(sections(&loaded), [section("a", "A", &["x"])]);
    }

    /// エラーが 1 つだけ起き、`init.lua:1: {expected}` を含み、セクションは変わらない。
    fn assert_error(source: &str, expected: &str) {
        let source =
            format!(r#"kugutsu.sidebar.set("keep", {{ title = "Keep", lines = {{}} }}) {source}"#);
        let loaded = eval(&source);
        assert_eq!(loaded.errors.len(), 1, "{source}: {:?}", loaded.errors);
        let expected = format!("init.lua:1: {expected}");
        assert!(
            loaded.errors[0].contains(&expected),
            "{source}: {:?} does not contain {expected:?}",
            loaded.errors[0]
        );
        assert_eq!(
            sections(&loaded),
            [section("keep", "Keep", &[])],
            "{source}"
        );
    }

    #[test]
    fn invalid_sections_are_errors() {
        for (source, expected) in [
            (
                r#"kugutsu.sidebar.set(1, { title = "A", lines = {} })"#,
                "kugutsu.sidebar.set: id: expected a non-empty string, got number",
            ),
            (
                r#"kugutsu.sidebar.set("", { title = "A", lines = {} })"#,
                "kugutsu.sidebar.set: id: expected a non-empty string, got an empty string",
            ),
            (
                r#"kugutsu.sidebar.set("a", "x")"#,
                "kugutsu.sidebar.set: a: expected a table, got string",
            ),
            (
                r#"kugutsu.sidebar.set("a", { lines = {} })"#,
                "kugutsu.sidebar.set: a: title: missing",
            ),
            (
                r#"kugutsu.sidebar.set("a", { title = 1, lines = {} })"#,
                "kugutsu.sidebar.set: a: title: expected string, got number",
            ),
            (
                r#"kugutsu.sidebar.set("a", { title = "A" })"#,
                "kugutsu.sidebar.set: a: lines or items: missing",
            ),
            (
                r#"kugutsu.sidebar.set("a", { title = "A", lines = {}, items = {} })"#,
                "kugutsu.sidebar.set: a: expected either lines or items, got both",
            ),
            (
                r#"kugutsu.sidebar.set("a", { title = "A", lines = "x" })"#,
                "kugutsu.sidebar.set: a: lines: expected a list of strings, got string",
            ),
            (
                r#"kugutsu.sidebar.set("a", { title = "A", lines = { "x", 2 } })"#,
                "kugutsu.sidebar.set: a: lines[2]: expected string, got number",
            ),
            (
                r#"kugutsu.sidebar.set("a", { title = "A", lines = { "x", n = "y" } })"#,
                "kugutsu.sidebar.set: a: lines: expected a list of strings, got a table with key 'n'",
            ),
            (
                r#"kugutsu.sidebar.set("a", { title = "A", lines = {}, color = "red" })"#,
                "kugutsu.sidebar.set: a: unknown key 'color'",
            ),
            (
                r#"kugutsu.sidebar.del("nope")"#,
                "kugutsu.sidebar.del: no section 'nope'",
            ),
            (
                r#"kugutsu.sidebar.toggle("nope")"#,
                "kugutsu.sidebar.toggle: no section 'nope'",
            ),
            (
                r#"kugutsu.sidebar.show("nope")"#,
                "kugutsu.sidebar.show: no section 'nope'",
            ),
            (
                r#"kugutsu.sidebar.hide(1)"#,
                "kugutsu.sidebar.hide: id: expected a non-empty string, got number",
            ),
        ] {
            assert_error(source, expected);
        }
    }
}
