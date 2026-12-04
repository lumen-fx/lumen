//! `lumenc package <app_dir> [<out_dir>]` - assemble a shippable app folder.
//!
//! The output is a directory an end user can copy anywhere and double-click:
//! the app executable, the shared Lumen runtime library where the app needs
//! one, `lumen.toml`, and the app's own files at the same relative paths the
//! markup names them by. Nothing on the target machine needs a Lumen
//! installation or a toolchain.
//!
//! This is the same job `windeployqt` / `macdeployqt` do for Qt: put the
//! executable, the libraries it opens, and its data in one directory.
//!
//! An app authored against one of the SDKs is a program in its own language,
//! so its own toolchain builds it (the same one `lumenc build` hands off to)
//! and the folder is assembled around the executable that produced. What
//! travels with it follows how the language reaches Lumen: a Rust app links
//! the runtime in, a C++ app calls the C ABI and needs the shared library
//! beside it, and both read their markup and scripts at run time rather than
//! compiling them in.
//!
//! For a markup app the executable is a copy of the prebuilt `lumen-launcher`
//! stub, never a freshly compiled binary, so packaging needs no Rust
//! toolchain. How the artifact gets into it depends on the target:
//!
//! - Windows and Linux: appended to the file, with a footer recording where
//!   it starts. Both program loaders ignore trailing bytes.
//! - macOS, packaged on macOS: linked in as a Mach-O section by a small C
//!   wrapper compiled on the spot, because a code signature has to cover the
//!   whole file and `__LINKEDIT` has to stay last. This needs `cc`.
//! - macOS, packaged anywhere else: shipped as a `.lmna` file beside the
//!   executable, since embedding needs a Mach-O linker.
//!
//! `--target` packages for a platform other than the one you are on. The
//! toolchain files for another platform come from the release channel and are
//! cached under the release they came from, which [`crate::package::release`] resolves.
//! Finding a prebuilt file that ships with the toolchain lives here too, so a
//! web build and a package look in the same places for the same reasons.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use lumen_ir::layout_ir::relativize_asset_paths;
use lumen_modules::Target as BuildTarget;
use lumen_runtime::modules::{DependenciesCfg, ModuleSource, library_spellings};

use crate::app_kind::AppKind;
use crate::link::engine::{Engine, EngineJob};
use crate::link::kit::{CapabilityChoice, KitKind};
use crate::package::candela_natives::{self, Natives};
use crate::package::release::{self, Release};

/// Conventional extension for a compiled-app artifact, matching
/// [`crate::cli::build::ARTIFACT_EXT`].
const ARTIFACT_EXT: &str = "lmna";

/// Trailing marker on an executable that carries its app inside it. Read back
/// by `lumen-launcher`; the two constants must stay in step.
const FOOTER_MAGIC: &[u8; 8] = b"LMNAPACK";

/// Name of the launcher stub as the release channel and a workspace build
/// both produce it.
const STUB_STEM: &str = "lumen-launcher";

/// Name of the crash helper every windowed app starts beside itself, as
/// `lumen_crash_report::HELPER_NAME` spells it; the two must stay in step.
const CRASH_HELPER_STEM: &str = "lumen-crash";

/// Directory holding the script standard library, both where the toolchain
/// stages it beside its own binaries and where a packaged app reads it.
///
/// candela resolves `import "std/..."` against this directory beside the
/// running executable. Under `lumenc run` that executable is `lumenc`, and
/// in a package it is the app, so the tree has to travel or every std import
/// in a shipped app fails to compile at startup. The release archives and the
/// Windows installer stage it under the same name for the same reason.
const SCRIPT_LIBRARY_DIR: &str = "libs";

/// The directory under the app that `lumenc` writes its output into by
/// default: `dist/<name>` for a package, its `.zip` beside it, and
/// `dist/web` for a site. Nothing in it is part of the app, so a package
/// never copies it, wherever that package is written.
const OUTPUT_ROOT: &str = "dist";

/// The license files a package carries, under the names the release archives
/// and the repository root both use.
///
/// A packaged app embeds the engine, and the engine links candela, which is
/// Apache-2.0. That license asks whoever distributes the binary to give its
/// recipient the license text and the attribution, so the files travel into
/// every package the same way the standard library does.
const LICENSE_FILES: [&str; 3] = ["LICENSE", "NOTICE", "THIRD-PARTY-LICENSES"];

/// The prebuilt wasm runtime a web build serves, and the module that
/// instantiates it, under the names the release channel and a workspace build
/// both produce.
const WEB_WASM: &str = "lumen-web.wasm";
const WEB_JS: &str = "lumen-web.js";

/// Cache key for the web runtime, in the slot a target name takes: it is the
/// same pair on every platform, so it is filed under the component rather
/// than under any one of them.
const WEB_COMPONENT: &str = "web";

/// Release asset holding the web runtime, named like the per-target archives.
const WEB_ARCHIVE: &str = "lumen-web.tar.gz";

/// The C wrapper used for a macOS package built on macOS. It is compiled with
/// `-sectcreate __LUMEN __lmna <artifact>`, which puts the artifact in a
/// section of the executable and leaves the layout a code signature needs
/// intact. It declares the four C-ABI entry points itself rather than
/// including a header, so packaging needs no Lumen headers on disk.
const MACOS_WRAPPER_C: &str = r#"
#include <dlfcn.h>
#include <libgen.h>
#include <mach-o/dyld.h>
#include <mach-o/getsect.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern const struct mach_header_64 _mh_execute_header;

typedef uint32_t (*abi_version_fn)(void);
typedef void *(*new_from_lmna_fn)(const uint8_t *, size_t, const char *);
typedef uint32_t (*run_fn)(void *);
typedef uint32_t (*run_headless_fn)(void *, uint32_t);
typedef const char *(*last_error_fn)(void);

/* Must match lumen::LUMEN_ABI_{MAJOR,MINOR}. */
#define WANT_ABI_MAJOR 0u
#define WANT_ABI_MINOR 7u

int main(int argc, char **argv) {
    int headless = 0;
    uint32_t ticks = 1;
    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--headless") == 0) {
            headless = 1;
        } else if (strcmp(argv[i], "--ticks") == 0 && i + 1 < argc) {
            ticks = (uint32_t)strtoul(argv[++i], NULL, 10);
        }
    }

    unsigned long size = 0;
    const uint8_t *data =
        getsectiondata(&_mh_execute_header, "__LUMEN", "__lmna", &size);
    if (data == NULL || size == 0) {
        fprintf(stderr, "this executable carries no app\n");
        return 1;
    }

    char exe[4096];
    uint32_t exe_len = (uint32_t)sizeof(exe);
    if (_NSGetExecutablePath(exe, &exe_len) != 0) {
        fprintf(stderr, "cannot locate this executable\n");
        return 1;
    }
    char dir_buf[4096];
    snprintf(dir_buf, sizeof(dir_buf), "%s", exe);
    char *dir = dirname(dir_buf);

    char lib_path[4200];
    snprintf(lib_path, sizeof(lib_path), "%s/liblumen.dylib", dir);
    void *lib = dlopen(lib_path, RTLD_NOW);
    if (lib == NULL) {
        lib = dlopen("liblumen.dylib", RTLD_NOW);
    }
    if (lib == NULL) {
        fprintf(stderr, "cannot open %s: %s\n", lib_path, dlerror());
        return 1;
    }

    abi_version_fn abi = (abi_version_fn)dlsym(lib, "lumen_abi_version");
    new_from_lmna_fn new_app =
        (new_from_lmna_fn)dlsym(lib, "lumen_app_new_from_lmna");
    run_fn run = (run_fn)dlsym(lib, "lumen_app_run");
    run_headless_fn run_headless =
        (run_headless_fn)dlsym(lib, "lumen_app_run_headless");
    last_error_fn last_error = (last_error_fn)dlsym(lib, "lumen_last_error");
    if (abi == NULL || new_app == NULL || run == NULL || run_headless == NULL) {
        fprintf(stderr, "%s is missing a required entry point\n", lib_path);
        return 1;
    }

    uint32_t packed = abi();
    uint32_t got_major = packed >> 16;
    uint32_t got_minor = (packed >> 8) & 0xFFu;
    if (got_major != WANT_ABI_MAJOR || got_minor < WANT_ABI_MINOR) {
        fprintf(stderr,
                "liblumen ABI mismatch: this app needs %u.%u.x, the library "
                "reports %u.%u.x\n",
                WANT_ABI_MAJOR, WANT_ABI_MINOR, got_major, got_minor);
        return 1;
    }

    void *app = new_app(data, (size_t)size, dir);
    if (app == NULL) {
        const char *msg = last_error ? last_error() : NULL;
        fprintf(stderr, "cannot start the app: %s\n", msg ? msg : "(no detail)");
        return 1;
    }

    uint32_t status = headless ? run_headless(app, ticks) : run(app);
    if (status != 0) {
        const char *msg = last_error ? last_error() : NULL;
        fprintf(stderr, "the app failed (status %u): %s\n", status,
                msg ? msg : "(no detail)");
        return 1;
    }
    return 0;
}
"#;

/// A platform to package for, named the way the release assets are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    /// Release asset name, for example `linux-x86_64`.
    name: &'static str,
    /// Operating system family: `linux`, `macos`, or `windows`.
    os: Os,
}

/// The operating system a target runs on. Everything platform-specific about
/// packaging follows from this, not from the architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Os {
    Linux,
    Macos,
    Windows,
}

impl Target {
    /// Every target the release channel publishes toolchain files for.
    const ALL: [Target; 6] = [
        Target {
            name: "linux-x86_64",
            os: Os::Linux,
        },
        Target {
            name: "linux-aarch64",
            os: Os::Linux,
        },
        Target {
            name: "macos-x86_64",
            os: Os::Macos,
        },
        Target {
            name: "macos-aarch64",
            os: Os::Macos,
        },
        Target {
            name: "windows-x86_64",
            os: Os::Windows,
        },
        Target {
            name: "windows-aarch64",
            os: Os::Windows,
        },
    ];

    /// The target name for a release-asset name, or `None` for a name no
    /// release covers.
    pub(crate) fn parse(name: &str) -> Option<Target> {
        Target::ALL.into_iter().find(|t| t.name == name)
    }

    /// The release-asset name of this target, e.g. `linux-x86_64`.
    pub(crate) fn name(self) -> &'static str {
        self.name
    }

    /// The platform this `lumenc` is running on.
    pub(crate) fn host() -> Target {
        let os = if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else {
            "linux"
        };
        let arch = if cfg!(target_arch = "aarch64") {
            "aarch64"
        } else {
            "x86_64"
        };
        Target::parse(&format!("{os}-{arch}")).unwrap_or(Target {
            name: "linux-x86_64",
            os: Os::Linux,
        })
    }

    /// The extension a shared library has on this target, which is what
    /// candela adds to a `dylib` path that names none.
    pub(crate) fn dylib_extension(self) -> &'static str {
        match self.os {
            Os::Windows => "dll",
            Os::Macos => "dylib",
            Os::Linux => "so",
        }
    }

    /// File name of the launcher stub for this target.
    fn stub_name(self) -> String {
        match self.os {
            Os::Windows => format!("{STUB_STEM}.exe"),
            _ => STUB_STEM.to_string(),
        }
    }

    /// File name of the crash helper a packaged app starts beside itself.
    fn crash_helper_name(self) -> String {
        match self.os {
            Os::Windows => format!("{CRASH_HELPER_STEM}.exe"),
            _ => CRASH_HELPER_STEM.to_string(),
        }
    }

    /// File name of the shared Lumen runtime library for this target.
    fn lib_name(self) -> &'static str {
        match self.os {
            Os::Windows => "lumen.dll",
            Os::Macos => "liblumen.dylib",
            Os::Linux => "liblumen.so",
        }
    }

    /// File name the packaged app executable gets.
    fn exe_name(self, app: &str) -> String {
        match self.os {
            Os::Windows => format!("{app}.exe"),
            _ => app.to_string(),
        }
    }

    /// File name of the shared engine the C library links on Linux and macOS.
    /// Distinct from [`Self::lib_name`], which is the C library an app opens:
    /// the two are different crate targets and cannot share a file name.
    fn linked_engine_name(self) -> &'static str {
        match self.os {
            Os::Macos => "liblumen_engine.dylib",
            // Windows has the engine inside the C library and never asks,
            // but the name is the one cargo would write.
            Os::Windows => "lumen_engine.dll",
            Os::Linux => "liblumen_engine.so",
        }
    }

    /// The Rust target triple for this platform, for an SDK app whose own
    /// toolchain does the cross-compiling.
    pub(crate) fn rust_triple(self) -> &'static str {
        match self.name {
            "linux-x86_64" => "x86_64-unknown-linux-gnu",
            "linux-aarch64" => "aarch64-unknown-linux-gnu",
            "macos-x86_64" => "x86_64-apple-darwin",
            "macos-aarch64" => "aarch64-apple-darwin",
            "windows-aarch64" => "aarch64-pc-windows-msvc",
            _ => "x86_64-pc-windows-msvc",
        }
    }

    /// Release asset holding this target's toolchain files.
    fn archive_name(self) -> String {
        match self.os {
            Os::Windows => format!("lumen-{}.zip", self.name),
            _ => format!("lumen-{}.tar.gz", self.name),
        }
    }

    /// Release asset holding this target's bundled runtime modules, published
    /// beside the toolchain archive by the Unix release legs. Windows has no
    /// modules archive: the same capabilities are compiled in there.
    fn modules_archive_name(self) -> String {
        format!("lumen-modules-{}.tar.gz", self.name)
    }

    /// Release asset holding this target's link kit: the recorded link line of
    /// the static launcher and every file that link read. Published by every
    /// leg, Windows included - the kit is what lets a machine with no Rust
    /// toolchain link an app's modules in, and that is not a Unix shape.
    pub(crate) fn linkkit_archive_name(self) -> String {
        format!("lumen-linkkit-{}.tar.gz", self.name)
    }

    /// Release asset holding this target's engine kit: the recorded link of
    /// the engine's shared library (`lumen.dll` on Windows) and every file
    /// that link read. `lumenc package` replays it to give a folder package
    /// an engine carrying only the capabilities the app uses. Its own asset
    /// rather than part of the link kit, so neither download carries the
    /// other.
    pub(crate) fn enginekit_archive_name(self) -> String {
        format!("lumen-enginekit-{}.tar.gz", self.name)
    }
}

