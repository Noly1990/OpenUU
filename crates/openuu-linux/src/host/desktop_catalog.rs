//! Freedesktop `.desktop` application catalog scanner, icon extractor (128x128 PNG Base64),
//! process-to-app matcher, and detached application launcher for Linux Hosts.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use image::imageops::FilterType;

#[derive(Debug, Clone)]
pub struct DesktopAppEntry {
    pub app_id: String, // e.g. "org.gnome.Nautilus" or "firefox"
    pub name_zh: String,
    pub name_en: String,
    pub exec_cmd: String,
    pub icon_name: String,
    pub startup_wm_class: String,
    pub desktop_path: PathBuf,
    pub is_zoomable: bool,
}

impl DesktopAppEntry {
    pub fn display_name(&self, prefer_zh: bool) -> String {
        if prefer_zh && !self.name_zh.is_empty() {
            self.name_zh.clone()
        } else if !self.name_en.is_empty() {
            self.name_en.clone()
        } else {
            self.app_id.clone()
        }
    }
}

static ICON_B64_CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

pub struct DesktopAppCatalog {
    entries: Vec<DesktopAppEntry>,
    by_id_lc: HashMap<String, usize>,
    by_wm_class_lc: HashMap<String, usize>,
    by_exec_bin_lc: HashMap<String, usize>,
}

impl DesktopAppCatalog {
    pub fn scan() -> Self {
        let mut dirs = vec![
            PathBuf::from("/usr/share/applications"),
            PathBuf::from("/usr/local/share/applications"),
            PathBuf::from("/var/lib/flatpak/exports/share/applications"),
            PathBuf::from("/var/lib/snapd/desktop/applications"),
        ];
        if let Some(data_dir) = dirs::data_dir() {
            dirs.push(data_dir.join("applications"));
            dirs.push(data_dir.join("flatpak/exports/share/applications"));
        }

        let mut entries = Vec::new();
        let mut by_id_lc = HashMap::new();
        let mut by_wm_class_lc = HashMap::new();
        let mut by_exec_bin_lc = HashMap::new();

        for dir in dirs {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for item in rd.flatten() {
                let path = item.path();
                if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                    continue;
                }
                let Some(entry) = parse_desktop_file(&path) else {
                    continue;
                };
                let id_lc = entry.app_id.to_ascii_lowercase();
                if by_id_lc.contains_key(&id_lc) {
                    continue;
                }
                let idx = entries.len();
                by_id_lc.insert(id_lc.clone(), idx);
                if !entry.startup_wm_class.is_empty() {
                    by_wm_class_lc.insert(entry.startup_wm_class.to_ascii_lowercase(), idx);
                }
                if let Some(bin_name) = extract_exec_binary_name(&entry.exec_cmd) {
                    by_exec_bin_lc
                        .entry(bin_name.to_ascii_lowercase())
                        .or_insert(idx);
                }
                entries.push(entry);
            }
        }

        entries.sort_by(|a, b| {
            a.name_en
                .to_ascii_lowercase()
                .cmp(&b.name_en.to_ascii_lowercase())
        });

        // Rebuild indices after sort
        by_id_lc.clear();
        by_wm_class_lc.clear();
        by_exec_bin_lc.clear();
        for (idx, entry) in entries.iter().enumerate() {
            by_id_lc.insert(entry.app_id.to_ascii_lowercase(), idx);
            if !entry.startup_wm_class.is_empty() {
                by_wm_class_lc
                    .entry(entry.startup_wm_class.to_ascii_lowercase())
                    .or_insert(idx);
            }
            if let Some(bin_name) = extract_exec_binary_name(&entry.exec_cmd) {
                by_exec_bin_lc
                    .entry(bin_name.to_ascii_lowercase())
                    .or_insert(idx);
            }
        }

