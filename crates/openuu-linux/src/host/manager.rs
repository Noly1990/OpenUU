//! Unified Linux Host Coordinator orchestrating `CoreBridge` incoming Host events,
//! `.desktop` & live window catalog (`ListAppsReq`), X11 / Wayland Portal / GNOME Wayland
//! full-screen & multi-window streaming, popup topology updates, remote resize, Snug
//! `MobileViewportCoordinator`, `HostAudioStreamer`, clipboard sync, and file drop reception.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::bridge::{BridgeEvent, CoreBridge};
use crate::host::desktop_catalog::{
    is_zoomable_app_identifier, process_comm_name, resolve_icon_png_b64, DesktopAppCatalog,
};
use crate::host::mobile_viewport::{MobileViewportCoordinator, MobileViewportSpec};
use crate::host::platform::{detect_host_environment, HostBackendKind, HostWindowSnapshot};
use crate::host::wayland_gnome::{GnomeWindowStreamHandle, WaylandGnomeBridge};
use crate::host::wayland_portal::{PortalInputCmd, WaylandPortalHandle};
use crate::host::x11_backend::X11HostBackend;
use crate::i18n::{is_chinese, tr};
use crate::media::audio_streamer::HostAudioStreamer;
use crate::media::video_encoder::{
    compute_stream_params, BgraVideoEncoder, EncodedFrameCallback, PipeWireVideoEncoder,
};
use crate::models::{
    ClientStreamQualityConfig, ControlEvent, LinuxPrefs, RemoteAppSummary, RemoteAppWindowBrief,
    StreamNetworkTier, WindowTopologyItem, FULL_DESKTOP_BUNDLE_ID, FULL_DESKTOP_WINDOW_ID,
};
use crate::ui::main_window::HostUiController;

struct X11StreamSlot {
    encoder: BgraVideoEncoder,
    last_w: u32,
    last_h: u32,
    force_kf: bool,
}

struct HostActiveSession {
    is_full_desktop: bool,
    shared_app_ids: HashSet<String>,
    shared_pids: HashSet<u32>,
    target_window_ids: HashSet<u32>,
    last_topology: Vec<WindowTopologyItem>,
    last_snapshots: HashMap<u32, HostWindowSnapshot>,
    network_tier: StreamNetworkTier,
    is_physical_lan: bool,
    rtt_ms: u32,
    congestion_level: u32,
    last_congestion_at: Option<Instant>,
    quality: ClientStreamQualityConfig,
    wayland_portal: Option<WaylandPortalHandle>,
    wayland_fs_encoder: Option<PipeWireVideoEncoder>,
    gnome_streams: HashMap<u32, GnomeWindowStreamHandle>,
}

impl Default for HostActiveSession {
    fn default() -> Self {
        Self {
            is_full_desktop: false,
            shared_app_ids: HashSet::new(),
            shared_pids: HashSet::new(),
            target_window_ids: HashSet::new(),
            last_topology: Vec::new(),
            last_snapshots: HashMap::new(),
            network_tier: StreamNetworkTier::Lan,
            is_physical_lan: false,
            rtt_ms: 0,
            congestion_level: 0,
            last_congestion_at: None,
            quality: ClientStreamQualityConfig::default(),
            wayland_portal: None,
            wayland_fs_encoder: None,
            gnome_streams: HashMap::new(),
        }
    }
}

impl HostActiveSession {
    fn clear_streams(&mut self) {
        self.is_full_desktop = false;
        self.is_physical_lan = false;
        self.shared_app_ids.clear();
        self.shared_pids.clear();
        self.target_window_ids.clear();
        self.last_topology.clear();
        self.gnome_streams.clear();
        self.wayland_fs_encoder = None;
    }

    fn has_active_streams(&self) -> bool {
        self.is_full_desktop
            || !self.shared_app_ids.is_empty()
            || !self.target_window_ids.is_empty()
    }
}

pub struct HostSessionCoordinator {
    bridge: Arc<CoreBridge>,
    catalog: Mutex<DesktopAppCatalog>,
    mobile_vp: MobileViewportCoordinator,
    audio_streamer: HostAudioStreamer,
    session: Arc<Mutex<HostActiveSession>>,
    x11_backend: Mutex<Option<Arc<X11HostBackend>>>,
    gnome_bridge: Mutex<Option<Arc<WaylandGnomeBridge>>>,
    bind_port_pref: u16,
    bound_port: AtomicU32,
    active_pin: Mutex<String>,
    running: AtomicBool,
    target_fps: AtomicU32,
    dynamic_res: AtomicBool,
    closed: AtomicBool,
}

