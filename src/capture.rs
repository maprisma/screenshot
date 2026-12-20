//! Wayland screenshot capture, clipboard integration, and persistent screenshot history.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use maprisma_kit::desktop::Desktop;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_HISTORY_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_ENTRY_OCR_BYTES: usize = 128 * 1024;
const SLURP_TIMEOUT: Duration = Duration::from_secs(120);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(30);
const HYPRCTL_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    Region,
    Full,
    Window,
}

impl CaptureMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Region => "region",
            Self::Full => "full",
            Self::Window => "window",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "region" => Some(Self::Region),
            "full" => Some(Self::Full),
            "window" => Some(Self::Window),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenshotEntry {
    pub id: String,
    pub path: String,
    pub timestamp: u64,
    pub mode: CaptureMode,
    pub width: u32,
    pub height: u32,
    pub size_bytes: u64,
    pub ocr_text: Option<String>,
    pub ocr_lang: Option<String>,
    pub pinned: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScreenshotHistory {
    pub entries: Vec<ScreenshotEntry>,
}

impl ScreenshotHistory {
    pub fn load() -> Self {
        Self::load_from(&crate::data_dir())
    }

    pub fn load_from(dir: &Path) -> Self {
        let path = dir.join("history.json");
        let Ok(bytes) = read_regular_file_bounded(&path, MAX_HISTORY_BYTES) else {
            return Self::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&crate::data_dir())
    }

    pub fn save_to(&self, dir: &Path) -> std::io::Result<()> {
        let path = dir.join("history.json");
        let mut json = serde_json::to_vec_pretty(self)
            .map_err(|e| std::io::Error::other(e.to_string()))?;

        if (json.len() as u64) > MAX_HISTORY_BYTES {
            let mut trimmed = self.clone();
            while (json.len() as u64) > MAX_HISTORY_BYTES {
                if let Some(entry) = trimmed
                    .entries
                    .iter_mut()
                    .rev()
                    .find(|e| !e.pinned && e.ocr_text.is_some())
                {
                    entry.ocr_text = None;
                } else if let Some(pos) = trimmed.entries.iter().rposition(|e| !e.pinned) {
                    trimmed.entries.remove(pos);
                } else if let Some(entry) = trimmed
                    .entries
                    .iter_mut()
                    .rev()
                    .find(|e| e.ocr_text.is_some())
                {
                    entry.ocr_text = None;
                } else if !trimmed.entries.is_empty() {
                    trimmed.entries.pop();
                } else {
                    break;
                }
                json = serde_json::to_vec_pretty(&trimmed)
                    .map_err(|e| std::io::Error::other(e.to_string()))?;
            }
        }

        crate::write_atomic_mode(&path, &json, Some(0o600))
    }

    /// Acquires an exclusive advisory `flock` on `<data_dir>/history.json.lock`, loads history,
    /// runs `f`, saves history, and releases the lock.
    pub fn mutate<F, R>(f: F) -> std::io::Result<R>
    where
        F: FnOnce(&mut Self) -> R,
    {
        Self::mutate_in(&crate::data_dir(), f)
    }

    /// Acquires an exclusive advisory `flock` on `<dir>/history.json.lock`, loads history from
    /// `dir`, runs `f`, saves history to `dir`, and releases the lock.
    pub fn mutate_in<F, R>(dir: &Path, f: F) -> std::io::Result<R>
    where
        F: FnOnce(&mut Self) -> R,
    {
        let _lock = acquire_history_lock(dir)?;
        let mut history = Self::load_from(dir);
        let result = f(&mut history);
        history.save_to(dir)?;
        Ok(result)
    }

    /// Inserts `entry` at the front, preserving pinned entries and pruning oldest unpinned
    /// entries beyond `max`.
    pub fn add(&mut self, mut entry: ScreenshotEntry, max: usize) {
        if let Some(text) = entry.ocr_text.take() {
            entry.ocr_text = Some(truncate_utf8_bytes(text, MAX_ENTRY_OCR_BYTES));
        }
        self.entries.retain(|e| e.id != entry.id);
        self.entries.insert(0, entry);
        while self.entries.len() > max {
            let Some(pos) = self.entries.iter().rposition(|e| !e.pinned) else {
                break;
            };
            self.entries.remove(pos);
        }
    }

    pub fn update_ocr(&mut self, id: &str, text: String, lang: String) -> bool {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.ocr_text = Some(truncate_utf8_bytes(text, MAX_ENTRY_OCR_BYTES));
            entry.ocr_lang = Some(lang);
            true
        } else {
            false
        }
    }

    pub fn toggle_pin(&mut self, id: &str) -> bool {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.pinned = !entry.pinned;
            true
        } else {
            false
        }
    }

    /// Removes the entry with `id`. When `remove_file` is true, safely removes the backing file
    /// only if it is an existing regular file (never following symlinks) and either lives inside
    /// `default_pictures_dir()` or has an image extension.
    pub fn delete(&mut self, id: &str, remove_file: bool) -> bool {
        let Some(pos) = self.entries.iter().position(|e| e.id == id) else {
            return false;
        };
        let entry = self.entries.remove(pos);
        if remove_file {
            let file_path = PathBuf::from(&entry.path);
            if is_safe_screenshot_file(&file_path) {
                let _ = std::fs::remove_file(&file_path);
            }
        }
        true
    }

    pub fn get(&self, id: &str) -> Option<&ScreenshotEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn latest(&self) -> Option<&ScreenshotEntry> {
        self.entries.first()
    }
}

