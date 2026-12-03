//! The native libraries behind candela's standard library, fetched from the
//! candela release the compiler was pinned at.
//!
//! A few `std` modules (`std/http`, `std/process`, `std/archive`, ...) bind a
//! shared library through a `dylib` block. candela publishes those libraries
//! for every desktop target as `candela-std-natives-<target>.tar.gz`, checked
//! by the release's `sha256sums.txt`, and they only load into the compiler
//! built beside them. So the release asked for is the one the candela
//! dependency was pinned at ([`lumen_candela_dev::CANDELA_RELEASE`]), never
//! this `lumenc`'s own version.
//!
//! Two things read them:
//!
//! * A compile for the desktop (`lumenc run`, `lumenc build`, `lumenc
//!   package`). candela opens a library while it compiles the module that
//!   names it, and looks for it in the `libs` tree beside the running
//!   executable, the same tree the `std` modules are read from. The libraries
//!   an app imports are put there before the compile, from the download
//!   cache. `CANDELA_LIB_PATH` names another tree, and then nothing is
//!   fetched: the tree it names has to hold them.
//! * A package. It ships the libraries the app's scripts import and no
//!   others, with candela's license files, taken from the release for the
//!   package's target.
//!
//! Which libraries an app imports is read off its sources: every
//! `import "std/<module>"` in a script under `src/` or in a script library
//! it depends on, followed through the `std` modules themselves to the
//! `dylib` blocks they declare.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::cli::{Members, Publisher, SHA256SUMS, Target, Unpack, fetch_verified_archive};

/// The repository candela releases are published from.
const REPO: &str = "lumen-fx/candela";

/// The environment variable candela reads for its `libs` tree, which
/// overrides the one beside the executable.
pub(crate) const LIB_PATH_VAR: &str = "CANDELA_LIB_PATH";

/// The license files at the root of candela's natives asset. They travel
/// with any library a package ships, because the C libraries are Apache-2.0
/// and that license asks for the NOTICE to go with them.
const LICENSE_FILES: [&str; 3] = ["LICENSE", "NOTICE", "THIRD-PARTY-LICENSE"];

/// The directory under `libs` the native libraries sit in.
const NATIVE_ROOT: &str = "std_src";

/// The file beside the libraries this module installs that records which
/// candela release they came from, so a toolchain upgraded in place replaces
/// them rather than loading the old release's copies into the new compiler.
const RELEASE_STAMP: &str = ".candela-release";

/// The release asset holding the native libraries for `target`.
pub(crate) fn asset_name(target: Target) -> String {
    format!("candela-std-natives-{}.tar.gz", target.name())
}

/// The candela release the libraries come from, as its tag.
fn release() -> Result<&'static str, String> {
    match lumen_candela_dev::CANDELA_RELEASE {
        "" => Err(
            "this lumenc was built without knowing which candela release it links, so it \
             cannot fetch candela's native libraries"
                .to_string(),
        ),
        tag => Ok(tag),
    }
}

/// The libraries an app imports, as paths under `libs` without the platform
/// extension (`std_src/net/net`), in name order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Natives(BTreeSet<String>);

impl Natives {
    /// What the scripts under `app/src` and in each of `import_roots` import,
    /// followed through the `std` modules in `libs`.
    pub(crate) fn imported_by(app: &Path, import_roots: &[PathBuf], libs: Option<&Path>) -> Self {
        let Some(libs) = libs else {
            return Self::default();
        };
        let mut texts = Vec::new();
        for dir in std::iter::once(app.join("src")).chain(import_roots.iter().cloned()) {
            read_sources(&dir, &mut texts);
        }
        Self::from_sources(&texts, libs)
    }

    /// [`Self::imported_by`] for sources already read.
    fn from_sources(texts: &[String], libs: &Path) -> Self {
        let mut pending: Vec<String> = texts.iter().flat_map(|t| std_imports(t)).collect();
        let mut seen = BTreeSet::new();
        let mut natives = BTreeSet::new();
        while let Some(module) = pending.pop() {
            if !seen.insert(module.clone()) {
                continue;
            }
            let file = libs.join("std").join(format!("{module}.cdl"));
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            pending.extend(std_imports(&text));
            for spec in dylib_specs(&text) {
                if let Some(stem) = under_libs(&module, &spec) {
                    natives.insert(stem);
                }
            }
        }
        Self(natives)
    }

