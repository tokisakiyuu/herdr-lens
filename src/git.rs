//! Git status, first-parent commit history, and parsed unified diffs.

use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::File,
    io::{BufRead, BufReader, Read},
    ops::Range,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    Result,
    file::{MAX_TEXT_BYTES, as_text, image_format},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Staged,
    Unstaged,
    Untracked,
    Commit,
}

impl Group {
    pub const ALL: [Self; 4] = [Self::Staged, Self::Unstaged, Self::Untracked, Self::Commit];
}

pub struct Commit {
    pub hash: String,
    pub short_hash: String,
    pub subject: String,
    pub changes: Vec<Change>,
    parent: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stats {
    Lines {
        added: usize,
        removed: usize,
    },
    Binary,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub group: Group,
    pub badge: char,
    pub path: PathBuf,
    pub original: Option<PathBuf>,
    pub stats: Stats,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Metadata,
    Hunk,
    Added,
    Removed,
    Context,
}

#[derive(Debug)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub text: String,
}

#[derive(Debug)]
pub struct Hunk {
    pub lines: Range<usize>,
    pub new_start: usize,
}

#[derive(Debug, Default)]
pub struct Diff {
    pub lines: Vec<DiffLine>,
    pub hunks: Vec<Hunk>,
}

pub enum Content {
    Patch(Diff),
    Image,
    Message(&'static str),
}

pub fn changes(root: &Path) -> Result<Vec<Change>> {
    let status = git_output(command(root).args([
        "status",
        "--porcelain=v1",
        "-z",
        "-uall",
        "--find-renames",
    ]))?;
    let mut changes = parse_status(&status)?;
    for group in [Group::Staged, Group::Unstaged] {
        if changes.iter().any(|change| change.group == group) {
            let copies = changes
                .iter()
                .any(|change| change.group == group && change.badge == 'C');
            let output = git_output(diff_command(root, group, copies).args(["--numstat", "-z"]))?;
            let stats = parse_numstat(&output)?;
            for change in changes.iter_mut().filter(|change| change.group == group) {
                if let Some(&stats) = stats.get(&change.path) {
                    change.stats = stats;
                }
            }
        }
    }
    for change in changes
        .iter_mut()
        .filter(|change| change.group == Group::Untracked)
    {
        change.stats = match read_untracked(&root.join(&change.path)) {
            Ok(Untracked::Text(text)) => Stats::Lines {
                added: text.lines().count(),
                removed: 0,
            },
            Ok(Untracked::Image | Untracked::Binary) => Stats::Binary,
            Ok(Untracked::Unavailable(_)) | Err(_) => Stats::Unknown,
        };
    }
    Ok(changes)
}

pub fn commit_revision(depth: usize) -> String {
    if depth == 0 {
        "HEAD".into()
    } else {
        format!("HEAD~{depth}")
    }
}

pub fn commit(root: &Path, depth: usize) -> Result<Option<Commit>> {
    let revision = commit_revision(depth);
    let output = command(root)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{revision}^{{commit}}"),
        ])
        .output()?;
    if !output.status.success() {
        if output.status.code() == Some(1) {
            return Ok(None);
        }
        return Err(format!(
            "Could not resolve {revision}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }

    let hash = String::from_utf8(output.stdout)?.trim().to_owned();
    let info = git_output(command(root).args(["show", "-s", "--format=%h%x00%s%x00%P", &hash]))?;
    let info = String::from_utf8_lossy(&info);
    let mut fields = info.trim_end_matches('\n').splitn(3, '\0');
    let (Some(short_hash), Some(subject), Some(parents)) =
        (fields.next(), fields.next(), fields.next())
    else {
        return Err("Invalid Git commit metadata".into());
    };
    let mut commit = Commit {
        hash,
        short_hash: short_hash.into(),
        subject: subject.into(),
        changes: Vec::new(),
        parent: parents.split_whitespace().next().map(str::to_owned),
    };
    let mut names = Commit::diff_tree(root);
    names.args(["--name-status", "-z"]);
    commit.revisions(&mut names);
    let mut changes = parse_commit_changes(&git_output(&mut names)?)?;
    if !changes.is_empty() {
        let mut stats = Commit::diff_tree(root);
        stats.args(["--numstat", "-z"]);
        commit.revisions(&mut stats);
        let stats = parse_numstat(&git_output(&mut stats)?)?;
        for change in &mut changes {
            if let Some(&value) = stats.get(&change.path) {
                change.stats = value;
            }
        }
    }
    commit.changes = changes;
    Ok(Some(commit))
}

impl Commit {
    fn diff_tree(root: &Path) -> Command {
        let mut cmd = command(root);
        cmd.args([
            "diff-tree",
            "--root",
            "--no-commit-id",
            "-r",
            "-M",
            "-C",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
        ]);
        cmd
    }

    fn revisions(&self, cmd: &mut Command) {
        // Comparing with the first parent also gives merge commits a regular patch.
        if let Some(parent) = &self.parent {
            cmd.arg(parent);
        }
        cmd.arg(&self.hash);
    }

    pub fn content(&self, root: &Path, change: &Change) -> Result<Content> {
        let mut cmd = Self::diff_tree(root);
        cmd.args(["-p", "--unified=3"]);
        if matches!(change.badge, 'R' | 'C') {
            cmd.arg(format!("--diff-filter={}", change.badge));
        }
        self.revisions(&mut cmd);
        add_paths(&mut cmd, change);
        Ok(read_patch(&git_output(&mut cmd)?))
    }
}

fn parse_commit_changes(data: &[u8]) -> Result<Vec<Change>> {
    let mut changes = Vec::new();
    let mut fields = data
        .strip_suffix(&[0])
        .unwrap_or(data)
        .split(|&byte| byte == 0);
    while let Some(status) = fields.next().filter(|field| !field.is_empty()) {
        let badge = status[0];
        let first = native_path(fields.next().ok_or("Missing path in Git commit diff")?);
        let (path, original) = if matches!(badge, b'R' | b'C') {
            (
                native_path(
                    fields
                        .next()
                        .ok_or("Missing destination in Git commit diff")?,
                ),
                Some(first),
            )
        } else {
            (first, None)
        };
        changes.push(change(Group::Commit, badge, path, original));
    }
    sort_changes(&mut changes);
    Ok(changes)
}

pub fn content(root: &Path, change: &Change) -> Result<Content> {
    if change.group == Group::Untracked {
        return Ok(match read_untracked(&root.join(&change.path))? {
            Untracked::Text(text) => Content::Patch(Diff::added_file(&text)),
            Untracked::Image => Content::Image,
            Untracked::Binary => Content::Message("Binary file"),
            Untracked::Unavailable(message) => Content::Message(message),
        });
    }

    // Pass both names to retain a rename/copy as a single Git diff.
    let mut cmd = diff_command(root, change.group, change.badge == 'C');
    if change.badge == 'C' {
        cmd.arg("--diff-filter=C");
    }
    cmd.arg("--unified=3");
    add_paths(&mut cmd, change);
    Ok(read_patch(&git_output(&mut cmd)?))
}

fn add_paths(cmd: &mut Command, change: &Change) {
    cmd.arg("--").arg(&change.path);
    if let Some(original) = &change.original {
        cmd.arg(original);
    }
}

fn read_patch(bytes: &[u8]) -> Content {
    if bytes.is_empty() {
        return Content::Message("No textual changes");
    }
    let text = String::from_utf8_lossy(bytes);
    let diff = Diff::parse(&text);
    if diff.hunks.is_empty()
        && diff
            .lines
            .iter()
            .any(|line| line.text.starts_with("Binary files ") || line.text == "GIT binary patch")
    {
        return Content::Message("Binary file");
    }
    Content::Patch(diff)
}

fn command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .arg("--literal-pathspecs")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C");
    cmd
}

fn diff_command(root: &Path, group: Group, copies: bool) -> Command {
    let mut cmd = command(root);
    cmd.args([
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        if copies {
            "--find-copies"
        } else {
            "--find-renames"
        },
    ]);
    if group == Group::Staged {
        cmd.arg("--cached");
    }
    cmd
}

fn git_output(cmd: &mut Command) -> Result<Vec<u8>> {
    let output = cmd.output()?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let error = String::from_utf8_lossy(&output.stderr);
        Err(format!("Git exited with {}: {}", output.status, error.trim()).into())
    }
}