struct HistoryLock(File);

impl Drop for HistoryLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;

        // SAFETY: `self.0` holds a valid open file descriptor.
        unsafe {
            let _ = libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn acquire_history_lock(dir: &Path) -> std::io::Result<HistoryLock> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;

    if !dir.exists() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
    }
    let lock_path = dir.join("history.json.lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)?;
    loop {
        // SAFETY: `file` holds a valid open file descriptor.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc == 0 {
            return Ok(HistoryLock(file));
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn truncate_utf8_bytes(mut s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s
}

/// Returns `true` only if `path` is an existing regular image file (not a symlink) inside either
/// `default_pictures_dir()` or the user's configured `effective_save_dir()`.
pub fn is_safe_screenshot_file(path: &Path) -> bool {
    is_safe_screenshot_file_in(
        path,
        &[
            crate::default_pictures_dir(),
            crate::load_prefs().effective_save_dir(),
        ],
    )
}

fn is_safe_screenshot_file_in(path: &Path, allowed_dirs: &[PathBuf]) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    let is_image_ext = matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp")
    );
    if !is_image_ext {
        return false;
    }

    let Ok(canon_file) = std::fs::canonicalize(path) else {
        return false;
    };

    allowed_dirs.iter().any(|dir| {
        std::fs::canonicalize(dir)
            .map(|canon_dir| canon_file.starts_with(&canon_dir))
            .unwrap_or(false)
    })
}

/// Safely reads a regular file with `O_NONBLOCK | O_NOCTTY | O_CLOEXEC` up to `max_bytes`.
pub fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    if meta.len() > max_bytes {
        return Err("file exceeds size limit".into());
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > max_bytes {
        return Err("file exceeds size limit".into());
    }
    Ok(buf)
}

#[derive(Debug, Clone)]
pub struct CaptureRequest {
    pub mode: CaptureMode,
    pub delay_secs: u8,
    pub run_ocr: bool,
    pub ocr_lang: String,
    pub copy_image: bool,
    pub copy_ocr_text: bool,
    pub save_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct CaptureOutcome {
    pub entry: ScreenshotEntry,
    pub image_copied: bool,
    pub ocr_copied: bool,
    pub ocr_error: Option<String>,
}

/// Copies UTF-8 text to the Wayland clipboard using `wl-clipboard-rs` with `wl-copy` fallback.
pub fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    use wl_clipboard_rs::copy::{MimeType, Options, Source};

    if Options::new()
        .copy(Source::Bytes(text.as_bytes().into()), MimeType::Text)
        .is_ok()
    {
        return Ok(());
    }
    spawn_wl_copy(&[], text.as_bytes())
}

/// Copies PNG bytes to the Wayland clipboard using `wl-clipboard-rs` with `wl-copy` fallback.
pub fn copy_png_to_clipboard(png_bytes: &[u8]) -> Result<(), String> {
    use wl_clipboard_rs::copy::{MimeType, Options, Source};

    if Options::new()
        .copy(
            Source::Bytes(png_bytes.into()),
            MimeType::Specific("image/png".into()),
        )
        .is_ok()
    {
        return Ok(());
    }
    spawn_wl_copy(&["--type", "image/png"], png_bytes)
}

