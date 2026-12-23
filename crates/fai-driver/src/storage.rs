//! Process cache location shared by package restoration and native compilation.

use std::path::PathBuf;
use std::sync::Mutex;

/// An explicit cache-directory override (set by embedders/tests), taking
/// precedence over `$FAI_CACHE_DIR`. `None` (the default) falls back to the
/// environment and platform defaults.
static CACHE_DIR_OVERRIDE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Overrides the cache directory for this process (embedders/tests). `None`
/// restores the default (`$FAI_CACHE_DIR`, then the platform cache dir).
pub fn set_cache_dir(dir: Option<PathBuf>) {
    if let Ok(mut guard) = CACHE_DIR_OVERRIDE.lock() {
        *guard = dir;
    }
}

/// The cache root: an explicit override, else `$FAI_CACHE_DIR`, else the platform
/// user cache dir + `fai`, else `None` (caching disabled).
pub(crate) fn cache_dir() -> Option<PathBuf> {
    if let Ok(guard) = CACHE_DIR_OVERRIDE.lock()
        && let Some(dir) = guard.as_ref()
    {
        return Some(dir.clone());
    }
    if let Some(dir) = std::env::var_os("FAI_CACHE_DIR") {
        return Some(PathBuf::from(dir));
    }
    user_cache_root().map(|root| root.join("fai"))
}

/// The platform user cache directory (no extra dependency).
#[cfg(not(windows))]
fn user_cache_root() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        let path = PathBuf::from(xdg);
        if path.is_absolute() {
            return Some(path);
        }
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache"))
}

/// The platform user cache directory on Windows (`%LOCALAPPDATA%`).
#[cfg(windows)]
fn user_cache_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}
