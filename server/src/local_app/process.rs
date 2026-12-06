//! Controls the Cursor desktop process before and after an explicit takeover.

use std::time::Duration;

use tokio::{
    process::Command,
    time::{sleep, Instant},
};

use std::path::PathBuf;

use crate::{Error, Result};

#[cfg(target_os = "linux")]
use std::process::Stdio;

const CURSOR_EXIT_TIMEOUT: Duration = Duration::from_secs(10);
const CURSOR_FORCE_EXIT_TIMEOUT: Duration = Duration::from_secs(5);
/// Cursor's agent workers run outside the IDE process tree: when the IDE exits
/// they are re-adopted by systemd and keep their old backend connection. Their
/// `comm` is `MainThread`, so only argv[0] identifies them.
const AGENT_WORKER_MARKER: &str = "anysphere.cursor-agent-worker";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

pub async fn terminate_cursor() -> Result<()> {
    terminate_platform_cursor().await
}

/// Restarts Cursor with `--test-backend-url` so its Agent transport uses the
/// local service. Cursor's extension host does not honor `http.proxy`, and with
/// HTTP/2 disabled it selects `cursorCreds.backendUrl` for Run/Bidi. The launch
/// flag is Cursor's supported override; it keeps the official account and
/// authentication flow intact.
/// Stops Cursor and waits until its process is gone. Callers that need to
/// patch Cursor's persisted state must use this so Cursor cannot overwrite the
/// write from its in-memory applicationUser snapshot.
pub async fn stop_cursor() -> Result<()> {
    terminate_cursor().await?;
    // The IDE exits without its workers; a leftover worker keeps the previous
    // backend connection, which makes Agent runs fail until it is gone.
    if let Err(error) = terminate_cursor_workers().await {
        tracing::warn!(%error, "failed to terminate Cursor agent workers");
    }
    match wait_for_cursor_exit(CURSOR_EXIT_TIMEOUT).await {
        Ok(()) => Ok(()),
        Err(_) => {
            tracing::warn!(
                "Cursor did not exit after the graceful stop timeout; forcing termination"
            );
            terminate_platform_cursor_forcefully().await?;
            wait_for_cursor_exit(CURSOR_FORCE_EXIT_TIMEOUT).await
        }
    }
}

pub async fn launch_cursor_with_backend(backend_url: &str) -> Result<()> {
    launch_platform_cursor(backend_url).await
}

pub async fn cursor_running() -> Result<bool> {
    cursor_running_platform().await
}

/// Whether any Cursor process is running: the IDE or a leftover agent worker.
pub async fn cursor_processes_running() -> Result<bool> {
    Ok(cursor_running().await? || !cursor_worker_pids().await?.is_empty())
}

/// Whether `arg0` is the command line of a Cursor agent worker. Only argv[0] is
/// matched: the worker shares its `comm` with unrelated processes and its full
/// command line contains the user's project paths.
fn is_cursor_agent_worker_arg0(arg0: &str) -> bool {
    let executable = arg0.strip_suffix(".exe").unwrap_or(arg0);
    executable.contains(AGENT_WORKER_MARKER) && executable.ends_with("cursor-agent")
}

#[cfg(target_os = "linux")]
async fn cursor_worker_pids() -> Result<Vec<u32>> {
    let mut pids = Vec::new();
    let mut entries = tokio::fs::read_dir("/proc").await?;
    while let Some(entry) = entries.next_entry().await? {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        // `/proc/<pid>/cmdline` is readable even where `exe` is not.
        let Ok(cmdline) = tokio::fs::read(entry.path().join("cmdline")).await else {
            continue;
        };
        let arg0 = cmdline.split(|byte| *byte == 0).next().unwrap_or_default();
        if is_cursor_agent_worker_arg0(&String::from_utf8_lossy(arg0)) && pid_is_live(pid).await? {
            pids.push(pid);
        }
    }
    Ok(pids)
}