/// Spawns `wl-copy` without inheriting stdout/stderr so its background daemon never blocks us.
fn spawn_wl_copy(args: &[&str], data: &[u8]) -> Result<(), String> {
    let mut child = Command::new("wl-copy")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to launch wl-copy: {e}"))?;

    let (tx, rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
    if let Some(mut stdin) = child.stdin.take() {
        let payload = data.to_vec();
        std::thread::spawn(move || {
            let res = stdin.write_all(&payload);
            drop(stdin);
            let _ = tx.send(res);
        });
    } else {
        let _ = tx.send(Ok(()));
    }

    // Enforce the 500 ms deadline cleanly for both stdin writing and immediate failure detection.
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut write_done = false;

    loop {
        if !write_done {
            match rx.try_recv() {
                Ok(Ok(())) => {
                    write_done = true;
                }
                Ok(Err(e)) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("Failed to write clipboard data to wl-copy: {e}"));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("Clipboard writer thread terminated unexpectedly".into());
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(format!("wl-copy exited with status {status}"));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    if !write_done {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("Timed out writing clipboard data to wl-copy".into());
                    }
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Failed waiting for wl-copy: {e}"));
            }
        }
    }
}

/// Parses `hyprctl activewindow -j` JSON into a `grim` geometry string `"x,y wxh"`.
pub fn parse_hypr_active_window_geometry(json_bytes: &[u8]) -> Option<String> {
    let val: Value = serde_json::from_slice(json_bytes).ok()?;
    let at = val.get("at")?.as_array()?;
    let size = val.get("size")?.as_array()?;
    if at.len() < 2 || size.len() < 2 {
        return None;
    }
    let x = at[0].as_i64()?;
    let y = at[1].as_i64()?;
    let w = size[0].as_i64()?;
    let h = size[1].as_i64()?;
    if w <= 0 || h <= 0 {
        return None;
    }
    Some(format!("{x},{y} {w}x{h}"))
}

fn find_executable(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if let Ok(meta) = std::fs::metadata(&candidate)
            && meta.is_file()
            && (meta.permissions().mode() & 0o111 != 0)
        {
            return Some(candidate);
        }
    }
    None
}

fn has_tool(name: &str) -> bool {
    find_executable(name).is_some()
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Converts days since 1970-01-01 (Howard Hinnant's algorithm) into `(year, month, day)`.
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year as i32, m as u32, d as u32)
}

fn format_utc_stamp(epoch_secs: u64) -> String {
    let days = (epoch_secs / 86_400) as i64;
    let rem = epoch_secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}-{hour:02}{min:02}{sec:02}")
}

fn make_unique_screenshot_path(save_dir: &Path, mode: CaptureMode) -> (String, PathBuf, u64) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let ts = dur.as_secs();
    let ms = dur.subsec_millis();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed) % 1000;
    let stamp = format_utc_stamp(ts);
    let id = format!("{stamp}-{}-{ms:03}{seq:03}", mode.as_str());
    let filename = format!("screenshot-{id}.png");
    (id, save_dir.join(filename), ts)
}

fn ensure_dir_0700(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;

    if !dir.exists() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(dir)
            .map_err(|e| format!("Failed to create directory {}: {e}", dir.display()))?;
    }
    Ok(())
}

fn run_slurp() -> Result<String, String> {
    let out = maprisma_kit::cmd::run_bounded_output("slurp", &[], SLURP_TIMEOUT, 1024, 4096)
        .ok_or_else(|| "slurp failed to launch or timed out".to_string())?;
    if !out.status.success() {
        return Err("Selection cancelled".into());
    }
    let geom = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if geom.is_empty() {
        return Err("Selection cancelled".into());
    }
    Ok(geom)
}

fn capture_with_grim(mode: CaptureMode, out_path: &str) -> Result<(), String> {
    match mode {
        CaptureMode::Region => {
            let geom = run_slurp()?;
            run_capture_cmd("grim", &["-g", &geom, out_path])
        }
        CaptureMode::Full => run_capture_cmd("grim", &[out_path]),
        CaptureMode::Window => {
            let geom = maprisma_kit::cmd::run_bounded_output(
                "hyprctl",
                &["activewindow", "-j"],
                HYPRCTL_TIMEOUT,
                64 * 1024,
                8 * 1024,
            )
            .filter(|o| o.status.success())
            .and_then(|o| parse_hypr_active_window_geometry(&o.stdout));

            let geom = match geom {
                Some(g) => g,
                None => run_slurp()?,
            };
            run_capture_cmd("grim", &["-g", &geom, out_path])
        }
    }
}

