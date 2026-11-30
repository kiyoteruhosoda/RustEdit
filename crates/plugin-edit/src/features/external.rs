//! Plugins that need no compiler: each JSON file in the tools folder adds a
//! command that runs a program, with text on its stdin and its stdout put back.
//!
//! ```json
//! {
//!   "title": "Format JSON",
//!   "command": ["python", "-m", "json.tool"],
//!   "input": "selection",
//!   "output": "replace"
//! }
//! ```
//!
//! The folder is the user's own: a tool runs only when they pick it from a
//! menu, with their permissions, the same as running it from a shell.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use desk_shell::{Action, CommandSpec, Cx, Plugin, PluginInfo};
use serde::Deserialize;

use crate::document::TextDocument;

/// A hung tool must not leave a thread and a process behind for ever.
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolInput {
    /// The selection, or the whole document if nothing is selected.
    #[default]
    Selection,
    Document,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutput {
    #[default]
    Replace,
    NewTab,
    Notify,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ToolSpec {
    pub title: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub input: ToolInput,
    #[serde(default)]
    pub output: ToolOutput,
}

/// Every readable tool in `dir`, and a message for each one that is broken.
pub fn load_tools(dir: &Path) -> (Vec<ToolSpec>, Vec<String>) {
    let mut tools = Vec::new();
    let mut problems = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (tools, problems);
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        })
        .collect();
    paths.sort();
    for path in paths {
        let name = path.display();
        let parsed = std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| serde_json::from_slice::<ToolSpec>(&b).map_err(|e| e.to_string()));
        match parsed {
            Ok(spec) if spec.command.is_empty() => {
                problems.push(format!("{name}: \"command\" is empty"));
            }
            Ok(spec) => tools.push(spec),
            Err(e) => problems.push(format!("{name}: {e}")),
        }
    }
    (tools, problems)
}

/// Run a tool to completion, feeding `input` to its stdin.
pub fn run_tool(spec: &ToolSpec, input: &str, timeout: Duration) -> Result<String, String> {
    let mut command = Command::new(&spec.command[0]);
    command
        .args(&spec.command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console flashing up for a filter.
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", spec.command[0]))?;

    // Write from another thread: a tool that fills its stdout pipe before
    // reading all of stdin would otherwise deadlock with us.
    let stdin = child.stdin.take();
    let input = input.to_string();
    let writer = std::thread::spawn(move || {
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(input.as_bytes());
        }
    });

    // `wait_with_output` drains the pipes; it runs on its own thread so this
    // one can enforce the time limit by killing the process.
    let child_id = child.id();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let output = match rx.recv_timeout(timeout) {
        Ok(output) => output.map_err(|e| e.to_string())?,
        Err(_) => {
            kill(child_id);
            return Err(format!("stopped after {} seconds", timeout.as_secs()));
        }
    };
    let _ = writer.join();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.lines().next().unwrap_or("").trim().to_string();
        return Err(if reason.is_empty() {
            format!("exited with {}", output.status)
        } else {
            reason
        });
    }
    String::from_utf8(output.stdout).map_err(|_| "the output was not UTF-8 text".to_string())
}

fn kill(pid: u32) {
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .output();
    #[cfg(not(windows))]
    let _ = Command::new("kill").arg(pid.to_string()).output();
}

struct Running {
    title: String,
    output: ToolOutput,
    rx: Receiver<Result<String, String>>,
}

pub struct ExternalToolsPlugin {
    dir: PathBuf,
    tools: Vec<ToolSpec>,
    problems: Vec<String>,
    running: Option<Running>,
}

impl ExternalToolsPlugin {
    pub fn new(dir: PathBuf) -> Self {
        let (tools, problems) = load_tools(&dir);
        Self {
            dir,
            tools,
            problems,
            running: None,
        }
    }

    fn start(&mut self, index: usize, cx: &mut Cx<'_>) {
        if self.running.is_some() {
            cx.actions.error("A tool is still running.");
            return;
        }
        let Some(spec) = self.tools.get(index).cloned() else {
            return;
        };
        let Some(doc) = cx.document::<TextDocument>() else {
            return;
        };
        let input = match spec.input {
            ToolInput::Selection => doc
                .view()
                .selected_text()
                .unwrap_or_else(|| doc.view().document().to_string()),
            ToolInput::Document => doc.view().document().to_string(),
        };
        let (tx, rx) = channel();
        let title = spec.title.clone();
        let output = spec.output;
        std::thread::spawn(move || {
            let _ = tx.send(run_tool(&spec, &input, TIMEOUT));
        });
        self.running = Some(Running { title, output, rx });
    }
}

