use std::{
    env,
    fmt::{self, Display, Formatter},
    ops::Range,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;

use crate::{context::SessionContext, snapshot::Snapshot};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Kind {
    Url,
    Location,
    File,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Target {
    Url(String),
    File {
        path: PathBuf,
        row: Option<usize>,
        col: Option<usize>,
    },
}

impl Target {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Url(_) => Kind::Url,
            Self::File { row: Some(_), .. } => Kind::Location,
            Self::File { .. } => Kind::File,
        }
    }
}

impl Target {
    pub fn label(&self, base: &Path) -> String {
        if let Self::File { path, row, col } = self
            && let Ok(relative) = path.strip_prefix(base)
        {
            return format_file(relative, *row, *col);
        }
        self.to_string()
    }
}

impl Display for Target {
    fn fmt(&self, format: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(url) => format.write_str(url),
            Self::File { path, row, col } => format.write_str(&format_file(path, *row, *col)),
        }
    }
}

fn format_file(path: &Path, row: Option<usize>, col: Option<usize>) -> String {
    let mut label = path.display().to_string();
    if let Some(row) = row {
        label.push_str(&format!(":{row}"));
    }
    if let Some(col) = col {
        label.push_str(&format!(":{col}"));
    }
    label
}

#[derive(Debug)]
pub struct Reference {
    pub y: u16,
    pub columns: Range<u16>,
    pub target: Target,
}

static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\bhttps?://[^\s<>"'`“”‘’]+"#).unwrap());

const LOCATOR: &str = concat!(
    r"(?::(?P<row>[0-9]+)(?::(?P<col>[0-9]+))?",
    r"|\((?P<paren_row>[0-9]+),(?P<paren_col>[0-9]+)\)",
    r"|#L(?P<hash_row>[0-9]+))",
);

static FILE: LazyLock<Regex> = LazyLock::new(|| {
    let path =
        r#"(?:"(?P<double>[^"\t]+)"|'(?P<single>[^'\t]+)'|(?P<bare>[\p{L}\p{M}\p{N}_~./+@-]+))"#;
    Regex::new(&format!("{path}(?:{LOCATOR})?")).unwrap()
});
static QUOTED_LOCATOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"{LOCATOR}\z")).unwrap());

pub fn extract(snapshot: &Snapshot, context: &SessionContext) -> Vec<Reference> {
    let home = env::var_os("HOME").map(PathBuf::from);
    extract_with_home(snapshot, context, home.as_deref())
}

