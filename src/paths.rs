//! The per-user folders the widget keeps its files in.

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_with(path, |tmp| std::fs::write(tmp, bytes))
}

/// Avoid allocating another copy of a large scanner cache just to save it.
pub fn write_json_atomic(path: &Path, value: &impl serde::Serialize) -> std::io::Result<()> {
    write_atomic_with(path, |tmp| {
        let mut writer = BufWriter::with_capacity(64 * 1024, std::fs::File::create(tmp)?);
        serde_json::to_writer(&mut writer, value)?;
        writer.flush()
    })
}

/// Writes beside `path` and renames the result into place, so a crash or a
/// second process saving at the same time never leaves a half-written file.
fn write_atomic_with(
    path: &Path,
    write: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    write(&tmp)
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

/// Keep scanner tests independent of HOME and Windows known folders.
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(root) = crate::log_tests::home() {
        return Some(root);
    }
    std::env::home_dir()
}

/// Settings: `%APPDATA%` on Windows, `~/Library/Application Support` on macOS.
pub fn config_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        known_folder(KnownFolder::RoamingAppData)
    } else if cfg!(target_os = "macos") {
        Some(std::env::home_dir()?.join("Library/Application Support"))
    } else {
        env_dir("XDG_CONFIG_HOME").or_else(|| Some(std::env::home_dir()?.join(".config")))
    }
}

/// App data that should roam with the user; the same folder as settings on
/// Windows and macOS.
pub fn data_dir() -> Option<PathBuf> {
    if cfg!(any(windows, target_os = "macos")) {
        config_dir()
    } else {
        env_dir("XDG_DATA_HOME").or_else(|| Some(std::env::home_dir()?.join(".local/share")))
    }
}

/// App data kept on this machine: `%LOCALAPPDATA%` on Windows, the same folder
/// as settings on macOS.
pub fn data_local_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(root) = crate::log_tests::home() {
        return Some(root.join("data"));
    }
    if cfg!(windows) {
        known_folder(KnownFolder::LocalAppData)
    } else {
        data_dir()
    }
}

/// Files that can be rebuilt: `%LOCALAPPDATA%` on Windows, `~/Library/Caches`
/// on macOS.
pub fn cache_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(root) = crate::log_tests::home() {
        return Some(root.join("cache"));
    }
    if cfg!(windows) {
        known_folder(KnownFolder::LocalAppData)
    } else if cfg!(target_os = "macos") {
        Some(std::env::home_dir()?.join("Library/Caches"))
    } else {
        env_dir("XDG_CACHE_HOME").or_else(|| Some(std::env::home_dir()?.join(".cache")))
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
enum KnownFolder {
    RoamingAppData,
    LocalAppData,
}

/// Asks Windows where the folder is, rather than trusting `%APPDATA%` and
/// `%LOCALAPPDATA%`, which a launcher can change or leave out.
#[cfg(windows)]
fn known_folder(folder: KnownFolder) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    };
    let id = match folder {
        KnownFolder::RoamingAppData => FOLDERID_RoamingAppData,
        KnownFolder::LocalAppData => FOLDERID_LocalAppData,
    };
    let mut path = std::ptr::null_mut();
    // SAFETY: on success Windows hands back a NUL-terminated string, which is
    // copied and then freed; on failure it must be freed too (it may be null).
    unsafe {
        let status =
            SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT as u32, std::ptr::null_mut(), &mut path);
        let found = (status == 0).then(|| {
            let len = (0..).take_while(|&i| *path.add(i) != 0).count();
            PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(
                path, len,
            )))
        });
        CoTaskMemFree(path.cast());
        found
    }
}

#[cfg(not(windows))]
fn known_folder(_folder: KnownFolder) -> Option<PathBuf> {
    None
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}