fn parse_status(data: &[u8]) -> Result<Vec<Change>> {
    let mut changes = Vec::new();
    let mut fields = data
        .strip_suffix(&[0])
        .unwrap_or(data)
        .split(|&byte| byte == 0);
    while let Some(record) = fields.next().filter(|record| !record.is_empty()) {
        let [index, worktree, b' ', path @ ..] = record else {
            return Err("Invalid Git porcelain status entry".into());
        };
        let path = native_path(path);
        let rename = matches!(index, b'R' | b'C') || matches!(worktree, b'R' | b'C');
        let source = if rename {
            Some(native_path(
                fields.next().ok_or("Missing source path in Git status")?,
            ))
        } else {
            None
        };
        match (*index, *worktree) {
            (b'?', b'?') => changes.push(change(Group::Untracked, b'?', path, None)),
            (b'!', b'!') => {}
            (b'D', b'D') | (b'A', b'A') | (b'U', _) | (_, b'U') => {
                changes.push(change(Group::Unstaged, b'U', path, None));
            }
            _ => {
                for (group, &badge) in [(Group::Staged, index), (Group::Unstaged, worktree)] {
                    if badge != b' ' {
                        let original = if matches!(badge, b'R' | b'C') {
                            source.clone()
                        } else {
                            None
                        };
                        changes.push(change(group, badge, path.clone(), original));
                    }
                }
            }
        }
    }
    sort_changes(&mut changes);
    Ok(changes)
}

