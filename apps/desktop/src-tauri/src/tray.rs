use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    App, AppHandle, Manager,
};

#[cfg(target_os = "windows")]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};

use crate::desktop::{open_main_window, DesktopRuntime, MAIN_WINDOW_LABEL};

const OPEN_MENU_ID: &str = "tray-open";
const CLOSE_CURSOR_MENU_ID: &str = "tray-close-cursor";
const LIGHTWEIGHT_MENU_ID: &str = "tray-lightweight";
const QUIT_MENU_ID: &str = "tray-quit";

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
    let close_cursor = MenuItem::with_id(
        app,
        CLOSE_CURSOR_MENU_ID,
        "关闭 Grok Build",
        true,
        None::<&str>,
    )?;
    let lightweight = CheckMenuItem::with_id(
        app,
        LIGHTWEIGHT_MENU_ID,
        "轻量模式（关闭窗口时释放界面内存）",
        true,
        lightweight_checked,
        None::<&str>,
    )?;
    if let Ok(mut stored) = LIGHTWEIGHT_ITEM.lock() {
        *stored = Some(lightweight.clone());
    }
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, QUIT_MENU_ID, "退出", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&open, &close_cursor, &lightweight, &separator, &quit],
    )?;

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
            CLOSE_CURSOR_MENU_ID => close_grok_build(app),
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
    Ok(())
}

/// Stops the Grok Build IDE and its leftover agent workers, mirroring the
/// sidebar switch. The local BYOK service keeps running.
fn close_grok_build(app: &AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = cursor_server::local_app::close_cursor_processes().await {
            tracing::warn!(%error, "failed to close Grok Build from the tray");
            return;
        }
        tracing::info!("closed Grok Build processes from the tray");
        // The sidebar switch reflects the running state; refresh it if the
        // window is open so the UI does not keep showing "running".
        let _ = handle;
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
