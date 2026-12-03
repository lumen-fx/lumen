//! Lumen's directory under the platform cache directory.
//!
//! Three crates resolve it: `lumenc` (downloads and the update check),
//! `lumenui-build` (published without a Lumen dependency, so it cannot call
//! `lumenc`) and `lumen-text-cosmic` (the font metadata cache). Each keeps
//! this file as its own copy, and a `lumenc` test includes every copy and
//! checks that they resolve the same directory for every platform's rule.
//! Change one, change all three.

use std::ffi::OsString;
use std::path::PathBuf;

/// Lumen's cache directory on the running platform: `%LOCALAPPDATA%\lumen`
/// on Windows, `~/Library/Caches/lumen` on macOS, and `$XDG_CACHE_HOME/lumen`
/// or `~/.cache/lumen` elsewhere. `None` when the variables it reads are not
/// set.
pub(crate) fn cache_root() -> Option<PathBuf> {
    cache_root_in(std::env::consts::OS, &|name| std::env::var_os(name))
}

/// [`cache_root`] for the platform `os` names (spelled as
/// [`std::env::consts::OS`] spells it), reading variables through `var`. A
/// variable that is empty or holds a relative path counts as unset, as the
/// XDG base directory rules say of `XDG_CACHE_HOME`.
pub(crate) fn cache_root_in(os: &str, var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let dir = |name: &str| {
        var(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let base = match os {
        "windows" => dir("LOCALAPPDATA"),
        "macos" => dir("HOME").map(|home| home.join("Library").join("Caches")),
        _ => dir("XDG_CACHE_HOME").or_else(|| dir("HOME").map(|home| home.join(".cache"))),
    }?;
    Some(base.join("lumen"))
}
