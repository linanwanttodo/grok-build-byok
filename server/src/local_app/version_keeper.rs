//! Pins the installed Cursor/grok-build version.
//!
//! Cursor's agent loop runs in the cloud; the local install is the interface.
//! Keeping a known-good version is therefore safe and avoids a Cursor update
//! silently breaking the local backend. On Linux the package is held with
//! `apt-mark`; every platform also disables Cursor's in-app updater.

use std::{fs, path::PathBuf};

#[cfg(target_os = "linux")]
use std::process::Command;

use serde::Serialize;

use crate::{local_app::cursor_patch::CursorInstall, Error, Result};

const UPDATE_MODE_KEY: &str = "update.mode";
#[cfg(target_os = "linux")]
const LINUX_PACKAGE: &str = "cursor";

#[derive(Debug, Clone, Serialize)]
pub struct VersionKeeperStatus {
    pub platform: String,
    pub version: Option<String>,
    pub supported: bool,
    pub held: bool,
    pub package_held: bool,
    pub update_mode_disabled: bool,
    pub settings_path: Option<String>,
    pub error: Option<String>,
}

pub fn status() -> VersionKeeperStatus {
    let platform = std::env::consts::OS.to_string();
    let version = CursorInstall::detected().version();
    let package_held = package_held();
    let settings = user_settings_path();
    let update_mode_disabled = settings
        .as_deref()
        .and_then(|path| read_update_mode(path).ok().flatten())
        .is_some_and(|mode| mode == "none");
    VersionKeeperStatus {
        supported: version.is_some(),
        held: package_held || update_mode_disabled,
        package_held,
        update_mode_disabled,
        settings_path: settings.map(|path| path.display().to_string()),
        platform,
        version,
        error: None,
    }
}

pub fn set_held(held: bool) -> Result<VersionKeeperStatus> {
    let settings = user_settings_path()
        .ok_or_else(|| Error::Config("cannot resolve the Cursor settings file".into()))?;
    set_update_mode(&settings, held)?;
    #[cfg(target_os = "linux")]
    {
        let argument = if held { "hold" } else { "unhold" };
        run_apt_mark(argument)?;
    }
    Ok(status())
}

fn package_held() -> bool {
    #[cfg(target_os = "linux")]
    {
        let output = Command::new("apt-mark").arg("showhold").output();
        output
            .map(|output| {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout)
                        .lines()
                        .any(|line| line.trim() == LINUX_PACKAGE)
            })
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    false
}

#[cfg(target_os = "linux")]
fn run_apt_mark(argument: &str) -> Result<()> {
    let mut command = if PathBuf::from("/usr/bin/pkexec").exists() {
        let mut command = Command::new("/usr/bin/pkexec");
        command.arg("/usr/bin/apt-mark");
        command
    } else {
        let mut command = Command::new("sudo");
        command.args(["-n", "/usr/bin/apt-mark"]);
        command
    };
    let status = command
        .arg(argument)
        .arg(LINUX_PACKAGE)
        .status()
        .map_err(|error| Error::Config(format!("cannot run apt-mark: {error}")))?;
    if !status.success() {
        return Err(Error::Config(format!(
            "apt-mark {argument} {LINUX_PACKAGE} failed with exit code {}",
            status.code().unwrap_or(-1)
        )));
    }
    Ok(())
}

fn read_update_mode(path: &std::path::Path) -> Result<Option<String>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::Config(format!(
                "cannot read {}: {error}",
                path.display()
            )));
        }
    };
    let document: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&text)
        .map_err(|error| Error::Config(format!("cannot parse {}: {error}", path.display())))?;
    Ok(document
        .get(UPDATE_MODE_KEY)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned))
}

fn set_update_mode(path: &std::path::Path, held: bool) -> Result<()> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".into(),
        Err(error) => {
            return Err(Error::Config(format!(
                "cannot read {}: {error}",
                path.display()
            )));
        }
    };
    let mut document: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&text)
        .map_err(|error| Error::Config(format!("cannot parse {}: {error}", path.display())))?;
    if held {
        document.insert(UPDATE_MODE_KEY.into(), "none".into());
    } else {
        document.remove(UPDATE_MODE_KEY);
    }
    let contents = serde_json::to_string_pretty(&document)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.grok-build-byok.tmp");
    fs::write(&temporary, format!("{contents}\n"))
        .map_err(|error| Error::Config(format!("cannot write {}: {error}", temporary.display())))?;
    fs::rename(&temporary, path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        Error::Config(format!("cannot replace {}: {error}", path.display()))
    })
}

fn user_settings_path() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".config/Cursor/User/settings.json"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home).join("Library/Application Support/Cursor/User/settings.json")
        })
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(|app_data| PathBuf::from(app_data).join("Cursor/User/settings.json"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_mode_is_written_and_removed() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        fs::write(&path, "{\n  \"terminal.integrated\": true\n}\n").unwrap();
        set_update_mode(&path, true).unwrap();
        assert_eq!(read_update_mode(&path).unwrap().as_deref(), Some("none"));
        set_update_mode(&path, false).unwrap();
        assert_eq!(read_update_mode(&path).unwrap(), None);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("terminal.integrated"));
    }
}
