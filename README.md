<p align="center">
  <img src="assets/logo.svg" alt="Herdr Lens" width="128" />
</p>

<h1 align="center">Herdr Lens</h1>

<p align="center">
  An agent harness companion overlay for <a href="https://herdr.dev">Herdr</a>: 1:1 reference spotlight, Git diff &amp; commit history, code/Markdown/Kitty image previews, and PR-style inline review feedback.
</p>

---

## Features

- **Refs spotlight.** Highlight OSC 8 hyperlinks, URLs, and file locations in a borderless 1:1 view of the pane's visible output. Jump straight to a file or line range.
- **Git diffs and history.** Browse staged, unstaged, and untracked changes, then step through first-parent history with `HEAD`, `HEAD~1`, and so on. Navigate by hunk or open the corresponding working-tree file.
- **Files and previews.** Browse a collapsible file tree with `two-face` syntax highlighting, rendered Markdown, and Kitty image previews. Use the keyboard, mouse, or touch, with a single-panel layout on narrow screens.
- **Inline review.** Select ranges and leave PR-style comments across multiple files. Review the queue, then insert the batch into the original agent's input with one shortcut.

## Demo

<table>
  <tr>
    <th align="center" width="75%">Desktop</th>
    <th align="center" width="25%">Mobile</th>
  </tr>
  <tr>
    <td align="center" valign="middle">

https://github.com/user-attachments/assets/aad49eb6-9d1f-4517-8bcd-deda6ae6812e

</td>
    <td align="center" valign="middle">

https://github.com/user-attachments/assets/5b4dbfa6-9d8f-470c-b249-f1f917808faa

</td>
  </tr>
</table>

## Installation