#[cfg(target_os = "macos")]
async fn cursor_worker_pids() -> Result<Vec<u32>> {
    let output = Command::new("ps")
        .args(["-axo", "pid=,command="])
        .output()
        .await?;
    Ok(parse_ps_worker_pids(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// PowerShell lists every process whose image or command line names the
/// worker. `ExecutablePath` is argv[0] of a normally started process.
#[cfg(target_os = "windows")]
const WORKER_QUERY: &str = "Get-CimInstance Win32_Process | Where-Object { $_.Name -eq 'cursor-agent.exe' -or $_.CommandLine -like '*anysphere.cursor-agent-worker*' } | ForEach-Object { '{0}|{1}|{2}' -f $_.ProcessId, $_.ExecutablePath, $_.CommandLine }";

#[cfg(target_os = "windows")]
async fn cursor_worker_pids() -> Result<Vec<u32>> {
    // `taskkill /T` only covers the IDE tree; a worker that outlived it has to
    // be found through CIM and ended by its own PID.
    let mut command = Command::new("powershell");
    hide_console(&mut command);
    let output = command
        .args(["-NoProfile", "-NonInteractive", "-Command", WORKER_QUERY])
        .output()
        .await?;
    if !output.status.success() {
        return Err(Error::Config(
            "failed to list the Cursor agent worker processes".into(),
        ));
    }
    Ok(parse_cim_workers(&String::from_utf8_lossy(&output.stdout)))
}

/// Worker PIDs from `WORKER_QUERY` output: one `pid|executable|command line`
/// per line. `ExecutablePath` is empty for processes this user cannot inspect,
/// so the command line is the fallback.
#[cfg(any(target_os = "windows", test))]
fn parse_cim_workers(output: &str) -> Vec<u32> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.trim().splitn(3, '|');
            let pid = fields.next()?.trim().parse::<u32>().ok()?;
            let executable = fields.next().unwrap_or_default().trim();
            let command_line = fields.next().unwrap_or_default().trim();
            let arg0 = if executable.is_empty() {
                windows_argv0(command_line)
            } else {
                executable
            };
            is_cursor_agent_worker_arg0(arg0).then_some(pid)
        })
        .collect()
}

/// argv[0] of a Windows command line. It is quoted only when it contains spaces.
#[cfg(any(target_os = "windows", test))]
fn windows_argv0(command_line: &str) -> &str {
    let trimmed = command_line.trim_start();
    match trimmed.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or_default(),
        None => trimmed.split(' ').next().unwrap_or_default(),
    }
}

/// Worker PIDs from `ps -axo pid=,command=` output. The command line starts
/// with argv[0]; its arguments may contain spaces.
#[cfg(any(target_os = "macos", test))]
fn parse_ps_worker_pids(output: &str) -> Vec<u32> {
    output
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim().split_once(char::is_whitespace)?;
            let arg0 = command
                .trim_start()
                .split(char::is_whitespace)
                .next()
                .unwrap_or_default();
            let pid = pid.parse::<u32>().ok()?;
            is_cursor_agent_worker_arg0(arg0).then_some(pid)
        })
        .collect()
}

