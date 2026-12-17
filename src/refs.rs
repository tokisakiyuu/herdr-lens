//! Extraction and resolution of OSC 8 links, URLs, and file locations from visible cells.

use std::{
    env,
    fmt::{self, Display, Formatter},
    ops::Range,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::{Captures, Regex};

use crate::{context::SessionContext, snapshot::Snapshot};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Kind {
    Url,
    Location,
    File,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct FileLocation {
    pub row: Option<usize>,
    pub end_row: Option<usize>,
    pub col: Option<usize>,
}

impl Display for FileLocation {
    fn fmt(&self, format: &mut Formatter<'_>) -> fmt::Result {
        if let Some(row) = self.row {
            write!(format, ":{row}")?;
            if let Some(end_row) = self.end_row.filter(|&end| end > row) {
                write!(format, "-{end_row}")?;
            } else if let Some(col) = self.col {
                write!(format, ":{col}")?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Target {
    Url(String),
    File {
        path: PathBuf,
        location: FileLocation,
    },
}

impl Target {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Url(_) => Kind::Url,
            Self::File { location, .. } if location.row.is_some() => Kind::Location,
            Self::File { .. } => Kind::File,
        }
    }

    pub fn label(&self, base: &Path) -> String {
        if let Self::File { path, location } = self
            && let Ok(relative) = path.strip_prefix(base)
        {
            return format!("{}{location}", relative.display());
        }
        self.to_string()
    }
}

impl Display for Target {
    fn fmt(&self, format: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(url) => format.write_str(url),
            Self::File { path, location } => write!(format, "{}{location}", path.display()),
        }
    }
}

#[derive(Debug)]
pub struct Reference {
    pub y: u16,
    pub columns: Range<u16>,
    pub target: Target,
}

static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\b(?:https?|file)://[^\s<>"'`“”‘’]+"#).unwrap());

const COLON_LOCATOR: &str =
    r":(?P<row>[0-9]+)(?::(?P<col>[0-9]+))?(?:-L?(?P<end_row>[0-9]+)(?::[0-9]+)?)?";
const HASH_LOCATOR: &str = r"L(?P<hash_row>[0-9]+)(?:-L?(?P<hash_end_row>[0-9]+))?";
const PAREN_LOCATOR: &str = r"\((?P<paren_row>[0-9]+),(?P<paren_col>[0-9]+)\)";

static FILE_URL_COLON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"{COLON_LOCATOR}\z")).unwrap());
static FILE_URL_FRAGMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\A{HASH_LOCATOR}\z")).unwrap());

static FILE: LazyLock<Regex> = LazyLock::new(|| {
    let path =
        r#"(?:"(?P<double>[^"\t]+)"|'(?P<single>[^'\t]+)'|(?P<bare>[\p{L}\p{M}\p{N}_~./+@-]+))"#;
    Regex::new(&format!(
        "{path}(?:{COLON_LOCATOR}|{PAREN_LOCATOR}|#{HASH_LOCATOR})?"
    ))
    .unwrap()
});
static QUOTED_LOCATOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?:{COLON_LOCATOR}|{PAREN_LOCATOR}|#{HASH_LOCATOR})\z"
    ))
    .unwrap()
});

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
                target: link_target(url),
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
                    link_target(trimmed),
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
            let Some(location) = parse_location(embedded.as_ref().unwrap_or(&candidate)) else {
                continue;
            };
            let row = location.row;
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
                    target: Target::File { path, location },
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

fn link_target(url: &str) -> Target {
    file_url_target(url).unwrap_or_else(|| Target::Url(url.to_owned()))
}

fn file_url_target(url: &str) -> Option<Target> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    let path_start = rest.find('/')?;
    let (host, path) = rest.split_at(path_start);
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let (uri_path, fragment) = path.split_once('#').unwrap_or((path, ""));
    let uri_path = uri_path.split('?').next()?;
    // Split location suffixes before decoding so encoded delimiters remain in filenames.
    let (uri_path, location) = if let Some(fragment) = FILE_URL_FRAGMENT.captures(fragment) {
        (uri_path, parse_location(&fragment)?)
    } else if let Some(suffix) = FILE_URL_COLON.captures(uri_path) {
        (
            &uri_path[..suffix.get(0)?.start()],
            parse_location(&suffix)?,
        )
    } else {
        (uri_path, FileLocation::default())
    };
    let path = PathBuf::from(percent_decode(uri_path)?);
    path.is_absolute()
        .then_some(Target::File { path, location })
}

fn parse_location(captures: &Captures<'_>) -> Option<FileLocation> {
    let value = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| captures.name(name))
            .map(|m| m.as_str())
    };
    let number = |names: &[&str]| match value(names) {
        Some(value) => line_number(value).map(Some),
        None => Some(None),
    };
    let row = number(&["row", "paren_row", "hash_row"])?;
    let col = number(&["col", "paren_col"])?;
    let end_row = value(&["end_row", "hash_end_row"])
        .and_then(line_number)
        .filter(|&end| row.is_some_and(|start| end > start));
    Some(FileLocation { row, end_row, col })
}