fn capture_with_spectacle(mode: CaptureMode, out_path: &str) -> Result<(), String> {
    let mode_flag = match mode {
        CaptureMode::Region => "-r",
        CaptureMode::Full => "-f",
        CaptureMode::Window => "-a",
    };
    let timeout = if mode == CaptureMode::Region {
        SLURP_TIMEOUT
    } else {
        CAPTURE_TIMEOUT
    };
    let out = maprisma_kit::cmd::run_bounded_output(
        "spectacle",
        &["-b", "-n", mode_flag, "-o", out_path],
        timeout,
        16 * 1024,
        16 * 1024,
    )
    .ok_or_else(|| "spectacle failed to launch or timed out".to_string())?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if mode == CaptureMode::Region && !Path::new(out_path).exists() {
            return Err("Selection cancelled".into());
        }
        return Err(if stderr.is_empty() {
            format!("spectacle exited with status {}", out.status)
        } else {
            format!("spectacle failed: {stderr}")
        });
    }
    Ok(())
}

fn is_gnome_env(current: &str, session: &str) -> bool {
    let has_gnome = |s: &str| {
        s.split(':')
            .map(|part| part.trim().to_ascii_uppercase())
            .any(|part| part == "GNOME" || part.starts_with("GNOME-"))
    };
    has_gnome(current) || (current.trim().is_empty() && has_gnome(session))
}

fn is_gnome_session() -> bool {
    let current = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let session = format!(
        "{}:{}",
        std::env::var("XDG_SESSION_DESKTOP").unwrap_or_default(),
        std::env::var("DESKTOP_SESSION").unwrap_or_default()
    );
    is_gnome_env(&current, &session)
}

fn file_uri_to_path(uri: &str) -> Result<PathBuf, String> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let raw = uri
        .strip_prefix("file://localhost")
        .or_else(|| uri.strip_prefix("file://"))
        .ok_or_else(|| format!("Unsupported portal screenshot URI: {uri}"))?;
    if !raw.starts_with('/') {
        return Err(format!("Portal screenshot URI is not an absolute path: {uri}"));
    }
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            decoded.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    Ok(PathBuf::from(OsString::from_vec(decoded)))
}

fn capture_with_portal(mode: CaptureMode, out_path: &Path) -> Result<(), String> {
    let out_path = out_path.to_path_buf();
    let interactive = mode != CaptureMode::Full;
    let timeout = if interactive {
        SLURP_TIMEOUT
    } else {
        CAPTURE_TIMEOUT
    };
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("Failed to start portal runtime: {e}"))?;
        rt.block_on(async move {
            tokio::time::timeout(timeout, capture_with_portal_async(interactive, &out_path))
                .await
                .map_err(|_| "xdg-desktop-portal screenshot timed out".to_string())?
        })
    })
    .join()
    .map_err(|_| "Portal screenshot thread panicked".to_string())?
}