/// Terminates the agent workers that outlived their IDE.
pub async fn terminate_cursor_workers() -> Result<()> {
    let pids = cursor_worker_pids().await?;
    if pids.is_empty() {
        return Ok(());
    }
    tracing::info!(?pids, "terminating Cursor agent workers");
    signal_pids("TERM", &pids).await?;
    let mut live = wait_for_pids(&pids, CURSOR_EXIT_TIMEOUT).await?;
    if live.is_empty() {
        return Ok(());
    }
    tracing::warn!(
        ?live,
        "Cursor agent workers ignored the graceful stop; forcing termination"
    );
    signal_pids("KILL", &live).await?;
    live = wait_for_pids(&live, CURSOR_FORCE_EXIT_TIMEOUT).await?;
    if live.is_empty() {
        return Ok(());
    }
    Err(Error::Config(format!(
        "Cursor agent workers did not exit: {live:?}"
    )))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn signal_pids(signal: &str, pids: &[u32]) -> Result<()> {
    let status = Command::new("kill")
        .arg(format!("-{signal}"))
        .args(pids.iter().map(u32::to_string))
        .status()
        .await?;
    // `kill` reports failure when a PID is already gone, which is the goal.
    if status.success() || status.code() == Some(1) {
        Ok(())
    } else {
        Err(Error::Config(format!(
            "failed to send SIG{signal} to {pids:?}"
        )))
    }
}

/// Windows has no graceful termination for a detached process: `taskkill` ends
/// the worker and anything it started.
#[cfg(target_os = "windows")]
async fn signal_pids(_signal: &str, pids: &[u32]) -> Result<()> {
    let mut arguments: Vec<std::ffi::OsString> = vec!["/F".into(), "/T".into()];
    for pid in pids {
        arguments.push("/PID".into());
        arguments.push(pid.to_string().into());
    }
    let mut kill = Command::new("taskkill");
    hide_console(&mut kill);
    let output = kill.args(&arguments).output().await?;
    // `taskkill` reports every PID that was already gone; what matters is that
    // none of them is left.
    let mut live = Vec::new();
    for pid in pids {
        if pid_is_live(*pid).await? {
            live.push(*pid);
        }
    }
    if output.status.success() || live.is_empty() {
        return Ok(());
    }
    Err(Error::Config(format!(
        "failed to terminate the Cursor agent workers {live:?}: {}",
        describe_process_failure(output.status.code(), &output.stdout, &output.stderr)
    )))
}

/// Polls until none of `pids` is alive, then returns the ones still running.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
async fn wait_for_pids(pids: &[u32], timeout: Duration) -> Result<Vec<u32>> {
    let deadline = Instant::now() + timeout;
    loop {
        let mut live = Vec::new();
        for pid in pids {
            if pid_is_live(*pid).await? {
                live.push(*pid);
            }
        }
        if live.is_empty() || Instant::now() >= deadline {
            return Ok(live);
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// Returns the installed Cursor version, if it can be read without modifying
/// the installation. Used to detect an updater relaunch, which drops the
/// `--test-backend-url` argument and silently sends Agent runs to the official
/// backend.
pub async fn cursor_version() -> Result<Option<String>> {
    cursor_version_platform().await
}

/// Rewrites the desktop launcher so a Cursor started from the dock carries the
/// same backend override as `launch_cursor_with_backend`. Cursor's extension
/// host ignores `http.proxy`; a launcher without the switch sends every Agent
/// run to the official backend, which rejects BYOK model ids as unknown.
pub async fn install_launcher_override(backend_url: &str) -> Result<()> {
    launcher_override_platform(backend_url).await
}

/// Removes the launcher override installed by `install_launcher_override`.
/// Entries not written by this app are left untouched.
pub async fn remove_launcher_override() -> Result<()> {
    launcher_override_remove_platform().await
}

#[cfg(target_os = "linux")]
const LAUNCHER_MARKER: &str = "X-Grok-Build-Byok=true";
#[cfg(target_os = "linux")]
const LAUNCHER_FILES: [&str; 2] = ["cursor.desktop", "cursor-url-handler.desktop"];

#[cfg(target_os = "linux")]
fn launcher_override_dir() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(".local/share"))
        })
        .ok_or_else(|| Error::Config("cannot resolve the user data directory".into()))?;
    Ok(base.join("applications"))
}

#[cfg(target_os = "linux")]
fn rewrite_launcher(source: &str, backend_url: &str) -> Option<String> {
    if !source.lines().any(|line| line == "[Desktop Entry]")
        || !source.lines().any(|line| line.starts_with("Exec="))
    {
        return None;
    }
    let mut output = String::with_capacity(source.len() + 256);
    for line in source.lines() {
        if line == "[Desktop Entry]" {
            output.push_str(line);
            output.push('\n');
            output.push_str(LAUNCHER_MARKER);
            output.push('\n');
            continue;
        }
        if let Some(exec) = line.strip_prefix("Exec=") {
            let (program, args) = exec.split_once(' ').unwrap_or((exec, ""));
            output.push_str("Exec=env MOLTEN_GLASS_BACKEND_URL=");
            output.push_str(backend_url);
            output.push(' ');
            output.push_str(program);
            output.push_str(" --test-backend-url ");
            output.push_str(backend_url);
            if !args.is_empty() {
                output.push(' ');
                output.push_str(args);
            }
            output.push('\n');
            continue;
        }
        output.push_str(line);
        output.push('\n');
    }
    Some(output)
}

