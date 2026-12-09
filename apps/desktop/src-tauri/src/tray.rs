use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    App, AppHandle, Manager,
};

#[cfg(target_os = "windows")]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};

use crate::desktop::{open_main_window, DesktopRuntime, MAIN_WINDOW_LABEL};

const OPEN_MENU_ID: &str = "tray-open";
const GROK_BUILD_MENU_ID: &str = "tray-grok-build";
const LIGHTWEIGHT_MENU_ID: &str = "tray-lightweight";
const QUIT_MENU_ID: &str = "tray-quit";

static GROK_BUILD_ITEM: std::sync::Mutex<Option<CheckMenuItem<tauri::Wry>>> =
    std::sync::Mutex::new(None);
static LIGHTWEIGHT_ITEM: std::sync::Mutex<Option<CheckMenuItem<tauri::Wry>>> =
    std::sync::Mutex::new(None);

pub fn create(app: &mut App) -> tauri::Result<()> {
    let lightweight_checked = app
        .try_state::<DesktopRuntime>()
        .map(|runtime| {
            runtime
                .lightweight
                .load(std::sync::atomic::Ordering::Relaxed)
        })
        .unwrap_or(false);
    let open = MenuItem::with_id(app, OPEN_MENU_ID, "打开 Agent Control", true, None::<&str>)?;
    let grok_build = CheckMenuItem::with_id(
        app,
        GROK_BUILD_MENU_ID,
        "Grok Build",
        true,
        false,
        None::<&str>,
    )?;
    let lightweight = CheckMenuItem::with_id(
        app,
        LIGHTWEIGHT_MENU_ID,
        "轻量模式",
        true,
        lightweight_checked,
        None::<&str>,
    )?;
    if let Ok(mut stored) = GROK_BUILD_ITEM.lock() {
        *stored = Some(grok_build.clone());
    }
    if let Ok(mut stored) = LIGHTWEIGHT_ITEM.lock() {
        *stored = Some(lightweight.clone());
    }
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, QUIT_MENU_ID, "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &grok_build, &lightweight, &separator, &quit])?;

    #[cfg(target_os = "macos")]
    let icon = tauri::include_image!("./icons/tray-macos.png");
    #[cfg(not(target_os = "macos"))]
    let icon = tauri::include_image!("./icons/32x32.png");

    TrayIconBuilder::with_id("main")
        .icon(icon)
        .icon_as_template(cfg!(target_os = "macos"))
        .tooltip("Agent Control")
        .menu(&menu)
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| match event.id().as_ref() {
            OPEN_MENU_ID => {
                let _ = open_main_window(app, "tray-menu");
            }
            GROK_BUILD_MENU_ID => toggle_grok_build(app),
            LIGHTWEIGHT_MENU_ID => toggle_lightweight(app),
            QUIT_MENU_ID => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            #[cfg(target_os = "windows")]
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = open_main_window(tray.app_handle(), "tray-click");
            }

            #[cfg(not(target_os = "windows"))]
            let _ = (tray, event);
        })
        .build(app)?;
    spawn_status_refresh(app.handle().clone());
    Ok(())
}

fn api_base(app: &AppHandle) -> Option<String> {
    let runtime = app.try_state::<DesktopRuntime>()?;
    Some(format!(
        "http://{}/__byok-api__/api/harness/cursor",
        runtime.server_addr
    ))
}

/// The service is loopback-only and must not follow system proxy settings.
fn local_client() -> Option<reqwest::Client> {
    reqwest::Client::builder().no_proxy().build().ok()
}

fn set_grok_build_checked(checked: bool) {
    if let Some(item) = GROK_BUILD_ITEM.lock().ok().and_then(|item| item.clone()) {
        let _ = item.set_checked(checked);
    }
}

/// Mirrors the sidebar switch: turning it on launches Grok Build against the
/// local backend, turning it off ends every Grok Build process. The action is
/// decided from the live process state, not the check mark, which the menu can
/// hold stale for up to one poll interval.
fn toggle_grok_build(app: &AppHandle) {
    let Some(base) = api_base(app) else {
        return;
    };
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(client) = local_client() else {
            return;
        };
        let running = read_running(&client, &base).await.unwrap_or(false);
        let action = if running { "kill" } else { "restart" };
        match client.post(format!("{base}/{action}")).send().await {
            Ok(response) if response.status().is_success() => {
                tracing::info!(action, "tray switched Grok Build");
            }
            Ok(response) => {
                tracing::warn!(action, status = %response.status(), "tray switch failed");
            }
            Err(error) => tracing::warn!(%error, action, "tray switch failed"),
        }
        refresh_grok_build_state(&handle).await;
    });
}

async fn read_running(client: &reqwest::Client, base: &str) -> Option<bool> {
    let response = client.get(format!("{base}/status")).send().await.ok()?;
    let status: serde_json::Value = response.json().await.ok()?;
    status
        .get("cursor_processes_running")
        .and_then(serde_json::Value::as_bool)
}

async fn refresh_grok_build_state(app: &AppHandle) {
    let Some(base) = api_base(app) else {
        return;
    };
    let Some(client) = local_client() else {
        return;
    };
    match read_running(&client, &base).await {
        Some(running) => set_grok_build_checked(running),
        None => tracing::debug!("tray could not read the harness status"),
    }
}

/// Keeps the Grok Build switch aligned with the sidebar and external closes.
fn spawn_status_refresh(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            ticker.tick().await;
            refresh_grok_build_state(&app).await;
        }
    });
}

fn toggle_lightweight(app: &AppHandle) {
    let Some(runtime) = app.try_state::<DesktopRuntime>() else {
        return;
    };
    let previous = runtime
        .lightweight
        .fetch_xor(true, std::sync::atomic::Ordering::AcqRel);
    let enabled = !previous;
    // Persist so the next launch starts in the same mode.
    if let Some(handle) = app.try_state::<crate::update::UpdateSettingsHandle>() {
        let store = handle.0.clone();
        tauri::async_runtime::spawn(async move {
            match store.desktop_settings().await {
                Ok(mut settings) => {
                    settings.lightweight_close = enabled;
                    if let Err(error) = store.set_desktop_settings(settings).await {
                        tracing::warn!(%error, "failed to persist the lightweight mode");
                    }
                }
                Err(error) => tracing::warn!(%error, "failed to read desktop settings"),
            }
        });
    }
    tracing::info!(enabled, "lightweight mode toggled");
    if let Some(item) = LIGHTWEIGHT_ITEM.lock().ok().and_then(|item| item.clone()) {
        let _ = item.set_checked(enabled);
    }
    // Turning lightweight mode on while the window is already hidden frees the
    // webview immediately instead of waiting for the next close.
    if enabled {
        if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
            if !window.is_visible().unwrap_or(false) {
                let _ = window.destroy();
            }
        }
    }
}