fn sort_changes(changes: &mut [Change]) {
    changes.sort_by_cached_key(|change| {
        let components: Vec<_> = change
            .path
            .components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        (change.group, components, change.path.as_os_str().to_owned())
    });
}

fn change(group: Group, badge: u8, path: PathBuf, original: Option<PathBuf>) -> Change {
    Change {
        group,
        badge: char::from(badge),
        path,
        original,
        stats: Stats::Unknown,
    }
}

fn native_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(bytes))
}

fn parse_numstat(data: &[u8]) -> Result<HashMap<PathBuf, Stats>> {
    let mut fields = data
        .strip_suffix(&[0])
        .unwrap_or(data)
        .split(|&byte| byte == 0);
    let mut stats = HashMap::new();
    while let Some(record) = fields.next().filter(|record| !record.is_empty()) {
        let mut columns = record.splitn(3, |&byte| byte == b'\t');
        let (Some(added), Some(removed), Some(mut path)) =
            (columns.next(), columns.next(), columns.next())
        else {
            return Err("Invalid Git numstat entry".into());
        };
        if path.is_empty() {
            fields.next().ok_or("Missing numstat source path")?;
            path = fields.next().ok_or("Missing numstat destination path")?;
        }
        let count = |digits| {
            std::str::from_utf8(digits)
                .ok()
                .and_then(|text| text.parse().ok())
        };
        let value = match (added, removed) {
            (b"-", b"-") => Stats::Binary,
            _ => Stats::Lines {
                added: count(added).ok_or("Invalid Git insertion count")?,
                removed: count(removed).ok_or("Invalid Git deletion count")?,
            },
        };
        stats.insert(native_path(path), value);
    }
    Ok(stats)
}

