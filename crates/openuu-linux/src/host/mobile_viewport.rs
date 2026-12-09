//! Snug-style adaptive mobile viewport fitter, font zoom controller (`Ctrl+=` / `Ctrl+-`),
//! and crash-safe window geometry restoration ledger for Linux Hosts (X11 & GNOME Wayland).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::host::desktop_catalog::is_zoomable_app_identifier;
use crate::host::platform::HostWindowSnapshot;
use crate::keycode::MOD_CTRL;
use crate::models::app_config_dir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileZoomBook {
    #[serde(default)]
    pub phone_steps: HashMap<String, i32>,
    #[serde(default)]
    pub tablet_steps: HashMap<String, i32>,
    #[serde(default = "default_phone_zoom")]
    pub default_phone_steps: i32,
    #[serde(default)]
    pub default_tablet_steps: i32,
}

fn default_phone_zoom() -> i32 {
    2
}

impl Default for MobileZoomBook {
    fn default() -> Self {
        Self {
            phone_steps: HashMap::new(),
            tablet_steps: HashMap::new(),
            default_phone_steps: 2,
            default_tablet_steps: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlacedLinuxWindowRecord {
    pub window_id: u32,
    pub pid: u32,
    pub app_id: String,
    pub orig_x: i32,
    pub orig_y: i32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub applied_zoom_steps: i32,
    pub placed_width: u32,
    pub placed_height: u32,
}

#[derive(Debug, Clone)]
pub struct MobileViewportSpec {
    pub enabled: bool,
    pub canvas_width_pt: f32,
    pub canvas_height_pt: f32,
    pub preferred_base_width: u32,
    pub device_kind: String,
    pub target_window_id: u32,
    pub font_zoom_delta: i32,
    pub has_default_zoom_override: bool,
    pub default_zoom_steps: i32,
    pub height_overflow_policy: u32,
    pub force_restore_all: bool,
}

pub struct MobileViewportCoordinator {
    ledger_path: PathBuf,
    zoom_path: PathBuf,
    state: Mutex<(MobileZoomBook, HashMap<u32, PlacedLinuxWindowRecord>)>,
}

impl MobileViewportCoordinator {
    pub fn new() -> Self {
        let dir = app_config_dir();
        let ledger_path = dir.join("placed-mobile-windows.json");
        let zoom_path = dir.join("mobile-zoom.json");

        let zoom_book: MobileZoomBook = std::fs::read_to_string(&zoom_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        let leftover: HashMap<u32, PlacedLinuxWindowRecord> = std::fs::read_to_string(&ledger_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<PlacedLinuxWindowRecord>>(&s).ok())
            .map(|list| list.into_iter().map(|r| (r.window_id, r)).collect())
            .unwrap_or_default();

        Self {
            ledger_path,
            zoom_path,
            state: Mutex::new((zoom_book, leftover)),
        }
    }

    pub fn remembered_zoom_steps(&self, app_id: &str) -> i32 {
        let Ok(guard) = self.state.lock() else {
            return 0;
        };
        guard
            .0
            .phone_steps
            .get(&app_id.to_ascii_lowercase())
            .copied()
            .unwrap_or(guard.0.default_phone_steps)
    }

    /// Computes target window dimensions `(width, height)` matching mobile viewport aspect ratio
    /// and applies resize + optional `Ctrl+=`/`Ctrl+-` font zoom steps.
    pub fn apply_spec<FMoveResize, FKeyTap>(
        &self,
        spec: &MobileViewportSpec,
        win: Option<&HostWindowSnapshot>,
        screen_size: (u32, u32),
        app_id: &str,
        mut move_resize_fn: FMoveResize,
        mut key_tap_fn: FKeyTap,
    ) where
        FMoveResize: FnMut(u32, i32, i32, u32, u32),
        FKeyTap: FnMut(u32, u32), // (cg_keycode, wire_modifiers)
    {
        if spec.force_restore_all || !spec.enabled {
            self.restore_all(move_resize_fn, key_tap_fn);
            return;
        }

        let Some(snap) = win else {
            return;
        };
        if spec.canvas_width_pt < 60.0 || spec.canvas_height_pt < 60.0 {
            return;
        }

        let aspect = (spec.canvas_height_pt / spec.canvas_width_pt).clamp(0.35, 2.8);
        let base_w = if spec.preferred_base_width > 0 {
            spec.preferred_base_width.clamp(380, 2400)
        } else if spec.device_kind.eq_ignore_ascii_case("tablet") {
            1024
        } else {
            680
        };

        let max_scr_w = screen_size.0.saturating_sub(48).max(380);
        let max_scr_h = screen_size.1.saturating_sub(64).max(320);

        let mut target_w = base_w.min(max_scr_w);
        let mut target_h = ((target_w as f32) * aspect).round() as u32;
        if target_h > max_scr_h {
            target_h = max_scr_h;
            if spec.height_overflow_policy == 0 {
                target_w = (((target_h as f32) / aspect).round() as u32)
                    .clamp(360, max_scr_w);
            }
        }
        target_w &= !1;
        target_h &= !1;

        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        let app_key = app_id.to_ascii_lowercase();
        let is_tablet = spec.device_kind.eq_ignore_ascii_case("tablet");

        let default_steps = if spec.has_default_zoom_override {
            spec.default_zoom_steps
        } else if is_tablet {
            guard.0.default_tablet_steps
        } else {
            guard.0.default_phone_steps
        };

        let zoom_map = if is_tablet {
            &mut guard.0.tablet_steps
        } else {
            &mut guard.0.phone_steps
        };
        let desired_zoom = if is_zoomable_app_identifier(&app_key) {
            let cur = zoom_map.get(&app_key).copied().unwrap_or(default_steps);
            let updated = (cur + spec.font_zoom_delta).clamp(-4, 8);
            zoom_map.insert(app_key.clone(), updated);
            updated
        } else {
            0
        };

        let zoom_delta_to_tap = if let Some(rec) = guard.1.get_mut(&snap.window_id) {
            let delta = desired_zoom - rec.applied_zoom_steps;
            rec.applied_zoom_steps = desired_zoom;
            rec.placed_width = target_w;
            rec.placed_height = target_h;
            delta
        } else {
            guard.1.insert(
                snap.window_id,
                PlacedLinuxWindowRecord {
                    window_id: snap.window_id,
                    pid: snap.pid,
                    app_id: app_id.to_string(),
                    orig_x: snap.x,
                    orig_y: snap.y,
                    orig_width: snap.width,
                    orig_height: snap.height,
                    applied_zoom_steps: desired_zoom,
                    placed_width: target_w,
                    placed_height: target_h,
                },
            );
            desired_zoom
        };

        self.persist_locked(&guard.0, &guard.1);
        drop(guard);

        move_resize_fn(snap.window_id, snap.x.max(16), snap.y.max(24), target_w, target_h);

        // CGKeyCode 24 = '=' ('+'), 27 = '-'
        if zoom_delta_to_tap > 0 {
            for _ in 0..zoom_delta_to_tap {
                key_tap_fn(24, MOD_CTRL);
            }
        } else if zoom_delta_to_tap < 0 {
            for _ in 0..(-zoom_delta_to_tap) {
                key_tap_fn(27, MOD_CTRL);
            }
        }
    }

    pub fn restore_all<FMoveResize, FKeyTap>(
        &self,
        mut move_resize_fn: FMoveResize,
        mut key_tap_fn: FKeyTap,
    ) where
        FMoveResize: FnMut(u32, i32, i32, u32, u32),
        FKeyTap: FnMut(u32, u32),
    {
        let records: Vec<PlacedLinuxWindowRecord> = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            let drained: Vec<_> = guard.1.drain().map(|(_, v)| v).collect();
            self.persist_locked(&guard.0, &guard.1);
            drained
        };

        for rec in records {
            if rec.applied_zoom_steps > 0 {
                for _ in 0..rec.applied_zoom_steps {
                    key_tap_fn(27, MOD_CTRL);
                }
            } else if rec.applied_zoom_steps < 0 {
                for _ in 0..(-rec.applied_zoom_steps) {
                    key_tap_fn(24, MOD_CTRL);
                }
            }
            move_resize_fn(
                rec.window_id,
                rec.orig_x,
                rec.orig_y,
                rec.orig_width,
                rec.orig_height,
            );
        }
    }

    fn persist_locked(
        &self,
        zoom_book: &MobileZoomBook,
        placed: &HashMap<u32, PlacedLinuxWindowRecord>,
    ) {
        if let Ok(zj) = serde_json::to_string_pretty(zoom_book) {
            let _ = std::fs::write(&self.zoom_path, zj);
        }
        let list: Vec<&PlacedLinuxWindowRecord> = placed.values().collect();
        if list.is_empty() {
            let _ = std::fs::remove_file(&self.ledger_path);
        } else if let Ok(lj) = serde_json::to_string_pretty(&list) {
            let _ = std::fs::write(&self.ledger_path, lj);
        }
    }
}

impl Default for MobileViewportCoordinator {
    fn default() -> Self {
        Self::new()
    }
}
