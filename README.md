<p align="center">
  <img src="assets/kugutsu.png" alt="Kugutsu" width="240">
</p>

# Kugutsu(傀儡)

## What Kugutsu?

Kugutsu is an ADE (Agentic Development Environment) written in Rust with [gpui](https://www.gpui.rs/).

It is a terminal workspace for running coding agents side by side:

- **Workspaces, tabs and panes** — group terminals into workspaces, open multiple tabs, and split panes vertically or horizontally, all driven by tmux-style prefix keys. Each workspace is named after the directory of its active pane's shell, reported with OSC 7 (e.g. `1: kugutsu`), and falls back to the directory kugutsu was launched from until the shell reports one. fish reports it by default; zsh and bash need a small prompt hook that prints `\e]7;file://$PWD\a` (percent-encoding the path if it has special characters). The host is not checked, so a directory reported over SSH stays until the local shell reports again.
- **Agent sidebar** — detects coding agents running in each terminal (Claude Code, Codex) and lists them under their workspace with their tab and pane (`1: claude · pane 1`). Agents in plugin views report their state themselves ([`view:set_agent`](#views)) and are listed next to them, marked `GUI` when they run in a chat view (`2: Claude Code · GUI`). Each state has its own icon and color, so the agents that need you stand out:
  - `working` (spinner) — the agent is processing
  - `blocked` (alert, pulsing on a tinted row) — the agent is waiting for your answer (e.g. a permission prompt)
  - `done` (check) — the agent finished while you were looking elsewhere
  - `idle` (hollow circle) — the agent is waiting for input

  The sidebar header shows how many agents are blocked, and the workspace and tab bars show a dot for each agent state. Click an agent to jump to its pane.
- **Status line** — the prefix key on the left, where you are (`1: kugutsu › 1: claude › pane 1/3`) in the middle, and the number of working, blocked and done agents on the right.
- **IME support** — compose and commit text with an input method inside the terminal.

## Quick Start

Kugutsu runs on Linux (x86_64) and macOS (Apple Silicon).

### Run with Nix

```sh
nix run github:myuron/kugutsu
```

On macOS, the package also contains `Applications/Kugutsu.app`. The app runs the binary in the Nix store, so do not copy it out of the store: install it with `nix profile install github:myuron/kugutsu` or home-manager, which links it into your applications, or open `result/Applications/Kugutsu.app` after `nix build`.

### Build from source

The Rust toolchain and the libraries gpui depends on (Wayland and Vulkan on Linux, the Apple SDK on macOS) are provided by the Nix devShell.

```sh
git clone https://github.com/myuron/kugutsu.git
cd kugutsu
nix develop --command cargo run --release
```

If you use [direnv](https://direnv.net/), run `direnv allow` once and you can drop the `nix develop --command` prefix.

Inside the devShell, `KUGUTSU_CONFIG` points to `examples/config/kugutsu/init.lua`, so `cargo run` reads that file instead of your own `init.lua`. The `examples` directory is ignored by Git: create the file there to try out settings locally. Without it, every option keeps its default.

#### Compiler cache (optional)

The devShell also contains [kache](https://github.com/kunobi-ninja/kache), an optional compiler cache that makes the first build in a new git worktree much faster. It is off by default; see [CONTRIBUTING.md](CONTRIBUTING.md#compiler-cache-kache-optional) for how to turn it on.

## Default Keybind

Kugutsu uses a tmux-style prefix key. Press the prefix `Ctrl-b`, then press one of the keys below. While the prefix is pressed, the keys that can follow it are listed above the status line. The keys are the same on macOS: the prefix is `Ctrl-b`, not `Cmd-b`.

| Key               | Action                    |
| ----------------- | ------------------------- |
| `Ctrl-b` `c`      | New tab                   |
| `Ctrl-b` `n`      | Next tab                  |
| `Ctrl-b` `p`      | Previous tab              |
| `Ctrl-b` `1`-`9`  | Select tab N              |
| `Ctrl-b` `v`      | Split pane left / right   |
| `Ctrl-b` `s`      | Split pane top / bottom   |
| `Ctrl-b` `h`      | Focus left pane           |
| `Ctrl-b` `j`      | Focus pane below          |
| `Ctrl-b` `k`      | Focus pane above          |
| `Ctrl-b` `l`      | Focus right pane          |
| `Ctrl-b` `x`      | Close pane                |
| `Ctrl-b` `[`      | Enter scroll mode         |
| `Ctrl-b` `b`      | Toggle agent sidebar      |
| `Ctrl-b` `C`      | New workspace             |
| `Ctrl-b` `N`      | Next workspace            |
| `Ctrl-b` `P`      | Previous workspace        |
| `Ctrl-b` `?`      | Show key bindings         |
| `Ctrl-b` `r`      | Reload `init.lua`         |
| `Ctrl-b` `Ctrl-b` | Send `Ctrl-b` to the terminal |
| `Esc`             | Cancel the prefix         |

Keys without a binding are discarded after the prefix. The prefix can be changed with `kugutsu.opt.prefix`, and the bindings with `kugutsu.keymap` (see [Key mappings](#key-mappings)).

A pane created by splitting starts in the working directory of the pane that was split: the directory of the program in its foreground, as returned by [`kugutsu.pane.cwd()`](#panes). If that directory cannot be determined or no longer exists, the new pane starts in the directory Kugutsu was launched from, as new tabs and workspaces do.

### Scrolling

| Input                    | Action                          |
| ------------------------ | ------------------------------- |
| Mouse wheel / touchpad   | Scroll through the scrollback   |
| `Shift-PageUp`           | Scroll up one page              |
| `Shift-PageDown`         | Scroll down one page            |

Typing returns to the bottom. New output keeps the current scroll position. Programs that enable mouse reporting receive wheel events, and full-screen programs such as `less` or `vim` receive them as arrow keys.

#### Scroll mode

Press `Ctrl-b` `[` to browse the scrollback of the focused pane with the keyboard, like tmux copy mode. The status line shows `SCROLL [offset/history]`: how many lines above the bottom you are, and how many lines the scrollback holds.

| Key                         | Action                                |
| --------------------------- | ------------------------------------- |
| `j` / `↓`                   | Scroll down one line                  |
| `k` / `↑`                   | Scroll up one line                    |
| `Ctrl-d` / `Ctrl-u`         | Scroll down / up half a page          |
| `Ctrl-f` / `PageDown`       | Scroll down one page                  |
| `Ctrl-b` / `PageUp`         | Scroll up one page                    |
| `g` / `G`                   | Jump to the top / bottom of the scrollback |
| `q` / `Esc`                 | Leave scroll mode and return to the bottom |

- Keys pressed in scroll mode are not sent to the terminal; keys without a binding are discarded. The mouse wheel scrolls the scrollback too, and dragging selects text, even in programs that use the mouse.
- The keys above take priority over the prefix and over mappings without `<prefix>`. Other mappings without `<prefix>` keep working in scroll mode.
- With the default prefix, `Ctrl-b` scrolls up a page, so leave scroll mode before using the prefix. With another prefix (`kugutsu.opt.prefix`), the prefix also keeps working in scroll mode.
- New output keeps the current position.
- Each pane keeps its own scroll mode; the status line shows the active pane.
- Full-screen programs such as `less` or `vim` have no scrollback, so `Ctrl-b` `[` does nothing while they run.

Known limitations:

- With an input method turned on, keys such as `j` and `k` may go to the input method instead. Turn it off while in scroll mode.
- When the scrollback is full (10000 lines) and you are at the bottom, new output scrolls the view.
- If a program switches to the full screen while in scroll mode, the status line shows `[0/0]` and nothing scrolls until it exits.

### Selecting and copying

| Input                                    | Action                              |
| ---------------------------------------- | ----------------------------------- |
| Drag with the left button                | Select text                         |
| Double-click / triple-click              | Select a word / a line              |
| Click                                    | Clear the selection                 |
| `Cmd-C` (macOS) / `Ctrl-Shift-C` (Linux) | Copy the selection to the clipboard |

In programs that use the mouse, these inputs work only while `Shift` is held (see below).

- Dragging past the top or bottom of the pane scrolls the scrollback, one line each time the mouse moves, so the selection can extend into the scrollback.
- The copy key copies only while there is a selection; otherwise it is sent to the terminal as before. The selection stays after copying.
- Copied text joins lines that were wrapped to fit the pane and drops trailing spaces of each line. A line selected with a triple-click ends with a newline.
- The selection moves with its text when new output scrolls it into the scrollback. It is cleared when its lines are pushed out of the scrollback (or off the screen of full-screen programs such as `vim`, which have no scrollback), when the screen is cleared, and when the pane is resized.
- Programs that use the mouse (such as `vim` with `mouse=a`, or `htop`) receive clicks and drags instead. Hold `Shift` while dragging to select text in them.
- The selection is highlighted with the theme's `accent` color.

## Configuration

Kugutsu reads `init.lua` on startup from the first of these locations whose environment variable is set:

1. `$KUGUTSU_CONFIG` (the path of the file itself)
2. `$XDG_CONFIG_HOME/kugutsu/init.lua`
3. `~/.config/kugutsu/init.lua`

The file is plain Lua 5.4. Without the file, every option keeps its default.

Press `Ctrl-b` `r` (the `reload_config` action) to read `init.lua` again without restarting. It is evaluated in a fresh Lua state, plugins are loaded again, and the new options, key mappings, theme and background transparency apply to every open pane. Errors are shown in the status line as on startup, and options set before an error still apply.

```lua
kugutsu.opt.prefix = "ctrl-a"
kugutsu.opt.font_family = "JetBrains Mono"
kugutsu.opt.font_size = 14
kugutsu.opt.line_height = 1.3
kugutsu.opt.theme = "kugutsu-light"
kugutsu.opt.background_opacity = 0.9
kugutsu.opt.ui_font_family = "Inter"
kugutsu.opt.inactive_pane_opacity = 0.85
kugutsu.ui.item_width = 150
```

| Option        | Type   | Default    | Description |
| ------------- | ------ | ---------- | ----------- |
| `prefix`      | string | `"ctrl-b"` | Prefix key, written like `ctrl-a` or `alt-space` |
| `font_family` | string | first installed font of a built-in monospace list | Terminal font. If it is not installed, the built-in list is used |
| `font_size`   | number | `14`       | Terminal font size in pixels |
| `line_height` | number | `1.3`      | Line height as a multiple of the font size |
| `theme`       | string | `"kugutsu-dark"` | Color theme (see [Themes](#themes)) |
| `theme_overrides` | table | none | Colors that override the selected theme (see [Themes](#themes)) |
| `background_opacity` | number | `1.0` | Opacity of the background, from `0.0` (fully transparent) to `1.0` (opaque) |
| `background_blur` | boolean | `false` | Blur what is behind a translucent window |
| `ui_font_family` | string | first installed font of a built-in list of proportional fonts (Inter, Noto Sans, …) | Font of the bars, sidebar and status line. The terminal keeps `font_family` |
| `inactive_pane_opacity` | number | `0.85` | Opacity of the panes that are not active when a tab is split, from `0.0` to `1.0` (`1.0` turns dimming off) |

`kugutsu.ui` holds options for the layout of the UI:

| Option        | Type   | Default    | Description |
| ------------- | ------ | ---------- | ----------- |
| `item_width`  | number | `150`      | Width in pixels of each item in the workspace and tab bars. Both rows use the same width so they line up; longer labels are truncated |

The following are errors:

- Syntax errors and runtime errors in `init.lua`
- Options other than the ones above (e.g. `kugutsu.opt.foo = 1` or `kugutsu.ui.foo = 1`)
- Values of the wrong type (e.g. `kugutsu.opt.font_size = "big"`)
- A `prefix` that is not a valid keystroke, or an empty `font_family` or `ui_font_family`
- A `font_size`, `line_height` or `item_width` that is zero, negative, NaN or infinite
- A `theme` that is not found (see [Themes](#themes)) or a theme file that is invalid
- Invalid `theme_overrides`, or an invalid theme passed to `kugutsu.theme.register`
- A `background_opacity` or `inactive_pane_opacity` outside `0.0`–`1.0`, or NaN
- Invalid key mappings (see [Key mappings](#key-mappings))
- An invalid plugin spec, and errors while loading a plugin (see [Plugins](#plugins))

Errors are shown on the right of the status line with the line number in `init.lua`, and Kugutsu keeps running. Options set before the error still apply; the rest keep their defaults.

`~/.config/kugutsu/lua/` (the `lua/` directory next to `init.lua`) is on the module path, so a large configuration can be split into modules and loaded with `require`.

### Key mappings

`kugutsu.keymap.set(key, action, opts)` maps a key to an action, and `kugutsu.keymap.del(key)` removes a mapping. The [default key bindings](#default-keybind) stay unless you replace or delete them.

```lua
-- Ctrl-b t opens a tab; the description is shown in the which-key list and in Ctrl-b ?
kugutsu.keymap.set("<prefix>t", "new_tab", { desc = "Open a tab" })
-- Ctrl-b | splits the pane left / right
kugutsu.keymap.set("<prefix>|", "split_horizontal")
-- Ctrl-Shift-t opens a tab without the prefix
kugutsu.keymap.set("ctrl-shift-t", "new_tab")
-- A Lua function can run several actions
kugutsu.keymap.set("<prefix>w", function()
  kugutsu.action.new_tab()
  kugutsu.action.split_horizontal()
end, { desc = "Tab with two panes" })
-- Ctrl-b x no longer closes the pane
kugutsu.keymap.del("<prefix>x")
```

`key` is a keystroke written like `ctrl-a`, `shift-c` or `?`:

- `<prefix>t` — press the prefix, then `t`. `<prefix>` stands for the prefix set with `kugutsu.opt.prefix`, so mappings keep working when you change it.
- `ctrl-shift-t` — without `<prefix>`, the key runs the action by itself and is not sent to the terminal. The prefix key itself cannot be mapped this way.

Mapping a key that is already mapped replaces it in place; a new key is added to the end of the list.

`action` is either the name of an action or a Lua function:

| Action             | Default description       |
| ------------------ | ------------------------- |
| `new_tab`          | New tab                   |
| `next_tab`         | Next tab                  |
| `prev_tab`         | Previous tab              |
| `split_horizontal` | Split pane left / right   |
| `split_vertical`   | Split pane top / bottom   |
| `focus_left`       | Focus left pane           |
| `focus_down`       | Focus pane below          |
| `focus_up`         | Focus pane above          |
| `focus_right`      | Focus right pane          |
| `close_pane`       | Close pane                |
| `scroll_mode`      | Enter scroll mode         |
| `toggle_sidebar`   | Toggle agent sidebar      |
| `new_workspace`    | New workspace             |
| `next_workspace`   | Next workspace            |
| `prev_workspace`   | Previous workspace        |
| `show_keymap`      | Show key bindings         |
| `reload_config`    | Reload init.lua           |

A Lua function runs when the key is pressed. Inside it, `kugutsu.action.<name>()` runs one of the actions above, and `kugutsu.action.select_tab(n)` selects tab `n` (1–9). The actions run in order after the function returns. `kugutsu.action` can only be called from a mapped function, not while `init.lua` is loading. Errors raised by the function are shown in the status line.

`opts.desc` is the description shown in the which-key list above the status line and in the key binding list (`Ctrl-b ?`). Without it, the default description of the action is used, or `Lua function` for a function. Adjacent mappings with the same description are shown as one row (e.g. `1-9  Select tab N`). The which-key list shows only `<prefix>` mappings. The key binding list groups the mappings into tabs, panes, workspaces and general; mapped Lua functions are listed under general.

The following are errors:

- A `key` that is not a string or not a valid keystroke, or `<prefix>` without a key after it
- An unknown action name, or an `action` that is neither a string nor a function
- An `opts` that is not a table, or a `desc` that is not a string
- Deleting a key that is not mapped
- Mapping the prefix key without `<prefix>`

### Themes

A theme sets the colors of the terminal and of the Kugutsu UI. Kugutsu bundles two themes:

- `kugutsu-dark` (default)
- `kugutsu-light`

Select one with `kugutsu.opt.theme`. The theme is looked up after `init.lua` and the plugins have been loaded, so the order of `kugutsu.opt.theme`, `kugutsu.plugins.setup` and `kugutsu.theme.register` does not matter. The first match wins:

1. `~/.config/kugutsu/colors/<name>.lua` (your own themes, next to `init.lua`)
2. Themes registered with [`kugutsu.theme.register`](#registering-themes-from-lua) (the last registration of a name wins)
3. `colors/<name>.lua` of each loaded [plugin](#plugins), in the order of the spec
4. The bundled themes

An unknown theme name is reported as an error and the default theme is used.

A theme is a Lua file `colors/<name>.lua` that returns a table of colors written as `"#rrggbb"`. The bundled themes are in [`runtime/colors/`](runtime/colors/):

```lua
return {
  terminal = {
    foreground = "#c9c9c9",
    background = "#0a0a0b",          -- also the background of the panes
    cursor = "#b5b5b5",
    -- 16 colors: black, red, green, yellow, blue, magenta, cyan, white, then the bright ones
    ansi = { "#1a1b1d", "#c26a6a", ... },
  },
  ui = {
    bar_background = "#060606",      -- window, bars, sidebar and status line
    bar_border = "#1a1b1d",          -- borders of the bars
    inactive_foreground = "#808080", -- inactive items and secondary labels
    active_pane_border = "#b5b5b5",  -- border around the active pane when split
    prefix_indicator = "#ececec",    -- prefix key in the status line while it is pressed
    agent_working = "#b5b5b5",
    agent_blocked = "#d1a257",
    agent_done = "#7aa886",
    error = "#c26a6a",               -- errors in the status line

    -- Optional
    foreground = "#c9c9c9",          -- UI text
    accent = "#b5b5b5",              -- glow around the active pane and selected text
    raised_background = "#111213",   -- active items
    overlay_background = "#18191b",  -- which-key and the key binding list
    strong_border = "#222326",       -- borders of panes and floating panels
    chart_track = "#1a1b1d",         -- tracks of bar charts in the right sidebar
    chart_fill = "#4f4f4f",          -- bars of bar charts
    chart_highlight = "#ececec",     -- the highlighted bar and the values of stats and headings
    diff_added = "#7aa886",          -- added lines in the diffs of chat views
    diff_removed = "#c26a6a",        -- removed lines in the diffs of chat views
  },
}
```

Every key is optional. The keys in `terminal` and the first group of `ui` keys that a theme leaves out come from `kugutsu-dark`. The second group of `ui` keys falls back to colors derived from the first group (after that fill-in), so themes written before they existed keep working:

| Key | Fallback |
| --- | --- |
| `foreground` | `terminal.foreground` |
| `accent` | `active_pane_border` |
| `raised_background` | `bar_background` mixed with 6% of `foreground` |
| `overlay_background` | `bar_background` mixed with 10% of `foreground` |
| `strong_border` | `bar_border` |
| `chart_track` | `bar_border` |
| `chart_fill` | `inactive_foreground` mixed with 40% of `bar_background` |
| `chart_highlight` | `prefix_indicator` |
| `diff_added` | `terminal.ansi` green (the 3rd color) |
| `diff_removed` | `terminal.ansi` red (the 2nd color) |

Unknown keys, colors that are not `"#rrggbb"` and an `ansi` list without exactly 16 colors are errors. The theme's name is the file name; a `name` key is allowed but ignored.

The bundled themes keep colors for the agent states and use grays for everything else, so the agents that need attention stand out.

#### Overriding colors

`kugutsu.opt.theme_overrides` sets single colors on top of the selected theme. It takes the same `terminal` and `ui` tables as a theme file (without `name`), and every key is optional:

```lua
kugutsu.opt.theme = "kugutsu-light"
kugutsu.opt.theme_overrides = {
  ui = { active_pane_border = "#ff8800" },
}
```

Only the given colors change: overriding `bar_background` does not recompute the derived colors such as `raised_background` (and overriding `terminal.ansi` does not recompute `diff_added` and `diff_removed`), so set those too if needed. The overrides also apply when the theme is not found, on top of the default theme.

#### Registering themes from Lua

`kugutsu.theme.register(theme)` registers a theme table with a required `name`. A plugin can use it to build several flavors from one palette, e.g. in its `plugin/*.lua`:

```lua
local palettes = {
  ["mytheme-night"] = { bg = "#1a1b26", fg = "#c0caf5" },
  ["mytheme-day"] = { bg = "#e1e2e7", fg = "#3760bf" },
}
for name, p in pairs(palettes) do
  kugutsu.theme.register({
    name = name,
    terminal = { background = p.bg, foreground = p.fg },
    ui = { bar_background = p.bg },
  })
end
```

### Writing a theme plugin

A theme plugin is a [plugin](#plugins) with a `colors/` directory. Each `colors/<name>.lua` is a theme named `<name>`, and a plugin may ship several:

```
mytheme.kugutsu/
  colors/mytheme-night.lua
  colors/mytheme-day.lua
```

Install it like any plugin and select one of its themes:

```lua
kugutsu.plugins.setup({ "you/mytheme.kugutsu" })
kugutsu.opt.theme = "mytheme-night"
```

### Background transparency

`background_opacity` below `1.0` makes the window background translucent: the default background of the terminal and the UI bars become see-through. Cells with a background color set by the application and text stay opaque. With `background_blur = true`, Kugutsu also asks the compositor to blur what is behind the window.

Whether transparency and blur work depends on the platform and the compositor (e.g. a Wayland compositor that supports it). Where they are not supported, the window stays opaque.

## Plugins

Kugutsu has a built-in plugin manager. Plugins are declared in `init.lua`, pinned in a lockfile, and cloned into the XDG data directory, so `~/.config/kugutsu/` only holds your own configuration and can be kept in your dotfiles.

Like Nix flakes, **only explicit commands change plugins or the lockfile**. Starting Kugutsu only loads what is on disk: it never touches the network and never writes the lockfile or the plugins directory.

### Declaring plugins

```lua
kugutsu.plugins.setup({
  "myuron/catppuccin.kugutsu",                           -- GitHub shorthand
  { "folke/tokyonight.kugutsu", rev = "v1.0.0" },        -- tag, branch or commit
  { url = "https://git.example.com/me/foo.kugutsu.git" },
  { "bob/theme.kugutsu", name = "bob-theme.kugutsu" },   -- custom name
  { dir = "~/src/my-plugin.kugutsu" },                   -- local plugin for development, not managed
})
```

- `owner/repo` expands to `https://github.com/owner/repo.git`.
- The name of a plugin is the last part of its URL or directory without `.git` (e.g. `catppuccin.kugutsu`), or `name` if given. It is used for the directory under `plugins/`, the lockfile and `kugutsu update NAME`. Two plugins with the same name are an error.
- `rev` is a tag, a branch or a full commit. Without it, the default branch is used.
- `dir` plugins are always loaded from that directory and are not locked or installed. A relative `dir` is relative to the directory of `init.lua`.
- Unknown keys are an error, to catch typos such as `opt =`.
- If `kugutsu.plugins.setup` is called more than once, the last call wins.

Per-plugin configuration lives in the spec:

```lua
kugutsu.plugins.setup({
  { "bob/notes.kugutsu", opts = { width = 80 } },              -- require("notes").setup(opts)
  { "carol/notify.kugutsu", config = function(opts) ... end },  -- custom setup
  { "dave/foo-kugutsu", main = "foo", opts = {} },              -- module name differs from the plugin name
})
```

| Key      | Meaning |
| -------- | ------- |
| `opts`   | Table passed to `require(main).setup(opts)` |
| `config` | `function(opts)` called instead of `setup`; receives `opts` |
| `main`   | Module whose `setup` is called. Defaults to the plugin name without the `.kugutsu` suffix (`notes.kugutsu` -> `notes`) |

The spec is plain Lua, so it can be split into modules. Nested lists are flattened:

```lua
-- init.lua
kugutsu.plugins.setup({
  require("plugins.ui"),
  require("plugins.agents"),
  "myuron/catppuccin.kugutsu",
})

-- ~/.config/kugutsu/lua/plugins/agents.lua
return {
  { "alice/aider.kugutsu", opts = { width = 80 } },
}
```

### Where things live

| Path | Content | In dotfiles? |
| ---- | ------- | ------------ |
| `$XDG_CONFIG_HOME/kugutsu/init.lua` | Plugin spec and options | yes |
| `$XDG_CONFIG_HOME/kugutsu/kugutsu.lock` | Pinned commit of each plugin | yes |
| `$XDG_DATA_HOME/kugutsu/plugins/<name>/` | Cloned plugins | no |

Without the XDG variables, `~/.config` and `~/.local/share` are used. The lockfile always lives next to `init.lua` (also with `$KUGUTSU_CONFIG`).

### Commands

```
kugutsu                      start Kugutsu
kugutsu lock                 spec -> lockfile
kugutsu update [NAME...]     spec -> lockfile, moving plugins to their latest commits
kugutsu install              lockfile -> plugins directory
```

| Command | Writes | Nix analogy |
| ------- | ------ | ----------- |
| `lock` | Lockfile only: resolves plugins that are new or whose `url` / `rev` changed, removes plugins no longer in the spec, keeps the rest | `nix flake lock` |
| `update [NAME...]` | Lockfile only: resolves the given plugins (all if none) to the latest commit of their `rev` or default branch | `nix flake update` |
| `install` | Plugins directory only: clones or checks out the locked commits, and removes plugins that are no longer locked | `nix build` |

- `lock` and `update` only ask the remote for commits (`git ls-remote`); applying them always takes `kugutsu install`.
- Each command prints one line per plugin. A failing plugin does not stop the others, and the command exits with code 1.
- `lock` and `update` write the lockfile only if every plugin resolved.
- `git` must be installed. The Nix package brings its own `git`, used when no other `git` is on `PATH`.

A typical lifecycle:

1. Add a plugin to the spec. The status line shows `plugins: 1 missing — run kugutsu install`.
2. Run `kugutsu lock` and `kugutsu install`, then reload the configuration with `Ctrl-b` `r` (or restart Kugutsu).
3. Commit `init.lua` and `kugutsu.lock` to your dotfiles. On another machine, `kugutsu install` checks out the same commits.
4. `kugutsu update` and `kugutsu install` move plugins to their latest commits. To roll back, revert the lockfile and run `kugutsu install`.
5. Remove a plugin from the spec. It is no longer loaded; `kugutsu lock` and `kugutsu install` remove it from the lockfile and from disk.

The lockfile is TOML, sorted by name:

```toml
version = 1

[plugins."catppuccin.kugutsu"]
url = "https://github.com/myuron/catppuccin.kugutsu.git"
rev = "v1.0.0"
commit = "def4567890abcdef1234567890abcdef12345678"
```

### Loading

A plugin is loaded on startup if it is in the spec and its directory exists; the lockfile is not read. Plugins are loaded in the order of the spec:

```
notes.kugutsu/
  plugin/*.lua    -- run when the plugin is loaded
  lua/notes/...   -- modules, require("notes")
  colors/*.lua    -- themes
```

1. `lua/` is added to the module path and `colors/` to the [theme](#themes) lookup.
2. `plugin/*.lua` are run in file name order.
3. `config(opts)` is called if given; otherwise, if `opts` is given, `require(main).setup(opts)` is called. `opts` without a `setup` function is an error.

Errors are shown in the status line with the plugin name (e.g. `notes.kugutsu: plugin/notes.lua:12: ...`). The rest of that plugin is skipped; other plugins are not affected.

### JSON

`kugutsu.json` converts between JSON and Lua values, e.g. to read the `--json` output of a CLI tool. It can be called anywhere, including while `init.lua` is evaluated.

```lua
local data = kugutsu.json.decode('{"totals":{"totalCost":1.5},"days":[]}')
print(data.totals.totalCost)                 -- 1.5

kugutsu.json.encode({ b = { 1, 2 }, a = 1 }) -- '{"a":1,"b":[1,2]}' (keys are sorted)
```

- JSON `null` becomes `kugutsu.json.null`, so arrays keep their length: `#kugutsu.json.decode("[1,null,3]") == 3`.
- A table whose keys are all positive integers encodes as an array (gaps become `null`). Any other table encodes as an object, with number keys turned into strings: `{ 1, 2, n = 2 }` gives `{"1":1,"2":2,"n":2}`, so no key is dropped.
- An empty table encodes as `{}`. Wrap it with `kugutsu.json.array(t)` to encode it as `[]`. Arrays returned by `decode` are already marked, so `[]` stays `[]`. A marked table with keys outside `1..#t` is an error.
- Invalid JSON and values that cannot be encoded (NaN and infinity, functions, userdata, tables that contain themselves) raise an error. Use `pcall` to handle it.

### Sidebar

`kugutsu.sidebar` shows sections in a sidebar on the right of the window, e.g. today's cost from ccusage. The left sidebar stays dedicated to agents.

```lua
kugutsu.sidebar.set("ccusage", { title = "USAGE", lines = { "Today  $1.23" } })

-- Plugins do not need to map keys; map the toggle yourself
kugutsu.keymap.set("<prefix>u", function()
  kugutsu.sidebar.toggle("ccusage")
end, { desc = "Toggle usage" })
```

- `kugutsu.sidebar.set(id, { title = "...", lines = { "...", ... } })` adds a section, or replaces the one with the same `id`. `title` is required, and exactly one of `lines` and `items` (see [Items](#items)) is given. The title is drawn as a header row as high as the workspace bar.
- `kugutsu.sidebar.del(id)` removes a section.
- `kugutsu.sidebar.toggle(id)` hides or shows a section without losing its content. `kugutsu.sidebar.show(id)` and `kugutsu.sidebar.hide(id)` set it explicitly. A hidden section keeps receiving `set` updates and shows the latest lines when shown again.
- They can be called anywhere: while `init.lua` is evaluated, from mapped functions and from callbacks. Unlike `kugutsu.action`, they apply immediately.
- Sections are listed in the order they were first set. The right sidebar is not shown when no section is visible.
- An `id` that is not a non-empty string, a `title` that is not a string, `lines` that is not a list of strings, both or neither of `lines` and `items`, unknown keys, and `del` / `toggle` / `show` / `hide` with an unknown `id` are errors.
- `reload_config` clears the sections, and `init.lua` and the plugins set them again. A section hidden before the reload stays hidden when the same `id` is set again.

#### Items

Instead of `lines`, a section can hold `items`: cards, stats, headings, horizontal bar charts and rows of events that Kugutsu draws itself, so amounts and columns line up.

```lua
kugutsu.sidebar.set("ccusage", {
  title = "ccusage",
  items = {
    { type = "card", items = {
      { type = "stat", label = "TODAY", value = "$12.51", note = "−$14.95 vs yesterday" },
    } },
    { type = "card", items = {
      { type = "heading", text = "LAST 3 MONTHS", value = "$559.75" },
      { type = "bars", highlight = 3, bars = {
        { label = "Sep", value = 0, text = "$0.00" },
        { label = "Oct", value = 49.98, text = "$49.98" },
        { label = "Nov", value = 509.77, text = "$509.77" },
      } },
    } },
  },
})
```

| `type` | Keys | Drawn as |
| --- | --- | --- |
| `card` | `items` | A rounded box with its items stacked inside. Cards cannot be nested |
| `stat` | `label`, `value`, optional `note` | A small label, a large value in `chart_highlight` and a small note |
| `heading` | `text`, optional `value` | A small heading on the left and its value in `chart_highlight` on the right |
| `bars` | `bars = { { label = "...", value = <number>, text = "..." }, ... }` (`text` is optional), optional `highlight` | One row per bar: the label, a track with a fill of `value` scaled to the largest `value` of the list, and `text` aligned to the right |
| `text` | `text` | One line of text, like an entry of `lines` |
| `event` | `label`, optional `text`, `time`, `icon` and `color` | One row: `icon` in `color`, `label` in semibold, `text` dimmed on one line (cut off with `…` when it does not fit), and `time` dimmed and aligned to the right |

Lists of timestamped rows, such as the tool calls of an agent, use `event` items:

```lua
kugutsu.sidebar.set("agent-timeline", {
  title = "TIMELINE",
  items = {
    { type = "card", items = {
      { type = "heading", text = "kugutsu", value = "2m ago" },
      { type = "event", icon = "dot", color = "blue", label = "Bash", text = "cargo test", time = "21:01" },
      { type = "event", icon = "agent", color = "magenta", label = "Agent", text = "Explore: Find the hooks", time = "20:58" },
      { type = "event", icon = "compact", color = "yellow", label = "Compact", text = "auto 231k→12k", time = "20:55" },
    } },
  },
})
```

- Items are stacked with 10px gaps, except consecutive `event` items, which are drawn as one list of 20px rows without gaps. Labels of a `bars` item, and labels of consecutive `event` items, share a column as wide as the longest label.
- `icon` of an `event` is one of `dot`, `circle`, `check`, `alert`, `agent`, `skill`, `compact`, `terminal` and `chat`, drawn with icons bundled with Kugutsu, so it does not depend on the UI font.
- `color` of an `event` is the color of its icon (the label keeps the text color). It is a name, so the row follows the theme: `red`, `green`, `yellow`, `blue`, `magenta` and `cyan` (from `terminal.ansi`), and `accent`, `error` and `chart_highlight` (see [Themes](#themes)). Without `color`, the icon is drawn in `inactive_foreground`.
- When a row is too narrow, `text` shrinks first; `label` and `time` are not cut off. Only a label wider than half of the row is cut off with `…`, so that `time` stays inside the sidebar. Line breaks in `label`, `text` and `time` are drawn as spaces, so each event stays one line high.
- A positive `value` draws at least a 3px fill; `0` draws only the track.
- `highlight` is the index (from 1) of the bar drawn in `chart_highlight`, with a brighter label and text. The other bars use `chart_fill` (see [Themes](#themes)).
- Values and texts use tabular figures when the UI font supports them.
- An item without a known `type`, missing or wrongly typed keys, unknown keys, a negative or non-finite `value`, a `highlight` outside `1..#bars`, a `card` inside a `card`, an empty `label` of an `event`, and an unknown `icon` or `color` are errors. Errors name the item, e.g. `items[2].bars[1].value` or `items[1].items[3].icon: unknown icon 'star'`.

### Timers

`kugutsu.timer` runs Lua periodically or after a delay, e.g. to refresh something every minute. Timers can be started while `init.lua` and `plugin/*.lua` are evaluated, from mapped functions and from other callbacks.

```lua
local refresh = kugutsu.timer.every(60 * 1000, function() --[[ ... ]] end) -- every minute
kugutsu.timer.after(500, function() --[[ ... ]] end)                       -- once, after 500 ms

refresh:stop()
```

- `ms` must be an integer between 1 and 2147483647 (about 24.8 days) and `fn` a function; anything else is an error.
- The wait never blocks the UI, and `fn` runs on the main thread.
- Errors raised by `fn` are shown in the status line. A repeating timer keeps running after an error, and the same error is shown only once.
- `kugutsu.action.*` can only be called from a key mapping, so calling it from `fn` is an error.
- `:stop()` on a timer that has already stopped or fired does nothing.
- `reload_config` stops every timer.

### Running commands

`kugutsu.system(cmd, callback)` runs an external command in the background and calls `callback` with its result when it exits. Kugutsu keeps responding while the command runs, so slow tools are fine.

```lua
kugutsu.system({ "ccusage", "daily", "--json" }, function(result)
  if result.code ~= 0 then
    error("ccusage failed: " .. result.stderr)
  end
  local data = kugutsu.json.decode(result.stdout)
  -- ...
end)
```

- `cmd` is a list of the program and its arguments. No shell is involved; the program is looked up in `PATH`. Use `{ "sh", "-c", "..." }` for pipes and redirections.
- `callback` receives `{ code = <exit code>, stdout = <string>, stderr = <string> }`. The command gets no input (stdin is empty).
- `code` is `nil` when the command could not be started (e.g. it is not in `PATH`; the reason is in `stderr`) or was killed by a signal. These are not errors.
- `cmd` that is not a non-empty list of strings, or `callback` that is not a function, raises an error. Errors raised by `callback` are shown in the status line.
- It can be called while `init.lua` and plugins are loading, from mapped functions and from callbacks.
- `callback` is called as soon as the command exits. Processes it leaves running in the background keep running, but their output after that point is not captured, so redirect it (e.g. `sh -c "server >server.log 2>&1 &"`).
- `reload_config` kills the commands still running, together with the processes they started (e.g. under `sh -c`), and their callbacks are not called.

### Long-running processes

`kugutsu.process.spawn(cmd, opts)` starts a program that keeps running, such as an agent that reads requests from stdin and answers with one JSON object per line. It returns a handle to write to the program.

```lua
local proc = kugutsu.process.spawn({ "claude", "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose" }, {
  cwd = "~/src/project",
  on_stdout = function(line)
    local message = kugutsu.json.decode(line)
    -- ...
  end,
  on_stderr = function(line) end,
  on_exit = function(code) end,
})

proc:write(kugutsu.json.encode({ type = "user", message = { role = "user", content = "hi" } }) .. "\n")
proc:close_stdin()
proc:kill()
```

- `cmd` is a list of the program and its arguments, as in `kugutsu.system`.
- `opts` and all of its fields are optional. `cwd` sets the working directory; a leading `~` means the home directory.
- `on_stdout` and `on_stderr` are called once per line, without the newline. A long line is passed whole, so a program that writes a lot without newlines (binary data, progress bars drawn with `\r`) keeps it all in memory until the newline comes. Output that does not end with a newline is passed as a last line when the program exits.
- `on_exit(code)` is called once, after the last line. `code` is `nil` when the program was killed by a signal or could not be started (the reason is passed to `on_stderr`).
- `proc:write(text)` writes `text` to the program's stdin as is (add `"\n"` yourself). `proc:close_stdin()` closes stdin after the earlier writes have been taken by the program. `proc:kill()` kills the program together with the processes it started; `on_exit` is still called. These do nothing once the program has exited.
- Invalid arguments raise an error. Errors raised by the callbacks are shown in the status line, and later lines are still passed.
- It can be called while `init.lua` and plugins are loading, from mapped functions and from callbacks.
- `reload_config` kills the programs still running, together with the processes they started, and `on_exit` is not called. Start them again from the reloaded `init.lua` (e.g. with `claude --resume <session-id>`).

### Views

`kugutsu.view.open(opts)` opens a view as a new tab in the active workspace and selects it. It returns a handle to update the view.

```lua
local view = kugutsu.view.open({
  kind = "chat",
  title = "Claude Code",
  icon = "chat",
  on_close = function() proc:kill() end,
})
view:set_title("Refactor sidebar")
view:set_agent({ kind = "Claude Code", state = "working" })
view:close()

-- A terminal running a given command, e.g. an "open in TUI" button
kugutsu.view.open({ kind = "terminal", cmd = { "claude", "--resume", id }, cwd = "~/src/project" })
```

- `kind` is required: `"chat"` opens a [chat view](#chat-views) for agents, and `"terminal"` opens a terminal.
- `title` is shown in the tab bar, the window title and the status line. It takes precedence over the title a program sets. Without it, a chat tab is called `chat`, and a terminal tab shows the program's title, or `shell` when the program sets none.
- `icon` is the tab's icon, `"chat"` or `"terminal"`. It defaults to the icon of the kind.
- `cmd` and `cwd` are only allowed with `kind = "terminal"`. `cmd` is a list of the program and its arguments, as in `kugutsu.system`; without it the terminal runs your shell. The program is started directly, with Kugutsu's environment (`PATH`) and without a login shell, so on macOS a Kugutsu started from Finder or the Dock may not find programs installed by your shell profile; use an absolute path or `{ "sh", "-lc", "..." }`. `cwd` sets the working directory and `$PWD`; a leading `~` means the home directory, and a relative path starts from Kugutsu's working directory. `cmd` and `cwd` must be UTF-8 text.
- `on_close()` is called once when the tab goes away, whatever the reason: the tab was closed (`close_pane`), `view:close()` was called, the terminal's program exited, or the view could not be opened (e.g. `cwd` does not exist; the reason is shown in the status line). It is called right after, not while the tab is being closed, and can open or close other views.
- `view:set_title(text)` changes the title. `view:close()` closes the tab.
- `view:set_agent(agent)` reports the agent running in the view, so it shows in the agent sidebar, the dots of the workspace and tab bars, and the counts of the status line, like agents detected in terminals. `agent` is `{ kind = "Claude Code", state = "working" }`: `kind` is the non-empty name shown in the sidebar, and `state` is `"working"`, `"blocked"` or `"idle"`. `view:set_agent(nil)` (or no argument) removes the agent. `done` is not reported: as for terminals, an agent that goes from `working` to `idle` while its view is not focused shows as `done` until you focus the view. Reporting a different `kind` starts a new agent. In a terminal view, the reported agent takes precedence over the one detected in the terminal, and removing it shows the detected one again. Call it with a colon: `view.set_agent(agent)` raises an error instead of removing the agent.
- `set_title`, `set_agent` and `close` do nothing once the view is closed.
- The prefix key and its bindings, and bindings without the prefix, keep working in a chat view; other keys go to the view. A chat view cannot be split yet: splitting does nothing in it. A terminal view can be split like any terminal; the panes added by splitting are not part of the view, so `view:close()` closes only the view's own pane, and the tab shows the title of its active pane.
- Invalid arguments raise an error. It can be called while `init.lua` and plugins are loading, from mapped functions and from callbacks. Opened from a callback, the new tab still takes the focus.
- In a mapped function, `kugutsu.action.*` runs first and the views open after it, so `kugutsu.action.new_workspace()` followed by `kugutsu.view.open(...)` opens the view in the new workspace. In the same function as `kugutsu.action.reload_config()`, the `kugutsu.view` calls (open, `set_title`, `set_agent`, `close`) are dropped with the old Lua state and have no effect.
- `reload_config` keeps the views open but detaches them from Lua: the old handles stop working and `on_close` is not called for them. The agents they reported are removed, since nothing updates them any more; a view opened again by the reloaded `init.lua` shows an agent once the plugin reports one. Views opened while `init.lua` is evaluated open again on every reload. When the last tab closes and the window closes with it, `on_close` is not called.

#### Chat views

A chat view is drawn by Kugutsu, and the plugin fills it through the handle. Nothing in it is specific to one agent, and no Lua runs while it is drawn: the plugin pushes content, and a streamed line only appends or updates one item.

```lua
local view = kugutsu.view.open({
  kind = "chat",
  title = "Claude Code",
  on_submit = function(text, attachments) end, -- Enter or the send button
  on_interrupt = function() end,               -- Esc (when no popup or menu is open) or the stop button
  on_link = function(item, label) end,         -- a link was clicked
  on_select = function(id, value) end,         -- an option was picked in a dropdown
})

view:set_header({ title = "Refactor sidebar", directory = "~/src/kugutsu", branch = "main",
                  context = 0.38, links = { "Open in TUI" } })
view:append({ type = "user", text = "Fix the scroll offset", attachments = { "scroll.rs" } })
local reply = view:append({ type = "assistant", text = "Looking at `scroll.rs`." })
view:update(reply, { text = "Looking at `scroll.rs` first." })
local read = view:append({ type = "tool", name = "Read", summary = "src/scroll.rs" })
view:update(read, { status = "done", output = "210 lines" })
view:append({ type = "diff", path = "src/scroll.rs", old = old, new = new, line = 131,
              links = { "Open in editor" } })
view:append({ type = "todo", items = { { text = "Fix the offset", status = "done" },
                                        { text = "Run the tests", status = "in_progress" } } })
view:set_working({ label = "Bash", detail = "cargo test" })
view:ask({
  title = "Run this command?", tool = "Bash", input = "cargo test", description = "Runs the tests",
  options = { { label = "Allow" },
              { label = "Deny and tell Claude", message = true, description = "Explain what to do instead" } },
}, function(option, message) end)
view:ask({
  title = "Approve this plan?", body = "# Plan\n\n1. Write the tests\n2. Make them pass",
  options = { { label = "Approve" }, { label = "Keep planning", message = true } },
}, function(option, message) end)
view:ask({
  title = "Which sign-in should the app use?", header = "Auth method",
  options = { { label = "OAuth", description = "Sign in with GitHub" },
              { label = "Token", description = "Paste a personal access token" },
              { label = "Other", message = true } },
}, function(option, message) end)
view:ask({
  questions = {
    { header = "Color", title = "Which color?", options = { { label = "Red" }, { label = "Blue" } } },
    { header = "Fruit", title = "Which fruits?", multiple = true,
      options = { { label = "Apple" }, { label = "Other", message = true } } },
  },
}, function(answers) end) -- e.g. { { option = 2 }, { options = { 1, 2 }, message = "Kiwi" } }
view:set_completions("/", { { label = "compact", detail = "Clear history but keep a summary" },
                            "review" })
view:set_completions("@", { "src/main.rs", "src/scroll.rs" })
view:attach({ label = "scroll.rs:120-140", value = "src/scroll.rs#L120-140" })
view:set_dropdowns({
  { id = "mode", selected = "default", cycle_key = "shift-tab", options = {
      { value = "default", label = "Ask before edits" },
      { value = "acceptEdits", label = "Edit automatically" },
      "plan",
  } },
  { id = "model", key = "alt-p", options = { "opus", "sonnet" } },
})
```

A plugin that sends the chips to its agent, and shows them on the message in the transcript:

```lua
on_submit = function(text, attachments)
  local labels, mentions = {}, {}
  for _, attachment in ipairs(attachments) do
    table.insert(labels, attachment.label)
    table.insert(mentions, "@" .. attachment.value)
  end
  view:append({ type = "user", text = text, attachments = labels })
  send(table.concat(mentions, " ") .. "\n" .. text) -- `send` is the plugin's own
end,
```

- `on_submit`, `on_interrupt`, `on_link` and `on_select` are only allowed with `kind = "chat"`. `on_link(item, label)` gets the item's id, or `nil` for a link in the header.
- `on_submit(text, attachments)` gets the input box's text as written and its chips, a list of `{ label = ..., value = ... }` in the order shown (an empty table when there are none). With chips, `text` may be empty or only whitespace.
- `view:append(item)` adds an item at the end and returns its id. Items by `type`:
  - `user`: `text`, and optional `attachments` (a list of names shown as chips). Drawn as a bubble on the right.
  - `assistant`: `text` in Markdown. Paragraphs, headings, lists, quotes, inline code and code blocks are drawn; tables, images and HTML are shown as written, and links as their text. There is no syntax highlighting.
  - `tool`: `name`, and optional `summary` (one line), `status` (`"running"` (default), `"done"` or `"error"`), `output` and `links`. Drawn as one row; clicking it shows the output.
  - `diff`: `path`, `old` and `new` text, and optional `line` (the line number of the first line of `old` in the file, default 1) and `links`. Drawn as a card with the changed lines, three lines around them, and the numbers of added and removed lines.
  - `todo`: `items`, each with `text` and `status` (`"pending"` (default), `"in_progress"` or `"done"`). Drawn as a checklist.
- `links` are labels of buttons on the item; they must not be empty or repeat within an item.
- Outputs and diffs show at most 200 lines.
- `view:update(id, fields)` changes the given fields of an item; `type` cannot change. The result is checked like `append`. Fields cannot be removed, and an unknown id is an error.
- `view:clear()` removes all items. Their ids stop working; new items get new ids. Requests (`view:ask`) and the input box's chips stay.
- `view:set_header(header)` replaces the header row: `title`, and optional `directory`, `branch`, `context` (the context usage from 0 to 1, drawn as a meter) and `links`. `nil` removes it.
- `view:set_working(working)` shows a spinner row with `label`, an optional `detail`, the elapsed time and "Esc to interrupt". While it is shown, the send button of the input box is a stop button that calls `on_interrupt`. Calling it again while it is shown changes the text and keeps counting; `elapsed` (seconds, 0 to 604800) restarts the count from that value. `nil` hides it.
- `view:ask(request, callback)` shows a request card, for a permission request or a question the agent asks the user (such as Claude Code's `AskUserQuestion`), with `title`, and optional `header` (a short label such as `"Auth method"`, drawn as a chip on its own line above the title; it must not be empty or contain a newline, and is cut off at the width of the card), `tool` (drawn at the right of the title, and cut off at 30% of the width of the row), `input` (a command or input, drawn as code), `description` and `body` (Markdown, see below), and 1 to 9 `options`. The tool name and the code area are drawn only when `tool` and `input` are given, so a question without them has neither. Each option has a `label` and an optional `description` (a non-empty string drawn under the label in a smaller, dimmer style and wrapped; when any option has one, the options are stacked and scroll inside the card if they get long). An option is picked with its number key or a click, and `callback(option, message)` is called once with the option's number. For an option with `message = true`, the input box asks for a message first: Enter answers with it (`nil` when empty or only whitespace), and Esc goes back to the options. Requests queue and are shown one at a time; the input box is disabled until the shown one is answered. `view:ask` returns an id, and `view:cancel_ask(id)` removes the request without calling its callback; cancelling an answered or unknown request does nothing.
  - `body` is a longer text to decide on, such as a plan, drawn like `assistant` items under the description. A long body scrolls inside the card so the options stay in view, and an empty one shows nothing.
  - With `multiple = true`, the card is a checklist: a number key or a click checks or unchecks an option, and Enter or the card's Submit button answers; both do nothing while no option is checked. `callback(options, message)` gets the list of checked numbers in the order of the options (e.g. `{ 1, 3 }`), not the order they were checked. Options with `message = true` can be checked with the others; on submit, if one of them is checked, the input box asks for one message first (for the first such option), as above: Enter answers with the checked options and the message, and Esc goes back to the checklist with the checks kept. While the message is written, the checks cannot change. A key held down does not check or uncheck an option again, and holding Enter does not answer again or send an empty message.
  - With `questions = { ... }` (at least one) instead of `title` and `options`, one request holds several questions, such as the 1 to 4 questions of Claude Code's `AskUserQuestion`. Each question takes `title`, `header`, `description`, `body`, `multiple` and `options` as above (not `tool` or `input`), and the request takes no other key. The card shows a row of tabs: one per question, labelled with its `header` (or its number) and cut off when long, and a last Submit tab; the shown tab is highlighted and answered questions get a check mark. Left / Right, Tab / Shift+Tab and clicks on a tab switch questions (Left and Right stop at the ends); while the message for an option is written, these keys belong to the input box, and a click on a tab drops the message. Picking an option, writing its message, or checking options and pressing Enter or the Next button records the answer of that question and moves to the next unanswered one, or to the Submit tab when all are answered. Going back shows the recorded option, and picking again replaces it; changing the checks of an answered checklist takes its answer back until Enter or Next again, and Esc while writing a message keeps the recorded answer. The Submit tab lists each question with its answer; Enter or its Submit button answers once every question is answered, and does nothing before. `callback(answers)` is then called once with one entry per question, in order: `{ option = n, message = "..." }`, or `{ options = { ... }, message = "..." }` for a checklist; `message` is `nil` when there is none. Even a single question gets the tabs and the Submit step. The whole request is one entry of the queue, and `view:cancel_ask(id)` removes it. Holding Enter or a number key, or the second click of a double click, does not record an answer or submit, so the question or Submit tab that the first press moved to is not answered by accident. While such a request waits for an answer (and no message is written), Left, Right, Tab and Shift+Tab are taken before dropdown keys, so a dropdown `key` or `cycle_key` that is one of them does nothing until it is answered.
- `view:set_completions(trigger, items)` gives the candidates of the input box's completion popup. `trigger` is `"/"` (e.g. commands) or `"@"` (e.g. files). `items` is a list whose entries are a label string or `{ label = "compact", detail = "..." }`, where `detail` is only shown next to the label; a label must not be empty or contain a newline, and should not include the trigger itself (`"compact"`, not `"/compact"`). Each call replaces the candidates of that trigger, and `nil` or `{}` removes them. Without candidates, the trigger is typed as usual.
- `view:attach(attachment)` adds a chip above the text of the input box. `attachment` is a label string, or `{ label = "scroll.rs:120-140", value = "src/scroll.rs#L120-140" }`. The label is what the chip shows and must not be empty or contain a newline; the value is any string for the plugin (a path, a line range, the output of another pane, ...), defaults to the label, and is how chips are told apart: attaching a value that is already there does nothing. Kugutsu does not read the value.
- `view:set_dropdowns(dropdowns)` shows dropdowns in the controls row under the text of the input box, such as the permission mode and the model. `dropdowns` is a list of `{ id = "mode", options = { ... }, selected = "default" }`: `id` is a non-empty name without a newline that tells the dropdowns apart and must not repeat; `options` has at least one entry, each a value string or `{ value = "acceptEdits", label = "Edit automatically" }` (the label defaults to the value); values must not be empty, contain a newline or repeat within a dropdown, and labels must not be empty or contain a newline. `selected` is one of the values and defaults to the first. `key` (e.g. `"alt-p"`) opens and closes the dropdown's menu, and `cycle_key` (e.g. `"shift-tab"`) picks its next option, from the last back to the first; both are optional and written like the keys of `kugutsu.keymap.set` without `<prefix>`, and a key must not be used twice across the dropdowns. These keys are taken before the input box, so a key without a modifier (e.g. `"a"`) can no longer be typed; the prefix and the workspace's own bindings are taken first, so a dropdown key that is also one of them does nothing. While a request with `questions` waits for an answer, Left, Right, Tab and Shift+Tab switch its questions instead (see `view:ask`). Each call replaces all the dropdowns, and `nil` or `{}` removes them. Kugutsu does not know what the dropdowns mean. Call it with a colon: `view.set_dropdowns(dropdowns)` raises an error instead of removing them.
- `on_select(id, value)` is called when an option other than the selected one is picked. The dropdown shows the pick at once; to undo it (e.g. the agent refused the change), call `set_dropdowns` again with the old `selected`. When the selection changes on the agent's side, call `set_dropdowns` with the new one; when you call it again for another reason, pass what the user picked last, or the dropdown goes back to the old selection.
- Chips: they are shown above the text while writing a message, and the × on a chip removes it. Enter sends them with the text to `on_submit` and clears them; with chips, a message with only whitespace is sent too. While a request waits for an answer the chips are hidden and kept, and they are not sent with a request's message. After `reload_config` they are dropped.
- The transcript scrolls, and follows new content while it is at the bottom.
- The input box is multi-line: it grows up to 8 lines and then scrolls. Enter sends (while a completion popup is open, Enter and Tab pick the candidate and Esc closes the popup; see below) and Shift+Enter inserts a new line; text with only whitespace is not sent unless there are chips. The arrow keys move by character and by visual line (wrapped lines included), Home and End go to the ends of the visual line, Backspace and Delete remove a character or the selection, Shift extends the selection, and Ctrl+A / C / X / V (Cmd on macOS) select all, copy, cut and paste. Ctrl+Left / Right (Option on macOS) move by word, and Ctrl+Backspace / Delete (Option on macOS) remove up to the start or end of a word; words follow Unicode word boundaries, so `bar.baz` is one word and each kanji or hiragana is a word of its own. On macOS, Cmd+Left / Right go to the ends of the visual line, Cmd+Up / Down to the start and end of the text, and Cmd+Backspace removes up to the start of the visual line. Ctrl+Z (Cmd+Z on macOS) undoes and Ctrl+Shift+Z (Cmd+Shift+Z; also Ctrl+Y on Linux) redoes: characters typed in a row, including what an input method commits, and characters removed in a row are undone together, and moving the cursor starts a new step. A paste is a step of its own. Sending, a request that puts the text aside, and `reload_config` clear what can be undone. Undo only changes the text: undoing a pick from the `@` popup brings back the typed word but keeps the chip, and a removed chip does not come back. The mouse places the cursor, selects by dragging and extends the selection with Shift+click. Input methods (IME) work as in a terminal: while text is being composed, Enter, Esc and the editing keys belong to the input method. While a request waits for an answer, what you were writing is put aside and comes back after the answer.
- Completion: typing `/` at the very start of the input, or `@` at the start of a word (at the start or after a space or a new line), opens a popup above the input box with the candidates from `view:set_completions`. Typing on filters them, ignoring case: exact matches first, then labels that start with what you typed, then the others, each in the order given, up to 100. Up and Down choose a candidate, and Tab, Enter or a click picks it. For `/`, picking replaces the word with `/` and the candidate followed by a space; when the word already is the chosen candidate (e.g. `/compact` fully typed), Enter sends instead. For `@`, picking removes the word (and one whitespace character after it, other than a new line) and adds the candidate as a chip whose label and value are the candidate's label, even when the word is fully typed; nothing of it stays in the text, so a plugin that offers `@` candidates should read `attachments` in `on_submit`. Esc closes the popup without interrupting; it stays closed for that word until the cursor leaves the word. Moving out of the word, selecting text, switching the focus or the window, and a pending request also close it. Full-width `＠` and `／` do not open it. Tab without a popup does nothing, and neither does Shift+Tab unless a dropdown uses it (see `cycle_key`), except that both switch the questions of a waiting request with `questions`. The popup is only offered while writing a message, not while writing the message for a request's option.
- Controls row: under the text, the dropdowns from `view:set_dropdowns`, a hint and a button. Clicking a dropdown, or pressing its `key`, opens its options above it, and clicking an option picks it; only one menu is open at a time. In an open menu, Up and Down move the highlight (wrapping around at the ends), Enter picks the highlighted option, and Esc or Tab closes the menu (Tab does not pick a hidden completion candidate). The menu also closes on a pick, a click outside it, a click on its dropdown, its `key` again, any other key or typed text, switching the tab, pane or window, and when its dropdown is removed. Other keys go on as usual after closing it: a number key picks an option of a waiting request, and a letter is typed. While text is being composed, keys belong to the input method: they close the menu, but do not move the highlight, and dropdown keys do nothing. The menus and the completion popup are drawn over the rest of the window, so they are not cut off by a short pane. The completion popup is hidden while a menu is open and comes back when it closes. The dropdowns and their keys also work while a request waits for an answer, except for keys that switch the questions of a request with `questions`. The button sends like Enter, and is disabled when there is nothing to send, while a request waits, and while text is being composed. While the working row is shown, it is a stop button that calls `on_interrupt`, even while a request waits or a message for one is being written (where Esc only leaves the message). Clicking it does not pick a completion candidate.
- The text uses `font_size` and code uses `font_family`, like the terminal. The colors come from the theme, with `diff_added` and `diff_removed` for diffs.
- Once the view is closed, these methods do nothing, `append` and `ask` return `nil`, and pending `ask` callbacks are not called; clean up in `on_close`. They raise an error on a terminal view.
- After `reload_config`, a detached chat view keeps its items, but its requests, working row and dropdowns go away and its input box is disabled.

### Panes

`kugutsu.pane.cwd()` returns the working directory of the active pane (the active pane of the active tab in the active workspace), so a plugin can open things where you are working instead of where Kugutsu was started.

```lua
kugutsu.keymap.set("<prefix>g", function()
  -- nil falls back to Kugutsu's working directory
  kugutsu.view.open({ kind = "terminal", cmd = { "lazygit" }, cwd = kugutsu.pane.cwd() })
end)
```

- It returns an absolute path, or `nil` when the directory cannot be determined. Have a fallback ready, e.g. `opts.cwd or kugutsu.pane.cwd() or os.getenv("PWD")`.
- In a terminal pane it is the directory of the program in the foreground: the shell, or a program started from it. The directory is read when you call `cwd()`. It is `nil` when that program cannot be inspected (e.g. it runs as another user) and, on Linux, when its directory has been removed. Symbolic links in the path are resolved.
- In a chat view it is `nil`.
- Call it from mapped functions and callbacks (timers, `kugutsu.system`, `kugutsu.process` and `kugutsu.view` callbacks). While `init.lua` and plugins are loading, on startup and on `reload_config`, it returns `nil`.
- It is the pane that is active while the function runs. In a mapped function, `kugutsu.action.*` runs after the function, so `kugutsu.action.new_tab()` followed by `kugutsu.pane.cwd()` still gives the directory of the pane where the key was pressed.
- A directory whose name is not UTF-8 is returned as its raw bytes. `kugutsu.view.open` only takes a UTF-8 `cwd`, so such a directory cannot be passed to it.

### External plugins (Nix)

A symlink or a directory without `.git` under `$XDG_DATA_HOME/kugutsu/plugins/` is **external**: `kugutsu install` never clones, checks out or removes it, and Kugutsu loads it like any other plugin when its name is in the spec. This way plugins can be provided from the Nix store, and the same `init.lua` works on machines with and without Nix.

### Home Manager

The flake provides a [Home Manager](https://github.com/nix-community/home-manager) module that installs Kugutsu and links plugins from the Nix store, so a Nix setup does not need `kugutsu lock` or `kugutsu install`:

```nix
# flake.nix
inputs.kugutsu.url = "github:myuron/kugutsu";

# home.nix
{ inputs, pkgs, ... }:
{
  imports = [ inputs.kugutsu.homeManagerModules.default ];

  programs.kugutsu = {
    enable = true;
    plugins = [
      (pkgs.fetchFromGitHub {
        name = "catppuccin.kugutsu"; # the plugin name in the spec
        owner = "myuron";
        repo = "catppuccin.kugutsu";
        rev = "v1.0.0";
        hash = "sha256-...";
      })
      { name = "notes.kugutsu"; src = ./notes; }
    ];
    initLua = ''
      kugutsu.plugins.setup({ "myuron/catppuccin.kugutsu", "me/notes.kugutsu" })
    '';
  };
}
```

| Option | Default | Description |
| ------ | ------- | ----------- |
| `enable` | `false` | Install Kugutsu |
| `package` | the package of this flake | The Kugutsu package |
| `plugins` | `[ ]` | Plugins linked to `$XDG_DATA_HOME/kugutsu/plugins/<name>`: a derivation, whose name is the plugin name, or `{ name, src }` |
| `initLua` | `null` | Contents of `$XDG_CONFIG_HOME/kugutsu/init.lua`. When `null`, the file is not managed |

- The links are external plugins, so `kugutsu install` leaves them alone, and the same `init.lua` works on machines without Nix.
- The name of each plugin must match its name in the spec (the last part of its URL without `.git`, or `name`). A plugin is loaded only when it is in the spec.
- `fetchFromGitHub` names its result `source` unless `name` is given; pass `name`, or use the `{ name, src }` form.
- Two plugins with the same name are an error.

## License

Kugutsu is licensed under the [MIT License](LICENSE).
