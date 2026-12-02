//! Puts the candela standard library beside the binaries this build produces.
//!
//! candela reads `import "std/..."` off disk, and it looks for the modules in
//! `libs/` next to the running executable (or wherever `CANDELA_LIB_PATH`
//! points). The standalone candela toolchain ships that tree next to its own
//! binary; Lumen links the same compiler into this module, which `lumenc` loads
//! or compiles in, so the tree has to travel with Lumen's binaries instead, or
//! every `std` import fails on a file that was never installed. A precompiled
//! image carries its imports already resolved, so a shipped app reads none of
//! it.
//!
//! The modules come out of the candela source cargo already resolved for this
//! build, so the library always matches the compiler linked beside it. The
//! text modules are copied; the three that bind C (`math`, `random`, `time`)
//! are built here into the shared libraries their `dylib` blocks name.
//!
//! Both copies land in the profile directory: one beside the executables cargo
//! links there, one in `deps/`, where cargo puts test binaries. A missing
//! library is not fatal anywhere, so a problem here reports on stderr and
//! leaves the build standing.
//!
//! The tree is assembled in this script's own output directory and installed
//! from there one file at a time, each written under a temporary name and
//! renamed into place. Some crates use this one as a build dependency as well
//! as a normal one, so a single cargo run executes this script twice, at the
//! same time, for the same profile directory; two C compilers writing the
//! same object and library paths at once is a failed compile on Windows, and
//! a rename is the one write that cannot half-happen. A file that already
//! holds the same bytes is left where it is: Windows refuses a rename over a
//! DLL a running process has loaded, so replacing an identical copy there
//! fails the install for nothing.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "src/install.rs"]
mod install;

use install::install_tree;

#[path = "src/stage_message.rs"]
mod stage_message;

use stage_message::library_not_staged;

/// The standard library modules that bind a C source file, with the sources
/// each one is built from. The rest of `std` is candela text and is copied.
const NATIVE_MODULES: [(&str, &[&str]); 3] = [
    ("math", &["math.c"]),
    ("random", &["random.c", "pcg_basic.c"]),
    ("time", &["time.c", "utc.c", "timer.c"]),
];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    let package = candela_package();
    // The release whose prebuilt native libraries match the compiler linked
    // here. Always set, so the library compiles; empty when the graph could
    // not be read, which `lumenc` reports when it needs the answer.
    let release = package
        .as_ref()
        .map(|p| p.release.clone())
        .unwrap_or_default();
    println!("cargo::rustc-env=LUMEN_CANDELA_RELEASE={release}");

    let source = match package.and_then(|p| p.libs) {
        Ok(source) => source,
        Err(why) => {
            warn(&library_not_staged(&why));
            return;
        }
    };
    println!("cargo::rerun-if-changed={}", source.display());

    let Some(out_dir) = env::var_os("OUT_DIR").map(PathBuf::from) else {
        warn("cargo named no output directory, so the candela standard library was not staged");
        return;
    };
    let built = out_dir.join("libs");
    for message in stage(&source, &built, &out_dir.join("native")) {
        warn(&format!(
            "{message}. That part of the candela standard library was not built, so what a program imports from it will not resolve."
        ));
    }
    for dest in destinations(&out_dir) {
        if let Err(message) = install_tree(&built, &dest) {
            warn(&format!(
                "{message}. The candela standard library is incomplete at {}, so what a program imports from it may not resolve.",
                dest.display()
            ));
        }
    }
}

/// What the build reads off the candela package it compiles against.
struct CandelaPackage {
    /// The release tag the package was pinned at (see [`release_of`]).
    release: String,
    /// Its `libs/` tree, or why there is none.
    libs: Result<PathBuf, String>,
}

