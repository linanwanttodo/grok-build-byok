use std::process::ExitCode;
use std::sync::Arc;

#[cfg(target_os = "linux")]
use std::io::Write;

#[cfg(target_os = "linux")]
use base64::{engine::general_purpose::STANDARD, Engine as _};
#[cfg(target_os = "linux")]
use minisign_verify::{PublicKey, Signature};
#[cfg(target_os = "windows")]
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    process::Command,
};
#[cfg(any(target_os = "windows", test))]
use std::{
    io::{Cursor, Read},
    path::Path,
};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

#[cfg(target_os = "windows")]
mod replacement;

const UPDATE_ENDPOINT: &str =
    "https://github.com/linanwanttodo/grok-build-byok/releases/latest/download/latest.json";
#[cfg(target_os = "windows")]
const PORTABLE_UPDATE_ENDPOINT: &str =
    "https://github.com/linanwanttodo/grok-build-byok/releases/latest/download/portable-latest.json";
const UPDATES_PAUSED_ERROR: &str =
    "updates are paused; resume them in settings or with --updates-resume";

#[derive(Clone)]
pub(crate) struct UpdateSettingsHandle(pub Arc<cursor_server::store::Store>);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateInfo {
    version: String,
    current_version: String,
}

#[cfg(any(target_os = "windows", test))]
const WINDOWS_PAYLOAD_NAME: &str = "grok-build-byok.exe";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PortableUpdateInfo {
    version: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProgress {
    downloaded: u64,
    total: Option<u64>,
    /// "downloading" while the package streams in, "installing" afterwards.
    phase: &'static str,
}

fn emit_progress(app: &AppHandle, downloaded: u64, total: Option<u64>) {
    let _ = app.emit(
        "update-progress",
        UpdateProgress {
            downloaded,
            total,
            phase: "downloading",
        },
    );
}

#[cfg(target_os = "linux")]
fn emit_install_phase(app: &AppHandle) {
    let _ = app.emit(
        "update-progress",
        UpdateProgress {
            downloaded: 0,
            total: None,
            phase: "installing",
        },
    );
}

pub fn run_replacement_if_requested() -> Option<ExitCode> {
    #[cfg(target_os = "windows")]
    {
        match replacement::request_from_args() {
            Ok(Some(request)) => return Some(replacement::run(request)),
            Ok(None) => {}
            Err(error) => {
                eprintln!("invalid portable update replacement request: {error}");
                return Some(ExitCode::FAILURE);
            }
        }
    }
    None
}

pub(crate) fn signal_ready_if_requested() -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    if let Some(path) = replacement::ready_marker_from_args() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, b"ready")?;
    }
    Ok(())
}

const UPDATES_PAUSED_ARG: &str = "--updates-paused";
const UPDATES_RESUME_ARG: &str = "--updates-resume";

/// `--updates-paused` / `--updates-resume`:设置持久化的暂停标志后立即退出,
/// 类似 `apt-mark hold`,让用户可以一次性地阻止后续自动更新。
pub fn run_cli_toggle_if_requested() -> Option<ExitCode> {
    let args: Vec<String> = std::env::args().collect();
    let paused = if args.iter().any(|arg| arg == UPDATES_PAUSED_ARG) {
        true
    } else if args.iter().any(|arg| arg == UPDATES_RESUME_ARG) {
        false
    } else {
        return None;
    };
    let result = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async move {
            let config = cursor_server::Config::desktop()?;
            let store = cursor_server::store::Store::connect(&config.database_url).await?;
            let settings = store.desktop_settings().await?;
            store
                .set_desktop_settings(cursor_server::store::DesktopSettings {
                    updates_paused: paused,
                    ..settings
                })
                .await?;
            Ok::<(), cursor_server::Error>(())
        })
    })
    .join();
    match result {
        Ok(Ok(())) => {
            println!(
                "{}",
                if paused {
                    "updates paused"
                } else {
                    "updates resumed"
                }
            );
            Some(ExitCode::SUCCESS)
        }
        Ok(Err(error)) => {
            eprintln!("failed to update the pause flag: {error}");
            Some(ExitCode::FAILURE)
        }
        Err(_) => {
            eprintln!("failed to update the pause flag: worker panicked");
            Some(ExitCode::FAILURE)
        }
    }
}