        Self {
            entries,
            by_id_lc,
            by_wm_class_lc,
            by_exec_bin_lc,
        }
    }

    pub fn entries(&self) -> &[DesktopAppEntry] {
        &self.entries
    }

    pub fn find_by_id(&self, app_id: &str) -> Option<&DesktopAppEntry> {
        let key = app_id
            .trim()
            .trim_end_matches(".desktop")
            .to_ascii_lowercase();
        self.by_id_lc
            .get(&key)
            .or_else(|| self.by_wm_class_lc.get(&key))
            .or_else(|| self.by_exec_bin_lc.get(&key))
            .and_then(|&idx| self.entries.get(idx))
    }

    pub fn match_window(&self, wm_class: &str, gtk_app_id: &str, pid: u32) -> Option<&DesktopAppEntry> {
        for cand in [gtk_app_id, wm_class] {
            let trimmed = cand.trim().trim_end_matches(".desktop");
            if !trimmed.is_empty() {
                let lc = trimmed.to_ascii_lowercase();
                if let Some(&idx) = self
                    .by_id_lc
                    .get(&lc)
                    .or_else(|| self.by_wm_class_lc.get(&lc))
                    .or_else(|| self.by_exec_bin_lc.get(&lc))
                {
                    return self.entries.get(idx);
                }
            }
        }

        if pid > 0 {
            if let Some(comm) = process_comm_name(pid) {
                let lc = comm.to_ascii_lowercase();
                if let Some(&idx) = self
                    .by_exec_bin_lc
                    .get(&lc)
                    .or_else(|| self.by_id_lc.get(&lc))
                {
                    return self.entries.get(idx);
                }
            }
        }
        None
    }

    pub fn launch_app(&self, bundle_id: &str) -> Result<(), String> {
        if let Some(entry) = self.find_by_id(bundle_id) {
            return spawn_exec_command(&entry.exec_cmd);
        }
        // Fallback: try launching `bundle_id` directly as executable command
        let clean = bundle_id.trim();
        if clean.is_empty() {
            return Err("empty bundle_id".to_string());
        }
        spawn_exec_command(clean)
    }
}

pub fn process_comm_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
        if let Some(name) = exe.file_name().and_then(|s| s.to_str()) {
            let clean = name.trim_end_matches(" (deleted)").trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn is_zoomable_app_identifier(id_or_bin: &str) -> bool {
    let lc = id_or_bin.to_ascii_lowercase();
    [
        "code",
        "cursor",
        "zed",
        "codium",
        "terminal",
        "konsole",
        "alacritty",
        "kitty",
        "wezterm",
        "ptyxis",
        "kgx",
        "tilix",
        "terminator",
        "xterm",
    ]
    .iter()
    .any(|kw| lc.contains(kw))
}

fn parse_desktop_file(path: &Path) -> Option<DesktopAppEntry> {
    let content = std::fs::read_to_string(path).ok()?;
    let app_id = path
        .file_stem()
        .and_then(|s| s.to_str())?
        .trim()
        .to_string();

    let mut in_desktop_entry = false;
    let mut entry_type = String::new();
    let mut name_en = String::new();
    let mut name_zh = String::new();
    let mut exec_cmd = String::new();
    let mut icon_name = String::new();
    let mut startup_wm_class = String::new();
    let mut no_display = false;
    let mut hidden = false;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "Type" => entry_type = val.to_string(),
            "Name" => name_en = val.to_string(),
            "Name[zh_CN]" | "Name[zh]" if name_zh.is_empty() => name_zh = val.to_string(),
            "Exec" => exec_cmd = val.to_string(),
            "Icon" => icon_name = val.to_string(),
            "StartupWMClass" => startup_wm_class = val.to_string(),
            "NoDisplay" => no_display = val.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if entry_type != "Application" || no_display || hidden || name_en.is_empty() || exec_cmd.is_empty() {
        return None;
    }

    let is_zoomable = is_zoomable_app_identifier(&app_id) || is_zoomable_app_identifier(&exec_cmd);

    Some(DesktopAppEntry {
        app_id,
        name_zh,
        name_en,
        exec_cmd,
        icon_name,
        startup_wm_class,
        desktop_path: path.to_path_buf(),
        is_zoomable,
    })
}

fn extract_exec_binary_name(exec_cmd: &str) -> Option<String> {
    for tok in exec_cmd.split_whitespace() {
        let clean = tok.trim_matches('"').trim_matches('\'');
        if clean.is_empty() || clean == "env" || clean.contains('=') {
            continue;
        }
        return Path::new(clean)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string());
    }
    None
}