async fn capture_with_portal_async(interactive: bool, out_path: &Path) -> Result<(), String> {
    use std::collections::HashMap;
    use std::pin::Pin;
    use zbus::export::futures_core::Stream;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    static PORTAL_SEQ: AtomicU64 = AtomicU64::new(1);
    let token = format!(
        "maprisma_{}_{}",
        std::process::id(),
        PORTAL_SEQ.fetch_add(1, Ordering::Relaxed)
    );

    let conn = zbus::Connection::session()
        .await
        .map_err(|e| format!("D-Bus session connection failed: {e}"))?;

    let unique = conn
        .unique_name()
        .ok_or_else(|| "D-Bus connection has no unique name".to_string())?;
    let sender = unique.as_str().trim_start_matches(':').replace('.', "_");
    let req_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");

    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.portal.Desktop")
        .and_then(|b| b.path(req_path.as_str()))
        .and_then(|b| b.interface("org.freedesktop.portal.Request"))
        .and_then(|b| b.member("Response"))
        .map_err(|e| format!("Invalid portal match rule: {e}"))?
        .build();

    let mut stream = zbus::MessageStream::for_match_rule(rule, &conn, Some(4))
        .await
        .map_err(|e| format!("Failed to subscribe to portal response: {e}"))?;

    let proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Screenshot",
    )
    .await
    .map_err(|e| format!("Failed to create portal screenshot proxy: {e}"))?;

    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("interactive", Value::from(interactive));

    let _: OwnedObjectPath = proxy
        .call("Screenshot", &("", options))
        .await
        .map_err(|e| format!("Portal Screenshot call failed: {e}"))?;

    let msg = std::future::poll_fn(|cx| Pin::new(&mut stream).poll_next(cx))
        .await
        .ok_or_else(|| "Portal response stream ended unexpectedly".to_string())?
        .map_err(|e| format!("Portal response error: {e}"))?;

    let (code, results): (u32, HashMap<String, OwnedValue>) = msg
        .body()
        .deserialize()
        .map_err(|e| format!("Invalid portal response payload: {e}"))?;

    match code {
        0 => {
            let uri_val = results
                .get("uri")
                .ok_or_else(|| "Portal response missing screenshot uri".to_string())?;
            let uri: &str = uri_val
                .downcast_ref()
                .map_err(|_| "Portal screenshot uri is not a string".to_string())?;
            let src = file_uri_to_path(uri)?;
            if src != out_path {
                if std::fs::rename(&src, out_path).is_err() {
                    std::fs::copy(&src, out_path).map_err(|e| {
                        format!("Failed to copy portal screenshot to {}: {e}", out_path.display())
                    })?;
                    let _ = std::fs::remove_file(&src);
                }
            }
            Ok(())
        }
        1 => Err("Selection cancelled".into()),
        _ => Err(format!("Portal screenshot failed with status {code}")),
    }
}

fn capture_with_gnome_screenshot(mode: CaptureMode, out_path: &str) -> Result<(), String> {
    let mut args = Vec::new();
    match mode {
        CaptureMode::Region => args.push("-a"),
        CaptureMode::Window => args.push("-w"),
        CaptureMode::Full => {}
    }
    args.push("-f");
    args.push(out_path);
    run_capture_cmd("gnome-screenshot", &args)
}

fn capture_with_cosmic_screenshot(
    mode: CaptureMode,
    save_dir: &Path,
    out_path: &Path,
) -> Result<(), String> {
    let save_dir_str = save_dir
        .to_str()
        .ok_or_else(|| "Save directory path is not valid UTF-8".to_string())?;
    let interactive = mode != CaptureMode::Full;
    let interactive_flag = if interactive {
        "--interactive=true"
    } else {
        "--interactive=false"
    };
    let timeout = if interactive {
        SLURP_TIMEOUT
    } else {
        CAPTURE_TIMEOUT
    };
    let out = maprisma_kit::cmd::run_bounded_output(
        "cosmic-screenshot",
        &[interactive_flag, "--modal=false", "-s", save_dir_str],
        timeout,
        16 * 1024,
        16 * 1024,
    )
    .ok_or_else(|| "cosmic-screenshot failed to launch or timed out".to_string())?;
    let printed = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if interactive && printed.is_empty() && stderr.is_empty() {
            return Err("Selection cancelled".into());
        }
        return Err(if stderr.is_empty() {
            format!("cosmic-screenshot exited with status {}", out.status)
        } else {
            format!("cosmic-screenshot failed: {stderr}")
        });
    }
    if printed.is_empty() {
        if interactive {
            return Err("Selection cancelled".into());
        }
        return Err("cosmic-screenshot did not return a file path".into());
    }
    let src = PathBuf::from(&printed);
    if !src.is_file() {
        if interactive {
            return Err("Selection cancelled".into());
        }
        return Err(format!(
            "cosmic-screenshot did not produce file {}",
            src.display()
        ));
    }
    if src != out_path {
        std::fs::rename(&src, out_path)
            .map_err(|e| format!("Failed to move screenshot to {}: {e}", out_path.display()))?;
    }
    Ok(())
}

fn run_capture_cmd(program: &str, args: &[&str]) -> Result<(), String> {
    let out =
        maprisma_kit::cmd::run_bounded_output(program, args, CAPTURE_TIMEOUT, 16 * 1024, 16 * 1024)
            .ok_or_else(|| format!("{program} failed to launch or timed out"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("{program} exited with status {}", out.status)
        } else {
            format!("{program} failed: {stderr}")
        });
    }
    Ok(())
}

