use crate::{error::ApiError, stream::Usage, tools::ToolCall};
use std::process::Stdio;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

#[derive(Debug)]
pub enum Update {
    Text(String),
    Thinking(String),
    Tools(Vec<ToolCall>),
    Done(Option<Usage>),
    Error(ApiError),
}

#[derive(Clone)]
pub struct AgentConfig {
    pub binary: PathBuf,
    pub timeout: Duration,
    pub load_skills: bool,
    pub allow_grok_tools: bool,
}

pub(crate) fn output_preview(output: &[u8]) -> String {
    let lower = String::from_utf8_lossy(output).to_ascii_lowercase();
    if [
        "authorization",
        "bearer ",
        "api_key",
        "api key",
        "apikey",
        "token",
        "password",
        "secret",
        "-----begin",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return "<redacted:credentials>".to_owned();
    }
    if output.len() <= 4096 {
        return String::from_utf8_lossy(output).into_owned();
    }
    format!(
        "{}<... {} bytes omitted ...>{}",
        String::from_utf8_lossy(&output[..2048]),
        output.len() - 4096,
        String::from_utf8_lossy(&output[output.len() - 2048..])
    )
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn windows_system_tool(relative: &str) -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join(relative)
}

#[cfg(windows)]
fn windows_cli_path(binary: &Path, name: &str) -> Result<PathBuf, ApiError> {
    let mut candidates = Vec::new();
    if binary.components().count() > 1 || binary.is_absolute() {
        candidates.push(binary.to_owned());
    } else {
        if let Some(paths) = std::env::var_os("PATH") {
            for directory in std::env::split_paths(&paths) {
                if binary.extension().is_some() {
                    candidates.push(directory.join(binary));
                } else {
                    for extension in ["exe", "ps1", "cmd"] {
                        candidates.push(directory.join(binary).with_extension(extension));
                    }
                }
            }
        }
    }
    tracing::debug!(cli = name, requested = ?binary, candidates = ?candidates.iter().take(32).collect::<Vec<_>>(), count = candidates.len(), "cli lookup");
    let selected = candidates
        .into_iter()
        .find(|path| path.is_file())
        .ok_or_else(|| {
            ApiError::upstream(format!("{name} CLI not found; install it or check PATH"))
        })?;
    tracing::debug!(cli = name, selected = ?selected, "cli selected");
    std::path::absolute(selected)
        .map_err(|error| ApiError::upstream(format!("Cannot resolve {name} CLI path: {error}")))
}

pub(crate) fn native_command(binary: &Path) -> Result<Command, ApiError> {
    let mut command = cli_command(binary, "agent-host")?;
    command
        .env_remove("FORCE_COLOR")
        .env("NO_COLOR", "1")
        .env("GROK_DEBUG_LOG", "0")
        .env("GROK_CRASH_HANDLER", "0");
    for variable in [
        "GROK_LOG_FILE",
        "GROK_LOG_SAMPLING",
        "GROK_HOOKS_LOG",
        "GROK_INPUT_LOG",
        "GROK_TRACK_HEADLESS",
    ] {
        command.env_remove(variable);
    }
    tracing::debug!(
        force_color_removed = true,
        no_color = "1",
        "agent-host diagnostics policy"
    );
    Ok(command)
}

pub async fn verify(binary: &Path) -> Result<(), ApiError> {
    let mut command = native_command(binary)?;
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut process = Process::spawn(&mut command)?;
    let stdout = process
        .child
        .stdout
        .take()
        .ok_or_else(|| ApiError::upstream("Missing agent-host version output"))?;
    let operation = async {
        let mut bytes = Vec::new();
        stdout
            .take(8193)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| {
                ApiError::upstream(format!("Cannot read agent-host version: {error}"))
            })?;
        let status = process.child.wait().await.map_err(|error| {
            ApiError::upstream(format!("Cannot wait for agent-host version: {error}"))
        })?;
        let output = std::str::from_utf8(&bytes).unwrap_or("").trim();
        if status.success()
            && bytes.len() <= 8192
            && output
                .strip_prefix("grok ")
                .and_then(|value| value.split_ascii_whitespace().next())
                .is_some_and(|version| version.starts_with("2."))
        {
            Ok(())
        } else {
            Err(ApiError::upstream(
                "Unsupported agent-host CLI; unified grok 2.x is required",
            ))
        }
    };
    tokio::time::timeout(Duration::from_secs(10), operation)
        .await
        .map_err(|_| ApiError::upstream("agent-host version check timed out"))?
}

