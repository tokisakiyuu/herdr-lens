# herdr-lens

Herdr Lens opens a Herdr overlay for the focused pane. The Git and Files
headers show the tabs and current branch when it fits. The Refs HUD shows
the tabs, queued Review count when present, and `?`. Press `1`, `2`,
or `3` to switch between Refs, Git, and Files. Press `r` to refresh the
current view, `p` to browse the Review queue, or `q` to quit Herdr Lens.
If you use the Herdr binding below, `prefix+shift+u` also closes the overlay.
In Files search and comment editors, these keys enter text.
`Esc` dismisses the active popup or cancels the current temporary mode.

Press or tap `?` to open the lower-right context menu. It shows actions
available in the current view and state. Click an action to run it, scroll
with the wheel or arrow keys when the menu is taller than the screen, and
press `?` or `Esc` or click outside to close it.

Tabs, menu actions, and the Review badge also respond to terminal mouse and
touch events. Below 76 columns, Refs puts its drawer at the bottom and wraps
long targets. Files and Git show one panel at a time. Tap a file or press
`Enter` to open its preview. Use `e` to switch between the list and preview
in Files and Git. In Files, `f` opens the tree in search mode.

In source previews and Git diffs, swipe sideways on one row or use a
horizontal wheel gesture to pan across long lines. Drag across rows in
Files to select them. Rendered Markdown wraps to the viewport width.

In expanded Files text and Markdown previews and expanded Git diffs, press
`/` to search within the view. Results highlight as you type, with the
current match and total shown in the footer. A lowercase query ignores case.
Any uppercase letter makes matching case-sensitive. Press `Enter` to keep
the results, `n` / `N` to cycle through them, and `Esc` to clear the search.
Markdown searches the current rendered or source view and updates when you
switch with `m`.

In Refs, tap a reference to select it, then tap it again to open it. The
tooltip shows the target on one line when it fits and wraps longer targets
to the available width. Use `y` to copy the selected target.
In Files, tap a directory to toggle it, tap a file to
preview it, and tap the selected file to expand it. Click a preview row to
move the cursor, drag across rows and release to queue a selection, or
click a saved comment to edit it.

In Refs, cyan marks URLs and OSC 8 hyperlinks, yellow marks file locations,
and green marks existing files. The snapshot keeps its original terminal
coordinates and ANSI colors, with a floating status badge and target tooltip.
Press `v` to open the reference drawer over the right side of the snapshot.
Relative paths resolve against the pane's
working directory, then its Git root. The list groups and deduplicates targets.
File targets copy as resolved paths with an optional `:row:col` suffix.

| Key | Action |
| --- | --- |
| `Tab` / `j` / `l` / `↓` / `→` | Jump to the next highlighted reference |
| `Shift+Tab` / `k` / `h` / `↑` / `←` | Jump to the previous highlighted reference |
| `f` / `v` | Switch focus / toggle the reference list |
| `y` | Copy the selected target via OSC 52 |
| `Enter` | Open an HTTP(S) URL when enabled, or jump to a local file preview in Files |
| `r` | Recapture the original pane and its session metadata |
| `Esc` | Close the reference drawer |

Refs disables opening HTTP(S) URLs when any of `SSH_CONNECTION`,
`SSH_CLIENT`, or `SSH_TTY` is nonempty in the overlay environment. On Linux,
it also disables opening when both `DISPLAY` and `WAYLAND_DISPLAY` are empty
or unset. Press `y` to copy a link via OSC 52. Set
`HERDR_LENS_OPEN_URL=off` to disable browser opening explicitly.
The values `disable` and `none` have the same effect.

## Git changes

Git groups staged, unstaged, untracked, and committed files. Each group
lists flat paths sorted by component, with status badges and line counts.
The Commit section starts at `HEAD` and follows first-parent history through
the root commit. The right panel shows the selected patch with old and new
line numbers. Untracked text appears as added lines, and untracked images
preview inline on terminals with Kitty graphics support.

| Key | Git action |
| --- | --- |
| `j` / `k` or ↑/↓ | Select a section heading or file |
| `h` / `l` or ←/→ in the list | Collapse or expand the current section. Press `l` on an expanded heading to select its first file |
| `Enter` on a collapsed heading or click a heading | Expand the section. Clicking also collapses an expanded section |
| `[` / `<` and `]` / `>` in the Commit section | Browse older and newer commits |
| `Enter` / `e` in the list | Expand the diff |
| `j` / `k`, `Ctrl+d` / `Ctrl+u`, `g` / `G` | Move the cursor in the expanded diff |
| `h` / `l` | Scroll the expanded diff horizontally |
| `[` / `]` in the expanded diff | Jump to the previous or next hunk |
| `Enter` in the expanded diff or `o` | Open the corresponding working-tree line in Files |
| Click a diff line | Move the cursor. Click the selected line again to open it in Files |
| `e` in the expanded diff | Return to the change list |
| `y` | Copy the selected file's absolute path via OSC 52 |
| `r` | Refresh the Git status, diff, and source pane context |