impl Plugin for ExternalToolsPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "external-tools",
            name: "External tools",
            description: "Adds a command for each JSON file in the tools folder. It runs a program on the text.",
            default_enabled: true,
            required: false,
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        let mut commands: Vec<CommandSpec> = self
            .tools
            .iter()
            .enumerate()
            .map(|(i, tool)| {
                CommandSpec::new(format!("external.{i}"), tool.title.clone())
                    .menu("Tools")
                    .icon(desk_ui::icons::TERMINAL_WINDOW)
            })
            .collect();
        commands.push(
            CommandSpec::new("external.reload", "Reload external tools")
                .menu("Tools")
                .icon(desk_ui::icons::WRENCH),
        );
        commands
    }

    fn applies(&self, _id: &str, cx: &mut Cx<'_>) -> bool {
        cx.document::<TextDocument>().is_some()
    }

    fn run_command(&mut self, id: &str, cx: &mut Cx<'_>) {
        if id == "external.reload" {
            let (tools, problems) = load_tools(&self.dir);
            cx.actions.info(format!(
                "{} tools in {}. Restart to refresh the menu.",
                tools.len(),
                self.dir.display()
            ));
            self.tools = tools;
            self.problems = problems;
            return;
        }
        if let Some(index) = id.strip_prefix("external.").and_then(|n| n.parse().ok()) {
            self.start(index, cx);
        }
    }

    fn on_enable(&mut self, cx: &mut Cx<'_>) {
        for problem in std::mem::take(&mut self.problems) {
            cx.actions.error(format!("External tool: {problem}"));
        }
    }

    fn on_frame(&mut self, ctx: &egui::Context, cx: &mut Cx<'_>) {
        let Some(running) = &self.running else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        let Ok(result) = running.rx.try_recv() else {
            return;
        };
        let title = running.title.clone();
        let output = running.output;
        self.running = None;
        match result {
            Err(e) => cx.actions.error(format!("{title}: {e}")),
            Ok(text) => match output {
                ToolOutput::Replace => {
                    if let Some(doc) = cx.document::<TextDocument>() {
                        if doc.view().selected_text().is_some() {
                            doc.replace_selection(&text);
                        } else {
                            doc.replace_all_text(&text);
                        }
                    }
                }
                ToolOutput::NewTab => cx.actions.push(Action::OpenText { title, text }),
                ToolOutput::Notify => {
                    let first = text.lines().next().unwrap_or("").to_string();
                    cx.actions.info(format!("{title}: {first}"));
                }
            },
        }
    }

    fn status_text(&mut self, _cx: &mut Cx<'_>) -> Option<String> {
        self.running
            .as_ref()
            .map(|r| format!("Running {}…", r.title))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustedit-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn tools_load_with_defaults_and_broken_ones_are_reported() {
        let dir = temp_dir("tools");
        std::fs::write(
            dir.join("a.json"),
            br#"{"title":"Sort","command":["sort"]}"#,
        )
        .unwrap();
        std::fs::write(dir.join("b.json"), b"{ nope").unwrap();
        std::fs::write(dir.join("c.json"), br#"{"title":"Empty","command":[]}"#).unwrap();
        std::fs::write(dir.join("note.txt"), b"ignored").unwrap();
        let (tools, problems) = load_tools(&dir);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].input, ToolInput::Selection);
        assert_eq!(tools[0].output, ToolOutput::Replace);
        assert_eq!(problems.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_folder_is_just_no_tools() {
        let (tools, problems) = load_tools(Path::new("/nonexistent/rustedit/tools"));
        assert!(tools.is_empty() && problems.is_empty());
    }

    fn spec(command: &[&str]) -> ToolSpec {
        ToolSpec {
            title: "t".into(),
            command: command.iter().map(|s| s.to_string()).collect(),
            input: ToolInput::Document,
            output: ToolOutput::Replace,
        }
    }

    #[test]
    fn a_program_that_is_not_there_says_so() {
        let error = run_tool(&spec(&["no-such-program-xyz"]), "", TIMEOUT).unwrap_err();
        assert!(error.contains("no-such-program-xyz"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn text_goes_through_stdin_and_stdout() {
        let out = run_tool(&spec(&["tr", "a-z", "A-Z"]), "abc", TIMEOUT).unwrap();
        assert_eq!(out, "ABC");
    }

    #[cfg(unix)]
    #[test]
    fn large_input_does_not_deadlock() {
        let big = "x".repeat(4 * 1024 * 1024);
        let out = run_tool(&spec(&["cat"]), &big, TIMEOUT).unwrap();
        assert_eq!(out.len(), big.len());
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_tool_reports_its_stderr() {
        let error =
            run_tool(&spec(&["sh", "-c", "echo boom >&2; exit 3"]), "", TIMEOUT).unwrap_err();
        assert_eq!(error, "boom");
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_tool_is_stopped() {
        let error = run_tool(&spec(&["sleep", "30"]), "", Duration::from_millis(200)).unwrap_err();
        assert!(error.contains("stopped"), "{error}");
    }
}
