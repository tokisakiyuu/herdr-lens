# rimuru-tui

Rimuru Harness opens a Herdr overlay for the focused pane. The header shows
the detected agent, its status, the project directory, and the Git branch
when available. Press `1`, `2`, or `3` to switch between Refs, Git, and Files.
Press `?` to open keyboard help and `?`, `Esc`, or `q` to close it. While
editing a Files search, `?` is part of the query.

In Refs, cyan marks URLs and OSC 8 hyperlinks, yellow marks file locations,
and green marks existing files. The snapshot keeps its original terminal
coordinates and ANSI colors, with a floating status badge and target tooltip.
Press `v` to open the reference drawer over the right side of the snapshot.
Relative paths resolve against the pane's
working directory, then its Git root. The list groups and deduplicates targets.
File targets copy as resolved paths with an optional `:row:col` suffix.

| Key | Action |
| --- | --- |
| `hjkl` or arrows | Move the snapshot cursor or navigate the focused list |
| `Tab` / `Shift+Tab` | Jump forward or back through references |
| `f` / `v` | Switch focus / toggle the reference list |
| `y` | Copy the selected target via OSC 52 |
| `Enter` | Open an HTTP(S) URL when enabled, or jump to a local file preview in Files |
| `r` | Recapture the original pane and its session metadata |
| `q` / `Esc` | Close the preview or overlay |

Refs disables opening HTTP(S) URLs when any of `SSH_CONNECTION`,
`SSH_CLIENT`, or `SSH_TTY` is nonempty in the overlay environment. On Linux,
it also disables opening when both `DISPLAY` and `WAYLAND_DISPLAY` are empty
or unset. Press `y` to copy a link via OSC 52. Set
`RIMURU_TUI_OPEN_URL=off` to disable browser opening explicitly.
The values `disable` and `none` have the same effect.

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
| `o` | Open the working-tree file in Files at the visible hunk's new-side line |
| `y` | Copy the selected file's absolute path via OSC 52 |
| `r` | Refresh the Git status, diff, and source pane context |
| `q` / `Esc` | Return from the expanded diff to the list, or exit |

## Files and previews

Files shows a collapsible tree rooted at the Git root or the pane's working
directory. Folders appear before files at each level. Projects with up to 150
files start fully expanded. Larger projects start with top-level folders
expanded.

| Key | Files action |
| --- | --- |
| `j` / `k` / `↓` / `↑` | Select a node and preview the file or see a directory summary |
| `Enter` / `Space` | Toggle the selected folder |
| `l` / `→` | Expand a folder or move to its first visible child |
| `h` / `←` | Collapse an expanded folder or move to its parent |
| `/` | Filter paths and expand matching branches. `Enter` confirms, and `Esc` cancels or clears the filter |
| `Enter` / `z` | Expand the selected file preview. `q` returns to the tree |
| `.` / `r` / `y` | Toggle hidden and ignored files, refresh the tree, or copy the selected absolute path |

Refs and Git jumps expand the target's parent folders and select the file.
Line and column references also work for files outside the project. Text
previews use the Dracula theme and the extended two-face syntax set, including
TOML, TypeScript, TSX, JSX, Rust, and Dockerfiles. In an expanded preview, use
`j`/`k` to scroll, `Ctrl+d`/`Ctrl+u` for half
pages, `g`/`G` to jump to the ends, and `h`/`l` to scroll horizontally.

In an expanded text preview, `j`/`k` and the arrow keys move the line cursor.
Press `Space` to toggle the current line, or `v`/`V` to anchor a range.
Move the cursor to adjust the range, then press `v` again to lock it.
`Esc` clears selected lines before returning to the tree.

Press `c` with lines selected to write a comment. `Enter` inserts text such
as `@src/main.rs:37-40 Review this branch` into the original pane's agent
input and leaves it ready for you to send. `Esc` closes the comment editor
and keeps the selected lines.

Text previews support UTF-8 files up to 4 MiB. Image previews support PNG,
JPEG, GIF, WebP, BMP, and ICO up to 32 MiB and 16 megapixels. Animated images
show the first frame. Image display requires a Kitty graphics-compatible
client and Herdr's `terminal.kitty_graphics` setting enabled.

Rimuru draws its interface without borders. Herdr controls the outer pane
frame through `ui.pane_outer_borders` in its configuration.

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

| Herdr action | Startup tab |
| --- | --- |
| `rimuru-tui.open` | Refs by default |
| `rimuru-tui.open-git` | Git |
| `rimuru-tui.open-files` | Files |

To change the default, set `RIMURU_TUI_TAB=refs|git|files` in the action's
environment. The executable also accepts `open --tab refs|git|files`, which
takes precedence over the environment variable. The Git and Files actions
pass this flag.

For shortcuts, add these bindings to Herdr's `config.toml` and run
`herdr server reload-config`.

```toml
[[keys.command]]
key = "prefix+shift+u"
type = "plugin_action"
command = "rimuru-tui.open"
description = "Open Rimuru Harness"

[[keys.command]]
key = "prefix+shift+g"
type = "plugin_action"
command = "rimuru-tui.open-git"
description = "Open Rimuru Git Diff"

[[keys.command]]
key = "prefix+shift+f"
type = "plugin_action"
command = "rimuru-tui.open-files"
description = "Open Rimuru Files"
```