pub fn spawn_exec_command(exec_cmd: &str) -> Result<(), String> {
    // Strip Freedesktop Exec field codes (%u, %U, %f, %F, %i, %c, %k)
    let cleaned: Vec<&str> = exec_cmd
        .split_whitespace()
        .filter(|tok| !tok.starts_with('%'))
        .collect();
    if cleaned.is_empty() {
        return Err("empty Exec command".to_string());
    }
    let joined = cleaned.join(" ");
    Command::new("sh")
        .args(["-c", &format!("{joined} >/dev/null 2>&1 &")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to launch '{joined}': {e}"))?;
    Ok(())
}

/// Resolves an icon name or file path to a 128×128 PNG Base64 string (cached).
pub fn resolve_icon_png_b64(icon_name: &str) -> String {
    let key = icon_name.trim();
    if key.is_empty() {
        return String::new();
    }
    let cache = ICON_B64_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(existing) = guard.get(key) {
            return existing.clone();
        }
    }

    let b64 = find_icon_file(key)
        .and_then(|path| encode_icon_path_to_png_b64(&path))
        .unwrap_or_default();

    if let Ok(mut guard) = cache.lock() {
        guard.insert(key.to_string(), b64.clone());
    }
    b64
}

fn find_icon_file(icon_name: &str) -> Option<PathBuf> {
    let as_path = Path::new(icon_name);
    if as_path.is_absolute() && as_path.is_file() {
        return Some(as_path.to_path_buf());
    }

    let mut search_roots = vec![
        PathBuf::from("/usr/share/icons/hicolor"),
        PathBuf::from("/usr/share/icons/Yaru"),
        PathBuf::from("/usr/share/icons/Mint-Y"),
        PathBuf::from("/usr/share/icons/Adwaita"),
        PathBuf::from("/var/lib/flatpak/exports/share/icons/hicolor"),
    ];
    if let Some(data_dir) = dirs::data_dir() {
        search_roots.insert(0, data_dir.join("icons/hicolor"));
        search_roots.push(data_dir.join("flatpak/exports/share/icons/hicolor"));
    }

    let sizes = ["128x128", "256x256", "96x96", "64x64", "48x48", "scalable"];
    let exts = ["png", "svg"];

    for root in &search_roots {
        for sz in sizes {
            for ext in exts {
                let candidate = root.join(sz).join("apps").join(format!("{icon_name}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    for ext in ["png", "svg"] {
        let pix = PathBuf::from("/usr/share/pixmaps").join(format!("{icon_name}.{ext}"));
        if pix.is_file() {
            return Some(pix);
        }
    }
    None
}

fn encode_icon_path_to_png_b64(path: &Path) -> Option<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // First try GdkPixbuf (handles SVG, PNG, XPM natively on Linux!)
    if let Ok(pixbuf) = gtk4::gdk_pixbuf::Pixbuf::from_file_at_scale(path, 128, 128, true) {
        if let Ok(png_buf) = pixbuf.save_to_bufferv("png", &[]) {
            return Some(BASE64_STD.encode(png_buf));
        }
    }

    // Fallback to pure-Rust `image` crate for PNG/JPEG/ICO
    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "ico") {
        let img = image::open(path).ok()?;
        let resized = img.resize(128, 128, FilterType::Triangle);
        let mut out = Cursor::new(Vec::new());
        resized.write_to(&mut out, image::ImageFormat::Png).ok()?;
        return Some(BASE64_STD.encode(out.into_inner()));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoomable_detection() {
        assert!(is_zoomable_app_identifier("com.visualstudio.code"));
        assert!(is_zoomable_app_identifier("org.gnome.Terminal"));
        assert!(is_zoomable_app_identifier("/usr/bin/xterm"));
        assert!(!is_zoomable_app_identifier("org.gnome.Calculator"));
    }
}