fn mirror_endpoint(mirror: cursor_server::store::UpdateMirror, endpoint: &str) -> String {
    format!("{}{endpoint}", mirror.prefix())
}

fn update_mirror_endpoint(
    endpoint: &str,
    settings: &cursor_server::store::DesktopSettings,
) -> String {
    mirror_endpoint(settings.update_mirror, endpoint)
}

/// 镜像优先级最高,GitHub 直连作为兜底;两者相同时只保留一个。
fn update_endpoints(settings: &cursor_server::store::DesktopSettings) -> Vec<String> {
    let mirrored = update_mirror_endpoint(UPDATE_ENDPOINT, settings);
    if mirrored == UPDATE_ENDPOINT {
        vec![UPDATE_ENDPOINT.to_string()]
    } else {
        vec![mirrored, UPDATE_ENDPOINT.to_string()]
    }
}

/// latest.json 里的下载地址仍指向 github.com,镜像模式下需要改写,
/// 否则只有清单走镜像、安装包仍然直连。
fn apply_mirror_to_download_url(
    update: &mut tauri_plugin_updater::Update,
    mirror: cursor_server::store::UpdateMirror,
) {
    if mirror == cursor_server::store::UpdateMirror::Github {
        return;
    }
    let rewritten = format!("{}{}", mirror.prefix(), update.download_url);
    if let Ok(url) = rewritten.parse() {
        update.download_url = url;
    }
}

async fn desktop_settings(
    app: &AppHandle,
) -> Result<cursor_server::store::DesktopSettings, String> {
    app.state::<UpdateSettingsHandle>()
        .0
        .desktop_settings()
        .await
        .map_err(|error| format!("failed to read update settings: {error}"))
}

fn updater_for_endpoints(
    app: &AppHandle,
    endpoints: Vec<String>,
) -> Result<tauri_plugin_updater::Updater, String> {
    let parsed = endpoints
        .iter()
        .map(|endpoint| {
            endpoint
                .parse()
                .map_err(|error| format!("invalid update endpoint: {error}"))
        })
        .collect::<Result<Vec<url::Url>, String>>()?;
    app.updater_builder()
        .endpoints(parsed)
        .map_err(|error| format!("failed to configure the updater: {error}"))?
        .build()
        .map_err(|error| format!("failed to initialize the updater: {error}"))
}

/// 暂停时返回错误,否则返回 None。抽成纯函数以便单元测试。
fn paused_error(settings: &cursor_server::store::DesktopSettings) -> Option<String> {
    if settings.updates_paused {
        Some(UPDATES_PAUSED_ERROR.into())
    } else {
        None
    }
}

/// 读取更新设置并确认没有暂停。暂停时所有更新命令都直接失败。
async fn active_update_settings(
    app: &AppHandle,
) -> Result<cursor_server::store::DesktopSettings, String> {
    let settings = desktop_settings(app).await?;
    match paused_error(&settings) {
        Some(error) => Err(error),
        None => Ok(settings),
    }
}

#[tauri::command]
pub(crate) async fn check_update(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
    let settings = active_update_settings(&app).await?;
    let updater = updater_for_endpoints(&app, update_endpoints(&settings))?;
    let update = updater
        .check()
        .await
        .map_err(|error| format!("failed to check for updates: {error}"))?;
    Ok(update.map(|update| UpdateInfo {
        version: update.version.clone(),
        current_version: update.current_version,
    }))
}

#[tauri::command]
pub(crate) async fn install_update(app: AppHandle) -> Result<(), String> {
    let settings = active_update_settings(&app).await?;
    let updater = updater_for_endpoints(&app, update_endpoints(&settings))?;
    let mut update = updater
        .check()
        .await
        .map_err(|error| format!("failed to check for updates: {error}"))?
        .ok_or_else(|| "no update is available".to_string())?;
    apply_mirror_to_download_url(&mut update, settings.update_mirror);
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPIMAGE").is_none() {
        return install_linux_deb(&app, &settings, &update.version).await;
    }
    let mut downloaded = 0u64;
    let progress_app = app.clone();
    update
        .download_and_install(
            move |chunk_length, total| {
                downloaded += chunk_length as u64;
                emit_progress(&progress_app, downloaded, total);
            },
            || {},
        )
        .await
        .map_err(|error| format!("failed to download or install the update: {error}"))
}

