//! Herdr Lens CLI and overlay lifecycle, from the focused pane to the TUI process.

mod context;
mod file;
mod git;
mod herdr;
mod refs;
mod snapshot;
mod ui;

use std::{
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufReader, Write},
    path::PathBuf,
    process::{Command, ExitCode},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tempfile::Builder;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct Invocation {
    focused_pane_id: Option<String>,
    workspace_id: Option<String>,
}

#[derive(Deserialize)]
struct PaneListResponse {
    result: PaneList,
}

#[derive(Deserialize)]
struct PaneList {
    panes: Vec<ListedPane>,
}

#[derive(Deserialize)]
struct ListedPane {
    #[serde(flatten)]
    context: context::SessionContext,
    label: Option<String>,
}

#[derive(Deserialize)]
struct SessionSnapshotResult {
    snapshot: SessionSnapshot,
}

#[derive(Deserialize)]
struct SessionSnapshot {
    panes: Vec<ListedPane>,
    layouts: Vec<snapshot::PaneLayout>,
}

#[derive(Debug, PartialEq, Eq)]
enum OverlayAction<'a> {
    Close(&'a str),
    Open { stale: Vec<&'a str> },
}

const LENS_LABEL: &str = "Herdr Lens";
const SNAPSHOT_ENV: &str = "HERDR_LENS_SNAPSHOT";

#[derive(Deserialize, Serialize)]
struct PaneCapture {
    context: context::SessionContext,
    snapshot: snapshot::Snapshot,
}

impl PaneCapture {
    fn fetch(binary: &OsStr, pane: &str, original_size: Option<(u16, u16)>) -> Result<Self> {
        let context = context::SessionContext::fetch(binary, pane)?;
        let snapshot = snapshot::capture(binary, pane, original_size)?;
        Ok(Self { context, snapshot })
    }
}

#[derive(Deserialize, Serialize)]
struct Overlay {
    binary: OsString,
    capture: PaneCapture,
    #[serde(default)]
    tab: ui::Tab,
    #[serde(default)]
    enrich_osc8: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Could not run Herdr Lens: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let state_dir = PathBuf::from(
        env::var_os("HERDR_PLUGIN_STATE_DIR").ok_or("Missing plugin state directory")?,
    );
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("open") => {
            let options: Vec<_> = args.collect();
            let tab = startup_tab(&options, env::var("HERDR_LENS_TAB").ok().as_deref())?;
            let binary = env::var_os("HERDR_BIN_PATH").unwrap_or_else(|| "herdr".into());
            let context: Invocation =
                serde_json::from_str(&env::var("HERDR_PLUGIN_CONTEXT_JSON")?)?;
            let pane = context
                .focused_pane_id
                .ok_or("No source pane in the plugin invocation context")?;
            toggle_overlay(
                &binary,
                &pane,
                context.workspace_id.as_deref(),
                state_dir,
                tab,
            )
        }
        None => {
            let name = env::var(SNAPSHOT_ENV)?;
            let path = std::path::Path::new(&name);
            if path.file_name().and_then(OsStr::to_str) != Some(name.as_str())
                || !name.starts_with("overlay-")
                || !name.ends_with(".json")
            {
                return Err("Invalid overlay snapshot name".into());
            }
            let path = state_dir.join(path);
            let file = File::open(&path)?;
            std::fs::remove_file(path)?;
            let overlay = serde_json::from_reader(BufReader::new(file))?;
            let mut app = ui::App::new(overlay);
            ratatui::run(|terminal| app.run(terminal))?;
            Ok(())
        }
        Some(_) => Err(USAGE.into()),
    }
}

const USAGE: &str = "Usage: herdr-lens [open [--tab refs|git|files]]";

fn startup_tab(args: &[String], default: Option<&str>) -> Result<ui::Tab> {
    let tab = match args {
        [] => default.unwrap_or("refs"),
        [flag, tab] if flag == "--tab" => tab,
        _ => return Err(USAGE.into()),
    };
    match tab {
        "refs" => Ok(ui::Tab::Refs),
        "git" => Ok(ui::Tab::Git),
        "files" => Ok(ui::Tab::Files),
        _ => Err(format!("Unknown startup tab {tab:?}. {USAGE}").into()),
    }
}