impl HostSessionCoordinator {
    pub fn start_new(bridge: Arc<CoreBridge>, prefs: &LinuxPrefs) -> Arc<Self> {
        let br_audio = bridge.clone();
        let audio_streamer = HostAudioStreamer::new(Arc::new(
            move |codec, flags, ch, sr, ts, data| {
                let _ = br_audio.send_audio_frame(codec, flags, ch, sr, ts, data);
            },
        ));

        let x11_opt = if detect_host_environment().backend_kind == HostBackendKind::X11 {
            X11HostBackend::connect().ok().map(Arc::new)
        } else {
            None
        };
        let gnome_opt =
            if detect_host_environment().backend_kind == HostBackendKind::WaylandGnomeExtension {
                WaylandGnomeBridge::connect().ok().map(Arc::new)
            } else {
                None
            };

        let coord = Arc::new(Self {
            bridge: bridge.clone(),
            catalog: Mutex::new(DesktopAppCatalog::scan()),
            mobile_vp: MobileViewportCoordinator::new(),
            audio_streamer,
            session: Arc::new(Mutex::new(HostActiveSession::default())),
            x11_backend: Mutex::new(x11_opt),
            gnome_bridge: Mutex::new(gnome_opt),
            bind_port_pref: prefs.host_port,
            bound_port: AtomicU32::new(0),
            active_pin: Mutex::new(prefs.host_pin.clone()),
            running: AtomicBool::new(false),
            target_fps: AtomicU32::new(prefs.target_fps.clamp(20, 60)),
            dynamic_res: AtomicBool::new(prefs.dynamic_resolution),
            closed: AtomicBool::new(false),
        });

        if prefs.host_enabled {
            let _ = coord.set_enabled(true);
        }

        let c_events = coord.clone();
        thread::Builder::new()
            .name("openuu-host-events".to_string())
            .spawn(move || c_events.event_loop())
            .expect("spawn host event loop");

        let c_capture = coord.clone();
        thread::Builder::new()
            .name("openuu-host-capture".to_string())
            .spawn(move || c_capture.x11_and_topology_worker_loop())
            .expect("spawn host capture loop");

        coord
    }

    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let _ = self.set_enabled(false);
    }

    fn ensure_x11(&self) -> Option<Arc<X11HostBackend>> {
        let mut g = self.x11_backend.lock().ok()?;
        if g.is_none() && std::env::var("DISPLAY").map(|s| !s.is_empty()).unwrap_or(false) {
            *g = X11HostBackend::connect().ok().map(Arc::new);
        }
        g.clone()
    }

    fn ensure_gnome(&self) -> Option<Arc<WaylandGnomeBridge>> {
        let mut g = self.gnome_bridge.lock().ok()?;
        if g.is_none() {
            *g = WaylandGnomeBridge::connect().ok().map(Arc::new);
        }
        g.clone()
    }

    fn sync_diag_state(&self) {
        let env = detect_host_environment();
        let active_cnt = self
            .session
            .lock()
            .map(|s| {
                if s.is_full_desktop {
                    1
                } else {
                    s.last_topology.len() as u32
                }
            })
            .unwrap_or(0);
        self.bridge.update_host_diag_state(
            active_cnt,
            self.target_fps.load(Ordering::Relaxed),
            self.dynamic_res.load(Ordering::Relaxed),
            env.has_screen_capture,
            env.has_input_injection,
        );
    }

    fn event_loop(self: Arc<Self>) {
        let rx = self.bridge.receiver();
        while !self.closed.load(Ordering::Relaxed) {
            let Ok(evt) = rx.recv_blocking() else {
                break;
            };
            match evt {
                BridgeEvent::Status(msg) => {
                    let lc = msg.to_ascii_lowercase();
                    if lc.contains("disconnected") || lc.contains("client disconnected") {
                        self.on_client_disconnected();
                    }
                }
                BridgeEvent::Control(ctrl) => self.handle_control_event(ctrl),
                _ => {}
            }
        }
    }

    fn on_client_disconnected(&self) {
        self.audio_streamer.set_active_scope(false);
        if let Ok(mut sess) = self.session.lock() {
            sess.clear_streams();
        }
        self.restore_mobile_windows();
        self.sync_diag_state();
    }

    fn handle_control_event(&self, ctrl: ControlEvent) {
        match ctrl {
            ControlEvent::ListAppsReq { include_installed } => {
                let apps = self.build_app_catalog_response(include_installed);
                let _ = self.bridge.send_app_list(&apps);
            }
            ControlEvent::StartSession {
                bundle_id,
                window_id,
            } => {
                self.handle_start_session(&bundle_id, window_id);
            }
            ControlEvent::StopSession { window_id } => {
                self.handle_stop_session(window_id);
            }
            ControlEvent::RequestKeyframe { window_id } => {
                self.handle_request_keyframe(window_id);
            }
            ControlEvent::ResizeWindow {
                window_id,
                width,
                height,
            } => {
                self.handle_resize_window(window_id, width, height);
            }
            ControlEvent::Mouse {
                window_id,
                x,
                y,
                event_type,
                button,
                ..
            } => {
                self.handle_mouse(window_id, x, y, event_type, button);
            }
            ControlEvent::Scroll {
                window_id,
                x,
                y,
                delta_x,
                delta_y,
                ..
            } => {
                self.handle_scroll(window_id, x, y, delta_x, delta_y);
            }
            ControlEvent::Key {
                window_id,
                key_code,
                is_down,
                modifiers,
                ..
            } => {
                self.handle_key(window_id, key_code, is_down, modifiers);
            }
            ControlEvent::TextCommit { window_id, text } => {
                self.handle_text_commit(window_id, &text);
            }
            ControlEvent::AudioControl {
                audio_enabled,
                mute_host,
            } => {
                self.audio_streamer
                    .update_preferences(audio_enabled, mute_host);
            }
            ControlEvent::StreamQuality {
                quality_mode,
                max_long_edge,
                max_fps,
                max_bitrate_kbps,
                prefer_hevc,
                hevc_unsupported,
            } => {
                if let Ok(mut sess) = self.session.lock() {
                    sess.quality = ClientStreamQualityConfig {
                        mode: quality_mode,
                        max_long_edge,
                        max_fps,
                        max_bitrate_kbps,
                        prefer_hevc,
                        hevc_unsupported,
                    };
                }
            }
            ControlEvent::CongestionHint { .. } => {
                if let Ok(mut sess) = self.session.lock() {
                    sess.congestion_level = (sess.congestion_level + 1).min(3);
                    sess.last_congestion_at = Some(Instant::now());
                }
            }
            ControlEvent::LinkQuality {
                link_mode,
                rtt_ms,
                physical_lan,
                ..
            } => {
                if let Ok(mut sess) = self.session.lock() {
                    sess.network_tier = StreamNetworkTier::from_link_mode(&link_mode);
                    sess.rtt_ms = rtt_ms;
                    sess.is_physical_lan = physical_lan;
                }
            }
            ControlEvent::HostScreenPowerReq { .. } => {
                // v0.10.5 Security Policy (#36): Linux desktop Host operates strictly on the
                // visible physical display (Mode A) and never blanks/turns off physical monitors
                // or isolates windows onto hidden displays over non-LAN connections.
                let phys_lan = self
                    .session
                    .lock()
                    .map(|s| s.is_physical_lan)
                    .unwrap_or(false);
                let hint = if phys_lan { "unsupported" } else { "lan_only" };
                let _ = self
                    .bridge
                    .send_host_screen_power_state(false, false, phys_lan, false, hint);
            }
            ControlEvent::MobileViewport {
                enabled,
                canvas_width_pt,
                canvas_height_pt,
                preferred_base_width,
                device_kind,
                target_window_id,
                font_zoom_delta,
                has_default_zoom_override,
                default_zoom_steps,
                height_overflow_policy,
                force_restore_all,
                ..
            } => {
                self.handle_mobile_viewport(MobileViewportSpec {
                    enabled,
                    canvas_width_pt,
                    canvas_height_pt,
                    preferred_base_width,
                    device_kind,
                    target_window_id,
                    font_zoom_delta,
                    has_default_zoom_override,
                    default_zoom_steps,
                    height_overflow_policy,
                    force_restore_all,
                });
            }
            ControlEvent::AppAction {
                action,
                bundle_id,
                pid,
                window_id,
            } => {
                self.handle_app_action(action, &bundle_id, pid, window_id);
            }
            ControlEvent::FileDrop { local_path, .. } => {
                self.handle_incoming_file_drop(&local_path);
            }
            _ => {}
        }
    }

    fn build_app_catalog_response(&self, include_installed: bool) -> Vec<RemoteAppSummary> {
        let prefer_zh = is_chinese();
        let host_name = self.bridge.identity_snapshot().device_name;
        let mut apps = Vec::new();

        // 1. Always offer Full Remote Desktop entry first
        apps.push(RemoteAppSummary {
            bundle_id: FULL_DESKTOP_BUNDLE_ID.to_string(),
            name: format!(
                "{} ({})",
                tr("整屏远程桌面", "Full Remote Desktop"),
                if host_name.is_empty() { "Linux" } else { &host_name }
            ),
            pid: 0,
            window_count: 1,
            icon_png_b64: String::new(),
            is_installed_only: false,
            mru_rank: 1,
            windows: vec![RemoteAppWindowBrief {
                window_id: FULL_DESKTOP_WINDOW_ID,
                title: tr("整屏桌面", "Full Desktop").to_string(),
                is_minimized: false,
                is_fullscreen: true,
                location_hint: String::new(),
            }],
            english_name: "Full Remote Desktop".to_string(),
            cannot_quit: true,
            zoom_steps: 0,
            is_zoomable: false,
        });

        let live_windows = self.enumerate_current_windows(&HashSet::new());
        let catalog = self.catalog.lock().expect("catalog lock");

        // Group MAIN + DIALOG windows by matched app_id or process name
        let mut grouped: HashMap<String, RemoteAppSummary> = HashMap::new();
        let mut running_ids_lc = HashSet::new();

        // Iterate top-to-bottom Z-order for MRU ranking
        for (rank_idx, win) in live_windows.iter().rev().enumerate() {
            if win.kind == 2 {
                continue; // Skip transient menus in app library
            }
            let matched = catalog.match_window(&win.wm_class, &win.gtk_app_id, win.pid);
            let app_id = matched
                .map(|m| m.app_id.clone())
                .or_else(|| {
                    if !win.gtk_app_id.is_empty() {
                        Some(win.gtk_app_id.clone())
                    } else if !win.wm_class.is_empty() {
                        Some(win.wm_class.clone())
                    } else {
                        process_comm_name(win.pid)
                    }
                })
                .unwrap_or_else(|| format!("x11-win-{}", win.window_id));

            running_ids_lc.insert(app_id.to_ascii_lowercase());

            let entry = grouped.entry(app_id.clone()).or_insert_with(|| {
                let (disp_name, en_name, icon_b64, zoomable) = if let Some(m) = matched {
                    (
                        m.display_name(prefer_zh),
                        m.name_en.clone(),
                        resolve_icon_png_b64(&m.icon_name),
                        m.is_zoomable,
                    )
                } else {
                    let fallback_name = if !win.wm_class.is_empty() {
                        win.wm_class.clone()
                    } else if !win.title.is_empty() {
                        win.title.clone()
                    } else {
                        app_id.clone()
                    };
                    (
                        fallback_name.clone(),
                        fallback_name,
                        String::new(),
                        is_zoomable_app_identifier(&app_id),
                    )
                };

                RemoteAppSummary {
                    bundle_id: app_id.clone(),
                    name: disp_name,
                    pid: win.pid,
                    window_count: 0,
                    icon_png_b64: icon_b64,
                    is_installed_only: false,
                    mru_rank: (rank_idx + 2) as u32,
                    windows: Vec::new(),
                    english_name: en_name,
                    cannot_quit: false,
                    zoom_steps: self.mobile_vp.remembered_zoom_steps(&app_id),
                    is_zoomable: zoomable,
                }
            });

            entry.window_count += 1;
            entry.windows.push(RemoteAppWindowBrief {
                window_id: win.window_id,
                title: if win.title.is_empty() {
                    entry.name.clone()
                } else {
                    win.title.clone()
                },
                is_minimized: win.is_minimized,
                is_fullscreen: win.is_fullscreen,
                location_hint: String::new(),
            });
        }

        let mut running_list: Vec<RemoteAppSummary> = grouped.into_values().collect();
        running_list.sort_by_key(|a| a.mru_rank);
        apps.extend(running_list);

        if include_installed {
            for item in catalog.entries() {
                if running_ids_lc.contains(&item.app_id.to_ascii_lowercase()) {
                    continue;
                }
                apps.push(RemoteAppSummary {
                    bundle_id: item.app_id.clone(),
                    name: item.display_name(prefer_zh),
                    pid: 0,
                    window_count: 0,
                    icon_png_b64: resolve_icon_png_b64(&item.icon_name),
                    is_installed_only: true,
                    mru_rank: 0,
                    windows: Vec::new(),
                    english_name: item.name_en.clone(),
                    cannot_quit: false,
                    zoom_steps: self.mobile_vp.remembered_zoom_steps(&item.app_id),
                    is_zoomable: item.is_zoomable,
                });
            }
        }

        apps
    }

    fn enumerate_current_windows(&self, tracked_pids: &HashSet<u32>) -> Vec<HostWindowSnapshot> {
        let env = detect_host_environment();
        match env.backend_kind {
            HostBackendKind::X11 => self
                .ensure_x11()
                .and_then(|x| x.list_windows(tracked_pids).ok())
                .unwrap_or_default(),
            HostBackendKind::WaylandGnomeExtension => self
                .ensure_gnome()
                .and_then(|g| g.list_windows().ok().map(|(w, _)| w))
                .unwrap_or_default(),
            HostBackendKind::WaylandPortalStandard => Vec::new(),
        }
    }

    fn handle_start_session(&self, bundle_id: &str, window_id: u32) {
        let env = detect_host_environment();
        let want_full = bundle_id == FULL_DESKTOP_BUNDLE_ID
            || window_id == FULL_DESKTOP_WINDOW_ID
            || env.backend_kind == HostBackendKind::WaylandPortalStandard;

        if bundle_id != FULL_DESKTOP_BUNDLE_ID && !bundle_id.is_empty() {
            // If app has no open windows yet, launch it!
            let live = self.enumerate_current_windows(&HashSet::new());
            let has_open = {
                let cat = self.catalog.lock().expect("catalog lock");
                live.iter().any(|w| {
                    w.window_id == window_id
                        || cat
                            .match_window(&w.wm_class, &w.gtk_app_id, w.pid)
                            .map(|m| m.app_id.eq_ignore_ascii_case(bundle_id))
                            .unwrap_or_else(|| w.wm_class.eq_ignore_ascii_case(bundle_id))
                })
            };
            if !has_open {
                let _ = self.catalog.lock().expect("catalog").launch_app(bundle_id);
            }
        }

        if want_full {
            let mut sess = self.session.lock().expect("session lock");
            sess.clear_streams();
            sess.is_full_desktop = true;

            if matches!(
                env.backend_kind,
                HostBackendKind::WaylandPortalStandard | HostBackendKind::WaylandGnomeExtension
            ) {
                if sess.wayland_portal.is_none() {
                    match WaylandPortalHandle::start_fullscreen_session() {
                        Ok(portal) => sess.wayland_portal = Some(portal),
                        Err(err) => {
                            tracing::error!("Wayland Portal start failed: {err}");
                            return;
                        }
                    }
                }
                if let Some(ref portal) = sess.wayland_portal {
                    let grant = portal.grant().clone();
                    let params = compute_stream_params(
                        grant.logical_width as f32,
                        grant.logical_height as f32,
                        grant.logical_width,
                        grant.logical_height,
                        self.target_fps.load(Ordering::Relaxed),
                        false,
                        self.dynamic_res.load(Ordering::Relaxed),
                        sess.network_tier,
                        sess.rtt_ms,
                        sess.congestion_level,
                        sess.quality,
                    );
                    let cb = self.make_video_sender_cb();
                    if let Ok(enc) = PipeWireVideoEncoder::new(
                        FULL_DESKTOP_WINDOW_ID,
                        grant.pipewire_node_id,
                        Some(grant.pipewire_raw_fd),
                        params,
                        cb,
                    ) {
                        sess.wayland_fs_encoder = Some(enc);
                        let topo = vec![WindowTopologyItem {
                            window_id: FULL_DESKTOP_WINDOW_ID,
                            parent_window_id: 0,
                            kind: 0,
                            rel_x: 0.0,
                            rel_y: 0.0,
                            width: grant.logical_width as f32,
                            height: grant.logical_height as f32,
                            scale_factor: 1.0,
                            title: "Linux Wayland Desktop".to_string(),
                            z_order: 0,
                            icon_png_b64: String::new(),
                        }];
                        let _ = self.bridge.send_window_topology(&topo);
                        sess.last_topology = topo;
                    }
                }
            }
        } else {
            // Single-App Window Mode (X11 or Ubuntu 26.04 GNOME Wayland)
            let mut sess = self.session.lock().expect("session lock");
            sess.is_full_desktop = false;
            sess.wayland_fs_encoder = None;
            if !bundle_id.is_empty() {
                sess.shared_app_ids.insert(bundle_id.to_ascii_lowercase());
            }
            if window_id > 0 {
                sess.target_window_ids.insert(window_id);
            }
            drop(sess);

            // Unminimize & focus target window so off-screen Pixmap / Wayland buffer renders immediately
            if window_id > 0 {
                if let Some(x11) = self.ensure_x11() {
                    x11.focus_and_unminimize_window(window_id);
                } else if let Some(gnome) = self.ensure_gnome() {
                    gnome.focus_window(window_id);
                }
            }
        }

        self.audio_streamer.set_active_scope(true);
        self.sync_diag_state();
    }

    fn handle_stop_session(&self, window_id: u32) {
        let mut sess = self.session.lock().expect("session lock");
        if window_id == 0 || window_id == FULL_DESKTOP_WINDOW_ID {
            sess.clear_streams();
        } else {
            sess.target_window_ids.remove(&window_id);
            sess.gnome_streams.remove(&window_id);
            if sess.target_window_ids.is_empty() {
                sess.shared_app_ids.clear();
                sess.shared_pids.clear();
            }
        }
        let still_active = sess.has_active_streams();
        drop(sess);

        if !still_active {
            self.audio_streamer.set_active_scope(false);
        }
        self.sync_diag_state();
    }

    fn handle_request_keyframe(&self, window_id: u32) {
        if let Ok(sess) = self.session.lock() {
            if let Some(ref enc) = sess.wayland_fs_encoder {
                enc.request_keyframe();
            }
            if let Some(gs) = sess.gnome_streams.get(&window_id) {
                gs.request_keyframe();
            }
        }
    }

    fn handle_resize_window(&self, window_id: u32, width: f32, height: f32) {
        if window_id == 0 || window_id == FULL_DESKTOP_WINDOW_ID {
            return;
        }
        let w = (width.round().max(120.0) as u32) & !1;
        let h = (height.round().max(80.0) as u32) & !1;
        if let Some(x11) = self.ensure_x11() {
            x11.resize_window(window_id, w, h);
        } else if let Some(gnome) = self.ensure_gnome() {
            gnome.resize_window(window_id, w, h);
        }
    }

    fn handle_mouse(&self, window_id: u32, x: f32, y: f32, event_type: i32, button: u32) {
        if let Some(x11) = self.ensure_x11() {
            let (rx, ry) = if window_id == FULL_DESKTOP_WINDOW_ID || window_id == 0 {
                (x.round() as i16, y.round() as i16)
            } else if let Some(pt) = x11.window_point_to_root(window_id, x, y) {
                pt
            } else {
                return;
            };
            if event_type == 1 && window_id != FULL_DESKTOP_WINDOW_ID && window_id != 0 {
                // Focus target window on mouse press if not a floating popup menu
                let is_popup = self
                    .session
                    .lock()
                    .ok()
                    .and_then(|s| s.last_snapshots.get(&window_id).map(|w| w.kind == 2))
                    .unwrap_or(false);
                if !is_popup {
                    x11.focus_and_unminimize_window(window_id);
                }
            }
            x11.inject_mouse(rx, ry, event_type, button);
            return;
        }

        // Wayland (Portal / GNOME Bridge)
        let (abs_x, abs_y) = self.resolve_wayland_stage_point(window_id, x, y);
        if event_type == 1 && window_id != FULL_DESKTOP_WINDOW_ID && window_id != 0 {
            if let Some(gnome) = self.ensure_gnome() {
                gnome.focus_window(window_id);
            }
        }
        if let Ok(sess) = self.session.lock() {
            if let Some(ref portal) = sess.wayland_portal {
                portal.send_input(PortalInputCmd::Mouse {
                    abs_x,
                    abs_y,
                    event_type,
                    button,
                });
            }
        }
    }

    fn handle_scroll(&self, window_id: u32, x: f32, y: f32, delta_x: f32, delta_y: f32) {
        if let Some(x11) = self.ensure_x11() {
            let (rx, ry) = if window_id == FULL_DESKTOP_WINDOW_ID || window_id == 0 {
                (x.round() as i16, y.round() as i16)
            } else if let Some(pt) = x11.window_point_to_root(window_id, x, y) {
                pt
            } else {
                return;
            };
            x11.inject_scroll(rx, ry, delta_x, delta_y);
            return;
        }

        let (abs_x, abs_y) = self.resolve_wayland_stage_point(window_id, x, y);
        if let Ok(sess) = self.session.lock() {
            if let Some(ref portal) = sess.wayland_portal {
                portal.send_input(PortalInputCmd::Scroll {
                    abs_x,
                    abs_y,
                    delta_x: delta_x as f64,
                    delta_y: delta_y as f64,
                });
            }
        }
    }

    fn handle_key(&self, window_id: u32, key_code: u32, is_down: bool, modifiers: u32) {
        if let Some(x11) = self.ensure_x11() {
            if is_down && window_id != 0 && window_id != FULL_DESKTOP_WINDOW_ID {
                x11.focus_and_unminimize_window(window_id);
            }
            x11.inject_key(key_code, is_down, modifiers);
            return;
        }

        if is_down && window_id != 0 && window_id != FULL_DESKTOP_WINDOW_ID {
            if let Some(gnome) = self.ensure_gnome() {
                gnome.focus_window(window_id);
            }
        }
        if let Ok(sess) = self.session.lock() {
            if let Some(ref portal) = sess.wayland_portal {
                portal.send_input(PortalInputCmd::Key {
                    cg_keycode: key_code,
                    is_down,
                    wire_modifiers: modifiers,
                });
            }
        }
    }

    fn handle_text_commit(&self, window_id: u32, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(x11) = self.ensure_x11() {
            if window_id != 0 && window_id != FULL_DESKTOP_WINDOW_ID {
                x11.focus_and_unminimize_window(window_id);
            }
            x11.inject_text_commit(text);
            return;
        }

        if window_id != 0 && window_id != FULL_DESKTOP_WINDOW_ID {
            if let Some(gnome) = self.ensure_gnome() {
                gnome.focus_window(window_id);
            }
        }
        if let Ok(sess) = self.session.lock() {
            if let Some(ref portal) = sess.wayland_portal {
                portal.send_input(PortalInputCmd::TextCommit {
                    text: text.to_string(),
                });
            }
        }
    }

    fn resolve_wayland_stage_point(&self, window_id: u32, x: f32, y: f32) -> (f64, f64) {
        if window_id != 0 && window_id != FULL_DESKTOP_WINDOW_ID {
            if let Ok(sess) = self.session.lock() {
                if let Some(snap) = sess.last_snapshots.get(&window_id) {
                    return ((snap.x as f64) + (x as f64), (snap.y as f64) + (y as f64));
                }
            }
        }
        (x as f64, y as f64)
    }

    fn handle_mobile_viewport(&self, spec: MobileViewportSpec) {
        let win_snap = if spec.target_window_id > 0 {
            self.enumerate_current_windows(&HashSet::new())
                .into_iter()
                .find(|w| w.window_id == spec.target_window_id)
        } else {
            None
        };
        let app_id = win_snap
            .as_ref()
            .map(|w| {
                if !w.gtk_app_id.is_empty() {
                    w.gtk_app_id.clone()
                } else {
                    w.wm_class.clone()
                }
            })
            .unwrap_or_default();

        if let Some(x11) = self.ensure_x11() {
            let scr = x11.screen_dimensions().unwrap_or((1920, 1080));
            let x11_mr = x11.clone();
            let x11_key = x11;
            self.mobile_vp.apply_spec(
                &spec,
                win_snap.as_ref(),
                scr,
                &app_id,
                move |wid, x, y, w, h| x11_mr.move_resize_window(wid, x, y, w, h),
                move |cg, mods| {
                    x11_key.inject_key(cg, true, mods);
                    x11_key.inject_key(cg, false, mods);
                },
            );
        } else if let Some(gnome) = self.ensure_gnome() {
            let geom = gnome.monitor_geometry();
            let g_mr = gnome;
            self.mobile_vp.apply_spec(
                &spec,
                win_snap.as_ref(),
                (geom.width, geom.height),
                &app_id,
                move |wid, x, y, w, h| g_mr.move_resize_window(wid, x, y, w, h),
                |cg, mods| {
                    self.handle_key(spec.target_window_id, cg, true, mods);
                    self.handle_key(spec.target_window_id, cg, false, mods);
                },
            );
        }
    }

    fn restore_mobile_windows(&self) {
        if let Some(x11) = self.ensure_x11() {
            let x_mr = x11.clone();
            let x_key = x11;
            self.mobile_vp.restore_all(
                move |wid, x, y, w, h| x_mr.move_resize_window(wid, x, y, w, h),
                move |cg, mods| {
                    x_key.inject_key(cg, true, mods);
                    x_key.inject_key(cg, false, mods);
                },
            );
        } else if let Some(gnome) = self.ensure_gnome() {
            self.mobile_vp.restore_all(
                move |wid, x, y, w, h| gnome.move_resize_window(wid, x, y, w, h),
                |_, _| {},
            );
        }
    }

    fn handle_app_action(&self, action: i32, bundle_id: &str, pid: u32, window_id: u32) {
        match action {
            // 0 = LAUNCH_OR_ACTIVATE, 1 = NEW_WINDOW
            0 | 1 => {
                if window_id > 0 && action == 0 {
                    if let Some(x11) = self.ensure_x11() {
                        x11.focus_and_unminimize_window(window_id);
                        return;
                    } else if let Some(gnome) = self.ensure_gnome() {
                        gnome.focus_window(window_id);
                        return;
                    }
                }
                let _ = self.catalog.lock().expect("catalog").launch_app(bundle_id);
            }
            // 2 = CLOSE_WINDOW
            2 => {
                if window_id > 0 {
                    if let Some(x11) = self.ensure_x11() {
                        x11.close_window(window_id);
                    } else if let Some(gnome) = self.ensure_gnome() {
                        gnome.close_window(window_id);
                    }
                }
            }
            // 3 = QUIT_APP, 4 = FORCE_QUIT_APP
            3 | 4 => {
                if pid > 1 {
                    let sig = if action == 4 {
                        libc::SIGKILL
                    } else {
                        libc::SIGTERM
                    };
                    unsafe {
                        let _ = libc::kill(pid as i32, sig);
                    }
                } else if window_id > 0 {
                    if let Some(x11) = self.ensure_x11() {
                        x11.close_window(window_id);
                    } else if let Some(gnome) = self.ensure_gnome() {
                        gnome.close_window(window_id);
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_incoming_file_drop(&self, temp_local_path: &str) {
        let src = PathBuf::from(temp_local_path);
        if !src.is_file() {
            return;
        }
        let dst_dir = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("OpenUU");
        let _ = std::fs::create_dir_all(&dst_dir);
        let fname = src
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("dropped_file");
        let dst = dst_dir.join(fname);
        if std::fs::rename(&src, &dst).is_err() {
            let _ = std::fs::copy(&src, &dst);
        }
        tracing::info!("Saved dropped file to {}", dst.display());
    }

    fn make_video_sender_cb(&self) -> EncodedFrameCallback {
        let br = self.bridge.clone();
        Arc::new(move |codec, flags, wid, ts, rw, rh, data| {
            let _ = br.send_video_frame(codec, flags, wid, ts, rw, rh, data);
        })
    }

    /// Background high-frequency worker driving:
    /// - X11 full-screen & multi-window `XComposite` capture + GStreamer `BgraVideoEncoder`
    /// - GNOME Wayland multi-window topology & per-window PipeWire stream management
    fn x11_and_topology_worker_loop(self: Arc<Self>) {
        let mut x11_slots: HashMap<u32, X11StreamSlot> = HashMap::new();
        let cb = self.make_video_sender_cb();

        while !self.closed.load(Ordering::Relaxed) {
            let fps = self.target_fps.load(Ordering::Relaxed).clamp(15, 60);
            let frame_budget = Duration::from_micros(1_000_000 / fps as u64);
            let tick_start = Instant::now();

            let (is_full, shared_apps, target_wids, tier, rtt, cong, quality) = {
                let mut sess = self.session.lock().expect("session lock");
                if let Some(t_cong) = sess.last_congestion_at {
                    if t_cong.elapsed() >= Duration::from_secs(8) && sess.congestion_level > 0 {
                        sess.congestion_level -= 1;
                        sess.last_congestion_at = Some(Instant::now());
                    }
                }
                (
                    sess.is_full_desktop,
                    sess.shared_app_ids.clone(),
                    sess.target_window_ids.clone(),
                    sess.network_tier,
                    sess.rtt_ms,
                    sess.congestion_level,
                    sess.quality,
                )
            };

            if !is_full && shared_apps.is_empty() && target_wids.is_empty() {
                x11_slots.clear();
                thread::sleep(Duration::from_millis(45));
                continue;
            }

            let dyn_res = self.dynamic_res.load(Ordering::Relaxed);
            let env = detect_host_environment();

            match env.backend_kind {
                HostBackendKind::X11 => {
                    let Some(x11) = self.ensure_x11() else {
                        thread::sleep(Duration::from_millis(80));
                        continue;
                    };

                    if is_full {
                        // X11 Full-Screen Capture
                        x11_slots.retain(|&k, _| k == FULL_DESKTOP_WINDOW_ID);
                        if let Ok(cap) = x11.capture_fullscreen() {
                            let params = compute_stream_params(
                                cap.width as f32,
                                cap.height as f32,
                                cap.width,
                                cap.height,
                                fps,
                                false,
                                dyn_res,
                                tier,
                                rtt,
                                cong,
                                quality,
                            );

                            let need_recreate = match x11_slots.get(&FULL_DESKTOP_WINDOW_ID) {
                                None => true,
                                Some(slot) => {
                                    slot.last_w != cap.width
                                        || slot.last_h != cap.height
                                        || slot.encoder.params().enc_w != params.enc_w
                                        || slot.encoder.params().enc_h != params.enc_h
                                }
                            };

                            if need_recreate {
                                x11_slots.remove(&FULL_DESKTOP_WINDOW_ID);
                                if let Ok(enc) = BgraVideoEncoder::new(
                                    FULL_DESKTOP_WINDOW_ID,
                                    cap.width,
                                    cap.height,
                                    params,
                                    cb.clone(),
                                ) {
                                    x11_slots.insert(
                                        FULL_DESKTOP_WINDOW_ID,
                                        X11StreamSlot {
                                            encoder: enc,
                                            last_w: cap.width,
                                            last_h: cap.height,
                                            force_kf: true,
                                        },
                                    );
                                }
                                let topo = vec![WindowTopologyItem {
                                    window_id: FULL_DESKTOP_WINDOW_ID,
                                    parent_window_id: 0,
                                    kind: 0,
                                    rel_x: 0.0,
                                    rel_y: 0.0,
                                    width: cap.width as f32,
                                    height: cap.height as f32,
                                    scale_factor: 1.0,
                                    title: "Linux X11 Desktop".to_string(),
                                    z_order: 0,
                                    icon_png_b64: String::new(),
                                }];
                                self.publish_topology_if_changed(topo, HashMap::new());
                            }

                            if let Some(slot) = x11_slots.get_mut(&FULL_DESKTOP_WINDOW_ID) {
                                let force = slot.force_kf;
                                slot.force_kf = false;
                                let _ = slot.encoder.push_bgrx_frame(&cap.bgrx, force);
                            }
                        }
                    } else {
                        // X11 Single-App Multi-Window + Popup/Menu Capture
                        let tracked_pids = self
                            .session
                            .lock()
                            .map(|s| s.shared_pids.clone())
                            .unwrap_or_default();
                        let Ok(all_wins) = x11.list_windows(&tracked_pids) else {
                            thread::sleep(Duration::from_millis(40));
                            continue;
                        };

                        let (selected_wins, topo, pids) =
                            self.select_shared_windows(&all_wins, &shared_apps, &target_wids);
                        let snap_map: HashMap<u32, HostWindowSnapshot> = selected_wins
                            .iter()
                            .map(|w| (w.window_id, w.clone()))
                            .collect();

                        if let Ok(mut sess) = self.session.lock() {
                            sess.shared_pids = pids;
                        }
                        self.publish_topology_if_changed(topo, snap_map);

                        let active_ids: HashSet<u32> =
                            selected_wins.iter().map(|w| w.window_id).collect();
                        x11_slots.retain(|wid, _| active_ids.contains(wid));

                        for win in &selected_wins {
                            if win.is_minimized {
                                x11.focus_and_unminimize_window(win.window_id);
                            }
                            let Ok(cap) = x11.capture_window(win.window_id) else {
                                continue;
                            };
                            let params = compute_stream_params(
                                cap.width as f32,
                                cap.height as f32,
                                cap.width,
                                cap.height,
                                fps,
                                win.kind == 2,
                                dyn_res,
                                tier,
                                rtt,
                                cong,
                                quality,
                            );

                            let need_recreate = match x11_slots.get(&win.window_id) {
                                None => true,
                                Some(slot) => {
                                    slot.last_w != cap.width
                                        || slot.last_h != cap.height
                                        || slot.encoder.params().enc_w != params.enc_w
                                        || slot.encoder.params().enc_h != params.enc_h
                                }
                            };

                            if need_recreate {
                                x11_slots.remove(&win.window_id);
                                if let Ok(enc) = BgraVideoEncoder::new(
                                    win.window_id,
                                    cap.width,
                                    cap.height,
                                    params,
                                    cb.clone(),
                                ) {
                                    x11_slots.insert(
                                        win.window_id,
                                        X11StreamSlot {
                                            encoder: enc,
                                            last_w: cap.width,
                                            last_h: cap.height,
                                            force_kf: true,
                                        },
                                    );
                                }
                            }

                            if let Some(slot) = x11_slots.get_mut(&win.window_id) {
                                let force = slot.force_kf;
                                slot.force_kf = false;
                                let _ = slot.encoder.push_bgrx_frame(&cap.bgrx, force);
                            }
                        }
                    }
                }
                HostBackendKind::WaylandGnomeExtension if !is_full => {
                    if let Some(gnome) = self.ensure_gnome() {
                        if let Ok((all_wins, mutter_ids)) = gnome.list_windows() {
                            let (selected_wins, topo, pids) =
                                self.select_shared_windows(&all_wins, &shared_apps, &target_wids);
                            let snap_map: HashMap<u32, HostWindowSnapshot> = selected_wins
                                .iter()
                                .map(|w| (w.window_id, w.clone()))
                                .collect();
                            let mon = gnome.monitor_geometry();

                            let mut sess = self.session.lock().expect("session lock");
                            sess.shared_pids = pids;
                            let active_ids: HashSet<u32> =
                                selected_wins.iter().map(|w| w.window_id).collect();
                            sess.gnome_streams.retain(|wid, _| active_ids.contains(wid));

                            // Ensure Portal input (+ fallback monitor stream) is initialized once
                            if sess.wayland_portal.is_none() {
                                sess.wayland_portal =
                                    WaylandPortalHandle::start_fullscreen_session().ok();
                            }
                            let portal_grant =
                                sess.wayland_portal.as_ref().map(|p| p.grant().clone());

                            for win in &selected_wins {
                                if let Some(existing) = sess.gnome_streams.get(&win.window_id) {
                                    existing.update_crop(mon.stage_width, mon.stage_height, win);
                                    continue;
                                }

                                let params = compute_stream_params(
                                    win.width as f32,
                                    win.height as f32,
                                    win.width,
                                    win.height,
                                    fps,
                                    win.kind == 2,
                                    dyn_res,
                                    tier,
                                    rtt,
                                    cong,
                                    quality,
                                );
                                let mid = mutter_ids
                                    .get(&win.window_id)
                                    .copied()
                                    .unwrap_or(win.window_id as u64);

                                let stream_res = gnome
                                    .try_start_mutter_window_stream(
                                        win.window_id,
                                        mid,
                                        params,
                                        cb.clone(),
                                    )
                                    .or_else(|_| {
                                        let grant = portal_grant
                                            .as_ref()
                                            .ok_or_else(|| "no portal grant".to_string())?;
                                        gnome.focus_window(win.window_id);
                                        GnomeWindowStreamHandle::new_portal_cropped(
                                            win.window_id,
                                            grant.pipewire_node_id,
                                            grant.pipewire_raw_fd,
                                            grant.logical_width,
                                            grant.logical_height,
                                            win,
                                            params,
                                            cb.clone(),
                                        )
                                    });

                                if let Ok(handle) = stream_res {
                                    sess.gnome_streams.insert(win.window_id, handle);
                                }
                            }
                            drop(sess);

                            self.publish_topology_if_changed(topo, snap_map);
                        }
                    }
                    thread::sleep(Duration::from_millis(120));
                    continue;
                }
                _ => {
                    // Wayland full-screen PipeWireVideoEncoder runs asynchronously inside GStreamer
                    thread::sleep(Duration::from_millis(120));
                    continue;
                }
            }

            let elapsed = tick_start.elapsed();
            if elapsed < frame_budget {
                thread::sleep(frame_budget - elapsed);
            }
        }
    }

    fn select_shared_windows(
        &self,
        all_wins: &[HostWindowSnapshot],
        shared_apps: &HashSet<String>,
        target_wids: &HashSet<u32>,
    ) -> (
        Vec<HostWindowSnapshot>,
        Vec<WindowTopologyItem>,
        HashSet<u32>,
    ) {
        let cat = self.catalog.lock().expect("catalog");
        let mut matched_pids = HashSet::new();
        let mut main_wins = Vec::new();

        for w in all_wins {
            let app_match = cat
                .match_window(&w.wm_class, &w.gtk_app_id, w.pid)
                .map(|m| m.app_id.to_ascii_lowercase())
                .unwrap_or_else(|| {
                    if !w.gtk_app_id.is_empty() {
                        w.gtk_app_id.to_ascii_lowercase()
                    } else {
                        w.wm_class.to_ascii_lowercase()
                    }
                });

            if target_wids.contains(&w.window_id)
                || (!app_match.is_empty() && shared_apps.contains(&app_match))
            {
                if w.pid > 0 {
                    matched_pids.insert(w.pid);
                }
                main_wins.push(w.clone());
            }
        }

        // Also include transient dialogs & floating menus belonging to matched main windows / PIDs
        let main_id_map: HashMap<u32, (i32, i32)> = main_wins
            .iter()
            .filter(|w| w.kind == 0)
            .map(|w| (w.window_id, (w.x, w.y)))
            .collect();
        let fallback_parent = main_wins.first().map(|w| (w.window_id, w.x, w.y));

        let mut selected = main_wins;
        for w in all_wins {
            if selected.iter().any(|s| s.window_id == w.window_id) {
                continue;
            }
            let belongs = (w.parent_window_id != 0 && main_id_map.contains_key(&w.parent_window_id))
                || (w.kind != 0 && w.pid > 0 && matched_pids.contains(&w.pid));
            if belongs {
                selected.push(w.clone());
            }
        }

        let mut topo = Vec::with_capacity(selected.len());
        for w in &selected {
            let (parent_id, rel_x, rel_y) = if w.kind == 0 {
                (0, 0.0, 0.0)
            } else if let Some(&(px, py)) = main_id_map.get(&w.parent_window_id) {
                (w.parent_window_id, (w.x - px) as f32, (w.y - py) as f32)
            } else if let Some((fid, fx, fy)) = fallback_parent {
                if fid != w.window_id {
                    (fid, (w.x - fx) as f32, (w.y - fy) as f32)
                } else {
                    (0, 0.0, 0.0)
                }
            } else {
                (0, 0.0, 0.0)
            };

            topo.push(WindowTopologyItem {
                window_id: w.window_id,
                parent_window_id: parent_id,
                kind: if parent_id == 0 { 0 } else { w.kind },
                rel_x,
                rel_y,
                width: w.width as f32,
                height: w.height as f32,
                scale_factor: 1.0,
                title: w.title.clone(),
                z_order: w.z_order,
                icon_png_b64: String::new(),
            });
        }

        (selected, topo, matched_pids)
    }

    fn publish_topology_if_changed(
        &self,
        topo: Vec<WindowTopologyItem>,
        snapshots: HashMap<u32, HostWindowSnapshot>,
    ) {
        let mut changed = false;
        if let Ok(mut sess) = self.session.lock() {
            sess.last_snapshots = snapshots;
            if sess.last_topology != topo {
                sess.last_topology = topo.clone();
                changed = true;
            }
        }
        if changed {
            let _ = self.bridge.send_window_topology(&topo);
            self.sync_diag_state();
        }
    }
}

impl HostUiController for HostSessionCoordinator {
    fn active_pin(&self) -> String {
        self.active_pin
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn active_port(&self) -> u16 {
        self.bound_port.load(Ordering::Relaxed) as u16
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        if enabled {
            if self.running.load(Ordering::Relaxed) {
                return Ok(());
            }
            let pin_hint = self.active_pin();
            let (port, pin) = self.bridge.start_host(self.bind_port_pref, &pin_hint)?;
            self.bound_port.store(port as u32, Ordering::Relaxed);
            if let Ok(mut g) = self.active_pin.lock() {
                *g = pin;
            }
            self.running.store(true, Ordering::Relaxed);
            self.sync_diag_state();
            Ok(())
        } else {
            if self.running.swap(false, Ordering::Relaxed) {
                self.on_client_disconnected();
                self.bridge.stop_host();
            }
            Ok(())
        }
    }

    fn regenerate_pin(&self, strong: bool) -> String {
        let new_pin = CoreBridge::generate_access_code(strong);
        if let Ok(mut g) = self.active_pin.lock() {
            *g = new_pin.clone();
        }
        if self.running.load(Ordering::Relaxed) {
            self.bridge.stop_host();
            if let Ok((port, pin)) = self.bridge.start_host(self.bind_port_pref, &new_pin) {
                self.bound_port.store(port as u32, Ordering::Relaxed);
                if let Ok(mut g) = self.active_pin.lock() {
                    *g = pin.clone();
                }
                return pin;
            }
        }
        new_pin
    }

    fn set_stream_tuning(&self, target_fps: u32, dynamic_res: bool) {
        self.target_fps
            .store(target_fps.clamp(20, 60), Ordering::Relaxed);
        self.dynamic_res.store(dynamic_res, Ordering::Relaxed);
        self.sync_diag_state();
    }
}