fn line_number(value: &str) -> Option<usize> {
    value.parse().ok().filter(|&value| value > 0)
}

fn percent_decode(value: &str) -> Option<String> {
    let mut bytes = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            (high * 16 + low) as u8
        } else {
            byte
        };
        if byte == 0 {
            return None;
        }
        decoded.push(byte);
    }
    String::from_utf8(decoded).ok()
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
    fn decodes_local_file_urls_and_extracts_their_display_spans() {
        let refs = scan(
            concat!(
                "界 (file:///Users/foo/bar.rs), file://localhost/Users/foo/bar.rs\r\n",
                "file:///path/to/my%20file.rs#L10 file:///path/to/file.rs#L10-L20\r\n",
                "file:///path/to/file.rs:10:5 FILE://LOCALHOST/%E4%B8%AD%E6%96%87.rs:12\r\n",
                "file:///a%23L8%3A9+%25.rs",
            ),
            &SessionContext::default(),
            None,
        );
        let targets: Vec<_> = refs
            .iter()
            .map(|reference| reference.target.to_string())
            .collect();
        assert_eq!(
            targets,
            [
                "/Users/foo/bar.rs",
                "/Users/foo/bar.rs",
                "/path/to/my file.rs:10",
                "/path/to/file.rs:10-20",
                "/path/to/file.rs:10:5",
                "/中文.rs:12",
                "/a#L8:9+%.rs",
            ]
        );
        assert_eq!(refs[0].columns, 4..28);
        assert_eq!(refs[0].target.kind(), Kind::File);
        assert_eq!(refs[2].target.kind(), Kind::Location);
        assert_eq!(
            refs[4].target,
            Target::File {
                path: "/path/to/file.rs".into(),
                location: FileLocation {
                    row: Some(10),
                    col: Some(5),
                    ..FileLocation::default()
                },
            }
        );
    }

    #[test]
    fn classifies_osc8_file_targets_and_keeps_remote_or_invalid_uris_as_urls() {
        let refs = scan(
            "\x1b]8;;file://localhost/tmp/my%20file.rs#L10-L20\x07界 open\x1b]8;;\x07 file://remote/tmp/file.rs:10 file:///a%00.rs file:///a%XX.rs",
            &SessionContext::default(),
            None,
        );
        assert_eq!(refs.len(), 4);
        assert_eq!(refs[0].columns, 0..7);
        assert_eq!(
            refs[0].target,
            Target::File {
                path: "/tmp/my file.rs".into(),
                location: FileLocation {
                    row: Some(10),
                    end_row: Some(20),
                    col: None
                },
            }
        );
        assert!(
            refs[1..]
                .iter()
                .all(|reference| reference.target.kind() == Kind::Url)
        );
    }

    #[test]
    fn extracts_and_formats_ranges_from_paths_and_file_links() {
        let forms = [
            "path/to/file.rs:37-40",
            "path/to/file.rs:37-L40",
            "path/to/file.rs#L37-L40",
            "path/to/file.rs#L37-40",
            "path/to/file.rs:37:5-40:10",
            "file:///abs/path/to/file.rs#L37-L40",
            "file:///abs/path/to/file.rs#L37-40",
            "file:///abs/path/to/file.rs:37-40",
            "file:///abs/path/to/file.rs:37-L40",
        ];
        for (index, form) in forms.into_iter().enumerate() {
            let references = scan(form, &SessionContext::default(), None);
            assert_eq!(references.len(), 1, "{form}");
            let reference = &references[0];
            assert_eq!(reference.columns, 0..form.len() as u16);
            let path = if form.starts_with("file:") {
                "/abs/path/to/file.rs"
            } else {
                "path/to/file.rs"
            };
            assert_eq!(
                reference.target,
                Target::File {
                    path: path.into(),
                    location: FileLocation {
                        row: Some(37),
                        end_row: Some(40),
                        col: (index == 4).then_some(5)
                    },
                }
            );
            assert_eq!(reference.target.to_string(), format!("{path}:37-40"));
        }

        let refs = scan(
            "\x1b]8;;file:///abs/path/to/my%20file.rs#L37-L40\x07open\x1b]8;;\x07",
            &SessionContext::default(),
            None,
        );
        assert_eq!(
            refs[0].target.label(Path::new("/abs")),
            "path/to/my file.rs:37-40"
        );
    }

    #[test]
    fn normalizes_reversed_equal_and_zero_ranges_to_a_single_line() {
        for (form, expected) in [
            ("file.rs:37-37", "file.rs:37"),
            ("file.rs#L37-L20", "file.rs:37"),
            ("file.rs:37:5-20:10", "file.rs:37:5"),
            ("file:///abs/file.rs:37-0", "/abs/file.rs:37"),
        ] {
            let refs = scan(form, &SessionContext::default(), None);
            assert_eq!(refs.len(), 1, "{form}");
            assert!(matches!(
                refs[0].target,
                Target::File {
                    location: FileLocation { end_row: None, .. },
                    ..
                }
            ));
            assert_eq!(refs[0].target.to_string(), expected);
            assert_eq!(refs[0].columns, 0..form.len() as u16);
        }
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
