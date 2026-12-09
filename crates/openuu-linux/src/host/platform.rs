//! Host display server detection (`X11` vs `Wayland GNOME Extension` vs `Wayland Portal`),
//! permission diagnostics, and shared window/frame types.

use std::path::PathBuf;
use std::process::Command;

use serde::{Deserialize, Serialize};

pub const GNOME_EXTENSION_UUID: &str = "openuu-bridge@openuu.org";
pub const GNOME_BRIDGE_DBUS_NAME: &str = "org.openuu.GnomeBridge";
pub const GNOME_BRIDGE_DBUS_PATH: &str = "/org/openuu/GnomeBridge";
pub const GNOME_BRIDGE_DBUS_IFACE: &str = "org.openuu.GnomeBridge";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostBackendKind {
    X11,
    WaylandGnomeExtension,
    WaylandPortalStandard,
}

#[derive(Debug, Clone)]
pub struct HostWindowSnapshot {
    pub window_id: u32,
    pub parent_window_id: u32,
    pub kind: i32, // 0 = MAIN, 1 = POPUP, 2 = MENU
    pub pid: u32,
    pub wm_class: String,
    pub gtk_app_id: String,
    pub title: String,
    /// Visible logical content bounds in root screen coordinates (excluding CSD shadow extents).
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// Client-side decoration shadow extents `(left, right, top, bottom)` in pixels.
    pub frame_extents: (i32, i32, i32, i32),
    pub is_minimized: bool,
    pub is_fullscreen: bool,
    pub is_maximized: bool,
    pub z_order: u32,
}

#[derive(Debug, Clone)]
pub struct CapturedBgrxFrame {
    pub width: u32,
    pub height: u32,
    pub bgrx: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostEnvironmentStatus {
    pub session_type: String,
    pub desktop_env: String,
    pub backend_kind: HostBackendKind,
    pub has_screen_capture: bool,
    pub has_input_injection: bool,
    pub supports_single_window: bool,
    pub is_gnome_wayland: bool,
    pub gnome_extension_installed: bool,
    pub gnome_extension_active: bool,
}

pub fn detect_host_environment() -> HostEnvironmentStatus {
    let xdg_session = std::env::var("XDG_SESSION_TYPE")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let wayland_display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let x11_display = std::env::var("DISPLAY").unwrap_or_default();
    let desktop_env = std::env::var("XDG_CURRENT_DESKTOP")
        .or_else(|_| std::env::var("DESKTOP_SESSION"))
        .unwrap_or_default();

    let is_wayland = xdg_session == "wayland" || (!wayland_display.is_empty() && xdg_session != "x11");
    let is_gnome = desktop_env.to_ascii_lowercase().contains("gnome")
        || desktop_env.to_ascii_lowercase().contains("ubuntu");

    if !is_wayland && !x11_display.is_empty() {
        return HostEnvironmentStatus {
            session_type: "x11".to_string(),
            desktop_env,
            backend_kind: HostBackendKind::X11,
            has_screen_capture: true,
            has_input_injection: true,
            supports_single_window: true,
            is_gnome_wayland: false,
            gnome_extension_installed: false,
            gnome_extension_active: false,
        };
    }

    if is_wayland {
        let ext_installed = gnome_extension_install_dir().join("extension.js").is_file();
        let ext_active = is_gnome && probe_gnome_bridge_dbus_alive();
        let backend_kind = if ext_active {
            HostBackendKind::WaylandGnomeExtension
        } else {
            HostBackendKind::WaylandPortalStandard
        };
        return HostEnvironmentStatus {
            session_type: "wayland".to_string(),
            desktop_env,
            backend_kind,
            has_screen_capture: true,
            has_input_injection: true,
            supports_single_window: ext_active,
            is_gnome_wayland: is_gnome,
            gnome_extension_installed: ext_installed,
            gnome_extension_active: ext_active,
        };
    }

    // Fallback (e.g. headless CLI before Xvfb DISPLAY is set)
    HostEnvironmentStatus {
        session_type: "headless".to_string(),
        desktop_env,
        backend_kind: HostBackendKind::X11,
        has_screen_capture: false,
        has_input_injection: false,
        supports_single_window: false,
        is_gnome_wayland: false,
        gnome_extension_installed: false,
        gnome_extension_active: false,
    }
}

pub fn gnome_extension_install_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("gnome-shell/extensions")
        .join(GNOME_EXTENSION_UUID)
}

pub fn probe_gnome_bridge_dbus_alive() -> bool {
    let Ok(out) = Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            GNOME_BRIDGE_DBUS_NAME,
            "--object-path",
            GNOME_BRIDGE_DBUS_PATH,
            "--method",
            "org.openuu.GnomeBridge.Ping",
        ])
        .output()
    else {
        return false;
    };
    out.status.success()
}

/// Installs the bundled `openuu-bridge@openuu.org` GNOME Shell Extension into
/// `~/.local/share/gnome-shell/extensions/` and enables it via `gnome-extensions`.
pub fn install_and_enable_gnome_extension() -> Result<String, String> {
    let dst = gnome_extension_install_dir();
    std::fs::create_dir_all(&dst).map_err(|e| format!("mkdir failed: {e}"))?;

    let metadata_json = include_str!("../../../../apps/linux/gnome-extension/metadata.json");
    let extension_js = include_str!("../../../../apps/linux/gnome-extension/extension.js");

    std::fs::write(dst.join("metadata.json"), metadata_json)
        .map_err(|e| format!("write metadata.json failed: {e}"))?;
    std::fs::write(dst.join("extension.js"), extension_js)
        .map_err(|e| format!("write extension.js failed: {e}"))?;

    let _ = Command::new("gnome-extensions")
        .args(["enable", GNOME_EXTENSION_UUID])
        .status();

    if probe_gnome_bridge_dbus_alive() {
        Ok("enabled_live".to_string())
    } else {
        Ok("installed_relogin_required".to_string())
    }
}