/// Captures a screenshot according to `req`, copies to clipboard and runs OCR as requested,
/// and records the result in `ScreenshotHistory`.
pub fn capture_now(req: &CaptureRequest) -> Result<CaptureOutcome, String> {
    use std::os::unix::fs::PermissionsExt;

    if req.delay_secs > 0 {
        std::thread::sleep(Duration::from_secs(u64::from(req.delay_secs)));
    }

    ensure_dir_0700(&req.save_dir)?;
    let (id, out_path, timestamp) = make_unique_screenshot_path(&req.save_dir, req.mode);
    let out_path_str = out_path
        .to_str()
        .ok_or_else(|| "Output path is not valid UTF-8".to_string())?;

    let desk = maprisma_kit::desktop::desktop();
    let capture_res = match desk {
        Desktop::Hyprland => {
            if has_tool("grim") {
                capture_with_grim(req.mode, out_path_str)
            } else if has_tool("spectacle") {
                capture_with_spectacle(req.mode, out_path_str)
            } else {
                Err("No screenshot backend found (install `grim` + `slurp`).".into())
            }
        }
        Desktop::Kde => {
            if has_tool("spectacle") {
                capture_with_spectacle(req.mode, out_path_str)
            } else if has_tool("grim") {
                capture_with_grim(req.mode, out_path_str)
            } else {
                Err("No screenshot backend found (install `spectacle` or `grim`).".into())
            }
        }
        Desktop::Cosmic | Desktop::Other => {
            if is_gnome_session() {
                match capture_with_portal(req.mode, &out_path) {
                    Ok(()) => Ok(()),
                    Err(err) if err == "Selection cancelled" => Err(err),
                    Err(err) if has_tool("gnome-screenshot") => {
                        capture_with_gnome_screenshot(req.mode, out_path_str)
                            .map_err(|fb| format!("{err}; gnome-screenshot fallback failed: {fb}"))
                    }
                    Err(err) => Err(err),
                }
            } else if has_tool("grim") && (req.mode == CaptureMode::Full || has_tool("slurp")) {
                capture_with_grim(req.mode, out_path_str)
            } else if has_tool("spectacle") {
                capture_with_spectacle(req.mode, out_path_str)
            } else if has_tool("cosmic-screenshot") {
                capture_with_cosmic_screenshot(req.mode, &req.save_dir, &out_path)
            } else if has_tool("gnome-screenshot") {
                capture_with_gnome_screenshot(req.mode, out_path_str)
            } else {
                Err(
                    "No supported screenshot backend found (install `grim`+`slurp`, `spectacle`, `cosmic-screenshot`, or `gnome-screenshot`)."
                        .into(),
                )
            }
        }
    };

    if let Err(err) = capture_res {
        let _ = std::fs::remove_file(&out_path);
        return Err(err);
    }

    let png_bytes = read_regular_file_bounded(&out_path, 64 * 1024 * 1024).map_err(|e| {
        let _ = std::fs::remove_file(&out_path);
        format!("Captured screenshot could not be read: {e}")
    })?;

    let (width, height) = image::image_dimensions(&out_path).map_err(|e| {
        let _ = std::fs::remove_file(&out_path);
        format!("Captured file is not a valid image: {e}")
    })?;

    if let Ok(file) = File::open(&out_path) {
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }

    let size_bytes = png_bytes.len() as u64;

    let mut image_copied = if req.copy_image {
        copy_png_to_clipboard(&png_bytes).is_ok()
    } else {
        false
    };

    let mut ocr_text = None;
    let mut ocr_lang = None;
    let mut ocr_copied = false;
    let mut ocr_error = None;

    if req.run_ocr {
        match crate::ocr::run_ocr(&out_path, &req.ocr_lang) {
            Ok(res) => {
                if req.copy_ocr_text && !res.text.is_empty() {
                    ocr_copied = copy_text_to_clipboard(&res.text).is_ok();
                    if ocr_copied {
                        image_copied = false;
                    }
                }
                ocr_text = Some(res.text);
                ocr_lang = Some(res.language);
            }
            Err(err) => {
                ocr_error = Some(err);
            }
        }
    }

    let entry = ScreenshotEntry {
        id,
        path: out_path_str.to_string(),
        timestamp,
        mode: req.mode,
        width,
        height,
        size_bytes,
        ocr_text,
        ocr_lang,
        pinned: false,
    };

    let prefs = crate::load_prefs();
    let _ = ScreenshotHistory::mutate(|history| {
        history.add(entry.clone(), prefs.max_history);
    });

    Ok(CaptureOutcome {
        entry,
        image_copied,
        ocr_copied,
        ocr_error,
    })
}

