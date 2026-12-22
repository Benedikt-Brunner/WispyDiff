//! The Claude Code CLI that the Claude desktop app downloads and keeps up to date for itself.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Its newest copy, if the app has one. Looked up for every run: an update removes older copies.
pub(super) fn cli() -> Option<PathBuf> {
    newest(&folder(std::env::var_os("HOME")?.as_ref(), std::env::var_os("XDG_CONFIG_HOME").as_deref()))
}

pub(super) fn folder(home: &Path, config_home: Option<&OsStr>) -> PathBuf {
    let config = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        config_home.filter(|c| !c.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".config"))
    };
    config.join("Claude/claude-code")
}

/// The app keeps `<version>/<build>/claude`; other releases have no build folder, and macOS wraps
/// the binary in a `claude.app`.
fn newest(folder: &Path) -> Option<PathBuf> {
    let versions = subfolders(folder).filter_map(|dir| {
        let version: Vec<u64> = dir.file_name()?.to_str()?.split('.').map(|n| n.parse().ok()).collect::<Option<_>>()?;
        let binary = std::iter::once(dir.clone())
            .chain(subfolders(&dir))
            .flat_map(|d| [d.join("claude"), d.join("claude.app/Contents/MacOS/claude")])
            .find(|b| is_executable(b))?;
        Some((version, binary))
    });
    versions.max().map(|(_, binary)| binary)
}

fn subfolders(dir: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir())
}

/// Whether a command named `name` is in one of `path`'s folders.
pub(super) fn on_path(name: &str, path: &OsStr) -> bool {
    std::env::split_paths(path).any(|dir| is_executable(&dir.join(name)))
}

fn is_executable(file: &Path) -> bool {
    let Ok(meta) = file.metadata() else { return false };
    #[cfg(unix)]
    let runs = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runs = true;
    meta.is_file() && runs
}