pub(crate) fn cli_command(binary: &Path, name: &str) -> Result<Command, ApiError> {
    tracing::debug!(cli = name, requested = ?binary, "cli request");
    #[cfg(windows)]
    {
        let launcher = windows_cli_path(binary, name)?;
        let extension = launcher
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        let script = if extension.eq_ignore_ascii_case("cmd") {
            let script = launcher.with_extension("ps1");
            if !script.is_file() {
                return Err(ApiError::upstream(format!(
                    "{name} .cmd launcher needs its sibling .ps1 script; use a native .exe or reinstall the CLI"
                )));
            }
            Some(script)
        } else if extension.eq_ignore_ascii_case("ps1") {
            Some(launcher.clone())
        } else if extension.eq_ignore_ascii_case("exe") || extension.eq_ignore_ascii_case("com") {
            None
        } else {
            return Err(ApiError::upstream(format!(
                "Unsupported Windows {name} launcher; use a .exe, .ps1, or .cmd with a sibling .ps1"
            )));
        };
        tracing::debug!(cli = name, launcher = ?launcher, script = ?script, "cli launcher");
        if let Some(script) = script {
            let mut command = Command::new(windows_system_tool(
                r"WindowsPowerShell\v1.0\powershell.exe",
            ));
            command
                .args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                ])
                .arg(script);
            Ok(command)
        } else {
            Ok(Command::new(launcher))
        }
    }
    #[cfg(not(windows))]
    {
        Ok(Command::new(binary))
    }
}

pub struct Process {
    pub child: Child,
    pid: Option<u32>,
}

impl Process {
    pub fn spawn(command: &mut Command) -> Result<Self, ApiError> {
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let child = command.kill_on_drop(true).spawn().map_err(|error| {
            tracing::debug!(program = ?command.as_std().get_program(), kind = ?error.kind(), os_error = ?error.raw_os_error(), error = %error, "cli spawn failed");
            if error.kind() == std::io::ErrorKind::NotFound {
                ApiError::upstream(
                     "grok binary not found; set --grok-agent to its installed native path",
                )
            } else {
                ApiError::upstream(format!("Cannot start CLI: {error}"))
            }
        })?;
        let pid = child.id();
        tracing::debug!(program = ?command.as_std().get_program(), pid = ?pid, no_window = cfg!(windows), "cli process");
        Ok(Self { child, pid })
    }

    pub fn terminate(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid.take().and_then(|pid| i32::try_from(pid).ok()) {
            use nix::{
                sys::signal::{Signal, killpg},
                unistd::Pid,
            };
            if let Err(error) = killpg(Pid::from_raw(pid), Signal::SIGKILL)
                && error != nix::errno::Errno::ESRCH
            {
                tracing::warn!(%error, pid, "could not kill agent-host process group");
            }
        }
        #[cfg(windows)]
        if let Some(pid) = self.pid.take()
            && self.child.id().is_some()
        {
            use std::os::windows::process::CommandExt;
            let result = std::process::Command::new(windows_system_tool("taskkill.exe"))
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
            match result {
                Ok(status) if status.success() => (),
                Ok(status) => {
                    tracing::debug!(%status, pid, "taskkill failed or agent-host already exited")
                }
                Err(error) => {
                    tracing::warn!(%error, pid, "could not terminate agent-host process tree")
                }
            }
        }
        if let Err(error) = self.child.start_kill() {
            tracing::debug!(%error, "agent-host already exited or could not be killed");
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.terminate();
    }
}
