//! Standard Wayland `xdg-desktop-portal` (`RemoteDesktop` + `ScreenCast`) backend.
//! Provides:
//! - One-time user authorization persisted via `RestoreToken` (`PersistMode::ExplicitlyRevoked`)
//! - PipeWire monitor/window stream (`OwnedFd` + `pipe_wire_node_id` + logical dimensions)
//! - Compositor-native input injection (`NotifyPointerMotionAbsolute`, `NotifyPointerButton`,
//!   `NotifyPointerAxis`, `NotifyKeyboardKeycode`, and Unicode `NotifyKeyboardKeysym` for IME!)
//! Works across GNOME Wayland, KDE Plasma Wayland, Hyprland, and Sway.

use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::thread;

use ashpd::desktop::remote_desktop::{DeviceType, KeyState, RemoteDesktop};
use ashpd::desktop::screencast::{CursorMode, Screencast, SourceType};
use ashpd::desktop::PersistMode;
use async_channel::{Receiver, Sender};

use crate::keycode::{cg_keycode_to_evdev, normalize_host_modifiers_for_linux};
use crate::models::app_config_dir;

// Linux input-event-codes.h mouse button constants
const BTN_LEFT: i32 = 0x110;
const BTN_RIGHT: i32 = 0x111;
const BTN_MIDDLE: i32 = 0x112;

const KEY_LEFTSHIFT: i32 = 42;
const KEY_LEFTCTRL: i32 = 29;
const KEY_LEFTALT: i32 = 56;
const KEY_LEFTMETA: i32 = 125;

#[derive(Debug, Clone)]
pub enum PortalInputCmd {
    Mouse {
        abs_x: f64,
        abs_y: f64,
        event_type: i32, // 0=Move, 1=Down, 2=Up, 3=Drag
        button: u32,     // 0=Left, 1=Right, 2=Middle
    },
    Scroll {
        abs_x: f64,
        abs_y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    Key {
        cg_keycode: u32,
        is_down: bool,
        wire_modifiers: u32,
    },
    TextCommit {
        text: String,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct PortalStreamGrant {
    pub pipewire_node_id: u32,
    pub pipewire_raw_fd: RawFd,
    pub logical_width: u32,
    pub logical_height: u32,
}

pub struct WaylandPortalHandle {
    grant: PortalStreamGrant,
    _pw_fd_owner: OwnedFd,
    cmd_tx: Sender<PortalInputCmd>,
}

impl WaylandPortalHandle {
    /// Opens (or restores silently via saved `RestoreToken`) a combined Wayland `RemoteDesktop` +
    /// `ScreenCast` Portal session.
    pub fn start_fullscreen_session() -> Result<Self, String> {
        let (grant_tx, grant_rx) = async_channel::bounded::<Result<(PortalStreamGrant, OwnedFd), String>>(1);
        let (cmd_tx, cmd_rx) = async_channel::bounded::<PortalInputCmd>(256);

        thread::Builder::new()
            .name("openuu-wl-portal".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("portal tokio rt");
                rt.block_on(portal_session_task(grant_tx, cmd_rx));
            })
            .map_err(|e| format!("failed to spawn portal thread: {e}"))?;

        let (grant, pw_fd_owner) = grant_rx
            .recv_blocking()
            .map_err(|_| "Wayland Portal worker exited unexpectedly".to_string())??;

        Ok(Self {
            grant,
            _pw_fd_owner: pw_fd_owner,
            cmd_tx,
        })
    }

    pub fn grant(&self) -> &PortalStreamGrant {
        &self.grant
    }

    pub fn send_input(&self, cmd: PortalInputCmd) {
        let _ = self.cmd_tx.try_send(cmd);
    }
}

impl Drop for WaylandPortalHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.try_send(PortalInputCmd::Shutdown);
    }
}

fn token_file_path() -> PathBuf {
    app_config_dir().join("wayland_portal_token.txt")
}