/// The candela package this crate compiles against.
///
/// It is a dependency's own source directory, which cargo does not name in the
/// environment, so the resolved graph is what answers. The first ask is
/// offline, because everything it reads is normally on disk already and an
/// offline ask reaches for nothing; a build that has yet to unpack a source it
/// only holds compressed answers the second.
fn candela_package() -> Result<CandelaPackage, String> {
    let metadata = match resolved_graph(&["--offline"]) {
        Ok(metadata) => metadata,
        Err(offline) => resolved_graph(&[]).map_err(|e| format!("{offline}, and then {e}"))?,
    };
    let package = metadata
        .get("packages")
        .and_then(|p| p.as_array())
        .and_then(|packages| {
            packages
                .iter()
                .find(|p| p.get("name").and_then(|n| n.as_str()) == Some("candela-lang"))
        })
        .ok_or("the resolved graph carries no candela package")?;
    let text = |key: &str| package.get(key).and_then(|v| v.as_str());
    let release = release_of(text("source"), text("version").unwrap_or_default());
    let manifest = text("manifest_path").ok_or("the candela package names no manifest")?;
    let libs = Path::new(manifest)
        .parent()
        .ok_or_else(|| "the candela manifest has no directory".to_string())
        .map(|dir| dir.join("libs"))
        .and_then(|libs| {
            if libs.is_dir() {
                Ok(libs)
            } else {
                Err(format!(
                    "the candela source at {} carries no standard library",
                    libs.display()
                ))
            }
        });
    Ok(CandelaPackage { release, libs })
}

/// The candela release a package was pinned at: the tag a git source names
/// (`git+https://...?tag=v0.3.1#<sha>`), and otherwise the tag candela
/// publishes its version under, which is what a registry or path source
/// carries.
fn release_of(source: Option<&str>, version: &str) -> String {
    let tag = source
        .and_then(|s| s.split_once("?tag="))
        .map(|(_, rest)| rest.split(['#', '&']).next().unwrap_or_default())
        .filter(|tag| !tag.is_empty());
    match tag {
        Some(tag) => tag.to_string(),
        None if version.is_empty() => String::new(),
        None => format!("v{version}"),
    }
}