fn extract_with_home(
    snapshot: &Snapshot,
    context: &SessionContext,
    home: Option<&Path>,
) -> Vec<Reference> {
    let (width, height) = snapshot.size();
    let mut references = Vec::new();
    let mut text = String::new();
    let mut byte_columns = Vec::new();
    for y in 0..height {
        let row_start = references.len();
        let mut x = 0;
        while x < width {
            let Some(url) = snapshot.url(x, y) else {
                x += 1;
                continue;
            };
            let start = x;
            while x < width && snapshot.url(x, y) == Some(url) {
                x += 1;
            }
            references.push(Reference {
                y,
                columns: start..x,
                target: Target::Url(url.to_owned()),
            });
        }

        text.clear();
        byte_columns.clear();
        for x in 0..width {
            let cell = snapshot.cell(x, y);
            if cell.continuation {
                continue;
            }
            let symbol = if cell.text.is_empty() {
                " "
            } else {
                &cell.text
            };
            text.push_str(symbol);
            byte_columns.extend(std::iter::repeat_n(x, symbol.len()));
        }
        byte_columns.push(width);
        let columns = |range: Range<usize>| {
            // A regex boundary inside a grapheme still highlights the full cell.
            let last = byte_columns[range.end - 1];
            let end = byte_columns.partition_point(|&column| column <= last);
            byte_columns[range.start]..byte_columns[end]
        };

        // Collect plain text references by priority, retaining explicit OSC 8 targets.
        let mut add = |span: Range<u16>, target: Target| {
            if !references[row_start..].iter().any(|reference| {
                span.start < reference.columns.end && reference.columns.start < span.end
            }) {
                references.push(Reference {
                    y,
                    columns: span,
                    target,
                });
            }
        };
        for url in URL.find_iter(&text) {
            let trimmed = trim_url(url.as_str());
            if trimmed
                .split_once("://")
                .is_some_and(|(_, rest)| !rest.is_empty())
            {
                add(
                    columns(url.start()..url.start() + trimmed.len()),
                    Target::Url(trimmed.into()),
                );
            }
        }

        for candidate in FILE.captures_iter(&text) {
            let whole = candidate.get(0).unwrap();
            // Keep tokens such as abc123 and src/lib.rs together.
            if text[..whole.start()].ends_with(path_char)
                || text[whole.end()..].starts_with(|c: char| c != '.' && path_char(c))
            {
                continue;
            }
            let path = candidate
                .name("double")
                .or_else(|| candidate.name("single"))
                .unwrap_or_else(|| candidate.name("bare").unwrap());
            let quoted = candidate.name("bare").is_none();
            let mut raw = path.as_str();
            let mut embedded = None;
            if quoted && whole.end() == path.end() + 1 {
                embedded = QUOTED_LOCATOR.captures(raw);
                if let Some(locator) = &embedded {
                    raw = &raw[..locator.get(0).unwrap().start()];
                }
            }
            let locator = embedded.as_ref().unwrap_or(&candidate);
            let position = |names: &[&str]| {
                names
                    .iter()
                    .find_map(|name| locator.name(name))
                    .map(|value| {
                        value
                            .as_str()
                            .parse::<usize>()
                            .ok()
                            .filter(|&value| value > 0)
                    })
            };
            let (row, col) = match (
                position(&["row", "paren_row", "hash_row"]),
                position(&["col", "paren_col"]),
            ) {
                (Some(None), _) | (_, Some(None)) => continue,
                (row, col) => (row.flatten(), col.flatten()),
            };
            if !quoted && row.is_none() {
                raw = raw.trim_end_matches('.');
            }
            if raw.is_empty() || raw.ends_with('/') {
                continue;
            }
            let end = if row.is_none() && !quoted {
                path.start() + raw.len()
            } else {
                whole.end()
            };
            let span = columns(whole.start()..end);
            // Skip filesystem work for paths embedded in a URL or OSC 8 label.
            if references[row_start..].iter().any(|reference| {
                span.start < reference.columns.end && reference.columns.start < span.end
            }) {
                continue;
            }
            let (path, exists) = resolve(raw, context, home);
            if exists || (row.is_some() && raw.contains(['/', '.'])) {
                references.push(Reference {
                    y,
                    columns: span,
                    target: Target::File { path, row, col },
                });
            }
        }
        references[row_start..].sort_by_key(|reference| reference.columns.start);
    }
    references
}

fn path_char(c: char) -> bool {
    c.is_alphanumeric() || "_~/.+@-".contains(c)
}

fn trim_url(url: &str) -> &str {
    let mut parens = url
        .matches(')')
        .count()
        .saturating_sub(url.matches('(').count());
    let mut brackets = url
        .matches(']')
        .count()
        .saturating_sub(url.matches('[').count());
    url.trim_end_matches(|c| match c {
        ')' if parens > 0 => {
            parens -= 1;
            true
        }
        ']' if brackets > 0 => {
            brackets -= 1;
            true
        }
        '}' | ',' | '.' | ';' | '!' | '?' | ':' => true,
        _ => false,
    })
}

