//! Every copy of Lumen's cache-directory rule resolves the same directory.
//!
//! `lumenc` owns the rule, and two crates keep a copy of it because they
//! cannot depend on `lumenc`: `lumenui-build`, published on its own, and
//! `lumen-text-cosmic`, the font metadata cache. Each copy is included here
//! from its crate's source and asked the same questions, so a copy that
//! drifts fails this test instead of splitting the cache between two
//! directories on a user's machine.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;

#[path = "../src/package/cache_root.rs"]
mod lumenc_copy;

#[path = "../../lumenui/rust/build/src/cache_root.rs"]
mod lumenui_build_copy;

#[path = "../../../backends/text-cosmic/src/cache_root.rs"]
mod text_cosmic_copy;

type Rule = fn(&str, &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf>;

const COPIES: [(&str, Rule); 3] = [
    ("lumenc", lumenc_copy::cache_root_in),
    ("lumenui-build", lumenui_build_copy::cache_root_in),
    ("lumen-text-cosmic", text_cosmic_copy::cache_root_in),
];

/// An absolute path on the machine running the test, which is what the rule
/// checks a variable against.
fn abs(path: &str) -> String {
    if cfg!(windows) {
        format!("C:{}", path.replace('/', "\\"))
    } else {
        path.to_string()
    }
}

/// Ask every copy for the cache root of `os` with exactly `vars` set, and
/// check that each answers `expected`.
fn all_agree(os: &str, vars: &[(&str, &str)], expected: Option<PathBuf>) {
    let env: HashMap<String, OsString> = vars
        .iter()
        .map(|(name, value)| (name.to_string(), OsString::from(value)))
        .collect();
    let var = |name: &str| env.get(name).cloned();
    for (copy, rule) in COPIES {
        assert_eq!(
            rule(os, &var),
            expected,
            "{copy} resolves another cache root for {os} with {vars:?}"
        );
    }
}

#[test]
fn linux_reads_xdg_cache_home_then_home() {
    let xdg = abs("/xdg/cache");
    let home = abs("/home/u");
    all_agree(
        "linux",
        &[("XDG_CACHE_HOME", &xdg), ("HOME", &home)],
        Some(PathBuf::from(&xdg).join("lumen")),
    );
    all_agree(
        "linux",
        &[("HOME", &home)],
        Some(PathBuf::from(&home).join(".cache").join("lumen")),
    );
    // An empty or relative XDG_CACHE_HOME counts as unset.
    for unusable in ["", "relative/cache"] {
        all_agree(
            "linux",
            &[("XDG_CACHE_HOME", unusable), ("HOME", &home)],
            Some(PathBuf::from(&home).join(".cache").join("lumen")),
        );
    }
    all_agree("linux", &[], None);
    all_agree("linux", &[("HOME", "")], None);
}

#[test]
fn macos_reads_library_caches_under_home() {
    let home = abs("/Users/u");
    all_agree(
        "macos",
        &[("HOME", &home), ("XDG_CACHE_HOME", &abs("/xdg/cache"))],
        Some(
            PathBuf::from(&home)
                .join("Library")
                .join("Caches")
                .join("lumen"),
        ),
    );
    all_agree("macos", &[("XDG_CACHE_HOME", &abs("/xdg/cache"))], None);
}

#[test]
fn windows_reads_localappdata() {
    let local = abs("/Users/u/AppData/Local");
    all_agree(
        "windows",
        &[("LOCALAPPDATA", &local), ("HOME", &abs("/home/u"))],
        Some(PathBuf::from(&local).join("lumen")),
    );
    all_agree("windows", &[("HOME", &abs("/home/u"))], None);
    all_agree("windows", &[("LOCALAPPDATA", "")], None);
}

/// On the machine running the test, every copy reads the real environment
/// the same way.
#[test]
fn every_copy_agrees_on_this_machine() {
    let root = lumenc_copy::cache_root();
    assert_eq!(lumenui_build_copy::cache_root(), root);
    assert_eq!(text_cosmic_copy::cache_root(), root);
}