enum Untracked {
    Text(String),
    Image,
    Binary,
    Unavailable(&'static str),
}

fn read_untracked(path: &Path) -> Result<Untracked> {
    if !path.symlink_metadata()?.is_file() {
        return Ok(Untracked::Unavailable("No preview for this file type"));
    }
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let header = reader.fill_buf()?;
    if image_format(path, header).is_some() {
        return Ok(Untracked::Image);
    }
    if header.contains(&0) {
        return Ok(Untracked::Binary);
    }
    let mut bytes = Vec::new();
    reader.take(MAX_TEXT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_TEXT_BYTES {
        return Ok(Untracked::Unavailable(
            "Text preview supports files up to 4 MiB",
        ));
    }
    if as_text(&bytes).is_none() {
        return Ok(Untracked::Binary);
    }
    Ok(Untracked::Text(String::from_utf8(bytes)?))
}

struct HunkCursor {
    old: usize,
    new: usize,
    old_left: usize,
    new_left: usize,
}

impl HunkCursor {
    fn from_header(text: &str) -> Option<Self> {
        let (ranges, _) = text.strip_prefix("@@ ")?.split_once(" @@")?;
        let (old, new) = ranges.split_once(' ')?;
        let (old, old_left) = line_range(old.strip_prefix('-')?)?;
        let (new, new_left) = line_range(new.strip_prefix('+')?)?;
        Some(Self {
            old,
            new,
            old_left,
            new_left,
        })
    }

    fn read(&mut self, line: &str) -> Option<DiffLine> {
        let (kind, old, new) = match line.as_bytes().first() {
            Some(b'+') if self.new_left > 0 => (LineKind::Added, false, true),
            Some(b'-') if self.old_left > 0 => (LineKind::Removed, true, false),
            Some(b' ') if self.old_left > 0 && self.new_left > 0 => (LineKind::Context, true, true),
            _ => return None,
        };
        let old = old.then(|| {
            self.old_left -= 1;
            let number = self.old;
            self.old = self.old.saturating_add(1);
            number
        });
        let new = new.then(|| {
            self.new_left -= 1;
            let number = self.new;
            self.new = self.new.saturating_add(1);
            number
        });
        Some(DiffLine {
            kind,
            old,
            new,
            text: line.to_owned(),
        })
    }
}

fn line_range(range: &str) -> Option<(usize, usize)> {
    let (start, count) = range.split_once(',').unwrap_or((range, "1"));
    Some((start.parse().ok()?, count.parse().ok()?))
}

impl Diff {
    fn parse(text: &str) -> Self {
        let mut diff = Self::default();
        let mut cursor = None;
        // Keep CR characters in line contents. Git uses LF as its record separator.
        for text in text.split_terminator('\n') {
            let index = diff.lines.len();
            if let Some(hunk) = HunkCursor::from_header(text) {
                diff.hunks.push(Hunk {
                    lines: index..index + 1,
                    new_start: hunk.new,
                });
                cursor = Some(hunk);
                diff.lines.push(DiffLine {
                    kind: LineKind::Hunk,
                    old: None,
                    new: None,
                    text: text.into(),
                });
            } else if let Some(line) = cursor.as_mut().and_then(|cursor| cursor.read(text)) {
                diff.hunks.last_mut().unwrap().lines.end = index + 1;
                diff.lines.push(line);
            } else {
                if text.starts_with("\\ ") && cursor.is_some() {
                    diff.hunks.last_mut().unwrap().lines.end = index + 1;
                } else {
                    cursor = None;
                }
                diff.lines.push(DiffLine {
                    kind: LineKind::Metadata,
                    old: None,
                    new: None,
                    text: text.into(),
                });
            }
        }
        diff
    }

    fn added_file(text: &str) -> Self {
        let count = text.lines().count();
        if count == 0 {
            return Self {
                lines: vec![DiffLine {
                    kind: LineKind::Metadata,
                    old: None,
                    new: None,
                    text: "Empty file".into(),
                }],
                hunks: Vec::new(),
            };
        }
        let mut lines = Vec::with_capacity(count + 2);
        lines.push(DiffLine {
            kind: LineKind::Hunk,
            old: None,
            new: None,
            text: format!("@@ -0,0 +1,{count} @@"),
        });
        for (index, text) in text.split_terminator('\n').enumerate() {
            lines.push(DiffLine {
                kind: LineKind::Added,
                old: None,
                new: Some(index + 1),
                text: format!("+{text}"),
            });
        }
        if !text.ends_with('\n') {
            lines.push(DiffLine {
                kind: LineKind::Metadata,
                old: None,
                new: None,
                text: "\\ No newline at end of file".into(),
            });
        }
        let end = lines.len();
        Self {
            lines,
            hunks: vec![Hunk {
                lines: 0..end,
                new_start: 1,
            }],
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn run(root: &Path, args: &[&str]) {
        git_output(
            command(root)
                .args([
                    "-c",
                    "user.name=Herdr Lens",
                    "-c",
                    "user.email=herdr-lens@example.org",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.autocrlf=false",
                ])
                .args(args),
        )
        .unwrap();
    }

    fn find<'a>(changes: &'a [Change], group: Group, path: &str) -> &'a Change {
        changes
            .iter()
            .find(|change| change.group == group && change.path == Path::new(path))
            .unwrap()
    }

    fn patch(root: &Path, item: &Change) -> Diff {
        match content(root, item).unwrap() {
            Content::Patch(diff) => diff,
            _ => panic!("Expected a diff for {}", item.path.display()),
        }
    }

    #[test]
    fn parses_nul_status_groups_renames_copies_and_literal_paths() {
        let data = b"MM file with spaces.rs\0R  renamed name.rs\0old name.rs\0A  stage.txt\0 D removed.txt\0?? new\tname.txt\0C  copy.rs\0from.rs\0UU conflict\0?? raw-\xff\0";
        let changes = parse_status(data).unwrap();
        assert_eq!(changes.len(), 9);
        assert_eq!(
            find(&changes, Group::Staged, "file with spaces.rs").badge,
            'M'
        );
        assert_eq!(
            find(&changes, Group::Unstaged, "file with spaces.rs").badge,
            'M'
        );
        assert_eq!(find(&changes, Group::Staged, "stage.txt").badge, 'A');
        assert_eq!(find(&changes, Group::Unstaged, "removed.txt").badge, 'D');
        assert_eq!(find(&changes, Group::Unstaged, "conflict").badge, 'U');
        assert_eq!(find(&changes, Group::Untracked, "new\tname.txt").badge, '?');
        assert_eq!(
            find(&changes, Group::Staged, "renamed name.rs")
                .original
                .as_deref(),
            Some(Path::new("old name.rs"))
        );
        assert_eq!(
            find(&changes, Group::Staged, "copy.rs").original.as_deref(),
            Some(Path::new("from.rs"))
        );
        assert!(
            changes
                .iter()
                .any(|change| change.path.as_os_str().as_bytes() == b"raw-\xff")
        );
        assert!(parse_status(b"R  incomplete\0").is_err());
        assert!(parse_status(b"").unwrap().is_empty());
    }

    #[test]
    fn parses_numstat_with_rename_tab_and_binary_paths() {
        let stats = parse_numstat(
            b"0\t0\t\0old name\0new name\0-\t-\timage.png\x004\t2\tfolder/tab\tfile\0",
        )
        .unwrap();
        assert_eq!(
            stats[Path::new("new name")],
            Stats::Lines {
                added: 0,
                removed: 0
            }
        );
        assert_eq!(stats[Path::new("image.png")], Stats::Binary);
        assert_eq!(
            stats[Path::new("folder/tab\tfile")],
            Stats::Lines {
                added: 4,
                removed: 2
            }
        );
    }

    #[test]
    fn parses_multiple_hunks_and_handles_empty_ranges_and_header_like_content() {
        let diff = Diff::parse(
            "diff --git a/file b/file\n--- a/file\n+++ b/file\n@@ -4,3 +4,3 @@ context\n same\n---old\n+++new\n end\n@@ -20 +19,0 @@\n-last\n\\ No newline at end of file\n",
        );
        let lines: Vec<_> = diff
            .lines
            .iter()
            .map(|line| (line.kind, line.old, line.new))
            .collect();
        assert_eq!(
            lines[3..],
            [
                (LineKind::Hunk, None, None),
                (LineKind::Context, Some(4), Some(4)),
                (LineKind::Removed, Some(5), None),
                (LineKind::Added, None, Some(5)),
                (LineKind::Context, Some(6), Some(6)),
                (LineKind::Hunk, None, None),
                (LineKind::Removed, Some(20), None),
                (LineKind::Metadata, None, None),
            ]
        );
        assert_eq!(diff.hunks[0].lines, 3..8);
        assert_eq!(diff.hunks[1].lines, 8..11);
        assert_eq!(diff.hunks[1].new_start, 19);
        let added = Diff::parse("@@ -0,0 +1 @@\n+first\n");
        assert_eq!(added.lines[1].new, Some(1));
    }

    #[test]
    fn sorts_each_group_by_folded_path_components_then_original_path() {
        let status = b" M src/ui/b.rs\0 M src/ui/A.rs\0 M src/ui/a.rs\0 M src/ui-old/z.rs\0 M SRC/AGENT.rs\0 M src/ui.rs\0?? src/ui/a.rs\0";
        let items = parse_status(status).unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| item.path.to_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "SRC/AGENT.rs",
                "src/ui/A.rs",
                "src/ui/a.rs",
                "src/ui/b.rs",
                "src/ui-old/z.rs",
                "src/ui.rs",
                "src/ui/a.rs"
            ]
        );
        let files = parse_commit_changes(
            b"M\0src/ui/b.rs\0A\0src/ui/a.rs\0R100\0old name.rs\0src/ui/c.rs\0",
        )
        .unwrap();
        assert_eq!(
            files
                .iter()
                .map(|item| item.path.to_str().unwrap())
                .collect::<Vec<_>>(),
            ["src/ui/a.rs", "src/ui/b.rs", "src/ui/c.rs"]
        );
        assert_eq!(files[2].original.as_deref(), Some(Path::new("old name.rs")));
    }