fn resolve(raw: &str, context: &SessionContext, home: Option<&Path>) -> (PathBuf, bool) {
    let path = Path::new(raw);
    let roots = [context.working_dir(), context.git_root.as_deref()];
    let candidates = if let Some(rest) = raw.strip_prefix("~/") {
        [home.map(|home| home.join(rest)), None]
    } else if path.is_absolute() {
        [Some(path.to_owned()), None]
    } else {
        roots.map(|root| root.map(|root| root.join(path)))
    };
    for candidate in candidates.iter().flatten() {
        if candidate.is_file() {
            return (
                candidate
                    .canonicalize()
                    .unwrap_or_else(|_| candidate.clone()),
                true,
            );
        }
    }
    (
        candidates
            .into_iter()
            .flatten()
            .next()
            .unwrap_or_else(|| path.to_owned()),
        false,
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::snapshot::parse_frame;

    use super::*;

    fn scan(text: &str, context: &SessionContext, home: Option<&Path>) -> Vec<Reference> {
        let snapshot = parse_frame(240, 8, text).unwrap();
        extract_with_home(&snapshot, context, home)
    }

    #[test]
    fn osc8_has_priority_and_preserves_target_and_wide_span() {
        let refs = scan(
            "\x1b]8;id=link;https://example.org/item;a\x1b\\界https://label.test\x1b]8;;\x07!\r\n\x1b]8;;mailto:hello@example.org\x07Mail\x1b]8;;\x07",
            &SessionContext::default(),
            None,
        );
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].target.to_string(), "https://example.org/item;a");
        assert_eq!(refs[0].columns, 0..20);
        assert_eq!(refs[1].target.to_string(), "mailto:hello@example.org");
        assert_eq!(refs[1].y, 1);
        assert_eq!(refs[1].columns, 0..4);
    }

    #[test]
    fn bare_urls_trim_punctuation_keep_balanced_pairs_and_use_display_columns() {
        let refs = scan(
            "界 [https://example.org/a(1)], “http://[::1]”; 'https://a.test/q?x=1;y=2'. https://example.org/a.rs:42:10]",
            &SessionContext::default(),
            None,
        );
        let targets: Vec<_> = refs.iter().map(|item| item.target.to_string()).collect();
        assert_eq!(
            targets,
            [
                "https://example.org/a(1)",
                "http://[::1]",
                "https://a.test/q?x=1;y=2",
                "https://example.org/a.rs:42:10"
            ]
        );
        assert_eq!(refs[0].columns, 4..28);
        assert!(
            refs.iter()
                .all(|reference| reference.target.kind() == Kind::Url)
        );
    }

    #[test]
    fn recognizes_supported_locators_even_when_the_file_is_missing() {
        let refs = scan(
            "(path/to/file.rs:42:10), path/to/file.rs:42; path/to/file.rs(42,10), path/to/file.rs#L42 './foo.ts:12' ~/foo.md:3 /abs/path.py:8:2\r\n\"./with space.rs\":5:6",
            &SessionContext::default(),
            Some(Path::new("/home/test")),
        );
        let targets: Vec<_> = refs.iter().map(|item| item.target.to_string()).collect();
        assert_eq!(
            targets,
            [
                "path/to/file.rs:42:10",
                "path/to/file.rs:42",
                "path/to/file.rs:42:10",
                "path/to/file.rs:42",
                "./foo.ts:12",
                "/home/test/foo.md:3",
                "/abs/path.py:8:2",
                "./with space.rs:5:6",
            ]
        );
        assert_eq!(refs[0].columns, 1..22);
        assert!(
            refs.iter()
                .all(|reference| reference.target.kind() == Kind::Location)
        );
    }

    #[test]
    fn resolves_existing_files_from_foreground_git_root_home_and_absolute_paths() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let foreground = root.join("sub");
        let home = root.join("home");
        fs::create_dir(&foreground).unwrap();
        fs::create_dir(&home).unwrap();
        for file in [
            foreground.join("foo.ts"),
            root.join("foo.ts"),
            root.join("README"),
            home.join("notes.md"),
            foreground.join("with spaces.rs"),
        ] {
            fs::write(file, "").unwrap();
        }
        let context = SessionContext {
            cwd: Some(root.clone()),
            foreground_cwd: Some(foreground.clone()),
            git_root: Some(root.clone()),
            ..SessionContext::default()
        };
        let sample = format!(
            "[./foo.ts], README. ~/notes.md \"./with spaces.rs\" {} a/b missing.md ordinary sub/ ./foo.ts:4",
            root.join("foo.ts").display(),
        );
        let refs = scan(&sample, &context, Some(&home));
        let targets: Vec<_> = refs.iter().map(|item| item.target.to_string()).collect();
        assert_eq!(
            targets,
            [
                foreground.join("foo.ts").display().to_string(),
                root.join("README").display().to_string(),
                home.join("notes.md").display().to_string(),
                foreground.join("with spaces.rs").display().to_string(),
                root.join("foo.ts").display().to_string(),
                format!("{}:4", foreground.join("foo.ts").display()),
            ]
        );
        assert_eq!(refs[0].columns, 1..9);
    }

    #[test]
    fn rejects_zero_and_overflowing_locations() {
        let refs = scan(
            "file.rs:0 file.rs:2:0 file.rs(0,2) file.rs#L0 file.rs:999999999999999999999999",
            &SessionContext::default(),
            None,
        );
        assert!(refs.is_empty());
    }
}