#[cfg(target_os = "linux")]
async fn launcher_override_platform(backend_url: &str) -> Result<()> {
    let target_dir = launcher_override_dir()?;
    for name in LAUNCHER_FILES {
        let source_path = PathBuf::from("/usr/share/applications").join(name);
        let Ok(source) = tokio::fs::read_to_string(&source_path).await else {
            continue;
        };
        let Some(rewritten) = rewrite_launcher(&source, backend_url) else {
            continue;
        };
        let target = target_dir.join(name);
        match tokio::fs::read_to_string(&target).await {
            Ok(existing) if !existing.contains(LAUNCHER_MARKER) => continue,
            Ok(existing) if existing == rewritten => continue,
            _ => {}
        }
        tokio::fs::create_dir_all(&target_dir).await?;
        let temporary = target.with_extension("tmp");
        tokio::fs::write(&temporary, rewritten.as_bytes()).await?;
        tokio::fs::rename(&temporary, &target).await?;
        tracing::info!(
            path = %target.display(),
            backend_url,
            "installed Cursor launcher override"
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn launcher_override_remove_platform() -> Result<()> {
    let target_dir = launcher_override_dir()?;
    for name in LAUNCHER_FILES {
        let target = target_dir.join(name);
        let Ok(existing) = tokio::fs::read_to_string(&target).await else {
            continue;
        };
        if existing.contains(LAUNCHER_MARKER) {
            tokio::fs::remove_file(&target).await?;
            tracing::info!(path = %target.display(), "removed Cursor launcher override");
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
async fn launcher_override_platform(_backend_url: &str) -> Result<()> {
    Ok(())
}

#[cfg(not(target_os = "linux"))]
async fn launcher_override_remove_platform() -> Result<()> {
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
fn version_from_package_json(text: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()?
        .get("version")?
        .as_str()
        .map(str::to_owned)
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
async fn read_package_version(path: PathBuf) -> Option<String> {
    let text = tokio::fs::read_to_string(path).await.ok()?;
    version_from_package_json(&text)
}

#[cfg(target_os = "macos")]
async fn cursor_version_platform() -> Result<Option<String>> {
    if let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,command="])
        .output()
        .await
    {
        if output.status.success() {
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let mut parts = line.split_whitespace();
                let _pid = parts.next();
                let Some(executable) = parts.next() else {
                    continue;
                };
                let Some(bundle) = executable.strip_suffix("/Contents/MacOS/Cursor") else {
                    continue;
                };
                if let Some(version) = read_package_version(
                    PathBuf::from(bundle).join("Contents/Resources/app/package.json"),
                )
                .await
                {
                    return Ok(Some(version));
                }
            }
        }
    }
    Ok(read_package_version(PathBuf::from(
        "/Applications/Cursor.app/Contents/Resources/app/package.json",
    ))
    .await)
}

#[cfg(target_os = "linux")]
async fn cursor_version_platform() -> Result<Option<String>> {
    for candidate in [
        "/usr/share/cursor/resources/app/package.json",
        "/opt/Cursor/resources/app/package.json",
        "/opt/cursor/resources/app/package.json",
    ] {
        if let Some(version) = read_package_version(PathBuf::from(candidate)).await {
            return Ok(Some(version));
        }
    }
    if let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,command="])
        .output()
        .await
    {
        if output.status.success() {
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let mut parts = line.split_whitespace();
                let _pid = parts.next();
                let Some(executable) = parts.next() else {
                    continue;
                };
                if !(executable.ends_with("/cursor") || executable.ends_with("/Cursor")) {
                    continue;
                }
                let Some(root) = PathBuf::from(executable)
                    .parent()
                    .map(|path| path.to_path_buf())
                else {
                    continue;
                };
                if let Some(version) =
                    read_package_version(root.join("resources/app/package.json")).await
                {
                    return Ok(Some(version));
                }
            }
        }
    }
    Ok(None)
}

#[cfg(target_os = "windows")]
async fn cursor_version_platform() -> Result<Option<String>> {
    let Some(executable) = windows_cursor_executable().filter(|path| path.exists()) else {
        return Ok(None);
    };
    let Some(root) = executable.parent() else {
        return Ok(None);
    };
    Ok(read_package_version(root.join("resources").join("app").join("package.json")).await)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
async fn cursor_version_platform() -> Result<Option<String>> {
    Ok(None)
}

async fn wait_for_cursor_exit(timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if !cursor_running_platform().await? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Error::Config(
                "Cursor did not exit before the backend restart".into(),
            ));
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// The IDE and agent host names used by Cursor and the Grok Build fork.
/// `pgrep -x` matches the whole `comm`, so these stay distinct from the
/// agent-control binary (`grok-build-byok`).
#[cfg(any(target_os = "macos", target_os = "linux"))]
const CURSOR_PROCESS_NAMES: &[&str] = &[
    "Cursor",
    "cursor",
    "Grok Build",
    "grokbuild",
    "grok-build",
    "grok-agents",
];

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn cursor_running_platform() -> Result<bool> {
    for name in CURSOR_PROCESS_NAMES {
        if process_running(name).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn process_running(name: &str) -> Result<bool> {
    let output = Command::new("pgrep").args(["-x", name]).output().await?;
    match output.status.code() {
        Some(0) => {
            for pid in String::from_utf8_lossy(&output.stdout).lines() {
                let Ok(pid) = pid.trim().parse::<u32>() else {
                    continue;
                };
                if pid_is_live(pid).await? {
                    return Ok(true);
                }
            }
            // `pgrep` still reports zombies until their parent reaps them.
            Ok(false)
        }
        Some(1) => Ok(false),
        _ => Err(Error::Config(format!(
            "failed to inspect the {name} process"
        ))),
    }
}

#[cfg(target_os = "linux")]
async fn pid_is_live(pid: u32) -> Result<bool> {
    let stat = match tokio::fs::read_to_string(format!("/proc/{pid}/stat")).await {
        Ok(stat) => stat,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Ok(true),
    };
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next());
    Ok(state != Some("Z"))
}

#[cfg(target_os = "windows")]
async fn pid_is_live(pid: u32) -> Result<bool> {
    let mut list = Command::new("tasklist");
    hide_console(&mut list);
    let output = list
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .await?;
    if !output.status.success() {
        return Err(Error::Config(format!(
            "failed to inspect the process {pid}"
        )));
    }
    Ok(tasklist_reports_pid(
        &String::from_utf8_lossy(&output.stdout),
        pid,
    ))
}

/// Whether `tasklist /FO CSV /NH` output lists `pid`: the second column of a
/// row is the PID in quotes, and a missing process produces an INFO line.
#[cfg(any(target_os = "windows", test))]
fn tasklist_reports_pid(csv: &str, pid: u32) -> bool {
    let expected = pid.to_string();
    csv.lines().any(|line| {
        line.split(',')
            .nth(1)
            .is_some_and(|field| field.trim_matches('"') == expected)
    })
}

#[cfg(target_os = "macos")]
async fn pid_is_live(pid: u32) -> Result<bool> {
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .await?;
    if !output.status.success() {
        return Ok(false);
    }
    let state = String::from_utf8_lossy(&output.stdout);
    let state = state.trim();
    Ok(!state.is_empty() && !state.starts_with('Z'))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn terminate_platform_cursor() -> Result<()> {
    for name in CURSOR_PROCESS_NAMES {
        terminate_unix_process(name).await?;
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn terminate_platform_cursor_forcefully() -> Result<()> {
    for name in CURSOR_PROCESS_NAMES {
        terminate_unix_process_forcefully(name).await?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
async fn terminate_platform_cursor_forcefully() -> Result<()> {
    terminate_platform_cursor().await
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn terminate_unix_process_forcefully(name: &str) -> Result<()> {
    if !process_running(name).await? {
        return Ok(());
    }
    let terminated = Command::new("pkill")
        .args(["-KILL", "-x", name])
        .status()
        .await?;
    if terminated.success() || terminated.code() == Some(1) {
        Ok(())
    } else {
        Err(Error::Config(format!(
            "failed to force-terminate the {name} process"
        )))
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn terminate_unix_process(name: &str) -> Result<()> {
    if !process_running(name).await? {
        return Ok(());
    }
    let terminated = Command::new("pkill").args(["-x", name]).status().await?;
    if terminated.success() || terminated.code() == Some(1) {
        Ok(())
    } else {
        Err(Error::Config(format!(
            "failed to terminate the {name} process"
        )))
    }
}

#[cfg(target_os = "macos")]
async fn launch_platform_cursor(backend_url: &str) -> Result<()> {
    // The glass Settings → Models page runs in a separate molten engine that
    // reads MOLTEN_GLASS_BACKEND_URL instead of --test-backend-url. Point both
    // at the local service so the settings catalog includes BYOK models.
    let molten_backend = format!("MOLTEN_GLASS_BACKEND_URL={backend_url}");
    let status = Command::new("open")
        .args([
            "--env",
            molten_backend.as_str(),
            "-a",
            "Cursor",
            "--args",
            "--test-backend-url",
            backend_url,
        ])
        .status()
        .await?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::Config(format!(
            "failed to launch Cursor with the local backend ({status})"
        )))
    }
}

#[cfg(target_os = "linux")]
async fn launch_platform_cursor(backend_url: &str) -> Result<()> {
    let mut child = Command::new("cursor")
        .env("MOLTEN_GLASS_BACKEND_URL", backend_url)
        .args(["--test-backend-url", backend_url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| Error::Config(format!("failed to launch Cursor: {error}")))?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

#[cfg(target_os = "windows")]
async fn cursor_running_platform() -> Result<bool> {
    let mut list = Command::new("tasklist");
    hide_console(&mut list);
    let processes = list
        .args(["/FI", "IMAGENAME eq Cursor.exe", "/NH", "/FO", "CSV"])
        .output()
        .await?;
    if !processes.status.success() {
        return Err(Error::Config(
            "failed to inspect the Cursor.exe process".into(),
        ));
    }
    Ok(String::from_utf8_lossy(&processes.stdout)
        .to_ascii_lowercase()
        .contains("cursor.exe"))
}

#[cfg(target_os = "windows")]
async fn terminate_platform_cursor() -> Result<()> {
    if !cursor_running_platform().await? {
        return Ok(());
    }
    let mut last_failure = None;
    for attempt in 0..3 {
        let mut kill = Command::new("taskkill");
        hide_console(&mut kill);
        let output = kill
            .args(["/F", "/T", "/IM", "Cursor.exe"])
            .output()
            .await?;
        // taskkill returns non-zero when a child has already exited, when only
        // some instances matched, or when Cursor is elevated. The goal is that
        // no Cursor.exe remains, so re-check instead of trusting the code.
        if taskkill_outcome(output.status.success(), cursor_running_platform().await?)
            == KillOutcome::Done
        {
            return Ok(());
        }
        let detail = describe_process_failure(output.status.code(), &output.stdout, &output.stderr);
        tracing::debug!(
            attempt = attempt + 1,
            %detail,
            "taskkill did not stop Cursor"
        );
        last_failure = Some(detail);
        if attempt < 2 {
            sleep(Duration::from_millis(200)).await;
        }
    }
    Err(Error::Config(match last_failure {
        Some(detail) => format!(
            "failed to terminate the Cursor.exe process ({detail}); close Cursor manually or run Grok Build BYOK with the same privilege level"
        ),
        None => "failed to terminate the Cursor.exe process".into(),
    }))
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KillOutcome {
    Done,
    Retry,
}

/// A non-zero taskkill exit code is not fatal when Cursor is already gone.
/// Races with Cursor's own updater and partial child failures both produce
/// non-zero exits even though the stop succeeded.
#[cfg(any(target_os = "windows", test))]
fn taskkill_outcome(success: bool, still_running: bool) -> KillOutcome {
    if success || !still_running {
        KillOutcome::Done
    } else {
        KillOutcome::Retry
    }
}

#[cfg(any(target_os = "windows", test))]
fn describe_process_failure(exit_code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> String {
    let mut detail = match exit_code {
        Some(code) => format!("taskkill exited with {code}"),
        None => "taskkill was terminated by a signal".to_string(),
    };
    for (label, bytes) in [("stdout", stdout), ("stderr", stderr)] {
        let text = String::from_utf8_lossy(bytes).replace(['\r', '\n'], " ");
        let text = text.trim();
        if !text.is_empty() {
            detail.push_str(&format!(
                "; {label}: {}",
                text.chars().take(300).collect::<String>()
            ));
        }
    }
    detail
}

#[cfg(target_os = "windows")]
async fn launch_platform_cursor(backend_url: &str) -> Result<()> {
    if let Some(executable) = windows_cursor_executable().filter(|path| path.exists()) {
        let mut child = Command::new(executable)
            .env("MOLTEN_GLASS_BACKEND_URL", backend_url)
            .args(["--test-backend-url", backend_url])
            .spawn()
            .map_err(|error| Error::Config(format!("failed to launch Cursor: {error}")))?;
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        return Ok(());
    }
    let mut command = Command::new("cmd");
    hide_console(&mut command);
    let status = command
        .env("MOLTEN_GLASS_BACKEND_URL", backend_url)
        .args([
            "/C",
            "start",
            "",
            "Cursor.exe",
            "--test-backend-url",
            backend_url,
        ])
        .status()
        .await?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::Config(format!(
            "failed to launch Cursor with the local backend ({status})"
        )))
    }
}

#[cfg(target_os = "windows")]
fn windows_cursor_executable() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|local| local.join("Programs").join("cursor").join("Cursor.exe"))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
async fn cursor_running_platform() -> Result<bool> {
    Err(Error::Config(format!(
        "controlling Cursor is unsupported on {}",
        std::env::consts::OS
    )))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
async fn terminate_platform_cursor() -> Result<()> {
    Err(Error::Config(format!(
        "terminating Cursor is unsupported on {}",
        std::env::consts::OS
    )))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
async fn launch_platform_cursor(_backend_url: &str) -> Result<()> {
    Err(Error::Config(format!(
        "launching Cursor is unsupported on {}",
        std::env::consts::OS
    )))
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::CURSOR_PROCESS_NAMES;

    #[test]
    fn process_names_cover_cursor_and_grok_build() {
        for name in ["Cursor", "cursor", "grokbuild", "grok-agents"] {
            assert!(CURSOR_PROCESS_NAMES.contains(&name), "{name}");
        }
        assert!(!CURSOR_PROCESS_NAMES.contains(&"grok-build-byok"));
    }
}

#[cfg(test)]
mod worker_tests {
    use super::{
        is_cursor_agent_worker_arg0, parse_cim_workers, parse_ps_worker_pids, tasklist_reports_pid,
    };

    #[test]
    fn cursor_agent_workers_are_matched_by_argv0_only() {
        let worker = "/home/lin/.config/Cursor/User/globalStorage/anysphere.cursor-agent-worker/agent-cli/.local/bin/cursor-agent";
        assert!(is_cursor_agent_worker_arg0(worker));
        // Windows gives the same binary an `.exe` suffix.
        assert!(is_cursor_agent_worker_arg0(
            r"C:\Users\lin\AppData\Roaming\Cursor\User\globalStorage\anysphere.cursor-agent-worker\agent-cli\cursor-agent.exe"
        ));
        assert!(!is_cursor_agent_worker_arg0(&format!(
            "{worker} --endpoint http://127.0.0.1:16605"
        )));
        for other in [
            "/usr/share/cursor/cursor",
            "/usr/bin/grok-build-byok",
            "/usr/bin/node /home/lin/.zcode/managed-runner.mjs",
            "/usr/bin/zsh",
            "",
        ] {
            assert!(!is_cursor_agent_worker_arg0(other), "{other}");
        }
    }

    #[test]
    fn ps_output_yields_only_worker_pids() {
        let worker = "/home/lin/.config/Cursor/User/globalStorage/anysphere.cursor-agent-worker/agent-cli/.local/bin/cursor-agent";
        let output = format!(
            "  107998 {worker} --worker-dir /home/lin --verbose\n  21914 /usr/bin/node /tmp/managed-runner.mjs\n  107113 /usr/share/cursor/cursor\n  abc {worker}\n"
        );
        assert_eq!(parse_ps_worker_pids(&output), vec![107998]);
    }

    #[test]
    fn cim_output_yields_only_worker_pids() {
        let output = concat!(
            r"1234|C:\Users\lin\AppData\anysphere.cursor-agent-worker\agent-cli\cursor-agent.exe|C:\Users\lin\AppData\anysphere.cursor-agent-worker\agent-cli\cursor-agent.exe --endpoint http://127.0.0.1:16605 worker start",
            "\n",
            // No ExecutablePath: the quoted command line supplies argv[0].
            r#"4321||"C:\Users\Lin Wan\AppData\anysphere.cursor-agent-worker\agent-cli\cursor-agent.exe" --verbose"#,
            "\n",
            r"9999|C:\Users\lin\AppData\Local\Programs\cursor\Cursor.exe|C:\Users\lin\AppData\Local\Programs\cursor\Cursor.exe",
            "\n",
            r"7777|C:\Users\lin\AppData\anysphere.cursor-agent-worker\helper.exe|helper",
            "\n",
            "abc|C:\\anysphere.cursor-agent-worker\\cursor-agent.exe|x",
            "\n",
        );
        assert_eq!(parse_cim_workers(output), vec![1234, 4321]);
    }

    #[test]
    fn tasklist_csv_reports_only_the_requested_pid() {
        let listed = "\"cursor-agent.exe\",\"1234\",\"Console\",\"1\",\"12,345 K\"\r\n";
        assert!(tasklist_reports_pid(listed, 1234));
        // A PID that is only a suffix of a listed one does not count.
        assert!(!tasklist_reports_pid(listed, 234));
        assert!(!tasklist_reports_pid(
            "INFO: No tasks are running which match the specified criteria.\r\n",
            1234
        ));
    }
}

#[cfg(test)]
mod version_tests {
    use super::version_from_package_json;

    #[test]
    fn reads_version_from_cursor_package_json() {
        assert_eq!(
            version_from_package_json(r#"{"version":"3.31.15"}"#).as_deref(),
            Some("3.31.15")
        );
        assert_eq!(version_from_package_json("{}"), None);
        assert_eq!(version_from_package_json("not json"), None);
    }
}

#[cfg(test)]
mod process_failure_tests {
    use super::{describe_process_failure, taskkill_outcome, KillOutcome};

    #[test]
    fn taskkill_exit_code_does_not_override_the_process_state() {
        assert_eq!(taskkill_outcome(false, false), KillOutcome::Done);
        assert_eq!(taskkill_outcome(false, true), KillOutcome::Retry);
        assert_eq!(taskkill_outcome(true, false), KillOutcome::Done);
        assert_eq!(taskkill_outcome(true, true), KillOutcome::Done);
    }

    #[test]
    fn taskkill_failure_detail_keeps_exit_code_and_reason() {
        let detail = describe_process_failure(
            Some(128),
            b"",
            b"ERROR: The process \"Cursor.exe\" not found.\r\n",
        );
        assert!(detail.contains("128"));
        assert!(detail.contains("not found"));
        assert!(!detail.contains('\n'));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod launcher_tests {
    use super::rewrite_launcher;

    const ENTRY: &str = "[Desktop Entry]\nName=Grok Build\nExec=/usr/share/cursor/cursor %F\nType=Application\n\n[Desktop Action new-empty-window]\nExec=/usr/share/cursor/cursor --new-window %F\n";

    #[test]
    fn launcher_override_adds_the_backend_switch_to_every_exec_line() {
        let rewritten = rewrite_launcher(ENTRY, "http://127.0.0.1:13293").unwrap();
        assert!(rewritten.contains("X-Grok-Build-Byok=true"));
        assert!(rewritten.contains(
            "Exec=env MOLTEN_GLASS_BACKEND_URL=http://127.0.0.1:13293 /usr/share/cursor/cursor --test-backend-url http://127.0.0.1:13293 %F"
        ));
        assert!(rewritten.contains(
            "Exec=env MOLTEN_GLASS_BACKEND_URL=http://127.0.0.1:13293 /usr/share/cursor/cursor --test-backend-url http://127.0.0.1:13293 --new-window %F"
        ));
        assert!(rewritten.contains("Name=Grok Build"));
    }

    #[test]
    fn launcher_override_ignores_entries_without_exec() {
        assert!(rewrite_launcher("[Desktop Entry]\nName=Empty\n", "http://127.0.0.1:1").is_none());
        assert!(
            rewrite_launcher("Name=No section\nExec=cursor %F\n", "http://127.0.0.1:1").is_none()
        );
    }
}