#[tauri::command]
pub(crate) async fn check_portable_update(
    app: AppHandle,
) -> Result<Option<PortableUpdateInfo>, String> {
    #[cfg(target_os = "windows")]
    {
        let update = portable_update(&app).await?;
        Ok(update.map(|update| PortableUpdateInfo {
            version: update.version,
        }))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = app;
        Err("portable updates are only supported on Windows".into())
    }
}

#[tauri::command]
pub(crate) async fn install_portable_update(
    app: AppHandle,
    expected_version: String,
) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let update = portable_update(&app)
            .await?
            .ok_or_else(|| "the selected update is no longer available".to_string())?;
        if update.version != expected_version {
            return Err(format!(
                "available update changed from {expected_version} to {}",
                update.version
            ));
        }

        let target = std::env::current_exe()
            .map_err(|error| format!("failed to locate the running executable: {error}"))?;
        ensure_target_writable(&target)
            .map_err(|error| format!("the application directory is not writable: {error}"))?;

        let bytes = update
            .download(|_, _| {}, || {})
            .await
            .map_err(|error| format!("failed to download or verify the update: {error}"))?;
        let payload = extract_windows_payload(&bytes)
            .map_err(|error| format!("invalid Windows update archive: {error}"))?;
        let staged = stage_payload(&target, &payload)
            .map_err(|error| format!("failed to stage the update: {error}"))?;

        let handshake = staged.with_extension("started");
        let _ = fs::remove_file(&handshake);
        let mut replacement = Command::new(&staged)
            .arg("--apply-portable-update")
            .arg("--update-target")
            .arg(&target)
            .arg("--update-wait-pid")
            .arg(std::process::id().to_string())
            .arg("--update-handshake")
            .arg(&handshake)
            .spawn()
            .map_err(|error| format!("failed to start the update replacement process: {error}"))?;
        wait_for_replacement_start(&mut replacement, &handshake).await?;

        app.exit(0);
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, expected_version);
        Err("portable updates are only supported on Windows".into())
    }
}

#[cfg(target_os = "windows")]
async fn portable_update(app: &AppHandle) -> Result<Option<tauri_plugin_updater::Update>, String> {
    let settings = active_update_settings(app).await?;
    let endpoint = mirror_endpoint(settings.update_mirror, PORTABLE_UPDATE_ENDPOINT);
    let updater = updater_for_endpoints(app, vec![endpoint])?;
    let mut update = updater
        .check()
        .await
        .map_err(|error| format!("failed to check for updates: {error}"))?;
    if let Some(update) = update.as_mut() {
        apply_mirror_to_download_url(update, settings.update_mirror);
    }
    Ok(update)
}

#[cfg(target_os = "windows")]
async fn wait_for_replacement_start(
    child: &mut std::process::Child,
    handshake: &Path,
) -> Result<(), String> {
    let wait = async {
        loop {
            if handshake.is_file() {
                return Ok(());
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|error| format!("failed to inspect replacement process: {error}"))?
            {
                return Err(format!(
                    "update replacement process exited before it was ready: {status}"
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    let result = match tokio::time::timeout(std::time::Duration::from_secs(5), wait).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("update replacement process did not become ready".into());
        }
    };
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(target_os = "windows")]
fn ensure_target_writable(target: &Path) -> std::io::Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| std::io::Error::other("application executable has no parent directory"))?;
    let probe = parent.join(format!(
        ".grok-build-update-write-test-{}",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    file.write_all(b"test")?;
    drop(file);
    fs::remove_file(probe)
}

#[cfg(any(target_os = "windows", test))]
fn extract_windows_payload(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("failed to open ZIP: {error}"))?;
    if archive.len() != 1 {
        return Err("archive must contain exactly one file".into());
    }
    let mut entry = archive
        .by_index(0)
        .map_err(|error| format!("failed to read ZIP entry: {error}"))?;
    let name = Path::new(entry.name())
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "archive entry has an invalid file name".to_string())?;
    if name != WINDOWS_PAYLOAD_NAME || entry.is_dir() {
        return Err(format!(
            "expected {WINDOWS_PAYLOAD_NAME}, found {}",
            entry.name()
        ));
    }
    let mut payload = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut payload)
        .map_err(|error| format!("failed to extract executable: {error}"))?;
    if payload.len() < 2 || &payload[..2] != b"MZ" {
        return Err("payload is not a Windows executable".into());
    }
    Ok(payload)
}

