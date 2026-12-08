//! Desktop tray icon: open/quit menu plus a live relay-status line.

use std::sync::atomic::Ordering;

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Manager, Wry};

use crate::messages::RelayStatusKind;
use crate::state::AppState;

/// Managed once the tray exists; close-to-tray is only safe while it does.
pub struct Tray {
    icon: TrayIcon,
    status: MenuItem<Wry>,
}

pub fn init(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Nafaq", true, None::<&str>)?;
    let status = MenuItem::with_id(app, "status", "Relay: Starting…", false, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Nafaq", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &status, &separator, &quit])?;

    let builder = TrayIconBuilder::with_id("main")
        .tooltip("Nafaq")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main_window(app),
            "quit" => quit_app(app),
            _ => {}
        });

    #[cfg(target_os = "macos")]
    let builder = builder.icon_templated(Image::from_bytes(include_bytes!(
        "../icons/tray-template.png"
    ))?);

    #[cfg(not(target_os = "macos"))]
    let builder = {
        use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
        builder
            .icon(Image::from_bytes(include_bytes!("../icons/32x32.png"))?)
            .show_menu_on_left_click(false)
            .on_tray_icon_event(|tray, event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    show_main_window(tray.app_handle());
                }
            })
    };

    let icon = builder.build(app)?;
    app.manage(Tray { icon, status });
    Ok(())
}

pub fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn quit_app(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        state.quitting.store(true, Ordering::Release);
    }
    app.exit(0);
}

pub fn update_status(app: &AppHandle, status: &RelayStatusKind, relay_url: &str) {
    let Some(tray) = app.try_state::<Tray>() else {
        return;
    };
    let label = status_label(status, relay_url);
    if let Err(e) = tray.status.set_text(&label) {
        tracing::debug!("tray status update failed: {e}");
    }
    let _ = tray.icon.set_tooltip(Some(format!("Nafaq — {label}")));
}

fn status_label(status: &RelayStatusKind, relay_url: &str) -> String {
    let host = relay_url
        .split("://")
        .last()
        .and_then(|rest| rest.split(['/', ':']).next())
        .unwrap_or_default();
    match status {
        RelayStatusKind::Starting => "Relay: Starting…".into(),
        RelayStatusKind::Connecting => "Relay: Connecting…".into(),
        RelayStatusKind::Online if host.is_empty() => "Relay: Online".into(),
        RelayStatusKind::Online => format!("Relay: Online · {host}"),
        RelayStatusKind::Degraded => "Relay: Degraded".into(),
        RelayStatusKind::Offline => "Relay: Offline".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_label_shows_relay_host_when_online() {
        assert_eq!(
            status_label(&RelayStatusKind::Online, "https://iroh-relay.sanad.ink./"),
            "Relay: Online · iroh-relay.sanad.ink."
        );
        assert_eq!(
            status_label(&RelayStatusKind::Online, "https://relay.example:8443/x"),
            "Relay: Online · relay.example"
        );
        assert_eq!(status_label(&RelayStatusKind::Online, ""), "Relay: Online");
        assert_eq!(
            status_label(&RelayStatusKind::Connecting, "https://a"),
            "Relay: Connecting…"
        );
        assert_eq!(
            status_label(&RelayStatusKind::Offline, "https://a"),
            "Relay: Offline"
        );
    }
}