    #[test]
    fn reads_root_and_head_commit_stats_and_uses_the_committed_contents() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        run(root, &["init", "-q"]);
        assert!(commit(root, 0).unwrap().is_none());
        fs::write(root.join("source file.rs"), "keep\nold\n").unwrap();
        fs::write(root.join("old name.rs"), "rename this uniquely\n").unwrap();
        fs::write(root.join("deleted.rs"), "to remove\n").unwrap();
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", "root commit"]);

        run(root, &["mv", "old name.rs", "new name.rs"]);
        run(root, &["rm", "deleted.rs"]);
        fs::write(root.join("source file.rs"), "keep\nnew\nextra\n").unwrap();
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", "update files"]);
        fs::write(root.join("source file.rs"), "uncommitted").unwrap();

        let head = commit(root, 0).unwrap().unwrap();
        assert!(head.hash.starts_with(&head.short_hash));
        assert_eq!(head.subject, "update files");
        let edit = find(&head.changes, Group::Commit, "source file.rs");
        assert_eq!(
            edit.stats,
            Stats::Lines {
                added: 2,
                removed: 1
            }
        );
        let Content::Patch(diff) = head.content(root, edit).unwrap() else {
            panic!("expected committed patch")
        };
        assert!(
            diff.lines
                .iter()
                .any(|line| line.text == "+new" && line.new == Some(2))
        );
        assert!(
            !diff
                .lines
                .iter()
                .any(|line| line.text.contains("uncommitted"))
        );
        let renamed = find(&head.changes, Group::Commit, "new name.rs");
        assert_eq!(renamed.badge, 'R');
        assert_eq!(renamed.original.as_deref(), Some(Path::new("old name.rs")));
        assert_eq!(
            renamed.stats,
            Stats::Lines {
                added: 0,
                removed: 0
            }
        );
        assert!(
            matches!(head.content(root, renamed).unwrap(), Content::Patch(diff) if diff.lines.iter().any(|line| line.text == "rename from old name.rs"))
        );
        let deleted = find(&head.changes, Group::Commit, "deleted.rs");
        assert_eq!(
            deleted.stats,
            Stats::Lines {
                added: 0,
                removed: 1
            }
        );