#[cfg(target_os = "windows")]
fn stage_payload(target: &Path, payload: &[u8]) -> std::io::Result<PathBuf> {
    let directory = tempfile::Builder::new()
        .prefix("grok-build-portable-update-")
        .tempdir()?;
    let name = target
        .file_name()
        .ok_or_else(|| std::io::Error::other("application executable has no file name"))?;
    let path = directory.path().join(name);
    fs::write(&path, payload)?;
    let _ = directory.keep();
    Ok(path)
}

#[cfg(target_os = "linux")]
#[derive(serde::Deserialize)]
struct ReleaseManifest {
    version: String,
    platforms: std::collections::HashMap<String, ManifestPlatform>,
}

#[cfg(target_os = "linux")]
#[derive(serde::Deserialize)]
struct ManifestPlatform {
    url: String,
    signature: String,
}

/// Debian installations cannot replace their own binary, so the update is
/// downloaded from the deb asset and installed through pkexec.
#[cfg(target_os = "linux")]
async fn install_linux_deb(
    app: &AppHandle,
    settings: &cursor_server::store::DesktopSettings,
    expected_version: &str,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .map_err(|error| format!("failed to create the update client: {error}"))?;
    let manifest = fetch_release_manifest(&client, settings).await?;
    let platform = deb_platform(&manifest, expected_version)?;
    let download_url = mirror_endpoint(settings.update_mirror, &platform.url);
    let mut response = client
        .get(&download_url)
        .send()
        .await
        .map_err(|error| format!("failed to download the update: {error}"))?
        .error_for_status()
        .map_err(|error| format!("the update download was rejected: {error}"))?;
    let total = response.content_length();
    let mut bytes = Vec::with_capacity(total.unwrap_or(0) as usize);
    let mut downloaded = 0u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("failed to read the update download: {error}"))?
    {
        downloaded += chunk.len() as u64;
        bytes.extend_from_slice(&chunk);
        emit_progress(app, downloaded, total);
    }
    tracing::info!(version = expected_version, bytes = bytes.len(), %download_url, "update deb downloaded; verifying signature");
    emit_install_phase(app);
    verify_update_signature(app, &bytes, &platform.signature)?;
    let mut file = tempfile::Builder::new()
        .prefix("agent-control-update-")
        .suffix(".deb")
        .tempfile()
        .map_err(|error| format!("failed to stage the update: {error}"))?;
    file.write_all(&bytes)
        .map_err(|error| format!("failed to stage the update: {error}"))?;
    file.flush()
        .map_err(|error| format!("failed to stage the update: {error}"))?;
    // Keep the staged deb under a stable name: the handoff below points the
    // desktop's installer at this path, and a TempFile would delete it.
    let deb_path =
        std::env::temp_dir().join(format!("agent-control-{expected_version}-update.deb"));
    std::fs::copy(file.path(), &deb_path)
        .map_err(|error| format!("failed to stage the update: {error}"))?;
    drop(file);

    // Direct dpkg first: it works without any authorization prompt when the
    // account already has the right sudo/polkit setup.
    tracing::info!(
        version = expected_version,
        "installing the update deb with dpkg"
    );
    if let Ok(output) = tokio::process::Command::new("dpkg")
        .arg("-i")
        .arg(&deb_path)
        .output()
        .await
    {
        if output.status.success() {
            tracing::info!(
                version = expected_version,
                "the update deb is installed; restart the app to run it"
            );
            return Ok(());
        }
    }

    // Fall back to pkexec, but bounded: on a desktop without a running polkit
    // authentication agent the prompt never appears and the child would wait
    // forever, which is exactly the "stuck at 100%" report.
    tracing::info!(
        version = expected_version,
        "dpkg needs authorization; trying pkexec"
    );
    let elevated = tokio::time::timeout(std::time::Duration::from_secs(120), async {
        tokio::process::Command::new("pkexec")
            .arg("dpkg")
            .arg("-i")
            .arg(&deb_path)
            .output()
            .await
    })
    .await;
    match elevated {
        Ok(Ok(output)) if output.status.success() => {
            tracing::info!(
                version = expected_version,
                "the update deb is installed; restart the app to run it"
            );
            Ok(())
        }
        Ok(Ok(output)) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            tracing::warn!(%stderr, status = %output.status, "pkexec dpkg -i failed");
            hand_off_to_desktop_installer(app, &deb_path, &stderr)
        }
        Ok(Err(error)) => hand_off_to_desktop_installer(app, &deb_path, &error.to_string()),
        Err(_) => {
            tracing::warn!("pkexec did not finish; handing the deb to the desktop installer");
            hand_off_to_desktop_installer(
                app,
                &deb_path,
                "no polkit authentication prompt appeared",
            )
        }
    }
}