fn parse_pane_list(response: &[u8]) -> Result<Vec<ListedPane>> {
    Ok(serde_json::from_slice::<PaneListResponse>(response)?
        .result
        .panes)
}

fn overlay_action<'a>(panes: &'a [ListedPane], focused_pane: &str) -> Result<OverlayAction<'a>> {
    let source = panes
        .iter()
        .find(|pane| pane.context.pane_id == focused_pane)
        .ok_or_else(|| {
            format!("Focused pane {focused_pane} is missing from the Herdr pane list")
        })?;
    if source.label.as_deref() == Some(LENS_LABEL) {
        return Ok(OverlayAction::Close(&source.context.pane_id));
    }
    let stale = panes
        .iter()
        .filter(|pane| {
            pane.context.tab_id == source.context.tab_id
                && pane.label.as_deref() == Some(LENS_LABEL)
        })
        .map(|pane| pane.context.pane_id.as_str())
        .collect();
    Ok(OverlayAction::Open { stale })
}

fn close_overlay(binary: &OsStr, pane: &str) -> Result<()> {
    let output = Command::new(binary)
        .args(["plugin", "pane", "close", pane])
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "herdr plugin pane close {pane} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(())
}

fn toggle_overlay(
    binary: &OsStr,
    pane: &str,
    workspace: Option<&str>,
    state_dir: PathBuf,
    tab: ui::Tab,
) -> Result<()> {
    // The socket snapshot supplies pane identity, context, and geometry without CLI startup.
    let socket = herdr::Socket::from_env();
    let session = socket
        .as_ref()
        .and_then(|socket| {
            socket
                .request::<SessionSnapshotResult>("session.snapshot", json!({}))
                .ok()
        })
        .map(|result| result.snapshot)
        .filter(|session| {
            session
                .panes
                .iter()
                .any(|entry| entry.context.pane_id == pane)
        });
    let mut session = match session {
        Some(session) => session,
        None => SessionSnapshot {
            panes: list_panes(binary, workspace)?,
            layouts: Vec::new(),
        },
    };
    let layouts = &session.layouts;
    // Reinvoking the action on Lens closes it. Remove old overlays only in the source tab
    // so each tab keeps its own overlay lifecycle.
    let mut closed_stale = false;
    match overlay_action(&session.panes, pane)? {
        OverlayAction::Close(overlay) => return close_overlay(binary, overlay),
        OverlayAction::Open { stale } => {
            for overlay in stale {
                closed_stale |= close_overlay(binary, overlay).is_ok();
            }
        }
    }
    let size = if closed_stale {
        // Removing a backing split can change the source pane's geometry.
        socket
            .as_ref()
            .and_then(|socket| {
                socket
                    .request::<snapshot::LayoutResult>("pane.layout", json!({ "pane_id": pane }))
                    .ok()
            })
            .and_then(|result| result.layout.size_for(pane))
    } else {
        layouts.iter().find_map(|layout| layout.size_for(pane))
    };
    // Open on the fast pane.read frame. The overlay can observe OSC 8 targets in the
    // background. If the socket capture fails, observe synchronously for the first frame.
    let initial = socket
        .as_ref()
        .zip(size)
        .and_then(|(socket, size)| snapshot::read_visible(socket, pane, size).ok());
    let enrich_osc8 = initial.is_some();
    let capture = match initial {
        Some(snapshot) => {
            let source = session
                .panes
                .drain(..)
                .find(|entry| entry.context.pane_id == pane)
                .ok_or("Source pane is missing from the session snapshot")?;
            PaneCapture {
                context: source.context.with_git(),
                snapshot,
            }
        }
        None => PaneCapture::fetch(binary, pane, size)?,
    };
    open_overlay(
        Overlay {
            binary: binary.to_owned(),
            capture,
            tab,
            enrich_osc8,
        },
        state_dir,
    )
}