Install on a Linux or macOS host running Herdr **0.9.5 or newer**. The installer downloads the prebuilt executable for your host and verifies its SHA-256 checksum. A successful download requires no Rust toolchain. [Herdr plugin installation docs](https://herdr.dev/tui/docs/plugins/#install-and-link)

```sh
herdr plugin install tokisakiyuu/herdr-lens
```

Prebuilt binaries are available for Apple Silicon, Intel Macs, and x86-64 or ARM64 Linux once that version is released. The installer uses `curl` or `wget` and `sha256sum` or `shasum`. If the archive is unavailable or fails verification, installation falls back to a local Cargo build. Set `HERDR_LENS_BUILD_FROM_SOURCE=1` when running the install command to build from source directly. Source builds need Rust and Cargo on the host's `PATH`, and the Git view uses the host's `git` executable.

Add this binding to `~/.config/herdr/config.toml`. Set `pane_outer_borders = false` under your existing `[ui]` section, if present, to remove the outer pane frame for a seamless Refs overlay. [Herdr configuration docs](https://herdr.dev/tui/docs/configuration/#ui-and-sidebar)

```toml
[ui]
pane_outer_borders = false

[[keys.command]]
key = "prefix+shift+u"
type = "plugin_action"
command = "herdr-lens.open"
description = "Open Herdr Lens"
```

```sh
herdr server reload-config
```

Press `prefix+shift+u` in a focused pane to open Herdr Lens. Press it again while the overlay is focused to close it.

### Optional actions and settings

| Action | Startup view |
| --- | --- |
| `herdr-lens.open` | Refs by default |
| `herdr-lens.open-git` | Git |
| `herdr-lens.open-files` | Files |

Set `HERDR_LENS_TAB` to `refs`, `git`, or `files` in the action's environment to change the default. An explicit `open --tab refs`, `open --tab git`, or `open --tab files` argument takes precedence. Set `HERDR_LENS_OPEN_URL=off` to disable browser opening. `disable` and `none` are equivalent.

### Local development

From a checkout, build and link the plugin on the Herdr host. [Herdr local plugin docs](https://herdr.dev/tui/docs/plugins/#install-and-link)

```sh
cargo build --release --locked
herdr plugin link "$PWD"
herdr plugin action invoke herdr-lens.open
```

### Publishing a release

Update the version in `Cargo.toml` and `herdr-plugin.toml`, refresh the project version in `Cargo.lock` with `cargo check`, then commit those changes. Tag the commit with the matching version (for example, `git tag v0.1.0`) and push the tag (`git push origin v0.1.0`). The Release workflow checks the version, runs CI, and uploads all four archives plus `SHA256SUMS.txt`. A manual run uses the version in `Cargo.toml` at the selected ref.

## Usage & Keybindings

| Key | Action |
| --- | --- |
| `1` / `2` / `3` | Switch to Refs, Git, or Files |
| `r` | Refresh the current view |
| `?` | Open or close the context menu |
| `p` | Open the Review queue |
| `S` / `Ctrl+s` | Insert the queued review into the agent's input and close the overlay |
| `Esc` | Dismiss the current popup or cancel a temporary mode |
| `q` | Quit the overlay |

Search and comment editors capture text input while they are active.

### Refs

The snapshot preserves the pane's terminal coordinates. Cyan marks links, amber marks file locations, and green marks file paths. Relative paths resolve against the pane's working directory, then the Git root. Local `file:///` links and path references can open at a specific line, column, or line range.

| Key | Action |
| --- | --- |
| `Tab` / `j` / `l` / `↓` / `→` | Select the next reference |
| `Shift+Tab` / `k` / `h` / `↑` / `←` | Select the previous reference |
| `v` / `f` | Toggle the reference drawer or switch focus to or from the open drawer |
| `Enter` | Open a local target in Files or an HTTP(S) URL in the browser when allowed |
| `y` | Copy the selected target via OSC 52 |
| `Esc` | Close the reference drawer |

### Git

The list groups changes under Staged, Unstaged, Untracked, and Commit. The selected diff shows old and new line numbers. Commit starts at `HEAD` and follows its first parents back to the root commit.

| Key | Action |
| --- | --- |
| `j` / `k` or `↓` / `↑` | Select a heading or file, or move the cursor in the expanded diff |
| `h` / `l` or `←` / `→` | Collapse or expand the current group in the list, or pan horizontally in the diff |
| `[` / `]` | Browse older or newer commits in the Commit group, or jump between hunks in the expanded diff |
| `<` / `>` | Browse older or newer commits in the Commit group |
| `Enter` | Expand a collapsed group or open a selected diff. In an expanded text diff, jump to the working-tree line in Files |
| `o` / `y` | Open the selected file in Files or copy its absolute path |
| `e` | Toggle the Changes list and expanded diff |

### Files & Inline Review

The tree starts at the Git root or the pane's working directory. Refs and Git jumps expand the target's parent directories. A jump with a line location also selects the target range for review. Files outside the tree can still open directly.

| Key | Action |
| --- | --- |
| `j` / `k` or `↓` / `↑` | Select a tree item or move the cursor in the expanded preview |
| `Enter` | Toggle a directory or expand a file preview |
| `h` / `l` or `←` / `→` | Collapse a directory or go to its parent, or expand it or go to its first child. In source previews, pan horizontally |
| `e` | Toggle the file tree and expanded preview |
| `/` in the tree / `f` | Filter files by path. `Enter` confirms, and `Esc` cancels or clears the filter |
| `.` / `y` | Toggle hidden and ignored files or copy the selected absolute path |
| `m` | Toggle rendered Markdown and source in the expanded preview |
| `v` / `V` | Start or lock a visual line range. Press `vv` to select one line |
| `x` / `d`, `X`, `[` / `]` | Remove the current range, clear all ranges, or jump between ranges |
| `a` / `c` | Toggle a whole-file reference or comment on the current range or file |

Use `Ctrl+d` / `Ctrl+u` for half-page movement, or `g` / `G` to jump to the start or end of a text preview or diff. Markdown files (`.md`, `.markdown`, `.mdx`) open rendered. Selections and inline comments keep their source line numbers across rendered and source views.

Press `Enter` in a comment editor to save the inline card to the local queue. Open the queue with `p` or the **Review** badge. Press `Enter` to jump to an item or `x` / `d` to remove it. The queue lasts for the current overlay session. `Esc` closes the editor or queue, cancels Visual mode, or clears the current selections.

From any view or inside the queue, press `S` or `Ctrl+s` to paste the batch into the original agent's input. Herdr Lens leaves the draft ready to edit or submit. Items are sorted by path, with whole-file references before line ranges.

```text
[README.md]
[src/main.rs:37-40]
Review this branch.
```

### In-Preview Search (/ & n/N)

Press `/` in an expanded Files text or Markdown preview or an expanded Git text diff. Results highlight as you type, and the footer shows the current match and total. Lowercase queries ignore case. A query containing any uppercase letter is case-sensitive.

Press `Enter` to keep the results and `n` / `N` to cycle forward or backward. `Esc` clears the search. Switching Markdown views with `m` searches the newly visible representation.

### Mouse, Touch & Narrow Screens

Click or tap a tab, file, diff line, reference, or menu action. In Refs, tap a reference once to select it and again to open it. In Files, tap a folder to toggle it, drag across preview lines to select a range, or tap a saved comment to edit it. Swipe horizontally over source or a diff to pan long lines.

Below 76 columns, the Refs drawer moves to the bottom. Git and Files switch to single-panel layouts, where tapping a file opens its preview. Use `e` to toggle the list.

### Context Menu (?)

Press or tap `?` to see actions available in the current view. Click a row to run it, scroll when the menu exceeds the screen height, and press `Esc` or click outside to dismiss it.

## Requirements & Limits

- **Clipboard.** The outer terminal needs OSC 52 support for `y` to copy.
- **Images.** Use a Kitty-compatible outer terminal and keep `terminal.kitty_graphics = true` in Herdr. Image previews support PNG, JPEG, GIF, WebP, BMP, and ICO up to 32 MiB and 16 megapixels, with an 8,192-pixel limit per side. Animated images show their first frame. [Herdr Kitty graphics docs](https://herdr.dev/tui/docs/configuration/#kitty-graphics)
- **Text.** File previews support UTF-8 text up to 4 MiB.
- **Browser opening.** HTTP(S) links use `open` on macOS or `xdg-open` on Linux. Opening is disabled when `SSH_CONNECTION`, `SSH_CLIENT`, or `SSH_TTY` is nonempty. On Linux it is also disabled when both `DISPLAY` and `WAYLAND_DISPLAY` are empty or unset. Use `y` to copy the URL.
- **Review paste.** The source pane needs a detected agent and bracketed paste enabled. Herdr Lens pastes the review and sends two `Shift+Enter` keystrokes so there is room to append a note.

## License

[MIT](LICENSE) © 2026 tokisakiyuu.
