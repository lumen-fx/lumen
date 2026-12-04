//! `lumenc package` end to end: assemble an app folder, then run the app it
//! produced.
//!
//! The packaged executable is started headless, never windowed, so this runs
//! anywhere the rest of the suite does.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

/// Directory holding the workspace's built binaries, which is where the test
/// finds the launcher stub and the shared runtime library.
fn build_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_lumenc"))
        .parent()
        .expect("lumenc lives in a directory")
        .to_path_buf()
}

fn stub_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "lumen-launcher.exe"
    } else {
        "lumen-launcher"
    }
}

fn lib_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "lumen.dll"
    } else if cfg!(target_os = "macos") {
        "liblumen.dylib"
    } else {
        "liblumen.so"
    }
}

fn crash_helper_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "lumen-crash.exe"
    } else {
        "lumen-crash"
    }
}

/// Whether the toolchain files a package is assembled from are present: the
/// stub, the library, and the crash helper. A whole-workspace test run builds
/// them all; a run of this crate alone does not, and the test reports that
/// rather than failing on a missing input.
fn toolchain_present() -> bool {
    build_dir().join(stub_name()).is_file()
        && build_dir().join(lib_name()).is_file()
        && build_dir().join(crash_helper_name()).is_file()
}

/// A scratch directory that removes itself when the test ends. A packaged app
/// is a few hundred megabytes, and the name carries the process id, so a run
/// that leaves its directories behind leaves a fresh set every time and fills
/// the temp filesystem.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

fn scratch(name: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!(
        "lumenc_package_{name}_{}_{}",
        std::process::id(),
        {
            static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        }
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    Scratch(dir)
}

/// A one-page app with an external candela script and a file the markup names.
fn write_app(dir: &Path) {
    std::fs::create_dir_all(dir.join("assets")).expect("create assets dir");
    std::fs::create_dir_all(dir.join("src")).expect("create src dir");
    std::fs::write(
        dir.join("src").join("main.lmn"),
        "<root>\n  <label id=\"greeting\" text=\"packaged\"/>\n  \
         <image id=\"logo\" src=\"assets/logo.png\"/>\n  \
         <script src=\"main.cdl\"/>\n</root>\n",
    )
    .expect("write markup");
    std::fs::write(
        dir.join("src").join("main.cdl"),
        "import \"lumen.cdl\";\n\nfn on_start() { lumen::print(\"alive\"); }\n\nfn main() {}\n",
    )
    .expect("write script");
    std::fs::write(dir.join("assets/logo.png"), RED_DOT_PNG).expect("write asset");
    std::fs::write(dir.join("lumen.toml"), "[mcp]\nport = 0\n").expect("write config");
}

/// A one-page candela app whose script reads the standard library two ways:
/// an explicit import of a C-backed module, which resolves off disk against
/// the running executable (in a package, the app), and an array method from
/// candela's prelude, which needs no import at all.
fn write_candela_std_app(dir: &Path) {
    std::fs::create_dir_all(dir.join("src")).expect("create src dir");
    std::fs::write(
        dir.join("src").join("main.lmn"),
        "<root>\n  <label id=\"greeting\" text=\"packaged\"/>\n  \
         <script src=\"main.cdl\"/>\n</root>\n",
    )
    .expect("write markup");
    std::fs::write(
        dir.join("src").join("main.cdl"),
        "import \"lumen.cdl\";\n\
         import \"std/time\";\n\
         \n\
         fn on_start() {\n\
             let counts = [1, 2, 3];\n\
             lumen::print(\"std reached \" + string(counts.sum()) + \" at \" + string(time::now()));\n\
         }\n\
         \n\
         fn main() {}\n",
    )
    .expect("write script");
    std::fs::write(dir.join("lumen.toml"), "[mcp]\nport = 0\n").expect("write config");
}

/// A 1x1 red PNG - small enough to inline, valid enough to decode.
const RED_DOT_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0xc9, 0xfe, 0x92, 0xef, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
    0x44, 0xae, 0x42, 0x60, 0x82,
];

fn run_package(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_lumenc"))
        .arg("package")
        .args(args)
        .env("LUMEN_LIB_DIR", build_dir())
        .output()
        .expect("run lumenc package")
}

