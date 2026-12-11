//! Maprisma Screenshot: fast, local Wayland screenshot & OCR utility for COSMIC (panel applet),
//! KDE Plasma and Hyprland (tray + standalone `--window`), with Ask AI and native MCP server.

pub mod ai;
pub mod capture;
pub mod i18n;
pub mod mcp;
pub mod ocr;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const APP_NAME: &str = "Maprisma Screenshot";
pub const APP_ID: &str = "io.github.ubruckhaus.CosmicMaprismaScreenshot";
pub const WINDOW_APP_ID: &str = "io.github.ubruckhaus.CosmicMaprismaScreenshot.Window";
pub const ICON: &str = "io.github.ubruckhaus.CosmicMaprismaScreenshot-symbolic";
pub const WINDOW_BUS: &str = "io.github.ubruckhaus.CosmicMaprismaScreenshot.Window";
pub const TRAY_BUS: &str = "io.github.ubruckhaus.CosmicMaprismaScreenshot.Tray";

pub const DELAY_OPTIONS: &[u8] = &[0, 2, 5];

/// Set when the tray or a second `--window` instance asks the open window to close.
pub static CLOSE_WINDOW: LazyLock<tokio::sync::watch::Sender<bool>> =
    LazyLock::new(|| tokio::sync::watch::channel(false).0);

/// Bumped when an external caller (tray or MCP) updates screenshot history.
pub static RELOAD_HISTORY: LazyLock<tokio::sync::watch::Sender<u64>> =
    LazyLock::new(|| tokio::sync::watch::channel(0).0);

pub struct WindowControl;

#[zbus::interface(name = "io.github.ubruckhaus.CosmicMaprismaScreenshot.Window")]
impl WindowControl {
    fn close(&self) {
        CLOSE_WINDOW.send_replace(true);
    }

    fn reload(&self) {
        let next = *RELOAD_HISTORY.borrow() + 1;
        RELOAD_HISTORY.send_replace(next);
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(fallback))
}

pub fn config_home() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

pub fn data_home() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share")
}

pub fn state_home() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state")
}

pub fn config_dir() -> PathBuf {
    config_home().join("maprisma-screenshot")
}

pub fn data_dir() -> PathBuf {
    data_home().join("maprisma-screenshot")
}

pub fn prefs_path() -> PathBuf {
    config_dir().join("settings.json")
}

pub fn default_pictures_dir() -> PathBuf {
    let base = std::env::var_os("XDG_PICTURES_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("Pictures"));
    base.join("Maprisma Screenshot")
}

/// Atomic tmp + rename in the same directory; creates parent directories if missing.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    write_atomic_mode(path, data, None)
}