/// Entry: `lumenc package <app_dir> [<out_dir>] [--name <n>] [--target <t>]
/// [--lib-dir <dir>] [--no-hooks]`.
pub fn cmd_package(args: impl Iterator<Item = String>) -> ExitCode {
    const PACKAGE_USAGE: &str = "lumenc package - assemble a folder to ship

USAGE:
    lumenc package <app_dir> [<out_dir>] [--name N] [--target T]
                   [--lib-dir <dir>] [--static] [--zip] [--no-hooks]
                   [--offline]

Assembles the app executable, the Lumen runtime library, and the app's
files into a folder that runs on a machine with no Lumen installation. A
markup app is compiled into the executable, pages and all; an SDK app is
built by its own toolchain and the folder assembled around what that
produced. The engine in the folder is linked for the app from the release's
engine kit, carrying only the capabilities it uses ([capabilities] in
lumen.toml settles any). <out_dir> defaults to <app_dir>/dist/<name>.

    --name N          Package name (default: the app directory's name).
    --target T        Package for another platform (linux-x86_64 |
                      linux-aarch64 | macos-x86_64 | macos-aarch64 |
                      windows-x86_64 | windows-aarch64), fetching that
                      platform's files from the release channel. An SDK
                      app's own toolchain does the cross-compiling.
    --lib-dir DIR     Take the platform's files from DIR instead of the
                      release channel.
    --static          Write one executable with the engine and the app's
                      declared modules linked into it, instead of a
                      folder of shared libraries. Markup apps, this
                      machine's platform, and a C toolchain.
    --zip             Also write <out_dir>.zip, the whole folder in one
                      file to hand to someone.
    --no-hooks        Skip the app's prebuild [[hooks]].
    --offline         Resolve the app's registry packages from what is
                      already downloaded, and never reach the network.";
    let mut no_hooks = false;
    let mut want_static = false;
    let mut want_zip = false;
    let mut name: Option<String> = None;
    let mut lib_dir: Option<PathBuf> = None;
    let mut target = Target::host();
    let mut positional: Vec<String> = Vec::new();
    let mut args = args;
    while let Some(a) = args.next() {
        match a.as_str() {
            h if crate::is_help_flag(h) => {
                println!("{PACKAGE_USAGE}");
                return ExitCode::SUCCESS;
            }
            "--no-hooks" => no_hooks = true,
            "--static" => want_static = true,
            "--zip" => want_zip = true,
            "--name" => match args.next() {
                Some(v) => name = Some(v),
                None => return usage_error("--name needs a value"),
            },
            "--lib-dir" => match args.next() {
                Some(v) => lib_dir = Some(PathBuf::from(v)),
                None => return usage_error("--lib-dir needs a directory"),
            },
            "--target" => match args.next() {
                Some(v) => match Target::parse(&v) {
                    Some(t) => target = t,
                    None => return unknown_target(&v),
                },
                None => return usage_error("--target needs a platform name"),
            },
            other => positional.push(other.to_string()),
        }
    }

    let mut positional = positional.into_iter();
    let Some(src) = positional.next() else {
        return usage_error("missing <app_dir>");
    };
    let out_arg = positional.next();
    if let Some(unexpected) = positional.next() {
        return usage_error(&format!("unexpected extra argument '{unexpected}'"));
    }

    // Every asset path baked into the artifact is joined onto this, and the
    // packaged copy needs those paths relative to the app rather than to
    // wherever `lumenc` was run from.
    let src_path = match std::fs::canonicalize(&src) {
        Ok(p) if p.is_dir() => p,
        Ok(_) => return usage_error(&format!("'{src}' is not a directory")),
        Err(e) => return usage_error(&format!("'{src}': {e}")),
    };

    let cfg = crate::LumenToml::load_or_default(&src_path).unwrap_or_default();
    let kind = crate::app_kind::resolve(&src_path, cfg.app.kind);

    // Freezing a Python app runs the interpreter's own machinery against the
    // interpreter it is running under, which is this machine's. There is no
    // flag that makes it emit another platform's executable.
    if kind == AppKind::Python && target != Target::host() {
        eprintln!(
            "lumenc package: a Python app is frozen against the interpreter doing the \
             freezing, so it can only be packaged for the platform you are on. Package \
             it on a {} machine.",
            target.name
        );
        return ExitCode::from(2);
    }

    // What a desktop build of the app depends on: a library per module.
    let libraries = cfg.dependencies_for(lumen_modules::Target::Desktop);

    if want_static && let Some(refusal) = static_refusal(kind, target) {
        eprintln!("lumenc package: {refusal}");
        return ExitCode::from(2);
    }

    // A `path` source names a library that only exists as this machine's
    // build, so a folder for another platform cannot carry it, whatever kind
    // of library it is. A `bundled` module comes out of the release's modules
    // archive and a `version` one out of the registry, both built for the
    // target, and a folder that silently shipped without its modules is worse
    // than stopping.
    if !want_static && target != Target::host() {
        for dep in &libraries.0 {
            let ModuleSource::Path(_) = &dep.source else {
                continue;
            };
            eprintln!(
                "lumenc package: dependency '{}' comes from a path, and a local library \
                 is built for one platform: the file it names is a {} build, not a {} \
                 one. Package on a {} machine with its own build, or name a registry \
                 version.",
                dep.name,
                Target::host().name,
                target.name,
                target.name
            );
            return ExitCode::from(2);
        }
    }

    // Everything the app names in the registry, resolved for the platform
    // being packaged rather than for this one, so a cross-target folder
    // carries that target's builds. It runs before any dependency is judged,
    // because only the resolution says what a `version` entry is: a candela
    // package compiles into the app and ships everywhere, and a native
    // library is judged by what it exports.
    let resolved = match crate::package::lpm::resolve(
        &src_path,
        target.name,
        &crate::registry_requirements(&src_path, &[lumen_modules::Target::Desktop])
            .unwrap_or_default(),
        crate::package::lpm::Mode::of_invocation(),
    ) {
        Ok(resolved) => resolved,
        Err(e) => {
            eprintln!("lumenc package: {e}");
            return ExitCode::FAILURE;
        }
    };
    let shapes = classify(&src_path, &libraries, &resolved);
    let declared = Declared {
        cfg: &libraries,
        resolved: &resolved,
        shapes: &shapes,
    };

    if let Some(refusal) = dependency_refusal(kind, target, want_static, &declared) {
        eprintln!("lumenc package: {refusal}");
        return ExitCode::from(2);
    }

    let app_name = name.unwrap_or_else(|| {
        src_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "app".to_string())
    });
    let out_dir = out_arg
        .map(PathBuf::from)
        .unwrap_or_else(|| src_path.join(OUTPUT_ROOT).join(&app_name));
    // Writing the package over its own source would copy files onto
    // themselves. A subdirectory of the app is fine, and is the default.
    if std::fs::canonicalize(&out_dir).is_ok_and(|p| p == src_path) {
        return usage_error("the output directory cannot be the app directory itself");
    }

    if !no_hooks
        && let Err(e) = lumen_runtime::hooks::run_hooks(
            &cfg.hooks,
            lumen_runtime::hooks::HookWhen::Prebuild,
            &src_path,
        )
    {
        eprintln!("lumenc package: {e}");
        return ExitCode::FAILURE;
    }

    let assembled = match kind {
        AppKind::Markup if want_static => package_static(
            &src_path,
            &out_dir,
            &app_name,
            target,
            lib_dir.as_deref(),
            &declared,
            &cfg,
        ),
        AppKind::Markup => package(
            &src_path,
            &out_dir,
            &app_name,
            target,
            lib_dir.as_deref(),
            &declared,
            &cfg,
        ),
        _ => package_sdk(
            &src_path,
            &out_dir,
            &app_name,
            target,
            lib_dir.as_deref(),
            kind,
            &declared,
            &cfg,
        ),
    };
    let summary = match assembled {
        Ok(summary) => summary,
        Err(e) => {
            eprintln!("lumenc package: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("lumenc package: {summary}");

    if want_zip {
        match zip_package(&out_dir) {
            Ok(archive) => println!("lumenc package: wrote {}", archive.display()),
            Err(e) => {
                eprintln!("lumenc package: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}

/// Why `--static` cannot produce this package, or `None` when it can.
///
/// Both are the same shape of answer: the static path links one executable
/// out of a prebuilt kit, and the kit is one platform's link line holding the
/// full engine and the toolchain's own modules. Anything that needs a
/// different engine or a different platform is a from-source build, which
/// this path is not. What the app declares is judged after the registry
/// answers, by [`dependency_refusal`].
fn static_refusal(kind: AppKind, target: Target) -> Option<String> {
    if kind != AppKind::Markup {
        return Some(format!(
            "--static links the app into the launcher, and a {} app brings its own \
             executable from its own toolchain. Package it without --static.",
            language_of(kind)
        ));
    }
    if target != Target::host() {
        return Some(format!(
            "--static is for this machine's own platform, and this package is for {}. The \
             link runs through the tools installed here, which produce {} binaries. \
             Package for {} on a {} machine, or drop --static.",
            target.name,
            Target::host().name,
            target.name,
            target.name
        ));
    }
    None
}

/// Why this package cannot carry one of the app's dependencies, or `None`
/// when it carries them all.
///
/// A candela package compiles into the app and a portable plugin loads into
/// any host, so neither is ever refused. A runtime module is the kind with
/// limits. One read off disk loads only into a shared engine, which a
/// Windows package and a `--static` executable do not have; one compiled into
/// the executable needs `--static`, and the kit it links from holds only the
/// modules that ship with the toolchain.
fn dependency_refusal(
    kind: AppKind,
    target: Target,
    want_static: bool,
    declared: &Declared<'_>,
) -> Option<String> {
    let windows = target.os == Os::Windows;
    // A Rust app's executable has the engine linked into it on every
    // platform, so there is no shared engine for a runtime module to load
    // into; a portable plugin loads into any host.
    if kind == AppKind::Rust
        && let Some(dep) = declared
            .cfg
            .0
            .iter()
            .find(|dep| matches!(declared.shape(&dep.name), Shape::Bundled | Shape::Module))
    {
        return Some(format!(
            "dependency '{}' is a runtime module, and a Rust app cannot carry one: its \
             executable has the engine linked in, and a runtime module loads only into a \
             shared engine. A portable plugin (a library exporting lumen_plugin_v1) loads \
             into a Rust app.",
            dep.name
        ));
    }
    for dep in &declared.cfg.0 {
        match declared.shape(&dep.name) {
            Shape::Script | Shape::Portable | Shape::Missing => {}
            Shape::Bundled if windows && !want_static => {
                return Some(if kind == AppKind::Markup {
                    format!(
                        "dependency '{}' is a runtime module, and a Windows package loads \
                         one only when it is compiled into the executable: no shared engine \
                         exists there for one to load into. Package it on a Windows machine \
                         with `lumenc package --static`, which links the modules that ship \
                         with the toolchain in.",
                        dep.name
                    )
                } else {
                    format!(
                        "dependency '{}' is a runtime module, and a Windows package of a {} \
                         app cannot carry one: no shared engine exists there for it to load \
                         into, and compiling modules in with --static is for markup apps.",
                        dep.name,
                        language_of(kind)
                    )
                });
            }
            Shape::Bundled => {}
            Shape::Module if windows => {
                return Some(format!(
                    "dependency '{}' comes from {} and is a runtime module, not a portable \
                     plugin (its library exports no lumen_plugin_v1), so no Windows package \
                     can carry it. A runtime module read off disk loads only into a shared \
                     engine, which Windows does not have, and --static compiles in only the \
                     modules that ship with the toolchain (`bundled = true`). A portable \
                     plugin loads on Windows.",
                    dep.name,
                    source_of(&dep.source)
                ));
            }
            Shape::Module if want_static => {
                return Some(format!(
                    "dependency '{}' comes from {} and is a runtime module, not a portable \
                     plugin (its library exports no lumen_plugin_v1), and --static links in \
                     only the modules that ship with the toolchain (`bundled = true`). \
                     Package without --static, and the library is staged beside the \
                     executable instead.",
                    dep.name,
                    source_of(&dep.source)
                ));
            }
            Shape::Module => {}
        }
    }
    None
}

/// Where a dependency comes from, for messages.
fn source_of(source: &ModuleSource) -> &'static str {
    match source {
        ModuleSource::Bundled => "the toolchain",
        ModuleSource::Path(_) => "a path",
        ModuleSource::Version(_) => "a version",
    }
}

/// Compile the app and link it into one executable from the link kit for this
/// platform. Returns the one-line summary to print.
///
/// No shared engine travels beside the executable: the engine, the launcher,
/// and the declared runtime modules are inside it. A portable plugin is not
/// linked; it stages into `modules/` the way the folder shape stages it,
/// because it loads into any host, this one included. The script standard
/// library travels too - the compiler linked into the executable reads it off
/// disk, and linking changes nothing about that.
///
/// The engine inside is the app's own: of the optional subsystems the kit
/// offers, the executable carries the ones `[capabilities]` names and, for
/// the rest, the ones the app's sources and `lumen.toml` select.
fn package_static(
    src: &Path,
    out: &Path,
    app_name: &str,
    target: Target,
    lib_dir: Option<&Path>,
    declared: &Declared<'_>,
    cfg: &crate::LumenToml,
) -> Result<String, String> {
    // What links in is what ships with the toolchain; everything else the
    // app declares was cleared by `dependency_refusal` as something that
    // travels beside the executable, or needs nothing at all.
    let (mut compiled, natives) = compile_for_desktop(src, lib_dir)?;
    // The script hosts the program names link in with the declared bundled
    // modules: a module compiled into the executable is the one it runs on.
    let hosts = WithHosts::new(declared, compiled_hosts(&compiled));
    let (bundled, beside): (Vec<_>, Vec<_>) = hosts
        .cfg
        .0
        .iter()
        .cloned()
        .partition(|dep| matches!(dep.source, ModuleSource::Bundled));
    let linked_deps = DependenciesCfg(bundled);
    let beside = DependenciesCfg(beside);

    let (kit, manifest) = crate::link::kit::open(KitKind::Static, target, lib_dir)?;
    let sources = crate::config::app_sources(src);
    let selected = CapabilityChoice {
        requested: &cfg.capabilities.0,
        sources: &sources,
        config: &cfg.raw,
        opaque: false,
    }
    .select(&manifest.capabilities)?;
    compiled.unlinked = crate::link::kit::unlinked(&manifest.capabilities, &selected);
    let artifact = build_artifact(compiled, src)?;

    std::fs::create_dir_all(out).map_err(|e| format!("create {}: {e}", out.display()))?;
    let exe_path = out.join(target.exe_name(app_name));
    let linked = crate::link::kit::link_app(
        &kit,
        &manifest,
        &exe_path,
        &artifact,
        &linked_deps,
        &selected,
    )?;
    let modules = linked.modules;
    // `--static` is this machine's own platform, so the installation's own
    // directories are the ones holding the library. The kit comes first: the
    // engine inside the executable is the one it was built from.
    let toolchain_dirs: Vec<PathBuf> = std::iter::once(kit.clone())
        .chain(search_dirs(lib_dir, true))
        .collect();
    stage_toolchain_files(&toolchain_dirs, lib_dir, target, &natives, out)?;
    let plugins = stage_modules(
        src,
        out,
        target,
        lib_dir,
        &Declared {
            cfg: &beside,
            ..*declared
        },
    )?;

    let copied = copy_app_files(src, out, CopyRules::markup())?;
    leave_out_compiled_dependencies(out, declared)?;
    copy_generated_outputs(src, out)?;

    Ok(format!(
        "linked {} for {} ({} app file{} beside it{}{}{})",
        exe_path.display(),
        target.name,
        copied,
        if copied == 1 { "" } else { "s" },
        match modules.len() {
            0 => String::new(),
            n => format!(
                ", {n} module{} compiled in: {}",
                if n == 1 { "" } else { "s" },
                modules.join(", ")
            ),
        },
        match plugins {
            0 => String::new(),
            n => format!(", {n} plugin{} beside it", if n == 1 { "" } else { "s" }),
        },
        match linked.capabilities.len() {
            0 => String::new(),
            n => format!(
                ", {n} capabilit{} compiled in: {}",
                if n == 1 { "y" } else { "ies" },
                linked.capabilities.join(", ")
            ),
        }
    ))
}

/// The language a kind is written in, for messages.
fn language_of(kind: AppKind) -> &'static str {
    match kind {
        AppKind::Rust => "Rust",
        AppKind::Cpp => "C++",
        AppKind::Python => "Python",
        AppKind::Markup => "markup",
    }
}

fn usage_error(msg: &str) -> ExitCode {
    eprintln!("lumenc package: {msg}");
    ExitCode::from(2)
}

fn unknown_target(name: &str) -> ExitCode {
    let known: Vec<&str> = Target::ALL.iter().map(|t| t.name).collect();
    eprintln!(
        "lumenc package: no target called '{name}'. Pick one of: {}",
        known.join(", ")
    );
    ExitCode::from(2)
}

/// Build an SDK app with its own toolchain, then assemble the same folder
/// shape around what that build produced. Returns the summary to print.
///
/// How each kind reaches the engine decides what travels beside its
/// executable. A C++ or Python app opens the shared C library, so that library
/// comes from the toolchain and is copied in. A Rust app links the engine
/// instead, and its own build already produced the library it linked, so that
/// one travels along with the standard library both were compiled against.
/// Windows is the exception: no linkable engine exists there, so a Rust app
/// carries the runtime inside itself and needs nothing beside it.
///
/// All three read their markup, stylesheet, and scripts at run time, so unlike
/// a markup app those files travel.
#[allow(clippy::too_many_arguments)]
fn package_sdk(
    src: &Path,
    out: &Path,
    app_name: &str,
    target: Target,
    lib_dir: Option<&Path>,
    kind: AppKind,
    declared: &Declared<'_>,
    cfg: &crate::LumenToml,
) -> Result<String, String> {
    let built = match kind {
        AppKind::Rust => build_rust_app(src, target)?,
        AppKind::Cpp => build_cpp_app(src, target)?,
        AppKind::Python => build_python_app(src, app_name, out)?,
        AppKind::Markup => return Err("markup apps are not packaged here".to_string()),
    };

    std::fs::create_dir_all(out).map_err(|e| format!("create {}: {e}", out.display()))?;
    let exe_path = out.join(target.exe_name(app_name));
    copy_executable(&built, &exe_path)?;

    // A Rust app has the engine linked into its executable, so no library
    // travels beside it; the toolchain files come from its own build, then
    // from the toolchain beside lumenc. The other two open the toolchain's
    // engine and take the toolchain's copy, relinked for the app where an
    // engine kit can be replayed. Their program is C++ or Python the source
    // scan cannot read, so every capability a use rule could want stays in
    // unless `[capabilities]` says otherwise.
    let (carried, library_dirs, modules, engine) = if kind == AppKind::Rust {
        if !cfg.capabilities.0.is_empty() {
            eprintln!(
                "lumenc package: a Rust app has the engine linked into its executable, so \
                 [capabilities] does not trim it; the package carries what that build linked"
            );
        }
        let modules = stage_modules(src, out, target, lib_dir, declared)?;
        let mut dirs = build_dirs(&built);
        dirs.extend(search_dirs(lib_dir, true));
        (0, dirs, modules, None)
    } else {
        let toolchain = locate_toolchain(target, lib_dir)?;
        let sources = crate::config::app_sources(src);
        let choice = CapabilityChoice {
            requested: &cfg.capabilities.0,
            sources: &sources,
            config: &cfg.raw,
            opaque: true,
        };
        // The app reads its markup and scripts at run time, from source, so
        // it runs on the source host of each language it ships.
        let hosts = WithHosts::new(declared, source_hosts(src, lib_dir));
        let shipped = ship_runtime(src, out, target, lib_dir, &toolchain, &hosts, &choice)?;
        (
            shipped.carried,
            vec![toolchain.dir],
            shipped.modules,
            Some(shipped.engine),
        )
    };
    // The app compiles its scripts when it starts, so the native libraries
    // they import travel as they do for a compiled markup app.
    let libs = candela_natives::candela_libs().map(|(libs, _)| libs);
    let natives = Natives::imported_by(src, &[], libs.as_deref());
    stage_toolchain_files(&library_dirs, lib_dir, target, &natives, out)?;

    // The freezer's own scratch directories sit under the output so they never
    // touch the app; the package itself has no use for them.
    if kind == AppKind::Python {
        let _ = std::fs::remove_dir_all(out.join(".build"));
    }

    let copied = copy_app_files(src, out, CopyRules::sdk(kind))?;
    leave_out_compiled_dependencies(out, declared)?;
    Ok(format!(
        "wrote {} from the {} build ({} app file{} beside it, {}{}{})",
        exe_path.display(),
        language_of(kind),
        copied,
        if copied == 1 { "" } else { "s" },
        match carried {
            0 => "runtime linked in".to_string(),
            n => format!("with {n} shared librar{}", if n == 1 { "y" } else { "ies" }),
        },
        match modules {
            0 => String::new(),
            n => format!(", {n} module{}", if n == 1 { "" } else { "s" }),
        },
        engine.map(|e| e.summary()).unwrap_or_default(),
    ))
}

/// What [`ship_runtime`] put beside the executable.
struct Shipped {
    /// How many shared libraries travel: the C library, the engine and the
    /// standard library where those are separate files.
    carried: usize,
    /// How many runtime modules were staged.
    modules: usize,
    /// The engine the package carries.
    engine: Engine,
}

/// Put the runtime an app opens beside its executable: the C library, and on
/// Linux and macOS the shared engine and the standard library, with the
/// app's runtime modules staged into `modules/`.
///
/// The engine is the app's own when an engine kit can be replayed here (see
/// [`crate::link::engine`]): of the optional capabilities, it carries the
/// ones `choice` selects, and it keeps only what the files beside it resolve
/// against it, which is why the modules are staged first. Otherwise the
/// toolchain's engine travels whole, and a line says why.
///
/// A toolchain whose `liblumen` carries the engine compiled in rather than
/// beside it (older releases, a trimmed `--lib-dir`) has no engine to relink
/// on Linux and macOS, and its `liblumen` needs nothing beside it, so the
/// engine and standard library are absent there unless the app declares a
/// runtime module: one read off disk loads only into the shared engine, and a
/// package that quietly shipped without it would refuse every module at
/// startup.
fn ship_runtime(
    src: &Path,
    out: &Path,
    target: Target,
    lib_dir: Option<&Path>,
    toolchain: &Toolchain,
    with_hosts: &WithHosts<'_>,
    choice: &CapabilityChoice<'_>,
) -> Result<Shipped, String> {
    let declared = &with_hosts.declared();
    let hosts = &with_hosts.modules;
    let lib = out.join(target.lib_name());
    let mut consumers = Vec::new();
    let mut carried = 1;
    let full = if target.os == Os::Windows {
        // The engine is compiled into the C library there, so the library
        // is what gets relinked, and the script hosts link into it: no file
        // beside it could be opened.
        toolchain.lib.clone()
    } else {
        copy_c_engine(out, target, toolchain)?;
        consumers.push(lib.clone());
        let engine = toolchain.dir.join(target.linked_engine_name());
        if !engine.is_file() {
            if declared.needs_shared_engine() {
                return Err(format!(
                    "this app declares a runtime module, but the toolchain in {} has no {} to \
                     ship beside it, and runtime modules need the shared engine. Use a \
                     toolchain built with the dynamic engine (any current release), or pass \
                     --lib-dir at one.",
                    toolchain.dir.display(),
                    target.linked_engine_name()
                ));
            }
            let modules = stage_modules(src, out, target, lib_dir, declared)?;
            let engine = crate::link::engine::without_kit(
                choice,
                format!(
                    "the toolchain in {} has the engine compiled into {}",
                    toolchain.dir.display(),
                    target.lib_name()
                ),
            )?;
            say_full(&engine);
            return Ok(Shipped {
                carried,
                modules,
                engine,
            });
        }
        consumers.push(copy_shared_std(out, target, toolchain)?);
        carried += 2;
        engine
    };

    let off_disk = DependenciesCfg(
        declared
            .cfg
            .0
            .iter()
            .filter(|dep| !hosts.0.iter().any(|host| host.name == dep.name))
            .cloned()
            .collect(),
    );
    let staged = if target.os == Os::Windows {
        Declared {
            cfg: &off_disk,
            ..*declared
        }
    } else {
        Declared { ..*declared }
    };
    let modules = stage_modules(src, out, target, lib_dir, &staged)?;
    if let Ok(entries) = std::fs::read_dir(out.join("modules")) {
        consumers.extend(entries.flatten().map(|e| e.path()).filter(|p| p.is_file()));
    }
    let engine_out = if target.os == Os::Windows {
        lib
    } else {
        out.join(target.linked_engine_name())
    };
    let engine = crate::link::engine::engine_for_app(&EngineJob {
        target,
        lib_dir,
        full: &full,
        out: &engine_out,
        consumers: &consumers,
        modules: hosts,
        choice,
    })?;
    say_full(&engine);
    Ok(Shipped {
        carried,
        modules,
        engine,
    })
}

/// The directories a cargo build leaves its companions in, relative to the
/// executable it produced: the profile directory itself, and the one above it
/// for an example, which cargo writes into a subdirectory of that profile.
fn build_dirs(built: &Path) -> Vec<PathBuf> {
    [built.parent(), built.parent().and_then(Path::parent)]
        .into_iter()
        .flatten()
        .map(Path::to_path_buf)
        .collect()
}

/// Copy the shared C library an app opens at run time, from the toolchain.
fn copy_c_engine(out: &Path, target: Target, toolchain: &Toolchain) -> Result<(), String> {
    let lib_dest = out.join(target.lib_name());
    std::fs::copy(&toolchain.lib, &lib_dest)
        .map(|_| ())
        .map_err(|e| {
            format!(
                "copy {} -> {}: {e}",
                toolchain.lib.display(),
                lib_dest.display()
            )
        })
}

/// The one line a package that carries the full engine prints, saying why.
fn say_full(engine: &Engine) {
    if let Engine::Full { why } = engine {
        eprintln!("lumenc package: the package carries the full engine: {why}");
    }
}

/// Copy the standard library the shared engine was built against, from the
/// toolchain directory beside it.
///
/// It is matched by its `libstd-<hash>` name in that directory; when the
/// directory holds none (a source tree running against `target/release`),
/// the compiler that built it is asked. That fallback is meaningful only when
/// packaging for this machine's own target: a cross-target engine was built
/// by the release's compiler, not the local one, and a locally resolved
/// libstd would fail symbol resolution at the app's first start rather than
/// here. Cross-target packaging therefore requires the libstd staged beside
/// the fetched engine, and reports the missing file now instead.
///
/// Returns the copy's path.
fn copy_shared_std(out: &Path, target: Target, toolchain: &Toolchain) -> Result<PathBuf, String> {
    let engine = target.linked_engine_name();
    let (prefix, ext) = match target.os {
        Os::Macos => ("libstd-", "dylib"),
        _ => ("libstd-", "so"),
    };
    let std_lib = find_shared_std(&toolchain.dir, prefix, ext).or_else(|| {
        // Host-target only: see the doc comment - asking the local rustc for
        // a libstd to pair with another release's engine defers the failure
        // to the packaged app's first start.
        (target == Target::host())
            .then(|| local_shared_std(target).ok().flatten())
            .flatten()
    });
    match std_lib {
        Some(std_lib) => {
            let dest = out.join(std_lib.file_name().unwrap_or_default());
            std::fs::copy(&std_lib, &dest)
                .map_err(|e| format!("copy {} -> {}: {e}", std_lib.display(), dest.display()))?;
            Ok(dest)
        }
        None => Err(format!(
            "the toolchain in {} ships {engine} but no libstd beside it, and the \
             dynamic engine cannot start without the standard library it was built \
             against",
            toolchain.dir.display()
        )),
    }
}

/// Copy the script standard library into the package, from the first of
/// `dirs` that holds one, and the native libraries `natives` names beside it.
///
/// The modules travel whole, whatever links the engine: a static executable
/// and a folder of shared libraries both carry the compiler that reads them.
/// The native libraries do not travel with them. They come from candela's
/// release for the package's target, and only the ones the app's scripts
/// import (see [`candela_natives`]).
///
/// A directory set without one is a hand-assembled `--lib-dir`, or a release
/// older than the tree, rather than an installation. That reports instead of
/// failing: an app whose scripts import nothing from the library ships
/// complete without it.
///
/// An empty tree counts as none. The download cache makes the root of every
/// subtree it was asked for, so a release that carried no library leaves one
/// behind, and a directory with nothing in it has nothing to copy either way.
fn stage_script_library(
    dirs: &[PathBuf],
    natives: &Natives,
    target: Target,
    out: &Path,
) -> Result<(), String> {
    candela_natives::stage_for_package(natives, target, out)?;
    let Some(from) = dirs
        .iter()
        .map(|dir| dir.join(SCRIPT_LIBRARY_DIR))
        .find(|tree| holds_something(tree))
    else {
        eprintln!(
            "lumenc package: warning: no {SCRIPT_LIBRARY_DIR}/ in {}, so the script standard \
             library does not travel and `import \"std/...\"` will not resolve in the package",
            searched(dirs)
        );
        return Ok(());
    };
    copy_tree_except(&from, &out.join(SCRIPT_LIBRARY_DIR), NATIVE_LIBRARY_DIR)
}

/// The directory in the script library tree the native libraries sit in,
/// which [`stage_script_library`] fills from the app's imports rather than
/// copying.
const NATIVE_LIBRARY_DIR: &str = "std_src";

/// [`copy_tree`], leaving out the entry named `skip` at the top of `from`.
fn copy_tree_except(from: &Path, to: &Path, skip: &str) -> Result<(), String> {
    let entries = std::fs::read_dir(from).map_err(|e| format!("read {}: {e}", from.display()))?;
    std::fs::create_dir_all(to).map_err(|e| format!("create {}: {e}", to.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("read {}: {e}", from.display()))?;
        if entry.file_name() == skip {
            continue;
        }
        let source = entry.path();
        let dest = to.join(entry.file_name());
        if source.is_dir() {
            copy_tree(&source, &dest)?;
        } else {
            std::fs::copy(&source, &dest)
                .map_err(|e| format!("copy {} -> {}: {e}", source.display(), dest.display()))?;
        }
    }
    Ok(())
}

/// Stage what every desktop package carries beside its executable, whichever
/// path built it: the script standard library with the native libraries in
/// `natives`, the crash helper, and the license files, each taken from the
/// first of `dirs` that holds it.
///
/// Every packaging path goes through here rather than staging these on its
/// own, so a path cannot ship the engine and leave its license text behind.
fn stage_toolchain_files(
    dirs: &[PathBuf],
    lib_dir: Option<&Path>,
    target: Target,
    natives: &Natives,
    out: &Path,
) -> Result<(), String> {
    stage_script_library(dirs, natives, target, out)?;
    stage_crash_helper(dirs, lib_dir, target, out)?;
    stage_license_files(dirs, lib_dir, out, "lumenc package")
}

/// Copy `lumen-crash` beside the executable, where a crashing app looks for
/// it. It sits beside the engine library a C++ or Python program opens too,
/// because the package root holds both.
///
/// `dirs` come first; for this machine's own platform the installation's
/// directories follow, since the helper beside `lumenc` is this platform's.
/// Another platform's helper only comes from that platform's files.
///
/// This reports rather than fails: a package without the helper runs, and a
/// crash in it still leaves the short report the app writes itself.
fn stage_crash_helper(
    dirs: &[PathBuf],
    lib_dir: Option<&Path>,
    target: Target,
    out: &Path,
) -> Result<(), String> {
    let name = target.crash_helper_name();
    let mut candidates: Vec<PathBuf> = dirs.to_vec();
    if target == Target::host() {
        for dir in search_dirs(lib_dir, true) {
            if !candidates.contains(&dir) {
                candidates.push(dir);
            }
        }
    }
    let Some(from) = candidates
        .iter()
        .map(|dir| dir.join(&name))
        .find(|p| p.is_file())
    else {
        eprintln!(
            "lumenc package: warning: no {name} in {}, so the package carries no crash \
             helper: a crash writes a short report and no minidump",
            searched(&candidates)
        );
        return Ok(());
    };
    copy_executable(&from, &out.join(&name))
}

/// The license files under the names an archive member carries, for a fetch
/// to take them along with what it was sent for.
pub(crate) fn license_members() -> Vec<String> {
    LICENSE_FILES.map(String::from).to_vec()
}

/// Stage the license files into the root of `out`, the output `command`
/// writes.
///
/// `dirs` are where the files the output ships came from, and they are tried
/// first; the installation's own directories (`--lib-dir`, the one holding
/// `lumenc`, `LUMEN_LIB_DIR`) come after them, because every toolchain this
/// `lumenc` takes files from is the same product under the same licenses, and
/// a download cache filled before the archives carried the files has none.
/// The files sit at the root of an installed toolchain while the binaries sit
/// in `bin/`, so each directory is tried with its parent. The first directory
/// holding all three wins, for the reason [`first_dir_with`] gives - a partial
/// directory cannot make a complete package.
///
/// This reports rather than fails. A toolchain assembled without them still
/// builds a working app, and a build that stops here would turn a missing
/// text file into a broken build.
pub(crate) fn stage_license_files(
    dirs: &[PathBuf],
    lib_dir: Option<&Path>,
    out: &Path,
    command: &str,
) -> Result<(), String> {
    let names = license_members();
    let mut candidates: Vec<PathBuf> = Vec::new();
    for dir in dirs.iter().cloned().chain(search_dirs(lib_dir, true)) {
        for candidate in [Some(dir.clone()), dir.parent().map(Path::to_path_buf)]
            .into_iter()
            .flatten()
        {
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
    }
    let Some(from) = first_dir_with(&candidates, &names) else {
        eprintln!(
            "{command}: warning: no {} in {}, so the output carries no license text for \
             the engine it ships",
            LICENSE_FILES.join(", "),
            searched(&candidates)
        );
        return Ok(());
    };
    for name in LICENSE_FILES {
        std::fs::copy(from.join(name), out.join(name)).map_err(|e| {
            format!(
                "copy {} -> {}: {e}",
                from.join(name).display(),
                out.join(name).display()
            )
        })?;
    }
    Ok(())
}

/// Whether `dir` is a directory holding at least one entry.
fn holds_something(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

/// Copy a directory whole, making what it needs on the way.
///
/// The source is read before the destination is made, so a directory that
/// cannot be read leaves nothing behind. [`stage_script_library`] has already
/// ruled that out for the tree it stages; the order is what keeps this and the
/// same walk in `build.rs` one behaviour.
fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let entries = std::fs::read_dir(from).map_err(|e| format!("read {}: {e}", from.display()))?;
    std::fs::create_dir_all(to).map_err(|e| format!("create {}: {e}", to.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("read {}: {e}", from.display()))?;
        let source = entry.path();
        let dest = to.join(entry.file_name());
        if source.is_dir() {
            copy_tree(&source, &dest)?;
        } else {
            std::fs::copy(&source, &dest)
                .map_err(|e| format!("copy {} -> {}: {e}", source.display(), dest.display()))?;
        }
    }
    Ok(())
}

/// What the app declares to load at run time, what the registry resolved of
/// it, and what each entry turned out to be. They travel together
/// everywhere: a declaration gives the name and the load order, the
/// resolution gives the file, and the shape says which packages can carry it.
struct Declared<'a> {
    cfg: &'a DependenciesCfg,
    resolved: &'a crate::package::lpm::Resolved,
    shapes: &'a BTreeMap<String, Shape>,
}

impl<'a> Declared<'a> {
    /// What `name` is. A name that was never classified is treated as the
    /// kind with the most limits, so a gap here refuses rather than ships.
    fn shape(&self, name: &str) -> Shape {
        self.shapes.get(name).copied().unwrap_or(Shape::Module)
    }

    /// Whether anything declared needs the shared engine beside the
    /// executable: a runtime module read off disk loads into nothing else.
    /// A candela package and a portable plugin do not, and a declaration with
    /// no library fails staging on its own.
    fn needs_shared_engine(&self) -> bool {
        self.cfg
            .0
            .iter()
            .any(|dep| matches!(self.shape(&dep.name), Shape::Bundled | Shape::Module))
    }
}

/// What an app declares, with the script hosts its compiled program names
/// added as bundled modules: the module each language runs on in a shipped
/// app. Owned, because the hosts are only known once the app is compiled.
struct WithHosts<'a> {
    cfg: DependenciesCfg,
    resolved: &'a crate::package::lpm::Resolved,
    shapes: BTreeMap<String, Shape>,
    /// The script hosts alone, as bundled entries.
    modules: DependenciesCfg,
}

/// The host modules a compiled program names.
fn compiled_hosts(compiled: &lumen_ir::artifact::CompiledApp) -> Vec<String> {
    compiled
        .scripts
        .iter()
        .map(|script| script.module.clone())
        .filter(|module| !module.is_empty())
        .collect()
}

/// The host modules an app that reads its scripts at run time needs: the
/// source host of each language a script file under the app is written in,
/// and of the default language when its markup has a `<script>` element.
fn source_hosts(src: &Path, lib_dir: Option<&Path>) -> Vec<String> {
    let table = lumen_modules::language::LanguageTable::discover(lib_dir).unwrap_or_default();
    let mut languages: Vec<String> = Vec::new();
    let mut inline = false;
    let mut stack = vec![src.to_path_buf()];
    let mut budget = 512usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if budget == 0 {
                break;
            }
            budget -= 1;
            let path = entry.path();
            if path.is_dir() {
                if !matches!(
                    path.file_name().and_then(|n| n.to_str()),
                    Some("target" | "node_modules" | "dist" | "build")
                ) {
                    stack.push(path);
                }
                continue;
            }
            if let Some(language) = table.language_of(&path) {
                languages.push(language.to_string());
            } else if path.extension().is_some_and(|e| e == "lmn")
                && std::fs::read_to_string(&path).is_ok_and(|text| text.contains("<script"))
            {
                inline = true;
            }
        }
    }
    if inline && let Some(language) = table.default_language() {
        languages.push(language.to_string());
    }
    languages.sort();
    languages.dedup();
    languages
        .iter()
        .filter_map(|language| table.source_provider(language))
        .map(|provider| provider.module.clone())
        .collect()
}

impl<'a> WithHosts<'a> {
    /// `declared` plus the host modules `names`.
    fn new(declared: &Declared<'a>, names: Vec<String>) -> Self {
        let modules = lumen_modules::language::with_implied(&DependenciesCfg::default(), &names);
        let cfg = lumen_modules::language::with_implied(declared.cfg, &names);
        let mut shapes = declared.shapes.clone();
        for module in &modules.0 {
            shapes.entry(module.name.clone()).or_insert(Shape::Bundled);
        }
        Self {
            cfg,
            resolved: declared.resolved,
            shapes,
            modules,
        }
    }

    /// The dependencies in the shape the staging and the engine steps read.
    fn declared(&self) -> Declared<'_> {
        Declared {
            cfg: &self.cfg,
            resolved: self.resolved,
            shapes: &self.shapes,
        }
    }
}

/// What each of `deps` is, once `resolved` says what the registry answered:
/// the table a [`Declared`] reads its shapes from.
fn classify(
    src: &Path,
    deps: &DependenciesCfg,
    resolved: &crate::package::lpm::Resolved,
) -> BTreeMap<String, Shape> {
    deps.0
        .iter()
        .map(|dep| {
            let file = match &dep.source {
                ModuleSource::Bundled => return (dep.name.clone(), Shape::Bundled),
                ModuleSource::Version(_)
                    if resolved.candela_roots.iter().any(|(n, _)| *n == dep.name) =>
                {
                    return (dep.name.clone(), Shape::Script);
                }
                ModuleSource::Version(_) => resolved.modules.get(&dep.name).cloned(),
                ModuleSource::Path(declared) => resolve_module_path(src, declared, &dep.name).ok(),
            };
            let shape = match file {
                None => Shape::Missing,
                Some(file) if crate::package::library::is_portable_plugin(&file) => Shape::Portable,
                Some(_) => Shape::Module,
            };
            (dep.name.clone(), shape)
        })
        .collect()
}

/// What one declared dependency is, as far as packaging it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// A candela package: script source compiled into the app's artifact,
    /// with nothing to stage.
    Script,
    /// A runtime module that ships with the toolchain (`bundled = true`).
    Bundled,
    /// A library exporting `lumen_plugin_v1`, which loads into any host.
    Portable,
    /// Any other library. The runtime opens it only as an engine-locked
    /// runtime module, beside a shared engine.
    Module,
    /// A declaration whose library is not there; staging names what it
    /// probed.
    Missing,
}

/// Stage the app's declared runtime modules into `<out>/modules/`, each
/// under the platform file name the loader probes a `modules/` directory
/// for. Returns how many were staged.
///
/// Every source stages a copy, wherever the declaration points: the loader
/// probes the declared path first and `modules/` after it, so a declaration
/// naming a path that exists only on the build machine (an absolute path, a
/// build tree the packager leaves behind) still resolves in the shipped
/// folder. A `version` source was resolved by `lpm` for the target being
/// packaged, so the library staged here is that target's build; a version
/// that cannot be resolved fails the package, because a shipped folder is
/// complete or it is wrong.
///
/// A Windows target arrives here with portable plugins and candela packages
/// only: a runtime module loads beside a Windows executable into nothing, so
/// `dependency_refusal` stops the package before any of this runs.
///
/// A `bundled` library is looked for where the target's toolchain files are,
/// and otherwise comes from the release's modules archive for the target,
/// fetched and cached the way those files are. For a target other than this
/// machine's, a `path` source is refused up front.
fn stage_modules(
    src: &Path,
    out: &Path,
    target: Target,
    lib_dir: Option<&Path>,
    declared: &Declared<'_>,
) -> Result<usize, String> {
    let Declared {
        cfg: deps,
        resolved,
        ..
    } = declared;
    if deps.0.is_empty() {
        return Ok(0);
    }
    let modules_dir = out.join("modules");
    let mut release_modules = None;
    let mut staged = 0usize;
    for dep in &deps.0 {
        let staged_name = module_file_names(&dep.name, target)
            .into_iter()
            .next()
            .expect("a name always has at least one spelling");
        let file = match &dep.source {
            ModuleSource::Path(declared) => resolve_module_path(src, declared, &dep.name)?,
            ModuleSource::Bundled => {
                bundled_module(&dep.name, target, lib_dir, deps, &mut release_modules)?
            }
            ModuleSource::Version(req) => match resolved.modules.get(&dep.name) {
                Some(file) => file.clone(),
                // A candela package declares no library to stage: its scripts
                // compiled into the app's artifact.
                None if resolved.candela_roots.iter().any(|(n, _)| *n == dep.name) => continue,
                None => {
                    return Err(format!(
                        "dependency '{}': version \"{req}\" was not resolved for {}",
                        dep.name,
                        target.name()
                    ));
                }
            },
        };
        std::fs::create_dir_all(&modules_dir)
            .map_err(|e| format!("create {}: {e}", modules_dir.display()))?;
        let dest = modules_dir.join(&staged_name);
        std::fs::copy(&file, &dest)
            .map_err(|e| format!("copy {} -> {}: {e}", file.display(), dest.display()))?;
        staged += 1;
    }
    Ok(staged)
}

/// The candidate file names of module `name` on `target`, staged spelling
/// first: the platform's library prefix and extension around the name, then
/// around cargo's underscored variant of it, which is how the release
/// archives spell a hyphenated module. [`library_spellings`] answers for the
/// platform the code runs on; a cross-target package needs the target's.
fn module_file_names(name: &str, target: Target) -> Vec<String> {
    let (prefix, suffix) = match target.os {
        Os::Windows => ("", ".dll"),
        Os::Macos => ("lib", ".dylib"),
        Os::Linux => ("lib", ".so"),
    };
    let mut names = vec![format!("{prefix}{name}{suffix}")];
    if name.contains('-') {
        names.push(format!("{prefix}{}{suffix}", name.replace('-', "_")));
    }
    names
}

/// The first of `names` that exists as a file in `dir`.
fn find_in_dir(dir: &Path, names: &[String]) -> Option<PathBuf> {
    names
        .iter()
        .map(|name| dir.join(name))
        .find(|c| c.is_file())
}

/// The release modules archive a package stages `bundled` dependencies from
/// when no directory on this machine holds them, resolved at most once per
/// package and downloaded at most once per cache.
struct ReleaseModules {
    version: Release,
    dir: PathBuf,
    fetched: bool,
}

/// Resolve a `bundled` module for `target`. The directories the target's
/// toolchain files are searched in answer first (for this machine's own
/// platform that includes the ones beside `lumenc`); otherwise the modules
/// archive the release publishes for the target answers, cached and fetched
/// exactly the way the target's toolchain archive is. A module the archive
/// does not carry fails the package naming both.
fn bundled_module(
    name: &str,
    target: Target,
    lib_dir: Option<&Path>,
    deps: &DependenciesCfg,
    release_modules: &mut Option<ReleaseModules>,
) -> Result<PathBuf, String> {
    let names = module_file_names(name, target);
    let dirs = search_dirs(lib_dir, target == Target::host());
    if let Some(hit) = dirs.iter().find_map(|dir| find_in_dir(dir, &names)) {
        return Ok(hit);
    }
    let cached = match release_modules {
        Some(cached) => cached,
        None => {
            let (version, dir) = component_cache(target.name).map_err(|why| {
                format!(
                    "dependency '{name}': no {} module library on this machine (looked in: \
                     {}), and none could be fetched: {why}. Pass --lib-dir at a directory \
                     holding it.",
                    target.name,
                    searched(&dirs)
                )
            })?;
            release_modules.insert(ReleaseModules {
                version,
                dir,
                fetched: false,
            })
        }
    };
    if let Some(hit) = find_in_dir(&cached.dir, &names) {
        return Ok(hit);
    }
    if !cached.fetched {
        fetch_modules_archive(&cached.version, target, &cached.dir, deps)?;
        cached.fetched = true;
        if let Some(hit) = find_in_dir(&cached.dir, &names) {
            return Ok(hit);
        }
    }
    Err(missing_from_archive(name, target, &cached.version, &names))
}

/// A module the release's modules archive does not carry. Naming the archive
/// and the file separates a module that does not exist from a release too
/// old to ship it.
fn missing_from_archive(name: &str, target: Target, from: &Release, names: &[String]) -> String {
    format!(
        "dependency '{name}': {} from {from} carries no {}, so the \
         package cannot ship it. Pass --lib-dir at a directory holding the {} build of \
         the module.",
        target.modules_archive_name(),
        names.join(" or "),
        target.name
    )
}

/// Resolve a `path`-source module declaration to the library file it names,
/// the way the runtime's loader does: the declared path itself when it has an
/// extension, otherwise the platform spellings of its final component, plus
/// the app's own `modules/` directory as the fallback.
fn resolve_module_path(src: &Path, declared: &str, name: &str) -> Result<PathBuf, String> {
    let base = {
        let declared = Path::new(declared);
        if declared.is_absolute() {
            declared.to_path_buf()
        } else {
            src.join(declared)
        }
    };
    let mut probed: Vec<PathBuf> = Vec::new();
    if base.extension().is_some() {
        if base.is_file() {
            return Ok(base);
        }
        probed.push(base);
    } else {
        let stem = base
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let parent = base.parent().unwrap_or(Path::new(".")).to_path_buf();
        for file in library_spellings(&stem) {
            probed.push(parent.join(file));
        }
    }
    for file in library_spellings(name) {
        probed.push(src.join("modules").join(file));
    }
    if let Some(hit) = probed.iter().find(|candidate| candidate.is_file()) {
        return Ok(hit.clone());
    }
    Err(format!(
        "dependency '{name}': no module library found to package.\nProbed:\n{}",
        probed
            .iter()
            .map(|p| format!("  {}", p.display()))
            .collect::<Vec<_>>()
            .join("\n")
    ))
}

/// The shared standard library this machine's Rust compiler holds for
/// `target`, asking `rustc` where its own target libraries live rather than
/// guessing at a sysroot layout.
fn local_shared_std(target: Target) -> Result<Option<PathBuf>, String> {
    let (prefix, ext) = match target.os {
        Os::Windows => ("std-", "dll"),
        Os::Macos => ("libstd-", "dylib"),
        Os::Linux => ("libstd-", "so"),
    };
    let mut command = std::process::Command::new("rustc");
    command.arg("--print").arg("target-libdir");
    if target != Target::host() {
        command.arg("--target").arg(target.rust_triple());
    }
    let output = command.output().map_err(|e| {
        format!("cannot run rustc: {e}. Packaging asks it where its shared standard library is.")
    })?;
    if !output.status.success() {
        return Err(format!(
            "rustc does not have the {} standard library installed. Add it with \
             `rustup target add {}`.",
            target.name,
            target.rust_triple()
        ));
    }
    let dir = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim().to_string());
    Ok(find_shared_std(&dir, prefix, ext))
}