/// Opens a folder or file in the user's desktop file manager via `xdg-open`.
pub fn open_folder(path: &Path) -> Result<(), String> {
    Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to launch xdg-open: {e}"))?;
    Ok(())
}

/// Formats a Unix epoch timestamp (seconds) as a compact human-readable relative time.
pub fn relative_time(ts: u64) -> String {
    relative_time_from(ts, now_unix_secs())
}

fn relative_time_from(ts: u64, now: u64) -> String {
    let diff = now.saturating_sub(ts);
    if diff < 10 {
        "just now".into()
    } else if diff < 60 {
        format!("{diff}s ago")
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

/// Formats a byte size into a compact human-readable string (B, KiB, MiB, GiB).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MIB {
        format!("{:.1} KiB", bytes as f64 / KIB)
    } else if (bytes as f64) < GIB {
        format!("{:.1} MiB", bytes as f64 / MIB)
    } else {
        format!("{:.2} GiB", bytes as f64 / GIB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(id: &str, path: &str, pinned: bool) -> ScreenshotEntry {
        ScreenshotEntry {
            id: id.into(),
            path: path.into(),
            timestamp: 1_700_000_000,
            mode: CaptureMode::Region,
            width: 800,
            height: 600,
            size_bytes: 12_345,
            ocr_text: None,
            ocr_lang: None,
            pinned,
        }
    }

    #[test]
    fn capture_mode_round_trip() {
        for mode in [CaptureMode::Region, CaptureMode::Full, CaptureMode::Window] {
            assert_eq!(CaptureMode::from_str_opt(mode.as_str()), Some(mode));
        }
        assert_eq!(CaptureMode::from_str_opt(" REGION "), Some(CaptureMode::Region));
        assert_eq!(CaptureMode::from_str_opt("unknown"), None);
    }

    #[test]
    fn history_add_prune_pin_ocr_delete() {
        let mut hist = ScreenshotHistory::default();
        hist.add(sample_entry("1", "/tmp/a.png", true), 3);
        hist.add(sample_entry("2", "/tmp/b.png", false), 3);
        hist.add(sample_entry("3", "/tmp/c.png", false), 3);
        hist.add(sample_entry("4", "/tmp/d.png", false), 3);

        // Oldest unpinned ("2") must be pruned while pinned ("1") stays.
        let ids: Vec<&str> = hist.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["4", "3", "1"]);
        assert_eq!(hist.latest().map(|e| e.id.as_str()), Some("4"));

        assert!(hist.update_ocr("3", "hello".into(), "eng".into()));
        assert!(!hist.update_ocr("missing", "x".into(), "eng".into()));
        assert_eq!(hist.get("3").and_then(|e| e.ocr_text.as_deref()), Some("hello"));

        assert!(hist.toggle_pin("4"));
        assert!(hist.get("4").unwrap().pinned);

        assert!(hist.delete("3", false));
        assert!(!hist.delete("3", false));
        assert!(hist.get("3").is_none());
    }

    #[test]
    fn history_save_and_load_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "maprisma-screenshot-hist-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let mut hist = ScreenshotHistory::default();
        hist.add(sample_entry("abc", "/tmp/x.png", false), 10);
        hist.save_to(&dir).unwrap();

        let loaded = ScreenshotHistory::load_from(&dir);
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].id, "abc");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_hypr_active_window_geometry() {
        let ok = br#"{"at":[100,200],"size":[1280,720],"title":"Terminal"}"#;
        assert_eq!(
            parse_hypr_active_window_geometry(ok).as_deref(),
            Some("100,200 1280x720")
        );

        let zero = br#"{"at":[0,0],"size":[0,720]}"#;
        assert_eq!(parse_hypr_active_window_geometry(zero), None);

        let neg = br#"{"at":[0,0],"size":[800,-10]}"#;
        assert_eq!(parse_hypr_active_window_geometry(neg), None);

        assert_eq!(parse_hypr_active_window_geometry(b"{}"), None);
    }

    #[test]
    fn formats_bytes_and_relative_time() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MiB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GiB");

        assert_eq!(relative_time_from(1000, 1005), "just now");
        assert_eq!(relative_time_from(1000, 1045), "45s ago");
        assert_eq!(relative_time_from(1000, 1300), "5m ago");
        assert_eq!(relative_time_from(1000, 1000 + 7200), "2h ago");
        assert_eq!(relative_time_from(1000, 1000 + 172_800), "2d ago");
    }

    #[test]
    fn safe_screenshot_file_rejects_symlinks_and_outside_paths() {
        let base = std::env::temp_dir().join(format!(
            "maprisma-screenshot-safe-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let allowed = base.join("allowed");
        let outside = base.join("outside");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let good_png = allowed.join("shot.png");
        std::fs::write(&good_png, b"png").unwrap();

        let bad_txt = allowed.join("notes.txt");
        std::fs::write(&bad_txt, b"txt").unwrap();

        let outside_png = outside.join("other.png");
        std::fs::write(&outside_png, b"png").unwrap();

        let link_in_allowed = allowed.join("link.png");
        std::os::unix::fs::symlink(&good_png, &link_in_allowed).unwrap();

        assert!(is_safe_screenshot_file_in(
            &good_png,
            std::slice::from_ref(&allowed)
        ));
        assert!(!is_safe_screenshot_file_in(
            &bad_txt,
            std::slice::from_ref(&allowed)
        ));
        assert!(!is_safe_screenshot_file_in(
            &outside_png,
            std::slice::from_ref(&allowed)
        ));
        assert!(!is_safe_screenshot_file_in(
            &link_in_allowed,
            std::slice::from_ref(&allowed)
        ));

        // Public wrapper rejects paths outside default_pictures_dir/effective_save_dir and symlinks.
        assert!(!is_safe_screenshot_file(&outside_png));
        assert!(!is_safe_screenshot_file(&link_in_allowed));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn history_truncates_ocr_text_on_utf8_boundary() {
        // Multi-byte UTF-8 character ('ä' = 2 bytes): ensure truncation never splits a char.
        let huge = "ä".repeat(MAX_ENTRY_OCR_BYTES);
        assert!(huge.len() > MAX_ENTRY_OCR_BYTES);

        let mut hist = ScreenshotHistory::default();
        let mut entry = sample_entry("1", "/tmp/a.png", false);
        entry.ocr_text = Some(huge.clone());
        hist.add(entry, 10);

        let stored = hist.get("1").and_then(|e| e.ocr_text.as_deref()).unwrap();
        assert!(stored.len() <= MAX_ENTRY_OCR_BYTES);
        assert!(stored.len() >= MAX_ENTRY_OCR_BYTES - 3);
        assert!(stored.chars().all(|c| c == 'ä'));

        assert!(hist.update_ocr("1", huge, "deu".into()));
        let updated = hist.get("1").and_then(|e| e.ocr_text.as_deref()).unwrap();
        assert!(updated.len() <= MAX_ENTRY_OCR_BYTES);
        assert!(updated.chars().all(|c| c == 'ä'));
    }

    #[test]
    fn history_mutate_in_locks_and_persists() {
        let dir = std::env::temp_dir().join(format!(
            "maprisma-screenshot-mutate-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let count = ScreenshotHistory::mutate_in(&dir, |hist| {
            hist.add(sample_entry("m1", "/tmp/m1.png", false), 10);
            hist.entries.len()
        })
        .unwrap();
        assert_eq!(count, 1);
        assert!(dir.join("history.json.lock").exists());

        let count2 = ScreenshotHistory::mutate_in(&dir, |hist| {
            hist.add(sample_entry("m2", "/tmp/m2.png", true), 10);
            hist.entries.len()
        })
        .unwrap();
        assert_eq!(count2, 2);

        let loaded = ScreenshotHistory::load_from(&dir);
        let ids: Vec<&str> = loaded.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["m2", "m1"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gnome_env_detection_and_file_uri_decoding() {
        assert!(is_gnome_env("ubuntu:GNOME", ""));
        assert!(is_gnome_env("GNOME", ""));
        assert!(!is_gnome_env("COSMIC", "gnome"));
        assert!(is_gnome_env("", "gnome"));
        assert_eq!(
            file_uri_to_path("file:///tmp/Bildschirmfoto%20von%202026.png").unwrap(),
            PathBuf::from("/tmp/Bildschirmfoto von 2026.png")
        );
        assert_eq!(
            file_uri_to_path("file://localhost/tmp/shot.png").unwrap(),
            PathBuf::from("/tmp/shot.png")
        );
        assert!(file_uri_to_path("file://relative/a.png").is_err());
        assert!(file_uri_to_path("https://example.com/a.png").is_err());
    }
}