fn list_panes(binary: &OsStr, workspace: Option<&str>) -> Result<Vec<ListedPane>> {
    let mut list = Command::new(binary);
    list.args(["pane", "list"]);
    if let Some(workspace) = workspace {
        list.args(["--workspace", workspace]);
    }
    let output = list.output()?;
    if !output.status.success() {
        return Err(format!(
            "herdr pane list failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    parse_pane_list(&output.stdout)
}

fn open_overlay(overlay: Overlay, state_dir: PathBuf) -> Result<()> {
    let mut file = Builder::new()
        .prefix("overlay-")
        .suffix(".json")
        .tempfile_in(state_dir)?;
    serde_json::to_writer(&mut file, &overlay)?;
    let mut path = file.into_temp_path();
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or("Invalid snapshot path")?;
    let status = Command::new(&overlay.binary)
        .args([
            "plugin",
            "pane",
            "open",
            "--plugin",
            "herdr-lens",
            "--entrypoint",
            "lens",
            "--env",
        ])
        .arg(format!("{SNAPSHOT_ENV}={name}"))
        .status()?;
    if !status.success() {
        return Err(format!("Herdr rejected the overlay request ({status})").into());
    }
    // The overlay removes its snapshot as soon as it opens it.
    path.disable_cleanup(true);
    Ok(())
}

fn copy_target(target: impl AsRef<[u8]>, mut output: impl Write) -> io::Result<()> {
    write!(output, "\x1b]52;c;{}\x1b\\", STANDARD.encode(target))?;
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_scopes_overlay_cleanup_to_the_source_tab() {
        let panes = parse_pane_list(
            br#"{"id":"cli:pane:list","result":{"type":"pane_list","panes":[
            {"workspace_id":"w1","pane_id":"w1:p1","tab_id":"w1:t1","focused":true},
            {"workspace_id":"w1","pane_id":"w1:p2","tab_id":"w1:t1","label":"Herdr Lens","focused":false},
            {"workspace_id":"w1","pane_id":"w1:p3","tab_id":"w1:t1","label":"Herdr Lens","focused":false},
            {"workspace_id":"w1","pane_id":"w1:p4","tab_id":"w1:t1","label":"Editor"},
            {"workspace_id":"w1","pane_id":"w1:p5","tab_id":"w1:t2","label":"Herdr Lens"},
            {"workspace_id":"w1","pane_id":"w1:p6","tab_id":"w1:t3","label":"Shell"}
        ]}}"#,
        )
        .unwrap();
        assert_eq!(
            overlay_action(&panes, "w1:p1").unwrap(),
            OverlayAction::Open {
                stale: vec!["w1:p2", "w1:p3"]
            }
        );
        assert_eq!(
            overlay_action(&panes, "w1:p2").unwrap(),
            OverlayAction::Close("w1:p2")
        );
        assert_eq!(
            overlay_action(&panes, "w1:p6").unwrap(),
            OverlayAction::Open { stale: vec![] }
        );
        assert!(overlay_action(&panes, "missing").is_err());
        assert!(parse_pane_list(br#"{"result":{}}"#).is_err());
    }

    #[test]
    fn launch_flag_overrides_environment_and_refs_is_the_default() {
        assert_eq!(startup_tab(&[], None).unwrap(), ui::Tab::Refs);
        assert_eq!(startup_tab(&[], Some("files")).unwrap(), ui::Tab::Files);
        let flag = ["--tab".into(), "git".into()];
        assert_eq!(startup_tab(&flag, Some("files")).unwrap(), ui::Tab::Git);
        assert!(startup_tab(&[], Some("unknown")).is_err());
        assert!(startup_tab(&["--tab".into()], None).is_err());
    }

    #[test]
    fn sends_the_full_url_as_osc52() {
        let url = "https://example.org/详情?q=a;b";
        let mut output = Vec::new();
        copy_target(url, &mut output).unwrap();
        let payload = output
            .strip_prefix(b"\x1b]52;c;")
            .unwrap()
            .strip_suffix(b"\x1b\\")
            .unwrap();
        assert_eq!(STANDARD.decode(payload).unwrap(), url.as_bytes());
    }
}