## Files and previews

Files shows a collapsible tree rooted at the Git root or the pane's working
directory. Folders appear before files at each level. Projects with up to 150
files start fully expanded. Larger projects start with top-level folders
expanded.

| Key | Files action |
| --- | --- |
| `j` / `k` / `↓` / `↑` | Select a node and preview the file or see a directory summary |
| `Enter` | Toggle the selected folder or expand the selected file’s preview |
| `l` / `→` | Expand a folder or move to its first visible child |
| `h` / `←` | Collapse an expanded folder or move to its parent |
| `/` / `f` | Filter paths and expand matching branches. `Enter` confirms, and `Esc` cancels or clears the filter |
| `e` | Toggle between the file tree and expanded preview |
| `a` / `c` | Toggle the whole-file reference or open a whole-file comment above its preview |
| `.` / `r` / `y` | Toggle hidden and ignored files, refresh the tree, or copy the selected absolute path |

Refs and Git jumps expand the target's parent folders and select the file.
Line and column references also work for files outside the project. Text
previews use the Dracula theme and the extended two-face syntax set, including
TOML, TypeScript, TSX, JSX, Rust, and Dockerfiles. In an expanded preview, use
`j`/`k` to scroll, `Ctrl+d`/`Ctrl+u` for half
pages, `g`/`G` to jump to the ends, and `h`/`l` to scroll horizontally.

Markdown files (`.md`, `.markdown`, and `.mdx`) open in a rendered view with
wrapped prose, tables, and syntax-highlighted fenced code. MDX files use
Markdown rendering, with JSX shown as text. Press `m` in the expanded preview to switch between rendered Markdown and
source. Both views share selections and inline comments. Line numbers in
the status bar and queued reviews refer to the Markdown source.

In an expanded text preview, a Refs or Git jump with a line number selects
the target range and moves the cursor to its first line.

| Key | Code review action |
| --- | --- |
| `v` / `V` | Start or lock a visual line range. Press `vv` to select one line |
| `x` / `d` | Remove the selection under the cursor |
| `X` | Clear all line selections in the current file |
| `[` / `]` | Jump to the previous or next selection |
| `a` | Toggle the whole-file reference if nothing is selected. Line selections are already queued |
| `c` | Comment below the current or only selection. An active visual range locks first. With no selection, comment above the preview |
| `e` | Return to the tree and keep the queued review |
| `Esc` | Cancel the comment editor or visual range, or clear line selections |

Line selections and comments are queued locally in the current Herdr Lens
session. Press `Enter` in a comment editor to save the card. Press `c` again
to edit it. Removing a selection also removes its queued comment. The file
tree marks queued files with `●`, and the bottom status line shows the item count.

Open the Review queue from any tab with `p` or by clicking the
`Review N` badge. Use `j` / `k`, arrow keys, or the wheel to select an item.
Press `Enter` or click an item to open its file and jump to the range or
file top. Use `x` / `d` to remove the highlighted item, or `Esc` to close
the queue.

Press `S` or `Ctrl+s` from any tab or inside the queue to insert all items
into the original Agent input and close Herdr Lens. The batch is sorted by path,
with each whole-file item before its line ranges. For example:

```text
[README.md]
[src/main.rs]
Review the entry point.
[src/main.rs:37-40]
Review this branch.
[src/main.rs:52]
```

Reviews use Herdr's paste API and require a detected Agent with bracketed
paste enabled. After pasting, Herdr Lens sends two Shift+Enter keystrokes so
you can add a note before sending.

Text previews support UTF-8 files up to 4 MiB. Image previews support PNG,
JPEG, GIF, WebP, BMP, and ICO up to 32 MiB and 16 megapixels. Animated images
show the first frame. Image display requires a Kitty graphics-compatible
client and Herdr's `terminal.kitty_graphics` setting enabled.

Herdr Lens draws its interface without borders. Herdr controls the outer pane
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
herdr plugin action invoke herdr-lens.open
```

| Herdr action | Startup tab |
| --- | --- |
| `herdr-lens.open` | Refs by default |
| `herdr-lens.open-git` | Git |
| `herdr-lens.open-files` | Files |

To change the default, set `HERDR_LENS_TAB=refs|git|files` in the action's
environment. The executable also accepts `open --tab refs|git|files`, which
takes precedence over the environment variable. The Git and Files actions
pass this flag.

For shortcuts, add these bindings to Herdr's `config.toml` and run
`herdr server reload-config`.

```toml
[[keys.command]]
key = "prefix+shift+u"
type = "plugin_action"
command = "herdr-lens.open"
description = "Open Herdr Lens"

[[keys.command]]
key = "prefix+shift+g"
type = "plugin_action"
command = "herdr-lens.open-git"
description = "Open Herdr Lens Git"

[[keys.command]]
key = "prefix+shift+f"
type = "plugin_action"
command = "herdr-lens.open-files"
description = "Open Herdr Lens Files"
```