/// The shared standard library in `dir`, if it holds one.
fn find_shared_std(dir: &Path, prefix: &str, ext: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        (name.starts_with(prefix) && name.ends_with(ext)).then(|| entry.path())
    })
}

/// Build a Rust SDK app and return the executable cargo produced.
///
/// The build command is the one `lumenc build` uses: a plain release build,
/// which links the engine into the executable (the prebuilt engine `lumenui`
/// points the compiler at is a set of compiled crates, not a shared library).
/// The extra flag makes cargo report where the executable landed,
/// which cannot be worked out from the app directory alone because a workspace
/// puts it under the workspace root rather than the app.
fn build_rust_app(src: &Path, target: Target) -> Result<PathBuf, String> {
    let cross = (target != Target::host()).then(|| target.rust_triple());
    let mut command = std::process::Command::new("cargo");
    command
        .current_dir(src)
        .arg("build")
        .arg("--release")
        .arg("--message-format=json-render-diagnostics")
        .stderr(std::process::Stdio::inherit());
    if let Some(triple) = cross {
        command.arg("--target").arg(triple);
    }
    // The app's build script compiles its UI; hand it this compiler.
    if let Ok(exe) = std::env::current_exe() {
        command.env(crate::app_kind::LUMENC_ENV, exe);
    }
    eprintln!("lumenc: cargo build --release (in {})", src.display());
    let output = command
        .output()
        .map_err(|e| format!("cannot run cargo: {e}. A Rust app is built with cargo."))?;
    if !output.status.success() {
        return Err("the cargo build failed".to_string());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut executable: Option<PathBuf> = None;
    for line in stdout.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("reason").and_then(|r| r.as_str()) != Some("compiler-artifact") {
            continue;
        }
        if let Some(path) = value.get("executable").and_then(|e| e.as_str()) {
            executable = Some(PathBuf::from(path));
        }
    }
    if let Some(path) = executable.filter(|p| p.is_file()) {
        return Ok(path);
    }
    // cargo names the file it wrote, which is the reliable answer because a
    // workspace puts it under the workspace root rather than the app. Fall
    // back to the conventional location for the cases where that path does not
    // resolve here, such as a cargo that builds somewhere else.
    conventional_cargo_executable(src, cross).ok_or_else(|| {
        format!(
            "the cargo build in {} produced no executable to package. A packaged app needs \
             a binary target; a library crate has nothing to ship.",
            src.display()
        )
    })
}