        let first = commit(root, 1).unwrap().unwrap();
        assert_eq!(first.subject, "root commit");
        assert_ne!(first.hash, head.hash);
        let file = find(&first.changes, Group::Commit, "source file.rs");
        assert_eq!(
            file.stats,
            Stats::Lines {
                added: 2,
                removed: 0
            }
        );
        assert!(
            matches!(first.content(root, file).unwrap(), Content::Patch(diff) if diff.lines.iter().any(|line| line.text == "+old" && line.new == Some(2)))
        );
        assert!(commit(root, 2).unwrap().is_none());
    }

    #[test]
    fn reads_unborn_repository_staged_and_untracked_without_head() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        run(root, &["init", "-q"]);
        assert!(changes(root).unwrap().is_empty());
        fs::write(root.join("stage me"), "first\nsecond\n").unwrap();
        fs::write(root.join("free.txt"), "hello\nworld").unwrap();
        fs::write(root.join("binary"), [0, 1, 2]).unwrap();
        fs::write(root.join("pixels"), b"\x89PNG\r\n\x1a\n").unwrap();
        run(root, &["add", "--", "stage me"]);
        let items = changes(root).unwrap();
        let stage = find(&items, Group::Staged, "stage me");
        assert_eq!(
            stage.stats,
            Stats::Lines {
                added: 2,
                removed: 0
            }
        );
        assert_eq!(patch(root, stage).hunks[0].new_start, 1);
        let text = find(&items, Group::Untracked, "free.txt");
        assert_eq!(
            text.stats,
            Stats::Lines {
                added: 2,
                removed: 0
            }
        );
        assert_eq!(patch(root, text).lines[2].text, "+world");
        assert!(matches!(
            content(root, find(&items, Group::Untracked, "binary")).unwrap(),
            Content::Message("Binary file")
        ));
        assert!(matches!(
            content(root, find(&items, Group::Untracked, "pixels")).unwrap(),
            Content::Image
        ));
    }

    #[test]
    fn separates_index_from_worktree_and_reads_renames_deletes_and_binary_diffs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        run(root, &["init", "-q"]);
        for (name, text) in [
            ("[work].rs", "base\n"),
            ("old file.txt", "rename me\n"),
            ("deleted", "one\ntwo\n"),
        ] {
            fs::write(root.join(name), text).unwrap();
        }
        fs::write(root.join("binary"), [0, 1]).unwrap();
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", "initial"]);
        assert!(changes(root).unwrap().is_empty());
        fs::write(root.join("[work].rs"), "index\n").unwrap();
        run(root, &["add", "--", "[work].rs"]);
        fs::write(root.join("[work].rs"), "index\nlocal\n").unwrap();
        fs::write(root.join("binary"), [0, 2]).unwrap();
        fs::remove_file(root.join("deleted")).unwrap();
        run(root, &["mv", "--", "old file.txt", "new file.txt"]);
        let items = changes(root).unwrap();
        let stage = find(&items, Group::Staged, "[work].rs");
        let work = find(&items, Group::Unstaged, "[work].rs");
        assert_eq!(
            stage.stats,
            Stats::Lines {
                added: 1,
                removed: 1
            }
        );
        assert_eq!(
            work.stats,
            Stats::Lines {
                added: 1,
                removed: 0
            }
        );
        assert!(
            patch(root, stage)
                .lines
                .iter()
                .any(|line| line.text == "-base")
        );
        assert!(
            patch(root, work)
                .lines
                .iter()
                .any(|line| line.text == "+local")
        );
        let rename = find(&items, Group::Staged, "new file.txt");
        assert_eq!(
            rename.stats,
            Stats::Lines {
                added: 0,
                removed: 0
            }
        );
        assert!(
            patch(root, rename)
                .lines
                .iter()
                .any(|line| line.text == "rename from old file.txt")
        );
        let deleted = find(&items, Group::Unstaged, "deleted");
        assert_eq!(
            deleted.stats,
            Stats::Lines {
                added: 0,
                removed: 2
            }
        );
        assert_eq!(patch(root, deleted).hunks[0].new_start, 0);
        let binary = find(&items, Group::Unstaged, "binary");
        assert_eq!(binary.stats, Stats::Binary);
        assert!(matches!(
            content(root, binary).unwrap(),
            Content::Message("Binary file")
        ));
    }

    #[test]
    fn keeps_copy_statistics_and_patch_separate_from_the_modified_source() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        run(root, &["init", "-q"]);
        run(root, &["config", "status.renames", "copies"]);
        let original = "a line of text\n".repeat(100);
        fs::write(root.join("source"), &original).unwrap();
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", "initial"]);
        fs::write(root.join("copy"), &original).unwrap();
        fs::write(root.join("source"), format!("{original}another line\n")).unwrap();
        run(root, &["add", "."]);
        let items = changes(root).unwrap();
        let copy = find(&items, Group::Staged, "copy");
        assert_eq!(copy.badge, 'C');
        assert_eq!(
            copy.stats,
            Stats::Lines {
                added: 0,
                removed: 0
            }
        );
        let diff = patch(root, copy);
        assert!(diff.hunks.is_empty());
        assert!(
            diff.lines
                .iter()
                .any(|line| line.text == "copy from source")
        );
    }
}
