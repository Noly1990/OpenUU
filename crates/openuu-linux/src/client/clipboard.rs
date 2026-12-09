//! Bidirectional clipboard synchronization (UTF-8 text & PNG images) with SHA-256
//! content hash loop prevention across Wayland and X11 via GTK4 `gdk::Clipboard`.

use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use sha2::{Digest, Sha256};

use crate::bridge::CoreBridge;

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

#[derive(Clone)]
pub struct ClipboardSyncManager {
    last_hash: Arc<Mutex<String>>,
}

impl ClipboardSyncManager {
    pub fn new() -> Self {
        Self {
            last_hash: Arc::new(Mutex::new(String::new())),
        }
    }

    /// Applies incoming clipboard payload from peer onto the local Linux clipboard.
    pub fn apply_remote_clipboard(
        &self,
        content_hash: &str,
        clip_kind: i32,
        text: &str,
        image_b64: &str,
    ) {
        if !content_hash.is_empty() {
            if let Ok(mut guard) = self.last_hash.lock() {
                if *guard == content_hash {
                    return;
                }
                *guard = content_hash.to_string();
            }
        }

        let Some(display) = gdk::Display::default() else {
            return;
        };
        let clipboard = display.clipboard();

        if clip_kind == 0 && !text.is_empty() {
            clipboard.set_text(text);
        } else if clip_kind == 1 && !image_b64.is_empty() {
            if let Ok(bytes) = BASE64_STD.decode(image_b64) {
                let gbytes = glib::Bytes::from_owned(bytes);
                if let Ok(texture) = gdk::Texture::from_bytes(&gbytes) {
                    clipboard.set_texture(&texture);
                }
            }
        }
    }

    /// Reads local clipboard asynchronously on the GTK main thread and pushes changes to `bridge`.
    pub fn poll_and_push_local(&self, bridge: Arc<CoreBridge>) {
        let Some(display) = gdk::Display::default() else {
            return;
        };
        let clipboard = display.clipboard();
        let formats = clipboard.formats();

        if formats.contains_type(glib::Type::STRING) {
            let last_hash = self.last_hash.clone();
            clipboard.read_text_async(gtk4::gio::Cancellable::NONE, move |res| {
                if let Ok(Some(gstr)) = res {
                    let s = gstr.as_str();
                    if s.is_empty() {
                        return;
                    }
                    let hash = sha256_hex(s.as_bytes());
                    if let Ok(mut guard) = last_hash.lock() {
                        if *guard == hash {
                            return;
                        }
                        *guard = hash.clone();
                    }
                    let _ = bridge.send_clipboard_text(&hash, s);
                }
            });
        } else if formats.contain_mime_type("image/png") {
            let last_hash = self.last_hash.clone();
            clipboard.read_texture_async(gtk4::gio::Cancellable::NONE, move |res| {
                if let Ok(Some(texture)) = res {
                    let png_bytes = texture.save_to_png_bytes();
                    let raw = png_bytes.as_ref();
                    if raw.is_empty() {
                        return;
                    }
                    let hash = sha256_hex(raw);
                    if let Ok(mut guard) = last_hash.lock() {
                        if *guard == hash {
                            return;
                        }
                        *guard = hash.clone();
                    }
                    let _ = bridge.send_clipboard_image(&hash, "image/png", raw);
                }
            });
        }
    }
}

impl Default for ClipboardSyncManager {
    fn default() -> Self {
        Self::new()
    }
}