fn load_restore_token() -> Option<String> {
    std::fs::read_to_string(token_file_path())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn save_restore_token(token: &str) {
    if !token.trim().is_empty() {
        let _ = std::fs::write(token_file_path(), token.trim());
    }
}

async fn portal_session_task(
    grant_tx: Sender<Result<(PortalStreamGrant, OwnedFd), String>>,
    cmd_rx: Receiver<PortalInputCmd>,
) {
    let setup = async {
        let rd = RemoteDesktop::new()
            .await
            .map_err(|e| format!("RemoteDesktop portal unavailable: {e}"))?;
        let sc = Screencast::new()
            .await
            .map_err(|e| format!("ScreenCast portal unavailable: {e}"))?;
        let session = rd
            .create_session()
            .await
            .map_err(|e| format!("Portal create_session failed: {e}"))?;

        let saved_token = load_restore_token();

        rd.select_devices(
            &session,
            DeviceType::Keyboard | DeviceType::Pointer,
            saved_token.as_deref(),
            PersistMode::ExplicitlyRevoked,
        )
        .await
        .map_err(|e| format!("Portal select_devices failed: {e}"))?
        .response()
        .map_err(|e| format!("Portal select_devices response error: {e}"))?;

        sc.select_sources(
            &session,
            CursorMode::Embedded,
            SourceType::Monitor | SourceType::Virtual,
            false,
            saved_token.as_deref(),
            PersistMode::ExplicitlyRevoked,
        )
        .await
        .map_err(|e| format!("Portal select_sources failed: {e}"))?
        .response()
        .map_err(|e| format!("Portal select_sources response error: {e}"))?;

        let started = rd
            .start(&session, None)
            .await
            .map_err(|e| format!("Portal start failed: {e}"))?
            .response()
            .map_err(|e| format!("Portal authorization denied or cancelled: {e}"))?;

        if let Some(tok) = started.restore_token() {
            save_restore_token(tok);
        }

        let streams = started
            .streams()
            .ok_or_else(|| "Portal returned no PipeWire streams".to_string())?;
        let primary = streams
            .first()
            .ok_or_else(|| "Portal streams list is empty".to_string())?;

        let node_id = primary.pipe_wire_node_id();
        let (lw, lh) = primary
            .size()
            .map(|(w, h)| (w.max(320) as u32, h.max(240) as u32))
            .unwrap_or((1920, 1080));

        let pw_fd = sc
            .open_pipe_wire_remote(&session)
            .await
            .map_err(|e| format!("open_pipe_wire_remote failed: {e}"))?;

        // Duplicate fd so caller owns one handle while GStreamer `pipewiresrc` borrows raw fd safely
        let dup_raw = unsafe { libc::dup(pw_fd.as_raw_fd()) };
        if dup_raw < 0 {
            return Err("dup(pipewire_fd) failed".to_string());
        }
        let owned_for_caller = unsafe { OwnedFd::from_raw_fd_checked(dup_raw) }?;

        let grant = PortalStreamGrant {
            pipewire_node_id: node_id,
            pipewire_raw_fd: owned_for_caller.as_raw_fd(),
            logical_width: lw,
            logical_height: lh,
        };
        Ok::<_, String>((rd, session, node_id, grant, owned_for_caller))
    }
    .await;

    let (rd, session, stream_node_id, grant, owned_fd) = match setup {
        Ok(tuple) => tuple,
        Err(err) => {
            let _ = grant_tx.send(Err(err)).await;
            return;
        }
    };

    let _ = grant_tx.send(Ok((grant, owned_fd))).await;

    while let Ok(cmd) = cmd_rx.recv().await {
        match cmd {
            PortalInputCmd::Shutdown => break,
            PortalInputCmd::Mouse {
                abs_x,
                abs_y,
                event_type,
                button,
            } => {
                let _ = rd
                    .notify_pointer_motion_absolute(&session, stream_node_id, abs_x, abs_y)
                    .await;
                let ev_btn = match button {
                    1 => BTN_RIGHT,
                    2 => BTN_MIDDLE,
                    _ => BTN_LEFT,
                };
                if event_type == 1 {
                    let _ = rd
                        .notify_pointer_button(&session, ev_btn, KeyState::Pressed)
                        .await;
                } else if event_type == 2 {
                    let _ = rd
                        .notify_pointer_button(&session, ev_btn, KeyState::Released)
                        .await;
                }
            }
            PortalInputCmd::Scroll {
                abs_x,
                abs_y,
                delta_x,
                delta_y,
            } => {
                let _ = rd
                    .notify_pointer_motion_absolute(&session, stream_node_id, abs_x, abs_y)
                    .await;
                // Portal axis expects pointer-space delta (invert wire sign back to GDK/Wayland scroll vector)
                let _ = rd
                    .notify_pointer_axis(&session, -delta_x / 3.0, -delta_y / 3.0, true)
                    .await;
            }
            PortalInputCmd::Key {
                cg_keycode,
                is_down,
                wire_modifiers,
            } => {
                let Some(evdev) = cg_keycode_to_evdev(cg_keycode) else {
                    continue;
                };
                let (shift, ctrl, alt, meta) =
                    normalize_host_modifiers_for_linux(cg_keycode, wire_modifiers);
                let is_mod_self = matches!(
                    evdev as i32,
                    KEY_LEFTSHIFT | 54 | KEY_LEFTCTRL | 97 | KEY_LEFTALT | 100 | KEY_LEFTMETA | 126
                );

                if is_down && !is_mod_self {
                    if ctrl {
                        let _ = rd
                            .notify_keyboard_keycode(&session, KEY_LEFTCTRL, KeyState::Pressed)
                            .await;
                    }
                    if shift {
                        let _ = rd
                            .notify_keyboard_keycode(&session, KEY_LEFTSHIFT, KeyState::Pressed)
                            .await;
                    }
                    if alt {
                        let _ = rd
                            .notify_keyboard_keycode(&session, KEY_LEFTALT, KeyState::Pressed)
                            .await;
                    }
                    if meta {
                        let _ = rd
                            .notify_keyboard_keycode(&session, KEY_LEFTMETA, KeyState::Pressed)
                            .await;
                    }
                }

                let state = if is_down {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                };
                let _ = rd
                    .notify_keyboard_keycode(&session, evdev as i32, state)
                    .await;

                if !is_down && !is_mod_self {
                    if meta {
                        let _ = rd
                            .notify_keyboard_keycode(&session, KEY_LEFTMETA, KeyState::Released)
                            .await;
                    }
                    if alt {
                        let _ = rd
                            .notify_keyboard_keycode(&session, KEY_LEFTALT, KeyState::Released)
                            .await;
                    }
                    if shift {
                        let _ = rd
                            .notify_keyboard_keycode(&session, KEY_LEFTSHIFT, KeyState::Released)
                            .await;
                    }
                    if ctrl {
                        let _ = rd
                            .notify_keyboard_keycode(&session, KEY_LEFTCTRL, KeyState::Released)
                            .await;
                    }
                }
            }
            PortalInputCmd::TextCommit { text } => {
                for ch in text.chars() {
                    let keysym = unicode_to_xkb_keysym(ch);
                    let _ = rd
                        .notify_keyboard_keysym(&session, keysym, KeyState::Pressed)
                        .await;
                    let _ = rd
                        .notify_keyboard_keysym(&session, keysym, KeyState::Released)
                        .await;
                }
            }
        }
    }

    let _ = session.close().await;
}

trait OwnedFdExt {
    unsafe fn from_raw_fd_checked(fd: RawFd) -> Result<OwnedFd, String>;
}

impl OwnedFdExt for OwnedFd {
    unsafe fn from_raw_fd_checked(fd: RawFd) -> Result<OwnedFd, String> {
        use std::os::fd::FromRawFd;
        if fd < 0 {
            Err("invalid negative fd".to_string())
        } else {
            Ok(OwnedFd::from_raw_fd(fd))
        }
    }
}

pub fn unicode_to_xkb_keysym(ch: char) -> i32 {
    let cp = ch as u32;
    if cp == '\n' as u32 || cp == '\r' as u32 {
        0xff0d // XK_Return
    } else if cp == '\t' as u32 {
        0xff09 // XK_Tab
    } else if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
        cp as i32
    } else {
        (0x0100_0000 | cp) as i32
    }
}