/// The release binary at the layout a single-crate cargo project uses:
/// `target/release/<package name>`, or `target/<triple>/release/<name>` when
/// cross-compiling, with the package name read from the manifest.
fn conventional_cargo_executable(src: &Path, cross: Option<&str>) -> Option<PathBuf> {
    let manifest = std::fs::read_to_string(src.join("Cargo.toml")).ok()?;
    let value = toml::from_str::<toml::Value>(&manifest).ok()?;
    let name = value
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())?;
    let windows = cross.map_or(cfg!(target_os = "windows"), |t| t.contains("windows"));
    let exe = if windows {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let mut candidate = src.join("target");
    if let Some(triple) = cross {
        candidate.push(triple);
    }
    let candidate = candidate.join("release").join(exe);
    candidate.is_file().then_some(candidate)
}

/// Build a C++ SDK app with CMake and return the executable it produced.
///
/// CMake names the binary in the project's own `CMakeLists.txt`, so there is
/// nothing to read it off; the build tree is searched for the executable it
/// wrote instead, and an ambiguous result is reported rather than guessed at.
fn build_cpp_app(src: &Path, target: Target) -> Result<PathBuf, String> {
    // CMake reads `CMAKE_TOOLCHAIN_FILE` from the environment, which is how a
    // cross build is configured; there is nothing for packaging to invent
    // here, so say plainly what is missing rather than running a build that
    // would quietly produce this machine's binary.
    if target != Target::host() && std::env::var_os("CMAKE_TOOLCHAIN_FILE").is_none() {
        return Err(format!(
            "cross-compiling a C++ app to {} needs a CMake toolchain file for that \
             platform. Set CMAKE_TOOLCHAIN_FILE to it and run this again.",
            target.name
        ));
    }
    let specs = crate::app_kind::dispatch(AppKind::Cpp, src, crate::app_kind::Mode::Build)
        .map_err(|e| e.to_string())?;
    for spec in &specs {
        eprintln!(
            "lumenc: {} {} (in {})",
            spec.program,
            spec.args.join(" "),
            spec.cwd.display()
        );
        let status = std::process::Command::new(&spec.program)
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .envs(spec.env.iter().map(|(k, v)| (k.clone(), v.clone())))
            .status()
            .map_err(|e| {
                format!(
                    "cannot run {}: {e}. A C++ app is built with CMake.",
                    spec.program
                )
            })?;
        if !status.success() {
            return Err(format!("the {} step failed", spec.program));
        }
    }

    let build_dir = src.join("build");
    let mut found = built_executables(&build_dir);
    match found.len() {
        0 => Err(format!(
            "the CMake build in {} produced no executable to package. Check that the \
             project defines an executable target.",
            build_dir.display()
        )),
        1 => Ok(found.remove(0)),
        _ => {
            // Newest wins, and the alternatives are named so the choice is
            // visible rather than silent.
            found.sort_by_key(|p| {
                std::fs::metadata(p)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
            });
            let chosen = found.pop().expect("more than one executable");
            eprintln!(
                "lumenc package: the CMake build produced more than one executable ({}); \
                 packaging the most recent, {}.",
                found
                    .iter()
                    .filter_map(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(", "),
                chosen.display()
            );
            Ok(chosen)
        }
    }
}

/// Freeze a Python SDK app into an executable and return it.
///
/// A Python app has no compiler of its own, so the executable comes from
/// PyInstaller: it bundles the interpreter, the app's modules, and their
/// dependencies into one file. Everything else about the package is the same
/// as for the other kinds - the shared Lumen library goes beside it, and the
/// app's markup and stylesheet travel, because a Python app reads those at run
/// time exactly as a C++ one does.
///
/// The build directories PyInstaller wants land under the output directory
/// rather than in the app, so freezing an app twice leaves nothing behind in
/// the source tree.
fn build_python_app(src: &Path, app_name: &str, out: &Path) -> Result<PathBuf, String> {
    let entry = crate::app_kind::python_entry(src)?;
    let work = out.join(".build");
    std::fs::create_dir_all(&work).map_err(|e| format!("create {}: {e}", work.display()))?;

    eprintln!(
        "lumenc: pyinstaller --onefile {entry} (in {})",
        src.display()
    );
    let status = std::process::Command::new("pyinstaller")
        .current_dir(src)
        .arg("--noconfirm")
        .arg("--onefile")
        .arg("--name")
        .arg(app_name)
        .arg("--distpath")
        .arg(work.join("dist"))
        .arg("--workpath")
        .arg(work.join("work"))
        .arg("--specpath")
        .arg(&work)
        .arg(&entry)
        .status()
        .map_err(|e| {
            format!(
                "cannot run pyinstaller: {e}. A Python app is frozen into an executable \
                 with it; install it with `pip install pyinstaller`."
            )
        })?;
    if !status.success() {
        return Err("the pyinstaller build failed".to_string());
    }

    let dist = work.join("dist");
    for name in [app_name.to_string(), format!("{app_name}.exe")] {
        let candidate = dist.join(&name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "pyinstaller wrote no executable into {}. Check its output above.",
        dist.display()
    ))
}

/// Every executable a CMake build tree holds, ignoring CMake's own machinery
/// and the libraries an executable links.
fn built_executables(build_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    // Multi-configuration generators (Visual Studio, Xcode) put the binary in
    // a per-configuration subdirectory; single-configuration ones do not.
    let roots = [
        build_dir.to_path_buf(),
        build_dir.join("Release"),
        build_dir.join("bin"),
    ];
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || !is_executable_file(&path) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let skipped_ext = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e, "so" | "dylib" | "a" | "lib" | "cmake" | "txt"));
            if skipped_ext || name.starts_with("CMake") || name == "Makefile" {
                continue;
            }
            out.push(path);
        }
    }
    out
}

/// Whether a path is a file the OS would run: the executable bit on Unix, a
/// `.exe` suffix on Windows.
fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    }
}

/// AOT-compile the app at `src` for the desktop, with bundled modules' web
/// halves looked up under `lib_dir` first, the way the rest of the package
/// finds its files, and every module without one read the way a run reads it.
/// What the script compiler warned about is printed to stderr, one line each.
///
/// Returned beside the compiled app: the candela native libraries its scripts
/// import, which the package ships.
fn compile_for_desktop(
    src: &Path,
    lib_dir: Option<&Path>,
) -> Result<(lumen_ir::artifact::CompiledApp, Natives), String> {
    let deps = crate::addons::compile_deps(src, BuildTarget::Desktop, lib_dir)?;
    let mut warnings = Vec::new();
    let compiled =
        crate::compile_app_with(src, None, &deps, &mut warnings).map_err(|e| e.to_string())?;
    for warning in &warnings {
        eprintln!("lumenc package: warning: {warning}");
    }
    let natives = crate::script_natives(src, &deps);
    Ok((compiled, natives))
}

/// Compile the app, gather the toolchain files, and write the folder.
/// Returns the one-line summary to print.
///
/// The runtime goes in before the executable: which engine the app ships
/// with decides what its artifact records about the capabilities left out.
fn package(
    src: &Path,
    out: &Path,
    app_name: &str,
    target: Target,
    lib_dir: Option<&Path>,
    declared: &Declared<'_>,
    cfg: &crate::LumenToml,
) -> Result<String, String> {
    let (mut compiled, natives) = compile_for_desktop(src, lib_dir)?;

    let toolchain = locate_toolchain(target, lib_dir)?;

    std::fs::create_dir_all(out).map_err(|e| format!("create {}: {e}", out.display()))?;

    // The script hosts the compiled program names travel the way a declared
    // bundled module does: staged beside the engine where modules are
    // opened, and linked into the engine on Windows, where none is.
    let hosts = WithHosts::new(declared, compiled_hosts(&compiled));
    let sources = crate::config::app_sources(src);
    let shipped = ship_runtime(
        src,
        out,
        target,
        lib_dir,
        &toolchain,
        &hosts,
        &CapabilityChoice {
            requested: &cfg.capabilities.0,
            sources: &sources,
            config: &cfg.raw,
            opaque: false,
        },
    )?;
    compiled.unlinked = shipped.engine.unlinked();
    let artifact = build_artifact(compiled, src)?;

    let exe_path = out.join(target.exe_name(app_name));
    let mut sidecar = false;
    match (target.os, cfg!(target_os = "macos")) {
        // A Mach-O signature covers the whole file, so the artifact goes in a
        // section instead of past the end. That needs a linker.
        (Os::Macos, true) => embed_via_cc(&exe_path, &artifact)?,
        (Os::Macos, false) => {
            copy_executable(&toolchain.stub, &exe_path)?;
            let path = out.join(format!("{app_name}.{ARTIFACT_EXT}"));
            std::fs::write(&path, &artifact)
                .map_err(|e| format!("write {}: {e}", path.display()))?;
            sidecar = true;
        }
        _ => {
            copy_executable(&toolchain.stub, &exe_path)?;
            append_artifact(&exe_path, &artifact)?;
        }
    }

    stage_toolchain_files(
        std::slice::from_ref(&toolchain.dir),
        lib_dir,
        target,
        &natives,
        out,
    )?;
    let modules = shipped.modules;

    let copied = copy_app_files(src, out, CopyRules::markup())?;
    leave_out_compiled_dependencies(out, declared)?;
    // Compiler-plugin outputs live under the dot-prefixed `.lumen/generated`
    // root, which the walk above deliberately skips; copy them explicitly so
    // a packaged app ships what its plugins produced.
    copy_generated_outputs(src, out)?;

    if sidecar {
        println!(
            "lumenc package: cross-packaging to macOS, so the app ships as \
             {app_name}.{ARTIFACT_EXT} beside the executable"
        );
    }
    Ok(format!(
        "wrote {} for {} ({} app file{} beside it{}{})",
        exe_path.display(),
        target.name,
        copied,
        if copied == 1 { "" } else { "s" },
        match modules {
            0 => String::new(),
            n => format!(", {n} module{}", if n == 1 { "" } else { "s" }),
        },
        shipped.engine.summary(),
    ))
}

/// Serialize the compiled app, with asset paths rewritten relative to the app
/// so they still resolve once the package is copied to another machine. The
/// compiler resolves them against the app directory on this machine, which is
/// the right answer for `lumenc run` and the wrong one for a shipped folder.
fn build_artifact(
    mut compiled: lumen_ir::artifact::CompiledApp,
    src: &Path,
) -> Result<Vec<u8>, String> {
    let mut outside: Vec<String> = Vec::new();
    relativize_asset_paths(&mut compiled.ir.root, src, &mut outside);
    for path in &outside {
        eprintln!(
            "lumenc package: warning: {path} is outside the app directory, so it is not \
             copied into the package"
        );
    }
    lumen_ir::artifact::serialize(&compiled).map_err(|e| e.to_string())
}

/// The toolchain files a package is assembled from, and the directory they
/// were found in - the launcher's shared runtime companions (the engine
/// dylib, the Rust standard library) are looked for there too.
#[derive(Debug)]
struct Toolchain {
    stub: PathBuf,
    lib: PathBuf,
    dir: PathBuf,
    /// Whether the files came from a published release (the download
    /// cache) rather than from a directory on this machine.
    from_release: bool,
}