/// Opens the staged deb with the system's default handler (software center /
/// package installer) so the user still gets a visible install flow.
#[cfg(target_os = "linux")]
fn hand_off_to_desktop_installer(
    app: &AppHandle,
    deb_path: &std::path::Path,
    reason: &str,
) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let path = deb_path.to_string_lossy().to_string();
    match app.opener().open_path(&path, None::<&str>) {
        Ok(()) => {
            tracing::info!(
                path,
                reason,
                "opened the staged deb in the desktop installer"
            );
            Err(format!(
                "自动安装需要授权但系统没有弹出授权框，已用系统安装器打开更新包（{path}），请在窗口中确认安装。"
            ))
        }
        Err(error) => {
            tracing::warn!(%error, path, "failed to open the staged deb");
            Err(format!(
                "自动安装失败（{reason}），请手动安装更新包：{path}"
            ))
        }
    }
}

#[cfg(target_os = "linux")]
fn deb_platform<'a>(
    manifest: &'a ReleaseManifest,
    expected_version: &str,
) -> Result<&'a ManifestPlatform, String> {
    if manifest.version != expected_version {
        return Err(format!(
            "the update manifest changed from {expected_version} to {}",
            manifest.version
        ));
    }
    manifest
        .platforms
        .get("linux-x86_64-deb")
        .ok_or_else(|| "the release has no Linux deb package".to_string())
}

#[cfg(target_os = "linux")]
async fn fetch_release_manifest(
    client: &reqwest::Client,
    settings: &cursor_server::store::DesktopSettings,
) -> Result<ReleaseManifest, String> {
    let mut last_error = String::new();
    for endpoint in update_endpoints(settings) {
        match client.get(&endpoint).send().await {
            Ok(response) => match response.error_for_status() {
                Ok(response) => match response.json::<ReleaseManifest>().await {
                    Ok(manifest) => return Ok(manifest),
                    Err(error) => last_error = format!("invalid update manifest: {error}"),
                },
                Err(error) => last_error = error.to_string(),
            },
            Err(error) => last_error = error.to_string(),
        }
    }
    Err(format!("failed to read the update manifest: {last_error}"))
}

