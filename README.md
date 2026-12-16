# rimuru-tui

Rimuru Harness opens a Herdr overlay for the focused pane. The header shows
the detected agent, its status, the project directory, and the Git branch
when available. Press `1`, `2`, or `3` to switch between Refs, Git, and Files.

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
| `Enter` | Open an HTTP(S) URL or preview a local text or image file |
| `r` | Recapture the original pane and its session metadata |
| `q` / `Esc` | Close the preview or overlay |

## Git changes

Git lists staged, unstaged, and untracked paths with status badges and line
counts. The right panel shows the selected patch with old and new line
numbers. Untracked text appears as added lines, and untracked images preview
inline on terminals with Kitty graphics support.

| Key | Git action |
| --- | --- |
| `j` / `k` or arrows | Select a changed file |
| `Enter` / `z` | Expand or restore the diff panel |
| `j` / `k`, `Ctrl+d` / `Ctrl+u`, `g` / `G`, `h` / `l` | Scroll the expanded diff |
| `[` / `]` | Jump to the previous or next hunk |
| `o` | Open the working-tree file at the visible hunk's new-side line |
| `y` | Copy the selected file's absolute path via OSC 52 |
| `r` | Refresh the Git status, diff, and source pane context |
| `q` / `Esc` | Close the file popup, return to the list, or exit |

## Files and previews

Files browses the Git root or the pane's working directory. Move with `j`/`k`
or the arrow keys to update the preview. Press `/` to filter paths, `Enter` to
confirm the filter, or `Esc` to cancel or clear it. Press `.` to include hidden
and ignored files, `r` to rescan, and `y` to copy the selected path. Press
`Enter` or `z` to expand the preview and `q` or `Esc` to return to the list.

Text previews show syntax highlighting and line numbers. In an expanded
preview or a Refs popup, use `j`/`k` to scroll, `Ctrl+d`/`Ctrl+u` for half
pages, `g`/`G` to jump to the ends, and `h`/`l` to scroll horizontally.
Text previews support UTF-8 files up to 4 MiB. Image previews support PNG,
JPEG, GIF, WebP, BMP, and ICO up to 32 MiB and 16 megapixels. Animated images
show the first frame. Image display requires a Kitty graphics-compatible
client and Herdr's `terminal.kitty_graphics` setting enabled.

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