/// Find the launcher stub and the shared runtime library for `target`.
///
/// The directories [`search_dirs`] lists come first: `--lib-dir`, and for
/// this machine's own platform the files shipped with the running `lumenc`
/// (what an installed toolchain has beside it) and `LUMEN_LIB_DIR` (a source
/// tree's build). When none holds them, they come from the cache for the
/// release [`release::resolve`] names, and are fetched from that release when
/// the cache is empty. That is the only way another platform's files arrive,
/// and it is how a `lumenc` with nothing beside it, such as a `cargo install`,
/// packages for its own.
///
/// A library for another platform, or one that came from a release, is
/// checked for reading the artifact format this `lumenc` writes; one that
/// does not is refused.
fn locate_toolchain(target: Target, lib_dir: Option<&Path>) -> Result<Toolchain, String> {
    let toolchain = find_toolchain(target, lib_dir)?;
    // Another platform's library is one the app is never run against here,
    // and a release's may not be the build of this `lumenc`, so a format it
    // cannot read would only show on the machine the package is shipped to.
    // It is checked before anything is written. This platform's files beside
    // this `lumenc` come with the installation that builds the artifact.
    if target != Target::host() || toolchain.from_release {
        crate::package::runtime_format::check_library(&toolchain.lib)?;
    }
    Ok(toolchain)
}

/// The search [`locate_toolchain`] runs, before the files it finds are
/// checked.
fn find_toolchain(target: Target, lib_dir: Option<&Path>) -> Result<Toolchain, String> {
    let wanted = [target.stub_name(), target.lib_name().to_string()];
    let dirs = search_dirs(lib_dir, target == Target::host());

    if let Some(dir) = first_dir_with(&dirs, &wanted) {
        return Ok(Toolchain {
            stub: dir.join(&wanted[0]),
            lib: dir.join(&wanted[1]),
            dir,
            from_release: false,
        });
    }
    let (version, dir) = component_cache(target.name)
        .map_err(|why| cannot_fetch(&wanted, Some(target.name), &dirs, &why))?;
    // The script standard library is part of what a package takes from
    // here, so a cache an older lumenc filled without it is as incomplete as
    // an empty one. A fetch always leaves the tree's root behind, so a
    // release that carries no library answers from the cache rather than
    // being downloaded again for every package.
    if first_dir_with(std::slice::from_ref(&dir), &wanted).is_none()
        || !dir.join(SCRIPT_LIBRARY_DIR).is_dir()
    {
        let optional: Vec<String> = dynamic_runtime_patterns(target)
            .into_iter()
            .chain(std::iter::once(target.crash_helper_name()))
            .chain(license_members())
            .collect();
        fetch_release_files(
            &version,
            &target.archive_name(),
            &Members {
                wanted: &wanted,
                optional: &optional,
                trees: &[SCRIPT_LIBRARY_DIR],
                layout: Unpack::Flat,
            },
            &dir,
            &format!(
                "A release older than app packaging ships no launcher; build the {} files \
                 yourself and pass --lib-dir instead.",
                target.name
            ),
        )?;
    }
    Ok(Toolchain {
        stub: dir.join(&wanted[0]),
        lib: dir.join(&wanted[1]),
        dir,
        from_release: true,
    })
}

/// The prebuilt runtime a web build copies beside the pages it emits.
#[derive(Debug)]
pub struct WebRuntimeFiles {
    /// The wasm runtime that loads the app's compiled artifact in a browser.
    pub wasm: PathBuf,
    /// The module glue that instantiates it.
    pub js: PathBuf,
}

/// Find the prebuilt web runtime through the same search [`locate_toolchain`]
/// runs for the launcher stub and the shared library: `--lib-dir` first, then
/// the files shipped with the running `lumenc`, then `LUMEN_LIB_DIR`, then the
/// cache for the release [`release::resolve`] names, which is filled from that
/// release when it is empty.
///
/// The runtime is one prebuilt pair for every app and every platform, so
/// unlike a package there is no target to pick: a web build on any machine
/// wants the same two files.
///
/// A `--lib-dir` says where the files are, so a build that names one and
/// comes up empty is answered rather than fetched: the caller already
/// decided which copy it wants.
pub fn locate_web_runtime(lib_dir_flag: Option<&Path>) -> Result<WebRuntimeFiles, String> {
    let wanted = [WEB_WASM.to_string(), WEB_JS.to_string()];
    let dirs = search_dirs(lib_dir_flag, true);

    if let Some(dir) = first_dir_with(&dirs, &wanted) {
        return Ok(WebRuntimeFiles {
            wasm: dir.join(&wanted[0]),
            js: dir.join(&wanted[1]),
        });
    }
    if let Some(dir) = lib_dir_flag {
        return Err(format!(
            "cannot find {WEB_WASM} and {WEB_JS} in {}.",
            dir.display()
        ));
    }

    let (version, dir) =
        component_cache(WEB_COMPONENT).map_err(|why| cannot_fetch(&wanted, None, &dirs, &why))?;
    if first_dir_with(std::slice::from_ref(&dir), &wanted).is_none() {
        fetch_release_files(
            &version,
            WEB_ARCHIVE,
            &web_archive_members(&wanted, &license_members()),
            &dir,
            "A release older than the web target ships no web runtime; build it yourself \
             and pass --lib-dir instead.",
        )?;
    }
    Ok(WebRuntimeFiles {
        wasm: dir.join(&wanted[0]),
        js: dir.join(&wanted[1]),
    })
}

/// What a web build takes out of the published web archive: the runtime pair
/// it was sent for, and the license files beside them when the release
/// carries them. The runtime carries the engine, so its license text has to
/// reach the cache the site is staged from; a release older than the files
/// still unpacks.
fn web_archive_members<'a>(wanted: &'a [String], licenses: &'a [String]) -> Members<'a> {
    Members {
        wanted,
        optional: licenses,
        trees: &[],
        layout: Unpack::Flat,
    }
}

/// The directories a toolchain artifact is looked for in before the download
/// cache, in order: the `--lib-dir` flag, the directory holding the running
/// `lumenc`, then `LUMEN_LIB_DIR`. The last two are skipped when `installed`
/// is false, which is another platform's files: an installation carries its
/// own platform's, never a second one's.
///
/// The cache comes after all of these and is not in the list, because naming
/// it means resolving which release this toolchain uses, and a build that
/// finds its files here should not need the network to say so.
pub(crate) fn search_dirs(lib_dir: Option<&Path>, installed: bool) -> Vec<PathBuf> {
    let exe_dir = installed
        .then(|| std::env::current_exe().ok())
        .flatten()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let env_dir = installed
        .then(|| std::env::var_os("LUMEN_LIB_DIR"))
        .flatten()
        .map(PathBuf::from);
    ordered_dirs(lib_dir, exe_dir, env_dir)
}

/// The search order itself, with the two directories [`search_dirs`] reads
/// from the process environment passed in.
fn ordered_dirs(
    lib_dir: Option<&Path>,
    exe_dir: Option<PathBuf>,
    env_dir: Option<PathBuf>,
) -> Vec<PathBuf> {
    [lib_dir.map(Path::to_path_buf), exe_dir, env_dir]
        .into_iter()
        .flatten()
        .collect()
}

/// The first of `dirs` holding every one of `names`. A directory carrying
/// some of them is passed over: a half-populated one cannot assemble
/// anything, and a later directory may be complete.
pub(crate) fn first_dir_with(dirs: &[PathBuf], names: &[String]) -> Option<PathBuf> {
    dirs.iter()
        .find(|dir| names.iter().all(|name| dir.join(name).is_file()))
        .cloned()
}

/// The searched directories as an error message names them.
fn searched(dirs: &[PathBuf]) -> String {
    if dirs.is_empty() {
        return "nowhere".to_string();
    }
    dirs.iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Files that are neither on this machine nor fetchable, and why. `why` is the
/// reason no release could be resolved, which is what separates a repository
/// with nothing published from a page that could not be reached.
pub(crate) fn cannot_fetch(
    names: &[String],
    target: Option<&str>,
    dirs: &[PathBuf],
    why: &str,
) -> String {
    let for_target = target.map(|t| format!(" for {t}")).unwrap_or_default();
    format!(
        "cannot find {} and {}{for_target}. Looked in: {}. They could not be fetched \
         either: {why}. Set LUMEN_LIB_DIR (or pass --lib-dir) to the directory holding \
         them.",
        names[0],
        names[1],
        searched(dirs)
    )
}

/// The release this toolchain fetches published files from, and the directory
/// they are cached in. Resolving the release is what makes the request, so
/// this is called only once the local directories have come up empty.
pub(crate) fn component_cache(component: &str) -> Result<(Release, PathBuf), String> {
    let from = release::resolve().map_err(|why| why.to_string())?;
    let dir = cache_dir_for(from.cache_name(), component).ok_or_else(|| {
        "there is no cache directory to download into on this machine".to_string()
    })?;
    if from == Release::Nightly {
        forget_an_earlier_nightly(&dir, receipt_written_at().or_else(executable_written_at));
    }
    if let Some(note) = release_note(&from, release::current()) {
        println!("{note}");
    }
    Ok((from, dir))
}

/// When the install receipt was last written, in seconds since the epoch: a
/// reinstall rewrites it, so this tells one install of the nightly from the
/// next, which the version number cannot.
fn receipt_written_at() -> Option<u64> {
    let modified = std::fs::metadata(release::receipt_path()?)
        .ok()?
        .modified()
        .ok()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// When the running `lumenc` was last written, for a nightly with no receipt:
/// an unpacked portable zip tells one nightly from the next by its own file.
fn executable_written_at() -> Option<u64> {
    let exe = std::env::current_exe().ok()?;
    let modified = std::fs::metadata(exe).ok()?.modified().ok()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// The file in a nightly cache directory that records which install filled it.
const NIGHTLY_STAMP: &str = ".installed-at";

/// Empty a nightly cache directory an earlier install of the nightly filled.
///
/// Every nightly carries the same tag and usually the same version, so the
/// cache cannot be keyed by either; the files of yesterday's nightly would
/// otherwise be reused by today's compiler. A reinstall rewrites the install
/// receipt, so the time it was written tells one install from the next, and a
/// directory stamped with another time is cleared before anything reads it. A
/// nightly unpacked from the portable zip has no receipt, and its own
/// executable's time stands in for it.
fn forget_an_earlier_nightly(dir: &Path, installed_at: Option<u64>) {
    let stamp = installed_at.map(|t| t.to_string()).unwrap_or_default();
    let recorded = std::fs::read_to_string(dir.join(NIGHTLY_STAMP)).ok();
    if recorded.as_deref() == Some(stamp.as_str()) {
        return;
    }
    let _ = std::fs::remove_dir_all(dir);
    if std::fs::create_dir_all(dir).is_ok() {
        let _ = std::fs::write(dir.join(NIGHTLY_STAMP), stamp);
    }
}

/// What to say when the files come from a release this build is not, which is
/// the normal case for a build made from source. Saying which release keeps
/// that visible rather than surprising.
fn release_note(from: &Release, current: &str) -> Option<String> {
    (!from.is_build_of(current)).then(|| {
        format!("lumenc: this build is {current}, and the toolchain files come from {from}")
    })
}

/// Where files that did not come with this installation are kept between
/// runs: under the platform cache directory, keyed by the release they came
/// from (its version, or `nightly`) and by `component` (a target name, or the
/// web runtime) so an upgrade never reuses the old ones.
fn cache_dir_for(version: &str, component: &str) -> Option<PathBuf> {
    Some(
        cache_root()?
            .join("toolchain")
            .join(version)
            .join(component),
    )
}

/// The directory everything `lumenc` downloads is cached under: `lumen` in
/// the platform cache directory.
pub(crate) fn cache_root() -> Option<PathBuf> {
    let base = if cfg!(target_os = "windows") {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library").join("Caches"))
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
    }?;
    Some(base.join("lumen"))
}

/// Copy a file and make it executable on Unix, since a copy keeps the source
/// permissions but an archive member may arrive without them.
fn copy_executable(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::copy(from, to)
        .map_err(|e| format!("copy {} -> {}: {e}", from.display(), to.display()))?;
    set_executable(to)
}

#[cfg(unix)]
pub(crate) fn set_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)
        .map_err(|e| format!("stat {}: {e}", path.display()))?
        .permissions();
    perms.set_mode(perms.mode() | 0o755);
    std::fs::set_permissions(path, perms).map_err(|e| format!("chmod {}: {e}", path.display()))
}

#[cfg(not(unix))]
pub(crate) fn set_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Append the artifact and the footer that says where it starts.
pub(crate) fn append_artifact(exe: &Path, artifact: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(exe)
        .map_err(|e| format!("open {}: {e}", exe.display()))?;
    file.write_all(artifact)
        .and_then(|()| file.write_all(FOOTER_MAGIC))
        .and_then(|()| file.write_all(&(artifact.len() as u64).to_le_bytes()))
        .map_err(|e| format!("write {}: {e}", exe.display()))
}

/// Build the macOS executable by compiling the C wrapper with the artifact
/// linked in as a Mach-O section. `cc` ad-hoc-signs the result, which is what
/// makes it runnable on Apple silicon.
fn embed_via_cc(exe: &Path, artifact: &[u8]) -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!("lumen-package-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    let wrapper = tmp.join("wrapper.c");
    let payload = tmp.join(format!("app.{ARTIFACT_EXT}"));
    std::fs::write(&wrapper, MACOS_WRAPPER_C)
        .map_err(|e| format!("write {}: {e}", wrapper.display()))?;
    std::fs::write(&payload, artifact).map_err(|e| format!("write {}: {e}", payload.display()))?;

    let status = std::process::Command::new("cc")
        .arg(&wrapper)
        .arg("-o")
        .arg(exe)
        .arg("-sectcreate")
        .arg("__LUMEN")
        .arg("__lmna")
        .arg(&payload)
        .status()
        .map_err(|e| {
            format!(
                "cannot run cc: {e}. A macOS package is linked, not appended, so it needs \
                 the Xcode Command Line Tools (xcode-select --install)."
            )
        })?;
    let _ = std::fs::remove_dir_all(&tmp);
    if !status.success() {
        return Err("cc failed to build the app executable".to_string());
    }
    Ok(())
}

/// What to leave behind when copying an app directory into a package: build
/// inputs and build trees, which differ per app kind.
struct CopyRules {
    /// Directory names never descended into.
    skip_dirs: &'static [&'static str],
    /// File extensions never copied.
    skip_exts: &'static [&'static str],
    /// Exact file names never copied.
    skip_files: &'static [&'static str],
}

impl CopyRules {
    /// A markup app: the markup, the stylesheet, and the scripts are all
    /// compiled into the executable, so they stay behind. They are what `src/`
    /// holds, and the directory itself has nothing else to ship.
    fn markup() -> Self {
        Self {
            skip_dirs: &["target", "src"],
            skip_exts: &["lmn", "css", "rhai", "lua", "cdl"],
            skip_files: &[],
        }
    }

    /// An SDK app: its markup, stylesheet, and scripts are read at run time by
    /// the app itself, so they travel. What stays behind is the source it was
    /// compiled from and the build tree that compile left.
    ///
    /// `src/` holds both of those - the app's markup beside the C++ / Rust /
    /// Python source it was built from - so the walk descends it and decides
    /// per file by extension rather than skipping the directory whole.
    fn sdk(kind: AppKind) -> Self {
        match kind {
            AppKind::Cpp => Self {
                skip_dirs: &["target", "build", "include"],
                skip_exts: &["cpp", "cc", "cxx", "h", "hpp"],
                skip_files: &["CMakeLists.txt"],
            },
            // The frozen executable carries the modules, so the sources stay
            // behind along with the interpreter's caches and the freezer's
            // recipe file.
            AppKind::Python => Self {
                skip_dirs: &["build", "dist", "__pycache__", ".venv", "venv"],
                skip_exts: &["py", "pyc", "spec"],
                skip_files: &["pyproject.toml", "requirements.txt"],
            },
            // The executable carries the UI its build script compiled, so
            // the markup, stylesheets and scripts stay behind with the Rust.
            _ => Self {
                skip_dirs: &["target"],
                skip_exts: &["rs", "lmn", "css", "cdl", "rhai", "lua"],
                skip_files: &[
                    "Cargo.toml",
                    "Cargo.lock",
                    "rust-toolchain.toml",
                    "rust-toolchain",
                ],
            },
        }
    }
}

/// Mirror `<src>/.lumen/generated` (compiler-plugin emit outputs) into the
/// package. Absent when the app declares no plugins, and nothing to do then.
fn copy_generated_outputs(src: &Path, out: &Path) -> Result<(), String> {
    let root = src.join(".lumen").join("generated");
    if !root.is_dir() {
        return Ok(());
    }
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let entries =
            std::fs::read_dir(&dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            // The walk is rooted at `src` and every entry is a real child,
            // so the prefix strips and the destination has a parent.
            let rel = path.strip_prefix(src).expect("walk stays under src");
            let dest = out.join(rel);
            let parent = dest.parent().expect("dest sits under out");
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
            std::fs::copy(&path, &dest)
                .map_err(|e| format!("copy {} -> {}: {e}", path.display(), dest.display()))?;
        }
    }
    Ok(())
}

/// Copy the app's own files into the package, at the same relative paths.
///
/// Everything the app directory holds travels except what the executable
/// already carries and what is not part of the shipped app: dotfiles, the
/// build inputs and outputs named by `rules`, the app's [`OUTPUT_ROOT`], and
/// whichever directory the package is being written into. Copying whole rather than only the files the
/// markup names is deliberate: an app reaches many of its files at run time,
/// through a script that plays a sound or a translation the locale picks, and
/// a static reading of the markup cannot see those.
fn copy_app_files(src: &Path, out: &Path, rules: CopyRules) -> Result<usize, String> {
    let mut count = 0usize;
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries =
            std::fs::read_dir(&dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.')
                || rules.skip_dirs.contains(&name.as_str())
                || rules.skip_files.contains(&name.as_str())
            {
                continue;
            }
            if path.is_dir() {
                // Never descend towards the package being written, and never
                // into the app's own output root, so a package or site an
                // earlier run left under `dist/` stays out of this one
                // wherever this one is written.
                let output_root = dir == src && name == OUTPUT_ROOT;
                if !output_root && !holds(&path, out) {
                    stack.push(path);
                }
                continue;
            }
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| rules.skip_exts.contains(&e))
            {
                continue;
            }
            let Ok(rel) = path.strip_prefix(src) else {
                continue;
            };
            let dest = out.join(rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create {}: {e}", parent.display()))?;
            }
            std::fs::copy(&path, &dest)
                .map_err(|e| format!("copy {} -> {}: {e}", path.display(), dest.display()))?;
            count += 1;
        }
    }
    Ok(count)
}

/// Take the dependencies that compiled into the app's program out of the
/// `lumen.toml` the package carries.
///
/// A candela package is script source the compile already built into the
/// program, so no library of it travels. The runtime reads `[dependencies]`
/// from that file at startup and loads each entry as a library, so an entry
/// left in would be looked for and reported missing. What a dependency is
/// comes from the platform the registry resolved it to ([`Shape::Script`]),
/// never from its name. The app's own `lumen.toml` is not touched.
fn leave_out_compiled_dependencies(out: &Path, declared: &Declared<'_>) -> Result<(), String> {
    let compiled: Vec<&str> = declared
        .cfg
        .0
        .iter()
        .filter(|dep| declared.shape(&dep.name) == Shape::Script)
        .map(|dep| dep.name.as_str())
        .collect();
    let path = out.join("lumen.toml");
    if compiled.is_empty() || !path.is_file() {
        return Ok(());
    }
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e| format!("parse {}: {e}", path.display()))?;
    let remove = |table: Option<&mut dyn toml_edit::TableLike>| {
        if let Some(table) = table {
            for name in &compiled {
                table.remove(name);
            }
        }
    };
    remove(
        doc.get_mut("dependencies")
            .and_then(toml_edit::Item::as_table_like_mut),
    );
    remove(
        doc.get_mut("target")
            .and_then(|target| target.get_mut("desktop"))
            .and_then(|desktop| desktop.get_mut("dependencies"))
            .and_then(toml_edit::Item::as_table_like_mut),
    );
    std::fs::write(&path, doc.to_string()).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Write the finished package into a single `.zip` beside it, and return