/// The whole point: package an app, then start the result and let it run.
///
/// The app is started from a directory that is not the package and not the
/// source, so anything that resolved against the packaging machine's layout
/// fails here.
#[test]
fn a_packaged_app_runs_from_anywhere() {
    if !toolchain_present() {
        eprintln!(
            "skipping: no {} / {} / {} in {} (build the workspace to get them)",
            stub_name(),
            lib_name(),
            crash_helper_name(),
            build_dir().display()
        );
        return;
    }
    // A macOS package is linked rather than appended, so it needs a compiler.
    if cfg!(target_os = "macos") && Command::new("cc").arg("--version").output().is_err() {
        eprintln!("skipping: cc is not installed, and a macOS package is built with it");
        return;
    }

    let root = scratch("run");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_app(&app);
    let out = root.join("out");

    let result = run_package(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--name",
        "Demo",
    ]);
    assert!(
        result.status.success(),
        "package failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    let exe = out.join(if cfg!(target_os = "windows") {
        "Demo.exe"
    } else {
        "Demo"
    });
    assert!(exe.is_file(), "no app executable at {}", exe.display());
    assert!(
        out.join(lib_name()).is_file(),
        "the runtime library travels"
    );
    assert!(out.join("lumen.toml").is_file(), "lumen.toml travels");
    let helper = out.join(crash_helper_name());
    assert!(
        helper.is_file(),
        "the crash helper travels beside the executable"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&helper)
            .expect("stat helper")
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "the crash helper stays executable");
    }
    assert!(
        out.join("assets/logo.png").is_file(),
        "the app's files keep their relative paths"
    );
    assert!(
        !out.join("src").exists() && !out.join("main.lmn").exists(),
        "the markup is compiled in, not copied"
    );

    let run = Command::new(&exe)
        .args(["--headless", "--ticks", "3"])
        .current_dir(&root)
        .output()
        .expect("start the packaged app");
    assert!(
        run.status.success(),
        "the packaged app failed: {}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    // The script travels inside the artifact, under the engine its file
    // extension named at compile time.
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        output.contains("alive"),
        "the app's script did not run: {output}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// The candela standard library travels, so a shipped app resolves the same
/// imports it resolves under `lumenc run`.
///
/// The library is read off disk from a tree beside the running executable, and
/// nothing else in the package puts it there, so the script fails to compile
/// at startup when it is missing - the app still opens, with every handler and
/// signal dead. The printed line is what says it compiled and ran.
#[test]
fn a_packaged_app_reaches_the_script_standard_library() {
    if !toolchain_present() {
        eprintln!("skipping: the launcher stub, runtime library and crash helper are not built");
        return;
    }
    if cfg!(target_os = "macos") && Command::new("cc").arg("--version").output().is_err() {
        eprintln!("skipping: cc is not installed, and a macOS package is built with it");
        return;
    }

    let root = scratch("candela-std");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_candela_std_app(&app);
    let out = root.join("out");

    let result = run_package(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--name",
        "Std",
    ]);
    assert!(
        result.status.success(),
        "package failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    // The text modules and the C-backed ones both travel, and the C-backed
    // ones keep the subdirectory their `dylib` block names them by.
    let library = out.join("libs");
    assert!(
        library.join("std").join("list.cdl").is_file(),
        "the text modules travel"
    );
    assert!(
        library.join("std_src").join("time").is_dir(),
        "a C-backed module keeps the directory its library is found in"
    );

    let exe = out.join(if cfg!(target_os = "windows") {
        "Std.exe"
    } else {
        "Std"
    });
    let run = Command::new(&exe)
        .args(["--headless", "--ticks", "3"])
        .current_dir(&root)
        .output()
        .expect("start the packaged app");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        run.status.success(),
        "the packaged app failed ({}): {output}",
        run.status
    );
    assert!(
        !output.contains("SCRIPT LOAD FAILED"),
        "the script compiled in the package: {output}"
    );
    assert!(
        output.contains("std reached 6 at "),
        "the array method and the wall clock both answered: {output}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// The toolchain files a cross package copies, as stand-ins for every target:
/// the launcher and C library, and, because the app's script implies the
/// candela host module, the shared engine, the standard library it was built
/// against, and the module that ships beside them on Linux and macOS.
const STAND_INS: [&str; 13] = [
    "lumen-launcher",
    "lumen-launcher.exe",
    "lumen-crash",
    "lumen-crash.exe",
    "liblumen.so",
    "liblumen.dylib",
    "lumen.dll",
    "liblumen_engine.so",
    "liblumen_engine.dylib",
    "liblumen_candela.so",
    "liblumen_candela.dylib",
    "libstd-0123456789abcdef.so",
    "libstd-0123456789abcdef.dylib",
];

/// The bytes of the stand-in for `name`. A runtime library carries the marker
/// naming the artifact format it reads, which a package for another platform
/// checks before writing anything.
fn stand_in(name: &str) -> Vec<u8> {
    let mut bytes = b"stand-in toolchain file".to_vec();
    if matches!(name, "liblumen.so" | "liblumen.dylib" | "lumen.dll") {
        bytes.extend_from_slice(&lumen_ir::format_marker::LIBRARY_MARKER);
    }
    bytes
}

/// The license files a toolchain carries at its root, and a package beside its
/// executable.
const LICENSE_FILES: [&str; 3] = ["LICENSE", "NOTICE", "THIRD-PARTY-LICENSES"];

/// Packaging for another platform is file assembly, so it works from any host.
/// Stand-in toolchain files keep this off the network: what is under test is
/// the shape of the output, not the download.
#[test]
fn cross_packaging_assembles_each_platform() {
    let root = scratch("cross");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_app(&app);

    // One directory holding a stand-in stub and library for every target.
    let libs = root.join("libs");
    std::fs::create_dir_all(&libs).expect("create lib dir");
    for name in STAND_INS {
        std::fs::write(libs.join(name), stand_in(name)).expect("write stand-in");
    }
    for name in LICENSE_FILES {
        std::fs::write(libs.join(name), name).expect("write stand-in license");
    }
    let libs_arg = libs.to_str().expect("utf-8 path");

    // Windows and Linux carry the app inside the executable.
    for (target, exe_name, helper) in [
        ("windows-x86_64", "Demo.exe", "lumen-crash.exe"),
        ("linux-aarch64", "Demo", "lumen-crash"),
    ] {
        let out = root.join(target);
        let result = run_package(&[
            app.to_str().expect("utf-8 path"),
            out.to_str().expect("utf-8 path"),
            "--name",
            "Demo",
            "--target",
            target,
            "--lib-dir",
            libs_arg,
        ]);
        assert!(
            result.status.success(),
            "packaging for {target} failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let image = std::fs::read(out.join(exe_name)).expect("read the packaged executable");
        assert_eq!(
            &image[image.len() - 16..image.len() - 8],
            b"LMNAPACK",
            "{target} carries the app inside its executable"
        );
        assert!(
            !out.join("Demo.lmna").exists(),
            "{target} needs no sidecar app file"
        );
        assert!(
            out.join(helper).is_file(),
            "{target} carries its own crash helper"
        );
        // The executable carries the engine, so its license text travels
        // beside it on every target.
        for name in LICENSE_FILES {
            assert_eq!(
                std::fs::read_to_string(out.join(name)).ok().as_deref(),
                Some(name),
                "{target} ships without {name}"
            );
        }
    }

    // macOS from another platform ships the app beside the executable, since
    // linking it in needs a Mach-O linker.
    let out = root.join("macos-aarch64");
    let result = run_package(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--name",
        "Demo",
        "--target",
        "macos-aarch64",
        "--lib-dir",
        libs_arg,
    ]);
    if cfg!(target_os = "macos") {
        // On a macOS host this goes through the compiler instead; the sidecar
        // shape under test here is the cross-packaging one.
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    assert!(
        result.status.success(),
        "packaging for macos-aarch64 failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        out.join("Demo.lmna").is_file(),
        "a cross-built macOS package ships the app beside the executable"
    );
    assert!(out.join("liblumen.dylib").is_file());
    assert!(
        out.join("lumen-crash").is_file(),
        "macOS carries the crash helper"
    );
    let image = std::fs::read(out.join("Demo")).expect("read the packaged executable");
    assert_eq!(
        image, b"stand-in toolchain file",
        "the signed stub is copied unchanged"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// A toolchain without the crash helper still packages: the app runs without
/// it and writes its own short report on a crash, so `lumenc package` says
/// what is missing and carries on. Another platform's files are used so the
/// helper beside this `lumenc` cannot stand in.
#[test]
fn a_toolchain_without_the_crash_helper_still_packages() {
    let (target, exe, helper) = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        ("linux-x86_64", "Demo", "lumen-crash")
    } else {
        ("windows-x86_64", "Demo.exe", "lumen-crash.exe")
    };
    let root = scratch("no-helper");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_app(&app);
    let libs = root.join("libs");
    std::fs::create_dir_all(&libs).expect("create lib dir");
    for name in STAND_INS.iter().filter(|n| !n.starts_with("lumen-crash")) {
        std::fs::write(libs.join(name), stand_in(name)).expect("write stand-in");
    }
    let out = root.join("out");
    let result = run_package(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--name",
        "Demo",
        "--target",
        target,
        "--lib-dir",
        libs.to_str().expect("utf-8 path"),
    ]);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "packaging failed: {stderr}");
    assert!(out.join(exe).is_file());
    assert!(!out.join(helper).exists());
    assert!(
        stderr.contains(&format!("no {helper} ")) && stderr.contains("no minidump"),
        "the missing helper is reported: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// `dist/` under the app is where `lumenc` writes its packages and sites by
/// default, so a package written anywhere else leaves an earlier one there
/// behind rather than carrying it whole.
#[test]
fn an_earlier_package_under_dist_stays_out_of_one_written_elsewhere() {
    let root = scratch("earlier-dist");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_app(&app);
    let earlier = app.join("dist").join("demo");
    std::fs::create_dir_all(&earlier).expect("create the earlier package");
    std::fs::write(earlier.join("liblumen.so"), b"an earlier package").expect("write it");

    let libs = root.join("libs");
    std::fs::create_dir_all(&libs).expect("create lib dir");
    for name in STAND_INS {
        std::fs::write(libs.join(name), stand_in(name)).expect("write stand-in");
    }
    let out = root.join("elsewhere");
    let result = run_package(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--name",
        "Demo",
        "--target",
        "linux-aarch64",
        "--lib-dir",
        libs.to_str().expect("utf-8 path"),
    ]);
    let printed = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success(),
        "package failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        !out.join("dist").exists(),
        "the earlier package travelled into the new one"
    );
    assert!(
        printed.contains("(2 app files beside it"),
        "only lumen.toml and the image are the app's files: {printed}"
    );
}

/// `--zip` writes the folder into one file, rooted at the folder itself so
/// unpacking it gives the directory back rather than loose files.
#[test]
fn the_zip_holds_the_folder() {
    let root = scratch("zip");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_app(&app);

    let libs = root.join("libs");
    std::fs::create_dir_all(&libs).expect("create lib dir");
    for name in STAND_INS {
        std::fs::write(libs.join(name), stand_in(name)).expect("write stand-in");
    }

    let other = if cfg!(target_os = "windows") {
        "linux-x86_64"
    } else {
        "windows-x86_64"
    };
    // Not a case-variant of the app directory: macOS and Windows both compare
    // paths case-insensitively, and `demo` next to `Demo` would read there as
    // an output directory that is the app itself.
    let out = root.join("packaged");
    let result = run_package(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--name",
        "Demo",
        "--target",
        other,
        "--lib-dir",
        libs.to_str().expect("utf-8 path"),
        "--zip",
    ]);
    assert!(
        result.status.success(),
        "packaging failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    // The archive is named after the folder it holds, not after the app.
    let archive = root.join("packaged.zip");
    assert!(archive.is_file(), "the archive was not written");
    let bytes = std::fs::read(&archive).expect("read the archive");
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("read as a zip");
    let names: Vec<String> = (0..zip.len())
        .map(|i| {
            zip.by_index(i)
                .expect("member")
                .name()
                .expect("member name")
                .into_owned()
        })
        .collect();
    // Forward slashes whatever platform wrote the archive: a member named with
    // a backslash unpacks elsewhere as one file with a slash in its name.
    assert!(
        names.iter().all(|n| n.starts_with("packaged/")),
        "every member sits under the folder: {names:?}"
    );
    assert!(
        names.iter().all(|n| !n.contains('\\')),
        "members are named with forward slashes: {names:?}"
    );
    assert!(
        names
            .iter()
            .any(|n| n.ends_with("Demo.exe") || n.ends_with("/Demo")),
        "the app executable is in the archive: {names:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// A name no release covers is rejected before anything is compiled.
#[test]
fn an_unknown_target_is_refused() {
    let root = scratch("target");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_app(&app);

    let result = run_package(&[
        app.to_str().expect("utf-8 path"),
        "--target",
        "plan9-x86_64",
    ]);
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("linux-x86_64"),
        "the error lists the targets that do exist"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// A multi-page app packages whole: every page is compiled into the executable
/// and the routing travels with it, so the folder runs with no `.lmn` files
/// anywhere near it.
///
/// That navigation mounts the second page is asserted in-process in
/// `pages.rs`, where the world can be inspected; what this covers is that the
/// packaged folder builds and starts.
#[test]
fn a_packaged_multi_page_app_runs() {
    if !toolchain_present() {
        eprintln!("skipping: the launcher stub, runtime library and crash helper are not built");
        return;
    }
    if cfg!(target_os = "macos") && Command::new("cc").arg("--version").output().is_err() {
        eprintln!("skipping: cc is not installed, and a macOS package is built with it");
        return;
    }

    let root = scratch("pages");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    std::fs::write(app.join("lumen.toml"), "[mcp]\nport = 0\n").expect("write config");
    std::fs::create_dir_all(app.join("src")).expect("create src dir");
    std::fs::write(
        app.join("src").join("index.lmn"),
        "<root>\n  <label id=\"home\" text=\"HOME\"/>\n  <a href=\"about\" text=\"About\"/>\n  \
         <script>\nimport \"lumen.cdl\";\nfn on_start() { lumen::print(\"pages alive\"); }\nfn main() {}\n</script>\n</root>\n",
    )
    .expect("write entry page");
    std::fs::write(
        app.join("src").join("about.lmn"),
        "<root>\n  <label id=\"about\" text=\"ABOUT\"/>\n</root>\n",
    )
    .expect("write second page");

    let out = root.join("out");
    let result = run_package(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--name",
        "Pages",
    ]);
    assert!(
        result.status.success(),
        "packaging a multi-page app failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    let exe = out.join(if cfg!(target_os = "windows") {
        "Pages.exe"
    } else {
        "Pages"
    });
    assert!(exe.is_file(), "no app executable at {}", exe.display());
    assert!(
        !out.join("src").exists(),
        "the pages are compiled in, not copied"
    );

    let run = Command::new(&exe)
        .args(["--headless", "--ticks", "3"])
        .current_dir(&root)
        .output()
        .expect("start the packaged app");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        run.status.success(),
        "the packaged multi-page app failed: {output}"
    );
    assert!(
        output.contains("pages alive"),
        "the compiled page scripts did not run: {output}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// A Python app is frozen against the interpreter doing the freezing, so it
/// packages for this machine only. Asking for another platform says so rather
/// than producing this machine's executable under that platform's name.
#[test]
fn a_python_app_packages_for_this_machine_only() {
    let root = scratch("python");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    std::fs::write(app.join("main.py"), "import lumen\n").expect("write entry");
    std::fs::create_dir_all(app.join("src")).expect("create src dir");
    std::fs::write(app.join("src").join("main.lmn"), "<root/>").expect("write markup");

    let other = if cfg!(target_os = "windows") {
        "linux-x86_64"
    } else {
        "windows-x86_64"
    };
    let result = run_package(&[app.to_str().expect("utf-8 path"), "--target", other]);
    assert!(!result.status.success());
    let message = String::from_utf8_lossy(&result.stderr);
    assert!(
        message.contains("frozen") && message.contains(other),
        "the refusal should say why and name the platform: {message}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// A platform other than this machine's, whichever machine that is.
fn other_target() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "linux-x86_64"
    } else {
        "macos-aarch64"
    }
}

/// A repository address that can never answer. GitHub does not issue an owner
/// name with two hyphens in a row, so this one cannot start existing later and
/// turn the test below into a download.
const UNREACHABLE_REPO: &str = "lumen--fx/lumen";

/// Another platform's files come from a published release, and which release
/// that is comes from the releases page. A page with nothing to say leaves no
/// answer, and the point of this test is that `lumenc` says so: it must not
/// fall back to the version it was built as and ask for a release that may
/// never have been tagged.
///
/// This reaches for the network and expects to come back empty handed. The
/// lookup is pointed at a repository that cannot exist, so the request either
/// answers 404 or does not connect at all, and both leave the same nothing a
/// machine with no network gets. The child also gets a cache directory of its
/// own, so no answer an earlier run wrote down is waiting for it.
#[test]
fn a_cross_target_package_that_cannot_read_the_releases_page_says_so() {
    let root = scratch("no-releases-page");
    let app = root.join("demo");
    write_app(&app);
    let cache = root.join("cache");
    std::fs::create_dir_all(&cache).expect("create cache dir");

    let result = Command::new(env!("CARGO_BIN_EXE_lumenc"))
        .arg("package")
        .args([
            app.to_str().expect("utf-8 path"),
            "--target",
            other_target(),
        ])
        .env("LUMEN_GH_REPO", UNREACHABLE_REPO)
        .env("HOME", &cache)
        .env("XDG_CACHE_HOME", &cache)
        .env("LOCALAPPDATA", &cache)
        .env_remove("LUMEN_LIB_DIR")
        .output()
        .expect("run lumenc package");

    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stderr),
        String::from_utf8_lossy(&result.stdout)
    );
    assert!(
        !result.status.success(),
        "no release can be resolved, so there is nothing to package with: {printed}"
    );
    // Either reason is a correct answer to a page with nothing to say, and
    // which one comes back depends on how GitHub answers for an owner that
    // does not exist. The exact wording of each is pinned in the resolver's
    // own tests; what matters here is that one of them reaches the user.
    assert!(
        printed.contains("could not be reached") || printed.contains("published no releases"),
        "the message should say why no release could be resolved: {printed}"
    );
    assert!(
        printed.contains("LUMEN_LIB_DIR") || printed.contains("--lib-dir"),
        "the message should say how to supply the files instead: {printed}"
    );
    assert!(
        !printed.contains("releases/download"),
        "no download address is invented when no release is known: {printed}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// This machine's platform name, as `--target` spells it.
fn host_target() -> String {
    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    format!("{os}-{}", std::env::consts::ARCH)
}

/// Put `from` at `to`: a hard link when both sit on one filesystem, which
/// saves copying a debug `lumenc`, and a copy otherwise.
fn link_or_copy(from: &Path, to: &Path) {
    if std::fs::hard_link(from, to).is_err() {
        std::fs::copy(from, to).expect("copy file");
    }
}

/// A `lumenc` with no launcher and no runtime library beside it, as a
/// `cargo install` leaves it, packages for its own platform from the release
/// it belongs to, through the cache a `--target` package fills. Files beside
/// `lumenc` still win when they are there.
///
/// No network is used: an install receipt names the release, so nothing asks
/// the releases page which one it is, and the cache already holds that
/// release's files, so nothing is downloaded. The repository is one that
/// cannot exist, so a request that slipped through would fail the package.
#[test]
fn a_lumenc_with_nothing_beside_it_packages_from_its_release() {
    if !toolchain_present() {
        eprintln!(
            "skipping: no {} / {} in {} (build the workspace to get them)",
            stub_name(),
            lib_name(),
            build_dir().display()
        );
        return;
    }
    if cfg!(target_os = "macos") && Command::new("cc").arg("--version").output().is_err() {
        eprintln!("skipping: cc is not installed, and a macOS package is built with it");
        return;
    }

    // Under cargo's target directory, so the copy of `lumenc` can be a hard
    // link to the one cargo built.
    let root = Scratch(
        PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("package-host-fetch-{}", std::process::id())),
    );
    let _ = std::fs::remove_dir_all(&root);
    let bin = root.join("prefix").join("bin");
    std::fs::create_dir_all(&bin).expect("create bin dir");
    let lumenc = bin.join(
        PathBuf::from(env!("CARGO_BIN_EXE_lumenc"))
            .file_name()
            .unwrap(),
    );
    link_or_copy(Path::new(env!("CARGO_BIN_EXE_lumenc")), &lumenc);
    // A version no build of this lumenc carries, so no engine kit is
    // fetched to relink against it either.
    let receipt = root.join("prefix").join("share").join("lumen");
    std::fs::create_dir_all(&receipt).expect("create receipt dir");
    std::fs::write(receipt.join("lumen.receipt"), "version 0.0.1\n").expect("write receipt");

    // That release's files, already in the cache.
    let cache = root.join("cache");
    let cache_base = if cfg!(target_os = "macos") {
        cache.join("Library").join("Caches")
    } else {
        cache.clone()
    };
    let cached = cache_base
        .join("lumen")
        .join("toolchain")
        .join("0.0.1")
        .join(host_target());
    std::fs::create_dir_all(cached.join("libs")).expect("create cache dir");
    std::fs::write(cached.join("libs").join("from-the-release"), "std").expect("write std");
    for entry in std::fs::read_dir(build_dir())
        .expect("read build dir")
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().to_string();
        let companion = name.starts_with("liblumen_engine.") || name.starts_with("libstd-");
        if name == stub_name() || name == lib_name() || companion {
            link_or_copy(&entry.path(), &cached.join(&name));
        }
    }

    let app = root.join("demo");
    std::fs::create_dir_all(app.join("src")).expect("create app dir");
    std::fs::write(
        app.join("src").join("main.lmn"),
        "<root>\n  <label text=\"fetched\"/>\n</root>\n",
    )
    .expect("write markup");
    std::fs::write(app.join("lumen.toml"), "[mcp]\nport = 0\n").expect("write config");

    let package = |out: &Path| {
        Command::new(&lumenc)
            .arg("package")
            .args([
                app.to_str().expect("utf-8 path"),
                out.to_str().expect("utf-8 path"),
                "--name",
                "Demo",
            ])
            .env("LUMEN_GH_REPO", UNREACHABLE_REPO)
            .env("HOME", &cache)
            .env("XDG_CACHE_HOME", &cache)
            .env("LOCALAPPDATA", &cache)
            .env_remove("LUMEN_LIB_DIR")
            .output()
            .expect("run lumenc package")
    };

    let out = root.join("out");
    let result = package(&out);
    assert!(
        result.status.success(),
        "packaging from the release failed: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        std::fs::read(out.join(lib_name())).expect("read packaged library"),
        std::fs::read(cached.join(lib_name())).expect("read cached library"),
        "the runtime library comes from the release's files"
    );
    assert!(
        out.join("libs").join("from-the-release").is_file(),
        "the script library comes from the same release"
    );
    let exe = out.join(if cfg!(target_os = "windows") {
        "Demo.exe"
    } else {
        "Demo"
    });
    let run = Command::new(&exe)
        .args(["--headless", "--ticks", "3"])
        .current_dir(&root)
        .output()
        .expect("start the packaged app");
    assert!(
        run.status.success(),
        "the packaged app failed: {}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    // Files beside lumenc win over the release: the cached library is broken
    // now, and the package never reads it.
    std::fs::remove_file(cached.join(lib_name())).expect("remove cached library");
    std::fs::write(cached.join(lib_name()), b"not a library").expect("break cached library");
    for name in [stub_name(), lib_name()] {
        link_or_copy(&build_dir().join(name), &bin.join(name));
    }
    let beside = root.join("beside");
    let result = package(&beside);
    assert!(
        result.status.success(),
        "packaging from beside lumenc failed: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        std::fs::read(beside.join(lib_name())).expect("read packaged library"),
        std::fs::read(build_dir().join(lib_name())).expect("read built library"),
        "the library beside lumenc is the one packaged"
    );
}

/// Cross-compiling a C++ app is CMake's job and needs a toolchain file for the
/// other platform, which nothing here can stand in for. Without one, say so
/// instead of building this machine's binary.
#[test]
fn cross_packaging_a_cpp_app_needs_a_toolchain_file() {
    let root = scratch("sdk-target");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    std::fs::write(app.join("CMakeLists.txt"), "project(demo)\n").expect("write manifest");
    std::fs::create_dir_all(app.join("src")).expect("create src dir");
    std::fs::write(app.join("src").join("main.lmn"), "<root/>").expect("write markup");

    let other = if cfg!(target_os = "windows") {
        "linux-x86_64"
    } else {
        "windows-x86_64"
    };
    let result = run_package(&[app.to_str().expect("utf-8 path"), "--target", other]);
    assert!(!result.status.success());
    let message = String::from_utf8_lossy(&result.stderr);
    assert!(
        message.contains("CMAKE_TOOLCHAIN_FILE") && message.contains(other),
        "the refusal should name what is missing and the platform: {message}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// A C++ app compiles its markup when it starts, so a compiler plugin it
/// takes from the registry has to travel with it. `lumenc package` resolves
/// the plugin through `lpm` (a stand-in here) and stages it in the package's
/// `plugins/`; the packaged app then loads it from there and runs it over the
/// markup, with no `lpm` to reach and no toolchain to fall back on.
///
/// The fixture plugin writes a generated file when it runs, which is what says
/// the chain loaded. The app is a few lines of C++ over the C ABI, linked
/// against the built runtime library and finding the package's copy through
/// its `$ORIGIN` run path.
#[cfg(target_os = "linux")]
#[test]
fn a_packaged_cpp_app_loads_its_staged_registry_plugin() {
    if !toolchain_present() {
        eprintln!(
            "skipping: no {} / {} / {} in {} (build the workspace to get them)",
            stub_name(),
            lib_name(),
            crash_helper_name(),
            build_dir().display()
        );
        return;
    }
    for tool in ["cmake", "c++"] {
        if Command::new(tool).arg("--version").output().is_err() {
            eprintln!("skipping: {tool} is not installed, and a C++ app is built with it");
            return;
        }
    }

    let root = scratch("cpp-plugin");
    let app = root.join("demo");
    std::fs::create_dir_all(app.join("src")).expect("create src dir");
    std::fs::write(
        app.join("CMakeLists.txt"),
        format!(
            "cmake_minimum_required(VERSION 3.20)\n\
             project(demo LANGUAGES CXX)\n\
             add_executable(demo src/main.cpp)\n\
             target_link_directories(demo PRIVATE \"{}\")\n\
             target_link_libraries(demo PRIVATE lumen)\n\
             set_target_properties(demo PROPERTIES BUILD_RPATH \"\\$ORIGIN\")\n",
            build_dir().display()
        ),
    )
    .expect("write CMakeLists.txt");
    std::fs::write(
        app.join("src").join("main.cpp"),
        "#include <cstdint>\n\
         #include <cstdio>\n\
         extern \"C\" {\n\
         struct LumenApp;\n\
         LumenApp* lumen_app_new(const char* dir);\n\
         uint32_t lumen_app_run_headless(LumenApp* app, uint32_t ticks);\n\
         const char* lumen_last_error();\n\
         }\n\
         int main(int argc, char** argv) {\n\
             if (argc < 2) return 2;\n\
             LumenApp* app = lumen_app_new(argv[1]);\n\
             if (!app) { std::fprintf(stderr, \"lumen_app_new: %s\\n\", lumen_last_error()); return 1; }\n\
             if (lumen_app_run_headless(app, 3) != 0) {\n\
                 std::fprintf(stderr, \"run: %s\\n\", lumen_last_error());\n\
                 return 1;\n\
             }\n\
             std::puts(\"cpp app ran\");\n\
             return 0;\n\
         }\n",
    )
    .expect("write main.cpp");
    std::fs::write(
        app.join("src").join("main.lmn"),
        "<root>\n  <label text=\"FROM_PLUGIN_MARKUP\"/>\n</root>\n",
    )
    .expect("write markup");
    std::fs::write(
        app.join("lumen.toml"),
        "[mcp]\nport = 0\n\n[[plugins]]\nname = \"lumenc-plugin-fixture\"\nversion = \"1\"\n\
         [plugins.config]\nemit_path = \"ran.txt\"\n",
    )
    .expect("write config");

    // The registry package: the fixture cdylib under the name the by-name
    // probe looks for, which is what the stand-in `lpm` answers with.
    let package = root.join("registry").join("lumenc-plugin-fixture");
    std::fs::create_dir_all(&package).expect("create package dir");
    let spelled = "liblumenc-plugin-fixture.so";
    std::fs::copy(
        lumenc_plugin::testing::fixture_cdylib(),
        package.join(spelled),
    )
    .expect("copy the fixture plugin");
    let answer = common::stub_answer(
        &root.join("lpm.json"),
        &common::lumen_package(
            "lumenc-plugin-fixture",
            "1.0.0",
            lumenc::package::lpm::host_target(),
            &package,
            spelled,
        ),
    );

    let out = root.join("out");
    let result = Command::new(env!("CARGO_BIN_EXE_lumenc"))
        .arg("package")
        .args([
            app.to_str().expect("utf-8 path"),
            out.to_str().expect("utf-8 path"),
            "--name",
            "demo",
        ])
        .env("LUMEN_LIB_DIR", build_dir())
        .env("LPM_BIN", common::lpm_stub())
        .env("LPM_STUB_JSON", &answer)
        .output()
        .expect("run lumenc package");
    assert!(
        result.status.success(),
        "package failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        out.join("plugins").join(spelled).is_file(),
        "the registry plugin is staged into plugins/"
    );
    let generated = out.join(".lumen/generated/lumenc-plugin-fixture/ran.txt");
    assert!(
        !generated.exists(),
        "nothing ran the plugin while packaging"
    );

    // The package alone: no `lpm` to ask, no toolchain directory to search,
    // started from somewhere that is neither the package nor the source.
    let run = Command::new(out.join("demo"))
        .arg(&out)
        .current_dir(&root)
        .env("LPM_BIN", root.join("no-such-lpm"))
        .env_remove("LUMEN_LIB_DIR")
        .output()
        .expect("start the packaged app");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success(), "the packaged app failed: {output}");
    assert!(output.contains("cpp app ran"), "{output}");
    assert!(
        generated.is_file(),
        "the staged plugin did not run over the markup: {output}"
    );
}

/// `lumenc run` of an SDK app resolves its registry compiler plugins through
/// the same `lpm` path `lumenc package` uses and hands the directory `lpm`
/// keeps them in to the app's process in `LUMEN_PLUGIN_DIR`, so the runtime
/// the app starts loads the plugin without resolving anything itself, and
/// nothing is copied into the app.
///
/// The app is a Python one: `lumenc run` starts a Python app's process (and
/// hands `--headless` to it), while it only builds a C++ one.
#[cfg(target_os = "linux")]
#[test]
fn lumenc_run_hands_an_sdk_app_its_registry_plugin() {
    if !build_dir().join(lib_name()).is_file() {
        eprintln!(
            "skipping: no {} in {} (build the workspace to get it)",
            lib_name(),
            build_dir().display()
        );
        return;
    }
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not installed, and a Python app runs with it");
        return;
    }

    let root = scratch("run-sdk-plugin");
    let app = root.join("demo");
    std::fs::create_dir_all(app.join("src")).expect("create src dir");
    std::fs::write(
        app.join("main.py"),
        "from lumen import App\n\napp = App()\napp.run()\n",
    )
    .expect("write main.py");
    std::fs::write(
        app.join("src").join("main.lmn"),
        "<root>\n  <label text=\"FROM_PLUGIN_MARKUP\"/>\n</root>\n",
    )
    .expect("write markup");
    std::fs::write(
        app.join("lumen.toml"),
        "[app]\nkind = \"python\"\n\n[mcp]\nport = 0\n\n[[plugins]]\n\
         name = \"lumenc-plugin-fixture\"\nversion = \"1\"\n\
         [plugins.config]\nemit_path = \"ran.txt\"\n",
    )
    .expect("write config");

    let package = root.join("registry").join("lumenc-plugin-fixture");
    std::fs::create_dir_all(&package).expect("create package dir");
    let spelled = "liblumenc-plugin-fixture.so";
    std::fs::copy(
        lumenc_plugin::testing::fixture_cdylib(),
        package.join(spelled),
    )
    .expect("copy the fixture plugin");
    let answer = common::stub_answer(
        &root.join("lpm.json"),
        &common::lumen_package(
            "lumenc-plugin-fixture",
            "1.0.0",
            lumenc::package::lpm::host_target(),
            &package,
            spelled,
        ),
    );

    let sdk = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("lumenui")
        .join("python");
    let run = Command::new(env!("CARGO_BIN_EXE_lumenc"))
        .args(["run", "--headless", "--ticks", "3"])
        .arg(&app)
        .current_dir(&root)
        .env("LUMEN_LIB_DIR", build_dir())
        .env("LPM_BIN", common::lpm_stub())
        .env("LPM_STUB_JSON", &answer)
        .env("PYTHONPATH", &sdk)
        .env_remove("LUMEN_PLUGIN_DIR")
        .output()
        .expect("run lumenc run");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success(), "lumenc run failed: {output}");
    assert!(
        app.join(".lumen/generated/lumenc-plugin-fixture/ran.txt")
            .is_file(),
        "the resolved plugin did not run over the markup: {output}"
    );
    assert!(
        !app.join("plugins").exists(),
        "the plugin stays where lpm keeps it"
    );
}