/// Atomic tmp + rename with optional Unix permissions (e.g. `Some(0o600)` for private data).
pub fn write_atomic_mode(path: &Path, data: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("missing parent directory"))?;
    if !dir.exists() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        if mode.is_some() {
            builder.mode(0o700);
        }
        builder.create(dir)?;
    }

    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".{}.{}.{serial}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
    ));

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    if let Some(m) = mode {
        opts.mode(m);
    }
    let mut file = opts.open(&tmp)?;
    if let Err(e) = file.write_all(data).and_then(|_| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Some(m) = mode {
        let _ = file.set_permissions(std::fs::Permissions::from_mode(m));
    }
    drop(file);

    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Persisted user preferences in `~/.config/maprisma-screenshot/settings.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppPrefs {
    pub language: String,
    pub ocr_language: String,
    pub delay_secs: u8,
    pub auto_copy_image: bool,
    pub auto_copy_ocr: bool,
    pub hide_on_capture: bool,
    pub max_history: usize,
    pub corners: String,
    pub skin: String,
    pub ask_ai_enabled: bool,
    pub save_dir: Option<String>,
    pub window_size: Option<Value>,
    pub window_position: Option<Value>,
}

impl Default for AppPrefs {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            ocr_language: "eng+deu".into(),
            delay_secs: 0,
            auto_copy_image: true,
            auto_copy_ocr: true,
            hide_on_capture: true,
            max_history: 40,
            corners: "desktop".into(),
            skin: "native".into(),
            ask_ai_enabled: true,
            save_dir: None,
            window_size: None,
            window_position: None,
        }
    }
}

impl AppPrefs {
    pub fn effective_save_dir(&self) -> PathBuf {
        self.save_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_pictures_dir)
    }
}

/// Acquire an exclusive advisory flock on `<path>.lock` while running `f`.
pub fn with_file_lock<T>(path: &Path, f: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
    use std::os::unix::io::AsRawFd;

    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("missing parent directory"))?;
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
    }
    let lock_path = dir.join(format!(
        ".{}.lock",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    // SAFETY: `lock_file` holds a valid open file descriptor for the duration of this scope.
    let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let res = f();
    // SAFETY: unlocking the same valid descriptor before drop.
    unsafe {
        let _ = libc::flock(lock_file.as_raw_fd(), libc::LOCK_UN);
    }
    res
}

pub fn load_prefs_from(path: &Path) -> AppPrefs {
    let Ok(bytes) = std::fs::read(path) else {
        return AppPrefs::default();
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
        return AppPrefs::default();
    };
    let mut prefs = AppPrefs::default();
    if let Some(s) = map.get("language").and_then(Value::as_str)
        && (s == "auto" || i18n::LANGUAGES.contains(&s))
    {
        prefs.language = s.to_string();
    }
    if let Some(s) = map.get("ocr_language").and_then(Value::as_str)
        && ocr::is_valid_lang_spec(s)
    {
        prefs.ocr_language = s.to_string();
    }
    if let Some(n) = map.get("delay_secs").and_then(Value::as_u64)
        && let Ok(sec) = u8::try_from(n)
        && DELAY_OPTIONS.contains(&sec)
    {
        prefs.delay_secs = sec;
    }
    if let Some(b) = map.get("auto_copy_image").and_then(Value::as_bool) {
        prefs.auto_copy_image = b;
    }
    if let Some(b) = map.get("auto_copy_ocr").and_then(Value::as_bool) {
        prefs.auto_copy_ocr = b;
    }
    if let Some(b) = map.get("hide_on_capture").and_then(Value::as_bool) {
        prefs.hide_on_capture = b;
    }
    if let Some(n) = map.get("max_history").and_then(Value::as_u64) {
        prefs.max_history = (n as usize).clamp(5, 200);
    }
    if let Some(s) = map.get("corners").and_then(Value::as_str) {
        prefs.corners = maprisma_kit::corners::normalize(s).into();
    }
    if let Some(s) = map.get("skin").and_then(Value::as_str) {
        prefs.skin = maprisma_kit::skin::normalize(s).into();
    }
    if let Some(b) = map.get("ask_ai_enabled").and_then(Value::as_bool) {
        prefs.ask_ai_enabled = b;
    }
    if let Some(s) = map.get("save_dir").and_then(Value::as_str) {
        prefs.save_dir = Some(s.to_string());
    }
    if let Some(v) = map.get("window_size") {
        prefs.window_size = Some(v.clone());
    }
    if let Some(v) = map.get("window_position") {
        prefs.window_position = Some(v.clone());
    }
    prefs
}

pub fn load_prefs() -> AppPrefs {
    load_prefs_from(&prefs_path())
}

pub fn save_prefs_to(path: &Path, prefs: &AppPrefs) -> std::io::Result<()> {
    with_file_lock(path, || {
        let json = serde_json::to_vec_pretty(prefs)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        write_atomic_mode(path, &json, Some(0o600))
    })
}

pub fn save_prefs(prefs: &AppPrefs) -> std::io::Result<()> {
    save_prefs_to(&prefs_path(), prefs)
}

/// Save a single top-level key in settings.json without clobbering other fields.
pub fn save_pref_key(key: &str, value: Value) -> std::io::Result<()> {
    let path = prefs_path();
    with_file_lock(&path, || {
        let mut obj = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        obj.insert(key.to_string(), value);
        let data = serde_json::to_vec_pretty(&Value::Object(obj))
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        write_atomic_mode(&path, &data, Some(0o600))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_round_trip() {
        let dir = std::env::temp_dir().join(format!("maprisma-screenshot-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");

        let mut prefs = AppPrefs::default();
        prefs.ocr_language = "deu".into();
        prefs.delay_secs = 2;
        prefs.skin = "zen".into();
        save_prefs_to(&path, &prefs).unwrap();

        let loaded = load_prefs_from(&path);
        assert_eq!(loaded.ocr_language, "deu");
        assert_eq!(loaded.delay_secs, 2);
        assert_eq!(loaded.skin, "zen");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prefs_clamps_invalid_values() {
        let dir = std::env::temp_dir().join(format!("maprisma-screenshot-clamp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"delay_secs": 99, "max_history": 1, "skin": "bogus", "corners": "weird"}"#).unwrap();

        let loaded = load_prefs_from(&path);
        assert_eq!(loaded.delay_secs, 0);
        assert_eq!(loaded.max_history, 5);
        assert_eq!(loaded.skin, "native");
        assert_eq!(loaded.corners, "desktop");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prefs_bad_single_field_preserves_other_valid_fields() {
        let dir = std::env::temp_dir().join(format!("maprisma-screenshot-partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{"delay_secs": "not-a-number", "ocr_language": "deu", "skin": "cozy", "auto_copy_image": false}"#,
        )
        .unwrap();

        let loaded = load_prefs_from(&path);
        assert_eq!(loaded.delay_secs, 0);
        assert_eq!(loaded.ocr_language, "deu");
        assert_eq!(loaded.skin, "cozy");
        assert!(!loaded.auto_copy_image);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
