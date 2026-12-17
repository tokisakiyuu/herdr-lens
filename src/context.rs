//! Source pane metadata and filesystem-based Git repository discovery.

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde::{Deserialize, Serialize};

use crate::Result;

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct SessionContext {
    pub pane_id: String,
    pub tab_id: String,
    pub workspace_id: String,
    pub agent: Option<String>,
    pub agent_status: Option<String>,
    pub cwd: Option<PathBuf>,
    pub foreground_cwd: Option<PathBuf>,
    pub terminal_title: Option<String>,
    #[serde(default)]
    pub git_root: Option<PathBuf>,
    #[serde(default)]
    pub git_branch: Option<String>,
}

#[derive(Deserialize)]
struct PaneResponse {
    result: PaneResult,
}

#[derive(Deserialize)]
struct PaneResult {
    pane: SessionContext,
}

impl SessionContext {
    pub fn fetch(binary: &OsStr, pane: &str) -> Result<Self> {
        let output = Command::new(binary).args(["pane", "get", pane]).output()?;
        if !output.status.success() {
            return Err(format!(
                "herdr pane get {pane} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )
            .into());
        }
        Self::from_response(&output.stdout)
    }

    fn from_response(json: &[u8]) -> Result<Self> {
        let context = serde_json::from_slice::<PaneResponse>(json)?.result.pane;
        Ok(context.with_git())
    }

    pub fn with_git(mut self) -> Self {
        let repository = self.working_dir().and_then(git_repository);
        (self.git_root, self.git_branch) = match repository {
            Some((root, branch)) => (Some(root), branch),
            None => (None, None),
        };
        self
    }

    pub fn working_dir(&self) -> Option<&Path> {
        self.foreground_cwd
            .as_deref()
            .filter(|path| !path.as_os_str().is_empty())
            .or(self
                .cwd
                .as_deref()
                .filter(|path| !path.as_os_str().is_empty()))
    }
}

fn git_repository(cwd: &Path) -> Option<(PathBuf, Option<String>)> {
    for directory in cwd.ancestors() {
        let marker = directory.join(".git");
        let Ok(metadata) = fs::metadata(&marker) else {
            continue;
        };
        let git_dir = if metadata.is_dir() {
            marker
        } else if metadata.is_file() {
            let Ok(pointer) = fs::read_to_string(&marker) else {
                continue;
            };
            let Some(path) = pointer
                .trim_end()
                .strip_prefix("gitdir: ")
                .filter(|path| !path.is_empty())
            else {
                continue;
            };
            directory.join(path)
        } else {
            continue;
        };
        let Ok(head) = fs::read_to_string(git_dir.join("HEAD")) else {
            continue;
        };
        let head = head.trim_end();
        let branch = head
            .strip_prefix("ref: refs/heads/")
            .filter(|branch| !branch.is_empty());
        if branch.is_some()
            || head.starts_with("ref: refs/")
            || (matches!(head.len(), 40 | 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Some((directory.to_owned(), branch.map(str::to_owned)));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::{Value, json};

    use super::*;

    fn response(cwd: Option<&Path>, foreground: Option<&Path>) -> Value {
        json!({
            "result": { "pane": {
                "pane_id": "w1:p2",
                "tab_id": "w1:t1",
                "workspace_id": "w1",
                "agent": "codex",
                "agent_status": "idle",
                "cwd": cwd,
                "foreground_cwd": foreground,
                "terminal_title": "Herdr Lens"
            }}
        })
    }

    #[test]
    fn parses_agent_response_and_preserves_fields_in_overlay_json() {
        let directory = tempfile::tempdir().unwrap();
        let json = response(None, Some(directory.path()));
        let context = SessionContext::from_response(json.to_string().as_bytes()).unwrap();
        assert_eq!(context.pane_id, "w1:p2");
        assert_eq!(context.tab_id, "w1:t1");
        assert_eq!(context.workspace_id, "w1");
        assert_eq!(context.agent.as_deref(), Some("codex"));
        assert_eq!(context.agent_status.as_deref(), Some("idle"));
        assert_eq!(context.terminal_title.as_deref(), Some("Herdr Lens"));
        assert_eq!(context.working_dir(), Some(directory.path()));
        assert_eq!(context.git_root, None);
        assert_eq!(context.git_branch, None);
        let restored: SessionContext =
            serde_json::from_slice(&serde_json::to_vec(&context).unwrap()).unwrap();
        assert_eq!(restored.foreground_cwd, context.foreground_cwd);
        assert_eq!(restored.pane_id, context.pane_id);
    }

    #[test]
    fn falls_back_to_cwd_for_a_shell_with_missing_metadata() {
        let directory = tempfile::tempdir().unwrap();
        let mut json = response(Some(directory.path()), None);
        let pane = json["result"]["pane"].as_object_mut().unwrap();
        for field in ["agent", "agent_status", "foreground_cwd", "terminal_title"] {
            pane.remove(field);
        }
        let context = SessionContext::from_response(json.to_string().as_bytes()).unwrap();
        assert_eq!(context.agent, None);
        assert_eq!(context.agent_status, None);
        assert_eq!(context.working_dir(), Some(directory.path()));
    }

    #[test]
    fn detects_git_from_foreground_directory_and_handles_detached_head() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let foreground = root.join("nested");
        fs::create_dir(&foreground).unwrap();
        let run = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["init", "-b", "herdr-lens-test"]);
        run(&[
            "-c",
            "user.name=Herdr Lens",
            "-c",
            "user.email=herdr-lens@example.org",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ]);
        let json = response(Some(Path::new("/")), Some(&foreground)).to_string();
        let context = SessionContext::from_response(json.as_bytes()).unwrap();
        assert_eq!(context.cwd.as_deref(), Some(Path::new("/")));
        assert_eq!(context.git_root.as_ref(), Some(&root));
        assert_eq!(context.git_branch.as_deref(), Some("herdr-lens-test"));
        run(&["checkout", "--detach"]);
        let detached = SessionContext::from_response(json.as_bytes()).unwrap();
        assert_eq!(detached.git_root, Some(root));
        assert_eq!(detached.git_branch, None);
    }

    #[test]
    fn reads_worktree_pointer_relative_to_the_worktree_and_accepts_absolute_pointers() {
        let directory = tempfile::tempdir().unwrap();
        let worktree = directory.path().join("checkout");
        let admin = directory.path().join("repo.git/worktrees/checkout");
        let nested = worktree.join("nested");
        fs::create_dir_all(&admin).unwrap();
        fs::create_dir_all(&nested).unwrap();
        fs::write(admin.join("HEAD"), "ref: refs/heads/topic/worktree\n").unwrap();
        for pointer in [
            "../repo.git/worktrees/checkout".into(),
            admin.display().to_string(),
        ] {
            fs::write(worktree.join(".git"), format!("gitdir: {pointer}\n")).unwrap();
            assert_eq!(
                git_repository(&nested),
                Some((worktree.clone(), Some("topic/worktree".into())))
            );
        }
        fs::write(worktree.join(".git"), "not a Git pointer").unwrap();
        assert_eq!(git_repository(&nested), None);
    }

    #[test]
    fn rejects_missing_pane() {
        assert!(SessionContext::from_response(br#"{"result":{}}"#).is_err());
    }
}
