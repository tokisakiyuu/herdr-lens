mod context;
mod file;
mod git;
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
    pane_id: String,
    tab_id: String,
    label: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum OverlayAction<'a> {
    Close(&'a str),
    Open { stale: Vec<&'a str> },
}

const HARNESS_LABEL: &str = "Rimuru Harness";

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
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Could not run Rimuru Harness: {error}");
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
            let tab = startup_tab(&options, env::var("RIMURU_TUI_TAB").ok().as_deref())?;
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
            let name = env::var("RIMURU_TUI_OVERLAY")?;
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

const USAGE: &str = "Usage: rimuru-tui [open [--tab refs|git|files]]";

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
        .find(|pane| pane.pane_id == focused_pane)
        .ok_or_else(|| {
            format!("Focused pane {focused_pane} is missing from the Herdr pane list")
        })?;
    if source.label.as_deref() == Some(HARNESS_LABEL) {
        return Ok(OverlayAction::Close(&source.pane_id));
    }
    let stale = panes
        .iter()
        .filter(|pane| pane.tab_id == source.tab_id && pane.label.as_deref() == Some(HARNESS_LABEL))
        .map(|pane| pane.pane_id.as_str())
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
    let panes = parse_pane_list(&output.stdout)?;
    match overlay_action(&panes, pane)? {
        OverlayAction::Close(overlay) => close_overlay(binary, overlay),
        OverlayAction::Open { stale } => {
            for overlay in stale {
                let _ = close_overlay(binary, overlay);
            }
            open_overlay(binary, pane, state_dir, tab)
        }
    }
}

fn open_overlay(binary: &OsStr, pane: &str, state_dir: PathBuf, tab: ui::Tab) -> Result<()> {
    let overlay = Overlay {
        binary: binary.to_owned(),
        capture: PaneCapture::fetch(binary, pane, None)?,
        tab,
    };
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
    let status = Command::new(binary)
        .args([
            "plugin",
            "pane",
            "open",
            "--plugin",
            "rimuru-tui",
            "--entrypoint",
            "harness",
            "--env",
        ])
        .arg(format!("RIMURU_TUI_OVERLAY={name}"))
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
            {"pane_id":"w1:p1","tab_id":"w1:t1","focused":true},
            {"pane_id":"w1:p2","tab_id":"w1:t1","label":"Rimuru Harness","focused":false},
            {"pane_id":"w1:p3","tab_id":"w1:t1","label":"Rimuru Harness","focused":false},
            {"pane_id":"w1:p4","tab_id":"w1:t1","label":"Editor"},
            {"pane_id":"w1:p5","tab_id":"w1:t2","label":"Rimuru Harness"},
            {"pane_id":"w1:p6","tab_id":"w1:t3","label":"Shell"}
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