    /// Whether the app imports none.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Each library's file under `libs` for `target`
    /// (`std_src/net/net.so`).
    fn files(&self, target: Target) -> Vec<String> {
        self.0
            .iter()
            .map(|stem| format!("{stem}.{}", target.dylib_extension()))
            .collect()
    }

    /// The modules the libraries belong to, for a message (`net, process`).
    fn modules(&self) -> String {
        self.0
            .iter()
            .filter_map(|stem| stem.split('/').nth(1))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The `libs` tree candela reads, as candela itself finds it: the directory
/// `CANDELA_LIB_PATH` names, or `libs` beside the running executable. The
/// flag says whether the variable named it.
pub(crate) fn candela_libs() -> Option<(PathBuf, bool)> {
    if let Some(dir) = std::env::var_os(LIB_PATH_VAR).filter(|v| !v.is_empty()) {
        return Some((PathBuf::from(dir), true));
    }
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    Some((exe.parent()?.join("libs"), false))
}

/// Put the native libraries the app in `app` imports where a compile on this
/// machine opens them, fetching them from candela's release when they are not
/// there yet. Nothing happens for an app that imports none.
///
/// # Errors
///
/// The libraries are neither there nor fetchable (offline, a release that
/// does not publish them, a checksum that does not match), or the `libs`
/// tree cannot be written. The message names the asset and the
/// `CANDELA_LIB_PATH` override.
pub(crate) fn prepare_for_compile(app: &Path, import_roots: &[PathBuf]) -> Result<(), String> {
    let Some((libs, overridden)) = candela_libs() else {
        return Ok(());
    };
    let natives = Natives::imported_by(app, import_roots, Some(&libs));
    if natives.is_empty() {
        return Ok(());
    }
    let target = Target::host();
    let files = natives.files(target);
    if overridden {
        let missing: Vec<&String> = files.iter().filter(|f| !libs.join(f).is_file()).collect();
        return match missing.as_slice() {
            [] => Ok(()),
            _ => Err(format!(
                "{LIB_PATH_VAR} names {}, which does not hold {}, and the app's scripts \
                 import it. Point {LIB_PATH_VAR} at a candela libs directory that does, or \
                 unset it to fetch {} from candela's release",
                libs.display(),
                missing
                    .iter()
                    .map(|f| f.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                asset_name(target)
            )),
        };
    }
    let tag = release()?;
    let stamp = libs.join(NATIVE_ROOT).join(RELEASE_STAMP);
    let stamped = std::fs::read_to_string(&stamp).ok();
    let current = stamped.as_deref().is_none_or(|s| s.trim() == tag);
    if current && files.iter().all(|f| libs.join(f).is_file()) {
        return Ok(());
    }
    let cache = cached(target, &natives)?;
    for file in &files {
        install(&cache.join("libs").join(file), &libs.join(file))?;
    }
    for license in module_licenses(&cache.join("libs"), &natives) {
        install(&cache.join("libs").join(&license), &libs.join(&license))?;
    }
    std::fs::write(&stamp, tag).map_err(|e| {
        format!(
            "cannot write {}: {e}. Set {LIB_PATH_VAR} to a candela libs directory this \
             user can write, or that already holds the libraries",
            stamp.display()
        )
    })
}

/// Copy the native libraries the app imports into the `libs` directory of
/// the package at `out`, with candela's license files beside them. Returns
/// how many libraries went in.
///
/// The libraries come from candela's release for `target`, through the
/// download cache. A package for this machine with `CANDELA_LIB_PATH` set
/// takes them from the tree it names instead, and the license files from the
/// toolchain directory that tree sits in.
///
/// # Errors
///
/// As [`prepare_for_compile`], and a copy that fails.
pub(crate) fn stage_for_package(
    natives: &Natives,
    target: Target,
    out: &Path,
) -> Result<usize, String> {
    if natives.is_empty() {
        return Ok(0);
    }
    let (libs, licenses) = match candela_libs() {
        Some((libs, true)) if target == Target::host() => {
            let root = libs.parent().map(Path::to_path_buf).unwrap_or_default();
            (libs, root)
        }
        _ => {
            let cache = cached(target, natives)?;
            (cache.join("libs"), cache)
        }
    };
    stage_from(&libs, &licenses, natives, target, out)
}

/// [`stage_for_package`] with the libraries found: they are under `libs`,
/// and the release's license files in `licenses`.
fn stage_from(
    libs: &Path,
    licenses: &Path,
    natives: &Natives,
    target: Target,
    out: &Path,
) -> Result<usize, String> {
    let dest = out.join("libs");
    let files = natives.files(target);
    for file in files.iter().chain(&module_licenses(libs, natives)) {
        copy(&libs.join(file), &dest.join(file))?;
    }
    let mut missing = Vec::new();
    for name in LICENSE_FILES {
        let from = licenses.join(name);
        if from.is_file() {
            copy(&from, &dest.join(name))?;
        } else {
            missing.push(name);
        }
    }
    if !missing.is_empty() {
        eprintln!(
            "lumenc package: warning: no {} in {}, so the package ships candela's native \
             libraries without their license text",
            missing.join(", "),
            licenses.display()
        );
    }
    Ok(files.len())
}

/// The directory holding candela's natives asset for `target`, unpacked: the
/// license files at its root and the libraries under `libs/`. Downloaded and
/// verified the first time, and read from the cache after that.
fn cached(target: Target, natives: &Natives) -> Result<PathBuf, String> {
    let tag = release()?;
    let asset = asset_name(target);
    let fail = |why: &str| {
        format!(
            "the app's scripts import candela's {} library ({}), and {asset} from candela \
             {tag} is not on this machine and could not be fetched: {why}. Set {LIB_PATH_VAR} \
             to a candela libs directory that holds it to supply it by hand",
            natives.modules(),
            natives.files(target).join(", ")
        )
    };
    let root = super::release::cache_root()
        .ok_or_else(|| fail("there is no cache directory on this machine"))?;
    let dir = root.join("candela").join(tag).join(target.name());
    if dir.is_dir() {
        return Ok(dir);
    }
    if super::lpm::offline() {
        return Err(fail("--offline was given"));
    }
    let staging = dir.with_file_name(format!("{}.partial-{}", target.name(), std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    let wanted: Vec<String> = LICENSE_FILES.map(String::from).to_vec();
    let fetched = fetch_verified_archive(
        &Publisher {
            base: format!("https://github.com/{REPO}/releases/download/{tag}"),
            sums: SHA256SUMS.to_string(),
            name: format!("candela {tag}"),
            hint: format!(
                "candela publishes {asset} from 0.3.1 on; set {LIB_PATH_VAR} to a candela \
                 libs directory that holds the libraries instead."
            ),
        },
        &asset,
        &Members {
            wanted: &wanted,
            optional: &[],
            trees: &["libs"],
            layout: Unpack::Tree,
        },
        &staging,
    );
    if let Err(why) = fetched {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(fail(&why));
    }
    // Another process may have filled the cache meanwhile; its copy is the
    // same verified bytes, so it stands and this one goes.
    if std::fs::rename(&staging, &dir).is_err() {
        let _ = std::fs::remove_dir_all(&staging);
        if !dir.is_dir() {
            return Err(fail(&format!(
                "cannot move the download into {}",
                dir.display()
            )));
        }
    }
    Ok(dir)
}

/// The license files a library's own directory carries (`LICENSE.txt` beside
/// a library built from third-party code), as paths under `libs`.
fn module_licenses(libs: &Path, natives: &Natives) -> Vec<String> {
    let mut found = Vec::new();
    let mut dirs: Vec<&str> = natives
        .0
        .iter()
        .filter_map(|stem| stem.rsplit_once('/').map(|(dir, _)| dir))
        .collect();
    dirs.dedup();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(libs.join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if (name.starts_with("LICENSE") || name.starts_with("COPYING"))
                && entry.path().is_file()
            {
                found.push(format!("{dir}/{name}"));
            }
        }
    }
    found.sort();
    found
}

/// Put `from` at `to`, through a temporary file renamed into place, so a
/// compile running at the same time never opens half a library. A file that
/// already holds the same bytes is left alone: Windows refuses to replace a
/// DLL a running process has loaded.
fn install(from: &Path, to: &Path) -> Result<(), String> {
    if std::fs::read(from).ok() == std::fs::read(to).ok() && to.is_file() {
        return Ok(());
    }
    let parent = to.parent().unwrap_or_else(|| Path::new("."));
    let unwritable = |e: std::io::Error| {
        format!(
            "cannot install {} into {}: {e}. Set {LIB_PATH_VAR} to a candela libs directory \
             this user can write, or that already holds the libraries",
            from.display(),
            parent.display()
        )
    };
    std::fs::create_dir_all(parent).map_err(unwritable)?;
    let staging = parent.join(format!(
        ".{}.{}.tmp",
        to.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    std::fs::copy(from, &staging).map_err(unwritable)?;
    std::fs::rename(&staging, to).map_err(|e| {
        let _ = std::fs::remove_file(&staging);
        unwritable(e)
    })
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::copy(from, to)
        .map(|_| ())
        .map_err(|e| format!("copy {} -> {}: {e}", from.display(), to.display()))
}

/// Every candela script under `dir`, and every markup file (whose `<script>`
/// elements may hold candela), read whole.
fn read_sources(dir: &Path, out: &mut Vec<String>) {
    let mut pending = vec![dir.to_path_buf()];
    let mut budget = 4096usize;
    while let Some(at) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries.flatten() {
            if budget == 0 {
                return;
            }
            budget -= 1;
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|e| e == "cdl" || e == "lmn")
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                out.push(text);
            }
        }
    }
}

/// The `std` modules a text imports (`http` for `import "std/http";`).
/// Comment lines are skipped, so a documentation example importing a module
/// does not count.
fn std_imports(text: &str) -> Vec<String> {
    quoted_after(text, "import")
        .into_iter()
        .filter_map(|path| {
            let module = path.strip_prefix("std/")?;
            Some(module.strip_suffix(".cdl").unwrap_or(module).to_string())
        })
        .collect()
}

/// The library paths the `dylib "..."` blocks in a text name.
fn dylib_specs(text: &str) -> Vec<String> {
    quoted_after(text, "dylib")
}

/// The string literal that follows each `keyword` opening a statement, on
/// lines that are not comments.
fn quoted_after(text: &str, keyword: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in text.lines() {
        let line = line.trim_start();
        if line.starts_with("//") {
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find(keyword) {
            let before = &rest[..at];
            let after = &rest[at + keyword.len()..];
            rest = after;
            let starts_token = before
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
            let trimmed = after.trim_start();
            if !starts_token || trimmed.len() == after.len() {
                continue;
            }
            let Some(literal) = trimmed.strip_prefix('"') else {
                continue;
            };
            if let Some(end) = literal.find('"') {
                found.push(literal[..end].to_string());
            }
        }
    }
    found
}

/// A `dylib` path written in the `std` module `module`, which is relative to
/// that module's file, as a path under `libs` (`../std_src/net/net` in
/// `std/http.cdl` is `std_src/net/net`). `None` for a path that leaves
/// `libs` or does not land under `std_src`.
fn under_libs(module: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = vec!["std"];
    parts.extend(module.split('/'));
    parts.pop();
    for part in spec.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    (parts.first() == Some(&NATIVE_ROOT) && parts.len() > 1).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lumenc-candela-natives-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A `libs` tree shaped like candela's: `http` binds `net` and imports
    /// `json`, which binds nothing; `archive` binds its own library.
    fn libs(root: &Path) -> PathBuf {
        let libs = root.join("libs");
        write(
            &libs.join("std/http.cdl"),
            "/// Example:\n///     import \"std/process\";\nimport \"std/json\";\n\
             @cfg(not(web))\ndylib \"../std_src/net/net\" {\n    fn f();\n}\n",
        );
        write(&libs.join("std/json.cdl"), "fn parse() {}\n");
        write(
            &libs.join("std/archive.cdl"),
            "dylib \"../std_src/archive/archive\" { fn g(); }\n",
        );
        write(
            &libs.join("std/process.cdl"),
            "dylib \"../std_src/process/process\" { fn h(); }\n",
        );
        libs
    }

    #[test]
    fn the_asset_is_named_per_target() {
        let linux = Target::parse("linux-x86_64").unwrap();
        assert_eq!(asset_name(linux), "candela-std-natives-linux-x86_64.tar.gz");
    }

    #[test]
    fn an_import_reaches_the_library_its_module_binds() {
        let root = scratch("imports");
        let libs = libs(&root);
        let natives = Natives::from_sources(
            &["import \"lumen.cdl\";\nimport \"std/http\";\nfn main() {}\n".to_string()],
            &libs,
        );
        assert_eq!(natives.0, BTreeSet::from(["std_src/net/net".to_string()]));
        let linux = Target::parse("linux-x86_64").unwrap();
        let windows = Target::parse("windows-x86_64").unwrap();
        assert_eq!(natives.files(linux), ["std_src/net/net.so"]);
        assert_eq!(natives.files(windows), ["std_src/net/net.dll"]);
        assert_eq!(natives.modules(), "net");
    }

    /// The documentation example in `std/http` imports `std/process`, which
    /// a program importing `std/http` does not.
    #[test]
    fn a_commented_import_is_not_one() {
        let root = scratch("comments");
        let libs = libs(&root);
        let natives = Natives::from_sources(
            &["// import \"std/archive\";\nimport \"std/http\" ;\n".to_string()],
            &libs,
        );
        assert_eq!(natives.0, BTreeSet::from(["std_src/net/net".to_string()]));
    }

    #[test]
    fn an_app_that_imports_no_native_module_needs_nothing() {
        let root = scratch("none");
        let libs = libs(&root);
        let natives = Natives::from_sources(&["import \"std/json\";\n".to_string()], &libs);
        assert!(natives.is_empty());
    }

    #[test]
    fn scripts_under_src_and_in_script_libraries_both_count() {
        let root = scratch("app");
        let libs = libs(&root);
        let app = root.join("app");
        write(&app.join("src/main.cdl"), "import \"std/archive\";\n");
        let package = root.join("pkg");
        write(&package.join("lib.cdl"), "import \"std/process\";\n");
        let natives = Natives::imported_by(&app, std::slice::from_ref(&package), Some(&libs));
        assert_eq!(
            natives.0,
            BTreeSet::from([
                "std_src/archive/archive".to_string(),
                "std_src/process/process".to_string()
            ])
        );
    }

    #[test]
    fn a_library_path_resolves_against_its_module() {
        assert_eq!(
            under_libs("http", "../std_src/net/net").as_deref(),
            Some("std_src/net/net")
        );
        assert_eq!(
            under_libs("web/x", "../../std_src/a/a").as_deref(),
            Some("std_src/a/a")
        );
        assert_eq!(under_libs("http", "../../outside/x"), None);
        assert_eq!(under_libs("http", "net"), None);
    }

    #[test]
    fn a_package_takes_only_the_imported_libraries_and_the_licenses() {
        let root = scratch("stage");
        let cache = root.join("cache");
        for name in LICENSE_FILES {
            write(&cache.join(name), name);
        }
        write(&cache.join("libs/std_src/net/net.so"), "net");
        write(&cache.join("libs/std_src/process/process.so"), "process");
        write(&cache.join("libs/std_src/random/random.so"), "random");
        write(&cache.join("libs/std_src/random/LICENSE.txt"), "pcg");
        let natives = Natives(BTreeSet::from([
            "std_src/net/net".to_string(),
            "std_src/random/random".to_string(),
        ]));
        let out = root.join("out");
        let linux = Target::parse("linux-x86_64").unwrap();
        let staged = stage_from(&cache.join("libs"), &cache, &natives, linux, &out).unwrap();
        assert_eq!(staged, 2);
        assert!(out.join("libs/std_src/net/net.so").is_file());
        assert!(out.join("libs/std_src/random/random.so").is_file());
        assert!(out.join("libs/std_src/random/LICENSE.txt").is_file());
        for name in LICENSE_FILES {
            assert!(out.join("libs").join(name).is_file(), "{name}");
        }
        assert!(!out.join("libs/std_src/process").exists());
    }

    #[test]
    fn a_library_the_release_lacks_fails_the_package() {
        let root = scratch("lacks");
        let natives = Natives(BTreeSet::from(["std_src/net/net".to_string()]));
        let linux = Target::parse("linux-x86_64").unwrap();
        let err = stage_from(
            &root.join("libs"),
            &root,
            &natives,
            linux,
            &root.join("out"),
        )
        .unwrap_err();
        assert!(err.contains("net.so"), "{err}");
    }

    #[test]
    fn an_install_replaces_a_different_file_and_leaves_the_same_one() {
        let root = scratch("install");
        let from = root.join("a.so");
        let to = root.join("libs/std_src/net/net.so");
        write(&from, "new");
        install(&from, &to).unwrap();
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "new");
        write(&from, "newer");
        install(&from, &to).unwrap();
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "newer");
        install(&from, &to).unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(to.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn the_release_comes_from_the_pinned_dependency() {
        let tag = release().expect("the build read the candela pin");
        assert!(tag.starts_with('v'), "{tag}");
    }
}