/// where it landed.
///
/// A folder is what runs; a zip is what gets sent. The archive holds the
/// folder itself, so unpacking it gives back the same directory rather than
/// scattering an executable and its libraries into whatever the reader had
/// open. The executable bit is recorded, which matters on Linux and macOS
/// where a lost permission is the difference between an app and a file that
/// will not start.
fn zip_package(out: &Path) -> Result<PathBuf, String> {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let name = out
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "package".to_string());
    let archive_path = out.with_extension("zip");
    let file = std::fs::File::create(&archive_path)
        .map_err(|e| format!("create {}: {e}", archive_path.display()))?;
    let mut zip = zip::ZipWriter::new(file);

    let mut stack = vec![out.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries =
            std::fs::read_dir(&dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let Ok(rel) = path.strip_prefix(out) else {
                continue;
            };
            // A zip names its members with forward slashes whatever wrote it,
            // so the separator is spelled out rather than taken from the
            // platform: a Windows-built archive with backslashes in it unpacks
            // as files with slashes in their names.
            let mut inside = name.clone();
            for part in rel.components() {
                inside.push('/');
                inside.push_str(&part.as_os_str().to_string_lossy());
            }
            let options =
                SimpleFileOptions::default().unix_permissions(if is_executable_file(&path) {
                    0o755
                } else {
                    0o644
                });
            zip.start_file(inside, options)
                .map_err(|e| format!("write {}: {e}", archive_path.display()))?;
            let bytes =
                std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
            zip.write_all(&bytes)
                .map_err(|e| format!("write {}: {e}", archive_path.display()))?;
        }
    }
    zip.finish()
        .map_err(|e| format!("finish {}: {e}", archive_path.display()))?;
    Ok(archive_path)
}

/// Whether `dir` is `inner` or holds it, comparing resolved paths so a
/// relative `dist/App` and an absolute output directory still match.
fn holds(dir: &Path, inner: &Path) -> bool {
    match (std::fs::canonicalize(dir), std::fs::canonicalize(inner)) {
        (Ok(dir), Ok(inner)) => inner.starts_with(&dir),
        _ => inner.starts_with(dir),
    }
}

// ============================================================
// Fetching another platform's toolchain files
// ============================================================

/// Download the `archive` published with release `version`, check it against
/// the checksums published beside it, and put the members `want` names in
/// `dest`. `hint` closes the message when the release does not carry them, and
/// says how to supply them by hand instead.
///
/// `version` is a release that exists, resolved by [`release::resolve`]. It is
/// never this binary's own version, which says nothing about what is published.
pub(crate) fn fetch_release_files(
    from: &Release,
    archive: &str,
    want: &Members<'_>,
    dest: &Path,
    hint: &str,
) -> Result<(), String> {
    fetch_verified_archive(
        &Publisher {
            base: release::asset_base(from),
            sums: SHA256SUMS.to_string(),
            name: from.to_string(),
            hint: format!(
                "Either there is no such release, or it is older than checksum publishing. \
                 {hint}"
            ),
        },
        archive,
        want,
        dest,
    )
}

/// The checksum file a Lumen release publishes beside its archives.
pub(crate) const SHA256SUMS: &str = "sha256sums.txt";

/// Where a verified download comes from, and what a message about it says.
///
/// Two publishers answer for downloads: the Lumen release channel, and the
/// registry's own releases, which is where `lpm` comes from. Both publish an
/// archive with a checksum file beside it, under different names, so one
/// fetch serves both and this carries what differs.
pub(crate) struct Publisher {
    /// Directory URL the archive and the checksum file both sit in.
    pub(crate) base: String,
    /// File name of the checksum list, in `sha256sum`'s own format.
    pub(crate) sums: String,
    /// What a message calls the publisher, for example `the v0.0.7 release`.
    pub(crate) name: String,
    /// How a message closes when the publisher does not carry what was asked
    /// for; it says how to supply the file by hand instead.
    pub(crate) hint: String,
}

/// Download `archive` from `from`, verify it against the checksums published
/// beside it, and write out the members `want` names into `dest`.
pub(crate) fn fetch_verified_archive(
    from: &Publisher,
    archive: &str,
    want: &Members<'_>,
    dest: &Path,
) -> Result<(), String> {
    println!("lumenc: fetching {archive} from {}", from.base);

    let sums = fetch_checksums(from)?;

    let archive_url = format!("{}/{archive}", from.base);
    let bytes =
        http_get(&archive_url).map_err(|e| format!("cannot download {archive_url}: {e}"))?;

    install_release_files(from, archive, &sums, &bytes, want, dest)
}

/// What a release archive is read for: which of its members are taken, and
/// where each one lands under the destination.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Members<'a> {
    /// File-name patterns (see [`name_matches`]) the archive has to carry. A
    /// pattern nothing answers fails the install.
    pub(crate) wanted: &'a [String],
    /// File-name patterns taken along when the archive carries them and passed
    /// over in silence when it does not: the launcher's shared-runtime
    /// companions, which a release older than the dynamic engine never
    /// published and whose static `liblumen` never needs.
    pub(crate) optional: &'a [String],
    /// Directory names whose whole subtree is taken, each landing at
    /// `<dest>/<name>` with the paths below it kept. A file list cannot stand
    /// in for one: what the tree holds is found by its shape.
    pub(crate) trees: &'a [&'a str],
    /// Where the file-name matches land.
    pub(crate) layout: Unpack,
}

impl<'a> Members<'a> {
    /// Take `wanted` by file name, flattened, and nothing else.
    pub(crate) fn flat(wanted: &'a [String]) -> Self {
        Self {
            wanted,
            optional: &[],
            trees: &[],
            layout: Unpack::Flat,
        }
    }
}

/// Where an archive's file members land under the destination directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unpack {
    /// By file name, with the archive's directories ignored. The toolchain
    /// and module archives are a flat set of files under `bin/`, and what a
    /// package copies out of them is named by file.
    Flat,
    /// At the path the member carries. A link kit is a tree whose manifest
    /// names files by their path inside it, so flattening it would leave
    /// every one of those names pointing at nothing.
    Tree,
}

/// Download and read the checksum list a publisher puts beside its archives.
fn fetch_checksums(from: &Publisher) -> Result<String, String> {
    let sums_url = format!("{}/{}", from.base, from.sums);
    let sums = http_get(&sums_url).map_err(|e| match e {
        // Every release publishes checksums, so a status here says the release
        // itself is not what it was taken to be rather than that one file is
        // missing.
        HttpError::Status(status) => no_checksums(from, status),
        HttpError::Transport(message) => format!("cannot download {sums_url}: {message}"),
    })?;
    String::from_utf8(sums)
        .map_err(|_| "the release checksums are not text; refusing to install from it".to_string())
}

/// The [`name_matches`] pattern that takes every archive member: an empty
/// prefix and an empty suffix around the `*`.
pub(crate) const EVERY_MEMBER: &str = "*";

/// Download the modules archive published for `target` with release
/// `version`, verify it against the release's checksums, and unpack every
/// module library in it into `dest`. The whole archive lands, so the next
/// package that declares another module finds it cached.
///
/// A release without the asset is answered with what it means - the app
/// declares modules and the release predates shipping them - rather than
/// with a bare download error.
fn fetch_modules_archive(
    published: &Release,
    target: Target,
    dest: &Path,
    deps: &DependenciesCfg,
) -> Result<(), String> {
    let archive = target.modules_archive_name();
    let from = Publisher {
        base: release::asset_base(published),
        sums: SHA256SUMS.to_string(),
        name: published.to_string(),
        hint: "Pass --lib-dir at a directory holding the module libraries instead.".to_string(),
    };

    println!("lumenc: fetching {archive} from {}", from.base);

    let sums = fetch_checksums(&from)?;

    let archive_url = format!("{}/{archive}", from.base);
    let bytes = http_get(&archive_url).map_err(|e| match e {
        HttpError::Status(_) => no_modules_archive(published, target, deps),
        HttpError::Transport(message) => format!("cannot download {archive_url}: {message}"),
    })?;

    install_release_files(
        &from,
        &archive,
        &sums,
        &bytes,
        &Members {
            wanted: &[],
            optional: &[EVERY_MEMBER.to_string()],
            trees: &[],
            layout: Unpack::Flat,
        },
        dest,
    )
}

/// What a release without a modules archive means for an app that declares
/// `[dependencies]`: there is nothing to package the modules from, said with
/// what the app declares so the reader knows what the package would lose.
fn no_modules_archive(from: &Release, target: Target, deps: &DependenciesCfg) -> String {
    let declared: Vec<&str> = deps.0.iter().map(|dep| dep.name.as_str()).collect();
    format!(
        "{from} ships no modules archive ({}), and this app declares {}. \
         A release older than runtime modules cannot supply them; pass --lib-dir at a \
         directory holding the {} module libraries, or package on a {} machine.",
        target.modules_archive_name(),
        declared.join(", "),
        target.name,
        target.name
    )
}

/// The shared-runtime companions a dynamic `liblumen` ships beside itself,
/// as [`name_matches`] patterns: the engine dylib by name, the standard
/// library by its hashed-name shape. Empty for Windows, whose `liblumen`
/// is always static.
fn dynamic_runtime_patterns(target: Target) -> Vec<String> {
    match target.os {
        Os::Windows => Vec::new(),
        Os::Macos => vec![
            target.linked_engine_name().to_string(),
            "libstd-*.dylib".to_string(),
        ],
        Os::Linux => vec![
            target.linked_engine_name().to_string(),
            "libstd-*.so".to_string(),
        ],
    }
}

/// Whether an archive member `name` answers for `pattern`: equality, or -
/// with one `*` in the pattern - the prefix and suffix around it. Enough to
/// name a `libstd-<hash>.so` whose hash nobody knows ahead of the download.
fn name_matches(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        Some((prefix, suffix)) => {
            name.len() >= prefix.len() + suffix.len()
                && name.starts_with(prefix)
                && name.ends_with(suffix)
        }
        None => pattern == name,
    }
}

/// What a publisher that answers for no checksum list means.
fn no_checksums(from: &Publisher, status: u16) -> String {
    format!(
        "{} publishes no {} (the request answered {status}), so nothing from it can be \
         verified. {}",
        from.name, from.sums, from.hint
    )
}

/// Everything after the download: check `bytes` against the checksum published
/// for `archive`, then write the members `want` names out into `dest`.
///
/// Split from the download so the verification and the unpacking are the same
/// code whether the bytes arrived over the network or from a test.
fn install_release_files(
    from: &Publisher,
    archive: &str,
    sums: &str,
    bytes: &[u8],
    want: &Members<'_>,
    dest: &Path,
) -> Result<(), String> {
    let published = checksum_for(sums, archive).ok_or_else(|| {
        format!(
            "{} publishes no checksum for {archive}, so it cannot be verified. {}",
            from.name, from.hint
        )
    })?;
    if sha256(bytes) != published {
        return Err(format!(
            "{archive} does not match the checksum published with the release; \
             nothing was installed"
        ));
    }

    std::fs::create_dir_all(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
    let found = if archive.ends_with(".zip") {
        extract_zip(bytes, want, dest)?
    } else {
        extract_tar_gz(bytes, want, dest)?
    };
    // Every asked-for subtree gets its root whether or not the archive carried
    // one, so the destination records the ask. A release older than the tree
    // is then answered from what is already there instead of being downloaded
    // again on every package.
    for tree in want.trees {
        let root = dest.join(tree);
        std::fs::create_dir_all(&root).map_err(|e| format!("create {}: {e}", root.display()))?;
    }
    for name in want.wanted {
        if !found.contains(name) {
            return Err(format!("{archive} carries no {name}. {}", from.hint));
        }
    }
    Ok(())
}

/// The checksum published for `archive`, from a `sha256sum`-format list whose
/// lines are a hash, two spaces, and a file name. A leading `*` marks binary
/// mode and is not part of the name.
fn checksum_for(sums: &str, archive: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, name) = line.split_once("  ")?;
        (name.trim().trim_start_matches('*') == archive).then(|| hash.trim().to_lowercase())
    })
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// Why a download did not arrive. The two cases read differently: a status
/// says the release does not carry the file, and everything else says the
/// request never got an answer.
pub(crate) enum HttpError {
    Status(u16),
    Transport(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::Status(status) => write!(f, "the server answered {status}"),
            HttpError::Transport(message) => write!(f, "{message}"),
        }
    }
}

/// Fetch a URL whole, following redirects.
pub(crate) fn http_get(url: &str) -> Result<Vec<u8>, HttpError> {
    use std::io::Read;
    let mut response = ureq::get(url).call().map_err(|e| match e {
        ureq::Error::StatusCode(status) => HttpError::Status(status),
        other => HttpError::Transport(other.to_string()),
    })?;
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .read_to_end(&mut bytes)
        .map_err(|e| HttpError::Transport(e.to_string()))?;
    Ok(bytes)
}

/// Write out the members of a `.tar.gz` that `want` names. Returns the file
/// names that answered, which is what the caller checks its `wanted` list
/// against; a subtree answers for no name, since nothing asks the archive for
/// one file of it.
fn extract_tar_gz(bytes: &[u8], want: &Members<'_>, dest: &Path) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| format!("cannot read the release archive: {e}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("cannot read the release archive: {e}"))?;
        let path = entry
            .path()
            .map_err(|e| format!("cannot read the release archive: {e}"))?
            .into_owned();
        let Some((out, name)) = destination_of(dest, &path, want) else {
            continue;
        };
        make_parent(&out)?;
        entry
            .unpack(&out)
            .map_err(|e| format!("write {}: {e}", out.display()))?;
        if name.is_some() {
            // A member asked for by name is a program or a library, and an
            // archive can carry it without the bit that runs it. A subtree
            // keeps the modes it was packed with.
            set_executable(&out)?;
        }
        found.extend(name);
    }
    Ok(found)
}

/// Write out the members of a `.zip` that `want` names, as [`extract_tar_gz`]
/// does.
fn extract_zip(bytes: &[u8], want: &Members<'_>, dest: &Path) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("cannot read the release archive: {e}"))?;
    for i in 0..archive.len() {
        let mut member = archive
            .by_index(i)
            .map_err(|e| format!("cannot read the release archive: {e}"))?;
        let Some(path) = member.enclosed_name() else {
            continue;
        };
        let Some((out, name)) = destination_of(dest, &path, want) else {
            continue;
        };
        if member.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| format!("create {}: {e}", out.display()))?;
            continue;
        }
        make_parent(&out)?;
        let mut file =
            std::fs::File::create(&out).map_err(|e| format!("write {}: {e}", out.display()))?;
        std::io::copy(&mut member, &mut file)
            .map_err(|e| format!("write {}: {e}", out.display()))?;
        found.extend(name);
    }
    Ok(found)
}

/// Make the directory an extracted member is written into.
fn make_parent(out: &Path) -> Result<(), String> {
    let Some(parent) = out.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))
}

/// Where the archive member at `path` is written, with its file name when it
/// answered a name pattern, or `None` when `want` asks for none of it.
///
/// A subtree wins over a name: a member inside one belongs at its place in the
/// tree whatever it is called, and reporting its name would let a directory
/// stand in for a file the caller asked the archive to carry.
fn destination_of(
    dest: &Path,
    path: &Path,
    want: &Members<'_>,
) -> Option<(PathBuf, Option<String>)> {
    if let Some(out) = tree_path(dest, path, want.trees) {
        return Some((out, None));
    }
    let name = file_name_of(path)?;
    let matched = want
        .wanted
        .iter()
        .chain(want.optional)
        .any(|pattern| name_matches(pattern, &name));
    if !matched {
        return None;
    }
    let out = member_path(dest, path, &name, want.layout)?;
    Some((out, Some(name)))
}