/// The packages cargo resolved for this build, as `cargo metadata` reports
/// them with `flags` added to the ask.
fn resolved_graph(flags: &[&str]) -> Result<serde_json::Value, String> {
    let cargo = env::var_os("CARGO").ok_or("cargo did not say where it is")?;
    let manifest_dir = env::var_os("CARGO_MANIFEST_DIR").ok_or("cargo named no manifest")?;
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1"])
        .args(flags)
        .current_dir(manifest_dir)
        .output()
        .map_err(|e| format!("cargo did not run: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "cargo could not report the resolved graph: {}",
            stderr.trim().replace('\n', "; ")
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("cargo's resolved graph does not parse: {e}"))
}

/// Where a copy of the library belongs: beside the binaries cargo links, and
/// beside the test binaries it puts one directory further down.
fn destinations(out_dir: &Path) -> Vec<PathBuf> {
    // OUT_DIR is `<target>/<profile>/build/<package>-<hash>/out`.
    let Some(profile) = out_dir.ancestors().nth(3) else {
        return Vec::new();
    };
    vec![profile.join("libs"), profile.join("deps").join("libs")]
}

/// Copy the text modules and build the C-backed ones into `dest`, reporting
/// every part that did not make it rather than stopping at the first: a module
/// that fails to build costs a program the functions it declares, and no more.
/// The C compiler works in `scratch`, so its object files and import
/// libraries stay out of the tree.
fn stage(source: &Path, dest: &Path, scratch: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    if let Err(message) = copy_modules(&source.join("std"), &dest.join("std")) {
        problems.push(message);
    }
    for (module, sources) in NATIVE_MODULES {
        if let Err(message) = build_native(source, dest, scratch, module, sources) {
            problems.push(message);
        }
    }
    // The random module is built from a third-party generator that ships its
    // own licence; the notice travels with the binary made from it.
    if let Err(message) = copy_file(
        &source.join("std_src/random/LICENSE.txt"),
        &dest.join("std_src/random/LICENSE.txt"),
    ) {
        problems.push(message);
    }
    problems
}

/// Copy every `.cdl` module in `from` into `to`.
fn copy_modules(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| format!("cannot create {}: {e}", to.display()))?;
    let entries = fs::read_dir(from).map_err(|e| format!("cannot read {}: {e}", from.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension() == Some(OsStr::new("cdl")) {
            let Some(name) = path.file_name() else {
                continue;
            };
            copy_file(&path, &to.join(name))?;
        }
    }
    Ok(())
}

fn copy_file(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    fs::copy(from, to)
        .map(|_| ())
        .map_err(|e| format!("cannot copy {} to {}: {e}", from.display(), to.display()))
}

/// Build one C-backed module into the shared library its `dylib` block names.
///
/// The path in that block is relative to the module, so the built library goes
/// where the source tree keeps it: `std_src/<module>/<module>.<ext>`.
fn build_native(
    source: &Path,
    dest: &Path,
    scratch: &Path,
    module: &str,
    sources: &[&str],
) -> Result<(), String> {
    let src_dir = source.join("std_src").join(module);
    let out_dir = scratch.join(module);
    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("cannot create {}: {e}", out_dir.display()))?;
    let file_name = format!("{module}.{}", library_extension());
    let library = out_dir.join(&file_name);

    // Optimized whatever profile Lumen is being built in, which is how candela
    // builds these for its own releases. The modules carry inline definitions
    // with no out-of-line copy behind them, so an unoptimized build leaves a
    // call to a function nothing defines and the library will not link; and
    // what they hold is arithmetic an app calls at run time, which has no
    // reason to be slow because the engine around it was built for debugging.
    //
    // Without debug information in every profile. A build dependency and a
    // normal one install into the same directory, and the install leaves a
    // file with identical contents alone; left to `cc`, debug information is
    // on in one of those builds and off in the other, so the two would never
    // be the same bytes and each run would replace the other's library.
    let tool = cc::Build::new()
        .opt_level(2)
        .debug(false)
        .try_get_compiler()
        .map_err(|e| format!("no C compiler to build the candela {module} module: {e}"))?;
    let mut command = tool.to_command();
    if tool.is_like_msvc() {
        // The flag spellings are `cc`'s own, which is what the compiler it
        // hands back is set up for.
        command.arg("-LD");
        command.arg(msvc_flag("-Fe", &library));
        // cl writes its object files into the working directory unless it is
        // told otherwise, and the trailing separator is what makes the
        // argument a directory rather than a file name.
        let mut objects = out_dir.clone().into_os_string();
        objects.push(std::path::MAIN_SEPARATOR_STR);
        command.arg(msvc_flag("-Fo", Path::new(&objects)));
    } else if target_os() == "macos" {
        // The linker records the output path as the library's identity
        // unless told otherwise, and that path is this run's own output
        // directory, so two runs would build different bytes. candela opens
        // the library by path, which never consults the identity.
        command
            .args(["-dynamiclib", "-fPIC"])
            .arg(format!("-Wl,-install_name,@rpath/{file_name}"))
            .arg("-o")
            .arg(&library);
    } else {
        command.args(["-shared", "-fPIC", "-o"]).arg(&library);
    }
    for name in sources {
        command.arg(src_dir.join(name));
    }
    if tool.is_like_msvc() {
        // The linker stamps the time of the link into the library unless it
        // is told not to, and the linker options have to come last.
        command.args(["-link", "-Brepro"]);
    }

    let status = command
        .status()
        .map_err(|e| format!("cannot run the C compiler for the candela {module} module: {e}"))?;
    if !status.success() {
        return Err(format!(
            "the C compiler rejected the candela {module} module ({status})"
        ));
    }
    copy_file(&library, &dest.join("std_src").join(module).join(file_name))
}

/// One `cl` flag that carries a path, joined the way the compiler wants it:
/// the value follows the flag with no separator in between.
fn msvc_flag(flag: &str, path: &Path) -> OsString {
    let mut arg = OsString::from(flag);
    arg.push(path);
    arg
}

/// The operating system this build targets, which is not necessarily the one
/// the build script itself runs on.
fn target_os() -> String {
    env::var("CARGO_CFG_TARGET_OS").unwrap_or_default()
}

/// The shared-library extension candela appends to a `dylib` path that has
/// none, per the platform it is compiling for.
fn library_extension() -> &'static str {
    match target_os().as_str() {
        "windows" => "dll",
        "macos" | "ios" => "dylib",
        _ => "so",
    }
}

fn warn(message: &str) {
    println!("cargo::warning=lumen-candela-dev: {message}");
}