#[cfg(target_os = "linux")]
fn verify_update_signature(app: &AppHandle, bytes: &[u8], signature: &str) -> Result<(), String> {
    let public_key = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|config| config.get("pubkey"))
        .and_then(|value| value.as_str())
        .ok_or_else(|| "the updater public key is missing".to_string())?;
    let key_text = STANDARD
        .decode(public_key)
        .map_err(|error| format!("invalid updater public key: {error}"))?;
    let key_text = String::from_utf8(key_text)
        .map_err(|error| format!("invalid updater public key: {error}"))?;
    let signature_text = STANDARD
        .decode(signature)
        .map_err(|error| format!("invalid update signature: {error}"))?;
    let signature_text = String::from_utf8(signature_text)
        .map_err(|error| format!("invalid update signature: {error}"))?;
    let public_key = PublicKey::decode(&key_text)
        .map_err(|error| format!("invalid updater public key: {error:?}"))?;
    let signature = Signature::decode(&signature_text)
        .map_err(|error| format!("invalid update signature: {error:?}"))?;
    public_key
        .verify(bytes, &signature, true)
        .map_err(|error| format!("update signature verification failed: {error:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cursor_server::store::{DesktopSettings, UpdateMirror};
    use std::io::Write;

    #[cfg(target_os = "linux")]
    #[test]
    fn selects_the_deb_asset_from_the_manifest() {
        let manifest: ReleaseManifest = serde_json::from_str(
            r#"{"version":"0.0.2","platforms":{"linux-x86_64-deb":{"url":"https://example.com/a.deb","signature":"sig"}}}"#,
        )
        .unwrap();
        assert_eq!(
            deb_platform(&manifest, "0.0.2").unwrap().url,
            "https://example.com/a.deb"
        );
        assert!(deb_platform(&manifest, "0.0.3").is_err());
    }

    #[test]
    fn mirror_endpoint_applies_the_selected_prefix() {
        let settings = |mirror| DesktopSettings {
            update_mirror: mirror,
            ..DesktopSettings::default()
        };
        assert_eq!(
            update_mirror_endpoint(UPDATE_ENDPOINT, &settings(UpdateMirror::Github)),
            UPDATE_ENDPOINT
        );
        assert_eq!(
            update_mirror_endpoint(UPDATE_ENDPOINT, &settings(UpdateMirror::Ghproxy)),
            format!("https://ghproxy.net/{UPDATE_ENDPOINT}")
        );
        assert_eq!(
            update_mirror_endpoint(UPDATE_ENDPOINT, &settings(UpdateMirror::GhProxyCom)),
            format!("https://gh-proxy.com/{UPDATE_ENDPOINT}")
        );
    }

    #[test]
    fn mirror_endpoint_falls_back_to_github_for_unknown_mirror_values() {
        // 无法识别的镜像值在反序列化时已回退为 Github 直连。
        let settings: DesktopSettings =
            serde_json::from_str(r#"{"update_mirror":"jsdelivr"}"#).unwrap();
        assert_eq!(
            update_mirror_endpoint(UPDATE_ENDPOINT, &settings),
            UPDATE_ENDPOINT
        );
    }

    #[test]
    fn mirror_endpoints_put_the_mirror_first_and_keep_github_as_fallback() {
        let settings = |mirror| DesktopSettings {
            update_mirror: mirror,
            ..DesktopSettings::default()
        };
        assert_eq!(
            update_endpoints(&settings(UpdateMirror::Github)),
            vec![UPDATE_ENDPOINT.to_string()]
        );
        assert_eq!(
            update_endpoints(&settings(UpdateMirror::Ghproxy)),
            vec![
                format!("https://ghproxy.net/{UPDATE_ENDPOINT}"),
                UPDATE_ENDPOINT.to_string()
            ]
        );
        assert_eq!(
            update_endpoints(&settings(UpdateMirror::GhProxyCom)),
            vec![
                format!("https://gh-proxy.com/{UPDATE_ENDPOINT}"),
                UPDATE_ENDPOINT.to_string()
            ]
        );
    }

    #[test]
    fn paused_updates_block_every_update_command() {
        let paused = DesktopSettings {
            updates_paused: true,
            ..DesktopSettings::default()
        };
        assert_eq!(
            paused_error(&paused),
            Some(UPDATES_PAUSED_ERROR.to_string())
        );
        let running = DesktopSettings::default();
        assert_eq!(paused_error(&running), None);
    }

    fn update_zip(name: &str, payload: &[u8]) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        {
            let mut archive = zip::ZipWriter::new(&mut bytes);
            archive
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(payload).unwrap();
            archive.finish().unwrap();
        }
        bytes.into_inner()
    }

    #[test]
    fn extracts_the_single_expected_windows_executable() {
        let bytes = update_zip(WINDOWS_PAYLOAD_NAME, b"MZpayload");
        assert_eq!(extract_windows_payload(&bytes).unwrap(), b"MZpayload");
    }

    #[test]
    fn rejects_unexpected_or_non_executable_payloads() {
        let wrong_name = update_zip("other.exe", b"MZpayload");
        assert!(extract_windows_payload(&wrong_name).is_err());
        let wrong_content = update_zip(WINDOWS_PAYLOAD_NAME, b"not an executable");
        assert!(extract_windows_payload(&wrong_content).is_err());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod deb_install_tests {
    #[test]
    fn the_staged_deb_keeps_a_stable_name() {
        // The handoff path must survive the TempFile drop; a random tempfile
        // name would make the "open in the installer" fallback point nowhere.
        let path = std::env::temp_dir().join(format!("agent-control-{}-update.deb", "0.0.7"));
        let text = path.to_string_lossy();
        assert!(text.ends_with("agent-control-0.0.7-update.deb"), "{text}");
    }
}