/// Where a member of one of `trees` is written: under `<dest>/<tree>` at the
/// path it carries below that directory. `None` when the member sits in none
/// of them, or when its path would leave `dest`.
fn tree_path(dest: &Path, path: &Path, trees: &[&str]) -> Option<PathBuf> {
    use std::path::Component;

    let mut parts = path.components();
    let tree = loop {
        match parts.next()? {
            Component::Normal(part) => {
                if let Some(tree) = trees.iter().find(|tree| part == OsStr::new(tree)) {
                    break *tree;
                }
            }
            Component::CurDir => {}
            _ => return None,
        }
    };
    let mut out = dest.join(tree);
    for part in parts {
        match part {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

/// Where one archive member is written, or `None` for a path that would leave
/// `dest`. A member naming `..` or an absolute path is dropped rather than
/// followed: an archive is downloaded input, and the checksum says it is the
/// file the release published, not that the release is harmless.
fn member_path(dest: &Path, path: &Path, name: &str, layout: Unpack) -> Option<PathBuf> {
    if layout == Unpack::Flat {
        return Some(dest.join(name));
    }
    let mut out = dest.to_path_buf();
    for part in path.components() {
        match part {
            std::path::Component::Normal(part) => out.push(part),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

/// The last component of an archive member path, as an owned string.
fn file_name_of(path: &Path) -> Option<String> {
    path.file_name().map(|n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The license files sit at the root of an installed toolchain while the
    /// binaries sit in `bin/`, so the search has to reach the parent of a
    /// directory it was handed, and it must take a directory only when all
    /// three are there.
    #[test]
    fn license_files_are_found_one_level_above_the_binaries() {
        let root = std::env::temp_dir().join(format!("lumenc-license-{}", std::process::id()));
        let bin = root.join("prefix").join("bin");
        let out = root.join("out");
        std::fs::create_dir_all(&bin).expect("make the stage");
        std::fs::create_dir_all(&out).expect("make the output");
        for name in LICENSE_FILES {
            std::fs::write(root.join("prefix").join(name), name).expect("write the license");
        }

        stage_license_files(std::slice::from_ref(&bin), None, &out, "test")
            .expect("stage from the parent");
        for name in LICENSE_FILES {
            assert_eq!(
                std::fs::read_to_string(out.join(name)).ok(),
                Some(name.to_string()),
                "{name} did not travel into the package"
            );
        }

        // A directory holding only some of them is passed over, and a package
        // that finds none of them is still a package.
        let half = root.join("half");
        std::fs::create_dir_all(&half).expect("make the half directory");
        std::fs::write(half.join("LICENSE"), "LICENSE").expect("write one");
        let bare = root.join("bare-out");
        std::fs::create_dir_all(&bare).expect("make the bare output");
        stage_license_files(&[half], None, &bare, "test")
            .expect("a missing set reports rather than fails");
        assert!(
            !bare.join("LICENSE").exists(),
            "a partial directory was used"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn target_names_match_the_release_assets() {
        assert_eq!(
            Target::parse("windows-x86_64").map(|t| t.archive_name()),
            Some("lumen-windows-x86_64.zip".to_string())
        );
        assert_eq!(
            Target::parse("linux-aarch64").map(|t| t.archive_name()),
            Some("lumen-linux-aarch64.tar.gz".to_string())
        );
        assert_eq!(
            Target::parse("macos-x86_64").map(|t| t.linkkit_archive_name()),
            Some("lumen-linkkit-macos-x86_64.tar.gz".to_string())
        );
        assert!(Target::parse("plan9-x86_64").is_none());
        // The browser runtime is published under the same naming with a
        // component where a target goes, and install.sh tells the two apart
        // by that name alone, so no target may be called "web".
        assert_eq!(WEB_ARCHIVE, format!("lumen-{WEB_COMPONENT}.tar.gz"));
        assert!(Target::parse(WEB_COMPONENT).is_none());
    }

    /// The modules archive is published beside the toolchain one under the
    /// same naming, and the file names inside it follow the target platform,
    /// so a cross package stages the spelling the target's loader probes for.
    #[test]
    fn a_module_file_is_spelled_the_targets_way() {
        let linux = Target::parse("linux-x86_64").expect("known target");
        assert_eq!(
            linux.modules_archive_name(),
            "lumen-modules-linux-x86_64.tar.gz"
        );
        assert_eq!(
            module_file_names("lumen-audio", linux),
            vec!["liblumen-audio.so", "liblumen_audio.so"]
        );
        let macos = Target::parse("macos-aarch64").expect("known target");
        assert_eq!(
            module_file_names("lumen-audio", macos),
            vec!["liblumen-audio.dylib", "liblumen_audio.dylib"]
        );
        let windows = Target::parse("windows-x86_64").expect("known target");
        assert_eq!(
            module_file_names("lumen-audio", windows),
            vec!["lumen-audio.dll", "lumen_audio.dll"]
        );
        assert_eq!(module_file_names("solo", linux), vec!["libsolo.so"]);
    }

    /// The modules archive is unpacked whole - the next package may declare a
    /// module this one does not - and its members carry cargo's underscored
    /// spelling, which the staging probe finds through the name's variants.
    #[test]
    fn the_whole_modules_archive_unpacks_into_the_cache() {
        let linux = Target::parse("linux-x86_64").expect("known target");
        let archive = linux.modules_archive_name();
        let bytes = tar_gz(&[("bin/liblumen_audio.so", b"audio-module")]);

        let tmp = std::env::temp_dir().join(format!("lumen-modarchive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        install_release_files(
            &release("0.0.9"),
            &archive,
            &sums_line(&archive, &bytes),
            &bytes,
            &Members {
                wanted: &[],
                optional: &[EVERY_MEMBER.to_string()],
                trees: &[],
                layout: Unpack::Flat,
            },
            &tmp,
        )
        .expect("the checksum matches, so every member installs");

        let names = module_file_names("lumen-audio", linux);
        assert_eq!(
            find_in_dir(&tmp, &names),
            Some(tmp.join("liblumen_audio.so")),
            "the staging probe finds the underscored member"
        );
        assert_eq!(find_in_dir(&tmp, &module_file_names("ghost", linux)), None);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A release published before the modules archive existed cannot supply
    /// a cross package's bundled modules, and the message says what the app
    /// declares rather than reading as a download error.
    #[test]
    fn a_release_without_a_modules_archive_names_what_the_app_declares() {
        use lumen_runtime::modules::DepCfg;
        let linux = Target::parse("linux-x86_64").expect("known target");
        let deps = DependenciesCfg(vec![DepCfg {
            name: "lumen-audio".to_string(),
            source: ModuleSource::Bundled,
            config: toml::Table::new(),
        }]);

        let message = no_modules_archive(&Release::Version("0.0.9".to_string()), linux, &deps);
        assert!(message.contains("v0.0.9"), "{message}");
        assert!(
            message.contains("lumen-modules-linux-x86_64.tar.gz"),
            "{message}"
        );
        assert!(message.contains("declares lumen-audio"), "{message}");
        assert!(message.contains("--lib-dir"), "{message}");
    }

    /// A module the archive does not carry names both the archive and the
    /// file spellings that were looked for.
    #[test]
    fn a_module_the_archive_does_not_carry_is_named_with_the_archive() {
        let linux = Target::parse("linux-x86_64").expect("known target");
        let names = module_file_names("lumen-audio", linux);
        let message = missing_from_archive(
            "lumen-audio",
            linux,
            &Release::Version("0.0.9".to_string()),
            &names,
        );
        assert!(message.contains("dependency 'lumen-audio'"), "{message}");
        assert!(
            message.contains("lumen-modules-linux-x86_64.tar.gz"),
            "{message}"
        );
        assert!(message.contains("liblumen-audio.so"), "{message}");
        assert!(message.contains("v0.0.9"), "{message}");
    }

    #[test]
    fn a_windows_package_keeps_the_exe_suffix_on_any_host() {
        let windows = Target::parse("windows-x86_64").expect("known target");
        assert_eq!(windows.exe_name("Notes"), "Notes.exe");
        assert_eq!(windows.stub_name(), "lumen-launcher.exe");
        let linux = Target::parse("linux-x86_64").expect("known target");
        assert_eq!(linux.exe_name("Notes"), "Notes");
    }

    /// The order every toolchain artifact is looked for in. A flag beats an
    /// installation, and an installation beats an environment override. The
    /// cache follows all three and is not in this list, because reaching it
    /// means resolving a release and can mean a download.
    #[test]
    fn the_search_order_runs_flag_installation_environment() {
        let dirs = ordered_dirs(
            Some(Path::new("/flag")),
            Some(PathBuf::from("/beside-lumenc")),
            Some(PathBuf::from("/env")),
        );
        assert_eq!(
            dirs,
            vec![
                PathBuf::from("/flag"),
                PathBuf::from("/beside-lumenc"),
                PathBuf::from("/env"),
            ]
        );
        assert!(ordered_dirs(None, None, None).is_empty());
    }

    /// Another platform's files never come from this installation, so the
    /// flag and the cache are the only places they can be.
    #[test]
    fn a_cross_target_search_skips_this_machines_own_files() {
        assert!(search_dirs(None, false).is_empty());
        assert_eq!(
            search_dirs(Some(Path::new("/flag")), false),
            vec![PathBuf::from("/flag")]
        );
    }

    /// A directory carrying one of the two files cannot assemble anything,
    /// so the search goes on to the next one instead of stopping there.
    #[test]
    fn a_half_populated_directory_is_passed_over() {
        let tmp = std::env::temp_dir().join(format!("lumen-web-probe-{}", std::process::id()));
        let partial = tmp.join("partial");
        let full = tmp.join("full");
        std::fs::create_dir_all(&partial).expect("mkdir");
        std::fs::create_dir_all(&full).expect("mkdir");
        std::fs::write(partial.join(WEB_WASM), b"wasm").expect("write");
        std::fs::write(full.join(WEB_WASM), b"wasm").expect("write");
        std::fs::write(full.join(WEB_JS), b"js").expect("write");

        let wanted = [WEB_WASM.to_string(), WEB_JS.to_string()];
        assert_eq!(
            first_dir_with(&[partial.clone(), full.clone()], &wanted),
            Some(full.clone())
        );

        // `--lib-dir` names a complete directory, so the search ends there
        // and never reaches the cache or the release channel.
        let found = locate_web_runtime(Some(&full)).expect("the flagged directory has both");
        assert_eq!(found.wasm, full.join(WEB_WASM));
        assert_eq!(found.js, full.join(WEB_JS));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The archive a release publishes and the code that unpacks it are
    /// written in two different places, and a page that loads nothing is what
    /// a disagreement between them looks like. Build the archive the way
    /// `.github/scripts/build-web-runtime.sh` and `build-toolchain.yml` do -
    /// the two files at the root, under the names a site refers to them by -
    /// and take it apart with the code a fetch runs.
    /// A `.tar.gz` shaped like the one a release publishes: the members at the
    /// root, under the names they are asked for by.
    fn tar_gz(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        for (name, body) in members {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive
                .append_data(&mut header, name, *body)
                .expect("append");
        }
        archive
            .into_inner()
            .and_then(flate2::write::GzEncoder::finish)
            .expect("close the archive")
    }

    /// A Lumen release to install from, named and hinted the way
    /// [`fetch_release_files`] names one, so a message reads here as it would
    /// after a download over the network. The hint is the word the assertions
    /// look for.
    fn release(version: &str) -> Publisher {
        let from = Release::Version(version.to_string());
        Publisher {
            base: release::asset_base(&from),
            sums: SHA256SUMS.to_string(),
            name: from.to_string(),
            hint: "HINT".to_string(),
        }
    }

    /// The `sha256sums.txt` a release publishes beside its archives.
    fn sums_line(archive: &str, bytes: &[u8]) -> String {
        format!("{}  {archive}\n", sha256(bytes))
    }

    /// A `.zip` shaped like the one the Windows leg publishes, where the files
    /// sit under the `bin/` directory the archive carries.
    fn zip_of(members: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;

        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, body) in members {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .expect("start member");
            writer.write_all(body).expect("write member");
        }
        writer.finish().expect("close the archive").into_inner()
    }

    #[test]
    fn the_published_web_archive_unpacks_into_the_pair_a_build_wants() {
        let bytes = tar_gz(&[(WEB_WASM, b"wasm-bytes"), (WEB_JS, b"js-bytes")]);

        let tmp = std::env::temp_dir().join(format!("lumen-web-archive-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).expect("mkdir");
        let wanted = [WEB_WASM.to_string(), WEB_JS.to_string()];
        let found = extract_tar_gz(&bytes, &Members::flat(&wanted), &tmp).expect("unpack");

        assert!(found.contains(&WEB_WASM.to_string()));
        assert!(found.contains(&WEB_JS.to_string()));
        assert_eq!(
            first_dir_with(std::slice::from_ref(&tmp), &wanted),
            Some(tmp.clone()),
            "an unpacked cache directory is one a build can take the runtime from"
        );
        assert_eq!(
            std::fs::read(tmp.join(WEB_WASM)).expect("read"),
            b"wasm-bytes"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The web archive carries the license files beside the runtime pair, and
    /// a site is staged from the cache the archive unpacks into, so the files
    /// have to come out of it with the pair. A release older than the files
    /// still unpacks.
    #[test]
    fn the_web_archive_unpacks_its_license_files_beside_the_runtime() {
        let wanted = [WEB_WASM.to_string(), WEB_JS.to_string()];
        let licenses = license_members();
        let tmp = std::env::temp_dir().join(format!("lumen-web-licenses-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);

        let bytes = tar_gz(&[
            (WEB_WASM, b"wasm".as_slice()),
            (WEB_JS, b"js"),
            ("LICENSE", b"LICENSE"),
            ("NOTICE", b"NOTICE"),
            ("THIRD-PARTY-LICENSES", b"THIRD-PARTY-LICENSES"),
        ]);
        let current = tmp.join("current");
        extract_tar_gz(&bytes, &web_archive_members(&wanted, &licenses), &current).expect("unpack");
        assert_eq!(
            first_dir_with(std::slice::from_ref(&current), &licenses),
            Some(current.clone()),
            "the license files stay behind in the archive"
        );
        let site = tmp.join("site");
        std::fs::create_dir_all(&site).expect("make the site");
        stage_license_files(std::slice::from_ref(&current), None, &site, "test")
            .expect("stage from the cache");
        for name in LICENSE_FILES {
            assert!(site.join(name).is_file(), "the site carries no {name}");
        }

        let older = tar_gz(&[(WEB_WASM, b"wasm".as_slice()), (WEB_JS, b"js")]);
        let old = tmp.join("old");
        extract_tar_gz(&older, &web_archive_members(&wanted, &licenses), &old)
            .expect("a release without the files still unpacks");
        assert!(old.join(WEB_WASM).is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The directories an output's files came from may hold no license text
    /// (a Rust app's own cargo build, a cache an older `lumenc` filled), and
    /// the installation's own copy answers for them then.
    #[test]
    fn license_files_fall_back_to_the_installation() {
        let root =
            std::env::temp_dir().join(format!("lumenc-license-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let build = root.join("build");
        let install = root.join("prefix").join("bin");
        let out = root.join("out");
        for dir in [&build, &install, &out] {
            std::fs::create_dir_all(dir).expect("make the directory");
        }
        for name in LICENSE_FILES {
            std::fs::write(root.join("prefix").join(name), name).expect("write the license");
        }

        stage_license_files(std::slice::from_ref(&build), Some(&install), &out, "test")
            .expect("stage from the installation");
        for name in LICENSE_FILES {
            assert_eq!(
                std::fs::read_to_string(out.join(name)).ok().as_deref(),
                Some(name),
                "{name} did not travel"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A link kit is a tree whose manifest names files by their path inside
    /// it, so its members land where they were rather than flattened.
    #[test]
    fn a_link_kit_archive_unpacks_as_the_tree_its_manifest_names() {
        let bytes = tar_gz(&[
            ("manifest.json", b"{}".as_slice()),
            ("stage/aa-launcher.o", b"an object"),
            ("libdirs/0/libring.a", b"a static library"),
        ]);

        let tmp = std::env::temp_dir().join(format!("lumen-kit-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let found = extract_tar_gz(
            &bytes,
            &Members {
                wanted: &[],
                optional: &[EVERY_MEMBER.to_string()],
                trees: &[],
                layout: Unpack::Tree,
            },
            &tmp,
        )
        .expect("unpack");

        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(
            std::fs::read(tmp.join("stage").join("aa-launcher.o")).expect("read"),
            b"an object"
        );
        assert_eq!(
            std::fs::read(tmp.join("libdirs").join("0").join("libring.a")).expect("read"),
            b"a static library"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The toolchain archive carries the script standard library as a
    /// directory under `bin/`, and a package for another platform needs it
    /// whole: a C-backed module is found by the subdirectory it sits in, which
    /// no list of file names can stand in for. The compiler's own directory
    /// beside it is not asked for and stays in the archive.
    ///
    /// Both archive shapes are checked, because the Windows leg publishes a
    /// `.zip` and every other one a `.tar.gz`.
    #[test]
    fn the_toolchain_archive_gives_up_its_script_library_tree() {
        let members: [(&str, &[u8]); 5] = [
            ("bin/lumen-launcher", b"stub"),
            ("bin/liblumen.so", b"library"),
            ("bin/libs/std/list.cdl", b"fn sum() {}"),
            ("bin/libs/std_src/time/time.so", b"a shared library"),
            ("bin/templates/counter/lumen.toml", b"the compiler's own"),
        ];
        let tarball = tar_gz(&members);
        let zipped = zip_of(&members);

        for (archive, bytes) in [
            ("lumen-linux-x86_64.tar.gz", tarball),
            ("lumen-windows-x86_64.zip", zipped),
        ] {
            let tmp = std::env::temp_dir().join(format!(
                "lumen-libs-{}-{}",
                std::process::id(),
                archive.replace('.', "-")
            ));
            let _ = std::fs::remove_dir_all(&tmp);
            let wanted = ["lumen-launcher".to_string(), "liblumen.so".to_string()];
            install_release_files(
                &release("0.0.9"),
                archive,
                &sums_line(archive, &bytes),
                &bytes,
                &Members {
                    wanted: &wanted,
                    optional: &[],
                    trees: &[SCRIPT_LIBRARY_DIR],
                    layout: Unpack::Flat,
                },
                &tmp,
            )
            .expect("the checksum matches, so the members install");

            let library = tmp.join(SCRIPT_LIBRARY_DIR);
            assert_eq!(
                std::fs::read(library.join("std").join("list.cdl")).expect("read"),
                b"fn sum() {}",
                "{archive}: a text module lands under the tree"
            );
            assert_eq!(
                std::fs::read(library.join("std_src").join("time").join("time.so")).expect("read"),
                b"a shared library",
                "{archive}: a C-backed module keeps the directory it is found in"
            );
            assert!(
                !tmp.join("templates").exists(),
                "{archive}: only the tree that was asked for travels"
            );
            assert_eq!(
                std::fs::read(tmp.join("lumen-launcher")).expect("read"),
                b"stub",
                "{archive}: the flat members still land by name"
            );

            let _ = std::fs::remove_dir_all(&tmp);
        }
    }

    /// A source that cannot be read leaves no destination behind. The same
    /// walk runs in `build.rs` against a build that staged no tree, where an
    /// empty directory in the installation is litter nothing cleans up.
    #[test]
    fn copying_a_tree_that_is_not_there_makes_nothing() {
        let tmp = std::env::temp_dir().join(format!("lumen-copytree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("mkdir");

        let to = tmp.join("dest");
        copy_tree(&tmp.join("absent"), &to).expect_err("there is nothing to read");
        assert!(!to.exists(), "a failed copy leaves no directory behind");

        let from = tmp.join("present");
        std::fs::create_dir_all(from.join("std")).expect("mkdir");
        std::fs::write(from.join("std").join("list.cdl"), b"fn sum() {}").expect("write");
        copy_tree(&from, &to).expect("a tree that is there copies");
        assert_eq!(
            std::fs::read(to.join("std").join("list.cdl")).expect("read"),
            b"fn sum() {}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A release older than the script standard library carries no tree, and
    /// the cache has to record that: the root is left behind so the next
    /// package reads the answer instead of downloading the archive again, and
    /// an empty tree is not staged into anything.
    #[test]
    fn a_release_without_the_library_is_not_downloaded_again_for_it() {
        let archive = "lumen-linux-x86_64.tar.gz";
        let bytes = tar_gz(&[
            ("bin/lumen-launcher", b"stub".as_slice()),
            ("bin/liblumen.so", b"library"),
        ]);

        let tmp = std::env::temp_dir().join(format!("lumen-nolibs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let wanted = ["lumen-launcher".to_string(), "liblumen.so".to_string()];
        install_release_files(
            &release("0.0.5"),
            archive,
            &sums_line(archive, &bytes),
            &bytes,
            &Members {
                wanted: &wanted,
                optional: &[],
                trees: &[SCRIPT_LIBRARY_DIR],
                layout: Unpack::Flat,
            },
            &tmp,
        )
        .expect("the two files the archive does carry install");

        assert!(
            tmp.join(SCRIPT_LIBRARY_DIR).is_dir(),
            "the cache records that the tree was asked for"
        );
        assert!(
            !holds_something(&tmp.join(SCRIPT_LIBRARY_DIR)),
            "and that the release answered with nothing"
        );

        let package = tmp.join("package");
        stage_script_library(
            std::slice::from_ref(&tmp),
            &Natives::default(),
            Target::host(),
            &package,
        )
        .expect("a package without the library is still a package");
        assert!(
            !package.join(SCRIPT_LIBRARY_DIR).exists(),
            "an empty tree is not copied into the folder"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A subtree member is placed by its path, so the guard that keeps a
    /// member inside the destination has to hold there too.
    #[test]
    fn a_subtree_member_that_leaves_the_destination_is_dropped() {
        let dest = Path::new("/cache/linux-x86_64");
        let trees = [SCRIPT_LIBRARY_DIR];
        assert_eq!(
            tree_path(dest, Path::new("./bin/libs/std/list.cdl"), &trees),
            Some(dest.join("libs").join("std").join("list.cdl"))
        );
        assert_eq!(
            tree_path(dest, Path::new("bin/libs"), &trees),
            Some(dest.join("libs")),
            "the directory entry itself is the tree's own root"
        );
        assert_eq!(
            tree_path(dest, Path::new("bin/libs/../../escape.cdl"), &trees),
            None
        );
        assert_eq!(tree_path(dest, Path::new("bin/templates/x"), &trees), None);
        assert_eq!(tree_path(dest, Path::new("bin/liblumen.so"), &[]), None);
    }

    /// A member that would leave the destination is dropped rather than
    /// followed: the checksum says an archive is the file the release
    /// published, not that the release is harmless.
    #[test]
    fn an_archive_member_that_leaves_the_destination_is_dropped() {
        let dest = Path::new("/cache/linkkit");
        assert_eq!(
            member_path(
                dest,
                Path::new("stage/aa-launcher.o"),
                "aa-launcher.o",
                Unpack::Tree
            ),
            Some(dest.join("stage").join("aa-launcher.o"))
        );
        assert_eq!(
            member_path(
                dest,
                Path::new("./manifest.json"),
                "manifest.json",
                Unpack::Tree
            ),
            Some(dest.join("manifest.json"))
        );
        assert_eq!(
            member_path(
                dest,
                Path::new("../escape.json"),
                "escape.json",
                Unpack::Tree
            ),
            None
        );
        assert_eq!(
            member_path(
                dest,
                Path::new("/etc/escape.json"),
                "escape.json",
                Unpack::Tree
            ),
            None
        );
        // A flat archive is taken by file name, wherever the member sat.
        assert_eq!(
            member_path(dest, Path::new("bin/lumenc"), "lumenc", Unpack::Flat),
            Some(dest.join("lumenc"))
        );
    }

    /// A `--lib-dir` says which copy of the runtime to use, so a directory
    /// that turns out not to hold it is answered rather than quietly replaced
    /// with a download.
    #[test]
    fn a_flagged_directory_without_the_web_runtime_is_not_fetched_around() {
        let tmp = std::env::temp_dir().join(format!("lumen-web-flag-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).expect("mkdir");

        let error = locate_web_runtime(Some(&tmp)).expect_err("the directory is empty");
        assert!(error.contains(WEB_WASM), "{error}");
        assert!(error.contains(WEB_JS), "{error}");
        assert!(error.contains(&tmp.display().to_string()), "{error}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A `--lib-dir` holding both files is the answer, and nothing is
    /// resolved or downloaded to find that out.
    #[test]
    fn a_flagged_directory_with_both_files_is_the_toolchain() {
        let host = Target::host();
        let tmp = std::env::temp_dir().join(format!("lumen-toolchain-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).expect("mkdir");
        std::fs::write(tmp.join(host.stub_name()), b"stub").expect("write stub");
        std::fs::write(tmp.join(host.lib_name()), b"lib").expect("write lib");

        let found = locate_toolchain(host, Some(&tmp)).expect("both files are there");
        assert_eq!(found.stub, tmp.join(host.stub_name()));
        assert_eq!(found.lib, tmp.join(host.lib_name()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The checksum decides whether anything is installed at all, so the
    /// verified path and every way it can fail are checked with the bytes in
    /// hand rather than over a network.
    #[test]
    fn a_verified_archive_installs_and_an_unverified_one_does_not() {
        let tmp = std::env::temp_dir().join(format!("lumen-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let wanted = [WEB_WASM.to_string(), WEB_JS.to_string()];
        let bytes = tar_gz(&[(WEB_WASM, b"wasm-bytes"), (WEB_JS, b"js-bytes")]);
        let sums = sums_line(WEB_ARCHIVE, &bytes);

        install_release_files(
            &release("0.0.9"),
            WEB_ARCHIVE,
            &sums,
            &bytes,
            &Members::flat(&wanted),
            &tmp,
        )
        .expect("the checksum matches, so both files install");
        assert_eq!(
            std::fs::read(tmp.join(WEB_WASM)).expect("read"),
            b"wasm-bytes"
        );

        // Bytes that do not match what the release published.
        let tampered = tar_gz(&[(WEB_WASM, b"not-what-was-published"), (WEB_JS, b"js")]);
        let error = install_release_files(
            &release("0.0.9"),
            WEB_ARCHIVE,
            &sums,
            &tampered,
            &Members::flat(&wanted),
            &tmp,
        )
        .expect_err("the checksum does not match");
        assert!(error.contains("does not match the checksum"), "{error}");
        assert!(error.contains("nothing was installed"), "{error}");

        // A release that publishes checksums, but none for this archive.
        let error = install_release_files(
            &release("0.0.9"),
            WEB_ARCHIVE,
            "abc123  something-else.tar.gz\n",
            &bytes,
            &Members::flat(&wanted),
            &tmp,
        )
        .expect_err("no checksum line for this archive");
        assert!(error.contains("v0.0.9"), "{error}");
        assert!(error.contains("no checksum for"), "{error}");
        assert!(error.ends_with("HINT"), "the hint says what to do: {error}");

        // An archive from a release that predates one of the files.
        let older = tar_gz(&[(WEB_WASM, b"wasm-bytes")]);
        let error = install_release_files(
            &release("0.0.9"),
            WEB_ARCHIVE,
            &sums_line(WEB_ARCHIVE, &older),
            &older,
            &Members::flat(&wanted),
            &tmp,
        )
        .expect_err("the archive is missing a wanted file");
        assert!(error.contains(WEB_JS), "{error}");
        assert!(error.ends_with("HINT"), "{error}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Windows publishes a `.zip` while every other platform publishes a
    /// `.tar.gz`, and the archive's name is what decides how it is opened.
    /// The members sit under `bin/`, and what is wanted is the file names.
    #[test]
    fn a_windows_zip_installs_the_same_way_a_tarball_does() {
        let windows = Target::parse("windows-x86_64").expect("known target");
        let archive = windows.archive_name();
        assert!(archive.ends_with(".zip"), "{archive}");

        let wanted = [windows.stub_name(), windows.lib_name().to_string()];
        let bytes = zip_of(&[
            (&format!("bin/{}", wanted[0]), b"stub".as_slice()),
            (&format!("bin/{}", wanted[1]), b"library"),
            ("bin/lumenc.exe", b"the compiler, which no package wants"),
        ]);

        let tmp = std::env::temp_dir().join(format!("lumen-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        install_release_files(
            &release("0.0.9"),
            &archive,
            &sums_line(&archive, &bytes),
            &bytes,
            &Members::flat(&wanted),
            &tmp,
        )
        .expect("the checksum matches, so the members install");

        assert_eq!(std::fs::read(tmp.join(&wanted[0])).expect("read"), b"stub");
        assert_eq!(
            std::fs::read(tmp.join(&wanted[1])).expect("read"),
            b"library"
        );
        assert!(
            !tmp.join("lumenc.exe").exists(),
            "only the wanted members are unpacked"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The checksum file is a hash, two spaces and a name, and only the line
    /// for this archive counts.
    #[test]
    fn only_the_line_for_this_archive_is_its_checksum() {
        let sums = "aaaa  lumen-linux-x86_64.tar.gz\nBBBB  lumen-web.tar.gz\n";
        assert_eq!(checksum_for(sums, WEB_ARCHIVE).as_deref(), Some("bbbb"));
        assert_eq!(
            checksum_for(sums, "lumen-linux-x86_64.tar.gz").as_deref(),
            Some("aaaa")
        );
        assert_eq!(checksum_for(sums, "lumen-macos-aarch64.tar.gz"), None);
        assert_eq!(checksum_for("", WEB_ARCHIVE), None);
        assert_eq!(
            checksum_for("no-two-spaces here.tar.gz", "here.tar.gz"),
            None
        );
    }

    /// A release that answers for no checksum file at all is a release that
    /// is not there, and the message says so rather than showing a status on
    /// its own.
    #[test]
    fn a_release_that_publishes_nothing_reads_as_a_missing_release() {
        let message = no_checksums(&release("0.0.2"), 404);
        assert!(message.contains("v0.0.2"), "{message}");
        assert!(message.contains("sha256sums.txt"), "{message}");
        assert!(message.contains("404"), "{message}");
        assert!(message.ends_with("HINT"), "{message}");
        assert_eq!(
            HttpError::Status(404).to_string(),
            "the server answered 404"
        );
        assert_eq!(
            HttpError::Transport("timed out".to_string()).to_string(),
            "timed out"
        );
    }

    /// When files are neither here nor fetchable, the message names every
    /// directory it looked in and why the download could not happen. The
    /// reason is the resolver's, so a repository with nothing published and a
    /// page that could not be reached read differently.
    #[test]
    fn an_unfetchable_lookup_names_where_it_looked_and_why_it_stopped() {
        let wanted = [WEB_WASM.to_string(), WEB_JS.to_string()];
        let dirs = [PathBuf::from("/flag"), PathBuf::from("/env")];

        let message = cannot_fetch(
            &wanted,
            None,
            &dirs,
            &release::Unresolved::NoReleases.to_string(),
        );
        assert!(message.contains("/flag, /env"), "{message}");
        assert!(
            message.contains("has published no releases yet"),
            "{message}"
        );
        assert!(!message.contains(" for "), "no target to name: {message}");

        let message = cannot_fetch(
            &wanted,
            Some("macos-aarch64"),
            &[],
            &release::Unresolved::Unreachable.to_string(),
        );
        assert!(message.contains("for macos-aarch64"), "{message}");
        assert!(message.contains("Looked in: nowhere"), "{message}");
        assert!(message.contains("releases/latest"), "{message}");
        assert!(message.contains("could not be reached"), "{message}");
    }

    /// A build whose own version is not the release its files come from says
    /// which release that is, and a build that matches says nothing.
    #[test]
    fn a_build_that_is_not_its_release_says_which_release_it_used() {
        let v003 = Release::Version("0.0.3".to_string());
        let note = release_note(&v003, "0.0.4").expect("the two differ");
        assert!(note.contains("this build is 0.0.4"), "{note}");
        assert!(note.contains("v0.0.3 release"), "{note}");
        assert_eq!(release_note(&v003, "0.0.3"), None);
        assert_eq!(
            release_note(&Release::Nightly, "0.0.9"),
            None,
            "a nightly install draws on its own prerelease"
        );
    }

    /// The cache of a nightly is cleared when the nightly is reinstalled, and
    /// kept across runs of one install, since every nightly shares one tag and
    /// usually one version.
    #[test]
    fn a_reinstalled_nightly_does_not_reuse_the_last_one_s_files() {
        let dir = std::env::temp_dir().join(format!("lumenc-nightly-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        forget_an_earlier_nightly(&dir, Some(100));
        std::fs::write(dir.join("kit.toml"), "yesterday").expect("fill the cache");
        forget_an_earlier_nightly(&dir, Some(100));
        assert!(
            dir.join("kit.toml").is_file(),
            "one install keeps its cache"
        );
        forget_an_earlier_nightly(&dir, Some(200));
        assert!(
            !dir.join("kit.toml").exists(),
            "a reinstall starts the cache over"
        );
        assert!(dir.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The web runtime is the same pair everywhere, so it caches under its
    /// own component name rather than under a platform's.
    #[test]
    fn the_web_runtime_caches_beside_the_per_target_toolchains() {
        let Some(dir) = cache_dir_for("9.9.9", WEB_COMPONENT) else {
            return;
        };
        let text = dir.to_string_lossy();
        assert!(text.contains("9.9.9"));
        assert!(text.ends_with("web"));
    }

    /// The key is the release the files came from, not the version this
    /// binary was built as: a build made from source pairs with a release it
    /// is not, and the two must not share a directory.
    #[test]
    fn the_cache_is_keyed_by_release_and_target() {
        let Some(dir) = cache_dir_for("9.9.9", "macos-aarch64") else {
            return;
        };
        let text = dir.to_string_lossy();
        assert!(text.contains("9.9.9"));
        assert!(text.ends_with("macos-aarch64"));
    }

    /// An appended package is the stub, then the artifact, then the footer -
    /// the exact shape `lumen-launcher` reads back.
    #[test]
    fn appending_leaves_the_footer_last() {
        let tmp = std::env::temp_dir().join(format!("lumen-append-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).expect("mkdir");
        let exe = tmp.join("App");
        std::fs::write(&exe, b"stub").expect("write stub");
        append_artifact(&exe, b"LMNA-bytes").expect("append");

        let image = std::fs::read(&exe).expect("read back");
        assert_eq!(&image[image.len() - 8..], &10u64.to_le_bytes());
        assert_eq!(&image[image.len() - 16..image.len() - 8], FOOTER_MAGIC);
        assert!(image.starts_with(b"stub"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The library a Rust app links and the one a C caller opens are separate
    /// crate targets, so they must never answer with the same file name: two
    /// targets cannot write one file.
    #[test]
    fn the_linked_engine_and_the_c_library_are_different_files() {
        for target in Target::ALL {
            assert_ne!(
                target.linked_engine_name(),
                target.lib_name(),
                "{} names both libraries the same",
                target.name
            );
        }
        let linux = Target::parse("linux-x86_64").expect("known target");
        assert_eq!(linux.linked_engine_name(), "liblumen_engine.so");
        assert_eq!(
            Target::parse("macos-aarch64")
                .expect("known target")
                .linked_engine_name(),
            "liblumen_engine.dylib"
        );
    }

    /// Every target names a Rust triple its own toolchain understands, which
    /// is what an SDK app is cross-compiled with.
    #[test]
    fn every_target_names_a_rust_triple() {
        for target in Target::ALL {
            let triple = target.rust_triple();
            let arch = target.name.split('-').next_back().expect("arch");
            assert!(
                triple.starts_with(arch),
                "{} maps to {triple}, which is not that architecture",
                target.name
            );
        }
    }

    /// cargo writes a binary into its profile directory and an example one
    /// directory further down, and what a build staged beside them (the
    /// script standard library) is looked for in both.
    #[test]
    fn a_cargo_build_is_searched_beside_a_binary_and_above_an_example() {
        let profile = PathBuf::from("/t/release");
        assert_eq!(
            build_dirs(&profile.join("app")),
            [profile.clone(), PathBuf::from("/t")]
        );
        assert_eq!(
            build_dirs(&profile.join("examples").join("counter")),
            [profile.join("examples"), profile]
        );
    }

    /// A Rust app has the engine linked into its executable on every
    /// platform, so a runtime module, which loads only into a shared engine,
    /// is refused before anything builds; on Linux too, where a markup app
    /// carries one.
    #[test]
    fn a_rust_app_refuses_a_runtime_module() {
        use lumen_runtime::modules::DepCfg;
        let cfg = DependenciesCfg(vec![DepCfg {
            name: "canvas".to_string(),
            source: ModuleSource::Bundled,
            config: toml::Table::new(),
        }]);
        let resolved = crate::package::lpm::Resolved::default();
        let shapes = BTreeMap::from([("canvas".to_string(), Shape::Bundled)]);
        let declared = Declared {
            cfg: &cfg,
            resolved: &resolved,
            shapes: &shapes,
        };
        let linux = Target::parse("linux-x86_64").expect("known target");
        let refusal = dependency_refusal(AppKind::Rust, linux, false, &declared)
            .expect("a Rust app cannot load a runtime module");
        assert!(refusal.contains("'canvas'"), "{refusal}");
        assert!(dependency_refusal(AppKind::Markup, linux, false, &declared).is_none());
    }

    /// The C library travels under the name the app looks for on the platform
    /// it is packaged for, not under the name it had in the toolchain.
    #[test]
    fn the_c_library_travels_under_the_targets_name() {
        let tmp = std::env::temp_dir().join(format!("lumen-clib-{}", std::process::id()));
        let out = tmp.join("out");
        std::fs::create_dir_all(&out).expect("mkdir");
        let source = tmp.join("whatever-it-was-called");
        std::fs::write(&source, b"stand-in library").expect("write library");

        let windows = Target::parse("windows-x86_64").expect("known target");
        copy_c_engine(
            &out,
            windows,
            &Toolchain {
                stub: tmp.join("unused"),
                lib: source,
                dir: tmp.clone(),
                from_release: false,
            },
        )
        .expect("copy");
        assert!(out.join("lumen.dll").is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Where cargo leaves a release binary when its own report cannot be read:
    /// under the target directory, one level deeper when cross-compiling, and
    /// named after the package with the suffix the platform being built for
    /// wants rather than the one doing the building.
    #[test]
    fn the_conventional_cargo_binary_follows_the_target() {
        let tmp = std::env::temp_dir().join(format!("lumen-cargoexe-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).expect("mkdir");
        std::fs::write(
            tmp.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )
        .expect("write manifest");

        // Nothing built yet.
        assert_eq!(conventional_cargo_executable(&tmp, None), None);

        // Cross-compiled for Windows: under the triple, with the .exe suffix,
        // whatever platform is doing the building.
        let triple = "x86_64-pc-windows-msvc";
        let cross_dir = tmp.join("target").join(triple).join("release");
        std::fs::create_dir_all(&cross_dir).expect("mkdir");
        std::fs::write(cross_dir.join("demo.exe"), b"stand-in binary").expect("write binary");
        assert_eq!(
            conventional_cargo_executable(&tmp, Some(triple)),
            Some(cross_dir.join("demo.exe"))
        );
        // The same build says nothing about this machine's own layout.
        assert_eq!(conventional_cargo_executable(&tmp, None), None);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A Python app's sources are inside the frozen executable, so they stay
    /// behind along with the interpreter's caches.
    #[test]
    fn a_python_package_leaves_the_sources_behind() {
        let rules = CopyRules::sdk(AppKind::Python);
        assert!(rules.skip_exts.contains(&"py"));
        assert!(rules.skip_dirs.contains(&"__pycache__"));
        // What the app reads at run time still travels.
        assert!(!rules.skip_exts.contains(&"lmn"));
        assert!(!rules.skip_exts.contains(&"css"));
    }

    /// An SDK app keeps its markup under `src/`, beside the source it was
    /// built from. The packager has to descend that directory to tell the two
    /// apart, so the decision is per extension rather than per directory.
    /// A Rust app's executable carries its compiled UI, so its markup,
    /// stylesheets and scripts stay behind too.
    #[test]
    fn an_sdk_package_descends_src() {
        for kind in [AppKind::Rust, AppKind::Cpp, AppKind::Python] {
            let rules = CopyRules::sdk(kind);
            assert!(!rules.skip_dirs.contains(&"src"), "{kind:?}");
        }
        for kind in [AppKind::Cpp, AppKind::Python] {
            assert!(!CopyRules::sdk(kind).skip_exts.contains(&"lmn"), "{kind:?}");
        }
        for ext in ["rs", "lmn", "css", "cdl"] {
            assert!(
                CopyRules::sdk(AppKind::Rust).skip_exts.contains(&ext),
                "{ext}"
            );
        }
        assert!(CopyRules::sdk(AppKind::Cpp).skip_exts.contains(&"cpp"));
        // The toolchain pin is a build input like the manifest.
        assert!(
            CopyRules::sdk(AppKind::Rust)
                .skip_files
                .contains(&"rust-toolchain.toml")
        );
    }

    #[test]
    fn generated_outputs_mirror_into_the_package() {
        let base =
            std::env::temp_dir().join(format!("lumenc-package-generated-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("app");
        let out = base.join("dist");
        std::fs::create_dir_all(src.join(".lumen/generated/demo/sub")).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(src.join(".lumen/generated/demo/sub/report.txt"), b"x").unwrap();

        copy_generated_outputs(&src, &out).unwrap();
        assert_eq!(
            std::fs::read(out.join(".lumen/generated/demo/sub/report.txt")).unwrap(),
            b"x"
        );

        // An app with no generated tree copies nothing and is not an error.
        let bare = base.join("bare");
        std::fs::create_dir_all(&bare).unwrap();
        copy_generated_outputs(&bare, &out).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }
}
