# rimuru-tui

Rimuru Harness opens a Herdr overlay for the focused pane. The header shows
the detected agent, its status, the project directory, and the Git branch
when available. Press `1`, `2`, or `3` to switch between Refs, Git, and Files.
Git and Files are placeholders for Milestone 2.

In Refs, cyan marks URLs and OSC 8 hyperlinks, yellow marks file locations,
and green marks existing files. Relative paths resolve against the pane's
working directory, then its Git root. The list groups and deduplicates targets.
File targets copy as resolved paths with an optional `:row:col` suffix.

| Key | Action |
| --- | --- |
| `hjkl` or arrows | Move the snapshot cursor or navigate the focused list |
| `Tab` / `Shift+Tab` | Jump forward or back through references |
| `f` / `v` | Switch focus / toggle the reference list |
| `y` | Copy the selected target via OSC 52 |
| `Enter` | Open an HTTP(S) URL or preview a local text file |
| `r` | Recapture the original pane and its session metadata |
| `q` / `Esc` | Close the preview or overlay |

## Run in Herdr

Build on the Herdr server host. The plugin requires Herdr 0.9.5 or later.
Clipboard writes require OSC 52 support on the client terminal, and browser
opening uses `open` on macOS or `xdg-open` on Linux on the plugin host.

```sh
cargo build --release --locked
herdr plugin link "$PWD"
printf '\033]8;;https://example.com/demo\033\\View details\033]8;;\033\\\n'
printf '%s\n' 'https://example.com Cargo.toml:2:1 ./README.md'
herdr plugin action invoke rimuru-tui.open
```

For a shortcut, add this binding to Herdr's `config.toml` and run
`herdr server reload-config`.

```toml
[[keys.command]]
key = "prefix+shift+u"
type = "plugin_action"
command = "rimuru-tui.open"
description = "Open Rimuru Harness"
```
