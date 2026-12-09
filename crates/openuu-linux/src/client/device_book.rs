use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::models::{app_config_dir, SavedDevice};

pub struct DeviceBookStore {
    path: PathBuf,
    devices: Mutex<Vec<SavedDevice>>,
}

impl DeviceBookStore {
    pub fn load() -> Self {
        let path = app_config_dir().join("device_book.json");
        let list: Vec<SavedDevice> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            path,
            devices: Mutex::new(list),
        }
    }

    pub fn list(&self) -> Vec<SavedDevice> {
        self.devices
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn upsert(&self, target: &str, alias: &str, pin: &str, endpoint_id: &str, os: &str) {
        let clean_target = target.trim();
        if clean_target.is_empty() {
            return;
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        if let Ok(mut list) = self.devices.lock() {
            if let Some(existing) = list
                .iter_mut()
                .find(|d| d.target.eq_ignore_ascii_case(clean_target))
            {
                if !alias.trim().is_empty() {
                    existing.alias = alias.trim().to_string();
                }
                if !pin.trim().is_empty() {
                    existing.pin = pin.trim().to_string();
                }
                if !endpoint_id.trim().is_empty() {
                    existing.endpoint_id = endpoint_id.trim().to_string();
                }
                if !os.trim().is_empty() {
                    existing.os = os.trim().to_string();
                }
                existing.last_connected_ms = now_ms;
            } else {
                list.insert(
                    0,
                    SavedDevice {
                        id: uuid::Uuid::new_v4().to_string(),
                        alias: if alias.trim().is_empty() {
                            clean_target.to_string()
                        } else {
                            alias.trim().to_string()
                        },
                        target: clean_target.to_string(),
                        pin: pin.trim().to_string(),
                        endpoint_id: endpoint_id.trim().to_string(),
                        os: os.trim().to_string(),
                        last_connected_ms: now_ms,
                    },
                );
            }
            self.persist_locked(&list);
        }
    }

    pub fn remove(&self, id: &str) {
        if let Ok(mut list) = self.devices.lock() {
            list.retain(|d| d.id != id);
            self.persist_locked(&list);
        }
    }

    fn persist_locked(&self, list: &[SavedDevice]) {
        if let Ok(json) = serde_json::to_string_pretty(list) {
            let _ = std::fs::write(&self.path, json);
        }
    }
}
